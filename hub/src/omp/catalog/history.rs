//! The browser sees only bounded, rendered-as-text turns on OMP's durable active branch.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{CatalogError, Result};
use super::projection::{label, project, string, visible};

const HEADER_BYTES: u64 = 64 * 1024;
// The preview replays the whole journal (including branch selections and departure records),
// but does not keep the full file in RAM or allow an unbounded scan.
const FILE_BYTES: u64 = 1024 * 1024 * 1024;
const LINE_BYTES: u64 = 4 * 1024 * 1024;
const ENTRIES: usize = 32_768;
const MESSAGES: usize = 96;
const RESPONSE_BYTES: usize = 64 * 1024;
const HISTORY_TIME: Duration = Duration::from_secs(4);

#[derive(Debug, Serialize)]
pub(crate) struct History {
    pub(crate) messages: Vec<HistoryMessage>,
    pub(crate) truncated: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct HistoryMessage {
    pub(crate) role: Role,
    pub(crate) text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    User,
    Assistant,
}

pub(super) struct Header {
    pub(super) cwd: PathBuf,
    pub(super) title: Option<String>,
    pub(super) has_parent: bool,
}

pub(super) fn header(file: &File, expected: &str, budget: &mut u64) -> Result<Option<Header>> {
    if *budget == 0 {
        return Err(CatalogError::Limit);
    }
    let cap = HEADER_BYTES.min(*budget);
    let mut reader = BufReader::with_capacity(512, file.take(cap));
    let mut line = Vec::new();
    let mut title = None;
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).map_err(|_| CatalogError::Unavailable)?;
        *budget = budget.saturating_sub(u64::try_from(read).map_err(|_| CatalogError::Limit)?);
        if *budget == 0 && cap < HEADER_BYTES && !line.ends_with(b"\n") {
            return Err(CatalogError::Limit);
        }
        if !line.ends_with(b"\n") {
            return Ok(None);
        }
        let Ok(entry) = serde_json::from_slice::<Value>(&line) else { return Ok(None) };
        match string(&entry, "type") {
            Some("title") => title = string(&entry, "title").and_then(label),
            Some("session") if string(&entry, "id") == Some(expected) => {
                let Some(cwd) = string(&entry, "cwd").map(PathBuf::from) else { return Ok(None) };
                let has_parent = entry.get("parentSession").is_some_and(|value| !value.is_null());
                return Ok(Some(Header {
                    cwd,
                    title: title.or_else(|| string(&entry, "title").and_then(label)),
                    has_parent,
                }));
            }
            _ => return Ok(None),
        }
    }
}

/// Parse the graph using offsets, then load text only for the selected recent entries. Incomplete
/// graph scans never present a speculative branch. A torn final append is marked truncated.
pub(super) fn read(file: &mut File, expected: &str) -> Result<History> {
    let due = Instant::now() + HISTORY_TIME;
    let size = file.metadata().map_err(|_| CatalogError::Unavailable)?.len();
    if size > FILE_BYTES {
        return Ok(truncated());
    }
    let mut header_budget = HEADER_BYTES;
    if header(file, expected, &mut header_budget)?.is_none() {
        return Err(CatalogError::Changed);
    }
    file.rewind().map_err(|_| CatalogError::Unavailable)?;
    let mut reader = BufReader::new(file.take(size));
    let mut graph = HashMap::new();
    let mut self_selected = None;
    let mut leaf = None;
    let mut offset = 0u64;
    let mut line = Vec::new();
    let mut partial = false;
    let mut clipped = false;
    while offset < size {
        if graph.len() == ENTRIES || Instant::now() >= due {
            return Ok(truncated());
        }
        let mut len = read_line(&mut reader, &mut line)?;
        let parsed = if len > LINE_BYTES {
            let Some((parsed, rest, hidden)) = oversized(&mut reader, &line, due) else {
                return Ok(truncated());
            };
            len = len.saturating_add(rest);
            clipped |= hidden;
            Some(parsed)
        } else if line.ends_with(b"\n") {
            node(&line, offset)?
        } else {
            partial = true;
            break;
        };
        if let Some((id, node, active)) = parsed {
            leaf = active;
            if leaf.as_ref() == Some(&id) {
                self_selected = Some(id.clone());
            }
            if graph.insert(id, node).is_some() {
                return Err(CatalogError::Unsafe);
            }
        }
        offset = offset.saturating_add(len);
    }
    let file = reader.into_inner().into_inner();
    let Some(leaf) = leaf else {
        return Ok(History { messages: Vec::new(), truncated: partial });
    };
    let active = if graph.contains_key(&leaf) { Some(leaf) } else { self_selected };
    let mut history = recent(file, graph, active, due, &mut line)?;
    history.truncated |= partial || clipped;
    Ok(history)
}

/// Only the routing fields of an entry too long to buffer: in practice a tool result carrying an
/// image or a long output.
#[derive(Deserialize)]
struct Head {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(rename = "parentId", default)]
    parent: Link,
    #[serde(rename = "activeLeafId", default)]
    active: Link,
    message: Option<Speaker>,
}

#[derive(Deserialize)]
struct Speaker {
    role: String,
}

/// An entry reference field, which tells an absent field from an explicit `null`.
#[derive(Default)]
enum Link {
    #[default]
    Absent,
    Null,
    Id(String),
}

impl<'de> Deserialize<'de> for Link {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Option::<String>::deserialize(d).map(|id| id.map_or(Self::Null, Self::Id))
    }
}

