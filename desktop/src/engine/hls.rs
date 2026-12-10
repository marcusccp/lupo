//! Native HLS playlist parsing and segment downloads. ffmpeg only sees local files.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::Duration,
};

use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use reqwest::{Method, StatusCode, blocking::Client, header};
use serde::Serialize;
use url::Url;

use super::{
    CancelFlag, EngineRequest, MEDIA_MAX, RequestAuth, Result, Transfer, checked_response,
    get_with_auth, http_client_no_redirect, parallel, publish, read_text, resolve, resume_cache,
    run_capped, send_with_auth, start_job, web_url, with_extension,
};

#[derive(Debug, Clone, PartialEq)]
pub struct HlsVariant {
    pub height: Option<u32>,
    pub bandwidth: Option<u64>,
    pub fps: Option<f64>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct HlsKey {
    pub method: String,
    pub uri: Option<String>,
    pub iv: Option<[u8; 16]>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HlsSegment {
    pub url: String,
    pub duration: f64,
    pub sequence: u64,
    pub key: Option<HlsKey>,
    pub map_uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedPlaylist {
    Master(Vec<HlsVariant>),
    Media {
        segments: Vec<HlsSegment>,
        total_duration: f64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
struct ByteRange {
    first: u64,
    last: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
struct InitMap {
    url: String,
    range: Option<ByteRange>,
    key: Option<HlsKey>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct SegmentDetails {
    range: Option<ByteRange>,
    init: Option<InitMap>,
    discontinuity: bool,
}

struct Playlist {
    public: ParsedPlaylist,
    details: Vec<SegmentDetails>,
    external_audio: HashMap<String, String>,
}

#[cfg(test)]
pub fn parse_m3u8(base_url: &str, body: &str) -> std::result::Result<ParsedPlaylist, String> {
    parse(base_url, body)
        .map(|playlist| playlist.public)
        .map_err(|e| e.to_string())
}

fn parse(base_url: &str, body: &str) -> Result<Playlist> {
    let base = web_url(base_url)?;
    let mut lines = body
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    if lines.next() != Some("#EXTM3U") {
        return Err("missing HLS playlist header".into());
    }
    let mut sequence = 0u64;
    let mut duration = None;
    let mut stream = None;
    let mut key = None;
    let mut init = None;
    let mut segment_range = None;
    let mut discontinuity = false;
    let mut details: Vec<SegmentDetails> = Vec::new();
    let mut segments: Vec<HlsSegment> = Vec::new();
    let mut variants = Vec::new();
    let mut audio_groups = Vec::new();
    let mut renditions = HashMap::<&str, (u8, Option<String>)>::new();

    for line in lines {
        if let Some(value) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            stream = Some(attributes(value));
        } else if let Some(value) = line.strip_prefix("#EXT-X-MEDIA:") {
            let attrs = attributes(value);
            if attrs.get("TYPE") == Some(&"AUDIO")
                && let Some(&group) = attrs.get("GROUP-ID")
            {
                let priority = if attrs.get("DEFAULT") == Some(&"YES") {
                    2
                } else {
                    u8::from(attrs.get("AUTOSELECT") == Some(&"YES"))
                };
                if renditions
                    .get(group)
                    .is_none_or(|&(rank, _)| priority > rank)
                {
                    let uri = attrs
                        .get("URI")
                        .map(|raw| resolve(&base, raw).map(Url::into))
                        .transpose()?;
                    renditions.insert(group, (priority, uri));
                }
            }
        } else if let Some(value) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            sequence = value.trim().parse()?;
        } else if let Some(value) = line.strip_prefix("#EXTINF:") {
            let value: f64 = value.split(',').next().unwrap_or_default().trim().parse()?;
            if !value.is_finite() || value < 0. {
                return Err("invalid HLS segment duration".into());
            }
            duration = Some(value);
        } else if let Some(value) = line.strip_prefix("#EXT-X-KEY:") {
            key = parse_key(&base, value)?;
        } else if let Some(value) = line.strip_prefix("#EXT-X-MAP:") {
            let attrs = attributes(value);
            let url = resolve(&base, attrs.get("URI").ok_or("HLS map has no URI")?)?.to_string();
            let previous = init
                .as_ref()
                .filter(|map: &&InitMap| map.url == url)
                .and_then(|map| map.range);
            let range = attrs
                .get("BYTERANGE")
                .map(|value| parse_range(value, previous))
                .transpose()?;
            init = Some(InitMap {
                url,
                range,
                key: key.clone(),
            });
        } else if let Some(value) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            segment_range = Some(value);
        } else if line == "#EXT-X-DISCONTINUITY" {
            discontinuity = true;
        } else if !line.starts_with('#') {
            let url = resolve(&base, line)?.to_string();
            if let Some(attrs) = stream.take() {
                let height = attrs
                    .get("RESOLUTION")
                    .and_then(|v| v.split_once('x')?.1.parse().ok());
                let bandwidth = attrs.get("BANDWIDTH").and_then(|v| v.parse().ok());
                let fps = attrs
                    .get("FRAME-RATE")
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|n| n.is_finite() && *n > 0.);
                if let Some(group) = attrs.get("AUDIO") {
                    audio_groups.push((*group, url.clone()));
                }
                variants.push(HlsVariant {
                    height,
                    bandwidth,
                    fps,
                    url,
                });
            } else {
                let duration = duration.take().ok_or("HLS segment is missing EXTINF")?;
                let previous = segments
                    .last()
                    .filter(|prev| prev.url == url)
                    .and_then(|_| details.last()?.range);
                let range = segment_range
                    .take()
                    .map(|value| parse_range(value, previous))
                    .transpose()?;
                details.push(SegmentDetails {
                    range,
                    init: init.clone(),
                    discontinuity,
                });
                discontinuity = false;
                segments.push(HlsSegment {
                    url,
                    duration,
                    sequence: sequence
                        .checked_add(segments.len() as u64)
                        .ok_or("HLS sequence overflow")?,
                    key: key.clone(),
                    map_uri: init.as_ref().map(|map| map.url.clone()),
                });
            }
        }
    }
    if stream.is_some() || duration.is_some() || segment_range.is_some() {
        return Err("HLS playlist ends before a URI".into());
    }
    if !variants.is_empty() {
        if !segments.is_empty() {
            return Err("HLS playlist mixes variants and segments".into());
        }
        let external_audio = audio_groups
            .into_iter()
            .filter_map(|(group, url)| Some((url, renditions.get(group)?.1.clone()?)))
            .collect();
        return Ok(Playlist {
            public: ParsedPlaylist::Master(variants),
            details,
            external_audio,
        });
    }
    if segments.is_empty() {
        return Err("HLS playlist contains no segments".into());
    }
    let total_duration: f64 = segments.iter().map(|segment| segment.duration).sum();
    if !total_duration.is_finite() {
        return Err("invalid HLS playlist duration".into());
    }
    Ok(Playlist {
        public: ParsedPlaylist::Media {
            segments,
            total_duration,
        },
        details,
        external_audio: HashMap::new(),
    })
}

fn attributes(mut text: &str) -> HashMap<&str, &str> {
    let mut result = HashMap::new();
    while let Some((key, value)) = text.split_once('=') {
        let (value, rest) = if let Some(quoted) = value.trim_start().strip_prefix('"') {
            let Some((value, rest)) = quoted.split_once('"') else {
                break;
            };
            (
                value,
                rest.trim_start().strip_prefix(',').unwrap_or_default(),
            )
        } else {
            value.split_once(',').unwrap_or((value, ""))
        };
        result.insert(key.trim(), value.trim());
        text = rest;
    }
    result
}

fn parse_range(text: &str, previous: Option<ByteRange>) -> Result<ByteRange> {
    let (len, start) = text
        .split_once('@')
        .map_or((text, None), |(len, start)| (len, Some(start)));
    let len: u64 = len.parse()?;
    let first = match start {
        Some(start) => start.parse()?,
        None => previous
            .and_then(|range| range.last.checked_add(1))
            .ok_or("HLS byte range has no offset")?,
    };
    let last = first
        .checked_add(len.checked_sub(1).ok_or("empty HLS byte range")?)
        .ok_or("HLS byte range overflow")?;
    Ok(ByteRange { first, last })
}

fn parse_key(base: &Url, value: &str) -> Result<Option<HlsKey>> {
    let attrs = attributes(value);
    let method = *attrs.get("METHOD").ok_or("HLS key has no method")?;
    if method == "NONE" {
        return Ok(None);
    }
    if method == "AES-128"
        && attrs
            .get("KEYFORMAT")
            .is_some_and(|format| *format != "identity")
    {
        return Err("unsupported HLS key format".into());
    }
    let uri = attrs
        .get("URI")
        .map(|uri| resolve(base, uri).map(Url::into))
        .transpose()?;
    if method == "AES-128" && uri.is_none() {
        return Err("AES-128 HLS key has no URI".into());
    }
    let iv = attrs.get("IV").map(|text| parse_iv(text)).transpose()?;
    Ok(Some(HlsKey {
        method: method.into(),
        uri,
        iv,
    }))
}

fn parse_iv(text: &str) -> Result<[u8; 16]> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .ok_or("invalid HLS IV")?;
    if digits.is_empty() || digits.len() > 32 {
        return Err("invalid HLS IV length".into());
    }
    let mut iv = [0; 16];
    hex::decode_to_slice(format!("{digits:0>32}"), &mut iv)?;
    Ok(iv)
}

#[cfg(test)]
pub fn decrypt_aes128_cbc(
    ciphertext: &[u8],
    key: &[u8; 16],
    iv: &[u8; 16],
) -> std::result::Result<Vec<u8>, String> {
    decrypt(ciphertext.to_vec(), key, iv)
}

fn decrypt(
    mut data: Vec<u8>,
    key: &[u8; 16],
    iv: &[u8; 16],
) -> std::result::Result<Vec<u8>, String> {
    let size = cbc::Decryptor::<aes::Aes128>::new(key.into(), iv.into())
        .decrypt_padded_mut::<Pkcs7>(&mut data)
        .map_err(|_| "invalid AES-128 HLS segment or padding".to_owned())?
        .len();
    data.truncate(size);
    Ok(data)
}

fn fetch_playlist(client: &Client, url: &str, auth: &RequestAuth) -> Result<(Url, Playlist)> {
    let response = get_with_auth(client, &web_url(url)?, auth)?;
    let url = response.url().clone();
    let playlist = parse(url.as_str(), &read_text(response)?)?;
    Ok((url, playlist))
}

pub fn lookup_with_auth(
    url: &str,
    ip_version: &str,
    auth: &RequestAuth,
) -> std::result::Result<ParsedPlaylist, String> {
    let client = http_client_no_redirect(30, ip_version)?;
    fetch_playlist(&client, url, auth)
        .map(|(_, playlist)| playlist.public)
        .map_err(|e| e.to_string())
}

fn choose_variant(variants: &[HlsVariant], height: Option<u32>) -> Option<&HlsVariant> {
    variants.iter().min_by_key(|variant| {
        let distance = height.map_or(0, |target| {
            variant.height.map_or(u32::MAX, |h| h.abs_diff(target))
        });
        (distance, std::cmp::Reverse(variant.bandwidth.unwrap_or(0)))
    })
}

fn select_media(
    client: &Client,
    url: &str,
    height: Option<u32>,
    audio_only: bool,
    cancel: &CancelFlag,
    auth: &RequestAuth,
) -> Result<(Url, Playlist, Option<String>)> {
    let mut next = url.to_owned();
    let mut seen = HashSet::new();
    let mut external_audio = None;
    for _ in 0..8 {
        cancel.check()?;
        if !seen.insert(next.clone()) {
            return Err("HLS variant playlists form a loop".into());
        }
        let (url, playlist) = fetch_playlist(client, &next, auth)?;
        match &playlist.public {
            ParsedPlaylist::Master(variants) => {
                let pick =
                    choose_variant(variants, height).ok_or("HLS playlist contains no variants")?;
                let audio = playlist.external_audio.get(&pick.url);
                if !audio_only && audio.is_some() {
                    external_audio = audio.cloned();
                }
                next = if audio_only {
                    audio.unwrap_or(&pick.url)
                } else {
                    &pick.url
                }
                .clone();
            }
            ParsedPlaylist::Media { .. } => return Ok((url, playlist, external_audio)),
        }
    }
    Err("too many nested HLS playlists".into())
}

pub fn download(
    req: EngineRequest,
    height: Option<u32>,
    format: &'static str,
    audio_only: bool,
    audio_bitrate: &'static str,
) -> thread::JoinHandle<()> {
    let EngineRequest { url, title_hint, dir, temp, speed_limit, fragments, ip_version, dedup, overwrite_mode, auth, shared, cancel } = req;
    start_job(shared, cancel, temp, move |shared, cancel, temp| {
        let target = Output::new(format, audio_only, audio_bitrate)?;
        let client = http_client_no_redirect(30, ip_version)?;
        let (media_url, playlist, external_audio) =
            select_media(&client, &url, height, audio_only, cancel, &auth)?;
        let title = super::safe_filename(
            &title_hint.unwrap_or_else(|| title_from_url(&url)),
            "stream",
        );
        shared.lock().unwrap().title = title.clone();
        let transfer = Transfer::new(shared, cancel, speed_limit);
        let cache = temp.join("hls");
        let local = stage_media(
            &client,
            &media_url,
            playlist,
            &cache.join("video"),
            fragments,
            &transfer,
            &auth,
        )?;
        let local = if let Some(audio) =
            external_audio.filter(|_| matches!(format, "mp4" | "mkv" | "webm"))
        {
            let (url, audio, _) = select_media(&client, &audio, None, true, cancel, &auth)?;
            stage_media(
                &client,
                &url,
                audio,
                &cache.join("audio"),
                fragments,
                &transfer,
                &auth,
            )?;
            let master = cache.join("local.m3u8");
            fs::write(
                &master,
                concat!(
                    "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"audio\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio/local.m3u8\"\n",
                    "#EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO=\"audio\"\nvideo/local.m3u8\n",
                ),
            )?;
            master
        } else {
            local
        };
        let output = temp.join("output");
        fs::create_dir_all(&output)?;
        let file = output.join(with_extension(&title, target.ext));
        {
            let mut progress = shared.lock().unwrap();
            (progress.speed, progress.eta) = (None, None);
        }
        remux(&local, &file, &target, cancel)?;
        let size = fs::metadata(&file)?.len();
        cancel.check()?;
        Ok((publish(&file, &dir, overwrite_mode, dedup)?, size))
    })
}

/// A name for a stream: its file name without ".m3u8". Most are called "master" or "index", so
/// those take the folder's name instead, or one video would replace the last.
pub fn title_from_url(url: &str) -> String {
    let Ok(url) = web_url(url) else {
        return "stream".into();
    };
    let mut parts = url
        .path()
        .rsplit('/')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let part = super::direct::percent_decoded(part);
            match part.rsplit_once('.') {
                Some((stem, ext)) if ext.eq_ignore_ascii_case("m3u8") => stem.to_owned(),
                _ => part,
            }
        });
    let generic = |part: &String| {
        ["master", "index", "playlist", "prog_index"]
            .iter()
            .any(|name| part.eq_ignore_ascii_case(name))
    };
    let name = parts.find(|part| !generic(part)).unwrap_or_default();
    super::safe_filename(&name, "stream")
}

