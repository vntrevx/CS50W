//! Reports, steps and oversight (EVR-01 to EVR-20; WS-10 to WS-21; COORD-06 to COORD-09): report
//! acceptance with evidence novelty, the lead's wake line and the thread relay, step records, and the
//! per-lane watch with reminders, the stall alert, the stuck verdict, ceilings and dialog holds.
//! Oversight sleeps until the next lane deadline (at most the sweep) and wakes early on events.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::watch;

use super::attach;
use super::evidence::{self, ReportInput};
use super::record::{Record, State, Watch};
use super::{Lanes, Posted};
use crate::config::lanes::Oversight;
use crate::host::dialogs::GoalStatus;
use crate::host::{Control, Runtime, Status};
use crate::jobs::event::{Emit, EventKind, Severity};
use crate::log;
use crate::params as p;
use crate::store::lanes::{LaneDone, LaneWrite, ReportRow};
use crate::sys::now_ms;

/// Kinds that post to the thread at once; progress waits for the quiet rule (DESIGN 12.2 C7).
const AT_ONCE: [&str; 4] = ["stuck", "waiting", "stopped", "finished"];
/// Kinds that stop reminders and the stuck verdict (WS req. 12, 22).
const OBSTACLE: [&str; 4] = ["stuck", "waiting", "stopped", "finished"];

/// What oversight decides for one lane at one moment; pure so the rules are testable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Due {
    /// Reminder number to send now (1 or 2).
    pub(crate) remind: Option<u8>,
    pub(crate) stall: bool,
    pub(crate) stuck: bool,
    /// Earliest future deadline, for the sleep.
    pub(crate) next_ms: Option<i64>,
}

/// The facts one evaluation reads.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Facts<'a> {
    pub(crate) now: i64,
    pub(crate) progress_ms: i64,
    pub(crate) activity_ms: i64,
    pub(crate) idle: bool,
    pub(crate) working_since: Option<i64>,
    /// The running turn's latest sign of work: a tool call or model turn OMP finished, or a lane
    /// report; 0 when it showed none.
    pub(crate) worked_ms: i64,
    pub(crate) last_kind: Option<&'a str>,
    /// The work sample is complete (only asked when the other stuck conditions hold).
    pub(crate) sample_complete: bool,
}

fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// The lane's own turns, which hold off the stall but not the stuck verdict: a running turn counts
/// until the busy threshold (then the stuck verdict speaks), else the last turn. A turn's tool calls
/// and reports do not count further: a lane that keeps working without evidence still stalls. Once
/// a reminder went out a turn may only answer it, so the last turn before it stands.
fn own(w: &Watch, f: &Facts<'_>, o: &Oversight) -> i64 {
    if w.reminders > 0 {
        return w.own_ms;
    }
    let turn = f
        .working_since
        .map_or(0, |since| f.now.min(since.saturating_add(ms(o.busy))));
    w.active_ms.max(turn)
}

/// The running turn's latest work (`Facts::worked_ms`): the latest tool call or model turn OMP
/// finished, or report the lane made, once the turn started; 0 outside a turn or with none.
fn turn_work(since: Option<i64>, worked: Option<i64>, last: Option<&ReportRow>) -> i64 {
    let Some(since) = since else {
        return 0;
    };
    let at = worked.unwrap_or(0).max(last.map_or(0, |r| r.at_ms));
    if at >= since { at } else { 0 }
}

/// COORD req. 8-10 and WS req. 22 for a lane that is running or rejected.
pub(crate) fn decide(w: &super::record::Watch, f: &Facts<'_>, o: &Oversight) -> Due {
    let mut due = Due::default();
    let next = |at: i64, due: &mut Due| {
        if at > f.now {
            due.next_ms = Some(due.next_ms.map_or(at, |n: i64| n.min(at)));
        }
    };
    let progress = f.progress_ms.max(w.round_ms);
    let stall_at = progress.max(own(w, f, o)).saturating_add(ms(o.stall));
    if !w.alerted {
        if f.now >= stall_at {
            due.stall = true;
        } else {
            next(stall_at, &mut due);
        }
    }
    let obstacle = f.last_kind.is_some_and(|k| OBSTACLE.contains(&k));
    if !w.alerted && !due.stall && w.reminders < 2 && !obstacle {
        let quiet_from = progress.max(f.activity_ms);
        let after = if w.reminders == 0 {
            o.first_reminder
        } else {
            o.second_reminder
        };
        let at = quiet_from.saturating_add(ms(after));
        if f.idle && f.now >= at {
            due.remind = Some(w.reminders + 1);
        } else {
            next(at, &mut due);
        }
    }
    // A turn that keeps working (tool calls, model turns, reports) is not stuck: only `quiet`
    // without any of them, past `busy`, is.
    if !w.stuck
        && !f.last_kind.is_some_and(|k| OBSTACLE.contains(&k))
        && let Some(since) = f.working_since
    {
        let at = since
            .saturating_add(ms(o.busy))
            .max(progress.saturating_add(ms(o.quiet)))
            .max(f.worked_ms.saturating_add(ms(o.quiet)));
        if f.now >= at {
            due.stuck = f.sample_complete;
        } else {
            next(at, &mut due);
        }
    }
    due
}

