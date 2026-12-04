//! Owner approval RPC against a temporary Unix socket and two fake OMP children.

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::{TestHub, web::Web};

const WAIT: Duration = Duration::from_secs(8);

#[test]
fn approval_ticket_does_not_consume_another_lanes_identical_omp_id() {
    let mut hub = TestHub::new("");
    let omp = hub.install_fake("omp");
    for feature in ["rpc", "turns", "evalask"] {
        hub.fixture("omp", feature, Some(""));
    }
    let work = hub.root.join("work");
    std::fs::create_dir(&work).unwrap();
    hub.write_config(&format!(
        "[omp]\npath = {:?}\n[lanes]\nmodel = 'fake/primary'\ncwd = {:?}\n[web]\nremote_approvals = true\n",
        omp, work
    ));
    hub.start();
    hub.until(WAIT, || hub.json(&["status", "--json"])["omp"].is_object().then_some(()));
    let web = Web::new(&hub);
    for (key, room) in [("lane-a", "alpha"), ("lane-b", "beta")] {
        let opened = web.ok("lane", &json!({"op": "open", "key": key, "title": key,
            "thread": format!("web:{room}"), "brief": "Wait for instructions.",
            "checks": [{"kind": "command", "argv": ["true"]}]}));
        assert_eq!(opened["outcome"], "started", "{opened}");
        web.ok("lane", &json!({"op": "send", "key": key, "text": "EVALASK"}));
    }
    let cards = hub.until(WAIT, || {
        let page = web.ok("web.approvals", &json!({}));
        let cards = page["approvals"].as_array().unwrap();
        (cards.len() == 2).then(|| cards.clone())
    });
    let a = cards.iter().find(|c| c["lane"] == "lane-a").unwrap();
    let b = cards.iter().find(|c| c["lane"] == "lane-b").unwrap();
    assert_eq!((a["owner"].as_str(), a["room"].as_str()), (Some("lane"), Some("alpha")));
    assert_eq!((b["owner"].as_str(), b["room"].as_str()), (Some("lane"), Some("beta")));
    assert_ne!(a["ticket"], b["ticket"]);

    let approve = json!({"ticket": a["ticket"], "decision": "approve_once"});
    assert_eq!(web.ok("web.approval.decide", &approve), json!({}));
    assert_eq!(web.ok("web.approvals", &json!({}))["approvals"], json!([b]));
    assert_eq!(web.call("web.approval.decide", &approve).unwrap_err()["code"], "refused");
    web.ok("web.approval.decide", &json!({"ticket": b["ticket"], "decision": "deny"}));
    assert_eq!(web.ok("web.approvals", &json!({}))["approvals"], json!([]));

    let responses = hub.root.join("bin/omp-data/responses");
    let count = hub.until(WAIT, || {
        let text = std::fs::read_to_string(&responses).ok()?;
        (text.lines().count() >= 2).then_some(text)
    });
    let mut frames = count.lines().map(|line| serde_json::from_str::<Value>(line).unwrap()).collect::<Vec<_>>();
    frames.sort_by(|left, right| left["value"].as_str().cmp(&right["value"].as_str()));
    assert_eq!(frames, [
        json!({"type": "extension_ui_response", "id": "eval-1", "value": "Approve"}),
        json!({"type": "extension_ui_response", "id": "eval-1", "value": "Deny"}),
    ]);
    assert!(hub.stop().success());
}
