-- Contacts live on the account's CardDAV server (contacts plan); the
-- local address book of V15 held no released data and goes.
DROP TABLE contact_email;
DROP TABLE contact;

-- op_seen learns the contact op domain.
CREATE TABLE op_seen_v16 (
    op_id      TEXT    PRIMARY KEY,
    account_id INTEGER NOT NULL,
    seen_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    kind       TEXT    NOT NULL DEFAULT 'mail' CHECK (kind IN ('mail', 'cal', 'contact'))
) WITHOUT ROWID;
INSERT INTO op_seen_v16 (op_id, account_id, seen_at, kind)
    SELECT op_id, account_id, seen_at, kind FROM op_seen;
DROP TABLE op_seen;
ALTER TABLE op_seen_v16 RENAME TO op_seen;
CREATE INDEX op_seen_age ON op_seen (seen_at);

-- Mirrors caldav. username/secret NULL: the CalDAV override, else the
-- account's IMAP login, is reused.
CREATE TABLE carddav (
    account_id               INTEGER PRIMARY KEY REFERENCES account (id) ON DELETE CASCADE,
    url                      TEXT,
    principal_url            TEXT,
    home_url                 TEXT,
    confirmed_host           TEXT,
    -- The host discovery asked the owner to confirm.
    pending_host             TEXT,
    allow_insecure           INTEGER NOT NULL DEFAULT 0 CHECK (allow_insecure IN (0, 1)),
    username                 TEXT,
    secret_ct                BLOB,
    secret_nonce             BLOB,
    fallback_account_id      INTEGER REFERENCES account (id) ON DELETE SET NULL,
    default_addressbook_href TEXT,
    discovery                TEXT    CHECK (discovery IN ('well_known', 'manual', 'srv')),
    status                   TEXT    NOT NULL DEFAULT 'unconfigured'
                                     CHECK (status IN ('unconfigured', 'needs_confirmation', 'ok', 'error')),
    last_error               TEXT,
    updated_at               INTEGER NOT NULL DEFAULT (unixepoch()),
    CHECK ((username IS NULL) = (secret_ct IS NULL)),
    CHECK ((secret_ct IS NULL) = (secret_nonce IS NULL)),
    CHECK (fallback_account_id IS NULL OR fallback_account_id != account_id)
);

CREATE TABLE addressbook_pref (
    account_id INTEGER NOT NULL REFERENCES account (id) ON DELETE CASCADE,
    href       TEXT    NOT NULL,
    visible    INTEGER NOT NULL DEFAULT 1 CHECK (visible IN (0, 1)),
    sort       INTEGER,
    PRIMARY KEY (account_id, href)
) WITHOUT ROWID;

-- Contact writes, run by the contacts runner like cal_op. vcard is the
-- card to write; base_vcard the server copy an update was made over, which
-- a 412 merges against. href is the resource written, NULL until a create
-- picks it. conflict_vcard and conflict_etag hold the server copy that won.
CREATE TABLE contact_op (
    op_id            TEXT    PRIMARY KEY,
    op_seq           INTEGER NOT NULL DEFAULT 0,
    account_id       INTEGER NOT NULL REFERENCES account (id) ON DELETE CASCADE,
    addressbook_href TEXT    NOT NULL,
    href             TEXT,
    uid              TEXT    NOT NULL,
    kind             TEXT    NOT NULL CHECK (kind IN ('create', 'update', 'delete')),
    vcard            TEXT,
    base_vcard       TEXT,
    if_match         TEXT,
    state            TEXT    NOT NULL DEFAULT 'pending'
                             CHECK (state IN ('pending', 'running', 'done', 'failed')),
    attempts         INTEGER NOT NULL DEFAULT 0,
    next_at          INTEGER,
    error            TEXT,
    conflict_vcard   TEXT,
    conflict_etag    TEXT,
    created_at       INTEGER NOT NULL DEFAULT (unixepoch())
) WITHOUT ROWID;

CREATE INDEX contact_op_due ON contact_op (state, next_at);
CREATE INDEX contact_op_uid ON contact_op (account_id, uid, op_seq);
