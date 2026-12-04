//! Mail server settings from an email address: Mozilla autoconfig v1.1,
//! first from the address's own domain, then from the Thunderbird ISP
//! database. Fetched like [`crate::outbound`] does for other hosts chosen
//! by others: `https` on port 443 only, each host resolved once and pinned,
//! every address global unicast, no redirects; 5 s and 64 KiB per source.
//! A failing source falls through to the next. No SRV lookup (RFC 6186)
//! and no Microsoft Autodiscover.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response as HttpResponse;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use reqwest::{Url, header};
use tagmail_api_core::Response;
use tagmail_api_core::api::check_email;
use tagmail_api_core::dto::{DiscoverRequestDto, DiscoveredAccountDto, DiscoverySource, TlsMode};

use crate::auth::{Principal, error, invalid, parse, require_session};
use crate::http::{AppState, rate_limited, to_http};
use crate::outbound::{self, Resolver, SystemResolver, is_global_unicast};

pub const TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_BYTES: usize = 64 * 1024;
/// Mozilla's ISP database; it sees the domain, never the whole address.
pub const ISPDB: &str = "https://autoconfig.thunderbird.net/v1.1/";
const MAX_DOMAIN_LEN: usize = 253;
const MAX_LABEL_LEN: usize = 63;
const HTTPS_PORT: u16 = 443;
/// The bound `check_username` puts on a stored username.
const MAX_USERNAME_LEN: usize = 320;
const USER_AGENT: &str = "Tagmail-Autoconfig";
/// `authentication` values Tagmail can log in with (`plain` is the old name).
const PASSWORD_AUTH: &[&str] = &["password-cleartext", "plain"];

/// A DNS name of LDH labels, at least two, no IP literal, at most 253
/// characters.
pub fn valid_domain(name: &str) -> bool {
    let labels: Vec<&str> = name.split('.').collect();
    name.len() <= MAX_DOMAIN_LEN
        && labels.len() >= 2
        && labels.iter().all(|label| {
            (1..=MAX_LABEL_LEN).contains(&label.len())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
        && !labels
            .last()
            .is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit()))
}

/// The domain of `email`, lowercased and in punycode; `None` for an IP
/// literal or anything else that is not a DNS name.
pub fn domain_of(email: &str) -> Option<String> {
    let (_, domain) = email.rsplit_once('@')?;
    match url::Host::parse(domain).ok()? {
        url::Host::Domain(domain) if valid_domain(&domain) => Some(domain),
        _ => None,
    }
}

/// Where to look, in order: the provider's autoconfig host, its
/// well-known path, then the ISP database.
pub fn candidates(email: &str, domain: &str) -> Vec<Url> {
    let mut urls = Vec::new();
    if let Ok(mut url) = Url::parse(&format!("https://autoconfig.{domain}/mail/config-v1.1.xml")) {
        url.query_pairs_mut().append_pair("emailaddress", email);
        urls.push(url);
    }
    urls.extend(
        Url::parse(&format!(
            "https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"
        ))
        .ok(),
    );
    urls.extend(Url::parse(ISPDB).and_then(|base| base.join(domain)).ok());
    urls
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Imap,
    Smtp,
}

fn kind_of(name: &str, e: &BytesStart<'_>) -> Option<Kind> {
    let kind = e
        .try_get_attribute("type")
        .ok()??
        .normalized_value(XmlVersion::Implicit1_0)
        .ok()?;
    match (name, kind.as_ref()) {
        ("incomingServer", "imap") => Some(Kind::Imap),
        ("outgoingServer", "smtp") => Some(Kind::Smtp),
        _ => None,
    }
}

/// One `incomingServer` or `outgoingServer` as written.
#[derive(Debug, Default)]
struct RawServer {
    hostname: String,
    port: String,
    socket_type: String,
    username: Option<String>,
    authentication: Vec<String>,
}

impl RawServer {
    fn set(&mut self, element: &str, text: &str) {
        let text = text.trim().to_owned();
        match element {
            "hostname" => self.hostname = text,
            "port" => self.port = text,
            "socketType" => self.socket_type = text,
            "username" => self.username = Some(text),
            "authentication" => self.authentication.push(text),
            _ => {}
        }
    }
}

