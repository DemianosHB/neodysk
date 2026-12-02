-- Last delivery attempt per configured notification webhook, shown in the UI.
-- Timestamps are unix milliseconds.
CREATE TABLE IF NOT EXISTS notification_deliveries (
    webhook_id TEXT PRIMARY KEY NOT NULL,
    ok BOOLEAN NOT NULL,
    at_ms BIGINT NOT NULL,
    error TEXT
);
