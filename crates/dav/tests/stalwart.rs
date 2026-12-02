//! CalDAV client against Stalwart (`cargo xtask stalwart up`):
//! `cargo test -p tagmail-dav --features caldav-tests --test stalwart`; CI
//! selects it in the Stalwart leg only. `TAGMAIL_CALDAV_ADDR` overrides the
//! published HTTP port. The suite uses the calendars of `user1`, which no
//! other CalDAV test touches; every test works in its own collection.

mod common;

use common::{Server, event};
use tagmail_dav::{
    DavError, Discovery, DiscoveryEnv, DiscoveryTarget, PutCondition, UidConflictKind,
};
use url::Url;

const DEFAULT_ADDR: &str = "127.0.0.1:10080";
const USER: &str = "user1";
const PASSWORD: &str = "pass1";
const MAIL_DOMAIN: &str = "tagmail.test";

fn server() -> Server {
    Server {
        addr: std::env::var("TAGMAIL_CALDAV_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.to_owned()),
        user: USER,
        password: PASSWORD,
        home: format!("/dav/cal/{USER}/"),
        card_home: format!("/dav/card/{USER}/"),
    }
}

#[tokio::test]
async fn manual_url() {
    let server = server();
    common::manual_url(&server, "manual_url").await;
}

#[tokio::test]
async fn well_known_stalwart() {
    let server = server();
    let calendar = server.calendar("well_known").await;
    let env = DiscoveryEnv::system().with_base_url(MAIL_DOMAIN, server.base());
    let target = DiscoveryTarget {
        email: "user1@tagmail.test",
        ..server.target()
    };
    let found = tagmail_dav::discover(target, &server.options(), &env)
        .await
        .unwrap();
    let Discovery::Found(account) = found else {
        panic!("expected Found, got {found:?}");
    };
    assert_eq!(account.home.path(), server.home);
    assert!(
        account.scheduling.inbox.is_some(),
        "{:?}",
        account.scheduling
    );
    assert!(
        account.scheduling.outbox.is_some(),
        "{:?}",
        account.scheduling
    );
    common::assert_discovered(&server, &account.calendars, &calendar).await;
}

#[tokio::test]
async fn put_get_delete_with_if_match() {
    let server = server();
    common::put_get_delete_with_if_match(&server, "put_get_delete").await;
}

#[tokio::test]
async fn stale_if_match_is_412() {
    let server = server();
    common::stale_if_match_is_412(&server, "stale_if_match").await;
}

#[tokio::test]
async fn etag_listing_and_multiget() {
    let server = server();
    common::etag_listing_and_multiget(&server, "etag_listing").await;
}

#[tokio::test]
async fn sync_collection_incremental() {
    let server = server();
    common::sync_collection_incremental(
        &server,
        "sync_collection",
        common::UnknownToken::FullListing,
    )
    .await;
}

#[tokio::test]
async fn no_uid_conflict() {
    let server = server();
    let calendar = server.calendar("no_uid_conflict").await;
    let client = server.client();
    let uid = "no-uid-conflict@tagmail.test";
    let original: Url = calendar.join("original.ics").unwrap();
    client
        .put(&original, &event(uid, "Original"), PutCondition::Create)
        .await
        .unwrap();
    let err = client
        .put(
            &calendar.join("copy.ics").unwrap(),
            &event(uid, "Copy"),
            PutCondition::Create,
        )
        .await
        .unwrap_err();
    let DavError::UidConflict { kind, existing } = err else {
        panic!("expected UidConflict, got {err:?}");
    };
    assert_eq!(kind, UidConflictKind::NoUidConflict);
    if let Some(existing) = existing {
        assert!(
            tagmail_dav::same_resource(&existing, &original),
            "{existing}"
        );
    }
    let found = client
        .find_by_uid(std::slice::from_ref(&calendar), uid)
        .await
        .unwrap()
        .unwrap();
    assert!(tagmail_dav::same_resource(&found.resource.href, &original));
}

#[tokio::test]
async fn carddav_manual_url() {
    let server = server();
    common::carddav_manual_url(&server, "card_manual_url").await;
}

#[tokio::test]
async fn carddav_put_get_delete_with_if_match() {
    let server = server();
    common::carddav_put_get_delete_with_if_match(&server, "card_put_get_delete").await;
}

#[tokio::test]
async fn carddav_etag_listing_and_multiget() {
    let server = server();
    common::carddav_etag_listing_and_multiget(&server, "card_etag_listing").await;
}
