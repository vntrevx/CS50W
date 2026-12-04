//! The owner's TOML configuration (WS req. 79-82, OJ req. 2): `[hub]`, `[omp]`, `[web]`,
//! `[outgoing]`, `[limits]`, `[health]`, `[destinations.<name>]` and `[jobs.<name>]`. Validation is
//! strict and every error names its setting path. A missing file means built-in defaults; an invalid
//! file is never applied. A config written for the Discord relay is refused with the way out:
//! `cataly config migrate` previews the web equivalent ([`migrate`]).

pub(crate) mod coord;
pub(crate) mod file;
pub(crate) mod lanes;
pub(crate) mod migrate;
pub(crate) mod ops;
pub(crate) mod owner;
pub(crate) mod relays;
pub(crate) mod release;
pub(crate) mod session;
pub(crate) mod voice;
pub(crate) mod workers;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use toml::{Table, Value};

use crate::jobs::cron::{self, Cron};
use crate::jobs::event::{EventKind, Template, Templates};
use crate::log::Level;
use crate::relay::text::Checks;
pub(crate) use owner::Owner;

/// Largest config file accepted.
const FILE_MAX: u64 = 1024 * 1024;
/// The built-in destination that keeps events locally (store and event log only).
pub(crate) const LOG_DESTINATION: &str = "log";
/// The built-in destination for the owner's home room: the web inbox's home room, else the
/// Telegram group (and topic) or DM. Not a valid configured name, so it cannot clash with one.
pub(crate) const HOME_DESTINATION: &str = "@home";
/// The web inbox room [`HOME_DESTINATION`] names, where the lead's questions and notices go.
pub(crate) const WEB_HOME_ROOM: &str = "home";
/// What a config written for the removed Discord relay is told.
pub(crate) const DISCORD_REMOVED: &str =
    "Discord is not part of Cataly Web; `cataly config migrate` previews the web settings for it";
const PROBE_MIN: Duration = Duration::from_secs(30);
const DAY: Duration = Duration::from_hours(24);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Account-limits cache period: default and minimum (WS req. 38).
const LIMITS_CACHE: Duration = Duration::from_mins(5);
const LIMITS_CACHE_MIN: Duration = Duration::from_mins(1);

/// A validated configuration.
#[derive(Debug, Clone)]
pub(crate) struct Config {
    pub(crate) hub: HubSettings,
    pub(crate) omp: OmpSettings,
    pub(crate) web: WebSettings,
    pub(crate) telegram: relays::TelegramSettings,
    pub(crate) slack: relays::SlackSettings,
    pub(crate) context: relays::ContextSettings,
    pub(crate) outgoing: Checks,
    pub(crate) limits: LimitsSettings,
    pub(crate) health: HealthSettings,
    pub(crate) sessions: session::SessionSettings,
    pub(crate) lead: Option<session::LeadSettings>,
    pub(crate) fallback: session::FallbackSettings,
    pub(crate) lanes: lanes::LaneSettings,
    pub(crate) coord: coord::CoordSettings,
    pub(crate) update: release::UpdateSettings,
    pub(crate) ops: ops::OpsSettings,
    pub(crate) setup: SetupSettings,
    pub(crate) destinations: BTreeMap<String, Destination>,
    pub(crate) jobs: BTreeMap<String, Arc<Job>>,
    pub(crate) voice: voice::VoiceConfig,
    pub(crate) transcribe: voice::TranscribeSettings,
    /// `[workers.<name>]`: machines that run lanes for this hub.
    pub(crate) workers: BTreeMap<String, workers::WorkerSettings>,
    /// Settings of removed features still in the file, by path: accepted and ignored.
    pub(crate) retired: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hub: HubSettings {
                log_level: Level::Info,
                language: Language::Korean,
            },
            omp: OmpSettings { path: "omp".into() },
            web: WebSettings::default(),
            telegram: relays::TelegramSettings::default(),
            slack: relays::SlackSettings::default(),
            context: relays::ContextSettings::default(),
            update: release::UpdateSettings::default(),
            ops: ops::OpsSettings::default(),
            setup: SetupSettings::default(),
            outgoing: Checks::default(),
            limits: LimitsSettings {
                enabled: false,
                cache: LIMITS_CACHE,
                warn_percent: None,
            },
            health: HealthSettings::default(),
            sessions: session::SessionSettings::default(),
            lead: None,
            fallback: session::FallbackSettings::default(),
            lanes: lanes::LaneSettings::default(),
            coord: coord::CoordSettings::default(),
            destinations: BTreeMap::new(),
            jobs: BTreeMap::new(),
            voice: voice::VoiceConfig::default(),
            transcribe: voice::TranscribeSettings::default(),
            retired: Vec::new(),
            workers: BTreeMap::new(),
        }
    }
}

/// `[hub]`.
#[derive(Debug, Clone)]
pub(crate) struct HubSettings {
    pub(crate) log_level: Level,
    /// The owner's one language for every fixed owner-facing text (DESIGN 12.2 A19).
    pub(crate) language: Language,
}

/// The owner's language (DESIGN 12.2 A19): the default wording of owner-facing notices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Language {
    Korean,
    English,
}

/// `[setup]`: what `cataly setup` remembers between runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SetupSettings {
    /// Off once the owner turned the home backup off; a plain re-run then leaves it off.
    pub(crate) backup: bool,
    /// Off once the owner turned the user service off; a plain re-run then leaves it off.
    pub(crate) service: bool,
}

