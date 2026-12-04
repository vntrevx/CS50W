//! What the workspace shows besides the Lead stream: rooms, notifications, approvals, lanes and
//! the operations views. Replies of [`Call`]s are applied here; the DOM reads the result.

use crate::ops::{
    self, Call, DialogEntry, Dialogs, Doctor, FileChunk, Health, InboxEntry, InboxHealth, Job,
    JobList, Lane, LaneOutput, Limits, Models, Muted, Page, Panel, Post, PostKind, PostsPage,
    Room, Rooms, WorkerCheck,
};
use crate::transcript::Transcript;
use proto::ErrorBody;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeMap;

/// The workspace views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    Chat,
    Alerts,
    Approvals,
    Lanes,
    Ops,
}

impl Tab {
    pub(crate) const ALL: [Self; 5] = [
        Self::Chat,
        Self::Alerts,
        Self::Approvals,
        Self::Lanes,
        Self::Ops,
    ];

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Alerts => "alerts",
            Self::Approvals => "approvals",
            Self::Lanes => "lanes",
            Self::Ops => "ops",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tab| tab.id() == id)
    }
}

/// Reads the page repeats while it is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Poll {
    Posts,
    Rooms,
    Alerts,
    Dialogs,
    Panel,
    Jobs,
    Limits,
    Health,
    Inbox,
    InboxStatus,
    Lanes,
    LaneOutput,
}

impl Poll {
    pub(crate) const ALL: [Self; 12] = [
        Self::Posts,
        Self::Rooms,
        Self::Alerts,
        Self::Dialogs,
        Self::Panel,
        Self::Jobs,
        Self::Limits,
        Self::Health,
        Self::Inbox,
        Self::InboxStatus,
        Self::Lanes,
        Self::LaneOutput,
    ];

    pub(crate) const fn index(self) -> usize {
        self as usize
    }

    /// How often this read repeats on `tab`; `None` when that view does not show it. A hidden
    /// page keeps only the reads that tell the owner something waits for them.
    pub(crate) const fn every_ms(self, tab: Tab, hidden: bool) -> Option<f64> {
        if hidden {
            return match self {
                Self::Rooms | Self::Dialogs => Some(30_000.0),
                _ => None,
            };
        }
        match (self, tab) {
            (Self::Posts, Tab::Chat) => Some(3_000.0),
            (Self::Dialogs, _) | (Self::LaneOutput, Tab::Lanes) => Some(5_000.0),
            (Self::Rooms, _) | (Self::Alerts, Tab::Alerts) | (Self::Lanes, Tab::Lanes) => {
                Some(10_000.0)
            }
            (Self::Panel | Self::Jobs | Self::Inbox, Tab::Ops) => Some(15_000.0),
            (Self::Alerts | Self::Panel, _) | (Self::InboxStatus, Tab::Ops) => Some(30_000.0),
            (Self::Limits | Self::Health, Tab::Ops) => Some(60_000.0),
            _ => None,
        }
    }

    /// The call this read sends now, if it has one.
    pub(crate) fn call(self, board: &Board) -> Option<Call> {
        Some(match self {
            Self::Posts => Call::Posts {
                room: Some(board.room.clone()),
                page: board.next.map_or(Page::Newest, Page::After),
            },
            Self::Rooms => Call::Rooms,
            Self::Alerts => Call::Posts {
                room: None,
                page: Page::Newest,
            },
            Self::Dialogs => Call::Dialogs,
            Self::Panel => Call::Panel,
            Self::Jobs => Call::Jobs,
            Self::Limits => Call::Limits { refresh: false },
            Self::Health => Call::Health,
            Self::Inbox => Call::LeadInbox,
            Self::InboxStatus => Call::InboxStatus,
            Self::Lanes => Call::Lanes,
            Self::LaneOutput => Call::LaneRead {
                key: board.lane_output.as_ref()?.0.clone(),
            },
        })
    }

    /// The read `call` is, if it is one of these.
    fn of(call: &Call) -> Option<Self> {
        Some(match call {
            Call::Posts { room: Some(_), .. } => Self::Posts,
            Call::Posts { room: None, .. } => Self::Alerts,
            Call::Rooms => Self::Rooms,
            Call::Dialogs => Self::Dialogs,
            Call::Panel => Self::Panel,
            Call::Jobs => Self::Jobs,
            Call::Limits { .. } => Self::Limits,
            Call::Health => Self::Health,
            Call::LeadInbox => Self::Inbox,
            Call::InboxStatus => Self::InboxStatus,
            Call::Lanes => Self::Lanes,
            Call::LaneRead { .. } => Self::LaneOutput,
            _ => return None,
        })
    }
}

