//! Submit one message to the shown web inbox room and correlate its receipt. An unsettled
//! request sent again keeps its request ID, so the hub stores it once.

use super::{End, Flight, Link, SEND_MS, SEND_UNCERTAIN, Session, Submission, ended};
use crate::link::workspace::{Pending, PENDING_MAX};
use crate::ops::{self, SendMessage};
use futures_util::SinkExt;
use gloo_net::websocket::Message;
use gloo_timers::future::TimeoutFuture;

impl Session {
    pub(super) async fn send(&mut self, link: &mut Link<'_>, message: SendMessage) -> Result<(), End> {
        if self.send.is_some() {
            return Ok(());
        }
        if message.room != link.workspace.board.room {
            link.finish_send(Some("메시지를 보낼 대화방이 바뀌었어요.".into()));
            return Ok(());
        }
        if !link.workspace.sessions.can_send(&message.room) {
            link.finish_send(Some("보낼 OMP 세션을 확인하지 못했어요. 세션을 다시 열어 주세요.".into()));
            return Ok(());
        }
        let fresh = || (link.workspace.pending.len() < PENDING_MAX).then(ops::request_id).flatten();
        let Some(request_id) = link.workspace.request_for(&message.room, &message.draft, fresh) else {
            link.finish_send(Some(if link.workspace.pending.len() >= PENDING_MAX {
                "접수가 확인되지 않은 요청이 너무 많아요. 기존 요청을 확인한 뒤 다시 보내 주세요.".into()
            } else {
                "브라우저에서 요청 ID를 만들 수 없어 보내지 않았어요.".into()
            }));
            return Ok(());
        };
        let encoded = message.request(&request_id)
            .and_then(|(method, params)| self.line(method, params));
        let (id, line) = match encoded {
            Ok(encoded) => encoded,
            Err(error) => {
                link.finish_send(Some(error));
                return Ok(());
            }
        };
        let SendMessage { room, draft, .. } = message;
        {
            let view = &mut link.workspace;
            view.sending = true;
            view.send_notice = None;
            view.update_notice();
            // Shown before the request leaves, marked as sending until its receipt.
            view.messages.show_sending(request_id.clone(), draft.summary());
            view.record_pending(Pending {
                room: room.clone(),
                draft,
                request_id: request_id.clone(),
            });
            super::super::save_pending(&view.pending);
            view.messages.scroll_after_update();
        }
        link.render();
        if let Err(error) = self.socket.send(Message::Text(line)).await {
            link.finish_send(Some(SEND_UNCERTAIN.into()));
            return Err(ended(error));
        }
        self.send = Some(Flight {
            id,
            value: Submission { request_id, room },
            timer: TimeoutFuture::new(SEND_MS),
        });
        Ok(())
    }
}
