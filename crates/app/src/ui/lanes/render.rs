mod detail;

use super::LaneUi;
use crate::lane_board::{Action, Category, Kind, LaneBoard, Snapshot, State, Summary};
use crate::link::{Connection, Workspace};
use web_sys::wasm_bindgen::JsCast;
use web_sys::wasm_bindgen::UnwrapThrowExt;
use web_sys::{Document, Element};

impl LaneUi {
    pub(in crate::ui) fn render(&self, workspace: &Workspace) {
        let board = &workspace.lanes;
        let connected = workspace.connection == Connection::Connected;
        self.connected.set(connected);
        self.writing.set(board.writing);
        self.opener.set_hidden(!workspace.paired);
        if !workspace.paired && self.panel.open() {
            self.panel.close();
        }
        if !workspace.paired {
            drop(self.create.source.borrow_mut().take());
            drop(self.create.request_id.borrow_mut().take());
            self.create.form.reset();
            self.note.set_value("");
            self.list_drawn.set(None);
            self.detail_drawn.set(None);
            self.seen_open.set(0);
            self.seen_open_rejection.set(0);
            self.receipt.set_text_content(None);
            drop(self.focus_detail.borrow_mut().take());
            return;
        }
        self.refresh.set_disabled(!connected || board.writing);
        self.render_pages(board, connected && !board.writing);
        self.reconnect.set_hidden(workspace.connection != Connection::Offline);
        let can_create = connected && board.loaded && !board.writing;
        self.can_create.set(can_create);
        self.create.fields.toggle_attribute_with_force("disabled", !can_create).unwrap_throw();
        let status = if !connected {
            Some("허브에 다시 연결하면 최신 작업 상태를 확인할 수 있어요.")
        } else {
            board.status.as_deref().or_else(|| (!board.loaded).then_some("작업 목록을 읽는 중이에요."))
        };
        stable_text(&self.status, status);
        stable_text(&self.outcome, board.outcome.as_deref());
        if board.open_rejected != self.seen_open_rejection.replace(board.open_rejected) {
            drop(self.create.request_id.borrow_mut().take());
        }
        let doc = self.panel.owner_document().unwrap_throw();
        if board.open_version != self.seen_open.replace(board.open_version) {
            self.create.form.reset();
            drop(self.create.request_id.borrow_mut().take());
            drop(self.create.source.borrow_mut().take());
            self.show_board();
            self.receipt.set_text_content(None);
            if let Some(thread) = &board.opened_thread {
                let link = thread_link(&doc, &self.receipt, thread, "방금 연 Lane 스레드");
                if self.panel.open() {
                    drop(link.unchecked_into::<web_sys::HtmlElement>().focus());
                }
            }
        } else if board.opened_thread.is_none() {
            self.receipt.set_text_content(None);
        }
        if self.list_drawn.replace(Some(board.list_version)) != Some(board.list_version) {
            self.draw_list(&doc, board);
        }
        if self.detail_drawn.replace(Some(board.detail_version)) != Some(board.detail_version) {
            self.draw_detail(&doc, board);
        }
        if let Some(detail) = &board.detail
            && self.focus_detail.borrow().as_ref() == Some(&detail.lane.target.id)
            && self.panel.open()
        {
            drop(self.focus_detail.borrow_mut().take());
            if let Some(title) = self.detail.query_selector("#lane-detail-title").unwrap_throw() {
                drop(title.unchecked_into::<web_sys::HtmlElement>().focus());
            }
        }
        let interactive = connected && board.fresh && !board.writing;
        self.note.set_disabled(!interactive);
        let controls = self.action_buttons.children();
        for index in 0..controls.length() {
            if let Some(button) = controls.item(index) {
                button.toggle_attribute_with_force("disabled", !interactive).unwrap_throw();
            }
        }
    }

    fn render_pages(&self, board: &LaneBoard, enabled: bool) {
        for (tab, category) in [
            (&self.active, Category::Active),
            (&self.queued, Category::Queued),
            (&self.archived, Category::Archived),
        ] {
            attr(tab, "aria-pressed", if board.pages.category == category { "true" } else { "false" });
            tab.set_disabled(!enabled);
        }
        let has_previous = board.pages.has_previous();
        let has_next = board.snapshot.as_ref().is_some_and(|page| page.next.is_some());
        self.pages.set_hidden(!has_previous && !has_next);
        self.previous.set_hidden(!has_previous);
        self.next.set_hidden(!has_next);
        self.previous.set_disabled(!enabled || !board.loaded);
        self.next.set_disabled(!enabled || !board.loaded);
    }

    fn draw_detail(&self, doc: &Document, board: &LaneBoard) {
        self.action_buttons.set_text_content(None);
        let mut shown = self.shown_actions.borrow_mut();
        shown.clear();
        let target = board.detail.as_ref().map(|detail| &detail.lane.target);
        let mut previous = self.target.borrow_mut();
        if previous.as_ref().map(|target| &target.id) != target.map(|target| &target.id) {
            self.note.set_value("");
            self.detail.set_text_content(None);
        }
        *previous = target.cloned();
        self.actions.set_hidden(true);
        if let Some(detail) = &board.detail {
            detail::show(doc, &self.detail, detail);
            if !detail.lane.actions.is_empty() {
                self.actions.set_hidden(false);
                self.note_field.set_hidden(!detail.lane.actions.iter().copied().any(Action::asks_note));
                for (index, action) in detail.lane.actions.iter().enumerate() {
                    let button = button(doc, &self.action_buttons, action_label(*action));
                    attr(&button, "data-lane-action", &index.to_string());
                }
                shown.clone_from(&detail.lane.actions);
            }
        }
    }

