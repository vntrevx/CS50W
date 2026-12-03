//! Same-origin gate authentication and bounded Lead RPCs over one WebSocket.

#[path = "chat.rs"]
mod chat;
#[path = "rpc.rs"]
mod rpc;
#[path = "workspace.rs"]
mod workspace;

pub use workspace::{Connection, LeadState, Workspace};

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
const HANDSHAKE_MS: u32 = 10_000;
/// Same-origin bootstrap: a local gate answers with its session marker, a tailnet gate 404s.
const LOCAL_SESSION: &str = "/api/local-session";
const LOCAL_HEADER: &str = "X-Cataly-Local";
/// Not a credential: the gate checks the socket's peer and Origin when a hello carries it.
const LOCAL_MARKER: &str = "local";
const PROBE_MS: u32 = 5_000;

/// Browser actions; reconnecting never repeats a send.
pub enum Cmd {
    Pair(String),
    Reconnect,
    Forget,
    Send(String),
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
    };
    let mut origin = None;
    let mut next = Some(Cmd::Reconnect);
    loop {
        let cmd = if let Some(cmd) = next.take() {
            cmd
        } else if let Some(cmd) = link.commands.next().await {
            cmd
        } else {
            return;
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
                let Some(candidate) = link.restore(&mut origin, token.as_deref()).await else {
                    continue;
                };
                (candidate, false)
            }
            Cmd::Forget => {
                token = None;
                link.reset(Connection::Unpaired, forget_token(None));
                continue;
            }
            Cmd::Send(_) => {
                link.finish_send(Some("연결한 뒤 요청을 보내 주세요.".into()));
                continue;
            }
            Cmd::Pair(_) => continue,
        };

        // A restored or local session keeps the workspace in place while it connects.
        link.workspace.paired |= !pairing;
        link.workspace.local = origin == Some(Origin::Local);
        link.connection(Connection::Connecting, None);
        let end = match link.connect(&candidate).await {
            Ok(socket) => {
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
}

impl Link<'_> {
    fn render(&self) {
        self.view.render(&self.workspace);
    }

    fn finish_send(&mut self, notice: Option<String>) {
        self.workspace.finish_send(notice);
        self.render();
    }

    fn connection(&mut self, connection: Connection, notice: Option<String>) {
        let view = &mut self.workspace;
        view.connection = connection;
        view.lead = LeadState::Unknown;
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
        let view = &mut self.workspace;
        let mut fresh = Workspace::new(false);
        fresh.connection = connection;
        view.messages.clear();
        std::mem::swap(&mut fresh.messages, &mut view.messages);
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
                        Some(Cmd::Forget) => return Err(End::Command(Cmd::Forget)),
                        Some(Cmd::Pair(_) | Cmd::Reconnect) => {}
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
