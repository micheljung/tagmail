//! One task per account (plan §3.4 connection budget): a worker connection
//! runs initial sync, polls and the text pass; a second connection IDLEs on
//! INBOX and wakes the worker. With a budget of one, the worker IDLEs
//! itself between polls. Failures back off and show in the runtime status.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use tagmail_api_core::dto::{
    AccountProblem, AccountTestDto, AuthMethod, LabelDto, TestStepDto, TlsMode,
};
use tagmail_api_core::ops_dto::{
    FolderJobDto, FolderJobKindDto, LabelChangeDto, LabelJobDto, LabelPatchDto, NewLabelDto, OpDto,
    OpStatusDto,
};
use tagmail_api_core::{
    AccountRegistry, BoxFuture, ChangeFeed, FetchRawError, NewAccount, OpRequest, RuntimeStatus,
    Secret, Submitted, WriteResult, WriteService,
};
use tagmail_core::{AccountId, MailboxRowId, MessageRowId};
use tagmail_imap::{
    Capabilities, CapabilityOverride, Connector, IdleStop, ImapSession, Password, Pool, PoolConfig,
    Pooled, Sasl, Security, SelectOptions, ServerConfig,
};
use tagmail_store::rusqlite::OptionalExtension;
use tagmail_store::{
    BlobStore, CacheDb, ChangeOp, ConfigDb, DEFAULT_RAW_CAP, Entity, Sealed, Vault,
};
use tokio::sync::{Notify, Semaphore, SemaphorePermit, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::cache::{self, MailboxRow, SyncState};
use crate::ctx::Ctx;
use crate::error::{Error, Result, TIMED_OUT, test_message};
use crate::executor;
use crate::jobs::{JobFuture, Jobs, Priority, erase};
use crate::overlay::Overlays;
use crate::probe::{self, ProbeState};
use crate::raw;
use crate::smtp::{LettreSender, SmtpAuth, SmtpSender, SmtpServer};
use crate::sync::{self, Progress};
use crate::{AccessTokens, TokenError};

/// Compressed size of the raw message cache before LRU eviction.
pub const DEFAULT_RAW_CACHE_BYTES: u64 = 1024 * 1024 * 1024;
/// IMAP connections of all accounts together.
pub const DEFAULT_MAX_TOTAL_CONNECTIONS: usize = 8;
/// Accounts running a bulk step (initial-sync window, text batch) at once.
pub const DEFAULT_BULK_PERMITS: usize = 1;
/// Delay between the starts of two accounts at startup.
pub const DEFAULT_START_STAGGER: Duration = Duration::from_secs(2);
/// Share of `start_stagger` added at random to each delayed start.
const STAGGER_JITTER: f64 = 0.5;
/// Cache messages deleted per write transaction when an account is removed.
const PURGE_CHUNK: usize = 1000;

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// How often mailboxes other than INBOX (and INBOX without IDLE) are
    /// polled.
    pub poll_interval: Duration,
    /// Messages per text-pass batch.
    pub text_batch: usize,
    /// Reconnect backoff after a failure, doubled up to `retry_max`.
    pub retry_min: Duration,
    pub retry_max: Duration,
    /// Authentication backoff and pool settings; `max_connections` comes
    /// from the account.
    pub pool: PoolConfig,
    /// Largest raw message fetched on open.
    pub raw_cap: u64,
    /// The raw cache is trimmed to this many compressed bytes after each
    /// fetch.
    pub raw_cache_bytes: u64,
    /// A draft is saved to IMAP once it has not been edited for this long;
    /// a changed attachment list or an explicit save saves it at once.
    pub draft_debounce: Duration,
    /// How long Sent is watched after the first send of an account whose
    /// server may file sent mail itself.
    pub sent_probe: Duration,
    /// Outbox and draft-save retry backoff, doubled up to the max.
    pub outbox_retry_min: Duration,
    pub outbox_retry_max: Duration,
    /// SMTP attempts before an item fails for good.
    pub max_send_attempts: u32,
    /// Uploads not attached to a draft are removed after this long.
    pub upload_grace: Duration,
    /// Sent outbox items stay listed this long.
    pub sent_keep: Duration,
    /// Connection budget shared by all accounts: an account starting gets
    /// its `max_connections`, at most what the running accounts left, and
    /// at least one.
    pub max_total_connections: usize,
    /// Bulk steps of all accounts that may run at once; INBOX on IDLE,
    /// polls and jobs never wait for one.
    pub bulk_permits: usize,
    /// `start_all` starts the n-th account after n times this, plus jitter.
    pub start_stagger: Duration,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            poll_interval: Duration::from_secs(120),
            text_batch: 100,
            retry_min: Duration::from_secs(1),
            retry_max: Duration::from_secs(60),
            pool: PoolConfig::default(),
            raw_cap: DEFAULT_RAW_CAP,
            raw_cache_bytes: DEFAULT_RAW_CACHE_BYTES,
            draft_debounce: Duration::from_secs(30),
            sent_probe: Duration::from_secs(10),
            outbox_retry_min: Duration::from_secs(30),
            outbox_retry_max: Duration::from_secs(60 * 60),
            max_send_attempts: 5,
            upload_grace: Duration::from_secs(24 * 60 * 60),
            sent_keep: Duration::from_secs(60 * 60),
            max_total_connections: DEFAULT_MAX_TOTAL_CONNECTIONS,
            bulk_permits: DEFAULT_BULK_PERMITS,
            start_stagger: DEFAULT_START_STAGGER,
        }
    }
}

/// An account's IMAP settings with the decrypted password.
#[derive(Debug, Clone)]
pub struct AccountSettings {
    pub id: AccountId,
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub username: String,
    /// The password; for OAuth accounts the refresh token as loaded, and
    /// the access token in the settings a [`ConnectorFactory`] is given.
    pub password: Password,
    pub auth_method: AuthMethod,
    pub max_connections: usize,
}

impl AccountSettings {
    /// The SASL mechanism `password` is for.
    pub fn sasl(&self) -> Sasl {
        match self.auth_method {
            AuthMethod::Password => Sasl::Password,
            AuthMethod::OauthGoogle => Sasl::XOAuth2,
        }
    }
}

/// Builds the IMAP connector of an account.
pub trait ConnectorFactory: Send + Sync + 'static {
    type Connector: Connector;

    fn connector(&self, account: &AccountSettings) -> Self::Connector;
}

/// Connects with TLS or STARTTLS as configured, trusting the Mozilla roots.
#[derive(Debug, Clone, Default)]
pub struct ImapConnectorFactory {
    pub capability_override: CapabilityOverride,
    /// Connect without TLS whatever the account says; for local test
    /// servers only.
    pub insecure_plaintext: bool,
}

impl ConnectorFactory for ImapConnectorFactory {
    type Connector = ServerConfig;

    fn connector(&self, a: &AccountSettings) -> ServerConfig {
        let mut config = ServerConfig::new(
            a.host.clone(),
            a.port,
            if self.insecure_plaintext {
                Security::Plain
            } else {
                a.security
            },
            a.username.clone(),
            a.password.clone(),
        );
        config.capability_override = self.capability_override.clone();
        config.sasl = a.sasl();
        config
    }
}

/// Logs an account in: a password account with its factory's connector;
/// an OAuth account fetches an access token before each login and, when
/// the server rejects it, forces one refresh and tries once more before
/// the pool's authentication backoff applies.
pub(crate) enum Login<F: ConnectorFactory> {
    Password(F::Connector),
    OAuth {
        factory: Arc<F>,
        /// `password` is ignored: each login puts the access token there.
        settings: AccountSettings,
        refresh_token: Secret,
        tokens: Option<Arc<dyn AccessTokens>>,
    },
}

impl<F: ConnectorFactory> Login<F> {
    fn new(
        factory: &Arc<F>,
        settings: AccountSettings,
        tokens: Option<Arc<dyn AccessTokens>>,
    ) -> Login<F> {
        match settings.auth_method {
            AuthMethod::Password => Login::Password(factory.connector(&settings)),
            AuthMethod::OauthGoogle => Login::OAuth {
                refresh_token: Secret::new(settings.password.expose().to_owned()),
                factory: factory.clone(),
                settings,
                tokens,
            },
        }
    }
}

/// An access token from `tokens`, or [`TokenError::NotConfigured`].
pub(crate) async fn oauth_token(
    tokens: Option<&dyn AccessTokens>,
    account: Option<AccountId>,
    refresh_token: &Secret,
    force: bool,
) -> Result<Password, TokenError> {
    let tokens = tokens.ok_or(TokenError::NotConfigured)?;
    let token = tokens.access_token(account, refresh_token, force).await?;
    Ok(Password::new(token.expose()))
}

/// A token failure as a login error: a revoked grant or a missing OAuth
/// client is an authentication failure (backoff, shown in the status),
/// a provider outage a temporary one.
fn token_login_error(e: TokenError) -> tagmail_imap::Error {
    match e {
        TokenError::Unavailable(_) => tagmail_imap::Error::Unavailable(e.to_string()),
        TokenError::Revoked(_) | TokenError::NotConfigured => {
            tagmail_imap::Error::Auth(e.to_string())
        }
    }
}

