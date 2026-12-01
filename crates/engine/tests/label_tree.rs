//! Label tree and folder jobs against real Dovecot (label-tree plan,
//! Step 6, AC8). Every scenario runs twice: `slash_*` on `dovecot` (`/`
//! separator, empty namespace, special-use mailboxes) and `inboxns_*` on
//! `dovecot-inboxns` (`INBOX.` namespace, `.` separator, no special-use, as
//! Horde without SPECIAL-USE). Each test owns a `treeN` user, seeds it over
//! IMAP and drives the engine through the HTTP API's handlers: an `Api`
//! over a `SqliteStore` with the running engine as its `WriteService`.
//!
//! ```bash
//! cargo xtask dovecot up --gmail --inboxns
//! cargo test -p tagmail-engine --features dovecot-tests --test label_tree
//! ```
//!
//! `TAGMAIL_IMAP_ADDR` and `TAGMAIL_IMAP_INBOXNS_ADDR` (default
//! `127.0.0.1:10146`) point them elsewhere. With
//! `TAGMAIL_IMAP_SERVER=stalwart` every test skips: Stalwart has neither
//! variant. Anywhere else a server that is down fails the test.
#![cfg(feature = "dovecot-tests")]

mod common;

use std::time::Duration;

use common::*;
use serde_json::{Value, json};
use tagmail_api_core::sqlite_store::SqliteStore;
use tagmail_api_core::{Api, Method, Request, WriteService};
use tagmail_core::{AccountId, DEFAULT_KEYWORD_LIMIT, encode_label};
use tagmail_imap::*;
use tagmail_store::{BlobStore, CacheDb, ConfigDb, MasterKey};

/// Budget for a label or folder job to finish on the server.
const APPLY: Duration = Duration::from_secs(30);
/// What the skip line names.
const NEEDS: &str = "the Dovecot label-tree servers";

/// How a test server names folders.
#[derive(Debug, Clone, Copy)]
struct Ns {
    server: Server,
    /// The personal namespace prefix.
    prefix: &'static str,
    delimiter: char,
}

const SLASH: Ns = Ns {
    server: Server::Dovecot,
    prefix: "",
    delimiter: '/',
};

const INBOXNS: Ns = Ns {
    server: Server::InboxNs,
    prefix: "INBOX.",
    delimiter: '.',
};

impl Ns {
    /// The wire name of the folder shown as `path`.
    fn wire(self, path: &str) -> String {
        format!(
            "{}{}",
            self.prefix,
            path.replace('/', &self.delimiter.to_string())
        )
    }
}

fn keyword(label: &str) -> String {
    encode_label(label, DEFAULT_KEYWORD_LIMIT)
        .unwrap()
        .as_str()
        .to_owned()
}

fn kw(label: &str) -> Flag {
    Flag::Keyword(keyword(label))
}

/// Creates `name` unless it exists.
async fn create(s: &mut TokioSession, name: &str) {
    match s.create_mailbox(name).await {
        Ok(()) => {}
        Err(Error::No { code: Some(c), .. }) if c.eq_ignore_ascii_case("ALREADYEXISTS") => {}
        Err(e) => panic!("CREATE {name}: {e}"),
    }
}

/// Messages to append: `(Message-ID, flags)`.
type Messages<'a> = &'a [(&'a str, &'a [Flag])];

/// Creates the folders and appends their messages.
async fn seed(ns: Ns, user: &str, folders: &[(&str, Messages<'_>)]) {
    let mut s = second_at(ns.server, user, PASSWORD).await;
    for (mailbox, messages) in folders {
        if !mailbox.eq_ignore_ascii_case("INBOX") {
            create(&mut s, mailbox).await;
        }
        for (id, flags) in *messages {
            s.append(mailbox, flags, &message(id, "Label tree", &[]))
                .await
                .unwrap();
        }
    }
    s.logout().await.unwrap();
}

/// Untagged `LIST "" "*"` lines.
async fn list(ns: Ns, user: &str) -> Vec<String> {
    let mut raw = Raw::login_at(ns.server, user).await;
    let lines = raw.cmd("LIST \"\" \"*\"").await;
    raw.cmd("LOGOUT").await;
    lines
}

/// The `LIST` line of `name`.
fn listed<'a>(lines: &'a [String], name: &str) -> Option<&'a String> {
    lines
        .iter()
        .find(|l| l.ends_with(&format!(" {name}")) || l.ends_with(&format!(" \"{name}\"")))
}

