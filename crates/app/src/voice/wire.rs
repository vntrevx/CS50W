//! The dialog's dedicated, non-reconnecting gate connection.

use crate::socket::WebSocket;
use futures_util::{FutureExt, SinkExt, StreamExt, select_biased};
use gloo_net::websocket::Message;
use gloo_timers::future::TimeoutFuture;
use proto::gate::{Hello, Welcome};
use proto::{Reply, Request, Response, web};
use serde_json::{Value, json};

const HANDSHAKE_MS: u32 = 10_000;
const RPC_MS: u32 = 8_000;
// The gate may cancel unacknowledged relays when the socket closes. Give leave a short chance to
// reach the hub, but never make a user wait for a normal RPC timeout to close the voice socket.
const LEAVE_MS: u32 = 400;
const LOST: &str = "음성 연결이 끊어졌어요. 상태를 새로 확인해 주세요.";

pub(super) struct Wire {
    socket: WebSocket,
    next_id: u64,
    call: Option<String>,
}

impl Wire {
    pub(super) async fn open(token: String) -> Result<Self, String> {
        let location = web_sys::window()
            .ok_or("브라우저 창을 찾을 수 없어요.")?
            .location();
        let host = location.host().map_err(|_| LOST)?;
        let scheme = match location.protocol().map_err(|_| LOST)?.as_str() {
            "http:" => "ws",
            _ => "wss",
        };
        let mut socket = WebSocket::open(&format!("{scheme}://{host}/ws"))?;
        let hello = serde_json::to_string(&Hello { token }).map_err(|e| e.to_string())?;
        let handshake = async {
            socket.send(Message::Text(hello)).await.map_err(|_| LOST)?;
            match socket.next().await {
                Some(Ok(Message::Text(text)))
                    if serde_json::from_str::<Welcome>(&text).is_ok_and(|w| !w.gate.is_empty()) =>
                {
                    Ok(())
                }
                _ => Err("게이트가 음성 연결을 받지 않았어요."),
            }
        };
        select_biased! {
            r = handshake.fuse() => r?,
            () = TimeoutFuture::new(HANDSHAKE_MS).fuse() => {
                return Err("음성 연결 시간이 초과됐어요.".into());
            }
        }
        Ok(Self {
            socket,
            next_id: 0,
            call: None,
        })
    }

    pub(super) fn attached(&mut self, call: String) {
        self.call = Some(call);
    }

    /// Called after dropping the drive future, which has already stopped all local media.
    pub(super) async fn disconnect(mut self) {
        if let Some(call) = self.call.take() {
            select_biased! {
                _ = self.rpc(web::VOICE_LEAVE, json!({"call": call})).fuse() => {},
                () = TimeoutFuture::new(LEAVE_MS).fuse() => {},
            }
        }
        // WebSocket's Drop closes the real browser socket, including when a join reply was lost.
    }

    /// Waits for the actual socket end without reading status or keeping a timer alive.
    pub(super) async fn peer_end(&mut self) -> String {
        while let Some(Ok(_)) = self.socket.next().await {}
        LOST.into()
    }

    /// One deadline covers both send and reply; a refusal is distinct from a lost connection.
    pub(super) async fn rpc(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Result<Value, String>, String> {
        self.next_id += 1;
        let id = self.next_id;
        let line = Request::new(id, method, params)
            .encode()
            .map_err(|e| e.to_string())?;
        let exchange = async {
            self.socket.send(Message::Text(line)).await.map_err(|_| LOST)?;
            loop {
                let Some(Ok(Message::Text(text))) = self.socket.next().await else {
                    return Err(LOST);
                };
                let response =
                    Response::decode(&text).map_err(|_| "허브의 음성 응답을 읽을 수 없어요.")?;
                if response.id != id {
                    continue;
                }
                return Ok(match response.reply {
                    Reply::Ok(v) => Ok(v),
                    Reply::Err(e) => Err(e.message),
                    Reply::Item(_) => Err("예상하지 않은 응답이에요.".into()),
                });
            }
        };
        select_biased! {
            r = exchange.fuse() => Ok(r?),
            () = TimeoutFuture::new(RPC_MS).fuse() => Err("허브가 음성 요청에 답하지 않았어요.".into()),
        }
    }
}
