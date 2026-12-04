//! The words and Discord messages of the ops room, in the owner's language: the panel (a
//! Components V2 container) with its buttons, the alerts (embeds) and their resolved form, the
//! usage table, and the short lines of the recent list. Everything here is pure: the facts come
//! in, a message body goes out, within Discord's component and embed limits.

pub(crate) mod models;

use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::config::Language;
use crate::jobs::event::field;
use crate::jobs::owner::pressure::Causes;

pub(crate) const BANNER: &str = "panel-banner.jpg";
pub(crate) const THUMB: &str = "panel-thumb.jpg";
pub(crate) static BANNER_BYTES: &[u8] = include_bytes!("../../../assets/panel-banner.jpg");
pub(crate) static THUMB_BYTES: &[u8] = include_bytes!("../../../assets/panel-thumb.jpg");

/// Button IDs on the panel.
pub(crate) const REFRESH: &str = "ops:refresh";
pub(crate) const USAGE: &str = "ops:usage";
pub(crate) const MUTE: &str = "ops:mute";
pub(crate) const WATCH: &str = "ops:watch";
/// The channel select the watch button opens.
pub(crate) const WATCHED: &str = "ops:watched";
/// A worker's details button: this prefix, then its name in the config.
pub(crate) const WORKER: &str = "ops:worker:";
/// The details button of the workers the panel only counts, and the select it opens.
pub(crate) const WORKERS: &str = "ops:workers";
pub(crate) const WORKER_PICK: &str = "ops:worker-pick";
/// Discord's most values in one select; the config allows more watched channels.
pub(crate) const PICKER_MAX: usize = 25;

/// Discord's embed limits (characters).
const TITLE_MAX: usize = 256;
const DESCRIPTION_MAX: usize = 4096;
const EMBED_TOTAL_MAX: usize = 6000;
/// The message flag of a Components V2 message: no `content` or `embeds`, only components. Once
/// set on a message it cannot be removed.
pub(crate) const COMPONENTS_V2: u64 = 1 << 15;
const EPHEMERAL: u64 = 1 << 6;
/// Discord's Components V2 limit on the characters of all text displays together.
const TEXT_TOTAL_MAX: usize = 4000;
/// Characters [`stamp`] adds in place of [`UPDATED_AT`] (`<t:1795660240:R>` for its 9).
const STAMP_GROWTH: usize = 8;
/// Provider lines on the panel; the usage button shows them all.
const PROVIDERS_SHOWN: usize = 6;
const ISSUES_SHOWN: usize = 3;
const BAR_CELLS: usize = 8;

const GREEN: u32 = 0x002E_CC71;
const AMBER: u32 = 0x00F1_C40F;
/// A limit of a provider a live session uses at this per cent or more makes the panel worth a look.
const HIGH_LIMIT: f64 = 90.0;
const RED: u32 = 0x00E7_4C3C;
const GREY: u32 = 0x0095_A5A6;

/// How serious the worst thing on the panel is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Level {
    Fine,
    Watch,
    Act,
}

/// The host as the pressure rules see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostState {
    /// Below the ready line: heavy compute is welcome.
    Ready,
    Busy,
    /// Failing these checks: over the alert line, short of memory or of disk.
    Alert(Causes),
    /// Still in alert, but the checks that raised it pass again: the pressure job's next tick
    /// clears it.
    Recovering,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Host {
    pub(crate) load: Option<f64>,
    pub(crate) memory_free: Option<f64>,
    pub(crate) disk_free_gb: Option<f64>,
    pub(crate) sessions: usize,
    /// `0` when there is no maximum.
    pub(crate) max_sessions: u32,
    pub(crate) state: HostState,
}

/// One provider's worst limit, or one limit in the usage table.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Limit {
    pub(crate) provider: String,
    pub(crate) label: String,
    pub(crate) percent: Option<f64>,
    pub(crate) reset_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeadState {
    Working,
    Idle,
    /// Waiting for an answer or an approval.
    Blocked,
    Error,
    Starting,
    /// Its start passed the 15 s notice or waits for a retry; the conversation is kept.
    Recovering,
    Stopped,
    Held,
    /// Its OMP stopped after a long idle; a normal state that wakes on the next message.
    Asleep,
    Off,
}

/// The lead and the lanes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct People {
    pub(crate) lead: LeadState,
    /// The lead's configured model while it runs on a fallback, else the model it runs.
    pub(crate) model: Option<String>,
    /// The fallback the lead runs on instead of its configured model.
    pub(crate) fallback: Option<crate::host::OnFallback>,
    pub(crate) running: usize,
    pub(crate) waiting: usize,
    /// The model (`provider/id`, or the requested selector until OMP names one) of every live
    /// session the hub runs, the lead's first. Its length is the count the session cap holds.
    pub(crate) models: Vec<String>,
    /// Every configured worker (docs/design/workers.md 3).
    pub(crate) workers: Vec<WorkerLine>,
}

/// One worker on the panel: what the hub knows of it, and its lanes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerLine {
    pub(crate) view: crate::worker::link::View,
    /// Its open lanes, lost ones included.
    pub(crate) lanes: usize,
    /// Lanes lost with its connection; they resume when it answers again.
    pub(crate) lost: usize,
}

/// Characters of a fallback's cause on the panel.
const FALLBACK_CAUSE: usize = 40;

/// Workers with their own line and details button on the panel; the rest share one.
pub(crate) const WORKERS_SHOWN: usize = 4;

impl Default for People {
    fn default() -> Self {
        Self {
            lead: LeadState::Off,
            model: None,
            fallback: None,
            running: 0,
            waiting: 0,
            models: Vec::new(),
            workers: Vec::new(),
        }
    }
}

/// A worker's state in a few words. One that is not connected while its lost lanes wait for it is
/// reconnecting; an idle one whose check answered is reachable.
fn worker_state(w: &WorkerLine, lang: Language) -> &'static str {
    use crate::worker::link::State;
    match w.view.state {
        State::Online => t(lang, "🟢 연결됨", "🟢 online"),
        State::Idle | State::Offline if w.lost > 0 => t(lang, "🟡 다시 연결 중", "🟡 reconnecting"),
        State::Idle if w.view.checked_ms.is_some() => {
            t(lang, "⚪ 쉬는 중 (연결 가능)", "⚪ idle (reachable)")
        }
        State::Idle => t(lang, "⚪ 쉬는 중", "⚪ idle"),
        State::Offline => t(lang, "🔴 연결 끊김", "🔴 offline"),
        State::Refused => t(lang, "⛔ 연결 거부", "⛔ refused"),
        State::Incompatible => t(lang, "⛔ 버전 비호환", "⛔ incompatible"),
    }
}

/// `15% · 메모리 여유 60% · 디스크 여유 120 GB`: a worker's load and the rest, worded and rounded
/// as the host's own figures; `?` for one it could not read.
fn resources_text(r: &crate::worker::link::Resources, lang: Language) -> String {
    let share = |n: Option<u32>| n.map_or_else(|| "?".to_string(), |n| percent(f64::from(n), 5.0));
    let disk = r
        .disk_free_gb
        .map_or_else(|| "?".to_string(), |d| format!("{d} GB"));
    format!(
        "{} · {} {} · {} {disk}",
        share(r.load),
        t(lang, "메모리 여유", "memory free"),
        share(r.memory_free),
        t(lang, "디스크 여유", "disk free"),
    )
}

/// `🛰️ linux-box 🟢 연결됨 · Cataly 0.2.9 · 레인 1/2 · 부하 15% · …`: its name, state, Cataly
/// version (when known), lanes, and its load, memory and disk while it is reachable.
fn worker_line(w: &WorkerLine, lang: Language) -> String {
    use crate::worker::link::State;
    let mut line = format!("🛰️ {} {}", plain(&w.view.display), worker_state(w, lang));
    if let Some(v) = &w.view.version {
        let _ = write!(line, " · Cataly {}", plain(v));
    }
    let _ = match lang {
        Language::Korean => write!(line, " · 레인 {}/{}", w.lanes, w.view.lanes_max),
        Language::English => write!(line, " · lanes {}/{}", w.lanes, w.view.lanes_max),
    };
    if let Some(r) = &w.view.resources
        && matches!(w.view.state, State::Online | State::Idle)
    {
        let _ = write!(
            line,
            " · {} {}",
            t(lang, "부하", "load"),
            resources_text(r, lang)
        );
    }
    line
}

/// The panel's worker lines with their details buttons: one per shown worker, then `🛰️ 외 3대`
/// for the rest.
fn worker_rows(workers: &[WorkerLine], lang: Language) -> Vec<(String, String)> {
    let shown = workers.get(..WORKERS_SHOWN).unwrap_or(workers);
    let mut rows: Vec<(String, String)> = shown
        .iter()
        .map(|w| (worker_line(w, lang), format!("{WORKER}{}", w.view.name)))
        .collect();
    let more = workers.len() - shown.len();
    if more > 0 {
        let text = match lang {
            Language::Korean => format!("🛰️ 외 {more}대"),
            Language::English => format!("🛰️ {more} more workers"),
        };
        rows.push((text, WORKERS.to_string()));
    }
    rows
}

/// A job that is not fine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Issue {
    pub(crate) job: String,
    /// Failed runs or ticks in a row.
    pub(crate) failures: i64,
    /// Held after a broken run until the owner acknowledges it.
    pub(crate) needs_ack: bool,
}

/// One line of the recent list: an event as stored.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Recent {
    pub(crate) at_ms: i64,
    pub(crate) kind: String,
    pub(crate) job: String,
    #[serde(default)]
    pub(crate) fields: Option<String>,
    pub(crate) text: String,
}

