//! The Operations view and event labels in the owner's language.

use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::config::Language;
use crate::jobs::event::field;
use crate::jobs::owner::pressure::Causes;

const ISSUES_SHOWN: usize = 3;
const BAR_CELLS: usize = 8;

/// A limit of a provider a live session uses at this per cent or more makes the panel worth a look.
const HIGH_LIMIT: f64 = 90.0;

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

/// Workers summarized on the Operations overview.
const WORKERS_SHOWN: usize = 4;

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
fn worker_state(w: &WorkerLine, lang: Language) -> (&'static str, &'static str) {
    use crate::worker::link::State;
    match w.view.state {
        State::Online => ("online", t(lang, "연결됨", "online")),
        State::Idle | State::Offline if w.lost > 0 => {
            ("reconnecting", t(lang, "다시 연결 중", "reconnecting"))
        }
        State::Idle if w.view.checked_ms.is_some() => {
            ("reachable", t(lang, "쉬는 중 (연결 가능)", "idle (reachable)"))
        }
        State::Idle => ("idle", t(lang, "쉬는 중", "idle")),
        State::Offline => ("offline", t(lang, "연결 끊김", "offline")),
        State::Refused => ("refused", t(lang, "연결 거부", "refused")),
        State::Incompatible => ("incompatible", t(lang, "버전 비호환", "incompatible")),
    }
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

/// Korean or English.
fn t(lang: Language, ko: &'static str, en: &'static str) -> &'static str {
    match lang {
        Language::Korean => ko,
        Language::English => en,
    }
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

/// Escapes Markdown and flattens control characters in labels and posted details.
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
    let recent = super::alerts::recent(&p.recent, lang);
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
    let (status, label) = worker_state(w, lang);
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
        "status": status,
        "status_text": label,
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

    #[test]
    fn worker_projection_keeps_reconnect_and_update_facts() {
        use crate::worker::link::{Outcome, State, Update};
        let mut p = sample();
        let mut reconnecting = worker("linux-box", State::Offline, 2, 1);
        reconnecting.view.display = "Linux Box".into();
        reconnecting.view.reason = Some("unreachable: ssh: connect to host box".into());
        reconnecting.view.tailscale = true;
        reconnecting.view.update = Some(Update {
            at_ms: 1_795_660_100_000,
            outcome: Outcome::Updated {
                from: "0.2.8".into(),
                to: "0.2.9".into(),
            },
        });
        let mut online = worker("box", State::Online, 0, 0);
        online.view.update = Some(Update {
            at_ms: 1_795_660_200_000,
            outcome: Outcome::Pending {
                from: "0.2.9".into(),
                to: "0.3.0".into(),
            },
        });
        online.view.version = None;
        online.view.seen_ms = None;
        p.people.workers = vec![reconnecting, online];

        let ko = panel(&p, Language::Korean, "x");
        let reconnecting = &ko["people"]["workers"][0];
        assert_eq!(
            reconnecting,
            &json!({
                "name": "linux-box", "display": "Linux Box",
                "status": "reconnecting", "status_text": "다시 연결 중",
                "version": "0.2.9", "lanes": 2, "max_lanes": 2, "lost": 1,
                "load_percent": null, "memory_free_percent": null, "disk_free_gb": null,
                "seen_ms": 1_795_660_000_000_i64, "checked_ms": null,
                "reason": "unreachable: ssh: connect to host box",
                "os": "linux", "arch": "x86_64", "omp": "omp/19.1.1",
                "repos": 1, "tailscale": true,
                "update": {
                    "at_ms": 1_795_660_100_000_i64, "pending": false,
                    "text": "업데이트됨 0.2.8 → 0.2.9",
                },
            })
        );
        let en = panel(&p, Language::English, "x");
        let online = &en["people"]["workers"][1];
        assert_eq!(online["status"], "online");
        assert!(online["version"].is_null());
        assert!(online["seen_ms"].is_null());
        assert_eq!(online["update"]["pending"], true);
        assert_eq!(online["update"]["at_ms"], 1_795_660_200_000_i64);
        for update in [&online["update"], &ko["people"]["workers"][1]["update"]] {
            assert!(update["text"].as_str().unwrap().contains("0.3.0"));
        }
    }

    #[test]
    fn only_a_reachable_worker_projects_last_checked_resources() {
        use crate::worker::link::{Resources, State};
        let mut w = worker("cue", State::Idle, 0, 0);
        w.view.checked_ms = Some(1_795_660_200_000);
        w.view.resources = Some(Resources {
            load: Some(13),
            memory_free: Some(61),
            disk_free_gb: None,
            at_ms: 1_795_660_200_000,
        });
        let mut p = sample();
        p.people.workers = vec![w];
        for lang in [Language::Korean, Language::English] {
            let view = panel(&p, lang, "x");
            let reachable = &view["people"]["workers"][0];
            assert_eq!(reachable["status"], "reachable");
            assert_eq!(reachable["load_percent"], 13);
            assert_eq!(reachable["memory_free_percent"], 61);
            assert!(reachable["disk_free_gb"].is_null());
            assert_eq!(reachable["seen_ms"], 1_795_660_000_000_i64);
            assert_eq!(reachable["checked_ms"], 1_795_660_200_000_i64);
        }
        p.people.workers[0].view.state = State::Offline;
        let view = panel(&p, Language::English, "x");
        let offline = &view["people"]["workers"][0];
        assert_eq!(offline["status"], "offline");
        assert!(offline["load_percent"].is_null());
        assert!(offline["memory_free_percent"].is_null());
        assert_eq!(offline["checked_ms"], 1_795_660_200_000_i64);
    }

    /// The projected headline as the summary under its level's mark, then the reasons.
    fn header(p: &Panel, lang: Language) -> String {
        let view = panel(p, lang, "x");
        let mark = match view["level"].as_str().unwrap() {
            "fine" => "🟢",
            "watch" => "🟡",
            _ => "🔴",
        };
        let mut h = format!("{mark} {}", view["summary"].as_str().unwrap());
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
                "🔴 확인이 필요해요\n서버 부하 40% · 리드 보류 · 작업 실패 (backup) · openai-codex 한도 97% · 외 1개"
            ),
            "{}",
            header(&p, Language::Korean)
        );
        assert!(header(&p, Language::English).ends_with(
            "🔴 Needs you\nhost load 40% · lead held · job failing (backup) · openai-codex limit 97% · 1 more"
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
                .ends_with("🟡 Worth a look\njob error (mail) · lead error")
        );
    }

    #[test]
    fn panel_and_alert_text_preserve_labels_and_bound_load_bars() {
        assert_eq!(bar(0.0), "`▱▱▱▱▱▱▱▱`");
        assert_eq!(bar(100.0), "`▰▰▰▰▰▰▰▰`");
        assert_eq!(bar(250.0), "`▰▰▰▰▰▰▰▰`");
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
        assert_eq!(header(&p, Language::English), "🟢 All fine");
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
            header(&p, Language::English).ends_with("🟡 Worth a look\nanthropic limit 90%")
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
        let head = |p: &Panel, lang| header(p, lang).replace('\n', ": ");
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
