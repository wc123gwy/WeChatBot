CREATE INDEX IF NOT EXISTS send_outbox_pending_receipt ON send_outbox(account_id)
WHERE state IN ('unknown', 'server_accepted');
PRAGMA user_version=25;
