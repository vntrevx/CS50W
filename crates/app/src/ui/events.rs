use super::View;
use crate::approvals::Decision;
use crate::link::{Act, Cmd, Connection};
use crate::ops::{Choice, PostRef};
use futures_channel::mpsc::Sender;
use std::{cell::RefCell, rc::Rc};
use web_sys::wasm_bindgen::{JsCast, JsValue, UnwrapThrowExt, closure::Closure};
use web_sys::{Element, Event, EventTarget, HtmlTextAreaElement};

impl View {
    pub(crate) fn bind(self: &Rc<Self>, commands: Sender<Cmd>) -> Result<(), JsValue> {
        let sender = Rc::new(RefCell::new(commands));
        self.bind_lanes(&sender)?;
        self.bind_ops(&sender)?;
        self.bind_calls(&sender)?;
        self.bind_sessions(&sender)?;
        self.on(&self.rooms, "click", &sender, Self::room_click)?;
        self.on(&self.room_form, "submit", &sender, Self::room_submit)?;
        self.on(&self.older, "click", &sender, Self::older_click)?;
        self.on(&self.transcript, "click", &sender, Self::post_click)?;
        self.on(&self.transcript, "submit", &sender, Self::answer_submit)?;
        self.on(&self.transcript, "input", &sender, Self::answer_input)?;
        self.on(&self.token, "input", &sender, Self::pair_input)?;
        self.on(&self.pair, "submit", &sender, Self::pair_submit)?;
        self.on(&self.reconnect, "click", &sender, Self::reconnect)?;
        self.on(&self.forget, "click", &sender, Self::forget)?;
        self.on(&self.recovery.open, "click", &sender, Self::open_recovery)?;
        self.on(&self.recovery.panel, "click", &sender, Self::recovery_action)?;
        self.on(&self.approvals.opener, "click", &sender, Self::open_approvals)?;
        self.on(&self.approvals.refresh, "click", &sender, Self::refresh_approvals)?;
        self.on(&self.approvals.reconnect, "click", &sender, Self::reconnect_approvals)?;
        self.on(&self.approvals.list, "click", &sender, Self::decide_approval)?;
        self.on(&self.approvals.forms.list, "click", &sender, Self::respond_form)?;
        self.on(&self.approvals.panel, "close", &sender, Self::close_approval_forms)?;
        self.on(&self.composer.draft, "input", &sender, Self::draft_input)?;
        self.on(&self.composer.upload, "change", &sender, Self::pick_files)?;
        self.on(&self.composer.form, "click", &sender, Self::composer_action)?;
        self.on(&self.composer.form, "submit", &sender, Self::send_submit)
    }

    pub(super) fn on(
        self: &Rc<Self>,
        target: &EventTarget,
        name: &str,
        sender: &Rc<RefCell<Sender<Cmd>>>,
        handle: fn(&Self, &mut Sender<Cmd>, Event),
    ) -> Result<(), JsValue> {
        let view = Rc::clone(self);
        let sender = Rc::clone(sender);
        let callback = Closure::<dyn FnMut(Event)>::new(move |event| {
            handle(&view, &mut sender.borrow_mut(), event);
        });
        target.add_event_listener_with_callback(name, callback.as_ref().unchecked_ref())?;
        // The document is the app's only mount; the browser owns the callback's lifetime.
        drop(callback.into_js_value());
        Ok(())
    }

    /// A room button in the room list.
    fn room_click(&self, sender: &mut Sender<Cmd>, event: Event) {
        if let Some(room) = action_target(&event, "button[data-room]")
            .and_then(|button| button.get_attribute("data-room"))
        {
            drop(sender.try_send(Cmd::Room(room)));
        }
    }

    /// Opens the room named in the form; the hub creates it with its first message.
    fn room_submit(&self, sender: &mut Sender<Cmd>, event: Event) {
        event.prevent_default();
        let room = self.room_name.value().trim().to_owned();
        if !room.is_empty() && sender.try_send(Cmd::Room(room)).is_ok() {
            self.room_name.set_value("");
        }
    }

