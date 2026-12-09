//! Per-socket request correlation, deadlines, Lead change notifications and the web inbox room
//! reads: the shown room's posts are read on connect, on every Lead change and on a timer that
//! runs faster while a request of this room still waits for its receipt or reply.

#[path = "rpc_approvals.rs"]
mod approvals;
#[path = "rpc_lanes.rs"]
mod lanes;
#[path = "rpc_send.rs"]
mod send;
#[path = "rpc_sessions.rs"]
mod sessions;

use super::chat::{FollowItem, Read};
use super::workspace::{SEND_UNCERTAIN, Submission};
use super::{Act, Cmd, End, LeadState, Link, ended};
use crate::approvals::Request as ApprovalRequest;
use crate::board::{Effects, Poll};
use crate::sessions::is_session_room;
use crate::ops::{self, Call, Page};
use crate::socket::WebSocket;
use futures_util::{FutureExt, SinkExt, StreamExt, select_biased};
use gloo_net::websocket::{Message, WebSocketError};
use gloo_timers::future::TimeoutFuture;
use proto::gate::LEAD_WATCH;
use proto::lead::EVENTS_FOLLOW;
use proto::{Reply, Request, Response};
use serde_json::{Value, json};
use std::collections::VecDeque;
use sessions::{CatalogRead, SessionRpc};
use std::future::pending;

const WATCH_ID: u64 = 1;
const WATCH_MS: u32 = 12_000;
const READ_MS: u32 = 8_000;
const SEND_MS: u32 = 30_000;
/// Room reads while a request of the shown room waits for its receipt or reply.
const POLL_FAST_MS: u32 = 2_000;
const POLL_MS: u32 = 10_000;
/// Room calls queued at most; a full queue drops new reads, never a change.
const QUEUE_MAX: usize = 16;
const READ_EXPIRED: &str = "허브 상태 조회 시간이 초과됐어요.";
const WATCH_EXPIRED: &str = "Lead 변경 알림 연결이 끊어졌어요.";

pub(super) async fn run(socket: WebSocket, link: &mut Link<'_>) -> End {
    let mut session = Session {
        socket,
        next_id: WATCH_ID,
        watch_timer: Some(TimeoutFuture::new(WATCH_MS)),
        watch_mode: WatchMode::Probe,
        refresh: false,
        retry_read: false,
        read: None,
        send: None,
        call: None,
        approval: None,
        lane: None,
        session_rpc: SessionRpc::default(),
        queue: VecDeque::new(),
        poll_timer: TimeoutFuture::new(POLL_MS),
    };
    // The newest page of the shown room, then the room list, before any Lead stream item.
    session.queue_poll(link, Poll::Posts);
    session.queue_poll(link, Poll::Rooms);
    session.queue_question_refresh(link);
    if let Err(end) = session.subscribe(EVENTS_FOLLOW).await {
        return end;
    }
    let end = session.drive(link).await;
    if session.send.is_some() {
        link.finish_send(Some(SEND_UNCERTAIN.into()));
        link.reconcile_posts();
    }
    for call in &session.queue {
        if let Call::Answer { post, .. } = call {
            link.workspace.messages.question_working(post.id, false);
        }
    }
    if let Some(flight) = &session.call
        && matches!(flight.value, Call::Answer { .. })
    {
        link.workspace.board.expire(&flight.value);
        link.workspace.update_notice();
    }
    // A preview is only current on its own stream; a later stream resends or settles it.
    link.history.end_preview(&mut link.workspace);
    // Reads restart on the next socket; shown posts stay and are merged by their IDs.
    link.workspace.board.disconnect();
    link.workspace.approvals.disconnect();
    if let Some(flight) = &session.lane && flight.value.writes() {
        let _ = link.workspace.lanes.expire(&flight.value);
    }
    link.workspace.lanes.disconnect();
    SessionRpc::disconnected(link);
    link.render();
    end
}

struct Flight<T> {
    id: u64,
    value: T,
    timer: TimeoutFuture,
}

#[derive(Clone, Copy)]
enum WatchMode {
    Probe,
    Native,
    Legacy,
}