fn stage_media(
    client: &Client,
    url: &Url,
    playlist: Playlist,
    cache: &Path,
    fragments: usize,
    transfer: &Transfer<'_>,
    auth: &RequestAuth,
) -> Result<PathBuf> {
    let ParsedPlaylist::Media {
        segments,
        total_duration,
    } = playlist.public
    else {
        return Err("HLS selection did not resolve to a media playlist".into());
    };
    {
        let mut progress = transfer.shared.lock().unwrap();
        progress.seconds = Some(progress.seconds.unwrap_or(0.).max(total_duration));
    }
    let details = playlist.details;
    resume_cache(cache, &resume_key(url, &segments, &details)?)?;
    download_playlist(
        client, cache, &segments, &details, fragments, transfer, auth,
    )
}

/// What makes saved pieces reusable: the playlist's and each piece's link without its query, plus
/// sequence numbers, byte ranges and keys. CDNs sign every fetch with a new "?token=", so the full
/// links would start each resume from zero.
fn resume_key(url: &Url, segments: &[HlsSegment], details: &[SegmentDetails]) -> Result<Vec<u8>> {
    let bare = |link: &str| link.split(['?', '#']).next().unwrap_or_default().to_owned();
    let pieces: Vec<_> = segments
        .iter()
        .zip(details)
        .map(|(segment, detail)| {
            let key = segment.key.as_ref().map(|k| (&k.method, k.uri.as_deref().map(bare), k.iv));
            let init = detail.init.as_ref().map(|init| (bare(&init.url), init.range));
            (bare(&segment.url), segment.sequence, detail.range, key, init)
        })
        .collect();
    Ok(serde_json::to_vec(&(bare(url.as_str()), pieces))?)
}

