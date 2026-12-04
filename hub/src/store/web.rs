//! Store rows of the owner's web inbox: rooms (the home room, named rooms, lane threads), their posts
//! and the files a post carries. A post is made once per seed, so a retry after a lost answer finds
//! the post it made; the owner's own message is made once per request ID and never with other
//! content under the same ID.

use rusqlite::{OptionalExtension, Row, Transaction, params};

use super::Reads;

/// Rooms the inbox keeps at most; a new room past this is refused.
pub(crate) const ROOMS_MAX: i64 = 1000;
/// The prefix of a lane thread's room.
pub(crate) const THREAD_PREFIX: &str = "th-";
/// Posts kept for at least this long, and at least the newest [`POSTS_KEEP_MIN`].
const POSTS_KEEP_MS: i64 = 90 * 24 * 3_600_000;
const POSTS_KEEP_MIN: i64 = 10_000;
/// The files of a post are kept this long.
const FILES_KEEP_MS: i64 = 30 * 24 * 3_600_000;
/// The owner's uploads share this quota; charge metadata/page overhead for tiny files too.
const UPLOAD_QUOTA: i64 = 64 * 1024 * 1024;
const UPLOAD_FILE_CHARGE: i64 = 4096;
const QUOTE_CHARS: i64 = 2000;

/// A post to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewPost {
    pub(crate) room: String,
    pub(crate) kind: String,
    pub(crate) lane: Option<String>,
    pub(crate) thread: Option<String>,
    pub(crate) reply_to: Option<String>,
    pub(crate) title: Option<String>,
    /// Already masked.
    pub(crate) text: String,
    pub(crate) seed: String,
    /// The owner's message as sent: a repeat of its seed with another digest is refused.
    pub(crate) digest: Option<String>,
    pub(crate) question: Option<String>,
    /// Name, content type and bytes, already checked.
    pub(crate) files: Vec<(String, String, Vec<u8>)>,
}

/// Every web inbox mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WebWrite {
    Post(Box<NewPost>),
    /// An operations notice and its safe category commit in one transaction.
    OpsPost {
        post: Box<NewPost>,
        category: &'static str,
    },
    /// Acknowledges one operations notice without touching the room's read cursor.
    ReadAlert { room: String, id: i64 },
    /// An authenticated browser send and its optional return notice commit together.
    OwnerPost {
        post: Box<NewPost>,
        reply_id: Option<i64>,
        away_ms: i64,
        language: crate::config::Language,
    },
    /// Creates a lane thread room started from `parent`; kept when it exists.
    Thread {
        room: String,
        parent: String,
        title: String,
    },
    /// The status word of a thread, and whether it is archived.
    Status {
        room: String,
        status: String,
        archived: bool,
    },
    /// Posts up to `upto` are read.
    Read {
        room: String,
        upto: i64,
    },
    /// The seen or done mark on the owner's post.
    Mark {
        room: String,
        id: i64,
        mark: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WebDone {
    Posted { id: i64, duplicate: bool },
    Unread(i64),
    Done,
    AlertRead(bool),
    Refused(String),
    InvalidReply,
}

/// One stored file, without its bytes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct FileRow {
    pub(crate) index: i64,
    pub(crate) name: String,
    pub(crate) mime: String,
    pub(crate) bytes: i64,
}

/// One stored post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PostRow {
    pub(crate) id: i64,
    pub(crate) room: String,
    pub(crate) kind: String,
    pub(crate) lane: Option<String>,
    pub(crate) thread: Option<String>,
    pub(crate) reply_to: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) text: String,
    pub(crate) question: Option<String>,
    pub(crate) mark: Option<String>,
    pub(crate) created_ms: i64,
    pub(crate) read: bool,
    pub(crate) request_id: Option<String>,
    pub(crate) files: Vec<FileRow>,
}

