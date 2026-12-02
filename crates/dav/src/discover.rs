use std::future::Future;
use std::pin::Pin;

use reqwest::StatusCode;
use url::Url;

use crate::client::{Client, Depth, MAX_SMALL_BODY_BYTES, Req, read_limited};
use crate::env::DiscoveryEnv;
use crate::error::{DavError, Result};
use crate::host::{host_allowed, parent_domain, url_host};
use crate::href::normalize_href;
use crate::model::{
    ClientOptions, DiscoveredAccount, DiscoveredAddressBooks, Discovery, DiscoveryTarget,
    Scheduling,
};
use crate::xml;

const AUTO_SCHEDULE: &str = "calendar-auto-schedule";

type Explored<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// What differs between CalDAV and CardDAV discovery (RFC 6764).
trait Protocol: Sync {
    type Found;
    /// `.well-known/<service>`.
    const WELL_KNOWN: &'static str;
    /// The `DAV` header token a server of this kind sends.
    const ACCESS: &'static str;
    const NAME: &'static str;

    fn explore<'a>(
        &'a self,
        client: &'a Client,
        host: String,
        context: Url,
    ) -> Explored<'a, Self::Found>;
}

struct CalDav;

impl Protocol for CalDav {
    type Found = DiscoveredAccount;
    const WELL_KNOWN: &'static str = ".well-known/caldav";
    const ACCESS: &'static str = "calendar-access";
    const NAME: &'static str = "CalDAV";

    fn explore<'a>(
        &'a self,
        client: &'a Client,
        host: String,
        context: Url,
    ) -> Explored<'a, DiscoveredAccount> {
        Box::pin(explore(client, host, context))
    }
}

struct CardDav;

impl Protocol for CardDav {
    type Found = DiscoveredAddressBooks;
    const WELL_KNOWN: &'static str = ".well-known/carddav";
    const ACCESS: &'static str = "addressbook";
    const NAME: &'static str = "CardDAV";

    fn explore<'a>(
        &'a self,
        client: &'a Client,
        host: String,
        context: Url,
    ) -> Explored<'a, DiscoveredAddressBooks> {
        Box::pin(explore_addressbooks(client, host, context))
    }
}

/// Finds the account's CalDAV server: the manual URL (then the well-known
/// path on its host) when the owner gave one, else `.well-known/caldav` on the mail domain, the IMAP host and
/// its parent domain. Probes are unauthenticated; credentials are only sent
/// once the server's registrable domain matches the IMAP host's or a
/// confirmed host.
pub async fn discover(
    target: DiscoveryTarget<'_>,
    options: &ClientOptions,
    env: &DiscoveryEnv,
) -> Result<Discovery> {
    find(&CalDav, target, options, env).await
}

/// Finds the account's CardDAV server like [`discover`] finds its CalDAV
/// server, from `.well-known/carddav`, then lists the address books in its
/// `addressbook-home-set`. The same host rules guard the credentials.
pub async fn discover_carddav(
    target: DiscoveryTarget<'_>,
    options: &ClientOptions,
    env: &DiscoveryEnv,
) -> Result<Discovery<DiscoveredAddressBooks>> {
    find(&CardDav, target, options, env).await
}

async fn find<P: Protocol>(
    protocol: &P,
    target: DiscoveryTarget<'_>,
    options: &ClientOptions,
    env: &DiscoveryEnv,
) -> Result<Discovery<P::Found>> {
    let probe = Client::build(options, None, env)?;
    let mut last_error = None;
    let manual = target.manual_url.is_some();
    for candidate in candidates(&target, env, P::WELL_KNOWN) {
        let context = match probe_url(&probe, &candidate, manual, P::ACCESS).await {
            Ok(Some(url)) => url,
            Ok(None) => continue,
            Err(e) => {
                tracing::debug!(url = %candidate, error = %e, protocol = P::NAME, "DAV probe failed");
                last_error = Some(e);
                continue;
            }
        };
        let host = url_host(&context).ok_or_else(|| DavError::InsecureUrl {
            url: context.clone(),
        })?;
        let trusted = host_allowed(target.imap_host, &host)
            || target
                .confirmed_host
                .is_some_and(|c| host_allowed(c, &host));
        if !trusted {
            return Ok(Discovery::NeedsConfirmation { host, url: context });
        }
        let client = Client::build(options, Some(&host), env)?;
        match protocol.explore(&client, host, context).await {
            Ok(account) => return Ok(Discovery::Found(Box::new(account))),
            Err(DavError::Unauthorized) => return Err(DavError::Unauthorized),
            Err(e) => {
                tracing::debug!(url = %candidate, error = %e, protocol = P::NAME, "DAV candidate unusable");
                last_error = Some(e);
            }
        }
    }
    Err(last_error.unwrap_or(DavError::NotDiscovered))
}