impl<F: ConnectorFactory> Connector for Login<F> {
    type Session = Session<F>;

    async fn connect(&self) -> tagmail_imap::Result<Session<F>> {
        let (factory, settings, refresh_token, tokens) = match self {
            Login::Password(connector) => return connector.connect().await,
            Login::OAuth {
                factory,
                settings,
                refresh_token,
                tokens,
            } => (factory, settings, refresh_token, tokens.as_deref()),
        };
        let connector = |token: Password| {
            let mut settings = settings.clone();
            settings.password = token;
            factory.connector(&settings)
        };
        let id = Some(settings.id);
        let token = oauth_token(tokens, id, refresh_token, false)
            .await
            .map_err(token_login_error)?;
        match connector(token).connect().await {
            Err(tagmail_imap::Error::Auth(text)) => {
                tracing::info!(
                    account = settings.id.0,
                    reason = %text,
                    "XOAUTH2 login refused, retrying with a refreshed access token"
                );
                let token = oauth_token(tokens, id, refresh_token, true)
                    .await
                    .map_err(token_login_error)?;
                connector(token).connect().await
            }
            other => other,
        }
    }
}

/// The databases and feed the engine works on.
#[derive(Clone)]
pub struct Stores {
    pub config: Arc<ConfigDb>,
    pub vault: Arc<Vault>,
    pub cache: Arc<CacheDb>,
    pub blobs: Arc<BlobStore>,
    pub feed: Arc<ChangeFeed>,
    /// Attachments of drafts, `<id>` files plus `tmp/` for uploads in
    /// progress; durable like `config.db`.
    pub uploads: PathBuf,
    /// Queued outgoing messages, `<id>.eml` plus `tmp/` for messages being
    /// built; durable like `config.db`.
    pub outbox: PathBuf,
}

/// What an IMAP login depends on: server, username and sealed password.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LoginKey {
    host: String,
    port: u16,
    tls: String,
    username: String,
    secret: Vec<u8>,
}

impl LoginKey {
    async fn load(config: &ConfigDb, id: AccountId) -> Result<Option<LoginKey>> {
        config
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT imap_host, imap_port, imap_tls, username, secret_ct \
                     FROM account WHERE id = ?1",
                    [id.0],
                    |r| {
                        Ok(LoginKey {
                            host: r.get(0)?,
                            port: r.get(1)?,
                            tls: r.get(2)?,
                            username: r.get(3)?,
                            secret: r.get(4)?,
                        })
                    },
                )
                .optional()?)
            })
            .await
            .map_err(Error::from)
    }
}

/// Reads an account and decrypts its password.
pub async fn load_account(stores: &Stores, id: AccountId) -> Result<AccountSettings> {
    let row = stores
        .config
        .read(move |c| {
            Ok(c.query_row(
                "SELECT imap_host, imap_port, imap_tls, username, secret_ct, secret_nonce, \
                 max_connections, auth_method FROM account WHERE id = ?1",
                [id.0],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, u16>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        Sealed {
                            ciphertext: r.get(4)?,
                            nonce: r.get(5)?,
                        },
                        r.get::<_, u8>(6)?,
                        r.get::<_, String>(7)?,
                    ))
                },
            )
            .optional()?)
        })
        .await?;
    let (host, port, tls, username, sealed, max_connections, auth_method) =
        row.ok_or(Error::NoAccount(id.0))?;
    let auth_method = AuthMethod::parse(&auth_method)
        .ok_or_else(|| Error::InvalidAccount(format!("auth_method {auth_method:?}")))?;
    let security = match tls.as_str() {
        "tls" => Security::Tls,
        "starttls" => Security::StartTls,
        other => return Err(Error::InvalidAccount(format!("imap_tls {other:?}"))),
    };
    let password = stores
        .vault
        .open(id, &sealed)
        .map_err(tagmail_store::Error::from)?;
    Ok(AccountSettings {
        id,
        host,
        port,
        security,
        username,
        password: Password::new(password.as_str()),
        auth_method,
        max_connections: usize::from(max_connections),
    })
}

type Status = Arc<Mutex<RuntimeStatus>>;

fn update(status: &Status, f: impl FnOnce(&mut RuntimeStatus)) {
    f(&mut status.lock().unwrap_or_else(PoisonError::into_inner));
}

/// The IMAP session type of a connector factory.
pub(crate) type Session<F> = <<F as ConnectorFactory>::Connector as Connector>::Session;

const NOT_SYNCING: &str = "the account is not syncing";

/// The connection caps of the running accounts.
#[derive(Debug)]
struct Budget {
    total: usize,
    caps: Mutex<HashMap<AccountId, usize>>,
}

impl Budget {
    /// Reserves `wanted` connections for `id`: at most what the other
    /// accounts left, at least one. Released when the guard drops.
    fn reserve(self: &Arc<Self>, id: AccountId, wanted: usize) -> Reserved {
        let mut caps = self.caps.lock().unwrap_or_else(PoisonError::into_inner);
        caps.remove(&id);
        let free = self.total.saturating_sub(caps.values().sum()).max(1);
        let cap = wanted.clamp(1, free);
        if cap < wanted {
            tracing::info!(
                account = id.0,
                wanted,
                cap,
                "connection cap clamped to the budget"
            );
        }
        caps.insert(id, cap);
        Reserved {
            budget: self.clone(),
            id,
            cap,
        }
    }
}

struct Reserved {
    budget: Arc<Budget>,
    id: AccountId,
    cap: usize,
}

impl Drop for Reserved {
    fn drop(&mut self) {
        self.budget
            .caps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// What `config.db` says about an account beyond its settings.
#[derive(Debug, Clone, Default)]
struct AccountFacts {
    email: Option<String>,
    probe: Option<ProbeState>,
}

impl AccountFacts {
    async fn load(config: &ConfigDb, id: AccountId) -> Result<AccountFacts> {
        let row = config
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT email, keyword_probe FROM account WHERE id = ?1",
                    [id.0],
                    |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<String>>(1)?,
                        ))
                    },
                )
                .optional()?)
            })
            .await?;
        let (email, probe) = row.ok_or(Error::NoAccount(id.0))?;
        Ok(AccountFacts {
            email: email.filter(|e| !e.is_empty()),
            probe: probe.as_deref().and_then(ProbeState::parse),
        })
    }

    /// The degraded codes that do not come from the server's capabilities.
    fn degraded(&self, labels_dropped: bool) -> Vec<String> {
        let mut out = Vec::new();
        if labels_dropped || self.probe == Some(ProbeState::Dropped) {
            out.push("labels_degraded".to_owned());
        }
        if self.email.is_none() {
            out.push("no_sender_address".to_owned());
        }
        out
    }
}

/// Known once the account task has read them.
type Facts = Arc<Mutex<Option<AccountFacts>>>;

struct Handle<S> {
    status: Status,
    facts: Facts,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    executor: JoinHandle<()>,
    jobs: Arc<Jobs<S>>,
}

pub(crate) struct Inner<F: ConnectorFactory> {
    pub(crate) config: EngineConfig,
    factory: Arc<F>,
    /// Access tokens of OAuth accounts; see [`Engine::with_tokens`].
    tokens: OnceLock<Arc<dyn AccessTokens>>,
    pub(crate) stores: Stores,
    accounts: Mutex<HashMap<AccountId, Handle<Session<F>>>>,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) smtp: Arc<dyn SmtpSender>,
    /// Wakes the compose runner.
    pub(crate) outbox_wake: Notify,
    runner: Mutex<Option<(watch::Sender<bool>, JoinHandle<()>)>>,
    /// Open ops of every account, projected over cache writes.
    pub(crate) overlays: Arc<Overlays>,
    /// Wakes an account's op executor.
    pub(crate) wakes: Mutex<HashMap<AccountId, Arc<Notify>>>,
    /// The last failure of each label job.
    pub(crate) job_errors: Mutex<HashMap<i64, String>>,
    budget: Arc<Budget>,
    pub(crate) bulk: Semaphore,
    /// Accounts whose server answered OK to a label but did not keep its
    /// keyword; cleared by the next label it keeps.
    labels_dropped: Mutex<HashSet<AccountId>>,
    /// The login each account last started with.
    logins: Mutex<HashMap<AccountId, LoginKey>>,
    /// Serializes stop, restart and remove of each account.
    pub(crate) lifecycle: Mutex<HashMap<AccountId, Arc<tokio::sync::Mutex<()>>>>,
    /// Accounts being removed; never started again.
    removing: Mutex<HashSet<AccountId>>,
    /// Blob writes of each account; its stop waits for them to finish.
    blob_writes: Mutex<HashMap<AccountId, Arc<Semaphore>>>,
    #[cfg(feature = "calendar")]
    pub(crate) calendar: crate::calendar::State,
    #[cfg(feature = "contacts")]
    pub(crate) contacts: crate::contacts::State,
    #[cfg(test)]
    pub(crate) loop_turns: std::sync::atomic::AtomicUsize,
}

