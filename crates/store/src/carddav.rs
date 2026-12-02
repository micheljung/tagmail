//! CardDAV settings and the contact write queue in `config.db` (contacts
//! plan): the `carddav` row mirrors `caldav`, `addressbook_pref` mirrors
//! `calendar_pref`, and `contact_op` holds the writes the contacts runner
//! makes durable like `cal_op`.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, params};
use tagmail_core::AccountId;
use tagmail_core::ops::OpState;

pub use crate::calendar::{CaldavStatus as CarddavStatus, Discovery};
use crate::credentials::Sealed;
use crate::error::{Error, Result};

/// `op_seen.kind` of contact ops.
pub const CONTACT_OP: &str = "contact";

/// An account's `carddav` row. `username`/`secret` `None`: the CalDAV
/// override, else the IMAP login, is reused.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CarddavConfig {
    pub url: Option<String>,
    pub principal_url: Option<String>,
    pub home_url: Option<String>,
    pub confirmed_host: Option<String>,
    /// The host discovery asked the owner to confirm.
    pub pending_host: Option<String>,
    pub allow_insecure: bool,
    pub username: Option<String>,
    /// Sealed with [`crate::Vault::seal_carddav`].
    pub secret: Option<Sealed>,
    pub fallback_account: Option<AccountId>,
    /// Where new contacts go.
    pub default_addressbook_href: Option<String>,
    pub discovery: Option<Discovery>,
    pub status: CarddavStatus,
    pub last_error: Option<String>,
}

fn parse_opt<T>(text: Option<String>, parse: fn(&str) -> Result<T>) -> Result<Option<T>> {
    text.as_deref().map(parse).transpose()
}

/// `None` when the account has no `carddav` row.
pub fn load_carddav(conn: &Connection, account: AccountId) -> Result<Option<CarddavConfig>> {
    let row = conn
        .query_row(
            "SELECT url, principal_url, home_url, confirmed_host, pending_host, allow_insecure, \
             username, secret_ct, secret_nonce, fallback_account_id, default_addressbook_href, \
             discovery, status, last_error FROM carddav WHERE account_id = ?1",
            [account.0],
            |r| {
                let secret = match (r.get::<_, Option<Vec<u8>>>(7)?, r.get(8)?) {
                    (Some(ciphertext), Some(nonce)) => Some(Sealed { ciphertext, nonce }),
                    _ => None,
                };
                Ok((
                    CarddavConfig {
                        url: r.get(0)?,
                        principal_url: r.get(1)?,
                        home_url: r.get(2)?,
                        confirmed_host: r.get(3)?,
                        pending_host: r.get(4)?,
                        allow_insecure: r.get(5)?,
                        username: r.get(6)?,
                        secret,
                        fallback_account: r.get::<_, Option<i64>>(9)?.map(AccountId),
                        default_addressbook_href: r.get(10)?,
                        last_error: r.get(13)?,
                        ..CarddavConfig::default()
                    },
                    r.get::<_, Option<String>>(11)?,
                    r.get::<_, String>(12)?,
                ))
            },
        )
        .optional()?;
    let Some((mut config, discovery, status)) = row else {
        return Ok(None);
    };
    config.discovery = parse_opt(discovery, Discovery::parse)?;
    config.status = CarddavStatus::parse(&status)?;
    Ok(Some(config))
}

/// Writes the whole `carddav` row of `account`.
pub fn save_carddav(conn: &Connection, account: AccountId, c: &CarddavConfig) -> Result<()> {
    let (ciphertext, nonce) = match &c.secret {
        Some(s) => (Some(&s.ciphertext), Some(&s.nonce)),
        None => (None, None),
    };
    conn.execute(
        "INSERT INTO carddav (account_id, url, principal_url, home_url, confirmed_host, \
         pending_host, allow_insecure, username, secret_ct, secret_nonce, fallback_account_id, \
         default_addressbook_href, discovery, status, last_error, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, unixepoch()) \
         ON CONFLICT (account_id) DO UPDATE SET url = excluded.url, \
         principal_url = excluded.principal_url, home_url = excluded.home_url, \
         confirmed_host = excluded.confirmed_host, pending_host = excluded.pending_host, \
         allow_insecure = excluded.allow_insecure, username = excluded.username, \
         secret_ct = excluded.secret_ct, secret_nonce = excluded.secret_nonce, \
         fallback_account_id = excluded.fallback_account_id, \
         default_addressbook_href = excluded.default_addressbook_href, \
         discovery = excluded.discovery, status = excluded.status, \
         last_error = excluded.last_error, updated_at = unixepoch()",
        params![
            account.0,
            c.url,
            c.principal_url,
            c.home_url,
            c.confirmed_host,
            c.pending_host,
            c.allow_insecure,
            c.username,
            ciphertext,
            nonce,
            c.fallback_account.map(|a| a.0),
            c.default_addressbook_href,
            c.discovery.map(Discovery::as_str),
            c.status.as_str(),
            c.last_error,
        ],
    )?;
    Ok(())
}

