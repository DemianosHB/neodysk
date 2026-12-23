-- What the play routes keep across restarts: archive inspections (kind 1) and measured
-- geometry (kind 2), keyed by the content hash of the segments they describe.
CREATE TABLE play_cache (
    kind SMALLINT NOT NULL,
    key TEXT NOT NULL,
    value BYTEA NOT NULL,
    expires_at BIGINT NOT NULL,
    PRIMARY KEY (kind, key)
);
