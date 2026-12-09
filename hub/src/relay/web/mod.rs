//! Durable, owner-authenticated browser rooms. A persisted owner post is the intake work item;
//! the notification only reduces latency. Retries reconcile on the request ID in SQLite.
pub(crate) mod away;
mod delivery;
pub(crate) mod form;
pub(crate) mod questions;
mod threads;
mod uploads;
pub(crate) use delivery::run;

use super::intake::Shared;
use crate::config::{Config, valid_name};
use crate::host::{Runtime, lead::Lead};
use crate::lanes::{Lanes, attach};
use crate::proto::{code, method};
use crate::store::web::{NewPost, PostRow, WebDone, WebWrite};
use crate::store::{Store, StoreError};
use crate::sys::secrets::mask_all;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Notify, Semaphore, watch};

pub(crate) const NAME: &str = "web";
const TEXT_MAX: usize = 65_536;
const PAGE_MAX: usize = 200;
const FILE_CHUNK: i64 = 512 * 1024;
const CONCURRENT_UPLOADS: usize = 4;

pub(crate) struct Web {
    store: Store,
    config: watch::Receiver<Arc<Config>>,
    pub(crate) shared: Arc<Shared>,
    wake: Notify,
    upload_slots: Semaphore,
}

#[derive(Debug)]
pub(crate) struct WebError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}
impl WebError {
    fn bad(message: impl ToString) -> Self {
        Self {
            code: code::BAD_REQUEST,
            message: message.to_string(),
        }
    }
    fn refused(message: impl ToString) -> Self {
        Self {
            code: code::REFUSED,
            message: message.to_string(),
        }
    }
    fn internal(message: impl ToString) -> Self {
        Self {
            code: code::INTERNAL,
            message: message.to_string(),
        }
    }
    fn missing(message: &str) -> Self {
        Self {
            code: code::NOT_FOUND,
            message: message.into(),
        }
    }
}
impl From<StoreError> for WebError {
    fn from(e: StoreError) -> Self {
        Self::internal(e)
    }
}
fn params<T: DeserializeOwned>(v: &Value) -> Result<T, WebError> {
    serde_json::from_value(v.clone()).map_err(WebError::bad)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send<'a> {
    room: &'a str,
    text: &'a str,
    request_id: &'a str,
    #[serde(borrow)]
    reply_to: Option<ReplyTo<'a>>,
    #[serde(borrow, default)]
    files: Vec<uploads::Upload<'a>>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum ReplyTo<'a> {
    Reference(&'a str),
    Id(i64),
}

fn reply_id(room: &str, reference: &str) -> Option<i64> {
    let (target_room, id) = reference.strip_prefix("web:")?.split_once('/')?;
    if target_room != room
        || id.is_empty()
        || id.len() > 19
        || id.starts_with('0')
        || !id.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    id.parse().ok()
}

impl ReplyTo<'_> {
    fn in_room(self, room: &str) -> Result<i64, WebError> {
        match self {
            Self::Id(id) => Some(id).filter(|id| *id > 0),
            Self::Reference(reference) => reply_id(room, reference),
        }
        .ok_or_else(|| WebError::bad("reply target must be in this room"))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    room: Option<String>,
    after: Option<i64>,
    before: Option<i64>,
    limit: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    room: String,
    upto: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Room {
    room: String,
    reason: String,
    position: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    post: i64,
    index: u32,
    offset: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

pub(crate) struct Post {
    pub(crate) room: String,
    pub(crate) kind: &'static str,
    pub(crate) lane: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) text: String,
    pub(crate) seed: String,
    pub(crate) reply_to: Option<String>,
    pub(crate) files: Vec<attach::File>,
}

async fn insert(store: &Store, write: WebWrite) -> Result<(i64, bool), WebError> {
    match store.web(write).await? {
        WebDone::Posted { id, duplicate } => Ok((id, duplicate)),
        WebDone::Refused(why) => Err(WebError::refused(why)),
        WebDone::InvalidReply => Err(WebError::bad("reply target must be in this room")),
        _ => Err(WebError::internal("unexpected post receipt")),
    }
}
pub(crate) async fn post(store: &Store, p: Post) -> Result<i64, String> {
    post_with_category(store, p, None).await
}

/// Operations notices retain a safe category separate from their conversation text.
pub(crate) async fn ops_post(store: &Store, p: Post, category: &'static str) -> Result<i64, String> {
    post_with_category(store, p, Some(category)).await
}

async fn post_with_category(
    store: &Store,
    p: Post,
    category: Option<&'static str>,
) -> Result<i64, String> {
    room_name(&p.room).map_err(|e| e.message)?;
    let row = NewPost {
        room: p.room,
        kind: p.kind.into(),
        lane: p.lane,
        title: p.title.map(|s| mask_all(&s)),
        thread: None,
        text: mask_all(&p.text),
        seed: p.seed,
        reply_to: p.reply_to,
        digest: None,
        files: p
            .files
            .into_iter()
            .map(|f| (f.name, f.mime.into(), f.bytes))
            .collect(),
        question: None,
    };
    let post = Box::new(row);
    let write = match category {
        Some(category) => WebWrite::OpsPost { post, category },
        None => WebWrite::Post(post),
    };
    insert(store, write)
        .await
        .map(|(id, _)| id)
        .map_err(|e| e.message)
}
fn room_name(room: &str) -> Result<(), WebError> {
    if !valid_name(room) {
        return Err(WebError::bad("invalid room name"));
    }
    Ok(())
}
fn view(p: PostRow) -> Value {
    let question: Option<Value> = p
        .question
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    json!({
        "id":p.id, "room":p.room, "kind":p.kind, "message":format!("web:{}/{}",p.room,p.id),
        "lane":p.lane, "title":p.title, "thread":p.thread, "text":p.text,
        "created_ms":p.created_ms, "files":p.files, "question":question,
        "mark":p.mark, "read":p.read, "reply_to":p.reply_to, "request_id":p.request_id,
    })
}
impl Web {
    pub(crate) fn new(store: Store, config: watch::Receiver<Arc<Config>>) -> Arc<Self> {
        Arc::new(Self {
            store,
            config,
            shared: Arc::new(Shared::default()),
            wake: Notify::new(),
            upload_slots: Semaphore::new(CONCURRENT_UPLOADS),
        })
    }
    async fn send(&self, raw: &Value) -> Result<Value, WebError> {
        if raw["files"]
            .as_array()
            .is_some_and(|files| files.len() > uploads::COUNT_MAX)
        {
            return Err(WebError::bad("attach at most four files"));
        }
        let p = Send::deserialize(raw).map_err(|_| WebError::bad("invalid web.send fields"))?;
        room_name(p.room)?;
        if p.text.len() > TEXT_MAX
            || p.request_id.is_empty()
            || p.request_id.len() > 128
            || p.request_id.chars().any(char::is_control)
        {
            return Err(WebError::bad("message text or request ID exceeds its bounds"));
        }
        let reply_id = p.reply_to.map(|reply| reply.in_room(p.room)).transpose()?;
        if p.text.trim().is_empty() && p.files.is_empty() && reply_id.is_none() {
            return Err(WebError::bad("expected message text, files, or a reply"));
        }
        let _upload_slot = if p.files.is_empty() {
            None
        } else {
            Some(self.upload_slots.try_acquire().map_err(|_| {
                WebError::refused("web upload intake is busy; no message was sent")
            })?)
        };
        let files = uploads::validate(p.files)?;
        // Keep the original digest for existing text-only requests, including legacy numeric replies.
        let identity = if files.is_empty() {
            serde_json::to_vec(&(p.room, p.text, reply_id))
        } else {
            let hashes: Vec<_> = files
                .iter()
                .map(|(name, mime, bytes)| (name, mime, crate::config::sha256_hex(bytes)))
                .collect();
            serde_json::to_vec(&(p.room, p.text, reply_id, hashes))
        }
        .map_err(WebError::internal)?;
        let row = NewPost {
            room: p.room.into(),
            kind: "owner".into(),
            lane: None,
            thread: None,
            title: None,
            text: mask_all(p.text),
            seed: format!("send:{}", p.request_id),
            reply_to: reply_id.map(|id| format!("web:{}/{id}", p.room)),
            digest: Some(crate::config::sha256_hex(&identity)),
            question: None,
            files,
        };
        let (away_ms, language) = {
            let config = self.config.borrow();
            (crate::jobs::duration_ms(config.web.away), config.hub.language)
        };
        let (id, duplicate) = insert(
            &self.store,
            WebWrite::OwnerPost {
                post: Box::new(row),
                reply_id,
                away_ms,
                language,
            },
        )
        .await?;
        if !duplicate {
            self.wake.notify_one();
        }
        Ok(
            json!({"id":id,"message":format!("web:{}/{id}",p.room),"room":p.room,"duplicate":duplicate}),
        )
    }
    async fn posts(&self, p: Page) -> Result<Value, WebError> {
        if let Some(room) = &p.room {
            room_name(room)?;
        }
        let limit = p.limit.unwrap_or(50);
        if !(1..=PAGE_MAX).contains(&limit)
            || p.after.zip(p.before).is_some()
            || p.after.is_some_and(|n| n < 0)
            || p.before.is_some_and(|n| n <= 0)
        {
            return Err(WebError::bad("invalid page bounds"));
        }
        let forward = p.after.is_some();
        let mut rows = self
            .store
            .read(move |r| r.web_posts(p.room.as_deref(), p.after, p.before, limit + 1))
            .await?;
        if !forward {
            rows.reverse();
        }
        let mut items = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        for row in rows {
            if items.len() == limit {
                more = true;
                break;
            }
            let item = view(row);
            bytes += crate::hub::dispatch::json_size(&item).map_err(WebError::internal)? + 1;
            if bytes > crate::proto::MAX_LINE - 1024 {
                if items.is_empty() {
                    return Err(WebError::internal("post exceeds the control reply limit"));
                }
                more = true;
                break;
            }
            items.push(item);
        }
        if !forward {
            items.reverse();
        }
        let prev = items.first().and_then(|v| v["id"].as_i64());
        let next = items.last().and_then(|v| v["id"].as_i64());
        Ok(
            json!({"posts":items,"next":next.or(p.after).unwrap_or(0),"prev":prev.unwrap_or(0),"more":more}),
        )
    }
    pub(crate) async fn call<T: Runtime>(
        &self,
        lead: &Arc<Lead<T>>,
        lanes: &Arc<Lanes<T>>,
        name: &str,
        raw: &Value,
    ) -> Result<Value, WebError> {
        match name {
            method::WEB_SEND => {
                let room = raw["room"].as_str().ok_or_else(|| WebError::bad("expected a room"))?;
                lead.with_web_send(room, async || self.send(raw).await)
                    .await
                    .map_err(WebError::refused)?
            }
            method::WEB_POSTS => self.posts(params(raw)?).await,
            method::WEB_ROOMS => {
                let _: Empty = params(raw)?;
                let (rooms, positions) = self
                    .store
                    .read(|r| Ok((r.web_rooms()?, r.positions(NAME)?)))
                    .await?;
                let held: HashMap<_, _> = positions
                    .into_iter()
                    .filter_map(|p| p.held.map(|reason| (p.room, (reason, p.position))))
                    .collect();
                let rooms: Vec<_> = rooms
                    .into_iter()
                    .map(|r| {
                        let hold = held.get(&r.room);
                        json!({
                            "room":r.room, "kind":r.kind, "title":r.title, "parent":r.parent,
                            "status":r.status, "archived":r.archived, "unread":r.unread,
                            "last_ms":r.last_ms, "last_id":r.last_id,
                            "held":hold.map(|(reason, _)| reason),
                            "hold_position":hold.map(|(_, position)| *position),
                        })
                    })
                    .collect();
                Ok(json!({"rooms":rooms}))
            }
            method::WEB_READ => {
                let p: Read = params(raw)?;
                room_name(&p.room)?;
                if p.upto < 0 {
                    return Err(WebError::bad("negative read cursor"));
                }
                match self
                    .store
                    .web(WebWrite::Read {
                        room: p.room,
                        upto: p.upto,
                    })
                    .await?
                {
                    WebDone::Unread(n) => Ok(json!({"unread":n})),
                    _ => Err(WebError::internal("unexpected read receipt")),
                }
            }
            method::WEB_FILE => {
                let p: File = params(raw)?;
                let offset = p.offset.unwrap_or(0);
                if offset < 0 || p.post <= 0 {
                    return Err(WebError::bad("invalid file position"));
                }
                let part = self
                    .store
                    .read(move |r| r.web_file(p.post, i64::from(p.index), offset, FILE_CHUNK))
                    .await?
                    .ok_or_else(|| WebError::missing("file not found"))?;
                if offset > part.size {
                    return Err(WebError::bad("offset beyond file"));
                }
                Ok(
                    json!({"name":part.name,"mime":part.mime,"size":part.size,"offset":offset,"done":offset.saturating_add(part.data.len() as i64)>=part.size,"data_b64":crate::sys::base64::encode(&part.data)}),
                )
            }
            method::WEB_RELEASE => {
                use crate::store::relay::{RelayDone, RelayWrite};

                let p: Room = params(raw)?;
                room_name(&p.room)?;
                match self
                    .store
                    .relay(RelayWrite::ReleaseHold {
                        relay: NAME.into(),
                        room: p.room,
                        reason: p.reason,
                        position: p.position,
                    })
                    .await?
                {
                    RelayDone::HoldReleased(true) => {}
                    RelayDone::HoldReleased(false) => {
                        return Err(WebError::refused("the room hold changed; refresh the rooms"));
                    }
                    other => {
                        return Err(WebError::internal(format!(
                            "unexpected store answer {other:?}"
                        )));
                    }
                }
                self.shared.kick.notify_one();
                Ok(json!({}))
            }
            method::WEB_STATUS => {
                let _: Empty = params(raw)?;
                serde_json::to_value(self.shared.health()).map_err(WebError::internal)
            }
            method::WEB_ANSWER | method::WEB_DIALOGS => {
                questions::call(self, lead, lanes, name, raw).await
            }
            _ => Err(WebError {
                code: code::UNKNOWN_METHOD,
                message: "unknown web method".into(),
            }),
        }
    }
}
