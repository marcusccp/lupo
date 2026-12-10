//! Native download engines. Each running job owns its temporary directory.

pub mod browser;
pub mod connector;
pub mod cookies;
pub mod dedup;
pub mod direct;
pub mod gallery_dl;
pub mod hls;
pub mod image;

use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use reqwest::{
    Method, StatusCode,
    blocking::{Client, ClientBuilder, RequestBuilder, Response},
    header::{self, HeaderMap, HeaderName, HeaderValue},
    redirect::Policy,
};
use sha2::{Digest, Sha256};
use url::Url;

use crate::download::{Shared, State};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    Direct,
    Hls,
    Image,
    YtDlp,
    Connector,
}

#[derive(Debug, Clone, Default)]
pub struct RequestAuth {
    pub headers: HashMap<String, String>,
    pub allowed_domains: Vec<String>,
    pub cookies: Vec<cookies::StoredCookie>,
    exact_hosts: bool,
}

impl RequestAuth {
    pub fn is_empty(&self) -> bool {
        self.headers.is_empty() && self.cookies.is_empty()
    }

    pub fn for_domains(
        allowed_domains: Vec<String>,
        headers: HashMap<String, String>,
        cookies: Vec<cookies::StoredCookie>,
    ) -> Self {
        Self {
            headers,
            allowed_domains,
            cookies,
            exact_hosts: false,
        }
    }

    fn only_listed_hosts(mut self) -> Self {
        self.exact_hosts = true;
        self
    }

    fn allows_host(&self, url: &Url) -> bool {
        if self.exact_hosts {
            url.host_str().is_some_and(|host| {
                self.allowed_domains.iter().any(|domain| {
                    host.trim_end_matches('.').eq_ignore_ascii_case(domain.trim_end_matches('.'))
                })
            })
        } else {
            connector::host_allowed_url(url, &self.allowed_domains)
        }
    }

    /// A merged auth value has one scope, so only domains allowed by both inputs can receive it.
    pub fn merge(&mut self, other: RequestAuth) {
        if other.is_empty() {
            return;
        }
        if self.is_empty() && self.allowed_domains.is_empty() {
            *self = other;
            return;
        }
        self.allowed_domains = self
            .allowed_domains
            .iter()
            .chain(&other.allowed_domains)
            .filter(|domain| {
                let url = format!("https://{}/", domain.trim());
                web_url(&url).is_ok_and(|url| self.allows_host(&url) && other.allows_host(&url))
            })
            .cloned()
            .collect();
        self.allowed_domains.sort_unstable();
        self.allowed_domains.dedup();
        self.exact_hosts |= other.exact_hosts;
        for (name, value) in other.headers {
            self.headers
                .retain(|existing, _| !existing.eq_ignore_ascii_case(&name));
            self.headers.insert(name, value);
        }
        for cookie in other.cookies {
            self.cookies.retain(|existing| {
                existing.name != cookie.name
                    || existing.path != cookie.path
                    || !existing
                        .domain
                        .trim_start_matches('.')
                        .eq_ignore_ascii_case(cookie.domain.trim_start_matches('.'))
            });
            self.cookies.push(cookie);
        }
    }

    pub fn cookie_value(&self, url: &Url, name: &str) -> Option<String> {
        if !self.allows_host(url) {
            return None;
        }
        cookies::matching_cookies(
            &self.cookies,
            url,
            &self.allowed_domains,
            cookies::now_unix(),
        )
        .into_iter()
        .find(|cookie| cookie.name == name)
        .map(|cookie| cookie.value.clone())
    }

    #[cfg(test)]
    pub fn apply_to_request(
        &self,
        req: RequestBuilder,
        url: &Url,
        origin_was_https: bool,
    ) -> Result<RequestBuilder> {
        if origin_was_https && url.scheme() == "http" || !self.sends_to(url) {
            return Ok(req);
        }
        self.attach(req, url)
    }

    fn sends_to(&self, url: &Url) -> bool {
        !self.is_empty() && self.allows_host(url)
    }

    fn attach(&self, req: RequestBuilder, url: &Url) -> Result<RequestBuilder> {
        let mut headers = self.validated_headers()?;
        if let Some(cookie) = cookies::cookie_header_for_url(
            &self.cookies,
            url,
            &self.allowed_domains,
            cookies::now_unix(),
        ) {
            let mut value = HeaderValue::from_str(&cookie)?;
            value.set_sensitive(true);
            headers.insert(header::COOKIE, value);
        }
        Ok(req.headers(headers))
    }

    fn validated_headers(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        for (name, value) in &self.headers {
            let name = HeaderName::from_bytes(name.as_bytes())?;
            if matches!(
                name.as_str(),
                "host"
                    | "connection"
                    | "content-length"
                    | "transfer-encoding"
                    | "proxy-authorization"
                    | "proxy-connection"
                    | "keep-alive"
                    | "te"
                    | "trailer"
                    | "upgrade"
                    | "cookie"
            ) {
                return Err(format!("request auth cannot set the {name} header").into());
            }
            let mut value = HeaderValue::from_str(value)?;
            value.set_sensitive(true);
            if headers.insert(name, value).is_some() {
                return Err("duplicate request auth header".into());
            }
        }
        Ok(headers)
    }
}

#[derive(Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err("download cancelled".into())
        } else {
            Ok(())
        }
    }
}

