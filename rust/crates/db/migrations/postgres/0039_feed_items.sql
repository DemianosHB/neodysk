-- Releases an indexer feed has listed (#580). A row appears when a poll first sees the
-- item and says whether it was queued from the feed list since. Keyed by category and the
-- feed's own guid, so the same release never lists twice across polls.
CREATE TABLE feed_items (
    category TEXT NOT NULL,
    guid TEXT NOT NULL,
    title TEXT NOT NULL,
    -- Unix milliseconds of the first poll that listed the item.
    first_seen BIGINT NOT NULL,
    enqueued BOOLEAN NOT NULL DEFAULT FALSE,
    -- Content hash of the NZB's article set, known once the item was queued.
    article_hash TEXT,
    PRIMARY KEY (category, guid)
);
CREATE INDEX feed_items_article_hash ON feed_items (article_hash) WHERE article_hash IS NOT NULL;
