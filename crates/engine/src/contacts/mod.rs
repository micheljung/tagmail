//! CardDAV contacts (contacts plan): discovery, one sync runner for every
//! account with an address book home, and the `contact_op` write queue it
//! runs. [`CardDav`] is the seam between them and the network;
//! [`tagmail_dav::Client`] implements it.

pub(crate) mod executor;
#[cfg(test)]
pub(crate) mod fake;
pub(crate) mod sync;
#[cfg(test)]
mod tests;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use tagmail_api_core::contact_dto::CarddavDiscoveryDto;
use tagmail_api_core::dto::AuthMethod;
use tagmail_api_core::ops_dto::{OpDto, OpStatusDto};
use tagmail_api_core::sqlite_contacts;
use tagmail_api_core::{
    BoxFuture, CarddavError, ContactService, ContactWrite, ContactWriteKind, Submitted, WriteError,
    WriteResult,
};
use tagmail_core::AccountId;
use tagmail_core::ops::OpState;
use tagmail_dav::{
    AddressBookInfo, Client, ClientOptions, DavError, DiscoveredAddressBooks, Discovery,
    DiscoveryEnv, DiscoveryTarget, MultigetItem, PutCondition, Resource, ResourceRef, SyncPage,
};
use tagmail_store::carddav::{
    self, CarddavConfig, CarddavDiscoveryResult, CarddavStatus, ContactOp, ContactOpKind, Inserted,
};
use tagmail_store::contacts::AddressBookRow;
use tagmail_store::rusqlite::OptionalExtension;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use url::Url;
use zeroize::Zeroizing;

use crate::error::{Error, Result};
use crate::supervisor::{ConnectorFactory, Engine, Stores, load_account};

pub(crate) type DavFuture<'a, T> =
    Pin<Box<dyn Future<Output = tagmail_dav::Result<T>> + Send + 'a>>;

/// The CardDAV requests the runner makes.
pub(crate) trait CardDav: Send + Sync {
    fn list_addressbooks<'a>(&'a self, home: &'a Url) -> DavFuture<'a, Vec<AddressBookInfo>>;
    fn list_etags<'a>(&'a self, addressbook: &'a Url) -> DavFuture<'a, Vec<ResourceRef>>;
    fn multiget<'a>(
        &'a self,
        addressbook: &'a Url,
        hrefs: &'a [Url],
    ) -> DavFuture<'a, Vec<MultigetItem>>;
    fn sync_collection<'a>(
        &'a self,
        addressbook: &'a Url,
        token: Option<&'a str>,
    ) -> DavFuture<'a, SyncPage>;
    fn get<'a>(&'a self, href: &'a Url) -> DavFuture<'a, Resource>;
    fn put<'a>(
        &'a self,
        href: &'a Url,
        vcard: &'a str,
        condition: PutCondition,
    ) -> DavFuture<'a, Option<String>>;
    fn delete<'a>(&'a self, href: &'a Url, etag: Option<&'a str>) -> DavFuture<'a, ()>;
}

impl CardDav for Client {
    fn list_addressbooks<'a>(&'a self, home: &'a Url) -> DavFuture<'a, Vec<AddressBookInfo>> {
        Box::pin(Client::list_addressbooks(self, home))
    }

    fn list_etags<'a>(&'a self, addressbook: &'a Url) -> DavFuture<'a, Vec<ResourceRef>> {
        Box::pin(Client::list_etags(self, addressbook))
    }

