//! [`Store`] over the server's `config.db` and `cache.db`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufReader, Read};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::calendar_dto::{CalEventDto, CaldavSettingsDto, CalendarDto};
use crate::contact_dto::{AddressBookDto, CarddavSettingsDto, ContactDto};
use crate::contacts::{ContactSource, Correspondent};
use crate::dto::{
    AccountDto, AccountStateDto, AddressDto, ArchiveModeDto, AuthMethod, ChangeDto, ChangeOpDto,
    EntityDto, LabelDto, MailboxDto, SpecialUseDto, ThreadRowDto, TlsMode,
};
use crate::mime::reduce::CalendarParts;
use crate::signing::{KEY_LEN, UrlKeys};
use crate::sqlite_calendar;
use crate::sqlite_contacts;
use crate::{
    AccountPatch, AccountSummary, AddressBookPatch, CaldavSettingsUpdate, CalendarPatch,
    CarddavSettingsUpdate, ChangeFeed, ChangePage, InvitationContext, MarkDeleting, MessageRecord,
    NewAccount, Secret, Store, StoreResult, ThreadDetail, ThreadRows, View, ViewIndex,
};
use tagmail_core::ops::{self, ArchiveMode};
use tagmail_core::query::{Query, Term};
use tagmail_core::{
    AccountId, ChangeCursor, ChangeFilter, EmailId, Flags, KeywordClass, LabelKey, MessageRowId,
    SpecialUse, ThreadId, classify_keyword, decode_mailbox_name,
};
use tagmail_store::rusqlite::{
    self, Connection, OptionalExtension, named_params, params, params_from_iter,
};
use tagmail_store::{
    BlobKey, BlobStore, CacheDb, Change, ChangeOp, Changes, ConfigDb, DEFAULT_RAW_CAP, Entity,
    MasterKey, NewChange, Sealed, Vault, changes, contacts, search,
};
use zeroize::Zeroizing;

/// Senders listed per thread row.
pub const MAX_SENDERS: usize = 4;
/// Age after which the URL signing key is replaced; the previous key keeps
/// verifying the links signed just before.
pub const URL_KEY_ROTATION_SECS: i64 = 7 * 24 * 60 * 60;
/// Longest merge chain followed when resolving a thread id.
const MAX_MERGE_HOPS: usize = 16;
const URL_KEY: &str = "url_key";
const URL_KEY_PREVIOUS: &str = "url_key_previous";
const URL_KEY_CREATED: &str = "url_key_created";

pub struct SqliteStore {
    config: Arc<ConfigDb>,
    cache: Arc<CacheDb>,
    vault: Arc<Vault>,
    blobs: Arc<BlobStore>,
    /// Woken after account changes are logged; set once the feed exists.
    feed: OnceLock<Arc<ChangeFeed>>,
}

const ACCOUNT_COLUMNS: &str = "id, name, imap_host, imap_port, imap_tls, smtp_host, smtp_port, \
     smtp_tls, username, max_connections, email, status, auth_method, personal_namespace, \
     archive_mode, position";

fn tls_mode(value: &str) -> rusqlite::Result<TlsMode> {
    match value {
        "tls" => Ok(TlsMode::Tls),
        "starttls" => Ok(TlsMode::Starttls),
        other => Err(rusqlite::Error::InvalidColumnType(
            0,
            format!("tls mode {other:?}"),
            rusqlite::types::Type::Text,
        )),
    }
}

/// A row selected with [`ACCOUNT_COLUMNS`]; an archive mode left to the
/// mailboxes reads as `MoveArchive` until [`SqliteStore::detect_archive_modes`].
fn account_dto(r: &rusqlite::Row<'_>) -> rusqlite::Result<AccountDto> {
    let status: String = r.get(11)?;
    let auth_method: String = r.get(12)?;
    let archive_mode: Option<String> = r.get(14)?;
    Ok(AccountDto {
        id: r.get(0)?,
        name: r.get(1)?,
        imap_host: r.get(2)?,
        imap_port: r.get(3)?,
        imap_tls: tls_mode(&r.get::<_, String>(4)?)?,
        smtp_host: r.get(5)?,
        smtp_port: r.get(6)?,
        smtp_tls: tls_mode(&r.get::<_, String>(7)?)?,
        username: r.get(8)?,
        max_connections: r.get(9)?,
        email: r.get(10)?,
        status: AccountStateDto::parse(&status).unwrap_or(AccountStateDto::Disabled),
        auth_method: AuthMethod::parse(&auth_method).ok_or_else(|| {
            rusqlite::Error::InvalidColumnType(
                12,
                format!("auth method {auth_method:?}"),
                rusqlite::types::Type::Text,
            )
        })?,
        personal_namespace: r.get(13)?,
        archive_mode: archive_mode
            .and_then(|m| m.parse::<ArchiveMode>().ok())
            .map(ArchiveModeDto::from)
            .unwrap_or_default(),
        position: r.get(15)?,
    })
}

fn read_account(conn: &Connection, id: AccountId) -> rusqlite::Result<Option<AccountDto>> {
    conn.query_row(
        &format!("SELECT {ACCOUNT_COLUMNS} FROM account WHERE id = ?1"),
        [id.0],
        account_dto,
    )
    .optional()
}

/// Points the account's default identity at `email`: an identity with that
/// address becomes the default, else the default's address changes.
fn move_default_identity(conn: &Connection, id: AccountId, email: &str) -> rusqlite::Result<()> {
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM identity WHERE account_id = ?1 AND address = ?2 COLLATE NOCASE",
            params![id.0, email],
            |r| r.get(0),
        )
        .optional()?;
    match existing {
        Some(identity) => {
            conn.execute(
                "UPDATE identity SET is_default = 0 WHERE account_id = ?1 AND id != ?2",
                params![id.0, identity],
            )?;
            conn.execute(
                "UPDATE identity SET is_default = 1 WHERE id = ?1",
                [identity],
            )?;
        }
        None => {
            let changed = conn.execute(
                "UPDATE identity SET address = ?2 WHERE account_id = ?1 AND is_default = 1",
                params![id.0, email],
            )?;
            if changed == 0 {
                conn.execute(
                    "INSERT INTO identity (account_id, address, is_default) VALUES (?1, ?2, 1)",
                    params![id.0, email],
                )?;
            }
        }
    }
    Ok(())
}

impl SqliteStore {
    /// Unlocks the credential data key in `config`, creating it on first
    /// start.
    pub async fn open(
        config: ConfigDb,
        cache: CacheDb,
        blobs: BlobStore,
        master: &MasterKey,
    ) -> tagmail_store::Result<SqliteStore> {
        let vault = Vault::unlock(&config, master).await?;
        Ok(SqliteStore {
            config: Arc::new(config),
            cache: Arc::new(cache),
            vault: Arc::new(vault),
            blobs: Arc::new(blobs),
            feed: OnceLock::new(),
        })
    }

    /// The feed to wake after account changes; the first call wins.
    pub fn set_feed(&self, feed: Arc<ChangeFeed>) {
        let _ = self.feed.set(feed);
    }