/// One room as the inbox lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoomRow {
    pub(crate) room: String,
    pub(crate) kind: String,
    pub(crate) title: Option<String>,
    pub(crate) parent: Option<String>,
    pub(crate) status: Option<String>,
    pub(crate) archived: bool,
    pub(crate) unread: i64,
    pub(crate) last_id: i64,
    pub(crate) last_ms: i64,
}

/// A file's part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FilePart {
    pub(crate) name: String,
    pub(crate) mime: String,
    pub(crate) size: i64,
    pub(crate) data: Vec<u8>,
}

pub(crate) struct OwnerFile {
    pub(crate) index: i64,
    pub(crate) name: String,
    pub(crate) mime: String,
    pub(crate) data: Vec<u8>,
}

fn room_exists(tx: &Transaction<'_>, room: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM web_rooms WHERE room = ?1)",
        [room],
        |r| r.get(0),
    )
}

/// Creates `room` when missing; `false` when the room cap refuses it.
fn ensure_room(
    tx: &Transaction<'_>,
    room: &str,
    kind: &str,
    parent: Option<&str>,
    title: Option<&str>,
    now: i64,
) -> rusqlite::Result<bool> {
    if room_exists(tx, room)? {
        return Ok(true);
    }
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM web_rooms", [], |r| r.get(0))?;
    if count >= ROOMS_MAX {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO web_rooms (room, kind, title, parent, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![room, kind, title, parent, now],
    )?;
    Ok(true)
}

fn post(
    tx: &Transaction<'_>,
    p: &NewPost,
    now: i64,
    reply_id: Option<i64>,
) -> rusqlite::Result<WebDone> {
    let found: Option<(i64, Option<String>)> = tx
        .query_row(
            "SELECT id, digest FROM web_posts WHERE seed = ?1",
            [&p.seed],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, digest)) = found {
        if p.digest.is_some() && digest != p.digest {
            return Ok(WebDone::Refused(
                "this request_id was used for another message; nothing was sent".into(),
            ));
        }
        return Ok(WebDone::Posted {
            id,
            duplicate: true,
        });
    }
    if let Some(id) = reply_id {
        let present = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM web_posts WHERE id = ?1 AND room = ?2)",
            params![id, p.room],
            |r| r.get::<_, bool>(0),
        )?;
        if !present {
            return Ok(WebDone::InvalidReply);
        }
    }
    if p.kind == "owner" && !p.files.is_empty() && !uploads_fit(tx, &p.files)? {
        return Ok(WebDone::Refused(
            "web upload storage is full; no message was sent".into(),
        ));
    }
    let thread = p.room.starts_with(THREAD_PREFIX);
    if thread && !room_exists(tx, &p.room)? {
        return Ok(WebDone::Refused(format!("no thread {}", p.room)));
    }
    if !ensure_room(tx, &p.room, "room", None, None, now)? {
        return Ok(WebDone::Refused("too many rooms".into()));
    }
    tx.execute(
        "INSERT INTO web_posts (room, kind, lane, thread, reply_to, title, text, seed, digest, \
         question, created_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            p.room, p.kind, p.lane, p.thread, p.reply_to, p.title, p.text, p.seed, p.digest,
            p.question, now
        ],
    )?;
    let id = tx.last_insert_rowid();
    for (index, (name, mime, bytes)) in p.files.iter().enumerate() {
        tx.execute(
            "INSERT INTO web_files (post, idx, name, mime, bytes, created_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                i64::try_from(index).unwrap_or(i64::MAX),
                name,
                mime,
                bytes,
                now
            ],
        )?;
    }
    Ok(WebDone::Posted {
        id,
        duplicate: false,
    })
}

