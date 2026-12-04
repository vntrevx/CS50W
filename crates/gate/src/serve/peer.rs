//! Who is on the other end of a loopback connection. Headers and tokens say nothing about the
//! process that sent them, and a session the hub hosts runs as the owner's OS user, so a paired
//! token or the local marker alone would let that session reach the hub as its owner.
//!
//! On Linux the gate reads the client socket's row in `/proc/self/net/tcp{,6}`:
//! - a socket owned by root, in tailnet mode with the gate not running as root, is `tailscaled`'s
//!   ingress and carries the tailnet login header that [`crate::access`] checks;
//! - a socket owned by the gate's own user is a local process: every same-user process holding it
//!   is found through `/proc/<pid>/fd`, and the hub's `web.peer` must place each one outside its
//!   sessions;
//! - any other owner (another account, or a userspace proxy in tailnet mode) is refused.
//!
//! Residual trust, which only a separate OS user or sandbox for sessions removes: a same-user
//! process can hide from the scan only by also hiding the socket (a non-dumpable holder is not
//! listed, and an empty holder list is refused), but one that leaves its session's process tree
//! and environment, or edits the pairing token file, is indistinguishable from the owner's own
//! programs. Other systems give no socket owner, so there the pairing token and, in tailnet mode,
//! the login header are the whole check.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::hub;

/// Hard cap on blocking socket scans, including scans outliving a disconnected request.
const CONCURRENT: usize = 4;
/// Bound on one connection's whole check: the scan and the hub's answer.
const DEADLINE: Duration = Duration::from_secs(3);
/// Processes examined at most; more makes the scan incomplete, which refuses.
#[cfg(target_os = "linux")]
const SCAN_PIDS: usize = 8192;
/// Descriptors examined at most across all processes.
#[cfg(target_os = "linux")]
const SCAN_FDS: usize = 262_144;

/// Where a connection comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    /// Root's socket in tailnet mode: the Tailscale ingress.
    Ingress,
    /// A process of the gate's own user, holding the socket with this inode.
    Local { inode: u64 },
    /// No socket owner is available on this system.
    #[cfg(not(target_os = "linux"))]
    Unverified,
    Refused,
}

/// How the gate proves a local process runs outside the hub's sessions.
pub(crate) enum Proof {
    /// Find the holders and ask the hub (`web.peer`).
    Hub(Arc<Semaphore>),
    /// A test may supply an identified local socket; otherwise use the host's real classifier.
    #[cfg(test)]
    Fixed {
        local_inode: Option<u64>,
        outside_sessions: bool,
    },
}

impl Proof {
    pub(crate) fn hub() -> Self {
        Self::Hub(Arc::new(Semaphore::new(CONCURRENT)))
    }

    async fn scan<T: Send + 'static>(
        &self,
        inspect: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let permit = match self {
            Self::Hub(gate) => Some(Arc::clone(gate).try_acquire_owned().ok()?),
            #[cfg(test)]
            Self::Fixed { .. } => None,
        };
        let job = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            inspect()
        });
        tokio::time::timeout(DEADLINE, job).await.ok()?.ok()
    }

    pub(super) async fn source(&self, peer: SocketAddr, bound: SocketAddr, tailnet: bool) -> Source {
        #[cfg(test)]
        if let Self::Fixed { local_inode: Some(inode), .. } = self {
            return Source::Local { inode: *inode };
        }
        self.scan(move || classify_now(peer, bound, tailnet))
            .await
            .unwrap_or(Source::Refused)
    }

    /// True when every same-user holder of the socket is placed outside the hub's sessions.
    pub(super) async fn outside_sessions(&self, socket: &Path, inode: u64) -> bool {
        #[cfg(test)]
        if let Self::Fixed { outside_sessions, .. } = self {
            return *outside_sessions;
        }
        let check = async {
            let Some(Some(pids)) = self.scan(move || holders(inode)).await else {
                return false;
            };
            let params = serde_json::json!({ "pids": pids });
            matches!(
                hub::call(socket, proto::web::PEER, params).await,
                Ok(answer) if answer.get("owner") == Some(&serde_json::Value::Bool(true))
            )
        };
        tokio::time::timeout(DEADLINE, check).await.unwrap_or(false)
    }
}

