-- Case-insensitive folder-name lookup: an expression index on the ASCII-folded name,
-- matching the `lower()` the queries use (ASCII-only on both backends; the PostgreSQL
-- migration pins the C collation). Lets the queue probe its candidate names instead of
-- reading every sibling of a category folder.
CREATE INDEX items_parent_folded ON items (parent_id, lower(name));
-- Health repair marker: the Arr whose blocklist request is in flight and the newest grab
-- id read before it, so a restart does not blocklist the same release again.
ALTER TABLE items ADD COLUMN search_arr BLOB;
ALTER TABLE items ADD COLUMN search_since BIGINT;
