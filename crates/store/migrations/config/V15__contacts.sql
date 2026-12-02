-- The owner's address book. uid is the vCard UID that import matches on;
-- emails, phones and addresses are JSON arrays of {"value", "label"}.
-- contact_email holds each email lowercased for lookups by address.
CREATE TABLE contact (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    uid          TEXT    NOT NULL UNIQUE,
    display_name TEXT,
    given        TEXT,
    family       TEXT,
    org          TEXT,
    title        TEXT,
    notes        TEXT,
    birthday     TEXT,
    favorite     INTEGER NOT NULL DEFAULT 0 CHECK (favorite IN (0, 1)),
    emails       TEXT    NOT NULL DEFAULT '[]',
    phones       TEXT    NOT NULL DEFAULT '[]',
    addresses    TEXT    NOT NULL DEFAULT '[]',
    created_at   INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at   INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE contact_email (
    contact_id INTEGER NOT NULL REFERENCES contact (id) ON DELETE CASCADE,
    pos        INTEGER NOT NULL,
    email_fold TEXT    NOT NULL,
    PRIMARY KEY (contact_id, pos)
) WITHOUT ROWID;

CREATE INDEX contact_email_fold ON contact_email (email_fold);
