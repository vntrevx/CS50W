//! Typed browser calls and the hub replies they read. Each [`Call`] variant is one method of the
//! gate's browser surface ([`proto::web`]) with exactly that method's params, so neither page
//! text nor a hub reply ever chooses a method or a lane op. Every call passes the gate's own
//! admission check before it is sent.

use proto::web;
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// The web inbox room the first screen talks in.
pub(crate) const HOME: &str = "home";
/// Posts asked for per page.
pub(crate) const PAGE: u32 = 50;
/// Lane output entries one read shows.
pub(crate) const LANE_READ: u64 = 20;
const PAUSE_REASON: &str = "웹 작업공간에서 일시정지";
const CLOSE_NOTE: &str = "웹 작업공간에서 닫음";

/// Which posts of a room one `web.posts` page selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    /// The newest page, oldest first.
    Newest,
    /// Posts after this ID.
    After(i64),
    /// Posts before this ID.
    Before(i64),
}

/// A reply to a question post: one of its numbered options or free text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    Option(u8),
    Text(String),
}

/// Whose dialog an answer goes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DialogOwner {
    Lead,
    Lane(String),
}

/// One answer of an `ask` dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuestionAnswer {
    pub(crate) id: String,
    pub(crate) selected: Vec<String>,
    pub(crate) custom: Option<String>,
}

/// The answer shapes the hub forwards to a dialog.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DialogAnswer {
    Cancel,
    Confirm(bool),
    Value(String),
    Answers(Vec<QuestionAnswer>),
    Data(Map<String, Value>),
}

impl DialogAnswer {
    pub(crate) fn to_value(&self) -> Value {
        match self {
            Self::Cancel => json!({"cancelled": true}),
            Self::Confirm(confirmed) => json!({"confirmed": confirmed}),
            Self::Value(value) => json!({"value": value}),
            Self::Answers(items) => {
                let items: Vec<Value> = items
                    .iter()
                    .map(|item| {
                        let mut answer = Map::new();
                        answer.insert("id".into(), json!(item.id));
                        answer.insert("selectedOptions".into(), json!(item.selected));
                        if let Some(custom) = &item.custom {
                            answer.insert("customInput".into(), json!(custom));
                        }
                        Value::Object(answer)
                    })
                    .collect();
                json!({"answers": items})
            }
            Self::Data(data) => json!({"data": data}),
        }
    }
}

/// Every hub call the browser makes besides the Lead stream, its status and a chat send.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Call {
    /// A room's posts, or with no room the posts of every room (the notice feed).
    Posts {
        room: Option<String>,
        page: Page,
    },
    Rooms,
    MarkRead {
        room: String,
        upto: i64,
    },
    Release {
        room: String,
    },
    File {
        post: i64,
        index: u32,
        offset: u64,
    },
    Answer {
        question: String,
        choice: Choice,
        request_id: String,
    },
    Dialogs,
    InboxStatus,
    Panel,
    Mute {
        minutes: u64,
    },
    Models {
        lane: Option<String>,
    },
    SetModel {
        lane: Option<String>,
        handle: String,
        session_id: String,
        selector: String,
    },
    Jobs,
    JobRun {
        name: String,
        request_id: String,
    },
    JobEnable {
        name: String,
        ack: bool,
        request_id: String,
    },
    JobDisable {
        name: String,
        request_id: String,
    },
    WorkerDoctor {
        name: String,
    },
    /// A light recheck that honours the hub's cooldown; the doctor is the explicit diagnostic.
    WorkerCheck {
        name: String,
    },
    Limits {
        refresh: bool,
    },
    Health,
    LeadStart,
    LeadInterrupt,
    LeadInbox,
    LeadSettle {
        index: usize,
        confirm: bool,
    },
    DialogAnswer {
        owner: DialogOwner,
        dialog: String,
        answer: DialogAnswer,
        request_id: String,
    },
    Lanes,
    LaneRead {
        key: String,
    },
    LanePause {
        key: String,
    },
    LaneResume {
        key: String,
    },
    LaneInterrupt {
        key: String,
        revision: Option<String>,
    },
    LaneClose {
        key: String,
    },
}