pub fn classify_url(url: &str) -> EngineKind {
    let Ok(parsed) = web_url(url) else {
        return EngineKind::YtDlp;
    };
    if let Some(dir) = connector::connectors_dir() {
        let connectors = connector::load_connectors_cached_dir(&dir);
        classify_loaded(&parsed, &connectors)
    } else {
        classify_media(&parsed)
    }
}

/// Decided by the link alone: a watch page is never read as a picture.
fn classify_loaded(url: &Url, connectors: &[connector::ConnectorManifest]) -> EngineKind {
    if connector::match_parsed_url(connectors, url).is_some() {
        EngineKind::Connector
    } else {
        classify_media(url)
    }
}

fn classify_media(url: &Url) -> EngineKind {
    let path = url.path().to_ascii_lowercase();
    if path.ends_with(".m3u8") {
        EngineKind::Hls
    } else if image::is_image_url(url.as_str()) {
        EngineKind::Image
    } else if [
        ".mp4", ".mkv", ".webm", ".mov", ".mp3", ".m4a", ".flac", ".wav", ".ogg", ".opus", ".pdf",
        ".zip", ".tar.gz",
    ]
    .iter()
    .any(|ext| path.ends_with(ext))
    {
        EngineKind::Direct
    } else {
        EngineKind::YtDlp
    }
}

pub(crate) fn web_url(raw: &str) -> std::result::Result<Url, String> {
    if !raw
        .split_once("://")
        .is_some_and(|(s, _)| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
    {
        return Err("expected an HTTP or HTTPS URL".into());
    }
    let url = Url::parse(raw).map_err(|e| e.to_string())?;
    if !is_web(&url) {
        return Err("expected an HTTP or HTTPS URL".into());
    }
    Ok(url)
}

fn is_web(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.host().is_some()
}

fn resolve(base: &Url, raw: &str) -> std::result::Result<Url, String> {
    let joined = base.join(raw).map_err(|e| e.to_string())?;
    if !is_web(&joined) {
        return Err("expected an HTTP or HTTPS URL".into());
    }
    Ok(joined)
}

/// A requested IP family binds the outgoing socket to that family. When using a system
/// proxy, this selects the family for the connection to the proxy.
pub fn http_client_no_redirect(
    timeout_secs: u64,
    ip_version: &str,
) -> std::result::Result<Client, String> {
    client_builder(timeout_secs, ip_version)
        .cookie_store(false)
        .redirect(Policy::none())
        .build()
        .map_err(|e| e.to_string())
}

/// Uses a client built without automatic redirects or a cookie store.
pub(crate) fn send_with_auth(
    client: &Client,
    method: Method,
    url: &Url,
    auth: &RequestAuth,
    extra_headers: Option<&HeaderMap>,
) -> Result<(Response, Url)> {
    send_scoped(client, method, url, auth, extra_headers, None)
}

/// Request number `hop` of a redirect chain (0 is the first). `was_https` is set once any earlier
/// request used HTTPS, and `downgraded` once one after it dropped to plain HTTP. Err when this
/// request may not be sent at all, else whether the credentials go with it: only to allowed
/// hosts, and never again after a downgrade.
fn next_hop(
    url: &Url,
    hop: usize,
    was_https: bool,
    downgraded: bool,
    auth: &RequestAuth,
    redirect_domains: Option<&[String]>,
) -> Result<bool> {
    if hop > 10 {
        return Err("HTTP redirect limit exceeded".into());
    }
    if !is_web(url) || !url.username().is_empty() || url.password().is_some() {
        return Err("invalid HTTP request URL".into());
    }
    if let Some(domains) = redirect_domains
        && (!connector::host_allowed_url(url, domains) || was_https && url.scheme() == "http")
    {
        return Err("connector redirect left its allowed domains or downgraded HTTPS".into());
    }
    Ok(!downgraded && auth.sends_to(url))
}

fn send_scoped(
    client: &Client,
    mut method: Method,
    url: &Url,
    auth: &RequestAuth,
    extra_headers: Option<&HeaderMap>,
    redirect_domains: Option<&[String]>,
) -> Result<(Response, Url)> {
    let mut current = url.clone();
    let (mut was_https, mut downgraded) = (false, false);
    for hop in 0.. {
        downgraded |= was_https && current.scheme() == "http";
        let mut req = client.request(method.clone(), current.clone());
        if next_hop(&current, hop, was_https, downgraded, auth, redirect_domains)? {
            req = auth.attach(req, &current)?;
        }
        if let Some(extra) = extra_headers {
            let safe: HeaderMap = extra
                .iter()
                .filter(|(name, _)| {
                    matches!(name.as_str(), "range" | "if-range" | "accept-encoding")
                })
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            req = req.headers(safe);
        }
        was_https |= current.scheme() == "https";
        let response = req.send().map_err(reqwest::Error::without_url)?;
        let status = response.status();
        if !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Ok((response, current));
        }
        let location = response
            .headers()
            .get(header::LOCATION)
            .ok_or("HTTP redirect has no Location")?;
        current = resolve(&current, location.to_str()?)?;
        if status == StatusCode::SEE_OTHER
            || matches!(status.as_u16(), 301 | 302) && method != Method::HEAD
        {
            method = Method::GET;
        }
    }
    unreachable!("next_hop ends the loop at its limit")
}

fn get_with_auth(client: &Client, url: &Url, auth: &RequestAuth) -> Result<Response> {
    checked_response(send_with_auth(client, Method::GET, url, auth, None)?.0)
}