#[cfg(not(target_os = "linux"))]
fn classify_now(peer: SocketAddr, bound: SocketAddr, _tailnet: bool) -> Source {
    if peer.ip().is_loopback() && bound.ip().is_loopback() {
        Source::Unverified
    } else {
        Source::Refused
    }
}

#[cfg(target_os = "linux")]
fn classify_now(peer: SocketAddr, bound: SocketAddr, tailnet: bool) -> Source {
    if !peer.ip().is_loopback() || !bound.ip().is_loopback() {
        return Source::Refused;
    }
    match socket_owner(peer, bound) {
        Some((uid, inode)) => classify(tailnet, uid, rustix::process::geteuid().as_raw(), inode),
        None => Source::Refused,
    }
}

/// Only root can vouch for a tailnet login, and only to a gate that is not itself root.
#[cfg(any(target_os = "linux", test))]
fn classify(tailnet: bool, socket_uid: u32, own_uid: u32, inode: u64) -> Source {
    if socket_uid == own_uid {
        Source::Local { inode }
    } else if tailnet && socket_uid == 0 {
        Source::Ingress
    } else {
        Source::Refused
    }
}

#[cfg(not(target_os = "linux"))]
fn holders(_inode: u64) -> Option<Vec<u32>> {
    None
}

/// Every same-user process with a descriptor on the socket, or None when the scan is incomplete,
/// finds nobody, or finds more than the hub checks at once.
#[cfg(target_os = "linux")]
fn holders(inode: u64) -> Option<Vec<u32>> {
    use std::os::unix::fs::MetadataExt;
    let own = rustix::process::geteuid().as_raw();
    let target = format!("socket:[{inode}]");
    let mut found = Vec::new();
    let (mut pids, mut fds) = (0, 0);
    for entry in std::fs::read_dir("/proc").ok()? {
        let Ok(entry) = entry else { continue };
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        pids += 1;
        if pids > SCAN_PIDS {
            return None;
        }
        // A non-dumpable process's directory belongs to root: it is not listed, and a socket
        // held only there finds nobody.
        if entry.metadata().map_or(true, |m| m.uid() != own) {
            continue;
        }
        let Ok(dir) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        for fd in dir {
            fds += 1;
            if fds > SCAN_FDS {
                return None;
            }
            let Ok(fd) = fd else { continue };
            if std::fs::read_link(fd.path()).is_ok_and(|link| link.as_os_str() == target.as_str())
            {
                found.push(pid);
                break;
            }
        }
    }
    (!found.is_empty() && found.len() <= proto::web::PEER_PIDS_MAX).then_some(found)
}

