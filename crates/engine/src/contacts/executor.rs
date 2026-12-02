//! Contact ops: `contact_op` rows run by the contacts runner like the
//! calendar runner runs `cal_op` (backoff, [`MAX_ATTEMPTS`], op events).
//! Every op is idempotent by op id and survives restarts: a row is only
//! done once the server holds its write.
//!
//! A create PUTs `<uid>.vcf` with `If-None-Match: *`; a 412 there is a
//! write of ours that landed before a crash when the server copy is the
//! same contact. An update PUTs with `If-Match`; on a 412 the server copy
//! is fetched and the change merged field by field over it (up to
//! [`MAX_REBASES`] times), unless both sides changed the same field: then
//! the server copy is cached, kept on the op, and the op fails as a
//! conflict until it is retried or discarded. A delete uses `If-Match`
//! too, and goes ahead over a server copy that changed nothing modelled.

use tagmail_api_core::sqlite_contacts;
use tagmail_core::ops::OpState;
use tagmail_core::vcard::{self, Card};
use tagmail_dav::{DavError, PutCondition, Resource};
use tagmail_store::carddav::{self, ContactOp, ContactOpKind};
use tagmail_store::contacts;
use url::Url;

use super::sync::{self, Removing, href, parse};
use super::{CardAccount, CardDav};
use crate::executor::{MAX_ATTEMPTS, OP_SEEN_SECS, backoff, now_secs};
use crate::supervisor::Stores;

/// 412s an update is merged over before it fails.
pub(crate) const MAX_REBASES: usize = 3;
/// Ops run per poll.
const BATCH: usize = 50;
const VCARD_EXTENSION: &str = "vcf";
/// HTTP statuses worth retrying.
const SERVER_ERROR: u16 = 500;
const TOO_MANY_REQUESTS: u16 = 429;
pub(crate) const CONFLICT: &str =
    "the contact changed on the server; retry over it or discard this edit";
const GONE: &str = "the contact was deleted on the server";
const UID_TAKEN: &str = "another contact on the server has this UID";

/// How one run of an op ended.
#[derive(Debug)]
enum Outcome {
    Done,
    Retry(String),
    Failed(String),
}

fn retryable(e: &DavError) -> bool {
    match e {
        DavError::Network(_) => true,
        DavError::Status { status, .. } => *status >= SERVER_ERROR || *status == TOO_MANY_REQUESTS,
        _ => false,
    }
}

fn failure(e: DavError) -> Outcome {
    if retryable(&e) {
        Outcome::Retry(e.to_string())
    } else {
        Outcome::Failed(e.to_string())
    }
}

/// The value both sides agree on: theirs where we did not change it, ours
/// where they did not, `None` when both changed it differently.
fn pick<T: PartialEq + Clone>(base: &T, ours: &T, theirs: &T) -> Option<T> {
    if ours == base || ours == theirs {
        Some(theirs.clone())
    } else if theirs == base {
        Some(ours.clone())
    } else {
        None
    }
}

/// [`pick`], with `ours` for a conflict when `ours_wins`.
fn pick_or<T: PartialEq + Clone>(base: &T, ours: &T, theirs: &T, ours_wins: bool) -> Option<T> {
    pick(base, ours, theirs).or_else(|| ours_wins.then(|| ours.clone()))
}

/// A three-way merge of the modelled fields: `ours` was made over `base`,
/// the server now has `theirs`. `None` when a field conflicts.
pub(crate) fn merge(base: &Card, ours: &Card, theirs: &Card) -> Option<Card> {
    merge_with(base, ours, theirs, false)
}

/// [`merge`] where a conflicting field takes our value: the owner chose
/// to write the edit over the server copy.
pub(crate) fn merge_ours(base: &Card, ours: &Card, theirs: &Card) -> Card {
    merge_with(base, ours, theirs, true).expect("ours wins every conflict")
}

