//! Health (OJ-16, OJ-18, WS-34): one list of checks, each OK, INFO or WARN with a next step, shown by
//! `cataly health`, and the `health` job that reports a WARN only after the configured number of
//! consecutive bad ticks (two by default) and its clearing once.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{TICK, Tick};
use crate::config::owner::{FileAge, Health};
use crate::config::{Config, Owner, Work};
use crate::jobs::event::{Emit, EventKind, Severity};
use crate::jobs::{Ctx, JobsError, duration_ms};

/// One check's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Check {
    pub(crate) name: String,
    /// `ok`, `info` or `warn`.
    pub(crate) level: String,
    pub(crate) detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) next: Option<String>,
}

fn check(name: &str, level: &str, detail: impl Into<String>, next: Option<&str>) -> Check {
    Check {
        name: name.to_string(),
        level: level.to_string(),
        detail: detail.into(),
        next: next.map(str::to_string),
    }
}

/// The config, OMP bridge and optional external relay credentials.
fn hub_checks(ctx: &Ctx, config: &Config) -> Vec<Check> {
    let mut out = Vec::new();
    match ctx.config_error() {
        Some(e) => out.push(check(
            "config",
            "warn",
            format!("the file on disk is not applied: {e}"),
            Some("fix the file, then run cataly config reload"),
        )),
        None => out.push(check("config", "ok", "valid and applied", None)),
    }
    out.push(match ctx.omp.report() {
        None => check("omp", "info", "not probed yet", None),
        Some(r) => match r.sessions() {
            Err(e) => check(
                "omp",
                "warn",
                format!("{e} ({})", r.summary()),
                Some(if r.retry.is_some() {
                    "the hub probes again by itself and starts sessions once a probe works; if it keeps failing, check omp --version or set [omp] path"
                } else {
                    "install OMP 19.1.1 or newer, or set [omp] path"
                }),
            ),
            Ok(()) if r.untested => check("omp", "info", r.summary(), None),
            Ok(()) => check("omp", "ok", r.summary(), None),
        },
    });
    out.push(match crate::omp::extension::check() {
        Ok(()) => check(
            "bridge",
            "ok",
            "OMP's extension folder links this version's bridge",
            None,
        ),
        Err(e) => check("bridge", "warn", e, Some("cataly status --install")),
    });
    for (name, on, configured, file) in [
        (
            "telegram.token",
            config.telegram.intake(),
            config.telegram.token_file.as_ref(),
            "telegram-token",
        ),
        (
            "slack.token",
            config.slack.intake(),
            config.slack.token_file.as_ref(),
            "slack-tokens",
        ),
    ] {
        if on {
            let path = crate::relay::intake::secret_path(configured, &ctx.config_file, file);
            out.push(token_check(name, &path));
        }
    }
    let intake = config.web.home || config.telegram.intake() || config.slack.intake();
    if intake && config.lead.is_none() {
        out.push(check(
            "lead",
            "warn",
            "intake configured but no lead: your messages wait with nobody to answer them",
            Some("cataly setup --lead-model provider/id, then cataly config reload"),
        ));
    }
    out
}

/// The configured lead's line in `cataly health`. Never a warning: a lead that cannot start alerts
/// the owner on its own, and a sleeping lead is a normal state. A recovering start shows its
/// evidence (target, phase and elapsed time, attempts and next retry, cleanup and lease) and the
/// inbox; a held lead shows the text the owner was told.
pub(crate) fn lead_check(view: &crate::host::lead::View) -> Check {
    use crate::host::lead::Phase;
    let said = |state: &str| match &view.reason {
        Some(reason) => format!("{state}: {reason}"),
        None => state.to_string(),
    };
    let inbox = format!(
        "inbox {} waiting, {} notes, {} sent, {} in doubt",
        view.waiting, view.notes, view.sent, view.in_doubt
    );
    let evidence = |state: String| {
        std::iter::once(state)
            .chain(
                view.startup
                    .iter()
                    .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")),
            )
            .chain(std::iter::once(inbox.clone()))
            .collect::<Vec<_>>()
            .join("; ")
    };
    match &view.phase {
        Phase::Asleep => {
            let since = view.asleep.as_ref().map_or_else(String::new, |a| {
                format!(" since {}", crate::jobs::instant_text(a.since_ms))
            });
            check(
                "lead",
                "ok",
                format!("asleep{since}; it wakes on the same session when a message needs it"),
                None,
            )
        }
        Phase::Live => check("lead", "ok", said("running"), None),
        Phase::Starting | Phase::Stopped if view.recovering => check(
            "lead",
            "info",
            evidence(said("recovering")),
            Some("cataly lead status"),
        ),
        Phase::Starting => check("lead", "ok", "starting", None),
        Phase::NotStarted => check("lead", "info", said("not started"), None),
        Phase::Stopped => check("lead", "info", said("stopped"), None),
        // The owner's hold text only: the raw reason and startup evidence are in `lead status --json`.
        Phase::Held => check(
            "lead",
            "info",
            format!(
                "{}; {inbox}",
                view.notice.as_deref().map_or_else(
                    || "held".to_string(),
                    |n| n.lines().collect::<Vec<_>>().join(" ")
                )
            ),
            Some("fix the cause, then cataly lead start"),
        ),
    }
}

