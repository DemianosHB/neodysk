-- #828: addresses blocked after repeated failed sign-ins. `address` is the client address;
-- IPv6 clients are blocked per /64 and stored as the network address followed by `/64`.
-- `blocked_until` is Unix milliseconds, 0 for a block that lasts until an admin lifts it.
CREATE TABLE ip_blocks (
    address TEXT PRIMARY KEY NOT NULL,
    reason TEXT NOT NULL,
    failed_count BIGINT NOT NULL,
    blocked_until BIGINT NOT NULL,
    created_at BIGINT NOT NULL
);
