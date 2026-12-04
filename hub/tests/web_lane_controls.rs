//! Guarded owner lane RPCs through the real hub, with only an isolated fake OMP.

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

mod support;

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use support::{LeadBridge, TestHub};
use support::web::{Web, thread_of};

const WAIT: Duration = Duration::from_secs(8);

const KEY: &str = "web-review";

fn lane_hub(answer: Option<&str>) -> (TestHub, PathBuf) {
    let mut hub = TestHub::new("");
    let omp = hub.install_fake("omp");
    for feature in ["rpc", "turns"] {
        hub.fixture("omp", feature, Some(""));
    }
    hub.fixture("omp", "answer.json", answer);
    let work = hub.root.join("work");
    std::fs::create_dir(&work).unwrap();
    hub.write_config(&format!("[omp]\npath = {omp:?}\n[lanes]\nmodel = 'fake/primary'\ncwd = {work:?}\n"));
    hub.start();
    hub.until(WAIT, || hub.json(&["status", "--json"])["omp"].is_object().then_some(()));
    (hub, work)
}

fn record(hub: &TestHub) -> Value {
    hub.json(&["lane", "list", "--json"]).as_array().unwrap().iter()
        .find(|rec| rec["key"] == KEY).unwrap().clone()
}

fn goal(hub: &TestHub, id: &Value) -> String {
    std::fs::read_to_string(hub.root.join(format!("bin/omp-data/goal-{}", id.as_str().unwrap())))
        .unwrap().trim().to_string()
}

fn lane_tool(bridge: &mut LeadBridge, call: &str, session: &Value, input: Value) -> Value {
    bridge.call("bridge.tool", &json!({"call":call,"tool":"cataly_lane","session":session,"input":input}))
}

fn open(web: &Web<'_>) -> (String, String) {
    web.ready(WAIT);
    let source = web.send("planning", "Check the delivery note.");
    let opened = web.ok("web.lane.open", &json!({
        "room":"planning", "post":source.id, "request_id":"lane-review-request",
        "key":KEY, "title":"Delivery note", "task":"Write delivery.txt and report.",
        "done":{"kind":"file", "path":"delivery.txt"},
    }));
    assert_eq!(opened["outcome"], "started", "{opened}");
    (source.message, format!("web:{}", thread_of(source.id)))
}

fn detail(web: &Web<'_>) -> Value {
    web.ok("web.lane.detail", &json!({"key":KEY, "kind":"lane"}))
}

fn eligible(hub: &TestHub, web: &Web<'_>, action: &str) -> Value {
    hub.until(WAIT, || {
        let current = detail(web);
        current["lane"]["actions"].as_array().unwrap().contains(&json!(action))
            .then(|| current["lane"]["target"].clone())
    })
}

fn act(web: &Web<'_>, target: &Value, operation: &str) -> Value {
    web.ok("web.lane.action", &json!({"target":target,"action":operation}))["outcome"].clone()
}

#[test]
fn wrong_room_source_thread_and_stale_targets_cannot_pause_or_resume_the_live_goal() {
    let (mut hub, _) = lane_hub(None);
    let web = Web::new(&hub);
    let (source, thread) = open(&web);
    let target = eligible(&hub, &web, "pause");
    let id = record(&hub)["session_id"].clone();
    assert_eq!(target["source"], source);
    assert_eq!(target["thread"], thread);
    let other = web.send("other", "Same owner, different room.");
    for (field, wrong) in [("room", json!("other")), ("source", json!(other.message)),
        ("thread", json!(format!("web:{}", thread_of(other.id)))), ("revision", json!("different"))] {
        let mut changed = target.clone();
        changed[field] = wrong;
        assert!(web.call("web.lane.action", &json!({"target":changed,"action":"pause"})).is_err(), "{field}");
        assert_eq!(goal(&hub, &id), "active", "{field} altered a live session");
    }
    assert_eq!(act(&web, &target, "pause"), "paused");
    assert_eq!(goal(&hub, &id), "paused");
    assert!(web.call("web.lane.action", &json!({"target":target,"action":"resume"})).is_err());
    assert_eq!(goal(&hub, &id), "paused");
    assert_eq!(act(&web, &eligible(&hub, &web, "resume"), "resume"), "resumed");
    assert_eq!(goal(&hub, &id), "active");
    assert_eq!(record(&hub)["session_id"], id);
    hub.stop();
}

