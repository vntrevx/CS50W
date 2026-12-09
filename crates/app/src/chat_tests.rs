use super::super::workspace::{Pending, SEND_UNCERTAIN, Submission};
use super::*;
use crate::ops::{Call, Draft, FileIdentity, Page, PostRef, QuestionRef};
use crate::transcript::{Delivery, Role};
use proto::Reply;
use std::error::Error;

const ME: Role = Role::Owner(Delivery::Accepted);
const SENDING: Role = Role::Owner(Delivery::Sending);
const DOUBT: Role = Role::Owner(Delivery::Uncertain);
const LEAD: Role = Role::Assistant;

#[test]
fn watch_decoder_preserves_legacy_changes_and_requires_a_complete_native_item() {
    let decode = proto::Response::<FollowItem>::decode_with_item;
    assert!(matches!(
        decode(r#"{"v":1,"id":1,"item":false}"#).map(|frame| frame.reply),
        Ok(Reply::Item(FollowItem::Legacy(false)))
    ));
    assert!(matches!(
        decode(r#"{"v":1,"id":1,"item":{"heartbeat":true}}"#).map(|frame| frame.reply),
        Ok(Reply::Item(FollowItem::Heartbeat { heartbeat: true }))
    ));
    assert!(decode(r#"{"v":1,"id":1,"item":{"status":{"phase":"live"}}}"#).is_err());
}

#[test]
fn a_live_blocked_lead_is_not_treated_as_stopped() -> Result<(), serde_json::Error> {
    let stopped = serde_json::from_value(json!({"phase": "stopped"}))?;
    assert_eq!(lead_state(&stopped), LeadState::Stopped);

    for snapshot in [
        json!({"handle": "lead", "status": "blocked"}),
        json!({"handle": "lead", "status": "working", "input_blocked": true}),
    ] {
        let live = serde_json::from_value(json!({"phase": "live", "session": snapshot}))?;
        assert_eq!(lead_state(&live), LeadState::Blocked);
    }
    Ok(())
}

fn post(id: i64, room: &str, kind: &str, text: &str) -> Value {
    json!({"id": id, "room": room, "kind": kind, "text": text})
}

fn reply(text: &str, draft_id: Option<u64>) -> Value {
    json!({"kind": "message", "role": "assistant", "text": text, "truncated": false, "draft_id": draft_id})
}

/// One browser showing a web inbox room and following the Lead stream.
struct Browser {
    workspace: Workspace,
    history: History,
}

impl Browser {
    fn new() -> Self {
        Self {
            workspace: Workspace::new(true),
            history: History::default(),
        }
    }

    /// The hub's answer to a `web.posts` read of `room`.
    fn page(&mut self, room: &str, posts: &[Value]) {
        let call = Call::Posts {
            room: room.into(),
            page: Page::Newest,
        };
        let workspace = &mut self.workspace;
        workspace.board.apply(
            &mut workspace.messages,
            &call,
            Ok(json!({"posts": posts, "next": 0, "prev": 0, "more": false})),
        );
    }

    /// A live Lead stream item reaching the last event, with `draft` as the hub sent it.
    fn follow(&mut self, last: u64, events: &Value, draft: Option<Value>) -> Result<bool, Box<dyn Error>> {
        let mut item = json!({
            "status": {"phase": "live", "session": {
                "handle": "lead", "session_id": "chat", "view": 1,
                "last_event": last, "status": "working"
            }},
            "page": {"events": events, "missed": false}
        });
        if let (Some(draft), Some(item)) = (draft, item.as_object_mut()) {
            item.insert("draft".into(), draft);
        }
        let FollowItem::Update { status, page, draft } = serde_json::from_value(item)? else {
            return Err("expected a native status and event page".into());
        };
        Ok(self.history.follow(&mut self.workspace, status, page, draft)?)
    }

    fn submit(&mut self, request_id: &str, text: &str) {
        let room = self.workspace.board.room.clone();
        self.workspace.sending = true;
        self.workspace
            .messages
            .show_sending(request_id.into(), text);
        self.workspace.record_pending(Pending {
            room,
            draft: Draft { text: text.into(), ..Draft::default() },
            request_id: request_id.into(),
        });
    }

    fn receipt(&mut self, request_id: &str, reply: Reply) {
        self.workspace.accept_send_reply(
            &Submission {
                request_id: request_id.into(),
                room: self.workspace.board.room.clone(),
            },
            reply,
        );
    }

    fn rows(&self) -> Vec<(Role, &str)> {
        self.workspace.messages.rows()
    }
}

#[test]
fn lead_events_alone_never_become_room_messages() -> Result<(), Box<dyn Error>> {
    let mut browser = Browser::new();
    browser.follow(1, &json!([[1, reply("an answer for some other room", None)]]), None)?;
    assert!(browser.rows().is_empty());
    Ok(())
}

#[test]
fn the_live_stream_invalidates_history_only_for_newly_observed_terminal_turns() -> Result<(), Box<dyn Error>> {
    let mut browser = Browser::new();
    let intermediate = json!([[1, {"kind":"turn_ended","will_continue":true,"awaiting":false}]]);
    let finished = json!([[2, {"kind":"turn_ended","will_continue":true,"awaiting":true}]]);
    assert!(!browser.follow(1, &intermediate, None)?);
    assert!(browser.follow(2, &finished, None)?);
    assert!(!browser.follow(2, &finished, None)?);
    Ok(())
}

#[test]
fn a_draft_streams_only_when_it_names_an_owner_post_shown_in_this_room()
-> Result<(), Box<dyn Error>> {
    let draft = |message: Option<&str>| json!({"id": 4, "text": "partial", "message": message});
    for (message, shown) in [
        (None, false),
        (Some("web:design/7"), false),
        (Some("web:home/8"), false),
        (Some("web:home/6"), false),
        (Some("web:home/7"), true),
    ] {
        let mut browser = Browser::new();
        browser.page(
            "home",
            &[post(6, "home", "answer", "earlier"), post(7, "home", "owner", "question")],
        );
        browser.follow(0, &json!([]), Some(draft(message)))?;
        let mut expected = vec![(LEAD, "earlier"), (ME, "question")];
        if shown {
            expected.push((LEAD, "partial"));
        }
        assert_eq!(browser.rows(), expected, "{message:?}");
    }
    Ok(())
}

#[test]
fn the_answer_post_replaces_the_streamed_preview_once() -> Result<(), Box<dyn Error>> {
    let mut browser = Browser::new();
    browser.page("home", &[post(7, "home", "owner", "question")]);
    let draft = json!({"id": 2, "text": "Hel", "message": "web:home/7"});
    browser.follow(0, &json!([]), Some(draft))?;
    browser.follow(2, &json!([[2, reply("Hello", Some(2))]]), Some(Value::Null))?;
    assert_eq!(browser.rows(), [(ME, "question"), (LEAD, "Hello")]);
    browser.page(
        "home",
        &[post(7, "home", "owner", "question"), post(8, "home", "answer", "Hello")],
    );
    assert_eq!(browser.rows(), [(ME, "question"), (LEAD, "Hello")]);
    assert!(!browser.workspace.messages.has_preview());
    Ok(())
}

#[test]
fn a_receipt_and_a_page_racing_it_show_the_owner_message_once() {
    for page_first in [false, true] {
        let mut browser = Browser::new();
        browser.submit("web-a", "hi");
        assert_eq!(browser.rows(), [(SENDING, "hi")]);
        let stored = [json!({"id": 9, "room": "home", "kind": "owner", "text": "hi", "request_id": "web-a"})];
        if page_first {
            browser.page("home", &stored);
            assert_eq!(browser.rows(), [(ME, "hi")]);
        }
        browser.receipt("web-a", Reply::Ok(json!({"id": 9, "duplicate": false})));
        browser.page("home", &stored);
        assert_eq!(browser.rows().len(), 1, "page first: {page_first}");
        assert_eq!(browser.rows()[0].0, ME);
        assert!(browser.workspace.pending.is_empty());
        assert_eq!(browser.workspace.submitted, 1);
    }
}

#[test]
fn an_uncertain_send_reuses_an_id_only_for_the_same_text_room_source_and_file_bytes() {
    let mut browser = Browser::new();
    browser.submit("web-first", "deploy?");
    browser.workspace.finish_send(Some(SEND_UNCERTAIN.into()));
    assert_eq!(browser.rows(), [(DOUBT, "deploy?")]);
    let draft = Draft {
        text: "deploy?".into(),
        reply_to: Some("web:home/3".into()),
        files: vec![FileIdentity {
            name: "details.txt".into(),
            mime: "text/plain".into(),
            sha256: "first hash".into(),
        }],
    };
    browser.workspace.record_pending(Pending {
        room: "home".into(),
        request_id: "web-file".into(),
        draft: draft.clone(),
    });
    let fresh = || Some("web-new".to_owned());
    assert_eq!(browser.workspace.request_for("home", &draft, fresh).as_deref(), Some("web-file"));
    assert_eq!(browser.workspace.request_for("elsewhere", &draft, fresh).as_deref(), Some("web-new"));
    for changed in [
        Draft { text: "other".into(), ..draft.clone() },
        Draft { reply_to: Some("web:home/4".into()), ..draft.clone() },
        Draft {
            files: vec![FileIdentity { sha256: "different hash".into(), ..draft.files[0].clone() }],
            ..draft
        },
    ] {
        assert_eq!(browser.workspace.request_for("home", &changed, fresh).as_deref(), Some("web-new"));
    }
    // Resending marks the same row; the hub's duplicate receipt settles it once.
    browser.submit("web-first", "deploy?");
    assert_eq!(browser.rows(), [(SENDING, "deploy?")]);
    browser.receipt("web-first", Reply::Ok(json!({"id": 3, "duplicate": true})));
    assert_eq!(browser.rows(), [(ME, "deploy?")]);
}

#[test]
fn a_refused_send_removes_only_its_own_row() {
    let mut browser = Browser::new();
    browser.submit("web-old", "maybe");
    browser.workspace.finish_send(None);
    browser.submit("web-new", "refused");
    browser.receipt(
        "web-new",
        Reply::Err(proto::ErrorBody {
            code: "bad_request".into(),
            message: "no".into(),
        }),
    );
    assert_eq!(browser.rows(), [(DOUBT, "maybe")]);
    let pending: Vec<_> = browser.workspace.pending.iter().map(|p| p.request_id.as_str()).collect();
    assert_eq!(pending, ["web-old"]);
}

#[test]
fn another_rooms_page_and_preview_never_reach_the_shown_room() -> Result<(), Box<dyn Error>> {
    let mut browser = Browser::new();
    browser.page("home", &[post(7, "home", "owner", "question")]);
    let draft = json!({"id": 1, "text": "home reply", "message": "web:home/7"});
    browser.follow(0, &json!([]), Some(draft.clone()))?;
    let workspace = &mut browser.workspace;
    assert!(workspace.board.select_room(&mut workspace.messages, "design"));
    browser.history.end_preview(&mut browser.workspace);
    assert!(browser.rows().is_empty());
    // A late page of the room left behind and its draft show nothing here.
    browser.page("home", &[post(7, "home", "owner", "question")]);
    browser.follow(0, &json!([]), Some(draft))?;
    assert!(browser.rows().is_empty());
    browser.page("design", &[post(11, "design", "owner", "new room")]);
    assert_eq!(browser.rows(), [(ME, "new room")]);
    Ok(())
}

#[test]
fn a_reconnect_reconciles_only_the_stored_request_even_with_identical_text() {
    let mut browser = Browser::new();
    browser.submit("web-mine", "same text");
    browser.workspace.finish_send(Some(SEND_UNCERTAIN.into()));
    browser.page("home", &[json!({
        "id": 18, "room": "home", "kind": "owner", "text": "same text", "request_id": "web-other"
    })]);
    assert!(browser.workspace.reconcile_posts().is_empty());
    assert_eq!(browser.rows(), [(ME, "same text"), (DOUBT, "same text")]);

    browser.page("home", &[json!({
        "id": 19, "room": "home", "kind": "owner", "text": "same text", "request_id": "web-mine"
    })]);
    let confirmed = browser.workspace.reconcile_posts();
    assert_eq!(confirmed.iter().map(|p| p.request_id.as_str()).collect::<Vec<_>>(), ["web-mine"]);
    assert_eq!(browser.rows(), [(ME, "same text"), (ME, "same text")]);
}

#[test]
fn locating_an_older_post_uses_its_room_and_id_without_moving_the_live_cursor() {
    let mut browser = Browser::new();
    browser.page("home", &[post(95, "home", "answer", "same text")]);
    let workspace = &mut browser.workspace;
    let target = PostRef { room: "home".into(), id: 9 };
    let Some(call) = workspace.board.locate(&workspace.messages, target.clone()) else {
        unreachable!("the source is not loaded");
    };
    workspace.board.apply(&mut workspace.messages, &call, Ok(json!({
        "posts": [post(9, "another", "answer", "same text"), post(10, "home", "answer", "same text")]
    })));
    assert!(!workspace.messages.focus_post(&target));
    assert!(workspace.board.notice.as_ref().is_some_and(|(failed, _)| *failed));

    workspace.board.locate(&workspace.messages, target.clone());
    workspace.board.apply(&mut workspace.messages, &call, Ok(json!({
        "posts": [post(9, "home", "answer", "same text")]
    })));
    assert!(workspace.messages.focus_post(&target));
    assert_eq!(workspace.board.next, Some(95));
}

#[test]
fn an_answer_refreshes_the_original_card_even_after_its_room_cursor_has_passed_it() {
    let mut browser = Browser::new();
    let card = |state| json!({
        "id": 7, "room": "home", "kind": "question", "text": "choose", "question": {
            "id": "q-1", "options": ["one", "two"], "recommended": 2, "state": state
        }
    });
    browser.page("home", &[card("open"), post(80, "home", "answer", "newer")]);
    let workspace = &mut browser.workspace;
    let target = PostRef { room: "home".into(), id: 7 };
    assert!(workspace.messages.open_question(&target, "q-1"));
    let answer = Call::Answer {
        post: target.clone(), question: "q-1".into(),
        choice: crate::ops::Choice::Text("third".into()),
        request_id: "answer-7".into(),
    };
    let effects = workspace.board.apply(&mut workspace.messages, &answer, Ok(json!({})));
    let expected = Call::Posts { room: "home".into(), page: Page::Refresh(7) };
    assert_eq!(effects.calls, [expected.clone()]);
    workspace.board.apply(&mut workspace.messages, &expected, Ok(json!({"posts": [card("answered")]})));
    assert!(!workspace.messages.open_question(&target, "q-1"));
    assert_eq!(workspace.board.next, Some(80));
}

#[test]
fn recommending_the_second_option_marks_only_the_second_button() -> Result<(), serde_json::Error> {
    for (wire, expected) in [(2, vec![2]), (0, vec![])] {
        let card: QuestionRef = serde_json::from_value(json!({
            "id": "q-1", "options": ["one", "two", "three"], "recommended": wire, "state": "open"
        }))?;
        let recommended: Vec<_> = (1..=card.options.len()).filter(|&n| card.recommends(n)).collect();
        assert_eq!(recommended, expected);
    }
    Ok(())
}
