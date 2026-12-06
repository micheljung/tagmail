-- Upload ids name the files under <data>/uploads/<id>, and a removed
-- upload's file is deleted after its row. Without AUTOINCREMENT the highest
-- id is reused, so that late delete could remove a newer upload's file, and
-- a desktop replica could link a newer upload under an id it remembers.
-- SQLite cannot add AUTOINCREMENT to a table, so it is rebuilt; copying the
-- rows with their ids sets the high-water mark to the highest id kept.
CREATE TABLE upload_v19 (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    draft_id     INTEGER REFERENCES draft (id) ON DELETE SET NULL,
    name         TEXT    NOT NULL,
    content_type TEXT    NOT NULL,
    size         INTEGER NOT NULL,
    created_at   INTEGER NOT NULL DEFAULT (unixepoch())
);
INSERT INTO upload_v19 (id, draft_id, name, content_type, size, created_at)
    SELECT id, draft_id, name, content_type, size, created_at FROM upload;
DROP TABLE upload;
ALTER TABLE upload_v19 RENAME TO upload;
CREATE INDEX upload_draft ON upload (draft_id);
