//! The active room's composer, including file preparation before a write can leave the tab.

mod upload;

use super::node;
use crate::link::Cmd;
use crate::ops::{Draft, PostRef, SendMessage};
use crate::sessions::is_session_room;
use futures_channel::mpsc::Sender;
use futures_util::future::{AbortHandle, Abortable};
use std::{cell::RefCell, rc::Rc};
use upload::SelectedFile;
use web_sys::wasm_bindgen::JsValue;
use web_sys::{Document, HtmlButtonElement, HtmlElement, HtmlInputElement, HtmlTextAreaElement};

pub(super) struct Composer {
    pub(super) form: HtmlElement,
    pub(super) draft: HtmlTextAreaElement,
    pub(super) upload: HtmlInputElement,
    send: HtmlButtonElement,
    attach: HtmlButtonElement,
    files: HtmlElement,
    quote: HtmlElement,
    source: HtmlButtonElement,
    unquote: HtmlButtonElement,
    progress: HtmlElement,
    cancel: HtmlButtonElement,
    clear_restored: HtmlButtonElement,
    status: HtmlElement,
    state: RefCell<Composition>,
}

#[derive(Default)]
struct Composition {
    room: String,
    normal_draft: String,
    enabled: bool,
    files: Vec<SelectedFile>,
    quote: Option<(PostRef, String)>,
    reading: Option<AbortHandle>,
    sent: Option<String>,
    /// The unchanged draft of a submitted request, if known in this document.
    submitted_draft: Option<Draft>,
    /// A reload restores the identity of the files, but the user must reselect their bytes.
    restored: Option<Draft>,
    error: Option<String>,
    submitted: u64,
    finished: u64,
}

impl Composer {
    pub(super) fn new(document: &Document) -> Result<Self, JsValue> {
        Ok(Self {
            form: node(document, "composer")?,
            draft: node(document, "draft")?,
            upload: node(document, "upload-files")?,
            send: node(document, "send")?,
            attach: node(document, "attach-files")?,
            files: node(document, "composer-files")?,
            quote: node(document, "composer-quote")?,
            source: node(document, "composer-source")?,
            unquote: node(document, "composer-unquote")?,
            progress: node(document, "composer-progress")?,
            cancel: node(document, "cancel-upload")?,
            clear_restored: node(document, "clear-restored-draft")?,
            status: node(document, "composer-status")?,
            state: RefCell::new(Composition::default()),
        })
    }

    pub(super) fn render(&self, room: &str, enabled: bool, counters: (u64, u64)) {
        let mut state = self.state.borrow_mut();
        let changed_room = state.room != room;
        if changed_room {
            let discarded = state.quote.is_some() || !state.files.is_empty();
            self.clear_context(&mut state);
            match (is_session_room(&state.room), is_session_room(room)) {
                (false, true) => {
                    state.normal_draft = self.draft.value();
                    self.draft.set_value("");
                }
                (true, false) => self.draft.set_value(&std::mem::take(&mut state.normal_draft)),
                (true, true) => self.draft.set_value(""),
                (false, false) => {}
            }
            room.clone_into(&mut state.room);
            if discarded {
                state.error = Some("대화방을 바꿔 이전 방의 인용과 첨부를 지웠어요.".into());
            }
        }
        let settled = state.finished != counters.1;
        if settled && let Some(sent_room) = state.sent.take()
            && sent_room == room && state.submitted != counters.0
        {
            self.draft.set_value("");
            self.clear_context(&mut state);
        }
        (state.submitted, state.finished) = counters;
        if changed_room || settled || state.enabled != enabled {
            state.enabled = enabled;
            self.paint(&state);
        }
    }

    pub(super) fn restore(&self, draft: &Draft) {
        let mut state = self.state.borrow_mut();
        self.draft.set_value(&draft.text);
        state.quote = draft.reply_to.as_deref().and_then(PostRef::parse).map(|source| (source, String::new()));
        state.submitted_draft = Some(draft.clone());
        state.restored = (!draft.files.is_empty()).then(|| draft.clone());
        self.paint(&state);
    }