impl<R: Runtime> Lanes<R> {
    /// One report (EVR req. 1-8, 14-22): checked, evidence read, stored, then relayed.
    pub(super) async fn report(
        self: &Arc<Self>,
        rec: &Record,
        input: &Value,
    ) -> Result<String, String> {
        let r: ReportInput = p::parse::<ReportInput>(input).map_err(|e| format!("report: {e}"))?;
        evidence::check_report(&r)?;
        let mut items = Vec::new();
        for f in &r.files {
            items.push(evidence::place_file_item(&rec.place(), Path::new(&rec.cwd), f).await?);
        }
        items.extend(evidence::tool_items(&r.calls, r.facts.as_ref())?);
        let uploads = attach::of_report(rec, &r.attach)?;
        let total = items.len();
        let stored = if uploads.is_empty() {
            json!({ "files": r.files, "calls": r.calls })
        } else {
            json!({ "files": r.files, "calls": r.calls, "attach": uploads })
        }
        .to_string();
        let write = LaneWrite::Report {
            key: rec.key.clone(),
            run_id: rec.run_id.clone(),
            kind: r.kind.clone(),
            text: r.text.trim().to_string(),
            summary: r.summary.clone(),
            evidence: stored.clone(),
            items,
            relay: "not posted".into(),
        };
        let (number, new_items) = match self
            .env
            .store
            .lanes(write)
            .await
            .map_err(|e| e.to_string())?
        {
            LaneDone::Report { number, new_items } => (number, new_items),
            other => return Err(format!("report not stored: {other:?}")),
        };
        let id = format!("{}#{number}", rec.key);
        let shown = evidence::cut(&evidence::display(r.text.trim()), super::WAKE_TEXT);
        self.emit(
            Emit::new(
                EventKind::LaneReport,
                Severity::Info,
                r.kind != "progress",
                &rec.key,
            )
            .with("lane", &rec.key)
            .with("kind", &r.kind)
            .with("report", &id)
            .with("text", &shown),
        );
        self.new_round(&rec.key, new_items).await;
        let row = ReportRow {
            key: rec.key.clone(),
            number,
            run_id: rec.run_id.clone(),
            at_ms: now_ms(),
            kind: r.kind.clone(),
            text: r.text.trim().to_string(),
            summary: r.summary.clone(),
            new_items,
            relay: "not posted".into(),
            evidence: stored,
        };
        let at = row.at_ms;
        let posts_now = AT_ONCE.contains(&r.kind.as_str());
        if posts_now && uploads.is_empty() {
            self.relay(rec, &row).await;
        } else if posts_now {
            // An upload can outlast the tool's answer deadline: the post goes on its own task and
            // its outcome lands in the report's relay state (EVR req. 66).
            let (lanes, rec) = (Arc::clone(self), rec.clone());
            tokio::spawn(async move { lanes.relay(&rec, &row).await });
        }
        self.nudge.notify_one();
        let attached = match (total, new_items) {
            (0, _) => "nothing attached".to_string(),
            (_, 0) => "all attached items were seen before".to_string(),
            (m, n) => format!("{n} of {m} attached items count as new"),
        };
        let files = match uploads.len() {
            0 => String::new(),
            n => format!("; {n} file(s) attached for the thread post"),
        };
        Ok(format!(
            "report {id} recorded at {}; {attached}{files}",
            crate::jobs::instant_text(at)
        ))
    }

    /// New evidence from a report or a step starts a new progress round (COORD req. 7).
    async fn new_round(&self, key: &str, new_items: i64) {
        if new_items > 0 {
            self.keep(key, |x| x.watch.new_round(now_ms())).await;
        }
    }