/// Counts what the streaming parser takes, so the next entry's offset stays exact.
struct Counted<R> {
    inner: R,
    bytes: u64,
    due: Instant,
}

impl<R: BufRead> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let available = self.inner.fill_buf()?;
        let n = buf.len().min(available.len());
        buf[..n].copy_from_slice(&available[..n]);
        self.inner.consume(n);
        self.bytes += n as u64;
        // serde_json reads one byte at a time in this path. Sample the clock only at 64 KiB
        // intervals, so a single large tool result cannot run past the request's budget.
        if self.bytes % (64 * 1024) == 0 && Instant::now() >= self.due {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        Ok(n)
    }
}

/// Parses an oversized message entry as it streams past, keeping nothing of its body: the rest of
/// the line is skipped without being buffered. A user or assistant turn there is not shown, so it
/// reports the history as clipped. Any other entry kind, or a torn or malformed line, is `None`.
fn oversized(reader: &mut impl BufRead, prefix: &[u8], due: Instant) -> Option<(ParsedNode, u64, bool)> {
    let mut rest = Counted { inner: reader, bytes: 0, due };
    let source = prefix.chain(&mut rest);
    let head = Head::deserialize(&mut serde_json::Deserializer::from_reader(source)).ok()?;
    let mut end = Vec::with_capacity(1);
    rest.inner.take(1).read_until(b'\n', &mut end).ok()?;
    if end != b"\n" || head.kind != "message" {
        return None;
    }
    let checked = |id: String| (!id.is_empty() && id.len() <= 256).then_some(id);
    let id = checked(head.id)?;
    let parent = match head.parent {
        Link::Absent => return None,
        Link::Null => None,
        Link::Id(parent) => Some(checked(parent)?),
    };
    let active = match head.active {
        Link::Absent => Some(id.clone()),
        Link::Null => None,
        Link::Id(leaf) => Some(checked(leaf)?),
    };
    let hidden = head.message.is_some_and(|m| matches!(m.role.as_str(), "user" | "assistant"));
    Some(((id, Node { parent, visible_at: None }, active), rest.bytes.saturating_add(1), hidden))
}

struct Node {
    parent: Option<String>,
    visible_at: Option<u64>,
}

type ParsedNode = (String, Node, Option<String>);

fn node(line: &[u8], offset: u64) -> Result<Option<ParsedNode>> {
    let value = serde_json::from_slice::<Value>(line).map_err(|_| CatalogError::Unsafe)?;
    if !value.is_object() {
        return Err(CatalogError::Unsafe);
    }
    if matches!(string(&value, "type"), Some("session" | "title")) {
        return Ok(None);
    }
    if string(&value, "type") == Some("custom_message")
        && string(&value, "customType") == Some("session-transfer")
        && value.get("details").and_then(|d| string(d, "kind")) == Some("departed")
    {
        return Err(CatalogError::Unsafe);
    }
    let id = entry_id(value.get("id")).ok_or(CatalogError::Unsafe)?;
    let parent = match value.get("parentId") {
        Some(Value::Null) => None,
        other => Some(entry_id(other).ok_or(CatalogError::Unsafe)?),
    };
    let active = match value.get("activeLeafId") {
        Some(Value::Null) => None,
        None => Some(id.clone()),
        other => Some(entry_id(other).ok_or(CatalogError::Unsafe)?),
    };
    let visible_at = visible(&value).map(|_| offset);
    Ok(Some((id, Node { parent, visible_at }, active)))
}

fn entry_id(value: Option<&Value>) -> Option<String> {
    let id = value?.as_str()?;
    (!id.is_empty() && id.len() <= 256).then(|| id.to_owned())
}

fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> Result<u64> {
    line.clear();
    let len = reader.take(LINE_BYTES + 1).read_until(b'\n', line)
        .map_err(|_| CatalogError::Unavailable)?;
    u64::try_from(len).map_err(|_| CatalogError::Unavailable)
}

fn recent(
    file: &mut File,
    mut graph: HashMap<String, Node>,
    mut active: Option<String>,
    due: Instant,
    line: &mut Vec<u8>,
) -> Result<History> {
    let mut history = History { messages: Vec::new(), truncated: false };
    let mut bytes = 0usize;
    let mut reader = BufReader::new(file);
    while let Some(id) = active {
        if Instant::now() >= due {
            history.truncated = true;
            break;
        }
        // Removing as we follow the branch also makes cycles fail closed.
        let node = graph.remove(&id).ok_or(CatalogError::Unsafe)?;
        active = node.parent;
        let Some(offset) = node.visible_at else { continue };
        if history.messages.len() == MESSAGES || bytes >= RESPONSE_BYTES {
            history.truncated = true;
            break;
        }
        reader.seek(SeekFrom::Start(offset)).map_err(|_| CatalogError::Unavailable)?;
        let len = read_line(&mut reader, line)?;
        if len > LINE_BYTES || !line.ends_with(b"\n") {
            return Err(CatalogError::Changed);
        }
        let value = serde_json::from_slice::<Value>(line).map_err(|_| CatalogError::Changed)?;
        if value.get("id").and_then(Value::as_str) != Some(id.as_str()) {
            return Err(CatalogError::Changed);
        }
        if let Some((message, clipped)) = project(&value, RESPONSE_BYTES - bytes) {
            bytes = bytes.saturating_add(message.text.len());
            if !message.text.is_empty() {
                history.messages.push(message);
            }
            history.truncated |= clipped;
        }
    }
    history.messages.reverse();
    Ok(history)
}

const fn truncated() -> History {
    History { messages: Vec::new(), truncated: true }
}

