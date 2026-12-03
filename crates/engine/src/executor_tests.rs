//! Ops and label jobs end to end against the fake server: optimistic
//! overlay, execution on every copy, failures, restarts and cache wipes.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tagmail_api_core::dto::SpecialUseDto;
use tagmail_api_core::ops_dto::{LabelPatchDto, MailboxRefDto, NewLabelDto, OpStatusDto};
use tagmail_api_core::{AccountRegistry, ChangeFeed, OpMailbox, OpRequest, Submitted};
use tagmail_core::ops::OpKind;
use tagmail_core::{AccountId, ChangeCursor, MailboxRowId, SpecialUse, ThreadId};
use tagmail_imap::{Flag, PoolConfig};
use tagmail_store::{BlobStore, CacheDb, ConfigDb, MasterKey, Vault};
use tempfile::TempDir;
use tokio::time::Instant;

use crate::fake::{FakeConnector, FakeMsg, Shared, lock, server};
use crate::supervisor::{Engine, EngineConfig, Stores};

const CAPS: &[&str] = &[
    "IMAP4rev1",
    "ENABLE",
    "IDLE",
    "CONDSTORE",
    "QRESYNC",
    "UIDPLUS",
    "MOVE",
];

struct Fixture {
    engine: Engine<FakeConnector>,
    stores: Stores,
    dir: Arc<TempDir>,
}

