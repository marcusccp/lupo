//! User-installed JSON extractors scoped to explicitly configured domains.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use regex::{Regex, escape};
use reqwest::Method;
use serde::Deserialize;

use super::{
    EngineKind, RequestAuth, Result, checked_response, classify_media, cookies,
    http_client_no_redirect, image, resolve, send_scoped, web_url,
};

#[derive(Clone, Deserialize)]
pub struct ConnectorManifest {
    pub id: String,
    pub name: String,
    pub domains: Vec<String>,
    #[serde(rename = "match", default)]
    pub match_patterns: Vec<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    pub media_regex: Option<String>,
    pub title_regex: Option<String>,
    pub kind: Option<String>,
    pub login_url: Option<String>,
}

#[derive(Clone)]
pub struct ConnectorExtraction {
    pub title: String,
    pub media_url: String,
    pub kind: EngineKind,
    /// Headers scoped to the manifest's domains. A third-party media URL receives none.
    #[allow(dead_code)] // Retained for existing callers
    pub headers: HashMap<String, String>,
    pub auth: RequestAuth,
}

pub fn connectors_dir() -> Option<PathBuf> {
    Some(crate::settings::app_dir()?.join("connectors"))
}

pub fn load_connectors(dir: &Path) -> Vec<ConnectorManifest> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json") && path.is_file())
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| serde_json::from_slice::<ConnectorManifest>(&fs::read(path).ok()?).ok())
        .filter(|manifest| {
            !manifest.id.trim().is_empty()
                && !manifest.name.trim().is_empty()
                && !manifest.domains.is_empty()
                && manifest
                    .media_regex
                    .iter()
                    .chain(&manifest.title_regex)
                    .all(|pattern| Regex::new(pattern).is_ok())
        })
        .collect()
}

pub fn host_allowed(url: &str, domains: &[String]) -> bool {
    let Ok(url) = web_url(url) else { return false };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    domains.iter().any(|domain| {
        let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
        !domain.is_empty()
            && (host == domain
                || host
                    .strip_suffix(&domain)
                    .is_some_and(|prefix| prefix.ends_with('.')))
    })
}

/// A single star cannot consume a slash. Two stars can span multiple path segments.
pub fn pattern_matches(pattern: &str, url: &str) -> bool {
    let mut regex = String::from(r"\A");
    let mut rest = pattern;
    while let Some((literal, tail)) = rest.split_once('*') {
        regex.push_str(&escape(literal));
        if let Some(tail) = tail.strip_prefix('*') {
            regex.push_str("(?s:.*)");
            rest = tail;
        } else {
            regex.push_str("[^/]*");
            rest = tail;
        }
    }
    regex.push_str(&escape(rest));
    regex.push_str(r"\z");
    Regex::new(&regex).is_ok_and(|pattern| pattern.is_match(url))
}

pub fn match_url<'a>(
    connectors: &'a [ConnectorManifest],
    url: &str,
) -> Option<&'a ConnectorManifest> {
    let url = web_url(url).ok()?;
    let mut best = None;
    for connector in connectors {
        if !host_allowed(url.as_str(), &connector.domains) {
            continue;
        }
        for pattern in &connector.match_patterns {
            if best.is_none_or(|(_, length)| pattern.len() > length)
                && pattern_matches(pattern, url.as_str())
            {
                best = Some((connector, pattern.len()));
            }
        }
    }
    best.map(|(connector, _)| connector)
}

#[allow(dead_code)] // Stage 2 connector sign-in
pub fn auth_for_connector(connector: &ConnectorManifest, cookies_from: &str) -> RequestAuth {
    let domain_url = connector
        .domains
        .first()
        .map(|domain| format!("https://{}/", domain.trim()));
    let target = connector
        .login_url
        .as_deref()
        .filter(|url| host_allowed(url, &connector.domains))
        .or(domain_url.as_deref())
        .unwrap_or_default();
    auth_for_url(connector, cookies_from, target)
}

fn auth_for_url(connector: &ConnectorManifest, cookies_from: &str, target: &str) -> RequestAuth {
    let mut auth = RequestAuth::for_domains(
        connector.domains.clone(),
        connector.headers.clone(),
        cookies::load_browser_cookies(cookies_from, target),
    );
    auth.merge(RequestAuth::for_domains(
        connector.domains.clone(),
        HashMap::new(),
        cookies::load_site_cookies(&connector.id),
    ));
    cookies::retain_scoped(&mut auth.cookies, &auth.allowed_domains);
    auth
}

