//! `cataly setup` and `cataly config migrate` end to end, offline: a fake OMP, a fake `gh` and a
//! fake service manager in a temporary home with `umask 0002`, and no network anywhere. The first
//! run at a terminal from a cold start (no config file), a second run that changes nothing, the
//! scripted `--yes` path, a remembered `--service off`, a Telegram-only config, and a config
//! written for Discord: refused by setup and the hub, previewed by `config migrate`, applied only
//! with the preview's digest, its original kept and never overwritten.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use support::{Step, TestHub};

const MODEL: &str = "anthropic/claude-opus-5-5";
const RUN: Duration = Duration::from_secs(60);
/// A token-shaped value in a legacy config's token file: it must never be shown.
const LEGACY_TOKEN: &str = "legacy-discord-token-not-real";

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// A cold home: no config file, the config folder left open to the group by an earlier run
/// under `umask 0002`, and fake `omp`, `gh`, `systemctl` and `launchctl` first on PATH. With
/// `installed`, Cataly looks installed from a release (the service needs that).
fn sandbox(installed: bool) -> TestHub {
    let mut hub = TestHub::new("");
    let config_dir = config_dir(&hub);
    std::fs::remove_dir_all(&config_dir).unwrap();
    std::fs::create_dir(&config_dir).unwrap();
    std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o775)).unwrap();
    hub.install_fake("omp");
    hub.install_fake("gh");
    hub.fixture(
        "omp",
        "model-roles.json",
        Some(
            &json!({ "key": "modelRoles", "value": { "default": format!("{MODEL}:high") } })
                .to_string(),
        ),
    );
    hub.fixture(
        "gh",
        "user.json",
        Some(&json!({ "login": "owner", "name": "Owner", "id": 7 }).to_string()),
    );
    for manager in ["systemctl", "launchctl"] {
        let path = hub.root.join("bin").join(manager);
        std::fs::write(
            &path,
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$(dirname \"$0\")/manager.log\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    if installed {
        let root = hub.root.join("home/.local/share/cataly-web");
        std::fs::create_dir_all(root.join("versions/0.1.0")).unwrap();
        std::os::unix::fs::symlink("versions/0.1.0", root.join("current")).unwrap();
    }
    let mut path = std::ffi::OsString::from(hub.root.join("bin"));
    path.push(":");
    path.push(support::path_without_omp());
    hub.env.push(("PATH".into(), path.into()));
    hub
}

fn config_dir(hub: &TestHub) -> PathBuf {
    hub.root.join("config/cataly")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Replaces the config file with `text` as it is (no test admission job appended).
fn write_exact(hub: &TestHub, text: &str) {
    let path = hub.config_path();
    let _ = std::fs::remove_file(&path);
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// The service definition and the manager's log.
fn service(hub: &TestHub) -> (String, String) {
    let unit = if cfg!(target_os = "macos") {
        hub.root
            .join("home/Library/LaunchAgents/dev.cataly.web.plist")
    } else {
        hub.root.join("config/systemd/user/cataly-web.service")
    };
    (read(&unit), read(&hub.root.join("bin/manager.log")))
}

/// Runs the CLI with `args` under `umask 0002`: success, stdout parsed as JSON (null when it is
/// not), stdout and stderr. The legacy token never shows on either.
fn run(hub: &TestHub, args: &[&str]) -> (bool, Value, String, String) {
    let out = hub.umask_command("0002", args).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        !stdout.contains(LEGACY_TOKEN) && !stderr.contains(LEGACY_TOKEN),
        "a token leaked"
    );
    let report = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    (out.status.success(), report, stdout, stderr)
}

/// `cataly setup --json` with `args`: success, the report, stderr.
fn json_run(hub: &TestHub, args: &[&str]) -> (bool, Value, String) {
    let mut all = vec!["setup", "--json"];
    all.extend_from_slice(args);
    let (ok, report, _, stderr) = run(hub, &all);
    (ok, report, stderr)
}

fn item<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["summary"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["item"] == name)
        .unwrap_or_else(|| panic!("no {name} in {report}"))
}

fn check_ok(hub: &TestHub) {
    let check = hub.cli(&["config", "check"]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
}

#[test]
fn a_cold_first_run_at_a_terminal_then_a_second_run_changes_nothing() {
    let hub = sandbox(true);
    assert!(!hub.config_path().exists(), "a cold start has no config");
    let steps: Vec<Step<'_>> = vec![(
        "Apply these changes? [Y/n]",
        Box::new(|| Some("y\n".into())),
    )];
    let (code, shown) = hub.pty(&["setup"], steps, RUN);
    assert_eq!(code, Some(0), "{shown}");
    for needle in [
        "web inbox room 'home'",
        "web inbox room 'ops' for job notices",
        "answered in the web inbox",
        "browser/computer use: on, each run needs your approval",
    ] {
        assert!(shown.contains(needle), "{needle}:\n{shown}");
    }
    for word in ["Discord", "Bot token", "invite"] {
        assert!(!shown.contains(word), "nothing asks for {word}:\n{shown}");
    }

    // Owner-only folders and files whatever the umask; the loose config folder was tightened.
    let dir = config_dir(&hub);
    for d in [dir.clone(), dir.join("secrets"), hub.state()] {
        assert_eq!(mode(&d), 0o700, "{d:?}");
    }
    for f in [hub.config_path(), dir.join("secrets/service.env")] {
        assert_eq!(mode(&f), 0o600, "{f:?}");
    }

    let text = read(&hub.config_path());
    for line in [
        "[destinations.cataly-ops]\nkind = \"web\"\nroom = \"ops\"".to_string(),
        "[web]\nremote_approvals = true".to_string(),
        format!("[lead]\nmodel = \"{MODEL}\""),
        "[jobs.health]\nkind = \"health\"\ndestinations = [\"cataly-ops\"]".to_string(),
        "[jobs.home]\nkind = \"backup\"".to_string(),
        format!("path = \"{}\"", hub.root.join("bin/omp").display()),
    ] {
        assert!(text.contains(&line), "{line} missing:\n{text}");
    }
    assert!(!text.contains("discord"), "{text}");
    check_ok(&hub);
    let (ok, check, _, stderr) = run(&hub, &["config", "check", "--json"]);
    assert!(ok, "{stderr}");
    assert_eq!(check["warnings"], json!([]), "{check}");

    // The home backup's private repository, its ignore list, and the service.
    let gh = read(&hub.root.join("bin/gh-data/calls.log"));
    assert!(
        gh.contains("repo create owner/cataly-home --private"),
        "{gh}"
    );
    let ignored = std::process::Command::new("git")
        .current_dir(hub.state())
        .args(["check-ignore", "cataly.db", "cataly.db-wal", "store/cataly.db"])
        .output()
        .unwrap();
    assert!(ignored.status.success(), "{ignored:?}");
    assert_eq!(String::from_utf8_lossy(&ignored.stdout), "cataly.db\ncataly.db-wal\n");
    let (unit, log) = service(&hub);
    assert!(unit.contains("cataly"), "{unit}");
    if cfg!(target_os = "macos") {
        assert!(log.contains("bootstrap"), "{log}");
    } else {
        assert!(log.contains("--user enable --now cataly-web.service"), "{log}");
    }

    // A second run shows what is set and changes nothing: no question, no write.
    let (code, shown) = hub.pty(&["setup"], Vec::new(), RUN);
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("nothing to change"), "{shown}");
    assert!(!shown.contains("Apply these changes"), "{shown}");
    assert_eq!(read(&hub.config_path()), text);
    assert_eq!(service(&hub).1, log);
}

