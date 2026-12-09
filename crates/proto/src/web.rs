//! The browser surface: the only hub methods a paired browser may call through the gate, each
//! with typed and bounded params. Everything else is refused before it reaches the hub, so the
//! browser never gets a generic path to the owner's authority.

use serde::Deserialize;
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
/// Longest message to the Lead, in bytes. The hub's inbox holds 256 KiB including its envelope.
pub const LEAD_TEXT_MAX: usize = 200_000;
/// Most transcript entries one lane read returns (the hub's own ceiling).
pub const LANE_READ_MAX: u64 = 40;
/// Most events one `events.since` page asks for.
pub const EVENTS_LIMIT_MAX: u32 = 100;

/// Unary hub reads.
pub const STATUS: &str = "status";
pub const HEALTH: &str = "health";
pub const EVENTS_SINCE: &str = "events.since";
pub const JOB_LIST: &str = "job.list";
pub const WORKER_LIST: &str = "worker.list";
pub const VOICE_STATUS: &str = "voice.status";
pub const LEAD_EVENTS: &str = "lead.events";
pub const LEAD_INBOX: &str = "lead.inbox";
/// Owner actions.
pub const LEAD_SEND: &str = "lead.send";
pub const LEAD_CONFIRM: &str = "lead.confirm";
pub const LEAD_RELEASE: &str = "lead.release";
pub const JOB_DISABLE: &str = "job.disable";
/// The web inbox: rooms, posts, attachments and questions.
pub const WEB_SEND: &str = "web.send";
pub const WEB_POSTS: &str = "web.posts";
pub const WEB_ROOMS: &str = "web.rooms";
/// Actual OMP conversations. These take opaque session IDs, never filesystem paths.
pub const WEB_SESSIONS: &str = "web.sessions";
pub const WEB_SESSION_HISTORY: &str = "web.session.history";
pub const WEB_SESSION_CREATE: &str = "web.session.create";
pub const WEB_SESSION_OPEN: &str = "web.session.open";
pub const WEB_SESSION_REMOVE: &str = "web.session.remove";
pub const WEB_READ: &str = "web.read";
pub const WEB_FILE: &str = "web.file";
pub const WEB_ANSWER: &str = "web.answer";
/// Owner-only safe projections of pending, single-use OMP permission requests.
pub const WEB_APPROVALS: &str = "web.approvals";
pub const WEB_APPROVAL_DECIDE: &str = "web.approval.decide";
pub const WEB_FORMS: &str = "web.forms";
pub const WEB_FORM_RESPOND: &str = "web.form.respond";
pub const WEB_STATUS: &str = "web.status";
pub const WEB_RELEASE: &str = "web.release";
/// The owner's operations panel and its notification mute.
pub const WEB_PANEL: &str = "web.panel";
pub const WEB_MUTE: &str = "web.mute";
/// Owner operations with browser-specific inputs and projections.
pub const WEB_LIMITS: &str = "web.limits";
pub const WEB_LEAD_START: &str = "web.lead.start";
pub const WEB_JOB_PREVIEW: &str = "web.job.preview";
pub const WEB_JOB_ENABLE: &str = "web.job.enable";
pub const WEB_ALERTS: &str = "web.alerts";
pub const WEB_ALERT_READ: &str = "web.alert.read";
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
pub const WEB_VOICE_JOIN: &str = "web.voice.join";
pub const VOICE_AUDIO: &str = "voice.audio";
pub const VOICE_LEAVE: &str = "voice.leave";
pub const VOICE_NOTES: &str = "voice.notes";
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
mod lanes;
mod sessions;
pub use sessions::is_omp_session_id;

