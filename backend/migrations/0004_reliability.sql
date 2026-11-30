-- ============================================================================
-- 0004: Payment and worker reliability, encrypted 2FA secrets, HTML email.
-- ============================================================================

-- ---------------------------------------------------------------------------
-- M-PESA: a fourth status for payments a person must look at.
--   needs_review = we can't tell automatically whether money moved
--   (e.g. Safaricom never confirmed either way within 24 hours).
-- ---------------------------------------------------------------------------
ALTER TABLE mpesa_payments DROP CONSTRAINT mpesa_payments_status_check;
ALTER TABLE mpesa_payments ADD CONSTRAINT mpesa_payments_status_check
    CHECK (status IN ('pending', 'succeeded', 'failed', 'needs_review'));

-- A client can retry "buy credits" safely: the same Idempotency-Key returns
-- the same payment instead of sending a second PIN prompt.
ALTER TABLE mpesa_payments ADD COLUMN idempotency_key TEXT;
ALTER TABLE mpesa_payments ADD CONSTRAINT mpesa_payments_idempotency_unique UNIQUE (client_id, idempotency_key);

-- Who resolved a payment under review, and why.
ALTER TABLE mpesa_payments ADD COLUMN resolved_by UUID REFERENCES staff_users(id);
ALTER TABLE mpesa_payments ADD COLUMN resolution_note TEXT;

-- Finds a payment whose PIN prompt may have gone out without us getting its
-- id back (network timeout), when its callback arrives later.
CREATE INDEX mpesa_payments_unmatched_idx ON mpesa_payments (phone, amount_kes, created_at)
    WHERE checkout_request_id IS NULL AND status = 'pending';
CREATE INDEX mpesa_payments_review_idx ON mpesa_payments (created_at) WHERE status = 'needs_review';

-- Every callback Safaricom sends, as received. Lets staff investigate any
-- payment dispute. Kept separate so a bad callback never touches payments.
CREATE TABLE mpesa_callback_log (
    id                   BIGSERIAL PRIMARY KEY,
    checkout_request_id  TEXT,
    matched_payment_id   UUID REFERENCES mpesa_payments(id),
    outcome              TEXT NOT NULL,         -- e.g. 'settled', 'duplicate', 'unmatched'
    body                 JSONB NOT NULL,
    received_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX mpesa_callback_log_checkout_idx ON mpesa_callback_log (checkout_request_id);

-- ---------------------------------------------------------------------------
-- WORKER FENCING: each claim stamps its messages with a random token. Results
-- are saved only if the token still matches, so a worker that stalled past
-- its lease can't overwrite what the worker that took over has recorded.
-- ---------------------------------------------------------------------------
ALTER TABLE messages ADD COLUMN lease_token UUID;

-- ---------------------------------------------------------------------------
-- HTML EMAIL: optional HTML version alongside the plain-text one.
-- ---------------------------------------------------------------------------
ALTER TABLE batches ADD COLUMN body_html TEXT;

-- ---------------------------------------------------------------------------
-- 2FA secrets are now stored ENCRYPTED (AES-256-GCM, "v1:..." format) using
-- SECRETS_ENCRYPTION_KEY. Plain secrets from before this change can't be
-- read any more, so 2FA is reset for anyone who had it; they set it up again.
-- ---------------------------------------------------------------------------
UPDATE staff_users
SET totp_enabled = FALSE, totp_secret = NULL, totp_pending_secret = NULL
WHERE (totp_secret IS NOT NULL AND totp_secret NOT LIKE 'v1:%')
   OR (totp_pending_secret IS NOT NULL AND totp_pending_secret NOT LIKE 'v1:%');
COMMENT ON COLUMN staff_users.totp_secret IS 'AES-256-GCM encrypted with SECRETS_ENCRYPTION_KEY (v1:base64(nonce||ciphertext))';
