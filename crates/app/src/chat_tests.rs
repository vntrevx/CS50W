use super::super::workspace::{SEND_UNCERTAIN, Submission};
use super::*;
use crate::transcript::Delivery;
use proto::Reply;
use std::error::Error;

fn status(handle: &str, view: u64, last_event: u64) -> Value {
    json!({
        "phase": "live",
        "session": {"handle": handle, "view": view, "last_event": last_event, "status": "idle"}
    })
}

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
fn discards_a_page_racing_a_lead_restart() -> Result<(), Box<dyn Error>> {
    let mut workspace = Workspace::new(true);
    let mut history = History::default();
    let events = history
        .read(&mut workspace, Read::Status, status("lead", 17, 2))?
        .ok_or("missing first event read")?;
    let verify = history.read(&mut workspace, events, json!({
        "events": [[2, {"kind": "message", "role": "assistant", "text": "old run", "truncated": false}]],
        "missed": false
    }))?.ok_or("event page was not checked")?;
    history.read(&mut workspace, verify, status("lead", 18, 2))?;

    let events = history
        .read(&mut workspace, Read::Status, status("lead", 18, 3))?
        .ok_or("new process cursor prevented reading its events")?;
    let verify = history.read(&mut workspace, events, json!({
        "events": [
            [1, {"kind": "message", "role": "tool", "text": "not chat", "truncated": false}],
            [2, {"kind": "message", "role": "user", "text": "echo of a request", "truncated": false}],
            [3, {"kind": "message", "role": "assistant", "text": "current answer", "truncated": false}]
        ],
        "missed": false
    }))?.ok_or("new process page was not checked")?;
    history.read(&mut workspace, verify, status("lead", 18, 3))?;

    assert_eq!(
        workspace.messages.pending_rows(),
        [ChatMessage {
            role: Role::Assistant,
            text: "current answer".into()
        }]
    );
    Ok(())
}

#[test]
fn one_change_drains_all_event_pages_without_another_notification() -> Result<(), Box<dyn Error>> {
    let mut workspace = Workspace::new(true);
    let mut history = History::default();
    let mut read = history
        .read(&mut workspace, Read::Status, status("lead", 1, 2))?
        .ok_or("missing initial event read")?;
    for (number, text) in [(1, "first page"), (2, "second page")] {
        assert!(matches!(&read, Read::Events { after, .. } if *after == number - 1));
        let verify = history.read(
            &mut workspace,
            read,
            json!({"events": [[number, {"kind": "message", "role": "assistant", "text": text, "truncated": false}]], "missed": false}),
        )?.ok_or("page was not checked")?;
        match history.read(&mut workspace, verify, status("lead", 1, 2))? {
            Some(next) if number == 1 => read = next,
            None if number == 2 => break,
            _ => return Err("event stream ended or continued at the wrong cursor".into()),
        }
    }
    assert_eq!(
        workspace
            .messages
            .pending_rows()
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>(),
        ["first page", "second page"],
    );
    Ok(())
}

#[test]
fn native_stream_deduplicates_replay_and_resets_for_a_new_conversation()
-> Result<(), Box<dyn Error>> {
    let mut workspace = Workspace::new(true);
    let mut history = History::default();
    let mut deliver = |view,
                       conversation,
                       last,
                       number,
                       text,
                       missed|
     -> Result<(), Box<dyn Error>> {
        let item = serde_json::from_value(json!({
            "status": {"phase":"live","session":{
                "handle":"lead","session_id":conversation,"view":view,"last_event":last,"status":"idle"
            }},
            "page": {"events":[[number,{"kind":"message","role":"assistant","text":text,"truncated":false}]],"missed":missed}
        }))?;
        let FollowItem::Update {
            status,
            page,
            draft,
        } = item
        else {
            return Err("expected a native status and event page".into());
        };
        history.follow(&mut workspace, status, page, draft)?;
        Ok(())
    };
    deliver(1, "first", 1, 1, "first answer", false)?;
    deliver(1, "first", 2, 1, "first answer", false)?;
    deliver(1, "first", 2, 2, "second answer", true)?;
    drop(deliver);
    assert!(!workspace.history_missed);
    assert_eq!(
        workspace
            .messages
            .pending_rows()
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>(),
        ["first answer", "second answer"]
    );

    let FollowItem::Update {
        status,
        page,
        draft,
    } = serde_json::from_value(json!({
        "status":{"phase":"live","session":{"handle":"lead","session_id":"new","view":2,"last_event":4,"status":"idle"}},
        "page":{"events":[[4,{"kind":"message","role":"assistant","text":"current answer","truncated":false}]],"missed":true}
    }))?
    else {
        return Err("expected a native update after restart".into());
    };
    history.follow(&mut workspace, status, page, draft)?;
    assert!(workspace.history_missed);
    assert_eq!(
        workspace.messages.pending_rows(),
        [ChatMessage {
            role: Role::Assistant,
            text: "current answer".into()
        }]
    );
    Ok(())
}

