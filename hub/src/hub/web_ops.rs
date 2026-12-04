//! Owner methods the web gate needs besides the inbox and the model picker: the check that a
//! browser's socket is held only by processes outside every session the hub runs (`web.peer`), and
//! the operations panel with its notification mute (`web.panel`, `web.mute`), and a worker's
//! details refresh (`web.worker.check`).
//!
//! Residual trust: the gate relays a paired browser's requests over this socket with the owner's
//! authority, so `web.peer` is what keeps a hosted OMP process from borrowing that authority through
//! a loopback connection. It is a placement check, not a sandbox: a process of the same OS user that
//! detaches from its session (re-parenting to PID 1 or a subreaper outside it), scrubs
//! `CATALY_LAUNCH`, or writes the pairing token file is indistinguishable from the owner's own
//! programs. Only a separate OS user (or sandbox) for sessions closes that.

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::Hub;
use super::dispatch::{self, Failure as RpcFailure};
use crate::proto::{code, method};

type Failure = (&'static str, String);

/// Most socket holders one `web.peer` call checks (the gate's own bound).
const PEER_PIDS_MAX: usize = 16;
/// Bytes of `/proc/<pid>/environ` read at most; a longer environment is refused, not truncated.
#[cfg(target_os = "linux")]
const ENVIRON_MAX: u64 = 1 << 20;
/// The variable every session the hub launches carries (`host::headless`, `host::tern`).
#[cfg(any(target_os = "linux", test))]
const LAUNCH_VAR: &[u8] = b"CATALY_LAUNCH=";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerParams {
    pids: Vec<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MuteParams {
    minutes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlertsParams {
    before: Option<i64>,
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlertReadParams {
    room: String,
    post: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerParams {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobPreviewParams {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobEnableParams {
    name: String,
    ack: bool,
    request_id: String,
}

pub(super) async fn overview(hub: &Hub, method: &str, raw: Value) -> Result<Value, RpcFailure> {
    match method {
        method::WEB_JOB_PREVIEW => {
            let params: JobPreviewParams = dispatch::params(raw)?;
            job_name(&params.name)?;
            dispatch::ok(&hub.jobs.web_job_preview(&params.name).await?)
        }
        method::WEB_JOB_ENABLE => {
            let params: JobEnableParams = dispatch::params(raw)?;
            job_name(&params.name)?;
            if params.request_id.is_empty()
                || params.request_id.len() > 128
                || params.request_id.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(rpc_failure(bad("invalid request ID".into())));
            }
            hub.jobs.web_job_enable(&params.name, params.ack).await?;
            Ok(json!({}))
        }
        method::WEB_LIMITS => {
            empty(method, &raw).map_err(rpc_failure)?;
            dispatch::ok(&dispatch::cached_limits(hub)?)
        }
        method::WEB_LEAD_START => {
            empty(method, &raw).map_err(rpc_failure)?;
            let phase = hub.lead.start_web().await.map_err(|text| rpc_failure(refused(text)))?;
            Ok(json!({ "phase": phase }))
        }
        _ => Err(rpc_failure((code::UNKNOWN_METHOD, format!("unknown method '{method}'")))),
    }
}

fn job_name(name: &str) -> Result<(), RpcFailure> {
    if crate::config::valid_name(name) {
        Ok(())
    } else {
        Err(rpc_failure(bad("invalid job name".into())))
    }
}

fn rpc_failure((code, message): Failure) -> RpcFailure {
    RpcFailure { code, message }
}

/// `web.peer {pids}` → `{owner}`; `web.panel {}` → the panel view; `web.mute {minutes}` → the
/// mute state; `web.worker.check {name}` → `{started}`. Errors are `(code, message)`.
pub(super) async fn call(hub: &Hub, name: &str, raw: &Value) -> Result<Value, Failure> {
    match name {
        method::WEB_PEER => {
            let p: PeerParams = params(raw)?;
            if p.pids.is_empty() || p.pids.len() > PEER_PIDS_MAX {
                return Err(bad(format!("name 1 to {PEER_PIDS_MAX} processes")));
            }
            Ok(json!({ "owner": outside_sessions(hub, &p.pids).await }))
        }
        method::WEB_PANEL => {
            empty(name, raw)?;
            let mut panel = hub.jobs.web_panel().await.map_err(refused)?;
            panel["lead_can_start"] = json!(hub.lead.check_web_start().await.is_ok());
            Ok(panel)
        }
        method::WEB_MUTE => {
            let p: MuteParams = params(raw)?;
            hub.jobs.web_mute(p.minutes).await.map_err(refused)
        }
        method::WEB_ALERTS => {
            let p: AlertsParams = params(raw)?;
            let limit = p.limit.unwrap_or(20);
            if p.before.is_some_and(|id| id <= 0) || !(1..=50).contains(&limit) {
                return Err(bad("invalid alerts page bounds".into()));
            }
            hub.jobs.web_alerts(p.before, limit).await.map_err(refused)
        }
        method::WEB_ALERT_READ => {
            let p: AlertReadParams = params(raw)?;
            if !crate::config::valid_name(&p.room) || p.post <= 0 {
                return Err(bad("invalid alert identity".into()));
            }
            if hub.jobs.web_read_alert(p.room, p.post).await.map_err(refused)? {
                Ok(json!({}))
            } else {
                Err((code::NOT_FOUND, "no such operations notice in this room".into()))
            }
        }
        method::WEB_WORKER_CHECK => {
            let p: WorkerParams = params(raw)?;
            Ok(json!({ "started": check_worker(hub, &p.name)? }))
        }
        _ => Err((code::UNKNOWN_METHOD, format!("unknown method '{name}'"))),
    }
}

/// Starts `name`'s light check for the owner's details view, as the ops panel's details press did;
/// whether one started. None starts when one ended within the last 30 s, a connection to it failed
/// within the retry interval, one is queued or running, or the hub stops (`Workers::check_now`).
/// The panel gathers the result once the check ends. `worker doctor` stays the owner's unthrottled
/// recheck.
fn check_worker(hub: &Hub, name: &str) -> Result<bool, Failure> {
    if !hub.config().workers.contains_key(name) {
        return Err((code::NOT_FOUND, format!("no worker named {name}")));
    }
    let Some(check) = hub.workers.check_now(name) else {
        return Ok(false);
    };
    let jobs = hub.jobs.clone();
    tokio::spawn(async move {
        let _ = check.await;
        jobs.wake_ops_panel();
    });
    Ok(true)
}

/// True only when every process is placed outside the hub's sessions on a complete parent chain
/// and does not carry a session's launch token. Any doubt answers false.
async fn outside_sessions(hub: &Hub, pids: &[u32]) -> bool {
    for &pid in pids {
        if pid <= 1 || carries_launch(pid).await {
            return false;
        }
        let chain = crate::sys::ancestry::chain(pid).await;
        if !chain.complete || hub.links.place(&chain.pids).is_some() {
            return false;
        }
    }
    true
}

/// Whether the process's environment names a session launch token; unreadable counts as yes.
#[cfg(target_os = "linux")]
async fn carries_launch(pid: u32) -> bool {
    use std::io::Read;
    let read = move || {
        let mut environ = Vec::new();
        let file = std::fs::File::open(format!("/proc/{pid}/environ")).ok()?;
        file.take(ENVIRON_MAX + 1).read_to_end(&mut environ).ok()?;
        if environ.len() as u64 > ENVIRON_MAX {
            return None;
        }
        Some(launch_in(&environ))
    };
    tokio::task::spawn_blocking(read)
        .await
        .ok()
        .flatten()
        .unwrap_or(true)
}

/// Other systems give no portable view of another process's environment; the gate does not ask
/// there (it has no socket-owner proof either), so the ancestry check stands alone.
#[cfg(not(target_os = "linux"))]
#[allow(clippy::unused_async)]
async fn carries_launch(_pid: u32) -> bool {
    false
}

#[cfg(any(target_os = "linux", test))]
fn launch_in(environ: &[u8]) -> bool {
    environ
        .split(|b| *b == 0)
        .any(|entry| entry.starts_with(LAUNCH_VAR))
}

fn params<T: DeserializeOwned>(raw: &Value) -> Result<T, Failure> {
    let value = if raw.is_null() {
        json!({})
    } else {
        raw.clone()
    };
    serde_json::from_value(value).map_err(|e| bad(format!("bad params: {e}")))
}

fn empty(method: &str, raw: &Value) -> Result<(), Failure> {
    if raw.is_null() || raw.as_object().is_some_and(serde_json::Map::is_empty) {
        Ok(())
    } else {
        Err(bad(format!("{method} takes no params")))
    }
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
    (code, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_token_is_found_only_as_a_whole_variable() {
        assert!(launch_in(b"HOME=/h\0CATALY_LAUNCH=abc\0"));
        assert!(launch_in(b"CATALY_LAUNCH=\0"));
        assert!(!launch_in(b"HOME=/h\0X_CATALY_LAUNCH=abc\0NOTE=CATALY_LAUNCH=1\0"));
        assert!(!launch_in(b""));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn own_process_environment_is_read() {
        // The test process carries no launch token unless the suite itself runs in a session.
        let expected = std::env::var_os("CATALY_LAUNCH").is_some();
        assert_eq!(carries_launch(std::process::id()).await, expected);
        // A process that does not exist cannot be read, so it counts as a session process.
        assert!(carries_launch(u32::MAX).await);
    }
}
