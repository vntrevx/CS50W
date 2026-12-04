mod backpressure;
mod embedded;
mod lead_watch;
mod read_projection;
mod static_web;
mod surface;

use super::*;
use axum::http::{HeaderValue, StatusCode};
use proto::{MAX_LINE, Reply, Response as HubResponse};
use std::error::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixListener};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
const OWNER: &str = "owner@example.com";
const OWNER_LOGIN: (&str, &str) = (access::LOGIN_HEADER, OWNER);
const TAIL_HOST: (&str, &str) = ("host", "gate.tailnet.ts.net");
const TAIL_ORIGIN: &str = "https://gate.tailnet.ts.net";
const INDEX: &[u8] = b"<title>Gate test</title>";
const WASM: &[u8] = b"\0asm\x01\0\0\0";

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
    dir: tempfile::TempDir,
    addr: SocketAddr,
    token: String,
}

enum Exposure {
    Local,
    Tailnet,
    TailnetWeb,
}

async fn harness(exposure: Exposure) -> Result<Harness, Box<dyn Error>> {
    let (harness, listener) = harness_with_hub(exposure).await?;
    fake_hub(listener);
    Ok(harness)
}

async fn harness_with_hub(exposure: Exposure) -> TestResult<(Harness, UnixListener)> {
    harness_with_follow(exposure, None).await
}

async fn harness_with_follow(
    exposure: Exposure,
    follow: Option<Follow>,
) -> TestResult<(Harness, UnixListener)> {
    // The test process is the browser; its own placement is not what these tests exercise.
    let proof = Proof::Fixed { local_inode: None, outside_sessions: true };
    harness_with_proof(exposure, follow, proof).await
}

async fn harness_with_proof(
    exposure: Exposure,
    follow: Option<Follow>,
    proof: Proof,
) -> TestResult<(Harness, UnixListener)> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("hub.sock");
    let hub = UnixListener::bind(&socket)?;
    let tokens = dir.path().join("tokens");
    let token = pair::issue(&tokens)?;
    let web = dir.path().join("public");
    std::fs::create_dir_all(web.join("assets"))?;
    std::fs::write(web.join("index.html"), INDEX)?;
    std::fs::write(web.join("assets/app build.wasm"), WASM)?;
    let mode = match exposure {
        Exposure::Local => Mode::Local(web),
        Exposure::Tailnet => Mode::Tailnet {
            owner: OWNER.into(),
            web_dir: None,
        },
        Exposure::TailnetWeb => Mode::Tailnet {
            owner: OWNER.into(),
            web_dir: Some(web),
        },
    };
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let app = router(addr, Config { socket, tokens }, mode, follow, proof)?;
    tokio::spawn(serve_listener(listener, app));
    Ok((Harness { dir, addr, token }, hub))
}