fn checked_response(response: Response) -> Result<Response> {
    // Some refused redirects surface as 3xx responses instead of reqwest errors.
    let response = response
        .error_for_status()
        .map_err(reqwest::Error::without_url)?;
    if !response.status().is_success() {
        return Err(format!("HTTP request returned {}", response.status()).into());
    }
    Ok(response)
}

fn client_builder(timeout_secs: u64, ip_version: &str) -> ClientBuilder {
    let builder = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .cookie_store(true);
    match ip_version {
        "ipv4" => builder.local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        "ipv6" => builder.local_address(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
        _ => builder,
    }
}

/// Returns one portable filename component. Both the name and the fallback are sanitized.
pub fn safe_filename(name: &str, fallback: &str) -> String {
    fn clean(name: &str) -> String {
        let mut bytes = 0;
        let cleaned: String = name
            .chars()
            .filter(|&c| {
                !c.is_control()
                    && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                    && !r#"/\:*?"<>|"#.contains(c)
            })
            .skip_while(|&c| c == '.' || c.is_whitespace())
            .take(150)
            .take_while(|c| {
                bytes += c.len_utf8();
                bytes <= 240
            })
            .collect();
        let trimmed = cleaned.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
        let device = trimmed
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        let reserved = matches!(
            device.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"].iter().any(|prefix| {
            device.strip_prefix(prefix).is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
        if reserved {
            let end = trimmed
                .char_indices()
                .nth(149)
                .map_or(trimmed.len(), |(i, _)| i)
                .min(239);
            let end = trimmed.floor_char_boundary(end);
            let rest = trimmed[..end].trim_end_matches(|c: char| c == '.' || c.is_whitespace());
            format!("_{rest}")
        } else {
            trimmed.into()
        }
    }
    let name = clean(name);
    if !name.is_empty() {
        return name;
    }
    let fallback = clean(fallback);
    if fallback.is_empty() {
        "download".into()
    } else {
        fallback
    }
}

/// Appends a known extension without truncating it.
fn with_extension(stem: &str, extension: &str) -> String {
    with_suffix(stem, &format!(".{extension}"))
}

fn with_suffix(stem: &str, suffix: &str) -> String {
    let stem = safe_filename(stem, "download");
    let mut bytes = suffix.len();
    let short: String = stem
        .chars()
        .take(150usize.saturating_sub(suffix.chars().count()))
        .take_while(|c| {
            bytes += c.len_utf8();
            bytes <= 240
        })
        .collect();
    format!(
        "{}{suffix}",
        short.trim_end_matches(|c: char| c == '.' || c.is_whitespace())
    )
}

pub fn speed_limit_bytes(speed_limit: &str) -> Option<u64> {
    speed_limit
        .trim()
        .strip_suffix(" MB/s")?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024 * 1024)
        .filter(|&rate| rate > 0)
}

pub fn fragments_count(fragments: &str) -> usize {
    fragments.trim().parse::<i64>().unwrap_or(1).clamp(1, 16) as usize
}

/// Shares a rate budget across all of a job's workers.
pub struct RateLimiter {
    bytes_per_sec: Option<u64>,
    next: Mutex<Instant>,
}

impl RateLimiter {
    pub fn new(bytes_per_sec: Option<u64>) -> Self {
        Self {
            bytes_per_sec: bytes_per_sec.filter(|&rate| rate != 0),
            next: Mutex::new(Instant::now()),
        }
    }

    pub fn wait(&self, bytes: usize, cancel: &CancelFlag) -> std::result::Result<(), String> {
        if let Some(rate) = self.bytes_per_sec {
            let deadline = {
                let mut next = self.next.lock().unwrap();
                *next = (*next).max(Instant::now())
                    + Duration::from_secs_f64(bytes as f64 / rate as f64);
                *next
            };
            loop {
                if cancel.is_cancelled() {
                    return Err("download cancelled".into());
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                thread::sleep(remaining.min(Duration::from_millis(50)));
            }
        }
        if cancel.is_cancelled() {
            Err("download cancelled".into())
        } else {
            Ok(())
        }
    }
}

/// Where a finished file called `name` goes in `dir`, by Settings → "when file exists", and
/// whether the file already there is kept instead. Except for "replace", a free name is taken by
/// creating it empty, so two downloads finishing at once can't both get it.
fn destination(dir: &Path, name: &OsStr, mode: &str) -> io::Result<(PathBuf, bool)> {
    let mut path = dir.join(name);
    if mode == "replace" {
        return Ok((path, false));
    }
    let (stem, ext) = (path.file_stem().unwrap_or(name).to_owned(), path.extension().map(OsStr::to_owned));
    for number in 2.. {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => break,
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) if mode == "skip" => return Ok((path, true)),
            Err(_) => {
                let mut next = stem.clone();
                next.push(format!(" ({number})"));
                if let Some(ext) = &ext {
                    next.push(".");
                    next.push(ext);
                }
                path = dir.join(next);
            }
        }
    }
    Ok((path, false))
}

