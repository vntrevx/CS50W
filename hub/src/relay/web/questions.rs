//! The web room's questions: the open OMP dialogs of the lead and of every live lane for the owner
//! to answer (through `lead.answer` and the lane `answer` op), and the owner's answer to a question
//! the lead recorded with `question.ask` and posted in a room. The answer settles the ledger entry
//! once and tells the lead; a secret dialog is listed but never answered here, so a raw credential
//! never passes through the web store.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Web, WebError, params};
use crate::host::inbox::{HUB_SENDER, Message, ReceiptState};
use crate::host::lead::Lead;
use crate::host::Runtime;
use crate::lanes::Lanes;
use crate::store::lead::{LeadDone, LeadWrite};
use crate::sys::secrets::mask_all;

/// Longest free answer, in bytes (the gate's `WEB_ANSWER_TEXT_MAX`).
const ANSWER_TEXT_MAX: usize = 1000;

/// `web.dialogs` and `web.answer`.
pub(super) async fn call<T: Runtime>(
    web: &Web,
    lead: &Arc<Lead<T>>,
    lanes: &Arc<Lanes<T>>,
    name: &str,
    raw: &Value,
) -> Result<Value, WebError> {
    match name {
        crate::proto::method::WEB_DIALOGS => Ok(dialogs(lead, lanes).await),
        crate::proto::method::WEB_ANSWER => answer(web, lead, raw).await,
        other => Err(WebError::bad(format!("unknown question method {other}"))),
    }
}

/// The web room of a `relay:room` thread, when it is one.
fn web_room(thread: Option<&str>) -> Option<&str> {
    thread?.strip_prefix(super::NAME)?.strip_prefix(':')
}

async fn dialogs<T: Runtime>(lead: &Arc<Lead<T>>, lanes: &Arc<Lanes<T>>) -> Value {
    let mut out: Vec<Value> = lead
        .snapshot()
        .map(|s| {
            s.dialogs
                .iter()
                .map(|d| json!({ "owner": "lead", "dialog": d }))
                .collect()
        })
        .unwrap_or_default();
    out.extend(lanes.pending_dialogs().await.into_iter().map(|(key, thread, d)| {
        let mut row = json!({ "owner": "lane", "lane": key, "dialog": d });
        if let Some(room) = web_room(thread.as_deref()) {
            row["room"] = json!(room);
        }
        row
    }));
    json!({ "dialogs": out })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    room: String,
    post: i64,
    question: String,
    option: Option<usize>,
    text: Option<String>,
    request_id: String,
}

/// Settles an open posted question with the owner's option or free text, then tells the lead.
async fn answer<T: Runtime>(
    web: &Web,
    lead: &Arc<Lead<T>>,
    raw: &Value,
) -> Result<Value, WebError> {
    let p: Answer = params(raw)?;
    let id = p.question.clone();
    let q = web
        .store
        .read(move |r| r.question(&id))
        .await?
        .ok_or_else(|| WebError::missing("no such question"))?;
    if !crate::config::valid_name(&p.room) || p.post <= 0 || q.room.as_ref() != Some(&p.room)
        || q.message.as_deref().and_then(|m| m.parse::<i64>().ok()) != Some(p.post)
    {
        return Err(WebError::refused("this question does not belong to this room and post"));
    }
    let outcome = match (p.option, p.text.as_deref().map(str::trim)) {
        (Some(n), None) if (1..=q.options.len()).contains(&n) => {
            format!("option {n} ({})", q.options[n - 1])
        }
        (Some(n), None) => {
            return Err(WebError::bad(format!(
                "question {} has {} options, not {n}",
                q.id,
                q.options.len()
            )));
        }
        (None, Some(t)) if !t.is_empty() && t.len() <= ANSWER_TEXT_MAX => {
            format!("free answer: {}", mask_all(t))
        }
        _ => return Err(WebError::bad("answer with exactly one of option or text")),
    };
    // The same committed answer reads back identically whatever request carried it, so a resend
    // after a failed hand-off reaches the lead instead of being refused as settled.
    let recorded = format!("owner web answer: {outcome}");
    let write = LeadWrite::QuestionSettle {
        id: q.id.clone(),
        state: "answered".into(),
        outcome: recorded.clone(),
    };
    match web.store.lead(write).await? {
        LeadDone::Done => {}
        LeadDone::Refused(_) if q.state == "answered" && q.outcome.as_deref() == Some(&recorded) => {}
        LeadDone::Refused(why) => return Err(WebError::refused(why)),
        _ => return Err(WebError::internal("unexpected settle receipt")),
    }
    let message = Message {
        sender: HUB_SENDER.into(),
        text: format!("[question {}] The owner answered \"{}\": {outcome}", q.id, q.text),
        urgent: true,
        owner: true,
        identity: Some(format!("question-answer:{}", q.id)),
        request_id: Some(format!("question-answer:{}", q.id)),
    };
    let receipt = lead.deliver(message).await.map_err(|e| {
        WebError::refused(format!("answer recorded, but the lead was not told ({e}); send it again"))
    })?;
    if receipt.state == ReceiptState::Failed {
        return Err(WebError::refused(format!(
            "answer recorded, but the lead was not told ({}); send it again",
            receipt.reason.unwrap_or_default()
        )));
    }
    Ok(json!({ "outcome": recorded }))
}
