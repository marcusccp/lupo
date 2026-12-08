//! HTTP file probing and resumable byte-range downloads.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    thread,
};

use reqwest::{
    Method, StatusCode,
    blocking::{Client, Response},
    header::{self, HeaderMap},
};
use serde::Serialize;

use super::{
    CancelFlag, RequestAuth, Result, Transfer, checked_response, http_client_no_redirect, parallel,
    publish, resume_cache, safe_filename, send_with_auth, start_job, web_url, with_extension,
};
use crate::download::Shared;

const PART_SIZE: u64 = 10 * 1024 * 1024;
const PROBE_TIMEOUT: u64 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectProbe {
    pub final_url: String,
    pub filename: String,
    pub content_type: Option<String>,
    pub total_bytes: Option<u64>,
    pub accepts_ranges: bool,
}

struct Description {
    file: DirectProbe,
    validator: Option<String>,
    request_url: url::Url,
}

#[cfg(test)]
pub fn probe(url: &str, ip_version: &str) -> std::result::Result<DirectProbe, String> {
    probe_with_auth(url, ip_version, &RequestAuth::default())
}

pub fn probe_with_auth(
    url: &str,
    ip_version: &str,
    auth: &RequestAuth,
) -> std::result::Result<DirectProbe, String> {
    let client = http_client_no_redirect(PROBE_TIMEOUT, ip_version)?;
    describe(&client, url, auth)
        .map(|info| info.file)
        .map_err(|e| e.to_string())
}

fn describe(client: &Client, url: &str, auth: &RequestAuth) -> Result<Description> {
    let url = web_url(url)?;
    let mut headers = HeaderMap::from_iter([(
        header::ACCEPT_ENCODING,
        header::HeaderValue::from_static("identity"),
    )]);
    let head = send_with_auth(client, Method::HEAD, &url, auth, Some(&headers))
        .and_then(|(response, _)| checked_response(response));
    if let Ok(head) = &head
        && header_value(head.headers(), header::ACCEPT_RANGES).is_some()
        && length(head.headers()).is_some()
    {
        return Ok(description(head, None, true, url, auth));
    }

    headers.insert(header::RANGE, header::HeaderValue::from_static("bytes=0-0"));
    let response = send_with_auth(client, Method::GET, &url, auth, Some(&headers))
        .and_then(|(response, _)| checked_response(response));
    match response {
        Ok(response) => {
            if response.status() == StatusCode::PARTIAL_CONTENT
                && !matches!(range(response.headers()), Some((0, 0, _)))
            {
                return Err("invalid Content-Range in probe response".into());
            }
            Ok(description(&response, head.ok().as_ref(), false, url, auth))
        }
        Err(_) if head.is_ok() => Ok(description(&head?, None, true, url, auth)),
        Err(error) => Err(error),
    }
}

