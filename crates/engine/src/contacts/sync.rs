//! The contacts sync runner: every account with a discovered address book
//! home is polled in turn, after the due contact ops ran. An address book
//! with a stored sync token gets a `sync-collection` report; otherwise an
//! unchanged CTag skips it, and without one the etag listing is diffed
//! against the cache (the main path on servers like Horde, which have
//! neither). Changed vCards are fetched by `addressbook-multiget`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tagmail_api_core::sqlite_contacts;
use tagmail_core::AccountId;
use tagmail_core::vcard;
use tagmail_dav::{AddressBookInfo, DavError, MultigetItem, ResourceRef};
use tagmail_store::carddav::{self, CarddavStatus, ContactOp};
use tagmail_store::contacts::{self, AddressBookRow, ContactData, NewContact};
use tagmail_store::{CacheDb, ConfigDb, changes};
use tokio::sync::{Notify, watch};
use url::Url;

use super::{CardAccount, CardConnector, CardDav, executor};
use crate::executor::now_secs;
use crate::supervisor::{Stores, jitter};

/// Time between two polls of every account.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// vCards fetched by one multiget and written in one transaction.
const MULTIGET_BATCH: usize = tagmail_dav::MULTIGET_BATCH;
/// `sync-collection` pages followed in one sync before falling back to the
/// etag listing; a server that keeps answering 507 never finishes.
const MAX_SYNC_PAGES: usize = 100;
/// Resources in one `sync-collection` delta from which it is checked
/// against the etag listing.
const FULL_LISTING_THRESHOLD: usize = 500;
/// `sync-collection` answers that mean the report cannot be used on this
/// address book: bad request, forbidden, not implemented.
const REPORT_UNUSABLE_STATUS: [u16; 3] = [400, 403, 501];

