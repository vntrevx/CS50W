//! Browser approvals for a local, live headless lane only.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{Lanes, Record, State};
use crate::config::valid_name;
use crate::host::headless::{ApprovalRefusal, Decision, FormRefusal, FormReply};
use crate::host::hosted::{Hosted, Hosting};
use crate::host::{Control, Snapshot};

impl Lanes<Hosted> {
    pub(crate) fn web_approval_sessions(&self) -> Vec<(String, Arc<Hosting>)> {
        let mut sessions: Vec<_> = self.live_map().iter()
            .filter(|(_, session)| matches!(session.as_ref(), Hosting::Headless(_)))
            .map(|(key, session)| (key.clone(), Arc::clone(session)))
            .collect();
        sessions.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
        sessions
    }

    pub(crate) async fn web_approval_room(
        &self,
        key: &str,
        session: &Arc<Hosting>,
        expected: &Snapshot,
    ) -> Result<Option<String>, ApprovalRefusal> {
        let rec = self.approval_record(key, expected).await?;
        if self.approval_current(key, session).is_none() {
            return Err(ApprovalRefusal::Stale);
        }
        Ok(rec.room().filter(|room| valid_name(room)).map(str::to_owned))
    }

    pub(crate) async fn web_decide_approval(
        &self,
        key: &str,
        expected: &Arc<Hosting>,
        ticket: &str,
        decision: Decision,
    ) -> Result<(), ApprovalRefusal> {
        let _turn = self.turn(key).await.map_err(|_| ApprovalRefusal::Busy)?;
        let Hosting::Headless(child) = expected.as_ref() else {
            return Err(ApprovalRefusal::Stale);
        };
        let snapshot = child.snapshot();
        self.approval_record(key, &snapshot).await?;
        child.decide_approval(&snapshot, ticket, decision, &self.env.config, || {
            self.approval_current(key, expected)
        }).await
    }

    pub(crate) async fn web_respond_form(
        &self,
        key: &str,
        expected: &Arc<Hosting>,
        ticket: &str,
        reply: FormReply<'_>,
        running: impl Fn() -> bool + Send,
    ) -> Result<(), FormRefusal> {
        let _turn = self.turn(key).await.map_err(|_| FormRefusal::Busy)?;
        let Hosting::Headless(child) = expected.as_ref() else {
            return Err(FormRefusal::Stale);
        };
        let snapshot = child.snapshot();
        self.approval_record(key, &snapshot).await.map_err(|_| FormRefusal::Stale)?;
        child.respond_form(&snapshot, ticket, reply, &self.env.config, move || {
            if !running() {
                return None;
            }
            self.approval_current(key, expected)
        }).await
    }

    async fn approval_record(&self, key: &str, expected: &Snapshot) -> Result<Record, ApprovalRefusal> {
        let (rec, _) = self.load(key).await.map_err(|_| ApprovalRefusal::Stale)?;
        if rec.key != key
            || super::record::key_error(key).is_some()
            || matches!(rec.state, State::Starting | State::Closing | State::Closed)
            || rec.intent.is_some()
            || rec.pending_reopen.is_some()
            || rec.worker.is_some()
            || rec.runtime != crate::config::session::RuntimeKind::Headless
            || rec.handle.as_deref() != Some(expected.handle.as_str())
            || rec.session_id.is_none()
            || rec.session_id != expected.session_id
            || rec.session_file != expected.session_file
        {
            return Err(ApprovalRefusal::Stale);
        }
        Ok(rec)
    }

    /// Keeps this exact lane child in the live map during the synchronous consume.
    fn approval_current(&self, key: &str, expected: &Arc<Hosting>) -> Option<impl Sized> {
        let live = self.live_map();
        (!self.starts.stopping.load(Ordering::Acquire)
            && live.get(key).is_some_and(|actual| Arc::ptr_eq(actual, expected)))
            .then_some(live)
    }
}