    fn older_click(&self, sender: &mut Sender<Cmd>, _: Event) {
        drop(sender.try_send(Cmd::Act(Act::Older)));
    }

    /// Dispatch only app-created actions from an identified post.
    fn post_click(&self, sender: &mut Sender<Cmd>, event: Event) {
        let Some(button) = action_target(&event, "button[data-act]") else {
            return;
        };
        let attr = |name: &str| button.get_attribute(name);
        let cmd = match attr("data-act").as_deref() {
            Some("room") => attr("data-room").map(Cmd::Room),
            Some("lane-create") => { self.lane_source(sender, &button); None }
            Some("option") => attr("data-option").and_then(|o| o.parse().ok())
                .and_then(|option| question_answer(&button, Choice::Option(option))),
            Some("source") => attr("data-source").as_deref().and_then(PostRef::parse)
                .map(|source| Cmd::Act(Act::Source(source))),
            Some("quote") => {
                if let Ok(Some(row)) = button.closest("[data-post-ref]")
                    && let Some(source) = row.get_attribute("data-post-ref").as_deref().and_then(PostRef::parse)
                {
                    let preview = row.query_selector(".message-text").ok().flatten()
                        .and_then(|node| node.text_content()).unwrap_or_default();
                    self.composer.quote(source, &preview);
                }
                None
            }
            Some("file") => attr("data-file-post")
                .and_then(|p| p.parse().ok())
                .zip(attr("data-file-index").and_then(|i| i.parse().ok()))
                .map(|(post, index)| Cmd::Act(Act::File { post, index })),
            _ => None,
        };
        if let Some(cmd) = cmd {
            drop(sender.try_send(cmd));
        }
    }

    fn answer_submit(&self, sender: &mut Sender<Cmd>, event: Event) {
        event.prevent_default();
        let Some(form) = action_target(&event, ".posted-question[data-question]") else { return };
        let Some(answer) = form.query_selector("textarea[name=answer]").ok().flatten()
            .and_then(|input| input.dyn_into::<HtmlTextAreaElement>().ok())
        else { return };
        let text = answer.value().trim().to_owned();
        if text.is_empty() || text.len() > proto::web::WEB_ANSWER_TEXT_MAX {
            answer.set_custom_validity("답변은 비워 둘 수 없고 1,000바이트 이하여야 해요.");
            answer.report_validity();
            return;
        }
        if !answer.matches(":disabled").unwrap_or(true)
            && let Some(cmd) = question_answer(&form, Choice::Text(text))
        {
            drop(sender.try_send(cmd));
        }
    }

    fn answer_input(&self, _: &mut Sender<Cmd>, event: Event) {
        if let Some(target) = event.target().and_then(|target| target.dyn_into::<HtmlTextAreaElement>().ok()) {
            target.set_custom_validity("");
        }
    }


    fn pair_input(&self, _: &mut Sender<Cmd>, _: Event) {
        self.pair_button
            .set_disabled(self.token.read_only() || self.token.value().trim().is_empty());
    }

    fn pair_submit(&self, sender: &mut Sender<Cmd>, event: Event) {
        event.prevent_default();
        if self.token.read_only()
            || !self
                .state
                .borrow()
                .status
                .is_some_and(super::Status::can_pair)
        {
            return;
        }
        let code = self.token.value();
        if !code.trim().is_empty() && sender.try_send(Cmd::Pair(code.trim().to_owned())).is_ok() {
            self.token.set_read_only(true);
            self.pair_button.set_disabled(true);
        }
    }

    fn reconnect(&self, sender: &mut Sender<Cmd>, _: Event) {
        if !self.reconnect.disabled()
            && self
                .state
                .borrow()
                .status
                .is_some_and(super::Status::shows_reconnect)
            && sender.try_send(Cmd::Reconnect).is_ok()
        {
            self.reconnect.set_disabled(true);
        }
    }

    fn open_approvals(&self, sender: &mut Sender<Cmd>, _: Event) {
        let Some(status) = self.state.borrow().status.filter(|status| status.paired) else {
            return;
        };
        self.approvals.panel.show_modal().unwrap_throw();
        if status.connection == Connection::Connected
            && sender.try_send(Cmd::RefreshApprovals).is_err()
        {
            self.approvals.queue_error();
        }
    }

