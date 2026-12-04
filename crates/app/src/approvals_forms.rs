//! Browser projection only. The hub owns the native dialog, validation and one-time ticket.

use super::Owner;
use proto::ErrorBody;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

const MAX_FIELDS: usize = 16;
const MAX_OPTIONS: usize = 32;
const MAX_TEXT_BYTES: usize = 8_192;

#[derive(Debug, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum FormAnswer {
    Cancel,
    Confirm { confirmed: bool },
    Submit { fields: Vec<FieldAnswer> },
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct FieldAnswer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) text: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) selected: Vec<usize>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FormKind {
    Ask,
    Select,
    Confirm,
    Input,
    Editor,
    Form,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FieldKind {
    One,
    Many,
    Text,
    Textarea,
    Number,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormOption {
    pub(crate) label: String,
    pub(crate) detail: Option<String>,
    pub(crate) selected: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormField {
    pub(crate) label: String,
    pub(crate) kind: FieldKind,
    pub(crate) required: bool,
    #[serde(default)]
    pub(crate) options: Vec<FormOption>,
    pub(crate) text: Option<String>,
    #[serde(default)]
    pub(crate) custom: bool,
    pub(crate) recommended: Option<usize>,
    pub(crate) min: Option<String>,
    pub(crate) max: Option<String>,
    pub(crate) min_len: Option<usize>,
    pub(crate) max_len: Option<usize>,
}

impl FormField {
    fn renderable(&self) -> bool {
        match self.kind {
            FieldKind::One | FieldKind::Many => (1..=MAX_OPTIONS).contains(&self.options.len()),
            FieldKind::Text | FieldKind::Textarea | FieldKind::Number => self.options.is_empty(),
        }
    }

    pub(crate) fn accepts(&self, answer: &FieldAnswer, kind: FormKind) -> bool {
        let text = answer.text.as_deref().unwrap_or_default();
        if text.len() > MAX_TEXT_BYTES
            || answer.selected.iter().enumerate().any(|(position, index)| {
                *index >= self.options.len() || answer.selected[..position].contains(index)
            })
        {
            return false;
        }
        match self.kind {
            FieldKind::One | FieldKind::Many => {
                let custom = !text.trim().is_empty();
                (answer.text.is_none() || (self.custom && custom))
                    && (self.kind == FieldKind::Many
                        || answer.selected.len() + usize::from(custom) <= 1)
                    && (!self.required || custom || !answer.selected.is_empty())
            }
            FieldKind::Text | FieldKind::Textarea | FieldKind::Number => {
                if text.is_empty() {
                    return !self.required;
                }
                if (self.required && text.trim().is_empty())
                    || (kind == FormKind::Input && text.contains(['\r', '\n']))
                    || !self.length_allowed(text)
                {
                    return false;
                }
                self.kind != FieldKind::Number || parse_number(text).is_some_and(|number| {
                    self.min.as_deref().and_then(parse_number).is_none_or(|min| number >= min)
                        && self.max.as_deref().and_then(parse_number).is_none_or(|max| number <= max)
                })
            }
        }
    }

    fn length_allowed(&self, text: &str) -> bool {
        if self.min_len.is_none() && self.max_len.is_none() {
            return true;
        }
        let length = text.chars().count();
        self.min_len.is_none_or(|min| length >= min)
            && self.max_len.is_none_or(|max| length <= max)
    }
}

fn parse_number(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok().filter(|number| number.is_finite())
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormCard {
    pub(crate) ticket: String,
    pub(crate) owner: Owner,
    pub(crate) lane: Option<String>,
    pub(crate) room: Option<String>,
    pub(crate) kind: FormKind,
    pub(crate) title: String,
    pub(crate) message: String,
    pub(crate) fields: Vec<FormField>,
}

impl FormCard {
    fn renderable(&self) -> bool {
        let valid_fields = match self.kind {
            FormKind::Confirm => self.fields.is_empty(),
            FormKind::Ask | FormKind::Select | FormKind::Input | FormKind::Editor | FormKind::Form => {
                (1..=MAX_FIELDS).contains(&self.fields.len())
                    && self.fields.iter().all(FormField::renderable)
            }
        };
        valid_fields && self.ticket.len() == 32 && self.ticket.bytes().all(|byte| {
            matches!(byte, b'0'..=b'9' | b'a'..=b'f')
        })
    }

    pub(crate) fn accepts(&self, answer: &FormAnswer) -> bool {
        match answer {
            FormAnswer::Cancel => true,
            FormAnswer::Confirm { .. } => self.kind == FormKind::Confirm,
            FormAnswer::Submit { fields } => {
                self.kind != FormKind::Confirm
                    && self.fields.len() == fields.len()
                    && self.fields.iter().zip(fields).all(|(field, answer)| field.accepts(answer, self.kind))
            }
        }
    }
}

#[derive(Deserialize)]
pub(super) struct WireForms {
    forms: Vec<Value>,
    local_only: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FormListing {
    pub(crate) forms: Vec<FormCard>,
    pub(crate) local_only: usize,
}

impl From<WireForms> for FormListing {
    fn from(wire: WireForms) -> Self {
        let mut listing = Self { forms: Vec::new(), local_only: wire.local_only };
        for value in wire.forms {
            // A newer or invalid shape must not hide other safe cards or leak any of its content.
            match serde_json::from_value::<FormCard>(value) {
                Ok(card) if card.renderable() => listing.forms.push(card),
                Ok(_) | Err(_) => listing.local_only = listing.local_only.saturating_add(1),
            }
        }
        listing
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) enum FormList {
    #[default]
    Unread,
    Ready(FormListing),
    Failed,
}

impl FormList {
    pub(super) fn received(
        reply: Result<Value, ErrorBody>,
        submitted: &mut BTreeSet<String>,
    ) -> Self {
        let Some(wire) = reply.ok().and_then(|value| serde_json::from_value::<WireForms>(value).ok())
        else {
            return Self::Failed;
        };
        let mut listing = FormListing::from(wire);
        submitted.retain(|ticket| listing.forms.iter().any(|card| &card.ticket == ticket));
        listing.forms.retain(|card| !submitted.contains(&card.ticket));
        Self::Ready(listing)
    }
}
