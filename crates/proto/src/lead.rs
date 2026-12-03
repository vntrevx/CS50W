//! The Lead state needed by the browser and its change watch.

use serde::{Deserialize, Serialize, de::IgnoredAny};

use crate::{ErrorBody, ProtoError, VERSION, Wire};

/// The owner-only Cataly hub stream for Lead status and numbered session events.
pub const EVENTS_FOLLOW: &str = "lead.events.follow";

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct StatusView {
    pub phase: Phase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<Snapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(from = "SnapshotFields")]
pub struct Snapshot {
    #[serde(flatten)]
    pub key: SessionKey,
    pub status: SessionState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_blocked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_event: Option<u64>,
}

// Deriving Deserialize with flatten would buffer every unrelated session field. Read the
// actual wire fields directly and let serde skip telemetry without materializing it.
#[derive(Deserialize)]
struct SnapshotFields {
    handle: String,
    session_id: Option<String>,
    view: Option<u64>,
    started_ms: Option<i64>,
    status: SessionState,
    input_blocked: Option<bool>,
    model: Option<String>,
    last_event: Option<u64>,
}

impl From<SnapshotFields> for Snapshot {
    fn from(fields: SnapshotFields) -> Self {
        Self {
            key: SessionKey {
                handle: fields.handle,
                session_id: fields.session_id,
                view: fields.view,
                started_ms: fields.started_ms,
            },
            status: fields.status,
            input_blocked: fields.input_blocked,
            model: fields.model,
            last_event: fields.last_event,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct SessionKey {
    pub handle: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    // A process/session start can reset the ring even when its conversation is resumed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    NotStarted,
    Starting,
    Live,
    Stopped,
    Held,
    Asleep,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SessionState {
    Idle,
    Working,
    Blocked,
    Error,
    #[serde(other)]
    Unknown,
}

impl StatusView {
    /// Decode the terminal hub reply for `id`, ignoring stream items and other IDs.
    ///
    /// # Errors
    /// On an oversized line, invalid reply, or another protocol major.
    pub fn decode_response(
        line: &str,
        id: u64,
    ) -> Result<Option<Result<Self, ErrorBody>>, ProtoError> {
        let wire: Wire<Self, IgnoredAny> = Wire::decode(line)?;
        let reply = match (wire.ok, wire.err, wire.item) {
            (Some(ok), None, None) => Some(Ok(ok)),
            (None, Some(err), None) => Some(Err(err)),
            (None, None, Some(_)) => None,
            _ => return Err(ProtoError::Shape),
        };
        Ok(if wire.id == id { reply } else { None })
    }

    /// Serialize this view in an `ok` envelope for the browser's request ID.
    ///
    /// # Errors
    /// If the reply cannot be serialized as JSON.
    pub fn encode_response(&self, id: u64) -> Result<String, serde_json::Error> {
        #[derive(Serialize)]
        struct Success<'a> {
            v: u32,
            id: u64,
            ok: &'a StatusView,
        }

        serde_json::to_string(&Success {
            v: VERSION,
            id,
            ok: self,
        })
    }
}
