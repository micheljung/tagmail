//! Google OAuth2 for Gmail (XOAUTH2): the authorization code flow with PKCE
//! (S256), pending flows in memory for [`PENDING_TTL`] modelled on the
//! passkey ceremonies, the token endpoint, and an in-memory access-token
//! cache with one refresh in flight per account. Refresh tokens are sealed
//! by the credential vault elsewhere; nothing here persists.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use axum::Extension;
use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response as HttpResponse;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::redirect::Policy;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tagmail_api_core::api::{DEFAULT_MAX_CONNECTIONS, check_display_name, check_email, check_name};
use tagmail_api_core::dto::{
    AuthMethod, OauthFinishDto, OauthFinishedDto, OauthProvidersDto, OauthStartDto,
    OauthStartedDto, TlsMode,
};
use tagmail_api_core::{NewAccount, Response, Secret, Store};
use tagmail_core::AccountId;
use zeroize::Zeroizing;

use crate::auth::{Principal, error, parse, require_session};
use crate::http::{AppState, account_test_allowed, to_http};
use crate::outbound;
use crate::session::{self, TokenHash};

/// The only scope requested: full IMAP/SMTP access.
pub const GOOGLE_SCOPE: &str = "https://mail.google.com/";
/// SPA route Google redirects to, below `--public-origin`.
pub const CALLBACK_PATH: &str = "/oauth/google/callback";
pub const AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// Environment variable with the client secret (no CLI flag: not in `ps`).
pub const CLIENT_SECRET_ENV: &str = "TAGMAIL_GOOGLE_CLIENT_SECRET";
/// How long a started sign-in can be finished.
pub const PENDING_TTL: Duration = Duration::from_secs(10 * 60);
/// Pending sign-ins; the oldest is dropped beyond this.
const MAX_PENDING: usize = 16;
/// An access token expiring sooner than this is refreshed before use.
pub const EXPIRY_SKEW: Duration = Duration::from_secs(60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const PKCE_BYTES: usize = 32;
/// Gmail's servers; XOAUTH2 tokens for [`GOOGLE_SCOPE`] only work there.
pub const GMAIL_IMAP: (&str, u16) = ("imap.gmail.com", 993);
pub const GMAIL_SMTP: (&str, u16) = ("smtp.gmail.com", 465);

/// An IMAP or SMTP server an OAuth account logs in to (implicit TLS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailServer {
    pub host: String,
    pub port: u16,
}

impl MailServer {
    fn of((host, port): (&str, u16)) -> MailServer {
        MailServer {
            host: host.to_owned(),
            port,
        }
    }
}

/// Where the flow talks to: Google's, or a local mock in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleEndpoints {
    authorize: Url,
    token: Url,
    allow_http: bool,
    imap: MailServer,
    smtp: MailServer,
}

impl GoogleEndpoints {
    pub fn google() -> GoogleEndpoints {
        GoogleEndpoints {
            authorize: Url::parse(AUTHORIZE_URL).expect("valid constant URL"),
            token: Url::parse(TOKEN_URL).expect("valid constant URL"),
            allow_http: false,
            imap: MailServer::of(GMAIL_IMAP),
            smtp: MailServer::of(GMAIL_SMTP),
        }
    }

    /// Endpoints at `base` (e.g. `http://127.0.0.1:port`), plain http
    /// allowed: a local mock token endpoint. Never reachable from the
    /// command line.
    #[doc(hidden)]
    pub fn loopback_for_tests(base: &Url) -> GoogleEndpoints {
        GoogleEndpoints {
            authorize: base.join("/auth").expect("joinable test URL"),
            token: base.join("/token").expect("joinable test URL"),
            allow_http: true,
            imap: MailServer::of(GMAIL_IMAP),
            smtp: MailServer::of(GMAIL_SMTP),
        }
    }

    /// Signs new accounts in at these IMAP and SMTP servers instead of
    /// Gmail's: local fakes in tests. Never reachable from the command
    /// line.
    #[doc(hidden)]
    #[must_use]
    pub fn with_mail_servers_for_tests(
        mut self,
        imap: MailServer,
        smtp: MailServer,
    ) -> GoogleEndpoints {
        self.imap = imap;
        self.smtp = smtp;
        self
    }

    pub fn authorize(&self) -> &Url {
        &self.authorize
    }

    pub fn token(&self) -> &Url {
        &self.token
    }

    pub fn imap(&self) -> &MailServer {
        &self.imap
    }

    pub fn smtp(&self) -> &MailServer {
        &self.smtp
    }
}

impl Default for GoogleEndpoints {
    fn default() -> GoogleEndpoints {
        GoogleEndpoints::google()
    }
}

/// The owner's Google Cloud OAuth client ("Web application").
#[derive(Clone)]
pub struct GoogleOAuthConfig {
    pub client_id: String,
    pub client_secret: Zeroizing<String>,
    pub endpoints: GoogleEndpoints,
}

impl fmt::Debug for GoogleOAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleOAuthConfig")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("endpoints", &self.endpoints)
            .finish()
    }
}

