#[path = "approval_form_fields.rs"]
mod fields;

use super::{card_header, element, set_text};
use crate::approvals::{FormAnswer, FormCard, FormKind, FormList, Inbox};
use crate::link::Connection;
use fields::FieldView;
use std::cell::RefCell;
use web_sys::wasm_bindgen::{JsValue, UnwrapThrowExt};
use web_sys::{Document, Element, HtmlElement};

pub(in crate::ui) struct FormsView {
    pub(in crate::ui) list: HtmlElement,
    status: HtmlElement,
    local: HtmlElement,
    mounted: RefCell<Vec<CardView>>,
}

impl FormsView {
    pub(super) fn new(doc: &Document) -> Result<Self, JsValue> {
        use crate::ui::node;
        Ok(Self {
            list: node(doc, "owner-forms-list")?,
            status: node(doc, "owner-forms-status")?,
            local: node(doc, "owner-forms-local")?,
            mounted: RefCell::default(),
        })
    }

    pub(super) fn clear(&self) {
        self.list.set_text_content(None);
        self.mounted.borrow_mut().clear();
        self.status.remove_attribute("data-state").unwrap_throw();
        set_text(&self.status, "");
        set_text(&self.local, "");
        self.local.set_hidden(true);
    }

    pub(in crate::ui) fn response(&self, button: &Element) -> Option<(String, FormAnswer)> {
        let item = button.closest("[data-form-ticket]").unwrap_throw()?;
        let mounted = self.mounted.borrow();
        let card = mounted.iter().find(|card| card.item == item)?;
        if card.group.has_attribute("disabled") {
            return None;
        }
        let answer = match button.get_attribute("data-form-action").as_deref() {
            Some("cancel") => FormAnswer::Cancel,
            Some("yes") => FormAnswer::Confirm { confirmed: true },
            Some("no") => FormAnswer::Confirm { confirmed: false },
            Some("submit") => card.submit()?,
            Some(_) | None => return None,
        };
        Some((card.schema.ticket.clone(), answer))
    }

    pub(super) fn render(&self, connection: Connection, inbox: &Inbox) {
        let pending_form = inbox.pending_form();
        let (cards, local_only) = match (connection, inbox.forms()) {
            (Connection::Connected, FormList::Ready(list)) => (list.forms.as_slice(), list.local_only),
            _ => (&[][..], 0),
        };
        let (state, text) = match (connection, inbox.forms(), inbox.forms_refreshing()) {
            (Connection::Checking | Connection::Connecting, _, _) | (Connection::Connected, FormList::Unread, _)
            | (Connection::Connected, _, true) => ("loading", "질문을 불러오고 있어요.".to_owned()),
            (Connection::Offline | Connection::Unpaired, _, _) => ("offline", "연결되면 질문을 확인할 수 있어요.".to_owned()),
            (Connection::Connected, _, false) if pending_form.is_some() => ("pending", "답변을 보내고 있어요. 응답을 기다려 주세요.".to_owned()),
            (Connection::Connected, FormList::Failed, false) => ("error", "질문을 불러오지 못했어요. 새로고침하거나 OMP 세션에서 확인해 주세요.".to_owned()),
            (Connection::Connected, FormList::Ready(_), false) if cards.is_empty() && local_only == 0 =>
                ("empty", "웹에서 답할 수 있는 질문이 없어요. 작업이 응답을 기다린다면 해당 OMP 세션에서 확인해 주세요.".to_owned()),
            (Connection::Connected, FormList::Ready(_), false) if cards.is_empty() =>
                ("empty", "웹에서 답할 수 있는 질문이 없어요.".to_owned()),
            (Connection::Connected, FormList::Ready(_), false) => ("ready", format!("웹에서 답할 수 있는 질문 {}개", cards.len())),
        };
        self.status.set_attribute("data-state", state).unwrap_throw();
        set_text(&self.status, &text);
        self.local.set_hidden(local_only == 0);
        if local_only == 0 {
            set_text(&self.local, "");
        } else {
            set_text(&self.local, &format!("웹에서 표시할 수 없는 요청 {local_only}개는 해당 작업의 터미널이나 Cataly CLI에서 확인해 주세요."));
        }

        let mut mounted = self.mounted.borrow_mut();
        // Keep same-ticket, same-schema controls in the DOM so a read never overwrites a draft.
        let active = self.list.owner_document().unwrap_throw().active_element();
        let focus_inside = active.as_ref().is_some_and(|node| self.list.contains(Some(node.as_ref())));
        mounted.retain(|card| {
            if cards.contains(&card.schema) {
                return true;
            }
            card.item.remove();
            false
        });
        let can_edit = !inbox.forms_refreshing() && inbox.pending().is_none();
        if can_edit || !mounted.is_empty() {
            for (index, card) in (0u32..).zip(cards) {
                let view = if let Some(view) = mounted.iter().find(|view| view.schema == *card) {
                    view
                } else {
                    mounted.push(CardView::mount(&self.list, card));
                    mounted.last().unwrap_throw()
                };
                let at = self.list.children().item(index);
                if at.as_ref() != Some(&view.item) {
                    self.list.insert_before(&view.item, at.as_ref().map(AsRef::as_ref)).unwrap_throw();
                }
                view.group.toggle_attribute_with_force("disabled", !can_edit).unwrap_throw();
                view.item.toggle_attribute_with_force(
                    "data-pending",
                    pending_form == Some(card.ticket.as_str()),
                ).unwrap_throw();
            }
        }
        if focus_inside && (!can_edit || !active.as_ref().is_some_and(|node| self.list.contains(Some(node.as_ref())))) {
            self.status.focus().unwrap_throw();
        }
    }
}

