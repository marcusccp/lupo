//! Chromium sign-in and media capture in an isolated local browser profile.

use std::{
    collections::{HashMap, VecDeque, hash_map::RandomState},
    fs,
    hash::BuildHasher,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant, SystemTime},
};

use reqwest::{blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use url::Url;

use super::{
    CancelFlag, EngineKind, Result, cookies::StoredCookie, web_url,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedMedia {
    pub url: String,
    pub kind: EngineKind,
    pub headers: HashMap<String, String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct BrowserCapture {
    pub cookies: Vec<StoredCookie>,
    pub media: Vec<CapturedMedia>,
    pub final_url: Option<String>,
    pub title: Option<String>,
}

pub fn find_chromium() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let mut roots = vec![PathBuf::from("/Applications")];
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("Applications"));
        }
        for (app, executable) in [
            ("Google Chrome", "Google Chrome"),
            ("Brave Browser", "Brave Browser"),
            ("Microsoft Edge", "Microsoft Edge"),
            ("Chromium", "Chromium"),
            ("Arc", "Arc"),
        ] {
            let relative = format!("{app}.app/Contents/MacOS/{executable}");
            if let Some(path) = roots
                .iter()
                .map(|dir| dir.join(&relative))
                .find(|path| path.is_file())
            {
                return Some(path);
            }
        }
    }
    #[cfg(windows)]
    for variable in ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"] {
        let Some(root) = std::env::var_os(variable).map(PathBuf::from) else {
            continue;
        };
        for file in [
            "Google/Chrome/Application/chrome.exe",
            "BraveSoftware/Brave-Browser/Application/brave.exe",
            "Microsoft/Edge/Application/msedge.exe",
            "Chromium/Application/chrome.exe",
        ] {
            let path = root.join(file);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .flat_map(|dir| {
            [
                "google-chrome",
                "chromium",
                "chromium-browser",
                "brave-browser",
                "microsoft-edge",
            ]
            .map(move |program| dir.join(program))
        })
        .find(|path| path.is_file())
}

pub fn browser_profile_dir() -> Option<PathBuf> {
    Some(crate::settings::app_dir()?.join("browser-profile"))
}

pub fn parse_cdp_cookies(val: &Value) -> Vec<StoredCookie> {
    let val = val.get("result").unwrap_or(val);
    val.get("cookies")
        .unwrap_or(val)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|cookie| {
            if cookie.get("partitionKey").is_some_and(|key| !key.is_null())
                || cookie["partitionKeyOpaque"].as_bool() == Some(true)
            {
                return None;
            }
            let expires = cookie["expires"]
                .as_f64()
                .filter(|&n| n > 0.)
                .map(|n| n as i64);
            let domain = cookie["domain"].as_str()?;
            Some(StoredCookie {
                name: cookie["name"].as_str()?.into(),
                value: cookie["value"].as_str()?.into(),
                // Chromium writes a leading dot on cookies its subdomains also get
                host_only: !domain.starts_with('.'),
                domain: domain.into(),
                path: cookie["path"].as_str()?.into(),
                secure: cookie["secure"].as_bool().unwrap_or(false),
                http_only: cookie["httpOnly"].as_bool().unwrap_or(false),
                expires: if cookie["session"].as_bool() == Some(true) {
                    None
                } else {
                    expires
                },
            })
        })
        .collect()
}

fn safe_request_headers(headers: &Value) -> HashMap<String, String> {
    let mut safe = HashMap::new();
    for (name, value) in headers.as_object().into_iter().flatten() {
        let name = match name.to_ascii_lowercase().as_str() {
            "referer" => "Referer",
            "origin" => "Origin",
            "user-agent" => "User-Agent",
            "authorization" => "Authorization",
            _ => continue,
        };
        if let Some(value) = value.as_str()
            && reqwest::header::HeaderValue::from_str(value).is_ok()
        {
            safe.insert(name.into(), value.into());
        }
    }
    safe
}