/// Generation counters of the parts the DOM redraws when they change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Changed {
    pub(crate) rooms: u64,
    pub(crate) alerts: u64,
    pub(crate) dialogs: u64,
    pub(crate) lanes: u64,
    pub(crate) ops: u64,
    pub(crate) notice: u64,
    pub(crate) view: u64,
}

/// A downloading attachment; its declared size is checked against the hub's 24 MiB per post.
struct Download {
    post: i64,
    index: u32,
    data: Vec<u8>,
}

const DOWNLOAD_MAX: u64 = 24 * 1024 * 1024;
/// Newest notifications kept for the notification view.
const ALERTS_MAX: usize = 100;

/// A finished download for the page to save.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Saved {
    pub(crate) name: String,
    pub(crate) data: Vec<u8>,
}

/// What a reply asks the session to do next.
#[derive(Debug, Default)]
pub(crate) struct Effects {
    pub(crate) calls: Vec<Call>,
    pub(crate) polls: Vec<Poll>,
    pub(crate) save: Option<Saved>,
}

pub(crate) struct Board {
    pub(crate) tab: Tab,
    /// The conversation room shown in the chat view.
    pub(crate) room: String,
    /// The newest post ID of `room` read so far; posts after it are read next.
    pub(crate) next: Option<i64>,
    /// The cursor for older posts of `room`, while the hub has older ones.
    pub(crate) older: Option<i64>,
    pub(crate) rooms: Vec<Room>,
    pub(crate) alerts: Vec<Post>,
    pub(crate) dialogs: Vec<DialogEntry>,
    pub(crate) panel: Option<Panel>,
    pub(crate) jobs: Option<Vec<Job>>,
    pub(crate) limits: Option<Limits>,
    pub(crate) health: Option<Health>,
    pub(crate) inbox: Option<Vec<InboxEntry>>,
    pub(crate) inbox_health: Option<InboxHealth>,
    pub(crate) lanes: Option<Vec<Lane>>,
    pub(crate) lane_output: Option<(String, Option<LaneOutput>)>,
    pub(crate) doctor: Option<(String, Vec<WorkerCheck>)>,
    /// The model choice of the Lead (`None`) or one lane.
    pub(crate) models: Option<(Option<String>, Models)>,
    /// Targets of changes in flight, so their buttons stay disabled until the hub answers.
    working: Vec<String>,
    /// The latest outcome or failure, with whether it is a failure.
    pub(crate) notice: Option<(bool, String)>,
    /// Reads the hub does not know; they are not repeated.
    pub(crate) unsupported: Vec<Poll>,
    /// The highest post marked read per room by this page.
    marked: BTreeMap<String, i64>,
    download: Option<Download>,
    pub(crate) changed: Changed,
}

impl Default for Board {
    fn default() -> Self {
        Self::new()
    }
}

impl Board {
    pub(crate) fn new() -> Self {
        Self {
            tab: Tab::Chat,
            room: ops::HOME.to_owned(),
            next: None,
            older: None,
            rooms: Vec::new(),
            alerts: Vec::new(),
            dialogs: Vec::new(),
            panel: None,
            jobs: None,
            limits: None,
            health: None,
            inbox: None,
            inbox_health: None,
            lanes: None,
            lane_output: None,
            doctor: None,
            models: None,
            working: Vec::new(),
            notice: None,
            unsupported: Vec::new(),
            marked: BTreeMap::new(),
            download: None,
            changed: Changed::default(),
        }
    }

    /// Whether the chat room is a lane thread, which the lane answers instead of the Lead.
    pub(crate) fn in_thread(&self) -> bool {
        self.room.starts_with("th-")
    }

    pub(crate) fn room_entry(&self, room: &str) -> Option<&Room> {
        self.rooms.iter().find(|r| r.room == room)
    }

    /// The thread room of lane `key`, when the hub lists one.
    pub(crate) fn lane_room(&self, key: &str) -> Option<&str> {
        self.rooms
            .iter()
            .find(|r| r.lane.as_deref() == Some(key))
            .map(|r| r.room.as_str())
    }

    /// Unread posts in every room the owner still follows.
    pub(crate) fn unread(&self) -> u32 {
        self.rooms
            .iter()
            .filter(|r| !r.archived)
            .map(|r| r.unread)
            .fold(0, u32::saturating_add)
    }

