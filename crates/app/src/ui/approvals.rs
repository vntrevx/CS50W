#[path = "approval_forms.rs"]
mod forms;

use self::forms::FormsView;
use super::node;
use crate::approvals::{Approval, Decision, Inbox, List, Outcome, Owner};
use crate::link::{Connection, Workspace};
use std::cell::Cell;
use web_sys::wasm_bindgen::{JsCast, JsValue, UnwrapThrowExt};
use web_sys::{Document, Element, HtmlButtonElement, HtmlDialogElement, HtmlElement};

pub(super) struct ApprovalsView {
    pub(super) opener: HtmlButtonElement,
    pub(super) panel: HtmlDialogElement,
    pub(super) refresh: HtmlButtonElement,
    pub(super) reconnect: HtmlButtonElement,
    pub(super) list: HtmlElement,
    pub(super) forms: FormsView,
    close: HtmlButtonElement,
    status: HtmlElement,
    outcome: HtmlElement,
    drawn: Cell<Option<(Connection, bool, bool, u64)>>,
}

impl ApprovalsView {
    pub(super) fn new(document: &Document) -> Result<Self, JsValue> {
        Ok(Self {
            opener: node(document, "approvals-open")?,
            panel: node(document, "approvals")?,
            refresh: node(document, "approvals-refresh")?,
            reconnect: node(document, "approvals-reconnect")?,
            list: node(document, "approvals-list")?,
            forms: FormsView::new(document)?,
            close: node(document, "approvals-close")?,
            status: node(document, "approvals-status")?,
            outcome: node(document, "approvals-outcome")?,
            drawn: Cell::new(None),
        })
    }

    pub(super) fn visible(&self) -> bool {
        self.panel.open() && self.panel.owner_document().is_some_and(|doc| !doc.hidden())
    }

    pub(super) fn clear_closed_forms(&self) {
        if !self.panel.open() {
            self.drawn.set(None);
            self.forms.clear();
        }
    }

    pub(super) fn queue_error(&self) {
        self.outcome.set_attribute("data-error", "").unwrap_throw();
        self.outcome.set_text_content(Some(
            "브라우저가 이 동작을 보내지 못했어요. 잠시 후 다시 시도해 주세요.",
        ));
    }

    pub(super) fn render(&self, workspace: &Workspace) {
        let inbox = &workspace.approvals;
        let connection = workspace.connection;
        let drawn = (connection, workspace.paired, self.panel.open(), inbox.revision());
        if self.drawn.replace(Some(drawn)) == Some(drawn) {
            return;
        }
        self.opener.set_hidden(!workspace.paired);
        if !workspace.paired && self.panel.open() {
            self.panel.close();
        }
        let online = connection == Connection::Connected;
        let pending = inbox.pending().is_some();
        let refresh_blocked =
            !online || pending || inbox.forms_refreshing() || matches!(inbox.list(), List::Loading);
        self.refresh
            .set_attribute("aria-disabled", if refresh_blocked { "true" } else { "false" })
            .unwrap_throw();
        self.reconnect.set_hidden(connection != Connection::Offline);
        self.reconnect.set_disabled(false);

        let (state, text) = status(connection, inbox);
        if self.status.get_attribute("data-state").as_deref() != Some(state) {
            self.status.set_attribute("data-state", state).unwrap_throw();
        }
        set_text(&self.status, &text);
        let (failed, outcome) = match inbox.outcome() {
            Some(Outcome::Sent(Decision::ApproveOnce)) => (false, "한 번 허용을 보냈어요."),
            Some(Outcome::Sent(Decision::Deny)) => (false, "거부를 보냈어요."),
            Some(Outcome::Answered) => (false, "답변을 보냈어요."),
            Some(Outcome::Cancelled) => (false, "요청 취소를 보냈어요."),
            Some(Outcome::InvalidForm) => (true, "답변이 입력 조건에 맞지 않아요. 항목을 확인해 주세요."),
            Some(Outcome::Refused) => (
                true,
                "결정이 거절됐어요. 요청이 이미 처리됐거나 더 이상 유효하지 않을 수 있어요.",
            ),
            Some(Outcome::Uncertain) => (
                true,
                "결정이 전달됐는지 확인할 수 없어요. 같은 요청을 다시 보내지 않아요. 실행 중인 OMP 세션에서 확인해 주세요.",
            ),
            None => (false, ""),
        };
        if failed {
            self.outcome.set_attribute("data-error", "").unwrap_throw();
        } else {
            self.outcome.remove_attribute("data-error").unwrap_throw();
        }
        set_text(&self.outcome, outcome);

        match inbox.list() {
            List::Ready(cards) if online => self.render_cards(cards, inbox.pending()),
            List::Ready(_) | List::Unread | List::Loading | List::Off | List::Failed => {
                self.render_cards(&[], None);
            }
        }
        if self.panel.open() {
            self.forms.render(connection, inbox);
        } else {
            self.forms.clear();
        }
    }