#[cfg(test)]
pub fn extract_with_connector(
    connector: &ConnectorManifest,
    url: &str,
    ip_version: &str,
) -> std::result::Result<ConnectorExtraction, String> {
    extract_with_connector_auth(connector, url, ip_version, "none")
}

pub fn extract_with_connector_auth(
    connector: &ConnectorManifest,
    url: &str,
    ip_version: &str,
    cookies_from: &str,
) -> std::result::Result<ConnectorExtraction, String> {
    extract(connector, url, ip_version, cookies_from).map_err(|e| e.to_string())
}

fn extract(
    connector: &ConnectorManifest,
    url: &str,
    ip_version: &str,
    cookies_from: &str,
) -> Result<ConnectorExtraction> {
    let url = web_url(url)?;
    if !host_allowed(url.as_str(), &connector.domains) {
        return Err("URL is outside the connector's domains".into());
    }
    let mut auth = auth_for_url(connector, cookies_from, url.as_str());
    auth.validated_headers()?;

    let (final_url, html) = if connector.media_regex.is_some() || connector.title_regex.is_some() {
        let client = http_client_no_redirect(30, ip_version)?;
        let (response, final_url) = send_scoped(
            &client,
            Method::GET,
            &url,
            &auth,
            None,
            Some(&connector.domains),
        )?;
        let html = checked_response(response)?
            .text()
            .map_err(reqwest::Error::without_url)?;
        (final_url, html)
    } else {
        (url, String::new())
    };
    let media = match &connector.media_regex {
        Some(regex) => {
            let found =
                capture(regex, &html, "url")?.ok_or("connector did not find a media URL")?;
            resolve(
                &final_url,
                &image::decode_entities(found).replace(r"\/", "/"),
            )?
        }
        None => final_url.clone(),
    };
    let title = match &connector.title_regex {
        Some(regex) => capture(regex, &html, "title")?.map(image::decode_entities),
        None => None,
    }
    .filter(|title| !title.trim().is_empty())
    .unwrap_or_else(|| connector.name.clone());
    let kind = match connector.kind.as_deref() {
        Some("direct") => EngineKind::Direct,
        Some("hls") => EngineKind::Hls,
        Some("image") => EngineKind::Image,
        Some("yt-dlp" | "ytdlp") => EngineKind::YtDlp,
        Some(_) => return Err("unknown connector media kind".into()),
        None => classify_media(&media, false),
    };
    if final_url.scheme() == "https" && media.scheme() == "http" {
        auth = RequestAuth::default();
    }
    let headers = if host_allowed(media.as_str(), &auth.allowed_domains) {
        connector.headers.clone()
    } else {
        HashMap::new()
    };
    Ok(ConnectorExtraction {
        title,
        media_url: media.into(),
        kind,
        headers,
        auth,
    })
}

pub fn is_auth_error(msg: &str) -> bool {
    use std::sync::LazyLock;
    static AUTH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:401|403|unauthorized|forbidden|login|sign[- ]in|auth(?:entication|orization)?)\b").unwrap()
    });
    AUTH.is_match(msg)
}