    /// Open questions among the notifications.
    pub(crate) fn open_questions(&self) -> usize {
        self.alerts
            .iter()
            .filter(|post| {
                post.question
                    .as_ref()
                    .is_some_and(|q| q.state == ops::QuestionState::Open)
            })
            .count()
    }

    /// Whether a change of `call`'s target is in flight.
    pub(crate) fn is_working(&self, call: &Call) -> bool {
        self.working.contains(&call.target())
    }

    pub(crate) fn select_tab(&mut self, tab: Tab) -> bool {
        if self.tab == tab {
            return false;
        }
        self.tab = tab;
        self.changed.view += 1;
        true
    }

    /// Shows `room` in the chat view; its posts are read again from the newest page.
    pub(crate) fn select_room(&mut self, transcript: &mut Transcript, room: &str) -> bool {
        self.select_tab(Tab::Chat);
        if self.room == room || !ops::valid_room(room) {
            return false;
        }
        room.clone_into(&mut self.room);
        self.next = None;
        self.older = None;
        transcript.reset();
        transcript.set_live(!self.in_thread());
        self.changed.view += 1;
        self.changed.rooms += 1;
        true
    }

    /// Shows the output of lane `key` and reads it.
    pub(crate) fn select_lane(&mut self, key: &str) -> Call {
        if self.lane_output.as_ref().is_none_or(|(k, _)| k != key) {
            self.lane_output = Some((key.to_owned(), None));
            self.changed.lanes += 1;
        }
        Call::LaneRead {
            key: key.to_owned(),
        }
    }

    pub(crate) fn set_notice(&mut self, failed: bool, text: String) {
        if self.notice.as_ref() != Some(&(failed, text.clone())) {
            self.notice = Some((failed, text));
        }
        self.changed.notice += 1;
    }

    pub(crate) fn clear_notice(&mut self) {
        if self.notice.take().is_some() {
            self.changed.notice += 1;
        }
    }

    /// Forgets everything read from a hub, keeping the selected view, room and shown posts.
    pub(crate) fn disconnect(&mut self) {
        let (tab, room) = (self.tab, std::mem::take(&mut self.room));
        let notice = self.notice.take();
        let changed = self.changed;
        *self = Self::new();
        self.tab = tab;
        self.room = room;
        self.notice = notice;
        self.changed = Changed {
            rooms: changed.rooms + 1,
            alerts: changed.alerts + 1,
            dialogs: changed.dialogs + 1,
            lanes: changed.lanes + 1,
            ops: changed.ops + 1,
            notice: changed.notice + 1,
            view: changed.view + 1,
        };
    }

    /// A change was sent; its buttons wait for the answer.
    pub(crate) fn begin(&mut self, call: &Call) {
        if call.mutates() {
            self.working.push(call.target());
            self.touch(call);
        }
    }

    /// The call ended without an answer: the hub may or may not have done it.
    pub(crate) fn expire(&mut self, call: &Call) {
        self.finish(call);
        if let Call::File { .. } = call {
            self.download = None;
        }
        let text = if call.mutates() {
            format!(
                "{}: 응답 시간이 초과됐어요. 처리됐는지 목록을 새로 읽은 뒤 확인해 주세요.",
                call.label()
            )
        } else {
            format!("{}: 응답 시간이 초과됐어요.", call.label())
        };
        self.set_notice(true, text);
    }

    fn finish(&mut self, call: &Call) {
        if call.mutates()
            && let Some(at) = self.working.iter().position(|t| *t == call.target())
        {
            self.working.remove(at);
            self.touch(call);
        }
    }

    /// Marks the parts that show `call`'s result or its buttons as changed.
    fn touch(&mut self, call: &Call) {
        match call {
            Call::Answer { .. } => {
                self.changed.alerts += 1;
                self.changed.view += 1;
            }
            Call::MarkRead { .. } | Call::Release { .. } => self.changed.rooms += 1,
            Call::DialogAnswer { .. } => self.changed.dialogs += 1,
            Call::LanePause { .. }
            | Call::LaneResume { .. }
            | Call::LaneInterrupt { .. }
            | Call::LaneClose { .. }
            | Call::SetModel { lane: Some(_), .. } => self.changed.lanes += 1,
            _ => self.changed.ops += 1,
        }
    }