impl<F: ConnectorFactory> Inner<F> {
    fn blob_writes(&self, id: AccountId) -> Arc<Semaphore> {
        self.blob_writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id)
            .or_insert_with(crate::ctx::blob_writes)
            .clone()
    }
}

/// The sync engine: implements [`AccountRegistry`] and [`WriteService`]
/// for the API.
pub struct Engine<F: ConnectorFactory = ImapConnectorFactory> {
    pub(crate) inner: Arc<Inner<F>>,
}

impl<F: ConnectorFactory> Clone for Engine<F> {
    fn clone(&self) -> Self {
        Engine {
            inner: self.inner.clone(),
        }
    }
}

impl<F: ConnectorFactory> Engine<F> {
    /// Must be called inside a tokio runtime, which runs the account tasks.
    pub fn new(stores: Stores, factory: F, config: EngineConfig) -> Engine<F> {
        Engine::with_smtp(stores, factory, config, Arc::new(LettreSender::default()))
    }

    /// Like [`Engine::new`], submitting mail through `smtp`. Starts the
    /// compose runner (drafts, outbox).
    pub fn with_smtp(
        stores: Stores,
        factory: F,
        config: EngineConfig,
        smtp: Arc<dyn SmtpSender>,
    ) -> Engine<F> {
        for dir in [
            stores.uploads.join(crate::compose::UPLOAD_TMP),
            stores.outbox.join(crate::compose::OUTBOX_TMP),
        ] {
            if let Err(e) = std::fs::create_dir_all(&dir) {
                tracing::error!(error = %e, dir = %dir.display(), "cannot create a data directory");
            }
        }
        let engine = Engine {
            inner: Arc::new(Inner {
                factory: Arc::new(factory),
                tokens: OnceLock::new(),
                stores,
                accounts: Mutex::new(HashMap::new()),
                runtime: tokio::runtime::Handle::current(),
                smtp,
                outbox_wake: Notify::new(),
                runner: Mutex::new(None),
                overlays: Arc::default(),
                wakes: Mutex::new(HashMap::new()),
                job_errors: Mutex::new(HashMap::new()),
                budget: Arc::new(Budget {
                    total: config.max_total_connections,
                    caps: Mutex::new(HashMap::new()),
                }),
                bulk: Semaphore::new(config.bulk_permits.max(1)),
                labels_dropped: Mutex::new(HashSet::new()),
                logins: Mutex::new(HashMap::new()),
                lifecycle: Mutex::new(HashMap::new()),
                removing: Mutex::new(HashSet::new()),
                blob_writes: Mutex::new(HashMap::new()),
                #[cfg(feature = "calendar")]
                calendar: crate::calendar::State::default(),
                #[cfg(feature = "contacts")]
                contacts: crate::contacts::State::default(),
                #[cfg(test)]
                loop_turns: std::sync::atomic::AtomicUsize::new(0),
                config,
            }),
        };
        let (stop, stopped) = watch::channel(false);
        let task = engine
            .inner
            .runtime
            .spawn(crate::outbox::run(engine.clone(), stopped));
        *engine
            .inner
            .runner
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((stop, task));
        engine
    }

    /// Logs OAuth accounts in with access tokens from `tokens`. Call it
    /// before starting accounts; a second call keeps the first provider.
    /// Without one, OAuth accounts fail to log in.
    #[must_use]
    pub fn with_tokens(self, tokens: Arc<dyn AccessTokens>) -> Engine<F> {
        if self.inner.tokens.set(tokens).is_err() {
            tracing::warn!("an access token provider is already set; keeping it");
        }
        self
    }

    /// The access token provider, if any.
    pub(crate) fn tokens(&self) -> Option<&dyn AccessTokens> {
        self.inner.tokens.get().map(|t| &**t)
    }

    /// Syncs every mailbox of the account soon, e.g. after a Sent copy.
    pub(crate) fn request_poll(&self, account: AccountId) {
        let accounts = self
            .inner
            .accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(h) = accounts.get(&account) {
            h.jobs.poll_now.store(true, Ordering::SeqCst);
            h.jobs.wake.notify_one();
        }
    }

    /// Restores the pending overlay, resumes the removal of `deleting`
    /// accounts, then starts every `active` account in `config.db`,
    /// staggered; returns how many.
    pub async fn start_all(&self) -> Result<usize> {
        self.restore_overlays().await?;
        let deleting: Vec<i64> = self
            .inner
            .stores
            .config
            .read(|c| {
                let mut stmt = c.prepare("SELECT id FROM account WHERE status = 'deleting'")?;
                let ids = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<tagmail_store::rusqlite::Result<_>>()?;
                Ok(ids)
            })
            .await?;
        for id in deleting {
            tracing::info!(account = id, "resuming the removal of an account");
            let engine = self.clone();
            self.inner.runtime.spawn(async move {
                if let Err(e) = engine.remove_account(AccountId(id)).await {
                    tracing::error!(account = id, error = %e, "cannot remove the account");
                }
            });
        }
        let ids: Vec<i64> = self
            .inner
            .stores
            .config
            .read(|c| {
                let mut stmt =
                    c.prepare("SELECT id FROM account WHERE status = 'active' ORDER BY id")?;
                let ids = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<tagmail_store::rusqlite::Result<_>>()?;
                Ok(ids)
            })
            .await?;
        let stagger = self.inner.config.start_stagger;
        for (n, &id) in ids.iter().enumerate() {
            let delay = if n == 0 {
                Duration::ZERO
            } else {
                stagger.saturating_mul(u32::try_from(n).unwrap_or(u32::MAX))
                    + stagger.mul_f64(random_fraction() * STAGGER_JITTER)
            };
            self.start_after(AccountId(id), delay);
        }
        Ok(ids.len())
    }

    /// Starts syncing an account unless it already runs.
    pub fn start(&self, id: AccountId) {
        self.start_after(id, Duration::ZERO);
    }

