//! The lane board uses the established owner socket, with at most one correlated lane call.

use super::{End, Flight, FollowItem, Link, Session, ended};
use crate::lane_board::{LaneIntent, LaneRequest};
use futures_util::SinkExt;
use gloo_net::websocket::Message;
use gloo_timers::future::TimeoutFuture;
use proto::{ErrorBody, Reply, web};
use serde_json::{Value, json};

impl LaneRequest {
    fn checked(&self) -> Result<(&'static str, Value), web::Refusal> {
        let (method, params) = match self {
            Self::List { category, after } => {
                let mut params = json!({ "kind": category });
                if let Some(after) = after {
                    params["after"] = json!(after);
                }
                (web::WEB_LANES, params)
            }
            Self::Detail(id) | Self::Promoted(id) => (web::WEB_LANE_DETAIL, json!(id)),
            Self::Open(open) => {
                let mut params = json!({
                    "room": open.source.room,
                    "post": open.source.id,
                    "request_id": open.request_id,
                    "key": open.key,
                    "title": open.title,
                    "task": open.task,
                    "done": { "kind": "file", "path": open.path }
                });
                if let Some(repo) = &open.repo {
                    params["repo"] = json!(repo);
                }
                if let Some(worker) = &open.worker {
                    params["worker"] = json!(worker);
                }
                (web::WEB_LANE_OPEN, params)
            }
            Self::Apply { target, action, note } => {
                let mut params = json!({ "target": target, "action": action });
                if let Some(note) = note {
                    params["note"] = json!(note);
                }
                (web::WEB_LANE_ACTION, params)
            }
        };
        web::admit(method, &params)?;
        Ok((method, params))
    }
}

impl Session {
    pub(super) async fn lane_intent(&mut self, link: &mut Link<'_>, intent: LaneIntent) -> Result<(), End> {
        if self.lane.is_some() {
            if !matches!(intent, LaneIntent::Refresh) {
                link.workspace.lanes.status = Some("이전 요청이 끝난 뒤 다시 시도해 주세요.".into());
                link.render();
            }
            return Ok(());
        }
        let workspace = &mut link.workspace;
        let request = workspace.lanes.start(intent, &workspace.board.room);
        self.issue_lane(link, request).await
    }

    pub(super) async fn refresh_lanes(&mut self, link: &mut Link<'_>) -> Result<(), End> {
        let request = (self.lane.is_none() && link.view.lanes_visible())
            .then(|| link.workspace.lanes.pages.request());
        if request.is_some() {
            self.issue_lane(link, request).await?;
        }
        Ok(())
    }

    pub(super) async fn receive_lane(
        &mut self, link: &mut Link<'_>, request: LaneRequest, reply: Reply<FollowItem>,
    ) -> Result<(), End> {
        let board = &mut link.workspace.lanes;
        let next = match reply {
            Reply::Ok(value) => board.reply(&request, Ok(value)),
            Reply::Err(error) => board.reply(&request, Err(error)),
            Reply::Item(_) => board.expire(&request),
        };
        self.issue_lane(link, next).await
    }

    pub(super) async fn lane_timeout(&mut self, link: &mut Link<'_>) -> Result<(), End> {
        if let Some(flight) = self.lane.take() {
            let next = link.workspace.lanes.expire(&flight.value);
            self.issue_lane(link, next).await?;
        }
        Ok(())
    }

    async fn issue_lane(&mut self, link: &mut Link<'_>, request: Option<LaneRequest>) -> Result<(), End> {
        link.render();
        let Some(request) = request else { return Ok(()) };
        let (method, params) = match request.checked() {
            Ok(call) => call,
            Err(error) => {
                // The browser rejected these fields; no write was sent.
                let board = &mut link.workspace.lanes;
                drop(board.reply(&request, Err(ErrorBody { code: error.code.into(), message: error.message })));
                board.status = None;
                link.render();
                return Ok(());
            }
        };
        let (id, line) = self.line(method, params).map_err(End::Closed)?;
        let deadline = if request.writes() { 35_000 } else { 10_000 };
        self.lane = Some(Flight { id, value: request, timer: TimeoutFuture::new(deadline) });
        self.socket.send(Message::Text(line)).await.map_err(ended)
    }
}
