CREATE TABLE receive_author_pending (
    position INTEGER PRIMARY KEY REFERENCES received_texts(position) ON DELETE CASCADE,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    retry_at INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX receive_author_due ON receive_author_pending(account_id,retry_at,position);
PRAGMA user_version=24;