    fn start_after(&self, id: AccountId, delay: Duration) {
        if self
            .inner
            .removing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&id)
        {
            return;
        }
        let mut accounts = self
            .inner
            .accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if accounts.get(&id).is_some_and(|h| !h.task.is_finished()) {
            return;
        }
        let status = Status::default();
        let facts = Facts::default();
        let (stop, stopped) = watch::channel(false);
        let jobs = Arc::new(Jobs::new());
        let executor = self
            .inner
            .runtime
            .spawn(executor::run(self.clone(), id, stopped.clone()));
        let task = self.inner.runtime.spawn(run(
            self.inner.clone(),
            id,
            status.clone(),
            facts.clone(),
            stopped,
            jobs.clone(),
            delay,
        ));
        accounts.insert(
            id,
            Handle {
                status,
                facts,
                stop,
                task,
                executor,
                jobs,
            },
        );
        drop(accounts);
        self.mirror_registry(id);
    }

    /// Runs `job` on the account's worker connection between sync steps
    /// and returns its result. [`Error::Unavailable`] when the account is
    /// not syncing, is reconnecting or backing off, or its queue is full.
    ///
    /// The job owns the session while it runs: it may select any mailbox,
    /// and must leave the session usable unless it fails with a fatal
    /// error, after which the worker reconnects.
    pub(crate) async fn run_job<T, J>(
        &self,
        account: AccountId,
        priority: Priority,
        job: J,
    ) -> Result<T>
    where
        T: Send + 'static,
        J: for<'a> FnOnce(&'a mut Session<F>, &'a Ctx) -> JobFuture<'a, T> + Send + 'static,
    {
        let jobs = self
            .inner
            .accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&account)
            .filter(|h| !h.task.is_finished())
            .map(|h| h.jobs.clone());
        let jobs = jobs.ok_or_else(|| Error::Unavailable(NOT_SYNCING.to_owned()))?;
        let (erased, answer) = erase(job);
        if jobs.submit(priority, erased).is_err() {
            return Err(Error::Unavailable("too much queued IMAP work".to_owned()));
        }
        answer
            .await
            .unwrap_or_else(|_| Err(Error::Unavailable(NOT_SYNCING.to_owned())))
    }

    /// Records whether the account's server keeps labels, after an op
    /// batch dropped one or added some.
    pub(crate) fn record_label_health(
        &self,
        account: AccountId,
        dropped: Option<String>,
        kept: bool,
    ) {
        let mut accounts = self
            .inner
            .labels_dropped
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(label) = dropped {
            tracing::warn!(
                account = account.0,
                label,
                "the server did not keep a label"
            );
            accounts.insert(account);
        } else if kept {
            accounts.remove(&account);
        }
    }

    /// Stops all accounts and waits for their tasks.
    pub async fn shutdown(&self) {
        #[cfg(feature = "calendar")]
        self.inner.calendar.shutdown().await;
        #[cfg(feature = "contacts")]
        self.inner.contacts.shutdown().await;
        let runner = self
            .inner
            .runner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((stop, task)) = runner {
            stop.send_replace(true);
            if let Err(e) = task.await
                && e.is_panic()
            {
                tracing::error!("compose runner panicked");
            }
        }
        let handles: Vec<Handle<Session<F>>> = self
            .inner
            .accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .map(|(_, h)| h)
            .collect();
        for h in &handles {
            h.stop.send_replace(true);
        }
        for h in handles {
            join(h).await;
        }
        let writes: Vec<Arc<Semaphore>> = self
            .inner
            .blob_writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        for w in writes {
            crate::ctx::drain_blob_writes(&w).await;
        }
    }

    pub(crate) fn blob_writes(&self, id: AccountId) -> Arc<Semaphore> {
        self.inner.blob_writes(id)
    }

    #[cfg(test)]
    pub(crate) fn connection_caps(&self) -> Vec<(i64, usize)> {
        self.inner
            .budget
            .caps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(a, c)| (a.0, *c))
            .collect()
    }

    fn lifecycle(&self, id: AccountId) -> Arc<tokio::sync::Mutex<()>> {
        self.inner
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id)
            .or_default()
            .clone()
    }

    /// Stops the account's sync task and op executor and waits for both.
    /// Its pending ops stay queued.
    pub async fn stop_account(&self, id: AccountId) {
        let lock = self.lifecycle(id);
        let _serial = lock.lock().await;
        self.stop_unlocked(id).await;
    }

    async fn stop_unlocked(&self, id: AccountId) {
        let handle = self
            .inner
            .accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        if let Some(h) = handle {
            h.stop.send_replace(true);
            join(h).await;
        }
        crate::ctx::drain_blob_writes(&self.blob_writes(id)).await;
        self.inner
            .wakes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    }

    /// Stops the account and starts it again with its current settings if
    /// it is `active`; a changed server, username or password logs in at
    /// once, anything else waits for the authentication backoff.
    pub async fn restart_account(&self, id: AccountId) -> Result<()> {
        let lock = self.lifecycle(id);
        let _serial = lock.lock().await;
        self.stop_unlocked(id).await;
        let login = LoginKey::load(&self.inner.stores.config, id).await?;
        let started_with = self
            .inner
            .logins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .cloned();
        let login_changed = started_with.is_none() || started_with != login;
        let active = self
            .inner
            .stores
            .config
            .write(move |tx| {
                if login_changed {
                    tx.execute(
                        "UPDATE account SET auth_backoff_until = NULL WHERE id = ?1",
                        [id.0],
                    )?;
                }
                Ok(tx
                    .query_row("SELECT status FROM account WHERE id = ?1", [id.0], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()?
                    .is_some_and(|s| s == "active"))
            })
            .await?;
        if active {
            self.start(id);
        }
        Ok(())
    }

    /// Stops the account, deletes its cache rows in chunks with their
    /// blobs, then its config rows, and emits the change events: one bulk
    /// per mailbox, then the account's delete.
    pub async fn remove_account(&self, id: AccountId) -> Result<()> {
        let lock = self.lifecycle(id);
        let serial = lock.lock().await;
        let removed = self.remove_unlocked(id).await;
        #[cfg(feature = "calendar")]
        if removed.is_err() {
            self.inner.calendar.added(id);
        }
        #[cfg(feature = "contacts")]
        if removed.is_err() {
            self.inner.contacts.added(id);
        }
        if removed.is_ok() {
            let mut lifecycles = self
                .inner
                .lifecycle
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // Callers still waiting hold a clone and must keep serializing on it.
            if Arc::strong_count(&lock) == 2 {
                lifecycles.remove(&id);
            }
        }
        drop(serial);
        removed
    }

    async fn remove_unlocked(&self, id: AccountId) -> Result<()> {
        let exists = self
            .inner
            .stores
            .config
            .read(move |c| {
                Ok(
                    c.query_row("SELECT 1 FROM account WHERE id = ?1", [id.0], |_| Ok(()))
                        .optional()?
                        .is_some(),
                )
            })
            .await?;
        if !exists {
            return Ok(());
        }
        self.inner
            .removing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id);
        self.stop_unlocked(id).await;
        #[cfg(feature = "calendar")]
        self.inner.calendar.removing(id);
        #[cfg(feature = "contacts")]
        self.inner.contacts.removing(id);
        self.inner.overlays.remove_account(id);
        self.inner
            .labels_dropped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        let ctx = self.ctx(id);
        loop {
            let (purged, done) = ctx.write(|w| cache::purge_account(w, PURGE_CHUNK)).await?;
            sync::delete_blobs(&ctx, purged).await?;
            if done {
                break;
            }
        }
        self.inner
            .stores
            .cache
            .write(move |tx| {
                tagmail_store::calendar::purge_account(tx, id)?;
                tagmail_store::contacts::purge_account(tx, id)
            })
            .await?;
        let objects: Vec<String> = self
            .inner
            .stores
            .config
            .write(move |tx| {
                let mut stmt = tx.prepare(
                    "SELECT ics_file FROM cal_op WHERE ics_file IS NOT NULL \
                     AND (account_id = ?1 OR target_account_id = ?1) \
                     UNION SELECT conflict_ics_file FROM cal_op \
                     WHERE conflict_ics_file IS NOT NULL \
                     AND (account_id = ?1 OR target_account_id = ?1)",
                )?;
                let objects = stmt
                    .query_map([id.0], |r| r.get(0))?
                    .collect::<tagmail_store::rusqlite::Result<Vec<String>>>()?;
                drop(stmt);
                tx.execute("DELETE FROM op_seen WHERE account_id = ?1", [id.0])?;
                // A filter left empty means "all accounts", as before it was set.
                tx.execute(
                    "UPDATE push_subscription SET account_ids = \
                     (SELECT CASE WHEN count(*) = 0 THEN NULL ELSE json_group_array(value) END \
                      FROM json_each(account_ids) WHERE value != ?1) \
                     WHERE EXISTS (SELECT 1 FROM json_each(account_ids) WHERE value = ?1)",
                    [id.0],
                )?;
                tx.execute("DELETE FROM account WHERE id = ?1", [id.0])?;
                Ok(objects)
            })
            .await?;
        let dir = self.inner.stores.outbox.join(crate::compose::CAL_OP_DIR);
        for name in objects {
            let _ = std::fs::remove_file(dir.join(name));
        }
        ctx.write(move |w| {
            w.emit(Entity::Account, id.0, ChangeOp::Delete, None);
            Ok(())
        })
        .await?;
        self.inner
            .removing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        self.inner
            .blob_writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        self.inner
            .logins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        Ok(())
    }

    /// Re-reads the sender address and probe result of a running account.
    async fn refresh_facts(&self, id: AccountId) -> Result<()> {
        let known = AccountFacts::load(&self.inner.stores.config, id).await?;
        let accounts = self
            .inner
            .accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(h) = accounts.get(&id) {
            *h.facts.lock().unwrap_or_else(PoisonError::into_inner) = Some(known);
        }
        Ok(())
    }

    /// Logs in to IMAP (CAPABILITY, LIST) and SMTP with unsaved settings.
    async fn test_settings(&self, settings: NewAccount) -> AccountTestDto {
        let password = match settings.auth_method {
            AuthMethod::Password => Ok(Password::new(settings.password.expose())),
            AuthMethod::OauthGoogle => {
                oauth_token(self.tokens(), None, &settings.password, true).await
            }
        };
        let password = match password {
            Ok(password) => password,
            Err(e) => {
                let failed = step(Some(e.to_string()), 0);
                return AccountTestDto {
                    imap: failed.clone(),
                    smtp: failed,
                    capabilities: Vec::new(),
                    mailboxes: None,
                };
            }
        };
        let imap_settings = AccountSettings {
            id: AccountId(0),
            host: settings.imap_host.clone(),
            port: settings.imap_port,
            security: security(settings.imap_tls),
            username: settings.username.clone(),
            password: password.clone(),
            auth_method: settings.auth_method,
            max_connections: 1,
        };
        let connector = self.inner.factory.connector(&imap_settings);
        let started = Instant::now();
        let imap = tokio::time::timeout(TEST_TIMEOUT, async {
            let mut s = connector.connect().await?;
            let caps = capability_names(s.capabilities());
            let mailboxes = s.list().await?.len();
            let _ = s.logout().await;
            Ok::<_, tagmail_imap::Error>((caps, mailboxes))
        })
        .await;
        let imap_ms = elapsed_ms(started);
        let (imap, capabilities, mailboxes) = match imap {
            Ok(Ok((caps, n))) => (step(None, imap_ms), caps, u32::try_from(n).ok()),
            Ok(Err(e)) => (step(Some(test_message(&e)), imap_ms), Vec::new(), None),
            Err(_) => (step(Some(TIMED_OUT.to_owned()), imap_ms), Vec::new(), None),
        };
        let server = SmtpServer {
            host: settings.smtp_host,
            port: settings.smtp_port,
            security: security(settings.smtp_tls),
            username: settings.username,
            password,
            auth: SmtpAuth::from(settings.auth_method),
        };
        let started = Instant::now();
        let smtp = tokio::time::timeout(TEST_TIMEOUT, self.inner.smtp.check(server)).await;
        let smtp_ms = elapsed_ms(started);
        let smtp = match smtp {
            Ok(Ok(())) => step(None, smtp_ms),
            Ok(Err(e)) => step(Some(e.message), smtp_ms),
            Err(_) => step(Some(TIMED_OUT.to_owned()), smtp_ms),
        };
        AccountTestDto {
            imap,
            smtp,
            capabilities,
            mailboxes,
        }
    }
}

