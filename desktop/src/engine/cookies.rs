//! Cookie persistence and URL-scoped request headers.

use std::{
    collections::HashMap,
    fs, io,
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use sha2::{Digest, Sha256};
use url::Url;

use super::{Scratch, connector::host_allowed, run_capped, web_url};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub expires: Option<i64>,
    /// Sent to `domain` itself only, not to its subdomains. Files saved before this existed
    /// read as false, which is how they were used.
    #[serde(default)]
    pub host_only: bool,
}

pub fn cookies_dir() -> Option<PathBuf> {
    Some(crate::settings::app_dir()?.join("cookies"))
}

/// A cookie file name for a site id or host. Names already safe ("instagram", "a.bc.com") stay as
/// they are; anything else gets a hash of the original, so two ids never share a file.
pub fn safe_site_id(id: &str) -> String {
    let clean: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let clean = clean.trim_matches('.');
    if !clean.is_empty() && clean == id && clean.len() <= 64 {
        return clean.into();
    }
    let hash = &hex::encode(Sha256::digest(id))[..12];
    let stem = &clean[..clean.len().min(48)];
    if stem.is_empty() { format!("site-{hash}") } else { format!("{stem}-{hash}") }
}

fn cookie_path(site_id: &str) -> io::Result<PathBuf> {
    let dir = cookies_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "cookie directory unavailable"))?;
    Ok(dir.join(format!("{}.json", safe_site_id(site_id))))
}

pub fn save_site_cookies(site_id: &str, cookies: &[StoredCookie]) -> io::Result<PathBuf> {
    let path = cookie_path(site_id)?;
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let (temp, mut file) = Scratch::create(dir)?;
    serde_json::to_writer(&mut file, cookies)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp.0, &path)?;
    Ok(path)
}

pub fn load_site_cookies(site_id: &str) -> Vec<StoredCookie> {
    cookie_path(site_id)
        .ok()
        .and_then(|path| fs::read(path).ok())
        .and_then(|body| serde_json::from_slice(&body).ok())
        .unwrap_or_default()
}

pub fn has_site_cookies(site_id: &str) -> bool {
    let now = now_unix();
    load_site_cookies(site_id)
        .iter()
        .any(|cookie| valid_at(cookie, now))
}