struct Session {
    socket: WebSocket,
    next_id: u64,
    watch_timer: Option<TimeoutFuture>,
    watch_mode: WatchMode,
    refresh: bool,
    retry_read: bool,
    read: Option<Flight<Read>>,
    send: Option<Flight<Submission>>,
    /// The room call in flight; one at a time keeps page order and cursors simple.
    call: Option<Flight<Call>>,
    /// Owner approvals have their own slot and never hold up a chat call.
    approval: Option<Flight<ApprovalRequest>>,
    lane: Option<Flight<crate::lane_board::LaneRequest>>,
    session_rpc: SessionRpc,
    queue: VecDeque<Call>,
    poll_timer: TimeoutFuture,
}

enum Next {
    Command(Option<Cmd>),
    Incoming(Option<Result<Message, WebSocketError>>),
    WatchTimeout,
    ReadTimeout,
    SendTimeout,
    CallTimeout,
    ApprovalTimeout,
    LaneTimeout,
    SessionCatalogTimeout,
    SessionHistoryTimeout,
    SessionChangeTimeout,
    Poll,
}

impl Session {
    async fn drive(&mut self, link: &mut Link<'_>) -> End {
        if let Err(end) = self.refresh_approvals(link, true).await {
            return end;
        }
        if let Err(end) = self.refresh_lanes(link).await { return end; }
        self.refresh_ops(link, true);
        if let Err(end) = self.session_catalog(link, CatalogRead::Refresh).await { return end; }
        if let Err(end) = self.session_history(link).await { return end; }
        let mut failed_read = None;
        loop {
            let next = select_biased! {
                () = flight_timeout(&mut self.read).fuse() => Next::ReadTimeout,
                () = flight_timeout(&mut self.send).fuse() => Next::SendTimeout,
                () = flight_timeout(&mut self.call).fuse() => Next::CallTimeout,
                () = flight_timeout(&mut self.approval).fuse() => Next::ApprovalTimeout,
                () = flight_timeout(&mut self.lane).fuse() => Next::LaneTimeout,
                () = flight_timeout(&mut self.session_rpc.catalog).fuse() => Next::SessionCatalogTimeout,
                () = flight_timeout(&mut self.session_rpc.history).fuse() => Next::SessionHistoryTimeout,
                () = flight_timeout(&mut self.session_rpc.change).fuse() => Next::SessionChangeTimeout,
                cmd = link.commands.next().fuse() => Next::Command(cmd),
                message = self.socket.next().fuse() => Next::Incoming(message),
                () = timeout(self.watch_timer.as_mut()).fuse() => Next::WatchTimeout,
                () = (&mut self.poll_timer).fuse() => Next::Poll,
            };
            let result = match next {
                Next::Command(Some(Cmd::Send(message))) => {
                    let sent = self.send(link, message).await;
                    // Poll this room quickly until its receipt and reply posts are read.
                    self.rearm(link);
                    sent
                }
                Next::Command(Some(cmd @ (Cmd::Reconnect | Cmd::Forget))) => {
                    return End::Command(cmd);
                }
                Next::Command(Some(Cmd::Room(room))) => {
                    self.select_room(link, &room);
                    Ok(())
                }
                Next::Command(Some(Cmd::Act(Act::Source(target)))) => {
                    if is_session_room(&target.room) {
                        self.show_session_source(link, &target.room).await
                    } else {
                        self.select_room(link, &target.room);
                        self.queue.retain(|call| !matches!(call, Call::Posts { page: Page::Locate(_), .. }));
                        let workspace = &mut link.workspace;
                        if let Some(call) = workspace.board.locate(&workspace.messages, target) {
                            self.queue.push_front(call);
                        }
                        workspace.update_notice();
                        link.render();
                        Ok(())
                    }
                }
                Next::Command(Some(Cmd::Act(act))) => {
                    self.act(link, act);
                    Ok(())
                }
                Next::Command(Some(Cmd::Lane(intent))) => self.lane_intent(link, intent).await,
                Next::Command(Some(Cmd::Session(intent))) => self.session_intent(link, intent).await,
                Next::Command(Some(Cmd::RefreshOps)) => {
                    // A result from the previous pane is not the status of this one.
                    link.workspace.board.clear_notice();
                    link.workspace.update_notice();
                    self.refresh_ops(link, true);
                    link.render();
                    Ok(())
                }
                Next::Command(Some(Cmd::Ops(call))) => {
                    self.ops_action(link, call);
                    Ok(())
                }
                Next::Command(Some(Cmd::RefreshApprovals)) => {
                    self.refresh_approvals(link, true).await
                }
                Next::Command(Some(Cmd::DecideApproval { ticket, decision })) => {
                    self.decide_approval(link, ApprovalRequest::Decide { ticket, decision })
                        .await
                }
                Next::Command(Some(Cmd::RespondForm { ticket, answer })) => {
                    self.decide_approval(link, ApprovalRequest::RespondForm { ticket, answer }).await
                }
                Next::Command(Some(Cmd::Pair(_))) => continue,
                Next::Command(None) => return End::Quit,
                Next::Incoming(Some(Ok(Message::Text(line)))) => self.receive(link, &line).await,
                Next::Incoming(Some(Ok(Message::Bytes(_)))) => {
                    return End::Closed("게이트가 예상하지 않은 응답을 보냈어요.".into());
                }
                Next::Incoming(Some(Err(error))) => return ended(error),
                Next::Incoming(None) => return End::Closed("게이트 연결이 끊어졌어요.".into()),
                Next::CallTimeout => {
                    if let Some(flight) = self.call.take() {
                        if let Some(refresh) = link.workspace.board.expire(&flight.value) {
                            self.queue_call(refresh);
                        }
                        link.workspace.update_notice();
                        link.render();
                    }
                    Ok(())
                }
                Next::ApprovalTimeout => self.approval_timeout(link).await,
                Next::LaneTimeout => self.lane_timeout(link).await,
                Next::SessionCatalogTimeout => {
                    self.session_catalog_timeout(link);
                    Ok(())
                }
                Next::SessionHistoryTimeout => {
                    self.session_history_timeout(link);
                    if self.session_rpc.history_dirty {
                        self.session_history(link).await
                    } else {
                        Ok(())
                    }
                }
                Next::SessionChangeTimeout => self.session_change_timeout(link).await,
                Next::Poll => {
                    self.queue_poll(link, Poll::Posts);
                    self.queue_poll(link, Poll::Rooms);
                    self.queue_question_refresh(link);
                    self.refresh_ops(link, false);
                    self.rearm(link);
                    match self.refresh_approvals(link, false).await {
                        Ok(()) => self.refresh_lanes(link).await,
                        Err(end) => Err(end),
                    }
                }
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
            if let Err(end) = self.next_call(link).await {
                return end;
            }
        }
    }

    fn select_room(&mut self, link: &mut Link<'_>, room: &str) {
        if link.select_room(room) {
            self.room_changed(link);
        }
    }

    fn room_changed(&mut self, link: &Link<'_>) {
        self.session_rpc.history = None;
        self.session_rpc.history_dirty = false;
        self.queue.retain(|call| link.workspace.board.current_post_call(call));
        self.queue_poll(link, Poll::Posts);
        self.queue_poll(link, Poll::Rooms);
        self.rearm(link);
    }

    async fn show_session_source(&mut self, link: &mut Link<'_>, room: &str) -> Result<(), End> {
        let id = link.workspace.sessions.catalog.as_ref().and_then(|list| {
            list.sessions.iter().find(|entry| entry.id.is_room(room))
        }).map(|entry| entry.id.clone());
        if let Some(id) = id {
            self.view_session(link, id).await
        } else {
            link.workspace.board.set_notice(true, "원본 OMP 세션이 목록에 없어요.".into());
            link.workspace.update_notice();
            link.render();
            Ok(())
        }
    }

    fn queue_question_refresh(&mut self, link: &mut Link<'_>) {
        let workspace = &mut link.workspace;
        if let Some(call) = workspace.board.refresh_question(&workspace.messages) {
            self.queue_call(call);
        }
    }

    /// Restarts the room timer; it runs fast while this room waits for a receipt or reply.
    fn rearm(&mut self, link: &Link<'_>) {
        let waiting = self.send.is_some()
            || link.workspace.messages.awaiting_reply()
            || link
                .workspace
                .pending
                .iter()
                .any(|p| p.room == link.workspace.board.room);
        self.poll_timer = TimeoutFuture::new(if waiting { POLL_FAST_MS } else { POLL_MS });
    }

    fn refresh_ops(&mut self, link: &Link<'_>, explicit: bool) {
        for call in link.view.ops_reads(explicit, &link.workspace.board) { self.queue_call(call); }
    }

    fn ops_action(&mut self, link: &mut Link<'_>, call: Call) {
        let reason = if !link.view.ops_visible() {
            Some("운영 화면이 닫혀 요청을 보내지 않았어요.")
        } else if link.workspace.board.is_working(&call) || self.queue.len() >= QUEUE_MAX {
            Some("운영 요청이 대기 중이에요. 결과를 확인하고 다시 시도하세요.")
        } else { None };
        if let Some(reason) = reason {
            link.workspace.board.model_result(&call, Err(reason.into()));
            link.workspace.board.set_notice(true, reason.into());
            link.workspace.update_notice();
            link.render();
            return;
        }
        self.queue_call(call);
    }

    /// Queues `poll`'s read unless the same read is queued or in flight.
    fn queue_poll(&mut self, link: &Link<'_>, poll: Poll) {
        if let Some(call) = poll.call(&link.workspace.board) {
            self.queue_call(call);
        }
    }

    fn queue_call(&mut self, call: Call) {
        let repeated = self
            .call
            .as_ref()
            .map(|flight| &flight.value)
            .into_iter()
            .chain(&self.queue)
            .any(|other| {
                other.same_read(&call)
                    || (call.mutates() && other.mutates()
                        && other.target() == call.target())
            });
        if repeated || (!call.mutates() && self.queue.len() >= QUEUE_MAX) {
            return;
        }
        self.queue.push_back(call);
    }

    /// Sends the next queued room call when none is in flight.
    async fn next_call(&mut self, link: &mut Link<'_>) -> Result<(), End> {
        while self.call.is_none() {
            let Some(call) = self.queue.pop_front() else {
                return Ok(());
            };
            if !link.workspace.board.current_post_call(&call) {
                continue;
            }
            if !link.workspace.matches_model_target(&call) {
                let why = "선택한 모델 세션이 바뀌어 요청을 보내지 않았어요. 모델 목록을 다시 읽어 주세요.";
                link.workspace.board.model_result(&call, Err(why.into()));
                link.workspace.board.set_notice(true, why.into());
                link.workspace.update_notice();
                link.render();
                continue;
            }
            if let Call::Answer { post, question, .. } = &call {
                let workspace = &mut link.workspace;
                if !workspace.messages.has_open_question(post, question) {
                    workspace.messages.question_working(post.id, false);
                    workspace.board.set_notice(true, "이 질문은 더 이상 답변을 받지 않아요.".into());
                    workspace.update_notice();
                    link.render();
                    continue;
                }
                workspace.messages.question_working(post.id, true);
            }
            let (method, params) = match call.checked() {
                Ok(request) => request,
                Err(why) => {
                    if let Call::Answer { post, .. } = &call {
                        link.workspace.messages.question_working(post.id, false);
                    }
                    link.workspace.board.model_result(&call, Err(why.clone()));
                    link.workspace
                        .board
                        .set_notice(true, format!("{}: {why}", call.label()));
                    link.workspace.update_notice();
                    link.render();
                    continue;
                }
            };
            let (id, line) = self.line(method, params).map_err(End::Closed)?;
            self.socket.send(Message::Text(line)).await.map_err(ended)?;
            link.workspace.board.begin(&call);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let deadline = call.deadline_ms() as u32;
            self.call = Some(Flight {
                id,
                value: call,
                timer: TimeoutFuture::new(deadline),
            });
        }
        Ok(())
    }

    /// A button inside a post: answer a question, fetch a file or older posts.
    fn act(&mut self, link: &mut Link<'_>, act: Act) {
        let board = &mut link.workspace.board;
        let call = match act {
            Act::Older => board.older_call(),
            Act::RecoveryRefresh => {
                self.queue_call(Call::Rooms);
                Some(Call::LeadInbox)
            }
            Act::ReleaseRoom { room, position, reason } => {
                (board.room == room && board.room_entry(&room).is_some_and(|r|
                    r.held.as_ref() == Some(&reason) && r.hold_position == Some(position)
                )).then_some(Call::Release { room, position, reason })
            }
            Act::SettleReceipt { inbox_id, delivery_id, confirm } => {
                board.inbox.as_deref().is_some_and(|rows| rows.iter().any(|r|
                    r.inbox_id == inbox_id && r.delivery_id.as_ref() == Some(&delivery_id) && r.state == "in_doubt"
                )).then_some(Call::LeadSettle { inbox_id, delivery_id, confirm })
            }
            Act::File { post, index } => board.start_download(post, index),
            Act::Answer { post, question, choice } => {
                if board.room != post.room || !link.workspace.messages.open_question(&post, &question) {
                    return;
                }
                ops::request_id().map(|request_id| Call::Answer { post, question, choice, request_id })
            }
            Act::Source(_) => return,
        };
        if let Some(call) = call
            && !board.is_working(&call)
        {
            if let Call::Answer { post, .. } = &call {
                if self.queue.iter().any(|queued| queued.target() == call.target()) {
                    return;
                }
                link.workspace.messages.question_working(post.id, true);
            }
            self.queue_call(call);
        }
        link.workspace.update_notice();
        link.render();
    }

    /// Applies the answer to the room call in flight and queues what it asks for next.
    fn receive_call(&mut self, link: &mut Link<'_>, call: &Call, reply: Reply<FollowItem>) {
        let reply = match reply {
            Reply::Ok(value) => Ok(value),
            Reply::Err(error) => Err(error),
            Reply::Item(_) => return,
        };
        let workspace = &mut link.workspace;
        let Effects { calls, polls, save } =
            workspace.board.apply(&mut workspace.messages, call, reply);
        workspace.update_notice();
        for call in calls {
            self.queue_call(call);
        }
        for poll in polls {
            self.queue_poll(link, poll);
        }
        if let Some(saved) = save {
            link.save_file(&saved);
        }
        if let Call::Posts { page, .. } = call {
            if matches!(page, Page::Newest | Page::After(_)) {
                link.workspace.messages.scroll_after_update();
                self.rearm(link);
            }
            link.reconcile_posts();
        }
        link.render();
    }

    async fn subscribe(&mut self, method: &str) -> Result<(), End> {
        let line = Request::new(WATCH_ID, method, json!({}))
            .encode()
            .map_err(|error| End::Closed(error.to_string()))?;
        self.socket.send(Message::Text(line)).await.map_err(ended)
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

    async fn receive(&mut self, link: &mut Link<'_>, line: &str) -> Result<(), End> {
        let Response { id, reply } = Response::<FollowItem>::decode_with_item(line)
            .map_err(|e| End::Closed(format!("게이트 응답을 읽을 수 없어요: {e}")))?;
        if id == WATCH_ID {
            return self.receive_watch(link, reply).await;
        }
        if let Some(flight) = self.approval.take_if(|request| request.id == id) {
            return self.receive_approval(link, flight.value, reply).await;
        }
        if let Some(flight) = self.lane.take_if(|request| request.id == id) {
            return self.receive_lane(link, flight.value, reply).await;
        }
        if self.session_rpc.handles(id) {
            let reply = match reply {
                Reply::Ok(value) => Reply::Ok(value),
                Reply::Err(error) => Reply::Err(error),
                Reply::Item(_) => return Ok(()),
            };
            return self.receive_session(link, id, reply).await;
        }
        let reply = match reply {
            Reply::Ok(value) => Reply::Ok(value),
            Reply::Err(error) => Reply::Err(error),
            Reply::Item(_) => return Ok(()),
        };
        if let Some(request) = self.call.take_if(|request| request.id == id) {
            self.receive_call(link, &request.value, reply);
            return Ok(());
        }
        let reply = match reply {
            Reply::Ok(value) => Reply::Ok(value),
            Reply::Err(error) => Reply::Err(error),
            Reply::Item(_) => return Ok(()),
        };
        if let Some(request) = self.send.take_if(|request| request.id == id) {
            let native = is_session_room(&request.value.room);
            let refresh_catalog = native && matches!(&reply, Reply::Err(error) if error.code == "refused");
            link.workspace.accept_send_reply(&request.value, reply);
            super::save_pending(&link.workspace.pending);
            // The stored post and the reply are read from the room now and then quickly.
            self.queue_poll(link, Poll::Posts);
            self.rearm(link);
            if refresh_catalog {
                link.workspace.sessions.list_error = Some("활성 세션을 다시 확인하고 있어요.".into());
                self.session_catalog(link, CatalogRead::Observe).await?;
            }
            link.render();
        } else if let Some(request) = self.read.take_if(|request| request.id == id) {
            let was_working = link.workspace.lead == LeadState::Working;
            let next = {
                let view = &mut link.workspace;
                let was_status = matches!(&request.value, Read::Status | Read::Verify { .. });
                let result = match reply {
                    Reply::Ok(value) => link
                        .history
                        .read(view, request.value, value)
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
                            view.lead_session = None;
                            view.model = None;
                        }
                        view.read_notice = Some(format!("Lead 정보를 읽을 수 없어요: {error}"));
                        view.update_notice();
                        None
                    }
                }
            };
            self.observe_session_identity(link).await?;
            if was_working && link.workspace.lead == LeadState::Ready
                && Self::viewing_live_session(link)
            {
                self.session_history_changed(link).await?;
            }
            link.render();
            if let Some(next) = next {
                self.read(next).await?;
            }
        }
        Ok(())
    }