impl Default for SetupSettings {
    fn default() -> Self {
        Self {
            backup: true,
            service: true,
        }
    }
}

/// `[omp]`: the executable, an absolute path or a name looked up on `PATH` (HOST req. 17).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OmpSettings {
    pub(crate) path: String,
}

/// `[web]`: the owner's web inbox, reached through the authenticated gate. Question and approval
/// rules (DISC-OUT req. 74, 78, 81; DESIGN 12.2 A17, A18) and the owner's away time (OJ req. 50).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WebSettings {
    /// The home destination is the web inbox's [`WEB_HOME_ROOM`]. Default on, unless the config
    /// has a Telegram owner: then the home stays Telegram's, as before the web inbox.
    pub(crate) home: bool,
    /// Owner approval of OMP permission requests from the web inbox (off by default, A18).
    pub(crate) remote_approvals: bool,
    /// Let a newly opened, allowlisted OMP question take its explicit recommendation (default off).
    pub(crate) form_auto_answer: bool,
    /// Delay before an eligible opted-in question takes its recommended choice.
    pub(crate) form_default_after: Duration,
    /// The owner counts as back when his message comes this long after his previous one (OJ req. 50).
    pub(crate) away: Duration,
}

impl Default for WebSettings {
    fn default() -> Self {
        Self {
            home: true,
            remote_approvals: false,
            form_auto_answer: false,
            form_default_after: Duration::from_mins(3),
            away: Duration::from_hours(3),
        }
    }
}

/// What `cataly config check` says about an obsolete key at `path`.
pub(crate) fn obsolete_notice(path: &str) -> String {
    format!("{path} no longer does anything and can be deleted")
}

/// What `cataly config check` says about a setting of a removed feature at `path`.
pub(crate) fn retired_notice(path: &str) -> String {
    format!("{path} belongs to a removed feature: it is ignored and can be deleted")
}

impl Config {
    /// The obsolete `hold` keys still in quota job sections, by setting path (`jobs.<name>.hold`).
    /// They are accepted and ignored.
    pub(crate) fn obsolete_hold(&self) -> Vec<String> {
        self.jobs
            .values()
            .filter(|j| matches!(&j.work, Work::Owner(Owner::Quota(q)) if q.obsolete_hold))
            .map(|j| format!("jobs.{}.hold", j.name))
            .collect()
    }

    /// The lead answers with its tool only (`[lead] answers = "tool"`).
    pub(crate) fn tool_answers(&self) -> bool {
        self.lead
            .as_ref()
            .is_some_and(|l| l.answers == session::Answers::Tool)
    }

    /// The lead takes the owner's messages in lanes' threads too (`[lead] lane_threads = "lead"`).
    pub(crate) fn lead_takes_lane_threads(&self) -> bool {
        self.lead
            .as_ref()
            .is_some_and(|l| l.lane_threads == session::LaneThreads::Lead)
    }

    /// A destination by name; [`HOME_DESTINATION`] is the owner's home room when one is set.
    pub(crate) fn destination(&self, name: &str) -> Option<Destination> {
        if name != HOME_DESTINATION {
            return self.destinations.get(name).cloned();
        }
        if self.web.home {
            return Some(Destination::Web {
                room: WEB_HOME_ROOM.to_string(),
            });
        }
        let owner = self.telegram.owner?;
        Some(match self.telegram.group {
            Some(group) => Destination::Telegram {
                chat: group,
                topic: self.telegram.topic,
            },
            None => Destination::Telegram {
                chat: owner,
                topic: None,
            },
        })
    }
}

/// `[limits]`: the account-limits view (WS req. 37-38, 81).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LimitsSettings {
    pub(crate) enabled: bool,
    pub(crate) cache: Duration,
    pub(crate) warn_percent: Option<u8>,
}

/// `[health]`: check names left out of the report's status (WS req. 78).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HealthSettings {
    pub(crate) ignore: Vec<String>,
}

/// Where events can go besides the store and the event log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Destination {
    /// A local command run with the event as JSON in `CATALY_EVENT`.
    Command { argv: Vec<String> },
    /// A room of the owner's web inbox: a durable notice there.
    Web { room: String },
    /// A Telegram chat, optionally one forum topic of it.
    Telegram { chat: i64, topic: Option<i64> },
    /// A Slack conversation, `<workspace>/<conversation>` (SLACK-04), optionally one thread of it.
    Slack {
        channel: String,
        thread: Option<String>,
    },
}

/// One configured job.
#[derive(Debug, Clone)]
pub(crate) struct Job {
    pub(crate) name: String,
    pub(crate) enabled: bool,
    pub(crate) dry_run: bool,
    pub(crate) destinations: Vec<String>,
    pub(crate) templates: Templates,
    /// The command's time limit, or the owner kind's per-tick deadline.
    pub(crate) timeout: Duration,
    pub(crate) trigger: Trigger,
    pub(crate) work: Work,
}

/// What a job does when it runs.
#[derive(Debug, Clone)]
pub(crate) enum Work {
    /// Timed and condition jobs: one owner command.
    Command { argv: Vec<String>, cwd: PathBuf },
    /// A built-in owner job kind.
    Owner(Owner),
}

impl Job {
    /// The kind name shown and stored: `cron`, `once`, `probe`, or the owner kind.
    pub(crate) fn kind(&self) -> &'static str {
        match &self.work {
            Work::Command { .. } => self.trigger.kind(),
            Work::Owner(owner) => owner.name(),
        }
    }
}

