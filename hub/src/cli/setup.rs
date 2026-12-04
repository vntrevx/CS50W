//! `cataly setup` (COORD-51, COORD-52, IR-09): the whole first run in one command, and every later
//! change of what it manages. It runs offline: no bot, no token and no chat account is needed,
//! since the owner reaches Cataly through the web inbox behind the authenticated gate. It makes
//! Cataly's folders owner-only (0700, files 0600, whatever the umask) and fills in defaults, asking
//! nothing: the web inbox's home room for the lead and a `cataly-ops` web room for job notices,
//! OMP's default model for the lead, remote approvals from the web inbox on, the home backup to
//! `<gh login>/cataly-home`, the health and pressure jobs, and the user service. It shows one short
//! summary and asks one yes/no before it changes anything; `--yes` answers it in scripts. A default
//! is applied only where the config says nothing yet, so a second run shows what is set and changes
//! nothing; a flag changes its setting on any run. A config written for the removed Discord relay
//! is refused with the way to migrate it (`cataly config migrate`); setup never rewrites it.
//!
//! The config file is written without clobbering a hand edit: setup snapshots it (identity and
//! SHA-256), re-checks the snapshot just before an atomic replace (or a create that never
//! overwrites), and reads the file back. Unknown keys and comments are kept: only the managed lines
//! change. `--expect <hash>` makes a scripted edit refuse a file that changed since its preview.

use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};

use super::args::Parsed;
use super::install::block_on;
use super::{CALL_TIMEOUT, Failure, out};
use crate::config::file::{self, Snapshot, set_key, set_rendered, snapshot, toml_string};
use crate::config::{self, Config};
use crate::omp::transcript::model_selector;
use crate::proto::{Status, method};
use crate::sys::install::Layout;
use crate::sys::paths::Paths;

/// The settings setup writes straight from their flags: (section, key, flag).
const MANAGED: [(&str, &str, &str); 13] = [
    ("hub", "log_level", "--log-level"),
    ("omp", "path", "--omp"),
    ("telegram", "token_file", "--telegram-token-file"),
    ("telegram", "owner", "--telegram-owner"),
    ("telegram", "group", "--telegram-group"),
    ("telegram", "topic", "--telegram-topic"),
    ("slack", "token_file", "--slack-token-file"),
    ("slack", "role", "--slack-role"),
    ("slack", "owner", "--slack-owner"),
    ("fallback", "on", "--fallback-on"),
    ("fallback.chains", "default", "--fallback-chain"),
    ("lead", "model", "--lead-model"),
    ("lead", "cwd", "--lead-cwd"),
];
/// The jobs a first run adds, each named after its kind, with their defaults.
const JOBS: [&str; 2] = ["health", "pressure"];
/// How long one question waits for its answer.
const ANSWER_WAIT: Duration = Duration::from_mins(30);

/// The owner's terminal. Answers are read on their own thread, so every wait for one is bounded.
struct Terminal {
    lines: mpsc::Receiver<String>,
}

impl Terminal {
    /// The terminal, when stdin is one and JSON was not asked for; scripts get none.
    fn open(as_json: bool) -> Option<Self> {
        if as_json || !rustix::termios::isatty(std::io::stdin()) {
            return None;
        }
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Some(Self { lines })
    }

    /// One answer, trimmed; `None` when stdin closed or no answer came in time.
    fn ask(&self, question: &str) -> Option<String> {
        out::prompt(&format!("{question} "));
        let answer = self.lines.recv_timeout(ANSWER_WAIT).ok();
        if answer.is_none() {
            out::line("");
        }
        answer.map(|a| a.trim().to_string())
    }

    fn yes(&self, question: &str) -> bool {
        match self.ask(&format!("{question} [Y/n]")).as_deref() {
            Some("") => true,
            Some(a) => matches!(a.to_ascii_lowercase().as_str(), "y" | "yes"),
            None => false,
        }
    }
}