pub fn sniff_cdp_network_event(event: &Value) -> Option<CapturedMedia> {
    let params = &event["params"];
    let record = match event["method"].as_str()? {
        "Network.requestWillBeSent" => &params["request"],
        "Network.responseReceived" => &params["response"],
        _ => return None,
    };
    let url = web_url(record["url"].as_str()?).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let path = url.path().to_ascii_lowercase();
    let mime = record["mimeType"]
        .as_str()
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let kind = if path.ends_with(".m3u8")
        || matches!(
            mime.as_str(),
            "application/vnd.apple.mpegurl"
                | "application/x-mpegurl"
                | "audio/mpegurl"
                | "audio/x-mpegurl"
        ) {
        EngineKind::Hls
    } else if path.ends_with(".mpd") || mime == "application/dash+xml" {
        EngineKind::YtDlp
    } else if [".mp4", ".webm", ".mov", ".pdf"]
        .iter()
        .any(|ext| path.ends_with(ext))
        || mime.starts_with("video/")
        || mime == "application/pdf"
    {
        EngineKind::Direct
    } else {
        return None;
    };
    let headers = record
        .get("requestHeaders")
        .unwrap_or_else(|| &params["request"]["headers"]);
    Some(CapturedMedia {
        url: url.into(),
        kind,
        headers: safe_request_headers(headers),
        title: None,
    })
}

const MAX_MESSAGE: usize = 16 * 1024 * 1024;

struct CdpClient {
    socket: TcpStream,
    input: Vec<u8>,
    consumed: usize,
    fragment: Option<Vec<u8>>,
    events: VecDeque<Value>,
    next_id: u64,
    closed: bool,
}

