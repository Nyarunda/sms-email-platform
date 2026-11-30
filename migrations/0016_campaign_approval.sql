-- Campaign approval ("maker-checker" for companies): big sends wait until
-- someone with campaigns:approve looks at them.

-- NULL = off. Otherwise batches with at least this many recipients, from
-- anyone who can't approve, are held for approval.
ALTER TABLE clients ADD COLUMN approval_threshold INTEGER
    CHECK (approval_threshold IS NULL OR approval_threshold >= 1);

ALTER TABLE batches
    ADD COLUMN approval_status TEXT NOT NULL DEFAULT 'not_required'
        CHECK (approval_status IN ('not_required', 'pending', 'approved', 'rejected', 'cancelled')),
    ADD COLUMN submitted_by_user UUID REFERENCES client_users(id),
    ADD COLUMN submitted_by_key UUID REFERENCES api_keys(id),
    ADD COLUMN reviewed_by_user UUID REFERENCES client_users(id),
    ADD COLUMN reviewed_at TIMESTAMPTZ,
    ADD COLUMN review_note TEXT;

CREATE INDEX batches_pending_approval ON batches (client_id, created_at)
    WHERE approval_status = 'pending';