/// Moves one finished file. Cross-volume copies are staged next to the destination before
/// publishing, so a failed copy cannot replace an existing file with a partial one.
pub fn deliver_file(source: &Path, dir: &Path, mode: &str) -> Option<PathBuf> {
    let parent = source.parent()?;
    let name = source.file_name()?;
    fs::create_dir_all(dir).ok()?;
    if source == dir.join(name) {
        return Some(source.into());
    }
    let place = |from: &Path| -> io::Result<PathBuf> {
        let (dest, kept) = destination(dir, name, mode)?;
        if !kept {
            fs::rename(from, &dest).inspect_err(|_| {
                if mode != "replace" {
                    let _ = fs::remove_file(&dest);
                }
            })?;
        }
        Ok(dest)
    };
    let dest = match place(source) {
        Ok(dest) => dest,
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            // Dropping `staging` removes it if the copy failed or the file in `dir` was kept
            let (staging, output) = Scratch::create(dir).ok()?;
            copy_to(source, output).and_then(|()| place(&staging.0)).ok()?
        }
        Err(_) => return None,
    };
    // Still there when it was copied, or skipped
    let _ = fs::remove_file(source);
    let _ = fs::remove_dir(parent);
    Some(dest)
}

/// A new file in `dir` that no other process can have open, readable only by this user on Unix
/// (cookies pass through these). Removed on drop, unless it was renamed away first.
pub(crate) struct Scratch(pub PathBuf);

impl Scratch {
    pub(crate) fn create(dir: &Path) -> io::Result<(Self, File)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!(".lupo-{}-{id}.tmp", std::process::id()));
            match options.open(&path) {
                Ok(file) => return Ok((Self(path), file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn copy_to(source: &Path, mut output: File) -> io::Result<()> {
    let mut input = File::open(source)?;
    io::copy(&mut input, &mut output)?;
    output.set_permissions(input.metadata()?.permissions())?;
    output.sync_all()
}

/// Web pages, playlists and API answers are read whole; past this they are refused.
pub(crate) const PAGE_MAX: u64 = 16 << 20;
/// A picture or an encrypted stream piece is held in memory; past this it is refused.
pub(crate) const MEDIA_MAX: u64 = 256 << 20;

/// Reads a whole body, refusing one longer than `max` bytes, so a server that never stops sending
/// can't use up the memory.
pub(crate) fn read_capped(body: impl Read, max: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    body.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err("response is too large".into());
    }
    Ok(bytes)
}

fn read_text(body: impl Read) -> Result<String> {
    Ok(String::from_utf8_lossy(&read_capped(body, PAGE_MAX)?).into_owned())
}

#[derive(Debug)]
pub(crate) struct Ran {
    pub status: std::process::ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Runs a program to its end with both pipes drained while it runs, so one that writes a lot
/// can't stall on a full pipe. Fails with `TimedOut` past `timeout`, `Interrupted` once `cancel`
/// is set (the program is killed either way), or when either output passes `cap` bytes.
pub(crate) fn run_capped(
    cmd: &mut Command,
    timeout: Duration,
    cap: u64,
    cancel: Option<&CancelFlag>,
) -> io::Result<Ran> {
    fn drain(mut pipe: impl Read + Send + 'static, cap: u64) -> mpsc::Receiver<io::Result<Vec<u8>>> {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = (&mut pipe).take(cap).read_to_end(&mut bytes).and_then(|_| {
                // Keep reading past the cap so the program isn't blocked, then refuse the output
                match io::copy(&mut pipe, &mut io::sink())? {
                    0 => Ok(bytes),
                    _ => Err(io::Error::other("program output too large")),
                }
            });
            let _ = tx.send(read);
        });
        rx
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + timeout;
    let stdout = drain(child.stdout.take().expect("piped"), cap);
    let stderr = drain(child.stderr.take().expect("piped"), cap);
    let status = loop {
        let stop = match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if cancel.is_some_and(CancelFlag::is_cancelled) => io::ErrorKind::Interrupted.into(),
            Ok(None) if Instant::now() >= deadline => io::ErrorKind::TimedOut.into(),
            Ok(None) => {
                thread::sleep(Duration::from_millis(25));
                continue;
            }
            Err(error) => error,
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(stop);
    };
    // A program it started can keep a pipe open after it exits
    let receive = |pipe: mpsc::Receiver<io::Result<Vec<u8>>>| {
        pipe.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    };
    Ok(Ran { status, stdout: receive(stdout)?, stderr: receive(stderr)? })
}

/// One native download: the link, where the file goes, and how the network may be used.
/// `speed_limit` and `fragments` don't apply to pictures.
#[derive(Default)]
pub struct EngineRequest {
    pub url: String,
    pub title_hint: Option<String>,
    pub dir: PathBuf,
    pub temp: PathBuf,
    pub speed_limit: Option<u64>,
    pub fragments: usize,
    pub ip_version: &'static str,
    pub dedup: bool,
    /// "replace", "keep both" or "skip"
    pub overwrite_mode: &'static str,
    pub auth: RequestAuth,
    pub shared: Shared,
    pub cancel: CancelFlag,
}

fn publish(source: &Path, dir: &Path, mode: &str, dedup: bool) -> Result<PathBuf> {
    // A skipped download leaves the user's file exactly as it is
    let kept = mode == "skip" && source.file_name().is_some_and(|name| dir.join(name).exists());
    let file = deliver_file(source, dir, mode).ok_or(crate::download::SAVE_FAILED)?;
    if dedup && !kept {
        dedup::share_space(&file);
    }
    Ok(file)
}

/// A cache belongs to one job. A changed manifest invalidates its completed parts.
fn resume_cache(dir: &Path, manifest: &[u8]) -> io::Result<()> {
    let stamp = dir.join("manifest");
    let digest = hex::encode(Sha256::digest(manifest));
    if fs::read_to_string(&stamp).is_ok_and(|saved| saved == digest) {
        return Ok(());
    }
    match fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::create_dir_all(dir)?;
    fs::write(stamp, digest)
}

