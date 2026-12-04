//! Milestone 3a acceptance checks 1-10 through the real hub with the fake OMP (`tests/support/
//! fake-omp`, rpc-ui mode with turns and goals) and the fake Discord. A test speaks for a lane's
//! bridge over the hub socket with the launch token the fake OMP recorded.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

#[path = "lanes/recovery.rs"]
mod recovery;

#[path = "lanes/tern_recovery.rs"]
mod tern_recovery;

#[path = "lanes/reopen.rs"]
mod reopen;

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::TestHub;
use support::discord::FakeDiscord;

const WAIT: Duration = Duration::from_secs(30);
const OWNER: &str = "400000000000000001";
const CH: &str = "600000000000000001";
const THREAD: &str = "600000000000000009";
/// The Korean stall alert's words (the owner's default language).
const STALL: &str = "보고도 작업 변화도 없습니다";
/// The Korean stuck alert's words.
const STUCK: &str = "분째 이어지는데";

/// Lane settings with short oversight timings; `extra` adds config lines.
fn lane_hub(extra: &str) -> (TestHub, PathBuf) {
    let hub = TestHub::new("");
    let omp = hub.install_fake("omp");
    for f in ["rpc", "turns"] {
        hub.fixture("omp", f, Some(""));
    }
    let work = hub.root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    hub.write_config(&format!(
        "[omp]\npath = \"{}\"\n[lanes]\nmodel = \"fake/primary\"\ncwd = \"{}\"\nobjection = \"2s\"\n\
         [lanes.shell]\ndeny = [\"git push\", \"rm -rf\"]\n{extra}",
        omp.display(),
        work.display()
    ));
    (hub, work)
}

fn owner_room(hub: &TestHub) -> FakeDiscord {
    let fake = FakeDiscord::start();
    fake.channel(CH, 0, None);
    let token = hub.private_file("owner-token", "fake-token");
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!("{config}{}", fake.config(&token, OWNER, &[CH])));
    fake
}

fn data(hub: &TestHub) -> PathBuf {
    hub.root.join("bin/omp-data")
}

/// Starts the hub and waits until the OMP probe finished (starts need it, DESIGN 3.4).
fn start(hub: &mut TestHub) {
    hub.start();
    hub.until(WAIT, || {
        hub.json(&["status", "--json"])["omp"]
            .is_object()
            .then_some(())
    });
}

