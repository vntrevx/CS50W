//! Browser state for actual OMP sessions, separate from ordinary Cataly rooms and lane threads.

use proto::web::{WEB_SESSION_CREATE, WEB_SESSION_OPEN, WEB_SESSION_REMOVE, is_omp_session_id};
use serde::Deserialize;
use serde_json::{Value, json};

const ROOM_PREFIX: &str = "omp-";

/// Only the hub-issued opaque ID is accepted, never a transcript path.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String")]
pub(crate) struct Id(String);

impl TryFrom<String> for Id {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        if is_omp_session_id(&id) {
            Ok(Self(id))
        } else {
            Err("세션 식별자가 올바르지 않아요.")
        }
    }
}

impl Id {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn room(&self) -> String {
        format!("{ROOM_PREFIX}{}", self.0)
    }

    pub(crate) fn is_room(&self, room: &str) -> bool {
        room.strip_prefix(ROOM_PREFIX) == Some(self.as_str())
    }
}

pub(crate) fn is_session_room(room: &str) -> bool {
    room.strip_prefix(ROOM_PREFIX).is_some_and(is_omp_session_id)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) id: Id,
    title: String,
    pub(crate) project: Option<String>,
}

impl Entry {
    pub(crate) fn title(&self) -> &str {
        let title = self.title.trim();
        if title.is_empty() { "제목 없는 세션" } else { title }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Catalog {
    pub(crate) sessions: Vec<Entry>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub(crate) active: Option<Id>,
    pub(crate) next: Option<Id>,
}

impl Catalog {
    pub(crate) fn find(&self, id: &Id) -> Option<&Entry> {
        self.sessions.iter().find(|entry| entry.id == *id)
    }

    pub(crate) fn append(&mut self, page: Self) {
        self.active = page.active;
        self.next = page.next;
        for entry in page.sessions {
            if let Some(prior) = self.sessions.iter_mut().find(|row| row.id == entry.id) {
                *prior = entry;
            } else {
                self.sessions.push(entry);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    User,
    Assistant,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Message {
    pub(crate) role: Role,
    pub(crate) text: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Archive {
    pub(crate) messages: Vec<Message>,
    pub(crate) truncated: bool,
}

pub(crate) enum Intent {
    Refresh,
    More,
    RefreshHistory,
    View(Id),
    Change { change: Change, expected: Option<Id> },
}

pub(crate) enum Change {
    Create,
    Open(Id),
    Hide(Id),
    Delete(Id),
}

impl Change {
    pub(crate) fn request(&self, expected: Option<&Id>) -> (&'static str, Value) {
        let expected = expected.map(Id::as_str);
        match self {
            Self::Create => (WEB_SESSION_CREATE, json!({ "expected": expected })),
            Self::Open(id) => (WEB_SESSION_OPEN, json!({ "id": id.as_str(), "expected": expected })),
            Self::Hide(id) => (WEB_SESSION_REMOVE, json!({ "id": id.as_str(), "mode": "hide" })),
            Self::Delete(id) => (WEB_SESSION_REMOVE, json!({ "id": id.as_str(), "mode": "delete", "confirm": id.as_str() })),
        }
    }

    pub(crate) const fn target(&self) -> Option<&Id> {
        match self {
            Self::Create => None,
            Self::Open(id) | Self::Hide(id) | Self::Delete(id) => Some(id),
        }
    }

    pub(crate) const fn switches(&self) -> bool {
        matches!(self, Self::Create | Self::Open(_))
    }

    pub(crate) const fn label(&self) -> &'static str {
        match self {
            Self::Create => "세션 만들기",
            Self::Open(_) => "세션 열기",
            Self::Hide(_) => "목록에서 숨기기",
            Self::Delete(_) => "세션 영구 삭제",
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Receipt {
    pub(crate) id: Id,
}

#[derive(Default)]
pub(crate) struct Sessions {
    pub(crate) catalog: Option<Catalog>,
    pub(crate) catalog_generation: u64,
    live_id: Option<Id>,
    pub(crate) list_error: Option<String>,
    pub(crate) list_reading: bool,
    pub(crate) unsupported: bool,
    pub(crate) changing: Option<&'static str>,
    pub(crate) action_notice: Option<String>,
    pub(crate) selected: Option<Id>,
    selected_title: Option<String>,
    pub(crate) archive: Option<Archive>,
    pub(crate) archive_append_from: Option<usize>,
    pub(crate) history_error: Option<String>,
    pub(crate) history_reading: bool,
    /// Changes when the viewed session or its native transcript changes.
    pub(crate) history_generation: u64,
}

impl Sessions {
    pub(crate) fn can_change(&self) -> bool {
        self.catalog.is_some() && self.list_error.is_none() && self.changing.is_none()
            && !self.active_disagrees()
    }

    /// Live Lead identity is an advisory veto, not a replacement for the durable CAS.
    pub(crate) fn observe_live(&mut self, id: Option<&str>) -> bool {
        let id = id.filter(|id| is_omp_session_id(id));
        if self.live_id.as_ref().map(Id::as_str) == id {
            return false;
        }
        self.live_id = id.map(|id| Id(id.to_owned()));
        id.is_some()
    }

    pub(crate) fn active_disagrees(&self) -> bool {
        self.live_id.as_ref().is_some_and(|live| {
            self.catalog.as_ref().and_then(|list| list.active.as_ref()) != Some(live)
        })
    }

    pub(crate) fn selected_is_active(&self) -> bool {
        self.selected.as_ref().is_some_and(|id| {
            self.knows(id) && self.list_error.is_none() && !self.active_disagrees()
                && self.catalog.as_ref().and_then(|list| list.active.as_ref()) == Some(id)
        })
    }

    /// Never use a reserved room as a normal route, including when recovering from a reload.
    pub(crate) fn can_send(&self, room: &str) -> bool {
        self.changing.is_none()
            && (!is_session_room(room) || (self.selected_is_active()
                && self.selected.as_ref().is_some_and(|id| id.is_room(room))))
    }

    pub(crate) fn entry(&self, id: &Id) -> Option<&Entry> {
        self.catalog.as_ref()?.find(id)
    }

    pub(crate) fn knows(&self, id: &Id) -> bool {
        self.entry(id).is_some() || (self.selected.as_ref() == Some(id)
            && self.archive.is_some() && self.history_error.is_none())
    }

    pub(crate) fn title(&self, id: &Id) -> &str {
        self.entry(id).map(Entry::title)
            .or_else(|| self.selected_title.as_deref().filter(|_| self.selected.as_ref() == Some(id)))
            .unwrap_or("OMP 세션")
    }

    pub(crate) fn replace_catalog(&mut self, catalog: Catalog) {
        if self.catalog.as_ref() != Some(&catalog) {
            self.catalog = Some(catalog);
            self.catalog_changed();
        }
    }

    pub(crate) fn catalog_changed(&mut self) {
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        if let Some(entry) = self.selected.as_ref().and_then(|id| self.entry(id)) {
            self.selected_title = Some(entry.title().to_owned());
        }
    }

    pub(crate) fn select(&mut self, id: Option<Id>) {
        if self.selected != id {
            self.selected_title = id.as_ref().and_then(|id| self.entry(id))
                .map(|entry| entry.title().to_owned());
            self.selected = id;
            self.archive = None;
            self.archive_append_from = None;
            self.history_error = None;
            self.history_reading = false;
            self.history_generation = self.history_generation.wrapping_add(1);
        }
    }

    pub(crate) fn set_archive(&mut self, archive: Archive) {
        self.history_error = None;
        if self.archive.as_ref() != Some(&archive) {
            self.archive_append_from = self.archive.as_ref()
                .filter(|previous| archive.messages.starts_with(&previous.messages))
                .map(|previous| previous.messages.len());
            self.history_generation = self.history_generation.wrapping_add(1);
            self.archive = Some(archive);
        }
    }

    /// Apply only an acknowledged write. A subsequent list read reconciles concurrent tabs.
    pub(crate) fn confirm_change(&mut self, change: &Change, id: &Id) {
        let Some(list) = &mut self.catalog else { return };
        match change {
            Change::Create | Change::Open(_) => {
                if list.find(id).is_none() {
                    list.sessions.insert(0, Entry { id: id.clone(), title: String::new(), project: None });
                }
                list.active = Some(id.clone());
            }
            Change::Hide(_) | Change::Delete(_) => {
                list.sessions.retain(|entry| entry.id != *id);
                if list.active.as_ref() == Some(id) {
                    list.active = None;
                }
            }
        }
        self.catalog_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "12345678-1234-1234-abcd-123456789abc";
    const OLDER: &str = "98765432-1234-1234-abcd-123456789abc";

    #[test]
    fn a_saved_session_beyond_the_first_page_needs_history_proof_and_the_active_id() -> Result<(), Box<dyn std::error::Error>> {
        let id = Id::try_from(OLDER.to_owned())?;
        let room = id.room();
        let mut sessions = Sessions::default();
        sessions.replace_catalog(serde_json::from_value(json!({
            "sessions": [{ "id": FIRST, "title": "Recent" }],
            "active": OLDER,
            "next": FIRST,
        }))?);
        sessions.select(Some(id));
        assert!(!sessions.can_send(&room));

        sessions.set_archive(serde_json::from_value(json!({
            "messages": [], "truncated": false,
        }))?);
        assert!(sessions.can_send(&room));

        sessions.replace_catalog(serde_json::from_value(json!({
            "sessions": [{ "id": FIRST, "title": "Recent" }],
            "active": FIRST,
            "next": FIRST,
        }))?);
        assert!(!sessions.can_send(&room));
        assert!(sessions.can_send("omp-design"));
        Ok(())
    }

    #[test]
    fn a_new_live_identity_fences_the_old_room_before_the_catalog_reply() -> Result<(), Box<dyn std::error::Error>> {
        let old = Id::try_from(FIRST.to_owned())?;
        let room = old.room();
        let mut sessions = Sessions::default();
        sessions.replace_catalog(serde_json::from_value(json!({
            "sessions": [{ "id": FIRST, "title": "Old" }, { "id": OLDER, "title": "New" }],
            "active": FIRST,
        }))?);
        sessions.select(Some(old));
        sessions.observe_live(Some(FIRST));
        assert!(sessions.can_send(&room));

        assert!(sessions.observe_live(Some(OLDER)));
        assert!(!sessions.can_send(&room));
        assert!(!sessions.observe_live(Some(OLDER)));
        assert!(sessions.can_send("home"));
        Ok(())
    }

    #[test]
    fn refreshing_native_history_replaces_the_old_page_without_coalescing_repeat_messages() -> Result<(), serde_json::Error> {
        let mut sessions = Sessions::default();
        sessions.set_archive(serde_json::from_value(json!({
            "messages": [{ "role": "user", "text": "run again" }],
            "truncated": false,
        }))?);
        sessions.set_archive(serde_json::from_value(json!({
            "messages": [
                { "role": "user", "text": "run again" },
                { "role": "assistant", "text": "once" },
                { "role": "user", "text": "run again" }
            ],
            "truncated": false,
        }))?);

        let messages: Vec<_> = sessions.archive.iter().flat_map(|a| &a.messages)
            .map(|message| (message.role, message.text.as_str())).collect();
        assert_eq!(messages, [(Role::User, "run again"), (Role::Assistant, "once"), (Role::User, "run again")]);
        Ok(())
    }
}
