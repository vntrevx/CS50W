//! The browser surface: the only hub methods a paired browser may call through the gate, each
//! with typed and bounded params. Everything else is refused before it reaches the hub, so the
//! browser never gets a generic path to the owner's authority.

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value};

use crate::gate::{LEAD_STATUS, LEAD_WATCH};
use crate::lead::EVENTS_FOLLOW;

/// The hub's check that every process holding a browser's socket runs outside its sessions:
/// `{pids: [u32]}` (1 to [`PEER_PIDS_MAX`]) answers `{owner: bool}`. The gate asks it; a browser
/// never may.
pub const PEER: &str = "web.peer";
/// Most socket holders one peer check names.
pub const PEER_PIDS_MAX: usize = 16;

/// Error code for a method outside the browser surface.
pub const NOT_ALLOWED: &str = "not_allowed";
/// Error code for params that do not match the method's shape or bounds.
pub const BAD_REQUEST: &str = "bad_request";

/// Longest identifier (lane key, dialog, job name, request and message IDs, revision), in bytes.
pub const ID_MAX: usize = 128;
/// Longest pause reason or close note, in bytes.
pub const NOTE_MAX: usize = 2000;
/// Longest message to a lane, in bytes.
pub const LANE_TEXT_MAX: usize = 16_000;
/// Longest message to the Lead, in bytes. The hub's inbox holds 256 KiB including its envelope.
pub const LEAD_TEXT_MAX: usize = 200_000;
/// Most transcript entries one lane read returns (the hub's own ceiling).
pub const LANE_READ_MAX: u64 = 40;
/// Most events one `events.since` page asks for.
pub const EVENTS_LIMIT_MAX: u32 = 100;
/// Longest dialog answer, as compact JSON, in bytes.
pub const ANSWER_MAX: usize = 64 * 1024;

/// Unary hub reads.
pub const STATUS: &str = "status";
pub const HEALTH: &str = "health";
pub const LIMITS: &str = "limits";
pub const EVENTS_SINCE: &str = "events.since";
pub const JOB_LIST: &str = "job.list";
pub const WORKER_LIST: &str = "worker.list";
pub const VOICE_STATUS: &str = "voice.status";
pub const LEAD_STATUS_FULL: &str = "lead.status";
pub const LEAD_EVENTS: &str = "lead.events";
pub const LEAD_INBOX: &str = "lead.inbox";
/// Owner actions. `lead.start` starts the Lead's session and sends no prompt.
pub const LEAD_START: &str = "lead.start";
pub const LEAD_SEND: &str = "lead.send";
pub const LEAD_ANSWER: &str = "lead.answer";
pub const LEAD_INTERRUPT: &str = "lead.interrupt";
pub const LEAD_CONFIRM: &str = "lead.confirm";
pub const LEAD_RELEASE: &str = "lead.release";
pub const JOB_RUN: &str = "job.run";
pub const JOB_ENABLE: &str = "job.enable";
pub const JOB_DISABLE: &str = "job.disable";
/// The web inbox: rooms, posts, attachments and questions.
pub const WEB_SEND: &str = "web.send";
pub const WEB_POSTS: &str = "web.posts";
pub const WEB_ROOMS: &str = "web.rooms";
pub const WEB_READ: &str = "web.read";
pub const WEB_FILE: &str = "web.file";
pub const WEB_ANSWER: &str = "web.answer";
pub const WEB_DIALOGS: &str = "web.dialogs";
pub const WEB_STATUS: &str = "web.status";
pub const WEB_RELEASE: &str = "web.release";
/// The owner's operations panel and its notification mute.
pub const WEB_PANEL: &str = "web.panel";
pub const WEB_MUTE: &str = "web.mute";
/// Model choice for the Lead or one lane; a switch sends no prompt.
pub const WEB_MODELS: &str = "web.models";
pub const WEB_MODEL_SET: &str = "web.model.set";
/// Longest session handle or session ID, in bytes.
pub const SESSION_REF_MAX: usize = 256;
/// Longest model selector, in bytes.
pub const SELECTOR_MAX: usize = 256;
/// One worker's explicit recheck (never every worker at once).
pub const WORKER_DOCTOR: &str = "worker.doctor";
/// The panel's details refresh for one worker: its light check, unless one ran within 30 s, its
/// connection is backing off, or one is already queued.
pub const WORKER_CHECK: &str = "web.worker.check";
/// The browser voice call.
pub const VOICE_JOIN: &str = "voice.join";
pub const VOICE_AUDIO: &str = "voice.audio";
pub const VOICE_LEAVE: &str = "voice.leave";
pub const VOICE_NOTES: &str = "voice.notes";
pub const VOICE_RESTART: &str = "voice.restart";
/// Longest voice call ID, in bytes.
pub const CALL_MAX: usize = 64;
/// Longest base64 audio chunk the browser sends, in characters (48000 PCM bytes).
pub const PCM_B64_MAX: usize = 64_000;
/// Longest notification mute, in minutes; 0 lifts the mute.
pub const MUTE_MAX: u64 = 24 * 60;
/// Longest web inbox message, in bytes.
pub const WEB_TEXT_MAX: usize = 65_536;
/// Most posts one `web.posts` page asks for.
pub const WEB_POSTS_MAX: u32 = 200;
/// Longest free answer to a web question, in bytes.
pub const WEB_ANSWER_TEXT_MAX: usize = 1000;
/// Longest question ledger ID, in bytes.
pub const WEB_QUESTION_MAX: usize = 16;
/// Lane operations; `params.op` selects one of [`LANE_OPS`].
pub const LANE: &str = "lane";
pub const LANE_OPS: [&str; 8] = [
    "list",
    "read",
    "pause",
    "resume",
    "interrupt",
    "answer",
    "send",
    "close",
];

