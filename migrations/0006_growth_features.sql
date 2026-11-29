-- ============================================================================
-- 0006: features that make the platform easier to use and to sell
--
--   * Stats and reports          -> indexes for per-company date ranges
--   * Message actions            -> 'cancelled' status
--   * Contacts, groups, templates
--   * Personalised messages      -> per-message text overrides
--   * Scheduled & recurring sends
--   * Delivery reports           -> delivery_status on messages, suppressions
--   * Customer webhooks          -> endpoints + a delivery queue
-- ============================================================================

-- ---------------------------------------------------------------------------
-- Messages: cancelled status, personalisation, delivery reports
-- ---------------------------------------------------------------------------
ALTER TABLE messages DROP CONSTRAINT messages_status_check;
ALTER TABLE messages ADD CONSTRAINT messages_status_check
    CHECK (status IN ('queued', 'sending', 'sent', 'failed', 'unknown', 'cancelled'));

-- Personalised sends ("Hi {{name}}") store each recipient's own text here.
-- NULL = use the batch's shared text (the normal, cheaper case).
ALTER TABLE messages
    ADD COLUMN body_override       TEXT,
    ADD COLUMN subject_override    TEXT,
    ADD COLUMN body_html_override  TEXT,
    -- What the network/mailbox finally reported. "sent" only means the
    -- provider ACCEPTED the message; this says whether it ARRIVED.
    ADD COLUMN delivery_status     TEXT
        CHECK (delivery_status IN ('delivered', 'undelivered', 'bounced', 'complained')),
    ADD COLUMN delivery_detail     TEXT,
    ADD COLUMN delivered_at        TIMESTAMPTZ;

-- Delivery reports arrive with the provider's id: find the message fast.
CREATE INDEX messages_provider_id_idx ON messages (provider_message_id)
    WHERE provider_message_id IS NOT NULL;
-- Stats, search and CSV export per company and date range.
CREATE INDEX messages_client_created_idx ON messages (client_id, created_at DESC);
-- Platform-wide stats for staff (last 24 h / 7 days).
CREATE INDEX messages_created_idx ON messages (created_at);

-- ---------------------------------------------------------------------------
-- Suppression list: addresses we must NOT send to again.
-- A hard bounce or a spam complaint on Amazon SES hurts the sending
-- reputation of EVERY customer on the platform, so this list is
-- platform-wide, not per company.
-- ---------------------------------------------------------------------------
CREATE TABLE suppressions (
    channel     TEXT NOT NULL CHECK (channel IN ('sms', 'email')),
    recipient   TEXT NOT NULL,          -- normalised phone or lower-case email
    reason      TEXT NOT NULL CHECK (reason IN ('bounce', 'complaint', 'manual')),
    detail      TEXT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (channel, recipient)
);