#[test]
fn preserves_the_accepted_wake_request_until_the_conversation_changes() -> Result<(), Box<dyn Error>>
{
    let snapshot = |handle, session_id| {
        json!({
            "phase": "live",
            "session": {"handle": handle, "session_id": session_id, "status": "idle", "last_event": 1}
        })
    };
    let mut workspace = Workspace::new(true);
    let mut history = History::default();
    history.read(
        &mut workspace,
        Read::Status,
        snapshot("first-child", "conversation"),
    )?;
    history.read(&mut workspace, Read::Status, json!({"phase": "asleep"}))?;
    workspace.messages.show_sending("wake request".into());
    workspace.accept_send_reply(
        &Submission {
            request_id: "web-wake".into(),
        },
        Reply::Ok(json!({"request_id": "web-wake", "state": "waiting"})),
    );
    let resumed = history.read(
        &mut workspace,
        Read::Status,
        snapshot("second-child", "conversation"),
    )?;
    assert!(matches!(resumed, Some(Read::Events { after: 0, .. })));
    assert_eq!(
        workspace.messages.pending_rows(),
        [ChatMessage {
            role: Role::Owner(Delivery::Accepted),
            text: "wake request".into()
        }]
    );
    history.read(
        &mut workspace,
        Read::Status,
        snapshot("third-child", "new-conversation"),
    )?;
    assert!(workspace.messages.pending_rows().is_empty());
    Ok(())
}

#[test]
fn a_receipt_settles_the_row_shown_at_submit_only_for_the_same_admitted_request() {
    let gate = |code: &str| {
        Reply::Err(proto::ErrorBody {
            code: code.into(),
            message: "lost".into(),
        })
    };
    let receipt = |request_id: &str, state: &str| {
        Reply::Ok(json!({"request_id": request_id, "state": state}))
    };
    let admitted = Some(Delivery::Accepted);
    let doubted = Some(Delivery::Uncertain);
    for (reply, shown) in [
        (receipt("web-right", "waiting"), admitted),
        (receipt("web-right", "sent"), admitted),
        (receipt("web-right", "delivered"), admitted),
        (receipt("web-right", "duplicate"), admitted),
        (receipt("web-right", "in_doubt"), doubted),
        (receipt("web-wrong", "delivered"), doubted),
        (Reply::Ok(json!({"unexpected": true})), doubted),
        (gate("gate"), doubted),
        (receipt("web-right", "failed"), None),
        (gate("lead_unavailable"), None),
    ] {
        let mut workspace = Workspace::new(true);
        workspace.sending = true;
        workspace.messages.show_sending("<my input>".into());
        // Visible at once, before the hub has answered.
        assert_eq!(
            workspace.messages.pending_rows(),
            [ChatMessage {
                role: Role::Owner(Delivery::Sending),
                text: "<my input>".into(),
            }]
        );
        workspace.messages.push(ChatMessage {
            role: Role::Assistant,
            text: "answer that arrived before the receipt".into(),
        });
        workspace.accept_send_reply(
            &Submission {
                request_id: "web-right".into(),
            },
            reply,
        );
        let submitted = u64::from(shown == admitted);
        assert_eq!(
            (workspace.submitted, workspace.finished, workspace.sending),
            (submitted, 1, false)
        );
        let roles = |workspace: &Workspace| -> Vec<Role> {
            workspace
                .messages
                .pending_rows()
                .iter()
                .map(|row| row.role)
                .collect()
        };
        let expected: Vec<_> = shown
            .map(Role::Owner)
            .into_iter()
            .chain([Role::Assistant])
            .collect();
        assert_eq!(roles(&workspace), expected);
        // Settled once: a later disconnect no longer touches it.
        workspace.finish_send(None);
        assert_eq!(roles(&workspace), expected);
    }
}

