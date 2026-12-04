//! Owner overview: read-only diagnostics and exact-target controls.

mod render;

use super::super::{View, events::action_target, node};
use crate::link::{Cmd, Connection, LeadState, Workspace};
use crate::ops::{Call, request_id};
use futures_channel::mpsc::Sender;
use std::{cell::{Cell, RefCell}, rc::Rc};
use web_sys::wasm_bindgen::{JsCast, JsValue, UnwrapThrowExt};
use web_sys::{Document, Element, Event, HtmlElement, HtmlInputElement};

pub(in crate::ui) struct Section {
    root: HtmlElement,
    host: Element,
    lead: Element,
    health: Element,
    inbox: Element,
    refresh: Element,
    start: Element,
    recovery: Element,
    jobs: Element,
    limits: Element,
    workers: Element,
    other_worker: Element,
    worker_name: HtmlInputElement,
    extra_checks: Element,
    connected: Cell<bool>,
    drawn: Cell<Option<(u64, LeadState, bool)>>,
}

impl Section {
    pub(in crate::ui) fn new(doc: &Document) -> Result<Self, JsValue> {
        let root: HtmlElement = node(doc, "op-overview")?;
        let summary = add(&root, "section", "approval-card", "")?;
        add(&summary, "h3", "approval-title", "호스트와 Lead")?;
        let host = add(&summary, "p", "approval-origin", "")?;
        let lead = add(&summary, "p", "approval-origin", "")?;
        let inbox = add(&summary, "p", "approval-origin", "")?;
        let health = add(&summary, "ul", "approvals-list", "")?;
        let controls = add(&summary, "div", "approvals-controls", "")?;
        let refresh = button(&controls, "refresh", "상태 새로고침")?;
        let start = button(&controls, "start", "Lead 시작")?;
        let recovery = button(&controls, "recovery", "보류·전달 복구 열기")?;
        start.set_attribute("aria-describedby", "op-lead-start-help")?;
        let start_help = add(&summary, "p", "approval-origin", "Lead 시작은 기존 대화를 유지합니다. 전달 여부가 불확실한 메시지는 복구 화면에서만 처리합니다.")?;
        start_help.set_id("op-lead-start-help");

        let jobs = block(&root, "예약 작업", "가벼운 로컬 진단만 시험 실행합니다. 그 밖의 작업은 설정만 미리 보고 명령을 실행하지 않습니다.")?;
        let limits = block(&root, "사용량과 한도", "허브가 이미 수집한 값만 표시합니다. 이 화면은 공급자에게 조회하거나 계정 설정을 변경하지 않습니다.")?;
        let workers_section = add(&root, "section", "approval-card", "")?;
        add(&workers_section, "h3", "approval-title", "워커")?;
        add(&workers_section, "p", "approval-origin", "가벼운 재확인은 연결 및 리소스 상태를 새로 읽습니다. 정밀 점검은 지정한 한 워커의 도구와 저장소 접근까지 확인합니다.")?;
        let workers = add(&workers_section, "div", "", "")?;
        let other_worker = add(&workers_section, "details", "approval-card", "")?;
        add(&other_worker, "summary", "approval-origin", "목록에 없는 워커 점검")?;
        let label = add(&other_worker, "label", "field", "허브에 등록된 워커 이름")?;
        let worker_name: HtmlInputElement = add(&label, "input", "token", "")?.dyn_into()?;
        worker_name.set_max_length(128);
        worker_name.set_autocomplete("off");
        let extra = add(&other_worker, "div", "approvals-controls", "")?;
        button(&extra, "other-check", "가벼운 재확인")?;
        button(&extra, "other-doctor", "정밀 점검")?;
        let extra_checks = add(&other_worker, "ul", "approvals-list", "")?;
        Ok(Self { root, host, lead, health, inbox, refresh, start, recovery, jobs, limits,
            workers, other_worker, worker_name, extra_checks, connected: Cell::default(), drawn: Cell::default() })
    }

