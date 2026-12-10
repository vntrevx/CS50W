//! Same-origin gate authentication and bounded Lead RPCs over one WebSocket.

#[path = "chat.rs"]
mod chat;
#[path = "rpc.rs"]
mod rpc;
#[path = "workspace.rs"]
mod workspace;

pub use workspace::{Connection, LeadState, Workspace};

use crate::approvals::Decision;
use crate::board::Saved;
use crate::ops;
use crate::sessions::{Id as SessionId, Intent as SessionIntent, is_session_room};
use workspace::Pending;

use crate::socket::WebSocket;
use crate::ui::View;
use chat::History;
use futures_channel::mpsc::Receiver;
use futures_util::{FutureExt, SinkExt, StreamExt, pin_mut, select_biased};
use gloo_net::http::Request;
use gloo_net::websocket::{Message, WebSocketError};
use gloo_timers::future::TimeoutFuture;
use proto::gate::{Hello, UNPAIRED, Welcome};
use serde::Deserialize;
use web_sys::{RequestCache, RequestMode, RequestRedirect};
use workspace::SEND_UNCERTAIN;

const TOKEN_KEY: &str = "cs50w.token";
/// The last ordinary room. Actual OMP selection is private to each tab.
const ROOM_KEY: &str = "cataly.room";
const SESSION_KEY: &str = "cataly.omp-session";
/// The request whose arrival was not settled, so a reload can resend it under the same ID.
const PENDING_KEY: &str = "cataly.pending";
const HANDSHAKE_MS: u32 = 10_000;
/// Same-origin bootstrap: a local gate answers with its session marker, a tailnet gate 404s.
const LOCAL_SESSION: &str = "/api/local-session";
const LOCAL_HEADER: &str = "X-Cataly-Local";
/// Not a credential: the gate checks the socket's peer and Origin when a hello carries it.
const LOCAL_MARKER: &str = "local";
const PROBE_MS: u32 = 5_000;
const RECONNECT_MIN_MS: u32 = 500;
const RECONNECT_MAX_MS: u32 = 16_000;

/// Browser actions; reconnecting never repeats a send.
pub enum Cmd {
    Pair(String),
    Reconnect,
    Forget,
    Send(ops::SendMessage),
    /// Show this room (created by its first message when new).
    Room(String),
    Act(Act),
    Lane(crate::lane_board::LaneIntent),
    Session(SessionIntent),
    Ops(ops::Call),
    RefreshOps,
    RefreshApprovals,
    DecideApproval { ticket: String, decision: Decision },
    RespondForm { ticket: String, answer: crate::approvals::FormAnswer },
}

/// A button inside the shown room.
pub enum Act {
    Older,
    RecoveryRefresh,
    ReleaseRoom { room: String, position: i64, reason: String },
    SettleReceipt { inbox_id: i64, delivery_id: String, confirm: bool },
    File { post: i64, index: u32 },
    Source(ops::PostRef),
    Answer { post: ops::PostRef, question: String, choice: ops::Choice },
}

enum End {
    Rejected,
    Closed(String),
    Command(Cmd),
    Quit,
}

/// How this page's gate admits the browser, learned once per page load.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// The gate on this computer admits its own user; there is no code to pair or forget.
    Local,
    /// A saved or entered pairing code is required.
    Remote,
}

enum Probe {
    Local,
    Remote,
    Unavailable(String),
}

#[derive(Deserialize)]
struct LocalSession {
    token: String,
}

/// Only connection attempts are retried. A dropped socket's writes are never replayed.
struct Reconnect {
    delay_ms: u32,
    timer: Option<TimeoutFuture>,
}

impl Reconnect {
    const fn new() -> Self {
        Self { delay_ms: RECONNECT_MIN_MS, timer: None }
    }

    fn schedule(&mut self, origin: Option<Origin>, saved: bool) {
        if origin == Some(Origin::Local) || saved {
            self.timer = Some(TimeoutFuture::new(self.delay_ms));
            self.delay_ms = (self.delay_ms * 2).min(RECONNECT_MAX_MS);
        }
    }

