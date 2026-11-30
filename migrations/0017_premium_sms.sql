-- Premium-rate SMS: the PERSON pays (on their phone bill) for each message
-- a company sends them, and the company gets a share of the revenue.
--   on_demand:    someone texts KEYWORD to the premium shortcode; each reply
--                 (quoting the network's linkId) is charged to them.
--   subscription: people subscribe (the network tells us); every message the
--                 company sends to its subscribers is charged to them.
-- Services are set up by staff (prices and shares are agreed with the networks).

CREATE TABLE premium_services (
    id                 UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id          UUID NOT NULL REFERENCES clients(id),
    name               TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    number             TEXT NOT NULL REFERENCES inbound_numbers(number),
    keyword            TEXT NOT NULL CHECK (keyword ~ '^[A-Z0-9]{2,20}$'),
    kind               TEXT NOT NULL CHECK (kind IN ('on_demand', 'subscription')),
    -- What the person pays per message, in cents.
    price_cents        INTEGER NOT NULL CHECK (price_cents BETWEEN 1 AND 100000),
    -- The company's share of what the person paid, in basis points (5000 = 50%).
    company_share_bp   INTEGER NOT NULL CHECK (company_share_bp BETWEEN 0 AND 10000),
    is_active          BOOLEAN NOT NULL DEFAULT TRUE,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (number, keyword)
);
CREATE INDEX premium_services_client_idx ON premium_services (client_id);

CREATE TABLE premium_subscribers (
    service_id     UUID NOT NULL REFERENCES premium_services(id),
    phone          TEXT NOT NULL,
    status         TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'cancelled')),
    subscribed_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    cancelled_at   TIMESTAMPTZ,
    PRIMARY KEY (service_id, phone)
);

-- A premium batch remembers the price and share at the time it was sent,
-- so later price changes don't rewrite past revenue.
ALTER TABLE batches
    ADD COLUMN premium_service_id UUID REFERENCES premium_services(id),
    ADD COLUMN premium_keyword TEXT,
    ADD COLUMN premium_price_cents INTEGER,
    ADD COLUMN premium_share_bp INTEGER;
CREATE INDEX batches_premium_idx ON batches (premium_service_id, created_at)
    WHERE premium_service_id IS NOT NULL;

-- On-demand replies quote the network's linkId of the message they answer.
ALTER TABLE messages ADD COLUMN premium_link_id TEXT;

-- Inbound texts to a premium keyword, and whether the company has answered
-- (the network allows one charged reply per linkId).
ALTER TABLE inbound_messages
    ADD COLUMN premium_service_id UUID REFERENCES premium_services(id),
    ADD COLUMN premium_replied_at TIMESTAMPTZ;
