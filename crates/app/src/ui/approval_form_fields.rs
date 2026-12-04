use super::super::element;
use crate::approvals::{FieldAnswer, FieldKind, FormField};
use web_sys::wasm_bindgen::{JsCast, UnwrapThrowExt};
use web_sys::{Document, Element, HtmlElement, HtmlInputElement, HtmlTextAreaElement};

pub(super) struct FieldView {
    picks: Vec<HtmlInputElement>,
    text: Option<Text>,
}

enum Text {
    Input(HtmlInputElement),
    Area(HtmlTextAreaElement),
}

impl Text {
    fn value(&self) -> String {
        match self {
            Self::Input(input) => input.value(),
            Self::Area(area) => area.value(),
        }
    }

    fn control(&self) -> &HtmlElement {
        match self {
            Self::Input(input) => input.as_ref(),
            Self::Area(area) => area.as_ref(),
        }
    }
}

impl FieldView {
    pub(super) fn mount(parent: &Element, field: &FormField, name: &str) -> Self {
        let doc = parent.owner_document().unwrap_throw();
        let label = if field.required {
            format!("{} (필수)", field.label)
        } else {
            field.label.clone()
        };
        let group = element(&doc, "fieldset", "owner-form-field", "");
        group.append_child(&element(&doc, "legend", "owner-form-label", &label)).unwrap_throw();
        let (picks, text) = match field.kind {
            FieldKind::One | FieldKind::Many => (
                choices(&group, field, name),
                custom(&doc, &group, field),
            ),
            FieldKind::Text | FieldKind::Textarea | FieldKind::Number => {
                let text = text_control(&doc, field.kind, field.text.as_deref().unwrap_or_default());
                text.control().set_attribute("aria-label", &label).unwrap_throw();
                group.append_child(text.control()).unwrap_throw();
                (Vec::new(), Some(text))
            }
        };
        let hint = match (field.kind, field.custom) {
            (FieldKind::One, true) => Some("선택지 또는 직접 입력 중 하나로 답해 주세요.".to_owned()),
            (FieldKind::Number, _) => match (field.min.as_deref(), field.max.as_deref()) {
                (Some(min), Some(max)) => Some(format!("{min} 이상, {max} 이하")),
                (Some(min), None) => Some(format!("{min} 이상")),
                (None, Some(max)) => Some(format!("{max} 이하")),
                (None, None) => None,
            },
            (FieldKind::Text | FieldKind::Textarea, _) => match (field.min_len, field.max_len) {
                (Some(min), Some(max)) => Some(format!("{min}~{max}자")),
                (Some(min), None) => Some(format!("{min}자 이상")),
                (None, Some(max)) => Some(format!("{max}자 이하")),
                (None, None) => None,
            },
            (FieldKind::One | FieldKind::Many, _) => None,
        };
        if let Some(hint) = hint {
            group.append_child(&element(&doc, "p", "owner-form-hint", &hint)).unwrap_throw();
        }
        parent.append_child(&group).unwrap_throw();
        Self { picks, text }
    }

    pub(super) fn answer(&self, field: &FormField) -> FieldAnswer {
        let selected = self.picks.iter().enumerate()
            .filter_map(|(index, input)| input.checked().then_some(index))
            .collect();
        let text = self.text.as_ref().map(Text::value).filter(|text| match field.kind {
            FieldKind::One | FieldKind::Many => !text.trim().is_empty(),
            FieldKind::Text | FieldKind::Textarea | FieldKind::Number => {
                !text.is_empty() || field.text.as_deref().is_some_and(|initial| !initial.is_empty())
            }
        });
        FieldAnswer { text, selected }
    }

    pub(super) fn focus(&self) {
        let control: Option<&HtmlElement> = self.picks.first().map(AsRef::as_ref)
            .or_else(|| self.text.as_ref().map(Text::control));
        if let Some(control) = control {
            control.focus().unwrap_throw();
        }
    }
}

fn option_label(field: &FormField, index: usize, label: &str) -> String {
    if field.recommended == Some(index) { format!("{label} (추천)") } else { label.to_owned() }
}

fn choices(group: &Element, field: &FormField, name: &str) -> Vec<HtmlInputElement> {
    let doc = group.owner_document().unwrap_throw();
    let single = field.kind == FieldKind::One;
    let inputs = field.options.iter().enumerate().map(|(index, option)| {
        let label = element(&doc, "label", "owner-form-option", "");
        let input: HtmlInputElement = element(&doc, "input", "", "").unchecked_into();
        input.set_type(if single { "radio" } else { "checkbox" });
        input.set_name(name);
        input.set_checked(option.selected);
        label.append_child(&input).unwrap_throw();
        let copy = element(&doc, "span", "", &option_label(field, index, &option.label));
        if let Some(detail) = option.detail.as_deref() {
            copy.append_child(&element(&doc, "span", "owner-form-option-detail", detail)).unwrap_throw();
        }
        label.append_child(&copy).unwrap_throw();
        group.append_child(&label).unwrap_throw();
        input
    }).collect();
    if single && (!field.required || field.custom) {
        let label = element(&doc, "label", "owner-form-option", "");
        let input: HtmlInputElement = element(&doc, "input", "", "").unchecked_into();
        input.set_type("radio");
        input.set_name(name);
        input.set_checked(!field.options.iter().any(|option| option.selected));
        label.append_child(&input).unwrap_throw();
        label.append_child(&element(&doc, "span", "", "선택 안 함")).unwrap_throw();
        group.append_child(&label).unwrap_throw();
    }
    inputs
}

fn custom(doc: &Document, group: &Element, field: &FormField) -> Option<Text> {
    if !field.custom {
        return None;
    }
    let label = element(doc, "label", "owner-form-custom", "직접 입력");
    let text = text_control(doc, FieldKind::Text, field.text.as_deref().unwrap_or_default());
    label.append_child(text.control()).unwrap_throw();
    group.append_child(&label).unwrap_throw();
    Some(text)
}

fn text_control(doc: &Document, kind: FieldKind, value: &str) -> Text {
    let text = if kind == FieldKind::Textarea {
        let area: HtmlTextAreaElement = element(doc, "textarea", "owner-form-input", "").unchecked_into();
        area.set_rows(4);
        area.set_value(value);
        Text::Area(area)
    } else {
        let input: HtmlInputElement = element(doc, "input", "owner-form-input", "").unchecked_into();
        input.set_type("text");
        if kind == FieldKind::Number {
            input.set_attribute("inputmode", "decimal").unwrap_throw();
        }
        input.set_value(value);
        Text::Input(input)
    };
    text.control().set_attribute("autocomplete", "off").unwrap_throw();
    text.control().set_attribute("spellcheck", "false").unwrap_throw();
    text
}
