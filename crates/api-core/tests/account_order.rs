//! The owner's account display order.
#![cfg(feature = "sqlite")]

use tagmail_api_core::dto::{AuthMethod, TlsMode};
use tagmail_api_core::sqlite_store::SqliteStore;
use tagmail_api_core::{NewAccount, Secret, Store};
use tagmail_core::AccountId;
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

async fn add(store: &SqliteStore, name: &str) -> AccountId {
    store
        .create_account(NewAccount {
            name: name.into(),
            imap_host: "imap.example.com".into(),
            imap_port: 993,
            imap_tls: TlsMode::Tls,
            smtp_host: "smtp.example.com".into(),
            smtp_port: 465,
            smtp_tls: TlsMode::Tls,
            username: format!("{name}@example.com"),
            password: Secret::new("pw".into()),
            auth_method: AuthMethod::Password,
            max_connections: 2,
            email: format!("{name}@example.com"),
            display_name: None,
        })
        .await
        .unwrap()
}

async fn names(store: &SqliteStore) -> Vec<String> {
    let full = store.accounts_full().await.unwrap();
    let full: Vec<String> = full.into_iter().map(|a| a.name).collect();
    let status = store.accounts().await.unwrap();
    let status: Vec<String> = status.into_iter().map(|a| a.name).collect();
    assert_eq!(full, status);
    full
}

#[tokio::test]
async fn the_order_is_stored_and_new_accounts_go_last() {
    let dir = TempDir::new().unwrap();
    let store = store(&dir).await;
    let a = add(&store, "a").await;
    let b = add(&store, "b").await;
    let c = add(&store, "c").await;

    assert!(store.reorder_accounts(vec![c, a, b]).await.unwrap());
    assert_eq!(names(&store).await, ["c", "a", "b"]);

    add(&store, "d").await;
    assert_eq!(names(&store).await, ["c", "a", "b", "d"]);
}

#[tokio::test]
async fn an_order_must_name_every_account_once() {
    let dir = TempDir::new().unwrap();
    let store = store(&dir).await;
    let a = add(&store, "a").await;
    let b = add(&store, "b").await;

    for ids in [
        vec![b],
        vec![b, a, a],
        vec![b, b],
        vec![b, a, AccountId(99)],
    ] {
        assert!(!store.reorder_accounts(ids).await.unwrap());
    }
    assert_eq!(names(&store).await, ["a", "b"]);
}
