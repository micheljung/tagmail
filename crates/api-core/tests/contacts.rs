//! `/api/contacts` over the server's databases: CRUD, suggestions,
//! vCard import and export, and the `contact` change.
#![cfg(feature = "sqlite")]

use std::sync::Arc;

use serde_json::{Value, json};
use tagmail_api_core::sqlite_store::SqliteStore;
use tagmail_api_core::{Api, Method, Request, Response, Store};
use tagmail_store::{BlobStore, CacheDb, ConfigDb, MasterKey};
use tempfile::TempDir;

async fn api(dir: &TempDir) -> Api<SqliteStore> {
    let config = ConfigDb::open(&dir.path().join("config.db")).unwrap();
    let cache = CacheDb::open(&dir.path().join("cache.db")).unwrap();
    let blobs = BlobStore::open(&dir.path().join("blobs")).unwrap();
    let store = SqliteStore::open(config, cache, blobs, &MasterKey::generate())
        .await
        .unwrap();
    Api::new(Arc::new(store), None)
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

async fn create(api: &Api<SqliteStore>, body: Value) -> Value {
    let resp = call(api, Method::Post, "/api/contacts", body).await;
    assert_eq!(resp.status, 201, "{}", String::from_utf8_lossy(&resp.body));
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

#[tokio::test]
async fn contacts_are_created_listed_updated_and_deleted() {
    let dir = TempDir::new().unwrap();
    let api = api(&dir).await;
    let ada = create(
        &api,
        json!({
            "given": " Ada ",
            "family": "Lovelace",
            "emails": [{"value": "ada@example.com", "label": "work"}],
            "phones": [{"value": "+44 20 7946 0000"}],
            "birthday": "1815-12-10",
        }),
    )
    .await;
    assert_eq!(ada["name"], "Ada Lovelace");
    assert_eq!(ada["given"], "Ada");
    assert_eq!(ada["displayName"], Value::Null);
    assert_eq!(ada["favorite"], false);
    assert_eq!(ada["uid"].as_str().unwrap().len(), 36);
    let id = ada["id"].as_i64().unwrap();
    create(&api, json!({"org": "ACME"})).await;
    create(&api, json!({"emails": [{"value": "zed@example.com"}]})).await;

    let list = json_of(&call(&api, Method::Get, "/api/contacts", Value::Null).await);
    assert_eq!(names(&list), ["ACME", "Ada Lovelace", "zed@example.com"]);
    let found = json_of(&call(&api, Method::Get, "/api/contacts?q=7946", Value::Null).await);
    assert_eq!(names(&found), ["Ada Lovelace"]);

    let path = format!("/api/contacts/{id}");
    let got = json_of(&call(&api, Method::Get, &path, Value::Null).await);
    assert_eq!(got, ada);

    let resp = call(
        &api,
        Method::Patch,
        &path,
        json!({"favorite": true, "family": "", "displayName": "Countess"}),
    )
    .await;
    assert_eq!(resp.status, 200);
    let patched = json_of(&resp);
    assert_eq!(patched["name"], "Countess");
    assert_eq!(patched["family"], Value::Null);
    assert_eq!(patched["favorite"], true);
    assert_eq!(patched["emails"], ada["emails"], "absent fields stay");
    assert_eq!(patched["uid"], ada["uid"]);

    assert_eq!(
        call(&api, Method::Delete, &path, Value::Null).await.status,
        204
    );
    assert_eq!(
        call(&api, Method::Get, &path, Value::Null).await.status,
        404
    );
    assert_eq!(
        call(&api, Method::Delete, &path, Value::Null).await.status,
        404
    );
    assert_eq!(
        call(&api, Method::Patch, &path, json!({"given": "x"}))
            .await
            .status,
        404
    );
    assert_eq!(
        call(&api, Method::Get, "/api/contacts/abc", Value::Null)
            .await
            .status,
        404
    );
}

#[tokio::test]
async fn invalid_contacts_are_refused() {
    let dir = TempDir::new().unwrap();
    let api = api(&dir).await;
    for (body, status, field) in [
        (json!({}), 422, Some("displayName")),
        (json!({"given": "  "}), 422, Some("displayName")),
        (json!({"emails": [{"value": "nope"}]}), 422, Some("emails")),
        (
            json!({"given": "A", "birthday": "yesterday"}),
            422,
            Some("birthday"),
        ),
        (json!({"given": "A", "nickname": "x"}), 400, None),
        (json!({"given": 3}), 400, None),
    ] {
        let resp = call(&api, Method::Post, "/api/contacts", body.clone()).await;
        assert_eq!(resp.status, status, "{body}");
        if let Some(field) = field {
            assert_eq!(json_of(&resp)["field"], field, "{body}");
        }
    }
    let ada = create(&api, json!({"emails": [{"value": "ada@example.com"}]})).await;
    let path = format!("/api/contacts/{}", ada["id"]);
    let resp = call(&api, Method::Patch, &path, json!({"emails": []})).await;
    assert_eq!(resp.status, 422, "a patch may not leave the contact empty");
}

#[tokio::test]
async fn suggestions_merge_contacts_and_recent_mail_without_own_addresses() {
    let dir = TempDir::new().unwrap();
    let api = api(&dir).await;
    api.store()
        .config()
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO account (id, name, imap_host, imap_port, imap_tls, smtp_host, \
                 smtp_port, smtp_tls, username, secret_ct, secret_nonce, email) \
                 VALUES (1, 'a', 'h', 993, 'tls', 'h', 465, 'tls', 'u', x'00', x'00', \
                 'me@example.com'); \
                 INSERT INTO identity (account_id, address) VALUES (1, 'alias@example.com');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    api.store()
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
    let sara = create(
        &api,
        json!({"displayName": "Sara Contact", "emails": [{"value": "sara@example.com"}]}),
    )
    .await;

    let resp = call(&api, Method::Get, "/api/contacts/suggest?q=sa", Value::Null).await;
    assert_eq!(resp.status, 200);
    let got = json_of(&resp);
    assert_eq!(
        got["suggestions"],
        json!([
            {"name": "Sara Contact", "email": "sara@example.com", "contactId": sara["id"], "source": "contact"},
            {"name": "Sam Recent", "email": "sam@example.com", "contactId": null, "source": "recent"},
            {"name": null, "email": "sally@example.com", "contactId": null, "source": "recent"},
        ])
    );
    for own in ["me", "alias"] {
        let resp = call(
            &api,
            Method::Get,
            &format!("/api/contacts/suggest?q={own}"),
            Value::Null,
        )
        .await;
        assert_eq!(json_of(&resp)["suggestions"], json!([]), "{own}");
    }
    let limited = call(
        &api,
        Method::Get,
        "/api/contacts/suggest?q=s&limit=1",
        Value::Null,
    )
    .await;
    assert_eq!(
        json_of(&limited)["suggestions"].as_array().unwrap().len(),
        1
    );
    for bad in ["limit=0", "limit=51", "limit=x"] {
        let resp = call(
            &api,
            Method::Get,
            &format!("/api/contacts/suggest?{bad}"),
            Value::Null,
        )
        .await;
        assert_eq!(resp.status, 400, "{bad}");
    }
}

#[tokio::test]
async fn export_and_import_round_trip() {
    let dir = TempDir::new().unwrap();
    let api = api(&dir).await;
    let ada = create(
        &api,
        json!({
            "given": "Ada",
            "family": "Lovelace",
            "org": "Engines; Ltd.",
            "notes": "first line\nsecond, line",
            "birthday": "--12-10",
            "favorite": true,
            "emails": [{"value": "ada@example.com", "label": "work"}],
            "phones": [{"value": "+44 20", "label": "cell"}],
            "addresses": [{"value": "12 St James's Square\nLondon", "label": "home"}],
        }),
    )
    .await;
    create(&api, json!({"emails": [{"value": "bare@example.com"}]})).await;

    let export = call(&api, Method::Get, "/api/contacts/export", Value::Null).await;
    assert_eq!(export.status, 200);
    assert_eq!(
        export.header("content-type"),
        Some("text/vcard; charset=utf-8")
    );
    assert!(
        export
            .header("content-disposition")
            .is_some_and(|d| d.contains("tagmail-contacts.vcf"))
    );
    let vcf = String::from_utf8(export.body).unwrap();
    assert_eq!(vcf.matches("BEGIN:VCARD").count(), 2);

    let import = |vcf: String| {
        let api = &api;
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
    assert_eq!(
        import(vcf.clone()).await,
        json!({"created": 0, "updated": 0, "skipped": 2}),
        "re-importing an export changes nothing"
    );

    let changed = vcf.replace("TITLE", "X-TITLE").replace("+44 20", "+44 21");
    assert_eq!(
        import(changed).await,
        json!({"created": 0, "updated": 1, "skipped": 1})
    );
    let path = format!("/api/contacts/{}", ada["id"]);
    let updated = json_of(&call(&api, Method::Get, &path, Value::Null).await);
    assert_eq!(updated["phones"][0]["value"], "+44 21");
    assert_eq!(updated["favorite"], true, "import keeps favorites");
    assert_eq!(updated["notes"], ada["notes"]);
    assert_eq!(updated["addresses"], ada["addresses"]);
    assert_eq!(updated["org"], ada["org"]);

    let other_client = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:New Person\r\n\
        EMAIL:new@example.com\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Ada by mail\r\n\
        EMAIL:lovelace@new.example\r\nEMAIL:ADA@example.com\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:4.0\r\nEMAIL:not-an-email\r\nEND:VCARD\r\n";
    assert_eq!(
        import(other_client.to_owned()).await,
        json!({"created": 1, "updated": 1, "skipped": 1})
    );
    let by_mail = json_of(&call(&api, Method::Get, &path, Value::Null).await);
    assert_eq!(by_mail["displayName"], "Ada by mail", "matched by email");
    assert_eq!(
        by_mail["emails"],
        json!([
            {"value": "ada@example.com", "label": "work"},
            {"value": "lovelace@new.example", "label": null},
        ]),
        "stored emails first, new ones appended"
    );
    let list = json_of(&call(&api, Method::Get, "/api/contacts", Value::Null).await);
    assert_eq!(list["contacts"].as_array().unwrap().len(), 3);

    let resp = call(
        &api,
        Method::Post,
        "/api/contacts/import",
        json!({"vcf": "hello"}),
    )
    .await;
    assert_eq!(resp.status, 422);
}

#[tokio::test]
async fn contact_changes_reach_only_clients_that_include_contacts() {
    let dir = TempDir::new().unwrap();
    let api = api(&dir).await;
    let start = api.store().head().await.unwrap().to_string();
    let ada = create(&api, json!({"given": "Ada"})).await;
    let id = ada["id"].as_i64().unwrap();
    call(
        &api,
        Method::Delete,
        &format!("/api/contacts/{id}"),
        Value::Null,
    )
    .await;

    let changes = |include: &'static str| {
        let api = &api;
        let start = start.clone();
        async move {
            let path = format!("/api/changes?since={start}{include}");
            json_of(&call(api, Method::Get, &path, Value::Null).await)["changes"].clone()
        }
    };
    assert_eq!(changes("").await, json!([]));
    assert_eq!(changes("&include=calendar").await, json!([]));
    let seen = changes("&include=contacts").await;
    assert_eq!(seen.as_array().unwrap().len(), 2);
    assert_eq!(seen[0]["entity"], "contact");
    assert_eq!(seen[0]["id"], id);
    assert_eq!(seen[0]["op"], json!({"kind": "upsert"}));
    assert_eq!(seen[0]["payload"], ada);
    assert_eq!(seen[1]["op"], json!({"kind": "delete"}));
    assert_eq!(seen[1]["payload"], Value::Null);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_patches_keep_every_change_and_log_the_last_state() {
    let dir = TempDir::new().unwrap();
    let api = api(&dir).await;
    let start = api.store().head().await.unwrap().to_string();
    let ada = create(&api, json!({"given": "Ada"})).await;
    let path = format!("/api/contacts/{}", ada["id"]);
    let patch = |body: Value| {
        let (api, path) = (&api, &path);
        async move {
            let resp = call(api, Method::Patch, path, body).await;
            assert_eq!(resp.status, 200);
        }
    };
    tokio::join!(
        patch(json!({"family": "Lovelace"})),
        patch(json!({"org": "Engines"})),
        patch(json!({"title": "Countess"})),
        patch(json!({"notes": "Notes"})),
        patch(json!({"birthday": "1815-12-10"})),
        patch(json!({"favorite": true})),
        patch(json!({"phones": [{"value": "+44"}]})),
    );
    let got = json_of(&call(&api, Method::Get, &path, Value::Null).await);
    for (field, want) in [
        ("family", json!("Lovelace")),
        ("org", json!("Engines")),
        ("title", json!("Countess")),
        ("notes", json!("Notes")),
        ("birthday", json!("1815-12-10")),
        ("favorite", json!(true)),
        ("phones", json!([{"value": "+44", "label": null}])),
    ] {
        assert_eq!(got[field], want, "{field} lost");
    }

    let path = format!("/api/changes?since={start}&include=contacts");
    let changes = json_of(&call(&api, Method::Get, &path, Value::Null).await)["changes"].clone();
    let changes = changes.as_array().unwrap();
    assert_eq!(changes.len(), 8);
    assert_eq!(
        changes.last().unwrap()["payload"],
        got,
        "the last logged change is the stored state"
    );
}

#[tokio::test]
async fn junk_trash_and_drafts_do_not_feed_suggestions() {
    let dir = TempDir::new().unwrap();
    let api = api(&dir).await;
    api.store()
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
    let resp = call(&api, Method::Get, "/api/contacts/suggest", Value::Null).await;
    let got = json_of(&resp);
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
    let dir = TempDir::new().unwrap();
    let api = api(&dir).await;
    api.store()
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
            Ok(())
        })
        .await
        .unwrap();
    api.store()
        .cache()
        .write(|tx| {
            let book = tagmail_store::contacts::local_addressbook(tx)?;
            for i in 0..500 {
                let data = tagmail_store::contacts::ContactData {
                    display_name: Some(format!("Contact {i}")),
                    emails: vec![tagmail_store::contacts::ContactField {
                        value: format!("person{}@example.com", i * 3),
                        label: None,
                    }],
                    ..Default::default()
                };
                let card = tagmail_store::contacts::NewContact {
                    href: format!("/local/{i}.vcf"),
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
            &api,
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

#[tokio::test]
async fn edits_of_server_contacts_are_queued_without_losing_vcard_properties() {
    let dir = TempDir::new().unwrap();
    let api = api(&dir).await;
    api.store()
        .config()
        .write(|tx| {
            tx.execute(
                "INSERT INTO account (id, name, imap_host, imap_port, imap_tls, smtp_host, \
                 smtp_port, smtp_tls, username, secret_ct, secret_nonce) \
                 VALUES (1, 'a', 'h', 993, 'tls', 'h', 465, 'tls', 'u', x'00', x'00')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:srv-1\r\nFN:Grace Hopper\r\n\
               N:Hopper;Grace;;;\r\nitem1.EMAIL;type=INTERNET:grace@example.com\r\n\
               item1.X-ABLabel:Navy\r\nPHOTO;ENCODING=b;TYPE=JPEG:AAAA\r\nEND:VCARD\r\n";
    let id = api
        .store()
        .cache()
        .write(move |tx| {
            let book = tagmail_store::contacts::upsert_addressbook(
                tx,
                tagmail_core::AccountId(1),
                "/ab/",
                None,
                true,
            )?;
            let card = tagmail_core::vcard::parse(raw).remove(0);
            let row = tagmail_store::contacts::put_contact(
                tx,
                book,
                &tagmail_store::contacts::NewContact {
                    href: "/ab/srv-1.vcf".to_owned(),
                    etag: Some("\"e1\"".to_owned()),
                    uid: "srv-1".to_owned(),
                    vcard: raw.as_bytes().to_vec(),
                    data: tagmail_store::contacts::ContactData::from_card(&card),
                },
                1,
                |_| None,
            )?;
            Ok(row.id)
        })
        .await
        .unwrap();

    let path = format!("/api/contacts/{id}");
    let resp = call(&api, Method::Patch, &path, json!({"title": "Rear Admiral"})).await;
    assert_eq!(resp.status, 200);
    assert_eq!(json_of(&resp)["title"], "Rear Admiral");
    assert_eq!(
        call(&api, Method::Delete, &path, Value::Null).await.status,
        204
    );

    let ops = api
        .store()
        .config()
        .read(|c| tagmail_store::carddav::ops(c, None))
        .await
        .unwrap();
    assert_eq!(ops.len(), 2, "{ops:?}");
    let update = &ops[0];
    assert_eq!(update.kind, tagmail_store::carddav::ContactOpKind::Update);
    assert_eq!(update.href.as_deref(), Some("/ab/srv-1.vcf"));
    assert_eq!(update.if_match.as_deref(), Some("\"e1\""));
    assert_eq!(update.base_vcard.as_deref(), Some(raw));
    let written = update.vcard.as_deref().unwrap();
    for kept in [
        "PHOTO;ENCODING=b;TYPE=JPEG:AAAA\r\n",
        "item1.X-ABLabel:Navy\r\n",
        "UID:srv-1\r\n",
    ] {
        assert!(written.contains(kept), "lost {kept:?}: {written}");
    }
    assert!(written.contains("TITLE:Rear Admiral\r\n"));
    let delete = &ops[1];
    assert_eq!(delete.kind, tagmail_store::carddav::ContactOpKind::Delete);
    assert_eq!(delete.vcard, None);
    assert!(delete.seq > update.seq);
}
