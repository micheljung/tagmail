//! The contact half of [`crate::sqlite_store::SqliteStore`]: contacts from
//! the CardDAV cache in `cache.db` and recent correspondents.
//!
//! Compatibility until the contacts API queues every write (contacts plan
//! step 4): new contacts go to the local address book
//! ([`contacts::LOCAL_HREF`]); edits and deletes of a contact that lives on
//! a CardDAV server update the cache and queue a `contact_op` that carries
//! them to the server.

use std::collections::{HashMap, HashSet};

use tagmail_core::ops::{DRAFTS_NAMES, JUNK_NAMES, TRASH_NAMES, folder_named};
use tagmail_core::vcard;
use tagmail_core::{AccountId, Flags, SpecialUse};
use tagmail_store::carddav::{ContactOp, ContactOpKind};
use tagmail_store::contacts::{self, ContactData, ContactField, ContactRow, NewContact};
use tagmail_store::rusqlite::Connection;
use tagmail_store::search::delimiter_char;

use crate::contact_dto::{ContactDto, ContactFieldDto, ContactImportResultDto, ContactPatchDto};
use crate::contacts::{
    ContactInput, ContactPatched, Correspondent, MAX_FIELDS, contact_name, patched,
    validate_contact,
};
use crate::dto::AddressDto;

/// A random RFC 4122 version 4 UUID.
const NEW_UID: &str = "lower(hex(randomblob(4)) || '-' || hex(randomblob(2)) || '-4' || \
     substr(hex(randomblob(2)), 2) || '-' || substr('89ab', 1 + (abs(random()) % 4), 1) || \
     substr(hex(randomblob(2)), 2) || '-' || hex(randomblob(6)))";

fn store_fields(fields: Vec<ContactFieldDto>) -> Vec<ContactField> {
    fields
        .into_iter()
        .map(|f| ContactField {
            value: f.value,
            label: f.label,
        })
        .collect()
}

fn dto_fields(fields: Vec<ContactField>) -> Vec<ContactFieldDto> {
    fields
        .into_iter()
        .map(|f| ContactFieldDto {
            value: f.value,
            label: f.label,
        })
        .collect()
}

pub(crate) fn data(c: ContactInput) -> ContactData {
    ContactData {
        display_name: c.display_name,
        given: c.given,
        family: c.family,
        org: c.org,
        title: c.title,
        notes: c.notes,
        birthday: c.birthday,
        favorite: c.favorite,
        emails: store_fields(c.emails),
        phones: store_fields(c.phones),
        addresses: store_fields(c.addresses),
    }
}

