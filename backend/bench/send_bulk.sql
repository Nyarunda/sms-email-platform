\set n random(1, 100)
BEGIN;
SELECT id AS cid FROM bench_clients WHERE n = :n \gset
INSERT INTO batches (client_id, channel, body, total_messages, credits_charged) VALUES (:cid::uuid, 'sms', 'hello', 1000, 1000) RETURNING id AS bid \gset
UPDATE clients SET sms_credits = sms_credits - 1000 WHERE id = :cid::uuid AND sms_credits >= 1000 RETURNING sms_credits AS bal \gset
INSERT INTO credit_transactions (client_id, channel, kind, amount, balance_after, reference) VALUES (:cid::uuid, 'sms', 'debit', -1000, :bal, :bid);
INSERT INTO messages (batch_id, client_id, channel, recipient, credits) SELECT :bid::uuid, :cid::uuid, 'sms', '+4477' || g, 1 FROM generate_series(1000000, 1000999) g;
COMMIT;
