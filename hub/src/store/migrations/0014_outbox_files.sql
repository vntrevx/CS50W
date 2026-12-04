-- Schema v14 (additive): the files a part carries as Discord attachments (EVR req. 68), a JSON list
-- of canonical paths read when the part is posted. Only the last part of a lead answer naming files
-- has them; its text is the line naming them, so an old reader posts that line without the files.

ALTER TABLE outbox_parts ADD COLUMN files TEXT;
