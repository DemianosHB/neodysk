-- Whether a conversion run put the target in place, so its row may take it back even
-- after a restart; cleared when the row is done with the target.
ALTER TABLE library_files ADD COLUMN wrote_target BOOLEAN NOT NULL DEFAULT FALSE;
