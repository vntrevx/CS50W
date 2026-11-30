//! The connection to the gate: one WebSocket to `/ws` on the page's own origin, the pairing
//! handshake, then hub protocol lines.

use dioxus::prelude::*;
use futures_util::{FutureExt, SinkExt, StreamExt, select};
use gloo_net::websocket::{Message, WebSocketError, futures::WebSocket};
use proto::gate::{Hello, UNPAIRED, Welcome};
use proto::{Reply, Request, Response};

const TOKEN_KEY: &str = "cs50w.token";

pub enum Cmd {
    Pair(String),
    Status,
}

enum End {
    Unpaired,
    Closed(String),
    Quit,
}

/// Connects whenever a token is saved and a command asks for the hub; reconnects on the next
/// command after a drop.
pub async fn run(
    mut commands: UnboundedReceiver<Cmd>,
    mut paired: Signal<bool>,
    mut state: Signal<String>,
    reply: Signal<String>,
) {
    let mut pending = Some(Cmd::Status);
    loop {
        let command = match pending.take() {
            Some(command) => command,
            None => match commands.next().await {
                Some(command) => command,
                None => return,
            },
        };
        if let Cmd::Pair(token) = &command {
            if let Err(e) = save_token(token) {
                state.set(format!("cannot save token: {e}"));
                continue;
            }
            paired.set(true);
        }
        let Some(token) = saved_token() else {
            state.set("not paired".into());
            continue;
        };
        state.set("connecting".into());
        match session(&token, &mut commands, state, reply).await {
            End::Unpaired => {
                clear_token();
                paired.set(false);
                state.set("token rejected, pair again".into());
            }
            End::Closed(why) => state.set(format!("disconnected: {why}")),
            End::Quit => return,
        }
    }
}

async fn session(
    token: &str,
    commands: &mut UnboundedReceiver<Cmd>,
    mut state: Signal<String>,
    mut reply: Signal<String>,
) -> End {
    let url = match gate_url() {
        Ok(url) => url,
        Err(e) => return End::Closed(e),
    };
    let socket = match WebSocket::open(&url) {
        Ok(socket) => socket,
        Err(e) => return End::Closed(e.to_string()),
    };
    let (mut sink, mut incoming) = socket.split();
    let hello = Hello {
        token: token.to_owned(),
    };
    let Ok(hello) = serde_json::to_string(&hello) else {
        return End::Closed("cannot encode hello".into());
    };
    if let Err(e) = sink.send(Message::Text(hello)).await {
        return End::Closed(e.to_string());
    }
    match incoming.next().await {
        Some(Ok(Message::Text(text))) => match serde_json::from_str::<Welcome>(&text) {
            Ok(welcome) => state.set(format!("connected (gate {})", welcome.gate)),
            Err(e) => return End::Closed(format!("unexpected welcome: {e}")),
        },
        Some(Err(e)) => return ended(e),
        Some(Ok(Message::Bytes(_))) => return End::Closed("unexpected binary welcome".into()),
        None => return End::Closed("closed during handshake".into()),
    }

    let mut next_id = 0u64;
    let mut send_status = true;
    loop {
        if send_status {
            send_status = false;
            next_id += 1;
            let line = match Request::new(next_id, "status", serde_json::json!({})).encode() {
                Ok(line) => line,
                Err(e) => return End::Closed(e.to_string()),
            };
            if let Err(e) = sink.send(Message::Text(line)).await {
                return End::Closed(e.to_string());
            }
        }
        select! {
            command = commands.next().fuse() => match command {
                Some(Cmd::Status) => send_status = true,
                Some(Cmd::Pair(_)) => {}
                None => return End::Quit,
            },
            message = incoming.next().fuse() => match message {
                Some(Ok(Message::Text(line))) => reply.set(render(&line)),
                Some(Ok(Message::Bytes(_))) => {}
                Some(Err(e)) => return ended(e),
                None => return End::Closed("closed".into()),
            },
        }
    }
}

fn ended(error: WebSocketError) -> End {
    match error {
        WebSocketError::ConnectionClose(close) if close.code == UNPAIRED => End::Unpaired,
        WebSocketError::ConnectionClose(close) => {
            End::Closed(format!("closed {} {}", close.code, close.reason))
        }
        other => End::Closed(other.to_string()),
    }
}

fn render(line: &str) -> String {
    let pretty = |value: &serde_json::Value| {
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    };
    match Response::decode(line) {
        Ok(Response {
            id,
            reply: Reply::Ok(value),
        }) => format!("#{id} ok\n{}", pretty(&value)),
        Ok(Response {
            id,
            reply: Reply::Item(value),
        }) => format!("#{id} item\n{}", pretty(&value)),
        Ok(Response {
            id,
            reply: Reply::Err(e),
        }) => format!("#{id} {}: {}", e.code, e.message),
        Err(e) => format!("bad line from gate: {e}"),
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

pub fn saved_token() -> Option<String> {
    storage()?
        .get_item(TOKEN_KEY)
        .ok()?
        .filter(|t| !t.is_empty())
}

fn save_token(token: &str) -> Result<(), String> {
    if token.is_empty() {
        return Err("empty token".into());
    }
    storage()
        .ok_or("no localStorage")?
        .set_item(TOKEN_KEY, token)
        .map_err(|_| "localStorage refused".into())
}

fn clear_token() {
    if let Some(storage) = storage() {
        let _ = storage.remove_item(TOKEN_KEY);
    }
}
