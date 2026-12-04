//! The Cataly hub control protocol envelope (Cataly `DESIGN.md` section 8): one JSON object per
//! line, at most [`MAX_LINE`] bytes. Requests are `{v, id, method, params}`; the hub answers
//! `{v, id, ok}` or `{v, id, err: {code, message}}`, and streams send `{v, id, item}` lines.
//! Fields only get added within a major, so unknown fields are ignored.

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod lead;
pub mod web;

/// Control protocol major this crate speaks.
pub const VERSION: u32 = 1;
/// Longest line either side sends, in bytes.
pub const MAX_LINE: usize = 1024 * 1024;

/// A request line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub v: u32,
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

impl Request {
    #[must_use]
    pub fn new(id: u64, method: impl Into<String>, params: Value) -> Self {
        Self {
            v: VERSION,
            id,
            method: method.into(),
            params,
        }
    }

    /// The request as one line, newline included.
    ///
    /// # Errors
    /// [`ProtoError::TooLong`] when the line exceeds [`MAX_LINE`].
    pub fn encode(&self) -> Result<String, ProtoError> {
        let mut line = serde_json::to_string(self).map_err(|e| ProtoError::Json(e.to_string()))?;
        line.push('\n');
        if line.len() > MAX_LINE {
            return Err(ProtoError::TooLong(line.len()));
        }
        Ok(line)
    }

    /// Decodes one request line (trailing newline allowed).
    ///
    /// # Errors
    /// On an oversized line, bad JSON, or another protocol major.
    pub fn decode(line: &str) -> Result<Self, ProtoError> {
        if line.len() > MAX_LINE {
            return Err(ProtoError::TooLong(line.len()));
        }
        let request: Self = serde_json::from_str(line.trim_end_matches(['\r', '\n']))
            .map_err(|e| ProtoError::Json(e.to_string()))?;
        if request.v != VERSION {
            return Err(ProtoError::Version(request.v));
        }
        Ok(request)
    }
}

/// The handshake between the app and the gate. The app's first WebSocket message is a
/// [`gate::Hello`]; the gate answers [`gate::Welcome`] or closes with [`gate::UNPAIRED`]. After
/// that every message is one hub
/// protocol line: requests from the app, hub lines (with the app's request IDs) from the gate.
pub mod gate {
    use serde::{Deserialize, Serialize};

    /// WebSocket close code for a missing or unknown pairing token.
    pub const UNPAIRED: u16 = 4401;

    /// Gate-local stream: a `true` item means the Lead changed; `false` is a heartbeat.
    pub const LEAD_WATCH: &str = "web.lead.watch";

    /// Gate-local request for a compact browser view of the Lead.
    pub const LEAD_STATUS: &str = "web.lead.status";

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Hello {
        pub token: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Welcome {
        /// The gate's version.
        pub gate: String,
    }
}

/// An error the hub returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
}

/// What one hub line carries for a request.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply<I = Value> {
    Ok(Value),
    Err(ErrorBody),
    /// One item of a stream (`events.follow`, `session.follow`).
    Item(I),
}

/// One decoded hub line.
#[derive(Debug, Clone, PartialEq)]
pub struct Response<I = Value> {
    pub id: u64,
    pub reply: Reply<I>,
}

#[derive(Deserialize)]
struct Wire<T, I> {
    v: u32,
    id: u64,
    ok: Option<T>,
    err: Option<ErrorBody>,
    item: Option<I>,
}

impl Response {
    /// Decodes one hub line (trailing newline allowed).
    ///
    /// # Errors
    /// On an oversized line, bad JSON, another protocol major, or a line with none or several of
    /// `ok`, `err` and `item`.
    pub fn decode(line: &str) -> Result<Self, ProtoError> {
        Self::decode_with_item(line)
    }

    /// Returns a hub line's request ID and whether it ends that request (`ok` or `err`). The
    /// line is checked as [`Response::decode`] checks it, without building its `ok` or `item`.
    ///
    /// # Errors
    /// The same size, JSON, version and shape errors as [`Response::decode`].
    pub fn decode_end(line: &str) -> Result<(u64, bool), ProtoError> {
        let wire = Wire::<IgnoredAny, IgnoredAny>::decode(line)?;
        match (wire.ok, wire.err, wire.item) {
            (Some(_), None, None) | (None, Some(_), None) => Ok((wire.id, true)),
            (None, None, Some(_)) => Ok((wire.id, false)),
            _ => Err(ProtoError::Shape),
        }
    }
}