    fn multiget<'a>(
        &'a self,
        addressbook: &'a Url,
        hrefs: &'a [Url],
    ) -> DavFuture<'a, Vec<MultigetItem>> {
        Box::pin(Client::addressbook_multiget(self, addressbook, hrefs))
    }

    fn sync_collection<'a>(
        &'a self,
        addressbook: &'a Url,
        token: Option<&'a str>,
    ) -> DavFuture<'a, SyncPage> {
        Box::pin(Client::sync_collection(self, addressbook, token))
    }

    fn get<'a>(&'a self, href: &'a Url) -> DavFuture<'a, Resource> {
        Box::pin(Client::get(self, href))
    }

    fn put<'a>(
        &'a self,
        href: &'a Url,
        vcard: &'a str,
        condition: PutCondition,
    ) -> DavFuture<'a, Option<String>> {
        Box::pin(Client::put_vcard(self, href, vcard, condition))
    }

    fn delete<'a>(&'a self, href: &'a Url, etag: Option<&'a str>) -> DavFuture<'a, ()> {
        Box::pin(Client::delete(self, href, etag, true))
    }
}

/// The login and transport rules of one account's CardDAV server.
#[derive(Clone)]
pub(crate) struct CardLogin {
    pub username: String,
    pub password: Zeroizing<String>,
    pub allow_insecure: bool,
}

/// Opens CardDAV connections and runs discovery.
pub(crate) trait CardConnector: Send + Sync + 'static {
    fn connect(
        &self,
        login: &CardLogin,
        confirmed_host: &str,
    ) -> tagmail_dav::Result<Box<dyn CardDav>>;

    fn discover<'a>(
        &'a self,
        target: DiscoveryTarget<'a>,
        login: &'a CardLogin,
    ) -> DavFuture<'a, Discovery<DiscoveredAddressBooks>>;
}

/// The network as production sees it.
struct SystemConnector {
    env: DiscoveryEnv,
    tls: rustls::ClientConfig,
}

impl SystemConnector {
    fn options(&self, login: &CardLogin) -> ClientOptions {
        ClientOptions {
            username: login.username.clone(),
            password: login.password.clone(),
            tls: self.tls.clone(),
            allow_insecure: login.allow_insecure,
        }
    }
}

impl CardConnector for SystemConnector {
    fn connect(
        &self,
        login: &CardLogin,
        confirmed_host: &str,
    ) -> tagmail_dav::Result<Box<dyn CardDav>> {
        Ok(Box::new(Client::new(
            &self.options(login),
            confirmed_host,
            &self.env,
        )?))
    }

    fn discover<'a>(
        &'a self,
        target: DiscoveryTarget<'a>,
        login: &'a CardLogin,
    ) -> DavFuture<'a, Discovery<DiscoveredAddressBooks>> {
        Box::pin(async move {
            tagmail_dav::discover_carddav(target, &self.options(login), &self.env).await
        })
    }
}

struct Running {
    connector: Arc<dyn CardConnector>,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

/// The contacts runner of an engine.
#[derive(Default)]
pub(crate) struct State {
    wake: Arc<Notify>,
    /// Runs due ops without a poll.
    ops: Arc<Notify>,
    running: Mutex<Option<Running>>,
    removing: sync::Removing,
}

impl State {
    /// Stops contact writes for `account` before its cache rows are purged.
    pub(crate) fn removing(&self, account: AccountId) {
        self.removing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(account);
    }

    /// An account id reused by a new account syncs again.
    pub(crate) fn added(&self, account: AccountId) {
        self.removing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&account);
    }

    fn connector(&self) -> Option<Arc<dyn CardConnector>> {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|r| r.connector.clone())
    }

    /// Stops the runner and waits for it.
    pub(crate) async fn shutdown(&self) {
        let running = self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(running) = running {
            running.stop.send_replace(true);
            if let Err(e) = running.task.await
                && e.is_panic()
            {
                tracing::error!("contacts runner panicked");
            }
        }
    }
}

/// What discovery and sync need of an account besides its `carddav` row.
pub(crate) struct CardAccount {
    pub id: AccountId,
    pub imap_host: String,
    /// The sender address, else the IMAP username.
    pub email: String,
    pub config: CarddavConfig,
    /// The host credentials may go to: the CardDAV one, else, while
    /// CardDAV has no login of its own, the one the owner confirmed for
    /// CalDAV (the same server on Horde, Stalwart, Radicale).
    pub confirmed_host: Option<String>,
    pub login: CardLogin,
}

