//! A session picker must select OMP's actual model context, not just another web transcript.
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

use serde_json::{Value, json};

use super::{CASE, Sandbox, enabled, lead_hub, wait_lead};
use super::support::{TestHub, web::Web};

// Switching can gracefully stop one native process and start another. Ordinary web reads use a
// short deadline in TestHub; never resend a selection because a test client stopped waiting.
fn select(hub: &TestHub, method: &str, params: Value) -> Value {
    let mut socket = UnixStream::connect(hub.socket()).unwrap();
    socket.set_read_timeout(Some(CASE)).unwrap();
    writeln!(socket, "{}", json!({"v":1,"id":1,"method":method,"params":params})).unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert!(reply.get("err").is_none(), "{method}: {reply}");
    reply["ok"]["id"].clone()
}

#[test]
fn native_session_can_be_resumed_after_a_fresh_context_and_its_neighbor_deleted() {
    if !enabled() { return; }
    let sandbox = Sandbox::new("sidebar");
    let mut hub = lead_hub(&sandbox, "fake/primary", "autostart = false\n");
    // The imported journal was created in a different project with the same user's OMP profile.
    let lead_cwd = hub.root.join("home");
    hub.write_config(&super::lead_config("fake/primary", Some(&lead_cwd), "autostart = false\n"));
    // A shared profile needs the native XDG lease domain initialized before either OMP starts.
    std::fs::create_dir_all(hub.root.join("state/omp")).unwrap();
    // The catalog refuses state under a folder others can write, whatever the runner's umask.
    for dir in [hub.root.clone(), hub.root.join("state"), hub.root.join("state/omp"), sandbox.root.clone()] {
        std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    }
    let mut native = sandbox.omp_with(false, &[], &[
        ("HOME", hub.root.join("home")),
        ("XDG_STATE_HOME", hub.root.join("state")),
        ("XDG_CONFIG_HOME", hub.root.join("config")),
        ("XDG_RUNTIME_DIR", hub.root.join("run")),
    ]);
    let initial = "mint-orchid-native-only";
    let isolated = "silver-plum-fresh-only";
    let resumed = "copper-leaf-resumed-only";
    let turn = native.send(json!({"type":"prompt","message":initial}));
    assert_eq!(native.result_of(&turn)["status"], "completed");
    let native_state = native.state();
    let a = native_state["sessionId"].as_str().unwrap();
    let original = std::path::Path::new(native_state["sessionFile"].as_str().unwrap());
    // OMP's own layout: a group-writable sessions folder and project bucket in its 0700 agent folder.
    let bucket = original.parent().unwrap();
    for dir in [bucket, bucket.parent().unwrap()] {
        std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o775)).unwrap();
    }
    // The legacy lease folder is under HOME/.omp, which OMP made under this runner's umask.
    for dir in [hub.root.join("home"), hub.root.join("home/.omp")] {
        std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    }

    hub.start();
    let web = Web::new(&hub);
    web.ready(CASE);
    hub.until(CASE, || hub.json(&["status", "--json"])["omp"].is_object().then_some(()));
    let list = web.ok("web.sessions", &json!({}));
    assert!(list["sessions"].as_array().unwrap().iter().any(|s| s["id"] == a), "{list}");
    let history = web.ok("web.session.history", &json!({"id":a}));
    assert!(history["messages"].as_array().unwrap().iter().any(|m| m["role"] == "user" && m["text"] == initial));
    let held = web.call("web.session.remove", &json!({"id":a,"mode":"delete","confirm":a})).unwrap_err();
    assert!(held["message"].as_str().is_some_and(|s| s.contains("held")), "{held}");
    assert!(original.is_file(), "cannot delete a conversation owned by another OMP");
    native.close();

    let b = select(&hub, "web.session.create", json!({"expected":list["active"]}));
    let b = b.as_str().unwrap();
    assert_ne!(a, b);
    let live = wait_lead(&hub, |v| v["session"]["session_id"] == b && v["session"]["status"] == "idle");
    let fresh_file = std::path::PathBuf::from(live["session"]["session_file"].as_str().unwrap());
    assert!(fresh_file.is_file(), "an empty OMP conversation must be reopenable");
    assert_eq!(web.ok("web.session.history", &json!({"id":b}))["messages"], json!([]));
    let send = |id: &str, text: &str| {
        let room = format!("omp-{id}");
        let request = web.send(&room, text);
        assert_eq!(web.answer_to(&room, &request, CASE)["text"], "ok");
        wait_lead(&hub, |v| v["session"]["status"] == "idle" && v["waiting"] == 0 && v["sent"] == 0);
        sandbox.model.bodies().into_iter().rev().map(|b| b["messages"].to_string())
            .find(|messages| messages.contains(text)).expect("the loopback model saw the turn")
    };
    assert!(!send(b, isolated).contains(initial));
    assert_eq!(select(&hub, "web.session.open", json!({"id":a,"expected":b})), a);
    let messages = send(a, resumed);
    assert!(messages.contains(initial));
    assert!(!messages.contains(isolated));
    assert!(std::fs::read_to_string(original).unwrap().contains(resumed));
    let stale = web.call("web.send", &json!({"room":format!("omp-{b}"),"text":"stale","request_id":"stale-tab"}));
    assert!(stale.is_err());
    assert!(web.call("web.session.remove", &json!({"id":b,"mode":"delete","confirm":a})).is_err());
    assert!(fresh_file.is_file());
    web.ok("web.session.remove", &json!({"id":b,"mode":"hide"}));
    assert!(fresh_file.is_file());
    assert!(!web.ok("web.sessions", &json!({}))["sessions"].as_array().unwrap().iter().any(|s| s["id"] == b));
    web.ok("web.session.remove", &json!({"id":b,"mode":"delete","confirm":b}));
    assert!(!fresh_file.exists());
    assert!(original.is_file());
    assert!(hub.stop().success());
}