#[test]
fn a_script_sets_up_with_yes_and_flags() {
    let hub = sandbox(false);
    let flags = [
        "--lead-model",
        "openai-codex/gpt-5",
        "--approvals",
        "off",
        "--backup",
        "off",
        "--service",
        "off",
    ];
    // Without --yes a script gets the report and nothing is written.
    let (ok, preview, stderr) = json_run(&hub, &flags);
    assert!(ok, "{stderr}");
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["action"], "create");
    assert_eq!(item(&preview, "ops")["change"], true);
    assert!(!hub.config_path().exists());

    // --expect guards a scripted edit of the file the preview saw.
    let mut apply = flags.to_vec();
    apply.extend(["--yes", "--expect", "0000"]);
    let (ok, _, stderr) = json_run(&hub, &apply);
    assert!(
        !ok && stderr.contains("changed since its preview"),
        "{stderr}"
    );
    let digest = preview["before"].as_str().unwrap().to_string();
    let mut apply = flags.to_vec();
    apply.extend(["--yes", "--expect", &digest]);
    let (ok, done, stderr) = json_run(&hub, &apply);
    assert!(ok, "{stderr}");
    assert_eq!(done["applied"], true);
    let text = read(&hub.config_path());
    for line in [
        "remote_approvals = false",
        "model = \"openai-codex/gpt-5\"",
        "kind = \"web\"",
    ] {
        assert!(text.contains(line), "{line} missing:\n{text}");
    }
    assert!(!text.contains("[jobs.home]"), "{text}");
    assert_eq!(service(&hub).0, "");
    check_ok(&hub);

    // Run again with the same flags: nothing changes.
    let (ok, again, stderr) = json_run(&hub, &flags);
    assert!(ok, "{stderr}");
    assert_eq!(again["action"], "keep", "{again}");
    assert!(
        again["summary"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["change"] == false),
        "{again}"
    );
}

