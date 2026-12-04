//! Owner-only dispatcher for the lane board, detail and revision-guarded actions.

use serde::Deserialize;
use serde_json::{Value, json};

use super::Hub;
use super::dispatch::{Failure, params};
use crate::lanes::record::key_error;
use crate::lanes::web_actions::Action;
use crate::lanes::web_view::{Kind, Page, Target, safe_text};
use crate::proto::{code, method};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    #[serde(default)]
    kind: Page,
    after: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Detail {
    key: String,
    kind: Kind,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    target: Target,
    action: Action,
    note: Option<String>,
}

pub(super) async fn call(hub: &Hub, name: &str, raw: Value) -> Result<Value, Failure> {
    match name {
        method::WEB_LANES => {
            let List { kind, after } = params(raw)?;
            if let Some(after) = after.as_deref() {
                check_key(after)?;
            }
            hub.lanes.web_lanes(&hub.workers, kind, after.unwrap_or_default()).await.map_err(refusal)
        }
        method::WEB_LANE_DETAIL => {
            let Detail { key, kind } = params(raw)?;
            check_key(&key)?;
            hub.lanes.web_lane_detail(&hub.workers, kind, key).await.map_err(refusal)?
                .ok_or_else(|| Failure { code: code::NOT_FOUND, message: "작업 기록이 없습니다.".into() })
        }
        method::WEB_LANE_ACTION => {
            let Choice { target, action, note } = params(raw)?;
            check_key(&target.key)?;
            if target.revision.is_empty() || target.revision.len() > 128 {
                return Err(bad("작업 버전이 올바르지 않습니다."));
            }
            let note = match note {
                Some(s) if s.len() <= 2_000 => {
                    let clean = safe_text(&s, 2_000);
                    if clean.is_empty() {
                        return Err(bad("내용을 입력하세요."));
                    }
                    Some(clean)
                }
                None if !action.needs_note() => None,
                _ => return Err(bad("내용을 입력하세요 (최대 2000바이트).")),
            };
            if *hub.shutdown.borrow() {
                return Err(refusal("허브가 종료 중입니다.".into()));
            }
            let outcome = hub.lanes.web_lane_action(&hub.workers, target, action, note)
                .await.map_err(refusal)?;
            Ok(json!({"outcome": outcome}))
        }
        _ => Err(Failure { code: code::UNKNOWN_METHOD, message: "지원하지 않는 작업 요청입니다.".into() }),
    }
}

fn check_key(key: &str) -> Result<(), Failure> {
    if key_error(key).is_some() {
        return Err(bad("작업 식별자가 올바르지 않습니다."));
    }
    Ok(())
}

fn bad(message: &str) -> Failure {
    Failure { code: code::BAD_REQUEST, message: message.to_string() }
}

fn refusal(message: String) -> Failure {
    Failure {
        code: if message.starts_with("busy") { code::BUSY } else { code::REFUSED },
        message: safe_text(&message, 1_000),
    }
}
