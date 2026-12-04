//! Coordination acceptance checks through the real hub with fake OMP and `gh`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::TestHub;

const WAIT: Duration = Duration::from_secs(40);
const HEAD: &str = "1111111111111111111111111111111111111111";

/// A hub with the fake OMP, the fake `gh` on PATH and lane settings; `extra` adds config lines.
fn coord_hub(extra: &str) -> (TestHub, PathBuf) {
    let mut hub = TestHub::new("");
    let omp = hub.install_fake("omp");
    hub.install_fake("gh");
    for f in ["rpc", "turns"] {
        hub.fixture("omp", f, Some(""));
    }
    let bin = hub.root.join("bin");
    let mut path = bin.into_os_string();
    path.push(":");
    path.push(support::path_without_omp());
    hub.env.push(("PATH".into(), PathBuf::from(path)));
    let work = hub.root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    hub.write_config(&format!(
        "[omp]\npath = \"{}\"\n[lanes]\nmodel = \"fake/primary\"\ncwd = \"{}\"\nobjection = \"2s\"\n{extra}",
        omp.display(),
        work.display()
    ));
    (hub, work)
}

fn start(hub: &mut TestHub) -> Instant {
    let at = Instant::now();
    hub.start();
    hub.until(WAIT, || {
        hub.json(&["status", "--json"])["omp"]
            .is_object()
            .then_some(())
    });
    at
}

