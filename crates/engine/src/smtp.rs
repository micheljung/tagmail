//! SMTP submission with lettre over rustls (ring, Mozilla roots): implicit
//! TLS or STARTTLS as the account says; plaintext only with the server's
//! development flag that also turns IMAP TLS off.

use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use lettre::Address;
use lettre::address::Envelope;
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{AsyncSmtpConnection, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt};
use lettre::transport::smtp::extension::{ClientId, Extension, MailBodyParameter, MailParameter};
use tagmail_api_core::BoxFuture;
use tagmail_api_core::dto::AuthMethod;
use tagmail_core::AccountId;
use tagmail_imap::{Password, Security};
use tagmail_store::Sealed;
use tagmail_store::rusqlite::OptionalExtension;

use crate::AccessTokens;
use crate::error::{CLOSED, CONNECT_FAILED, Error, PROTOCOL_FAILED, Result, TIMED_OUT, TLS_FAILED};
use crate::supervisor::{Stores, oauth_token};

/// Timeout of a submission, plus [`MIN_RATE`] for the message itself.
pub const SMTP_TIMEOUT: Duration = Duration::from_secs(120);
/// Slowest upload the timeout allows for, in bytes per second.
const MIN_RATE: u64 = 32 * 1024;
/// Message bytes handed to the connection at a time.
const CHUNK: usize = 64 * 1024;

/// How the SMTP login proves identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SmtpAuth {
    /// PLAIN or LOGIN with the account password.
    #[default]
    Password,
    /// XOAUTH2; `password` carries the OAuth access token.
    XOAuth2,
}

impl From<AuthMethod> for SmtpAuth {
    fn from(method: AuthMethod) -> SmtpAuth {
        match method {
            AuthMethod::Password => SmtpAuth::Password,
            AuthMethod::OauthGoogle => SmtpAuth::XOAuth2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SmtpServer {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub username: String,
    pub password: Password,
    pub auth: SmtpAuth,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmtpError {
    /// The server rejected the message for good (5xx); retrying will not
    /// help.
    pub permanent: bool,
    /// The server refused the login.
    pub auth: bool,
    /// The submission broke off without the server's answer to the
    /// message (connection lost or timed out after DATA), so the server
    /// may have accepted it; sending again could deliver it twice.
    pub maybe_accepted: bool,
    pub message: String,
}

/// Runs once the server has answered DATA, before the first message byte
/// goes out; the submission waits for it and gives up, sending nothing, if
/// it fails.
pub type BeforeData = Box<dyn FnOnce() -> BoxFuture<Result<(), SmtpError>> + Send>;

/// Submits one message, read from a file; tests substitute a recorder.
pub trait SmtpSender: Send + Sync + 'static {
    fn send(
        &self,
        server: SmtpServer,
        from: String,
        recipients: Vec<String>,
        message: PathBuf,
        before_data: BeforeData,
    ) -> BoxFuture<Result<(), SmtpError>>;

    /// Connects and logs in without sending anything.
    fn check(&self, server: SmtpServer) -> BoxFuture<Result<(), SmtpError>> {
        let _ = server;
        Box::pin(async {
            Err(permanent(
                "this sender cannot test an SMTP server".to_owned(),
            ))
        })
    }
}

/// Submits with lettre's connection API so the message streams from its
/// file to DATA in chunks instead of being loaded whole.
#[derive(Debug, Clone, Default)]
pub struct LettreSender {
    /// Submit without TLS whatever the account says; for local test
    /// servers only.
    pub insecure_plaintext: bool,
}

fn permanent(message: String) -> SmtpError {
    SmtpError {
        permanent: true,
        auth: false,
        maybe_accepted: false,
        message,
    }
}

fn smtp(e: lettre::transport::smtp::Error) -> SmtpError {
    SmtpError {
        permanent: e.is_permanent(),
        auth: false,
        maybe_accepted: false,
        message: e.to_string(),
    }
}

/// Like [`smtp`] once the message is on its way: only a 4xx or 5xx reply
/// says for sure that the server did not take it.
fn after_data(e: lettre::transport::smtp::Error) -> SmtpError {
    let replied = e.is_permanent() || e.is_transient();
    SmtpError {
        maybe_accepted: !replied,
        ..smtp(e)
    }
}

/// Like [`smtp`] for an account test: the server's own replies in full,
/// failures below SMTP as a fixed category.
fn coarse(e: lettre::transport::smtp::Error) -> SmtpError {
    if e.is_permanent() || e.is_transient() || e.is_client() {
        return smtp(e);
    }
    let category = if e.is_timeout() {
        TIMED_OUT
    } else if e.is_tls() {
        TLS_FAILED
    } else if e.is_response() {
        PROTOCOL_FAILED
    } else if e.is_transport_shutdown() {
        CLOSED
    } else {
        CONNECT_FAILED
    };
    SmtpError {
        permanent: false,
        auth: false,
        maybe_accepted: false,
        message: category.to_owned(),
    }
}

/// The message file in chunks; a read error ends it early and is kept.
struct Chunks {
    file: File,
    error: Arc<Mutex<Option<io::Error>>>,
}

impl Iterator for Chunks {
    type Item = Vec<u8>;

    fn next(&mut self) -> Option<Vec<u8>> {
        let mut buf = vec![0u8; CHUNK];
        match self.file.read(&mut buf) {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some(buf)
            }
            Err(e) => {
                *self.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(e);
                None
            }
        }
    }
}

/// Whether the file has bytes outside ASCII. Blocking.
fn has_8bit(path: &PathBuf) -> io::Result<bool> {
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(false);
        }
        if !buf[..n].is_ascii() {
            return Ok(true);
        }
    }
}

