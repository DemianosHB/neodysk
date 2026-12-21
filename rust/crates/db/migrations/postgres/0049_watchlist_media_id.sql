-- #908: the Overseerr/Jellyseerr media id a request item belongs to, and the status the
-- watchlist last reported back for it ('' = none yet, else 'processing').
ALTER TABLE watchlist_items ADD COLUMN media_id BIGINT NOT NULL DEFAULT 0;
ALTER TABLE watchlist_items ADD COLUMN reported TEXT NOT NULL DEFAULT '';
