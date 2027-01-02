-- Limits per access link (#1383); 0 or NULL means no limit.
ALTER TABLE addon_tokens ADD COLUMN max_streams BIGINT NOT NULL DEFAULT 0;
ALTER TABLE addon_tokens ADD COLUMN max_bytes_per_sec BIGINT NOT NULL DEFAULT 0;
ALTER TABLE addon_tokens ADD COLUMN monthly_bytes BIGINT NOT NULL DEFAULT 0;
-- Unix milliseconds the link ends.
ALTER TABLE addon_tokens ADD COLUMN expires_at BIGINT;

-- Bytes sent to players per link and calendar month (year * 100 + month).
CREATE TABLE addon_usage (
    token_id UUID NOT NULL,
    month BIGINT NOT NULL,
    bytes BIGINT NOT NULL,
    PRIMARY KEY (token_id, month)
);
