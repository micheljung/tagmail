//! CardDAV discovery, etag polling, multiget and conditional writes
//! against recorded server answers: Horde/SabreDAV 1.8 as Hetzner runs it
//! (no sync-collection, no CTag), Radicale and Stalwart.

use url::Url;

use crate::mock::{DAV_HOST, Mock, Rule, options, url, well_known};
use crate::{
    Client, DavError, Discovery, DiscoveryEnv, DiscoveryTarget, MultigetItem, PutCondition,
    UidConflictKind, discover_carddav,
};

const HORDE_HOST: &str = "webmail.your-server.de";
const HORDE_IMAP: &str = "mail.your-server.de";
const HORDE_MAIL_DOMAIN: &str = "micheljung.ch";
const HORDE_PRINCIPAL: &str = "/rpc/principals/petition@micheljung.ch/";
const HORDE_HOME: &str = "/rpc/addressbooks/petition@micheljung.ch/";
const HORDE_BOOK: &str = "/rpc/addressbooks/petition@micheljung.ch/turba~Hk3qZ8wLs0Pa_b1XcE7d2Mq/";

fn horde_rules() -> Vec<Rule> {
    vec![
        Rule::redirect(
            "PROPFIND",
            HORDE_IMAP,
            "/.well-known/carddav",
            "http://webmail.your-server.de/rpc/",
        ),
        Rule::new("PROPFIND", HORDE_HOST, "/rpc/")
            .challenge(fixture!("horde_sabredav18/unauthenticated.xml"))
            .body(fixture!("horde_sabredav18/root_principal.xml")),
        Rule::new("PROPFIND", HORDE_HOST, HORDE_PRINCIPAL)
            .when_body("addressbook-home-set")
            .body(fixture!("horde_sabredav18/carddav_principal.xml")),
        Rule::new("OPTIONS", HORDE_HOST, HORDE_HOME).status(200).header(
            "dav",
            "1, 3, extended-mkcol, calendar-access, calendar-proxy, addressbook, 2, access-control, calendarserver-principal-property-search",
        ),
        Rule::new("PROPFIND", HORDE_HOST, HORDE_HOME)
            .body(fixture!("horde_sabredav18/carddav_home_depth1.xml")),
        Rule::new("PROPFIND", HORDE_HOST, HORDE_BOOK)
            .body(fixture!("horde_sabredav18/carddav_etags_depth1.xml")),
        Rule::new("REPORT", HORDE_HOST, HORDE_BOOK)
            .when_body("addressbook-multiget")
            .body(fixture!("horde_sabredav18/carddav_multiget.xml")),
    ]
}

fn horde_env(mock: &Mock) -> DiscoveryEnv {
    well_known(
        mock.env(&[HORDE_HOST, HORDE_IMAP, HORDE_MAIL_DOMAIN, "your-server.de"]),
        &[HORDE_MAIL_DOMAIN, HORDE_IMAP, "your-server.de"],
    )
}

fn horde_target() -> DiscoveryTarget<'static> {
    DiscoveryTarget {
        email: "petition@micheljung.ch",
        imap_host: HORDE_IMAP,
        manual_url: None,
        confirmed_host: None,
    }
}

#[tokio::test]
async fn hetzner_horde_discovery_follows_the_well_known_redirect() {
    let mock = Mock::start(horde_rules()).await;
    let found = discover_carddav(horde_target(), &options(), &horde_env(&mock))
        .await
        .unwrap();
    let Discovery::Found(account) = found else {
        panic!("expected Found, got {found:?}");
    };
    assert_eq!(account.host, HORDE_HOST);
    assert_eq!(account.context_url.path(), "/rpc/");
    assert_eq!(account.principal.path(), HORDE_PRINCIPAL);
    assert_eq!(account.home.path(), HORDE_HOME);
    assert!(account.addressbook_access);
    assert_eq!(account.addressbooks.len(), 1, "{:?}", account.addressbooks);
    let book = &account.addressbooks[0];
    assert_eq!(book.href.path(), HORDE_BOOK);
    assert_eq!(
        book.display_name.as_deref(),
        Some("Address book of petition@micheljung.ch")
    );
    assert_eq!(book.ctag, None);
    assert_eq!(book.sync_token, None);
    assert!(!book.supports_sync_collection);

    let seen = mock.seen();
    assert!(
        seen.iter()
            .filter(|s| s.host != HORDE_HOST)
            .all(|s| !s.authorized),
        "credentials left the confirmed host: {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|s| s.host == HORDE_MAIL_DOMAIN && s.path == "/.well-known/carddav")
    );
    assert!(
        seen.iter()
            .all(|s| !s.path.contains("caldav") && !s.body.contains("calendar-home-set")),
        "CardDAV discovery asked for CalDAV: {seen:?}"
    );
}

