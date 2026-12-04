//! Room intake holds and uncertain Lead deliveries are independent owner decisions.

use super::{View, events::action_target, node};
use crate::board::Changed;
use crate::link::{Act, Cmd, Connection, Workspace};
use crate::ops::Call;
use futures_channel::mpsc::Sender;
use std::cell::Cell;
use web_sys::wasm_bindgen::{JsValue, UnwrapThrowExt};
use web_sys::{Document, Element, Event, HtmlButtonElement, HtmlDialogElement, HtmlElement};

pub(super) struct Recovery {
    pub(super) open: HtmlButtonElement,
    pub(super) panel: HtmlDialogElement,
    hold: HtmlElement,
    rows: HtmlElement,
    status: HtmlElement,
    drawn: Cell<Option<(Changed, Connection)>>,
}

impl Recovery {
    pub(super) fn new(doc: &Document) -> Result<Self, JsValue> {
        Ok(Self {
            open: node(doc, "recovery-open")?,
            panel: node(doc, "recovery")?,
            hold: node(doc, "recovery-hold")?,
            rows: node(doc, "recovery-list")?,
            status: node(doc, "recovery-status")?,
            drawn: Cell::new(None),
        })
    }

    pub(super) fn render(&self, workspace: &Workspace) {
        self.open.set_hidden(!workspace.paired);
        if !workspace.paired && self.panel.open() {
            self.panel.close();
        }
        if !self.panel.open() {
            self.drawn.set(None);
            return;
        }
        let board = &workspace.board;
        if self
            .drawn
            .replace(Some((board.changed, workspace.connection)))
            == Some((board.changed, workspace.connection))
        {
            return;
        }
        self.hold.set_text_content(None);
        self.rows.set_text_content(None);
        if workspace.connection != Connection::Connected {
            self.status.set_text_content(Some(
                "허브 연결이 끊겼어요. 다시 연결한 뒤 목록을 확인하세요.",
            ));
            return;
        }
        self.status
            .set_text_content(board.notice.as_ref().map(|(_, s)| s.as_str()));
        let doc = self.panel.owner_document().unwrap_throw();
        if let Some((reason, position)) = board
            .room_entry(&board.room)
            .and_then(|r| r.held.as_ref().zip(r.hold_position))
        {
            self.hold.set_text_content(Some(&format!("{} · 보류 사유: {reason}. 해제하면 대기 중인 다음 요청을 처리합니다. 실패한 전달을 다시 보내지는 않아요.", board.room)));
            let btn = button(&doc, &self.hold, "release", "이 방 보류 해제");
            btn.set_attribute("data-room", &board.room).unwrap_throw();
            btn.set_attribute("data-reason", reason).unwrap_throw();
            btn.set_attribute("data-position", &position.to_string())
                .unwrap_throw();
            if board.is_working(&Call::Release {
                room: board.room.clone(),
                position,
                reason: reason.clone(),
            }) {
                btn.set_attribute("disabled", "").unwrap_throw();
            }
        } else {
            self.hold
                .set_text_content(Some(&format!("{} · 보류된 전달이 없어요.", board.room)));
        }
        let Some(entries) = &board.inbox else {
            self.status.set_text_content(Some(
                board
                    .notice
                    .as_ref()
                    .map_or("Lead 수신함을 확인하는 중이에요.", |(_, s)| s),
            ));
            return;
        };
        let mut count = 0;
        for row in entries.iter().filter(|r| r.state == "in_doubt") {
            let Some(delivery) = row.delivery_id.as_deref() else {
                continue;
            };
            count += 1;
            let item = doc.create_element("li").unwrap_throw();
            item.set_class_name("approval-card");
            let text = doc.create_element("p").unwrap_throw();
            text.set_class_name("approval-origin");
            text.set_text_content(Some(&format!(
                "#{} · {} · {}",
                row.inbox_id, row.sender, row.preview
            )));
            item.append_child(&text).unwrap_throw();
            let actions = doc.create_element("div").unwrap_throw();
            actions.set_class_name("approval-actions");
            let waiting = board.is_working(&Call::LeadSettle {
                inbox_id: row.inbox_id,
                delivery_id: delivery.to_owned(),
                confirm: true,
            });
            for (action, title) in [("confirm", "이미 도착함"), ("resend", "미도착 · 다시 전달")]
            {
                let btn = button(&doc, &actions, action, title);
                btn.set_attribute("data-id", &row.inbox_id.to_string())
                    .unwrap_throw();
                btn.set_attribute("data-delivery", delivery).unwrap_throw();
                if waiting {
                    btn.set_attribute("disabled", "").unwrap_throw();
                }
            }
            item.append_child(&actions).unwrap_throw();
            self.rows.append_child(&item).unwrap_throw();
        }
        if count == 0 {
            let item = doc.create_element("li").unwrap_throw();
            item.set_text_content(Some("도착 여부를 확인할 메시지가 없어요."));
            self.rows.append_child(&item).unwrap_throw();
        }
    }
}

fn button(doc: &Document, parent: &Element, action: &str, title: &str) -> Element {
    let btn = doc.create_element("button").unwrap_throw();
    btn.set_attribute("type", "button").unwrap_throw();
    btn.set_class_name("action secondary");
    btn.set_attribute("data-recovery", action).unwrap_throw();
    btn.set_text_content(Some(title));
    parent.append_child(&btn).unwrap_throw();
    btn
}

impl View {
    pub(super) fn open_recovery(&self, sender: &mut Sender<Cmd>, _: Event) {
        self.recovery.panel.show_modal().unwrap_throw();
        self.recovery.drawn.set(None);
        self.recovery.hold.set_text_content(None);
        self.recovery.rows.set_text_content(None);
        self.recovery
            .status
            .set_text_content(Some("연결된 허브에서 목록을 새로 읽습니다."));
        if !self
            .state
            .borrow()
            .status
            .is_some_and(|s| s.connection == Connection::Connected)
        {
            self.recovery
                .status
                .set_text_content(Some("허브에 다시 연결한 뒤 확인하세요."));
            return;
        }
        self.send_recovery(sender, Act::RecoveryRefresh);
    }

    pub(super) fn recovery_action(&self, sender: &mut Sender<Cmd>, event: Event) {
        let Some(btn) = action_target(&event, "button[data-recovery]") else {
            return;
        };
        let attr = |key: &str| btn.get_attribute(key);
        let action = match attr("data-recovery").as_deref() {
            Some("refresh") => Some(Act::RecoveryRefresh),
            Some("release") => attr("data-room")
                .zip(attr("data-position").and_then(|v| v.parse().ok()))
                .zip(attr("data-reason"))
                .map(|((room, position), reason)| Act::ReleaseRoom {
                    room,
                    position,
                    reason,
                }),
            Some(choice @ ("confirm" | "resend")) => attr("data-id")
                .and_then(|v| v.parse().ok())
                .zip(attr("data-delivery"))
                .map(|(inbox_id, delivery_id)| Act::SettleReceipt {
                    inbox_id,
                    delivery_id,
                    confirm: choice == "confirm",
                }),
            _ => None,
        };
        if let Some(action) = action {
            self.send_recovery(sender, action);
        }
    }

    fn send_recovery(&self, sender: &mut Sender<Cmd>, action: Act) {
        if sender.try_send(Cmd::Act(action)).is_err() {
            self.recovery
                .status
                .set_text_content(Some("요청을 보내지 못했어요. 목록을 새로고침해 주세요."));
        }
    }
}