fn uploads_fit(tx: &Transaction<'_>, files: &[(String, String, Vec<u8>)]) -> rusqlite::Result<bool> {
    let used: i64 = tx.query_row(
        "SELECT COALESCE(SUM(length(f.bytes) + ?1), 0) FROM web_files AS f \
         JOIN web_posts AS p ON p.id = f.post WHERE p.kind = 'owner'",
        [UPLOAD_FILE_CHARGE],
        |r| r.get(0),
    )?;
    let incoming = files.iter().fold(0_i64, |total, (_, _, bytes)| {
        total
            .saturating_add(i64::try_from(bytes.len()).unwrap_or(i64::MAX))
            .saturating_add(UPLOAD_FILE_CHARGE)
    });
    Ok(incoming <= UPLOAD_QUOTA.saturating_sub(used))
}

pub(crate) fn write(tx: &Transaction<'_>, w: &WebWrite, now: i64) -> rusqlite::Result<WebDone> {
    match w {
        WebWrite::Post(p) => post(tx, p, now, None),
        WebWrite::OpsPost { post: row, category } => {
            let done = post(tx, row, now, None)?;
            if let WebDone::Posted { id, .. } = done {
                super::alerts::categorize(tx, id, category)?;
            }
            Ok(done)
        }
        WebWrite::ReadAlert { room, id } => {
            super::alerts::mark_read(tx, room, *id).map(WebDone::AlertRead)
        }
        WebWrite::OwnerPost {
            post: owner,
            reply_id,
            away_ms,
            language,
        } => {
            let result = post(tx, owner, now, *reply_id)?;
            if let WebDone::Posted {
                id,
                duplicate: false,
            } = result
                && let Some(notice) =
                    crate::relay::web::away::notice(tx, &owner.room, id, now, *away_ms, *language)?
            {
                match post(tx, &notice, now, None)? {
                    WebDone::Posted { .. } => {}
                    other => {
                        return Err(rusqlite::Error::ToSqlConversionFailure(
                            format!("return notice was not stored: {other:?}").into(),
                        ));
                    }
                }
            }
            Ok(result)
        }
        WebWrite::Thread {
            room,
            parent,
            title,
        } => Ok(
            if ensure_room(tx, room, "thread", Some(parent), Some(title), now)? {
                WebDone::Done
            } else {
                WebDone::Refused("too many rooms".into())
            },
        ),
        WebWrite::Status {
            room,
            status,
            archived,
        } => {
            let changed = tx.execute(
                "UPDATE web_rooms SET status = ?2, archived = ?3 WHERE room = ?1",
                params![room, status, archived],
            )?;
            Ok(if changed == 0 {
                WebDone::Refused(format!("no room {room}"))
            } else {
                WebDone::Done
            })
        }
        WebWrite::Read { room, upto } => {
            tx.execute(
                "UPDATE web_rooms SET read_upto = MAX(read_upto, COALESCE( \
                 (SELECT MAX(id) FROM web_posts WHERE room = ?1 AND id <= ?2), 0)) \
                 WHERE room = ?1",
                params![room, upto],
            )?;
            tx.query_row(
                "SELECT COUNT(*) FROM web_posts p JOIN web_rooms r ON r.room = p.room \
                 WHERE p.room = ?1 AND p.id > r.read_upto AND p.kind <> 'owner'",
                [room],
                |r| r.get(0),
            )
            .map(WebDone::Unread)
        }
        WebWrite::Mark { room, id, mark } => {
            // A done mark is never taken back to seen.
            tx.execute(
                "UPDATE web_posts SET mark = ?3 WHERE room = ?1 AND id = ?2 AND kind = 'owner' \
                 AND (mark IS NULL OR mark <> 'done')",
                params![room, id, mark],
            )?;
            Ok(WebDone::Done)
        }
    }
}