impl CardAccount {
    /// The address book home, once discovered.
    pub(crate) fn home(&self) -> Option<Url> {
        self.config
            .home_url
            .as_deref()
            .and_then(|h| Url::parse(h).ok())
    }
}

/// Loads the account with its CardDAV login: the CardDAV override when
/// set, else the CalDAV override, else the IMAP login. `None` if the
/// account does not exist.
pub(crate) async fn load(stores: &Stores, id: AccountId) -> Result<Option<CardAccount>> {
    let row = stores
        .config
        .read(move |c| {
            let account: Option<(String, Option<String>, String)> = c
                .query_row(
                    "SELECT imap_host, email, username FROM account WHERE id = ?1",
                    [id.0],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some(account) = account else {
                return Ok(None);
            };
            let config = carddav::load_carddav(c, id)?.unwrap_or_default();
            let caldav = tagmail_store::calendar::load_caldav(c, id)?.unwrap_or_default();
            Ok(Some((account, config, caldav)))
        })
        .await?;
    let Some(((imap_host, email, imap_username), config, caldav)) = row else {
        return Ok(None);
    };
    let vault = &stores.vault;
    let opened = |r: std::result::Result<Zeroizing<String>, tagmail_store::CredentialError>| {
        r.map_err(tagmail_store::Error::from)
    };
    let (username, password) = match (
        &config.username,
        &config.secret,
        &caldav.username,
        &caldav.secret,
    ) {
        (Some(username), Some(sealed), ..) => {
            (username.clone(), opened(vault.open_carddav(id, sealed))?)
        }
        (.., Some(username), Some(sealed)) => {
            (username.clone(), opened(vault.open_caldav(id, sealed))?)
        }
        _ => {
            let imap = load_account(stores, id).await?;
            if imap.auth_method != AuthMethod::Password {
                // The sealed secret is an OAuth refresh token, no password.
                return Err(Error::InvalidAccount(
                    "CardDAV of a Google sign-in account needs its own username and password"
                        .to_owned(),
                ));
            }
            (
                imap.username,
                Zeroizing::new(imap.password.expose().to_owned()),
            )
        }
    };
    Ok(Some(CardAccount {
        id,
        imap_host,
        email: email.unwrap_or_else(|| imap_username.clone()),
        // The CalDAV host was confirmed for the CalDAV (or IMAP) login, so
        // it vouches only while CardDAV uses that login too.
        confirmed_host: config.confirmed_host.clone().or_else(|| {
            config
                .username
                .is_none()
                .then(|| caldav.confirmed_host.clone())
                .flatten()
        }),
        login: CardLogin {
            username,
            password,
            allow_insecure: config.allow_insecure,
        },
        config,
    }))
}

/// What CardDAV discovery found, as recorded in the `carddav` row, with
/// the cached address books.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarddavDiscovered {
    pub status: CarddavStatus,
    /// The host found, or the one the owner must confirm first.
    pub host: Option<String>,
    pub url: Option<String>,
    pub addressbooks: Vec<AddressBookRow>,
    pub error: Option<String>,
}

/// Why a contacts request to the engine failed.
#[derive(Debug, thiserror::Error)]
pub enum ContactError {
    #[error("no such account")]
    NoAccount,
    /// `confirm_host` named a host discovery did not ask about.
    #[error("discovery did not ask to confirm this host")]
    HostMismatch,
    /// The op id belongs to a mail or calendar op.
    #[error("the op id is used by another op")]
    OpIdTaken,
    #[error("{0}")]
    Unavailable(String),
}

fn unavailable(e: impl std::fmt::Display) -> ContactError {
    ContactError::Unavailable(e.to_string())
}

/// A manual URL is one the owner entered; a discovered one is found again.
fn manual_url(config: &CarddavConfig) -> std::result::Result<Option<Url>, DavError> {
    let manual = matches!(config.discovery, None | Some(carddav::Discovery::Manual));
    match &config.url {
        Some(url) if manual => Url::parse(url)
            .map(Some)
            .map_err(|_| DavError::BadHref { href: url.clone() }),
        _ => Ok(None),
    }
}

