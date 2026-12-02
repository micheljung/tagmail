//! The CardDAV cache in `cache.db`: address books and the contacts in
//! them, each with its vCard and the fields derived from it, and
//! `contact_email` to find contacts by address. Rows that leave
//! `cache.db` are keyed by (account, address book href, UID); the server
//! is the source of truth (contacts plan).

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tagmail_core::AccountId;
use tagmail_core::vcard::{Card, Typed};

use crate::blobs::ZSTD_LEVEL;
use crate::changes::{self, ChangeOp, Entity, NewChange};
use crate::error::{Error, Result};

/// The account of the local compatibility address book, which holds the
/// contacts the API writes until it queues them to a CardDAV server. No
/// real account has id 0.
pub const LOCAL_ACCOUNT: AccountId = AccountId(0);
/// The href of the local compatibility address book.
pub const LOCAL_HREF: &str = "tagmail:local/";

/// One email, phone or address with an optional label such as `work`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactField {
    pub value: String,
    #[serde(default)]
    pub label: Option<String>,
}

/// The fields of a contact, as derived from its vCard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactData {
    pub display_name: Option<String>,
    pub given: Option<String>,
    pub family: Option<String>,
    pub org: Option<String>,
    pub title: Option<String>,
    pub notes: Option<String>,
    /// `YYYY-MM-DD` or `--MM-DD`.
    pub birthday: Option<String>,
    pub favorite: bool,
    pub emails: Vec<ContactField>,
    pub phones: Vec<ContactField>,
    pub addresses: Vec<ContactField>,
}

fn fields(typed: &[Typed]) -> Vec<ContactField> {
    typed
        .iter()
        .map(|t| ContactField {
            value: t.value.clone(),
            label: t.label.clone(),
        })
        .collect()
}

fn typed(fields: &[ContactField]) -> Vec<Typed> {
    fields
        .iter()
        .map(|f| Typed {
            value: f.value.clone(),
            label: f.label.clone(),
        })
        .collect()
}

impl ContactData {
    /// The fields of `card`. `FN` becomes the display name only when it
    /// differs from the name the other fields give.
    pub fn from_card(card: &Card) -> ContactData {
        let mut data = ContactData {
            display_name: None,
            given: card.given.clone(),
            family: card.family.clone(),
            org: card.org.clone(),
            title: card.title.clone(),
            notes: card.note.clone(),
            birthday: card.birthday.clone(),
            favorite: card.favorite,
            emails: fields(&card.emails),
            phones: fields(&card.phones),
            addresses: fields(&card.addresses),
        };
        let derived = data.name();
        data.display_name = card.formatted_name.clone().filter(|f| *f != derived);
        data
    }

    /// The card holding these fields; `FN` is the name lists show.
    pub fn to_card(&self, uid: Option<&str>) -> Card {
        Card {
            uid: uid.map(str::to_owned),
            formatted_name: Some(self.name()).filter(|n| !n.is_empty()),
            given: self.given.clone(),
            family: self.family.clone(),
            org: self.org.clone(),
            title: self.title.clone(),
            note: self.notes.clone(),
            birthday: self.birthday.clone(),
            emails: typed(&self.emails),
            phones: typed(&self.phones),
            addresses: typed(&self.addresses),
            favorite: self.favorite,
        }
    }

    /// What lists show: the display name, else given and family name,
    /// else the organization, else the first email.
    pub fn name(&self) -> String {
        if let Some(name) = &self.display_name {
            return name.clone();
        }
        let full: Vec<&str> = [&self.given, &self.family]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        if !full.is_empty() {
            return full.join(" ");
        }
        self.org
            .as_deref()
            .or(self.emails.first().map(|e| e.value.as_str()))
            .unwrap_or_default()
            .to_owned()
    }
}

/// The form `contact_email` indexes: trimmed and lower case.
pub fn fold_email(email: &str) -> String {
    email.trim().to_lowercase()
}

/// A `cache.db` address book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressBookRow {
    pub id: i64,
    pub account: AccountId,
    pub href: String,
    pub display_name: Option<String>,
    pub ctag: Option<String>,
    pub sync_token: Option<String>,
    pub writable: bool,
    /// Unix seconds of the last complete sync; `None` before the first.
    pub synced_at: Option<i64>,
}