/// Post/file TTL does not discard pending owner work or the source text of its explicit citation.
pub(super) fn maintain(tx: &Transaction<'_>, now: i64) -> rusqlite::Result<()> {
    let old = "FROM web_posts WHERE created_ms < ?1 \
               AND id <= (SELECT COALESCE(MAX(id), 0) FROM web_posts) - ?2 \
               AND NOT (kind = 'owner' AND mark IS NOT 'done') \
               AND ('web:' || room || '/' || id) NOT IN \
                   (SELECT reply_to FROM web_posts WHERE kind = 'owner' \
                    AND mark IS NOT 'done' AND reply_to IS NOT NULL)";
    tx.execute(
        &format!("DELETE FROM web_files WHERE post IN (SELECT id {old})"),
        params![now - POSTS_KEEP_MS, POSTS_KEEP_MIN],
    )?;
    tx.execute(
        &format!("DELETE {old}"),
        params![now - POSTS_KEEP_MS, POSTS_KEEP_MIN],
    )?;
    tx.execute(
        "DELETE FROM web_files WHERE created_ms < ?1 AND NOT EXISTS \
         (SELECT 1 FROM web_posts p WHERE p.id = web_files.post AND p.kind = 'owner' \
          AND p.mark IS NOT 'done')",
        [now - FILES_KEEP_MS],
    )
    .map(drop)
}

const POST_COLUMNS: &str = "p.id, p.room, p.kind, p.lane, p.thread, p.reply_to, p.title, p.text, \
     CASE WHEN p.question IS NOT NULL THEN json_set(p.question, '$.state', \
       COALESCE((SELECT q.state FROM questions q WHERE q.id = json_extract(p.question, '$.id')), \
       'withdrawn')) END, p.mark, p.created_ms, p.id <= COALESCE(r.read_upto, 0) OR p.kind = 'owner', \
     CASE WHEN p.kind = 'owner' AND substr(p.seed, 1, 5) = 'send:' THEN substr(p.seed, 6) END";

fn post_of(r: &Row<'_>) -> rusqlite::Result<PostRow> {
    Ok(PostRow {
        id: r.get(0)?,
        room: r.get(1)?,
        kind: r.get(2)?,
        lane: r.get(3)?,
        thread: r.get(4)?,
        reply_to: r.get(5)?,
        title: r.get(6)?,
        text: r.get(7)?,
        question: r.get(8)?,
        mark: r.get(9)?,
        created_ms: r.get(10)?,
        read: r.get(11)?,
        request_id: r.get(12)?,
        files: Vec::new(),
    })
}