impl<F: ConnectorFactory> Engine<F> {
    /// Starts the contacts runner on the system network.
    pub fn start_contacts(&self) -> Result<()> {
        self.start_contacts_with_env(DiscoveryEnv::system())
    }

    /// Like [`Engine::start_contacts`] with test overrides of discovery
    /// and reports.
    #[cfg(feature = "carddav-tests")]
    pub fn start_contacts_with(&self, env: DiscoveryEnv) -> Result<()> {
        self.start_contacts_with_env(env)
    }

    /// Stops only the contacts runner.
    #[cfg(feature = "carddav-tests")]
    pub async fn stop_contacts(&self) {
        self.inner.contacts.shutdown().await;
    }

    fn start_contacts_with_env(&self, env: DiscoveryEnv) -> Result<()> {
        let tls = tagmail_imap::client_config(None)?;
        self.start_contacts_on(Arc::new(SystemConnector {
            env,
            tls: (*tls).clone(),
        }));
        Ok(())
    }

    pub(crate) fn start_contacts_on(&self, connector: Arc<dyn CardConnector>) {
        let state = &self.inner.contacts;
        let mut running = state.running.lock().unwrap_or_else(PoisonError::into_inner);
        if running.is_some() {
            return;
        }
        let (stop, stopped) = watch::channel(false);
        let runner = sync::Runner {
            stores: self.inner.stores.clone(),
            connector: connector.clone(),
            removing: state.removing.clone(),
            broken: sync::BrokenReports::new(),
        };
        let task = self.inner.runtime.spawn(sync::run(
            runner,
            state.wake.clone(),
            state.ops.clone(),
            stopped,
        ));
        *running = Some(Running {
            connector,
            stop,
            task,
        });
    }

    /// Polls every CardDAV account now.
    pub fn wake_contacts(&self) {
        self.inner.contacts.wake.notify_one();
    }

    /// The owner changed `account`'s CardDAV settings: sync it again.
    pub fn contact_settings_changed(&self, account: AccountId) {
        tracing::debug!(account = account.0, "CardDAV settings changed");
        self.wake_contacts();
    }

    /// Queues `op` (idempotently by op id; pick its `seq` with
    /// [`Engine::next_contact_op_seq`]) and runs it soon. Returns what the
    /// queue holds under the op id.
    pub async fn submit_contact_op(
        &self,
        op: ContactOp,
    ) -> std::result::Result<ContactOp, ContactError> {
        let row = op.clone();
        let inserted = self
            .inner
            .stores
            .config
            .write(move |tx| carddav::insert_op(tx, &row))
            .await
            .map_err(unavailable)?;
        let op = match inserted {
            Inserted::Created => op,
            Inserted::Existing(existing) => return Ok(*existing),
            Inserted::OtherDomain => return Err(ContactError::OpIdTaken),
        };
        executor::emit(&self.inner.stores, &op).await;
        self.inner.contacts.ops.notify_one();
        Ok(op)
    }

    /// The submission order of a new contact op.
    pub fn next_contact_op_seq(&self) -> i64 {
        crate::executor::next_seq()
    }

