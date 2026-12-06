//! The contacts runner against the in-memory CardDAV server: sync paths
//! (etag poll as on Horde, CTag, sync-collection), the op executor and
//! discovery through the engine.

use std::sync::Arc;
use std::time::Duration;

use tagmail_core::AccountId;
use tagmail_core::ops::OpState;
use tagmail_core::vcard;
use tagmail_dav::{DavError, ResourceRef, SyncPage};
use tagmail_store::carddav::{self, CarddavConfig, CarddavStatus, ContactOp, ContactOpKind};
use tagmail_store::contacts::{self, ContactRow};
use tagmail_store::rusqlite::params;
use tagmail_store::{CacheDb, ConfigDb, MasterKey, Vault};
use tempfile::TempDir;
use zeroize::Zeroizing;

use super::fake::{BOOK, FakeCardDav, FakeConnector, HOME, HOST, found, url, vcard};
use super::sync::{self, BrokenReports, Removing};
use super::{CardAccount, CardLogin, executor};
use crate::fake::FakeAccounts;
use crate::supervisor::{Engine, EngineConfig, Stores};
use crate::testutil::{TestCache, open};

const ACCOUNT: AccountId = AccountId(1);
const ME: &str = "me@example.com";
const IMAP_PASSWORD: &str = "imap-secret";
const POLL_STEP: Duration = Duration::from_millis(20);
const POLL_TRIES: usize = 250;
const GROUP: &str = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:g1\r\nKIND:group\r\nFN:Friends\r\n\
     MEMBER:urn:uuid:a\r\nEND:VCARD\r\n";

fn account() -> CardAccount {
    CardAccount {
        id: ACCOUNT,
        imap_host: "imap.example.com".into(),
        email: ME.into(),
        config: CarddavConfig {
            home_url: Some(url(HOME).to_string()),
            confirmed_host: Some(HOST.into()),
            ..CarddavConfig::default()
        },
        confirmed_host: Some(HOST.into()),
        login: CardLogin {
            username: ME.into(),
            password: Zeroizing::new("pw".into()),
            allow_insecure: false,
        },
    }
}

struct Cache {
    db: CacheDb,
    config: ConfigDb,
    _dir: TempDir,
}

fn cache() -> Cache {
    let dir = TempDir::new().unwrap();
    Cache {
        db: CacheDb::open(&dir.path().join("cache.db")).unwrap(),
        config: ConfigDb::open(&dir.path().join("config.db")).unwrap(),
        _dir: dir,
    }
}

async fn sync(
    cache: &CacheDb,
    config: &ConfigDb,
    dav: &FakeCardDav,
    broken: &mut BrokenReports,
) -> usize {
    let report = sync::sync_account(
        cache,
        config,
        &Removing::default(),
        dav,
        &account(),
        100,
        broken,
    )
    .await
    .unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    report.written
}

async fn rows(cache: &CacheDb) -> Vec<ContactRow> {
    cache.read(contacts::contacts).await.unwrap()
}

async fn names(cache: &CacheDb) -> Vec<String> {
    rows(cache).await.iter().map(|r| r.data.name()).collect()
}

#[tokio::test]
async fn horde_style_etag_poll_fetches_only_changes_and_drops_deletions() {
    let c = cache();
    let dav = FakeCardDav::default();
    dav.book(None, None);
    dav.put(
        "ada.vcf",
        "\"1\"",
        &vcard("ada", "Lovelace", "ada@example.com"),
    );
    dav.put(
        "grace.vcf",
        "\"2\"",
        &vcard("grace", "Hopper", "grace@example.com"),
    );
    dav.put("group.vcf", "\"3\"", GROUP);
    let mut broken = BrokenReports::new();
    assert_eq!(sync(&c.db, &c.config, &dav, &mut broken).await, 3);
    assert_eq!(names(&c.db).await, ["Hopper", "Lovelace"]);
    let ada = &rows(&c.db).await[1];
    assert_eq!(ada.uid, "ada");
    assert_eq!(ada.href, format!("{BOOK}ada.vcf"));
    assert_eq!(ada.etag.as_deref(), Some("\"1\""));
    assert_eq!(ada.data.emails[0].value, "ada@example.com");
    assert_eq!(
        dav.calls(),
        ["list_addressbooks", "list_etags", "multiget:3"]
    );

    dav.clear_calls();
    assert_eq!(sync(&c.db, &c.config, &dav, &mut broken).await, 0);
    assert_eq!(
        dav.calls(),
        ["list_addressbooks", "list_etags"],
        "unchanged etags, the group included, fetch nothing"
    );

    dav.clear_calls();
    dav.remove("grace.vcf");
    dav.put("ada.vcf", "\"9\"", &vcard("ada", "King", "ada@example.com"));
    assert_eq!(sync(&c.db, &c.config, &dav, &mut broken).await, 2);
    assert_eq!(names(&c.db).await, ["King"]);
    assert_eq!(
        dav.calls(),
        ["list_addressbooks", "list_etags", "multiget:1"]
    );
}

#[tokio::test]
async fn an_unchanged_ctag_skips_the_listing() {
    let c = cache();
    let dav = FakeCardDav::default();
    dav.book(Some("c1"), None);
    dav.put("ada.vcf", "\"1\"", &vcard("ada", "Ada", "ada@example.com"));
    let mut broken = BrokenReports::new();
    sync(&c.db, &c.config, &dav, &mut broken).await;
    dav.clear_calls();
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(dav.calls(), ["list_addressbooks"]);
    dav.book(Some("c2"), None);
    dav.clear_calls();
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(dav.calls(), ["list_addressbooks", "list_etags"]);
}