/// One lane operation; `Err` is the CLI's refusal.
fn lane(hub: &TestHub, op: &str, params: &Value) -> Result<Value, String> {
    let text = params.to_string();
    let out = hub.cli(&["lane", op, "--json", "--params", &text]);
    if out.status.success() {
        Ok(serde_json::from_slice(&out.stdout).unwrap())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

fn open(hub: &TestHub, key: &str, extra: &Value) -> Value {
    let mut p = json!({
        "key": key,
        "title": format!("Work {key}"),
        "brief": "Do the work.",
        "checks": [{ "kind": "command", "argv": ["true"] }],
    });
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    lane(hub, "open", &p).unwrap()
}

fn record(hub: &TestHub, key: &str) -> Value {
    let all = lane(hub, "list", &json!({ "all": true })).unwrap();
    all.as_array()
        .unwrap()
        .iter()
        .find(|l| l["key"] == key)
        .cloned()
        .unwrap_or(Value::Null)
}

fn events_of(hub: &TestHub, kind: &str) -> Vec<Value> {
    hub.events()
        .into_iter()
        .filter(|e| e["kind"] == kind)
        .collect()
}

/// The lead's facts (the `detail` field) of the lane alert whose owner words hold `words`.
fn alert_detail(hub: &TestHub, words: &str) -> Option<String> {
    recovery::db(hub)
        .query_row(
            "SELECT json_extract(fields, '$.detail') FROM events \
             WHERE kind = 'lane.alert' AND text LIKE ?1 ORDER BY id DESC LIMIT 1",
            [format!("%{words}%")],
            |row| row.get(0),
        )
        .ok()
}

/// Discord hand-offs to `target` in the hub's store.
fn handed_to(hub: &TestHub, target: &str) -> i64 {
    let db = rusqlite::Connection::open_with_flags(
        hub.state().join("cataly.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    db.query_row(
        "SELECT COUNT(*) FROM handoffs WHERE relay = 'discord' AND target = ?1",
        [target],
        |r| r.get(0),
    )
    .unwrap()
}

/// Whether the hub recorded the Discord message as handed to its target (confirmed in the session
/// file), which can be a moment after the session file shows it.
fn handed(hub: &TestHub, message: u64) -> bool {
    let db = rusqlite::Connection::open_with_flags(
        hub.state().join("cataly.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    db.query_row(
        "SELECT COUNT(*) FROM handoffs WHERE relay = 'discord' AND message = ?1 \
         AND state IN ('handed', 'delivered')",
        [message.to_string()],
        |r| r.get::<_, i64>(0),
    )
    .unwrap()
        > 0
}

fn goal(hub: &TestHub, session: &Value) -> String {
    std::fs::read_to_string(data(hub).join(format!("goal-{}", session.as_str().unwrap())))
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// The reconnect key the fake OMP's bridge of this session got: its launch token is used by that
/// bridge's own hello, so a test speaks for the session as a reconnect.
fn bridge_key(hub: &TestHub, session: &Value) -> String {
    let file = data(hub).join(format!("bridge-{}", session.as_str().unwrap()));
    hub.until(WAIT, || std::fs::read_to_string(&file).ok())
}

/// A test-side bridge connection.
struct Bridge {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
}

impl Bridge {
    fn connect(hub: &TestHub, params: Value) -> (Self, Value) {
        let writer = UnixStream::connect(hub.socket()).unwrap();
        writer
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let reader = BufReader::new(writer.try_clone().unwrap());
        let mut b = Self {
            reader,
            writer,
            next: 1,
        };
        let answer = b.call("bridge.hello", params);
        (b, answer)
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let mut line = json!({ "v": 1, "id": id, "method": method });
        line["params"] = params;
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .unwrap();
        loop {
            let mut reply = String::new();
            self.reader.read_line(&mut reply).unwrap();
            let v: Value = serde_json::from_str(&reply).unwrap();
            if v["id"] == id {
                return v["ok"].clone();
            }
        }
    }

    fn lane_tool(&mut self, call: &str, session: &Value, input: Value) -> Value {
        let mut params = json!({ "call": call, "tool": "cataly_lane", "session": session });
        params["input"] = input;
        self.call("bridge.tool", params)
    }
}

fn hello(hub: &TestHub, rec: &Value) -> (Bridge, Value) {
    let key = bridge_key(hub, &rec["session_id"]);
    Bridge::connect(
        hub,
        json!({ "ext": 1, "key": key, "session": rec["session_id"], "agent": "main" }),
    )
}

/// Check 1: preview writes nothing; bad inputs are refused; request-ID dedupe.
#[test]
fn open_preview_refusals_and_dedupe() {
    let (mut hub, work) = lane_hub("");
    start(&mut hub);
    let pids = || std::fs::read_to_string(data(&hub).join("pids")).unwrap_or_default();
    let before = pids();
    let preview = open(&hub, "web-1", &json!({ "preview": true }));
    assert_eq!(preview["preview"], true);
    assert!(
        preview["brief"]
            .as_str()
            .unwrap()
            .contains("Lane instructions")
    );
    assert_eq!(
        lane(&hub, "list", &json!({ "all": true })).unwrap(),
        json!([])
    );
    assert_eq!(pids(), before, "preview started no process");
    assert!(
        !hub.state().join("sessions/lanes/web-1").exists(),
        "preview made no session directory"
    );
    let base =
        json!({ "title": "t", "brief": "b", "checks": [{ "kind": "command", "argv": ["true"] }] });
    let refused = |patch: Value| {
        let mut p = base.clone();
        for (k, v) in patch.as_object().unwrap() {
            p[k] = v.clone();
        }
        lane(&hub, "open", &p).unwrap_err()
    };
    assert!(refused(json!({ "key": "Bad Key" })).contains("key"));
    assert!(refused(json!({ "key": "lead" })).contains("reserved"));
    assert!(
        refused(json!({ "key": "ok-1", "checks": [{ "kind": "pr_merged" }] })).contains("signal 1")
    );
    assert!(refused(json!({ "key": "ok-1", "checks": "merged" })).contains("list"));
    assert!(refused(json!({ "key": "ok-1", "model": "sonnet" })).contains("exact"));
    assert!(refused(json!({ "key": "ok-1", "model": "fake/*" })).contains("exact"));
    let first = open(
        &hub,
        "web-1",
        &json!({ "request_id": "req-1", "cwd": work }),
    );
    assert_eq!(first["outcome"], "started");
    let again = open(
        &hub,
        "web-1",
        &json!({ "request_id": "req-1", "cwd": work }),
    );
    assert_eq!(
        (again["outcome"].clone(), again["repeat"].clone()),
        (json!("started"), json!(true))
    );
    let other = lane(
        &hub,
        "open",
        &json!({ "key": "web-1", "title": "other", "brief": "b", "checks": base["checks"], "request_id": "req-1" }),
    );
    assert!(other.unwrap_err().contains("other inputs"));
    hub.stop();
}

/// A model change is refused while working, but first reads the fake's running state back.
fn working_for_steering(hub: &TestHub, key: &str) {
    hub.fixture("omp", "busy", Some(""));
    let refused = lane(
        hub,
        "model",
        &json!({ "key": key, "model": "fake/primary" }),
    )
    .unwrap_err();
    assert!(refused.contains("the session is not idle"), "{refused}");
    assert_eq!(
        lane(hub, "read", &json!({ "key": key })).unwrap()["status"],
        "working"
    );
}

fn steering_commands(hub: &TestHub) -> Vec<Value> {
    std::fs::read_to_string(data(hub).join("prompts"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["type"] == "steer")
        .collect()
}

fn has_steering_receipt(hub: &TestHub, key: &str, id: &str) -> bool {
    recovery::db(hub)
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM receipts WHERE target = ?1 AND request_id = ?2 AND inbox_id IS NULL)",
            [key, id],
            |row| row.get(0),
        )
        .unwrap()
}

/// LANE req. 33: a lost steering reply never causes the same command to be written again.
#[test]
fn steer_request_ids_are_once_only_per_lane() {
    let (mut hub, _) = lane_hub("");
    start(&mut hub);
    for key in ["steer-a", "steer-b"] {
        open(&hub, key, &json!({}));
    }
    for key in ["steer-a", "steer-b"] {
        working_for_steering(&hub, key);
        let request =
            json!({ "key": key, "text": "change direction", "steer": true, "id": "same-id" });
        let first = lane(&hub, "send", &request).unwrap();
        assert!(first.as_str().unwrap().starts_with("Delivered"), "{first}");
        let again = lane(&hub, "send", &request).unwrap();
        assert!(again.as_str().unwrap().contains("earlier"), "{again}");
        assert!(has_steering_receipt(&hub, key, "same-id"));
    }
    assert_eq!(
        steering_commands(&hub).len(),
        2,
        "one command per target, not per retry"
    );
    hub.stop();
}

/// A readback that is no longer working, or an explicit refusal, leaves the ID retryable.
#[test]
fn steer_request_id_is_retryable_after_definite_refusal() {
    let (mut hub, _) = lane_hub("");
    start(&mut hub);
    open(&hub, "steer-a", &json!({}));
    working_for_steering(&hub, "steer-a");
    let request =
        json!({ "key": "steer-a", "text": "change direction", "steer": true, "id": "retry-id" });
    hub.fixture("omp", "busy", None);
    let not_ready = lane(&hub, "send", &request).unwrap();
    assert!(
        not_ready.as_str().unwrap().starts_with("NotReady"),
        "{not_ready}"
    );
    assert!(!has_steering_receipt(&hub, "steer-a", "retry-id"));
    assert_eq!(steering_commands(&hub), [] as [Value; 0]);
    working_for_steering(&hub, "steer-a");
    hub.fixture("omp", "steer-result", Some("refuse"));
    let refused = lane(&hub, "send", &request).unwrap();
    assert!(
        refused.as_str().unwrap().starts_with("Refused"),
        "{refused}"
    );
    assert!(!has_steering_receipt(&hub, "steer-a", "retry-id"));
    hub.fixture("omp", "steer-result", None);
    let accepted = lane(&hub, "send", &request).unwrap();
    assert!(
        accepted.as_str().unwrap().starts_with("Delivered"),
        "{accepted}"
    );
    let again = lane(&hub, "send", &request).unwrap();
    assert!(again.as_str().unwrap().contains("earlier"), "{again}");
    assert_eq!(
        steering_commands(&hub).len(),
        2,
        "only the refusal and accepted retry reached OMP"
    );
    hub.stop();
}

/// An uncertain steering command fences later messages, and release never erases its receipt.
#[test]
fn steer_request_id_survives_an_uncertain_result_and_release() {
    let (mut hub, _) = lane_hub("");
    start(&mut hub);
    open(&hub, "steer-a", &json!({}));
    working_for_steering(&hub, "steer-a");
    hub.fixture("omp", "steer-result", Some("unknown"));
    let request = json!({ "key": "steer-a", "text": "change direction", "steer": true, "id": "uncertain-id" });
    let uncertain = lane(&hub, "send", &request).unwrap();
    assert!(
        uncertain.as_str().unwrap().starts_with("InDoubt"),
        "{uncertain}"
    );
    assert!(
        record(&hub, "steer-a")["doubt"]
            .as_str()
            .unwrap()
            .contains("uncertain-id")
    );
    assert!(has_steering_receipt(&hub, "steer-a", "uncertain-id"));
    let blocked = lane(
        &hub,
        "send",
        &json!({ "key": "steer-a", "text": "next instruction", "id": "new-id" }),
    )
    .unwrap_err();
    assert!(blocked.contains("in doubt"), "{blocked}");
    lane(
        &hub,
        "release",
        &json!({ "key": "steer-a", "note": "checked the transcript" }),
    )
    .unwrap();
    let again = lane(&hub, "send", &request).unwrap();
    assert!(again.as_str().unwrap().contains("earlier"), "{again}");
    assert_eq!(steering_commands(&hub).len(), 1);
    hub.stop();
}

/// A receipt is a duplicate only for the same steering text.
#[test]
fn steer_request_id_rejects_different_text() {
    let (mut hub, _) = lane_hub("");
    start(&mut hub);
    open(&hub, "steer-a", &json!({}));
    working_for_steering(&hub, "steer-a");
    let mut request =
        json!({ "key": "steer-a", "text": "first instruction", "steer": true, "id": "same-id" });
    lane(&hub, "send", &request).unwrap();
    request["text"] = json!("different instruction");
    let refused = lane(&hub, "send", &request).unwrap_err();
    assert!(refused.contains("different text"), "{refused}");
    request["text"] = json!("first instruction");
    let again = lane(&hub, "send", &request).unwrap();
    assert!(again.as_str().unwrap().contains("earlier"), "{again}");
    assert_eq!(steering_commands(&hub).len(), 1);
    hub.stop();
}

/// The incident of 2026-12-01: the lead writes to a lane deep in one long turn. The message goes
/// as a steer (not a follow-up held to the turn's end), OMP takes it in at the turn's next tool
/// boundary, and its entry confirms it while the turn still runs: nothing in doubt, no alert, no
/// fence.
#[test]
fn a_message_to_a_lane_in_a_long_turn_is_steered_in_and_confirmed() {
    let (mut hub, work) = lane_hub("");
    start(&mut hub);
    std::fs::write(data(&hub).join("hold"), "Lane instructions").unwrap();
    open(&hub, "ci-speed", &json!({ "cwd": work }));
    let rec = record(&hub, "ci-speed");
    let file = PathBuf::from(rec["session_file"].as_str().unwrap());
    hub.until(WAIT, || {
        (lane(&hub, "read", &json!({ "key": "ci-speed" })).unwrap()["status"] == "working")
            .then_some(())
    });
    lane(
        &hub,
        "send",
        &json!({ "key": "ci-speed", "text": "CI is green now, go on" }),
    )
    .unwrap();
    let prompts = || std::fs::read_to_string(data(&hub).join("prompts")).unwrap_or_default();
    hub.until(WAIT, || {
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("CI is green now, go on")
            .then_some(())
    });
    let delivery = |hub: &TestHub| -> (String, String) {
        recovery::db(hub)
            .query_row(
                "SELECT kind, state FROM deliveries WHERE target = 'ci-speed' \
                 AND text LIKE '%CI is green now%'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    };
    hub.until(WAIT, || (delivery(&hub).1 == "delivered").then_some(()));
    assert_eq!(delivery(&hub).0, "steer");
    let sent: Vec<Value> = prompts()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|l| l["message"].as_str().unwrap().contains("CI is green now"))
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["type"], "steer");
    assert!(sent[0]["message"].as_str().unwrap().starts_with("[cataly:"));
    // The turn still runs: the message reached it before its end.
    assert_eq!(
        lane(&hub, "read", &json!({ "key": "ci-speed" })).unwrap()["status"],
        "working"
    );
    assert!(record(&hub, "ci-speed")["doubt"].is_null());
    assert_eq!(events_of(&hub, "delivery.in_doubt"), [] as [Value; 0]);
    assert!(
        events_of(&hub, "lane.alert")
            .iter()
            .all(|e| !e["text"].as_str().unwrap_or_default().contains("doubt")),
        "{:?}",
        events_of(&hub, "lane.alert")
    );
    std::fs::write(data(&hub).join("release"), "").unwrap();
    hub.stop();
}

/// Both sides of the write retain the same durable fence when the hub dies before settlement.
#[test]
fn steer_request_id_crash_keeps_the_fence_after_restart() {
    for (point, written) in [("steer_reserved", 0), ("steer_written", 1)] {
        let (mut hub, _) = lane_hub("");
        hub.env.push(("CATALY_FAULT".into(), PathBuf::from(point)));
        start(&mut hub);
        open(&hub, "steer-a", &json!({}));
        working_for_steering(&hub, "steer-a");
        let request = json!({ "key": "steer-a", "text": "change direction", "steer": true, "id": "crash-id" });
        assert!(lane(&hub, "send", &request).is_err());
        assert!(!hub.wait_exit(WAIT).success());
        assert!(has_steering_receipt(&hub, "steer-a", "crash-id"));
        assert_eq!(steering_commands(&hub).len(), written);
        hub.env.clear();
        hub.fixture("omp", "busy", None);
        start(&mut hub);
        let rec = hub.until(WAIT, || {
            let rec = record(&hub, "steer-a");
            (rec["live"] == true).then_some(rec)
        });
        assert!(
            rec["doubt"]
                .as_str()
                .is_some_and(|d| d.contains("crash-id")),
            "{point}: {rec}"
        );
        let repeat = lane(&hub, "send", &request).unwrap_err();
        assert!(repeat.contains("in doubt"), "{repeat}");
        let fresh = lane(
            &hub,
            "send",
            &json!({ "key": "steer-a", "text": "new instruction", "id": "new-id" }),
        )
        .unwrap_err();
        assert!(fresh.contains("in doubt"), "{fresh}");
        lane(
            &hub,
            "release",
            &json!({ "key": "steer-a", "note": "checked the transcript" }),
        )
        .unwrap();
        let again = lane(&hub, "send", &request).unwrap();
        assert!(again.as_str().unwrap().contains("earlier"), "{again}");
        assert_eq!(
            steering_commands(&hub).len(),
            written,
            "restart and release never resend"
        );
        hub.stop();
    }
}

/// Check 2: a model mismatch at start keeps the process, sends no brief, marks the start held and
/// tells the lead.
#[test]
fn model_mismatch_holds_the_start() {
    let (mut hub, _) = lane_hub("");
    let owner = owner_room(&hub);
    hub.fixture("omp", "model", Some("fake/other"));
    start(&mut hub);
    let out = open(&hub, "m-1", &json!({}));
    assert_eq!(out["outcome"], "start held: model");
    let rec = record(&hub, "m-1");
    assert_eq!(rec["state"], "held");
    assert!(
        rec["status"]
            .as_str()
            .unwrap()
            .contains("start held: model"),
        "{rec}"
    );
    assert_eq!(rec["live"], true, "the process is kept for inspection");
    let file = std::fs::read_to_string(rec["session_file"].as_str().unwrap()).unwrap();
    assert!(!file.contains("Lane instructions"), "no brief was sent");
    assert!(goal(&hub, &rec["session_id"]).is_empty(), "no goal was set");
    let alerts = hub.until(WAIT, || {
        let a = events_of(&hub, "lane.alert");
        (!a.is_empty()).then_some(a)
    });
    assert!(
        alerts[0]["text"]
            .as_str()
            .unwrap()
            .contains("시작을 보류했습니다")
    );
    owner.wait(WAIT, |fake| {
        fake.bot_messages(CH)
            .iter()
            .any(|message| {
                let text = message["content"].as_str().unwrap();
                text.contains("m-1") && text.contains("시작을 보류했습니다")
            })
            .then_some(())
    });
    hub.stop();
}

/// Plan §7: OMP refusing the lane's goal warns the owner and the lane runs without one (before
/// 0.2.9 the start was held "unconfirmed").
#[test]
fn a_refused_goal_warns_and_the_lane_runs() {
    let (mut hub, _) = lane_hub("");
    hub.fixture("omp", "goal-refuse", Some(""));
    start(&mut hub);
    let out = open(&hub, "g-1", &json!({}));
    assert_eq!(out["outcome"], "started", "{out}");
    let rec = record(&hub, "g-1");
    assert_eq!(rec["state"], "running", "{rec}");
    assert!(goal(&hub, &rec["session_id"]).is_empty(), "no goal was set");
    let file = std::fs::read_to_string(rec["session_file"].as_str().unwrap()).unwrap();
    assert!(file.contains("Lane instructions"), "the brief was sent");
    let alerts = hub.until(WAIT, || {
        let a = events_of(&hub, "lane.alert");
        (!a.is_empty()).then_some(a)
    });
    let text = alerts[0]["text"].as_str().unwrap();
    assert!(
        text.contains("목표 없이 진행합니다") && !text.contains("goal"),
        "{text}"
    );
    hub.stop();
}

/// Plan §7: a long answer to a lane's dialog is judged by the dialog, not by its size (answers
/// over 64 KiB were refused before 0.2.9).
#[test]
fn a_long_dialog_answer_is_not_refused_for_its_size() {
    let (mut hub, _) = lane_hub("");
    start(&mut hub);
    open(&hub, "a-1", &json!({}));
    let long = "x".repeat(70 * 1024);
    let answer = json!({ "key": "a-1", "dialog": "none", "answer": { "value": long } });
    let err = lane(&hub, "answer", &answer).unwrap_err();
    assert!(err.contains("no such pending dialog"), "{err}");
    hub.stop();
}

/// With `[lanes] owner_alerts = false` a lane alert that needs no action now (a refused goal) is
/// recorded for the lead but routed to no destination, while an urgent one (a held start) still
/// posts to the owner's home room, so a held lane never waits on a lead that is not running. An
/// event's deliveries are written in the same transaction as the event, so the counts are final
/// once both events show.
#[test]
fn owner_alerts_off_keeps_only_urgent_lane_alerts_in_the_home_room() {
    let (mut hub, _) = lane_hub("");
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&config.replace("[lanes]\n", "[lanes]\nowner_alerts = false\n"));
    let _owner = owner_room(&hub);
    hub.fixture("omp", "goal-refuse", Some(""));
    start(&mut hub);
    assert_eq!(open(&hub, "g-1", &json!({}))["outcome"], "started");
    hub.fixture("omp", "goal-refuse", None);
    hub.fixture("omp", "model", Some("fake/other"));
    assert_eq!(
        open(&hub, "m-1", &json!({}))["outcome"],
        "start held: model"
    );
    hub.until(WAIT, || {
        (events_of(&hub, "lane.alert").len() >= 2).then_some(())
    });
    let routed = |what: &str| -> i64 {
        recovery::db(&hub)
            .query_row(
                "SELECT COUNT(*) FROM event_deliveries d JOIN events e ON e.id = d.event_id \
                 WHERE e.kind = 'lane.alert' AND e.text LIKE ?1",
                [format!("%{what}%")],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(routed("목표 없이"), 0, "a non-urgent alert was routed");
    assert_eq!(
        routed("시작을 보류"),
        1,
        "a held start missed the home room"
    );
    hub.stop();
}

/// Check 3: report authority and evidence novelty.
#[test]
fn reports_need_the_current_run_and_novelty_counts_only_new_evidence() {
    let (mut hub, work) = lane_hub("");
    start(&mut hub);
    open(&hub, "r-1", &json!({}));
    let rec = record(&hub, "r-1");
    std::fs::write(work.join("out.txt"), "result").unwrap();
    let (mut b, answer) = hello(&hub, &rec);
    assert_eq!(answer["role"], "lane", "{answer}");
    assert_eq!(answer["pin"], "fake/primary");
    let report = |b: &mut Bridge, call: &str, session: &Value| {
        b.lane_tool(
            call,
            session,
            json!({ "op": "report", "kind": "progress", "text": "built it", "files": ["out.txt"] }),
        )
    };
    let first = report(&mut b, "c1", &rec["session_id"]);
    assert!(
        first["text"]
            .as_str()
            .unwrap()
            .contains("1 of 1 attached items count as new"),
        "{first}"
    );
    let again = report(&mut b, "c2", &rec["session_id"]);
    assert!(
        again["text"].as_str().unwrap().contains("seen before"),
        "{again}"
    );
    // Another session's connection is refused: the hello named a session the lane does not own.
    open(&hub, "r-2", &json!({}));
    let other = record(&hub, "r-2");
    let (mut b2, _) = Bridge::connect(
        &hub,
        json!({ "ext": 1, "key": bridge_key(&hub, &other["session_id"]), "session": "not-this-one", "agent": "main" }),
    );
    let refused = report(&mut b2, "c3", &json!("not-this-one"));
    assert_eq!(refused["error"], true);
    assert!(
        refused["text"]
            .as_str()
            .unwrap()
            .contains("the lane moved on")
    );
    // An earlier run: park and reopen; the old connection's run is gone.
    lane(&hub, "park", &json!({ "key": "r-1", "reason": "later" })).unwrap();
    let closed = report(&mut b, "c4", &rec["session_id"]);
    assert!(
        closed["text"]
            .as_str()
            .unwrap()
            .contains("the lane moved on"),
        "a closed lane"
    );
    lane(&hub, "reopen", &json!({ "key": "r-1" })).unwrap();
    let earlier = report(&mut b, "c5", &rec["session_id"]);
    assert!(
        earlier["text"]
            .as_str()
            .unwrap()
            .contains("the lane moved on"),
        "an earlier run"
    );
    hub.stop();
}

/// EVR req. 31: repeating a recorded step does not reopen its file evidence or alter the record.
#[test]
fn repeated_step_with_removed_file_is_unchanged() {
    let (mut hub, work) = lane_hub("");
    start(&mut hub);
    open(&hub, "step-file", &json!({}));
    let rec = record(&hub, "step-file");
    let (mut b, _) = hello(&hub, &rec);
    std::fs::write(work.join("out.txt"), "result").unwrap();
    let input = json!({
        "op": "step", "name": "build", "result": "built", "evidence": "out.txt",
        "receipts": ["build-1"], "files": ["out.txt"]
    });
    let first = b.lane_tool("first", &rec["session_id"], input.clone());
    assert_eq!(first["text"], "step 'build' recorded", "{first}");
    let before = b.lane_tool("before", &rec["session_id"], json!({ "op": "steps" }));

    std::fs::remove_file(work.join("out.txt")).unwrap();
    let again = b.lane_tool("again", &rec["session_id"], input.clone());
    assert_eq!(again["error"], false, "{again}");
    assert_eq!(again["text"], "step 'build' unchanged (recorded before)");
    let after = b.lane_tool("after", &rec["session_id"], json!({ "op": "steps" }));
    assert_eq!(after, before, "the original step stays intact");

    for (field, value) in [
        ("result", json!("different")),
        ("evidence", json!("elsewhere.txt")),
        ("receipts", json!(["build-2"])),
    ] {
        let mut changed = input.clone();
        changed[field] = value;
        let refused = b.lane_tool(field, &rec["session_id"], changed);
        assert_eq!(refused["error"], true, "{refused}");
        assert_eq!(
            refused["text"],
            "step 'build' is recorded with other content"
        );
    }
    let mut fresh = input;
    fresh["name"] = json!("another");
    let refused = b.lane_tool("fresh", &rec["session_id"], fresh);
    assert_eq!(refused["error"], true, "{refused}");
    assert_eq!(refused["text"], "out.txt: missing");
    hub.stop();
}

/// The unchanged reply also survives the bridge no longer having a tool's evidence facts.
#[test]
fn repeated_step_without_tool_facts_is_unchanged() {
    let (mut hub, _) = lane_hub("");
    start(&mut hub);
    open(&hub, "step-tool", &json!({}));
    let rec = record(&hub, "step-tool");
    let (mut b, _) = hello(&hub, &rec);
    let input = json!({
        "op": "step", "name": "build", "result": "built", "evidence": "write-1",
        "calls": ["write-1"]
    });
    let first = b.call(
        "bridge.tool",
        json!({
            "call": "first", "tool": "cataly_lane", "session": rec["session_id"],
            "input": input,
            "facts": [{ "call": "write-1", "tool": "write", "seen": true, "fingerprint": "result" }]
        }),
    );
    assert_eq!(first["text"], "step 'build' recorded", "{first}");
    let again = b.lane_tool("again", &rec["session_id"], input.clone());
    assert_eq!(again["error"], false, "{again}");
    assert_eq!(again["text"], "step 'build' unchanged (recorded before)");
    let mut fresh = input;
    fresh["name"] = json!("another");
    let refused = b.lane_tool("fresh", &rec["session_id"], fresh);
    assert_eq!(refused["error"], true, "{refused}");
    assert_eq!(
        refused["text"],
        "no tool facts from the bridge; nothing was recorded"
    );
    hub.stop();
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "git {args:?}");
}

/// The quiet claim notice never went out; it belonged to that run and ends with it, so a reopen
/// starts with an empty inbox apart from its own note.
fn reopen_leaves_the_claim_notice_behind(hub: &TestHub, closed: &Value) {
    assert!(
        closed["receipt"]
            .to_string()
            .contains("1 unsent note(s) retired"),
        "{closed}"
    );
    let note = json!({ "key": "c-ok", "note": "one more thing" });
    let reopened = lane(hub, "reopen", &note).unwrap();
    assert!(
        reopened.as_str().unwrap().starts_with("resumed on session"),
        "{reopened}"
    );
    let file = record(hub, "c-ok")["session_file"]
        .as_str()
        .unwrap()
        .to_string();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("one more thing"), "{text}");
    assert!(!text.contains("[claim recorded]"), "{text}");
    lane(hub, "close", &json!({ "key": "c-ok", "note": "done" })).unwrap();
}

/// Check 4: claim, objection window and automatic close; unsent work and a failing check object;
/// a crash after the close intent resumes the close from its step.
#[test]
fn claims_object_on_unsent_work_and_failing_checks_and_close_survives_a_crash() {
    let (mut hub, work) = lane_hub("");
    let repo = work.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("a.txt"), "1").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-qm", "one"]);
    start(&mut hub);
    open(
        &hub,
        "c-fail",
        &json!({ "checks": [{ "kind": "command", "argv": ["false"] }] }),
    );
    open(&hub, "c-git", &json!({ "cwd": repo }));
    std::fs::write(repo.join("a.txt"), "2").unwrap();
    for key in ["c-fail", "c-git"] {
        let out = lane(
            &hub,
            "claim",
            &json!({ "key": key, "evidence": "report 1" }),
        )
        .unwrap();
        assert!(out.as_str().unwrap().contains("closes at"));
    }
    let rejected = |key: &str| {
        hub.until(WAIT, || {
            let r = record(&hub, key);
            (r["state"] == "rejected").then_some(r)
        })
    };
    let failed = rejected("c-fail");
    assert!(
        failed["objection"].to_string().contains("check failed"),
        "{failed}"
    );
    let unsent = rejected("c-git");
    assert!(
        unsent["objection"].to_string().contains("unsent work"),
        "{unsent}"
    );
    // An unopposed claim closes by itself after the window. A local path in its evidence is masked,
    // not refused (plan §7; refused before 0.2.9).
    open(&hub, "c-ok", &json!({}));
    let evidence = "report 1, log /home/someone/proj/test.log";
    lane(
        &hub,
        "claim",
        &json!({ "key": "c-ok", "evidence": evidence }),
    )
    .unwrap();
    let shown = hub.until(WAIT, || {
        let claimed = events_of(&hub, "lane.claimed");
        let text = serde_json::to_string(&claimed).unwrap();
        text.contains("c-ok").then_some(text)
    });
    assert!(
        shown.contains("report 1, log [path removed]") && !shown.contains("/home/someone"),
        "{shown}"
    );
    let closed = hub.until(WAIT, || {
        let r = record(&hub, "c-ok");
        (r["state"] == "closed").then_some(r)
    });
    assert_eq!(closed["outcome"], "completed");
    reopen_leaves_the_claim_notice_behind(&hub, &closed);
    // A crash right after the close intent: the next hub finishes the close.
    open(&hub, "c-crash", &json!({}));
    hub.stop();
    hub.env.push((
        "CATALY_FAULT".into(),
        PathBuf::from("lane_after_close_intent"),
    ));
    start(&mut hub);
    hub.until(WAIT, || {
        (record(&hub, "c-crash")["live"] == true).then_some(())
    });
    let _ = lane(&hub, "close", &json!({ "key": "c-crash", "note": "done" }));
    hub.wait_exit(WAIT);
    hub.env.clear();
    start(&mut hub);
    let done = hub.until(WAIT, || {
        let r = record(&hub, "c-crash");
        (r["state"] == "closed").then_some(r)
    });
    assert_eq!(done["outcome"], "completed");
    assert!(
        done["receipt"].to_string().contains("pass command true"),
        "{done}"
    );
    hub.stop();
}

/// Check 5: pause confirms the goal paused first; resume restores; a held lane that starts a turn
/// stays held and the lead hears it once per active stretch. A held lane's goal is paused, so the
/// hub delivers nothing into it (HOST req. 50): the owner's thread message waits in the lane's inbox
/// until the resume, and the turn a held lane starts is its own (a background job's result).
#[test]
fn pause_resume_and_a_held_lane_that_turns() {
    let fake = FakeDiscord::start();
    let (mut hub, work) = lane_hub("");
    let token = hub.private_file("token", "fake-token");
    fake.channel(CH, 0, None);
    fake.thread(THREAD, CH);
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!("{config}{}", fake.config(&token, OWNER, &[CH])));
    start(&mut hub);
    open(
        &hub,
        "p-1",
        &json!({ "thread": format!("discord:{THREAD}"), "cwd": work }),
    );
    let rec = record(&hub, "p-1");
    let id = rec["session_id"].as_str().unwrap();
    let session_file = || std::fs::read_to_string(rec["session_file"].as_str().unwrap()).unwrap();
    assert_eq!(goal(&hub, &rec["session_id"]), "active");
    lane(
        &hub,
        "pause",
        &json!({ "key": "p-1", "reason": "owner said wait" }),
    )
    .unwrap();
    let held = record(&hub, "p-1");
    assert_eq!(
        (held["state"].clone(), goal(&hub, &rec["session_id"])),
        (json!("held"), "paused".to_string())
    );
    // The owner writes in the lane's thread: the message is the lane's and waits while it is held.
    hub.until(WAIT, || {
        (hub.json(&["discord", "status", "--json"])["healthy"] == true).then_some(())
    });
    fake.say(FakeDiscord::message(
        THREAD,
        700_000_000_000_000_001,
        OWNER,
        "how is it going?",
    ));
    // Handed to the lane: its answer is the lane's, so the relay counts no answer waiting for it.
    hub.until(WAIT, || (handed_to(&hub, "p-1") == 1).then_some(()));
    assert_eq!(
        hub.json(&["discord", "status", "--json"])["counts"]["answers_waiting"],
        0
    );
    // The held lane turns by itself: it stays held, the lead hears it once for the stretch.
    let held_alerts = || {
        events_of(&hub, "lane.alert")
            .into_iter()
            .filter(|e| e["text"].as_str().unwrap().contains("보류 중에 턴을"))
            .count()
    };
    std::fs::write(data(&hub).join(format!("background-{id}")), "").unwrap();
    hub.until(WAIT, || (held_alerts() == 1).then_some(()));
    hub.until(WAIT, || {
        session_file()
            .contains("background result read")
            .then_some(())
    });
    assert_eq!(record(&hub, "p-1")["state"], "held");
    assert_eq!(goal(&hub, &rec["session_id"]), "paused");
    assert!(
        !session_file().contains("how is it going?"),
        "nothing is delivered into a held lane"
    );
    // The next stretch after it went idle is reported again.
    std::thread::sleep(Duration::from_secs(1));
    std::fs::write(data(&hub).join(format!("background-{id}")), "").unwrap();
    hub.until(WAIT, || (held_alerts() == 2).then_some(()));
    lane(&hub, "resume", &json!({ "key": "p-1" })).unwrap();
    let back = record(&hub, "p-1");
    assert_eq!(
        (back["state"].clone(), goal(&hub, &rec["session_id"])),
        (json!("running"), "active".to_string())
    );
    hub.until(WAIT, || {
        session_file().contains("how is it going?").then_some(())
    });
    hub.stop();
}

/// A lane that paused its own goal to wait for an answer is not held: the owner's thread message
/// and the lead's message each resume the goal and are delivered (LANE req. 47). A goal blocked by
/// its budget keeps them out, and the lead hears the real reason.
#[test]
fn a_lane_waiting_with_its_own_paused_goal_gets_the_answer() {
    let fake = FakeDiscord::start();
    let (mut hub, work) = lane_hub("[lanes.oversight]\nsweep = \"1s\"\n");
    let token = hub.private_file("token", "fake-token");
    fake.channel(CH, 0, None);
    fake.thread(THREAD, CH);
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!("{config}{}", fake.config(&token, OWNER, &[CH])));
    start(&mut hub);
    open(
        &hub,
        "w-1",
        &json!({ "thread": format!("discord:{THREAD}"), "cwd": work }),
    );
    let rec = record(&hub, "w-1");
    let id = rec["session_id"].as_str().unwrap();
    let session_file = || std::fs::read_to_string(rec["session_file"].as_str().unwrap()).unwrap();
    hub.until(WAIT, || {
        (hub.json(&["discord", "status", "--json"])["healthy"] == true).then_some(())
    });
    // The lane sets its goal to `status` in a turn of its own, as OMP's goal tool does while the
    // lane waits on the owner.
    let set_goal_in_a_turn = |status: &str| {
        let before = session_file().matches("background result read").count();
        std::fs::write(data(&hub).join(format!("goal-{id}")), status).unwrap();
        std::fs::write(data(&hub).join(format!("background-{id}")), "").unwrap();
        hub.until(WAIT, || {
            (session_file().matches("background result read").count() > before).then_some(())
        });
    };
    set_goal_in_a_turn("paused");
    fake.say(FakeDiscord::message(
        THREAD,
        700_000_000_000_000_001,
        OWNER,
        "A, the first design",
    ));
    hub.until(WAIT, || {
        session_file().contains("A, the first design").then_some(())
    });
    assert_eq!(goal(&hub, &rec["session_id"]), "active");
    assert_eq!(record(&hub, "w-1")["state"], "running");
    let resumed = || {
        events_of(&hub, "lane.alert")
            .into_iter()
            .filter(|e| e["text"].as_str().unwrap().contains("다시 이어 갑니다"))
            .count()
    };
    assert_eq!(resumed(), 1);
    // The lead's message does the same.
    set_goal_in_a_turn("paused");
    lane(
        &hub,
        "send",
        &json!({ "key": "w-1", "text": "the owner picked A" }),
    )
    .unwrap();
    hub.until(WAIT, || {
        session_file().contains("the owner picked A").then_some(())
    });
    assert_eq!(goal(&hub, &rec["session_id"]), "active");
    assert_eq!(resumed(), 2);
    // A goal blocked by its budget is not the lane's to lift: the message waits and the lead
    // hears why.
    set_goal_in_a_turn("budget-limited");
    fake.say(FakeDiscord::message(
        THREAD,
        700_000_000_000_000_002,
        OWNER,
        "any news?",
    ));
    hub.until(WAIT, || {
        events_of(&hub, "lane.alert")
            .into_iter()
            .find(|e| e["text"].as_str().unwrap().contains("아직 받지 못하고"))
    });
    let detail = alert_detail(&hub, "아직 받지 못하고").unwrap();
    assert!(
        detail.contains("the goal is blocked by its budget"),
        "the lead hears why: {detail}"
    );
    assert!(!session_file().contains("any news?"));
    assert_eq!(resumed(), 2);
    hub.stop();
}

