//! The owner board projects native lane and queue records, never raw session dialogs or tool output.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::queue::Queued;
use super::record::Record;
use super::web_actions::Action;
use super::{Lanes, docs, evidence, revision_text};
use crate::host::dialogs::EntryKind;
use crate::host::{Control, Runtime, Snapshot};
use crate::store::Reads;
use crate::store::lanes::{ReportRow, Revision};
use crate::sys::{now_ms, secrets};
use crate::worker::link::Workers;

const REPORTS: u32 = 20;
const OUTPUT: usize = 12;
const PAGE: usize = 40;

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Page {
    #[default]
    Active,
    Archived,
    Queued,
}
const TEXT: usize = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Lane,
    Queued,
}

fn explicit_option<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(d)
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub(crate) key: String,
    pub(crate) kind: Kind,
    pub(crate) revision: String,
    #[serde(deserialize_with = "explicit_option")]
    pub(crate) room: Option<String>,
    #[serde(deserialize_with = "explicit_option")]
    source: Option<String>,
    #[serde(deserialize_with = "explicit_option")]
    thread: Option<String>,
}

fn source_parts(source: &str) -> Option<(&str, i64)> {
    let (room, id) = source.strip_prefix("web:")?.split_once('/')?;
    let id = id.parse::<i64>().ok().filter(|id| *id > 0)?;
    crate::config::valid_name(room).then_some((room, id))
}

impl Target {
    fn new(key: &str, kind: Kind, revision: String, source: Option<&str>, thread: Option<&str>) -> Self {
        let source = source.filter(|s| source_parts(s).is_some());
        let thread = thread.filter(|s| s.strip_prefix("web:").is_some_and(crate::config::valid_name));
        Self {
            key: key.into(),
            kind,
            revision,
            room: thread.and_then(super::rooms::of).or_else(|| source.and_then(super::rooms::of)),
            source: source.map(str::to_string),
            thread: thread.map(str::to_string),
        }
    }

    pub(super) fn lane(rec: &Record, rev: Revision) -> Self {
        // Native bookkeeping can change a binding or register a worktree without appending a
        // history entry. Those changes must also invalidate an inspected browser target.
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        for field in [
            rec.run_id.as_str(), rec.cwd.as_str(), rec.state.name(),
            rec.handle.as_deref().unwrap_or_default(),
            rec.session_id.as_deref().unwrap_or_default(),
            rec.session_file.as_deref().unwrap_or_default(),
            rec.lost.as_deref().unwrap_or_default(),
            rec.doubt.as_deref().unwrap_or_default(),
        ].into_iter().chain(rec.worktrees.iter().map(String::as_str)) {
            digest.update(&field.len().to_le_bytes());
            digest.update(field.as_bytes());
        }
        let fingerprint = crate::sys::hex(digest.finish().as_ref());
        let revision = format!("{}:{fingerprint}", revision_text(rev));
        Self::new(&rec.key, Kind::Lane, revision, rec.origin.as_deref(), rec.thread.as_deref())
    }

    pub(super) fn queued(q: &Queued, version: i64) -> Self {
        let get = |name| q.input.get(name).and_then(Value::as_str);
        Self::new(&q.key, Kind::Queued, q.web_revision(version), get("origin"), get("thread"))
    }

    /// Require the recorded thread association itself, not just a syntactically valid origin.
    pub(super) fn verified(&self, reads: &Reads) -> rusqlite::Result<bool> {
        let (Some(source), Some(thread)) = (self.source.as_deref(), self.thread.as_deref()) else {
            return Ok(false);
        };
        let Some((room, id)) = source_parts(source) else {
            return Ok(false);
        };
        let expected = format!("th-{id}");
        Ok(thread.strip_prefix("web:") == Some(expected.as_str())
            && reads.journal(source)?.is_some_and(|j| j.lane == self.key && j.parent == room
                && j.state == "confirmed" && j.thread.as_deref() == Some(expected.as_str()))
            && reads.web_post(id)?.is_some_and(|post| post.kind == "owner" && post.room == room)
            && reads.web_room(&expected)?.is_some_and(|row| row.kind == "thread"))
    }
}

#[derive(Serialize)]
struct Summary<'a> {
    target: Target,
    title: String,
    state: &'a str,
    worker: Option<&'a str>,
    worker_online: bool,
    actions: Vec<Action>,
    outcome: Option<String>,
    opened_ms: i64,
    closed_ms: Option<i64>,
}