impl Call {
    /// The method and params this call sends.
    pub(crate) fn request(&self) -> (&'static str, Value) {
        match self {
            Self::Posts { room, page } => {
                let mut params = Map::new();
                if let Some(room) = room {
                    params.insert("room".into(), json!(room));
                }
                match page {
                    Page::Newest => {}
                    Page::After(after) => drop(params.insert("after".into(), json!(after))),
                    Page::Before(before) => drop(params.insert("before".into(), json!(before))),
                }
                params.insert("limit".into(), json!(PAGE));
                (web::WEB_POSTS, Value::Object(params))
            }
            Self::Rooms => (web::WEB_ROOMS, json!({})),
            Self::MarkRead { room, upto } => (web::WEB_READ, json!({"room": room, "upto": upto})),
            Self::Release { room } => (web::WEB_RELEASE, json!({"room": room})),
            Self::File {
                post,
                index,
                offset,
            } => (
                web::WEB_FILE,
                json!({"post": post, "index": index, "offset": offset}),
            ),
            Self::Answer {
                question,
                choice,
                request_id,
            } => {
                let params = match choice {
                    Choice::Option(option) => {
                        json!({"question": question, "option": option, "request_id": request_id})
                    }
                    Choice::Text(text) => {
                        json!({"question": question, "text": text, "request_id": request_id})
                    }
                };
                (web::WEB_ANSWER, params)
            }
            Self::Dialogs => (web::WEB_DIALOGS, json!({})),
            Self::InboxStatus => (web::WEB_STATUS, json!({})),
            Self::Panel => (web::WEB_PANEL, json!({})),
            Self::Mute { minutes } => (web::WEB_MUTE, json!({"minutes": minutes})),
            Self::Models { lane } => (web::WEB_MODELS, with_lane(lane.as_deref(), Map::new())),
            Self::SetModel {
                lane,
                handle,
                session_id,
                selector,
            } => {
                let mut params = Map::new();
                params.insert("handle".into(), json!(handle));
                params.insert("session_id".into(), json!(session_id));
                params.insert("selector".into(), json!(selector));
                (web::WEB_MODEL_SET, with_lane(lane.as_deref(), params))
            }
            Self::Jobs => (web::JOB_LIST, json!({})),
            Self::JobRun { name, request_id } => (
                web::JOB_RUN,
                json!({"name": name, "request_id": request_id}),
            ),
            Self::JobEnable {
                name,
                ack,
                request_id,
            } => (
                web::JOB_ENABLE,
                json!({"name": name, "ack": ack, "request_id": request_id}),
            ),
            Self::JobDisable { name, request_id } => (
                web::JOB_DISABLE,
                json!({"name": name, "request_id": request_id}),
            ),
            Self::WorkerDoctor { name } => (web::WORKER_DOCTOR, json!({"name": name})),
            Self::WorkerCheck { name } => (web::WORKER_CHECK, json!({"name": name})),
            Self::Limits { refresh } => (web::LIMITS, json!({"refresh": refresh})),
            Self::Health => (web::HEALTH, json!({})),
            Self::LeadStart => (web::LEAD_START, json!({})),
            Self::LeadInterrupt => (web::LEAD_INTERRUPT, json!({})),
            Self::LeadInbox => (web::LEAD_INBOX, json!({})),
            Self::LeadSettle { index, confirm } => (
                if *confirm {
                    web::LEAD_CONFIRM
                } else {
                    web::LEAD_RELEASE
                },
                json!({"index": index}),
            ),
            Self::DialogAnswer {
                owner: DialogOwner::Lead,
                dialog,
                answer,
                request_id,
            } => (
                web::LEAD_ANSWER,
                json!({"dialog": dialog, "answer": answer.to_value(), "request_id": request_id}),
            ),
            Self::DialogAnswer {
                owner: DialogOwner::Lane(key),
                dialog,
                answer,
                ..
            } => (
                web::LANE,
                json!({"op": "answer", "key": key, "dialog": dialog, "answer": answer.to_value()}),
            ),
            Self::Lanes => (web::LANE, json!({"op": "list"})),
            Self::LaneRead { key } => (
                web::LANE,
                json!({"op": "read", "key": key, "count": LANE_READ}),
            ),
            Self::LanePause { key } => (
                web::LANE,
                json!({"op": "pause", "key": key, "reason": PAUSE_REASON}),
            ),
            Self::LaneResume { key } => (web::LANE, json!({"op": "resume", "key": key})),
            Self::LaneInterrupt { key, revision } => {
                let mut params = Map::new();
                params.insert("op".into(), json!("interrupt"));
                params.insert("key".into(), json!(key));
                if let Some(revision) = revision {
                    params.insert("revision".into(), json!(revision));
                }
                (web::LANE, Value::Object(params))
            }
            Self::LaneClose { key } => (
                web::LANE,
                json!({"op": "close", "key": key, "note": CLOSE_NOTE}),
            ),
        }
    }