struct Piece<'a> {
    name: String,
    url: &'a str,
    range: Option<ByteRange>,
    key: Option<&'a HlsKey>,
    sequence: Option<u64>,
}

impl Piece<'_> {
    fn size(&self, dir: &Path) -> Option<u64> {
        let file = fs::metadata(dir.join(&self.name)).ok()?;
        let len = file.len();
        if !file.is_file() || len == 0 {
            return None;
        }
        if self.key.is_none()
            && self
                .range
                .is_some_and(|range| len != range.last - range.first + 1)
        {
            return None;
        }
        Some(len)
    }

    fn iv(&self) -> Result<[u8; 16]> {
        if let Some(iv) = self.key.and_then(|key| key.iv) {
            return Ok(iv);
        }
        let sequence = self
            .sequence
            .ok_or("encrypted HLS initialization map needs an explicit IV")?;
        Ok(u128::from(sequence).to_be_bytes())
    }
}

fn download_playlist(
    client: &Client,
    cache: &Path,
    segments: &[HlsSegment],
    details: &[SegmentDetails],
    fragments: usize,
    transfer: &Transfer<'_>,
    auth: &RequestAuth,
) -> Result<PathBuf> {
    let mut maps = HashMap::new();
    let mut pieces = Vec::new();
    let map_names: Vec<_> = details
        .iter()
        .map(|detail| {
            detail.init.as_ref().map(|init| {
                let next = maps.len();
                let index = *maps.entry(init).or_insert_with(|| {
                    pieces.push(Piece {
                        name: format!("init_{next:04}.mp4"),
                        url: &init.url,
                        range: init.range,
                        key: init.key.as_ref(),
                        sequence: None,
                    });
                    next
                });
                format!("init_{index:04}.mp4")
            })
        })
        .collect();
    let map_count = pieces.len();
    pieces.extend(
        segments
            .iter()
            .zip(details)
            .enumerate()
            .map(|(index, (segment, detail))| Piece {
                name: format!(
                    "segment_{index:04}.{}",
                    segment_ext(&segment.url, detail.init.is_some())
                ),
                url: &segment.url,
                range: detail.range,
                key: segment.key.as_ref(),
                sequence: Some(segment.sequence),
            }),
    );

    let mut keys = HashMap::<&str, [u8; 16]>::new();
    let mut completed = (0u64, 0usize);
    let mut pending = Vec::new();
    for piece in &pieces {
        if let Some(size) = piece.size(cache) {
            completed.0 += size;
            completed.1 += 1;
            continue;
        }
        if let Some(key) = piece.key {
            if key.method != "AES-128" {
                return Err(format!("unsupported HLS encryption method: {}", key.method).into());
            }
            piece.iv()?;
            let uri = key.uri.as_deref().ok_or("HLS key has no URI")?;
            if !keys.contains_key(uri) {
                transfer.cancel.check()?;
                let response = get_with_auth(client, &web_url(uri)?, auth)?;
                let mut bytes = Vec::new();
                response.take(17).read_to_end(&mut bytes)?;
                let key = bytes
                    .try_into()
                    .map_err(|_| "AES-128 HLS key must be 16 bytes")?;
                keys.insert(uri, key);
            }
        }
        pending.push(piece);
    }
    let previous = transfer.shared.lock().unwrap().done as u64;
    let estimate = |bytes: u64, count: usize| {
        (count > 0).then(|| previous + (bytes as f64 * pieces.len() as f64 / count as f64) as u64)
    };
    transfer.resumed(previous + completed.0, estimate(completed.0, completed.1));
    let completed = Mutex::new(completed);
    parallel(pending.len(), fragments, |index| {
        let piece = pending[index];
        let size = download_piece(client, cache, piece, &keys, transfer, auth)?;
        let mut completed = completed.lock().unwrap();
        completed.0 += size;
        completed.1 += 1;
        let mut p = transfer.shared.lock().unwrap();
        if let Some(total) = estimate(completed.0, completed.1) {
            let total = (total as f64).max(p.done);
            p.total = Some(total);
            p.eta = p.speed.map(|speed| (total - p.done) / speed);
        }
        Ok(())
    })?;

    let local = cache.join("local.m3u8");
    let mut playlist = File::create(&local)?;
    let max_duration = segments
        .iter()
        .map(|s| s.duration)
        .fold(1., f64::max)
        .ceil();
    writeln!(
        playlist,
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{max_duration:.0}\n#EXT-X-MEDIA-SEQUENCE:{}",
        segments[0].sequence
    )?;
    let mut previous_map = None;
    for (index, segment) in segments.iter().enumerate() {
        let map = map_names[index].as_deref();
        if details[index].discontinuity || (index > 0 && map != previous_map) {
            writeln!(playlist, "#EXT-X-DISCONTINUITY")?;
        }
        if let Some(map) = map
            && Some(map) != previous_map
        {
            writeln!(playlist, "#EXT-X-MAP:URI=\"{map}\"")?;
        }
        previous_map = map;
        writeln!(
            playlist,
            "#EXTINF:{:.9},\n{}",
            segment.duration,
            pieces[map_count + index].name
        )?;
    }
    writeln!(playlist, "#EXT-X-ENDLIST")?;
    Ok(local)
}

