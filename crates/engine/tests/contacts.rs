//! Contacts against a real CardDAV server (Radicale or Stalwart, whose
//! `user2` no other test uses for DAV): discovery from a manual URL with a
//! CardDAV login, the sync of a card Tagmail did not write, and create,
//! merged update and delete ops with their preconditions, and the same
//! writes through `/api/contacts`.
//! `cargo test -p tagmail-engine --features carddav-tests --test contacts`;
//! `TAGMAIL_CALDAV_ADDR` overrides the server (default Radicale's port).
#![cfg(feature = "carddav-tests")]

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tagmail_api_core::sqlite_store::SqliteStore;
use tagmail_api_core::{Api, ChangeFeed, Method, Request};
use tagmail_core::ops::OpState;
use tagmail_core::{AccountId, vcard};
use tagmail_engine::{Engine, EngineConfig, ImapConnectorFactory, Stores};
use tagmail_store::carddav::{self, CarddavConfig, CarddavStatus, ContactOp, ContactOpKind};
use tagmail_store::contacts::{self, ContactRow};
use tagmail_store::rusqlite::params;
use tagmail_store::{BlobStore, CacheDb, ConfigDb, MasterKey, Vault};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const ACCOUNT: AccountId = AccountId(1);
const USER: &str = "user2";
const PASSWORD: &str = "pass2";
const BOOK: &str = "tagmail-engine-contacts/";
const STEP: Duration = Duration::from_millis(50);
const TRIES: usize = 400;
const MKCOL: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:mkcol xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav"><d:set><d:prop><d:resourcetype><d:collection/><card:addressbook/></d:resourcetype></d:prop></d:set></d:mkcol>"#;

fn addr() -> String {
    std::env::var("TAGMAIL_CALDAV_ADDR").unwrap_or_else(|_| "127.0.0.1:10232".to_owned())
}

/// One plain-http request as `user2`: the status and body.
async fn raw(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr()).await.expect("CardDAV server");
    let auth = STANDARD.encode(format!("{USER}:{PASSWORD}"));
    // Stalwart answers 404 to a literal `@` in a resource name.
    let path = path.replace('@', "%40");
    let mut request = format!(
        "{method} {path} HTTP/1.0\r\nHost: carddav\r\nAuthorization: Basic {auth}\r\n\
         Content-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8_lossy(&response).into_owned();
    let (head, body) = response.split_once("\r\n\r\n").expect("HTTP response");
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("status code");
    (status, body.to_owned())
}

fn card(uid: &str, name: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nN:{name};;;;\r\n\
         item1.EMAIL;TYPE=INTERNET:{uid}\r\nitem1.X-ABLabel:Club\r\n\
         PHOTO;ENCODING=b;TYPE=JPEG:AAAA\r\nEND:VCARD\r\n"
    )
}

struct Running {
    engine: Engine,
    config: Arc<ConfigDb>,
    cache: Arc<CacheDb>,
    _dir: TempDir,
}

async fn running() -> Running {
    let dir = TempDir::new().unwrap();
    let config = Arc::new(ConfigDb::open(&dir.path().join("config.db")).unwrap());
    let cache = Arc::new(CacheDb::open(&dir.path().join("cache.db")).unwrap());
    let blobs = Arc::new(BlobStore::open(&dir.path().join("blobs")).unwrap());
    let (vault, _) = Vault::create(&MasterKey::generate()).unwrap();
    let imap = vault.seal(ACCOUNT, "unused").unwrap();
    let secret = vault.seal_carddav(ACCOUNT, PASSWORD).unwrap();
    let host = addr().split(':').next().unwrap().to_owned();
    let url = format!("http://{}/", addr());
    config
        .write(move |tx| {
            tx.execute(
                "INSERT INTO account (id, name, imap_host, imap_port, imap_tls, smtp_host, \
                 smtp_port, smtp_tls, username, secret_ct, secret_nonce, email) \
                 VALUES (?1, 'a', ?2, 993, 'tls', 'smtp', 465, 'tls', ?3, ?4, ?5, ?3)",
                params![ACCOUNT.0, host, USER, imap.ciphertext, imap.nonce],
            )?;
            carddav::save_carddav(
                tx,
                ACCOUNT,
                &CarddavConfig {
                    url: Some(url),
                    allow_insecure: true,
                    username: Some(USER.to_owned()),
                    secret: Some(secret),
                    ..CarddavConfig::default()
                },
            )
        })
        .await
        .unwrap();
    let feed = Arc::new(ChangeFeed::new(cache.head().await.unwrap()));
    let stores = Stores {
        config: config.clone(),
        vault: Arc::new(vault),
        cache: cache.clone(),
        blobs,
        feed,
        uploads: dir.path().join("uploads"),
        outbox: dir.path().join("outbox"),
    };
    let engine = Engine::new(
        stores,
        ImapConnectorFactory::default(),
        EngineConfig::default(),
    );
    engine
        .start_contacts_with(tagmail_dav::DiscoveryEnv::system())
        .unwrap();
    Running {
        engine,
        config,
        cache,
        _dir: dir,
    }
}