    /// Posts a report to the lane's thread by policy (EVR req. 19-24); each report at most once.
    async fn relay(&self, rec: &Record, row: &ReportRow) {
        let settings = self.cfg().lanes.clone();
        let held = if rec.thread.is_none() {
            Some("no thread")
        } else if !settings.post_kinds.contains(&row.kind) {
            Some("kind not posted automatically")
        } else if !settings.post_raw && row.summary.is_none() {
            Some("no owner summary")
        } else {
            None
        };
        let set = |relay: String| LaneWrite::Relay {
            key: row.key.clone(),
            number: row.number,
            relay,
        };
        if let Some(reason) = held {
            if rec.thread.is_some() {
                self.alert(
                    &rec.key,
                    "report held",
                    &format!("report {}#{}: {reason}", row.key, row.number),
                    false,
                )
                .await;
            }
            let _ = self.env.store.lanes(set(format!("held: {reason}"))).await;
            return;
        }
        let Some(thread) = rec
            .thread
            .as_deref()
            .and_then(|t| t.strip_prefix("web:"))
        else {
            return;
        };
        let body = if settings.post_raw {
            row.summary.as_deref().unwrap_or(&row.text)
        } else {
            row.summary.as_deref().unwrap_or_default()
        };
        let home = std::env::var("HOME").ok();
        let (files, left_out) = attach::load(&attach::of_evidence(&row.evidence));
        let text = format!(
            "Lane update: {}{left_out}",
            evidence::thread_text(body, home.as_deref())
        );
        let seed = format!("lane-report:{}:{}", row.key, row.number);
        let outcome = self.env.threads.post(thread, &text, &seed, &files).await;
        let relay = match &outcome {
            Posted::Confirmed => "posted".to_string(),
            Posted::Rejected(why) => format!("failed: {why}"),
            Posted::Uncertain(why) => format!("uncertain: {why}"),
        };
        let _ = self.env.store.lanes(set(relay)).await;
        match outcome {
            Posted::Confirmed => {
                let now = now_ms();
                self.keep(&rec.key, |r| r.watch.thread_post_ms = Some(now))
                    .await;
            }
            Posted::Rejected(why) | Posted::Uncertain(why) => {
                self.alert_home(
                    &rec.key,
                    "report not posted",
                    &format!("report {}#{}: {why}", row.key, row.number),
                    false,
                )
                .await;
            }
        }
    }

    /// A step record (EVR req. 30-32).
    pub(super) async fn step(
        &self,
        rec: &Record,
        run: Option<String>,
        input: &Value,
    ) -> Result<String, String> {
        let field = |param: &crate::params::Param, max: usize| -> Result<String, String> {
            let t = param.text(input).unwrap_or_default();
            if t.is_empty() || t.chars().count() > max {
                return Err(format!("{} must hold 1 to {max} characters", param.name()));
            }
            Ok(t.to_string())
        };
        let name = field(&p::NAME, 200)?;
        let result = field(&p::RESULT, 1000)?;
        let evidence_ref = field(&p::EVIDENCE, 1000)?;
        let receipts = p::RECEIPTS.list(input);
        if receipts
            .iter()
            .any(|r| r.is_empty() || r.chars().count() > 500)
        {
            return Err("each receipt holds 1 to 500 characters".into());
        }
        let key = rec.key.clone();
        let step_name = name.clone();
        if let Some(earlier) = self
            .env
            .store
            .read(move |r| r.step(&key, &step_name))
            .await
            .map_err(|e| e.to_string())?
        {
            // Repeated steps do not read evidence again (EVR req. 31). The writer still checks
            // atomically in case another call records this name after the read.
            return if earlier.result == result
                && earlier.evidence == evidence_ref
                && earlier.receipts == receipts
            {
                Ok(format!("step '{name}' unchanged (recorded before)"))
            } else {
                Err(format!("step '{name}' is recorded with other content"))
            };
        }
        let mut items = Vec::new();
        for f in p::FILES.list(input) {
            items.push(evidence::place_file_item(&rec.place(), Path::new(&rec.cwd), &f).await?);
        }
        let calls = p::CALLS.list(input);
        items.extend(evidence::tool_items(&calls, p::FACTS.raw(input))?);
        let unverified = run.is_none();
        let write = LaneWrite::Step {
            key: rec.key.clone(),
            name: name.clone(),
            run_id: run,
            result,
            evidence: evidence_ref,
            receipts,
            items,
        };
        match self
            .env
            .store
            .lanes(write)
            .await
            .map_err(|e| e.to_string())?
        {
            LaneDone::Step {
                stored: true,
                new_items,
            } => {
                if !unverified {
                    // Only a step of the current run moves the last-progress mark.
                    self.new_round(&rec.key, new_items).await;
                }
                self.nudge.notify_one();
                Ok(format!(
                    "step '{name}' recorded{}",
                    if unverified { " (run unverified)" } else { "" }
                ))
            }
            LaneDone::Step { stored: false, .. } => {
                Ok(format!("step '{name}' unchanged (recorded before)"))
            }
            LaneDone::Refused(why) => Err(why),
            other => Err(format!("step not stored: {other:?}")),
        }
    }

