//! Open a native lane from one exact owner post. The browser supplies task content and selects
//! names, never native open options or an owner's spend/admission override.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Hub;
use super::dispatch::{Failure, ok, params};
use crate::lanes::{Caller, record, web_workspace};
use crate::proto::code;
use crate::store::lanes::{LaneDone, LaneWrite};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Open {
    room: String,
    post: i64,
    request_id: String,
    key: String,
    title: String,
    task: String,
    done: Done,
    repo: Option<String>,
    worker: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Done {
    File { path: String },
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    key: String,
    outcome: String,
    thread: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    repeat: Option<bool>,
}

fn failure(code: &'static str, message: impl Into<String>) -> Failure {
    Failure {
        code,
        message: message.into(),
    }
}

fn validate(p: &Open) -> Result<(), Failure> {
    let bad = |message: &str| failure(code::BAD_REQUEST, message);
    if !crate::config::valid_name(&p.room) || p.post <= 0 {
        return Err(bad("유효한 방과 원문 메시지가 필요합니다."));
    }
    if p.request_id.is_empty()
        || p.request_id.len() > 128
        || !p
            .request_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(bad("유효한 요청 ID가 필요합니다."));
    }
    if let Some(why) = record::key_error(&p.key) {
        return Err(failure(code::BAD_REQUEST, why));
    }
    let title = p.title.trim();
    if title.is_empty() || title.chars().count() > 200 || title.contains(char::is_control) {
        return Err(bad("제목은 1~200자의 한 줄로 입력하세요."));
    }
    if p.task.trim().is_empty() || p.task.len() > 64 * 1024 {
        return Err(bad("64 KiB 이내의 작업 내용을 입력하세요."));
    }
    let Done::File { path } = &p.done;
    if !web_workspace::valid_file(path) {
        return Err(bad(
            "완료 파일은 작업 디렉터리 내부의 상대 경로로 입력하세요.",
        ));
    }
    Ok(())
}

/// The durable native dedupe table also holds namespaced browser request reservations. The HTTP
/// request ID is not forwarded as a native generic-open ID (or an owner override token).
pub(super) async fn call(hub: &Hub, raw: Value) -> Result<Value, Failure> {
    let p: Open = params(raw)?;
    validate(&p)?;
    hub.lead.with_web_send(&p.room, async || open_from_post(hub, &p).await)
        .await.map_err(|why| failure(code::REFUSED, why))?
}

async fn open_from_post(hub: &Hub, p: &Open) -> Result<Value, Failure> {
    let post = p.post;
    if hub
        .store
        .read(move |r| r.web_owner_post_room(post))
        .await?
        .as_deref()
        != Some(p.room.as_str())
    {
        return Err(failure(
            code::REFUSED,
            "이 방의 소유자 원문만 작업으로 열 수 있습니다.",
        ));
    }
    // Hash the complete user intent, not current config or HEAD. The same request can be retried
    // after a reconnect, hub restart, or configuration/checkout change without doing more work.
    let wire = serde_json::to_vec(p).map_err(|e| failure(code::INTERNAL, e.to_string()))?;
    let digest = crate::config::sha256_hex(&wire);
    let request_id = format!("\0web.lane.open:{}", p.request_id);
    if let Some(reply) = earlier(hub, &request_id, &digest).await? {
        return ok(&reply);
    }
    let Done::File { path } = &p.done;
    let config = hub.config();
    let (cwd, worktree) = web_workspace::plan(
        &config,
        &hub.paths.state_dir,
        &p.key,
        p.repo.as_deref(),
        p.worker.as_deref(),
        path,
    )
    .await
    .map_err(|why| failure(code::REFUSED, why))?;
    match hub
        .store
        .lanes(LaneWrite::Dedupe {
            request_id: request_id.clone(),
            digest: digest.clone(),
            key: p.key.clone(),
            reserve: true,
        })
        .await?
    {
        LaneDone::Done => {}
        LaneDone::Refused(_) => {
            return earlier(hub, &request_id, &digest)
                .await?
                .ok_or_else(|| failure(code::INTERNAL, "작업 요청 기록을 확인할 수 없습니다."))
                .and_then(|reply| ok(&reply));
        }
        other => {
            return Err(failure(
                code::INTERNAL,
                format!("unexpected request reservation: {other:?}"),
            ));
        }
    }

    let source = format!("web:{}/{}", p.room, p.post);
    let result = start(hub, p, &cwd, worktree.as_ref(), &source).await;
    let stored =
        serde_json::to_string(&result).map_err(|e| failure(code::INTERNAL, e.to_string()))?;
    hub.store
        .lanes(LaneWrite::DedupeOutcome {
            request_id,
            outcome: stored,
        })
        .await?;
    result
        .map_err(|why| failure(code::REFUSED, why))
        .and_then(|reply| ok(&reply))
}

async fn earlier(hub: &Hub, id: &str, expected: &str) -> Result<Option<Receipt>, Failure> {
    let id = id.to_string();
    let Some((digest, _, outcome)) = hub.store.read(move |r| r.open_dedupe(&id)).await? else {
        return Ok(None);
    };
    if digest != expected {
        return Err(failure(
            code::REFUSED,
            "이 요청 ID는 다른 원문이나 작업에 사용되었습니다.",
        ));
    }
    let stored = outcome.ok_or_else(|| {
        failure(
            code::BUSY,
            "이전 작업 요청이 진행 중이거나 확인되지 않았습니다. 작업 목록에서 확인하세요.",
        )
    })?;
    let result: Result<Receipt, String> =
        serde_json::from_str(&stored).map_err(|e| failure(code::INTERNAL, e.to_string()))?;
    let mut reply = result.map_err(|why| failure(code::REFUSED, why))?;
    reply.repeat = Some(true);
    Ok(Some(reply))
}

async fn start(
    hub: &Hub,
    p: &Open,
    cwd: &Path,
    worktree: Option<&record::Worktree>,
    source: &str,
) -> Result<Receipt, String> {
    if let Some(tree) = worktree.filter(|_| p.worker.is_none()) {
        let parent = Path::new(&tree.path)
            .parent()
            .ok_or("작업 디렉터리 경로가 유효하지 않습니다.")?;
        crate::sys::fs::ensure_private_dir(parent).map_err(|e| e.to_string())?;
    }
    let Done::File { path } = &p.done;
    let opened = hub
        .lanes
        .call(
            Caller::Owner,
            &json!({
                "op": "open", "key": p.key, "title": p.title, "brief": p.task,
                "cwd": cwd, "worktree": worktree, "worker": p.worker,
                "checks": [crate::lanes::checks::Signal::WorkspaceFile { path: path.clone() }],
                "origin": source, "thread_from": source,
            }),
        )
        .await?;
    let outcome = opened["outcome"]
        .as_str()
        .ok_or("작업 시작 결과를 확인할 수 없습니다.")?;
    let source = source.to_string();
    let thread = hub
        .store
        .read(move |r| r.journal(&source))
        .await
        .map_err(|e| e.to_string())?
        .filter(|j| j.state == "confirmed" && j.lane == p.key)
        .and_then(|j| j.thread)
        .ok_or("작업의 스레드 연결을 확인할 수 없습니다.")?;
    Ok(Receipt {
        key: p.key.clone(),
        outcome: outcome.into(),
        thread: format!("web:{thread}"),
        repeat: None,
    })
}
