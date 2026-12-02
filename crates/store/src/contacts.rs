//! The address book in `config.db`: `contact` rows with their emails,
//! phones and addresses as JSON, and `contact_email` to find contacts by
//! address.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// One email, phone or address with an optional label such as `work`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactField {
    pub value: String,
    #[serde(default)]
    pub label: Option<String>,
}

/// What the owner edits; validated by the caller.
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactRow {
    pub id: i64,
    pub uid: String,
    pub data: ContactData,
    /// Unix seconds.
    pub created_at: i64,
    pub updated_at: i64,
}

const COLUMNS: &str = "id, uid, display_name, given, family, org, title, notes, birthday, \
     favorite, emails, phones, addresses, created_at, updated_at";

/// A random RFC 4122 version 4 UUID.
const NEW_UID: &str = "lower(hex(randomblob(4)) || '-' || hex(randomblob(2)) || '-4' || \
     substr(hex(randomblob(2)), 2) || '-' || substr('89ab', 1 + (abs(random()) % 4), 1) || \
     substr(hex(randomblob(2)), 2) || '-' || hex(randomblob(6)))";

/// The form `contact_email` indexes: trimmed and lower case.
pub fn fold_email(email: &str) -> String {
    email.trim().to_lowercase()
}

fn fields(id: i64, column: &str, json: &str) -> Result<Vec<ContactField>> {
    serde_json::from_str(json).map_err(|e| Error::Corrupt(format!("contact {id} {column}: {e}")))
}

fn to_json(fields: &[ContactField]) -> String {
    serde_json::to_string(fields).expect("contact fields serialize infallibly")
}

type RawRow = (
    i64,
    String,
    [Option<String>; 7],
    bool,
    [String; 3],
    i64,
    i64,
);

fn raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        [
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
            r.get(8)?,
        ],
        r.get(9)?,
        [r.get(10)?, r.get(11)?, r.get(12)?],
        r.get(13)?,
        r.get(14)?,
    ))
}

fn decode(raw: RawRow) -> Result<ContactRow> {
    let (id, uid, text, favorite, [emails, phones, addresses], created_at, updated_at) = raw;
    let [display_name, given, family, org, title, notes, birthday] = text;
    Ok(ContactRow {
        id,
        uid,
        data: ContactData {
            display_name,
            given,
            family,
            org,
            title,
            notes,
            birthday,
            favorite,
            emails: fields(id, "emails", &emails)?,
            phones: fields(id, "phones", &phones)?,
            addresses: fields(id, "addresses", &addresses)?,
        },
        created_at,
        updated_at,
    })
}

fn select(conn: &Connection, filter: &str, param: &dyn rusqlite::ToSql) -> Result<Vec<ContactRow>> {
    let mut stmt = conn.prepare_cached(&format!("SELECT {COLUMNS} FROM contact {filter}"))?;
    let rows = stmt
        .query_map([param], raw)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter().map(decode).collect()
}

