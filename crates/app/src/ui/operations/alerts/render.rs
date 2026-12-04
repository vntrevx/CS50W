use super::Section;
use crate::alerts_page::{Alert, AlertEvent, AlertState, AlertsPage};
use crate::link::{Connection, Workspace};
use crate::ops::{Call, PostRef};
use crate::transcript::clock;
use web_sys::wasm_bindgen::{JsCast, UnwrapThrowExt};
use web_sys::{Document, Element, HtmlElement};

impl Section {
    pub(in crate::ui) fn render(&self, workspace: &Workspace) {
        let board = &workspace.board;
        let page = board.feed.page.as_ref();
        let connected = workspace.connection == Connection::Connected;
        let old_before = self.before.replace(board.feed.before);
        let muted_until = page.and_then(|p| p.muted_until_ms);
        let mute_working = board.is_working(&Call::Mute { minutes: 0 });
        self.refresh.set_disabled(!connected);
        self.digest.set_disabled(!connected || page.is_none());
        self.newest.set_hidden(board.feed.before.is_none());
        self.newest.set_disabled(!connected);
        self.older.set_hidden(page.and_then(|p| p.next).is_none());
        self.older.set_disabled(!connected);
        self.mute.set_hidden(muted_until.is_some());
        self.mute.set_disabled(!connected || page.is_none() || mute_working);
        self.unmute.set_hidden(muted_until.is_none());
        self.unmute.set_disabled(!connected || mute_working);

        let status = if !connected {
            Some("연결이 복구되면 알림을 확인할 수 있어요.")
        } else {
            match page {
                None => Some("알림을 아직 받지 못했어요."),
                Some(p) if p.notices.is_empty() => Some("이 페이지에 알림이 없어요."),
                Some(_) => None,
            }
        };
        stable(&self.status, status);
        let mut previous = self.page.borrow_mut();
        if previous.as_ref() != page {
            self.draw_page(previous.as_ref(), page);
            *previous = page.cloned();
        }
        if old_before != board.feed.before {
            drop(self.title.focus());
        }
        let buttons = self.list.query_selector_all("button[data-alert-ref]").unwrap_throw();
        for i in 0..buttons.length() {
            let button: Element = buttons.item(i).unwrap_throw().unchecked_into();
            let marking = button.get_attribute("data-alert-action").as_deref() == Some("mark");
            let working = marking && button.get_attribute("data-alert-ref").as_deref()
                .and_then(PostRef::parse).is_some_and(|post| board.is_working(&Call::AlertRead { post }));
            let already_read = button.has_attribute("data-alert-read");
            button.set_attribute("aria-disabled", if !connected || working || already_read { "true" } else { "false" }).unwrap_throw();
        }
    }

    fn draw_page(&self, previous: Option<&AlertsPage>, page: Option<&AlertsPage>) {
        let mut mute_status = "알림 설정을 아직 받지 못했어요.".into();
        let mut suppressed = None;
        let mut events: &[AlertEvent] = &[];
        let mut notices: &[Alert] = &[];
        if let Some(page) = page {
            mute_status = page.muted_until_ms.map_or_else(
                || "대화방 알림을 받는 중이에요.".into(),
                |at| format!("{}까지 대화방 알림을 잠시 껐어요.", clock(at)),
            );
            self.mute.set_text_content(Some(&format!("{}분간 알림 끄기", page.default_mute_minutes)));
            if page.suppressed_active != 0 {
                suppressed = Some(format!("대화방에 게시되지 않은 활성 경보가 {}개 있어요. 알림을 꺼도 최근 이벤트는 확인할 수 있어요.", page.suppressed_active));
            }
            events = &page.recent;
            notices = &page.notices;
        }
        stable(&self.mute_status, Some(&mute_status));
        self.suppressed.set_hidden(suppressed.is_none());
        stable(&self.suppressed, suppressed.as_deref());
        self.recent.set_hidden(events.is_empty());
        let doc = self.pane.owner_document().unwrap_throw();
        if previous.map(|p| p.recent.as_slice()) != Some(events) {
            self.events.set_text_content(None);
            for event in events {
                let li = doc.create_element("li").unwrap_throw();
                li.set_text_content(Some(&format!("{} · {}", clock(event.at_ms), event.text)));
                self.events.append_child(&li).unwrap_throw();
            }
        }
        if previous.map(|p| p.notices.as_slice()) != Some(notices) {
            self.draw_notices(&doc, notices);
        }
        self.update_digest(page);
    }