/// Connects with the account's TLS mode and authenticates; failures go
/// through `error`.
async fn login(
    insecure: bool,
    server: SmtpServer,
    error: fn(lettre::transport::smtp::Error) -> SmtpError,
) -> Result<AsyncSmtpConnection, SmtpError> {
    let hello = ClientId::default();
    let tls = || {
        TlsParameters::new_rustls(server.host.clone()).map_err(|e| SmtpError {
            permanent: true,
            ..error(e)
        })
    };
    let security = if insecure {
        Security::Plain
    } else {
        server.security
    };
    let wrapper = match security {
        Security::Tls => Some(tls()?),
        _ => None,
    };
    let address = (server.host.as_str(), server.port);
    let mut conn =
        AsyncSmtpConnection::connect_tokio1(address, Some(SMTP_TIMEOUT), &hello, wrapper, None)
            .await
            .map_err(error)?;
    if security == Security::StartTls {
        conn.starttls(tls()?, &hello).await.map_err(error)?;
    }
    let credentials = Credentials::new(server.username, server.password.expose().to_owned());
    let mechanisms: &[Mechanism] = match server.auth {
        SmtpAuth::Password => &[Mechanism::Plain, Mechanism::Login],
        SmtpAuth::XOAuth2 => &[Mechanism::Xoauth2],
    };
    conn.auth(mechanisms, &credentials).await.map_err(|e| {
        let auth = e.is_permanent();
        SmtpError { auth, ..error(e) }
    })?;
    Ok(conn)
}

