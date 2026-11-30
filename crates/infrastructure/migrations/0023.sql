CREATE TABLE IF NOT EXISTS backfill_seen (
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    row_id TEXT NOT NULL,
    content_digest TEXT NOT NULL,
    PRIMARY KEY(account_id,row_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS send_failures (
    outbox_id TEXT PRIMARY KEY REFERENCES send_outbox(id) ON DELETE CASCADE,
    error_code TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS send_outbox_runnable ON send_outbox(state) WHERE state='queued';
CREATE INDEX IF NOT EXISTS send_outbox_expiring ON send_outbox(state) WHERE attempt_id IS NULL AND state IN ('awaiting_approval','queued');
PRAGMA user_version=23;