/// Every contact, by id.
pub fn list(conn: &Connection) -> Result<Vec<ContactRow>> {
    select(conn, "WHERE ?1 ORDER BY id", &true)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<ContactRow>> {
    Ok(select(conn, "WHERE id = ?1", &id)?.pop())
}

pub fn by_uid(conn: &Connection, uid: &str) -> Result<Option<ContactRow>> {
    Ok(select(conn, "WHERE uid = ?1", &uid)?.pop())
}

/// The lowest contact id with `email` (any case), if any.
pub fn id_by_email(conn: &Connection, email: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT min(contact_id) FROM contact_email WHERE email_fold = ?1",
            [fold_email(email)],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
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

/// Inserts a contact with `uid`, or a new random one.
pub fn insert(conn: &Connection, uid: Option<&str>, data: &ContactData) -> Result<ContactRow> {
    conn.execute(
        &format!(
            "INSERT INTO contact (uid, display_name, given, family, org, title, notes, birthday, \
             favorite, emails, phones, addresses) \
             VALUES (coalesce(?1, {NEW_UID}), ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"
        ),
        params![
            uid,
            data.display_name,
            data.given,
            data.family,
            data.org,
            data.title,
            data.notes,
            data.birthday,
            data.favorite,
            to_json(&data.emails),
            to_json(&data.phones),
            to_json(&data.addresses),
        ],
    )?;
    let id = conn.last_insert_rowid();
    index_emails(conn, id, &data.emails)?;
    get(conn, id)?.ok_or_else(|| Error::Corrupt(format!("contact {id} vanished")))
}

/// Replaces the contact's data; `None` if it does not exist.
pub fn update(conn: &Connection, id: i64, data: &ContactData) -> Result<Option<ContactRow>> {
    let changed = conn.execute(
        "UPDATE contact SET display_name = ?2, given = ?3, family = ?4, org = ?5, title = ?6, \
         notes = ?7, birthday = ?8, favorite = ?9, emails = ?10, phones = ?11, addresses = ?12, \
         updated_at = unixepoch() WHERE id = ?1",
        params![
            id,
            data.display_name,
            data.given,
            data.family,
            data.org,
            data.title,
            data.notes,
            data.birthday,
            data.favorite,
            to_json(&data.emails),
            to_json(&data.phones),
            to_json(&data.addresses),
        ],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    index_emails(conn, id, &data.emails)?;
    get(conn, id)
}

/// `false` if it did not exist.
pub fn delete(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.execute("DELETE FROM contact WHERE id = ?1", [id])? > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrations::apply(&mut conn, crate::migrations::CONFIG).unwrap();
        conn
    }

    fn email(value: &str) -> ContactField {
        ContactField {
            value: value.to_owned(),
            label: None,
        }
    }

    fn ada() -> ContactData {
        ContactData {
            given: Some("Ada".to_owned()),
            family: Some("Lovelace".to_owned()),
            birthday: Some("1815-12-10".to_owned()),
            favorite: true,
            emails: vec![
                ContactField {
                    value: "Ada@Example.com".to_owned(),
                    label: Some("work".to_owned()),
                },
                email("ada@home.example"),
            ],
            phones: vec![email("+44 20")],
            ..ContactData::default()
        }
    }

    #[test]
    fn insert_get_update_delete() {
        let conn = db();
        let row = insert(&conn, None, &ada()).unwrap();
        assert_eq!(row.data, ada());
        assert_eq!(row.uid.len(), 36, "{}", row.uid);
        assert_eq!(&row.uid[14..15], "4");
        assert_eq!(get(&conn, row.id).unwrap(), Some(row.clone()));
        assert_eq!(by_uid(&conn, &row.uid).unwrap(), Some(row.clone()));

        let other = insert(&conn, Some("fixed-uid"), &ContactData::default()).unwrap();
        assert_eq!(other.uid, "fixed-uid");
        assert_ne!(other.id, row.id);
        assert!(insert(&conn, Some("fixed-uid"), &ContactData::default()).is_err());
        assert_eq!(
            list(&conn)
                .unwrap()
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            [row.id, other.id]
        );

        let changed = ContactData {
            favorite: false,
            emails: vec![email("lovelace@example.org")],
            ..ada()
        };
        let updated = update(&conn, row.id, &changed).unwrap().unwrap();
        assert_eq!(updated.data, changed);
        assert_eq!(updated.uid, row.uid);
        assert_eq!(update(&conn, 999, &changed).unwrap(), None);

        assert!(delete(&conn, row.id).unwrap());
        assert!(!delete(&conn, row.id).unwrap());
        assert_eq!(get(&conn, row.id).unwrap(), None);
        let left: i64 = conn
            .query_row("SELECT count(*) FROM contact_email", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "emails go with the contact");
    }

    #[test]
    fn finds_contacts_by_any_case_of_an_email() {
        let conn = db();
        let row = insert(&conn, None, &ada()).unwrap();
        assert_eq!(id_by_email(&conn, "ada@example.COM").unwrap(), Some(row.id));
        assert_eq!(
            id_by_email(&conn, " ada@home.example ").unwrap(),
            Some(row.id)
        );
        assert_eq!(id_by_email(&conn, "nobody@example.com").unwrap(), None);

        update(
            &conn,
            row.id,
            &ContactData {
                emails: vec![email("new@example.com")],
                ..ada()
            },
        )
        .unwrap();
        assert_eq!(id_by_email(&conn, "ada@example.com").unwrap(), None);
        assert_eq!(id_by_email(&conn, "new@example.com").unwrap(), Some(row.id));
    }

    #[test]
    fn corrupt_json_is_reported() {
        let conn = db();
        let row = insert(&conn, None, &ada()).unwrap();
        conn.execute("UPDATE contact SET phones = 'nope' WHERE id = ?1", [row.id])
            .unwrap();
        assert!(matches!(get(&conn, row.id), Err(Error::Corrupt(_))));
    }
}