/// A server Tagmail can use: TLS or STARTTLS, password login.
#[derive(Debug)]
struct Server {
    host: String,
    port: u16,
    tls: TlsMode,
    username: Option<String>,
}

/// `%EMAILADDRESS%`, `%EMAILLOCALPART%` and `%EMAILDOMAIN%` (in
/// punycode, from [`domain_of`]) filled in.
struct Placeholders<'a> {
    email: &'a str,
    local: &'a str,
    domain: &'a str,
}

impl Placeholders<'_> {
    fn fill(&self, text: &str) -> String {
        text.replace("%EMAILADDRESS%", self.email)
            .replace("%EMAILLOCALPART%", self.local)
            .replace("%EMAILDOMAIN%", self.domain)
    }

    /// Never `socketType=plain`; port 1 to 65535; a username Tagmail would
    /// store (no control characters, at most 320 bytes).
    fn usable(&self, raw: RawServer) -> Option<Server> {
        let tls = if raw.socket_type.eq_ignore_ascii_case("SSL") {
            TlsMode::Tls
        } else if raw.socket_type.eq_ignore_ascii_case("STARTTLS") {
            TlsMode::Starttls
        } else {
            return None;
        };
        if !raw
            .authentication
            .iter()
            .any(|a| PASSWORD_AUTH.iter().any(|p| a.eq_ignore_ascii_case(p)))
        {
            return None;
        }
        let host = self.fill(&raw.hostname).to_ascii_lowercase();
        let port = raw.port.parse().ok().filter(|p| *p != 0)?;
        let username = raw
            .username
            .map(|u| self.fill(&u))
            .filter(|u| !u.is_empty());
        if username
            .as_deref()
            .is_some_and(|u| u.len() > MAX_USERNAME_LEN || u.chars().any(char::is_control))
        {
            return None;
        }
        valid_domain(&host).then_some(Server {
            host,
            port,
            tls,
            username,
        })
    }
}