#[test]
fn a_service_turned_off_stays_off() {
    let hub = sandbox(true);
    let (ok, _, stderr) = json_run(&hub, &["--yes", "--backup", "off", "--service", "off"]);
    assert!(ok, "{stderr}");
    assert!(read(&hub.config_path()).contains("service = false"));

    // A plain re-run keeps it off: no unit, no call to the service manager.
    let (ok, again, stderr) = json_run(&hub, &["--yes"]);
    assert!(ok, "{stderr}");
    let service_item = item(&again, "service");
    assert_eq!(service_item["change"], false, "{again}");
    assert!(
        service_item["value"]
            .as_str()
            .unwrap()
            .contains("you turned it off"),
        "{service_item}"
    );
    assert_eq!(service(&hub), (String::new(), String::new()));

    // `--service on` turns it on again; `service disable` removes it without recording an off.
    let (ok, _, stderr) = json_run(&hub, &["--yes", "--service", "on"]);
    assert!(ok, "{stderr}");
    assert!(service(&hub).0.contains("cataly"));
    assert!(read(&hub.config_path()).contains("service = true"));
    let off = hub.cli(&["service", "disable"]);
    assert!(off.status.success(), "{off:?}");
    assert_eq!(service(&hub).0, "");
    assert!(read(&hub.config_path()).contains("service = true"));
}

/// A configured `cataly-ops` destination of another kind is kept, and the home stays Telegram's
/// for a config with a Telegram owner.
#[test]
fn telegram_configs_keep_their_home_and_destinations() {
    let hub = sandbox(false);
    let own = "# mine\n[telegram]\nowner = 7\n\n[destinations.cataly-ops]\nkind = \"telegram\"\nchat = -100\n";
    write_exact(&hub, own);
    let (ok, done, stderr) = json_run(&hub, &["--yes", "--backup", "off", "--service", "off"]);
    assert!(ok, "{stderr}");
    assert_eq!(item(&done, "ops")["change"], false, "{done}");
    assert!(
        item(&done, "home")["value"]
            .as_str()
            .unwrap()
            .starts_with("Telegram"),
        "{done}"
    );
    let text = read(&hub.config_path());
    assert!(text.starts_with(own), "{text}");
    assert!(!text.contains("kind = \"web\""), "{text}");
    check_ok(&hub);
}

/// The owner's 0.2.6 Discord config, with a token file next to it, in the owner-only folders an
/// earlier setup left.
fn legacy(hub: &TestHub) -> String {
    std::fs::set_permissions(config_dir(hub), std::fs::Permissions::from_mode(0o700)).unwrap();
    let secrets = config_dir(hub).join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o700)).unwrap();
    let token = secrets.join("discord-token");
    std::fs::write(&token, LEGACY_TOKEN).unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let text = include_str!("support/config-0.2.6.toml").to_string();
    write_exact(hub, &text);
    text
}

/// The hub and setup refuse a config written for Discord, change nothing and name the way out.
#[test]
fn a_discord_config_is_refused_until_it_is_migrated() {
    let hub = sandbox(false);
    let text = legacy(&hub);
    let (ok, _, _, stderr) = run(&hub, &["setup", "--yes", "--backup", "off"]);
    assert!(!ok);
    assert!(
        stderr.contains("written for Discord") && stderr.contains("cataly config migrate"),
        "{stderr}"
    );
    let (ok, _, _, stderr) = run(&hub, &["hub"]);
    assert!(!ok);
    assert!(stderr.contains("cataly config migrate"), "{stderr}");
    let (ok, check, _, _) = run(&hub, &["config", "check", "--json"]);
    assert!(!ok);
    assert_eq!(check["valid"], false, "{check}");
    assert_eq!(read(&hub.config_path()), text, "nothing was written");
    assert!(!hub.state().join("cataly.db").exists(), "the hub opened no store");
}

