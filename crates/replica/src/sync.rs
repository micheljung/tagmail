//! Keeps the replica in step with the server: version gate, bootstrap,
//! SSE-driven pulls with a polling fallback, window sweep and raw prefetch.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tagmail_api_core::ChangeFeed;
use tagmail_api_core::dto::{ApiVersion, ChangeDto};
use tagmail_api_core::replica_dto::DEFAULT_WINDOW_DAYS;
use tagmail_api_core::sqlite_store::SqliteStore;
use tagmail_core::{CacheEpoch, ChangeCursor};
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast, watch};

use crate::bootstrap;
use crate::client::{ClientError, ServerClient};
use crate::db::{self, Expected, Layout, Opened};
use crate::durable::{Binding, Durable};
use crate::error::{Error, Result};
use crate::events::{self, Doorbell};
use crate::import::Arrival;
use crate::pull;
use crate::version::{self, Compat};
use crate::window;

pub const POLL_INTERVAL: Duration = Duration::from_secs(60);
/// The server's `Retry-After` for a busy snapshot slot.
pub const BUSY_RETRY: Duration = Duration::from_secs(30);
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const CLOSE_WAIT: Duration = Duration::from_secs(5);
const CLOSE_POLL: Duration = Duration::from_millis(20);
const EVENT_BUFFER: usize = 64;
/// Why queued calendar writes fail once the server drops calendars.
pub const CALENDAR_DISABLED: &str = "Calendar disabled on the server";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub window_days: u32,
    pub raw_cap_bytes: u64,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            window_days: DEFAULT_WINDOW_DAYS,
            raw_cap_bytes: window::DEFAULT_RAW_CAP_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Bootstrapping {
        records: u64,
    },
    Live,
    Offline,
    UpdateRequired {
        server: ApiVersion,
        min_client: ApiVersion,
    },
    Unpaired,
}

#[derive(Debug, Clone)]
pub enum ReplicaEvent {
    /// Unread INBOX mail first seen by a pull.
    NewMail(Vec<Arrival>),
    /// Server `op`/`outbox`/`cal_op`/`reminder` changes for the durable
    /// intents, the outbox and notifications.
    Writes(Vec<ChangeDto>),
    /// A bootstrap replaced the replica.
    Replaced,
}

pub struct Replica {
    layout: Layout,
    client: ServerClient,
    durable: Durable,
    flush_lock: AsyncMutex<()>,
    send_lock: AsyncMutex<()>,
    flush_wanted: Notify,
    settings: Mutex<Settings>,
    store: RwLock<Option<Arc<SqliteStore>>>,
    cursor: Mutex<Option<ChangeCursor>>,
    /// Whether the installed replica holds calendar records, from its meta.
    calendar: AtomicBool,
    /// The effective include set of the last version probe.
    calendar_wanted: AtomicBool,
    /// The server's release, from the last version probe.
    server_version: Mutex<Option<String>>,
    feed: Arc<ChangeFeed>,
    phase: watch::Sender<Phase>,
    events: broadcast::Sender<ReplicaEvent>,
    sync_lock: AsyncMutex<()>,
    last_sweep: Mutex<Option<Instant>>,
    prefetching: Arc<AtomicBool>,
}

impl Replica {
    /// Opens the existing replica, if usable. Blocking file work.
    pub async fn open(
        layout: Layout,
        client: ServerClient,
        settings: Settings,
    ) -> Result<Arc<Replica>> {
        std::fs::create_dir_all(layout.root())?;
        let durable = Durable::open(&layout.durable())?;
        layout.sweep();
        if durable.bind_server(client.server())? == Binding::Changed {
            tracing::warn!(server = %client.server(), "paired with another server; earlier unsent changes stay local");
        }
        let (store, cursor, calendar) = match db::open(&layout, Expected::current(), None)? {
            Opened::Ready(dbs) => {
                let (store, meta) = dbs.into_store().await?;
                (Some(Arc::new(store)), Some(meta.cursor), meta.calendar)
            }
            Opened::NeedsBootstrap(why) => {
                tracing::info!(?why, "replica needs a bootstrap");
                (None, None, false)
            }
        };
        let head = match &store {
            Some(store) => store.cache().head().await?,
            None => ChangeCursor {
                epoch: CacheEpoch(0),
                seq: 0,
            },
        };
        let feed = Arc::new(ChangeFeed::new(head));
        if let Some(store) = &store {
            store.set_feed(Arc::clone(&feed));
        }
        Ok(Arc::new(Replica {
            layout,
            client,
            durable,
            flush_lock: AsyncMutex::new(()),
            send_lock: AsyncMutex::new(()),
            flush_wanted: Notify::new(),
            settings: Mutex::new(settings),
            store: RwLock::new(store),
            cursor: Mutex::new(cursor),
            calendar: AtomicBool::new(calendar),
            calendar_wanted: AtomicBool::new(calendar),
            server_version: Mutex::new(None),
            feed,
            phase: watch::channel(Phase::Starting).0,
            events: broadcast::channel(EVENT_BUFFER).0,
            sync_lock: AsyncMutex::new(()),
            last_sweep: Mutex::new(None),
            prefetching: Arc::new(AtomicBool::new(false)),
        }))
    }