    async fn receive_watch(
        &mut self,
        link: &mut Link<'_>,
        reply: Reply<FollowItem>,
    ) -> Result<(), End> {
        // A timed-out watch cannot start work while a submitted request awaits its receipt.
        if self.watch_timer.is_none() {
            return Ok(());
        }
        match (self.watch_mode, reply) {
            (WatchMode::Probe, Reply::Err(error)) if error.code == "unknown_method" => {
                self.watch_mode = WatchMode::Legacy;
                self.subscribe(LEAD_WATCH).await?;
            }
            (WatchMode::Legacy, Reply::Item(FollowItem::Legacy(changed))) => {
                self.refresh |= changed || self.retry_read;
            }
            (WatchMode::Probe | WatchMode::Native, Reply::Item(item)) => match item {
                FollowItem::Update {
                    status,
                    page,
                    draft,
                } => {
                    let turn_ended = link.history
                        .follow(&mut link.workspace, status, page, draft)
                        .map_err(|message| End::Closed(message.into()))?;
                    // A Lead change may be this room's reply; its post is the durable copy.
                    self.queue_poll(link, Poll::Posts);
                    self.observe_session_identity(link).await?;
                    if turn_ended && Self::viewing_live_session(link) {
                        self.session_history_changed(link).await?;
                    }
                    link.render();
                    self.watch_mode = WatchMode::Native;
                }
                FollowItem::Heartbeat { heartbeat: true }
                    if matches!(self.watch_mode, WatchMode::Native) => {}
                FollowItem::Heartbeat { .. } | FollowItem::Legacy(_) => {
                    return Err(End::Closed(WATCH_EXPIRED.into()));
                }
            },
            (_, Reply::Err(error)) => {
                return Err(End::Closed(format!(
                    "Lead 알림 연결 실패: {}",
                    error.message
                )));
            }
            _ => return Err(End::Closed(WATCH_EXPIRED.into())),
        }
        self.watch_timer = Some(TimeoutFuture::new(WATCH_MS));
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