/// Why a managed owner, room or fallback value is not valid, if it is not.
fn invalid(section: &str, key: &str, v: &str) -> Option<&'static str> {
    let int = v.parse::<i64>().ok();
    let ok = match (section, key) {
        ("telegram", "owner") => int.is_some_and(|n| n > 0),
        ("telegram", "group") => int.is_some_and(|n| n < 0),
        ("telegram", "topic") => int.is_some_and(|n| n > 0),
        ("slack", "owner") => v.starts_with(['U', 'W']) && crate::config::relays::slack_id(v),
        ("slack", "role") => matches!(v, "app" | "member"),
        ("fallback", _) => config::session::FALLBACK_ON.contains(&v),
        ("fallback.chains", _) => {
            !comma_list(v).is_empty() && comma_list(v).iter().all(|m| model_selector(m))
        }
        ("lead", "model") => model_selector(v),
        ("lead", "cwd") => Path::new(v).is_absolute(),
        _ => true,
    };
    (!ok).then_some(match (section, key) {
        ("telegram", "owner") => "expected the owner's Telegram user ID (a positive number)",
        ("telegram", "group") => "expected the group's Telegram chat ID (a negative number)",
        ("telegram", _) => "expected the forum topic's ID (a positive number)",
        ("slack", "owner") => "expected the owner's Slack member ID, such as U0123ABCD",
        ("fallback", _) => "expected any, usage-limit or except-usage-limit",
        ("fallback.chains", _) => {
            "expected the models to fall back to, in order, as provider/id separated by commas"
        }
        ("lead", "model") => "expected the lead's model as provider/id",
        ("lead", _) => "expected the lead's working folder as an absolute path",
        _ => "expected app or member",
    })
}

