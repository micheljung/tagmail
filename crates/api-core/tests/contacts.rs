//! `/api/contacts`, `/api/addressbooks` and `/api/accounts/{id}/carddav`
//! over the server's databases: reads from the CardDAV cache, writes
//! queued as contact ops (a stand-in for the engine runs them), the
//! `contact`, `addressbook` and `contact_op` changes, suggestions and vCard
//! import and export.
#![cfg(feature = "sqlite")]

use std::sync::Arc;

use serde_json::{Value, json};
use tagmail_api_core::sqlite_store::SqliteStore;
use tagmail_api_core::{Api, Method, Request, Response, Store};
use tagmail_core::AccountId;
use tagmail_store::contacts::{ContactData, NewContact};
use tagmail_store::{BlobStore, CacheDb, ConfigDb, MasterKey};
use tempfile::TempDir;

const ACCOUNT: AccountId = AccountId(1);
const BOOK: &str = "/dav/ab/contacts/";

#[cfg(feature = "contacts")]
mod queue {
    //! A [`ContactService`] that queues like the engine and runs ops on
    //! demand ([`land`]) the way the contacts runner does.

    use std::sync::atomic::{AtomicI64, Ordering};

    use tagmail_api_core::contact_dto::CarddavDiscoveryDto;
    use tagmail_api_core::ops_dto::OpDto;
    use tagmail_api_core::sqlite_contacts;
    use tagmail_api_core::{
        BoxFuture, CarddavError, ContactService, ContactWrite, ContactWriteKind, Submitted,
        WriteError, WriteResult,
    };
    use tagmail_core::ops::OpState;
    use tagmail_store::carddav::{self, ContactOp, ContactOpKind, Inserted};
    use tagmail_store::contacts;

    use super::*;

    pub struct Queue {
        pub store: Arc<SqliteStore>,
        seq: AtomicI64,
    }

    impl Queue {
        pub fn new(store: Arc<SqliteStore>) -> Queue {
            Queue {
                store,
                seq: AtomicI64::new(1_000),
            }
        }
    }

    impl ContactService for Queue {
        fn discover(
            &self,
            _account: AccountId,
        ) -> BoxFuture<Result<CarddavDiscoveryDto, CarddavError>> {
            Box::pin(async { Err(CarddavError::Unavailable("offline".into())) })
        }

        fn confirm_host(
            &self,
            _account: AccountId,
            _host: String,
        ) -> BoxFuture<Result<CarddavDiscoveryDto, CarddavError>> {
            Box::pin(async { Err(CarddavError::HostMismatch) })
        }

        fn settings_changed(&self, _account: AccountId) {}

        fn submit(&self, writes: Vec<ContactWrite>) -> BoxFuture<WriteResult<Vec<Submitted>>> {
            let ops: Vec<ContactOp> = writes
                .into_iter()
                .map(|w| ContactOp {
                    href: w.href,
                    vcard: w.vcard,
                    base_vcard: w.base_vcard,
                    if_match: w.if_match,
                    ..ContactOp::new(
                        w.op_id,
                        self.seq.fetch_add(1, Ordering::SeqCst),
                        w.account,
                        w.addressbook_href,
                        w.uid,
                        match w.kind {
                            ContactWriteKind::Create => ContactOpKind::Create,
                            ContactWriteKind::Update => ContactOpKind::Update,
                            ContactWriteKind::Delete => ContactOpKind::Delete,
                        },
                        5,
                    )
                })
                .collect();
            let store = self.store.clone();
            Box::pin(async move {
                let (inserted, _) =
                    sqlite_contacts::queue(store.config(), store.cache(), ops.clone())
                        .await
                        .map_err(WriteError::internal)?;
                ops.iter()
                    .zip(inserted)
                    .map(|(op, i)| match i {
                        Inserted::Created => Ok(Submitted::Created(sqlite_contacts::op_dto(op))),
                        Inserted::Existing(e) => {
                            Ok(Submitted::Existing(sqlite_contacts::op_dto(&e)))
                        }
                        Inserted::OtherDomain => Err(WriteError::Conflict("taken".into())),
                    })
                    .collect()
            })
        }

        fn existing(&self, op_id: String) -> BoxFuture<WriteResult<Option<OpDto>>> {
            let store = self.store.clone();
            Box::pin(async move {
                let op = store
                    .config()
                    .read(move |c| carddav::load_op(c, &op_id))
                    .await
                    .map_err(WriteError::internal)?;
                Ok(op.as_ref().map(sqlite_contacts::op_dto))
            })
        }
    }

