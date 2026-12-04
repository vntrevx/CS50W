use super::View;
use crate::link::{Act, Cmd};
use futures_channel::mpsc::Sender;
use std::{cell::RefCell, rc::Rc};
use web_sys::wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{Element, Event, EventTarget};

impl View {
    pub(crate) fn bind(self: &Rc<Self>, commands: Sender<Cmd>) -> Result<(), JsValue> {
        let sender = Rc::new(RefCell::new(commands));
        self.on(&self.rooms, "click", &sender, Self::room_click)?;
        self.on(&self.room_form, "submit", &sender, Self::room_submit)?;
        self.on(&self.older, "click", &sender, Self::older_click)?;
        self.on(&self.transcript, "click", &sender, Self::post_click)?;
        self.on(&self.token, "input", &sender, Self::pair_input)?;
        self.on(&self.pair, "submit", &sender, Self::pair_submit)?;
        self.on(&self.reconnect, "click", &sender, Self::reconnect)?;
        self.on(&self.forget, "click", &sender, Self::forget)?;
        self.on(&self.draft, "input", &sender, Self::draft_input)?;
        self.on(&self.composer, "submit", &sender, Self::send_submit)
    }

    fn on(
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

    /// Buttons inside posts: a lane thread, a question option or an attachment.
    fn post_click(&self, sender: &mut Sender<Cmd>, event: Event) {
        let Some(button) = action_target(&event, "button[data-act]") else {
            return;
        };
        let attr = |name: &str| button.get_attribute(name);
        let cmd = match attr("data-act").as_deref() {
            Some("room") => attr("data-room").map(Cmd::Room),
            Some("option") => attr("data-question")
                .zip(attr("data-option").and_then(|o| o.parse().ok()))
                .map(|(question, option)| Cmd::Act(Act::Option { question, option })),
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
            self.draft.set_value("");
            self.send_button.set_disabled(true);
        }
    }

    fn draft_input(&self, _: &mut Sender<Cmd>, _: Event) {
        let state = self.state.borrow();
        let enabled =
            state.status.is_some_and(super::Status::can_send) && state.pending_draft.is_none();
        self.send_button
            .set_disabled(!enabled || self.draft.value().trim().is_empty());
    }

    fn send_submit(&self, sender: &mut Sender<Cmd>, event: Event) {
        event.prevent_default();
        let mut state = self.state.borrow_mut();
        if !state.status.is_some_and(super::Status::can_send)
            || state.pending_draft.is_some()
            || self.forget.disabled()
        {
            return;
        }
        let text = self.draft.value();
        if !text.trim().is_empty() && sender.try_send(Cmd::Send(text.trim().to_owned())).is_ok() {
            state.pending_draft = Some(text);
            self.send_button.set_disabled(true);
        }
    }
}

/// The enabled element matching `selector` that the click landed in.
fn action_target(event: &Event, selector: &str) -> Option<Element> {
    let target: Element = event.target()?.dyn_into().ok()?;
    target
        .closest(selector)
        .ok()
        .flatten()
        .filter(|button| !button.has_attribute("disabled"))
}
