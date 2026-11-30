-- ============================================================================
-- 0007: provider accounts set up by staff while the system runs
--
-- Before: one SMS provider and one email provider, chosen in environment
-- variables; changing them meant a redeploy.
-- Now: staff add provider accounts (Africa's Talking, Amazon SES, a generic
-- HTTP API...) in the admin API, give each a priority, and switch them on or
-- off at any time. The worker tries a channel's accounts in priority order
-- and moves on to the next one when a message DEFINITELY didn't go out.
--
-- The environment-variable provider stays as the fallback when no account is
-- set up for a channel, so existing installations keep working unchanged.
-- ============================================================================

CREATE TABLE provider_accounts (
    id           UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    -- A label staff recognise, e.g. "Africa's Talking (main)".
    name         TEXT NOT NULL UNIQUE CHECK (length(name) BETWEEN 1 AND 100),
    channel      TEXT NOT NULL CHECK (channel IN ('sms', 'email')),
    -- Which adapter in providers.rs talks to it.
    kind         TEXT NOT NULL CHECK (kind IN (
                     'africastalking', 'ses', 'http',
                     -- Test kinds: refused when APP_ENV=production.
                     'console', 'fail-temporary', 'fail-permanent')),
    -- NON-secret settings: URLs, usernames, sender names, regions.
    settings     JSONB NOT NULL DEFAULT '{}'::jsonb,
    -- Credentials (API keys, AWS keys) as JSON, ENCRYPTED with
    -- SECRETS_ENCRYPTION_KEY and bound to this row's id. Never returned by
    -- the API, never written to the audit log.
    secret_encrypted TEXT,
    -- Lower = tried first. Equal priorities are tried oldest first.
    priority     INTEGER NOT NULL DEFAULT 100 CHECK (priority BETWEEN 0 AND 10000),
    is_enabled   BOOLEAN NOT NULL DEFAULT TRUE,
    created_by   UUID REFERENCES staff_users(id),
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX provider_accounts_routing_idx ON provider_accounts (channel, priority, created_at)
    WHERE is_enabled;

-- Which account delivered each message: for provider performance reports
-- and for finding the right account when a delivery report arrives.
-- NULL = sent before this migration, or by the environment-variable provider.
-- Accounts are never deleted (that would rewrite millions of message rows and
-- lose history); staff switch them off instead.
ALTER TABLE messages
    ADD COLUMN provider_account_id UUID REFERENCES provider_accounts(id);
