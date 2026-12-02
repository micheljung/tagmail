//! The contacts half of [`crate::sqlite_store::SqliteStore`], shared with
//! the engine: contacts as they show (the CardDAV cache in `cache.db` with
//! the unsettled `contact_op` rows of `config.db` applied), the DTOs of
//! contact ops and address books, the `contact`, `addressbook` and
//! `contact_op` changes, CardDAV settings and recent correspondents.
//!
//! The cache only ever holds what the server sent. A queued write shows
//! through [`view`]: a pending create as a contact with the negative id
//! `-seq`, a pending update as the vCard it writes, a pending delete by
//! hiding the contact; a failed write shows the server copy as `failed` or
//! `conflict` until it is retried or discarded.

use std::collections::{HashMap, HashSet};

use tagmail_core::ops::{DRAFTS_NAMES, JUNK_NAMES, OpState, TRASH_NAMES, folder_named};
use tagmail_core::vcard;
use tagmail_core::{AccountId, ChangeCursor, Flags, SpecialUse};
use tagmail_store::carddav::{
    self, AddressBookPref, CarddavConfig, CarddavStatus, ContactOp, ContactOpKind, Inserted,
};
use tagmail_store::contacts::{self, AddressBookRow, ContactData, ContactField, ContactRow};
use tagmail_store::rusqlite::{Connection, OptionalExtension};
use tagmail_store::search::delimiter_char;
use tagmail_store::{CacheDb, ChangeOp, ConfigDb, Entity, NewChange, Sealed, changes};

use crate::contact_dto::{
    AddressBookDto, CarddavSettingsDto, CarddavStatusDto, ContactDto, ContactFieldDto,
    ContactSyncStateDto,
};
use crate::contacts::{Correspondent, contact_name};
use crate::dto::{AccountStateDto, AddressDto};
use crate::ops_dto::{ContactOpInfoDto, OpDomainDto, OpDto, OpKindDto};
use crate::store::CarddavSettingsUpdate;

fn dto_fields(fields: Vec<ContactField>) -> Vec<ContactFieldDto> {
    fields
        .into_iter()
        .map(|f| ContactFieldDto {
            value: f.value,
            label: f.label,
        })
        .collect()
}

/// What a contact shows and where it comes from.
struct Showing {
    id: i64,
    account: AccountId,
    addressbook_href: String,
    uid: String,
    data: ContactData,
    created_at: i64,
    updated_at: i64,
    state: ContactSyncStateDto,
    op_id: Option<String>,
}

fn dto(s: Showing) -> ContactDto {
    let d = s.data;
    let emails = dto_fields(d.emails);
    ContactDto {
        id: s.id,
        account_id: s.account.0,
        addressbook_href: s.addressbook_href,
        uid: s.uid,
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
        created_at: s.created_at,
        updated_at: s.updated_at,
        sync_state: s.state,
        op_id: s.op_id,
    }
}

/// The fields of the first card in `text`.
fn card_data(text: &str) -> Option<ContactData> {
    vcard::parse(text)
        .into_iter()
        .next()
        .map(|c| ContactData::from_card(&c))
}

/// A contact as [`view`] shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub contact: ContactDto,
    /// The vCard of the queued write it shows; `None` when it shows the
    /// cached copy.
    pub vcard: Option<String>,
}

/// What a set of cached contacts and unsettled ops shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    pub shown: Vec<Shown>,
    /// Cached contacts a queued delete hides.
    pub hidden: Vec<i64>,
}

type Key = (AccountId, String, String);

fn key_of(op: &ContactOp) -> Key {
    (op.account, op.addressbook_href.clone(), op.uid.clone())
}

fn failed_state(op: &ContactOp) -> ContactSyncStateDto {
    if op.conflict_vcard.is_some() {
        ContactSyncStateDto::Conflict
    } else {
        ContactSyncStateDto::Failed
    }
}

fn open(op: &ContactOp) -> bool {
    matches!(op.state, OpState::Pending | OpState::Running)
}