/// Why the gate refused a browser request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

fn bad(message: impl Into<String>) -> Refusal {
    Refusal {
        code: BAD_REQUEST,
        message: message.into(),
    }
}

/// Admits `method` with `params` when it is on the browser surface and the params have its
/// shape and bounds.
///
/// # Errors
/// [`NOT_ALLOWED`] for any other method (including other lane ops), [`BAD_REQUEST`] for params
/// with unknown fields, wrong types or values out of bounds.
pub fn admit(method: &str, params: &Value) -> Result<(), Refusal> {
    match method {
        STATUS | HEALTH | JOB_LIST | WORKER_LIST | VOICE_STATUS | LEAD_STATUS_FULL
        | LEAD_INBOX | LEAD_INTERRUPT | LEAD_STATUS | LEAD_WATCH | EVENTS_FOLLOW | WEB_ROOMS
        | WEB_DIALOGS | WEB_STATUS | WEB_PANEL | VOICE_JOIN | VOICE_RESTART => {
            empty(method, params)
        }
        LIMITS => shape::<Limits>(params).map(drop),
        EVENTS_SINCE => {
            let p: EventsSince = shape(params)?;
            in_range("limit", p.limit, 1, EVENTS_LIMIT_MAX)
        }
        LEAD_EVENTS => shape::<LeadEvents>(params).map(drop),
        LEAD_START => shape::<LeadStart>(params).map(drop),
        LEAD_SEND => {
            let p: LeadSend = shape(params)?;
            text("text", p.text, 1, LEAD_TEXT_MAX)?;
            optional_id("request_id", p.request_id)
        }
        LEAD_ANSWER => {
            let p: LeadAnswer = shape(params)?;
            id("dialog", p.dialog)?;
            optional_id("request_id", p.request_id)?;
            answer(params)
        }
        LEAD_CONFIRM | LEAD_RELEASE => shape::<Settle>(params).map(drop),
        JOB_RUN | JOB_DISABLE => {
            let p: Job = shape(params)?;
            id("name", p.name)?;
            optional_id("request_id", p.request_id)
        }
        JOB_ENABLE => {
            let p: JobEnable = shape(params)?;
            id("name", p.name)?;
            optional_id("request_id", p.request_id)
        }
        LANE => lane(params),
        WEB_SEND => {
            let p: WebSend = shape(params)?;
            room("room", p.room)?;
            text("text", p.text, 1, WEB_TEXT_MAX)?;
            id("request_id", p.request_id)
        }
        WEB_POSTS => {
            let p: WebPosts = shape(params)?;
            p.room.map_or(Ok(()), |r| room("room", r))?;
            if p.after.is_some() && p.before.is_some() {
                return Err(bad("page after or before a post, not both"));
            }
            in_range("limit", p.limit, 1, WEB_POSTS_MAX)
        }
        WEB_READ => room("room", shape::<WebRead>(params)?.room),
        WEB_RELEASE => room("room", shape::<WebRelease>(params)?.room),
        WEB_FILE => shape::<WebFile>(params).map(drop),
        WEB_ANSWER => {
            let p: WebAnswer = shape(params)?;
            text("question", p.question, 1, WEB_QUESTION_MAX)?;
            id("question", p.question)?;
            id("request_id", p.request_id)?;
            match (p.option, p.text) {
                (Some(option), None) => in_range("option", Some(option), 1, 9),
                (None, Some(answer)) => text("text", answer, 1, WEB_ANSWER_TEXT_MAX),
                _ => Err(bad("answer with exactly one of option or text")),
            }
        }
        WEB_MODELS => optional_id("lane", shape::<WebModels>(params)?.lane),
        WEB_MODEL_SET => {
            let p: WebModelSet = shape(params)?;
            optional_id("lane", p.lane)?;
            session_ref("handle", p.handle)?;
            session_ref("session_id", p.session_id)?;
            text("selector", p.selector, 1, SELECTOR_MAX)?;
            id("selector", p.selector)
        }
        WORKER_DOCTOR | WORKER_CHECK => room("name", shape::<WorkerDoctor>(params)?.name),
        VOICE_AUDIO => {
            let p: VoiceAudio = shape(params)?;
            id("call", p.call)?;
            text("call", p.call, 1, CALL_MAX)?;
            base64("pcm", p.pcm, PCM_B64_MAX)
        }
        VOICE_LEAVE => {
            let p: VoiceCall = shape(params)?;
            id("call", p.call)?;
            text("call", p.call, 1, CALL_MAX)
        }
        VOICE_NOTES => shape::<VoiceNotes>(params).map(drop),
        WEB_MUTE => in_range("minutes", Some(shape::<WebMute>(params)?.minutes), 0, MUTE_MAX),
        _ => Err(Refusal {
            code: NOT_ALLOWED,
            message: format!("'{method}' is not available to the browser"),
        }),
    }
}