/// What CardDAV discovery found out, written over its own columns only.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CarddavDiscoveryResult {
    pub url: Option<String>,
    pub principal_url: Option<String>,
    pub home_url: Option<String>,
    pub confirmed_host: Option<String>,
    pub pending_host: Option<String>,
    pub discovery: Option<Discovery>,
    pub status: CarddavStatus,
    pub last_error: Option<String>,
}

/// Records `found` unless the owner changed the URL since discovery read
/// `read_url`, or the account is being deleted; returns whether it did.
pub fn record_discovery(
    conn: &Connection,
    account: AccountId,
    read_url: Option<&str>,
    found: &CarddavDiscoveryResult,
) -> Result<bool> {
    conn.execute(
        "INSERT OR IGNORE INTO carddav (account_id) \
         SELECT id FROM account WHERE id = ?1 AND status != 'deleting'",
        [account.0],
    )?;
    let updated = conn.execute(
        "UPDATE carddav SET url = ?3, principal_url = ?4, home_url = ?5, confirmed_host = ?6, \
         pending_host = ?7, discovery = ?8, status = ?9, last_error = ?10, \
         updated_at = unixepoch() \
         WHERE account_id = ?1 AND url IS ?2 \
         AND EXISTS (SELECT 1 FROM account WHERE id = ?1 AND status != 'deleting')",
        params![
            account.0,
            read_url,
            found.url,
            found.principal_url,
            found.home_url,
            found.confirmed_host,
            found.pending_host,
            found.discovery.map(Discovery::as_str),
            found.status.as_str(),
            found.last_error,
        ],
    )?;
    Ok(updated > 0)
}

/// Sets or clears where new contacts of `account` go, touching nothing
/// else.
pub fn set_default_addressbook(
    conn: &Connection,
    account: AccountId,
    href: Option<&str>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO carddav (account_id, default_addressbook_href) VALUES (?1, ?2) \
         ON CONFLICT (account_id) DO UPDATE SET \
         default_addressbook_href = excluded.default_addressbook_href, updated_at = unixepoch()",
        params![account.0, href],
    )?;
    Ok(())
}