/// Lane operations; `params.op` selects one of [`LANE_OPS`].
pub const LANE: &str = "lane";
pub const LANE_OPS: [&str; 2] = ["list", "read"];
pub const WEB_LANES: &str = "web.lanes";
pub const WEB_LANE_DETAIL: &str = "web.lane.detail";
pub const WEB_LANE_ACTION: &str = "web.lane.action";
pub const WEB_LANE_OPEN: &str = "web.lane.open";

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
        STATUS | HEALTH | JOB_LIST | WORKER_LIST | VOICE_STATUS | LEAD_INBOX | LEAD_STATUS
        | LEAD_WATCH | EVENTS_FOLLOW | WEB_ROOMS | WEB_APPROVALS | WEB_FORMS | WEB_STATUS
        | WEB_PANEL | WEB_LIMITS | WEB_LEAD_START => empty(method, params),
        WEB_SESSIONS | WEB_SESSION_HISTORY | WEB_SESSION_CREATE | WEB_SESSION_OPEN | WEB_SESSION_REMOVE => {
            sessions::admit(method, params)
        }
        EVENTS_SINCE => {
            let p: EventsSince = shape(params)?;
            in_range("limit", p.limit, 1, EVENTS_LIMIT_MAX)
        }
        LEAD_EVENTS => shape::<LeadEvents>(params).map(drop),
        LEAD_SEND => {
            let p: LeadSend = shape(params)?;
            text("text", p.text, 1, LEAD_TEXT_MAX)?;
            optional_id("request_id", p.request_id)
        }
        WEB_APPROVAL_DECIDE => {
            let choice: ApprovalChoice = shape(params)?;
            if choice.ticket.len() != 32
                || !choice
                    .ticket
                    .bytes()
                    .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(bad("invalid approval ticket"));
            }
            match choice.decision {
                "approve_once" | "deny" => Ok(()),
                _ => Err(bad("choose approve_once or deny")),
            }
        }
        WEB_FORM_RESPOND => form_response(params),
        LEAD_CONFIRM | LEAD_RELEASE => {
            let p: Settle = shape(params)?;
            positive(p.inbox_id)?;
            id("delivery_id", p.delivery_id)
        }
        JOB_DISABLE => {
            let p: Job = shape(params)?;
            id("name", p.name)?;
            optional_id("request_id", p.request_id)
        }
        WEB_JOB_PREVIEW => id("name", object_shape::<JobPreview>(params)?.name),
        WEB_JOB_ENABLE => {
            let p: JobEnable = object_shape(params)?;
            id("name", p.name)?;
            id("request_id", p.request_id)
        }
        WEB_ALERTS => {
            let p: Alerts = object_shape(params)?;
            p.before.map_or(Ok(()), positive)?;
            in_range("limit", p.limit, 1, 50)
        }
        WEB_ALERT_READ => {
            let p: AlertRead = object_shape(params)?;
            room("room", p.room)?;
            positive(p.post)
        }
        LANE => lane(params),
        WEB_LANES => lanes::list(params),
        WEB_LANE_DETAIL => lanes::detail(params),
        WEB_LANE_ACTION => lanes::action(params),
        WEB_LANE_OPEN => lanes::open(params),
        WEB_SEND => web_send(params),
        WEB_POSTS => {
            let p: WebPosts = shape(params)?;
            p.room.map_or(Ok(()), |r| room("room", r))?;
            if p.after.is_some() && p.before.is_some() {
                return Err(bad("page after or before a post, not both"));
            }
            in_range("limit", p.limit, 1, WEB_POSTS_MAX)
        }
        WEB_READ => room("room", shape::<WebRead>(params)?.room),
        WEB_RELEASE => {
            let p: WebRelease = shape(params)?;
            room("room", p.room)?;
            text("reason", p.reason, 1, NOTE_MAX)?;
            if p.position < 0 {
                return Err(bad("negative hold position"));
            }
            Ok(())
        }
        WEB_FILE => shape::<WebFile>(params).map(drop),
        WEB_ANSWER => {
            let p: WebAnswer = shape(params)?;
            room("room", p.room)?;
            positive(p.post)?;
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
        WEB_VOICE_JOIN => {
            let p: VoiceJoin = object_shape(params)?;
            voice_token("offer_id", p.offer_id)?;
            p.replace.map_or(Ok(()), |value| voice_token("replace", value))
        }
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
        VOICE_NOTES => in_range("after", shape::<VoiceNotes>(params)?.after, 0, i64::MAX),
        WEB_MUTE => in_range(
            "minutes",
            Some(shape::<WebMute>(params)?.minutes),
            0,
            MUTE_MAX,
        ),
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

/// New owner operations take named fields, never positional arrays.
fn object_shape<'a, T: Deserialize<'a>>(params: &'a Value) -> Result<T, Refusal> {
    if !params.is_null() && !params.is_object() {
        return Err(bad("expected a params object"));
    }
    shape(params)
}

/// A field can be omitted, but an explicit null is not a value of its type.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

fn positive(id: i64) -> Result<(), Refusal> {
    if id > 0 {
        Ok(())
    } else {
        Err(bad("expected a positive record ID"))
    }
}

fn web_send(params: &Value) -> Result<(), Refusal> {
    const BYTES: usize = 448 * 1024;
    if params["files"].as_array().is_some_and(|f| f.len() > 4) {
        return Err(bad("at most four files"));
    }
    let p: WebSend = shape(params)?;
    room("room", p.room)?;
    id("request_id", p.request_id)?;
    if let Some(reference) = p.reply_to {
        match reference {
            Quote::Id(n) => positive(n)?,
            Quote::Ref(s) => {
                let (origin, number) = s
                    .strip_prefix("web:")
                    .and_then(|v| v.split_once('/'))
                    .ok_or_else(|| bad("invalid post reference"))?;
                let n: i64 = number.parse().map_err(|_| bad("invalid post number"))?;
                positive(n)?;
                if origin != p.room || n.to_string() != number {
                    return Err(bad("expected an exact reference in this room"));
                }
            }
        }
    }
    text("text", p.text, 0, WEB_TEXT_MAX)?;
    if p.text.trim().is_empty() && p.reply_to.is_none() && p.files.is_empty() {
        return Err(bad("nothing to send"));
    }
    let mut size = 0;
    for file in p.files {
        text("name", file.name, 1, 128)?;
        if file.name.trim().is_empty() || file.name.ends_with(['.', ' '])
            || file.name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) {
            return Err(bad("expected a file name, not a path"));
        }
        text("mime", file.mime, 1, 127)?;
        let token = |s: &str| {
            let mut bytes = s.bytes();
            bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
                && bytes.all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
        };
        if !file
            .mime
            .split_once('/')
            .is_some_and(|(a, b)| token(a) && token(b))
        {
            return Err(bad("invalid file type"));
        }
        base64("file", file.base64, BYTES.div_ceil(3) * 4)?;
        if file.base64.is_empty() {
            return Err(bad("empty file"));
        }
        size += file.base64.len() / 4 * 3
            - (file.base64.len() - file.base64.trim_end_matches('=').len());
        if size > BYTES {
            return Err(bad("combined files exceed 448 KiB"));
        }
    }
    Ok(())
}

