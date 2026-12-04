//! `cataly config migrate`: shows, and with `--write --expect <digest>` applies, the web settings
//! for a config written for the removed Discord relay ([`crate::config::migrate`]). Nothing is
//! written without both flags. The file as it was is first kept owner-only next to it as
//! `config.toml.pre-web`; an existing copy is never replaced, so the first original survives every
//! later run. No token or key file is read, and the report names settings and digests, never the
//! file's values: the new file is read with `cataly config check` or an editor, not printed.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::args::Parsed;
use super::{Failure, out};
use crate::config::{self, file};
use crate::sys::paths::Paths;

/// The suffix of the copy of the file as it was before the migration.
const BACKUP_SUFFIX: &str = ".pre-web";

pub(super) fn run(p: &Parsed, paths: &Paths, as_json: bool) -> Result<(), Failure> {
    let path = p
        .value("--file")
        .map_or_else(|| paths.config_file.clone(), PathBuf::from);
    let write = p.flag("--write");
    let expect = p.value("--expect");
    if write && expect.is_none() {
        return Err(Failure::Usage(
            "--write needs --expect <digest>: the before digest of the preview it applies".into(),
        ));
    }
    let before = file::snapshot(&path).map_err(Failure::Refused)?;
    let Some(bytes) = &before.bytes else {
        return Err(Failure::Refused(format!(
            "{} does not exist; there is nothing to migrate",
            path.display()
        )));
    };
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Failure::Refused(format!("{} is not UTF-8", path.display())))?;
    let plan = config::migrate::plan(text)
        .map_err(|e| Failure::Refused(format!("{}: nothing changed: {e}", path.display())))?;
    let after = config::sha256_hex(plan.text.as_bytes());
    let backup = backup_path(&path);
    let mut applied = false;
    if write && !plan.changes.is_empty() {
        if expect != Some(before.digest().as_str()) {
            return Err(Failure::Refused(format!(
                "{} changed since its preview (expected {}, found {}); run the preview again",
                path.display(),
                expect.unwrap_or_default(),
                before.digest()
            )));
        }
        keep_original(&backup, bytes)?;
        if let Err(e) = file::publish(&path, &before, plan.text.as_bytes()) {
            return Err(Failure::Refused(failed_write(&path, &backup, bytes, &e)));
        }
        applied = true;
    }
    if as_json {
        let changes: Vec<Value> = plan.changes.iter().map(change_json).collect();
        out::json(&json!({
            "file": path.display().to_string(),
            "needed": !plan.changes.is_empty(),
            "applied": applied,
            "before": before.digest(),
            "after": after,
            "changes": changes,
            "notes": plan.notes,
            "backup": applied.then(|| backup.display().to_string()),
        }));
        return Ok(());
    }
    if plan.changes.is_empty() {
        out::line(&format!(
            "{}: nothing to migrate (no Discord settings)",
            path.display()
        ));
        return Ok(());
    }
    out::line(&format!("{}:", path.display()));
    for c in &plan.changes {
        out::line(&format!("  {}", c.line()));
    }
    for n in &plan.notes {
        out::line(&format!("note: {n}"));
    }
    if applied {
        out::line(&format!(
            "written; the file as it was is kept in {}. Apply it with `cataly config reload`.",
            backup.display()
        ));
    } else {
        out::line(&format!(
            "Nothing changed. Apply it with `cataly config migrate --write --expect {}`; the \
             result's digest will be {after}.",
            before.digest()
        ));
    }
    Ok(())
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(BACKUP_SUFFIX);
    PathBuf::from(name)
}

/// One planned change for `--json`: the setting, what happens to it, and why. A moved or removed
/// value is not included; a set one is Cataly's own (`web`, a room name, `true` or `false`).
fn change_json(c: &config::migrate::Change) -> Value {
    use config::migrate::Action;
    let (action, to, value) = match &c.action {
        Action::MovedTo(to) => ("move", Some(to.as_str()), None),
        Action::Set(v) => ("set", None, Some(v.as_str())),
        Action::Removed => ("remove", None, None),
    };
    json!({ "setting": c.setting, "action": action, "to": to, "value": value, "why": c.why })
}

/// The refusal after a failed write. The copy of the original is removed only when the file
/// still reads back exactly as it was: then nothing changed and a later run makes the copy again.
/// Otherwise (the file was replaced, or changed by someone else, or cannot be read) it is kept.
fn failed_write(path: &Path, backup: &Path, original: &[u8], error: &str) -> String {
    let unchanged = crate::sys::fs::read_private(path, 1024 * 1024)
        .ok()
        .flatten()
        .is_some_and(|now| now == original);
    if unchanged && std::fs::remove_file(backup).is_ok() {
        format!("{error}; {} is as it was", path.display())
    } else {
        format!(
            "{error}; the file as it was is kept in {}: compare the two and run `cataly config \
             check` before anything else",
            backup.display()
        )
    }
}

/// Keeps `bytes` owner-only at `backup`; an existing copy is kept and refuses the write, so the
/// original is never lost to a second migration.
fn keep_original(backup: &Path, bytes: &[u8]) -> Result<(), Failure> {
    if std::fs::symlink_metadata(backup).is_ok() {
        return Err(Failure::Refused(format!(
            "{} already exists; move it away (it may be the only copy of an earlier original) \
             and run again",
            backup.display()
        )));
    }
    crate::sys::fs::create_atomic(backup, bytes).map_err(|e| Failure::Refused(e.to_string()))
}
