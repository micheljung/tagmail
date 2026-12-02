//! Validation shared by the CalDAV and CardDAV settings routes.

use crate::api::{Checked, invalid, valid_host};

pub(crate) const MAX_URL_LEN: usize = 2048;
pub(crate) const MAX_HREF_LEN: usize = 2048;
const HTTPS: &str = "https://";
const HTTP: &str = "http://";

pub(crate) fn printable(text: &str) -> bool {
    !text.is_empty() && !text.chars().any(char::is_control)
}

/// An absolute http(s) URL with a valid host; `http` only when allowed.
pub(crate) fn check_url(url: String, allow_insecure: bool) -> Checked<String> {
    let url = url.trim().to_owned();
    let rest = match (url.strip_prefix(HTTPS), url.strip_prefix(HTTP)) {
        (Some(rest), _) => rest,
        (None, Some(rest)) if allow_insecure => rest,
        (None, Some(_)) => {
            return Err(invalid("url", "an http URL needs allowInsecure; use https"));
        }
        _ => return Err(invalid("url", "not an http(s) URL")),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => authority,
    };
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if url.len() > MAX_URL_LEN || !printable(&url) || authority.contains('@') || !valid_host(host) {
        return Err(invalid("url", "not a valid CalDAV or CardDAV URL"));
    }
    Ok(url)
}

/// A host as discovery names it: a name (IDN allowed; the engine
/// compares IDNA spellings), an IPv4 or a bracketed IPv6 address.
pub(crate) fn confirmable_host(host: &str) -> bool {
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    valid_host(bare)
        || (!bare.is_ascii()
            && bare.len() <= MAX_URL_LEN
            && bare.trim_end_matches('.').split('.').all(|label| {
                !label.is_empty() && label.chars().all(|c| c.is_alphanumeric() || c == '-')
            }))
}

pub(crate) fn check_text(
    field: &str,
    value: Option<String>,
    max: usize,
) -> Checked<Option<String>> {
    let value = value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    match value {
        Some(v) if v.len() > max || !printable(&v) => Err(invalid(
            field,
            format!("at most {max} bytes without control characters"),
        )),
        v => Ok(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmable_hosts_include_ipv6_and_idn() {
        assert!(confirmable_host("dav.other.example"));
        assert!(confirmable_host("[::1]"));
        assert!(confirmable_host("dav.b\u{fc}cher.example"));
        assert!(!confirmable_host("bad host"));
        assert!(!confirmable_host("dav/evil"));
    }

    #[test]
    fn urls_must_be_https_unless_insecure_is_allowed() {
        assert!(check_url("https://dav.example.com/rpc/".into(), false).is_ok());
        assert!(check_url("https://[::1]:8443/".into(), false).is_ok());
        assert!(check_url("http://dav.example.com/".into(), false).is_err());
        assert!(check_url("http://127.0.0.1:10232/".into(), true).is_ok());
        for bad in [
            "ftp://dav.example.com/",
            "https://user@dav.example.com/",
            "https://user:secret@dav.example.com/",
            "https://dav.example.com\\@evil.example/",
            "https:///path",
            "https://bad host/",
            "dav.example.com",
        ] {
            assert!(check_url(bad.into(), true).is_err(), "{bad}");
        }
    }
}