impl CdpClient {
    fn connect(raw: &str, expected_port: u16) -> Result<Self> {
        let url = Url::parse(raw)?;
        if url.scheme() != "ws"
            || url.host_str() != Some("127.0.0.1")
            || url.port_or_known_default() != Some(expected_port)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err("CDP WebSocket must use the launched IPv4 loopback endpoint".into());
        }
        let addr = (Ipv4Addr::LOCALHOST, expected_port).into();
        let mut socket = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
        socket.set_write_timeout(Some(Duration::from_secs(2)))?;
        let random = RandomState::new();
        let nonce = [
            random
                .hash_one((SystemTime::now(), std::process::id()))
                .to_be_bytes(),
            random.hash_one((SystemTime::now(), 1u8)).to_be_bytes(),
        ]
        .concat();
        let key = base64(&nonce);
        let target = &url[url::Position::BeforePath..url::Position::AfterQuery];
        write!(
            socket,
            "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{expected_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut input = Vec::new();
        let header_end = loop {
            if let Some(end) = input.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                break end + 4;
            }
            if input.len() >= 16 * 1024 || !read_into(&mut socket, &mut input, deadline)? {
                return Err("incomplete CDP WebSocket handshake".into());
            }
        };
        let mut lines = std::str::from_utf8(&input[..header_end])?.lines();
        let upgraded = lines.next().is_some_and(|line| {
            let mut parts = line.split_ascii_whitespace();
            parts.next() == Some("HTTP/1.1") && parts.next() == Some("101")
        });
        let mut fields = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.trim()))
            .collect::<HashMap<_, _>>();
        let accept = websocket_accept(&key);
        if !upgraded
            || fields.remove("sec-websocket-accept") != Some(accept.as_str())
            || !fields
                .get("upgrade")
                .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
            || !fields.get("connection").is_some_and(|value| {
                value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
            })
        {
            return Err("invalid CDP WebSocket handshake".into());
        }
        Ok(Self {
            socket,
            input,
            consumed: header_end,
            fragment: None,
            events: VecDeque::new(),
            next_id: 0,
            closed: false,
        })
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<()> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        match payload.len() {
            0..=125 => frame.push(0x80 | payload.len() as u8),
            126..=65535 => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            }
            length => {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(length as u64).to_be_bytes());
            }
        }
        let mask =
            (RandomState::new().hash_one((SystemTime::now(), self.next_id)) as u32).to_be_bytes();
        frame.extend_from_slice(&mask);
        frame.extend(
            payload
                .iter()
                .zip(mask.iter().cycle())
                .map(|(byte, mask)| byte ^ mask),
        );
        self.socket.write_all(&frame)?;
        Ok(())
    }

    fn frame(&mut self, deadline: Instant) -> Result<Option<(bool, u8, Vec<u8>)>> {
        loop {
            let bytes = &self.input[self.consumed..];
            if bytes.len() >= 2 {
                let fin = bytes[0] & 0x80 != 0;
                let opcode = bytes[0] & 0x0f;
                let length = (bytes[1] & 0x7f) as usize;
                if bytes[0] & 0x70 != 0
                    || bytes[1] & 0x80 != 0
                    || opcode >= 8 && (!fin || length > 125)
                {
                    return Err("invalid CDP WebSocket frame".into());
                }
                let header = match length {
                    126 => 4,
                    127 => 10,
                    _ => 2,
                };
                if bytes.len() >= header {
                    let length = match header {
                        4 => u64::from(u16::from_be_bytes(bytes[2..4].try_into()?)),
                        10 => u64::from_be_bytes(bytes[2..10].try_into()?),
                        _ => length as u64,
                    };
                    if length > MAX_MESSAGE as u64
                        || header == 4 && length < 126
                        || header == 10 && length < 65536
                    {
                        return Err("invalid CDP WebSocket payload length".into());
                    }
                    let end = header + length as usize;
                    if bytes.len() >= end {
                        let payload = bytes[header..end].to_vec();
                        self.consumed += end;
                        return Ok(Some((fin, opcode, payload)));
                    }
                }
            }
            if self.consumed != 0 {
                self.input.drain(..self.consumed);
                self.consumed = 0;
            }
            match read_into(&mut self.socket, &mut self.input, deadline) {
                Ok(true) => {}
                Ok(false) => return Ok(None),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    self.closed = true;
                    return Ok(None);
                }
                Err(err) => return Err(err.into()),
            }
        }
    }

    fn read_json(&mut self, deadline: Instant) -> Result<Option<Value>> {
        while let Some((fin, opcode, data)) = self.frame(deadline)? {
            match opcode {
                0 if self.fragment.is_some() => {
                    let mut message = self.fragment.take().unwrap();
                    if message.len() + data.len() > MAX_MESSAGE {
                        return Err("CDP WebSocket message exceeds 16 MiB".into());
                    }
                    message.extend_from_slice(&data);
                    if fin {
                        return Ok(Some(serde_json::from_slice(&message)?));
                    }
                    self.fragment = Some(message);
                }
                1 if self.fragment.is_none() => {
                    if fin {
                        return Ok(Some(serde_json::from_slice(&data)?));
                    }
                    self.fragment = Some(data);
                }
                8 => {
                    let _ = self.send_frame(8, &data);
                    self.closed = true;
                    return Ok(None);
                }
                9 => self.send_frame(10, &data)?,
                10 => {}
                _ => return Err("unsupported CDP WebSocket frame".into()),
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        Ok(None)
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send_frame(
            1,
            &serde_json::to_vec(&json!({"id": id, "method": method, "params": params}))?,
        )?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let Some(message) = self.read_json(deadline)? else {
                break;
            };
            if message["id"].as_u64() == Some(id) {
                if let Some(error) = message.get("error") {
                    return Err(format!("CDP {method} failed: {}", error["message"]).into());
                }
                return Ok(message.get("result").cloned().unwrap_or(Value::Null));
            }
            if message.get("method").is_some() {
                if self.events.len() == 128 {
                    self.events.pop_front();
                }
                self.events.push_back(message);
            }
        }
        Err(format!("CDP {method} ended before its response").into())
    }

    fn poll_event(&mut self, timeout: Duration) -> Result<Option<Value>> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        let deadline = Instant::now() + timeout;
        while let Some(message) = self.read_json(deadline)? {
            if message.get("method").is_some() {
                return Ok(Some(message));
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        Ok(None)
    }
}

fn read_into(socket: &mut TcpStream, input: &mut Vec<u8>, deadline: Instant) -> io::Result<bool> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Ok(false);
    }
    socket.set_read_timeout(Some(remaining))?;
    let mut buffer = [0; 8192];
    match socket.read(&mut buffer) {
        Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
        Ok(count) => {
            input.extend_from_slice(&buffer[..count]);
            Ok(true)
        }
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            Ok(false)
        }
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Ok(true),
        Err(err) => Err(err),
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let a = part[0];
        let b = part.get(1).copied().unwrap_or(0);
        let c = part.get(2).copied().unwrap_or(0);
        out.push(ALPHABET[(a >> 2) as usize] as char);
        out.push(ALPHABET[((a & 3) << 4 | b >> 4) as usize] as char);
        out.push(if part.len() >= 2 {
            ALPHABET[((b & 15) << 2 | c >> 6) as usize] as char
        } else {
            '='
        });
        out.push(if part.len() == 3 {
            ALPHABET[(c & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn websocket_accept(key: &str) -> String {
    // RFC 6455 hashes the key and GUID with SHA-1. The 60-byte input always takes two blocks.
    let mut padded = [0u8; 128];
    padded[..24].copy_from_slice(key.as_bytes());
    padded[24..60].copy_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    padded[60] = 0x80;
    padded[120..].copy_from_slice(&480u64.to_be_bytes());
    let mut hash = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    for block in padded.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (index, word) in block.as_chunks::<4>().0.iter().enumerate() {
            words[index] = u32::from_be_bytes(*word);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = hash;
        for (index, word) in words.into_iter().enumerate() {
            let (mixed, constant) = match index {
                0..=19 => ((b & c) | (!b & d), 0x5a827999),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(mixed)
                .wrapping_add(e)
                .wrapping_add(constant)
                .wrapping_add(word);
            [a, b, c, d, e] = [next, a, b.rotate_left(30), c, d];
        }
        for (state, part) in hash.iter_mut().zip([a, b, c, d, e]) {
            *state = state.wrapping_add(part);
        }
    }
    base64(
        &hash
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect::<Vec<_>>(),
    )
}

struct BrowserProcess(Child);

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn sign_in_and_capture(
    start_url: &str,
    allowed_domains: &[String],
    capture_media: bool,
    cancel: CancelFlag,
) -> std::result::Result<BrowserCapture, String> {
    capture(start_url, allowed_domains, capture_media, &cancel).map_err(|e| e.to_string())
}

fn capture(
    start_url: &str,
    allowed_domains: &[String],
    capture_media: bool,
    cancel: &CancelFlag,
) -> Result<BrowserCapture> {
    static PROFILE_IN_USE: Mutex<()> = Mutex::new(());
    let start = web_url(start_url)?;
    if !start.username().is_empty() || start.password().is_some() {
        return Err("browser start URL cannot contain credentials".into());
    }
    let mut result = BrowserCapture {
        final_url: Some(start.to_string()),
        ..BrowserCapture::default()
    };
    if cancel.is_cancelled() {
        return Ok(result);
    }
    let _profile_lock = PROFILE_IN_USE
        .try_lock()
        .map_err(|_| "browser sign-in is already running")?;
    let browser = find_chromium().ok_or("Chromium browser not found")?;
    let profile = browser_profile_dir().ok_or("browser profile directory unavailable")?;
    fs::create_dir_all(&profile)?;
    let fallback_domains = [start.host_str().unwrap_or_default().to_owned()];
    let domains = if allowed_domains.is_empty() {
        &fallback_domains
    } else {
        allowed_domains
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    drop(listener);
    let mut profile_arg = std::ffi::OsString::from("--user-data-dir=");
    profile_arg.push(profile);
    let mut child = BrowserProcess(
        crate::tools::command(browser)
            .arg(format!("--remote-debugging-port={port}"))
            .arg("--remote-debugging-address=127.0.0.1")
            .arg(profile_arg)
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--new-window",
                start.as_str(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_millis(300))
        .build()?;
    let list_url = format!("http://127.0.0.1:{port}/json/list");
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut cdp = loop {
        if cancel.is_cancelled() || child.0.try_wait()?.is_some() {
            return Ok(result);
        }
        if Instant::now() >= deadline {
            return Err("Chromium debugging endpoint did not become available".into());
        }
        if let Ok(targets) = client
            .get(&list_url)
            .send()
            .and_then(|r| r.error_for_status()?.json::<Vec<Value>>())
            && let Some(endpoint) = targets
                .iter()
                .find(|target| target["type"] == "page")
                .and_then(|target| target["webSocketDebuggerUrl"].as_str())
        {
            break CdpClient::connect(endpoint, port)?;
        }
        thread::sleep(Duration::from_millis(100));
    };
    if let Err(err) = cdp.call("Network.enable", json!({})) {
        if cdp.closed || cancel.is_cancelled() || child.0.try_wait()?.is_some() {
            return Ok(result);
        }
        return Err(err);
    }
    if capture_media && !cancel.is_cancelled() {
        // Playback can start before the debug connection subscribes to network events.
        let _ = cdp.call("Page.reload", json!({}));
    }
    let mut refreshed = None;
    let mut requests = HashMap::new();
    while !cancel.is_cancelled() && !cdp.closed && child.0.try_wait()?.is_none() {
        if refreshed.is_none_or(|at: Instant| at.elapsed() >= Duration::from_secs(1)) {
            refresh_capture(&mut cdp, domains, &mut result);
            refreshed = Some(Instant::now());
        }
        if cdp.closed {
            break;
        }
        let Some(event) = cdp.poll_event(Duration::from_millis(250))? else {
            continue;
        };
        if !capture_media {
            continue;
        }
        let params = &event["params"];
        let id = params["requestId"].as_str().unwrap_or_default();
        if event["method"] == "Network.requestWillBeSent" {
            let request = &params["request"];
            if requests.len() >= 512 {
                requests.clear();
            }
            if let Ok(url) = web_url(request["url"].as_str().unwrap_or_default()) {
                requests.insert(
                    id.to_owned(),
                    (url.to_string(), safe_request_headers(&request["headers"])),
                );
            }
        } else if matches!(
            event["method"].as_str(),
            Some("Network.loadingFinished" | "Network.loadingFailed")
        ) {
            requests.remove(id);
        }
        if let Some(mut media) = sniff_cdp_network_event(&event) {
            if let Some((url, headers)) = requests.remove(id)
                && url == media.url
            {
                media.headers.extend(headers);
            }
            refresh_capture(&mut cdp, domains, &mut result);
            media.title.clone_from(&result.title);
            result.media.push(media);
            let _ = cdp.call("Browser.close", json!({}));
            let deadline = Instant::now() + Duration::from_millis(750);
            while !cancel.is_cancelled()
                && Instant::now() < deadline
                && child.0.try_wait()?.is_none()
            {
                thread::sleep(Duration::from_millis(25));
            }
            break;
        }
    }
    Ok(result)
}

fn refresh_capture(cdp: &mut CdpClient, domains: &[String], result: &mut BrowserCapture) {
    if let Ok(cookies) = cdp.call("Storage.getCookies", json!({})).or_else(|err| {
        if cdp.closed {
            Err(err)
        } else {
            cdp.call("Network.getAllCookies", json!({}))
        }
    }) {
        // Also the parent domain's: signing in at www.example.com sets .example.com cookies
        result.cookies = parse_cdp_cookies(&cookies);
        super::cookies::retain_scoped(&mut result.cookies, domains);
    }
    if !cdp.closed
        && let Ok(state) = cdp.call("Runtime.evaluate", json!({
            "expression": "({url: location.href, title: document.title})", "returnByValue": true,
        }))
    {
        let page = &state["result"]["value"];
        if let Some(url) = page["url"].as_str().and_then(|url| web_url(url).ok()) {
            result.final_url = Some(url.into());
        }
        if let Some(title) = page["title"].as_str().filter(|title| !title.trim().is_empty()) {
            result.title = Some(title.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_client_frame(socket: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut header = [0; 2];
        socket.read_exact(&mut header).unwrap();
        assert_eq!(header[0] & 0x80, 0x80);
        assert_eq!(header[1] & 0x80, 0x80);
        let length = match header[1] & 0x7f {
            126 => {
                let mut length = [0; 2];
                socket.read_exact(&mut length).unwrap();
                u16::from_be_bytes(length) as usize
            }
            127 => {
                let mut length = [0; 8];
                socket.read_exact(&mut length).unwrap();
                u64::from_be_bytes(length) as usize
            }
            length => usize::from(length),
        };
        let mut key = [0; 4];
        socket.read_exact(&mut key).unwrap();
        let mut payload = vec![0; length];
        socket.read_exact(&mut payload).unwrap();
        for (byte, mask) in payload.iter_mut().zip(key.iter().cycle()) {
            *byte ^= mask;
        }
        (header[0] & 0x0f, payload)
    }

    fn server_frame(socket: &mut TcpStream, opcode: u8, fin: bool, payload: &[u8]) {
        let mut frame = vec![if fin { 0x80 | opcode } else { opcode }];
        match payload.len() {
            0..=125 => frame.push(payload.len() as u8),
            126..=65535 => {
                frame.push(126);
                frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            }
            length => {
                frame.push(127);
                frame.extend_from_slice(&(length as u64).to_be_bytes());
            }
        }
        frame.extend_from_slice(payload);
        socket.write_all(&frame).unwrap();
    }

    #[test]
    fn negotiates_cdp_and_handles_ping_fragmentation_and_extended_lengths() {
        use std::io::{BufRead, BufReader};

        assert_eq!(
            websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut key = String::new();
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if let Some(value) = line.strip_prefix("Sec-WebSocket-Key: ") {
                    key = value.trim().to_owned();
                }
                if line == "\r\n" {
                    break;
                }
            }
            assert_eq!(key.len(), 24);
            write!(socket, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", websocket_accept(&key)).unwrap();

            let (opcode, payload) = read_client_frame(&mut socket);
            let call: Value = serde_json::from_slice(&payload).unwrap();
            assert_eq!(opcode, 1);
            assert_eq!(call["method"], "Network.enable");
            server_frame(&mut socket, 9, true, b"heartbeat");
            assert_eq!(read_client_frame(&mut socket), (10, b"heartbeat".to_vec()));
            let response = json!({"id": call["id"], "result": {}});
            server_frame(&mut socket, 1, true, response.to_string().as_bytes());

            let (_, payload) = read_client_frame(&mut socket);
            let call: Value = serde_json::from_slice(&payload).unwrap();
            assert_eq!(call["method"], "Storage.getCookies");
            let event = json!({"method":"Network.requestWillBeSent","params":{"request":{
                "url": format!("https://example.test/movie.m3u8?token={}", "x".repeat(140)),
                "headers": {"Referer":"https://example.test/","Authorization":"Bearer test","Cookie":"secret=1","Connection":"close"}
            }}});
            let event = event.to_string();
            server_frame(&mut socket, 1, false, &event.as_bytes()[..150]);
            server_frame(&mut socket, 0, true, &event.as_bytes()[150..]);
            let response = json!({"id":call["id"], "result":{"cookies":[
                {"name":"sid","value":"test","domain":".example.test","path":"/",
                    "secure":true,"httpOnly":true,"expires":4200000000.75},
                {"name":"session","value":"test","domain":"example.test","path":"/",
                    "session":true,"expires":-1},
                {"name":"partitioned","value":"test","domain":"example.test","path":"/",
                    "partitionKey":{"topLevelSite":"https://elsewhere.test"}}
            ]}});
            server_frame(&mut socket, 1, true, response.to_string().as_bytes());
            let large = json!({"method": "Test.large", "params": "x".repeat(66000)}).to_string();
            server_frame(&mut socket, 1, true, large.as_bytes());
            server_frame(&mut socket, 8, true, &1000u16.to_be_bytes());
            assert_eq!(
                read_client_frame(&mut socket),
                (8, 1000u16.to_be_bytes().to_vec())
            );
        });
        let mut cdp =
            CdpClient::connect(&format!("ws://127.0.0.1:{port}/devtools/page/1"), port).unwrap();
        cdp.call("Network.enable", json!({})).unwrap();
        let cookies = parse_cdp_cookies(&cdp.call("Storage.getCookies", json!({})).unwrap());
        assert_eq!(cookies.len(), 2);
        assert_eq!(cookies[0].expires, Some(4200000000));
        assert!(cookies[0].http_only && cookies[0].secure);
        assert_eq!(cookies[1].expires, None);
        let event = cdp.poll_event(Duration::from_secs(1)).unwrap().unwrap();
        let media = sniff_cdp_network_event(&event).unwrap();
        assert_eq!(media.kind, EngineKind::Hls);
        assert_eq!(media.headers.len(), 2);
        assert_eq!(media.headers["Authorization"], "Bearer test");
        assert_eq!(
            cdp.poll_event(Duration::from_secs(1)).unwrap().unwrap()["method"],
            "Test.large"
        );
        assert!(cdp.poll_event(Duration::from_secs(1)).unwrap().is_none());
        assert!(cdp.closed);
        server.join().unwrap();
    }

    #[test]
    fn rejects_non_loopback_endpoint_and_sniffs_response_mime_without_response_headers() {
        assert!(CdpClient::connect("ws://localhost:20000/devtools/page/1", 20000).is_err());
        assert!(CdpClient::connect("ws://127.0.0.1:20001/devtools/page/1", 20000).is_err());
        for (mime, kind) in [
            ("application/x-mpegurl; charset=utf-8", EngineKind::Hls),
            ("application/dash+xml", EngineKind::YtDlp),
            ("video/quicktime", EngineKind::Direct),
            ("application/pdf", EngineKind::Direct),
        ] {
            let event = json!({"method":"Network.responseReceived","params":{"response":{
                "url":"https://example.test/opaque","mimeType":mime,
                "headers":{"Authorization":"response-only"},
                "requestHeaders":{"Origin":"https://example.test","Host":"example.test"}
            }}});
            let media = sniff_cdp_network_event(&event).unwrap();
            assert_eq!(media.kind, kind);
            assert_eq!(
                media.headers,
                HashMap::from([("Origin".into(), "https://example.test".into())])
            );
        }
    }
}
