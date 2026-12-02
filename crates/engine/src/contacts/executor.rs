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

use tagmail_core::ops::OpState;
use tagmail_core::vcard::{self, Card};
use tagmail_dav::{DavError, PutCondition, Resource};
use tagmail_store::carddav::{self, ContactOp, ContactOpKind};
use tagmail_store::contacts;
use tagmail_store::{ChangeOp, Entity, NewChange, changes};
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

/// A three-way merge of the modelled fields: `ours` was made over `base`,
/// the server now has `theirs`. `None` when a field conflicts.
pub(crate) fn merge(base: &Card, ours: &Card, theirs: &Card) -> Option<Card> {
    Some(Card {
        uid: theirs.uid.clone().or_else(|| ours.uid.clone()),
        formatted_name: pick(
            &base.formatted_name,
            &ours.formatted_name,
            &theirs.formatted_name,
        )?,
        given: pick(&base.given, &ours.given, &theirs.given)?,
        family: pick(&base.family, &ours.family, &theirs.family)?,
        org: pick(&base.org, &ours.org, &theirs.org)?,
        title: pick(&base.title, &ours.title, &theirs.title)?,
        note: pick(&base.note, &ours.note, &theirs.note)?,
        birthday: pick(&base.birthday, &ours.birthday, &theirs.birthday)?,
        emails: pick(&base.emails, &ours.emails, &theirs.emails)?,
        phones: pick(&base.phones, &ours.phones, &theirs.phones)?,
        addresses: pick(&base.addresses, &ours.addresses, &theirs.addresses)?,
        favorite: pick(&base.favorite, &ours.favorite, &theirs.favorite)?,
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

/// A new resource for `uid` in `addressbook`.
fn new_resource(addressbook: &Url, uid: &str) -> Url {
    let mut url = addressbook.clone();
    if let Ok(mut segments) = url.path_segments_mut() {
        segments
            .pop_if_empty()
            .push(&format!("{uid}.{VCARD_EXTENSION}"));
    }
    url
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
                    contacts::put_contact(tx, book.id, &card, now_secs(), |_| None)?;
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

    async fn update(&self, op: &mut ContactOp) -> Outcome {
        let (Some(path), Some(mut vcard)) = (op.href.clone(), op.vcard.clone()) else {
            return Outcome::Failed("the op has no resource or vCard".to_owned());
        };
        let Some(target) = self.url(&path) else {
            return Outcome::Failed(format!("bad resource {path:?}"));
        };
        for _ in 0..=MAX_REBASES {
            let condition = match &op.if_match {
                Some(etag) => PutCondition::IfMatch(etag.clone()),
                None => PutCondition::Overwrite,
            };
            match self.dav.put(&target, &vcard, condition).await {
                Ok(etag) => {
                    op.if_match = etag.clone();
                    self.written(op, &target, etag, &vcard).await;
                    return Outcome::Done;
                }
                Err(DavError::PreconditionFailed) => {}
                Err(DavError::NotFound { .. }) => {
                    self.cache(op, &target, None).await;
                    return Outcome::Failed(GONE.to_owned());
                }
                Err(e) => return failure(e),
            }
            let theirs = match self.dav.get(&target).await {
                Ok(r) => r,
                Err(DavError::NotFound { .. }) => {
                    self.cache(op, &target, None).await;
                    return Outcome::Failed(GONE.to_owned());
                }
                Err(e) => return failure(e),
            };
            let base = first_card(op.base_vcard.as_deref().unwrap_or_default());
            let merged = merge(&base, &first_card(&vcard), &first_card(&theirs.data));
            let Some(merged) = merged else {
                tracing::info!(op = %op.op_id, "contact edit conflicts with the server copy");
                self.cache(
                    op,
                    &target,
                    Some((theirs.etag.clone(), theirs.data.clone())),
                )
                .await;
                op.conflict_etag = theirs.etag;
                op.conflict_vcard = Some(theirs.data);
                return Outcome::Failed(CONFLICT.to_owned());
            };
            vcard = vcard::patch(&theirs.data, &merged);
            op.vcard = Some(vcard.clone());
            op.base_vcard = Some(theirs.data);
            op.if_match = theirs.etag;
        }
        Outcome::Retry("the contact keeps changing on the server".to_owned())
    }

    async fn delete(&self, op: &mut ContactOp) -> Outcome {
        let Some(target) = op.href.as_deref().and_then(|p| self.url(p)) else {
            return Outcome::Failed("the op has no resource".to_owned());
        };
        let mut etag = op.if_match.clone();
        for attempt in 0..2 {
            match self.dav.delete(&target, etag.as_deref()).await {
                Ok(()) | Err(DavError::NotFound { .. }) => {
                    self.cache(op, &target, None).await;
                    return Outcome::Done;
                }
                Err(DavError::PreconditionFailed) if attempt == 0 => {}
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
                self.cache(
                    op,
                    &target,
                    Some((theirs.etag.clone(), theirs.data.clone())),
                )
                .await;
                op.conflict_etag = theirs.etag;
                op.conflict_vcard = Some(theirs.data);
                return Outcome::Failed(CONFLICT.to_owned());
            }
            etag = theirs.etag;
        }
        Outcome::Retry("the contact keeps changing on the server".to_owned())
    }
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

/// Publishes the op's state as a `contact_op` change.
pub(crate) async fn emit(stores: &Stores, op: &ContactOp) {
    let change = NewChange {
        entity: Entity::ContactOp,
        entity_id: op.seq,
        op: ChangeOp::Upsert,
        payload: Some(
            serde_json::json!({
                "opId": op.op_id,
                "accountId": op.account.0,
                "uid": op.uid,
                "state": op.state.as_str(),
                "error": op.error,
            })
            .to_string(),
        ),
    };
    let written = stores
        .cache
        .write(move |tx| changes::append(tx, &change))
        .await;
    match written {
        Ok(_) => publish_head(stores).await,
        Err(e) => tracing::warn!(error = %e, "cannot publish a contact op change"),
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
