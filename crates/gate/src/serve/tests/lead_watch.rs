use super::*;
use serde_json::{Value, json};
use tokio::net::UnixStream;
use tungstenite::Message as ClientMessage;

type Browser = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub(super) async fn paired(h: &Harness) -> Result<Browser, Box<dyn Error>> {
    let mut ws = connect(h, &[OWNER_LOGIN]).await?;
    let hello = serde_json::to_string(&Hello {
        token: h.token.clone(),
    })?;
    ws.send(ClientMessage::Text(hello.into())).await?;
    serde_json::from_str::<Welcome>(&next_text(&mut ws).await?)?;
    Ok(ws)
}

pub(super) async fn send(ws: &mut Browser, id: u64, method: &str, params: Value) -> TestResult {
    let request = Request::new(id, method, params).encode()?;
    ws.send(ClientMessage::Text(request.into())).await?;
    Ok(())
}

pub(super) async fn reply(ws: &mut Browser, id: u64) -> Result<Reply, Box<dyn Error>> {
    let response = HubResponse::decode(&next_text(ws).await?)?;
    assert_eq!(response.id, id);
    Ok(response.reply)
}

pub(super) struct Call {
    pub(super) request: Request,
    wire: BufReader<UnixStream>,
}

impl Call {
    pub(super) async fn accept(listener: &UnixListener) -> TestResult<Self> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (stream, _) = listener.accept().await?;
            let mut wire = BufReader::new(stream);
            let mut line = String::new();
            wire.read_line(&mut line).await?;
            let request = Request::decode(&line)?;
            Ok(Self { request, wire })
        })
        .await?
    }

    pub(super) async fn answer(mut self, value: Value) -> TestResult {
        let line = json!({"v": VERSION, "id": self.request.id, "ok": value});
        self.send_line(&line.to_string()).await
    }

    pub(super) async fn send_line(&mut self, line: &str) -> TestResult {
        self.wire
            .write_all(format!("{line}\n").as_bytes())
            .await?;
        Ok(())
    }
}

pub(super) fn lead_status(last_event: u64) -> Value {
    json!({
        "phase": "live",
        "notice": null,
        "session": {
            "handle": "lead",
            "session_id": "lead-conversation",
            "view": 7,
            "started_ms": 1_765_000_000_000_i64,
            "status": "idle",
            "input_blocked": false,
            "model": "fixture-model",
            "last_event": last_event,
            "activity": "Waiting for input"
        }
    })
}

#[tokio::test]
async fn web_lead_status_projects_readiness_and_cursor_without_dialogs() -> TestResult {
    let (h, hub) = harness_with_hub(Exposure::Tailnet).await?;
    let mut ws = paired(&h).await?;
    let cursor = u64::MAX - 12;
    let mut upstream = lead_status(cursor);
    upstream["session"]["input_blocked"] = json!(true);
    upstream["tools"] = json!([{"name": "fixture", "schema": {"type": "object"}}]);
    upstream["session"]["dialogs"] = json!([{
        "id": "omp-dialog",
        "kind": "form",
        "title": "private form",
        "html": "<form>private contents</form>"
    }]);

    send(&mut ws, 29, LEAD_STATUS, Value::Null).await?;
    let compact = Call::accept(&hub).await?;
    assert_eq!(compact.request.method, "lead.status");
    assert_eq!(compact.request.id, 29);
    assert_eq!(compact.request.params, json!({}));
    compact.answer(upstream).await?;
    assert_eq!(
        reply(&mut ws, 29).await?,
        Reply::Ok(json!({
            "phase": "live",
            "session": {
                "handle": "lead",
                "session_id": "lead-conversation",
                "view": 7,
                "started_ms": 1_765_000_000_000_i64,
                "status": "idle",
                "input_blocked": true,
                "model": "fixture-model",
                "last_event": cursor
            }
        })),
    );
    Ok(())
}