    fn draw_notices(&self, doc: &Document, notices: &[Alert]) {
        let focus_id = doc.active_element().filter(|node| self.list.contains(Some(node)))
            .map(|node| node.id()).filter(|id| !id.is_empty());
        self.list.set_text_content(None);
        for alert in notices {
            let item = element(doc, &self.list, "li", "approval-card", None);
            item.set_attribute("data-notice-state", state_key(alert.state)).unwrap_throw();
            item.set_attribute("data-notice-read", if alert.read { "true" } else { "false" }).unwrap_throw();
            element(doc, &item, "h4", "approval-title", Some(&alert.text));
            let read_state = if alert.read { "읽음" } else { "읽지 않음" };
            let state = match alert.state {
                AlertState::Notice => "공지",
                AlertState::Active => "진행 중",
                AlertState::Resolved | AlertState::Resolution => "해제됨",
            };
            let meta = format!("{} · {} · {state} · {read_state}", alert.room, clock(alert.at_ms));
            element(doc, &item, "p", "approval-origin", Some(&meta));
            let actions = element(doc, &item, "div", "approvals-controls", None);
            let reference = alert.reference().wire();
            for (action, label) in [("jump", "원문 대화방 열기"), ("mark", "읽음 표시")] {
                let btn = element(doc, &actions, "button", "action secondary", Some(label));
                btn.set_id(&format!("op-alert-{action}-{}", alert.id));
                for (key, value) in [("type", "button"), ("data-alert-action", action), ("data-alert-ref", reference.as_str())] {
                    btn.set_attribute(key, value).unwrap_throw();
                }
                if action == "mark" && alert.read {
                    btn.set_attribute("data-alert-read", "").unwrap_throw();
                }
            }
        }
        if let Some(id) = focus_id {
            if let Some(button) = doc.get_element_by_id(&id) {
                drop(button.unchecked_into::<HtmlElement>().focus());
            } else {
                drop(self.title.focus());
            }
        }
    }

    pub(super) fn update_digest(&self, page: Option<&AlertsPage>) {
        if self.digest_content.hidden() {
            return;
        }
        let Some(page) = page else {
            self.digest_content.set_hidden(true);
            self.digest.set_attribute("aria-expanded", "false").unwrap_throw();
            stable(&self.digest_content, None);
            return;
        };
        let unread = page.notices.iter().filter(|alert| !alert.read).count();
        let active = page.notices.iter().filter(|alert| alert.state == AlertState::Active).count();
        let resolved = page.notices.iter().filter(|alert| alert.state == AlertState::Resolution).count();
        let mut digest = format!("이 페이지: 알림 {}개 · 읽지 않음 {unread}개 · 진행 중 {active}개 · 해제 알림 {resolved}개.", page.notices.len());
        if let Some(event) = page.recent.first() {
            digest.push_str(&format!(" 최근 이벤트 {}개 중 마지막: {}.", page.recent.len(), event.text));
        }
        stable(&self.digest_content, Some(&digest));
    }
}

fn element(doc: &Document, parent: &Element, tag: &str, class: &str, text: Option<&str>) -> Element {
    let el = doc.create_element(tag).unwrap_throw();
    el.set_class_name(class);
    el.set_text_content(text);
    parent.append_child(&el).unwrap_throw();
    el
}

fn stable(el: &Element, text: Option<&str>) {
    if el.text_content().as_deref().unwrap_or("") != text.unwrap_or("") {
        el.set_text_content(text);
    }
}

fn state_key(state: AlertState) -> &'static str {
    match state {
        AlertState::Notice => "notice",
        AlertState::Active => "active",
        AlertState::Resolved => "resolved",
        AlertState::Resolution => "resolution",
    }
}
