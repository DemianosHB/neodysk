-- #800: watchlist sync. One row per list item a source has shown (or that an earlier run
-- handled), so an item is handled once. `state` is pending, ready, queued, not_found,
-- gave_up or error. Titles and ids only; no secrets.
CREATE TABLE watchlist_items (
    source_id TEXT NOT NULL,
    item_key TEXT NOT NULL,
    title TEXT NOT NULL,
    media_type TEXT NOT NULL,
    state TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT '',
    attempts INTEGER NOT NULL DEFAULT 0,
    -- Unix milliseconds.
    first_seen BIGINT NOT NULL,
    last_seen BIGINT NOT NULL,
    last_attempt BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (source_id, item_key)
);

-- What a source remembers between runs: when its first complete run ended (so the titles
-- already on a new list can be told from later additions) and the OAuth pair a connected
-- source (Trakt) holds. The server refreshes the pair in the background, so it lives here
-- and not in the settings document.
CREATE TABLE watchlist_sources (
    source_id TEXT PRIMARY KEY NOT NULL,
    -- Unix milliseconds of the first complete run; 0 until there was one.
    synced_at BIGINT NOT NULL DEFAULT 0,
    access_token TEXT NOT NULL DEFAULT '',
    refresh_token TEXT NOT NULL DEFAULT '',
    -- Unix milliseconds the access token ends.
    expires_at BIGINT NOT NULL DEFAULT 0,
    updated_at BIGINT NOT NULL DEFAULT 0
);