    /// Runs every pending op as the server accepting it would: the cache
    /// holds the written card, the op is done.
    pub async fn land(store: &SqliteStore) {
        let ops = store
            .config()
            .read(|c| carddav::unsettled_ops(c, None))
            .await
            .unwrap();
        let mut ran = Vec::new();
        for mut op in ops.into_iter().filter(|o| o.state == OpState::Pending) {
            let href = op
                .href
                .clone()
                .unwrap_or_else(|| format!("{}{}.vcf", op.addressbook_href, op.uid));
            let (account, book, uid, text, kind) = (
                op.account,
                op.addressbook_href.clone(),
                op.uid.clone(),
                op.vcard.clone(),
                op.kind,
            );
            let etag = format!("\"{}\"", op.seq);
            let tag = etag.clone();
            let key = href.clone();
            store
                .cache()
                .write(move |tx| {
                    let book = contacts::addressbook(tx, account, &book)?.unwrap();
                    match kind {
                        ContactOpKind::Delete => {
                            contacts::delete_contacts(tx, book.id, &[key])?;
                        }
                        _ => {
                            let text = text.unwrap();
                            let card = tagmail_core::vcard::parse(&text).remove(0);
                            contacts::put_contact(
                                tx,
                                book.id,
                                &NewContact {
                                    href: key,
                                    etag: Some(tag),
                                    uid,
                                    vcard: text.into_bytes(),
                                    data: ContactData::from_card(&card),
                                },
                                9,
                                |row| sqlite_contacts::payload(row, &[]),
                            )?;
                        }
                    }
                    Ok(())
                })
                .await
                .unwrap();
            op.state = OpState::Done;
            op.href = Some(href);
            op.if_match = Some(etag);
            let saved = op.clone();
            store
                .config()
                .write(move |tx| carddav::save_op_state(tx, &saved))
                .await
                .unwrap();
            ran.push(op);
        }
        sqlite_contacts::log_ops(store.config(), store.cache(), ran)
            .await
            .unwrap();
    }

    /// Fails the op `op_id` as a conflict with the server copy `theirs`.
    pub async fn conflict(store: &SqliteStore, op_id: &str, theirs: &str) {
        let (id, theirs) = (op_id.to_owned(), theirs.to_owned());
        let op = store
            .config()
            .write(move |tx| {
                let mut op = carddav::load_op(tx, &id)?.unwrap();
                op.state = OpState::Failed;
                op.error = Some("conflict".into());
                op.conflict_vcard = Some(theirs);
                op.conflict_etag = Some("\"theirs\"".into());
                carddav::save_op_state(tx, &op)?;
                Ok(op)
            })
            .await
            .unwrap();
        sqlite_contacts::log_ops(store.config(), store.cache(), vec![op])
            .await
            .unwrap();
    }
}

struct Fixture {
    api: Api<SqliteStore>,
    store: Arc<SqliteStore>,
    _dir: TempDir,
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let config = ConfigDb::open(&dir.path().join("config.db")).unwrap();
    let cache = CacheDb::open(&dir.path().join("cache.db")).unwrap();
    let blobs = BlobStore::open(&dir.path().join("blobs")).unwrap();
    let store = Arc::new(
        SqliteStore::open(config, cache, blobs, &MasterKey::generate())
            .await
            .unwrap(),
    );
    #[cfg_attr(not(feature = "contacts"), expect(unused_mut))]
    let mut api = Api::new(store.clone(), None);
    #[cfg(feature = "contacts")]
    {
        api = api.with_contacts(Arc::new(queue::Queue::new(store.clone())));
    }
    store
        .config()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO account (id, name, imap_host, imap_port, imap_tls, smtp_host, \
                 smtp_port, smtp_tls, username, secret_ct, secret_nonce, email) \
                 VALUES (1, 'a', 'h', 993, 'tls', 'h', 465, 'tls', 'u', x'00', x'00', \
                 'me@example.com');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    Fixture {
        api,
        store,
        _dir: dir,
    }
}

/// Account 1 with a discovered address book home holding [`BOOK`], the
/// default for new contacts.
async fn configured() -> Fixture {
    let f = fixture().await;
    f.store
        .config()
        .write(|tx| {
            let config = tagmail_store::carddav::CarddavConfig {
                home_url: Some("https://dav.example.com/dav/ab/".into()),
                confirmed_host: Some("dav.example.com".into()),
                default_addressbook_href: Some(BOOK.into()),
                status: tagmail_store::carddav::CarddavStatus::Ok,
                ..Default::default()
            };
            tagmail_store::carddav::save_carddav(tx, ACCOUNT, &config)
        })
        .await
        .unwrap();
    f.store
        .cache()
        .write(|tx| {
            tagmail_store::contacts::upsert_addressbook(
                tx,
                ACCOUNT,
                BOOK,
                Some("Contacts"),
                true,
                |_| None,
            )?;
            Ok(())
        })
        .await
        .unwrap();
    f
}

/// Caches `raw` as the server's copy at `href`; returns its id.
async fn server_card(store: &SqliteStore, href: &str, raw: &str) -> i64 {
    let (href, raw) = (href.to_owned(), raw.to_owned());
    store
        .cache()
        .write(move |tx| {
            let book = tagmail_store::contacts::addressbook(tx, ACCOUNT, BOOK)?
                .unwrap()
                .id;
            let card = tagmail_core::vcard::parse(&raw).remove(0);
            let row = tagmail_store::contacts::put_contact(
                tx,
                book,
                &NewContact {
                    href,
                    etag: Some("\"e1\"".to_owned()),
                    uid: card.uid.clone().unwrap(),
                    vcard: raw.clone().into_bytes(),
                    data: ContactData::from_card(&card),
                },
                1,
                |_| Some("{}".to_owned()),
            )?;
            Ok(row.id)
        })
        .await
        .unwrap()
}

async fn call(api: &Api<SqliteStore>, method: Method, path: &str, body: Value) -> Response {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let body = if body.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(&body).unwrap()
    };
    api.handle(Request {
        method,
        path,
        query,
        body: &body,
    })
    .await
}