    /// The oversight task (COORD-06). `[lanes.oversight] enabled` (COORD-09) turns off only the
    /// reminders, the stall alert and the stuck alert; closing after the objection window, dialog
    /// notices, ceilings, held messages and the thread relay always run.
    pub(crate) async fn run(
        self: Arc<Self>,
        mut stop: watch::Receiver<bool>,
    ) -> Result<(), String> {
        // Restarts need the OMP probe (DESIGN 3.4); wait for it as the lead does.
        let mut probed = self.env.omp.report_changes();
        while self.env.omp.report().is_none() {
            tokio::select! {
                _ = probed.changed() => {}
                () = tokio::time::sleep(Duration::from_secs(30)) => {}
                _ = stop.changed() => return Ok(()),
            }
        }
        self.recover().await;
        // A worker that connects or drops wakes the sweep: a lost lane reattaches, a queued one
        // starts (docs/design/workers.md 2.4, 2.6).
        let mut workers = crate::worker::link::registry().map(|w| w.changes());
        loop {
            if *stop.borrow() {
                return Ok(());
            }
            let o = self.cfg().lanes.oversight.clone();
            let next = self.pass(&o).await;
            self.reattach().await;
            self.queue_sweep().await;
            let now = now_ms();
            let sleep = next
                .map_or(o.sweep, |at| {
                    Duration::from_millis(u64::try_from(at - now).unwrap_or(0))
                })
                .min(o.sweep)
                // A lane waiting for a worker that failed is tried again when its minute is over.
                .min(
                    crate::worker::link::registry()
                        .and_then(|w| w.next_retry())
                        .unwrap_or(Duration::MAX),
                )
                .max(Duration::from_millis(200));
            tokio::select! {
                () = self.nudge.notified() => {}
                () = tokio::time::sleep(sleep) => {}
                () = worker_change(&mut workers) => {}
                _ = stop.changed() => {}
            }
        }
    }

