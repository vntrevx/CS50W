//! Select operations notices and their receipts without loading chat text, attachments or event bodies.

use rusqlite::{Transaction, params};

use super::Reads;

pub(crate) struct Notice {
    pub(crate) id: i64,
    pub(crate) room: String,
    pub(crate) at_ms: i64,
    pub(crate) category: Option<String>,
    pub(crate) read: bool,
    pub(crate) resolution: bool,
    pub(crate) resolved: bool,
}

pub(super) fn categorize(tx: &Transaction<'_>, id: i64, category: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO web_ops_notice_state (post, category) VALUES (?1, ?2) \
         ON CONFLICT (post) DO UPDATE SET category = excluded.category WHERE category IS NULL",
        params![id, category],
    )?;
    Ok(())
}

/// The notice identity must still exist in this room and come from the operations producer.
pub(super) fn mark_read(tx: &Transaction<'_>, room: &str, id: i64) -> rusqlite::Result<bool> {
    tx.execute(
        "INSERT INTO web_ops_notice_state (post, read) \
         SELECT id, 1 FROM web_posts WHERE id = ?1 AND room = ?2 \
         AND kind = 'notice' AND substr(seed, 1, 4) = 'ops:' \
         ON CONFLICT (post) DO UPDATE SET read = 1",
        params![id, room],
    )
    .map(|changed| changed != 0)
}

impl Reads {
    /// Descending IDs, with an exclusive cursor. Both ranges use partial indexes of ops posts.
    pub(crate) fn web_alerts(&self, before: Option<i64>, limit: u32) -> rusqlite::Result<Vec<Notice>> {
        let mut query = self.0.prepare_cached(
            "SELECT p.id, p.room, p.created_ms, s.category, COALESCE(s.read, 0), \
             p.reply_to IS NOT NULL, EXISTS (SELECT 1 FROM web_posts q INDEXED BY web_ops_resolutions \
             WHERE q.kind = 'notice' AND substr(q.seed, 1, 4) = 'ops:' AND q.reply_to IS NOT NULL \
             AND q.reply_to = 'web:' || p.room || '/' || p.id AND q.id > p.id) \
             FROM web_posts p INDEXED BY web_ops_posts LEFT JOIN web_ops_notice_state s ON s.post = p.id \
             WHERE p.kind = 'notice' AND substr(p.seed, 1, 4) = 'ops:' AND p.id < ?1 \
             ORDER BY p.id DESC LIMIT ?2",
        )?;
        query.query_map(params![before.unwrap_or(i64::MAX), limit], |row| {
            Ok(Notice {
                id: row.get(0)?,
                room: row.get(1)?,
                at_ms: row.get(2)?,
                category: row.get(3)?,
                read: row.get(4)?,
                resolution: row.get(5)?,
                resolved: row.get(6)?,
            })
        })?
        .collect()
    }
}