fn start_job(
    shared: Shared,
    cancel: CancelFlag,
    temp: PathBuf,
    run: impl FnOnce(&Shared, &CancelFlag, &Path) -> Result<(PathBuf, u64)> + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        {
            let mut p = shared.lock().unwrap();
            if matches!(p.state, State::Paused | State::Stopped) {
                return;
            }
            if cancel.is_cancelled() {
                p.state = State::Stopped;
                return;
            }
            p.state = State::Running;
            (p.done, p.total, p.speed, p.eta) = (0., None, None, None);
        }
        let result = fs::create_dir_all(&temp)
            .map_err(Into::into)
            .and_then(|()| run(&shared, &cancel, &temp));
        if result.is_ok() {
            let _ = fs::remove_dir_all(temp);
        }
        let (next, size) = match result {
            Ok((file, size)) => (State::Done(file), Some(size)),
            Err(_) if cancel.is_cancelled() => (State::Stopped, None),
            Err(error) => {
                eprintln!("download: {error}");
                (State::Failed(crate::download::friendly_native(&error.to_string())), None)
            }
        };
        let mut p = shared.lock().unwrap();
        (p.speed, p.eta) = (None, None);
        if crate::download::replaces(&p.state, &next) {
            if let Some(size) = size {
                p.done = size as f64;
                p.total = Some(p.done);
            }
            p.state = next;
        }
    })
}

struct Transfer<'a> {
    rate: RateLimiter,
    shared: &'a Shared,
    cancel: &'a CancelFlag,
    started: Instant,
    transferred: AtomicU64,
}

impl<'a> Transfer<'a> {
    fn new(shared: &'a Shared, cancel: &'a CancelFlag, limit: Option<u64>) -> Self {
        Self {
            rate: RateLimiter::new(limit),
            shared,
            cancel,
            started: Instant::now(),
            transferred: AtomicU64::new(0),
        }
    }

    fn resumed(&self, bytes: u64, total: Option<u64>) {
        self.transferred.store(0, Ordering::Relaxed);
        let mut p = self.shared.lock().unwrap();
        (p.done, p.total, p.speed, p.eta) = (bytes as f64, total.map(|n| n as f64), None, None);
    }

    fn copy(&self, mut source: impl Read, mut output: impl Write, max: Option<u64>) -> Result<u64> {
        let mut remaining = max.unwrap_or(u64::MAX);
        let mut copied = 0;
        let mut buffer = [0u8; 32 * 1024];
        loop {
            self.cancel.check()?;
            let n = source.read(&mut buffer)?;
            if n == 0 {
                return Ok(copied);
            }
            remaining = remaining
                .checked_sub(n as u64)
                .ok_or("response exceeded its expected size")?;
            self.rate.wait(n, self.cancel)?;
            output.write_all(&buffer[..n])?;
            copied += n as u64;
            let mut p = self.shared.lock().unwrap();
            // Keep resumed bytes out of the transfer rate.
            let elapsed = self.started.elapsed().as_secs_f64().max(0.001);
            let bytes = self.transferred.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
            p.done += n as f64;
            let speed = bytes as f64 / elapsed;
            p.speed = Some(speed);
            p.eta = p.total.map(|total| (total - p.done).max(0.) / speed);
        }
    }
}

