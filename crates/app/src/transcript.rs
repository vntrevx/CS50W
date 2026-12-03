//! The mounted ordered list owns chat text; only messages arriving before mount are buffered.

use std::cell::Cell;
use std::mem;
use std::rc::Rc;
use web_sys::wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{Document, Element, Event, Text};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Owner(Delivery),
    Assistant,
}

/// What the hub has said about an owner request shown at submit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// Submitted by this browser; the hub has not answered yet.
    Sending,
    /// The hub's receipt admitted this exact request.
    Accepted,
    /// The connection ended or the hub answered ambiguously; it may or may not have arrived.
    Uncertain,
}

impl Delivery {
    /// The `data-delivery` value and visible label of a request not yet admitted.
    const fn marker(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Sending => Some(("sending", "전송 중")),
            Self::Accepted => None,
            Self::Uncertain => Some(("uncertain", "접수 확인 불가")),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ChatMessage {
    pub(crate) role: Role,
    pub(crate) text: String,
}

pub(crate) struct Transcript {
    rows: Rows,
    /// The assistant row still being written. Its text is rewritten in place until the final
    /// message settles the same row or ends without text.
    preview: Option<usize>,
    /// The owner row of the request awaiting its receipt: after every row shown when it was
    /// sent, before every row that arrived later.
    sending: Option<usize>,
}

enum Rows {
    Pending(Vec<ChatMessage>),
    Mounted(MountedList),
}

struct MountedList {
    list: Element,
    conversation: Element,
    document: Document,
    len: usize,
    near_bottom: Rc<Cell<bool>>,
    /// The preview row and the text node each preview update rewrites.
    preview: Option<(Element, Text)>,
    /// The owner row still marked as sending.
    sending: Option<Element>,
}

impl Transcript {
    pub(crate) const fn new() -> Self {
        Self {
            rows: Rows::Pending(Vec::new()),
            preview: None,
            sending: None,
        }
    }

    pub(crate) fn mount(&mut self, list: Element) -> Result<(), JsValue> {
        let Rows::Pending(rows) = &mut self.rows else {
            return Err(JsValue::from_str("Cataly transcript is already mounted"));
        };
        let conversation = list
            .parent_element()
            .ok_or_else(|| JsValue::from_str("Cataly transcript has no conversation container"))?;
        let document = list
            .owner_document()
            .ok_or_else(|| JsValue::from_str("Cataly transcript has no document"))?;
        let near_bottom = Rc::new(Cell::new(false));
        let track = Rc::clone(&near_bottom);
        let scroll = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
            if let Some(target) = event.current_target() {
                let conversation: Element = target.unchecked_into();
                let distance = -f64::from(conversation.scroll_top());
                track.set(distance > 0.5 && distance <= 48.0);
            }
        });
        conversation.add_event_listener_with_callback("scroll", scroll.as_ref().unchecked_ref())?;
        drop(scroll.into_js_value());
        let mut mounted = MountedList {
            list,
            conversation,
            document,
            len: 0,
            near_bottom,
            preview: None,
            sending: None,
        };
        for (index, message) in mem::take(rows).into_iter().enumerate() {
            let busy = self.preview == Some(index);
            let row = mounted.insert(index, message.role, &message.text, busy);
            if self.sending == Some(index) {
                mounted.sending = Some(row.0.clone());
            }
            if busy {
                mounted.preview = Some(row);
            }
        }
        self.rows = Rows::Mounted(mounted);
        Ok(())
    }

    pub(crate) fn len(&self) -> usize {
        match &self.rows {
            Rows::Pending(rows) => rows.len(),
            Rows::Mounted(rows) => rows.len,
        }
    }

    /// Append a final message. One without a matching preview finished before the message
    /// still being written, so it precedes that preview.
    pub(crate) fn push(&mut self, message: ChatMessage) {
        let at = self.preview.unwrap_or_else(|| self.len());
        self.write(at, message);
    }

    /// Show a request at once, marked as sending until the hub answers for it.
    pub(crate) fn show_sending(&mut self, text: String) {
        let at = self.len();
        let role = Role::Owner(Delivery::Sending);
        match &mut self.rows {
            Rows::Pending(rows) => rows.push(ChatMessage { role, text }),
            Rows::Mounted(rows) => rows.sending = Some(rows.insert(at, role, &text, false).0),
        }
        self.sending = Some(at);
    }

