//! Owner controls operate under the lane's existing turn or the queue's CAS reservation.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::checks::Signal;
use super::queue::Queued;
use super::record::{Record, State};
use super::web_view::{Kind, Target, online, safe_text};
use super::Lanes;
use crate::host::{Control, DeliverOutcome, Delivery, Runtime, Snapshot, Status, Timing};
use crate::store::lanes::{MOVED_ON, Revision};
use crate::worker::link::Workers;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Interrupt,
    Pause,
    Resume,
    Reopen,
    Check,
    Review,
    Object,
    Repair,
    Start,
    Cancel,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Interrupted,
    Paused,
    Resumed,
    Reopened,
    Held,
    Recovering,
    CheckPassed,
    CheckFailed,
    Reviewed,
    Objected,
    RepairSent,
    RepairUncertain,
    Started,
    Cancelled,
    Unconfirmed,
}

impl Action {
    pub(crate) const fn needs_note(self) -> bool {
        matches!(self, Self::Object | Self::Repair)
    }

    pub(super) fn queue_options(q: &Queued, worker_online: bool, now: i64) -> Vec<Self> {
        let mut actions = vec![Self::Cancel];
        if q.pending() && worker_online && q.after.is_empty() && q.owner_message.is_none()
            && q.expires_ms > now
        {
            actions.push(Self::Start);
        }
        actions
    }

    pub(super) fn lane_options(rec: &Record, live: Option<&Snapshot>, worker_online: bool) -> Vec<Self> {
        if !worker_online || rec.pending_reopen.is_some() {
            return Vec::new();
        }
        let parked = rec.state == State::Held && rec.intent.as_ref().is_some_and(|i| i.outcome == "parked");
        if live.is_none() && rec.session_id.is_some() && rec.session_file.is_some()
            && (parked || (rec.intent.is_none() && (rec.state == State::Closed || rec.lost.is_some())))
        {
            return vec![Self::Reopen];
        }
        let Some(live) = live else { return Vec::new() };
        if !rec.open() || rec.intent.is_some() || rec.doubt.is_some() || rec.lost.is_some() {
            return Vec::new();
        }
        let mut actions = Vec::new();
        if live.status == Status::Working
            && matches!(rec.state, State::Running | State::Claimed | State::Rejected)
        {
            actions.push(Self::Interrupt);
        }
        if matches!(rec.state, State::Running | State::Rejected) {
            actions.push(Self::Pause);
        }
        if rec.state == State::Held && rec.start_note.is_none() && live.quota_blocked.is_none() {
            actions.push(Self::Resume);
        }
        if rec.state == State::Claimed {
            actions.push(Self::Object);
        }
        if live.status == Status::Idle && !live.input_blocked && live.quota_blocked.is_none() {
            let checked = !rec.web_checks.is_empty();
            let passed = checked && rec.web_checks.iter().all(|o| o.pass);
            if rec.state == State::Rejected || (checked && !passed
                && matches!(rec.state, State::Running | State::Claimed))
            {
                actions.push(Self::Repair);
            }
            if owner_review(rec) && matches!(rec.state, State::Running | State::Claimed | State::Rejected | State::Held) {
                actions.push(Self::Check);
                if passed {
                    actions.push(Self::Review);
                }
            }
        }
        actions
    }
}

/// Only web's scoped completion conditions may be executed through browser controls. Existing
/// local commands, URLs and unrestricted `file` checks continue to run at their native callers.
pub(super) fn owner_review(rec: &Record) -> bool {
    rec.origin.as_deref().is_some_and(|s| s.starts_with("web:"))
        && matches!(rec.checks.as_slice(), [Signal::WorkspaceFile { .. }])
}

impl<R: Runtime> Lanes<R> {
    pub(super) async fn verify_web_target(&self, offered: &Target, actual: Target) -> Result<(), String> {
        if *offered != actual {
            return Err(MOVED_ON.into());
        }
        if !self.env.store.read(move |reads| actual.verified(reads)).await.map_err(|e| e.to_string())? {
            return Err("확인된 웹 원문과 작업 스레드가 없습니다.".into());
        }
        Ok(())
    }

