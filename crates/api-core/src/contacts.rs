//! Contacts: validation of `/api/contacts` requests, list search and
//! sorting, recipient suggestions, vCard import and export, and the
//! writes, which are queued as contact ops for the engine to carry to the
//! account's CardDAV server.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use tagmail_core::AccountId;
use tagmail_core::vcard::{self, Card, Typed};

use crate::api::{Api, Response, bad_request, invalid, query_param};
use crate::carddav::{ContactService, ContactWrite, ContactWriteKind};
use crate::compose::valid_address;
use crate::contact_dto::{
    AddressBookDto, ContactDto, ContactFieldDto, ContactImportDto, ContactImportResultDto,
    ContactPatchDto, ContactSourceDto, ContactSuggestionDto, ContactSuggestionsDto,
    ContactWriteDto, ContactsDto, NewContactDto,
};
use crate::routes::RouteId;
use crate::store::{FeatureDisabled, Store, StoreError};
use crate::writes::{Submitted, WriteError, valid_op_id, write_error};

/// Emails, phones or addresses per contact.
pub const MAX_FIELDS: usize = 50;
const MAX_NAME_LEN: usize = 200;
const MAX_NOTES_LEN: usize = 10_000;
const MAX_EMAIL_LEN: usize = 320;
const MAX_PHONE_LEN: usize = 64;
const MAX_ADDRESS_LEN: usize = 1000;
const MAX_LABEL_LEN: usize = 50;
const MAX_UID_LEN: usize = 255;
const MAX_QUERY_LEN: usize = 200;
/// Largest `.vcf` import; `tagmail-server` raises its body limit to match.
pub const MAX_CONTACT_IMPORT: usize = 4 * 1024 * 1024;
const MAX_IMPORTED_CARDS: usize = 10_000;
pub const DEFAULT_SUGGESTIONS: usize = 10;
pub const MAX_SUGGESTIONS: usize = 50;
/// Newest cached messages whose addresses feed suggestions: bounded so a
/// suggestion stays fast on a large cache.
pub const RECENT_WINDOW: usize = 5000;
/// A correspondent's weight halves every this many seconds since the last
/// message.
const RECENCY_HALF_LIFE: f64 = 90.0 * 86_400.0;

/// A validated contact. `uid` is only honoured on import.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactInput {
    pub uid: Option<String>,
    pub display_name: Option<String>,
    pub given: Option<String>,
    pub family: Option<String>,
    pub org: Option<String>,
    pub title: Option<String>,
    pub notes: Option<String>,
    pub birthday: Option<String>,
    pub favorite: bool,
    pub emails: Vec<ContactFieldDto>,
    pub phones: Vec<ContactFieldDto>,
    pub addresses: Vec<ContactFieldDto>,
}

/// What an edit or delete of a cached contact is made over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactSource {
    /// The contact as it shows.
    pub contact: ContactDto,
    /// The vCard it shows: the newest queued write's, else the cached one.
    pub vcard: String,
    /// The cached copy's resource and ETag.
    pub href: String,
    pub etag: Option<String>,
}

/// An address from recent mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Correspondent {
    /// The most recent non-empty display name.
    pub name: Option<String>,
    pub email: String,
    /// Messages with the address in From, To or Cc.
    pub count: u32,
    /// Unix seconds of the newest of them.
    pub last_date: i64,
}

/// What lists show for a contact: the display name, else given and family
/// name, else the organization, else the first email.
pub fn contact_name(
    display_name: Option<&str>,
    given: Option<&str>,
    family: Option<&str>,
    org: Option<&str>,
    emails: &[ContactFieldDto],
) -> String {
    if let Some(name) = display_name {
        return name.to_owned();
    }
    let full: Vec<&str> = [given, family].into_iter().flatten().collect();
    if !full.is_empty() {
        return full.join(" ");
    }
    org.or(emails.first().map(|e| e.value.as_str()))
        .unwrap_or_default()
        .to_owned()
}

impl ContactInput {
    pub fn name(&self) -> String {
        contact_name(
            self.display_name.as_deref(),
            self.given.as_deref(),
            self.family.as_deref(),
            self.org.as_deref(),
            &self.emails,
        )
    }
}

