//! Android App Links: `/.well-known/assetlinks.json` names the Android apps
//! that may open this origin's links. It holds the signing-key fingerprint of
//! a build, so each deployment sets its own (`--android-app-link`).

use std::fmt;
use std::str::FromStr;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response as HttpResponse};
use serde_json::json;

use crate::http::AppState;

/// Comma-separated `--android-app-link` values.
pub const ENV: &str = "TAGMAIL_ANDROID_APP_LINKS";
pub const PATH: &str = "/.well-known/assetlinks.json";
const CACHE_CONTROL: &str = "max-age=3600";
const RELATION: &str = "delegate_permission/common.handle_all_urls";
const FINGERPRINT_BYTES: usize = 32;

/// An Android app allowed to open this origin's links: its package name
/// and the SHA-256 fingerprint of its signing certificate, as uppercase
/// colon-separated hex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppLink {
    pub package: String,
    pub fingerprint: String,
}

/// Android's package name grammar: two or more dot-separated segments, each
/// a letter followed by letters, digits or underscores.
fn valid_package(name: &str) -> bool {
    let segments: Vec<&str> = name.split('.').collect();
    segments.len() >= 2
        && segments.iter().all(|s| {
            let mut chars = s.chars();
            chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// 32 colon-separated hex bytes in either case, as uppercase.
fn canonical_fingerprint(value: &str) -> Option<String> {
    let bytes: Vec<&str> = value.split(':').collect();
    let valid = bytes.len() == FINGERPRINT_BYTES
        && bytes
            .iter()
            .all(|b| b.len() == 2 && b.chars().all(|c| c.is_ascii_hexdigit()));
    valid.then(|| value.to_ascii_uppercase())
}

impl FromStr for AppLink {
    type Err = String;

    /// `<package>:<fingerprint>`, e.g. `org.example.app:AB:CD:…`.
    fn from_str(value: &str) -> Result<AppLink, String> {
        let value = value.trim();
        let (package, fingerprint) = value
            .split_once(':')
            .ok_or_else(|| format!("'{value}': expected <package>:<SHA-256 fingerprint>"))?;
        if !valid_package(package) {
            return Err(format!("'{package}' is not an Android package name"));
        }
        let fingerprint = canonical_fingerprint(fingerprint).ok_or_else(|| {
            format!(
                "the fingerprint of {package} must be {FINGERPRINT_BYTES} colon-separated hex bytes"
            )
        })?;
        Ok(AppLink {
            package: package.to_owned(),
            fingerprint,
        })
    }
}

impl fmt::Display for AppLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.package, self.fingerprint)
    }
}

/// The `assetlinks.json` document: one statement per package, listing its
/// fingerprints in the given order. `None` without links.
pub fn document(links: &[AppLink]) -> Option<String> {
    if links.is_empty() {
        return None;
    }
    let mut packages: Vec<(&str, Vec<&str>)> = Vec::new();
    for link in links {
        match packages.iter_mut().find(|(p, _)| *p == link.package) {
            Some((_, prints)) if prints.contains(&link.fingerprint.as_str()) => {}
            Some((_, prints)) => prints.push(&link.fingerprint),
            None => packages.push((&link.package, vec![&link.fingerprint])),
        }
    }
    let statements: Vec<_> = packages
        .into_iter()
        .map(|(package, prints)| {
            json!({
                "relation": [RELATION],
                "target": {
                    "namespace": "android_app",
                    "package_name": package,
                    "sha256_cert_fingerprints": prints,
                },
            })
        })
        .collect();
    Some(serde_json::Value::from(statements).to_string())
}

/// `GET`/`HEAD` of [`PATH`]; outside `/api`, so it needs no session.
pub async fn serve(State(state): State<AppState>) -> HttpResponse {
    let Some(document) = state.asset_links else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut resp = HttpResponse::new(Body::from(document.to_string()));
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL),
    );
    resp
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const PRINT: &str = "14:6d:e9:83:c5:73:06:50:d8:ee:b9:95:2f:34:fc:64:16:a0:83:42:e6:1d:be:a8:8a:04:96:b2:3f:cf:44:e5";

    #[test]
    fn links_parse_and_canonicalise_to_uppercase() {
        let link: AppLink = format!(" io.github.micheljung.tagmail:{PRINT} ")
            .parse()
            .unwrap();
        assert_eq!(link.package, "io.github.micheljung.tagmail");
        assert_eq!(link.fingerprint, PRINT.to_ascii_uppercase());
        assert_eq!(
            link.to_string(),
            format!(
                "io.github.micheljung.tagmail:{}",
                PRINT.to_ascii_uppercase()
            )
        );
        let upper: AppLink = format!("a.b_1:{}", PRINT.to_ascii_uppercase())
            .parse()
            .unwrap();
        assert_eq!(upper.fingerprint, link.fingerprint);
    }

    #[test]
    fn bad_package_names_are_refused() {
        for package in [
            "tagmail",
            "io..tagmail",
            "1io.tagmail",
            "io.1tagmail",
            "io.tag-mail",
            ".io.tagmail",
            "io.tagmail.",
            "",
        ] {
            assert!(
                format!("{package}:{PRINT}").parse::<AppLink>().is_err(),
                "{package}"
            );
        }
    }

    #[test]
    fn bad_fingerprints_are_refused() {
        let short = &PRINT[..PRINT.len() - 3];
        let long = format!("{PRINT}:00");
        let not_hex = PRINT.replacen("14", "1g", 1);
        let one_digit = PRINT.replacen("14", "4", 1);
        let dashes = PRINT.replace(':', "-");
        let no_colons = PRINT.replace(':', "");
        for print in [short, &long, &not_hex, &one_digit, &dashes, &no_colons, ""] {
            assert!(
                format!("io.tagmail.app:{print}")
                    .parse::<AppLink>()
                    .is_err(),
                "{print}"
            );
        }
        assert!("io.tagmail.app".parse::<AppLink>().is_err());
    }

    #[test]
    fn the_document_has_one_statement_per_package() {
        assert_eq!(document(&[]), None);
        let other = PRINT.replacen("14", "15", 1).to_ascii_uppercase();
        let links: Vec<AppLink> = [
            format!("io.tagmail.app:{PRINT}"),
            format!("org.example.b:{PRINT}"),
            format!("io.tagmail.app:{other}"),
            format!("io.tagmail.app:{}", PRINT.to_ascii_uppercase()),
        ]
        .iter()
        .map(|l| l.parse().unwrap())
        .collect();
        let doc: Value = serde_json::from_str(&document(&links).unwrap()).unwrap();
        let upper = PRINT.to_ascii_uppercase();
        assert_eq!(
            doc,
            json!([
                {"relation": ["delegate_permission/common.handle_all_urls"],
                 "target": {"namespace": "android_app", "package_name": "io.tagmail.app",
                            "sha256_cert_fingerprints": [upper, other]}},
                {"relation": ["delegate_permission/common.handle_all_urls"],
                 "target": {"namespace": "android_app", "package_name": "org.example.b",
                            "sha256_cert_fingerprints": [upper]}},
            ])
        );
    }
}
