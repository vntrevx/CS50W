//! The owner's web inbox rooms through the real hub and the fake OMP in its turn mode. A message in
//! any valid room reaches the lead and is answered in that room, and a room opens with its first
//! message. A resent request is taken once, while one that changed under the same request ID is
//! refused. A room name that is invalid, or a lane thread that does not exist, changes nothing. A
//! message while the lead sleeps wakes it on the same session.
//!
//! These replace the Discord watched-channel picker tests: the web inbox has no channels to watch,
//! and `[discord] channels` is gone from the config.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

use std::time::Duration;

use serde_json::json;
use support::TestHub;
use support::web::{HOME, Web};

const WAIT: Duration = Duration::from_secs(30);

/// A hub with the lead on the fake OMP and the ops room in the web inbox.
fn hub() -> TestHub {
    let hub = TestHub::new("");
    let omp = hub.install_fake("omp");
    for f in ["rpc", "turns"] {
        hub.fixture("omp", f, Some(""));
    }
    let work = hub.root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    hub.write_config(&format!(
        "[hub]\nlanguage = \"en\"\n[omp]\npath = \"{}\"\n[lead]\nmodel = \"fake/primary\"\n\
         cwd = \"{}\"\n{}",
        omp.display(),
        work.display(),
        support::web::ops_destination("ops"),
    ));
    hub
}

/// Waits until the web inbox runs and the lead is live.
fn ready(hub: &TestHub) {
    let web = Web::new(hub);
    hub.until(WAIT, || {
        let lead = hub.json(&["lead", "status", "--json"]);
        (web.status()["state"] == "connected" && lead["phase"] == "live").then_some(())
    });
}

/// The owner talks in two rooms: each message reaches the lead and is answered in its own room,
/// and the new room is listed. A resent request is taken once. The same request ID with other
/// text is refused.
#[test]
fn owner_messages_in_new_rooms_are_answered_there() {
    let mut hub = hub();
    hub.start();
    ready(&hub);
    let web = Web::new(&hub);
    let home = web.send(HOME, "hello at home");
    let answer = web.answer_to(HOME, &home, WAIT);
    assert_eq!(answer["text"], "ok", "{answer}");
    assert_eq!(home.message, format!("web:{HOME}/{}", home.id));

    let long_room = format!("a@{}", "z".repeat(126));
    let boundary = web.send(&long_room, "room names are not inbox request IDs");
    assert_eq!(web.answer_to(&long_room, &boundary, WAIT)["text"], "ok");

    assert!(
        web.room("notes").is_none(),
        "no room before its first message"
    );
    let notes = web.send("notes", "hello from the new room");
    assert_eq!(notes.message, format!("web:notes/{}", notes.id));
    let answer = web.answer_to("notes", &notes, WAIT);
    assert_eq!(answer["text"], "ok", "{answer}");
    assert!(
        web.posts(Some(HOME))
            .iter()
            .all(|p| p["reply_to"] != notes.message.as_str()),
        "the answer stays in its room"
    );
    let wrong_room = web
        .call(
            "web.send",
            &json!({"room":"notes","text":"wrong parent","reply_to":home.id,"request_id":"foreign"}),
        )
        .unwrap_err();
    assert_eq!(wrong_room["code"], "bad_request", "{wrong_room}");
    let room = web.room("notes").unwrap();
    assert_eq!(room["kind"], "room", "{room}");
    assert!(room["last_id"].as_i64() >= Some(notes.id), "{room}");

    // A resend of the same request is the first message, not a second one.
    let first = web.send_as("notes", "only once", "dedupe-1");
    let again = web.send_as("notes", "only once", "dedupe-1");
    assert!(!first.duplicate && again.duplicate, "{first:?} {again:?}");
    assert_eq!((again.id, &again.message), (first.id, &first.message));
    web.answer_to("notes", &first, WAIT);
    let changed = web
        .call(
            "web.send",
            &json!({ "room": "notes", "text": "something else", "request_id": "dedupe-1" }),
        )
        .unwrap_err();
    assert_eq!(changed["code"], "refused", "{changed}");
    let owners = web
        .posts(Some("notes"))
        .into_iter()
        .filter(|p| p["kind"] == "owner")
        .count();
    assert_eq!(owners, 2, "the resend and the changed one added nothing");
    let prompts = std::fs::read_to_string(hub.root.join("bin/omp-data/prompts")).unwrap();
    assert_eq!(prompts.matches("only once").count(), 1, "{prompts}");
    assert!(!prompts.contains("something else"), "{prompts}");
    assert!(hub.stop().success());
}