/// The client socket's owner UID and inode, from its established row.
#[cfg(target_os = "linux")]
fn socket_owner(peer: SocketAddr, bound: SocketAddr) -> Option<(u32, u64)> {
    use std::fs::File;
    use std::io::{BufRead, BufReader};
    for (table, v6) in [("/proc/self/net/tcp", false), ("/proc/self/net/tcp6", true)] {
        let (Some(client), Some(server)) = (endpoint(peer, v6), endpoint(bound, v6)) else {
            continue;
        };
        let Ok(file) = File::open(table) else {
            continue;
        };
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            if let Some(owner) = socket_row(&line, &client, &server) {
                return Some(owner);
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn endpoint(addr: SocketAddr, v6: bool) -> Option<String> {
    use std::fmt::Write;
    use std::net::IpAddr;
    let ip = match (addr.ip(), v6) {
        (IpAddr::V4(ip), false) => {
            return Some(format!(
                "{:08X}:{:04X}",
                u32::from_ne_bytes(ip.octets()),
                addr.port()
            ));
        }
        (IpAddr::V4(ip), true) => ip.to_ipv6_mapped(),
        (IpAddr::V6(ip), true) => ip,
        (IpAddr::V6(_), false) => return None,
    };
    let mut key = String::with_capacity(37);
    for word in ip.octets().as_chunks::<4>().0 {
        write!(key, "{:08X}", u32::from_ne_bytes(*word)).ok()?;
    }
    write!(key, ":{:04X}", addr.port()).ok()?;
    Some(key)
}

/// The owner UID and inode of an established row from `client` to `server`.
#[cfg(any(target_os = "linux", test))]
fn socket_row(line: &str, client: &str, server: &str) -> Option<(u32, u64)> {
    let mut fields = line.split_ascii_whitespace().skip(1);
    if fields.next()? != client || fields.next()? != server || fields.next()? != "01" {
        return None;
    }
    // tx/rx queues, timer, retransmits, uid, timeout, inode
    let uid = fields.nth(3)?.parse().ok()?;
    let inode = fields.nth(1)?.parse::<u64>().ok()?;
    (inode != 0).then_some((uid, inode))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_disconnected_client_does_not_free_a_running_scan_slot() {
        let proof = Arc::new(Proof::Hub(Arc::new(Semaphore::new(1))));
        let (started, running) = tokio::sync::oneshot::channel();
        let (finish, wait) = std::sync::mpsc::channel();
        let scanning = Arc::clone(&proof);
        let client = tokio::spawn(async move {
            scanning
                .scan(move || {
                    let _ = started.send(());
                    let _ = wait.recv();
                })
                .await
        });
        assert!(running.await.is_ok());
        client.abort();
        let _ = client.await;
        assert_eq!(proof.scan(|| true).await, None);
        assert!(finish.send(()).is_ok());
    }

    #[test]
    fn requires_established_client_endpoint_and_returns_its_owner() {
        let row = "0: 0100007F:CC00 0100007F:1E62 01 0:0 00:0 0 1002 0 1234";
        assert_eq!(
            socket_row(row, "0100007F:CC00", "0100007F:1E62"),
            Some((1002, 1234))
        );
        assert_eq!(socket_row(row, "0100007F:1E62", "0100007F:CC00"), None);
        assert_eq!(
            socket_row(
                &row.replace(" 01 ", " 06 "),
                "0100007F:CC00",
                "0100007F:1E62"
            ),
            None
        );
        assert_eq!(
            socket_row(&row.replace("1234", "0"), "0100007F:CC00", "0100007F:1E62"),
            None
        );
    }

    #[test]
    fn only_root_vouches_for_a_tailnet_login_and_only_in_tailnet_mode() {
        let own = 1000;
        assert_eq!(classify(true, 0, own, 7), Source::Ingress);
        assert_eq!(classify(false, 0, own, 7), Source::Refused);
        // Another account, such as a userspace proxy, cannot vouch for anyone.
        assert_eq!(classify(true, 1001, own, 7), Source::Refused);
        assert_eq!(classify(false, 1001, own, 7), Source::Refused);
        // The gate's own user is a local process in either mode, and so is everything for a
        // gate running as root.
        assert_eq!(classify(true, own, own, 7), Source::Local { inode: 7 });
        assert_eq!(classify(false, own, own, 7), Source::Local { inode: 7 });
        assert_eq!(classify(true, 0, 0, 7), Source::Local { inode: 7 });
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn finds_this_process_holding_its_own_loopback_socket() -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let bound = listener.local_addr()?;
        let client = tokio::net::TcpStream::connect(bound).await?;
        let (_server, peer) = listener.accept().await?;
        assert_eq!(peer, client.local_addr()?);
        let Source::Local { inode } = Proof::hub().source(peer, bound, false).await else {
            return Err("a same-user client must be local".into());
        };
        let found = tokio::task::spawn_blocking(move || holders(inode)).await?;
        assert_eq!(found, Some(vec![std::process::id()]));
        Ok(())
    }
}
