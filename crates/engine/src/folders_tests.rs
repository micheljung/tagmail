//! Folder delete and convert jobs step by step against the fake server:
//! each phase, a "crash" (a fresh session resuming from what the config
//! database holds) at every phase boundary, and every guard that keeps a
//! folder from being deleted.

use std::collections::BTreeSet;
use std::sync::Arc;

use tagmail_api_core::ops_dto::{FolderJobKindDto as Kind, FolderJobPhaseDto as Phase};
use tagmail_core::ops::{Op, OpKind, OpState};
use tagmail_core::{AccountId, DEFAULT_KEYWORD_LIMIT, EmailId, MailboxRef, SpecialUse};
use tagmail_imap::Flag;
use tagmail_store::ConfigDb;
use tempfile::TempDir;

use crate::ctx::Ctx;
use crate::executor::{self, Stored};
use crate::fake::{FakeConnector, FakeMsg, FakeSession, Shared, lock, server};
use crate::folders::{self, Job};
use crate::sync;
use crate::testutil::{TestCache, open};

const CAPS: &[&str] = &["IMAP4rev1", "UIDPLUS", "MOVE"];
/// Frozen UIDs per transfer step in these tests.
const CHUNK: usize = 2;

fn kw(name: &str) -> String {
    tagmail_core::encode_label(name, DEFAULT_KEYWORD_LIMIT)
        .unwrap()
        .as_str()
        .to_owned()
}

fn msg(id: &str) -> FakeMsg {
    FakeMsg::new(id, "Filed", "ann@x", "me@x", 1_790_000_000)
}

struct H {
    srv: Shared,
    t: TestCache,
    ctx: Ctx,
    config: Arc<ConfigDb>,
    s: FakeSession,
    job: i64,
    _dir: TempDir,
}

/// A synced account whose server has `folder` holding `n` messages
/// `m0@x`, `m1@x`, ...; `setup` shapes the server first.
async fn harness(caps: &[&str], folder: &str, n: usize, setup: impl FnOnce(&Shared)) -> H {
    let srv = server(caps);
    setup(&srv);
    {
        let mut s = lock(&srv);
        if !s.mailboxes.iter().any(|m| m.name == folder) {
            s.add_mailbox(folder, None, 500);
        }
        for i in 0..n {
            s.append(folder, msg(&format!("m{i}@x")));
        }
    }
    let dir = TempDir::new().unwrap();
    let config = Arc::new(ConfigDb::open(&dir.path().join("config.db")).unwrap());
    config
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO account (id, name, imap_host, imap_port, imap_tls, smtp_host, \
                 smtp_port, smtp_tls, username, secret_ct, secret_nonce) VALUES \
                 (1, 'a', 'i', 993, 'tls', 's', 465, 'tls', 'u', x'00', x'00')",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let t = open();
    let ctx = t.ctx.clone().with_config(config.clone());
    let mut s = FakeConnector(srv.clone()).session();
    for row in sync::list(&mut s, &ctx).await.unwrap() {
        sync::sync_mailbox(&mut s, &ctx, &row, &|| false)
            .await
            .unwrap();
    }
    H {
        srv,
        t,
        ctx,
        config,
        s,
        job: 0,
        _dir: dir,
    }
}

impl H {
    /// Queues a job as the API would: with the cached UIDVALIDITY.
    async fn enqueue(&mut self, kind: Kind, folder: &str, expected: u32, label: Option<&str>) {
        let name = folder.to_owned();
        let uidvalidity: u32 = self
            .ctx
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT uidvalidity FROM mailbox WHERE account_id = 1 AND name = ?1",
                    [name],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        self.job = folders::insert_job(
            &self.config,
            AccountId(1),
            kind,
            folder,
            Some(uidvalidity),
            expected,
            label.map(str::to_owned),
        )
        .await
        .unwrap()
        .expect("no active job for the folder");
    }

    async fn step(&mut self) -> Job {
        folders::step_once(&mut self.s, &self.ctx, &self.config, self.job, None, CHUNK)
            .await
            .unwrap()
    }

    /// Steps until the job is done, kept or failed.
    async fn run(&mut self) -> Job {
        for _ in 0..50 {
            let job = self.step().await;
            if !matches!(
                job.phase,
                Phase::Pending | Phase::Transfer | Phase::Verify | Phase::Delete
            ) {
                return job;
            }
        }
        panic!("the job did not finish");
    }

    /// A restart: a new connection; the job resumes from config.db.
    fn crash(&mut self) {
        self.s = FakeConnector(self.srv.clone()).session();
    }

    fn exists(&self, name: &str) -> bool {
        lock(&self.srv).mailboxes.iter().any(|m| m.name == name)
    }