fn segment_ext(url: &str, fmp4: bool) -> &'static str {
    if fmp4 {
        return "m4s";
    }
    let path = url.split(['?', '#']).next().unwrap_or_default();
    match path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("aac") => "aac",
        Some("mp3") => "mp3",
        Some("ac3") => "ac3",
        Some("ec3") => "ec3",
        Some("vtt" | "webvtt") => "vtt",
        Some("mp4" | "m4s") => "m4s",
        _ => "ts",
    }
}

fn download_piece(
    client: &Client,
    cache: &Path,
    piece: &Piece<'_>,
    keys: &HashMap<&str, [u8; 16]>,
    transfer: &Transfer<'_>,
    auth: &RequestAuth,
) -> Result<u64> {
    transfer.cancel.check()?;
    let mut headers = header::HeaderMap::from_iter([(
        header::ACCEPT_ENCODING,
        header::HeaderValue::from_static("identity"),
    )]);
    if let Some(range) = piece.range {
        headers.insert(
            header::RANGE,
            header::HeaderValue::from_str(&format!("bytes={}-{}", range.first, range.last))?,
        );
    }
    let (response, _) = send_with_auth(
        client,
        Method::GET,
        &web_url(piece.url)?,
        auth,
        Some(&headers),
    )?;
    let mut response = checked_response(response)?;
    super::direct::reject_html_type(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
    )?;
    let size = if let Some(range) = piece.range {
        let bounds = format!("bytes {}-{}", range.first, range.last);
        let actual = response
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_once('/'))
            .map(|(range, _)| range);
        if response.status() != StatusCode::PARTIAL_CONTENT || actual != Some(bounds.as_str()) {
            return Err("invalid HLS segment byte range response".into());
        }
        Some(range.last - range.first + 1)
    } else {
        if response.status() == StatusCode::PARTIAL_CONTENT {
            return Err("unsolicited partial HLS segment".into());
        }
        response.content_length()
    };

    let path = cache.join(&piece.name);
    let partial = path.with_extension("part");
    let bytes = if let Some(key) = piece.key {
        let mut encrypted = Vec::new();
        // Held in memory to decrypt, so a piece with no stated length can't grow without end
        let bytes = transfer.copy(response, &mut encrypted, Some(size.unwrap_or(MEDIA_MAX).min(MEDIA_MAX)))?;
        let key = keys
            .get(key.uri.as_deref().ok_or("HLS key has no URI")?)
            .ok_or("HLS key was not downloaded")?;
        let plain = decrypt(encrypted, key, &piece.iv()?)?;
        if plain.is_empty() || super::direct::looks_like_html(&plain[..plain.len().min(512)]) {
            return Err("invalid decrypted HLS segment".into());
        }
        fs::write(&partial, plain)?;
        bytes
    } else {
        let mut prefix = Vec::new();
        (&mut response).take(512).read_to_end(&mut prefix)?;
        if super::direct::looks_like_html(&prefix) {
            return Err("HLS segment returned a web page".into());
        }
        transfer.copy(
            std::io::Cursor::new(prefix).chain(response),
            File::create(&partial)?,
            size,
        )?
    };
    if bytes == 0 || size.is_some_and(|size| size != bytes) {
        return Err("incomplete HLS segment".into());
    }
    fs::rename(partial, path)?;
    Ok(bytes)
}

