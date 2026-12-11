//! Gmail sign-in over HTTP: start, a mock Google token endpoint, finish,
//! with fake IMAP and SMTP servers that accept XOAUTH2 in place of Gmail's.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tagmail_api_core::dto::{AuthMethod, TlsMode};
use tagmail_api_core::{NewAccount, Secret, Store};
use tagmail_api_server::auth::{AuthConfig, parse_origin};
use tagmail_api_server::oauth::{GoogleEndpoints, GoogleOAuthConfig, MailServer};
use tagmail_api_server::{Config, Server};
use tagmail_core::AccountId;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use url::Url;
use zeroize::Zeroizing;

const PASSWORD: &str = "correct horse battery";
const ORIGIN: &str = "https://mail.example.com";
const CLIENT_ID: &str = "client-123.apps.googleusercontent.com";
const CLIENT_SECRET: &str = "client-secret-never-logged";
const EMAIL: &str = "owner@gmail.com";
const TIMEOUT: Duration = Duration::from_secs(10);

/// Everything the test binary logs, to check that no secret shows up.
static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());

struct Capture;

impl io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        LOGS.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn capture_logs() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(
                "debug,tagmail_api_server=trace,tagmail_api_core=trace,tagmail_engine=trace,tagmail_imap=trace",
            ))
            .with_ansi(false)
            .with_writer(|| Capture)
            .init();
    });
}

/// The token endpoint: codes and refresh tokens map to tokens named after
/// them; `4/used` is refused and `4/no-refresh` gets no refresh token.
#[derive(Default)]
struct Google {
    forms: Mutex<Vec<HashMap<String, String>>>,
}

async fn token(State(google): State<Arc<Google>>, body: String) -> (StatusCode, String) {
    let form: HashMap<String, String> = form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    google.forms.lock().unwrap().push(form.clone());
    let reply = match form["grant_type"].as_str() {
        "authorization_code" => match form["code"].as_str() {
            "4/used" => {
                return (
                    StatusCode::BAD_REQUEST,
                    json!({"error": "invalid_grant", "error_description": "Bad Request"})
                        .to_string(),
                );
            }
            "4/no-refresh" => json!({"access_token": "ya29.granted-none", "expires_in": 3599}),
            code => {
                let name = code.trim_start_matches("4/");
                json!({
                    "access_token": format!("ya29.granted-{name}"),
                    "expires_in": 3599,
                    "refresh_token": format!("1//refresh-{name}"),
                    "scope": "https://mail.google.com/",
                    "token_type": "Bearer",
                })
            }
        },
        "refresh_token" => {
            let name = form["refresh_token"].trim_start_matches("1//refresh-");
            json!({"access_token": format!("ya29.refreshed-{name}"), "expires_in": 3599})
        }
        _ => return (StatusCode::BAD_REQUEST, "{}".to_owned()),
    };
    (StatusCode::OK, reply.to_string())
}

/// `(user, access token)` of every XOAUTH2 login the fakes saw.
type Logins = Arc<Mutex<Vec<(String, String)>>>;

fn xoauth2(encoded: &str) -> (String, String) {
    let raw = String::from_utf8(STANDARD.decode(encoded.trim()).unwrap()).unwrap();
    let mut user = String::new();
    let mut token = String::new();
    for part in raw.split('\x01') {
        if let Some(u) = part.strip_prefix("user=") {
            user = u.to_owned();
        } else if let Some(t) = part.strip_prefix("auth=Bearer ") {
            token = t.to_owned();
        }
    }
    (user, token)
}

/// Gmail accepts the login unless the token is a `reject` one.
fn accepted(token: &str) -> bool {
    token.starts_with("ya29.") && !token.contains("reject")
}