impl GoogleOAuthConfig {
    /// The client from the command line: `client_id` plus the secret from
    /// `secret_file` or `secret_env`. `None` when nothing is given; one
    /// without the other, both secret sources, or an empty value is an
    /// error.
    pub fn from_options(
        client_id: Option<String>,
        secret_file: Option<&Path>,
        secret_env: Option<String>,
    ) -> anyhow::Result<Option<GoogleOAuthConfig>> {
        let secret_env = secret_env.map(Zeroizing::new);
        let secret = match (secret_file, secret_env) {
            (Some(_), Some(_)) => bail!(
                "give the Google client secret either with --google-client-secret-file or with {CLIENT_SECRET_ENV}, not both"
            ),
            (Some(path), None) => {
                let text =
                    Zeroizing::new(std::fs::read_to_string(path).with_context(|| {
                        format!("reading Google client secret {}", path.display())
                    })?);
                Some(Zeroizing::new(text.trim().to_owned()))
            }
            (None, Some(value)) => Some(Zeroizing::new(value.trim().to_owned())),
            (None, None) => None,
        };
        let client_id = client_id.map(|id| id.trim().to_owned());
        match (client_id, secret) {
            (None, None) => Ok(None),
            (Some(_), None) => bail!(
                "--google-client-id needs the client secret (--google-client-secret-file or {CLIENT_SECRET_ENV})"
            ),
            (None, Some(_)) => bail!("a Google client secret needs --google-client-id"),
            (Some(id), Some(_)) if id.is_empty() => bail!("--google-client-id is empty"),
            (Some(_), Some(secret)) if secret.is_empty() => {
                bail!("the Google client secret is empty")
            }
            (Some(client_id), Some(client_secret)) => Ok(Some(GoogleOAuthConfig {
                client_id,
                client_secret,
                endpoints: GoogleEndpoints::google(),
            })),
        }
    }
}

/// RFC 7636 proof key: a base64url verifier and its S256 challenge.
#[derive(Clone)]
pub struct Pkce {
    verifier: Secret,
    challenge: String,
}

impl Pkce {
    /// A verifier from 32 random bytes (43 characters).
    pub fn generate() -> Pkce {
        Pkce::from_bytes(&session::random_bytes::<PKCE_BYTES>())
    }

    fn from_bytes(bytes: &[u8]) -> Pkce {
        let verifier = Secret::new(URL_SAFE_NO_PAD.encode(bytes));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.expose().as_bytes()));
        Pkce {
            verifier,
            challenge,
        }
    }

    pub fn verifier(&self) -> &Secret {
        &self.verifier
    }

    pub fn challenge(&self) -> &str {
        &self.challenge
    }
}

impl fmt::Debug for Pkce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pkce")
            .field("verifier", &self.verifier)
            .field("challenge", &self.challenge)
            .finish()
    }
}

/// What a finished sign-in is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A new account with these fields.
    New {
        name: String,
        display_name: Option<String>,
    },
    /// A new refresh token for an existing OAuth account.
    Reconnect(AccountId),
}

/// The account fields entered before going to Google.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// The Gmail address, also sent as `login_hint`.
    pub email: String,
    pub target: Target,
}

/// A pending sign-in taken back by its `state`.
#[derive(Debug)]
pub struct Started {
    pub draft: Draft,
    pub pkce: Pkce,
}

struct Pending {
    session: TokenHash,
    started: Instant,
    flow: Started,
}

/// Tokens from the authorization code exchange.
#[derive(Debug, Clone)]
pub struct Grant {
    pub refresh_token: Secret,
    pub access: AccessToken,
}

/// An access token with its expiry, in memory only.
#[derive(Debug, Clone)]
pub struct AccessToken {
    pub token: Secret,
    pub expires_at: Instant,
    fetched: Instant,
}

