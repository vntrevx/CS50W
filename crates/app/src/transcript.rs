//! The conversation of one web inbox room. Rows are keyed by their durable post ID, so a page
//! read again, a reconnect or a receipt racing its own post never shows a message twice. Two
//! rows have no post yet: the request this browser is sending, and the Lead's draft.

use crate::ops::{Mark, Post, PostKind, QuestionState};
use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use web_sys::wasm_bindgen::{JsCast, JsValue, closure::Closure};
use web_sys::{Document, Element, Event, Text};

/// Post rows kept in the page; older ones are read again on request.
pub(crate) const MAX_ROWS: usize = 300;
/// Post pages a finished draft waits for its answer post before it is dropped.
const SETTLED_PAGES: u8 = 4;
/// Options a question shows as buttons (the hub numbers 1 to 9).
const OPTIONS_MAX: usize = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Owner(Delivery),
    Assistant,
    Notice,
    Question,
    Lane,
}

/// What is known about an owner message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// Submitted by this browser; the hub has not answered yet.
    Sending,
    /// Stored by the hub as a post.
    Accepted,
    /// The connection ended or the hub answered ambiguously; it may or may not have arrived.
    Uncertain,
    /// The Lead or lane has read it.
    Seen,
    /// The work it asked for is done.
    Done,
}

