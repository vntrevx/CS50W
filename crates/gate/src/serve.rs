//! The WebSocket bridge the app talks to. It listens on loopback only; `tailscale serve` terminates
//! HTTPS on the tailnet and proxies `/ws` here, adding the caller's `Tailscale-User-Login`. A
//! connection must carry the owner's login and then present a pairing token before any hub traffic.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use proto::gate::{Hello, UNPAIRED, Welcome};
use proto::{MAX_LINE, Request, VERSION};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::{hub, pair};

/// Header `tailscale serve` sets to the caller's tailnet login.
const LOGIN_HEADER: &str = "tailscale-user-login";
/// Time a new connection has to present its token.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// Hub requests one connection may have open at once (streams included).
const MAX_IN_FLIGHT: usize = 32;

pub struct Config {
    /// The only tailnet login allowed in.
    pub login: String,
    pub socket: PathBuf,
    pub tokens: PathBuf,
}

pub fn router(config: Arc<Config>) -> Router {
    Router::new().route("/ws", get(upgrade)).with_state(config)
}

/// Serves until the listener fails.
pub async fn run(listen: SocketAddr, config: Config) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(listen).await?;
    axum::serve(listener, router(Arc::new(config))).await
}

async fn upgrade(
    State(config): State<Arc<Config>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let login = headers.get(LOGIN_HEADER).and_then(|v| v.to_str().ok());
    if login != Some(config.login.as_str()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(MAX_LINE)
        .on_upgrade(move |socket| session(socket, config))
}

async fn session(mut ws: WebSocket, config: Arc<Config>) {
    if !hello(&mut ws, &config).await {
        let close = CloseFrame {
            code: UNPAIRED,
            reason: "unpaired".into(),
        };
        let _ = ws.send(Message::Close(Some(close))).await;
        return;
    }
    let welcome = Welcome {
        gate: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let Ok(welcome) = serde_json::to_string(&welcome) else {
        return;
    };
    if ws.send(Message::Text(welcome.into())).await.is_err() {
        return;
    }

    let (mut sink, mut incoming) = ws.split();
    let (out, mut lines) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(line) = lines.recv().await {
            if sink.send(Message::Text(line.into())).await.is_err() {
                break;
            }
        }
    });
    let mut in_flight = JoinSet::new();
    while let Some(Ok(message)) = incoming.next().await {
        let text = match message {
            Message::Text(text) => text,
            Message::Close(_) => break,
            _ => continue,
        };
        while in_flight.try_join_next().is_some() {}
        match Request::decode(&text) {
            Ok(request) if in_flight.len() < MAX_IN_FLIGHT => {
                in_flight.spawn(relay(config.socket.clone(), request, out.clone()));
            }
            Ok(request) => {
                let _ = out.send(error_line(
                    request.id,
                    "busy",
                    "too many requests in flight",
                ));
            }
            Err(e) => {
                let _ = out.send(error_line(0, "bad_request", &e.to_string()));
            }
        }
    }
    // The phone is gone: end its streams, then let the writer drain and stop.
    in_flight.shutdown().await;
    drop(out);
    let _ = writer.await;
}

/// Reads the first message and checks its token.
async fn hello(ws: &mut WebSocket, config: &Config) -> bool {
    let Ok(Some(Ok(Message::Text(text)))) = tokio::time::timeout(HELLO_TIMEOUT, ws.recv()).await
    else {
        return false;
    };
    let Ok(hello) = serde_json::from_str::<Hello>(&text) else {
        return false;
    };
    match pair::verify(&config.tokens, &hello.token) {
        Ok(known) => known,
        Err(e) => {
            eprintln!("gate: reading {}: {e}", config.tokens.display());
            false
        }
    }
}

/// Runs one request against the hub and forwards every hub line for it.
async fn relay(socket: PathBuf, request: Request, out: mpsc::UnboundedSender<String>) {
    let result = hub::exchange(&socket, &request, |line, _| {
        let _ = out.send(line.to_owned());
    })
    .await;
    if let Err(e) = result {
        let _ = out.send(error_line(request.id, "gate", &e.to_string()));
    }
}