fn book_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<AddressBookRow> {
    Ok(AddressBookRow {
        id: r.get(0)?,
        account: AccountId(r.get(1)?),
        href: r.get(2)?,
        display_name: r.get(3)?,
        ctag: r.get(4)?,
        sync_token: r.get(5)?,
        writable: r.get(6)?,
        synced_at: r.get(7)?,
    })
}

const BOOK_COLUMNS: &str =
    "id, account_id, href, display_name, ctag, sync_token, writable, synced_at";

fn emit(
    conn: &Connection,
    entity: Entity,
    id: i64,
    op: ChangeOp,
    payload: Option<String>,
) -> Result<()> {
    changes::append(
        conn,
        &NewChange {
            entity,
            entity_id: id,
            op,
            payload,
        },
    )?;
    Ok(())
}

/// Address books of `account`, or of every account, by account and href.
pub fn addressbooks(conn: &Connection, account: Option<AccountId>) -> Result<Vec<AddressBookRow>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {BOOK_COLUMNS} FROM addressbook WHERE ?1 IS NULL OR account_id = ?1 \
         ORDER BY account_id, href"
    ))?;
    let rows = stmt.query_map([account.map(|a| a.0)], book_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn addressbook(
    conn: &Connection,
    account: AccountId,
    href: &str,
) -> Result<Option<AddressBookRow>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {BOOK_COLUMNS} FROM addressbook WHERE account_id = ?1 AND href = ?2"
    ))?;
    Ok(stmt
        .query_row(params![account.0, href], book_row)
        .optional()?)
}

/// Inserts or renames an address book, keeping its sync state; returns
/// its id. Only an actual change is logged.
pub fn upsert_addressbook(
    conn: &Connection,
    account: AccountId,
    href: &str,
    display_name: Option<&str>,
    writable: bool,
) -> Result<i64> {
    let unchanged: Option<i64> = conn
        .query_row(
            "SELECT id FROM addressbook WHERE account_id = ?1 AND href = ?2 \
             AND display_name IS ?3 AND writable = ?4",
            params![account.0, href, display_name, writable],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = unchanged {
        return Ok(id);
    }
    let id = conn.query_row(
        "INSERT INTO addressbook (account_id, href, display_name, writable) \
         VALUES (?1, ?2, ?3, ?4) ON CONFLICT (account_id, href) DO UPDATE SET \
         display_name = excluded.display_name, writable = excluded.writable RETURNING id",
        params![account.0, href, display_name, writable],
        |r| r.get(0),
    )?;
    emit(conn, Entity::AddressBook, id, ChangeOp::Upsert, None)?;
    Ok(id)
}

/// The local compatibility address book's id, created on first use. It
/// is no server's, so it is not logged as a change.
pub fn local_addressbook(conn: &Connection) -> Result<i64> {
    conn.execute(
        "INSERT OR IGNORE INTO addressbook (account_id, href) VALUES (?1, ?2)",
        params![LOCAL_ACCOUNT.0, LOCAL_HREF],
    )?;
    Ok(conn.query_row(
        "SELECT id FROM addressbook WHERE account_id = ?1 AND href = ?2",
        params![LOCAL_ACCOUNT.0, LOCAL_HREF],
        |r| r.get(0),
    )?)
}

/// Records a complete sync at `now` (Unix seconds).
pub fn set_sync_state(
    conn: &Connection,
    addressbook: i64,
    ctag: Option<&str>,
    sync_token: Option<&str>,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE addressbook SET ctag = ?2, sync_token = ?3, synced_at = ?4 WHERE id = ?1",
        params![addressbook, ctag, sync_token, now],
    )?;
    Ok(())
}