fn lane(hub: &TestHub, op: &str, params: &Value) -> Result<Value, String> {
    let out = hub.cli(&["lane", op, "--json", "--params", &params.to_string()]);
    if out.status.success() {
        Ok(serde_json::from_slice(&out.stdout).unwrap())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

fn open_params(key: &str) -> Value {
    json!({
        "key": key,
        "title": format!("Work {key}"),
        "brief": "Do the work.",
        "checks": [{ "kind": "command", "argv": ["true"] }],
    })
}

fn record(hub: &TestHub, key: &str) -> Value {
    lane(hub, "list", &json!({ "all": true }))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["key"] == key)
        .cloned()
        .unwrap_or(Value::Null)
}

fn slot(hub: &TestHub, args: &[&str]) -> Child {
    let mut all = vec!["slot"];
    all.extend_from_slice(args);
    hub.command(&all)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn order(file: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Check 1: priority then arrival, the exit status passes through, the slot stays held until both
/// client and command exited, and nothing is granted for 5 s after the hub starts.
#[test]
fn slots_order_hold_and_restart_grace() {
    let (mut hub, work) = coord_hub("[coord.slots]\nload = 10000\n");
    let file = work.join("order");
    let started = start(&mut hub);
    let log = |tag: &str, tail: &str| format!("echo {tag} >> {}; {tail}", file.display());
    let first = format!("echo A >> {f}; sleep 2; echo A2 >> {f}", f = file.display());
    let mut a = slot(&hub, &["build", "--", "sh", "-c", &first]);
    hub.until(WAIT, || order(&file).first().cloned().filter(|l| l == "A"));
    assert!(
        started.elapsed() >= Duration::from_millis(4500),
        "granted inside the grace"
    );
    let mut b = slot(
        &hub,
        &[
            "build",
            "--priority",
            "5",
            "--",
            "sh",
            "-c",
            &log("B", "true"),
        ],
    );
    std::thread::sleep(Duration::from_millis(300));
    let mut c = slot(
        &hub,
        &[
            "build",
            "--priority",
            "2",
            "--",
            "sh",
            "-c",
            &log("C", "true"),
        ],
    );
    std::thread::sleep(Duration::from_millis(300));
    let mut d = slot(
        &hub,
        &[
            "build",
            "--priority",
            "2",
            "--",
            "sh",
            "-c",
            &log("D", "exit 7"),
        ],
    );
    std::thread::sleep(Duration::from_millis(300));
    let view = lane(&hub, "slots", &json!({})).unwrap();
    assert_eq!(
        view["slots"][0]["queue"].as_array().unwrap().len(),
        3,
        "{view}"
    );
    // Killing the client does not free the slot while its command runs.
    a.kill().unwrap();
    let _ = a.wait();
    assert!(b.wait().unwrap().success());
    assert!(c.wait().unwrap().success());
    assert_eq!(d.wait().unwrap().code(), Some(7));
    assert_eq!(order(&file), ["A", "A2", "C", "D", "B"]);
    let unknown = hub.cli(&["slot", "bad name", "--", "true"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(hub.stop().success());
}

/// Upgrading never drops dependencies from an already queued launch and runs it early.
#[test]
fn legacy_predecessor_launch_stays_held_and_can_be_cancelled() {
    let (mut hub, _) = coord_hub("");
    start(&mut hub);
    let mut input = open_params("old-queue");
    input["after"] = json!(["not-finished"]);
    assert!(lane(&hub, "open", &input).unwrap_err().contains("after"));
    input.as_object_mut().unwrap().remove("after");
    assert!(hub.stop().success());
    let db = rusqlite::Connection::open(hub.state().join("cataly.db")).unwrap();
    let doc = json!({
        "key": "old-queue", "input": input, "after": ["not-finished"], "priority": 5,
        "created_ms": 0, "expires_ms": i64::MAX, "state": "pending",
        "told": null, "note": null
    });
    db.execute(
        "INSERT INTO coord (kind,id,version,at_ms,doc) VALUES ('queued','old-queue',1,0,?1)",
        [doc.to_string()],
    )
    .unwrap();
    drop(db);
    start(&mut hub);
    let queued = lane(&hub, "queued", &json!({"key": "old-queue"})).unwrap();
    assert_eq!(queued["queued"][0]["ready"], false);
    assert!(
        queued["queued"][0]["held"]
            .as_str()
            .unwrap()
            .contains("predecessor launches were removed")
    );
    assert!(
        lane(&hub, "start", &json!({"key": "old-queue"}))
            .unwrap_err()
            .contains("predecessor launches were removed")
    );
    assert_eq!(record(&hub, "old-queue"), Value::Null);
    lane(&hub, "cancel", &json!({"key": "old-queue"})).unwrap();
    assert!(hub.stop().success());
}

/// Review, merge, event commands, the planner, work items, published files and learned rules are
/// gone: their ops are unknown, and their settings still pass `config check` with one warning each.
#[test]
fn removed_features_settings_are_accepted_and_ignored() {
    let (mut hub, _) = coord_hub(
        "[coord]\nboard = [\"discord:600000000000000101\"]\n\
         [coord.review]\ncommand = [\"/bin/echo\", \"VERDICT: approve\"]\n\
         [coord.events]\nfinished = [\"/bin/echo\", \"{key}\"]\n\
         [coord.planner]\nenabled = true\nmax_open = 2\nnotes_hour = 8\n\
         [[coord.publish]]\ndir = \"/srv/pub\"\nurl = \"https://x.test/p\"\n\
         [lanes.shell]\ndeny = [\"(\"]\nallow = 3\n",
    );
    let check = hub.cli(&["config", "check"]);
    assert!(check.status.success(), "{check:?}");
    let said = String::from_utf8_lossy(&check.stdout);
    for key in [
        "coord.review",
        "coord.events",
        "coord.planner.enabled",
        "coord.planner.max_open",
        "coord.publish",
        "coord.board",
        "lanes.shell",
    ] {
        assert_eq!(
            said.matches(&format!("warning: {key} belongs to a removed feature"))
                .count(),
            1,
            "{said}"
        );
    }
    assert!(!said.contains("notes_hour"), "{said}");
    start(&mut hub);
    for op in [
        "review",
        "merge",
        "item-add",
        "items",
        "plan",
        "plan-status",
        "publish",
        "files",
        "rule-add",
        "rule-retire",
        "rules",
    ] {
        let refused = lane(&hub, op, &json!({ "pr": "o/r#7" })).unwrap_err();
        assert!(refused.contains("unknown lane op"), "{refused}");
    }
    assert!(hub.stop().success());
}

/// Check 5: the profile check fails on a lost decision, a future date or a token-shaped string;
/// revert saves a backup.
#[test]
fn profile_check_and_revert() {
    let (mut hub, _) = coord_hub("");
    start(&mut hub);
    assert!(
        lane(&hub, "profile-check", &json!({})).is_err(),
        "off until created"
    );
    lane(&hub, "profile-create", &json!({})).unwrap();
    assert!(lane(&hub, "profile-create", &json!({})).is_err());
    let today = jiff_today(&hub);
    let notes = |decision: &str, topic_date: &str| {
        format!(
            "# Owner notes\n\n## Likes and working style\n\n## Current topics\n- ({topic_date}) the release\n\n\
             ## Standing decisions\n{decision}\n## Dislikes\n\n## Change log\n"
        )
    };
    let file = hub.state().join("profile.md");
    let dir = hub.state().join("files/profile");
    let write = |path: &std::path::Path, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
    };
    for d in [dir.parent().unwrap(), dir.as_path()] {
        std::fs::create_dir_all(d).unwrap();
        std::fs::set_permissions(d, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    }
    write(
        &dir.join(format!("{today}.md")),
        &notes(&format!("- ({today}) ship on Fridays\n"), &today),
    );
    write(
        &file,
        &notes(&format!("- ({today}) ship on Fridays\n"), &today),
    );
    assert_eq!(
        lane(&hub, "profile-check", &json!({})).unwrap(),
        "the check passes"
    );
    write(&file, &notes("", &today));
    assert!(
        lane(&hub, "profile-check", &json!({}))
            .unwrap_err()
            .contains("decision lost")
    );
    write(
        &file,
        &notes(&format!("- ({today}) ship on Fridays\n"), "2999-01-01"),
    );
    assert!(
        lane(&hub, "profile-check", &json!({}))
            .unwrap_err()
            .contains("future date")
    );
    let token = format!(
        "- ({today}) ship on Fridays\n- ({today}) key ghp_{}\n",
        "a1".repeat(18)
    );
    write(&file, &notes(&token, &today));
    assert!(
        lane(&hub, "profile-check", &json!({}))
            .unwrap_err()
            .contains("GitHub token")
    );
    let reverted = lane(&hub, "profile-revert", &json!({ "name": today })).unwrap();
    assert!(reverted.as_str().unwrap().contains("backup-"), "{reverted}");
    assert_eq!(
        lane(&hub, "profile-check", &json!({})).unwrap(),
        "the check passes"
    );
    let list = lane(&hub, "profile-list", &json!({})).unwrap();
    assert!(list.to_string().contains("backup-"), "{list}");
    assert!(hub.stop().success());
}

/// A legacy board receipt can still be reconciled without rewriting the saved panel body.
#[test]
fn board_found_reconciles_a_legacy_panel_receipt() {
    let (mut hub, _) = coord_hub("");
    start(&mut hub);
    assert!(hub.stop().success());
    let db = rusqlite::Connection::open(hub.state().join("cataly.db")).unwrap();
    let destination = "panel:600000000000000101";
    let doc = json!({
        "message": null, "state": "doubt", "body": "earlier panel", "at_ms": 1,
        "attempts": 1
    });
    db.execute(
        "INSERT INTO coord (kind,id,version,at_ms,doc) VALUES ('board',?1,1,1,?2)",
        [destination, &doc.to_string()],
    )
    .unwrap();
    start(&mut hub);
    let params = json!({"destination": destination, "message": "700000000000000001"});
    lane(&hub, "board-found", &params).unwrap();
    assert!(
        lane(&hub, "board-found", &params)
            .unwrap_err()
            .contains("not in doubt")
    );
    let saved: String = db
        .query_row(
            "SELECT doc FROM coord WHERE kind = 'board' AND id = ?1",
            [destination],
            |row| row.get(0),
        )
        .unwrap();
    let saved: Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(saved["message"], params["message"]);
    assert_eq!(saved["state"], Value::Null);
    assert_eq!(saved["attempts"], 1);
    assert_eq!(saved["body"], doc["body"]);
    assert!(hub.stop().success());
}

fn pr_policy_fixture(hub: &TestHub, suffix: &str, value: &Value) {
    hub.fixture(
        "gh",
        &format!("repos_o_r_pulls_7{suffix}.json"),
        Some(&value.to_string()),
    );
}

fn pr_policy_counts(hub: &TestHub, commits: usize, files: usize) {
    pr_policy_fixture(
        hub,
        "",
        &json!({ "head": { "sha": HEAD }, "body": "", "commits": commits, "changed_files": files }),
    );
}

fn pr_policy_hub(commits: usize, files: usize) -> (TestHub, Value) {
    let (mut hub, _) = coord_hub("[lanes.identities]\n\"o/r\" = \"owner@example.com\"\n");
    // The lane's empty working directory is not a checkout, even on hosts without git.
    let git = hub.root.join("bin/git");
    std::fs::write(&git, "#!/bin/sh\nexit 128\n").unwrap();
    std::fs::set_permissions(&git, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let commit = json!({ "commit": {
        "author": { "email": "owner@example.com" },
        "committer": { "email": "owner@example.com" },
        "message": "fix: handle the edge case"
    }, "parents": [{ "sha": HEAD }] });
    pr_policy_counts(&hub, commits, files);
    pr_policy_fixture(&hub, "_commits", &json!([commit]));
    pr_policy_fixture(&hub, "_files", &json!([{ "filename": "README.md" }]));
    start(&mut hub);
    let mut params = open_params("policy");
    params["checks"] = json!([{ "kind": "pr_policy", "repo": "o/r", "number": 7 }]);
    lane(&hub, "open", &params).unwrap();
    hub.until(WAIT, || {
        (record(&hub, "policy")["state"] == "running").then_some(())
    });
    (hub, commit)
}

/// EVR req. 58: a bad author or committer on page two cannot hide behind the first 100 commits.
#[test]
fn pr_policy_checks_later_commits() {
    let (mut hub, commit) = pr_policy_hub(101, 1);
    pr_policy_fixture(&hub, "_commits", &json!(vec![commit.clone(); 100]));
    for who in ["author", "committer"] {
        let mut bad = commit.clone();
        bad["commit"][who]["email"] = json!("other@example.com");
        pr_policy_fixture(&hub, "_commits.page-2", &json!([bad]));
        let refused = lane(&hub, "close", &json!({ "key": "policy" })).unwrap_err();
        assert!(
            refused.contains("identity is not the configured one"),
            "{refused}"
        );
    }
    pr_policy_fixture(&hub, "_commits.page-2", &json!([commit]));
    lane(&hub, "close", &json!({ "key": "policy" })).unwrap();
    assert_eq!(record(&hub, "policy")["state"], "closed");
    assert!(hub.stop().success());
}

/// EVR req. 58: source and test files on later pages both participate in the policy decision.
#[test]
fn pr_policy_checks_later_files() {
    let (mut hub, _) = pr_policy_hub(1, 101);
    let docs: Vec<Value> = (0..100)
        .map(|n| json!({ "filename": format!("docs/{n}.md") }))
        .collect();
    pr_policy_fixture(&hub, "_files", &json!(docs));
    pr_policy_fixture(
        &hub,
        "_files.page-2",
        &json!([{ "filename": "src/fix.rs" }]),
    );
    let refused = lane(&hub, "close", &json!({ "key": "policy" })).unwrap_err();
    assert!(
        refused.contains("without a test or a no-test reason"),
        "{refused}"
    );
    pr_policy_counts(&hub, 1, 102);
    pr_policy_fixture(
        &hub,
        "_files.page-2",
        &json!([
            { "filename": "src/fix.rs" }, { "filename": "tests/fix.rs" }
        ]),
    );
    lane(&hub, "close", &json!({ "key": "policy" })).unwrap();
    assert_eq!(record(&hub, "policy")["state"], "closed");
    assert!(hub.stop().success());
}

/// Truncated/malformed lists fail closed; exactly 3000 files are allowed, but 3001 are not.
#[test]
fn pr_policy_requires_complete_lists_and_enforces_file_limit() {
    let (mut hub, commit) = pr_policy_hub(1, 101);
    let docs: Vec<Value> = (0..100)
        .map(|n| json!({ "filename": format!("docs/{n}.md") }))
        .collect();
    pr_policy_fixture(&hub, "_files", &json!(docs));
    let close = || lane(&hub, "close", &json!({ "key": "policy" }));
    let refused = close().unwrap_err();
    assert!(
        refused.contains("incomplete files: read 100, expected 101"),
        "{refused}"
    );
    pr_policy_fixture(&hub, "_files.page-2", &json!({}));
    let refused = close().unwrap_err();
    assert!(refused.contains("not a list"), "{refused}");

    pr_policy_counts(&hub, 101, 100);
    pr_policy_fixture(&hub, "_commits", &json!(vec![commit; 100]));
    let refused = close().unwrap_err();
    assert!(
        refused.contains("incomplete commits: read 100, expected 101"),
        "{refused}"
    );
    pr_policy_fixture(&hub, "_commits.page-2", &json!({}));
    let refused = close().unwrap_err();
    assert!(refused.contains("not a list"), "{refused}");

    for missing in ["commits", "changed_files"] {
        let mut pull =
            json!({ "head": { "sha": HEAD }, "body": "", "commits": 100, "changed_files": 100 });
        pull.as_object_mut().unwrap().remove(missing);
        pr_policy_fixture(&hub, "", &pull);
        let refused = close().unwrap_err();
        assert!(
            refused.contains(&format!("missing or invalid PR {missing} count")),
            "{refused}"
        );
    }
    pr_policy_counts(&hub, 100, 3001);
    let refused = close().unwrap_err();
    assert!(refused.contains("more than 3000 files"), "{refused}");

    pr_policy_counts(&hub, 100, 3000);
    for page in 1..=30 {
        let mut files: Vec<Value> = (0..100)
            .map(|n| json!({ "filename": format!("docs/{page}-{n}.md") }))
            .collect();
        if page == 2 {
            files[0] = json!({ "filename": "src/fix.rs" });
        }
        if page == 30 {
            files[99] = json!({ "filename": "tests/fix.rs" });
        }
        let suffix = if page == 1 {
            "_files".into()
        } else {
            format!("_files.page-{page}")
        };
        pr_policy_fixture(&hub, &suffix, &json!(files));
    }
    hub.fixture("gh", "calls.log", Some(""));
    close().unwrap();
    let calls = std::fs::read_to_string(hub.root.join("bin/gh-data/calls.log")).unwrap();
    assert!(calls.contains("files?per_page=100&page=30"), "{calls}");
    assert!(!calls.contains("files?per_page=100&page=31"), "{calls}");
    assert!(!calls.contains("commits?per_page=100&page=2"), "{calls}");
    assert_eq!(record(&hub, "policy")["state"], "closed");
    assert!(hub.stop().success());
}

/// Today's local date as the hub sees it (the snapshot name).
fn jiff_today(hub: &TestHub) -> String {
    let out = hub.command(&["status", "--json"]).output().unwrap();
    assert!(out.status.success());
    let date = std::process::Command::new("date")
        .arg("+%Y-%m-%d")
        .output()
        .unwrap();
    String::from_utf8_lossy(&date.stdout).trim().to_string()
}