/// Check 6: park, then reopen on the exact file with a new run ID; a header naming another session
/// refuses the reopen.
#[test]
fn park_and_reopen_on_the_exact_session() {
    let (mut hub, _) = lane_hub("");
    start(&mut hub);
    open(&hub, "k-1", &json!({}));
    open(&hub, "k-2", &json!({}));
    let before = record(&hub, "k-1");
    let parked = lane(
        &hub,
        "park",
        &json!({ "key": "k-1", "reason": "waiting for review", "condition": "PR approved" }),
    )
    .unwrap();
    assert_eq!(parked, json!("closed parked"));
    let rec = record(&hub, "k-1");
    assert_eq!(
        (
            rec["state"].clone(),
            rec["outcome"].clone(),
            rec["live"].clone()
        ),
        (json!("closed"), json!("parked"), json!(false))
    );
    lane(
        &hub,
        "reopen",
        &json!({ "key": "k-1", "note": "review is in" }),
    )
    .unwrap();
    let after = record(&hub, "k-1");
    assert_eq!(after["state"], "running");
    assert_eq!(after["session_id"], before["session_id"]);
    assert_eq!(after["session_file"], before["session_file"]);
    assert_ne!(after["run_id"], before["run_id"]);
    lane(&hub, "park", &json!({ "key": "k-2", "reason": "later" })).unwrap();
    let k2 = record(&hub, "k-2");
    let path = k2["session_file"].as_str().unwrap();
    let text = std::fs::read_to_string(path).unwrap();
    let forged = text.replacen(
        k2["session_id"].as_str().unwrap(),
        "00000000-0000-0000-0000-000000000000",
        1,
    );
    std::fs::write(path, forged).unwrap();
    let refused = lane(&hub, "reopen", &json!({ "key": "k-2" })).unwrap();
    let refused = refused.as_str().unwrap();
    assert!(
        refused.starts_with("held:") && refused.contains("another session"),
        "{refused}"
    );
    let held = record(&hub, "k-2");
    assert_eq!(held["state"], "closed");
    assert_eq!(held["session_id"], k2["session_id"]);
    assert_eq!(held["run_id"], k2["run_id"]);
    hub.stop();
}

/// Retired per-lane rules no longer veto commands; rule 0, bridge identity and model guards stay.
#[test]
fn shell_keeps_rule_zero_without_lane_grants() {
    let (mut hub, _) = lane_hub("");
    start(&mut hub);
    open(&hub, "s-1", &json!({}));
    let rec = record(&hub, "s-1");
    let stored: String = recovery::db(&hub)
        .query_row("SELECT record FROM lanes WHERE key = 's-1'", [], |row| {
            row.get(0)
        })
        .unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    for field in ["deny", "allow", "grants", "last_block", "ceilings", "watch"] {
        assert!(
            stored.get(field).is_some(),
            "rollback field {field}: {stored}"
        );
    }
    let (mut b, answer) = hello(&hub, &rec);
    assert_eq!(answer["shell"], true);
    let shell = |b: &mut Bridge, command: &str| {
        b.call(
            "bridge.shell",
            json!({ "tool": "bash", "command": command, "session": rec["session_id"] }),
        )
    };
    assert_eq!(shell(&mut b, "ls -la")["allow"], true);
    assert_eq!(shell(&mut b, "git push origin main")["allow"], true);
    assert_eq!(shell(&mut b, "rm -rf scratch")["allow"], true);
    // The lane's own tool named in bash is refused with a pointer to the direct call (DESIGN 12.2
    // A13); the tool name by path is judged by the rules as usual.
    let report = "cataly_lane report --kind progress --text 'ready' 2>&1 | head -5";
    for line in [report.to_string(), format!("ls; {report}")] {
        let refused = shell(&mut b, &line).to_string();
        let pointer = "\"allow\":false,\"reason\":\"No command ran: cataly_lane is a tool";
        assert!(refused.contains(pointer), "{refused}");
    }
    assert_eq!(
        shell(&mut b, "/tmp/cataly_lane report --text 'git push'")["allow"],
        true
    );
    assert_eq!(shell(&mut b, "omp usage reset")["allow"], false);
    assert!(
        lane(
            &hub,
            "grant",
            &json!({"key": "s-1", "rule": 1, "reason": "approved"})
        )
        .unwrap_err()
        .contains("unknown lane op")
    );
    assert_eq!(
        b.call("bridge.shell", json!({ "tool": "bash", "command": 7 }))["allow"],
        false,
        "no command string"
    );
    // A subagent spawn needs the session on disk (EXT req. 34).
    assert_eq!(
        b.call("bridge.shell", json!({ "tool": "task", "saved": false }))["allow"],
        false
    );
    assert_eq!(
        b.call("bridge.shell", json!({ "tool": "task", "saved": true }))["allow"],
        true
    );
    // The model barrier: the pin or the fallback OMP announced passes; anything else holds the turn.
    let model = |b: &mut Bridge, facts: Value| b.call("bridge.model", facts)["allow"].clone();
    assert_eq!(model(&mut b, json!({ "model": "fake/Primary" })), true);
    assert_eq!(model(&mut b, json!({ "model": "fake/other" })), false);
    assert_eq!(
        model(
            &mut b,
            json!({ "model": "fake/other", "fallback": "fake/other:high" })
        ),
        true
    );
    // The owner reads plain words; the lead gets the facts.
    let detail = hub.until(WAIT, || alert_detail(&hub, "이번 턴을 멈췄습니다"));
    assert!(
        detail.contains("pinned fake/primary; OMP is on fake/other"),
        "{detail}"
    );
    // A session that belongs to no open lane is blocked.
    lane(
        &hub,
        "abandon",
        &json!({ "key": "s-1", "reason": "done with it" }),
    )
    .unwrap();
    assert_eq!(shell(&mut b, "ls")["allow"], false);
    hub.stop();
}

/// Check 8: at most two reminders while idle, then one stall alert that ends them; the cost ceiling
/// holds the lane and reaches OMP as `--max-cost`. A stall due first supersedes a late reminder, so
/// the reminder count before it depends on load and only its bound is checked.
#[test]
fn oversight_reminds_alerts_once_and_holds_at_the_ceiling() {
    let (mut hub, _) = lane_hub(
        "[lanes.oversight]\nfirst_reminder = \"2s\"\nsecond_reminder = \"3s\"\nstall = \"8s\"\nsweep = \"1s\"\n",
    );
    start(&mut hub);
    let opened = Instant::now();
    open(&hub, "o-1", &json!({}));
    let rec = record(&hub, "o-1");
    let file = PathBuf::from(rec["session_file"].as_str().unwrap());
    let reminders = |_: &TestHub| {
        std::fs::read_to_string(&file)
            .unwrap_or_default()
            .matches("[reminder ")
            .count()
    };
    let stall = hub.until(WAIT, || {
        let s: Vec<Value> = events_of(&hub, "lane.alert")
            .into_iter()
            .filter(|e| e["text"].as_str().unwrap().contains(STALL))
            .collect();
        (!s.is_empty()).then_some(s)
    });
    assert!(opened.elapsed() >= Duration::from_secs(8));
    std::thread::sleep(Duration::from_secs(4));
    let sent = reminders(&hub);
    assert!(sent <= 2, "at most two reminders: {sent}");
    let stalls = events_of(&hub, "lane.alert")
        .into_iter()
        .filter(|e| e["text"].as_str().unwrap().contains(STALL))
        .count();
    assert_eq!((stalls, stall.len()), (1, 1), "one stall alert per round");
    // Cost ceiling: on the command line, and reaching it holds the lane.
    open(&hub, "o-2", &json!({ "ceilings": { "cost": 0.5 } }));
    let argv = std::fs::read_to_string(data(&hub).join("argv")).unwrap();
    assert!(argv.contains("--max-cost=0.5"), "{argv}");
    let r2 = record(&hub, "o-2");
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(r2["session_file"].as_str().unwrap())
        .unwrap();
    writeln!(
        f,
        r#"{{"type":"message","id":"u1","message":{{"role":"assistant","content":[],"usage":{{"input":10,"output":5,"cost":{{"total":0.75}}}}}}}}"#
    )
    .unwrap();
    let held = hub.until(WAIT, || {
        let r = record(&hub, "o-2");
        (r["state"] == "held").then_some(r)
    });
    assert_eq!(held["held_by"], "oversight");
    assert!(held["reason"].as_str().unwrap().contains("ceiling reached"));
    assert_eq!(goal(&hub, &r2["session_id"]), "paused");
    hub.stop();
}

/// With oversight switched off only the reminders and the alerts stop: an unopposed claim still
/// closes after its window and a reached ceiling still holds the lane.
#[test]
fn oversight_off_still_closes_claims_and_holds_at_the_ceiling() {
    let (mut hub, _) = lane_hub(
        "[lanes.oversight]\nenabled = false\nfirst_reminder = \"1s\"\nsecond_reminder = \"2s\"\nstall = \"3s\"\nsweep = \"1s\"\n",
    );
    start(&mut hub);
    let opened = Instant::now();
    open(&hub, "f-quiet", &json!({}));
    open(&hub, "f-1", &json!({}));
    lane(
        &hub,
        "claim",
        &json!({ "key": "f-1", "evidence": "report 1" }),
    )
    .unwrap();
    let closed = hub.until(WAIT, || {
        let r = record(&hub, "f-1");
        (r["state"] == "closed").then_some(r)
    });
    assert_eq!(closed["outcome"], "completed");
    open(&hub, "f-2", &json!({ "ceilings": { "cost": 0.5 } }));
    let r2 = record(&hub, "f-2");
    let file = r2["session_file"].as_str().unwrap().to_string();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    writeln!(
        f,
        r#"{{"type":"message","id":"u1","message":{{"role":"assistant","content":[],"usage":{{"input":10,"output":5,"cost":{{"total":0.75}}}}}}}}"#
    )
    .unwrap();
    let held = hub.until(WAIT, || {
        let r = record(&hub, "f-2");
        (r["state"] == "held").then_some(r)
    });
    assert_eq!(held["held_by"], "oversight");
    // Past the stall time plus two sweeps, the running lane heard nothing.
    std::thread::sleep(Duration::from_secs(6).saturating_sub(opened.elapsed()));
    let quiet = record(&hub, "f-quiet");
    let text = std::fs::read_to_string(quiet["session_file"].as_str().unwrap()).unwrap();
    assert!(!text.contains("[reminder "), "{text}");
    let stalls = events_of(&hub, "lane.alert")
        .into_iter()
        .filter(|e| e["text"].as_str().unwrap().contains(STALL))
        .count();
    assert_eq!(stalls, 0, "no stall alert while switched off");
    hub.stop();
}

/// A step with new evidence starts a new round (COORD req. 7): after one stall alert, a lane that
/// moves on only through steps is alerted again when it stalls again.
#[test]
fn a_step_with_new_evidence_starts_a_new_round() {
    let (mut hub, work) = lane_hub(
        "[lanes.oversight]\nfirst_reminder = \"1s\"\nsecond_reminder = \"2s\"\nstall = \"3s\"\nsweep = \"1s\"\n",
    );
    start(&mut hub);
    open(&hub, "s-1", &json!({}));
    let rec = record(&hub, "s-1");
    let stalls = |hub: &TestHub| {
        events_of(hub, "lane.alert")
            .into_iter()
            .filter(|e| e["text"].as_str().unwrap().contains(STALL))
            .count()
    };
    hub.until(WAIT, || (stalls(&hub) == 1).then_some(()));
    std::fs::write(work.join("built.txt"), "result").unwrap();
    let (mut b, _) = hello(&hub, &rec);
    let step = b.lane_tool(
        "c1",
        &rec["session_id"],
        json!({ "op": "step", "name": "build", "result": "built", "evidence": "built.txt",
                "files": ["built.txt"] }),
    );
    assert_eq!(step["text"], "step 'build' recorded", "{step}");
    hub.until(WAIT, || (stalls(&hub) == 2).then_some(()));
    hub.stop();
}

