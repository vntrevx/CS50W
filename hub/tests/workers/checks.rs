//! The light check of idle workers: `hello` and `status` over a connection the hub closes again,
//! every `check` interval; the owner's `worker doctor` reaches it at once. What the hub knows of a
//! worker reaches the owner in `worker list` and in the web panel's worker rows (`web.panel`).

use super::*;

/// A check, the first in a hub run, a sweep and the panel's once-a-minute refresh.
const CHECKED: Duration = Duration::from_secs(150);

/// A hub with the fake `ssh`, its ops room in the web inbox, and the worker `box` enrolled while
/// the hub is down: the hub has never reached it.
fn ops_hub() -> (TestHub, WorkerBox) {
    let hub = hub();
    let omp = hub.install_fake("omp");
    hub.write_config(&format!(
        "[hub]\nlanguage = \"ko\"\n[omp]\npath = \"{}\"\n{}",
        omp.display(),
        web::ops_destination("ops"),
    ));
    let w = WorkerBox::new(&hub, "box", 22);
    enrol(&hub, &w, "dev@box", &[]);
    (hub, w)
}

/// `box` in `worker list`.
fn listed(hub: &TestHub) -> Value {
    list(hub).into_iter().find(|w| w["name"] == "box").unwrap()
}

/// `box`'s row on the web panel.
fn panel_row(hub: &TestHub) -> Option<Value> {
    Web::new(hub).panel_worker("box")
}

/// The fake `ssh`'s connections to `box` so far.
fn connections(hub: &TestHub) -> usize {
    std::fs::read_to_string(hub.root.join("bin/ssh-data/log"))
        .unwrap_or_default()
        .lines()
        .filter(|l| *l == "dev@box:22")
        .count()
}

/// An idle worker the hub never reached is checked by itself: its versions, OS and figures reach
/// `worker list` and the panel, its connection is closed again, and no OMP session starts on it.
/// The owner's `worker doctor` reaches it once more.
#[test]
fn an_idle_worker_is_checked_and_shown_on_the_panel() {
    let (mut hub, w) = ops_hub();
    let enrolled = connections(&hub);
    hub.start();
    let version = env!("CARGO_PKG_VERSION");
    let checked = hub.until(CHECKED, || {
        let v = listed(&hub);
        v["checked_ms"].is_i64().then_some(v)
    });
    assert_eq!(checked["state"], "idle", "closed again: {checked}");
    assert_eq!(checked["version"], version, "{checked}");
    assert_eq!(checked["omp"], "omp/19.1.1", "{checked}");
    assert_eq!(checked["os"], std::env::consts::OS, "{checked}");
    assert!(checked["resources"]["disk_free_gb"].is_u64(), "{checked}");
    assert!(checked["seen_ms"].is_i64(), "{checked}");
    assert_eq!(connections(&hub), enrolled + 1);
    let row = hub.until(CHECKED, || {
        panel_row(&hub).filter(|r| r["checked_ms"].is_i64())
    });
    assert_eq!(row["status"], "reachable", "{row}");
    assert_eq!(row["status_text"], "쉬는 중 (연결 가능)", "{row}");
    assert_eq!(row["version"], version, "{row}");
    assert_eq!(
        (row["lanes"].as_u64(), row["max_lanes"].as_u64()),
        (Some(0), Some(1)),
        "{row}"
    );
    assert_eq!(row["lost"], 0, "{row}");
    assert!(
        row["load_percent"].is_u64(),
        "figures while idle and reachable: {row}"
    );
    assert!(row["disk_free_gb"].is_u64(), "{row}");
    assert_eq!(row["os"], std::env::consts::OS, "{row}");
    assert_eq!(row["omp"], "omp/19.1.1", "{row}");
    assert!(row["reason"].is_null(), "{row}");
    assert!(
        !w.root.join("bin/omp-data/launch").exists(),
        "a check starts no OMP session"
    );

    // The owner's details refresh checks it again once the last check is 30 s old.
    let web = Web::new(&hub);
    let check = |name: &str| web.call("web.worker.check", &json!({ "name": name }));
    std::thread::sleep(Duration::from_secs(31));
    assert_eq!(check("box").unwrap(), json!({ "started": true }));
    let again = hub.until(WAIT, || {
        let v = listed(&hub);
        (v["checked_ms"].as_i64() > checked["checked_ms"].as_i64()).then_some(v)
    });
    assert_eq!(again["state"], "idle", "closed again: {again}");
    assert_eq!(connections(&hub), enrolled + 2);
    hub.until(WAIT, || {
        panel_row(&hub).filter(|r| r["checked_ms"] == again["checked_ms"])
    });
    // A second refresh within the 30 s asks nothing more; an unknown worker is not found.
    assert_eq!(check("box").unwrap(), json!({ "started": false }));
    assert_eq!(connections(&hub), enrolled + 2);
    assert_eq!(check("nobody").unwrap_err()["code"], "not_found");

    // The owner's doctor is not throttled: it reaches the worker at once.
    let doctor = hub.cli(&["worker", "doctor", "box"]);
    assert!(doctor.status.success(), "{doctor:?}");
    assert_eq!(connections(&hub), enrolled + 3);
    assert!(
        !w.root.join("bin/omp-data/launch").exists(),
        "neither a check nor a doctor starts an OMP session"
    );
    assert!(hub.stop().success());
}