/// A cached contact under its unsettled ops (by seq); the newest decides:
/// a failed one shows the cached copy as failed, an open delete hides it,
/// an open write shows its vCard as pending. `None`: hidden.
fn shown_row(row: ContactRow, ops: &[&ContactOp]) -> Option<Shown> {
    let mut showing = Showing {
        id: row.id,
        account: row.account,
        addressbook_href: row.addressbook_href,
        uid: row.uid,
        data: row.data,
        created_at: row.created_at,
        updated_at: row.updated_at,
        state: ContactSyncStateDto::Synced,
        op_id: None,
    };
    let mut vcard = None;
    match ops.last() {
        None => {}
        Some(failed) if !open(failed) => {
            showing.state = failed_state(failed);
            showing.op_id = Some(failed.op_id.clone());
        }
        Some(latest) => {
            if latest.kind == ContactOpKind::Delete {
                return None;
            }
            showing.state = ContactSyncStateDto::Pending;
            showing.op_id = Some(latest.op_id.clone());
            if let Some(text) = &latest.vcard
                && let Some(data) = card_data(text)
            {
                showing.data = data;
                vcard = Some(text.clone());
            }
        }
    }
    Some(Shown {
        contact: dto(showing),
        vcard,
    })
}

/// A contact the cache does not hold (a create not on the server yet), by
/// its first op's `-seq`, showing the newest card its ops write; the
/// newest op decides the state. `None` when its ops write no card or an
/// open delete is the newest.
fn shown_new(ops: &[&ContactOp]) -> Option<Shown> {
    let first = ops.first()?;
    if ops
        .last()
        .is_some_and(|o| open(o) && o.kind == ContactOpKind::Delete)
    {
        return None;
    }
    let writer = ops
        .iter()
        .rev()
        .find(|o| o.kind != ContactOpKind::Delete && o.vcard.is_some())?;
    let text = writer.vcard.clone().unwrap_or_default();
    let data = card_data(&text)?;
    let newest = ops.last().unwrap_or(first);
    let (state, op_id) = if open(newest) {
        (ContactSyncStateDto::Pending, newest.op_id.clone())
    } else {
        (failed_state(newest), newest.op_id.clone())
    };
    Some(Shown {
        contact: dto(Showing {
            id: -first.seq,
            account: first.account,
            addressbook_href: first.addressbook_href.clone(),
            uid: first.uid.clone(),
            data,
            created_at: first.created_at,
            updated_at: writer.created_at,
            state,
            op_id: Some(op_id),
        }),
        vcard: Some(text),
    })
}

/// What `rows` (cached contacts) show under `ops` (unsettled ops, by seq);
/// ops of contacts the cache does not hold show as new contacts.
pub fn view(rows: Vec<ContactRow>, ops: &[ContactOp]) -> View {
    let mut by_key: HashMap<Key, Vec<&ContactOp>> = HashMap::new();
    for op in ops {
        by_key.entry(key_of(op)).or_default().push(op);
    }
    let mut cached = HashSet::new();
    let mut view = View::default();
    for row in rows {
        let key = (row.account, row.addressbook_href.clone(), row.uid.clone());
        let id = row.id;
        let of_row = by_key.get(&key).map(Vec::as_slice).unwrap_or_default();
        match shown_row(row, of_row) {
            Some(shown) => view.shown.push(shown),
            None => view.hidden.push(id),
        }
        cached.insert(key);
    }
    let mut fresh: Vec<(&Key, &Vec<&ContactOp>)> = by_key
        .iter()
        .filter(|(key, _)| !cached.contains(*key))
        .collect();
    fresh.sort_by_key(|(_, ops)| ops.first().map(|o| o.seq));
    view.shown
        .extend(fresh.into_iter().filter_map(|(_, ops)| shown_new(ops)));
    view
}

/// The cached copies of the contact `uid` in an address book.
pub fn rows_of(
    cache: &Connection,
    account: AccountId,
    book: &str,
    uid: &str,
) -> tagmail_store::Result<Vec<ContactRow>> {
    Ok(contacts::contacts_by_uid(cache, uid)?
        .into_iter()
        .filter(|r| r.account == account && r.addressbook_href == book)
        .collect())
}

/// The `contact` change of a cached contact under `ops` (the unsettled ops
/// of its account): its DTO, or `None` while a queued delete hides it.
pub fn payload(row: &ContactRow, ops: &[ContactOp]) -> Option<String> {
    let of_row: Vec<&ContactOp> = ops
        .iter()
        .filter(|o| {
            o.account == row.account
                && o.addressbook_href == row.addressbook_href
                && o.uid == row.uid
        })
        .collect();
    let shown = shown_row(row.clone(), &of_row)?;
    Some(serde_json::to_string(&shown.contact).expect("DTOs serialize infallibly"))
}

