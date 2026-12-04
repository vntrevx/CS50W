//! A lifecycle request owns only its first answer; the lane actor owns continuing recovery.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;

use super::{Lanes, Posted};
use super::reopen::{Override, ReopenRequest};
use super::web_view::Target;
use crate::host::Runtime;
use crate::jobs::event::{Emit, EventKind, Severity};
use crate::store::host::episode::Episode;

#[derive(Default)]
pub(super) struct Reply {
    first: Option<oneshot::Sender<Result<String, String>>>,
    continuing: bool,
    pub(super) begun: bool,
}

impl Reply {
    pub(super) fn pending(&self) -> bool {
        self.first.is_some()
    }

    fn send(&mut self, text: String) -> bool {
        self.first
            .take()
            .is_some_and(|first| first.send(Ok(text)).is_ok())
    }

    pub(super) fn recovering(
        &mut self,
        key: &str,
        episode: &Episode,
        delay: Duration,
    ) -> Result<(), String> {
        let deadline =
            jiff::Timestamp::from_millisecond(episode.deadline_ms).map_err(|e| e.to_string())?;
        let text = format!(
            "recovering: retry attempt {} of ≤5, next retry in {} s, episode ends by {deadline}; the work and worktree are kept. Watch cataly lane status {key} and the lane's thread",
            episode.retries,
            delay.as_millis().div_ceil(1000)
        );
        self.continuing = true;
        self.send(text);
        Ok(())
    }
}

impl<R: Runtime> Lanes<R> {
    pub(super) async fn reopen(
        self: &Arc<Self>,
        key: &str,
        note: Option<&str>,
        owner: Option<Override>,
    ) -> Result<String, String> {
        let note = match &owner {
            Some(request) => Some(format!(
                "{}; owner {}: {}",
                note.unwrap_or("restart now"),
                request.word().tag(),
                request.word().text
            )),
            None => note.map(str::to_string),
        };
        self.reopen_request(key.to_string(), note, ReopenRequest::Native(owner)).await
    }

    pub(super) async fn reopen_web(self: &Arc<Self>, target: Target, note: Option<&str>) -> Result<String, String> {
        self.reopen_request(target.key.clone(), note.map(str::to_string), ReopenRequest::Web(target)).await
    }

    async fn reopen_request(self: &Arc<Self>, key: String, note: Option<String>, request: ReopenRequest) -> Result<String, String> {
        let (first, answer) = oneshot::channel();
        let mut reply = Reply {
            first: Some(first),
            continuing: false,
            begun: false,
        };
        let lanes = Arc::clone(self);
        let web = matches!(request, ReopenRequest::Web(_));
        tokio::spawn(async move {
            let result = lanes
                .reopen_task(&key, note.as_deref(), request, &mut reply)
                .await;
            let (resumed, text) = match result {
                Ok(text) => (true, text),
                Err(why) => {
                    if web && !reply.begun {
                        if let Some(first) = reply.first.take() {
                            drop(first.send(Err(why)));
                        }
                        return;
                    }
                    if reply.begun
                        && !lanes
                            .starts
                            .stopping
                            .load(std::sync::atomic::Ordering::Acquire)
                    {
                        lanes.reopen_refused(&key, &why).await;
                    }
                    (
                        false,
                        format!("held: {why}; the work and worktree are kept"),
                    )
                }
            };
            if reply.continuing {
                lanes.reopen_finished(&key, &text, resumed).await;
            } else {
                reply.send(text);
            }
            lanes.prune_attempts().await;
        });
        answer
            .await
            .map_err(|_| "the lifecycle request ended without an answer; work is retained".to_string())?
    }

    async fn reopen_refused(&self, key: &str, why: &str) {
        let Ok(_turn) = self.turn(key).await else {
            return;
        };
        self.reopen_failed_locked(key, why).await;
    }

    pub(super) async fn reopen_failed_locked(&self, key: &str, why: &str) {
        let Ok((mut rec, rev)) = self.load(key).await else {
            return;
        };
        if rec.state == super::record::State::Closed
            || matches!(
                rec.start_note.as_deref(),
                Some("start failed; work retained" | "start held: model")
            )
        {
            return;
        }
        if let Some(session) = self.session(key) {
            let stopped = super::supervisor::stop(&*session).await;
            rec.startup_cleanup = Some(stopped.cleanup);
            self.drop_session(key);
        }
        if self
            .starts
            .stopping
            .load(std::sync::atomic::Ordering::Acquire)
        {
            if let Err(error) = self.save(&rec, Some(rev), None).await {
                crate::log::warn(
                    "interrupted reopen cleanup not saved",
                    &[("lane", &key), ("error", &error)],
                );
            }
            return;
        }
        let target = format!("lane:{key}");
        if let Err(error) = self
            .hold_episode(
                &crate::host::startup::Recovery {
                    store: &self.env.store,
                    target: &target,
                },
                why,
            )
            .await
        {
            rec.receipt
                .push(format!("recovery hold not recorded: {error}"));
        }
        super::cleanup::hold_failed(&mut rec, why);
        self.announce_hold(&rec, rev, why).await;
    }

    async fn reopen_finished(&self, key: &str, text: &str, resumed: bool) {
        // Terminal failure already emits the start-held lane alert at the failure owner.
        if resumed {
            self.emit(
                Emit::new(EventKind::LaneRecap, Severity::Info, true, key)
                    .for_owner()
                    .with("lane", key)
                    .with("detail", text),
            );
        }
        let rec = match self.load(key).await {
            Ok((rec, _)) => rec,
            Err(why) => {
                self.alert_home(
                    key,
                    "recovery result thread unavailable",
                    &format!("{text}; {why}"),
                    true,
                )
                .await;
                return;
            }
        };
        let Some(thread) = rec
            .thread
            .as_deref()
            .and_then(|thread| thread.strip_prefix("web:"))
        else {
            return;
        };
        let seed = format!(
            "lane-recovery:{key}:{}:{}",
            rec.run_id,
            crate::sys::now_ms()
        );
        match self.env.threads.post(thread, text, &seed, &[]).await {
            Posted::Confirmed => {}
            Posted::Rejected(why) | Posted::Uncertain(why) => {
                self.alert_home(key, "recovery result not posted", &why, true)
                    .await;
            }
        }
    }
}
