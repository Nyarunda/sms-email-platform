-- ============================================================================
-- 0013: two-way SMS, keywords and one-time codes
--
-- INBOUND NUMBERS: shortcodes ("22384") and long numbers the platform rents
-- from Africa's Talking. A DEDICATED number belongs to one company: every
-- message to it is theirs. A SHARED shortcode is split by KEYWORD: "ACME
-- yes" to 22384 goes to whoever owns the keyword ACME on 22384.
--
-- KEYWORDS can auto-reply, and can SUBSCRIBE the sender to a contact group
-- (newsletters, alerts, competitions). "STOP" opts the sender out.
--
-- OTPs: one-time codes sent by SMS or email and checked by us, so companies
-- don't have to build and secure that themselves.
-- ============================================================================

CREATE TABLE inbound_numbers (
    number      TEXT PRIMARY KEY,           -- "22384" or "+254711000000"
    kind        TEXT NOT NULL CHECK (kind IN ('shortcode', 'longcode')),
    -- NULL = shared between companies, routed by keyword.
    client_id   UUID REFERENCES clients(id),
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE keywords (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    number              TEXT NOT NULL REFERENCES inbound_numbers(number),
    -- Stored in capitals; matched case-insensitively.
    keyword             TEXT NOT NULL CHECK (keyword ~ '^[A-Z0-9]{2,20}$'),
    client_id           UUID NOT NULL REFERENCES clients(id),
    -- Sent back to the person who texted (charged like any SMS).
    auto_reply          TEXT CHECK (length(auto_reply) BETWEEN 1 AND 459),
    -- Texting the keyword adds the sender to this group.
    subscribe_group_id  UUID REFERENCES contact_groups(id) ON DELETE SET NULL,
    is_active           BOOLEAN NOT NULL DEFAULT TRUE,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (number, keyword)
);
CREATE INDEX keywords_client_idx ON keywords (client_id);

CREATE TABLE inbound_messages (
    id                   BIGSERIAL PRIMARY KEY,
    -- NULL = no company matched (unknown number or keyword).
    client_id            UUID REFERENCES clients(id),
    number               TEXT NOT NULL,     -- what they texted TO
    from_number          TEXT NOT NULL,     -- who texted
    text                 TEXT NOT NULL,
    keyword_id           UUID REFERENCES keywords(id) ON DELETE SET NULL,
    -- received | subscribed | opted_out | unmatched
    action               TEXT NOT NULL CHECK (action IN ('received', 'subscribed', 'opted_out', 'unmatched')),
    -- The provider's id: a repeated delivery is stored once.
    provider_message_id  TEXT UNIQUE,
    -- Needed to reply to premium-rate messages.
    link_id              TEXT,
    received_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX inbound_messages_client_idx ON inbound_messages (client_id, received_at DESC);

CREATE TABLE otps (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id     UUID NOT NULL REFERENCES clients(id),
    channel       TEXT NOT NULL CHECK (channel IN ('sms', 'email')),
    destination   TEXT NOT NULL,
    -- SHA-256 of "<otp id>:<code>": the code itself is never stored.
    code_hash     TEXT NOT NULL,
    attempts      INTEGER NOT NULL DEFAULT 0,
    max_attempts  INTEGER NOT NULL DEFAULT 5,
    expires_at    TIMESTAMPTZ NOT NULL,
    verified_at   TIMESTAMPTZ,
    batch_id      UUID REFERENCES batches(id),
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
-- "At most 5 codes per destination per 15 minutes" is checked with this.
CREATE INDEX otps_rate_idx ON otps (client_id, destination, created_at DESC);
