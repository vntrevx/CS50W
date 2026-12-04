use crate::ops::PostRef;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Category {
    #[default]
    Active,
    Archived,
    Queued,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Lane,
    Queued,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct Identity {
    pub(crate) key: String,
    pub(crate) kind: Kind,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct Target {
    #[serde(flatten)]
    pub(crate) id: Identity,
    pub(crate) revision: String,
    pub(crate) room: Option<String>,
    pub(crate) source: Option<String>,
    pub(crate) thread: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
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

impl Action {
    pub(crate) const fn asks_note(self) -> bool {
        matches!(self, Self::Object | Self::Repair)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum State {
    Starting,
    Running,
    Held,
    Claimed,
    Rejected,
    Closing,
    Closed,
    Pending,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Summary {
    pub(crate) target: Target,
    pub(crate) title: String,
    pub(crate) state: State,
    pub(crate) worker: Option<String>,
    pub(crate) worker_online: bool,
    pub(crate) actions: Vec<Action>,
    pub(crate) outcome: Option<String>,
    pub(crate) opened_ms: Option<i64>,
    pub(crate) closed_ms: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Worker {
    pub(crate) name: String,
    pub(crate) online: bool,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) lanes: Vec<Summary>,
    pub(crate) queued: Vec<Summary>,
    pub(crate) workers: Vec<Worker>,
    pub(crate) repos: Vec<String>,
    pub(crate) next: Option<String>,
}

impl Snapshot {
    pub(crate) fn find(&self, id: &Identity) -> Option<&Summary> {
        self.lanes.iter().chain(&self.queued).find(|row| row.target.id == *id)
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Detail {
    pub(crate) lane: Summary,
    pub(crate) reports: Vec<Report>,
    pub(crate) checks: Vec<Check>,
    pub(crate) claim: Option<Claim>,
    pub(crate) objection: Vec<String>,
    pub(crate) worktrees: Vec<String>,
    pub(crate) cwd: Option<String>,
    pub(crate) output: Vec<String>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Report {
    pub(crate) id: String,
    pub(crate) at_ms: i64,
    pub(crate) status: String,
    pub(crate) summary: String,
    pub(crate) text: String,
    pub(crate) checks: Vec<String>,
    pub(crate) outputs: Vec<String>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Check {
    pub(crate) signal: String,
    pub(crate) pass: bool,
    pub(crate) detail: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Claim {
    pub(crate) evidence: String,
    pub(crate) close_at_ms: Option<i64>,
    pub(crate) explicit_review: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Open {
    pub(crate) source: PostRef,
    pub(crate) request_id: String,
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) task: String,
    pub(crate) path: String,
    pub(crate) repo: Option<String>,
    pub(crate) worker: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Opened {
    pub(super) key: String,
    pub(super) outcome: String,
    pub(super) thread: String,
}

#[derive(Deserialize)]
pub(super) struct Applied {
    pub(super) outcome: String,
}
