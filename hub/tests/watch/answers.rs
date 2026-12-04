//! Durable lead replies in the web inbox.

use std::time::Duration;

use serde_json::json;

use super::{HOME, TestHub, WAIT, Web, hub, ready, support};

#[test]
fn published_reply_with_files_is_idempotent_and_cannot_move_rooms() {
    let mut hub = hub();
    hub.tool_answers();
    let work = hub.root.join("work");
    std::fs::write(work.join("shot.txt"), b"private preview").unwrap();
    let outside = hub.root.join("outside.txt");
    std::fs::write(&outside, b"outside fixture").unwrap();
    hub.start();
    ready(&hub);
    let web = Web::new(&hub);
    let room = "preview";
    let sent = web.send(room, "Show the preview file");
    wait_for_admission(&hub, room, sent.id);
    let (mut lead, _) = support::LeadBridge::connect(&hub);
    let answer = |message: &str, file: &str| {
        json!({
            "op": "answer", "message": message, "text": "The preview", "attach": [file],
        })
    };
    let (said, error) = lead.tool(&answer(&sent.message, outside.to_str().unwrap()));
    assert!(error && said.contains("not inside a directory"), "{said}");
    let replies = || {
        web.posts(Some(room))
            .into_iter()
            .filter(|p| p["kind"] == "answer")
            .collect::<Vec<_>>()
    };
    assert!(replies().is_empty());

    let call = answer(&sent.message, "shot.txt");
    let (said, error) = lead.tool(&call);
    assert!(!error, "{said}");
    let mut moved = call;
    moved["room"] = json!(room);
    let (said, error) = lead.tool(&moved);
    assert!(!error && said.contains("already posted"), "{said}");
    moved["room"] = json!("elsewhere");
    let (said, error) = lead.tool(&moved);
    assert!(error && said.contains("already went to preview"), "{said}");
    assert!(web.posts(Some("elsewhere")).is_empty());

    let posted = replies();
    assert_eq!(posted.len(), 2, "{posted:?}");
    assert_eq!(posted[0]["text"], "The preview");
    assert_eq!(posted[0]["reply_to"], sent.message);
    assert_eq!(posted[0]["files"], json!([]));
    assert!(posted[1]["reply_to"].is_null());
    assert_eq!(posted[1]["files"].as_array().unwrap().len(), 1);
    let file = web.ok("web.file", &json!({ "post": posted[1]["id"], "index": 0 }));
    assert_eq!(file["name"], "shot.txt");
    assert_eq!(file["data_b64"], "cHJpdmF0ZSBwcmV2aWV3");

    let quoted = web.ok("web.send", &json!({
        "room": room, "text": "", "reply_to": posted[0]["message"], "request_id": "quote-only",
    }));
    wait_for_admission(&hub, room, quoted["id"].as_i64().unwrap());
    let (said, error) = lead.tool(&answer(quoted["message"].as_str().unwrap(), "shot.txt"));
    assert!(error && said.contains("no words of the owner's own"), "{said}");
    assert_eq!(replies(), posted);
    let (said, error) = lead.tool(&json!({
        "op": "answer", "message": quoted["message"], "text": "A plain reply",
    }));
    assert!(!error, "{said}");
    let after = replies();
    assert_eq!(after.len(), 3);
    assert_eq!(after[2]["reply_to"], quoted["message"]);
    assert_eq!(after[2]["files"], json!([]));
    assert!(hub.stop().success());
}

