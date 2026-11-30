-- v1-fork #63: persist the search hit tracker and the play-token / NZB resolution cache
-- so they survive a restart (v1 `IndexerApiHits` and `NzbResolutionGroups`).
-- Timestamps are unix milliseconds; `hit_type` 0 = search, 1 = download.
CREATE TABLE IF NOT EXISTS indexer_api_hits (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    indexer_name TEXT NOT NULL,
    hit_type SMALLINT NOT NULL,
    accessed_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_indexer_api_hits_lookup
    ON indexer_api_hits (indexer_name, hit_type, accessed_at);

-- One row per registered candidate group; `candidates_json`/`tokens_json` hold the
-- serialized candidate list and its one token per candidate. Group id is a UUIDv4 BLOB.
CREATE TABLE IF NOT EXISTS nzb_resolution_groups (
    id BLOB PRIMARY KEY NOT NULL,
    type TEXT NOT NULL,
    profile_token TEXT NOT NULL,
    search_id TEXT NOT NULL,
    candidates_json TEXT NOT NULL,
    tokens_json TEXT NOT NULL,
    created_at BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_nzb_resolution_groups_created ON nzb_resolution_groups (created_at);
