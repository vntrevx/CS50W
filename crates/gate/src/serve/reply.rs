//! Browser-only projections of local owner replies. Internal hub calls and the native CLI never
//! pass through these projections.

use proto::{MAX_LINE, ProtoError, Request, web};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{Queue, error_line};

const SPEND_OFFER: &str = "session.spend_offer";
const SPEND_CANCELLED: &str = "Spend offer cancelled";

#[derive(Clone, Copy)]
pub(super) enum Projection {
    None,
    LeadPage,
    LeadFollow,
    LaneRead,
    Events,
}

impl Projection {
    pub(super) fn for_request(request: &Request) -> Self {
        match request.method.as_str() {
            web::LEAD_EVENTS => Self::LeadPage,
            proto::lead::EVENTS_FOLLOW => Self::LeadFollow,
            web::LANE if request.params["op"] == "read" => Self::LaneRead,
            web::EVENTS_SINCE => Self::Events,
            _ => Self::None,
        }
    }

    pub(super) fn line(self, line: String) -> Result<String, ProtoError> {
        // The hub serializes the kind/field names as literal ASCII. A large message or draft
        // normally has none of these markers; forward its buffer without decoding the payload.
        // Escaped ASCII is also a candidate, so a different serializer cannot evade projection.
        let candidate = match self {
            Self::None => return Ok(line),
            Self::LeadPage | Self::LeadFollow => {
                // The prefix includes the leading quote but not the trailing one: it matches
                // both event kinds as well as a snapshot's `dialogs` key.
                line.contains(r#""dialog"#) || line.contains(r#""spend_offer"#)
            }
            Self::LaneRead => line.contains(r#""dialogs"#),
            Self::Events => line.contains(SPEND_OFFER),
        };
        if !candidate && !line.contains(r"\u00") {
            return Ok(line);
        }

        let mut wire: Value =
            serde_json::from_str(&line).map_err(|error| ProtoError::Json(error.to_string()))?;
        let reply = if wire.get("item").is_some() { "item" } else { "ok" };
        let Some(value) = wire.get_mut(reply) else {
            return Ok(line);
        };
        let changed = match self {
            Self::None => false,
            Self::LeadPage => page(value),
            Self::LeadFollow => {
                let page_changed = value.get_mut("page").is_some_and(page);
                let status_changed = value
                    .get_mut("status")
                    .and_then(|status| status.get_mut("session"))
                    .is_some_and(remove_dialogs);
                page_changed || status_changed
            }
            Self::LaneRead => remove_dialogs(value),
            Self::Events => rows(value.get_mut("events"), spend_event),
        };
        if changed {
            let line = serde_json::to_string(&wire)
                .map_err(|error| ProtoError::Json(error.to_string()))?;
            if line.len() > MAX_LINE {
                return Err(ProtoError::TooLong(line.len()));
            }
            Ok(line)
        } else {
            Ok(line)
        }
    }
}

pub(super) async fn forward_follow(id: u64, mut lines: mpsc::Receiver<String>, out: Queue) {
    while let Some(line) = lines.recv().await {
        match Projection::LeadFollow.line(line) {
            Ok(line) => {
                if !out.send(line).await {
                    return;
                }
            }
            Err(error) => {
                out.send(error_line(id, "gate", &error.to_string())).await;
                return;
            }
        }
    }
}

fn remove_dialogs(value: &mut Value) -> bool {
    value
        .as_object_mut()
        .is_some_and(|object| object.remove("dialogs").is_some())
}

fn rows(value: Option<&mut Value>, redact: fn(&mut Value) -> bool) -> bool {
    let Some(rows) = value.and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for row in rows {
        changed |= redact(row);
    }
    changed
}

fn page(page: &mut Value) -> bool {
    rows(page.get_mut("events"), |row| {
        let Some(event) = row.get_mut(1) else {
            return false;
        };
        // Keep every numbered row and its kind. Dropping a row could create a gap or leave the
        // reader's cursor behind when the hidden event was the newest in the session.
        match event["kind"].as_str() {
            Some(kind @ ("dialog_opened" | "dialog_closed")) => {
                *event = json!({"kind": kind});
                true
            }
            Some("spend_offer") => {
                *event = json!({"kind": "spend_offer", "count": event["count"]});
                true
            }
            _ => false,
        }
    })
}

fn spend_event(event: &mut Value) -> bool {
    if event["kind"] != SPEND_OFFER {
        return false;
    }
    // The stored event's display text interpolates the cancelled dialog's title (or ID).
    event["text"] = Value::String(SPEND_CANCELLED.into());
    true
}