impl AccessToken {
    /// Not expiring within [`EXPIRY_SKEW`].
    pub fn is_fresh(&self) -> bool {
        self.expires_at > Instant::now() + EXPIRY_SKEW
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OAuthError {
    /// `invalid_grant`: the refresh token is revoked or expired, or the
    /// code is used, expired or not ours.
    #[error("Google refused the grant: {0}")]
    Revoked(String),
    /// The answer carried no refresh token (consent not given offline).
    #[error("Google returned no refresh token")]
    NoRefreshToken,
    /// Network, server or protocol failure; worth trying again later.
    #[error("Google token endpoint unavailable: {0}")]
    Unavailable(String),
}

/// Moved into [`Secret`]s right after parsing.
#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    #[serde(default)]
    expires_in: u64,
    #[serde(default)]
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
struct ErrorAnswer {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

/// The Google OAuth client of this server.
pub struct GoogleOAuth {
    config: GoogleOAuthConfig,
    redirect_uri: String,
    http: reqwest::Client,
    pending: Mutex<HashMap<String, Pending>>,
}

impl GoogleOAuth {
    /// The redirect URI is `{public_origin}/oauth/google/callback`.
    pub fn new(config: GoogleOAuthConfig, public_origin: &Url) -> anyhow::Result<GoogleOAuth> {
        let redirect_uri = public_origin
            .join(CALLBACK_PATH)
            .context("building the Google redirect URI")?
            .to_string();
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(outbound::webpki_tls()?)
            .https_only(!config.endpoints.allow_http)
            .redirect(Policy::none())
            .referer(false)
            .timeout(HTTP_TIMEOUT)
            .user_agent(concat!("tagmail/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("building the Google OAuth HTTP client")?;
        Ok(GoogleOAuth {
            config,
            redirect_uri,
            http,
            pending: Mutex::new(HashMap::new()),
        })
    }

    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    pub fn endpoints(&self) -> &GoogleEndpoints {
        &self.config.endpoints
    }

    /// Starts a sign-in for the browser session `session`; returns the
    /// Google URL to send the browser to.
    pub fn start(&self, session: TokenHash, draft: Draft) -> Url {
        let state = session::new_token();
        let pkce = Pkce::generate();
        let mut url = self.config.endpoints.authorize.clone();
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.config.client_id)
            .append_pair("redirect_uri", &self.redirect_uri)
            .append_pair("scope", GOOGLE_SCOPE)
            .append_pair("state", &state)
            .append_pair("code_challenge", pkce.challenge())
            .append_pair("code_challenge_method", "S256")
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent")
            .append_pair("login_hint", &draft.email);
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|_, p| p.started.elapsed() < PENDING_TTL);
        if pending.len() >= MAX_PENDING
            && let Some(oldest) = pending
                .iter()
                .min_by_key(|(_, p)| p.started)
                .map(|(state, _)| state.clone())
        {
            pending.remove(&oldest);
        }
        pending.insert(
            state,
            Pending {
                session,
                started: Instant::now(),
                flow: Started { draft, pkce },
            },
        );
        url
    }

    /// Takes back the sign-in `state` started by `session`: each can be
    /// finished once, within [`PENDING_TTL`]. Another session's attempt
    /// leaves it in place.
    pub fn take(&self, state: &str, session: &TokenHash) -> Option<Started> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.get(state)?.session != *session {
            return None;
        }
        pending
            .remove(state)
            .filter(|p| p.started.elapsed() < PENDING_TTL)
            .map(|p| p.flow)
    }

    /// Exchanges an authorization code; the answer must carry a refresh
    /// token.
    pub async fn exchange_code(&self, code: &str, pkce: &Pkce) -> Result<Grant, OAuthError> {
        let answer = self
            .token_request(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &self.redirect_uri),
                ("code_verifier", pkce.verifier().expose()),
            ])
            .await?;
        let (access, refresh_token) = access_token(answer);
        let refresh_token = refresh_token
            .filter(|t| !t.expose().is_empty())
            .ok_or(OAuthError::NoRefreshToken)?;
        Ok(Grant {
            refresh_token,
            access,
        })
    }

    /// A new access token for `refresh_token`.
    pub async fn refresh(&self, refresh_token: &Secret) -> Result<AccessToken, OAuthError> {
        let answer = self
            .token_request(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token.expose()),
            ])
            .await?;
        Ok(access_token(answer).0)
    }

    async fn token_request(&self, params: &[(&str, &str)]) -> Result<TokenAnswer, OAuthError> {
        let body = Zeroizing::new(
            form_urlencoded::Serializer::new(String::new())
                .append_pair("client_id", &self.config.client_id)
                .append_pair("client_secret", &self.config.client_secret)
                .extend_pairs(params)
                .finish(),
        );
        let unavailable = |e: reqwest::Error| OAuthError::Unavailable(e.without_url().to_string());
        let response = self
            .http
            .post(self.config.endpoints.token.clone())
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(ACCEPT, "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(unavailable)?;
        let status = response.status();
        if status.is_success() {
            let bytes = Zeroizing::new(response.bytes().await.map_err(unavailable)?.to_vec());
            let answer: TokenAnswer = serde_json::from_slice(&bytes)
                .map_err(|e| OAuthError::Unavailable(format!("token answer: {e}")))?;
            if answer.access_token.is_empty() {
                return Err(OAuthError::Unavailable(
                    "token answer without access_token".to_owned(),
                ));
            }
            return Ok(answer);
        }
        match response.json::<ErrorAnswer>().await {
            Ok(e) if e.error == "invalid_grant" => Err(OAuthError::Revoked(
                e.error_description.unwrap_or_else(|| e.error.clone()),
            )),
            Ok(e) => Err(OAuthError::Unavailable(format!(
                "HTTP {status}: {}",
                e.error
            ))),
            Err(_) => Err(OAuthError::Unavailable(format!("HTTP {status}"))),
        }
    }
}

fn access_token(answer: TokenAnswer) -> (AccessToken, Option<Secret>) {
    let now = Instant::now();
    let access = AccessToken {
        token: Secret::new(answer.access_token),
        expires_at: now + Duration::from_secs(answer.expires_in),
        fetched: now,
    };
    (access, answer.refresh_token.map(Secret::new))
}

type Slot = Arc<tokio::sync::Mutex<Option<AccessToken>>>;

/// Access tokens per account, refreshed when missing or expiring within
/// [`EXPIRY_SKEW`]; one refresh per account in flight, later callers wait
/// for its result.
pub struct GoogleTokens {
    oauth: Arc<GoogleOAuth>,
    accounts: Mutex<HashMap<AccountId, Slot>>,
}

