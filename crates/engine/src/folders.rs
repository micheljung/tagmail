//! Folder delete and convert-to-label jobs (label-tree plan, Step 3b).
//!
//! A `folder_job` row is a small state machine run on the account worker
//! between sync steps, one step per turn like a label job:
//!
//! - **delete**: `pending` → `delete` → `done`.
//! - **convert**: `pending` → `transfer` (one chunk per step) → `verify` →
//!   `delete` → `done`.
//!
//! Any step may end the job as `kept` (the folder stays because deleting it
//! could lose something: sub-folders, new mail, unverified labels) or
//! `failed` (refused or changed: nothing more is done). Each step's result
//! is one config transaction plus a `FolderJob` change, so a restart resumes
//! at the last committed phase. The runner never trusts the API's checks or
//! the cache: it re-reads the server (LIST, STATUS, SELECT/EXAMINE) at every
//! phase, and a changed UIDVALIDITY ends the job without a DELETE.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;
use tagmail_api_core::ops_dto::{FolderJobDto, FolderJobKindDto, FolderJobPhaseDto, FolderJobRow};
use tagmail_api_core::{WriteError, WriteResult};
use tagmail_core::label::valid_label_path;
use tagmail_core::ops::{self, ArchiveMode, Destination, LabelArg};
use tagmail_core::{
    AccountId, DEFAULT_KEYWORD_LIMIT, Keyword, LabelKey, MailboxRowId, SpecialUse, encode_label,
};
use tagmail_imap::{
    CopyUid, FetchSpec, Flag, ImapSession, MailboxInfo, SearchCriteria, SelectOptions, StoreOp,
    Uid, UidSet,
};
use tagmail_store::rusqlite::{self, OptionalExtension, params};
use tagmail_store::{ChangeOp, ConfigDb, Entity};

use crate::cache::SyncState;
use crate::ctx::Ctx;
use crate::error::{Error, Result};
use crate::executor::{self, MAX_ATTEMPTS, Mailboxes, OpError, Stored};
use crate::jobs::{JobFuture, Priority};
use crate::supervisor::{ConnectorFactory, Engine, Session};
use crate::{labels, message, sync};

/// Frozen UIDs a convert moves per step.
pub(crate) const CHUNK: usize = 500;
/// How long an op on a folder with an active job waits before it is
/// looked at again.
const DEFER_SECS: i64 = 2;

type Kind = FolderJobKindDto;
type Phase = FolderJobPhaseDto;

const ACTIVE: &str = "phase NOT IN ('done', 'kept', 'failed')";
const GONE: &str = "the folder no longer exists on the server";
const RECREATED: &str =
    "the folder was re-created on the server (its UIDVALIDITY changed); nothing was deleted";

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Pending => "pending",
        Phase::Transfer => "transfer",
        Phase::Verify => "verify",
        Phase::Delete => "delete",
        Phase::Done => "done",
        Phase::Kept => "kept",
        Phase::Failed => "failed",
    }
}

fn is_active(p: Phase) -> bool {
    !matches!(p, Phase::Done | Phase::Kept | Phase::Failed)
}

/// What a job has frozen and done so far (`folder_job.progress`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Progress {
    /// The source UIDs frozen at `pending`; mail that arrives later stays.
    #[serde(default)]
    pub uids: Vec<u32>,
    /// How many of `uids` are transferred.
    #[serde(default)]
    pub cursor: usize,
    /// `(source, destination)` UID pairs from COPYUID.
    #[serde(default)]
    pub copyuids: Vec<(u32, u32)>,
    /// The label keyword, frozen at `pending`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    /// The destination's UIDVALIDITY the COPYUID pairs belong to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest_uidvalidity: Option<u32>,
    /// The private name the folder is renamed to right before its DELETE
    /// ([`parked_name`]), saved before the RENAME is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked: Option<String>,
}

impl Progress {
    /// Adds the pairs of `copy` that belong to the destination; whether
    /// any was new.
    fn record(&mut self, copy: Option<CopyUid>) -> bool {
        let Some(copy) = copy.filter(|c| Some(c.uid_validity.0) == self.dest_uidvalidity) else {
            return false;
        };
        let known: BTreeSet<u32> = self.copyuids.iter().map(|(s, _)| *s).collect();
        let before = self.copyuids.len();
        self.copyuids.extend(
            copy.source
                .iter()
                .zip(&copy.destination)
                .map(|(s, d)| (s.0, d.0))
                .filter(|(s, _)| !known.contains(s)),
        );
        self.copyuids.len() > before
    }
}

/// A `folder_job` row.
#[derive(Debug, Clone)]
pub(crate) struct Job {
    pub id: i64,
    pub account: AccountId,
    pub kind: Kind,
    /// The wire (mUTF-7) name.
    pub mailbox: String,
    pub uidvalidity: Option<u32>,
    pub expected: u32,
    pub label_name: Option<String>,
    pub destination: Option<String>,
    pub baseline: Option<u32>,
    pub phase: Phase,
    pub progress: Progress,
    pub error: Option<String>,
    pub attempts: u32,
    /// The display path, for the DTO.
    pub path: String,
}

fn bad(what: impl std::fmt::Display) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        format!("folder_job: {what}").into(),
    )
}

const COLUMNS: &str = "id, account_id, kind, mailbox_name, uidvalidity, expected_messages, \
     label_name, destination, baseline, phase, progress, error, attempts";

fn job_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Job> {
    let kind: String = r.get(2)?;
    let phase: String = r.get(9)?;
    let progress: String = r.get(10)?;
    Ok(Job {
        id: r.get(0)?,
        account: AccountId(r.get(1)?),
        kind: match kind.as_str() {
            "delete" => Kind::Delete,
            "convert" => Kind::Convert,
            other => return Err(bad(format!("kind {other:?}"))),
        },
        mailbox: r.get(3)?,
        uidvalidity: r.get(4)?,
        expected: r.get(5)?,
        label_name: r.get(6)?,
        destination: r.get(7)?,
        baseline: r.get(8)?,
        phase: [
            Phase::Pending,
            Phase::Transfer,
            Phase::Verify,
            Phase::Delete,
            Phase::Done,
            Phase::Kept,
            Phase::Failed,
        ]
        .into_iter()
        .find(|p| phase_name(*p) == phase)
        .ok_or_else(|| bad(format!("phase {phase:?}")))?,
        progress: serde_json::from_str(&progress).map_err(bad)?,
        error: r.get(11)?,
        attempts: r.get(12)?,
        path: String::new(),
    })
}