fn lane(params: &Value) -> Result<(), Refusal> {
    let op = params
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("lane needs a string op"))?;
    match op {
        "list" => shape::<LaneList>(params).map(drop),
        "read" => {
            let p: LaneRead = shape(params)?;
            id("key", p.key)?;
            in_range("count", p.count, 1, LANE_READ_MAX)
        }
        "pause" => {
            let p: LanePause = shape(params)?;
            id("key", p.key)?;
            optional_text("reason", p.reason, NOTE_MAX)
        }
        "resume" => id("key", shape::<LaneKey>(params)?.key),
        "interrupt" => {
            let p: LaneInterrupt = shape(params)?;
            id("key", p.key)?;
            optional_id("revision", p.revision)
        }
        "answer" => {
            let p: LaneAnswer = shape(params)?;
            id("key", p.key)?;
            id("dialog", p.dialog)?;
            answer(params)
        }
        "send" => {
            let p: LaneSend = shape(params)?;
            id("key", p.key)?;
            text("text", p.text, 1, LANE_TEXT_MAX)?;
            optional_id("id", p.id)?;
            optional_id("revision", p.revision)
        }
        "close" => {
            let p: LaneClose = shape(params)?;
            id("key", p.key)?;
            optional_text("note", p.note, NOTE_MAX)
        }
        _ => Err(Refusal {
            code: NOT_ALLOWED,
            message: format!("lane op '{op}' is not available to the browser"),
        }),
    }
}

fn empty(method: &str, params: &Value) -> Result<(), Refusal> {
    if params.is_null() || params.as_object().is_some_and(Map::is_empty) {
        Ok(())
    } else {
        Err(bad(format!("{method} takes no params")))
    }
}

/// Checks the params' shape, borrowing their strings rather than copying them.
fn shape<'a, T: Deserialize<'a>>(params: &'a Value) -> Result<T, Refusal> {
    let result = if params.is_null() {
        // Null stands for no params: read it as an empty object.
        T::deserialize(Value::Object(Map::new()))
    } else {
        T::deserialize(params)
    };
    result.map_err(|e| bad(e.to_string()))
}

