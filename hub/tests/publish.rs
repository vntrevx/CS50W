//! The release script (hub/scripts/release.sh) against fixtures: Cataly Web signs its own releases
//! for github.com/vntrevx/CS50W under its own names, and nothing here names the original Cataly's
//! repository or npm packages. A throwaway ed25519 key in a temporary
//! `~/.config/cataly-web-release`, fake release binaries carrying the build stamp (the linux-x64 one
//! a tiny ELF that executes `tests/support/fake-cataly`), and a small browser-assets folder.
//! Checked: the folder is signed and the signature verifies, its private npm package installs
//! offline from the file, and a binary of the original Cataly, a wrong stamp or a key install.sh
//! does not hold are refused with nothing written. Nothing contacts GitHub or npm's registry; every
//! process runs with a temporary HOME.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use support::TempRoot;
use support::release::{copy_tree, sha256};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const V: &str = "9.9.9";

/// A minimal static x86-64 (or, with `machine` 0xb7, aarch64) ELF executable: it executes `script`
/// with its own arguments and environment (the kernel runs the script's `#!` interpreter), followed
/// by `stamp`, which it never reads.
fn elf(machine: u16, script: &Path, stamp: &str) -> Vec<u8> {
    const BASE: u64 = 0x40_0000;
    const CODE: u64 = 64 + 56;
    // mov rdi, [rsp] (argc); lea rsi, [rsp + 8] (argv); lea rdx, [rsi + rdi * 8 + 8] (envp)
    let mut code = vec![
        0x48, 0x8b, 0x3c, 0x24, 0x48, 0x8d, 0x74, 0x24, 0x08, 0x48, 0x8d, 0x54, 0xfe, 0x08,
    ];
    // lea rdi, [rip + path]; mov eax, 59 (execve); syscall; mov edi, 127; mov eax, 60 (exit); syscall
    let tail = [
        0xb8, 0x3b, 0, 0, 0, 0x0f, 0x05, 0xbf, 0x7f, 0, 0, 0, 0xb8, 0x3c, 0, 0, 0, 0x0f, 0x05,
    ];
    code.extend([0x48, 0x8d, 0x3d]);
    code.extend(i32::try_from(tail.len()).unwrap().to_le_bytes());
    code.extend(tail);
    code.extend(script.as_os_str().as_encoded_bytes());
    code.push(0);
    code.extend(stamp.as_bytes());
    let size = CODE + code.len() as u64;
    let mut out = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
    out.extend(2u16.to_le_bytes()); // executable
    out.extend(machine.to_le_bytes());
    out.extend(1u32.to_le_bytes());
    out.extend((BASE + CODE).to_le_bytes()); // entry
    out.extend(64u64.to_le_bytes()); // program headers
    out.extend(0u64.to_le_bytes()); // no section headers
    out.extend(0u32.to_le_bytes());
    for half in [64u16, 56, 1, 0, 0, 0] {
        out.extend(half.to_le_bytes());
    }
    out.extend(1u32.to_le_bytes()); // PT_LOAD
    out.extend(5u32.to_le_bytes()); // read, execute
    for word in [0, BASE, BASE, size, size, 0x1000] {
        out.extend(word.to_le_bytes());
    }
    out.extend(code);
    out
}

/// A Mach-O 64-bit executable header for `cpu`, followed by `stamp`.
fn macho(cpu: u32, stamp: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for word in [0xfeed_facf, cpu, 3, 2, 0, 0, 0, 0] {
        out.extend(u32::to_le_bytes(word));
    }
    out.extend(stamp.as_bytes());
    out
}