    /// Message-IDs in `name`, sorted, duplicates kept.
    fn ids(&self, name: &str) -> Vec<String> {
        let mut out: Vec<String> = lock(&self.srv)
            .mailbox(name)
            .msgs
            .values()
            .map(|m| m.id.clone())
            .collect();
        out.sort();
        out
    }

    /// Messages in `name` carrying `keyword`.
    fn tagged(&self, name: &str, keyword: &str) -> usize {
        let flag = Flag::Keyword(keyword.to_owned());
        lock(&self.srv)
            .mailbox(name)
            .msgs
            .values()
            .filter(|m| m.flags.contains(&flag))
            .count()
    }

    fn deleted(&self) -> Vec<String> {
        lock(&self.srv).deleted.clone()
    }

    /// The private name the job renames `name` to before deleting it.
    fn parked(&self, name: &str) -> String {
        folders::parked_name(name, self.job)
    }

    async fn cached(&self, name: &'static str) -> bool {
        self.t
            .query("SELECT name FROM mailbox", |r| r.get::<_, String>(0))
            .await
            .iter()
            .any(|n| n == name)
    }
}

fn ids(n: usize) -> Vec<String> {
    let mut out: Vec<String> = (0..n).map(|i| format!("m{i}@x")).collect();
    out.sort();
    out
}

fn no_archive(srv: &Shared) {
    lock(srv).mailboxes.retain(|m| m.name != "Archive");
}

#[tokio::test]
async fn delete_job_deletes_a_housekeeping_folder() {
    let mut h = harness(CAPS, "Templates", 2, |_| {}).await;
    h.enqueue(Kind::Delete, "Templates", 2, None).await;
    assert_eq!(h.step().await.phase, Phase::Delete);
    assert!(h.exists("Templates"), "pending deletes nothing");
    let job = h.step().await;
    assert_eq!((job.phase, job.error), (Phase::Done, None));
    assert!(!h.exists("Templates"));
    let parked = h.parked("Templates");
    assert_eq!(lock(&h.srv).renamed, [("Templates".into(), parked.clone())]);
    assert_eq!(h.deleted(), [parked], "renamed first, then deleted");
    assert!(!h.cached("Templates").await, "the LIST drops the cache row");
}

#[tokio::test]
async fn folders_with_a_role_or_not_housekeeping_are_refused() {
    // Horde without SPECIAL-USE: Trash and Sent are known by name only.
    let setup = |srv: &Shared| {
        let mut s = lock(srv);
        s.delimiter = '.';
        s.namespace = Some("INBOX.".into());
        s.mailboxes.retain(|m| m.name == "INBOX");
        for (name, v) in [("INBOX.Trash", 401), ("INBOX.Sent", 402)] {
            s.add_mailbox(name, None, v);
            s.append(name, msg(&format!("{name}@x")));
        }
    };
    let mut h = harness(CAPS, "INBOX.Projects", 1, setup).await;
    for (kind, folder, label) in [
        (Kind::Delete, "INBOX.Trash", None),
        (Kind::Convert, "INBOX.Sent", Some("Sent")),
        (Kind::Delete, "INBOX.Projects", None),
        (Kind::Convert, "INBOX", Some("Inbox")),
    ] {
        let expected = u32::try_from(lock(&h.srv).mailbox(folder).msgs.len()).unwrap();
        h.enqueue(kind, folder, expected, label).await;
        let job = h.step().await;
        assert_eq!(job.phase, Phase::Failed, "{folder}");
        assert!(job.error.unwrap().starts_with("refused"), "{folder}");
        assert!(h.exists(folder));
    }
    assert!(h.deleted().is_empty());
    assert!(lock(&h.srv).stores.is_empty(), "nothing was labelled");
}

#[tokio::test]
async fn a_count_mismatch_fails_changed_at_pending_and_before_delete() {
    let mut h = harness(CAPS, "Templates", 2, |_| {}).await;
    h.enqueue(Kind::Delete, "Templates", 3, None).await;
    let job = h.step().await;
    assert_eq!(job.phase, Phase::Failed);
    assert_eq!(
        job.error.as_deref(),
        Some("changed: the server has 2 messages")
    );

    h.enqueue(Kind::Delete, "Templates", 2, None).await;
    assert_eq!(h.step().await.phase, Phase::Delete);
    // Another client files a message after pending.
    lock(&h.srv).append("Templates", msg("late@x"));
    let job = h.step().await;
    assert_eq!(job.phase, Phase::Failed);
    assert_eq!(
        job.error.as_deref(),
        Some("changed: the server has 3 messages")
    );
    assert!(h.exists("Templates"));
    assert!(h.deleted().is_empty());
}

