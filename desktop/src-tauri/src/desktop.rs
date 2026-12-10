//! The paired desktop: pairing, the device token, settings and the replica
//! that keeps a local copy of the server in sync.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use serde_json::Value;
use tagmail_api_core::api::{self, offline_error};
use tagmail_api_core::auth_dto::{DevicePatchDto, DeviceTokenDto};
use tagmail_api_core::desktop_dto::{
    DesktopPhaseDto, DesktopSettingsDto, DesktopSettingsPatchDto, DesktopStatusDto,
    UpdateRequiredDto,
};
use tagmail_api_core::dto::{ApiErrorDto, ChangeDto, ChangeOpDto, EntityDto};
use tagmail_api_core::events::EventSource;
use tagmail_api_core::sqlite_store::SqliteStore;
use tagmail_replica::client::{REQUEST_TIMEOUT, is_secure};
use tagmail_replica::durable::FROM_OTHER_SERVER;
use tagmail_replica::{
    Binding, ClientError, Durable, Layout, Phase, Replica, ReplicaEvent, Router, ServerClient,
};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use url::Url;

use crate::backend::{Backend, EventStore};
use crate::events::{Emit, RESET};
use crate::notify::{self, ReminderAction};
use crate::settings;
use crate::token::{FILE_WARNING, TokenStore};

pub const STATUS: &str = "desktop:status";
pub const UPDATE_REQUIRED: &str = "desktop:update-required";
const SERVER_KEY: &str = "server_url";
const DEVICE_NAME_KEY: &str = "device_name";
const DEVICE_ID_KEY: &str = "device_id";
const TOKEN_FILE: &str = "device-token";
const EVENT_BUFFER: usize = 64;
const MAX_DEVICE_NAME: usize = 100;
#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
const INSECURE_SERVER: &str =
    "an https address, e.g. https://mail.example.com (plain http only for localhost)";
pub const INSECURE_WARNING: &str = "The stored server address uses plain http, so this device \
     stopped syncing with it. Pair again with an https address.";
pub const NOT_REVOKED: &str = "The server could not be asked to revoke this device's access. \
     Revoke it on the Devices page of the web app.";

struct Running {
    replica: Arc<Replica>,
    router: Router,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

pub struct Desktop {
    me: Weak<Desktop>,
    layout: Layout,
    durable: Durable,
    tokens: TokenStore,
    emit: Arc<dyn Emit>,
    settings: Mutex<DesktopSettingsDto>,
    running: Mutex<Option<Running>>,
    events: broadcast::Sender<ReplicaEvent>,
    last_sync: AtomicI64,
    insecure_server: AtomicBool,
    rebound: Mutex<Option<String>>,
    changed: watch::Sender<u64>,
    settings_tx: watch::Sender<DesktopSettingsDto>,
    /// This device's id on the server, once known.
    device_id: Mutex<Option<i64>>,
    /// The server has this run's reminders setting.
    device_synced: AtomicBool,
    /// One reminders PATCH at a time, so the last one sent is the newest.
    device_sending: tokio::sync::Mutex<()>,
}

const QUARANTINED: &str = "SELECT \
     (SELECT count(*) FROM intent WHERE state = 'failed' AND error = ?1) \
     + (SELECT count(*) FROM outbox WHERE state = 'failed' AND error = ?1) \
     + (SELECT count(*) FROM draft WHERE other_server = 1)";

const UNREAD_INBOX: &str = "SELECT count(DISTINCT t.id) FROM thread t \
     JOIN thread_mailbox tm ON tm.thread_id = t.id \
     JOIN mailbox mb ON mb.id = tm.mailbox_id \
     WHERE mb.name = 'INBOX' COLLATE NOCASE AND t.unread_count > 0 AND t.merged_into IS NULL";

fn json(value: &impl serde::Serialize) -> Value {
    serde_json::to_value(value).expect("DTOs serialize infallibly")
}

fn invalid(field: &str, message: &str) -> api::Response {
    api::Response::json(
        422,
        &ApiErrorDto {
            error: "invalid".to_owned(),
            message: message.to_owned(),
            field: Some(field.to_owned()),
        },
    )
}

fn internal(e: impl std::fmt::Display) -> api::Response {
    tracing::error!(error = %e, "desktop failure");
    api::Response::error(500, "internal", "internal error")
}

/// Creates `dir` readable by the user only.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(PRIVATE_DIR_MODE)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(PRIVATE_DIR_MODE))
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir)
}