#[derive(Debug, thiserror::Error)]
pub(crate) enum SyncError {
    #[error(transparent)]
    Dav(#[from] DavError),
    #[error(transparent)]
    Store(#[from] tagmail_store::Error),
    #[error("{0}")]
    Engine(#[from] crate::Error),
    #[error("the account is being removed")]
    Removed,
    #[error("the CardDAV host is not confirmed; discover the address book again")]
    Unconfirmed,
}

type SyncResult<T> = Result<T, SyncError>;

/// The durable key of a collection or resource: its path, as the server
/// spells it.
pub(crate) fn href(url: &Url) -> String {
    url.path().to_owned()
}

/// Whether `data` is a contact group (`KIND:group`, or Apple's
/// `X-ADDRESSBOOKSERVER-KIND:group`), which is no contact.
fn is_group(data: &str) -> bool {
    data.lines().any(|line| {
        let line = line.trim().to_ascii_uppercase();
        let name = line.rsplit_once('.').map_or(line.as_str(), |(_, n)| n);
        name == "KIND:GROUP" || name == "X-ADDRESSBOOKSERVER-KIND:GROUP"
    })
}

/// One vCard resource ready for `cache.db`; `None` for one that is no
/// contact (a group, garbage), which is not cached. A card without a UID
/// is keyed by its href.
pub(crate) fn parse(href: &str, etag: Option<String>, data: &str) -> Option<NewContact> {
    if is_group(data) {
        return None;
    }
    let card = vcard::parse(data).into_iter().next()?;
    Some(NewContact {
        href: href.to_owned(),
        etag,
        uid: card.uid.clone().unwrap_or_else(|| href.to_owned()),
        vcard: data.as_bytes().to_vec(),
        data: ContactData::from_card(&card),
    })
}

/// Accounts being removed; the runner writes nothing more for them. Shared
/// with the engine, checked inside each cache transaction, so a write that
/// commits after the removal's purge started is refused.
pub(crate) type Removing = Arc<Mutex<HashSet<AccountId>>>;

pub(crate) fn removing(removing: &Removing, account: AccountId) -> bool {
    removing
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&account)
}

/// Runs `f` in one cache transaction unless `account` is being removed.
pub(crate) async fn write<T, F>(
    cache: &CacheDb,
    gone: &Removing,
    account: AccountId,
    f: F,
) -> SyncResult<T>
where
    T: Send + 'static,
    F: FnOnce(&tagmail_store::rusqlite::Transaction<'_>) -> tagmail_store::Result<T>
        + Send
        + 'static,
{
    let gone = gone.clone();
    cache
        .write(move |tx| {
            if removing(&gone, account) {
                return Ok(None);
            }
            f(tx).map(Some)
        })
        .await?
        .ok_or(SyncError::Removed)
}

async fn cached_etags(
    cache: &CacheDb,
    addressbook: i64,
) -> SyncResult<HashMap<String, Option<String>>> {
    Ok(cache
        .read(move |c| contacts::contact_etags(c, addressbook))
        .await?)
}

/// Refs whose etag differs from the cached or skipped one.
fn stale(listed: Vec<ResourceRef>, cached: &HashMap<String, Option<String>>) -> Vec<Url> {
    listed
        .into_iter()
        .filter(|r| r.etag.is_none() || cached.get(&href(&r.href)) != Some(&r.etag))
        .map(|r| r.href)
        .collect()
}

/// Errors of `sync-collection` that mean the server cannot run it here.
fn report_unusable(e: &DavError) -> bool {
    match e {
        DavError::ReportUnsupported(_) | DavError::NotFound { .. } | DavError::Forbidden { .. } => {
            true
        }
        DavError::Status { status, .. } => REPORT_UNUSABLE_STATUS.contains(status),
        _ => false,
    }
}

/// A delta whose changed resources number at least
/// [`FULL_LISTING_THRESHOLD`], or include every cached one, is treated as a
/// full listing.
fn full_listing(cached: &HashMap<String, Option<String>>, changed: &HashSet<String>) -> bool {
    changed.len() >= FULL_LISTING_THRESHOLD
        || (!cached.is_empty() && cached.keys().all(|href| changed.contains(href)))
}

/// Whether an etag listing that drops `removed` of the `cached` resources
/// is too large a loss to apply at once: more than half of them. An empty
/// or partial 200 listing (a proxy that drops `Depth`, a server under load)
/// looks like this; a real bulk delete waits one poll for the listing that
/// confirms it, a smaller one (a few deletions) goes through at once.
fn doubtful_removal(cached: usize, removed: usize) -> bool {
    removed > 0 && removed * 2 > cached
}

/// How an address book was synced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Unchanged,
    Incremental(usize),
    Full(usize),
}

/// One address book's sync.
pub(crate) struct BookSync<'a> {
    pub cache: &'a CacheDb,
    pub config: &'a ConfigDb,
    pub removing: &'a Removing,
    pub dav: &'a dyn CardDav,
    pub info: &'a AddressBookInfo,
    pub row: &'a AddressBookRow,
    /// The unsettled ops of the account, which the `contact` changes of
    /// what is fetched show.
    pub unsettled: &'a [ContactOp],
    /// Unix seconds.
    pub now: i64,
}

impl BookSync<'_> {
    /// `broken`: this book's `sync-collection` failed before; set when it
    /// fails now, so later polls go straight to the etag listing.
    pub(crate) async fn run(&self, broken: &mut bool) -> SyncResult<Outcome> {
        let use_report = !*broken && self.info.supports_sync_collection;
        let mut fell_back = false;
        if use_report && let Some(token) = &self.row.sync_token {
            match self.incremental(token).await {
                Ok(Some(n)) => return Ok(Outcome::Incremental(n)),
                Ok(None) => {
                    tracing::info!(href = %self.info.href, "sync-collection not usable as a delta; full resync");
                }
                Err(SyncError::Dav(DavError::InvalidSyncToken)) => {
                    tracing::info!(href = %self.info.href, "sync token expired; full resync");
                }
                Err(SyncError::Dav(e)) if report_unusable(&e) => {
                    tracing::info!(href = %self.info.href, error = %e, "sync-collection failed; using etags");
                    *broken = true;
                }
                Err(e) => return Err(e),
            }
            fell_back = true;
        }
        let unchanged_ctag = self.info.ctag.is_some()
            && self.info.ctag == self.row.ctag
            && self.row.synced_at.is_some();
        if unchanged_ctag && !fell_back {
            return Ok(Outcome::Unchanged);
        }
        self.full(use_report && !*broken).await.map(Outcome::Full)
    }

