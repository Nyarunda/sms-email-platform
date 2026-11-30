-- SMPP: companies' software connects over SMPP 3.4 instead of HTTP.

CREATE TABLE smpp_accounts (
    id                     UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id              UUID NOT NULL REFERENCES clients(id),
    -- The SMPP "system_id" (login name).
    system_id              TEXT NOT NULL UNIQUE CHECK (system_id ~ '^[A-Za-z0-9_]{3,15}$'),
    -- argon2 hash; SMPP 3.4 passwords are at most 8 characters, so binds are
    -- rate-limited per address and an address allowlist is recommended.
    password_hash          TEXT NOT NULL,
    -- Empty = any address may bind.
    allowed_ips            TEXT[] NOT NULL DEFAULT '{}',
    max_binds              INTEGER NOT NULL DEFAULT 4 CHECK (max_binds BETWEEN 1 AND 20),
    throughput_per_second  INTEGER NOT NULL DEFAULT 50 CHECK (throughput_per_second BETWEEN 1 AND 1000),
    is_active              BOOLEAN NOT NULL DEFAULT TRUE,
    created_by_user        UUID REFERENCES client_users(id),
    created_at             TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_bind_at           TIMESTAMPTZ
);
CREATE INDEX smpp_accounts_client_idx ON smpp_accounts (client_id);

-- Messages submitted over SMPP that asked for a delivery receipt: which
-- account to send it to, and whether it has gone (and been acknowledged).
ALTER TABLE messages
    ADD COLUMN smpp_account_id UUID REFERENCES smpp_accounts(id),
    ADD COLUMN smpp_dlr_attempted_at TIMESTAMPTZ,
    ADD COLUMN smpp_dlr_sent_at TIMESTAMPTZ;
CREATE INDEX messages_smpp_dlr_pending ON messages (smpp_account_id, id)
    WHERE smpp_account_id IS NOT NULL AND smpp_dlr_sent_at IS NULL;