/// The stored (CTag, sync token) of [`BOOK`].
async fn sync_state(cache: &CacheDb) -> (Option<String>, Option<String>) {
    let book = cache
        .read(|c| contacts::addressbook(c, ACCOUNT, BOOK))
        .await
        .unwrap()
        .unwrap();
    (book.ctag, book.sync_token)
}

/// Puts Ada, Bob and Cy on the server with fixed etags.
fn three_cards(dav: &FakeCardDav) {
    dav.put("ada.vcf", "\"1\"", &vcard("ada", "Ada", "ada@example.com"));
    dav.put("bob.vcf", "\"2\"", &vcard("bob", "Bob", "bob@example.com"));
    dav.put("cy.vcf", "\"3\"", &vcard("cy", "Cy", "cy@example.com"));
}

#[tokio::test]
async fn an_empty_or_partial_listing_keeps_the_contacts_and_lists_again() {
    let c = cache();
    let dav = FakeCardDav::default();
    dav.book(Some("c1"), None);
    three_cards(&dav);
    let mut broken = BrokenReports::new();
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(names(&c.db).await, ["Ada", "Bob", "Cy"]);

    // The CTag changes and the listing comes back empty.
    dav.book(Some("c2"), None);
    for name in ["ada.vcf", "bob.vcf", "cy.vcf"] {
        dav.remove(name);
    }
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(names(&c.db).await, ["Ada", "Bob", "Cy"], "nothing removed");
    assert_eq!(sync_state(&c.db).await, (None, None), "no CTag recorded");

    // The next poll lists again and finds them all.
    three_cards(&dav);
    dav.clear_calls();
    assert_eq!(sync(&c.db, &c.config, &dav, &mut broken).await, 0);
    assert_eq!(dav.calls(), ["list_addressbooks", "list_etags"]);
    assert_eq!(names(&c.db).await, ["Ada", "Bob", "Cy"]);
    assert_eq!(sync_state(&c.db).await, (Some("c2".into()), None));

    // A partial listing (two of three gone) is doubted the same way.
    dav.book(Some("c3"), None);
    dav.remove("ada.vcf");
    dav.remove("bob.vcf");
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(names(&c.db).await, ["Ada", "Bob", "Cy"]);
    three_cards(&dav);
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(names(&c.db).await, ["Ada", "Bob", "Cy"]);
    assert_eq!(sync_state(&c.db).await, (Some("c3".into()), None));

    // A single deletion out of three goes through at once.
    dav.book(Some("c4"), None);
    dav.remove("cy.vcf");
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(names(&c.db).await, ["Ada", "Bob"]);
    assert_eq!(sync_state(&c.db).await, (Some("c4".into()), None));
}

#[tokio::test]
async fn an_address_book_emptied_on_the_server_empties_after_a_second_listing() {
    let c = cache();
    let dav = FakeCardDav::default();
    dav.book(Some("c1"), Some("t1"));
    dav.put("ada.vcf", "\"1\"", &vcard("ada", "Ada", "ada@example.com"));
    dav.put("bob.vcf", "\"2\"", &vcard("bob", "Bob", "bob@example.com"));
    let mut broken = BrokenReports::new();
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(
        sync_state(&c.db).await,
        (Some("c1".into()), Some("t1".into()))
    );

    // The token expired and the book is empty now: doubted once, keeping
    // the stored token.
    dav.book(Some("c2"), Some("t2"));
    dav.remove("ada.vcf");
    dav.remove("bob.vcf");
    dav.page(Err(DavError::InvalidSyncToken));
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(names(&c.db).await, ["Ada", "Bob"]);
    assert_eq!(sync_state(&c.db).await, (None, Some("t1".into())));

    // The second listing confirms it.
    dav.page(Err(DavError::InvalidSyncToken));
    dav.clear_calls();
    assert_eq!(sync(&c.db, &c.config, &dav, &mut broken).await, 2);
    assert_eq!(
        dav.calls(),
        ["list_addressbooks", "sync_collection:t1", "list_etags"]
    );
    assert!(rows(&c.db).await.is_empty());
    assert_eq!(
        sync_state(&c.db).await,
        (Some("c2".into()), Some("t2".into()))
    );

    // And the book stays settled.
    dav.page(Ok(page("t2", &[], &[], false)));
    dav.clear_calls();
    assert_eq!(sync(&c.db, &c.config, &dav, &mut broken).await, 0);
    assert_eq!(dav.calls(), ["list_addressbooks", "sync_collection:t2"]);
}