    async fn wait(&mut self) {
        if let Some(timer) = &mut self.timer {
            timer.await;
        } else {
            std::future::pending::<()>().await;
        }
    }
}

/// Asks the gate for a local session first, then falls back to a saved or entered pairing.
pub(crate) async fn run(
    commands: Receiver<Cmd>,
    workspace: Workspace,
    view: &View,
    mut token: Option<String>,
) {
    let mut link = Link {
        commands,
        workspace,
        view,
        history: History::default(),
        restore_session: None,
        navigation_generation: 0,
    };
    link.restore_room();
    let mut origin = None;
    let mut reconnect = Reconnect::new();
    let mut next = Some(Cmd::Reconnect);
    loop {
        let cmd = if let Some(cmd) = next.take() {
            cmd
        } else {
            let retry = reconnect.wait().fuse();
            pin_mut!(retry);
            select_biased! {
                cmd = link.commands.next().fuse() => match cmd {
                    Some(cmd) => cmd,
                    None => return,
                },
                () = retry => Cmd::Reconnect,
            }
        };
        let (candidate, pairing) = match cmd {
            Cmd::Pair(candidate)
                if origin == Some(Origin::Remote)
                    && token.is_none()
                    && !candidate.trim().is_empty() =>
            {
                (candidate, true)
            }
            Cmd::Reconnect => {
                reconnect.timer = None;
                let Some(candidate) = link.restore(&mut origin, token.as_deref()).await else {
                    reconnect.schedule(origin, token.is_some());
                    continue;
                };
                (candidate, false)
            }
            Cmd::Forget => {
                reconnect = Reconnect::new();
                token = None;
                link.reset(Connection::Unpaired, forget_token(None));
                continue;
            }
            Cmd::Send(_) => {
                link.finish_send(Some("연결한 뒤 요청을 보내 주세요.".into()));
                continue;
            }
            Cmd::Room(room) => {
                link.select_room(&room);
                continue;
            }
            Cmd::Act(Act::Source(target)) => {
                link.select_room(&target.room);
                if !link.workspace.messages.focus_post(&target) {
                    link.workspace.board.set_notice(true, "연결한 뒤 원본 메시지를 열어 주세요.".into());
                    link.workspace.update_notice();
                    link.render();
                }
                continue;
            }
            Cmd::Pair(_) | Cmd::Act(_) | Cmd::RefreshApprovals | Cmd::DecideApproval { .. }
            | Cmd::RespondForm { .. } | Cmd::Lane(_) | Cmd::Session(_) | Cmd::Ops(_) | Cmd::RefreshOps => {
                continue;
            }
        };

        // A restored or local session keeps the workspace in place while it connects.
        link.workspace.paired |= !pairing;
        link.workspace.local = origin == Some(Origin::Local);
        link.connection(Connection::Connecting, None);
        let end = match link.connect(&candidate).await {
            Ok(socket) => {
                reconnect = Reconnect::new();
                link.view.voice_authenticated(&candidate);
                // The local marker is not a credential and is fetched again on every load.
                let notice = if pairing {
                    let notice = save_token(&candidate).err();
                    token = Some(candidate);
                    notice
                } else {
                    None
                };
                link.workspace.paired = true;
                link.connection(Connection::Connected, notice);
                rpc::run(socket, &mut link).await
            }
            Err(end) => end,
        };
        match end {
            End::Rejected if origin == Some(Origin::Local) => link.connection(
                Connection::Offline,
                Some("이 컴퓨터의 게이트가 연결을 거절했어요. 다시 연결해 주세요.".into()),
            ),
            End::Rejected => {
                token = None;
                link.reset(
                    Connection::Unpaired,
                    forget_token(Some(
                        "연결 코드가 거절됐어요. 새 코드로 다시 연결해 주세요.",
                    )),
                );
            }
            End::Closed(why) => {
                let state = if link.workspace.paired {
                    Connection::Offline
                } else {
                    Connection::Unpaired
                };
                link.connection(state, Some(why));
                reconnect.schedule(origin, token.is_some());
            }
            End::Command(command) => next = Some(command),
            End::Quit => return,
        }
    }
}