    fn draw_list(&self, doc: &Document, board: &LaneBoard) {
        self.list.set_text_content(None);
        if let Some(snapshot) = &board.snapshot {
            show_list(doc, &self.list, board, snapshot);
        }
        self.workers.set_text_content(None);
        self.repos.set_text_content(None);
        if let Some(snapshot) = &board.snapshot {
            for worker in &snapshot.workers {
                let status = if worker.online { "온라인" } else { "오프라인" };
                let option = add(doc, &self.workers, "option", "", Some(status));
                attr(&option, "value", &worker.name);
            }
            for repo in &snapshot.repos {
                let option = add(doc, &self.repos, "option", "", None);
                attr(&option, "value", repo);
            }
        }
    }
}

fn show_list(doc: &Document, parent: &Element, board: &LaneBoard, snapshot: &Snapshot) {
    if snapshot.lanes.is_empty() && snapshot.queued.is_empty() {
        let message = match board.pages.category {
            Category::Active => "이 페이지에 열린 작업이 없어요. 대화의 원래 요청에서 Lane을 열 수 있어요.",
            Category::Queued => "이 페이지에 대기 중인 작업이 없어요.",
            Category::Archived => "이 페이지에 보관된 작업이 없어요.",
        };
        add(doc, parent, "p", "lane-meta", Some(message));
    }
    let groups = [
        ("실행 중", &[State::Starting, State::Running][..]),
        ("검수 및 보완", &[State::Claimed, State::Rejected, State::Closing][..]),
        ("보류 및 복구", &[State::Held][..]),
        ("그 외 상태", &[State::Unknown, State::Pending][..]),
        ("보관된 작업", &[State::Closed][..]),
    ];
    show_group(doc, parent, board, "대기열", snapshot.queued.iter());
    for (label, states) in groups {
        show_group(doc, parent, board, label, snapshot.lanes.iter().filter(|row| states.contains(&row.state)));
    }
    if !snapshot.workers.is_empty() {
        let section = add(doc, parent, "section", "lane-group", None);
        add(doc, &section, "h3", "", Some("원격 워커"));
        let list = add(doc, &section, "ul", "", None);
        for worker in &snapshot.workers {
            let status = if worker.online { "온라인" } else { "오프라인" };
            add(doc, &list, "li", "lane-row", Some(&format!("{} · {status}", worker.name)));
        }
    }
}

fn show_group<'a>(doc: &Document, parent: &Element, board: &LaneBoard, label: &str, rows: impl Iterator<Item = &'a Summary>) {
    let mut rows = rows.peekable();
    if rows.peek().is_none() { return }
    let section = add(doc, parent, "section", "lane-group", None);
    add(doc, &section, "h3", "", Some(label));
    let list = add(doc, &section, "ul", "", None);
    for lane in rows {
        let id = &lane.target.id;
        let row = add(doc, &list, "li", "lane-row", None);
        let select = button(doc, &row, &format!("{} · {}", lane.title, id.key));
        attr(&select, "data-lane-key", &id.key);
        attr(&select, "data-lane-kind", match id.kind { Kind::Lane => "lane", Kind::Queued => "queued" });
        attr(&select, "aria-controls", "lanes-detail");
        attr(&select, "aria-expanded", if board.selected.as_ref() == Some(id) { "true" } else { "false" });
        let status = state_label(lane.state);
        let worker = worker_label(lane);
        add(doc, &row, "p", "lane-meta", Some(&format!("{status} · {worker}")));
    }
}


fn thread_link(doc: &Document, parent: &Element, room: &str, label: &str) -> Element {
    let link = button(doc, parent, label);
    attr(&link, "data-lane-jump", "");
    attr(&link, "data-lane-thread", room);
    link
}


fn worker_label(lane: &Summary) -> String {
    match &lane.worker {
        Some(name) if lane.worker_online => format!("{name} 온라인"),
        Some(name) => format!("{name} 오프라인"),
        None => "로컬 워커".into(),
    }
}

const fn state_label(state: State) -> &'static str {
    match state {
        State::Starting => "시작 중",
        State::Running => "진행 중",
        State::Held => "보류",
        State::Claimed => "검수 대기",
        State::Rejected => "보완 필요",
        State::Closing => "종료 중",
        State::Closed => "닫힘",
        State::Pending => "대기 중",
        State::Unknown => "알 수 없음",
    }
}

const fn action_label(action: Action) -> &'static str {
    match action {
        Action::Interrupt => "현재 응답 중단",
        Action::Pause => "일시정지",
        Action::Resume => "재개",
        Action::Reopen => "작업 다시 열기",
        Action::Check => "자동 검사 실행",
        Action::Review => "검수 승인 및 닫기",
        Action::Object => "완료 주장에 이의 제기",
        Action::Repair => "같은 세션에 보완 지시",
        Action::Start => "대기 작업 시작",
        Action::Cancel => "대기 취소",
    }
}

fn add(doc: &Document, parent: &Element, tag: &str, class: &str, text: Option<&str>) -> Element {
    let element = doc.create_element(tag).unwrap_throw();
    if !class.is_empty() { element.set_class_name(class); }
    if text.is_some() { element.set_text_content(text); }
    parent.append_child(&element).unwrap_throw();
    element
}

fn button(doc: &Document, parent: &Element, label: &str) -> Element {
    let element = add(doc, parent, "button", "action secondary", Some(label));
    attr(&element, "type", "button");
    element
}

fn attr(element: &Element, name: &str, value: &str) {
    element.set_attribute(name, value).unwrap_throw();
}

fn stable_text(element: &Element, text: Option<&str>) {
    if element.text_content().as_deref().unwrap_or_default() != text.unwrap_or_default() {
        element.set_text_content(text);
    }
}