#[tokio::test]
async fn a_changed_card_missing_from_the_multiget_keeps_the_sync_token() {
    let c = cache();
    let dav = FakeCardDav::default();
    dav.book(None, Some("t1"));
    dav.put("a.vcf", "\"a.vcf\"", &vcard("a", "Ann", "a@example.com"));
    let mut broken = BrokenReports::new();
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(sync_state(&c.db).await.1.as_deref(), Some("t1"));

    // The report lists b.vcf, the multiget does not return it.
    dav.page(Ok(page("t2", &["b.vcf"], &[], false)));
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(names(&c.db).await, ["Ann"]);
    assert_eq!(sync_state(&c.db).await.1.as_deref(), Some("t1"));

    // From the kept token the next report lists it again.
    dav.put("b.vcf", "\"b.vcf\"", &vcard("b", "Ben", "b@example.com"));
    dav.page(Ok(page("t2", &["b.vcf"], &[], false)));
    dav.clear_calls();
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(
        dav.calls(),
        ["list_addressbooks", "sync_collection:t1", "multiget:1"]
    );
    assert_eq!(names(&c.db).await, ["Ann", "Ben"]);
    assert_eq!(sync_state(&c.db).await.1.as_deref(), Some("t2"));
}

fn page(token: &str, changed: &[&str], removed: &[&str], truncated: bool) -> SyncPage {
    SyncPage {
        sync_token: Some(token.into()),
        changed: changed
            .iter()
            .map(|n| ResourceRef {
                href: url(&format!("{BOOK}{n}")),
                etag: Some(format!("\"{n}\"")),
            })
            .collect(),
        removed: removed.iter().map(|n| url(&format!("{BOOK}{n}"))).collect(),
        truncated,
    }
}

#[tokio::test]
async fn sync_collection_pages_and_resyncs_on_an_invalid_token() {
    let c = cache();
    let dav = FakeCardDav::default();
    dav.book(None, Some("t1"));
    for (i, name) in ["a", "b", "c"].iter().enumerate() {
        dav.put(
            &format!("{name}.vcf"),
            &format!("\"{name}.vcf\""),
            &vcard(name, &format!("Person {i}"), &format!("{name}@example.com")),
        );
    }
    let mut broken = BrokenReports::new();
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(rows(&c.db).await.len(), 3);

    // A truncated (507) page, then the rest.
    dav.put(
        "d.vcf",
        "\"d.vcf\"",
        &vcard("d", "Person 3", "d@example.com"),
    );
    dav.remove("a.vcf");
    dav.page(Ok(page("t2", &["d.vcf"], &[], true)));
    dav.page(Ok(page("t3", &[], &["a.vcf"], false)));
    dav.clear_calls();
    assert_eq!(sync(&c.db, &c.config, &dav, &mut broken).await, 2);
    assert_eq!(
        dav.calls(),
        [
            "list_addressbooks",
            "sync_collection:t1",
            "multiget:1",
            "sync_collection:t2"
        ]
    );
    assert_eq!(names(&c.db).await, ["Person 1", "Person 2", "Person 3"]);
    let book =
        c.db.read(|c| contacts::addressbook(c, ACCOUNT, BOOK))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(book.sync_token.as_deref(), Some("t3"));

    // An expired token falls back to the etag listing.
    dav.page(Err(DavError::InvalidSyncToken));
    dav.remove("b.vcf");
    dav.clear_calls();
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(
        dav.calls(),
        ["list_addressbooks", "sync_collection:t3", "list_etags"]
    );
    assert_eq!(names(&c.db).await, ["Person 2", "Person 3"]);
    assert!(broken.is_empty());

    // A server that refuses the report is not asked again.
    dav.page(Err(DavError::ReportUnsupported("sync-collection")));
    dav.clear_calls();
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(broken.len(), 1);
    dav.clear_calls();
    sync(&c.db, &c.config, &dav, &mut broken).await;
    assert_eq!(dav.calls(), ["list_addressbooks", "list_etags"]);
}

#[tokio::test]
async fn a_new_cache_rebuilds_the_same_contacts_from_the_server() {
    let dav = FakeCardDav::default();
    dav.book(None, None);
    dav.put("ada.vcf", "\"1\"", &vcard("ada", "Ada", "ada@example.com"));
    dav.put("bob.vcf", "\"2\"", &vcard("bob", "Bob", "bob@example.com"));
    let (first, second) = (cache(), cache());
    sync(&first.db, &first.config, &dav, &mut BrokenReports::new()).await;
    sync(&second.db, &second.config, &dav, &mut BrokenReports::new()).await;
    let strip = |rows: Vec<ContactRow>| -> Vec<_> {
        rows.into_iter()
            .map(|r| (r.href, r.etag, r.uid, r.data))
            .collect()
    };
    assert_eq!(strip(rows(&first.db).await), strip(rows(&second.db).await));
    let vcards = |c: &tagmail_store::rusqlite::Connection| {
        contacts::contacts(c)?
            .iter()
            .map(|r| contacts::contact_vcard(c, r.id))
            .collect::<tagmail_store::Result<Vec<_>>>()
    };
    assert_eq!(
        first.db.read(vcards).await.unwrap(),
        second.db.read(vcards).await.unwrap()
    );
}