fn merge_with(base: &Card, ours: &Card, theirs: &Card, ours_wins: bool) -> Option<Card> {
    Some(Card {
        uid: theirs.uid.clone().or_else(|| ours.uid.clone()),
        formatted_name: pick_or(
            &base.formatted_name,
            &ours.formatted_name,
            &theirs.formatted_name,
            ours_wins,
        )?,
        given: pick_or(&base.given, &ours.given, &theirs.given, ours_wins)?,
        family: pick_or(&base.family, &ours.family, &theirs.family, ours_wins)?,
        org: pick_or(&base.org, &ours.org, &theirs.org, ours_wins)?,
        title: pick_or(&base.title, &ours.title, &theirs.title, ours_wins)?,
        note: pick_or(&base.note, &ours.note, &theirs.note, ours_wins)?,
        birthday: pick_or(&base.birthday, &ours.birthday, &theirs.birthday, ours_wins)?,
        emails: pick_or(&base.emails, &ours.emails, &theirs.emails, ours_wins)?,
        phones: pick_or(&base.phones, &ours.phones, &theirs.phones, ours_wins)?,
        addresses: pick_or(
            &base.addresses,
            &ours.addresses,
            &theirs.addresses,
            ours_wins,
        )?,
        favorite: pick_or(&base.favorite, &ours.favorite, &theirs.favorite, ours_wins)?,
    })
}

fn first_card(text: &str) -> Card {
    vcard::parse(text).into_iter().next().unwrap_or_default()
}

/// Whether two vCards hold the same modelled fields.
fn same_contact(a: &str, b: &str) -> bool {
    let (a, b) = (first_card(a), first_card(b));
    Card { uid: None, ..a } == Card { uid: None, ..b }
}

/// A new resource for `uid` in `addressbook`, spelled as sync spells the
/// server's hrefs, so the copy it lists later is the same contact.
fn new_resource(addressbook: &Url, uid: &str) -> Url {
    let mut url = addressbook.clone();
    if let Ok(mut segments) = url.path_segments_mut() {
        segments
            .pop_if_empty()
            .push(&format!("{uid}.{VCARD_EXTENSION}"));
    }
    tagmail_dav::normalize_href(&url, url.path()).unwrap_or(url)
}

/// One op's run against the account's server.
struct Exec<'a> {
    stores: &'a Stores,
    removing: &'a Removing,
    dav: &'a dyn CardDav,
    account: &'a CardAccount,
    home: Url,
}

