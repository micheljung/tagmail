-- kind 'send_cancelled': the user cancelled the send with this op id. The
-- row outlives the outbox item, so a replay of the op id (a desktop
-- replica re-posting its submitted send) is refused instead of sending the
-- draft again. Such rows are not expired.
-- SQLite cannot change a CHECK constraint, so the table is rebuilt.
CREATE TABLE op_seen_v18 (
    op_id      TEXT    PRIMARY KEY,
    account_id INTEGER NOT NULL,
    seen_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    kind       TEXT    NOT NULL DEFAULT 'mail'
                       CHECK (kind IN ('mail', 'cal', 'contact', 'send_cancelled'))
) WITHOUT ROWID;
INSERT INTO op_seen_v18 (op_id, account_id, seen_at, kind)
    SELECT op_id, account_id, seen_at, kind FROM op_seen;
DROP TABLE op_seen;
ALTER TABLE op_seen_v18 RENAME TO op_seen;
CREATE INDEX op_seen_age ON op_seen (seen_at);
