//! Probe of a real ntfy server as a UnifiedPush distributor (network, so
//! ignored by default). It posts what `dispatch::send` posts, with the same
//! headers, and reads back what a subscriber gets:
//!
//! `NTFY_URL=https://ntfy.sh cargo test -p tagmail-api-server --test push_ntfy -- --ignored --nocapture`
//!
//! Every message is synthetic: a random topic and `x` bytes as plaintext.
//! The printed table goes to `docs/dev/spikes.md` §5. A 429 is recorded,
//! not treated as an answer.

use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use p256::SecretKey;
use p256::elliptic_curve::Generate;
use reqwest::{Client, Url};
use serde_json::Value;
use tagmail_api_server::outbound::webpki_tls;
use tagmail_api_server::push::dispatch::TTL_SECS;
use tagmail_api_server::push::ece;
use tagmail_api_server::push::vapid::{DEFAULT_SUBJECT, Vapid, VapidKey};
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(20);
const TOPIC_HEADER: &str = "inbox-1";

struct Variant {
    name: &'static str,
    authorization: bool,
    topic: bool,
    up_param: bool,
    /// Hold a streaming subscription open while publishing, as a
    /// distributor does.
    subscribe_first: bool,
    /// Messages published with the same `topic` header before polling.
    messages: usize,
    /// The publisher connects to another of the host's addresses than the
    /// subscriber (`dispatch` pins the first one its resolver returns).
    other_address: bool,
}

const VARIANTS: &[Variant] = &[
    Variant {
        name: "exact dispatch headers",
        authorization: true,
        topic: true,
        up_param: true,
        subscribe_first: true,
        messages: 1,
        other_address: false,
    },
    Variant {
        name: "without Authorization",
        authorization: false,
        topic: true,
        up_param: true,
        subscribe_first: true,
        messages: 1,
        other_address: false,
    },
    Variant {
        name: "without topic",
        authorization: true,
        topic: false,
        up_param: true,
        subscribe_first: true,
        messages: 1,
        other_address: false,
    },
    Variant {
        name: "without ?up=1",
        authorization: true,
        topic: true,
        up_param: false,
        subscribe_first: true,
        messages: 1,
        other_address: false,
    },
    Variant {
        name: "no prior subscriber",
        authorization: true,
        topic: true,
        up_param: true,
        subscribe_first: false,
        messages: 1,
        other_address: false,
    },
    Variant {
        name: "topic collapse (2 messages)",
        authorization: true,
        topic: true,
        up_param: true,
        subscribe_first: true,
        messages: 2,
        other_address: false,
    },
    Variant {
        name: "publisher on another address",
        authorization: true,
        topic: true,
        up_param: true,
        subscribe_first: true,
        messages: 1,
        other_address: true,
    },
];

struct Outcome {
    statuses: Vec<String>,
    delivered: String,
    encoding: String,
    attachment: bool,
    size: String,
    decrypted: String,
}

fn base() -> String {
    std::env::var("NTFY_URL")
        .unwrap_or_else(|_| "https://ntfy.sh".into())
        .trim_end_matches('/')
        .to_owned()
}

/// Wait between subscribing and publishing (`NTFY_SETTLE_SECS`).
fn settle() -> Duration {
    Duration::from_secs(
        std::env::var("NTFY_SETTLE_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(10),
    )
}

/// `up` + 12 random characters: the shape UnifiedPush distributors use.
fn random_topic() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).unwrap();
    let tail: String = bytes
        .iter()
        .map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char)
        .collect();
    format!("up{tail}")
}

/// A client that reaches the base URL's host only at `addr`, as
/// `outbound::pinned_client` does.
fn client(addr: Option<SocketAddr>) -> Client {
    let mut builder = Client::builder()
        .tls_backend_preconfigured(webpki_tls().unwrap())
        .timeout(TIMEOUT)
        .user_agent("Tagmail-Push");
    let url = Url::parse(&base()).unwrap();
    if let (Some(addr), Some(host)) = (addr, url.host_str()) {
        builder = builder.resolve(host, addr);
    }
    builder.build().unwrap()
}

/// The base host's IPv4 addresses, in resolver order.
async fn addresses() -> Vec<SocketAddr> {
    let url = Url::parse(&base()).unwrap();
    let host = url.host_str().unwrap().to_owned();
    let port = url.port_or_known_default().unwrap();
    tokio::net::lookup_host((host, port))
        .await
        .unwrap()
        .filter(SocketAddr::is_ipv4)
        .collect()
}

fn now() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// Status, `Retry-After` and the start of the body of a non-2xx answer.
async fn status_of(resp: reqwest::Response) -> String {
    let status = resp.status();
    if status.is_success() {
        return status.as_u16().to_string();
    }
    let retry = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(|v| format!(" Retry-After={v}"))
        .unwrap_or_default();
    let body = resp.text().await.unwrap_or_default();
    let body: String = body.trim().chars().take(160).collect();
    format!("{}{retry} {body}", status.as_u16())
}

