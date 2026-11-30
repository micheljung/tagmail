//! `auth_method` persistence and the sealed refresh token.
#![cfg(feature = "sqlite")]

use tagmail_api_core::dto::{AccountStateDto, AuthMethod, TlsMode};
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

fn account(auth_method: AuthMethod, secret: &str) -> NewAccount {
    NewAccount {
        name: "Gmail".into(),
        imap_host: "imap.gmail.com".into(),
        imap_port: 993,
        imap_tls: TlsMode::Tls,
        smtp_host: "smtp.gmail.com".into(),
        smtp_port: 465,
        smtp_tls: TlsMode::Tls,
        username: "me@gmail.com".into(),
        password: Secret::new(secret.into()),
        auth_method,
        max_connections: 2,
        email: "me@gmail.com".into(),
        display_name: None,
    }
}

#[tokio::test]
async fn auth_method_round_trips_and_the_token_is_replaced() {
    let dir = TempDir::new().unwrap();
    let store = store(&dir).await;
    let pw = store
        .create_account(account(AuthMethod::Password, "pw"))
        .await
        .unwrap();
    let oauth = store
        .create_account(account(AuthMethod::OauthGoogle, "refresh-1"))
        .await
        .unwrap();

    let all = store.accounts_full().await.unwrap();
    assert_eq!(all[0].auth_method, AuthMethod::Password);
    assert_eq!(all[1].auth_method, AuthMethod::OauthGoogle);
    assert_eq!(all[1].status, AccountStateDto::Active);
    let json = serde_json::to_value(&all[1]).unwrap();
    assert_eq!(json["authMethod"], "oauth_google");
    assert!(!json.to_string().contains("refresh-1"));

    let stored = store.account_settings(oauth).await.unwrap().unwrap();
    assert_eq!(stored.auth_method, AuthMethod::OauthGoogle);
    assert_eq!(stored.password.expose(), "refresh-1");

    assert!(
        store
            .replace_oauth_secret(oauth, &Secret::new("refresh-2".into()))
            .await
            .unwrap()
    );
    assert_eq!(
        store.account_secret(oauth).await.unwrap().expose(),
        "refresh-2"
    );
    // A password account is never overwritten, nor a missing one.
    assert!(
        !store
            .replace_oauth_secret(pw, &Secret::new("x".into()))
            .await
            .unwrap()
    );
    assert!(
        !store
            .replace_oauth_secret(AccountId(99), &Secret::new("x".into()))
            .await
            .unwrap()
    );
    assert_eq!(store.account_secret(pw).await.unwrap().expose(), "pw");
}