pub(super) fn online(workers: &Workers, worker: Option<&str>) -> bool {
    worker.is_none_or(|name| workers.live(name).is_some())
}

pub(crate) fn safe_text(text: &str, max: usize) -> String {
    evidence::cut(&evidence::display(&secrets::mask_all(text)), max)
}

pub(super) fn assistant_output(snap: &Snapshot) -> Vec<String> {
    let mut output: Vec<_> = snap.recent.iter().rev().filter(|e| e.kind == EntryKind::Assistant)
        .take(OUTPUT).map(|e| safe_text(&e.text, TEXT)).collect();
    output.reverse();
    output
}

impl<R: Runtime> Lanes<R> {
    pub(super) fn bound_snapshot(&self, rec: &Record) -> Option<Arc<Snapshot>> {
        let session = self.session(&rec.key).filter(|s| s.alive())?;
        let snap = session.snapshot();
        (rec.handle.as_deref() == Some(snap.handle.as_str())
            && rec.session_id.is_some()
            && rec.session_id == snap.session_id).then_some(snap)
    }

    fn lane_summary<'a>(&self, workers: &Workers, rec: &'a Record, target: Target, verified: bool) -> Summary<'a> {
        let worker_online = online(workers, rec.worker.as_deref());
        let actions = if verified {
            Action::lane_options(rec, self.bound_snapshot(rec).as_deref(), worker_online)
        } else {
            Vec::new()
        };
        Summary {
            target,
            title: safe_text(&rec.title, 200),
            state: rec.state.name(),
            worker: rec.worker.as_deref(),
            worker_online,
            actions,
            outcome: rec.outcome.as_deref().or(rec.start_note.as_deref()).map(|s| safe_text(s, 300)),
            opened_ms: rec.opened_ms,
            closed_ms: rec.closed_ms,
        }
    }

    pub(crate) async fn web_lanes(&self, workers: &Workers, page: Page, after: String) -> Result<Value, String> {
        let (rows, queued, next) = self.env.store.read(move |r| {
            let mut rows = Vec::new();
            let mut queued = Vec::new();
            let limit = u32::try_from(PAGE + 1).unwrap_or(u32::MAX);
            let next = match page {
                Page::Active | Page::Archived => {
                    let page_rows = r.web_lane_page(matches!(page, Page::Archived), &after, limit)?;
                    let next = (page_rows.len() > PAGE).then(|| page_rows[PAGE - 1].key.clone());
                    for row in page_rows.into_iter().take(PAGE) {
                        if let Ok(rec) = serde_json::from_str::<Record>(&row.record) {
                            let target = Target::lane(&rec, (row.opened_ms, row.revision));
                            let verified = target.verified(r)?;
                            rows.push((rec, target, verified));
                        }
                    }
                    next
                }
                Page::Queued => {
                    let page_rows = r.web_queue_page(&after, limit)?;
                    let next = (page_rows.len() > PAGE).then(|| page_rows[PAGE - 1].id.clone());
                    for row in page_rows.into_iter().take(PAGE) {
                        if let Ok(q) = serde_json::from_str::<Queued>(&row.body) {
                            let target = Target::queued(&q, row.version);
                            let verified = target.verified(r)?;
                            queued.push((q, target, verified));
                        }
                    }
                    next
                }
            };
            Ok((rows, queued, next))
        }).await.map_err(|e| e.to_string())?;
        let lanes: Vec<_> = rows.into_iter().map(|(rec, target, verified)| {
            json!(self.lane_summary(workers, &rec, target, verified))
        }).collect();
        let queued: Vec<_> = queued.into_iter().map(|(q, target, verified)| {
            json!(queue_summary(workers, &q, target, verified))
        }).collect();
        let cfg = self.cfg();
        let choices: Vec<_> = cfg.workers.keys().map(|name| {
            json!({"online": online(workers, Some(name)), "name": name})
        }).collect();
        Ok(json!({"lanes": lanes, "queued": queued, "workers": choices, "next": next,
            "repos": cfg.lanes.repos.keys().collect::<Vec<_>>() }))
    }

    pub(crate) async fn web_lane_detail(&self, workers: &Workers, kind: Kind, key: String) -> Result<Option<Value>, String> {
        match kind {
            Kind::Lane => {
                let Some(((rec, target, verified), reports)) = self.env.store.read(move |r| {
                    let Some(row) = r.lane(&key)? else { return Ok(None) };
                    let rec: Record = serde_json::from_str(&row.record).map_err(|e|
                        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))?;
                    let target = Target::lane(&rec, (row.opened_ms, row.revision));
                    let verified = target.verified(r)?;
                    Ok(Some(((rec, target, verified), r.reports(&key, None, REPORTS)?)))
                }).await.map_err(|e| e.to_string())? else { return Ok(None) };
                let live_output = self.bound_snapshot(&rec).map(|snap| assistant_output(&snap));
                let output = live_output.as_deref().unwrap_or(&rec.web_output);
                let reports: Vec<_> = reports.iter().map(report).collect();
                let checks = web_checks(&rec);
                Ok(Some(json!({"lane": self.lane_summary(workers, &rec, target, verified), "reports": reports,
                    "checks": checks, "output": output,
                    "claim": rec.claim.as_ref().map(|c| json!({"evidence": safe_text(&c.evidence, TEXT),
                        "close_at_ms": c.close_at_ms, "explicit_review": super::web_actions::owner_review(&rec)})),
                    "objection": rec.objection.iter().take(16).map(|s| safe_text(s, TEXT)).collect::<Vec<_>>(),
                    "worktrees": rec.worktrees.iter().take(32).map(|s| safe_text(s, 512)).collect::<Vec<_>>(),
                    "cwd": safe_text(&rec.cwd, 512) })))
            }
            Kind::Queued => {
                let Some((q, target, verified)) = self.env.store.read(move |r| {
                    let Some(row) = r.coord(docs::QUEUED, &key)? else { return Ok(None) };
                    let q: Queued = serde_json::from_str(&row.body).map_err(|e|
                        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))?;
                    if !q.reserves() || r.lane(&key)?.is_some() {
                        return Ok(None);
                    }
                    let target = Target::queued(&q, row.version);
                    let verified = target.verified(r)?;
                    Ok(Some((q, target, verified)))
                }).await.map_err(|e| e.to_string())? else { return Ok(None) };
                Ok(Some(json!({"lane": queue_summary(workers, &q, target, verified), "reports": [],
                    "checks": [], "output": [], "claim": null, "objection": [], "worktrees": [],
                    "cwd": q.input.get("cwd").and_then(Value::as_str).map(|s| safe_text(s, 512)) })))
            }
        }
    }
}