/// Active accounts with a discovered address book home, the ones the
/// contacts runner syncs.
pub fn carddav_accounts(conn: &Connection) -> Result<Vec<AccountId>> {
    let mut stmt = conn.prepare_cached(
        "SELECT c.account_id FROM carddav c JOIN account a ON a.id = c.account_id \
         WHERE c.home_url IS NOT NULL AND c.status != 'needs_confirmation' \
         AND a.status = 'active' ORDER BY c.account_id",
    )?;
    Ok(stmt
        .query_map([], |r| r.get(0).map(AccountId))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Active accounts with a discovered address book home, awaiting host
/// confirmation included: the ones whose address books stay cached.
pub fn cached_accounts(conn: &Connection) -> Result<Vec<AccountId>> {
    let mut stmt = conn.prepare_cached(
        "SELECT c.account_id FROM carddav c JOIN account a ON a.id = c.account_id \
         WHERE c.home_url IS NOT NULL AND a.status = 'active' ORDER BY c.account_id",
    )?;
    Ok(stmt
        .query_map([], |r| r.get(0).map(AccountId))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Records the outcome of a sync; an account awaiting host confirmation
/// keeps that status.
pub fn set_carddav_status(
    conn: &Connection,
    account: AccountId,
    status: CarddavStatus,
    error: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE carddav SET status = ?2, last_error = ?3, updated_at = unixepoch() \
         WHERE account_id = ?1 AND status != 'needs_confirmation'",
        params![account.0, status.as_str(), error],
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressBookPref {
    pub href: String,
    pub visible: bool,
    pub sort: Option<i64>,
}

pub fn addressbook_prefs(
    conn: &Connection,
) -> Result<HashMap<(AccountId, String), AddressBookPref>> {
    let mut stmt =
        conn.prepare_cached("SELECT account_id, href, visible, sort FROM addressbook_pref")?;
    let rows = stmt.query_map([], |r| {
        let href: String = r.get(1)?;
        Ok((
            (AccountId(r.get(0)?), href.clone()),
            AddressBookPref {
                href,
                visible: r.get(2)?,
                sort: r.get(3)?,
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Changes only the given preferences of an address book; `Some(None)`
/// resets the sort.
pub fn update_addressbook_pref(
    conn: &Connection,
    account: AccountId,
    href: &str,
    visible: Option<bool>,
    sort: Option<Option<i64>>,
) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO addressbook_pref (account_id, href) VALUES (?1, ?2)",
        params![account.0, href],
    )?;
    conn.execute(
        "UPDATE addressbook_pref SET visible = coalesce(?3, visible), \
         sort = CASE WHEN ?4 THEN ?5 ELSE sort END WHERE account_id = ?1 AND href = ?2",
        params![account.0, href, visible, sort.is_some(), sort.flatten()],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactOpKind {
    /// PUT with `If-None-Match: *`.
    Create,
    /// PUT with `If-Match`.
    Update,
    /// DELETE with `If-Match`.
    Delete,
}

impl ContactOpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ContactOpKind::Create => "create",
            ContactOpKind::Update => "update",
            ContactOpKind::Delete => "delete",
        }
    }

    pub fn parse(text: &str) -> Result<ContactOpKind> {
        match text {
            "create" => Ok(ContactOpKind::Create),
            "update" => Ok(ContactOpKind::Update),
            "delete" => Ok(ContactOpKind::Delete),
            other => Err(Error::Corrupt(format!("contact_op kind {other:?}"))),
        }
    }
}

/// A `contact_op` row: one write to an account's CardDAV server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactOp {
    pub op_id: String,
    /// Submission order, as `cal_op.op_seq`.
    pub seq: i64,
    pub account: AccountId,
    pub addressbook_href: String,
    /// The resource written; `None` for a create until it picks one.
    pub href: Option<String>,
    pub uid: String,
    pub kind: ContactOpKind,
    /// The vCard to write; `None` for a delete.
    pub vcard: Option<String>,
    /// The server copy an update or delete was made over, which a 412
    /// merges or compares against.
    pub base_vcard: Option<String>,
    pub if_match: Option<String>,
    pub state: OpState,
    pub attempts: u32,
    /// Unix seconds the next attempt is due; `None` now.
    pub next_at: Option<i64>,
    pub error: Option<String>,
    /// The server copy that won a conflict, and its ETag.
    pub conflict_vcard: Option<String>,
    pub conflict_etag: Option<String>,
    pub created_at: i64,
}

impl ContactOp {
    /// A new pending op created at `now` (Unix seconds).
    pub fn new(
        op_id: String,
        seq: i64,
        account: AccountId,
        addressbook_href: String,
        uid: String,
        kind: ContactOpKind,
        now: i64,
    ) -> ContactOp {
        ContactOp {
            op_id,
            seq,
            account,
            addressbook_href,
            href: None,
            uid,
            kind,
            vcard: None,
            base_vcard: None,
            if_match: None,
            state: OpState::Pending,
            attempts: 0,
            next_at: None,
            error: None,
            conflict_vcard: None,
            conflict_etag: None,
            created_at: now,
        }
    }
}

const OP_COLUMNS: &str = "op_id, op_seq, account_id, addressbook_href, href, uid, kind, vcard, \
     base_vcard, if_match, state, attempts, next_at, error, conflict_vcard, conflict_etag, \
     created_at";

fn op_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(ContactOp, String, String)> {
    Ok((
        ContactOp {
            op_id: r.get(0)?,
            seq: r.get(1)?,
            account: AccountId(r.get(2)?),
            addressbook_href: r.get(3)?,
            href: r.get(4)?,
            uid: r.get(5)?,
            kind: ContactOpKind::Create,
            vcard: r.get(7)?,
            base_vcard: r.get(8)?,
            if_match: r.get(9)?,
            state: OpState::Pending,
            attempts: r.get(11)?,
            next_at: r.get(12)?,
            error: r.get(13)?,
            conflict_vcard: r.get(14)?,
            conflict_etag: r.get(15)?,
            created_at: r.get(16)?,
        },
        r.get(6)?,
        r.get(10)?,
    ))
}

/// The ops matching `filter` (over `contact_op c`), by seq, at most
/// `limit` (a parameter number) when given.
fn load_ops(
    conn: &Connection,
    filter: &str,
    limit: Option<&str>,
    params: impl rusqlite::Params,
) -> Result<Vec<ContactOp>> {
    let limit = limit.map(|l| format!(" LIMIT {l}")).unwrap_or_default();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {OP_COLUMNS} FROM contact_op c WHERE {filter} ORDER BY op_seq{limit}"
    ))?;
    let rows = stmt
        .query_map(params, op_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(mut op, kind, state)| {
            op.kind = ContactOpKind::parse(&kind)?;
            op.state = state
                .parse()
                .map_err(|_| Error::Corrupt(format!("contact_op state {state:?}")))?;
            Ok(op)
        })
        .collect()
}

/// What [`insert_op`] did with an op id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inserted {
    Created,
    /// The op id was submitted before; the op as it is now.
    Existing(Box<ContactOp>),
    /// The op id belongs to a mail or calendar op.
    OtherDomain,
}

/// Inserts `op` with its `op_seen` row, idempotently by op id.
pub fn insert_op(conn: &Connection, op: &ContactOp) -> Result<Inserted> {
    let fresh = conn.execute(
        "INSERT OR IGNORE INTO op_seen (op_id, account_id, kind) VALUES (?1, ?2, ?3)",
        params![op.op_id, op.account.0, CONTACT_OP],
    )? == 1;
    if !fresh {
        return Ok(match load_op(conn, &op.op_id)? {
            Some(existing) => Inserted::Existing(Box::new(existing)),
            None => Inserted::OtherDomain,
        });
    }
    conn.execute(
        &format!(
            "INSERT INTO contact_op ({OP_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, \
             ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)"
        ),
        params![
            op.op_id,
            op.seq,
            op.account.0,
            op.addressbook_href,
            op.href,
            op.uid,
            op.kind.as_str(),
            op.vcard,
            op.base_vcard,
            op.if_match,
            op.state.as_str(),
            op.attempts,
            op.next_at,
            op.error,
            op.conflict_vcard,
            op.conflict_etag,
            op.created_at,
        ],
    )?;
    Ok(Inserted::Created)
}

pub fn load_op(conn: &Connection, op_id: &str) -> Result<Option<ContactOp>> {
    Ok(load_ops(conn, "op_id = ?1", None, [op_id])?.pop())
}

/// The ops of `account`, or of every account, by seq.
pub fn ops(conn: &Connection, account: Option<AccountId>) -> Result<Vec<ContactOp>> {
    load_ops(
        conn,
        "?1 IS NULL OR account_id = ?1",
        None,
        [account.map(|a| a.0)],
    )
}

/// The open (pending or running) ops of `account`, by seq: what the cache
/// does not show yet.
pub fn open_ops(conn: &Connection, account: AccountId) -> Result<Vec<ContactOp>> {
    load_ops(
        conn,
        "account_id = ?1 AND state IN ('pending', 'running')",
        None,
        [account.0],
    )
}

/// The ops not done yet (pending, running or failed), of every contact or
/// of the contact `uid` in the address book `book` of `account`, by seq:
/// what the cache does not show yet.
pub fn unsettled_ops(
    conn: &Connection,
    contact: Option<(AccountId, &str, &str)>,
) -> Result<Vec<ContactOp>> {
    let (account, book, uid) = match contact {
        Some((account, book, uid)) => (Some(account.0), Some(book), Some(uid)),
        None => (None, None, None),
    };
    load_ops(
        conn,
        "state != 'done' AND (?1 IS NULL OR (account_id = ?1 AND addressbook_href = ?2 \
         AND uid = ?3))",
        None,
        params![account, book, uid],
    )
}

/// Where new contacts go, of every account that has a default.
pub fn default_addressbooks(conn: &Connection) -> Result<HashMap<AccountId, String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT account_id, default_addressbook_href FROM carddav \
         WHERE default_addressbook_href IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |r| Ok((AccountId(r.get(0)?), r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A write of a contact waits while an earlier one of the same UID is
/// pending or running, so they reach the server in order; a failed one
/// no longer holds later ones back.
const IN_TURN: &str = "NOT EXISTS (SELECT 1 FROM contact_op p WHERE p.account_id = c.account_id \
     AND p.uid = c.uid AND p.op_seq < c.op_seq AND p.state IN ('pending', 'running'))";

/// Up to `limit` pending ops due at `now`, by seq.
pub fn due_ops(conn: &Connection, now: i64, limit: usize) -> Result<Vec<ContactOp>> {
    load_ops(
        conn,
        &format!("state = 'pending' AND coalesce(next_at, 0) <= ?1 AND {IN_TURN}"),
        Some("?2"),
        params![now, i64::try_from(limit).unwrap_or(i64::MAX)],
    )
}

/// When the next pending op is due, Unix seconds.
pub fn next_due(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn.query_row(
        &format!(
            "SELECT min(coalesce(next_at, 0)) FROM contact_op c \
             WHERE state = 'pending' AND {IN_TURN}"
        ),
        [],
        |r| r.get(0),
    )?)
}

/// Marks a pending op running; `false` when it is not pending (taken,
/// discarded).
pub fn claim_op(conn: &Connection, op_id: &str) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE contact_op SET state = 'running' WHERE op_id = ?1 AND state = 'pending'",
        [op_id],
    )? == 1)
}

/// Writes the outcome of a run: state, attempts, error and what the run
/// learned (href, ETag, card, conflict copy).
pub fn save_op_state(conn: &Connection, op: &ContactOp) -> Result<()> {
    conn.execute(
        "UPDATE contact_op SET state = ?2, attempts = ?3, next_at = ?4, error = ?5, href = ?6, \
         if_match = ?7, vcard = ?8, base_vcard = ?9, conflict_vcard = ?10, conflict_etag = ?11 \
         WHERE op_id = ?1",
        params![
            op.op_id,
            op.state.as_str(),
            op.attempts,
            op.next_at,
            op.error,
            op.href,
            op.if_match,
            op.vcard,
            op.base_vcard,
            op.conflict_vcard,
            op.conflict_etag,
        ],
    )?;
    Ok(())
}

/// Startup: interrupted ops run again; done ops created before
/// `done_before` are dropped (their op ids stay in `op_seen`).
pub fn recover_ops(conn: &Connection, done_before: i64) -> Result<usize> {
    conn.execute(
        "UPDATE contact_op SET state = 'pending' WHERE state = 'running'",
        [],
    )?;
    Ok(conn.execute(
        "DELETE FROM contact_op WHERE state = 'done' AND created_at < ?1",
        [done_before],
    )?)
}

/// A failed op runs again from scratch: over the conflict copy's ETag
/// when the server won.
pub fn retry_op(conn: &Connection, op_id: &str) -> Result<Option<ContactOp>> {
    conn.execute(
        "UPDATE contact_op SET state = 'pending', attempts = 0, next_at = NULL, error = NULL, \
         if_match = coalesce(conflict_etag, if_match), \
         base_vcard = coalesce(conflict_vcard, base_vcard), \
         conflict_vcard = NULL, conflict_etag = NULL \
         WHERE op_id = ?1 AND state = 'failed'",
        [op_id],
    )?;
    load_op(conn, op_id)
}

/// Removes an op that is not running; returns it.
pub fn discard_op(conn: &Connection, op_id: &str) -> Result<Option<ContactOp>> {
    let Some(op) = load_op(conn, op_id)? else {
        return Ok(None);
    };
    if op.state == OpState::Running {
        return Ok(None);
    }
    conn.execute("DELETE FROM contact_op WHERE op_id = ?1", [op_id])?;
    Ok(Some(op))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations;

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        migrations::apply(&mut conn, migrations::CONFIG).unwrap();
        for id in [1, 2] {
            conn.execute(
                "INSERT INTO account (id, name, imap_host, imap_port, imap_tls, smtp_host, \
                 smtp_port, smtp_tls, username, secret_ct, secret_nonce) \
                 VALUES (?1, 'a', 'h', 993, 'tls', 'h', 465, 'tls', 'u', x'00', x'00')",
                [id],
            )
            .unwrap();
        }
        conn
    }

    #[test]
    fn carddav_config_round_trips_and_discovery_keeps_owner_columns() {
        let conn = db();
        assert_eq!(load_carddav(&conn, AccountId(1)).unwrap(), None);
        let config = CarddavConfig {
            url: Some("https://dav.example.com/".into()),
            home_url: Some("https://dav.example.com/ab/".into()),
            allow_insecure: true,
            username: Some("me".into()),
            secret: Some(Sealed {
                ciphertext: vec![1],
                nonce: vec![2],
            }),
            fallback_account: Some(AccountId(2)),
            default_addressbook_href: Some("/ab/main/".into()),
            discovery: Some(Discovery::Manual),
            status: CarddavStatus::Ok,
            ..CarddavConfig::default()
        };
        save_carddav(&conn, AccountId(1), &config).unwrap();
        assert_eq!(
            load_carddav(&conn, AccountId(1)).unwrap(),
            Some(config.clone())
        );
        assert_eq!(carddav_accounts(&conn).unwrap(), [AccountId(1)]);
        assert_eq!(cached_accounts(&conn).unwrap(), [AccountId(1)]);

        let found = CarddavDiscoveryResult {
            url: Some("https://dav.example.com/".into()),
            home_url: Some("https://dav.example.com/other/".into()),
            confirmed_host: Some("dav.example.com".into()),
            status: CarddavStatus::Ok,
            ..CarddavDiscoveryResult::default()
        };
        assert!(!record_discovery(&conn, AccountId(1), Some("https://stale/"), &found).unwrap());
        assert!(record_discovery(&conn, AccountId(1), config.url.as_deref(), &found).unwrap());
        let after = load_carddav(&conn, AccountId(1)).unwrap().unwrap();
        assert_eq!(after.home_url, found.home_url);
        assert_eq!(
            after.secret, config.secret,
            "discovery never writes secrets"
        );
        assert_eq!(
            after.default_addressbook_href,
            config.default_addressbook_href
        );

        set_carddav_status(&conn, AccountId(1), CarddavStatus::Error, Some("down")).unwrap();
        let after = load_carddav(&conn, AccountId(1)).unwrap().unwrap();
        assert_eq!(
            (after.status, after.last_error.as_deref()),
            (CarddavStatus::Error, Some("down"))
        );
        set_default_addressbook(&conn, AccountId(2), Some("/b/")).unwrap();
        assert_eq!(
            default_addressbooks(&conn).unwrap(),
            HashMap::from([
                (AccountId(1), "/ab/main/".to_owned()),
                (AccountId(2), "/b/".to_owned())
            ])
        );
        assert_eq!(
            load_carddav(&conn, AccountId(2))
                .unwrap()
                .unwrap()
                .default_addressbook_href
                .as_deref(),
            Some("/b/")
        );
        conn.execute("DELETE FROM account WHERE id = 1", [])
            .unwrap();
        assert_eq!(load_carddav(&conn, AccountId(1)).unwrap(), None, "cascades");
    }

    #[test]
    fn addressbook_pref_update_keeps_the_fields_not_given() {
        let conn = db();
        update_addressbook_pref(&conn, AccountId(1), "/ab/", Some(false), Some(Some(3))).unwrap();
        update_addressbook_pref(&conn, AccountId(1), "/ab/", None, None).unwrap();
        let pref = addressbook_prefs(&conn).unwrap()[&(AccountId(1), "/ab/".to_owned())].clone();
        assert_eq!((pref.visible, pref.sort), (false, Some(3)));
        update_addressbook_pref(&conn, AccountId(1), "/ab/", Some(true), Some(None)).unwrap();
        let pref = addressbook_prefs(&conn).unwrap()[&(AccountId(1), "/ab/".to_owned())].clone();
        assert_eq!((pref.visible, pref.sort), (true, None));
    }

    fn op(id: &str, seq: i64, uid: &str, kind: ContactOpKind) -> ContactOp {
        ContactOp {
            vcard: Some("BEGIN:VCARD\r\nEND:VCARD\r\n".into()),
            ..ContactOp::new(
                id.into(),
                seq,
                AccountId(1),
                "/ab/".into(),
                uid.into(),
                kind,
                100,
            )
        }
    }

    #[test]
    fn ops_are_idempotent_by_id_and_run_in_turn_per_uid() {
        let conn = db();
        let create = op("o1", 1, "u1", ContactOpKind::Create);
        assert_eq!(insert_op(&conn, &create).unwrap(), Inserted::Created);
        assert_eq!(
            insert_op(&conn, &op("o1", 9, "other", ContactOpKind::Delete)).unwrap(),
            Inserted::Existing(Box::new(create.clone()))
        );
        conn.execute(
            "INSERT INTO op_seen (op_id, account_id, kind) VALUES ('mail1', 1, 'mail')",
            [],
        )
        .unwrap();
        assert_eq!(
            insert_op(&conn, &op("mail1", 2, "u", ContactOpKind::Create)).unwrap(),
            Inserted::OtherDomain
        );
        insert_op(&conn, &op("o2", 2, "u1", ContactOpKind::Update)).unwrap();
        insert_op(&conn, &op("o3", 3, "u2", ContactOpKind::Delete)).unwrap();

        let ids = |ops: Vec<ContactOp>| ops.into_iter().map(|o| o.op_id).collect::<Vec<_>>();
        assert_eq!(
            ids(due_ops(&conn, 100, 10).unwrap()),
            ["o1", "o3"],
            "o2 waits for o1"
        );
        assert!(claim_op(&conn, "o1").unwrap());
        assert!(!claim_op(&conn, "o1").unwrap());
        assert_eq!(ids(due_ops(&conn, 100, 10).unwrap()), ["o3"]);

        let mut ran = load_op(&conn, "o1").unwrap().unwrap();
        ran.state = OpState::Done;
        ran.href = Some("/ab/u1.vcf".into());
        ran.if_match = Some("\"e1\"".into());
        save_op_state(&conn, &ran).unwrap();
        assert_eq!(load_op(&conn, "o1").unwrap(), Some(ran));
        assert_eq!(ids(due_ops(&conn, 100, 10).unwrap()), ["o2", "o3"]);

        let mut later = load_op(&conn, "o3").unwrap().unwrap();
        later.next_at = Some(500);
        later.attempts = 1;
        save_op_state(&conn, &later).unwrap();
        assert_eq!(ids(due_ops(&conn, 100, 10).unwrap()), ["o2"]);
        assert_eq!(next_due(&conn).unwrap(), Some(0));
        assert_eq!(ids(open_ops(&conn, AccountId(1)).unwrap()), ["o2", "o3"]);
        assert_eq!(ids(ops(&conn, None).unwrap()), ["o1", "o2", "o3"]);
        assert_eq!(ids(unsettled_ops(&conn, None).unwrap()), ["o2", "o3"]);
        assert_eq!(
            ids(unsettled_ops(&conn, Some((AccountId(1), "/ab/", "u1"))).unwrap()),
            ["o2"]
        );
        assert!(
            unsettled_ops(&conn, Some((AccountId(1), "/other/", "u1")))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn recover_retry_and_discard() {
        let conn = db();
        insert_op(&conn, &op("run", 1, "a", ContactOpKind::Update)).unwrap();
        insert_op(&conn, &op("done", 2, "b", ContactOpKind::Create)).unwrap();
        insert_op(&conn, &op("lost", 3, "c", ContactOpKind::Update)).unwrap();
        claim_op(&conn, "run").unwrap();
        let mut done = load_op(&conn, "done").unwrap().unwrap();
        done.state = OpState::Done;
        save_op_state(&conn, &done).unwrap();
        assert_eq!(recover_ops(&conn, 101).unwrap(), 1);
        assert_eq!(
            load_op(&conn, "run").unwrap().unwrap().state,
            OpState::Pending
        );
        assert_eq!(load_op(&conn, "done").unwrap(), None);

        let mut lost = load_op(&conn, "lost").unwrap().unwrap();
        lost.state = OpState::Failed;
        lost.attempts = 2;
        lost.error = Some("conflict".into());
        lost.if_match = Some("\"old\"".into());
        lost.conflict_etag = Some("\"server\"".into());
        lost.conflict_vcard = Some("SERVER".into());
        save_op_state(&conn, &lost).unwrap();
        let retried = retry_op(&conn, "lost").unwrap().unwrap();
        assert_eq!(retried.state, OpState::Pending);
        assert_eq!(retried.attempts, 0);
        assert_eq!(retried.if_match.as_deref(), Some("\"server\""));
        assert_eq!(retried.base_vcard.as_deref(), Some("SERVER"));
        assert_eq!(retried.conflict_vcard, None);

        claim_op(&conn, "run").unwrap();
        assert_eq!(discard_op(&conn, "run").unwrap(), None, "running ops stay");
        assert!(discard_op(&conn, "lost").unwrap().is_some());
        assert_eq!(load_op(&conn, "lost").unwrap(), None);
        conn.execute("DELETE FROM account WHERE id = 1", [])
            .unwrap();
        assert!(
            ops(&conn, None).unwrap().is_empty(),
            "ops go with their account"
        );
    }
}