    /// Fetches `changed` in multiget batches and writes each batch in one
    /// transaction; returns how many resources were written or removed, and
    /// whether any came back missing (an error status or no vCard).
    async fn fetch(&self, changed: Vec<Url>) -> SyncResult<(usize, bool)> {
        let book = self.row.id;
        let mut written = 0;
        let mut missing = false;
        for chunk in changed.chunks(MULTIGET_BATCH) {
            let items = self.dav.multiget(&self.info.href, chunk).await?;
            let mut puts = Vec::new();
            let mut skipped = Vec::new();
            let mut gone = Vec::new();
            for item in items {
                match item {
                    MultigetItem::Found(r) => {
                        let key = href(&r.href);
                        match parse(&key, r.etag.clone(), &r.data) {
                            Some(card) => puts.push(card),
                            None => skipped.push((key, r.etag)),
                        }
                    }
                    MultigetItem::Missing(url) => gone.push(href(&url)),
                }
            }
            written += puts.len() + skipped.len() + gone.len();
            missing |= !gone.is_empty();
            let now = self.now;
            let uids: Vec<String> = puts.iter().map(|c| c.uid.clone()).collect();
            let unsettled = self.unsettled.to_vec();
            write(self.cache, self.removing, self.row.account, move |tx| {
                for card in &puts {
                    contacts::put_contact(tx, book, card, now, |row| {
                        sqlite_contacts::payload(row, &unsettled)
                    })?;
                }
                contacts::skip_contacts(tx, book, &skipped)?;
                contacts::delete_contacts(tx, book, &gone)?;
                Ok(())
            })
            .await?;
            self.relog(uids).await?;
        }
        Ok((written, missing))
    }

    /// Follows `sync-collection` pages from `token`. `None` when the
    /// answer cannot be trusted as a delta, so the etag listing must decide:
    /// a truncated page without a new token, more than [`MAX_SYNC_PAGES`]
    /// pages, or what looks like a full listing. When a changed resource
    /// came back missing, the stored token stays, so that the next report
    /// lists it again.
    async fn incremental(&self, start: &str) -> SyncResult<Option<usize>> {
        let book = self.row.id;
        let before = cached_etags(self.cache, book).await?;
        let mut changed = HashSet::new();
        let mut token = start.to_owned();
        let mut written = 0;
        let mut missing = false;
        for _ in 0..MAX_SYNC_PAGES {
            let page = self
                .dav
                .sync_collection(&self.info.href, Some(&token))
                .await?;
            let cached = cached_etags(self.cache, book).await?;
            let removed: Vec<String> = page.removed.iter().map(href).collect();
            written += removed.len();
            changed.extend(page.changed.iter().map(|r| href(&r.href)));
            if !removed.is_empty() {
                write(self.cache, self.removing, self.row.account, move |tx| {
                    contacts::delete_contacts(tx, book, &removed)
                })
                .await?;
            }
            let (fetched, gone) = self.fetch(stale(page.changed, &cached)).await?;
            written += fetched;
            missing |= gone;
            let next = page.sync_token.filter(|next| *next != token);
            match (page.truncated, next) {
                (false, next) => {
                    if full_listing(&before, &changed) {
                        tracing::info!(href = %self.info.href, "sync-collection answered a full listing");
                        return Ok(None);
                    }
                    let token = if missing {
                        tracing::info!(href = %self.info.href, "changed vCards missing from the multiget; keeping the sync token");
                        start.to_owned()
                    } else {
                        next.unwrap_or(token)
                    };
                    self.done(self.info.ctag.clone(), Some(token)).await?;
                    return Ok(Some(written));
                }
                (true, Some(next)) => token = next,
                (true, None) => return Ok(None),
            }
        }
        Ok(None)
    }

    /// Diffs the etag listing against the cache. A token read with the
    /// address book list predates the listing, so changes made meanwhile
    /// are reported again by the next report.
    ///
    /// A listing that drops most cached cards ([`doubtful_removal`]) removes
    /// nothing and records no CTag (the stored token stays), so the next
    /// poll lists again; that listing, made with no CTag recorded, is
    /// applied as it is and so confirms a real removal. A server without a
    /// CTag is listed on every poll anyway.
    async fn full(&self, keep_token: bool) -> SyncResult<usize> {
        let book = self.row.id;
        let listed = self.dav.list_etags(&self.info.href).await?;
        let cached = cached_etags(self.cache, book).await?;
        let present: HashSet<String> = listed.iter().map(|r| href(&r.href)).collect();
        let removed: Vec<String> = cached
            .keys()
            .filter(|h| !present.contains(*h))
            .cloned()
            .collect();
        let relisting = self.row.ctag.is_none() && self.row.synced_at.is_some();
        let doubtful = !relisting && doubtful_removal(cached.len(), removed.len());
        let mut written = 0;
        if doubtful {
            tracing::warn!(
                href = %self.info.href,
                removed = removed.len(),
                cached = cached.len(),
                "the etag listing drops most cached contacts; listing again before removing them"
            );
        } else if !removed.is_empty() {
            written += removed.len();
            write(self.cache, self.removing, self.row.account, move |tx| {
                contacts::delete_contacts(tx, book, &removed)
            })
            .await?;
        }
        written += self.fetch(stale(listed, &cached)).await?.0;
        if doubtful {
            self.done(None, self.row.sync_token.clone()).await?;
            return Ok(written);
        }
        let token = if keep_token {
            self.info.sync_token.clone()
        } else {
            None
        };
        self.done(self.info.ctag.clone(), token).await?;
        Ok(written)
    }