/// Jobs matching `filter` (`?1` bound to `arg`), with their display paths.
async fn load(config: &ConfigDb, ctx: &Ctx, filter: &'static str, arg: i64) -> Result<Vec<Job>> {
    let rows: Vec<(Job, Option<String>)> = config
        .read(move |c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {COLUMNS} FROM folder_job WHERE {filter} ORDER BY id"
            ))?;
            let jobs = stmt
                .query_map([arg], job_row)?
                .collect::<rusqlite::Result<Vec<Job>>>()?;
            let mut out = Vec::with_capacity(jobs.len());
            for job in jobs {
                let namespace: Option<String> = c
                    .query_row(
                        "SELECT personal_namespace FROM account WHERE id = ?1",
                        [job.account.0],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                out.push((job, namespace));
            }
            Ok(out)
        })
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for (mut job, namespace) in rows {
        let account = job.account.0;
        let cached: Vec<(String, Option<char>)> = ctx
            .read(move |c| {
                let mut stmt = c.prepare_cached(
                    "SELECT name, delimiter FROM mailbox WHERE account_id = ?1 ORDER BY id",
                )?;
                let rows = stmt
                    .query_map([account], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1)?
                                .and_then(|d| d.chars().next()),
                        ))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        job.path = job_path(cached, &job.mailbox, namespace.as_deref());
        out.push(job);
    }
    Ok(out)
}

/// The display path of `mailbox` among the account's `cached` mailboxes,
/// as `MailboxDto.path` shows it (`display_paths`); a mailbox no longer
/// cached takes the account's delimiter.
fn job_path(
    mut cached: Vec<(String, Option<char>)>,
    mailbox: &str,
    namespace: Option<&str>,
) -> String {
    let at = match cached.iter().position(|(n, _)| n == mailbox) {
        Some(at) => at,
        None => {
            let delimiter = cached.iter().find_map(|(_, d)| *d);
            cached.push((mailbox.to_owned(), delimiter));
            cached.len() - 1
        }
    };
    ops::display_paths(cached.iter().map(|(n, d)| (n.as_str(), *d)), namespace).swap_remove(at)
}

async fn by_id(config: &ConfigDb, ctx: &Ctx, id: i64) -> Result<Job> {
    load(config, ctx, "id = ?1", id)
        .await?
        .pop()
        .ok_or_else(|| Error::Store(tagmail_store::Error::Corrupt(format!("folder_job {id}"))))
}

pub(crate) async fn has_jobs(config: &ConfigDb, account: AccountId) -> Result<bool> {
    Ok(config
        .read(move |c| {
            Ok(c.query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM folder_job WHERE account_id = ?1 AND {ACTIVE})"
                ),
                [account.0],
                |r| r.get(0),
            )?)
        })
        .await?)
}

fn dto(job: &Job, progress: String) -> FolderJobDto {
    FolderJobRow {
        id: job.id,
        account_id: job.account.0,
        kind: job.kind,
        mailbox_name: job.mailbox.clone(),
        label_name: job.label_name.clone(),
        phase: job.phase,
        progress,
        error: job.error.clone(),
    }
    .into_dto(job.path.clone())
}

fn progress_json(job: &Job) -> Result<String> {
    serde_json::to_string(&job.progress)
        .map_err(|e| Error::Store(tagmail_store::Error::Corrupt(format!("folder_job: {e}"))))
}

async fn emit(ctx: &Ctx, job: &Job, progress: String) -> Result<FolderJobDto> {
    let (id, dto) = (job.id, dto(job, progress));
    let payload = json!(dto);
    ctx.write(move |w| {
        w.emit(Entity::FolderJob, id, ChangeOp::Upsert, Some(payload));
        Ok(())
    })
    .await?;
    Ok(dto)
}

/// Writes the job's state in one transaction and publishes it.
async fn save(config: &ConfigDb, ctx: &Ctx, job: &Job) -> Result<()> {
    let progress = progress_json(job)?;
    let row = (
        job.id,
        job.uidvalidity,
        job.destination.clone(),
        job.baseline,
        phase_name(job.phase),
        progress.clone(),
        job.error.clone(),
        job.attempts,
    );
    config
        .write(move |tx| {
            let (id, uidvalidity, destination, baseline, phase, progress, error, attempts) = row;
            tx.execute(
                "UPDATE folder_job SET uidvalidity = ?2, destination = ?3, baseline = ?4, \
                 phase = ?5, progress = ?6, error = ?7, attempts = ?8 WHERE id = ?1",
                params![
                    id,
                    uidvalidity,
                    destination,
                    baseline,
                    phase,
                    progress,
                    error,
                    attempts
                ],
            )?;
            Ok(())
        })
        .await?;
    emit(ctx, job, progress).await.map(drop)
}

/// Records a step's result: the new state, or one more failed attempt (the
/// job fails after [`MAX_ATTEMPTS`] in a row).
async fn settle(config: &ConfigDb, ctx: &Ctx, id: i64, result: Result<Job>) -> Result<Job> {
    let job = match result {
        Ok(mut job) => {
            if is_active(job.phase) {
                job.attempts = 0;
                job.error = None;
            }
            job
        }
        Err(e) => {
            // Reloaded, not the state the step started from: the step may
            // have saved a COPYUID mapping before it failed.
            let mut job = by_id(config, ctx, id).await?;
            job.attempts += 1;
            job.error = Some(e.to_string());
            if job.attempts >= MAX_ATTEMPTS {
                job.phase = Phase::Failed;
            }
            tracing::warn!(
                job = job.id,
                phase = phase_name(job.phase),
                attempts = job.attempts,
                error = %e,
                "folder_job step failed"
            );
            job
        }
    };
    save(config, ctx, &job).await?;
    Ok(job)
}

fn advance(mut job: Job, phase: Phase) -> Job {
    tracing::info!(
        job = job.id,
        kind = ?job.kind,
        from = phase_name(job.phase),
        to = phase_name(phase),
        "folder_job"
    );
    job.phase = phase;
    job
}

/// Ends the job as `kept` or `failed` with `why`.
fn end(mut job: Job, phase: Phase, why: impl Into<String>) -> Job {
    let why = why.into();
    tracing::warn!(
        job = job.id,
        kind = ?job.kind,
        from = phase_name(job.phase),
        to = phase_name(phase),
        reason = why,
        "folder_job stopped"
    );
    job.phase = phase;
    job.error = Some(why);
    job
}

fn changed(messages: u32) -> String {
    format!("changed: the server has {messages} messages")
}

fn nonexistent(e: &tagmail_imap::Error) -> bool {
    matches!(e, tagmail_imap::Error::No { code: Some(c), .. } if c.eq_ignore_ascii_case("NONEXISTENT"))
}

