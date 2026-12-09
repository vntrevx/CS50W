//! Stable DOM nodes for the workspace; transport and transcript state stay in Rust.

use crate::link::{Connection, LeadState, Workspace};
use crate::ops::Draft;
use std::cell::RefCell;
use std::rc::Rc;
use web_sys::wasm_bindgen::{JsCast, JsValue, UnwrapThrowExt};
use web_sys::{Document, Element, HtmlButtonElement, HtmlElement, HtmlInputElement};

mod approvals;
mod calls;
mod composer;
mod events;
mod lanes;
mod operations;
mod recovery;
mod sessions;

pub(crate) struct View {
    rooms: HtmlElement,
    room_form: HtmlElement,
    room_name: HtmlInputElement,
    room_title: HtmlElement,
    sessions: sessions::SessionView,
    older: HtmlButtonElement,
    pub(crate) transcript: Element,
    root: HtmlElement,
    tools: HtmlElement,
    connection: HtmlElement,
    reconnect: HtmlButtonElement,
    forget: HtmlButtonElement,
    approvals: approvals::ApprovalsView,
    recovery: recovery::Recovery,
    lanes: lanes::LaneUi,
    ops: operations::Operations,
    calls: Rc<calls::CallUi>,
    empty: HtmlElement,
    pair: HtmlElement,
    first_run: HtmlElement,
    token: HtmlInputElement,
    pair_button: HtmlButtonElement,
    footer: HtmlElement,
    footer_content: HtmlElement,
    composer: Rc<composer::Composer>,
    help: HtmlElement,
    hint: HtmlElement,
    model: HtmlElement,
    notice: HtmlElement,
    state: RefCell<State>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Status {
    connection: Connection,
    paired: bool,
    local: bool,
    lead: LeadState,
    sending: bool,
}

impl Status {
    const fn can_send(self) -> bool {
        matches!(self.connection, Connection::Connected)
            && matches!(self.lead, LeadState::Ready | LeadState::Working)
            && !self.sending
    }

    const fn can_pair(self) -> bool {
        self.shows_pair() && !matches!(self.connection, Connection::Connecting)
    }

    /// A code is offered only after the gate's 404; a local or unanswered gate never asks for one.
    const fn shows_pair(self) -> bool {
        !self.paired
            && !self.local
            && matches!(
                self.connection,
                Connection::Unpaired | Connection::Connecting
            )
    }

    const fn shows_forget(self) -> bool {
        self.paired && !self.local
    }

    const fn shows_reconnect(self) -> bool {
        matches!(self.connection, Connection::Offline)
    }

    const fn notice_at(self) -> NoticeAt {
        if self.paired {
            NoticeAt::Footer
        } else if self.shows_pair() {
            NoticeAt::Pair
        } else {
            NoticeAt::Empty
        }
    }

