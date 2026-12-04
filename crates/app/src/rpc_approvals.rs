//! Owner approvals and forms share a socket slot separate from the room RPC queue.

use super::{ApprovalRequest, End, Flight, FollowItem, Link, Session, ended};
use futures_util::SinkExt;
use gloo_net::websocket::Message;
use gloo_timers::future::TimeoutFuture;
use proto::{ErrorBody, Reply, web};
use serde_json::{Value, json};

impl ApprovalRequest {
    const fn is_write(&self) -> bool {
        matches!(self, Self::Decide { .. } | Self::RespondForm { .. })
    }

    fn checked(&self) -> Result<(&'static str, Value), web::Refusal> {
        let (method, params) = match self {
            Self::List => (web::WEB_APPROVALS, json!({})),
            Self::ListForms => (web::WEB_FORMS, json!({})),
            Self::Decide { ticket, decision } => (
                web::WEB_APPROVAL_DECIDE,
                json!({"ticket": ticket, "decision": decision}),
            ),
            Self::RespondForm { ticket, answer } => (
                web::WEB_FORM_RESPOND,
                json!({"ticket": ticket, "answer": answer}),
            ),
        };
        web::admit(method, &params)?;
        Ok((method, params))
    }
}

impl Session {
    pub(super) async fn refresh_approvals(
        &mut self,
        link: &mut Link<'_>,
        explicit: bool,
    ) -> Result<(), End> {
        if self.approval.is_some() || !link.view.approvals_visible() {
            return Ok(());
        }
        link.workspace.approvals.loading(explicit);
        self.issue_approval(link, ApprovalRequest::List).await
    }

    pub(super) async fn decide_approval(
        &mut self,
        link: &mut Link<'_>,
        request: ApprovalRequest,
    ) -> Result<(), End> {
        if !link.view.approvals_visible() || !link.workspace.approvals.begin(&request) {
            return Ok(());
        }
        // A periodic read already in flight may describe the ticket before this decision.
        // Stop correlating that response; reconcile with a new read after the write settles.
        self.approval = None;
        self.issue_approval(link, request).await
    }

    async fn issue_approval(
        &mut self,
        link: &mut Link<'_>,
        request: ApprovalRequest,
    ) -> Result<(), End> {
        link.render();
        let (method, params) = match request.checked() {
            Ok(call) => call,
            Err(error) => {
                link.workspace.approvals.reply(
                    &request,
                    Err(ErrorBody {
                        code: error.code.to_owned(),
                        message: error.message,
                    }),
                );
                link.render();
                return Ok(());
            }
        };
        let (id, line) = self.line(method, params).map_err(End::Closed)?;
        self.socket.send(Message::Text(line)).await.map_err(ended)?;
        let deadline = if request.is_write() { 35_000 } else { 10_000 };
        self.approval = Some(Flight {
            id,
            value: request,
            timer: TimeoutFuture::new(deadline),
        });
        Ok(())
    }

    pub(super) async fn receive_approval(
        &mut self,
        link: &mut Link<'_>,
        request: ApprovalRequest,
        reply: Reply<FollowItem>,
    ) -> Result<(), End> {
        let inbox = &mut link.workspace.approvals;
        match reply {
            Reply::Ok(value) => inbox.reply(&request, Ok(value)),
            Reply::Err(error) => inbox.reply(&request, Err(error)),
            Reply::Item(_) => inbox.expire(&request),
        }
        self.after_approval(link, &request).await
    }

    pub(super) async fn approval_timeout(&mut self, link: &mut Link<'_>) -> Result<(), End> {
        if let Some(flight) = self.approval.take() {
            link.workspace.approvals.expire(&flight.value);
            self.after_approval(link, &flight.value).await?;
        }
        Ok(())
    }

    async fn after_approval(
        &mut self,
        link: &mut Link<'_>,
        request: &ApprovalRequest,
    ) -> Result<(), End> {
        match request {
            ApprovalRequest::List if link.view.approvals_visible() => {
                self.issue_approval(link, ApprovalRequest::ListForms).await?;
            }
            ApprovalRequest::Decide { .. } | ApprovalRequest::RespondForm { .. } => {
                self.refresh_approvals(link, true).await?;
            }
            ApprovalRequest::List | ApprovalRequest::ListForms => {}
        }
        link.render();
        Ok(())
    }
}