fn header_value(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

fn length(headers: &HeaderMap) -> Option<u64> {
    header_value(headers, header::CONTENT_LENGTH)?.parse().ok()
}

fn range(headers: &HeaderMap) -> Option<(u64, u64, u64)> {
    let (bounds, total) = header_value(headers, header::CONTENT_RANGE)?
        .strip_prefix("bytes ")?
        .split_once('/')?;
    let (first, last) = bounds.split_once('-')?;
    let (first, last, total) = (first.parse().ok()?, last.parse().ok()?, total.parse().ok()?);
    (first <= last && last < total).then_some((first, last, total))
}

fn description(
    response: &Response,
    head: Option<&Response>,
    from_head: bool,
    original_url: url::Url,
    auth: &RequestAuth,
) -> Description {
    let headers = response.headers();
    let status = response.status();
    let partial = status == StatusCode::PARTIAL_CONTENT;
    let get = |name: header::HeaderName| {
        header_value(headers, name.clone()).or_else(|| {
            header_value(
                head.filter(|head| head.url() == response.url())?.headers(),
                name,
            )
        })
    };
    let path_name = response
        .url()
        .path()
        .rsplit('/')
        .next()
        .map(percent_decoded)
        .unwrap_or_default();
    let filename = get(header::CONTENT_DISPOSITION)
        .and_then(disposition_filename)
        .map_or_else(
            || safe_filename(&path_name, "download"),
            |name| safe_filename(&name, &path_name),
        );
    Description {
        request_url: if auth.is_empty() {
            response.url().clone()
        } else {
            original_url
        },
        file: DirectProbe {
            final_url: response.url().as_str().into(),
            filename,
            content_type: get(header::CONTENT_TYPE).map(str::to_owned),
            total_bytes: if partial {
                range(headers).map(|(_, _, total)| total)
            } else {
                length(headers)
            },
            accepts_ranges: partial
                || (from_head
                    && get(header::ACCEPT_RANGES)
                        .is_some_and(|value| value.eq_ignore_ascii_case("bytes"))),
        },
        validator: get(header::ETAG)
            .filter(|e| e.starts_with('"'))
            .or_else(|| get(header::LAST_MODIFIED))
            .map(str::to_owned),
    }
}

fn disposition_filename(value: &str) -> Option<String> {
    use regex::Regex;
    use std::sync::LazyLock;

    static PARAM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i);\s*(filename\*?)\s*=\s*(?:"((?:\\.|[^"\\])*)"|([^;]*))"#).unwrap()
    });
    let mut plain = None;
    for c in PARAM.captures_iter(value) {
        if c[1].ends_with('*') {
            if let Some((encoding, rest)) = c.get(3).and_then(|v| v.as_str().split_once('\''))
                && encoding.eq_ignore_ascii_case("utf-8")
                && let Some((_, encoded)) = rest.split_once('\'')
            {
                return Some(percent_decoded(encoded.trim()));
            }
        } else if let Some(quoted) = c.get(2) {
            let mut decoded = String::new();
            let mut chars = quoted.as_str().chars();
            while let Some(ch) = chars.next() {
                decoded.push(if ch == '\\' {
                    chars.next().unwrap_or(ch)
                } else {
                    ch
                });
            }
            plain = Some(decoded);
        } else if let Some(unquoted) = c.get(3) {
            plain = Some(unquoted.as_str().trim().to_owned());
        }
    }
    plain
}