/// What makes a job run.
#[derive(Debug, Clone)]
pub(crate) enum Trigger {
    Cron {
        cron: Cron,
        expr: String,
        zone: TimeZone,
        zone_name: String,
    },
    Once {
        at: Timestamp,
    },
    Probe {
        every: Duration,
        fire: Fire,
        skip_identical: bool,
    },
    /// Owner job kinds: a tick every interval, the first at registration.
    Every {
        every: Duration,
    },
}

/// When a condition job fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fire {
    /// On the first success after a failure (a new job starts primed).
    Change,
    /// On every success.
    Every,
}

impl Trigger {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Cron { .. } => "cron",
            Self::Once { .. } => "once",
            Self::Probe { .. } => "probe",
            Self::Every { .. } => "every",
        }
    }

    /// The interval of interval-driven jobs (condition jobs and owner kinds).
    pub(crate) fn every(&self) -> Option<Duration> {
        match self {
            Self::Probe { every, .. } | Self::Every { every } => Some(*every),
            Self::Cron { .. } | Self::Once { .. } => None,
        }
    }

    /// Canonical text; a change of it restarts the job's schedule.
    pub(crate) fn canonical(&self) -> String {
        match self {
            Self::Cron {
                expr, zone_name, ..
            } => format!("cron {expr} {zone_name}"),
            Self::Once { at } => format!("once {at}"),
            Self::Probe { every, .. } => format!("probe every {}s", every.as_secs()),
            Self::Every { every } => format!("every {}s", every.as_secs()),
        }
    }
}

/// One validation error with the setting path it concerns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfigError {
    pub(crate) path: String,
    pub(crate) message: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

/// All errors of one file, joined for display.
pub(crate) fn describe(errors: &[ConfigError]) -> String {
    errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// SHA-256 (hex) of the config file's bytes; `None` when it is missing or unreadable.
pub(crate) fn file_digest(path: &Path) -> Option<String> {
    let bytes = crate::sys::fs::read_private(path, FILE_MAX).ok()??;
    Some(sha256_hex(&bytes))
}

/// Lower-case hex SHA-256.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    crate::sys::hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

/// Reads and validates the file; a missing file yields the defaults.
pub(crate) fn load(path: &Path) -> Result<Config, Vec<ConfigError>> {
    let file_error = |message: String| {
        vec![ConfigError {
            path: path.display().to_string(),
            message,
        }]
    };
    match crate::sys::fs::read_private(path, FILE_MAX) {
        Ok(None) => Ok(Config::default()),
        Ok(Some(bytes)) => {
            let text = String::from_utf8(bytes).map_err(|_| file_error("not UTF-8".into()))?;
            parse(&text)
        }
        Err(e) => Err(file_error(e.to_string())),
    }
}

/// Validates TOML text.
pub(crate) fn parse(text: &str) -> Result<Config, Vec<ConfigError>> {
    let table: Table = toml::from_str(text).map_err(|e| {
        vec![ConfigError {
            path: "(file)".into(),
            message: e.to_string().replace('\n', " ").trim().to_string(),
        }]
    })?;
    let mut errors = Vec::new();
    let mut root = Section::new(String::new(), &table);
    let mut config = Config::default();
    if let Some(mut hub) = root.table(&mut errors, "hub") {
        if let Some(level) = hub.string(&mut errors, "log_level") {
            match Level::parse(level) {
                Some(l) => config.hub.log_level = l,
                None => {
                    errors.push(hub.error("log_level", "expected one of error, warn, info, debug"));
                }
            }
        }
        match hub.string(&mut errors, "language") {
            None => {}
            Some("ko") => config.hub.language = Language::Korean,
            Some("en") => config.hub.language = Language::English,
            Some(_) => errors.push(hub.error("language", "expected \"ko\" or \"en\"")),
        }
        hub.finish(&mut errors);
    }
    if let Some(mut setup) = root.table(&mut errors, "setup") {
        config.setup.backup = setup.bool(&mut errors, "backup").unwrap_or(true);
        config.setup.service = setup.bool(&mut errors, "service").unwrap_or(true);
        setup.finish(&mut errors);
    }
    sections(&mut errors, &mut root, &mut config);
    if let Some(mut dests) = root.table(&mut errors, "destinations") {
        for (name, value) in dests.entries() {
            let path = dests.child(name);
            if let Some(d) = destination(&mut errors, &path, name, value) {
                config.destinations.insert(name.clone(), d);
            }
        }
    }
    ops::parse(
        &mut errors,
        &mut root,
        &config.destinations,
        &mut config.ops,
    );
    for name in config.update.destinations.iter().flatten() {
        if !config.destinations.contains_key(name) {
            errors.push(ConfigError {
                path: "update.destinations".into(),
                message: format!("unknown destination '{name}'"),
            });
        }
    }
    if let Some(mut jobs) = root.table(&mut errors, "jobs") {
        for (name, value) in jobs.entries() {
            let path = jobs.child(name);
            if let Some(j) = job(&mut errors, &path, name, value, &config.destinations) {
                config.jobs.insert(name.clone(), Arc::new(j));
            }
        }
    }
    root.finish(&mut errors);
    if errors.is_empty() {
        Ok(config)
    } else {
        Err(errors)
    }
}

/// Job and destination names: 1 to 128 of letters, digits, dot, at sign, underscore or hyphen,
/// starting with a letter or digit (WS req. 50).
pub(crate) fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '@' | '_' | '-'))
}

