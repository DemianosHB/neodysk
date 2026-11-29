-- Playback-triggered repairs jump pending health-check repair jobs in claim order
-- (issue #62). Ordering only; the fixed repair limits are unchanged.
ALTER TABLE repair_jobs ADD COLUMN from_streaming BOOLEAN NOT NULL DEFAULT FALSE
    CHECK (typeof(from_streaming) = 'integer');
