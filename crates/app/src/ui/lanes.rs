//! The owner lane dialog. Only app-created controls dispatch typed workspace commands.

mod create;
mod render;

use super::{View, events::action_target, node};
use crate::lane_board::{Action, Category, Identity, Kind, LaneIntent, Target};
use crate::link::{Act, Cmd};
use crate::ops::PostRef;
use futures_channel::mpsc::Sender;
use std::{cell::{Cell, RefCell}, rc::Rc};
use web_sys::wasm_bindgen::JsValue;
use web_sys::{Document, Element, Event, HtmlButtonElement, HtmlDialogElement, HtmlElement, HtmlFormElement, HtmlInputElement, HtmlTextAreaElement};

pub(super) struct LaneUi {
    opener: HtmlButtonElement,
    panel: HtmlDialogElement,
    board: HtmlElement,
    refresh: HtmlButtonElement,
    tabs: HtmlElement,
    active: HtmlButtonElement,
    queued: HtmlButtonElement,
    archived: HtmlButtonElement,
    pages: HtmlElement,
    previous: HtmlButtonElement,
    next: HtmlButtonElement,
    reconnect: HtmlButtonElement,
    status: HtmlElement,
    outcome: HtmlElement,
    receipt: HtmlElement,
    list: HtmlElement,
    detail: HtmlElement,
    actions: HtmlElement,
    action_buttons: HtmlElement,
    note_field: HtmlElement,
    note: HtmlTextAreaElement,
    workers: Element,
    repos: Element,
    create: Create,
    target: RefCell<Option<Target>>,
    shown_actions: RefCell<Vec<Action>>,
    connected: Cell<bool>,
    writing: Cell<bool>,
    can_create: Cell<bool>,
    list_drawn: Cell<Option<u64>>,
    detail_drawn: Cell<Option<u64>>,
    focus_detail: RefCell<Option<Identity>>,
    seen_open: Cell<u64>,
    seen_open_rejection: Cell<u64>,
}

struct Create {
    form: HtmlFormElement,
    fields: HtmlElement,
    back: HtmlButtonElement,
    source_label: HtmlElement,
    source: RefCell<Option<PostRef>>,
    request_id: RefCell<Option<String>>,
    key: HtmlInputElement,
    title: HtmlInputElement,
    task: HtmlTextAreaElement,
    path: HtmlInputElement,
    repo: HtmlInputElement,
    worker: HtmlInputElement,
}

impl LaneUi {
    pub(super) fn new(doc: &Document) -> Result<Self, JsValue> {
        Ok(Self {
            opener: node(doc, "lanes-open")?,
            panel: node(doc, "lanes")?,
            board: node(doc, "lanes-board")?,
            refresh: node(doc, "lanes-refresh")?,
            tabs: node(doc, "lanes-tabs")?,
            active: node(doc, "lanes-active")?,
            queued: node(doc, "lanes-queued")?,
            archived: node(doc, "lanes-archived")?,
            pages: node(doc, "lanes-pages")?,
            previous: node(doc, "lanes-previous")?,
            next: node(doc, "lanes-next")?,
            reconnect: node(doc, "lanes-reconnect")?,
            status: node(doc, "lanes-status")?,
            outcome: node(doc, "lanes-outcome")?,
            receipt: node(doc, "lanes-receipt")?,
            list: node(doc, "lanes-list")?,
            detail: node(doc, "lanes-detail")?,
            actions: node(doc, "lanes-actions")?,
            action_buttons: node(doc, "lanes-action-buttons")?,
            note_field: node(doc, "lanes-note-field")?,
            note: node(doc, "lanes-note")?,
            workers: node(doc, "lanes-workers")?,
            repos: node(doc, "lanes-repos")?,
            create: Create {
                form: node(doc, "lanes-create")?,
                fields: node(doc, "lanes-create-fields")?,
                back: node(doc, "lanes-back")?,
                source_label: node(doc, "lanes-source")?,
                source: RefCell::new(None),
                request_id: RefCell::default(),
                key: node(doc, "lanes-key")?,
                title: node(doc, "lanes-name")?,
                task: node(doc, "lanes-task")?,
                path: node(doc, "lanes-path")?,
                repo: node(doc, "lanes-repo")?,
                worker: node(doc, "lanes-worker")?,
            },
            target: RefCell::default(),
            shown_actions: RefCell::default(),
            connected: Cell::default(),
            writing: Cell::default(),
            can_create: Cell::default(),
            list_drawn: Cell::default(),
            detail_drawn: Cell::default(),
            focus_detail: RefCell::default(),
            seen_open: Cell::default(),
            seen_open_rejection: Cell::default(),
        })
    }

    fn send(&self, sender: &mut Sender<Cmd>, cmd: Cmd) -> bool {
        if sender.try_send(cmd).is_err() {
            self.status.set_text_content(Some("요청을 보내지 못했어요. 다시 시도해 주세요."));
            return false;
        }
        true
    }

    fn show_board(&self) {
        self.create.form.set_hidden(true);
        self.board.set_hidden(false);
    }
}

impl View {
    pub(crate) fn lanes_visible(&self) -> bool {
        self.lanes.panel.open()
    }