/// Logs the deletion of the contacts of the address books about to go.
fn emit_book_contacts_deleted(conn: &Connection, addressbook: i64) -> Result<()> {
    let mut stmt = conn.prepare_cached("SELECT id FROM contact WHERE addressbook_id = ?1")?;
    let ids: Vec<i64> = stmt
        .query_map([addressbook], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in ids {
        emit(conn, Entity::Contact, id, ChangeOp::Delete, None)?;
    }
    Ok(())
}

fn delete_addressbook(conn: &Connection, id: i64) -> Result<bool> {
    emit_book_contacts_deleted(conn, id)?;
    let deleted = conn.execute("DELETE FROM addressbook WHERE id = ?1", [id])? > 0;
    if deleted {
        emit(conn, Entity::AddressBook, id, ChangeOp::Delete, None)?;
    }
    Ok(deleted)
}

/// Deletes the address books of `account` that are not in `keep`, with
/// their contacts.
pub fn retain_addressbooks(
    conn: &Connection,
    account: AccountId,
    keep: &[String],
) -> Result<usize> {
    let mut deleted = 0;
    for book in addressbooks(conn, Some(account))? {
        if !keep.contains(&book.href) && delete_addressbook(conn, book.id)? {
            deleted += 1;
        }
    }
    Ok(deleted)
}

/// Purges the address books of every account not in `keep` (removed,
/// disabled or no longer configured). The local book stays.
pub fn retain_accounts(conn: &Connection, keep: &[AccountId]) -> Result<()> {
    for book in addressbooks(conn, None)? {
        if book.account != LOCAL_ACCOUNT && !keep.contains(&book.account) {
            delete_addressbook(conn, book.id)?;
        }
    }
    Ok(())
}

/// Deletes an account's address books and contacts.
pub fn purge_account(conn: &Connection, account: AccountId) -> Result<()> {
    retain_addressbooks(conn, account, &[])?;
    Ok(())
}

/// A contact ready for `cache.db`: its resource, its vCard and the fields
/// derived from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewContact {
    pub href: String,
    pub etag: Option<String>,
    pub uid: String,
    pub vcard: Vec<u8>,
    pub data: ContactData,
}

/// A cached contact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactRow {
    pub id: i64,
    pub addressbook_id: i64,
    pub account: AccountId,
    pub addressbook_href: String,
    pub href: String,
    pub etag: Option<String>,
    pub uid: String,
    pub data: ContactData,
    /// Unix seconds: first cached, last changed.
    pub created_at: i64,
    pub updated_at: i64,
}

const CONTACT_COLUMNS: &str = "c.id, c.addressbook_id, b.account_id, b.href, c.href, c.etag, \
     c.uid, c.display_name, c.given, c.family, c.org, c.title, c.notes, c.birthday, \
     c.favorite, c.emails, c.phones, c.addresses, c.created_at, c.updated_at";

fn json_fields(id: i64, column: &str, json: &str) -> rusqlite::Result<Vec<ContactField>> {
    serde_json::from_str(json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            format!("contact {id} {column}: {e}").into(),
        )
    })
}

fn to_json(fields: &[ContactField]) -> String {
    serde_json::to_string(fields).expect("contact fields serialize infallibly")
}

fn contact_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ContactRow> {
    let id: i64 = r.get(0)?;
    Ok(ContactRow {
        id,
        addressbook_id: r.get(1)?,
        account: AccountId(r.get(2)?),
        addressbook_href: r.get(3)?,
        href: r.get(4)?,
        etag: r.get(5)?,
        uid: r.get(6)?,
        data: ContactData {
            display_name: r.get(7)?,
            given: r.get(8)?,
            family: r.get(9)?,
            org: r.get(10)?,
            title: r.get(11)?,
            notes: r.get(12)?,
            birthday: r.get(13)?,
            favorite: r.get(14)?,
            emails: json_fields(id, "emails", &r.get::<_, String>(15)?)?,
            phones: json_fields(id, "phones", &r.get::<_, String>(16)?)?,
            addresses: json_fields(id, "addresses", &r.get::<_, String>(17)?)?,
        },
        created_at: r.get(18)?,
        updated_at: r.get(19)?,
    })
}

fn corrupt(e: rusqlite::Error) -> Error {
    match e {
        rusqlite::Error::FromSqlConversionFailure(_, _, inner) => Error::Corrupt(inner.to_string()),
        e => e.into(),
    }
}

fn select(
    conn: &Connection,
    filter: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<ContactRow>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {CONTACT_COLUMNS} FROM contact c JOIN addressbook b ON b.id = c.addressbook_id \
         {filter}"
    ))?;
    let rows = stmt
        .query_map(params, contact_row)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(corrupt)?;
    Ok(rows)
}

