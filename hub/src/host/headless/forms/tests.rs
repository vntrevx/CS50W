use std::future::{Future as _, poll_fn};
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use super::*;
use crate::host::testing::{Fake, spec};
use crate::host::{Control, SessionEvent};

const WIRE: &str = "extension_ui_response";

fn request(id: &str, method: &str, payload: Value) -> Value {
    let mut frame = payload;
    frame["type"] = json!("extension_ui_request");
    frame["id"] = json!(id);
    frame["method"] = json!(method);
    frame
}

async fn opened(fake: &Fake, session: &Session, frame: Value) {
    let mut events = session.subscribe();
    let id = frame["id"].as_str().unwrap().to_owned();
    fake.push(frame);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if matches!(events.recv().await.unwrap().1, SessionEvent::DialogOpened { dialog } if dialog.id == id) {
                break;
            }
        }
    }).await.unwrap();
}

fn card(session: &Session, config: &Config, kind: &str) -> Value {
    session.forms(&session.snapshot(), config, 16).cards.iter().find_map(|card| {
        let value = serde_json::to_value(card).unwrap();
        (value["kind"] == kind).then_some(value)
    }).unwrap()
}

fn opt_in() -> Arc<Config> {
    Arc::new(crate::config::parse("[web]\nform_auto_answer = true\nform_default_after = '1s'\n").unwrap())
}

async fn owner(session: &Session, config: &watch::Receiver<Arc<Config>>, ticket: &str, answer: Value) -> Result<(), FormRefusal> {
    let answer = serde_json::from_value::<FormAnswer>(answer).unwrap();
    session.respond_form(&session.snapshot(), ticket, FormReply::Owner(&answer), config, || Some(())).await
}

#[tokio::test]
async fn owner_codes_map_to_native_html_values_and_invalid_input_does_not_consume() {
    let fake = Fake::start();
    let (session, _) = fake.bind(spec("html", None)).await.unwrap();
    let (_settings, config) = watch::channel(Arc::new(Config::default()));
    opened(&fake, &session, request("native-id", "form", json!({"html": concat!(
        "<form><p>Preferences</p><label>Shade <select name='shade'><option value='blue-code' selected>Blue</option><option value='light-code'>Light</option></select></label>",
        "<label for='sz'>Size</label><input id='sz' type='number' name='sz_native' min='2' max='22' required>",
        "<label>Note <textarea name='note_native'>Initial text</textarea></label></form>"
    )}))).await;
    let visible = card(&session, &config.borrow(), "form");
    let browser = visible.to_string();
    for private in ["<form", "native-id", "blue-code", "sz_native", "note_native"] {
        assert!(!browser.contains(private), "projection leaked {private}");
    }
    assert_eq!(visible["fields"][1]["label"], "Size");
    assert_eq!(visible["fields"][2]["text"], "Initial text");
    let ticket = visible["ticket"].as_str().unwrap();
    assert_eq!(owner(&session, &config, ticket, json!({"action":"submit", "fields":[{"selected":[0]}, {"text":"23"}, {}]})).await, Err(FormRefusal::Invalid));
    owner(&session, &config, ticket, json!({"action":"submit", "fields":[{"selected":[1]}, {"text":"22"}, {"text":""}]})).await.unwrap();
    session.refresh().await.unwrap();
    assert_eq!(fake.seen(WIRE), [json!({"type":WIRE,"id":"native-id","data":{"shade":"light-code","sz_native":"22","note_native":""}})]);
}

#[tokio::test]
async fn ordinary_prompt_answers_preserve_kind_and_ask_question_order() {
    let fake = Fake::start();
    let (session, _) = fake.bind(spec("kinds", None)).await.unwrap();
    let (_settings, config) = watch::channel(Arc::new(Config::default()));
    let cases = [
        ("select", json!({"title":"Choose a color", "options":["Red","Blue"], "optionDetails":[{}, {"description":"A cool shade"}]}),
            json!({"action":"submit", "fields":[{"selected":[1]}]}), json!({"value":"Blue"})),
        ("confirm", json!({"title":"Use compact layout?"}),
            json!({"action":"confirm", "confirmed":false}), json!({"confirmed":false})),
        ("input", json!({"title":"Enter a nickname", "secret":false}),
            json!({"action":"submit", "fields":[{"text":"Korean display name: 새"}]}), json!({"value":"Korean display name: 새"})),
        ("editor", json!({"title":"Edit the caption", "prefill":"initial"}),
            json!({"action":"submit", "fields":[{}]}), json!({"value":""})),
        ("ask", json!({"questions":[
            {"id":"q1", "question":"Which colors?", "multi":true, "options":[{"label":"Red"},{"label":"Blue"}]},
            {"id":"q2", "question":"What is the title?", "options":[]}
        ]}), json!({"action":"submit", "fields":[{"selected":[1], "text":"Green"},{"text":"A boat"}]}),
            json!({"answers":[{"id":"q1","selectedOptions":["Blue"],"customInput":"Green"},{"id":"q2","selectedOptions":[],"customInput":"A boat"}]})),
    ];
    let mut expected = Vec::new();
    for (kind, frame, answer, mut native) in cases {
        opened(&fake, &session, request(kind, kind, frame)).await;
        let visible = card(&session, &config.borrow(), kind);
        if kind == "select" {
            assert_eq!(visible["fields"][0]["options"][1]["detail"], "A cool shade");
        }
        owner(&session, &config, visible["ticket"].as_str().unwrap(), answer).await.unwrap();
        native["id"] = json!(kind);
        native["type"] = json!(WIRE);
        expected.push(native);
    }
    session.refresh().await.unwrap();
    assert_eq!(fake.seen(WIRE), expected);
}

