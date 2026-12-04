//! The owner's model choices for one live session in the web app (`web.models`) and the verified
//! switch (`web.model.set`). Both name the process (`handle`) and its OMP conversation
//! (`session_id`) together, so a choice made for a session that stopped, restarted or moved to
//! another conversation is refused instead of applied to its successor. The suggestions are read on
//! the session's own host: a worker lane gets the worker's OMP settings and resolver.
//!
//! The dispatcher admits these methods for the owner only (`Needs::Owner`); the switch goes through
//! the same live-boundary checks as the panel always did ([`crate::jobs::Jobs::change_panel_lead`],
//! [`crate::lanes::Lanes::change_panel_model`]).

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::Hub;
use crate::config::Language;
use crate::config::session::LeadSettings;
use crate::host::hosted::Hosting;
use crate::host::{Control, Snapshot};
use crate::lanes::record::model_error;
use crate::omp::usage::model_suggestions;
use crate::proto::{code, method};
use crate::sys::secrets;
use crate::worker::Place;

/// A selector the owner may give, in bytes.
const SELECTOR_MAX: usize = 256;
/// A lane key, in bytes.
const KEY_MAX: usize = 128;
/// Suggestions offered for one session.
const OPTIONS_MAX: usize = 25;
/// Handle and conversation IDs, in bytes.
const ID_MAX: usize = 256;