    /// The call's method and params once the gate's own admission rule accepts them.
    ///
    /// # Errors
    /// The gate's refusal, so nothing it would refuse leaves the browser.
    pub(crate) fn checked(&self) -> Result<(&'static str, Value), String> {
        let (method, params) = self.request();
        web::admit(method, &params)
            .map(|()| (method, params))
            .map_err(|refusal| refusal.message)
    }

    /// Whether the call changes something on the hub. Such calls are never repeated by the page.
    pub(crate) const fn mutates(&self) -> bool {
        matches!(
            self,
            Self::MarkRead { .. }
                | Self::Release { .. }
                | Self::Answer { .. }
                | Self::Mute { .. }
                | Self::SetModel { .. }
                | Self::JobRun { .. }
                | Self::JobEnable { .. }
                | Self::JobDisable { .. }
                | Self::LeadStart
                | Self::LeadInterrupt
                | Self::LeadSettle { .. }
                | Self::DialogAnswer { .. }
                | Self::LanePause { .. }
                | Self::LaneResume { .. }
                | Self::LaneInterrupt { .. }
                | Self::LaneClose { .. }
        )
    }

    /// Milliseconds the page waits for the reply. Changes, worker checks and fresh limit reads
    /// wait as long as the gate does for the hub.
    pub(crate) const fn deadline_ms(&self) -> f64 {
        if self.mutates()
            || matches!(
                self,
                Self::WorkerDoctor { .. } | Self::Limits { refresh: true }
            )
        {
            35_000.0
        } else {
            10_000.0
        }
    }

    /// Whether `other` reads the same thing, so a poll need not be sent twice at once.
    pub(crate) fn same_read(&self, other: &Self) -> bool {
        if self.mutates() || other.mutates() {
            return false;
        }
        match (self, other) {
            (Self::Posts { room: a, .. }, Self::Posts { room: b, .. }) => a == b,
            (Self::File { .. }, Self::File { .. }) => true,
            _ => std::mem::discriminant(self) == std::mem::discriminant(other),
        }
    }

    /// What a change acts on, without its request ID or answer, so one target's buttons stay
    /// disabled while any change of it is in flight.
    pub(crate) fn target(&self) -> String {
        match self {
            Self::DialogAnswer { owner, dialog, .. } => format!("dialog:{owner:?}:{dialog}"),
            Self::Answer { question, .. } => format!("question:{question}"),
            Self::JobRun { name, .. }
            | Self::JobEnable { name, .. }
            | Self::JobDisable { name, .. } => format!("job:{name}"),
            Self::LanePause { key }
            | Self::LaneResume { key }
            | Self::LaneInterrupt { key, .. }
            | Self::LaneClose { key } => format!("lane:{key}"),
            Self::SetModel { lane, .. } => format!("model:{lane:?}"),
            Self::Mute { .. } => "mute".into(),
            other => format!("{other:?}"),
        }
    }