    /// Applies the hub's answer to `call`.
    pub(crate) fn apply(
        &mut self,
        transcript: &mut Transcript,
        call: &Call,
        reply: Result<Value, ErrorBody>,
    ) -> Effects {
        self.finish(call);
        let value = match reply {
            Ok(value) => value,
            Err(error) => return self.failed(call, &error),
        };
        let mut effects = Effects::default();
        if let Err(error) = self.read(transcript, call, value, &mut effects) {
            if let Call::File { .. } = call {
                self.download = None;
            }
            self.set_notice(
                true,
                format!("{}: 허브 응답을 읽을 수 없어요. ({error})", call.label()),
            );
        }
        effects
    }

    fn failed(&mut self, call: &Call, error: &ErrorBody) -> Effects {
        if let Call::File { .. } = call {
            self.download = None;
        }
        if error.code == "unknown_method"
            && let Some(poll) = Poll::of(call)
            && !self.unsupported.contains(&poll)
        {
            self.unsupported.push(poll);
            self.changed.ops += 1;
        }
        self.set_notice(true, format!("{}: {}", call.label(), ops::error_text(error)));
        // A refused change may be stale: show what is there now.
        Effects {
            polls: if call.mutates() {
                refreshes(call)
            } else {
                Vec::new()
            },
            ..Effects::default()
        }
    }