#[tokio::test]
async fn sub_folders_keep_the_folder_even_noselect_ones() {
    // A real child, refused at pending.
    let mut h = harness(CAPS, "Templates", 1, |srv| {
        lock(srv).add_mailbox("Templates/Old", None, 600);
    })
    .await;
    h.enqueue(Kind::Delete, "Templates", 1, None).await;
    let job = h.step().await;
    assert_eq!(job.phase, Phase::Kept);
    assert!(job.error.unwrap().contains("Templates/Old"));

    // A `\Noselect` container child, never cached: only an unfiltered LIST
    // shows it.
    let mut h = harness(CAPS, "Projects", 2, |srv| {
        lock(srv).noselect.push("Projects/Deep".into());
    })
    .await;
    assert!(!h.cached("Projects/Deep").await);
    h.enqueue(Kind::Convert, "Projects", 2, Some("Projects"))
        .await;
    assert_eq!(h.step().await.phase, Phase::Kept);
    assert_eq!(h.ids("Projects"), ids(2), "nothing moved");

    // One that appears after pending is caught right before DELETE; the
    // fake would delete the parent and leave the child orphaned.
    let mut h = harness(CAPS, "Templates", 1, |_| {}).await;
    h.enqueue(Kind::Delete, "Templates", 1, None).await;
    assert_eq!(h.step().await.phase, Phase::Delete);
    lock(&h.srv).noselect.push("Templates/Deep".into());
    assert_eq!(h.step().await.phase, Phase::Kept);
    assert!(h.exists("Templates"));
    assert!(h.deleted().is_empty());
}

#[tokio::test]
async fn a_delete_the_server_performed_before_a_crash_is_done_on_resume() {
    let mut h = harness(CAPS, "Templates", 2, |_| {}).await;
    h.enqueue(Kind::Delete, "Templates", 2, None).await;
    assert_eq!(h.step().await.phase, Phase::Delete);
    lock(&h.srv).drop_after_delete = true;
    let job = h.step().await;
    assert_eq!((job.phase, job.attempts), (Phase::Delete, 1));
    assert!(job.error.is_some());
    assert!(!h.exists("Templates"), "the server deleted it");

    lock(&h.srv).drop_after_delete = false;
    h.crash();
    let job = h.step().await;
    assert_eq!((job.phase, job.error), (Phase::Done, None));
    assert_eq!(h.deleted(), [h.parked("Templates")], "no second DELETE");
    assert!(!h.cached("Templates").await);
}

#[tokio::test]
async fn a_uidvalidity_change_fails_the_job_and_keeps_the_folder() {
    // Re-created between the user's confirmation and pending.
    let mut h = harness(CAPS, "Projects", 5, |_| {}).await;
    h.enqueue(Kind::Convert, "Projects", 5, Some("Projects"))
        .await;
    lock(&h.srv).renumber("Projects");
    let job = h.step().await;
    assert_eq!(job.phase, Phase::Failed);
    assert!(job.error.unwrap().contains("UIDVALIDITY"));

    // Mid-transfer, after the first chunk.
    let mut h = harness(CAPS, "Projects", 5, |_| {}).await;
    h.enqueue(Kind::Convert, "Projects", 5, Some("Projects"))
        .await;
    assert_eq!(h.step().await.phase, Phase::Transfer);
    assert_eq!(h.step().await.progress.cursor, 2);
    lock(&h.srv).renumber("Projects");
    let job = h.run().await;
    assert_eq!(job.phase, Phase::Failed);
    assert!(job.error.unwrap().contains("UIDVALIDITY"));
    assert_eq!(h.ids("Projects").len(), 3);
    assert!(h.deleted().is_empty());

    // Between a delete job's pending and delete steps.
    let mut h = harness(CAPS, "Templates", 1, |_| {}).await;
    h.enqueue(Kind::Delete, "Templates", 1, None).await;
    assert_eq!(h.step().await.phase, Phase::Delete);
    lock(&h.srv).renumber("Templates");
    let job = h.step().await;
    assert_eq!(job.phase, Phase::Failed);
    assert!(job.error.unwrap().contains("UIDVALIDITY"));
    assert!(h.exists("Templates"));
    assert!(h.deleted().is_empty());
}

