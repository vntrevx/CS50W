//! The browser surface: methods outside it never reach the hub, and a paired token does not make
//! a process inside a hosted session the owner.

use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as ClientMessage;

use super::*;

async fn hello(h: &Harness) -> TestResult<WebSocketStream<MaybeTlsStream<TcpStream>>> {
    let mut ws = connect(h, &[OWNER_LOGIN]).await?;
    let hello = serde_json::to_string(&Hello {
        token: h.token.clone(),
    })?;
    ws.send(ClientMessage::Text(hello.into())).await?;
    Ok(ws)
}

async fn request(ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>, id: u64, method: &str, params: Value) -> TestResult<HubResponse> {
    let line = Request::new(id, method, params).encode()?;
    ws.send(ClientMessage::Text(line.into())).await?;
    let response = HubResponse::decode(&next_text(ws).await?)?;
    assert_eq!(response.id, id);
    Ok(response)
}

#[tokio::test]
async fn methods_outside_the_surface_are_refused_before_the_hub() -> TestResult {
    let (h, hub) = harness_with_hub(Exposure::Tailnet).await?;
    let mut ws = hello(&h).await?;
    serde_json::from_str::<Welcome>(&next_text(&mut ws).await?)?;

    for (id, method, params, code) in [
        (1, "hub.stop", json!({}), proto::web::NOT_ALLOWED),
        (2, "config.reload", json!({}), proto::web::NOT_ALLOWED),
        (3, "slack.upload", json!({"channel": "c", "file": "/etc/passwd"}), proto::web::NOT_ALLOWED),
        (4, "web.peer", json!({"pids": [1]}), proto::web::NOT_ALLOWED),
        (5, "lane", json!({"op": "open", "brief": "x"}), proto::web::NOT_ALLOWED),
        (6, "lead.send", json!({"text": "hi", "owner": true}), proto::web::BAD_REQUEST),
        (7, "lead.answer", json!({"dialog":"d","answer":{"value":"Approve Once"}}), proto::web::NOT_ALLOWED),
        (8, "lane", json!({"op":"answer","key":"w-1","dialog":"d","answer":{"value":"Deny"}}), proto::web::NOT_ALLOWED),
        (9, "web.dialogs", json!({}), proto::web::NOT_ALLOWED),
        (10, "web.approval.decide", json!({"ticket":"ab".repeat(16),"decision":"always"}), proto::web::BAD_REQUEST),
        (12, "lead.status", json!({}), proto::web::NOT_ALLOWED),
        (13, "limits", json!({"refresh": true}), proto::web::NOT_ALLOWED),
        (14, "lead.start", json!({"fresh": true}), proto::web::NOT_ALLOWED),
        (15, "lead.interrupt", json!({}), proto::web::NOT_ALLOWED),
        (16, "job.run", json!({"name": "backup", "request_id": "r"}), proto::web::NOT_ALLOWED),
        (17, "job.enable", json!({"name": "backup", "ack": true}), proto::web::NOT_ALLOWED),
        (18, "web.job.enable", json!({"name": "backup", "ack": true}), proto::web::BAD_REQUEST),
    ] {
        let response = request(&mut ws, id, method, params).await?;
        assert!(
            matches!(&response.reply, Reply::Err(e) if e.code == code),
            "{method}: {response:?}"
        );
    }
    // None of them opened a hub connection.
    assert!(
        tokio::time::timeout(Duration::from_millis(200), hub.accept())
            .await
            .is_err()
    );

    // An admitted call still goes through on the same socket.
    fake_hub(hub);
    let response = request(&mut ws, 11, "web.limits", json!({})).await?;
    assert_eq!(response.reply, Reply::Item("web.limits".into()));
    Ok(())
}

#[tokio::test]
async fn a_session_process_with_a_valid_token_is_closed_unpaired() -> TestResult {
    for exposure in [Exposure::Tailnet, Exposure::Local] {
        // This scenario starts *after* the OS has identified a local socket. Otherwise on
        // macOS the native classifier returns Unverified and never asks the session proof.
        let proof = Proof::Fixed { local_inode: Some(1), outside_sessions: false };
        let (h, hub) = harness_with_proof(exposure, None, proof).await?;
        fake_hub(hub);
        let mut ws = hello(&h).await?;
        match tokio::time::timeout(Duration::from_secs(5), ws.next()).await? {
            Some(Ok(ClientMessage::Close(Some(frame)))) => {
                assert_eq!(u16::from(frame.code), UNPAIRED);
            }
            other => return Err(format!("expected close {UNPAIRED}, got {other:?}").into()),
        }
    }
    Ok(())
}

/// The real proof asks the hub; a hub that answers `owner: false`, or does not know the method,
/// keeps the connection out.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_hub_decides_whether_a_local_process_is_the_owner() -> TestResult {
    for (answer, admitted) in [
        (json!({"ok": {"owner": true}}), true),
        (json!({"ok": {"owner": false}}), false),
        (json!({"err": {"code": "unknown_method", "message": "no"}}), false),
    ] {
        let (h, hub) = harness_with_proof(Exposure::Tailnet, None, Proof::hub()).await?;
        let mut ws = hello(&h).await?;
        let (stream, _) = tokio::time::timeout(Duration::from_secs(5), hub.accept()).await??;
        let mut wire = BufReader::new(stream);
        let mut line = String::new();
        wire.read_line(&mut line).await?;
        let peer = Request::decode(&line)?;
        assert_eq!(peer.method, proto::web::PEER);
        assert_eq!(peer.params, json!({"pids": [std::process::id()]}));
        let mut reply = answer.clone();
        reply["v"] = json!(VERSION);
        reply["id"] = json!(peer.id);
        wire.get_mut().write_all(format!("{reply}\n").as_bytes()).await?;
        let first = tokio::time::timeout(Duration::from_secs(5), ws.next()).await?;
        match (first, admitted) {
            (Some(Ok(ClientMessage::Text(text))), true) => {
                serde_json::from_str::<Welcome>(&text)?;
            }
            (Some(Ok(ClientMessage::Close(Some(frame)))), false) => {
                assert_eq!(u16::from(frame.code), UNPAIRED);
            }
            (other, _) => return Err(format!("{answer}: unexpected {other:?}").into()),
        }
    }
    Ok(())
}
