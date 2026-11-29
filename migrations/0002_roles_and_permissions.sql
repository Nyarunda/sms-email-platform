-- ============================================================================
-- 0002: People, roles, sessions, scoped API keys and an audit log.
-- (A new file, not an edit to 0001 — migrations that already ran are never changed.)
-- ============================================================================

-- ---------------------------------------------------------------------------
-- PLATFORM STAFF: owner, sub-admins, account managers.
-- ---------------------------------------------------------------------------
CREATE TABLE staff_users (
    id             UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    email          TEXT NOT NULL,
    name           TEXT NOT NULL,
    password_hash  TEXT NOT NULL,              -- Argon2id, never the password itself
    role           TEXT NOT NULL CHECK (role IN ('owner', 'sub_admin', 'account_manager')),
    is_active      BOOLEAN NOT NULL DEFAULT TRUE,
    created_by     UUID REFERENCES staff_users(id),
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);
-- Emails are unique regardless of upper/lower case.
CREATE UNIQUE INDEX staff_users_email_idx ON staff_users (lower(email));

-- Login sessions for staff. We store a HASH of the session token.
CREATE TABLE staff_sessions (
    token_hash  TEXT PRIMARY KEY,
    staff_id    UUID NOT NULL REFERENCES staff_users(id) ON DELETE CASCADE,
    expires_at  TIMESTAMPTZ NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX staff_sessions_staff_idx ON staff_sessions (staff_id);

-- Which companies each account manager looks after.
CREATE TABLE account_manager_clients (
    staff_id    UUID NOT NULL REFERENCES staff_users(id) ON DELETE CASCADE,
    client_id   UUID NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (staff_id, client_id)
);
CREATE INDEX account_manager_clients_client_idx ON account_manager_clients (client_id);

-- ---------------------------------------------------------------------------
-- COMPANY USERS: people who log in to manage their company's account.
-- ---------------------------------------------------------------------------
CREATE TABLE client_users (
    id             UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id      UUID NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    email          TEXT NOT NULL,
    name           TEXT NOT NULL,
    password_hash  TEXT NOT NULL,
    role           TEXT NOT NULL
                   CHECK (role IN ('owner', 'admin', 'developer', 'billing', 'sender', 'viewer')),
    is_active      BOOLEAN NOT NULL DEFAULT TRUE,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now()
);
-- One login per email across the whole platform (keeps login simple and unambiguous).
CREATE UNIQUE INDEX client_users_email_idx ON client_users (lower(email));
CREATE INDEX client_users_client_idx ON client_users (client_id);

CREATE TABLE user_sessions (
    token_hash  TEXT PRIMARY KEY,
    user_id     UUID NOT NULL REFERENCES client_users(id) ON DELETE CASCADE,
    expires_at  TIMESTAMPTZ NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX user_sessions_user_idx ON user_sessions (user_id);

-- ---------------------------------------------------------------------------
-- API KEYS: a company can have many, each with its own scopes, and revoke any.
-- ---------------------------------------------------------------------------
CREATE TABLE api_keys (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id   UUID NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,                 -- e.g. "Website checkout"
    key_hash    TEXT NOT NULL UNIQUE,
    key_prefix  TEXT NOT NULL,                 -- first characters, shown to help users tell keys apart
    scopes      TEXT[] NOT NULL,               -- e.g. {'sms:send','batches:read'}
    created_by  UUID REFERENCES client_users(id) ON DELETE SET NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    revoked_at  TIMESTAMPTZ                    -- NULL = active
);
CREATE INDEX api_keys_client_idx ON api_keys (client_id);

-- Move each company's existing single key into the new table, with the scopes
-- it effectively had before. Then remove the old column.
INSERT INTO api_keys (client_id, name, key_hash, key_prefix, scopes)
SELECT id, 'Default key', api_key_hash, 'sk_…',
       ARRAY['account:read', 'transactions:read', 'notifications:read',
             'sms:send', 'email:send', 'batches:read']
FROM clients;

ALTER TABLE clients DROP COLUMN api_key_hash;

-- ---------------------------------------------------------------------------
-- AUDIT LOG: who did what, when. Append-only — the app never updates or deletes it.
-- Answers questions like "who suspended this account?" or "who added these credits?"
-- ---------------------------------------------------------------------------
CREATE TABLE audit_log (
    id          BIGSERIAL PRIMARY KEY,
    actor_type  TEXT NOT NULL CHECK (actor_type IN ('staff', 'client_user', 'api_key', 'system')),
    actor_id    UUID,
    client_id   UUID REFERENCES clients(id) ON DELETE SET NULL,
    action      TEXT NOT NULL,                 -- e.g. 'client.suspend', 'topup.create'
    details     JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX audit_log_created_idx ON audit_log (created_at DESC);
CREATE INDEX audit_log_client_idx ON audit_log (client_id, created_at DESC);