fn json_of(resp: &Response) -> Value {
    serde_json::from_slice(&resp.body).unwrap_or_else(|_| {
        panic!(
            "{} not JSON: {}",
            resp.status,
            String::from_utf8_lossy(&resp.body)
        )
    })
}

async fn get(api: &Api<SqliteStore>, path: &str) -> Value {
    let resp = call(api, Method::Get, path, Value::Null).await;
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    json_of(&resp)
}

fn names(list: &Value) -> Vec<&str> {
    list["contacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect()
}

async fn changes_since(api: &Api<SqliteStore>, start: &str) -> Vec<Value> {
    let path = format!("/api/changes?since={start}&include=contacts");
    get(api, &path).await["changes"].as_array().unwrap().clone()
}

const GRACE: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:srv-1\r\nFN:Grace Hopper\r\n\
     N:Hopper;Grace;;;\r\nitem1.EMAIL;type=INTERNET:grace@example.com\r\n\
     item1.X-ABLabel:Navy\r\nPHOTO;ENCODING=b;TYPE=JPEG:AAAA\r\nEND:VCARD\r\n";

#[tokio::test]
async fn without_carddav_the_list_is_empty_and_unconfigured() {
    let f = fixture().await;
    assert_eq!(
        get(&f.api, "/api/contacts").await,
        json!({ "contacts": [], "configured": false })
    );
    let resp = call(
        &f.api,
        Method::Post,
        "/api/contacts",
        json!({ "given": "Ada" }),
    )
    .await;
    if cfg!(feature = "contacts") {
        assert_eq!(resp.status, 409);
        assert_eq!(json_of(&resp)["error"], "no_addressbook");
        let settings = get(&f.api, "/api/accounts/1/carddav").await;
        assert_eq!(settings["status"], "unconfigured");
        assert_eq!(settings["hasPassword"], false);
        assert_eq!(
            get(&f.api, "/api/addressbooks").await,
            json!({ "addressbooks": [] })
        );
    } else {
        assert_eq!(resp.status, 404);
        assert_eq!(json_of(&resp)["error"], "feature_disabled");
    }
}

#[cfg(feature = "contacts")]
#[tokio::test]
async fn writes_without_an_engine_answer_503() {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::open(
        ConfigDb::open(&dir.path().join("config.db")).unwrap(),
        CacheDb::open(&dir.path().join("cache.db")).unwrap(),
        BlobStore::open(&dir.path().join("blobs")).unwrap(),
        &MasterKey::generate(),
    )
    .await
    .unwrap();
    let api = Api::new(Arc::new(store), None);
    for (method, path) in [
        (Method::Post, "/api/contacts"),
        (Method::Patch, "/api/contacts/1"),
        (Method::Delete, "/api/contacts/1"),
        (Method::Post, "/api/contacts/import"),
        (Method::Post, "/api/accounts/1/carddav/discover"),
    ] {
        let resp = call(&api, method, path, json!({})).await;
        assert_eq!(resp.status, 503, "{path}");
        assert_eq!(json_of(&resp)["error"], "engine_unavailable");
    }
}

#[cfg(feature = "contacts")]
#[tokio::test]
async fn a_new_contact_is_pending_until_the_server_has_it() {
    let f = configured().await;
    let start = f.store.head().await.unwrap().to_string();
    let body = json!({
        "opId": "new-ada",
        "given": " Ada ",
        "family": "Lovelace",
        "emails": [{"value": "ada@example.com", "label": "work"}],
        "favorite": true,
    });
    let resp = call(&f.api, Method::Post, "/api/contacts", body.clone()).await;
    assert_eq!(resp.status, 202, "{}", String::from_utf8_lossy(&resp.body));
    let written = json_of(&resp);
    let op = &written["op"];
    assert_eq!(op["opId"], "new-ada");
    assert_eq!(op["kind"], "contact.create");
    assert_eq!(op["domain"], "contact");
    assert_eq!(op["status"], "pending");
    assert_eq!(op["contact"]["addressbookHref"], BOOK);
    assert_eq!(op["contact"]["name"], "Ada Lovelace");
    let ada = &written["contact"];
    let seq = op["seq"].as_i64().unwrap();
    assert_eq!(ada["id"], -seq, "a new contact has its op's negative seq");
    assert_eq!(ada["accountId"], 1);
    assert_eq!(ada["addressbookHref"], BOOK);
    assert_eq!(ada["syncState"], "pending");
    assert_eq!(ada["opId"], "new-ada");
    assert_eq!(ada["given"], "Ada");
    assert_eq!(ada["favorite"], true);

    let again = call(&f.api, Method::Post, "/api/contacts", body).await;
    assert_eq!(again.status, 200, "the same op id answers the same op");
    assert_eq!(json_of(&again)["op"]["seq"], seq);
    let list = get(&f.api, "/api/contacts").await;
    assert_eq!(list["configured"], true);
    assert_eq!(names(&list), ["Ada Lovelace"]);
    assert_eq!(get(&f.api, &format!("/api/contacts/{}", -seq)).await, *ada);
    let resp = call(
        &f.api,
        Method::Patch,
        &format!("/api/contacts/{}", -seq),
        json!({"title": "Countess"}),
    )
    .await;
    assert_eq!(resp.status, 409);
    assert_eq!(json_of(&resp)["error"], "pending");

    queue::land(&f.store).await;
    let list = get(&f.api, "/api/contacts").await;
    let landed = &list["contacts"][0];
    assert!(landed["id"].as_i64().unwrap() > 0);
    assert_eq!(landed["syncState"], "synced");
    assert_eq!(landed["opId"], Value::Null);
    assert_eq!(landed["uid"], ada["uid"]);
    let vcf = String::from_utf8(
        call(&f.api, Method::Get, "/api/contacts/export", Value::Null)
            .await
            .body,
    )
    .unwrap();
    assert!(vcf.contains("X-TAGMAIL-FAVORITE:1\r\n"), "{vcf}");

    let log = changes_since(&f.api, &start).await;
    let kinds: Vec<(&str, i64, &str)> = log
        .iter()
        .map(|c| {
            (
                c["entity"].as_str().unwrap(),
                c["id"].as_i64().unwrap(),
                c["op"]["kind"].as_str().unwrap(),
            )
        })
        .collect();
    let real = landed["id"].as_i64().unwrap();
    assert_eq!(
        kinds,
        [
            ("contact_op", seq, "upsert"),
            ("contact", -seq, "upsert"),
            ("contact", real, "upsert"),
            ("contact_op", seq, "upsert"),
            ("contact", real, "upsert"),
            ("contact", -seq, "delete"),
        ]
    );
    assert_eq!(log[1]["payload"], *ada);
    assert_eq!(log[3]["payload"]["status"], "done");
    for upsert in log.iter().filter(|c| c["op"]["kind"] == "upsert") {
        assert!(upsert["payload"].is_object(), "{upsert}");
    }
    assert_eq!(log[4]["payload"], *landed);
}

#[cfg(feature = "contacts")]
#[tokio::test]
async fn edits_keep_what_tagmail_does_not_model_and_deletes_hide_the_contact() {
    let f = configured().await;
    let id = server_card(&f.store, &format!("{BOOK}srv-1.vcf"), GRACE).await;
    let path = format!("/api/contacts/{id}");
    let resp = call(
        &f.api,
        Method::Patch,
        &path,
        json!({"opId": "edit-1", "title": "Rear Admiral"}),
    )
    .await;
    assert_eq!(resp.status, 202);
    let written = json_of(&resp);
    assert_eq!(written["contact"]["id"], id);
    assert_eq!(written["contact"]["title"], "Rear Admiral");
    assert_eq!(written["contact"]["syncState"], "pending");
    assert_eq!(written["op"]["kind"], "contact.update");

    // A second edit is made over the first, still queued one.
    let resp = call(
        &f.api,
        Method::Patch,
        &path,
        json!({"opId": "edit-2", "org": "US Navy"}),
    )
    .await;
    assert_eq!(resp.status, 202);
    let shown = get(&f.api, &path).await;
    assert_eq!(shown["title"], "Rear Admiral");
    assert_eq!(shown["org"], "US Navy");
    assert_eq!(shown["opId"], "edit-2");

    let ops = f
        .store
        .config()
        .read(|c| tagmail_store::carddav::ops(c, None))
        .await
        .unwrap();
    assert_eq!(ops.len(), 2);
    let first = &ops[0];
    assert_eq!(first.href.as_deref(), Some(&*format!("{BOOK}srv-1.vcf")));
    assert_eq!(first.if_match.as_deref(), Some("\"e1\""));
    assert_eq!(first.base_vcard.as_deref(), Some(GRACE));
    assert_eq!(ops[1].base_vcard, first.vcard, "made over the first edit");
    let written = ops[1].vcard.as_deref().unwrap();
    for kept in [
        "PHOTO;ENCODING=b;TYPE=JPEG:AAAA\r\n",
        "item1.X-ABLabel:Navy\r\n",
        "UID:srv-1\r\n",
        "TITLE:Rear Admiral\r\n",
        "ORG:US Navy\r\n",
    ] {
        assert!(written.contains(kept), "lost {kept:?}: {written}");
    }
    let export = String::from_utf8(
        call(&f.api, Method::Get, "/api/contacts/export", Value::Null)
            .await
            .body,
    )
    .unwrap();
    assert_eq!(export, written, "export carries the queued card");

    let resp = call(
        &f.api,
        Method::Delete,
        &format!("{path}?opId=gone-1"),
        Value::Null,
    )
    .await;
    assert_eq!(resp.status, 202);
    let deleted = json_of(&resp);
    assert_eq!(deleted["contact"], Value::Null);
    assert_eq!(deleted["op"]["kind"], "contact.delete");
    assert_eq!(get(&f.api, "/api/contacts").await["contacts"], json!([]));
    assert_eq!(
        call(&f.api, Method::Get, &path, Value::Null).await.status,
        404
    );
    let ops = f
        .store
        .config()
        .read(|c| tagmail_store::carddav::ops(c, None))
        .await
        .unwrap();
    assert_eq!(ops[2].base_vcard, ops[1].vcard, "a delete over the edits");
    assert_eq!(ops[2].if_match.as_deref(), Some("\"e1\""));
    let replay = call(
        &f.api,
        Method::Delete,
        &format!("{path}?opId=gone-1"),
        Value::Null,
    )
    .await;
    assert_eq!(replay.status, 200);
    assert_eq!(json_of(&replay)["op"]["opId"], "gone-1");

    queue::land(&f.store).await;
    assert_eq!(get(&f.api, "/api/contacts").await["contacts"], json!([]));
}

#[cfg(feature = "contacts")]
#[tokio::test]
async fn a_conflict_shows_the_server_copy() {
    let f = configured().await;
    let id = server_card(&f.store, &format!("{BOOK}srv-1.vcf"), GRACE).await;
    let path = format!("/api/contacts/{id}");
    call(
        &f.api,
        Method::Patch,
        &path,
        json!({"opId": "edit", "title": "Mine"}),
    )
    .await;
    let start = f.store.head().await.unwrap().to_string();
    queue::conflict(&f.store, "edit", GRACE).await;
    let shown = get(&f.api, &path).await;
    assert_eq!(shown["syncState"], "conflict");
    assert_eq!(shown["opId"], "edit");
    assert_eq!(shown["title"], Value::Null, "the server copy shows");
    let log = changes_since(&f.api, &start).await;
    assert_eq!(log[0]["entity"], "contact_op");
    assert_eq!(log[0]["payload"]["status"], "failed");
    assert_eq!(log[0]["payload"]["contact"]["conflict"], true);
    assert_eq!(log[1]["entity"], "contact");
    assert_eq!(log[1]["payload"], shown);

    // A new edit is made over the server copy and shows as pending.
    let resp = call(
        &f.api,
        Method::Patch,
        &path,
        json!({"opId": "again", "title": "Second"}),
    )
    .await;
    assert_eq!(resp.status, 202);
    let shown = get(&f.api, &path).await;
    assert_eq!(shown["syncState"], "pending");
    assert_eq!(shown["opId"], "again");
    assert_eq!(shown["title"], "Second");
    let ops = f
        .store
        .config()
        .read(|c| tagmail_store::carddav::ops(c, None))
        .await
        .unwrap();
    assert_eq!(ops[1].base_vcard.as_deref(), Some(GRACE));
}

#[cfg(feature = "contacts")]
#[tokio::test]
async fn contacts_are_logged_again_when_ops_changed_under_a_sync() {
    let f = configured().await;
    let id = server_card(&f.store, &format!("{BOOK}srv-1.vcf"), GRACE).await;
    call(
        &f.api,
        Method::Patch,
        &format!("/api/contacts/{id}"),
        json!({"opId": "edit", "title": "Mine"}),
    )
    .await;
    // A sync that read no ops logs the server copy as synced...
    let start = f.store.head().await.unwrap().to_string();
    server_card(&f.store, &format!("{BOOK}srv-1.vcf"), GRACE).await;
    // ...and logs it again with the ops it missed.
    tagmail_api_core::sqlite_contacts::log_contacts(
        f.store.config(),
        f.store.cache(),
        vec![(ACCOUNT, BOOK.to_owned(), "srv-1".to_owned())],
    )
    .await
    .unwrap();
    let log = changes_since(&f.api, &start).await;
    let last = log.last().unwrap();
    assert_eq!(last["entity"], "contact");
    assert_eq!(last["payload"]["syncState"], "pending");
    assert_eq!(last["payload"]["title"], "Mine");
}

#[cfg(feature = "contacts")]
#[tokio::test]
async fn invalid_writes_are_refused() {
    let f = configured().await;
    for (body, field) in [
        (json!({}), "displayName"),
        (json!({"emails": [{"value": "nope"}]}), "emails"),
        (json!({"opId": "bad id", "given": "A"}), "opId"),
        (
            json!({"given": "A", "accountId": 1, "addressbookHref": "/other/"}),
            "addressbookHref",
        ),
        (json!({"given": "A", "addressbookHref": BOOK}), "accountId"),
    ] {
        let resp = call(&f.api, Method::Post, "/api/contacts", body.clone()).await;
        assert_eq!(resp.status, 422, "{body}");
        assert_eq!(json_of(&resp)["field"], field, "{body}");
    }
    let id = server_card(&f.store, &format!("{BOOK}srv-1.vcf"), GRACE).await;
    let resp = call(
        &f.api,
        Method::Patch,
        &format!("/api/contacts/{id}"),
        json!({"given": "", "family": "", "displayName": "", "emails": []}),
    )
    .await;
    assert_eq!(resp.status, 422, "a patch may not leave the contact empty");
    for path in ["/api/contacts/999", "/api/contacts/x", "/api/contacts/0"] {
        let resp = call(&f.api, Method::Patch, path, json!({"title": "T"})).await;
        assert_eq!(resp.status, 404, "{path}");
    }
}

#[cfg(feature = "contacts")]
#[tokio::test]
async fn imports_queue_creates_and_updates() {
    let f = configured().await;
    let id = server_card(&f.store, &format!("{BOOK}srv-1.vcf"), GRACE).await;
    let import = |vcf: String| {
        let api = &f.api;
        async move {
            let resp = call(
                api,
                Method::Post,
                "/api/contacts/import",
                json!({"vcf": vcf}),
            )
            .await;
            assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
            json_of(&resp)
        }
    };
    let export = String::from_utf8(
        call(&f.api, Method::Get, "/api/contacts/export", Value::Null)
            .await
            .body,
    )
    .unwrap();
    assert_eq!(export, GRACE, "the server's card, unchanged");
    assert_eq!(
        import(export).await,
        json!({"created": 0, "updated": 0, "skipped": 1, "queued": 0}),
        "re-importing an export changes nothing"
    );

    let file = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:New Person\r\n\
        EMAIL:new@example.com\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:4.0\r\nUID:dup\r\nFN:new  person\r\n\
        EMAIL:NEW@example.com\r\nTEL:+1\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Grace Hopper\r\nTITLE:Admiral\r\n\
        EMAIL:hopper@new.example\r\nEMAIL:GRACE@example.com\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:4.0\r\nEMAIL:not-an-email\r\nEND:VCARD\r\n";
    assert_eq!(
        import(file.to_owned()).await,
        json!({"created": 1, "updated": 2, "skipped": 1, "queued": 2})
    );
    let list = get(&f.api, "/api/contacts").await;
    assert_eq!(names(&list), ["Grace Hopper", "new  person"]);
    let grace = get(&f.api, &format!("/api/contacts/{id}")).await;
    assert_eq!(grace["syncState"], "pending");
    assert_eq!(
        grace["emails"],
        json!([
            {"value": "grace@example.com", "label": null},
            {"value": "hopper@new.example", "label": null},
        ]),
        "stored emails first, new ones appended"
    );
    let ops = f
        .store
        .config()
        .read(|c| tagmail_store::carddav::ops(c, None))
        .await
        .unwrap();
    assert_eq!(ops.len(), 2);
    assert!(
        ops[0]
            .vcard
            .as_deref()
            .unwrap()
            .contains("PHOTO;ENCODING=b;TYPE=JPEG:AAAA\r\n"),
        "an imported update keeps the server's properties"
    );
    assert_eq!(ops[1].kind, tagmail_store::carddav::ContactOpKind::Create);
    assert_eq!(ops[1].addressbook_href, BOOK);
    let new = ops[1].vcard.as_deref().unwrap();
    assert!(new.contains("TEL:+1") || new.contains("TEL;"), "{new}");

    let resp = call(
        &f.api,
        Method::Post,
        "/api/contacts/import",
        json!({"vcf": "hello"}),
    )
    .await;
    assert_eq!(resp.status, 422);
}

#[cfg(feature = "contacts")]
#[tokio::test]
async fn imports_do_not_merge_a_different_person_at_a_shared_address() {
    let f = configured().await;
    let id = server_card(&f.store, &format!("{BOOK}srv-1.vcf"), GRACE).await;
    let import = |vcf: &str| {
        call(
            &f.api,
            Method::Post,
            "/api/contacts/import",
            json!({"vcf": vcf}),
        )
    };
    // John shares Grace's address: a new contact, Grace stays as she is.
    let john = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:john-1\r\nFN:John Doe\r\n\
        EMAIL:grace@example.com\r\nTEL:+41 22\r\nEND:VCARD\r\n";
    let resp = import(john).await;
    assert_eq!(resp.status, 200);
    assert_eq!(
        json_of(&resp),
        json!({"created": 1, "updated": 0, "skipped": 0, "queued": 1})
    );
    let grace = get(&f.api, &format!("/api/contacts/{id}")).await;
    assert_eq!(grace["syncState"], "synced");
    assert_eq!(grace["name"], "Grace Hopper");
    assert_eq!(grace["phones"], json!([]));
    let list = get(&f.api, "/api/contacts").await;
    assert_eq!(names(&list), ["Grace Hopper", "John Doe"]);

    // Grace herself, by email and name: merged, her phones added to.
    let grace_again = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:grace hopper\r\n\
        EMAIL:GRACE@example.com\r\nTEL:+1 555\r\nEND:VCARD\r\n";
    let resp = import(grace_again).await;
    assert_eq!(
        json_of(&resp),
        json!({"created": 0, "updated": 1, "skipped": 0, "queued": 1})
    );
    let grace = get(&f.api, &format!("/api/contacts/{id}")).await;
    assert_eq!(grace["syncState"], "pending");
    assert_eq!(grace["phones"], json!([{"value": "+1 555", "label": null}]));

    // Two people at one address in the same file stay two contacts.
    let family = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Ann Roe\r\n\
        EMAIL:home@roe.example\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Bob Roe\r\n\
        EMAIL:HOME@roe.example\r\nEND:VCARD\r\n";
    assert_eq!(
        json_of(&import(family).await),
        json!({"created": 2, "updated": 0, "skipped": 0, "queued": 2})
    );
}

#[cfg(feature = "contacts")]
#[tokio::test]
async fn address_books_and_carddav_settings() {
    let f = configured().await;
    let books = get(&f.api, "/api/addressbooks").await;
    let book = &books["addressbooks"][0];
    assert_eq!(book["href"], BOOK);
    assert_eq!(book["displayName"], "Contacts");
    assert_eq!(book["visible"], true);
    assert_eq!(book["isDefault"], true);
    assert_eq!(book["writable"], true);

    let start = f.store.head().await.unwrap().to_string();
    let resp = call(
        &f.api,
        Method::Patch,
        "/api/addressbooks",
        json!({"accountId": 1, "href": BOOK, "visible": false, "sort": 2, "default": false}),
    )
    .await;
    assert_eq!(resp.status, 200);
    let patched = json_of(&resp);
    assert_eq!(patched["visible"], false);
    assert_eq!(patched["sort"], 2);
    assert_eq!(patched["isDefault"], false);
    let log = changes_since(&f.api, &start).await;
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["entity"], "address_book");
    assert_eq!(log[0]["payload"], patched);
    let resp = call(
        &f.api,
        Method::Patch,
        "/api/addressbooks",
        json!({"accountId": 1, "href": "/nope/", "visible": true}),
    )
    .await;
    assert_eq!(resp.status, 404);

    let settings = "/api/accounts/1/carddav";
    let saved = get(&f.api, settings).await;
    assert_eq!(saved["status"], "ok");
    assert_eq!(saved["confirmedHost"], "dav.example.com");
    let put = |body: Value| call(&f.api, Method::Put, settings, body);
    let resp = put(json!({"username": "other", "password": "pw"})).await;
    let relogged = json_of(&resp);
    assert_eq!(
        relogged["confirmedHost"],
        Value::Null,
        "a host is confirmed for one login"
    );
    assert_eq!(relogged["status"], "unconfigured");
    let resp = put(json!({"url": "http://dav.example.com/"})).await;
    assert_eq!(json_of(&resp)["field"], "url");
    let resp = put(json!({"url": "https://dav.example.com/", "username": "me"})).await;
    assert_eq!(json_of(&resp)["field"], "password");
    let resp = put(json!({
        "url": "https://webmail.your-server.de/rpc/",
        "username": "me@example.com",
        "password": "hunter2",
        "defaultAddressbookHref": BOOK,
    }))
    .await;
    assert_eq!(resp.status, 200);
    let body = String::from_utf8(resp.body).unwrap();
    assert!(!body.contains("hunter2"));
    let saved: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(saved["hasPassword"], true);
    assert_eq!(
        saved["status"], "unconfigured",
        "a new URL is discovered again"
    );
    assert_eq!(saved["defaultAddressbookHref"], BOOK);
    let resp = put(json!({
        "url": "https://webmail.your-server.de/rpc/",
        "username": "me@example.com",
    }))
    .await;
    assert_eq!(
        json_of(&resp)["hasPassword"],
        true,
        "an unchanged login keeps it"
    );
    assert_eq!(
        call(&f.api, Method::Get, "/api/accounts/7/carddav", Value::Null)
            .await
            .status,
        404
    );
    let resp = call(
        &f.api,
        Method::Post,
        "/api/accounts/1/carddav/discover",
        Value::Null,
    )
    .await;
    assert_eq!(resp.status, 503, "the stand-in engine is offline");
    let resp = call(
        &f.api,
        Method::Post,
        "/api/accounts/1/carddav/confirm-host",
        json!({"host": "bad host"}),
    )
    .await;
    assert_eq!(json_of(&resp)["field"], "host");
}