async fn connect(
    h: &Harness,
    headers: &[(&'static str, &str)],
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, tungstenite::Error> {
    let mut request = format!("ws://{}/ws", h.addr).into_client_request()?;
    for &(name, value) in headers {
        let value = HeaderValue::from_str(value).map_err(axum::http::Error::from)?;
        request.headers_mut().insert(name, value);
    }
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
async fn paired_browser_or_owner_reaches_the_hub_with_its_own_ids() -> TestResult {
    let tailnet = harness(Exposure::Tailnet).await?;
    let tailnet_web = harness(Exposure::TailnetWeb).await?;
    let local = harness(Exposure::Local).await?;
    let loopback = format!("http://{}", tailnet.addr);
    let localhost = format!("localhost:{}", local.addr.port());
    let local_origin = format!("http://{localhost}");

    for (h, headers) in [
        (&tailnet, &[OWNER_LOGIN][..]),
        (&tailnet, &[OWNER_LOGIN, ("origin", loopback.as_str())]),
        (
            &tailnet_web,
            &[OWNER_LOGIN, TAIL_HOST, ("origin", TAIL_ORIGIN)],
        ),
        (
            &local,
            &[
                ("host", localhost.as_str()),
                ("origin", local_origin.as_str()),
            ],
        ),
    ] {
        let mut ws = connect(h, headers).await?;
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
        assert!(matches!(&bad.reply, Reply::Err(e) if e.code == "bad_request"));
    }
    Ok(())
}

#[tokio::test]
async fn unauthorized_logins_and_cross_origin_browsers_are_refused_before_upgrade() -> TestResult {
    let tailnet = harness(Exposure::TailnetWeb).await?;
    let local = harness(Exposure::Local).await?;
    let local_https = format!("https://{}", local.addr);
    let local_wrong_port = format!("http://{}:0", local.addr.ip());
    let rebound_host = format!("other.example:{}", local.addr.port());
    let rebound_origin = format!("http://{rebound_host}");
    let other_loopback = format!("127.0.0.2:{}", local.addr.port());
    let other_loopback_origin = format!("http://{other_loopback}");
    for (h, headers) in [
        (&tailnet, &[][..]),
        (&tailnet, &[(access::LOGIN_HEADER, "someone@else.com")]),
        (
            &tailnet,
            &[OWNER_LOGIN, TAIL_HOST, ("origin", "https://other.example")],
        ),
        (
            &tailnet,
            &[
                OWNER_LOGIN,
                TAIL_HOST,
                ("origin", "http://gate.tailnet.ts.net:443"),
            ],
        ),
        (&local, &[("origin", "https://other.example")]),
        (&local, &[("origin", "null")]),
        (&local, &[("origin", local_https.as_str())]),
        (&local, &[("origin", local_wrong_port.as_str())]),
        (
            &local,
            &[
                ("host", rebound_host.as_str()),
                ("origin", rebound_origin.as_str()),
            ],
        ),
        (
            &local,
            &[
                ("host", other_loopback.as_str()),
                ("origin", other_loopback_origin.as_str()),
            ],
        ),
    ] {
        match connect(h, headers).await {
            Err(tungstenite::Error::Http(response)) => {
                assert_eq!(response.status(), StatusCode::FORBIDDEN, "{headers:?}");
            }
            other => return Err(format!("expected 403 with {headers:?}, got {other:?}").into()),
        }
    }
    Ok(())
}

#[tokio::test]
async fn unknown_tokens_are_closed_unpaired_even_with_a_login_header() -> TestResult {
    for exposure in [Exposure::Tailnet, Exposure::Local] {
        let h = harness(exposure).await?;
        let mut ws = connect(&h, &[OWNER_LOGIN]).await?;
        let hello = serde_json::to_string(&Hello {
            token: "guess".into(),
        })?;
        ws.send(tungstenite::Message::Text(hello.into())).await?;
        match tokio::time::timeout(Duration::from_secs(5), ws.next()).await? {
            Some(Ok(tungstenite::Message::Close(Some(frame)))) => {
                assert_eq!(u16::from(frame.code), UNPAIRED);
            }
            other => return Err(format!("expected close {UNPAIRED}, got {other:?}").into()),
        }
    }
    Ok(())
}

#[tokio::test]
async fn local_marker_needs_a_local_browser_peer_and_is_never_a_tailnet_token() -> TestResult {
    let local = harness(Exposure::Local).await?;
    let origin = format!("http://{}", local.addr);
    let tail = harness(Exposure::Tailnet).await?;
    for (h, headers, allowed) in [
        // Only Linux identifies the OS user of the real browser socket.
        (&local, vec![("origin", origin.as_str())], cfg!(target_os = "linux")),
        (&local, vec![], false),
        (
            &tail,
            vec![OWNER_LOGIN, TAIL_HOST, ("origin", TAIL_ORIGIN)],
            false,
        ),
    ] {
        let mut ws = connect(h, &headers).await?;
        ws.send(tungstenite::Message::Text(
            serde_json::to_string(&Hello {
                token: "local".into(),
            })?
            .into(),
        ))
        .await?;
        if allowed {
            serde_json::from_str::<Welcome>(&next_text(&mut ws).await?)?;
        } else {
            assert!(
                matches!(ws.next().await, Some(Ok(tungstenite::Message::Close(Some(frame)))) if u16::from(frame.code) == UNPAIRED)
            );
        }
    }
    Ok(())
}
