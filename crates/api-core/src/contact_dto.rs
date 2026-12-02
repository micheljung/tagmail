//! Contact (address book) DTOs: `/api/contacts` and the `contact` change.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// One email, phone or address; `label` is free text such as `work`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ContactFieldDto {
    pub value: String,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub label: Option<String>,
}

/// A contact, as `GET /api/contacts/{id}` and the `contact` change payload
/// carry it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ContactDto {
    pub id: i64,
    /// The vCard UID.
    pub uid: String,
    /// What lists show: `displayName`, else given and family name, else
    /// the organization, else the first email.
    pub name: String,
    pub display_name: Option<String>,
    pub given: Option<String>,
    pub family: Option<String>,
    pub org: Option<String>,
    pub title: Option<String>,
    pub notes: Option<String>,
    /// `YYYY-MM-DD`, or `--MM-DD` without a year.
    pub birthday: Option<String>,
    pub favorite: bool,
    pub emails: Vec<ContactFieldDto>,
    pub phones: Vec<ContactFieldDto>,
    /// Free-text postal addresses.
    pub addresses: Vec<ContactFieldDto>,
    /// Unix seconds.
    pub created_at: i64,
    pub updated_at: i64,
}

/// `GET /api/contacts?q=`: sorted by `name`, case-insensitively.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ContactsDto {
    pub contacts: Vec<ContactDto>,
}

/// `POST /api/contacts`. A contact needs a name, an organization or an
/// email. Text is trimmed; empty text is absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(optional_fields)]
pub struct NewContactDto {
    pub display_name: Option<String>,
    pub given: Option<String>,
    pub family: Option<String>,
    pub org: Option<String>,
    pub title: Option<String>,
    pub notes: Option<String>,
    pub birthday: Option<String>,
    pub favorite: Option<bool>,
    pub emails: Option<Vec<ContactFieldDto>>,
    pub phones: Option<Vec<ContactFieldDto>>,
    pub addresses: Option<Vec<ContactFieldDto>>,
}

/// `PATCH /api/contacts/{id}`: absent fields stay, `""` clears a text
/// field, a list replaces the stored one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(optional_fields)]
pub struct ContactPatchDto {
    pub display_name: Option<String>,
    pub given: Option<String>,
    pub family: Option<String>,
    pub org: Option<String>,
    pub title: Option<String>,
    pub notes: Option<String>,
    pub birthday: Option<String>,
    pub favorite: Option<bool>,
    pub emails: Option<Vec<ContactFieldDto>>,
    pub phones: Option<Vec<ContactFieldDto>>,
    pub addresses: Option<Vec<ContactFieldDto>>,
}

/// Where a suggestion comes from: a saved contact or recent mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ContactSourceDto {
    Contact,
    Recent,
}

/// One recipient suggestion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ContactSuggestionDto {
    pub name: Option<String>,
    pub email: String,
    /// Set when `source` is `contact`.
    pub contact_id: Option<i64>,
    pub source: ContactSourceDto,
}

/// `GET /api/contacts/suggest?q=&limit=`: contacts first (favorites
/// before others), then frequent recent correspondents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ContactSuggestionsDto {
    pub suggestions: Vec<ContactSuggestionDto>,
}

/// `POST /api/contacts/lookup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContactLookupDto {
    pub emails: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ContactMatchDto {
    pub contact_id: i64,
    /// The contact's `name`.
    pub display_name: String,
}

/// The `POST /api/contacts/lookup` answer: each requested email (as sent)
/// that belongs to a contact, matched case-insensitively.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ContactLookupResultDto(pub BTreeMap<String, ContactMatchDto>);

/// `POST /api/contacts/import`: the text of a `.vcf` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContactImportDto {
    pub vcf: String,
}

/// Cards matching a contact by UID, else by email, update it: what the
/// card has replaces the stored value, the rest (and `favorite`) stays.
/// `skipped` counts cards without a name or email and cards that change
/// nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ContactImportResultDto {
    pub created: u32,
    pub updated: u32,
    pub skipped: u32,
}
