-- 1 when the submitter opted the download into unread cleanup with the unread cleanup
-- key: Remove unread downloads may then take it even in a category folder an Arr uses.
-- Earlier rows are 0: nobody consented before this column.
ALTER TABLE queue ADD COLUMN unread_consent BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE items ADD COLUMN unread_consent BOOLEAN NOT NULL DEFAULT FALSE;
