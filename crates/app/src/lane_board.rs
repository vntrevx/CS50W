//! Browser lane state. The hub owns both available actions and their revision preconditions.

#[path = "lane_board_pages.rs"]
mod pages;
#[path = "lane_board_reply.rs"]
mod reply;
#[path = "lane_board_wire.rs"]
mod wire;
#[cfg(test)]
#[path = "lane_board_tests.rs"]
mod tests;
pub(crate) use wire::{Action, Category, Detail, Identity, Kind, Open, Snapshot, State, Summary, Target};
use pages::Pages;

use crate::ops;
use proto::ErrorBody;
use serde_json::Value;

pub(crate) enum LaneIntent {
    Refresh,
    Category(Category),
    Previous,
    Next,
    Select(Identity),
    Open(Box<Open>),
    Apply { target: Target, action: Action, note: Option<String> },
}

pub(crate) enum LaneRequest {
    List { category: Category, after: Option<String> },
    Detail(Identity),
    Promoted(Identity),
    Open(Box<Open>),
    Apply { target: Target, action: Action, note: Option<String> },
}

impl LaneRequest {
    pub(crate) const fn writes(&self) -> bool {
        matches!(self, Self::Open(_) | Self::Apply { .. })
    }
}

#[derive(Default)]
pub(crate) struct LaneBoard {
    pub(crate) snapshot: Option<Snapshot>,
    pub(crate) detail: Option<Detail>,
    pub(crate) selected: Option<Identity>,
    pub(crate) pages: Pages,
    binding: Option<(String, String)>,
    pub(crate) status: Option<String>,
    pub(crate) outcome: Option<String>,
    pub(crate) opened_thread: Option<String>,
    pub(crate) open_version: u64,
    pub(crate) open_rejected: u64,
    pub(crate) list_version: u64,
    pub(crate) detail_version: u64,
    pub(crate) writing: bool,
    pub(crate) loaded: bool,
    pub(crate) fresh: bool,
}

impl LaneBoard {
    pub(crate) fn start(&mut self, intent: LaneIntent, room: &str) -> Option<LaneRequest> {
        let request = match intent {
            LaneIntent::Refresh => {
                self.status = Some("작업 목록을 읽는 중이에요.".into());
                self.pages.first()
            }
            LaneIntent::Category(category) => {
                self.pages.category = category;
                let request = self.pages.first();
                self.change_page();
                request
            }
            LaneIntent::Next => {
                let next = self.snapshot.as_ref()?.next.clone()?;
                let request = self.pages.next(next);
                self.change_page();
                request
            }
            LaneIntent::Previous => {
                let request = self.pages.back()?;
                self.change_page();
                request
            }
            LaneIntent::Select(id) => {
                let row = self.snapshot.as_ref()?.find(&id)?;
                self.binding = row.target.source.clone().zip(row.target.thread.clone());
                if self.selected.as_ref() != Some(&id) {
                    self.selected = Some(id.clone());
                    self.list_version = self.list_version.wrapping_add(1);
                    self.replace_detail(None);
                }
                self.status = Some("작업 상세를 읽는 중이에요.".into());
                self.fresh = false;
                LaneRequest::Detail(id)
            }
            LaneIntent::Open(open) => {
                if open.source.room != room {
                    self.status = Some("원래 요청이 있는 대화방에서 다시 열어 주세요.".into());
                    return None;
                }
                self.opened_thread = None;
                LaneRequest::Open(open)
            }
            LaneIntent::Apply { target, action, note } => {
                let detail = self.detail.as_ref()?;
                if !self.fresh || detail.lane.target != target || !detail.lane.actions.contains(&action) {
                    self.status = Some("작업 상태가 바뀌었어요. 최신 상세를 확인해 주세요.".into());
                    return None;
                }
                LaneRequest::Apply { target, action, note }
            }
        };
        if request.writes() {
            self.writing = true;
            self.outcome = None;
            self.status = Some("작업을 요청했어요. 허브 응답을 기다리는 중이에요.".into());
        }
        Some(request)
    }

    pub(crate) fn reply(&mut self, request: &LaneRequest, result: Result<Value, ErrorBody>) -> Option<LaneRequest> {
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                self.writing = false;
                if request.writes() {
                    if matches!(error.code.as_str(), "gate" | "internal") {
                        return self.expire(request);
                    }
                    if matches!(request, LaneRequest::Open(_)) && error.code != "busy" {
                        self.open_rejected = self.open_rejected.wrapping_add(1);
                    }
                    self.fresh = false;
                    self.status = None;
                    self.outcome = Some(format!("작업 요청에 대한 허브 응답: {}", ops::error_text(&error)));
                    return Some(self.pages.request());
                }
                if error.code == "not_found"
                    && let LaneRequest::Detail(id) = request
                    && id.kind == Kind::Queued && self.binding.is_some()
                {
                    return Some(LaneRequest::Promoted(Identity { kind: Kind::Lane, key: id.key.clone() }));
                }
                self.read_failed(ops::error_text(&error));
                return None;
            }
        };
        self.writing = false;
        self.status = None;
        match self.accept(request, value) {
            Ok(next) => next,
            Err(_) if request.writes() => self.expire(request),
            Err(_) => {
                self.read_failed("응답 형식이 맞지 않아요.".into());
                None
            }
        }
    }


    pub(crate) fn expire(&mut self, request: &LaneRequest) -> Option<LaneRequest> {
        self.writing = false;
        if request.writes() {
            self.fresh = false;
            self.status = None;
            if matches!(request, LaneRequest::Open(_)) {
                self.loaded = false;
            }
            self.outcome = Some("요청이 처리됐는지 확인할 수 없어요. 다시 요청하기 전에 작업 상태를 확인해 주세요.".into());
            Some(self.pages.request())
        } else {
            self.read_failed("조회 시간이 초과됐어요.".into());
            None
        }
    }

    pub(crate) fn disconnect(&mut self) {
        self.writing = false;
        self.loaded = false;
        self.fresh = false;
        self.status = None;
        drop(self.pages.first());
    }

    fn change_page(&mut self) {
        self.snapshot = None;
        self.loaded = false;
        self.fresh = false;
        self.selected = None;
        self.binding = None;
        self.list_version = self.list_version.wrapping_add(1);
        self.replace_detail(None);
        self.status = Some("작업 목록을 읽는 중이에요.".into());
    }

    fn replace_detail(&mut self, value: Option<Detail>) {
        if self.detail != value {
            self.detail = value;
            self.detail_version = self.detail_version.wrapping_add(1);
        }
    }

    fn read_failed(&mut self, detail: String) {
        self.fresh = false;
        self.status = Some(format!("Lane 정보를 확인하지 못했어요: {detail}"));
    }
}

pub(crate) fn thread_room(thread: &str) -> Option<&str> {
    thread.strip_prefix("web:").filter(|room| ops::valid_room(room))
}