#[test]
fn a_send_ending_without_a_receipt_stays_visible_as_uncertain() {
    let mut workspace = Workspace::new(true);
    workspace.sending = true;
    workspace.messages.show_sending("maybe delivered".into());
    workspace.finish_send(Some(SEND_UNCERTAIN.into()));
    assert_eq!(
        workspace.messages.pending_rows(),
        [ChatMessage {
            role: Role::Owner(Delivery::Uncertain),
            text: "maybe delivered".into(),
        }]
    );
    assert_eq!((workspace.submitted, workspace.sending), (0, false));
    assert_eq!(workspace.notice.as_deref(), Some(SEND_UNCERTAIN));
}

fn reply(text: &str, draft_id: Option<u64>) -> Value {
    json!({"kind": "message", "role": "assistant", "text": text, "truncated": false, "draft_id": draft_id})
}

fn draft(id: u64, text: &str) -> Value {
    json!({"id": id, "text": text})
}

const ME: Role = Role::Owner(Delivery::Accepted);
const SENDING: Role = Role::Owner(Delivery::Sending);
const LEAD: Role = Role::Assistant;

/// One browser following the native stream of the Lead conversation `chat`.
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

    /// Deliver a live status and page; `draft: None` omits the field as an older hub does.
    fn follow(
        &mut self,
        (view, last): (u64, u64),
        events: &Value,
        draft: Option<Value>,
    ) -> Result<(), Box<dyn Error>> {
        let mut item = json!({
            "status": {"phase": "live", "session": {
                "handle": "lead", "session_id": "chat", "view": view,
                "last_event": last, "status": "working"
            }},
            "page": {"events": events, "missed": false}
        });
        if let (Some(draft), Some(item)) = (draft, item.as_object_mut()) {
            item.insert("draft".into(), draft);
        }
        self.deliver(item)
    }

    fn deliver(&mut self, item: Value) -> Result<(), Box<dyn Error>> {
        let FollowItem::Update {
            status,
            page,
            draft,
        } = serde_json::from_value(item)?
        else {
            return Err("expected a native status and event page".into());
        };
        self.history
            .follow(&mut self.workspace, status, page, draft)?;
        Ok(())
    }

    fn rows(&self) -> Vec<(Role, &str)> {
        self.workspace
            .messages
            .pending_rows()
            .iter()
            .map(|row| (row.role, row.text.as_str()))
            .collect()
    }

    fn submit(&mut self, text: &str) {
        self.workspace.sending = true;
        self.workspace.messages.show_sending(text.into());
    }

    fn answer(&mut self, state: &str) {
        self.workspace.accept_send_reply(
            &Submission {
                request_id: "web-request".into(),
            },
            Reply::Ok(json!({"request_id": "web-request", "state": state})),
        );
    }

    fn accept(&mut self) {
        self.answer("delivered");
    }
}

#[test]
fn a_draft_grows_in_one_row_that_its_final_settles_once() -> Result<(), Box<dyn Error>> {
    let mut browser = Browser::new();
    let earlier = json!([[1, reply("earlier", None)]]);
    browser.follow((1, 1), &earlier, Some(draft(7, "Hel")))?;
    assert_eq!(browser.rows(), [(LEAD, "earlier"), (LEAD, "Hel")]);
    browser.follow((1, 1), &json!([]), Some(draft(7, "Hello wor")))?;
    assert_eq!(browser.rows(), [(LEAD, "earlier"), (LEAD, "Hello wor")]);
    assert_eq!(browser.workspace.messages.preview_row(), Some(1));

    let settled = json!([[2, reply("Hello world", Some(7))]]);
    browser.follow((1, 2), &settled, Some(Value::Null))?;
    assert_eq!(browser.rows(), [(LEAD, "earlier"), (LEAD, "Hello world")]);
    assert_eq!(browser.workspace.messages.preview_row(), None);

    // Neither a draft lagging its final message nor a replay of the ring adds a row.
    browser.follow((1, 2), &json!([]), Some(draft(7, "Hello wor")))?;
    let replay = json!([
        [1, reply("earlier", None)],
        [2, reply("Hello world", Some(7))]
    ]);
    browser.follow((1, 2), &replay, None)?;
    assert_eq!(browser.rows(), [(LEAD, "earlier"), (LEAD, "Hello world")]);
    assert_eq!(browser.workspace.messages.preview_row(), None);
    Ok(())
}