impl Running {
    async fn cached(&self, uid: &str) -> Option<ContactRow> {
        let uid = uid.to_owned();
        self.cache
            .read(move |c| contacts::contacts_by_uid(c, &uid))
            .await
            .unwrap()
            .pop()
    }

    async fn eventually_cached(
        &self,
        uid: &str,
        check: impl Fn(&ContactRow) -> bool,
    ) -> ContactRow {
        for _ in 0..TRIES {
            if let Some(row) = self.cached(uid).await.filter(|r| check(r)) {
                return row;
            }
            self.engine.wake_contacts();
            tokio::time::sleep(STEP).await;
        }
        panic!(
            "{uid} never cached as expected: {:?}",
            self.cached(uid).await
        );
    }

    async fn vcard(&self, row: &ContactRow) -> String {
        let id = row.id;
        let raw = self
            .cache
            .read(move |c| contacts::contact_vcard(c, id))
            .await
            .unwrap()
            .unwrap();
        String::from_utf8(raw).unwrap()
    }

    async fn run(&self, op: ContactOp) -> ContactOp {
        let op_id = op.op_id.clone();
        self.engine.submit_contact_op(op).await.unwrap();
        for _ in 0..TRIES {
            let id = op_id.clone();
            let op = self
                .config
                .read(move |c| carddav::load_op(c, &id))
                .await
                .unwrap()
                .unwrap();
            if !op.state.is_open() {
                return op;
            }
            tokio::time::sleep(STEP).await;
        }
        panic!("op {op_id} never finished");
    }

    /// The API over the same databases, with the engine behind it.
    async fn api(&self) -> Api<SqliteStore> {
        let dir = self._dir.path().to_owned();
        let (config, cache, blobs) = tokio::task::spawn_blocking(move || {
            (
                ConfigDb::open(&dir.join("config.db")).unwrap(),
                CacheDb::open(&dir.join("cache.db")).unwrap(),
                BlobStore::open(&dir.join("blobs")).unwrap(),
            )
        })
        .await
        .unwrap();
        let store = SqliteStore::open(config, cache, blobs, &MasterKey::generate())
            .await
            .unwrap();
        let engine = Arc::new(self.engine.clone());
        Api::new(Arc::new(store), None)
            .with_contacts(engine.clone())
            .with_writes(engine)
    }

    fn op(&self, op_id: &str, book: &str, uid: &str, kind: ContactOpKind) -> ContactOp {
        ContactOp::new(
            op_id.to_owned(),
            self.engine.next_contact_op_seq(),
            ACCOUNT,
            book.to_owned(),
            uid.to_owned(),
            kind,
            0,
        )
    }
}

async fn call(api: &Api<SqliteStore>, method: Method, path: &str, body: Value) -> (u16, Value) {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let body = if body.is_null() {
        Vec::new()
    } else {
        body.to_string().into_bytes()
    };
    let resp = api
        .handle(Request {
            method,
            path,
            query,
            body: &body,
        })
        .await;
    let json = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    (resp.status, json)
}