async fn imap_conn(stream: TcpStream, logins: Logins) {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    if write.write_all(b"* OK fake Gmail IMAP\r\n").await.is_err() {
        return;
    }
    while let Ok(Some(line)) = lines.next_line().await {
        let mut parts = line.splitn(3, ' ');
        let tag = parts.next().unwrap_or("*").to_owned();
        let command = parts.next().unwrap_or("").to_ascii_uppercase();
        let rest = parts.next().unwrap_or("");
        let reply = match command.as_str() {
            "CAPABILITY" => {
                format!("* CAPABILITY IMAP4rev1 AUTH=XOAUTH2 SASL-IR\r\n{tag} OK done\r\n")
            }
            "AUTHENTICATE" => {
                let (user, token) = xoauth2(rest.split(' ').nth(1).unwrap_or(""));
                let ok = accepted(&token);
                logins.lock().unwrap().push((user, token));
                if ok {
                    format!("{tag} OK authenticated\r\n")
                } else {
                    format!("{tag} NO [AUTHENTICATIONFAILED] Invalid credentials\r\n")
                }
            }
            "LIST" => format!("* LIST () \"/\" INBOX\r\n{tag} OK done\r\n"),
            "NOOP" => format!("{tag} OK done\r\n"),
            "LOGOUT" => {
                let _ = write
                    .write_all(format!("* BYE\r\n{tag} OK bye\r\n").as_bytes())
                    .await;
                return;
            }
            _ => format!("{tag} NO not in this fake\r\n"),
        };
        if write.write_all(reply.as_bytes()).await.is_err() {
            return;
        }
    }
}

async fn smtp_conn(stream: TcpStream, logins: Logins) {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    if write.write_all(b"220 fake Gmail ESMTP\r\n").await.is_err() {
        return;
    }
    while let Ok(Some(line)) = lines.next_line().await {
        let upper = line.to_ascii_uppercase();
        let reply = if upper.starts_with("EHLO") {
            "250-fake\r\n250 AUTH XOAUTH2\r\n".to_owned()
        } else if let Some(ir) = upper
            .starts_with("AUTH XOAUTH2 ")
            .then(|| &line["AUTH XOAUTH2 ".len()..])
        {
            let (user, token) = xoauth2(ir);
            let ok = accepted(&token);
            logins.lock().unwrap().push((user, token));
            if ok {
                "235 2.7.0 Accepted\r\n".to_owned()
            } else {
                "535 5.7.8 Username and Password not accepted\r\n".to_owned()
            }
        } else if upper.starts_with("QUIT") {
            let _ = write.write_all(b"221 bye\r\n").await;
            return;
        } else {
            "250 OK\r\n".to_owned()
        };
        if write.write_all(reply.as_bytes()).await.is_err() {
            return;
        }
    }
}

async fn serve_mail<F, Fut>(logins: Logins, conn: F) -> MailServer
where
    F: Fn(TcpStream, Logins) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(conn(stream, logins.clone()));
        }
    });
    MailServer {
        host: "127.0.0.1".to_owned(),
        port,
    }
}

struct Fixture {
    server: Server,
    client: reqwest::Client,
    google: Arc<Google>,
    imap: Logins,
    smtp: Logins,
    imap_port: u16,
    _data: TempDir,
    _keys: TempDir,
}

impl Fixture {
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.server.local_addr())
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        send(self.client.post(self.url(path)).json(&body)).await
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        send(self.client.get(self.url(path))).await
    }

    /// Starts a sign-in; returns the authorize URL's query.
    async fn start(&self, body: Value) -> HashMap<String, String> {
        let (status, started) = self.post("/api/oauth/google/start", body).await;
        assert_eq!(status, StatusCode::OK, "{started}");
        let url = Url::parse(started["url"].as_str().unwrap()).unwrap();
        url.query_pairs().into_owned().collect()
    }

    fn token_forms(&self) -> Vec<HashMap<String, String>> {
        self.google.forms.lock().unwrap().clone()
    }

    async fn account_row(&self, id: i64) -> (String, String, String, u16, Vec<u8>) {
        self.server
            .store()
            .config()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT auth_method, username, imap_host, imap_port, secret_ct \
                     FROM account WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )?)
            })
            .await
            .unwrap()
    }
}

