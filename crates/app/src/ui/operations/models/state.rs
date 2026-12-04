use crate::link::{Connection, Workspace};
use crate::ops::{Call, Models};
use proto::lead::SessionKey;

#[cfg(test)]
mod tests;

const STALE: &str = "선택한 대상이나 세션이 바뀌었어요. 모델 목록을 다시 읽어 주세요.";
const NO_MODEL: &str = "OMP가 현재 모델을 보고하지 않았어요. 모델을 확인한 뒤 목록을 새로고침해 주세요.";

#[derive(Clone, PartialEq, Eq)]
pub(super) struct LaneChoice {
    pub(super) key: String,
    pub(super) label: String,
    pub(super) session_id: Option<String>,
    pub(super) revision: Option<String>,
}

pub(super) struct Offer {
    pub(super) models: Models,
    lane_revision: Option<String>,
}

#[derive(Default)]
pub(super) enum Stage {
    #[default]
    Unread,
    Pending { call: Call, after: u64 },
    Ready(Offer),
    Review { offer: Offer, call: Call },
}

#[derive(Default)]
pub(super) struct ModelView {
    pub(super) connected: bool,
    pub(super) lanes: Vec<LaneChoice>,
    pub(super) lane: Option<String>,
    pub(super) stage: Stage,
    pub(super) notice: Option<(bool, String)>,
    generation: u64,
    seen_lanes: Option<u64>,
    lead: Option<SessionKey>,
}

impl ModelView {
    pub(super) fn sync(&mut self, workspace: &Workspace) {
        let board = &workspace.board;
        self.connected = workspace.connection == Connection::Connected;
        if self.lead != workspace.lead_session {
            self.lead.clone_from(&workspace.lead_session);
        }
        if self.seen_lanes.replace(board.changed.lanes) != Some(board.changed.lanes) {
            self.lanes = board
                .lanes
                .iter()
                .flatten()
                .filter(|lane| lane.live && lane.state == "running")
                .map(|lane| LaneChoice {
                    label: if lane.title.is_empty() {
                        format!("Lane · {}", lane.key)
                    } else {
                        format!("Lane · {} ({})", lane.title, lane.key)
                    },
                    key: lane.key.clone(),
                    session_id: lane.session_id.clone(),
                    revision: lane.revision.clone(),
                })
                .collect();
        }
        self.generation = board.changed.models;
        let stage = std::mem::take(&mut self.stage);
        if !self.connected {
            if matches!(stage, Stage::Pending { call: Call::SetModel { .. }, .. }) {
                self.error("모델 변경 중에 연결이 끊겼어요. 다시 연결한 뒤 모델 목록에서 결과를 확인하세요.");
            }
            return;
        }
        if let Stage::Ready(offer) | Stage::Review { offer, .. } = &stage
            && (!self.matches_live(offer)
                || board.models.as_ref().is_none_or(|(lane, models)| {
                    lane != &self.lane || models != &offer.models
                }))
        {
            self.error(STALE);
            return;
        }
        self.stage = match stage {
            Stage::Pending { call, after } if after != self.generation => {
                match &board.model_reply {
                    Some((completed, result)) if *completed == call => {
                        self.settled(&call, result, workspace)
                    }
                    _ => {
                        self.error(STALE);
                        Stage::Unread
                    }
                }
            }
            other => other,
        };
    }

    fn settled(
        &mut self,
        call: &Call,
        result: &Result<Option<String>, String>,
        workspace: &Workspace,
    ) -> Stage {
        if let Err(message) = result {
            self.error(message.clone());
            return Stage::Unread;
        }
        if let Call::SetModel { handle, session_id, .. } = call {
            self.notice = Some(match result {
                Ok(Some(model)) if !model.is_empty() => {
                    let readback = format!("변경 확인됨: {model} · 세션 {session_id} ({handle}).");
                    if self.binding_matches(handle, session_id) {
                        (false, readback)
                    } else {
                        (true, format!("{readback} 현재 대상은 바뀌었어요. 목록을 다시 읽어 주세요."))
                    }
                }
                _ => (true, "변경 후 모델을 확인하지 못했어요. 모델 목록을 읽어 주세요.".into()),
            });
            return Stage::Unread;
        }
        let Some((lane, models)) = &workspace.board.models else {
            self.error("모델 목록을 확인하지 못했어요.");
            return Stage::Unread;
        };
        let offer = Offer {
            models: models.clone(),
            lane_revision: self.selected_lane().and_then(|item| item.revision.clone()),
        };
        if lane != &self.lane || !self.matches_live(&offer) {
            self.error(STALE);
            return Stage::Unread;
        }
        if models.current.as_deref().is_none_or(str::is_empty) {
            self.error(NO_MODEL);
            return Stage::Unread;
        }
        Stage::Ready(offer)
    }

    fn matches_live(&self, offer: &Offer) -> bool {
        let models = &offer.models;
        self.binding_matches(&models.handle, &models.session_id)
            && self.selected_lane().is_none_or(|lane| lane.revision == offer.lane_revision)
    }

    fn binding_matches(&self, handle: &str, session_id: &str) -> bool {
        !handle.is_empty() && !session_id.is_empty() && match &self.lane {
            Some(_) => self.selected_lane().is_some_and(|lane| {
                lane.session_id.as_deref() == Some(session_id)
            }),
            None => self.lead.as_ref().is_some_and(|lead| {
                lead.handle == handle && lead.session_id.as_deref() == Some(session_id)
            }),
        }
    }

    pub(super) fn review(&mut self, selector: String) -> bool {
        let Stage::Ready(offer) = &self.stage else { return false };
        if !self.connected || !self.matches_live(offer) {
            return false;
        }
        if !exact_selector(&selector) {
            self.error("공백이나 별칭 없이 정확한 provider/model[:effort]를 입력해 주세요.");
            return false;
        }
        let call = Call::SetModel {
            lane: self.lane.clone(),
            handle: offer.models.handle.clone(),
            session_id: offer.models.session_id.clone(),
            selector,
        };
        if let Err(message) = call.checked() {
            self.error(message);
            return false;
        }
        if let Stage::Ready(offer) = std::mem::take(&mut self.stage) {
            self.stage = Stage::Review { offer, call };
        }
        self.notice = None;
        true
    }

    pub(super) fn confirmed_call(&self, selector: &str) -> Option<Call> {
        let Stage::Review { offer, call } = &self.stage else { return None };
        if self.connected
            && self.matches_live(offer)
            && matches!(call, Call::SetModel { selector: chosen, .. } if chosen == selector)
        {
            Some(call.clone())
        } else {
            None
        }
    }

    pub(super) fn selected_lane(&self) -> Option<&LaneChoice> {
        let key = self.lane.as_deref()?;
        self.lanes.iter().find(|lane| lane.key == key)
    }

    pub(super) fn pending(&self) -> bool {
        matches!(self.stage, Stage::Pending { .. })
    }

    pub(super) fn sent(&mut self, call: Call) {
        self.stage = Stage::Pending { call, after: self.generation };
        self.notice = None;
    }

    pub(super) fn cancel(&mut self) {
        self.stage = match std::mem::take(&mut self.stage) {
            Stage::Review { offer, .. } => Stage::Ready(offer),
            stage => stage,
        };
    }

    pub(super) fn error(&mut self, message: impl Into<String>) {
        self.notice = Some((true, message.into()));
    }
}

fn exact_selector(value: &str) -> bool {
    value.split_once('/').is_some_and(|(provider, id)| !provider.is_empty() && !id.is_empty())
        && !value.starts_with('@')
        && !value.ends_with('/')
        && !value.contains(['*', ',', '?', '['])
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}