    const fn hint(self) -> &'static str {
        match (self.connection, self.lead, self.sending) {
            (
                Connection::Checking
                | Connection::Unpaired
                | Connection::Connecting
                | Connection::Offline,
                _,
                _,
            ) => "연결되면 요청을 보낼 수 있어요.",
            (Connection::Connected, _, true) => "허브에 요청을 전송하고 있어요.",
            (Connection::Connected, LeadState::Unknown, false) => "Lead 상태를 확인하고 있어요.",
            (Connection::Connected, LeadState::Stopped, false) => {
                "설정된 Lead는 운영 화면에서 시작할 수 있어요. 설정 여부는 허브 컴퓨터에서 cataly doctor로 확인하세요."
            }
            (Connection::Connected, LeadState::Blocked, false) => {
                "Lead가 권한 확인이나 입력을 기다리고 있어요. 권한 승인함이나 실행 중인 세션을 확인해 주세요."
            }
            (Connection::Connected, LeadState::Unavailable, false) => {
                "Lead가 지금은 요청을 받을 수 없어요. 실행 중인 세션을 확인해 주세요."
            }
            (Connection::Connected, LeadState::Working, false) => {
                "Lead가 작업 중입니다. 새 요청은 허브에서 대기할 수 있어요."
            }
            (Connection::Connected, LeadState::Ready, false) => {
                "요청은 내 컴퓨터의 Cataly 허브로 전송됩니다."
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NoticeAt {
    Footer,
    Pair,
    Empty,
}

#[derive(Default)]
struct State {
    status: Option<Status>,
    model: Option<String>,
    notice: Option<String>,
    hint: Option<&'static str>,
    /// The room list and title last drawn: generation of the board's rooms and view.
    drawn: Option<(u64, u64)>,
    older: Option<bool>,
}

impl View {
    pub(crate) fn new(document: &Document) -> Result<Self, JsValue> {
        let view = Self {
            rooms: node(document, "rooms")?,
            room_form: node(document, "room-new")?,
            room_name: node(document, "room-name")?,
            room_title: node(document, "room-title")?,
            sessions: sessions::SessionView::new(document)?,
            older: node(document, "older")?,
            transcript: node(document, "transcript")?,
            root: node(document, "workspace")?,
            tools: node(document, "topbar-tools")?,
            connection: node(document, "connection")?,
            reconnect: node(document, "reconnect")?,
            forget: node(document, "forget")?,
            approvals: approvals::ApprovalsView::new(document)?,
            recovery: recovery::Recovery::new(document)?,
            lanes: lanes::LaneUi::new(document)?,
            ops: operations::Operations::new(document)?,
            calls: Rc::new(calls::CallUi::new(document)?),
            empty: node(document, "empty")?,
            first_run: node(document, "first-run")?,
            pair: node(document, "pair")?,
            token: node(document, "token")?,
            pair_button: node(document, "pair-submit")?,
            footer: node(document, "footer")?,
            footer_content: node(document, "footer-content")?,
            composer: Rc::new(composer::Composer::new(document)?),
            help: node(document, "send-help")?,
            hint: node(document, "hint")?,
            model: node(document, "model")?,
            notice: node(document, "notice")?,
            state: RefCell::new(State::default()),
        };
        // Detached inactive controls retain their handlers but are not present to users or selectors.
        for node in [
            &*view.reconnect,
            &*view.forget,
            &view.pair,
            &view.footer,
            &view.notice,
        ] {
            node.remove();
            node.set_hidden(false);
        }
        view.model.remove();
        Ok(view)
    }

    pub(crate) fn render(&self, workspace: &Workspace) {
        self.approvals.render(workspace);
        self.recovery.render(workspace);
        self.lanes.render(workspace);
        self.ops.render(workspace);
        self.sessions.render(workspace, &self.room_title);
        self.calls.connection(workspace.paired, workspace.connection);
        let mut state = self.state.borrow_mut();
        let status = Status {
            connection: workspace.connection,
            paired: workspace.paired,
            local: workspace.local,
            lead: workspace.lead,
            sending: workspace.sending,
        };
        let prev = state.status;
        if prev.is_none_or(|prev| {
            (prev.connection, prev.paired, prev.local)
                != (status.connection, status.paired, status.local)
        }) {
            self.render_connection(prev, status);
        }
        self.composer.render(
            &workspace.board.room,
            status.can_send() && workspace.sessions.can_send(&workspace.board.room),
            (workspace.submitted, workspace.finished),
        );
        if prev != Some(status) {
            self.first_run.set_hidden(status.connection != Connection::Connected
                || !matches!(status.lead, LeadState::Stopped | LeadState::Unavailable));
        }
        let preview = workspace.sessions.selected.is_some() && !workspace.sessions.selected_is_active();
        let hint = if status.connection == Connection::Connected && workspace.sessions.changing.is_some() {
            "세션 요청이 끝난 뒤 메시지를 보낼 수 있어요."
        } else if status.connection == Connection::Connected && preview {
            "이 OMP 세션에 메시지를 보내려면 먼저 세션을 열어 주세요."
        } else {
            status.hint()
        };
        if state.hint != Some(hint) {
            self.hint.set_text_content(Some(hint));
            state.hint = Some(hint);
        }
        state.status = Some(status);
        let model = if preview { None } else { workspace.model.as_ref() };
        if state.model.as_ref() != model {
            match model {
                Some(model) => {
                    self.model.set_text_content(Some(&format!("모델: {model}")));
                    if state.model.is_none() {
                        append(&self.help, &self.model);
                    }
                }
                None => {
                    self.model.remove();
                    self.model.set_text_content(None);
                }
            }
            state.model = model.cloned();
        }
        let notice_moved = prev.is_none_or(|prev| prev.notice_at() != status.notice_at());
        if notice_moved || state.notice != workspace.notice {
            match &workspace.notice {
                Some(notice) => {
                    let parent = match status.notice_at() {
                        NoticeAt::Footer => &self.footer_content,
                        NoticeAt::Pair => &self.pair,
                        NoticeAt::Empty => &self.empty,
                    };
                    self.notice.set_text_content(Some(notice));
                    if notice_moved || state.notice.is_none() {
                        append(parent, &self.notice);
                    }
                }
                None => {
                    self.notice.remove();
                    self.notice.set_text_content(None);
                }
            }
            state.notice.clone_from(&workspace.notice);
        }
        let board = &workspace.board;
        let drawn = (board.changed.rooms, board.changed.view);
        if state.drawn != Some(drawn) {
            self.render_rooms(workspace);
            state.drawn = Some(drawn);
        }
        let older = board.older.is_some();
        if state.older != Some(older) {
            self.older.set_hidden(!older);
            state.older = Some(older);
        }
    }

    pub(crate) fn approvals_visible(&self) -> bool {
        self.approvals.visible()
    }

    pub(crate) fn restore_draft(&self, draft: &Draft) {
        self.composer.restore(draft);
    }

    pub(crate) fn confirm_draft(&self, draft: &Draft) {
        self.composer.confirm(draft);
    }

    /// One button per room the hub lists, plus the shown room when it has no post yet. The
    /// shown room is marked with `aria-current`.
    fn render_rooms(&self, workspace: &Workspace) {
        let board = &workspace.board;
        let actual = workspace.sessions.selected.is_some();
        if !actual {
            let title = board
                .room_entry(&board.room)
                .and_then(|r| r.title.clone())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| room_label(&board.room));
            self.room_title.set_text_content(Some(&title));
        }
        let Some(document) = self.rooms.owner_document() else {
            return;
        };
        self.rooms.set_text_content(None);
        let mut listed: Vec<(&str, String, u32)> = board
            .rooms
            .iter()
            .filter(|r| !crate::sessions::is_session_room(&r.room))
            .filter(|r| !r.archived || r.room == board.room)
            .map(|r| {
                let label = r
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| room_label(&r.room));
                (r.room.as_str(), label, r.unread)
            })
            .collect();
        let room = if actual { crate::ops::HOME } else { board.room.as_str() };
        if !listed.iter().any(|(listed, ..)| *listed == room) {
            listed.insert(0, (room, room_label(room), 0));
        }
        for (room, label, unread) in listed {
            let Ok(item) = document.create_element("li") else {
                return;
            };
            let Ok(button) = document.create_element("button") else {
                return;
            };
            button.set_class_name("room");
            drop(button.set_attribute("type", "button"));
            drop(button.set_attribute("data-room", room));
            if room == board.room {
                drop(button.set_attribute("aria-current", "true"));
            }
            let text = if unread > 0 && room != board.room {
                format!("{label} ({unread})")
            } else {
                label
            };
            button.set_text_content(Some(&text));
            drop(item.append_child(&button));
            drop(self.rooms.append_child(&item));
        }
    }

    fn render_connection(&self, prev: Option<Status>, status: Status) {
        let label = match status.connection {
            Connection::Checking => "연결 확인 중",
            Connection::Unpaired => "연결 필요",
            Connection::Connecting => "연결 중",
            Connection::Connected => "게이트 연결됨",
            Connection::Offline => "연결 끊김",
        };
        self.connection.set_text_content(Some(label));
        self.connection
            .set_class_name(if status.connection == Connection::Connected {
                "connection is-connected"
            } else {
                "connection"
            });
        let changed =
            |shows: fn(Status) -> bool| prev.is_none_or(|prev| shows(prev) != shows(status));
        if prev.is_none_or(|prev| prev.paired != status.paired) {
            if status.paired {
                self.token.set_value("");
                append(&self.root, &self.footer);
            } else {
                self.footer.remove();
            }
            self.forget.set_disabled(false);
        }
        if changed(Status::shows_pair) {
            if status.shows_pair() {
                append(&self.empty, &self.pair);
            } else {
                self.pair.remove();
            }
        }
        if changed(Status::shows_forget) {
            if status.shows_forget() {
                append(&self.tools, &self.forget);
            } else {
                self.forget.remove();
            }
        }
        if status.shows_reconnect() {
            self.reconnect.set_disabled(false);
            // Reconnect precedes Forget in the tab order.
            let forget = status.shows_forget().then_some(self.forget.as_ref());
            self.tools
                .insert_before(&self.reconnect, forget)
                .unwrap_throw();
        } else {
            self.reconnect.remove();
        }
        let connecting = status.connection == Connection::Connecting;
        self.token.set_read_only(connecting);
        self.pair_button
            .set_disabled(connecting || self.token.value().trim().is_empty());
        self.pair_button.set_text_content(Some(if connecting {
            "연결 중"
        } else {
            "연결하기"
        }));
    }
}

fn node<T: JsCast>(document: &Document, id: &str) -> Result<T, JsValue> {
    document
        .get_element_by_id(id)
        .ok_or_else(|| JsValue::from_str(&format!("Cataly document is missing #{id}")))?
        .dyn_into()
        .map_err(Into::into)
}

fn append(parent: &HtmlElement, child: &HtmlElement) {
    parent.append_child(child).unwrap_throw();
}

/// The name a room shows when it has no title.
fn room_label(room: &str) -> String {
    if room == crate::ops::HOME {
        "Lead 대화".to_owned()
    } else {
        room.to_owned()
    }
}
