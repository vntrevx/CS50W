use serde_json::json;

use super::lead_watch::{Call, lead_status, paired, reply, send};
use super::*;

#[tokio::test]
async fn browser_lead_event_replay_and_proxied_follow_keep_cursor_after_redaction() -> TestResult {
    let (h, hub) = harness_with_hub(Exposure::Tailnet).await?;
    let mut ws = paired(&h).await?;
    let last = u64::MAX - 3;
    let page = json!({"events": [
        [last - 3, {"kind": "dialog_opened", "dialog": {
            "kind": "approval", "id": "omp-approval", "title": "private title",
            "message": "private message", "options": ["Approve Once", "Deny"],
            "ticket": "22222222222222222222222222222222"
        }}],
        [last - 2, {"kind": "message", "role": "assistant", "text": "Visible answer"}],
        [last - 1, {"kind": "spend_offer", "title": "<private offer>", "count": 1}],
        [last, {"kind": "dialog_closed", "id": "omp-approval"}]
    ], "missed": true});
    let visible = json!({"events": [
        [last - 3, {"kind": "dialog_opened"}],
        [last - 2, {"kind": "message", "role": "assistant", "text": "Visible answer"}],
        [last - 1, {"kind": "spend_offer", "count": 1}],
        [last, {"kind": "dialog_closed"}]
    ], "missed": true});

    send(&mut ws, 31, proto::web::LEAD_EVENTS, json!({"after": last - 5})).await?;
    let mut replay = Call::accept(&hub).await?;
    assert_eq!(replay.request.params["after"], last - 5);
    // The sensitive fields and kinds need not be written as literal ASCII by the producer.
    let escaped = json!({"v": VERSION, "id": 31, "ok": page})
        .to_string()
        .replace(r#""dialog"#, r#""\u0064ialog"#)
        .replace(r#""spend_offer"#, r#""\u0073pend_offer"#);
    replay.send_line(&escaped).await?;
    assert_eq!(reply(&mut ws, 31).await?, Reply::Ok(visible.clone()));

    send(&mut ws, 32, EVENTS_FOLLOW, json!({})).await?;
    let mut follow = Call::accept(&hub).await?;
    let status = lead_status(last);
    let mut upstream_status = status.clone();
    upstream_status["session"]["dialogs"] = json!([{"id": "omp-approval"}]);
    let draft = json!({"id": 3, "text": "Draft answer", "message": "web:lead/23"});
    let item = json!({"v": VERSION, "id": 32, "item": {
        "status": upstream_status, "page": page, "draft": draft
    }});
    follow.send_line(&item.to_string()).await?;
    assert_eq!(
        reply(&mut ws, 32).await?,
        Reply::Item(json!({"status": status, "page": visible, "draft": draft}))
    );

    // A closure has only the kind and OMP ID. It must be recognized without an opening.
    let status = lead_status(last + 1);
    let closed = json!({"v": VERSION, "id": 32, "item": {
        "status": status, "page": {"events": [[last + 1,
            {"kind": "dialog_closed", "id": "omp-approval"}
        ]], "missed": false}
    }});
    follow.send_line(&closed.to_string()).await?;
    assert_eq!(
        reply(&mut ws, 32).await?,
        Reply::Item(json!({
            "status": status, "page": {"events": [[last + 1, {"kind": "dialog_closed"}]],
            "missed": false}
        })),
    );

    // A snapshot update can carry a pending dialog with no numbered events on the page.
    let mut upstream_status = status.clone();
    upstream_status["session"]["dialogs"] = json!([{"kind": "form", "html": "<form></form>"}]);
    let empty = json!({"events": [], "missed": false});
    let snapshot = json!({"v": VERSION, "id": 32, "item": {
        "status": upstream_status, "page": empty
    }});
    follow.send_line(&snapshot.to_string()).await?;
    assert_eq!(
        reply(&mut ws, 32).await?,
        Reply::Item(json!({"status": status, "page": empty}))
    );

    // A large ordinary message is forwarded without rewriting its wire representation.
    let text = "ordinary assistant output".repeat(2048);
    let ordinary_item = json!({"status": lead_status(last + 2), "page": {"events": [
        [last + 2, {"kind": "message", "role": "assistant", "text": text}]
    ], "missed": false}});
    let ordinary = format!(r#"{{"v": {VERSION}, "id": 32, "item": {ordinary_item}}}"#);
    follow.send_line(&ordinary).await?;
    assert_eq!(next_text(&mut ws).await?, ordinary);
    Ok(())
}

#[tokio::test]
async fn browser_read_replies_hide_lane_dialogs_and_cancelled_offer_details() -> TestResult {
    let (h, hub) = harness_with_hub(Exposure::Tailnet).await?;
    let mut ws = paired(&h).await?;
    let transcript = json!([{"kind": "assistant", "text": "Lane reply"}]);
    let offer = json!({
        "id": 20, "kind": "session.spend_offer", "job": "hub", "subject": "lead", "at_ms": 40,
        "text": "lead session: spend offer cancelled (1 in 10 minutes): <private title>"
    });
    let hidden_offer = json!({
        "id": 20, "kind": "session.spend_offer", "job": "hub", "subject": "lead", "at_ms": 40,
        "text": "Spend offer cancelled"
    });
    let ordinary_event = json!({"id": 21, "kind": "run.done", "text": "Job completed"});
    for (id, method, params, upstream, visible) in [
        (
            40,
            "lane",
            json!({"op": "read", "key": "fixture"}),
            json!({"dialogs": [{"id": "omp-form", "title": "private lane form",
                "html": "<form>private lane contents</form>"}], "status": "blocked",
                "goal": null, "entries": transcript}),
            json!({"status": "blocked", "goal": null, "entries": transcript}),
        ),
        (
            41,
            "events.since",
            json!({"after": 19}),
            json!({"events": [offer, ordinary_event], "more": 21}),
            json!({"events": [hidden_offer, ordinary_event], "more": 21}),
        ),
    ] {
        send(&mut ws, id, method, params).await?;
        Call::accept(&hub).await?.answer(upstream).await?;
        assert_eq!(reply(&mut ws, id).await?, Reply::Ok(visible), "{method}");
    }
    Ok(())
}