fn sh(script: &str, dir: &Path) -> String {
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{script}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn write_mode(path: &Path, bytes: &[u8], mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A checkout of the repository with the hub's release scripts, npm template, notices and an
/// install.sh holding a throwaway key, whose pair is in `home/.config/cataly-web-release`: the
/// repository's hub folder, the key and the commit.
fn checkout(root: &Path, key_in_install: bool) -> (PathBuf, String, String) {
    let hub = root.join("repo/hub");
    for script in ["release.sh", "npm-pack.sh"] {
        let from = format!("{ROOT}/scripts/{script}");
        write_mode(
            &hub.join("scripts").join(script),
            &std::fs::read(from).unwrap(),
            0o755,
        );
    }
    copy_tree(&Path::new(ROOT).join("npm"), &hub.join("npm"));
    for file in ["LICENSE", "NOTICE"] {
        std::fs::copy(format!("{ROOT}/{file}"), hub.join(file)).unwrap();
    }
    std::fs::write(
        hub.join("Cargo.toml"),
        format!("[package]\nname = \"cataly\"\nversion = \"{V}\"\n"),
    )
    .unwrap();
    let keys = root.join("home/.config/cataly-web-release");
    std::fs::create_dir_all(&keys).unwrap();
    sh("openssl genpkey -algorithm ed25519 -out release.pem", &keys);
    let key = sh(
        "openssl pkey -in release.pem -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \\n'",
        &keys,
    );
    std::fs::write(keys.join("release.pub"), format!("{key}\n")).unwrap();
    let install = std::fs::read_to_string(format!("{ROOT}/install.sh")).unwrap();
    assert!(install.contains("REPO=\"vntrevx/CS50W\""), "install.sh reads the fork's releases");
    assert!(!install.contains("vntrevx/Cataly"), "install.sh never names the original's releases");
    let held = if key_in_install { key.clone() } else { "0".repeat(64) };
    let install = install.replacen("RELEASE_KEY=\"\"", &format!("RELEASE_KEY=\"{held}\""), 1);
    write_mode(&hub.join("install.sh"), install.as_bytes(), 0o755);
    sh(
        "git init -q && git add -A && git -c user.name=t -c user.email=t@t commit -q -m release",
        &root.join("repo"),
    );
    let commit = sh("git rev-parse HEAD", &root.join("repo"));
    (hub, key, commit)
}

/// The fake linux-x64 binary of `product` (`None`: the original Cataly, whose report names none)
/// with `stamp`, and its notices; returns the binary.
fn binary(root: &Path, product: Option<&str>, commit: &str, stamp: &str) -> PathBuf {
    let template = std::fs::read_to_string(format!("{ROOT}/tests/support/fake-cataly")).unwrap();
    let field = product.map_or_else(String::new, |p| format!("\"product\":\"{p}\","));
    let text = template
        .replace("@PRODUCT_FIELD@", &field)
        .replace("@PRODUCT@", product.unwrap_or("cataly"))
        .replace("@VERSION@", V)
        .replace("@COMMIT@", commit);
    let script = root.join("fakes/cataly");
    write_mode(&script, text.as_bytes(), 0o755);
    let dir = root.join("build");
    let _ = std::fs::remove_dir_all(&dir);
    let bin = dir.join("cataly-web");
    write_mode(&bin, &elf(0x3e, &script, stamp), 0o755);
    write_mode(
        &dir.join("THIRD-PARTY-NOTICES-linux-x64.txt"),
        b"Third-party software in Cataly Web (target x86_64-unknown-linux-gnu, features: none)\n",
        0o644,
    );
    bin
}

/// A browser-assets folder as scripts/build-web-release leaves it.
fn public(root: &Path) -> PathBuf {
    let dir = root.join("public");
    write_mode(&dir.join("index.html"), b"<!doctype html>", 0o644);
    write_mode(&dir.join("assets/app.js"), b"run()", 0o644);
    dir
}

/// `release.sh 9.9.9 --public <folder> --add linux-x64=<binary>` with a temporary HOME: success and
/// its output.
fn release(root: &Path, hub: &Path, bin: &Path, public: &Path) -> (bool, String) {
    let tmp = root.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let out = Command::new("sh")
        .arg(hub.join("scripts/release.sh"))
        .args([V, "--public"])
        .arg(public)
        .arg("--add")
        .arg(format!("linux-x64={}", bin.display()))
        .current_dir(hub)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap())
        .env("HOME", root.join("home"))
        .env("TMPDIR", &tmp)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("NPM_CONFIG_UPDATE_NOTIFIER", "false")
        .env("NPM_CONFIG_CACHE", root.join("npm-cache"))
        .output()
        .unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn a_release_is_signed_under_the_forks_names_and_its_package_installs_offline() {
    let root = TempRoot::new("release");
    let (hub, key, commit) = checkout(&root, true);
    let stamp = format!("cataly-web-build:{V}:{commit}:{key}");
    let bin = binary(&root, Some("cataly-web"), &commit, &stamp);
    let (ok, out) = release(&root, &hub, &bin, &public(&root));
    assert!(ok, "{out}");

    let folder = root.join(format!("release-local/v{V}"));
    let mut names: Vec<String> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    let mut want = vec![
        format!("cataly-web-{V}-linux-x64"),
        format!("cataly-web-{V}-public.tar"),
        format!("cataly-web-{V}.ts"),
        format!("cataly-web-linux-x64-{V}.tgz"),
        "install.sh".into(),
        "LICENSE".into(),
        "NOTICE".into(),
        "SHA256SUMS".into(),
        "SHA256SUMS.sig".into(),
        "THIRD-PARTY-NOTICES-linux-x64.txt".into(),
    ];
    want.sort();
    assert_eq!(names, want);
    let sums = std::fs::read_to_string(folder.join("SHA256SUMS")).unwrap();
    for name in names.iter().filter(|n| !n.starts_with("SHA256SUMS")) {
        let bytes = std::fs::read(folder.join(name)).unwrap();
        assert!(sums.contains(&format!("{}  {name}\n", sha256(&bytes))), "{sums}");
    }
    let sig = std::fs::read_to_string(folder.join("SHA256SUMS.sig")).unwrap();
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, unhex(&key))
        .verify(sums.as_bytes(), &unhex(&sig))
        .expect("the signature of SHA256SUMS verifies with the release key");
    let tar = sh(
        &format!("tar -tf cataly-web-{V}-public.tar | sort | tr '\\n' ' '"),
        &folder,
    );
    assert_eq!(tar, "./ ./assets/ ./assets/app.js ./index.html");

    // Exercise the published script with its pinned key, not the caller's conflicting key.
    let bootstrap = || {
        Command::new("sh")
            .arg(folder.join("install.sh"))
            .arg(&folder)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", root.join("home"))
            .env("TMPDIR", root.join("tmp"))
            .env("CATALY_RELEASE_KEY", "0".repeat(64))
            .output()
            .unwrap()
    };
    let out = bootstrap();
    assert!(out.status.success(), "{out:?}");
    let installed = root.join("home/.local/share/cataly-web/current/cataly");
    assert_eq!(std::fs::read(&installed).unwrap(), std::fs::read(&bin).unwrap());

    // An older or failed installed CLI that cannot answer preflight must block replacement.
    let no_preflight = b"#!/bin/sh\nexit 2\n";
    write_mode(&installed, no_preflight, 0o755);
    let out = bootstrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("nothing was installed (preflight exited 2)"),
        "{out:?}"
    );
    assert_eq!(std::fs::read(&installed).unwrap(), no_preflight);

    // The package is private and scoped, and installs from the file with the registry unused.
    let package = format!("cataly-web-linux-x64-{V}.tgz");
    let manifest = sh(
        &format!("tar -xOf {package} package/package.json"),
        &folder,
    );
    let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(manifest["name"], "@vntrevx/cataly-web-linux-x64");
    assert_eq!(manifest["version"], V);
    assert_eq!(manifest["private"], true);
    assert!(manifest.get("dependencies").is_none() && manifest.get("optionalDependencies").is_none());
    let prefix = root.join("npm-prefix");
    let installed = Command::new("npm")
        .args(["install", "--global", "--offline", "--ignore-scripts", "--no-audit", "--no-fund", "--prefix"])
        .arg(&prefix)
        .arg(folder.join(&package))
        .env("HOME", root.join("home"))
        .env("NPM_CONFIG_CACHE", root.join("npm-cache"))
        .env("NPM_CONFIG_REGISTRY", "http://127.0.0.1:9/")
        .env("NPM_CONFIG_UPDATE_NOTIFIER", "false")
        .output()
        .unwrap();
    assert!(installed.status.success(), "{installed:?}");
    let dir = prefix.join("lib/node_modules/@vntrevx/cataly-web-linux-x64");
    for file in ["cataly", "cataly.ts", "public/index.html", "public/assets/app.js", "NOTICE"] {
        assert!(dir.join(file).is_file(), "{file}");
    }
    let report = sh(&format!("{} version --json", prefix.join("bin/cataly").display()), &root);
    assert!(report.contains("\"product\":\"cataly-web\""), "{report}");
}