    /// What the call does, in the owner's words, for notices about it.
    pub(crate) const fn label(&self) -> &'static str {
        match self {
            Self::Posts { room: Some(_), .. } => "대화 내역 읽기",
            Self::Posts { room: None, .. } => "알림 읽기",
            Self::Rooms => "대화방 목록 읽기",
            Self::MarkRead { .. } => "읽음 표시",
            Self::Release { .. } => "대화방 보류 해제",
            Self::File { .. } => "첨부 파일 받기",
            Self::Answer { .. } => "질문에 답하기",
            Self::Dialogs => "승인 요청 읽기",
            Self::InboxStatus => "웹 수신함 상태 읽기",
            Self::Panel => "운영 요약 읽기",
            Self::Mute { minutes: 0 } => "알림 다시 켜기",
            Self::Mute { .. } => "알림 끄기",
            Self::Models { .. } => "모델 목록 읽기",
            Self::SetModel { .. } => "모델 변경",
            Self::Jobs => "작업 목록 읽기",
            Self::JobRun { .. } => "작업 시험 실행",
            Self::JobEnable { .. } => "작업 재개",
            Self::JobDisable { .. } => "작업 보류",
            Self::WorkerDoctor { .. } => "워커 정밀 점검",
            Self::WorkerCheck { .. } => "워커 다시 확인",
            Self::Limits { .. } => "사용량 한도 읽기",
            Self::Health => "상태 점검 읽기",
            Self::LeadStart => "Lead 시작",
            Self::LeadInterrupt => "Lead 작업 중단",
            Self::LeadInbox => "Lead 수신함 읽기",
            Self::LeadSettle { confirm: true, .. } => "전달 확인",
            Self::LeadSettle { confirm: false, .. } => "다시 전달",
            Self::DialogAnswer { .. } => "승인 요청 답하기",
            Self::Lanes => "Lane 목록 읽기",
            Self::LaneRead { .. } => "Lane 출력 읽기",
            Self::LanePause { .. } => "Lane 일시정지",
            Self::LaneResume { .. } => "Lane 재개",
            Self::LaneInterrupt { .. } => "Lane 작업 중단",
            Self::LaneClose { .. } => "Lane 닫기",
        }
    }
}

fn with_lane(lane: Option<&str>, mut params: Map<String, Value>) -> Value {
    if let Some(lane) = lane {
        params.insert("lane".into(), json!(lane));
    }
    Value::Object(params)
}

/// `web.send` to `room`, checked like every other call.
///
/// # Errors
/// The gate's refusal of these params.
pub(crate) fn send_request(
    room: &str,
    text: &str,
    request_id: &str,
) -> Result<(&'static str, Value), String> {
    let params = json!({"room": room, "text": text, "request_id": request_id});
    web::admit(web::WEB_SEND, &params)
        .map(|()| (web::WEB_SEND, params))
        .map_err(|refusal| refusal.message)
}

/// Whether `room` is a room name the gate admits.
pub(crate) fn valid_room(room: &str) -> bool {
    web::admit(web::WEB_RELEASE, &json!({"room": room})).is_ok()
}

/// A random client request ID, or `None` when the browser has no crypto source.
pub(crate) fn request_id() -> Option<String> {
    let mut bytes = [0; 16];
    web_sys::window()?
        .crypto()
        .ok()?
        .get_random_values_with_u8_array(&mut bytes)
        .ok()?;
    Some(format!("web-{:032x}", u128::from_be_bytes(bytes)))
}

/// A hub error in the owner's words.
pub(crate) fn error_text(error: &proto::ErrorBody) -> String {
    match error.code.as_str() {
        web::NOT_ALLOWED => "브라우저에서 허용되지 않은 요청이에요.".into(),
        web::BAD_REQUEST => format!("요청 형식이 맞지 않아요. ({})", error.message),
        "busy" => "허브가 바빠요. 잠시 후 다시 시도해 주세요.".into(),
        "not_found" => format!("찾을 수 없어요. ({})", error.message),
        "unknown_method" => "이 허브는 아직 이 기능을 지원하지 않아요.".into(),
        "gate" => format!("게이트가 허브에 연결하지 못했어요. ({})", error.message),
        _ => error.message.clone(),
    }
}

