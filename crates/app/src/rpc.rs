//! Per-socket request correlation, deadlines, and Lead change notifications.

#[path = "rpc_send.rs"]
mod send;

use super::chat::Read;
use super::workspace::{SEND_UNCERTAIN, Submission};
use super::{Cmd, End, LeadState, Link, ended};
use dioxus::prelude::WritableExt;
use futures_util::{FutureExt, SinkExt, StreamExt, select_biased};
use gloo_net::websocket::{Message, WebSocketError, futures::WebSocket};
use gloo_timers::future::TimeoutFuture;
use proto::gate::LEAD_WATCH;
use proto::{Reply, Request, Response};
use serde_json::{Value, json};
use std::future::pending;

const WATCH_ID: u64 = 1;
const WATCH_MS: u32 = 12_000;
const READ_MS: u32 = 8_000;
const SEND_MS: u32 = 30_000;
const READ_EXPIRED: &str = "허브 상태 조회 시간이 초과됐어요.";
const WATCH_EXPIRED: &str = "Lead 변경 알림 연결이 끊어졌어요.";

pub(super) async fn run(mut socket: WebSocket, link: &mut Link) -> End {
    let subscribe = Request::new(WATCH_ID, LEAD_WATCH, json!({}));
    let line = match subscribe.encode() {
        Ok(line) => line,
        Err(error) => return End::Closed(error.to_string()),
    };
    if let Err(error) = socket.send(Message::Text(line)).await {
        return ended(error);
    }
    let mut session = Session {
        socket,
        next_id: WATCH_ID,
        watch_timer: Some(TimeoutFuture::new(WATCH_MS)),
        refresh: false,
        retry_read: false,
        read: None,
        send: None,
    };
    let end = session.drive(link).await;
    if session.send.is_some() {
        link.workspace
            .write()
            .finish_send(Some(SEND_UNCERTAIN.into()));
    }
    end
}

struct Flight<T> {
    id: u64,
    value: T,
    timer: TimeoutFuture,
}

struct Session {
    socket: WebSocket,
    next_id: u64,
    watch_timer: Option<TimeoutFuture>,
    refresh: bool,
    retry_read: bool,
    read: Option<Flight<Read>>,
    send: Option<Flight<Submission>>,
}

enum Next {
    Command(Option<Cmd>),
    Incoming(Option<Result<Message, WebSocketError>>),
    WatchTimeout,
    ReadTimeout,
    SendTimeout,
}

impl Session {
    async fn drive(&mut self, link: &mut Link) -> End {
        let mut failed_read = None;
        loop {
            let next = select_biased! {
                () = flight_timeout(&mut self.read).fuse() => Next::ReadTimeout,
                () = flight_timeout(&mut self.send).fuse() => Next::SendTimeout,
                cmd = link.commands.next().fuse() => Next::Command(cmd),
                message = self.socket.next().fuse() => Next::Incoming(message),
                () = timeout(self.watch_timer.as_mut()).fuse() => Next::WatchTimeout,
            };
            let result = match next {
                Next::Command(Some(Cmd::Send(text))) => self.send(link, text).await,
                Next::Command(Some(cmd @ (Cmd::Reconnect | Cmd::Forget))) => {
                    return End::Command(cmd);
                }
                Next::Command(Some(Cmd::Pair(_))) => continue,
                Next::Command(None) => return End::Quit,
                Next::Incoming(Some(Ok(Message::Text(line)))) => self.receive(link, &line).await,
                Next::Incoming(Some(Ok(Message::Bytes(_)))) => {
                    return End::Closed("게이트가 예상하지 않은 응답을 보냈어요.".into());
                }
                Next::Incoming(Some(Err(error))) => return ended(error),
                Next::Incoming(None) => return End::Closed("게이트 연결이 끊어졌어요.".into()),
                Next::ReadTimeout | Next::WatchTimeout => {
                    let why = if matches!(next, Next::WatchTimeout) {
                        WATCH_EXPIRED
                    } else {
                        READ_EXPIRED
                    };
                    if self.send.is_none() {
                        return End::Closed(why.into());
                    }
                    // Let a submitted request reach its own receipt deadline.
                    self.read = None;
                    self.watch_timer = None;
                    failed_read = Some(why);
                    Ok(())
                }
                Next::SendTimeout => {
                    return End::Closed("허브의 요청 수신 응답 시간이 초과됐어요.".into());
                }
            };
            if let Err(end) = result {
                return end;
            }
            if let Some(why) = failed_read {
                if self.send.is_none() {
                    return End::Closed(why.into());
                }
            } else if self.refresh && self.read.is_none() {
                self.refresh = false;
                if let Err(end) = self.read(Read::Status).await {
                    return end;
                }
            }
        }
    }

