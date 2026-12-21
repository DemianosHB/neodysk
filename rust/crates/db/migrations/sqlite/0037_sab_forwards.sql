-- Unstreamable NZBs forwarded to an external SABnzbd (#571). One row per forwarded job
-- while it is still in the queue; the job is not imported again once it has a row.
CREATE TABLE sab_forwards (
    job_id BLOB PRIMARY KEY NOT NULL REFERENCES queue (id) ON DELETE CASCADE,
    created_at BIGINT NOT NULL,
    -- Why the streaming import failed.
    reason TEXT NOT NULL,
    -- 0 sending, 1 sent, 2 importing.
    state SMALLINT NOT NULL,
    -- The external SABnzbd's nzo_id once it accepted the NZB.
    external_id TEXT,
    -- The last status the external SABnzbd reported (Queued, Downloading, ...).
    external_status TEXT,
    progress_permille INTEGER,
    attempts INTEGER NOT NULL DEFAULT 0,
    -- Backoff, Unix milliseconds.
    next_attempt_at BIGINT,
    last_error TEXT
);
CREATE INDEX sab_forwards_next ON sab_forwards (next_attempt_at);

-- The external SABnzbd's nzo_id of a forwarded job; NULL for every other job.
ALTER TABLE history ADD COLUMN external_id TEXT;

-- Deletes still owed to the external SABnzbd. No foreign key: a row must outlive the
-- queue or history row it came from.
CREATE TABLE sab_forward_deletes (
    external_id TEXT PRIMARY KEY NOT NULL,
    created_at BIGINT NOT NULL,
    -- 0 queue, 1 history.
    target SMALLINT NOT NULL,
    del_files BOOLEAN NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_attempt_at BIGINT,
    last_error TEXT
);
CREATE INDEX sab_forward_deletes_next ON sab_forward_deletes (next_attempt_at);