struct Link<'a> {
    commands: Receiver<Cmd>,
    workspace: Workspace,
    view: &'a View,
    history: History,
    restore_session: Option<SessionId>,
    navigation_generation: u64,
}

impl Link<'_> {
    fn render(&self) {
        self.view.render(&self.workspace);
    }

    fn finish_send(&mut self, notice: Option<String>) {
        self.workspace.finish_send(notice);
        self.render();
    }

    /// Restore the tab's unresolved request identities without restoring or storing file bytes.
    fn restore_room(&mut self) {
        let saved = storage().and_then(|s| s.get_item(ROOM_KEY).ok().flatten());
        if let Some(room) = saved.filter(|room| !is_session_room(room) && ops::valid_room(room)) {
            self.workspace.board.room = room;
        }
        self.restore_session = pending_storage()
            .and_then(|s| s.get_item(SESSION_KEY).ok().flatten())
            .and_then(|id| SessionId::try_from(id).ok());
        self.workspace.messages.set_live(!self.workspace.board.in_thread());
        self.workspace.pending = load_pending();
        self.show_pending();
        self.render();
        if let Some(pending) = self.workspace.pending.iter().rev()
            .find(|p| p.room == self.workspace.board.room)
        {
            self.view.restore_draft(&pending.draft);
        }
    }

    fn show_pending(&mut self) {
        let workspace = &mut self.workspace;
        let mut waiting = false;
        for p in &workspace.pending {
            if p.room == workspace.board.room && !workspace.messages.has_request(&p.request_id) {
                workspace.messages.show_sending(p.request_id.clone(), p.draft.summary());
                workspace.messages.doubt_sending();
                waiting = true;
            }
        }
        workspace.send_notice = waiting.then(|| SEND_UNCERTAIN.into());
        workspace.update_notice();
    }

    fn reconcile_posts(&mut self) {
        let confirmed = self.workspace.reconcile_posts();
        if !confirmed.is_empty() {
            for pending in confirmed {
                self.view.confirm_draft(&pending.draft);
            }
            save_pending(&self.workspace.pending);
        }
    }

    /// Opens an ordinary room, without acting on the server's active OMP session.
    fn select_room(&mut self, room: &str) -> bool {
        if is_session_room(room) || !ops::valid_room(room) {
            let why = if is_session_room(room) {
                "OMP 대화는 세션 목록에서 열어 주세요."
            } else {
                "대화방 이름은 영문자나 숫자로 시작하고 영문자, 숫자, . @ _ - 만 쓸 수 있어요."
            };
            self.workspace.board.set_notice(true, why.into());
            self.workspace.update_notice();
            self.render();
            return false;
        }
        self.navigation_generation = self.navigation_generation.wrapping_add(1);
        self.remember_session(None);
        self.workspace.sessions.select(None);
        if let Some(storage) = storage() {
            drop(storage.set_item(ROOM_KEY, room));
        }
        self.show_room(room)
    }

    /// Shows a verified catalog entry; this changes only this tab.
    fn select_session(&mut self, id: SessionId) -> bool {
        let room = id.room();
        self.navigation_generation = self.navigation_generation.wrapping_add(1);
        self.remember_session(Some(&id));
        self.workspace.sessions.select(Some(id));
        self.show_room(&room)
    }

    fn forget_session_view(&mut self) {
        let room = storage().and_then(|s| s.get_item(ROOM_KEY).ok().flatten())
            .filter(|room| !is_session_room(room) && ops::valid_room(room));
        self.select_room(room.as_deref().unwrap_or(ops::HOME));
    }

    fn remember_session(&mut self, id: Option<&SessionId>) {
        self.restore_session = None;
        if let Some(storage) = pending_storage() {
            match id {
                Some(id) => drop(storage.set_item(SESSION_KEY, id.as_str())),
                None => drop(storage.remove_item(SESSION_KEY)),
            }
        }
    }

    fn show_room(&mut self, room: &str) -> bool {
        // The preview belongs to the room it was proven for.
        self.history.end_preview(&mut self.workspace);
        let changed = self.workspace.board.select_room(&mut self.workspace.messages, room);
        if changed {
            self.show_pending();
            self.workspace.update_notice();
            self.render();
            if self.workspace.sessions.selected.is_some()
                && let Some(pending) = self.workspace.pending.iter().rev()
                    .find(|pending| pending.room == self.workspace.board.room)
            {
                self.view.restore_draft(&pending.draft);
            }
        } else {
            self.render();
        }
        changed
    }

    /// Hands a downloaded attachment to the browser as a file.
    fn save_file(&mut self, saved: &Saved) {
        if save_blob(saved).is_err() {
            self.workspace
                .board
                .set_notice(true, "받은 첨부 파일을 저장하지 못했어요.".into());
            self.workspace.update_notice();
        }
    }

    fn connection(&mut self, connection: Connection, notice: Option<String>) {
        let view = &mut self.workspace;
        view.connection = connection;
        view.messages.set_connected(connection == Connection::Connected);
        view.lead = LeadState::Unknown;
        view.lead_session = None;
        view.model = None;
        view.connection_notice = notice;
        view.read_notice = None;
        view.update_notice();
        self.render();
    }

    /// Shows the pairing form, keeping the notice that led there.
    fn manual(&mut self) {
        let notice = self.workspace.connection_notice.take();
        self.connection(Connection::Unpaired, notice);
    }

    /// Starts a workspace without a session; `connection` is `Unpaired` or `Checking`.
    fn reset(&mut self, connection: Connection, notice: Option<String>) {
        if self.workspace.sessions.selected.is_some() || self.restore_session.is_some() {
            self.forget_session_view();
        }
        let view = &mut self.workspace;
        let mut fresh = Workspace::new(false);
        fresh.connection = connection;
        view.messages.reset();
        view.messages.set_connected(false);
        view.board.disconnect();
        std::mem::swap(&mut fresh.messages, &mut view.messages);
        std::mem::swap(&mut fresh.board, &mut view.board);
        fresh.pending = std::mem::take(&mut view.pending);
        fresh.submitted = view.submitted;
        fresh.finished = view.finished;
        fresh.send_notice = view
            .send_notice
            .take()
            .filter(|text| text == SEND_UNCERTAIN);
        fresh.connection_notice = notice;
        fresh.update_notice();
        *view = fresh;
        self.history = History::default();
        self.render();
    }

    /// Picks the session to resume: this computer's local marker, else the saved pairing code.
    async fn restore(
        &mut self,
        origin: &mut Option<Origin>,
        saved: Option<&str>,
    ) -> Option<String> {
        if *origin != Some(Origin::Remote) {
            match self.probe().await {
                Probe::Local => {
                    *origin = Some(Origin::Local);
                    return Some(LOCAL_MARKER.to_owned());
                }
                // Only the gate's explicit 404 permits a pairing code; anything else is retried.
                Probe::Unavailable(why) => {
                    self.connection(Connection::Offline, Some(why));
                    return None;
                }
                Probe::Remote => {
                    if origin.replace(Origin::Remote) == Some(Origin::Local) {
                        self.reset(Connection::Checking, None);
                    }
                    if saved.is_none() {
                        self.manual();
                    }
                }
            }
        }
        saved.map(str::to_owned)
    }

    /// Asks the gate whether it admits this browser locally; neither outcome shows the pairing form.
    async fn probe(&mut self) -> Probe {
        let state = if self.workspace.paired {
            Connection::Connecting
        } else {
            Connection::Checking
        };
        let notice = self.workspace.connection_notice.take();
        self.connection(state, notice);
        let request = local_session().fuse();
        let timer = TimeoutFuture::new(PROBE_MS).fuse();
        pin_mut!(request, timer);
        select_biased! {
            probe = request => probe,
            () = timer => probe_failed("응답 시간이 초과됐어요."),
        }
    }

    async fn connect(&mut self, token: &str) -> Result<WebSocket, End> {
        let url = gate_url().map_err(End::Closed)?;
        let mut socket = WebSocket::open(&url).map_err(End::Closed)?;
        {
            let handshake = authenticate(&mut socket, token).fuse();
            let timer = TimeoutFuture::new(HANDSHAKE_MS).fuse();
            pin_mut!(handshake, timer);
            loop {
                select_biased! {
                    result = handshake => { result?; break; },
                    () = timer => return Err(End::Closed("게이트 연결 시간이 초과됐어요.".into())),
                    cmd = self.commands.next().fuse() => match cmd {
                        Some(Cmd::Send(_)) => self.finish_send(
                            Some("연결한 뒤 요청을 보내 주세요.".into()),
                        ),
                        Some(Cmd::Room(room)) => drop(self.select_room(&room)),
                        Some(Cmd::Forget) => return Err(End::Command(Cmd::Forget)),
                        Some(Cmd::Pair(_) | Cmd::Reconnect | Cmd::Act(_)
                            | Cmd::RefreshApprovals | Cmd::DecideApproval { .. } | Cmd::RespondForm { .. }
                            | Cmd::Lane(_) | Cmd::Session(_) | Cmd::Ops(_) | Cmd::RefreshOps) => {}
                        None => return Err(End::Quit),
                    },
                }
            }
        }
        Ok(socket)
    }
}