pub(super) fn percent_decoded(value: &str) -> String {
    let mut decoded = Vec::with_capacity(value.len());
    let mut bytes = value.as_bytes().iter();
    while let Some(&byte) = bytes.next() {
        let mut hex_byte = [0];
        if byte == b'%'
            && bytes
                .as_slice()
                .get(..2)
                .is_some_and(|pair| hex::decode_to_slice(pair, &mut hex_byte).is_ok())
        {
            decoded.push(hex_byte[0]);
            bytes.next();
            bytes.next();
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

pub fn looks_like_html(prefix: &[u8]) -> bool {
    let text = String::from_utf8_lossy(prefix);
    let start = text
        .trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
        .to_ascii_lowercase();
    [
        "<!doctype html",
        "<html",
        "<head",
        "<body",
        "<title",
        "<script",
        "<meta",
        "<!--",
    ]
    .iter()
    .any(|tag| start.starts_with(tag))
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn download(
    url: String,
    dir: PathBuf,
    temp: PathBuf,
    preferred_name: Option<String>,
    speed_limit: Option<u64>,
    fragments: usize,
    ip_version: &'static str,
    dedup: bool,
    overwrite_mode: &'static str,
    shared: Shared,
    cancel: CancelFlag,
) -> thread::JoinHandle<()> {
    download_with_auth(
        url,
        dir,
        temp,
        preferred_name,
        speed_limit,
        fragments,
        ip_version,
        dedup,
        overwrite_mode,
        RequestAuth::default(),
        shared,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn download_with_auth(
    url: String,
    dir: PathBuf,
    temp: PathBuf,
    preferred_name: Option<String>,
    speed_limit: Option<u64>,
    fragments: usize,
    ip_version: &'static str,
    dedup: bool,
    overwrite_mode: &'static str,
    auth: RequestAuth,
    shared: Shared,
    cancel: CancelFlag,
) -> thread::JoinHandle<()> {
    start_job(shared, cancel, temp, move |shared, cancel, temp| {
        let client = http_client_no_redirect(PROBE_TIMEOUT, ip_version)?;
        let info = describe(&client, &url, &auth)?;
        reject_html_type(info.file.content_type.as_deref())?;
        let filename = download_name(preferred_name.as_deref(), &info.file.filename);
        shared.lock().unwrap().title = filename.clone();
        cancel.check()?;

        let transfer = Transfer::new(shared, cancel, speed_limit);
        let cache = temp.join("direct");
        let count = if let Some(total) = info.file.total_bytes.filter(|&n| n >= PART_SIZE)
            && info.file.accepts_ranges
            && fragments > 1
        {
            setup_cache(&cache, &info, true)?;
            match download_ranges(&client, &info, total, &cache, fragments, &transfer, &auth) {
                Ok(count) => count,
                Err(e) if e.downcast_ref::<RangeRefused>().is_some() => {
                    setup_cache(&cache, &info, false)?;
                    download_single(&client, &info, &cache, &transfer, &auth)?;
                    1
                }
                Err(e) => return Err(e),
            }
        } else {
            setup_cache(&cache, &info, false)?;
            download_single(&client, &info, &cache, &transfer, &auth)?;
            1
        };

        let output = temp.join("output");
        fs::create_dir_all(&output)?;
        let file = output.join(filename);
        let size = assemble(&cache, &file, count, cancel)?;
        cancel.check()?;
        Ok((publish(&file, &dir, overwrite_mode, dedup)?, size))
    })
}

pub fn download_name(preferred: Option<&str>, fallback: &str) -> String {
    let Some(preferred) = preferred else {
        return fallback.into();
    };
    let name = safe_filename(preferred, fallback);
    let ext = Path::new(fallback)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| ext.len() <= 10 && ext.bytes().all(|c| c.is_ascii_alphanumeric()));
    match ext {
        Some(ext) if Path::new(&name).extension().is_none() => with_extension(
            &name,
            if fallback.ends_with(".tar.gz") {
                "tar.gz"
            } else {
                ext
            },
        ),
        _ => name,
    }
}

#[derive(Serialize)]
struct Manifest<'a> {
    url: &'a str,
    bytes: Option<u64>,
    validator: Option<&'a str>,
    ranged: bool,
}

fn setup_cache(cache: &Path, info: &Description, ranged: bool) -> Result<()> {
    let manifest = Manifest {
        url: &info.file.final_url,
        bytes: info.file.total_bytes,
        validator: info.validator.as_deref(),
        ranged,
    };
    Ok(resume_cache(cache, &serde_json::to_vec(&manifest)?)?)
}

#[derive(Debug)]
struct RangeRefused;
impl std::fmt::Display for RangeRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("server refused the byte range")
    }
}
impl std::error::Error for RangeRefused {}

fn part(cache: &Path, index: usize) -> PathBuf {
    cache.join(format!("part_{index:04}"))
}

fn part_index(name: &std::ffi::OsStr) -> Option<usize> {
    name.to_str()?.strip_prefix("part_")?.parse().ok()
}

fn response_validator(headers: &HeaderMap) -> Option<&str> {
    header_value(headers, header::ETAG)
        .filter(|e| e.starts_with('"'))
        .or_else(|| header_value(headers, header::LAST_MODIFIED))
}

fn complete(file: &Path, bytes: u64) -> bool {
    fs::metadata(file).is_ok_and(|m| m.is_file() && m.len() == bytes)
}

fn download_ranges(
    client: &Client,
    info: &Description,
    total: u64,
    cache: &Path,
    fragments: usize,
    transfer: &Transfer<'_>,
    auth: &RequestAuth,
) -> Result<usize> {
    let count = usize::try_from(total.div_ceil(PART_SIZE))?;
    let bounds = |index: usize| {
        let first = index as u64 * PART_SIZE;
        let bytes = PART_SIZE.min(total - first);
        (first, first + bytes - 1, bytes)
    };
    let resumed = fs::read_dir(cache)?
        .filter_map(|entry| part_index(&entry.ok()?.file_name()))
        .filter(|&index| index < count)
        .filter_map(|index| {
            let (_, _, bytes) = bounds(index);
            complete(&part(cache, index), bytes).then_some(bytes)
        })
        .sum();
    transfer.resumed(resumed, Some(total));

    parallel(count, fragments, |index| {
        transfer.cancel.check()?;
        let (first, last, bytes) = bounds(index);
        let path = part(cache, index);
        if complete(&path, bytes) {
            return Ok(());
        }
        let mut headers = HeaderMap::from_iter([
            (
                header::ACCEPT_ENCODING,
                header::HeaderValue::from_static("identity"),
            ),
            (
                header::RANGE,
                header::HeaderValue::from_str(&format!("bytes={first}-{last}"))?,
            ),
        ]);
        if let Some(validator) = &info.validator {
            headers.insert(header::IF_RANGE, header::HeaderValue::from_str(validator)?);
        }
        let (response, _) =
            send_with_auth(client, Method::GET, &info.request_url, auth, Some(&headers))?;
        if matches!(
            response.status(),
            StatusCode::OK | StatusCode::RANGE_NOT_SATISFIABLE
        ) {
            return Err(RangeRefused.into());
        }
        let response = super::checked_response(response)?;
        if response.status() != StatusCode::PARTIAL_CONTENT
            || range(response.headers()) != Some((first, last, total))
        {
            return Err(RangeRefused.into());
        }
        if response.url().as_str() != info.file.final_url
            || info
                .validator
                .as_deref()
                .zip(response_validator(response.headers()))
                .is_some_and(|(expected, actual)| expected != actual)
        {
            return Err(RangeRefused.into());
        }
        save_response(response, path, Some(bytes), first == 0, transfer)?;
        Ok(())
    })?;
    Ok(count)
}

fn download_single(
    client: &Client,
    info: &Description,
    cache: &Path,
    transfer: &Transfer<'_>,
    auth: &RequestAuth,
) -> Result<()> {
    transfer.cancel.check()?;
    let path = part(cache, 0);
    let bytes = info.file.total_bytes;
    if let Some(size) = bytes
        && complete(&path, size)
    {
        transfer.resumed(size, bytes);
        return Ok(());
    }
    let headers = HeaderMap::from_iter([(
        header::ACCEPT_ENCODING,
        header::HeaderValue::from_static("identity"),
    )]);
    let (response, _) =
        send_with_auth(client, Method::GET, &info.request_url, auth, Some(&headers))?;
    let response = checked_response(response)?;
    if response.status() == StatusCode::PARTIAL_CONTENT {
        return Err("server returned an unsolicited byte range".into());
    }
    // The server may have switched representations between probing and downloading.
    let bytes = length(response.headers());
    transfer.resumed(0, bytes);
    save_response(response, path, bytes, true, transfer)?;
    Ok(())
}

pub(super) fn reject_html_type(content_type: Option<&str>) -> Result<()> {
    if content_type.is_some_and(|mime| {
        matches!(
            mime.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "text/html" | "application/xhtml+xml"
        )
    }) {
        return Err("link returned a web page instead of a file".into());
    }
    Ok(())
}

fn save_response(
    mut response: Response,
    path: PathBuf,
    bytes: Option<u64>,
    sniff: bool,
    transfer: &Transfer<'_>,
) -> Result<u64> {
    reject_html_type(header_value(response.headers(), header::CONTENT_TYPE))?;
    let mut prefix = Vec::new();
    if sniff {
        (&mut response).take(512).read_to_end(&mut prefix)?;
        if looks_like_html(&prefix) {
            return Err("link returned a web page instead of a file".into());
        }
    }
    let partial = path.with_extension("partial");
    let written = transfer.copy(
        io::Cursor::new(prefix).chain(response),
        File::create(&partial)?,
        bytes,
    )?;
    if bytes.is_some_and(|bytes| bytes != written) {
        return Err("download ended before all bytes arrived".into());
    }
    fs::rename(partial, path)?;
    Ok(written)
}

fn assemble(cache: &Path, file: &Path, count: usize, cancel: &CancelFlag) -> Result<u64> {
    cancel.check()?;
    if count == 1 {
        let source = part(cache, 0);
        // A complete part can stay cached until publication succeeds.
        if file.exists() {
            fs::remove_file(file)?;
        }
        if fs::hard_link(&source, file).is_ok() {
            return Ok(fs::metadata(source)?.len());
        }
    }
    let mut output = File::create(file)?;
    let mut size = 0;
    for index in 0..count {
        let mut input = File::open(part(cache, index))?;
        loop {
            cancel.check()?;
            let n = io::copy(&mut (&mut input).take(1024 * 1024), &mut output)?;
            if n == 0 {
                break;
            }
            size += n;
        }
    }
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_redirects_and_resumes_only_missing_ranges() {
        use super::super::tests::{TestDir, TestServer, reply};
        use std::sync::{Arc, Mutex};

        let test = TestDir::new();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let total = PART_SIZE + 3;
        let server = TestServer::new(move |socket, request| {
            let line = request.lines().next().unwrap();
            let range = request
                .lines()
                .find_map(|line| line.strip_prefix("range: "))
                .unwrap_or("");
            seen.lock()
                .unwrap()
                .push((line.to_owned(), range.to_owned()));
            if line.contains("/redirect ") {
                reply(socket, "302 Found", "Location: /media.mp4\r\n", b"");
            } else if line.starts_with("HEAD ") {
                reply(socket, "405 Method Not Allowed", "", b"");
            } else if range == "bytes=0-0" {
                reply(
                    socket,
                    "206 Partial Content",
                    &format!(
                        "Content-Range: bytes 0-0/{total}\r\nContent-Disposition: attachment; filename*=UTF-8''clip%20one.mp4\r\nETag: \"v1\"\r\n"
                    ),
                    &[3],
                );
            } else {
                assert_eq!(range, format!("bytes={PART_SIZE}-{}", total - 1));
                assert!(request.contains("if-range: \"v1\""));
                reply(
                    socket,
                    "206 Partial Content",
                    &format!(
                        "Content-Range: bytes {PART_SIZE}-{}/{total}\r\nETag: \"v1\"\r\n",
                        total - 1
                    ),
                    &[4, 5, 6],
                );
            }
        });
        let url = server.url("/redirect");
        let info = describe(
            &http_client_no_redirect(5, "ipv4").unwrap(),
            &url,
            &RequestAuth::default(),
        )
        .unwrap();
        assert_eq!(info.file.final_url, server.url("/media.mp4"));
        assert_eq!(info.file.filename, "clip one.mp4");
        assert_eq!(info.file.total_bytes, Some(total));
        assert!(info.file.accepts_ranges);

        let temp = test.0.join("job");
        let cache = temp.join("direct");
        setup_cache(&cache, &info, true).unwrap();
        fs::write(part(&cache, 0), vec![3u8; PART_SIZE as usize]).unwrap();
        fs::write(part(&cache, 1), [0]).unwrap();
        let dest = test.0.join("download");
        let shared = Shared::default();
        download(
            url,
            dest.clone(),
            temp.clone(),
            None,
            None,
            4,
            "ipv4",
            false,
            "replace",
            shared.clone(),
            CancelFlag::default(),
        )
        .join()
        .unwrap();
        let job = shared.lock().unwrap();
        match &job.state {
            crate::download::State::Done(path) => assert_eq!(path, &dest.join("clip one.mp4")),
            crate::download::State::Failed(error) => panic!("{error}"),
            _ => panic!("download did not finish"),
        }
        assert_eq!(job.done, total as f64);
        assert!(!temp.exists());
        let data = fs::read(dest.join("clip one.mp4")).unwrap();
        assert!(data[..PART_SIZE as usize].iter().all(|&b| b == 3));
        assert_eq!(&data[PART_SIZE as usize..], &[4, 5, 6]);
        assert_eq!(
            requests
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, range)| range.starts_with(&format!("bytes={PART_SIZE}-")))
                .count(),
            1
        );
    }

    #[test]
    fn authenticates_the_probe_and_every_parallel_range() {
        use super::super::tests::{TestDir, TestServer, reply, test_auth};
        use std::sync::{Arc, Mutex};

        let test = TestDir::new();
        let chunks = Arc::new(Mutex::new(Vec::new()));
        let seen = chunks.clone();
        let total = PART_SIZE + 3;
        let server = TestServer::new(move |socket, request| {
            assert!(request.contains("authorization: Bearer loopback-test"));
            assert!(request.contains("cookie: sid=loopback"));
            if request.starts_with("HEAD ") {
                use std::io::Write;
                write!(socket, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\n\r\n").unwrap();
                return;
            }
            let bounds = request
                .lines()
                .find_map(|line| line.strip_prefix("range: bytes="))
                .unwrap();
            let (first, last) = bounds.split_once('-').unwrap();
            let (first, last) = (first.parse::<u64>().unwrap(), last.parse::<u64>().unwrap());
            seen.lock().unwrap().push((first, last));
            reply(
                socket,
                "206 Partial Content",
                &format!("Content-Range: bytes {first}-{last}/{total}\r\n"),
                &vec![7; (last - first + 1) as usize],
            );
        });
        let auth = test_auth("127.0.0.1");
        let url = server.url("/video.mp4");
        let info = probe_with_auth(&url, "ipv4", &auth).unwrap();
        assert!(info.accepts_ranges);
        assert_eq!(info.total_bytes, Some(total));
        let out = test.0.join("output");
        let shared = Shared::default();
        download_with_auth(
            url,
            out.clone(),
            test.0.join("job"),
            None,
            None,
            2,
            "ipv4",
            false,
            "replace",
            auth,
            shared.clone(),
            CancelFlag::default(),
        )
        .join()
        .unwrap();
        assert!(matches!(
            shared.lock().unwrap().state,
            crate::download::State::Done(_)
        ));
        assert_eq!(fs::metadata(out.join("video.mp4")).unwrap().len(), total);
        let mut chunks = chunks.lock().unwrap();
        chunks.sort_unstable();
        assert_eq!(*chunks, [(0, PART_SIZE - 1), (PART_SIZE, total - 1)]);
    }

    #[test]
    fn rejects_non_web_redirects() {
        use super::super::tests::{TestServer, reply};
        let server = TestServer::new(|socket, _| {
            reply(socket, "302 Found", "Location: file:///tmp/no.mp4\r\n", b"");
        });
        assert!(probe(&server.url("/video"), "ipv4").is_err());
    }

    #[test]
    fn recognizes_html_and_keeps_binary_formats() {
        for text in [
            "\u{feff} \n<!DOCTYPE HTML>error",
            "  <HtMl>Oops",
            "\n\t<TITLE>Error",
            "<!--cached-->",
        ] {
            assert!(looks_like_html(text.as_bytes()), "{text}");
        }
        for bytes in [
            b"\0\0\0\x18ftypmp42".as_slice(),
            b"%PDF-1.7",
            b"PK\x03\x04",
            b"\xff\xd8\xff\xe0",
            b"",
        ] {
            assert!(!looks_like_html(bytes));
        }
        crate::check::cases(100, |r| {
            let data = r.string(50);
            assert!(!looks_like_html(format!("\x01\0{data}").as_bytes()));
        });
    }

    #[test]
    fn decodes_content_disposition_and_url_names() {
        assert_eq!(
            disposition_filename(
                r#"attachment; filename="a;b.mp4"; filename*=UTF-8''caf%C3%A9.mp4"#
            )
            .as_deref(),
            Some("café.mp4")
        );
        assert_eq!(
            disposition_filename(r#"attachment; filename="a;b.mp4""#).as_deref(),
            Some("a;b.mp4")
        );
        assert_eq!(percent_decoded("%E6%97%A5+%25%%%2E"), "日+%%%.");
        assert_eq!(download_name(Some("my clip"), "video.mp4"), "my clip.mp4");
        assert_eq!(
            download_name(Some("backup"), "earlier.tar.gz"),
            "backup.tar.gz"
        );
    }
}
