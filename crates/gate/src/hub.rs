//! Client for the Cataly hub control socket.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use proto::lead::StatusView;
use proto::{MAX_LINE, ProtoError, Reply, Request, Response};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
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

/// Sends one local owner request and returns its unprojected `ok` value.
pub async fn call(socket: &Path, method: &str, params: Value) -> Result<Value, CallError> {
    let request = Request::new(1, method, params);
    let reply = tokio::time::timeout(CALL_TIMEOUT, async {
        let mut lines = connect(socket, &request).await?;
        loop {
            let (line, end) = lines.next_reply(request.id).await?;
            if end {
                return Response::decode(&line)
                    .map(|response| response.reply)
                    .map_err(CallError::Proto);
            }
        }
    })
    .await
    .map_err(|_| CallError::Timeout)??;
    match reply {
        Reply::Ok(value) => Ok(value),
        Reply::Err(err) => Err(CallError::Hub(err)),
        Reply::Item(_) => Err(CallError::Closed),
    }
}

/// Fetch the browser's compact Lead projection using the raw status method internally.
pub async fn lead_status(socket: &Path, id: u64) -> Result<StatusView, CallError> {
    let request = Request::new(id, "lead.status", serde_json::json!({}));
    tokio::time::timeout(CALL_TIMEOUT, async {
        let mut lines = connect(socket, &request).await?;
        while let Some(line) = lines.next_line().await? {
            if let Some(reply) = StatusView::decode_response(&line, id).map_err(CallError::Proto)? {
                return reply.map_err(CallError::Hub);
            }
        }
        Err(CallError::Closed)
    })
    .await
    .map_err(|_| CallError::Timeout)?
}

/// A single hub request. It reads another line only when the consumer asks for one.
pub struct HubLines(BufReader<UnixStream>);

impl HubLines {
    /// The next line for `id` and whether it ends the request. The body is checked but not
    /// built: the relay forwards the line itself.
    pub async fn next_reply(&mut self, id: u64) -> Result<(String, bool), CallError> {
        while let Some(line) = self.next_line().await? {
            let (reply, end) = Response::decode_end(&line).map_err(CallError::Proto)?;
            if reply == id {
                return Ok((line, end));
            }
        }
        Err(CallError::Closed)
    }

    async fn next_line(&mut self) -> Result<Option<String>, CallError> {
        // Read at most one byte beyond the payload limit, then check for a terminal CRLF.
        let mut line = Vec::new();
        let read = (&mut self.0)
            .take((MAX_LINE + 1) as u64)
            .read_until(b'\n', &mut line)
            .await
            .map_err(CallError::Io)?;
        if read == 0 {
            return Ok(None);
        }
        if line.last() == Some(&b'\n') {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
        } else if line.len() == MAX_LINE + 1
            && line.last() == Some(&b'\r')
            && self.0.fill_buf().await.map_err(CallError::Io)?.first() == Some(&b'\n')
        {
            self.0.consume(1);
            line.pop();
        }
        if line.len() > MAX_LINE {
            return Err(CallError::Proto(ProtoError::TooLong(line.len())));
        }
        // A relayed line can wait in a browser's queue; keep its bytes, not the read's growth.
        line.shrink_to_fit();
        String::from_utf8(line)
            .map(Some)
            .map_err(|e| CallError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))
    }
}

pub async fn connect(socket: &Path, request: &Request) -> Result<HubLines, CallError> {
    let line = request.encode().map_err(CallError::Proto)?;
    let mut stream = UnixStream::connect(socket).await.map_err(CallError::Io)?;
    stream
        .write_all(line.as_bytes())
        .await
        .map_err(CallError::Io)?;
    // Keep the write side open while reading: the hub treats EOF as disconnect.
    Ok(HubLines(BufReader::new(stream)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn maximum_length_line_accepts_crlf_and_keeps_next_line() -> std::io::Result<()> {
        let (reader, mut writer) = UnixStream::pair()?;
        let mut lines = HubLines(BufReader::new(reader));
        let send = async {
            writer.write_all(&vec![b'x'; MAX_LINE]).await?;
            writer.write_all(b"\r\nnext\n").await
        };
        let read = async {
            let line = lines.next_line().await.unwrap().unwrap();
            assert_eq!(line.len(), MAX_LINE);
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("next"));
        };
        let (written, ()) =
            tokio::time::timeout(Duration::from_secs(1), async { tokio::join!(send, read) })
                .await
                .expect("fixture must deliver both lines");
        written
    }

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