    pub(super) fn confirm(&self, draft: &Draft) {
        let mut state = self.state.borrow_mut();
        if state.submitted_draft.as_ref() == Some(draft) || state.restored.as_ref() == Some(draft) {
            self.draft.set_value("");
            self.clear_context(&mut state);
            self.paint(&state);
        }
    }

    pub(super) fn forget(&self) {
        let mut state = self.state.borrow_mut();
        state.normal_draft.clear();
        self.draft.set_value("");
        self.clear_context(&mut state);
        state.enabled = false;
        self.paint(&state);
    }

    pub(super) fn quote(&self, source: PostRef, preview: &str) {
        let mut state = self.state.borrow_mut();
        if state.room == source.room && !state.busy() {
            state.invalidate_draft();
            state.quote = Some((source, preview.trim().chars().take(72).collect()));
            self.paint(&state);
            drop(self.draft.focus());
        }
    }

    pub(super) fn input(&self) {
        let mut state = self.state.borrow_mut();
        state.invalidate_draft();
        self.paint_controls(&state);
    }

    pub(super) fn pick_files(&self) {
        let mut state = self.state.borrow_mut();
        if state.busy() {
            self.upload.set_value("");
            return;
        }
        if let Some(selected) = self.upload.files().filter(|files| files.length() > 0) {
            match upload::choose(&selected, &state.files) {
                Ok(files) => {
                    state.files.extend(files);
                    state.submitted_draft = None;
                    state.error = None;
                }
                Err(error) => state.error = Some(error),
            }
        }
        self.upload.set_value("");
        self.paint(&state);
    }

    pub(super) fn action(&self, id: &str, remove: Option<usize>) -> Option<Cmd> {
        let mut state = self.state.borrow_mut();
        match id {
            "composer-source" => return state.quote.as_ref().map(|(source, _)| {
                Cmd::Act(crate::link::Act::Source(source.clone()))
            }),
            "cancel-upload" => {
                if let Some(reading) = state.reading.take() {
                    reading.abort();
                    state.error = Some("파일 읽기를 취소했어요. 아무것도 보내지 않았어요.".into());
                    drop(self.draft.focus());
                }
            }
            _ if state.busy() => return None,
            "attach-files" => {
                self.upload.click();
                return None;
            }
            "composer-unquote" => {
                state.quote = None;
                state.invalidate_draft();
                drop(self.draft.focus());
            }
            "clear-restored-draft" => {
                self.draft.set_value("");
                self.clear_context(&mut state);
                drop(self.draft.focus());
            }
            _ => {
                if let Some(index) = remove.filter(|index| *index < state.files.len()) {
                    state.files.remove(index);
                    state.submitted_draft = None;
                    state.error = None;
                    drop(self.attach.focus());
                }
            }
        }
        self.paint(&state);
        None
    }

    pub(super) fn submit(self: &Rc<Self>, sender: &mut Sender<Cmd>) {
        let mut state = self.state.borrow_mut();
        let text = self.draft.value().trim().to_owned();
        if !state.can_send(&text) {
            return;
        }
        let draft = Draft { text, reply_to: state.quote.as_ref().map(|(source, _)| source.wire()), files: Vec::new() };
        let message = SendMessage { room: state.room.clone(), draft, encoded_files: Vec::new() };
        if state.files.is_empty() {
            self.queue(&mut state, sender, message);
            return;
        }
        let (abort, registration) = AbortHandle::new_pair();
        state.error = None;
        state.reading = Some(abort);
        self.paint(&state);
        let files = state.files.clone();
        let mut sender = sender.clone();
        let composer = Rc::clone(self);
        wasm_bindgen_futures::spawn_local(async move {
            if let Ok(result) = Abortable::new(upload::prepare(message, files), registration).await {
                let mut state = composer.state.borrow_mut();
                state.reading = None;
                match result {
                    Ok(message) if state.enabled => composer.queue(&mut state, &mut sender, message),
                    Ok(_) => state.error = Some("지금은 요청을 보낼 수 없어요. 연결 상태를 확인해 주세요.".into()),
                    Err(error) => state.error = Some(error),
                }
                composer.paint(&state);
            }
        });
    }