/// Whether a relay's token file holds a token.
fn token_check(name: &str, path: &Path) -> Check {
    match crate::relay::intake::read_secret(path) {
        Ok(_) => check(name, "ok", "present", None),
        Err(e) => check(
            name,
            "warn",
            e,
            Some("put the token in that file, owned by you with mode 600"),
        ),
    }
}

/// Every check, in a fixed order.
pub(crate) async fn checks(ctx: &Ctx) -> Result<Vec<Check>, JobsError> {
    let config = ctx.config();
    let now = crate::sys::now_ms();
    let mut out = hub_checks(ctx, &config);
    let last_runs = ctx.store.read(crate::store::Reads::last_runs).await?;
    let rows = ctx.store.read(crate::store::Reads::jobs).await?;
    for (name, job) in &config.jobs {
        let Some(every) = job.trigger.every().filter(|_| job.enabled) else {
            continue;
        };
        let key = name.clone();
        let memory = ctx.store.read(move |r| r.memory(&key, false)).await?;
        let last_good = match &job.work {
            Work::Owner(_) => memory
                .iter()
                .find(|(s, c, _)| s == TICK && c == "last_good")
                .and_then(|(_, _, v)| v.parse::<i64>().ok()),
            Work::Command { .. } => last_runs
                .iter()
                .find(|r| {
                    &r.job == name
                        && !r.dry
                        && r.outcome
                            .as_deref()
                            .is_some_and(|o| !o.starts_with("error"))
                })
                .and_then(|r| r.ended_ms),
        };
        let since = last_good
            .or_else(|| rows.iter().find(|r| &r.name == name).map(|r| r.created_ms))
            .unwrap_or(now);
        let held = rows
            .iter()
            .any(|r| &r.name == name && (r.held || r.consumed));
        let limit = duration_ms(every).saturating_mul(2);
        let label = format!("job.{name}");
        out.push(if held {
            check(&label, "info", "on hold", None)
        } else if now - since > limit {
            check(
                &label,
                "warn",
                format!(
                    "no good tick for {} s (cadence {} s)",
                    (now - since) / 1000,
                    every.as_secs()
                ),
                Some("see cataly job list and the hub log"),
            )
        } else {
            check(&label, "ok", "ticking", None)
        });
    }
    for job in config.jobs.values() {
        if let Work::Owner(Owner::Health(h)) = &job.work {
            for f in &h.files {
                out.push(file_age(f, now));
            }
        }
    }
    Ok(out)
}

fn file_age(f: &FileAge, now: i64) -> Check {
    let label = format!("file.{}", f.path.display());
    let modified = std::fs::metadata(&f.path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok());
    match modified {
        None => check(
            &label,
            "warn",
            "missing or unreadable",
            Some("check the path in the health job"),
        ),
        Some(at) if now - at > duration_ms(f.max_age) => check(
            &label,
            "warn",
            format!(
                "unchanged for {} min (limit {} min)",
                (now - at) / 60_000,
                f.max_age.as_secs() / 60
            ),
            None,
        ),
        Some(_) => check(&label, "ok", "fresh", None),
    }
}