    #[allow(clippy::too_many_lines)]
    fn read(
        &mut self,
        transcript: &mut Transcript,
        call: &Call,
        value: Value,
        effects: &mut Effects,
    ) -> Result<(), serde_json::Error> {
        match call {
            Call::Posts {
                room: Some(room),
                page,
            } => {
                // A page of a room no longer shown is dropped.
                if *room == self.room {
                    let page_reply: PostsPage = parse(value)?;
                    self.posts(transcript, *page, page_reply, effects);
                }
            }
            Call::Posts { room: None, .. } => {
                let page: PostsPage = parse(value)?;
                let mut alerts: Vec<Post> = page
                    .posts
                    .into_iter()
                    .filter(|post| {
                        matches!(
                            post.kind,
                            PostKind::Notice | PostKind::Question | PostKind::Lane
                        )
                    })
                    .collect();
                alerts.sort_by_key(|post| std::cmp::Reverse(post.id));
                alerts.truncate(ALERTS_MAX);
                if alerts != self.alerts {
                    self.alerts = alerts;
                    self.changed.alerts += 1;
                }
            }
            Call::Rooms => {
                let rooms: Rooms = parse(value)?;
                if rooms.rooms != self.rooms {
                    self.rooms = rooms.rooms;
                    self.changed.rooms += 1;
                }
                effects.calls.extend(self.mark_read());
            }
            Call::MarkRead { room, upto } => {
                if let Some(entry) = self.rooms.iter_mut().find(|r| r.room == *room) {
                    entry.unread = value
                        .get("unread")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(0);
                }
                self.marked.insert(room.clone(), *upto);
            }
            Call::Dialogs => {
                let dialogs: Dialogs = parse(value)?;
                if dialogs.dialogs != self.dialogs {
                    self.dialogs = dialogs.dialogs;
                    self.changed.dialogs += 1;
                }
            }
            Call::Panel => {
                let panel: Panel = parse(value)?;
                if self.panel.as_ref() != Some(&panel) {
                    self.panel = Some(panel);
                    self.changed.ops += 1;
                }
            }
            Call::Mute { minutes } => {
                let muted: Muted = parse(value)?;
                if let Some(panel) = &mut self.panel {
                    panel.muted_until_ms = muted.muted_until_ms;
                }
                let text = match (minutes, muted.muted_until_ms) {
                    (0, _) | (_, None) => "알림을 다시 받아요.".to_owned(),
                    (_, Some(_)) => format!("알림을 {minutes}분 동안 끕니다."),
                };
                self.set_notice(false, text);
                self.changed.ops += 1;
                self.changed.alerts += 1;
            }
            Call::Jobs => {
                let jobs: JobList = parse(value)?;
                if self.jobs.as_ref() != Some(&jobs.jobs) {
                    self.jobs = Some(jobs.jobs);
                    self.changed.ops += 1;
                }
            }
            Call::Limits { .. } => {
                let limits: Limits = parse(value)?;
                if self.limits.as_ref() != Some(&limits) {
                    self.limits = Some(limits);
                    self.changed.ops += 1;
                }
            }
            Call::Health => {
                let health: Health = parse(value)?;
                if self.health.as_ref() != Some(&health) {
                    self.health = Some(health);
                    self.changed.ops += 1;
                }
            }
            Call::LeadInbox => {
                let inbox: Vec<InboxEntry> = parse(value)?;
                if self.inbox.as_ref() != Some(&inbox) {
                    self.inbox = Some(inbox);
                    self.changed.ops += 1;
                }
            }
            Call::InboxStatus => {
                let health: InboxHealth = parse(value)?;
                if self.inbox_health.as_ref() != Some(&health) {
                    self.inbox_health = Some(health);
                    self.changed.ops += 1;
                }
            }
            Call::Lanes => {
                let lanes: Vec<Lane> = parse(value)?;
                if self.lanes.as_ref() != Some(&lanes) {
                    self.lanes = Some(lanes);
                    self.changed.lanes += 1;
                }
            }
            Call::LaneRead { key } => {
                let output: LaneOutput = parse(value)?;
                if let Some((shown, current)) = &mut self.lane_output
                    && shown == key
                    && current.as_ref() != Some(&output)
                {
                    *current = Some(output);
                    self.changed.lanes += 1;
                }
            }
            Call::WorkerDoctor { name } => {
                let doctor: Doctor = parse(value)?;
                let checks = match doctor.workers.get(name) {
                    Some(checks) => serde_json::from_value(checks.clone())?,
                    None => Vec::new(),
                };
                self.doctor = Some((name.clone(), checks));
                self.changed.ops += 1;
            }
            Call::WorkerCheck { .. } => {
                let started = value.get("started").and_then(Value::as_bool) == Some(true);
                let text = if started {
                    "워커 확인을 시작했어요. 끝나면 운영 요약에 반영돼요."
                } else {
                    "최근에 확인했거나 다시 연결을 기다리는 중이라 지금은 확인하지 않아요."
                };
                self.set_notice(false, text.into());
                effects.polls.push(Poll::Panel);
            }
            Call::Models { lane } => {
                let models: Models = parse(value)?;
                self.models = Some((lane.clone(), models));
                if lane.is_some() {
                    self.changed.lanes += 1;
                } else {
                    self.changed.ops += 1;
                }
            }
            Call::SetModel { lane, .. } => {
                let set: ops::ModelSet = parse(value)?;
                self.set_notice(false, format!("모델을 {}(으)로 바꿨어요.", set.model));
                if self.models.as_ref().is_some_and(|(l, _)| l == lane) {
                    self.models = None;
                }
                effects.polls.extend(refreshes(call));
            }
            Call::File {
                post,
                index,
                offset,
            } => {
                let chunk: FileChunk = parse(value)?;
                self.chunk(*post, *index, *offset, chunk, effects);
            }
            Call::Answer { .. } => {
                let reply: ops::AnswerReply = parse(value)?;
                let text = reply.outcome.map_or_else(
                    || "답변을 보냈어요.".to_owned(),
                    |o| format!("답변을 보냈어요. {o}"),
                );
                self.set_notice(false, text);
                effects.polls.extend(refreshes(call));
            }
            Call::JobRun { name, .. } => {
                let count = value
                    .get("events")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                self.set_notice(
                    false,
                    format!("{name} 작업을 시험 실행했어요. 이벤트 {count}개가 기록됐어요."),
                );
                effects.polls.extend(refreshes(call));
            }
            Call::LaneClose { key } => {
                if self.lane_output.as_ref().is_some_and(|(k, _)| k == key) {
                    self.lane_output = None;
                }
                self.set_notice(false, format!("{} 완료", call.label()));
                effects.polls.extend(refreshes(call));
            }
            _ => {
                let detail = value.as_str().map(str::trim).filter(|t| !t.is_empty());
                let text = match detail {
                    Some(detail) => format!("{} 완료: {detail}", call.label()),
                    None => format!("{} 완료", call.label()),
                };
                self.set_notice(false, text);
                effects.polls.extend(refreshes(call));
            }
        }
        Ok(())
    }

    fn posts(
        &mut self,
        transcript: &mut Transcript,
        page: Page,
        reply: PostsPage,
        effects: &mut Effects,
    ) {
        let newest = reply.posts.iter().map(|p| p.id).max();
        let oldest = reply.posts.iter().map(|p| p.id).min();
        let next = reply.next.filter(|n| *n > 0).or(newest);
        let prev = reply.prev.filter(|p| *p > 0).or(oldest);
        let trimmed = transcript.upsert(reply.posts, matches!(page, Page::After(_)));
        match page {
            Page::Newest => {
                self.next = next.max(self.next);
                self.older = reply.more.then_some(prev).flatten();
            }
            Page::After(_) => {
                self.next = next.max(self.next);
                if reply.more {
                    effects.calls.push(Call::Posts {
                        room: Some(self.room.clone()),
                        page: Page::After(self.next.unwrap_or(0)),
                    });
                }
            }
            Page::Before(_) => self.older = reply.more.then_some(prev).flatten(),
        }
        if let Some(first) = trimmed {
            self.older = Some(first);
        }
        self.changed.view += 1;
        effects.calls.extend(self.mark_read());
    }

