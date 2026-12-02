//! In-memory CardDAV server and connector for the contacts tests.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tagmail_dav::{
    AddressBookInfo, DavError, DiscoveredAddressBooks, Discovery, DiscoveryTarget, MultigetItem,
    PutCondition, Resource, ResourceRef, SyncPage,
};
use url::Url;

use super::{CardConnector, CardDav, CardLogin, DavFuture};

pub(crate) const BASE: &str = "https://dav.example.com";
pub(crate) const HOME: &str = "/ab/";
pub(crate) const BOOK: &str = "/ab/main/";
pub(crate) const HOST: &str = "dav.example.com";

pub(crate) fn url(path: &str) -> Url {
    Url::parse(&format!("{BASE}{path}")).unwrap()
}

/// A vCard 3.0 contact with an Apple label and a photo.
pub(crate) fn vcard(uid: &str, name: &str, email: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nN:{name};;;;\r\n\
         item1.EMAIL;type=INTERNET:{email}\r\nitem1.X-ABLabel:Club\r\n\
         PHOTO;ENCODING=b;TYPE=JPEG:AAAA\r\nEND:VCARD\r\n"
    )
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct State {
    books: Mutex<Vec<AddressBookInfo>>,
    /// path → (etag, vCard).
    resources: Mutex<BTreeMap<String, (String, String)>>,
    pages: Mutex<VecDeque<tagmail_dav::Result<SyncPage>>>,
    calls: Mutex<Vec<String>>,
    etags: AtomicU64,
    /// Errors the next requests of a kind fail with.
    scripted: Mutex<VecDeque<(&'static str, DavError)>>,
    /// Before the next PUT, the resource at a path changes to this card.
    rewrites: Mutex<VecDeque<(String, String)>>,
    discovered: Mutex<Option<Discovery<DiscoveredAddressBooks>>>,
    logins: Mutex<Vec<(String, String)>>,
}

/// One home with the address book [`BOOK`]; clones share the server.
#[derive(Clone, Default)]
pub(crate) struct FakeCardDav(Arc<State>);

impl FakeCardDav {
    /// Makes [`BOOK`] the only address book; a sync token means it
    /// supports `sync-collection`.
    pub(crate) fn book(&self, ctag: Option<&str>, sync_token: Option<&str>) {
        *lock(&self.0.books) = vec![AddressBookInfo {
            href: url(BOOK),
            display_name: Some("Contacts".into()),
            ctag: ctag.map(str::to_owned),
            sync_token: sync_token.map(str::to_owned),
            supports_sync_collection: sync_token.is_some(),
        }];
    }

    pub(crate) fn put(&self, name: &str, etag: &str, data: &str) {
        lock(&self.0.resources).insert(format!("{BOOK}{name}"), (etag.to_owned(), data.to_owned()));
    }

    pub(crate) fn remove(&self, name: &str) {
        lock(&self.0.resources).remove(&format!("{BOOK}{name}"));
    }

    pub(crate) fn resource(&self, name: &str) -> Option<(String, String)> {
        lock(&self.0.resources)
            .get(&format!("{BOOK}{name}"))
            .cloned()
    }

    pub(crate) fn page(&self, page: tagmail_dav::Result<SyncPage>) {
        lock(&self.0.pages).push_back(page);
    }

    /// The next request of `kind` (`put`, `get`, `delete`, `multiget`,
    /// `list_etags`) fails with `error`.
    pub(crate) fn fail_next(&self, kind: &'static str, error: DavError) {
        lock(&self.0.scripted).push_back((kind, error));
    }

    /// Before the next PUT, the resource `name` becomes `data` with a new
    /// ETag, like a concurrent writer.
    pub(crate) fn rewrite_before_next_put(&self, name: &str, data: &str) {
        lock(&self.0.rewrites).push_back((format!("{BOOK}{name}"), data.to_owned()));
    }

    pub(crate) fn discovers(&self, discovery: Discovery<DiscoveredAddressBooks>) {
        *lock(&self.0.discovered) = Some(discovery);
    }

    /// The requests made, e.g. `multiget:2`, `put:if-match "e1"`.
    pub(crate) fn calls(&self) -> Vec<String> {
        lock(&self.0.calls).clone()
    }

    pub(crate) fn clear_calls(&self) {
        lock(&self.0.calls).clear();
    }

    pub(crate) fn logins(&self) -> Vec<(String, String)> {
        lock(&self.0.logins).clone()
    }

    fn call(&self, call: String) {
        lock(&self.0.calls).push(call);
    }

    fn scripted(&self, kind: &str) -> Option<DavError> {
        let mut scripted = lock(&self.0.scripted);
        let at = scripted.iter().position(|(k, _)| *k == kind)?;
        scripted.remove(at).map(|(_, e)| e)
    }

    fn next_etag(&self) -> String {
        format!("\"n{}\"", self.0.etags.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

impl CardDav for FakeCardDav {
    fn list_addressbooks<'a>(&'a self, _home: &'a Url) -> DavFuture<'a, Vec<AddressBookInfo>> {
        self.call("list_addressbooks".into());
        let books = lock(&self.0.books).clone();
        Box::pin(async move { Ok(books) })
    }

    fn list_etags<'a>(&'a self, addressbook: &'a Url) -> DavFuture<'a, Vec<ResourceRef>> {
        self.call("list_etags".into());
        let result = match self.scripted("list_etags") {
            Some(e) => Err(e),
            None => Ok(lock(&self.0.resources)
                .iter()
                .filter(|(path, _)| path.starts_with(addressbook.path()))
                .map(|(path, (etag, _))| ResourceRef {
                    href: url(path),
                    etag: Some(etag.clone()),
                })
                .collect()),
        };
        Box::pin(async move { result })
    }

    fn multiget<'a>(
        &'a self,
        _addressbook: &'a Url,
        hrefs: &'a [Url],
    ) -> DavFuture<'a, Vec<MultigetItem>> {
        self.call(format!("multiget:{}", hrefs.len()));
        let result = match self.scripted("multiget") {
            Some(e) => Err(e),
            None => {
                let resources = lock(&self.0.resources);
                Ok(hrefs
                    .iter()
                    .map(|h| match resources.get(h.path()) {
                        Some((etag, data)) => MultigetItem::Found(Resource {
                            href: h.clone(),
                            etag: Some(etag.clone()),
                            data: data.clone(),
                        }),
                        None => MultigetItem::Missing(h.clone()),
                    })
                    .collect())
            }
        };
        Box::pin(async move { result })
    }

    fn sync_collection<'a>(
        &'a self,
        _addressbook: &'a Url,
        token: Option<&'a str>,
    ) -> DavFuture<'a, SyncPage> {
        self.call(format!("sync_collection:{}", token.unwrap_or("")));
        let page = lock(&self.0.pages)
            .pop_front()
            .unwrap_or(Err(DavError::ReportUnsupported("sync-collection")));
        Box::pin(async move { page })
    }

    fn get<'a>(&'a self, href: &'a Url) -> DavFuture<'a, Resource> {
        self.call(format!("get:{}", href.path()));
        let result = match self.scripted("get") {
            Some(e) => Err(e),
            None => match lock(&self.0.resources).get(href.path()) {
                Some((etag, data)) => Ok(Resource {
                    href: href.clone(),
                    etag: Some(etag.clone()),
                    data: data.clone(),
                }),
                None => Err(DavError::NotFound { url: href.clone() }),
            },
        };
        Box::pin(async move { result })
    }

    fn put<'a>(
        &'a self,
        href: &'a Url,
        vcard: &'a str,
        condition: PutCondition,
    ) -> DavFuture<'a, Option<String>> {
        let header = match &condition {
            PutCondition::Create => "if-none-match *".to_owned(),
            PutCondition::IfMatch(etag) => format!("if-match {etag}"),
            PutCondition::Overwrite => "overwrite".to_owned(),
        };
        self.call(format!("put:{} {header}", href.path()));
        if let Some((path, data)) = lock(&self.0.rewrites).pop_front() {
            let etag = self.next_etag();
            lock(&self.0.resources).insert(path, (etag, data));
        }
        let result = match self.scripted("put") {
            Some(e) => Err(e),
            None => {
                let mut resources = lock(&self.0.resources);
                let current = resources.get(href.path()).map(|(e, _)| e.clone());
                let allowed = match (&condition, &current) {
                    (PutCondition::Create, Some(_)) => false,
                    (PutCondition::IfMatch(want), Some(have)) => want == have,
                    (PutCondition::IfMatch(_), None) => false,
                    _ => true,
                };
                if allowed {
                    let etag = self.next_etag();
                    resources.insert(href.path().to_owned(), (etag.clone(), vcard.to_owned()));
                    Ok(Some(etag))
                } else if current.is_none() {
                    Err(DavError::NotFound { url: href.clone() })
                } else {
                    Err(DavError::PreconditionFailed)
                }
            }
        };
        Box::pin(async move { result })
    }

    fn delete<'a>(&'a self, href: &'a Url, etag: Option<&'a str>) -> DavFuture<'a, ()> {
        self.call(format!("delete:{} {}", href.path(), etag.unwrap_or("*")));
        let result = match self.scripted("delete") {
            Some(e) => Err(e),
            None => {
                let mut resources = lock(&self.0.resources);
                match (resources.get(href.path()), etag) {
                    (None, _) => Err(DavError::NotFound { url: href.clone() }),
                    (Some((have, _)), Some(want)) if have != want => {
                        Err(DavError::PreconditionFailed)
                    }
                    _ => {
                        resources.remove(href.path());
                        Ok(())
                    }
                }
            }
        };
        Box::pin(async move { result })
    }
}