    /// Discovers `account`'s CardDAV server, or with `confirm` again after
    /// the owner confirmed the host discovery asked about, and caches the
    /// address books found.
    pub async fn discover_carddav(
        &self,
        id: AccountId,
        confirm: Option<String>,
    ) -> std::result::Result<CarddavDiscovered, ContactError> {
        let connector = self
            .inner
            .contacts
            .connector()
            .ok_or_else(|| unavailable("the contacts runner is not started"))?;
        let stores = &self.inner.stores;
        let account = match load(stores, id).await {
            Ok(Some(account)) => account,
            Ok(None) | Err(Error::NoAccount(_)) => return Err(ContactError::NoAccount),
            Err(e) => return Err(unavailable(e)),
        };
        let config = &account.config;
        let read_url = config.url.clone();
        let mut confirmed = account.confirmed_host.clone();
        if let Some(host) = confirm {
            let host = tagmail_dav::normalize_host(&host);
            let asked = config.status == CarddavStatus::NeedsConfirmation
                && config
                    .pending_host
                    .as_deref()
                    .is_some_and(|pending| tagmail_dav::normalize_host(pending) == host);
            if !asked {
                return Err(ContactError::HostMismatch);
            }
            confirmed = Some(host);
        }
        let manual = manual_url(config);
        let outcome = match &manual {
            Ok(manual) => {
                let target = DiscoveryTarget {
                    email: &account.email,
                    imap_host: &account.imap_host,
                    manual_url: manual.as_ref(),
                    confirmed_host: confirmed.as_deref(),
                };
                connector.discover(target, &account.login).await
            }
            Err(e) => Err(DavError::BadHref {
                href: e.to_string(),
            }),
        };
        let is_manual = matches!(manual, Ok(Some(_)));
        let mut result = CarddavDiscoveryResult {
            url: config.url.clone(),
            principal_url: config.principal_url.clone(),
            home_url: config.home_url.clone(),
            confirmed_host: config.confirmed_host.clone(),
            pending_host: None,
            discovery: Some(if is_manual {
                carddav::Discovery::Manual
            } else {
                carddav::Discovery::WellKnown
            }),
            status: CarddavStatus::Error,
            last_error: None,
        };
        let mut found = Vec::new();
        match outcome {
            Ok(Discovery::Found(account)) => {
                if !is_manual {
                    result.url = Some(account.context_url.to_string());
                }
                result.principal_url = Some(account.principal.to_string());
                result.home_url = Some(account.home.to_string());
                result.confirmed_host = Some(account.host.clone());
                result.status = CarddavStatus::Ok;
                found = account.addressbooks;
            }
            Ok(Discovery::NeedsConfirmation { host, url }) => {
                if !is_manual {
                    result.url = Some(url.to_string());
                }
                result.confirmed_host = None;
                result.pending_host = Some(host);
                result.status = CarddavStatus::NeedsConfirmation;
            }
            Err(e) => {
                tracing::warn!(account = id.0, error = %e, "CardDAV discovery failed");
                result.last_error = Some(e.to_string());
            }
        }
        let discovered = CarddavDiscovered {
            status: result.status,
            host: result
                .pending_host
                .clone()
                .or_else(|| result.confirmed_host.clone()),
            url: result.url.clone(),
            addressbooks: Vec::new(),
            error: result.last_error.clone(),
        };
        let recorded = stores
            .config
            .write(move |tx| carddav::record_discovery(tx, id, read_url.as_deref(), &result))
            .await
            .map_err(unavailable)?;
        if !recorded {
            return Err(unavailable(
                "the CardDAV settings changed during discovery; discover again",
            ));
        }
        let addressbooks = if found.is_empty() {
            Vec::new()
        } else {
            let listed: Vec<(String, Option<String>)> = found
                .iter()
                .map(|b| (sync::href(&b.href), b.display_name.clone()))
                .collect();
            let stored = sync::store_addressbooks(
                &stores.cache,
                &stores.config,
                &self.inner.contacts.removing,
                id,
                listed,
            )
            .await
            .map_err(unavailable)?;
            executor::publish_head(stores).await;
            stored
        };
        if discovered.status == CarddavStatus::Ok {
            self.wake_contacts();
        }
        Ok(CarddavDiscovered {
            addressbooks,
            ..discovered
        })
    }
}

/// The ops endpoints' contacts half and the API's [`ContactService`].
impl<F: ConnectorFactory> Engine<F> {
    /// The contact op `op_id`; `None` when there is none.
    pub(crate) async fn contact_op_dto(&self, op_id: String) -> WriteResult<Option<OpDto>> {
        let op = self
            .inner
            .stores
            .config
            .read(move |c| carddav::load_op(c, &op_id))
            .await
            .map_err(WriteError::internal)?;
        Ok(op.as_ref().map(sqlite_contacts::op_dto))
    }