/// An invalid room name, a lane thread that does not exist, and an empty message are refused:
/// nothing is stored and nothing reaches the lead.
#[test]
fn refused_rooms_and_messages_change_nothing() {
    let mut hub = hub();
    hub.start();
    ready(&hub);
    let web = Web::new(&hub);
    let before = web.posts(None).len();
    for (room, text) in [
        ("-starts-badly", "x"),
        ("has space", "x"),
        ("th-123", "a thread no lane started"),
        (HOME, ""),
    ] {
        let refused = web
            .call(
                "web.send",
                &json!({ "room": room, "text": text, "request_id": format!("r-{room}-{}", text.len()) }),
            )
            .unwrap_err();
        assert!(
            refused["code"] == "bad_request" || refused["code"] == "refused",
            "{room:?}: {refused}"
        );
    }
    assert_eq!(web.posts(None).len(), before);
    assert!(web.room("th-123").is_none());
    let prompts =
        std::fs::read_to_string(hub.root.join("bin/omp-data/prompts")).unwrap_or_default();
    assert!(!prompts.contains("a thread no lane started"), "{prompts}");
    assert!(hub.stop().success());
}

/// A message in a new room while the lead sleeps wakes it on the same session, and is answered in
/// that room. Reading the inbox does not wake it.
#[test]
fn a_message_while_the_lead_sleeps_wakes_it_on_the_same_session() {
    let mut hub = hub();
    hub.env
        .push(("CATALY_IDLE_SLEEP".into(), std::path::PathBuf::from("5s")));
    hub.start();
    ready(&hub);
    let web = Web::new(&hub);
    let lead = |hub: &TestHub| hub.json(&["lead", "status", "--json"]);
    let slept = hub.until(WAIT, || {
        let v = lead(&hub);
        (v["phase"] == "asleep").then_some(v)
    });
    let session = slept["asleep"]["session_id"].clone();
    assert!(session.is_string(), "{slept}");
    let pids = hub.root.join("bin/omp-data/pids");
    let starts = std::fs::read_to_string(&pids).unwrap().lines().count();

    // The owner's reads are not messages for the lead.
    web.posts(None);
    web.ok("web.rooms", &json!({}));
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(
        lead(&hub)["phase"],
        "asleep",
        "a read does not wake the lead"
    );
    assert_eq!(
        std::fs::read_to_string(&pids).unwrap().lines().count(),
        starts
    );

    let sent = web.send("later", "wake up in the new room");
    web.answer_to("later", &sent, WAIT);
    let woke = lead(&hub);
    assert_eq!(woke["session"]["session_id"], session, "{woke}");
    assert!(hub.stop().success());
}

#[test]
fn explicit_lead_reply_and_question_follow_the_cited_room() {
    let mut hub = hub();
    hub.tool_answers();
    hub.fixture("omp", "answer.json", Some("\"internal summary\""));
    hub.start();
    ready(&hub);
    let web = Web::new(&hub);
    let sent = web.send("support", "help with a choice");
    hub.until(WAIT, || {
        std::fs::read_to_string(hub.root.join("bin/omp-data/prompts"))
            .ok()?
            .contains("help with a choice")
            .then_some(())
    });
    let (mut lead, _) = support::LeadBridge::connect(&hub);
    let (said, error) = lead.tool(&json!({
        "op":"answer","message":sent.message,"text":"my public reply"
    }));
    assert!(!error, "{said}");
    assert_eq!(web.answer_to("support", &sent, WAIT)["text"], "my public reply");
    let (said, error) = lead.tool(&json!({
        "op":"question.ask","source":sent.message,"text":"Which color?","options":["red","blue"]
    }));
    assert!(!error, "{said}");
    let question = web.wait_post("support", WAIT, |p| p["kind"] == "question");
    assert_eq!(question["reply_to"], sent.message);
    let params = json!({"question":question["question"]["id"],"option":2,"request_id":"q".repeat(128)});
    let outcome = web.ok("web.answer", &params);
    assert_eq!(web.ok("web.answer", &params), outcome);
    hub.until(WAIT, || {
        std::fs::read_to_string(hub.root.join("bin/omp-data/prompts"))
            .ok()?
            .contains("option 2 (blue)")
            .then_some(())
    });
    let posts = web.posts(Some("support"));
    assert!(posts.iter().any(|p| p["question"]["state"] == "answered"));
    assert!(posts.iter().all(|p| p["text"] != "internal summary"));
    assert!(web.posts(Some(HOME)).iter().all(|p| p["kind"] != "question"));
    assert!(hub.stop().success());
}