fn wait_for_admission(hub: &TestHub, room: &str, id: i64) {
    let db = rusqlite::Connection::open_with_flags(
        hub.state().join("cataly.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    db.busy_timeout(Duration::from_secs(1)).unwrap();
    hub.until(WAIT, || {
        db.query_row(
            "SELECT 1 FROM handoffs WHERE relay = 'web' AND room = ?1 AND message = ?2 \
             AND target = 'lead' AND state IN ('handed', 'delivered')",
            rusqlite::params![room, id.to_string()],
            |_| Ok(()),
        )
        .ok()
    });
}

#[test]
fn repeated_multipart_reply_stays_masked_and_linked_after_restart() {
    let mut hub = hub();
    hub.tool_answers();
    hub.start();
    ready(&hub);
    let web = Web::new(&hub);
    let sent = web.send(HOME, "Show the long report");
    wait_for_admission(&hub, HOME, sent.id);
    let token = format!("ghp_{}", "aB12".repeat(9));
    let text = format!("first section\n{}\nlast section: {token}", "row\n".repeat(16_000));
    let call = json!({ "op": "answer", "message": sent.message, "text": text });
    let (mut lead, _) = support::LeadBridge::connect(&hub);
    let (said, error) = lead.tool(&call);
    assert!(!error && said.contains("2 part(s)"), "{said}");
    drop(lead);
    assert!(hub.stop().success());
    hub.start();
    ready(&hub);
    let (mut lead, _) = support::LeadBridge::connect(&hub);
    let (said, error) = lead.tool(&call);
    assert!(!error && said.contains("already posted"), "{said}");
    let posts: Vec<_> = Web::new(&hub)
        .posts(Some(HOME))
        .into_iter()
        .filter(|p| p["kind"] == "answer")
        .collect();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0]["reply_to"], sent.message);
    assert!(posts[1]["reply_to"].is_null());
    let first = posts[0]["text"].as_str().unwrap();
    let last = posts[1]["text"].as_str().unwrap();
    assert!(first.starts_with("first section\n"), "{:?}", first.get(..32));
    assert!(last.ends_with("last section: [masked]"));
    assert_eq!(
        first.lines().chain(last.lines()).filter(|l| *l == "row").count(),
        16_000
    );
    let (said, error) = lead.tool(&json!({
        "op": "answer", "message": sent.message, "text": format!("follow-up: {token}"),
    }));
    assert!(!error && said.contains("follow-up"), "{said}");
    let web = Web::new(&hub);
    let now = web.posts(Some(HOME));
    let answers: Vec<_> = now.iter().filter(|p| p["kind"] == "answer").collect();
    assert_eq!(answers.len(), 3);
    assert_eq!(answers[2]["text"], "follow-up: [masked]");
    let db = rusqlite::Connection::open_with_flags(
        hub.state().join("cataly.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let leaked: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM outbox_parts WHERE relay = 'web' AND instr(text, ?1) > 0",
            [&token],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0, "the outbox saved an unmasked credential");
    assert!(hub.stop().success());
}

#[cfg(debug_assertions)]
#[test]
fn a_committed_web_arrival_is_handed_off_once_after_a_crash() {
    let mut hub = hub();
    hub.env.push(("CATALY_FAULT".into(), "relay_after_arrival".into()));
    hub.start();
    ready(&hub);
    let room = "crash-test";
    let text = "Report once after the arrival crash";
    let id = "arrival-crash-request";
    let send = json!({
        "v": 1, "id": 1, "method": "web.send",
        "params": { "room": room, "text": text, "request_id": id },
    });
    // The process can crash before the acknowledgement reaches the app.
    drop(hub.try_request(&send.to_string()));
    assert!(!hub.wait_exit(WAIT).success());
    let db = rusqlite::Connection::open_with_flags(
        hub.state().join("cataly.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let (persisted, replies): (i64, i64) = db
        .query_row(
            "SELECT p.id, (SELECT count(*) FROM web_posts WHERE room = ?1 AND kind = 'answer') \
             FROM web_posts p WHERE p.room = ?1 AND p.seed = ?2 AND p.kind = 'owner'",
            rusqlite::params![room, format!("send:{id}")],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(replies, 0, "the crash precedes the hand-off");
    drop(db);
    let prompts = hub.root.join("bin/omp-data/prompts");
    assert!(!std::fs::read_to_string(&prompts).unwrap_or_default().contains(text));

    hub.env.clear();
    hub.start();
    ready(&hub);
    let web = Web::new(&hub);
    let replay = web.send_as(room, text, id);
    assert!(replay.duplicate);
    assert_eq!(replay.id, persisted);
    let answer = web.answer_to(room, &replay, WAIT);
    web.wait_post(room, WAIT, |p| p["id"] == replay.id && p["mark"] == "done");
    assert_eq!(answer["text"], "ok");
    let posts = web.posts(Some(room));
    assert_eq!(posts.len(), 2, "{posts:?}");
    assert_eq!(std::fs::read_to_string(prompts).unwrap().matches(text).count(), 1);
    assert!(hub.stop().success());
}