#[tokio::test]
async fn sensitive_permission_spend_and_unknown_html_are_local_only() {
    let fake = Fake::start();
    let (session, _) = fake.bind(spec("local-only", None)).await.unwrap();
    let hidden = [
        request("credential", "input", json!({"title":"Name", "secret":true})),
        request("account", "editor", json!({"title":"Caption", "prefill":"sk-automaticmask0123456789ABCDEF"})),
        request("grant", "confirm", json!({"title":"May I continue?"})),
        request("spend", "form", json!({"html":"<p>Buy cr&#101;dits</p><input name='quantity'>"})),
        request("hidden", "form", json!({"html":"<input name='invisible' type='hidden' value='no'><input name='quantity'>"})),
        request("unknown", "form", json!({"html":"<script>opaque</script><input name='quantity'>"})),
        request("encoded-markup", "form", json!({"html":"<p>&lt;b&gt;hidden markup&lt;/b&gt;</p><input name='quantity'>"})),
        request("unrepresentable", "form", json!({"html":"<input type='checkbox' name='colors' value='Red' required><input type='checkbox' name='colors' value='Blue'>"})),
        request("attributes", "form", json!({"html":"<form action='/unexpected'><input name='quantity'></form>"})),
        request("preview", "ask", json!({"questions":[{"id":"q", "question":"Pick a color", "options":[{"label":"Blue", "preview":"Authorize this operation"}]}]})),
        request("approval", "select", json!({"title":"Allow tool: bash\nCommand: true", "options":["Approve Once", "Deny"]})),
    ];
    for frame in hidden {
        opened(&fake, &session, frame).await;
    }
    opened(&fake, &session, request("ordinary", "confirm", json!({"title":"Use compact layout?"}))).await;
    let config = Config::default();
    let page = session.forms(&session.snapshot(), &config, 16);
    assert_eq!(page.local_only, 10);
    assert_eq!(page.cards.len(), 1);
    assert_eq!(serde_json::to_value(&page.cards).unwrap()[0]["title"], "Use compact layout?");
    session.refresh().await.unwrap();
    assert!(fake.seen(WIRE).is_empty());
}

#[tokio::test]
async fn same_id_replacement_wins_over_an_answer_waiting_for_the_writer() {
    let fake = Fake::start();
    let (session, _) = fake.bind(spec("reused", None)).await.unwrap();
    let (_settings, config) = watch::channel(Arc::new(Config::default()));
    let prompt = request("same", "confirm", json!({"title":"Use compact layout?"}));
    opened(&fake, &session, prompt.clone()).await;
    let old = card(&session, &config.borrow(), "confirm");
    let answer = FormAnswer::Confirm { confirmed: true };
    let expected = session.snapshot();
    let slot = session.inner.rpc.reserve_send().await.unwrap();
    let mut stale = pin!(session.respond_form(&expected, old["ticket"].as_str().unwrap(), FormReply::Owner(&answer), &config, || Some(())));
    poll_fn(|cx| {
        assert!(stale.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    }).await;
    opened(&fake, &session, prompt).await;
    drop(slot);
    assert_eq!(stale.await, Err(FormRefusal::Stale));
    let fresh = card(&session, &config.borrow(), "confirm");
    owner(&session, &config, fresh["ticket"].as_str().unwrap(), json!({"action":"cancel"})).await.unwrap();
    assert_eq!(owner(&session, &config, fresh["ticket"].as_str().unwrap(), json!({"action":"confirm", "confirmed":true})).await, Err(FormRefusal::Stale));
    session.refresh().await.unwrap();
    assert_eq!(fake.seen(WIRE), [json!({"type":WIRE,"id":"same","cancelled":true})]);
}

#[tokio::test(start_paused = true)]
async fn expiry_and_policy_reload_prevent_stale_or_default_responses() {
    let fake = Fake::start();
    let (session, _) = fake.bind(spec("expiry", None)).await.unwrap();
    let duration_only = Arc::new(crate::config::parse("[web]\nform_default_after = '1s'\n").unwrap());
    let (settings, config) = watch::channel(duration_only);
    let question = |id, text, timeout| request(id, "ask", json!({"timeout":timeout,"questions":[{
        "id":"internal","question":text,"options":[{"label":"Red"},{"label":"Blue"}],"recommended":1
    }]}));
    opened(&fake, &session, question("expired", "Which color?", 500)).await;
    let expired = card(&session, &config.borrow(), "ask");
    tokio::time::advance(Duration::from_millis(501)).await;
    assert_eq!(owner(&session, &config, expired["ticket"].as_str().unwrap(), json!({"action":"cancel"})).await, Err(FormRefusal::Stale));
    opened(&fake, &session, question("ordinary", "Which color?", 10_000)).await;
    let eligible = card(&session, &config.borrow(), "ask");
    let ticket = eligible["ticket"].as_str().unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(session.respond_form(&session.snapshot(), ticket, FormReply::Recommended, &config, || Some(())).await, Err(FormRefusal::Stale));
    settings.send_replace(opt_in());
    session.respond_form(&session.snapshot(), ticket, FormReply::Recommended, &config, || Some(())).await.unwrap();
    opened(&fake, &session, question("ambiguous", "Which environment?", 10_000)).await;
    let ambiguous = card(&session, &config.borrow(), "ask");
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(session.respond_form(&session.snapshot(), ambiguous["ticket"].as_str().unwrap(), FormReply::Recommended, &config, || Some(())).await, Err(FormRefusal::Stale));
    session.refresh().await.unwrap();
    assert_eq!(fake.seen(WIRE), [json!({"type":WIRE,"id":"ordinary","answers":[{"id":"internal","selectedOptions":["Blue"]}]})]);
}