/// A worker whose check fails is offline, with the reason, on the panel too; the event comes once.
#[test]
fn a_failed_check_shows_the_worker_offline() {
    let (mut hub, _w) = ops_hub();
    hub.fixture("ssh", "down", Some(""));
    hub.start();
    let failed = hub.until(CHECKED, || {
        let v = listed(&hub);
        v["checked_ms"].is_i64().then_some(v)
    });
    assert_eq!(failed["state"], "offline", "{failed}");
    assert!(
        failed["reason"]
            .as_str()
            .unwrap()
            .contains("connect to host box"),
        "{failed}"
    );
    let row = hub.until(CHECKED, || {
        panel_row(&hub).filter(|r| r["status"] == "offline")
    });
    assert_eq!(row["status_text"], "연결 끊김", "{row}");
    assert_eq!(
        (row["lanes"].as_u64(), row["max_lanes"].as_u64()),
        (Some(0), Some(1)),
        "{row}"
    );
    assert!(
        row["load_percent"].is_null(),
        "no figures while offline: {row}"
    );
    assert!(
        row["reason"]
            .as_str()
            .is_some_and(|r| r.contains("connect to host box")),
        "{row}"
    );
    // The event is recorded after the state the panel shows: wait for it, then count.
    let kinds = hub.until(WAIT, || {
        let kinds = hub.event_kinds();
        kinds.iter().any(|k| k == "worker.offline").then_some(kinds)
    });
    let offline = kinds.iter().filter(|k| *k == "worker.offline").count();
    assert_eq!(offline, 1, "{kinds:?}");
    assert!(hub.stop().success());
}

/// A lane's connection is never checked over a new one nor closed: the check asks `status` over
/// it, and the lane runs on.
#[test]
fn a_check_reuses_a_lanes_connection() {
    let (mut hub, repo) = lane_hub("");
    let w = WorkerBox::new(&hub, "box", 22);
    enrol(&hub, &w, "dev@box", &[]);
    let config = std::fs::read_to_string(hub.config_path()).unwrap();
    hub.write_config(&config.replace("[workers.box]\n", "[workers.box]\ncheck = \"1m\"\n"));
    start(&mut hub);
    let open = json!({
        "key": "held", "title": "Held", "brief": "Work.",
        "checks": [{ "kind": "command", "argv": ["true"] }],
        "cwd": repo, "worker": "box",
    });
    assert_eq!(lane(&hub, "open", &open).unwrap()["outcome"], "started");
    let tries = connections(&hub);
    let checked = hub.until(CHECKED, || {
        let v = listed(&hub);
        v["checked_ms"].is_i64().then_some(v)
    });
    assert_eq!(checked["state"], "online", "{checked}");
    assert_eq!(checked["lanes"], 1, "{checked}");
    assert!(checked["resources"]["load"].is_u64(), "{checked}");
    assert_eq!(connections(&hub), tries);
    let rec = record(&hub, "held");
    assert_eq!(rec["live"], true, "{rec}");
    assert!(rec["lost"].is_null(), "{rec}");
    hub.stop();
}

/// The owner's case: the connection a `worker doctor` left open ends while nothing runs on it, as
/// when a second `worker add` starts a new `serve` of this hub, which ends the older one with TERM.
/// The worker stays idle, with no `worker.offline` event, and its check, due at once, reaches it
/// again and closes that connection.
#[test]
fn an_idle_connection_that_ends_leaves_the_worker_idle() {
    let mut hub = hub();
    let w = WorkerBox::new(&hub, "box", 22);
    let hub_id = enrol(&hub, &w, "dev@box", &[]);
    hub.start();
    let doctor = hub.cli(&["worker", "doctor", "box"]);
    assert!(doctor.status.success(), "{doctor:?}");
    assert_eq!(listed(&hub)["state"], "online");
    // Past the 10 s that make a connection idle, its `serve` ends.
    std::thread::sleep(Duration::from_secs(11));
    let tries = connections(&hub);
    let ended = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let pid = w.serve_pid(&hub_id).unwrap();
    let term = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .unwrap();
    assert!(term.success());
    let after_end = hub.until(WAIT, || {
        let v = listed(&hub);
        (v["state"] != "online").then_some(v)
    });
    assert_eq!(after_end["state"], "idle", "{after_end}");
    assert!(after_end["reason"].is_null(), "{after_end}");
    let checked = hub.until(CHECKED, || {
        let v = listed(&hub);
        v["checked_ms"]
            .as_u64()
            .is_some_and(|at| u128::from(at) > ended)
            .then_some(v)
    });
    assert_eq!(checked["state"], "idle", "closed again: {checked}");
    assert!(checked["resources"]["load"].is_u64(), "{checked}");
    assert_eq!(connections(&hub), tries + 1);
    let kinds = hub.event_kinds();
    assert!(!kinds.iter().any(|k| k == "worker.offline"), "{kinds:?}");
    assert!(hub.stop().success());
}