    pub(in crate::ui) fn render(&self, workspace: &Workspace) {
        let online = workspace.connection == Connection::Connected;
        self.connected.set(online);
        let board = &workspace.board;
        let key = (board.changed.ops, workspace.lead, online);
        if self.drawn.replace(Some(key)) == Some(key) { return; }
        let focused = render::focus_target(&self.root);
        let allow_start = online
            && board.panel.as_ref().is_some_and(|panel| panel.lead_can_start)
            && matches!(workspace.lead, LeadState::Stopped | LeadState::Unavailable);
        self.start.toggle_attribute_with_force("hidden", !allow_start).unwrap_throw();
        disabled(&self.start, !allow_start || board.is_working(&Call::LeadStart));
        disabled(&self.refresh, !online);
        disabled(&self.recovery, !online);
        self.worker_name.set_disabled(!online);
        render::host(self, board);
        render::jobs(&self.jobs, board, online);
        render::limits(&self.limits, board);
        render::workers(self, board, online);
        self.other_worker.toggle_attribute_with_force("hidden", !board.panel.as_ref().is_some_and(|p| {
            u64::try_from(p.people.workers.len()).is_ok_and(|count| count < p.people.workers_total)
        })).unwrap_throw();
        render::restore_focus(&self.root, focused.as_ref());
    }
}

impl View {
    pub(in crate::ui) fn bind_overview(self: &Rc<Self>, sender: &Rc<RefCell<Sender<Cmd>>>) -> Result<(), JsValue> {
        self.on(&self.ops.overview.root, "click", sender, Self::overview_action)
    }

    fn overview_action(&self, sender: &mut Sender<Cmd>, event: Event) {
        let overview = &self.ops.overview;
        let Some(button) = action_target(&event, "button[data-overview]") else { return; };
        if !overview.connected.get() || button.has_attribute("disabled") { return; }
        let Some(action) = button.get_attribute("data-overview") else { return; };
        let call = match action.as_str() {
            "refresh" => { self.request_ops(sender); return; }
            "recovery" => {
                self.ops.panel.close();
                self.open_recovery(sender, event);
                return;
            }
            "start" => Call::LeadStart,
            "worker-check" | "worker-doctor" | "other-check" | "other-doctor" => {
                let name = button.get_attribute("data-target")
                    .unwrap_or_else(|| overview.worker_name.value().trim().to_owned());
                if action.ends_with("doctor") { Call::WorkerDoctor { name } } else { Call::WorkerCheck { name } }
            }
            "preview" | "enable" | "ack" | "disable" => {
                let Some(name) = button.get_attribute("data-target") else { return; };
                if action == "preview" { Call::JobPreview { name } } else {
                    let Some(request_id) = request_id() else {
                        self.ops.status.set_text_content(Some("요청 ID를 만들지 못했어요. 작업 일정은 변경하지 않았습니다."));
                        return;
                    };
                    if action == "disable" { Call::JobDisable { name, request_id } } else {
                        Call::JobEnable { name, ack: action == "ack", request_id }
                    }
                }
            }
            _ => return,
        };
        if let Err(reason) = call.checked() {
            self.ops.status.set_text_content(Some(&format!("요청을 보내지 않았어요. {reason}")));
            if action.starts_with("other-") { drop(overview.worker_name.focus()); }
            return;
        }
        if sender.try_send(Cmd::Ops(call)).is_err() {
            self.ops.status.set_text_content(Some("허브에 요청을 보내지 못했어요."));
            return;
        }
        if let Some(row) = button.parent_element() {
            let controls = row.query_selector_all("button[data-overview]").unwrap_throw();
            for i in 0..controls.length() {
                if let Some(control) = controls.item(i).and_then(|n| n.dyn_into::<Element>().ok()) {
                    if !matches!(control.get_attribute("data-overview").as_deref(), Some("refresh" | "recovery")) {
                        disabled(&control, true);
                    }
                }
            }
        }
    }
}

fn block(root: &Element, title: &str, description: &str) -> Result<Element, JsValue> {
    let block = add(root, "section", "approval-card", "")?;
    add(&block, "h3", "approval-title", title)?;
    add(&block, "p", "approval-origin", description)?;
    add(&block, "div", "", "")
}

fn add(parent: &Element, tag: &str, class: &str, text: &str) -> Result<Element, JsValue> {
    let node = parent.owner_document().unwrap_throw().create_element(tag)?;
    if !class.is_empty() { node.set_class_name(class); }
    if !text.is_empty() { node.set_text_content(Some(text)); }
    parent.append_child(&node)?;
    Ok(node)
}

fn button(parent: &Element, action: &str, label: &str) -> Result<Element, JsValue> {
    let button = add(parent, "button", "action secondary", label)?;
    button.set_attribute("type", "button")?;
    button.set_attribute("data-overview", action)?;
    Ok(button)
}

fn disabled(button: &Element, disabled: bool) {
    button.toggle_attribute_with_force("disabled", disabled).unwrap_throw();
}