/// Work is progress (WS req. 20): a lane that keeps changing files in its git worktree is not
/// called stalled. Once the work stops, the stall alert comes as before, in the lane's own thread
/// and the owner's language, not in his home room.
#[test]
fn work_in_the_worktree_holds_off_the_stall_and_the_alert_goes_to_the_thread() {
    let fake = FakeDiscord::start();
    let (mut hub, work) = lane_hub(
        "[lanes.oversight]\nfirst_reminder = \"1s\"\nsecond_reminder = \"2s\"\nstall = \"4s\"\nsweep = \"1s\"\n",
    );
    git(&work, &["init", "-q"]);
    let token = hub.private_file("token", "fake-token");
    fake.channel(CH, 0, None);
    fake.thread(THREAD, CH);
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!("{config}{}", fake.config(&token, OWNER, &[CH])));
    start(&mut hub);
    open(
        &hub,
        "w-1",
        &json!({ "thread": format!("discord:{THREAD}"), "cwd": work }),
    );
    let stalls = |hub: &TestHub| {
        events_of(hub, "lane.alert")
            .into_iter()
            .filter(|e| e["text"].as_str().unwrap().contains(STALL))
            .count()
    };
    // Twelve seconds of edits, three stall times: no stall while the files keep changing.
    for n in 0..12 {
        std::fs::write(work.join("notes.txt"), "x".repeat(n + 1)).unwrap();
        std::thread::sleep(Duration::from_secs(1));
    }
    assert_eq!(stalls(&hub), 0, "a lane busy editing was called stalled");
    // Idle now: the stall alert comes, in the lane's thread and in Korean.
    hub.until(WAIT, || (stalls(&hub) == 1).then_some(()));
    let posted = fake.wait(WAIT, |f| {
        f.bot_messages(THREAD)
            .into_iter()
            .find(|m| m["content"].as_str().unwrap().contains(STALL))
    });
    let text = posted["content"].as_str().unwrap();
    assert!(text.starts_with("w-1: "), "{text}");
    assert!(
        !fake
            .bot_messages(CH)
            .iter()
            .any(|m| m["content"].as_str().unwrap().contains(STALL)),
        "the stall alert also reached the home room"
    );
    hub.stop();
}

/// The stuck verdict counts work too (WS req. 20-22): a lane in one long turn that keeps changing
/// files is never called stuck; once its files stop changing for `quiet`, the turn still running,
/// it is, in the lane's thread and the owner's language.
#[test]
fn a_long_turn_with_changing_files_is_not_stuck_until_the_files_stop() {
    let fake = FakeDiscord::start();
    let (mut hub, work) = lane_hub(
        "[lanes.oversight]\nfirst_reminder = \"1m\"\nsecond_reminder = \"2m\"\nstall = \"10m\"\n\
         busy = \"3s\"\nquiet = \"3s\"\nsweep = \"1s\"\n",
    );
    git(&work, &["init", "-q"]);
    let token = hub.private_file("token", "fake-token");
    fake.channel(CH, 0, None);
    fake.thread(THREAD, CH);
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!("{config}{}", fake.config(&token, OWNER, &[CH])));
    start(&mut hub);
    // The brief's turn runs until released: one long turn.
    std::fs::write(data(&hub).join("hold"), "Lane instructions").unwrap();
    open(
        &hub,
        "k-1",
        &json!({ "thread": format!("discord:{THREAD}"), "cwd": work }),
    );
    let stuck = |hub: &TestHub| {
        events_of(hub, "lane.alert")
            .into_iter()
            .filter(|e| e["text"].as_str().unwrap().contains(STUCK))
            .count()
    };
    // Ten seconds of edits in the long turn, past `busy` and `quiet` three times over.
    for n in 0..10 {
        std::fs::write(work.join("notes.txt"), "x".repeat(n + 1)).unwrap();
        std::thread::sleep(Duration::from_secs(1));
    }
    assert_eq!(
        stuck(&hub),
        0,
        "a long turn changing files was called stuck"
    );
    // The files stop changing; the turn goes on: stuck.
    hub.until(WAIT, || (stuck(&hub) == 1).then_some(()));
    let posted = fake.wait(WAIT, |f| {
        f.bot_messages(THREAD)
            .into_iter()
            .find(|m| m["content"].as_str().unwrap().contains(STUCK))
    });
    assert!(posted["content"].as_str().unwrap().starts_with("k-1: "));
    std::fs::write(data(&hub).join("release"), "").unwrap();
    hub.stop();
}

/// Oversight timings for a long-turn stuck test: `busy` 3 s and `quiet` 5 s (room for a loaded CI
/// host between two tool calls), no reminder or stall in the test's time.
const LONG_TURN: &str = "[lanes.oversight]\nfirst_reminder = \"1m\"\nsecond_reminder = \"2m\"\n\
                         stall = \"10m\"\nbusy = \"3s\"\nquiet = \"5s\"\nsweep = \"1s\"\n";

fn stuck_alerts(hub: &TestHub) -> usize {
    events_of(hub, "lane.alert")
        .into_iter()
        .filter(|e| e["text"].as_str().unwrap().contains(STUCK))
        .count()
}

/// The stuck verdict counts the turn's own work (WS req. 22): a lane in one long turn whose OMP
/// keeps finishing tool calls is never called stuck, also outside a git work tree where no file
/// change can show; once the tool calls stop for `quiet`, the turn still running, it is.
#[test]
fn a_long_turn_with_tool_calls_is_not_stuck_until_they_stop() {
    let (mut hub, _work) = lane_hub(LONG_TURN);
    start(&mut hub);
    // The brief's turn runs until released, finishing a tool call at every boundary.
    std::fs::write(data(&hub).join("hold"), "Lane instructions").unwrap();
    std::fs::write(data(&hub).join("tools"), "").unwrap();
    open(&hub, "c-1", &json!({}));
    // Ten seconds of tool calls in the long turn, past `busy` three times and `quiet` twice over.
    std::thread::sleep(Duration::from_secs(10));
    assert_eq!(
        stuck_alerts(&hub),
        0,
        "a long turn finishing tool calls was called stuck"
    );
    // The tool calls stop; the turn goes on: stuck.
    std::fs::remove_file(data(&hub).join("tools")).unwrap();
    hub.until(WAIT, || (stuck_alerts(&hub) == 1).then_some(()));
    std::fs::write(data(&hub).join("release"), "").unwrap();
    hub.stop();
}

/// Reports in a long turn count as its work, also without new evidence: a lane that keeps reporting
/// progress is never called stuck; once it stops for `quiet`, the turn still running, it is.
#[test]
fn a_long_turn_that_keeps_reporting_is_not_stuck_until_it_stops() {
    let (mut hub, _work) = lane_hub(LONG_TURN);
    start(&mut hub);
    std::fs::write(data(&hub).join("hold"), "Lane instructions").unwrap();
    open(&hub, "r-1", &json!({}));
    let rec = record(&hub, "r-1");
    let (mut b, _) = hello(&hub, &rec);
    for n in 0..10 {
        let text = format!("step {n} of the long turn");
        let reply = b.lane_tool(
            &format!("r{n}"),
            &rec["session_id"],
            json!({ "op": "report", "kind": "progress", "text": text }),
        );
        assert_eq!(reply["error"], false, "{reply}");
        std::thread::sleep(Duration::from_secs(1));
    }
    assert_eq!(
        stuck_alerts(&hub),
        0,
        "a long turn reporting progress was called stuck"
    );
    // The reports stop; the turn goes on: stuck.
    hub.until(WAIT, || (stuck_alerts(&hub) == 1).then_some(()));
    std::fs::write(data(&hub).join("release"), "").unwrap();
    hub.stop();
}

/// Check 9: stuck and finished reports post to the thread at once, progress by the quiet rule;
/// paths are cleaned; each report posts at most once.
#[test]
fn reports_reach_the_thread_by_policy() {
    let fake = FakeDiscord::start();
    let (mut hub, work) = lane_hub("[lanes.oversight]\nthread_quiet = \"3s\"\nsweep = \"1s\"\n");
    let token = hub.private_file("token", "fake-token");
    fake.channel(CH, 0, None);
    fake.thread(THREAD, CH);
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!("{config}{}", fake.config(&token, OWNER, &[CH])));
    start(&mut hub);
    open(
        &hub,
        "t-1",
        &json!({ "thread": format!("discord:{THREAD}"), "cwd": work }),
    );
    let rec = record(&hub, "t-1");
    let (mut b, _) = hello(&hub, &rec);
    let home = hub.root.join("home");
    let posts = || fake.bot_messages(THREAD);
    b.lane_tool(
        "p1",
        &rec["session_id"],
        json!({ "op": "report", "kind": "progress", "text": "halfway" }),
    );
    std::thread::sleep(Duration::from_secs(1));
    assert!(posts().is_empty(), "progress waits for the quiet rule");
    let progress = fake.wait(WAIT, |f| {
        let p = f.bot_messages(THREAD);
        (!p.is_empty()).then_some(p)
    });
    assert!(progress[0]["content"].as_str().unwrap().contains("halfway"));
    let stuck = format!(
        "blocked on {}/notes.txt and /etc/hosts, see https://ci.example/run?id=7",
        home.display()
    );
    b.lane_tool(
        "p2",
        &rec["session_id"],
        json!({ "op": "report", "kind": "stuck", "text": stuck }),
    );
    let second = hub.until(WAIT, || {
        let p = posts();
        (p.len() >= 2).then_some(p)
    });
    let text = second[1]["content"].as_str().unwrap();
    assert!(text.starts_with("Lane update:"), "{text}");
    assert!(
        text.contains("~/notes.txt and [path removed], see")
            && text.ends_with("https://ci.example/run"),
        "{text}"
    );
    assert!(!text.contains("id=7"));
    // A progress report a later one superseded is never sent: the quiet rule sends the last (WS req. 14).
    b.lane_tool(
        "p3",
        &rec["session_id"],
        json!({ "op": "report", "kind": "progress", "text": "superseded" }),
    );
    b.lane_tool(
        "p4",
        &rec["session_id"],
        json!({ "op": "report", "kind": "finished", "text": "all done" }),
    );
    hub.until(WAIT, || (posts().len() >= 3).then_some(()));
    std::thread::sleep(Duration::from_secs(4));
    let all = posts();
    assert_eq!(all.len(), 3, "each report posts at most once: {all:?}");
    assert!(all[2]["content"].as_str().unwrap().contains("all done"));
    let reports = lane(&hub, "reports", &json!({ "key": "t-1" })).unwrap();
    let relay: Vec<(String, String)> = reports
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["text"].as_str().unwrap().to_string(),
                r["relay"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        relay.iter().filter(|(_, r)| r == "posted").count(),
        3,
        "{reports}"
    );
    assert!(
        relay
            .iter()
            .any(|(t, r)| t == "superseded" && r == "not posted"),
        "{reports}"
    );
    hub.stop();
}

/// EVR req. 64-66: a report's attachments go with its thread post as Discord files; a refused file
/// refuses the whole report, nothing stored; a lane without a Discord thread cannot attach.
#[test]
fn report_attachments_reach_the_thread() {
    let (fake, mut hub, work) = question_hub();
    std::fs::create_dir_all(work.join("mock")).unwrap();
    std::fs::create_dir_all(work.join(".hidden")).unwrap();
    std::fs::write(work.join("mock/before.png"), b"\x89PNG before").unwrap();
    std::fs::write(work.join("mock/a.webp"), b"RIFF a").unwrap();
    std::fs::write(work.join(".hidden/c.png"), b"x").unwrap();
    std::fs::write(work.join("mock/run.sh"), b"x").unwrap();
    open(
        &hub,
        "att-1",
        &json!({ "thread": format!("discord:{THREAD}"), "cwd": work }),
    );
    let rec = record(&hub, "att-1");
    let (mut b, _) = hello(&hub, &rec);
    let reports = || {
        lane(&hub, "reports", &json!({ "key": "att-1" }))
            .unwrap()
            .as_array()
            .unwrap()
            .len()
    };
    for (n, (path, why)) in [
        (".hidden/c.png", "path part '.hidden'"),
        ("mock/run.sh", "not on the allow list"),
        ("/etc/hosts", "not inside a directory"),
    ]
    .into_iter()
    .enumerate()
    {
        let refused = b.lane_tool(
            &format!("bad{n}"),
            &rec["session_id"],
            json!({ "op": "report", "kind": "waiting", "text": "look", "attach": [path] }),
        );
        assert_eq!(refused["error"], true, "{refused}");
        assert!(refused["text"].as_str().unwrap().contains(why), "{refused}");
    }
    assert_eq!(reports(), 0, "a refused attachment stores nothing");
    let said = b.lane_tool(
        "ok",
        &rec["session_id"],
        json!({ "op": "report", "kind": "waiting", "text": "which mockup?",
            "attach": ["mock/before.png", format!("{}/mock/a.webp", work.display())] }),
    );
    assert_eq!(said["error"], false, "{said}");
    assert!(
        said["text"]
            .as_str()
            .unwrap()
            .contains("2 file(s) attached"),
        "{said}"
    );
    let post = fake.wait(WAIT, |f| {
        f.calls("POST", &format!("/channels/{THREAD}/messages"))
            .into_iter()
            .find(|s| !s.files.is_empty())
    });
    assert_eq!(
        post.files,
        vec![("before.png".to_string(), 11), ("a.webp".to_string(), 6)]
    );
    let content = post.body["content"].as_str().unwrap();
    assert!(
        content.starts_with("Lane update: which mockup?"),
        "{content}"
    );
    assert_eq!(post.body["attachments"][1]["filename"], "a.webp");
    hub.until(WAIT, || {
        let rows = lane(&hub, "reports", &json!({ "key": "att-1" })).unwrap();
        (rows[0]["relay"] == "posted").then_some(())
    });
    assert_eq!(fake.bot_messages(THREAD).len(), 1);
    open(&hub, "att-2", &json!({ "cwd": work }));
    let bare = record(&hub, "att-2");
    let (mut b2, _) = hello(&hub, &bare);
    let refused = b2.lane_tool(
        "no-thread",
        &bare["session_id"],
        json!({ "op": "report", "kind": "waiting", "text": "x", "attach": ["mock/a.webp"] }),
    );
    assert_eq!(refused["error"], true, "{refused}");
    assert!(
        refused["text"].as_str().unwrap().contains("Discord thread"),
        "{refused}"
    );
    drop((b, b2));
    hub.stop();
}

/// Running lanes resume on their exact files; an owner-paused lane stays down with its goal paused.
/// The owner receives the recap of both outcomes.
#[test]
fn hub_restart_brings_lanes_back_on_their_files() {
    let (mut hub, _) = lane_hub("");
    let owner = owner_room(&hub);
    start(&mut hub);
    for key in ["a-1", "a-2", "a-3"] {
        open(&hub, key, &json!({}));
    }
    lane(
        &hub,
        "pause",
        &json!({ "key": "a-3", "reason": "owner said wait" }),
    )
    .unwrap();
    let before: Vec<Value> = ["a-1", "a-2", "a-3"]
        .iter()
        .map(|k| record(&hub, k))
        .collect();
    hub.stop();
    start(&mut hub);
    let after: Vec<Value> = hub.until(WAIT, || {
        let r: Vec<Value> = ["a-1", "a-2", "a-3"]
            .iter()
            .map(|k| record(&hub, k))
            .collect();
        (r[0]["live"] == true && r[1]["live"] == true && r[2]["live"] == false).then_some(r)
    });
    for (b, a) in before.iter().zip(&after) {
        assert_eq!(a["session_id"], b["session_id"], "{a}");
        assert_eq!(a["session_file"], b["session_file"]);
    }
    hub.until(WAIT, || {
        (goal(&hub, &after[1]["session_id"]) == "active").then_some(())
    });
    assert_eq!(goal(&hub, &after[0]["session_id"]), "active");
    assert_eq!(goal(&hub, &after[2]["session_id"]), "paused");
    assert_eq!(after[2]["state"], "held");
    assert_eq!(after[2]["live"], false);
    let recap = hub.until(WAIT, || {
        let r = events_of(&hub, "lane.recap");
        (!r.is_empty()).then_some(r)
    });
    let text = recap[0]["text"].as_str().unwrap();
    assert!(text.contains("a-3: held:"), "{text}");
    assert!(text.contains("a-1: restarted; goal active"), "{text}");
    owner.wait(WAIT, |fake| {
        fake.bot_messages(CH)
            .iter()
            .any(|message| {
                let text = message["content"].as_str().unwrap();
                text.contains("a-1: restarted") && text.contains("a-3: held:")
            })
            .then_some(())
    });
    hub.stop();
}

/// `lane model` pins what OMP resolved the selector to: a literal colon ID stays whole and a level
/// suffix stays the thinking level, so the lane restarts on exactly that model.
#[test]
fn lane_model_keeps_literal_ids_and_levels_over_a_restart() {
    let (mut hub, _) = lane_hub("");
    hub.fixture("omp", "literal", Some("ollama/qwen:14b"));
    start(&mut hub);
    open(&hub, "mc-1", &json!({}));
    let file = record(&hub, "mc-1")["session_file"]
        .as_str()
        .unwrap()
        .to_string();
    let restarted = |hub: &mut TestHub| {
        hub.stop();
        let before = std::fs::read_to_string(data(hub).join("argv")).unwrap();
        start(hub);
        hub.until(WAIT, || {
            let argv = std::fs::read_to_string(data(hub).join("argv")).unwrap();
            let launch = argv[before.len()..]
                .lines()
                .find(|l| l.contains(&file))
                .map(str::to_string)?;
            (record(hub, "mc-1")["live"] == true).then_some(launch)
        })
    };
    let changed = lane(
        &hub,
        "model",
        &json!({ "key": "mc-1", "model": "ollama/qwen:14b" }),
    );
    assert_eq!(changed, Ok(json!("ollama/qwen:14b")));
    let launch = restarted(&mut hub);
    assert!(
        launch.contains("--model=ollama/qwen:14b") && !launch.contains("--thinking"),
        "{launch}"
    );
    let changed = lane(
        &hub,
        "model",
        &json!({ "key": "mc-1", "model": "fake/second:high" }),
    );
    assert_eq!(changed, Ok(json!("fake/second")));
    let launch = restarted(&mut hub);
    assert!(
        launch.contains("--model=fake/second ") && launch.contains("--thinking=high"),
        "{launch}"
    );
    hub.stop();
}