#[tokio::test]
async fn two_paired_browsers_refresh_from_one_lead_status_read() -> TestResult {
    let (h, hub) = harness_with_hub(Exposure::Tailnet).await?;
    let (mut left, mut right) = tokio::try_join!(paired(&h), paired(&h))?;
    tokio::try_join!(
        send(&mut left, 11, LEAD_WATCH, json!({})),
        send(&mut right, 41, LEAD_WATCH, json!({})),
    )?;

    let baseline = Call::accept(&hub).await?;
    assert_eq!(baseline.request.method, "lead.status");
    baseline.answer(lead_status(10)).await?;
    // Neither browser gets its initial refresh until it has a baseline; only one read is served.
    let (left_item, right_item) = tokio::try_join!(reply(&mut left, 11), reply(&mut right, 41))?;
    assert_eq!(
        (left_item, right_item),
        (Reply::Item(true.into()), Reply::Item(true.into()))
    );

    send(
        &mut left,
        12,
        "lead.send",
        json!({"text": "Fixture prompt"}),
    )
    .await?;
    let first = Call::accept(&hub).await?;
    let second = Call::accept(&hub).await?;
    let (send_call, changed_status) = if first.request.method == "lead.send" {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(send_call.request.method, "lead.send");
    assert_eq!(changed_status.request.method, "lead.status");
    changed_status.answer(lead_status(11)).await?;
    // The hub has not completed lead.send, but both sockets must already see the change.
    let (left_item, right_item) = tokio::try_join!(reply(&mut left, 11), reply(&mut right, 41))?;
    assert_eq!(
        (left_item, right_item),
        (Reply::Item(true.into()), Reply::Item(true.into()))
    );
    send_call.answer(json!({"accepted": true})).await?;
    assert_eq!(
        reply(&mut left, 12).await?,
        Reply::Ok(json!({"accepted": true}))
    );
    Ok(())
}

#[tokio::test]
async fn malformed_and_duplicate_lead_watches_get_typed_errors() -> TestResult {
    let (h, hub) = harness_with_hub(Exposure::Tailnet).await?;
    let mut ws = paired(&h).await?;

    send(&mut ws, 1, LEAD_WATCH, json!({"after": 9})).await?;
    assert!(matches!(reply(&mut ws, 1).await?, Reply::Err(e) if e.code == "bad_request"));

    send(&mut ws, 2, LEAD_WATCH, Value::Null).await?;
    let baseline = Call::accept(&hub).await?;
    assert_eq!(baseline.request.method, "lead.status");
    baseline.answer(lead_status(10)).await?;
    assert_eq!(reply(&mut ws, 2).await?, Reply::Item(true.into()));

    send(&mut ws, 3, LEAD_WATCH, json!({})).await?;
    assert!(matches!(reply(&mut ws, 3).await?, Reply::Err(e) if e.code == "duplicate_watch"));
    Ok(())
}

#[tokio::test]
async fn telemetry_only_changes_leave_the_watch_at_heartbeat() -> TestResult {
    let (h, hub) = harness_with_hub(Exposure::Tailnet).await?;
    let mut ws = paired(&h).await?;
    send(&mut ws, 8, LEAD_WATCH, json!({})).await?;
    let baseline = Call::accept(&hub).await?;
    assert_eq!(baseline.request.method, "lead.status");
    baseline.answer(lead_status(10)).await?;
    assert_eq!(reply(&mut ws, 8).await?, Reply::Item(true.into()));

    let mut telemetry = lead_status(10);
    telemetry["session"]["activity"] = json!("Updated token usage");
    let item = reply(&mut ws, 8);
    tokio::pin!(item);
    loop {
        tokio::select! {
            response = &mut item => {
                assert_eq!(response?, Reply::Item(false.into()));
                return Ok(());
            }
            read = Call::accept(&hub) => {
                let read = read?;
                assert_eq!(read.request.method, "lead.status");
                read.answer(telemetry.clone()).await?;
            }
        }
    }
}

#[tokio::test]
async fn outage_and_same_status_recovery_both_trigger_refresh() -> TestResult {
    let (h, hub) = harness_with_hub(Exposure::Tailnet).await?;
    let mut ws = paired(&h).await?;
    send(&mut ws, 17, LEAD_WATCH, json!({})).await?;
    let baseline = Call::accept(&hub).await?;
    assert_eq!(baseline.request.method, "lead.status");
    baseline.answer(lead_status(4)).await?;
    assert_eq!(reply(&mut ws, 17).await?, Reply::Item(true.into()));

    let failed = Call::accept(&hub).await?;
    assert_eq!(failed.request.method, "lead.status");
    drop(failed);
    assert_eq!(reply(&mut ws, 17).await?, Reply::Item(true.into()));

    let recovered = Call::accept(&hub).await?;
    assert_eq!(recovered.request.method, "lead.status");
    recovered.answer(lead_status(4)).await?;
    assert_eq!(reply(&mut ws, 17).await?, Reply::Item(true.into()));
    Ok(())
}