impl Delivery {
    /// The `data-delivery` value and visible label, if the row shows one.
    const fn marker(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Sending => Some(("sending", "전송 중")),
            Self::Accepted => None,
            Self::Uncertain => Some(("uncertain", "접수 확인 불가")),
            Self::Seen => Some(("seen", "확인함")),
            Self::Done => Some(("done", "완료")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Key {
    Post(i64),
    Sending(String),
    Preview,
}

struct Row {
    key: Key,
    role: Role,
    /// Changes whenever anything the row shows changes.
    digest: u64,
    node: Node,
}

enum Node {
    /// Unmounted (tests): the shown text.
    Text(String),
    /// The row and the text node a draft rewrites.
    Dom(Element, Text),
}

struct Mount {
    list: Element,
    conversation: Element,
    document: Document,
    near_bottom: Rc<Cell<bool>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Preview {
    /// The draft ended; its answer post replaces it.
    settled: bool,
    /// Post pages read while the Lead was idle since it settled. A message that no web
    /// request owed (a turn the hub started for a job or a lane) gets no answer post.
    pages: u8,
}

pub(crate) struct Transcript {
    rows: Vec<Row>,
    mount: Option<Mount>,
    preview: Option<Preview>,
    /// The room is the Lead's, whose drafts show here; a lane thread shows none.
    live: bool,
    /// The Lead is idle: a settled draft without its answer post is not kept for long.
    idle: bool,
}

impl Transcript {
    pub(crate) const fn new() -> Self {
        Self {
            rows: Vec::new(),
            mount: None,
            preview: None,
            live: true,
            idle: false,
        }
    }

    pub(crate) fn mount(&mut self, list: Element) -> Result<(), JsValue> {
        if self.mount.is_some() {
            return Err(JsValue::from_str("Cataly transcript is already mounted"));
        }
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
        let mount = Mount {
            list,
            conversation,
            document,
            near_bottom,
        };
        for row in &mut self.rows {
            if let Node::Text(text) = &row.node {
                let (element, node) = mount.plain(row.role, text, row.key == Key::Preview)?;
                mount.list.append_child(&element)?;
                row.node = Node::Dom(element, node);
            }
        }
        self.mount = Some(mount);
        self.update_class();
        Ok(())
    }

    /// Whether post `id` is an owner message shown in this room.
    pub(crate) fn has_owner_post(&self, id: i64) -> bool {
        self.rows
            .iter()
            .any(|row| row.key == Key::Post(id) && matches!(row.role, Role::Owner(_)))
    }

    /// Whether the newest owner message here has no reply shown after it yet, or a request is
    /// still being sent.
    pub(crate) fn awaiting_reply(&self) -> bool {
        self.rows
            .iter()
            .rev()
            .find_map(|row| match (&row.key, row.role) {
                (Key::Sending(id), _) if !id.is_empty() => Some(true),
                (Key::Post(_), Role::Owner(_)) => Some(true),
                (Key::Post(_), Role::Assistant | Role::Lane | Role::Question) => Some(false),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// Shows the drafts of the Lead in this room, or not.
    pub(crate) fn set_live(&mut self, live: bool) {
        self.live = live;
        if !live {
            self.discard();
        }
    }

    /// Adds or updates `posts`. Returns the first post ID kept when older rows were dropped.
    pub(crate) fn upsert(&mut self, posts: Vec<Post>, trim: bool) -> Option<i64> {
        let mut answered = false;
        for post in posts {
            let digest = digest(&post);
            let key = Key::Post(post.id);
            if let Some(at) = self.rows.iter().position(|row| row.key == key) {
                if self.rows[at].digest != digest {
                    self.replace(at, &post, digest);
                }
                continue;
            }
            answered |= post.kind == PostKind::Answer;
            let at = self
                .rows
                .iter()
                .position(|row| match row.key {
                    Key::Post(id) => id > post.id,
                    Key::Sending(_) | Key::Preview => true,
                })
                .unwrap_or(self.rows.len());
            self.insert_post(at, &post, digest);
        }
        if let Some(preview) = &mut self.preview
            && preview.settled
        {
            if self.idle {
                preview.pages += 1;
            }
            if answered || preview.pages >= SETTLED_PAGES {
                self.discard();
            }
        }
        let trimmed = trim.then(|| self.trim()).flatten();
        self.update_class();
        trimmed
    }

    fn trim(&mut self) -> Option<i64> {
        let posts = self
            .rows
            .iter()
            .filter(|row| matches!(row.key, Key::Post(_)))
            .count();
        if posts <= MAX_ROWS {
            return None;
        }
        for row in self.rows.drain(..posts - MAX_ROWS) {
            if let Node::Dom(element, _) = row.node {
                element.remove();
            }
        }
        self.rows.iter().find_map(|row| match row.key {
            Key::Post(id) => Some(id),
            _ => None,
        })
    }

    /// Shows a request at once, marked as sending until the hub answers for it. A resend of the
    /// same request (same ID) marks its existing row instead of adding another.
    pub(crate) fn show_sending(&mut self, request_id: String, text: &str) {
        let role = Role::Owner(Delivery::Sending);
        if let Some(at) = self.sending_at(Some(&request_id)) {
            let row = &mut self.rows[at];
            row.role = role;
            if let (Some(mount), Node::Dom(element, _)) = (&self.mount, &row.node) {
                mark(&mount.document, element, Delivery::Sending);
            }
            return;
        }
        let node = self.plain_node(role, text, false);
        self.rows.push(Row {
            key: Key::Sending(request_id),
            role,
            digest: 0,
            node,
        });
        self.update_class();
    }

    /// The row of request `request_id`, or with `None` the row still marked as sending.
    fn sending_at(&self, request_id: Option<&str>) -> Option<usize> {
        self.rows.iter().position(|row| match (&row.key, request_id) {
            (Key::Sending(id), Some(request)) => request == id,
            (Key::Sending(_), None) => row.role == Role::Owner(Delivery::Sending),
            _ => false,
        })
    }

    /// The hub stored request `request_id` as post `id`: its row takes the post's place, or
    /// goes when a page already showed that post.
    pub(crate) fn accept_sending(&mut self, request_id: &str, id: i64) {
        let Some(at) = self.sending_at(Some(request_id)) else {
            return;
        };
        let mut row = self.rows.remove(at);
        if self.rows.iter().any(|r| r.key == Key::Post(id)) {
            drop_row(row);
            self.update_class();
            return;
        }
        row.key = Key::Post(id);
        row.role = Role::Owner(Delivery::Accepted);
        let to = self
            .rows
            .iter()
            .position(|r| match r.key {
                Key::Post(other) => other > id,
                Key::Sending(_) | Key::Preview => true,
            })
            .unwrap_or(self.rows.len());
        if let (Some(mount), Node::Dom(element, _)) = (&self.mount, &row.node) {
            mark(&mount.document, element, Delivery::Accepted);
            let before = self.rows.get(to).and_then(Row::element);
            drop(mount.list.insert_before(element, before.map(AsRef::as_ref)));
        }
        self.rows.insert(to, row);
    }

    /// The request may or may not have reached the hub; its row says so. It keeps its request
    /// ID, so resending that same request settles this row.
    pub(crate) fn doubt_sending(&mut self) {
        if let Some(at) = self.sending_at(None) {
            let row = &mut self.rows[at];
            row.role = Role::Owner(Delivery::Uncertain);
            if let (Some(mount), Node::Dom(element, _)) = (&self.mount, &row.node) {
                mark(&mount.document, element, Delivery::Uncertain);
            }
        }
    }

    /// The hub refused request `request_id`; nothing of it remains.
    pub(crate) fn withdraw_sending(&mut self, request_id: &str) {
        if let Some(at) = self.sending_at(Some(request_id)) {
            drop_row(self.rows.remove(at));
            self.update_class();
        }
    }

    /// Shows the Lead's draft, rewriting one row in place.
    pub(crate) fn preview(&mut self, text: &str) {
        if !self.live {
            return;
        }
        if let Some(row) = self.rows.iter_mut().find(|row| row.key == Key::Preview) {
            match &mut row.node {
                Node::Text(old) => text.clone_into(old),
                Node::Dom(element, node) => {
                    node.set_data(text);
                    drop(element.set_attribute("aria-busy", "true"));
                }
            }
        } else {
            let node = self.plain_node(Role::Assistant, text, true);
            self.rows.push(Row {
                key: Key::Preview,
                role: Role::Assistant,
                digest: 0,
                node,
            });
            self.update_class();
        }
        self.preview = Some(Preview {
            settled: false,
            pages: 0,
        });
    }

    /// The draft is final; it stays until its answer post arrives.
    pub(crate) fn settle(&mut self, text: &str) {
        if self.preview.is_none() {
            return;
        }
        if let Some(row) = self.rows.iter_mut().find(|row| row.key == Key::Preview) {
            match &mut row.node {
                Node::Text(old) => text.clone_into(old),
                Node::Dom(element, node) => {
                    node.set_data(text);
                    drop(element.remove_attribute("aria-busy"));
                }
            }
        }
        self.preview = Some(Preview {
            settled: true,
            pages: 0,
        });
    }

    /// Whether the Lead is idle now.
    pub(crate) fn set_idle(&mut self, idle: bool) {
        self.idle = idle;
    }

    /// Removes the draft row.
    pub(crate) fn discard(&mut self) {
        self.preview = None;
        if let Some(at) = self.rows.iter().position(|row| row.key == Key::Preview) {
            drop_row(self.rows.remove(at));
            self.update_class();
        }
    }

    /// Empties the transcript for another room.
    pub(crate) fn reset(&mut self) {
        self.preview = None;
        self.rows.clear();
        if let Some(mount) = &self.mount {
            mount.list.set_text_content(None);
            mount.near_bottom.set(false);
        }
        self.update_class();
    }

    pub(crate) fn scroll_after_update(&self) {
        // The column-reverse conversation follows natively at zero. Reading layout on
        // every update would be expensive; only nudge when already just above the end.
        if let Some(mount) = &self.mount
            && mount.near_bottom.get()
        {
            mount.conversation.set_scroll_top(0);
        }
    }

    fn update_class(&self) {
        if let Some(mount) = &self.mount {
            mount.conversation.set_class_name(if self.rows.is_empty() {
                "conversation"
            } else {
                "conversation has-messages"
            });
        }
    }

    fn plain_node(&self, role: Role, text: &str, busy: bool) -> Node {
        match &self.mount {
            Some(mount) => match mount.plain(role, text, busy) {
                Ok((element, node)) => {
                    drop(mount.list.append_child(&element));
                    Node::Dom(element, node)
                }
                Err(_) => Node::Text(text.to_owned()),
            },
            None => Node::Text(text.to_owned()),
        }
    }

    fn insert_post(&mut self, at: usize, post: &Post, digest: u64) {
        let node = self.post_node(post, self.rows.get(at).and_then(Row::element));
        self.rows.insert(
            at,
            Row {
                key: Key::Post(post.id),
                role: role(post),
                digest,
                node,
            },
        );
    }

    fn replace(&mut self, at: usize, post: &Post, digest: u64) {
        let next = self.rows.get(at + 1).and_then(Row::element);
        let node = self.post_node(post, next);
        let row = &mut self.rows[at];
        if let Node::Dom(element, _) = &row.node {
            element.remove();
        }
        row.node = node;
        row.role = role(post);
        row.digest = digest;
    }

    fn post_node(&self, post: &Post, before: Option<&Element>) -> Node {
        match &self.mount {
            Some(mount) => match mount.post(post) {
                Ok((element, node)) => {
                    drop(mount.list.insert_before(&element, before.map(AsRef::as_ref)));
                    Node::Dom(element, node)
                }
                Err(_) => Node::Text(post.text.clone()),
            },
            None => Node::Text(post.text.clone()),
        }
    }

    #[cfg(test)]
    pub(crate) fn rows(&self) -> Vec<(Role, &str)> {
        self.rows
            .iter()
            .map(|row| match &row.node {
                Node::Text(text) => (row.role, text.as_str()),
                Node::Dom(..) => (row.role, ""),
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn has_preview(&self) -> bool {
        self.preview.is_some()
    }
}

impl Row {
    fn element(&self) -> Option<&Element> {
        match &self.node {
            Node::Dom(element, _) => Some(element),
            Node::Text(_) => None,
        }
    }
}

fn drop_row(row: Row) {
    if let Node::Dom(element, _) = row.node {
        element.remove();
    }
}

fn role(post: &Post) -> Role {
    match post.kind {
        PostKind::Owner => Role::Owner(match post.mark {
            Some(Mark::Seen) => Delivery::Seen,
            Some(Mark::Done) => Delivery::Done,
            _ => Delivery::Accepted,
        }),
        PostKind::Answer | PostKind::Other => Role::Assistant,
        PostKind::Notice => Role::Notice,
        PostKind::Question => Role::Question,
        PostKind::Lane => Role::Lane,
    }
}

fn digest(post: &Post) -> u64 {
    let mut hasher = DefaultHasher::new();
    post.text.hash(&mut hasher);
    post.title.hash(&mut hasher);
    format!("{:?}{:?}", post.kind, post.mark).hash(&mut hasher);
    post.question
        .as_ref()
        .map(|q| format!("{:?}{}", q.state, q.options.len()))
        .hash(&mut hasher);
    post.files.len().hash(&mut hasher);
    post.thread.hash(&mut hasher);
    hasher.finish()
}

const fn label(role: Role) -> (&'static str, &'static str) {
    match role {
        Role::Owner(_) => ("message owner", "나"),
        Role::Assistant => ("message", "Cataly"),
        Role::Notice => ("message notice", "알림"),
        Role::Question => ("message question", "질문"),
        Role::Lane => ("message lane", "Lane"),
    }
}

fn mark(document: &Document, row: &Element, delivery: Delivery) {
    let Some(label) = row.first_element_child() else {
        return;
    };
    if let Ok(Some(old)) = label.query_selector(".message-delivery") {
        old.remove();
    }
    match delivery.marker() {
        Some((state, text)) => {
            drop(row.set_attribute("data-delivery", state));
            if let Ok(marker) = document.create_element("span") {
                marker.set_class_name("message-delivery");
                // The leading space keeps "나 전송 중" apart in copied and spoken text.
                marker.set_text_content(Some(&format!(" {text}")));
                drop(label.append_child(&marker));
            }
        }
        None => drop(row.remove_attribute("data-delivery")),
    }
}

impl Mount {
    fn element(&self, tag: &str, class: &str) -> Result<Element, JsValue> {
        let element = self.document.create_element(tag)?;
        element.set_class_name(class);
        Ok(element)
    }

    /// A row with a role label and one text paragraph.
    fn plain(&self, role: Role, text: &str, busy: bool) -> Result<(Element, Text), JsValue> {
        let (class, name) = label(role);
        let row = self.element("li", class)?;
        if busy {
            // The polite transcript announces the settled message once, not every rewrite.
            row.set_attribute("aria-busy", "true")?;
        }
        let head = self.element("p", "message-role")?;
        head.set_text_content(Some(name));
        row.append_child(&head)?;
        let paragraph = self.element("p", "message-text")?;
        let node = self.document.create_text_node(text);
        paragraph.append_child(&node)?;
        row.append_child(&paragraph)?;
        if let Role::Owner(delivery) = role {
            mark(&self.document, &row, delivery);
        }
        Ok((row, node))
    }

    fn post(&self, post: &Post) -> Result<(Element, Text), JsValue> {
        let role = role(post);
        let (row, node) = self.plain(role, &post.text, false)?;
        let head = row
            .first_element_child()
            .ok_or_else(|| JsValue::from_str("row without label"))?;
        if post.created_ms > 0 {
            let time = self.element("time", "message-time")?;
            time.set_text_content(Some(&format!(" {}", clock(post.created_ms))));
            head.append_child(&time)?;
        }
        if let Some(title) = post.title.as_deref().filter(|t| !t.trim().is_empty()) {
            let heading = self.element("p", "message-title")?;
            heading.set_text_content(Some(title));
            row.insert_before(&heading, head.next_sibling().as_ref())?;
        }
        if !post.files.is_empty() {
            let files = self.element("div", "chips")?;
            for file in &post.files {
                let button = self.element("button", "chip")?;
                button.set_attribute("type", "button")?;
                button.set_attribute("data-act", "file")?;
                button.set_attribute("data-file-post", &post.id.to_string())?;
                button.set_attribute("data-file-index", &file.index.to_string())?;
                button.set_text_content(Some(&format!(
                    "첨부 받기: {} ({})",
                    file.name,
                    size_text(file.bytes)
                )));
                files.append_child(&button)?;
            }
            row.append_child(&files)?;
        }
        if let Some(question) = &post.question {
            let choices = self.element("div", "chips")?;
            let open = question.state == QuestionState::Open;
            for (at, option) in question.options.iter().take(OPTIONS_MAX).enumerate() {
                let number = at + 1;
                let button = self.element("button", "chip")?;
                button.set_attribute("type", "button")?;
                button.set_attribute("data-act", "option")?;
                button.set_attribute("data-question", &question.id)?;
                button.set_attribute("data-option", &number.to_string())?;
                let recommended = question
                    .recommended
                    .is_some_and(|r| usize::try_from(r).is_ok_and(|r| r == at || r == number));
                let mark = if recommended { " (추천)" } else { "" };
                button.set_text_content(Some(&format!("{number}. {option}{mark}")));
                if !open {
                    button.set_attribute("disabled", "")?;
                }
                choices.append_child(&button)?;
            }
            if !open {
                let state = self.element("span", "chip-note")?;
                state.set_text_content(Some(question_state(question.state)));
                choices.append_child(&state)?;
            }
            row.append_child(&choices)?;
        }
        if let Some(thread) = post.thread.as_deref().filter(|t| crate::ops::valid_room(t)) {
            let button = self.element("button", "chip")?;
            button.set_attribute("type", "button")?;
            button.set_attribute("data-act", "room")?;
            button.set_attribute("data-room", thread)?;
            button.set_text_content(Some("Lane 스레드 열기"));
            let row_buttons = self.element("div", "chips")?;
            row_buttons.append_child(&button)?;
            row.append_child(&row_buttons)?;
        }
        Ok((row, node))
    }
}

pub(crate) const fn question_state(state: QuestionState) -> &'static str {
    match state {
        QuestionState::Open => "답변 대기",
        QuestionState::Answered => "답변함",
        QuestionState::Chosen => "선택됨",
        QuestionState::Withdrawn => "철회됨",
        QuestionState::Other => "종료됨",
    }
}

/// `bytes` in the largest whole unit.
pub(crate) fn size_text(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{} KB", bytes.div_ceil(1024)),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

/// Local date and time of `ms`, in Korean.
#[cfg(target_arch = "wasm32")]
pub(crate) fn clock(ms: i64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let date = web_sys::js_sys::Date::new(&JsValue::from_f64(ms as f64));
    let options = web_sys::js_sys::Object::new();
    for (key, value) in [
        ("month", "numeric"),
        ("day", "numeric"),
        ("hour", "2-digit"),
        ("minute", "2-digit"),
    ] {
        drop(web_sys::js_sys::Reflect::set(
            &options,
            &key.into(),
            &value.into(),
        ));
    }
    String::from(date.to_locale_string("ko-KR", &options))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn clock(ms: i64) -> String {
    format!("{ms}")
}