/// The name the server lists this device under.
pub fn device_name() -> String {
    let name = ["COMPUTERNAME", "HOSTNAME"]
        .into_iter()
        .find_map(|k| std::env::var(k).ok())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|n| {
            n.trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_DEVICE_NAME)
                .collect::<String>()
        })
        .filter(|n| !n.is_empty());
    name.unwrap_or_else(|| "Tagmail desktop".to_owned())
}

fn host_label(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// Plain http only reaches this machine; anything else needs https.
pub fn server_url(raw: &str) -> Option<Url> {
    Url::parse(raw.trim()).ok().filter(is_secure)
}

impl Desktop {
    /// Opens the durable store under `data_dir` and resumes syncing when a
    /// pairing is stored. `keychain: false` keeps the token in the file.
    pub async fn open(
        data_dir: &Path,
        keychain: bool,
        emit: Arc<dyn Emit>,
    ) -> tagmail_replica::Result<Arc<Desktop>> {
        let dir = data_dir.to_owned();
        let layout = Layout::new(&dir);
        let durable_path = layout.durable();
        let (durable, settings, device_id) = tokio::task::spawn_blocking(move || {
            private_dir(&dir)?;
            let durable = Durable::open(&durable_path)?;
            let settings = settings::load(&durable)?;
            let device_id = durable.meta(DEVICE_ID_KEY)?.and_then(|v| v.parse().ok());
            Ok::<_, tagmail_replica::Error>((durable, settings, device_id))
        })
        .await
        .expect("opening the durable store does not panic")?;
        let desktop = Arc::new_cyclic(|me| Desktop {
            me: me.clone(),
            layout,
            durable,
            tokens: TokenStore::new(data_dir.join(TOKEN_FILE), keychain),
            emit,
            settings_tx: watch::Sender::new(settings.clone()),
            settings: Mutex::new(settings),
            changed: watch::Sender::new(0),
            running: Mutex::new(None),
            events: broadcast::channel(EVENT_BUFFER).0,
            last_sync: AtomicI64::new(0),
            insecure_server: AtomicBool::new(false),
            rebound: Mutex::new(None),
            device_id: Mutex::new(device_id),
            device_synced: AtomicBool::new(false),
            device_sending: tokio::sync::Mutex::new(()),
        });
        let server = desktop.stored_server()?;
        let token = desktop.tokens.load().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "reading the device token failed");
            None
        });
        if let (Some(server), Some(token)) = (server, token) {
            desktop.start(&server, token).await?;
        }
        Ok(desktop)
    }

    /// New mail, write and replace events of whichever replica runs.
    pub fn subscribe(&self) -> broadcast::Receiver<ReplicaEvent> {
        self.events.subscribe()
    }

    /// Bumped whenever local mail may have changed (pulls, local writes,
    /// a new replica), e.g. to recount the tray's unread number.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub fn settings_changes(&self) -> watch::Receiver<DesktopSettingsDto> {
        self.settings_tx.subscribe()
    }

    /// Unread INBOX conversations of the local replica.
    pub async fn unread_inbox(&self) -> Option<i64> {
        let store = self.replica()?.store()?;
        store
            .cache()
            .read(|c| Ok(c.query_row(UNREAD_INBOX, [], |r| r.get(0))?))
            .await
            .map_err(|e| tracing::warn!(error = %e, "counting unread mail failed"))
            .ok()
    }

    /// What the `reminder` changes among `writes` do on this device:
    /// nothing shows while notifications or reminders are off here.
    pub async fn reminders(&self, writes: &[ChangeDto]) -> Vec<ReminderAction> {
        let of_reminders = || writes.iter().filter(|c| c.entity == EntityDto::Reminder);
        if of_reminders().next().is_none() {
            return Vec::new();
        }
        let settings = self.settings();
        let due = of_reminders().any(|c| c.op == ChangeOpDto::Upsert);
        let device = if due && settings.notify && settings.reminders {
            self.device_id().await
        } else {
            None
        };
        notify::reminders(
            writes,
            device,
            tagmail_replica::sync::now(),
            settings.notify_content,
        )
    }

    /// This device's id on the server: stored at pairing, else asked once.
    async fn device_id(&self) -> Option<i64> {
        if let Some(id) = *self.lock_device_id() {
            return Some(id);
        }
        let replica = self.replica()?;
        let id = match replica.client().get_json::<Value>("api/auth/session").await {
            Ok(auth) => auth["deviceId"].as_i64(),
            Err(e) => {
                tracing::warn!(error = %e, "asking the server for this device's id failed");
                None
            }
        }?;
        self.remember_device(id);
        Some(id)
    }

    fn lock_device_id(&self) -> std::sync::MutexGuard<'_, Option<i64>> {
        self.device_id.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn remember_device(&self, id: i64) {
        *self.lock_device_id() = Some(id);
        if let Err(e) = self.durable.set_meta(DEVICE_ID_KEY, &id.to_string()) {
            tracing::warn!(error = %e, "saving the device id failed");
        }
    }

    /// Sends this device's reminders setting to the server, once per run
    /// unless it changes; a failure is tried again on the next connect.
    fn sync_device(&self, force: bool) {
        if !force && self.device_synced.swap(true, Ordering::AcqRel) {
            return;
        }
        self.device_synced.store(true, Ordering::Release);
        let me = self.arc();
        tokio::spawn(async move {
            let _sending = me.device_sending.lock().await;
            let Some(replica) = me.replica() else { return };
            let Some(id) = me.device_id().await else {
                me.device_synced.store(false, Ordering::Release);
                return;
            };
            loop {
                let reminders = me.settings().reminders;
                let sent = match replica
                    .client()
                    .request(reqwest::Method::PATCH, &format!("api/devices/{id}"))
                {
                    Ok(builder) => {
                        let builder = builder.timeout(REQUEST_TIMEOUT).json(&DevicePatchDto {
                            reminders: Some(reminders),
                        });
                        replica.client().send(builder).await.map(drop)
                    }
                    Err(e) => Err(e),
                };
                if let Err(e) = sent {
                    tracing::warn!(error = %e, "sending the reminders setting failed");
                    me.device_synced.store(false, Ordering::Release);
                    return;
                }
                if me.settings().reminders == reminders {
                    return;
                }
            }
        });
    }

    /// Forwards a request the server answers, e.g. reminder settings.
    async fn forward_to_server(
        &self,
        method: reqwest::Method,
        path: &str,
        body: &[u8],
    ) -> api::Response {
        let Some(replica) = self.replica() else {
            return unpaired();
        };
        let client = replica.client();
        let builder = match client.request(method, path.trim_start_matches('/')) {
            Ok(builder) => builder.timeout(REQUEST_TIMEOUT),
            Err(e) => return internal(e),
        };
        let builder = if body.is_empty() {
            builder
        } else {
            builder
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_vec())
        };
        match client.exchange(builder).await {
            Ok((status, content_type, body)) => api::Response {
                status,
                headers: vec![
                    (
                        "content-type",
                        content_type.unwrap_or_else(|| "application/json".to_owned()),
                    ),
                    ("cache-control", "no-store".to_owned()),
                ],
                body,
            },
            Err(_) => offline_error("the server is not reachable"),
        }
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub fn replica(&self) -> Option<Arc<Replica>> {
        self.lock_running().as_ref().map(|r| Arc::clone(&r.replica))
    }

    fn arc(&self) -> Arc<Desktop> {
        self.me
            .upgrade()
            .expect("a Desktop is only used through its Arc")
    }

    fn lock_running(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_rebound(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.rebound.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Binds the durable rows to `server` and words what stays behind when
    /// they were written for another one.
    fn bind(&self, server: &Url) -> tagmail_replica::Result<Option<String>> {
        let previous = self
            .durable
            .bound_server()?
            .and_then(|raw| Url::parse(&raw).ok());
        if self.durable.bind_server(server)? == Binding::Bound {
            return Ok(None);
        }
        let unsent: i64 = self
            .durable
            .conn()
            .query_row(QUARANTINED, [FROM_OTHER_SERVER], |r| r.get(0))?;
        let old = previous.map_or_else(|| "the previous server".to_owned(), |u| host_label(&u));
        Ok((unsent > 0).then(|| {
            let (changes, stay, are) = if unsent == 1 {
                ("change", "stays", "is")
            } else {
                ("changes", "stay", "are")
            };
            format!(
                "{unsent} unsent {changes} for {old} {stay} on this device and {are} not sent to {}.",
                host_label(server)
            )
        }))
    }

    fn lock_settings(&self) -> std::sync::MutexGuard<'_, DesktopSettingsDto> {
        self.settings.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stored_server(&self) -> tagmail_replica::Result<Option<Url>> {
        let raw = self.durable.meta(SERVER_KEY)?.unwrap_or_default();
        let url = server_url(&raw);
        self.insecure_server
            .store(url.is_none() && !raw.is_empty(), Ordering::Relaxed);
        Ok(url)
    }

    async fn start(self: &Arc<Self>, server: &Url, token: String) -> tagmail_replica::Result<()> {
        let client = ServerClient::new(server, Some(token))?;
        let replica_settings = settings::replica_settings(&self.lock_settings());
        let replica = Replica::open(self.layout.clone(), client, replica_settings).await?;
        let (stop, stop_rx) = watch::channel(false);
        let task = tokio::spawn(Arc::clone(&replica).run(stop_rx));
        tokio::spawn(watch_replica(
            Arc::downgrade(self),
            Arc::clone(&replica),
            stop.subscribe(),
        ));
        let router = Router::new(Arc::clone(&replica));
        self.device_synced.store(false, Ordering::Release);
        let old = self.lock_running().replace(Running {
            replica,
            router,
            stop,
            task,
        });
        if let Some(old) = old {
            let _ = old.stop.send(true);
        }
        Ok(())
    }

    /// Returns once the old replica stopped syncing and flushing.
    async fn stop(&self) {
        let old = self.lock_running().take();
        if let Some(old) = old {
            let _ = old.stop.send(true);
            if let Err(e) = old.task.await {
                tracing::warn!(error = %e, "the replica task failed");
            }
        }
        self.bump();
    }

    fn synced(&self) {
        self.last_sync
            .store(tagmail_replica::sync::now(), Ordering::Relaxed);
    }

    fn publish_status(&self) {
        let status = json(&self.status());
        #[cfg(feature = "test-hooks")]
        println!("DESKTOP_STATUS {status}");
        self.emit.emit(STATUS, status);
    }

    async fn exchange(server: &Url, code: &str) -> Result<DeviceTokenDto, api::Response> {
        let client = ServerClient::new(server, None).map_err(|e| match e {
            ClientError::Insecure(_) => invalid("server", INSECURE_SERVER),
            other => internal(other),
        })?;
        let request = client
            .request(reqwest::Method::POST, "api/pairing/exchange")
            .map_err(internal)?
            .timeout(REQUEST_TIMEOUT)
            .header("x-requested-with", "tagmail")
            .json(&serde_json::json!({ "code": code, "name": device_name() }));
        let resp = client.send(request).await.map_err(|e| match e {
            ClientError::Offline(_) => offline_error("Could not reach the server"),
            ClientError::Api { status, body } if status != 401 => {
                api::Response::json(status, &body)
            }
            ClientError::Status { status } if (300..400).contains(&status) => api::Response::error(
                502,
                "server_redirect",
                "The server redirected the request, probably to a login page. \
                 Let /api through your reverse proxy without a login.",
            ),
            ClientError::Unauthorized | ClientError::Api { .. } | ClientError::Status { .. } => {
                api::Response::error(400, "invalid_code", "That code is wrong or expired")
            }
            other => internal(other),
        })?;
        resp.json::<DeviceTokenDto>().await.map_err(internal)
    }

    /// Revokes the stored device token on the stored server, as that device
    /// (`POST /api/auth/logout`); `false` when a token is left that the
    /// server may still accept.
    async fn revoke_stored(&self) -> bool {
        let token = match self.tokens.load() {
            Ok(Some(token)) => token,
            Ok(None) => return true,
            Err(e) => {
                tracing::warn!(error = %e, "reading the device token to revoke it failed");
                return false;
            }
        };
        let server = match self.stored_server() {
            Ok(Some(server)) => server,
            Ok(None) => {
                tracing::warn!("no usable server address to revoke the device token on");
                return false;
            }
            Err(e) => {
                tracing::warn!(error = %e, "reading the server address failed");
                return false;
            }
        };
        let revoked = async {
            let client = ServerClient::new(&server, Some(token))?;
            let request = client
                .request(reqwest::Method::POST, "api/auth/logout")?
                .timeout(REQUEST_TIMEOUT);
            client.send(request).await
        };
        match revoked.await {
            // Unauthorized: the server already refuses the token.
            Ok(_) | Err(ClientError::Unauthorized) => true,
            Err(e) => {
                tracing::warn!(error = %e, %server, "revoking the device token failed");
                false
            }
        }
    }
}

/// Mirrors a replica's phase into `desktop:status`, notes when it applied
/// server changes and forwards its events, until it is stopped.
async fn watch_replica(
    desktop: Weak<Desktop>,
    replica: Arc<Replica>,
    mut stop: watch::Receiver<bool>,
) {
    let mut phase = replica.phase();
    let mut events = replica.subscribe();
    let mut head = replica.feed().subscribe();
    drop(replica);
    loop {
        tokio::select! {
            changed = phase.changed() => {
                if changed.is_err() {
                    return;
                }
                let current = phase.borrow_and_update().clone();
                let Some(desktop) = desktop.upgrade() else { return };
                match current {
                    Phase::UpdateRequired { server, min_client } => desktop
                        .emit
                        .emit(UPDATE_REQUIRED, json(&UpdateRequiredDto { server, min_client })),
                    Phase::Live => {
                        desktop.synced();
                        desktop.sync_device(false);
                    }
                    _ => {}
                }
                desktop.publish_status();
            }
            changed = head.changed() => {
                if changed.is_err() {
                    return;
                }
                head.borrow_and_update();
                let Some(desktop) = desktop.upgrade() else { return };
                desktop.synced();
                desktop.bump();
            }
            event = events.recv() => {
                let Some(desktop) = desktop.upgrade() else { return };
                match event {
                    Ok(event) => {
                        if matches!(event, ReplicaEvent::Replaced) {
                            desktop.emit.emit(RESET, json(&api::gone_error()));
                            desktop.publish_status();
                            desktop.bump();
                        }
                        let _ = desktop.events.send(event);
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(missed = n, "replica events lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
            _ = stop.wait_for(|s| *s) => return,
        }
    }
}

fn phase_dto(phase: &Phase, bootstrapped: bool) -> DesktopPhaseDto {
    let downloading = DesktopPhaseDto::Bootstrapping { done: 0, total: 0 };
    match phase {
        Phase::Bootstrapping { records } => DesktopPhaseDto::Bootstrapping {
            done: *records,
            total: 0,
        },
        Phase::Starting | Phase::Offline | Phase::Live if !bootstrapped => downloading,
        Phase::Starting | Phase::Offline | Phase::Live => DesktopPhaseDto::Live,
        Phase::UpdateRequired { server, min_client } => DesktopPhaseDto::UpdateRequired {
            server: *server,
            min_client: *min_client,
        },
        Phase::Unpaired => DesktopPhaseDto::Unpaired,
    }
}

impl Backend for Desktop {
    type Store = SqliteStore;

    async fn forward(&self, method: reqwest::Method, path: &str, body: &[u8]) -> api::Response {
        self.forward_to_server(method, path, body).await
    }

    async fn handle_api(&self, req: api::Request<'_>, content_type: Option<&str>) -> api::Response {
        let router = self.lock_running().as_ref().map(|r| r.router.clone());
        let Some(router) = router else {
            return unpaired();
        };
        if *router.replica().phase().borrow() == Phase::Unpaired {
            return unpaired();
        }
        router.handle(req, content_type).await
    }

    fn events(&self) -> Option<EventStore<SqliteStore>> {
        let replica = self.replica()?;
        let source: Arc<dyn EventSource> = replica.feed().clone();
        Some((replica.store()?, source))
    }

    fn paired(&self) -> bool {
        self.replica()
            .is_some_and(|r| *r.phase().borrow() != Phase::Unpaired)
    }

    fn status(&self) -> DesktopStatusDto {
        let mut warnings = Vec::new();
        if self.tokens.in_file() {
            warnings.push(FILE_WARNING.to_owned());
        }
        if self.insecure_server.load(Ordering::Relaxed) {
            warnings.push(INSECURE_WARNING.to_owned());
        }
        warnings.extend(self.lock_rebound().clone());
        let Some(replica) = self.replica() else {
            return DesktopStatusDto {
                paired: false,
                server: None,
                client_version: env!("CARGO_PKG_VERSION").to_owned(),
                server_version: None,
                online: false,
                phase: DesktopPhaseDto::Unpaired,
                last_sync: None,
                warnings,
            };
        };
        let phase = phase_dto(&replica.phase().borrow(), replica.store().is_some());
        DesktopStatusDto {
            paired: phase != DesktopPhaseDto::Unpaired,
            server: Some(
                replica
                    .client()
                    .server()
                    .as_str()
                    .trim_end_matches('/')
                    .to_owned(),
            ),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
            server_version: replica.server_version(),
            online: replica.client().is_online(),
            phase,
            last_sync: Some(self.last_sync.load(Ordering::Relaxed)).filter(|t| *t > 0),
            warnings,
        }
    }

    async fn pair(&self, server: String, code: String) -> Result<DesktopStatusDto, api::Response> {
        let Some(url) = server_url(&server) else {
            return Err(invalid("server", INSECURE_SERVER));
        };
        let code = code.trim();
        if code.is_empty() {
            return Err(invalid("code", "enter the pairing code"));
        }
        let token = Desktop::exchange(&url, code).await?;
        let previous = self.stored_server().map_err(internal)?;
        self.stop().await;
        // The old token is replaced below; best effort, failures are logged.
        self.revoke_stored().await;
        if previous.as_ref() != Some(&url) {
            self.layout.discard().map_err(internal)?;
        }
        self.insecure_server.store(false, Ordering::Relaxed);
        *self.lock_rebound() = self.bind(&url).map_err(internal)?;
        self.tokens.save(&token.token).map_err(internal)?;
        self.durable
            .set_meta(SERVER_KEY, url.as_str())
            .map_err(internal)?;
        self.durable
            .set_meta(DEVICE_NAME_KEY, &device_name())
            .map_err(internal)?;
        self.remember_device(token.device_id);
        let me = self.arc();
        me.start(&url, token.token).await.map_err(internal)?;
        self.publish_status();
        Ok(self.status())
    }

    async fn unpair(&self) -> Result<(), api::Response> {
        self.stop().await;
        let revoked = self.revoke_stored().await;
        let deleted = self.tokens.delete();
        if let Err(e) = self.durable.set_meta(SERVER_KEY, "") {
            tracing::warn!(error = %e, "forgetting the server failed");
        }
        self.insecure_server.store(false, Ordering::Relaxed);
        *self.lock_rebound() = None;
        *self.lock_device_id() = None;
        if let Err(e) = self.durable.set_meta(DEVICE_ID_KEY, "") {
            tracing::warn!(error = %e, "forgetting the device id failed");
        }
        if let Err(e) = self.layout.discard() {
            tracing::warn!(error = %e, "removing the replica failed");
        }
        self.publish_status();
        match deleted {
            Ok(()) if revoked => Ok(()),
            Ok(()) => Err(api::Response::error(
                502,
                "not_revoked",
                format!(
                    "This device is disconnected, but its access is not revoked. {NOT_REVOKED}"
                ),
            )),
            Err(e) => {
                tracing::error!(error = %e, "removing the device token failed");
                let server = if revoked {
                    "The server no longer accepts it."
                } else {
                    NOT_REVOKED
                };
                Err(api::Response::error(
                    500,
                    "token_not_removed",
                    format!(
                        "The device token could not be removed from this computer ({e}). {server}"
                    ),
                ))
            }
        }
    }

    fn settings(&self) -> DesktopSettingsDto {
        self.lock_settings().clone()
    }

    fn update_settings(
        &self,
        patch: DesktopSettingsPatchDto,
    ) -> Result<DesktopSettingsDto, api::Response> {
        let mut current = self.lock_settings();
        let next = settings::apply(&current, patch)?;
        settings::save(&self.durable, &next).map_err(internal)?;
        if let Some(replica) = self.replica() {
            replica.set_settings(settings::replica_settings(&next));
        }
        let reminders_changed = current.reminders != next.reminders;
        *current = next.clone();
        drop(current);
        self.settings_tx.send_replace(next.clone());
        if reminders_changed {
            self.sync_device(true);
        }
        Ok(next)
    }
}

fn unpaired() -> api::Response {
    api::Response::error(401, "unpaired", "pair this device with your server")
}

#[cfg(test)]
mod tests {
    use super::server_url;

    #[test]
    fn plain_http_only_reaches_loopback() {
        for ok in [
            "https://mail.example.com",
            "https://192.0.2.1:8443/",
            "http://localhost:8080",
            "http://LOCALHOST",
            "http://127.0.0.1:3000",
            "http://127.8.9.10",
            "http://[::1]:8080",
        ] {
            assert!(server_url(ok).is_some(), "{ok}");
        }
        for refused in [
            "http://mail.example.com",
            "http://192.168.1.10",
            "http://10.0.0.1",
            "http://[::ffff:127.0.0.1]",
            "http://localhost.example.com",
            "http://localhost.",
            "ftp://localhost",
            "file:///etc/passwd",
            "https://",
        ] {
            assert!(server_url(refused).is_none(), "{refused}");
        }
    }
}