fn capture<'a>(pattern: &str, body: &'a str, name: &str) -> Result<Option<&'a str>> {
    let regex = Regex::new(pattern)?;
    Ok(regex
        .captures(body)
        .and_then(|c| c.name(name).or_else(|| c.get(1)).or_else(|| c.get(0)))
        .map(|m| m.as_str().trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(id: &str, pattern: &str) -> ConnectorManifest {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "domains": ["example.com"], "match": [pattern],
        }))
        .unwrap()
    }

    #[test]
    fn checks_host_boundaries() {
        let allowed = vec!["Example.com".into()];
        assert!(host_allowed("https://EXAMPLE.COM:8080/x", &allowed));
        assert!(host_allowed("https://a.b.example.com./x", &allowed));
        for url in [
            "https://example.com.evil.test/x",
            "https://notexample.com/x",
            "https://example.com@evil.test/path",
            "http://evil.test/?next=example.com",
            "file://example.com/path",
        ] {
            assert!(!host_allowed(url, &allowed), "{url}");
        }
        crate::check::cases(200, |r| {
            let label = format!("sub{}", r.below(10_000));
            assert!(host_allowed(
                &format!("https://{label}.example.com"),
                &allowed
            ));
            assert!(!host_allowed(
                &format!("https://{label}example.com"),
                &allowed
            ));
        });
    }

    #[test]
    fn distinguishes_single_and_double_globs_and_prefers_longest() {
        assert!(pattern_matches(
            "https://example.com/*",
            "https://example.com/watch"
        ));
        assert!(!pattern_matches(
            "https://example.com/*",
            "https://example.com/a/b"
        ));
        assert!(pattern_matches(
            "https://example.com/**",
            "https://example.com/a/b"
        ));
        assert!(pattern_matches("/watch?v=*", "/watch?v=123"));
        assert!(!pattern_matches("/watch?v=*", "/watchXv=123"));
        assert!(pattern_matches("/v/**.mp4", "/v/a/b.mp4"));
        let connectors = [
            manifest("general", "https://example.com/**"),
            manifest("specific", "https://example.com/a/**"),
            manifest("evil", "https://example.com.evil.test/**"),
        ];
        assert_eq!(
            match_url(&connectors, "https://example.com/a/b")
                .unwrap()
                .id,
            "specific"
        );
        assert!(match_url(&connectors, "https://example.com.evil.test/a").is_none());
    }

    #[test]
    fn extracts_with_scoped_headers_and_refuses_external_redirects() {
        use super::super::tests::{TestServer, reply};

        let server = TestServer::new(|socket, request| {
            assert!(request.contains("x-test-token: for-configured-host-only"));
            if request.starts_with("GET /redirect ") {
                let port = socket.local_addr().unwrap().port();
                reply(
                    socket,
                    "302 Found",
                    &format!("Location: http://localhost:{port}/forbidden\r\n"),
                    b"",
                );
            } else {
                assert!(request.starts_with("GET /page "));
                reply(
                    socket,
                    "200 OK",
                    "",
                    br#"<h1>A &amp; B</h1><video src="/file.mp4?x=1&amp;y=2">"#,
                );
            }
        });
        let connector: ConnectorManifest = serde_json::from_value(serde_json::json!({
            "id": "local", "name": "Local", "domains": ["127.0.0.1"],
            "headers": { "X-Test-Token": "for-configured-host-only" },
            "media_regex": "src=\"(?P<url>[^\"]+)\"",
            "title_regex": "<h1>([^<]+)</h1>",
        }))
        .unwrap();
        let extracted = extract_with_connector(&connector, &server.url("/page"), "ipv4").unwrap();
        assert_eq!(extracted.kind, EngineKind::Direct);
        assert_eq!(extracted.title, "A & B");
        assert_eq!(extracted.media_url, server.url("/file.mp4?x=1&y=2"));
        assert!(extract_with_connector(&connector, &server.url("/redirect"), "ipv4").is_err());
    }

    #[test]
    fn retains_auth_scope_for_third_party_media_and_recognizes_login_failures() {
        use super::super::tests::{TestServer, reply};

        let server = TestServer::new(|socket, request| {
            assert!(request.contains("authorization: Bearer demo"));
            reply(
                socket,
                "200 OK",
                "",
                b"<video src=\"https://cdn.example.com/v.mp4\">",
            );
        });
        let connector: ConnectorManifest = serde_json::from_value(serde_json::json!({
            "id": "capture", "name": "Capture", "domains": ["127.0.0.1"],
            "headers": {"Authorization": "Bearer demo"},
            "media_regex": "src=\"([^\"]+)\"",
        }))
        .unwrap();
        let result =
            extract_with_connector_auth(&connector, &server.url("/"), "ipv4", "none").unwrap();
        assert_eq!(result.media_url, "https://cdn.example.com/v.mp4");
        assert!(result.headers.is_empty());
        assert_eq!(result.auth.allowed_domains, ["127.0.0.1"]);
        for error in [
            "HTTP 401",
            "HTTP 403",
            "Unauthorized",
            "forbidden",
            "Login required",
            "sign-in",
            "sign in",
            "auth failed",
        ] {
            assert!(is_auth_error(error), "{error}");
        }
        for error in ["asset 1403", "author page", "logins", "unsigned"] {
            assert!(!is_auth_error(error), "{error}");
        }
    }

    #[test]
    fn loads_manifests_and_supports_pass_through() {
        let dir = super::super::tests::TestDir::new();
        fs::write(dir.0.join("a.json"), r#"{"id":"file","name":"File","domains":["example.com"],"match":["https://example.com/**"],"headers":{"Referer":"https://example.com/"}}"#).unwrap();
        fs::write(dir.0.join("b.json"), "invalid JSON").unwrap();
        let connectors = load_connectors(&dir.0);
        assert_eq!(connectors.len(), 1);
        let result =
            extract_with_connector(&connectors[0], "https://example.com/file.mp4", "auto").unwrap();
        assert_eq!(result.kind, EngineKind::Direct);
        assert_eq!(result.title, "File");
        assert_eq!(result.headers["Referer"], "https://example.com/");
        assert!(
            extract_with_connector(&connectors[0], "https://other.test/file.mp4", "auto").is_err()
        );
    }
}