/// The answers a live Hetzner mailbox gave on 2026-12-02, unedited apart
/// from the address: the book is `contacts~…`, named in German, and the
/// home collection is listed beside it without being an address book.
#[tokio::test]
async fn hetzner_live_capture_discovery() {
    const PRINCIPAL: &str = "/rpc/principals/user@example.com/";
    const HOME: &str = "/rpc/addressbooks/user@example.com/";
    const BOOK: &str = "/rpc/addressbooks/user@example.com/contacts~fZt9A0CljstCVk37yxkx5MH/";
    let rules = vec![
        Rule::redirect(
            "PROPFIND",
            HORDE_IMAP,
            "/.well-known/carddav",
            "http://webmail.your-server.de/rpc/",
        ),
        Rule::new("PROPFIND", HORDE_HOST, "/rpc/")
            .challenge(fixture!("hetzner/unauthenticated.xml"))
            .body(fixture!("hetzner/root_principal.xml")),
        Rule::new("PROPFIND", HORDE_HOST, PRINCIPAL)
            .when_body("addressbook-home-set")
            .body(fixture!("hetzner/principal.xml")),
        Rule::new("OPTIONS", HORDE_HOST, HOME).status(200).header(
            "dav",
            "1, 3, extended-mkcol, calendar-access, calendar-proxy, addressbook, 2, access-control, calendarserver-principal-property-search",
        ),
        Rule::new("PROPFIND", HORDE_HOST, HOME)
            .body(fixture!("hetzner/addressbooks_depth1.xml")),
    ];
    let mock = Mock::start(rules).await;
    let env = well_known(
        mock.env(&[HORDE_HOST, HORDE_IMAP, "example.com", "your-server.de"]),
        &["example.com", HORDE_IMAP, "your-server.de"],
    );
    let target = DiscoveryTarget {
        email: "user@example.com",
        imap_host: HORDE_IMAP,
        manual_url: None,
        confirmed_host: None,
    };
    let found = discover_carddav(target, &options(), &env).await.unwrap();
    let Discovery::Found(account) = found else {
        panic!("expected Found, got {found:?}");
    };
    assert_eq!(account.principal.path(), PRINCIPAL);
    assert_eq!(account.home.path(), HOME);
    assert_eq!(account.addressbooks.len(), 1, "{:?}", account.addressbooks);
    let book = &account.addressbooks[0];
    assert_eq!(book.href.path(), BOOK);
    assert_eq!(
        book.display_name.as_deref(),
        Some("Adressbuch von user@example.com")
    );
    assert_eq!(book.ctag, None);
    assert_eq!(book.sync_token, None);
}

#[tokio::test]
async fn hetzner_horde_needs_confirmation_from_another_mail_domain() {
    // A mail domain hosted elsewhere whose well-known points at Hetzner:
    // nothing authenticated goes out until the owner confirms the host.
    let mut rules = horde_rules();
    rules.push(Rule::redirect(
        "PROPFIND",
        "imap.example.org",
        "/.well-known/carddav",
        "http://webmail.your-server.de/rpc/",
    ));
    let mock = Mock::start(rules).await;
    let env = well_known(
        mock.env(&[HORDE_HOST, "imap.example.org", "example.org"]),
        &["example.org", "imap.example.org"],
    );
    let mut target = DiscoveryTarget {
        email: "me@example.org",
        imap_host: "imap.example.org",
        manual_url: None,
        confirmed_host: None,
    };
    let first = discover_carddav(target, &options(), &env).await.unwrap();
    let Discovery::NeedsConfirmation { host, .. } = first else {
        panic!("expected NeedsConfirmation, got {first:?}");
    };
    assert_eq!(host, HORDE_HOST);
    assert!(mock.seen().iter().all(|s| !s.authorized));

    target.confirmed_host = Some(HORDE_HOST);
    let Discovery::Found(account) = discover_carddav(target, &options(), &env).await.unwrap()
    else {
        panic!("expected Found");
    };
    assert_eq!(account.addressbooks[0].href.path(), HORDE_BOOK);
    assert!(
        mock.seen()
            .iter()
            .filter(|s| s.authorized)
            .all(|s| s.host == HORDE_HOST)
    );
}

