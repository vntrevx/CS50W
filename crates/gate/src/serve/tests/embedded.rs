use serde_json::json;
use tokio_tungstenite::tungstenite::Message as ClientMessage;

use super::*;

#[tokio::test]
async fn embedded_follow_requires_pairing_and_stops_at_disconnect() -> TestResult {
    let (calls, mut seen) = mpsc::channel(2);
    let follow: Follow = Box::new(move |id, params, out| {
        let (cancelled, open) = oneshot::channel::<()>();
        let admitted = calls.try_send((id, params, cancelled)).is_ok();
        Box::pin(async move {
            let line = json!({"v": VERSION, "id": id, "item": {
                "status": {"phase": "live", "session": {
                    "handle": "lead", "status": "blocked", "last_event": 7
                }},
                "page": {"events": [[7, {"kind": "dialog_opened", "dialog": {
                    "id": "omp-form", "kind": "form", "title": "private form",
                    "html": "<form>private contents</form>"
                }}]], "missed": false}
            }});
            if admitted && out.send(line.to_string()).await.is_ok() {
                let _open = open;
                std::future::pending::<()>().await;
            }
        })
    });
    let (h, hub) = harness_with_follow(Exposure::Tailnet, Some(follow)).await?;
    fake_hub(hub);
    let request = Request::new(42, EVENTS_FOLLOW, Value::Null).encode()?;

    // Even the right Tailnet owner cannot send a follow as their first message.
    let mut unpaired = connect(&h, &[OWNER_LOGIN]).await?;
    unpaired
        .send(ClientMessage::Text(request.clone().into()))
        .await?;
    match tokio::time::timeout(Duration::from_secs(5), unpaired.next()).await? {
        Some(Ok(ClientMessage::Close(Some(frame)))) => assert_eq!(u16::from(frame.code), UNPAIRED),
        other => return Err(format!("expected close {UNPAIRED}, got {other:?}").into()),
    }
    assert!(matches!(
        seen.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    let mut paired = connect(&h, &[OWNER_LOGIN]).await?;
    let hello = serde_json::to_string(&Hello {
        token: h.token.clone(),
    })?;
    paired.send(ClientMessage::Text(hello.into())).await?;
    serde_json::from_str::<Welcome>(&next_text(&mut paired).await?)?;
    paired.send(ClientMessage::Text(request.into())).await?;
    assert_eq!(
        HubResponse::decode(&next_text(&mut paired).await?)?,
        HubResponse {
            id: 42,
            reply: Reply::Item(json!({
                "status": {"phase": "live", "session": {
                    "handle": "lead", "status": "blocked", "last_event": 7
                }},
                "page": {"events": [[7, {"kind": "dialog_opened"}]], "missed": false}
            })),
        },
    );
    let (id, params, mut cancelled) = seen.try_recv()?;
    assert_eq!((id, params), (42, Value::Null));

    // This unrelated request still reaches the Unix-socket hub while follow is open.
    let request = Request::new(43, "status", json!({})).encode()?;
    paired.send(ClientMessage::Text(request.into())).await?;
    assert_eq!(
        HubResponse::decode(&next_text(&mut paired).await?)?,
        HubResponse {
            id: 43,
            reply: Reply::Item(json!("status")),
        },
    );

    drop(paired);
    tokio::time::timeout(Duration::from_secs(5), cancelled.closed()).await?;
    Ok(())
}
