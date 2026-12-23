-- What the play routes keep across restarts: archive inspections (kind 1) and measured
-- geometry (kind 2), keyed by the content hash of the segments they describe.
CREATE TABLE play_cache (
    kind INTEGER NOT NULL,
    key TEXT NOT NULL,
    value BLOB NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (kind, key)
);