-- ---------------------------------------------------------------------------
-- Contacts and groups (a company's address book)
-- ---------------------------------------------------------------------------
CREATE TABLE contacts (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id   UUID NOT NULL REFERENCES clients(id),
    name        TEXT NOT NULL DEFAULT '',
    phone       TEXT,                   -- normalised, e.g. +254712345678
    email       TEXT,                   -- lower-case
    -- Extra fields for personalisation, e.g. {"balance": "1,200", "school": "Moi"}
    attributes  JSONB NOT NULL DEFAULT '{}'::jsonb,
    -- The person asked not to be messaged. Group sends skip them, and so do
    -- direct sends from this company to their number/address.
    opted_out   BOOLEAN NOT NULL DEFAULT FALSE,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (phone IS NOT NULL OR email IS NOT NULL)
);
CREATE UNIQUE INDEX contacts_phone_idx ON contacts (client_id, phone) WHERE phone IS NOT NULL;
CREATE UNIQUE INDEX contacts_email_idx ON contacts (client_id, email) WHERE email IS NOT NULL;
CREATE INDEX contacts_client_created_idx ON contacts (client_id, created_at DESC);

CREATE TABLE contact_groups (
    id           UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id    UUID NOT NULL REFERENCES clients(id),
    name         TEXT NOT NULL,
    description  TEXT NOT NULL DEFAULT '',
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX contact_groups_name_idx ON contact_groups (client_id, lower(name));

CREATE TABLE contact_group_members (
    group_id    UUID NOT NULL REFERENCES contact_groups(id) ON DELETE CASCADE,
    contact_id  UUID NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
    added_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (group_id, contact_id)
);
CREATE INDEX contact_group_members_contact_idx ON contact_group_members (contact_id);

-- ---------------------------------------------------------------------------
-- Templates: reusable messages with {{placeholders}}
-- ---------------------------------------------------------------------------
CREATE TABLE templates (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id   UUID NOT NULL REFERENCES clients(id),
    name        TEXT NOT NULL,
    channel     TEXT NOT NULL CHECK (channel IN ('sms', 'email')),
    subject     TEXT,                   -- email only
    body        TEXT NOT NULL,
    body_html   TEXT,                   -- email only, optional
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX templates_name_idx ON templates (client_id, lower(name));

-- ---------------------------------------------------------------------------
-- Scheduled and recurring sends
-- Credits are taken when each run actually sends, never at scheduling time,
-- so cancelling a schedule never needs a refund.
-- ---------------------------------------------------------------------------
CREATE TABLE scheduled_sends (
    id               UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id        UUID NOT NULL REFERENCES clients(id),
    name             TEXT NOT NULL DEFAULT '',
    channel          TEXT NOT NULL CHECK (channel IN ('sms', 'email')),
    -- The validated send request (recipients, groups, template or text).
    -- Groups are re-read at every run, so new members are included.
    spec             JSONB NOT NULL,
    repeat           TEXT NOT NULL DEFAULT 'none' CHECK (repeat IN ('none', 'daily', 'weekly')),
    next_run_at      TIMESTAMPTZ NOT NULL,
    status           TEXT NOT NULL DEFAULT 'active'
                     CHECK (status IN ('active', 'paused', 'cancelled', 'completed', 'failed')),
    -- Who scheduled it. If that user is deactivated or that key revoked,
    -- the schedule pauses instead of sending on their behalf.
    created_by_user  UUID REFERENCES client_users(id),
    created_by_key   UUID REFERENCES api_keys(id),
    run_count        INT NOT NULL DEFAULT 0,
    last_run_at      TIMESTAMPTZ,
    last_batch_id    UUID REFERENCES batches(id),
    last_error       TEXT,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX scheduled_sends_due_idx ON scheduled_sends (next_run_at) WHERE status = 'active';
CREATE INDEX scheduled_sends_client_idx ON scheduled_sends (client_id, created_at DESC);

-- ---------------------------------------------------------------------------
-- Customer webhooks: we POST message events to the company's own system.
-- ---------------------------------------------------------------------------
CREATE TABLE webhook_endpoints (
    id                UUID PRIMARY KEY,
    client_id         UUID NOT NULL REFERENCES clients(id),
    url               TEXT NOT NULL,
    -- The signing secret, ENCRYPTED with SECRETS_ENCRYPTION_KEY (we need it
    -- back to sign each delivery, so it can't be hashed like a password).
    secret_encrypted  TEXT NOT NULL,
    events            TEXT[] NOT NULL,
    is_active         BOOLEAN NOT NULL DEFAULT TRUE,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX webhook_endpoints_client_idx ON webhook_endpoints (client_id) WHERE is_active;

CREATE TABLE webhook_deliveries (
    id               BIGSERIAL PRIMARY KEY,
    endpoint_id      UUID NOT NULL REFERENCES webhook_endpoints(id) ON DELETE CASCADE,
    client_id        UUID NOT NULL REFERENCES clients(id),
    event            TEXT NOT NULL,
    payload          JSONB NOT NULL,
    status           TEXT NOT NULL DEFAULT 'pending'
                     CHECK (status IN ('pending', 'delivered', 'failed')),
    attempts         INT NOT NULL DEFAULT 0,
    next_attempt_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_status_code INT,
    last_error       TEXT,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    delivered_at     TIMESTAMPTZ
);
CREATE INDEX webhook_deliveries_due_idx ON webhook_deliveries (next_attempt_at) WHERE status = 'pending';
CREATE INDEX webhook_deliveries_endpoint_idx ON webhook_deliveries (endpoint_id, created_at DESC);
CREATE INDEX webhook_deliveries_retention_idx ON webhook_deliveries (created_at) WHERE status <> 'pending';
