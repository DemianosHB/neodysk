-- Account roles: 0 = admin (the single kind = 0 login), 1 = read-only. Existing accounts
-- keep the default and stay admin; read-only sign-in accounts are stored with kind = 1.
ALTER TABLE accounts ADD COLUMN role SMALLINT NOT NULL DEFAULT 0;