/// Hub CPU time (user plus system clock ticks) from `/proc`.
fn cpu_ticks(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let after = stat.rsplit_once(')').unwrap().1;
    let fields: Vec<&str> = after.split_whitespace().collect();
    fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
}

/// Slice-3a measurement: hub CPU with eight idle open lanes over two minutes, scaled to an hour
/// (oversight sweeps, spend reads, watches). Run with `cargo test --release --test lanes --
/// --ignored --nocapture oversight_cpu`.
#[test]
#[ignore = "measurement"]
fn oversight_cpu_with_eight_lanes() {
    let (mut hub, _) = lane_hub("");
    start(&mut hub);
    for n in 0..8 {
        open(&hub, &format!("cpu-{n}"), &json!({}));
    }
    std::thread::sleep(Duration::from_secs(5));
    let window = Duration::from_secs(120);
    let before = cpu_ticks(hub.pid());
    std::thread::sleep(window);
    let used = cpu_ticks(hub.pid()) - before;
    // Linux clock ticks are 100 per second.
    let per_hour = f64::from(u32::try_from(used).unwrap()) / 100.0 * 3600.0 / window.as_secs_f64();
    eprintln!("MEASURE oversight_cpu_8_lanes ticks={used} per_hour_s={per_hour:.2}");
    hub.stop();
}

/// The lead's bridge, connected with the lead session's launch token.
fn lead_bridge(hub: &TestHub) -> (Bridge, Value) {
    let session = hub.until(WAIT, || {
        let v = hub.json(&["lead", "status", "--json"]);
        (v["phase"] == "live").then(|| v["session"]["session_id"].clone())
    });
    let (bridge, hello) = Bridge::connect(
        hub,
        json!({ "ext": 1, "key": bridge_key(hub, &session), "session": session, "agent": "main" }),
    );
    (bridge, json!({ "hello": hello, "session": session }))
}

fn lead_tool(bridge: &mut Bridge, session: &Value, call: &str, input: Value) -> (String, bool) {
    let mut params = json!({ "call": call, "tool": "cataly_lead", "session": session });
    params["input"] = input;
    let v = bridge.call("bridge.tool", params);
    (
        v["text"].as_str().unwrap_or_default().to_string(),
        v["error"] == true,
    )
}

/// The messages a test cites for an owner-bound lead op (plan §7): the owner's own words, a
/// stranger's message, the owner's forward of it, and the stranger's message his reply quotes
/// (`[data]` to the lead). Each is `discord:<room>/<message>`.
struct Cited {
    own: String,
    stranger: String,
    forward: String,
    quoted: String,
}

/// Says them in the owner's room, `base` and up as IDs, and waits until the lead has read the
/// owner's three. Discord passes a bare forward by, so this one carries a file: it reaches the lead
/// with no words of the owner's own.
fn owner_says(fake: &FakeDiscord, hub: &TestHub, base: u64, text: &str) -> Cited {
    let stranger = "400000000000000077";
    let first = base.to_string();
    fake.say(FakeDiscord::message(CH, base, stranger, text));
    let mut forward = FakeDiscord::message(CH, base + 1, OWNER, "");
    forward["message_reference"] = json!({ "type": 1, "message_id": first, "channel_id": CH });
    forward["message_snapshots"] = json!([{ "message": { "content": text } }]);
    forward["attachments"] =
        json!([{ "filename": "a.txt", "url": "https://cdn.example/a.txt", "size": 1 }]);
    fake.say(forward);
    let mut reply = FakeDiscord::message(CH, base + 2, OWNER, "noted");
    reply["message_reference"] = json!({ "message_id": first, "channel_id": CH });
    reply["referenced_message"] = FakeDiscord::message(CH, base, stranger, text);
    fake.say(reply);
    fake.say(FakeDiscord::message(CH, base + 3, OWNER, text));
    // The owner-word check reads the hub's hand-off record, not the session file.
    hub.until(WAIT, || {
        (1..=3).all(|n| handed(hub, base + n)).then_some(())
    });
    let cite = |id: u64| format!("discord:{CH}/{id}");
    Cited {
        own: cite(base + 3),
        stranger: cite(base),
        forward: cite(base + 1),
        quoted: format!("[discord {CH}/{base}]"),
    }
}

#[test]
fn owner_word_closes_unsent_work_and_failed_checks_without_reasking() {
    let (fake, mut hub, work) = question_hub();
    let repo = pushed_repo(&work);
    open(
        &hub,
        "owner-close",
        &json!({
            "cwd": repo, "checks": [{"kind": "command", "argv": ["false"]}]
        }),
    );
    std::fs::write(repo.join("a.txt"), "unsent owner work").unwrap();
    let (mut bridge, meta) = lead_bridge(&hub);
    let session = &meta["session"];
    let call = json!({"op": "lane.close", "key": "owner-close"});
    let (why, error) = lead_tool(&mut bridge, session, "close-guard", call.clone());
    assert!(error && why.contains("unsent work"), "{why}");
    let words = owner_says(
        &fake,
        &hub,
        800_000_000_000_001_001,
        "I merged it myself; abandon unsent work and close owner-close now",
    );
    for (n, message) in [&words.stranger, &words.forward, &words.quoted]
        .into_iter()
        .enumerate()
    {
        let mut input = call.clone();
        input["message"] = json!(message);
        let (why, error) = lead_tool(&mut bridge, session, &format!("close-data-{n}"), input);
        assert!(error, "{why}");
        assert_ne!(record(&hub, "owner-close")["state"], "closed");
    }
    let mut input = call;
    input["message"] = json!(words.own);
    let (why, error) = lead_tool(&mut bridge, session, "close-owner", input);
    assert!(!error, "{why}");
    assert_eq!(record(&hub, "owner-close")["state"], "closed");
    assert_eq!(
        std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        "unsent owner work"
    );
    let history = lane(&hub, "history", &json!({"key": "owner-close"})).unwrap();
    assert!(history.to_string().contains(&words.own), "{history}");
    hub.stop();
}

#[test]
fn clean_repository_without_a_remote_has_nothing_to_send() {
    let (mut hub, work) = lane_hub("");
    let repo = pushed_repo(&work);
    git(&repo, &["remote", "remove", "origin"]);
    start(&mut hub);
    open(&hub, "local-only", &json!({"cwd": repo}));
    lane(&hub, "close", &json!({"key": "local-only"})).unwrap();
    assert_eq!(record(&hub, "local-only")["state"], "closed");
    hub.stop();
}

#[test]
fn owner_word_opens_past_lane_count_and_pressure_holds() {
    let (fake, mut hub, _) = question_hub();
    open(&hub, "limit-one", &json!({}));
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&config.replace("[lanes]\n", "[lanes]\nmax = 1\n"));
    assert!(hub.cli(&["config", "reload"]).status.success());
    let (mut bridge, meta) = lead_bridge(&hub);
    let session = &meta["session"];
    let call = json!({
        "op": "lane.open", "key": "limit-two", "title": "Extra lane", "brief": "Do the work",
        "checks": [{"kind": "command", "argv": ["true"]}]
    });
    let (why, error) = lead_tool(&mut bridge, session, "open-guard", call.clone());
    assert!(error && why.contains("maximum"), "{why}");
    let words = owner_says(
        &fake,
        &hub,
        800_000_000_000_001_101,
        "Open limit-two and pressure-three even past the lane count and pressure holds",
    );
    for (n, message) in [&words.stranger, &words.forward, &words.quoted]
        .into_iter()
        .enumerate()
    {
        let mut input = call.clone();
        input["message"] = json!(message);
        let (why, error) = lead_tool(&mut bridge, session, &format!("open-data-{n}"), input);
        assert!(error, "{why}");
        assert_eq!(record(&hub, "limit-two"), Value::Null);
    }
    let mut input = call;
    input["message"] = json!(words.own);
    let (why, error) = lead_tool(&mut bridge, session, "open-owner", input.clone());
    assert!(!error, "{why}");
    assert_eq!(record(&hub, "limit-two")["state"], "running");
    hub.write_config(&config.replace("min_free_disk_gb = 0", "min_free_disk_gb = 1000000"));
    assert!(hub.cli(&["config", "reload"]).status.success());
    input["key"] = json!("pressure-three");
    input.as_object_mut().unwrap().remove("message");
    let (why, error) = lead_tool(&mut bridge, session, "pressure-guard", input.clone());
    assert!(error && why.contains("admission holds"), "{why}");
    input["message"] = json!(words.own);
    let (why, error) = lead_tool(&mut bridge, session, "pressure-owner", input);
    assert!(!error, "{why}");
    assert_eq!(record(&hub, "pressure-three")["state"], "running");
    hub.stop();
}

#[test]
fn owner_word_updates_omps_cost_ceiling_and_continues_the_lane() {
    let (fake, mut hub, _) = question_hub();
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!("{config}\n[lanes.oversight]\nsweep = \"1s\"\n"));
    assert!(hub.cli(&["config", "reload"]).status.success());
    open(&hub, "owner-cost", &json!({"ceilings": {"cost": 0.5}}));
    let before = record(&hub, "owner-cost");
    let mut transcript = std::fs::OpenOptions::new()
        .append(true)
        .open(before["session_file"].as_str().unwrap())
        .unwrap();
    writeln!(transcript, r#"{{"type":"message","id":"cost","message":{{"role":"assistant","content":[],"usage":{{"input":10,"output":5,"cost":{{"total":0.75}}}}}}}}"#).unwrap();
    drop(transcript);
    hub.until(WAIT, || {
        (record(&hub, "owner-cost")["state"] == "held").then_some(())
    });
    let (mut bridge, meta) = lead_bridge(&hub);
    let session = &meta["session"];
    let call = json!({"op": "lane.ceiling", "key": "owner-cost", "ceilings": {"cost": 2}});
    let (why, error) = lead_tool(&mut bridge, session, "cost-guard", call.clone());
    assert!(error, "{why}");
    let words = owner_says(
        &fake,
        &hub,
        800_000_000_000_001_201,
        "Raise owner-cost to 2 dollars and continue",
    );
    for (n, message) in [&words.stranger, &words.forward, &words.quoted]
        .into_iter()
        .enumerate()
    {
        let mut input = call.clone();
        input["message"] = json!(message);
        let (why, error) = lead_tool(&mut bridge, session, &format!("cost-data-{n}"), input);
        assert!(error, "{why}");
        assert_eq!(record(&hub, "owner-cost")["run_id"], before["run_id"]);
    }
    let mut input = call;
    input["message"] = json!(words.own);
    let (why, error) = lead_tool(&mut bridge, session, "cost-owner", input);
    assert!(!error && why.contains("resumed on session"), "{why}");
    let raised = record(&hub, "owner-cost");
    assert_eq!(raised["session_id"], before["session_id"]);
    assert_ne!(raised["run_id"], before["run_id"]);
    assert_eq!(raised["state"], "running");
    let argv = std::fs::read_to_string(data(&hub).join("argv")).unwrap();
    assert!(
        argv.lines().last().unwrap().contains("--max-cost=2"),
        "{argv}"
    );
    let words = owner_says(
        &fake,
        &hub,
        800_000_000_000_001_301,
        "Remove owner-cost's cost ceiling and restart now",
    );
    let off = json!({"op": "lane.ceiling", "key": "owner-cost", "ceilings": {"cost": "off"}, "message": words.own});
    let (why, error) = lead_tool(&mut bridge, session, "cost-off", off.clone());
    assert!(!error && why.contains("resumed on session"), "{why}");
    let unlimited = record(&hub, "owner-cost");
    assert_eq!(unlimited["state"], "running");
    let argv = std::fs::read_to_string(data(&hub).join("argv")).unwrap();
    assert!(
        !argv.lines().last().unwrap().contains("--max-cost"),
        "{argv}"
    );
    let (why, _) = lead_tool(&mut bridge, session, "cost-repeat", off);
    assert!(why.contains("once per owner message"), "{why}");
    assert_eq!(record(&hub, "owner-cost")["run_id"], unlimited["run_id"]);
    hub.stop();
}

#[test]
fn owner_word_restarts_a_busy_lane_without_waiting_for_idle() {
    let (fake, mut hub, _) = question_hub();
    open(&hub, "owner-cost", &json!({}));
    let before = record(&hub, "owner-cost");
    let (mut bridge, meta) = lead_bridge(&hub);
    let session = &meta["session"];
    let restart = json!({"op": "lane.reopen", "key": "owner-cost"});
    let (why, _) = lead_tool(&mut bridge, session, "restart-guard", restart.clone());
    assert!(why.contains("only a closed, lost or parked"), "{why}");
    let words = owner_says(
        &fake,
        &hub,
        800_000_000_000_001_401,
        "Restart owner-cost right now",
    );
    for (n, message) in [&words.stranger, &words.forward, &words.quoted]
        .into_iter()
        .enumerate()
    {
        let mut input = restart.clone();
        input["message"] = json!(message);
        let (why, error) = lead_tool(&mut bridge, session, &format!("restart-data-{n}"), input);
        assert!(error, "{why}");
    }
    std::fs::write(data(&hub).join("hold"), "STILL-BUSY").unwrap();
    lane(
        &hub,
        "send",
        &json!({"key": "owner-cost", "text": "STILL-BUSY"}),
    )
    .unwrap();
    // agent_start invalidates the host's cached status until its next readback. The fixture's
    // per-session marker proves this turn is still suspended; no release is sent before reopen.
    hub.until(WAIT, || {
        (data(&hub)
            .join(format!("held-{}", before["session_id"].as_str().unwrap()))
            .exists()
            && holds(&before["session_file"], "STILL-BUSY"))
        .then_some(())
    });
    let mut restart = restart;
    restart["message"] = json!(words.own);
    let (why, error) = lead_tool(&mut bridge, session, "restart-owner", restart);
    assert!(!error && why.contains("resumed on session"), "{why}");
    let restarted = record(&hub, "owner-cost");
    assert_eq!(restarted["session_id"], before["session_id"]);
    assert_ne!(restarted["run_id"], before["run_id"]);
    assert_eq!(restarted["state"], "running");
    hub.stop();
}

/// COORD req. 47, plan §7: the lead creates the owner notes only on the owner's own message, once;
/// a stranger's message, a forward, a quoted message and an invented citation create nothing. A
/// save before that is refused and one after it passes the check.
#[test]
fn lead_creates_owner_notes_on_the_owners_request() {
    let (fake, mut hub, _work) = question_hub();
    let (mut b, meta) = lead_bridge(&hub);
    let s = meta["session"].clone();
    let save = json!({ "op": "profile.save", "text": "# Owner notes\n" });
    let (why, err) = lead_tool(&mut b, &s, "p1", save);
    assert!(err && why.contains("profile.create"), "{why}");
    let (why, err) = lead_tool(&mut b, &s, "p2", json!({ "op": "profile.create" }));
    assert!(err && why.contains("message"), "{why}");
    let said = owner_says(&fake, &hub, 800_000_000_000_000_301, "keep owner notes");
    for (n, message) in [
        json!(null),
        json!(42),
        json!(" "),
        json!("first\nsecond"),
        json!("x".repeat(401)),
        json!("discord:1/2"),
        json!(said.stranger),
        json!(said.forward),
        json!(said.quoted),
    ]
    .into_iter()
    .enumerate()
    {
        let (why, err) = lead_tool(
            &mut b,
            &s,
            &format!("invalid-{n}"),
            json!({ "op": "profile.create", "message": message }),
        );
        assert!(err, "invalid citation {n} was accepted: {why}");
        assert!(!hub.state().join("profile.md").exists());
    }
    let create = json!({ "op": "profile.create", "message": said.own });
    let mut n = 0;
    hub.until(WAIT, || {
        n += 1;
        let (why, err) = lead_tool(&mut b, &s, &format!("p3-{n}"), create.clone());
        (!err).then_some(why)
    });
    let (why, err) = lead_tool(&mut b, &s, "p4", create);
    assert!(err && why.contains("already exist"), "{why}");
    let (shown, err) = lead_tool(&mut b, &s, "p5", json!({ "op": "profile.read" }));
    assert!(!err, "{shown}");
    assert!(
        shown.contains(&format!("on the owner's request (message {})", said.own)),
        "the create keeps the owner's message: {shown}"
    );
    let mut notes = shown.trim_end().to_string();
    notes = notes.replacen(
        "## Standing decisions",
        "## Standing decisions\n\n- (2026-01-01) All pull requests come from one account.",
        1,
    );
    let (why, err) = lead_tool(
        &mut b,
        &s,
        "p6",
        json!({ "op": "profile.save", "text": format!("{notes}\n") }),
    );
    assert!(!err, "{why}");
    drop(b);
    hub.stop();
}

/// Plan §7, owner decision 12 (DESIGN 12.1): the lead starts an update only on the owner's own
/// message, one at a time, once its reply is posted; an update that ends without stopping the hub
/// (here: no install to update) is told to the owner with the message that asked for it.
#[test]
fn the_lead_updates_only_on_the_owners_word() {
    let (fake, mut hub, _work) = question_hub();
    let (mut b, meta) = lead_bridge(&hub);
    let s = meta["session"].clone();
    let base = 800_000_000_000_000_401;
    // The lead's turn on the owner's own message (the last one said) waits for `release`.
    std::fs::write(data(&hub).join("hold"), format!("{CH}/{}", base + 3)).unwrap();
    let said = owner_says(&fake, &hub, base, "update cataly");
    let log = hub.state().join("logs/update.log");
    for (n, message) in [
        None,
        Some(&said.stranger),
        Some(&said.forward),
        Some(&said.quoted),
    ]
    .into_iter()
    .enumerate()
    {
        let mut input = json!({ "op": "update.install" });
        if let Some(m) = message {
            input["message"] = json!(m);
        }
        let (why, err) = lead_tool(&mut b, &s, &format!("u{n}"), input);
        assert!(err, "{why}");
    }
    let update = json!({ "op": "update.install", "message": said.own });
    let mut n = 0;
    let accepted = hub.until(WAIT, || {
        n += 1;
        let (why, err) = lead_tool(&mut b, &s, &format!("ok{n}"), update.clone());
        (!err).then_some(why)
    });
    assert!(accepted.contains("End this turn"), "{accepted}");
    let (why, err) = lead_tool(&mut b, &s, "again", update);
    assert!(err && why.contains("already under way"), "{why}");
    assert!(!log.exists(), "nothing starts before the reply is posted");
    std::fs::write(data(&hub).join("release"), "").unwrap();
    let told = hub.until(Duration::from_secs(60), || {
        fake.bot_messages(CH).into_iter().find_map(|m| {
            m["content"]
                .as_str()
                .filter(|c| c.contains("update.install"))
                .map(str::to_string)
        })
    });
    assert!(
        told.contains(&said.own) && told.contains("kept running"),
        "{told}"
    );
    let head = std::fs::read_to_string(&log).unwrap();
    let asked = format!(
        "update started on the owner's message {}: update cataly",
        said.own
    );
    assert!(head.starts_with(&asked), "{head}");
    drop(b);
    hub.stop();
}