/// Each step of an account test gives up after this long.
const TEST_TIMEOUT: Duration = Duration::from_secs(15);

fn security(mode: TlsMode) -> Security {
    match mode {
        TlsMode::Tls => Security::Tls,
        TlsMode::Starttls => Security::StartTls,
    }
}

fn elapsed_ms(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn step(error: Option<String>, ms: u64) -> TestStepDto {
    TestStepDto {
        ok: error.is_none(),
        error,
        ms,
    }
}

async fn join<S>(h: Handle<S>) {
    if let Err(e) = h.task.await
        && e.is_panic()
    {
        tracing::error!("account task panicked");
    }
    if let Err(e) = h.executor.await
        && e.is_panic()
    {
        tracing::error!("op executor panicked");
    }
}

impl<F: ConnectorFactory> WriteService for Engine<F> {
    fn submit_op(&self, req: OpRequest) -> BoxFuture<WriteResult<Submitted>> {
        let engine = self.clone();
        Box::pin(async move { engine.queue_op(req).await })
    }

    fn ops(&self, status: Option<OpStatusDto>) -> BoxFuture<WriteResult<Vec<OpDto>>> {
        let engine = self.clone();
        Box::pin(async move {
            let mut ops = engine.list_ops(status).await?;
            #[cfg(feature = "calendar")]
            ops.extend(engine.cal_ops(status).await?);
            #[cfg(feature = "contacts")]
            ops.extend(engine.contact_ops(status).await?);
            ops.sort_by_key(|o| (o.seq, o.created_at));
            Ok(ops)
        })
    }

    fn op(&self, op_id: String) -> BoxFuture<WriteResult<OpDto>> {
        let engine = self.clone();
        Box::pin(async move {
            #[cfg(feature = "calendar")]
            if let Some(dto) = engine.cal_op_dto(op_id.clone()).await? {
                return Ok(dto);
            }
            #[cfg(feature = "contacts")]
            if let Some(dto) = engine.contact_op_dto(op_id.clone()).await? {
                return Ok(dto);
            }
            engine.op_dto(op_id).await
        })
    }

    fn retry_op(&self, op_id: String) -> BoxFuture<WriteResult<OpDto>> {
        let engine = self.clone();
        Box::pin(async move {
            #[cfg(feature = "calendar")]
            if let Some(dto) = engine.retry_cal_op(op_id.clone()).await? {
                return Ok(dto);
            }
            #[cfg(feature = "contacts")]
            if let Some(dto) = engine.retry_contact_op(op_id.clone()).await? {
                return Ok(dto);
            }
            engine.retry_failed_op(op_id).await
        })
    }

    fn discard_op(&self, op_id: String) -> BoxFuture<WriteResult<()>> {
        let engine = self.clone();
        Box::pin(async move {
            #[cfg(feature = "calendar")]
            if engine.discard_cal_op(op_id.clone()).await?.is_some() {
                return Ok(());
            }
            #[cfg(feature = "contacts")]
            if engine.discard_contact_op(op_id.clone()).await?.is_some() {
                return Ok(());
            }
            engine.discard_op_id(op_id).await
        })
    }

    fn create_label(&self, label: NewLabelDto) -> BoxFuture<WriteResult<LabelDto>> {
        let engine = self.clone();
        Box::pin(async move { engine.create_label(label).await })
    }

    fn update_label(
        &self,
        key: String,
        patch: LabelPatchDto,
    ) -> BoxFuture<WriteResult<LabelChangeDto>> {
        let engine = self.clone();
        Box::pin(async move { engine.update_label(key, patch).await })
    }

    fn delete_label(&self, key: String) -> BoxFuture<WriteResult<LabelChangeDto>> {
        let engine = self.clone();
        Box::pin(async move { engine.delete_label(key).await })
    }

    fn label_jobs(&self) -> BoxFuture<WriteResult<Vec<LabelJobDto>>> {
        let engine = self.clone();
        Box::pin(async move { engine.label_job_dtos().await })
    }

    fn delete_mailbox(
        &self,
        id: MailboxRowId,
        expected_messages: u32,
    ) -> BoxFuture<WriteResult<FolderJobDto>> {
        let engine = self.clone();
        Box::pin(async move {
            engine
                .request_folder_job(id, FolderJobKindDto::Delete, expected_messages, None)
                .await
        })
    }

    fn convert_mailbox(
        &self,
        id: MailboxRowId,
        label_name: String,
        expected_messages: u32,
    ) -> BoxFuture<WriteResult<FolderJobDto>> {
        let engine = self.clone();
        Box::pin(async move {
            engine
                .request_folder_job(
                    id,
                    FolderJobKindDto::Convert,
                    expected_messages,
                    Some(label_name),
                )
                .await
        })
    }

    fn folder_jobs(&self) -> BoxFuture<WriteResult<Vec<FolderJobDto>>> {
        let engine = self.clone();
        Box::pin(async move { engine.folder_job_dtos().await })
    }
}

impl<F: ConnectorFactory> AccountRegistry for Engine<F> {
    fn account_added(&self, id: AccountId) {
        #[cfg(feature = "calendar")]
        self.inner.calendar.added(id);
        #[cfg(feature = "contacts")]
        self.inner.contacts.added(id);
        self.start(id);
    }

    fn account_updated(&self, id: AccountId, restart: bool) {
        let engine = self.clone();
        self.inner.runtime.spawn(async move {
            let result = if restart {
                engine.restart_account(id).await
            } else {
                engine.refresh_facts(id).await
            };
            if let Err(e) = result {
                tracing::error!(account = id.0, error = %e, "cannot apply the account change");
            }
        });
    }

    fn request_sync(&self, id: AccountId) {
        self.request_poll(id);
    }

    fn account_removed(&self, id: AccountId) -> BoxFuture<()> {
        let engine = self.clone();
        Box::pin(async move {
            if let Err(e) = engine.remove_account(id).await {
                tracing::error!(account = id.0, error = %e, "cannot remove the account");
            }
        })
    }

    fn test_account(&self, settings: NewAccount) -> BoxFuture<AccountTestDto> {
        let engine = self.clone();
        Box::pin(async move { engine.test_settings(settings).await })
    }

    fn runtime_status(&self, id: AccountId) -> Option<RuntimeStatus> {
        let accounts = self
            .inner
            .accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let handle = accounts.get(&id)?;
        let mut status = handle
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let dropped = self
            .inner
            .labels_dropped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&id);
        if let Some(facts) = handle
            .facts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            status.degraded.extend(facts.degraded(dropped));
        }
        Some(status)
    }

    fn fetch_raw(
        &self,
        account: AccountId,
        message: MessageRowId,
    ) -> BoxFuture<Result<(), FetchRawError>> {
        let engine = self.clone();
        let (cap, cache_max) = (self.inner.config.raw_cap, self.inner.config.raw_cache_bytes);
        Box::pin(async move {
            let job = engine.run_job(account, Priority::Interactive, move |s, ctx| {
                Box::pin(raw::fetch_raw(s, ctx, message.0, cap, cache_max))
            });
            match job.await {
                Ok(answer) => answer,
                Err(e) => Err(FetchRawError::Unavailable(e.to_string())),
            }
        })
    }
}

/// A random number in [0, 1).
fn random_fraction() -> f64 {
    let r = RandomState::new().hash_one(Instant::now()) % 1000;
    r as f64 / 1000.0
}

/// `base` scaled by a random factor in [0.5, 1.5).
pub(crate) fn jitter(base: Duration) -> Duration {
    base.mul_f64(0.5 + random_fraction())
}

async fn run<F: ConnectorFactory>(
    inner: Arc<Inner<F>>,
    id: AccountId,
    status: Status,
    facts: Facts,
    stop: watch::Receiver<bool>,
    jobs: Arc<Jobs<Session<F>>>,
    delay: Duration,
) {
    run_account(inner, id, status, facts, stop, &jobs, delay).await;
    jobs.refuse_all(NOT_SYNCING).await;
}

/// Waits until `until` while refusing queued jobs with `why`; `false` when
/// stopped.
async fn wait_refusing<S>(
    until: Instant,
    stop: &mut watch::Receiver<bool>,
    jobs: &Jobs<S>,
    why: impl Fn() -> String,
) -> bool {
    loop {
        tokio::select! {
            () = tokio::time::sleep_until(until) => return true,
            _ = stop.wait_for(|s| *s) => return false,
            () = jobs.wake.notified() => {}
        }
        jobs.refuse_all(&why()).await;
    }
}

fn last_error(status: &Status, fallback: &str) -> String {
    status
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .last_error
        .clone()
        .unwrap_or_else(|| fallback.to_owned())
}

/// `account.auth_backoff_until`, so a restart does not log in again
/// before the backoff ends.
struct PersistedBackoff {
    config: Arc<ConfigDb>,
    id: AccountId,
    until: Option<i64>,
}

