-- ============================================================================
-- 0011: companies can sign up by themselves
--
-- Before: only staff could create a company. Now anyone can sign up on the
-- website: they choose a password, we email a link, and the account works
-- once they click it (proving they own the email address).
-- ============================================================================

-- When the person proved they own their email address. People added by staff
-- or by their company's owner count as verified (they were invited through
-- a trusted channel); self sign-ups must click the emailed link first.
ALTER TABLE client_users ADD COLUMN email_verified_at TIMESTAMPTZ;
UPDATE client_users SET email_verified_at = created_at;

-- How the company joined: 'staff' (created in the admin) or 'self'.
ALTER TABLE clients ADD COLUMN signed_up_via TEXT NOT NULL DEFAULT 'staff'
    CHECK (signed_up_via IN ('staff', 'self'));

-- Email verification links. Only a HASH of the token is stored (like API
-- keys), so a database leak can't be used to verify someone else's address.
CREATE TABLE email_verifications (
    token_hash  TEXT PRIMARY KEY,
    user_id     UUID NOT NULL REFERENCES client_users(id) ON DELETE CASCADE,
    expires_at  TIMESTAMPTZ NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX email_verifications_user_idx ON email_verifications (user_id);
