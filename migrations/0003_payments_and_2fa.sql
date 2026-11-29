-- ============================================================================
-- 0003: M-Pesa top-ups, staff two-factor login, forced password changes.
-- ============================================================================

-- ---------------------------------------------------------------------------
-- M-PESA PAYMENTS: one row per STK Push ("pay on your phone") attempt.
--
-- Life cycle:  pending -> succeeded   (credits added, exactly once)
--                      -> failed      (cancelled, wrong PIN, timeout, expired)
-- ---------------------------------------------------------------------------
CREATE TABLE mpesa_payments (
    id                   UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id            UUID NOT NULL REFERENCES clients(id),
    initiated_by         UUID REFERENCES client_users(id) ON DELETE SET NULL,
    channel              TEXT NOT NULL CHECK (channel IN ('sms', 'email')),
    credits              BIGINT NOT NULL CHECK (credits > 0),
    amount_kes           BIGINT NOT NULL CHECK (amount_kes > 0),  -- M-Pesa takes whole shillings
    phone                TEXT NOT NULL,                           -- 2547XXXXXXXX
    merchant_request_id  TEXT,
    -- Safaricom's id for this payment. Unique, so one payment can only ever
    -- match one row (and be credited once).
    checkout_request_id  TEXT UNIQUE,
    status               TEXT NOT NULL DEFAULT 'pending'
                         CHECK (status IN ('pending', 'succeeded', 'failed')),
    result_code          TEXT,
    result_desc          TEXT,
    receipt_number       TEXT UNIQUE,                             -- e.g. NLJ7RT61SV
    created_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    completed_at         TIMESTAMPTZ
);
CREATE INDEX mpesa_payments_client_idx ON mpesa_payments (client_id, created_at DESC);
-- Lets the reconciler find unfinished payments quickly.
CREATE INDEX mpesa_payments_pending_idx ON mpesa_payments (created_at) WHERE status = 'pending';

-- ---------------------------------------------------------------------------
-- STAFF TWO-FACTOR LOGIN (TOTP: the 6-digit codes from Google Authenticator,
-- Microsoft Authenticator, 1Password, etc.)
-- ---------------------------------------------------------------------------
ALTER TABLE staff_users
    ADD COLUMN totp_secret          TEXT,                  -- active secret (base32)
    ADD COLUMN totp_pending_secret  TEXT,                  -- during setup, until confirmed
    ADD COLUMN totp_enabled         BOOLEAN NOT NULL DEFAULT FALSE,
    -- The last 30-second time step used. A code is accepted only for a LATER
    -- step, so a code someone overheard can't be replayed.
    ADD COLUMN totp_last_step       BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN must_change_password BOOLEAN NOT NULL DEFAULT FALSE;

-- ---------------------------------------------------------------------------
-- New accounts get a temporary password and must change it before doing
-- anything else.
-- ---------------------------------------------------------------------------
ALTER TABLE client_users
    ADD COLUMN must_change_password BOOLEAN NOT NULL DEFAULT FALSE;
