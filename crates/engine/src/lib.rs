//! Tagmail sync engine: keeps `cache.db` in step with each account's IMAP
//! server (plan §3.4) and publishes every committed change to the API's
//! change feed.

mod cache;
#[cfg(feature = "calendar")]
mod calendar;
mod calendar_hook;
mod compose;
#[cfg(test)]
mod compose_tests;
#[cfg(feature = "contacts")]
mod contacts;
mod ctx;
mod error;
mod executor;
#[cfg(test)]
mod executor_tests;
#[cfg(test)]
mod fake;
mod folders;
#[cfg(test)]
mod folders_tests;
mod identities;
mod jobs;
mod labels;
mod message;
mod msgid_search;
mod outbox;
mod outgoing;
mod overlay;
mod probe;
mod raw;
mod smtp;
mod supervisor;
#[cfg(test)]
mod supervisor_tests;
mod sync;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod testutil;
mod threading;

#[cfg(feature = "calendar")]
pub use calendar::alarms;
#[cfg(feature = "contacts")]
pub use contacts::{CarddavDiscovered, ContactError};
pub use error::{Error, Result};
pub use jobs::{JobFuture, MAX_QUEUED, Priority};
pub use smtp::{
    BeforeData, LettreSender, SMTP_TIMEOUT, SmtpAuth, SmtpError, SmtpSender, SmtpServer,
};
pub use supervisor::{
    AccountSettings, ConnectorFactory, Engine, EngineConfig, ImapConnectorFactory, Stores,
    load_account,
};

use std::future::Future;
use std::pin::Pin;

use tagmail_api_core::Secret;
use tagmail_core::AccountId;

/// An [`AccessTokens::access_token`] answer in flight.
pub type TokenFuture<'a> = Pin<Box<dyn Future<Output = Result<Secret, TokenError>> + Send + 'a>>;

/// OAuth2 access tokens for XOAUTH2 logins, from an account's refresh
/// token; the API server implements it over its HTTP client.
pub trait AccessTokens: Send + Sync + 'static {
    /// An access token for `account`, or for unsaved settings without
    /// caching when `None`. `force` after the server rejected the last
    /// one: refresh instead of answering from a cache.
    fn access_token<'a>(
        &'a self,
        account: Option<AccountId>,
        refresh_token: &'a Secret,
        force: bool,
    ) -> TokenFuture<'a>;
}

/// Why no access token could be had.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    /// The refresh token is revoked or expired: the owner must sign in
    /// again; retrying does not help.
    #[error("Google access revoked; reconnect the account ({0})")]
    Revoked(String),
    /// Network or provider failure; worth trying again later.
    #[error("cannot get a Google access token: {0}")]
    Unavailable(String),
    /// The account uses OAuth but this server has no OAuth client.
    #[error("Google sign-in is not configured on this server")]
    NotConfigured,
}
