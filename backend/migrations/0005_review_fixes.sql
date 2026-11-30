-- ============================================================================
-- 0005: Two-person payment approval, 2FA enrolment codes, fair queueing,
--       "unknown" delivery outcome, callback-log retention.
-- ============================================================================

-- ---------------------------------------------------------------------------
-- TWO-PERSON APPROVAL: one staff member proposes "this payment was made"
-- (with the receipt), a DIFFERENT one approves it before credits are added.
-- ---------------------------------------------------------------------------
ALTER TABLE mpesa_payments
    ADD COLUMN review_proposed_by      UUID REFERENCES staff_users(id),
    ADD COLUMN review_proposed_receipt TEXT,
    ADD COLUMN review_proposed_note    TEXT,
    ADD COLUMN review_proposed_at      TIMESTAMPTZ;

-- Payments under review are re-checked with Safaricom for up to 7 days.
CREATE INDEX mpesa_payments_review_check_idx ON mpesa_payments (created_at)
    WHERE status = 'needs_review' AND checkout_request_id IS NOT NULL;

-- ---------------------------------------------------------------------------
-- CALLBACK LOG RETENTION: raw callbacks contain phone numbers. After the
-- retention period the body is replaced; the row (ids, outcome, time) stays
-- for the audit trail.
-- ---------------------------------------------------------------------------
ALTER TABLE mpesa_callback_log ADD COLUMN redacted BOOLEAN NOT NULL DEFAULT FALSE;
CREATE INDEX mpesa_callback_log_retention_idx ON mpesa_callback_log (received_at) WHERE NOT redacted;

-- ---------------------------------------------------------------------------
-- 2FA ENROLMENT CODES: a one-time code from a senior, needed to set up 2FA
-- for new staff and after a reset. Without it, someone who stole a password
-- could register THEIR phone as the second factor. Only a hash is stored.
-- ---------------------------------------------------------------------------
ALTER TABLE staff_users ADD COLUMN totp_enrolment_code_hash TEXT;

-- ---------------------------------------------------------------------------
-- FAIR QUEUEING: each company's messages are spread out at its sending rate
-- ("virtual time"). A company that queues 1,000,000 messages doesn't delay
-- another company's 10 — those are due immediately and go out first.
--   queue_cursor          = when this company's last queued message is due
--   send_rate_per_second  = this company's rate (NULL = the platform default)
-- ---------------------------------------------------------------------------
ALTER TABLE clients
    ADD COLUMN queue_cursor         TIMESTAMPTZ,
    ADD COLUMN send_rate_per_second INTEGER CHECK (send_rate_per_second > 0);

-- ---------------------------------------------------------------------------
-- "unknown" delivery outcome: with LEASE_EXPIRY_POLICY=mark_unknown, a message
-- whose worker stopped mid-send is NOT sent again (no duplicates); it's
-- marked unknown instead, and stays charged because it was probably sent.
-- ---------------------------------------------------------------------------
ALTER TABLE messages DROP CONSTRAINT messages_status_check;
ALTER TABLE messages ADD CONSTRAINT messages_status_check
    CHECK (status IN ('queued', 'sending', 'sent', 'failed', 'unknown'));