struct Fixture {
    engine: Engine<FakeAccounts>,
    dav: FakeCardDav,
    connector: FakeConnector,
    stores: Stores,
    _cache: TestCache,
    _dir: TempDir,
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let config = Arc::new(ConfigDb::open(&dir.path().join("config.db")).unwrap());
    let (vault, _) = Vault::create(&MasterKey::generate()).unwrap();
    let sealed = vault.seal(ACCOUNT, IMAP_PASSWORD).unwrap();
    config
        .write(move |tx| {
            tx.execute(
                "INSERT INTO account (id, name, imap_host, imap_port, imap_tls, smtp_host, \
                 smtp_port, smtp_tls, username, secret_ct, secret_nonce, email) \
                 VALUES (?1, 'a', 'imap.example.com', 993, 'tls', 'smtp', 465, 'tls', ?2, ?3, \
                 ?4, ?2)",
                params![ACCOUNT.0, ME, sealed.ciphertext, sealed.nonce],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let cache = open();
    let stores = Stores {
        config,
        vault: Arc::new(vault),
        cache: cache.ctx.cache.clone(),
        blobs: cache.ctx.blobs.clone(),
        feed: cache.feed.clone(),
        uploads: dir.path().join("uploads"),
        outbox: dir.path().join("outbox"),
    };
    let engine = Engine::new(
        stores.clone(),
        FakeAccounts::default(),
        EngineConfig::default(),
    );
    let connector = FakeConnector::default();
    let dav = connector.0.clone();
    dav.book(None, None);
    Fixture {
        engine,
        dav,
        connector,
        stores,
        _cache: cache,
        _dir: dir,
    }
}

impl Fixture {
    /// A discovered account whose address book is cached.
    async fn configured(&self) {
        let config = CarddavConfig {
            home_url: Some(url(HOME).to_string()),
            confirmed_host: Some(HOST.into()),
            status: CarddavStatus::Ok,
            ..CarddavConfig::default()
        };
        self.stores
            .config
            .write(move |tx| carddav::save_carddav(tx, ACCOUNT, &config))
            .await
            .unwrap();
        sync(
            &self.stores.cache,
            &self.stores.config,
            &self.dav,
            &mut BrokenReports::new(),
        )
        .await;
    }

    async fn run_ops(&self) {
        let ops = executor::due(&self.stores).await.unwrap();
        executor::run_account(
            &self.stores,
            &Removing::default(),
            &self.dav,
            &account(),
            ops,
        )
        .await;
    }

    async fn op(&self, op_id: &str) -> ContactOp {
        let op_id = op_id.to_owned();
        self.stores
            .config
            .read(move |c| carddav::load_op(c, &op_id))
            .await
            .unwrap()
            .unwrap()
    }

    async fn submit(&self, op: ContactOp) -> ContactOp {
        self.engine.submit_contact_op(op).await.unwrap()
    }

    async fn cached(&self, uid: &str) -> Option<ContactRow> {
        let uid = uid.to_owned();
        self.stores
            .cache
            .read(move |c| contacts::contacts_by_uid(c, &uid))
            .await
            .unwrap()
            .pop()
    }
}

fn op(op_id: &str, uid: &str, kind: ContactOpKind) -> ContactOp {
    ContactOp::new(
        op_id.into(),
        crate::executor::next_seq(),
        ACCOUNT,
        BOOK.into(),
        uid.into(),
        kind,
        crate::executor::now_secs(),
    )
}

#[tokio::test]
async fn a_create_puts_if_none_match_and_is_idempotent() {
    let f = fixture().await;
    f.configured().await;
    let card = vcard("new@x", "Newman", "new@example.com");
    let create = ContactOp {
        vcard: Some(card.clone()),
        ..op("c1", "new@x", ContactOpKind::Create)
    };
    f.submit(create.clone()).await;
    let again = f
        .submit(ContactOp {
            vcard: Some("other".into()),
            ..create.clone()
        })
        .await;
    assert_eq!(
        again.vcard.as_deref(),
        Some(card.as_str()),
        "the first submission wins"
    );
    f.dav.clear_calls();
    f.run_ops().await;
    assert_eq!(f.dav.calls(), ["put:/ab/main/new@x.vcf if-none-match *"]);
    let done = f.op("c1").await;
    assert_eq!(done.state, OpState::Done, "{done:?}");
    assert_eq!(done.href.as_deref(), Some("/ab/main/new@x.vcf"));
    let cached = f.cached("new@x").await.unwrap();
    assert_eq!(cached.etag, done.if_match);
    assert_eq!(cached.data.name(), "Newman");

    // A create whose PUT landed before a crash finds its own card.
    let replay = ContactOp {
        vcard: Some(card.clone()),
        href: done.href.clone(),
        ..op("c2", "new@x", ContactOpKind::Create)
    };
    f.submit(replay).await;
    f.run_ops().await;
    assert_eq!(f.op("c2").await.state, OpState::Done);
    assert!(f.engine.next_contact_op_seq() > done.seq);
}

#[tokio::test]
async fn a_412_update_merges_other_fields_and_keeps_unknown_properties() {
    let f = fixture().await;
    let base = vcard("ada", "Lovelace", "ada@example.com");
    f.dav.put("ada.vcf", "\"1\"", &base);
    f.configured().await;
    let mut ours = vcard::parse(&base).remove(0);
    ours.title = Some("Countess".into());
    let update = ContactOp {
        href: Some(format!("{BOOK}ada.vcf")),
        vcard: Some(vcard::patch(&base, &ours)),
        base_vcard: Some(base.clone()),
        if_match: Some("\"1\"".into()),
        ..op("u1", "ada", ContactOpKind::Update)
    };
    f.submit(update).await;
    let theirs = base.replace("END:VCARD", "NOTE:met at the club\r\nEND:VCARD");
    f.dav.rewrite_before_next_put("ada.vcf", &theirs);
    f.dav.clear_calls();
    f.run_ops().await;
    let calls = f.dav.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert_eq!(calls[0], "put:/ab/main/ada.vcf if-match \"1\"");
    assert_eq!(calls[1], "get:/ab/main/ada.vcf");
    assert!(
        calls[2].starts_with("put:/ab/main/ada.vcf if-match \"n"),
        "{calls:?}"
    );
    assert_eq!(f.op("u1").await.state, OpState::Done);
    let (_, stored) = f.dav.resource("ada.vcf").unwrap();
    for kept in [
        "TITLE:Countess\r\n",
        "NOTE:met at the club\r\n",
        "PHOTO;ENCODING=b;TYPE=JPEG:AAAA\r\n",
        "item1.X-ABLabel:Club\r\n",
    ] {
        assert!(stored.contains(kept), "lost {kept:?}: {stored}");
    }
    let cached = f.cached("ada").await.unwrap();
    assert_eq!(cached.data.title.as_deref(), Some("Countess"));
    assert_eq!(cached.data.notes.as_deref(), Some("met at the club"));
}

#[tokio::test]
async fn a_412_update_of_the_same_field_is_a_conflict_the_server_wins() {
    let f = fixture().await;
    let base = vcard("ada", "Lovelace", "ada@example.com");
    f.dav.put("ada.vcf", "\"1\"", &base);
    f.configured().await;
    let mut ours = vcard::parse(&base).remove(0);
    ours.title = Some("Countess".into());
    f.submit(ContactOp {
        href: Some(format!("{BOOK}ada.vcf")),
        vcard: Some(vcard::patch(&base, &ours)),
        base_vcard: Some(base.clone()),
        if_match: Some("\"1\"".into()),
        ..op("u1", "ada", ContactOpKind::Update)
    })
    .await;
    let theirs = base.replace("END:VCARD", "TITLE:Mathematician\r\nEND:VCARD");
    f.dav.rewrite_before_next_put("ada.vcf", &theirs);
    f.run_ops().await;
    let failed = f.op("u1").await;
    assert_eq!(failed.state, OpState::Failed);
    assert_eq!(failed.error.as_deref(), Some(executor::CONFLICT));
    assert_eq!(failed.conflict_vcard.as_deref(), Some(theirs.as_str()));
    assert_eq!(
        f.cached("ada").await.unwrap().data.title.as_deref(),
        Some("Mathematician"),
        "the cache shows the server copy"
    );
    assert!(
        f.dav
            .resource("ada.vcf")
            .unwrap()
            .1
            .contains("TITLE:Mathematician")
    );

    // Retried, the edit goes over the server copy.
    f.stores
        .config
        .write(|tx| carddav::retry_op(tx, "u1"))
        .await
        .unwrap();
    f.run_ops().await;
    assert_eq!(f.op("u1").await.state, OpState::Done);
    assert!(
        f.dav
            .resource("ada.vcf")
            .unwrap()
            .1
            .contains("TITLE:Countess")
    );
}

#[tokio::test]
async fn deletes_use_if_match_and_survive_unmodelled_server_changes() {
    let f = fixture().await;
    let base = vcard("ada", "Lovelace", "ada@example.com");
    f.dav.put("ada.vcf", "\"1\"", &base);
    f.dav
        .put("bob.vcf", "\"2\"", &vcard("bob", "Bob", "bob@example.com"));
    f.configured().await;
    // Another client added a photo of its own; nothing Tagmail shows changed.
    f.dav.put("ada.vcf", "\"7\"", &base.replace("AAAA", "BBBB"));
    f.submit(ContactOp {
        href: Some(format!("{BOOK}ada.vcf")),
        base_vcard: Some(base.clone()),
        if_match: Some("\"1\"".into()),
        ..op("d1", "ada", ContactOpKind::Delete)
    })
    .await;
    f.submit(ContactOp {
        href: Some(format!("{BOOK}gone.vcf")),
        if_match: Some("\"3\"".into()),
        ..op("d2", "gone", ContactOpKind::Delete)
    })
    .await;
    f.dav.clear_calls();
    f.run_ops().await;
    assert_eq!(
        f.dav.calls(),
        [
            "delete:/ab/main/ada.vcf \"1\"",
            "get:/ab/main/ada.vcf",
            "delete:/ab/main/ada.vcf \"7\"",
            "delete:/ab/main/gone.vcf \"3\"",
        ]
    );
    assert_eq!(f.op("d1").await.state, OpState::Done);
    assert_eq!(
        f.op("d2").await.state,
        OpState::Done,
        "already gone is done"
    );
    assert!(f.cached("ada").await.is_none());
    assert!(f.cached("bob").await.is_some());
}

#[tokio::test]
async fn network_errors_retry_later_and_running_ops_recover() {
    let f = fixture().await;
    f.configured().await;
    f.submit(ContactOp {
        vcard: Some(vcard("n", "N", "n@example.com")),
        ..op("c1", "n", ContactOpKind::Create)
    })
    .await;
    let later = ContactOp {
        vcard: Some(vcard("n", "N2", "n@example.com")),
        href: Some(format!("{BOOK}n.vcf")),
        ..op("u1", "n", ContactOpKind::Update)
    };
    f.submit(later).await;
    f.dav.fail_next(
        "put",
        DavError::Status {
            status: 503,
            url: url(BOOK),
        },
    );
    f.run_ops().await;
    let waiting = f.op("c1").await;
    assert_eq!(waiting.state, OpState::Pending);
    assert_eq!(waiting.attempts, 1);
    assert!(waiting.next_at.unwrap() > crate::executor::now_secs());
    assert!(waiting.error.unwrap().contains("503"));
    let open = executor::open_ops(&f.stores, ACCOUNT).await;
    assert_eq!(open.len(), 2, "the update waits its turn");
    assert!(executor::due(&f.stores).await.unwrap().is_empty());

    f.stores
        .config
        .write(|tx| {
            tx.execute(
                "UPDATE contact_op SET state = 'running', next_at = NULL WHERE op_id = 'c1'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    executor::recover(&f.stores).await;
    assert_eq!(f.op("c1").await.state, OpState::Pending);
    f.run_ops().await;
    assert_eq!(f.op("c1").await.state, OpState::Done);
    f.run_ops().await;
    assert_eq!(f.op("u1").await.state, OpState::Done);
    assert!(f.dav.resource("n.vcf").unwrap().1.contains("FN:N2"));
}

#[tokio::test]
async fn discovery_reuses_the_imap_login_and_caches_address_books() {
    let f = fixture().await;
    f.dav
        .put("ada.vcf", "\"1\"", &vcard("ada", "Ada", "ada@example.com"));
    f.dav.discovers(found(vec![tagmail_dav::AddressBookInfo {
        href: url(BOOK),
        display_name: Some("Contacts".into()),
        ctag: None,
        sync_token: None,
        supports_sync_collection: false,
    }]));
    f.engine.start_contacts_on(Arc::new(f.connector.clone()));
    let found = f.engine.discover_carddav(ACCOUNT, None).await.unwrap();
    assert_eq!(found.status, CarddavStatus::Ok);
    assert_eq!(found.host.as_deref(), Some(HOST));
    assert_eq!(found.addressbooks.len(), 1);
    assert_eq!(found.addressbooks[0].href, BOOK);
    let config = f
        .stores
        .config
        .read(|c| carddav::load_carddav(c, ACCOUNT))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(config.home_url, Some(url(HOME).to_string()));
    assert_eq!(config.confirmed_host.as_deref(), Some(HOST));
    for _ in 0..POLL_TRIES {
        if f.cached("ada").await.is_some() {
            break;
        }
        tokio::time::sleep(POLL_STEP).await;
    }
    assert!(
        f.cached("ada").await.is_some(),
        "the runner synced after discovery"
    );
    assert!(f.dav.logins().iter().all(|(user, _)| user == ME));
    assert!(
        f.dav.logins().iter().any(|(_, host)| host == HOST),
        "{:?}",
        f.dav.logins()
    );
    assert!(matches!(
        f.engine
            .discover_carddav(ACCOUNT, Some("evil.example".into()))
            .await,
        Err(super::ContactError::HostMismatch)
    ));

    // Ops submitted to the running engine reach the server.
    f.engine
        .submit_contact_op(ContactOp {
            vcard: Some(vcard("bob", "Bob", "bob@example.com")),
            ..op("c9", "bob", ContactOpKind::Create)
        })
        .await
        .unwrap();
    for _ in 0..POLL_TRIES {
        if f.op("c9").await.state == OpState::Done {
            break;
        }
        tokio::time::sleep(POLL_STEP).await;
    }
    assert_eq!(f.op("c9").await.state, OpState::Done);
    assert!(f.dav.resource("bob.vcf").is_some());

    // Removing the account purges its address books.
    f.engine.remove_account(ACCOUNT).await.unwrap();
    let books = f
        .stores
        .cache
        .read(|c| contacts::addressbooks(c, None))
        .await
        .unwrap();
    assert!(books.is_empty(), "{books:?}");
    f.engine.shutdown().await;
}

/// `(entity, id, op, payload)` of every logged change, in order.
async fn change_log(stores: &Stores) -> Vec<(String, i64, String, Option<serde_json::Value>)> {
    stores
        .cache
        .read(|c| {
            let mut stmt =
                c.prepare("SELECT entity, entity_id, op, payload FROM change_log ORDER BY seq")?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get::<_, Option<String>>(3)?
                            .map(|p| serde_json::from_str(&p).unwrap()),
                    ))
                })?
                .collect::<tagmail_store::rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn synced_contacts_and_address_books_are_logged_with_their_dtos() {
    let f = fixture().await;
    f.dav
        .put("ada.vcf", "\"1\"", &vcard("ada", "Ada", "ada@example.com"));
    f.configured().await;
    let log = change_log(&f.stores).await;
    let book = log
        .iter()
        .find(|(e, ..)| e == "addressbook")
        .expect("an addressbook change");
    let book = book.3.as_ref().expect("with its DTO");
    assert_eq!(book["href"], BOOK);
    assert_eq!(book["isDefault"], true, "the only book becomes the default");
    let default = f
        .stores
        .config
        .read(|c| carddav::load_carddav(c, ACCOUNT))
        .await
        .unwrap()
        .unwrap()
        .default_addressbook_href;
    assert_eq!(default.as_deref(), Some(BOOK));
    let contact = log
        .iter()
        .find(|(e, ..)| e == "contact")
        .expect("a contact change");
    assert_eq!(contact.2, "upsert");
    let dto = contact.3.as_ref().expect("a synced upsert carries its DTO");
    assert_eq!(dto["uid"], "ada");
    assert_eq!(dto["syncState"], "synced");
    assert_eq!(dto["addressbookHref"], BOOK);
}

#[tokio::test]
async fn contact_ops_are_listed_retried_and_discarded_beside_mail_ops() {
    use tagmail_api_core::{ContactService, ContactWrite, ContactWriteKind, WriteService};

    let f = fixture().await;
    f.configured().await;
    let write = ContactWrite {
        op_id: "w1".into(),
        account: ACCOUNT,
        addressbook_href: BOOK.into(),
        href: None,
        uid: "new".into(),
        kind: ContactWriteKind::Create,
        vcard: Some(vcard("new", "Newman", "new@example.com")),
        base_vcard: None,
        if_match: None,
    };
    let submitted = f.engine.submit(vec![write.clone()]).await.unwrap();
    assert!(matches!(
        &submitted[..],
        [tagmail_api_core::Submitted::Created(op)] if op.op_id == "w1"
    ));
    let again = f.engine.submit(vec![write]).await.unwrap();
    assert!(matches!(
        &again[..],
        [tagmail_api_core::Submitted::Existing(_)]
    ));
    assert_eq!(
        f.engine.existing("w1".into()).await.unwrap().unwrap().op_id,
        "w1"
    );
    let listed = f.engine.ops(None).await.unwrap();
    let op = listed.iter().find(|o| o.op_id == "w1").unwrap();
    assert_eq!(op.domain, tagmail_api_core::ops_dto::OpDomainDto::Contact);
    assert_eq!(op.kind, tagmail_api_core::ops_dto::OpKindDto::ContactCreate);
    assert_eq!(op.contact.as_ref().unwrap().name.as_deref(), Some("Newman"));
    assert!(matches!(
        f.engine.retry_op("w1".into()).await,
        Err(tagmail_api_core::WriteError::Conflict(_))
    ));

    // A failed op is retried, then discarded with its pending contact.
    let mut failed = f.op("w1").await;
    failed.state = OpState::Failed;
    failed.error = Some("boom".into());
    let saved = failed.clone();
    f.stores
        .config
        .write(move |tx| carddav::save_op_state(tx, &saved))
        .await
        .unwrap();
    let retried = f.engine.retry_op("w1".into()).await.unwrap();
    assert_eq!(
        retried.status,
        tagmail_api_core::ops_dto::OpStatusDto::Pending
    );
    f.engine.discard_op("w1".into()).await.unwrap();
    assert!(f.engine.ops(None).await.unwrap().is_empty());
    let log = change_log(&f.stores).await;
    let last_op = log.iter().rev().find(|(e, ..)| e == "contact_op").unwrap();
    assert_eq!(last_op.2, "delete");
    assert_eq!(last_op.3, Some(serde_json::json!({ "opId": "w1" })));
    let last_contact = log.iter().rev().find(|(e, ..)| e == "contact").unwrap();
    assert_eq!(
        (last_contact.1, last_contact.2.as_str()),
        (-failed.seq, "delete"),
        "the pending contact goes with its op"
    );
}

#[tokio::test]
async fn a_retried_conflict_keeps_the_servers_other_changes() {
    use tagmail_api_core::WriteService;

    let f = fixture().await;
    let base = vcard("ada", "Lovelace", "ada@example.com");
    f.dav.put("ada.vcf", "\"1\"", &base);
    f.configured().await;
    let mut ours = vcard::parse(&base).remove(0);
    ours.title = Some("Countess".into());
    f.submit(ContactOp {
        href: Some(format!("{BOOK}ada.vcf")),
        vcard: Some(vcard::patch(&base, &ours)),
        base_vcard: Some(base.clone()),
        if_match: Some("\"1\"".into()),
        ..op("u1", "ada", ContactOpKind::Update)
    })
    .await;
    // The server changed the same field, and a phone.
    let theirs = base.replace("END:VCARD", "TITLE:Mathematician\r\nTEL:+44 1\r\nEND:VCARD");
    f.dav.rewrite_before_next_put("ada.vcf", &theirs);
    f.run_ops().await;
    assert_eq!(f.op("u1").await.error.as_deref(), Some(executor::CONFLICT));

    f.engine.retry_op("u1".into()).await.unwrap();
    let retried = f.op("u1").await;
    assert_eq!(retried.base_vcard.as_deref(), Some(theirs.as_str()));
    // Before the retry lands the server changes once more: the 412 merges
    // over it without reverting the earlier server edit.
    let later = theirs.replace("END:VCARD", "NOTE:later\r\nEND:VCARD");
    f.dav.rewrite_before_next_put("ada.vcf", &later);
    f.run_ops().await;
    assert_eq!(f.op("u1").await.state, OpState::Done);
    let stored = f.dav.resource("ada.vcf").unwrap().1;
    for kept in [
        "TITLE:Countess",
        "TEL:+44 1",
        "NOTE:later",
        "PHOTO;ENCODING=b;TYPE=JPEG:AAAA",
        "item1.X-ABLabel:Club",
    ] {
        assert!(stored.contains(kept), "lost {kept:?}: {stored}");
    }
    assert!(!stored.contains("Mathematician"), "{stored}");
}

#[tokio::test]
async fn an_update_without_an_etag_merges_over_the_server_copy() {
    let f = fixture().await;
    let base = vcard("ada", "Lovelace", "ada@example.com");
    f.dav.put("ada.vcf", "\"1\"", &base);
    f.configured().await;
    let theirs = base.replace("END:VCARD", "TEL:+44 1\r\nEND:VCARD");
    f.dav.put("ada.vcf", "\"2\"", &theirs);
    let mut ours = vcard::parse(&base).remove(0);
    ours.title = Some("Countess".into());
    f.submit(ContactOp {
        href: Some(format!("{BOOK}ada.vcf")),
        vcard: Some(vcard::patch(&base, &ours)),
        base_vcard: Some(base.clone()),
        if_match: None,
        ..op("u1", "ada", ContactOpKind::Update)
    })
    .await;
    f.dav.clear_calls();
    f.run_ops().await;
    assert_eq!(
        f.dav.calls(),
        [
            "get:/ab/main/ada.vcf",
            "put:/ab/main/ada.vcf if-match \"2\""
        ]
    );
    let stored = f.dav.resource("ada.vcf").unwrap().1;
    assert!(stored.contains("TITLE:Countess") && stored.contains("TEL:+44 1"));
}

#[tokio::test]
async fn a_delete_over_a_changed_contact_keeps_the_server_copy() {
    let f = fixture().await;
    let base = vcard("ada", "Lovelace", "ada@example.com");
    f.dav.put("ada.vcf", "\"1\"", &base);
    f.configured().await;
    let theirs = base.replace("END:VCARD", "TITLE:Mathematician\r\nEND:VCARD");
    f.dav.put("ada.vcf", "\"2\"", &theirs);
    f.submit(ContactOp {
        href: Some(format!("{BOOK}ada.vcf")),
        base_vcard: Some(base.clone()),
        if_match: Some("\"1\"".into()),
        ..op("d1", "ada", ContactOpKind::Delete)
    })
    .await;
    f.run_ops().await;
    let failed = f.op("d1").await;
    assert_eq!(failed.error.as_deref(), Some(executor::CONFLICT));
    assert_eq!(failed.conflict_vcard.as_deref(), Some(theirs.as_str()));
    assert_eq!(failed.conflict_etag.as_deref(), Some("\"2\""));
    assert!(f.dav.resource("ada.vcf").is_some());
}

#[tokio::test]
async fn a_create_whose_uid_is_taken_is_not_retried() {
    use tagmail_api_core::WriteService;

    let f = fixture().await;
    f.dav.put(
        "dup.vcf",
        "\"1\"",
        &vcard("dup", "Other", "other@example.com"),
    );
    f.configured().await;
    f.submit(ContactOp {
        vcard: Some(vcard("dup", "Mine", "mine@example.com")),
        ..op("c1", "dup", ContactOpKind::Create)
    })
    .await;
    f.run_ops().await;
    assert_eq!(f.op("c1").await.state, OpState::Failed);
    assert!(matches!(
        f.engine.retry_op("c1".into()).await,
        Err(tagmail_api_core::WriteError::Conflict(_))
    ));
    assert_eq!(f.op("c1").await.state, OpState::Failed);
    f.engine.discard_op("c1".into()).await.unwrap();
}

#[tokio::test]
async fn an_unconfirmed_host_gets_no_login_and_keeps_the_cache() {
    let f = fixture().await;
    f.dav
        .put("ada.vcf", "\"1\"", &vcard("ada", "Ada", "ada@example.com"));
    f.configured().await;
    f.stores
        .config
        .write(|tx| {
            let mut c = carddav::load_carddav(tx, ACCOUNT)?.unwrap();
            c.status = CarddavStatus::NeedsConfirmation;
            c.pending_host = Some("evil.example".into());
            carddav::save_carddav(tx, ACCOUNT, &c)
        })
        .await
        .unwrap();
    f.submit(ContactOp {
        href: Some(format!("{BOOK}ada.vcf")),
        base_vcard: Some(vcard("ada", "Ada", "ada@example.com")),
        if_match: Some("\"1\"".into()),
        ..op("d1", "ada", ContactOpKind::Delete)
    })
    .await;
    let mut runner = sync::Runner {
        stores: f.stores.clone(),
        connector: Arc::new(f.connector.clone()),
        removing: Removing::default(),
        broken: BrokenReports::new(),
    };
    f.dav.clear_calls();
    runner.poll().await;
    assert!(f.dav.calls().is_empty(), "{:?}", f.dav.calls());
    assert!(f.dav.logins().is_empty(), "{:?}", f.dav.logins());
    let waiting = f.op("d1").await;
    assert_eq!(waiting.state, OpState::Pending);
    assert_eq!(waiting.attempts, 0, "waiting for the owner is no attempt");
    assert!(waiting.next_at.is_some());
    assert!(f.cached("ada").await.is_some(), "the cache stays");

    // Without a confirmed host, the home's host is no stand-in.
    f.stores
        .config
        .write(|tx| {
            let mut c = carddav::load_carddav(tx, ACCOUNT)?.unwrap();
            c.status = CarddavStatus::Ok;
            c.pending_host = None;
            c.confirmed_host = None;
            carddav::save_carddav(tx, ACCOUNT, &c)
        })
        .await
        .unwrap();
    let account = super::load(&f.stores, ACCOUNT).await.unwrap().unwrap();
    assert!(matches!(
        runner.connect(&account),
        Err(sync::SyncError::Unconfirmed)
    ));
}
