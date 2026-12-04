//! The call sheet uses the credential already accepted by the room connection. Opening it is read-only.
use super::{View, node};
use crate::link::{Cmd, Connection};
use crate::voice::{Voice, VoiceView};
use futures_channel::mpsc::Sender;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use web_sys::wasm_bindgen::{JsValue, UnwrapThrowExt};
use web_sys::{Document, HtmlButtonElement, HtmlDialogElement, HtmlElement, HtmlInputElement};

pub(super) struct CallUi {
    open: HtmlButtonElement,
    panel: HtmlDialogElement,
    status: HtmlElement,
    offer: HtmlElement,
    consent_field: HtmlElement,
    consent: HtmlInputElement,
    consent_text: HtmlElement,
    start: HtmlButtonElement,
    end: HtmlButtonElement,
    refresh: HtmlButtonElement,
    notes: HtmlElement,
    notes_empty: HtmlElement,
    token: RefCell<Option<String>>,
    generation: Cell<u64>,
    handle: RefCell<Option<Rc<Voice>>>,
    available: Cell<bool>,
    drawn_notes: RefCell<Vec<String>>,
}

impl CallUi {
    pub(super) fn new(doc: &Document) -> Result<Self, JsValue> {
        Ok(Self {
            open: node(doc, "voice-open")?,
            panel: node(doc, "voice")?,
            status: node(doc, "voice-status")?,
            offer: node(doc, "voice-offer")?,
            consent_field: node(doc, "voice-consent-field")?,
            consent: node(doc, "voice-consent")?,
            consent_text: node(doc, "voice-consent-text")?,
            start: node(doc, "voice-start")?,
            end: node(doc, "voice-end")?,
            refresh: node(doc, "voice-refresh")?,
            notes: node(doc, "voice-notes")?,
            notes_empty: node(doc, "voice-notes-empty")?,
            token: RefCell::default(),
            generation: Cell::default(),
            handle: RefCell::default(),
            available: Cell::default(),
            drawn_notes: RefCell::default(),
        })
    }

    pub(super) fn connection(&self, paired: bool, connection: Connection) {
        self.open.set_hidden(!paired);
        let offline = connection != Connection::Connected;
        self.open.set_disabled(offline);
        if offline && self.token.borrow_mut().take().is_some() {
            self.close();
            if self.panel.open() {
                self.panel.close();
            }
        }
    }

    fn close(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        if let Some(call) = self.handle.borrow_mut().take() {
            call.close();
        }
        self.available.set(false);
        self.consent.set_checked(false);
        self.start.set_disabled(true);
        self.drawn_notes.borrow_mut().clear();
        self.notes.set_text_content(None);
    }

    fn connect(self: &Rc<Self>) {
        let Some(token) = self.token.borrow().clone() else {
            return;
        };
        self.close();
        self.show(&VoiceView {
            status: "음성 설정과 통화 노트를 확인하는 중이에요.".into(),
            notes_pending: true,
            ..VoiceView::default()
        });
        let generation = self.generation.get();
        let target = Rc::downgrade(self);
        let voice = Voice::open(
            token,
            Rc::new(move |view| {
                if let Some(ui) = target.upgrade()
                    && ui.panel.open()
                    && ui.generation.get() == generation
                {
                    ui.show(view);
                }
            }),
        );
        self.handle.replace(Some(Rc::new(voice)));
    }

    fn show(&self, view: &VoiceView) {
        self.status.set_text_content(Some(&view.status));
        self.offer.set_text_content(view.offer.as_deref());
        self.offer.set_hidden(view.offer.is_none());
        let ready =
            view.can_start && view.offer.is_some() && !view.starting && !view.live && !view.closed;
        self.available.set(ready);
        self.consent_field.set_hidden(!ready);
        self.consent.set_checked(false);
        self.consent_text.set_text_content(Some(if view.other_call {
            "다른 창의 통화를 종료하고, 표시된 공급자와 비용 한도로 이 창에서 통화하는 데 동의합니다."
        } else { "표시된 공급자와 비용 한도로 마이크를 사용해 통화하는 데 동의합니다." }));
        self.start.set_text_content(Some(if view.other_call {
            "기존 통화를 교체하고 시작"
        } else {
            "마이크 켜고 통화 시작"
        }));
        self.start.set_hidden(!ready);
        self.start.set_disabled(true);
        self.end.set_hidden(!view.starting && !view.live);
        self.end.set_text_content(Some(if view.starting {
            "시작 취소"
        } else {
            "통화 종료"
        }));
        self.refresh.set_hidden(view.starting || view.live);
        if view.closed {
            self.handle.borrow_mut().take();
        }
        let notes_status = if view.notes_pending {
            Some("통화 노트를 읽는 중이에요.")
        } else {
            view.notes_error.as_deref().or_else(|| view.notes.is_empty().then_some("저장된 통화 노트가 없어요."))
        };
        self.notes_empty.set_text_content(notes_status);
        let mut previous = self.drawn_notes.borrow_mut();
        if *previous != view.notes {
            self.notes.set_text_content(None);
            let doc = self.notes.owner_document().unwrap_throw();
            for text in &view.notes {
                let row = doc.create_element("li").unwrap_throw();
                row.set_text_content(Some(text));
                self.notes.append_child(&row).unwrap_throw();
            }
            previous.clone_from(&view.notes);
        }
    }
}

impl View {
    pub(crate) fn voice_authenticated(&self, token: &str) {
        self.calls.token.replace(Some(token.to_owned()));
    }

    pub(super) fn bind_calls(
        self: &Rc<Self>,
        sender: &Rc<RefCell<Sender<Cmd>>>,
    ) -> Result<(), JsValue> {
        self.on(&self.calls.open, "click", sender, |v, _, _| {
            if v.calls.panel.show_modal().is_ok() {
                v.calls.connect();
            }
        })?;
        self.on(&self.calls.panel, "close", sender, |v, _, _| {
            if !v.calls.panel.open() {
                v.calls.close();
            }
        })?;
        if let Some(window) = self
            .calls
            .panel
            .owner_document()
            .and_then(|doc| doc.default_view())
        {
            self.on(&window, "pagehide", sender, |v, _, _| {
                v.calls.close();
                if v.calls.panel.open() {
                    v.calls.panel.close();
                }
            })?;
        }
        self.on(&self.calls.consent, "change", sender, |v, _, _| {
            v.calls
                .start
                .set_disabled(!v.calls.available.get() || !v.calls.consent.checked());
        })?;
        self.on(&self.calls.start, "click", sender, |v, _, _| {
            if v.calls.available.replace(false) && v.calls.consent.checked() {
                v.calls.start.set_disabled(true);
                v.calls.consent.set_checked(false);
                let handle = v.calls.handle.borrow().clone();
                if let Some(call) = handle {
                    call.start();
                }
            }
        })?;
        self.on(&self.calls.end, "click", sender, |v, _, _| {
            let handle = v.calls.handle.borrow().clone();
            if let Some(call) = handle {
                call.stop();
            }
        })?;
        self.on(&self.calls.refresh, "click", sender, |v, _, _| {
            let handle = v.calls.handle.borrow().clone();
            if let Some(call) = handle {
                call.refresh();
            } else {
                v.calls.connect();
            }
        })?;
        Ok(())
    }
}