    /// Sets the archive mode of `accounts` without a configured one from
    /// their mailboxes (`ArchiveMode::detect`).
    async fn detect_archive_modes(&self, accounts: &mut [AccountDto]) -> StoreResult<()> {
        let unset: HashSet<i64> = self
            .config
            .read(|conn| {
                let mut stmt =
                    conn.prepare_cached("SELECT id FROM account WHERE archive_mode IS NULL")?;
                let rows = stmt.query_map([], |r| r.get(0))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await?;
        let with_all: HashSet<i64> = self
            .cache
            .read(|conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT account_id, special_use FROM mailbox WHERE special_use IS NOT NULL",
                )?;
                let rows =
                    stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
                let mut out = HashSet::new();
                for row in rows {
                    let (account, special) = row?;
                    if special.parse::<SpecialUse>().ok() == Some(SpecialUse::All) {
                        out.insert(account);
                    }
                }
                Ok(out)
            })
            .await?;
        for a in accounts.iter_mut().filter(|a| unset.contains(&a.id)) {
            a.archive_mode = ArchiveMode::detect(None, with_all.contains(&a.id)).into();
        }
        Ok(())
    }

    /// Logs an account upsert and wakes the event streams.
    async fn emit_account(&self, account: &mut AccountDto) -> StoreResult<()> {
        self.detect_archive_modes(std::slice::from_mut(account))
            .await?;
        self.emit(NewChange {
            entity: Entity::Account,
            entity_id: account.id,
            op: ChangeOp::Upsert,
            payload: Some(serde_json::to_string(account)?),
        })
        .await
    }

    /// Logs `change` and wakes the event streams.
    async fn emit(&self, change: NewChange) -> StoreResult<()> {
        self.emit_all(vec![change]).await
    }

    /// Logs `changes` in order and wakes the event streams.
    async fn emit_all(&self, changes: Vec<NewChange>) -> StoreResult<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let epoch = self.cache.epoch();
        let head = self
            .cache
            .write(move |tx| {
                changes::append_all(tx, &changes)?;
                changes::head(tx, epoch)
            })
            .await?;
        if let Some(feed) = self.feed.get() {
            feed.publish(head);
        }
        Ok(())
    }

    /// The unsettled contact ops, then what `rows` read from the cache
    /// show under them.
    async fn contact_view<F>(&self, rows: F) -> StoreResult<sqlite_contacts::View>
    where
        F: FnOnce(&rusqlite::Connection) -> tagmail_store::Result<Vec<contacts::ContactRow>>
            + Send
            + 'static,
    {
        let ops = self
            .config
            .read(|c| tagmail_store::carddav::unsettled_ops(c, None))
            .await?;
        let rows = self.cache.read(rows).await?;
        Ok(sqlite_contacts::view(rows, &ops))
    }

    /// Dismisses a reminder on every device: `None` for an unknown key,
    /// false when it was dismissed already.
    pub async fn dismiss_reminder(&self, key: String, now: i64) -> StoreResult<Option<bool>> {
        let Some(alarm) = self
            .cache
            .read(move |c| tagmail_store::alarms::alarm_by_key(c, &key))
            .await?
        else {
            return Ok(None);
        };
        let acked = alarm.clone();
        if !self
            .config
            .write(move |tx| tagmail_store::alarms::ack(tx, &acked, now))
            .await?
        {
            return Ok(Some(false));
        }
        let payload = crate::calendar_dto::ReminderDto {
            alarm_key: alarm.key,
            account_id: alarm.account.0,
            title: alarm.title,
            start: alarm.start,
            fire_at: alarm.fire_at,
            devices: Vec::new(),
        };
        self.emit(NewChange {
            entity: Entity::Reminder,
            entity_id: 0,
            op: ChangeOp::Delete,
            payload: Some(serde_json::to_string(&payload)?),
        })
        .await?;
        Ok(Some(true))
    }

    /// Message blobs, shared with the engine.
    pub fn blobs(&self) -> &Arc<BlobStore> {
        &self.blobs
    }

    pub fn config(&self) -> &Arc<ConfigDb> {
        &self.config
    }

    pub fn cache(&self) -> &Arc<CacheDb> {
        &self.cache
    }

    /// The unlocked credential vault, shared with the engine.
    pub fn vault(&self) -> &Arc<Vault> {
        &self.vault
    }

    /// Decrypts an account's stored password.
    pub async fn account_secret(&self, id: AccountId) -> StoreResult<crate::Secret> {
        let sealed = self
            .config
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT secret_ct, secret_nonce FROM account WHERE id = ?1",
                    [id.0],
                    |r| {
                        Ok(Sealed {
                            ciphertext: r.get(0)?,
                            nonce: r.get(1)?,
                        })
                    },
                )?)
            })
            .await?;
        let plain = self.vault.open(id, &sealed)?;
        Ok(crate::Secret::new(plain.as_str().to_owned()))
    }

    /// Seals `refresh_token` over the stored secret of an OAuth account
    /// (a reconnect). `false` when the account is missing, being deleted
    /// or not an OAuth account; nothing changes then.
    pub async fn replace_oauth_secret(
        &self,
        id: AccountId,
        refresh_token: &crate::Secret,
    ) -> StoreResult<bool> {
        let sealed = self.vault.seal(id, refresh_token.expose())?;
        Ok(self
            .config
            .write(move |tx| {
                Ok(tx.execute(
                    "UPDATE account SET secret_ct = ?2, secret_nonce = ?3 \
                     WHERE id = ?1 AND auth_method != 'password' AND status != ?4",
                    params![
                        id.0,
                        sealed.ciphertext,
                        sealed.nonce,
                        AccountStateDto::Deleting.as_str()
                    ],
                )? == 1)
            })
            .await?)
    }

    /// Closes both databases once nothing else (the engine) holds them.
    pub async fn close(self) -> tagmail_store::Result<()> {
        match (Arc::try_unwrap(self.config), Arc::try_unwrap(self.cache)) {
            (Ok(config), Ok(cache)) => {
                config.close().await?;
                cache.close().await
            }
            _ => {
                tracing::warn!("databases still in use at shutdown; not closing explicitly");
                Ok(())
            }
        }
    }
}

fn entity_dto(e: Entity) -> EntityDto {
    match e {
        Entity::Account => EntityDto::Account,
        Entity::Mailbox => EntityDto::Mailbox,
        Entity::Thread => EntityDto::Thread,
        Entity::Message => EntityDto::Message,
        Entity::Label => EntityDto::Label,
        Entity::Outbox => EntityDto::Outbox,
        Entity::Op => EntityDto::Op,
        Entity::LabelJob => EntityDto::LabelJob,
        Entity::FolderJob => EntityDto::FolderJob,
        Entity::Identity => EntityDto::Identity,
        Entity::Calendar => EntityDto::Calendar,
        Entity::Event => EntityDto::Event,
        Entity::CalOp => EntityDto::CalOp,
        Entity::Reminder => EntityDto::Reminder,
        Entity::Contact => EntityDto::Contact,
        Entity::AddressBook => EntityDto::AddressBook,
        Entity::ContactOp => EntityDto::ContactOp,
    }
}

fn change_dto(c: Change) -> tagmail_store::Result<ChangeDto> {
    let payload = c
        .payload
        .map(|p| {
            serde_json::from_str(&p).map_err(|e| {
                tagmail_store::Error::Corrupt(format!("change {} payload: {e}", c.seq))
            })
        })
        .transpose()?;
    Ok(ChangeDto {
        seq: c.seq,
        entity: entity_dto(c.entity),
        id: c.entity_id,
        op: match c.op {
            ChangeOp::Upsert => ChangeOpDto::Upsert,
            ChangeOp::Delete => ChangeOpDto::Delete,
            ChangeOp::Merged { target } => ChangeOpDto::Merged { target },
            ChangeOp::Bulk { mailbox } => ChangeOpDto::Bulk { mailbox },
        },
        payload,
    })
}

