-- Case-insensitive folder-name lookup: an expression index on the ASCII-folded name,
-- matching the `lower()` the queries use. The C collation pins the fold to ASCII, like
-- SQLite's `lower()`, so both backends match identically.
CREATE INDEX items_parent_folded ON items (parent_id, lower(name COLLATE "C"));
-- Health repair marker: the Arr whose blocklist request is in flight and the newest grab
-- id read before it, so a restart does not blocklist the same release again.
ALTER TABLE items ADD COLUMN search_arr UUID;
ALTER TABLE items ADD COLUMN search_since BIGINT;