fn error_line(id: u64, code: &str, message: &str) -> String {
    serde_json::json!({"v": VERSION, "id": id, "err": {"code": code, "message": message}})
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::{Reply, Response as HubResponse};
    use std::error::Error;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;
    use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

    type TestResult = Result<(), Box<dyn Error>>;
    const OWNER: &str = "owner@example.com";

    /// A hub that answers every request with one stream item and then `ok`.
    fn fake_hub(listener: UnixListener) {
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut lines = BufReader::new(read).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let Ok(request) = Request::decode(&line) else {
                            return;
                        };
                        let id = request.id;
                        let reply = format!(
                            "{{\"v\":1,\"id\":{id},\"item\":\"{}\"}}\n{{\"v\":1,\"id\":{id},\"ok\":{{\"method\":\"{}\"}}}}\n",
                            request.method, request.method
                        );
                        if write.write_all(reply.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
    }

    struct Harness {
        _dir: tempfile::TempDir,
        url: String,
        token: String,
    }

    async fn harness() -> Result<Harness, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("hub.sock");
        fake_hub(UnixListener::bind(&socket)?);
        let tokens = dir.path().join("tokens");
        let token = pair::issue(&tokens)?;
        let config = Arc::new(Config {
            login: OWNER.into(),
            socket,
            tokens,
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("ws://{}/ws", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, router(config)).await });
        Ok(Harness {
            _dir: dir,
            url,
            token,
        })
    }

    async fn connect(
        url: &str,
        login: &'static str,
    ) -> Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        tungstenite::Error,
    > {
        let mut request = url.into_client_request()?;
        request
            .headers_mut()
            .insert(LOGIN_HEADER, axum::http::HeaderValue::from_static(login));
        Ok(tokio_tungstenite::connect_async(request).await?.0)
    }

    async fn next_text<S>(ws: &mut S) -> Result<String, Box<dyn Error>>
    where
        S: futures_util::Stream<Item = Result<tungstenite::Message, tungstenite::Error>> + Unpin,
    {
        loop {
            match tokio::time::timeout(Duration::from_secs(5), ws.next()).await? {
                Some(Ok(tungstenite::Message::Text(text))) => return Ok(text.to_string()),
                Some(Ok(tungstenite::Message::Close(frame))) => {
                    return Err(format!("closed: {frame:?}").into());
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e.into()),
                None => return Err("stream ended".into()),
            }
        }
    }

    #[tokio::test]
    async fn paired_owner_reaches_the_hub_with_its_own_ids() -> TestResult {
        let h = harness().await?;
        let mut ws = connect(&h.url, OWNER).await?;
        let hello = serde_json::to_string(&Hello {
            token: h.token.clone(),
        })?;
        ws.send(tungstenite::Message::Text(hello.into())).await?;
        let welcome: Welcome = serde_json::from_str(&next_text(&mut ws).await?)?;
        assert_eq!(welcome.gate, env!("CARGO_PKG_VERSION"));

        let line = Request::new(42, "status", serde_json::json!({})).encode()?;
        ws.send(tungstenite::Message::Text(line.into())).await?;
        let item = HubResponse::decode(&next_text(&mut ws).await?)?;
        assert_eq!(
            item,
            HubResponse {
                id: 42,
                reply: Reply::Item("status".into())
            }
        );
        let ok = HubResponse::decode(&next_text(&mut ws).await?)?;
        assert_eq!(
            ok,
            HubResponse {
                id: 42,
                reply: Reply::Ok(serde_json::json!({"method": "status"}))
            }
        );

        ws.send(tungstenite::Message::Text("not json".into()))
            .await?;
        let bad = HubResponse::decode(&next_text(&mut ws).await?)?;
        assert!(matches!(bad.reply, Reply::Err(ref e) if e.code == "bad_request"));
        Ok(())
    }

    #[tokio::test]
    async fn other_logins_are_refused_before_upgrade() -> TestResult {
        let h = harness().await?;
        match connect(&h.url, "someone@else.com").await {
            Err(tungstenite::Error::Http(response)) => {
                assert_eq!(response.status(), StatusCode::FORBIDDEN);
                Ok(())
            }
            other => Err(format!("expected 403, got {other:?}").into()),
        }
    }

    #[tokio::test]
    async fn unknown_tokens_are_closed_unpaired() -> TestResult {
        let h = harness().await?;
        let mut ws = connect(&h.url, OWNER).await?;
        let hello = serde_json::to_string(&Hello {
            token: "guess".into(),
        })?;
        ws.send(tungstenite::Message::Text(hello.into())).await?;
        match tokio::time::timeout(Duration::from_secs(5), ws.next()).await? {
            Some(Ok(tungstenite::Message::Close(Some(frame)))) => {
                assert_eq!(u16::from(frame.code), UNPAIRED);
                Ok(())
            }
            other => Err(format!("expected close {UNPAIRED}, got {other:?}").into()),
        }
    }
}
