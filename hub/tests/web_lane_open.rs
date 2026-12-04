//! Owner lane opening through real hub RPC, with no credentials, network or model provider.

#![allow(clippy::unwrap_used)]

mod support;

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};
use support::TestHub;
use support::web::{Web, thread_of};

const WAIT: Duration = Duration::from_secs(8);

fn setup() -> (TestHub, PathBuf) {
    let mut hub = TestHub::new("");
    let omp = hub.install_fake("omp");
    for feature in ["rpc", "turns"] {
        hub.fixture("omp", feature, Some(""));
    }
    let workspace = hub.root.join("workspace");
    let repo = hub.root.join("product");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&repo)
            .env_clear()
            .env("HOME", hub.root.join("home"))
            .env("PATH", support::path_without_omp())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&["init", "-q"]);
    std::fs::write(repo.join("base.txt"), "from the named repository").unwrap();
    git(&["add", "base.txt"]);
    git(&["commit", "-qm", "fixture base"]);
    hub.write_config(&format!(
        "[omp]\npath = {omp:?}\n[lanes]\nmodel = 'fake/primary'\ncwd = {workspace:?}\n\
         [lanes.repos]\nproduct = {repo:?}\n[lead]\nmodel = 'fake/primary'\ncwd = {workspace:?}\n",
    ));
    hub.start();
    hub.until(WAIT, || {
        (hub.json(&["lead", "status", "--json"])["phase"] == "live").then_some(())
    });
    (hub, repo)
}

fn request(room: &str, id: i64, path: &str) -> Value {
    json!({
        "room": room, "post": id, "request_id": "open-ticket", "key": "make-note",
        "title": "작업 기록", "task": "작업 결과를 새 파일로 남겨 주세요.",
        "repo": "product", "done": {"kind": "file", "path": path},
    })
}

fn detail(web: &Web<'_>) -> Value {
    web.ok(
        "web.lane.detail",
        &json!({"key":"make-note", "kind":"lane"}),
    )
}

#[test]
fn opening_an_exact_owner_post_persists_the_thread_and_worktree_without_replaying() {
    let (mut hub, repo) = setup();
    let web = Web::new(&hub);
    let source = web.send("design", "이 메시지에서 작업을 시작해 주세요.");
    let latest = web.send("design", "이 메시지는 다른 요청입니다.");
    let other = web.send("other", "다른 방의 유효한 원문입니다.");
    let open = request("design", source.id, "deliverable.txt");
    let receipt = web.ok("web.lane.open", &open);
    let thread_room = thread_of(source.id);
    let thread = format!("web:{thread_room}");
    assert_eq!(receipt["outcome"], "started");
    assert_eq!(receipt["thread"], thread.as_str());

    let lane = detail(&web);
    assert_eq!(lane["lane"]["target"]["source"], source.message.as_str());
    assert_eq!(lane["lane"]["target"]["thread"], thread.as_str());
    let cwd = Path::new(lane["cwd"].as_str().unwrap());
    assert_ne!(cwd, repo.as_path());
    assert_eq!(lane["worktrees"], json!([cwd]));
    assert_eq!(
        std::fs::read_to_string(cwd.join("base.txt")).unwrap(),
        "from the named repository"
    );
    assert_eq!(web.room(&thread_room).unwrap()["parent"], "design");
    assert!(web.room(&thread_of(latest.id)).is_none());

    assert!(hub.stop().success());
    hub.start();
    let web = Web::new(&hub);
    let repeat = web.ok("web.lane.open", &open);
    assert_eq!(repeat["repeat"], true);
    assert_eq!(repeat["thread"], thread.as_str());
    let mut crossed = request("other", other.id, "deliverable.txt");
    crossed["key"] = json!("wrong-delivery");
    assert_eq!(
        web.call("web.lane.open", &crossed).unwrap_err()["code"],
        "refused"
    );
    assert!(web.room(&thread_of(other.id)).is_none());
    assert_eq!(web.room(&thread_room).unwrap()["parent"], "design");
    let lanes = web.ok("web.lanes", &json!({}));
    let keys: Vec<_> = lanes["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|lane| &lane["target"]["key"])
        .collect();
    assert_eq!(keys, [&json!("make-note")]);
}

#[test]
fn wrong_room_and_nonowner_sources_cannot_create_a_lane_or_thread() {
    let (hub, _) = setup();
    let web = Web::new(&hub);
    let owner = web.send("design", "자료를 정리해 주세요.");
    let assistant = web.answer_to("design", &owner, WAIT);
    let assistant = assistant["id"].as_i64().unwrap();
    for (room, id) in [("other", owner.id), ("design", assistant)] {
        assert_eq!(
            web.call("web.lane.open", &request(room, id, "deliverable.txt"))
                .unwrap_err()["code"],
            "refused",
        );
        assert!(web.room(&thread_of(id)).is_none());
    }
    assert_eq!(web.ok("web.lanes", &json!({}))["lanes"], json!([]));
}

#[test]
fn completion_must_be_a_new_regular_file_in_the_named_checkout() {
    let (hub, _) = setup();
    let web = Web::new(&hub);
    let owner = web.send("design", "결과 파일이 준비되면 검수하겠습니다.");
    let tracked = request("design", owner.id, "base.txt");
    assert_eq!(
        web.call("web.lane.open", &tracked).unwrap_err()["code"],
        "refused"
    );
    assert!(web.room(&thread_of(owner.id)).is_none());
    let mut forbidden = request("design", owner.id, "../base.txt");
    assert_eq!(
        web.call("web.lane.open", &forbidden).unwrap_err()["code"],
        "bad_request"
    );
    forbidden["done"] = json!({"kind":"command", "argv":["true"]});
    assert_eq!(
        web.call("web.lane.open", &forbidden).unwrap_err()["code"],
        "bad_request"
    );

    web.ok(
        "web.lane.open",
        &request("design", owner.id, "deliverable.txt"),
    );
    let available = || {
        hub.until(WAIT, || {
            let lane = detail(&web);
            lane["lane"]["actions"]
                .as_array()
                .unwrap()
                .contains(&json!("check"))
                .then_some(lane)
        })
    };
    let lane = available();
    let cwd = Path::new(lane["cwd"].as_str().unwrap());
    let output = cwd.join("deliverable.txt");
    let outside = hub.root.join("outside.txt");
    std::fs::write(&outside, "not a lane artifact").unwrap();
    symlink(outside, &output).unwrap();
    let check = |lane: &Value| {
        web.ok(
            "web.lane.action",
            &json!({"target": lane["lane"]["target"], "action":"check"}),
        )
    };
    assert_eq!(check(&lane)["outcome"], "check_failed");
    assert_eq!(detail(&web)["checks"][0]["pass"], false);
    std::fs::remove_file(&output).unwrap();
    std::fs::write(&output, "the lane's output").unwrap();
    assert_eq!(check(&available())["outcome"], "check_passed");
    assert_eq!(detail(&web)["checks"][0]["pass"], true);
}
