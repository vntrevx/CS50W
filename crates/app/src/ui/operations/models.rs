//! Owner model controls. A review captures one exact selector and one live binding.
mod render;
mod state;

use super::{View, node};
use crate::link::{Cmd, Workspace};
use crate::ops::Call;
use futures_channel::mpsc::Sender;
use state::{ModelView, Stage};
use std::{cell::RefCell, rc::Rc};
use web_sys::wasm_bindgen::JsValue;
use web_sys::{Document, Event, HtmlButtonElement, HtmlElement, HtmlFormElement, HtmlInputElement, HtmlSelectElement};

pub(in crate::ui) struct Section {
    pane: HtmlElement,
    target: HtmlSelectElement,
    reload: HtmlButtonElement,
    status: HtmlElement,
    current: HtmlElement,
    form: HtmlFormElement,
    suggestion: HtmlSelectElement,
    manual_field: HtmlElement,
    manual: HtmlInputElement,
    review: HtmlButtonElement,
    confirmation: HtmlElement,
    confirmation_title: HtmlElement,
    confirmation_detail: HtmlElement,
    cancel: HtmlButtonElement,
    apply: HtmlButtonElement,
    state: RefCell<ModelView>,
    drawn: RefCell<render::Drawn>,
}

impl Section {
    pub(in crate::ui) fn new(doc: &Document) -> Result<Self, JsValue> {
        let pane: HtmlElement = node(doc, "op-models")?;
        // This template is compiled into the app. Settings, IDs, and errors are only text nodes.
        pane.set_inner_html(include_str!("models/pane.html"));
        Ok(Self {
            pane,
            target: node(doc, "op-model-target")?,
            reload: node(doc, "op-model-reload")?,
            status: node(doc, "op-model-status")?,
            current: node(doc, "op-model-current")?,
            form: node(doc, "op-model-form")?,
            suggestion: node(doc, "op-model-suggestion")?,
            manual_field: node(doc, "op-model-manual-field")?,
            manual: node(doc, "op-model-manual")?,
            review: node(doc, "op-model-review")?,
            confirmation: node(doc, "op-model-confirm")?,
            confirmation_title: node(doc, "op-model-confirm-title")?,
            confirmation_detail: node(doc, "op-model-confirm-detail")?,
            cancel: node(doc, "op-model-cancel")?,
            apply: node(doc, "op-model-apply")?,
            state: RefCell::default(),
            drawn: RefCell::default(),
        })
    }

    pub(in crate::ui) fn render(&self, workspace: &Workspace) {
        self.observe(workspace);
        self.draw();
    }

    pub(in crate::ui) fn observe(&self, workspace: &Workspace) {
        self.state.borrow_mut().sync(workspace);
    }

    pub(in crate::ui) fn refresh(&self, sender: &mut Sender<Cmd>) {
        let mut state = self.state.borrow_mut();
        if state.pending() {
            return;
        }
        let call = Call::Models { lane: state.lane.clone() };
        self.send(&mut state, sender, call);
        drop(state);
        self.draw();
    }

    pub(in crate::ui) fn leave(&self) {
        self.state.borrow_mut().cancel();
        self.draw();
    }

    fn send(&self, state: &mut ModelView, sender: &mut Sender<Cmd>, call: Call) {
        if sender.try_send(Cmd::Ops(call.clone())).is_ok() {
            state.sent(call);
        } else {
            state.stage = Stage::Unread;
            state.error("허브에 요청을 보내지 못했어요. 연결을 확인해 주세요.");
        }
    }

    fn selector(&self) -> String {
        let option = self.suggestion.value();
        if option.is_empty() { self.manual.value() } else { option }
    }

    fn review(&self) -> bool {
        let mut state = self.state.borrow_mut();
        self.selected(&state) && state.review(self.selector())
    }

    fn selected(&self, state: &ModelView) -> bool {
        !self.pane.hidden() && self.target.value() == state.lane.as_deref().unwrap_or_default()
    }

    fn apply(&self, sender: &mut Sender<Cmd>) {
        let mut state = self.state.borrow_mut();
        if self.selected(&state)
            && let Some(call) = state.confirmed_call(&self.selector())
        {
            self.send(&mut state, sender, call);
        } else if matches!(state.stage, Stage::Review { .. }) {
            state.cancel();
            state.error("검토한 대상이나 선택이 바뀌었어요. 모델 변경을 다시 검토해 주세요.");
        }
        drop(state);
        self.draw();
        drop(self.status.focus());
    }
}

impl View {
    pub(in crate::ui) fn bind_models(self: &Rc<Self>, sender: &Rc<RefCell<Sender<Cmd>>>) -> Result<(), JsValue> {
        let models = &self.ops.models;
        self.on(&models.target, "change", sender, Self::model_target)?;
        self.on(&models.reload, "click", sender, Self::reload_models)?;
        self.on(&models.suggestion, "change", sender, Self::edit_model)?;
        self.on(&models.manual, "input", sender, Self::edit_model)?;
        self.on(&models.form, "submit", sender, Self::review_model)?;
        self.on(&models.cancel, "click", sender, Self::cancel_model_review)?;
        self.on(&models.apply, "click", sender, Self::apply_model)
    }

    fn model_target(&self, sender: &mut Sender<Cmd>, _: Event) {
        let models = &self.ops.models;
        let key = models.target.value();
        let mut state = models.state.borrow_mut();
        if !state.connected || state.pending() || (!key.is_empty() && !state.lanes.iter().any(|lane| lane.key == key)) {
            return;
        }
        state.lane = (!key.is_empty()).then_some(key);
        state.stage = Stage::Unread;
        drop(state);
        models.manual.set_value("");
        models.suggestion.set_value("");
        models.refresh(sender);
    }

    fn reload_models(&self, sender: &mut Sender<Cmd>, _: Event) {
        let models = &self.ops.models;
        let state = models.state.borrow();
        let can_read = state.connected && !state.pending();
        drop(state);
        if can_read {
            drop(sender.try_send(Cmd::Ops(Call::Lanes)));
            models.refresh(sender);
        }
    }

    fn edit_model(&self, _: &mut Sender<Cmd>, _: Event) {
        let models = &self.ops.models;
        let mut state = models.state.borrow_mut();
        if !state.pending() {
            state.cancel();
            state.notice = None;
        }
        drop(state);
        models.draw();
    }

    fn review_model(&self, _: &mut Sender<Cmd>, event: Event) {
        event.prevent_default();
        let models = &self.ops.models;
        let reviewing = models.review();
        models.draw();
        if reviewing {
            drop(models.confirmation_title.focus());
        }
    }

    fn cancel_model_review(&self, _: &mut Sender<Cmd>, _: Event) {
        self.ops.models.leave();
        drop(self.ops.models.review.focus());
    }

    fn apply_model(&self, sender: &mut Sender<Cmd>, _: Event) {
        self.ops.models.apply(sender);
    }
}
