//! Submit one message to the shown web inbox room and correlate its receipt. An unsettled
//! request sent again keeps its request ID, so the hub stores it once.

use super::{End, Flight, Link, SEND_MS, SEND_UNCERTAIN, Session, Submission, ended};
use crate::link::workspace::Pending;
use crate::ops;
use futures_util::SinkExt;
use gloo_net::websocket::Message;
use gloo_timers::future::TimeoutFuture;

impl Session {
    pub(super) async fn send(&mut self, link: &mut Link<'_>, text: String) -> Result<(), End> {
        {
            let view = &mut link.workspace;
            if self.send.is_some() {
                // Reject this command without disturbing the first send's state or receipt.
                view.finished = view.finished.wrapping_add(1);
                link.render();
                return Ok(());
            }
            if text.trim().is_empty() {
                link.finish_send(None);
                return Ok(());
            }
        }
        let room = link.workspace.board.room.clone();
        let Some(request_id) = link.workspace.request_for(&text, ops::request_id) else {
            link.finish_send(Some(
                "브라우저에서 요청 ID를 만들 수 없어 보내지 않았어요.".into(),
            ));
            return Ok(());
        };
        let encoded = ops::send_request(&room, &text, &request_id)
            .and_then(|(method, params)| self.line(method, params));
        let (id, line) = match encoded {
            Ok(encoded) => encoded,
            Err(error) => {
                link.finish_send(Some(error));
                return Ok(());
            }
        };
        {
            let view = &mut link.workspace;
            view.sending = true;
            view.send_notice = None;
            view.update_notice();
            // Shown before the request leaves, marked as sending until its receipt.
            view.messages.show_sending(request_id.clone(), &text);
            view.pending = Some(Pending {
                room,
                text,
                request_id: request_id.clone(),
            });
            super::super::save_pending(view.pending.as_ref());
            view.messages.scroll_after_update();
        }
        link.render();
        if let Err(error) = self.socket.send(Message::Text(line)).await {
            link.finish_send(Some(SEND_UNCERTAIN.into()));
            return Err(ended(error));
        }
        self.send = Some(Flight {
            id,
            value: Submission { request_id },
            timer: TimeoutFuture::new(SEND_MS),
        });
        Ok(())
    }
}