    async fn read(&mut self, read: Read) -> Result<(), End> {
        let (method, params) = read.request();
        let (id, line) = self.line(method, params).map_err(End::Closed)?;
        self.socket.send(Message::Text(line)).await.map_err(ended)?;
        self.read = Some(Flight {
            id,
            value: read,
            timer: TimeoutFuture::new(READ_MS),
        });
        Ok(())
    }

    async fn receive(&mut self, link: &mut Link, line: &str) -> Result<(), End> {
        let Response { id, reply } = Response::decode(line)
            .map_err(|e| End::Closed(format!("게이트 응답을 읽을 수 없어요: {e}")))?;
        if id == WATCH_ID {
            match reply {
                Reply::Item(Value::Bool(changed)) => {
                    if self.watch_timer.is_some() {
                        self.watch_timer = Some(TimeoutFuture::new(WATCH_MS));
                        self.refresh |= changed || self.retry_read;
                    }
                    return Ok(());
                }
                Reply::Err(error) => {
                    return Err(End::Closed(format!(
                        "Lead 알림 연결 실패: {}",
                        error.message
                    )));
                }
                Reply::Ok(_) | Reply::Item(_) => return Err(End::Closed(WATCH_EXPIRED.into())),
            }
        }
        if matches!(&reply, Reply::Item(_)) {
            return Ok(());
        }
        if let Some(request) = self.send.take_if(|request| request.id == id) {
            link.workspace
                .write()
                .accept_send_reply(request.value, reply);
        } else if let Some(request) = self.read.take_if(|request| request.id == id) {
            let next = {
                let mut view = link.workspace.write();
                let was_status = matches!(&request.value, Read::Status | Read::Verify { .. });
                let result = match reply {
                    Reply::Ok(value) => link
                        .history
                        .read(&mut view, request.value, value)
                        .map_err(|e| e.to_string()),
                    Reply::Err(error) => Err(error.message),
                    Reply::Item(_) => return Ok(()),
                };
                match result {
                    Ok(next) => {
                        self.retry_read = false;
                        next
                    }
                    Err(error) => {
                        self.retry_read = true;
                        if was_status {
                            view.lead = LeadState::Unknown;
                            view.model = None;
                        }
                        view.read_notice = Some(format!("Lead 정보를 읽을 수 없어요: {error}"));
                        view.update_notice();
                        None
                    }
                }
            };
            if let Some(next) = next {
                self.read(next).await?;
            }
        }
        Ok(())
    }

    fn line(&mut self, method: &str, params: Value) -> Result<(u64, String), String> {
        let id = self
            .next_id
            .checked_add(1)
            .ok_or("요청 ID를 모두 사용했어요.")?;
        self.next_id = id;
        Request::new(id, method, params)
            .encode()
            .map(|line| (id, line))
            .map_err(|e| e.to_string())
    }
}

async fn timeout(timer: Option<&mut TimeoutFuture>) {
    match timer {
        Some(timer) => timer.await,
        None => pending().await,
    }
}

async fn flight_timeout<T>(flight: &mut Option<Flight<T>>) {
    timeout(flight.as_mut().map(|flight| &mut flight.timer)).await;
}