/// Everything the panel shows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Panel {
    pub(crate) host: Host,
    /// `None` when no usage data was read.
    pub(crate) limits: Option<Vec<Limit>>,
    pub(crate) people: People,
    pub(crate) voice: Option<super::voice::Voice>,
    pub(crate) jobs: usize,
    pub(crate) issues: Vec<Issue>,
    pub(crate) recent: Vec<Recent>,
    pub(crate) muted_until_ms: Option<i64>,
}

/// Stands for the update time in a rendered panel; [`stamp`] puts the time in its place when the
/// message is sent, so an unchanged panel renders the same body.
const UPDATED_AT: &str = "\u{1}updated\u{1}";

/// Puts the update time `now`, as a relative time the reader's client words, wherever a message
/// body holds [`UPDATED_AT`]; a body without it is left as it is.
pub(crate) fn stamp(body: &mut Value, now: i64) {
    match body {
        Value::String(s) if s.contains(UPDATED_AT) => *s = s.replace(UPDATED_AT, &when(now, 'R')),
        Value::Array(list) => list.iter_mut().for_each(|v| stamp(v, now)),
        Value::Object(map) => map.values_mut().for_each(|v| stamp(v, now)),
        _ => {}
    }
}

/// The small last line: the version, after the unpinned note while the bot may not pin.
fn footer(pin_refused: bool, lang: Language, version: &str) -> String {
    let tail = format!("Cataly {version}");
    if pin_refused {
        let note = t(
            lang,
            "⚠️ 고정 안 됨: 봇에 메시지 고정 권한이 없어요",
            "⚠️ Not pinned: the bot has no permission to pin messages",
        );
        format!("-# {note} · {tail}")
    } else {
        format!("-# {tail}")
    }
}

/// Korean or English.
fn t(lang: Language, ko: &'static str, en: &'static str) -> &'static str {
    match lang {
        Language::Korean => ko,
        Language::English => en,
    }
}

/// A Discord timestamp the reader's client shows in its own time and words (`R`: relative, `t`:
/// short time, `f`: date and time).
pub(crate) fn when(ms: i64, style: char) -> String {
    format!("<t:{}:{style}>", ms.div_euclid(1000))
}

/// A text bar of eight cells for a share in per cent.
pub(crate) fn bar(percent: f64) -> String {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let full = ((percent.clamp(0.0, 100.0) / 100.0) * BAR_CELLS as f64).round() as usize;
    let full = full.min(BAR_CELLS);
    format!("`{}{}`", "▰".repeat(full), "▱".repeat(BAR_CELLS - full))
}

/// A share rounded to whole per cent; values that move every tick are rounded to 5 so the panel is
/// not edited for noise.
fn percent(p: f64, step: f64) -> String {
    format!("{:.0}%", (p / step).round() * step)
}