impl PersistedBackoff {
    async fn load(config: Arc<ConfigDb>, id: AccountId) -> Result<PersistedBackoff> {
        let until = config
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT auth_backoff_until FROM account WHERE id = ?1",
                    [id.0],
                    |r| r.get::<_, Option<i64>>(0),
                )
                .optional()?
                .flatten())
            })
            .await?;
        Ok(PersistedBackoff { config, id, until })
    }

    fn remaining(&self) -> Option<Duration> {
        let left = self.until? - executor::now_secs();
        (left > 0).then(|| Duration::from_secs(left.unsigned_abs()))
    }

    async fn write(&mut self, until: Option<i64>) {
        self.until = until;
        let id = self.id.0;
        let result = self
            .config
            .write(move |tx| {
                tx.execute(
                    "UPDATE account SET auth_backoff_until = ?2 WHERE id = ?1",
                    tagmail_store::rusqlite::params![id, until],
                )?;
                Ok(())
            })
            .await;
        if let Err(e) = result {
            tracing::warn!(account = id, error = %e, "cannot record the authentication backoff");
        }
    }

    async fn set(&mut self, wait: Duration) {
        let secs = i64::try_from(wait.as_secs()).unwrap_or(i64::MAX);
        self.write(Some(executor::now_secs().saturating_add(secs)))
            .await;
    }

    async fn clear(&mut self) {
        if self.until.is_some() {
            self.write(None).await;
        }
    }
}

async fn run_account<F: ConnectorFactory>(
    inner: Arc<Inner<F>>,
    id: AccountId,
    status: Status,
    facts: Facts,
    mut stop: watch::Receiver<bool>,
    jobs: &Jobs<Session<F>>,
    delay: Duration,
) {
    if !delay.is_zero()
        && !wait_refusing(Instant::now() + delay, &mut stop, jobs, || {
            "the account is starting".to_owned()
        })
        .await
    {
        return;
    }
    let config = &inner.stores.config;
    let loaded = async {
        if let Some(login) = LoginKey::load(config, id).await? {
            inner
                .logins
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(id, login);
        }
        let settings = load_account(&inner.stores, id).await?;
        let backoff = PersistedBackoff::load(config.clone(), id).await?;
        let known = AccountFacts::load(config, id).await?;
        Ok::<_, Error>((settings, backoff, known))
    };
    let (settings, mut backoff) = match loaded.await {
        Ok((settings, backoff, known)) => {
            *facts.lock().unwrap_or_else(PoisonError::into_inner) = Some(known);
            (settings, backoff)
        }
        Err(e) => {
            tracing::error!(account = id.0, error = %e, "cannot load account");
            update(&status, |s| s.last_error = Some(e.to_string()));
            return;
        }
    };
    if let Some(wait) = backoff.remaining() {
        update(&status, |s| {
            s.last_error = Some(format!(
                "authentication failed; retrying in {}s",
                wait.as_secs()
            ));
            s.problem = Some(AccountProblem::AuthFailed);
        });
        let why = || last_error(&status, "backing off");
        if !wait_refusing(Instant::now() + wait, &mut stop, jobs, why).await {
            return;
        }
    }
    let reserved = inner.budget.reserve(id, settings.max_connections);
    let pool = Pool::new(
        Login::new(&inner.factory, settings, inner.tokens.get().cloned()),
        PoolConfig {
            max_connections: reserved.cap,
            ..inner.config.pool.clone()
        },
    );
    let stores = &inner.stores;
    let failures = AtomicU32::new(0);
    let connected = AtomicBool::new(false);
    let ctx = Ctx::new(
        stores.cache.clone(),
        stores.blobs.clone(),
        stores.feed.clone(),
        id,
    )
    .with_overlays(inner.overlays.clone())
    .with_blob_writes(inner.blob_writes(id))
    .with_config(stores.config.clone());
    #[cfg(feature = "calendar")]
    let ctx = ctx.with_invites(inner.calendar.invite_hook());
    let account = AccountRun {
        id,
        config: &inner.config,
        config_db: config,
        facts: &facts,
        pool: &pool,
        ctx: &ctx,
        status: &status,
        jobs,
        bulk: &inner.bulk,
        failures: &failures,
        connected: &connected,
        #[cfg(test)]
        turns: &inner.loop_turns,
    };
    let mut retry = inner.config.retry_min;
    let mut probed = false;
    loop {
        let result = tokio::select! {
            r = account_loop(&account, &mut retry, &mut backoff, &mut probed) => r,
            _ = stop.wait_for(|s| *s) => return,
        };
        let wait = match result {
            Ok(()) => continue,
            Err(Error::Imap(tagmail_imap::Error::AuthBackoff { retry_in })) => {
                let reason = pool.auth_backoff().and_then(|(_, text)| text);
                update(&status, |s| {
                    s.last_error = Some(format!(
                        "authentication failed ({}); retrying in {}s",
                        reason.as_deref().unwrap_or_default(),
                        retry_in.as_secs()
                    ));
                    s.problem = Some(AccountProblem::AuthFailed);
                    s.problem_reason = reason;
                });
                backoff.set(retry_in).await;
                retry_in
            }
            Err(e) => {
                tracing::warn!(account = id.0, error = %e, "sync failed, reconnecting");
                let in_a_row = if connected.swap(false, Ordering::SeqCst) {
                    failures.fetch_add(1, Ordering::SeqCst) + 1
                } else {
                    failures.load(Ordering::SeqCst)
                };
                update(&status, |s| {
                    s.last_error = Some(e.to_string());
                    if let Error::Imap(tagmail_imap::Error::Auth(text)) = &e {
                        s.problem = Some(AccountProblem::AuthFailed);
                        s.problem_reason = Some(text.clone());
                    } else if in_a_row >= SYNC_FAILING_AFTER
                        && s.problem != Some(AccountProblem::AuthFailed)
                    {
                        s.problem = Some(AccountProblem::SyncFailing);
                        s.problem_reason = Some(e.to_string());
                    }
                });
                let wait = jitter(retry);
                retry = (retry * 2).min(inner.config.retry_max);
                wait
            }
        };
        let why = || last_error(&status, "reconnecting");
        if !wait_refusing(Instant::now() + wait, &mut stop, jobs, why).await {
            return;
        }
    }
}

/// Serves the queued jobs; fails when one left the session unusable.
async fn serve_jobs<C: Connector>(
    worker: &mut Pooled<C>,
    ctx: &Ctx,
    jobs: &Jobs<C::Session>,
) -> Result<()> {
    jobs.pending.store(false, Ordering::SeqCst);
    while let Some(job) = jobs.pop() {
        job(Ok((&mut **worker, ctx))).await;
        if !worker.is_usable() {
            return Err(Error::Imap(tagmail_imap::Error::Closed { bye: None }));
        }
    }
    Ok(())
}

fn capability_names(caps: &Capabilities) -> Vec<String> {
    let checks: [(&str, bool); 8] = [
        ("CONDSTORE", caps.condstore()),
        ("QRESYNC", caps.qresync()),
        ("IDLE", caps.idle()),
        ("MOVE", caps.r#move()),
        ("UIDPLUS", caps.uidplus()),
        ("SPECIAL-USE", caps.special_use()),
        ("OBJECTID", caps.objectid()),
        ("X-GM-EXT-1", caps.gmail()),
    ];
    checks
        .into_iter()
        .filter(|(_, has)| *has)
        .map(|(n, _)| n.to_owned())
        .collect()
}

fn degraded(caps: &Capabilities, rows: &[MailboxRow]) -> Vec<String> {
    let mut out = Vec::new();
    if !caps.condstore() {
        out.push("no_condstore".to_owned());
    } else if !caps.qresync() {
        out.push("no_qresync".to_owned());
    }
    if !caps.idle() {
        out.push("no_idle".to_owned());
    }
    for r in rows.iter().filter(|r| r.state == SyncState::Live) {
        if r.nomodseq && caps.condstore() {
            out.push(format!("no_modseq:{}", r.name));
        }
        if !r.keyword_capable {
            out.push(format!("no_keywords:{}", r.name));
        }
    }
    out
}

/// Aborts the task when dropped.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// IDLEs on INBOX on its own connection and flags INBOX dirty on changes.
async fn idle_loop<C: Connector>(
    pool: Pool<C>,
    dirty: Arc<AtomicBool>,
    wake: Arc<Notify>,
    retry_min: Duration,
    retry_max: Duration,
) {
    let mut retry = retry_min;
    loop {
        let result: Result<()> = async {
            let mut s = pool.acquire().await?;
            let read_only = SelectOptions {
                read_only: true,
                qresync: None,
            };
            s.select("INBOX", read_only).await?;
            retry = retry_min;
            let never = Notify::new();
            loop {
                let r = s.idle(&never).await?;
                if r.stop == IdleStop::Changed {
                    dirty.store(true, Ordering::SeqCst);
                    wake.notify_one();
                }
            }
        }
        .await;
        if let Err(e) = result {
            tracing::warn!(error = %e, "INBOX IDLE failed, reconnecting");
        }
        tokio::time::sleep(jitter(retry)).await;
        retry = (retry * 2).min(retry_max);
    }
}

async fn sync_one<C: Connector>(
    worker: &mut Pooled<C>,
    ctx: &Ctx,
    row: &MailboxRow,
    dirty: &Arc<AtomicBool>,
    pending: &Arc<AtomicBool>,
) -> Result<Progress> {
    let flag = dirty.clone();
    let pending = pending.clone();
    let inbox = row.is_inbox();
    let interrupt =
        move || !inbox && (flag.load(Ordering::SeqCst) || pending.load(Ordering::SeqCst));
    sync::sync_mailbox(&mut **worker, ctx, row, &interrupt).await
}

/// Consecutive failed attempts after which an account reports
/// `sync_failing`: enough to skip a single dropped connection, few enough
/// to show up within minutes at the 60 s retry cap.
pub const SYNC_FAILING_AFTER: u32 = 3;

/// What an account's worker loop works with.
struct AccountRun<'a, C: Connector> {
    id: AccountId,
    config: &'a EngineConfig,
    config_db: &'a ConfigDb,
    facts: &'a Facts,
    pool: &'a Pool<C>,
    ctx: &'a Ctx,
    status: &'a Status,
    jobs: &'a Jobs<C::Session>,
    bulk: &'a Semaphore,
    /// Attempts that failed after connecting, since the last completed
    /// sync pass.
    failures: &'a AtomicU32,
    /// The current attempt got a connection; failures before that (host
    /// unreachable, token provider down) are no sync problem.
    connected: &'a AtomicBool,
    #[cfg(test)]
    turns: &'a std::sync::atomic::AtomicUsize,
}

