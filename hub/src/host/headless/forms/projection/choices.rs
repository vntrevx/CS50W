//! Stock select and structured ask choice metadata.

use std::collections::HashSet;

use serde_json::{Map, Value};

use super::{Choice, FIELD_MAX, Field, Inspect, OPTION_MAX, append, only, safe_id};

pub(super) fn select_field(wire: &Map<String, Value>, check: &mut Inspect) -> Option<Field> {
    let options = wire.get("options")?.as_array()?;
    if options.is_empty() || options.len() > OPTION_MAX {
        return None;
    }
    if let Some(index) = wire.get("initialIndex")
        && usize::try_from(index.as_u64()?).ok()? >= options.len()
    {
        return None;
    }
    let details = match wire.get("optionDetails") {
        Some(details) => Some(details.as_array()?.as_slice()),
        None => None,
    };
    if details.is_some_and(|details| details.len() != options.len()) {
        return None;
    }
    let mut labels = HashSet::new();
    let options = options.iter().enumerate().map(|(index, option)| {
        let label = option.as_str()?;
        if !labels.insert(label.trim().to_lowercase()) || label.trim().is_empty() {
            return None;
        }
        let detail = match details.and_then(|items| items.get(index)) {
            Some(detail) => {
                let detail = detail.as_object()?;
                if !only(detail, &["description"], &[]) { return None; }
                check.optional(detail, "description")?
            }
            None => None,
        };
        Some(Choice { label: check.text(label)?, selected: false, detail })
    }).collect::<Option<Vec<_>>>()?;
    Some(Field::choice("Choose an option".into(), options, false))
}

pub(super) fn ask_fields(questions: &[Value], check: &mut Inspect) -> Option<Vec<Field>> {
    if questions.is_empty() || questions.len() > FIELD_MAX {
        return None;
    }
    let mut ids = HashSet::new();
    questions.iter().map(|question| {
        let question = question.as_object()?;
        let id = question.get("id")?.as_str()?;
        if !safe_id(id) || !ids.insert(id)
            || !only(question, &["id", "question", "options", "header", "multi", "recommended"], &[])
        {
            return None;
        }
        ask_field(question, check)
    }).collect()
}

fn ask_field(question: &Map<String, Value>, check: &mut Inspect) -> Option<Field> {
    let text = question.get("question")?.as_str()?;
    if text.trim().is_empty() { return None; }
    let mut label = check.optional(question, "header")?.unwrap_or_default();
    append(&mut label, &check.text(text)?);
    let options = question.get("options")?.as_array()?;
    if options.len() > OPTION_MAX { return None; }
    let mut labels = HashSet::new();
    let options = options.iter().map(|item| {
        let item = item.as_object()?;
        let label = item.get("label")?.as_str()?;
        if !only(item, &["label", "description", "preview"], &[])
            || label.trim().is_empty() || !labels.insert(label.trim().to_lowercase())
        {
            return None;
        }
        let mut detail = check.optional(item, "description")?.unwrap_or_default();
        if let Some(preview) = check.optional(item, "preview")? {
            append(&mut detail, &preview);
        }
        Some(Choice { label: check.text(label)?, selected: false, detail: (!detail.is_empty()).then_some(detail) })
    }).collect::<Option<Vec<_>>>()?;
    let multi = match question.get("multi") {
        Some(value) => value.as_bool()?,
        None => false,
    };
    let recommended = match question.get("recommended") {
        Some(value) => {
            let index = usize::try_from(value.as_u64()?).ok()?;
            options.get(index)?;
            Some(index)
        }
        None => None,
    };
    if options.is_empty() {
        let mut field = Field::free_text(false, None);
        field.label = label;
        field.required = true;
        return Some(field);
    }
    let mut field = Field::choice(label, options, multi);
    field.custom = true;
    field.recommended = recommended;
    Some(field)
}