fn text(field: &str, value: &str, min: usize, max: usize) -> Result<(), Refusal> {
    if (min..=max).contains(&value.len()) {
        Ok(())
    } else {
        Err(bad(format!("{field} must be {min} to {max} bytes")))
    }
}

fn optional_text(field: &str, value: Option<&str>, max: usize) -> Result<(), Refusal> {
    value.map_or(Ok(()), |value| text(field, value, 1, max))
}

fn id(field: &str, value: &str) -> Result<(), Refusal> {
    text(field, value, 1, ID_MAX)?;
    if value.chars().any(char::is_control) {
        return Err(bad(format!("{field} must not contain control characters")));
    }
    Ok(())
}

/// A room or thread name: an ASCII letter or digit, then letters, digits and `.@_-`.
fn room(field: &str, value: &str) -> Result<(), Refusal> {
    let mut chars = value.chars();
    let valid = value.len() <= ID_MAX
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '@' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        Err(bad(format!("{field} is not a room name")))
    }
}

/// Session handles and IDs are opaque to the browser; the hub refuses a stale pair.
fn session_ref(field: &str, value: &str) -> Result<(), Refusal> {
    text(field, value, 1, SESSION_REF_MAX)?;
    if value.chars().any(char::is_control) {
        return Err(bad(format!("{field} must not contain control characters")));
    }
    Ok(())
}

fn base64(field: &str, value: &str, max: usize) -> Result<(), Refusal> {
    let valid = value.len() <= max
        && value.len().is_multiple_of(4)
        && value
            .trim_end_matches('=')
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
        && value.len() - value.trim_end_matches('=').len() <= 2;
    if valid {
        Ok(())
    } else {
        Err(bad(format!("{field} must be base64 of at most {max} characters")))
    }
}

fn optional_id(field: &str, value: Option<&str>) -> Result<(), Refusal> {
    value.map_or(Ok(()), |value| id(field, value))
}

fn in_range<N: PartialOrd + std::fmt::Display + Copy>(
    field: &str,
    value: Option<N>,
    min: N,
    max: N,
) -> Result<(), Refusal> {
    match value {
        Some(n) if n < min || n > max => Err(bad(format!("{field} must be {min} to {max}"))),
        _ => Ok(()),
    }
}

/// One of the answer shapes the hub forwards to a dialog: `{cancelled:true}`,
/// `{confirmed:bool}`, `{value:str}`, `{answers:[{id, selectedOptions, customInput?}]}` or
/// `{data:{field: str|number|[str]}}`. The hub still checks it against the dialog itself.
fn answer(params: &Value) -> Result<(), Refusal> {
    let Some(answer) = params.get("answer").and_then(Value::as_object) else {
        return Err(bad("answer must be an object"));
    };
    let mut fields = answer.iter();
    let (Some((key, value)), None) = (fields.next(), fields.next()) else {
        return Err(bad("an answer has exactly one field"));
    };
    let fits = match key.as_str() {
        "cancelled" => value == &Value::Bool(true),
        "confirmed" => value.is_boolean(),
        "value" => value.is_string(),
        "answers" => value
            .as_array()
            .is_some_and(|items| !items.is_empty() && items.iter().all(question_answer)),
        "data" => value.as_object().is_some_and(|data| {
            data.values().all(|v| match v {
                Value::String(_) | Value::Number(_) => true,
                Value::Array(items) => items.iter().all(Value::is_string),
                _ => false,
            })
        }),
        _ => false,
    };
    if !fits {
        return Err(bad(format!("'{key}' is not a dialog answer")));
    }
    let mut size = JsonSize(0);
    if serde_json::to_writer(&mut size, answer).is_err() || size.0 > ANSWER_MAX {
        return Err(bad(format!("an answer must be at most {ANSWER_MAX} bytes")));
    }
    Ok(())
}

/// Counts compact JSON bytes without building the text.
struct JsonSize(usize);