/// A sub-folder of `name` in an unfiltered LIST, `\Noselect` ones
/// included: `sync::list` drops those, and a server may delete them along
/// with their parent.
fn child_of(listed: &[MailboxInfo], name: &str) -> Option<String> {
    let mut delimiters: BTreeSet<char> = listed
        .iter()
        .filter(|m| m.name == name)
        .filter_map(|m| m.delimiter)
        .collect();
    if delimiters.is_empty() {
        delimiters = listed.iter().filter_map(|m| m.delimiter).collect();
    }
    delimiters.into_iter().find_map(|d| {
        let prefix = format!("{name}{d}");
        listed
            .iter()
            .find(|m| m.name.starts_with(&prefix))
            .map(|m| m.name.clone())
    })
}

async fn namespace(config: &ConfigDb, account: AccountId) -> Result<Option<String>> {
    Ok(config
        .read(move |c| {
            Ok(c.query_row(
                "SELECT personal_namespace FROM account WHERE id = ?1",
                [account.0],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
        })
        .await?)
}

/// Re-checks at `pending` what the API checked from the cache, against
/// the live server: the folder exists, has no role (special-use or by
/// name), is housekeeping for a delete, and has no sub-folders. `Some`
/// ends the job.
async fn guards<S: ImapSession>(
    s: &mut S,
    config: &ConfigDb,
    job: &Job,
) -> Result<Option<(Phase, String)>> {
    let listed = s.list().await?;
    let Some(me) = listed.iter().find(|m| m.name == job.mailbox) else {
        return Ok(Some((Phase::Failed, GONE.to_owned())));
    };
    if !me.selectable {
        return Ok(Some((
            Phase::Failed,
            "refused: the folder holds no messages of its own".to_owned(),
        )));
    }
    let ns = namespace(config, job.account).await?;
    if let Some(role) = ops::role_of(&me.name, me.special_use, me.delimiter, ns.as_deref()) {
        tracing::warn!(
            job = job.id,
            ?role,
            by_name = me.special_use.is_none(),
            "folder_job refused"
        );
        return Ok(Some((
            Phase::Failed,
            format!("refused: {} is the account's {role:?} folder", job.path),
        )));
    }
    if job.kind == Kind::Delete
        && !ops::is_housekeeping(&me.name, me.special_use, me.delimiter, ns.as_deref())
    {
        return Ok(Some((
            Phase::Failed,
            "refused: only housekeeping folders such as Templates can be deleted".to_owned(),
        )));
    }
    if let Some(child) = child_of(&listed, &job.mailbox) {
        return Ok(Some((
            Phase::Kept,
            format!("the folder has sub-folders ({child}); nothing was deleted"),
        )));
    }
    Ok(None)
}

/// Whether the live UIDVALIDITY contradicts the recorded one.
fn recreated(job: &Job, live: u32) -> bool {
    job.uidvalidity.is_some_and(|v| v != live)
}

fn missing(what: &'static str) -> Error {
    Error::Imap(tagmail_imap::Error::Protocol(format!(
        "STATUS without {what}"
    )))
}

/// Runs the job's next step on `s` and returns its new state, unsaved.
/// `Err` is a transient failure: the step is retried from its last saved
/// state.
pub(crate) async fn job_step<S: ImapSession>(
    s: &mut S,
    ctx: &Ctx,
    config: &ConfigDb,
    job: Job,
    configured: Option<ArchiveMode>,
    chunk: usize,
) -> Result<Job> {
    match (job.phase, job.kind) {
        (Phase::Pending, Kind::Delete) => pending_delete(s, config, job).await,
        (Phase::Pending, Kind::Convert) => pending_convert(s, ctx, config, job, configured).await,
        (Phase::Transfer, _) => transfer(s, ctx, config, job, chunk.max(1)).await,
        (Phase::Verify, _) => verify(s, job).await,
        (Phase::Delete, _) => {
            // `finish` runs here, not inside `delete`: its sync future would
            // be embedded once per exit of `delete` and, in a debug build,
            // overflow a test thread's stack.
            let job = delete(s, ctx, config, job).await?;
            if job.phase == Phase::Done {
                finish(s, ctx, job).await
            } else {
                Ok(job)
            }
        }
        _ => Ok(job),
    }
}

async fn pending_delete<S: ImapSession>(s: &mut S, config: &ConfigDb, mut job: Job) -> Result<Job> {
    if let Some((phase, why)) = guards(s, config, &job).await? {
        return Ok(end(job, phase, why));
    }
    let st = match s.status(&job.mailbox).await {
        Ok(st) => st,
        Err(e) if nonexistent(&e) => return Ok(end(job, Phase::Failed, GONE)),
        Err(e) => return Err(e.into()),
    };
    let uidvalidity = st.uid_validity.ok_or_else(|| missing("UIDVALIDITY"))?.0;
    if recreated(&job, uidvalidity) {
        return Ok(end(job, Phase::Failed, RECREATED));
    }
    let messages = st.messages.ok_or_else(|| missing("MESSAGES"))?;
    if messages != job.expected {
        return Ok(end(job, Phase::Failed, changed(messages)));
    }
    job.uidvalidity = Some(uidvalidity);
    Ok(advance(job, Phase::Delete))
}

/// The keyword the label is stored as, spelled as a label op would
/// ([`labels::spelling`]): an existing label keeps its spelling whatever
/// case the user typed, so a convert merges into it.
async fn keyword_for(
    ctx: &Ctx,
    config: &ConfigDb,
    name: &str,
) -> Result<std::result::Result<Keyword, String>> {
    let name = match labels::spelling(ctx, config, &LabelKey::of(name)).await? {
        Some(labels::Spelling::Keyword(kw)) => return Ok(Ok(kw)),
        Some(labels::Spelling::Name(known)) => known,
        None => name.to_owned(),
    };
    Ok(encode_label(&name, DEFAULT_KEYWORD_LIMIT).map_err(|e| format!("the label name: {e}")))
}

async fn pending_convert<S: ImapSession>(
    s: &mut S,
    ctx: &Ctx,
    config: &ConfigDb,
    mut job: Job,
    configured: Option<ArchiveMode>,
) -> Result<Job> {
    if let Some((phase, why)) = guards(s, config, &job).await? {
        return Ok(end(job, phase, why));
    }
    let name = match job.label_name.as_deref().map(valid_label_path) {
        Some(Ok(name)) => name,
        Some(Err(e)) => return Ok(end(job, Phase::Failed, format!("the label name: {e}"))),
        None => return Ok(end(job, Phase::Failed, "a convert needs a label name")),
    };
    let keyword = match keyword_for(ctx, config, &name).await? {
        Ok(kw) => kw,
        Err(why) => return Ok(end(job, Phase::Failed, why)),
    };
    let sel = match s.select(&job.mailbox, SelectOptions::default()).await {
        Ok(sel) => sel,
        Err(e) if nonexistent(&e) => return Ok(end(job, Phase::Failed, GONE)),
        Err(e) => return Err(e.into()),
    };
    if recreated(&job, sel.uid_validity.0) {
        return Ok(end(job, Phase::Failed, RECREATED));
    }
    // Live PERMANENTFLAGS, not the cache: a source that cannot hold the
    // keyword would move mail out unlabelled.
    if !sel.keyword_capable {
        return Ok(end(
            job,
            Phase::Failed,
            "refused: the folder cannot store labels; nothing was moved",
        ));
    }
    let uids = s.uid_search(SearchCriteria::All).await?;
    if uids.len() != u64::from(job.expected) {
        let n = u32::try_from(uids.len()).unwrap_or(u32::MAX);
        return Ok(end(job, Phase::Failed, changed(n)));
    }
    let frozen_uidvalidity = sel.uid_validity.0;

    let mut mbs = Mailboxes::load(s, ctx, configured).await?;
    if mbs.mode == ArchiveMode::MoveAll {
        return Ok(end(
            job,
            Phase::Failed,
            "refused: the account archives into All Mail (Gmail mode); nothing was moved",
        ));
    }
    // The destination first (created when missing), then checked live: a
    // just-created Archive is cached as keyword-capable by default.
    let dest = match executor::resolve_destination(s, ctx, &Destination::Archive, &mut mbs).await {
        Ok(dest) => dest,
        Err(OpError::Fatal(e)) => return Err(e),
        Err(OpError::Failed(why) | OpError::KeywordNotPersisted(why)) => {
            return Ok(end(job, Phase::Failed, why));
        }
    };
    if dest == job.mailbox {
        return Ok(end(
            job,
            Phase::Failed,
            "refused: the folder is the archive folder",
        ));
    }
    // SELECT, not EXAMINE: a read-only mailbox has no PERMANENTFLAGS
    // (Dovecot answers EXAMINE with `PERMANENTFLAGS ()`, RFC 3501 6.3.2).
    let examined = s.select(&dest, SelectOptions::default()).await?;
    if !examined.keyword_capable {
        return Ok(end(
            job,
            Phase::Failed,
            format!("refused: the archive folder {dest} cannot store labels; nothing was moved"),
        ));
    }
    let baseline = s
        .uid_search(SearchCriteria::Keyword(keyword.as_str().to_owned()))
        .await?
        .len();
    job.uidvalidity = Some(frozen_uidvalidity);
    job.destination = Some(dest);
    job.baseline = Some(u32::try_from(baseline).unwrap_or(u32::MAX));
    job.progress = Progress {
        uids: uids.iter().map(|u| u.0).collect(),
        cursor: 0,
        copyuids: Vec::new(),
        keyword: Some(keyword.as_str().to_owned()),
        dest_uidvalidity: Some(examined.uid_validity.0),
        parked: None,
    };
    Ok(advance(job, Phase::Transfer))
}

/// The label name of a `$label_` keyword (the keyword itself otherwise).
fn decoded(keyword: &Keyword) -> String {
    match tagmail_core::classify_keyword(keyword) {
        tagmail_core::KeywordClass::Label { name, .. } => name,
        tagmail_core::KeywordClass::Hidden => keyword.as_str().to_owned(),
    }
}

/// The destination and keyword a convert froze at `pending`.
fn frozen(job: &Job) -> Option<(String, String)> {
    Some((job.destination.clone()?, job.progress.keyword.clone()?))
}

/// Labels and moves the next chunk of frozen UIDs. Re-running a chunk is
/// safe: STORE is idempotent and UIDs already gone from the source are
/// no-ops for STORE, MOVE, COPY and EXPUNGE.
async fn transfer<S: ImapSession>(
    s: &mut S,
    ctx: &Ctx,
    config: &ConfigDb,
    mut job: Job,
    chunk: usize,
) -> Result<Job> {
    let Some((dest, keyword)) = frozen(&job) else {
        return Ok(end(job, Phase::Failed, "the job lost its destination"));
    };
    let total = job.progress.uids.len();
    if job.progress.cursor >= total {
        return Ok(advance(job, Phase::Verify));
    }
    let sel = match s.select(&job.mailbox, SelectOptions::default()).await {
        Ok(sel) => sel,
        Err(e) if nonexistent(&e) => return Ok(end(job, Phase::Failed, GONE)),
        Err(e) => return Err(e.into()),
    };
    if recreated(&job, sel.uid_validity.0) {
        return Ok(end(job, Phase::Failed, RECREATED));
    }
    let to = (job.progress.cursor + chunk).min(total);
    let set: UidSet = job.progress.uids[job.progress.cursor..to]
        .iter()
        .map(|u| Uid(*u))
        .collect();
    s.store_flags(&set, StoreOp::Add, &[Flag::Keyword(keyword.clone())], None)
        .await?;
    // Read the label back before anything moves: a server can accept the
    // STORE and keep nothing (Stalwart past its keyword limit), and mail
    // moved without its label loses the grouping. Earlier chunks were
    // checked the same way, so they stay labelled.
    let kept = Keyword::new(keyword.clone()).map(|kw| LabelKey::of(&decoded(&kw)));
    let fetched = s.fetch(&set, &FetchSpec::flags()).await?;
    let dropped = fetched
        .iter()
        .filter_map(message::fetched)
        .any(|f| match &kept {
            Ok(key) => ops::label_spellings(&f.location.keywords, key).is_empty(),
            Err(_) => true,
        });
    if dropped {
        return Ok(end(
            job,
            Phase::Failed,
            format!(
                "the server did not keep the label {keyword} on the folder's messages; \
                 nothing more was moved"
            ),
        ));
    }
    if s.capabilities().r#move() {
        let moved = s.move_messages(&set, &dest).await?;
        job.progress.record(moved.copy_uid);
    } else {
        // COPY and EXPUNGE separately, with the COPYUID saved in between:
        // a crash before the EXPUNGE resumes without copying the recorded
        // UIDs again. Without UIDPLUS there is no COPYUID, so a resumed
        // chunk is copied again: duplicates in the destination, never loss.
        // Without UIDPLUS the EXPUNGE after the COPY is refused while any
        // other message is `\Deleted`; a retry would copy the chunk again.
        if !s.capabilities().uidplus() {
            let deleted = s.uid_search(SearchCriteria::Deleted).await?;
            if !deleted.difference(&set).is_empty() {
                return Ok(end(
                    job,
                    Phase::Failed,
                    "the server cannot remove only these messages while others in the \
                     folder are marked deleted (no UIDPLUS); nothing more was moved",
                ));
            }
        }
        let copied: BTreeSet<u32> = job.progress.copyuids.iter().map(|(s, _)| *s).collect();
        let rest: UidSet = set.iter().filter(|u| !copied.contains(&u.0)).collect();
        if !rest.is_empty() {
            let copy = s.copy_messages(&rest, &dest).await?;
            if job.progress.record(copy.copy_uid) {
                save(config, ctx, &job).await?;
            }
        }
        s.expunge_uids(&set).await?;
    }
    job.progress.cursor = to;
    if to == total {
        return Ok(advance(job, Phase::Verify));
    }
    Ok(job)
}

/// The source is empty and every frozen message carries the keyword in
/// the destination; else the folder is kept.
async fn verify<S: ImapSession>(s: &mut S, job: Job) -> Result<Job> {
    let Some((dest, keyword)) = frozen(&job) else {
        return Ok(end(job, Phase::Failed, "the job lost its destination"));
    };
    let examined = match s
        .select(
            &dest,
            SelectOptions {
                read_only: true,
                qresync: None,
            },
        )
        .await
    {
        Ok(sel) => sel,
        Err(e) if nonexistent(&e) => {
            return Ok(end(
                job,
                Phase::Kept,
                format!("the archive folder {dest} disappeared; the folder was kept"),
            ));
        }
        Err(e) => return Err(e.into()),
    };
    if job.progress.dest_uidvalidity != Some(examined.uid_validity.0) {
        return Ok(end(
            job,
            Phase::Kept,
            format!("the archive folder {dest} changed during the convert; the folder was kept"),
        ));
    }
    let st = match s.status(&job.mailbox).await {
        Ok(st) => st,
        Err(e) if nonexistent(&e) => return Ok(end(job, Phase::Failed, GONE)),
        Err(e) => return Err(e.into()),
    };
    if recreated(
        &job,
        st.uid_validity.ok_or_else(|| missing("UIDVALIDITY"))?.0,
    ) {
        return Ok(end(job, Phase::Failed, RECREATED));
    }
    let left = st.messages.ok_or_else(|| missing("MESSAGES"))?;
    if left != 0 {
        return Ok(end(
            job,
            Phase::Kept,
            format!("{left} new messages stayed in the folder; it was kept"),
        ));
    }
    let total = job.progress.uids.len() as u64;
    let mapped: BTreeMap<u32, u32> = job.progress.copyuids.iter().copied().collect();
    let tagged = if job.progress.uids.iter().all(|u| mapped.contains_key(u)) {
        // Every frozen message has a known destination UID: count exactly
        // those that carry the keyword.
        let uids: UidSet = job.progress.uids.iter().map(|u| Uid(mapped[u])).collect();
        s.uid_search(SearchCriteria::UidsKeyword { uids, keyword })
            .await?
            .len()
            == total
    } else {
        // No complete mapping (MOVE without COPYUID, or a re-run chunk):
        // the keyword count must have grown by the whole frozen set.
        let baseline = u64::from(job.baseline.unwrap_or(0));
        s.uid_search(SearchCriteria::Keyword(keyword)).await?.len() >= baseline + total
    };
    if !tagged {
        return Ok(end(
            job,
            Phase::Kept,
            format!(
                "the label could not be verified on all {total} messages in {dest}; \
                 the folder was kept"
            ),
        ));
    }
    Ok(advance(job, Phase::Delete))
}

/// The private name a folder is renamed to right before its DELETE: a
/// sibling (same parent, same namespace) that no client or server-side
/// filter files mail into. Spelled in ASCII, so appending it to the
/// display path gives the display path of the renamed folder.
pub(crate) fn parked_name(mailbox: &str, job: i64) -> String {
    format!("{mailbox} (deleting {job})")
}

/// Deletes the folder without deleting mail that arrives meanwhile. IMAP
/// has no conditional DELETE, so the folder is first renamed to
/// [`parked_name`]: from then on, mail filed under its old name is refused
/// (or lands in a folder re-created under that name) instead of joining
/// it. The renamed folder is re-checked and deleted only if it still holds
/// what the job expects; else it is renamed back and the job fails with
/// all its mail kept. Then a LIST so the cache drops the folder.
///
/// Every step resumes: the private name is saved before the RENAME, so a
/// restart finds the folder under its old name (no RENAME yet, or renamed
/// back), under the private name (renamed), or under neither (the DELETE
/// ran but its answer was lost). The residual window is a client that
/// names the private folder itself between its STATUS and the DELETE.
async fn delete<S: ImapSession>(
    s: &mut S,
    ctx: &Ctx,
    config: &ConfigDb,
    mut job: Job,
) -> Result<Job> {
    let listed = s.list().await?;
    let parked = parked_name(&job.mailbox, job.id);
    let shown = parked_name(&job.path, job.id);
    let listed_has = |name: &str| listed.iter().any(|m| m.name == name);
    // The private name was checked free before it was saved: when it
    // exists now, our RENAME ran.
    let renamed = job.progress.parked.as_deref() == Some(parked.as_str()) && listed_has(&parked);
    let current = if renamed { &parked } else { &job.mailbox };
    if let Some(child) = child_of(&listed, current) {
        let kept = if renamed {
            unpark(s, &job, &parked, &shown).await?
        } else {
            String::new()
        };
        return Ok(end(
            job,
            Phase::Kept,
            format!("the folder has sub-folders ({child}); nothing was deleted{kept}"),
        ));
    }
    if s.selected()
        .is_some_and(|n| n == job.mailbox || n == parked)
    {
        s.select(
            "INBOX",
            SelectOptions {
                read_only: true,
                qresync: None,
            },
        )
        .await?;
    }
    let want = match job.kind {
        Kind::Delete => job.expected,
        Kind::Convert => 0,
    };
    if !renamed {
        let st = match s.status(&job.mailbox).await {
            Ok(st) => st,
            // Gone already: our DELETE ran but its answer was lost.
            Err(e) if nonexistent(&e) => return Ok(gone(job)),
            Err(e) => return Err(e.into()),
        };
        if recreated(
            &job,
            st.uid_validity.ok_or_else(|| missing("UIDVALIDITY"))?.0,
        ) {
            return Ok(end(job, Phase::Failed, RECREATED));
        }
        let messages = st.messages.ok_or_else(|| missing("MESSAGES"))?;
        if messages != want {
            return Ok(end(job, Phase::Failed, changed(messages)));
        }
        if job.progress.parked.is_none() {
            if listed_has(&parked) {
                return Ok(end(
                    job,
                    Phase::Failed,
                    format!("refused: a folder named {shown} already exists; nothing was deleted"),
                ));
            }
            job.progress.parked = Some(parked.clone());
            save(config, ctx, &job).await?;
        }
        match s.rename_mailbox(&job.mailbox, &parked).await {
            Ok(()) => {}
            Err(e) if nonexistent(&e) => return Ok(gone(job)),
            Err(e @ tagmail_imap::Error::No { .. }) => {
                return Ok(end(
                    job,
                    Phase::Failed,
                    format!(
                        "the server refused to rename the folder before deleting it ({e}); \
                         nothing was deleted"
                    ),
                ));
            }
            Err(e) => return Err(e.into()),
        }
    }
    let st = match s.status(&parked).await {
        Ok(st) => st,
        Err(e) if nonexistent(&e) => return Ok(gone(job)),
        Err(e) => return Err(e.into()),
    };
    let messages = st.messages.ok_or_else(|| missing("MESSAGES"))?;
    if messages != want {
        let kept = unpark(s, &job, &parked, &shown).await?;
        let why = if kept.is_empty() {
            changed(messages)
        } else {
            format!(
                "{messages} messages arrived while the folder was being deleted; \
                 nothing was deleted{kept}"
            )
        };
        return Ok(end(job, Phase::Failed, why));
    }
    match s.delete_mailbox(&parked).await {
        Ok(()) => {}
        Err(e) if nonexistent(&e) => {}
        Err(e @ tagmail_imap::Error::No { .. }) => {
            let kept = unpark(s, &job, &parked, &shown).await?;
            return Ok(end(
                job,
                Phase::Failed,
                format!("the server refused the DELETE ({e}); nothing was deleted{kept}"),
            ));
        }
        Err(e) => return Err(e.into()),
    }
    tracing::info!(
        job = job.id,
        mailbox = job.mailbox,
        messages,
        "folder deleted"
    );
    Ok(gone(job))
}

/// Renames the parked folder back to its name. Empty when it was; else
/// where the folder and its mail are kept, for the job's message (a folder
/// re-created under the old name meanwhile refuses the RENAME).
async fn unpark<S: ImapSession>(s: &mut S, job: &Job, parked: &str, shown: &str) -> Result<String> {
    match s.rename_mailbox(parked, &job.mailbox).await {
        Ok(()) => Ok(String::new()),
        Err(e @ tagmail_imap::Error::No { .. }) => {
            tracing::warn!(job = job.id, parked, error = %e, "folder_job could not rename back");
            Ok(format!(
                "; the folder and its mail are kept as {shown}, because it could not be \
                 renamed back ({e})"
            ))
        }
        Err(e) => Err(e.into()),
    }
}

/// [`delete`]'s answer when the folder is gone: the job is `done` once
/// [`finish`] has run.
fn gone(job: Job) -> Job {
    advance(job, Phase::Done)
}

/// The folder is gone: a LIST so the cache drops it, and a sync of a
/// convert's destination.
async fn finish<S: ImapSession>(s: &mut S, ctx: &Ctx, mut job: Job) -> Result<Job> {
    let rows = sync::list(s, ctx).await?;
    if let Some(row) = job.destination.as_ref().and_then(|d| {
        rows.iter()
            .find(|r| &r.name == d && r.state == SyncState::Live)
    }) {
        // The moved messages show in the destination at once.
        if let Err(e) = sync::sync_mailbox(s, ctx, row, &|| false).await {
            if e.is_fatal() {
                return Err(e);
            }
            tracing::warn!(job = job.id, error = %e, "post-convert sync failed");
        }
    }
    job.error = None;
    Ok(job)
}

fn step_job<'a, F: ConnectorFactory>(
    s: &'a mut Session<F>,
    ctx: &'a Ctx,
    config: Arc<ConfigDb>,
    job: Job,
    configured: Option<ArchiveMode>,
) -> JobFuture<'a, Job> {
    Box::pin(async move { job_step(s, ctx, &config, job, configured, CHUNK).await })
}

