//! The operations panel through the real hub and its web inbox: `web.panel` projects the facts in
//! the browser's contract, and `web.mute` changes what it reports.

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
use support::web::{self, Web};

const WAIT: Duration = Duration::from_secs(30);

fn hub(language: &str) -> TestHub {
    let hub = TestHub::new("");
    let omp = hub.install_fake("omp");
    hub.write_config(&format!(
        "[hub]\nlanguage = \"{language}\"\n[omp]\npath = \"{}\"\n{}",
        omp.display(),
        web::ops_destination("ops"),
    ));
    hub
}

#[test]
fn the_panel_projects_the_contract_and_follows_the_mute() {
    for (language, summary) in [("ko", "모두 정상"), ("en", "All fine")] {
        let mut hub = hub(language);
        hub.start();
        let web = Web::new(&hub);
        let panel = hub.until(WAIT, || web.call("web.panel", &json!({})).ok());
        assert_eq!(panel["version"], env!("CARGO_PKG_VERSION"), "{panel}");
        assert!(
            ["fine", "watch", "act"].contains(&panel["level"].as_str().unwrap()),
            "{panel}"
        );
        if panel["level"] == "fine" {
            assert_eq!(panel["summary"], summary, "{panel}");
        }
        assert!(panel["host"]["state"].is_string(), "{panel}");
        assert!(panel["host"]["text"].as_str().is_some_and(|t| !t.is_empty()));
        assert!(panel["people"]["lead"].is_string(), "{panel}");
        assert!(panel["people"]["lead_text"].is_string(), "{panel}");
        assert_eq!(panel["people"]["workers"], json!([]));
        assert_eq!(panel["people"]["workers_total"], 0);
        assert!(panel["issues"].is_array() && panel["recent"].is_array());
        assert_eq!(panel["default_mute_minutes"], 60);
        assert!(panel["muted_until_ms"].is_null(), "{panel}");
        let muted = web.ok("web.mute", &json!({ "minutes": 30 }));
        let until = muted["muted_until_ms"].as_i64().unwrap();
        assert_eq!(web.panel()["muted_until_ms"], until);
        web.ok("web.mute", &json!({ "minutes": 0 }));
        assert!(web.panel()["muted_until_ms"].is_null());
    }
}

#[test]
fn web_overview_does_not_fetch_missing_usage_and_reads_a_seeded_cache() {
    let mut hub = TestHub::new("");
    let omp = hub.install_fake("omp");
    hub.write_config(&format!(
        "[omp]\npath = \"{}\"\n[limits]\nenabled = true\n{}",
        omp.display(),
        web::ops_destination("ops"),
    ));
    hub.fixture("omp", "usage.json", Some(r#"{
        "reports": [{"provider": "fixture", "limits": [
            {"id": "five", "label": "5h", "amount": {"used": 46, "limit": 100, "unit": "percent"}}
        ]}],
        "accountsWithoutUsage": [], "disabledCredentials": [], "capacity": {}
    }"#));
    hub.start();
    let web = Web::new(&hub);

    let panel = hub.until(WAIT, || web.call("web.panel", &json!({})).ok());
    assert!(panel["limits"].is_null(), "{panel}");
    let cold = web.ok("web.limits", &json!({}));
    assert!(cold["fetched_ms"].is_null(), "{cold}");
    assert_eq!(cold["accounts"], json!([]));

    // The local CLI method may fetch the test fixture, proving that the cold web result was not
    // because the fake lacked usage. The browser method must project that already-collected answer.
    let local = web.ok("limits", &json!({"refresh": true}));
    let warm = web.ok("web.limits", &json!({}));
    assert_eq!(warm["fetched_ms"], local["fetched_ms"]);
    assert_eq!(warm["accounts"][0]["windows"][0]["used_percent"], 46.0);
}

#[test]
fn web_lead_start_refuses_a_persisted_quota_block_before_startup() {
    let mut hub = TestHub::new("");
    let omp = hub.install_fake("omp");
    hub.fixture("omp", "rpc", Some(""));
    let work = hub.root.join("lead-work");
    std::fs::create_dir(&work).unwrap();
    hub.write_config(&format!(
        "[omp]\npath = \"{}\"\n[lead]\nmodel = \"fake/primary\"\ncwd = \"{}\"\nautostart = false\n",
        omp.display(),
        work.display(),
    ));
    hub.start();
    let web = Web::new(&hub);
    hub.until(WAIT, || (web.panel()["lead_can_start"] == true).then_some(()));
    let db = rusqlite::Connection::open(hub.state().join("cataly.db")).unwrap();
    db.busy_timeout(Duration::from_secs(2)).unwrap();
    db.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('lead_quota_blocked', 'usage limit reached')",
        [],
    ).unwrap();

    let refusal = web.call("web.lead.start", &json!({})).unwrap_err();

    assert_eq!(refusal["code"], "refused");
    assert_eq!(web.panel()["lead_can_start"], false);
    assert!(web.ok("lead.status", &json!({}))["session"].is_null());
}
