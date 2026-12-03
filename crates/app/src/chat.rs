//! Lead RPC payloads and the browser's view of one Lead session.

use super::{ChatMessage, LeadState, Role, Workspace};
use proto::gate::LEAD_STATUS;
use proto::lead::{Phase, SessionKey, SessionState, StatusView};
use serde::Deserialize;
use serde_json::{Value, json};

const fn lead_state(view: &StatusView) -> LeadState {
    match view.phase {
        Phase::Asleep => LeadState::Ready, // Owner input wakes a sleeping Lead.
        Phase::NotStarted | Phase::Stopped | Phase::Held => LeadState::Unavailable,
        Phase::Starting | Phase::Unknown => LeadState::Unknown,
        Phase::Live => match &view.session {
            Some(snapshot) => match (&snapshot.status, snapshot.input_blocked) {
                (SessionState::Blocked | SessionState::Error, _) | (_, Some(true)) => {
                    LeadState::Unavailable
                }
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

#[derive(Deserialize)]
pub(super) struct EventPage {
    events: Vec<(u64, Event)>,
    missed: bool,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event {
    Message {
        role: String,
        text: String,
        truncated: bool,
    },
    #[serde(other)]
    Other,
}

#[derive(Default)]
pub(super) struct History {
    key: Option<SessionKey>,
    conversation: Option<String>,
    after: u64,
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

    fn status(&mut self, workspace: &mut Workspace, view: StatusView) -> Option<SessionKey> {
        workspace.lead = lead_state(&view);
        workspace.read_notice = view.notice;
        workspace.model = None;
        if matches!(view.phase, Phase::Asleep) {
            return None;
        }
        let snapshot = view.session?;
        workspace.model = snapshot.model;
        if let Some(id) = &snapshot.key.session_id
            && self.conversation.as_ref() != Some(id)
        {
            if self.conversation.is_some() {
                workspace.messages.clear();
                workspace.history_missed = false;
                workspace.history_truncated = false;
            }
            self.conversation = Some(id.clone());
        }
        if self.key.as_ref() != Some(&snapshot.key)
            || snapshot.last_event.is_some_and(|last| last < self.after)
        {
            self.after = 0;
        }
        self.key = Some(snapshot.key.clone());
        (snapshot.last_event != Some(self.after)).then_some(snapshot.key)
    }

    fn append(&mut self, workspace: &mut Workspace, page: EventPage) {
        workspace.history_missed |= page.missed;
        for (number, event) in page.events {
            if number <= self.after {
                continue;
            }
            self.after = number;
            if let Event::Message {
                role,
                text,
                truncated,
            } = event
            {
                // OMP can write user text to its session file without emitting an event.
                // This browser's own acknowledged requests come from receipts.
                if role == "assistant" && !text.trim().is_empty() {
                    workspace.history_truncated |= truncated;
                    workspace.messages.push(ChatMessage {
                        role: Role::Assistant,
                        text,
                    });
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "chat_tests.rs"]
mod tests;