/// Runs one step of the account's oldest active folder job; `false` when
/// it could not make progress now.
pub(crate) async fn run_step<F: ConnectorFactory>(
    engine: &Engine<F>,
    ctx: &Ctx,
    account: AccountId,
) -> Result<bool> {
    let config = engine.inner.stores.config.clone();
    let filter = "account_id = ?1 AND phase NOT IN ('done', 'kept', 'failed')";
    let Some(job) = load(&config, ctx, filter, account.0)
        .await?
        .into_iter()
        .next()
    else {
        return Ok(false);
    };
    let id = job.id;
    let configured = engine.inner.overlays.get(account).archive_mode;
    let result = engine
        .run_job(account, Priority::Background, {
            let config = config.clone();
            move |s, ctx| step_job::<F>(s, ctx, config, job, configured)
        })
        .await;
    // The worker could not take the step: not an attempt of the job.
    if let Err(Error::Unavailable(_)) = result {
        return Ok(false);
    }
    let progressed = result.is_ok();
    let job = settle(&config, ctx, id, result).await?;
    if job.kind == Kind::Convert && matches!(job.phase, Phase::Transfer | Phase::Done) {
        register(engine, &job).await?;
    }
    Ok(progressed)
}

/// Registers a convert's label in the account (idempotent).
async fn register<F: ConnectorFactory>(engine: &Engine<F>, job: &Job) -> Result<()> {
    let (Some(name), Some(keyword)) = (&job.label_name, &job.progress.keyword) else {
        return Ok(());
    };
    let Ok(keyword) = Keyword::new(keyword.clone()) else {
        return Ok(());
    };
    let label = LabelArg {
        keyword,
        key: LabelKey::of(name),
    };
    engine.ensure_registered(job.account, &label).await
}