fn destination(
    errors: &mut Vec<ConfigError>,
    path: &str,
    name: &str,
    value: &Value,
) -> Option<Destination> {
    if !valid_name(name) || name == LOG_DESTINATION {
        errors.push(ConfigError {
            path: path.into(),
            message: "invalid or reserved destination name".into(),
        });
        return None;
    }
    let Some(table) = value.as_table() else {
        errors.push(ConfigError {
            path: path.into(),
            message: "expected a table".into(),
        });
        return None;
    };
    let mut s = Section::new(path.to_string(), table);
    let kind = s.required_string(errors, "kind");
    let dest = match kind {
        Some("command") => s
            .argv(errors, "argv")
            .map(|argv| Destination::Command { argv }),
        Some("web") => {
            let room = s.string(errors, "room").unwrap_or(name);
            if valid_name(room) {
                Some(Destination::Web {
                    room: room.to_string(),
                })
            } else {
                errors.push(s.error(
                    "room",
                    "rooms are 1-128 letters, digits, '.', '@', '_' or '-', starting with a letter or digit",
                ));
                None
            }
        }
        Some("discord") => {
            // Its keys are not read: the one error says what to do instead.
            s.used.extend(s.table.keys().map(String::as_str));
            errors.push(s.error("kind", DISCORD_REMOVED));
            None
        }
        Some("telegram") => {
            if s.get("chat").is_none() {
                errors.push(s.error("chat", "required"));
            }
            let chat = relays::tg_id(errors, &mut s, "chat");
            let topic = relays::tg_id(errors, &mut s, "topic").and_then(|n| {
                let ok = (1..=i64::from(i32::MAX)).contains(&n);
                if !ok {
                    errors.push(s.error("topic", "a topic is a positive number"));
                }
                ok.then_some(n)
            });
            chat.map(|chat| Destination::Telegram { chat, topic })
        }
        Some("slack") => {
            let channel = s.required_string(errors, "channel").and_then(|c| {
                let ok = crate::relay::slack::destination(c).is_some();
                if !ok {
                    errors.push(s.error(
                        "channel",
                        "expected <workspace>/<conversation>, such as T0123ABCD/C0456EFGH",
                    ));
                }
                ok.then(|| c.to_string())
            });
            let thread = s.string(errors, "thread").and_then(|t| {
                let ok = crate::relay::slack::valid_ts(t);
                if !ok {
                    errors.push(s.error(
                        "thread",
                        "expected a message timestamp such as 1700000000.000100",
                    ));
                }
                ok.then(|| t.to_string())
            });
            channel.map(|channel| Destination::Slack { channel, thread })
        }
        Some(other) => {
            errors.push(s.error(
                "kind",
                &format!(
                    "unknown destination kind '{other}' (this build knows: command, web, telegram, slack)"
                ),
            ));
            None
        }
        None => None,
    };
    s.finish(errors);
    dest
}

/// `[omp]`, `[web]`, `[outgoing]`, `[limits]` and `[health]`.
fn sections(errors: &mut Vec<ConfigError>, root: &mut Section<'_>, config: &mut Config) {
    if let Some(mut omp) = root.table(errors, "omp") {
        if let Some(path) = omp.string(errors, "path") {
            if path.is_empty() || (path.contains('/') && !Path::new(path).is_absolute()) {
                errors.push(omp.error("path", "expected an absolute path or a command name"));
            } else {
                config.omp.path = path.to_string();
            }
        }
        omp.finish(errors);
    }
    if root.get("discord").is_some() {
        errors.push(ConfigError {
            path: "discord".into(),
            message: DISCORD_REMOVED.into(),
        });
    }
    let web_home = web(errors, root, &mut config.web);
    if let Some(mut o) = root.table(errors, "outgoing") {
        config.outgoing.placeholders = o.strings(errors, "placeholder_words").unwrap_or_default();
        for (i, c) in o
            .strings(errors, "banned_characters")
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            let mut chars = c.chars();
            match (chars.next(), chars.next()) {
                (Some(one), None) => config.outgoing.banned.push(one),
                _ => errors.push(ConfigError {
                    path: format!("{}[{i}]", o.child("banned_characters")),
                    message: "expected exactly one character".into(),
                }),
            }
        }
        o.finish(errors);
    }
    if let Some(mut l) = root.table(errors, "limits") {
        config.limits.enabled = l.bool(errors, "enabled").unwrap_or(false);
        if let Some(cache) = l.duration(errors, "cache", LIMITS_CACHE_MIN, DAY) {
            config.limits.cache = cache;
        }
        config.limits.warn_percent = l
            .integer(errors, "warn_percent", 1, 100)
            .and_then(|p| u8::try_from(p).ok());
        l.finish(errors);
    }
    if let Some(mut h) = root.table(errors, "health") {
        config.health.ignore = h.strings(errors, "ignore").unwrap_or_default();
        h.finish(errors);
    }
    session::parse(
        errors,
        root,
        &mut config.sessions,
        &mut config.lead,
        &mut config.fallback,
    );
    lanes::parse(errors, root, &mut config.lanes, &mut config.retired);
    coord::parse(errors, root, &mut config.coord, &mut config.retired);
    relays::parse(
        errors,
        root,
        &mut config.telegram,
        &mut config.slack,
        &mut config.context,
    );
    release::parse(errors, root, &mut config.update);
    config.web.home = web_home.unwrap_or(config.telegram.owner.is_none());
    config.voice = voice::parse(errors, root);
    voice::parse_transcribe(errors, root, &mut config.transcribe);
    workers::parse(errors, root, &mut config.workers);
}