#[tokio::test]
async fn mail_appended_between_status_and_delete_is_kept() {
    // A convert (nothing may be left) and a delete (the confirmed count).
    for (kind, folder, n, label) in [
        (Kind::Convert, "Projects", 1, Some("Projects")),
        (Kind::Delete, "Templates", 2, None),
    ] {
        let mut h = harness(CAPS, folder, n, |_| {}).await;
        h.enqueue(kind, folder, u32::try_from(n).unwrap(), label)
            .await;
        let job = loop {
            let job = h.step().await;
            if job.phase == Phase::Delete {
                break job;
            }
        };
        assert!(job.progress.parked.is_none(), "{folder}");
        // Another client (or a Sieve `fileinto`) files a message right
        // after the last STATUS of the folder under its own name.
        lock(&h.srv)
            .append_after_status
            .push((folder.into(), msg("late@x")));
        let job = h.step().await;
        assert_eq!(job.phase, Phase::Failed, "{folder}");
        // A convert's folder is empty by now; a delete's still holds `n`.
        let left = if kind == Kind::Convert { 1 } else { n + 1 };
        let want = format!("changed: the server has {left} messages");
        assert_eq!(job.error.as_deref(), Some(want.as_str()), "{folder}");
        assert!(h.exists(folder), "{folder}: renamed back");
        assert!(!h.exists(&h.parked(folder)), "{folder}");
        assert!(h.ids(folder).contains(&"late@x".to_owned()), "{folder}");
        assert!(h.deleted().is_empty(), "{folder}: no DELETE");
        assert_eq!(
            lock(&h.srv).renamed,
            [
                (folder.to_owned(), h.parked(folder)),
                (h.parked(folder), folder.to_owned())
            ],
            "{folder}"
        );
        assert!(lock(&h.srv).append_after_status.is_empty(), "{folder}");
    }
    let mut h = harness(CAPS, "Projects", 1, |_| {}).await;
    h.enqueue(Kind::Convert, "Projects", 1, Some("Projects"))
        .await;
    lock(&h.srv)
        .append_after_status
        .push(("Projects".into(), msg("late@x")));
    let job = h.run().await;
    // The verify step's STATUS sees nothing yet; the message lands right
    // after it, and the delete step's own STATUS catches it.
    assert_eq!(job.phase, Phase::Failed);
    assert_eq!(h.ids("Projects"), ["late@x"]);
    assert_eq!(h.ids("Archive"), ["m0@x"]);
}

#[tokio::test]
async fn a_delete_job_resumes_after_a_crash_at_each_rename_step() {
    // The RENAME ran, its answer was lost: the resumed step finds the
    // folder under its private name and deletes it there.
    let mut h = harness(CAPS, "Templates", 2, |_| {}).await;
    h.enqueue(Kind::Delete, "Templates", 2, None).await;
    assert_eq!(h.step().await.phase, Phase::Delete);
    lock(&h.srv).drop_after_rename = true;
    let job = h.step().await;
    assert_eq!((job.phase, job.attempts), (Phase::Delete, 1));
    let parked = h.parked("Templates");
    assert_eq!(job.progress.parked.as_deref(), Some(parked.as_str()));
    assert!(h.exists(&parked) && !h.exists("Templates"));
    lock(&h.srv).drop_after_rename = false;
    h.crash();
    let job = h.step().await;
    assert_eq!((job.phase, job.error), (Phase::Done, None));
    assert_eq!(lock(&h.srv).renamed.len(), 1, "no second RENAME");
    assert_eq!(h.deleted(), [parked]);

    // Renamed, then mail arrived before the crash: the resumed step
    // renames it back and fails with everything kept.
    let mut h = harness(CAPS, "Templates", 2, |_| {}).await;
    h.enqueue(Kind::Delete, "Templates", 2, None).await;
    assert_eq!(h.step().await.phase, Phase::Delete);
    lock(&h.srv).drop_after_rename = true;
    assert_eq!(h.step().await.phase, Phase::Delete);
    let parked = h.parked("Templates");
    {
        let mut s = lock(&h.srv);
        s.drop_after_rename = false;
        s.append(&parked, msg("late@x"));
    }
    h.crash();
    let job = h.step().await;
    assert_eq!(job.phase, Phase::Failed);
    assert_eq!(
        job.error.as_deref(),
        Some("changed: the server has 3 messages")
    );
    assert_eq!(h.ids("Templates"), ["late@x", "m0@x", "m1@x"]);
    assert!(!h.exists(&parked));
    assert!(h.deleted().is_empty());

    // The private name was saved but the folder is under its old name
    // (the RENAME never ran, or it was renamed back before the crash):
    // the resumed step checks it again from the start.
    let mut h = harness(CAPS, "Templates", 2, |_| {}).await;
    h.enqueue(Kind::Delete, "Templates", 2, None).await;
    assert_eq!(h.step().await.phase, Phase::Delete);
    lock(&h.srv).drop_after_rename = true;
    assert_eq!(h.step().await.phase, Phase::Delete);
    let parked = h.parked("Templates");
    {
        let mut s = lock(&h.srv);
        s.drop_after_rename = false;
        s.mailbox(&parked).name = "Templates".into();
    }
    h.crash();
    let job = h.step().await;
    assert_eq!((job.phase, job.error), (Phase::Done, None));
    assert_eq!(h.deleted(), [parked]);
    assert!(!h.exists("Templates"));
}