impl Exec<'_> {
    fn url(&self, path: &str) -> Option<Url> {
        self.home.join(path).ok()
    }

    /// Caches what the server holds at `href` now (deleting the cached
    /// copy when it is gone); best effort, the next sync repairs it.
    async fn cache(&self, op: &ContactOp, href: &Url, resource: Option<(Option<String>, String)>) {
        let (account, book_href, key) = (
            self.account.id,
            op.addressbook_href.clone(),
            sync::href(href),
        );
        let card = resource.and_then(|(etag, data)| parse(&key, etag, &data));
        let written = sync::write(&self.stores.cache, self.removing, account, move |tx| {
            let Some(book) = contacts::addressbook(tx, account, &book_href)? else {
                return Ok(());
            };
            match card {
                Some(card) => {
                    // The op's own change follows with its final state.
                    contacts::put_contact(tx, book.id, &card, now_secs(), |row| {
                        sqlite_contacts::payload(row, &[])
                    })?;
                }
                None => {
                    contacts::delete_contacts(tx, book.id, &[key])?;
                }
            }
            Ok(())
        })
        .await;
        if let Err(e) = written {
            tracing::warn!(op = %op.op_id, error = %e, "cannot cache a contact write");
        }
    }

    /// Caches what `href` holds after our PUT: the card written with its
    /// new ETag, or the server copy when the server sent none.
    async fn written(&self, op: &ContactOp, href: &Url, etag: Option<String>, data: &str) {
        let resource = match etag {
            Some(etag) => Some((Some(etag), data.to_owned())),
            None => match self.dav.get(href).await {
                Ok(r) => Some((r.etag, r.data)),
                Err(e) => {
                    tracing::debug!(op = %op.op_id, error = %e, "cannot read a written contact");
                    Some((None, data.to_owned()))
                }
            },
        };
        self.cache(op, href, resource).await;
    }

    async fn run(&self, op: &mut ContactOp) -> Outcome {
        match op.kind {
            ContactOpKind::Create => self.create(op).await,
            ContactOpKind::Update => self.update(op).await,
            ContactOpKind::Delete => self.delete(op).await,
        }
    }

    async fn create(&self, op: &mut ContactOp) -> Outcome {
        let Some(vcard) = op.vcard.clone() else {
            return Outcome::Failed("the op has no vCard".to_owned());
        };
        let target = match &op.href {
            Some(path) => self.url(path),
            None => self
                .url(&op.addressbook_href)
                .map(|book| new_resource(&book, &op.uid)),
        };
        let Some(target) = target else {
            return Outcome::Failed(format!("bad address book {:?}", op.addressbook_href));
        };
        op.href = Some(href(&target));
        match self.dav.put(&target, &vcard, PutCondition::Create).await {
            Ok(etag) => {
                op.if_match = etag.clone();
                self.written(op, &target, etag, &vcard).await;
                Outcome::Done
            }
            Err(DavError::PreconditionFailed) => match self.dav.get(&target).await {
                // Our own write, which landed before a crash.
                Ok(Resource { etag, data, .. }) if same_contact(&data, &vcard) => {
                    op.if_match = etag.clone();
                    self.cache(op, &target, Some((etag, data))).await;
                    Outcome::Done
                }
                Ok(Resource { etag, data, .. }) => {
                    op.conflict_etag = etag;
                    op.conflict_vcard = Some(data);
                    Outcome::Failed(UID_TAKEN.to_owned())
                }
                Err(e) => failure(e),
            },
            Err(DavError::UidConflict { .. }) => Outcome::Failed(UID_TAKEN.to_owned()),
            Err(e) => failure(e),
        }
    }

    /// The server copy at `target` for a 412 or a write without an ETag;
    /// `Err` ends the run.
    async fn theirs(&self, op: &ContactOp, target: &Url) -> Result<Resource, Outcome> {
        match self.dav.get(target).await {
            Ok(r) => Ok(r),
            Err(DavError::NotFound { .. }) => {
                self.cache(op, target, None).await;
                Err(Outcome::Failed(GONE.to_owned()))
            }
            Err(e) => Err(failure(e)),
        }
    }

    /// Keeps the server copy that won on `op`, which fails as a conflict.
    async fn conflict(&self, op: &mut ContactOp, target: &Url, theirs: Resource) -> Outcome {
        self.cache(op, target, Some((theirs.etag.clone(), theirs.data.clone())))
            .await;
        op.conflict_etag = theirs.etag;
        op.conflict_vcard = Some(theirs.data);
        Outcome::Failed(CONFLICT.to_owned())
    }

    /// PUTs over `if_match`. Without an ETag to match, or after a 412, the
    /// server copy is fetched first and the edit merged over it (at most
    /// [`MAX_REBASES`] times), so an edit never overwrites changes it did
    /// not see.
    async fn update(&self, op: &mut ContactOp) -> Outcome {
        let (Some(path), Some(mut vcard)) = (op.href.clone(), op.vcard.clone()) else {
            return Outcome::Failed("the op has no resource or vCard".to_owned());
        };
        let Some(target) = self.url(&path) else {
            return Outcome::Failed(format!("bad resource {path:?}"));
        };
        let mut rebase = op.if_match.is_none();
        for _ in 0..=MAX_REBASES {
            if rebase {
                let theirs = match self.theirs(op, &target).await {
                    Ok(r) => r,
                    Err(outcome) => return outcome,
                };
                // Without the copy the edit was made over, theirs is it:
                // every field the edit sets wins.
                let base = first_card(op.base_vcard.as_deref().unwrap_or(&theirs.data));
                let Some(merged) = merge(&base, &first_card(&vcard), &first_card(&theirs.data))
                else {
                    tracing::info!(op = %op.op_id, "contact edit conflicts with the server copy");
                    return self.conflict(op, &target, theirs).await;
                };
                vcard = vcard::patch(&theirs.data, &merged);
                op.vcard = Some(vcard.clone());
                op.base_vcard = Some(theirs.data);
                op.if_match = theirs.etag;
            }
            let condition = match &op.if_match {
                Some(etag) => PutCondition::IfMatch(etag.clone()),
                // The server sends no ETags; the merge above is all we can do.
                None => PutCondition::Overwrite,
            };
            match self.dav.put(&target, &vcard, condition).await {
                Ok(etag) => {
                    op.if_match = etag.clone();
                    self.written(op, &target, etag, &vcard).await;
                    return Outcome::Done;
                }
                Err(DavError::PreconditionFailed) => rebase = true,
                Err(DavError::NotFound { .. }) => {
                    self.cache(op, &target, None).await;
                    return Outcome::Failed(GONE.to_owned());
                }
                Err(e) => return failure(e),
            }
        }
        Outcome::Retry("the contact keeps changing on the server".to_owned())
    }

    /// DELETEs over `if_match`; after a 412 it goes ahead over a server
    /// copy that changed nothing modelled, else fails as a conflict.
    async fn delete(&self, op: &mut ContactOp) -> Outcome {
        let Some(target) = op.href.as_deref().and_then(|p| self.url(p)) else {
            return Outcome::Failed("the op has no resource".to_owned());
        };
        let mut etag = op.if_match.clone();
        for _ in 0..=MAX_REBASES {
            match self.dav.delete(&target, etag.as_deref()).await {
                Ok(()) | Err(DavError::NotFound { .. }) => {
                    self.cache(op, &target, None).await;
                    return Outcome::Done;
                }
                Err(DavError::PreconditionFailed) => {}
                Err(e) => return failure(e),
            }
            let theirs = match self.dav.get(&target).await {
                Ok(r) => r,
                Err(DavError::NotFound { .. }) => {
                    self.cache(op, &target, None).await;
                    return Outcome::Done;
                }
                Err(e) => return failure(e),
            };
            let unchanged = op
                .base_vcard
                .as_deref()
                .is_some_and(|base| same_contact(base, &theirs.data));
            if !unchanged {
                return self.conflict(op, &target, theirs).await;
            }
            etag = theirs.etag;
        }
        Outcome::Retry("the contact keeps changing on the server".to_owned())
    }
}

