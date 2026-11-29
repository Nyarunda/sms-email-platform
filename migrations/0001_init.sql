-- ============================================================================
-- DATABASE SCHEMA
-- This file creates all the tables. It runs automatically the first time the
-- app starts (see `sqlx::migrate!` in main.rs). Never edit it after it has run
-- in production — add a new file like 0002_something.sql instead.
-- ============================================================================

-- ---------------------------------------------------------------------------
-- CLIENTS: the businesses that buy SMS/email credits from us.
-- Each client has its own balance ("wallet") for SMS and for email.
-- ---------------------------------------------------------------------------
CREATE TABLE clients (
    id                 UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name               TEXT NOT NULL,
    contact_email      TEXT NOT NULL,          -- where we send low-balance alerts
    sender_id          TEXT,                   -- name shown on SMS, e.g. "MYSHOP"
    -- We store a HASH of the API key, never the key itself.
    -- If the database leaks, attackers still can't use the keys.
    api_key_hash       TEXT NOT NULL UNIQUE,
    is_active          BOOLEAN NOT NULL DEFAULT TRUE,

    -- Balances. 1 credit = 1 SMS segment or 1 email.
    -- CHECK (>= 0) means the DATABASE itself refuses to go negative,
    -- even if our code has a bug.
    sms_credits        BIGINT NOT NULL DEFAULT 0 CHECK (sms_credits >= 0),
    email_credits      BIGINT NOT NULL DEFAULT 0 CHECK (email_credits >= 0),

    -- Low-balance alert settings.
    --   "warning"  = almost low  (e.g. 500 credits left)
    --   "critical" = low         (e.g. 100 credits left)
    sms_warning_at     BIGINT NOT NULL DEFAULT 500,
    sms_critical_at    BIGINT NOT NULL DEFAULT 100,
    email_warning_at   BIGINT NOT NULL DEFAULT 500,
    email_critical_at  BIGINT NOT NULL DEFAULT 100,

    -- Which alert we last sent, so we don't spam the client every minute.
    sms_alert_level    TEXT NOT NULL DEFAULT 'none'
                       CHECK (sms_alert_level IN ('none', 'warning', 'critical')),
    email_alert_level  TEXT NOT NULL DEFAULT 'none'
                       CHECK (email_alert_level IN ('none', 'warning', 'critical')),

    created_at         TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- ---------------------------------------------------------------------------
-- CREDIT_TRANSACTIONS: every change to a balance, forever.
-- This is like a bank statement. If a client asks "where did my credits go?"
-- the answer is in here. We never UPDATE or DELETE rows in this table.
-- ---------------------------------------------------------------------------
CREATE TABLE credit_transactions (
    id                 BIGSERIAL PRIMARY KEY,
    client_id          UUID NOT NULL REFERENCES clients(id),
    channel            TEXT NOT NULL CHECK (channel IN ('sms', 'email')),
    kind               TEXT NOT NULL CHECK (kind IN ('topup', 'debit', 'refund')),
    amount             BIGINT NOT NULL,        -- + for topup/refund, - for debit
    balance_after      BIGINT NOT NULL,        -- balance right after this change
    reference          TEXT,                   -- payment ref, or batch id
    amount_paid_cents  BIGINT,                 -- money received (top-ups only)
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX credit_transactions_client_idx ON credit_transactions (client_id, created_at DESC);
-- The same payment can never be recorded twice (protects against double top-ups).
CREATE UNIQUE INDEX credit_transactions_topup_ref_idx
    ON credit_transactions (reference) WHERE kind = 'topup';

-- ---------------------------------------------------------------------------
-- BATCHES: one "send" request from a client. A batch can have 1 recipient
-- or 10,000. The message text is stored once here, not copied per recipient.
-- ---------------------------------------------------------------------------
CREATE TABLE batches (
    id                 UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id          UUID NOT NULL REFERENCES clients(id),
    channel            TEXT NOT NULL CHECK (channel IN ('sms', 'email')),
    sender_id          TEXT,
    subject            TEXT,                   -- emails only
    body               TEXT NOT NULL,
    total_messages     INT NOT NULL,
    credits_charged    BIGINT NOT NULL,
    -- Optional key the client sends so that retrying the same request
    -- (e.g. after a network timeout) does NOT send everything twice.
    idempotency_key    TEXT,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (client_id, idempotency_key)
);

-- ---------------------------------------------------------------------------
-- MESSAGES: one row per recipient. This table is also our JOB QUEUE.
-- Background workers pick rows with status 'queued' and send them.
--
-- Status life cycle:
--   queued  -> sending -> sent
--                      -> queued   (temporary failure, will retry later)
--                      -> failed   (gave up; credits refunded)
-- ---------------------------------------------------------------------------
CREATE TABLE messages (
    id                   BIGSERIAL PRIMARY KEY,
    batch_id             UUID NOT NULL REFERENCES batches(id),
    client_id            UUID NOT NULL REFERENCES clients(id),
    channel              TEXT NOT NULL CHECK (channel IN ('sms', 'email')),
    recipient            TEXT NOT NULL,        -- phone number or email address
    credits              BIGINT NOT NULL,      -- what this one message cost
    status               TEXT NOT NULL DEFAULT 'queued'
                         CHECK (status IN ('queued', 'sending', 'sent', 'failed')),
    attempts             INT NOT NULL DEFAULT 0,
    -- When a worker may next pick this message up.
    -- While status = 'sending', this doubles as a "lease": if the worker
    -- crashes, the time passes and another worker takes over the message.
    next_attempt_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    provider_message_id  TEXT,
    last_error           TEXT,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    sent_at              TIMESTAMPTZ
);
-- Makes "find the next messages to send" fast even with millions of rows.
CREATE INDEX messages_ready_idx
    ON messages (channel, next_attempt_at)
    WHERE status IN ('queued', 'sending');
CREATE INDEX messages_batch_idx ON messages (batch_id);

-- ---------------------------------------------------------------------------
-- NOTIFICATIONS: alerts shown to the client (e.g. in their dashboard).
-- They are also emailed to the client's contact_email.
-- ---------------------------------------------------------------------------
CREATE TABLE notifications (
    id                 BIGSERIAL PRIMARY KEY,
    client_id          UUID NOT NULL REFERENCES clients(id),
    kind               TEXT NOT NULL,          -- e.g. 'low_balance_warning'
    message            TEXT NOT NULL,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX notifications_client_idx ON notifications (client_id, created_at DESC);