#[tokio::test]
async fn a_folder_re_created_under_its_old_name_keeps_both() {
    // Renamed, then a filter re-created the old name (`fileinto :create`)
    // and mail reached the parked folder before the crash: neither folder
    // is deleted and the job names where the mail is.
    let mut h = harness(CAPS, "Templates", 1, |_| {}).await;
    h.enqueue(Kind::Delete, "Templates", 1, None).await;
    assert_eq!(h.step().await.phase, Phase::Delete);
    lock(&h.srv).drop_after_rename = true;
    assert_eq!(h.step().await.phase, Phase::Delete);
    let parked = h.parked("Templates");
    {
        let mut s = lock(&h.srv);
        s.drop_after_rename = false;
        s.append(&parked, msg("late@x"));
        s.add_mailbox("Templates", None, 900);
        s.append("Templates", msg("filed@x"));
    }
    h.crash();
    let job = h.step().await;
    assert_eq!(job.phase, Phase::Failed);
    let error = job.error.unwrap();
    assert!(
        error.starts_with("2 messages arrived while the folder was being deleted"),
        "{error}"
    );
    assert!(error.contains(&format!("kept as {parked}")), "{error}");
    assert_eq!(h.ids(&parked), ["late@x", "m0@x"]);
    assert_eq!(h.ids("Templates"), ["filed@x"]);
    assert!(h.deleted().is_empty());
}

#[tokio::test]
async fn a_server_that_refuses_rename_deletes_nothing() {
    let mut h = harness(CAPS, "Templates", 1, |_| {}).await;
    h.enqueue(Kind::Delete, "Templates", 1, None).await;
    assert_eq!(h.step().await.phase, Phase::Delete);
    lock(&h.srv).fail_renames = true;
    let job = h.step().await;
    assert_eq!(job.phase, Phase::Failed);
    let error = job.error.unwrap();
    assert!(error.contains("refused to rename"), "{error}");
    assert!(error.ends_with("nothing was deleted"), "{error}");
    assert_eq!(h.ids("Templates"), ["m0@x"]);
    assert!(h.deleted().is_empty());

    // A folder already holding the private name is never taken for ours.
    let mut h = harness(CAPS, "Templates", 1, |_| {}).await;
    h.enqueue(Kind::Delete, "Templates", 1, None).await;
    let parked = h.parked("Templates");
    lock(&h.srv).add_mailbox(&parked, None, 901);
    assert_eq!(h.step().await.phase, Phase::Delete);
    let job = h.step().await;
    assert_eq!(job.phase, Phase::Failed);
    assert!(job.error.unwrap().contains("already exists"));
    assert!(h.exists("Templates") && h.exists(&parked));
    assert!(h.deleted().is_empty() && lock(&h.srv).renamed.is_empty());
}

/// Where [`convert_resumes_after_a_crash_at_each_phase_boundary`] crashes.
#[derive(Debug, Clone, Copy)]
enum Boundary {
    Pending,
    AfterFirstChunk,
    Verify,
    Delete,
}

#[tokio::test]
async fn convert_resumes_after_a_crash_at_each_phase_boundary() {
    for boundary in [
        Boundary::Pending,
        Boundary::AfterFirstChunk,
        Boundary::Verify,
        Boundary::Delete,
    ] {
        // No Archive yet: pending creates it before checking it.
        let mut h = harness(CAPS, "Projects", 5, no_archive).await;
        h.enqueue(Kind::Convert, "Projects", 5, Some("Projects"))
            .await;
        let job = loop {
            let job = h.step().await;
            let reached = match boundary {
                Boundary::Pending => job.phase == Phase::Transfer,
                Boundary::AfterFirstChunk => job.progress.cursor == CHUNK,
                Boundary::Verify => job.phase == Phase::Verify,
                Boundary::Delete => job.phase == Phase::Delete,
            };
            assert!(
                matches!(job.phase, Phase::Transfer | Phase::Verify | Phase::Delete),
                "{boundary:?}: {job:?}"
            );
            if reached {
                break job;
            }
        };
        assert!(h.exists("Projects"), "{boundary:?}");
        if let Boundary::AfterFirstChunk = boundary {
            assert_eq!(job.phase, Phase::Transfer);
            assert_eq!(h.ids("Archive"), ["m0@x", "m1@x"]);
            // The second chunk ran on the server, but the crash lost its
            // progress: the resumed step re-runs it.
            let mut s = lock(&h.srv);
            for uid in [3, 4] {
                s.set_flags("Projects", uid, &[Flag::Keyword(kw("Projects"))]);
                s.move_msg("Projects", uid, "Archive");
            }
        }
        h.crash();
        let job = h.run().await;
        assert_eq!(
            (job.phase, &job.error),
            (Phase::Done, &None),
            "{boundary:?}"
        );
        assert!(!h.exists("Projects"), "{boundary:?}");
        assert_eq!(h.ids("Archive"), ids(5), "{boundary:?}: each message once");
        assert_eq!(h.tagged("Archive", &kw("Projects")), 5, "{boundary:?}");
        assert_eq!(h.deleted(), [h.parked("Projects")], "{boundary:?}");
        assert!(!h.cached("Projects").await, "{boundary:?}");
    }
}