/// Zero-width and bidi control characters: they can make a name or an
/// address look like another one.
fn invisible(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// No control characters. Multi-line text (notes, addresses) may hold
/// newlines and invisible characters, which emoji sequences use; one-line
/// text (names, labels, emails, phones) may not.
fn printable(s: &str, multiline: bool) -> bool {
    s.chars().all(|c| {
        if multiline {
            !c.is_control() || c == '\n'
        } else {
            !c.is_control() && !invisible(c)
        }
    })
}

/// Trimmed; empty is `None`.
fn text(
    field: &str,
    value: Option<String>,
    max: usize,
    newlines: bool,
) -> Result<Option<String>, Response> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.replace("\r\n", "\n");
    let value = value.trim();
    if value.chars().count() > max || !printable(value, newlines) {
        return Err(invalid(
            field,
            format!("at most {max} printable characters"),
        ));
    }
    Ok((!value.is_empty()).then(|| value.to_owned()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldKind {
    Email,
    Phone,
    /// Multi-line.
    Address,
}

/// Trimmed values, empty rows dropped, emails checked and de-duplicated
/// case-insensitively.
fn field_list(
    field: &str,
    list: Option<Vec<ContactFieldDto>>,
    max: usize,
    kind: FieldKind,
) -> Result<Vec<ContactFieldDto>, Response> {
    let email = kind == FieldKind::Email;
    let list = list.unwrap_or_default();
    if list.len() > MAX_FIELDS {
        return Err(invalid(field, format!("at most {MAX_FIELDS} entries")));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let Some(value) = text(field, Some(item.value), max, kind == FieldKind::Address)? else {
            continue;
        };
        if email && !valid_address(&value) {
            return Err(invalid(field, format!("{value:?} is not an email address")));
        }
        if email && !seen.insert(value.to_lowercase()) {
            continue;
        }
        let label = text(field, item.label, MAX_LABEL_LEN, false)?;
        out.push(ContactFieldDto { value, label });
    }
    Ok(out)
}

/// `YYYY-MM-DD` or `--MM-DD`.
fn birthday(value: Option<String>) -> Result<Option<String>, Response> {
    let Some(value) = value.filter(|v| !v.trim().is_empty()) else {
        return Ok(None);
    };
    let value = value.trim();
    match vcard::normalize_birthday(value) {
        Some(b) if b == value => Ok(Some(b)),
        _ => Err(invalid("birthday", "a date as YYYY-MM-DD or --MM-DD")),
    }
}

pub fn validate_contact(dto: NewContactDto) -> Result<ContactInput, Response> {
    let contact = ContactInput {
        uid: None,
        display_name: text("displayName", dto.display_name, MAX_NAME_LEN, false)?,
        given: text("given", dto.given, MAX_NAME_LEN, false)?,
        family: text("family", dto.family, MAX_NAME_LEN, false)?,
        org: text("org", dto.org, MAX_NAME_LEN, false)?,
        title: text("title", dto.title, MAX_NAME_LEN, false)?,
        notes: text("notes", dto.notes, MAX_NOTES_LEN, true)?,
        birthday: birthday(dto.birthday)?,
        favorite: dto.favorite.unwrap_or(false),
        emails: field_list("emails", dto.emails, MAX_EMAIL_LEN, FieldKind::Email)?,
        phones: field_list("phones", dto.phones, MAX_PHONE_LEN, FieldKind::Phone)?,
        addresses: field_list(
            "addresses",
            dto.addresses,
            MAX_ADDRESS_LEN,
            FieldKind::Address,
        )?,
    };
    if contact.name().is_empty() {
        return Err(invalid(
            "displayName",
            "a contact needs a name, an organization or an email",
        ));
    }
    Ok(contact)
}

/// `current` with `patch` applied, as a full contact to validate.
pub fn patched(current: &ContactDto, patch: ContactPatchDto) -> NewContactDto {
    let keep = |new: Option<String>, old: &Option<String>| new.or_else(|| old.clone());
    NewContactDto {
        op_id: None,
        account_id: None,
        addressbook_href: None,
        display_name: keep(patch.display_name, &current.display_name),
        given: keep(patch.given, &current.given),
        family: keep(patch.family, &current.family),
        org: keep(patch.org, &current.org),
        title: keep(patch.title, &current.title),
        notes: keep(patch.notes, &current.notes),
        birthday: keep(patch.birthday, &current.birthday),
        favorite: Some(patch.favorite.unwrap_or(current.favorite)),
        emails: Some(patch.emails.unwrap_or_else(|| current.emails.clone())),
        phones: Some(patch.phones.unwrap_or_else(|| current.phones.clone())),
        addresses: Some(patch.addresses.unwrap_or_else(|| current.addresses.clone())),
    }
}

fn digits(s: &str) -> String {
    s.chars().filter(char::is_ascii_digit).collect()
}

/// Whether `contact` matches the list search `q` (lower case): a substring
/// of its name, organization or an email, or of a phone number's digits.
fn matches_search(contact: &ContactDto, q: &str) -> bool {
    let q_digits = digits(q);
    let text = [
        Some(&contact.name),
        contact.given.as_ref(),
        contact.family.as_ref(),
        contact.org.as_ref(),
    ];
    text.into_iter()
        .flatten()
        .chain(contact.emails.iter().map(|e| &e.value))
        .any(|t| t.to_lowercase().contains(q))
        || (q_digits.len() >= 3
            && contact
                .phones
                .iter()
                .any(|p| digits(&p.value).contains(&q_digits)))
        || contact
            .phones
            .iter()
            .any(|p| p.value.to_lowercase().contains(q))
}

fn sort_key(contact: &ContactDto) -> (String, i64) {
    (contact.name.to_lowercase(), contact.id)
}

/// The contacts matching `q` (all when blank), by name case-insensitively.
pub fn search(mut contacts: Vec<ContactDto>, q: &str) -> Vec<ContactDto> {
    let q = q.trim().to_lowercase();
    if !q.is_empty() {
        contacts.retain(|c| matches_search(c, &q));
    }
    contacts.sort_by_cached_key(sort_key);
    contacts
}

/// 0: the name starts with `q`; 1: a word of the name or the email does;
/// `None`: no match. Blank `q` matches everything at 0.
fn prefix_rank(name: Option<&str>, email: &str, q: &str) -> Option<u8> {
    if q.is_empty() {
        return Some(0);
    }
    let name = name.unwrap_or_default().to_lowercase();
    if name.starts_with(q) {
        return Some(0);
    }
    let word = name
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with(q));
    let email = email.to_lowercase();
    let local_word = email
        .split(['@', '.', '_', '-', '+'])
        .any(|w| w.starts_with(q));
    (word || email.starts_with(q) || local_word).then_some(1)
}

/// How much `c` is worth suggesting at `now`: its message count, halved
/// every [`RECENCY_HALF_LIFE`] since the last message.
fn weight(c: &Correspondent, now: i64) -> f64 {
    let age = (now - c.last_date).max(0) as f64;
    f64::from(c.count) * 0.5f64.powf(age / RECENCY_HALF_LIFE)
}

/// Recipient suggestions for `q`: contact emails first (favorites, then
/// name-prefix matches, then by how often they were mailed, then by name),
/// then recent correspondents that are not contacts, by weight.
pub fn suggest(
    contacts: &[ContactDto],
    recent: &[Correspondent],
    q: &str,
    limit: usize,
    now: i64,
) -> Vec<ContactSuggestionDto> {
    let q = q.trim().to_lowercase();
    let weights: HashMap<String, f64> = recent
        .iter()
        .map(|c| (c.email.to_lowercase(), weight(c, now)))
        .collect();
    let mut saved: Vec<(bool, u8, f64, String, ContactSuggestionDto)> = Vec::new();
    let mut known = HashSet::new();
    for contact in contacts {
        for email in &contact.emails {
            let fold = email.value.to_lowercase();
            known.insert(fold.clone());
            let Some(rank) = prefix_rank(Some(&contact.name), &email.value, &q) else {
                continue;
            };
            saved.push((
                !contact.favorite,
                rank,
                -weights.get(&fold).copied().unwrap_or(0.0),
                contact.name.to_lowercase(),
                ContactSuggestionDto {
                    name: Some(contact.name.clone()),
                    email: email.value.clone(),
                    contact_id: Some(contact.id),
                    source: ContactSourceDto::Contact,
                },
            ));
        }
    }
    saved.sort_by(|a, b| {
        (a.0, a.1)
            .cmp(&(b.0, b.1))
            .then(a.2.total_cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.4.email.cmp(&b.4.email))
    });
    let mut others: Vec<(u8, f64, &Correspondent)> = recent
        .iter()
        .filter(|c| !known.contains(&c.email.to_lowercase()))
        .filter_map(|c| {
            Some((
                prefix_rank(c.name.as_deref(), &c.email, &q)?,
                weight(c, now),
                c,
            ))
        })
        .collect();
    others.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(b.1.total_cmp(&a.1))
            .then(b.2.last_date.cmp(&a.2.last_date))
            .then_with(|| a.2.email.cmp(&b.2.email))
    });
    saved
        .into_iter()
        .map(|s| s.4)
        .chain(others.into_iter().map(|(_, _, c)| ContactSuggestionDto {
            name: c.name.clone(),
            email: c.email.clone(),
            contact_id: None,
            source: ContactSourceDto::Recent,
        }))
        .take(limit)
        .collect()
}