#[cfg(feature = "contacts")]
#[tokio::test]
async fn contact_changes_reach_only_clients_that_include_contacts() {
    let f = configured().await;
    let start = f.store.head().await.unwrap().to_string();
    let resp = call(
        &f.api,
        Method::Post,
        "/api/contacts",
        json!({"given": "Ada"}),
    )
    .await;
    assert_eq!(resp.status, 202);
    let changes = |include: &'static str| {
        let api = &f.api;
        let start = start.clone();
        async move {
            let path = format!("/api/changes?since={start}{include}");
            get(api, &path).await["changes"].clone()
        }
    };
    assert_eq!(changes("").await, json!([]));
    assert_eq!(changes("&include=calendar").await, json!([]));
    assert_eq!(
        changes("&include=contacts").await.as_array().unwrap().len(),
        2
    );
}

#[tokio::test]
async fn suggestions_merge_contacts_and_recent_mail_without_own_addresses() {
    let f = configured().await;
    f.store
        .config()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO identity (account_id, address) VALUES (1, 'alias@example.com');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    f.store
        .cache()
        .write(move |tx| {
            let mut insert = tx.prepare(
                "INSERT INTO message (account_id, email_id, date, from_json, to_json, cc_json) \
                 VALUES (1, ?1, ?2, ?3, ?4, ?5)",
            )?;
            let rows = [
                (
                    r#"[{"name":"Sam Recent","email":"sam@example.com"}]"#,
                    r#"[{"email":"me@example.com"}]"#,
                    r#"[{"email":"Alias@example.com"},{"email":"sally@example.com"}]"#,
                ),
                (
                    r#"[{"email":"me@example.com"}]"#,
                    r#"[{"email":"sam@example.com"}]"#,
                    "[]",
                ),
                (
                    r#"[{"name":"Saved Sara","email":"sara@example.com"}]"#,
                    r#"[{"email":"me@example.com"}]"#,
                    "not json",
                ),
            ];
            for (i, (from, to, cc)) in rows.iter().enumerate() {
                insert.execute(tagmail_store::rusqlite::params![
                    format!("e{i}"),
                    now - i as i64,
                    from,
                    to,
                    cc
                ])?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let sara = server_card(
        &f.store,
        &format!("{BOOK}sara.vcf"),
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:sara\r\nFN:Sara Contact\r\n\
         EMAIL:sara@example.com\r\nEND:VCARD\r\n",
    )
    .await;

    let got = get(&f.api, "/api/contacts/suggest?q=sa").await;
    assert_eq!(
        got["suggestions"],
        json!([
            {"name": "Sara Contact", "email": "sara@example.com", "contactId": sara, "source": "contact"},
            {"name": "Sam Recent", "email": "sam@example.com", "contactId": null, "source": "recent"},
            {"name": null, "email": "sally@example.com", "contactId": null, "source": "recent"},
        ])
    );
    for own in ["me", "alias"] {
        let got = get(&f.api, &format!("/api/contacts/suggest?q={own}")).await;
        assert_eq!(got["suggestions"], json!([]), "{own}");
    }
    let limited = get(&f.api, "/api/contacts/suggest?q=s&limit=1").await;
    assert_eq!(limited["suggestions"].as_array().unwrap().len(), 1);
    for bad in ["limit=0", "limit=51", "limit=x"] {
        let resp = call(
            &f.api,
            Method::Get,
            &format!("/api/contacts/suggest?{bad}"),
            Value::Null,
        )
        .await;
        assert_eq!(resp.status, 400, "{bad}");
    }
}

#[tokio::test]
async fn junk_trash_and_drafts_do_not_feed_suggestions() {
    let f = fixture().await;
    f.store
        .cache()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO mailbox (id, account_id, name, delimiter, special_use, uidvalidity) \
                 VALUES (1, 1, 'INBOX', '.', NULL, 1), (2, 1, 'Spam', '.', '\\Junk', 1), \
                 (3, 1, 'INBOX.Trash', '.', NULL, 1), (4, 1, 'Entwürfe', '.', '\\Drafts', 1);",
            )?;
            let mut message = tx.prepare(
                "INSERT INTO message (id, account_id, email_id, date, from_json) \
                 VALUES (?1, 1, ?1, 0, ?2)",
            )?;
            let mut location = tx.prepare(
                "INSERT INTO location (mailbox_id, uid, message_id, flags) VALUES (?1, ?2, ?2, ?3)",
            )?;
            for (id, mailbox, flags, from) in [
                (1, 1, 0, "inbox"),
                (2, 2, 0, "junk"),
                (3, 3, 0, "trash"),
                (4, 4, 0, "drafts"),
                (5, 1, 8, "flagged-draft"),
            ] {
                let from = format!(r#"[{{"email":"{from}@example.com"}}]"#);
                message.execute(tagmail_store::rusqlite::params![id, from])?;
                location.execute(tagmail_store::rusqlite::params![mailbox, id, flags])?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let got = get(&f.api, "/api/contacts/suggest").await;
    let emails: Vec<&str> = got["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["email"].as_str().unwrap())
        .collect();
    assert_eq!(emails, ["inbox@example.com"]);
}

/// Suggestions read the whole recent window on every keystroke; this keeps
/// a loose bound on that (debug builds, shared CI machines).
#[tokio::test]
async fn suggestions_stay_fast_over_a_full_window() {
    const MESSAGES: i64 = 5_000;
    let f = configured().await;
    f.store
        .cache()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO mailbox (id, account_id, name, special_use, uidvalidity) \
                 VALUES (1, 1, 'INBOX', NULL, 1), (2, 1, 'Trash', '\\Trash', 1);",
            )?;
            let mut message = tx.prepare(
                "INSERT INTO message (id, account_id, email_id, date, from_json, to_json, cc_json) \
                 VALUES (?1, 1, ?1, ?1, ?2, ?3, ?4)",
            )?;
            let mut location = tx.prepare(
                "INSERT INTO location (mailbox_id, uid, message_id) VALUES (?1, ?2, ?2)",
            )?;
            let person = |i: i64| {
                let i = i % 2_000;
                format!(r#"{{"name":"Person {i}","email":"person{i}@example.com"}}"#)
            };
            for id in 1..=MESSAGES {
                let from = format!("[{}]", person(id * 7));
                let to = format!("[{},{}]", person(id * 13), person(id * 17));
                let cc = format!("[{}]", person(id * 19));
                message.execute(tagmail_store::rusqlite::params![id, from, to, cc])?;
                location.execute(tagmail_store::rusqlite::params![1 + id % 10 / 9, id])?;
            }
            let book = tagmail_store::contacts::addressbook(tx, ACCOUNT, BOOK)?
                .unwrap()
                .id;
            for i in 0..500 {
                let data = ContactData {
                    display_name: Some(format!("Contact {i}")),
                    emails: vec![tagmail_store::contacts::ContactField {
                        value: format!("person{}@example.com", i * 3),
                        label: None,
                    }],
                    ..Default::default()
                };
                let card = NewContact {
                    href: format!("{BOOK}{i}.vcf"),
                    etag: None,
                    uid: format!("u{i}"),
                    vcard: Vec::new(),
                    data,
                };
                tagmail_store::contacts::put_contact(tx, book, &card, 0, |_| None)?;
            }
            Ok(())
        })
        .await
        .unwrap();

    let mut best = std::time::Duration::MAX;
    for q in ["p", "person1", "contact 4", "zzz"] {
        let started = std::time::Instant::now();
        let resp = call(
            &f.api,
            Method::Get,
            &format!("/api/contacts/suggest?q={q}"),
            Value::Null,
        )
        .await;
        let took = started.elapsed();
        assert_eq!(resp.status, 200);
        eprintln!("suggest q={q:?}: {took:?}");
        best = best.min(took);
    }
    assert!(best.as_millis() < 2_000, "suggest took {best:?}");
}