// Replies. Fields the browser does not show are ignored; absent optional fields default.

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PostKind {
    Owner,
    Answer,
    Notice,
    Question,
    Lane,
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mark {
    Seen,
    Done,
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum QuestionState {
    Open,
    Answered,
    Chosen,
    Withdrawn,
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct FileRef {
    pub(crate) index: u32,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) mime: String,
    #[serde(default)]
    pub(crate) bytes: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct QuestionRef {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) options: Vec<String>,
    #[serde(default)]
    pub(crate) recommended: Option<i64>,
    pub(crate) state: QuestionState,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Post {
    pub(crate) id: i64,
    #[serde(default)]
    pub(crate) room: String,
    pub(crate) kind: PostKind,
    #[serde(default)]
    pub(crate) lane: Option<String>,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) files: Vec<FileRef>,
    #[serde(default)]
    pub(crate) question: Option<QuestionRef>,
    #[serde(default)]
    pub(crate) created_ms: i64,
    #[serde(default)]
    pub(crate) read: bool,
    #[serde(default)]
    pub(crate) mark: Option<Mark>,
    /// The thread room a lane post opens.
    #[serde(default)]
    pub(crate) thread: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct PostsPage {
    pub(crate) posts: Vec<Post>,
    #[serde(default)]
    pub(crate) next: Option<i64>,
    #[serde(default)]
    pub(crate) prev: Option<i64>,
    #[serde(default)]
    pub(crate) more: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Room {
    pub(crate) room: String,
    #[serde(default)]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) lane: Option<String>,
    #[serde(default)]
    pub(crate) status: Option<String>,
    #[serde(default)]
    pub(crate) archived: bool,
    #[serde(default)]
    pub(crate) unread: u32,
    #[serde(default)]
    pub(crate) last_ms: Option<i64>,
    #[serde(default)]
    pub(crate) held: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Rooms {
    pub(crate) rooms: Vec<Room>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SendReceipt {
    pub(crate) id: i64,
    #[serde(default)]
    pub(crate) duplicate: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct FileChunk {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) mime: String,
    pub(crate) size: u64,
    pub(crate) offset: u64,
    pub(crate) data_b64: String,
    pub(crate) done: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AnswerReply {
    #[serde(default)]
    pub(crate) outcome: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DialogKind {
    Approval,
    Confirm,
    Select,
    Input,
    Editor,
    Ask,
    Form,
    #[serde(other)]
    Unsupported,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct DialogQuestion {
    pub(crate) id: String,
    #[serde(rename = "question", default)]
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) options: Vec<String>,
    #[serde(default)]
    pub(crate) multi: bool,
    #[serde(default)]
    pub(crate) recommended: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Dialog {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) message: Option<String>,
    pub(crate) kind: DialogKind,
    #[serde(default)]
    pub(crate) options: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) secret: bool,
    #[serde(default)]
    pub(crate) questions: Option<Vec<DialogQuestion>>,
    #[serde(default)]
    pub(crate) html: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct DialogEntry {
    pub(crate) owner: String,
    #[serde(default)]
    pub(crate) lane: Option<String>,
    #[serde(default)]
    pub(crate) room: Option<String>,
    pub(crate) dialog: Dialog,
}

impl DialogEntry {
    /// Where its answer goes; `None` for an owner the browser does not know.
    pub(crate) fn owner(&self) -> Option<DialogOwner> {
        match (self.owner.as_str(), &self.lane) {
            ("lead", _) => Some(DialogOwner::Lead),
            ("lane", Some(key)) => Some(DialogOwner::Lane(key.clone())),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Dialogs {
    pub(crate) dialogs: Vec<DialogEntry>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct Host {
    pub(crate) state: String,
    pub(crate) causes: Vec<String>,
    pub(crate) text: String,
    pub(crate) load: Option<f64>,
    pub(crate) memory_free: Option<f64>,
    pub(crate) disk_free_gb: Option<f64>,
    pub(crate) sessions: u64,
    pub(crate) max_sessions: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct PanelLimit {
    pub(crate) provider: String,
    pub(crate) label: String,
    pub(crate) percent: Option<f64>,
    pub(crate) reset_ms: Option<i64>,
    pub(crate) high: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Issue {
    pub(crate) job: String,
    pub(crate) failures: u64,
    pub(crate) needs_ack: bool,
    pub(crate) text: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Fallback {
    pub(crate) model: String,
    pub(crate) limit: bool,
    pub(crate) cause: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct WorkerUpdate {
    pub(crate) at_ms: i64,
    pub(crate) pending: bool,
    pub(crate) text: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Worker {
    pub(crate) name: String,
    pub(crate) display: String,
    pub(crate) status: String,
    pub(crate) status_text: String,
    pub(crate) version: Option<String>,
    pub(crate) lanes: u64,
    pub(crate) max_lanes: u64,
    pub(crate) lost: u64,
    pub(crate) load_percent: Option<i64>,
    pub(crate) memory_free_percent: Option<i64>,
    pub(crate) disk_free_gb: Option<i64>,
    pub(crate) seen_ms: Option<i64>,
    pub(crate) checked_ms: Option<i64>,
    pub(crate) reason: Option<String>,
    pub(crate) os: Option<String>,
    pub(crate) arch: Option<String>,
    pub(crate) omp: Option<String>,
    pub(crate) repos: u64,
    pub(crate) tailscale: bool,
    pub(crate) update: Option<WorkerUpdate>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct People {
    pub(crate) lead: String,
    pub(crate) lead_text: String,
    pub(crate) model: Option<String>,
    pub(crate) fallback: Option<Fallback>,
    pub(crate) running: u64,
    pub(crate) waiting: u64,
    pub(crate) sessions: u64,
    pub(crate) workers: Vec<Worker>,
    pub(crate) workers_total: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Recent {
    pub(crate) at_ms: i64,
    pub(crate) kind: String,
    pub(crate) job: String,
    pub(crate) text: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct VoiceLine {
    pub(crate) state: String,
    pub(crate) text: String,
}

/// `web.panel`: the owner's operations summary.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct Panel {
    pub(crate) version: String,
    pub(crate) level: String,
    pub(crate) summary: String,
    pub(crate) reasons: String,
    pub(crate) host: Host,
    pub(crate) limits: Option<Vec<PanelLimit>>,
    pub(crate) jobs: u64,
    pub(crate) issues: Vec<Issue>,
    pub(crate) issues_total: u64,
    pub(crate) people: People,
    pub(crate) recent: Vec<Recent>,
    pub(crate) voice: Option<VoiceLine>,
    pub(crate) muted_until_ms: Option<i64>,
    pub(crate) default_mute_minutes: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Muted {
    #[serde(default)]
    pub(crate) muted_until_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct JobRun {
    pub(crate) started_ms: i64,
    pub(crate) ended_ms: Option<i64>,
    pub(crate) outcome: Option<String>,
    pub(crate) exit_code: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Job {
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) trigger: String,
    pub(crate) enabled: bool,
    pub(crate) dry_run: bool,
    pub(crate) state: String,
    pub(crate) held: bool,
    pub(crate) needs_ack: bool,
    pub(crate) next_due_ms: Option<i64>,
    pub(crate) error_streak: i64,
    pub(crate) last_error: Option<String>,
    pub(crate) last_run: Option<JobRun>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct JobList {
    pub(crate) jobs: Vec<Job>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct WorkerCheck {
    pub(crate) name: String,
    pub(crate) ok: bool,
    pub(crate) detail: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Doctor {
    pub(crate) workers: Map<String, Value>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct LimitWindow {
    pub(crate) label: String,
    pub(crate) used_percent: Option<f64>,
    pub(crate) reset_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct LimitAccount {
    pub(crate) provider: String,
    pub(crate) account: u64,
    pub(crate) windows: Vec<LimitWindow>,
    pub(crate) notes: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct Limits {
    pub(crate) accounts: Vec<LimitAccount>,
    pub(crate) stale: bool,
    pub(crate) fetched_ms: Option<i64>,
    pub(crate) error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct HealthCheck {
    pub(crate) name: String,
    pub(crate) level: String,
    pub(crate) detail: String,
    pub(crate) next: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Health {
    pub(crate) checks: Vec<HealthCheck>,
    pub(crate) warn: bool,
}

/// `web.status`: the web inbox relay's health.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct InboxHealth {
    pub(crate) state: String,
    pub(crate) reason: Option<String>,
    pub(crate) last_error: Option<String>,
    pub(crate) caught_up: bool,
}

/// One `lead.inbox` entry.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct InboxEntry {
    pub(crate) index: usize,
    pub(crate) state: String,
    pub(crate) sender: String,
    pub(crate) queued_ms: i64,
    pub(crate) preview: String,
}

/// One `lane list` row.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Lane {
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) worker: Option<String>,
    pub(crate) state: String,
    pub(crate) status: String,
    pub(crate) revision: Option<String>,
    pub(crate) held_by: Option<String>,
    pub(crate) reason: Option<String>,
    pub(crate) continue_with: Option<String>,
    pub(crate) lost: Option<String>,
    pub(crate) live: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct LaneEntry {
    pub(crate) kind: String,
    pub(crate) text: String,
}

/// `lane read`: a lane's live status and its latest output.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct LaneOutput {
    pub(crate) status: String,
    pub(crate) entries: Vec<LaneEntry>,
}

/// `web.models`: the selectable models of one live conversation.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct Models {
    pub(crate) current: Option<String>,
    pub(crate) handle: String,
    pub(crate) session_id: String,
    pub(crate) options: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ModelSet {
    pub(crate) model: String,
}