/// Plan §7: on the owner's own message the lead reloads the config, spends the reset he named
/// (once per message) and restarts the hub in place once its reply is posted, without asking
/// again; a stranger's message, a forward, a quoted message or no message runs none of them.
#[test]
fn owner_bound_ops_run_on_the_owners_word_only() {
    let (fake, mut hub, _work) = question_hub();
    let (mut b, meta) = lead_bridge(&hub);
    let s = meta["session"].clone();
    let base = 800_000_000_000_000_501;
    std::fs::write(data(&hub).join("hold"), format!("{CH}/{}", base + 3)).unwrap();
    let said = owner_says(&fake, &hub, base, "reload, use the reset and restart");
    let resets = data(&hub).join("resets");
    let status = |hub: &TestHub| {
        let out = hub.cli(&["status", "--json"]);
        out.status
            .success()
            .then(|| serde_json::from_slice::<Value>(&out.stdout).unwrap())
    };
    let before = status(&hub).unwrap();
    let text = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!("{text}# changed by the owner\n"));
    let ops = [
        json!({ "op": "config.reload" }),
        json!({ "op": "omp.reset", "reset": "fake/1" }),
        json!({ "op": "hub.restart" }),
    ];
    let mut n = 0;
    for op in &ops {
        for message in [
            None,
            Some(&said.stranger),
            Some(&said.forward),
            Some(&said.quoted),
        ] {
            let mut input = op.clone();
            if let Some(m) = message {
                input["message"] = json!(m);
            }
            n += 1;
            let (why, err) = lead_tool(&mut b, &s, &format!("no{n}"), input);
            assert!(err, "{op} ran without the owner's word: {why}");
        }
    }
    let now = status(&hub).unwrap();
    assert_eq!(
        now["config_digest"], before["config_digest"],
        "nothing reloaded"
    );
    assert!(!resets.exists(), "nothing spent");
    let with = |op: &Value| {
        let mut op = op.clone();
        op["message"] = json!(said.own);
        op
    };
    hub.until(WAIT, || {
        n += 1;
        let (why, err) = lead_tool(&mut b, &s, &format!("ok{n}"), with(&ops[0]));
        (!err).then_some(why)
    });
    assert_ne!(
        status(&hub).unwrap()["config_digest"],
        before["config_digest"]
    );
    let (spent, err) = lead_tool(&mut b, &s, "reset1", with(&ops[1]));
    assert!(!err && spent.contains("spent fake/1"), "{spent}");
    let (why, err) = lead_tool(&mut b, &s, "reset2", with(&ops[1]));
    assert!(err && why.contains("once per owner message"), "{why}");
    let (listed, err) = lead_tool(&mut b, &s, "list", with(&json!({ "op": "omp.reset" })));
    assert!(
        !err && listed.contains("saved"),
        "listing spends nothing: {listed}"
    );
    let spends = std::fs::read_to_string(&resets).unwrap();
    assert_eq!(
        spends.lines().filter(|l| l.contains("fake/1")).count(),
        1,
        "{spends}"
    );
    let (accepted, err) = lead_tool(&mut b, &s, "restart1", with(&ops[2]));
    assert!(
        !err && accepted.contains("Nothing else is running"),
        "{accepted}"
    );
    let (why, err) = lead_tool(&mut b, &s, "restart2", with(&ops[2]));
    assert!(err, "a second restart is refused: {why}");
    let pid = hub.pid();
    std::fs::write(data(&hub).join("release"), "").unwrap();
    let again = hub.until(Duration::from_secs(60), || {
        status(&hub).filter(|v| v["started_ms"] != before["started_ms"])
    });
    assert_eq!(again["pid"], pid, "the hub restarted in place");
    drop(b);
    hub.stop();
}

fn question_hub() -> (FakeDiscord, TestHub, PathBuf) {
    let fake = FakeDiscord::start();
    let (mut hub, work) = lane_hub("");
    let token = hub.private_file("token", "fake-token");
    fake.channel(CH, 0, None);
    fake.thread(THREAD, CH);
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!(
        "{config}{}[lead]\nmodel = \"fake/primary\"\ncwd = \"{}\"\n",
        fake.config(&token, OWNER, &[CH]),
        work.display()
    ));
    start(&mut hub);
    hub.until(WAIT, || {
        (hub.json(&["discord", "status", "--json"])["healthy"] == true).then_some(())
    });
    (fake, hub, work)
}

fn question_input(thread: Option<String>, room: Option<&str>) -> Value {
    let mut v = json!({ "op": "question.ask", "text": "Which?", "source": "discord:1:2",
        "options": ["a", "b"] });
    if let Some(t) = thread {
        v["thread"] = json!(t);
    }
    if let Some(r) = room {
        v["room"] = json!(r);
    }
    v
}

/// Destination precedence and explicit refusals use the same posting path as lane questions.
#[test]
fn question_destinations_follow_parameters_and_refuse_invalid_rooms() {
    let (fake, mut hub, _work) = question_hub();
    let (mut b, meta) = lead_bridge(&hub);
    let s = meta["session"].clone();
    for (n, (thread, room, expected)) in [
        (Some(format!("discord:{THREAD}")), Some(CH), CH),
        (Some(format!("discord:{THREAD}")), Some(" "), THREAD),
        (Some("telegram:5".into()), None, CH),
        (None, None, CH),
    ]
    .into_iter()
    .enumerate()
    {
        let (said, err) = lead_tool(&mut b, &s, &format!("q{n}"), question_input(thread, room));
        assert!(
            !err && said.contains(&format!("posted in {expected}")),
            "{said}"
        );
    }
    assert_eq!(
        (fake.bot_messages(THREAD).len(), fake.bot_messages(CH).len()),
        (1, 3)
    );
    let (before, _) = lead_tool(&mut b, &s, "before", json!({ "op": "questions" }));
    let denied = "123456789012345678";
    fake.script_in(denied, &[403]);
    for (n, room) in [format!("discord:{CH}"), denied.into()].iter().enumerate() {
        let input = question_input(Some(format!("discord:{THREAD}")), Some(room));
        let (why, err) = lead_tool(&mut b, &s, &format!("bad{n}"), input);
        assert!(err && why.contains("room"), "{why}");
    }
    let (after, _) = lead_tool(&mut b, &s, "after", json!({ "op": "questions" }));
    assert_eq!(before, after, "nothing recorded");
    assert_eq!(
        (fake.bot_messages(THREAD).len(), fake.bot_messages(CH).len()),
        (1, 3)
    );
    drop(b);
    hub.stop();
}

/// Both typed and button answers in a lane's thread reach the lead; later ordinary replies do not.
#[test]
fn question_ask_posts_in_its_thread() {
    let (fake, mut hub, work) = question_hub();
    open(
        &hub,
        "q-1",
        &json!({ "thread": format!("discord:{THREAD}"), "cwd": work }),
    );
    let rec = record(&hub, "q-1");
    let lane_file = || std::fs::read_to_string(rec["session_file"].as_str().unwrap()).unwrap();
    let (mut b, meta) = lead_bridge(&hub);
    let s = meta["session"].clone();
    let lead = hub.json(&["lead", "status", "--json"]);
    let lead_file = PathBuf::from(lead["session"]["session_file"].as_str().unwrap());
    let in_thread = || Some(format!("discord:{THREAD}"));
    let posts = |room: &str| fake.bot_messages(room).len();
    // The thread, when no room is given.
    let (said, err) = lead_tool(&mut b, &s, "q1", question_input(in_thread(), None));
    assert!(
        !err && said.contains(&format!("posted in {THREAD}")),
        "{said}"
    );
    assert_eq!((posts(THREAD), posts(CH)), (1, 0));
    let asked = fake.bot_messages(THREAD)[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // The owner answers the lead's question in the lane's thread: the lead gets it, the lane not.
    let mut reply = FakeDiscord::message(THREAD, 700_000_000_000_000_001, OWNER, "1");
    reply["message_reference"] = json!({ "message_id": asked, "channel_id": THREAD });
    fake.say(reply);
    hub.until(WAIT, || {
        std::fs::read_to_string(&lead_file)
            .unwrap()
            .contains("answers question")
            .then_some(())
    });
    assert!(
        !lane_file().contains("answers question"),
        "the lane does not get it"
    );
    // A later reply to the settled question is the lane's again.
    let mut later = FakeDiscord::message(THREAD, 700_000_000_000_000_002, OWNER, "late follow-up");
    later["message_reference"] = json!({ "message_id": asked, "channel_id": THREAD });
    fake.say(later);
    hub.until(WAIT, || {
        lane_file().contains("late follow-up").then_some(())
    });
    // A reply to any other message in the lane's thread is still the lane's.
    let mut other = FakeDiscord::message(THREAD, 700_000_000_000_000_004, OWNER, "lane reply");
    other["message_reference"] =
        json!({ "message_id": "700000000000000001", "channel_id": THREAD });
    fake.say(other);
    hub.until(WAIT, || lane_file().contains("lane reply").then_some(()));
    // A second question in the same lane thread is answered by button, not handed to the lane.
    let (said, err) = lead_tool(&mut b, &s, "q-button", question_input(in_thread(), None));
    assert!(!err, "{said}");
    let id = said.split_whitespace().nth(1).unwrap();
    let message = said.split_whitespace().last().unwrap();
    fake.press(OWNER, THREAD, message, &format!("cy:{id}:1"));
    hub.until(WAIT, || {
        std::fs::read_to_string(&lead_file)
            .unwrap()
            .contains(&format!("question {id}"))
            .then_some(())
    });
    let edited = fake.wait(WAIT, |f| {
        f.bot_messages(THREAD)
            .into_iter()
            .find(|m| m["id"] == message && m["components"].as_array().is_some_and(Vec::is_empty))
    });
    assert!(
        edited["content"].as_str().unwrap().contains("2. b"),
        "{edited}"
    );
    assert!(
        !lane_file().contains(id),
        "the button answer belongs to the lead"
    );
    drop(b);
    hub.stop();
}

/// Owner-facing inventory uses the accepted bridge, not a local OMP session note.
#[test]
fn nonstock_capabilities_reach_status_and_stay_scoped_to_live_connections() {
    let (mut hub, work) = lane_hub("");
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!(
        "{config}[lead]\nmodel = \"fake/primary\"\ncwd = \"{}\"\n",
        work.display()
    ));
    start(&mut hub);
    let (mut bridge, meta) = lead_bridge(&hub);
    let session = meta["session"].as_str().unwrap();
    let empty = json!({ "session": session, "nonstock": [] });
    assert_eq!(bridge.call("bridge.capabilities", empty.clone()), json!({}));
    for args in [&["status"][..], &["lead", "status"][..]] {
        let output = hub.cli(args);
        assert!(output.status.success());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .any(|line| line == format!("tools    {session}: non-stock none"))
        );
    }

    let report = json!({ "session": session, "nonstock": ["owner_tool", "mcp__owner_search", "owner_tool"] });
    assert_eq!(
        bridge.call("bridge.capabilities", report.clone()),
        json!({})
    );
    assert_eq!(bridge.call("bridge.capabilities", report), json!({}));
    let expected = json!([{ "session": session, "nonstock": ["mcp__owner_search", "owner_tool"] }]);
    for args in [&["status", "--json"][..], &["lead", "status", "--json"][..]] {
        assert_eq!(hub.json(args)["tools"], expected);
    }
    for args in [&["status"][..], &["lead", "status"][..]] {
        let output = hub.cli(args);
        assert!(output.status.success());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .any(|line| line
                    == format!("tools    {session}: non-stock mcp__owner_search, owner_tool"))
        );
    }
    let log = std::fs::read_to_string(hub.state().join("logs/hub.log")).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| line.contains("session non-stock tools changed"))
            .count(),
        2
    );

    // Malformed and cross-session reports cannot overwrite the accepted connection's inventory.
    for bad in [
        json!({ "session": session, "nonstock": [42] }),
        json!({ "session": "someone-else", "nonstock": ["wrong"] }),
    ] {
        assert_eq!(bridge.call("bridge.capabilities", bad), Value::Null);
    }
    assert_eq!(hub.json(&["status", "--json"])["tools"], expected);

    let (mut sub, welcome) = Bridge::connect(
        &hub,
        json!({
            "ext": 1, "session": "sub-session", "agent": "sub", "parent": session
        }),
    );
    assert_eq!(welcome["role"], "lead");
    assert_eq!(
        sub.call(
            "bridge.capabilities",
            json!({
                "session": "sub-session", "nonstock": ["sub_tool"]
            })
        ),
        json!({})
    );
    let mut both = expected.as_array().unwrap().clone();
    both.push(json!({ "session": "sub-session", "nonstock": ["sub_tool"] }));
    both.sort_by(|a, b| a["session"].as_str().cmp(&b["session"].as_str()));
    assert_eq!(hub.json(&["status", "--json"])["tools"], json!(both));
    assert_eq!(
        hub.json(&["lead", "status", "--json"])["tools"],
        json!(both)
    );
    drop(sub);
    hub.until(WAIT, || {
        (hub.json(&["status", "--json"])["tools"] == expected).then_some(())
    });

    // Reconnects replace the old connection's report; its later close cannot remove the new one.
    let (mut replacement, welcome) = Bridge::connect(
        &hub,
        json!({
            "ext": 1, "session": session, "agent": "main", "key": meta["hello"]["key"]
        }),
    );
    assert_eq!(welcome["role"], "lead");
    assert_eq!(replacement.call("bridge.capabilities", empty), json!({}));
    drop(bridge);
    let expected = json!([{ "session": session, "nonstock": [] }]);
    assert_eq!(hub.json(&["status", "--json"])["tools"], expected);
    drop(replacement);
    hub.until(WAIT, || {
        (hub.json(&["status", "--json"])["tools"] == json!([])).then_some(())
    });
}

/// Milestone 7 check 8: onboarding asks one consent question before reading anything (no tool is
/// recorded before it), a "no" is stored and not asked again (also after a restart). Work the owner
/// asks for meanwhile is not held back by onboarding (plan §7; refused before 0.2.9).
#[test]
fn onboarding_consent_is_stored_and_other_work_runs() {
    let (mut hub, work) = lane_hub("");
    let text = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!(
        "{text}[lead]\nmodel = \"fake/primary\"\ncwd = \"{}\"\n",
        work.display()
    ));
    start(&mut hub);
    let (mut b, meta) = lead_bridge(&hub);
    assert_eq!(meta["hello"]["role"], "lead");
    assert_eq!(meta["hello"]["shell"], true);
    let s = meta["session"].clone();
    let (state, _) = lead_tool(&mut b, &s, "o1", json!({ "op": "onboarding" }));
    assert!(state.contains("\"phase\":\"new\""), "{state}");
    let (_, err) = lead_tool(&mut b, &s, "o2", json!({ "op": "onboarding.start" }));
    assert!(!err);
    // Nothing is read before the consent answer.
    let early = json!({ "op": "onboarding.tool", "name": "mail", "reply": "allowed", "reads": "subjects", "message": "m1" });
    let (_, err) = lead_tool(&mut b, &s, "o3", early);
    assert!(err, "a tool before consent is refused");
    // Work goes on while onboarding runs: questions, lanes and reads (these were refused before
    // 0.2.9).
    let ask = json!({ "op": "question.ask", "text": "Which?", "source": "discord:1:2", "options": ["a", "b"] });
    let (why, _) = lead_tool(&mut b, &s, "o4", ask.clone());
    assert!(!why.contains("onboarding"), "{why}");
    let (why, _) = lead_tool(&mut b, &s, "o5", json!({ "op": "lane.open", "key": "k" }));
    assert!(!why.contains("onboarding"), "{why}");
    let (why, _) = lead_tool(&mut b, &s, "o6", json!({ "op": "lane.list" }));
    assert!(!why.contains("onboarding"), "reads stay allowed: {why}");
    let shell = |b: &mut Bridge, command: &str| {
        b.call(
            "bridge.shell",
            json!({ "tool": "bash", "command": command, "session": s }),
        )
    };
    // Rule 0 refuses only a spend, and says why and what to tell the owner (DESIGN 9.2).
    let refused = shell(&mut b, "omp usage reset");
    assert_eq!(refused["allow"], false);
    let why = refused["reason"].as_str().unwrap();
    assert!(
        why.contains("spend") && why.contains("tell the owner"),
        "{refused}"
    );
    // A `cataly` line passes the veto: the socket's roles refuse a session's owner verbs (DESIGN 8;
    // `lead.rs` checks that), so rule 0 no longer refuses it (it did before 0.2.9).
    assert_eq!(shell(&mut b, "cataly lead send hello")["allow"], true);
    // The lead's own tool named in bash (the owner's line) is refused with a pointer to the direct
    // call, which is the only form OMP offers (DESIGN 12.2 A13).
    let own = shell(
        &mut b,
        "cataly_lead onboarding.start 2>&1; echo ---; cataly_lead requests",
    );
    assert_eq!(own["allow"], false);
    assert!(
        own["reason"]
            .as_str()
            .unwrap()
            .contains("Call cataly_lead directly as a tool call"),
        "{own}"
    );
    assert_eq!(
        shell(&mut b, "cataly slot build -- cargo test")["allow"],
        true
    );
    assert_eq!(shell(&mut b, "ls ~/.config")["allow"], true);
    // A "no" is stored and ends onboarding; it is not asked again.
    let no = json!({ "op": "onboarding.consent", "reply": "no", "message": "owner-msg-1" });
    let (_, err) = lead_tool(&mut b, &s, "o7", no);
    assert!(!err);
    let (why, err) = lead_tool(&mut b, &s, "o8", json!({ "op": "onboarding.start" }));
    assert!(err && why.contains("declined"), "{why}");
    let (why, _) = lead_tool(&mut b, &s, "o9", ask);
    assert!(!why.contains("onboarding"), "{why}");
    // Onboarding has ended; rule 0 still refuses the lead's spend (DESIGN 9.2).
    assert_eq!(shell(&mut b, "omp usage reset")["allow"], false);
    assert_eq!(shell(&mut b, "cataly status")["allow"], true);
    drop(b);
    hub.stop();
    start(&mut hub);
    let (mut b, meta) = lead_bridge(&hub);
    let s = meta["session"].clone();
    let (why, err) = lead_tool(&mut b, &s, "p1", json!({ "op": "onboarding.start" }));
    assert!(
        err && why.contains("declined"),
        "kept across a restart: {why}"
    );
    let (state, _) = lead_tool(&mut b, &s, "p2", json!({ "op": "onboarding" }));
    assert!(state.contains("\"consent\":\"no\""), "{state}");
    let reopen = json!({ "op": "onboarding.start", "reopen": true, "message": "owner-msg-2" });
    let (_, err) = lead_tool(&mut b, &s, "p3", reopen);
    assert!(!err, "the owner may raise it again");
    drop(b);
    hub.stop();
}

