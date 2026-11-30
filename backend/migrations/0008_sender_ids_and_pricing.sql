-- ============================================================================
-- 0008: sender ID management and volume pricing
--
-- SENDER IDs. In Kenya an SMS can show a brand name ("STEMIC") instead of a
-- number only after each mobile network approves it, and approvals expire.
-- Companies apply here with their documents; staff record each network's
-- decision; the platform only lets a company send from names that are
-- approved and not expired.
--
-- PRICING. Instead of one price per credit for everyone:
--   * price tiers: buy more at once, pay less per credit;
--   * a negotiated price per company, which beats the tiers.
-- ============================================================================

CREATE TABLE sender_ids (
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id       UUID NOT NULL REFERENCES clients(id),
    -- What the phone shows: 3-11 letters or digits (operator rule).
    name            TEXT NOT NULL CHECK (name ~ '^[A-Za-z0-9]{3,11}$'),
    -- Networks treat these differently: promotional names may not be used
    -- for OTPs, and some networks block promotional traffic at night.
    purpose         TEXT NOT NULL CHECK (purpose IN ('transactional', 'promotional')),
    -- draft -> submitted -> active (at least one network approved)
    --                    -> rejected (every network said no)
    -- active -> expired (every approval ran out); any -> withdrawn
    status          TEXT NOT NULL DEFAULT 'draft'
                    CHECK (status IN ('draft', 'submitted', 'active', 'rejected', 'expired', 'withdrawn')),
    -- A message the company will send with it: networks ask for one.
    sample_message  TEXT NOT NULL CHECK (length(sample_message) BETWEEN 1 AND 918),
    -- Staff's note to the company, e.g. why an application was rejected.
    staff_note      TEXT,
    -- The name used when a send doesn't choose one. At most one per company.
    is_default      BOOLEAN NOT NULL DEFAULT FALSE,
    created_by      UUID REFERENCES client_users(id),
    submitted_at    TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
-- A company can't apply for the same name twice (unless withdrawn).
CREATE UNIQUE INDEX sender_ids_client_name_idx ON sender_ids (client_id, upper(name))
    WHERE status <> 'withdrawn';
CREATE UNIQUE INDEX sender_ids_one_default_idx ON sender_ids (client_id) WHERE is_default;
CREATE INDEX sender_ids_queue_idx ON sender_ids (status, submitted_at);

-- One row per network the company applied to.
CREATE TABLE sender_id_networks (
    sender_id           UUID NOT NULL REFERENCES sender_ids(id) ON DELETE CASCADE,
    network             TEXT NOT NULL CHECK (network IN ('safaricom', 'airtel', 'telkom', 'equitel')),
    status              TEXT NOT NULL DEFAULT 'pending'
                        CHECK (status IN ('pending', 'approved', 'rejected', 'expired')),
    -- The network's or aggregator's reference for the approval.
    reference           TEXT,
    decided_by          UUID REFERENCES staff_users(id),
    decided_at          TIMESTAMPTZ,
    expires_at          TIMESTAMPTZ,
    -- When the company was reminded that this approval expires soon.
    expiry_reminded_at  TIMESTAMPTZ,
    PRIMARY KEY (sender_id, network)
);
CREATE INDEX sender_id_networks_expiry_idx ON sender_id_networks (expires_at)
    WHERE status = 'approved' AND expires_at IS NOT NULL;

-- Supporting documents (certificate of incorporation, authorisation letter...).
-- Small files, kept in the database so backups include them.
CREATE TABLE sender_id_documents (
    id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    sender_id     UUID NOT NULL REFERENCES sender_ids(id) ON DELETE CASCADE,
    kind          TEXT NOT NULL CHECK (kind IN (
                      'certificate_of_incorporation', 'authorisation_letter',
                      'kra_pin', 'id_document', 'other')),
    filename      TEXT NOT NULL CHECK (length(filename) BETWEEN 1 AND 200),
    content_type  TEXT NOT NULL CHECK (content_type IN ('application/pdf', 'image/png', 'image/jpeg')),
    size_bytes    INTEGER NOT NULL CHECK (size_bytes > 0),
    sha256        TEXT NOT NULL,
    content       BYTEA NOT NULL,
    uploaded_by   UUID REFERENCES client_users(id),
    uploaded_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX sender_id_documents_sender_idx ON sender_id_documents (sender_id);

-- Companies whose sender name staff had already set keep it, as an active,
-- default sender ID. (Their network approvals weren't recorded before, so
-- staff should add them; until then the name keeps working as it did.)
INSERT INTO sender_ids (client_id, name, purpose, status, sample_message, is_default, submitted_at)
SELECT id, sender_id, 'transactional', 'active', '(set by staff before sender ID management)', TRUE, now()
FROM clients
WHERE sender_id ~ '^[A-Za-z0-9]{3,11}$';

-- ---------------------------------------------------------------------------
-- Pricing
-- ---------------------------------------------------------------------------

-- "From min_credits upward, each credit costs price_cents." The highest tier
-- whose min_credits fits the purchase applies. No tiers = the default price
-- from SMS_PRICE_CENTS / EMAIL_PRICE_CENTS.
CREATE TABLE price_tiers (
    channel       TEXT NOT NULL CHECK (channel IN ('sms', 'email')),
    min_credits   BIGINT NOT NULL CHECK (min_credits >= 1),
    price_cents   INTEGER NOT NULL CHECK (price_cents BETWEEN 1 AND 100000),
    PRIMARY KEY (channel, min_credits)
);

-- A negotiated price for one company (cents per credit). NULL = tiers apply.
ALTER TABLE clients
    ADD COLUMN sms_price_cents   INTEGER CHECK (sms_price_cents BETWEEN 1 AND 100000),
    ADD COLUMN email_price_cents INTEGER CHECK (email_price_cents BETWEEN 1 AND 100000);