fn form_response(params: &Value) -> Result<(), Refusal> {
    if let Some(fields) = params["answer"]["fields"].as_array() {
        if !(1..=16).contains(&fields.len())
            || fields
                .iter()
                .any(|f| f["selected"].as_array().is_some_and(|a| a.len() > 32))
        {
            return Err(bad("too many form fields or selections"));
        }
    }
    let p: FormResponse = shape(params)?;
    if p.ticket.len() != 32
        || !p
            .ticket
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(bad("invalid form ticket"));
    }
    match p.answer {
        FormAction::Cancel {} | FormAction::Confirm { .. } => Ok(()),
        FormAction::Submit { fields } => {
            for f in fields {
                if let Some(value) = f.text {
                    text("text", value, 0, 8192)?;
                }
                if let Some(indexes) = f.selected {
                    let mut seen = 0u32;
                    for i in indexes {
                        if i >= 32 || seen & (1 << i) != 0 {
                            return Err(bad("invalid selection"));
                        }
                        seen |= 1 << i;
                    }
                }
            }
            Ok(())
        }
    }
}

fn text(field: &str, value: &str, min: usize, max: usize) -> Result<(), Refusal> {
    if (min..=max).contains(&value.len()) {
        Ok(())
    } else {
        Err(bad(format!("{field} must be {min} to {max} bytes")))
    }
}

