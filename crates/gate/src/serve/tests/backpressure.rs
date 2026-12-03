//! Limits at the hub boundary: an oversized hub line fails only its own request, and a full
//! response queue stops the relay from draining the hub socket.

use std::io::ErrorKind;

use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as ClientMessage;

use super::*;

type Browser = WebSocketStream<MaybeTlsStream<TcpStream>>;

const FLOOD_METHOD: &str = "fixture.flood";
const ECHO_METHOD: &str = "fixture.echo";
/// Stream items in one fixture reply. The kernel socket buffer holds far less than the whole
/// stream, so the writer cannot finish while the relay is blocked on a full queue.
const STREAM_ITEMS: usize = 40;
const ITEM_PAD: usize = 64 * 1024;

async fn paired(h: &Harness) -> TestResult<Browser> {
    let mut ws = connect(h, &[OWNER_LOGIN]).await?;
    let hello = serde_json::to_string(&Hello {
        token: h.token.clone(),
    })?;
    ws.send(ClientMessage::Text(hello.into())).await?;
    serde_json::from_str::<Welcome>(&next_text(&mut ws).await?)?;
    Ok(ws)
}

async fn send(ws: &mut Browser, id: u64, method: &str, params: Value) -> TestResult {
    let request = Request::new(id, method, params).encode()?;
    ws.send(ClientMessage::Text(request.into())).await?;
    Ok(())
}

#[tokio::test]
async fn an_oversized_hub_line_errors_its_request_and_the_browser_keeps_working() -> TestResult {
    let (h, hub) = harness_with_hub(Exposure::Tailnet).await?;
    let mut ws = paired(&h).await?;

    send(&mut ws, 7, FLOOD_METHOD, json!({"mode": "oversize"})).await?;
    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), hub.accept()).await??;
    let (read, mut write) = stream.into_split();
    let mut fixture_lines = BufReader::new(read).lines();
    let line = fixture_lines
        .next_line()
        .await?
        .ok_or("fixture got no first request")?;
    let request = Request::decode(&line)?;
    assert_eq!((request.id, request.method.as_str()), (7, FLOOD_METHOD));

    // One byte past the limit and no newline: the gate must refuse the line from its size alone,
    // while the fixture keeps the socket open until that error has been answered.
    let (release, released) = oneshot::channel::<()>();
    let flood = tokio::spawn(async move {
        let written = write.write_all(&vec![b'x'; MAX_LINE + 1]).await;
        let _ = released.await;
        written
    });

    let error = HubResponse::decode(&next_text(&mut ws).await?)?;
    assert_eq!(error.id, 7);
    let Reply::Err(body) = &error.reply else {
        return Err(format!("expected an error reply, got {:?}", error.reply).into());
    };
    assert_eq!(body.code, "gate");
    assert!(
        body.message.contains(&MAX_LINE.to_string()),
        "error should name the {MAX_LINE}-byte limit: {}",
        body.message
    );

    let _ = release.send(());
    if let Err(e) = flood.await? {
        assert_eq!(
            e.kind(),
            ErrorKind::BrokenPipe,
            "flood write failed unexpectedly: {e}"
        );
    }
    drop(fixture_lines);

    // The refusal belongs to the flooded request only: the same browser still reaches the hub.
    send(&mut ws, 8, ECHO_METHOD, json!({"after": "oversize"})).await?;
    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), hub.accept()).await??;
    let mut fixture = BufReader::new(stream);
    let mut line = String::new();
    fixture.read_line(&mut line).await?;
    let request = Request::decode(&line)?;
    assert_eq!((request.id, request.method.as_str()), (8, ECHO_METHOD));
    assert_eq!(request.params, json!({"after": "oversize"}));
    let ok = json!({"v": VERSION, "id": 8, "ok": {"echo": true}});
    fixture
        .get_mut()
        .write_all(format!("{ok}\n").as_bytes())
        .await?;

    assert_eq!(
        HubResponse::decode(&next_text(&mut ws).await?)?,
        HubResponse {
            id: 8,
            reply: Reply::Ok(json!({"echo": true})),
        }
    );
    Ok(())
}

#[tokio::test]
async fn a_full_response_queue_stops_the_relay_reading_the_hub() -> TestResult {
    let (h, hub) = harness_with_hub(Exposure::Tailnet).await?;
    let socket = h.dir.path().join("hub.sock");
    let request = Request::new(3, "fixture.stream", json!({}));
    let (sender, mut receiver) = mpsc::channel::<String>(RESPONSE_QUEUE);
    let permits = sender.clone();
    let relayed = tokio::spawn(relay(socket, request.clone(), sender));

    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), hub.accept()).await??;
    let mut fixture = BufReader::new(stream);
    let mut line = String::new();
    fixture.read_line(&mut line).await?;
    assert_eq!(Request::decode(&line)?, request);

    let pad = "p".repeat(ITEM_PAD);
    let mut wire = String::new();
    for n in 0..STREAM_ITEMS {
        let item = json!({"v": VERSION, "id": request.id, "item": {"n": n, "pad": pad}});
        wire.push_str(&item.to_string());
        wire.push('\n');
    }
    let terminal = json!({"v": VERSION, "id": request.id, "ok": {"count": STREAM_ITEMS}});
    wire.push_str(&terminal.to_string());
    wire.push('\n');
    let writer = tokio::spawn(async move { fixture.get_mut().write_all(wire.as_bytes()).await });

    // Nothing drains the queue yet, so the relay must stop reading once it is full.
    tokio::time::timeout(Duration::from_secs(5), async {
        while permits.capacity() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(
        !writer.is_finished(),
        "the fixture wrote the whole stream while the queue was full"
    );

    for n in 0..STREAM_ITEMS {
        let line = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
            .await?
            .ok_or("relay closed the queue before the stream ended")?;
        let response = HubResponse::decode(&line)?;
        assert_eq!(response.id, request.id);
        let Reply::Item(item) = response.reply else {
            return Err(
                format!("item {n}: expected a stream item, got {:?}", response.reply).into(),
            );
        };
        assert_eq!(item["n"], json!(n));
        assert_eq!(item["pad"].as_str().map(str::len), Some(ITEM_PAD));
    }
    let line = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
        .await?
        .ok_or("relay closed the queue before the terminal reply")?;
    assert_eq!(
        HubResponse::decode(&line)?,
        HubResponse {
            id: request.id,
            reply: Reply::Ok(json!({"count": STREAM_ITEMS})),
        }
    );

    writer.await??;
    relayed.await?;
    Ok(())
}
