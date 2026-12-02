-- Last delivery attempt per configured notification webhook, shown in the UI.
-- Timestamps are unix milliseconds; `ok` is 0/1.
CREATE TABLE IF NOT EXISTS notification_deliveries (
    webhook_id TEXT PRIMARY KEY NOT NULL,
    ok INTEGER NOT NULL,
    at_ms BIGINT NOT NULL,
    error TEXT
);