/// Defers the ops of `due` whose source or target mailbox has an active
/// folder job (their `next_at` moves out; they stay pending and keep their
/// attempts) and returns the others.
pub(crate) async fn defer_gated(
    config: &ConfigDb,
    ctx: &Ctx,
    due: Vec<Stored>,
    now: i64,
) -> Result<Vec<Stored>> {
    let account = ctx.account.0;
    let busy: BTreeSet<String> = config
        .read(move |c| {
            let mut stmt = c.prepare(&format!(
                "SELECT mailbox_name FROM folder_job WHERE account_id = ?1 AND {ACTIVE}"
            ))?;
            let rows = stmt
                .query_map([account], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .await?;
    if busy.is_empty() || due.is_empty() {
        return Ok(due);
    }
    let ops: Vec<(String, Vec<String>)> = due
        .iter()
        .map(|s| {
            let ids =
                s.op.email_ids
                    .iter()
                    .map(|e| e.as_str().to_owned())
                    .collect();
            (s.op.id.clone(), ids)
        })
        .collect();
    let sources: BTreeMap<String, BTreeSet<String>> = ctx
        .read(move |c| {
            let mut stmt = c.prepare_cached(
                "SELECT DISTINCT mb.name FROM message m \
                 JOIN location l ON l.message_id = m.id JOIN mailbox mb ON mb.id = l.mailbox_id \
                 WHERE m.account_id = ?1 AND m.email_id = ?2",
            )?;
            let mut out = BTreeMap::new();
            for (op, ids) in ops {
                let mut names = BTreeSet::new();
                for id in ids {
                    for name in stmt.query_map(params![account, id], |r| r.get::<_, String>(0))? {
                        names.insert(name?);
                    }
                }
                out.insert(op, names);
            }
            Ok(out)
        })
        .await?;
    let (gated, run): (Vec<Stored>, Vec<Stored>) = due.into_iter().partition(|s| {
        s.op.mailbox
            .as_ref()
            .is_some_and(|m| busy.contains(&m.name))
            || sources
                .get(&s.op.id)
                .is_some_and(|names| !names.is_disjoint(&busy))
    });
    if !gated.is_empty() {
        let ids: Vec<String> = gated.iter().map(|s| s.op.id.clone()).collect();
        tracing::info!(ops = ?ids, folders = ?busy, "ops wait for a folder job");
        config
            .write(move |tx| {
                for id in ids {
                    tx.execute(
                        "UPDATE pending_op SET next_at = ?2 WHERE op_id = ?1 AND state = 'pending'",
                        params![id, now + DEFER_SECS],
                    )?;
                }
                Ok(())
            })
            .await?;
    }
    Ok(run)
}

/// Inserts a job for `mailbox` unless one is active for it; `None` then.
pub(crate) async fn insert_job(
    config: &ConfigDb,
    account: AccountId,
    kind: Kind,
    mailbox: &str,
    uidvalidity: Option<u32>,
    expected: u32,
    label_name: Option<String>,
) -> Result<Option<i64>> {
    let mailbox = mailbox.to_owned();
    Ok(config
        .write(move |tx| {
            let busy: bool = tx.query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM folder_job \
                     WHERE account_id = ?1 AND mailbox_name = ?2 AND {ACTIVE})"
                ),
                params![account.0, mailbox],
                |r| r.get(0),
            )?;
            if busy {
                return Ok(None);
            }
            tx.execute(
                "INSERT INTO folder_job (account_id, kind, mailbox_name, uidvalidity, \
                 expected_messages, label_name) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    account.0,
                    match kind {
                        Kind::Delete => "delete",
                        Kind::Convert => "convert",
                    },
                    mailbox,
                    uidvalidity,
                    expected,
                    label_name
                ],
            )?;
            Ok(Some(tx.last_insert_rowid()))
        })
        .await?)
}