struct CardView {
    schema: FormCard,
    item: Element,
    group: Element,
    fields: Vec<FieldView>,
    error: HtmlElement,
}

impl CardView {
    fn mount(list: &HtmlElement, card: &FormCard) -> Self {
        use web_sys::wasm_bindgen::JsCast;
        let doc = list.owner_document().unwrap_throw();
        let item = element(&doc, "li", "approval-card owner-form-card", "");
        item.set_attribute("data-form-ticket", &card.ticket).unwrap_throw();
        item.set_attribute("data-form-kind", match card.kind {
            FormKind::Ask => "ask",
            FormKind::Select => "select",
            FormKind::Confirm => "confirm",
            FormKind::Input => "input",
            FormKind::Editor => "editor",
            FormKind::Form => "form",
        }).unwrap_throw();
        card_header(
            &item,
            (card.owner, card.lane.as_deref(), card.room.as_deref()),
            ("h4", &card.title, &card.message),
        );
        let group = element(&doc, "fieldset", "owner-form-controls", "");
        let fields = card.fields.iter().enumerate().map(|(index, field)| {
            FieldView::mount(&group, field, &format!("owner-form-{}-{index}", card.ticket))
        }).collect();
        let error: HtmlElement = element(&doc, "p", "owner-form-error", "").unchecked_into();
        error.set_attribute("role", "status").unwrap_throw();
        group.append_child(&error).unwrap_throw();
        let actions = element(&doc, "div", "approval-actions", "");
        let buttons: &[(&str, &str, &str)] = if card.kind == FormKind::Confirm {
            &[("cancel", "요청 취소", "action secondary"), ("no", "아니요", "action secondary"), ("yes", "예", "action")]
        } else {
            &[("cancel", "요청 취소", "action secondary"), ("submit", "답변 보내기", "action")]
        };
        for (key, label, class) in buttons {
            let button = element(&doc, "button", class, label);
            button.set_attribute("type", "button").unwrap_throw();
            button.set_attribute("data-form-action", key).unwrap_throw();
            actions.append_child(&button).unwrap_throw();
        }
        group.append_child(&actions).unwrap_throw();
        item.append_child(&group).unwrap_throw();
        Self { schema: card.clone(), item, group, fields, error }
    }

    fn submit(&self) -> Option<FormAnswer> {
        let mut answers = Vec::with_capacity(self.fields.len());
        for (field, view) in self.schema.fields.iter().zip(&self.fields) {
            let answer = view.answer(field);
            if !field.accepts(&answer, self.schema.kind) {
                set_text(&self.error, &format!("‘{}’의 선택 또는 입력 조건을 확인해 주세요.", field.label));
                view.focus();
                return None;
            }
            answers.push(answer);
        }
        set_text(&self.error, "");
        Some(FormAnswer::Submit { fields: answers })
    }
}
