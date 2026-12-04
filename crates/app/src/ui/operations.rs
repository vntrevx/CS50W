//! The owner operations dialog reuses the connected room socket. Only its visible pane is polled.
mod alerts;
mod models;
mod overview;

use super::{View, events::action_target, node};
use crate::link::{Cmd, Connection, Workspace};
use crate::ops::Call;
use futures_channel::mpsc::Sender;
use std::{cell::{Cell, RefCell}, rc::Rc};
use web_sys::wasm_bindgen::{JsValue, UnwrapThrowExt};
use web_sys::{Document, Event, HtmlButtonElement, HtmlDialogElement, HtmlElement};

#[derive(Clone, Copy, Eq, PartialEq)]
enum Pane { Overview, Alerts, Models }

pub(super) struct Operations {
    open: HtmlButtonElement,
    panel: HtmlDialogElement,
    tabs: HtmlElement,
    status: HtmlElement,
    overview: overview::Section,
    alerts: alerts::Section,
    models: models::Section,
    selected: Cell<Pane>,
    last_poll: Cell<f64>,
}

impl Operations {
    pub(super) fn new(doc: &Document) -> Result<Self, JsValue> {
        Ok(Self { open:node(doc,"operations-open")?, panel:node(doc,"operations")?, tabs:node(doc,"ops-tabs")?,
            status:node(doc,"ops-status")?, overview:overview::Section::new(doc)?, alerts:alerts::Section::new(doc)?, models:models::Section::new(doc)?, selected:Cell::new(Pane::Overview), last_poll:Cell::default() })
    }
    pub(super) fn render(&self, workspace: &Workspace) {
        self.open.set_hidden(!workspace.paired);
        if !workspace.paired && self.panel.open() { self.panel.close(); }
        if !self.panel.open() || self.selected.get() != Pane::Models {
            self.models.observe(workspace);
        }
        if !self.panel.open() {return;}
        let offline = workspace.connection != Connection::Connected;
        let status = if offline { Some("허브에 다시 연결한 뒤 운영 상태를 확인하세요.") } else { workspace.board.notice.as_ref().map(|(_,s)| s.as_str()) };
        if self.status.text_content().as_deref().unwrap_or("") != status.unwrap_or("") { self.status.set_text_content(status); }
        match self.selected.get() { Pane::Overview => self.overview.render(workspace), Pane::Alerts => self.alerts.render(workspace), Pane::Models => self.models.render(workspace) }
    }
    fn select(&self, pane:Pane) {
        if self.selected.get() == Pane::Models && pane != Pane::Models { self.models.leave(); }
        self.selected.set(pane);
        let doc=self.panel.owner_document().unwrap_throw();
        for (tab,id) in [(Pane::Overview,"overview"),(Pane::Alerts,"alerts"),(Pane::Models,"models")] {
            let active=tab==pane;
            let section: HtmlElement=node(&doc,&format!("op-{id}")).unwrap_throw();
            section.set_hidden(!active);
            self.tabs.query_selector(&format!("[data-ops-tab='{id}']")).unwrap_throw().unwrap_throw()
                .set_attribute("aria-pressed",if active {"true"} else {"false"}).unwrap_throw();
        }
    }
}

impl View {
    pub(crate) fn ops_visible(&self)->bool { self.ops.panel.open() && self.ops.panel.owner_document().is_some_and(|doc| !doc.hidden()) }
    pub(crate) fn ops_reads(&self, explicit:bool, board:&crate::board::Board)->Vec<Call> {
        if !self.ops_visible() { return Vec::new(); }
        let now=web_sys::js_sys::Date::now();
        if !explicit && now-self.ops.last_poll.get()<15_000.0 {return Vec::new();}
        self.ops.last_poll.set(now);
        match self.ops.selected.get() {
            Pane::Overview => {
                let mut calls=vec![Call::Panel, Call::Jobs, Call::InboxStatus];
                if explicit { calls.extend([Call::Health, Call::Limits]); }
                calls
            }
            Pane::Alerts => vec![Call::Alerts { before:board.feed.before }],
            Pane::Models => vec![Call::Lanes],
        }
    }
    pub(super) fn bind_ops(self:&Rc<Self>,sender:&Rc<RefCell<Sender<Cmd>>>) -> Result<(),JsValue> {
        self.on(&self.ops.open,"click",sender,Self::open_ops)?;
        self.on(&self.ops.tabs,"click",sender,Self::ops_tab)?;
        self.on(&self.ops.panel,"close",sender,|view,_,_| view.ops.models.leave())?;
        self.bind_overview(sender)?;
        self.bind_alerts(sender)?;
        self.bind_models(sender)
    }
    fn open_ops(&self,sender:&mut Sender<Cmd>,_:Event) {
        if self.ops.panel.show_modal().is_err(){return;}
        self.ops.select(Pane::Overview);
        self.request_ops(sender);
    }
    fn ops_tab(&self,sender:&mut Sender<Cmd>,event:Event) {
        let Some(button)=action_target(&event,"button[data-ops-tab]") else{return;};
        let pane=match button.get_attribute("data-ops-tab").as_deref(){Some("overview")=>Pane::Overview,Some("alerts")=>Pane::Alerts,Some("models")=>Pane::Models,_=>return};
        self.ops.select(pane);
        self.request_ops(sender);
        if pane==Pane::Models { self.ops.models.refresh(sender); }
    }
    fn request_ops(&self,sender:&mut Sender<Cmd>) {
        if sender.try_send(Cmd::RefreshOps).is_err(){self.ops.status.set_text_content(Some("허브에 새로고침 요청을 보내지 못했어요."));}
    }
}