    fn queue(&self, state: &mut Composition, sender: &mut Sender<Cmd>, message: SendMessage) {
        if state.restored.as_ref().is_some_and(|draft| *draft != message.draft) {
            state.error = Some("이전 첨부와 파일 내용이 달라 보내지 않았어요. 같은 파일을 선택해 주세요.".into());
        } else {
            let draft = message.draft.clone();
            if sender.try_send(Cmd::Send(message)).is_ok() {
                state.sent = Some(state.room.clone());
                state.submitted_draft = Some(draft);
                state.error = None;
            } else {
                state.error = Some("요청을 대기열에 넣지 못했어요. 다시 시도해 주세요.".into());
            }
        }
        self.paint(state);
    }

    fn clear_context(&self, state: &mut Composition) {
        if let Some(reading) = state.reading.take() {
            reading.abort();
        }
        state.quote = None;
        state.files.clear();
        state.invalidate_draft();
    }

    fn paint(&self, state: &Composition) {
        self.paint_controls(state);
        self.paint_files(state);
    }

    fn paint_controls(&self, state: &Composition) {
        let busy = state.busy();
        self.send.set_disabled(!state.can_send(self.draft.value().trim()));
        self.send.set_text_content(Some(if state.sent.is_some() { "전송 중" } else { "보내기" }));
        self.draft.set_read_only(busy);
        self.attach.set_disabled(busy);
        self.unquote.set_disabled(busy);
        self.source.set_disabled(busy);
        self.quote.set_hidden(state.quote.is_none());
        if let Some((source, preview)) = &state.quote {
            self.source.set_text_content(Some(&if preview.is_empty() {
                format!("인용 #{}", source.id)
            } else {
                format!("인용 #{}: {preview}", source.id)
            }));
        }
        let status = if state.reading.is_some() {
            Some("보낼 파일을 읽고 있어요.")
        } else if let Some(error) = &state.error {
            Some(error.as_str())
        } else if state.restored.is_some() && state.sent.is_none() {
            Some("이전 요청을 다시 보내려면 같은 첨부 파일을 다시 선택해 주세요.")
        } else {
            None
        };
        self.status.set_text_content(status);
        self.progress.set_hidden(status.is_none());
        self.cancel.set_hidden(state.reading.is_none());
        self.clear_restored.set_hidden(state.restored.is_none() || busy);
    }

    fn paint_files(&self, state: &Composition) {
        self.files.set_hidden(state.files.is_empty());
        self.files.set_text_content(None);
        let Some(document) = self.files.owner_document() else { return };
        for (index, file) in state.files.iter().enumerate() {
            let (Ok(item), Ok(label), Ok(remove)) = (document.create_element("li"), document.create_element("span"), document.create_element("button")) else { return };
            label.set_text_content(Some(&format!("{} ({})", file.name, crate::transcript::size_text(u64::from(file.bytes)))));
            remove.set_class_name("chip");
            remove.set_text_content(Some("제거"));
            drop(remove.set_attribute("type", "button"));
            drop(remove.set_attribute("data-remove-file", &index.to_string()));
            drop(remove.set_attribute("aria-label", &format!("{} 첨부 제거", file.name)));
            if state.busy() {
                drop(remove.set_attribute("disabled", ""));
            }
            drop(item.append_child(&label));
            drop(item.append_child(&remove));
            drop(self.files.append_child(&item));
        }
    }
}

impl Composition {
    const fn busy(&self) -> bool {
        self.reading.is_some() || self.sent.is_some()
    }

    fn can_send(&self, text: &str) -> bool {
        self.enabled && !self.busy()
            && (!text.is_empty() || self.quote.is_some() || !self.files.is_empty())
            && self.restored.as_ref().is_none_or(|draft| self.files.len() == draft.files.len())
    }

    fn invalidate_draft(&mut self) {
        self.submitted_draft = None;
        self.restored = None;
        self.error = None;
    }
}