/// Whether a file holds `text` (an unreadable file holds nothing).
fn holds(file: &Value, text: &str) -> bool {
    file.as_str()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .is_some_and(|t| t.contains(text))
}

/// Two lanes on one thread: the first completed close leaves the thread open for the other lane
/// (no `[done]`, no archive); the last one marks it done and archives it (LANE req. 42, DESIGN C17).
#[test]
fn a_completed_lane_leaves_a_thread_another_lane_uses_open() {
    let fake = FakeDiscord::start();
    let (mut hub, work) = lane_hub("");
    let token = hub.private_file("token", "fake-token");
    fake.channel(CH, 0, None);
    fake.named_thread(THREAD, CH, "Shared work");
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!("{config}{}", fake.config(&token, OWNER, &[CH])));
    start(&mut hub);
    for key in ["shared-a", "shared-b"] {
        open(
            &hub,
            key,
            &json!({ "thread": format!("discord:{THREAD}"), "cwd": work }),
        );
    }
    let ending = |f: &FakeDiscord| {
        f.calls("PATCH", &format!("/channels/{THREAD}"))
            .into_iter()
            .filter(|c| {
                c.body["archived"] == true
                    || c.body["name"]
                        .as_str()
                        .is_some_and(|n| n.starts_with("[done]"))
            })
            .collect::<Vec<_>>()
    };
    // Status words reach the thread.
    fake.wait(WAIT, |f| {
        f.calls("PATCH", &format!("/channels/{THREAD}"))
            .into_iter()
            .find(|c| c.body["name"] == "[working] Shared work")
    });
    lane(&hub, "close", &json!({ "key": "shared-a", "note": "done" })).unwrap();
    let a = record(&hub, "shared-a");
    assert_eq!(
        (a["state"].as_str(), a["outcome"].as_str()),
        (Some("closed"), Some("completed"))
    );
    assert!(
        a["receipt"]
            .to_string()
            .contains("thread left open: 1 other"),
        "{a}"
    );
    assert!(ending(&fake).is_empty(), "{:?}", ending(&fake));
    // The last lane on the thread ends it.
    lane(&hub, "close", &json!({ "key": "shared-b", "note": "done" })).unwrap();
    let done = fake.wait(WAIT, |f| {
        let e = ending(f);
        (!e.is_empty()).then_some(e)
    });
    assert_eq!(
        done[0].body["name"], "[done] Shared work",
        "{:?}",
        done[0].body
    );
    assert_eq!(done[0].body["archived"], true, "{:?}", done[0].body);
    hub.stop();
}

/// The lead delegates: an owner message in a watched channel, the lead's `lane.open` with
/// `thread_from` that message and a worktree, the kickoff first in the thread and the lead's pointer
/// in the channel, the lane's session in its worktree, reports and later owner messages in its
/// thread, and a split opening a separate lane without changing the first lane's scope.
#[test]
#[allow(clippy::too_many_lines)]
fn the_lead_delegates_to_a_lane_in_a_thread_and_a_split_opens_another() {
    let fake = FakeDiscord::start();
    let (mut hub, work) = lane_hub("");
    let repo = work.join("repo");
    let origin = work.join("origin.git");
    std::fs::create_dir_all(&repo).unwrap();
    git(&work, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("a.txt"), "1").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-qm", "one"]);
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&repo, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
    let token = hub.private_file("token", "fake-token");
    fake.channel(CH, 0, None);
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!(
        "{config}[lead]\nmodel = \"fake/primary\"\ncwd = \"{}\"\n{}",
        work.display(),
        fake.config(&token, OWNER, &[CH])
    ));
    start(&mut hub);
    hub.until(WAIT, || {
        (hub.json(&["discord", "status", "--json"])["healthy"] == true).then_some(())
    });
    let (mut b, meta) = lead_bridge(&hub);
    let s = meta["session"].clone();
    let lead_file = hub.json(&["lead", "status", "--json"])["session"]["session_file"].clone();
    // The owner asks in the channel; the request reaches the lead. Its turn ends only after the
    // lane is open, as a lead's turn that calls `lane.open` does.
    std::fs::write(data(&hub).join("hold"), "fix the login bug").unwrap();
    let asked = 800_000_000_000_000_101u64;
    fake.say(FakeDiscord::message(CH, asked, OWNER, "fix the login bug"));
    hub.until(WAIT, || {
        holds(&lead_file, "fix the login bug").then_some(())
    });
    // The lead opens a lane from that message.
    let wt_a = work.join("wt-a");
    let open_a = json!({
        "op": "lane.open", "key": "login-fix", "title": "Fix login",
        "brief": "Fix the login bug.", "checks": [{ "kind": "command", "argv": ["true"] }],
        "thread_from": format!("discord:{CH}/{asked}"),
        "kickoff": "Fixing the login bug; done when the check true passes.",
        "cwd": repo, "worktree": { "path": wt_a, "branch": "lane-a", "base": "HEAD" },
    });
    let (text, err) = lead_tool(&mut b, &s, "l1", open_a);
    assert!(!err && text.contains("started"), "{text}");
    let thread_a = asked.to_string();
    let made = fake.calls("POST", &format!("/channels/{CH}/messages/{asked}/threads"));
    assert_eq!(made.len(), 1, "one thread under the owner's message");
    assert_eq!(made[0].body["name"], "[working] Fix login");
    let a = record(&hub, "login-fix");
    assert_eq!(a["thread"], format!("discord:{thread_a}"), "{a}");
    let wt_a_real = std::fs::canonicalize(&wt_a).unwrap();
    let header = std::fs::read_to_string(a["session_file"].as_str().unwrap()).unwrap();
    let header: Value = serde_json::from_str(header.lines().next().unwrap()).unwrap();
    assert_eq!(
        header["cwd"],
        wt_a_real.display().to_string(),
        "the lane runs in its worktree"
    );
    let kickoff = fake.bot_messages(&thread_a);
    assert_eq!(
        kickoff[0]["content"], "Fixing the login bug; done when the check true passes.",
        "the kickoff line comes first"
    );
    // The lane owns the thread, so the lead's pointer stays visible in the channel.
    std::fs::write(data(&hub).join("release"), "").unwrap();
    let answer = hub.until(WAIT, || {
        fake.bot_messages(CH)
            .into_iter()
            .find(|m| m["content"] == "ok")
    });
    assert_eq!(answer["message_reference"]["message_id"], asked.to_string());
    assert!(
        fake.bot_messages(&thread_a)
            .iter()
            .all(|m| m["content"] != "ok"),
        "the thread keeps only its kickoff until the lane reports"
    );
    // A lane report reaches the thread.
    let (mut lb, _) = hello(&hub, &a);
    lb.lane_tool(
        "r1",
        &a["session_id"],
        json!({ "op": "report", "kind": "stuck", "text": "the login test needs a fixture" }),
    );
    let posts = hub.until(WAIT, || {
        let p = fake.bot_messages(&thread_a);
        (p.len() >= 2).then_some(p)
    });
    assert_eq!(
        posts[1]["content"],
        "Lane update: the login test needs a fixture"
    );
    // An owner message in the thread reaches the lane, not the lead.
    fake.say(FakeDiscord::message(
        &thread_a,
        800_000_000_000_000_102,
        OWNER,
        "also check logout",
    ));
    hub.until(WAIT, || {
        holds(&a["session_file"], "also check logout").then_some(())
    });
    assert!(!holds(&lead_file, "also check logout"));
    // A split asked for in the thread goes to the lane, which reports it to the lead; the lead
    // opens a second lane with a thread of its own (Discord nests no threads, so it sits beside
    // the first in the channel).
    let split = 800_000_000_000_000_103u64;
    fake.say(FakeDiscord::message(
        &thread_a,
        split,
        OWNER,
        "do the session check in a new thread",
    ));
    hub.until(WAIT, || {
        holds(&a["session_file"], "do the session check in a new thread").then_some(())
    });
    assert!(!holds(&lead_file, "do the session check"));
    lb.lane_tool(
        "r2",
        &a["session_id"],
        json!({ "op": "report", "kind": "waiting",
            "text": format!("split asked: session check, from discord:{thread_a}/{split}") }),
    );
    let wt_b = work.join("wt-b");
    let open_b = json!({
        "op": "lane.open", "key": "session-check", "title": "Check sessions",
        "brief": "Check sessions.", "checks": [{ "kind": "command", "argv": ["true"] }],
        "thread_from": format!("discord:{thread_a}/{split}"),
        "kickoff": "Checking sessions; done when the check true passes.",
        "cwd": repo, "worktree": { "path": wt_b, "branch": "lane-b", "base": "HEAD" },
    });
    let (text, err) = lead_tool(&mut b, &s, "l2", open_b);
    assert!(!err && text.contains("started"), "{text}");
    let bb = record(&hub, "session-check");
    let thread_b = bb["thread"]
        .as_str()
        .unwrap()
        .strip_prefix("discord:")
        .unwrap()
        .to_string();
    assert_ne!(thread_b, thread_a);
    let beside = fake.calls("POST", &format!("/channels/{CH}/threads"));
    assert_eq!(beside.len(), 1);
    assert_eq!(beside[0].body["name"], "[working] Check sessions");
    assert_eq!(
        fake.bot_messages(&thread_b)[0]["content"],
        "Checking sessions; done when the check true passes."
    );
    // The first lane keeps its scope.
    let a_now = record(&hub, "login-fix");
    for field in ["thread", "title", "session_id", "session_file", "state"] {
        assert_eq!(a_now[field], a[field], "{field}");
    }
    fake.say(FakeDiscord::message(
        &thread_b,
        800_000_000_000_002_001,
        OWNER,
        "look at token expiry first",
    ));
    hub.until(WAIT, || {
        holds(&bb["session_file"], "look at token expiry first").then_some(())
    });
    assert!(!holds(&a["session_file"], "look at token expiry first"));
    assert!(!holds(&lead_file, "look at token expiry first"));
    // The lead closes the first lane: its thread is marked done and archived.
    let mut n = 0;
    hub.until(WAIT, || {
        n += 1;
        let close = json!({ "op": "lane.close", "key": "login-fix", "note": "fixed" });
        let (text, err) = lead_tool(&mut b, &s, &format!("c{n}"), close);
        (!err).then_some(text)
    });
    let done = fake.wait(WAIT, |f| {
        f.calls("PATCH", &format!("/channels/{thread_a}"))
            .into_iter()
            .find(|c| c.body["name"] == "[done] Fix login")
    });
    assert_eq!(done.body["archived"], true, "{:?}", done.body);
    assert!(
        fake.calls("PATCH", &format!("/channels/{thread_b}"))
            .iter()
            .all(|c| c.body.get("archived").is_none()),
        "the second lane's thread stays open"
    );
    drop((b, lb));
    hub.stop();
}

/// The lead's answer can be ready while `lane.open` is still making the thread from the request:
/// the thread exists, the lane's record does not yet (on a worker it waits for a push). The
/// answer stays in the channel and the kickoff comes first in the thread.
#[test]
fn an_answer_while_its_lane_thread_is_made_stays_in_the_channel() {
    let fake = FakeDiscord::start();
    let (mut hub, work) = lane_hub("");
    let token = hub.private_file("token", "fake-token");
    fake.channel(CH, 0, None);
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!(
        "{config}[lead]\nmodel = \"fake/primary\"\ncwd = \"{}\"\n{}",
        work.display(),
        fake.config(&token, OWNER, &[CH])
    ));
    start(&mut hub);
    hub.until(WAIT, || {
        (hub.json(&["discord", "status", "--json"])["healthy"] == true).then_some(())
    });
    let (mut b, meta) = lead_bridge(&hub);
    let lead_file = hub.json(&["lead", "status", "--json"])["session"]["session_file"].clone();
    std::fs::write(data(&hub).join("hold"), "start the work").unwrap();
    let asked = 800_000_000_000_000_101u64;
    fake.say(FakeDiscord::message(CH, asked, OWNER, "start the work"));
    hub.until(WAIT, || holds(&lead_file, "start the work").then_some(()));
    // Discord makes the thread, but the open has no answer yet.
    fake.hold_thread_starts(true);
    let open = json!({
        "op": "lane.open", "key": "work-1", "title": "Work", "brief": "Do the work.",
        "checks": [{ "kind": "command", "argv": ["true"] }],
        "thread_from": format!("discord:{CH}/{asked}"),
        "kickoff": "Working; done when the check true passes.",
        "cwd": work,
    });
    let session = meta["session"].clone();
    let opening = std::thread::spawn(move || lead_tool(&mut b, &session, "l1", open));
    let made = format!("/channels/{CH}/messages/{asked}/threads");
    fake.wait(WAIT, |f| (!f.calls("POST", &made).is_empty()).then_some(()));
    // Meanwhile the lead's turn ends with its answer.
    std::fs::write(data(&hub).join("release"), "").unwrap();
    let thread = asked.to_string();
    let answer = fake.wait(WAIT, |f| {
        let mut posted = f.bot_messages(CH);
        posted.extend(f.bot_messages(&thread));
        posted.into_iter().find(|m| m["content"] == "ok")
    });
    fake.hold_thread_starts(false);
    let (text, err) = opening.join().unwrap();
    assert!(!err && text.contains("started"), "{text}");
    assert_eq!(
        answer["channel_id"], CH,
        "the lead's pointer stays in the channel"
    );
    assert_eq!(answer["message_reference"]["message_id"], thread);
    let first = fake.wait(WAIT, |f| f.bot_messages(&thread).first().cloned());
    assert_eq!(
        first["content"], "Working; done when the check true passes.",
        "the kickoff comes first in the lane's thread"
    );
    hub.stop();
}

/// A lane the owner opened while the lead sleeps: its start and a progress report are quiet and
/// leave the lead asleep; a stuck report wakes it on the same session, and both reports reach that
/// session (the quiet one with the first turn after the wake).
#[test]
fn a_lane_report_wakes_the_sleeping_lead_on_its_session() {
    let (mut hub, work) = lane_hub("");
    let text = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&format!(
        "{text}[lead]\nmodel = \"fake/primary\"\ncwd = \"{}\"\n",
        work.display()
    ));
    hub.env
        .push(("CATALY_IDLE_SLEEP".into(), PathBuf::from("2s")));
    start(&mut hub);
    let lead = |hub: &TestHub| hub.json(&["lead", "status", "--json"]);
    let slept = hub.until(WAIT, || {
        let v = lead(&hub);
        (v["phase"] == "asleep").then_some(v)
    });
    let session = slept["asleep"]["session_id"].clone();
    assert!(session.is_string(), "{slept}");

    open(&hub, "w-1", &json!({}));
    let rec = record(&hub, "w-1");
    let (mut b, _) = hello(&hub, &rec);
    let quiet = b.lane_tool(
        "r1",
        &rec["session_id"],
        json!({ "op": "report", "kind": "progress", "text": "progress-mark-7" }),
    );
    assert_ne!(quiet["error"], true, "{quiet}");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(lead(&hub)["phase"], "asleep", "a quiet report waits");

    let urgent = b.lane_tool(
        "r2",
        &rec["session_id"],
        json!({ "op": "report", "kind": "stuck", "text": "stuck-mark-9" }),
    );
    assert_ne!(urgent["error"], true, "{urgent}");
    let woke = hub.until(WAIT, || {
        let v = lead(&hub);
        (v["phase"] == "live").then_some(v)
    });
    assert_eq!(woke["session"]["session_id"], session, "{woke}");
    let file = PathBuf::from(woke["session"]["session_file"].as_str().unwrap());
    hub.until(WAIT, || {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        (text.contains("stuck-mark-9") && text.contains("progress-mark-7")).then_some(())
    });
    drop(b);
    hub.stop();
}