#[tokio::test]
async fn convert_merges_into_the_existing_spelling_of_a_label() {
    let mut h = harness(CAPS, "Projects", 2, |srv| {
        let uid = lock(srv).append("INBOX", msg("i@x"));
        lock(srv).set_flags("INBOX", uid, &[Flag::Keyword(kw("PROJECTS"))]);
    })
    .await;
    h.enqueue(Kind::Convert, "Projects", 2, Some("Projects"))
        .await;
    let job = h.run().await;
    assert_eq!(job.phase, Phase::Done);
    assert_eq!(job.progress.keyword, Some(kw("PROJECTS")));
    assert_eq!(h.tagged("Archive", &kw("PROJECTS")), 2);
}

#[tokio::test]
async fn a_destination_that_cannot_store_labels_fails_with_nothing_moved() {
    let mut h = harness(CAPS, "Projects", 3, |srv| {
        lock(srv).mailbox("Archive").keyword_capable = false;
    })
    .await;
    h.enqueue(Kind::Convert, "Projects", 3, Some("Projects"))
        .await;
    let job = h.step().await;
    assert_eq!(job.phase, Phase::Failed);
    assert!(job.error.unwrap().contains("Archive cannot store labels"));
    assert_eq!(h.ids("Projects"), ids(3));
    assert!(h.ids("Archive").is_empty());
    assert!(lock(&h.srv).stores.is_empty(), "no STORE either");

    // A source without keywords is refused the same way.
    let mut h = harness(CAPS, "Projects", 1, |_| {}).await;
    lock(&h.srv).mailbox("Projects").keyword_capable = false;
    h.enqueue(Kind::Convert, "Projects", 1, Some("Projects"))
        .await;
    assert_eq!(h.step().await.phase, Phase::Failed);
    assert_eq!(h.ids("Projects"), ids(1));
}

#[tokio::test]
async fn gmail_mode_fails_at_pending() {
    let mut h = harness(CAPS, "Projects", 2, |srv| {
        lock(srv).add_mailbox("All Mail", Some(SpecialUse::All), 700);
    })
    .await;
    h.enqueue(Kind::Convert, "Projects", 2, Some("Projects"))
        .await;
    let job = h.step().await;
    assert_eq!(job.phase, Phase::Failed);
    assert!(job.error.unwrap().contains("Gmail mode"));
    assert_eq!(h.ids("Projects"), ids(2));
    assert!(h.ids("All Mail").is_empty() && h.ids("Archive").is_empty());
}

#[tokio::test]
async fn a_message_appended_mid_convert_keeps_the_folder() {
    let mut h = harness(CAPS, "Projects", 5, |_| {}).await;
    h.enqueue(Kind::Convert, "Projects", 5, Some("Projects"))
        .await;
    assert_eq!(h.step().await.phase, Phase::Transfer);
    lock(&h.srv).append("Projects", msg("new@x"));
    let job = h.run().await;
    assert_eq!(job.phase, Phase::Kept);
    assert!(job.error.unwrap().contains("1 new messages"));
    assert_eq!(h.ids("Projects"), ["new@x"], "the new message stays");
    assert_eq!(h.ids("Archive"), ids(5), "the frozen ones moved");
    assert!(h.deleted().is_empty());
}

/// A convert without MOVE whose connection drops between the COPY of the
/// first chunk and its EXPUNGE, then resumes.
async fn copy_expunge_crash(caps: &[&str]) -> (H, Job) {
    let mut h = harness(caps, "Projects", 5, |_| {}).await;
    h.enqueue(Kind::Convert, "Projects", 5, Some("Projects"))
        .await;
    assert_eq!(h.step().await.phase, Phase::Transfer);
    lock(&h.srv).fail_expunges = true;
    let job = h.step().await;
    assert_eq!(
        (job.phase, job.attempts, job.progress.cursor),
        (Phase::Transfer, 1, 0)
    );
    assert_eq!(h.ids("Archive"), ["m0@x", "m1@x"], "copied, not expunged");
    assert_eq!(h.ids("Projects"), ids(5));
    lock(&h.srv).fail_expunges = false;
    h.crash();
    let job = h.run().await;
    (h, job)
}

