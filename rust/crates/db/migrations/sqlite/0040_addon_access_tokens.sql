-- Per-person access tokens for the Stremio/Nuvio addon and the Newznab adapter (#794). A
-- token stands for one search profile and one person, so it can be revoked alone. Only a
-- keyed hash is stored, never the token; the raw token is shown once, when it is created.
CREATE TABLE addon_tokens (
    id BLOB PRIMARY KEY NOT NULL,
    label TEXT NOT NULL,
    -- The `token` of the search profile this access token searches with.
    profile_token TEXT NOT NULL,
    -- Lowercase hex SHA-256 of the raw token.
    token_hash TEXT NOT NULL UNIQUE,
    created_at BIGINT NOT NULL,
    last_used_at BIGINT,
    -- Unix milliseconds; a revoked token answers like an unknown one.
    revoked_at BIGINT
);
-- Who a watchdog attempt was for: the label of the access token the click came in on.
ALTER TABLE watchdog_entries ADD COLUMN client_label TEXT;