fn queue_summary<'a>(workers: &Workers, q: &'a Queued, target: Target, verified: bool) -> Summary<'a> {
    let worker = q.worker();
    let worker_online = worker.is_some() && online(workers, worker);
    let actions = if verified { Action::queue_options(q, worker_online, now_ms()) } else { Vec::new() };
    Summary {
        target,
        title: safe_text(q.input.get("title").and_then(Value::as_str).unwrap_or(&q.key), 200),
        state: &q.state,
        worker,
        worker_online,
        actions,
        outcome: q.note.as_deref().map(|s| safe_text(s, 300)),
        opened_ms: q.created_ms,
        closed_ms: None,
    }
}

fn report(row: &ReportRow) -> Value {
    let evidence = serde_json::from_str::<Value>(&row.evidence).unwrap_or(Value::Null);
    let outputs: Vec<_> = ["attach", "files"].into_iter()
        .filter_map(|field| evidence.get(field).and_then(Value::as_array))
        .flatten().filter_map(Value::as_str)
        .filter_map(|p| Path::new(p).file_name()?.to_str()).take(16)
        .map(|p| safe_text(p, 256)).collect();
    json!({"id": format!("{}#{}", row.key, row.number), "at_ms": row.at_ms,
        "status": row.kind, "summary": safe_text(row.summary.as_deref().unwrap_or(&row.text), 500),
        "text": safe_text(&row.text, TEXT), "checks": [], "outputs": outputs })
}

fn web_checks(rec: &Record) -> Vec<Value> {
    if !rec.web_checks.is_empty() {
        return rec.web_checks.iter().map(|o| json!({"signal": safe_text(&o.signal, 256),
            "pass": o.pass, "detail": safe_text(&o.detail, 256)})).collect();
    }
    // Completed native runs store the machine checks alongside other receipts. Never return the
    // rest of that ledger (including model accounting and process or environment metadata).
    rec.receipt.iter().filter_map(|line| {
        let (state, outcome) = line.split_once(' ')?;
        let pass = match state { "pass" => true, "fail" => false, _ => return None };
        let (signal, detail) = outcome.rsplit_once(": ")?;
        Some(json!({"signal": safe_text(signal, 256), "pass": pass, "detail": safe_text(detail, 256)}))
    }).take(20).collect()
}
