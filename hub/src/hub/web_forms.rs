//! Owner-wide OMP forms inbox, independent of approvals and of posted room questions.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::{Arc, Weak};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::Hub;
use super::dispatch::{Failure, ok, params};
use super::web_approvals::Owner;
use crate::host::Control;
use crate::host::headless::{FormAnswer, FormCard, FormRefusal, FormReply, ScheduledForm};
use crate::host::hosted::Hosting;
use crate::proto::{code, method};

// 16 projections of at most 4 KiB of text each fit even with JSON escaping and field metadata.
const PAGE: usize = 16;
pub(super) const TIMER_CAPACITY: usize = 128;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    ticket: String,
    answer: FormAnswer,
}

#[derive(Default, Serialize)]
struct Inbox {
    forms: Vec<Card>,
    local_only: usize,
}

#[derive(Serialize)]
struct Card {
    #[serde(flatten)]
    owner: Owner,
    #[serde(flatten)]
    form: Arc<FormCard>,
}

pub(super) async fn call(hub: &Hub, name: &str, raw: Value) -> Result<Value, Failure> {
    match name {
        method::WEB_FORMS => {
            if !raw.is_null() && !raw.as_object().is_some_and(serde_json::Map::is_empty) {
                return Err(bad("expected no forms list parameters"));
            }
            ok(&list(hub).await)
        }
        method::WEB_FORM_RESPOND => {
            let answer = raw.get("answer").and_then(Value::as_object);
            if answer.is_none_or(|answer| {
                answer.get("fields").and_then(Value::as_array)
                    .is_some_and(|fields| fields.iter().any(|field| !field.is_object()))
            }) {
                return Err(bad("expected a form ticket and answer object"));
            }
            let response: Response = params(raw).map_err(|_| bad("expected a form ticket and answer"))?;
            if response.ticket.len() != 32
                || !response.ticket.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(bad("invalid form ticket"));
            }
            respond(hub, &response.ticket, FormReply::Owner(&response.answer)).await.map_err(refused)?;
            Ok(json!({}))
        }
        _ => Err(Failure { code: code::UNKNOWN_METHOD, message: "unknown web form method".into() }),
    }
}

fn bad(message: &str) -> Failure {
    Failure { code: code::BAD_REQUEST, message: message.into() }
}

fn refused(reason: FormRefusal) -> Failure {
    let (code, message) = match reason {
        FormRefusal::Invalid => (code::BAD_REQUEST, "answer does not fit the form controls"),
        FormRefusal::Stale => (code::REFUSED, "form is no longer available in the web inbox"),
        FormRefusal::Busy => (code::BUSY, "another session operation is in flight"),
        FormRefusal::Ambiguous => (code::INTERNAL, "form response write unconfirmed; do not resend"),
    };
    Failure { code, message: message.into() }
}

async fn list(hub: &Hub) -> Inbox {
    let mut inbox = Inbox::default();
    if *hub.shutdown.borrow() {
        return inbox;
    }
    let config = hub.config();
    if let Ok(lead) = hub.lead.live()
        && let Hosting::Headless(child) = lead.as_ref()
        && let Some(_still_current) = hub.lead.approval_current(&lead)
    {
        let page = child.forms(&child.snapshot(), &config, PAGE);
        inbox.local_only += page.local_only;
        inbox.forms.extend(page.cards.into_iter().map(|form| Card { owner: Owner::Lead, form }));
    }
    for (key, session) in hub.lanes.web_approval_sessions() {
        let Hosting::Headless(child) = session.as_ref() else { continue };
        let expected = child.snapshot();
        let page = child.forms(&expected, &config, PAGE - inbox.forms.len());
        if page.cards.is_empty() && page.local_only == 0 {
            continue;
        }
        let Ok(room) = hub.lanes.web_approval_room(&key, &session, &expected).await else { continue };
        let owner = Owner::Lane { lane: key, room };
        inbox.local_only += page.local_only;
        inbox.forms.extend(page.cards.into_iter().map(|form| Card { owner: owner.clone(), form }));
    }
    inbox
}

async fn respond(hub: &Hub, ticket: &str, reply: FormReply<'_>) -> Result<(), FormRefusal> {
    let running = || !*hub.shutdown.borrow();
    if !running() {
        return Err(FormRefusal::Stale);
    }
    if let Ok(lead) = hub.lead.live()
        && let Hosting::Headless(child) = lead.as_ref()
        && child.has_form(ticket)
    {
        let expected = child.snapshot();
        return child.respond_form(&expected, ticket, reply, &hub.jobs.ctx().config, || {
            if !running() { return None; }
            hub.lead.approval_current(&lead)
        }).await;
    }
    for (key, session) in hub.lanes.web_approval_sessions() {
        if let Hosting::Headless(child) = session.as_ref()
            && child.has_form(ticket)
        {
            return hub.lanes.web_respond_form(&key, &session, ticket, reply, running).await;
        }
    }
    Err(FormRefusal::Stale)
}

/// One bounded, event-driven timer queue for all local children; no browser poll or connection is required.
pub(super) async fn run(hub: Weak<Hub>, mut scheduled: mpsc::Receiver<ScheduledForm>, mut stop: watch::Receiver<bool>) {
    let mut pending = BinaryHeap::<Reverse<ScheduledForm>>::new();
    loop {
        let next = pending.peek().map(|Reverse(form)| form.due);
        tokio::select! {
            biased;
            () = crate::host::startup::cancelled(&mut stop) => return,
            () = wait_for_due(next) => {
                let Some(Reverse(form)) = pending.pop() else { continue };
                let Some(hub) = hub.upgrade() else { return };
                // No retry after a concurrent owner response, unavailable child or uncertain write.
                // The headless session fences and publishes any uncertain write at its owning boundary.
                match respond(&hub, &form.ticket, FormReply::Recommended).await {
                    Ok(()) | Err(FormRefusal::Stale | FormRefusal::Busy | FormRefusal::Ambiguous | FormRefusal::Invalid) => {}
                }
            }
            received = scheduled.recv(), if pending.len() < TIMER_CAPACITY => {
                let Some(form) = received else { return };
                pending.push(Reverse(form));
            }
        }
    }
}

async fn wait_for_due(next: Option<Instant>) {
    match next {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}
