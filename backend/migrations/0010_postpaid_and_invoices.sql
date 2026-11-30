-- ============================================================================
-- 0010: postpaid accounts and monthly invoices
--
-- PREPAID (the default): a company buys credits first and can't go below 0.
-- POSTPAID (for trusted, larger customers): a company may send up to a CREDIT
-- LIMIT below zero. On the 1st of each month it gets an invoice for what it
-- used last month; when the invoice is paid, the credits it used are put back.
-- ============================================================================

ALTER TABLE clients
    ADD COLUMN billing_mode       TEXT NOT NULL DEFAULT 'prepaid'
                                  CHECK (billing_mode IN ('prepaid', 'postpaid')),
    -- How far below zero each balance may go (always 0 for prepaid).
    ADD COLUMN sms_credit_limit   BIGINT NOT NULL DEFAULT 0 CHECK (sms_credit_limit >= 0),
    ADD COLUMN email_credit_limit BIGINT NOT NULL DEFAULT 0 CHECK (email_credit_limit >= 0),
    -- Days between an invoice and its due date.
    ADD COLUMN payment_terms_days INTEGER NOT NULL DEFAULT 14
                                  CHECK (payment_terms_days BETWEEN 0 AND 90);

-- The database's own guard moves from "never below 0" to "never below the
-- credit limit". Prepaid companies have a limit of 0, so nothing changes for them.
ALTER TABLE clients DROP CONSTRAINT clients_sms_credits_check;
ALTER TABLE clients DROP CONSTRAINT clients_email_credits_check;
ALTER TABLE clients ADD CONSTRAINT clients_sms_credits_check
    CHECK (sms_credits + sms_credit_limit >= 0);
ALTER TABLE clients ADD CONSTRAINT clients_email_credits_check
    CHECK (email_credits + email_credit_limit >= 0);

CREATE SEQUENCE invoice_number_seq START 1;

CREATE TABLE invoices (
    id                 UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    number             TEXT NOT NULL UNIQUE
                       DEFAULT ('INV-' || lpad(nextval('invoice_number_seq')::text, 6, '0')),
    client_id          UUID NOT NULL REFERENCES clients(id),
    -- The month billed, in Kenyan time: [period_start, period_end).
    period_start       DATE NOT NULL,
    period_end         DATE NOT NULL CHECK (period_end > period_start),
    -- Credits used (sent minus refunded) and the price per credit applied.
    sms_credits        BIGINT NOT NULL DEFAULT 0 CHECK (sms_credits >= 0),
    sms_price_cents    INTEGER NOT NULL DEFAULT 0,
    email_credits      BIGINT NOT NULL DEFAULT 0 CHECK (email_credits >= 0),
    email_price_cents  INTEGER NOT NULL DEFAULT 0,
    amount_kes         BIGINT NOT NULL CHECK (amount_kes >= 0),
    status             TEXT NOT NULL DEFAULT 'issued' CHECK (status IN ('issued', 'paid', 'void')),
    issued_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    due_at             TIMESTAMPTZ NOT NULL,
    overdue_notified_at TIMESTAMPTZ,
    paid_at            TIMESTAMPTZ,
    payment_reference  TEXT,
    closed_by          UUID REFERENCES staff_users(id),
    note               TEXT,
    -- One invoice per company per month.
    UNIQUE (client_id, period_start)
);
CREATE INDEX invoices_client_idx ON invoices (client_id, period_start DESC);
CREATE INDEX invoices_open_idx ON invoices (due_at) WHERE status = 'issued';
-- Usage per company and month is summed from the ledger.
CREATE INDEX credit_transactions_usage_idx ON credit_transactions (client_id, created_at)
    WHERE kind IN ('debit', 'refund');