    /// The current local store; `None` until the first bootstrap finished.
    pub fn store(&self) -> Option<Arc<SqliteStore>> {
        self.store.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Local change feed; its epoch changes when a bootstrap replaces the
    /// replica, which ends the SPA's event sessions with `reset`.
    pub fn feed(&self) -> &Arc<ChangeFeed> {
        &self.feed
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn client(&self) -> &ServerClient {
        &self.client
    }

    /// Intents, drafts and the outbox; never discarded.
    pub fn durable(&self) -> &Durable {
        &self.durable
    }

    pub(crate) fn flush_lock(&self) -> &AsyncMutex<()> {
        &self.flush_lock
    }

    /// Held while a send is posted and while one is cancelled or retried,
    /// so a cancelled item is never posted.
    pub(crate) fn send_lock(&self) -> &AsyncMutex<()> {
        &self.send_lock
    }

    /// Asks the running sync loop to flush queued writes now.
    pub(crate) fn kick_flush(&self) {
        self.flush_wanted.notify_one();
    }

    pub fn phase(&self) -> watch::Receiver<Phase> {
        self.phase.subscribe()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ReplicaEvent> {
        self.events.subscribe()
    }

    pub fn settings(&self) -> Settings {
        *self.settings.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A smaller window is swept on the next pull.
    pub fn set_settings(&self, settings: Settings) {
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = settings;
        *self.last_sweep.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn server_cursor(&self) -> Option<ChangeCursor> {
        *self.cursor.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the replica holds calendar records and pulls their changes.
    pub fn calendar(&self) -> bool {
        self.calendar.load(Ordering::Acquire)
    }

    /// The server's release as of the last version probe.
    pub fn server_version(&self) -> Option<String> {
        self.server_version
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_phase(&self, phase: Phase) {
        self.phase.send_if_modified(|p| {
            let changed = *p != phase;
            *p = phase;
            changed
        });
    }

    /// Syncs until `stop` turns true or the device is unpaired.
    pub async fn run(self: Arc<Self>, mut stop: watch::Receiver<bool>) {
        let flusher = tokio::spawn(Arc::clone(&self).flush_on_demand(stop.clone()));
        self.sync_loop(&mut stop).await;
        let _ = flusher.await;
    }

    async fn flush_on_demand(self: Arc<Self>, mut stop: watch::Receiver<bool>) {
        loop {
            tokio::select! {
                _ = self.flush_wanted.notified() => {}
                _ = stop.wait_for(|s| *s) => return,
            }
            let flushed = tokio::select! {
                r = self.flush() => r,
                _ = stop.wait_for(|s| *s) => return,
            };
            if let Err(e) = flushed {
                tracing::debug!(error = %e, "flush stopped");
            }
        }
    }

    async fn sync_loop(&self, stop: &mut watch::Receiver<bool>) {
        loop {
            let outcome = tokio::select! {
                r = self.session() => r,
                _ = stop.wait_for(|s| *s) => return,
            };
            let wait = match outcome {
                Ok(()) => Duration::ZERO,
                Err(Error::Client(ClientError::Unauthorized)) => {
                    self.set_phase(Phase::Unpaired);
                    return;
                }
                Err(Error::Client(ClientError::Gone)) => match tokio::select! {
                    r = self.rebootstrap() => r,
                    _ = stop.wait_for(|s| *s) => return,
                } {
                    Ok(()) => Duration::ZERO,
                    Err(Error::Client(ClientError::Api { status: 429, .. })) => BUSY_RETRY,
                    Err(e) => {
                        tracing::warn!(error = %e, "re-bootstrap failed");
                        POLL_INTERVAL
                    }
                },
                Err(Error::UpdateRequired) => POLL_INTERVAL,
                Err(Error::Client(ClientError::Api { status: 429, .. })) => BUSY_RETRY,
                Err(Error::Client(ClientError::Offline(e))) => {
                    tracing::debug!(error = %e, "server unreachable");
                    self.set_phase(Phase::Offline);
                    POLL_INTERVAL
                }
                Err(e) => {
                    tracing::warn!(error = %e, "replica sync failed");
                    POLL_INTERVAL
                }
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = stop.wait_for(|s| *s) => return,
            }
        }
    }

    /// One connection: gate, bootstrap if needed, catch up, then pull on
    /// every doorbell until the stream ends.
    async fn session(&self) -> Result<()> {
        self.gate().await?;
        self.sync_once().await?;
        let cursor = self
            .server_cursor()
            .ok_or(Error::Client(ClientError::Gone))?;
        let mut bells = events::connect(&self.client, cursor, self.calendar()).await?;
        self.set_phase(Phase::Live);
        while let Some(bell) = bells.next().await? {
            match bell {
                Doorbell::Changes => self.sync_once().await?,
                Doorbell::Reset => return Err(Error::Client(ClientError::Gone)),
            }
        }
        Ok(())
    }

    /// Checks the server version and brings the replica to the effective
    /// include set: a first bootstrap carries it, a wider one is backfilled
    /// by a bootstrap, a narrower one purges calendar records.
    pub async fn gate(&self) -> Result<()> {
        let (compat, calendar, server_version) = version::probe(&self.client).await?;
        *self
            .server_version
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(server_version);
        if let Compat::UpdateRequired { server, min_client } = compat {
            self.set_phase(Phase::UpdateRequired { server, min_client });
            return Err(Error::UpdateRequired);
        }
        self.calendar_wanted.store(calendar, Ordering::Release);
        if self.store().is_none() {
            return self.rebootstrap().await;
        }
        match (self.calendar(), calendar) {
            (false, true) => self.rebootstrap().await,
            (true, false) => self.drop_calendar().await,
            _ => Ok(()),
        }
    }

    /// Purges calendar records once the server no longer offers them.
    async fn drop_calendar(&self) -> Result<()> {
        let _guard = self.sync_lock.lock().await;
        let Some(store) = self.store() else {
            return Ok(());
        };
        store
            .config()
            .write(|tx| crate::calendar::purge_config(tx))
            .await?;
        let epoch = store.cache().epoch();
        let head = store
            .cache()
            .write(move |tx| {
                crate::calendar::purge_cache(tx)?;
                db::set_include(tx, false)?;
                tagmail_store::changes::head(tx, epoch)
            })
            .await?;
        self.calendar.store(false, Ordering::Release);
        self.feed.publish(head);
        let failed = self.durable.fail_cal_intents(CALENDAR_DISABLED)?;
        drop(_guard);
        self.log_cal(failed).await
    }

    /// Pulls everything new, sweeps when due and starts a prefetch.
    pub async fn sync_once(&self) -> Result<()> {
        let _guard = self.sync_lock.lock().await;
        let (Some(store), Some(since)) = (self.store(), self.server_cursor()) else {
            return Err(Error::Client(ClientError::Gone));
        };
        let settings = self.settings();
        let pulled = pull::pull(
            &self.client,
            &store,
            since,
            settings.window_days,
            self.calendar(),
        )
        .await?;
        if let Some(cursor) = pulled.cursor {
            *self.cursor.lock().unwrap_or_else(|e| e.into_inner()) = Some(cursor);
        }
        if let Some(head) = pulled.local_head {
            self.feed.publish(head);
        }
        if !pulled.arrivals.is_empty() {
            let _ = self.events.send(ReplicaEvent::NewMail(pulled.arrivals));
        }
        self.apply_server_ops(&pulled.writes).await?;
        if !pulled.writes.is_empty() {
            let _ = self.events.send(ReplicaEvent::Writes(pulled.writes));
        }
        self.refresh_overlay(None, Vec::new()).await?;
        let start = window::window_start(now(), settings.window_days);
        if self.sweep_due() {
            window::sweep(&store, start).await?;
            let today = now();
            store
                .cache()
                .write(move |tx| crate::calendar::slide(tx, today))
                .await?;
        }
        self.spawn_prefetch(store, start, settings.raw_cap_bytes);
        drop(_guard);
        self.flush().await
    }

    fn sweep_due(&self) -> bool {
        let mut last = self.last_sweep.lock().unwrap_or_else(|e| e.into_inner());
        let due = last.is_none_or(|at| at.elapsed() >= SWEEP_INTERVAL);
        if due {
            *last = Some(Instant::now());
        }
        due
    }

    fn spawn_prefetch(&self, store: Arc<SqliteStore>, start: i64, cap: u64) {
        if self.prefetching.swap(true, Ordering::AcqRel) {
            return;
        }
        let client = self.client.clone();
        let flag = Arc::clone(&self.prefetching);
        tokio::spawn(async move {
            if let Err(e) = window::prefetch(&client, &store, start, cap).await {
                tracing::debug!(error = %e, "raw prefetch stopped");
            }
            flag.store(false, Ordering::Release);
        });
    }

    /// Imports a fresh snapshot into a new directory and swaps it in. The
    /// old replica serves until the swap and stays installed on any error.
    pub async fn rebootstrap(&self) -> Result<()> {
        let _guard = self.sync_lock.lock().await;
        let old_dir = self.layout.replica();
        self.set_phase(Phase::Bootstrapping { records: 0 });
        let settings = self.settings();
        let calendar = self.calendar_wanted.load(Ordering::Acquire);
        let snapshot =
            bootstrap::import_snapshot(&self.client, &self.layout, settings.window_days, calendar)
                .await?;
        self.set_phase(Phase::Bootstrapping {
            records: snapshot.records,
        });
        let (store, meta) = match self.open_import(&snapshot).await {
            Ok(opened) => opened,
            Err(e) => {
                if let Err(rm) = db::remove_dir(&snapshot.dir) {
                    tracing::debug!(error = %rm, "removing a rejected import");
                }
                return Err(e);
            }
        };
        store.set_feed(Arc::clone(&self.feed));
        let head = store.cache().head().await?;
        let old = self
            .store
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .replace(Arc::new(store));
        *self.cursor.lock().unwrap_or_else(|e| e.into_inner()) = Some(meta.cursor);
        self.calendar.store(meta.calendar, Ordering::Release);
        self.feed.publish(head);
        *self.last_sweep.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        let _ = self.events.send(ReplicaEvent::Replaced);
        if let Some(old) = old {
            tokio::spawn(async move {
                if close_when_released(old).await {
                    let removed =
                        tokio::task::spawn_blocking(move || db::remove_dir(&old_dir)).await;
                    if let Ok(Err(e)) = removed {
                        tracing::debug!(error = %e, "old replica directory kept until the next start");
                    }
                }
            });
        }
        if let Err(e) = self.durable.recheck_all_sent() {
            tracing::warn!(error = %e, "cannot recheck sent intents after a re-bootstrap");
        }
        self.refresh_overlay(None, Vec::new()).await
    }

    async fn open_import(
        &self,
        snapshot: &bootstrap::Snapshot,
    ) -> Result<(SqliteStore, db::ReplicaMeta)> {
        let dbs = match db::open_at(
            &snapshot.dir,
            Expected::current(),
            Some(snapshot.meta.server_epoch),
        )? {
            Ok(dbs) => dbs,
            Err(why) => {
                return Err(Error::Corrupt(format!("fresh replica rejected: {why:?}")));
            }
        };
        let (store, meta) = dbs.into_store().await?;
        if let Err(e) = self.layout.install(&snapshot.dir) {
            if let Err(close) = store.close().await {
                tracing::debug!(error = %close, "closing a rejected import");
            }
            return Err(e);
        }
        Ok((store, meta))
    }
}

/// Waits briefly for in-flight readers before closing; files of a store
/// still referenced close when its last reader lets go. Whether it closed.
async fn close_when_released(mut store: Arc<SqliteStore>) -> bool {
    let deadline = Instant::now() + CLOSE_WAIT;
    loop {
        match Arc::try_unwrap(store) {
            Ok(owned) => {
                if let Err(e) = owned.close().await {
                    tracing::warn!(error = %e, "closing the old replica");
                    return false;
                }
                return true;
            }
            Err(shared) if Instant::now() < deadline => {
                store = shared;
                tokio::time::sleep(CLOSE_POLL).await;
            }
            Err(_) => {
                tracing::debug!("old replica still in use; closing it on last release");
                return false;
            }
        }
    }
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
