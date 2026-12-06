-- state 'unknown': the submission broke off after the SMTP server may have
-- accepted the message (connection lost or timed out after DATA, or a
-- restart while the message was being transferred), so it is not sent
-- again on its own; the user retries or cancels it.
-- data_at: when the server answered DATA in the current attempt, written
-- before the first message byte goes out. An item left in 'sending' with
-- it set may have been delivered; without it, it never was.
-- SQLite cannot change a CHECK constraint, so the table is rebuilt.
CREATE TABLE outbox_new (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    op_id             TEXT    NOT NULL UNIQUE,
    account_id        INTEGER NOT NULL REFERENCES account (id) ON DELETE CASCADE,
    identity_id       INTEGER REFERENCES identity (id) ON DELETE SET NULL,
    draft_id          INTEGER REFERENCES draft (id) ON DELETE SET NULL,
    msgid_hdr         TEXT    NOT NULL,
    sender            TEXT    NOT NULL,
    recipients        TEXT    NOT NULL,
    subject           TEXT    NOT NULL,
    reply_to_email_id TEXT,
    state             TEXT    NOT NULL DEFAULT 'queued'
                              CHECK (state IN ('queued', 'sending', 'sent', 'failed', 'unknown')),
    attempts          INTEGER NOT NULL DEFAULT 0,
    next_at           INTEGER,
    error             TEXT,
    created_at        INTEGER NOT NULL DEFAULT (unixepoch()),
    sent_at           INTEGER,
    copied_at         INTEGER,
    mime_file         TEXT,
    mime_size         INTEGER NOT NULL DEFAULT 0,
    flag_msgid        TEXT,
    flag_kind         TEXT    CHECK (flag_kind IN ('answered', 'forwarded')),
    data_at           INTEGER
);

-- Items left in 'sending' by an earlier version may be past DATA.
INSERT INTO outbox_new (
    id, op_id, account_id, identity_id, draft_id, msgid_hdr, sender, recipients,
    subject, reply_to_email_id, state, attempts, next_at, error, created_at,
    sent_at, copied_at, mime_file, mime_size, flag_msgid, flag_kind, data_at
)
SELECT
    id, op_id, account_id, identity_id, draft_id, msgid_hdr, sender, recipients,
    subject, reply_to_email_id, state, attempts, next_at, error, created_at,
    sent_at, copied_at, mime_file, mime_size, flag_msgid, flag_kind,
    CASE WHEN state = 'sending' THEN unixepoch() END
FROM outbox;

-- Keep the id high-water mark, so ids of removed items are never reused.
DELETE FROM sqlite_sequence WHERE name = 'outbox_new';
INSERT INTO sqlite_sequence (name, seq)
    SELECT 'outbox_new', seq FROM sqlite_sequence WHERE name = 'outbox';

DROP TABLE outbox;
ALTER TABLE outbox_new RENAME TO outbox;
CREATE INDEX outbox_due ON outbox (state, next_at);