/// The listed contact with `uid` once `check` holds for it (`None`: once
/// it is gone).
async fn eventually_listed(
    api: &Api<SqliteStore>,
    uid: &str,
    check: impl Fn(Option<&Value>) -> bool,
) -> Option<Value> {
    for _ in 0..TRIES {
        let (_, list) = call(api, Method::Get, "/api/contacts", Value::Null).await;
        let found = list["contacts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["uid"] == uid)
            .cloned();
        if check(found.as_ref()) {
            return found;
        }
        tokio::time::sleep(STEP).await;
    }
    panic!("{uid} never listed as expected");
}

fn synced(c: Option<&Value>) -> bool {
    c.is_some_and(|c| c["syncState"] == "synced")
}

#[tokio::test]
async fn contacts_round_trip_through_the_server() {
    let r = running().await;
    let found = r.engine.discover_carddav(ACCOUNT, None).await.unwrap();
    assert_eq!(found.status, CarddavStatus::Ok, "{:?}", found.error);
    let home = r
        .config
        .read(|c| carddav::load_carddav(c, ACCOUNT))
        .await
        .unwrap()
        .unwrap()
        .home_url
        .unwrap();
    let home = url::Url::parse(&home).unwrap().path().to_owned();
    let book = format!("{home}{BOOK}");
    raw("DELETE", &book, &[], "").await;
    let (status, body) = raw(
        "MKCOL",
        &book,
        &[("Content-Type", "application/xml; charset=utf-8")],
        MKCOL,
    )
    .await;
    assert!(status < 300, "MKCOL {book}: {status} {body}");
    let seeded = card("seeded@tagmail.test", "Seeded");
    let (status, _) = raw(
        "PUT",
        &format!("{book}seeded.vcf"),
        &[("Content-Type", "text/vcard; charset=utf-8")],
        &seeded,
    )
    .await;
    assert!(status < 300, "seed PUT: {status}");

    // The runner syncs the card another client wrote.
    let row = r.eventually_cached("seeded@tagmail.test", |_| true).await;
    assert_eq!(row.addressbook_href, book);
    assert_eq!(row.data.emails[0].value, "seeded@tagmail.test");

    // An update made over the cached copy merges over a concurrent change.
    let base = r.vcard(&row).await;
    let mut ours = vcard::parse(&base).remove(0);
    ours.title = Some("Engineer".to_owned());
    let concurrent = base.replace("END:VCARD", "NOTE:changed elsewhere\r\nEND:VCARD");
    let (status, _) = raw(
        "PUT",
        &row.href,
        &[("Content-Type", "text/vcard; charset=utf-8")],
        &concurrent,
    )
    .await;
    assert!(status < 300, "concurrent PUT: {status}");
    let update = ContactOp {
        href: Some(row.href.clone()),
        vcard: Some(vcard::patch(&base, &ours)),
        base_vcard: Some(base.clone()),
        if_match: row.etag.clone(),
        ..r.op("update-1", &book, &row.uid, ContactOpKind::Update)
    };
    let done = r.run(update).await;
    assert_eq!(done.state, OpState::Done, "{:?}", done.error);
    let (status, stored) = raw("GET", &row.href, &[], "").await;
    assert_eq!(status, 200);
    // Radicale upper-cases property names; the values are what count.
    let stored = stored.to_ascii_uppercase();
    for kept in [
        "TITLE:ENGINEER",
        "NOTE:CHANGED ELSEWHERE",
        "PHOTO",
        "X-ABLABEL:CLUB",
    ] {
        assert!(stored.contains(kept), "lost {kept:?}: {stored}");
    }
    r.eventually_cached("seeded@tagmail.test", |r| {
        r.data.title.as_deref() == Some("Engineer")
    })
    .await;

    // A create, then its delete.
    let create = ContactOp {
        vcard: Some(card("created@tagmail.test", "Created")),
        ..r.op(
            "create-1",
            &book,
            "created@tagmail.test",
            ContactOpKind::Create,
        )
    };
    let created = r.run(create).await;
    assert_eq!(created.state, OpState::Done, "{:?}", created.error);
    let href = created.href.clone().unwrap();
    assert_eq!(raw("GET", &href, &[], "").await.0, 200);
    let cached = r.eventually_cached("created@tagmail.test", |_| true).await;
    let delete = ContactOp {
        href: Some(href.clone()),
        base_vcard: Some(r.vcard(&cached).await),
        if_match: cached.etag.clone(),
        ..r.op(
            "delete-1",
            &book,
            "created@tagmail.test",
            ContactOpKind::Delete,
        )
    };
    let deleted = r.run(delete).await;
    assert_eq!(deleted.state, OpState::Done, "{:?}", deleted.error);
    assert_eq!(raw("GET", &href, &[], "").await.0, 404);
    assert!(r.cached("created@tagmail.test").await.is_none());

    // The same through the API: queued, pending, then on the server.
    let api = r.api().await;
    let (status, written) = call(
        &api,
        Method::Post,
        "/api/contacts",
        json!({
            "opId": "api-create",
            "accountId": ACCOUNT.0,
            "addressbookHref": book,
            "given": "Api",
            "emails": [{"value": "api@tagmail.test"}],
        }),
    )
    .await;
    assert_eq!(status, 202, "{written}");
    assert_eq!(written["contact"]["syncState"], "pending");
    let uid = written["contact"]["uid"].as_str().unwrap().to_owned();
    let listed = eventually_listed(&api, &uid, synced).await.unwrap();
    let href = format!("{book}{uid}.vcf");
    assert_eq!(raw("GET", &href, &[], "").await.0, 200);
    let path = format!("/api/contacts/{}", listed["id"]);
    let (status, _) = call(
        &api,
        Method::Patch,
        &path,
        json!({"opId": "api-edit", "title": "Via API"}),
    )
    .await;
    assert_eq!(status, 202);
    eventually_listed(&api, &uid, |c| {
        synced(c) && c.is_some_and(|c| c["title"] == "Via API")
    })
    .await;
    let (status, stored) = raw("GET", &href, &[], "").await;
    assert_eq!(status, 200);
    assert!(
        stored.to_ascii_uppercase().contains("TITLE:VIA API"),
        "{stored}"
    );
    let (status, _) = call(
        &api,
        Method::Delete,
        &format!("{path}?opId=api-delete"),
        Value::Null,
    )
    .await;
    assert_eq!(status, 202);
    eventually_listed(&api, &uid, |c| c.is_none()).await;
    for _ in 0..TRIES {
        let (_, op) = call(&api, Method::Get, "/api/ops/api-delete", Value::Null).await;
        if op["status"] == "done" {
            break;
        }
        tokio::time::sleep(STEP).await;
    }
    assert_eq!(raw("GET", &href, &[], "").await.0, 404);

    raw("DELETE", &book, &[], "").await;
    r.engine.shutdown().await;
}