    pub(crate) async fn web_lane_action(self: &Arc<Self>, workers: &Workers, target: Target, action: Action, note: Option<String>) -> Result<Outcome, String> {
        let key = &target.key;
        match (target.kind, action) {
            (Kind::Queued, Action::Start) => {
                let answer = self.start_queued_as(key, None, Some(&target)).await?;
                return Ok(match answer["outcome"].as_str() {
                    Some("started") => Outcome::Started,
                    Some("start held: model") => Outcome::Held,
                    _ => Outcome::Unconfirmed,
                });
            }
            (Kind::Queued, Action::Cancel) => {
                self.cancel_queued_as(key, Some(&target)).await?;
                return Ok(Outcome::Cancelled);
            }
            (Kind::Lane, Action::Reopen) => {
                let answer = self.reopen_web(target, note.as_deref()).await?;
                return Ok(if answer.starts_with("recovering:") { Outcome::Recovering }
                    else if answer.starts_with("held:") { Outcome::Held }
                    else { Outcome::Reopened });
            }
            (Kind::Lane, Action::Interrupt | Action::Pause | Action::Resume | Action::Check
                | Action::Review | Action::Object | Action::Repair) => {}
            (Kind::Queued, Action::Interrupt | Action::Pause | Action::Resume | Action::Reopen
                | Action::Check | Action::Review | Action::Object | Action::Repair)
            | (Kind::Lane, Action::Start | Action::Cancel) => return Err("이 작업 유형에서 사용할 수 없는 동작입니다.".into()),
        }
        let _turn = self.turn(key).await?;
        let (mut rec, rev) = self.load(key).await?;
        self.verify_web_target(&target, Target::lane(&rec, rev)).await?;
        let snap = self.bound_snapshot(&rec);
        if !Action::lane_options(&rec, snap.as_deref(), online(workers, rec.worker.as_deref())).contains(&action) {
            return Err("현재 작업 상태에서는 사용할 수 없는 동작입니다. 새로고침 후 다시 확인하세요.".into());
        }
        let note = note.as_deref();
        match action {
            Action::Interrupt => {
                let session = self.session(key).ok_or(MOVED_ON)?;
                self.save(&rec, Some(rev), Some("owner requested interruption".into())).await?;
                session.interrupt().await?;
                Ok(Outcome::Interrupted)
            }
            Action::Pause => {
                self.pause_locked(rec, rev, "owner", note.unwrap_or("웹에서 일시 정지")).await?;
                Ok(Outcome::Paused)
            }
            Action::Resume => {
                self.resume_locked(rec, rev).await?;
                Ok(Outcome::Resumed)
            }
            Action::Check => {
                rec.web_checks = self.read_checks(&rec).await;
                let passed = rec.web_checks.iter().all(|o| o.pass);
                self.save(&rec, Some(rev), Some("owner checked completion signals".into())).await?;
                Ok(if passed { Outcome::CheckPassed } else { Outcome::CheckFailed })
            }
            Action::Review => self.web_review(rec, rev, note).await,
            Action::Object => {
                let note = note.ok_or("이의 제기 내용을 입력하세요.")?;
                self.reject(rec, rev, &[note.to_string()], "the owner").await?;
                Ok(Outcome::Objected)
            }
            Action::Repair => self.web_repair(rec, rev, note.ok_or("보완 내용을 입력하세요.")?).await,
            Action::Reopen | Action::Start | Action::Cancel => Err("이 작업 유형에서 사용할 수 없는 동작입니다.".into()),
        }
    }

    async fn web_review(&self, mut rec: Record, rev: Revision, note: Option<&str>) -> Result<Outcome, String> {
        // Re-read live checks and never turn a stale green card into permission to close.
        let (checks, closure) = self.observe_close_checks(&rec).await;
        rec.web_checks = checks;
        match closure {
            Ok(lines) => {
                self.commit_close(rec, rev, note.unwrap_or("owner reviewed completion"), lines, None).await?;
                Ok(Outcome::Reviewed)
            }
            Err(blocked) => {
                self.save(&rec, Some(rev), Some("completion review remained open".into())).await?;
                Err(match blocked {
                    Some(reasons) => format!("검토 완료되지 않았습니다: {}", safe_text(&reasons.join("; "), 500)),
                    None => "답변 대기 중이거나 작업 중입니다. 완료 후 다시 확인하세요.".into(),
                })
            }
        }
    }

    async fn web_repair(&self, mut rec: Record, rev: Revision, note: &str) -> Result<Outcome, String> {
        let key = rec.key.clone();
        let (session, expected_session) = self.session(&key).zip(rec.session_id.clone()).ok_or(MOVED_ON)?;
        if self.undelivered(&key).await > 0 {
            return Err("먼저 전달 대기 중인 메시지가 완료되어야 합니다.".into());
        }
        // Consume the inspected revision before any write. A late/missing response is never a
        // reason to send this repair again, and there is no queue to drift to another session.
        rec.claim = None;
        rec.state = State::Rejected;
        rec.web_checks.clear();
        let saved = self.save(&rec, Some(rev), Some("owner requested repair in this session".into())).await?;
        let result = session.deliver(Delivery {
            expected_session,
            text: format!("[Owner review / repair] {note}"),
            timing: Timing::Idle,
            steer: false,
            fresh: false,
        }).await;
        match result {
            DeliverOutcome::Delivered { .. } => Ok(Outcome::RepairSent),
            DeliverOutcome::InDoubt(reason) => {
                rec.doubt = Some("owner repair delivery unconfirmed".into());
                self.save(&rec, Some(saved), Some("owner repair delivery unconfirmed".into())).await?;
                self.alert_doubt(&key, 1, &reason).await;
                Ok(Outcome::RepairUncertain)
            }
            DeliverOutcome::NotReady(_, _) | DeliverOutcome::Refused(_) | DeliverOutcome::TooLarge(_) => {
                Err("같은 세션에 보완 요청을 보내지 못했습니다. 새 상태를 확인하세요.".into())
            }
        }
    }
}