#[tokio::test]
async fn a_crash_between_copy_and_expunge_loses_nothing() {
    // UIDPLUS: the COPYUID saved before the EXPUNGE skips the re-COPY.
    let (h, job) = copy_expunge_crash(&["IMAP4rev1", "UIDPLUS"]).await;
    assert_eq!(job.phase, Phase::Done);
    assert_eq!(job.progress.copyuids.len(), 5);
    assert_eq!(h.ids("Archive"), ids(5), "no loss and no duplicate");
    assert_eq!(h.tagged("Archive", &kw("Projects")), 5);

    // No COPYUID: the chunk is copied again, a duplicate but no loss.
    let (h, job) = copy_expunge_crash(&["IMAP4rev1"]).await;
    assert_eq!(job.phase, Phase::Done);
    assert!(job.progress.copyuids.is_empty());
    let archived = h.ids("Archive");
    let distinct: BTreeSet<String> = archived.iter().cloned().collect();
    assert_eq!(distinct.into_iter().collect::<Vec<_>>(), ids(5));
    assert_eq!(archived.len(), 7, "the first chunk twice");
    assert!(!h.exists("Projects"));
}

/// A destination that passed the pending EXAMINE but then keeps no
/// keywords, as a lying server would.
async fn lying_destination(caps: &[&str]) -> (H, Job) {
    let mut h = harness(caps, "Projects", 5, |_| {}).await;
    h.enqueue(Kind::Convert, "Projects", 5, Some("Projects"))
        .await;
    assert_eq!(h.step().await.phase, Phase::Transfer);
    lock(&h.srv).mailbox("Archive").keyword_capable = false;
    let job = h.run().await;
    (h, job)
}

#[tokio::test]
async fn a_destination_that_drops_the_label_keeps_the_folder() {
    for (caps, copyuid) in [
        (&["IMAP4rev1", "UIDPLUS", "MOVE"][..], true),
        (&["IMAP4rev1", "MOVE"][..], false),
    ] {
        let (h, job) = lying_destination(caps).await;
        assert_eq!(job.phase, Phase::Kept, "{caps:?}");
        assert!(
            job.error.unwrap().contains("could not be verified"),
            "{caps:?}"
        );
        // Which verify branch ran: by COPYUID or by the keyword count.
        assert_eq!(job.progress.copyuids.len() == 5, copyuid, "{caps:?}");
        assert_eq!(h.ids("Archive"), ids(5), "{caps:?}");
        assert_eq!(h.tagged("Archive", &kw("Projects")), 0, "{caps:?}");
        assert!(h.exists("Projects"), "{caps:?}");
        assert!(h.deleted().is_empty(), "{caps:?}: no DELETE");
    }
}

#[tokio::test]
async fn a_server_that_drops_the_label_on_store_moves_nothing() {
    // Like Stalwart past its keyword limit: PERMANENTFLAGS still says `\*`
    // and the STORE answers OK, but no keyword is kept.
    let mut h = harness(CAPS, "Projects", 3, |_| {}).await;
    h.enqueue(Kind::Convert, "Projects", 3, Some("Projects"))
        .await;
    assert_eq!(h.step().await.phase, Phase::Transfer);
    lock(&h.srv).drop_keywords = true;
    let job = h.run().await;
    assert_eq!(job.phase, Phase::Failed, "{job:?}");
    assert!(
        job.error.unwrap().contains("did not keep the label"),
        "the reason is shown"
    );
    assert_eq!(h.ids("Projects"), ids(3), "nothing moved");
    assert!(h.ids("Archive").is_empty());
    assert!(h.deleted().is_empty(), "no DELETE");
}

#[tokio::test]
async fn a_label_dropped_from_the_second_chunk_on_stops_before_moving_it() {
    let mut h = harness(CAPS, "Projects", 3, |_| {}).await;
    h.enqueue(Kind::Convert, "Projects", 3, Some("Projects"))
        .await;
    assert_eq!(h.step().await.phase, Phase::Transfer);
    let job = h.step().await;
    assert_eq!((job.phase, job.progress.cursor), (Phase::Transfer, CHUNK));
    lock(&h.srv).drop_keywords = true;
    let job = h.run().await;
    assert_eq!(job.phase, Phase::Failed, "{job:?}");
    assert_eq!(h.ids("Archive"), ["m0@x", "m1@x"], "the first chunk moved");
    assert_eq!(h.tagged("Archive", &kw("Projects")), 2, "and is labelled");
    assert_eq!(h.ids("Projects"), ["m2@x"], "the second chunk stays");
    assert!(h.deleted().is_empty(), "no DELETE");
}