    /// Marks the shown room read up to its newest shown post, once per new post.
    fn mark_read(&self) -> Option<Call> {
        let upto = self.next?;
        let entry = self.room_entry(&self.room)?;
        let marked = self.marked.get(&self.room).copied();
        (self.tab == Tab::Chat && entry.unread > 0 && marked.is_none_or(|m| m < upto)).then(|| {
            Call::MarkRead {
                room: self.room.clone(),
                upto,
            }
        })
    }

    /// The call reading older posts of the shown room, while there are some.
    pub(crate) fn older_call(&self) -> Option<Call> {
        Some(Call::Posts {
            room: Some(self.room.clone()),
            page: Page::Before(self.older?),
        })
    }

    /// Starts downloading attachment `index` of `post`; one download runs at a time.
    pub(crate) fn start_download(&mut self, post: i64, index: u32) -> Option<Call> {
        if self.download.is_some() {
            self.set_notice(true, "다른 첨부 파일을 받는 중이에요.".into());
            return None;
        }
        self.download = Some(Download {
            post,
            index,
            data: Vec::new(),
        });
        self.set_notice(false, "첨부 파일을 받는 중이에요.".into());
        Some(Call::File {
            post,
            index,
            offset: 0,
        })
    }

    fn chunk(&mut self, post: i64, index: u32, offset: u64, chunk: FileChunk, effects: &mut Effects) {
        let Some(mut download) = self
            .download
            .take()
            .filter(|d| d.post == post && d.index == index)
        else {
            return;
        };
        let have = download.data.len() as u64;
        if chunk.offset != offset || offset != have || chunk.size > DOWNLOAD_MAX {
            self.set_notice(true, "첨부 파일의 크기나 위치가 맞지 않아 받기를 멈췄어요.".into());
            return;
        }
        let Some(bytes) = crate::base64::decode(&chunk.data_b64) else {
            self.set_notice(true, "첨부 파일 내용을 읽을 수 없어요.".into());
            return;
        };
        download.data.extend_from_slice(&bytes);
        if download.data.len() as u64 > chunk.size {
            self.set_notice(true, "첨부 파일이 알려준 크기보다 커서 받기를 멈췄어요.".into());
            return;
        }
        let received = download.data.len() as u64;
        if received == chunk.size {
            self.set_notice(false, format!("{} 파일을 받았어요.", chunk.name));
            effects.save = Some(Saved {
                name: chunk.name,
                data: download.data,
            });
        } else if chunk.done {
            self.set_notice(true, "첨부 파일이 중간에 끝났어요.".into());
        } else if received == have {
            self.set_notice(true, "허브가 첨부 파일의 다음 부분을 보내지 않았어요.".into());
        } else {
            effects.calls.push(Call::File {
                post,
                index,
                offset: received,
            });
            self.download = Some(download);
        }
    }
}

/// The reads whose result a change alters.
fn refreshes(call: &Call) -> Vec<Poll> {
    match call {
        Call::Answer { .. } => vec![Poll::Alerts, Poll::Posts, Poll::Dialogs],
        Call::DialogAnswer { .. } => vec![Poll::Dialogs, Poll::Posts],
        Call::Release { .. } | Call::MarkRead { .. } => vec![Poll::Rooms],
        Call::JobRun { .. } | Call::JobEnable { .. } | Call::JobDisable { .. } => {
            vec![Poll::Jobs, Poll::Panel]
        }
        Call::LeadStart | Call::LeadInterrupt => vec![Poll::Panel, Poll::Dialogs],
        Call::LeadSettle { .. } => vec![Poll::Inbox],
        Call::Mute { .. } | Call::SetModel { lane: None, .. } => vec![Poll::Panel],
        Call::LanePause { .. }
        | Call::LaneResume { .. }
        | Call::LaneInterrupt { .. }
        | Call::LaneClose { .. }
        | Call::SetModel { lane: Some(_), .. } => vec![Poll::Lanes, Poll::Rooms, Poll::LaneOutput],
        _ => Vec::new(),
    }
}

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, serde_json::Error> {
    serde_json::from_value(value)
}
