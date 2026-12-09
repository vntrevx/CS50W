//! Lead RPC payloads and the browser's view of one Lead session. The conversation itself is the
//! web inbox room's posts; the Lead stream supplies its status and the reply still being written.

use super::{LeadState, Workspace};
use proto::gate::LEAD_STATUS;
use proto::lead::{Phase, SessionKey, SessionState, StatusView};
use serde::Deserialize;
use serde_json::{Value, json};

const fn lead_state(view: &StatusView) -> LeadState {
    match view.phase {
        Phase::Asleep => LeadState::Ready, // Owner input wakes a sleeping Lead.
        Phase::NotStarted | Phase::Stopped => LeadState::Stopped,
        Phase::Held => LeadState::Unavailable,
        Phase::Starting | Phase::Unknown => LeadState::Unknown,
        Phase::Live => match &view.session {
            Some(snapshot) => match (&snapshot.status, snapshot.input_blocked) {
                (SessionState::Error, _) => LeadState::Unavailable,
                (SessionState::Blocked, _) | (_, Some(true)) => LeadState::Blocked,
                (SessionState::Idle, _) => LeadState::Ready,
                (SessionState::Working, _) => LeadState::Working,
                (SessionState::Unknown, _) => LeadState::Unknown,
            },
            None => LeadState::Unknown,
        },
    }
}

/// `lead.events` has no target parameter or response identity. Bracket it with status reads.
pub(super) enum Read {
    Status,
    Events {
        key: SessionKey,
        after: u64,
    },
    Verify {
        key: SessionKey,
        after: u64,
        page: EventPage,
    },
}

impl Read {
    pub(super) fn request(&self) -> (&'static str, Value) {
        match self {
            Self::Status | Self::Verify { .. } => (LEAD_STATUS, json!({})),
            Self::Events { after, .. } => ("lead.events", json!({"after": after})),
        }
    }
}

pub(super) enum FollowItem {
    Legacy(bool),
    Update {
        status: StatusView,
        page: EventPage,
        // Boxed: every stream item, heartbeats included, is sized by this variant.
        draft: Option<Box<Draft>>,
    },
    Heartbeat {
        heartbeat: bool,
    },
}

// Dispatch by JSON token; untagged derive buffers the entire page before trying variants.
impl<'de> Deserialize<'de> for FollowItem {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ItemVisitor;
        impl<'de> serde::de::Visitor<'de> for ItemVisitor {
            type Value = FollowItem;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a Lead status/page, heartbeat, or legacy change flag")
            }
            fn visit_bool<E: serde::de::Error>(self, changed: bool) -> Result<FollowItem, E> {
                Ok(FollowItem::Legacy(changed))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<FollowItem, A::Error> {
                #[derive(Deserialize)]
                struct Fields {
                    status: Option<StatusView>,
                    page: Option<EventPage>,
                    draft: Option<Box<Draft>>,
                    heartbeat: Option<bool>,
                }
                let fields =
                    Fields::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                match (fields.status, fields.page, fields.heartbeat) {
                    (Some(status), Some(page), _) => Ok(FollowItem::Update {
                        status,
                        page,
                        draft: fields.draft,
                    }),
                    (None, None, Some(heartbeat)) => Ok(FollowItem::Heartbeat { heartbeat }),
                    _ => Err(serde::de::Error::custom("incomplete Lead stream item")),
                }
            }
        }
        deserializer.deserialize_any(ItemVisitor)
    }
}

#[derive(Deserialize)]
pub(super) struct EventPage {
    events: Vec<(u64, Event)>,
    missed: bool,
}

/// The assistant message still being written, sent only with a page that reaches the
/// session's last event. Its ID is unique within that session's ring. `message` names the owner
/// post (`web:<room>/<id>`) it answers only when the hub could prove which one it is.
#[derive(Deserialize)]
pub(super) struct Draft {
    id: u64,
    text: String,
    #[serde(default)]
    message: Option<String>,
}