/// Withhold ready only on resume; probes and fresh launches remain real fake-OMP exchanges.
fn stall_resumes(hub: &TestHub) {
    let bin = hub.root.join("bin");
    std::fs::rename(bin.join("omp"), bin.join("omp-real")).unwrap();
    std::fs::write(
        bin.join("omp"),
        "#!/bin/sh\nfor arg do\n case \"$arg\" in --resume=*) printf 'attempt\\n' >> \"$(dirname \"$0\")/omp-data/resume-started\"; cat >/dev/null; exit 1;; esac\ndone\nexec \"$(dirname \"$0\")/omp-real\" \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(bin.join("omp"), std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn pushed_repo(work: &Path) -> PathBuf {
    let repo = work.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("a.txt"), "original").unwrap();
    std::fs::write(repo.join(".gitignore"), "ignored.txt\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "base"]);
    let origin = work.join("origin.git");
    git(work, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&repo, &["push", "-q", "origin", "HEAD:main"]);
    repo
}

/// An open still waiting in `git worktree add` holds up no other lane's open: path reservations
/// exclude only a worktree removal, not each other.
#[test]
fn an_open_waiting_in_git_holds_up_no_other_open() {
    let (mut hub, work) = lane_hub("");
    let repo = pushed_repo(&work);
    let gate = work.join("gate");
    assert!(
        Command::new("mkfifo")
            .arg(&gate)
            .status()
            .unwrap()
            .success()
    );
    let entered = work.join("hook-entered");
    let hook = repo.join(".git/hooks/post-checkout");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\n: > '{}'\nread -r _ < '{}'\n",
            entered.display(),
            gate.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    start(&mut hub);
    let params = |key: &str, extra: Value| {
        let mut p = json!({
            "key": key,
            "title": format!("Work {key}"),
            "brief": "Do the work.",
            "checks": [{ "kind": "command", "argv": ["true"] }],
        });
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        p.to_string()
    };
    let slow = params(
        "slow",
        json!({"cwd": repo, "worktree": {"path": work.join("slow-tree"), "branch": "slow", "base": "HEAD"}}),
    );
    let mut slow = hub
        .command(&["lane", "open", "--json", "--params", &slow])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    hub.until(WAIT, || entered.exists().then_some(()));
    let quick = params("quick", json!({}));
    let mut quick = hub
        .command(&["lane", "open", "--json", "--params", &quick])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let opened = hub.until(Duration::from_secs(20), || quick.try_wait().unwrap());
    assert!(opened.success(), "the second open failed");
    assert!(
        slow.try_wait().unwrap().is_none(),
        "the first open is still in git"
    );
    std::fs::write(&gate, b"go\n").unwrap();
    assert!(slow.wait().unwrap().success(), "the first open failed");
    assert_eq!(record(&hub, "slow")["state"], "running");
    assert_eq!(record(&hub, "quick")["state"], "running");
}

fn resume_preserves_work(kind: &str, reopen: bool) {
    let (mut hub, work) = lane_hub("");
    let repo = pushed_repo(&work);
    let tree = work.join("lane-tree");
    start(&mut hub);
    open(
        &hub,
        "preserve",
        &json!({
            "cwd": repo, "worktree": {"path": tree, "branch": "lane-work", "base": "HEAD"}
        }),
    );
    let before = record(&hub, "preserve");
    let files: &[(&str, &str)] = match kind {
        "dirty" => &[("a.txt", "tracked work"), ("new.txt", "untracked work")],
        "commit" => &[("a.txt", "unpushed work")],
        "ignored" => &[("ignored.txt", "unique ignored work")],
        _ => panic!("unknown case"),
    };
    for (file, text) in files {
        std::fs::write(tree.join(file), text).unwrap();
    }
    if kind == "commit" {
        git(&tree, &["add", "a.txt"]);
        git(&tree, &["commit", "-qm", "unpublished"]);
    }
    if reopen {
        lane(
            &hub,
            "park",
            &json!({"key":"preserve", "reason":"wait", "condition":"owner"}),
        )
        .unwrap();
        stall_resumes(&hub);
        assert_recovering_reopen(&hub, "preserve");
    } else {
        hub.stop();
        stall_resumes(&hub);
        start(&mut hub);
        hub.until(Duration::from_secs(400), || {
            hub.events()
                .iter()
                .any(|e| e["kind"] == "lane.recap")
                .then_some(())
        });
    }
    let after = record(&hub, "preserve");
    assert_eq!(after["state"], "held", "{after}");
    assert!(
        after["lost"].as_str().unwrap().contains("Timeout"),
        "{after}"
    );
    assert_eq!(after["worktrees"], json!([tree]));
    for field in [
        "session_id",
        "session_file",
        "cwd",
        "worktrees",
        "thread",
        "run_id",
    ] {
        assert_eq!(after[field], before[field], "{field}: {after}");
    }
    assert_eq!(after["live"], false);
    for (file, text) in files {
        assert_eq!(std::fs::read_to_string(tree.join(file)).unwrap(), *text);
    }
    assert_eq!(
        goal(&hub, &before["session_id"]),
        if reopen { "paused" } else { "active" }
    );
    hub.stop();
}

fn assert_recovering_reopen(hub: &TestHub, key: &str) {
    let asked = Instant::now();
    let response = lane(hub, "reopen", &json!({"key":key})).unwrap();
    assert!(
        response.as_str().unwrap().starts_with("recovering:"),
        "{response}"
    );
    assert!(
        asked.elapsed() < Duration::from_secs(120),
        "the response must not wait for the whole episode"
    );
    hub.until(WAIT, || {
        (std::fs::read_to_string(data(hub).join("resume-started"))
            .unwrap()
            .lines()
            .count()
            == 2)
            .then_some(())
    });
    hub.until(Duration::from_secs(400), || {
        record(hub, key)["status"]
            .as_str()
            .is_some_and(|status| status.contains("start failed; work retained"))
            .then_some(())
    });
}

#[test]
fn resume_timeout_keeps_dirty_worktree() {
    resume_preserves_work("dirty", false);
}

#[test]
fn resume_timeout_keeps_unpushed_worktree() {
    resume_preserves_work("commit", false);
}

#[test]
fn resume_timeout_keeps_ignored_worktree() {
    resume_preserves_work("ignored", false);
}

#[test]
fn reopen_timeout_keeps_identity_and_worktree() {
    resume_preserves_work("ignored", true);
}

#[test]
fn completed_close_preserves_ignored_files() {
    let (mut hub, work) = lane_hub("");
    let repo = pushed_repo(&work);
    let tree = work.join("lane-tree");
    start(&mut hub);
    open(
        &hub,
        "ignored-close",
        &json!({
            "cwd": repo, "worktree": {"path": tree, "branch": "lane-work", "base": "HEAD"}
        }),
    );
    std::fs::write(tree.join("ignored.txt"), "irreplaceable").unwrap();
    lane(
        &hub,
        "close",
        &json!({"key":"ignored-close", "note":"done"}),
    )
    .unwrap();
    let rec = record(&hub, "ignored-close");
    assert_eq!(rec["state"], "closed");
    assert_eq!(
        std::fs::read_to_string(tree.join("ignored.txt")).unwrap(),
        "irreplaceable"
    );
    assert!(rec["receipt"].to_string().contains("kept"), "{rec}");
    hub.stop();
}

#[test]
fn completed_close_removes_clean_worktree() {
    let (mut hub, work) = lane_hub("");
    let repo = pushed_repo(&work);
    let tree = work.join("lane-tree");
    start(&mut hub);
    open(
        &hub,
        "clean-close",
        &json!({
            "cwd": repo, "worktree": {"path": tree, "branch": "lane-work", "base": "HEAD"}
        }),
    );
    let sibling = work.join("lane-tree-sibling");
    std::fs::create_dir(&sibling).unwrap();
    open(
        &hub,
        "sibling-reader",
        &json!({"cwd": sibling, "look_only": true}),
    );
    lane(&hub, "close", &json!({"key":"clean-close", "note":"done"})).unwrap();
    assert!(!tree.exists());
    let rec = record(&hub, "clean-close");
    assert_eq!(rec["state"], "closed");
    assert!(rec["receipt"].to_string().contains("removed"), "{rec}");
    hub.stop();
}

fn close_published_symlink_worktree(legacy: bool, missing_link: bool) {
    let (mut hub, work) = lane_hub("");
    let repo = pushed_repo(&work);
    let link = hub.root.join("work-link");
    std::os::unix::fs::symlink(&work, &link).unwrap();
    let given = link.join("lane-tree");
    start(&mut hub);
    // Close runs signals after the unsent-work check but before the preservation boundary.
    let argv = if missing_link {
        json!(["rm", link])
    } else {
        json!(["true"])
    };
    open(
        &hub,
        "published-close",
        &json!({
            "cwd": repo, "worktree": {"path": given, "branch": "lane-work", "base": "HEAD"},
            "checks": [{"kind":"command", "argv":argv}]
        }),
    );
    let real = given.canonicalize().unwrap();
    let before = record(&hub, "published-close");
    // A file published before 0.2.9, when lanes could still publish: its registration is all that
    // remains, and it still keeps the worktree at close.
    hub.stop();
    let db = recovery::db(&hub);
    let file = real.join("a.txt").display().to_string();
    let doc = json!({"lane": "published-close", "path": file, "versions": []}).to_string();
    db.execute(
        "INSERT INTO coord (kind, id, version, at_ms, doc) VALUES ('file', ?1, 1, 0, ?2)",
        [file.as_str(), doc.as_str()],
    )
    .unwrap();
    if legacy {
        // Simulate ownership persisted by an older hub, without changing the canonical file path.
        assert_eq!(
            db.execute(
                "UPDATE lanes SET record = json_set(record, '$.worktrees', json_array(?1)) WHERE key = 'published-close'",
                [given.to_str().unwrap()],
            ).unwrap(),
            1
        );
    }
    drop(db);
    start(&mut hub);
    hub.until(WAIT, || {
        (record(&hub, "published-close")["live"] == true).then_some(())
    });
    lane(
        &hub,
        "close",
        &json!({"key":"published-close", "note":"done"}),
    )
    .unwrap();
    if missing_link {
        assert!(!link.exists(), "the close signal removed the symlink");
    }
    let rec = record(&hub, "published-close");
    assert_eq!(rec["state"], "closed", "{rec}");
    assert!(real.is_dir(), "the published worktree was removed: {rec}");
    let kept = if missing_link {
        "kept: its path cannot be resolved"
    } else {
        "kept: it holds a published file"
    };
    assert!(rec["receipt"].to_string().contains(kept), "{rec}");
    assert_eq!(
        std::fs::read_to_string(real.join("a.txt")).unwrap(),
        "original"
    );
    if !legacy {
        // Ownership keeps the path as given; the close resolved it.
        assert_eq!(before["worktrees"], json!([given]));
    }
    hub.stop();
}

#[test]
fn completed_close_keeps_published_symlink_worktree() {
    close_published_symlink_worktree(false, false);
}

#[test]
fn completed_close_keeps_published_legacy_symlink_worktree() {
    close_published_symlink_worktree(true, false);
}

#[test]
fn completed_close_keeps_published_worktree_when_symlink_is_missing() {
    close_published_symlink_worktree(true, true);
}

fn close_shared_worktree(usage: &str) {
    let (mut hub, work) = lane_hub("");
    let repo = pushed_repo(&work);
    std::fs::create_dir(repo.join("nested")).unwrap();
    std::fs::write(repo.join("nested/review.txt"), "reviewed").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "review directory"]);
    git(&repo, &["push", "-q", "origin", "HEAD:main"]);
    let alias = work.join("alias");
    std::os::unix::fs::symlink(&work, &alias).unwrap();
    let tree = work.join("lane-tree");
    let owned = alias.join("lane-tree");
    let nested = tree.join("nested");
    start(&mut hub);
    open(
        &hub,
        "shared-owner",
        &json!({
            "cwd": repo, "worktree": {"path": owned, "branch": "shared", "base": "HEAD"}
        }),
    );
    open(
        &hub,
        "shared-reader",
        &json!({"cwd": if usage == "registered" { &repo } else { &nested }, "look_only": true}),
    );
    let reader = record(&hub, "shared-reader");
    if usage == "registered" {
        let (mut bridge, hello) = hello(&hub, &reader);
        assert_eq!(hello["role"], "lane", "{hello}");
        let registered = bridge.lane_tool(
            "shared-tree",
            &reader["session_id"],
            json!({"op": "worktree", "path": nested}),
        );
        assert!(
            registered["text"].as_str().unwrap().contains("registered"),
            "{registered}"
        );
    } else if usage == "closed" {
        lane(
            &hub,
            "park",
            &json!({"key": "shared-reader", "reason": "review finished"}),
        )
        .unwrap();
        assert_eq!(record(&hub, "shared-reader")["state"], "closed");
    }
    lane(
        &hub,
        "close",
        &json!({"key": "shared-owner", "note": "done"}),
    )
    .unwrap();
    let rec = record(&hub, "shared-owner");
    assert_eq!(rec["state"], "closed");
    if usage == "closed" {
        assert!(!tree.exists(), "a closed lane no longer reserves its cwd");
        assert!(rec["receipt"].to_string().contains("removed"), "{rec}");
    } else {
        assert!(
            nested.is_dir(),
            "another open lane lost its directory: {rec}"
        );
        assert_eq!(
            std::fs::read_to_string(nested.join("review.txt")).unwrap(),
            "reviewed"
        );
        assert!(
            rec["receipt"]
                .to_string()
                .contains("kept: in use by lane shared-reader"),
            "{rec}"
        );
        let after = record(&hub, "shared-reader");
        assert_eq!(after["state"], "running", "{after}");
        assert_eq!(after["session_id"], reader["session_id"]);
    }
    hub.stop();
}

#[test]
fn completed_close_keeps_another_lanes_cwd() {
    close_shared_worktree("cwd");
}

#[test]
fn completed_close_keeps_another_lanes_registered_worktree() {
    close_shared_worktree("registered");
}

#[test]
fn completed_close_ignores_a_closed_lanes_cwd() {
    close_shared_worktree("closed");
}

/// A pre-spawn failure proves no writer existed. Git locking is an actual removal refusal.
#[test]
fn failed_fresh_worktree_removal_keeps_record() {
    let (mut hub, work) = lane_hub("");
    let repo = pushed_repo(&work);
    let tree = work.join("lane-tree");
    let git_bin = Command::new("which").arg("git").output().unwrap();
    let git_bin = String::from_utf8(git_bin.stdout).unwrap();
    let wrapper = hub.root.join("bin/git");
    std::fs::write(&wrapper, format!(
        "#!/bin/sh\n\"{}\" \"$@\" || exit $?\nif [ \"$1 $2\" = 'worktree add' ]; then \"{}\" worktree lock '{}'; fi\n",
        git_bin.trim(), git_bin.trim(), tree.display()
    )).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(hub.root.join("bin"))
            .chain(std::env::split_paths(&support::path_without_omp())),
    )
    .unwrap();
    hub.env.push(("PATH".into(), PathBuf::from(path)));
    start(&mut hub);
    std::fs::create_dir_all(hub.state().join("sessions/lanes")).unwrap();
    std::fs::write(
        hub.state().join("sessions/lanes/refused"),
        "not a directory",
    )
    .unwrap();
    let result = lane(
        &hub,
        "open",
        &json!({
            "key":"refused", "title":"Refused allocation", "brief":"Work.",
            "checks":[{"kind":"command","argv":["true"]}], "cwd":repo,
            "worktree":{"path":tree,"branch":"refused","base":"HEAD"}
        }),
    );
    assert!(result.is_err());
    let rec = record(&hub, "refused");
    assert_eq!(rec["state"], "held", "{rec}");
    assert!(
        rec["receipt"]
            .to_string()
            .contains("git worktree remove refused"),
        "{rec}"
    );
    assert!(tree.is_dir());
    hub.stop();
}

#[test]
fn parking_cancels_an_existing_session_start_without_losing_work() {
    let (mut hub, work) = lane_hub("");
    let repo = pushed_repo(&work);
    let tree = work.join("lane-tree");
    start(&mut hub);
    open(
        &hub,
        "cancel-resume",
        &json!({
            "cwd":repo, "worktree":{"path":tree,"branch":"cancel-resume","base":"HEAD"}
        }),
    );
    std::fs::write(tree.join("ignored.txt"), "retained on cancellation").unwrap();
    let before = record(&hub, "cancel-resume");
    hub.stop();
    stall_resumes(&hub);
    start(&mut hub);
    hub.until(WAIT, || {
        data(&hub).join("resume-started").exists().then_some(())
    });
    let parked = lane(
        &hub,
        "park",
        &json!({
            "key":"cancel-resume", "reason":"owner stopped recovery", "condition":"explicit retry"
        }),
    )
    .unwrap();
    assert_eq!(parked, "closed parked");
    let after = record(&hub, "cancel-resume");
    assert_eq!(after["session_id"], before["session_id"]);
    assert_eq!(after["run_id"], before["run_id"]);
    assert_eq!(after["live"], false);
    assert_eq!(
        std::fs::read_to_string(tree.join("ignored.txt")).unwrap(),
        "retained on cancellation"
    );
    hub.stop();
}

#[test]
fn lane_status_selects_the_positional_key() {
    let (mut hub, _) = lane_hub("");
    start(&mut hub);
    open(&hub, "cli-one", &json!({}));
    open(&hub, "cli-two", &json!({}));
    let status = hub.cli(&["lane", "status", "cli-one"]);
    assert!(status.status.success(), "{status:?}");
    let text = String::from_utf8(status.stdout).unwrap();
    assert!(text.contains("cli-one"), "{text}");
    assert!(!text.contains("cli-two"), "{text}");
    let json_status = hub.json(&["lane", "status", "cli-two", "--json"]);
    let text = json_status.as_str().unwrap();
    assert!(
        text.contains("cli-two") && !text.contains("cli-one"),
        "{text}"
    );
    hub.stop();
}