/// Jobs claim indices as workers become available. The first failure stops new claims.
fn parallel(count: usize, workers: usize, run: impl Fn(usize) -> Result<()> + Sync) -> Result<()> {
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let error = Mutex::new(None);
    thread::scope(|scope| {
        for _ in 0..count.min(workers.clamp(1, 16)) {
            scope.spawn(|| {
                while !failed.load(Ordering::Relaxed) {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= count {
                        break;
                    }
                    if let Err(err) = run(index) {
                        failed.store(true, Ordering::Relaxed);
                        error.lock().unwrap().get_or_insert(err);
                        break;
                    }
                }
            });
        }
    });
    match error.into_inner().unwrap() {
        None => Ok(()),
        Some(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_files_are_replaced_kept_or_skipped() {
        let test = TestDir::new();
        let (job, out) = (test.0.join("job"), test.0.join("out"));
        let deliver = |name: &str, body: &str, mode: &str| {
            fs::create_dir_all(&job).unwrap();
            let source = job.join(name);
            fs::write(&source, body).unwrap();
            let dest = deliver_file(&source, &out, mode).unwrap();
            assert!(!job.exists(), "{mode}: the temp file and folder are gone");
            (dest.file_name().unwrap().to_str().unwrap().to_string(), fs::read_to_string(dest).unwrap())
        };
        let got = |name: &str, body: &str| (name.to_string(), body.to_string());
        for (name, second, third) in [
            ("a.mp4", "a (2).mp4", "a (3).mp4"),
            ("README", "README (2)", "README (3)"),
            (".env", ".env (2)", ".env (3)"),
            ("v1.2 [x].tar.gz", "v1.2 [x].tar (2).gz", "v1.2 [x].tar (3).gz"),
        ] {
            for mode in ["replace", "keep both", "skip"] {
                let _ = fs::remove_dir_all(&out);
                assert_eq!(deliver(name, "first", mode), got(name, "first"), "{mode}: a free name is used as is");
            }
            assert_eq!(deliver(name, "new", "skip"), got(name, "first"), "skip points at the old file");
            assert_eq!(deliver(name, "two", "keep both"), got(second, "two"));
            assert_eq!(deliver(name, "three", "keep both"), got(third, "three"));
            assert_eq!(fs::read_to_string(out.join(name)).unwrap(), "first", "keep both never overwrites");
            assert_eq!(deliver(name, "new", "replace"), got(name, "new"));
            assert_eq!(fs::read_dir(&out).unwrap().count(), 3, "no placeholders or staging files");
        }
        // A move that fails gives the name back
        assert_eq!(deliver_file(&job.join("gone.bin"), &out, "keep both"), None);
        assert!(!out.join("gone.bin").exists());
    }

    #[test]
    fn downloads_finishing_at_once_keep_every_file() {
        let test = TestDir::new();
        let out = test.0.join("out");
        thread::scope(|scope| {
            for i in 0..16 {
                let (job, out) = (test.0.join(format!("job-{i}")), &out);
                scope.spawn(move || {
                    fs::create_dir_all(&job).unwrap();
                    fs::write(job.join("same.mp4"), i.to_string()).unwrap();
                    deliver_file(&job.join("same.mp4"), out, "keep both").unwrap();
                });
            }
        });
        let mut bodies: Vec<u32> = fs::read_dir(&out).unwrap().map(|e| fs::read_to_string(e.unwrap().path()).unwrap().parse().unwrap()).collect();
        bodies.sort_unstable();
        assert_eq!(bodies, (0..16).collect::<Vec<_>>());
    }

    pub(super) struct TestDir(pub PathBuf);

    impl TestDir {
        pub(super) fn new() -> Self {
            let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
            fs::create_dir_all(&base).unwrap();
            let (scratch, file) = Scratch::create(&base).unwrap();
            drop(file);
            let path = scratch.0.clone();
            drop(scratch);
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(super) struct TestServer {
        root: String,
        stop: Arc<AtomicBool>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl TestServer {
        pub(super) fn new(
            handle: impl Fn(&mut std::net::TcpStream, &str) + Send + 'static,
        ) -> Self {
            use std::io::{BufRead, BufReader};
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let root = format!("http://{}", listener.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false));
            let stopping = stop.clone();
            let thread = thread::spawn(move || {
                while !stopping.load(Ordering::Relaxed) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(conn) => conn,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(e) => panic!("{e}"),
                    };
                    // macOS hands the listener's non-blocking mode on to the connection
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    stream
                        .set_write_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut reader = BufReader::new(&mut stream);
                    let mut headers = String::new();
                    loop {
                        let start = headers.len();
                        let Ok(n) = reader.read_line(&mut headers) else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        if &headers[start..] == "\r\n" {
                            handle(&mut stream, &headers);
                            break;
                        }
                    }
                }
            });
            Self {
                root,
                stop,
                thread: Some(thread),
            }
        }

        pub(super) fn url(&self, path: &str) -> String {
            format!("{}{path}", self.root)
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let joined = self.thread.take().unwrap().join();
            if !thread::panicking() {
                joined.unwrap();
            }
        }
    }

    pub(super) fn reply(socket: &mut impl Write, status: &str, headers: &str, body: &[u8]) {
        if write!(
            socket,
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
            body.len()
        )
        .is_ok()
        {
            let _ = socket.write_all(body);
        }
    }

    pub(super) fn test_auth(domain: &str) -> RequestAuth {
        RequestAuth::for_domains(
            vec![domain.into()],
            HashMap::from([("Authorization".into(), "Bearer loopback-test".into())]),
            vec![cookies::StoredCookie {
                name: "sid".into(),
                value: "loopback".into(),
                domain: domain.into(),
                path: "/".into(),
                secure: false,
                http_only: true,
                expires: None,
                host_only: false,
            }],
        )
    }

    #[test]
    fn strips_credentials_but_keeps_range_when_redirect_leaves_the_allowlist() {
        let server = TestServer::new(|socket, request| {
            if request.starts_with("GET /start ") {
                assert!(request.contains("authorization: Bearer loopback-test"));
                assert!(request.contains("cookie: sid=loopback"));
                let port = socket.local_addr().unwrap().port();
                reply(
                    socket,
                    "302 Found",
                    &format!("Location: http://localhost:{port}/end\r\n"),
                    b"",
                );
            } else {
                assert!(request.starts_with("GET /end "));
                assert!(!request.contains("authorization:"));
                assert!(!request.contains("cookie:"));
                assert!(request.contains("range: bytes=0-0"));
                reply(socket, "200 OK", "", b"ok");
            }
        });
        let client = http_client_no_redirect(5, "ipv4").unwrap();
        let extra = HeaderMap::from_iter([
            (header::RANGE, HeaderValue::from_static("bytes=0-0")),
            (
                header::COOKIE,
                HeaderValue::from_static("should=never-send"),
            ),
        ]);
        let (response, final_url) = send_with_auth(
            &client,
            Method::GET,
            &web_url(&server.url("/start")).unwrap(),
            &test_auth("127.0.0.1"),
            Some(&extra),
        )
        .unwrap();
        assert_eq!(final_url.host_str(), Some("localhost"));
        assert_eq!(response.text().unwrap(), "ok");
    }

    #[test]
    fn marks_credentials_sensitive_and_blocks_downgrades_and_reserved_headers() {
        let client = http_client_no_redirect(5, "ipv4").unwrap();
        let url = web_url("http://example.test/a").unwrap();
        let mut auth = test_auth("example.test");
        let request = auth
            .apply_to_request(client.get(url.clone()), &url, false)
            .unwrap()
            .build()
            .unwrap();
        assert!(request.headers()[header::AUTHORIZATION].is_sensitive());
        assert!(request.headers()[header::COOKIE].is_sensitive());
        let downgraded = auth
            .apply_to_request(client.get(url.clone()), &url, true)
            .unwrap()
            .build()
            .unwrap();
        assert!(downgraded.headers().is_empty());
        auth.headers.insert("CoOkIe".into(), "bad=1".into());
        assert!(
            auth.apply_to_request(client.get(url.clone()), &url, false)
                .is_err()
        );
    }

    #[test]
    fn merging_credentials_keeps_the_shared_allowlist() {
        let mut auth = test_auth("example.test");
        let nested = test_auth("media.example.test");
        auth.merge(nested);
        assert_eq!(auth.allowed_domains, ["media.example.test"]);
        auth.merge(test_auth("outside.test"));
        assert!(auth.allowed_domains.is_empty());
        auth.merge(test_auth("example.test"));
        assert!(auth.allowed_domains.is_empty());
    }

    #[test]
    fn keeps_paused_or_stopped_state_after_cancellation() {
        for paused in [true, false] {
            let dir = TestDir::new();
            let shared = Shared::default();
            let cancel = CancelFlag::default();
            let (started, running) = std::sync::mpsc::channel();
            let (release, proceed) = std::sync::mpsc::channel();
            let handle = start_job(
                shared.clone(),
                cancel.clone(),
                dir.0.join("job"),
                move |_, cancel, _| {
                    started.send(()).unwrap();
                    proceed.recv().unwrap();
                    cancel.check()?;
                    unreachable!("test sets the cancellation flag");
                },
            );
            running.recv_timeout(Duration::from_secs(5)).unwrap();
            shared.lock().unwrap().state = if paused {
                State::Paused
            } else {
                State::Stopped
            };
            cancel.cancel();
            release.send(()).unwrap();
            handle.join().unwrap();
            let job = shared.lock().unwrap();
            assert_eq!(matches!(job.state, State::Paused), paused);
            assert_eq!(matches!(job.state, State::Stopped), !paused);
            assert!(dir.0.join("job").is_dir());
        }
    }

    #[test]
    fn classifies_urls_using_the_path_and_host() {
        for (raw, kind) in [
            ("https://example.com/INDEX.M3U8?token=z", EngineKind::Hls),
            ("https://example.com/archive.tar.gz#file", EngineKind::Direct),
            ("http://example.com/a.MP4?x=.jpg", EngineKind::Direct),
            ("https://example.com/a.jpeg", EngineKind::Image),
            ("https://i.redd.it/a", EngineKind::Image),
            ("https://pbs.twimg.com/media/abc?format=jpg", EngineKind::Image),
            ("https://www.pinterest.com/pin/123/", EngineKind::Image),
            ("https://www.reddit.com/gallery/123", EngineKind::Image),
            ("https://i.redd.it.evil.test/a", EngineKind::YtDlp),
            ("https://example.com/watch", EngineKind::YtDlp),
            ("https://www.youtube.com/watch?v=jNQXAC9IVRw", EngineKind::YtDlp),
            ("file:///tmp/image.jpg", EngineKind::YtDlp),
            ("http:example.com/a.mp4", EngineKind::YtDlp),
        ] {
            let actual = web_url(raw).map_or_else(|_| classify_url(raw), |url| classify_loaded(&url, &[]));
            assert_eq!(actual, kind, "{raw}");
        }
        let connector = serde_json::from_value(serde_json::json!({
            "id": "example", "name": "Example", "domains": ["example.com"], "match": ["https://example.com/**"],
        })).unwrap();
        let url = web_url("https://example.com/stream.m3u8").unwrap();
        assert_eq!(
            classify_loaded(&url, &[connector]),
            EngineKind::Connector
        );
    }

    #[test]
    fn safe_names_are_single_idempotent_components() {
        assert_eq!(safe_filename(" ../a/b\\c:*.mp4 ", "fallback"), "abc.mp4");
        assert_eq!(safe_filename("...", "../"), "download");
        assert_eq!(safe_filename("CON .png", "other"), "_CON .png");
        assert!(with_extension(&"🎵".repeat(180), "png").ends_with(".png"));
        // B-19: names built to break filesystems as well as random ones
        crate::check::cases(5000, |r| {
            let raw = if r.coin() { r.name() } else { r.string(300) };
            let name = safe_filename(&raw, &r.name());
            assert!(!name.is_empty());
            assert_eq!(safe_filename(&name, "different"), name);
            assert_eq!(Path::new(&name).components().count(), 1);
            assert!(!name.chars().any(|c| c.is_control()
                || r#"/\:*?"<>|"#.contains(c)
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')));
            assert!(name.chars().count() <= 150 && name.len() <= 240, "{name:?}");
            assert!(!name.ends_with(['.', ' ']), "{name:?}");
            let stem = name.split('.').next().unwrap().trim_end().to_ascii_uppercase();
            let reserved = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
                || (stem.len() == 4 && ["COM", "LPT"].iter().any(|p| stem.starts_with(p)) && stem.as_bytes()[3].is_ascii_digit());
            assert!(!reserved, "{name:?}");
        });
    }

    /// I-46: a suffix longer than a whole name can't panic; the suffix is never cut.
    #[test]
    fn suffixes_never_underflow() {
        crate::check::cases(1000, |r| {
            let suffix = format!(" - {}", "9".repeat(r.below(400)));
            let name = with_suffix(&r.name(), &suffix);
            assert!(name.ends_with(&suffix));
        });
    }

    /// B-29: redirects never carry credentials to another host, after a drop to plain HTTP, or
    /// past ten hops, and a link with a user name in it is refused.
    #[test]
    fn redirect_hops_keep_credentials_in_scope() {
        let auth = test_auth("a.com");
        crate::check::cases(3000, |r| {
            let (mut was_https, mut downgraded) = (false, false);
            for hop in 0..1 + r.below(12) {
                let scheme = *r.pick(&["http", "https"]);
                let host = *r.pick(&["a.com", "sub.a.com", "evil.com", "a.com.evil.com", "user@a.com", "A.COM."]);
                let port = *r.pick(&["", ":8443"]);
                let url = Url::parse(&format!("{scheme}://{host}{port}/x")).unwrap();
                downgraded |= was_https && scheme == "http";
                let connector = r.coin().then_some(["a.com".to_string()]);
                let decided = next_hop(&url, hop, was_https, downgraded, &auth, connector.as_ref().map(|c| c.as_slice()));
                let in_scope = connector::host_allowed_str(url.host_str().unwrap(), &["a.com"]);
                if hop > 10 || host.contains('@') {
                    assert!(decided.is_err(), "{url} hop {hop}");
                    return;
                }
                if connector.is_some() && (!in_scope || was_https && scheme == "http") {
                    assert!(decided.is_err(), "{url}: connector redirect left its scope");
                    return;
                }
                assert_eq!(decided.unwrap(), in_scope && !downgraded, "{url} https-before={was_https}");
                was_https |= scheme == "https";
            }
        });
    }

    /// I-33: a file that was delivered ends Done, even if Pause was clicked as it finished.
    #[test]
    fn delivered_files_end_done_whatever_was_clicked() {
        for state in [State::Paused, State::Stopped] {
            let dir = TestDir::new();
            let shared = Shared::default();
            let (started, running) = std::sync::mpsc::channel();
            let (release, proceed) = std::sync::mpsc::channel();
            let file = dir.0.join("out.mp4");
            let delivered = file.clone();
            let handle = start_job(shared.clone(), CancelFlag::default(), dir.0.join("job"), move |_, _, _| {
                started.send(()).unwrap();
                proceed.recv().unwrap();
                Ok((delivered, 7))
            });
            running.recv_timeout(Duration::from_secs(5)).unwrap();
            shared.lock().unwrap().state = state;
            release.send(()).unwrap();
            handle.join().unwrap();
            let job = shared.lock().unwrap();
            assert!(matches!(&job.state, State::Done(f) if *f == file));
            assert_eq!(job.total, Some(7.));
        }
    }

    /// D-08, I-32: a program's output is read while it runs, so one writing more than a pipe holds
    /// finishes; a hung one is killed at its deadline, a cancelled one at once.
    #[cfg(unix)]
    #[test]
    fn programs_are_drained_capped_and_stopped() {
        let sh = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            cmd
        };
        let started = Instant::now();
        let ran = run_capped(&mut sh("head -c 300000 /dev/zero; printf done >&2"), Duration::from_secs(10), 1 << 20, None).unwrap();
        assert!(ran.status.success() && started.elapsed() < Duration::from_secs(5));
        assert_eq!((ran.stdout.len(), ran.stderr.as_slice()), (300_000, b"done".as_slice()));
        let too_much = run_capped(&mut sh("head -c 5000 /dev/zero"), Duration::from_secs(10), 4096, None);
        assert!(too_much.is_err());
        let hung = run_capped(&mut sh("sleep 30"), Duration::from_millis(100), 1024, None).unwrap_err();
        assert_eq!(hung.kind(), io::ErrorKind::TimedOut);
        let cancel = CancelFlag::default();
        cancel.cancel();
        let stopped = run_capped(&mut sh("sleep 30"), Duration::from_secs(30), 1024, Some(&cancel)).unwrap_err();
        assert_eq!(stopped.kind(), io::ErrorKind::Interrupted);
        assert!(started.elapsed() < Duration::from_secs(8));
    }

    /// I-51: a body is read whole only up to its cap.
    #[test]
    fn bodies_are_read_up_to_their_cap() {
        crate::check::cases(500, |r| {
            let (len, cap) = (r.below(5000), r.below(5000) as u64);
            let read = read_capped(io::repeat(7).take(len as u64), cap);
            assert_eq!(read.is_ok(), len as u64 <= cap);
            if let Ok(bytes) = read {
                assert_eq!(bytes.len(), len);
            }
        });
        assert!(read_capped(io::repeat(0), 1 << 20).is_err(), "an endless body ends");
    }

    #[test]
    fn parses_download_preferences() {
        assert_eq!(speed_limit_bytes("5 MB/s"), Some(5 * 1024 * 1024));
        assert_eq!(speed_limit_bytes("no limit"), None);
        assert_eq!(speed_limit_bytes("0 MB/s"), None);
        assert_eq!(fragments_count("99"), 16);
        assert_eq!(fragments_count("-2"), 1);
        assert_eq!(fragments_count("8"), 8);
    }
}