async fn authenticate(socket: &mut WebSocket, token: &str) -> Result<(), End> {
    let hello = serde_json::to_string(&Hello {
        token: token.to_owned(),
    })
    .map_err(|e| End::Closed(e.to_string()))?;
    socket.send(Message::Text(hello)).await.map_err(ended)?;
    match socket.next().await {
        Some(Ok(Message::Text(text))) => {
            let welcome: Welcome = serde_json::from_str(&text)
                .map_err(|_| End::Closed("게이트 인증 응답을 확인할 수 없어요.".into()))?;
            if welcome.gate.trim().is_empty() {
                return Err(End::Closed("게이트 인증 응답을 확인할 수 없어요.".into()));
            }
            Ok(())
        }
        Some(Err(error)) => Err(ended(error)),
        Some(Ok(Message::Bytes(_))) | None => {
            Err(End::Closed("게이트 인증 응답을 확인할 수 없어요.".into()))
        }
    }
}

fn ended(error: WebSocketError) -> End {
    match error {
        WebSocketError::ConnectionClose(close) if close.code == UNPAIRED => End::Rejected,
        _ => End::Closed(format!("게이트 연결이 끊어졌어요: {error}")),
    }
}

/// `wss://<this origin>/ws` (`ws://` when the page itself is plain HTTP).
fn gate_url() -> Result<String, String> {
    let location = web_sys::window().ok_or("no window")?.location();
    let host = location.host().map_err(|_| "no host")?;
    let scheme = match location.protocol().map_err(|_| "no protocol")?.as_str() {
        "http:" => "ws",
        _ => "wss",
    };
    Ok(format!("{scheme}://{host}/ws"))
}

