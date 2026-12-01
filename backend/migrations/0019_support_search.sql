-- no-transaction
-- Staff support search: "what happened to the messages sent to this number?"
-- across every company. Built CONCURRENTLY so a busy messages table keeps
-- taking writes while the index is made (hence no transaction).
CREATE INDEX CONCURRENTLY IF NOT EXISTS messages_recipient_idx
    ON messages (recipient, created_at DESC);