/// `streaming` is set once message bytes may have gone out.
async fn submit(
    insecure: bool,
    server: SmtpServer,
    envelope: Envelope,
    path: PathBuf,
    before_data: BeforeData,
    streaming: Arc<AtomicBool>,
) -> Result<(), SmtpError> {
    let read = |e: io::Error| permanent(format!("reading the queued message: {e}"));
    let eight_bit = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || has_8bit(&path))
            .await
            .map_err(|e| permanent(e.to_string()))?
            .map_err(read)?
    };
    let file = File::open(&path).map_err(read)?;
    let mut conn = login(insecure, server, smtp).await?;
    let mut parameters = Vec::new();
    let non_ascii = envelope
        .from()
        .into_iter()
        .chain(envelope.to())
        .any(|a| !AsRef::<str>::as_ref(a).is_ascii());
    if non_ascii {
        if !conn.server_info().supports_feature(Extension::SmtpUtfEight) {
            return Err(permanent(
                "non-ASCII addresses need SMTPUTF8, which the server lacks".to_owned(),
            ));
        }
        parameters.push(MailParameter::SmtpUtfEight);
    }
    if eight_bit {
        if !conn.server_info().supports_feature(Extension::EightBitMime) {
            return Err(permanent(
                "the message needs 8BITMIME, which the server lacks".to_owned(),
            ));
        }
        parameters.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }
    conn.command(Mail::new(envelope.from().cloned(), parameters))
        .await
        .map_err(smtp)?;
    for to in envelope.to() {
        conn.command(Rcpt::new(to.clone(), Vec::new()))
            .await
            .map_err(smtp)?;
    }
    conn.command(Data).await.map_err(smtp)?;
    // On failure the connection is dropped without the final dot, so the
    // server discards the transaction.
    before_data().await?;
    streaming.store(true, Ordering::SeqCst);
    let error = Arc::new(Mutex::new(None));
    let chunks = Chunks {
        file,
        error: error.clone(),
    };
    let accepted = conn.message_iter(chunks).await;
    let failed = error.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(e) = failed {
        conn.abort().await;
        return Err(permanent(format!(
            "reading the queued message failed while sending, so it may have arrived \
             truncated: {e}"
        )));
    }
    accepted.map_err(after_data)?;
    let _ = conn.quit().await;
    Ok(())
}

impl SmtpSender for LettreSender {
    fn check(&self, server: SmtpServer) -> BoxFuture<Result<(), SmtpError>> {
        let insecure = self.insecure_plaintext;
        Box::pin(async move {
            let mut conn = login(insecure, server, coarse).await?;
            let _ = conn.quit().await;
            Ok(())
        })
    }

    fn send(
        &self,
        server: SmtpServer,
        from: String,
        recipients: Vec<String>,
        message: PathBuf,
        before_data: BeforeData,
    ) -> BoxFuture<Result<(), SmtpError>> {
        let insecure = self.insecure_plaintext;
        Box::pin(async move {
            let parse = |a: &str| {
                a.parse::<Address>()
                    .map_err(|e| permanent(format!("address {a:?}: {e}")))
            };
            let to = recipients
                .iter()
                .map(|r| parse(r))
                .collect::<Result<Vec<_>, _>>()?;
            let envelope = Envelope::new(Some(parse(&from)?), to)
                .map_err(|e| permanent(format!("envelope: {e}")))?;
            let size = std::fs::metadata(&message).map(|m| m.len()).unwrap_or(0);
            let limit = SMTP_TIMEOUT + Duration::from_secs(size / MIN_RATE);
            let streaming = Arc::new(AtomicBool::new(false));
            let submission = submit(
                insecure,
                server,
                envelope,
                message,
                before_data,
                streaming.clone(),
            );
            tokio::time::timeout(limit, submission)
                .await
                .unwrap_or_else(|_| {
                    Err(SmtpError {
                        permanent: false,
                        auth: false,
                        maybe_accepted: streaming.load(Ordering::SeqCst),
                        message: "the SMTP server timed out".to_owned(),
                    })
                })
        })
    }
}