#[test]
fn a_late_receipt_precedes_a_reply_drafted_after_the_request() -> Result<(), Box<dyn Error>> {
    let mut browser = Browser::new();
    browser.follow((1, 1), &json!([[1, reply("earlier", None)]]), None)?;
    browser.submit("request");
    assert_eq!(browser.rows(), [(LEAD, "earlier"), (SENDING, "request")]);
    browser.follow((1, 1), &json!([]), Some(draft(3, "partial reply")))?;
    assert_eq!(
        browser.rows(),
        [
            (LEAD, "earlier"),
            (SENDING, "request"),
            (LEAD, "partial reply")
        ]
    );
    browser.accept();
    assert_eq!(
        browser.rows(),
        [(LEAD, "earlier"), (ME, "request"), (LEAD, "partial reply")]
    );
    let settled = json!([[2, reply("full reply", Some(3))]]);
    browser.follow((1, 2), &settled, Some(Value::Null))?;
    assert_eq!(
        browser.rows(),
        [(LEAD, "earlier"), (ME, "request"), (LEAD, "full reply")]
    );
    Ok(())
}

#[test]
fn a_request_sent_during_a_draft_follows_it_even_if_it_ends_empty() -> Result<(), Box<dyn Error>> {
    let empty = [(LEAD, "earlier"), (ME, "request"), (LEAD, "later")];
    let finished = [
        (LEAD, "earlier"),
        (LEAD, "finished"),
        (ME, "request"),
        (LEAD, "later"),
    ];
    for (last_text, expected) in [("", empty.as_slice()), ("finished", finished.as_slice())] {
        let mut browser = Browser::new();
        let earlier = json!([[1, reply("earlier", None)]]);
        browser.follow((1, 1), &earlier, Some(draft(4, "thinking out loud")))?;
        browser.submit("request");
        let ended = json!([[2, reply(last_text, Some(4))]]);
        browser.follow((1, 2), &ended, Some(Value::Null))?;
        browser.follow((1, 3), &json!([[3, reply("later", None)]]), None)?;
        let sending: Vec<_> = expected
            .iter()
            .map(|&(role, text)| (if role == ME { SENDING } else { role }, text))
            .collect();
        assert_eq!(browser.rows(), sending);
        browser.accept();
        assert_eq!(browser.rows(), expected);
    }
    Ok(())
}

#[test]
fn a_receipt_after_a_corrected_and_finished_reply_promotes_the_same_row()
-> Result<(), Box<dyn Error>> {
    let mut browser = Browser::new();
    browser.submit("request");
    browser.follow((1, 0), &json!([]), Some(draft(9, "Hello wrold, this is")))?;
    // The draft is rewritten shorter in place; the request row does not move.
    browser.follow((1, 0), &json!([]), Some(draft(9, "Hi")))?;
    assert_eq!(browser.rows(), [(SENDING, "request"), (LEAD, "Hi")]);
    assert_eq!(browser.workspace.messages.preview_row(), Some(1));
    browser.follow(
        (1, 1),
        &json!([[1, reply("Hi there", Some(9))]]),
        Some(Value::Null),
    )?;
    assert_eq!(browser.rows(), [(SENDING, "request"), (LEAD, "Hi there")]);
    browser.answer("duplicate");
    assert_eq!(browser.rows(), [(ME, "request"), (LEAD, "Hi there")]);
    assert_eq!(browser.workspace.submitted, 1);
    Ok(())
}

#[test]
fn a_refused_request_leaves_the_streaming_reply_in_place() -> Result<(), Box<dyn Error>> {
    let mut browser = Browser::new();
    browser.follow(
        (1, 1),
        &json!([[1, reply("earlier", None)]]),
        Some(draft(2, "drafting")),
    )?;
    browser.submit("request");
    browser.follow(
        (1, 2),
        &json!([[2, reply("other", None)]]),
        Some(draft(2, "drafting more")),
    )?;
    assert_eq!(
        browser.rows(),
        [
            (LEAD, "earlier"),
            (LEAD, "other"),
            (LEAD, "drafting more"),
            (SENDING, "request")
        ]
    );
    browser.answer("failed");
    assert_eq!(
        browser.rows(),
        [(LEAD, "earlier"), (LEAD, "other"), (LEAD, "drafting more")]
    );
    assert_eq!(browser.workspace.submitted, 0);
    browser.follow(
        (1, 3),
        &json!([[3, reply("done", Some(2))]]),
        Some(Value::Null),
    )?;
    assert_eq!(
        browser.rows(),
        [(LEAD, "earlier"), (LEAD, "other"), (LEAD, "done")]
    );
    Ok(())
}