/// The `$label_` keywords of each message in `mailbox` as a fresh IMAP
/// session's `FETCH FLAGS` shows them, sorted.
async fn label_flags(ns: Ns, user: &str, mailbox: &str) -> Vec<Vec<String>> {
    let mut raw = Raw::login_at(ns.server, user).await;
    raw.cmd(&format!("EXAMINE \"{mailbox}\"")).await;
    let lines = raw.cmd("UID FETCH 1:* (FLAGS)").await;
    raw.cmd("LOGOUT").await;
    let mut out: Vec<Vec<String>> = lines
        .iter()
        .filter(|l| l.contains("FETCH"))
        .map(|l| {
            let flags = l
                .split_once("FLAGS (")
                .and_then(|(_, rest)| rest.split_once(')'))
                .map_or("", |(flags, _)| flags);
            let mut labels: Vec<String> = flags
                .split_whitespace()
                .filter(|f| f.starts_with("$label_"))
                .map(str::to_owned)
                .collect();
            labels.sort();
            labels
        })
        .collect();
    out.sort();
    out
}

/// `STATUS MESSAGES` of `mailbox`.
async fn messages(ns: Ns, user: &str, mailbox: &str) -> u32 {
    let mut s = second_at(ns.server, user, PASSWORD).await;
    let st = s.status(mailbox).await.unwrap();
    s.logout().await.unwrap();
    st.messages.unwrap()
}

fn sorted(mut v: Vec<Vec<&str>>) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = v
        .iter_mut()
        .map(|labels| {
            labels.sort_unstable();
            labels.iter().map(|l| (*l).to_owned()).collect()
        })
        .collect();
    out.sort();
    out
}

/// A synced engine over a seeded user and the API in front of it.
struct Tree {
    api: Api<SqliteStore>,
    running: Running,
    _fixture: Fixture,
}

impl Tree {
    /// Starts the engine on `fixture` (reset and seeded by the caller) and
    /// waits for the initial sync.
    async fn start(fixture: Fixture) -> Tree {
        let running = fixture.start(no_override(), None).await;
        running.wait_live().await;
        let dir = fixture.dir().to_owned();
        let key: [u8; 32] = std::fs::read(dir.join("master.key"))
            .unwrap()
            .try_into()
            .unwrap();
        let master = MasterKey::from_bytes(zeroize::Zeroizing::new(key));
        let store = SqliteStore::open(
            ConfigDb::open(&dir.join("config.db")).unwrap(),
            CacheDb::open(&dir.join("cache.db")).unwrap(),
            BlobStore::open(&dir.join("blobs")).unwrap(),
            &master,
        )
        .await
        .unwrap();
        let writes: std::sync::Arc<dyn WriteService> = std::sync::Arc::new(running.engine.clone());
        let api = Api::new(std::sync::Arc::new(store), None).with_writes(writes);
        Tree {
            api,
            running,
            _fixture: fixture,
        }
    }

    async fn stop(self) {
        drop(self.api);
        self.running.stop().await;
    }

    async fn call(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let body = if body.is_null() {
            Vec::new()
        } else {
            body.to_string().into_bytes()
        };
        let resp = self
            .api
            .handle(Request {
                method,
                path,
                query: "",
                body: &body,
            })
            .await;
        let json = serde_json::from_slice(&resp.body).unwrap_or_default();
        (resp.status, json)
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.call(Method::Get, path, Value::Null).await;
        assert_eq!(status, 200, "GET {path}: {body}");
        body
    }

    /// `GET /api/mailboxes`.
    async fn mailboxes(&self) -> Vec<Value> {
        self.get("/api/mailboxes").await.as_array().unwrap().clone()
    }

    /// The `MailboxDto` of the wire name `name`.
    async fn mailbox(&self, name: &str) -> Option<Value> {
        self.mailboxes()
            .await
            .into_iter()
            .find(|m| m["name"] == name)
    }

    async fn id(&self, name: &str) -> i64 {
        self.mailbox(name)
            .await
            .unwrap_or_else(|| panic!("{name} not cached"))["id"]
            .as_i64()
            .unwrap()
    }

    /// `POST /api/mailboxes/{id}/delete`.
    async fn delete(&self, name: &str, expected: u32) -> (u16, Value) {
        let path = format!("/api/mailboxes/{}/delete", self.id(name).await);
        self.call(Method::Post, &path, json!({ "expectedMessages": expected }))
            .await
    }

