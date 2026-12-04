use super::{Section, Stage};
use crate::ops::Call;
use web_sys::wasm_bindgen::UnwrapThrowExt;
use web_sys::{Element, HtmlSelectElement};

#[derive(Default)]
pub(super) struct Drawn {
    targets: Vec<(String, String)>,
    choices: Option<Vec<String>>,
}

impl Section {
    pub(super) fn draw(&self) {
        let state = self.state.borrow();
        let pending = state.pending();
        self.target.set_disabled(!state.connected || pending);
        self.reload.set_disabled(!state.connected || pending);
        let selected = state.lane.as_deref().unwrap_or_default();
        let mut targets = vec![(String::new(), "Lead".into())];
        targets.extend(state.lanes.iter().map(|lane| (lane.key.clone(), lane.label.clone())));
        if let Some(key) = &state.lane
            && state.selected_lane().is_none()
        {
            targets.push((key.clone(), format!("Lane · {key} (실행 중 아님)")));
        }
        let mut drawn = self.drawn.borrow_mut();
        if drawn.targets != targets {
            self.target.set_text_content(None);
            for (value, label) in &targets {
                option(&self.target, value, label);
            }
            self.target.set_value(selected);
            drawn.targets = targets;
        }
        let offer = match &state.stage {
            Stage::Ready(offer) | Stage::Review { offer, .. } => Some(offer),
            Stage::Unread | Stage::Pending { .. } => None,
        };
        self.form.set_hidden(offer.is_none());
        self.current.set_hidden(offer.is_none());
        if let Some(offer) = offer {
            let current = offer.models.current.as_deref().unwrap_or_default();
            text(&self.current, &format!("현재 모델: {current}"));
            if drawn.choices.as_ref() != Some(&offer.models.options) {
                let prior = self.suggestion.value();
                self.suggestion.set_text_content(None);
                option(&self.suggestion, "", "직접 입력");
                for choice in &offer.models.options {
                    option(&self.suggestion, choice, choice);
                }
                if offer.models.options.contains(&prior) {
                    self.suggestion.set_value(&prior);
                }
                drawn.choices = Some(offer.models.options.clone());
            }
        } else {
            text(&self.current, "");
        }
        self.manual_field.set_hidden(!self.suggestion.value().is_empty());
        self.review.set_disabled(!state.connected || !matches!(state.stage, Stage::Ready(_)));
        let confirming = if let Stage::Review {
            call: Call::SetModel { handle, session_id, selector, .. },
            ..
        } = &state.stage
        {
            let label = state.selected_lane().map_or("Lead", |lane| lane.label.as_str());
            text(&self.confirmation_detail, &format!("대상: {label}\n핸들: {handle}\n세션: {session_id}\n선택: {selector}"));
            true
        } else {
            text(&self.confirmation_detail, "");
            false
        };
        self.confirmation.set_hidden(!confirming);
        self.apply.set_disabled(!confirming || !state.connected);
        let (failed, status) = if !state.connected {
            state.notice.as_ref().filter(|(failed, _)| *failed).map_or(
                (false, "허브에 다시 연결한 뒤 모델을 확인하세요."),
                |(_, message)| (true, message.as_str()),
            )
        } else if let Some((failed, message)) = &state.notice {
            (*failed, message.as_str())
        } else {
            (false, match &state.stage {
                Stage::Pending { call: Call::SetModel { .. }, .. } => "선택한 세션의 모델 변경을 확인하는 중이에요.",
                Stage::Pending { .. } => "선택한 세션의 모델 목록을 읽는 중이에요.",
                Stage::Unread => "모델 목록을 읽어 현재 세션을 확인해 주세요.",
                Stage::Ready(_) | Stage::Review { .. } => "",
            })
        };
        self.status.toggle_attribute_with_force("data-error", failed).unwrap_throw();
        text(&self.status, status);
    }
}

fn option(select: &HtmlSelectElement, value: &str, label: &str) {
    let doc = select.owner_document().unwrap_throw();
    let item = doc.create_element("option").unwrap_throw();
    item.set_attribute("value", value).unwrap_throw();
    item.set_text_content(Some(label));
    select.append_child(&item).unwrap_throw();
}

fn text(element: &Element, value: &str) {
    if element.text_content().as_deref().unwrap_or_default() != value {
        element.set_text_content(Some(value));
    }
}