/// Cuts to `max` characters, ending a cut with an ellipsis.
pub(crate) fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Plain text for inside an embed: markdown characters are escaped, control characters flattened.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '`' | '*' | '_' | '~' | '|' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Why the panel is not green, most important first.
enum Reason<'a> {
    Disk,
    Memory,
    Load,
    Held,
    /// Jobs failing twice or more in a row.
    Failing(Vec<&'a str>),
    /// Jobs held until the owner acknowledges them.
    Ack(Vec<&'a str>),
    Recovering,
    Limit(&'a Limit),
    /// Jobs with one failure.
    Erring(Vec<&'a str>),
    LeadError,
    /// The lead restarting on its kept conversation.
    LeadRecovering,
    Busy,
}

/// The reasons named after the summary; the rest are counted.
const REASONS_SHOWN: usize = 4;

impl Panel {
    /// Red only when the owner must act: the host in alert, a job failing or waiting for an ack,
    /// or the lead held.
    pub(crate) fn level(&self) -> Level {
        self.reasons().first().map_or(Level::Fine, |(l, _)| *l)
    }

    /// The panel without the numbers that move on their own: load, free memory and disk (the
    /// host's and each worker's), usage shares and reset times. A usage share keeps the side of
    /// [`HIGH_LIMIT`] it is on, which names a reason; states, reasons, colour and counts stay as
    /// they are.
    pub(crate) fn steady(&self) -> Self {
        let mut p = self.clone();
        let host = &mut p.host;
        for n in [
            &mut host.load,
            &mut host.memory_free,
            &mut host.disk_free_gb,
        ]
        .into_iter()
        .flatten()
        {
            *n = 0.0;
        }
        for l in p.limits.iter_mut().flatten() {
            if let Some(n) = &mut l.percent {
                *n = if *n >= HIGH_LIMIT { HIGH_LIMIT } else { 0.0 };
            }
            if let Some(r) = &mut l.reset_ms {
                *r = 0;
            }
        }
        // A connected worker is seen now, on every pass; a worker's figures and check times move.
        for w in &mut p.people.workers {
            w.view.seen_ms = None;
            w.view.checked_ms = w.view.checked_ms.map(|_| 0);
            if let Some(r) = &mut w.view.resources {
                for n in [&mut r.load, &mut r.memory_free, &mut r.disk_free_gb]
                    .into_iter()
                    .flatten()
                {
                    *n = 0;
                }
                r.at_ms = 0;
            }
        }
        p
    }

    /// Every reason the panel is not green, the most serious first.
    fn reasons(&self) -> Vec<(Level, Reason<'_>)> {
        let mut out = Vec::new();
        if let HostState::Alert(c) = self.host.state {
            for (on, r) in [
                (c.disk, Reason::Disk),
                (c.memory, Reason::Memory),
                (c.load, Reason::Load),
            ] {
                if on {
                    out.push((Level::Act, r));
                }
            }
        }
        if self.people.lead == LeadState::Held {
            out.push((Level::Act, Reason::Held));
        }
        let jobs = |keep: fn(&Issue) -> bool| -> Vec<&str> {
            self.issues
                .iter()
                .filter(|i| keep(i))
                .map(|i| i.job.as_str())
                .collect()
        };
        let failing = jobs(|i| !i.needs_ack && i.failures >= 2);
        if !failing.is_empty() {
            out.push((Level::Act, Reason::Failing(failing)));
        }
        let ack = jobs(|i| i.needs_ack);
        if !ack.is_empty() {
            out.push((Level::Act, Reason::Ack(ack)));
        }
        if self.host.state == HostState::Recovering {
            out.push((Level::Watch, Reason::Recovering));
        }
        for l in self.limits.iter().flatten() {
            if self.used_by_a_session(&l.provider) && l.percent.is_some_and(|p| p >= HIGH_LIMIT) {
                out.push((Level::Watch, Reason::Limit(l)));
            }
        }
        let erring = jobs(|i| !i.needs_ack && i.failures < 2);
        if !erring.is_empty() {
            out.push((Level::Watch, Reason::Erring(erring)));
        }
        if self.people.lead == LeadState::Error {
            out.push((Level::Watch, Reason::LeadError));
        }
        if self.people.lead == LeadState::Recovering {
            out.push((Level::Watch, Reason::LeadRecovering));
        }
        if self.host.state == HostState::Busy {
            out.push((Level::Watch, Reason::Busy));
        }
        out
    }

    /// Whether a live session uses `provider`. A model without a provider may use any of them.
    fn used_by_a_session(&self, provider: &str) -> bool {
        self.people.models.iter().any(|m| match m.split_once('/') {
            Some((p, _)) if !p.is_empty() => p == provider,
            _ => true,
        })
    }

    /// The reasons after the summary, in a few words each: `디스크 여유 3 GB · 작업 실패 (github)`.
    fn reason_words(&self, lang: Language) -> String {
        let h = &self.host;
        let names = |jobs: &[&str]| jobs.iter().map(|j| plain(j)).collect::<Vec<_>>().join(", ");
        let reasons = self.reasons();
        let mut words: Vec<String> = reasons
            .iter()
            .take(REASONS_SHOWN)
            .map(|(_, r)| match r {
                Reason::Disk => {
                    let d = h
                        .disk_free_gb
                        .map_or_else(|| "?".to_string(), |d| format!("{d:.0} GB"));
                    format!("{} {d}", t(lang, "디스크 여유", "disk free"))
                }
                Reason::Memory => {
                    let m = h
                        .memory_free
                        .map_or_else(|| "?".to_string(), |m| percent(m, 5.0));
                    format!("{} {m}", t(lang, "메모리 여유", "memory free"))
                }
                Reason::Load => {
                    let l = h.load.map_or_else(|| "?".to_string(), |l| percent(l, 5.0));
                    format!("{} {l}", t(lang, "서버 부하", "host load"))
                }
                Reason::Held => t(lang, "리드 보류", "lead held").into(),
                Reason::Failing(jobs) => {
                    format!("{} ({})", t(lang, "작업 실패", "job failing"), names(jobs))
                }
                Reason::Ack(jobs) => format!(
                    "{} ({})",
                    t(lang, "작업 확인 필요", "job needs your ack"),
                    names(jobs)
                ),
                Reason::Recovering => t(lang, "서버 회복 중", "host recovering").into(),
                Reason::Limit(l) => {
                    let p = l
                        .percent
                        .map_or_else(|| "?".to_string(), |p| percent(p, 1.0));
                    format!("{} {} {p}", plain(&l.provider), t(lang, "한도", "limit"))
                }
                Reason::Erring(jobs) => {
                    format!("{} ({})", t(lang, "작업 오류", "job error"), names(jobs))
                }
                Reason::LeadError => t(lang, "리드 오류", "lead error").into(),
                Reason::LeadRecovering => t(lang, "리드 복구 중", "lead recovering").into(),
                Reason::Busy => t(lang, "서버 바쁨", "host busy").into(),
            })
            .collect();
        if reasons.len() > REASONS_SHOWN {
            let more = reasons.len() - REASONS_SHOWN;
            words.push(match lang {
                Language::Korean => format!("외 {more}개"),
                Language::English => format!("{more} more"),
            });
        }
        cut(&words.join(" · "), REASONS_MAX)
    }
}

/// The reasons after the summary stay within about two lines.
const REASONS_MAX: usize = 160;

/// The host's alert causes as short labels, the most serious first: `디스크 부족 · 과부하`.
pub(crate) fn cause_labels(c: Causes, lang: Language) -> String {
    [
        (c.disk, t(lang, "디스크 부족", "low disk")),
        (c.memory, t(lang, "메모리 부족", "low memory")),
        (c.load, t(lang, "과부하", "overloaded")),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, w)| *w)
    .collect::<Vec<_>>()
    .join(" · ")
}

fn host_value(h: &Host, lang: Language) -> String {
    let mut out = String::new();
    let alert;
    let state = match h.state {
        HostState::Ready => t(lang, "여유", "ready"),
        HostState::Busy => t(lang, "바쁨", "busy"),
        HostState::Recovering => t(lang, "회복 중", "recovering"),
        HostState::Alert(c) => {
            alert = cause_labels(c, lang);
            alert.as_str()
        }
    };
    match h.load {
        Some(l) => {
            let _ = writeln!(
                out,
                "{} {} {} · {state}",
                t(lang, "부하", "Load"),
                bar(l),
                percent(l, 5.0)
            );
        }
        None => {
            let _ = writeln!(out, "{} ? · {state}", t(lang, "부하", "Load"));
        }
    }
    let memory = h
        .memory_free
        .map_or_else(|| "?".to_string(), |m| percent(m, 5.0));
    let disk = h
        .disk_free_gb
        .map_or_else(|| "?".to_string(), |d| format!("{d:.0} GB"));
    let _ = writeln!(
        out,
        "{} {memory} · {} {disk}",
        t(lang, "메모리 여유", "Memory free"),
        t(lang, "디스크 여유", "disk free"),
    );
    let max = if h.max_sessions > 0 {
        format!("/{}", h.max_sessions)
    } else {
        String::new()
    };
    let _ = write!(out, "{} {}{max}", t(lang, "세션", "Sessions"), h.sessions);
    out
}

/// The host on one line, for a pressure alert.
pub(crate) fn host_line(h: &Host, lang: Language) -> String {
    host_value(h, lang).replace('\n', " · ")
}

/// The body of a job alert: the failures in a row and the last reason.
pub(crate) fn job_detail(failures: i64, error: Option<&str>, lang: Language) -> String {
    let mut out = match lang {
        Language::Korean => format!("{failures}회 연속 실패했어요."),
        Language::English => format!("Failed {failures} times in a row."),
    };
    if let Some(e) = error.filter(|e| !e.trim().is_empty()) {
        let _ = write!(out, "\n{}", plain(&cut(e, 300)));
    }
    out
}

fn limit_line(l: &Limit, lang: Language, label: bool) -> String {
    let mut line = format!("**{}**", plain(&l.provider));
    if label && !l.label.is_empty() {
        let _ = write!(line, " · {}", plain(&l.label));
    }
    match l.percent {
        Some(p) => {
            let _ = write!(line, " {} {}", bar(p), percent(p, 1.0));
        }
        None => line.push_str(" ?"),
    }
    if let Some(r) = l.reset_ms {
        let _ = write!(line, " · {} {}", t(lang, "리셋", "resets"), when(r, 'R'));
    }
    line
}

fn usage_value(limits: Option<&[Limit]>, lang: Language) -> String {
    let Some(limits) = limits else {
        return t(lang, "사용량 정보 없음", "no usage data").to_string();
    };
    if limits.is_empty() {
        return t(lang, "보고된 한도 없음", "no limits reported").to_string();
    }
    let mut lines: Vec<String> = limits
        .iter()
        .take(PROVIDERS_SHOWN)
        .map(|l| limit_line(l, lang, false))
        .collect();
    if limits.len() > PROVIDERS_SHOWN {
        lines.push(match lang {
            Language::Korean => format!("외 {}개", limits.len() - PROVIDERS_SHOWN),
            Language::English => format!("{} more", limits.len() - PROVIDERS_SHOWN),
        });
    }
    lines.join("\n")
}

fn people_value(p: &People, lang: Language) -> String {
    let lead = match p.lead {
        LeadState::Working => t(lang, "작업 중", "working"),
        LeadState::Idle => t(lang, "대기", "idle"),
        LeadState::Blocked => t(lang, "답 기다림", "waiting for you"),
        LeadState::Error => t(lang, "오류", "error"),
        LeadState::Starting => t(lang, "시작 중", "starting"),
        LeadState::Recovering => t(lang, "복구 중(대화 보존)", "recovering, conversation kept"),
        LeadState::Stopped => t(lang, "멈춤", "stopped"),
        LeadState::Held => t(lang, "보류", "held"),
        LeadState::Asleep => t(lang, "쉬는 중", "asleep"),
        LeadState::Off => t(lang, "꺼짐", "off"),
    };
    let name = |m: &str| plain(m.rsplit('/').next().unwrap_or(m));
    let model = p
        .model
        .as_deref()
        .map_or_default(|m| format!(" · {}", name(m)));
    // The configured model leads; the fallback and its cause follow.
    let fallback = p.fallback.as_ref().map_or_default(|f| {
        let cause = if f.limit {
            t(lang, "한도", "limit").to_string()
        } else {
            plain(&cut(crate::host::fallback_cause(&f.reason), FALLBACK_CAUSE))
        };
        let on = t(lang, "대체 중", "on fallback");
        format!(" ({on}: {}, {cause})", name(&f.model))
    });
    match lang {
        Language::Korean => format!(
            "리드: {lead}{model}{fallback}\n레인: 실행 {} · 대기 {}",
            p.running, p.waiting
        ),
        Language::English => format!(
            "Lead: {lead}{model}{fallback}\nLanes: {} running · {} waiting",
            p.running, p.waiting
        ),
    }
}

fn jobs_value(jobs: usize, issues: &[Issue], lang: Language) -> String {
    if issues.is_empty() {
        return match lang {
            Language::Korean => format!("✅ 모두 정상 ({jobs}개)"),
            Language::English => format!("✅ all fine ({jobs})"),
        };
    }
    let mut lines: Vec<String> = issues
        .iter()
        .take(ISSUES_SHOWN)
        .map(|i| {
            let job = plain(&i.job);
            match (lang, i.needs_ack) {
                (Language::Korean, true) => format!("⏸️ {job}: 확인 필요"),
                (Language::English, true) => format!("⏸️ {job}: needs your ack"),
                (Language::Korean, false) => format!("⚠️ {job}: {}회 연속 실패", i.failures),
                (Language::English, false) => format!("⚠️ {job}: failed {} in a row", i.failures),
            }
        })
        .collect();
    if issues.len() > ISSUES_SHOWN {
        lines.push(match lang {
            Language::Korean => format!("외 {}개", issues.len() - ISSUES_SHOWN),
            Language::English => format!("{} more", issues.len() - ISSUES_SHOWN),
        });
    }
    lines.join("\n")
}

fn recent_value(recent: &[Recent], lang: Language) -> String {
    if recent.is_empty() {
        return format!("-# {}", t(lang, "아직 없음", "nothing yet"));
    }
    recent
        .iter()
        .rev()
        .map(|r| format!("- {} · {}", cut(&line(r, lang), 160), when(r.at_ms, 'R')))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The web panel: the facts in the shape `web.panel` returns, worded in the owner's language.
pub(crate) fn panel(p: &Panel, lang: Language, version: &str) -> Value {
    let level = p.level();
    let (level_name, summary) = match level {
        Level::Fine => ("fine", t(lang, "모두 정상", "All fine")),
        Level::Watch => ("watch", t(lang, "살펴볼 것이 있어요", "Worth a look")),
        Level::Act => ("act", t(lang, "확인이 필요해요", "Needs you")),
    };
    let h = &p.host;
    let (state, causes) = match h.state {
        HostState::Ready => ("ready", Vec::new()),
        HostState::Busy => ("busy", Vec::new()),
        HostState::Recovering => ("recovering", Vec::new()),
        HostState::Alert(c) => (
            "alert",
            [(c.disk, "disk"), (c.memory, "memory"), (c.load, "load")]
                .into_iter()
                .filter_map(|(on, name)| on.then_some(name))
                .collect(),
        ),
    };
    let limits = p.limits.as_ref().map(|limits| {
        limits
            .iter()
            .map(|l| {
                json!({
                    "provider": l.provider,
                    "label": l.label,
                    "percent": l.percent,
                    "reset_ms": l.reset_ms,
                    "high": p.used_by_a_session(&l.provider)
                        && l.percent.is_some_and(|n| n >= HIGH_LIMIT),
                })
            })
            .collect::<Vec<_>>()
    });
    let issues: Vec<Value> = p
        .issues
        .iter()
        .take(ISSUES_SHOWN)
        .map(|i| {
            json!({
                "job": i.job,
                "failures": i.failures.max(0),
                "needs_ack": i.needs_ack,
                "text": issue_text(i, lang),
            })
        })
        .collect();
    let people = &p.people;
    let fallback = people.fallback.as_ref().map(|f| {
        let cause = if f.limit {
            t(lang, "한도", "limit").to_string()
        } else {
            cut(crate::host::fallback_cause(&f.reason), FALLBACK_CAUSE)
        };
        json!({ "model": f.model, "limit": f.limit, "cause": cause })
    });
    let workers: Vec<Value> = people
        .workers
        .iter()
        .take(WORKERS_SHOWN)
        .map(|w| worker_json(w, lang))
        .collect();
    let recent: Vec<Value> = p
        .recent
        .iter()
        .rev()
        .map(|r| json!({ "at_ms": r.at_ms, "kind": r.kind, "job": r.job, "text": line(r, lang) }))
        .collect();
    let voice = p.voice.as_ref().map(|v| {
        use super::voice::Voice;
        let state = match v {
            Voice::Ready => "ready",
            Voice::InCall => "in_call",
            Voice::Held(_) => "held",
            Voice::Stopped(_) => "stopped",
        };
        json!({ "state": state, "text": v.text(lang) })
    });
    json!({
        "version": version,
        "level": level_name,
        "summary": summary,
        "reasons": p.reason_words(lang),
        "host": {
            "state": state,
            "causes": causes,
            "text": host_line(h, lang),
            "load": h.load,
            "memory_free": h.memory_free,
            "disk_free_gb": h.disk_free_gb,
            "sessions": h.sessions,
            "max_sessions": h.max_sessions,
        },
        "limits": limits,
        "jobs": p.jobs,
        "issues": issues,
        "issues_total": p.issues.len(),
        "people": {
            "lead": lead_name(people.lead),
            "lead_text": lead_text(people.lead, lang),
            "model": people.model,
            "fallback": fallback,
            "running": people.running,
            "waiting": people.waiting,
            "sessions": people.models.len(),
            "workers": workers,
            "workers_total": people.workers.len(),
        },
        "recent": recent,
        "voice": voice,
        "muted_until_ms": p.muted_until_ms,
    })
}

fn lead_name(lead: LeadState) -> &'static str {
    match lead {
        LeadState::Working => "working",
        LeadState::Idle => "idle",
        LeadState::Blocked => "blocked",
        LeadState::Error => "error",
        LeadState::Starting => "starting",
        LeadState::Recovering => "recovering",
        LeadState::Stopped => "stopped",
        LeadState::Held => "held",
        LeadState::Asleep => "asleep",
        LeadState::Off => "off",
    }
}

fn lead_text(lead: LeadState, lang: Language) -> &'static str {
    match lead {
        LeadState::Working => t(lang, "작업 중", "working"),
        LeadState::Idle => t(lang, "대기", "idle"),
        LeadState::Blocked => t(lang, "답 기다림", "waiting for you"),
        LeadState::Error => t(lang, "오류", "error"),
        LeadState::Starting => t(lang, "시작 중", "starting"),
        LeadState::Recovering => t(lang, "복구 중(대화 보존)", "recovering, conversation kept"),
        LeadState::Stopped => t(lang, "멈춤", "stopped"),
        LeadState::Held => t(lang, "보류", "held"),
        LeadState::Asleep => t(lang, "쉬는 중", "asleep"),
        LeadState::Off => t(lang, "꺼짐", "off"),
    }
}

fn issue_text(i: &Issue, lang: Language) -> String {
    match (lang, i.needs_ack) {
        (Language::Korean, true) => format!("{}: 확인 필요", i.job),
        (Language::English, true) => format!("{}: needs your ack", i.job),
        (Language::Korean, false) => format!("{}: {}회 연속 실패", i.job, i.failures),
        (Language::English, false) => format!("{}: failed {} in a row", i.job, i.failures),
    }
}

/// One worker of `people.workers`; its figures only while it is reachable.
fn worker_json(w: &WorkerLine, lang: Language) -> Value {
    use crate::worker::link::{Outcome, State};
    let v = &w.view;
    let figures = v
        .resources
        .as_ref()
        .filter(|_| matches!(v.state, State::Online | State::Idle));
    let update = v.update.as_ref().map(|u| {
        json!({
            "at_ms": u.at_ms,
            "pending": matches!(u.outcome, Outcome::Pending { .. }),
            "text": u.outcome.text(lang),
        })
    });
    json!({
        "name": v.name,
        "display": v.display,
        "status": v.state,
        "status_text": worker_state(w, lang),
        "version": v.version,
        "lanes": w.lanes,
        "max_lanes": v.lanes_max,
        "lost": w.lost,
        "load_percent": figures.and_then(|r| r.load),
        "memory_free_percent": figures.and_then(|r| r.memory_free),
        "disk_free_gb": figures.and_then(|r| r.disk_free_gb),
        "seen_ms": v.seen_ms,
        "checked_ms": v.checked_ms,
        "reason": v.reason,
        "os": v.os,
        "arch": v.arch,
        "omp": v.omp,
        "repos": v.repos.len(),
        "tailscale": v.tailscale,
        "update": update,
    })
}

/// Button styles.
const PRIMARY: u8 = 1;
const SECONDARY: u8 = 2;
const SUCCESS: u8 = 3;

fn text_display(content: &str) -> Value {
    json!({ "type": 10, "content": content })
}

/// A thin divider with small padding between the panel's parts.
fn separator() -> Value {
    json!({ "type": 14, "divider": true, "spacing": 1 })
}

fn button(label: &str, emoji: &str, id: &str, style: u8) -> Value {
    json!({ "type": 2, "style": style, "label": cut(label, 80), "emoji": { "name": emoji }, "custom_id": id })
}

/// Keeps text displays within Discord's total: the longest shortened until all fit in `max`.
fn fit_texts(texts: &mut [&mut String], max: usize) {
    loop {
        let total: usize = texts.iter().map(|s| s.chars().count()).sum();
        if total <= max {
            return;
        }
        let Some(longest) = texts.iter_mut().max_by_key(|s| s.chars().count()) else {
            return;
        };
        let len = longest.chars().count();
        if len <= 1 {
            return;
        }
        **longest = cut(longest, len.saturating_sub(total - max).max(1));
    }
}

/// `1시간`, `30분`, `1h30m` style words for a length in minutes.
pub(crate) fn minutes_words(minutes: u64, lang: Language) -> String {
    let (h, m) = (minutes / 60, minutes % 60);
    match (lang, h, m) {
        (Language::Korean, 0, m) => format!("{m}분"),
        (Language::Korean, h, 0) => format!("{h}시간"),
        (Language::Korean, h, m) => format!("{h}시간 {m}분"),
        (Language::English, 0, m) => format!("{m} min"),
        (Language::English, 1, 0) => "1 hour".into(),
        (Language::English, h, 0) => format!("{h} hours"),
        (Language::English, h, m) => format!("{h}h{m}m"),
    }
}

/// Keeps an embed within Discord's limits: each part cut to its own limit, then the longest field
/// values shortened until the whole fits.
pub(crate) fn fit(mut embed: Value) -> Value {
    if let Some(title) = text_of(&embed, "title") {
        set(&mut embed, "title", json!(cut(&title, TITLE_MAX)));
    }
    loop {
        let total = embed_size(&embed);
        if total <= EMBED_TOTAL_MAX {
            return embed;
        }
        let Some(fields) = embed.get_mut("fields").and_then(Value::as_array_mut) else {
            let d = text_of(&embed, "description").unwrap_or_default();
            let keep = d.chars().count().saturating_sub(total - EMBED_TOTAL_MAX);
            set(&mut embed, "description", json!(cut(&d, keep)));
            return embed;
        };
        let Some(longest) = fields
            .iter_mut()
            .max_by_key(|f| text_of(f, "value").map_or(0, |v| v.chars().count()))
        else {
            return embed;
        };
        let value = text_of(longest, "value").unwrap_or_default();
        let len = value.chars().count();
        let keep = len.saturating_sub(total - EMBED_TOTAL_MAX).max(1);
        set(longest, "value", json!(cut(&value, keep)));
        if keep == 1 && len <= 1 {
            return embed;
        }
    }
}

fn text_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

pub(crate) fn set(v: &mut Value, key: &str, value: Value) {
    if let Some(map) = v.as_object_mut() {
        map.insert(key.to_string(), value);
    }
}

/// Characters Discord counts toward an embed's 6000.
pub(crate) fn embed_size(embed: &Value) -> usize {
    let len = |v: Option<&Value>| v.and_then(Value::as_str).map_or(0, |s| s.chars().count());
    let mut total = len(embed.get("title"))
        + len(embed.get("description"))
        + len(embed.pointer("/footer/text"));
    let fields = embed.get("fields").and_then(Value::as_array);
    for f in fields.into_iter().flatten() {
        total += len(f.get("name")) + len(f.get("value"));
    }
    total
}

/// The usage table for the usage button: every limit with its bar, reset and hold.
pub(crate) fn usage_table(
    limits: Option<&[Limit]>,
    fetched_ms: Option<i64>,
    lang: Language,
) -> Value {
    let mut text = match limits {
        None => t(lang, "사용량 정보가 아직 없어요.", "No usage data yet.").to_string(),
        Some([]) => t(lang, "보고된 한도가 없어요.", "No limits reported.").to_string(),
        Some(list) => list
            .iter()
            .map(|l| limit_line(l, lang, true))
            .collect::<Vec<_>>()
            .join("\n"),
    };
    let mut head = format!("## {}", t(lang, "📊 사용량 자세히", "📊 Usage details"));
    if let Some(at) = fetched_ms {
        let _ = write!(
            head,
            "\n-# {} {}",
            t(lang, "읽은 시각", "Read"),
            when(at, 'R')
        );
    }
    fit_texts(&mut [&mut head, &mut text], TEXT_TOTAL_MAX);
    json!({ "type": 4, "data": {
        "flags": EPHEMERAL | COMPONENTS_V2,
        "allowed_mentions": { "parse": [] },
        "components": [{ "type": 17, "accent_color": GREY, "components": [
            text_display(&head),
            separator(),
            text_display(&text),
        ]}],
    }})
}

/// A worker's details for its button, from what the hub knows of it (its last `hello`, `status`
/// and check, its record and its lanes); `checking` when the press started a check, whose result
/// the panel shows. Ephemeral, as the usage table is.
pub(crate) fn worker_details(w: &WorkerLine, lang: Language, checking: bool) -> Value {
    use crate::worker::link::Outcome;
    let v = &w.view;
    let known =
        |value: Option<&str>| value.map_or_else(|| t(lang, "모름", "unknown").to_string(), plain);
    let mut head = format!("## 🛰️ {}", plain(&v.display));
    if v.display != v.name {
        let _ = write!(head, " ({})", plain(&v.name));
    }
    let mut lines = vec![format!(
        "{} {}",
        t(lang, "상태:", "State:"),
        worker_state(w, lang)
    )];
    if let Some(reason) = &v.reason {
        lines.push(format!("-# {}", cut(&plain(reason), 300)));
    }
    lines.push(format!("Cataly: {}", known(v.version.as_deref())));
    match v.update.as_ref().map(|u| (&u.outcome, u.at_ms)) {
        Some((Outcome::Pending { to, .. }, _)) => lines.push(match lang {
            Language::Korean => format!("⏳ {} 설치됨, 쉴 때 적용돼요", plain(to)),
            Language::English => format!("⏳ installed {}, applies when idle", plain(to)),
        }),
        Some((outcome, at)) => lines.push(format!(
            "{} {} · {}",
            t(lang, "최근 업데이트:", "Last update:"),
            cut(&plain(&outcome.text(lang)), 300),
            when(at, 'R')
        )),
        None => {}
    }
    let number = |n: Option<u64>| n.map_or_else(|| "?".to_string(), |n| n.to_string());
    let (worker, bridge) = (number(v.protocol.map(u64::from)), number(v.bridge));
    lines.push(match lang {
        Language::Korean => format!("프로토콜: 워커 {worker} · 브리지 {bridge}"),
        Language::English => format!("Protocols: worker {worker} · bridge {bridge}"),
    });
    lines.push(match (&v.os, &v.arch) {
        (Some(os), Some(arch)) => format!("OS: {} {}", plain(os), plain(arch)),
        _ => format!("OS: {}", known(None)),
    });
    lines.push(format!("OMP: {}", known(v.omp.as_deref())));
    let mut count = match lang {
        Language::Korean => format!("레인: {}/{}", w.lanes, v.lanes_max),
        Language::English => format!("Lanes: {}/{}", w.lanes, v.lanes_max),
    };
    if w.lost > 0 {
        let _ = match lang {
            Language::Korean => write!(count, " (다시 연결을 기다리는 레인 {})", w.lost),
            Language::English => write!(count, " ({} waiting for it to reconnect)", w.lost),
        };
    }
    lines.push(count);
    worker_times(v, lang, &mut lines);
    let tailscale = if v.tailscale {
        t(lang, "사용", "on")
    } else {
        t(lang, "안 씀", "off")
    };
    lines.push(match lang {
        Language::Korean => format!("저장소 {}개 · Tailscale {tailscale}", v.repos.len()),
        Language::English => format!("Repositories: {} · Tailscale {tailscale}", v.repos.len()),
    });
    if checking {
        lines.push(
            t(
                lang,
                "🔄 지금 확인하고 있어요. 끝나면 상황판에 반영돼요.",
                "🔄 Checking it now; the panel shows the result.",
            )
            .to_string(),
        );
    }
    let mut text = lines.join("\n");
    fit_texts(&mut [&mut head, &mut text], TEXT_TOTAL_MAX);
    json!({ "type": 4, "data": {
        "flags": EPHEMERAL | COMPONENTS_V2,
        "allowed_mentions": { "parse": [] },
        "components": [{ "type": 17, "accent_color": GREY, "components": [
            text_display(&head),
            separator(),
            text_display(&text),
        ]}],
    }})
}

/// A worker's load, memory and disk from its last `status`, and when the hub last reached and
/// checked it, as lines of its details.
fn worker_times(v: &crate::worker::link::View, lang: Language, lines: &mut Vec<String>) {
    if let Some(r) = &v.resources {
        let meter = r
            .load
            .map_or_else(String::new, |l| format!("{} ", bar(f64::from(l))));
        lines.push(format!(
            "{} {meter}{} · {}",
            t(lang, "부하:", "Load:"),
            resources_text(r, lang),
            when(r.at_ms, 'R')
        ));
    }
    let never = || t(lang, "없음", "never").to_string();
    lines.push(format!(
        "{} {}",
        t(lang, "마지막 연결:", "Last seen:"),
        v.seen_ms.map_or_else(never, |at| when(at, 'R'))
    ));
    lines.push(format!(
        "{} {}",
        t(lang, "마지막 확인:", "Last checked:"),
        v.checked_ms.map_or_else(never, |at| when(at, 'R'))
    ));
}

/// The select of the workers the panel only counts, for their details; ephemeral. Discord shows
/// 25 at most; `cataly worker list` shows every worker.
pub(crate) fn worker_picker(rest: &[WorkerLine], lang: Language) -> Value {
    let options: Vec<Value> = rest
        .iter()
        .take(PICKER_MAX)
        .map(|w| {
            let mut about = worker_state(w, lang).to_string();
            if let Some(v) = &w.view.version {
                let _ = write!(about, " · Cataly {v}");
            }
            json!({
                "label": cut(&w.view.display, 100),
                "value": w.view.name,
                "description": cut(&about, 100),
            })
        })
        .collect();
    let mut text = t(
        lang,
        "🛰️ 자세히 볼 워커를 고르세요.",
        "🛰️ Choose a worker to see.",
    )
    .to_string();
    let left = rest.len().saturating_sub(PICKER_MAX);
    if left > 0 {
        let _ = match lang {
            Language::Korean => write!(
                text,
                " 목록에 없는 {left}대는 `cataly worker list`로 볼 수 있어요."
            ),
            Language::English => write!(text, " `cataly worker list` shows the other {left}."),
        };
    }
    json!({ "type": 4, "data": {
        "content": text,
        "flags": EPHEMERAL,
        "allowed_mentions": { "parse": [] },
        "components": [{ "type": 1, "components": [{
            "type": 3,
            "custom_id": WORKER_PICK,
            "options": options,
            "min_values": 1,
            "max_values": 1,
        }]}],
    }})
}

/// An ephemeral answer to a button press.
pub(crate) fn private(text: &str) -> Value {
    json!({ "type": 4, "data": { "content": cut(text, 2000), "flags": 64, "allowed_mentions": { "parse": [] } } })
}

/// An open alert: a small embed with the thumbnail.
pub(crate) fn alert(
    title: &str,
    detail: &str,
    opened_ms: i64,
    level: Level,
    lang: Language,
) -> Value {
    let colour = if level == Level::Act { RED } else { AMBER };
    let embed = json!({
        "title": cut(title, TITLE_MAX),
        "description": cut(detail, DESCRIPTION_MAX),
        "color": colour,
        "thumbnail": { "url": format!("attachment://{THUMB}") },
        "fields": [{ "name": t(lang, "시작", "Since"), "value": format!("{} ({})", when(opened_ms, 't'), when(opened_ms, 'R')), "inline": true }],
    });
    json!({ "embeds": [fit(embed)] })
}

/// The same alert, resolved: edited in place instead of a new post.
pub(crate) fn resolved(
    title: &str,
    detail: &str,
    opened_ms: i64,
    resolved_ms: i64,
    lang: Language,
) -> Value {
    let embed = json!({
        "title": cut(&format!("✅ {} · {title}", t(lang, "해결됨", "Resolved")), TITLE_MAX),
        "description": cut(detail, DESCRIPTION_MAX),
        "color": GREEN,
        "thumbnail": { "url": format!("attachment://{THUMB}") },
        "fields": [
            { "name": t(lang, "시작", "Since"), "value": when(opened_ms, 't'), "inline": true },
            { "name": t(lang, "해결", "Resolved"), "value": format!("{} ({})", when(resolved_ms, 't'), when(resolved_ms, 'R')), "inline": true },
        ],
    });
    json!({ "embeds": [fit(embed)] })
}

fn get(r: &Recent, name: &str) -> String {
    plain(&field(r.fields.as_deref(), name).unwrap_or_default())
}

/// The short line of an event: the alert title for alert kinds, a few words for the rest, the
/// event's own text for kinds without words here.
#[allow(clippy::too_many_lines)]
pub(crate) fn line(r: &Recent, lang: Language) -> String {
    let job = plain(&r.job);
    let ko = lang == Language::Korean;
    let pick = |k: String, e: String| if ko { k } else { e };
    match r.kind.as_str() {
        "pressure.alert" => {
            let c = Causes::parse(&field(r.fields.as_deref(), "cause").unwrap_or_default());
            match (c.disk, c.memory, c.load) {
                (true, false, false) => t(
                    lang,
                    "💾 디스크 여유가 5분 넘게 부족해요",
                    "💾 Disk space low for 5+ minutes",
                )
                .into(),
                (false, true, false) => t(
                    lang,
                    "🧠 메모리 여유가 5분 넘게 부족해요",
                    "🧠 Memory low for 5+ minutes",
                )
                .into(),
                (false, false, true) => t(
                    lang,
                    "🔥 서버 부하가 5분 넘게 높아요",
                    "🔥 Host load high for 5+ minutes",
                )
                .into(),
                // An alert stored before its cause was recorded.
                (false, false, false) => t(
                    lang,
                    "⚠️ 서버 점검이 5분 넘게 실패해요",
                    "⚠️ Host checks failing for 5+ minutes",
                )
                .into(),
                _ => pick(
                    format!(
                        "🔥 서버 문제가 5분 넘게 계속돼요: {}",
                        cause_labels(c, lang)
                    ),
                    format!("🔥 Host trouble for 5+ minutes: {}", cause_labels(c, lang)),
                ),
            }
        }
        "pressure.clear" => t(lang, "✅ 서버 정상으로 돌아옴", "✅ Host back to normal").into(),
        "quota.level" => {
            let (p, pc) = (get(r, "provider"), get(r, "percent"));
            pick(
                format!("🔋 {p} 사용량 {pc}%"),
                format!("🔋 {p} usage at {pc}%"),
            )
        }
        "quota.recovered" => {
            let (p, pc) = (get(r, "provider"), get(r, "percent"));
            pick(
                format!("🔋 {p} 사용량 {pc}%로 내려감"),
                format!("🔋 {p} usage back to {pc}%"),
            )
        }
        "job.failed" => pick(
            format!("🛠️ 작업 실패: {job}"),
            format!("🛠️ Job failing: {job}"),
        ),
        "job.recovered" => pick(
            format!("✅ 작업 복구: {job}"),
            format!("✅ Job works again: {job}"),
        ),
        "run.broken" => pick(
            format!("⏸️ {job}: 실행이 끊겨 보류됨"),
            format!("⏸️ {job}: run broken off, on hold"),
        ),
        "probe.error" => pick(
            format!("⚠️ {job}: 확인 오류"),
            format!("⚠️ {job}: probe error"),
        ),
        "probe.recovered" => pick(
            format!("✅ {job}: 확인 정상"),
            format!("✅ {job}: probe works again"),
        ),
        "backup.refused" => {
            let rule = get(r, "rule");
            pick(
                format!("🗄️ 백업 거부됨 ({rule})"),
                format!("🗄️ Backup refused ({rule})"),
            )
        }
        "backup.clean" => t(lang, "✅ 백업 정상", "✅ Backup clean again").into(),
        "backup.push_failed" => t(lang, "🗄️ 백업 푸시 실패", "🗄️ Backup push failed").into(),
        "health.problem" => {
            let c = get(r, "check");
            pick(format!("🩺 점검 문제: {c}"), format!("🩺 Health: {c}"))
        }
        "health.cleared" => {
            let c = get(r, "check");
            pick(format!("✅ 점검 정상: {c}"), format!("✅ Health fine: {c}"))
        }
        "github.pr" => {
            let (repo, n) = (get(r, "repo"), get(r, "number"));
            pick(
                format!("🐙 새 PR {repo}#{n}"),
                format!("🐙 New PR {repo}#{n}"),
            )
        }
        "github.notification" => {
            let (repo, reason) = (get(r, "repo"), get(r, "reason"));
            pick(
                format!("🔔 GitHub {repo}: {reason}"),
                format!("🔔 GitHub {repo}: {reason}"),
            )
        }
        "pr.feedback" => {
            let (pr, who) = (get(r, "pr"), get(r, "author"));
            pick(
                format!("💬 {pr}: {who}의 피드백"),
                format!("💬 {pr}: feedback from {who}"),
            )
        }
        "pr.check_failed" => {
            let (pr, check) = (get(r, "pr"), get(r, "check"));
            pick(
                format!("❌ {pr}: 체크 {check} 실패"),
                format!("❌ {pr}: check {check} failed"),
            )
        }
        "pr.merged" => {
            let pr = get(r, "pr");
            pick(format!("🟣 {pr} 병합됨"), format!("🟣 {pr} merged"))
        }
        "pr.closed" => {
            let pr = get(r, "pr");
            pick(format!("⚪ {pr} 닫힘"), format!("⚪ {pr} closed"))
        }
        "items.new" => pick(
            format!("📬 새 소식 · {job}"),
            format!("📬 New item · {job}"),
        ),
        _ => plain(&r.text),
    }
}

/// The body under an alert's title, from the event's fields.
pub(crate) fn detail(r: &Recent, lang: Language) -> String {
    let ko = lang == Language::Korean;
    match r.kind.as_str() {
        "backup.refused" => {
            let (rule, files) = (get(r, "rule"), get(r, "files"));
            if ko {
                format!("아무것도 커밋하지 않았어요.\n규칙: {rule}\n파일: {files}")
            } else {
                format!("Nothing was committed.\nRule: {rule}\nFiles: {files}")
            }
        }
        "github.pr" => {
            let (title, author, url) = (get(r, "title"), get(r, "author"), get(r, "url"));
            format!("{title}\n{author} · {url}")
        }
        "github.notification" => {
            let (title, kind) = (get(r, "title"), get(r, "kind"));
            format!("{kind}: {title}")
        }
        "pr.feedback" => {
            let (what, excerpt, url) = (get(r, "what"), get(r, "excerpt"), get(r, "url"));
            format!("{what}: {excerpt}\n{url}")
        }
        "pr.check_failed" => {
            let (conclusion, head) = (get(r, "conclusion"), get(r, "head"));
            format!("{conclusion} · {head}")
        }
        "pr.merged" => get(r, "commit"),
        "items.new" => get(r, "title"),
        _ => String::new(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sample() -> Panel {
        Panel {
            host: Host {
                load: Some(38.0),
                memory_free: Some(62.0),
                disk_free_gb: Some(210.4),
                sessions: 3,
                max_sessions: 20,
                state: HostState::Ready,
            },
            limits: Some(vec![
                Limit {
                    provider: "anthropic".into(),
                    label: "5h".into(),
                    percent: Some(64.0),
                    reset_ms: Some(1_800_000_000_000),
                },
                Limit {
                    provider: "openai-codex".into(),
                    label: "weekly".into(),
                    percent: Some(97.0),
                    reset_ms: None,
                },
            ]),
            people: People {
                lead: LeadState::Working,
                model: Some("anthropic/claude-opus-5-5".into()),
                fallback: None,
                running: 2,
                waiting: 1,
                models: vec![
                    "anthropic/claude-opus-5-5".into(),
                    "openai-codex/gpt-5.5".into(),
                    "anthropic/claude-sonnet-5".into(),
                ],
                workers: Vec::new(),
            },
            voice: None,
            jobs: 5,
            issues: Vec::new(),
            recent: vec![Recent {
                at_ms: 1_700_000_000_000,
                kind: "github.pr".into(),
                job: "watch".into(),
                fields: Some(r#"{"repo":"me/app","number":"12"}"#.into()),
                text: "new PR me/app#12".into(),
            }],
            muted_until_ms: None,
        }
    }

    /// A worker as the hub knows it, with `lanes` open lanes, `lost` of them lost.
    pub(crate) fn worker(
        name: &str,
        state: crate::worker::link::State,
        lanes: usize,
        lost: usize,
    ) -> WorkerLine {
        WorkerLine {
            view: crate::worker::link::View {
                name: name.into(),
                display: name.into(),
                destination: "dev@box".into(),
                port: 22,
                state,
                reason: None,
                version: Some("0.2.9".into()),
                protocol: Some(2),
                bridge: Some(1),
                os: Some("linux".into()),
                arch: Some("x86_64".into()),
                omp: Some("omp/19.1.1".into()),
                lanes: 0,
                lanes_max: 2,
                seen_ms: Some(1_795_660_000_000),
                repos: vec!["github.com/vntrevx/cataly".into()],
                tailscale: false,
                update: None,
                checked_ms: None,
                resources: None,
            },
            lanes,
            lost,
        }
    }

    /// The worker sections of a panel: each line and its details button.
    /// The details name each fact the hub knows of the worker, and an installed update that waits
    /// for it to be idle, in the owner's language.
    #[test]
    fn worker_details_name_every_fact() {
        use crate::worker::link::{Outcome, State, Update};
        let mut w = worker("linux-box", State::Offline, 2, 1);
        w.view.display = "Linux Box".into();
        w.view.reason = Some("unreachable: ssh: connect to host box".into());
        w.view.tailscale = true;
        w.view.update = Some(Update {
            at_ms: 1_795_660_100_000,
            outcome: Outcome::Updated {
                from: "0.2.8".into(),
                to: "0.2.9".into(),
            },
        });
        let body = worker_details(&w, Language::Korean, false);
        assert_eq!(body["type"], 4);
        assert_eq!(body["data"]["flags"], EPHEMERAL | COMPONENTS_V2);
        assert_eq!(
            texts(&body["data"]),
            "## 🛰️ Linux Box (linux-box)\n\
             상태: 🟡 다시 연결 중\n\
             -# unreachable: ssh: connect to host box\n\
             Cataly: 0.2.9\n\
             최근 업데이트: 업데이트됨 0.2.8 → 0.2.9 · <t:1795660100:R>\n\
             프로토콜: 워커 2 · 브리지 1\n\
             OS: linux x86\\_64\n\
             OMP: omp/19.1.1\n\
             레인: 2/2 (다시 연결을 기다리는 레인 1)\n\
             마지막 연결: <t:1795660000:R>\n\
             마지막 확인: 없음\n\
             저장소 1개 · Tailscale 사용"
        );
        w.view.update = Some(Update {
            at_ms: 1,
            outcome: Outcome::Pending {
                from: "0.2.9".into(),
                to: "0.3.0".into(),
            },
        });
        let mut fresh = worker("box", State::Online, 0, 0);
        fresh.view.update.clone_from(&w.view.update);
        fresh.view.version = None;
        fresh.view.seen_ms = None;
        assert_eq!(
            texts(&worker_details(&fresh, Language::English, false)["data"]),
            "## 🛰️ box\n\
             State: 🟢 online\n\
             Cataly: unknown\n\
             ⏳ installed 0.3.0, applies when idle\n\
             Protocols: worker 2 · bridge 1\n\
             OS: linux x86\\_64\n\
             OMP: omp/19.1.1\n\
             Lanes: 0/2\n\
             Last seen: never\n\
             Last checked: never\n\
             Repositories: 1 · Tailscale off"
        );
        let ko = texts(&worker_details(&w, Language::Korean, false)["data"]);
        assert!(ko.contains("\n⏳ 0.3.0 설치됨, 쉴 때 적용돼요\n"), "{ko}");
        assert!(!ko.contains("최근 업데이트"), "{ko}");
    }

    /// A checked worker's details show its figures with the load bar and when they were read, when
    /// it was last checked, and that the press started a new check.
    #[test]
    fn worker_details_show_the_last_check_and_a_new_one() {
        use crate::worker::link::{Resources, State};
        let mut w = worker("cue", State::Idle, 0, 0);
        w.view.checked_ms = Some(1_795_660_200_000);
        w.view.resources = Some(Resources {
            load: Some(13),
            memory_free: Some(61),
            disk_free_gb: None,
            at_ms: 1_795_660_200_000,
        });
        let ko = texts(&worker_details(&w, Language::Korean, true)["data"]);
        assert!(ko.contains("\n상태: ⚪ 쉬는 중 (연결 가능)\n"), "{ko}");
        assert!(
            ko.contains(
                "\n레인: 0/2\n\
                 부하: `▰▱▱▱▱▱▱▱` 15% · 메모리 여유 60% · 디스크 여유 ? · <t:1795660200:R>\n\
                 마지막 연결: <t:1795660000:R>\n\
                 마지막 확인: <t:1795660200:R>\n"
            ),
            "{ko}"
        );
        assert!(
            ko.ends_with("\n🔄 지금 확인하고 있어요. 끝나면 상황판에 반영돼요."),
            "{ko}"
        );
        let en = texts(&worker_details(&w, Language::English, false)["data"]);
        assert!(
            en.contains("\nLoad: `▰▱▱▱▱▱▱▱` 15% · memory free 60% · disk free ? · "),
            "{en}"
        );
        assert!(!en.contains("🔄"), "{en}");
    }

    /// The workers the panel only counts are chosen from one select: 25 at most, the rest named.
    #[test]
    fn the_worker_select_lists_the_rest() {
        use crate::worker::link::State;
        let rest: Vec<WorkerLine> = (0..3)
            .map(|i| worker(&format!("w{i}"), State::Idle, 0, 0))
            .collect();
        let body = worker_picker(&rest, Language::Korean);
        assert_eq!(body["data"]["flags"], EPHEMERAL);
        let select = &body["data"]["components"][0]["components"][0];
        assert_eq!(select["type"], 3);
        assert_eq!(select["custom_id"], WORKER_PICK);
        assert_eq!(
            select["options"][1],
            json!({"label": "w1", "value": "w1", "description": "⚪ 쉬는 중 · Cataly 0.2.9"})
        );
        let many: Vec<WorkerLine> = (0..30)
            .map(|i| worker(&format!("w{i}"), State::Idle, 0, 0))
            .collect();
        let body = worker_picker(&many, Language::English);
        let options = body["data"]["components"][0]["components"][0]["options"]
            .as_array()
            .unwrap();
        assert_eq!(options.len(), PICKER_MAX);
        assert!(
            body["data"]["content"]
                .as_str()
                .unwrap()
                .ends_with("`cataly worker list` shows the other 5.")
        );
    }

    /// The panel's container: its accent colour and parts.
    fn container(body: &Value) -> &Value {
        &body["components"][0]
    }

    /// Every component of a message, at every depth, in order.
    fn components(v: &Value) -> Vec<&Value> {
        let mut out = Vec::new();
        let children = v["components"].as_array().into_iter().flatten();
        for c in children.chain(v.get("accessory")) {
            out.push(c);
            out.extend(components(c));
        }
        out
    }

    /// The text displays' contents, one per line.
    fn texts(body: &Value) -> String {
        components(body)
            .into_iter()
            .filter(|c| c["type"] == 10)
            .map(|c| c["content"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The buttons' labels and styles, in order.
    fn buttons(body: &Value) -> Vec<(&str, &str, u64)> {
        components(body)
            .into_iter()
            .filter(|c| c["type"] == 2)
            .map(|b| {
                let label = b["label"].as_str().unwrap();
                (
                    label,
                    b["custom_id"].as_str().unwrap(),
                    b["style"].as_u64().unwrap(),
                )
            })
            .collect()
    }

    /// The first text display: the overline, the headline and what keeps it from green.
    /// The projected headline as the summary under its level's mark, then the reasons.
    fn header(p: &Panel, lang: Language) -> String {
        let view = panel(p, lang, "x");
        let mark = match view["level"].as_str().unwrap() {
            "fine" => "🟢",
            "watch" => "🟡",
            _ => "🔴",
        };
        let mut h = format!("-#\n## {mark} {}", view["summary"].as_str().unwrap());
        let reasons = view["reasons"].as_str().unwrap();
        if !reasons.is_empty() {
            h.push('\n');
            h.push_str(reasons);
        }
        h
    }

    /// The reasons go on the line under the headline, the most serious first.
    #[test]
    fn the_headline_names_what_needs_the_owner() {
        let mut p = sample();
        p.host.state = HostState::Alert(Causes {
            disk: false,
            memory: false,
            load: true,
        });
        p.people.lead = LeadState::Held;
        p.issues = vec![
            Issue {
                job: "backup".into(),
                failures: 2,
                needs_ack: false,
            },
            Issue {
                job: "mail".into(),
                failures: 1,
                needs_ack: false,
            },
        ];
        assert_eq!(p.level(), Level::Act);
        assert_eq!(
            panel(&p, Language::English, "x")["level"],
            "act"
        );
        assert!(
            header(&p, Language::Korean).ends_with(
                "\n## 🔴 확인이 필요해요\n서버 부하 40% · 리드 보류 · 작업 실패 (backup) · openai-codex 한도 97% · 외 1개"
            ),
            "{}",
            header(&p, Language::Korean)
        );
        assert!(header(&p, Language::English).ends_with(
            "\n## 🔴 Needs you\nhost load 40% · lead held · job failing (backup) · openai-codex limit 97% · 1 more"
        ));
        // One job with one failure is worth a look, not red.
        let mut p = sample();
        p.limits = Some(Vec::new());
        p.people.lead = LeadState::Error;
        p.issues = vec![Issue {
            job: "mail".into(),
            failures: 1,
            needs_ack: false,
        }];
        assert_eq!(p.level(), Level::Watch);
        assert!(
            header(&p, Language::English)
                .ends_with("\n## 🟡 Worth a look\njob error (mail) · lead error")
        );
    }

    /// An embed whose total is over 6000 shortens its longest values until it fits; an alert's
    /// title stays within its limit.
    #[test]
    fn embeds_stay_within_discord_limits() {
        let fat = json!({ "title": "t", "description": "d".repeat(3000), "fields": [
            { "name": "a", "value": "a".repeat(1024) }, { "name": "b", "value": "b".repeat(1024) },
            { "name": "c", "value": "c".repeat(1024) }, { "name": "d", "value": "d".repeat(1024) }] });
        assert!(embed_size(&fit(fat)) <= EMBED_TOTAL_MAX);
        let alert = alert(
            &"t".repeat(400),
            &"d".repeat(5000),
            0,
            Level::Act,
            Language::Korean,
        );
        assert!(embed_size(&alert["embeds"][0]) <= EMBED_TOTAL_MAX);
        assert!(
            alert["embeds"][0]["title"]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= TITLE_MAX
        );
    }

    #[test]
    fn words_and_bars() {
        assert_eq!(bar(0.0), "`▱▱▱▱▱▱▱▱`");
        assert_eq!(bar(100.0), "`▰▰▰▰▰▰▰▰`");
        assert_eq!(bar(250.0), "`▰▰▰▰▰▰▰▰`");
        assert_eq!(minutes_words(60, Language::Korean), "1시간");
        assert_eq!(minutes_words(90, Language::Korean), "1시간 30분");
        assert_eq!(minutes_words(30, Language::English), "30 min");
        assert_eq!(plain("a_b `x`\n"), "a\\_b \\`x\\` ");
        let r = Recent {
            at_ms: 0,
            kind: "items.new".into(),
            job: "gsc".into(),
            fields: Some(r#"{"title":"New issue on your site"}"#.into()),
            text: "gsc: New issue on your site".into(),
        };
        assert_eq!(line(&r, Language::Korean), "📬 새 소식 · gsc");
        assert_eq!(line(&r, Language::English), "📬 New item · gsc");
        assert_eq!(detail(&r, Language::Korean), "New issue on your site");
        let done = resolved("🔥 서버", "부하 172%", 0, 600_000, Language::Korean);
        assert!(
            done["embeds"][0]["title"]
                .as_str()
                .unwrap()
                .starts_with("✅ 해결됨 · ")
        );
        assert_eq!(done["embeds"][0]["color"], GREEN);
    }

    /// The live panel of 0.1.4: the lead alone on anthropic, `openai-codex` and `devin` at 100 %,
    /// six jobs all fine.
    fn spent_elsewhere() -> Panel {
        let mut p = sample();
        let limit = |provider: &str, percent: f64| {
            let mut l = p.limits.iter().flatten().next().cloned().unwrap();
            l.provider = provider.into();
            l.percent = Some(percent);
            l
        };
        p.limits = Some(vec![
            limit("openai-codex", 100.0),
            limit("anthropic", 40.0),
            limit("devin", 100.0),
        ]);
        p.jobs = 6;
        p.issues.clear();
        p.people.running = 0;
        p.people.waiting = 0;
        p.people.models = vec!["anthropic/claude-opus-5-5".into()];
        p.host.sessions = p.people.models.len();
        p
    }

    #[test]
    fn a_spent_provider_no_live_session_uses_stays_green() {
        let p = spent_elsewhere();
        assert_eq!(p.level(), Level::Fine);
        let ko = panel(&p, Language::Korean, "x");
        assert_eq!(ko["level"], "fine");
        for lang in [Language::Korean, Language::English] {
            let d = header(&p, lang);
            assert!(!d.contains('⛔') && !d.contains("🔋"), "{d}");
        }
        assert!(header(&p, Language::English).ends_with("\n## 🟢 All fine"));
        assert_eq!(ko["limits"][2]["percent"], 100.0, "the figures stay");
        assert_eq!(ko["limits"][2]["high"], false);
    }

    #[test]
    fn a_limit_turns_amber_at_ninety_per_cent() {
        let mut p = spent_elsewhere();
        let anthropic = |p: &mut Panel, percent: f64| {
            for l in p.limits.iter_mut().flatten() {
                if l.provider == "anthropic" {
                    l.percent = Some(percent);
                }
            }
        };
        anthropic(&mut p, 85.0);
        assert_eq!(p.level(), Level::Fine);
        anthropic(&mut p, 90.0);
        assert_eq!(p.level(), Level::Watch);
        assert_eq!(
            panel(&p, Language::English, "x")["level"],
            "watch"
        );
        assert!(
            header(&p, Language::English).ends_with("\n## 🟡 Worth a look\nanthropic limit 90%")
        );
        // A lane on a spent provider counts as much as the lead.
        let mut p = spent_elsewhere();
        p.people.models.push("devin/swe-1".into());
        assert_eq!(p.level(), Level::Watch);
        // A lead held by OMP's usage limit needs the owner.
        let mut p = spent_elsewhere();
        p.people.lead = LeadState::Held;
        assert_eq!(p.level(), Level::Act);
    }

    /// Every red or yellow reason is named after the summary, most serious first, in both languages;
    /// the host label names its cause.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn the_summary_names_every_reason() {
        let calm = || {
            let mut p = spent_elsewhere();
            p.limits = Some(Vec::new());
            p
        };
        let cause = |disk, memory, load| Causes { disk, memory, load };
        let issue = |job: &str, failures, needs_ack| Issue {
            job: job.into(),
            failures,
            needs_ack,
        };
        // The headline and the reason line under it, as `summary: reasons`.
        let head = |p: &Panel, lang| {
            let h = header(p, lang);
            let mut lines = h.lines().skip(1);
            let summary = lines.next().unwrap().trim_start_matches("## ").to_string();
            match lines.next() {
                Some(reasons) => format!("{summary}: {reasons}"),
                None => summary,
            }
        };
        let host = |p: &Panel, lang| panel(p, lang, "x")["host"]["text"].as_str().unwrap().to_string();
        let p = calm();
        assert_eq!(head(&p, Language::Korean), "🟢 모두 정상");
        assert_eq!(head(&p, Language::English), "🟢 All fine");
        // The live panel of the report: 20 % load, 3 GB of disk free.
        let mut disk = calm();
        disk.host.load = Some(20.0);
        disk.host.memory_free = Some(75.0);
        disk.host.disk_free_gb = Some(3.2);
        disk.host.state = HostState::Alert(cause(true, false, false));
        assert_eq!(disk.level(), Level::Act);
        assert_eq!(
            head(&disk, Language::Korean),
            "🔴 확인이 필요해요: 디스크 여유 3 GB"
        );
        assert_eq!(
            head(&disk, Language::English),
            "🔴 Needs you: disk free 3 GB"
        );
        let ko = host(&disk, Language::Korean);
        assert!(
            ko.contains("20% · 디스크 부족") && !ko.contains("과부하"),
            "{ko}"
        );
        assert!(host(&disk, Language::English).contains("20% · low disk"));
        let mut memory = calm();
        memory.host.memory_free = Some(8.0);
        memory.host.state = HostState::Alert(cause(false, true, false));
        assert_eq!(
            head(&memory, Language::Korean),
            "🔴 확인이 필요해요: 메모리 여유 10%"
        );
        assert_eq!(
            head(&memory, Language::English),
            "🔴 Needs you: memory free 10%"
        );
        assert!(host(&memory, Language::Korean).contains("· 메모리 부족"));
        assert!(host(&memory, Language::English).contains("· low memory"));
        let mut load = calm();
        load.host.load = Some(172.0);
        load.host.state = HostState::Alert(cause(false, false, true));
        assert_eq!(
            head(&load, Language::Korean),
            "🔴 확인이 필요해요: 서버 부하 170%"
        );
        assert_eq!(
            head(&load, Language::English),
            "🔴 Needs you: host load 170%"
        );
        assert!(host(&load, Language::Korean).contains("· 과부하"));
        assert!(host(&load, Language::English).contains("· overloaded"));
        // Several at once: all named, the most serious first; red before yellow.
        let mut many = disk.clone();
        many.host.load = Some(172.0);
        many.host.state = HostState::Alert(cause(true, false, true));
        many.issues = vec![issue("github", 3, false), issue("mail", 1, false)];
        many.people.lead = LeadState::Held;
        assert_eq!(
            head(&many, Language::Korean),
            "🔴 확인이 필요해요: 디스크 여유 3 GB · 서버 부하 170% · 리드 보류 · 작업 실패 (github) · 외 1개"
        );
        assert_eq!(
            head(&many, Language::English),
            "🔴 Needs you: disk free 3 GB · host load 170% · lead held · job failing (github) · 1 more"
        );
        assert!(host(&many, Language::Korean).contains("디스크 부족 · 과부하"));
        let mut jobs = calm();
        jobs.issues = vec![issue("github", 2, false), issue("backup", 0, true)];
        assert_eq!(
            head(&jobs, Language::Korean),
            "🔴 확인이 필요해요: 작업 실패 (github) · 작업 확인 필요 (backup)"
        );
        assert_eq!(
            head(&jobs, Language::English),
            "🔴 Needs you: job failing (github) · job needs your ack (backup)"
        );
        let mut on_hold = calm();
        on_hold.people.lead = LeadState::Held;
        assert_eq!(
            head(&on_hold, Language::Korean),
            "🔴 확인이 필요해요: 리드 보류"
        );
        assert_eq!(head(&on_hold, Language::English), "🔴 Needs you: lead held");
        // Yellow.
        let mut limit = spent_elsewhere();
        for l in limit.limits.iter_mut().flatten() {
            if l.provider == "anthropic" {
                l.percent = Some(100.0);
            }
        }
        assert_eq!(
            head(&limit, Language::Korean),
            "🟡 살펴볼 것이 있어요: anthropic 한도 100%"
        );
        assert_eq!(
            head(&limit, Language::English),
            "🟡 Worth a look: anthropic limit 100%"
        );
        let mut watch = calm();
        watch.host.state = HostState::Busy;
        watch.issues = vec![issue("mail", 1, false)];
        watch.people.lead = LeadState::Error;
        assert_eq!(
            head(&watch, Language::Korean),
            "🟡 살펴볼 것이 있어요: 작업 오류 (mail) · 리드 오류 · 서버 바쁨"
        );
        assert_eq!(
            head(&watch, Language::English),
            "🟡 Worth a look: job error (mail) · lead error · host busy"
        );
        let mut recovering = calm();
        recovering.host.state = HostState::Recovering;
        assert_eq!(
            head(&recovering, Language::Korean),
            "🟡 살펴볼 것이 있어요: 서버 회복 중"
        );
        assert_eq!(
            head(&recovering, Language::English),
            "🟡 Worth a look: host recovering"
        );
        assert!(host(&recovering, Language::Korean).contains("· 회복 중"));
        assert!(host(&recovering, Language::English).contains("· recovering"));
        let mut restarting = calm();
        restarting.people.lead = LeadState::Recovering;
        assert_eq!(
            head(&restarting, Language::Korean),
            "🟡 살펴볼 것이 있어요: 리드 복구 중"
        );
        assert_eq!(
            head(&restarting, Language::English),
            "🟡 Worth a look: lead recovering"
        );
    }

    /// The recent line of a host alert names its cause.
    #[test]
    fn a_host_alert_line_names_its_cause() {
        let alert = |cause: Option<&str>| Recent {
            at_ms: 0,
            kind: "pressure.alert".into(),
            job: "host".into(),
            fields: cause.map(|c| format!(r#"{{"reasons":"x","cause":"{c}"}}"#)),
            text: "host under pressure: x".into(),
        };
        for (cause, ko, en) in [
            (
                Some("disk"),
                "💾 디스크 여유가 5분 넘게 부족해요",
                "💾 Disk space low for 5+ minutes",
            ),
            (
                Some("memory"),
                "🧠 메모리 여유가 5분 넘게 부족해요",
                "🧠 Memory low for 5+ minutes",
            ),
            (
                Some("load"),
                "🔥 서버 부하가 5분 넘게 높아요",
                "🔥 Host load high for 5+ minutes",
            ),
            (
                Some("disk,load"),
                "🔥 서버 문제가 5분 넘게 계속돼요: 디스크 부족 · 과부하",
                "🔥 Host trouble for 5+ minutes: low disk · overloaded",
            ),
            (
                None,
                "⚠️ 서버 점검이 5분 넘게 실패해요",
                "⚠️ Host checks failing for 5+ minutes",
            ),
        ] {
            assert_eq!(line(&alert(cause), Language::Korean), ko);
            assert_eq!(line(&alert(cause), Language::English), en);
        }
    }
}