fn typed(fields: &[ContactFieldDto]) -> Vec<Typed> {
    fields
        .iter()
        .map(|f| Typed {
            value: f.value.clone(),
            label: f.label.clone(),
        })
        .collect()
}

fn untyped(fields: Vec<Typed>) -> Vec<ContactFieldDto> {
    fields
        .into_iter()
        .map(|t| ContactFieldDto {
            value: t.value,
            label: t.label,
        })
        .collect()
}

/// The card holding `contact` under `uid`; `FN` is the name lists show.
pub fn input_card(contact: &ContactInput, uid: &str) -> Card {
    let name = contact.name();
    Card {
        uid: Some(uid.to_owned()),
        formatted_name: (!name.is_empty()).then_some(name),
        given: contact.given.clone(),
        family: contact.family.clone(),
        org: contact.org.clone(),
        title: contact.title.clone(),
        note: contact.notes.clone(),
        birthday: contact.birthday.clone(),
        emails: typed(&contact.emails),
        phones: typed(&contact.phones),
        addresses: typed(&contact.addresses),
        favorite: contact.favorite,
    }
}

/// The fields of a shown contact as an input.
fn shown_input(contact: &ContactDto) -> ContactInput {
    ContactInput {
        uid: Some(contact.uid.clone()),
        display_name: contact.display_name.clone(),
        given: contact.given.clone(),
        family: contact.family.clone(),
        org: contact.org.clone(),
        title: contact.title.clone(),
        notes: contact.notes.clone(),
        birthday: contact.birthday.clone(),
        favorite: contact.favorite,
        emails: contact.emails.clone(),
        phones: contact.phones.clone(),
        addresses: contact.addresses.clone(),
    }
}

/// The stored entries, then the card's that are new (compared by `key`), at
/// most [`MAX_FIELDS`]: an import never loses an entry the contact had.
fn merged_fields(
    card: Vec<ContactFieldDto>,
    stored: &[ContactFieldDto],
    key: fn(&str) -> String,
) -> Vec<ContactFieldDto> {
    let mut seen: HashSet<String> = stored.iter().map(|f| key(&f.value)).collect();
    let mut fields = stored.to_vec();
    for field in card {
        if fields.len() >= MAX_FIELDS {
            break;
        }
        if seen.insert(key(&field.value)) {
            fields.push(field);
        }
    }
    fields
}

/// An email compared case-insensitively.
fn email_key(value: &str) -> String {
    value.to_lowercase()
}

/// A phone number compared by its digits, letters and `+` only, so that
/// `+41 22 1` and `+41221` are the same number.
fn phone_key(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '+')
        .flat_map(char::to_lowercase)
        .collect()
}