/// Sent only to this origin; the custom header makes any other origin's request need a preflight.
async fn local_session() -> Probe {
    let response = match Request::get(LOCAL_SESSION)
        .header(LOCAL_HEADER, "1")
        .mode(RequestMode::SameOrigin)
        .cache(RequestCache::NoStore)
        .redirect(RequestRedirect::Error)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return probe_failed(&error.to_string()),
    };
    match response.status() {
        200 => {}
        404 => return Probe::Remote,
        status => return probe_failed(&format!("HTTP {status}")),
    }
    match response
        .text()
        .await
        .map(|body| serde_json::from_str::<LocalSession>(&body))
    {
        Ok(Ok(session)) if session.token == LOCAL_MARKER => Probe::Local,
        _ => probe_failed("응답을 확인할 수 없어요."),
    }
}

fn probe_failed(why: &str) -> Probe {
    Probe::Unavailable(format!("이 컴퓨터의 게이트를 확인하지 못했어요. {why}"))
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok()?
}

/// A tab keeps its own unresolved writes across reconnect and reload.
fn pending_storage() -> Option<web_sys::Storage> {
    web_sys::window()?.session_storage().ok()?
}

fn load_pending() -> Vec<Pending> {
    let records = pending_storage().and_then(|s| s.get_item(PENDING_KEY).ok().flatten());
    let mut pending = if let Some(json) = records {
        serde_json::from_str::<Vec<Pending>>(&json).unwrap_or_default()
    } else {
        // Preserve the pre-upload client's one outstanding text request on upgrade.
        let legacy = storage().and_then(|s| s.get_item(PENDING_KEY).ok().flatten())
            .and_then(|json| serde_json::from_str::<Pending>(&json).ok());
        let migrated: Vec<_> = legacy.into_iter().collect();
        if !migrated.is_empty() && save_pending(&migrated)
            && let Some(storage) = storage()
        {
            drop(storage.remove_item(PENDING_KEY));
        }
        migrated
    };
    pending.retain(|p| ops::valid_room(&p.room));
    pending.truncate(workspace::PENDING_MAX);
    pending
}