    /// `POST /api/mailboxes/{id}/convert`.
    async fn convert(&self, name: &str, label: &str, expected: u32) -> (u16, Value) {
        let path = format!("/api/mailboxes/{}/convert", self.id(name).await);
        self.call(
            Method::Post,
            &path,
            json!({ "labelName": label, "expectedMessages": expected }),
        )
        .await
    }

    /// `GET /api/folder-jobs`.
    async fn folder_jobs(&self) -> Vec<Value> {
        self.get("/api/folder-jobs")
            .await
            .as_array()
            .unwrap()
            .clone()
    }

    /// Folder job `id` once it reached `done`, `kept` or `failed`.
    async fn finished(&self, id: i64) -> Value {
        let start = tokio::time::Instant::now();
        loop {
            let job = self
                .folder_jobs()
                .await
                .into_iter()
                .find(|j| j["id"] == id)
                .unwrap_or_default();
            if matches!(job["phase"].as_str(), Some("done" | "kept" | "failed")) {
                return job;
            }
            assert!(
                start.elapsed() < APPLY,
                "folder job {id} did not finish within {APPLY:?}: {job}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Waits until no label job is left.
    async fn label_jobs_done(&self) {
        eventually("label jobs finished", APPLY, || async {
            self.get("/api/label-jobs").await["jobs"]
                .as_array()
                .unwrap()
                .is_empty()
        })
        .await;
    }

    /// Keys of `GET /api/labels`.
    async fn label_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .get("/api/labels")
            .await
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["key"].as_str().unwrap().to_owned())
            .collect();
        keys.sort();
        keys
    }

    /// Waits until `GET /api/labels` lists exactly `keys`: the cache drops
    /// a label once its next sync sees no message carrying it.
    async fn labels_become(&self, keys: &[&str]) {
        let start = tokio::time::Instant::now();
        loop {
            let now = self.label_keys().await;
            if now == keys {
                return;
            }
            assert!(
                start.elapsed() < APPLY,
                "labels still {now:?}, not {keys:?}, after {APPLY:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn namespace(&self) -> Option<String> {
        self.running
            .config
            .read(|c| {
                Ok(c.query_row(
                    "SELECT personal_namespace FROM account WHERE id = 1",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap()
    }
}

// --- Display paths (AC1) -------------------------------------------------

/// The `INBOX.` (or, on `/` with an empty namespace, `INBOX/`) prefix is
/// stripped from `path`; a `\Noselect` parent is not a cached folder.
async fn display_paths(ns: Ns, user: &'static str) {
    let n = nanos();
    let nested = match ns.server {
        // Dovecot's default empty namespace: a folder below INBOX is
        // shown without `INBOX/` by the heuristic.
        Server::Dovecot => format!("INBOX/Projects{n}/Foo"),
        _ => ns.wire(&format!("Projects{n}/Foo")),
    };
    let top = ns.wire(&format!("Top{n}"));
    let fixture = Fixture::on(ns.server, user).await;
    seed(
        ns,
        user,
        &[
            (&nested, &[(&format!("lt-p-{n}@it"), &[])]),
            (&top, &[(&format!("lt-t-{n}@it"), &[])]),
        ],
    )
    .await;
    let t = Tree::start(fixture).await;
    assert_eq!(
        t.namespace().await.as_deref(),
        Some(ns.prefix),
        "NAMESPACE as the server reports it"
    );

    let boxes = t.mailboxes().await;
    let path_of = |name: &str| {
        boxes
            .iter()
            .find(|m| m["name"] == name)
            .unwrap_or_else(|| panic!("{name} not in {boxes:?}"))["path"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(path_of(&nested), format!("Projects{n}/Foo"));
    assert_eq!(path_of(&top), format!("Top{n}"));
    assert_eq!(path_of("INBOX"), "INBOX");
    for m in &boxes {
        let path = m["path"].as_str().unwrap();
        assert!(
            !path.starts_with("INBOX.") && !path.starts_with("INBOX/"),
            "{m}"
        );
        assert_ne!(path, format!("Projects{n}"), "a \\Noselect parent: {m}");
    }
    let folder = t.mailbox(&nested).await.unwrap();
    assert_eq!(folder["role"], Value::Null, "{folder}");
    assert_eq!(folder["hidden"], false, "{folder}");
    assert_eq!(folder["messages"], 1, "{folder}");
    t.stop().await;
}

#[tokio::test]
async fn slash_display_paths_strip_inbox() {
    if skipped_on_stalwart("slash_display_paths_strip_inbox", NEEDS) {
        return;
    }
    display_paths(SLASH, "tree1").await;
}

#[tokio::test]
async fn inboxns_display_paths_strip_the_namespace() {
    if skipped_on_stalwart("inboxns_display_paths_strip_the_namespace", NEEDS) {
        return;
    }
    display_paths(INBOXNS, "tree1").await;
}

// --- Label rename and delete cascades (AC3) ------------------------------

/// INBOX holds one message per label: `Work`, `Work/2026` (plus `Other`)
/// and the unrelated `Workshop`.
async fn seed_work(ns: Ns, user: &str) {
    let n = nanos();
    seed(
        ns,
        user,
        &[(
            "INBOX",
            &[
                (&format!("lt-w-{n}@it"), &[kw("Work")]),
                (&format!("lt-w26-{n}@it"), &[kw("Work/2026"), kw("Other")]),
                (&format!("lt-ws-{n}@it"), &[kw("Workshop")]),
            ],
        )],
    )
    .await;
}

async fn rename_cascade(ns: Ns, user: &'static str) {
    let fixture = Fixture::on(ns.server, user).await;
    seed_work(ns, user).await;
    let t = Tree::start(fixture).await;
    assert_eq!(
        t.label_keys().await,
        ["other", "work", "work/2026", "workshop"]
    );

    let (status, body) = t
        .call(Method::Patch, "/api/labels/work", json!({ "name": "Job" }))
        .await;
    assert_eq!(status, 200, "{body}");
    let mut deleted: Vec<&str> = body["deleted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k.as_str().unwrap())
        .collect();
    deleted.sort_unstable();
    assert_eq!(deleted, ["work", "work/2026"], "{body}");
    t.label_jobs_done().await;

    assert_eq!(
        label_flags(ns, user, "INBOX").await,
        sorted(vec![
            vec![keyword("Job").as_str()],
            vec![keyword("Job/2026").as_str(), keyword("Other").as_str()],
            vec![keyword("Workshop").as_str()],
        ]),
        "the keywords other clients see"
    );
    t.labels_become(&["job", "job/2026", "other", "workshop"])
        .await;

    // Renaming into its own subtree would undo itself: refused.
    let (status, body) = t
        .call(
            Method::Patch,
            "/api/labels/job",
            json!({ "name": "Job/Old" }),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    t.stop().await;
}

#[tokio::test]
async fn slash_label_rename_cascades_to_keywords() {
    if skipped_on_stalwart("slash_label_rename_cascades_to_keywords", NEEDS) {
        return;
    }
    rename_cascade(SLASH, "tree2").await;
}

#[tokio::test]
async fn inboxns_label_rename_cascades_to_keywords() {
    if skipped_on_stalwart("inboxns_label_rename_cascades_to_keywords", NEEDS) {
        return;
    }
    rename_cascade(INBOXNS, "tree2").await;
}

async fn delete_cascade(ns: Ns, user: &'static str) {
    let fixture = Fixture::on(ns.server, user).await;
    seed_work(ns, user).await;
    let t = Tree::start(fixture).await;

    let (status, body) = t
        .call(Method::Delete, "/api/labels/work", Value::Null)
        .await;
    assert_eq!(status, 202, "{body}");
    let mut deleted: Vec<&str> = body["deleted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k.as_str().unwrap())
        .collect();
    deleted.sort_unstable();
    assert_eq!(deleted, ["work", "work/2026"], "{body}");
    t.label_jobs_done().await;

    assert_eq!(
        label_flags(ns, user, "INBOX").await,
        sorted(vec![
            vec![],
            vec![keyword("Other").as_str()],
            vec![keyword("Workshop").as_str()],
        ]),
        "Work and Work/2026 gone, Workshop and Other kept"
    );
    assert_eq!(
        messages(ns, user, "INBOX").await,
        3,
        "messages are not deleted"
    );
    t.labels_become(&["other", "workshop"]).await;
    t.stop().await;
}

#[tokio::test]
async fn slash_label_delete_cascades_to_keywords() {
    if skipped_on_stalwart("slash_label_delete_cascades_to_keywords", NEEDS) {
        return;
    }
    delete_cascade(SLASH, "tree3").await;
}

#[tokio::test]
async fn inboxns_label_delete_cascades_to_keywords() {
    if skipped_on_stalwart("inboxns_label_delete_cascades_to_keywords", NEEDS) {
        return;
    }
    delete_cascade(INBOXNS, "tree3").await;
}

// --- Convert a folder to a label (AC7) -----------------------------------

async fn convert(ns: Ns, user: &'static str) {
    let n = nanos();
    let source = ns.wire(&format!("Clients{n}/Acme"));
    // `dovecot` has a special-use `Archive`; `dovecot-inboxns` has none, so
    // the convert creates `INBOX.Archive` and finds it by name.
    let archive = ns.wire("Archive");
    let fixture = Fixture::on(ns.server, user).await;
    seed(
        ns,
        user,
        &[(
            &source,
            &[
                (&format!("lt-c1-{n}@it"), &[kw("Other")]),
                (&format!("lt-c2-{n}@it"), &[Flag::Seen]),
            ],
        )],
    )
    .await;
    let before = list(ns, user).await;
    assert_eq!(
        listed(&before, &archive).is_some(),
        ns.server == Server::Dovecot,
        "{before:?}"
    );
    let t = Tree::start(fixture).await;
    let folder = t.mailbox(&source).await.expect("source cached");
    assert_eq!(folder["messages"], 2, "{folder}");

    let label = format!("Clients{n}/Acme");
    let (status, body) = t.convert(&source, &label, 2).await;
    assert_eq!(status, 200, "{body}");
    let job = t.finished(body["jobId"].as_i64().unwrap()).await;
    assert_eq!(job["phase"], "done", "{job}");
    assert_eq!(job["total"], 2, "{job}");

    let after = list(ns, user).await;
    assert!(listed(&after, &source).is_none(), "{after:?}");
    let line = listed(&after, &archive).expect("archive folder");
    if ns.server == Server::InboxNs {
        assert!(!line.contains("\\Archive"), "found by name: {line}");
    }
    assert_eq!(
        label_flags(ns, user, &archive).await,
        sorted(vec![
            vec![keyword(&label).as_str()],
            vec![keyword(&label).as_str(), keyword("Other").as_str()],
        ]),
        "every moved message carries the label"
    );
    assert!(t.mailbox(&source).await.is_none(), "dropped from the cache");
    let archived = t.mailbox(&archive).await.expect("archive cached");
    assert_eq!(archived["role"], "archive", "{archived}");
    assert!(
        t.label_keys().await.contains(&label.to_lowercase()),
        "the label is registered"
    );
    t.stop().await;
}

#[tokio::test]
async fn slash_convert_moves_labelled_mail_to_archive() {
    if skipped_on_stalwart("slash_convert_moves_labelled_mail_to_archive", NEEDS) {
        return;
    }
    convert(SLASH, "tree4").await;
}

#[tokio::test]
async fn inboxns_convert_creates_archive_by_name() {
    if skipped_on_stalwart("inboxns_convert_creates_archive_by_name", NEEDS) {
        return;
    }
    convert(INBOXNS, "tree4").await;
}

// --- Templates (AC6, AC10) -----------------------------------------------

async fn templates(ns: Ns, user: &'static str) {
    let n = nanos();
    let templates = ns.wire("Templates");
    let projects = ns.wire(&format!("Projects{n}"));
    let fixture = Fixture::on(ns.server, user).await;
    seed(
        ns,
        user,
        &[
            (&templates, &[(&format!("lt-tpl-{n}@it"), &[])]),
            (&projects, &[(&format!("lt-prj-{n}@it"), &[])]),
        ],
    )
    .await;
    let t = Tree::start(fixture).await;
    let tpl = t.mailbox(&templates).await.expect("Templates cached");
    assert_eq!(tpl["hidden"], true, "{tpl}");
    assert_eq!(tpl["role"], Value::Null, "{tpl}");
    assert_eq!(tpl["path"], "Templates", "{tpl}");
    assert_eq!(t.mailbox(&projects).await.unwrap()["hidden"], false);

    let (status, body) = t.delete(&projects, 1).await;
    assert_eq!(status, 409, "only housekeeping folders: {body}");
    let (status, body) = t.delete(&templates, 0).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["messages"], 1, "{body}");
    assert!(t.folder_jobs().await.is_empty());

    let (status, body) = t.delete(&templates, 1).await;
    assert_eq!(status, 200, "{body}");
    let job = t.finished(body["jobId"].as_i64().unwrap()).await;
    assert_eq!(job["phase"], "done", "{job}");
    let after = list(ns, user).await;
    assert!(listed(&after, &templates).is_none(), "{after:?}");
    assert!(listed(&after, &projects).is_some(), "{after:?}");
    assert!(
        t.mailbox(&templates).await.is_none(),
        "dropped from the cache"
    );
    t.stop().await;
}

#[tokio::test]
async fn slash_templates_hidden_and_deleted() {
    if skipped_on_stalwart("slash_templates_hidden_and_deleted", NEEDS) {
        return;
    }
    templates(SLASH, "tree5").await;
}

#[tokio::test]
async fn inboxns_templates_hidden_and_deleted() {
    if skipped_on_stalwart("inboxns_templates_hidden_and_deleted", NEEDS) {
        return;
    }
    templates(INBOXNS, "tree5").await;
}

// --- Trash and Sent are never deleted or converted (AC6, AC7, S1) --------

/// Special-use attributes a server can put on a LIST line.
const SPECIAL_USE: [&str; 7] = [
    "\\Sent",
    "\\Trash",
    "\\Drafts",
    "\\Junk",
    "\\Archive",
    "\\All",
    "\\Flagged",
];

async fn guard(ns: Ns, user: &'static str) {
    let n = nanos();
    let trash = ns.wire("Trash");
    let sent = ns.wire("Sent");
    let fixture = Fixture::on(ns.server, user).await;
    seed(
        ns,
        user,
        &[
            (&trash, &[(&format!("lt-trash-{n}@it"), &[])]),
            (&sent, &[(&format!("lt-sent-{n}@it"), &[Flag::Seen])]),
        ],
    )
    .await;

    // The precondition: on `dovecot-inboxns` Trash and Sent are known by
    // name only, so the 409s below exercise the name fallback.
    let lines = list(ns, user).await;
    let trash_line = listed(&lines, &trash).expect("Trash listed");
    let sent_line = listed(&lines, &sent).expect("Sent listed");
    match ns.server {
        Server::InboxNs => {
            for line in &lines {
                assert!(
                    SPECIAL_USE.iter().all(|u| !line.contains(u)),
                    "no special-use expected: {line}"
                );
            }
        }
        _ => {
            assert!(trash_line.contains("\\Trash"), "{trash_line}");
            assert!(sent_line.contains("\\Sent"), "{sent_line}");
        }
    }

    let t = Tree::start(fixture).await;
    for (name, role) in [(&trash, "trash"), (&sent, "sent")] {
        let m = t.mailbox(name).await.expect("cached");
        assert_eq!(m["role"], role, "{m}");
        if ns.server == Server::InboxNs {
            assert_eq!(m["specialUse"], Value::Null, "{m}");
        }
        let (status, body) = t.delete(name, 1).await;
        assert_eq!(status, 409, "delete {name}: {body}");
        let (status, body) = t.convert(name, "Kept", 1).await;
        assert_eq!(status, 409, "convert {name}: {body}");
    }
    let (status, body) = t.delete("INBOX", 0).await;
    assert_eq!(status, 409, "delete INBOX: {body}");
    assert!(t.folder_jobs().await.is_empty(), "no job was queued");

    // Past the API's check, the runner refuses against the live LIST too.
    let engine = &t.running.engine;
    let deleting = engine
        .enqueue_folder_delete(AccountId(1), &trash, 1)
        .await
        .unwrap();
    let job = t.finished(deleting.id).await;
    assert_eq!(job["phase"], "failed", "{job}");
    assert!(
        job["error"].as_str().unwrap().starts_with("refused"),
        "{job}"
    );
    let converting = engine
        .enqueue_folder_convert(AccountId(1), &sent, 1, "Kept")
        .await
        .unwrap();
    let job = t.finished(converting.id).await;
    assert_eq!(job["phase"], "failed", "{job}");
    assert!(
        job["error"].as_str().unwrap().starts_with("refused"),
        "{job}"
    );

    let after = list(ns, user).await;
    assert!(listed(&after, &trash).is_some(), "{after:?}");
    assert!(listed(&after, &sent).is_some(), "{after:?}");
    assert_eq!(messages(ns, user, &trash).await, 1);
    assert_eq!(messages(ns, user, &sent).await, 1);
    t.stop().await;
}

#[tokio::test]
async fn slash_guard_refuses_special_use_trash_and_sent() {
    if skipped_on_stalwart("slash_guard_refuses_special_use_trash_and_sent", NEEDS) {
        return;
    }
    guard(SLASH, "tree6").await;
}

#[tokio::test]
async fn inboxns_guard_refuses_trash_and_sent_by_name() {
    if skipped_on_stalwart("inboxns_guard_refuses_trash_and_sent_by_name", NEEDS) {
        return;
    }
    guard(INBOXNS, "tree6").await;
}