#[test]
fn machine_failure_repair_reaches_the_same_session_once_then_owner_reviews_and_archives() {
    let (mut hub, work) = lane_hub(Some("\"Fake assistant output\""));
    let web = Web::new(&hub);
    let (source, thread) = open(&web);
    let rec = record(&hub);
    let id = &rec["session_id"];
    let file = rec["session_file"].as_str().unwrap();
    let (mut bridge, _) = LeadBridge::connect_session(&hub, id.clone());
    let report = lane_tool(&mut bridge, "web-report", id, json!({
        "op":"report","kind":"progress","summary":"Ready for a check",
        "text":"Owner sees report; token=fixture-secret-value",
    }));
    assert!(report["text"].as_str().unwrap().contains("web-review#1"), "{report}");
    let claim = lane_tool(&mut bridge, "web-claim", id, json!({"op":"claim","evidence":"web-review#1"}));
    assert!(claim["text"].as_str().unwrap().contains("review"), "{claim}");
    assert_eq!(act(&web, &eligible(&hub, &web, "check"), "check"), "check_failed");
    let checked = detail(&web);
    assert_eq!(checked["lane"]["state"], "claimed");
    assert_eq!(checked["claim"]["explicit_review"], true);
    assert_eq!(checked["checks"][0]["pass"], false);
    assert_eq!(checked["reports"][0]["summary"], "Ready for a check");
    assert!(!checked.to_string().contains("fixture-secret-value"));
    assert!(checked["output"].as_array().unwrap().contains(&json!("Fake assistant output")), "{checked}");
    assert!(checked.get("dialogs").is_none());
    let target = eligible(&hub, &web, "repair");
    let repair = json!({"target":target,"action":"repair","note":"Replace the absent delivery artifact."});
    assert_eq!(web.ok("web.lane.action", &repair)["outcome"], "repair_sent");
    assert!(web.call("web.lane.action", &repair).is_err());
    hub.until(WAIT, || {
        std::fs::read_to_string(file).unwrap().contains("Replace the absent delivery artifact.").then_some(())
    });
    assert_eq!(std::fs::read_to_string(file).unwrap().matches("Replace the absent delivery artifact.").count(), 1);
    assert_eq!(record(&hub)["session_id"], *id);
    assert_eq!(record(&hub)["run_id"], rec["run_id"]);
    std::fs::write(work.join("delivery.txt"), "fixture artifact").unwrap();
    assert_eq!(act(&web, &eligible(&hub, &web, "check"), "check"), "check_passed");
    assert_eq!(detail(&web)["checks"][0]["pass"], true);
    let stale_pass = eligible(&hub, &web, "review");
    std::fs::remove_file(work.join("delivery.txt")).unwrap();
    assert!(web.call("web.lane.action", &json!({"target":stale_pass,"action":"review"})).is_err());
    let refreshed = detail(&web);
    assert_eq!(refreshed["lane"]["state"], "rejected");
    assert_eq!(refreshed["checks"][0]["pass"], false);
    std::fs::write(work.join("delivery.txt"), "replacement artifact").unwrap();
    assert_eq!(act(&web, &eligible(&hub, &web, "check"), "check"), "check_passed");
    assert_eq!(act(&web, &eligible(&hub, &web, "review"), "review"), "reviewed");
    let archive = web.ok("web.lanes", &json!({"kind":"archived"}));
    assert_eq!(archive["lanes"][0]["target"]["source"], source);
    assert_eq!(archive["lanes"][0]["target"]["thread"], thread);
    assert_eq!(archive["lanes"][0]["state"], "closed");
    let closed = detail(&web);
    assert_eq!(closed["reports"][0]["id"], "web-review#1");
    assert!(closed["output"].as_array().unwrap().contains(&json!("Fake assistant output")));
    hub.stop();
}
