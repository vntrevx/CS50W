//! Map data controls back to native names and values; the browser responds with positions only.

use std::collections::HashSet;

use serde_json::{Map, Value};

use super::FieldAnswer;
use super::projection::{Choice, Field, FieldKind, Inspect, TextLimits};
use crate::relay::web::form::{self, FieldKind as Native, Form};

pub(super) fn project(html: &str, check: &mut Inspect) -> Option<(Form, Vec<Field>)> {
    let form = form::read(html).ok()?;
    check.text(&form.text)?;
    let fields = form.fields.iter().map(|field| {
        let name = check.text(&field.name)?;
        let label = if field.label.is_empty() { name } else { check.text(&field.label)? };
        let kind = match field.kind {
            Native::One => FieldKind::One,
            Native::Many => FieldKind::Many,
            Native::Text if field.limits.number => FieldKind::Number,
            Native::Text if field.limits.long => FieldKind::Textarea,
            Native::Text => FieldKind::Text,
            // Hidden inputs would submit unseen data; even non-secret hidden values stay local.
            Native::Hidden => return None,
        };
        let mut values = HashSet::new();
        let mut labels = HashSet::new();
        let mut selected = 0;
        let options = field.choices.iter().map(|choice| {
            if choice.label.trim().is_empty() || !labels.insert(choice.label.trim().to_lowercase())
                || !values.insert(&choice.value)
            {
                return None;
            }
            selected += usize::from(choice.selected);
            if choice.value != choice.label { check.text(&choice.value)?; }
            Some(Choice { label: check.text(&choice.label)?, selected: choice.selected, detail: None })
        }).collect::<Option<Vec<_>>>()?;
        if (matches!(kind, FieldKind::One | FieldKind::Many) && options.is_empty())
            || (matches!(kind, FieldKind::One) && selected > 1)
            || !field.limits.coherent(super::TEXT_MAX)
        {
            return None;
        }
        let text = match field.kind {
            Native::Text => Some(check.text(&field.value)?),
            _ => None,
        };
        Some(Field {
            label, kind, options, text,
            required: field.required, custom: false, recommended: None,
            limits: TextLimits {
                min: field.limits.min.clone(), max: field.limits.max.clone(),
                min_len: field.limits.min_len,
                max_len: field.limits.max_len.map(|max| max.min(super::TEXT_MAX)),
            },
        })
    }).collect::<Option<Vec<_>>>()?;
    Some((form, fields))
}

pub(super) fn answer(form: &Form, answers: &[FieldAnswer]) -> Option<Map<String, Value>> {
    form.fields.iter().zip(answers).try_fold(Map::new(), |mut data, (field, answer)| {
        match field.kind {
            Native::One | Native::Many => {
                if answer.text.is_some() || (field.required && answer.selected.is_empty())
                    || (field.kind == Native::One && answer.selected.len() > 1)
                {
                    return None;
                }
                let values = answer.picks(&field.choices, |choice| &choice.value)?;
                if field.kind == Native::Many {
                    data.insert(field.name.clone(), Value::Array(values));
                } else if let Some(value) = values.into_iter().next() {
                    if field.required && value.as_str() == Some("") {
                        return None;
                    }
                    data.insert(field.name.clone(), value);
                }
            }
            Native::Text => {
                let text = answer.text.as_deref().unwrap_or_default();
                if !answer.selected.is_empty() || (field.required && text.trim().is_empty())
                    || !field.limits.long && text.contains(['\n', '\r'])
                {
                    return None;
                }
                // An empty optional control sends the empty DOM string, not its prefill.
                if !text.is_empty() {
                    field.limits.check(text).ok()?;
                }
                data.insert(field.name.clone(), Value::String(text.to_owned()));
            }
            Native::Hidden => return None,
        }
        Some(data)
    })
}