impl Reads {
    /// Ascending IDs. Without a cursor, return the latest page; `after = 0` starts at the oldest.
    pub(crate) fn web_posts(
        &self,
        room: Option<&str>,
        after: Option<i64>,
        before: Option<i64>,
        limit: usize,
    ) -> rusqlite::Result<Vec<PostRow>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let (filter, order) = if after.is_some() {
            ("p.id > ?2", "ASC")
        } else {
            ("p.id < ?3", "DESC")
        };
        // Separate query shapes so SQLite can seek the (room, id) index in a sparse room.
        let scope = if room.is_some() {
            "p.room = ?1 AND "
        } else {
            ""
        };
        let sql = format!(
            "SELECT {POST_COLUMNS} FROM web_posts p LEFT JOIN web_rooms r ON r.room = p.room \
             WHERE {scope}{filter} ORDER BY p.id {order} LIMIT ?4"
        );
        let mut stmt = self.0.prepare_cached(&sql)?;
        let mut rows: Vec<PostRow> = stmt
            .query_map(
                params![room, after, before.unwrap_or(i64::MAX), limit],
                post_of,
            )?
            .collect::<rusqlite::Result<_>>()?;
        if after.is_none() {
            rows.reverse();
        }
        self.with_files(&mut rows)?;
        Ok(rows)
    }

    /// Whether a post older than the first of `room` exists (every room when `None`).
    pub(crate) fn web_older(&self, room: Option<&str>, id: i64) -> rusqlite::Result<bool> {
        self.0.query_row(
            "SELECT EXISTS (SELECT 1 FROM web_posts WHERE (?1 IS NULL OR room = ?1) AND id < ?2)",
            params![room, id],
            |r| r.get(0),
        )
    }

    /// Attaches each listed post's files through the `(post, idx)` key, one indexed lookup per
    /// post, so a sparse room's page never scans other rooms' files between its IDs.
    fn with_files(&self, rows: &mut [PostRow]) -> rusqlite::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut stmt = self.0.prepare_cached(
            "SELECT idx, name, mime, length(bytes) FROM web_files WHERE post = ?1 ORDER BY idx",
        )?;
        for row in rows.iter_mut() {
            row.files = stmt
                .query_map([row.id], |r| {
                    Ok(FileRow {
                        index: r.get(0)?,
                        name: r.get(1)?,
                        mime: r.get(2)?,
                        bytes: r.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
        }
        Ok(())
    }

    /// One post by ID.
    pub(crate) fn web_post(&self, id: i64) -> rusqlite::Result<Option<PostRow>> {
        let sql = format!(
            "SELECT {POST_COLUMNS} FROM web_posts p LEFT JOIN web_rooms r ON r.room = p.room \
             WHERE p.id = ?1"
        );
        let Some(row) = self.0.query_row(&sql, [id], post_of).optional()? else {
            return Ok(None);
        };
        let mut rows = [row];
        self.with_files(&mut rows)?;
        let [row] = rows;
        Ok(Some(row))
    }

    /// The exact room of an owner-authored post, without reading its body or attachments.
    pub(crate) fn web_owner_post_room(&self, id: i64) -> rusqlite::Result<Option<String>> {
        self.0.query_row(
            "SELECT room FROM web_posts WHERE id = ?1 AND kind = 'owner'",
            [id],
            |row| row.get(0),
        ).optional()
    }

    /// The source excerpt is data only. A room comparison is part of the primary-key lookup.
    pub(crate) fn web_quote(&self, room: &str, id: i64) -> rusqlite::Result<Option<String>> {
        self.0
            .query_row(
                "SELECT substr(text, 1, ?3), length(CAST(text AS BLOB)) FROM web_posts \
                 WHERE id = ?1 AND room = ?2",
                params![id, room, QUOTE_CHARS],
                |r| {
                    let mut text: String = r.get(0)?;
                    if i64::try_from(text.len()).unwrap_or(i64::MAX) < r.get::<_, i64>(1)? {
                        text.push_str("…");
                    }
                    Ok(text)
                },
            )
            .optional()
    }

    /// Fetch bytes for only the queue item's own authenticated owner post, never its citation.
    pub(crate) fn web_owner_files(&self, room: &str, id: i64) -> rusqlite::Result<Vec<OwnerFile>> {
        let mut query = self.0.prepare_cached(
            "SELECT f.idx, f.name, f.mime, f.bytes FROM web_files f \
             JOIN web_posts p ON p.id = f.post \
             WHERE f.post = ?1 AND p.room = ?2 AND p.kind = 'owner' ORDER BY f.idx",
        )?;
        query.query_map(params![id, room], |r| {
            Ok(OwnerFile {
                index: r.get(0)?,
                name: r.get(1)?,
                mime: r.get(2)?,
                data: r.get(3)?,
            })
        })?
        .collect()
    }

    pub(crate) fn web_owner_file_posts(&self) -> rusqlite::Result<std::collections::HashSet<i64>> {
        let mut query = self.0.prepare_cached(
            "SELECT DISTINCT f.post FROM web_files f JOIN web_posts p ON p.id = f.post \
             WHERE p.kind = 'owner'",
        )?;
        query.query_map([], |r| r.get(0))?.collect()
    }

    /// The owner's post made under `seed`, by ID.
    pub(crate) fn web_seed(&self, seed: &str) -> rusqlite::Result<Option<i64>> {
        self.0
            .query_row("SELECT id FROM web_posts WHERE seed = ?1", [seed], |r| {
                r.get(0)
            })
            .optional()
    }

    /// The owner's posts after `after_id` that carry no mark yet, oldest first, at most `limit`:
    /// none of them was handed on in a round that saw it, so intake queues them (a queued or
    /// handed one is found as such). There is no age bound: an accepted post is pending until
    /// handled, however long the hub was down. The ID range seeks the primary key, so a scan past
    /// a cursor reads only newer posts.
    pub(crate) fn web_unmarked(&self, after_id: i64, limit: usize) -> rusqlite::Result<Vec<PostRow>> {
        let sql = format!(
            "SELECT {POST_COLUMNS} FROM web_posts p LEFT JOIN web_rooms r ON r.room = p.room \
             WHERE p.id > ?1 AND p.kind = 'owner' AND p.mark IS NULL ORDER BY p.id LIMIT ?2"
        );
        let mut stmt = self.0.prepare_cached(&sql)?;
        stmt.query_map(
            params![after_id, i64::try_from(limit).unwrap_or(i64::MAX)],
            post_of,
        )?
        .collect()
    }

    /// The owner's posts in `[since_ms, ...)`, oldest first, at most `limit`.
    pub(crate) fn web_owner_since(
        &self,
        since_ms: i64,
        limit: usize,
    ) -> rusqlite::Result<Vec<PostRow>> {
        let sql = format!(
            "SELECT {POST_COLUMNS} FROM web_posts p LEFT JOIN web_rooms r ON r.room = p.room \
             WHERE p.kind = 'owner' AND p.created_ms >= ?1 ORDER BY p.id LIMIT ?2"
        );
        let mut stmt = self.0.prepare(&sql)?;
        stmt.query_map(
            params![since_ms, i64::try_from(limit).unwrap_or(i64::MAX)],
            post_of,
        )?
        .collect()
    }

    /// The owner's previous post before `id`, its time.
    pub(crate) fn web_owner_before(&self, id: i64) -> rusqlite::Result<Option<i64>> {
        self.0
            .query_row(
                "SELECT created_ms FROM web_posts WHERE kind = 'owner' AND id < ?1 \
                 ORDER BY id DESC LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()
    }

    pub(crate) fn web_room(&self, room: &str) -> rusqlite::Result<Option<RoomRow>> {
        Ok(self.web_rooms_where(Some(room))?.into_iter().next())
    }

    /// Every room, the newest activity first.
    pub(crate) fn web_rooms(&self) -> rusqlite::Result<Vec<RoomRow>> {
        self.web_rooms_where(None)
    }

    fn web_rooms_where(&self, room: Option<&str>) -> rusqlite::Result<Vec<RoomRow>> {
        let mut stmt = self.0.prepare(
            "SELECT r.room, r.kind, r.title, r.parent, r.status, r.archived, \
             (SELECT COUNT(*) FROM web_posts p WHERE p.room = r.room AND p.id > r.read_upto \
              AND p.kind <> 'owner'), \
             COALESCE((SELECT MAX(id) FROM web_posts p WHERE p.room = r.room), 0), \
             COALESCE((SELECT MAX(created_ms) FROM web_posts p WHERE p.room = r.room), r.created_ms) \
             FROM web_rooms r WHERE ?1 IS NULL OR r.room = ?1 ORDER BY 9 DESC LIMIT ?2",
        )?;
        stmt.query_map(params![room, ROOMS_MAX], |r| {
            Ok(RoomRow {
                room: r.get(0)?,
                kind: r.get(1)?,
                title: r.get(2)?,
                parent: r.get(3)?,
                status: r.get(4)?,
                archived: r.get(5)?,
                unread: r.get(6)?,
                last_id: r.get(7)?,
                last_ms: r.get(8)?,
            })
        })?
        .collect()
    }

    /// Up to `max` bytes of file `index` of post `post` from `offset`.
    pub(crate) fn web_file(
        &self,
        post: i64,
        index: i64,
        offset: i64,
        max: i64,
    ) -> rusqlite::Result<Option<FilePart>> {
        self.0
            .query_row(
                "SELECT name, mime, length(bytes), substr(bytes, ?3 + 1, ?4) FROM web_files \
                 WHERE post = ?1 AND idx = ?2",
                params![post, index, offset, max],
                |r| {
                    Ok(FilePart {
                        name: r.get(0)?,
                        mime: r.get(1)?,
                        size: r.get(2)?,
                        data: r.get(3)?,
                    })
                },
            )
            .optional()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::open_temp;

    fn new(room: &str, seed: &str, digest: Option<&str>) -> WebWrite {
        WebWrite::Post(Box::new(NewPost {
            room: room.into(),
            kind: "owner".into(),
            lane: None,
            thread: None,
            reply_to: None,
            title: None,
            text: "hello".into(),
            seed: seed.into(),
            digest: digest.map(str::to_string),
            question: None,
            files: vec![("a.txt".into(), "text/plain".into(), b"abc".to_vec())],
        }))
    }

    #[tokio::test]
    async fn a_seed_makes_one_post_and_another_digest_is_refused() {
        let (store, _w, _dir) = open_temp("web-seed");
        let first = store.web(new("home", "send:r1", Some("d1"))).await.unwrap();
        let WebDone::Posted { id, duplicate } = first else {
            panic!("{first:?}")
        };
        assert!(!duplicate);
        assert_eq!(
            store.web(new("home", "send:r1", Some("d1"))).await.unwrap(),
            WebDone::Posted {
                id,
                duplicate: true
            }
        );
        assert!(matches!(
            store.web(new("home", "send:r1", Some("d2"))).await.unwrap(),
            WebDone::Refused(_)
        ));
        let posts = store
            .read(|r| r.web_posts(Some("home"), None, None, 10))
            .await
            .unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].files[0].bytes, 3);
        let part = store
            .read(move |r| r.web_file(id, 0, 1, 10))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((part.size, part.data), (3, b"bc".to_vec()));
    }

    #[tokio::test]
    async fn a_thread_must_exist_and_paging_returns_the_newest_ascending() {
        let (store, _w, _dir) = open_temp("web-thread");
        assert!(matches!(
            store.web(new("th-9", "x", None)).await.unwrap(),
            WebDone::Refused(_)
        ));
        let thread = WebWrite::Thread {
            room: "th-9".into(),
            parent: "home".into(),
            title: "[working] T".into(),
        };
        assert_eq!(store.web(thread).await.unwrap(), WebDone::Done);
        for n in 0..5 {
            store
                .web(new("th-9", &format!("s{n}"), None))
                .await
                .unwrap();
        }
        let newest = store
            .read(|r| r.web_posts(Some("th-9"), None, None, 2))
            .await
            .unwrap();
        let ids: Vec<i64> = newest.iter().map(|p| p.id).collect();
        assert!(ids[0] < ids[1], "ascending: {ids:?}");
        let first = ids[0];
        let older = store
            .read(move |r| r.web_posts(Some("th-9"), None, Some(first), 10))
            .await
            .unwrap();
        assert_eq!(older.len(), 3);
        let oldest = store
            .read(|r| r.web_posts(Some("th-9"), Some(0), None, 2))
            .await
            .unwrap();
        assert_eq!(
            oldest.iter().map(|p| p.id).collect::<Vec<_>>(),
            older.iter().take(2).map(|p| p.id).collect::<Vec<_>>()
        );
        let rooms = store.read(|r| r.web_rooms()).await.unwrap();
        assert_eq!(rooms[0].kind, "thread");
    }
}

#[cfg(test)]
mod file_tests {
    use super::*;
    use crate::store::tests::open_temp;

    fn with_file(room: &str, seed: &str, name: &str) -> WebWrite {
        WebWrite::Post(Box::new(NewPost {
            room: room.into(),
            kind: "answer".into(),
            lane: None,
            thread: None,
            reply_to: None,
            title: None,
            text: "t".into(),
            seed: seed.into(),
            digest: None,
            question: None,
            files: vec![(name.into(), "text/plain".into(), b"x".to_vec())],
        }))
    }

    #[test]
    fn expiry_keeps_pending_upload_and_quote_then_reconciles_after_source_pruning() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("migrations/0016_web.sql")).unwrap();
        let tx = db.transaction().unwrap();
        let WebWrite::Post(source) = with_file("home", "source", "old.txt") else {
            panic!("expected a source post");
        };
        let WebDone::Posted { id: source_id, .. } = post(&tx, &source, 0, None).unwrap() else {
            panic!("source did not post");
        };
        let WebWrite::Post(mut owner) = with_file("home", "send:citing", "pending.txt") else {
            panic!("expected an owner post");
        };
        owner.kind = "owner".into();
        owner.reply_to = Some(format!("web:home/{source_id}"));
        owner.digest = Some("payload-hash".into());
        let now = POSTS_KEEP_MS + 2;
        let sent_at = now - FILES_KEEP_MS - 1;
        let WebDone::Posted { id: owner_id, .. } = post(&tx, &owner, sent_at, Some(source_id)).unwrap() else {
            panic!("reply did not post");
        };
        tx.execute(
            "INSERT INTO web_posts (id, room, kind, text, seed, created_ms) \
             VALUES (?1, 'home', 'notice', 'new', 'new', ?2)",
            params![source_id + POSTS_KEEP_MIN, now],
        ).unwrap();
        maintain(&tx, now).unwrap();

        let has_source = || tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM web_posts WHERE id = ?1)",
            [source_id],
            |r| r.get::<_, bool>(0),
        ).unwrap();
        let has_pending_file = || tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM web_files WHERE post = ?1)",
            [owner_id],
            |r| r.get::<_, bool>(0),
        ).unwrap();
        assert!(has_source());
        assert!(has_pending_file());

        write(&tx, &WebWrite::Mark {
            room: "home".into(),
            id: owner_id,
            mark: "done".into(),
        }, now).unwrap();
        maintain(&tx, now).unwrap();
        assert!(!has_source());
        assert!(!has_pending_file());
        assert_eq!(
            post(&tx, &owner, now, Some(source_id)).unwrap(),
            WebDone::Posted { id: owner_id, duplicate: true },
        );
    }

    #[tokio::test]
    async fn read_cursor_cannot_consume_an_answer_that_has_not_arrived() {
        let (store, _w, _dir) = open_temp("web-read-cursor");
        store.web(with_file("home", "one", "a")).await.unwrap();
        assert_eq!(
            store
                .web(WebWrite::Read {
                    room: "home".into(),
                    upto: i64::MAX
                })
                .await
                .unwrap(),
            WebDone::Unread(0)
        );
        store.web(with_file("home", "two", "b")).await.unwrap();
        let room = store.read(|r| r.web_room("home")).await.unwrap().unwrap();
        assert_eq!(room.unread, 1);
    }

    #[tokio::test]
    async fn a_page_carries_only_its_own_posts_files() {
        let (store, _w, _dir) = open_temp("web-files-rooms");
        for n in 0..6 {
            let room = if n % 3 == 0 { "sparse" } else { "busy" };
            store
                .web(with_file(room, &format!("s{n}"), &format!("{room}-{n}")))
                .await
                .unwrap();
        }
        let posts = store
            .read(|r| r.web_posts(Some("sparse"), None, None, 10))
            .await
            .unwrap();
        assert_eq!(posts.len(), 2);
        for p in &posts {
            assert_eq!(p.files.len(), 1, "{p:?}");
            assert!(p.files[0].name.starts_with("sparse-"), "{p:?}");
        }
    }
}
