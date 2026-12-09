//! Render durable transcript entries as browser text, never as HTML or internal envelopes.

use std::borrow::Cow;

use serde_json::Value;

use super::history::{HistoryMessage, Role};
use crate::host::inbox;

const MESSAGE_BYTES: usize = 8192;
const QUEUED_SUFFIX: &str = " messages queued during your turn, oldest first:";

pub(super) fn string<'a>(node: &'a Value, name: &str) -> Option<&'a str> {
    node.get(name)?.as_str()
}

pub(super) fn visible(entry: &Value) -> Option<(Role, &Value, Option<&str>)> {
    match string(entry, "type")? {
        "message" => {
            let message = entry.get("message")?;
            let role = match string(message, "role")? {
                "user" if string(message, "attribution") != Some("agent")
                    && message.get("synthetic").and_then(Value::as_bool) != Some(true) => Role::User,
                "assistant" if string(message, "model") != Some("<synthetic>") => Role::Assistant,
                _ => return None,
            };
            Some((role, message.get("content")?, None))
        }
        "custom_message" if string(entry, "customType") == Some("cataly-delivery")
            && entry.get("display").and_then(Value::as_bool) == Some(true) =>
        {
            let id = string(entry.get("details")?, "delivery")?;
            Some((Role::User, entry.get("content")?, Some(id)))
        }
        _ => None,
    }
}

pub(super) fn project(entry: &Value, remaining: usize) -> Option<(HistoryMessage, bool)> {
    let (role, content, delivery) = visible(entry)?;
    let raw = content_text(content)?;
    let human = match role {
        Role::User => human_text(&raw, delivery)?,
        Role::Assistant => Cow::Borrowed(raw.as_ref()),
    };
    let sanitized = plain(&human);
    let trimmed = sanitized.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cap = remaining.min(MESSAGE_BYTES);
    let end = trimmed.floor_char_boundary(trimmed.len().min(cap));
    let text = trimmed.get(..end)?.to_owned();
    Some((HistoryMessage { role, text }, end < trimmed.len()))
}

fn content_text(value: &Value) -> Option<Cow<'_, str>> {
    match value {
        Value::String(text) => Some(Cow::Borrowed(text)),
        Value::Array(parts) => {
            let mut raw = String::new();
            for part in parts {
                if string(part, "type") == Some("text")
                    && string(part, "phase") != Some("commentary")
                    && let Some(text) = string(part, "text")
                {
                    if !raw.is_empty() {
                        raw.push('\n');
                    }
                    raw.push_str(text);
                }
            }
            Some(Cow::Owned(raw))
        }
        _ => None,
    }
}

/// A marker on its own proves nothing; validate the outer batch framing and (for custom
/// messages) its persisted receipt before peeling any envelope. Native turns are never deduped.
fn human_text<'a>(raw: &'a str, receipt: Option<&str>) -> Option<Cow<'a, str>> {
    if let Some((marker, head, body)) = batch(raw) {
        if receipt.is_some_and(|receipt| receipt != marker) {
            return None;
        }
        if let Some(sender) = head.strip_prefix(" from ") {
            return owner_part(sender, body);
        }
        let count = head.strip_prefix(' ')?.strip_suffix(QUEUED_SUFFIX)?.parse().ok()?;
        return human_batch(count, body).map(Cow::Owned);
    }
    if receipt.is_some() {
        return None;
    }
    Some(owner_envelope(raw).map_or(Cow::Borrowed(raw), Cow::Owned))
}

fn batch(raw: &str) -> Option<(&str, &str, &str)> {
    let id = inbox::delivery_id(raw)?;
    if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let (head, body) = raw.split_once('\n')?;
    let head = head.split_once(']')?.1;
    if !head.starts_with(" from ") && !head.ends_with(QUEUED_SUFFIX) {
        return None;
    }
    Some((id, head, body))
}

fn owner_part<'a>(sender: &str, body: &'a str) -> Option<Cow<'a, str>> {
    (sender == "owner").then(|| owner_envelope(body).map_or(Cow::Borrowed(body), Cow::Owned))
}

/// The inbox producer separates parts with an empty line and a numbered sender/timestamp header.
/// Only owner parts are readable; don't treat lane and quiet hub deliveries as human prompts.
fn human_batch(count: usize, body: &str) -> Option<String> {
    if count < 2 {
        return None;
    }
    let (mut sender, first) = part_header(body.strip_prefix('\n')?, 1)?;
    let mut split = first.split("\n\n");
    let mut part = String::from(split.next()?);
    let mut human = String::new();
    let mut index = 1;
    for chunk in split {
        if let Some((next_sender, text)) = part_header(chunk, index + 1) {
            append_owner(&mut human, sender, &part);
            sender = next_sender;
            part.clear();
            part.push_str(text);
            index += 1;
        } else {
            part.push_str("\n\n");
            part.push_str(chunk);
        }
    }
    if index != count {
        return None;
    }
    append_owner(&mut human, sender, &part);
    Some(human)
}

fn part_header(chunk: &str, index: usize) -> Option<(&str, &str)> {
    let (head, text) = chunk.split_once('\n')?;
    let (number, timed) = head.strip_prefix('(')?.split_once(") ")?;
    if number.parse::<usize>().ok()? != index {
        return None;
    }
    let (sender, clock) = timed.rsplit_once(", ")?;
    let clock = clock.strip_suffix(" UTC:")?;
    let (hours, minutes) = clock.split_once(':')?;
    if hours.len() != 2 || hours.parse::<u8>().ok()? >= 24
        || minutes.len() != 2 || minutes.parse::<u8>().ok()? >= 60
    {
        return None;
    }
    Some((sender, text))
}

fn append_owner(out: &mut String, sender: &str, part: &str) {
    if let Some(human) = owner_part(sender, part).filter(|text| !text.is_empty()) {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&human);
    }
}

/// The authenticated relay body quotes the real prompt. Do not read its metadata or spill files.
fn owner_envelope(raw: &str) -> Option<String> {
    let (head, rest) = raw.split_once('\n')?;
    let (tag, room) = head.split_once("] request from the owner (authenticated), room ")?;
    let (relay, coordinate) = tag.strip_prefix('[')?.split_once(' ')?;
    if !matches!(relay, "web" | "discord" | "slack" | "telegram")
        || coordinate.rsplit_once('/').is_none_or(|(scope, post)| {
            room.split(" (a thread of ").next() != Some(scope) || post.is_empty()
        })
    {
        return None;
    }
    let mut lines = rest.lines();
    if !lines.any(|line| line == "The owner wrote:") {
        return Some(String::new());
    }
    let mut human = String::new();
    for (index, line) in lines.map_while(|line| line.strip_prefix("> ")).enumerate() {
        if index > 0 {
            human.push('\n');
        }
        human.push_str(line);
    }
    Some(human)
}

fn plain(text: &str) -> String {
    // Mask before bounding, so a secret cut at the page boundary cannot expose its prefix. Angle
    // brackets are ordinary literal text to the consuming DOM text node, not markup.
    crate::sys::secrets::mask_all(text)
        .chars()
        .filter(|&ch| matches!(ch, '\n' | '\t') || (!ch.is_control()
            && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')))
        .collect()
}

pub(super) fn label(text: &str) -> Option<String> {
    let cleaned = plain(text);
    let line = cleaned.lines().next()?.trim();
    let end = line.floor_char_boundary(160.min(line.len()));
    (!line.is_empty()).then(|| line.get(..end).unwrap_or_default().to_owned())
}
