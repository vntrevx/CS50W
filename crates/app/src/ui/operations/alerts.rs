//! Alert acknowledgement is an explicit operation, not a side effect of reading this pane.
mod render;

use super::{View, action_target, node};
use crate::alerts_page::AlertsPage;
use crate::link::{Act, Cmd};
use crate::ops::{Call, PostRef};
use futures_channel::mpsc::Sender;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use web_sys::wasm_bindgen::{JsValue, UnwrapThrowExt};
use web_sys::{Document, Event, HtmlButtonElement, HtmlElement};

pub(in crate::ui) struct Section {
    pane: HtmlElement,
    mute_status: HtmlElement,
    mute: HtmlButtonElement,
    unmute: HtmlButtonElement,
    suppressed: HtmlElement,
    recent: HtmlElement,
    events: HtmlElement,
    title: HtmlElement,
    list: HtmlElement,
    status: HtmlElement,
    refresh: HtmlButtonElement,
    older: HtmlButtonElement,
    newest: HtmlButtonElement,
    digest: HtmlButtonElement,
    digest_content: HtmlElement,
    before: Cell<Option<i64>>,
    page: RefCell<Option<AlertsPage>>,
}

impl Section {
    pub(in crate::ui) fn new(doc: &Document) -> Result<Self, JsValue> {
        let pane: HtmlElement = node(doc, "op-alerts")?;
        // This is a compiled static template. Notice data is written only as text nodes.
        pane.set_inner_html(include_str!("alerts/pane.html"));
        Ok(Self {
            pane,
            mute_status: node(doc, "op-alert-mute-status")?,
            mute: node(doc, "op-alert-mute")?,
            unmute: node(doc, "op-alert-unmute")?,
            suppressed: node(doc, "op-alert-suppressed")?,
            recent: node(doc, "op-alert-recent")?,
            events: node(doc, "op-alert-events")?,
            title: node(doc, "op-alert-title")?,
            list: node(doc, "op-alert-list")?,
            status: node(doc, "op-alert-status")?,
            refresh: node(doc, "op-alert-refresh")?,
            older: node(doc, "op-alert-older")?,
            newest: node(doc, "op-alert-newest")?,
            digest: node(doc, "op-alert-digest")?,
            digest_content: node(doc, "op-alert-digest-content")?,
            before: Cell::default(),
            page: RefCell::default(),
        })
    }

    fn toggle_digest(&self) {
        let show = self.digest_content.hidden();
        self.digest_content.set_hidden(!show);
        self.digest.set_attribute("aria-expanded", if show { "true" } else { "false" }).unwrap_throw();
        self.update_digest(self.page.borrow().as_ref());
    }
}

impl View {
    pub(in crate::ui) fn bind_alerts(
        self: &Rc<Self>,
        sender: &Rc<RefCell<Sender<Cmd>>>,
    ) -> Result<(), JsValue> {
        self.on(&self.ops.alerts.pane, "click", sender, Self::alert_action)
    }

    fn alert_action(&self, sender: &mut Sender<Cmd>, event: Event) {
        let ui = &self.ops.alerts;
        let Some(button) = action_target(&event, "button[data-alert-action]") else { return; };
        if !self.ops_visible() || ui.pane.hidden() || button.get_attribute("aria-disabled").as_deref() == Some("true") {
            return;
        }
        let reference = || button.get_attribute("data-alert-ref").as_deref().and_then(PostRef::parse);
        let action = button.get_attribute("data-alert-action");
        let call = match action.as_deref() {
            Some("refresh") => Some(Call::Alerts { before: ui.before.get() }),
            Some("newest") => Some(Call::Alerts { before: None }),
            Some("older") => ui.page.borrow().as_ref().and_then(|p| p.next).map(|id| Call::Alerts { before: Some(id) }),
            Some("mute") => ui.page.borrow().as_ref().map(|p| Call::Mute { minutes: p.default_mute_minutes }),
            Some("unmute") => Some(Call::Mute { minutes: 0 }),
            Some("mark") => reference().map(|post| Call::AlertRead { post }),
            Some("jump") => {
                if let Some(post) = reference() {
                    if sender.try_send(Cmd::Act(Act::Source(post))).is_ok() {
                        self.ops.panel.close();
                    } else {
                        ui.status.set_text_content(Some("대화방 열기 요청을 보내지 못했어요."));
                    }
                }
                return;
            }
            Some("digest") => { ui.toggle_digest(); return; }
            _ => return,
        };
        if let Some(call) = call
            && sender.try_send(Cmd::Ops(call)).is_err()
        {
            ui.status.set_text_content(Some("허브에 요청을 보내지 못했어요. 연결을 확인해 주세요."));
        }
    }
}