fn job(
    errors: &mut Vec<ConfigError>,
    path: &str,
    name: &str,
    value: &Value,
    destinations: &BTreeMap<String, Destination>,
) -> Option<Job> {
    if !valid_name(name) {
        errors.push(ConfigError {
            path: path.into(),
            message: "job names are 1-128 letters, digits, '.', '@', '_' or '-', starting with a letter or digit"
                .into(),
        });
        return None;
    }
    let Some(table) = value.as_table() else {
        errors.push(ConfigError {
            path: path.into(),
            message: "expected a table".into(),
        });
        return None;
    };
    let before = errors.len();
    let mut s = Section::new(path.to_string(), table);
    let kind = s.required_string(errors, "kind");
    let (trigger, work, default_timeout) = match kind {
        Some(k @ ("cron" | "once" | "probe")) => {
            let trigger = match k {
                "cron" => cron_trigger(errors, &mut s),
                "once" => once_trigger(errors, &mut s),
                _ => probe_trigger(errors, &mut s),
            };
            let argv = s.argv(errors, "argv");
            let cwd = s.required_string(errors, "cwd").map(PathBuf::from);
            if cwd.as_ref().is_some_and(|c| !c.is_absolute()) {
                errors.push(s.error("cwd", "must be an absolute path"));
            }
            let work = argv.zip(cwd).map(|(argv, cwd)| Work::Command { argv, cwd });
            (trigger, work, DEFAULT_TIMEOUT)
        }
        Some(other) => match owner::parse(other, errors, &mut s) {
            Some(parsed) => (
                Some(Trigger::Every {
                    every: parsed.every,
                }),
                Some(Work::Owner(parsed.owner)),
                parsed.timeout,
            ),
            None if owner::is_kind(other) => (None, None, DEFAULT_TIMEOUT),
            None => {
                errors.push(s.error(
                    "kind",
                    &format!(
                        "unknown job kind '{other}' (this build knows: cron, once, probe, {})",
                        owner::KIND_NAMES.join(", ")
                    ),
                ));
                (None, None, DEFAULT_TIMEOUT)
            }
        },
        None => (None, None, DEFAULT_TIMEOUT),
    };
    let enabled = s.bool(errors, "enabled").unwrap_or(true);
    let dry_run = s.bool(errors, "dry_run").unwrap_or(false);
    let timeout = s
        .duration(errors, "timeout", Duration::from_secs(1), DAY)
        .unwrap_or(default_timeout);
    let dests = s.strings(errors, "destinations").unwrap_or_default();
    for (i, d) in dests.iter().enumerate() {
        if d != LOG_DESTINATION && !destinations.contains_key(d) {
            errors.push(ConfigError {
                path: format!("{path}.destinations[{i}]"),
                message: format!("unknown destination '{d}'"),
            });
        }
    }
    let templates = match (&trigger, &work) {
        (Some(t), Some(w)) => templates(errors, &mut s, allowed_events(t, w)),
        _ => Vec::new(),
    };
    s.finish(errors);
    if errors.len() > before {
        return None;
    }
    Some(Job {
        name: name.to_string(),
        enabled,
        dry_run,
        destinations: dests.into_iter().filter(|d| d != LOG_DESTINATION).collect(),
        templates,
        timeout,
        trigger: trigger?,
        work: work?,
    })
}

/// Event kinds a job may emit, so templates for any other kind are refused.
fn allowed_events(trigger: &Trigger, work: &Work) -> &'static [EventKind] {
    match (trigger, work) {
        (_, Work::Owner(owner)) => owner.events(),
        (Trigger::Probe { .. }, _) => &[
            EventKind::ProbeFired,
            EventKind::ProbeError,
            EventKind::ProbeRecovered,
            EventKind::RunBroken,
        ],
        _ => &[
            EventKind::RunDone,
            EventKind::RunSkipped,
            EventKind::RunBroken,
        ],
    }
}

fn cron_trigger(errors: &mut Vec<ConfigError>, s: &mut Section<'_>) -> Option<Trigger> {
    let expr = s.required_string(errors, "cron");
    let zone_name = s.required_string(errors, "zone");
    let cron = expr.and_then(|e| {
        cron::parse(e)
            .map_err(|m| errors.push(s.error("cron", &m)))
            .ok()
    });
    let zone = zone_name.and_then(|z| {
        TimeZone::get(z)
            .map_err(|_| errors.push(s.error("zone", &format!("unknown IANA time zone '{z}'"))))
            .ok()
    });
    let (cron, zone, expr, zone_name) = (cron?, zone?, expr?, zone_name?);
    if cron.next_after(&zone, Timestamp::now()).is_none() {
        errors.push(s.error("cron", "never fires"));
        return None;
    }
    Some(Trigger::Cron {
        cron,
        expr: expr.to_string(),
        zone,
        zone_name: zone_name.to_string(),
    })
}

