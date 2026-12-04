//! The owner panel reads live hub state; alert delivery is durable and rate-limited per destination.

mod alerts;
pub(crate) mod render;
pub(crate) mod voice;

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, Notify};

use self::render::{Host, HostState, Issue, Limit, Panel, People, Recent};
use super::{Ctx, Jobs, JobsError};
use crate::config::ops::{AlertKind, OpsSettings};
use crate::config::{Config, Destination, Language, Owner, Work, file};
use crate::host::{Runtime, lead::Lead};
use crate::jobs::owner::pressure::{self, ALERT_AFTER_MS};
use crate::lanes::{BoxFut, docs};
use crate::log;
use crate::proto::JobView;
use crate::relay::web;
use crate::store::{EventRecord, Store};
use crate::sys::now_ms;

/// The alert's message IDs refer to posts in this store, never to an old external room.
const STATE: &str = "web_ops";
/// Keep the existing owner's mute when switching transports.
const MUTE_STATE: &str = "ops";
const MUTE_ID: &str = "mute";
/// Samples and checks this often when nothing wakes the panel earlier.
const EVERY: Duration = Duration::from_secs(30);
const HOUR_MS: i64 = 3_600_000;
const RECENT_KEEP: usize = 3;
const RESOLVED_KEEP_MS: i64 = 24 * HOUR_MS;
/// Failed runs or ticks in a row that make a job alert; a transient tick failure is reported from
/// this count too.
pub(crate) const JOB_FAILURES: i64 = 2;

/// The lead, the lanes and the workers as the panel shows them; set by the hub once all exist, and
/// the panel's first pass waits for it.
pub(crate) type PeopleFn = Arc<dyn Fn() -> BoxFut<'static, People> + Send + Sync>;
type VoiceFn = Arc<dyn Fn() -> BoxFut<'static, Option<voice::Voice>> + Send + Sync>;

#[derive(Default)]
pub(crate) struct Ops {
    wake: Notify,
    people: OnceLock<PeopleFn>,
    voice: OnceLock<VoiceFn>,
    /// Serialize event delivery with the periodic job scan and mute changes.
    state: AsyncMutex<()>,
    config_edit: AsyncMutex<()>,
    #[cfg(debug_assertions)]
    asked: Notify,
}

impl Ops {
    /// The panel's people, its last fact the hub wires: this wakes the panel for its first pass.
    pub(crate) fn set_people(&self, people: PeopleFn) {
        let _ = self.people.set(people);
        self.wake.notify_one();
    }

    #[cfg(feature = "voice")]
    pub(crate) fn set_voice(&self, voice: VoiceFn) {
        let _ = self.voice.set(voice);
    }

    /// Debug builds only: waits until the panel waits for its people.
    #[cfg(debug_assertions)]
    pub(crate) async fn asked(&self) {
        self.asked.notified().await;
    }
}

/// The ops room's own record: alerts, when each kind last posted, and the recent list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct State {
    alerts: BTreeMap<String, Alert>,
    posted: BTreeMap<String, i64>,
    recent: Vec<Recent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Alert {
    title: String,
    detail: String,
    opened_ms: i64,
    /// The alert post, when one was made.
    message: Option<String>,
    resolved_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Mute {
    until_ms: Option<i64>,
}

/// What an event means for the alerts.
enum Act {
    Open(String, AlertKind),
    Close(String),
    Once(AlertKind),
    Nothing,
}

fn act(e: &EventRecord) -> Act {
    let key = |what: &str| format!("{what}:{}", e.job);
    match e.kind.as_str() {
        "pressure.alert" => Act::Open("pressure".into(), AlertKind::Pressure),
        "pressure.clear" => Act::Close("pressure".into()),
        "quota.level" => Act::Once(AlertKind::Quota),
        "backup.refused" => Act::Open(key("backup"), AlertKind::Backup),
        "backup.clean" => Act::Close(key("backup")),
        "github.pr" | "github.notification" | "pr.feedback" | "pr.check_failed" | "pr.merged" => {
            Act::Once(AlertKind::Github)
        }
        "items.new" => Act::Once(AlertKind::Mail),
        _ => Act::Nothing,
    }
}

/// Events the recent list leaves out: the panel shows them already, or they are routine.
fn routine(e: &EventRecord) -> bool {
    matches!(
        e.kind.as_str(),
        "pressure.ready" | "pressure.busy" | "pr.baseline" | "pr.pushed" | "run.skipped"
    ) || (e.kind == "run.done" && e.severity == "info")
}

fn recent_of(e: &EventRecord) -> Recent {
    Recent {
        at_ms: e.at_ms,
        kind: e.kind.clone(),
        job: e.job.clone(),
        fields: e.fields.clone(),
        text: e.text.clone(),
    }
}

/// Facts an alert's words need besides its event.
#[derive(Debug, Clone, Default)]
pub(crate) struct Extra {
    /// The host line for a pressure alert.
    pub(crate) host: String,
}

pub(crate) struct Turn<'a> {
    pub(crate) store: &'a Store,
    pub(crate) settings: &'a OpsSettings,
    pub(crate) lang: Language,
    pub(crate) dest: &'a str,
    pub(crate) room: &'a str,
    pub(crate) now: i64,
}

