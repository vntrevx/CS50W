//! The voice step of `cataly setup`, offline: `--voice on` needs an owner-only key file, then fills
//! every `[voice]` key with the starting models, prices and caps and names no Discord channel;
//! the cap flags need voice on; `--voice off` keeps the other keys.

#![cfg(feature = "voice")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

use std::os::unix::fs::PermissionsExt as _;

use serde_json::{Value, json};
use support::TestHub;

const BASE: [&str; 6] = ["--backup", "off", "--service", "off", "--approvals", "off"];

fn sandbox() -> TestHub {
    let mut hub = TestHub::new("");
    hub.install_fake("omp");
    hub.fixture(
        "omp",
        "model-roles.json",
        Some(
            &json!({ "key": "modelRoles", "value": { "default": "anthropic/claude-opus-5-5:high" } })
                .to_string(),
        ),
    );
    let mut path = std::ffi::OsString::from(hub.root.join("bin"));
    path.push(":");
    path.push(support::path_without_omp());
    hub.env.push(("PATH".into(), path.into()));
    hub
}

/// `cataly setup --json --yes` with the base flags and `args`: success, the report, stderr.
fn setup(hub: &TestHub, args: &[&str]) -> (bool, Value, String) {
    let mut all = vec!["setup", "--json", "--yes"];
    all.extend_from_slice(&BASE);
    all.extend_from_slice(args);
    let out = hub.umask_command("0077", &all).output().unwrap();
    let report = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    (
        out.status.success(),
        report,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn voice_table(hub: &TestHub) -> toml::Table {
    let text = std::fs::read_to_string(hub.config_path()).unwrap();
    toml::from_str::<toml::Table>(&text).unwrap()["voice"]
        .as_table()
        .cloned()
        .unwrap()
}

#[test]
fn voice_on_needs_a_key_then_fills_browser_settings() {
    let hub = sandbox();
    let (ok, _, stderr) = setup(&hub, &["--voice", "on"]);
    assert!(!ok && stderr.contains("no voice key"), "{stderr}");
    assert!(!hub.config_path().exists(), "nothing written without a key");

    let key = hub.root.join("config/cataly/secrets/voice-key");
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, "sk-test").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
    let (ok, _, stderr) = setup(&hub, &["--voice", "on"]);
    assert!(!ok && stderr.contains("open to others"), "{stderr}");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();

    let (ok, report, stderr) = setup(&hub, &["--voice", "on", "--voice-daily-minutes", "12"]);
    assert!(ok, "{stderr}");
    let line = report["summary"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["item"] == "voice")
        .unwrap()["value"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(line.contains("web workspace"), "{line}");
    let v = voice_table(&hub);
    assert_eq!(v["enabled"].as_bool(), Some(true));
    assert_eq!(v["daily_minutes"].as_integer(), Some(12));
    assert_eq!(v["key_file"].as_str(), Some(key.to_str().unwrap()));
    for k in [
        "speech_model",
        "backend_model",
        "summary_model",
        "voice",
        "zone",
    ] {
        assert!(v.contains_key(k), "{k} missing: {v:?}");
    }
    for gone in ["voice_channel", "text_channel"] {
        assert!(!v.contains_key(gone), "{gone} written: {v:?}");
    }
    let check = hub.cli(&["config", "check"]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );

    let (ok, _, stderr) = setup(&hub, &["--voice", "off"]);
    assert!(ok, "{stderr}");
    let v = voice_table(&hub);
    assert_eq!(v["enabled"].as_bool(), Some(false));
    assert_eq!(
        v["daily_minutes"].as_integer(),
        Some(12),
        "off keeps the rest"
    );
}

#[test]
fn a_cap_flag_needs_voice_on() {
    let hub = sandbox();
    let (ok, _, stderr) = setup(&hub, &["--voice-cap-usd", "2"]);
    assert!(
        !ok && stderr.contains("voice is off; add --voice on"),
        "{stderr}"
    );
}
