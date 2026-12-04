//! Worker-offline queued launches. Their keys stay reserved, and they start as soon as the worker
//! answers (docs/design/workers.md 2.6). Legacy predecessor launches remain cancellable but never
//! run with their removed dependency checks silently bypassed.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::docs::{self, QUEUED};
use super::record::{self, OpenInput};
use super::{Lanes, s};
use crate::host::Runtime;
use crate::jobs::event::{Emit, EventKind, Severity};
use crate::params as p;
use crate::sys::now_ms;

const STARTING: &str = "starting";
const STARTED: &str = "started";
const PENDING: &str = "pending";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Queued {
    pub(crate) key: String,
    /// The open's inputs with the brief inline and the directory canonical.
    pub(crate) input: Value,
    /// Written empty for rollback; a pre-upgrade dependency launch stays held until cancelled.
    pub(crate) after: Vec<String>,
    pub(crate) priority: u8,
    pub(crate) created_ms: i64,
    pub(crate) expires_ms: i64,
    pub(crate) state: String,
    /// What the lead was last told: `ready`, `held: ...` or `expired`.
    pub(crate) told: Option<String>,
    pub(crate) note: Option<String>,
    /// The kickoff line for its thread, posted when it starts (a lane queued for its worker).
    #[serde(default)]
    pub(crate) kickoff: Option<String>,
    /// Reauthenticated at start; old readers ignore this and still parse the ordinary input.
    #[serde(default)]
    pub(crate) owner_message: Option<String>,
}

impl Queued {
    /// The worker the launch waits for, when it names one.
    fn worker(&self) -> Option<&str> {
        p::WORKER.text(&self.input)
    }
}

impl Queued {
    pub(crate) fn reserves(&self) -> bool {
        self.state != STARTED
    }
}

impl<R: Runtime> Lanes<R> {
    /// Stores an open whose worker cannot be reached.
    pub(super) async fn queue(
        &self,
        open: &OpenInput,
        valid: &record::Validated,
        mut input: Value,
        kickoff: Option<String>,
    ) -> Result<Value, String> {
        let key = &valid.key;
        if self.row(key).await?.is_some() {
            return Err(format!("the key {key} is already used by a lane"));
        }
        if docs::get::<Queued>(&self.env.store, QUEUED, key)
            .await?
            .is_some_and(|(q, _)| q.reserves())
        {
            return Err(format!("the key {key} is already queued"));
        }
        let hours = open
            .expires_hours
            .unwrap_or_else(|| self.cfg().coord.planner.queue_expiry.as_secs_f64() / 3600.0);
        if !hours.is_finite() || hours <= 0.0 {
            return Err("expires_hours must be a positive number".into());
        }
        if let Some(m) = input.as_object_mut() {
            for param in [p::BRIEF_FILE, p::PREVIEW, p::REQUEST_ID, p::EXPIRES_HOURS] {
                m.remove(param.name());
            }
            m.insert(p::BRIEF.name().to_string(), json!(valid.brief));
            m.insert(
                p::CWD.name().to_string(),
                json!(valid.cwd.display().to_string()),
            );
        }
        let now = now_ms();
        #[allow(clippy::cast_possible_truncation)]
        let q = Queued {
            key: key.clone(),
            input,
            after: Vec::new(),
            priority: valid.priority,
            created_ms: now,
            expires_ms: now + (hours * 3_600_000.0) as i64,
            state: PENDING.into(),
            told: None,
            note: None,
            kickoff,
            owner_message: valid.owner_word.as_ref().map(crate::hub::owner::Word::tag),
        };
        // A started entry of an earlier lane under this key is replaced.
        docs::put(&self.env.store, QUEUED, key, &q, None).await?;
        self.nudge.notify_one();
        Ok(json!({ "key": key, "outcome": "queued" }))
    }

    /// A fresh worker launch is ready once its worker answers; old dependency launches stay held.
    async fn readiness(&self, q: &Queued, now: i64) -> Result<(), String> {
        if now >= q.expires_ms {
            return Err("expired".into());
        }
        if !q.after.is_empty() {
            return Err(
                "predecessor launches were removed; cancel this entry and open it when ready"
                    .into(),
            );
        }
        let worker = q
            .worker()
            .ok_or("this legacy queued launch has no worker; cancel it")?;
        self.worker_up(worker).await.map(drop)
    }

