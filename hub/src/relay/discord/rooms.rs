//! The Discord room of what the lead posts outside an answer to an owner message: a question it
//! records, or a dialog of its run. Each goes where its subject lives: a lane's thread, else the
//! room of the message the lane started from; a request-log item's thread, else its source's room;
//! for a run no owner message started, the room of the lane events that woke it. The callers fall
//! back to the home channel when none is known.

use serde_json::Value;

use super::Snowflake;
use crate::host::inbox::LEAD;
use crate::lanes::record::Record;
use crate::store::host::LATEST_PREFIX;
use crate::store::{Reads, Store};

/// The prefix of a `source` that names a lane (`lane:<key>`).
pub(crate) const LANE_SOURCE: &str = "lane:";

/// The room a reference names: a `discord:<id>` thread or room, or the room of a
/// `discord:<room>/<message>` (or `discord:<room>:<message>`) message.
pub(crate) fn of(reference: &str) -> Option<Snowflake> {
    let rest = reference.strip_prefix("discord:")?;
    Snowflake::parse(rest.split_once(['/', ':']).map_or(rest, |(room, _)| room))
}

/// A lane's room ([`Record::room`]).
pub(crate) fn of_record(rec: &Record) -> Option<Snowflake> {
    rec.room().and_then(Snowflake::parse)
}

fn lane(r: &Reads, key: &str) -> rusqlite::Result<Option<Snowflake>> {
    Ok(r.lane(key)?
        .and_then(|row| serde_json::from_str::<Record>(&row.record).ok())
        .as_ref()
        .and_then(of_record))
}

/// The room of lane `key` ([`of_record`]); `None` for an unknown lane or one without a Discord room.
pub(crate) async fn of_lane(store: &Store, key: &str) -> Option<Snowflake> {
    let key = key.to_string();
    store.read(move |r| lane(r, &key)).await.ok().flatten()
}

/// The room of request-log item `id`: its thread, else the room of the message it came from.
pub(crate) async fn of_request(store: &Store, id: i64) -> Option<Snowflake> {
    let row = store.read(move |r| r.request(id)).await.ok().flatten()?;
    row.thread
        .as_deref()
        .and_then(of)
        .or_else(|| of(&row.source))
}

/// What one message handed to the lead is about.
enum About {
    /// No event: a recap or a reminder.
    Note,
    /// A `lane.*` event about this lane: its `lane` field, else its subject.
    Lane(String),
    /// An event of another kind.
    Other,
}

fn about(r: &Reads, identity: Option<&str>) -> rusqlite::Result<About> {
    let (kind, key) = match identity {
        Some(i) if i.starts_with("event:") => {
            let Some(e) = i["event:".len()..]
                .parse()
                .ok()
                .map(|id| r.event(id))
                .transpose()?
                .flatten()
            else {
                return Ok(About::Other);
            };
            let field = e
                .fields
                .as_deref()
                .and_then(|f| serde_json::from_str::<Value>(f).ok())
                .and_then(|f| f.get("lane").and_then(Value::as_str).map(str::to_string));
            (e.kind, field.unwrap_or(e.subject))
        }
        Some(i) if i.starts_with(LATEST_PREFIX) => match i[LATEST_PREFIX.len()..].split_once(':') {
            Some((kind, subject)) => (kind.to_string(), subject.to_string()),
            None => return Ok(About::Other),
        },
        _ => return Ok(About::Note),
    };
    Ok(if kind.starts_with("lane.") {
        About::Lane(key)
    } else {
        About::Other
    })
}

fn run(r: &Reads) -> rusqlite::Result<Option<Snowflake>> {
    let mut room = None;
    for row in r.newest_delivery_rows(LEAD)? {
        if row.owner {
            return Ok(None);
        }
        let here = match about(r, row.identity.as_deref())? {
            About::Note => continue,
            About::Lane(key) => lane(r, &key)?,
            About::Other => None,
        };
        match (here, room) {
            (Some(here), None) => room = Some(here),
            (Some(here), Some(was)) if here == was => {}
            _ => return Ok(None),
        }
    }
    Ok(room)
}

/// The room of the lead's run when hub events alone woke it: the newest batch delivered to the
/// lead holds no owner message, and every event in it is about a lane with a room, the same one.
/// Other hub notes in the batch (a recap, a reminder) name no room and are passed over; an event of
/// another kind, a lane without a room, or two rooms leave it unknown (`None`).
pub(crate) async fn of_run(store: &Store) -> Option<Snowflake> {
    store.read(run).await.ok().flatten()
}