/// Prepares a failed op for a retry: an edit that lost a conflict is
/// merged over the server copy that won, our values taking the fields
/// both changed, so the server's other changes and the properties Tagmail
/// does not model survive. `Err` when the op cannot be retried.
pub(crate) fn rebase_for_retry(op: &mut ContactOp) -> std::result::Result<(), &'static str> {
    if op.kind == ContactOpKind::Create && op.conflict_vcard.is_some() {
        return Err("another contact on the server has this UID; discard this op");
    }
    if op.kind == ContactOpKind::Update
        && let (Some(theirs), Some(ours)) = (op.conflict_vcard.clone(), op.vcard.clone())
    {
        let base = first_card(op.base_vcard.as_deref().unwrap_or_default());
        let merged = merge_ours(&base, &first_card(&ours), &first_card(&theirs));
        op.vcard = Some(vcard::patch(&theirs, &merged));
    }
    Ok(())
}

/// Records `outcome` on `op`.
fn settle(op: &mut ContactOp, outcome: Outcome) {
    match outcome {
        Outcome::Done => {
            op.state = OpState::Done;
            op.error = None;
            op.next_at = None;
        }
        Outcome::Retry(error) => {
            op.attempts += 1;
            if op.attempts >= MAX_ATTEMPTS {
                op.state = OpState::Failed;
                op.next_at = None;
            } else {
                op.state = OpState::Pending;
                let wait = i64::try_from(backoff(op.attempts).as_secs()).unwrap_or(i64::MAX);
                op.next_at = Some(now_secs().saturating_add(wait));
            }
            op.error = Some(error);
        }
        Outcome::Failed(error) => {
            op.attempts += 1;
            op.state = OpState::Failed;
            op.next_at = None;
            op.error = Some(error);
        }
    }
}

async fn save(stores: &Stores, op: &ContactOp) {
    let row = op.clone();
    if let Err(e) = stores
        .config
        .write(move |tx| carddav::save_op_state(tx, &row))
        .await
    {
        tracing::error!(op = %op.op_id, error = %e, "cannot record a contact op");
    }
    emit(stores, op).await;
}

