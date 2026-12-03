//! The local marker authenticates nothing by itself. Resolve the *client* socket's UID,
//! not the accepted server socket's UID, while the upgraded connection is still open.
use std::net::SocketAddr;

#[cfg(not(target_os = "linux"))]
pub(super) fn same_user(_: SocketAddr, _: SocketAddr) -> bool {
    false
}

#[cfg(target_os = "linux")]
pub(super) fn same_user(peer: SocketAddr, bound: SocketAddr) -> bool {
    use std::fs::File;
    use std::io::{BufRead, BufReader};
    if !peer.ip().is_loopback() || !bound.ip().is_loopback() {
        return false;
    }
    let uid = rustix::process::geteuid().as_raw();
    for (table, v6) in [("/proc/self/net/tcp", false), ("/proc/self/net/tcp6", true)] {
        let (Some(client), Some(server)) = (endpoint(peer, v6), endpoint(bound, v6)) else {
            continue;
        };
        let Ok(file) = File::open(table) else {
            continue;
        };
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            if let Some(owner) = socket_uid(&line, &client, &server) {
                return owner == uid;
            }
        }
    }
    false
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

#[cfg(target_os = "linux")]
fn socket_uid(line: &str, client: &str, server: &str) -> Option<u32> {
    let mut fields = line.split_ascii_whitespace().skip(1);
    if fields.next()? != client || fields.next()? != server || fields.next()? != "01" {
        return None;
    }
    // tx/rx queues, timer, retransmits, uid, timeout, inode
    let uid = fields.nth(3)?.parse().ok()?;
    (fields.nth(1)?.parse::<u64>().ok()? != 0).then_some(uid)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn requires_established_client_endpoint_and_returns_its_uid() {
        let row = "0: 0100007F:CC00 0100007F:1E62 01 0:0 00:0 0 1002 0 1234";
        assert_eq!(
            socket_uid(row, "0100007F:CC00", "0100007F:1E62"),
            Some(1002)
        );
        assert_eq!(socket_uid(row, "0100007F:1E62", "0100007F:CC00"), None);
        assert_eq!(
            socket_uid(
                &row.replace(" 01 ", " 06 "),
                "0100007F:CC00",
                "0100007F:1E62"
            ),
            None
        );
        assert_eq!(
            socket_uid(&row.replace("1234", "0"), "0100007F:CC00", "0100007F:1E62"),
            None
        );
    }
}