fn special_use_dto(u: SpecialUse) -> SpecialUseDto {
    match u {
        SpecialUse::All => SpecialUseDto::All,
        SpecialUse::Archive => SpecialUseDto::Archive,
        SpecialUse::Drafts => SpecialUseDto::Drafts,
        SpecialUse::Flagged => SpecialUseDto::Flagged,
        SpecialUse::Important => SpecialUseDto::Important,
        SpecialUse::Junk => SpecialUseDto::Junk,
        SpecialUse::Sent => SpecialUseDto::Sent,
        SpecialUse::Trash => SpecialUseDto::Trash,
    }
}

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(",")
}

fn snapshot<T>(
    conn: &Connection,
    f: impl FnOnce(&Connection) -> tagmail_store::Result<T>,
) -> tagmail_store::Result<T> {
    let tx = conn.unchecked_transaction()?;
    let out = f(&tx)?;
    tx.finish()?;
    Ok(out)
}

fn senders(from_json: Option<&str>, thread: i64) -> Vec<AddressDto> {
    match from_json.map(serde_json::from_str::<Vec<AddressDto>>) {
        None => Vec::new(),
        Some(Ok(addrs)) => addrs,
        Some(Err(e)) => {
            tracing::warn!(thread, error = %e, "unreadable message from_json");
            Vec::new()
        }
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Columns of [`message_record`], over `message m`.
const MESSAGE_COLUMNS: &str = "m.id, m.account_id, coalesce(m.thread_id, 0), m.date, m.subject, \
     m.snippet, m.from_json, m.to_json, m.cc_json, m.has_attachment, m.has_calendar, \
     EXISTS (SELECT 1 FROM location l WHERE l.message_id = m.id AND (l.flags & :seen) = 0), \
     EXISTS (SELECT 1 FROM location l WHERE l.message_id = m.id AND (l.flags & :flagged) != 0)";

fn message_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRecord> {
    let id: i64 = r.get(0)?;
    let addresses = |i| -> rusqlite::Result<Vec<AddressDto>> {
        Ok(senders(r.get::<_, Option<String>>(i)?.as_deref(), id))
    };
    Ok(MessageRecord {
        id: MessageRowId(id),
        account_id: AccountId(r.get(1)?),
        thread_id: ThreadId(r.get(2)?),
        date: r.get(3)?,
        subject: r.get(4)?,
        snippet: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
        from: addresses(6)?,
        to: addresses(7)?,
        cc: addresses(8)?,
        has_attachment: r.get(9)?,
        has_calendar: r.get(10)?,
        unread: r.get(11)?,
        starred: r.get(12)?,
    })
}

const SEEN: i64 = Flags::SEEN.bits() as i64;
const FLAGGED: i64 = Flags::FLAGGED.bits() as i64;

fn random_key() -> Zeroizing<[u8; KEY_LEN]> {
    Zeroizing::new(*MasterKey::generate().expose())
}

fn decode_key(hex_key: &str) -> tagmail_store::Result<Zeroizing<[u8; KEY_LEN]>> {
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    hex::decode_to_slice(hex_key, key.as_mut_slice())
        .map_err(|_| tagmail_store::Error::Corrupt("url signing key".to_owned()))?;
    Ok(key)
}

fn meta(tx: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    tx.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()
}

fn set_meta(tx: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

/// Reads the URL signing keys, creating the first or rotating a key older
/// than [`URL_KEY_ROTATION_SECS`] at `now`.
pub fn url_keys_at(tx: &Connection, now: i64) -> tagmail_store::Result<UrlKeys> {
    let current = meta(tx, URL_KEY)?;
    let created: Option<i64> = meta(tx, URL_KEY_CREATED)?.and_then(|c| c.parse().ok());
    let due = created.is_none_or(|c| now - c >= URL_KEY_ROTATION_SECS);
    if let Some(current) = current.as_deref().filter(|_| !due) {
        return Ok(UrlKeys {
            current: decode_key(current)?,
            previous: meta(tx, URL_KEY_PREVIOUS)?
                .as_deref()
                .map(decode_key)
                .transpose()?,
        });
    }
    let fresh = random_key();
    set_meta(tx, URL_KEY, &hex::encode(fresh.as_slice()))?;
    set_meta(tx, URL_KEY_CREATED, &now.to_string())?;
    let previous = match current {
        Some(old) => {
            set_meta(tx, URL_KEY_PREVIOUS, &old)?;
            Some(decode_key(&old)?)
        }
        None => None,
    };
    Ok(UrlKeys {
        current: fresh,
        previous,
    })
}

fn thread_rows(conn: &Connection, ids: &[ThreadId]) -> tagmail_store::Result<Vec<ThreadRowDto>> {
    let ids: Vec<i64> = ids.iter().map(|t| t.0).collect();
    let list = placeholders(ids.len());
    let mut rows: HashMap<i64, ThreadRowDto> = HashMap::new();

    let mut stmt = conn.prepare(&format!(
        "SELECT id, account_id, subject_norm, last_date, msg_count, unread_count, starred \
         FROM thread WHERE merged_into IS NULL AND id IN ({list})"
    ))?;
    let threads = stmt.query_map(params_from_iter(&ids), |r| {
        Ok(ThreadRowDto {
            id: r.get(0)?,
            account_id: r.get(1)?,
            subject: r.get(2)?,
            snippet: String::new(),
            last_date: r.get(3)?,
            message_count: r.get(4)?,
            unread_count: r.get(5)?,
            starred: r.get(6)?,
            has_attachment: false,
            senders: Vec::new(),
            labels: Vec::new(),
            mailbox_ids: Vec::new(),
        })
    })?;
    for t in threads {
        let t = t?;
        rows.insert(t.id, t);
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT thread_id, subject, snippet, from_json, has_attachment FROM message \
         WHERE tombstoned_at IS NULL AND thread_id IN ({list}) ORDER BY thread_id, date, id"
    ))?;
    let mut messages = stmt.query(params_from_iter(&ids))?;
    while let Some(m) = messages.next()? {
        let Some(row) = rows.get_mut(&m.get::<_, i64>(0)?) else {
            continue;
        };
        if let Some(subject) = m.get::<_, Option<String>>(1)? {
            row.subject = subject;
        }
        row.snippet = m.get::<_, Option<String>>(2)?.unwrap_or_default();
        row.has_attachment |= m.get::<_, bool>(4)?;
        for addr in senders(m.get::<_, Option<String>>(3)?.as_deref(), row.id) {
            if row.senders.len() < MAX_SENDERS
                && !row
                    .senders
                    .iter()
                    .any(|s| s.email.eq_ignore_ascii_case(&addr.email))
            {
                row.senders.push(addr);
            }
        }
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT DISTINCT m.thread_id, l.label_key FROM message m \
         JOIN message_label ml ON ml.message_id = m.id \
         JOIN label l ON l.id = ml.label_id \
         WHERE m.tombstoned_at IS NULL AND m.thread_id IN ({list}) \
         ORDER BY m.thread_id, l.label_key"
    ))?;
    let labels = stmt.query_map(params_from_iter(&ids), |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    for label in labels {
        let (thread, key) = label?;
        if let Some(row) = rows.get_mut(&thread) {
            row.labels.push(key);
        }
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT thread_id, mailbox_id FROM thread_mailbox WHERE thread_id IN ({list}) \
         ORDER BY thread_id, mailbox_id"
    ))?;
    let mailboxes = stmt.query_map(params_from_iter(&ids), |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    })?;
    for m in mailboxes {
        let (thread, mailbox) = m?;
        if let Some(row) = rows.get_mut(&thread) {
            row.mailbox_ids.push(mailbox);
        }
    }

    Ok(ids.iter().filter_map(|id| rows.remove(id)).collect())
}