struct Output {
    ext: &'static str,
    args: Vec<&'static str>,
    fallback: Option<Vec<&'static str>>,
    bitrate: Option<String>,
}

impl Output {
    fn new(format: &str, audio: bool, bitrate: &str) -> Result<Self> {
        if audio {
            let (ext, codec, lossy) = match format {
                "mp3" => ("mp3", "libmp3lame", true),
                "m4a" => ("m4a", "aac", true),
                "opus" => ("opus", "libopus", true),
                "ogg" => ("ogg", "libvorbis", true),
                "flac" => ("flac", "flac", false),
                "wav" => ("wav", "pcm_s16le", false),
                "original" => ("mka", "copy", false),
                other => crate::download::converted(other)
                    .map(|(ext, encoder)| (ext, encoder, false))
                    .ok_or("unsupported HLS audio format")?,
            };
            let bitrate = if lossy {
                let rate = bitrate
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (8..=512).contains(n))
                    .ok_or("invalid HLS audio bitrate")?;
                Some(format!("{rate}k"))
            } else {
                None
            };
            return Ok(Self {
                ext,
                args: vec!["-map", "0:a:0", "-c:a", codec],
                fallback: None,
                bitrate,
            });
        }
        let (ext, args, fallback) = match format {
            "mp4" => (
                "mp4",
                vec!["-c", "copy"],
                Some(vec!["-c:v", "libx264", "-c:a", "aac"]),
            ),
            "mkv" => ("mkv", vec!["-c", "copy"], None),
            "webm" => (
                "webm",
                vec!["-c", "copy"],
                Some(vec!["-c:v", "libvpx-vp9", "-c:a", "libopus"]),
            ),
            "gif" => (
                "gif",
                vec!["-an", "-vf", "fps=12,scale='min(480,iw)':-2:flags=lanczos"],
                None,
            ),
            "srt" => ("srt", vec!["-map", "0:s:0", "-c:s", "srt"], None),
            _ => return Err("unsupported HLS video format".into()),
        };
        Ok(Self {
            ext,
            args,
            fallback,
            bitrate: None,
        })
    }
}