    /// Logs the contacts `uids` again when the account's unsettled ops
    /// changed since the sync read them: the payloads just logged were
    /// built from the old ones.
    async fn relog(&self, uids: Vec<String>) -> SyncResult<()> {
        if uids.is_empty() {
            return Ok(());
        }
        let account = self.row.account;
        let fresh: Vec<ContactOp> = self
            .config
            .read(|c| carddav::unsettled_ops(c, None))
            .await?
            .into_iter()
            .filter(|o| o.account == account)
            .collect();
        if sqlite_contacts::op_states(&fresh) == sqlite_contacts::op_states(self.unsettled) {
            return Ok(());
        }
        let book = &self.row.href;
        let keys = uids
            .into_iter()
            .filter(|uid| {
                fresh
                    .iter()
                    .chain(self.unsettled)
                    .any(|o| o.uid == *uid && o.addressbook_href == *book)
            })
            .map(|uid| (account, book.clone(), uid))
            .collect();
        sqlite_contacts::log_contacts(self.config, self.cache, keys).await?;
        Ok(())
    }

    async fn done(&self, ctag: Option<String>, token: Option<String>) -> SyncResult<()> {
        let (id, now) = (self.row.id, self.now);
        write(self.cache, self.removing, self.row.account, move |tx| {
            contacts::set_sync_state(tx, id, ctag.as_deref(), token.as_deref(), now)
        })
        .await
    }
}

/// Address books (by account and href) whose `sync-collection` failed.
pub(crate) type BrokenReports = HashSet<(AccountId, String)>;

/// What one account's sync did; failed address books do not stop the
/// others.
#[derive(Debug, Default)]
pub(crate) struct AccountSync {
    pub written: usize,
    /// (address book href, error).
    pub failed: Vec<(String, SyncError)>,
}