/// `account.server_saves_sent` for providers known to file submitted mail
/// in Sent themselves (Gmail); `None` = probe on the first send.
fn saves_sent_preset(imap_host: &str) -> Option<bool> {
    let host = imap_host.trim_end_matches('.').to_ascii_lowercase();
    ["imap.gmail.com", "imap.googlemail.com"]
        .contains(&host.as_str())
        .then_some(true)
}

impl SqliteStore {
    /// Label keys `(from, to)` of the running rename (`to`) and delete
    /// jobs: a renamed label's view also shows messages still carrying the
    /// old keyword, and labels being removed are no longer listed.
    async fn label_jobs(&self) -> StoreResult<Vec<(String, Option<String>)>> {
        let rows: Vec<(String, Option<String>)> = self
            .config
            .read(|conn| {
                let mut stmt = conn.prepare_cached("SELECT from_kw, to_kw FROM label_job")?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .await?;
        let key = |kw: &str| {
            tagmail_core::Keyword::new(kw)
                .ok()
                .map(|k| match classify_keyword(&k) {
                    KeywordClass::Label { key, .. } => key.to_string(),
                    KeywordClass::Hidden => LabelKey::of(kw).to_string(),
                })
        };
        Ok(rows
            .into_iter()
            .filter_map(|(from, to)| Some((key(&from)?, to.as_deref().and_then(key))))
            .collect())
    }

    /// `account.personal_namespace` of every account.
    async fn namespaces(&self) -> StoreResult<search::Namespaces> {
        Ok(self
            .config
            .read(|conn| {
                let mut stmt = conn.prepare_cached("SELECT id, personal_namespace FROM account")?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await?)
    }

    /// The blob key of message `id`'s raw message; `None` if no such row.
    async fn raw_key(&self, id: MessageRowId) -> StoreResult<Option<BlobKey>> {
        let identity: Option<(i64, String)> = self
            .cache
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT account_id, email_id FROM message WHERE id = ?1",
                        [id.0],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?)
            })
            .await?;
        let Some((account, email_id)) = identity else {
            return Ok(None);
        };
        let email_id = EmailId::parse(&email_id)?;
        Ok(Some(BlobKey::for_message(AccountId(account), &email_id)))
    }
}

impl Store for SqliteStore {
    async fn head(&self) -> StoreResult<ChangeCursor> {
        Ok(self.cache.head().await?)
    }

    async fn view_index(&self, view: View) -> StoreResult<ViewIndex> {
        let epoch = self.cache.epoch();
        let (account, view) = match view {
            View::Account(id, inner) => (Some(id), *inner),
            view => (None, view),
        };
        let renamed_from: Vec<String> = match &view {
            View::Label(key) => self
                .label_jobs()
                .await?
                .into_iter()
                .filter(|(_, to)| to.as_deref() == Some(key.as_str()))
                .map(|(from, _)| from)
                .collect(),
            _ => Vec::new(),
        };
        let namespaces = match &view {
            View::Label(_) | View::Search(_) => self.namespaces().await?,
            _ => search::Namespaces::new(),
        };
        Ok(self
            .cache
            .read(move |conn| {
                snapshot(conn, |conn| {
                    let cursor = changes::head(conn, epoch)?;
                    let ids = match view {
                        View::Inbox => {
                            let mut stmt = conn.prepare_cached(
                                "SELECT tm.thread_id FROM thread_mailbox tm \
                                 JOIN mailbox mb ON mb.id = tm.mailbox_id \
                                 WHERE mb.name = 'INBOX' COLLATE NOCASE \
                                 AND (?1 IS NULL OR mb.account_id = ?1) \
                                 ORDER BY tm.last_date DESC, tm.thread_id",
                            )?;
                            stmt.query_map([account.map(|a| a.0)], |r| r.get(0).map(ThreadId))?
                                .collect::<rusqlite::Result<Vec<_>>>()?
                        }
                        View::Label(key) => {
                            let label = std::iter::once(key.as_str().to_owned())
                                .chain(renamed_from)
                                .map(|k| Query::Term(Term::Label(k)))
                                .collect::<Vec<_>>();
                            let label = if label.len() == 1 {
                                label.into_iter().next().unwrap_or(Query::And(Vec::new()))
                            } else {
                                Query::Or(label)
                            };
                            search::search_threads(
                                conn,
                                &label,
                                account,
                                search::MAX_HITS,
                                &namespaces,
                            )?
                            .threads
                        }
                        View::Search(query) => {
                            search::search_threads(
                                conn,
                                &query,
                                account,
                                search::MAX_HITS,
                                &namespaces,
                            )?
                            .threads
                        }
                        View::Mailbox(mailbox) => {
                            let mut stmt = conn.prepare_cached(
                                "SELECT thread_id FROM thread_mailbox WHERE mailbox_id = ?1 \
                                 ORDER BY last_date DESC, thread_id",
                            )?;
                            stmt.query_map([mailbox.0], |r| r.get(0).map(ThreadId))?
                                .collect::<rusqlite::Result<Vec<_>>>()?
                        }
                        View::Account(..) => Vec::new(),
                    };
                    Ok(ViewIndex { cursor, ids })
                })
            })
            .await?)
    }

