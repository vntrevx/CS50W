//! Owner-wide inbox. Tern stays terminal-owned; remote-worker requests have no browser tickets.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Hub;
use super::dispatch::{Failure, ok, params};
use crate::config::Config;
use crate::host::Control;
use crate::host::headless::{Approval, ApprovalRefusal, Decision};
use crate::host::hosted::Hosting;
use crate::proto::{code, method};

// Each card has at most 4096 bytes of text. Even with 6x JSON escaping and metadata, this
// page fits under the hub and gate's 1 MiB limit. Resolving a visible card makes room for another.
const PAGE: usize = 16;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    ticket: String,
    decision: Decision,
}

#[derive(Serialize)]
struct Inbox {
    enabled: bool,
    approvals: Vec<Card>,
}

#[derive(Clone, Serialize)]
#[serde(tag = "owner", rename_all = "lowercase")]
pub(super) enum Owner {
    Lead,
    Lane {
        lane: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        room: Option<String>,
    },
}

#[derive(Serialize)]
struct Card {
    #[serde(flatten)]
    owner: Owner,
    #[serde(flatten)]
    approval: Approval,
}

pub(super) async fn call(hub: &Hub, name: &str, raw: Value) -> Result<Value, Failure> {
    match name {
        method::WEB_APPROVALS => {
            let _: Empty = params(raw).map_err(|_| bad("expected no approval list parameters"))?;
            let config = hub.config();
            let enabled = config.web.remote_approvals;
            let approvals = if enabled && !*hub.shutdown.borrow() {
                list(hub, &config).await
            } else {
                Vec::new()
            };
            ok(&Inbox { enabled, approvals })
        }
        method::WEB_APPROVAL_DECIDE => {
            let choice: Choice = params(raw).map_err(|_| bad("expected an approval ticket and approve_once or deny"))?;
            if choice.ticket.len() != 32 || !choice.ticket.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err(bad("invalid approval ticket"));
            }
            decide(hub, &choice).await.map_err(refused)?;
            Ok(json!({}))
        }
        _ => Err(Failure { code: code::UNKNOWN_METHOD, message: "unknown web approval method".into() }),
    }
}

fn bad(message: &str) -> Failure {
    Failure { code: code::BAD_REQUEST, message: message.into() }
}

fn refused(error: ApprovalRefusal) -> Failure {
    let (code, message) = match error {
        ApprovalRefusal::Disabled => (code::REFUSED, "web approvals are disabled"),
        ApprovalRefusal::Stale => (code::REFUSED, "approval is no longer available in the web inbox"),
        ApprovalRefusal::Busy => (code::BUSY, "another session operation is in flight"),
        ApprovalRefusal::Ambiguous => (code::INTERNAL, "approval write unconfirmed; do not resend"),
    };
    Failure { code, message: message.into() }
}

async fn list(hub: &Hub, config: &Config) -> Vec<Card> {
    let mut cards = Vec::new();
    if let Ok(lead) = hub.lead.live()
        && let Hosting::Headless(child) = lead.as_ref()
    {
        for approval in child.approvals(&child.snapshot(), config, PAGE) {
            cards.push(Card { owner: Owner::Lead, approval });
        }
    }
    for (key, session) in hub.lanes.web_approval_sessions() {
        if cards.len() == PAGE {
            break;
        }
        let Hosting::Headless(child) = session.as_ref() else { continue };
        let expected = child.snapshot();
        let pending = child.approvals(&expected, config, PAGE - cards.len());
        if pending.is_empty() {
            continue;
        }
        let Ok(room) = hub.lanes.web_approval_room(&key, &session, &expected).await else { continue };
        let owner = Owner::Lane { lane: key, room };
        cards.extend(pending.into_iter().map(|approval| Card { owner: owner.clone(), approval }));
    }
    cards
}

async fn decide(hub: &Hub, choice: &Choice) -> Result<(), ApprovalRefusal> {
    if !hub.config().web.remote_approvals {
        return Err(ApprovalRefusal::Disabled);
    }
    if *hub.shutdown.borrow() {
        return Err(ApprovalRefusal::Stale);
    }
    if let Ok(lead) = hub.lead.live()
        && let Hosting::Headless(child) = lead.as_ref()
        && child.has_approval(&choice.ticket)
    {
        let expected = child.snapshot();
        return child.decide_approval(&expected, &choice.ticket, choice.decision, &hub.jobs.ctx().config, || {
            if *hub.shutdown.borrow() {
                return None;
            }
            hub.lead.approval_current(&lead)
        }).await;
    }
    for (key, session) in hub.lanes.web_approval_sessions() {
        if let Hosting::Headless(child) = session.as_ref()
            && child.has_approval(&choice.ticket)
        {
            return hub.lanes.web_decide_approval(&key, &session, &choice.ticket, choice.decision).await;
        }
    }
    Err(ApprovalRefusal::Stale)
}
