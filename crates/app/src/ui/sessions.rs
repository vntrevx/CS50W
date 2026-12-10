//! The session rail and native transcript. Web inbox posts remain an internal delivery ledger.

mod actions;

use super::node;
use crate::link::{Connection, LeadState, Workspace};
use crate::sessions::{Catalog, Id, Role, Sessions};
use std::cell::RefCell;
use web_sys::wasm_bindgen::{JsCast, JsValue};
use web_sys::{Document, Element, HtmlButtonElement, HtmlDialogElement, HtmlElement};

pub(super) struct SessionView {
    panel: HtmlElement,
    list: HtmlElement,
    create: HtmlButtonElement,
    refresh: HtmlButtonElement,
    more: HtmlButtonElement,
    status: HtmlElement,
    notice: HtmlElement,
    section: HtmlElement,
    viewport: HtmlElement,
    resume: HtmlButtonElement,
    history_refresh: HtmlButtonElement,
    history: HtmlElement,
    history_status: HtmlElement,
    context: HtmlElement,
    dialog: HtmlDialogElement,
    dialog_target: HtmlElement,
    dialog_identity: HtmlElement,
    dialog_description: HtmlElement,
    dialog_status: HtmlElement,
    cancel: HtmlButtonElement,
    hide: HtmlButtonElement,
    delete: HtmlButtonElement,
    confirm_delete: HtmlButtonElement,
    rendered: RefCell<Rendered>,
    management: RefCell<Option<Management>>,
}

#[derive(Default)]
struct Rendered {
    catalog: Option<Catalog>,
    catalog_generation: u64,
    selected: Option<Id>,
    can_change: bool,
    connected: bool,
    history_generation: u64,
}

struct Management {
    id: Id,
    confirming_delete: bool,
    submitted: bool,
}

impl SessionView {
    pub(super) fn new(document: &Document) -> Result<Self, JsValue> {
        let section: HtmlElement = node(document, "session-view")?;
        let viewport = section.parent_element()
            .ok_or_else(|| JsValue::from_str("OMP 세션의 대화 영역이 없어요."))?
            .dyn_into()?;
        Ok(Self {
            panel: node(document, "sessions-panel")?,
            list: node(document, "sessions-list")?,
            create: node(document, "session-create")?,
            refresh: node(document, "session-refresh")?,
            more: node(document, "session-more")?,
            status: node(document, "sessions-status")?,
            notice: node(document, "sessions-notice")?,
            section,
            viewport,
            resume: node(document, "session-resume")?,
            history_refresh: node(document, "session-history-refresh")?,
            history: node(document, "session-history")?,
            history_status: node(document, "session-history-status")?,
            context: node(document, "session-context")?,
            dialog: node(document, "session-manage")?,
            dialog_target: node(document, "session-manage-target")?,
            dialog_identity: node(document, "session-manage-identity")?,
            dialog_description: node(document, "session-manage-description")?,
            dialog_status: node(document, "session-manage-status")?,
            cancel: node(document, "session-cancel")?,
            hide: node(document, "session-hide")?,
            delete: node(document, "session-delete")?,
            confirm_delete: node(document, "session-confirm-delete")?,
            rendered: RefCell::new(Rendered::default()),
            management: RefCell::new(None),
        })
    }