impl AccountSync {
    fn error_text(&self) -> Option<String> {
        if self.failed.is_empty() {
            return None;
        }
        Some(
            self.failed
                .iter()
                .map(|(href, e)| format!("{href}: {e}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }
}

/// Makes sure new contacts of `account` have an address book to go to:
/// keeps its default while it is `listed`, else picks the first by href.
/// Returns whether the default changed. An account without a `carddav`
/// row is left alone.
async fn ensure_default(
    config: &ConfigDb,
    account: AccountId,
    listed: Vec<String>,
) -> SyncResult<bool> {
    Ok(config
        .write(move |tx| {
            let Some(c) = carddav::load_carddav(tx, account)? else {
                return Ok(false);
            };
            let current = c.default_addressbook_href;
            if current.as_ref().is_some_and(|d| listed.contains(d)) {
                return Ok(false);
            }
            let next = listed.iter().min().cloned();
            if next == current {
                return Ok(false);
            }
            carddav::set_default_addressbook(tx, account, next.as_deref())?;
            Ok(true)
        })
        .await?)
}

/// Caches the address books `listed` (href, name) of `account` and drops
/// its others, with `addressbook` changes that carry their DTOs; returns
/// the cached rows.
pub(crate) async fn store_addressbooks(
    cache: &CacheDb,
    config: &ConfigDb,
    removing: &Removing,
    account: AccountId,
    listed: Vec<(String, Option<String>)>,
) -> SyncResult<Vec<AddressBookRow>> {
    let hrefs: Vec<String> = listed.iter().map(|(h, _)| h.clone()).collect();
    let moved = ensure_default(config, account, hrefs.clone()).await?;
    let (prefs, defaults) = config
        .read(|c| {
            Ok((
                carddav::addressbook_prefs(c)?,
                carddav::default_addressbooks(c)?,
            ))
        })
        .await?;
    write(cache, removing, account, move |tx| {
        for (href, name) in &listed {
            contacts::upsert_addressbook(tx, account, href, name.as_deref(), true, |row| {
                sqlite_contacts::addressbook_payload(row, &prefs, &defaults)
            })?;
        }
        contacts::retain_addressbooks(tx, account, &hrefs)?;
        let rows = contacts::addressbooks(tx, Some(account))?;
        if moved {
            changes::append_all(
                tx,
                &sqlite_contacts::addressbook_changes(&rows, &prefs, &defaults),
            )?;
        }
        Ok(rows)
    })
    .await
}

/// Syncs every address book in the account's home at `now` (Unix
/// seconds).
pub(crate) async fn sync_account(
    cache: &CacheDb,
    config: &ConfigDb,
    removing: &Removing,
    dav: &dyn CardDav,
    account: &CardAccount,
    now: i64,
    broken: &mut BrokenReports,
) -> SyncResult<AccountSync> {
    let home = account.home().ok_or(DavError::NoAddressBookHome)?;
    let infos = dav.list_addressbooks(&home).await?;
    let id = account.id;
    let listed: Vec<(String, Option<String>)> = infos
        .iter()
        .map(|i| (href(&i.href), i.display_name.clone()))
        .collect();
    let rows = store_addressbooks(cache, config, removing, id, listed).await?;
    let unsettled: Vec<ContactOp> = config
        .read(|c| carddav::unsettled_ops(c, None))
        .await?
        .into_iter()
        .filter(|o| o.account == id)
        .collect();
    let mut report = AccountSync::default();
    for info in &infos {
        let key = href(&info.href);
        let Some(row) = rows.iter().find(|r| r.href == key) else {
            continue;
        };
        let mut report_broken = broken.contains(&(id, key.clone()));
        let sync = BookSync {
            cache,
            config,
            removing,
            dav,
            info,
            row,
            unsettled: &unsettled,
            now,
        };
        match sync.run(&mut report_broken).await {
            Ok(Outcome::Unchanged) => {}
            Ok(Outcome::Incremental(n) | Outcome::Full(n)) => report.written += n,
            Err(SyncError::Removed) => return Err(SyncError::Removed),
            Err(e) => {
                tracing::warn!(account = id.0, href = key, error = %e, "address book sync failed");
                report.failed.push((key.clone(), e));
            }
        }
        if report_broken {
            broken.insert((id, key));
        }
    }
    Ok(report)
}

async fn record(stores: &Stores, id: AccountId, error: Option<String>) {
    let status = if error.is_some() {
        CarddavStatus::Error
    } else {
        CarddavStatus::Ok
    };
    let recorded = stores
        .config
        .write(move |tx| carddav::set_carddav_status(tx, id, status, error.as_deref()))
        .await;
    if let Err(e) = recorded {
        tracing::error!(account = id.0, error = %e, "cannot record the CardDAV status");
    }
}

/// What the runner keeps between polls.
pub(crate) struct Runner {
    pub stores: Stores,
    pub connector: Arc<dyn CardConnector>,
    pub removing: Removing,
    pub broken: BrokenReports,
}

impl Runner {
    /// A connection that sends the login only to the confirmed host;
    /// without one (discovery not finished, or the owner must confirm a
    /// host) nothing is sent.
    pub(crate) fn connect(&self, account: &CardAccount) -> SyncResult<Box<dyn CardDav>> {
        if account.config.status == CarddavStatus::NeedsConfirmation {
            return Err(SyncError::Unconfirmed);
        }
        let host = account
            .confirmed_host
            .clone()
            .ok_or(SyncError::Unconfirmed)?;
        Ok(self.connector.connect(&account.login, &host)?)
    }

    async fn sync_one(&mut self, id: AccountId, now: i64) -> SyncResult<AccountSync> {
        let account = super::load(&self.stores, id)
            .await?
            .ok_or(crate::Error::NoAccount(id.0))?;
        let dav = self.connect(&account)?;
        sync_account(
            &self.stores.cache,
            &self.stores.config,
            &self.removing,
            dav.as_ref(),
            &account,
            now,
            &mut self.broken,
        )
        .await
    }

    /// Runs the contact ops that are due.
    pub(crate) async fn run_ops(&mut self) {
        let ops = match executor::due(&self.stores).await {
            Ok(ops) => ops,
            Err(e) => {
                tracing::error!(error = %e, "cannot read contact ops");
                return;
            }
        };
        let mut accounts: Vec<AccountId> = ops.iter().map(|o| o.account).collect();
        accounts.sort_unstable();
        accounts.dedup();
        for id in accounts {
            let of_account: Vec<_> = ops.iter().filter(|o| o.account == id).cloned().collect();
            if removing(&self.removing, id) {
                executor::defer(&self.stores, of_account, "the account is being removed").await;
                continue;
            }
            let account = match super::load(&self.stores, id).await {
                Ok(Some(account)) => account,
                Ok(None) => {
                    executor::defer(&self.stores, of_account, "no such account").await;
                    continue;
                }
                Err(e) => {
                    executor::defer(&self.stores, of_account, &e.to_string()).await;
                    continue;
                }
            };
            let dav = match self.connect(&account) {
                Ok(dav) => dav,
                Err(e @ SyncError::Unconfirmed) => {
                    // Not a failed attempt: they wait for the owner.
                    let until = now_secs() + POLL_INTERVAL.as_secs() as i64;
                    executor::postpone(&self.stores, of_account, &e.to_string(), until).await;
                    continue;
                }
                Err(e) => {
                    executor::defer(&self.stores, of_account, &e.to_string()).await;
                    continue;
                }
            };
            executor::run_account(
                &self.stores,
                &self.removing,
                dav.as_ref(),
                &account,
                of_account,
            )
            .await;
        }
    }

    /// The due ops, then one sync of every account.
    pub(crate) async fn poll(&mut self) {
        self.run_ops().await;
        let accounts = match self.stores.config.read(carddav::carddav_accounts).await {
            Ok(accounts) => accounts,
            Err(e) => {
                tracing::error!(error = %e, "cannot list CardDAV accounts");
                return;
            }
        };
        // An account waiting for the owner to confirm its host keeps its
        // cache: its queued writes still show over its contacts.
        let keep = match self.stores.config.read(carddav::cached_accounts).await {
            Ok(keep) => keep,
            Err(e) => {
                tracing::error!(error = %e, "cannot list CardDAV accounts");
                return;
            }
        };
        if let Err(e) = self
            .stores
            .cache
            .write(move |tx| contacts::retain_accounts(tx, &keep))
            .await
        {
            tracing::error!(error = %e, "cannot drop address books of removed accounts");
        }
        self.broken
            .retain(|(account, _)| accounts.contains(account));
        let mut written = 0;
        for id in accounts {
            if removing(&self.removing, id) {
                continue;
            }
            match self.sync_one(id, now_secs()).await {
                Ok(report) => {
                    written += report.written;
                    record(&self.stores, id, report.error_text()).await;
                }
                Err(SyncError::Removed) => {}
                Err(e) => {
                    tracing::warn!(account = id.0, error = %e, "contacts sync failed");
                    record(&self.stores, id, Some(e.to_string())).await;
                }
            }
        }
        if written > 0 {
            executor::publish_head(&self.stores).await;
        }
    }
}

/// Polls until `stop`, every [`POLL_INTERVAL`] (jittered) or when `wake`d;
/// `ops` and a retried op that is due run the ops alone, without a poll. A
/// stop also cancels a poll in progress.
pub(crate) async fn run(
    mut runner: Runner,
    wake: Arc<Notify>,
    ops: Arc<Notify>,
    mut stop: watch::Receiver<bool>,
) {
    executor::recover(&runner.stores).await;
    let mut next_poll = tokio::time::Instant::now();
    loop {
        if *stop.borrow() {
            return;
        }
        if tokio::time::Instant::now() >= next_poll {
            tokio::select! {
                () = runner.poll() => {}
                _ = stop.wait_for(|stop| *stop) => return,
            }
            next_poll = tokio::time::Instant::now() + jitter(POLL_INTERVAL);
        } else {
            tokio::select! {
                () = runner.run_ops() => {}
                _ = stop.wait_for(|stop| *stop) => return,
            }
        }
        let until_op = executor::next_due(&runner.stores).await.map(|at| {
            let wait = at.saturating_sub(now_secs()).max(0);
            tokio::time::Instant::now() + Duration::from_secs(wait.unsigned_abs())
        });
        let sleep_until = until_op.map_or(next_poll, |op| op.min(next_poll));
        tokio::select! {
            _ = stop.wait_for(|stop| *stop) => return,
            () = wake.notified() => next_poll = tokio::time::Instant::now(),
            () = ops.notified() => {}
            () = tokio::time::sleep_until(sleep_until) => {}
        }
    }
}
