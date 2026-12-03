//! Same-origin gate authentication and bounded Lead RPCs over one WebSocket.

#[path = "chat.rs"]
mod chat;
#[path = "rpc.rs"]
mod rpc;
#[path = "workspace.rs"]
mod workspace;

pub use workspace::{ChatMessage, Connection, LeadState, Role, Workspace};

use chat::History;
use dioxus::prelude::*;
use futures_util::{FutureExt, SinkExt, StreamExt, pin_mut, select_biased};
use gloo_net::websocket::{Message, WebSocketError, futures::WebSocket};
use gloo_timers::future::TimeoutFuture;
use proto::gate::{Hello, UNPAIRED, Welcome};
use workspace::SEND_UNCERTAIN;

const TOKEN_KEY: &str = "cs50w.token";
const HANDSHAKE_MS: u32 = 10_000;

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

/// Restores a saved pairing and runs the browser's connection and workspace state machine.
pub async fn run(commands: UnboundedReceiver<Cmd>, workspace: Signal<Workspace>) {
    let mut link = Link {
        commands,
        workspace,
        history: History::default(),
    };
    let mut token = saved_token();
    link.workspace.write().paired = token.is_some();
    if token.is_none() {
        link.connection(Connection::Unpaired, None);
    }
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
            Cmd::Pair(candidate) if token.is_none() && !candidate.trim().is_empty() => {
                (candidate, true)
            }
            Cmd::Reconnect => {
                let Some(saved) = &token else { continue };
                (saved.clone(), false)
            }
            Cmd::Forget => {
                token = None;
                link.reset(None);
                continue;
            }
            Cmd::Send(_) => {
                link.workspace
                    .write()
                    .finish_send(Some("연결한 뒤 요청을 보내 주세요.".into()));
                continue;
            }
            Cmd::Pair(_) => continue,
        };

        link.connection(Connection::Connecting, None);
        let end = match link.connect(&candidate).await {
            Ok(socket) => {
                let notice = if pairing {
                    let notice = save_token(&candidate).err();
                    token = Some(candidate);
                    notice
                } else {
                    None
                };
                link.workspace.write().paired = true;
                link.connection(Connection::Connected, notice);
                rpc::run(socket, &mut link).await
            }
            Err(end) => end,
        };
        match end {
            End::Rejected => {
                token = None;
                link.reset(Some(
                    "연결 코드가 거절됐어요. 새 코드로 다시 연결해 주세요.",
                ));
            }
            End::Closed(why) => {
                let state = if token.is_some() {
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

struct Link {
    commands: UnboundedReceiver<Cmd>,
    workspace: Signal<Workspace>,
    history: History,
}

impl Link {
    fn connection(&mut self, connection: Connection, notice: Option<String>) {
        let mut view = self.workspace.write();
        view.connection = connection;
        view.lead = LeadState::Unknown;
        view.model = None;
        view.connection_notice = notice;
        view.read_notice = None;
        view.update_notice();
    }

    fn reset(&mut self, notice: Option<&str>) {
        let mut view = self.workspace.write();
        let storage_error = clear_token().err();
        let mut fresh = Workspace::new(false);
        fresh.submitted = view.submitted;
        fresh.finished = view.finished;
        fresh.send_notice = view
            .send_notice
            .take()
            .filter(|text| text == SEND_UNCERTAIN);
        fresh.connection_notice = match (notice, storage_error) {
            (Some(notice), Some(error)) => Some(format!("{notice} {error}")),
            (Some(notice), None) => Some(notice.to_owned()),
            (None, error) => error,
        };
        fresh.update_notice();
        *view = fresh;
        self.history = History::default();
    }

    async fn connect(&mut self, token: &str) -> Result<WebSocket, End> {
        let url = gate_url().map_err(End::Closed)?;
        let mut socket = WebSocket::open(&url).map_err(|e| End::Closed(e.to_string()))?;
        {
            let handshake = authenticate(&mut socket, token).fuse();
            let timer = TimeoutFuture::new(HANDSHAKE_MS).fuse();
            pin_mut!(handshake, timer);
            loop {
                select_biased! {
                    result = handshake => { result?; break; },
                    () = timer => return Err(End::Closed("게이트 연결 시간이 초과됐어요.".into())),
                    cmd = self.commands.next().fuse() => match cmd {
                        Some(Cmd::Send(_)) => self.workspace.write().finish_send(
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