impl Turn<'_> {
    pub(crate) async fn run(
        &self,
        events: &[EventRecord],
        jobs: Option<&[JobView]>,
        extra: &Extra,
    ) -> Result<(), String> {
        let (mut state, revision) = docs::get::<State>(self.store, STATE, self.dest)
            .await?
            .unwrap_or_default();
        let before = state.clone();
        let muted = muted_until(self.store, self.now).await?;
        for e in events {
            let recent = recent_of(e);
            let title = render::line(&recent, self.lang);
            let detail = if e.kind == "pressure.alert" {
                extra.host.clone()
            } else {
                render::detail(&recent, self.lang)
            };
            if !routine(e) {
                state.recent.push(recent);
            }
            let seed = format!("ops:{}:event:{}", self.dest, e.id);
            match act(e) {
                Act::Open(key, kind) => {
                    self.open(&mut state, &key, kind, &title, &detail, &seed, muted)
                        .await?
                }
                Act::Close(key) => self.close(&mut state, &key).await?,
                Act::Once(kind) => {
                    self.post(&mut state, kind, &title, &detail, &seed, muted)
                        .await?;
                }
                Act::Nothing => {}
            }
        }
        let excess = state.recent.len().saturating_sub(RECENT_KEEP);
        state.recent.drain(..excess);
        if let Some(jobs) = jobs {
            self.jobs(&mut state, jobs, muted).await?;
        }
        state.alerts.retain(|_, a| {
            a.resolved_ms
                .is_none_or(|t| self.now.saturating_sub(t) < RESOLVED_KEEP_MS)
        });
        state
            .posted
            .retain(|_, t| self.now.saturating_sub(*t) < HOUR_MS);
        if state != before {
            docs::put(self.store, STATE, self.dest, &state, Some(revision)).await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn open(
        &self,
        state: &mut State,
        key: &str,
        kind: AlertKind,
        title: &str,
        detail: &str,
        seed: &str,
        muted: Option<i64>,
    ) -> Result<(), String> {
        if state
            .alerts
            .get(key)
            .is_some_and(|a| a.resolved_ms.is_none())
        {
            return Ok(());
        }
        let message = self.post(state, kind, title, detail, seed, muted).await?;
        let opened_ms = if kind == AlertKind::Pressure {
            self.now.saturating_sub(ALERT_AFTER_MS)
        } else {
            self.now
        };
        state.alerts.insert(
            key.into(),
            Alert {
                title: title.into(),
                detail: detail.into(),
                opened_ms,
                message,
                resolved_ms: None,
            },
        );
        Ok(())
    }

    async fn close(&self, state: &mut State, key: &str) -> Result<(), String> {
        let Some(alert) = state.alerts.get_mut(key) else {
            return Ok(());
        };
        if alert.resolved_ms.is_some() {
            return Ok(());
        }
        if let Some(message) = &alert.message {
            let title = match self.lang {
                Language::Korean => "경보 해제",
                Language::English => "Alert resolved",
            };
            self.notice(
                "resolution",
                title,
                &alert.title,
                format!("ops:{}:resolved:{}:{}", self.dest, key, alert.opened_ms),
                Some(format!("web:{}/{message}", self.room)),
            )
            .await?;
        }
        alert.resolved_ms = Some(self.now);
        Ok(())
    }

    async fn notice(
        &self,
        category: &'static str,
        title: &str,
        text: &str,
        seed: String,
        reply_to: Option<String>,
    ) -> Result<i64, String> {
        web::ops_post(
            self.store,
            web::Post {
                room: self.room.into(),
                kind: "notice",
                lane: None,
                title: Some(title.into()),
                text: text.into(),
                seed,
                reply_to,
                files: Vec::new(),
            },
            category,
        )
        .await
    }

    async fn post(
        &self,
        state: &mut State,
        kind: AlertKind,
        title: &str,
        detail: &str,
        seed: &str,
        muted: Option<i64>,
    ) -> Result<Option<String>, String> {
        if !self.settings.alerts(kind)
            || muted.is_some()
            || state
                .posted
                .get(kind.name())
                .is_some_and(|at| self.now.saturating_sub(*at) < HOUR_MS)
        {
            return Ok(None);
        }
        let id = self.notice(kind.name(), title, detail, seed.into(), None).await?;
        state.posted.insert(kind.name().into(), self.now);
        Ok(Some(id.to_string()))
    }

    /// A job routed here that failed twice in a row opens its alert; one that works again
    /// resolves it.
    async fn jobs(
        &self,
        state: &mut State,
        jobs: &[JobView],
        muted: Option<i64>,
    ) -> Result<(), String> {
        for j in jobs
            .iter()
            .filter(|j| j.destinations.iter().any(|d| d == self.dest))
        {
            let key = format!("job:{}", j.name);
            if j.error_streak >= JOB_FAILURES {
                let r = Recent {
                    at_ms: self.now,
                    kind: "job.failed".into(),
                    job: j.name.clone(),
                    fields: None,
                    text: String::new(),
                };
                let title = render::line(&r, self.lang);
                let detail = render::job_detail(j.error_streak, j.last_error.as_deref(), self.lang);
                let generation = j
                    .last_good_ms
                    .or_else(|| j.last_run.as_ref().map(|r| r.started_ms))
                    .unwrap_or(0);
                let seed = format!("ops:{}:job:{}:{}", self.dest, j.name, generation);
                self.open(state, &key, AlertKind::Jobs, &title, &detail, &seed, muted)
                    .await?;
            } else if j.error_streak == 0 {
                self.close(state, &key).await?;
            }
        }
        let gone: Vec<String> = state
            .alerts
            .keys()
            .filter(|k| {
                k.strip_prefix("job:")
                    .is_some_and(|name| !jobs.iter().any(|j| j.name == name))
            })
            .cloned()
            .collect();
        for key in gone {
            self.close(state, &key).await?;
        }
        Ok(())
    }
}

async fn muted_until(store: &Store, now: i64) -> Result<Option<i64>, String> {
    Ok(docs::get::<Mute>(store, MUTE_STATE, MUTE_ID)
        .await?
        .and_then(|(m, _)| m.until_ms)
        .filter(|at| *at > now))
}

pub(super) async fn deliver(
    ctx: &Ctx,
    dest: &str,
    room: &str,
    event: &EventRecord,
) -> Result<(), String> {
    let config = ctx.config();
    let _lock = ctx.ops.state.lock().await;
    // Use the failing sample, not a second host read after the queue drains.
    let extra = if event.kind == "pressure.alert" {
        Extra {
            host: super::event::field(event.fields.as_deref(), "reasons")
                .unwrap_or_else(|| event.text.clone()),
        }
    } else {
        Extra::default()
    };
    Turn {
        store: &ctx.store,
        settings: &config.ops,
        lang: config.hub.language,
        dest,
        room,
        now: now_ms(),
    }
    .run(std::slice::from_ref(event), None, &extra)
    .await
}

pub(super) async fn run(ctx: Arc<Ctx>) -> Result<(), JobsError> {
    let mut shutdown = ctx.shutdown.clone();
    let mut changes = ctx.config.clone();
    loop {
        if *shutdown.borrow() {
            return Ok(());
        }
        let config = changes.borrow_and_update().clone();
        let dest = config.ops.destination.as_deref();
        if ctx.ops.people.get().is_none() {
            #[cfg(debug_assertions)]
            ctx.ops.asked.notify_one();
        } else if let Some(dest) = dest
            && let Some(Destination::Web { room }) = config.destination(dest)
        {
            let jobs = Jobs {
                ctx: Arc::clone(&ctx),
            }
            .list()
            .await?;
            let _lock = ctx.ops.state.lock().await;
            if let Err(reason) = (Turn {
                store: &ctx.store,
                settings: &config.ops,
                lang: config.hub.language,
                dest,
                room: &room,
                now: now_ms(),
            })
            .run(&[], Some(&jobs), &Extra::default())
            .await
            {
                log::warn("ops alerts not updated", &[("reason", &reason)]);
            }
        }
        tokio::select! {
            () = ctx.ops.wake.notified() => {}
            () = tokio::time::sleep(EVERY), if dest.is_some() => {}
            _ = changes.changed() => {}
            _ = shutdown.changed() => {}
        }
    }
}

/// The panel's facts: the host, usage, people, and jobs.
async fn gather(ctx: &Ctx, config: &Config, jobs: &[JobView], people: &PeopleFn) -> Panel {
    let job = config.jobs.values().find_map(|j| match &j.work {
        Work::Owner(Owner::Pressure(p)) => Some((j.name.clone(), p.clone())),
        _ => None,
    });
    let limits = job.as_ref().map_or_default(|(_, p)| p.clone());
    let sample = pressure::sample(&pressure::disk_path(&limits)).await;
    let people = people().await;
    let voice = match ctx.ops.voice.get() {
        Some(f) => f().await,
        None => None,
    };
    let state = match &job {
        Some((name, _)) => {
            let name = name.clone();
            let memory = ctx
                .store
                .read(move |r| r.memory(&name, false))
                .await
                .unwrap_or_default();
            let get = |c: &str| {
                memory
                    .iter()
                    .find(|(s, k, _)| s == "host" && k == c)
                    .map(|(_, _, v)| v.as_str())
            };
            host_state(
                get("alert") == Some("1"),
                get("ready") == Some("1"),
                get("cause"),
                &sample,
                &limits,
            )
        }
        None => match sample.load_percent {
            Some(l) if l > f64::from(limits.alert_load) => HostState::Alert(pressure::Causes {
                load: true,
                ..Default::default()
            }),
            Some(l) if l < f64::from(limits.ready_load) => HostState::Ready,
            _ => HostState::Busy,
        },
    };
    let host = Host {
        load: sample.load_percent,
        memory_free: sample.memory_free_percent,
        disk_free_gb: sample.disk_free_gb,
        sessions: people.models.len(),
        max_sessions: limits.max_sessions,
        state,
    };
    let limits = ctx
        .omp
        .usage
        .last()
        .filter(|_| config.limits.enabled)
        .map(|s| worst_per_provider(&s.usage.limits));
    let issues = jobs
        .iter()
        .filter(|j| j.error_streak > 0 || j.needs_ack)
        .map(|j| Issue {
            job: j.name.clone(),
            failures: j.error_streak,
            needs_ack: j.needs_ack,
        })
        .collect();
    Panel {
        host,
        limits,
        people,
        voice,
        jobs: jobs.len(),
        issues,
        recent: Vec::new(),
        muted_until_ms: None,
    }
}

/// The host as the pressure job last left it (`alert`, `ready` and `cause` in its memory), checked
/// against the panel's own `sample`: an alert names only the causes the sample still shows, and one
/// whose causes have all passed is recovering until the job's next tick clears it.
pub(crate) fn host_state(
    alert: bool,
    ready: bool,
    cause: Option<&str>,
    sample: &pressure::Sample,
    limits: &crate::config::owner::Pressure,
) -> HostState {
    if !alert {
        return if ready {
            HostState::Ready
        } else {
            HostState::Busy
        };
    }
    // The job's load margin applies: the load counts as over until it falls below the line less it.
    let line = f64::from(limits.alert_load) - pressure::HYSTERESIS;
    let load = sample.load_percent.is_none_or(|l| l > line);
    let now = pressure::Causes::of(sample, limits, load);
    let still = match cause.map(pressure::Causes::parse) {
        Some(c) if c.any() => c.and(now),
        // An alert recorded before its cause was kept.
        _ => now,
    };
    if still.any() {
        HostState::Alert(still)
    } else {
        HostState::Recovering
    }
}

fn limit_of(l: &crate::omp::usage::Limit) -> Limit {
    Limit {
        provider: l.provider.clone(),
        label: l.label.clone(),
        percent: l.used_percent,
        reset_ms: l.reset_ms,
    }
}

/// One line per provider: its most used limit.
fn worst_per_provider(limits: &[crate::omp::usage::Limit]) -> Vec<Limit> {
    let mut out: Vec<Limit> = Vec::new();
    for l in limits {
        let line = limit_of(l);
        match out.iter_mut().find(|o| o.provider == line.provider) {
            Some(o) if o.percent.unwrap_or(-1.0) < line.percent.unwrap_or(-1.0) => *o = line,
            Some(_) => {}
            None => out.push(line),
        }
    }
    out
}

impl Jobs {
    pub(crate) async fn web_panel(&self) -> Result<Value, String> {
        let config = self.ctx.config();
        let people = self.ctx.ops.people.get().ok_or("hub is starting")?;
        let jobs = self.list().await.map_err(|e| e.to_string())?;
        let mut panel = gather(&self.ctx, &config, &jobs, people).await;
        panel.muted_until_ms = muted_until(&self.ctx.store, now_ms()).await?;
        if let Some(dest) = config.ops.destination.as_deref()
            && let Some((state, _)) = docs::get::<State>(&self.ctx.store, STATE, dest).await?
        {
            panel.recent = state.recent;
        }
        let mut view = render::panel(&panel, config.hub.language, env!("CARGO_PKG_VERSION"));
        view["default_mute_minutes"] = json!(config.ops.mute.as_secs().div_ceil(60));
        Ok(view)
    }

    pub(crate) async fn web_mute(&self, minutes: u64) -> Result<Value, String> {
        let until = match minutes {
            0 => None,
            1..=1440 => {
                let configured = self.ctx.config().ops.mute;
                let millis = if minutes == configured.as_secs().div_ceil(60) {
                    crate::jobs::duration_ms(configured)
                } else {
                    crate::jobs::duration_ms(Duration::from_mins(minutes))
                };
                Some(now_ms().saturating_add(millis))
            }
            _ => return Err("minutes must be between 0 and 1440".into()),
        };
        let _lock = self.ctx.ops.state.lock().await;
        docs::put(
            &self.ctx.store,
            MUTE_STATE,
            MUTE_ID,
            &Mute { until_ms: until },
            None,
        )
        .await?;
        Ok(json!({"muted_until_ms":until}))
    }
    /// Prompts the panel task to gather the current state.
    pub(crate) fn wake_ops_panel(&self) {
        self.ctx.ops.wake.notify_one();
    }

    /// Switches the selected lead process and applies the confirmed model to its start settings.
    pub(crate) async fn change_panel_lead<R: Runtime>(
        &self,
        lead: &Lead<R>,
        handle: &str,
        session_id: &str,
        selector: &str,
        authorized: impl Fn() -> bool + Send + Sync,
    ) -> Result<String, String> {
        let _edit = self.ctx.ops.config_edit.lock().await;
        let config = self.ctx.config();
        let observed = config
            .lead
            .as_ref()
            .ok_or("the hub has no [lead] settings")?;
        if !authorized() {
            return Err(refusal(config.hub.language).into());
        }
        let resolved = lead
            .set_panel_model(handle, session_id, selector, &authorized)
            .await?;
        let mut expected = observed.clone();
        expected.model = resolved.model();
        expected.thinking = resolved.requested;
        let selected = match expected.thinking.as_deref() {
            Some(level) => format!("{}:{level}", expected.model),
            None => expected.model.clone(),
        };

        file::edit(&self.ctx.config_file, "", |text| {
            let current = crate::config::parse(text)
                .map_err(|e| format!("invalid current config ({})", crate::config::describe(&e)))?;
            let on_disk = current
                .lead
                .as_ref()
                .ok_or("[lead] was removed from the config")?;
            if on_disk != observed || self.ctx.config().lead.as_ref() != Some(observed) {
                return Err("[lead] settings changed during the model switch".into());
            }
            let thinking = expected
                .thinking
                .as_deref()
                .map_or(file::Thinking::Clear, file::Thinking::Set);
            file::set_lead_model(text, &expected.model, thinking)
        })
        .map_err(|e| {
            format!("Live lead model changed to {selected}. Saving [lead] failed ({e}).")
        })?;

        self.reload().await.map_err(|e| {
            format!(
                "Live lead model changed to {selected}. [lead] was saved and reload failed ({e})."
            )
        })?;
        if self.ctx.config().lead.as_ref() != Some(&expected) {
            return Err(format!(
                "Live lead model changed to {selected}. [lead] settings changed before the update applied."
            ));
        }
        Ok(selected)
    }
}

/// The refusal for anyone but the owner, in the owner's language.
pub(crate) fn refusal(lang: Language) -> &'static str {
    match lang {
        Language::Korean => "모델을 변경하려면 소유자 권한이 필요합니다.",
        Language::English => "Only the owner can change the model.",
    }
}

#[cfg(test)]
mod tests;