    async fn mailboxes(&self) -> StoreResult<Vec<MailboxDto>> {
        let namespaces = self.namespaces().await?;
        let (rows, counts, unread) = self
            .cache
            .read(|conn| {
                snapshot(conn, |conn| {
                    let mut stmt = conn.prepare_cached(
                        "SELECT id, account_id, name, delimiter, special_use FROM mailbox \
                         ORDER BY account_id, id",
                    )?;
                    let rows = stmt
                        .query_map([], |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, i64>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, Option<String>>(3)?,
                                r.get::<_, Option<String>>(4)?
                                    .and_then(|s| s.parse::<SpecialUse>().ok()),
                            ))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    // Expunged messages lose their location; `\Deleted` ones
                    // keep it, as IMAP STATUS MESSAGES counts them.
                    let mut stmt = conn.prepare_cached(
                        "SELECT mailbox_id, count(*) FROM location GROUP BY mailbox_id",
                    )?;
                    let counts = stmt
                        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?)))?
                        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
                    // A thread counts once per mailbox, however many of its
                    // messages there are unread.
                    let mut stmt = conn.prepare_cached(
                        "SELECT l.mailbox_id, count(DISTINCT m.thread_id) FROM location l \
                         JOIN message m ON m.id = l.message_id \
                         WHERE (l.flags & 1) = 0 AND (l.flags & 16) = 0 \
                           AND m.tombstoned_at IS NULL AND m.thread_id IS NOT NULL \
                         GROUP BY l.mailbox_id",
                    )?;
                    let unread = stmt
                        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?)))?
                        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
                    Ok((rows, counts, unread))
                })
            })
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for account in rows.chunk_by(|a, b| a.1 == b.1) {
            let namespace = namespaces.get(&account[0].1).and_then(Option::as_deref);
            let paths = ops::display_paths(
                account.iter().map(|(_, _, name, delimiter, _)| {
                    (name.as_str(), search::delimiter_char(delimiter.as_deref()))
                }),
                namespace,
            );
            for ((id, account_id, name, delimiter, special), path) in account.iter().zip(paths) {
                let delim = search::delimiter_char(delimiter.as_deref());
                out.push(MailboxDto {
                    id: *id,
                    account_id: *account_id,
                    name: decode_mailbox_name(name),
                    delimiter: delimiter.clone(),
                    special_use: special.map(special_use_dto),
                    path,
                    hidden: ops::is_housekeeping(name, *special, delim, namespace),
                    role: ops::role_of(name, *special, delim, namespace).map(Into::into),
                    messages: counts.get(id).copied().unwrap_or(0),
                    unread: unread.get(id).copied().unwrap_or(0),
                });
            }
        }
        Ok(out)
    }

    async fn labels(&self) -> StoreResult<Vec<LabelDto>> {
        let derived = self
            .cache
            .read(|conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT l.label_key, l.keyword, m.name, l.account_id FROM label l \
                     LEFT JOIN mailbox m ON m.id = l.mailbox_id",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        let registry = self
            .config
            .read(|conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT label_key, display_name, color, account_id FROM label_registry \
                     ORDER BY account_id",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        let mut labels: BTreeMap<String, LabelDto> = BTreeMap::new();
        let mut accounts: HashMap<String, BTreeSet<i64>> = HashMap::new();
        for (key, keyword, mailbox, account) in derived {
            let name = match (keyword, mailbox) {
                (Some(keyword), _) => match tagmail_core::Keyword::new(keyword.clone()) {
                    Ok(kw) => match classify_keyword(&kw) {
                        KeywordClass::Label { name, .. } => name,
                        KeywordClass::Hidden => continue,
                    },
                    Err(_) => keyword,
                },
                (None, Some(mailbox)) => decode_mailbox_name(&mailbox),
                (None, None) => key.clone(),
            };
            accounts.entry(key.clone()).or_default().insert(account);
            labels.entry(key.clone()).or_insert(LabelDto {
                key,
                name,
                color: None,
                account_ids: Vec::new(),
            });
        }
        let mut registered = HashSet::new();
        for (key, name, color, account) in registry {
            accounts.entry(key.clone()).or_default().insert(account);
            if registered.insert(key.clone()) {
                labels.insert(
                    key.clone(),
                    LabelDto {
                        key,
                        name,
                        color,
                        account_ids: Vec::new(),
                    },
                );
            }
        }
        for label in labels.values_mut() {
            if let Some(ids) = accounts.remove(&label.key) {
                label.account_ids = ids.into_iter().collect();
            }
        }
        for (from, _) in self.label_jobs().await? {
            if !registered.contains(&from) {
                labels.remove(&from);
            }
        }
        Ok(labels.into_values().collect())
    }

    async fn threads(&self, ids: Vec<ThreadId>) -> StoreResult<ThreadRows> {
        let epoch = self.cache.epoch();
        Ok(self
            .cache
            .read(move |conn| {
                snapshot(conn, |conn| {
                    Ok(ThreadRows {
                        cursor: changes::head(conn, epoch)?,
                        rows: thread_rows(conn, &ids)?,
                    })
                })
            })
            .await?)
    }

    async fn changes_since(
        &self,
        since: ChangeCursor,
        limit: usize,
        filter: ChangeFilter,
    ) -> StoreResult<ChangePage> {
        Ok(
            match self.cache.changes_since(since, limit, filter).await? {
                Changes::Gone => ChangePage::Gone,
                Changes::Page {
                    changes,
                    next,
                    more,
                } => ChangePage::Page {
                    changes: changes
                        .into_iter()
                        .map(change_dto)
                        .collect::<tagmail_store::Result<_>>()?,
                    next,
                    more,
                },
            },
        )
    }

    async fn accounts(&self) -> StoreResult<Vec<AccountSummary>> {
        let mut accounts = self
            .config
            .read(|conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, name, status, email FROM account ORDER BY position, id",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok(AccountSummary {
                        id: AccountId(r.get(0)?),
                        name: r.get(1)?,
                        status: r.get(2)?,
                        email: r.get(3)?,
                        mailboxes_initial: 0,
                        mailboxes_catchup: 0,
                        mailboxes_live: 0,
                        text_pending: 0,
                    })
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        let counts = self
            .cache
            .read(|conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT account_id, sync_state, count(*) FROM mailbox GROUP BY 1, 2",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, u32>(2)?,
                    ))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        let text_pending = self
            .cache
            .read(|conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT account_id, count(*) FROM message \
                     WHERE text_blob IS NULL AND tombstoned_at IS NULL GROUP BY account_id",
                )?;
                let rows =
                    stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?)))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        for (account, state, n) in counts {
            if let Some(a) = accounts.iter_mut().find(|a| a.id.0 == account) {
                match state.as_str() {
                    "initial" => a.mailboxes_initial = n,
                    "catchup" => a.mailboxes_catchup = n,
                    _ => a.mailboxes_live = n,
                }
            }
        }
        for (account, n) in text_pending {
            if let Some(a) = accounts.iter_mut().find(|a| a.id.0 == account) {
                a.text_pending = n;
            }
        }
        Ok(accounts)
    }

    async fn message(&self, id: MessageRowId) -> StoreResult<Option<MessageRecord>> {
        Ok(self
            .cache
            .read(move |conn| {
                let mut stmt = conn.prepare_cached(&format!(
                    "SELECT {MESSAGE_COLUMNS} FROM message m \
                     WHERE m.id = :id AND m.tombstoned_at IS NULL"
                ))?;
                Ok(stmt
                    .query_row(
                        named_params! {":id": id.0, ":seen": SEEN, ":flagged": FLAGGED},
                        message_record,
                    )
                    .optional()?)
            })
            .await?)
    }

    async fn thread_detail(&self, id: ThreadId) -> StoreResult<Option<ThreadDetail>> {
        Ok(self
            .cache
            .read(move |conn| {
                snapshot(conn, |conn| {
                    let mut thread = id;
                    for _ in 0..MAX_MERGE_HOPS {
                        let merged: Option<Option<i64>> = conn
                            .query_row(
                                "SELECT merged_into FROM thread WHERE id = ?1",
                                [thread.0],
                                |r| r.get(0),
                            )
                            .optional()?;
                        match merged {
                            None => return Ok(None),
                            Some(Some(target)) => thread = ThreadId(target),
                            Some(None) => break,
                        }
                    }
                    let Some(row) = thread_rows(conn, &[thread])?.pop() else {
                        return Ok(None);
                    };
                    let mut stmt = conn.prepare_cached(&format!(
                        "SELECT {MESSAGE_COLUMNS} FROM message m \
                         WHERE m.thread_id = :id AND m.tombstoned_at IS NULL \
                         ORDER BY m.date, m.id"
                    ))?;
                    let messages = stmt
                        .query_map(
                            named_params! {":id": thread.0, ":seen": SEEN, ":flagged": FLAGGED},
                            message_record,
                        )?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok((!messages.is_empty()).then_some(ThreadDetail { row, messages }))
                })
            })
            .await?)
    }

    async fn raw_message(&self, id: MessageRowId) -> StoreResult<Option<Vec<u8>>> {
        let Some(key) = self.raw_key(id).await? else {
            return Ok(None);
        };
        let blobs = self.blobs.clone();
        let raw = tokio::task::spawn_blocking(move || {
            let Some(reader) = blobs.open_raw(&key)? else {
                return Ok(None);
            };
            let mut raw = Vec::new();
            reader.take(DEFAULT_RAW_CAP + 1).read_to_end(&mut raw)?;
            if raw.len() as u64 > DEFAULT_RAW_CAP {
                return Err(tagmail_store::Error::BlobTooLarge {
                    cap: DEFAULT_RAW_CAP,
                });
            }
            Ok::<_, tagmail_store::Error>(Some(raw))
        })
        .await??;
        Ok(raw)
    }

    async fn render_source(&self, id: MessageRowId) -> StoreResult<Option<Vec<u8>>> {
        let Some(key) = self.raw_key(id).await? else {
            return Ok(None);
        };
        let blobs = self.blobs.clone();
        Ok(tokio::task::spawn_blocking(move || {
            let Some(reader) = blobs.open_raw(&key)? else {
                return Ok(None);
            };
            let reduced =
                crate::mime::reduce::reduce(BufReader::new(reader.take(DEFAULT_RAW_CAP)))?;
            Ok::<_, tagmail_store::Error>(Some(reduced))
        })
        .await??)
    }

    async fn calendar_source(&self, id: MessageRowId) -> StoreResult<Option<CalendarParts>> {
        let Some(key) = self.raw_key(id).await? else {
            return Ok(None);
        };
        let blobs = self.blobs.clone();
        Ok(tokio::task::spawn_blocking(move || {
            let Some(reader) = blobs.open_raw(&key)? else {
                return Ok(None);
            };
            let parts =
                crate::mime::reduce::calendar_parts(BufReader::new(reader.take(DEFAULT_RAW_CAP)))?;
            Ok::<_, tagmail_store::Error>(Some(parts))
        })
        .await??)
    }

    async fn url_keys(&self) -> StoreResult<UrlKeys> {
        let now = now_secs();
        Ok(self.config.write(move |tx| url_keys_at(tx, now)).await?)
    }

    async fn image_senders(&self) -> StoreResult<Vec<String>> {
        Ok(self
            .config
            .read(|conn| {
                let mut stmt =
                    conn.prepare_cached("SELECT address FROM image_sender ORDER BY address")?;
                Ok(stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .await?)
    }

    async fn set_image_sender(&self, address: String, allow: bool) -> StoreResult<()> {
        Ok(self
            .config
            .write(move |tx| {
                if allow {
                    tx.execute(
                        "INSERT INTO image_sender (address) VALUES (?1) ON CONFLICT DO NOTHING",
                        [&address],
                    )?;
                } else {
                    tx.execute("DELETE FROM image_sender WHERE address = ?1", [&address])?;
                }
                Ok(())
            })
            .await?)
    }

    async fn create_account(&self, account: NewAccount) -> StoreResult<AccountId> {
        let vault = self.vault.clone();
        let account = self
            .config
            .write(move |tx| {
                let id: i64 =
                    tx.query_row("SELECT coalesce(max(id), 0) + 1 FROM account", [], |r| {
                        r.get(0)
                    })?;
                let sealed = vault.seal(AccountId(id), account.password.expose())?;
                let saves_sent = saves_sent_preset(&account.imap_host);
                tx.execute(
                    "INSERT INTO account (id, name, imap_host, imap_port, imap_tls, smtp_host, \
                     smtp_port, smtp_tls, username, secret_ct, secret_nonce, max_connections, \
                     server_saves_sent, email, auth_method, position) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, \
                     (SELECT coalesce(max(position), 0) + 1 FROM account))",
                    params![
                        id,
                        account.name,
                        account.imap_host,
                        account.imap_port,
                        account.imap_tls.as_str(),
                        account.smtp_host,
                        account.smtp_port,
                        account.smtp_tls.as_str(),
                        account.username,
                        sealed.ciphertext,
                        sealed.nonce,
                        account.max_connections,
                        saves_sent,
                        account.email,
                        account.auth_method.as_str(),
                    ],
                )?;
                tx.execute(
                    "INSERT INTO identity (account_id, address, display_name, is_default) \
                     VALUES (?1, ?2, ?3, 1)",
                    params![id, account.email, account.display_name],
                )?;
                Ok(read_account(tx, AccountId(id))?)
            })
            .await?;
        let mut account = account.ok_or("the new account vanished")?;
        self.emit_account(&mut account).await?;
        Ok(AccountId(account.id))
    }

    async fn reorder_accounts(&self, ids: Vec<AccountId>) -> StoreResult<bool> {
        let moved = self
            .config
            .write(move |tx| {
                let existing = tx
                    .prepare("SELECT id FROM account")?
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<std::collections::BTreeSet<i64>>>()?;
                let wanted: std::collections::BTreeSet<i64> = ids.iter().map(|i| i.0).collect();
                if wanted != existing || ids.len() != existing.len() {
                    return Ok(None);
                }
                let mut moved = Vec::new();
                for (position, id) in (1_i64..).zip(&ids) {
                    let changed = tx.execute(
                        "UPDATE account SET position = ?2 WHERE id = ?1 AND position != ?2",
                        params![id.0, position],
                    )?;
                    if changed > 0 {
                        moved.extend(read_account(tx, *id)?);
                    }
                }
                Ok(Some(moved))
            })
            .await?;
        let Some(mut moved) = moved else {
            return Ok(false);
        };
        self.detect_archive_modes(&mut moved).await?;
        let changes = moved
            .iter()
            .map(|account| {
                Ok(NewChange {
                    entity: Entity::Account,
                    entity_id: account.id,
                    op: ChangeOp::Upsert,
                    payload: Some(serde_json::to_string(account)?),
                })
            })
            .collect::<Result<Vec<_>, serde_json::Error>>()?;
        self.emit_all(changes).await?;
        Ok(true)
    }

    async fn accounts_full(&self) -> StoreResult<Vec<AccountDto>> {
        let mut accounts = self
            .config
            .read(|conn| {
                let mut stmt = conn.prepare_cached(&format!(
                    "SELECT {ACCOUNT_COLUMNS} FROM account ORDER BY position, id"
                ))?;
                let rows = stmt.query_map([], account_dto)?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        self.detect_archive_modes(&mut accounts).await?;
        Ok(accounts)
    }

    async fn account_settings(&self, id: AccountId) -> StoreResult<Option<NewAccount>> {
        let row = self
            .config
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        &format!(
                            "SELECT {ACCOUNT_COLUMNS}, secret_ct, secret_nonce FROM account \
                             WHERE id = ?1 AND status != '{}'",
                            AccountStateDto::Deleting.as_str()
                        ),
                        [id.0],
                        |r| {
                            Ok((
                                account_dto(r)?,
                                Sealed {
                                    ciphertext: r.get(16)?,
                                    nonce: r.get(17)?,
                                },
                            ))
                        },
                    )
                    .optional()?)
            })
            .await?;
        let Some((a, sealed)) = row else {
            return Ok(None);
        };
        let password = self.vault.open(id, &sealed)?;
        Ok(Some(NewAccount {
            name: a.name,
            imap_host: a.imap_host,
            imap_port: a.imap_port,
            imap_tls: a.imap_tls,
            smtp_host: a.smtp_host,
            smtp_port: a.smtp_port,
            smtp_tls: a.smtp_tls,
            username: a.username,
            password: Secret::new(password.as_str().to_owned()),
            auth_method: a.auth_method,
            max_connections: a.max_connections,
            email: a.email.unwrap_or_default(),
            display_name: None,
        }))
    }

    async fn update_account(
        &self,
        id: AccountId,
        patch: AccountPatch,
    ) -> StoreResult<Option<AccountDto>> {
        let sealed = patch
            .password
            .as_ref()
            .map(|p| self.vault.seal(id, p.expose()))
            .transpose()?;
        let mut account = self
            .config
            .write(move |tx| {
                let status: Option<String> = tx
                    .query_row("SELECT status FROM account WHERE id = ?1", [id.0], |r| {
                        r.get(0)
                    })
                    .optional()?;
                if status.is_none_or(|s| s == AccountStateDto::Deleting.as_str()) {
                    return Ok(None);
                }
                tx.execute(
                    "UPDATE account SET name = coalesce(?2, name), \
                     imap_host = coalesce(?3, imap_host), imap_port = coalesce(?4, imap_port), \
                     imap_tls = coalesce(?5, imap_tls), smtp_host = coalesce(?6, smtp_host), \
                     smtp_port = coalesce(?7, smtp_port), smtp_tls = coalesce(?8, smtp_tls), \
                     username = coalesce(?9, username), \
                     max_connections = coalesce(?10, max_connections), \
                     status = coalesce(?11, status), email = coalesce(?12, email), \
                     secret_ct = coalesce(?13, secret_ct), \
                     secret_nonce = coalesce(?14, secret_nonce) \
                     WHERE id = ?1",
                    params![
                        id.0,
                        patch.name,
                        patch.imap_host,
                        patch.imap_port,
                        patch.imap_tls.map(TlsMode::as_str),
                        patch.smtp_host,
                        patch.smtp_port,
                        patch.smtp_tls.map(TlsMode::as_str),
                        patch.username,
                        patch.max_connections,
                        patch.status.map(AccountStateDto::as_str),
                        patch.email,
                        sealed.as_ref().map(|s| &s.ciphertext),
                        sealed.as_ref().map(|s| &s.nonce),
                    ],
                )?;
                if let Some(email) = &patch.email {
                    move_default_identity(tx, id, email)?;
                }
                Ok(read_account(tx, id)?)
            })
            .await?;
        if let Some(account) = &mut account {
            self.emit_account(account).await?;
        }
        Ok(account)
    }

    async fn caldav_settings(&self, id: AccountId) -> StoreResult<Option<CaldavSettingsDto>> {
        let config = self
            .config
            .read(move |conn| sqlite_calendar::settings(conn, id))
            .await?;
        Ok(config.as_ref().map(sqlite_calendar::settings_dto))
    }

    async fn save_caldav_settings(
        &self,
        id: AccountId,
        update: CaldavSettingsUpdate,
    ) -> StoreResult<Option<CaldavSettingsDto>> {
        let sealed = match (&update.username, &update.password) {
            (Some(_), Some(password)) => Some(self.vault.seal_caldav(id, password.expose())?),
            _ => None,
        };
        let (config, mut account) = self
            .config
            .write(move |tx| {
                let config = sqlite_calendar::save_settings(tx, id, update, sealed)?;
                Ok((config, read_account(tx, id)?))
            })
            .await?;
        if let (Some(_), Some(account)) = (&config, &mut account) {
            self.emit_account(account).await?;
        }
        Ok(config.as_ref().map(sqlite_calendar::settings_dto))
    }

    async fn calendars(&self) -> StoreResult<Vec<CalendarDto>> {
        let rows = self
            .cache
            .read(|conn| tagmail_store::calendar::calendars(conn, None))
            .await?;
        let (prefs, defaults) = self
            .config
            .read(|conn| {
                Ok((
                    tagmail_store::calendar::calendar_prefs(conn)?,
                    sqlite_calendar::default_hrefs(conn)?,
                ))
            })
            .await?;
        Ok(rows
            .iter()
            .map(|row| {
                sqlite_calendar::calendar_dto(
                    row,
                    prefs.get(&(row.account, row.href.clone())),
                    defaults.get(&row.account),
                )
            })
            .collect())
    }

    async fn update_calendar(&self, patch: CalendarPatch) -> StoreResult<Option<CalendarDto>> {
        let (account, href) = (patch.account, patch.href.clone());
        let row = self
            .cache
            .read(move |conn| {
                Ok(tagmail_store::calendar::calendars(conn, Some(account))?
                    .into_iter()
                    .find(|c| c.href == href))
            })
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let (pref, default) = self
            .config
            .write(move |tx| sqlite_calendar::patch_pref(tx, &patch))
            .await?;
        self.emit(NewChange {
            entity: Entity::Calendar,
            entity_id: row.id,
            op: ChangeOp::Upsert,
            payload: None,
        })
        .await?;
        Ok(Some(sqlite_calendar::calendar_dto(
            &row,
            Some(&pref),
            default.as_ref(),
        )))
    }

    #[cfg(feature = "calendar")]
    async fn events_in(
        &self,
        range: std::ops::Range<i64>,
        calendars: Vec<crate::calendar_dto::CalendarTargetDto>,
    ) -> StoreResult<Vec<crate::calendar_dto::EventInstanceDto>> {
        let window = tagmail_calendar::Window::around_unix(now_secs());
        Ok(self
            .cache
            .read(move |conn| {
                sqlite_calendar::events_in(conn, range.start, range.end, &calendars, &window)
            })
            .await?)
    }

    async fn event(&self, account: AccountId, href: String) -> StoreResult<Option<CalEventDto>> {
        Ok(self
            .cache
            .read(move |conn| sqlite_calendar::events_where(conn, account, Some(&href), None))
            .await?
            .into_iter()
            .next())
    }

    async fn my_addresses(&self, account: AccountId) -> StoreResult<Vec<String>> {
        Ok(self
            .config
            .read(move |conn| tagmail_store::calendar::my_addresses(conn, account))
            .await?)
    }

    async fn event_by_uid(&self, account: AccountId, uid: String) -> StoreResult<Vec<CalEventDto>> {
        Ok(self
            .cache
            .read(move |conn| sqlite_calendar::events_where(conn, account, None, Some(&uid)))
            .await?)
    }

    async fn contacts(&self) -> StoreResult<Vec<ContactDto>> {
        let view = self.contact_view(contacts::contacts).await?;
        Ok(view.shown.into_iter().map(|s| s.contact).collect())
    }

    async fn contacts_configured(&self) -> StoreResult<bool> {
        let accounts = self
            .config
            .read(tagmail_store::carddav::carddav_accounts)
            .await?;
        Ok(!accounts.is_empty())
    }

    async fn contact(&self, id: i64) -> StoreResult<Option<ContactDto>> {
        let view = if id > 0 {
            self.contact_view(move |c| Ok(contacts::contact(c, id)?.into_iter().collect()))
                .await?
        } else {
            self.contact_view(|_| Ok(Vec::new())).await?
        };
        Ok(view
            .shown
            .into_iter()
            .map(|s| s.contact)
            .find(|c| c.id == id))
    }

    async fn contact_by_uid(
        &self,
        account: AccountId,
        addressbook: String,
        uid: String,
    ) -> StoreResult<Option<ContactDto>> {
        let (book, of) = (addressbook.clone(), uid.clone());
        let ops = self
            .config
            .read(move |c| tagmail_store::carddav::unsettled_ops(c, Some((account, &book, &of))))
            .await?;
        let rows = self
            .cache
            .read(move |c| sqlite_contacts::rows_of(c, account, &addressbook, &uid))
            .await?;
        Ok(sqlite_contacts::view(rows, &ops)
            .shown
            .into_iter()
            .next()
            .map(|s| s.contact))
    }

    async fn contact_source(&self, id: i64) -> StoreResult<Option<ContactSource>> {
        if id <= 0 {
            return Ok(None);
        }
        let Some((row, raw)) = self
            .cache
            .read(move |c| {
                Ok(match contacts::contact(c, id)? {
                    Some(row) => Some((row, contacts::contact_vcard(c, id)?.unwrap_or_default())),
                    None => None,
                })
            })
            .await?
        else {
            return Ok(None);
        };
        let (account, book, uid) = (row.account, row.addressbook_href.clone(), row.uid.clone());
        let ops = self
            .config
            .read(move |c| tagmail_store::carddav::unsettled_ops(c, Some((account, &book, &uid))))
            .await?;
        let (href, etag) = (row.href.clone(), row.etag.clone());
        let Some(shown) = sqlite_contacts::view(vec![row], &ops).shown.pop() else {
            return Ok(None);
        };
        Ok(Some(ContactSource {
            contact: shown.contact,
            vcard: shown
                .vcard
                .unwrap_or_else(|| String::from_utf8_lossy(&raw).into_owned()),
            href,
            etag,
        }))
    }

    async fn contact_vcards(&self) -> StoreResult<Vec<String>> {
        let ops = self
            .config
            .read(|c| tagmail_store::carddav::unsettled_ops(c, None))
            .await?;
        Ok(self
            .cache
            .read(move |c| {
                let rows = contacts::contacts(c)?;
                let mut shown = sqlite_contacts::view(rows, &ops).shown;
                shown.sort_by_cached_key(|s| (s.contact.name.to_lowercase(), s.contact.id));
                let mut cards = Vec::with_capacity(shown.len());
                for s in shown {
                    let text = match s.vcard {
                        Some(text) => text,
                        None => String::from_utf8_lossy(
                            &contacts::contact_vcard(c, s.contact.id)?.unwrap_or_default(),
                        )
                        .into_owned(),
                    };
                    cards.push(text);
                }
                Ok(cards)
            })
            .await?)
    }

    async fn addressbooks(&self) -> StoreResult<Vec<AddressBookDto>> {
        let (prefs, defaults) = self
            .config
            .read(|c| {
                Ok((
                    tagmail_store::carddav::addressbook_prefs(c)?,
                    tagmail_store::carddav::default_addressbooks(c)?,
                ))
            })
            .await?;
        let rows = self.cache.read(|c| contacts::addressbooks(c, None)).await?;
        Ok(sqlite_contacts::addressbooks(&rows, &prefs, &defaults))
    }

    async fn update_addressbook(
        &self,
        patch: AddressBookPatch,
    ) -> StoreResult<Option<AddressBookDto>> {
        let account = patch.account;
        let rows = self
            .cache
            .read(move |c| contacts::addressbooks(c, Some(account)))
            .await?;
        if !rows.iter().any(|r| r.href == patch.href) {
            return Ok(None);
        }
        let href = patch.href.clone();
        let (prefs, defaults, default_moved) = self
            .config
            .write(move |tx| {
                use tagmail_store::carddav;
                carddav::update_addressbook_pref(
                    tx,
                    patch.account,
                    &patch.href,
                    patch.visible,
                    patch.sort,
                )?;
                let default = carddav::load_carddav(tx, patch.account)?
                    .and_then(|c| c.default_addressbook_href);
                let is_default = default.as_deref() == Some(patch.href.as_str());
                let moved = match patch.default {
                    Some(true) if !is_default => {
                        carddav::set_default_addressbook(tx, patch.account, Some(&patch.href))?;
                        true
                    }
                    Some(false) if is_default => {
                        carddav::set_default_addressbook(tx, patch.account, None)?;
                        true
                    }
                    _ => false,
                };
                Ok((
                    carddav::addressbook_prefs(tx)?,
                    carddav::default_addressbooks(tx)?,
                    moved.then_some(patch.href),
                ))
            })
            .await?;
        let touched: Vec<contacts::AddressBookRow> = rows
            .into_iter()
            .filter(|r| default_moved.is_some() || r.href == href)
            .collect();
        self.emit_all(sqlite_contacts::addressbook_changes(
            &touched, &prefs, &defaults,
        ))
        .await?;
        Ok(sqlite_contacts::addressbooks(&touched, &prefs, &defaults)
            .into_iter()
            .find(|b| b.href == href))
    }

    async fn carddav_settings(&self, id: AccountId) -> StoreResult<Option<CarddavSettingsDto>> {
        let config = self
            .config
            .read(move |conn| sqlite_contacts::settings(conn, id))
            .await?;
        Ok(config.as_ref().map(sqlite_contacts::settings_dto))
    }

    async fn save_carddav_settings(
        &self,
        id: AccountId,
        update: CarddavSettingsUpdate,
    ) -> StoreResult<Option<CarddavSettingsDto>> {
        let sealed = match (&update.username, &update.password) {
            (Some(_), Some(password)) => Some(self.vault.seal_carddav(id, password.expose())?),
            _ => None,
        };
        let config = self
            .config
            .write(move |tx| sqlite_contacts::save_settings(tx, id, update, sealed))
            .await?;
        Ok(config.as_ref().map(sqlite_contacts::settings_dto))
    }

    async fn recent_correspondents(&self, window: usize) -> StoreResult<Vec<Correspondent>> {
        let own = self.config.read(sqlite_contacts::own_addresses).await?;
        Ok(self
            .cache
            .read(move |conn| sqlite_contacts::correspondents(conn, window, &own))
            .await?)
    }

    async fn invitation_context(
        &self,
        account: AccountId,
        message: MessageRowId,
        uids: Vec<String>,
    ) -> StoreResult<InvitationContext> {
        let of = uids.clone();
        let (mapped, replies, addresses, stamps) = self
            .config
            .read(move |conn| {
                let mapped = sqlite_calendar::mapped_accounts(conn, account)?;
                let targets: Vec<AccountId> = mapped.iter().map(|(a, _)| *a).collect();
                let mut stamps = Vec::new();
                for uid in &of {
                    for (a, r, t) in tagmail_store::calendar::reply_stamps(conn, &targets, uid)? {
                        stamps.push((uid.clone(), a, r, t));
                    }
                }
                Ok((
                    mapped,
                    sqlite_calendar::reply_states(conn, account, &of)?,
                    tagmail_store::calendar::my_addresses(conn, account)?,
                    stamps,
                ))
            })
            .await?;
        Ok(self
            .cache
            .read(move |conn| {
                sqlite_calendar::invitation_context(
                    conn, &mapped, message, &uids, &replies, addresses,
                )
            })
            .await?
            .with_reply_stamps(stamps))
    }

    async fn mark_deleting(&self, id: AccountId) -> StoreResult<MarkDeleting> {
        let (marked, account) = self
            .config
            .write(move |tx| {
                let marked = tx.execute(
                    "UPDATE account SET status = ?2, secret_ct = x'', secret_nonce = x'' \
                     WHERE id = ?1 AND status != ?2",
                    params![id.0, AccountStateDto::Deleting.as_str()],
                )?;
                tx.execute(
                    "UPDATE caldav SET username = NULL, secret_ct = NULL, secret_nonce = NULL \
                     WHERE account_id = ?1",
                    [id.0],
                )?;
                Ok((marked > 0, read_account(tx, id)?))
            })
            .await?;
        Ok(match (marked, account) {
            (true, Some(mut account)) => {
                self.emit_account(&mut account).await?;
                MarkDeleting::Marked
            }
            (false, Some(_)) => MarkDeleting::AlreadyDeleting,
            (_, None) => MarkDeleting::Missing,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gmail_saves_sent_itself() {
        assert_eq!(saves_sent_preset("imap.gmail.com"), Some(true));
        assert_eq!(saves_sent_preset("IMAP.googlemail.com."), Some(true));
        assert_eq!(saves_sent_preset("imap.example.com"), None);
    }
}