/// The items of a comma-separated value, in order.
fn comma_list(v: &str) -> Vec<&str> {
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

const NEW_FILE: &str = "# Cataly configuration. Check it with `cataly config check`; apply it with\n\
                        # `cataly config reload`. Jobs and destinations go below.\n";

/// Where the effective value of each managed setting comes from.
fn sources(paths: &Paths, text: &str, hub: Option<&Status>, digest: &str) -> Vec<Value> {
    let parsed = config::parse(text).ok();
    let defaults = config::Config::default();
    let effective = match hub {
        Some(s) if s.config_digest.as_deref() == Some(digest) => {
            "this file (the running hub applied it)"
        }
        Some(_) => {
            "this file, once applied: the running hub has a different version (run cataly config reload)"
        }
        None => "this file, when the hub starts (no hub is running)",
    };
    let mut out = Vec::new();
    let config = parsed.unwrap_or(defaults);
    for (section, key, _) in MANAGED {
        let from_file = in_file(text, section, key);
        let (value, note) = value_of(paths, &config, section, key);
        out.push(json!({
            "setting": format!("{section}.{key}"),
            "value": value,
            "source": if from_file { effective } else { "built-in default" },
            "note": note,
        }));
    }
    for (name, var, path) in [
        (
            "config file",
            "XDG_CONFIG_HOME",
            paths.config_file.display().to_string(),
        ),
        (
            "state directory",
            "XDG_STATE_HOME",
            paths.state_dir.display().to_string(),
        ),
    ] {
        let source = if std::env::var_os(var).is_some() {
            format!("environment override ({var})")
        } else {
            "default under HOME".to_string()
        };
        out.push(json!({ "setting": name, "value": path, "source": source, "note": null }));
    }
    out
}

/// The effective value of one managed setting and a note on it.
fn value_of(
    paths: &Paths,
    config: &config::Config,
    section: &str,
    key: &str,
) -> (String, Option<String>) {
    match (section, key) {
        ("hub", _) => (config.hub.log_level.as_str().to_string(), None),
        ("omp", _) => {
            let resolved = crate::omp::resolve(&config.omp.path);
            let note = resolved.map_or_else(
                || {
                    format!(
                        "unavailable: '{}' is not an executable file or on PATH",
                        config.omp.path
                    )
                },
                |p| format!("resolves to {}", p.display()),
            );
            (config.omp.path.clone(), Some(note))
        }
        ("telegram" | "slack", _) => relay_value(paths, config, section, key),
        ("fallback", _) => (
            config.fallback.on.clone().unwrap_or_else(|| "-".to_string()),
            Some("when OMP falls back: any error, usage-limit or except-usage-limit; unset keeps OMP's own setting".to_string()),
        ),
        ("fallback.chains", _) => (
            config
                .fallback
                .chains
                .get("default")
                .map_or_else(|| "-".to_string(), |c| c.join(",")),
            Some(
                "the models OMP may move to, in order, when the model in use runs out; never a reset, credits or overage"
                    .to_string(),
            ),
        ),
        ("lead", "model") => (
            config
                .lead
                .as_ref()
                .map_or_else(|| "-".to_string(), |l| l.model.clone()),
            Some(if config.lead.is_some() {
                "the standing lead session answers your messages".to_string()
            } else {
                "no lead: messages to Cataly wait until [lead] model is set".to_string()
            }),
        ),
        _ => (
            config
                .lead
                .as_ref()
                .and_then(|l| l.cwd.as_ref())
                .map_or_else(|| "-".to_string(), |c| c.display().to_string()),
            Some("the lead's working folder; default your home folder".to_string()),
        ),
    }
}

/// [`value_of`] for the Telegram and Slack settings.
fn relay_value(
    paths: &Paths,
    config: &config::Config,
    section: &str,
    key: &str,
) -> (String, Option<String>) {
    match (section, key) {
        (_, "token_file") => {
            let (configured, name) = if section == "telegram" {
                (config.telegram.token_file.as_ref(), "telegram-token")
            } else {
                (config.slack.token_file.as_ref(), "slack-tokens")
            };
            let path = crate::relay::intake::secret_path(configured, &paths.config_file, name);
            let note = match crate::relay::intake::read_secret(&path) {
                Ok(_) => "token present".to_string(),
                Err(e) => format!("unavailable: {e}"),
            };
            (path.display().to_string(), Some(note))
        }
        ("telegram", key) => {
            let value = match key {
                "owner" => config.telegram.owner,
                "group" => config.telegram.group,
                _ => config.telegram.topic,
            };
            let note = (key == "owner").then(|| {
                if config.telegram.intake() {
                    "intake runs".to_string()
                } else {
                    "intake is off until the owner is set".to_string()
                }
            });
            (
                value.map_or_else(|| "-".to_string(), |v| v.to_string()),
                note,
            )
        }
        ("slack", "role") => (
            match config.slack.role {
                crate::config::relays::SlackRole::App => "app".to_string(),
                crate::config::relays::SlackRole::Member => "member".to_string(),
            },
            Some(
                "app: the bot user sees only conversations it is in; member: the app's user \
                     token works with that member's own access and needs a paid seat"
                    .to_string(),
            ),
        ),
        _ => (
            config
                .slack
                .owner
                .clone()
                .unwrap_or_else(|| "-".to_string()),
            Some(if config.slack.intake() {
                "intake runs; only the owner's messages are admitted unless [slack] allow lists others"
                        .to_string()
            } else {
                "intake is off until the owner is set".to_string()
            }),
        ),
    }
}

/// Checks one managed value given on the command line and writes it into `text`.
fn set_value(
    text: &str,
    (section, key, flag): (&str, &str, &str),
    v: &str,
) -> Result<String, Failure> {
    if key == "log_level" && crate::log::Level::parse(v).is_none() {
        return Err(Failure::Usage(format!(
            "{flag}: expected error, warn, info or debug"
        )));
    }
    if key == "token_file" && !Path::new(v).is_absolute() {
        return Err(Failure::Usage(format!("{flag}: expected an absolute path")));
    }
    if let Some(why) = invalid(section, key, v.trim()) {
        return Err(Failure::Usage(format!("{flag}: {why}")));
    }
    let list = |items: &[&str]| {
        let quoted: Vec<String> = items.iter().map(|s| toml_string(s)).collect();
        format!("[{}]", quoted.join(", "))
    };
    if section == "fallback.chains" {
        return Ok(set_rendered(text, section, key, &list(&comma_list(v))));
    }
    if section == "lead" && key == "model" {
        return file::set_lead_model(text, v.trim(), file::Thinking::Keep)
            .map_err(|e| Failure::Refused(format!("{flag}: {e}")));
    }
    Ok(set_key(text, section, key, v.trim()))
}

/// `on` or `off` from a flag such as `--approvals`.
pub(super) fn switch(p: &Parsed, flag: &str) -> Result<Option<bool>, Failure> {
    p.value(flag)
        .map(|v| match v {
            "on" => Ok(true),
            "off" => Ok(false),
            _ => Err(Failure::Usage(format!("{flag}: expected on or off"))),
        })
        .transpose()
}

/// Whether the TOML text sets `key` in `[section]` (a dotted section names nested tables).
pub(super) fn in_file(text: &str, section: &str, key: &str) -> bool {
    let table = toml::from_str::<toml::Table>(text).ok();
    let mut at = table.as_ref();
    for part in section.split('.') {
        at = at.and_then(|t| t.get(part)?.as_table());
    }
    at.and_then(|t| t.get(key)).is_some()
}

/// One line of the summary: what, its value, and whether this run changes it.
pub(super) struct Item {
    what: &'static str,
    value: String,
    change: bool,
}

impl Item {
    pub(super) fn new(what: &'static str, value: impl Into<String>, change: bool) -> Self {
        Self {
            what,
            value: value.into(),
            change,
        }
    }
}

/// What happens to the user service.
enum ServiceStep {
    Keep,
    Enable(Layout),
    Disable(Layout),
}

/// Everything one run decided before it changes anything.
struct Decided {
    text: String,
    home: Option<super::home::Home>,
    service: ServiceStep,
    items: Vec<Item>,
    voice: Option<super::setup_voice::Pending>,
}

pub(super) fn run(p: &Parsed, paths: &Paths, as_json: bool) -> Result<(), Failure> {
    if p.value("--backup-repo")
        .is_some_and(|r| !crate::jobs::owner::backup::valid_repo(r))
    {
        return Err(Failure::Usage("--backup-repo: expected owner/name".into()));
    }
    let tightened = own_folders(paths)?;
    let (before, text) = load(paths)?;
    if let Some(expect) = p.value("--expect")
        && expect != before.digest()
    {
        return Err(Failure::Refused(format!(
            "{} changed since its preview (expected {expect}, found {}); your edit is kept, run setup again",
            paths.config_file.display(),
            before.digest()
        )));
    }
    config::parse(&text).map_err(|e| {
        let migrate = e.iter().any(|e| e.message == config::DISCORD_REMOVED);
        Failure::Refused(if migrate {
            format!(
                "{} was written for Discord, which Cataly Web does not use; nothing changed. \
                 `cataly config migrate` shows the web settings for it, then \
                 `cataly config migrate --write --expect <digest>` applies them",
                paths.config_file.display()
            )
        } else {
            format!(
                "{} is not a valid config ({}); fix it first, cataly config check shows why",
                paths.config_file.display(),
                config::describe(&e)
            )
        })
    })?;
    let creating = before.bytes.is_none();
    let original = text;
    let text = managed(p, original.clone(), creating)?;
    let edited = (text != original).then(|| {
        if creating {
            "a new file".to_string()
        } else {
            let given: Vec<&str> = MANAGED
                .iter()
                .filter_map(|(_, _, f)| p.value(f).map(|_| *f))
                .collect();
            format!("{} as given", given.join(", "))
        }
    });
    // What the flags asked for, as the hub would read it.
    let planned = config::parse(&text).map_err(|e| {
        Failure::Usage(format!(
            "the result would not be a valid config: {}",
            config::describe(&e)
        ))
    })?;
    let term = Terminal::open(as_json);
    let mut decided = decide(p, paths, &planned, text)?;
    if let Some(what) = edited {
        decided.items.insert(0, Item::new("config", what, true));
    }
    if !tightened.is_empty() {
        let list: Vec<String> = tightened.iter().map(|d| d.display().to_string()).collect();
        decided.items.push(Item::new(
            "folders",
            format!("{} made owner-only (0700)", list.join(", ")),
            false,
        ));
    }
    let pending = decided.items.iter().any(|i| i.change);
    if !as_json {
        print_summary(paths, &decided.items, creating, pending);
    }
    let go = pending
        && (p.flag("--yes") || term.as_ref().is_some_and(|t| t.yes("Apply these changes?")));
    let mut notes = Vec::new();
    let mut written = before.bytes.clone().unwrap_or_default();
    if go {
        written = apply(paths, &before, &decided, &mut notes)?.into_bytes();
    } else if pending && !as_json {
        out::line("Nothing changed. Run `cataly setup --yes` to apply it.");
    }
    if as_json {
        out::json(&report(paths, &before, &written, go, &decided, &notes));
    } else {
        for n in &notes {
            out::line(n);
        }
    }
    Ok(())
}

/// Cataly's own folders: the config folder, its `secrets` and the state folder, made owner-only.
/// Returns the ones that were open to group or others and were tightened.
fn own_folders(paths: &Paths) -> Result<Vec<PathBuf>, Failure> {
    let config_dir = paths.config_file.parent().unwrap_or(Path::new("/"));
    let mut tightened = Vec::new();
    for dir in [
        config_dir.to_path_buf(),
        config_dir.join("secrets"),
        paths.state_dir.clone(),
    ] {
        if crate::sys::fs::claim_private_dir(&dir).map_err(|e| Failure::Refused(e.to_string()))? {
            tightened.push(dir);
        }
    }
    Ok(tightened)
}

/// The web inbox: the home room for the lead, the `cataly-ops` room for job notices, and remote
/// approvals from the inbox (on unless the owner turned them off). Returns the text and whether
/// the `cataly-ops` destination is a web room.
fn web(
    p: &Parsed,
    planned: &Config,
    mut text: String,
    items: &mut Vec<Item>,
) -> Result<(String, bool), Failure> {
    use config::ops::{DEFAULT_DESTINATION as OPS, DEFAULT_ROOM};
    items.push(Item::new(
        "home",
        if planned.web.home {
            format!("web inbox room '{}': the lead's questions and notices", config::WEB_HOME_ROOM)
        } else {
            "Telegram: [web] home = true moves the lead's questions and notices to the web inbox"
                .to_string()
        },
        false,
    ));
    let ops_web = match planned.destinations.get(OPS) {
        None => {
            let section = format!("destinations.{OPS}");
            text = set_key(&text, &section, "kind", "web");
            text = set_key(&text, &section, "room", DEFAULT_ROOM);
            items.push(Item::new(
                "ops",
                format!("web inbox room '{DEFAULT_ROOM}' for job notices ({OPS})"),
                true,
            ));
            true
        }
        Some(config::Destination::Web { room }) => {
            items.push(Item::new(
                "ops",
                format!("web inbox room '{room}' for job notices ({OPS})"),
                false,
            ));
            true
        }
        Some(_) => {
            items.push(Item::new(
                "ops",
                format!("the configured {OPS} destination for job notices"),
                false,
            ));
            false
        }
    };
    let flag = switch(p, "--approvals")?;
    let set = in_file(&text, "web", "remote_approvals");
    let on = flag.unwrap_or(if set {
        planned.web.remote_approvals
    } else {
        true
    });
    let change = !set || on != planned.web.remote_approvals;
    if change {
        text = set_rendered(&text, "web", "remote_approvals", &on.to_string());
    }
    items.push(Item::new(
        "approvals",
        if on {
            "on: OMP's permission requests can be answered in the web inbox, by you only"
        } else {
            "off: permission requests wait for `cataly lead answer`"
        },
        change,
    ));
    Ok((text, ops_web))
}

/// Every default and flag applied to the config text, and the steps beyond it.
fn decide(p: &Parsed, paths: &Paths, planned: &Config, text: String) -> Result<Decided, Failure> {
    let mut items = Vec::new();
    let (text, ops_web) = web(p, planned, text, &mut items)?;
    let (mut text, voice) = super::setup_voice::decide(p, paths, planned, text, &mut items)?;
    text = lead(planned, text, &mut items)?;
    items.push(eval_item(planned));
    let (text, home) = backup(p, paths, planned, text, &mut items)?;
    let text = jobs(planned, text, ops_web, &mut items);
    let (text, service) = service(p, planned, text, &mut items)?;
    Ok(Decided {
        text,
        home,
        service,
        items,
        voice,
    })
}

/// The lead's model: the flag, else the config's, else the one OMP starts with.
fn lead(planned: &Config, mut text: String, items: &mut Vec<Item>) -> Result<String, Failure> {
    if let Some(l) = &planned.lead {
        items.push(Item::new("lead", l.model.clone(), false));
        return Ok(text);
    }
    let offered = crate::omp::resolve(&planned.omp.path)
        .and_then(|omp| block_on(crate::omp::usage::default_model(&omp)));
    match offered {
        Some(model) => {
            text = file::set_lead_model(&text, &model, file::Thinking::Keep)
                .map_err(Failure::Refused)?;
            items.push(Item::new(
                "lead",
                format!("{model} (OMP's default model)"),
                true,
            ));
        }
        None => items.push(Item::new(
            "lead",
            "none: OMP names no default model; messages wait until `cataly setup --lead-model provider/id`",
            false,
        )),
    }
    Ok(text)
}

/// Browser and computer use (OMP's `eval`, `[lead] eval` and `[lanes] eval`): what setup shows.
fn eval_item(planned: &Config) -> Item {
    use crate::omp::tools::Eval;
    let lead = planned.lead.as_ref().map_or_default(|l| l.eval);
    let state = match (lead, planned.lanes.eval) {
        (Eval::Ask, Eval::Ask) => "on, each run needs your approval",
        (Eval::Ask, Eval::Deny) => "on for the lead, off for lanes; each run needs your approval",
        (Eval::Deny, Eval::Ask) => "on for lanes, off for the lead; each run needs your approval",
        (Eval::Deny, Eval::Deny) => "off; `eval = \"ask\"` under [lead] or [lanes] turns it on",
    };
    Item::new("eval", format!("browser/computer use: {state}"), false)
}

/// The home backup: kept as configured, switched off or on by `--backup`, or planned with `gh`.
/// Turned off before it existed, it is remembered as `[setup] backup = false`, so a plain re-run
/// does not offer it again; `--backup on` (or `--backup-repo`) plans it and clears the mark.
fn backup(
    p: &Parsed,
    paths: &Paths,
    planned: &Config,
    mut text: String,
    items: &mut Vec<Item>,
) -> Result<(String, Option<super::home::Home>), Failure> {
    let flag = switch(p, "--backup")?;
    let repo = p.value("--backup-repo");
    let section = format!("jobs.{}", super::home::JOB);
    let job = planned.jobs.get(super::home::JOB);
    match (job, flag, repo) {
        (Some(j), Some(false), _) if j.enabled => {
            text = set_rendered(&text, &section, "enabled", "false");
            items.push(Item::new("backup", "off (job home switched off)", true));
        }
        (None, Some(false), _) if planned.setup.backup => {
            text = set_rendered(&text, "setup", "backup", "false");
            items.push(Item::new("backup", "off (remembered)", true));
        }
        (_, Some(false), _) => items.push(Item::new("backup", "off", false)),
        (Some(j), Some(true), None) if !j.enabled => {
            text = set_rendered(&text, &section, "enabled", "true");
            items.push(Item::new("backup", "on (job home switched on)", true));
        }
        (Some(j), _, None) => items.push(Item::new(
            "backup",
            if j.enabled {
                "on (job home)"
            } else {
                "off (job home is switched off)"
            },
            false,
        )),
        (None, None, None) if !planned.setup.backup => items.push(Item::new(
            "backup",
            "off (you turned it off; `cataly setup --backup on` turns it on)",
            false,
        )),
        (_, asked, repo) => match block_on(super::home::plan(repo, paths)) {
            Ok(h) => {
                if !planned.setup.backup {
                    text = set_rendered(&text, "setup", "backup", "true");
                }
                text = h.config(&text);
                items.push(Item::new("backup", h.summary(), true));
                return Ok((text, Some(h)));
            }
            Err(e) if asked == Some(true) || repo.is_some() => return Err(Failure::Refused(e)),
            Err(e) => items.push(Item::new(
                "backup",
                format!("off: {e}; later `cataly setup --backup on`"),
                false,
            )),
        },
    }
    Ok((text, None))
}

/// The health and pressure jobs, each named after its kind, added when no job of that kind exists.
fn jobs(planned: &Config, mut text: String, notices: bool, items: &mut Vec<Item>) -> String {
    let mut added = false;
    for kind in JOBS {
        if planned.jobs.values().any(|j| j.kind() == kind) || planned.jobs.contains_key(kind) {
            continue;
        }
        let section = format!("jobs.{kind}");
        text = set_key(&text, &section, "kind", kind);
        if notices {
            let ops = toml_string(config::ops::DEFAULT_DESTINATION);
            text = set_rendered(&text, &section, "destinations", &format!("[{ops}]"));
        }
        added = true;
    }
    items.push(Item::new(
        "jobs",
        format!("{} with their defaults", JOBS.join(", ")),
        added,
    ));
    text
}

/// The user service: kept, enabled (with `[omp] path` pinned, since the service's PATH is not the
/// shell's) or, with `--service off`, removed.
fn service(
    p: &Parsed,
    planned: &Config,
    mut text: String,
    items: &mut Vec<Item>,
) -> Result<(String, ServiceStep), Failure> {
    let flag = switch(p, "--service")?;
    let layout = Layout::of_running().map_err(Failure::Refused)?;
    let exists = layout.service_marker().exists();
    let installed = layout.installed();
    let manager = if cfg!(target_os = "macos") {
        "launchd agent"
    } else {
        "systemd user service"
    };
    // An explicit off is remembered, so a plain re-run does not turn the service back on.
    let record = flag.is_some_and(|on| on != planned.setup.service);
    if let Some(on) = flag.filter(|_| record) {
        text = set_rendered(&text, "setup", "service", &on.to_string());
    }
    let step = match (flag, exists, installed) {
        (Some(false), true, _) => {
            items.push(Item::new(
                "service",
                format!("off ({manager} to remove)"),
                true,
            ));
            ServiceStep::Disable(layout)
        }
        (Some(false), false, _) => {
            let value = if record { "off (remembered)" } else { "off" };
            items.push(Item::new("service", value, record));
            ServiceStep::Keep
        }
        (_, true, _) => {
            items.push(Item::new("service", format!("on ({manager})"), record));
            ServiceStep::Keep
        }
        (None, false, true) if !planned.setup.service => {
            items.push(Item::new(
                "service",
                "off (you turned it off; `cataly setup --service on` turns it on)",
                false,
            ));
            ServiceStep::Keep
        }
        (_, false, true) => {
            if let Some(omp) = crate::omp::resolve(&planned.omp.path)
                && !Path::new(&planned.omp.path).is_absolute()
            {
                text = set_key(&text, "omp", "path", &omp.display().to_string());
            }
            items.push(Item::new(
                "service",
                format!("{manager}, to enable and start"),
                true,
            ));
            ServiceStep::Enable(layout)
        }
        (Some(true), false, false) => {
            return Err(Failure::Refused(
                "install Cataly first; the service runs the installed command".into(),
            ));
        }
        (None, false, false) => {
            items.push(Item::new(
                "service",
                "off: this cataly is not an installed release; install it with install.sh, npm or \
                 Bun, then `cataly setup`",
                false,
            ));
            ServiceStep::Keep
        }
    };
    Ok((text, step))
}

/// The one short summary.
fn print_summary(paths: &Paths, items: &[Item], creating: bool, pending: bool) {
    let state = if creating { " (new)" } else { "" };
    out::line(&format!(
        "Cataly setup: {}{state}",
        paths.config_file.display()
    ));
    for i in items {
        let mark = if i.change { "+" } else { " " };
        out::line(&format!("{mark} {:<10} {}", i.what, i.value));
    }
    if pending {
        out::line("+ marks what this run changes.");
    } else {
        out::line("Everything is set; nothing to change.");
    }
    out::line(
        "Change later with cataly setup --lead-model provider/id, --approvals off, --backup off, \
         --service off, --voice on|off, or by editing the file.",
    );
}

/// Carries out what was decided, in order: the voice settings, the home backup, the config file,
/// the service, and a reload of a running hub. Returns the config text written.
fn apply(
    paths: &Paths,
    before: &Snapshot,
    decided: &Decided,
    notes: &mut Vec<String>,
) -> Result<String, Failure> {
    let mut text = decided.text.clone();
    if let Some(v) = &decided.voice {
        text = super::setup_voice::apply(v, text).map_err(Failure::Refused)?;
    }
    if let Some(h) = &decided.home {
        block_on(h.apply()).map_err(Failure::Refused)?;
    }
    config::parse(&text).map_err(|e| {
        Failure::Refused(format!(
            "the result would not be a valid config: {}",
            config::describe(&e)
        ))
    })?;
    let changed = before.bytes.as_deref() != Some(text.as_bytes());
    if changed {
        file::publish(&paths.config_file, before, text.as_bytes()).map_err(Failure::Refused)?;
        notes.push(format!("written: {}", paths.config_file.display()));
    }
    match &decided.service {
        ServiceStep::Enable(layout) => {
            let config = config::parse(&text).unwrap_or_default();
            let (file, more) = block_on(super::install::enable_service(layout, paths, &config))
                .map_err(Failure::Refused)?;
            notes.push(format!("service written to {} and started", file.display()));
            notes.extend(more.into_iter().map(|n| format!("  {n}")));
            return Ok(text);
        }
        ServiceStep::Disable(layout) => {
            if let Some(file) =
                block_on(crate::sys::service::disable(layout)).map_err(Failure::Refused)?
            {
                notes.push(format!("service stopped and {} removed", file.display()));
            }
        }
        ServiceStep::Keep => {}
    }
    if changed && let Ok(mut hub) = super::client::Client::connect(&paths.socket) {
        match hub.call(method::CONFIG_RELOAD, json!({}), CALL_TIMEOUT) {
            Ok(_) => notes.push("the running hub applied it".into()),
            Err(e) => notes.push(format!(
                "the running hub did not apply it ({e}); run `cataly config reload`"
            )),
        }
    }
    Ok(text)
}

/// The `--json` report.
fn report(
    paths: &Paths,
    before: &Snapshot,
    written: &[u8],
    applied: bool,
    decided: &Decided,
    notes: &[String],
) -> Value {
    let text = if applied {
        String::from_utf8_lossy(written).into_owned()
    } else {
        decided.text.clone()
    };
    let after = config::sha256_hex(text.as_bytes());
    let action = if before.bytes.is_none() {
        "create"
    } else if after == before.digest() {
        "keep"
    } else {
        "update"
    };
    let hub = super::client::Client::connect(&paths.socket)
        .ok()
        .and_then(|mut c| c.call(method::STATUS, json!({}), CALL_TIMEOUT).ok())
        .and_then(|v| serde_json::from_value::<Status>(v).ok());
    let summary: Vec<Value> = decided
        .items
        .iter()
        .map(|i| json!({ "item": i.what, "value": i.value, "change": i.change }))
        .collect();
    json!({
        "file": paths.config_file.display().to_string(),
        "action": action,
        "applied": applied,
        "before": before.digest(),
        "after": after,
        "valid": config::parse(&text)
            .map_or_else(|e| Value::String(config::describe(&e)), |_| Value::Bool(true)),
        "summary": summary,
        "backup": decided.home.as_ref().map(super::home::Home::report),
        "sources": sources(paths, &text, hub.as_ref(), &after),
        "notes": notes,
    })
}

/// The snapshot of the config file and its text (a new file's header when there is none).
pub(super) fn load(paths: &Paths) -> Result<(Snapshot, String), Failure> {
    let path = &paths.config_file;
    let before = snapshot(path).map_err(Failure::Refused)?;
    let text = match &before.bytes {
        Some(b) => String::from_utf8(b.clone())
            .map_err(|_| Failure::Refused(format!("{} is not UTF-8", path.display())))?,
        None => NEW_FILE.to_string(),
    };
    Ok((before, text))
}

/// Writes one setting, already rendered as TOML, outside a setup run (`cataly service enable` pins
/// `[omp] path` and sets `[setup] service` back to `true`), under the same snapshot, validity,
/// atomic-write and read-back rules.
pub(super) fn write_one(
    paths: &Paths,
    section: &str,
    key: &str,
    rendered: &str,
) -> Result<(), String> {
    file::edit(&paths.config_file, NEW_FILE, |text| {
        Ok(set_rendered(text, section, key, rendered))
    })
    .map(drop)
}

/// Sets managed settings by their flags (`--lead-model`, `--fallback-chain`…), checked as a setup
/// run checks them, outside a setup run: the lead's owner-bound `model.set` writes through here.
pub(crate) fn set_managed(paths: &Paths, values: &[(&str, &str)]) -> Result<(), String> {
    file::edit(&paths.config_file, NEW_FILE, |text| {
        let mut text = text.to_string();
        for (flag, v) in values {
            let managed = MANAGED
                .iter()
                .find(|m| m.2 == *flag)
                .ok_or_else(|| format!("{flag} is not a setting setup manages"))?;
            text = set_value(&text, *managed, v).map_err(|f| match f {
                Failure::Usage(m) | Failure::Refused(m) | Failure::Status(_, m) => m,
                Failure::Client(e) => e.to_string(),
            })?;
        }
        Ok(text)
    })
    .map(drop)
}

/// Sets the managed settings the flags name (a new file gets the ones OMP and the hub need).
pub(super) fn managed(p: &Parsed, mut text: String, creating: bool) -> Result<String, Failure> {
    for (section, key, flag) in MANAGED {
        let value = match (p.value(flag), creating, section) {
            (Some(v), _, _) => Some(v.to_string()),
            // A new file gets the managed settings OMP and the hub need, with their defaults.
            (None, true, "hub") => Some("info".to_string()),
            (None, true, "omp") => Some("omp".to_string()),
            _ => None,
        };
        if let Some(v) = value {
            text = set_value(&text, (section, key, flag), &v)?;
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_file_with_a_setting_is_valid() {
        assert!(config::parse(&set_key(NEW_FILE, "hub", "log_level", "info")).is_ok());
    }
}