impl<F: ConnectorFactory> Engine<F> {
    /// Queues a hard DELETE of the folder `mailbox_name` (wire name) that
    /// holds `expected_messages`. The API's guards run first; the runner
    /// re-checks them against the server before deleting anything.
    pub async fn enqueue_folder_delete(
        &self,
        account: AccountId,
        mailbox_name: &str,
        expected_messages: u32,
    ) -> WriteResult<FolderJobDto> {
        self.enqueue_folder_job(account, Kind::Delete, mailbox_name, expected_messages, None)
            .await
    }

    /// Queues a convert of the folder `mailbox_name` into the label
    /// `label_name`: its messages get the label and move to the archive
    /// folder, then the emptied folder is deleted.
    pub async fn enqueue_folder_convert(
        &self,
        account: AccountId,
        mailbox_name: &str,
        expected_messages: u32,
        label_name: &str,
    ) -> WriteResult<FolderJobDto> {
        let name = valid_label_path(label_name)
            .map_err(|e| WriteError::invalid("labelName", e.to_string()))?;
        self.enqueue_folder_job(
            account,
            Kind::Convert,
            mailbox_name,
            expected_messages,
            Some(name),
        )
        .await
    }

    async fn enqueue_folder_job(
        &self,
        account: AccountId,
        kind: Kind,
        mailbox_name: &str,
        expected: u32,
        label_name: Option<String>,
    ) -> WriteResult<FolderJobDto> {
        let ctx = self.ctx(account);
        let name = mailbox_name.to_owned();
        let cached: Option<u32> = ctx
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT uidvalidity FROM mailbox WHERE account_id = ?1 AND name = ?2",
                    params![account.0, name],
                    |r| r.get(0),
                )
                .optional()?)
            })
            .await
            .map_err(WriteError::internal)?;
        let Some(uidvalidity) = cached else {
            return Err(WriteError::NotFound("no such mailbox".to_owned()));
        };
        // The folder the user confirmed: a re-created one fails at pending.
        let uidvalidity = (uidvalidity != 0).then_some(uidvalidity);
        let config = &self.inner.stores.config;
        let Some(id) = insert_job(
            config,
            account,
            kind,
            mailbox_name,
            uidvalidity,
            expected,
            label_name,
        )
        .await
        .map_err(WriteError::internal)?
        else {
            return Err(WriteError::Conflict(
                "a job for this folder is still running".to_owned(),
            ));
        };
        let job = by_id(config, &ctx, id)
            .await
            .map_err(WriteError::internal)?;
        let progress = progress_json(&job).map_err(WriteError::internal)?;
        let dto = emit(&ctx, &job, progress)
            .await
            .map_err(WriteError::internal)?;
        tracing::info!(job = id, kind = ?kind, mailbox = mailbox_name, "folder_job queued");
        self.wake(account).notify_one();
        Ok(dto)
    }

    /// `POST /api/mailboxes/{id}/delete` and `/convert`: checks the
    /// request against the cache and the account before any job row is
    /// written, then queues the job.
    pub(crate) async fn request_folder_job(
        &self,
        id: MailboxRowId,
        kind: Kind,
        expected: u32,
        label_name: Option<String>,
    ) -> WriteResult<FolderJobDto> {
        let Some(folder) = self.cached_folder(id).await? else {
            return Err(WriteError::NotFound("no such mailbox".to_owned()));
        };
        let account = folder.account;
        let (namespace, configured) = self.folder_account(account).await?;
        folder.refusal(kind, namespace.as_deref(), configured)?;
        let config = &self.inner.stores.config;
        if active_job(config, account, &folder.name)
            .await
            .map_err(WriteError::internal)?
        {
            return Err(WriteError::Conflict(
                "a job for this folder is still running".to_owned(),
            ));
        }
        if !folder.live {
            return Err(WriteError::Syncing(
                "the folder is still syncing; try again in a moment".to_owned(),
            ));
        }
        if folder.messages != expected {
            return Err(WriteError::Changed {
                messages: folder.messages,
            });
        }
        match label_name {
            Some(label) => {
                self.enqueue_folder_convert(account, &folder.name, expected, &label)
                    .await
            }
            None => {
                self.enqueue_folder_delete(account, &folder.name, expected)
                    .await
            }
        }
    }

    /// Mailbox `id` as the cache holds it, with its account's other
    /// mailboxes.
    async fn cached_folder(&self, id: MailboxRowId) -> WriteResult<Option<CachedFolder>> {
        self.inner
            .stores
            .cache
            .read(move |c| {
                let Some((account, name, delimiter, special_use, sync_state, keyword_capable)) = c
                    .query_row(
                        "SELECT account_id, name, delimiter, special_use, sync_state, \
                         keyword_capable FROM mailbox WHERE id = ?1",
                        [id.0],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, Option<String>>(2)?,
                                r.get::<_, Option<String>>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, bool>(5)?,
                            ))
                        },
                    )
                    .optional()?
                else {
                    return Ok(None);
                };
                let mut stmt = c.prepare_cached(
                    "SELECT name, delimiter, special_use FROM mailbox WHERE account_id = ?1",
                )?;
                let siblings = stmt
                    .query_map([account], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                // Expunged messages lose their location; `\Deleted` ones keep
                // it: `MailboxDto.messages`.
                let messages: u32 = c.query_row(
                    "SELECT count(*) FROM location WHERE mailbox_id = ?1",
                    [id.0],
                    |r| r.get(0),
                )?;
                let delimiter = delimiter.and_then(|d| d.chars().next());
                let child_delimiters: BTreeSet<char> = match delimiter {
                    Some(d) => [d].into(),
                    None => siblings
                        .iter()
                        .filter_map(|(_, d, _)| d.as_deref().and_then(|d| d.chars().next()))
                        .collect(),
                };
                let child = siblings.iter().any(|(n, _, _)| {
                    child_delimiters
                        .iter()
                        .any(|d| n.starts_with(&format!("{name}{d}")))
                });
                let has_all = siblings.iter().any(|(_, _, u)| {
                    u.as_deref().and_then(|u| u.parse::<SpecialUse>().ok()) == Some(SpecialUse::All)
                });
                Ok(Some(CachedFolder {
                    account: AccountId(account),
                    name,
                    delimiter,
                    special_use: special_use.and_then(|u| u.parse().ok()),
                    live: sync_state == "live",
                    keyword_capable,
                    messages,
                    child,
                    has_all,
                }))
            })
            .await
            .map_err(WriteError::internal)
    }

    /// The account's personal namespace and configured archive mode.
    async fn folder_account(
        &self,
        account: AccountId,
    ) -> WriteResult<(Option<String>, Option<ArchiveMode>)> {
        self.inner
            .stores
            .config
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT personal_namespace, archive_mode FROM account WHERE id = ?1",
                    [account.0],
                    |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<String>>(1)?
                                .and_then(|m| m.parse::<ArchiveMode>().ok()),
                        ))
                    },
                )
                .optional()?
                .unwrap_or_default())
            })
            .await
            .map_err(WriteError::internal)
    }

    /// `GET /api/folder-jobs`: every job, oldest first.
    pub(crate) async fn folder_job_dtos(&self) -> WriteResult<Vec<FolderJobDto>> {
        let config = &self.inner.stores.config;
        // Any account's context reads the shared cache.
        let ctx = self.ctx(AccountId(0));
        let jobs = load(config, &ctx, "id > ?1", 0)
            .await
            .map_err(WriteError::internal)?;
        jobs.iter()
            .map(|job| Ok(dto(job, progress_json(job).map_err(WriteError::internal)?)))
            .collect()
    }
}