    /// The contact ops not done, by `status` as `GET /api/ops` filters.
    pub(crate) async fn contact_ops(&self, status: Option<OpStatusDto>) -> WriteResult<Vec<OpDto>> {
        let ops = self
            .inner
            .stores
            .config
            .read(|c| carddav::unsettled_ops(c, None))
            .await
            .map_err(WriteError::internal)?;
        Ok(ops
            .iter()
            .map(sqlite_contacts::op_dto)
            .filter(|op| status.is_none_or(|s| op.status == s))
            .collect())
    }

    /// Puts a failed contact op back in the queue; a conflicting edit is
    /// merged over the server copy it lost to, its own values winning (see
    /// [`executor::rebase_for_retry`]). A create whose UID is taken can
    /// only be discarded. `None` when no contact op has this id.
    pub(crate) async fn retry_contact_op(&self, op_id: String) -> WriteResult<Option<OpDto>> {
        let stores = &self.inner.stores;
        let id = op_id.clone();
        let retried = stores
            .config
            .write(move |tx| {
                let Some(mut op) = carddav::load_op(tx, &id)? else {
                    return Ok(None);
                };
                if op.state != OpState::Failed {
                    return Ok(Some(Err("only failed ops can be retried")));
                }
                if let Err(why) = executor::rebase_for_retry(&mut op) {
                    return Ok(Some(Err(why)));
                }
                carddav::save_op_state(tx, &op)?;
                Ok(Some(
                    carddav::retry_op(tx, &id)?.ok_or("the op was discarded"),
                ))
            })
            .await
            .map_err(WriteError::internal)?;
        let op = match retried {
            None => return Ok(None),
            Some(Err(why)) => return Err(WriteError::Conflict(why.to_owned())),
            Some(Ok(op)) => op,
        };
        executor::emit(stores, &op).await;
        self.inner.contacts.ops.notify_one();
        Ok(Some(sqlite_contacts::op_dto(&op)))
    }

    /// Drops a pending or failed contact op; its id stays used. `None`
    /// when no contact op has this id.
    pub(crate) async fn discard_contact_op(&self, op_id: String) -> WriteResult<Option<()>> {
        let stores = &self.inner.stores;
        let id = op_id.clone();
        let removed = stores
            .config
            .write(move |tx| {
                let Some(op) = carddav::load_op(tx, &id)? else {
                    return Ok(None);
                };
                Ok(Some(carddav::discard_op(tx, &id)?.ok_or(op)))
            })
            .await
            .map_err(WriteError::internal)?;
        match removed {
            None => Ok(None),
            Some(Err(_running)) => Err(WriteError::Conflict(
                "the op is running; try again".to_owned(),
            )),
            Some(Ok(op)) => {
                executor::emit(stores, &op).await;
                Ok(Some(()))
            }
        }
    }

    async fn submit_contact_writes(
        &self,
        writes: Vec<ContactWrite>,
    ) -> WriteResult<Vec<Submitted>> {
        let now = crate::executor::now_secs();
        let ops: Vec<ContactOp> = writes
            .into_iter()
            .map(|w| ContactOp {
                href: w.href,
                vcard: w.vcard,
                base_vcard: w.base_vcard,
                if_match: w.if_match,
                ..ContactOp::new(
                    w.op_id,
                    self.next_contact_op_seq(),
                    w.account,
                    w.addressbook_href,
                    w.uid,
                    match w.kind {
                        ContactWriteKind::Create => ContactOpKind::Create,
                        ContactWriteKind::Update => ContactOpKind::Update,
                        ContactWriteKind::Delete => ContactOpKind::Delete,
                    },
                    now,
                )
            })
            .collect();
        let stores = &self.inner.stores;
        let (inserted, head) = sqlite_contacts::queue(&stores.config, &stores.cache, ops.clone())
            .await
            .map_err(WriteError::internal)?;
        if let Some(head) = head {
            stores.feed.publish(head);
            self.inner.contacts.ops.notify_one();
        }
        ops.iter()
            .zip(inserted)
            .map(|(op, inserted)| match inserted {
                Inserted::Created => Ok(Submitted::Created(sqlite_contacts::op_dto(op))),
                Inserted::Existing(existing) => {
                    Ok(Submitted::Existing(sqlite_contacts::op_dto(&existing)))
                }
                Inserted::OtherDomain => Err(WriteError::Conflict(OP_ID_TAKEN.to_owned())),
            })
            .collect()
    }