/// Opens `GET /{topic}/json` and forwards each message event; returns
/// once ntfy has answered the subscription.
async fn subscribe(c: &Client, base: &str, topic: &str) -> mpsc::UnboundedReceiver<Value> {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut resp = c
        .get(format!("{base}/{topic}/json"))
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .unwrap();
    tokio::spawn(async move {
        let mut buf = Vec::new();
        while let Ok(Some(chunk)) = resp.chunk().await {
            buf.extend_from_slice(&chunk);
            while let Some(end) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=end).collect();
                if let Ok(m) = serde_json::from_slice::<Value>(&line)
                    && m["event"] == "message"
                    && tx.send(m).is_err()
                {
                    return;
                }
            }
        }
    });
    rx
}

async fn run(addrs: &[SocketAddr], vapid: &Vapid, v: &Variant) -> Outcome {
    let base = base();
    let c = &client(addrs.first().copied());
    let publisher = if v.other_address {
        &client(addrs.get(1).copied())
    } else {
        c
    };
    let topic = random_topic();
    let mut stream = if v.subscribe_first {
        Some(subscribe(c, &base, &topic).await)
    } else {
        None
    };
    // ntfy.sh is a cluster; the subscriber's registration as the topic's
    // rate visitor takes a moment to reach the other nodes.
    tokio::time::sleep(settle()).await;
    let ua = SecretKey::generate();
    let mut auth = [0u8; ece::AUTH_LEN];
    getrandom::fill(&mut auth).unwrap();
    let plaintext = vec![b'x'; ece::MAX_PLAINTEXT];
    let body = ece::encrypt(&ua.public_key().to_sec1_bytes(), &auth, &plaintext).unwrap();
    let url = if v.up_param {
        format!("{base}/{topic}?up=1")
    } else {
        format!("{base}/{topic}")
    };
    let url = Url::parse(&url).unwrap();
    let mut statuses = Vec::new();
    for _ in 0..v.messages {
        let mut request = publisher
            .post(url.clone())
            .header("ttl", TTL_SECS.to_string())
            .header("urgency", "normal")
            .header(reqwest::header::CONTENT_ENCODING, "aes128gcm")
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(body.clone());
        if v.authorization {
            request = request.header(
                reqwest::header::AUTHORIZATION,
                vapid.authorization(&url, now()),
            );
        }
        if v.topic {
            request = request.header("topic", TOPIC_HEADER);
        }
        statuses.push(status_of(request.send().await.unwrap()).await);
    }
    let mut messages = Vec::new();
    if let Some(stream) = stream.as_mut() {
        while let Ok(Some(m)) = tokio::time::timeout(Duration::from_secs(5), stream.recv()).await {
            messages.push(m);
        }
    }
    // What a subscriber that connects later gets from the cache.
    let cached = c
        .get(format!("{base}/{topic}/json?poll=1"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|m| m["event"] == "message")
        .count();
    let mut out = Outcome {
        statuses,
        delivered: format!("{} live / {cached} cached", messages.len()),
        encoding: "-".into(),
        attachment: false,
        size: "-".into(),
        decrypted: "-".into(),
    };
    let Some(last) = messages.last() else {
        return out;
    };
    out.encoding = last["encoding"].as_str().unwrap_or("(none)").to_owned();
    let received = if let Some(attachment) = last.get("attachment") {
        out.attachment = true;
        let url = attachment["url"].as_str().unwrap_or_default();
        c.get(url)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .to_vec()
    } else {
        let text = last["message"].as_str().unwrap_or_default();
        if out.encoding == "base64" {
            STANDARD.decode(text).unwrap_or_default()
        } else {
            text.as_bytes().to_vec()
        }
    };
    out.size = format!("{} sent / {} received", body.len(), received.len());
    out.decrypted = match ece::decrypt(&received, &ua, &auth) {
        Ok(plain) if plain == plaintext => "yes".into(),
        Ok(_) => "differs".into(),
        Err(e) => format!("no ({e})"),
    };
    out
}

#[tokio::test]
#[ignore = "network: posts to a real ntfy server (NTFY_URL, default https://ntfy.sh)"]
async fn ntfy_passes_web_push_through() {
    let addrs = addresses().await;
    let vapid = Vapid::new(VapidKey::generate(), DEFAULT_SUBJECT.into());
    println!("ntfy probe against {} at {addrs:?}", base());
    println!("| Variant | POST status | Delivered | Encoding | Attachment | Size | Decrypts |");
    println!("|---|---|---|---|---|---|---|");
    let mut exact = None;
    for v in VARIANTS {
        let o = run(&addrs, &vapid, v).await;
        println!(
            "| {} | {} | {} | {} | {} | {} | {} |",
            v.name,
            o.statuses.join("; "),
            o.delivered,
            o.encoding,
            if o.attachment { "yes" } else { "no" },
            o.size,
            o.decrypted
        );
        if exact.is_none() {
            exact = Some(o);
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    let exact = exact.unwrap();
    if exact.statuses.iter().any(|s| s.starts_with("429")) {
        println!("rate limited: re-run the probe later");
        return;
    }
    assert_eq!(
        exact.decrypted, "yes",
        "the exact dispatch request must arrive decryptable: {:?}",
        exact.statuses
    );
}