/// Remembers request identities; actual attachment bytes never enter browser storage.
fn save_pending(pending: &[Pending]) -> bool {
    let Some(storage) = pending_storage() else {
        return false;
    };
    if pending.is_empty() {
        storage.remove_item(PENDING_KEY).is_ok()
    } else if let Ok(json) = serde_json::to_string(pending) {
        storage.set_item(PENDING_KEY, &json).is_ok()
    } else {
        false
    }
}

fn save_blob(saved: &Saved) -> Result<(), web_sys::wasm_bindgen::JsValue> {
    use web_sys::wasm_bindgen::JsCast;
    let document = web_sys::window()
        .and_then(|w| w.document())
        .ok_or("no document")?;
    let parts = web_sys::js_sys::Array::of1(&web_sys::js_sys::Uint8Array::from(
        saved.data.as_slice(),
    ));
    let blob = web_sys::Blob::new_with_u8_array_sequence(&parts)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)?;
    let anchor: web_sys::HtmlAnchorElement = document.create_element("a")?.dyn_into()?;
    anchor.set_href(&url);
    anchor.set_download(&saved.name);
    anchor.click();
    web_sys::Url::revoke_object_url(&url)
}

/// Returns the previously verified token, if browser storage is accessible.
#[must_use]
pub fn saved_token() -> Option<String> {
    storage()?
        .get_item(TOKEN_KEY)
        .ok()?
        .filter(|t| !t.is_empty())
}

fn save_token(token: &str) -> Result<(), String> {
    let unavailable = "이 브라우저에는 연결 코드를 저장할 수 없어요.";
    storage()
        .ok_or(unavailable)?
        .set_item(TOKEN_KEY, token)
        .map_err(|_| unavailable.into())
}

fn clear_token() -> Result<(), String> {
    let unavailable = "이 브라우저에 저장된 연결 코드를 삭제할 수 없어요.";
    storage()
        .ok_or(unavailable)?
        .remove_item(TOKEN_KEY)
        .map_err(|_| unavailable.into())
}

/// Clears the saved pairing code and adds any storage failure to `notice`.
fn forget_token(notice: Option<&str>) -> Option<String> {
    match (notice, clear_token().err()) {
        (Some(notice), Some(error)) => Some(format!("{notice} {error}")),
        (Some(notice), None) => Some(notice.to_owned()),
        (None, error) => error,
    }
}