type Failure = (&'static str, String);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelsParams {
    #[serde(default)]
    lane: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetParams {
    #[serde(default)]
    lane: Option<String>,
    handle: String,
    session_id: String,
    selector: String,
}

/// The session a call is about: the lead when no lane is named.
enum Which {
    Lead,
    Lane(String),
}

/// One live process and the conversation selected in it.
struct Target {
    handle: String,
    session_id: String,
    /// The current selector, empty when OMP has not reported a model.
    model: String,
}

/// `web.models {lane?}` → `{current, handle, session_id, options}`; `web.model.set {lane?, handle,
/// session_id, selector}` → `{model}`. Errors are `(code, message)` with the message masked.
pub(super) async fn call(hub: &Hub, name: &str, raw: &Value) -> Result<Value, Failure> {
    match name {
        method::WEB_MODELS => {
            let p: ModelsParams = params(raw)?;
            let which = which(p.lane)?;
            models(hub, &which).await.map_err(refused)
        }
        method::WEB_MODEL_SET => {
            let p: SetParams = params(raw)?;
            let which = which(p.lane.clone())?;
            if p.handle.is_empty() || p.handle.len() > ID_MAX {
                return Err(bad(format!("handle must be 1 to {ID_MAX} bytes")));
            }
            if p.session_id.is_empty() || p.session_id.len() > ID_MAX {
                return Err(bad(format!("session_id must be 1 to {ID_MAX} bytes")));
            }
            set(hub, &which, &p).await.map_err(refused)
        }
        _ => Err((code::UNKNOWN_METHOD, format!("unknown method '{name}'"))),
    }
}

fn params<T: DeserializeOwned>(raw: &Value) -> Result<T, Failure> {
    let value = if raw.is_null() {
        json!({})
    } else {
        raw.clone()
    };
    serde_json::from_value(value).map_err(|e| bad(format!("bad params: {e}")))
}

fn bad(message: String) -> Failure {
    (code::BAD_REQUEST, message)
}

fn refused(message: String) -> Failure {
    let code = if message.starts_with("busy") {
        code::BUSY
    } else {
        code::REFUSED
    };
    (code, secrets::mask(&message).into_owned())
}

fn which(lane: Option<String>) -> Result<Which, Failure> {
    match lane {
        None => Ok(Which::Lead),
        Some(key) if key.is_empty() || key.len() > KEY_MAX => {
            Err(bad(format!("lane must be 1 to {KEY_MAX} bytes")))
        }
        Some(key) => Ok(Which::Lane(key)),
    }
}

fn session(hub: &Hub, which: &Which) -> Option<Arc<Hosting>> {
    match which {
        Which::Lead => hub.lead.live().ok(),
        Which::Lane(key) => hub.lanes.live_model_session(key).filter(|s| s.alive()),
    }
}

fn target(snapshot: &Snapshot) -> Option<Target> {
    if snapshot.stop.is_some() {
        return None;
    }
    let session_id = snapshot.session_id.clone()?;
    let model = match (snapshot.routed_model(), snapshot.thinking.as_deref()) {
        (Some(model), Some(level)) => format!("{model}:{level}"),
        (model, _) => model.unwrap_or_default(),
    };
    Some(Target {
        handle: snapshot.handle.clone(),
        session_id,
        model,
    })
}

fn selected(handle: &str, session_id: &str, snapshot: &Snapshot) -> bool {
    snapshot.stop.is_none()
        && snapshot.handle == handle
        && snapshot.session_id.as_deref() == Some(session_id)
}

fn changed(lang: Language) -> String {
    match lang {
        Language::Korean => {
            "선택한 세션이 종료되었거나 변경됐어요. 모델 목록을 다시 불러와 주세요."
        }
        Language::English => "This session has stopped or changed. Load its models again.",
    }
    .into()
}

/// The configured lead selector as this session's OMP resolves it, with its thinking level kept.
async fn configured_lead(session: &impl Control, lead: &LeadSettings) -> Result<String, String> {
    let Some(level) = lead.thinking.as_deref() else {
        return Ok(lead.model.clone());
    };
    let resolved = session.resolve_model(&lead.model, Some(level)).await?;
    let model = resolved.model();
    let selector = format!("{model}:{level}");
    // A literal ID can also match the new spelling. Offer it only if it keeps both fields.
    let choice = session.resolve_model(&selector, None).await?;
    if choice.model() != model || choice.requested.as_deref() != Some(level) {
        return Err(format!(
            "{selector} does not select {model} with thinking {level}"
        ));
    }
    Ok(selector)
}

/// Valid selectors in the order given, each once, at most [`OPTIONS_MAX`].
fn options(suggestions: &[String]) -> Vec<&str> {
    let mut seen = HashSet::new();
    suggestions
        .iter()
        .map(String::as_str)
        .filter(|selector| {
            selector.len() <= SELECTOR_MAX
                && model_error(selector).is_none()
                && seen.insert(*selector)
        })
        .take(OPTIONS_MAX)
        .collect()
}

async fn models(hub: &Hub, which: &Which) -> Result<Value, String> {
    let config = hub.config();
    let lang = config.hub.language;
    let session = session(hub, which).ok_or_else(|| changed(lang))?;
    let chosen = target(&session.snapshot()).ok_or_else(|| changed(lang))?;
    let place = session.place();
    let omp = match &place {
        Place::Local => hub.jobs.ctx().omp.path(),
        Place::Worker(_) => Some("omp".into()),
    };
    let cwd = session.snapshot().cwd.clone();
    let (lead, omp_models) = tokio::join!(
        async {
            match &config.lead {
                Some(lead) => configured_lead(session.as_ref(), lead).await.map(Some),
                None => Ok(None),
            }
        },
        async {
            match omp.as_deref() {
                Some(omp) => model_suggestions(omp, &place, Path::new(&cwd)).await,
                None => Vec::new(),
            }
        }
    );
    let mut suggestions = Vec::new();
    match lead {
        Ok(lead) => suggestions.extend(lead),
        Err(why) => {
            crate::log::debug(
                "configured lead suggestion unavailable",
                &[("reason", &why)],
            );
        }
    }
    suggestions.extend(config.lanes.model.iter().cloned());
    let chains = &config.fallback.chains;
    suggestions.extend(chains.get("default").into_iter().flatten().cloned());
    suggestions.extend(
        chains
            .iter()
            .filter(|(role, _)| role.as_str() != "default")
            .flat_map(|(_, chain)| chain.iter().cloned()),
    );
    suggestions.extend(omp_models);

    // Tern may change model locally without publishing a new snapshot. Read back after all
    // discovery and check that both the process and conversation still match.
    session.refresh().await?;
    let current = self::session(hub, which).ok_or_else(|| changed(lang))?;
    let snapshot = current.snapshot();
    if !Arc::ptr_eq(&session, &current) || !selected(&chosen.handle, &chosen.session_id, &snapshot)
    {
        return Err(changed(lang));
    }
    if !snapshot.fresh {
        return Err("the selected session's current model is unavailable".into());
    }
    let now = target(&snapshot).ok_or_else(|| changed(lang))?;
    // What the other live sessions on the same host run now.
    let lanes = hub
        .lanes
        .live_model_sessions()
        .into_iter()
        .filter_map(|(key, _)| hub.lanes.live_model_session(&key));
    for other in hub.lead.live().ok().into_iter().chain(lanes) {
        let s = other.snapshot();
        if other.place() == place && s.stop.is_none() && s.session_id.is_some() {
            suggestions.extend(s.routed_model());
        }
    }
    Ok(json!({
        "current": (!now.model.is_empty()).then_some(now.model),
        "handle": now.handle,
        "session_id": now.session_id,
        "options": options(&suggestions),
    }))
}

async fn set(hub: &Hub, which: &Which, p: &SetParams) -> Result<Value, String> {
    let lang = hub.config().hub.language;
    if p.selector.len() > SELECTOR_MAX || model_error(&p.selector).is_some() {
        return Err(match lang {
            Language::Korean => "정확한 provider/id를 입력해 주세요 (최대 256바이트).".into(),
            Language::English => "Enter an exact provider/id, up to 256 bytes.".into(),
        });
    }
    let stale = || match lang {
        Language::Korean => {
            "선택한 세션이 종료되었거나 다시 시작됐어요. 모델 목록을 다시 불러와 주세요."
                .to_string()
        }
        Language::English => {
            "This session has stopped or restarted. Load its models again.".to_string()
        }
    };
    let live = session(hub, which).ok_or_else(stale)?;
    if !selected(&p.handle, &p.session_id, &live.snapshot()) {
        return Err(stale());
    }
    // The owner's authority is this request's; a hub that began to stop takes no more changes.
    let authorized = || !*hub.shutdown.borrow();
    let model = match which {
        Which::Lead => {
            hub.jobs
                .change_panel_lead(
                    hub.lead.as_ref(),
                    &p.handle,
                    &p.session_id,
                    &p.selector,
                    authorized,
                )
                .await?
        }
        Which::Lane(key) => {
            hub.lanes
                .change_panel_model(key, &p.handle, &p.session_id, &p.selector, authorized)
                .await?
        }
    };
    hub.jobs.wake_ops_panel();
    Ok(json!({ "model": model }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_keep_order_and_drop_repeats_and_invalid_selectors() {
        let long = format!("fake/{}", "x".repeat(SELECTOR_MAX));
        let given: Vec<String> = [
            "fake/primary:high",
            "fake/primary",
            "not a selector",
            "fake/primary",
            long.as_str(),
            "fake/backup:low",
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(
            options(&given),
            ["fake/primary:high", "fake/primary", "fake/backup:low"]
        );
        let many: Vec<String> = (0..40).map(|n| format!("fake/m{n}")).collect();
        assert_eq!(options(&many).len(), OPTIONS_MAX);
    }
}
