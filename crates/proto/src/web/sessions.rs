use serde_json::Value;

use super::{Refusal, WEB_SESSIONS, WEB_SESSION_CREATE, WEB_SESSION_HISTORY, WEB_SESSION_OPEN, WEB_SESSION_REMOVE, bad};

/// OMP uses lowercase UUIDs for persistent conversations, independently of its launch handles.
pub fn is_omp_session_id(s: &str) -> bool {
    s.len() == 36 && s.bytes().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
    })
}

fn session_id(v: &Value) -> bool {
    v.as_str().is_some_and(is_omp_session_id)
}

pub(super) fn admit(method: &str, params: &Value) -> Result<(), Refusal> {
    if method == WEB_SESSIONS && params.is_null() { return Ok(()); }
    let fields = params.as_object().ok_or_else(|| bad("expected named session fields"))?;
    // Missing is different from explicit null: a switch must name the selection the owner saw.
    let expected = || fields.get("expected").is_some_and(|v| v.is_null() || session_id(v));
    let id = || fields.get("id").is_some_and(session_id);
    let valid = match method {
        WEB_SESSIONS => fields.is_empty() || (fields.len() == 1 && fields.get("before").is_some_and(session_id)),
        WEB_SESSION_HISTORY => fields.len() == 1 && id(),
        WEB_SESSION_CREATE => fields.len() == 1 && expected(),
        WEB_SESSION_OPEN => fields.len() == 2 && id() && expected(),
        WEB_SESSION_REMOVE => id() && match params["mode"].as_str() {
            Some("hide") => fields.len() == 2,
            Some("delete") => fields.len() == 3 && params["confirm"] == params["id"],
            _ => false,
        },
        _ => false,
    };
    if valid { Ok(()) } else { Err(bad("invalid session selection or confirmation")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn switching_requires_observed_identity_and_deleting_confirms_the_exact_target() {
        let a = "12345678-1234-1234-abcd-123456789abc";
        let b = "98765432-1234-1234-abcd-123456789abc";
        for (method, params, allowed) in [
            (WEB_SESSIONS, json!({"before":b}), true),
            (WEB_SESSIONS, json!({"before":"../archive"}), false),
            (WEB_SESSION_CREATE, json!({"expected":null}), true),
            (WEB_SESSION_CREATE, json!({}), false),
            (WEB_SESSION_OPEN, json!({"id":a,"expected":b}), true),
            (WEB_SESSION_OPEN, json!({"id":a,"expected":null,"path":"/tmp/x"}), false),
            (WEB_SESSION_HISTORY, json!({"id":"../session"}), false),
            (WEB_SESSION_REMOVE, json!({"id":a,"mode":"hide"}), true),
            (WEB_SESSION_REMOVE, json!({"id":a,"mode":"delete","confirm":a}), true),
            (WEB_SESSION_REMOVE, json!({"id":a,"mode":"delete","confirm":b}), false),
            (WEB_SESSION_REMOVE, json!({"id":a,"mode":"delete"}), false),
        ] {
            assert_eq!(crate::web::admit(method, &params).is_ok(), allowed, "{method}: {params}");
        }
    }
}