    /// One evaluation of every open lane; returns the earliest next deadline.
    async fn pass(self: &Arc<Self>, o: &Oversight) -> Option<i64> {
        let rows = match self.env.store.read(|r| r.lanes(true)).await {
            Ok(rows) => rows,
            Err(e) => {
                log::warn("oversight pass skipped", &[("error", &e)]);
                return None;
            }
        };
        let mut next: Option<i64> = None;
        let mut soonest = |at: Option<i64>| {
            if let Some(at) = at {
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        };
        for row in rows {
            let Ok(rec) = serde_json::from_str::<Record>(&row.record) else {
                continue;
            };
            soonest(self.oversee(&rec, o).await);
        }
        next
    }

    async fn oversee(self: &Arc<Self>, rec: &Record, o: &Oversight) -> Option<i64> {
        let now = now_ms();
        if rec.state == State::Claimed {
            if super::web_actions::owner_review(rec) {
                return None;
            }
            let at = rec.claim.as_ref()?.close_at_ms;
            if now >= at {
                self.settle(&rec.key).await;
                // A postponed settle is retried every 30 s (LANE req. 56).
                return Some(now + 30_000);
            }
            return Some(at);
        }
        let session = self.session(&rec.key)?;
        if rec.lost.is_some() || rec.intent.is_some() {
            return None;
        }
        let snap = session.snapshot();
        self.dialogs(rec, &snap.dialogs).await;
        if !matches!(rec.state, State::Running | State::Rejected) {
            return None;
        }
        if self.ceilings(rec, now).await {
            return None;
        }
        self.held_back(rec, &session).await;
        let (k, run) = (rec.key.clone(), rec.run_id.clone());
        let last = self
            .env
            .store
            .read(move |r| r.reports(&k, Some(&run), 1))
            .await
            .ok()
            .and_then(|v| v.into_iter().next());
        self.thread_quiet(rec, last.as_ref(), o, now).await;
        if !o.enabled {
            return None;
        }
        let (k, run) = (rec.key.clone(), rec.run_id.clone());
        let progress = self
            .env
            .store
            .read(move |r| r.progress_mark(&k, &run))
            .await
            .ok()
            .flatten()
            .unwrap_or(rec.opened_ms)
            .max(rec.opened_ms);
        let mut watch = self
            .work_moved(rec, rec.watch.clone(), o, progress, now)
            .await;
        let activity = rec
            .watch
            .active_ms
            .max(last.as_ref().map_or(0, |r| r.at_ms))
            .max(rec.opened_ms);
        let working_since = (snap.status == Status::Working)
            .then_some(snap.turn_started_ms)
            .flatten();
        let mut facts = Facts {
            now,
            progress_ms: progress,
            activity_ms: activity,
            idle: snap.status == Status::Idle,
            working_since,
            worked_ms: turn_work(working_since, snap.worked_ms, last.as_ref()),
            last_kind: last.as_ref().map(|r| r.kind.as_str()),
            sample_complete: true,
        };
        let mut due = decide(&watch, &facts, o);
        // Before a stall or stuck alert, the work is looked at now, however recently it was.
        if (due.stall || due.stuck) && watch.sampled_ms != now {
            watch.sampled_ms = 0;
            watch = self.work_moved(rec, watch, o, progress, now).await;
            due = decide(&watch, &facts, o);
        }
        if due.stuck {
            facts.sample_complete = super::git::sample(&rec.place(), Path::new(&rec.cwd))
                .await
                .is_some();
            due = decide(&watch, &facts, o);
        }
        if let Some(n) = due.remind {
            self.remind(rec, n, facts.progress_ms, now).await;
        }
        if due.stall {
            let since = progress.max(watch.round_ms).max(own(&watch, &facts, o));
            self.stall(rec, &watch, since, now, last.as_ref()).await;
        }
        if due.stuck {
            self.stuck(rec, (now - working_since.unwrap_or(now)) / 60_000)
                .await;
        }
        due.next_ms
    }

    /// Work in the lane's checkouts is progress (WS req. 20-21): a new commit or a changed working
    /// tree starts a new round as new evidence does, so a lane busy editing is called neither
    /// stalled nor stuck. Sampled at most once a minute (once a sweep when that is shorter) and only
    /// once the lane has been quiet for half the stall or quiet threshold; the first sample is the
    /// baseline. A `watch` sampled at 0 is sampled now. Returns the watch as it stands after.
    async fn work_moved(
        &self,
        rec: &Record,
        mut watch: Watch,
        o: &Oversight,
        progress: i64,
        now: i64,
    ) -> Watch {
        let half = ms(o.stall.min(o.quiet)) / 2;
        let every = ms(o.sweep.min(Duration::from_mins(1)));
        let due = watch.sampled_ms == 0
            || (now - progress.max(watch.round_ms) >= half && now - watch.sampled_ms >= every);
        if !due {
            return watch;
        }
        let mut dirs = vec![Path::new(&rec.cwd)];
        for dir in rec.worktrees.iter().map(Path::new) {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        // Only its digest is kept: the record stays small however many paths changed.
        let print =
            crate::config::sha256_hex(super::git::work(&rec.place(), &dirs).await.as_bytes());
        let moved = watch.work.as_ref().is_some_and(|before| *before != print);
        let apply = |w: &mut Watch| {
            w.sampled_ms = now;
            w.work = Some(print.clone());
            if moved {
                w.new_round(now);
            }
        };
        apply(&mut watch);
        self.keep(&rec.key, |r| apply(&mut r.watch)).await;
        watch
    }

    async fn remind(&self, rec: &Record, n: u8, progress: i64, now: i64) {
        let quiet = (now - progress) / 60_000;
        let text = format!(
            "[reminder {n}] No new evidence for {quiet} min. A report without evidence does not reset the clock; \
             40 minutes goes to the lead. Ways forward: claim completion with evidence, report progress with \
             evidence, or report a wait (kind waiting) naming what you wait on; else continue. An exhausted \
             provider quota or credit budget means stop and report; never use a coupon, credit, top-up, paid \
             overage or an account, provider or model switch to get round it."
        );
        self.tell(
            &rec.key,
            text,
            Some(format!(
                "reminder:{}:{}:{n}",
                rec.run_id, rec.watch.round_ms
            )),
            true,
            false,
        )
        .await;
        self.keep(&rec.key, |r| {
            r.watch.reminders = r.watch.reminders.max(n);
            if n == 1 {
                r.watch.own_ms = r.watch.active_ms;
            }
        })
        .await;
    }

    /// The stuck alert: one turn has run `turn` minutes, past `busy`, and nothing in it moved for
    /// `quiet`: no new evidence, no file or commit change, no tool call or report.
    async fn stuck(&self, rec: &Record, turn: i64) {
        let detail = format!(
            "busy on one turn for {turn} min, past the busy threshold, with no new evidence, no \
             file or commit change and no tool call or report for `quiet`; session {}",
            rec.session_id.as_deref().unwrap_or("unknown")
        );
        let alert = super::alerts::Alert {
            said: Some(super::alerts::stuck(&rec.key, turn)),
            ..super::alerts::Alert::new("stuck", &detail, true)
        };
        self.raise(&rec.key, alert).await;
        self.keep(&rec.key, |r| r.watch.stuck = true).await;
    }

    /// The stall alert: nothing moved since `since`, not a report, a commit, a changed file or a
    /// turn of the lane's own.
    async fn stall(
        &self,
        rec: &Record,
        watch: &Watch,
        since: i64,
        now: i64,
        last: Option<&ReportRow>,
    ) {
        let last = last.map(|r| (evidence::display(&r.text), (now - r.at_ms) / 60_000));
        let (said, detail) = super::alerts::stall(
            &rec.key,
            (now - since) / 60_000,
            &crate::jobs::instant_text(since),
            watch.reminders,
            last.as_ref().map(|(text, ago)| (text.as_str(), *ago)),
            rec.session_id.as_deref().unwrap_or("unknown"),
        );
        let alert = super::alerts::Alert {
            said: Some(said),
            ..super::alerts::Alert::new("stall", &detail, true)
        };
        self.raise(&rec.key, alert).await;
        self.keep(&rec.key, |r| r.watch.alerted = true).await;
    }

    /// A progress report posts only after the thread was quiet for the send interval (WS req. 14).
    async fn thread_quiet(&self, rec: &Record, last: Option<&ReportRow>, o: &Oversight, now: i64) {
        let Some(row) = last.filter(|r| r.kind == "progress" && r.relay == "not posted") else {
            return;
        };
        let quiet_since = rec
            .watch
            .thread_post_ms
            .unwrap_or(rec.opened_ms)
            .max(row.at_ms);
        if now - quiet_since >= ms(o.thread_quiet) {
            self.relay(rec, row).await;
        }
    }

    /// Dialog hold notices (WS req. 18): one per distinct set, cleared silently.
    async fn dialogs(&self, rec: &Record, dialogs: &[crate::host::Dialog]) {
        let mut set: Vec<String> = dialogs
            .iter()
            .map(|d| format!("{:?} {}", d.kind, d.id).to_lowercase())
            .collect();
        set.sort();
        if set == rec.watch.dialogs {
            return;
        }
        if !set.is_empty() {
            self.alert(&rec.key, "held by a dialog", &set.join(", "), true)
                .await;
        }
        self.keep(&rec.key, |r| r.watch.dialogs = set).await;
    }

    /// Messages from the owner or the lead that the lane's goal keeps out (HOST req. 50). A goal
    /// the lane paused itself is resumed for them and they are delivered ([`Lanes::flush_inbox`]);
    /// when the goal still refuses (blocked by its budget, or the resume failed) the lead hears
    /// the real reason once, and again only when it changes (LANE req. 47).
    async fn held_back(&self, rec: &Record, session: &R::Session) {
        let goal = || session.snapshot().goal.as_ref().map(|g| g.status);
        if matches!(goal(), Some(GoalStatus::Paused)) {
            self.flush_inbox(&rec.key, session, false).await;
        }
        let why = match goal() {
            Some(GoalStatus::Paused)
                if rec.runtime == crate::config::session::RuntimeKind::Tern =>
            {
                Some("the goal is paused in its terminal; pause provenance is unknown")
            }
            Some(GoalStatus::Paused) => Some("the goal is paused"),
            Some(GoalStatus::Blocked) => Some("the goal is blocked by its budget"),
            _ => None,
        };
        let waiting = match why {
            Some(_) => self.mailbox(&rec.key).list().await.map_or(0, |rows| {
                rows.iter()
                    .filter(|(_, row)| super::life::answers(row))
                    .count()
            }),
            None => 0,
        };
        let why = why.filter(|_| waiting > 0);
        if rec.watch.held_back.as_deref() == why {
            return;
        }
        if let Some(why) = why {
            self.alert(
                &rec.key,
                "messages undelivered",
                &format!(
                    "{waiting} message(s) from the owner or the lead wait undelivered: {why}. \
                     Run cataly lane pause --params '{{\"key\":\"{key}\",\"reason\":\"resume terminal goal\"}}', then cataly lane resume --params '{{\"key\":\"{key}\"}}' to resume explicitly; a budget stop needs the owner.",
                    key = rec.key
                ),
                true,
            )
            .await;
        }
        let why = why.map(str::to_string);
        self.keep(&rec.key, |r| r.watch.held_back = why).await;
    }

    /// Raise or remove the cost cap on the owner's word. OMP receives its cap at launch, so the
    /// existing session is reopened with the new cap instead of only changing Cataly's ledger.
    pub(super) async fn raise_cost(self: &Arc<Self>, input: &Value) -> Result<String, String> {
        let word = crate::hub::owner::word(&self.env.store, input).await?;
        let key = p::KEY.some(input)?;
        let value = p::CEILINGS
            .raw(input)
            .ok_or("ceilings: {cost: number or \"off\"} is required")?;
        if !value
            .as_object()
            .is_some_and(|m| m.len() == 1 && m.contains_key("cost"))
        {
            return Err("lane.ceiling changes only ceilings.cost".into());
        }
        let cost =
            super::record::ceilings(Some(value), &crate::config::lanes::Ceilings::default())?.cost;
        self.reopen(
            key,
            Some("continue with the owner's new cost ceiling"),
            Some(super::reopen::Override::Ceiling(word, cost)),
        )
        .await
    }

    /// Ceilings (WS req. 24-27): reached ones hold the lane; unknown totals warn once per kind.
    async fn ceilings(&self, rec: &Record, now: i64) -> bool {
        let c = rec.ceilings;
        let mut reached = Vec::new();
        #[allow(clippy::cast_precision_loss)]
        let minutes = (now - rec.opened_ms) as f64 / 60_000.0;
        if let Some(limit) = c.minutes
            && minutes >= limit
        {
            reached.push(format!("wall {minutes:.0} of {limit} minutes"));
        }
        if c.tokens.is_some() || c.cost.is_some() {
            match self.read_spend(rec) {
                Ok((tokens, cost)) => {
                    if let Some(limit) = c.tokens
                        && tokens >= limit
                    {
                        reached.push(format!("{tokens} of {limit} tokens"));
                    }
                    if let Some(limit) = c.cost
                        && cost >= limit
                    {
                        reached.push(format!("{cost:.4} of {limit} USD (estimate)"));
                    }
                }
                Err(issue) => {
                    let kinds: Vec<&str> = [("tokens", c.tokens), ("cost", c.cost)]
                        .iter()
                        .filter(|(_, v)| v.is_some())
                        .map(|(k, _)| *k)
                        .filter(|k| !rec.watch.ceiling_warned.iter().any(|w| w == k))
                        .collect();
                    if !kinds.is_empty() {
                        self.alert(
                            &rec.key,
                            "ceiling unchecked",
                            &format!("{} total unknown: {issue}", kinds.join(" and ")),
                            false,
                        )
                        .await;
                        let kinds: Vec<String> = kinds.iter().map(|k| (*k).to_string()).collect();
                        self.keep(&rec.key, |r| r.watch.ceiling_warned.extend(kinds))
                            .await;
                    }
                }
            }
        }
        if reached.is_empty() {
            return false;
        }
        let text = format!("ceiling reached: {}", reached.join(", "));
        if rec.watch.ceiling.as_deref() != Some(text.as_str()) {
            let _ = self
                .env
                .store
                .lanes(LaneWrite::Report {
                    key: rec.key.clone(),
                    run_id: rec.run_id.clone(),
                    kind: "stuck".into(),
                    text: text.clone(),
                    summary: None,
                    evidence: "{}".into(),
                    items: Vec::new(),
                    relay: "held: hub report".into(),
                })
                .await;
            self.alert(
                &rec.key,
                "ceiling",
                &format!("{text}; the lane is held. Raise or remove the ceiling and continue it."),
                true,
            )
            .await;
            let t = text.clone();
            self.keep(&rec.key, |r| r.watch.ceiling = Some(t)).await;
        }
        if let Err(e) = self.pause(&rec.key, "oversight", &text).await {
            log::warn("ceiling hold failed", &[("lane", &rec.key), ("error", &e)]);
        }
        true
    }
}

/// The next change of the workers' connections; never, without a worker table.
async fn worker_change(rx: &mut Option<watch::Receiver<u64>>) {
    if let Some(rx) = rx
        && rx.changed().await.is_ok()
    {
        return;
    }
    std::future::pending::<()>().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o() -> Oversight {
        Oversight {
            first_reminder: Duration::from_secs(10),
            second_reminder: Duration::from_secs(20),
            stall: Duration::from_secs(40),
            busy: Duration::from_secs(20),
            quiet: Duration::from_secs(20),
            ..Oversight::default()
        }
    }

    fn facts(now_s: i64) -> Facts<'static> {
        Facts {
            now: now_s * 1000,
            progress_ms: 0,
            activity_ms: 0,
            idle: true,
            working_since: None,
            worked_ms: 0,
            last_kind: None,
            sample_complete: true,
        }
    }

    #[test]
    fn reminders_only_while_idle_then_one_stall_alert() {
        let w = Watch::default();
        assert_eq!(decide(&w, &facts(5), &o()).remind, None);
        assert_eq!(decide(&w, &facts(5), &o()).next_ms, Some(10_000));
        assert_eq!(decide(&w, &facts(10), &o()).remind, Some(1));
        let busy = Facts {
            idle: false,
            ..facts(10)
        };
        assert_eq!(decide(&w, &busy, &o()).remind, None);
        let one = Watch {
            reminders: 1,
            ..Watch::default()
        };
        assert_eq!(decide(&one, &facts(15), &o()).remind, None);
        assert_eq!(decide(&one, &facts(20), &o()).remind, Some(2));
        let two = Watch {
            reminders: 2,
            ..Watch::default()
        };
        assert_eq!(
            decide(&two, &facts(39), &o()),
            Due {
                next_ms: Some(40_000),
                ..Due::default()
            }
        );
        let d = decide(&two, &facts(40), &o());
        assert!(d.stall && d.remind.is_none());
        let alerted = Watch {
            reminders: 2,
            alerted: true,
            ..Watch::default()
        };
        assert_eq!(decide(&alerted, &facts(100), &o()), Due::default());
        // A waiting lane is never reminded.
        let waiting = Facts {
            last_kind: Some("stopped"),
            ..facts(12)
        };
        assert_eq!(decide(&w, &waiting, &o()).remind, None);
    }

    #[test]
    fn stuck_needs_a_complete_sample() {
        let w = Watch {
            alerted: true,
            ..Watch::default()
        };
        let busy = Facts {
            idle: false,
            working_since: Some(0),
            ..facts(25)
        };
        assert!(decide(&w, &busy, &o()).stuck);
        let incomplete = Facts {
            sample_complete: false,
            ..busy
        };
        assert!(!decide(&w, &incomplete, &o()).stuck);
        let early = Facts {
            working_since: Some(10_000),
            ..busy
        };
        assert!(!decide(&w, &early, &o()).stuck);
        let obstacle = Facts {
            last_kind: Some("stuck"),
            ..busy
        };
        assert!(!decide(&w, &obstacle, &o()).stuck);
    }

    /// The lane's own turns hold off the stall: its last turn, or a running one until the busy
    /// threshold; after a reminder only the turn before it counts. An idle lane still stalls.
    #[test]
    fn own_turns_hold_off_the_stall_but_an_idle_lane_still_stalls() {
        let turned = Watch {
            active_ms: 30_000,
            ..Watch::default()
        };
        assert!(!decide(&turned, &facts(40), &o()).stall);
        assert_eq!(decide(&turned, &facts(40), &o()).next_ms, Some(70_000));
        assert!(decide(&turned, &facts(70), &o()).stall);
        let working = Facts {
            idle: false,
            working_since: Some(10_000),
            ..facts(65)
        };
        assert!(
            !decide(&Watch::default(), &working, &o()).stall,
            "a running turn counts until the busy threshold"
        );
        let long = Facts {
            now: 70_000,
            ..working
        };
        assert!(decide(&Watch::default(), &long, &o()).stall);
        // Turns after a reminder only answer it: the turn before the reminder stands.
        let reminded = Watch {
            reminders: 1,
            active_ms: 60_000,
            own_ms: 5_000,
            ..Watch::default()
        };
        assert!(decide(&reminded, &facts(45), &o()).stall);
        assert!(decide(&Watch::default(), &facts(40), &o()).stall);
    }

    /// A running turn that keeps working (tool calls or model turns OMP finished, lane reports) is
    /// not stuck once past `busy`: `quiet` counts from its latest work. A turn without work for
    /// `quiet` past `busy` is still stuck, and a turn that keeps working without evidence still
    /// stalls at `busy` plus `stall`.
    #[test]
    fn a_working_turn_is_not_stuck_until_its_work_stops() {
        let w = Watch::default();
        let working = Facts {
            idle: false,
            working_since: Some(0),
            worked_ms: 15_000,
            ..facts(25)
        };
        let due = decide(&w, &working, &o());
        assert!(!due.stuck, "a turn that worked 10 s ago was called stuck");
        assert_eq!(due.next_ms, Some(35_000));
        let stopped = Facts {
            now: 35_000,
            ..working
        };
        assert!(decide(&w, &stopped, &o()).stuck);
        let no_work = Facts {
            worked_ms: 0,
            ..working
        };
        assert!(
            decide(&w, &no_work, &o()).stuck,
            "a turn with no work is stuck at busy"
        );
        // Work does not hold off the stall: a lane looping without evidence still gets that alert.
        let long = Facts {
            idle: false,
            working_since: Some(10_000),
            worked_ms: 69_000,
            ..facts(70)
        };
        assert!(decide(&w, &long, &o()).stall);
        assert!(!decide(&w, &long, &o()).stuck);
    }
}