pub(super) async fn tick(t: &mut Tick<'_>, h: &Health) -> Result<(), String> {
    let all = checks(t.ctx).await.map_err(|e| e.to_string())?;
    let ignore = t.ctx.config().health.ignore.clone();
    let mut seen: HashSet<String> = HashSet::new();
    for c in all.into_iter().filter(|c| !ignore.contains(&c.name)) {
        seen.insert(c.name.clone());
        if c.level == "warn" {
            let strikes = t
                .memory
                .get(&c.name, "strikes")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0)
                .saturating_add(1);
            t.memory
                .transition(&c.name, "strikes", &strikes.min(99).to_string());
            if strikes >= h.strikes && t.memory.get(&c.name, "reported").is_none() {
                t.memory.transition(&c.name, "reported", &c.detail);
                t.emit(
                    Emit::new(EventKind::HealthProblem, Severity::Warning, true, &c.name)
                        .with("check", &c.name)
                        .with("detail", &c.detail),
                );
            }
        } else {
            t.memory.clear(&c.name, "strikes");
            if t.memory.clear(&c.name, "reported").is_some() {
                t.emit(
                    Emit::new(EventKind::HealthCleared, Severity::Info, false, &c.name)
                        .with("check", &c.name),
                );
            }
        }
    }
    // Checks that no longer exist (a removed job or file) are forgotten silently.
    for (subject, _) in t.memory.with_condition("strikes") {
        if !seen.contains(&subject) {
            t.memory.clear(&subject, "strikes");
            t.memory.clear(&subject, "reported");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::jobs::owner::tests::live_tick;
    use crate::jobs::tests::ctx_with;

    #[tokio::test]
    async fn a_problem_counts_after_two_bad_ticks_and_clears_once() {
        let dir = crate::sys::fs::tests::scratch("health");
        let note = dir.join("note.md");
        let cfg = format!(
            "[lead]\nmodel = \"p/m\"\n[jobs.h]\nkind = \"health\"\nfiles = [{{ path = \"{}\", max_age = \"1h\" }}]\n[health]\nignore = [\"omp\", \"bridge\"]\n",
            note.display()
        );
        let (ctx, _stop, _dir) = ctx_with(&cfg, "health-ctx");
        assert!(
            live_tick(&ctx, "h").await.is_empty(),
            "first bad tick: not yet"
        );
        assert_eq!(live_tick(&ctx, "h").await, ["health.problem"]);
        assert!(live_tick(&ctx, "h").await.is_empty(), "reported once");
        std::fs::write(&note, "fresh").unwrap();
        assert_eq!(live_tick(&ctx, "h").await, ["health.cleared"]);
        assert!(live_tick(&ctx, "h").await.is_empty(), "cleared once");
        std::fs::remove_file(&note).unwrap();
        assert!(
            live_tick(&ctx, "h").await.is_empty(),
            "one bad tick after clearing is not enough"
        );
        std::fs::write(&note, "again").unwrap();
        assert!(
            live_tick(&ctx, "h").await.is_empty(),
            "a single strike never reports"
        );
        let events = ctx.store.read(|r| r.events_after(0, 10)).await.unwrap();
        assert!(events[0].text.contains("missing"), "{}", events[0].text);
    }

    #[tokio::test]
    async fn intake_without_a_lead_or_token_warns() {
        let find = |checks: &[super::Check], name: &str| {
            checks
                .iter()
                .find(|c| c.name == name)
                .map(|c| (c.level.clone(), c.detail.clone()))
        };
        let intake = "[telegram]\nowner = 42\n";
        let (ctx, _stop, _dir) = ctx_with(intake, "health-intake");
        let checks = super::hub_checks(&ctx, &ctx.config());
        let (level, detail) = find(&checks, "lead").unwrap();
        assert_eq!(level, "warn");
        assert!(detail.contains("intake configured but no lead"), "{detail}");
        let (level, detail) = find(&checks, "telegram.token").unwrap();
        assert_eq!(level, "warn", "intake alone needs the token: {detail}");

        let with_lead = format!("{intake}[lead]\nmodel = \"p/m\"\n");
        let (ctx, _stop, dir) = ctx_with(&with_lead, "health-lead");
        let secrets = dir.join("secrets");
        crate::sys::fs::ensure_private_dir(&secrets).unwrap();
        crate::sys::fs::create_atomic(&secrets.join("telegram-token"), b"t0k\n").unwrap();
        let checks = super::hub_checks(&ctx, &ctx.config());
        assert_eq!(find(&checks, "lead"), None);
        assert_eq!(find(&checks, "telegram.token").unwrap().0, "ok");

        let (ctx, _stop, _dir) = ctx_with("", "health-web");
        let checks = super::hub_checks(&ctx, &ctx.config());
        assert_eq!(find(&checks, "lead").unwrap().0, "warn", "the web inbox needs a lead");
        assert_eq!(find(&checks, "telegram.token"), None);
    }
}