fn voice_token(field: &str, value: &str) -> Result<(), Refusal> {
    if value.len() == 32 && value.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(())
    } else {
        Err(bad(format!("{field} must be a 32-character lowercase hex token")))
    }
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
        Err(bad(format!(
            "{field} must be base64 of at most {max} characters"
        )))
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
struct ApprovalChoice<'a> {
    ticket: &'a str,
    decision: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settle<'a> {
    inbox_id: i64,
    delivery_id: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FormResponse<'a> {
    ticket: &'a str,
    #[serde(borrow)]
    answer: FormAction<'a>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum FormAction<'a> {
    Cancel {},
    Confirm {
        #[serde(rename = "confirmed")]
        _confirmed: bool,
    },
    Submit {
        #[serde(borrow)]
        fields: Vec<FormField<'a>>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FormField<'a> {
    text: Option<&'a str>,
    selected: Option<Vec<u8>>,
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
struct JobPreview<'a> {
    name: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobEnable<'a> {
    name: &'a str,
    #[serde(rename = "ack")]
    _ack: bool,
    request_id: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Alerts {
    #[serde(default, deserialize_with = "present")]
    before: Option<i64>,
    #[serde(default, deserialize_with = "present")]
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlertRead<'a> {
    room: &'a str,
    post: i64,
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
struct WebSend<'a> {
    #[serde(borrow)]
    room: &'a str,
    #[serde(borrow)]
    text: &'a str,
    #[serde(borrow)]
    reply_to: Option<Quote<'a>>,
    #[serde(default, borrow)]
    files: Vec<Upload<'a>>,
    #[serde(borrow)]
    request_id: &'a str,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(untagged)]
enum Quote<'a> {
    Id(i64),
    Ref(&'a str),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upload<'a> {
    name: &'a str,
    mime: &'a str,
    base64: &'a str,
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
    reason: &'a str,
    position: i64,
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
    room: &'a str,
    post: i64,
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
struct VoiceJoin<'a> {
    offer_id: &'a str,
    #[serde(default, borrow, deserialize_with = "present")]
    replace: Option<&'a str>,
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
    fn only_bounded_form_answers_and_same_room_uploads_cross_the_gate() {
        let form = |answer| json!({"ticket":"ab".repeat(16), "answer":answer});
        for answer in [
            json!({"action":"cancel"}),
            json!({"action":"confirm","confirmed":false}),
            json!({"action":"submit","fields":[{"selected":[0,31]}, {"text":"직접 입력"}]}),
        ] {
            assert_eq!(code(WEB_FORM_RESPOND, &form(answer)), None);
        }
        for answer in [
            json!({"action":"cancel","html":"<form>"}),
            json!({"action":"confirm","confirmed":"yes"}),
            json!({"action":"submit","fields":[{"text":"x".repeat(8193)}]}),
            json!({"action":"submit","fields":[{"selected":[1,1]}]}),
            json!({"action":"submit","fields":[{"selected":[32]}]}),
            json!({"action":"submit","fields":[]}),
        ] {
            assert_eq!(code(WEB_FORM_RESPOND, &form(answer)), Some(BAD_REQUEST));
        }
        let mut msg = json!({"room":"one","text":"","request_id":"r","files":[
            {"name":"설계.txt","mime":"text/plain","base64":"YQ=="}]});
        assert_eq!(code(WEB_SEND, &msg), None);
        msg["reply_to"] = json!("web:two/1");
        assert_eq!(code(WEB_SEND, &msg), Some(BAD_REQUEST));
        msg["reply_to"] = json!("web:one/1");
        assert_eq!(code(WEB_SEND, &msg), None);
        msg["files"][0]["name"] = json!("../plan");
        assert_eq!(code(WEB_SEND, &msg), Some(BAD_REQUEST));
        assert_eq!(code(LEAD_RELEASE, &json!({"index":1})), Some(BAD_REQUEST));
    }

    #[test]
    fn admits_every_browser_workflow_in_its_typed_shape() {
        for (method, params) in [
            ("status", Value::Null),
            ("health", json!({})),
            ("web.limits", json!({})),
            ("events.since", json!({"after": 9, "limit": 100})),
            ("job.list", json!({})),
            ("worker.list", json!({})),
            ("voice.status", json!({})),
            ("web.lead.status", Value::Null),
            ("web.lead.watch", json!({})),
            ("lead.events.follow", Value::Null),
            ("lead.events", json!({"after": 3})),
            ("lead.inbox", json!({})),
            ("web.lead.start", Value::Null),
            ("lead.send", json!({"text": "안녕", "request_id": "r1"})),
            ("lead.confirm", json!({"inbox_id":1,"delivery_id":"a"})),
            ("lead.release", json!({"inbox_id":2,"delivery_id":"b"})),
            ("web.job.preview", json!({"name": "backup"})),
            (
                "web.job.enable",
                json!({"name": "backup", "ack": true, "request_id": "r2"}),
            ),
            (
                "web.job.enable",
                json!({"name": "backup", "ack": false, "request_id": "r3"}),
            ),
            ("job.disable", json!({"name": "backup"})),
            ("web.alerts", json!({})),
            ("web.alerts", json!({"before": i64::MAX, "limit": 50})),
            ("web.alerts", json!({"limit": 1})),
            ("web.alert.read", json!({"room": "home", "post": 1})),
            ("lane", json!({"op": "list", "all": true})),
            ("lane", json!({"op": "read", "key": "k", "count": 40})),
            (
                "web.send",
                json!({"room": "th-12", "text": "네", "reply_to": 3, "request_id": "r"}),
            ),
            (
                "web.posts",
                json!({"room": "home", "after": 0, "limit": 200}),
            ),
            ("web.posts", json!({})),
            (
                "web.posts",
                json!({"room": "th-3", "before": 40, "limit": 50}),
            ),
            (
                "web.release",
                json!({"room":"home","reason":"delivery uncertain","position":0}),
            ),
            ("web.rooms", json!({})),
            ("web.read", json!({"room": "home", "upto": 9})),
            (
                "web.file",
                json!({"post": 4, "index": 0, "offset": 524_288}),
            ),
            (
                "web.answer",
                json!({"room":"home","post":7,"question": "q7", "option": 2, "request_id": "r"}),
            ),
            (
                "web.answer",
                json!({"room":"home","post":7,"question": "q7", "text": "다른 답", "request_id": "r"}),
            ),
            (WEB_APPROVALS, Value::Null),
            (
                WEB_APPROVAL_DECIDE,
                json!({"ticket":"ab".repeat(16),"decision":"approve_once"}),
            ),
            (
                WEB_APPROVAL_DECIDE,
                json!({"ticket":"ab".repeat(16),"decision":"deny"}),
            ),
            ("web.status", json!({})),
            ("web.panel", json!({})),
            ("web.mute", json!({"minutes": 60})),
            ("web.mute", json!({"minutes": 0})),
            ("web.mute", json!({"minutes": 1440})),
            ("web.models", json!({})),
            ("web.models", json!({"lane": "k"})),
            (
                "web.model.set",
                json!({"handle": "lead", "session_id": "s", "selector": "anthropic/claude:high"}),
            ),
            ("worker.doctor", json!({"name": "pc-1"})),
            ("web.worker.check", json!({"name": "pc-1"})),
            (WEB_VOICE_JOIN, json!({"offer_id": "ab".repeat(16)})),
            (
                WEB_VOICE_JOIN,
                json!({"offer_id": "ab".repeat(16), "replace": "cd".repeat(16)}),
            ),
            (
                "voice.audio",
                json!({"call": "ab12", "seq": 3, "pcm": "AAAA"}),
            ),
            ("voice.leave", json!({"call": "ab12"})),
            ("voice.notes", json!({"after": 4})),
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
            (
                "slack.upload",
                json!({"channel": "c", "file": "/etc/passwd"}),
            ),
            ("telegram.reset", json!({})),
            ("limits", json!({"refresh": true})),
            ("lead.start", json!({"fresh": true})),
            ("lead.interrupt", json!({})),
            ("job.run", json!({"name": "backup", "request_id": "r2"})),
            ("job.enable", json!({"name": "backup", "ack": true})),
            ("lead.stop", json!({})),
            ("lead.model", json!({"model": "x/y"})),
            ("lead.accept_model", json!({})),
            ("voice.join", json!({})),
            ("voice.restart", json!({})),
            ("voice.reply", json!({"voice": "v", "text": "t"})),
            ("whoami", json!({})),
            ("lead.status", json!({})),
            ("web.dialogs", json!({})),
            (
                "lead.answer",
                json!({"dialog":"d","answer":{"value":"Approve Once"}}),
            ),
            (
                "lane",
                json!({"op":"answer","key":"w-1","dialog":"d","answer":{"value":"Approve"}}),
            ),
            ("web.peer", json!({"pids": [1]})),
            ("slot", json!({})),
            ("lane", json!({"op": "open", "brief": "rm -rf"})),
            ("lane", json!({"op": "pause", "key": "k", "reason": "wait"})),
            ("lane", json!({"op": "resume", "key": "k"})),
            (
                "lane",
                json!({"op": "interrupt", "key": "k", "revision": "1:2"}),
            ),
            (
                "lane",
                json!({"op": "send", "key": "k", "text": "go", "id": "m", "revision": "1:2"}),
            ),
            ("lane", json!({"op": "close", "key": "k", "note": "done"})),
            ("lane", json!({"op": "profile-revert", "name": "x"})),
            ("lane", json!({"op": "reopen", "key": "k"})),
            ("lane", json!({"op": "ceiling", "key": "k"})),
        ] {
            assert_eq!(
                code(method, &params),
                Some(NOT_ALLOWED),
                "{method} {params}"
            );
        }
    }

    #[test]
    fn refuses_unknown_fields_wrong_types_and_out_of_bounds_values() {
        let long = |n: usize| "x".repeat(n);
        for (method, params) in [
            ("status", json!({"x": 1})),
            ("events.since", json!({"since_ms": 0})),
            ("events.since", json!({"limit": 0})),
            ("events.since", json!({"limit": 101})),
            ("lead.send", json!({"text": ""})),
            ("lead.send", json!({"text": long(LEAD_TEXT_MAX + 1)})),
            ("lead.send", json!({"text": "hi", "sender": "lead"})),
            (
                "lead.send",
                json!({"text": "hi", "request_id": long(ID_MAX + 1)}),
            ),
            (
                WEB_APPROVAL_DECIDE,
                json!({"ticket":"ab".repeat(16),"decision":"always"}),
            ),
            (
                WEB_APPROVAL_DECIDE,
                json!({"ticket":"ab".repeat(16),"decision":"deny","lane":"other"}),
            ),
            (
                WEB_APPROVAL_DECIDE,
                json!({"ticket":"AB".repeat(16),"decision":"deny"}),
            ),
            (
                WEB_APPROVAL_DECIDE,
                json!({"ticket":"ab".repeat(15),"decision":"deny"}),
            ),
            ("lead.confirm", json!({"index": -1})),
            (WEB_LIMITS, json!({"refresh": true})),
            (WEB_LEAD_START, json!({"fresh": true})),
            (WEB_JOB_PREVIEW, json!({"name": "a\nb"})),
            (WEB_JOB_PREVIEW, json!({})),
            (WEB_JOB_PREVIEW, json!(["backup"])),
            (WEB_JOB_PREVIEW, json!({"name":"backup","ack":true})),
            (WEB_JOB_ENABLE, json!({"name":"backup","ack":true})),
            (WEB_JOB_ENABLE, json!({"name":"backup","request_id":"r"})),
            (
                WEB_JOB_ENABLE,
                json!({"name":"backup","ack":"true","request_id":"r"}),
            ),
            (
                WEB_JOB_ENABLE,
                json!({"name":"backup","ack":true,"request_id":""}),
            ),
            (
                WEB_JOB_ENABLE,
                json!({"name":"backup","ack":true,"request_id":"r","run":true}),
            ),
            (WEB_ALERTS, json!({"after": 1})),
            (WEB_ALERTS, json!({"before": 0})),
            (WEB_ALERTS, json!({"before": -1})),
            (WEB_ALERTS, json!({"before": i64::MAX.unsigned_abs() + 1})),
            (WEB_ALERTS, json!({"before": null})),
            (WEB_ALERTS, json!({"limit": 0})),
            (WEB_ALERTS, json!({"limit": 51})),
            (WEB_ALERTS, json!({"limit": "10"})),
            (WEB_ALERTS, json!({"limit": null})),
            (WEB_ALERT_READ, json!({"room": "home", "post": 0})),
            (WEB_ALERT_READ, json!({"room": "home"})),
            (WEB_ALERT_READ, json!({"room": "../home", "post": 1})),
            (WEB_ALERT_READ, json!({"room": "home", "post": 1, "upto": 2})),
            ("lane", json!({})),
            ("lane", json!({"op": "read", "key": "k", "count": 41})),
            (
                "web.send",
                json!({"room": "home", "text": "hi", "request_id": "r", "owner": true}),
            ),
            (
                "web.send",
                json!({"room": "../etc", "text": "hi", "request_id": "r"}),
            ),
            (
                "web.send",
                json!({"room": "home", "text": long(WEB_TEXT_MAX + 1), "request_id": "r"}),
            ),
            ("web.send", json!({"room": "home", "text": "hi"})),
            ("web.posts", json!({"limit": 201})),
            ("web.posts", json!({"after": 1, "before": 9})),
            ("web.release", json!({})),
            ("web.read", json!({"room": "-x", "upto": 1})),
            ("web.file", json!({"post": 1, "index": -1})),
            (
                "web.file",
                json!({"post": 1, "index": 0, "path": "/etc/passwd"}),
            ),
            (
                "web.answer",
                json!({"question": "q", "option": 1, "text": "t", "request_id": "r"}),
            ),
            ("web.answer", json!({"question": "q", "request_id": "r"})),
            (
                "web.answer",
                json!({"question": "q", "option": 10, "request_id": "r"}),
            ),
            (
                "web.answer",
                json!({"question": long(17), "option": 1, "request_id": "r"}),
            ),
            ("web.mute", json!({"minutes": 1441})),
            ("web.mute", json!({"minutes": -1})),
            ("web.mute", json!({})),
            ("web.panel", json!({"all": true})),
            ("web.model.set", json!({"selector": "x/y"})),
            (
                "web.model.set",
                json!({"handle": "lead", "session_id": "s", "selector": long(SELECTOR_MAX + 1)}),
            ),
            ("worker.doctor", json!({})),
            ("worker.doctor", json!({"name": "a b"})),
            ("web.worker.check", json!({})),
            ("web.worker.check", json!({"name": "a b"})),
            ("web.worker.check", json!({"name": "pc-1", "force": true})),
            (WEB_VOICE_JOIN, json!({})),
            (WEB_VOICE_JOIN, json!(["ab".repeat(16)])),
            (WEB_VOICE_JOIN, json!({"offer_id": "AB".repeat(16)})),
            (WEB_VOICE_JOIN, json!({"offer_id": "ab".repeat(16), "replace": null})),
            (WEB_VOICE_JOIN, json!({"offer_id": "ab".repeat(16), "replace": true})),
            (WEB_VOICE_JOIN, json!({"offer_id": "ab".repeat(16), "replace": "cd".repeat(17)})),
            ("voice.notes", json!({"after": -1})),
            (
                "voice.audio",
                json!({"call": "c", "seq": 1, "pcm": long(PCM_B64_MAX + 4)}),
            ),
            ("voice.audio", json!({"call": "c", "seq": 1, "pcm": "AA!A"})),
            (
                "voice.audio",
                json!({"call": long(CALL_MAX + 1), "seq": 1, "pcm": "AAAA"}),
            ),
            ("voice.leave", json!({})),
        ] {
            assert_eq!(
                code(method, &params),
                Some(BAD_REQUEST),
                "{method} {params}"
            );
        }
    }
}