    /// The hub admitted the request; its row keeps its place and loses the sending mark.
    pub(crate) fn accept_sending(&mut self) {
        self.mark_sending(Delivery::Accepted);
    }

    /// The request may or may not have reached the hub; its row says so.
    pub(crate) fn doubt_sending(&mut self) {
        self.mark_sending(Delivery::Uncertain);
    }

    fn mark_sending(&mut self, delivery: Delivery) {
        if let Some(at) = self.sending.take() {
            match &mut self.rows {
                Rows::Pending(rows) => rows[at].role = Role::Owner(delivery),
                Rows::Mounted(rows) => rows.mark_sending(delivery),
            }
        }
    }

    /// The hub refused the request; nothing of it remains in the transcript.
    pub(crate) fn withdraw_sending(&mut self) {
        if let Some(at) = self.sending.take() {
            match &mut self.rows {
                Rows::Pending(rows) => drop(rows.remove(at)),
                Rows::Mounted(rows) => {
                    if let Some(row) = rows.sending.take() {
                        rows.remove(&row);
                    }
                }
            }
            if let Some(preview) = self.preview.as_mut().filter(|preview| **preview > at) {
                *preview -= 1;
            }
        }
    }

    fn write(&mut self, at: usize, message: ChatMessage) {
        match &mut self.rows {
            Rows::Pending(rows) => rows.insert(at, message),
            Rows::Mounted(rows) => drop(rows.insert(at, message.role, &message.text, false)),
        }
        if let Some(preview) = self.preview.as_mut().filter(|preview| **preview >= at) {
            *preview += 1;
        }
        if let Some(sending) = self.sending.as_mut().filter(|sending| **sending >= at) {
            *sending += 1;
        }
    }

    /// Show the assistant message still being written, rewriting one row in place.
    pub(crate) fn preview(&mut self, text: String) {
        let end = self.len();
        match (&mut self.rows, self.preview) {
            (Rows::Pending(rows), Some(at)) => rows[at].text = text,
            (Rows::Pending(rows), None) => rows.push(ChatMessage {
                role: Role::Assistant,
                text,
            }),
            (Rows::Mounted(rows), _) => rows.preview(&text),
        }
        self.preview = Some(self.preview.unwrap_or(end));
    }

    /// Give the preview its final text; the row keeps its place and text node.
    pub(crate) fn settle(&mut self, text: String) {
        if let Some(at) = self.preview.take() {
            match &mut self.rows {
                Rows::Pending(rows) => rows[at].text = text,
                Rows::Mounted(rows) => rows.settle(&text),
            }
        }
    }

    /// Remove a preview that will not be completed by visible final text.
    pub(crate) fn discard(&mut self) {
        if let Some(at) = self.preview.take() {
            match &mut self.rows {
                Rows::Pending(rows) => drop(rows.remove(at)),
                Rows::Mounted(rows) => rows.discard(),
            }
            if let Some(sending) = self.sending.as_mut().filter(|sending| **sending > at) {
                *sending -= 1;
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.preview = None;
        // A request still sending follows nothing from the cleared conversation.
        let sending = self.sending.take();
        match &mut self.rows {
            Rows::Pending(rows) => {
                *rows = sending.map(|at| rows.swap_remove(at)).into_iter().collect();
            }
            Rows::Mounted(rows) if rows.len != 0 => {
                rows.list.set_text_content(None);
                rows.len = 0;
                rows.near_bottom.set(false);
                rows.preview = None;
                match &rows.sending {
                    Some(row) => {
                        #[expect(
                            clippy::expect_used,
                            reason = "the detached sending li returns to its own empty list"
                        )]
                        rows.list.append_child(row).expect("keep sending row");
                        rows.len = 1;
                    }
                    None => rows.conversation.set_class_name("conversation"),
                }
            }
            Rows::Mounted(_) => {}
        }
        self.sending = sending.map(|_| 0);
    }

    pub(crate) fn scroll_after_update(&self) {
        // The column-reverse conversation follows natively at zero. Reading layout on
        // every update would be expensive; only nudge when already just above the end.
        if let Rows::Mounted(rows) = &self.rows
            && rows.near_bottom.get()
        {
            rows.conversation.set_scroll_top(0);
        }
    }