impl GoogleTokens {
    pub fn new(oauth: Arc<GoogleOAuth>) -> GoogleTokens {
        GoogleTokens {
            oauth,
            accounts: Mutex::new(HashMap::new()),
        }
    }

    pub fn oauth(&self) -> &Arc<GoogleOAuth> {
        &self.oauth
    }

    /// An access token for `account`. `force` (after the server rejected
    /// the token) refreshes unless a refresh finished since this call.
    pub async fn access_token(
        &self,
        account: AccountId,
        refresh_token: &Secret,
        force: bool,
    ) -> Result<Secret, OAuthError> {
        let asked = Instant::now();
        let slot = self
            .accounts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(account)
            .or_default()
            .clone();
        let mut cached = slot.lock().await;
        if let Some(token) = cached.as_ref()
            && token.is_fresh()
            && (!force || token.fetched >= asked)
        {
            return Ok(token.token.clone());
        }
        match self.oauth.refresh(refresh_token).await {
            Ok(token) => {
                let secret = token.token.clone();
                *cached = Some(token);
                Ok(secret)
            }
            Err(e) => {
                *cached = None;
                Err(e)
            }
        }
    }

    /// Seeds the cache with the access token of a fresh grant.
    pub fn insert(&self, account: AccountId, token: AccessToken) {
        let slot = Arc::new(tokio::sync::Mutex::new(Some(token)));
        self.accounts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(account, slot);
    }

    /// Drops the cached token (account deleted or reconnected).
    pub fn forget(&self, account: AccountId) {
        self.accounts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&account);
    }
}

impl tagmail_engine::AccessTokens for GoogleTokens {
    fn access_token<'a>(
        &'a self,
        account: Option<AccountId>,
        refresh_token: &'a Secret,
        force: bool,
    ) -> tagmail_engine::TokenFuture<'a> {
        Box::pin(async move {
            let token = match account {
                Some(account) => {
                    GoogleTokens::access_token(self, account, refresh_token, force).await
                }
                // Unsaved settings: nothing to cache under.
                None => self.oauth.refresh(refresh_token).await.map(|t| t.token),
            };
            token.map_err(|e| match e {
                OAuthError::Revoked(detail) => tagmail_engine::TokenError::Revoked(detail),
                e @ (OAuthError::NoRefreshToken | OAuthError::Unavailable(_)) => {
                    tagmail_engine::TokenError::Unavailable(e.to_string())
                }
            })
        })
    }
}

fn not_configured() -> HttpResponse {
    error(
        409,
        "oauth_unavailable",
        "Google sign-in is not configured on this server (--google-client-id and --public-origin)",
    )
}

fn no_engine() -> HttpResponse {
    error(
        503,
        "engine_unavailable",
        "no sync engine is running; accounts cannot be changed",
    )
}

fn no_account() -> HttpResponse {
    error(404, "not_found", "no such account")
}

fn failed(e: impl fmt::Display) -> HttpResponse {
    tracing::error!(error = %e, "Google sign-in failed");
    error(500, "internal", "internal error")
}

/// The browser session a sign-in is bound to; device tokens get `403`.
fn browser_session(principal: &Principal) -> Result<TokenHash, Box<HttpResponse>> {
    require_session(principal, "sign in with Google")?;
    match principal {
        Principal::Session(session, _) => Ok(*session),
        Principal::Device(_) => Err(Box::new(error(
            403,
            "session_required",
            "sign in with Google from a browser session",
        ))),
    }
}

/// `GET /api/oauth/providers`.
pub async fn providers(State(state): State<AppState>) -> HttpResponse {
    let google = state.google.is_some() && state.registry.is_some();
    to_http(Response::json(200, &OauthProvidersDto { google }))
}

/// `POST /api/oauth/google/start` (browser session): validates the account
/// fields, or finds the account to reconnect, and answers the Google URL.
pub async fn start(
    State(state): State<AppState>,
    principal: Extension<Principal>,
    body: Bytes,
) -> HttpResponse {
    let session = match browser_session(&principal) {
        Ok(session) => session,
        Err(resp) => return *resp,
    };
    let Some(tokens) = &state.google else {
        return not_configured();
    };
    if state.registry.is_none() {
        return no_engine();
    }
    let dto: OauthStartDto = match parse(&body) {
        Ok(dto) => dto,
        Err(resp) => return *resp,
    };
    let draft = match dto.account_id {
        Some(id) => {
            let id = AccountId(id);
            match state.api.store().account_settings(id).await {
                Ok(Some(stored)) if stored.auth_method == AuthMethod::OauthGoogle => Draft {
                    email: stored.username,
                    target: Target::Reconnect(id),
                },
                Ok(Some(_)) => {
                    return error(
                        400,
                        "bad_request",
                        "this account signs in with a password; only Google accounts can be reconnected",
                    );
                }
                Ok(None) => return no_account(),
                Err(e) => return failed(e),
            }
        }
        None => match new_draft(dto) {
            Ok(draft) => draft,
            Err(resp) => return to_http(resp),
        },
    };
    let url = tokens.oauth().start(session, draft);
    to_http(Response::json(200, &OauthStartedDto { url: url.into() }))
}

