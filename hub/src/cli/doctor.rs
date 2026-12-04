//! Offline inspection of a standalone web install. Never runs OMP, creates a token or repairs links.
use super::{Failure, out};
use crate::{
    config, omp,
    sys::{paths::Paths, release},
};
use serde::Serialize;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

#[derive(Serialize)]
struct Check {
    name: &'static str,
    ok: bool,
    detail: String,
}
impl Check {
    fn new(name: &'static str, ok: bool, detail: impl Into<String>) -> Self {
        Self {
            name,
            ok,
            detail: detail.into(),
        }
    }
}

fn check_shell(root: &Path) -> Check {
    let file = root.join("public/index.html");
    let exists = std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file() && m.len() > 0);
    Check::new("web_index", exists, file.display().to_string())
}

pub(super) fn run(paths: &Paths, as_json: bool) -> Result<(), Failure> {
    let exe = std::env::current_exe().map_err(|e| Failure::Refused(e.to_string()))?;
    let root = exe
        .parent()
        .ok_or_else(|| Failure::Refused("cannot locate the bundle".into()))?;
    let mut checks = vec![check_shell(root)];
    let bridge = omp::extension::check();
    checks.push(Check::new(
        "omp_extension",
        bridge.is_ok(),
        bridge
            .err()
            .unwrap_or_else(|| "linked extension matches this binary".into()),
    ));
    match config::load(&paths.config_file) {
        Ok(cfg) => {
            checks.push(Check::new(
                "config",
                true,
                if paths.config_file.exists() {
                    "valid"
                } else {
                    "no file; using defaults"
                },
            ));
            checks.push(Check::new(
                "lead_model",
                cfg.lead.is_some(),
                if cfg.lead.is_some() {
                    "configured"
                } else {
                    "set a model with cataly setup --lead-model provider/id"
                },
            ));
            let binary = omp::resolve(&cfg.omp.path).filter(|path| {
                std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
            });
            checks.push(Check::new(
                "omp_executable",
                binary.is_some(),
                binary.map_or_else(
                    || "not found or not executable; check [omp] path and permissions".into(),
                    |p| p.display().to_string(),
                ),
            ));
        }
        Err(_) => checks.push(Check::new(
            "config",
            false,
            "not accepted; run cataly config check locally for the fields to fix",
        )),
    }
    let report = release::report();
    let ok = checks.iter().all(|c| c.ok);
    if as_json {
        out::json(
            &serde_json::json!({"ok":ok,"release":report,"config_file":paths.config_file,"checks":checks}),
        );
    } else {
        out::line(&format!(
            "{} {} ({}) · {}",
            report.product,
            report.version,
            report.target,
            paths.config_file.display()
        ));
        for check in &checks {
            out::line(&format!(
                "{}  {}: {}",
                if check.ok { "ok" } else { "check" },
                check.name,
                check.detail
            ));
        }
    }
    if ok {
        Ok(())
    } else {
        Err(Failure::Refused(
            "setup incomplete; nothing was changed".into(),
        ))
    }
}