/// Connects every account to one [`FakeCardDav`], recording the logins.
#[derive(Clone, Default)]
pub(crate) struct FakeConnector(pub FakeCardDav);

impl CardConnector for FakeConnector {
    fn connect(
        &self,
        login: &CardLogin,
        confirmed_host: &str,
    ) -> tagmail_dav::Result<Box<dyn CardDav>> {
        lock(&self.0.0.logins).push((login.username.clone(), confirmed_host.to_owned()));
        Ok(Box::new(self.0.clone()))
    }

    fn discover<'a>(
        &'a self,
        target: DiscoveryTarget<'a>,
        login: &'a CardLogin,
    ) -> DavFuture<'a, Discovery<DiscoveredAddressBooks>> {
        lock(&self.0.0.logins).push((
            login.username.clone(),
            target.confirmed_host.unwrap_or_default().to_owned(),
        ));
        let found = lock(&self.0.0.discovered)
            .clone()
            .ok_or(DavError::NotDiscovered);
        Box::pin(async move { found })
    }
}

/// What discovery finds on the fake server.
pub(crate) fn found(books: Vec<AddressBookInfo>) -> Discovery<DiscoveredAddressBooks> {
    Discovery::Found(Box::new(DiscoveredAddressBooks {
        host: HOST.to_owned(),
        context_url: url("/"),
        principal: url("/principals/me/"),
        home: url(HOME),
        addressbook_access: true,
        addressbooks: books,
    }))
}