impl<I: serde::de::DeserializeOwned> Response<I> {
    /// Decodes a stream item directly into its consumer type; unary replies retain their JSON body.
    ///
    /// # Errors
    /// Returns the same envelope, size and version errors as [`Response::decode`], and a JSON
    /// error when the item does not match the requested type.
    pub fn decode_with_item(line: &str) -> Result<Self, ProtoError> {
        let wire = Wire::decode(line)?;
        let reply = match (wire.ok, wire.err, wire.item) {
            (Some(ok), None, None) => Reply::Ok(ok),
            (None, Some(err), None) => Reply::Err(err),
            (None, None, Some(item)) => Reply::Item(item),
            _ => return Err(ProtoError::Shape),
        };
        Ok(Self { id: wire.id, reply })
    }
}

impl<T: serde::de::DeserializeOwned, I: serde::de::DeserializeOwned> Wire<T, I> {
    fn decode(line: &str) -> Result<Self, ProtoError> {
        if line.len() > MAX_LINE {
            return Err(ProtoError::TooLong(line.len()));
        }
        let wire: Self = serde_json::from_str(line.trim_end_matches(['\r', '\n']))
            .map_err(|e| ProtoError::Json(e.to_string()))?;
        if wire.v != VERSION {
            return Err(ProtoError::Version(wire.v));
        }
        Ok(wire)
    }
}

/// Why a line could not be encoded or decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    TooLong(usize),
    Json(String),
    Version(u32),
    Shape,
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLong(n) => write!(f, "line of {n} bytes exceeds {MAX_LINE}"),
            Self::Json(e) => write!(f, "bad JSON: {e}"),
            Self::Version(v) => write!(f, "hub speaks protocol {v}, expected {VERSION}"),
            Self::Shape => f.write_str("line carries none or several of ok, err, item"),
        }
    }
}

impl std::error::Error for ProtoError {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_encodes_one_line() {
        let line = Request::new(7, "status", json!({})).encode();
        assert_eq!(
            line,
            Ok("{\"v\":1,\"id\":7,\"method\":\"status\",\"params\":{}}\n".to_owned())
        );
    }

    #[test]
    fn decodes_each_reply_kind() {
        assert_eq!(
            Response::decode("{\"v\":1,\"id\":1,\"ok\":{\"pid\":3},\"extra\":true}\n"),
            Ok(Response {
                id: 1,
                reply: Reply::Ok(json!({"pid": 3}))
            })
        );
        assert_eq!(
            Response::decode(r#"{"v":1,"id":2,"err":{"code":"busy","message":"later"}}"#),
            Ok(Response {
                id: 2,
                reply: Reply::Err(ErrorBody {
                    code: "busy".into(),
                    message: "later".into()
                })
            })
        );
        assert_eq!(
            Response::decode(r#"{"v":1,"id":3,"item":[1]}"#),
            Ok(Response {
                id: 3,
                reply: Reply::Item(json!([1]))
            })
        );
    }

    #[test]
    fn rejects_other_major_and_bad_shape() {
        assert_eq!(
            Response::decode(r#"{"v":2,"id":1,"ok":1}"#),
            Err(ProtoError::Version(2))
        );
        assert_eq!(
            Response::decode(r#"{"v":1,"id":1}"#),
            Err(ProtoError::Shape)
        );
        assert_eq!(
            Response::decode(r#"{"v":1,"id":1,"ok":1,"item":2}"#),
            Err(ProtoError::Shape)
        );
    }

    #[test]
    fn decode_end_checks_lines_like_decode() {
        for line in [
            r#"{"v":1,"id":1,"ok":{"pid":3}}"#,
            r#"{"v":1,"id":2,"err":{"code":"busy","message":"later"}}"#,
            r#"{"v":1,"id":3,"item":[1]}"#,
            r#"{"v":1,"id":4,"ok":null,"item":2}"#,
            r#"{"v":1,"id":5,"err":{"code":"busy"}}"#,
            r#"{"v":2,"id":6,"ok":1}"#,
            r#"{"v":1,"id":7}"#,
            r#"{"v":1,"id":8,"ok":1,"item":2}"#,
            r#"{"v":1,"id":9,"item":[1}"#,
        ] {
            let full = Response::decode(line).map(|r| (r.id, !matches!(r.reply, Reply::Item(_))));
            assert_eq!(Response::decode_end(line), full, "{line}");
        }
    }

    #[test]
    fn request_round_trips_and_checks_major() {
        let request = Request::new(9, "lead.send", json!({"text": "hi"}));
        assert_eq!(
            request.encode().and_then(|l| Request::decode(&l)),
            Ok(request)
        );
        assert_eq!(
            Request::decode(r#"{"v":3,"id":1,"method":"status"}"#),
            Err(ProtoError::Version(3))
        );
    }

    #[test]
    fn rejects_oversized_lines() {
        let big = Request::new(1, "lane", json!({"text": "x".repeat(MAX_LINE)})).encode();
        assert!(matches!(big, Err(ProtoError::TooLong(_))));
        assert!(matches!(
            Response::decode(&" ".repeat(MAX_LINE + 1)),
            Err(ProtoError::TooLong(_))
        ));
    }
}
