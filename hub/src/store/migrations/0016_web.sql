-- Schema v16 (additive): the owner's web inbox. Rooms (the home room, named rooms, lane threads),
-- their posts (the owner's messages, the lead's answers, notices, questions, lane posts) and the
-- files a post carries. Older relays' tables stay as they are: their records are kept, not moved.

CREATE TABLE web_rooms (
    room       TEXT PRIMARY KEY,
    kind       TEXT NOT NULL CHECK (kind IN ('room', 'thread')),
    title      TEXT,
    -- The room a thread was started from.
    parent     TEXT,
    status     TEXT CHECK (status IN ('working', 'waiting', 'done')),
    archived   INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    -- Posts up to this ID are read.
    read_upto  INTEGER NOT NULL DEFAULT 0,
    created_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE web_posts (
    id         INTEGER PRIMARY KEY,
    room       TEXT NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('owner', 'answer', 'notice', 'question', 'lane')),
    lane       TEXT,
    -- A post pointing to a thread room (a lane started from it).
    thread     TEXT,
    -- `web:<room>/<id>` of the post this one replies to.
    reply_to   TEXT,
    title      TEXT,
    -- Masked before it is stored.
    text       TEXT NOT NULL,
    -- Makes a post once: `send:<request id>` for the owner's, otherwise the poster's seed.
    seed       TEXT NOT NULL UNIQUE,
    -- The owner's message as sent, for a repeat of its request ID.
    digest     TEXT,
    question   TEXT,
    mark       TEXT CHECK (mark IN ('seen', 'done')),
    created_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX web_posts_room ON web_posts (room, id);
CREATE INDEX web_posts_owner ON web_posts (kind, created_ms) WHERE kind = 'owner';

CREATE TABLE web_files (
    post       INTEGER NOT NULL,
    idx        INTEGER NOT NULL,
    name       TEXT NOT NULL,
    mime       TEXT NOT NULL,
    bytes      BLOB NOT NULL,
    created_ms INTEGER NOT NULL,
    PRIMARY KEY (post, idx)
) STRICT;