/// A new account's fields; the name defaults to the address.
fn new_draft(dto: OauthStartDto) -> Result<Draft, Response> {
    let Some(email) = dto.email.as_deref() else {
        return Err(Response::json(
            422,
            &tagmail_api_core::dto::ApiErrorDto {
                error: "invalid".to_owned(),
                message: "the Gmail address to sign in as".to_owned(),
                field: Some("email".to_owned()),
            },
        ));
    };
    let email = check_email(email)?;
    let name = match dto.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => check_name(name)?,
        None => check_name(&email).unwrap_or_else(|_| "Gmail".to_owned()),
    };
    let display_name = check_display_name(dto.display_name.as_deref())?;
    Ok(Draft {
        email,
        target: Target::New { name, display_name },
    })
}

/// `POST /api/oauth/google/finish` (browser session): exchanges the code,
/// logs in to IMAP and SMTP with the new access token, then creates the
/// account or replaces the refresh token of the reconnected one.
pub async fn finish(
    State(state): State<AppState>,
    principal: Extension<Principal>,
    body: Bytes,
) -> HttpResponse {
    let session = match browser_session(&principal) {
        Ok(session) => session,
        Err(resp) => return *resp,
    };
    let Some(tokens) = &state.google else {
        return not_configured();
    };
    let Some(registry) = &state.registry else {
        return no_engine();
    };
    // Logs in to Google's servers like an account test.
    if let Err(resp) = account_test_allowed(&state) {
        return *resp;
    }
    let dto: OauthFinishDto = match parse(&body) {
        Ok(dto) => dto,
        Err(resp) => return *resp,
    };
    let Some(started) = tokens.oauth().take(&dto.state, &session) else {
        return error(
            400,
            "oauth_state_invalid",
            "unknown or expired Google sign-in; start again",
        );
    };
    let grant = match tokens.oauth().exchange_code(&dto.code, &started.pkce).await {
        Ok(grant) => grant,
        Err(OAuthError::Revoked(why)) => {
            tracing::warn!(reason = %why, "Google refused the authorization code");
            return error(
                400,
                "oauth_denied",
                "Google refused the sign-in; start again",
            );
        }
        Err(OAuthError::NoRefreshToken) => {
            return error(
                400,
                "oauth_no_refresh_token",
                "Google returned no refresh token; remove Tagmail's access in your Google \
                 account settings and sign in again",
            );
        }
        Err(e @ OAuthError::Unavailable(_)) => {
            tracing::warn!(error = %e, "Google sign-in: code exchange failed");
            return error(502, "oauth_token_failed", e.to_string());
        }
    };
    let Draft { email, target } = started.draft;
    let (account, reconnect) = match target {
        Target::New { name, display_name } => {
            let servers = tokens.oauth().endpoints();
            let account = NewAccount {
                name,
                imap_host: servers.imap().host.clone(),
                imap_port: servers.imap().port,
                imap_tls: TlsMode::Tls,
                smtp_host: servers.smtp().host.clone(),
                smtp_port: servers.smtp().port,
                smtp_tls: TlsMode::Tls,
                username: email.clone(),
                password: grant.refresh_token.clone(),
                auth_method: AuthMethod::OauthGoogle,
                max_connections: DEFAULT_MAX_CONNECTIONS,
                email,
                display_name,
            };
            (account, None)
        }
        Target::Reconnect(id) => match state.api.store().account_settings(id).await {
            Ok(Some(stored)) if stored.auth_method == AuthMethod::OauthGoogle => (
                NewAccount {
                    password: grant.refresh_token.clone(),
                    ..stored
                },
                Some(id),
            ),
            Ok(_) => return no_account(),
            Err(e) => return failed(e),
        },
    };
    let test = registry.test_account(account.clone()).await;
    if !(test.imap.ok && test.smtp.ok) {
        let problems: Vec<String> = [("IMAP", test.imap), ("SMTP", test.smtp)]
            .into_iter()
            .filter(|(_, step)| !step.ok)
            .map(|(what, step)| {
                format!(
                    "{what}: {}",
                    step.error.unwrap_or_else(|| "failed".to_owned())
                )
            })
            .collect();
        return error(
            422,
            "account_test_failed",
            format!(
                "Gmail refused the login ({}). Make sure you picked the Google account {} on \
                 the consent screen.",
                problems.join("; "),
                account.email
            ),
        );
    }
    let store = state.api.store();
    let (status, id) = match reconnect {
        None => {
            let id = match store.create_account(account).await {
                Ok(id) => id,
                Err(e) => return failed(e),
            };
            tokens.insert(id, grant.access);
            registry.account_added(id);
            tracing::info!(account = id.0, "Google account added");
            (201, id)
        }
        Some(id) => {
            match store.replace_oauth_secret(id, &grant.refresh_token).await {
                Ok(true) => {}
                Ok(false) => return no_account(),
                Err(e) => return failed(e),
            }
            tokens.insert(id, grant.access);
            registry.account_updated(id, true);
            tracing::info!(account = id.0, "Google account reconnected");
            (200, id)
        }
    };
    to_http(Response::json(
        status,
        &OauthFinishedDto { account_id: id.0 },
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use axum::Router;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::post;
    use serde_json::{Value, json};

    use super::*;

    const SESSION: TokenHash = [7; 32];
    const OTHER_SESSION: TokenHash = [8; 32];

    fn config(endpoints: GoogleEndpoints) -> GoogleOAuthConfig {
        GoogleOAuthConfig {
            client_id: "client-123.apps.googleusercontent.com".to_owned(),
            client_secret: Zeroizing::new("very-secret-client".to_owned()),
            endpoints,
        }
    }

    fn origin() -> Url {
        Url::parse("https://mail.example.com").unwrap()
    }

    fn draft() -> Draft {
        Draft {
            email: "owner@gmail.com".to_owned(),
            target: Target::New {
                name: "Gmail".to_owned(),
                display_name: None,
            },
        }
    }

    fn google() -> GoogleOAuth {
        GoogleOAuth::new(config(GoogleEndpoints::google()), &origin()).unwrap()
    }

    #[test]
    fn rfc7636_appendix_b_vector() {
        let octets = [
            116, 24, 223, 180, 151, 153, 224, 37, 79, 250, 96, 125, 216, 173, 187, 186, 22, 212,
            37, 77, 105, 214, 191, 240, 91, 88, 5, 88, 83, 132, 141, 121,
        ];
        let pkce = Pkce::from_bytes(&octets);
        assert_eq!(
            pkce.verifier().expose(),
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"
        );
        assert_eq!(
            pkce.challenge(),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let generated = Pkce::generate();
        assert_eq!(generated.verifier().expose().len(), 43);
        assert_ne!(generated.verifier(), Pkce::generate().verifier());
    }

    #[tokio::test]
    async fn authorize_url_carries_every_parameter() {
        let oauth = google();
        assert_eq!(
            oauth.redirect_uri(),
            "https://mail.example.com/oauth/google/callback"
        );
        let url = oauth.start(SESSION, draft());
        assert_eq!(
            url.as_str().split('?').next(),
            Some("https://accounts.google.com/o/oauth2/v2/auth")
        );
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        let expect = |key: &str, value: &str| assert_eq!(params[key], value, "{key}");
        expect("response_type", "code");
        expect("client_id", "client-123.apps.googleusercontent.com");
        expect(
            "redirect_uri",
            "https://mail.example.com/oauth/google/callback",
        );
        expect("scope", "https://mail.google.com/");
        expect("code_challenge_method", "S256");
        expect("access_type", "offline");
        expect("prompt", "consent");
        expect("login_hint", "owner@gmail.com");
        assert_eq!(params.len(), 10);
        assert!(!url.as_str().contains("very-secret-client"));

        let state = &params["state"];
        assert_eq!(URL_SAFE_NO_PAD.decode(state).unwrap().len(), 32);
        let started = oauth.take(state, &SESSION).unwrap();
        assert_eq!(started.draft, draft());
        assert_eq!(params["code_challenge"], started.pkce.challenge());
    }

    fn state_of(url: &Url) -> String {
        url.query_pairs()
            .find(|(k, _)| k == "state")
            .map(|(_, v)| v.into_owned())
            .unwrap()
    }

    #[tokio::test]
    async fn pending_is_single_use_and_bound_to_the_session() {
        let oauth = google();
        let state = state_of(&oauth.start(SESSION, draft()));
        assert!(oauth.take("unknown", &SESSION).is_none());
        assert!(oauth.take(&state, &OTHER_SESSION).is_none());
        assert!(oauth.take(&state, &SESSION).is_some());
        assert!(oauth.take(&state, &SESSION).is_none());
    }

    #[tokio::test]
    async fn pending_expires_and_is_capped() {
        let oauth = google();
        let state = state_of(&oauth.start(SESSION, draft()));
        oauth
            .pending
            .lock()
            .unwrap()
            .get_mut(&state)
            .unwrap()
            .started -= PENDING_TTL;
        assert!(oauth.take(&state, &SESSION).is_none());

        let states: Vec<String> = (0..=MAX_PENDING)
            .map(|_| state_of(&oauth.start(SESSION, draft())))
            .collect();
        assert_eq!(oauth.pending.lock().unwrap().len(), MAX_PENDING);
        let kept = states
            .iter()
            .filter(|s| oauth.take(s, &SESSION).is_some())
            .count();
        assert_eq!(kept, MAX_PENDING);
    }

    #[test]
    fn options_need_id_and_exactly_one_secret() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("secret");
        std::fs::write(&file, "from-file\n").unwrap();
        let id = || Some("id".to_owned());
        let env = || Some("from-env".to_owned());

        assert!(
            GoogleOAuthConfig::from_options(None, None, None)
                .unwrap()
                .is_none()
        );
        let from_file = GoogleOAuthConfig::from_options(id(), Some(&file), None)
            .unwrap()
            .unwrap();
        assert_eq!(from_file.client_secret.as_str(), "from-file");
        assert_eq!(from_file.endpoints, GoogleEndpoints::google());
        let from_env = GoogleOAuthConfig::from_options(id(), None, env())
            .unwrap()
            .unwrap();
        assert_eq!(from_env.client_secret.as_str(), "from-env");

        assert!(GoogleOAuthConfig::from_options(id(), None, None).is_err());
        assert!(GoogleOAuthConfig::from_options(None, None, env()).is_err());
        assert!(GoogleOAuthConfig::from_options(None, Some(&file), None).is_err());
        assert!(GoogleOAuthConfig::from_options(id(), Some(&file), env()).is_err());
        assert!(GoogleOAuthConfig::from_options(Some(" ".to_owned()), None, env()).is_err());
        assert!(GoogleOAuthConfig::from_options(id(), None, Some("\n".to_owned())).is_err());
        let missing = dir.path().join("missing");
        assert!(GoogleOAuthConfig::from_options(id(), Some(&missing), None).is_err());
    }

    /// A token endpoint answering from a script and recording each form.
    #[derive(Default)]
    struct Mock {
        replies: Mutex<VecDeque<(u16, Value)>>,
        forms: Mutex<Vec<HashMap<String, String>>>,
    }

    impl Mock {
        fn reply(&self, status: u16, body: Value) {
            self.replies.lock().unwrap().push_back((status, body));
        }

        fn forms(&self) -> Vec<HashMap<String, String>> {
            self.forms.lock().unwrap().clone()
        }
    }

    async fn token(State(mock): State<Arc<Mock>>, body: String) -> (StatusCode, String) {
        let form = form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        mock.forms.lock().unwrap().push(form);
        let (status, body) = mock
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or((500, json!({"error": "unscripted"})));
        (StatusCode::from_u16(status).unwrap(), body.to_string())
    }

    async fn mock_google() -> (Arc<Mock>, Arc<GoogleOAuth>) {
        let mock = Arc::new(Mock::default());
        let app = Router::new()
            .route("/token", post(token))
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let oauth = GoogleOAuth::new(
            config(GoogleEndpoints::loopback_for_tests(&base)),
            &origin(),
        )
        .unwrap();
        (mock, Arc::new(oauth))
    }

    #[tokio::test]
    async fn exchange_sends_code_and_verifier_and_needs_a_refresh_token() {
        let (mock, oauth) = mock_google().await;
        mock.reply(
            200,
            json!({"access_token": "ya29.access", "expires_in": 3599,
                   "refresh_token": "1//refresh", "scope": GOOGLE_SCOPE, "token_type": "Bearer"}),
        );
        let pkce = Pkce::generate();
        let grant = oauth.exchange_code("4/code", &pkce).await.unwrap();
        assert_eq!(grant.refresh_token.expose(), "1//refresh");
        assert_eq!(grant.access.token.expose(), "ya29.access");
        assert!(grant.access.is_fresh());

        let form = &mock.forms()[0];
        assert_eq!(form["grant_type"], "authorization_code");
        assert_eq!(form["code"], "4/code");
        assert_eq!(form["code_verifier"], pkce.verifier().expose());
        assert_eq!(
            form["redirect_uri"],
            "https://mail.example.com/oauth/google/callback"
        );
        assert_eq!(form["client_id"], "client-123.apps.googleusercontent.com");
        assert_eq!(form["client_secret"], "very-secret-client");

        mock.reply(
            200,
            json!({"access_token": "ya29.access", "expires_in": 3599}),
        );
        assert_eq!(
            oauth.exchange_code("4/code", &pkce).await.unwrap_err(),
            OAuthError::NoRefreshToken
        );
        mock.reply(
            400,
            json!({"error": "invalid_grant", "error_description": "Bad Request"}),
        );
        assert_eq!(
            oauth.exchange_code("4/used", &pkce).await.unwrap_err(),
            OAuthError::Revoked("Bad Request".to_owned())
        );
    }

    #[tokio::test]
    async fn refresh_maps_invalid_grant_to_revoked() {
        let (mock, oauth) = mock_google().await;
        let refresh = Secret::new("1//refresh".to_owned());
        mock.reply(200, json!({"access_token": "ya29.new", "expires_in": 3599}));
        assert_eq!(
            oauth.refresh(&refresh).await.unwrap().token.expose(),
            "ya29.new"
        );
        let form = &mock.forms()[0];
        assert_eq!(form["grant_type"], "refresh_token");
        assert_eq!(form["refresh_token"], "1//refresh");
        assert_eq!(form["client_secret"], "very-secret-client");

        mock.reply(
            400,
            json!({"error": "invalid_grant", "error_description": "Token has been expired or revoked."}),
        );
        assert_eq!(
            oauth.refresh(&refresh).await.unwrap_err(),
            OAuthError::Revoked("Token has been expired or revoked.".to_owned())
        );
        mock.reply(401, json!({"error": "invalid_client"}));
        assert!(matches!(
            oauth.refresh(&refresh).await,
            Err(OAuthError::Unavailable(why)) if why.contains("invalid_client")
        ));
        mock.reply(503, json!("not an error object"));
        assert!(matches!(
            oauth.refresh(&refresh).await,
            Err(OAuthError::Unavailable(_))
        ));
        mock.reply(200, json!({"access_token": "", "expires_in": 3599}));
        assert!(matches!(
            oauth.refresh(&refresh).await,
            Err(OAuthError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn google_endpoints_refuse_plain_http() {
        let mut config = config(GoogleEndpoints::google());
        config.endpoints.token = Url::parse("http://127.0.0.1:9/token").unwrap();
        let oauth = GoogleOAuth::new(config, &origin()).unwrap();
        let refresh = Secret::new("1//refresh".to_owned());
        assert!(matches!(
            oauth.refresh(&refresh).await,
            Err(OAuthError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn tokens_are_cached_until_the_skew_and_refreshed_on_force() {
        let (mock, oauth) = mock_google().await;
        let tokens = GoogleTokens::new(oauth);
        let account = AccountId(1);
        let refresh = Secret::new("1//refresh".to_owned());

        mock.reply(200, json!({"access_token": "a1", "expires_in": 3599}));
        assert_eq!(
            tokens
                .access_token(account, &refresh, false)
                .await
                .unwrap()
                .expose(),
            "a1"
        );
        assert_eq!(
            tokens
                .access_token(account, &refresh, false)
                .await
                .unwrap()
                .expose(),
            "a1"
        );
        assert_eq!(mock.forms().len(), 1);

        mock.reply(200, json!({"access_token": "a2", "expires_in": 30}));
        let forced = tokens.access_token(account, &refresh, true).await.unwrap();
        assert_eq!(forced.expose(), "a2");
        // Expires within the skew: refreshed again before use.
        mock.reply(200, json!({"access_token": "a3", "expires_in": 3599}));
        let next = tokens.access_token(account, &refresh, false).await.unwrap();
        assert_eq!(next.expose(), "a3");
        assert_eq!(mock.forms().len(), 3);

        // A failed refresh drops the cached token.
        mock.reply(400, json!({"error": "invalid_grant"}));
        assert_eq!(
            tokens.access_token(account, &refresh, true).await,
            Err(OAuthError::Revoked("invalid_grant".to_owned()))
        );
        mock.reply(200, json!({"access_token": "a4", "expires_in": 3599}));
        let after = tokens.access_token(account, &refresh, false).await.unwrap();
        assert_eq!(after.expose(), "a4");

        tokens.forget(account);
        mock.reply(200, json!({"access_token": "a5", "expires_in": 3599}));
        let fresh = tokens.access_token(account, &refresh, false).await.unwrap();
        assert_eq!(fresh.expose(), "a5");
        assert_eq!(mock.forms().len(), 6);
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_refresh() {
        let (mock, oauth) = mock_google().await;
        let tokens = Arc::new(GoogleTokens::new(oauth));
        let refresh = Secret::new("1//refresh".to_owned());
        mock.reply(200, json!({"access_token": "shared", "expires_in": 3599}));
        let calls = (0..4).map(|_| {
            let tokens = tokens.clone();
            let refresh = refresh.clone();
            tokio::spawn(async move { tokens.access_token(AccountId(1), &refresh, true).await })
        });
        for call in calls.collect::<Vec<_>>() {
            assert_eq!(call.await.unwrap().unwrap().expose(), "shared");
        }
        assert_eq!(mock.forms().len(), 1);

        mock.reply(200, json!({"access_token": "other", "expires_in": 3599}));
        let other = tokens
            .access_token(AccountId(2), &refresh, false)
            .await
            .unwrap();
        assert_eq!(other.expose(), "other");
        assert_eq!(mock.forms().len(), 2);
    }

    #[tokio::test]
    async fn inserted_grant_is_used_without_a_refresh() {
        let (mock, oauth) = mock_google().await;
        mock.reply(
            200,
            json!({"access_token": "granted", "expires_in": 3599, "refresh_token": "1//r"}),
        );
        let grant = oauth
            .exchange_code("4/code", &Pkce::generate())
            .await
            .unwrap();
        let tokens = GoogleTokens::new(oauth);
        tokens.insert(AccountId(3), grant.access);
        let token = tokens
            .access_token(AccountId(3), &grant.refresh_token, false)
            .await
            .unwrap();
        assert_eq!(token.expose(), "granted");
        assert_eq!(mock.forms().len(), 1);
    }

    #[tokio::test]
    async fn debug_output_hides_secrets() {
        let config = config(GoogleEndpoints::google());
        let pkce = Pkce::generate();
        let oauth = GoogleOAuth::new(config.clone(), &origin()).unwrap();
        let state = state_of(&oauth.start(SESSION, draft()));
        let started = oauth.take(&state, &SESSION).unwrap();
        let grant = Grant {
            refresh_token: Secret::new("1//refresh-secret".to_owned()),
            access: AccessToken {
                token: Secret::new("ya29.access-secret".to_owned()),
                expires_at: Instant::now(),
                fetched: Instant::now(),
            },
        };
        let printed = format!("{config:?} {pkce:?} {started:?} {grant:?}");
        for secret in [
            "very-secret-client",
            pkce.verifier().expose(),
            started.pkce.verifier().expose(),
            "1//refresh-secret",
            "ya29.access-secret",
        ] {
            assert!(!printed.contains(secret), "{secret} in {printed}");
        }
        assert!(printed.contains("client-123.apps.googleusercontent.com"));
    }
}
