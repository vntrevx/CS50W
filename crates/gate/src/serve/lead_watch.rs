use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use proto::lead::{SessionState, StatusView};
use tokio::sync::{Mutex, Notify, watch};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at, sleep_until, timeout};

use crate::hub;

const ACTIVE_POLL: Duration = Duration::from_millis(90);
const IDLE_POLL: Duration = Duration::from_secs(1);
const READ_TIMEOUT: Duration = Duration::from_millis(400);
const SEND_GRACE: Duration = Duration::from_secs(2);
const HEARTBEAT: Duration = Duration::from_secs(4);

#[derive(Default)]
struct State {
    running: bool,
    active_until: Option<Instant>,
}

pub(super) struct LeadWatch {
    state: Mutex<State>,
    wake: Notify,
    // False until this worker has established a baseline. Watch versions represent changes.
    changes: watch::Sender<bool>,
}

impl LeadWatch {
    pub(super) fn new() -> Self {
        let (changes, _) = watch::channel(false);
        Self {
            state: Mutex::default(),
            wake: Notify::new(),
            changes,
        }
    }

    pub(super) async fn subscribe(self: &Arc<Self>, socket: &Path) -> Subscription {
        let mut state = self.state.lock().await;
        let changes = self.changes.subscribe();
        if !state.running {
            state.running = true;
            tokio::spawn(Arc::clone(self).run(socket.to_path_buf()));
        }
        Subscription {
            changes,
            heartbeat: None,
        }
    }

    pub(super) async fn lead_sent(&self) {
        let mut state = self.state.lock().await;
        state.active_until = Some(Instant::now() + SEND_GRACE);
        if self.changes.receiver_count() != 0 {
            self.wake.notify_one();
        }
    }

    async fn run(self: Arc<Self>, socket: PathBuf) {
        // None means no sample yet; Some(None) means the upstream is unavailable.
        let mut previous = None;
        loop {
            tokio::select! {
                biased;
                () = self.changes.closed() => {
                    let mut state = self.state.lock().await;
                    // A subscriber can join while the last receiver is closing. Serialize
                    // retiring this worker with subscribing so the next read never overlaps.
                    if self.changes.receiver_count() == 0 {
                        self.changes.send_replace(false);
                        state.running = false;
                        return;
                    }
                }
                () = self.poll(&socket, &mut previous) => {}
            }
        }
    }

    async fn poll(&self, socket: &Path, previous: &mut Option<Option<StatusView>>) {
        let started = Instant::now();
        let status = match timeout(READ_TIMEOUT, hub::lead_status(socket, 1)).await {
            Ok(Ok(value)) => Some(value),
            Ok(Err(_)) | Err(_) => None,
        };
        let working = status
            .as_ref()
            .and_then(|view| view.session.as_ref())
            .is_some_and(|session| session.status == SessionState::Working);
        if previous.as_ref() != Some(&status) {
            *previous = Some(status);
            self.changes.send_replace(true);
        }

        let active = working
            || self
                .state
                .lock()
                .await
                .active_until
                .is_some_and(|until| until > Instant::now());
        let next = started + if active { ACTIVE_POLL } else { IDLE_POLL };
        tokio::select! {
            () = sleep_until(next) => {}
            () = self.wake.notified() => sleep_until(started + ACTIVE_POLL).await,
        }
    }
}

pub(super) struct Subscription {
    changes: watch::Receiver<bool>,
    heartbeat: Option<Interval>,
}

impl Subscription {
    pub(super) async fn next(&mut self) -> Option<bool> {
        if let Some(heartbeat) = &mut self.heartbeat {
            tokio::select! {
                result = self.changes.changed() => result.map(|()| true).ok(),
                _ = heartbeat.tick() => Some(false),
            }
        } else {
            // Set the initial cursor before signaling so the client's first refresh cannot race
            // an unpublished baseline. Waiting here remains cancellable by the socket writer.
            if self.changes.wait_for(|ready| *ready).await.is_err() {
                return None;
            }
            let mut heartbeat = interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
            heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
            self.heartbeat = Some(heartbeat);
            Some(true)
        }
    }
}
