//! CardDAV settings, discovery, the address book list and the contact
//! writes (contacts plan). Discovery and writes go through a
//! [`ContactService`] (the engine), which talks to the server and runs the
//! queued contact ops; the rest reads and writes the [`Store`].

use std::fmt;

use tagmail_core::AccountId;

use crate::api::{Api, Response};
use crate::contact_dto::CarddavDiscoveryDto;
use crate::ops_dto::OpDto;
use crate::routes::RouteId;
use crate::store::{BoxFuture, Store, StoreError};
use crate::writes::{Submitted, WriteResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CarddavError {
    NoAccount,
    /// `confirm-host` named a host discovery did not ask about.
    HostMismatch,
    Unavailable(String),
}

impl fmt::Display for CarddavError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CarddavError::NoAccount => f.write_str("no such account"),
            CarddavError::HostMismatch => f.write_str("discovery did not ask to confirm this host"),
            CarddavError::Unavailable(why) => write!(f, "contacts sync is unavailable: {why}"),
        }
    }
}

/// What a contact op does on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactWriteKind {
    /// PUT of a new resource with `If-None-Match: *`.
    Create,
    /// PUT over `if_match`.
    Update,
    /// DELETE over `if_match`.
    Delete,
}

/// One validated contact write for the engine to queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactWrite {
    pub op_id: String,
    pub account: AccountId,
    pub addressbook_href: String,
    /// The resource; `None` for a create, which picks `<uid>.vcf`.
    pub href: Option<String>,
    pub uid: String,
    pub kind: ContactWriteKind,
    /// The vCard to write; `None` for a delete.
    pub vcard: Option<String>,
    /// The vCard the write was made over, which a 412 merges against.
    pub base_vcard: Option<String>,
    pub if_match: Option<String>,
}

/// The engine's contacts side as the API sees it.
pub trait ContactService: Send + Sync + 'static {
    /// Discovers the account's CardDAV server from its settings and stores
    /// the outcome. Network failures are reported in the result.
    fn discover(&self, account: AccountId) -> BoxFuture<Result<CarddavDiscoveryDto, CarddavError>>;

    /// Records `host`, which discovery asked to confirm, then discovers
    /// again.
    fn confirm_host(
        &self,
        account: AccountId,
        host: String,
    ) -> BoxFuture<Result<CarddavDiscoveryDto, CarddavError>>;

    /// Called after the settings were saved: syncs again.
    fn settings_changed(&self, account: AccountId);

    /// Queues `writes` in order, idempotently by op id, and runs them
    /// soon; one answer per write.
    fn submit(&self, writes: Vec<ContactWrite>) -> BoxFuture<WriteResult<Vec<Submitted>>>;

    /// The contact op `op_id` names if it was submitted before; a conflict
    /// when a mail or calendar op used it.
    fn existing(&self, op_id: String) -> BoxFuture<WriteResult<Option<OpDto>>>;
}

pub(crate) fn feature_disabled() -> Response {
    Response::error(404, "feature_disabled", "contacts support is not built in")
}

fn contacts_unavailable() -> Response {
    Response::error(
        503,
        "engine_unavailable",
        "no sync engine is running; contacts cannot be written",
    )
}

impl<S: Store> Api<S> {
    /// The engine's contacts side: `404 feature_disabled` in a build
    /// without contacts, `503` without an engine.
    pub(crate) fn contact_service(&self) -> Result<&dyn ContactService, Response> {
        if !cfg!(feature = "contacts") {
            return Err(feature_disabled());
        }
        self.contacts.as_deref().ok_or_else(contacts_unavailable)
    }

    /// Serves CardDAV settings and contact writes through `contacts`;
    /// without it they answer `503`.
    pub fn with_contacts(mut self, contacts: std::sync::Arc<dyn ContactService>) -> Api<S> {
        self.contacts = Some(contacts);
        self
    }

    #[cfg(not(feature = "contacts"))]
    pub(crate) async fn carddav_route(
        &self,
        _route: RouteId,
        _params: &[&str],
        _body: &[u8],
    ) -> Result<Response, StoreError> {
        Ok(feature_disabled())
    }

    #[cfg(feature = "contacts")]
    pub(crate) async fn carddav_route(
        &self,
        route: RouteId,
        params: &[&str],
        body: &[u8],
    ) -> Result<Response, StoreError> {
        let served = match route {
            RouteId::CarddavSettings => self.carddav_settings(params[0]).await,
            RouteId::UpdateCarddavSettings => self.update_carddav_settings(params[0], body).await,
            RouteId::DiscoverCarddav => self.discover_carddav(params[0]).await,
            RouteId::ConfirmCarddavHost => self.confirm_carddav_host(params[0], body).await,
            RouteId::AddressBooks => self.list_addressbooks().await,
            RouteId::UpdateAddressBook => self.update_addressbook(body).await,
            _ => unreachable!("not a CardDAV route: {route:?}"),
        };
        match served {
            Err(e) if e.is::<crate::store::FeatureDisabled>() => Ok(feature_disabled()),
            other => other,
        }
    }
}

#[cfg(feature = "contacts")]
mod handlers {
    use tagmail_core::AccountId;