    pub(super) fn bind_lanes(self: &Rc<Self>, sender: &Rc<RefCell<Sender<Cmd>>>) -> Result<(), JsValue> {
        self.on(&self.lanes.opener, "click", sender, Self::open_lanes)?;
        self.on(&self.lanes.refresh, "click", sender, Self::refresh_lane_board)?;
        self.on(&self.lanes.tabs, "click", sender, Self::lane_category)?;
        self.on(&self.lanes.pages, "click", sender, Self::lane_page)?;
        self.on(&self.lanes.reconnect, "click", sender, Self::reconnect_lanes)?;
        self.on(&self.lanes.list, "click", sender, Self::select_lane)?;
        self.on(&self.lanes.detail, "click", sender, Self::jump_from_lane)?;
        self.on(&self.lanes.receipt, "click", sender, Self::jump_from_lane)?;
        self.on(&self.lanes.action_buttons, "click", sender, Self::apply_lane)?;
        self.on(&self.lanes.create.back, "click", sender, Self::open_lanes)?;
        self.on(&self.lanes.create.form, "input", sender, Self::edit_lane_form)?;
        self.on(&self.lanes.create.form, "submit", sender, Self::create_lane)?;
        self.on(&self.lanes.panel, "close", sender, Self::close_lanes)
    }

    fn open_lanes(&self, sender: &mut Sender<Cmd>, event: Event) {
        self.lanes.show_board();
        if !self.lanes.panel.open() && self.lanes.panel.show_modal().is_err() {
            return;
        }
        self.refresh_lane_board(sender, event);
    }

    fn refresh_lane_board(&self, sender: &mut Sender<Cmd>, _: Event) {
        if self.lanes.connected.get() {
            self.lanes.send(sender, Cmd::Lane(LaneIntent::Refresh));
        }
    }

    fn lane_category(&self, sender: &mut Sender<Cmd>, event: Event) {
        let Some(button) = action_target(&event, "button[data-lane-category]") else { return };
        let category = match button.get_attribute("data-lane-category").as_deref() {
            Some("active") => Category::Active,
            Some("archived") => Category::Archived,
            Some("queued") => Category::Queued,
            _ => return,
        };
        self.lanes.send(sender, Cmd::Lane(LaneIntent::Category(category)));
    }

    fn lane_page(&self, sender: &mut Sender<Cmd>, event: Event) {
        let Some(button) = action_target(&event, "button[data-lane-page]") else { return };
        let intent = match button.get_attribute("data-lane-page").as_deref() {
            Some("previous") => LaneIntent::Previous,
            Some("next") => LaneIntent::Next,
            _ => return,
        };
        self.lanes.send(sender, Cmd::Lane(intent));
    }

    fn reconnect_lanes(&self, sender: &mut Sender<Cmd>, _: Event) {
        self.lanes.send(sender, Cmd::Reconnect);
    }


    fn close_lanes(&self, _: &mut Sender<Cmd>, _: Event) {
        self.lanes.show_board();
    }

    fn select_lane(&self, sender: &mut Sender<Cmd>, event: Event) {
        if !self.lanes.connected.get() { return }
        let Some(button) = action_target(&event, "button[data-lane-key]") else { return };
        let (Some(key), Some(kind)) = (button.get_attribute("data-lane-key"), button.get_attribute("data-lane-kind")) else { return };
        let kind = if kind == "queued" { Kind::Queued } else { Kind::Lane };
        let id = Identity { key, kind };
        if self.lanes.send(sender, Cmd::Lane(LaneIntent::Select(id.clone()))) {
            *self.lanes.focus_detail.borrow_mut() = Some(id);
        }
    }

    fn jump_from_lane(&self, sender: &mut Sender<Cmd>, event: Event) {
        let Some(button) = action_target(&event, "button[data-lane-jump]") else { return };
        let cmd = if let Some(room) = button.get_attribute("data-lane-thread").filter(|room| crate::ops::valid_room(room)) {
            Cmd::Room(room)
        } else if let Some(source) = button.get_attribute("data-lane-source").as_deref().and_then(PostRef::parse) {
            Cmd::Act(Act::Source(source))
        } else {
            return;
        };
        if self.lanes.send(sender, cmd) {
            self.lanes.panel.close();
        }
    }

    fn apply_lane(&self, sender: &mut Sender<Cmd>, event: Event) {
        let lane = &self.lanes;
        if !lane.connected.get() || lane.writing.get() {
            return;
        }
        let Some(index) = action_target(&event, "button[data-lane-action]")
            .and_then(|button| button.get_attribute("data-lane-action"))
            .and_then(|number| number.parse::<usize>().ok()) else { return };
        let Some(action) = lane.shown_actions.borrow().get(index).copied() else { return };
        let Some(target) = lane.target.borrow().clone() else { return };
        let note = if action.asks_note() {
            let note = lane.note.value().trim().to_owned();
            if note.is_empty() || note.len() > proto::web::NOTE_MAX {
                lane.status.set_text_content(Some("검수 의견 또는 보완 지시를 입력해 주세요 (2,000바이트 이하)."));
                drop(lane.note.focus());
                return;
            }
            Some(note)
        } else {
            None
        };
        lane.send(sender, Cmd::Lane(LaneIntent::Apply { target, action, note }));
    }

}

