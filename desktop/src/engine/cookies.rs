//! Cookie persistence and URL-scoped request headers.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use url::Url;

use super::{connector::host_allowed, web_url};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub expires: Option<i64>,
}

pub fn cookies_dir() -> Option<PathBuf> {
    Some(crate::settings::app_dir()?.join("cookies"))
}

pub fn safe_site_id(id: &str) -> String {
    let id: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(64)
        .collect();
    if id.is_empty() { "site".into() } else { id }
}

fn cookie_path(site_id: &str) -> io::Result<PathBuf> {
    let dir = cookies_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "cookie directory unavailable"))?;
    Ok(dir.join(format!("{}.json", safe_site_id(site_id))))
}

struct PrivateTemp(PathBuf);

impl PrivateTemp {
    fn create(dir: &Path) -> io::Result<(Self, File)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!(".lupo-cookies-{}-{id}.tmp", std::process::id()));
            match options.open(&path) {
                Ok(file) => {
                    let temp = Self(path);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        file.set_permissions(fs::Permissions::from_mode(0o600))?;
                    }
                    return Ok((temp, file));
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
    }
}

impl Drop for PrivateTemp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub fn save_site_cookies(site_id: &str, cookies: &[StoredCookie]) -> io::Result<PathBuf> {
    let path = cookie_path(site_id)?;
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let (temp, mut file) = PrivateTemp::create(dir)?;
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

pub(super) fn retain_scoped(cookies: &mut Vec<StoredCookie>, allowed_domains: &[String]) {
    cookies.retain(|cookie| {
        let domain = cookie
            .domain
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if domain.is_empty() {
            return false;
        }
        host_allowed(&format!("https://{domain}/"), allowed_domains)
            || allowed_domains.iter().any(|allowed| {
                allowed
                    .trim()
                    .trim_end_matches('.')
                    .to_ascii_lowercase()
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
            let domain = cookie.domain.trim_start_matches('.').to_ascii_lowercase();
            let path = if cookie.path.is_empty() {
                "/"
            } else {
                &cookie.path
            };
            !domain.is_empty()
                && (host == domain || host.strip_suffix(&domain).is_some_and(|p| p.ends_with('.')))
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
    let temp = crate::download::info_dir()
        .and_then(|dir| {
            fs::create_dir_all(&dir).ok()?;
            PrivateTemp::create(&dir).ok()
        })
        .or_else(|| PrivateTemp::create(&std::env::temp_dir()).ok())?;
    let (temp, file) = temp;
    drop(file);
    let mut child = crate::tools::ytdlp()
        .args(["--cookies-from-browser", browser, "--cookies"])
        .arg(&temp.0)
        .args([
            "--skip-download",
            "--no-playlist",
            "--quiet",
            "--",
            target_url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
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
            (
                "https://media.example.test/account/sub",
                99,
                Some("private=y; session=y"),
            ),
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
        assert_eq!(safe_site_id("../"), "site");
        assert_eq!(safe_site_id(&"a".repeat(80)).len(), 64);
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
}