/// Text compared case-insensitively with whitespace collapsed.
fn text_key(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// An imported card over a stored contact: what the card has replaces the
/// stored text value; emails, phones and addresses are added to the stored
/// ones; what it lacks stays, and so do `favorite` and the UID.
fn merged(card: ContactInput, stored: &ContactInput) -> ContactInput {
    let text = |new: Option<String>, old: &Option<String>| new.or_else(|| old.clone());
    ContactInput {
        uid: stored.uid.clone(),
        display_name: text(card.display_name, &stored.display_name),
        given: text(card.given, &stored.given),
        family: text(card.family, &stored.family),
        org: text(card.org, &stored.org),
        title: text(card.title, &stored.title),
        notes: text(card.notes, &stored.notes),
        birthday: text(card.birthday, &stored.birthday),
        favorite: stored.favorite,
        emails: merged_fields(card.emails, &stored.emails, email_key),
        phones: merged_fields(card.phones, &stored.phones, phone_key),
        addresses: merged_fields(card.addresses, &stored.addresses, text_key),
    }
}

/// Whether `contact` is the one an imported `card` updates: the same UID,
/// else a shared email and names that agree, so that a card for John at a
/// shared family address does not overwrite Jane.
fn same_person(card: &ContactInput, contact: &ContactInput) -> bool {
    same_uid(card, contact) || (shares_email(card, contact) && names_agree(card, contact))
}

fn same_uid(card: &ContactInput, contact: &ContactInput) -> bool {
    card.uid.is_some() && card.uid == contact.uid
}

fn shares_email(card: &ContactInput, contact: &ContactInput) -> bool {
    card.emails.iter().any(|e| {
        contact
            .emails
            .iter()
            .any(|c| c.value.eq_ignore_ascii_case(&e.value))
    })
}

/// The names a contact goes by, normalized: the display name, the given and
/// family name in both orders, else the organization.
fn name_keys(contact: &ContactInput) -> Vec<String> {
    let given = contact.given.as_deref().unwrap_or_default();
    let family = contact.family.as_deref().unwrap_or_default();
    let mut keys = vec![
        text_key(contact.display_name.as_deref().unwrap_or_default()),
        text_key(&format!("{given} {family}")),
        text_key(&format!("{family} {given}")),
    ];
    if keys.iter().all(String::is_empty) {
        keys.push(text_key(contact.org.as_deref().unwrap_or_default()));
    }
    keys.retain(|k| !k.is_empty());
    keys
}

/// Whether two contacts that share an email are the same person by name: a
/// side without a name agrees with any, else one name must match.
fn names_agree(card: &ContactInput, contact: &ContactInput) -> bool {
    let (ours, theirs) = (name_keys(card), name_keys(contact));
    ours.is_empty() || theirs.is_empty() || ours.iter().any(|k| theirs.contains(k))
}

/// `n` random bytes as lower-case hex.
fn random_hex(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).expect("the OS random source is available");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A random RFC 4122 version 4 UUID.
fn new_uid() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("the OS random source is available");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// The client's op id, checked, else a new one.
fn op_id_of(op_id: Option<String>) -> Result<String, Response> {
    match op_id {
        Some(id) if valid_op_id(&id) => Ok(id),
        Some(_) => Err(write_error(WriteError::invalid(
            "opId",
            "1 to 64 characters of letters, digits, '-', '_' or '.'",
        ))),
        None => Ok(format!("contact-{}", random_hex(16))),
    }
}

/// A card as a validated contact; `None` when it has no name or email or
/// fails validation. Invalid emails are dropped. `FN` becomes the display
/// name only when it differs from the name the other fields give.
pub fn card_contact(card: Card) -> Option<ContactInput> {
    let emails: Vec<Typed> = card
        .emails
        .into_iter()
        .filter(|e| valid_address(&e.value))
        .collect();
    let dto = NewContactDto {
        given: card.given,
        family: card.family,
        org: card.org,
        title: card.title,
        notes: card.note,
        birthday: card.birthday,
        favorite: card.favorite.then_some(true),
        emails: Some(untyped(emails)),
        phones: Some(untyped(card.phones)),
        addresses: Some(untyped(card.addresses)),
        ..NewContactDto::default()
    };
    let derived = contact_name(
        None,
        dto.given.as_deref(),
        dto.family.as_deref(),
        dto.org.as_deref(),
        dto.emails.as_deref().unwrap_or_default(),
    );
    let display_name = card.formatted_name.filter(|f| *f != derived);
    let mut contact = validate_contact(NewContactDto {
        display_name,
        ..dto
    })
    .ok()?;
    contact.uid = card
        .uid
        .filter(|u| u.len() <= MAX_UID_LEN && printable(u, false));
    Some(contact)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn no_contact() -> Response {
    Response::error(404, "not_found", "no such contact")
}

fn no_addressbook() -> Response {
    Response::error(
        409,
        "no_addressbook",
        "no writable address book; connect an address book first",
    )
}

/// A contact id: a cached contact's, or the negative one of a new contact
/// that is not on the server yet.
fn parse_id(s: &str) -> Option<i64> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|id| *id != 0)
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Response> {
    serde_json::from_slice(body).map_err(|e| bad_request(format!("invalid JSON: {e}")))
}

/// The address book a new contact goes to: `href` of `account`; else the
/// default of `account`, else its first writable one; else the first
/// default of any account, else the first writable one.
fn target_book(
    books: &[AddressBookDto],
    account: Option<i64>,
    href: Option<String>,
) -> Result<(AccountId, String), Response> {
    let pick = |b: &AddressBookDto| (AccountId(b.account_id), b.href.clone());
    match (account, href) {
        (Some(account), Some(href)) => books
            .iter()
            .find(|b| b.account_id == account && b.href == href && b.writable)
            .map(pick)
            .ok_or_else(|| invalid("addressbookHref", "no writable address book of the account")),
        (None, Some(_)) => Err(invalid("accountId", "give accountId with addressbookHref")),
        (account, None) => {
            let mut of = books
                .iter()
                .filter(|b| b.writable && account.is_none_or(|a| b.account_id == a));
            let first = of.clone().next();
            of.find(|b| b.is_default)
                .or(first)
                .map(pick)
                .ok_or_else(no_addressbook)
        }
    }
}

type Served = Result<Response, StoreError>;

impl<S: Store> Api<S> {
    pub(crate) async fn contacts_route(
        &self,
        route: RouteId,
        params: &[&str],
        query: &str,
        body: &[u8],
    ) -> Served {
        let served = match route {
            RouteId::Contacts => self.list_contacts(query).await,
            RouteId::CreateContact => self.create_contact(body).await,
            RouteId::Contact => self.get_contact(params[0]).await,
            RouteId::UpdateContact => self.update_contact(params[0], body).await,
            RouteId::DeleteContact => self.delete_contact(params[0], query).await,
            RouteId::SuggestContacts => self.suggest_contacts(query).await,
            RouteId::ImportContacts => self.import_contacts(body).await,
            RouteId::ExportContacts => self.export_contacts().await,
            _ => unreachable!("not a contact route: {route:?}"),
        };
        match served {
            Err(e) if e.is::<FeatureDisabled>() => Ok(Response::error(
                404,
                "feature_disabled",
                "contacts are not available here",
            )),
            other => other,
        }
    }

    async fn list_contacts(&self, query: &str) -> Served {
        let q = query_param(query, "q").unwrap_or_default();
        if q.chars().count() > MAX_QUERY_LEN {
            return Ok(bad_request(format!(
                "q is at most {MAX_QUERY_LEN} characters"
            )));
        }
        let contacts = search(self.store.contacts().await?, &q);
        let configured = self.store.contacts_configured().await?;
        Ok(Response::json(
            200,
            &ContactsDto {
                contacts,
                configured,
            },
        ))
    }

    async fn get_contact(&self, id: &str) -> Served {
        let Some(id) = parse_id(id) else {
            return Ok(no_contact());
        };
        Ok(match self.store.contact(id).await? {
            Some(contact) => Response::json(200, &contact),
            None => no_contact(),
        })
    }

    /// The answer to an op id sent before: the op and its contact now.
    async fn replay(
        &self,
        service: &dyn ContactService,
        op_id: &str,
    ) -> Result<Option<Response>, StoreError> {
        let op = match service.existing(op_id.to_owned()).await {
            Ok(Some(op)) => op,
            Ok(None) => return Ok(None),
            Err(e) => return Ok(Some(write_error(e))),
        };
        Ok(Some(self.written(200, op).await?))
    }

    /// `{op, contact}` with the contact `op` writes as it shows now.
    async fn written(&self, status: u16, op: crate::ops_dto::OpDto) -> Served {
        let contact = match &op.contact {
            Some(info) if op.kind != crate::ops_dto::OpKindDto::ContactDelete => {
                self.store
                    .contact_by_uid(
                        AccountId(op.account_id),
                        info.addressbook_href.clone(),
                        info.uid.clone(),
                    )
                    .await?
            }
            _ => None,
        };
        Ok(Response::json(status, &ContactWriteDto { op, contact }))
    }

    /// Queues one write; `202` with the op and the contact as it shows.
    async fn queue(&self, service: &dyn ContactService, write: ContactWrite) -> Served {
        let submitted = match service.submit(vec![write]).await {
            Ok(mut submitted) => submitted.pop(),
            Err(e) => return Ok(write_error(e)),
        };
        match submitted {
            Some(Submitted::Created(op)) => self.written(202, op).await,
            Some(Submitted::Existing(op)) => self.written(200, op).await,
            None => Err("the contact service answered no op".into()),
        }
    }

    async fn create_contact(&self, body: &[u8]) -> Served {
        let service = match self.contact_service() {
            Ok(s) => s,
            Err(resp) => return Ok(resp),
        };
        let mut dto: NewContactDto = match parse(body) {
            Ok(dto) => dto,
            Err(resp) => return Ok(resp),
        };
        let op_id = match op_id_of(dto.op_id.take()) {
            Ok(id) => id,
            Err(resp) => return Ok(resp),
        };
        if let Some(resp) = self.replay(service, &op_id).await? {
            return Ok(resp);
        }
        let books = self.store.addressbooks().await?;
        let (account, book) =
            match target_book(&books, dto.account_id.take(), dto.addressbook_href.take()) {
                Ok(target) => target,
                Err(resp) => return Ok(resp),
            };
        let contact = match validate_contact(dto) {
            Ok(contact) => contact,
            Err(resp) => return Ok(resp),
        };
        let uid = new_uid();
        let card = input_card(&contact, &uid);
        let write = ContactWrite {
            op_id,
            account,
            addressbook_href: book,
            href: None,
            uid,
            kind: ContactWriteKind::Create,
            vcard: Some(vcard::serialize(std::slice::from_ref(&card))),
            base_vcard: None,
            if_match: None,
        };
        self.queue(service, write).await
    }

    /// What an edit or delete of `id` is made over, or the error answer.
    async fn source(&self, id: &str) -> Result<Result<ContactSource, Response>, StoreError> {
        let Some(id) = parse_id(id) else {
            return Ok(Err(no_contact()));
        };
        if id < 0 && self.store.contact(id).await?.is_some() {
            return Ok(Err(Response::error(
                409,
                "pending",
                "the contact is not on the server yet; try again when it is saved",
            )));
        }
        Ok(self.store.contact_source(id).await?.ok_or_else(no_contact))
    }

    async fn update_contact(&self, id: &str, body: &[u8]) -> Served {
        let service = match self.contact_service() {
            Ok(s) => s,
            Err(resp) => return Ok(resp),
        };
        let mut patch: ContactPatchDto = match parse(body) {
            Ok(patch) => patch,
            Err(resp) => return Ok(resp),
        };
        let op_id = match op_id_of(patch.op_id.take()) {
            Ok(id) => id,
            Err(resp) => return Ok(resp),
        };
        if let Some(resp) = self.replay(service, &op_id).await? {
            return Ok(resp);
        }
        let source = match self.source(id).await? {
            Ok(source) => source,
            Err(resp) => return Ok(resp),
        };
        let contact = match validate_contact(patched(&source.contact, patch)) {
            Ok(contact) => contact,
            Err(resp) => return Ok(resp),
        };
        let current = &source.contact;
        let card = input_card(&contact, &current.uid);
        let write = ContactWrite {
            op_id,
            account: AccountId(current.account_id),
            addressbook_href: current.addressbook_href.clone(),
            href: Some(source.href.clone()),
            uid: current.uid.clone(),
            kind: ContactWriteKind::Update,
            vcard: Some(vcard::patch(&source.vcard, &card)),
            base_vcard: Some(source.vcard),
            if_match: source.etag,
        };
        self.queue(service, write).await
    }

    async fn delete_contact(&self, id: &str, query: &str) -> Served {
        let service = match self.contact_service() {
            Ok(s) => s,
            Err(resp) => return Ok(resp),
        };
        let op_id = match op_id_of(query_param(query, "opId")) {
            Ok(id) => id,
            Err(resp) => return Ok(resp),
        };
        if let Some(resp) = self.replay(service, &op_id).await? {
            return Ok(resp);
        }
        let source = match self.source(id).await? {
            Ok(source) => source,
            Err(resp) => return Ok(resp),
        };
        let current = &source.contact;
        let write = ContactWrite {
            op_id,
            account: AccountId(current.account_id),
            addressbook_href: current.addressbook_href.clone(),
            href: Some(source.href.clone()),
            uid: current.uid.clone(),
            kind: ContactWriteKind::Delete,
            vcard: None,
            base_vcard: Some(source.vcard),
            if_match: source.etag,
        };
        self.queue(service, write).await
    }

    async fn suggest_contacts(&self, query: &str) -> Served {
        let q = query_param(query, "q").unwrap_or_default();
        if q.chars().count() > MAX_QUERY_LEN {
            return Ok(bad_request(format!(
                "q is at most {MAX_QUERY_LEN} characters"
            )));
        }
        let limit = match query_param(query, "limit") {
            None => DEFAULT_SUGGESTIONS,
            Some(l) => match l.parse::<usize>() {
                Ok(l) if (1..=MAX_SUGGESTIONS).contains(&l) => l,
                _ => return Ok(bad_request(format!("limit must be 1..={MAX_SUGGESTIONS}"))),
            },
        };
        let contacts = self.store.contacts().await?;
        let recent = self.store.recent_correspondents(RECENT_WINDOW).await?;
        let suggestions = suggest(&contacts, &recent, &q, limit, now());
        Ok(Response::json(200, &ContactSuggestionsDto { suggestions }))
    }

    async fn import_contacts(&self, body: &[u8]) -> Served {
        let service = match self.contact_service() {
            Ok(s) => s,
            Err(resp) => return Ok(resp),
        };
        if body.len() > MAX_CONTACT_IMPORT {
            return Ok(Response::error(
                413,
                "too_large",
                format!("at most {} MiB", MAX_CONTACT_IMPORT / 1024 / 1024),
            ));
        }
        let import: ContactImportDto = match parse(body) {
            Ok(import) => import,
            Err(resp) => return Ok(resp),
        };
        let cards = vcard::parse(&import.vcf);
        if cards.is_empty() {
            return Ok(invalid("vcf", "no vCards found"));
        }
        if cards.len() > MAX_IMPORTED_CARDS {
            return Ok(invalid(
                "vcf",
                format!("at most {MAX_IMPORTED_CARDS} vCards"),
            ));
        }
        let total = cards.len();
        let inputs: Vec<ContactInput> = cards.into_iter().filter_map(card_contact).collect();
        let mut result = ContactImportResultDto {
            skipped: u32::try_from(total - inputs.len()).unwrap_or(u32::MAX),
            ..ContactImportResultDto::default()
        };
        let mut cached: Vec<ContactDto> = self
            .store
            .contacts()
            .await?
            .into_iter()
            .filter(|c| c.id > 0)
            .collect();
        cached.sort_by_key(|c| c.id);
        let cached: Vec<(i64, ContactInput)> =
            cached.iter().map(|c| (c.id, shown_input(c))).collect();
        // (cached id, as stored, as imported), and new contacts.
        let mut updates: Vec<(i64, ContactInput, ContactInput)> = Vec::new();
        let mut creates: Vec<ContactInput> = Vec::new();
        for card in inputs {
            let pending = creates.iter().position(|c| same_person(&card, c));
            if let Some(i) = pending {
                let now = merged(card, &creates[i]);
                if now == creates[i] {
                    result.skipped += 1;
                } else {
                    creates[i] = now;
                    result.updated += 1;
                }
                continue;
            }
            let stored = cached
                .iter()
                .find(|(_, c)| same_uid(&card, c))
                .or_else(|| cached.iter().find(|(_, c)| same_person(&card, c)));
            match stored {
                Some((id, stored)) => {
                    let at = match updates.iter().position(|(u, _, _)| u == id) {
                        Some(at) => at,
                        None => {
                            updates.push((*id, stored.clone(), stored.clone()));
                            updates.len() - 1
                        }
                    };
                    let now = merged(card, &updates[at].2);
                    if now == updates[at].2 {
                        result.skipped += 1;
                    } else {
                        updates[at].2 = now;
                        result.updated += 1;
                    }
                }
                None => {
                    let uid = card.uid.clone().unwrap_or_else(new_uid);
                    creates.push(ContactInput {
                        uid: Some(uid),
                        ..card
                    });
                    result.created += 1;
                }
            }
        }
        let target = if creates.is_empty() {
            None
        } else {
            let books = self.store.addressbooks().await?;
            match target_book(&books, import.account_id, import.addressbook_href) {
                Ok(target) => Some(target),
                Err(resp) => return Ok(resp),
            }
        };
        let mut writes = Vec::new();
        for (id, stored, now) in updates {
            if now == stored {
                continue;
            }
            let Some(source) = self.store.contact_source(id).await? else {
                continue;
            };
            let current = &source.contact;
            let card = input_card(&now, &current.uid);
            writes.push(ContactWrite {
                op_id: format!("import-{}", random_hex(16)),
                account: AccountId(current.account_id),
                addressbook_href: current.addressbook_href.clone(),
                href: Some(source.href.clone()),
                uid: current.uid.clone(),
                kind: ContactWriteKind::Update,
                vcard: Some(vcard::patch(&source.vcard, &card)),
                base_vcard: Some(source.vcard),
                if_match: source.etag,
            });
        }
        if let Some((account, book)) = target {
            for contact in creates {
                let uid = contact.uid.clone().unwrap_or_else(new_uid);
                let card = input_card(&contact, &uid);
                writes.push(ContactWrite {
                    op_id: format!("import-{}", random_hex(16)),
                    account,
                    addressbook_href: book.clone(),
                    href: None,
                    uid,
                    kind: ContactWriteKind::Create,
                    vcard: Some(vcard::serialize(std::slice::from_ref(&card))),
                    base_vcard: None,
                    if_match: None,
                });
            }
        }
        result.queued = u32::try_from(writes.len()).unwrap_or(u32::MAX);
        if !writes.is_empty()
            && let Err(e) = service.submit(writes).await
        {
            return Ok(write_error(e));
        }
        tracing::info!(
            created = result.created,
            updated = result.updated,
            skipped = result.skipped,
            queued = result.queued,
            "contacts imported"
        );
        Ok(Response::json(200, &result))
    }

    async fn export_contacts(&self) -> Served {
        let mut text = String::new();
        for card in self.store.contact_vcards().await? {
            text.push_str(&card);
            if !card.ends_with('\n') {
                text.push_str("\r\n");
            }
        }
        let mut resp = Response::new(200, "text/vcard; charset=utf-8", text.into_bytes());
        resp.headers.push((
            "content-disposition",
            "attachment; filename=\"tagmail-contacts.vcf\"".to_owned(),
        ));
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(value: &str) -> ContactFieldDto {
        ContactFieldDto {
            value: value.to_owned(),
            label: None,
        }
    }

    fn dto(id: i64, name: &str, emails: &[&str]) -> ContactDto {
        ContactDto {
            id,
            account_id: 1,
            addressbook_href: "/ab/".to_owned(),
            uid: format!("uid-{id}"),
            name: name.to_owned(),
            display_name: Some(name.to_owned()),
            given: None,
            family: None,
            org: None,
            title: None,
            notes: None,
            birthday: None,
            favorite: false,
            emails: emails.iter().map(|e| field(e)).collect(),
            phones: Vec::new(),
            addresses: Vec::new(),
            created_at: 0,
            updated_at: 0,
            sync_state: crate::contact_dto::ContactSyncStateDto::Synced,
            op_id: None,
        }
    }

    fn recent(name: Option<&str>, email: &str, count: u32, last_date: i64) -> Correspondent {
        Correspondent {
            name: name.map(str::to_owned),
            email: email.to_owned(),
            count,
            last_date,
        }
    }

    fn status(resp: Result<ContactInput, Response>) -> Option<(u16, String)> {
        resp.err().map(|r| {
            let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
            (r.status, body["field"].as_str().unwrap_or("").to_owned())
        })
    }

    #[test]
    fn names_fall_back_in_order() {
        let emails = [field("a@example.com")];
        assert_eq!(
            contact_name(Some("D"), Some("G"), Some("F"), Some("O"), &emails),
            "D"
        );
        assert_eq!(
            contact_name(None, Some("G"), Some("F"), None, &emails),
            "G F"
        );
        assert_eq!(contact_name(None, None, Some("F"), None, &emails), "F");
        assert_eq!(contact_name(None, None, None, Some("O"), &emails), "O");
        assert_eq!(
            contact_name(None, None, None, None, &emails),
            "a@example.com"
        );
        assert_eq!(contact_name(None, None, None, None, &[]), "");
    }

    #[test]
    fn validation_trims_checks_and_dedupes() {
        let contact = validate_contact(NewContactDto {
            given: Some("  Ada ".to_owned()),
            family: Some("".to_owned()),
            notes: Some("line\r\nnext".to_owned()),
            birthday: Some("1815-12-10".to_owned()),
            emails: Some(vec![
                field(" ada@example.com "),
                field("ADA@example.com"),
                field(" "),
            ]),
            addresses: Some(vec![field("1 Street\nTown")]),
            ..NewContactDto::default()
        })
        .unwrap();
        assert_eq!(contact.given.as_deref(), Some("Ada"));
        assert_eq!(contact.family, None);
        assert_eq!(contact.notes.as_deref(), Some("line\nnext"));
        assert_eq!(contact.emails, [field("ada@example.com")]);
        assert_eq!(contact.addresses, [field("1 Street\nTown")]);
        assert!(!contact.favorite);

        let only_email = NewContactDto {
            emails: Some(vec![field("x@example.com")]),
            ..NewContactDto::default()
        };
        assert!(validate_contact(only_email).is_ok());
        let only_org = NewContactDto {
            org: Some("ACME".to_owned()),
            ..NewContactDto::default()
        };
        assert!(validate_contact(only_org).is_ok());
    }

    #[test]
    fn validation_rejects_bad_input() {
        let cases = [
            (NewContactDto::default(), "displayName"),
            (
                NewContactDto {
                    emails: Some(vec![field("not an email")]),
                    ..NewContactDto::default()
                },
                "emails",
            ),
            (
                NewContactDto {
                    given: Some("x".repeat(MAX_NAME_LEN + 1)),
                    ..NewContactDto::default()
                },
                "given",
            ),
            (
                NewContactDto {
                    given: Some("a\nb".to_owned()),
                    ..NewContactDto::default()
                },
                "given",
            ),
            (
                NewContactDto {
                    given: Some("A".to_owned()),
                    phones: Some(vec![field("1\n2")]),
                    ..NewContactDto::default()
                },
                "phones",
            ),
            (
                NewContactDto {
                    given: Some("A".to_owned()),
                    phones: Some((0..=MAX_FIELDS).map(|i| field(&i.to_string())).collect()),
                    ..NewContactDto::default()
                },
                "phones",
            ),
            (
                NewContactDto {
                    given: Some("A".to_owned()),
                    birthday: Some("10.12.1815".to_owned()),
                    ..NewContactDto::default()
                },
                "birthday",
            ),
            (
                NewContactDto {
                    given: Some("A".to_owned()),
                    birthday: Some("18151210".to_owned()),
                    ..NewContactDto::default()
                },
                "birthday",
            ),
            (
                NewContactDto {
                    given: Some("A".to_owned()),
                    birthday: Some("2023-02-29".to_owned()),
                    ..NewContactDto::default()
                },
                "birthday",
            ),
            (
                NewContactDto {
                    family: Some("Evil\u{202E}gpj.exe".to_owned()),
                    ..NewContactDto::default()
                },
                "family",
            ),
            (
                NewContactDto {
                    display_name: Some("Zero\u{200B}Width".to_owned()),
                    ..NewContactDto::default()
                },
                "displayName",
            ),
            (
                NewContactDto {
                    emails: Some(vec![field("a\u{2066}@example.com")]),
                    ..NewContactDto::default()
                },
                "emails",
            ),
            (
                NewContactDto {
                    given: Some("A".to_owned()),
                    emails: Some(vec![ContactFieldDto {
                        value: "a@example.com".to_owned(),
                        label: Some("\u{FEFF}work".to_owned()),
                    }]),
                    ..NewContactDto::default()
                },
                "emails",
            ),
            (
                NewContactDto {
                    given: Some("A".to_owned()),
                    phones: Some(vec![field("+41\u{200E}44")]),
                    ..NewContactDto::default()
                },
                "phones",
            ),
        ];
        for (dto, want) in cases {
            assert_eq!(
                status(validate_contact(dto.clone())),
                Some((422, want.to_owned())),
                "{dto:?}"
            );
        }
    }

    #[test]
    fn notes_keep_emoji_sequences() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
        let contact = validate_contact(NewContactDto {
            given: Some("A".to_owned()),
            notes: Some(format!("family {family}")),
            ..NewContactDto::default()
        })
        .unwrap();
        assert_eq!(contact.notes, Some(format!("family {family}")));
    }

    #[test]
    fn patch_keeps_absent_fields_and_clears_empty_ones() {
        let mut current = dto(1, "Ada", &["ada@example.com"]);
        current.org = Some("Engines".to_owned());
        current.favorite = true;
        let patch = ContactPatchDto {
            org: Some(String::new()),
            title: Some("Countess".to_owned()),
            ..ContactPatchDto::default()
        };
        let contact = validate_contact(patched(&current, patch)).unwrap();
        assert_eq!(contact.display_name.as_deref(), Some("Ada"));
        assert_eq!(contact.org, None);
        assert_eq!(contact.title.as_deref(), Some("Countess"));
        assert!(contact.favorite);
        assert_eq!(contact.emails, current.emails);
    }

    #[test]
    fn search_filters_and_sorts_case_insensitively() {
        let mut bob = dto(1, "bob", &["bob@example.com"]);
        bob.phones = vec![field("+41 (44) 123 45 67")];
        let mut alice = dto(2, "Alice", &["alice@corp.example"]);
        alice.org = Some("Corp".to_owned());
        let zoe = dto(3, "Zoë", &[]);
        let all = vec![zoe.clone(), bob.clone(), alice.clone()];
        let names = |list: Vec<ContactDto>| list.into_iter().map(|c| c.name).collect::<Vec<_>>();
        assert_eq!(names(search(all.clone(), "")), ["Alice", "bob", "Zoë"]);
        assert_eq!(names(search(all.clone(), "CORP")), ["Alice"]);
        assert_eq!(names(search(all.clone(), "example")), ["Alice", "bob"]);
        assert_eq!(names(search(all.clone(), "zoë")), ["Zoë"]);
        assert_eq!(names(search(all.clone(), "4412345")), ["bob"]);
        assert_eq!(names(search(all.clone(), "(44)")), ["bob"]);
        assert!(search(all, "nobody").is_empty());
    }

    #[test]
    fn suggestions_rank_favorites_contacts_then_recent() {
        let now = 1_000_000_000;
        let mut fav = dto(1, "Anna Favorite", &["anna@fav.example"]);
        fav.favorite = true;
        let prefix = dto(2, "Andreas Prefix", &["andreas@example.com"]);
        let word = dto(3, "Bob Anderson", &["bob@example.com"]);
        let other = dto(4, "Carol", &["carol@example.com"]);
        let contacts = vec![word.clone(), other, prefix.clone(), fav.clone()];
        let recents = vec![
            recent(
                Some("Andy Old"),
                "andy@old.example",
                50,
                now - 2 * 365 * 86_400,
            ),
            recent(Some("Ann New"), "ann@new.example", 3, now - 86_400),
            recent(None, "BOB@example.com", 99, now),
            recent(None, "nomatch@example.com", 99, now),
        ];
        let got = suggest(&contacts, &recents, "an", 10, now);
        let emails: Vec<&str> = got.iter().map(|s| s.email.as_str()).collect();
        assert_eq!(
            emails,
            [
                "anna@fav.example",
                "andreas@example.com",
                "bob@example.com",
                "ann@new.example",
                "andy@old.example",
            ]
        );
        assert_eq!(got[0].contact_id, Some(1));
        assert_eq!(got[0].source, ContactSourceDto::Contact);
        assert_eq!(got[3].source, ContactSourceDto::Recent);
        assert_eq!(got[3].contact_id, None);
        assert_eq!(got[3].name.as_deref(), Some("Ann New"));

        assert_eq!(suggest(&contacts, &recents, "an", 2, now).len(), 2);
        let by_email = suggest(&contacts, &recents, "carol@", 10, now);
        assert_eq!(by_email.len(), 1);
        assert_eq!(by_email[0].contact_id, Some(4));
    }

    #[test]
    fn frequent_contacts_rank_above_rare_ones() {
        let now = 1_000_000_000;
        let a = dto(1, "Sam A", &["a@example.com"]);
        let b = dto(2, "Sam B", &["b@example.com"]);
        let recents = vec![recent(None, "b@example.com", 10, now)];
        let got = suggest(&[a, b], &recents, "sam", 10, now);
        assert_eq!(got[0].email, "b@example.com");
        assert_eq!(got.len(), 2, "contacts are not repeated as recent");
    }

    #[test]
    fn blank_query_suggests_everything() {
        let contacts = vec![dto(1, "A", &["a@example.com"])];
        let recents = vec![recent(None, "r@example.com", 1, 0)];
        assert_eq!(suggest(&contacts, &recents, " ", 10, 0).len(), 2);
    }

    #[test]
    fn cards_round_trip_through_contacts() {
        let mut contact = dto(7, "Ada Lovelace", &["ada@example.com"]);
        contact.display_name = None;
        contact.given = Some("Ada".to_owned());
        contact.family = Some("Lovelace".to_owned());
        contact.birthday = Some("--12-10".to_owned());
        contact.phones = vec![ContactFieldDto {
            value: "+44".to_owned(),
            label: Some("cell".to_owned()),
        }];
        let text = vcard::serialize(&[input_card(&shown_input(&contact), &contact.uid)]);
        let input = card_contact(vcard::parse(&text).remove(0)).unwrap();
        assert_eq!(input.uid.as_deref(), Some("uid-7"));
        assert_eq!(input.display_name, None, "FN equal to the derived name");
        assert_eq!(input.given, contact.given);
        assert_eq!(input.birthday, contact.birthday);
        assert_eq!(input.phones, contact.phones);
        assert_eq!(input.emails, contact.emails);

        let email_only = dto(8, "x@example.com", &["x@example.com"]);
        let mut email_only = email_only;
        email_only.display_name = None;
        let text = vcard::serialize(&[input_card(&shown_input(&email_only), &email_only.uid)]);
        let input = card_contact(vcard::parse(&text).remove(0)).unwrap();
        assert_eq!(input.display_name, None);
    }

    #[test]
    fn cards_without_name_or_valid_email_are_skipped() {
        let cards = vcard::parse(
            "BEGIN:VCARD\nEMAIL:not-an-email\nEND:VCARD\n\
             BEGIN:VCARD\nFN:Keeps\nEMAIL:bad\nEMAIL:ok@example.com\nEND:VCARD\n",
        );
        let mut contacts = cards.into_iter().map(card_contact);
        assert_eq!(contacts.next(), Some(None));
        let keeps = contacts.next().unwrap().unwrap();
        assert_eq!(keeps.display_name.as_deref(), Some("Keeps"));
        assert_eq!(keeps.emails, [field("ok@example.com")]);
    }

    #[test]
    fn imports_merge_over_stored_contacts() {
        let mut stored = shown_input(&dto(1, "Ada", &["ada@example.com"]));
        stored.favorite = true;
        stored.phones = vec![field("+1")];
        let card = ContactInput {
            uid: Some("other".to_owned()),
            title: Some("Countess".to_owned()),
            emails: vec![field("ADA@example.com"), field("lovelace@example.com")],
            ..ContactInput::default()
        };
        assert!(shares_email(&card, &stored));
        assert!(!same_uid(&card, &stored));
        let now = merged(card, &stored);
        assert_eq!(now.uid, stored.uid, "the UID stays");
        assert!(now.favorite, "favorite stays");
        assert_eq!(now.title.as_deref(), Some("Countess"));
        assert_eq!(now.phones, stored.phones, "absent lists stay");
        assert_eq!(
            now.emails,
            [field("ada@example.com"), field("lovelace@example.com")]
        );
    }

    #[test]
    fn imports_match_by_email_only_when_the_names_agree() {
        let jane = shown_input(&dto(1, "Jane Doe", &["home@doe.example"]));
        let card = |uid: Option<&str>, name: Option<&str>| ContactInput {
            uid: uid.map(str::to_owned),
            display_name: name.map(str::to_owned),
            emails: vec![field("HOME@doe.example")],
            ..ContactInput::default()
        };
        assert!(
            !same_person(&card(Some("john-1"), Some("John Doe")), &jane),
            "a different person at a shared address"
        );
        assert!(same_person(&card(None, Some(" jane   DOE ")), &jane));
        assert!(
            same_person(&card(None, None), &jane),
            "a card without a name"
        );
        assert!(
            same_person(&card(Some("uid-1"), Some("John Doe")), &jane),
            "the same UID wins over the name"
        );
        let by_parts = ContactInput {
            given: Some("Jane".to_owned()),
            family: Some("Doe".to_owned()),
            ..card(None, None)
        };
        assert!(same_person(&by_parts, &jane), "given and family name");
        let other_mail = ContactInput {
            emails: vec![field("jane@work.example")],
            ..card(None, Some("Jane Doe"))
        };
        assert!(!same_person(&other_mail, &jane), "no shared email");
    }

    #[test]
    fn imports_add_phones_and_addresses_to_the_stored_ones() {
        let mut stored = shown_input(&dto(1, "Ada", &["ada@example.com"]));
        stored.phones = vec![field("+41 11"), field("+44 1")];
        stored.addresses = vec![field("1 Main St")];
        let card = ContactInput {
            display_name: Some("Ada".to_owned()),
            emails: vec![field("ada@example.com")],
            phones: vec![field("+4111"), field("+41 22")],
            addresses: vec![field("1  main st"), field("2 Side Rd")],
            ..ContactInput::default()
        };
        let now = merged(card, &stored);
        assert_eq!(
            now.phones,
            [field("+41 11"), field("+44 1"), field("+41 22")],
            "stored phones stay, new ones are appended"
        );
        assert_eq!(now.addresses, [field("1 Main St"), field("2 Side Rd")]);
    }

    #[test]
    fn new_uids_are_version_4_uuids_and_ids_parse_signed() {
        let uid = new_uid();
        assert_eq!(uid.len(), 36);
        assert_eq!(&uid[14..15], "4");
        assert_ne!(new_uid(), uid);
        assert_eq!(parse_id("12"), Some(12));
        assert_eq!(parse_id("-1700000000000"), Some(-1_700_000_000_000));
        for bad in ["0", "-", "", "+1", "1a", "--1"] {
            assert_eq!(parse_id(bad), None, "{bad}");
        }
        assert!(op_id_of(Some("bad id".to_owned())).is_err());
        assert!(valid_op_id(&op_id_of(None).unwrap()));
    }

    #[test]
    fn new_contacts_go_to_the_default_address_book() {
        let book = |account: i64, href: &str, writable: bool, is_default: bool| AddressBookDto {
            id: 0,
            account_id: account,
            href: href.to_owned(),
            display_name: None,
            visible: true,
            sort: None,
            writable,
            is_default,
        };
        let books = [
            book(1, "/ro/", false, false),
            book(1, "/a/", true, false),
            book(2, "/b/", true, true),
            book(2, "/c/", true, false),
        ];
        let target = |a: Option<i64>, h: Option<&str>| {
            target_book(&books, a, h.map(str::to_owned)).map_err(|r| r.status)
        };
        assert_eq!(target(None, None), Ok((AccountId(2), "/b/".to_owned())));
        assert_eq!(target(Some(1), None), Ok((AccountId(1), "/a/".to_owned())));
        assert_eq!(
            target(Some(2), Some("/c/")),
            Ok((AccountId(2), "/c/".to_owned()))
        );
        assert_eq!(target(Some(1), Some("/ro/")), Err(422));
        assert_eq!(target(None, Some("/a/")), Err(422));
        assert_eq!(target(Some(3), None), Err(409));
        assert_eq!(target_book(&[], None, None).map_err(|r| r.status), Err(409));
    }
}
