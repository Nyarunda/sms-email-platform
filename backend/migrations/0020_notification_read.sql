-- Notifications can be marked read, so the portal can show an unread count.
ALTER TABLE notifications ADD COLUMN read_at TIMESTAMPTZ;
-- Unread ones, per company: the sidebar badge asks for this on every page.
CREATE INDEX notifications_unread_idx ON notifications (client_id) WHERE read_at IS NULL;