#[test]
fn config_migrate_previews_then_applies_with_the_digest_and_keeps_the_original() {
    let hub = sandbox(false);
    let text = legacy(&hub);
    let backup = PathBuf::from(format!("{}.pre-web", hub.config_path().display()));

    // The preview writes nothing and names settings and digests, never the file's values.
    let (ok, preview, raw, stderr) = run(&hub, &["config", "migrate", "--json"]);
    assert!(ok, "{stderr}");
    assert_eq!(
        (&preview["needed"], &preview["applied"]),
        (&json!(true), &json!(false))
    );
    assert_eq!(read(&hub.config_path()), text);
    assert!(!backup.exists());
    assert!(preview.get("text").is_none(), "{preview}");
    for value in [
        "1500000000000000001",
        "900000000000000002",
        "1500000000000000006",
        "/home/owner/.omp/agent/openai-api-key",
        "search-console-mail",
    ] {
        assert!(!raw.contains(value), "{value} shown:\n{raw}");
    }
    let changes = preview["changes"].as_array().unwrap();
    let action = |setting: &str| {
        changes
            .iter()
            .find(|c| c["setting"] == setting)
            .map(|c| c["action"].as_str().unwrap().to_string())
    };
    assert_eq!(action("discord.guild").as_deref(), Some("remove"));
    assert_eq!(action("discord.remote_approvals").as_deref(), Some("move"));
    assert_eq!(action("voice.voice_channel").as_deref(), Some("remove"));
    assert_eq!(action("destinations.cataly-ops.room").as_deref(), Some("set"));
    let notes = preview["notes"].to_string();
    assert!(notes.contains("no longer read"), "{notes}");
    let (ok, _, plain, _) = run(&hub, &["config", "migrate"]);
    assert!(ok && plain.contains("Nothing changed"), "{plain}");
    assert!(!plain.contains("1500000000000000001"), "{plain}");

    // --write needs the digest, and a stale one is refused.
    let (ok, _, _, stderr) = run(&hub, &["config", "migrate", "--write"]);
    assert!(!ok && stderr.contains("--expect"), "{stderr}");
    let (ok, _, _, stderr) = run(&hub, &["config", "migrate", "--write", "--expect", "0000"]);
    assert!(!ok && stderr.contains("changed since its preview"), "{stderr}");
    assert_eq!(read(&hub.config_path()), text);
    assert!(!backup.exists());

    // Applied: the result loads, the original is kept owner-only, the token file is untouched.
    let digest = preview["before"].as_str().unwrap();
    let (ok, done, _, stderr) =
        run(&hub, &["config", "migrate", "--write", "--expect", digest, "--json"]);
    assert!(ok, "{stderr}");
    assert_eq!(done["applied"], true);
    assert_eq!(done["after"], preview["after"], "the previewed result was written");
    let migrated = read(&hub.config_path());
    assert!(!migrated.contains("discord"), "{migrated}");
    for line in [
        "[web]\nremote_approvals = true",
        "[destinations.cataly-ops]\nkind = \"web\"\nroom = \"ops\"",
        "speech_model = \"gpt-live-1\"",
        "[jobs.pressure]",
    ] {
        assert!(migrated.contains(line), "{line} missing:\n{migrated}");
    }
    assert!(
        !migrated.contains("voice_channel") && !migrated.contains("text_channel"),
        "{migrated}"
    );
    assert_eq!(mode(&hub.config_path()), 0o600);
    assert_eq!(read(&backup), text);
    assert_eq!(mode(&backup), 0o600);
    assert_eq!(
        read(&config_dir(&hub).join("secrets/discord-token")),
        LEGACY_TOKEN
    );
    let (ok, check, _, stderr) = run(&hub, &["config", "check", "--json"]);
    assert!(ok, "{stderr}");
    assert_eq!(check["jobs"], 6, "{check}");

    // Again: nothing to migrate, nothing written.
    let (ok, again, _, _) = run(&hub, &["config", "migrate", "--json"]);
    assert!(ok);
    assert_eq!(again["needed"], false, "{again}");

    // An earlier original is never replaced: a second legacy file is refused while it is there.
    write_exact(&hub, &text);
    let (_, preview, _, _) = run(&hub, &["config", "migrate", "--json"]);
    let digest = preview["before"].as_str().unwrap();
    let (ok, _, _, stderr) = run(&hub, &["config", "migrate", "--write", "--expect", digest]);
    assert!(!ok && stderr.contains("already exists"), "{stderr}");
    assert_eq!(read(&hub.config_path()), text);
    assert_eq!(read(&backup), text);
}

/// Values that disagree are never guessed: the migration refuses and writes nothing.
#[test]
fn an_ambiguous_discord_config_is_not_migrated() {
    let hub = sandbox(false);
    let text = "[discord]\nowner = \"9\"\nchannels = [\"3\"]\nremote_approvals = true\n\n[web]\nremote_approvals = false\n";
    write_exact(&hub, text);
    let (ok, _, _, stderr) = run(&hub, &["config", "migrate"]);
    assert!(!ok && stderr.contains("differ"), "{stderr}");
    assert_eq!(read(&hub.config_path()), text);
}