fn op_kind(kind: ContactOpKind) -> OpKindDto {
    match kind {
        ContactOpKind::Create => OpKindDto::ContactCreate,
        ContactOpKind::Update => OpKindDto::ContactUpdate,
        ContactOpKind::Delete => OpKindDto::ContactDelete,
    }
}

/// A contact op as `/api/ops` and the `contact_op` change carry it.
pub fn op_dto(op: &ContactOp) -> OpDto {
    let name = [&op.vcard, &op.base_vcard]
        .into_iter()
        .flatten()
        .find_map(|text| card_data(text))
        .map(|d| d.name())
        .filter(|n| !n.is_empty());
    OpDto {
        op_id: op.op_id.clone(),
        seq: op.seq,
        account_id: op.account.0,
        kind: op_kind(op.kind),
        status: op.state.into(),
        error: op.error.clone(),
        attempts: op.attempts,
        thread_ids: Vec::new(),
        label: None,
        mailbox_id: None,
        created_at: op.created_at,
        domain: OpDomainDto::Contact,
        calendar: None,
        contact: Some(ContactOpInfoDto {
            addressbook_href: op.addressbook_href.clone(),
            uid: op.uid.clone(),
            name,
            conflict: op.state == OpState::Failed && op.conflict_vcard.is_some(),
        }),
    }
}

pub fn addressbook_dto(
    row: &AddressBookRow,
    pref: Option<&AddressBookPref>,
    default: Option<&String>,
) -> AddressBookDto {
    AddressBookDto {
        id: row.id,
        account_id: row.account.0,
        href: row.href.clone(),
        display_name: row.display_name.clone(),
        visible: pref.is_none_or(|p| p.visible),
        sort: pref.and_then(|p| p.sort),
        writable: row.writable,
        is_default: default == Some(&row.href),
    }
}

/// The `addressbook` change payload of `row`.
pub fn addressbook_payload(
    row: &AddressBookRow,
    prefs: &HashMap<(AccountId, String), AddressBookPref>,
    defaults: &HashMap<AccountId, String>,
) -> Option<String> {
    let dto = addressbook_dto(
        row,
        prefs.get(&(row.account, row.href.clone())),
        defaults.get(&row.account),
    );
    Some(serde_json::to_string(&dto).expect("DTOs serialize infallibly"))
}

/// The DTOs of `rows`, by account, sort and href.
pub fn addressbooks(
    rows: &[AddressBookRow],
    prefs: &HashMap<(AccountId, String), AddressBookPref>,
    defaults: &HashMap<AccountId, String>,
) -> Vec<AddressBookDto> {
    let mut books: Vec<AddressBookDto> = rows
        .iter()
        .map(|row| {
            addressbook_dto(
                row,
                prefs.get(&(row.account, row.href.clone())),
                defaults.get(&row.account),
            )
        })
        .collect();
    books.sort_by(|a, b| {
        (a.account_id, a.sort.unwrap_or(i64::MAX), &a.href).cmp(&(
            b.account_id,
            b.sort.unwrap_or(i64::MAX),
            &b.href,
        ))
    });
    books
}

/// The `addressbook` upserts of `rows`.
pub fn addressbook_changes(
    rows: &[AddressBookRow],
    prefs: &HashMap<(AccountId, String), AddressBookPref>,
    defaults: &HashMap<AccountId, String>,
) -> Vec<NewChange> {
    rows.iter()
        .map(|row| NewChange {
            entity: Entity::AddressBook,
            entity_id: row.id,
            op: ChangeOp::Upsert,
            payload: addressbook_payload(row, prefs, defaults),
        })
        .collect()
}

fn json(value: &impl serde::Serialize) -> Option<String> {
    Some(serde_json::to_string(value).expect("DTOs serialize infallibly"))
}

