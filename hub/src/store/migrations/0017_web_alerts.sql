-- Additive: old writers keep both partial indexes current and can ignore the alert metadata.
CREATE INDEX web_ops_posts ON web_posts (id)
    WHERE kind = 'notice' AND substr(seed, 1, 4) = 'ops:';
CREATE INDEX web_ops_resolutions ON web_posts (reply_to, id)
    WHERE kind = 'notice' AND substr(seed, 1, 4) = 'ops:' AND reply_to IS NOT NULL;

-- Alert acknowledgements are independent of room history. An explicit read neither consumes a
-- room prefix nor gets inferred from merely opening the conversation.
CREATE TABLE web_ops_notice_state (
    post INTEGER PRIMARY KEY REFERENCES web_posts (id) ON DELETE CASCADE,
    category TEXT,
    read INTEGER NOT NULL DEFAULT 0 CHECK (read IN (0, 1))
) STRICT;
