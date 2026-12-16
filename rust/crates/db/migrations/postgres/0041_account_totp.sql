-- Two-factor sign-in (TOTP, RFC 6238) for local accounts (#795). The secret is stored
-- readable, like the other secrets neodysk has to use; `totp_enabled` stays false while
-- the account is only enrolling. `totp_last_step` is the last 30-second step a code was
-- accepted for, so a code cannot be used twice. `totp_recovery` holds the SHA-256 hex of
-- each unused recovery code, comma separated. `totp_epoch` counts every time two-factor was
-- turned on or removed and is part of the session signature, so a session from before
-- an enrollment stays dead after a reset.
ALTER TABLE accounts ADD COLUMN totp_secret TEXT;
ALTER TABLE accounts ADD COLUMN totp_enabled BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE accounts ADD COLUMN totp_last_step BIGINT NOT NULL DEFAULT 0;
ALTER TABLE accounts ADD COLUMN totp_recovery TEXT NOT NULL DEFAULT '';
ALTER TABLE accounts ADD COLUMN totp_epoch BIGINT NOT NULL DEFAULT 0;