    fn render_cards(&self, cards: &[Approval], pending: Option<&str>) {
        let document = self.list.owner_document().unwrap_throw();
        let focus = document.active_element().and_then(|button| {
            if !self.list.contains(Some(button.as_ref())) {
                return None;
            }
            let decision = button.get_attribute("data-decision")?;
            let ticket = button
                .closest("[data-ticket]")
                .unwrap_throw()?
                .get_attribute("data-ticket")?;
            Some((ticket, decision))
        });
        let mut restore = None;
        self.list.set_text_content(None);
        for card in cards {
            let item = element(&document, "li", "approval-card", "");
            item.set_attribute("data-ticket", &card.ticket).unwrap_throw();
            let selected = pending == Some(card.ticket.as_str());
            if selected {
                item.set_attribute("data-pending", "").unwrap_throw();
            }
            card_header(
                &item,
                (card.owner, card.lane.as_deref(), card.room.as_deref()),
                ("h3", &card.title, &card.message),
            );

            let actions = element(&document, "div", "approval-actions", "");
            for (key, label, classes) in [
                ("deny", "거부", "action secondary"),
                ("approve_once", "한 번 허용", "action"),
            ] {
                let button: HtmlButtonElement = element(&document, "button", classes, label)
                    .dyn_into()
                    .unwrap_throw();
                button.set_type("button");
                button.set_attribute("data-decision", key).unwrap_throw();
                button.set_disabled(pending.is_some());
                if pending.is_none()
                    && focus.as_ref().is_some_and(|(ticket, decision)| {
                        ticket == &card.ticket && decision == key
                    })
                {
                    restore = Some(button.clone());
                }
                actions.append_child(&button).unwrap_throw();
            }
            item.append_child(&actions).unwrap_throw();
            self.list.append_child(&item).unwrap_throw();
        }
        if focus.is_some() {
            // Browsers move focus to the body when a focused card disappears.
            restore.as_ref().unwrap_or(&self.close).focus().unwrap_throw();
        }
    }
}

fn status(connection: Connection, inbox: &Inbox) -> (&'static str, String) {
    match connection {
        Connection::Checking | Connection::Connecting => {
            ("connecting", "연결되면 승인함을 새로 불러와요.".into())
        }
        Connection::Offline | Connection::Unpaired => {
            ("offline", "연결이 끊겨 승인 요청을 확인할 수 없어요.".into())
        }
        Connection::Connected if inbox.pending().is_some() => {
            ("pending", "결정을 보내고 있어요. 응답을 기다려 주세요.".into())
        }
        Connection::Connected => match inbox.list() {
            List::Unread | List::Loading => ("loading", "승인 요청을 불러오고 있어요.".into()),
            List::Off => (
                "off",
                "웹 권한 승인이 꺼져 있어요. Cataly가 실행 중인 컴퓨터에서 요청을 확인해 주세요.".into(),
            ),
            List::Failed => (
                "error",
                "승인 요청을 불러오지 못했어요. 목록을 새로고침해 주세요.".into(),
            ),
            List::Ready(cards) if cards.is_empty() => (
                "empty",
                "웹에서 처리할 수 있는 권한 요청이 없어요. 작업이 응답을 기다린다면 해당 작업의 터미널이나 Cataly CLI에서 확인해 주세요.".into(),
            ),
            List::Ready(cards) => ("ready", format!("대기 중인 요청 {}개", cards.len())),
        },
    }
}

fn card_header(
    item: &Element,
    (owner, lane, room): (Owner, Option<&str>, Option<&str>),
    (heading, title, message): (&str, &str, &str),
) {
    let document = item.owner_document().unwrap_throw();
    let (owner, origin) = match (owner, lane) {
        (Owner::Lead, _) => ("lead", "출처: Lead".to_owned()),
        (Owner::Lane, Some(lane)) => ("lane", format!("출처: Lane {lane}")),
        (Owner::Lane, None) => ("lane", "출처: Lane".to_owned()),
    };
    item.set_attribute("data-owner", owner).unwrap_throw();
    let room = room.map_or_else(
        || "대화방 미지정".to_owned(),
        |room| format!("대화방: {room}"),
    );
    item.append_child(&element(&document, heading, "approval-title", title))
        .unwrap_throw();
    item.append_child(&element(
        &document,
        "p",
        "approval-origin",
        &format!("{origin} · {room}"),
    ))
    .unwrap_throw();
    item.append_child(&element(&document, "p", "approval-message", message))
        .unwrap_throw();
}

fn element(document: &Document, tag: &str, class: &str, text: &str) -> Element {
    let node = document.create_element(tag).unwrap_throw();
    node.set_class_name(class);
    if !text.is_empty() {
        node.set_text_content(Some(text));
    }
    node
}

fn set_text(node: &HtmlElement, text: &str) {
    if node.text_content().as_deref() != Some(text) {
        node.set_text_content(Some(text));
    }
}
