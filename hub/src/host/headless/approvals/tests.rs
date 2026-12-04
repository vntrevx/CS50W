use std::future::{Future as _, poll_fn};
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use super::*;
use crate::host::testing::{Fake, spec};
use crate::host::{Control, SessionEvent};

const EVAL: &str = "Allow tool: eval\nLanguage: javascript\nCode:\nconsole.log('<b>hi</b>')";
const BASH: &str = "Allow tool: bash\nCommand: printf 'done'";
const WIRE: &str = "extension_ui_response";

fn request(id: &str, title: &str) -> Value {
    json!({"type": "extension_ui_request", "id": id, "method": "select", "title": title,
        "options": ["Approve Once", "Approve for this session", "Deny"]})
}

async fn opened(fake: &Fake, session: &Session, frame: Value) {
    let mut events = session.subscribe();
    let id = frame["id"].as_str().unwrap().to_owned();
    fake.push(frame);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if matches!(events.recv().await.unwrap().1, SessionEvent::DialogOpened { dialog } if dialog.id == id) {
                // The event is emitted just before its corresponding snapshot, under one lock.
                let mut snapshots = session.states();
                snapshots.wait_for(|s| s.dialogs.iter().any(|d| d.id == id)).await.unwrap();
                break;
            }
        }
    }).await.unwrap();
}

fn enabled() -> Arc<Config> {
    Arc::new(crate::config::parse("[web]\nremote_approvals = true\n").unwrap())
}

fn listed(session: &Session, config: &Config) -> Vec<Approval> {
    session.approvals(&session.snapshot(), config, 16)
}

#[tokio::test]
async fn approval_config_reload_blocks_an_already_listed_ticket() {
    let fake = Fake::start();
    let (session, _) = fake.bind(spec("policy", None)).await.unwrap();
    let (settings, config) = watch::channel(enabled());
    opened(&fake, &session, request("d1", BASH)).await;
    let ticket = listed(&session, &config.borrow()).pop().unwrap().ticket;
    let snapshot = session.snapshot();

    for (policy, refusal) in [
        ("[web]\nremote_approvals = false", Refusal::Disabled),
        ("[web]\nremote_approvals = true\n[sessions]\nspend_phrases = ['printf']", Refusal::Stale),
    ] {
        settings.send_replace(Arc::new(crate::config::parse(policy).unwrap()));
        assert!(listed(&session, &config.borrow()).is_empty());
        assert_eq!(session.decide_approval(&snapshot, &ticket, Decision::ApproveOnce, &config, || Some(())).await, Err(refusal));
    }
    settings.send_replace(enabled());
    session.decide_approval(&snapshot, &ticket, Decision::Deny, &config, || Some(())).await.unwrap();
    session.refresh().await.unwrap();
    assert_eq!(fake.seen(WIRE), [json!({"type": WIRE, "id": "d1", "value": "Deny"})]);
}