/// The changes that tell clients about `touched` ops, each with the row it
/// has now (`None` once it is gone): its `contact_op` change (a delete with
/// its op id once it is gone) and the `contact` changes of the contact it
/// writes. `unsettled` holds the unsettled ops of those contacts.
fn op_changes(
    cache: &Connection,
    touched: &[(ContactOp, Option<ContactOp>)],
    unsettled: &[ContactOp],
) -> tagmail_store::Result<Vec<NewChange>> {
    let mut out = Vec::new();
    let mut keys: Vec<Key> = Vec::new();
    for (op, now) in touched {
        out.push(match now {
            Some(now) => NewChange {
                entity: Entity::ContactOp,
                entity_id: now.seq,
                op: ChangeOp::Upsert,
                payload: json(&op_dto(now)),
            },
            None => NewChange {
                entity: Entity::ContactOp,
                entity_id: op.seq,
                op: ChangeOp::Delete,
                payload: json(&serde_json::json!({ "opId": op.op_id })),
            },
        });
        let key = key_of(op);
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    for key in keys {
        let gone: Vec<&ContactOp> = touched.iter().map(|(op, _)| op).collect();
        out.extend(contact_changes(cache, &key, unsettled, &gone)?);
    }
    Ok(out)
}

/// The `contact` changes of the contact `key` under `unsettled` (its
/// unsettled ops among others): an upsert of what shows, a delete of what
/// a queued delete hides, and a delete of the negative id of each of the
/// `touched` ops' new contact that no longer shows.
fn contact_changes(
    cache: &Connection,
    key: &Key,
    unsettled: &[ContactOp],
    touched: &[&ContactOp],
) -> tagmail_store::Result<Vec<NewChange>> {
    let (account, book, uid) = key;
    let rows = rows_of(cache, *account, book, uid)?;
    let ops: Vec<ContactOp> = unsettled
        .iter()
        .filter(|o| key_of(o) == *key)
        .cloned()
        .collect();
    let cached = !rows.is_empty();
    let view = view(rows, &ops);
    let shown: HashSet<i64> = view.shown.iter().map(|s| s.contact.id).collect();
    let gone_new: Vec<i64> = touched
        .iter()
        .filter(|op| key_of(op) == *key && (op.kind == ContactOpKind::Create || !cached))
        .map(|op| -op.seq)
        .filter(|id| !shown.contains(id))
        .collect();
    let mut out = Vec::new();
    for shown in view.shown {
        out.push(NewChange {
            entity: Entity::Contact,
            entity_id: shown.contact.id,
            op: ChangeOp::Upsert,
            payload: json(&shown.contact),
        });
    }
    for id in view.hidden.into_iter().chain(gone_new) {
        out.push(NewChange {
            entity: Entity::Contact,
            entity_id: id,
            op: ChangeOp::Delete,
            payload: None,
        });
    }
    Ok(out)
}

/// Logs the `contact` changes of the contacts `keys` (account, address
/// book href, UID) as they show now; returns the new head. A writer that
/// built payloads from ops it read earlier calls this when they changed.
pub async fn log_contacts(
    config: &ConfigDb,
    cache: &CacheDb,
    keys: Vec<(AccountId, String, String)>,
) -> tagmail_store::Result<ChangeCursor> {
    let epoch = cache.epoch();
    let unsettled = config.read(|c| carddav::unsettled_ops(c, None)).await?;
    cache
        .write(move |tx| {
            let mut list = Vec::new();
            for key in &keys {
                list.extend(contact_changes(tx, key, &unsettled, &[])?);
            }
            changes::append_all(tx, &list)?;
            changes::head(tx, epoch)
        })
        .await
}

/// What the ops in `ops` are now, to tell whether a payload built from them
/// is still right.
pub fn op_states(ops: &[ContactOp]) -> Vec<(String, OpState)> {
    ops.iter().map(|o| (o.op_id.clone(), o.state)).collect()
}

/// Logs what changed for clients after `touched` ops were queued, ran,
/// were retried or discarded (see [`op_changes`]); returns the new head.
pub async fn log_ops(
    config: &ConfigDb,
    cache: &CacheDb,
    touched: Vec<ContactOp>,
) -> tagmail_store::Result<ChangeCursor> {
    let epoch = cache.epoch();
    let (current, unsettled) = config
        .read(move |c| {
            let mut current = Vec::new();
            let mut unsettled: Vec<ContactOp> = Vec::new();
            for op in touched {
                let key = key_of(&op);
                if !current
                    .iter()
                    .any(|(o, _): &(ContactOp, _)| key_of(o) == key)
                {
                    let (account, book, uid) = &key;
                    unsettled.extend(carddav::unsettled_ops(c, Some((*account, book, uid)))?);
                }
                let now = carddav::load_op(c, &op.op_id)?;
                current.push((op, now));
            }
            Ok((current, unsettled))
        })
        .await?;
    cache
        .write(move |tx| {
            let list = op_changes(tx, &current, &unsettled)?;
            changes::append_all(tx, &list)?;
            changes::head(tx, epoch)
        })
        .await
}

/// Inserts `ops` in one transaction, idempotently by op id; logs the
/// created ones. Returns what each insert did and the new head.
pub async fn queue(
    config: &ConfigDb,
    cache: &CacheDb,
    ops: Vec<ContactOp>,
) -> tagmail_store::Result<(Vec<Inserted>, Option<ChangeCursor>)> {
    let rows = ops.clone();
    let inserted = config
        .write(move |tx| {
            rows.iter()
                .map(|op| carddav::insert_op(tx, op))
                .collect::<tagmail_store::Result<Vec<_>>>()
        })
        .await?;
    let created: Vec<ContactOp> = ops
        .into_iter()
        .zip(&inserted)
        .filter(|(_, i)| **i == Inserted::Created)
        .map(|(op, _)| op)
        .collect();
    let head = if created.is_empty() {
        None
    } else {
        Some(log_ops(config, cache, created).await?)
    };
    Ok((inserted, head))
}

pub fn status_dto(s: CarddavStatus) -> CarddavStatusDto {
    match s {
        CarddavStatus::Unconfigured => CarddavStatusDto::Unconfigured,
        CarddavStatus::NeedsConfirmation => CarddavStatusDto::NeedsConfirmation,
        CarddavStatus::Ok => CarddavStatusDto::Ok,
        CarddavStatus::Error => CarddavStatusDto::Error,
    }
}

pub(crate) fn settings_dto(c: &CarddavConfig) -> CarddavSettingsDto {
    CarddavSettingsDto {
        url: c.url.clone(),
        username: c.username.clone(),
        has_password: c.secret.is_some(),
        allow_insecure: c.allow_insecure,
        default_addressbook_href: c.default_addressbook_href.clone(),
        confirmed_host: c.confirmed_host.clone(),
        status: status_dto(c.status),
        last_error: c.last_error.clone(),
    }
}

fn account_status(conn: &Connection, id: AccountId) -> tagmail_store::Result<Option<String>> {
    Ok(conn
        .query_row("SELECT status FROM account WHERE id = ?1", [id.0], |r| {
            r.get(0)
        })
        .optional()?)
}

/// The account's settings, defaults when it has none; `None` without the
/// account.
pub(crate) fn settings(
    conn: &Connection,
    id: AccountId,
) -> tagmail_store::Result<Option<CarddavConfig>> {
    if account_status(conn, id)?.is_none() {
        return Ok(None);
    }
    Ok(Some(carddav::load_carddav(conn, id)?.unwrap_or_default()))
}

/// Applies `update` (password already sealed into `secret`) and saves. A
/// changed URL drops what discovery found; a changed login drops the
/// confirmed host, so the runner sends nothing until discovery confirms it
/// for the new login.
pub(crate) fn save_settings(
    conn: &Connection,
    id: AccountId,
    update: CarddavSettingsUpdate,
    secret: Option<Sealed>,
) -> tagmail_store::Result<Option<CarddavConfig>> {
    let status = account_status(conn, id)?;
    if status.is_none_or(|s| s == AccountStateDto::Deleting.as_str()) {
        return Ok(None);
    }
    let mut config = carddav::load_carddav(conn, id)?.unwrap_or_default();
    if config.url != update.url {
        config = CarddavConfig::default();
    }
    // A confirmed host was confirmed for the login then in use: another
    // login (a new username or password, or none of its own) must be
    // confirmed again by discovery.
    let new_login = config.username != update.username || secret.is_some();
    if new_login && config.confirmed_host.is_some() {
        config.confirmed_host = None;
        config.pending_host = None;
        config.status = CarddavStatus::Unconfigured;
    }
    config.secret = match (&update.username, secret) {
        (None, _) => None,
        (Some(_), Some(sealed)) => Some(sealed),
        (Some(_), None) => config.secret,
    };
    config.url = update.url;
    config.username = update.username;
    config.allow_insecure = update.allow_insecure;
    config.default_addressbook_href = update.default_addressbook_href;
    carddav::save_carddav(conn, id, &config)?;
    Ok(Some(config))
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
