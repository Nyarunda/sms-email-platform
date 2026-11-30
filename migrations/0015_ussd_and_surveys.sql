-- USSD menus and surveys, built by companies as "flows" (see src/flow.rs).

CREATE TABLE flows (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    client_id   UUID NOT NULL REFERENCES clients(id),
    name        TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    -- ussd: runs on a USSD code. survey: sent by SMS, answered by reply.
    kind        TEXT NOT NULL CHECK (kind IN ('ussd', 'survey')),
    definition  JSONB NOT NULL,
    -- draft: being built (only the simulator runs it). live: in use.
    -- closed: no new sessions; can be edited and reopened.
    status      TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'live', 'closed')),
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (client_id, name)
);

-- USSD codes rented from Africa's Talking, given to companies by staff.
-- The company picks which of its menus the code runs.
CREATE TABLE ussd_codes (
    code        TEXT PRIMARY KEY CHECK (code ~ '^\*[0-9]+(\*[0-9]+)*#$'),
    client_id   UUID REFERENCES clients(id),
    flow_id     UUID REFERENCES flows(id),
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- One person's way through a flow.
CREATE TABLE flow_sessions (
    id                   BIGSERIAL PRIMARY KEY,
    flow_id              UUID NOT NULL REFERENCES flows(id),
    client_id            UUID NOT NULL REFERENCES clients(id),
    channel              TEXT NOT NULL CHECK (channel IN ('ussd', 'sms')),
    phone                TEXT NOT NULL,
    -- USSD: Africa's Talking's sessionId (each request repeats it).
    provider_session_id  TEXT UNIQUE,
    -- SMS surveys: the number replies come to, and the keyword on a shared code.
    reply_number         TEXT,
    reply_keyword        TEXT,
    node                 TEXT NOT NULL,
    answers              JSONB NOT NULL DEFAULT '{}',
    steps                INTEGER NOT NULL DEFAULT 0,
    -- USSD sends every answer so far ("1*2*Jane"): how many we've used.
    inputs_used          INTEGER NOT NULL DEFAULT 0,
    status               TEXT NOT NULL DEFAULT 'active'
                         CHECK (status IN ('active', 'completed', 'abandoned')),
    started_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    completed_at         TIMESTAMPTZ
);
CREATE INDEX flow_sessions_by_flow ON flow_sessions (flow_id, started_at DESC);
CREATE INDEX flow_sessions_active ON flow_sessions (updated_at) WHERE status = 'active';
-- A person answers one SMS survey from a company at a time.
CREATE UNIQUE INDEX flow_sessions_one_sms_survey ON flow_sessions (client_id, phone)
    WHERE channel = 'sms' AND status = 'active';
