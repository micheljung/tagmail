//! `GET /api/mailboxes` fields the store derives: `path` from the stored
//! personal namespace, `hidden`, the effective `role` and the `messages`
//! count; and the account's namespace and effective archive mode.
#![cfg(feature = "sqlite")]

use tagmail_api_core::dto::{ArchiveModeDto, MailboxRoleDto, TlsMode};
use tagmail_api_core::sqlite_store::SqliteStore;
use tagmail_api_core::{NewAccount, Secret, Store};
use tagmail_store::rusqlite::params;
use tagmail_store::{BlobStore, CacheDb, ConfigDb, MasterKey};
use tempfile::TempDir;

async fn store(dir: &TempDir) -> SqliteStore {
    let config = ConfigDb::open(&dir.path().join("config.db")).unwrap();
    let cache = CacheDb::open(&dir.path().join("cache.db")).unwrap();
    let blobs = BlobStore::open(&dir.path().join("blobs")).unwrap();
    SqliteStore::open(config, cache, blobs, &MasterKey::generate())
        .await
        .unwrap()
}

fn account(name: &str) -> NewAccount {
    NewAccount {
        name: name.into(),
        imap_host: "imap.example.com".into(),
        imap_port: 993,
        imap_tls: TlsMode::Tls,
        smtp_host: "smtp.example.com".into(),
        smtp_port: 465,
        smtp_tls: TlsMode::Tls,
        username: "me".into(),
        password: Secret::new("pw".into()),
        auth_method: Default::default(),
        max_connections: 2,
        email: "me@example.com".into(),
        display_name: None,
    }
}

/// Flags bit of `\Deleted`.
const DELETED: i64 = 16;