impl Draft {
    /// Whether this draft is proven to answer an owner message shown in the room on screen.
    fn answers_shown(&self, workspace: &Workspace) -> bool {
        let Some((room, id)) = self
            .message
            .as_deref()
            .and_then(|m| m.strip_prefix("web:"))
            .and_then(|m| m.rsplit_once('/'))
        else {
            return false;
        };
        room == workspace.board.room
            && id
                .parse::<i64>()
                .is_ok_and(|id| id > 0 && workspace.messages.has_owner_post(id))
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event {
    Message {
        role: String,
        text: String,
        /// The draft this final message replaces.
        draft_id: Option<u64>,
    },
    TurnEnded { will_continue: bool, awaiting: bool },
    #[serde(other)]
    Other,
}

#[derive(Default)]
pub(super) struct History {
    key: Option<SessionKey>,
    after: u64,
    /// The draft shown as the transcript's preview row.
    preview: Option<u64>,
    /// The draft most recently replaced by its final message; a lagging copy stays hidden.
    settled: Option<u64>,
}

impl History {
    pub(super) fn read(
        &mut self,
        workspace: &mut Workspace,
        read: Read,
        value: Value,
    ) -> Result<Option<Read>, serde_json::Error> {
        let next = match read {
            Read::Status => self
                .status(workspace, serde_json::from_value(value)?)
                .map(|key| Read::Events {
                    key,
                    after: self.after,
                }),
            Read::Events { key, after } => {
                let page: EventPage = serde_json::from_value(value)?;
                (!page.events.is_empty() || page.missed).then_some(Read::Verify {
                    key,
                    after,
                    page,
                })
            }
            Read::Verify { key, after, page } => {
                let view: StatusView = serde_json::from_value(value)?;
                let last = view
                    .session
                    .as_ref()
                    .and_then(|snapshot| snapshot.last_event);
                let same_ring = !matches!(view.phase, Phase::Asleep)
                    && view.session.as_ref().is_some_and(|snapshot| {
                        snapshot.key == key
                            && snapshot.last_event.is_none_or(|last| {
                                last >= after
                                    && page.events.iter().all(|(number, _)| *number <= last)
                            })
                    });
                self.status(workspace, view);
                if same_ring {
                    let previous = self.after;
                    self.append(workspace, page);
                    (self.after > previous && last.is_none_or(|last| self.after < last)).then_some(
                        Read::Events {
                            key,
                            after: self.after,
                        },
                    )
                } else {
                    None
                }
            }
        };
        workspace.update_notice();
        Ok(next)
    }

    /// Apply the sampled state and report whether this page advanced through a final turn end.
    pub(super) fn follow(
        &mut self,
        workspace: &mut Workspace,
        status: StatusView,
        page: EventPage,
        draft: Option<Box<Draft>>,
    ) -> Result<bool, &'static str> {
        if !page.events.is_empty()
            && (matches!(status.phase, Phase::Asleep)
                || !status
                    .session
                    .as_ref()
                    .and_then(|session| session.last_event)
                    .is_some_and(|last| page.events.iter().all(|(number, _)| *number <= last)))
        {
            return Err("Lead 이벤트에 일치하는 세션 정보가 없어요.");
        }
        let last = match &status.session {
            Some(session) if !matches!(status.phase, Phase::Asleep) => Some(session.last_event),
            _ => None,
        };
        let reached = page.events.last().map(|(number, _)| *number);
        self.status(workspace, status);
        let turn_ended = self.append(workspace, page);
        // The hub sends a draft only with a page reaching the session's last event, where its
        // absence ends the preview. A catch-up page leaves the preview to the page that does.
        if let Some(last) = last
            && last.is_none_or(|last| reached.unwrap_or(self.after) >= last)
        {
            self.preview(workspace, draft.map(|draft| *draft));
        }
        workspace.update_notice();
        Ok(turn_ended)
    }

    /// Remove the preview once no current page can carry it.
    pub(super) fn end_preview(&mut self, workspace: &mut Workspace) {
        if self.preview.take().is_some() {
            workspace.messages.discard();
        }
    }

    fn preview(&mut self, workspace: &mut Workspace, draft: Option<Draft>) {
        match draft {
            // Only a draft proven to answer an owner message of the shown room streams here; a
            // lagging copy of a settled draft is not shown again. Without proof the room's
            // answer post is the reply the page shows.
            Some(draft)
                if self.settled != Some(draft.id)
                    && !draft.text.trim().is_empty()
                    && draft.answers_shown(workspace) =>
            {
                self.preview = Some(draft.id);
                workspace.messages.preview(&draft.text);
                workspace.messages.scroll_after_update();
            }
            _ => self.end_preview(workspace),
        }
    }

    fn status(&mut self, workspace: &mut Workspace, view: StatusView) -> Option<SessionKey> {
        workspace.lead = lead_state(&view);
        workspace.lead_session = view.session.as_ref().filter(|_| matches!(view.phase, Phase::Live)).map(|s| s.key.clone());
        workspace.read_notice = view.notice;
        workspace.model = None;
        workspace
            .messages
            .set_idle(!matches!(workspace.lead, LeadState::Working));
        let snapshot = match view.session {
            Some(snapshot) if !matches!(view.phase, Phase::Asleep) => snapshot,
            // No running session is writing a message.
            _ => {
                self.end_preview(workspace);
                return None;
            }
        };
        workspace.model = snapshot.model;
        if self.key.as_ref() != Some(&snapshot.key)
            || snapshot.last_event.is_some_and(|last| last < self.after)
        {
            // A new ring numbers its events and drafts afresh.
            self.after = 0;
            self.end_preview(workspace);
            self.settled = None;
        }
        self.key = Some(snapshot.key.clone());
        (snapshot.last_event != Some(self.after)).then_some(snapshot.key)
    }

    /// Reads the events past the cursor. Final messages only settle the preview: the room's
    /// answer post, not the event, is the message the history keeps.
    fn append(&mut self, workspace: &mut Workspace, page: EventPage) -> bool {
        let mut turn_ended = false;
        for (number, event) in page.events {
            if number <= self.after {
                continue;
            }
            self.after = number;
            turn_ended |= matches!(&event, Event::TurnEnded { will_continue: false, .. }
                | Event::TurnEnded { awaiting: true, .. });
            if let Event::Message {
                role,
                text,
                draft_id,
            } = event
                && role == "assistant"
            {
                let settles = self.preview.take_if(|id| draft_id == Some(*id)).is_some();
                self.settled = draft_id.or(self.settled);
                match (settles, text.trim().is_empty()) {
                    (true, false) => workspace.messages.settle(&text),
                    // A message ending without text leaves nothing behind its preview.
                    (true, true) => workspace.messages.discard(),
                    (false, _) => {}
                }
            }
        }
        turn_ended
    }
}

#[cfg(test)]
#[path = "chat_tests.rs"]
mod tests;