    pub(super) fn render(&self, workspace: &Workspace, title: &HtmlElement) {
        let w = &workspace.sessions;
        let connected = workspace.connection == Connection::Connected;
        let can_change = connected && w.can_change() && !workspace.sending;
        let mut rendered = self.rendered.borrow_mut();
        let switched = rendered.selected != w.selected;
        let redraw = rendered.catalog_generation != w.catalog_generation || switched || (rendered.catalog.is_some() && w.catalog.is_none());
        self.panel.set_hidden(!workspace.paired);
        disabled(&self.create, !can_change);
        disabled(&self.refresh, !connected || w.unsupported || w.list_reading || w.changing.is_some());
        self.more.set_hidden(w.catalog.as_ref().is_none_or(|catalog| catalog.next.is_none()));
        disabled(&self.more, !connected || w.list_reading || w.list_error.is_some() || w.changing.is_some());
        let status = if let Some(label) = w.changing {
            format!("{label} 요청을 처리하고 있어요.")
        } else {
            match (connected, w.list_error.as_deref(), w.catalog.as_ref()) {
                (false, _, _) => "연결되면 세션 목록을 확인할 수 있어요.",
                (true, Some(error), _) => error,
                (true, None, None) => "세션 목록을 불러오고 있어요.",
                (true, None, Some(_)) if w.active_disagrees() && w.list_reading => "바뀐 활성 세션을 확인하고 있어요.",
                (true, None, Some(_)) if w.active_disagrees() => "활성 세션이 바뀌었어요. 목록을 다시 읽어 주세요.",
                (true, None, Some(list)) if list.sessions.is_empty() => "표시할 세션이 없어요. 새 세션을 만들 수 있어요.",
                (true, None, Some(_)) => "",
            }.to_owned()
        };
        set_status(&self.status, &status, connected && w.list_error.is_some());
        set_text(&self.notice, w.action_notice.as_deref().unwrap_or_default());
        if redraw {
            self.draw_list(w);
            rendered.catalog.clone_from(&w.catalog);
            rendered.catalog_generation = w.catalog_generation;
        }
        if redraw || rendered.can_change != can_change || rendered.connected != connected {
            if let Ok(buttons) = self.list.query_selector_all("button") {
                for i in 0..buttons.length() {
                    if let Some(button) = buttons.item(i).and_then(|node| node.dyn_into::<Element>().ok()) {
                        let view = button.get_attribute("data-session-action").as_deref() == Some("open");
                        disabled(&button, if view { !connected } else { !can_change });
                    }
                }
            }
            rendered.can_change = can_change;
            rendered.connected = connected;
        }
        if let Some(id) = &w.selected {
            set_text(title, w.title(id));
        }
        if switched {
            let active_view = w.selected.is_some();
            self.section.set_hidden(!active_view);
            drop(self.viewport.toggle_attribute_with_force("data-omp-session", active_view));
            rendered.selected.clone_from(&w.selected);
        }
        if let Some(id) = &w.selected {
            let active = w.selected_is_active();
            let context = if !active && (w.list_error.is_some() || w.active_disagrees()) {
                "활성 세션을 확인할 때까지 기록만 볼 수 있어요."
            } else if !active {
                "지금은 기록만 보고 있어요. 메시지를 보내려면 ‘이 세션에서 계속’을 눌러 주세요."
            } else if workspace.sending {
                "요청을 보내고 있어요. 저장된 메시지는 기록에 표시돼요."
            } else if workspace.messages.awaiting_reply() {
                "OMP 응답을 기다리고 있어요."
            } else {
                ""
            };
            set_text(&self.context, context);
            self.resume.set_hidden(active && !matches!(workspace.lead, LeadState::Stopped | LeadState::Unavailable));
            disabled(&self.resume, !can_change || !w.knows(id));
            drop(self.resume.set_attribute("data-session", id.as_str()));
            disabled(&self.history_refresh, !connected || w.history_reading);
        }
        if rendered.history_generation != w.history_generation {
            let append = rendered.history_generation.wrapping_add(1) == w.history_generation;
            self.draw_archive(w, switched, append);
            rendered.history_generation = w.history_generation;
        }
        let transcript_status = match (w.history_error.as_deref(), w.archive.as_ref()) {
            (Some(error), _) => error,
            (None, None) if connected => "OMP 대화 기록을 불러오고 있어요.",
            (None, None) => "다시 연결한 뒤 대화 기록을 확인해 주세요.",
            (None, Some(archive)) if archive.truncated && archive.messages.is_empty() => {
                "웹에서 이 기록을 미리볼 수 없어요. 전체 기록은 OMP에서 확인할 수 있어요."
            }
            (None, Some(archive)) if archive.truncated => "최근 대화만 표시돼요. 전체 기록은 OMP에서 확인할 수 있어요.",
            (None, Some(archive)) if archive.messages.is_empty() => "아직 대화 기록이 없어요.",
            (None, Some(_)) => "",
        };
        set_status(&self.history_status, transcript_status, w.history_error.is_some());
        let management = self.management.borrow();
        if let Some(target) = management.as_ref().filter(|_| self.dialog.open()) {
            let present = w.knows(&target.id);
            if !present && w.changing.is_none() {
                self.dialog.close();
                drop(self.create.focus());
            } else {
                let disabled = !can_change || !present;
                self.hide.set_disabled(disabled);
                self.delete.set_disabled(disabled);
                self.confirm_delete.set_disabled(disabled);
                set_text(&self.cancel, if target.submitted { "닫기" } else { "취소" });
                if target.submitted {
                    set_text(&self.dialog_status, if w.changing.is_some() {
                        "요청을 처리하고 있어요. 창을 닫아도 요청은 계속돼요."
                    } else {
                        w.action_notice.as_deref().unwrap_or_default()
                    });
                }
            }
        }
    }

