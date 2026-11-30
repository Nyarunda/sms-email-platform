-- ============================================================================
-- 0012: companies send email from their own domain
--
-- Mail "from billing@acme.co.ke" is only delivered reliably if acme.co.ke
-- proves it allows us to send for it. With Amazon SES that's DKIM: the
-- company adds three DNS records we give them; SES checks them and signs
-- every email with the domain's key. Until a domain is verified, mail goes
-- from the platform's own address (EMAIL_FROM).
-- ============================================================================

CREATE TABLE email_domains (
    id                   UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id            UUID NOT NULL REFERENCES clients(id),
    -- Lower-case, e.g. "acme.co.ke".
    domain               TEXT NOT NULL CHECK (
                             length(domain) BETWEEN 3 AND 253
                             AND domain ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+$'),
    status               TEXT NOT NULL DEFAULT 'pending'
                         CHECK (status IN ('pending', 'verified', 'failed')),
    -- SES's DKIM tokens: each becomes a CNAME record the company adds.
    dkim_tokens          TEXT[] NOT NULL DEFAULT '{}',
    -- The email provider account that holds the domain (NULL = the
    -- environment-variable provider).
    provider_account_id  UUID REFERENCES provider_accounts(id),
    last_checked_at      TIMESTAMPTZ,
    verified_at          TIMESTAMPTZ,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT now()
);
-- A domain belongs to one company on the platform.
CREATE UNIQUE INDEX email_domains_domain_idx ON email_domains (domain);
CREATE INDEX email_domains_client_idx ON email_domains (client_id);

-- The From address a batch is sent with (NULL = the platform's EMAIL_FROM).
ALTER TABLE batches ADD COLUMN from_address TEXT;
