//! One bounded operations-alert page; reading and paging never acknowledge a notice.

use crate::ops::PostRef;
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct AlertsPage {
    pub(crate) notices: Vec<Alert>,
    pub(crate) recent: Vec<AlertEvent>,
    pub(crate) next: Option<i64>,
    pub(crate) muted_until_ms: Option<i64>,
    pub(crate) default_mute_minutes: u64,
    pub(crate) suppressed_active: usize,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Alert {
    pub(crate) id: i64,
    pub(crate) room: String,
    pub(crate) at_ms: i64,
    pub(crate) read: bool,
    pub(crate) state: AlertState,
    pub(crate) text: String,
}

impl Alert {
    pub(crate) fn reference(&self) -> PostRef {
        PostRef { room: self.room.clone(), id: self.id }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AlertState {
    Notice,
    Active,
    Resolved,
    Resolution,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct AlertEvent {
    pub(crate) at_ms: i64,
    pub(crate) text: String,
}

#[derive(Default)]
pub(crate) struct AlertFeed {
    pub(crate) before: Option<i64>,
    pub(crate) page: Option<AlertsPage>,
}

impl AlertFeed {
    pub(crate) fn apply(&mut self, before: Option<i64>, page: AlertsPage) {
        self.before = before;
        self.page = Some(page);
    }

    pub(crate) fn marked(&mut self, post: &PostRef) {
        if let Some(page) = &mut self.page
            && let Some(alert) = page.notices.iter_mut().find(|row| row.id == post.id && row.room == post.room)
        {
            alert.read = true;
        }
    }

    pub(crate) fn muted(&mut self, until: Option<i64>) {
        if let Some(page) = &mut self.page {
            page.muted_until_ms = until;
        }
    }
}
