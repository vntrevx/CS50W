use super::{Management, SessionView, set_text};
use crate::link::Cmd;
use crate::sessions::{Change, Id, Intent};
use crate::ui::{View, events::action_target};
use futures_channel::mpsc::Sender;
use std::{cell::RefCell, rc::Rc};
use web_sys::wasm_bindgen::JsValue;
use web_sys::{Element, Event};

impl View {
    pub(in crate::ui) fn bind_sessions(self: &Rc<Self>, sender: &Rc<RefCell<Sender<Cmd>>>) -> Result<(), JsValue> {
        let sessions = &self.sessions;
        self.on(&sessions.create, "click", sender, Self::create_session)?;
        self.on(&sessions.refresh, "click", sender, Self::refresh_sessions)?;
        self.on(&sessions.more, "click", sender, Self::more_sessions)?;
        self.on(&sessions.history_refresh, "click", sender, Self::refresh_session_history)?;
        self.on(&sessions.list, "click", sender, Self::session_click)?;
        self.on(&sessions.resume, "click", sender, Self::session_click)?;
        self.on(&sessions.dialog, "click", sender, Self::session_manage_click)?;
        self.on(&sessions.dialog, "close", sender, Self::session_manage_closed)
    }

    fn create_session(&self, sender: &mut Sender<Cmd>, _: Event) {
        if enabled(&self.sessions.create) {
            self.sessions.change(sender, Change::Create);
        }
    }

    fn refresh_sessions(&self, sender: &mut Sender<Cmd>, _: Event) {
        if enabled(&self.sessions.refresh) {
            self.sessions.enqueue(sender, Intent::Refresh);
        }
    }

    fn more_sessions(&self, sender: &mut Sender<Cmd>, _: Event) {
        if enabled(&self.sessions.more) {
            self.sessions.enqueue(sender, Intent::More);
        }
    }

    fn refresh_session_history(&self, sender: &mut Sender<Cmd>, _: Event) {
        if enabled(&self.sessions.history_refresh) {
            self.sessions.enqueue(sender, Intent::RefreshHistory);
        }
    }

    fn session_click(&self, sender: &mut Sender<Cmd>, event: Event) {
        let Some(button) = action_target(&event, "button[data-session]").filter(enabled) else { return };
        let Some(id) = button.get_attribute("data-session").and_then(|raw| Id::try_from(raw).ok()) else { return };
        if button.get_attribute("data-session-action").as_deref() == Some("manage") {
            self.sessions.manage(id);
        } else if button.id() == "session-resume" {
            self.sessions.change(sender, Change::Open(id));
        } else {
            self.sessions.enqueue(sender, Intent::View(id));
        }
    }

    fn session_manage_click(&self, sender: &mut Sender<Cmd>, event: Event) {
        let Some(button) = action_target(&event, "button") else { return };
        let sessions = &self.sessions;
        if button.id() == "session-cancel" {
            sessions.dialog.close();
            return;
        }
        let mut management = sessions.management.borrow_mut();
        let Some(target) = &mut *management else { return };
        let change = match button.id().as_str() {
            "session-hide" if !target.confirming_delete => Change::Hide(target.id.clone()),
            "session-delete" if !target.confirming_delete => {
                target.confirming_delete = true;
                sessions.show_confirmation(true);
                drop(sessions.cancel.focus());
                return;
            }
            "session-confirm-delete" if target.confirming_delete => Change::Delete(target.id.clone()),
            _ => return,
        };
        if sessions.change(sender, change) {
            target.submitted = true;
            sessions.hide.set_disabled(true);
            sessions.delete.set_disabled(true);
            sessions.confirm_delete.set_disabled(true);
        } else {
            set_text(&sessions.dialog_status, "요청을 보내지 못했어요. 목록을 확인하고 다시 시도해 주세요.");
        }
    }

    fn session_manage_closed(&self, _: &mut Sender<Cmd>, _: Event) {
        self.sessions.management.replace(None);
    }
}

impl SessionView {
    fn change(&self, sender: &mut Sender<Cmd>, change: Change) -> bool {
        let rendered = self.rendered.borrow();
        let Some(catalog) = rendered.catalog.as_ref().filter(|_| rendered.can_change) else { return false };
        self.enqueue(sender, Intent::Change { change, expected: catalog.active.clone() })
    }

    fn enqueue(&self, sender: &mut Sender<Cmd>, intent: Intent) -> bool {
        if sender.try_send(Cmd::Session(intent)).is_ok() {
            true
        } else {
            set_text(&self.notice, "세션 요청을 보내지 못했어요. 다시 시도해 주세요.");
            false
        }
    }

    fn manage(&self, id: Id) {
        let r = self.rendered.borrow();
        let Some(entry) = r.catalog.as_ref().and_then(|catalog| catalog.find(&id)) else { return };
        set_text(&self.dialog_target, entry.title());
        let identity = match entry.project.as_deref() {
            Some(project) => format!("{project} · 세션 ID {}", id.as_str()),
            None => format!("세션 ID {}", id.as_str()),
        };
        set_text(&self.dialog_identity, &identity);
        self.management.replace(Some(Management { id, confirming_delete: false, submitted: false }));
        set_text(&self.dialog_status, "");
        set_text(&self.cancel, "취소");
        self.hide.set_disabled(!r.can_change);
        self.delete.set_disabled(!r.can_change);
        self.confirm_delete.set_disabled(!r.can_change);
        self.show_confirmation(false);
        if self.dialog.show_modal().is_err() {
            self.management.replace(None);
            set_text(&self.notice, "세션 관리 창을 열지 못했어요.");
        }
    }

    fn show_confirmation(&self, confirming_delete: bool) {
        self.hide.set_hidden(confirming_delete);
        self.delete.set_hidden(confirming_delete);
        self.confirm_delete.set_hidden(!confirming_delete);
        set_text(&self.dialog_description, if confirming_delete {
            "이 세션의 OMP 대화 파일을 디스크에서 영구 삭제합니다. 별도로 보관된 Cataly 자료는 지우지 않아요. 되돌릴 수 없으니 한 번 더 확인해 주세요."
        } else {
            "숨기면 Cataly 목록에서만 사라지고 OMP에 대화 기록이 남아요. 영구 삭제는 기록도 지웁니다."
        });
    }
}

fn enabled(element: &Element) -> bool {
    element.get_attribute("aria-disabled").as_deref() != Some("true")
}
