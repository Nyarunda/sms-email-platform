-- ============================================================================
-- 0009: more ways to pay
--
--   * M-PESA PAYBILL: a customer pays our Paybill number from their phone's
--     M-Pesa menu, typing their company's ACCOUNT NUMBER (e.g. ST10001 for SMS
--     credits, ST10001E for email credits). Safaricom tells us; we add credits.
--   * CARD AND BANK through a payment provider (PesaPal): the customer is sent
--     to the provider's secure page; we never see card numbers.
--
-- Payment providers are provider accounts (0007) with channel 'payments', so
-- staff set them up in the admin like SMS and email providers.
-- ============================================================================

-- Every company gets a short, unique account number for Paybill payments.
CREATE SEQUENCE client_account_number_seq START 10001;
ALTER TABLE clients
    ADD COLUMN account_number TEXT NOT NULL UNIQUE
        DEFAULT ('ST' || nextval('client_account_number_seq'));

-- Provider accounts can now be payment providers.
ALTER TABLE provider_accounts DROP CONSTRAINT provider_accounts_channel_check;
ALTER TABLE provider_accounts ADD CONSTRAINT provider_accounts_channel_check
    CHECK (channel IN ('sms', 'email', 'payments'));
ALTER TABLE provider_accounts DROP CONSTRAINT provider_accounts_kind_check;
ALTER TABLE provider_accounts ADD CONSTRAINT provider_accounts_kind_check
    CHECK (kind IN ('africastalking', 'ses', 'http', 'pesapal',
                    'console', 'fail-temporary', 'fail-permanent'));

-- ---------------------------------------------------------------------------
-- Paybill (M-Pesa C2B) payments, one row per M-Pesa transaction
-- ---------------------------------------------------------------------------
CREATE TABLE paybill_payments (
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    -- M-Pesa's transaction id ("receipt"), e.g. RKTQDM7W6S. UNIQUE: a
    -- confirmation Safaricom sends twice is credited once.
    trans_id            TEXT NOT NULL UNIQUE,
    trans_time          TEXT,
    amount_kes          BIGINT NOT NULL CHECK (amount_kes > 0),
    -- What the customer typed as the account number.
    bill_ref            TEXT NOT NULL,
    short_code          TEXT,
    -- Safaricom may send the payer's number masked or hashed.
    msisdn              TEXT,
    payer_name          TEXT,
    -- credited:  matched to a company and credits added
    -- unmatched: unknown account number (or too large): staff decide
    -- returned:  staff refunded the money outside the system
    status              TEXT NOT NULL CHECK (status IN ('credited', 'unmatched', 'returned')),
    client_id           UUID REFERENCES clients(id),
    channel             TEXT CHECK (channel IN ('sms', 'email')),
    credits             BIGINT,
    price_cents         INTEGER,
    -- Two-person rule for matching an unmatched payment by hand.
    proposed_by         UUID REFERENCES staff_users(id),
    proposed_client_id  UUID REFERENCES clients(id),
    proposed_channel    TEXT CHECK (proposed_channel IN ('sms', 'email')),
    proposed_note       TEXT,
    resolved_by         UUID REFERENCES staff_users(id),
    resolution_note     TEXT,
    received_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    credited_at         TIMESTAMPTZ
);
CREATE INDEX paybill_payments_client_idx ON paybill_payments (client_id, received_at DESC);
CREATE INDEX paybill_payments_unmatched_idx ON paybill_payments (received_at) WHERE status = 'unmatched';

-- ---------------------------------------------------------------------------
-- Card / bank payments through a payment provider
-- ---------------------------------------------------------------------------
CREATE TABLE card_payments (
    id                   UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id            UUID NOT NULL REFERENCES clients(id),
    initiated_by         UUID REFERENCES client_users(id),
    -- The provider account the order was placed with; its answer is the
    -- only one that counts for this payment.
    provider_account_id  UUID NOT NULL REFERENCES provider_accounts(id),
    channel              TEXT NOT NULL CHECK (channel IN ('sms', 'email')),
    credits              BIGINT NOT NULL CHECK (credits > 0),
    amount_kes           BIGINT NOT NULL CHECK (amount_kes > 0),
    -- The provider's id for the order (PesaPal: OrderTrackingId).
    order_tracking_id    TEXT UNIQUE,
    redirect_url         TEXT,
    -- pending -> succeeded | failed | expired (never paid)
    --         -> needs_review (paid, but the amount doesn't match)
    -- succeeded -> reversed (the provider reversed it later; staff follow up)
    status               TEXT NOT NULL DEFAULT 'pending'
                         CHECK (status IN ('pending', 'succeeded', 'failed', 'expired',
                                           'needs_review', 'reversed')),
    payment_method       TEXT,
    confirmation_code    TEXT,
    result_desc          TEXT,
    idempotency_key      TEXT,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    completed_at         TIMESTAMPTZ,
    UNIQUE (client_id, idempotency_key)
);
CREATE INDEX card_payments_client_idx ON card_payments (client_id, created_at DESC);
CREATE INDEX card_payments_pending_idx ON card_payments (created_at) WHERE status = 'pending';