    use crate::api::{
        Api, Checked, Response, bad_request, check_password, check_username, invalid, no_account,
    };
    use crate::calendar_dto::ConfirmHostDto;
    use crate::compose::parse_row_id;
    use crate::contact_dto::{
        AddressBookPatchDto, AddressBooksDto, CarddavSettingsDto, CarddavSettingsInputDto,
    };
    use crate::dav_input::{MAX_HREF_LEN, check_text, check_url, confirmable_host};
    use crate::store::{AddressBookPatch, CarddavSettingsUpdate, Store, StoreError};

    use super::CarddavError;

    fn carddav_error(e: CarddavError) -> Response {
        match e {
            CarddavError::NoAccount => no_account(),
            CarddavError::HostMismatch => invalid("host", e.to_string()),
            CarddavError::Unavailable(_) => Response::error(503, "unavailable", e.to_string()),
        }
    }

    fn validate(
        dto: CarddavSettingsInputDto,
        stored: &CarddavSettingsDto,
    ) -> Checked<CarddavSettingsUpdate> {
        let url = dto
            .url
            .filter(|u| !u.trim().is_empty())
            .map(|u| check_url(u, dto.allow_insecure))
            .transpose()?;
        let username = dto.username.map(check_username).transpose()?;
        let password = dto.password.map(check_password).transpose()?;
        if username.is_none() && password.is_some() {
            return Err(invalid("username", "a password needs a username"));
        }
        let keeps_password = username.is_some() && password.is_none();
        let same_login = stored.has_password && stored.username == username && stored.url == url;
        if keeps_password && !same_login {
            return Err(invalid(
                "password",
                "enter the password for a new username or server",
            ));
        }
        Ok(CarddavSettingsUpdate {
            url,
            username,
            password,
            allow_insecure: dto.allow_insecure,
            default_addressbook_href: check_text(
                "defaultAddressbookHref",
                dto.default_addressbook_href,
                MAX_HREF_LEN,
            )?,
        })
    }

    impl<S: Store> Api<S> {
        pub(super) async fn carddav_settings(&self, id: &str) -> Result<Response, StoreError> {
            let Some(id) = parse_row_id(id).map(AccountId) else {
                return Ok(no_account());
            };
            Ok(match self.store.carddav_settings(id).await? {
                Some(settings) => Response::json(200, &settings),
                None => no_account(),
            })
        }

        pub(super) async fn update_carddav_settings(
            &self,
            id: &str,
            body: &[u8],
        ) -> Result<Response, StoreError> {
            let Some(id) = parse_row_id(id).map(AccountId) else {
                return Ok(no_account());
            };
            let dto: CarddavSettingsInputDto = match serde_json::from_slice(body) {
                Ok(dto) => dto,
                Err(e) => return Ok(bad_request(format!("invalid CardDAV settings JSON: {e}"))),
            };
            let Some(stored) = self.store.carddav_settings(id).await? else {
                return Ok(no_account());
            };
            let update = match validate(dto, &stored) {
                Ok(update) => update,
                Err(resp) => return Ok(resp),
            };
            let Some(saved) = self.store.save_carddav_settings(id, update).await? else {
                return Ok(no_account());
            };
            tracing::info!(account = id.0, "CardDAV settings saved");
            if let Some(contacts) = &self.contacts {
                contacts.settings_changed(id);
            }
            Ok(Response::json(200, &saved))
        }

        pub(super) async fn discover_carddav(&self, id: &str) -> Result<Response, StoreError> {
            let service = match self.contact_service() {
                Ok(s) => s,
                Err(resp) => return Ok(resp),
            };
            let Some(id) = parse_row_id(id).map(AccountId) else {
                return Ok(no_account());
            };
            Ok(match service.discover(id).await {
                Ok(dto) => Response::json(200, &dto),
                Err(e) => carddav_error(e),
            })
        }

        pub(super) async fn confirm_carddav_host(
            &self,
            id: &str,
            body: &[u8],
        ) -> Result<Response, StoreError> {
            let service = match self.contact_service() {
                Ok(s) => s,
                Err(resp) => return Ok(resp),
            };
            let Some(id) = parse_row_id(id).map(AccountId) else {
                return Ok(no_account());
            };
            let dto: ConfirmHostDto = match serde_json::from_slice(body) {
                Ok(dto) => dto,
                Err(e) => return Ok(bad_request(format!("invalid confirm-host JSON: {e}"))),
            };
            let host = dto.host.trim().to_lowercase();
            if !confirmable_host(&host) {
                return Ok(invalid("host", "not a host name or IP address"));
            }
            Ok(match service.confirm_host(id, host).await {
                Ok(dto) => Response::json(200, &dto),
                Err(e) => carddav_error(e),
            })
        }

        pub(super) async fn list_addressbooks(&self) -> Result<Response, StoreError> {
            let addressbooks = self.store.addressbooks().await?;
            Ok(Response::json(200, &AddressBooksDto { addressbooks }))
        }

        pub(super) async fn update_addressbook(&self, body: &[u8]) -> Result<Response, StoreError> {
            let dto: AddressBookPatchDto = match serde_json::from_slice(body) {
                Ok(dto) => dto,
                Err(e) => return Ok(bad_request(format!("invalid address book JSON: {e}"))),
            };
            let patch = AddressBookPatch {
                account: AccountId(dto.account_id),
                href: dto.href,
                visible: dto.visible,
                default: dto.default,
                sort: dto.sort,
            };
            Ok(match self.store.update_addressbook(patch).await? {
                Some(book) => Response::json(200, &book),
                None => Response::error(404, "not_found", "no such address book"),
            })
        }
    }
}