    #[cfg(test)]
    #[expect(
        clippy::panic,
        reason = "native chat state tests do not mount a browser"
    )]
    pub(crate) fn pending_rows(&self) -> &[ChatMessage] {
        match &self.rows {
            Rows::Pending(rows) => rows,
            Rows::Mounted(_) => panic!("test transcript is already mounted"),
        }
    }

    #[cfg(test)]
    pub(crate) const fn preview_row(&self) -> Option<usize> {
        self.preview
    }
}

impl MountedList {
    fn insert(&mut self, at: usize, role: Role, text: &str, busy: bool) -> (Element, Text) {
        let before = Some(at)
            .filter(|&at| at < self.len)
            .and_then(|at| u32::try_from(at).ok())
            .and_then(|at| self.list.children().item(at));
        #[expect(
            clippy::expect_used,
            reason = "fixed HTML tags and valid child relationships"
        )]
        let (row, text) = self.row(role, text, busy).expect("build transcript row");
        #[expect(
            clippy::expect_used,
            reason = "a new li inserts before an existing child or at the end"
        )]
        self.list
            .insert_before(&row, before.as_deref())
            .expect("insert transcript row");
        if self.len == 0 {
            self.conversation
                .set_class_name("conversation has-messages");
        }
        self.len += 1;
        (row, text)
    }

    fn row(&self, role: Role, text: &str, busy: bool) -> Result<(Element, Text), JsValue> {
        let (class, label) = match role {
            Role::Owner(_) => ("message owner", "요청"),
            Role::Assistant => ("message", "Cataly"),
        };
        let row = self.document.create_element("li")?;
        row.set_class_name(class);
        if busy {
            // The polite transcript announces the settled message once, not every rewrite.
            row.set_attribute("aria-busy", "true")?;
        }
        let label_node = self.document.create_element("p")?;
        label_node.set_class_name("message-role");
        label_node.set_text_content(Some(label));
        let paragraph = self.document.create_element("p")?;
        paragraph.set_class_name("message-text");
        let text = self.document.create_text_node(text);
        paragraph.append_child(&text)?;
        row.append_child(&label_node)?;
        row.append_child(&paragraph)?;
        if let Role::Owner(delivery) = role {
            self.mark(&row, delivery)?;
        }
        Ok((row, text))
    }

    /// Mark an owner row's delivery in its `data-delivery` attribute and role label.
    fn mark(&self, row: &Element, delivery: Delivery) -> Result<(), JsValue> {
        let label = row
            .first_element_child()
            .ok_or_else(|| JsValue::from_str("Cataly owner row has no role label"))?;
        if let Some(old) = label.query_selector(".message-delivery")? {
            old.remove();
        }
        match delivery.marker() {
            Some((state, text)) => {
                row.set_attribute("data-delivery", state)?;
                let marker = self.document.create_element("span")?;
                marker.set_class_name("message-delivery");
                // The leading space keeps "요청 전송 중" apart in copied and spoken text.
                marker.set_text_content(Some(&format!(" {text}")));
                label.append_child(&marker)?;
            }
            None => row.remove_attribute("data-delivery")?,
        }
        Ok(())
    }

    fn mark_sending(&mut self, delivery: Delivery) {
        if let Some(row) = self.sending.take() {
            #[expect(
                clippy::expect_used,
                reason = "an owner row built by `row` has its role label"
            )]
            self.mark(&row, delivery).expect("mark sending row");
        }
    }

    fn preview(&mut self, text: &str) {
        if let Some((_, node)) = &self.preview {
            node.set_data(text);
        } else {
            let row = self.insert(self.len, Role::Assistant, text, true);
            self.preview = Some(row);
        }
    }

    fn settle(&mut self, text: &str) {
        if let Some((row, node)) = self.preview.take() {
            node.set_data(text);
            #[expect(
                clippy::expect_used,
                reason = "removing a fixed attribute name cannot fail"
            )]
            row.remove_attribute("aria-busy")
                .expect("settle transcript preview");
        }
    }

    fn discard(&mut self) {
        if let Some((row, _)) = self.preview.take() {
            self.remove(&row);
        }
    }

    fn remove(&mut self, row: &Element) {
        row.remove();
        self.len -= 1;
        if self.len == 0 {
            self.conversation.set_class_name("conversation");
            self.near_bottom.set(false);
        }
    }
}