pub(crate) fn contact_dto(row: ContactRow) -> ContactDto {
    let d = row.data;
    let emails = dto_fields(d.emails);
    ContactDto {
        id: row.id,
        uid: row.uid,
        name: contact_name(
            d.display_name.as_deref(),
            d.given.as_deref(),
            d.family.as_deref(),
            d.org.as_deref(),
            &emails,
        ),
        display_name: d.display_name,
        given: d.given,
        family: d.family,
        org: d.org,
        title: d.title,
        notes: d.notes,
        birthday: d.birthday,
        favorite: d.favorite,
        emails,
        phones: dto_fields(d.phones),
        addresses: dto_fields(d.addresses),
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

/// The `contact` change payload of a stored row.
fn payload(row: &ContactRow) -> Option<String> {
    serde_json::to_string(&contact_dto(row.clone())).ok()
}

/// The vCard holding `data`: `raw` patched when there is one, so what
/// Tagmail does not model survives.
fn card_text(raw: Option<&[u8]>, uid: &str, data: &ContactData) -> String {
    let card = data.to_card(Some(uid));
    match raw {
        Some(raw) => vcard::patch(&String::from_utf8_lossy(raw), &card),
        None => vcard::serialize(std::slice::from_ref(&card)),
    }
}

/// A write of a server contact, for the caller to queue in `config.db`;
/// `op_id` and `seq` are set there.
fn queued(row: &ContactRow, kind: ContactOpKind, raw: String, vcard: Option<String>) -> ContactOp {
    ContactOp {
        href: Some(row.href.clone()),
        vcard,
        base_vcard: Some(raw),
        if_match: row.etag.clone(),
        ..ContactOp::new(
            String::new(),
            0,
            row.account,
            row.addressbook_href.clone(),
            row.uid.clone(),
            kind,
            0,
        )
    }
}

/// Queues `op` (from [`queued`]) at `now` (Unix seconds) with a new op id.
pub(crate) fn queue(conn: &Connection, mut op: ContactOp, now: i64) -> tagmail_store::Result<()> {
    op.op_id = conn.query_row("SELECT 'compat-' || lower(hex(randomblob(16)))", [], |r| {
        r.get(0)
    })?;
    let last: i64 = conn.query_row("SELECT coalesce(max(op_seq), 0) FROM contact_op", [], |r| {
        r.get(0)
    })?;
    op.seq = (now.saturating_mul(1000)).max(last + 1);
    op.created_at = now;
    tagmail_store::carddav::insert_op(conn, &op)?;
    Ok(())
}

/// Stores `data` over `row` (keeping its ETag until the queued write
/// lands) and, for a server contact, the write to queue.
fn rewrite(
    conn: &Connection,
    row: &ContactRow,
    data: ContactData,
    now: i64,
) -> tagmail_store::Result<(ContactRow, Option<ContactOp>)> {
    let raw = contacts::contact_vcard(conn, row.id)?;
    let text = card_text(raw.as_deref(), &row.uid, &data);
    let stored = contacts::put_contact(
        conn,
        row.addressbook_id,
        &NewContact {
            href: row.href.clone(),
            etag: row.etag.clone(),
            uid: row.uid.clone(),
            vcard: text.clone().into_bytes(),
            data,
        },
        now,
        payload,
    )?;
    let op = (row.account != contacts::LOCAL_ACCOUNT).then(|| {
        let raw = String::from_utf8_lossy(raw.as_deref().unwrap_or_default()).into_owned();
        queued(row, ContactOpKind::Update, raw, Some(text))
    });
    Ok((stored, op))
}

/// Creates a contact in the local address book.
pub(crate) fn create(
    conn: &Connection,
    contact: ContactInput,
    now: i64,
) -> tagmail_store::Result<ContactRow> {
    let uid = match contact.uid.clone() {
        Some(uid) => uid,
        None => conn.query_row(&format!("SELECT {NEW_UID}"), [], |r| r.get(0))?,
    };
    let book = contacts::local_addressbook(conn)?;
    let data = data(contact);
    let vcard = card_text(None, &uid, &data).into_bytes();
    contacts::put_contact(
        conn,
        book,
        &NewContact {
            href: format!("{}{uid}.vcf", contacts::LOCAL_HREF),
            etag: None,
            uid,
            vcard,
            data,
        },
        now,
        payload,
    )
}

/// The contact an imported card updates: same UID, else the first sharing
/// an email.
fn import_target(
    conn: &Connection,
    contact: &ContactInput,
) -> tagmail_store::Result<Option<ContactRow>> {
    if let Some(uid) = &contact.uid
        && let Some(row) = contacts::contacts_by_uid(conn, uid)?.into_iter().next()
    {
        return Ok(Some(row));
    }
    for email in &contact.emails {
        if let Some(row) = contacts::contacts_by_email(conn, &email.value)?
            .into_iter()
            .next()
        {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

/// The stored emails, then the card's that are new (compared
/// case-insensitively), at most [`MAX_FIELDS`]: an import never loses an
/// address the contact had.
fn merged_emails(card: Vec<ContactField>, stored: &[ContactField]) -> Vec<ContactField> {
    let mut seen: HashSet<String> = stored
        .iter()
        .map(|e| contacts::fold_email(&e.value))
        .collect();
    let mut emails = stored.to_vec();
    for email in card {
        if emails.len() >= MAX_FIELDS {
            break;
        }
        if seen.insert(contacts::fold_email(&email.value)) {
            emails.push(email);
        }
    }
    emails
}

/// What a card has replaces the stored value, except that emails are
/// added to the stored ones; what it lacks stays, and so does `favorite`.
fn merged(card: ContactData, stored: &ContactData) -> ContactData {
    let text = |new: Option<String>, old: &Option<String>| new.or_else(|| old.clone());
    let list = |new: Vec<ContactField>, old: &Vec<ContactField>| {
        if new.is_empty() { old.clone() } else { new }
    };
    ContactData {
        display_name: text(card.display_name, &stored.display_name),
        given: text(card.given, &stored.given),
        family: text(card.family, &stored.family),
        org: text(card.org, &stored.org),
        title: text(card.title, &stored.title),
        notes: text(card.notes, &stored.notes),
        birthday: text(card.birthday, &stored.birthday),
        favorite: stored.favorite,
        emails: merged_emails(card.emails, &stored.emails),
        phones: list(card.phones, &stored.phones),
        addresses: list(card.addresses, &stored.addresses),
    }
}

/// Applies `patch` to the stored contact and validates the result, in the
/// caller's transaction so concurrent patches cannot lose each other's
/// changes; also returns the write to queue for a server contact.
pub(crate) fn patch(
    conn: &Connection,
    id: i64,
    patch: ContactPatchDto,
    now: i64,
) -> tagmail_store::Result<(ContactPatched, Option<ContactOp>)> {
    let Some(row) = contacts::contact(conn, id)? else {
        return Ok((ContactPatched::NotFound, None));
    };
    let contact = match validate_contact(patched(&contact_dto(row.clone()), patch)) {
        Ok(contact) => contact,
        Err(resp) => return Ok((ContactPatched::Invalid(resp), None)),
    };
    let (stored, op) = rewrite(conn, &row, data(contact), now)?;
    Ok((ContactPatched::Updated(Box::new(contact_dto(stored))), op))
}

/// Deletes a contact; also returns the delete to queue for a server
/// contact. `false` if it did not exist.
pub(crate) fn delete(
    conn: &Connection,
    id: i64,
) -> tagmail_store::Result<(bool, Option<ContactOp>)> {
    let Some(row) = contacts::contact(conn, id)? else {
        return Ok((false, None));
    };
    let raw = contacts::contact_vcard(conn, id)?.unwrap_or_default();
    let deleted = contacts::delete_contact(conn, id)?;
    let op = (deleted && row.account != contacts::LOCAL_ACCOUNT).then(|| {
        queued(
            &row,
            ContactOpKind::Delete,
            String::from_utf8_lossy(&raw).into_owned(),
            None,
        )
    });
    Ok((deleted, op))
}

/// Imports in one transaction; returns the counts and the writes to queue
/// for server contacts.
pub(crate) fn import(
    conn: &Connection,
    imported: Vec<ContactInput>,
    now: i64,
) -> tagmail_store::Result<(ContactImportResultDto, Vec<ContactOp>)> {
    let mut result = ContactImportResultDto::default();
    let mut ops = Vec::new();
    for contact in imported {
        match import_target(conn, &contact)? {
            Some(existing) => {
                let data = merged(data(contact), &existing.data);
                if data == existing.data {
                    result.skipped += 1;
                    continue;
                }
                ops.extend(rewrite(conn, &existing, data, now)?.1);
                result.updated += 1;
            }
            None => {
                create(conn, contact, now)?;
                result.created += 1;
            }
        }
    }
    Ok((result, ops))
}

/// Accounts that exist, so a queued write never names a removed one.
pub(crate) fn known_accounts(conn: &Connection) -> tagmail_store::Result<HashSet<AccountId>> {
    let mut stmt = conn.prepare_cached("SELECT id FROM account")?;
    let rows = stmt.query_map([], |r| r.get(0).map(AccountId))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The owner's addresses, lower case: identities and account emails.
pub(crate) fn own_addresses(conn: &Connection) -> tagmail_store::Result<HashSet<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT lower(address) FROM identity \
         UNION SELECT lower(email) FROM account WHERE email IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// From, To and Cc of the newest `window` messages (by row id, a proxy for
/// arrival that needs no extra index), aggregated per address.
/// Ids of Junk, Trash and Drafts mailboxes: by special use, else by name
/// as search finds Trash and Junk.
fn unsuggested_mailboxes(conn: &Connection) -> tagmail_store::Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached("SELECT id, name, delimiter, special_use FROM mailbox")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    let mut ids = Vec::new();
    for row in rows {
        let (id, name, delimiter, special) = row?;
        let skip = match special.and_then(|s| s.parse::<SpecialUse>().ok()) {
            Some(u) => matches!(u, SpecialUse::Junk | SpecialUse::Trash | SpecialUse::Drafts),
            None => [JUNK_NAMES, TRASH_NAMES, DRAFTS_NAMES].iter().any(|names| {
                folder_named(
                    names,
                    [(name.as_str(), delimiter_char(delimiter.as_deref()))],
                )
                .is_some()
            }),
        };
        if skip {
            ids.push(id);
        }
    }
    Ok(ids)
}

pub(crate) fn correspondents(
    conn: &Connection,
    window: usize,
    own: &HashSet<String>,
) -> tagmail_store::Result<Vec<Correspondent>> {
    let skipped = unsuggested_mailboxes(conn)?
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    // Messages in Junk, Trash or Drafts, or flagged \Draft, do not count.
    let mut stmt = conn.prepare(&format!(
        "SELECT date, from_json, to_json, cc_json FROM message m \
         WHERE tombstoned_at IS NULL AND NOT EXISTS (\
             SELECT 1 FROM location l WHERE l.message_id = m.id \
             AND (l.mailbox_id IN ({skipped}) OR l.flags & ?2 != 0)) \
         ORDER BY id DESC LIMIT ?1"
    ))?;
    let window = i64::try_from(window).unwrap_or(i64::MAX);
    let draft = i64::from(Flags::DRAFT.bits());
    let rows = stmt.query_map([window, draft], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            [
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ],
        ))
    })?;
    let mut by_email: HashMap<String, Correspondent> = HashMap::new();
    for row in rows {
        let (date, headers) = row?;
        let mut seen = HashSet::new();
        for json in headers.iter().flatten() {
            // Unreadable headers are skipped: suggestions are best effort.
            let Ok(addresses) = serde_json::from_str::<Vec<AddressDto>>(json) else {
                continue;
            };
            for a in addresses {
                let fold = a.email.trim().to_lowercase();
                if fold.is_empty() || own.contains(&fold) || !seen.insert(fold.clone()) {
                    continue;
                }
                let name = a.name.filter(|n| !n.trim().is_empty() && *n != a.email);
                let entry = by_email.entry(fold).or_insert_with(|| Correspondent {
                    name: None,
                    email: a.email.trim().to_owned(),
                    count: 0,
                    last_date: date,
                });
                entry.count += 1;
                entry.last_date = entry.last_date.max(date);
                // Rows come newest first: the first name seen is the latest.
                if entry.name.is_none() {
                    entry.name = name;
                }
            }
        }
    }
    Ok(by_email.into_values().collect())
}
