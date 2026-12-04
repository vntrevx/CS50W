-- Schema v15 (additive): the shell veto, model checks and bridge hellos find a lane by its run's
-- session handle, and a worker's parent by its session ID. These indexes answer both from the
-- record itself, so the lookup no longer reads every lane, and every writer, old readers included,
-- keeps them current. A record that is not valid JSON is left out, as the lookup skips it anyway.

CREATE INDEX lanes_handle ON lanes (json_extract(record, '$.handle')) WHERE json_valid(record);
CREATE INDEX lanes_session ON lanes (json_extract(record, '$.session_id')) WHERE json_valid(record);
