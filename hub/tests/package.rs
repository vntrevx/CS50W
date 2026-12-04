//! npm and Bun installs of Cataly Web from its own verified package files: a binary that runs from
//! a package folder links its extension, writes a user service that runs it from that folder, and
//! `cataly update` verifies the next release's package file against the signed `SHA256SUMS`, then
//! has a fake npm or Bun install that local file, with the ordered hub stop and restart. No
//! registry name is ever installed. Everything runs in a temporary home and package prefix.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use support::github::FakeGithub;
use support::release::{
    SEED, V1, bump, hub_version, release, sign_folder, stop_hub, target, text, trust_test_key,
    variant, with_env,
};
use support::{BIN, TestHub, path_without_omp};

fn executable(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A release folder of `version` that also carries its package file (any bytes: the fake package
/// manager reads only its name), signed.
fn package_release(dir: &Path, binary: &Path, version: &str) -> PathBuf {
    let dir = release(dir, binary, version);
    std::fs::write(
        dir.join(format!("cataly-web-{}-{version}.tgz", target())),
        format!("package {version}"),
    )
    .unwrap();
    sign_folder(&dir, SEED);
    dir
}

/// The sandbox's PATH with the fake tools in `<root>/bin` first.
fn fake_path(hub: &TestHub) -> PathBuf {
    let mut path = std::ffi::OsString::from(hub.root.join("bin"));
    path.push(":");
    path.push(path_without_omp());
    PathBuf::from(path)
}

/// This build of Cataly Web in a package folder, with its extension, as npm or Bun leaves it.
fn place_package(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let binary = dir.join("cataly");
    std::fs::copy(BIN, &binary).unwrap();
    let ext = Command::new(BIN).arg("extension").output().unwrap();
    std::fs::write(dir.join("cataly.ts"), ext.stdout).unwrap();
    binary
}

/// A fake package manager at `<root>/bin/<name>`: it logs its arguments and its `BUN_INSTALL`,
/// refuses anything but `expect <file>` (the kept package file of a known version in the program
/// folder; never a registry name) and anything while `<root>/fail` exists, and otherwise puts the
/// build of that version into `dir`, as a global install of that file would.
fn fake_manager(hub: &TestHub, name: &str, expect: &str, dir: &Path, builds: &[(&str, &Path)]) {
    let cases = builds.iter().fold(String::new(), |mut s, (v, path)| {
        use std::fmt::Write as _;
        let _ = writeln!(
            s,
            "'{expect} '*'/cataly-web/packages/cataly-web-{}-{v}.tgz') src='{}' ;;",
            target(),
            path.display()
        );
        s
    });
    let script = format!(
        "#!/bin/sh\nroot='{root}'\ndir='{dir}'\n\
         echo \"$* BUN_INSTALL=${{BUN_INSTALL:-}}\" >> \"$root/{name}.log\"\n\
         if [ -e \"$root/fail\" ]; then echo 'disk full' >&2; exit 1; fi\n\
         case \"$*\" in\n{cases}*) echo \"unexpected: $*\" >&2; exit 9 ;;\nesac\n\
         cp \"$src\" \"$dir/cataly.part\" && mv \"$dir/cataly.part\" \"$dir/cataly\"\n\
         \"$dir/cataly\" extension > \"$dir/cataly.ts\"\n",
        root = hub.root.display(),
        dir = dir.display(),
    );
    executable(&hub.root.join("bin").join(name), &script);
}

/// The verified package file of `version` the update keeps in the program folder.
fn kept(hub: &TestHub, version: &str) -> PathBuf {
    hub.root.join(format!(
        "home/.local/share/cataly-web/packages/cataly-web-{}-{version}.tgz",
        target()
    ))
}

fn run_with(hub: &TestHub, program: &Path, args: &[&str]) -> Output {
    with_env(hub, program)
        .env("PATH", fake_path(hub))
        .args(args)
        .output()
        .unwrap()
}

fn extension_link(hub: &TestHub) -> PathBuf {
    hub.root.join("home/.omp/agent/extensions/cataly.ts")
}

/// A hub running from an npm package links its extension; `cataly update` verifies the release's
/// package file, stops the hub in order, has npm install that file into the same prefix, starts the
/// new binary from the same path and waits for it to answer with the new version.
#[test]
fn an_npm_install_updates_through_npm_and_restarts_the_hub() {
    let v2 = bump(V1, 1);
    let github = FakeGithub::start();
    let mut hub = TestHub::new(&format!(
        "[update]\napi_base = \"{}\"\ncheck = false\n",
        github.base()
    ));
    trust_test_key(&mut hub);
    let new = variant(&v2, false);
    github.publish(&format!("v{v2}"), package_release(&hub.root.join("r2"), &new, &v2));
    // The binary finds its package through its canonical path; macOS's `/tmp` is a symlink.
    let prefix = std::fs::canonicalize(&hub.root).unwrap().join("npm");
    let dir = prefix.join(format!(
        "lib/node_modules/@vntrevx/cataly-web-{}",
        target()
    ));
    let binary = place_package(&dir);
    let expect = format!(
        "install --global --prefix {} --offline --ignore-scripts --no-audit --no-fund",
        prefix.display()
    );
    fake_manager(
        &hub,
        "npm",
        &expect,
        &dir,
        &[(V1, Path::new(BIN)), (&v2, &new)],
    );

    let mut first = with_env(&hub, &binary)
        .env("PATH", fake_path(&hub))
        .arg("hub")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    hub.until(Duration::from_secs(30), || {
        (hub_version(&hub).as_deref() == Some(V1)).then_some(())
    });
    assert_eq!(
        std::fs::read_link(extension_link(&hub)).unwrap(),
        dir.join("cataly.ts"),
        "the hub linked its package's extension"
    );

    let out = run_with(&hub, &binary, &["update"]);
    assert!(out.status.success(), "{}", text(&out));
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains(&format!("cataly {V1} -> {v2}")), "{said}");
    assert!(
        said.contains(&format!(
            "npm(으)로 검증된 cataly-web {v2} 패키지 파일을 설치하는 중입니다."
        )),
        "{said}"
    );
    assert!(
        first.wait().unwrap().success(),
        "the old hub stopped in order"
    );
    assert_eq!(hub_version(&hub).as_deref(), Some(v2.as_str()));
    let log = std::fs::read_to_string(hub.root.join("npm.log")).unwrap();
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [format!("{expect} {} BUN_INSTALL=", kept(&hub, &v2).display())]
    );
    let out = run_with(&hub, &binary, &["version", "--json"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains(&v2));
    assert_eq!(
        std::fs::read_link(extension_link(&hub)).unwrap(),
        dir.join("cataly.ts"),
        "the link still holds, now to the new extension"
    );

    let out = run_with(&hub, &binary, &["update"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains(&format!("cataly {v2} 버전이 최신입니다")),
        "{}",
        text(&out)
    );
    stop_hub(&hub);
}

/// A Bun install: a failing `bun add` changes nothing; a working one installs the verified file
/// into the same `BUN_INSTALL`. Rollback is refused with the command to use, the service runs the binary from
/// the package folder, and uninstall removes the extension link and names `bun remove`.
#[test]
fn a_bun_install_updates_through_bun() {
    let v2 = bump(V1, 1);
    let github = FakeGithub::start();
    // In English: the npm case above speaks the default Korean.
    let mut hub = TestHub::new(&format!(
        "[hub]\nlanguage = \"en\"\n[update]\napi_base = \"{}\"\ncheck = false\n",
        github.base()
    ));
    trust_test_key(&mut hub);
    hub.install_fake("omp");
    // Both service managers are fakes: on macOS a real `launchctl` would start the hub.
    for manager in ["systemctl", "launchctl"] {
        executable(
            &hub.root.join("bin").join(manager),
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$(dirname \"$0\")/manager.log\"\n",
        );
    }
    let new = variant(&v2, false);
    github.publish(&format!("v{v2}"), package_release(&hub.root.join("r2"), &new, &v2));
    let home = std::fs::canonicalize(&hub.root).unwrap().join("bun");
    let dir = home.join(format!(
        "install/global/node_modules/@vntrevx/cataly-web-{}",
        target()
    ));
    let binary = place_package(&dir);
    fake_manager(&hub, "bun", "add --global --ignore-scripts", &dir, &[(&v2, &new)]);

    std::fs::write(hub.root.join("fail"), "").unwrap();
    let out = run_with(&hub, &binary, &["update"]);
    assert_eq!(out.status.code(), Some(6), "held: {}", text(&out));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        said.starts_with("cataly: held: ")
            && said.contains("disk full")
            && said.contains("nothing changed"),
        "{said}"
    );
    std::fs::remove_file(hub.root.join("fail")).unwrap();

    // A package file that does not match the signed list is never handed to bun.
    let tampered = hub.root.join("r2-tampered");
    let _ = std::fs::remove_dir_all(&tampered);
    std::fs::create_dir_all(&tampered).unwrap();
    for e in std::fs::read_dir(hub.root.join("r2")).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), tampered.join(e.file_name())).unwrap();
    }
    std::fs::write(
        tampered.join(format!("cataly-web-{}-{v2}.tgz", target())),
        "evil",
    )
    .unwrap();
    let calls = std::fs::read_to_string(hub.root.join("bun.log")).unwrap();
    let out = run_with(&hub, &binary, &["update", "--from", tampered.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(6), "{}", text(&out));
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not match"), "{}", text(&out));
    assert_eq!(std::fs::read_to_string(hub.root.join("bun.log")).unwrap(), calls);

    let out = run_with(&hub, &binary, &["update", "--no-restart"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains(&format!("cataly {V1} -> {v2}")),
        "{}",
        text(&out)
    );
    let log = std::fs::read_to_string(hub.root.join("bun.log")).unwrap();
    assert_eq!(
        log.lines().last().unwrap(),
        format!(
            "add --global --ignore-scripts {} BUN_INSTALL={}",
            kept(&hub, &v2).display(),
            home.display()
        )
    );
    let out = run_with(&hub, &binary, &["version", "--json"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains(&v2));

    let out = run_with(&hub, &binary, &["rollback"]);
    assert_eq!(out.status.code(), Some(6), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(&format!("bun add --global cataly-web-{}-<version>.tgz", target())),
        "{}",
        text(&out)
    );

    // The service Cataly Web created runs the package's binary, a path the next upgrade keeps.
    let root = hub.root.join("home/.local/share/cataly-web");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("service"), "").unwrap();
    let out = run_with(&hub, &binary, &["service", "refresh"]);
    assert!(out.status.success(), "{}", text(&out));
    if cfg!(target_os = "linux") {
        let unit =
            std::fs::read_to_string(hub.root.join("config/systemd/user/cataly-web.service")).unwrap();
        assert!(
            unit.contains(&format!("ExecStart={} hub\n", binary.display())),
            "{unit}"
        );
    } else {
        let agent = std::fs::read_to_string(
            hub.root
                .join("home/Library/LaunchAgents/dev.cataly.web.plist"),
        )
        .unwrap();
        assert!(
            agent.contains(&format!("<string>{}</string></array>", binary.display())),
            "{agent}"
        );
    }
    std::fs::remove_file(root.join("service")).unwrap();

    std::fs::create_dir_all(extension_link(&hub).parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(dir.join("cataly.ts"), extension_link(&hub)).unwrap();
    let out = run_with(&hub, &binary, &["uninstall"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains(&format!("bun remove --global @vntrevx/cataly-web-{}", target())),
        "{}",
        text(&out)
    );
    assert!(std::fs::symlink_metadata(extension_link(&hub)).is_err());
    assert!(binary.exists(), "the package manager's files are its own");
}
