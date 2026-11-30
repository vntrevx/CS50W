//! Client for the Cataly hub control socket.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use proto::{ProtoError, Reply, Request, Response};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Longest Unix socket path the hub accepts (macOS `sun_path` limit, Cataly uses it everywhere).
const SOCKET_PATH_MAX: usize = 103;
/// Bound on one request round trip.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// The hub socket path, resolved the way the hub resolves it: `CATALY_SOCKET`, then
/// `$XDG_RUNTIME_DIR/cataly/hub.sock` when it fits, then `/tmp/cataly-<uid>/hub.sock`.
pub fn socket_path(get: impl Fn(&str) -> Option<OsString>, uid: u32) -> PathBuf {
    let absolute = |key: &str| get(key).map(PathBuf::from).filter(|p| p.is_absolute());
    if let Some(socket) = absolute("CATALY_SOCKET").filter(|s| s.parent().is_some()) {
        return socket;
    }
    absolute("XDG_RUNTIME_DIR")
        .map(|dir| dir.join("cataly").join("hub.sock"))
        .filter(|sock| sock.as_os_str().len() <= SOCKET_PATH_MAX)
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/cataly-{uid}")).join("hub.sock"))
}

#[derive(Debug)]
pub enum CallError {
    Io(std::io::Error),
    Proto(ProtoError),
    Hub(proto::ErrorBody),
    Closed,
    Timeout,
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "hub socket: {e}"),
            Self::Proto(e) => write!(f, "hub protocol: {e}"),
            Self::Hub(e) => write!(f, "hub refused ({}): {}", e.code, e.message),
            Self::Closed => f.write_str("hub closed the connection before replying"),
            Self::Timeout => write!(f, "hub did not reply within {}s", CALL_TIMEOUT.as_secs()),
        }
    }
}

/// Sends one request and returns its `ok` value.
pub async fn call(socket: &Path, method: &str, params: Value) -> Result<Value, CallError> {
    let request = Request::new(1, method, params);
    let reply = tokio::time::timeout(CALL_TIMEOUT, exchange(socket, &request, |_, _| {}))
        .await
        .map_err(|_| CallError::Timeout)??;
    match reply {
        Reply::Ok(value) => Ok(value),
        Reply::Err(err) => Err(CallError::Hub(err)),
        Reply::Item(_) => Err(CallError::Closed),
    }
}

/// Sends `request` on its own hub connection and hands every line answering it to `on_line`, raw
/// and decoded, until the final `ok` or `err` line, which it returns. Stream items keep coming
/// until the hub ends the stream or the caller drops this future.
pub async fn exchange(
    socket: &Path,
    request: &Request,
    mut on_line: impl FnMut(&str, &Response),
) -> Result<Reply, CallError> {
    let line = request.encode().map_err(CallError::Proto)?;
    let stream = UnixStream::connect(socket).await.map_err(CallError::Io)?;
    let (read, mut write) = stream.into_split();
    write
        .write_all(line.as_bytes())
        .await
        .map_err(CallError::Io)?;
    let mut lines = BufReader::new(read).lines();
    while let Some(line) = lines.next_line().await.map_err(CallError::Io)? {
        let response = Response::decode(&line).map_err(CallError::Proto)?;
        if response.id != request.id {
            continue;
        }
        on_line(&line, &response);
        if !matches!(response.reply, Reply::Item(_)) {
            return Ok(response.reply);
        }
    }
    Err(CallError::Closed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| OsString::from(v))
        }
    }

    #[test]
    fn socket_path_follows_hub_resolution() {
        assert_eq!(
            socket_path(env(&[("XDG_RUNTIME_DIR", "/run/user/1000")]), 1000),
            PathBuf::from("/run/user/1000/cataly/hub.sock")
        );
        assert_eq!(
            socket_path(env(&[]), 7),
            PathBuf::from("/tmp/cataly-7/hub.sock")
        );
        assert_eq!(
            socket_path(env(&[("XDG_RUNTIME_DIR", "relative")]), 7),
            PathBuf::from("/tmp/cataly-7/hub.sock")
        );
        let long = format!("/{}", "d".repeat(100));
        assert_eq!(
            socket_path(env(&[("XDG_RUNTIME_DIR", &long)]), 7),
            PathBuf::from("/tmp/cataly-7/hub.sock")
        );
        assert_eq!(
            socket_path(
                env(&[
                    ("CATALY_SOCKET", "/x/hub.sock"),
                    ("XDG_RUNTIME_DIR", "/run/user/7")
                ]),
                7
            ),
            PathBuf::from("/x/hub.sock")
        );
    }
}