fn probe_state(facts: &Facts) -> Option<ProbeState> {
    facts
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|f| f.probe)
}

async fn record_probe<C: Connector>(run: &AccountRun<'_, C>, state: ProbeState) -> Result<()> {
    let id = run.id.0;
    run.config_db
        .write(move |tx| {
            tx.execute(
                "UPDATE account SET keyword_probe = ?2, keyword_probe_at = ?3 WHERE id = ?1",
                tagmail_store::rusqlite::params![id, state.as_str(), executor::now_secs()],
            )?;
            Ok(())
        })
        .await?;
    tracing::info!(account = id, result = state.as_str(), "keyword probe");
    if let Some(f) = run
        .facts
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        f.probe = Some(state);
    }
    Ok(())
}

/// A bulk permit, or `None` when INBOX, a job or the poll timer needs the
/// worker first.
async fn bulk_permit<'s, S>(
    bulk: &'s Semaphore,
    wake: &Notify,
    jobs: &Jobs<S>,
    next_poll: Instant,
) -> Option<SemaphorePermit<'s>> {
    tokio::select! {
        permit = bulk.acquire() => permit.ok(),
        () = wake.notified() => None,
        () = jobs.wake.notified() => None,
        () = tokio::time::sleep_until(next_poll) => None,
    }
}