/// Account 1 (Horde-like): `INBOX.` namespace, `.` delimiter, no
/// SPECIAL-USE. Account 2 (Dovecot default): namespace `""`, `/`, with
/// `\All`.
async fn seed(store: &SqliteStore) {
    for name in ["Horde", "Dovecot"] {
        store.create_account(account(name)).await.unwrap();
    }
    store
        .config()
        .write(|tx| {
            tx.execute_batch(
                "UPDATE account SET personal_namespace = 'INBOX.' WHERE id = 1;
                 UPDATE account SET personal_namespace = '' WHERE id = 2;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    store
        .cache()
        .write(|tx| {
            for (id, account, name, delim, special) in [
                (1, 1, "INBOX", ".", None),
                (2, 1, "INBOX.Projects.Foo", ".", None),
                (3, 1, "INBOX.Templates", ".", None),
                (4, 1, "INBOX.Trash", ".", None),
                (5, 1, "INBOX.Projects.Templates", ".", None),
                (6, 2, "INBOX", "/", None),
                (7, 2, "INBOX/Projects/Foo", "/", None),
                (8, 2, "All Mail", "/", Some("\\All")),
                (9, 2, "Projects/Foo", "/", None),
            ] {
                tx.execute(
                    "INSERT INTO mailbox (id, account_id, name, delimiter, special_use, \
                     uidvalidity) VALUES (?1, ?2, ?3, ?4, ?5, 1)",
                    params![id, account, name, delim, special],
                )?;
            }
            tx.execute_batch(
                "INSERT INTO thread (id, account_id) VALUES (1, 1);
                 INSERT INTO message (id, account_id, email_id, thread_id, date) VALUES
                     (1, 1, 'g:1', 1, 1), (2, 1, 'g:2', 1, 2), (3, 1, 'g:3', 1, 3);",
            )?;
            for (mailbox, uid, message, flags) in
                [(2, 1, 1, 0), (2, 2, 2, DELETED), (1, 1, 3, 0), (2, 3, 3, 0)]
            {
                tx.execute(
                    "INSERT INTO location (mailbox_id, uid, message_id, flags) \
                     VALUES (?1, ?2, ?3, ?4)",
                    params![mailbox, uid, message, flags],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn mailboxes_carry_path_hidden_role_and_count() {
    let dir = TempDir::new().unwrap();
    let store = store(&dir).await;
    seed(&store).await;

    let got: Vec<_> = store
        .mailboxes()
        .await
        .unwrap()
        .into_iter()
        .map(|m| (m.id, m.path, m.hidden, m.role, m.messages))
        .collect();
    assert_eq!(
        got,
        [
            (1, "INBOX".into(), false, Some(MailboxRoleDto::Inbox), 1),
            (2, "Projects/Foo".into(), false, None, 3),
            (3, "Templates".into(), true, None, 0),
            (4, "Trash".into(), false, Some(MailboxRoleDto::Trash), 0),
            (5, "Projects/Templates".into(), false, None, 0),
            (6, "INBOX".into(), false, Some(MailboxRoleDto::Inbox), 0),
            // `INBOX/Projects/Foo` and `Projects/Foo` would both show as
            // `Projects/Foo`, so both keep their full path.
            (7, "INBOX/Projects/Foo".into(), false, None, 0),
            (8, "All Mail".into(), false, Some(MailboxRoleDto::All), 0),
            (9, "Projects/Foo".into(), false, None, 0),
        ]
    );
    let json = serde_json::to_value(store.mailboxes().await.unwrap()).unwrap();
    assert_eq!(json[3]["role"], "trash");
    assert_eq!(json[3]["specialUse"], serde_json::Value::Null);
}

async fn count(store: &SqliteStore, mailbox: i64) -> u32 {
    store
        .mailboxes()
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.id == mailbox)
        .unwrap()
        .messages
}

async fn paths(store: &SqliteStore) -> Vec<String> {
    store
        .mailboxes()
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.path)
        .collect()
}

#[tokio::test]
async fn a_deleted_message_counts_until_expunged() {
    let dir = TempDir::new().unwrap();
    let store = store(&dir).await;
    seed(&store).await;
    assert_eq!(count(&store, 2).await, 3, "\\Deleted message 2 counts");
    store
        .cache()
        .write(|tx| {
            tx.execute("DELETE FROM location WHERE mailbox_id = 2 AND uid = 2", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(count(&store, 2).await, 2, "expunged");
}

async fn unread(store: &SqliteStore, mailbox: i64) -> u32 {
    store
        .mailboxes()
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.id == mailbox)
        .unwrap()
        .unread
}

#[tokio::test]
async fn unread_counts_threads_per_mailbox_and_ignores_deleted_messages() {
    let dir = TempDir::new().unwrap();
    let store = store(&dir).await;
    seed(&store).await;
    // Mailbox 2 holds two unread messages of one thread and a `\Deleted`
    // one: the thread counts once.
    assert_eq!(unread(&store, 1).await, 1);
    assert_eq!(unread(&store, 2).await, 1);
    assert_eq!(unread(&store, 3).await, 0, "an empty mailbox");
    store
        .cache()
        .write(|tx| {
            tx.execute(
                "UPDATE location SET flags = flags | 1 WHERE mailbox_id = 2",
                [],
            )?;
            tx.execute_batch(
                "INSERT INTO thread (id, account_id) VALUES (2, 1);
                 INSERT INTO message (id, account_id, email_id, thread_id, date)
                     VALUES (4, 1, 'g:4', 2, 4);
                 INSERT INTO location (mailbox_id, uid, message_id, flags)
                     VALUES (2, 4, 4, 0);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(unread(&store, 2).await, 1, "only the new thread is unread");
    assert_eq!(unread(&store, 1).await, 1, "flags are per location");
    let json = serde_json::to_value(store.mailboxes().await.unwrap()).unwrap();
    assert_eq!(json[1]["unread"], 1);
}

#[tokio::test]
async fn a_namespace_of_empty_strips_inbox_like_none() {
    let dir = TempDir::new().unwrap();
    let store = store(&dir).await;
    seed(&store).await;
    store
        .cache()
        .write(|tx| {
            tx.execute("DELETE FROM mailbox WHERE id = 9", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let with_namespaces = paths(&store).await;
    assert_eq!(with_namespaces[6], "Projects/Foo", "\"\" strips INBOX/");
    store
        .config()
        .write(|tx| {
            tx.execute("UPDATE account SET personal_namespace = NULL", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(paths(&store).await, with_namespaces);
}

#[tokio::test]
async fn accounts_carry_namespace_and_effective_archive_mode() {
    let dir = TempDir::new().unwrap();
    let store = store(&dir).await;
    seed(&store).await;
    let accounts = store.accounts_full().await.unwrap();
    assert_eq!(accounts[0].personal_namespace.as_deref(), Some("INBOX."));
    assert_eq!(accounts[0].archive_mode, ArchiveModeDto::MoveArchive);
    assert_eq!(accounts[1].personal_namespace.as_deref(), Some(""));
    assert_eq!(
        accounts[1].archive_mode,
        ArchiveModeDto::MoveAll,
        "\\All decides"
    );
    let json = serde_json::to_value(&accounts[1]).unwrap();
    assert_eq!(json["personalNamespace"], "");
    assert_eq!(json["archiveMode"], "move_all");

    store
        .config()
        .write(|tx| {
            tx.execute(
                "UPDATE account SET archive_mode = 'move_archive' WHERE id = 2",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        store.accounts_full().await.unwrap()[1].archive_mode,
        ArchiveModeDto::MoveArchive,
        "a configured mode wins"
    );
}