#[tokio::test]
async fn hetzner_horde_etag_poll_and_multiget() {
    let mock = Mock::start(horde_rules()).await;
    let client = Client::new(&options(), HORDE_HOST, &horde_env(&mock)).unwrap();
    let book = url(HORDE_HOST, HORDE_BOOK);
    let etags = client.list_etags(&book).await.unwrap();
    assert_eq!(etags.len(), 2, "{etags:?}");
    assert_eq!(
        etags[0].href.path(),
        format!("{HORDE_BOOK}20261102101500.Ab3dE9f2@micheljung.ch.vcf")
    );
    assert_eq!(etags[0].etag.as_deref(), Some("\"c41f5a\""));
    // Horde has no sync-collection: the report is answered 404 and the
    // runner falls back to the etag poll.
    assert!(matches!(
        client.sync_collection(&book, None).await,
        Err(DavError::NotFound { .. })
    ));

    let mut hrefs: Vec<Url> = etags.iter().map(|e| e.href.clone()).collect();
    hrefs.push(url(HORDE_HOST, &format!("{HORDE_BOOK}never-answered.vcf")));
    let items = client.addressbook_multiget(&book, &hrefs).await.unwrap();
    assert_eq!(items.len(), 3);
    let MultigetItem::Found(found) = &items[0] else {
        panic!("{items:?}");
    };
    assert!(found.data.contains("ORG:Analytical Engines & Co.\r\n"));
    assert_eq!(found.etag.as_deref(), Some("\"c41f5a\""));
    assert_eq!(items[1], MultigetItem::Missing(hrefs[1].clone()));
    assert_eq!(items[2], MultigetItem::Missing(hrefs[2].clone()));

    let report = mock
        .seen()
        .into_iter()
        .find(|s| s.method == "REPORT" && s.body.contains("multiget"))
        .unwrap();
    assert!(report.body.contains("<card:addressbook-multiget "));
    assert!(report.body.contains("<card:address-data/>"));
    assert!(report.body.contains(
        "<d:href>/rpc/addressbooks/petition%40micheljung.ch/turba~Hk3qZ8wLs0Pa_b1XcE7d2Mq/20261102101500.Ab3dE9f2%40micheljung.ch.vcf</d:href>"
    ));
    assert_eq!(report.headers.get("depth").unwrap(), "1");
}

#[tokio::test]
async fn caldav_discovery_ignores_address_books_and_carddav_ignores_calendars() {
    let mock = Mock::start(vec![
        Rule::new("PROPFIND", "radicale.test", "/cal28/")
            .body(fixture!("radicale/home_depth1.xml")),
    ])
    .await;
    let client = Client::new(&options(), "radicale.test", &mock.env(&["radicale.test"])).unwrap();
    let home = url("radicale.test", "/cal28/");
    let books = client.list_addressbooks(&home).await.unwrap();
    assert_eq!(books.len(), 1, "{books:?}");
    assert_eq!(books[0].href.path(), "/cal28/contacts/");
    assert_eq!(books[0].ctag.as_deref(), Some("\"8d1c0e\""));
    assert!(books[0].supports_sync_collection);
    let calendars = client.list_calendars(&home).await.unwrap();
    assert_eq!(calendars.len(), 1);
    assert_eq!(
        calendars[0].href.path(),
        "/cal28/0b8c3f1e-2d4a-4f5b-9c6d-7e8f9a0b1c2d/"
    );
}

#[tokio::test]
async fn radicale_manual_url_and_sync_collection() {
    let mock = Mock::start(vec![
        Rule::new("PROPFIND", "radicale.test", "/")
            .when_body("current-user-principal")
            .body(fixture!("radicale/root.xml")),
        Rule::new("PROPFIND", "radicale.test", "/cal28/")
            .when_body("addressbook-home-set")
            .body(fixture!("radicale/principal.xml")),
        Rule::new("OPTIONS", "radicale.test", "/cal28/")
            .status(200)
            .header(
                "dav",
                "1, 2, 3, calendar-access, addressbook, extended-mkcol",
            ),
        Rule::new("PROPFIND", "radicale.test", "/cal28/")
            .body(fixture!("radicale/home_depth1.xml")),
        Rule::new("REPORT", "radicale.test", "/cal28/contacts/")
            .when_body("sync-collection")
            .body(fixture!("radicale/sync_initial.xml")),
    ])
    .await;
    let env = mock.env(&["radicale.test"]);
    let manual = url("radicale.test", "/");
    let target = DiscoveryTarget {
        email: "cal28@tagmail.test",
        imap_host: "radicale.test",
        manual_url: Some(&manual),
        confirmed_host: None,
    };
    let Discovery::Found(account) = discover_carddav(target, &options(), &env).await.unwrap()
    else {
        panic!("expected Found");
    };
    assert_eq!(account.home.path(), "/cal28/");
    assert!(account.addressbook_access);
    let book = &account.addressbooks[0];
    let client = Client::new(&options(), "radicale.test", &env).unwrap();
    let page = client.sync_collection(&book.href, None).await.unwrap();
    assert_eq!(page.changed.len(), 2);
    assert_eq!(
        page.sync_token.as_deref(),
        Some("http://radicale.org/ns/sync/8d1c0e")
    );
}

