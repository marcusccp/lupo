//! User-installed JSON extractors scoped to explicitly configured domains.

use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::SystemTime,
};

use regex::Regex;
use reqwest::Method;
use serde::Deserialize;

use super::{
    EngineKind, RequestAuth, Result, checked_response, classify_media, cookies,
    http_client_no_redirect, image, read_text, resolve, send_scoped, web_url,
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
    /// The manifest's headers and cookies, sent only to its domains
    pub auth: RequestAuth,
}

pub fn connectors_dir() -> Option<PathBuf> {
    Some(crate::settings::app_dir()?.join("connectors"))
}

type FileStamp = (OsString, u64, Option<SystemTime>);
type ConnectorCache = HashMap<PathBuf, (Vec<FileStamp>, Arc<Vec<ConnectorManifest>>)>;
type FastConnectorCache = HashMap<PathBuf, (Option<SystemTime>, Arc<Vec<ConnectorManifest>>)>;

static CONNECTORS_CACHE: Mutex<Option<ConnectorCache>> = Mutex::new(None);
static FAST_CONNECTORS_CACHE: Mutex<Option<FastConnectorCache>> = Mutex::new(None);
static EMPTY_CONNECTORS: LazyLock<Arc<Vec<ConnectorManifest>>> = LazyLock::new(|| Arc::new(Vec::new()));

pub fn invalidate_cache() {
    if let Ok(mut guard) = CONNECTORS_CACHE.lock()
        && let Some(cache) = guard.as_mut()
    {
        cache.clear();
    }
    if let Ok(mut guard) = FAST_CONNECTORS_CACHE.lock()
        && let Some(cache) = guard.as_mut()
    {
        cache.clear();
    }
}

/// Fast path for `classify_url`: validates directory `mtime` with a single `stat` and avoids
/// per-entry `read_dir` / `metadata` syscalls on warm lookups; `refresh_sites` calls `invalidate_cache`.
pub(super) fn load_connectors_cached_dir(dir: &Path) -> Arc<Vec<ConnectorManifest>> {
    let Ok(meta) = fs::metadata(dir) else {
        if let Ok(mut guard) = FAST_CONNECTORS_CACHE.lock()
            && let Some(cache) = guard.as_mut()
        {
            cache.remove(dir);
        }
        return Arc::clone(&EMPTY_CONNECTORS);
    };
    let dir_mtime = meta.modified().ok();
    if let Ok(guard) = FAST_CONNECTORS_CACHE.lock()
        && let Some(cache) = guard.as_ref()
        && let Some((cached_mtime, manifests)) = cache.get(dir)
        && *cached_mtime == dir_mtime
    {
        return Arc::clone(manifests);
    }
    let arc = load_connectors_arc(dir);
    if let Ok(mut guard) = FAST_CONNECTORS_CACHE.lock() {
        guard
            .get_or_insert_with(HashMap::new)
            .insert(dir.to_path_buf(), (dir_mtime, Arc::clone(&arc)));
    }
    arc
}

pub fn load_connectors_arc(dir: &Path) -> Arc<Vec<ConnectorManifest>> {
    let Ok(entries) = fs::read_dir(dir) else {
        if let Ok(mut guard) = CONNECTORS_CACHE.lock()
            && let Some(cache) = guard.as_mut()
        {
            cache.remove(dir);
        }
        return Arc::clone(&EMPTY_CONNECTORS);
    };
    let mut files: Vec<(OsString, u64, Option<SystemTime>, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((entry.file_name(), meta.len(), meta.modified().ok(), path))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));

    if let Ok(guard) = CONNECTORS_CACHE.lock()
        && let Some(cache) = guard.as_ref()
        && let Some((cached_fp, manifests)) = cache.get(dir)
        && cached_fp.len() == files.len()
        && cached_fp
            .iter()
            .zip(&files)
            .all(|((n1, l1, m1), (n2, l2, m2, _))| n1 == n2 && l1 == l2 && m1 == m2)
    {
        return Arc::clone(manifests);
    }

    let manifests: Vec<ConnectorManifest> = files
        .iter()
        .filter_map(|(_, _, _, path)| {
            serde_json::from_slice::<ConnectorManifest>(&fs::read(path).ok()?).ok()
        })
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
        .collect();
    let fp: Vec<FileStamp> = files
        .into_iter()
        .map(|(name, len, mtime, _)| (name, len, mtime))
        .collect();
    let arc = Arc::new(manifests);
    if let Ok(mut guard) = CONNECTORS_CACHE.lock() {
        guard
            .get_or_insert_with(HashMap::new)
            .insert(dir.to_path_buf(), (fp, Arc::clone(&arc)));
    }
    arc
}