fn once_trigger(errors: &mut Vec<ConfigError>, s: &mut Section<'_>) -> Option<Trigger> {
    let text = s.required_string(errors, "at")?;
    let has_seconds = text
        .split_once('T')
        .and_then(|(_, time)| time.get(..8))
        .is_some_and(|hms| {
            hms.as_bytes().get(2) == Some(&b':') && hms.as_bytes().get(5) == Some(&b':')
        });
    match text.parse::<Timestamp>() {
        Ok(at) if has_seconds => Some(Trigger::Once { at }),
        _ => {
            errors.push(s.error(
                "at",
                "expected an instant with seconds and an offset, like 2026-12-01T09:00:00Z",
            ));
            None
        }
    }
}

fn probe_trigger(errors: &mut Vec<ConfigError>, s: &mut Section<'_>) -> Option<Trigger> {
    let every = s.duration(errors, "every", PROBE_MIN, DAY);
    if every.is_none() && s.get("every").is_none() {
        errors.push(s.error("every", "required"));
    }
    let fire = match s.string(errors, "fire") {
        None | Some("change") => Fire::Change,
        Some("every") => Fire::Every,
        Some(_) => {
            errors.push(s.error("fire", "expected 'change' or 'every'"));
            Fire::Change
        }
    };
    let skip_identical = s.bool(errors, "skip_identical").unwrap_or(false);
    Some(Trigger::Probe {
        every: every?,
        fire,
        skip_identical,
    })
}

fn templates(
    errors: &mut Vec<ConfigError>,
    s: &mut Section<'_>,
    allowed: &[EventKind],
) -> Templates {
    let Some(mut t) = s.table(errors, "templates") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, value) in t.entries() {
        let path = t.child(key);
        let Some(kind) = EventKind::from_name(key).filter(|k| allowed.contains(k)) else {
            let names: Vec<&str> = allowed.iter().map(|k| k.name()).collect();
            errors.push(ConfigError {
                path,
                message: format!("not an event of this job (known: {})", names.join(", ")),
            });
            continue;
        };
        match value.as_str().map(|text| Template::parse(text, kind)) {
            Some(Ok(template)) => out.push((kind, template)),
            Some(Err(message)) => errors.push(ConfigError { path, message }),
            None => errors.push(ConfigError {
                path,
                message: "expected a string".into(),
            }),
        }
    }
    out
}

/// `[web]`. Returns `home` when the file sets it; its default depends on `[telegram]`.
fn web(
    errors: &mut Vec<ConfigError>,
    root: &mut Section<'_>,
    out: &mut WebSettings,
) -> Option<bool> {
    let mut w = root.table(errors, "web")?;
    let home = w.bool(errors, "home");
    if let Some(on) = w.bool(errors, "remote_approvals") {
        out.remote_approvals = on;
    }
    if let Some(on) = w.bool(errors, "form_auto_answer") {
        out.form_auto_answer = on;
    }
    if let Some(after) = w.duration(
        errors,
        "form_default_after",
        Duration::from_secs(1),
        Duration::from_hours(1),
    ) {
        out.form_default_after = after;
    }
    if let Some(away) = w.duration(
        errors,
        "away",
        Duration::from_secs(1),
        Duration::from_hours(720),
    ) {
        out.away = away;
    }
    w.finish(errors);
    home
}

/// Parses `30s`, `5m`, `2h`, `1d` and sums like `1h30m`.
pub(crate) fn parse_duration(text: &str) -> Option<Duration> {
    let mut total: u64 = 0;
    let mut number: Option<u64> = None;
    for c in text.chars() {
        if let Some(d) = c.to_digit(10) {
            number = Some(
                number
                    .unwrap_or(0)
                    .checked_mul(10)?
                    .checked_add(u64::from(d))?,
            );
            continue;
        }
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return None,
        };
        total = total.checked_add(number.take()?.checked_mul(unit)?)?;
    }
    if number.is_some() || text.is_empty() {
        return None;
    }
    Some(Duration::from_secs(total))
}

/// A table being read, tracking which keys were used so the rest can be refused.
struct Section<'a> {
    path: String,
    table: &'a Table,
    used: Vec<&'a str>,
}

impl<'a> Section<'a> {
    fn new(path: String, table: &'a Table) -> Self {
        Self {
            path,
            table,
            used: Vec::new(),
        }
    }

    fn child(&self, key: &str) -> String {
        if self.path.is_empty() {
            key.to_string()
        } else {
            format!("{}.{key}", self.path)
        }
    }

    fn error(&self, key: &str, message: &str) -> ConfigError {
        ConfigError {
            path: self.child(key),
            message: message.to_string(),
        }
    }

