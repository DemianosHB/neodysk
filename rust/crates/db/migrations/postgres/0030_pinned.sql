-- 1 when the file is pinned to the disk cache: a prefetch holds it there and eviction
-- skips it. Earlier rows are 0: nothing was pinned before this column.
ALTER TABLE items ADD COLUMN pinned SMALLINT NOT NULL DEFAULT 0;
CREATE INDEX items_pinned ON items (pinned) WHERE pinned <> 0;
