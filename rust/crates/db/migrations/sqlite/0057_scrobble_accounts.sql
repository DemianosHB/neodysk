-- The account the playback through one access token is reported to (#1381), one per token
-- and service. The tokens are the service's OAuth pair; revoking the access token removes
-- the row.
CREATE TABLE scrobble_accounts (
    token_id BLOB NOT NULL,
    service TEXT NOT NULL,
    access_token TEXT NOT NULL,
    refresh_token TEXT NOT NULL,
    -- Unix milliseconds the access token ends.
    expires_at BIGINT NOT NULL,
    enabled BOOLEAN NOT NULL,
    -- The service refused the login; it has to be connected again.
    disconnected BOOLEAN NOT NULL,
    -- When this login was made; a report queued for an earlier one is dropped.
    connected_at BIGINT NOT NULL,
    updated_at BIGINT NOT NULL,
    PRIMARY KEY (token_id, service)
);
