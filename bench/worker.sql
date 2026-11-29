WITH picked AS (
  SELECT id FROM messages WHERE channel = 'sms' AND status IN ('queued','sending') AND next_attempt_at <= now()
  ORDER BY next_attempt_at LIMIT 500 FOR UPDATE SKIP LOCKED),
claimed AS (
  UPDATE messages m SET status = 'sending', attempts = m.attempts + 1, next_attempt_at = now() + make_interval(secs => 300.0::float8)
  FROM picked, batches b WHERE m.id = picked.id AND b.id = m.batch_id RETURNING m.id)
SELECT coalesce(array_agg(id), '{}') AS ids, count(*) AS n FROM claimed \gset
UPDATE messages m SET status = 'sent', sent_at = now(), provider_message_id = 'p', last_error = NULL
FROM UNNEST(:ids::bigint[]) AS u(id) WHERE m.id = u.id AND m.status = 'sending';
