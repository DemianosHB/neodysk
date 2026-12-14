-- Scoped, revocable tokens for the NNTP listener (#570). Only the SHA-256 of a token is
-- stored, never the token itself; the raw token is shown once, when it is created.
CREATE TABLE nntp_tokens (
    id BLOB PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    -- Lowercase hex SHA-256 of the raw token.
    token_hash TEXT NOT NULL UNIQUE,
    enabled BOOLEAN NOT NULL,
    -- Most downstream connections the token may hold at once; 0 is no limit of its own.
    max_connections INTEGER NOT NULL DEFAULT 0,
    created_at BIGINT NOT NULL,
    -- Unix milliseconds; a revoked token never authenticates again.
    revoked_at BIGINT,
    last_used_at BIGINT
);