pub fn clear_site_cookies(site_id: &str) -> io::Result<()> {
    match fs::remove_file(cookie_path(site_id)?) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn parse_netscape_cookies(text: &str) -> Vec<StoredCookie> {
    text.lines()
        .filter_map(|line| {
            let (line, http_only) = match line.strip_prefix("#HttpOnly_") {
                Some(line) => (line, true),
                None if line.starts_with('#') || line.trim().is_empty() => return None,
                None => (line, false),
            };
            let mut fields = line.split('\t');
            let domain = fields.next()?;
            let include_subdomains = fields.next()?;
            let path = fields.next()?;
            let secure = match fields.next()? {
                "TRUE" => true,
                "FALSE" => false,
                _ => return None,
            };
            let expires = fields.next()?.parse().ok()?;
            let (name, value) = (fields.next()?, fields.next()?);
            if fields.next().is_some()
                || !matches!(include_subdomains, "TRUE" | "FALSE")
                || domain.is_empty()
                || name.is_empty()
                || !path.starts_with('/')
            {
                return None;
            }
            Some(StoredCookie {
                name: name.into(),
                value: value.into(),
                domain: domain.into(),
                path: path.into(),
                secure,
                http_only,
                expires: (expires != 0).then_some(expires),
                host_only: include_subdomains == "FALSE",
            })
        })
        .collect()
}

pub(super) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn valid_at(cookie: &StoredCookie, now: i64) -> bool {
    cookie
        .expires
        .is_none_or(|expires| expires == 0 || expires > now)
}

/// "a.com", ".a.com" and "a.com." are one domain.
fn bare_domain(domain: &str) -> String {
    domain.trim_matches('.').to_ascii_lowercase()
}

/// Keeps the cookies the allowed sites use: their own and their parent domains'. A dotless
/// domain ("com", "localhost") is a public suffix or a single machine, and is dropped.
pub(super) fn retain_scoped(cookies: &mut Vec<StoredCookie>, allowed_domains: &[String]) {
    cookies.retain(|cookie| {
        let domain = bare_domain(&cookie.domain);
        if !domain.contains('.') {
            return false;
        }
        host_allowed(&format!("https://{domain}/"), allowed_domains)
            || allowed_domains.iter().any(|allowed| {
                bare_domain(allowed.trim())
                    .strip_suffix(&domain)
                    .is_some_and(|prefix| prefix.ends_with('.'))
            })
    });
}

pub(super) fn matching_cookies<'a>(
    cookies: &'a [StoredCookie],
    url: &Url,
    allowed_domains: &[String],
    now: i64,
) -> Vec<&'a StoredCookie> {
    if !host_allowed(url.as_str(), allowed_domains) {
        return Vec::new();
    }
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    let mut matching: Vec<_> = cookies
        .iter()
        .filter(|cookie| {
            let domain = bare_domain(&cookie.domain);
            let path = if cookie.path.is_empty() {
                "/"
            } else {
                &cookie.path
            };
            !domain.is_empty()
                && (host == domain
                    || !cookie.host_only && host.strip_suffix(&domain).is_some_and(|p| p.ends_with('.')))
                && (url.path() == path
                    || url
                        .path()
                        .strip_prefix(path)
                        .is_some_and(|p| path.ends_with('/') || p.starts_with('/')))
                && (!cookie.secure || url.scheme() == "https")
                && valid_at(cookie, now)
                && !cookie.name.is_empty()
                && cookie
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^`_|~".contains(&b))
                && !cookie
                    .value
                    .bytes()
                    .any(|b| b.is_ascii_control() || b == b';')
        })
        .collect();
    matching.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.len()));
    matching
}

pub fn cookie_header_for_url(
    cookies: &[StoredCookie],
    url: &Url,
    allowed_domains: &[String],
    now_unix: i64,
) -> Option<String> {
    let matched = matching_cookies(cookies, url, allowed_domains, now_unix);
    (!matched.is_empty()).then(|| {
        matched
            .iter()
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect::<Vec<_>>()
            .join("; ")
    })
}

pub fn load_browser_cookies(browser: &str, target_url: &str) -> Vec<StoredCookie> {
    const TTL: Duration = Duration::from_secs(300);
    type Cache = HashMap<(String, String), (Instant, Vec<StoredCookie>)>;
    static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(HashMap::new()));

    let Ok(url) = web_url(target_url) else {
        return Vec::new();
    };
    if browser.is_empty() || browser == "none" {
        return Vec::new();
    }
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    let key = (browser.to_owned(), host.to_owned());
    {
        let mut cache = CACHE.lock().unwrap();
        cache.retain(|_, (at, _)| at.elapsed() < TTL);
        if let Some((_, cookies)) = cache.get(&key) {
            return cookies.clone();
        }
    }
    let cookies = export_cookies(browser, url.as_str()).unwrap_or_default();
    CACHE
        .lock()
        .unwrap()
        .insert(key, (Instant::now(), cookies.clone()));
    cookies
}

fn export_cookies(browser: &str, target_url: &str) -> Option<Vec<StoredCookie>> {
    let (temp, file) = crate::download::info_dir()
        .and_then(|dir| {
            fs::create_dir_all(&dir).ok()?;
            Scratch::create(&dir).ok()
        })
        .or_else(|| Scratch::create(&std::env::temp_dir()).ok())?;
    drop(file);
    run_capped(
        crate::tools::ytdlp()
            .args(["--cookies-from-browser", browser, "--cookies"])
            .arg(&temp.0)
            .args(["--skip-download", "--no-playlist", "--quiet", "--", target_url]),
        Duration::from_secs(15),
        1 << 20,
        None,
    )
    .ok()?;
    Some(parse_netscape_cookies(&fs::read_to_string(&temp.0).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_netscape_rows_and_ignores_comments_and_malformed_input() {
        let body = concat!(
            "# Netscape HTTP Cookie File\n\n",
            "#HttpOnly_.example.test\tTRUE\t/account\tTRUE\t12345\tsid\tabc\r\n",
            "example.test\tFALSE\t/\tFALSE\t0\tblank\t\n",
            "example.test\tFALSE\t/\tFALSE\tnope\tx\ty\n",
            "example.test\tFALSE\t/\tFALSE\t0\tx\ty\tz\n",
        );
        let cookies = parse_netscape_cookies(body);
        assert_eq!(cookies.len(), 2);
        assert_eq!(cookies[0].domain, ".example.test");
        assert_eq!(cookies[0].expires, Some(12345));
        assert!(cookies[0].http_only && cookies[0].secure);
        assert_eq!(cookies[1].expires, None);
        assert_eq!(cookies[1].value, "");
    }

    #[test]
    fn matches_domains_path_boundaries_secure_transport_and_expiry() {
        let cookies = parse_netscape_cookies(concat!(
            ".example.test\tTRUE\t/account\tTRUE\t100\tprivate\ty\n",
            "example.test\tFALSE\t/\tFALSE\t0\tsession\ty\n",
            ".example.test\tTRUE\t/\tFALSE\t-1\texpired\tn\n",
            "badexample.test\tFALSE\t/\tFALSE\t0\tother\tn\n",
            "example.test\tFALSE\t/\tFALSE\t0\tinjection\tx; other=y\n",
        ));
        let domains = ["example.test".into()];
        for (url, now, expected) in [
            (
                "https://example.test/account",
                99,
                Some("private=y; session=y"),
            ),
            // "session" is host-only (include_subdomains FALSE)
            ("https://media.example.test/account/sub", 99, Some("private=y")),
            ("https://example.test/accounting", 99, Some("session=y")),
            ("https://example.test/account/a", 100, Some("session=y")),
            ("http://example.test/account/a", 99, Some("session=y")),
            ("https://badexample.test/account", 99, None),
            ("https://example.test.el.se/account", 99, None),
        ] {
            assert_eq!(
                cookie_header_for_url(&cookies, &web_url(url).unwrap(), &domains, now).as_deref(),
                expected
            );
        }
    }

    #[test]
    fn saves_replaces_and_clears_private_cookie_files() {
        assert!(safe_site_id("../").starts_with("site-"));
        assert!(safe_site_id(&"a".repeat(80)).len() <= 64);
        assert_eq!(safe_site_id("instagram"), "instagram");
        let id = format!(
            "../cookie-test-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let cookies = parse_netscape_cookies("example.test\tFALSE\t/\tFALSE\t0\tsid\tvalue");
        let path = save_site_cookies(&id, &cookies).unwrap();
        struct Cleanup<'a>(&'a str);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = clear_site_cookies(self.0);
            }
        }
        let _cleanup = Cleanup(&id);
        assert_eq!(path.parent(), cookies_dir().as_deref());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(load_site_cookies(&id), cookies);
        assert!(has_site_cookies(&id));
        let expired = StoredCookie {
            expires: Some(1),
            ..cookies[0].clone()
        };
        assert_eq!(
            save_site_cookies(&id, std::slice::from_ref(&expired)).unwrap(),
            path
        );
        assert_eq!(load_site_cookies(&id), [expired]);
        assert!(!has_site_cookies(&id));
        clear_site_cookies(&id).unwrap();
        clear_site_cookies(&id).unwrap();
        assert!(load_site_cookies(&id).is_empty());
        assert!(!path.exists());
    }

    fn cookie(domain: &str, host_only: bool) -> StoredCookie {
        StoredCookie {
            name: "sid".into(),
            value: "1".into(),
            domain: domain.into(),
            path: "/".into(),
            secure: false,
            http_only: false,
            expires: None,
            host_only,
        }
    }

    /// I-08: a host-only cookie goes to its own host only. Files saved before the flag existed
    /// still load.
    #[test]
    fn host_only_cookies_stay_on_their_host() {
        let old: Vec<StoredCookie> = serde_json::from_str(
            r#"[{"name":"a","value":"b","domain":"x.test","path":"/","secure":false,"http_only":false,"expires":null}]"#,
        )
        .unwrap();
        assert!(!old[0].host_only);
        crate::check::cases(2000, |r| {
            let domain = *r.pick(&["a.com", ".a.com", "a.com.", "A.com"]);
            let host_only = r.coin();
            let host = *r.pick(&["a.com", "evil.a.com", "www.a.com", "a.com.evil.test", "ba.com"]);
            let url = web_url(&format!("https://{host}/")).unwrap();
            let sent = !matching_cookies(&[cookie(domain, host_only)], &url, &["a.com".into()], 0).is_empty();
            let expected = host == "a.com" || !host_only && host.ends_with(".a.com");
            assert_eq!(sent, expected, "{domain} host_only={host_only} -> {host}");
        });
        let parsed = parse_netscape_cookies("a.com\tFALSE\t/\tFALSE\t0\tx\ty\n.a.com\tTRUE\t/\tFALSE\t0\tz\tw");
        assert_eq!(parsed.iter().map(|c| c.host_only).collect::<Vec<_>>(), [true, false]);
    }

    /// I-07, I-09: a sign-in keeps its parent domain's cookies, never a public suffix's.
    #[test]
    fn scoping_keeps_parents_but_not_suffixes() {
        crate::check::cases(2000, |r| {
            let allowed = (*r.pick(&["www.example.com", "example.com", "a.b.example.com"])).to_string();
            let domain = *r.pick(&[".example.com", "example.com", "com", ".com", "com.", "www.example.com", "other.com", "", ".", "example.com."]);
            let mut kept = vec![cookie(domain, false)];
            retain_scoped(&mut kept, std::slice::from_ref(&allowed));
            let bare = domain.trim_matches('.');
            let expected = bare.contains('.')
                && (allowed == bare || allowed.ends_with(&format!(".{bare}")) || bare.ends_with(&format!(".{allowed}")));
            assert_eq!(!kept.is_empty(), expected, "{domain:?} for {allowed}");
        });
    }

    /// I-11: two different hosts or site ids never share a cookie file, and safe names stay put.
    #[test]
    fn cookie_files_are_one_per_site() {
        let mut seen = HashMap::new();
        crate::check::cases(3000, |r| {
            let id = match r.below(3) {
                0 => format!("{}.{}.com", r.pick(&["a", "ab", "a.b"]), r.pick(&["bc", "c", "b.c"])),
                1 => r.string(80),
                _ => (*r.pick(&["instagram", "my-site", "x_y"])).into(),
            };
            let file = safe_site_id(&id);
            assert!(!file.is_empty() && file.len() <= 64 && !file.starts_with('.'), "{file:?}");
            assert!(file.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)), "{file:?}");
            assert_eq!(seen.entry(file.clone()).or_insert_with(|| id.clone()), &id, "{file}");
        });
        assert_ne!(safe_site_id("a.bc.com"), safe_site_id("ab.c.com"));
        assert_eq!(safe_site_id("www.example.com"), "www.example.com");
    }
}