/// The first usable IMAP and SMTP server of an autoconfig document for
/// `email`; the username is the IMAP one, else the address. The source
/// is [`DiscoverySource::Provider`] until the caller says otherwise.
pub fn parse_config(xml: &str, email: &str) -> Result<DiscoveredAccountDto, String> {
    let (local, _) = email
        .rsplit_once('@')
        .ok_or_else(|| "not an email address".to_owned())?;
    let domain = domain_of(email).ok_or_else(|| "not a DNS domain".to_owned())?;
    let placeholders = Placeholders {
        email,
        local,
        domain: &domain,
    };
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<String> = Vec::new();
    let mut text = String::new();
    // The server element being read, if it is one we look at.
    let mut open: Option<(Kind, RawServer)> = None;
    let (mut imap, mut smtp) = (None, None);
    loop {
        match reader.read_event().map_err(|e| format!("XML: {e}"))? {
            Event::Start(e) => {
                let name = e.local_name().as_ref().to_owned();
                if stack.is_empty() && name != "clientConfig" {
                    return Err(format!("root element {name}"));
                }
                // clientConfig > emailProvider > incomingServer|outgoingServer
                if stack.len() == 2 {
                    open = (stack[1] == "emailProvider")
                        .then(|| kind_of(&name, &e))
                        .flatten()
                        .map(|kind| (kind, RawServer::default()));
                }
                stack.push(name);
                text.clear();
            }
            Event::Empty(e) => {
                if stack.is_empty() {
                    return Err("empty document".to_owned());
                }
                if stack.len() == 3
                    && let Some((_, raw)) = &mut open
                {
                    raw.set(e.local_name().as_ref(), "");
                }
            }
            Event::End(_) => {
                let name = stack.pop().unwrap_or_default();
                if stack.len() == 3
                    && let Some((_, raw)) = &mut open
                {
                    raw.set(&name, &text);
                } else if stack.len() == 2
                    && let Some((kind, raw)) = open.take()
                {
                    let slot = match kind {
                        Kind::Imap => &mut imap,
                        Kind::Smtp => &mut smtp,
                    };
                    if slot.is_none() {
                        *slot = placeholders.usable(raw);
                    }
                }
                text.clear();
            }
            Event::Text(t) => text.push_str(&t.xml10_content()),
            Event::CData(t) => text.push_str(&t.xml10_content()),
            Event::GeneralRef(r) => {
                let resolved = if r.is_char_ref() {
                    r.resolve_char_ref()
                        .map_err(|e| format!("XML: {e}"))?
                        .map(String::from)
                } else {
                    resolve_predefined_entity(&r.xml10_content()).map(str::to_owned)
                };
                let resolved =
                    resolved.ok_or_else(|| format!("unknown entity &{};", r.xml10_content()))?;
                text.push_str(&resolved);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err("truncated document".to_owned());
    }
    let imap = imap.ok_or_else(|| "no usable IMAP server".to_owned())?;
    let smtp = smtp.ok_or_else(|| "no usable SMTP server".to_owned())?;
    Ok(DiscoveredAccountDto {
        username: imap.username.unwrap_or_else(|| email.to_owned()),
        imap_host: imap.host,
        imap_port: imap.port,
        imap_tls: imap.tls,
        smtp_host: smtp.host,
        smtp_port: smtp.port,
        smtp_tls: smtp.tls,
        source: DiscoverySource::Provider,
    })
}

/// The SSRF-guarded autoconfig fetcher.
pub struct Discovery {
    resolver: Arc<dyn Resolver>,
    tls: rustls::ClientConfig,
    /// Address policy; [`is_global_unicast`] outside tests.
    allowed_ip: fn(IpAddr) -> bool,
    /// `https` on port 443 only; off for a local mock in tests.
    strict: bool,
    timeout: Duration,
}

impl Discovery {
    pub fn new(tls: rustls::ClientConfig) -> Discovery {
        Discovery {
            resolver: Arc::new(SystemResolver),
            tls,
            allowed_ip: is_global_unicast,
            strict: true,
            timeout: TIMEOUT,
        }
    }

    /// Test seams: resolver and address policy; `strict: false` also
    /// allows `http` and any port. Never reachable from the command line.
    #[doc(hidden)]
    #[must_use]
    pub fn with_policy_for_tests(
        mut self,
        resolver: Arc<dyn Resolver>,
        allowed_ip: fn(IpAddr) -> bool,
        strict: bool,
        timeout: Duration,
    ) -> Discovery {
        self.resolver = resolver;
        self.allowed_ip = allowed_ip;
        self.strict = strict;
        self.timeout = timeout;
        self
    }

    /// Settings for `email` at `domain` (from [`domain_of`]), or `None`
    /// when no source has usable ones.
    pub async fn discover(&self, email: &str, domain: &str) -> Option<DiscoveredAccountDto> {
        self.first(email, candidates(email, domain)).await
    }

    async fn first(&self, email: &str, urls: Vec<Url>) -> Option<DiscoveredAccountDto> {
        for url in urls {
            // The provider's URL carries the address: log the host only.
            let host = url.host_str().unwrap_or_default().to_owned();
            let fetched = tokio::time::timeout(self.timeout, self.fetch(&url))
                .await
                .unwrap_or_else(|_| Err("timed out".to_owned()));
            match fetched.and_then(|xml| parse_config(&xml, email)) {
                Ok(mut found) => {
                    if url.as_str().starts_with(ISPDB) {
                        found.source = DiscoverySource::Ispdb;
                    }
                    return Some(found);
                }
                Err(why) => tracing::debug!(%host, reason = %why, "no autoconfig here"),
            }
        }
        None
    }

    async fn fetch(&self, url: &Url) -> Result<String, String> {
        if self.strict && url.scheme() != "https" {
            return Err(format!("scheme {}", url.scheme()));
        }
        let strict = self.strict;
        let addr = outbound::pin(url, &*self.resolver, self.allowed_ip, |port| {
            !strict || port == HTTPS_PORT
        })
        .await
        .map_err(|e| format!("{e:?}"))?;
        let client = outbound::pinned_client(self.tls.clone(), url, addr, self.timeout, USER_AGENT)
            .map_err(|e| format!("client: {e}"))?;
        let fail = |e: reqwest::Error| e.without_url().to_string();
        let mut resp = client
            .get(url.clone())
            .header(header::ACCEPT, "application/xml, text/xml")
            .send()
            .await
            .map_err(fail)?;
        if !resp.status().is_success() {
            return Err(format!("status {}", resp.status()));
        }
        if resp.content_length().is_some_and(|n| n > MAX_BYTES as u64) {
            return Err("too large".to_owned());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(fail)? {
            if bytes.len() + chunk.len() > MAX_BYTES {
                return Err("too large".to_owned());
            }
            bytes.extend_from_slice(&chunk);
        }
        String::from_utf8(bytes).map_err(|_| "not UTF-8".to_owned())
    }
}

/// `POST /api/accounts/discover` (browser session): the servers published
/// for the address's domain, or `404`. Lookups share the account test
/// bucket, as both make the server connect where the request says.
pub async fn discover(
    State(state): State<AppState>,
    principal: Extension<Principal>,
    body: Bytes,
) -> HttpResponse {
    if let Err(resp) = require_session(&principal, "look up mail servers") {
        return *resp;
    }
    let dto: DiscoverRequestDto = match parse(&body) {
        Ok(dto) => dto,
        Err(resp) => return *resp,
    };
    let email = match check_email(&dto.email) {
        Ok(email) => email,
        Err(resp) => return to_http(resp),
    };
    let Some(domain) = domain_of(&email) else {
        return invalid("email", "the domain is not a DNS name");
    };
    let shared = IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
    if let Err(wait) = state.account_tests.check(shared) {
        return rate_limited(wait, "too many lookups; try again later");
    }
    match state.discovery.discover(&email, &domain).await {
        Some(found) => to_http(Response::json(200, &found)),
        None => error(
            404,
            "not_found",
            format!("no published mail settings for {domain}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::extract::Request;
    use axum::http::StatusCode;
    use axum::middleware::{self, Next};
    use axum::routing::get;
    use tagmail_api_core::BoxFuture;

    use super::*;

    const EMAIL: &str = "jane.doe@example.com";

    fn config(imap: &str, smtp: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<clientConfig version="1.1">
  <emailProvider id="example.com">
    <domain>example.com</domain>
    <displayName>Example Mail</displayName>
    {imap}
    {smtp}
  </emailProvider>
</clientConfig>"#
        )
    }

    fn server(element: &str, kind: &str, host: &str, port: u16, socket: &str) -> String {
        format!(
            r#"<{element} type="{kind}">
      <hostname>{host}</hostname>
      <port>{port}</port>
      <socketType>{socket}</socketType>
      <authentication>password-cleartext</authentication>
      <username>%EMAILADDRESS%</username>
    </{element}>"#
        )
    }

    fn imap(host: &str, port: u16, socket: &str) -> String {
        server("incomingServer", "imap", host, port, socket)
    }

    fn smtp(host: &str, port: u16, socket: &str) -> String {
        server("outgoingServer", "smtp", host, port, socket)
    }

    fn good() -> String {
        config(
            &imap("imap.example.com", 993, "SSL"),
            &smtp("smtp.example.com", 587, "STARTTLS"),
        )
    }

    #[test]
    fn ssl_and_starttls_servers_are_read() {
        assert_eq!(
            parse_config(&good(), EMAIL).unwrap(),
            DiscoveredAccountDto {
                imap_host: "imap.example.com".to_owned(),
                imap_port: 993,
                imap_tls: TlsMode::Tls,
                smtp_host: "smtp.example.com".to_owned(),
                smtp_port: 587,
                smtp_tls: TlsMode::Starttls,
                username: EMAIL.to_owned(),
                source: DiscoverySource::Provider,
            }
        );
    }

    #[test]
    fn plain_servers_are_skipped_never_taken() {
        let pop_then_plain_then_ssl = config(
            &format!(
                "{}{}{}",
                server("incomingServer", "pop3", "pop.example.com", 995, "SSL"),
                imap("plain.example.com", 143, "plain"),
                imap("imap.example.com", 993, "SSL"),
            ),
            &smtp("smtp.example.com", 465, "SSL"),
        );
        let found = parse_config(&pop_then_plain_then_ssl, EMAIL).unwrap();
        assert_eq!(found.imap_host, "imap.example.com");
        assert_eq!(found.imap_tls, TlsMode::Tls);

        let only_plain = config(
            &imap("imap.example.com", 143, "plain"),
            &smtp("smtp.example.com", 465, "SSL"),
        );
        assert!(parse_config(&only_plain, EMAIL).is_err());
        let plain_smtp = config(
            &imap("imap.example.com", 993, "SSL"),
            &smtp("smtp.example.com", 25, "plain"),
        );
        assert!(parse_config(&plain_smtp, EMAIL).is_err());
    }

    #[test]
    fn servers_without_password_login_are_skipped() {
        let oauth_only = good().replace(
            "<authentication>password-cleartext</authentication>",
            "<authentication>OAuth2</authentication>",
        );
        assert!(parse_config(&oauth_only, EMAIL).is_err());
        let both = good().replace(
            "<authentication>password-cleartext</authentication>",
            "<authentication>OAuth2</authentication><authentication>password-cleartext</authentication>",
        );
        assert!(parse_config(&both, EMAIL).is_ok());
    }

    #[test]
    fn placeholders_are_filled_in() {
        let xml = config(
            &imap("mail.%EMAILDOMAIN%", 993, "SSL").replace("%EMAILADDRESS%", "%EMAILLOCALPART%"),
            &smtp("smtp.%EMAILDOMAIN%", 465, "SSL"),
        );
        let found = parse_config(&xml, EMAIL).unwrap();
        assert_eq!(found.imap_host, "mail.example.com");
        assert_eq!(found.smtp_host, "smtp.example.com");
        assert_eq!(found.username, "jane.doe");

        let no_username = good().replace("<username>%EMAILADDRESS%</username>", "");
        assert_eq!(parse_config(&no_username, EMAIL).unwrap().username, EMAIL);
    }

    #[test]
    fn the_domain_placeholder_is_punycode() {
        let xml = config(
            &imap("imap.%EMAILDOMAIN%", 993, "SSL"),
            &smtp("smtp.%EMAILDOMAIN%", 465, "SSL"),
        );
        let found = parse_config(&xml, "jane@Bücher.example").unwrap();
        assert_eq!(found.imap_host, "imap.xn--bcher-kva.example");
        assert_eq!(found.smtp_host, "smtp.xn--bcher-kva.example");
        assert_eq!(found.username, "jane@Bücher.example");
    }

    #[test]
    fn usernames_tagmail_would_not_store_are_refused() {
        for bad in ["me&#10;x", "m&#9;e", &"a".repeat(MAX_USERNAME_LEN + 1)] {
            let xml = good().replace("%EMAILADDRESS%", bad);
            assert!(parse_config(&xml, EMAIL).is_err(), "{bad}");
        }
        let longest = good().replace("%EMAILADDRESS%", &"a".repeat(MAX_USERNAME_LEN));
        assert_eq!(
            parse_config(&longest, EMAIL).unwrap().username.len(),
            MAX_USERNAME_LEN
        );
        for port in ["0", "-1", "65536"] {
            let xml = good().replace("<port>993</port>", &format!("<port>{port}</port>"));
            assert!(parse_config(&xml, EMAIL).is_err(), "{port}");
        }
        let top = good().replace("<port>993</port>", "<port>65535</port>");
        assert_eq!(parse_config(&top, EMAIL).unwrap().imap_port, 65535);
    }

    #[test]
    fn malformed_documents_are_refused() {
        for xml in [
            String::new(),
            "not xml".to_owned(),
            "<html><body>404</body></html>".to_owned(),
            good().replace("</clientConfig>", ""),
            good().replace("</hostname>", "</port>"),
            good().replace("imap.example.com", "imap.&custom;"),
            good().replace("<port>993</port>", "<port>99999</port>"),
            good().replace("imap.example.com", "10.0.0.1"),
            good().replace("imap.example.com", "imap example.com"),
            config("", &smtp("smtp.example.com", 465, "SSL")),
        ] {
            assert!(parse_config(&xml, EMAIL).is_err(), "{xml}");
        }
        // Escaped text is unescaped before use.
        let escaped = good().replace("imap.example.com", "imap.ex&#97;mple.com");
        assert_eq!(
            parse_config(&escaped, EMAIL).unwrap().imap_host,
            "imap.example.com"
        );
    }

    #[test]
    fn domains_are_dns_names() {
        for ok in ["example.com", "mail.example.co.uk", "xn--bcher-kva.example"] {
            assert!(valid_domain(ok), "{ok}");
        }
        let long = format!("{}.com", vec!["a".repeat(63); 4].join("."));
        for bad in [
            "localhost",
            "example.com.",
            "-example.com",
            "exa_mple.com",
            "1.2.3.4",
            "example.123",
            long.as_str(),
            &format!("{}.com", "a".repeat(64)),
        ] {
            assert!(!valid_domain(bad), "{bad}");
        }
        assert_eq!(domain_of("a@Example.COM").as_deref(), Some("example.com"));
        assert_eq!(
            domain_of("a@bücher.example").as_deref(),
            Some("xn--bcher-kva.example")
        );
        assert_eq!(domain_of("a@[127.0.0.1]"), None);
        assert_eq!(domain_of("a@127.0.0.1"), None);
        assert_eq!(domain_of("a@[::1]"), None);
        assert_eq!(domain_of("a@localhost"), None);
    }

    #[test]
    fn candidates_are_the_provider_then_the_ispdb() {
        let urls: Vec<String> = candidates("a+b@example.com", "example.com")
            .iter()
            .map(Url::to_string)
            .collect();
        assert_eq!(
            urls,
            [
                "https://autoconfig.example.com/mail/config-v1.1.xml?emailaddress=a%2Bb%40example.com",
                "https://example.com/.well-known/autoconfig/mail/config-v1.1.xml",
                "https://autoconfig.thunderbird.net/v1.1/example.com",
            ]
        );
    }

    /// Answers every name with `ips` and records the names asked.
    struct Recording {
        ips: Vec<IpAddr>,
        asked: Mutex<Vec<String>>,
    }

    impl Resolver for Recording {
        fn resolve(&self, host: String) -> BoxFuture<io::Result<Vec<IpAddr>>> {
            self.asked.lock().unwrap().push(host);
            let ips = self.ips.clone();
            Box::pin(async move { Ok(ips) })
        }
    }

    fn discovery(resolver: Arc<Recording>, strict: bool) -> Discovery {
        Discovery::new(outbound::webpki_tls().unwrap()).with_policy_for_tests(
            resolver,
            if strict {
                is_global_unicast
            } else {
                |ip: IpAddr| ip.is_loopback()
            },
            strict,
            Duration::from_secs(2),
        )
    }

    #[test]
    fn production_discovery_is_strict_and_global_only() {
        let d = Discovery::new(outbound::webpki_tls().unwrap());
        assert!(std::ptr::fn_addr_eq(
            d.allowed_ip,
            is_global_unicast as fn(IpAddr) -> bool
        ));
        assert!(d.strict);
        assert_eq!(d.timeout, TIMEOUT);
    }

    #[tokio::test]
    async fn every_source_is_tried_in_order() {
        for ip in ["10.0.0.1", "127.0.0.1", "169.254.169.254", "::1", "fd00::1"] {
            let dns = Arc::new(Recording {
                ips: vec![ip.parse().unwrap()],
                asked: Mutex::new(Vec::new()),
            });
            let found = discovery(dns.clone(), true)
                .discover(EMAIL, "example.com")
                .await;
            assert_eq!(found, None, "{ip}");
            assert_eq!(
                *dns.asked.lock().unwrap(),
                [
                    "autoconfig.example.com",
                    "example.com",
                    "autoconfig.thunderbird.net"
                ],
                "{ip}"
            );
        }
    }

    #[tokio::test]
    async fn strict_refuses_http_and_other_ports_before_resolving() {
        let dns = Arc::new(Recording {
            ips: vec!["8.8.8.8".parse().unwrap()],
            asked: Mutex::new(Vec::new()),
        });
        let urls = ["http://example.com/x", "https://example.com:8443/x"]
            .map(|u| Url::parse(u).unwrap())
            .to_vec();
        assert_eq!(discovery(dns.clone(), true).first(EMAIL, urls).await, None);
        assert!(dns.asked.lock().unwrap().is_empty());
    }

    /// The mock's base URL and how many requests reached it.
    async fn mock() -> (Url, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let app = Router::new()
            .route("/good", get(|| async { good() }))
            .route(
                "/other",
                get(|| async {
                    config(
                        &imap("imap.other.example", 993, "SSL"),
                        &smtp("smtp.other.example", 465, "SSL"),
                    )
                }),
            )
            .route(
                "/fail",
                get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, good()) }),
            )
            .route(
                "/redirect",
                get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/good")], "") }),
            )
            .route(
                "/plain",
                get(|| async {
                    config(
                        &imap("imap.example.com", 143, "plain"),
                        &smtp("smtp.example.com", 25, "plain"),
                    )
                }),
            )
            .route(
                "/huge",
                get(|| async { format!("{}{}", good(), " ".repeat(MAX_BYTES)) }),
            )
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    good()
                }),
            )
            .layer(middleware::from_fn(move |req: Request, next: Next| {
                counter.fetch_add(1, Ordering::SeqCst);
                next.run(req)
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (base, hits)
    }

    #[tokio::test]
    async fn a_name_resolving_to_loopback_is_never_fetched() {
        let (base, hits) = mock().await;
        let port = base.port().unwrap();
        let url = Url::parse(&format!("http://autoconfig.example.com:{port}/good")).unwrap();
        let dns = || {
            Arc::new(Recording {
                ips: vec!["127.0.0.1".parse().unwrap()],
                asked: Mutex::new(Vec::new()),
            })
        };
        let with_policy = |dns: Arc<Recording>, allowed_ip: fn(IpAddr) -> bool| {
            Discovery::new(outbound::webpki_tls().unwrap()).with_policy_for_tests(
                dns,
                allowed_ip,
                false,
                Duration::from_secs(2),
            )
        };

        let refused = dns();
        let found = with_policy(refused.clone(), is_global_unicast)
            .first(EMAIL, vec![url.clone()])
            .await;
        assert_eq!(found, None);
        assert_eq!(*refused.asked.lock().unwrap(), ["autoconfig.example.com"]);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "the mock was reached");

        // Control: the same URL and answer with loopback allowed is fetched.
        let found = with_policy(dns(), |ip| ip.is_loopback())
            .first(EMAIL, vec![url])
            .await
            .unwrap();
        assert_eq!(found.imap_host, "imap.example.com");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_first_usable_source_wins_after_failing_ones() {
        let (base, _) = mock().await;
        let dns = Arc::new(Recording {
            ips: Vec::new(),
            asked: Mutex::new(Vec::new()),
        });
        let fetcher = discovery(dns, false);
        let urls =
            |paths: &[&str]| -> Vec<Url> { paths.iter().map(|p| base.join(p).unwrap()).collect() };
        let found = fetcher
            .first(
                EMAIL,
                urls(&[
                    "/missing",
                    "/fail",
                    "/redirect",
                    "/plain",
                    "/huge",
                    "/slow",
                    "/good",
                    "/other",
                ]),
            )
            .await
            .unwrap();
        assert_eq!(found.imap_host, "imap.example.com");
        assert_eq!(
            fetcher
                .first(EMAIL, urls(&["/other", "/good"]))
                .await
                .unwrap()
                .imap_host,
            "imap.other.example"
        );
        assert_eq!(
            fetcher
                .first(EMAIL, urls(&["/fail", "/redirect", "/huge"]))
                .await,
            None
        );
    }
}