/// Runs until an error: initial sync, then INBOX on IDLE wake-ups, polls
/// every `poll_interval`, and the text pass when there is nothing else.
/// Initial-sync windows of other mailboxes and text batches each hold a
/// bulk permit.
async fn account_loop<C: Connector>(
    run: &AccountRun<'_, C>,
    retry: &mut Duration,
    backoff: &mut PersistedBackoff,
    probed: &mut bool,
) -> Result<()> {
    let AccountRun {
        config,
        pool,
        ctx,
        status,
        jobs,
        bulk,
        ..
    } = *run;
    let mut worker = pool.acquire().await?;
    run.connected.store(true, Ordering::SeqCst);
    backoff.clear().await;
    update(status, |s| {
        if s.problem == Some(AccountProblem::AuthFailed) {
            s.problem = None;
            s.problem_reason = None;
        }
    });
    if !*probed && ProbeState::needed(probe_state(run.facts)) {
        *probed = true;
        let (after, state) = probe::run(pool, worker).await?;
        worker = after;
        if let Some(state) = state {
            record_probe(run, state).await?;
        }
    }
    let caps = worker.capabilities().clone();
    update(status, |s| s.capabilities = capability_names(&caps));
    let dirty = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(Notify::new());
    let idle_inline = caps.idle() && pool.max_connections() == 1;
    let _idle = (caps.idle() && pool.max_connections() >= 2).then(|| {
        AbortOnDrop(tokio::spawn(idle_loop(
            pool.clone(),
            dirty.clone(),
            wake.clone(),
            config.retry_min,
            config.retry_max,
        )))
    });

    let mut rows = sync::list(&mut *worker, ctx).await?;
    *retry = config.retry_min;
    let mut next_poll = Instant::now() + config.poll_interval;
    let mut text_skip = BTreeSet::new();
    let mut settled = false;
    loop {
        #[cfg(test)]
        run.turns.fetch_add(1, Ordering::SeqCst);
        serve_jobs(&mut worker, ctx, jobs).await?;
        if jobs.poll_now.swap(false, Ordering::SeqCst) {
            next_poll = Instant::now();
        }
        let inbox_live = rows
            .iter()
            .find(|r| r.is_inbox() && r.state == SyncState::Live)
            .cloned();
        if let Some(inbox) = inbox_live
            && dirty.swap(false, Ordering::SeqCst)
        {
            sync_one(&mut worker, ctx, &inbox, &dirty, &jobs.pending).await?;
            rows = sync::ordered(ctx).await?;
            continue;
        }
        if Instant::now() >= next_poll {
            rows = sync::list(&mut *worker, ctx).await?;
            let live: Vec<MailboxRow> = rows
                .iter()
                .filter(|r| r.state == SyncState::Live)
                .cloned()
                .collect();
            for row in &live {
                sync_one(&mut worker, ctx, row, &dirty, &jobs.pending).await?;
            }
            if live.len() == rows.len() {
                sync::purge(ctx).await?;
            }
            rows = sync::ordered(ctx).await?;
            next_poll = Instant::now() + config.poll_interval;
            text_skip.clear();
            continue;
        }
        if let Some(row) = rows.iter().find(|r| r.state != SyncState::Live).cloned() {
            settled = false;
            let Some(_permit) = bulk_permit(bulk, &wake, jobs, next_poll).await else {
                continue;
            };
            sync_one(&mut worker, ctx, &row, &dirty, &jobs.pending).await?;
            rows = sync::ordered(ctx).await?;
            continue;
        }
        if sync::text_pending(ctx, &text_skip).await? {
            let Some(_permit) = bulk_permit(bulk, &wake, jobs, next_poll).await else {
                continue;
            };
            if sync::text_pass(&mut *worker, ctx, config.text_batch, &mut text_skip).await? > 0 {
                continue;
            }
        }
        if !settled {
            settled = true;
            ctx.cache.shrink_memory().await?;
        }
        run.failures.store(0, Ordering::SeqCst);
        update(status, |s| {
            s.last_error = None;
            if s.problem == Some(AccountProblem::SyncFailing) {
                s.problem = None;
                s.problem_reason = None;
            }
            s.degraded = degraded(&caps, &rows);
        });

        if idle_inline {
            worker
                .select(
                    "INBOX",
                    SelectOptions {
                        read_only: true,
                        qresync: None,
                    },
                )
                .await?;
            let deadline = Arc::new(Notify::new());
            let timer = {
                let deadline = deadline.clone();
                let open = jobs.wake.clone();
                AbortOnDrop(tokio::spawn(async move {
                    tokio::select! {
                        () = tokio::time::sleep_until(next_poll) => {}
                        () = open.notified() => {}
                    }
                    deadline.notify_one();
                }))
            };
            let r = worker.idle(&deadline).await?;
            drop(timer);
            worker.take_events();
            if r.stop == IdleStop::Changed {
                dirty.store(true, Ordering::SeqCst);
            }
        } else {
            tokio::select! {
                () = wake.notified() => {}
                () = jobs.wake.notified() => {}
                () = tokio::time::sleep_until(next_poll) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;

    use tagmail_imap::Flag;
    use tagmail_store::MasterKey;
    use tempfile::TempDir;

    use super::*;
    use crate::fake::{FakeConnector, FakeMsg, FakeSession, Shared, lock, server};
    use crate::testutil::{TestCache, open};

    const CAPS: &[&str] = &["IMAP4rev1", "ENABLE", "IDLE", "CONDSTORE", "QRESYNC"];
    const RAW_CAP: u64 = 4096;

    struct Fixture {
        engine: Engine<FakeConnector>,
        cache: TestCache,
        _dir: TempDir,
    }

    async fn fixture(srv: &Shared, max_connections: u8, poll: Duration) -> Fixture {
        let dir = TempDir::new().unwrap();
        let config = Arc::new(ConfigDb::open(&dir.path().join("config.db")).unwrap());
        let (vault, _) = Vault::create(&MasterKey::generate()).unwrap();
        let sealed = vault.seal(AccountId(1), "secret").unwrap();
        config
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO account (id, name, imap_host, imap_port, imap_tls, smtp_host, \
                     smtp_port, smtp_tls, username, secret_ct, secret_nonce, max_connections) \
                     VALUES (1, 'a', 'imap', 993, 'tls', 'smtp', 465, 'tls', 'u', ?1, ?2, ?3)",
                    tagmail_store::rusqlite::params![
                        sealed.ciphertext,
                        sealed.nonce,
                        max_connections
                    ],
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
        let config = EngineConfig {
            poll_interval: poll,
            retry_min: Duration::from_millis(50),
            retry_max: Duration::from_millis(200),
            pool: PoolConfig {
                auth_backoff_base: Duration::from_secs(60),
                ..PoolConfig::default()
            },
            raw_cap: RAW_CAP,
            ..EngineConfig::default()
        };
        Fixture {
            engine: Engine::new(stores, FakeConnector(srv.clone()), config),
            cache,
            _dir: dir,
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

    async fn has(t: &TestCache, msgid: &'static str) -> bool {
        let rows = t
            .query(
                "SELECT m.msgid_hdr FROM message m JOIN location l ON l.message_id = m.id",
                |r| r.get::<_, String>(0),
            )
            .await;
        rows.iter().any(|m| m == msgid)
    }

    async fn all_live(t: &TestCache) -> bool {
        let states = t
            .query("SELECT sync_state FROM mailbox", |r| r.get::<_, String>(0))
            .await;
        !states.is_empty() && states.iter().all(|s| s == "live")
    }

    #[tokio::test]
    async fn new_account_syncs_and_follows_idle() {
        for max_connections in [2, 1] {
            let srv = server(CAPS);
            lock(&srv).append(
                "INBOX",
                FakeMsg::new("a1@x", "Hi", "ann@x", "me@x", 1_790_000_000),
            );
            let f = fixture(&srv, max_connections, Duration::from_secs(3600)).await;
            f.engine.account_added(AccountId(1));
            eventually("initial sync", || all_live(&f.cache)).await;
            assert!(has(&f.cache, "a1@x").await);

            let status = f.engine.runtime_status(AccountId(1)).unwrap();
            assert!(
                status.capabilities.contains(&"QRESYNC".to_owned()),
                "{status:?}"
            );
            assert_eq!(f.engine.runtime_status(AccountId(2)), None);

            lock(&srv).append(
                "INBOX",
                FakeMsg::new("n1@x", "New", "bob@x", "me@x", 1_790_000_100),
            );
            eventually("IDLE delivery", || has(&f.cache, "n1@x")).await;

            lock(&srv).set_flags("INBOX", 1, &[Flag::Flagged]);
            eventually("flag change", || async {
                f.cache
                    .query(
                        "SELECT starred FROM thread WHERE subject_norm = 'hi'",
                        |r| r.get::<_, bool>(0),
                    )
                    .await
                    == [true]
            })
            .await;
            let probe_reconnect = usize::from(max_connections == 1);
            assert!(
                lock(&srv).logins <= usize::from(max_connections) + probe_reconnect,
                "connections reused"
            );
            f.engine.shutdown().await;
        }
    }

    #[tokio::test]
    async fn other_mailboxes_follow_polls() {
        let srv = server(CAPS);
        let f = fixture(&srv, 2, Duration::from_millis(200)).await;
        f.engine.start_all().await.unwrap();
        eventually("initial sync", || all_live(&f.cache)).await;
        let uid = lock(&srv).append(
            "Archive",
            FakeMsg::new("p1@x", "Old", "cat@x", "me@x", 1_790_000_200),
        );
        eventually("poll delivery", || has(&f.cache, "p1@x")).await;
        lock(&srv).move_msg("Archive", uid, "Sent");
        eventually("move", || async {
            f.cache
                .query(
                    "SELECT mb.name FROM location l JOIN mailbox mb ON mb.id = l.mailbox_id",
                    |r| r.get::<_, String>(0),
                )
                .await
                == ["Sent"]
        })
        .await;
        f.engine.shutdown().await;
    }

    #[tokio::test]
    async fn auth_failure_backs_off_and_shows_in_status() {
        let srv = server(CAPS);
        lock(&srv).reject_login = true;
        let f = fixture(&srv, 2, Duration::from_secs(3600)).await;
        assert_eq!(f.engine.start_all().await.unwrap(), 1);
        eventually("backoff status", || async {
            f.engine
                .runtime_status(AccountId(1))
                .and_then(|s| s.last_error)
                .is_some_and(|e| e.contains("authentication failed") && e.contains("retrying"))
        })
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(lock(&srv).logins, 1, "no login retries during the backoff");
        f.engine.shutdown().await;
    }

    #[tokio::test]
    async fn jobs_run_on_the_worker_connection() {
        let srv = server(CAPS);
        lock(&srv).add_mailbox("Drafts", Some(tagmail_core::SpecialUse::Drafts), 400);
        let f = fixture(&srv, 1, Duration::from_secs(3600)).await;
        fn job<'a>(s: &'a mut FakeSession, _: &'a Ctx) -> JobFuture<'a, u32> {
            Box::pin(async move {
                let raw = b"Message-ID: <d1@x>\r\nSubject: Draft\r\n\r\nHi";
                let uid = s.append("Drafts", &[Flag::Draft], raw).await?.uid.unwrap();
                Ok(uid.0)
            })
        }
        let refused = f.engine.run_job(AccountId(1), Priority::Write, job).await;
        assert!(
            matches!(&refused, Err(Error::Unavailable(why)) if why == NOT_SYNCING),
            "{refused:?}"
        );

        f.engine.start_all().await.unwrap();
        eventually("initial sync", || all_live(&f.cache)).await;
        let uid = tokio::time::timeout(
            Duration::from_secs(10),
            f.engine.run_job(AccountId(1), Priority::Write, job),
        )
        .await
        .expect("served while the worker IDLEs")
        .unwrap();
        assert_eq!(lock(&srv).mailbox("Drafts").msgs[&uid].id, "d1@x");

        let expunged = f
            .engine
            .run_job(AccountId(1), Priority::Write, move |s, _| {
                Box::pin(async move {
                    s.select("Drafts", SelectOptions::default()).await?;
                    let found = s
                        .uid_search(tagmail_imap::SearchCriteria::Header {
                            name: "Message-ID".into(),
                            value: "<d1@x>".into(),
                        })
                        .await?;
                    s.expunge_uids(&found).await?;
                    Ok(found.len())
                })
            })
            .await
            .unwrap();
        assert_eq!(expunged, 1);
        assert!(lock(&srv).mailbox("Drafts").msgs.is_empty());
        f.engine.shutdown().await;
    }

    async fn message_id(t: &TestCache, msgid: &'static str) -> i64 {
        t.query("SELECT id, msgid_hdr FROM message", |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .await
        .into_iter()
        .find(|(_, m)| m == msgid)
        .unwrap()
        .0
    }

    #[tokio::test]
    async fn opening_a_message_fetches_its_raw_body() {
        for max_connections in [2, 1] {
            let srv = server(CAPS);
            lock(&srv).append(
                "INBOX",
                FakeMsg::new("o1@x", "Open me", "ann@x", "me@x", 1_790_000_000),
            );
            let mut big = FakeMsg::new("big@x", "Big", "ann@x", "me@x", 1_790_000_001);
            big.body = "x".repeat(RAW_CAP as usize);
            lock(&srv).append("Archive", big);
            let f = fixture(&srv, max_connections, Duration::from_secs(3600)).await;

            assert_eq!(
                f.engine.fetch_raw(AccountId(1), MessageRowId(1)).await,
                Err(FetchRawError::Unavailable(
                    "the account is not syncing".to_owned()
                ))
            );
            f.engine.start_all().await.unwrap();
            eventually("initial sync", || all_live(&f.cache)).await;

            let id = message_id(&f.cache, "o1@x").await;
            let answer = tokio::time::timeout(
                Duration::from_secs(10),
                f.engine.fetch_raw(AccountId(1), MessageRowId(id)),
            )
            .await
            .expect("served while the worker waits or IDLEs");
            assert_eq!(answer, Ok(()));
            let email_id = f
                .cache
                .query("SELECT id, email_id FROM message", |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })
                .await
                .into_iter()
                .find(|(m, _)| *m == id)
                .unwrap()
                .1;
            let key = tagmail_store::BlobKey::for_message(
                AccountId(1),
                &tagmail_core::EmailId::parse(&email_id).unwrap(),
            );
            let mut raw = String::new();
            std::io::Read::read_to_string(
                &mut f.cache.ctx.blobs.open_raw(&key).unwrap().unwrap(),
                &mut raw,
            )
            .unwrap();
            assert!(raw.contains("Subject: Open me\r\n"), "{raw}");
            assert!(raw.ends_with("Body of o1@x"), "{raw}");

            let big = message_id(&f.cache, "big@x").await;
            assert_eq!(
                f.engine.fetch_raw(AccountId(1), MessageRowId(big)).await,
                Err(FetchRawError::TooLarge)
            );
            assert_eq!(
                f.engine.fetch_raw(AccountId(1), MessageRowId(9999)).await,
                Err(FetchRawError::NotFound)
            );
            f.engine.shutdown().await;
        }
    }
}