pub fn load_connectors(dir: &Path) -> Vec<ConnectorManifest> {
    load_connectors_arc(dir).as_ref().clone()
}

/// Whether `host` is one of `domains` or below one. ".example.com" means the same as "example.com".
pub(crate) fn host_allowed_str(host: &str, domains: &[impl AsRef<str>]) -> bool {
    let host = host.trim_end_matches('.');
    domains.iter().any(|domain| {
        let domain = domain.as_ref().trim().trim_matches('.');
        if domain.is_empty() {
            return false;
        }
        if host.len() == domain.len() {
            host.eq_ignore_ascii_case(domain)
        } else if host.len() > domain.len() {
            let split = host.len() - domain.len();
            host.is_char_boundary(split)
                && host.as_bytes()[split - 1] == b'.'
                && host[split..].eq_ignore_ascii_case(domain)
        } else {
            false
        }
    })
}

pub fn host_allowed(url: &str, domains: &[String]) -> bool {
    web_url(url).is_ok_and(|url| host_allowed_url(&url, domains))
}

pub(super) fn host_allowed_url(url: &url::Url, domains: &[String]) -> bool {
    url.host_str().is_some_and(|host| host_allowed_str(host, domains))
}

/// A single star cannot consume a slash. Two stars can span multiple path segments.
pub fn pattern_matches(pattern: &str, url: &str) -> bool {
    let p = pattern.as_bytes();
    let u = url.as_bytes();
    let (mut pi, mut ui) = (0usize, 0usize);
    let mut sstar: Option<(usize, usize)> = None;
    let mut dstar: Option<(usize, usize)> = None;

    while ui < u.len() {
        if pi < p.len() && p[pi] == b'*' {
            if pi + 1 < p.len() && p[pi + 1] == b'*' {
                pi += 2;
                dstar = Some((pi, ui));
                sstar = None;
            } else {
                pi += 1;
                sstar = Some((pi, ui));
            }
        } else if pi < p.len() && p[pi] == u[ui] {
            pi += 1;
            ui += 1;
        } else if let Some((sp, su)) = sstar
            && u[su] != b'/'
        {
            let next_u = su + 1;
            sstar = Some((sp, next_u));
            pi = sp;
            ui = next_u;
        } else if let Some((dp, du)) = dstar {
            let next_u = du + 1;
            dstar = Some((dp, next_u));
            sstar = None;
            pi = dp;
            ui = next_u;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

pub(super) fn match_parsed_url<'a>(
    connectors: &'a [ConnectorManifest],
    url: &url::Url,
) -> Option<&'a ConnectorManifest> {
    let host = url.host_str()?;
    let url_str = url.as_str();
    let mut best = None;
    for connector in connectors {
        if !host_allowed_str(host, &connector.domains) {
            continue;
        }
        for pattern in &connector.match_patterns {
            if best.is_none_or(|(_, length)| pattern.len() > length)
                && pattern_matches(pattern, url_str)
            {
                best = Some((connector, pattern.len()));
            }
        }
    }
    best.map(|(connector, _)| connector)
}

pub fn match_url<'a>(
    connectors: &'a [ConnectorManifest],
    url: &str,
) -> Option<&'a ConnectorManifest> {
    let url = web_url(url).ok()?;
    match_parsed_url(connectors, &url)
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
        (final_url, read_text(checked_response(response)?)?)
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
        None => classify_media(&media),
    };
    if final_url.scheme() == "https" && media.scheme() == "http" {
        auth = RequestAuth::default();
    }
    Ok(ConnectorExtraction {
        title,
        media_url: media.into(),
        kind,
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

    /// B-30, I-45: a host is allowed exactly when it is a listed domain or below one, however the
    /// domain is written (".example.com", "EXAMPLE.com.") and whatever port the link has.
    #[test]
    fn allowlist_matches_only_the_domain_and_below() {
        crate::check::cases(3000, |r| {
            // Domains are written in ASCII; a link's host may be an IDN or in capitals
            let domain = (*r.pick(&["example.com", "a.b.example.com", "xn--bcher-kva.de"])).to_string();
            let written = format!(
                "{}{}{}",
                r.pick(&["", "."]),
                if r.coin() { domain.to_ascii_uppercase() } else { domain.clone() },
                r.pick(&["", "."])
            );
            let host = format!(
                "{}{}{}",
                r.pick(&["", "www.", "x.y.", "evil", "evil-"]),
                r.pick(&["example.com", "EXAMPLE.com", "a.b.example.com", "bücher.de", "BÜCHER.de", "example.org", "com", "b.example.com"]),
                r.pick(&["", ".", ".evil.test"])
            );
            let url = format!("https://{host}{}/p", r.pick(&["", ":8443"]));
            let Ok(parsed) = web_url(&url) else { return };
            let h = parsed.host_str().unwrap().trim_end_matches('.');
            let expected = h == domain || h.ends_with(&format!(".{domain}"));
            assert_eq!(host_allowed(&url, std::slice::from_ref(&written)), expected, "{url} vs {written}");
        });
        assert!(host_allowed("https://www.example.com/", &[".example.com".into()]));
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
        assert!(!result.auth.sends_to(&web_url(&result.media_url).unwrap()));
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
        assert_eq!(result.auth.headers["Referer"], "https://example.com/");
        assert!(result.auth.sends_to(&web_url(&result.media_url).unwrap()));
        assert!(
            extract_with_connector(&connectors[0], "https://other.test/file.mp4", "auto").is_err()
        );
    }

    fn regex_pattern_matches(pattern: &str, url: &str) -> bool {
        let mut regex = String::from(r"\A");
        let mut rest = pattern;
        while let Some((literal, tail)) = rest.split_once('*') {
            regex.push_str(&regex::escape(literal));
            if let Some(tail) = tail.strip_prefix('*') {
                regex.push_str("(?s:.*)");
                rest = tail;
            } else {
                regex.push_str("[^/]*");
                rest = tail;
            }
        }
        regex.push_str(&regex::escape(rest));
        regex.push_str(r"\z");
        Regex::new(&regex).is_ok_and(|re| re.is_match(url))
    }

    #[test]
    fn glob_matcher_matches_regex_semantics_across_random_cases() {
        let alphabet = *b"ab/.*?\n";
        crate::check::cases(3_000, |r| {
            let plen = r.below(18);
            let ulen = r.below(24);
            let pat: String = (0..plen)
                .map(|_| alphabet[r.below(alphabet.len())] as char)
                .collect();
            let url: String = (0..ulen)
                .map(|_| alphabet[r.below(alphabet.len() - 1)] as char)
                .collect();
            assert_eq!(
                pattern_matches(&pat, &url),
                regex_pattern_matches(&pat, &url),
                "pat={pat:?} url={url:?}"
            );
        });
    }

    #[test]
    fn load_connectors_cache_reflects_disk_add_edit_remove() {
        let dir = super::super::tests::TestDir::new();
        assert!(load_connectors(&dir.0).is_empty());

        let file = dir.0.join("site.json");
        fs::write(&file, r#"{"id":"one","name":"One","domains":["example.com"],"match":["https://example.com/**"]}"#).unwrap();
        let loaded = load_connectors(&dir.0);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "one");

        // Edit in place (different length and/or mtime)
        fs::write(&file, r#"{"id":"two-updated","name":"Two","domains":["example.com"],"match":["https://example.com/**"]}"#).unwrap();
        let loaded = load_connectors(&dir.0);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "two-updated");

        fs::remove_file(&file).unwrap();
        assert!(load_connectors(&dir.0).is_empty());
    }
}
