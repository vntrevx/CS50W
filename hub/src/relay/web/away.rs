//! The owner's first new web message after a long silence gets a notice in that room only.
//! The notice covers activity since the owner's last message without reading other rooms or
//! sending raw excerpts or an urgent prompt to the Lead.

use rusqlite::{OptionalExtension, Statement, Transaction, params};

use crate::config::Language;
use crate::store::web::NewPost;

const POST_LIMIT: i64 = 16;

#[derive(Clone, Copy)]
struct Activity {
    id: i64,
    at_ms: i64,
}

/// Advance the owner-wide web activity checkpoint and build the notice, if this is a return.
/// Only call for a newly inserted owner post, in the same transaction that stores the notice.
///
/// # Errors
/// Returns the SQLite error if the checkpoint or the room history cannot be accessed.
pub(crate) fn notice(
    tx: &Transaction<'_>,
    room: &str,
    owner_id: i64,
    now: i64,
    away_ms: i64,
    language: Language,
) -> rusqlite::Result<Option<NewPost>> {
    let previous = last_activity(tx, owner_id)?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('web_owner_activity', json_array(?1, ?2)) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![owner_id, now],
    )?;
    let Some(previous) = previous.filter(|last| now.saturating_sub(last.at_ms) >= away_ms) else {
        return Ok(None);
    };
    let current = Activity {
        id: owner_id,
        at_ms: now,
    };
    let text = summary(tx, room, previous, current, language)?;
    let title = match language {
        Language::Korean => "자리를 비운 동안",
        Language::English => "While you were away",
    };
    Ok(Some(NewPost {
        room: room.into(),
        kind: "notice".into(),
        lane: None,
        thread: None,
        reply_to: None,
        title: Some(title.into()),
        text,
        seed: format!("away:{owner_id}"),
        digest: None,
        question: None,
        files: Vec::new(),
    }))
}

fn last_activity(tx: &Transaction<'_>, owner_id: i64) -> rusqlite::Result<Option<Activity>> {
    let decode = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Activity> {
        Ok(Activity {
            id: r.get(0)?,
            at_ms: r.get(1)?,
        })
    };
    let previous = tx
        .query_row(
            "SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]') \
             FROM meta WHERE key = 'web_owner_activity'",
            [],
            decode,
        )
        .optional()?;
    if previous.is_some() {
        return Ok(previous);
    }
    // On upgrade, the latest retained owner post starts the interval. Later, the checkpoint
    // survives history retention and is independent of other relays' activity.
    tx.query_row(
        "SELECT id, created_ms FROM web_posts WHERE kind = 'owner' AND id < ?1 \
         ORDER BY created_ms DESC, id DESC LIMIT 1",
        [owner_id],
        decode,
    )
    .optional()
}

fn summary(
    tx: &Transaction<'_>,
    room: &str,
    previous: Activity,
    current: Activity,
    language: Language,
) -> rusqlite::Result<String> {
    // Project metadata only. Even a previously stored unrecognizable credential cannot escape
    // from a post body, question payload, attachment, or log through this notice.
    let mut history = tx.prepare_cached(
        "SELECT id, kind, seed, created_ms FROM web_posts \
         WHERE room = ?1 AND id > ?2 AND id < ?3 AND seed NOT GLOB 'away:*' \
         ORDER BY id DESC LIMIT ?4",
    )?;
    let mut rows = history.query(params![room, previous.id, current.id, POST_LIMIT + 1])?;
    let mut event = tx.prepare_cached(
        "SELECT e.kind, e.severity FROM events e JOIN event_deliveries d ON d.event_id = e.id \
         WHERE e.id = ?1 AND d.destination = ?2 AND e.at_ms BETWEEN ?3 AND ?4 AND e.dry = 0",
    )?;
    let mut lines = String::new();
    let mut event_ids = Vec::new();
    let mut count = 0;
    while count < POST_LIMIT {
        let Some(row) = rows.next()? else {
            break;
        };
        let id: i64 = row.get(0)?;
        let kind: String = row.get(1)?;
        let label = match kind.as_str() {
            "owner" => ("내 메시지", "Your message"),
            "answer" => ("답변", "Reply"),
            "notice" => {
                let seed: String = row.get(2)?;
                let posted_ms: i64 = row.get(3)?;
                let source = room_event(
                    &mut event,
                    &seed,
                    (previous.at_ms, current.at_ms.min(posted_ms)),
                )?;
                if let Some((event_id, label)) = source {
                    if !event_ids.contains(&event_id) {
                        event_ids.push(event_id);
                    }
                    label
                } else {
                    ("알림", "Notice")
                }
            }
            "question" => ("질문", "Question"),
            "lane" => ("Lane 활동", "Lane activity"),
            _ => ("게시물", "Post"),
        };
        let label = match language {
            Language::Korean => label.0,
            Language::English => label.1,
        };
        lines.push_str(&format!("#{id} · {label}\n"));
        count += 1;
    }
    let more = count == POST_LIMIT && rows.next()?.is_some();
    let since = crate::jobs::instant_text(previous.at_ms);
    let events = event_ids.len();
    Ok(match (language, count) {
        (Language::Korean, 0) => {
            format!("마지막으로 웹 메시지를 보낸 뒤({since}) 이 방에 새 활동이 없습니다.")
        }
        (Language::English, 0) => {
            format!("No new activity in this room since your last web message ({since}).")
        }
        (Language::Korean, _) => {
            let recent = if more { "최근 " } else { "" };
            format!(
                "마지막 웹 메시지 이후({since})\n이 방의 {recent}게시물: {count}건 · 이벤트: {events}건\n{lines}"
            )
        }
        (Language::English, _) => {
            let recent = if more { "latest " } else { "" };
            format!(
                "Since your last web message ({since})\nRoom posts: {recent}{count} · Events: {events}\n{lines}"
            )
        }
    })
}

type EventLabel = (&'static str, &'static str);

fn room_event(
    stmt: &mut Statement<'_>,
    seed: &str,
    (since, now): (i64, i64),
) -> rusqlite::Result<Option<(i64, EventLabel)>> {
    // jobs::route::post_web uses this seed when it actually posts an event notice. An event
    // merely addressed to a configured destination is not evidence it reached this room.
    let Some((destination, id)) = seed.strip_prefix("job:").and_then(|s| s.split_once(':')) else {
        return Ok(None);
    };
    let Ok(id) = id.parse::<i64>() else {
        return Ok(None);
    };
    stmt.query_row(params![id, destination, since, now], |row| {
        let kind: String = row.get(0)?;
        let severity: String = row.get(1)?;
        let label = if matches!(severity.as_str(), "warning" | "error") {
            ("경고 또는 오류", "Warning or error")
        } else if kind.starts_with("github.") || kind.starts_with("pr.") {
            ("GitHub 이벤트", "GitHub event")
        } else if kind.starts_with("lead.") || kind.starts_with("session.") {
            ("세션 이벤트", "Session event")
        } else {
            ("이벤트", "Event")
        };
        Ok((id, label))
    })
    .optional()
}

#[cfg(test)]
mod tests;