/// Every cached contact, by name case-insensitively, then id.
pub fn contacts(conn: &Connection) -> Result<Vec<ContactRow>> {
    select(conn, "ORDER BY c.sort_name, c.id", [])
}

pub fn contact(conn: &Connection, id: i64) -> Result<Option<ContactRow>> {
    Ok(select(conn, "WHERE c.id = ?1", [id])?.pop())
}

pub fn contact_by_href(
    conn: &Connection,
    addressbook: i64,
    href: &str,
) -> Result<Option<ContactRow>> {
    Ok(select(
        conn,
        "WHERE c.addressbook_id = ?1 AND c.href = ?2",
        params![addressbook, href],
    )?
    .pop())
}

/// Every cached copy of `uid`, by id.
pub fn contacts_by_uid(conn: &Connection, uid: &str) -> Result<Vec<ContactRow>> {
    select(conn, "WHERE c.uid = ?1 ORDER BY c.id", [uid])
}

/// The contacts with `email` (any case), by id.
pub fn contacts_by_email(conn: &Connection, email: &str) -> Result<Vec<ContactRow>> {
    select(
        conn,
        "WHERE c.id IN (SELECT contact_id FROM contact_email WHERE email_fold = ?1) \
         ORDER BY c.id",
        [fold_email(email)],
    )
}

