-- A folder delete or convert-to-label job (see the label-tree plan, Step 3b).
-- `mailbox_name` is the wire (mUTF-7) name; `progress` is JSON
-- `{"uids":[..],"cursor":n,"copyuids":[..]}`. At most one active job per
-- mailbox; done/kept/failed jobs stay as history.
CREATE TABLE folder_job (
    id INTEGER PRIMARY KEY,
    account_id INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('delete', 'convert')),
    mailbox_name TEXT NOT NULL,
    uidvalidity INTEGER,
    expected_messages INTEGER NOT NULL,
    label_name TEXT,
    destination TEXT,
    baseline INTEGER,
    phase TEXT NOT NULL DEFAULT 'pending' CHECK (
        phase IN ('pending', 'transfer', 'verify', 'delete', 'done', 'kept', 'failed')
    ),
    progress TEXT NOT NULL DEFAULT '{}',
    error TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    CHECK ((kind = 'convert') = (label_name IS NOT NULL))
);

CREATE UNIQUE INDEX folder_job_active ON folder_job (account_id, mailbox_name)
    WHERE phase NOT IN ('done', 'kept', 'failed');
