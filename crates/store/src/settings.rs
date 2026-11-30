//! `config.db` settings every device shares, kept in the `meta` table.

use rusqlite::{Connection, OptionalExtension};

use crate::Result;

const SHOW_HIDDEN_FOLDERS_KEY: &str = "show_hidden_folders";

/// Whether hidden folders (such as `Templates`) are listed; off until a
/// client turned it on.
pub fn show_hidden_folders(conn: &Connection) -> Result<bool> {
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [SHOW_HIDDEN_FOLDERS_KEY],
            |r| r.get(0),
        )
        .optional()?;
    Ok(value.as_deref() == Some("1"))
}

/// False if the setting already was `show`.
pub fn set_show_hidden_folders(conn: &Connection, show: bool) -> Result<bool> {
    if show_hidden_folders(conn)? == show {
        return Ok(false);
    }
    if show {
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, '1') \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [SHOW_HIDDEN_FOLDERS_KEY],
        )?;
    } else {
        conn.execute("DELETE FROM meta WHERE key = ?1", [SHOW_HIDDEN_FOLDERS_KEY])?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConfigDb;

    #[tokio::test]
    async fn hidden_folders_are_off_until_set_and_setting_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let db = ConfigDb::open(&dir.path().join("config.db")).unwrap();
        assert!(!db.read(show_hidden_folders).await.unwrap());
        assert!(
            !db.write(|tx| set_show_hidden_folders(tx, false))
                .await
                .unwrap(),
            "off stays off"
        );
        assert!(
            db.write(|tx| set_show_hidden_folders(tx, true))
                .await
                .unwrap()
        );
        assert!(db.read(show_hidden_folders).await.unwrap());
        assert!(
            !db.write(|tx| set_show_hidden_folders(tx, true))
                .await
                .unwrap(),
            "on stays on"
        );
        assert!(
            db.write(|tx| set_show_hidden_folders(tx, false))
                .await
                .unwrap()
        );
        assert!(!db.read(show_hidden_folders).await.unwrap());
    }
}