/// Up to `limit` contacts whose name, organization or an email contains
/// `q` (case-insensitively), by name.
pub fn search_contacts(conn: &Connection, q: &str, limit: usize) -> Result<Vec<ContactRow>> {
    let pattern = format!(
        "%{}%",
        q.trim()
            .to_lowercase()
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    select(
        conn,
        "WHERE c.sort_name LIKE ?1 ESCAPE '\\' OR lower(c.org) LIKE ?1 ESCAPE '\\' \
         OR c.id IN (SELECT contact_id FROM contact_email WHERE email_fold LIKE ?1 ESCAPE '\\') \
         ORDER BY c.sort_name, c.id LIMIT ?2",
        params![pattern, limit],
    )
}

/// The decompressed vCard of a contact.
pub fn contact_vcard(conn: &Connection, id: i64) -> Result<Option<Vec<u8>>> {
    let compressed: Option<Vec<u8>> = conn
        .query_row("SELECT vcard FROM contact WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?;
    compressed
        .map(|c| zstd::stream::decode_all(c.as_slice()).map_err(Error::from))
        .transpose()
}

/// Hrefs and etags of an address book's contacts and skipped resources.
pub fn contact_etags(
    conn: &Connection,
    addressbook: i64,
) -> Result<HashMap<String, Option<String>>> {
    let mut stmt = conn.prepare_cached(
        "SELECT href, etag FROM contact WHERE addressbook_id = ?1 \
         UNION ALL SELECT href, etag FROM contact_skip WHERE addressbook_id = ?1",
    )?;
    let rows = stmt.query_map([addressbook], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn index_emails(conn: &Connection, id: i64, emails: &[ContactField]) -> Result<()> {
    conn.execute("DELETE FROM contact_email WHERE contact_id = ?1", [id])?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO contact_email (contact_id, pos, email_fold) VALUES (?1, ?2, ?3)",
    )?;
    for (pos, email) in (0i64..).zip(emails) {
        stmt.execute(params![id, pos, fold_email(&email.value)])?;
    }
    Ok(())
}

/// Stores `card` in `addressbook` at `now` (Unix seconds), replacing what
/// its href held, and logs a `contact` upsert with the payload `payload`
/// makes of the stored row.
pub fn put_contact(
    conn: &Connection,
    addressbook: i64,
    card: &NewContact,
    now: i64,
    payload: impl FnOnce(&ContactRow) -> Option<String>,
) -> Result<ContactRow> {
    let compressed = zstd::bulk::compress(&card.vcard, ZSTD_LEVEL)?;
    let d = &card.data;
    let name = d.name();
    conn.execute(
        "DELETE FROM contact_skip WHERE addressbook_id = ?1 AND href = ?2",
        params![addressbook, card.href],
    )?;
    let id: i64 = conn.query_row(
        "INSERT INTO contact (addressbook_id, href, etag, uid, vcard, name, sort_name, \
         display_name, given, family, org, title, notes, birthday, favorite, emails, phones, \
         addresses, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, \
         ?18, ?19, ?19) \
         ON CONFLICT (addressbook_id, href) DO UPDATE SET etag = excluded.etag, \
         uid = excluded.uid, vcard = excluded.vcard, name = excluded.name, \
         sort_name = excluded.sort_name, display_name = excluded.display_name, \
         given = excluded.given, family = excluded.family, org = excluded.org, \
         title = excluded.title, notes = excluded.notes, birthday = excluded.birthday, \
         favorite = excluded.favorite, emails = excluded.emails, phones = excluded.phones, \
         addresses = excluded.addresses, updated_at = excluded.updated_at RETURNING id",
        params![
            addressbook,
            card.href,
            card.etag,
            card.uid,
            compressed,
            name,
            name.to_lowercase(),
            d.display_name,
            d.given,
            d.family,
            d.org,
            d.title,
            d.notes,
            d.birthday,
            d.favorite,
            to_json(&d.emails),
            to_json(&d.phones),
            to_json(&d.addresses),
            now,
        ],
        |r| r.get(0),
    )?;
    index_emails(conn, id, &d.emails)?;
    let row = contact(conn, id)?.ok_or_else(|| Error::Corrupt(format!("contact {id} vanished")))?;
    emit(conn, Entity::Contact, id, ChangeOp::Upsert, payload(&row))?;
    Ok(row)
}

/// Records resources that are no contact at their etag, dropping any
/// contact cached under the same href.
pub fn skip_contacts(
    conn: &Connection,
    addressbook: i64,
    skipped: &[(String, Option<String>)],
) -> Result<()> {
    let mut skip = conn.prepare_cached(
        "INSERT INTO contact_skip (addressbook_id, href, etag) VALUES (?1, ?2, ?3) \
         ON CONFLICT (addressbook_id, href) DO UPDATE SET etag = excluded.etag",
    )?;
    for (href, etag) in skipped {
        delete_contacts(conn, addressbook, std::slice::from_ref(href))?;
        skip.execute(params![addressbook, href, etag])?;
    }
    Ok(())
}

/// Deletes the contacts and skip records of `hrefs`; returns how many
/// contacts went.
pub fn delete_contacts(conn: &Connection, addressbook: i64, hrefs: &[String]) -> Result<usize> {
    let mut stmt = conn.prepare_cached(
        "DELETE FROM contact WHERE addressbook_id = ?1 AND href = ?2 RETURNING id",
    )?;
    let mut unskip =
        conn.prepare_cached("DELETE FROM contact_skip WHERE addressbook_id = ?1 AND href = ?2")?;
    let mut deleted = 0;
    for href in hrefs {
        let id: Option<i64> = stmt
            .query_row(params![addressbook, href], |r| r.get(0))
            .optional()?;
        if let Some(id) = id {
            emit(conn, Entity::Contact, id, ChangeOp::Delete, None)?;
            deleted += 1;
        }
        unskip.execute(params![addressbook, href])?;
    }
    Ok(deleted)
}

/// Deletes one contact by id; `false` if it did not exist.
pub fn delete_contact(conn: &Connection, id: i64) -> Result<bool> {
    let deleted = conn.execute("DELETE FROM contact WHERE id = ?1", [id])? > 0;
    if deleted {
        emit(conn, Entity::Contact, id, ChangeOp::Delete, None)?;
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrations::apply(&mut conn, crate::migrations::CACHE).unwrap();
        conn
    }

    fn field(value: &str, label: Option<&str>) -> ContactField {
        ContactField {
            value: value.to_owned(),
            label: label.map(str::to_owned),
        }
    }

    fn ada() -> ContactData {
        ContactData {
            given: Some("Ada".to_owned()),
            family: Some("Lovelace".to_owned()),
            birthday: Some("1815-12-10".to_owned()),
            favorite: true,
            emails: vec![
                field("Ada@Example.com", Some("work")),
                field("ada@home.example", None),
            ],
            phones: vec![field("+44 20", None)],
            ..ContactData::default()
        }
    }

    fn card(href: &str, uid: &str, data: ContactData) -> NewContact {
        NewContact {
            href: href.to_owned(),
            etag: Some("\"1\"".to_owned()),
            uid: uid.to_owned(),
            vcard: b"BEGIN:VCARD\r\nEND:VCARD\r\n".to_vec(),
            data,
        }
    }

    fn changes(conn: &Connection) -> Vec<(String, i64, String, Option<String>)> {
        let mut stmt = conn
            .prepare("SELECT entity, entity_id, op, payload FROM change_log ORDER BY seq")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn contacts_are_stored_found_and_deleted() {
        let conn = db();
        let book = upsert_addressbook(&conn, AccountId(1), "/ab/", Some("Book"), true).unwrap();
        let row = put_contact(&conn, book, &card("/ab/a.vcf", "u1", ada()), 100, |r| {
            Some(format!("\"{}\"", r.data.name()))
        })
        .unwrap();
        assert_eq!(row.data, ada());
        assert_eq!(row.account, AccountId(1));
        assert_eq!(row.addressbook_href, "/ab/");
        assert_eq!((row.created_at, row.updated_at), (100, 100));
        assert_eq!(
            contact_vcard(&conn, row.id).unwrap().as_deref(),
            Some(&b"BEGIN:VCARD\r\nEND:VCARD\r\n"[..])
        );
        assert_eq!(
            contacts_by_uid(&conn, "u1").unwrap(),
            std::slice::from_ref(&row)
        );
        assert_eq!(
            contacts_by_email(&conn, " ada@EXAMPLE.com").unwrap(),
            std::slice::from_ref(&row)
        );
        assert!(
            contacts_by_email(&conn, "nobody@example.com")
                .unwrap()
                .is_empty()
        );

        let changed = ContactData {
            emails: vec![field("new@example.com", None)],
            ..ada()
        };
        let updated = put_contact(&conn, book, &card("/ab/a.vcf", "u1", changed), 200, |_| {
            None
        })
        .unwrap();
        assert_eq!(updated.id, row.id, "the href keeps its id");
        assert_eq!((updated.created_at, updated.updated_at), (100, 200));
        assert!(
            contacts_by_email(&conn, "ada@example.com")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            contacts_by_email(&conn, "new@example.com").unwrap().len(),
            1
        );
        assert_eq!(
            contact_etags(&conn, book).unwrap(),
            HashMap::from([("/ab/a.vcf".to_owned(), Some("\"1\"".to_owned()))])
        );

        assert_eq!(
            delete_contacts(&conn, book, &["/ab/a.vcf".to_owned()]).unwrap(),
            1
        );
        assert_eq!(contact(&conn, row.id).unwrap(), None);
        let left: i64 = conn
            .query_row("SELECT count(*) FROM contact_email", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "emails go with the contact");
        let log = changes(&conn);
        let kinds: Vec<(&str, &str)> = log
            .iter()
            .map(|(e, _, op, _)| (e.as_str(), op.as_str()))
            .collect();
        assert_eq!(
            kinds,
            [
                ("addressbook", "upsert"),
                ("contact", "upsert"),
                ("contact", "upsert"),
                ("contact", "delete")
            ]
        );
        assert_eq!(log[1].3.as_deref(), Some("\"Ada Lovelace\""));
    }

    #[test]
    fn list_and_search_sort_by_name() {
        let conn = db();
        let book = upsert_addressbook(&conn, AccountId(1), "/ab/", None, true).unwrap();
        for (href, data) in [
            ("/ab/1.vcf", ada()),
            (
                "/ab/2.vcf",
                ContactData {
                    org: Some("ACME".to_owned()),
                    ..ContactData::default()
                },
            ),
            (
                "/ab/3.vcf",
                ContactData {
                    emails: vec![field("zed@100%.example", None)],
                    ..ContactData::default()
                },
            ),
        ] {
            put_contact(&conn, book, &card(href, href, data), 1, |_| None).unwrap();
        }
        let names =
            |rows: Vec<ContactRow>| -> Vec<String> { rows.iter().map(|r| r.data.name()).collect() };
        assert_eq!(
            names(contacts(&conn).unwrap()),
            ["ACME", "Ada Lovelace", "zed@100%.example"]
        );
        assert_eq!(
            names(search_contacts(&conn, "LOVE", 10).unwrap()),
            ["Ada Lovelace"]
        );
        assert_eq!(names(search_contacts(&conn, "acm", 10).unwrap()), ["ACME"]);
        assert_eq!(
            names(search_contacts(&conn, "100%", 10).unwrap()),
            ["zed@100%.example"]
        );
        assert_eq!(search_contacts(&conn, "a", 1).unwrap().len(), 1);
    }

    #[test]
    fn skipped_resources_count_as_cached_until_they_change() {
        let conn = db();
        let book = upsert_addressbook(&conn, AccountId(1), "/ab/", None, true).unwrap();
        put_contact(&conn, book, &card("/ab/g.vcf", "g", ada()), 1, |_| None).unwrap();
        skip_contacts(
            &conn,
            book,
            &[("/ab/g.vcf".to_owned(), Some("\"2\"".to_owned()))],
        )
        .unwrap();
        assert!(
            contacts(&conn).unwrap().is_empty(),
            "a skip replaces the contact"
        );
        assert_eq!(contact_etags(&conn, book).unwrap().len(), 1);
        put_contact(&conn, book, &card("/ab/g.vcf", "g", ada()), 2, |_| None).unwrap();
        let skips: i64 = conn
            .query_row("SELECT count(*) FROM contact_skip", [], |r| r.get(0))
            .unwrap();
        assert_eq!(skips, 0, "a contact replaces the skip record");
    }

    #[test]
    fn address_books_go_with_their_account_but_the_local_one_stays() {
        let conn = db();
        let a = upsert_addressbook(&conn, AccountId(1), "/a/", None, true).unwrap();
        let b = upsert_addressbook(&conn, AccountId(2), "/b/", None, true).unwrap();
        let local = local_addressbook(&conn).unwrap();
        assert_eq!(local_addressbook(&conn).unwrap(), local);
        for book in [a, b, local] {
            put_contact(&conn, book, &card("/x.vcf", "x", ada()), 1, |_| None).unwrap();
        }
        assert_eq!(
            upsert_addressbook(&conn, AccountId(1), "/a/", Some("Renamed"), true).unwrap(),
            a
        );
        set_sync_state(&conn, a, Some("c"), Some("t"), 5).unwrap();
        let row = addressbook(&conn, AccountId(1), "/a/").unwrap().unwrap();
        assert_eq!(
            (
                row.ctag.as_deref(),
                row.sync_token.as_deref(),
                row.synced_at
            ),
            (Some("c"), Some("t"), Some(5))
        );
        retain_accounts(&conn, &[AccountId(2)]).unwrap();
        let books: Vec<String> = addressbooks(&conn, None)
            .unwrap()
            .into_iter()
            .map(|b| b.href)
            .collect();
        assert_eq!(books, [LOCAL_HREF, "/b/"]);
        purge_account(&conn, AccountId(2)).unwrap();
        assert_eq!(contacts(&conn).unwrap().len(), 1);
        let deletes = changes(&conn)
            .into_iter()
            .filter(|(_, _, op, _)| op == "delete")
            .count();
        assert_eq!(deletes, 4, "two contacts and two address books");
    }

    #[test]
    fn card_fields_round_trip() {
        let data = ContactData {
            display_name: Some("Countess".to_owned()),
            ..ada()
        };
        let card = data.to_card(Some("u"));
        assert_eq!(card.formatted_name.as_deref(), Some("Countess"));
        assert_eq!(ContactData::from_card(&card), data);
        let plain = ada().to_card(None);
        assert_eq!(plain.formatted_name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(
            ContactData::from_card(&plain),
            ada(),
            "FN equal to the name is no display name"
        );
    }

    #[test]
    fn corrupt_json_is_reported() {
        let conn = db();
        let book = upsert_addressbook(&conn, AccountId(1), "/ab/", None, true).unwrap();
        let row = put_contact(&conn, book, &card("/ab/a.vcf", "u", ada()), 1, |_| None).unwrap();
        conn.execute("UPDATE contact SET phones = 'nope' WHERE id = ?1", [row.id])
            .unwrap();
        assert!(matches!(contact(&conn, row.id), Err(Error::Corrupt(_))));
    }
}
