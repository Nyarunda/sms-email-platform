-- ============================================================================
-- 0014: WhatsApp, the third channel
--
-- Businesses may only START a WhatsApp conversation with a TEMPLATE that
-- Meta has approved ("Your order {{1}} has shipped"). Templates have a
-- CATEGORY that sets the price: marketing costs more than utility or
-- authentication. So:
--   * companies submit templates; we register them with Meta and track
--     approval (whatsapp_templates);
--   * a WhatsApp message costs a number of credits set by its category
--     (WHATSAPP_*_CREDITS), like SMS segments;
--   * WhatsApp has its own balance, alerts and prices, like SMS and email,
--     and goes through the same queue, retries, refunds and reports.
-- ============================================================================

ALTER TABLE clients
    ADD COLUMN whatsapp_credits      BIGINT NOT NULL DEFAULT 0,
    -- Postpaid isn't offered for WhatsApp: the limit stays 0.
    ADD COLUMN whatsapp_credit_limit BIGINT NOT NULL DEFAULT 0 CHECK (whatsapp_credit_limit = 0),
    ADD COLUMN whatsapp_warning_at   BIGINT NOT NULL DEFAULT 100,
    ADD COLUMN whatsapp_critical_at  BIGINT NOT NULL DEFAULT 20,
    ADD COLUMN whatsapp_alert_level  TEXT NOT NULL DEFAULT 'none'
                                     CHECK (whatsapp_alert_level IN ('none', 'warning', 'critical')),
    ADD COLUMN whatsapp_price_cents  INTEGER CHECK (whatsapp_price_cents BETWEEN 1 AND 100000),
    ADD CONSTRAINT clients_whatsapp_credits_check CHECK (whatsapp_credits + whatsapp_credit_limit >= 0),
    ADD CONSTRAINT clients_whatsapp_alert_order_check CHECK (whatsapp_critical_at <= whatsapp_warning_at);

-- 'whatsapp' joins 'sms' and 'email' wherever money, messages and prices are kept.
ALTER TABLE credit_transactions DROP CONSTRAINT credit_transactions_channel_check,
    ADD CONSTRAINT credit_transactions_channel_check CHECK (channel IN ('sms', 'email', 'whatsapp'));
ALTER TABLE batches DROP CONSTRAINT batches_channel_check,
    ADD CONSTRAINT batches_channel_check CHECK (channel IN ('sms', 'email', 'whatsapp'));
ALTER TABLE messages DROP CONSTRAINT messages_channel_check,
    ADD CONSTRAINT messages_channel_check CHECK (channel IN ('sms', 'email', 'whatsapp'));
ALTER TABLE suppressions DROP CONSTRAINT suppressions_channel_check,
    ADD CONSTRAINT suppressions_channel_check CHECK (channel IN ('sms', 'email', 'whatsapp'));
ALTER TABLE price_tiers DROP CONSTRAINT price_tiers_channel_check,
    ADD CONSTRAINT price_tiers_channel_check CHECK (channel IN ('sms', 'email', 'whatsapp'));
ALTER TABLE mpesa_payments DROP CONSTRAINT mpesa_payments_channel_check,
    ADD CONSTRAINT mpesa_payments_channel_check CHECK (channel IN ('sms', 'email', 'whatsapp'));
ALTER TABLE card_payments DROP CONSTRAINT card_payments_channel_check,
    ADD CONSTRAINT card_payments_channel_check CHECK (channel IN ('sms', 'email', 'whatsapp'));
ALTER TABLE provider_accounts DROP CONSTRAINT provider_accounts_channel_check,
    ADD CONSTRAINT provider_accounts_channel_check CHECK (channel IN ('sms', 'email', 'whatsapp', 'payments'));
ALTER TABLE provider_accounts DROP CONSTRAINT provider_accounts_kind_check,
    ADD CONSTRAINT provider_accounts_kind_check
    CHECK (kind IN ('africastalking', 'ses', 'http', 'pesapal', 'whatsapp_cloud',
                    'console', 'fail-temporary', 'fail-permanent'));

CREATE TABLE whatsapp_templates (
    id                    UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id             UUID NOT NULL REFERENCES clients(id),
    -- The company's own name for it ("order_shipped").
    name                  TEXT NOT NULL CHECK (name ~ '^[a-z0-9_]{1,40}$'),
    -- The name registered with Meta: prefixed per company so two companies'
    -- "order_shipped" don't collide on the platform's WhatsApp account.
    -- (Meta groups a name's languages together, so it repeats per language.)
    meta_name             TEXT NOT NULL,
    language              TEXT NOT NULL CHECK (language ~ '^[a-z]{2}(_[A-Z]{2})?$'),
    category              TEXT NOT NULL CHECK (category IN ('marketing', 'utility', 'authentication')),
    -- The text, with {{1}}, {{2}}... where values go.
    body                  TEXT NOT NULL CHECK (length(body) BETWEEN 1 AND 1024),
    param_count           INTEGER NOT NULL CHECK (param_count BETWEEN 0 AND 20),
    status                TEXT NOT NULL DEFAULT 'pending'
                          CHECK (status IN ('pending', 'approved', 'rejected', 'paused', 'disabled')),
    rejection_reason      TEXT,
    provider_template_id  TEXT,
    provider_account_id   UUID REFERENCES provider_accounts(id),
    created_at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (client_id, name, language)
);

-- Which template a WhatsApp batch uses, and its values. Per-recipient values
-- (personalised sends) go in messages.wa_params.
ALTER TABLE batches
    ADD COLUMN wa_template_id UUID REFERENCES whatsapp_templates(id),
    ADD COLUMN wa_params      TEXT[];
ALTER TABLE messages ADD COLUMN wa_params TEXT[];

-- Routing WhatsApp replies: "who messaged this person in the last 24 hours?"
CREATE INDEX messages_whatsapp_recipient ON messages (recipient, created_at DESC)
    WHERE channel = 'whatsapp';