async fn send(request: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let resp = request.send().await.unwrap();
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap();
    let body = resp.text().await.unwrap();
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

fn config(data: &TempDir, keys: &TempDir, auth: AuthConfig) -> Config {
    Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        data_dir: data.path().to_owned(),
        master_key: keys.path().join("master.key"),
        init_key: true,
        insecure_plain_imap: true,
        max_sse_clients: 2,
        auth,
        web_dir: None,
        push: Default::default(),
        render_author_css: false,
        android_app_links: Vec::new(),
    }
}

/// A logged-in client sending the session cookie and the CSRF header.
async fn owner(server: &Server) -> reqwest::Client {
    let base = format!("http://{}", server.local_addr());
    let (path, body) = match server.auth().setup_token() {
        Some(token) => (
            "/api/auth/setup",
            json!({ "token": token, "password": PASSWORD }),
        ),
        None => ("/api/auth/login", json!({ "password": PASSWORD })),
    };
    let resp = reqwest::Client::new()
        .post(format!("{base}{path}"))
        .header("x-requested-with", "tagmail")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let cookie = resp.headers()["set-cookie"].to_str().unwrap();
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("cookie", cookie.split(';').next().unwrap().parse().unwrap());
    headers.insert("x-requested-with", "tagmail".parse().unwrap());
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap()
}

/// A server with the engine, Google sign-in against the mock token
/// endpoint, and the fake mail servers standing in for Gmail's.
async fn fixture() -> Fixture {
    capture_logs();
    let google = Arc::new(Google::default());
    let app = Router::new()
        .route("/token", post(token))
        .with_state(google.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });

    let (imap, smtp) = (Logins::default(), Logins::default());
    let imap_server = serve_mail(imap.clone(), imap_conn).await;
    let imap_port = imap_server.port;
    let endpoints = GoogleEndpoints::loopback_for_tests(&base)
        .with_mail_servers_for_tests(imap_server, serve_mail(smtp.clone(), smtp_conn).await);
    let auth = AuthConfig {
        public_origin: Some(parse_origin(ORIGIN).unwrap()),
        google: Some(GoogleOAuthConfig {
            client_id: CLIENT_ID.to_owned(),
            client_secret: Zeroizing::new(CLIENT_SECRET.to_owned()),
            endpoints,
        }),
        ..AuthConfig::default()
    };
    let (data, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let server = Server::start_with_engine(
        &config(&data, &keys, auth),
        tagmail_engine::EngineConfig::default(),
    )
    .await
    .unwrap();
    let client = owner(&server).await;
    Fixture {
        server,
        client,
        google,
        imap,
        smtp,
        imap_port,
        _data: data,
        _keys: keys,
    }
}

