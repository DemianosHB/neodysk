-- Passkeys (WebAuthn) for local accounts (#823). One row per registered authenticator.
-- `credential` is the serialized webauthn-rs credential (public key, signature counter,
-- flags); it holds no secret, only what is needed to check a signature. Removing a row
-- bumps `accounts.totp_epoch`, which ends the account's sessions.
CREATE TABLE passkeys (
    -- The credential id, base64url without padding.
    id TEXT PRIMARY KEY NOT NULL,
    username TEXT NOT NULL,
    label TEXT NOT NULL,
    credential TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    last_used_at BIGINT
);
CREATE INDEX passkeys_username ON passkeys (username);