    /// Tells the lead when a pending launch became ready, held or expired, once per change (LANE
    /// req. 25), and starts a launch that waited only for its worker once that worker answers.
    /// Runs with oversight.
    pub(super) async fn queue_sweep(self: &Arc<Self>) {
        let Ok((all, _)) = docs::all::<Queued>(&self.env.store, QUEUED).await else {
            return;
        };
        let now = now_ms();
        for (mut q, version) in all {
            if q.state != PENDING {
                continue;
            }
            let state = match self.readiness(&q, now).await {
                Ok(()) => "ready".to_string(),
                Err(e) if e == "expired" => e,
                Err(e) => format!("held: {e}"),
            };
            if state == "ready"
                && !self
                    .starts
                    .stopping
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                let detail = match self.start_queued(&q.key).await {
                    Ok(v) => format!(
                        "started on {}: {}",
                        q.worker().unwrap_or_default(),
                        s(&v, "outcome").unwrap_or_default()
                    ),
                    Err(e) => format!("did not start: {e}"),
                };
                self.emit(
                    Emit::new(EventKind::LaneQueued, Severity::Info, true, &q.key)
                        .with("lane", &q.key)
                        .with("detail", detail),
                );
                continue;
            }
            let changed = match (&q.told, state.as_str()) {
                (None, s) => s == "ready" || s == "expired",
                (Some(t), s) => t != s && !(t.starts_with("held") && s.starts_with("held")),
            };
            if !changed {
                continue;
            }
            q.told = Some(state.clone());
            if docs::put(&self.env.store, QUEUED, &q.key, &q, Some(version))
                .await
                .is_err()
            {
                continue;
            }
            let detail = match state.as_str() {
                "ready" => {
                    "is ready; start it with lane op start (the hub never starts it itself)".into()
                }
                "expired" => "expired; it can only be cancelled".into(),
                held => format!("is {held}"),
            };
            self.emit(
                Emit::new(
                    EventKind::LaneQueued,
                    Severity::Info,
                    state == "ready",
                    &q.key,
                )
                .with("lane", &q.key)
                .with("detail", detail),
            );
        }
    }

    /// Starts a queued launch for the lead or the owner after the re-checks (LANE req. 26).
    pub(super) async fn start_queued(self: &Arc<Self>, key: &str) -> Result<Value, String> {
        let (mut q, version) = docs::get::<Queued>(&self.env.store, QUEUED, key)
            .await?
            .ok_or_else(|| format!("no queued launch {key}"))?;
        if q.state != PENDING {
            return Err(format!(
                "queued launch {key} is {}; it is never retried automatically",
                q.state
            ));
        }
        let now = now_ms();
        self.readiness(&q, now)
            .await
            .map_err(|e| format!("not ready: {e}"))?;
        let open: OpenInput =
            p::parse::<OpenInput>(&q.input).map_err(|e| format!("queued input: {e}"))?;
        let mut valid = record::validate(&open, &self.cfg().lanes)?;
        if let Some(message) = &q.owner_message {
            valid.owner_word =
                Some(crate::hub::owner::word(&self.env.store, &json!({"message": message})).await?);
        }
        q.state = STARTING.into();
        let version = docs::put(&self.env.store, QUEUED, key, &q, Some(version)).await?;
        let digest = record::digest(&open);
        let outcome = self
            .open_one(valid, None, digest, None, q.kickoff.clone())
            .await
            .map(|(outcome, _)| outcome);
        match &outcome {
            // The kickoff may have reached the agent: left for inspection, never retried.
            Ok(o) if o.starts_with("unconfirmed") => q.note = Some(o.clone()),
            Ok(_) => q.state = STARTED.into(),
            // Only a proven unused rollback releases the key for another fresh attempt.
            // A retained lane owns its allocation and must be inspected, not opened again.
            Err(e) => {
                q.state = if self.row(key).await?.is_some() {
                    STARTING
                } else {
                    PENDING
                }
                .into();
                q.note = Some(e.clone());
            }
        }
        docs::put(&self.env.store, QUEUED, key, &q, Some(version)).await?;
        outcome.map(|o| json!({ "key": key, "outcome": o }))
    }

    /// Cancels a queued launch; refused once a lane record exists (LANE req. 27).
    pub(super) async fn cancel_queued(&self, key: &str) -> Result<String, String> {
        if self.row(key).await?.is_some() {
            return Err(format!("lane {key} exists; close it instead"));
        }
        docs::get::<Queued>(&self.env.store, QUEUED, key)
            .await?
            .ok_or_else(|| format!("no queued launch {key}"))?;
        docs::delete(&self.env.store, QUEUED, key).await?;
        Ok(format!("queued launch {key} cancelled"))
    }

    pub(super) async fn queued(&self, input: &Value) -> Result<Value, String> {
        let (all, damaged) = docs::all::<Queued>(&self.env.store, QUEUED).await?;
        let now = now_ms();
        let mut out = Vec::new();
        for (q, _) in all {
            if p::KEY.text(input).is_some_and(|k| k != q.key) {
                continue;
            }
            let ready = self.readiness(&q, now).await;
            out.push(json!({
                "key": q.key,
                "state": q.state,
                "after": q.after,
                "priority": q.priority,
                "expires_ms": q.expires_ms,
                "ready": ready.is_ok(),
                "held": ready.err(),
                "note": q.note,
            }));
        }
        Ok(json!({ "queued": out, "damaged": damaged }))
    }
}