async fn eventually(what: &str, check: impl Fn() -> bool) {
    let until = Instant::now() + TIMEOUT;
    while !check() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn saw(logins: &Logins, token: &str) -> bool {
    logins
        .lock()
        .unwrap()
        .iter()
        .any(|(user, t)| user == EMAIL && t == token)
}

#[tokio::test]
async fn sign_in_creates_and_reconnects_a_gmail_account() {
    let f = fixture().await;
    let (status, providers) = f.get("/api/oauth/providers").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(providers, json!({ "google": true }));

    let query = f
        .start(json!({ "email": EMAIL, "displayName": "Owner" }))
        .await;
    assert_eq!(query["login_hint"], EMAIL);
    assert_eq!(
        query["redirect_uri"],
        format!("{ORIGIN}/oauth/google/callback")
    );
    let (status, finished) = f
        .post(
            "/api/oauth/google/finish",
            json!({ "code": "4/one", "state": query["state"] }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{finished}");
    let id = finished["accountId"].as_i64().unwrap();
    assert_eq!(finished, json!({ "accountId": id }));

    // The code went to Google with the verifier behind the challenge.
    let forms = f.token_forms();
    let exchange = &forms[0];
    assert_eq!(exchange["grant_type"], "authorization_code");
    assert_eq!(exchange["code"], "4/one");
    assert_eq!(exchange["client_secret"], CLIENT_SECRET);
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(exchange["code_verifier"].as_bytes())),
        query["code_challenge"]
    );
    // The login check refreshed with the new grant and logged in to both.
    assert_eq!(forms[1]["refresh_token"], "1//refresh-one");
    assert!(saw(&f.imap, "ya29.refreshed-one"));
    assert!(saw(&f.smtp, "ya29.refreshed-one"));

    let (auth_method, username, host, port, sealed) = f.account_row(id).await;
    assert_eq!(auth_method, "oauth_google");
    assert_eq!(username, EMAIL);
    assert_eq!(host, "127.0.0.1");
    assert_eq!(port, f.imap_port);
    assert!(
        !sealed
            .windows("1//refresh-one".len())
            .any(|w| w == b"1//refresh-one")
    );
    let stored = f.server.store().account_settings(AccountId(id)).await;
    let stored = stored.unwrap().unwrap();
    assert_eq!(stored.password.expose(), "1//refresh-one");
    assert_eq!(stored.imap_tls, TlsMode::Tls);
    let (_, accounts) = f.get("/api/accounts").await;
    let account = &accounts["accounts"][0];
    assert_eq!(account["authMethod"], "oauth_google");
    assert_eq!(account["name"], EMAIL);
    assert_eq!(account["email"], EMAIL);

    // The engine syncs with the grant's access token, without a refresh.
    eventually("the sync login", || saw(&f.imap, "ya29.granted-one")).await;

    // A finished state cannot be replayed.
    let (status, replay) = f
        .post(
            "/api/oauth/google/finish",
            json!({ "code": "4/one", "state": query["state"] }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(replay["error"], "oauth_state_invalid");

    // Reconnect: same account, new refresh token, restarted with it.
    let query = f.start(json!({ "accountId": id })).await;
    assert_eq!(query["login_hint"], EMAIL);
    let (status, finished) = f
        .post(
            "/api/oauth/google/finish",
            json!({ "code": "4/two", "state": query["state"] }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{finished}");
    assert_eq!(finished, json!({ "accountId": id }));
    let stored = f.server.store().account_settings(AccountId(id)).await;
    assert_eq!(stored.unwrap().unwrap().password.expose(), "1//refresh-two");
    let (_, accounts) = f.get("/api/accounts").await;
    assert_eq!(accounts["accounts"].as_array().unwrap().len(), 1);
    eventually("the login after reconnecting", || {
        saw(&f.imap, "ya29.granted-two")
    })
    .await;

    f.server.shutdown().await.unwrap();
    let logs = String::from_utf8_lossy(&LOGS.lock().unwrap()).into_owned();
    assert!(logs.contains("Google account added"), "{logs}");
    for secret in [CLIENT_SECRET, "1//refresh-", "ya29.", "4/one", "4/two"] {
        assert!(!logs.contains(secret), "{secret} logged:\n{logs}");
    }
}

#[tokio::test]
async fn finish_refuses_bad_states_grants_and_logins() {
    let f = fixture().await;
    let finish = |state: &str, code: &str| json!({ "code": code, "state": state });

    let (status, body) = f
        .post("/api/oauth/google/finish", finish("bogus", "4/one"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "oauth_state_invalid");

    // Bound to the session that started it; another one cannot take it.
    let query = f.start(json!({ "email": EMAIL })).await;
    let other = owner(&f.server).await;
    let (status, body) = send(
        other
            .post(f.url("/api/oauth/google/finish"))
            .json(&finish(&query["state"], "4/one")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "oauth_state_invalid");
    let (status, body) = f
        .post(
            "/api/oauth/google/finish",
            finish(&query["state"], "4/no-refresh"),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "oauth_no_refresh_token");

    let query = f.start(json!({ "email": EMAIL })).await;
    let (status, body) = f
        .post(
            "/api/oauth/google/finish",
            finish(&query["state"], "4/used"),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "oauth_denied");

    // Gmail refuses the token: nothing is saved.
    let query = f.start(json!({ "email": EMAIL })).await;
    let (status, body) = f
        .post(
            "/api/oauth/google/finish",
            finish(&query["state"], "4/reject"),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "account_test_failed");
    let message = body["message"].as_str().unwrap();
    assert!(
        message.contains("IMAP") && message.contains("SMTP"),
        "{message}"
    );
    assert!(!message.contains("ya29."), "{message}");
    let (_, accounts) = f.get("/api/accounts").await;
    assert_eq!(accounts["accounts"], json!([]));

    let unauthenticated = reqwest::Client::new();
    for (path, body) in [
        ("/api/oauth/google/start", json!({ "email": EMAIL })),
        ("/api/oauth/google/finish", finish("bogus", "4/one")),
    ] {
        let (status, body) = send(
            unauthenticated
                .post(f.url(path))
                .header("x-requested-with", "tagmail")
                .json(&body),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {body}");
    }
    let (status, _) = send(unauthenticated.get(f.url("/api/oauth/providers"))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // The session's requests from another origin are refused.
    for path in ["/api/oauth/google/start", "/api/oauth/google/finish"] {
        let (status, body) = send(
            f.client
                .post(f.url(path))
                .header("origin", "https://evil.example")
                .json(&json!({ "email": EMAIL })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert_eq!(body["error"], "csrf");
    }

    f.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn start_validates_the_account() {
    let f = fixture().await;
    for body in [json!({}), json!({ "email": "not an address" })] {
        let (status, error) = f.post("/api/oauth/google/start", body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        assert_eq!(error["field"], "email");
    }
    let (status, error) = f
        .post(
            "/api/oauth/google/start",
            json!({ "email": EMAIL, "name": "x".repeat(201) }),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error["field"], "name");
    let (status, error) = f
        .post(
            "/api/oauth/google/start",
            json!({ "email": EMAIL, "extra": 1 }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");

    let (status, error) = f
        .post("/api/oauth/google/start", json!({ "accountId": 99 }))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    let password = f
        .server
        .store()
        .create_account(NewAccount {
            name: "Work".to_owned(),
            imap_host: "127.0.0.1".to_owned(),
            imap_port: 9,
            imap_tls: TlsMode::Tls,
            smtp_host: "127.0.0.1".to_owned(),
            smtp_port: 9,
            smtp_tls: TlsMode::Tls,
            username: "me@example.com".to_owned(),
            password: Secret::new("hunter2".to_owned()),
            auth_method: AuthMethod::Password,
            max_connections: 1,
            email: "me@example.com".to_owned(),
            display_name: None,
        })
        .await
        .unwrap();
    let (status, error) = f
        .post(
            "/api/oauth/google/start",
            json!({ "accountId": password.0 }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    f.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn providers_need_a_client_and_the_public_origin() {
    capture_logs();
    let client = GoogleOAuthConfig {
        client_id: CLIENT_ID.to_owned(),
        client_secret: Zeroizing::new(CLIENT_SECRET.to_owned()),
        endpoints: GoogleEndpoints::google(),
    };
    for (auth, google) in [
        (
            AuthConfig {
                public_origin: Some(parse_origin(ORIGIN).unwrap()),
                ..AuthConfig::default()
            },
            false,
        ),
        (
            AuthConfig {
                google: Some(client.clone()),
                ..AuthConfig::default()
            },
            false,
        ),
        (
            AuthConfig {
                public_origin: Some(parse_origin(ORIGIN).unwrap()),
                google: Some(client.clone()),
                ..AuthConfig::default()
            },
            true,
        ),
    ] {
        let (data, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let server = Server::start_with_engine(
            &config(&data, &keys, auth),
            tagmail_engine::EngineConfig::default(),
        )
        .await
        .unwrap();
        let client = owner(&server).await;
        let base = format!("http://{}", server.local_addr());
        let (status, providers) = send(client.get(format!("{base}/api/oauth/providers"))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(providers, json!({ "google": google }));
        if !google {
            let (status, error) = send(
                client
                    .post(format!("{base}/api/oauth/google/start"))
                    .json(&json!({ "email": EMAIL })),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(error["error"], "oauth_unavailable");
        }
        server.shutdown().await.unwrap();
    }
}