async fn config_db(path: &Path) -> (Arc<ConfigDb>, Arc<Vault>) {
    let config = Arc::new(ConfigDb::open(&path.join("config.db")).unwrap());
    let (vault, _) = Vault::create(&MasterKey::generate()).unwrap();
    let sealed = vault.seal(AccountId(1), "secret").unwrap();
    config
        .write(move |tx| {
            tx.execute(
                "INSERT OR IGNORE INTO account (id, name, imap_host, imap_port, imap_tls, \
                 smtp_host, smtp_port, smtp_tls, username, secret_ct, secret_nonce) \
                 VALUES (1, 'a', 'imap', 993, 'tls', 'smtp', 465, 'tls', 'u', ?1, ?2)",
                tagmail_store::rusqlite::params![sealed.ciphertext, sealed.nonce],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (config, Arc::new(vault))
}

fn open_cache(dir: &Path) -> (Arc<CacheDb>, Arc<BlobStore>, Arc<ChangeFeed>) {
    let cache = Arc::new(CacheDb::open(&dir.join("cache.db")).unwrap());
    let blobs = Arc::new(BlobStore::open(&dir.join("blobs")).unwrap());
    let feed = Arc::new(ChangeFeed::new(ChangeCursor {
        epoch: cache.epoch(),
        seq: 0,
    }));
    (cache, blobs, feed)
}

fn engine(srv: &Shared, stores: Stores) -> Engine<FakeConnector> {
    let config = EngineConfig {
        poll_interval: Duration::from_millis(200),
        retry_min: Duration::from_millis(50),
        retry_max: Duration::from_millis(200),
        pool: PoolConfig {
            auth_backoff_base: Duration::from_secs(60),
            ..PoolConfig::default()
        },
        ..EngineConfig::default()
    };
    Engine::new(stores, FakeConnector(srv.clone()), config)
}

async fn fixture(srv: &Shared) -> Fixture {
    let dir = Arc::new(TempDir::new().unwrap());
    let (config, vault) = config_db(dir.path()).await;
    let (cache, blobs, feed) = open_cache(dir.path());
    let stores = Stores {
        config,
        vault,
        cache,
        blobs,
        feed,
        uploads: dir.path().join("uploads"),
        outbox: dir.path().join("outbox"),
    };
    Fixture {
        engine: engine(srv, stores.clone()),
        stores,
        dir,
    }
}

impl Fixture {
    /// The same databases under a new engine, as after a restart; with
    /// `wipe` the cache and blobs start empty.
    async fn restart(self, srv: &Shared, wipe: bool) -> Fixture {
        self.engine.shutdown().await;
        let mut stores = self.stores.clone();
        if wipe {
            for f in ["cache.db", "cache.db-wal", "cache.db-shm"] {
                let _ = std::fs::remove_file(self.dir.path().join(f));
            }
            std::fs::remove_dir_all(self.dir.path().join("blobs")).unwrap();
            let (cache, blobs, feed) = open_cache(self.dir.path());
            stores = Stores {
                cache,
                blobs,
                feed,
                ..stores
            };
        }
        Fixture {
            engine: engine(srv, stores.clone()),
            stores,
            dir: self.dir,
        }
    }

    async fn query<T: Send + 'static>(
        &self,
        sql: &'static str,
        f: impl Fn(&tagmail_store::rusqlite::Row<'_>) -> tagmail_store::rusqlite::Result<T>
        + Send
        + 'static,
    ) -> Vec<T> {
        self.stores
            .cache
            .read(move |c| {
                let mut stmt = c.prepare(sql)?;
                let rows = stmt
                    .query_map([], |r| f(r))?
                    .collect::<tagmail_store::rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap()
    }

    async fn all_live(&self) -> bool {
        let states = self
            .query("SELECT sync_state FROM mailbox", |r| r.get::<_, String>(0))
            .await;
        !states.is_empty() && states.iter().all(|s| s == "live")
    }

    async fn thread_of(&self, msgid: &'static str) -> ThreadId {
        let rows = self
            .query("SELECT thread_id, msgid_hdr FROM message", |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .await;
        ThreadId(
            rows.into_iter()
                .find(|(_, m)| m.as_deref() == Some(msgid))
                .unwrap()
                .0,
        )
    }

    async fn mailbox_id(&self, name: &'static str) -> i64 {
        self.query("SELECT id, name FROM mailbox", |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .await
        .into_iter()
        .find(|(_, n)| n == name)
        .unwrap()
        .0
    }

    /// Mailbox names whose thread list shows `thread`.
    async fn lists(&self, thread: ThreadId) -> Vec<String> {
        let mut out: Vec<String> = self
            .query(
                "SELECT tm.thread_id, mb.name FROM thread_mailbox tm \
                 JOIN mailbox mb ON mb.id = tm.mailbox_id",
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .await
            .into_iter()
            .filter(|(t, _)| *t == thread.0)
            .map(|(_, n)| n)
            .collect();
        out.sort();
        out
    }

    async fn unread(&self, thread: ThreadId) -> u32 {
        self.query("SELECT id, unread_count FROM thread", |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?))
        })
        .await
        .into_iter()
        .find(|(t, _)| *t == thread.0)
        .unwrap()
        .1
    }

    async fn labels_of(&self, msgid: &'static str) -> Vec<String> {
        let mut out: Vec<String> = self
            .query(
                "SELECT m.msgid_hdr, l.label_key FROM message_label ml \
                 JOIN message m ON m.id = ml.message_id JOIN label l ON l.id = ml.label_id",
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?)),
            )
            .await
            .into_iter()
            .filter(|(m, _)| m.as_deref() == Some(msgid))
            .map(|(_, k)| k)
            .collect();
        out.sort();
        out
    }

    fn labels_degraded(&self) -> bool {
        self.engine
            .runtime_status(AccountId(1))
            .is_some_and(|s| s.degraded.contains(&"labels_degraded".to_owned()))
    }

    async fn status(&self, op_id: &str) -> OpStatusDto {
        self.engine.op_dto(op_id.to_owned()).await.unwrap().status
    }
}

async fn resync(s: &mut crate::fake::FakeSession, ctx: &crate::ctx::Ctx) {
    for row in crate::sync::list(s, ctx).await.unwrap() {
        crate::sync::sync_mailbox(s, ctx, &row, &|| false)
            .await
            .unwrap();
    }
}

async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn op(id: &str, kind: OpKind, thread: ThreadId) -> OpRequest {
    OpRequest {
        op_id: id.to_owned(),
        kind,
        thread_ids: vec![thread],
        email_ids: Vec::new(),
        label: None,
        mailbox: None,
    }
}

fn created(s: Submitted) -> tagmail_api_core::ops_dto::OpDto {
    match s {
        Submitted::Created(dto) => dto,
        Submitted::Existing(dto) => panic!("not created: {dto:?}"),
    }
}

fn msg(id: &str, subject: &str, date: i64) -> FakeMsg {
    FakeMsg::new(id, subject, "ann@x", "me@x", date)
}

#[tokio::test]
async fn label_applies_to_every_copy_at_once_and_on_the_server() {
    let srv = server(CAPS);
    let uid = lock(&srv).append("INBOX", msg("a1@x", "Plan", 1_790_000_000));
    let copy = lock(&srv).copy_msg("INBOX", uid, "Archive");
    lock(&srv).set_flags("Archive", copy, &[Flag::Keyword("$label_Other".into())]);
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    f.engine
        .create_label(NewLabelDto {
            name: "Work".into(),
            color: Some("#AA0000".into()),
        })
        .await
        .unwrap();
    let thread = f.thread_of("a1@x").await;

    let mut add = op("op-1", OpKind::LabelAdd, thread);
    add.label = Some("work".into());
    let dto = created(f.engine.queue_op(add.clone()).await.unwrap());
    assert_eq!(dto.status, OpStatusDto::Pending);
    assert!(
        f.labels_of("a1@x").await.contains(&"work".to_owned()),
        "visible before the server has it"
    );

    eventually("keyword on both copies", || async {
        let mut s = lock(&srv);
        let inbox = s.flags_of("INBOX", uid);
        let archive = s.flags_of("Archive", copy);
        inbox == ["$label_Work"] && archive == ["$label_Other", "$label_Work"]
    })
    .await;
    eventually("op done", || async {
        f.status("op-1").await == OpStatusDto::Done
    })
    .await;
    eventually("labels kept after the op", || async {
        f.labels_of("a1@x").await == ["other", "work"]
    })
    .await;
    match f.engine.queue_op(add).await.unwrap() {
        Submitted::Existing(d) => assert_eq!(d.status, OpStatusDto::Done),
        Submitted::Created(_) => panic!("replayed op ran twice"),
    }

    let mut remove = op("op-2", OpKind::LabelRemove, thread);
    remove.label = Some("other".into());
    created(f.engine.queue_op(remove).await.unwrap());
    assert_eq!(f.labels_of("a1@x").await, ["work"]);
    eventually("keyword removed from the one copy", || async {
        lock(&srv).flags_of("Archive", copy) == ["$label_Work"]
    })
    .await;
    f.engine.shutdown().await;
}

#[tokio::test]
async fn failed_op_reverts_the_overlay_until_retried() {
    let srv = server(CAPS);
    let uid = lock(&srv).append("INBOX", msg("r1@x", "Read me", 1_790_000_000));
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let thread = f.thread_of("r1@x").await;
    lock(&srv).fail_stores = true;

    created(
        f.engine
            .queue_op(op("read-1", OpKind::MarkRead, thread))
            .await
            .unwrap(),
    );
    assert_eq!(f.unread(thread).await, 0, "optimistic");
    eventually("visible failure", || async {
        f.status("read-1").await == OpStatusDto::Failed
    })
    .await;
    let failed = f.engine.list_ops(Some(OpStatusDto::Failed)).await.unwrap();
    assert_eq!(failed.len(), 1);
    assert!(
        failed[0]
            .error
            .as_deref()
            .unwrap()
            .contains("store refused")
    );
    eventually("reverted to the server state", || async {
        f.unread(thread).await == 1
    })
    .await;

    lock(&srv).fail_stores = false;
    f.engine.retry_failed_op("read-1".into()).await.unwrap();
    assert_eq!(f.unread(thread).await, 0);
    eventually("applied after retry", || async {
        lock(&srv).flags_of("INBOX", uid) == ["\\Seen"]
    })
    .await;
    eventually("done", || async {
        f.status("read-1").await == OpStatusDto::Done
    })
    .await;

    lock(&srv).fail_stores = true;
    created(
        f.engine
            .queue_op(op("unread-1", OpKind::MarkUnread, thread))
            .await
            .unwrap(),
    );
    eventually("second failure", || async {
        f.status("unread-1").await == OpStatusDto::Failed
    })
    .await;
    f.engine.discard_op_id("unread-1".into()).await.unwrap();
    assert!(
        matches!(
            f.engine
                .queue_op(op("unread-1", OpKind::MarkUnread, thread))
                .await,
            Err(tagmail_api_core::WriteError::Conflict(_))
        ),
        "a discarded op id is never reused"
    );
    assert_eq!(f.unread(thread).await, 0);
    f.engine.shutdown().await;
}

#[tokio::test]
async fn label_the_server_did_not_keep_fails_visibly() {
    let srv = server(CAPS);
    let uid = lock(&srv).append("INBOX", msg("k1@x", "Plan", 1_790_000_000));
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    f.engine
        .create_label(NewLabelDto {
            name: "Work".into(),
            color: None,
        })
        .await
        .unwrap();
    let thread = f.thread_of("k1@x").await;
    lock(&srv).drop_keywords = true;

    let mut add = op("kw-1", OpKind::LabelAdd, thread);
    add.label = Some("work".into());
    created(f.engine.queue_op(add).await.unwrap());
    eventually("visible failure", || async {
        f.status("kw-1").await == OpStatusDto::Failed
    })
    .await;
    let failed = f.engine.op_dto("kw-1".into()).await.unwrap();
    assert!(
        failed
            .error
            .as_deref()
            .unwrap()
            .contains("did not keep the label \u{201c}Work\u{201d}"),
        "{failed:?}"
    );
    assert!(lock(&srv).flags_of("INBOX", uid).is_empty());
    eventually("label rolled back", || async {
        f.labels_of("k1@x").await.is_empty()
    })
    .await;
    assert!(f.labels_degraded(), "the account shows it");

    lock(&srv).drop_keywords = false;
    f.engine.retry_failed_op("kw-1".into()).await.unwrap();
    eventually("done after retry", || async {
        f.status("kw-1").await == OpStatusDto::Done
    })
    .await;
    assert_eq!(lock(&srv).flags_of("INBOX", uid), ["$label_Work"]);
    assert!(!f.labels_degraded(), "cleared by a label the server kept");
    f.engine.shutdown().await;
}

#[tokio::test]
async fn store_retries_only_the_message_changed_concurrently() {
    let srv = server(CAPS);
    let first = lock(&srv).append("INBOX", msg("m1@x", "Plan", 1_790_000_000));
    let second = lock(&srv).append(
        "INBOX",
        msg("m2@x", "Re: Plan", 1_790_000_100).refs(&["m1@x"]),
    );
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let thread = f.thread_of("m1@x").await;
    assert_eq!(f.thread_of("m2@x").await, thread);
    {
        let mut s = lock(&srv);
        s.change_before_store = vec![second];
        s.stores.clear();
        s.fetches.clear();
    }

    created(
        f.engine
            .queue_op(op("mod-1", OpKind::Star, thread))
            .await
            .unwrap(),
    );
    eventually("op done", || async {
        f.status("mod-1").await == OpStatusDto::Done
    })
    .await;
    f.engine.shutdown().await;
    let mut s = lock(&srv);
    let stores: Vec<Vec<u32>> = s.stores.iter().map(|l| l.uids.clone()).collect();
    assert_eq!(stores, [vec![first, second], vec![second]]);
    assert!(
        s.fetches.iter().any(|l| !l.full && l.uids == [second]),
        "the changed message re-read alone: {:?}",
        s.fetches
    );
    assert_eq!(s.flags_of("INBOX", first), ["\\Flagged"]);
    assert_eq!(s.flags_of("INBOX", second), ["\\Flagged"]);
}

#[tokio::test]
async fn archive_leaves_inbox_at_once_and_moves_on_the_server() {
    let srv = server(CAPS);
    lock(&srv).append("INBOX", msg("ar@x", "Old news", 1_790_000_000));
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let thread = f.thread_of("ar@x").await;
    assert_eq!(f.lists(thread).await, ["INBOX"]);

    created(
        f.engine
            .queue_op(op("arch-1", OpKind::Archive, thread))
            .await
            .unwrap(),
    );
    assert_eq!(f.lists(thread).await, ["Archive"], "optimistic");
    eventually("moved on the server", || async {
        let mut s = lock(&srv);
        s.uid_of("INBOX", "ar@x").is_none() && s.uid_of("Archive", "ar@x").is_some()
    })
    .await;
    eventually("done", || async {
        f.status("arch-1").await == OpStatusDto::Done
    })
    .await;
    eventually("cache follows", || async {
        f.lists(thread).await == ["Archive"]
    })
    .await;

    created(
        f.engine
            .queue_op(op("unarch-1", OpKind::Unarchive, thread))
            .await
            .unwrap(),
    );
    assert_eq!(f.lists(thread).await, ["INBOX"]);
    eventually("back in INBOX", || async {
        lock(&srv).uid_of("INBOX", "ar@x").is_some()
    })
    .await;
    f.engine.shutdown().await;
}

#[tokio::test]
async fn gmail_mode_archives_by_leaving_inbox_for_all() {
    let srv = server(CAPS);
    lock(&srv).add_mailbox("[Gmail]/All", Some(SpecialUse::All), 400);
    let uid = lock(&srv).append("INBOX", msg("g1@x", "Gmail", 1_790_000_000));
    lock(&srv).copy_msg("INBOX", uid, "[Gmail]/All");
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let thread = f.thread_of("g1@x").await;

    created(
        f.engine
            .queue_op(op("g-arch", OpKind::Archive, thread))
            .await
            .unwrap(),
    );
    assert_eq!(f.lists(thread).await, ["[Gmail]/All"]);
    eventually("left INBOX", || async {
        lock(&srv).uid_of("INBOX", "g1@x").is_none()
    })
    .await;
    assert!(
        lock(&srv).uid_of("Archive", "g1@x").is_none(),
        "Gmail mode never uses \\Archive"
    );
    eventually("done", || async {
        f.status("g-arch").await == OpStatusDto::Done
    })
    .await;

    created(
        f.engine
            .queue_op(op("g-unarch", OpKind::Unarchive, thread))
            .await
            .unwrap(),
    );
    eventually("copied back to INBOX", || async {
        lock(&srv).uid_of("INBOX", "g1@x").is_some()
    })
    .await;
    assert!(
        lock(&srv).uid_of("[Gmail]/All", "g1@x").is_some(),
        "still in \\All"
    );
    f.engine.shutdown().await;
}

/// Dovecot with an `INBOX.` personal namespace and no SPECIAL-USE
/// attributes: every folder lives under INBOX, delimited by `.`.
fn inbox_namespace_server() -> Shared {
    let srv = server(CAPS);
    {
        let mut s = lock(&srv);
        s.delimiter = '.';
        s.mailboxes.retain(|m| m.name == "INBOX");
        s.add_mailbox("INBOX.Sent", None, 200);
        s.add_mailbox("INBOX.Drafts", None, 300);
    }
    srv
}

/// A Hetzner mailbox as recorded on 2026-12-02 (`docs/servers.md`):
/// `INBOX.` namespace, special-use attributes on the standard folders,
/// junk named `spambucket`, no Archive.
fn hetzner_server() -> Shared {
    let srv = inbox_namespace_server();
    {
        let mut s = lock(&srv);
        s.mailboxes.retain(|m| m.name == "INBOX");
        s.namespace = Some("INBOX.".into());
        s.add_mailbox("INBOX.Trash", Some(SpecialUse::Trash), 200);
        s.add_mailbox("INBOX.Sent", Some(SpecialUse::Sent), 300);
        s.add_mailbox("INBOX.Drafts", Some(SpecialUse::Drafts), 400);
        s.add_mailbox("INBOX.Templates", None, 500);
        s.add_mailbox("INBOX.spambucket", Some(SpecialUse::Junk), 600);
    }
    srv
}

/// Junk is the server's `\Junk` folder, not a second `INBOX.Junk`.
#[tokio::test]
async fn spam_uses_the_hetzner_spambucket() {
    let srv = hetzner_server();
    lock(&srv).append("INBOX", msg("spam@x", "Spam me", 1_790_000_000));
    lock(&srv).append("INBOX", msg("bin@x", "Bin me", 1_790_000_100));
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let (spam, bin) = (f.thread_of("spam@x").await, f.thread_of("bin@x").await);

    created(
        f.engine
            .queue_op(op("spam-hz", OpKind::Spam, spam))
            .await
            .unwrap(),
    );
    created(
        f.engine
            .queue_op(op("trash-hz", OpKind::Trash, bin))
            .await
            .unwrap(),
    );
    eventually("done", || async {
        f.status("spam-hz").await == OpStatusDto::Done
            && f.status("trash-hz").await == OpStatusDto::Done
    })
    .await;
    {
        let mut s = lock(&srv);
        assert!(s.uid_of("INBOX.spambucket", "spam@x").is_some());
        assert!(s.uid_of("INBOX.Trash", "bin@x").is_some());
        assert!(s.uid_of("INBOX", "spam@x").is_none());
        assert!(
            s.mailboxes.iter().all(|m| m.name != "INBOX.Junk"),
            "no second junk folder"
        );
    }
    f.engine.shutdown().await;
}

#[tokio::test]
async fn trash_finds_the_trash_under_the_inbox_namespace() {
    let srv = inbox_namespace_server();
    lock(&srv).add_mailbox("INBOX.Trash", None, 400);
    lock(&srv).append("INBOX", msg("ns@x", "Bin me", 1_790_000_000));
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let thread = f.thread_of("ns@x").await;

    created(
        f.engine
            .queue_op(op("trash-ns", OpKind::Trash, thread))
            .await
            .unwrap(),
    );
    eventually("done", || async {
        f.status("trash-ns").await == OpStatusDto::Done
    })
    .await;
    {
        let mut s = lock(&srv);
        assert!(s.uid_of("INBOX.Trash", "ns@x").is_some());
        assert!(s.uid_of("INBOX", "ns@x").is_none());
    }
    f.engine.shutdown().await;
}

#[tokio::test]
async fn trash_and_junk_are_created_under_the_inbox_namespace() {
    let srv = inbox_namespace_server();
    lock(&srv).append("INBOX", msg("bin@x", "Bin me", 1_790_000_000));
    lock(&srv).append("INBOX", msg("spam@x", "Spam me", 1_790_000_100));
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let (bin, spam) = (f.thread_of("bin@x").await, f.thread_of("spam@x").await);

    created(
        f.engine
            .queue_op(op("trash-new", OpKind::Trash, bin))
            .await
            .unwrap(),
    );
    created(
        f.engine
            .queue_op(op("spam-new", OpKind::Spam, spam))
            .await
            .unwrap(),
    );
    eventually("done", || async {
        f.status("trash-new").await == OpStatusDto::Done
            && f.status("spam-new").await == OpStatusDto::Done
    })
    .await;
    {
        let mut s = lock(&srv);
        assert!(s.uid_of("INBOX.Trash", "bin@x").is_some());
        assert!(s.uid_of("INBOX.Junk", "spam@x").is_some());
        assert!(s.uid_of("INBOX", "bin@x").is_none());
        assert!(s.uid_of("INBOX", "spam@x").is_none());
    }
    f.engine.shutdown().await;
}

/// A fresh account with only INBOX, so no other folder shows where the
/// namespace is; only NAMESPACE does.
#[tokio::test]
async fn trash_is_created_in_the_personal_namespace() {
    let srv = inbox_namespace_server();
    {
        let mut s = lock(&srv);
        s.mailboxes.retain(|m| m.name == "INBOX");
        s.namespace = Some("INBOX.".into());
        s.append("INBOX", msg("fresh@x", "Bin me", 1_790_000_000));
    }
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let thread = f.thread_of("fresh@x").await;

    created(
        f.engine
            .queue_op(op("trash-fresh", OpKind::Trash, thread))
            .await
            .unwrap(),
    );
    eventually("done", || async {
        f.status("trash-fresh").await == OpStatusDto::Done
    })
    .await;
    {
        let mut s = lock(&srv);
        assert!(s.uid_of("INBOX.Trash", "fresh@x").is_some());
        assert!(s.uid_of("INBOX", "fresh@x").is_none());
    }
    f.engine.shutdown().await;
}

#[tokio::test]
async fn move_and_trash_fail_visibly_without_a_destination() {
    let srv = server(CAPS);
    lock(&srv).add_mailbox("Projects", None, 500);
    lock(&srv).fail_creates = true;
    lock(&srv).append("INBOX", msg("mv@x", "Move me", 1_790_000_000));
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let thread = f.thread_of("mv@x").await;

    created(
        f.engine
            .queue_op(op("trash-1", OpKind::Trash, thread))
            .await
            .unwrap(),
    );
    eventually("Trash not created", || async {
        f.status("trash-1").await == OpStatusDto::Failed
    })
    .await;
    let err = f
        .engine
        .op_dto("trash-1".into())
        .await
        .unwrap()
        .error
        .unwrap();
    assert!(err.contains("creating Trash failed"), "{err}");
    eventually("back in INBOX, not misapplied", || async {
        f.lists(thread).await == ["INBOX"]
    })
    .await;

    let projects = f.mailbox_id("Projects").await;
    let mut mv = op("move-1", OpKind::Move, thread);
    mv.mailbox = Some(OpMailbox::Id(MailboxRowId(projects)));
    created(f.engine.queue_op(mv).await.unwrap());
    assert_eq!(f.lists(thread).await, ["Projects"]);
    eventually("moved", || async {
        lock(&srv).uid_of("Projects", "mv@x").is_some()
    })
    .await;
    f.engine.shutdown().await;
}

#[tokio::test]
async fn moves_by_mailbox_reference_resolve_or_fail_visibly() {
    let srv = server(CAPS);
    lock(&srv).append("INBOX", msg("ref1@x", "By use", 1_790_000_000));
    lock(&srv).append("INBOX", msg("ref2@x", "Nowhere", 1_790_000_100));
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let (by_use, nowhere) = (f.thread_of("ref1@x").await, f.thread_of("ref2@x").await);

    let mut archive = op("ref-archive", OpKind::Move, by_use);
    archive.mailbox = Some(OpMailbox::Ref(MailboxRefDto {
        name: "Renamed meanwhile".into(),
        special_use: Some(SpecialUseDto::Archive),
        uidvalidity: None,
    }));
    created(f.engine.queue_op(archive).await.unwrap());
    eventually("moved into \\Archive", || async {
        let mut s = lock(&srv);
        s.uid_of("Archive", "ref1@x").is_some() && s.uid_of("INBOX", "ref1@x").is_none()
    })
    .await;
    eventually("done", || async {
        f.status("ref-archive").await == OpStatusDto::Done
    })
    .await;

    let mut lost = op("ref-lost", OpKind::Move, nowhere);
    lost.mailbox = Some(OpMailbox::Ref(MailboxRefDto {
        name: "Gone".into(),
        special_use: None,
        uidvalidity: Some(4242),
    }));
    created(f.engine.queue_op(lost).await.unwrap());
    eventually("failed", || async {
        f.status("ref-lost").await == OpStatusDto::Failed
    })
    .await;
    let dto = f.engine.op_dto("ref-lost".into()).await.unwrap();
    assert_eq!(dto.error.as_deref(), Some("mailbox not found"));
    assert!(
        lock(&srv).uid_of("INBOX", "ref2@x").is_some(),
        "nothing moved"
    );
    eventually("listed in INBOX again", || async {
        f.lists(nowhere).await == ["INBOX"]
    })
    .await;
    f.engine.shutdown().await;
}

#[tokio::test]
async fn queued_ops_survive_a_cache_wipe_and_apply_after_resync() {
    let srv = server(CAPS);
    let a = lock(&srv).append("INBOX", msg("w1@x", "Wiped", 1_790_000_000));
    lock(&srv).append("INBOX", msg("w2@x", "Kept", 1_790_000_100));
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    f.engine
        .create_label(NewLabelDto {
            name: "Keep".into(),
            color: None,
        })
        .await
        .unwrap();
    let t1 = f.thread_of("w1@x").await;
    let t2 = f.thread_of("w2@x").await;
    f.engine.shutdown().await;

    let mut label = op("q-label", OpKind::LabelAdd, t1);
    label.label = Some("keep".into());
    created(f.engine.queue_op(label).await.unwrap());
    created(
        f.engine
            .queue_op(op("q-arch", OpKind::Archive, t2))
            .await
            .unwrap(),
    );

    let f = f.restart(&srv, true).await;
    assert!(
        f.query("SELECT id FROM message", |r| r.get::<_, i64>(0))
            .await
            .is_empty()
    );
    f.engine.start_all().await.unwrap();
    eventually("both applied", || async {
        let mut s = lock(&srv);
        s.flags_of("INBOX", a) == ["$label_Keep"]
            && s.uid_of("INBOX", "w2@x").is_none()
            && s.uid_of("Archive", "w2@x").is_some()
    })
    .await;
    eventually("done", || async {
        f.status("q-label").await == OpStatusDto::Done
            && f.status("q-arch").await == OpStatusDto::Done
    })
    .await;
    eventually("label cached", || async {
        f.labels_of("w1@x").await == ["keep"]
    })
    .await;
    f.engine.shutdown().await;
}

#[tokio::test]
async fn overlay_is_rebuilt_over_resynced_rows_and_echoes_do_not_clobber_it() {
    let srv = server(CAPS);
    let uid = lock(&srv).append("INBOX", msg("o1@x", "Overlay", 1_790_000_000));
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let thread = f.thread_of("o1@x").await;
    f.engine.shutdown().await;
    created(
        f.engine
            .queue_op(op("ov-1", OpKind::Star, thread))
            .await
            .unwrap(),
    );

    let f = f.restart(&srv, true).await;
    f.engine.restore_overlays().await.unwrap();
    let ctx = f.engine.ctx(AccountId(1));
    let mut session = FakeConnector(srv.clone()).session();
    resync(&mut session, &ctx).await;
    let starred = || async {
        f.query("SELECT starred FROM thread", |r| r.get::<_, bool>(0))
            .await
    };
    assert_eq!(starred().await, [true], "projected over the rebuilt cache");

    lock(&srv).set_flags("INBOX", uid, &[Flag::Seen]);
    resync(&mut session, &ctx).await;
    let thread = f.thread_of("o1@x").await;
    assert_eq!(starred().await, [true], "the echo keeps the overlay");
    assert_eq!(
        f.unread(thread).await,
        0,
        "and takes the server's other flags"
    );

    f.engine.discard_op_id("ov-1".into()).await.unwrap();
    assert_eq!(starred().await, [false], "back to the server state");
}

#[tokio::test]
async fn ops_find_messages_again_after_uidvalidity_changes() {
    for header_search_empty in [false, true] {
        let srv = server(CAPS);
        lock(&srv).add_mailbox("Projects", None, 500);
        lock(&srv).append("INBOX", msg("u1@x", "Renumbered", 1_790_000_000));
        lock(&srv).append("INBOX", msg("u0@x", "Other", 1_790_000_000));
        let f = fixture(&srv).await;
        f.engine.start_all().await.unwrap();
        eventually("initial sync", || f.all_live()).await;
        let thread = f.thread_of("u1@x").await;
        let projects = f.mailbox_id("Projects").await;
        f.engine.shutdown().await;
        created(
            f.engine
                .queue_op(op("rr-1", OpKind::Star, thread))
                .await
                .unwrap(),
        );
        let mut mv = op("rr-2", OpKind::Move, thread);
        mv.mailbox = Some(OpMailbox::Id(MailboxRowId(projects)));
        created(f.engine.queue_op(mv).await.unwrap());

        {
            let mut s = lock(&srv);
            let readded = s.expunge("INBOX", 1);
            s.append("INBOX", readded);
            s.renumber("INBOX");
            assert_eq!(
                s.uid_of("INBOX", "u0@x"),
                Some(1),
                "the stale UID is another message"
            );
            s.mailbox("Projects").name = "Work/Projects".into();
            s.header_search_empty = header_search_empty;
        }
        let ctx = f.engine.ctx(AccountId(1));
        let ops = f
            .stores
            .config
            .read(|c| {
                Ok(crate::executor::load_pending(c)?
                    .into_iter()
                    .map(|s| s.op)
                    .collect::<Vec<_>>())
            })
            .await
            .unwrap();
        let mut session = FakeConnector(srv.clone()).session();
        let batch = crate::executor::execute_batch(&mut session, &ctx, ops, None)
            .await
            .unwrap();
        assert_eq!(
            batch.outcomes,
            [
                ("rr-1".to_owned(), crate::executor::Outcome::Done),
                ("rr-2".to_owned(), crate::executor::Outcome::Done),
            ]
        );
        let mut s = lock(&srv);
        let moved = s
            .uid_of("Work/Projects", "u1@x")
            .expect("moved to the renamed folder");
        assert_eq!(s.flags_of("Work/Projects", moved), ["\\Flagged"]);
        assert!(s.uid_of("INBOX", "u1@x").is_none());
        assert_eq!(
            s.uid_of("INBOX", "u0@x"),
            Some(1),
            "the other message untouched"
        );
        assert!(s.flags_of("INBOX", 1).is_empty());
    }
}

#[tokio::test]
async fn label_rename_job_resumes_from_persisted_progress() {
    let srv = server(CAPS);
    let a = lock(&srv).append("INBOX", msg("l1@x", "One", 1_790_000_000));
    let b = lock(&srv).append("Archive", msg("l2@x", "Two", 1_790_000_100));
    lock(&srv).set_flags("INBOX", a, &[Flag::Keyword("$label_Old".into())]);
    lock(&srv).set_flags("Archive", b, &[Flag::Keyword("$label_old".into())]);
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    f.engine.shutdown().await;

    let change = f
        .engine
        .update_label(
            "old".into(),
            LabelPatchDto {
                name: Some("New Name".into()),
                color: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(change.label.unwrap().key, "new name");
    assert_eq!(change.job_ids.len(), 1);
    let id = change.job_ids[0];
    f.stores
        .config
        .write(move |tx| {
            tx.execute(
                "UPDATE label_job SET progress = '[\"INBOX\"]' WHERE id = ?1",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let jobs = f.engine.label_job_dtos().await.unwrap();
    assert_eq!((jobs[0].done, jobs[0].label.as_str()), (1, "old"));

    let f = f.restart(&srv, false).await;
    f.engine.start_all().await.unwrap();
    eventually("job finished", || async {
        f.engine.label_job_dtos().await.unwrap().is_empty()
    })
    .await;
    {
        let mut s = lock(&srv);
        assert_eq!(s.flags_of("Archive", b), ["$label_New=20Name"]);
        assert_eq!(
            s.flags_of("INBOX", a),
            ["$label_Old"],
            "INBOX was recorded as done before the restart"
        );
    }

    let change = f.engine.delete_label("new name".into()).await.unwrap();
    assert_eq!(change.job_ids.len(), 1);
    eventually("keyword deleted everywhere", || async {
        lock(&srv).flags_of("Archive", b).is_empty()
    })
    .await;
    f.engine.shutdown().await;
}

#[tokio::test]
async fn a_run_never_claims_an_op_that_left_pending() {
    let dir = TempDir::new().unwrap();
    let (config, _) = config_db(dir.path()).await;
    let stale = config
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO pending_op (op_id, account_id, kind) VALUES \
                 ('settled', 1, 'markRead'), ('open', 1, 'markRead');",
            )?;
            let stale = crate::executor::load_pending(tx)?;
            tx.execute(
                "UPDATE pending_op SET state = 'done' WHERE op_id = 'settled'",
                [],
            )?;
            Ok(stale)
        })
        .await
        .unwrap();
    assert_eq!(stale.len(), 2);

    let claimed = crate::executor::claim(&config, stale).await.unwrap();
    let claimed: Vec<&str> = claimed.iter().map(|s| s.op.id.as_str()).collect();
    assert_eq!(claimed, ["open"]);
    let states: Vec<(String, String)> = config
        .read(|c| {
            let mut stmt = c.prepare("SELECT op_id, state FROM pending_op ORDER BY op_id")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<tagmail_store::rusqlite::Result<_>>()?)
        })
        .await
        .unwrap();
    assert_eq!(
        states,
        [
            ("open".to_owned(), "running".to_owned()),
            ("settled".to_owned(), "done".to_owned()),
        ]
    );
}

/// The keyword of the label `name`.
fn label_kw(name: &str) -> String {
    tagmail_core::encode_label(name, tagmail_core::DEFAULT_KEYWORD_LIMIT)
        .unwrap()
        .as_str()
        .to_owned()
}

fn label_flags(names: &[&str]) -> Vec<Flag> {
    names.iter().map(|n| Flag::Keyword(label_kw(n))).collect()
}

/// A fixture synced once with `messages` (mailbox, Message-ID, labels),
/// every label registered under its own name, and the engine stopped so
/// jobs only run when a test restarts it.
async fn label_fixture(srv: &Shared, messages: &[(&str, &str, &[&str])]) -> (Fixture, Vec<u32>) {
    let mut uids = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    for (i, (mailbox, id, labels)) in messages.iter().enumerate() {
        let date = 1_790_000_000 + i64::try_from(i).unwrap();
        let uid = lock(srv).append(mailbox, msg(id, "Labelled", date));
        lock(srv).set_flags(mailbox, uid, &label_flags(labels));
        uids.push(uid);
        names.extend(labels.iter().map(|l| (*l).to_owned()));
    }
    let f = fixture(srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let expected = i64::try_from(names.len()).unwrap();
    eventually("labels cached", || async {
        f.query("SELECT count(*) FROM label WHERE kind = 'keyword'", |r| {
            r.get::<_, i64>(0)
        })
        .await[0]
            == expected
    })
    .await;
    f.engine.shutdown().await;
    register(&f, &names.iter().map(String::as_str).collect::<Vec<_>>()).await;
    (f, uids)
}

/// Registers each name under its own key for account 1.
async fn register(f: &Fixture, names: &[&str]) {
    let rows: Vec<(String, String)> = names
        .iter()
        .map(|n| (tagmail_core::LabelKey::of(n).to_string(), (*n).to_owned()))
        .collect();
    f.stores
        .config
        .write(move |tx| {
            for (key, name) in rows {
                tx.execute(
                    "INSERT OR REPLACE INTO label_registry (account_id, label_key, display_name) \
                     VALUES (1, ?1, ?2)",
                    [key, name],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

/// The registry as `(key, display name)`, by key.
async fn registry_rows(f: &Fixture) -> Vec<(String, String)> {
    f.stores
        .config
        .read(|c| {
            let mut stmt =
                c.prepare("SELECT label_key, display_name FROM label_registry ORDER BY label_key")?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<tagmail_store::rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
        .unwrap()
}

/// Queued label jobs as `(id, kind, from, to)`, by id.
async fn job_rows(f: &Fixture) -> Vec<(i64, String, String, Option<String>)> {
    f.stores
        .config
        .read(|c| {
            let mut stmt =
                c.prepare("SELECT id, kind, from_kw, to_kw FROM label_job ORDER BY id")?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<tagmail_store::rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await
        .unwrap()
}

/// `label` changes since `from` as `(op, key)`.
async fn label_changes(f: &Fixture, from: ChangeCursor) -> Vec<(&'static str, String)> {
    let tagmail_store::Changes::Page { changes, .. } = f
        .stores
        .cache
        .changes_since(from, 1000, tagmail_core::ChangeFilter::WITH_CALENDAR)
        .await
        .unwrap()
    else {
        panic!("gone");
    };
    changes
        .into_iter()
        .filter(|c| c.entity == tagmail_store::Entity::Label)
        .map(|c| {
            let payload: serde_json::Value =
                serde_json::from_str(c.payload.as_deref().unwrap()).unwrap();
            let op = match c.op {
                tagmail_store::ChangeOp::Delete => "delete",
                _ => "upsert",
            };
            (op, payload["key"].as_str().unwrap().to_owned())
        })
        .collect()
}

/// Restarts the engine and waits until every label job is done.
async fn run_jobs(f: Fixture, srv: &Shared) -> Fixture {
    let f = f.restart(srv, false).await;
    f.engine.start_all().await.unwrap();
    eventually("label jobs done", || async {
        f.engine.label_job_dtos().await.unwrap().is_empty()
    })
    .await;
    f
}

/// The `$label_` keywords of one message on the server.
fn server_labels(srv: &Shared, mailbox: &str, uid: u32) -> Vec<String> {
    lock(srv)
        .flags_of(mailbox, uid)
        .into_iter()
        .filter(|f| f.starts_with("$label_"))
        .collect()
}

fn sorted_kws(names: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = names.iter().map(|n| label_kw(n)).collect();
    out.sort();
    out
}

#[tokio::test]
async fn label_delete_cascades_to_sub_labels_only() {
    let srv = server(CAPS);
    let (f, uids) = label_fixture(
        &srv,
        &[
            (
                "INBOX",
                "d1@x",
                &[
                    "Work",
                    "Work/2026",
                    "Work/2026/Q1",
                    "Workshop",
                    "Work_x",
                    "Work%",
                ],
            ),
            ("Archive", "d2@x", &["Work/2026/Q1", "Workshop"]),
        ],
    )
    .await;
    // A dormant folder row whose key looks like a sub-label.
    let archive = f.mailbox_id("Archive").await;
    f.stores
        .cache
        .write(move |tx| {
            tx.execute(
                "INSERT INTO label (account_id, label_key, kind, mailbox_id) \
                 VALUES (1, 'work/archive', 'folder', ?1)",
                [archive],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let head = f.stores.cache.head().await.unwrap();

    let change = f.engine.delete_label("Work".into()).await.unwrap();
    assert_eq!(change.label, None);
    assert_eq!(change.deleted, ["work", "work/2026", "work/2026/q1"]);
    let jobs = job_rows(&f).await;
    assert_eq!(jobs.len(), 3, "one job per label: {jobs:?}");
    assert_eq!(change.job_ids, jobs.iter().map(|j| j.0).collect::<Vec<_>>());
    assert!(jobs.iter().all(|j| j.1 == "delete" && j.3.is_none()));
    let mut from: Vec<String> = jobs.iter().map(|j| j.2.clone()).collect();
    from.sort();
    assert_eq!(from, sorted_kws(&["Work", "Work/2026", "Work/2026/Q1"]));
    assert_eq!(
        registry_rows(&f).await,
        [
            ("work%".to_owned(), "Work%".to_owned()),
            ("work_x".to_owned(), "Work_x".to_owned()),
            ("workshop".to_owned(), "Workshop".to_owned()),
        ]
    );
    assert_eq!(
        f.query("SELECT label_key FROM label WHERE kind = 'folder'", |r| {
            r.get::<_, String>(0)
        })
        .await,
        ["work/archive"],
        "the dormant folder row is untouched"
    );
    assert_eq!(
        label_changes(&f, head).await,
        [
            ("delete", "work".to_owned()),
            ("delete", "work/2026".to_owned()),
            ("delete", "work/2026/q1".to_owned()),
        ]
    );

    let f = run_jobs(f, &srv).await;
    assert_eq!(
        server_labels(&srv, "INBOX", uids[0]),
        sorted_kws(&["Workshop", "Work_x", "Work%"])
    );
    assert_eq!(
        server_labels(&srv, "Archive", uids[1]),
        sorted_kws(&["Workshop"])
    );
    f.engine.shutdown().await;
}

/// `GET /api/labels` once the jobs ran and another client dropped the
/// last keywords: deleted and derived labels without messages are gone
/// (their cache rows were pruned), a registered label stays without any.
#[tokio::test]
async fn labels_list_drops_deleted_and_unused_labels_but_keeps_registered_ones() {
    use tagmail_api_core::Store as _;
    let srv = server(CAPS);
    let (f, uids) = label_fixture(
        &srv,
        &[("INBOX", "g1@x", &["Work", "Work/2026", "Derived", "Keep"])],
    )
    .await;
    // `Derived` exists only as a keyword: not registered.
    f.stores
        .config
        .write(|tx| {
            tx.execute("DELETE FROM label_registry WHERE label_key = 'derived'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let dir = f.dir.path().to_owned();
    let store = tagmail_api_core::sqlite_store::SqliteStore::open(
        ConfigDb::open(&dir.join("config.db")).unwrap(),
        CacheDb::open(&dir.join("cache.db")).unwrap(),
        BlobStore::open(&dir.join("blobs")).unwrap(),
        &MasterKey::generate(),
    )
    .await
    .unwrap();
    let keys = || async {
        let labels = store.labels().await.unwrap();
        labels.into_iter().map(|l| l.key).collect::<Vec<_>>()
    };
    assert_eq!(keys().await, ["derived", "keep", "work", "work/2026"]);

    f.engine.delete_label("Work".into()).await.unwrap();
    let f = run_jobs(f, &srv).await;
    lock(&srv).set_flags("INBOX", uids[0], &[Flag::Seen]);
    eventually("only the registered label left", || async {
        keys().await == ["keep"]
    })
    .await;
    assert_eq!(
        f.query("SELECT count(*) FROM label WHERE kind = 'keyword'", |r| {
            r.get::<_, i64>(0)
        })
        .await,
        [0],
        "no message carries a keyword label any more"
    );
    f.engine.shutdown().await;
}

#[tokio::test]
async fn label_delete_of_a_leaf_and_its_refusals() {
    let srv = server(CAPS);
    let (f, _) = label_fixture(
        &srv,
        &[("INBOX", "e1@x", &["Work", "Work/2026", "Work/2026/Q1"])],
    )
    .await;
    assert!(matches!(
        f.engine.delete_label("Nope".into()).await,
        Err(tagmail_api_core::WriteError::NotFound(_))
    ));
    // `Work/2` is a prefix of a sub-label's key, not a label.
    assert!(matches!(
        f.engine.delete_label("Work/2".into()).await,
        Err(tagmail_api_core::WriteError::NotFound(_))
    ));

    // An unfinished job on a sub-label refuses the whole cascade.
    let busy = label_kw("Work/2026/Q1");
    f.stores
        .config
        .write(move |tx| {
            tx.execute(
                "INSERT INTO label_job (account_id, kind, from_kw) VALUES (1, 'delete', ?1)",
                [busy],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let registry = registry_rows(&f).await;
    let jobs = job_rows(&f).await;
    assert!(matches!(
        f.engine.delete_label("work".into()).await,
        Err(tagmail_api_core::WriteError::Conflict(_))
    ));
    assert_eq!(registry_rows(&f).await, registry, "registry unchanged");
    assert_eq!(job_rows(&f).await, jobs, "no new jobs");
    f.stores
        .config
        .write(|tx| {
            tx.execute("DELETE FROM label_job", [])?;
            Ok(())
        })
        .await
        .unwrap();

    let head = f.stores.cache.head().await.unwrap();
    let change = f.engine.delete_label("work/2026/q1".into()).await.unwrap();
    assert_eq!(change.deleted, ["work/2026/q1"]);
    assert_eq!(job_rows(&f).await.len(), 1);
    assert_eq!(
        registry_rows(&f).await,
        [
            ("work".to_owned(), "Work".to_owned()),
            ("work/2026".to_owned(), "Work/2026".to_owned()),
        ]
    );
    assert_eq!(
        label_changes(&f, head).await,
        [("delete", "work/2026/q1".to_owned())]
    );
}

/// Messages of the rename cascade tests: mixed-case sub-labels, a legacy
/// empty segment and unrelated labels sharing the prefix.
const RENAME_MESSAGES: &[(&str, &str, &[&str])] = &[
    ("INBOX", "r1@x", &["Work", "work/ProJects"]),
    ("INBOX", "r2@x", &["work/ProJects", "WORK/ProJects/qA"]),
    (
        "INBOX",
        "r3@x",
        &["Work", "work/ProJects", "WORK/ProJects/qA", "Workshop"],
    ),
    ("Archive", "r4@x", &["WORK/ProJects/qA", "Work//Legacy"]),
];

/// Renames `Work` to `Job` and runs the jobs, newest first with
/// `reverse`; the final `$label_` keywords of each message.
async fn rename_cascade(reverse: bool) -> Vec<Vec<String>> {
    let srv = server(CAPS);
    let (f, uids) = label_fixture(&srv, RENAME_MESSAGES).await;
    let head = f.stores.cache.head().await.unwrap();
    let change = f
        .engine
        .update_label(
            "work".into(),
            LabelPatchDto {
                name: Some("Job".into()),
                color: None,
            },
        )
        .await
        .unwrap();
    let label = change.label.unwrap();
    assert_eq!((label.key.as_str(), label.name.as_str()), ("job", "Job"));
    assert_eq!(
        change.deleted,
        ["work", "work//legacy", "work/projects", "work/projects/qa"]
    );
    let jobs = job_rows(&f).await;
    assert_eq!(jobs.len(), 4, "one job per label: {jobs:?}");
    assert_eq!(change.job_ids, jobs.iter().map(|j| j.0).collect::<Vec<_>>());
    let mut pairs: Vec<(String, String)> = jobs
        .iter()
        .map(|j| (j.2.clone(), j.3.clone().unwrap()))
        .collect();
    pairs.sort();
    let mut expected: Vec<(String, String)> = [
        ("Work", "Job"),
        ("work/ProJects", "Job/ProJects"),
        ("WORK/ProJects/qA", "Job/ProJects/qA"),
        ("Work//Legacy", "Job//Legacy"),
    ]
    .iter()
    .map(|(a, b)| (label_kw(a), label_kw(b)))
    .collect();
    expected.sort();
    assert_eq!(pairs, expected);
    assert_eq!(
        registry_rows(&f).await,
        [
            ("job".to_owned(), "Job".to_owned()),
            ("job//legacy".to_owned(), "Job//Legacy".to_owned()),
            ("job/projects".to_owned(), "Job/ProJects".to_owned()),
            ("job/projects/qa".to_owned(), "Job/ProJects/qA".to_owned()),
            ("workshop".to_owned(), "Workshop".to_owned()),
        ]
    );
    let changes = label_changes(&f, head).await;
    let mut want = Vec::new();
    for (old, new) in [
        ("work", "job"),
        ("work//legacy", "job//legacy"),
        ("work/projects", "job/projects"),
        ("work/projects/qa", "job/projects/qa"),
    ] {
        want.push(("delete", old.to_owned()));
        want.push(("upsert", new.to_owned()));
    }
    assert_eq!(changes, want, "one Delete+Upsert per renamed label");

    if reverse {
        f.stores
            .config
            .write(|tx| {
                tx.execute("UPDATE label_job SET id = 1000 - id", [])?;
                Ok(())
            })
            .await
            .unwrap();
    }
    let f = run_jobs(f, &srv).await;
    f.engine.shutdown().await;
    RENAME_MESSAGES
        .iter()
        .zip(&uids)
        .map(|((mailbox, _, _), uid)| server_labels(&srv, mailbox, *uid))
        .collect()
}

#[tokio::test]
async fn label_rename_cascades_in_any_job_order() {
    let forward = rename_cascade(false).await;
    assert_eq!(
        forward,
        [
            sorted_kws(&["Job", "Job/ProJects"]),
            sorted_kws(&["Job/ProJects", "Job/ProJects/qA"]),
            sorted_kws(&["Job", "Job/ProJects", "Job/ProJects/qA", "Workshop"]),
            sorted_kws(&["Job/ProJects/qA", "Job//Legacy"]),
        ]
    );
    assert_eq!(rename_cascade(true).await, forward, "reverse job order");
}

#[tokio::test]
async fn label_rename_refusals_change_nothing() {
    let srv = server(CAPS);
    let (f, _) = label_fixture(&srv, &[("INBOX", "c1@x", &["Work", "Work/2026"])]).await;
    let long = format!("W/{}", "a".repeat(189));
    register(&f, &["Job/2026", "W", &long]).await;
    let registry = registry_rows(&f).await;
    let rename = |key: &str, name: &str| {
        f.engine.update_label(
            key.to_owned(),
            LabelPatchDto {
                name: Some(name.to_owned()),
                color: None,
            },
        )
    };
    for (key, name, status) in [
        // A sub-label's new key exists outside the cascade.
        ("work", "Job", 409),
        // The rename overlaps itself.
        ("work", "Work/Old", 409),
        ("work", "Work/X", 409),
        ("work", "work/2026/x", 409),
        // A sub-label's keyword would exceed 200 bytes.
        ("w", "Work", 422),
        ("work", "a//b", 422),
        ("work", "/a", 422),
        ("work", "a/", 422),
        ("work", &"a".repeat(201), 422),
    ] {
        let got = match rename(key, name).await {
            Err(tagmail_api_core::WriteError::Conflict(_)) => 409,
            Err(tagmail_api_core::WriteError::Invalid { .. }) => 422,
            other => panic!("{key} -> {name}: {other:?}"),
        };
        assert_eq!(got, status, "{key} -> {name}");
        assert_eq!(registry_rows(&f).await, registry, "{key} -> {name}");
        assert!(job_rows(&f).await.is_empty(), "{key} -> {name}");
    }

    // A case-only rename changes the display name only.
    let head = f.stores.cache.head().await.unwrap();
    let change = rename("work", "WORK").await.unwrap();
    assert_eq!(change.label.unwrap().name, "WORK");
    assert!(change.job_ids.is_empty() && change.deleted.is_empty());
    assert!(job_rows(&f).await.is_empty());
    let after = registry_rows(&f).await;
    assert!(after.contains(&("work".to_owned(), "WORK".to_owned())));
    assert!(after.contains(&("work/2026".to_owned(), "Work/2026".to_owned())));
    assert_eq!(
        label_changes(&f, head).await,
        [("upsert", "work".to_owned())]
    );
}

/// The phase of folder job `id`.
async fn folder_phase(f: &Fixture, id: i64) -> String {
    f.stores
        .config
        .read(move |c| {
            Ok(
                c.query_row("SELECT phase FROM folder_job WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?,
            )
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn folder_convert_runs_on_the_worker_and_registers_the_label() {
    let srv = server(CAPS);
    lock(&srv).add_mailbox("Projects", None, 500);
    for (i, id) in ["p1@x", "p2@x"].into_iter().enumerate() {
        let date = 1_790_000_000 + i64::try_from(i).unwrap();
        lock(&srv).append("Projects", msg(id, "Filed", date));
    }
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let from = f.stores.cache.head().await.unwrap();

    let job = f
        .engine
        .enqueue_folder_convert(AccountId(1), "Projects", 2, "Projects")
        .await
        .unwrap();
    assert_eq!(job.path, "Projects");
    let again = f
        .engine
        .enqueue_folder_convert(AccountId(1), "Projects", 2, "Projects")
        .await;
    assert!(matches!(
        again,
        Err(tagmail_api_core::WriteError::Conflict(_))
    ));
    eventually("convert done", || async {
        folder_phase(&f, job.id).await == "done"
    })
    .await;

    let kw = label_kw("Projects");
    {
        let mut s = lock(&srv);
        assert!(!s.mailboxes.iter().any(|m| m.name == "Projects"));
        let archived: Vec<Vec<String>> = s
            .mailbox("Archive")
            .msgs
            .values()
            .map(|m| m.flags.iter().map(|f| f.as_imap().to_owned()).collect())
            .collect();
        assert_eq!(archived, [vec![kw.clone()], vec![kw.clone()]]);
    }
    assert_eq!(
        registry_rows(&f).await,
        [("projects".to_owned(), "Projects".to_owned())]
    );
    eventually(
        "the archived messages carry the label in the cache",
        || async {
            f.labels_of("p1@x").await == ["projects"] && f.labels_of("p2@x").await == ["projects"]
        },
    )
    .await;
    let tagmail_store::Changes::Page { changes, .. } = f
        .stores
        .cache
        .changes_since(from, 1000, tagmail_core::ChangeFilter::WITH_CALENDAR)
        .await
        .unwrap()
    else {
        panic!("gone");
    };
    let phases: Vec<String> = changes
        .iter()
        .filter(|c| c.entity == tagmail_store::Entity::FolderJob)
        .map(|c| {
            let dto: serde_json::Value =
                serde_json::from_str(c.payload.as_deref().unwrap()).unwrap();
            dto["phase"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(phases.first().map(String::as_str), Some("pending"));
    assert_eq!(phases.last().map(String::as_str), Some("done"));
    for phase in ["transfer", "verify", "delete"] {
        assert!(phases.iter().any(|p| p == phase), "{phase} in {phases:?}");
    }
}

#[tokio::test]
async fn ops_on_a_folder_being_converted_wait_for_the_job() {
    let srv = server(CAPS);
    lock(&srv).add_mailbox("Projects", None, 500);
    lock(&srv).append("Projects", msg("p1@x", "Filed", 1_790_000_000));
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let thread = f.thread_of("p1@x").await;

    // The transfer cannot STORE, so the job stays active.
    lock(&srv).fail_stores = true;
    let job = f
        .engine
        .enqueue_folder_convert(AccountId(1), "Projects", 1, "Projects")
        .await
        .unwrap();
    created(
        f.engine
            .queue_op(op("op-1", OpKind::MarkRead, thread))
            .await
            .unwrap(),
    );
    let deferred = || async {
        f.stores
            .config
            .read(|c| {
                Ok(c.query_row(
                    "SELECT state, attempts, next_at IS NOT NULL FROM pending_op \
                     WHERE op_id = 'op-1'",
                    [],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, u32>(1)?,
                            r.get::<_, bool>(2)?,
                        ))
                    },
                )?)
            })
            .await
            .unwrap()
    };
    eventually("op deferred while the job runs", || async {
        deferred().await == ("pending".to_owned(), 0, true)
            && folder_phase(&f, job.id).await == "transfer"
    })
    .await;
    assert_eq!(f.status("op-1").await, OpStatusDto::Pending);
    assert_eq!(lock(&srv).flags_of("Projects", 1), Vec::<String>::new());

    lock(&srv).fail_stores = false;
    eventually("convert done", || async {
        folder_phase(&f, job.id).await == "done"
    })
    .await;
}

/// An `INBOX.`-namespace account (`.` delimiter) with a folder for each
/// thing `POST /api/mailboxes/{id}/delete` and `/convert` refuse, synced
/// and then served by an engine that does not run jobs, so queued ones
/// stay `pending`; and the API over it.
struct FolderRoutes {
    f: Fixture,
    api: tagmail_api_core::Api<tagmail_api_core::sqlite_store::SqliteStore>,
}

async fn folder_routes() -> FolderRoutes {
    let srv = server(CAPS);
    {
        let mut s = lock(&srv);
        s.delimiter = '.';
        s.namespace = Some("INBOX.".into());
        s.add_mailbox("INBOX.Templates", None, 400);
        // A Trash by name only, and one by special-use.
        s.add_mailbox("INBOX.Trash", None, 401);
        s.add_mailbox("INBOX.Bin", Some(SpecialUse::Trash), 402);
        s.add_mailbox("INBOX.Projects", None, 403);
        s.add_mailbox("INBOX.Parent", None, 404);
        s.add_mailbox("INBOX.Parent.Child", None, 405);
        s.append("INBOX.Templates", msg("t1@x", "Template", 1_790_000_000));
        s.append("INBOX.Templates", msg("t2@x", "Template", 1_790_000_001));
        s.append("INBOX.Projects", msg("p1@x", "Filed", 1_790_000_002));
        s.append("INBOX.Parent", msg("c1@x", "Filed", 1_790_000_003));
    }
    let f = fixture(&srv).await;
    f.engine.start_all().await.unwrap();
    eventually("initial sync", || f.all_live()).await;
    let f = f.restart(&srv, false).await;
    let dir = f.dir.path().to_owned();
    let store = tagmail_api_core::sqlite_store::SqliteStore::open(
        ConfigDb::open(&dir.join("config.db")).unwrap(),
        CacheDb::open(&dir.join("cache.db")).unwrap(),
        BlobStore::open(&dir.join("blobs")).unwrap(),
        &MasterKey::generate(),
    )
    .await
    .unwrap();
    let writes: Arc<dyn tagmail_api_core::WriteService> = Arc::new(f.engine.clone());
    let api = tagmail_api_core::Api::new(Arc::new(store), None).with_writes(writes);
    let namespace: Option<String> = f
        .stores
        .config
        .read(|c| {
            Ok(c.query_row(
                "SELECT personal_namespace FROM account WHERE id = 1",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        namespace.as_deref(),
        Some("INBOX."),
        "INBOX.Trash is a Trash by name"
    );
    FolderRoutes { f, api }
}

impl FolderRoutes {
    async fn id(&self, name: &'static str) -> i64 {
        self.f
            .stores
            .cache
            .read(move |c| {
                Ok(
                    c.query_row("SELECT id FROM mailbox WHERE name = ?1", [name], |r| {
                        r.get(0)
                    })?,
                )
            })
            .await
            .unwrap()
    }

    async fn call(
        &self,
        method: tagmail_api_core::Method,
        path: &str,
        body: serde_json::Value,
    ) -> (u16, serde_json::Value) {
        let body = if body.is_null() {
            Vec::new()
        } else {
            body.to_string().into_bytes()
        };
        let resp = self
            .api
            .handle(tagmail_api_core::Request {
                method,
                path,
                query: "",
                body: &body,
            })
            .await;
        let json = serde_json::from_slice(&resp.body).unwrap_or_default();
        (resp.status, json)
    }

    async fn delete(&self, name: &'static str, expected: u32) -> (u16, serde_json::Value) {
        let path = format!("/api/mailboxes/{}/delete", self.id(name).await);
        self.call(
            tagmail_api_core::Method::Post,
            &path,
            serde_json::json!({ "expectedMessages": expected }),
        )
        .await
    }

    async fn convert(
        &self,
        name: &'static str,
        label: &str,
        expected: u32,
    ) -> (u16, serde_json::Value) {
        let path = format!("/api/mailboxes/{}/convert", self.id(name).await);
        self.call(
            tagmail_api_core::Method::Post,
            &path,
            serde_json::json!({ "labelName": label, "expectedMessages": expected }),
        )
        .await
    }

    /// `(kind, mailbox_name, expected_messages, label_name, phase)` of
    /// every `folder_job` row.
    async fn jobs(&self) -> Vec<(String, String, u32, Option<String>, String)> {
        self.f
            .stores
            .config
            .read(|c| {
                let mut stmt = c.prepare(
                    "SELECT kind, mailbox_name, expected_messages, label_name, phase \
                     FROM folder_job ORDER BY id",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })?
                    .collect::<tagmail_store::rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
            .unwrap()
    }

    async fn cache_sql(&self, sql: &'static str) {
        self.f
            .stores
            .cache
            .write(move |tx| {
                tx.execute_batch(sql)?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn config_sql(&self, sql: &'static str) {
        self.f
            .stores
            .config
            .write(move |tx| {
                tx.execute_batch(sql)?;
                Ok(())
            })
            .await
            .unwrap();
    }
}

/// A 409 `conflict` whose message says `why`.
fn refused(answer: (u16, serde_json::Value), why: &str) {
    let (status, body) = answer;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "conflict", "{body}");
    let message = body["message"].as_str().unwrap();
    assert!(message.contains(why), "{message:?} should say {why:?}");
}

#[tokio::test]
async fn folder_routes_refuse_role_folders_and_unsafe_structures() {
    let r = folder_routes().await;

    let (status, body) = r
        .call(
            tagmail_api_core::Method::Post,
            "/api/mailboxes/999999/delete",
            serde_json::json!({ "expectedMessages": 0 }),
        )
        .await;
    assert_eq!((status, body["error"].clone()), (404, "not_found".into()));

    refused(r.delete("INBOX", 0).await, "INBOX cannot");
    refused(r.convert("INBOX", "Inbox", 0).await, "INBOX cannot");
    refused(r.delete("INBOX.Bin", 0).await, "Trash folder");
    refused(r.convert("INBOX.Bin", "Bin", 0).await, "Trash folder");
    // No special-use: the role comes from the name alone.
    refused(r.delete("INBOX.Trash", 0).await, "Trash folder");
    refused(r.convert("INBOX.Trash", "Trash", 0).await, "Trash folder");

    refused(r.delete("INBOX.Projects", 1).await, "only housekeeping");
    refused(r.convert("INBOX.Parent", "Parent", 1).await, "sub-folders");

    r.config_sql("UPDATE account SET archive_mode = 'move_all' WHERE id = 1")
        .await;
    refused(
        r.convert("INBOX.Projects", "Projects", 1).await,
        "Gmail mode",
    );
    r.config_sql("UPDATE account SET archive_mode = NULL WHERE id = 1")
        .await;

    r.cache_sql("UPDATE mailbox SET keyword_capable = 0 WHERE name = 'INBOX.Projects'")
        .await;
    refused(
        r.convert("INBOX.Projects", "Projects", 1).await,
        "cannot store labels",
    );
    r.cache_sql("UPDATE mailbox SET keyword_capable = 1 WHERE name = 'INBOX.Projects'")
        .await;

    let (status, body) = r.convert("INBOX.Projects", "Work//Old", 1).await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["field"], "labelName");

    assert!(
        r.jobs().await.is_empty(),
        "no job row for a refused request"
    );
    r.f.engine.shutdown().await;
}

#[tokio::test]
async fn folder_routes_check_the_count_and_queue_one_job() {
    let r = folder_routes().await;

    r.cache_sql("UPDATE mailbox SET sync_state = 'catchup' WHERE name = 'INBOX.Templates'")
        .await;
    let (status, body) = r.delete("INBOX.Templates", 2).await;
    assert_eq!((status, body["error"].clone()), (409, "syncing".into()));
    r.cache_sql("UPDATE mailbox SET sync_state = 'live' WHERE name = 'INBOX.Templates'")
        .await;

    let (status, body) = r.delete("INBOX.Templates", 5).await;
    assert_eq!(status, 409);
    assert_eq!(body["error"], "changed");
    assert_eq!(body["messages"], 2, "the current cached count: {body}");
    let (status, body) = r.convert("INBOX.Projects", "Projects", 0).await;
    assert_eq!((status, body["messages"].clone()), (409, 1.into()));
    assert!(r.jobs().await.is_empty());

    let (status, body) = r.delete("INBOX.Templates", 2).await;
    assert_eq!(status, 200, "{body}");
    let delete_job = body["jobId"].as_i64().unwrap();
    let (status, body) = r.convert("INBOX.Projects", "Work/Projects", 1).await;
    assert_eq!(status, 200, "{body}");
    assert!(body["jobId"].as_i64().unwrap() > delete_job);
    assert_eq!(
        r.jobs().await,
        [
            (
                "delete".to_owned(),
                "INBOX.Templates".to_owned(),
                2,
                None,
                "pending".to_owned()
            ),
            (
                "convert".to_owned(),
                "INBOX.Projects".to_owned(),
                1,
                Some("Work/Projects".to_owned()),
                "pending".to_owned()
            ),
        ]
    );

    // The active job is reported before a stale count.
    refused(r.delete("INBOX.Templates", 9).await, "still running");
    refused(
        r.convert("INBOX.Projects", "Projects", 9).await,
        "still running",
    );
    assert_eq!(r.jobs().await.len(), 2, "still one row per request");
    r.f.engine.shutdown().await;
}

#[tokio::test]
async fn folder_jobs_route_lists_phase_progress_and_error() {
    let r = folder_routes().await;
    assert_eq!(r.delete("INBOX.Templates", 2).await.0, 200);
    assert_eq!(r.convert("INBOX.Projects", "Projects", 1).await.0, 200);
    r.config_sql(
        "UPDATE folder_job SET phase = 'failed', progress = '{\"uids\":[4,5,6],\"cursor\":1}', \
         error = 'changed: the server has 3 messages' WHERE kind = 'convert'",
    )
    .await;

    let (status, jobs) = r
        .call(
            tagmail_api_core::Method::Get,
            "/api/folder-jobs",
            serde_json::Value::Null,
        )
        .await;
    assert_eq!(status, 200);
    let jobs = jobs.as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["kind"], "delete");
    assert_eq!(jobs[0]["mailboxName"], "INBOX.Templates");
    assert_eq!(jobs[0]["path"], "Templates", "without the namespace");
    assert_eq!(jobs[0]["phase"], "pending");
    assert_eq!(
        (jobs[0]["done"].clone(), jobs[0]["total"].clone()),
        (0.into(), 0.into())
    );
    assert_eq!(jobs[0]["error"], serde_json::Value::Null);
    assert_eq!(jobs[1]["kind"], "convert");
    assert_eq!(jobs[1]["path"], "Projects");
    assert_eq!(jobs[1]["labelName"], "Projects");
    assert_eq!(jobs[1]["phase"], "failed");
    assert_eq!(
        (jobs[1]["done"].clone(), jobs[1]["total"].clone()),
        (1.into(), 3.into())
    );
    assert_eq!(jobs[1]["error"], "changed: the server has 3 messages");
    r.f.engine.shutdown().await;
}