const STALWART_BOOK: &str = "/dav/card/user1/default/";

#[tokio::test]
async fn stalwart_encoded_hrefs_round_trip_through_addressbook_multiget() {
    let mock = Mock::start(vec![
        Rule::new("PROPFIND", DAV_HOST, STALWART_BOOK)
            .body(fixture!("stalwart/addressbook_etags_depth1.xml")),
        Rule::new("REPORT", DAV_HOST, STALWART_BOOK)
            .when_body("ada%40x.vcf")
            .body(fixture!("stalwart/addressbook_multiget.xml")),
    ])
    .await;
    let client = Client::new(&options(), DAV_HOST, &mock.env(&[DAV_HOST])).unwrap();
    let book = url(DAV_HOST, STALWART_BOOK);
    let listed = client.list_etags(&book).await.unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert!(listed[0].href.path().ends_with("/ada@x.vcf"));
    let items = client
        .addressbook_multiget(&book, &[listed[0].href.clone()])
        .await
        .unwrap();
    let MultigetItem::Found(found) = &items[0] else {
        panic!("{items:?}");
    };
    assert_eq!(found.href, listed[0].href);
    assert!(found.data.contains("UID:ada@tagmail.test"));
}

#[tokio::test]
async fn vcard_put_and_delete_preconditions() {
    let card = "/dav/card/user1/default/a.vcf";
    let mock = Mock::start(vec![
        Rule::new("PUT", DAV_HOST, card)
            .when_body("CREATE")
            .status(201)
            .header("etag", "\"v1\""),
        Rule::new("PUT", DAV_HOST, card)
            .when_body("STALE")
            .status(412),
        Rule::new("PUT", DAV_HOST, card)
            .when_body("DUP")
            .status(403)
            .body(fixture!("stalwart/no_uid_conflict_carddav.xml")),
        Rule::new("DELETE", DAV_HOST, card).status(204),
    ])
    .await;
    let client = Client::new(&options(), DAV_HOST, &mock.env(&[DAV_HOST])).unwrap();
    let href = url(DAV_HOST, card);
    assert_eq!(
        client
            .put_vcard(&href, "CREATE", PutCondition::Create)
            .await
            .unwrap()
            .as_deref(),
        Some("\"v1\"")
    );
    assert!(matches!(
        client
            .put_vcard(&href, "STALE", PutCondition::IfMatch("\"old\"".to_owned()))
            .await,
        Err(DavError::PreconditionFailed)
    ));
    let err = client
        .put_vcard(&href, "DUP", PutCondition::Create)
        .await
        .unwrap_err();
    let DavError::UidConflict { kind, existing } = err else {
        panic!("{err:?}");
    };
    assert_eq!(kind, UidConflictKind::NoUidConflict);
    assert_eq!(
        existing.unwrap().path(),
        "/dav/card/user1/default/original.vcf"
    );
    client.delete(&href, Some("\"v1\""), true).await.unwrap();

    let seen = mock.seen();
    let header = |i: usize, name: &str| {
        seen[i]
            .headers
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
    };
    assert_eq!(
        header(0, "content-type").as_deref(),
        Some("text/vcard; charset=utf-8")
    );
    assert_eq!(header(0, "if-none-match").as_deref(), Some("*"));
    assert_eq!(header(1, "if-match").as_deref(), Some("\"old\""));
    assert_eq!(header(3, "if-match").as_deref(), Some("\"v1\""));
    assert_eq!(header(3, "schedule-reply"), None);
}

#[tokio::test]
async fn missing_addressbook_home_is_reported() {
    let mock = Mock::start(vec![
        Rule::new("PROPFIND", DAV_HOST, "/dav/")
            .when_body("current-user-principal")
            .body(fixture!("horde_sabredav18/root_principal.xml")),
        Rule::new("PROPFIND", DAV_HOST, HORDE_PRINCIPAL)
            .body(fixture!("horde_sabredav18/principal.xml")),
    ])
    .await;
    let manual = url(DAV_HOST, "/dav/");
    let target = DiscoveryTarget {
        email: "me@tagmail.test",
        imap_host: DAV_HOST,
        manual_url: Some(&manual),
        confirmed_host: None,
    };
    let err = discover_carddav(target, &options(), &mock.env(&[DAV_HOST]))
        .await
        .unwrap_err();
    assert!(matches!(err, DavError::NoAddressBookHome), "{err:?}");
}