impl std::io::Write for JsonSize {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn question_answer(item: &Value) -> bool {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    #[allow(dead_code)]
    struct Item {
        id: String,
        selected_options: Vec<String>,
        custom_input: Option<String>,
    }
    Item::deserialize(item).is_ok()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Limits {
    #[serde(default)]
    refresh: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct EventsSince {
    after: Option<i64>,
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LeadEvents {
    after: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LeadStart {
    #[serde(default)]
    fresh: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LeadSend<'a> {
    #[serde(borrow)]
    text: &'a str,
    #[serde(borrow)]
    request_id: Option<&'a str>,
    #[serde(default)]
    quiet: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LeadAnswer<'a> {
    #[serde(borrow)]
    dialog: &'a str,
    answer: IgnoredAny,
    #[serde(borrow)]
    request_id: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Settle {
    index: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Job<'a> {
    #[serde(borrow)]
    name: &'a str,
    #[serde(borrow)]
    request_id: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct JobEnable<'a> {
    #[serde(borrow)]
    name: &'a str,
    #[serde(default)]
    ack: bool,
    #[serde(borrow)]
    request_id: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LaneList<'a> {
    #[serde(borrow)]
    op: &'a str,
    #[serde(default)]
    all: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LaneKey<'a> {
    #[serde(borrow)]
    op: &'a str,
    #[serde(borrow)]
    key: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LaneRead<'a> {
    #[serde(borrow)]
    op: &'a str,
    #[serde(borrow)]
    key: &'a str,
    count: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LanePause<'a> {
    #[serde(borrow)]
    op: &'a str,
    #[serde(borrow)]
    key: &'a str,
    #[serde(borrow)]
    reason: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LaneInterrupt<'a> {
    #[serde(borrow)]
    op: &'a str,
    #[serde(borrow)]
    key: &'a str,
    #[serde(borrow)]
    revision: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LaneAnswer<'a> {
    #[serde(borrow)]
    op: &'a str,
    #[serde(borrow)]
    key: &'a str,
    #[serde(borrow)]
    dialog: &'a str,
    answer: IgnoredAny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LaneSend<'a> {
    #[serde(borrow)]
    op: &'a str,
    #[serde(borrow)]
    key: &'a str,
    #[serde(borrow)]
    text: &'a str,
    #[serde(borrow)]
    id: Option<&'a str>,
    #[serde(borrow)]
    revision: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LaneClose<'a> {
    #[serde(borrow)]
    op: &'a str,
    #[serde(borrow)]
    key: &'a str,
    #[serde(borrow)]
    note: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct WebSend<'a> {
    #[serde(borrow)]
    room: &'a str,
    #[serde(borrow)]
    text: &'a str,
    reply_to: Option<i64>,
    #[serde(borrow)]
    request_id: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct WebPosts<'a> {
    #[serde(borrow)]
    room: Option<&'a str>,
    after: Option<i64>,
    before: Option<i64>,
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebRelease<'a> {
    #[serde(borrow)]
    room: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct WebRead<'a> {
    #[serde(borrow)]
    room: &'a str,
    upto: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct WebFile {
    post: i64,
    index: u32,
    offset: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct WebAnswer<'a> {
    #[serde(borrow)]
    question: &'a str,
    option: Option<u8>,
    #[serde(borrow)]
    text: Option<&'a str>,
    #[serde(borrow)]
    request_id: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebMute {
    minutes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebModels<'a> {
    #[serde(borrow)]
    lane: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebModelSet<'a> {
    #[serde(borrow)]
    lane: Option<&'a str>,
    #[serde(borrow)]
    handle: &'a str,
    #[serde(borrow)]
    session_id: &'a str,
    #[serde(borrow)]
    selector: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerDoctor<'a> {
    #[serde(borrow)]
    name: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct VoiceAudio<'a> {
    #[serde(borrow)]
    call: &'a str,
    seq: u64,
    #[serde(borrow)]
    pcm: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VoiceCall<'a> {
    #[serde(borrow)]
    call: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct VoiceNotes {
    after: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn code(method: &str, params: &Value) -> Option<&'static str> {
        admit(method, params).err().map(|r| r.code)
    }

    #[test]
    fn admits_every_browser_workflow_in_its_typed_shape() {
        let answer = json!({"answers": [{"id": "q", "selectedOptions": ["A"], "customInput": "C"}]});
        for (method, params) in [
            ("status", Value::Null),
            ("health", json!({})),
            ("limits", json!({"refresh": true})),
            ("events.since", json!({"after": 9, "limit": 100})),
            ("job.list", json!({})),
            ("worker.list", json!({})),
            ("voice.status", json!({})),
            ("lead.status", json!({})),
            ("web.lead.status", Value::Null),
            ("web.lead.watch", json!({})),
            ("lead.events.follow", Value::Null),
            ("lead.events", json!({"after": 3})),
            ("lead.inbox", json!({})),
            ("lead.start", json!({"fresh": true})),
            ("lead.send", json!({"text": "안녕", "request_id": "r1"})),
            ("lead.answer", json!({"dialog": "d", "answer": {"confirmed": false}})),
            ("lead.interrupt", json!({})),
            ("lead.confirm", json!({"index": 0})),
            ("lead.release", json!({"index": 2})),
            ("job.run", json!({"name": "backup", "request_id": "r2"})),
            ("job.enable", json!({"name": "backup", "ack": true})),
            ("job.disable", json!({"name": "backup"})),
            ("lane", json!({"op": "list", "all": true})),
            ("lane", json!({"op": "read", "key": "k", "count": 40})),
            ("lane", json!({"op": "pause", "key": "k", "reason": "wait"})),
            ("lane", json!({"op": "resume", "key": "k"})),
            ("lane", json!({"op": "interrupt", "key": "k", "revision": "1:2"})),
            ("lane", json!({"op": "answer", "key": "k", "dialog": "d", "answer": answer})),
            ("lane", json!({"op": "send", "key": "k", "text": "go", "id": "m", "revision": "1:2"})),
            ("lane", json!({"op": "close", "key": "k", "note": "done"})),
            ("web.send", json!({"room": "th-12", "text": "네", "reply_to": 3, "request_id": "r"})),
            ("web.posts", json!({"room": "home", "after": 0, "limit": 200})),
            ("web.posts", json!({})),
            ("web.posts", json!({"room": "th-3", "before": 40, "limit": 50})),
            ("web.release", json!({"room": "home"})),
            ("web.rooms", json!({})),
            ("web.read", json!({"room": "home", "upto": 9})),
            ("web.file", json!({"post": 4, "index": 0, "offset": 524_288})),
            ("web.answer", json!({"question": "q7", "option": 2, "request_id": "r"})),
            ("web.answer", json!({"question": "q7", "text": "다른 답", "request_id": "r"})),
            ("web.dialogs", Value::Null),
            ("web.status", json!({})),
            ("web.panel", json!({})),
            ("web.mute", json!({"minutes": 60})),
            ("web.mute", json!({"minutes": 0})),
            ("web.mute", json!({"minutes": 1440})),
            ("web.models", json!({})),
            ("web.models", json!({"lane": "k"})),
            ("web.model.set", json!({"handle": "lead", "session_id": "s", "selector": "anthropic/claude:high"})),
            ("worker.doctor", json!({"name": "pc-1"})),
            ("web.worker.check", json!({"name": "pc-1"})),
            ("voice.join", json!({})),
            ("voice.audio", json!({"call": "ab12", "seq": 3, "pcm": "AAAA"})),
            ("voice.leave", json!({"call": "ab12"})),
            ("voice.notes", json!({"after": 4})),
            ("voice.restart", json!({})),
        ] {
            assert_eq!(admit(method, &params), Ok(()), "{method} {params}");
        }
    }

    #[test]
    fn refuses_methods_and_lane_ops_outside_the_surface() {
        for (method, params) in [
            ("hub.stop", json!({})),
            ("config.reload", json!({})),
            ("worker.remove", json!({"name": "pc"})),
            ("worker.update", json!({})),
            ("slack.upload", json!({"channel": "c", "file": "/etc/passwd"})),
            ("telegram.reset", json!({})),
            ("lead.stop", json!({})),
            ("lead.model", json!({"model": "x/y"})),
            ("lead.accept_model", json!({})),
            ("voice.reply", json!({"voice": "v", "text": "t"})),
            ("whoami", json!({})),
            ("web.peer", json!({"pids": [1]})),
            ("slot", json!({})),
            ("lane", json!({"op": "open", "brief": "rm -rf"})),
            ("lane", json!({"op": "profile-revert", "name": "x"})),
            ("lane", json!({"op": "reopen", "key": "k"})),
            ("lane", json!({"op": "ceiling", "key": "k"})),
        ] {
            assert_eq!(code(method, &params), Some(NOT_ALLOWED), "{method} {params}");
        }
    }

    #[test]
    fn refuses_unknown_fields_wrong_types_and_out_of_bounds_values() {
        let long = |n: usize| "x".repeat(n);
        for (method, params) in [
            ("status", json!({"x": 1})),
            ("lead.status", json!([])),
            ("events.since", json!({"since_ms": 0})),
            ("events.since", json!({"limit": 0})),
            ("events.since", json!({"limit": 101})),
            ("lead.send", json!({"text": ""})),
            ("lead.send", json!({"text": long(LEAD_TEXT_MAX + 1)})),
            ("lead.send", json!({"text": "hi", "sender": "lead"})),
            ("lead.send", json!({"text": "hi", "request_id": long(ID_MAX + 1)})),
            ("lead.answer", json!({"dialog": "d", "answer": {"timedOut": true}})),
            ("lead.answer", json!({"dialog": "d", "answer": {"value": "a", "confirmed": true}})),
            ("lead.answer", json!({"dialog": "d", "answer": {"cancelled": false}})),
            ("lead.answer", json!({"dialog": "d", "answer": {"value": long(ANSWER_MAX)}})),
            ("lead.answer", json!({"dialog": "d", "answer": {"data": {"f": {"nested": 1}}}})),
            ("lead.answer", json!({"dialog": "d", "answer": {"answers": [{"id": "q", "selectedOptions": [], "timedOut": true}]}})),
            ("lead.confirm", json!({"index": -1})),
            ("job.run", json!({"name": "a\nb"})),
            ("job.run", json!({})),
            ("lane", json!({})),
            ("lane", json!({"op": "read", "key": "k", "count": 41})),
            ("lane", json!({"op": "send", "key": "k", "text": long(LANE_TEXT_MAX + 1)})),
            ("lane", json!({"op": "close", "key": "k", "message": "owner override"})),
            ("lane", json!({"op": "resume", "key": ""})),
            ("lane", json!({"op": "pause", "key": "k", "reason": long(NOTE_MAX + 1)})),
            ("web.send", json!({"room": "home", "text": "hi", "request_id": "r", "owner": true})),
            ("web.send", json!({"room": "../etc", "text": "hi", "request_id": "r"})),
            ("web.send", json!({"room": "home", "text": long(WEB_TEXT_MAX + 1), "request_id": "r"})),
            ("web.send", json!({"room": "home", "text": "hi"})),
            ("web.posts", json!({"limit": 201})),
            ("web.posts", json!({"after": 1, "before": 9})),
            ("web.release", json!({})),
            ("web.read", json!({"room": "-x", "upto": 1})),
            ("web.file", json!({"post": 1, "index": -1})),
            ("web.file", json!({"post": 1, "index": 0, "path": "/etc/passwd"})),
            ("web.answer", json!({"question": "q", "option": 1, "text": "t", "request_id": "r"})),
            ("web.answer", json!({"question": "q", "request_id": "r"})),
            ("web.answer", json!({"question": "q", "option": 10, "request_id": "r"})),
            ("web.answer", json!({"question": long(17), "option": 1, "request_id": "r"})),
            ("web.mute", json!({"minutes": 1441})),
            ("web.mute", json!({"minutes": -1})),
            ("web.mute", json!({})),
            ("web.panel", json!({"all": true})),
            ("web.model.set", json!({"selector": "x/y"})),
            ("web.model.set", json!({"handle": "lead", "session_id": "s", "selector": long(SELECTOR_MAX + 1)})),
            ("worker.doctor", json!({})),
            ("worker.doctor", json!({"name": "a b"})),
            ("web.worker.check", json!({})),
            ("web.worker.check", json!({"name": "a b"})),
            ("web.worker.check", json!({"name": "pc-1", "force": true})),
            ("voice.audio", json!({"call": "c", "seq": 1, "pcm": long(PCM_B64_MAX + 4)})),
            ("voice.audio", json!({"call": "c", "seq": 1, "pcm": "AA!A"})),
            ("voice.audio", json!({"call": long(CALL_MAX + 1), "seq": 1, "pcm": "AAAA"})),
            ("voice.leave", json!({})),
        ] {
            assert_eq!(code(method, &params), Some(BAD_REQUEST), "{method} {params}");
        }
    }
}
