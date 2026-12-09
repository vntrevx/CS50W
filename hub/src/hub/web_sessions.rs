//! Owner-only OMP session operations. A browser chooses an ID, never a transcript path,
//! working directory, command line, or runtime. Starting and switching share the Lead's fence.
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};

use super::Hub;
use super::dispatch::{Failure, ok};
use crate::omp::catalog::{Catalog, CatalogError, valid_id};
use crate::proto::{code, method};
use crate::sys::secrets::mask_all;

fn bad() -> Failure {
    Failure { code: code::BAD_REQUEST, message: "invalid session selection or confirmation".into() }
}

fn refused(error: impl std::fmt::Display) -> Failure {
    Failure { code: code::REFUSED, message: mask_all(&error.to_string()) }
}

fn catalog_failure(error: CatalogError) -> Failure {
    let code = match error {
        CatalogError::NotFound => code::NOT_FOUND,
        CatalogError::Busy => code::BUSY,
        CatalogError::Confirmation => code::BAD_REQUEST,
        _ => code::REFUSED,
    };
    Failure { code, message: error.to_string() }
}

fn catalog(hub: &Hub) -> Result<Catalog, Failure> {
    let cwd = hub.config().lead.as_ref().and_then(|s| s.cwd.clone())
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .ok_or_else(|| refused("no Lead working directory configured"))?;
    Ok(Catalog::new(&hub.paths.state_dir, &cwd))
}

fn expected(raw: &Value) -> Result<Option<&str>, Failure> {
    match raw.get("expected") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if valid_id(s) => Ok(Some(s)),
        _ => Err(bad()),
    }
}

fn id(raw: &Value) -> Result<&str, Failure> {
    raw.get("id").and_then(Value::as_str).filter(|s| valid_id(s)).ok_or_else(bad)
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
enum Remove<'a> {
    Hide { id: &'a str },
    Delete { id: &'a str, confirm: &'a str },
}

pub(super) async fn call(hub: &Hub, name: &str, raw: Value) -> Result<Value, Failure> {
    let len = raw.as_object().map(serde_json::Map::len);
    match name {
        method::WEB_SESSIONS => {
            let before = match (len, raw.get("before")) {
                (None, None) if raw.is_null() => None,
                (Some(0), None) => None,
                (Some(1), Some(Value::String(id))) if valid_id(id) => Some(id.as_str()),
                _ => return Err(bad()),
            };
            let page = catalog(hub)?.list(before).await.map_err(catalog_failure)?;
            let active = hub.lead.selected_session().await.map_err(refused)?;
            Ok(json!({"sessions":page.sessions,"next":page.next,"active":active}))
        }
        method::WEB_SESSION_HISTORY if len == Some(1) => {
            ok(&catalog(hub)?.history(id(&raw)?).await.map_err(catalog_failure)?)
        }
        method::WEB_SESSION_CREATE if len == Some(1) => {
            let id = hub.lead.sidebar_create(expected(&raw)?).await.map_err(refused)?;
            Ok(json!({"id":id}))
        }
        method::WEB_SESSION_OPEN if len == Some(2) => {
            let expected = expected(&raw)?;
            let target = catalog(hub)?.resolve(id(&raw)?).await.map_err(catalog_failure)?;
            let id = hub.lead.sidebar_open(expected, target).await.map_err(refused)?;
            Ok(json!({"id":id}))
        }
        method::WEB_SESSION_REMOVE if len.is_some() => {
            let catalog = catalog(hub)?;
            let lead = std::sync::Arc::clone(&hub.lead);
            // A disconnect may drop this request, but filesystem work already started on the
            // blocking pool continues. Its owner must keep the switch fence until that work ends.
            tokio::spawn(async move {
                let id = id(&raw)?;
                match Remove::deserialize(&raw).map_err(|_| bad())? {
                    Remove::Hide { id } => lead.with_session_removal(id, false, async || {
                        catalog.hide(id).await.map_err(|e| e.to_string())
                    }).await.map_err(refused)?,
                    Remove::Delete { id, confirm } if id == confirm => {
                        let target = catalog.delete_target(id, confirm).await.map_err(catalog_failure)?;
                        lead.with_session_removal(id, true, async || {
                            catalog.delete(target).await.map_err(|e| e.to_string())
                        }).await.map_err(refused)?;
                    }
                    Remove::Delete { .. } => return Err(bad()),
                }
                Ok(json!({"id":id}))
            }).await.map_err(refused)?
        }
        _ => Err(bad()),
    }
}
