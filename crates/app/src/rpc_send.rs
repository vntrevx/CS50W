//! Submit a browser request once and correlate its receipt.

use super::{End, Flight, LeadState, Link, SEND_MS, SEND_UNCERTAIN, Session, Submission, ended};
use dioxus::prelude::WritableExt;
use futures_util::SinkExt;
use gloo_net::websocket::Message;
use gloo_timers::future::TimeoutFuture;
use serde_json::json;

impl Session {
    pub(super) async fn send(&mut self, link: &mut Link, text: String) -> Result<(), End> {
        {
            let mut view = link.workspace.write();
            if self.send.is_some() {
                // Reject this command without disturbing the first send's state or receipt.
                view.finished = view.finished.wrapping_add(1);
                return Ok(());
            }
            if text.trim().is_empty() || !matches!(view.lead, LeadState::Ready | LeadState::Working)
            {
                view.finish_send(Some(
                    "Lead가 요청을 받을 수 있을 때 다시 보내 주세요.".into(),
                ));
                return Ok(());
            }
        }
        let Some(request_id) = request_id() else {
            link.workspace.write().finish_send(Some(
                "브라우저에서 요청 ID를 만들 수 없어 보내지 않았어요.".into(),
            ));
            return Ok(());
        };
        let (id, line) = match self.line(
            "lead.send",
            json!({"text": &text, "request_id": &request_id}),
        ) {
            Ok(encoded) => encoded,
            Err(error) => {
                link.workspace.write().finish_send(Some(error));
                return Ok(());
            }
        };
        let position = {
            let mut view = link.workspace.write();
            view.sending = true;
            view.send_notice = None;
            view.update_notice();
            view.messages.len()
        };
        if let Err(error) = self.socket.send(Message::Text(line)).await {
            link.workspace
                .write()
                .finish_send(Some(SEND_UNCERTAIN.into()));
            return Err(ended(error));
        }
        self.send = Some(Flight {
            id,
            value: Submission {
                request_id,
                text,
                position,
            },
            timer: TimeoutFuture::new(SEND_MS),
        });
        Ok(())
    }
}

fn request_id() -> Option<String> {
    let mut bytes = [0; 16];
    web_sys::window()?
        .crypto()
        .ok()?
        .get_random_values_with_u8_array(&mut bytes)
        .ok()?;
    Some(format!("web-{:032x}", u128::from_be_bytes(bytes)))
}