/// Runs due ops of `account` on `dav`.
pub(crate) async fn run_account(
    stores: &Stores,
    removing: &Removing,
    dav: &dyn CardDav,
    account: &CardAccount,
    ops: Vec<ContactOp>,
) {
    let Some(home) = account.home() else {
        defer(stores, ops, "the address book home is not known").await;
        return;
    };
    let exec = Exec {
        stores,
        removing,
        dav,
        account,
        home,
    };
    for mut op in ops {
        let op_id = op.op_id.clone();
        let claimed = stores
            .config
            .write(move |tx| carddav::claim_op(tx, &op_id))
            .await;
        if !matches!(claimed, Ok(true)) {
            continue;
        }
        let outcome = exec.run(&mut op).await;
        tracing::info!(op = %op.op_id, kind = op.kind.as_str(), outcome = ?outcome, "contact op ran");
        settle(&mut op, outcome);
        save(stores, &op).await;
    }
}

/// Puts off `ops`, which could not run for `error`, as after a transient
/// failure.
pub(crate) async fn defer(stores: &Stores, ops: Vec<ContactOp>, error: &str) {
    tracing::warn!(error, ops = ops.len(), "contact ops wait");
    for mut op in ops {
        settle(&mut op, Outcome::Retry(error.to_owned()));
        save(stores, &op).await;
    }
}

/// Puts off `ops` until `until` (Unix seconds) without counting an
/// attempt, as while the owner has to confirm the server's host.
pub(crate) async fn postpone(stores: &Stores, ops: Vec<ContactOp>, error: &str, until: i64) {
    for mut op in ops {
        op.state = OpState::Pending;
        op.next_at = Some(until);
        op.error = Some(error.to_owned());
        save(stores, &op).await;
    }
}

/// Pending ops due now.
pub(crate) async fn due(stores: &Stores) -> tagmail_store::Result<Vec<ContactOp>> {
    let now = now_secs();
    stores
        .config
        .read(move |c| carddav::due_ops(c, now, BATCH))
        .await
}

/// When the next pending op is due, Unix seconds.
pub(crate) async fn next_due(stores: &Stores) -> Option<i64> {
    stores.config.read(carddav::next_due).await.ok().flatten()
}

/// Startup: interrupted ops run again, done ones past the `op_seen`
/// retention are dropped.
pub(crate) async fn recover(stores: &Stores) {
    let cutoff = now_secs() - OP_SEEN_SECS;
    if let Err(e) = stores
        .config
        .write(move |tx| carddav::recover_ops(tx, cutoff))
        .await
    {
        tracing::error!(error = %e, "cannot recover contact ops");
    }
}

/// Wakes the event streams for what was logged in `cache.db`.
pub(crate) async fn publish_head(stores: &Stores) {
    match stores.cache.head().await {
        Ok(head) => stores.feed.publish(head),
        Err(e) => tracing::warn!(error = %e, "cannot read the change head"),
    }
}

/// Publishes the op's state as a `contact_op` change, with the `contact`
/// changes of the contact it writes.
pub(crate) async fn emit(stores: &Stores, op: &ContactOp) {
    match sqlite_contacts::log_ops(&stores.config, &stores.cache, vec![op.clone()]).await {
        Ok(head) => stores.feed.publish(head),
        Err(e) => tracing::warn!(op = %op.op_id, error = %e, "cannot publish a contact op change"),
    }
}

/// The ops of `account` that the server does not hold yet.
#[cfg(test)]
pub(crate) async fn open_ops(stores: &Stores, account: tagmail_core::AccountId) -> Vec<ContactOp> {
    stores
        .config
        .read(move |c| carddav::open_ops(c, account))
        .await
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_resources_are_spelled_like_listed_hrefs() {
        let book = Url::parse("https://dav.example.com/ab/main/").unwrap();
        let made = new_resource(&book, "a|b[c]^d\\e@f");
        let listed =
            tagmail_dav::normalize_href(&book, "/ab/main/a%7Cb%5Bc%5D%5Ed%5Ce%40f.vcf").unwrap();
        assert_eq!(href(&made), href(&listed));
    }
}
