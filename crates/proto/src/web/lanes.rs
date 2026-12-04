//! The browser may select an owner post and a configured workspace, not a command or host path.
use super::{Refusal, bad, id, positive, room, shape, text};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open<'a> {
    room: &'a str,
    post: i64,
    request_id: &'a str,
    key: &'a str,
    title: &'a str,
    task: &'a str,
    #[serde(borrow)]
    done: FileCheck<'a>,
    repo: Option<&'a str>,
    worker: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileCheck<'a> {
    kind: &'a str,
    path: &'a str,
}

fn lane_key(key: &str) -> Result<(), Refusal> {
    let mut bytes = key.bytes();
    if !(2..=61).contains(&key.len())
        || !bytes
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        || !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        || matches!(key, "lead" | "owner" | "hub" | "cataly" | "none" | "all")
    {
        return Err(bad("invalid lane key"));
    }
    Ok(())
}

pub(super) fn open(params: &Value) -> Result<(), Refusal> {
    let p: Open = shape(params)?;
    room("room", p.room)?;
    positive(p.post)?;
    lane_key(p.key)?;
    id("request_id", p.request_id)?;
    if !p
        .request_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(bad("invalid lane request ID"));
    }
    if p.title.trim().is_empty()
        || p.title.chars().count() > 200
        || p.title.chars().any(char::is_control)
    {
        return Err(bad("expected a one-line title of at most 200 characters"));
    }
    text("task", p.task, 1, 65_536)?;
    if p.task.trim().is_empty() {
        return Err(bad("expected a task"));
    }
    if p.done.kind != "file"
        || p.done.path.len() > 1024
        || p.done.path.contains('\\')
        || p.done.path.chars().any(char::is_control)
        || p.done
            .path
            .split('/')
            .any(|p| matches!(p, "" | "." | "..") || p.eq_ignore_ascii_case(".git"))
    {
        return Err(bad(
            "expected a relative output file in the selected workspace",
        ));
    }
    if let Some(repo) = p.repo {
        room("repo", repo)?;
    }
    if let Some(worker) = p.worker {
        room("worker", worker)?;
        if p.repo.is_none() {
            return Err(bad("a worker needs a configured repository"));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page<'a> {
    kind: Option<&'a str>,
    after: Option<&'a str>,
}

pub(super) fn list(params: &Value) -> Result<(), Refusal> {
    let p: Page = shape(params)?;
    if !matches!(p.kind, None | Some("active" | "archived" | "queued")) {
        return Err(bad("unknown board category"));
    }
    p.after.map_or(Ok(()), lane_key)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry<'a> {
    key: &'a str,
    kind: Kind,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Lane,
    Queued,
}

pub(super) fn detail(params: &Value) -> Result<(), Refusal> {
    let p: Entry = shape(params)?;
    match p.kind {
        Kind::Lane | Kind::Queued => lane_key(p.key),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target<'a> {
    key: &'a str,
    kind: Kind,
    revision: &'a str,
    room: Option<&'a str>,
    source: Option<&'a str>,
    thread: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Action<'a> {
    #[serde(borrow)]
    target: Target<'a>,
    action: &'a str,
    note: Option<&'a str>,
}

pub(super) fn action(params: &Value) -> Result<(), Refusal> {
    let p: Action = shape(params)?;
    let t = p.target;
    lane_key(t.key)?;
    id("revision", t.revision)?;
    // A complete snapshot, including nulls, is required: no wildcard bindings.
    if ["room", "source", "thread"]
        .iter()
        .any(|field| params["target"].get(*field).is_none())
    {
        return Err(bad("missing lane target binding"));
    }
    if let Some(name) = t.room {
        room("room", name)?;
    }
    if let Some(source) = t.source {
        let (name, n) = source
            .strip_prefix("web:")
            .and_then(|s| s.split_once('/'))
            .ok_or_else(|| bad("invalid lane source"))?;
        room("source room", name)?;
        let post = n.parse().map_err(|_| bad("invalid source post ID"))?;
        positive(post)?;
        if post.to_string() != n {
            return Err(bad("invalid source post ID"));
        }
    }
    if let Some(thread) = t.thread {
        room(
            "thread",
            thread
                .strip_prefix("web:")
                .ok_or_else(|| bad("invalid web thread"))?,
        )?;
    }
    if let Some(note) = p.note {
        text("note", note, 1, super::NOTE_MAX)?;
        if note.trim().is_empty() {
            return Err(bad("empty lane note"));
        }
    }
    match (t.kind, p.action) {
        (Kind::Queued, "start" | "cancel")
        | (Kind::Lane, "interrupt" | "pause" | "resume" | "reopen" | "check" | "review") => Ok(()),
        (Kind::Lane, "object" | "repair") if p.note.is_some() => Ok(()),
        _ => Err(bad("unsupported action or missing note for this lane")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn source_open_only_accepts_a_scoped_output_file() {
        let mut request = json!({"room":"home","post":7,"request_id":"r","key":"design","title":"설계","task":"문서 작성","done":{"kind":"file","path":"docs/plan.md"}});
        assert!(open(&request).is_ok());
        for check in [
            json!({"kind":"command","argv":["true"]}),
            json!({"kind":"file","path":"/tmp/unrelated"}),
            json!({"kind":"file","path":"nested/../outside"}),
            json!({"kind":"file","path":".git/HEAD"}),
        ] {
            request["done"] = check;
            assert!(open(&request).is_err());
        }
    }

    #[test]
    fn review_requires_the_full_displayed_target_and_queue_actions_stay_separate() {
        let mut req = json!({"target":{"key":"design","revision":"1:2","kind":"lane","room":"home","source":"web:home/7","thread":"web:th-7"},"action":"review"});
        assert!(action(&req).is_ok());
        req["target"]["kind"] = json!("queued");
        assert!(action(&req).is_err());
        req["action"] = json!("start");
        assert!(action(&req).is_ok());
        req["target"].as_object_mut().unwrap().remove("source");
        assert!(action(&req).is_err());
    }
}
