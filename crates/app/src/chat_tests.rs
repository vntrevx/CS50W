use super::super::workspace::Submission;
use super::*;
use proto::Reply;
use std::error::Error;

fn status(handle: &str, view: u64, last_event: u64) -> Value {
    json!({
        "phase": "live",
        "session": {"handle": handle, "view": view, "last_event": last_event, "status": "idle"}
    })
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
        workspace.messages,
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
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>(),
        ["first page", "second page"],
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
    workspace.accept_send_reply(
        Submission {
            request_id: "web-wake".into(),
            text: "wake request".into(),
            position: 0,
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
        workspace.messages,
        [ChatMessage {
            role: Role::Owner,
            text: "wake request".into()
        }]
    );
    history.read(
        &mut workspace,
        Read::Status,
        snapshot("third-child", "new-conversation"),
    )?;
    assert!(workspace.messages.is_empty());
    Ok(())
}

#[test]
fn acknowledges_only_an_admitted_receipt_for_the_same_request() {
    for (request_id, state, submitted) in [
        ("web-right", "waiting", 1),
        ("web-right", "sent", 1),
        ("web-right", "delivered", 1),
        ("web-right", "duplicate", 1),
        ("web-right", "in_doubt", 0),
        ("web-right", "failed", 0),
        ("web-wrong", "delivered", 0),
    ] {
        let mut workspace = Workspace::new(true);
        workspace.sending = true;
        workspace.messages.push(ChatMessage {
            role: Role::Assistant,
            text: "answer that arrived before the receipt".into(),
        });
        workspace.accept_send_reply(
            Submission {
                request_id: "web-right".into(),
                text: "<my input>".into(),
                position: 0,
            },
            Reply::Ok(json!({
                "request_id": request_id,
                "state": state
            })),
        );
        assert_eq!(
            (workspace.submitted, workspace.finished, workspace.sending),
            (submitted, 1, false)
        );
        assert_eq!(workspace.messages.len(), 1 + usize::from(submitted == 1));
        if submitted == 1 {
            assert_eq!(
                workspace.messages.first(),
                Some(&ChatMessage {
                    role: Role::Owner,
                    text: "<my input>".into(),
                })
            );
        }
        assert_eq!(
            workspace.messages.last().map(|message| message.role),
            Some(Role::Assistant)
        );
    }
}