    fn refresh_approvals(&self, sender: &mut Sender<Cmd>, _: Event) {
        let blocked = self.approvals.refresh.get_attribute("aria-disabled").as_deref() == Some("true");
        if !blocked && sender.try_send(Cmd::RefreshApprovals).is_err() {
            self.approvals.queue_error();
        }
    }

    fn reconnect_approvals(&self, sender: &mut Sender<Cmd>, _: Event) {
        if self.approvals.reconnect.disabled() {
            return;
        }
        if sender.try_send(Cmd::Reconnect).is_ok() {
            self.approvals.reconnect.set_disabled(true);
        } else {
            self.approvals.queue_error();
        }
    }

    fn decide_approval(&self, sender: &mut Sender<Cmd>, event: Event) {
        let Some(button) = action_target(&event, "button[data-decision]") else {
            return;
        };
        let decision = match button.get_attribute("data-decision").as_deref() {
            Some("approve_once") => Decision::ApproveOnce,
            Some("deny") => Decision::Deny,
            Some(_) | None => return,
        };
        let Some(ticket) = button.closest("[data-ticket]").ok().flatten()
            .and_then(|card| card.get_attribute("data-ticket"))
        else {
            return;
        };
        if sender.try_send(Cmd::DecideApproval { ticket, decision }).is_err() {
            self.approvals.queue_error();
        }
    }

    fn respond_form(&self, sender: &mut Sender<Cmd>, event: Event) {
        let Some(button) = action_target(&event, "button[data-form-action]") else {
            return;
        };
        if !self.approvals.visible() {
            return;
        }
        if let Some((ticket, answer)) = self.approvals.forms.response(&button)
            && sender.try_send(Cmd::RespondForm { ticket, answer }).is_err()
        {
            self.approvals.queue_error();
        }
    }

    fn close_approval_forms(&self, _: &mut Sender<Cmd>, _: Event) {
        self.approvals.clear_closed_forms();
    }

    fn forget(&self, sender: &mut Sender<Cmd>, _: Event) {
        if !self.forget.disabled()
            && self
                .state
                .borrow()
                .status
                .is_some_and(|status| status.paired)
            && sender.try_send(Cmd::Forget).is_ok()
        {
            self.forget.set_disabled(true);
            self.composer.forget();
        }
    }

    fn draft_input(&self, _: &mut Sender<Cmd>, _: Event) {
        self.composer.input();
    }

    fn send_submit(&self, sender: &mut Sender<Cmd>, event: Event) {
        event.prevent_default();
        if !self.forget.disabled() {
            self.composer.submit(sender);
        }
    }

    fn pick_files(&self, _: &mut Sender<Cmd>, _: Event) {
        self.composer.pick_files();
    }

    fn composer_action(&self, sender: &mut Sender<Cmd>, event: Event) {
        if let Some(button) = action_target(&event, "button[type=button]") {
            let remove = button.get_attribute("data-remove-file").and_then(|i| i.parse().ok());
            if let Some(cmd) = self.composer.action(&button.id(), remove) {
                drop(sender.try_send(cmd));
            }
        }
    }
}

fn question_answer(element: &Element, choice: Choice) -> Option<Cmd> {
    let form = element.closest(".posted-question[data-question]").ok().flatten()?;
    if form.query_selector(".question-fields:disabled").ok().flatten().is_some() {
        return None;
    }
    let question = form.get_attribute("data-question")?;
    let reference = form.closest("[data-post-ref]").ok().flatten()?.get_attribute("data-post-ref")?;
    let post = PostRef::parse(&reference)?;
    Some(Cmd::Act(Act::Answer { post, question, choice }))
}

/// The enabled element matching `selector` that the click landed in.
pub(super) fn action_target(event: &Event, selector: &str) -> Option<Element> {
    let target: Element = event.target()?.dyn_into().ok()?;
    target
        .closest(selector)
        .ok()
        .flatten()
        .filter(|button| !button.has_attribute("disabled"))
}