fn candidates(target: &DiscoveryTarget<'_>, env: &DiscoveryEnv, well_known: &str) -> Vec<Url> {
    if let Some(manual) = target.manual_url {
        let mut urls = vec![manual.clone()];
        if let Ok(origin_well_known) = manual.join(&format!("/{well_known}"))
            && origin_well_known != *manual
        {
            urls.push(origin_well_known);
        }
        return urls;
    }
    let mut domains: Vec<String> = Vec::new();
    if let Some((_, domain)) = target.email.rsplit_once('@') {
        domains.push(domain.to_ascii_lowercase());
    }
    domains.push(target.imap_host.to_ascii_lowercase());
    domains.extend(parent_domain(target.imap_host));
    let mut urls = Vec::new();
    for domain in domains {
        if let Some(url) = env
            .well_known_base(&domain)
            .and_then(|base| base.join(well_known).ok())
            && !urls.contains(&url)
        {
            urls.push(url);
        }
    }
    urls
}

/// The URL a candidate ends at if it shows a DAV signal: a multistatus,
/// a `DAV` header with `access` (`calendar-access`, `addressbook`), or a
/// 401 carrying a `DAV:error` body. A bare 401 only counts on the owner's
/// manual URL or at the end of a `.well-known` redirect (RFC 6764), which
/// Radicale and iCloud need; a guessed URL answering 401 itself never gets
/// the IMAP login.
async fn probe_url(probe: &Client, url: &Url, manual: bool, access: &str) -> Result<Option<Url>> {
    let (response, final_url) = probe
        .send(
            Req::propfind(url, Depth::Zero, "<d:current-user-principal/>"),
            false,
        )
        .await?;
    let status = response.status();
    let has_access = response
        .headers()
        .get_all("DAV")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| t.trim().eq_ignore_ascii_case(access));
    let is_dav = if status == StatusCode::MULTI_STATUS || has_access {
        true
    } else if status == StatusCode::UNAUTHORIZED {
        manual
            || final_url != *url
            || read_limited(response, MAX_SMALL_BODY_BYTES)
                .await
                .is_ok_and(|body| xml::is_dav_error(&body))
    } else {
        false
    };
    Ok(is_dav.then_some(final_url))
}

/// The `current-user-principal` of `context`, else `context` itself.
async fn principal(client: &Client, context: &Url) -> Result<Url> {
    let (base, responses) = client
        .propfind_all(Req::propfind(
            context,
            Depth::Zero,
            "<d:current-user-principal/>",
        ))
        .await?;
    match responses
        .into_iter()
        .find_map(|(_, r)| r.props.current_user_principal)
    {
        Some(href) => normalize_href(&base, &href),
        None => Ok(base),
    }
}

async fn explore(client: &Client, host: String, context: Url) -> Result<DiscoveredAccount> {
    let principal = principal(client, &context).await?;
    let (base, responses) = client
        .propfind_all(Req::propfind(
            &principal,
            Depth::Zero,
            "<c:calendar-home-set/><c:schedule-inbox-URL/><c:schedule-outbox-URL/>",
        ))
        .await?;
    let props = responses
        .into_iter()
        .map(|(_, r)| r.props)
        .find(|p| !p.calendar_home_set.is_empty())
        .ok_or(DavError::NoCalendarHome)?;
    let resolve = |href: Option<String>| -> Result<Option<Url>> {
        href.map(|h| normalize_href(&base, &h)).transpose()
    };
    let home = normalize_href(&base, &props.calendar_home_set[0])?;
    let inbox = resolve(props.schedule_inbox)?;
    let outbox = resolve(props.schedule_outbox)?;
    let auto_schedule = match client.capabilities(&home).await {
        Ok(tokens) => tokens.iter().any(|t| t.eq_ignore_ascii_case(AUTO_SCHEDULE)),
        Err(DavError::Unauthorized) => return Err(DavError::Unauthorized),
        Err(e) => {
            tracing::debug!(error = %e, "CalDAV OPTIONS failed");
            false
        }
    };
    let calendars = client.list_calendars(&home).await?;
    Ok(DiscoveredAccount {
        host,
        context_url: context,
        principal,
        home,
        scheduling: Scheduling {
            auto_schedule,
            inbox,
            outbox,
        },
        calendars,
    })
}

async fn explore_addressbooks(
    client: &Client,
    host: String,
    context: Url,
) -> Result<DiscoveredAddressBooks> {
    let principal = principal(client, &context).await?;
    let (base, responses) = client
        .propfind_all(Req::propfind(
            &principal,
            Depth::Zero,
            "<card:addressbook-home-set/>",
        ))
        .await?;
    let href = responses
        .into_iter()
        .find_map(|(_, r)| r.props.addressbook_home_set.into_iter().next())
        .ok_or(DavError::NoAddressBookHome)?;
    let home = normalize_href(&base, &href)?;
    let addressbook_access = match client.capabilities(&home).await {
        Ok(tokens) => tokens
            .iter()
            .any(|t| t.eq_ignore_ascii_case(CardDav::ACCESS)),
        Err(DavError::Unauthorized) => return Err(DavError::Unauthorized),
        Err(e) => {
            tracing::debug!(error = %e, "CardDAV OPTIONS failed");
            false
        }
    };
    let addressbooks = client.list_addressbooks(&home).await?;
    Ok(DiscoveredAddressBooks {
        host,
        context_url: context,
        principal,
        home,
        addressbook_access,
        addressbooks,
    })
}