#[tokio::test]
async fn the_browser_does_not_receive_partial_sensitive_or_unrecognized_operations() {
    let fake = Fake::start();
    let (session, _) = fake.bind(spec("projection", None)).await.unwrap();
    let hidden = [
        request("spend", "Allow tool: bash\nCommand: account apply coupon"),
        request("sensitive", "Allow tool: eval\nLanguage: javascript\nCode:\nx('sk-0123456789abcdefABCDEF0123456789')"),
        request("spoof", "Allow tool: unknown\nCommand: printf 'ok'\nAllow tool: eval"),
        request("omitted", "Allow tool: eval\nLanguage: javascript\nCode:\nconsole.log(1)[…200ch elided…]"),
        request("large", &format!("Allow tool: bash\nCommand: printf '{}'", "x".repeat(4096))),
        request("invisible", "Allow tool: bash\nCommand: printf 'a\u{202e}b'"),
        json!({"type": "extension_ui_request", "id": "secret", "method": "select", "title": EVAL, "options": ["Approve", "Deny"], "secret": true}),
        json!({"type": "extension_ui_request", "id": "choice", "method": "select", "title": EVAL, "options": ["Approve", "Approve Once", "Deny"]}),
        json!({"type": "extension_ui_request", "id": "form", "method": "form", "title": EVAL, "html": "<b>don't publish</b>"}),
    ];
    for event in hidden {
        fake.push(event);
    }
    fake.push(request("sh-safe", BASH));
    opened(&fake, &session, request("eval-safe", EVAL)).await;
    let approvals = listed(&session, &enabled());
    let expected = [
        ("Allow tool: bash", "Command: printf 'done'"),
        ("Allow tool: eval", "Language: javascript\nCode:\nconsole.log('<b>hi</b>')"),
    ];
    assert_eq!(approvals.len(), expected.len());
    for (card, (title, message)) in approvals.into_iter().zip(expected) {
        let ticket = &card.ticket;
        let expected = json!({"ticket": ticket, "title": title, "message": message});
        assert_eq!(serde_json::to_value(&card).unwrap(), expected);
        assert!(!serde_json::to_string(&*session.snapshot()).unwrap().contains(ticket));
        assert!(!serde_json::to_string(&session.events_after(0, 40)).unwrap().contains(ticket));
    }
}

#[tokio::test]
async fn replacement_while_waiting_to_write_invalidates_the_old_browser_ticket() {
    let fake = Fake::start();
    let (session, _) = fake.bind(spec("replacement", None)).await.unwrap();
    let (_settings, config) = watch::channel(enabled());
    let frame = request("reused", EVAL);
    opened(&fake, &session, frame.clone()).await;
    let ticket = listed(&session, &config.borrow()).pop().unwrap().ticket;
    let expected = session.snapshot();

    let slot = session.inner.rpc.reserve_send().await.unwrap();
    let mut stale = pin!(session.decide_approval(&expected, &ticket, Decision::ApproveOnce, &config, || Some(())));
    poll_fn(|cx| {
        assert!(stale.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    }).await;
    opened(&fake, &session, frame).await;
    drop(slot);
    assert_eq!(stale.await, Err(Refusal::Stale));
    let fresh = listed(&session, &config.borrow()).pop().unwrap().ticket;
    assert_ne!(fresh, ticket);

    session.decide_approval(&expected, &fresh, Decision::Deny, &config, || Some(())).await.unwrap();
    session.refresh().await.unwrap();
    assert_eq!(fake.seen(WIRE), [json!({"type": WIRE, "id": "reused", "value": "Deny"})]);
}

#[tokio::test]
async fn browser_tabs_and_native_answer_can_only_deliver_one_decision() {
    let fake = Fake::start();
    let (session, _) = fake.bind(spec("race", None)).await.unwrap();
    let (_settings, config) = watch::channel(enabled());
    opened(&fake, &session, request("op", EVAL)).await;
    let expected = session.snapshot();
    let ticket = listed(&session, &config.borrow()).pop().unwrap().ticket;
    let cli = json!({"value": "Deny"});
    let id = fake.session_id();

    let slot = session.inner.rpc.reserve_send().await.unwrap();
    let mut first = pin!(session.decide_approval(&expected, &ticket, Decision::ApproveOnce, &config, || Some(())));
    poll_fn(|cx| {
        assert!(first.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    }).await;
    let (tab, native) = tokio::join!(
        session.decide_approval(&expected, &ticket, Decision::Deny, &config, || Some(())),
        session.answer(&id, "op", &cli),
    );
    assert_eq!(tab, Err(Refusal::Busy));
    assert!(native.is_err());
    drop(slot);
    first.await.unwrap();
    assert_eq!(session.decide_approval(&expected, &ticket, Decision::Deny, &config, || Some(())).await, Err(Refusal::Stale));
    assert!(listed(&session, &config.borrow()).is_empty());
    session.refresh().await.unwrap();
    assert_eq!(fake.seen(WIRE), [json!({"type": WIRE, "id": "op", "value": "Approve Once"})]);
}