    async fn existing_contact_op(&self, op_id: String) -> WriteResult<Option<OpDto>> {
        let found = self
            .inner
            .stores
            .config
            .read(move |c| {
                let op = carddav::load_op(c, &op_id)?;
                let seen = op.is_none()
                    && c.query_row("SELECT 1 FROM op_seen WHERE op_id = ?1", [&op_id], |_| {
                        Ok(())
                    })
                    .optional()?
                    .is_some();
                Ok((op, seen))
            })
            .await
            .map_err(WriteError::internal)?;
        match found {
            (Some(op), _) => Ok(Some(sqlite_contacts::op_dto(&op))),
            (None, true) => Err(WriteError::Conflict(OP_ID_TAKEN.to_owned())),
            (None, false) => Ok(None),
        }
    }

    async fn discovery_dto(
        &self,
        found: std::result::Result<CarddavDiscovered, ContactError>,
    ) -> std::result::Result<CarddavDiscoveryDto, CarddavError> {
        let found = found.map_err(|e| match e {
            ContactError::NoAccount => CarddavError::NoAccount,
            ContactError::HostMismatch => CarddavError::HostMismatch,
            e => CarddavError::Unavailable(e.to_string()),
        })?;
        let (prefs, defaults) = self
            .inner
            .stores
            .config
            .read(|c| {
                Ok((
                    carddav::addressbook_prefs(c)?,
                    carddav::default_addressbooks(c)?,
                ))
            })
            .await
            .map_err(|e| CarddavError::Unavailable(e.to_string()))?;
        Ok(CarddavDiscoveryDto {
            status: sqlite_contacts::status_dto(found.status),
            host: found.host,
            url: found.url,
            addressbooks: sqlite_contacts::addressbooks(&found.addressbooks, &prefs, &defaults),
            error: found.error,
        })
    }
}

/// Why an op id cannot be used for a contact op.
const OP_ID_TAKEN: &str = "the op id is used by another op";

impl<F: ConnectorFactory> ContactService for Engine<F> {
    fn discover(
        &self,
        account: AccountId,
    ) -> BoxFuture<std::result::Result<CarddavDiscoveryDto, CarddavError>> {
        let engine = self.clone();
        Box::pin(async move {
            let found = engine.discover_carddav(account, None).await;
            engine.discovery_dto(found).await
        })
    }

    fn confirm_host(
        &self,
        account: AccountId,
        host: String,
    ) -> BoxFuture<std::result::Result<CarddavDiscoveryDto, CarddavError>> {
        let engine = self.clone();
        Box::pin(async move {
            let found = engine.discover_carddav(account, Some(host)).await;
            engine.discovery_dto(found).await
        })
    }

    fn settings_changed(&self, account: AccountId) {
        self.contact_settings_changed(account);
    }

    fn submit(&self, writes: Vec<ContactWrite>) -> BoxFuture<WriteResult<Vec<Submitted>>> {
        let engine = self.clone();
        Box::pin(async move { engine.submit_contact_writes(writes).await })
    }

    fn existing(&self, op_id: String) -> BoxFuture<WriteResult<Option<OpDto>>> {
        let engine = self.clone();
        Box::pin(async move { engine.existing_contact_op(op_id).await })
    }
}