#[test]
fn the_original_cataly_a_foreign_stamp_or_key_is_refused() {
    let root = TempRoot::new("release-refused");
    let (hub, key, commit) = checkout(&root, true);
    let public = public(&root);
    let folder = root.join(format!("release-local/v{V}"));
    for (product, stamp, why) in [
        (
            None,
            format!("cataly-web-build:{V}:{commit}:{key}"),
            "is not cataly-web",
        ),
        (
            Some("cataly-web"),
            format!("cataly-build:{V}:{commit}:{key}"),
            "lacks the build stamp",
        ),
        (
            Some("cataly-web"),
            format!("cataly-web-build:{V}:{}:{key}", "0".repeat(40)),
            "lacks the build stamp",
        ),
    ] {
        let bin = binary(&root, product, &commit, &stamp);
        let (ok, out) = release(&root, &hub, &bin, &public);
        assert!(!ok && out.contains(why), "{why}: {out}");
        assert!(!folder.exists(), "{why}: nothing written");
    }

    let other = TempRoot::new("release-key");
    let (hub, key, commit) = checkout(&other, false);
    let bin = binary(&other, Some("cataly-web"), &commit, &format!("cataly-web-build:{V}:{commit}:{key}"));
    let (ok, out) = release(&other, &hub, &bin, &public);
    assert!(!ok && out.contains("does not hold the key"), "{out}");
}
