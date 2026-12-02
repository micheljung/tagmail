-- CardDAV cache (contacts plan): address books and their vCards, rebuilt
-- from the servers like the rest of cache.db. The name and field columns
-- are derived from the vCard, so a rebuild from the server is lossless.
-- Keys that leave cache.db are (account, address book href, UID); the
-- contact ids also name contacts in the API while the cache lives.
CREATE TABLE addressbook (
    id           INTEGER PRIMARY KEY,
    account_id   INTEGER NOT NULL,
    href         TEXT    NOT NULL,
    display_name TEXT,
    ctag         TEXT,
    sync_token   TEXT,
    writable     INTEGER NOT NULL DEFAULT 1 CHECK (writable IN (0, 1)),
    -- Servers without CTag or sync-token still mark a completed first sync.
    synced_at    INTEGER,
    UNIQUE (account_id, href)
);

-- vcard: zstd. emails, phones and addresses: JSON arrays of
-- {"value", "label"}. sort_name: name lowercased.
CREATE TABLE contact (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    addressbook_id INTEGER NOT NULL REFERENCES addressbook (id) ON DELETE CASCADE,
    href           TEXT    NOT NULL,
    etag           TEXT,
    uid            TEXT    NOT NULL,
    vcard          BLOB    NOT NULL,
    name           TEXT    NOT NULL,
    sort_name      TEXT    NOT NULL,
    display_name   TEXT,
    given          TEXT,
    family         TEXT,
    org            TEXT,
    title          TEXT,
    notes          TEXT,
    birthday       TEXT,
    favorite       INTEGER NOT NULL DEFAULT 0 CHECK (favorite IN (0, 1)),
    emails         TEXT    NOT NULL DEFAULT '[]',
    phones         TEXT    NOT NULL DEFAULT '[]',
    addresses      TEXT    NOT NULL DEFAULT '[]',
    created_at     INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at     INTEGER NOT NULL DEFAULT (unixepoch()),
    UNIQUE (addressbook_id, href)
);

CREATE INDEX contact_uid ON contact (uid);
CREATE INDEX contact_sort ON contact (sort_name);

-- Each email lowercased, to find contacts by address.
CREATE TABLE contact_email (
    contact_id INTEGER NOT NULL REFERENCES contact (id) ON DELETE CASCADE,
    pos        INTEGER NOT NULL,
    email_fold TEXT    NOT NULL,
    PRIMARY KEY (contact_id, pos)
) WITHOUT ROWID;

CREATE INDEX contact_email_fold ON contact_email (email_fold);

-- Resources that are no contact (a group card, garbage) at the etag they
-- had, so an unchanged one is not fetched again.
CREATE TABLE contact_skip (
    addressbook_id INTEGER NOT NULL REFERENCES addressbook (id) ON DELETE CASCADE,
    href           TEXT    NOT NULL,
    etag           TEXT,
    PRIMARY KEY (addressbook_id, href)
) WITHOUT ROWID;

-- `contact` changes logged before V9 named rows of the local address book
-- in config.db (V15), which is gone; replaying them would show contacts
-- that no longer exist.
DELETE FROM change_log WHERE entity = 'contact';