/// Receiving another room's POST while a turn is running must not attach its reply to
/// the active turn. A reconnect must see both linked replies, not re-run either prompt.
#[test]
fn overlapping_rooms_keep_distinct_replies_after_restart() {
    let mut hub = hub();
    hub.fixture("omp", "hold", Some("alpha-question"));
    hub.fixture("omp", "hold-busy", Some(""));
    hub.fixture("omp", "answer.json", Some("\"alpha-answer\""));
    hub.start();
    ready(&hub);
    let web = Web::new(&hub);
    let alpha = web.send_as("alpha", "alpha-question", "alpha-req");
    hub.until(WAIT, || {
        std::fs::read_dir(hub.root.join("bin/omp-data"))
            .ok()?
            .any(|e| e.is_ok_and(|f| f.file_name().to_string_lossy().starts_with("held-")))
            .then_some(())
    });
    hub.fixture("omp", "answer.json", Some("\"beta-answer\""));
    let beta = web.send_as("beta", "beta-question", "beta-req");
    hub.fixture("omp", "release", Some(""));
    assert_eq!(web.answer_to("alpha", &alpha, WAIT)["text"], "alpha-answer");
    assert_eq!(web.answer_to("beta", &beta, WAIT)["text"], "beta-answer");
    assert!(hub.stop().success());
    hub.start();
    ready(&hub);
    let web = Web::new(&hub);
    assert!(
        web.send_as("alpha", "alpha-question", "alpha-req")
            .duplicate
    );
    for (room, sent, text) in [
        ("alpha", alpha, "alpha-answer"),
        ("beta", beta, "beta-answer"),
    ] {
        let posts = web.posts(Some(room));
        let answers: Vec<_> = posts.iter().filter(|p| p["kind"] == "answer").collect();
        assert_eq!(answers.len(), 1, "{posts:?}");
        assert_eq!(answers[0]["reply_to"], sent.message);
        assert_eq!(answers[0]["text"], text);
    }
    let prompts = std::fs::read_to_string(hub.root.join("bin/omp-data/prompts")).unwrap();
    assert_eq!(prompts.matches("alpha-question").count(), 1);
    assert_eq!(prompts.matches("beta-question").count(), 1);
    assert!(hub.stop().success());
}

/// Idle resident memory of the hub with the web inbox running and the lead attached on the fake
/// OMP, with 1 and then 5 rooms in use: `VmRSS` 10 s after both are ready, as in
/// `docs/measurements.md`. `cargo test --release --test watch -- --ignored --nocapture idle_rss`.
#[test]
#[ignore = "measurement; run with --release --ignored --nocapture"]
fn idle_rss_by_rooms() {
    for n in [1u64, 5] {
        let mut hub = hub();
        hub.start();
        ready(&hub);
        let web = Web::new(&hub);
        for i in 0..n {
            let room = format!("room-{i}");
            let sent = web.send(&room, "hello");
            web.answer_to(&room, &sent, WAIT);
        }
        std::thread::sleep(Duration::from_secs(10));
        let pid = hub.json(&["status", "--json"])["pid"].as_u64().unwrap();
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        let rss = status
            .lines()
            .find(|l| l.starts_with("VmRSS:"))
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_string();
        eprintln!("MEASURE idle_rss rooms={n} vmrss_kb={rss}");
        assert!(hub.stop().success());
    }
}