    fn get(&mut self, key: &str) -> Option<&'a Value> {
        let (k, v) = self.table.get_key_value(key)?;
        self.used.push(k.as_str());
        Some(v)
    }

    /// A setting of a removed feature: accepted whatever it holds, ignored, its path noted.
    fn retired(&mut self, key: &str, out: &mut Vec<String>) {
        if self.get(key).is_some() {
            out.push(self.child(key));
        }
    }

    /// Every entry, all counted as used.
    fn entries(&mut self) -> Vec<(&'a String, &'a Value)> {
        let all: Vec<_> = self.table.iter().collect();
        self.used.extend(all.iter().map(|(k, _)| k.as_str()));
        all
    }

    fn typed<T>(
        &mut self,
        errors: &mut Vec<ConfigError>,
        key: &str,
        what: &str,
        f: impl Fn(&'a Value) -> Option<T>,
    ) -> Option<T> {
        let value = self.get(key)?;
        let out = f(value);
        if out.is_none() {
            errors.push(self.error(key, &format!("expected {what}")));
        }
        out
    }

    fn string(&mut self, errors: &mut Vec<ConfigError>, key: &str) -> Option<&'a str> {
        self.typed(errors, key, "a string", Value::as_str)
    }

    fn required_string(&mut self, errors: &mut Vec<ConfigError>, key: &str) -> Option<&'a str> {
        if self.table.get(key).is_none() {
            errors.push(self.error(key, "required"));
            return None;
        }
        self.string(errors, key)
    }

    fn bool(&mut self, errors: &mut Vec<ConfigError>, key: &str) -> Option<bool> {
        self.typed(errors, key, "true or false", Value::as_bool)
    }

    fn integer(
        &mut self,
        errors: &mut Vec<ConfigError>,
        key: &str,
        min: i64,
        max: i64,
    ) -> Option<i64> {
        let n = self.typed(errors, key, "a whole number", Value::as_integer)?;
        if (min..=max).contains(&n) {
            Some(n)
        } else {
            errors.push(self.error(key, &format!("must be between {min} and {max}")));
            None
        }
    }

    /// An array of tables, each as its own section with path `key[i]`.
    fn tables(&mut self, errors: &mut Vec<ConfigError>, key: &str) -> Option<Vec<Section<'a>>> {
        let path = self.child(key);
        let items = self.typed(errors, key, "a list of tables", Value::as_array)?;
        let mut out = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            match item.as_table() {
                Some(t) => out.push(Section::new(format!("{path}[{i}]"), t)),
                None => errors.push(ConfigError {
                    path: format!("{path}[{i}]"),
                    message: "expected a table".into(),
                }),
            }
        }
        Some(out)
    }

    fn strings(&mut self, errors: &mut Vec<ConfigError>, key: &str) -> Option<Vec<String>> {
        self.typed(errors, key, "a list of strings", |v| {
            v.as_array()?
                .iter()
                .map(|i| i.as_str().map(str::to_string))
                .collect()
        })
    }

    fn argv(&mut self, errors: &mut Vec<ConfigError>, key: &str) -> Option<Vec<String>> {
        if self.table.get(key).is_none() {
            errors.push(self.error(key, "required"));
            return None;
        }
        let argv = self.strings(errors, key)?;
        if argv.is_empty() || argv.iter().any(String::is_empty) {
            errors.push(self.error(key, "expected a non-empty list of non-empty strings"));
            return None;
        }
        Some(argv)
    }

    fn duration(
        &mut self,
        errors: &mut Vec<ConfigError>,
        key: &str,
        min: Duration,
        max: Duration,
    ) -> Option<Duration> {
        let text = self.typed(
            errors,
            key,
            "a duration string like \"30s\", \"5m\" or \"1h30m\"",
            Value::as_str,
        )?;
        match parse_duration(text) {
            Some(d) if d >= min && d <= max => Some(d),
            Some(_) => {
                errors.push(self.error(
                    key,
                    &format!("must be between {}s and {}s", min.as_secs(), max.as_secs()),
                ));
                None
            }
            None => {
                errors.push(self.error(
                    key,
                    "expected a duration string like \"30s\", \"5m\" or \"1h30m\"",
                ));
                None
            }
        }
    }

    fn table(&mut self, errors: &mut Vec<ConfigError>, key: &str) -> Option<Section<'a>> {
        let path = self.child(key);
        let table = self.typed(errors, key, "a table", Value::as_table)?;
        Some(Section::new(path, table))
    }

    fn finish(self, errors: &mut Vec<ConfigError>) {
        for key in self.table.keys() {
            if !self.used.contains(&key.as_str()) {
                errors.push(self.error(key, "unknown setting"));
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const VALID: &str = r#"
[hub]
log_level = "debug"

[destinations.phone]
kind = "command"
argv = ["/bin/true"]

[jobs.nightly]
kind = "cron"
cron = "0 3 * * *"
zone = "Europe/Berlin"
argv = ["/bin/echo", "hi"]
cwd = "/tmp"
timeout = "10m"
destinations = ["phone", "log"]
templates = { "run.done" = "{job} done: {outcome}" }

[jobs.reminder]
kind = "once"
at = "2030-01-01T09:00:00Z"
argv = ["/bin/true"]
cwd = "/"

[jobs.site]
kind = "probe"
every = "1m"
fire = "every"
skip_identical = true
argv = ["/bin/true"]
cwd = "/"
dry_run = true
"#;

    fn errors(text: &str) -> Vec<String> {
        parse(text)
            .unwrap_err()
            .into_iter()
            .map(|e| e.to_string())
            .collect()
    }

    #[test]
    fn valid_config_parses() {
        let c = parse(VALID).unwrap();
        assert_eq!(c.hub.log_level, Level::Debug);
        assert_eq!(c.jobs.len(), 3);
        let nightly = &c.jobs["nightly"];
        assert_eq!(nightly.destinations, ["phone"]);
        assert_eq!(nightly.timeout, Duration::from_secs(600));
        assert_eq!(nightly.templates.len(), 1);
        assert_eq!(nightly.trigger.canonical(), "cron 0 3 * * * Europe/Berlin");
        assert!(matches!(
            c.jobs["site"].trigger,
            Trigger::Probe {
                fire: Fire::Every,
                skip_identical: true,
                ..
            }
        ));
        assert!(c.jobs["site"].dry_run);
        assert_eq!(c.jobs["reminder"].timeout, DEFAULT_TIMEOUT);
        assert_eq!(parse("").unwrap().jobs.len(), 0);
    }

    #[test]
    fn errors_name_the_setting_path() {
        let probe = "[jobs.p]\nkind = \"probe\"\nargv = [\"/bin/true\"]\ncwd = \"/\"\n";
        assert_eq!(
            errors(&format!("{probe}every = \"10s\"\n")),
            ["jobs.p.every: must be between 30s and 86400s"]
        );
        assert_eq!(
            errors(&format!("{probe}every = \"1m\"\nevry = 1\n")),
            ["jobs.p.evry: unknown setting"]
        );
        assert_eq!(
            errors(&format!(
                "{probe}every = \"1m\"\ndestinations = [\"pager\"]\n"
            )),
            ["jobs.p.destinations[0]: unknown destination 'pager'"]
        );
        let tpl = errors(&format!(
            "{probe}every = \"1m\"\ntemplates = {{ \"probe.fired\" = \"{{job}} {{nope}}\" }}\n"
        ));
        assert_eq!(tpl.len(), 1);
        assert!(
            tpl[0].starts_with("jobs.p.templates.probe.fired: unknown field '{nope}'"),
            "{tpl:?}"
        );
        assert_eq!(
            errors("[hub]\nlog_levle = \"x\"\n"),
            ["hub.log_levle: unknown setting"]
        );
        assert_eq!(errors("color = 1\n"), ["color: unknown setting"]);
        let cron = errors(
            "[jobs.c]\nkind = \"cron\"\ncron = \"* * ? * *\"\nzone = \"Mars/Base\"\nargv = [\"x\"]\ncwd = \"rel\"\n",
        );
        assert!(
            cron.contains(&"jobs.c.cron: day of month: '?' is not supported, use '*'".to_string()),
            "{cron:?}"
        );
        assert!(cron.contains(&"jobs.c.zone: unknown IANA time zone 'Mars/Base'".to_string()));
        assert!(cron.contains(&"jobs.c.cwd: must be an absolute path".to_string()));
        let once = errors(
            "[jobs.o]\nkind = \"once\"\nat = \"2030-01-01T09:00Z\"\nargv = [\"x\"]\ncwd = \"/\"\n",
        );
        assert!(once[0].starts_with("jobs.o.at: expected an instant with seconds"));
        assert!(
            errors("[destinations.log]\nkind = \"command\"\nargv = [\"x\"]\n")[0]
                .starts_with("destinations.log")
        );
        assert_eq!(
            errors("[destinations.d]\nkind = \"discord\"\nchannel = \"1\"\n"),
            [format!("destinations.d.kind: {DISCORD_REMOVED}")]
        );
        assert_eq!(
            errors("[discord]\nowner = \"1\"\n"),
            [format!("discord: {DISCORD_REMOVED}")]
        );
        assert!(errors("[destinations.d]\nkind = \"web\"\nroom = \"-x\"\n")[0]
            .starts_with("destinations.d.room: rooms are"));
        assert!(
            errors("[destinations.d]\nkind = \"matrix\"\n")[0].contains("unknown destination kind")
        );
        assert!(errors("[jobs.\"bad name\"]\nkind = \"once\"\n")[0].starts_with("jobs.bad name"));
        assert!(errors("not toml =")[0].starts_with("(file)"));
    }

    #[test]
    fn durations_and_names() {
        assert_eq!(parse_duration("1h30m"), Some(Duration::from_mins(90)));
        assert_eq!(parse_duration("45s"), Some(Duration::from_secs(45)));
        assert_eq!(parse_duration("2d"), Some(Duration::from_hours(48)));
        for bad in ["", "5", "m", "5x", "1.5h"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
        assert!(valid_name("a.b@c_d-e"));
        assert!(
            !valid_name("-a")
                && !valid_name("")
                && !valid_name(&"a".repeat(129))
                && !valid_name("a b")
        );
    }

    /// `docs/config-example.toml` is what owners copy: it must parse with this build's parser and
    /// hold every part the reference promises.
    #[test]
    fn documented_example_parses() {
        let text = include_str!("../../docs/config-example.toml");
        let c =
            parse(text).unwrap_or_else(|e| panic!("docs/config-example.toml: {}", describe(&e)));
        let lead = c.lead.as_ref().expect("[lead]");
        assert_eq!(lead.model, "anthropic/claude-sonnet-4-5");
        assert!(c.web.home && c.web.remote_approvals);
        assert_eq!(c.fallback.on.as_deref(), Some("usage-limit"));
        assert_ne!(c.fallback.chains["default"].len(), 0);
        assert!(c.limits.enabled);
        assert_eq!(
            c.destinations["cataly-ops"],
            Destination::Web { room: "ops".into() }
        );
        assert_eq!(c.ops.destination.as_deref(), Some("cataly-ops"));
        let kinds: Vec<&str> = c.jobs.values().map(|j| j.kind()).collect();
        for kind in ["github", "quota", "backup", "health", "items", "pressure"] {
            assert!(kinds.contains(&kind), "{kind} job missing: {kinds:?}");
        }
        let Work::Owner(Owner::Github(g)) = &c.jobs["github"].work else {
            panic!("github job");
        };
        assert_eq!(g.repos.len(), 1);
        let Work::Owner(Owner::Backup(b)) = &c.jobs["home"].work else {
            panic!("backup job");
        };
        assert!(b.include_cataly);
    }
}
