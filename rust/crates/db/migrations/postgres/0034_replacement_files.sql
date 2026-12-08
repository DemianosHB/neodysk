-- The Arr's library path of the file an attempt replaces, snapshotted from `arr_owners`
-- when the attempt is recorded. An album or book holds several files while repairs are
-- counted per album or book, so its media id cannot tell which track or part a
-- replacement belongs to (#361); this path names the one file.
ALTER TABLE replacement_attempts ADD COLUMN replaced_path TEXT;

-- The library files an Arr import deleted, by the file it imported in their place, so an
-- attempt to replace an album's or book's file links through the exact file it deleted
-- instead of the media it shares with every other file of the album or book.
CREATE TABLE replacement_deleted (
    id UUID PRIMARY KEY NOT NULL,
    successor UUID NOT NULL,
    instance_id UUID NOT NULL,
    path TEXT NOT NULL,
    imported_at BIGINT NOT NULL,
    UNIQUE (successor, instance_id, path)
);
CREATE INDEX replacement_deleted_imported ON replacement_deleted (imported_at);