fn remux(playlist: &Path, output: &Path, target: &Output, cancel: &CancelFlag) -> Result<()> {
    let mut log = Vec::new();
    let mut run = |args: &[&str]| -> Result<bool> {
        cancel.check()?;
        let mut cmd = crate::tools::ffmpeg();
        cmd.args([
            "-nostdin",
            "-y",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file",
            "-allowed_extensions",
            "ALL",
            "-i",
        ])
        .arg(playlist)
        .args(args);
        if let Some(bitrate) = &target.bitrate {
            cmd.args(["-b:a", bitrate]);
        }
        // ponytail: a remux longer than a day is killed; raise if people record day-long streams
        match run_capped(cmd.arg(output), Duration::from_secs(24 * 3600), 1 << 20, Some(cancel)) {
            Ok(ran) => {
                log = ran.stderr;
                Ok(ran.status.success())
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => cancel.check().map(|()| false),
            Err(e) => Err(e.into()),
        }
    };
    if run(&target.args)? {
        return Ok(());
    }
    if let Some(args) = &target.fallback
        && run(args)?
    {
        return Ok(());
    }
    // The converter's own words name it, so they go to the terminal and not to the screen
    eprintln!("remux: {}", String::from_utf8_lossy(&log));
    Err(crate::download::CONVERT_FAILED.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::Shared;
    use aes::cipher::BlockEncryptMut;

    #[test]
    fn names_streams_after_their_folder_when_the_file_name_says_nothing() {
        for (url, name) in [
            ("https://a.b/shows/Episode%201.m3u8?t=1", "Episode 1"),
            ("https://a.b/vod/abc123/master.m3u8", "abc123"),
            ("https://a.b/abc/playlist/index.m3u8", "abc"),
            ("https://a.b/master.m3u8", "stream"),
        ] {
            assert_eq!(title_from_url(url), name, "{url}");
        }
    }

    #[test]
    fn authenticates_master_media_audio_key_map_and_segments() {
        use super::super::tests::{TestDir, TestServer, reply, test_auth};
        use std::sync::Arc;

        let dir = TestDir::new();
        let job = dir.0.join("job");
        fs::create_dir(&job).unwrap();
        // Force publication to stop before ffmpeg so all network checks run without tools.
        fs::write(job.join("output"), b"blocked").unwrap();
        let key = [7; 16];
        let iv = [0; 16];
        let mut data = [0; 16];
        data[..4].copy_from_slice(b"data");
        let encrypted = cbc::Encryptor::<aes::Aes128>::new((&key).into(), (&iv).into())
            .encrypt_padded_mut::<Pkcs7>(&mut data, 4)
            .unwrap()
            .to_vec();
        let paths = Arc::new(Mutex::new(Vec::new()));
        let seen = paths.clone();
        let server = TestServer::new(move |socket, request| {
            assert!(request.contains("authorization: Bearer loopback-test"));
            assert!(request.contains("cookie: sid=loopback"));
            let path = request.split_whitespace().nth(1).unwrap();
            seen.lock().unwrap().push(path.to_owned());
            let body: &[u8] = match path {
                "/master.m3u8" => b"#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Audio\",DEFAULT=YES,URI=\"audio.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=10,AUDIO=\"a\"\nvideo.m3u8\n",
                "/video.m3u8" => b"#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:1,\nvideo.m4s\n#EXT-X-ENDLIST\n",
                "/audio.m3u8" => b"#EXTM3U\n#EXTINF:1,\naudio.aac\n#EXT-X-ENDLIST\n",
                "/key.bin" => &key,
                "/video.m4s" => &encrypted,
                "/init.mp4" => b"init",
                "/audio.aac" => b"audio",
                _ => panic!("unexpected path: {path}"),
            };
            reply(socket, "200 OK", "", body);
        });
        let url = server.url("/master.m3u8");
        let auth = test_auth("127.0.0.1");
        assert!(matches!(
            lookup_with_auth(&url, "ipv4", &auth).unwrap(),
            ParsedPlaylist::Master(_)
        ));
        let shared = Shared::default();
        let req = EngineRequest {
            url,
            dir: dir.0.join("dest"),
            temp: job.clone(),
            fragments: 3,
            ip_version: "ipv4",
            overwrite_mode: "replace",
            auth,
            shared: shared.clone(),
            ..Default::default()
        };
        download(req, None, "mp4", false, "128").join().unwrap();
        assert!(matches!(
            shared.lock().unwrap().state,
            crate::download::State::Failed(_)
        ));
        for (path, contents) in [
            ("hls/video/init_0000.mp4", b"init".as_slice()),
            ("hls/video/segment_0000.m4s", b"data"),
            ("hls/audio/segment_0000.aac", b"audio"),
        ] {
            assert_eq!(fs::read(job.join(path)).unwrap(), contents);
        }
        let mut paths = paths.lock().unwrap();
        paths.sort();
        assert_eq!(
            *paths,
            [
                "/audio.aac",
                "/audio.m3u8",
                "/init.mp4",
                "/key.bin",
                "/master.m3u8",
                "/master.m3u8",
                "/video.m3u8",
                "/video.m4s"
            ]
        );
    }

    #[test]
    #[ignore = "requires the local ffmpeg binary"]
    fn downloads_and_remuxes_encrypted_hls_with_separate_audio() {
        use super::super::tests::{TestDir, TestServer, reply, test_auth};
        use crate::download::State;

        let test = TestDir::new();
        let fixtures = test.0.join("fixtures");
        fs::create_dir(&fixtures).unwrap();
        for (kind, filter, codec) in [
            (
                "video",
                "color=c=blue:s=32x32:r=10",
                ["-c:v", "libx264", "-g", "3"],
            ),
            (
                "audio",
                "sine=frequency=1000:sample_rate=44100",
                ["-c:a", "aac", "-b:a", "64k"],
            ),
        ] {
            let status = crate::tools::ffmpeg()
                .current_dir(&fixtures)
                .args(["-loglevel", "error", "-f", "lavfi", "-i", filter, "-t", "1"])
                .args(codec)
                .args([
                    "-f",
                    "hls",
                    "-hls_time",
                    "0.3",
                    "-hls_segment_type",
                    "fmp4",
                    "-hls_playlist_type",
                    "vod",
                    "-hls_fmp4_init_filename",
                ])
                .arg(format!("{kind}_init.mp4"))
                .arg(format!("{kind}.m3u8"))
                .status()
                .unwrap();
            assert!(status.success());
        }
        let key = [7; 16];
        fs::write(fixtures.join("key.bin"), key).unwrap();
        let audio = fixtures.join("audio.m3u8");
        let body = fs::read_to_string(&audio).unwrap();
        let ParsedPlaylist::Media { segments, .. } =
            parse_m3u8("http://localhost/audio.m3u8", &body).unwrap()
        else {
            panic!("expected segments")
        };
        for segment in segments {
            let url = web_url(&segment.url).unwrap();
            let file = fixtures.join(url.path().trim_start_matches('/'));
            let mut data = fs::read(&file).unwrap();
            let length = data.len();
            data.resize(length + 16, 0);
            let iv = u128::from(segment.sequence).to_be_bytes();
            let encrypted = cbc::Encryptor::<aes::Aes128>::new((&key).into(), (&iv).into())
                .encrypt_padded_mut::<Pkcs7>(&mut data, length)
                .unwrap();
            fs::write(file, encrypted).unwrap();
        }
        let map_end = body.find("#EXTINF:").unwrap();
        fs::write(
            audio,
            format!(
                "{}#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n{}",
                &body[..map_end],
                &body[map_end..]
            ),
        )
        .unwrap();
        fs::write(fixtures.join("master.m3u8"), concat!(
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"English\",DEFAULT=YES,URI=\"audio.m3u8\"\n",
            "#EXT-X-STREAM-INF:BANDWIDTH=10000,AUDIO=\"audio\",RESOLUTION=32x32\nvideo.m3u8\n",
        )).unwrap();
        let server = TestServer::new(move |socket, headers| {
            assert!(headers.contains("authorization: Bearer loopback-test"));
            assert!(headers.contains("cookie: sid=loopback"));
            let path = headers
                .split_whitespace()
                .nth(1)
                .unwrap()
                .trim_start_matches('/');
            match fs::read(fixtures.join(path)) {
                Ok(data) => reply(socket, "200 OK", "", &data),
                Err(_) => reply(socket, "404 Not Found", "", b""),
            }
        });
        let dest = test.0.join("delivered");
        for (format, audio_only) in [("mp4", false), ("wav", true)] {
            let shared = Shared::default();
            let work = test.0.join(format!("job-{format}"));
            let req = EngineRequest {
                url: server.url("/master.m3u8"),
                title_hint: Some("master".into()),
                dir: dest.clone(),
                temp: work.clone(),
                fragments: 3,
                ip_version: "ipv4",
                overwrite_mode: "replace",
                auth: test_auth("127.0.0.1"),
                shared: shared.clone(),
                ..Default::default()
            };
            download(req, Some(32), format, audio_only, "128").join().unwrap();
            let progress = shared.lock().unwrap();
            let State::Done(file) = &progress.state else {
                if let State::Failed(error) = &progress.state {
                    panic!("{error} (ffmpeg's words are printed above)");
                }
                panic!("playlist did not finish")
            };
            assert!(progress.done > 0.);
            assert!(!work.exists());
            if audio_only {
                assert!(fs::read(file).unwrap().starts_with(b"RIFF"));
            } else {
                assert!(
                    crate::tools::ffmpeg()
                        .args(["-v", "error", "-i"])
                        .arg(file)
                        .args(["-map", "0:v:0", "-map", "0:a:0", "-f", "null", "-"])
                        .status()
                        .unwrap()
                        .success()
                );
            }
        }
    }

    #[test]
    fn parses_master_variants_and_selects_quality() {
        let body = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=1280x720,FRAME-RATE=29.97,CODECS=\"avc1.64001f,mp4a.40.2\"\n720/index.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080\n/high.m3u8";
        let ParsedPlaylist::Master(variants) =
            parse_m3u8("https://example.com/path/master.m3u8", body).unwrap()
        else {
            panic!("expected variants")
        };
        assert_eq!(variants[0].url, "https://example.com/path/720/index.m3u8");
        assert_eq!(variants[0].fps, Some(29.97));
        assert_eq!(choose_variant(&variants, None).unwrap().height, Some(1080));
        assert_eq!(
            choose_variant(&variants, Some(800)).unwrap().height,
            Some(720)
        );
        assert_eq!(
            choose_variant(&variants, Some(900)).unwrap().height,
            Some(1080)
        );
    }

    #[test]
    fn parses_segments_keys_maps_and_byte_ranges() {
        let body = "\u{feff}#EXTM3U\r\n#EXT-X-MEDIA-SEQUENCE:60\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-KEY:METHOD=AES-128,URI=\"/key?a=1,2\",IV=0xA1\n#EXTINF:3.50,title\n#EXT-X-BYTERANGE:50@0\nfile.m4s\n#EXT-X-DISCONTINUITY\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:4.25,\n#EXT-X-BYTERANGE:80\nfile.m4s\n#EXT-X-ENDLIST";
        let parsed = parse("https://example.com/path/index.m3u8", body).unwrap();
        let ParsedPlaylist::Media {
            segments,
            total_duration,
        } = parsed.public
        else {
            panic!("expected segments")
        };
        assert_eq!(total_duration, 7.75);
        assert_eq!(segments[0].sequence, 60);
        assert_eq!(segments[1].sequence, 61);
        assert_eq!(segments[0].url, "https://example.com/path/file.m4s");
        assert_eq!(
            segments[0].map_uri.as_deref(),
            Some("https://example.com/path/init.mp4")
        );
        assert_eq!(
            segments[0].key.as_ref().unwrap().uri.as_deref(),
            Some("https://example.com/key?a=1,2")
        );
        assert_eq!(segments[0].key.as_ref().unwrap().iv.unwrap()[15], 0xa1);
        assert!(segments[1].key.is_none());
        assert_eq!(
            parsed.details[1].range,
            Some(ByteRange {
                first: 50,
                last: 129
            })
        );
        assert!(parsed.details[1].discontinuity);
        assert!(parsed.details[0].init.as_ref().unwrap().key.is_none());
        assert!(
            parse_m3u8(
                "https://example.com/x",
                "#EXTM3U\n#EXTINF:1,\nfile:///tmp/segment.ts"
            )
            .is_err()
        );
        assert!(parse_m3u8("https://example.com/x", "<html>").is_err());
        assert!(parse_m3u8("https://example.com/x", "#EXTM3U\n#EXTINF:NaN,\nsegment.ts").is_err());
    }

    #[test]
    fn aes128_cbc_roundtrips_varying_payloads_and_ivs() {
        crate::check::cases(200, |r| {
            let key = std::array::from_fn(|_| r.next() as u8);
            let iv = std::array::from_fn(|_| r.next() as u8);
            let plaintext: Vec<u8> = (0..r.below(300)).map(|_| r.next() as u8).collect();
            let mut buffer = plaintext.clone();
            buffer.resize(plaintext.len() + 16, 0);
            let encrypted = cbc::Encryptor::<aes::Aes128>::new((&key).into(), (&iv).into())
                .encrypt_padded_mut::<Pkcs7>(&mut buffer, plaintext.len())
                .unwrap();
            assert_eq!(decrypt_aes128_cbc(encrypted, &key, &iv).unwrap(), plaintext);
            assert!(decrypt_aes128_cbc(&encrypted[..encrypted.len() - 1], &key, &iv).is_err());
        });
    }

    /// B-24, I-35: rotating "?token=" on every link keeps the saved pieces; a changed playlist
    /// starts over.
    #[test]
    fn resume_survives_rotating_link_tokens() {
        crate::check::cases(1000, |r| {
            let count = 1 + r.below(50);
            let key = r.coin();
            let playlist = |token: &str| {
                let mut body = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n");
                if key {
                    body.push_str(&format!("#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin{token}\"\n"));
                }
                for i in 0..count {
                    body.push_str(&format!("#EXTINF:4,\nseg{i}.ts{token}\n"));
                }
                body
            };
            let digest = |token: &str| {
                let url = format!("https://cdn.test/v/index.m3u8{token}");
                let parsed = parse(&url, &playlist(token)).unwrap();
                let ParsedPlaylist::Media { segments, .. } = parsed.public else { panic!("media") };
                resume_key(&web_url(&url).unwrap(), &segments, &parsed.details).unwrap()
            };
            let (a, b) = (format!("?token={}", r.below(1 << 20)), format!("?token={}&exp={}", r.below(1 << 20), r.below(99)));
            assert_eq!(digest(&a), digest(&b));
            assert_eq!(digest(""), digest(&a));
        });
        let one = |body: &str| {
            let parsed = parse("https://cdn.test/a.m3u8", body).unwrap();
            let ParsedPlaylist::Media { segments, .. } = parsed.public else { panic!("media") };
            resume_key(&web_url("https://cdn.test/a.m3u8").unwrap(), &segments, &parsed.details).unwrap()
        };
        assert_ne!(one("#EXTM3U\n#EXTINF:4,\na.ts\n"), one("#EXTM3U\n#EXTINF:4,\nb.ts\n"));
    }
}