#[tokio::test]
async fn convert_writes_the_registered_spelling_of_a_label_without_messages() {
    let mut h = harness(CAPS, "Projects", 2, |_| {}).await;
    // Created through the API: registered, no message carries it yet.
    h.config
        .write(|tx| {
            tx.execute(
                "INSERT INTO label_registry (account_id, label_key, display_name) \
                 VALUES (1, 'projects', 'Projects')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    h.enqueue(Kind::Convert, "Projects", 2, Some("projects"))
        .await;
    let job = h.run().await;
    assert_eq!(job.phase, Phase::Done, "{job:?}");
    assert_eq!(job.progress.keyword, Some(kw("Projects")));
    assert_eq!(h.tagged("Archive", &kw("Projects")), 2);
}

#[tokio::test]
async fn without_uidplus_another_deleted_message_fails_before_any_copy() {
    // No MOVE and no UIDPLUS: the EXPUNGE after a COPY would be refused
    // while m2 is `\Deleted`, and each retry would copy the chunk again.
    let mut h = harness(&["IMAP4rev1"], "Projects", 3, |_| {}).await;
    lock(&h.srv).set_flags("Projects", 3, &[Flag::Deleted]);
    h.enqueue(Kind::Convert, "Projects", 3, Some("Projects"))
        .await;
    assert_eq!(h.step().await.phase, Phase::Transfer);
    let job = h.step().await;
    assert_eq!((job.phase, job.attempts), (Phase::Failed, 0), "{job:?}");
    assert!(job.error.unwrap().contains("marked deleted"));
    assert!(h.ids("Archive").is_empty(), "nothing copied");
    assert_eq!(h.ids("Projects"), ids(3));
    assert!(h.deleted().is_empty());
}

/// `pending_op` rows as `(id, state, attempts, next_at)`, by id.
async fn op_rows(config: &ConfigDb) -> Vec<(String, String, u32, Option<i64>)> {
    config
        .read(|c| {
            let mut stmt =
                c.prepare("SELECT op_id, state, attempts, next_at FROM pending_op ORDER BY op_id")?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<tagmail_store::rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
        .unwrap()
}

/// The cached email id of the message `msgid`.
async fn email_id(h: &H, msgid: &'static str) -> EmailId {
    let rows =
        h.t.query("SELECT email_id, msgid_hdr FROM message", |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .await;
    let (id, _) = rows
        .into_iter()
        .find(|(_, m)| m.as_deref() == Some(msgid))
        .unwrap();
    EmailId::parse(&id).unwrap()
}

fn pending(id: &str, kind: OpKind, email: EmailId, mailbox: Option<MailboxRef>) -> Stored {
    Stored {
        op: Op {
            id: id.to_owned(),
            kind,
            email_ids: [email].into_iter().collect(),
            label: None,
            mailbox,
        },
        account: AccountId(1),
        state: OpState::Pending,
        attempts: 0,
        next_at: None,
        error: None,
        created_at: 0,
        seq: 0,
    }
}

#[tokio::test]
async fn ops_on_a_folder_with_an_active_job_are_deferred_not_failed() {
    let mut h = harness(CAPS, "Projects", 1, |srv| {
        lock(srv).append("INBOX", msg("i@x"));
    })
    .await;
    let (in_folder, in_inbox) = (email_id(&h, "m0@x").await, email_id(&h, "i@x").await);
    let target = MailboxRef {
        name: "Projects".into(),
        special_use: None,
        uidvalidity: 500,
    };
    let due = vec![
        pending("from", OpKind::MarkRead, in_folder, None),
        pending("into", OpKind::Move, in_inbox.clone(), Some(target)),
        pending("other", OpKind::MarkRead, in_inbox, None),
    ];
    let rows = due.clone();
    h.config
        .write(move |tx| {
            for s in &rows {
                executor::insert(tx, s)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let ids = |ops: &[Stored]| ops.iter().map(|s| s.op.id.clone()).collect::<Vec<_>>();
    let run = folders::defer_gated(&h.config, &h.ctx, due.clone(), 1000)
        .await
        .unwrap();
    assert_eq!(ids(&run), ["from", "into", "other"], "no job, no gate");

    h.enqueue(Kind::Convert, "Projects", 1, Some("Projects"))
        .await;
    let run = folders::defer_gated(&h.config, &h.ctx, due.clone(), 1000)
        .await
        .unwrap();
    assert_eq!(ids(&run), ["other"]);
    assert_eq!(
        op_rows(&h.config).await,
        [
            ("from".to_owned(), "pending".to_owned(), 0, Some(1002)),
            ("into".to_owned(), "pending".to_owned(), 0, Some(1002)),
            ("other".to_owned(), "pending".to_owned(), 0, None),
        ]
    );

    // Once the job ends, the ops run.
    let job = h.run().await;
    assert_eq!(job.phase, Phase::Done);
    let run = folders::defer_gated(&h.config, &h.ctx, due, 2000)
        .await
        .unwrap();
    assert_eq!(ids(&run), ["from", "into", "other"]);
}