/// An account's SMTP settings with the decrypted password, or for an
/// OAuth account an access token from `tokens` (`force`: refreshed).
pub async fn load_server(
    stores: &Stores,
    tokens: Option<&dyn AccessTokens>,
    id: AccountId,
    force: bool,
) -> Result<SmtpServer> {
    let row = stores
        .config
        .read(move |c| {
            Ok(c.query_row(
                "SELECT smtp_host, smtp_port, smtp_tls, username, secret_ct, secret_nonce, \
                 auth_method FROM account WHERE id = ?1",
                [id.0],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, u16>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        Sealed {
                            ciphertext: r.get(4)?,
                            nonce: r.get(5)?,
                        },
                        r.get::<_, String>(6)?,
                    ))
                },
            )
            .optional()?)
        })
        .await?;
    let (host, port, tls, username, sealed, auth_method) = row.ok_or(Error::NoAccount(id.0))?;
    let auth_method = AuthMethod::parse(&auth_method)
        .ok_or_else(|| Error::InvalidAccount(format!("auth_method {auth_method:?}")))?;
    let security = match tls.as_str() {
        "tls" => Security::Tls,
        "starttls" => Security::StartTls,
        other => return Err(Error::InvalidAccount(format!("smtp_tls {other:?}"))),
    };
    let secret = stores
        .vault
        .open(id, &sealed)
        .map_err(tagmail_store::Error::from)?;
    let password = match auth_method {
        AuthMethod::Password => Password::new(secret.as_str()),
        AuthMethod::OauthGoogle => {
            let refresh_token = tagmail_api_core::Secret::new(secret.as_str().to_owned());
            oauth_token(tokens, Some(id), &refresh_token, force).await?
        }
    };
    Ok(SmtpServer {
        host,
        port,
        security,
        username,
        password,
        auth: SmtpAuth::from(auth_method),
    })
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    use super::*;

    fn server(port: u16) -> SmtpServer {
        SmtpServer {
            host: "127.0.0.1".to_owned(),
            port,
            security: Security::Tls,
            username: "u".to_owned(),
            password: Password::new("p"),
            auth: SmtpAuth::Password,
        }
    }

    /// Serves one connection: writes each reply after reading a line,
    /// the first one right away.
    fn scripted(replies: &'static [&'static str]) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            for (i, reply) in replies.iter().enumerate() {
                if i > 0 {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                }
                let _ = writer.write_all(reply.as_bytes());
            }
        });
        port
    }

    async fn check(port: u16) -> String {
        let sender = LettreSender {
            insecure_plaintext: true,
        };
        sender.check(server(port)).await.unwrap_err().message
    }

    #[tokio::test]
    async fn account_test_shows_categories_below_smtp() {
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        assert_eq!(check(port).await, CONNECT_FAILED);
        assert_eq!(
            check(scripted(&["SSH-2.0-OpenSSH_9.6 internal-host\r\n"])).await,
            PROTOCOL_FAILED
        );
    }

    #[tokio::test]
    async fn account_test_keeps_the_servers_reply() {
        let port = scripted(&[
            "220 mail ready\r\n",
            "250-mail\r\n250 AUTH PLAIN LOGIN\r\n",
            "535 5.7.8 bad credentials\r\n",
        ]);
        let message = check(port).await;
        assert!(message.contains("bad credentials"), "{message}");
    }

    /// Serves one submission: answers MAIL with `mail`, then after the
    /// message's final dot writes `after_dot`, or with `None` closes the
    /// connection unanswered.
    fn submission(mail: &'static str, after_dot: Option<&'static str>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let _ = writer.write_all(b"220 mail ready\r\n");
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let command = line.to_ascii_uppercase();
                let reply = if command.starts_with("EHLO") {
                    "250-mail\r\n250 AUTH PLAIN LOGIN\r\n"
                } else if command.starts_with("AUTH") {
                    "235 2.7.0 accepted\r\n"
                } else if command.starts_with("MAIL") {
                    mail
                } else if command.starts_with("RCPT") {
                    "250 ok\r\n"
                } else if command.starts_with("DATA") {
                    let _ = writer.write_all(b"354 go ahead\r\n");
                    while line != ".\r\n" {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                    }
                    match after_dot {
                        Some(reply) => reply,
                        None => return,
                    }
                } else if command.starts_with("QUIT") {
                    let _ = writer.write_all(b"221 bye\r\n");
                    return;
                } else {
                    "500 unknown\r\n"
                };
                let _ = writer.write_all(reply.as_bytes());
            }
        });
        port
    }

    /// Submits a small message to `port`; also says whether `before_data`
    /// ran.
    async fn submit_to(port: u16, hook_fails: bool) -> (Result<(), SmtpError>, bool) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.eml");
        std::fs::write(&path, b"Subject: x\r\n\r\nbody\r\n").unwrap();
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let before_data: BeforeData = Box::new(move || {
            Box::pin(async move {
                flag.store(true, Ordering::SeqCst);
                if hook_fails {
                    return Err(SmtpError {
                        permanent: false,
                        auth: false,
                        maybe_accepted: false,
                        message: "disk full".to_owned(),
                    });
                }
                Ok(())
            })
        });
        let sender = LettreSender {
            insecure_plaintext: true,
        };
        let to = vec!["ann@x.example".to_owned()];
        let result = sender
            .send(
                server(port),
                "me@a.example".to_owned(),
                to,
                path,
                before_data,
            )
            .await;
        (result, ran.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn only_a_submission_broken_off_after_data_may_have_been_accepted() {
        let ok = "250 ok\r\n";
        let (result, ran) = submit_to(submission(ok, Some("250 queued\r\n")), false).await;
        assert!(result.is_ok() && ran, "{result:?}");

        let (result, ran) = submit_to(submission(ok, None), false).await;
        let e = result.unwrap_err();
        assert!(
            ran && e.maybe_accepted && !e.permanent,
            "no reply to the dot: {e:?}"
        );

        let (result, _) = submit_to(submission(ok, Some("451 4.3.0 try later\r\n")), false).await;
        let e = result.unwrap_err();
        assert!(!e.maybe_accepted && !e.permanent, "4xx to the dot: {e:?}");

        let (result, _) = submit_to(submission(ok, Some("554 5.7.1 spam\r\n")), false).await;
        let e = result.unwrap_err();
        assert!(!e.maybe_accepted && e.permanent, "5xx to the dot: {e:?}");

        let mail = "421 4.7.0 too busy\r\n";
        let (result, ran) = submit_to(submission(mail, None), false).await;
        let e = result.unwrap_err();
        assert!(!ran && !e.maybe_accepted, "refused before DATA: {e:?}");

        let (result, ran) = submit_to(submission(ok, Some("250 queued\r\n")), true).await;
        let e = result.unwrap_err();
        assert!(
            ran && !e.maybe_accepted,
            "nothing sent when DATA is not recorded: {e:?}"
        );
        assert_eq!(e.message, "disk full");
    }

    #[tokio::test]
    async fn xoauth2_sends_the_bearer_initial_response() {
        use base64::Engine as _;
        let (tx, rx) = std::sync::mpsc::channel();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            writer.write_all(b"220 mail ready\r\n").unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            writer
                .write_all(b"250-mail\r\n250 AUTH XOAUTH2\r\n")
                .unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            tx.send(line.clone()).unwrap();
            writer.write_all(b"235 2.7.0 accepted\r\n").unwrap();
            line.clear();
            let _ = reader.read_line(&mut line);
            let _ = writer.write_all(b"221 bye\r\n");
        });
        let sender = LettreSender {
            insecure_plaintext: true,
        };
        let mut s = server(port);
        s.username = "me@gmail.com".to_owned();
        s.password = Password::new("tok");
        s.auth = SmtpAuth::XOAuth2;
        sender.check(s).await.unwrap();
        let line = rx.recv().unwrap();
        let expected = base64::engine::general_purpose::STANDARD
            .encode("user=me@gmail.com\x01auth=Bearer tok\x01\x01");
        assert_eq!(line.trim_end(), format!("AUTH XOAUTH2 {expected}"));
    }
}