/// What the API checks a folder delete or convert against.
struct CachedFolder {
    account: AccountId,
    /// Wire name.
    name: String,
    delimiter: Option<char>,
    special_use: Option<SpecialUse>,
    /// `sync_state` is `live`: the count can be trusted.
    live: bool,
    keyword_capable: bool,
    /// `MailboxDto.messages`.
    messages: u32,
    /// A cached mailbox is named `name<delimiter>...`.
    child: bool,
    /// The account has a `\All` mailbox (Gmail mode unless configured).
    has_all: bool,
}

impl CachedFolder {
    /// Why `kind` must not run on this folder (409), from what does not
    /// change while the user confirms; the runner re-checks it live.
    fn refusal(
        &self,
        kind: Kind,
        namespace: Option<&str>,
        configured: Option<ArchiveMode>,
    ) -> WriteResult<()> {
        let refuse = |why: String| Err(WriteError::Conflict(why));
        let path = ops::display_path(&self.name, self.delimiter, namespace);
        match ops::role_of(&self.name, self.special_use, self.delimiter, namespace) {
            Some(ops::MailboxRole::Inbox) => {
                return refuse("INBOX cannot be deleted or converted".to_owned());
            }
            Some(role) => {
                return refuse(format!(
                    "{path} is the account's {role:?} folder; it cannot be deleted or converted"
                ));
            }
            None => {}
        }
        if kind == Kind::Delete
            && !ops::is_housekeeping(&self.name, self.special_use, self.delimiter, namespace)
        {
            return refuse("only housekeeping folders such as Templates can be deleted".to_owned());
        }
        if self.child {
            return refuse(format!("{path} has sub-folders; move or delete them first"));
        }
        if kind == Kind::Convert {
            if ArchiveMode::detect(configured, self.has_all) == ArchiveMode::MoveAll {
                return refuse(
                    "the account archives into All Mail (Gmail mode); its folders cannot be \
                     converted to labels"
                        .to_owned(),
                );
            }
            if !self.keyword_capable {
                return refuse(format!(
                    "{path} cannot store labels, so it cannot be converted"
                ));
            }
        }
        Ok(())
    }
}

/// Whether a job for `mailbox` is active.
async fn active_job(config: &ConfigDb, account: AccountId, mailbox: &str) -> Result<bool> {
    let mailbox = mailbox.to_owned();
    Ok(config
        .read(move |c| {
            Ok(c.query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM folder_job \
                     WHERE account_id = ?1 AND mailbox_name = ?2 AND {ACTIVE})"
                ),
                params![account.0, mailbox],
                |r| r.get(0),
            )?)
        })
        .await?)
}

/// Loads a job, runs one step on `s` and records the result: what
/// [`run_step`] does on the account worker, for tests.
#[cfg(test)]
pub(crate) async fn step_once<S: ImapSession>(
    s: &mut S,
    ctx: &Ctx,
    config: &ConfigDb,
    id: i64,
    configured: Option<ArchiveMode>,
    chunk: usize,
) -> Result<Job> {
    let job = by_id(config, ctx, id).await?;
    let result = job_step(s, ctx, config, job, configured, chunk).await;
    settle(config, ctx, id, result).await
}
