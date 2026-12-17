-- #830: the devices an account has signed in from, so a sign-in from a new address or
-- browser can raise an alert. `id` is the SHA-256 of username, address and User-Agent hash,
-- so one device is one row. `ip` is the client address (an IPv6 client counts per /64,
-- written `<network>/64`); `ua_hash` is a SHA-256 of the User-Agent, never the text itself.
-- Both times are Unix milliseconds. A few rows are kept per account.
CREATE TABLE login_devices (
    id TEXT PRIMARY KEY NOT NULL,
    username TEXT NOT NULL,
    ip TEXT NOT NULL,
    ua_hash TEXT NOT NULL,
    first_seen BIGINT NOT NULL,
    last_seen BIGINT NOT NULL
);
CREATE INDEX login_devices_username ON login_devices (username, last_seen);