    fn draw_list(&self, w: &Sessions) {
        let Some(document) = self.list.owner_document() else { return };
        let active_element = document.active_element();
        let focus = active_element.as_ref().and_then(|el| {
            Some((el.get_attribute("data-session")?, el.get_attribute("data-session-action")?))
        }).filter(|_| active_element.as_ref().is_some_and(|el| self.list.contains(Some(el))));
        let scroll = self.list.scroll_top();
        self.list.set_text_content(None);
        let Some(list) = &w.catalog else { return };
        for entry in &list.sessions {
            let Ok(row) = document.create_element("li") else { return };
            let Ok(open) = document.create_element("button") else { return };
            let Ok(manage) = document.create_element("button") else { return };
            let Ok(name) = document.create_element("span") else { return };
            name.set_class_name("session-name");
            name.set_text_content(Some(entry.title()));
            drop(open.append_child(&name));
            let active = (list.active.as_ref() == Some(&entry.id)).then_some("활성 세션");
            for metadata in [entry.project.as_deref(), active].into_iter().flatten() {
                let Ok(detail) = document.create_element("span") else { return };
                detail.set_class_name("session-meta");
                detail.set_text_content(Some(metadata));
                drop(open.append_child(&detail));
            }
            if w.selected.as_ref() == Some(&entry.id) {
                drop(open.set_attribute("aria-current", "true"));
            }
            open.set_class_name("room");
            manage.set_class_name("room session-row-menu");
            manage.set_text_content(Some("관리"));
            drop(manage.set_attribute("aria-label", &format!("{} 세션 관리", entry.title())));
            drop(manage.set_attribute("aria-haspopup", "dialog"));
            drop(manage.set_attribute("aria-controls", "session-manage"));
            for (button, action) in [(&open, "open"), (&manage, "manage")] {
                drop(button.set_attribute("type", "button"));
                drop(button.set_attribute("data-session", entry.id.as_str()));
                drop(button.set_attribute("data-session-action", action));
                drop(row.append_child(button));
            }
            drop(self.list.append_child(&row));
            if let Some((id, action)) = &focus && id == entry.id.as_str() {
                let button = if action == "open" { &open } else { &manage };
                if let Some(button) = button.dyn_ref::<HtmlElement>() {
                    drop(button.focus());
                }
            }
        }
        if let Some((id, _)) = focus {
            if !list.sessions.iter().any(|entry| entry.id.as_str() == id) {
                drop(self.create.focus());
            }
        } else {
            self.list.set_scroll_top(scroll);
        }
    }

    fn draw_archive(&self, w: &Sessions, switched: bool, append: bool) {
        let scroll_top = self.viewport.scroll_top();
        let follow_bottom = switched || self.history.child_element_count() == 0
            || self.viewport.scroll_height().saturating_sub(self.viewport.client_height())
                .saturating_sub(scroll_top) < 44;
        let first = w.archive_append_from.filter(|_| append && !switched).unwrap_or(0);
        if first == 0 {
            self.history.set_text_content(None);
        }
        let Some(document) = self.history.owner_document() else { return };
        if let Some(archive) = &w.archive {
            for message in archive.messages.iter().skip(first) {
                let Ok(row) = document.create_element("li") else { return };
                let Ok(role) = document.create_element("p") else { return };
                let Ok(text) = document.create_element("p") else { return };
                let (style, label) = match message.role {
                    Role::User => ("message owner", "나"),
                    Role::Assistant => ("message", "OMP"),
                };
                row.set_class_name(style);
                role.set_class_name("message-role");
                role.set_text_content(Some(label));
                text.set_class_name("message-text");
                text.set_text_content(Some(&message.text));
                drop(row.append_child(&role));
                drop(row.append_child(&text));
                drop(self.history.append_child(&row));
            }
        }
        if follow_bottom {
            self.viewport.set_scroll_top(self.viewport.scroll_height());
        } else {
            self.viewport.set_scroll_top(scroll_top);
        }
    }
}

fn disabled(button: &Element, disabled: bool) {
    drop(button.set_attribute("aria-disabled", if disabled { "true" } else { "false" }));
}

fn set_text(element: &Element, text: &str) {
    if element.text_content().as_deref() != Some(text) {
        element.set_text_content(Some(text));
    }
}

fn set_status(element: &Element, text: &str, error: bool) {
    set_text(element, text);
    drop(element.toggle_attribute_with_force("data-error", error));
}