#[test]
fn a_request_sending_across_a_new_conversation_is_kept_alone() -> Result<(), Box<dyn Error>> {
    let mut browser = Browser::new();
    browser.follow(
        (1, 1),
        &json!([[1, reply("old", None)]]),
        Some(draft(5, "old draft")),
    )?;
    browser.submit("request");
    browser.deliver(json!({
        "status": {"phase": "live", "session": {
            "handle": "lead", "session_id": "fresh", "view": 2,
            "last_event": 1, "status": "working"
        }},
        "page": {"events": [[1, reply("new", None)]], "missed": false}
    }))?;
    assert_eq!(browser.rows(), [(SENDING, "request"), (LEAD, "new")]);
    browser.accept();
    assert_eq!(browser.rows(), [(ME, "request"), (LEAD, "new")]);
    Ok(())
}

#[test]
fn only_a_current_page_without_a_draft_removes_the_preview() -> Result<(), Box<dyn Error>> {
    let mut browser = Browser::new();
    let earlier = json!([[1, reply("earlier", None)]]);
    browser.follow((1, 1), &earlier, Some(draft(5, "partial")))?;
    // Catch-up pages short of the last event keep the preview. Another message's final
    // finished before the previewed one, so it goes above the preview.
    browser.follow((1, 4), &json!([[2, {"kind": "tool_call"}]]), None)?;
    let other = json!([[3, reply("other", Some(2))]]);
    browser.follow((1, 4), &other, None)?;
    assert_eq!(
        browser.rows(),
        [(LEAD, "earlier"), (LEAD, "other"), (LEAD, "partial")]
    );
    assert_eq!(browser.workspace.messages.preview_row(), Some(2));
    browser.follow((1, 4), &json!([[4, {"kind": "tool_call"}]]), None)?;
    assert_eq!(browser.rows(), [(LEAD, "earlier"), (LEAD, "other")]);
    assert_eq!(browser.workspace.messages.preview_row(), None);

    // A whitespace-only draft shows nothing.
    browser.follow((1, 4), &json!([]), Some(draft(6, " \n")))?;
    assert_eq!(browser.rows(), [(LEAD, "earlier"), (LEAD, "other")]);
    Ok(())
}

#[test]
fn stream_end_new_ring_and_sleep_drop_the_preview_once() -> Result<(), Box<dyn Error>> {
    let mut browser = Browser::new();
    let answer = json!([[1, reply("answer", None)]]);
    browser.follow((1, 1), &answer, Some(draft(1, "part")))?;
    browser.history.end_preview(&mut browser.workspace);
    assert_eq!(browser.rows(), [(LEAD, "answer")]);

    // The reconnected stream replays its ring and settles that message in one row.
    let replay = json!([[1, reply("answer", None)], [2, reply("complete", Some(1))]]);
    browser.follow((1, 2), &replay, None)?;
    browser.follow((1, 2), &json!([]), Some(draft(2, "next")))?;
    assert_eq!(
        browser.rows(),
        [(LEAD, "answer"), (LEAD, "complete"), (LEAD, "next")]
    );

    // A restarted process has a new ring whose draft IDs start over.
    let restarted = json!([[1, {"kind": "tool_call"}]]);
    browser.follow((2, 1), &restarted, Some(Value::Null))?;
    assert_eq!(browser.rows(), [(LEAD, "answer"), (LEAD, "complete")]);
    browser.follow((2, 1), &json!([]), Some(draft(1, "fresh")))?;
    assert_eq!(
        browser.rows(),
        [(LEAD, "answer"), (LEAD, "complete"), (LEAD, "fresh")]
    );

    browser.deliver(json!({
        "status": {"phase": "asleep"},
        "page": {"events": [], "missed": false},
        "draft": {"id": 1, "text": "fresh"}
    }))?;
    assert_eq!(browser.rows(), [(LEAD, "answer"), (LEAD, "complete")]);
    assert_eq!(browser.workspace.messages.preview_row(), None);
    Ok(())
}
