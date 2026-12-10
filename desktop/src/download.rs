//! Looks links up and downloads them: Lupo's own engines for streams, pictures and plain files,
//! the yt-dlp binary (like the web app's backend) for everything else.
//! Every value passed to yt-dlp comes from the fixed choice tables in settings.rs and main.rs.

use std::{
    fs,
    io::{BufRead, BufReader, Read},
    path::{Component, Path, PathBuf},
    process::{Child, Stdio},
    sync::{Arc, Mutex},
    thread,
};

use sha2::{Digest, Sha256};

use crate::engine::{self, CancelFlag, EngineKind, RequestAuth, browser, connector, cookies, dedup, deliver_file, direct, gallery_dl, hls, image};
use crate::settings::{Settings, subtitle_code};
use crate::tools::{command, ffmpeg, ytdlp};

const SPONSOR_CATEGORIES: &str = "sponsor,selfpromo,interaction";
// Single-pass EBU R128 loudness to streaming level (-14 LUFS)
const LOUDNORM: &str = "ExtractAudio:-af loudnorm=I=-14:TP=-1.5:LRA=11";
// At most 480 px wide (never scaled up), 12 fps, with a palette made from the clip itself; ffmpeg's
// default palette bands badly. Ordered dither and redrawing only what changed keep the file small.
// The quotes keep the comma in min() inside the scale filter (yt-dlp splits these args like a shell).
const GIF: &str = "VideoConvertor:-an -vf \"fps=12,scale='min(480,iw)':-2:flags=lanczos,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle\"";

/// Formats yt-dlp can't write: it saves lossless FLAC, then Lupo's ffmpeg converts it.
/// yt-dlp lists ALAC but drops its own "-acodec alac" and writes AAC. Format -> (extension, ffmpeg encoder).
pub fn converted(format: &str) -> Option<(&'static str, &'static str)> {
    match format {
        "alac" => Some(("m4a", "alac")),
        "wavpack" => Some(("wv", "wavpack")),
        "aiff" => Some(("aiff", "pcm_s16be")),
        _ => None,
    }
}

/// Subtitle tracks for an .srt download: the uploader's in that language, else the site's own captions.
/// Exact names only: "en.*" also matches YouTube's machine translations ("en-de"), one request each.
pub fn srt_langs(code: &str) -> String {
    let code = if code == "none" { "en" } else { code };
    let regional: &[&str] = match code {
        "en" => &["en-US", "en-GB"],
        "es" => &["es-419", "es-ES"],
        "pt" => &["pt-BR", "pt-PT"],
        "zh" => &["zh-Hans", "zh-Hant", "zh-CN", "zh-TW"],
        _ => &[],
    };
    let mut langs = vec![code.to_string(), format!("{code}-orig")];
    langs.extend(regional.iter().map(|l| l.to_string()));
    langs.join(",")
}

pub struct Request {
    pub url: String,
    pub audio: bool,
    /// None = best available
    pub height: Option<u32>,
    pub format: &'static str,
    pub dir: PathBuf,
    /// This download's own empty folder. yt-dlp writes only there: in the real folder it would take
    /// an earlier "x.mp4" or "x.m4a" as already downloaded, convert it to GIF or MP3, then delete it.
    /// Lupo moves the finished files over (see `deliver`).
    pub temp: PathBuf,
    /// The dialog's lookup, saved: yt-dlp then skips reading the page again (about 4x faster to start)
    pub info_json: Option<PathBuf>,
}

/// Same flags as build_command() in app.py, plus progress output for the list rows.
pub fn args(req: &Request, s: &Settings) -> Vec<String> {
    let name = match s.filename {
        "uploader - title" => "%(uploader).60B - %(title).150B",
        "date - title" => "%(upload_date>%Y-%m-%d)s - %(title).150B",
        "title [id]" => "%(title).150B [%(id)s]",
        _ => "%(title).150B",
    };
    let mut a: Vec<String> = [
        "--no-playlist",
        "--newline",
        "--progress",
        "--no-simulate",
        "--print",
        "before_dl:@t %(title)s",
        "--print",
        "before_dl:@u %(uploader)s",
        "--print",
        "before_dl:@d %(duration)s",
        "--print",
        "before_dl:@th %(thumbnail)s",
        "--print",
        "before_dl:@o %(filename)s",
        "--print",
        "before_dl:@l %(is_live)s",
        "--print",
        "after_move:@f %(filepath)s",
        "--progress-template",
        "download:@p %(progress.downloaded_bytes)s %(progress.total_bytes,progress.total_bytes_estimate)s %(progress.speed)s %(progress.eta)s",
    ]
    .map(String::from)
    .to_vec();
    a.extend(["-P".into(), req.temp.to_string_lossy().into_owned(), "-o".into(), format!("{name}.%(ext)s")]);

    if s.cookies_from != "none" {
        a.extend(["--cookies-from-browser".into(), s.cookies_from.into()]);
    }
    if let Some(rate) = s.speed_limit.strip_suffix(" MB/s") {
        a.extend(["--limit-rate".into(), format!("{rate}M")]);
    }
    if s.fragments != "1" {
        a.extend(["--concurrent-fragments".into(), s.fragments.into()]);
    }
    match s.ip_version {
        "ipv4" => a.push("--force-ipv4".into()),
        "ipv6" => a.push("--force-ipv6".into()),
        _ => {}
    }
    if s.file_date == "download time" {
        a.push("--no-mtime".into());
    }
    if s.write_thumbnail {
        a.extend(["--write-thumbnail".into(), "--convert-thumbnails".into(), "jpg".into()]);
    }
    if s.skip_duplicates
        && let Some(archive) = dedup::archive_path()
    {
        a.extend(["--download-archive".into(), archive.to_string_lossy().into_owned()]);
    }

    let final_ext = req.format;
    if req.audio {
        a.push("-x".into());
        if req.format != "original" {
            let target = match req.format {
                "ogg" => "vorbis",
                f if converted(f).is_some() => "flac",
                f => f,
            };
            a.extend(["--audio-format".into(), target.into()]);
            a.extend(["--audio-quality".into(), format!("{}K", s.audio_bitrate)]);
            // "original" copies the stream as-is, and ffmpeg can't filter a copied stream
            if s.loudnorm {
                a.extend(["--postprocessor-args".into(), LOUDNORM.into()]);
            }
        }
    } else if req.format == "srt" {
        a.extend(["--skip-download", "--write-subs", "--convert-subs", "srt", "--sub-langs"].map(String::from));
        match subtitle_code(s.subtitles) {
            // The uploader's tracks only: every YouTube caption track would be 100+ files
            "all" => a.push("all,-live_chat".into()),
            code => {
                a.push(srt_langs(code));
                a.push("--write-auto-subs".into());
            }
        }
    } else if req.format == "gif" {
        let h = req.height.unwrap_or(480).min(480);
        a.extend(["-f".into(), format!("bv*[height<={h}]/b[height<={h}]/bv*/b")]);
        a.extend(["--recode-video", "gif", "--postprocessor-args", GIF].map(String::from));
    } else {
        let res = req.height.map_or("res".into(), |h| format!("res:{h}"));
        let sort = if s.codec == "auto" {
            res
        } else {
            let (vcodec, acodec) = match s.codec {
                "h265" => ("h265", "aac"),
                "av1" => ("av01", "opus"),
                "vp9.2" => ("vp9.2", "opus"),
                "vp9" => ("vp9", "opus"),
                "vp8" => ("vp8", "opus"),
                "mpeg4" => ("mp4v", "aac"),
                "theora" => ("theora", "vorbis"),
                _ => ("h264", "aac"),
            };
            format!("{res},vcodec:{vcodec},acodec:{acodec}")
        };
        let merge = if req.format == "mkv" { "mkv".into() } else { format!("{}/mkv", req.format) };
        a.extend(["-S".into(), sort]);
        if s.mute_video {
            // The video stream alone; a site with only sound-and-video files gets its sound
            // track dropped by a copy pass (no re-encoding)
            let remux = if req.format == "webm" { "webm>webm/mkv".into() } else { req.format.to_string() };
            a.extend(["-f", "bv*/b", "--remux-video"].map(String::from));
            a.push(remux);
            a.extend(["--use-postprocessor", "FFmpegCopyStream", "--postprocessor-args", "CopyStream:-an"].map(String::from));
        } else {
            a.extend(["-f".into(), "bv*+ba/b".into()]);
            a.extend(["--merge-output-format".into(), merge]);
        }
        match subtitle_code(s.subtitles) {
            "none" => {}
            "all" => a.extend(["--embed-subs".into(), "--sub-langs".into(), "all,-live_chat".into()]),
            code => a.extend(["--embed-subs".into(), "--sub-langs".into(), format!("{code}.*,-live_chat")]),
        }
    }

    // A subtitle file or a GIF has nothing to tag, mark or embed
    let media = !matches!(final_ext, "srt" | "gif");
    match s.sponsorblock {
        _ if final_ext == "srt" => {}
        "remove" => a.extend(["--sponsorblock-remove".into(), SPONSOR_CATEGORIES.into()]),
        "mark as chapters" => a.extend(["--sponsorblock-mark".into(), SPONSOR_CATEGORIES.into()]),
        _ => {}
    }
    // wav can't hold chapters or cover art; webm can't hold cover art
    // Converted files keep the tags but not the chapters or cover art
    let kept = media && converted(final_ext).is_none();
    if (s.embed_chapters || s.sponsorblock == "mark as chapters") && kept && final_ext != "wav" {
        a.push("--embed-chapters".into());
    }
    if s.embed_metadata && media {
        a.push("--embed-metadata".into());
    }
    if s.embed_thumbnail && kept && !matches!(final_ext, "wav" | "webm") {
        a.push("--embed-thumbnail".into());
    }

    match &req.info_json {
        Some(path) => a.extend(["--load-info-json".into(), path.to_string_lossy().into_owned()]),
        None => a.extend(["--".into(), req.url.clone()]), // "--" stops a URL like "--exec ..." being read as an option
    }
    a
}

#[derive(Default)]
pub enum State {
    #[default]
    Queued,
    Running,
    Done(PathBuf),
    Failed(String),
    Stopped,
    /// Stopped with its partial files kept, so a restart continues them
    Paused,
    /// "skip duplicates" is on and this link was downloaded before
    Skipped,
}

#[derive(Default)]
pub struct Progress {
    pub title: String,
    pub uploader: String,
    pub seconds: Option<f64>,
    pub done: f64,
    pub total: Option<f64>,
    pub speed: Option<f64>,
    pub eta: Option<f64>,
    pub state: State,
    pub thumb: Option<PathBuf>,
    /// Where the finished video goes; an .srt download's file sits next to it
    pub planned: Option<PathBuf>,
    pub live: bool,
    /// What arrived is a picture, even if the row was added as something else
    pub photo: bool,
    /// Saved as a plain file: the row's kind comes from the finished file's name
    pub direct_file: bool,
}

pub type Shared = Arc<Mutex<Progress>>;

/// One running download, whichever engine does it.
#[derive(Default)]
pub struct Job {
    /// The yt-dlp process, while there is one
    child: Option<Child>,
    /// Tells the native engines to stop; also keeps a stopped job from starting yt-dlp
    cancel: CancelFlag,
    /// The thread doing the work (after `cancel`, the one removing the partial files)
    worker: Option<thread::JoinHandle<()>>,
}

pub type Handle = Arc<Mutex<Job>>;

/// Whether something may still be writing into this download's temp folder.
pub fn has_worker(handle: &Handle) -> bool {
    handle.lock().unwrap().worker.is_some()
}

/// What to download and where to.
#[derive(Clone)]
pub struct Task {
    pub engine: EngineKind,
    pub url: String,
    pub audio: bool,
    pub height: Option<u32>,
    /// Video or audio format
    pub format: &'static str,
    pub image_format: &'static str,
    /// File name for the native engines, when the link alone doesn't give a good one
    pub title_hint: Option<String>,
    /// yt-dlp's command line, see `args`
    pub args: Vec<String>,
    pub dir: PathBuf,
    pub temp: PathBuf,
    /// Sign-in headers and cookies for the native engines, each sent only to its allowed domains
    pub auth: RequestAuth,
    /// "replace", "keep both" or "skip" for a file already in `dir`
    pub overwrite_mode: &'static str,
}

const AUDIO_EXTS: [&str; 11] = ["mp3", "m4a", "flac", "wav", "ogg", "opus", "aiff", "aif", "wv", "aac", "m4b"];

/// The lowercased extension of a link's path or of a file name.
pub fn extension(link: &str) -> String {
    // Only a link has a query or fragment; "Song #1.mp3" is a whole name
    let path = if link.contains("://") { link.split(['?', '#']).next().unwrap_or_default() } else { link };
    let name = path.rsplit('/').next().unwrap_or_default();
    name.rsplit_once('.').map_or(String::new(), |(_, ext)| ext.to_ascii_lowercase())
}

pub fn is_audio_file(link: &str) -> bool {
    AUDIO_EXTS.contains(&extension(link).as_str())
}

/// A plain file is saved as it is. Taking the sound out of a video, or making a GIF or subtitle
/// file from it, still goes through yt-dlp.
/// A raw stream has no subtitle track and makes a plain GIF, so those go through yt-dlp too.
fn adjusted(engine: EngineKind, url: &str, audio: bool, format: &str) -> EngineKind {
    let made_by_ytdlp = !audio && matches!(format, "gif" | "srt");
    match engine {
        EngineKind::Direct if made_by_ytdlp || audio && !is_audio_file(url) => EngineKind::YtDlp,
        EngineKind::Hls if made_by_ytdlp => EngineKind::YtDlp,
        _ => engine,
    }
}

/// Which engine downloads a pasted link.
pub fn engine_for(url: &str, audio: bool, format: &str) -> EngineKind {
    adjusted(engine::classify_url(url), url, audio, format)
}

pub(crate) const MISSING: &str = "couldn't start the downloader. check your internet connection and restart lupo";
pub(crate) const CONVERT_FAILED: &str = "couldn't convert the file";
pub(crate) const SAVE_FAILED: &str = "couldn't save the file in the download folder";
pub(crate) const NO_SUBTITLES: &str = "this video has no subtitles in that language";
const WEB_PAGE: &str = "link returned a web page instead of a file";
const UNTYPED_FILE: &str = "link returned no content type";
const NO_PHOTOS: &str = "no photos found";
const REFUSED: &str = "the site refused the download";
const UNREACHABLE: &str = "couldn't reach the site. check your internet connection";
const BAD_STREAM: &str = "this stream can't be downloaded";
const FAILED: &str = "download failed";
const NEEDS_SIGN_IN: &str = "this link needs a sign-in";
/// Everything `friendly_native` can say, for the translation test.
#[cfg(test)]
pub(crate) const NATIVE_ERRORS: [&str; 9] = [SAVE_FAILED, CONVERT_FAILED, WEB_PAGE, NO_PHOTOS, REFUSED, UNREACHABLE, BAD_STREAM, FAILED, NEEDS_SIGN_IN];

/// The native engines' errors, reworded: only these fixed lines reach the screen.
pub fn friendly_native(error: &str) -> String {
    if mentions_internal_program(error) {
        return FAILED.into();
    }
    let has = |parts: &[&str]| parts.iter().any(|part| error.contains(part));
    if error == SAVE_FAILED || has(&["No space left", "Permission denied"]) {
        SAVE_FAILED
    } else if error == CONVERT_FAILED {
        CONVERT_FAILED
    } else if has(&["web page"]) {
        WEB_PAGE
    } else if has(&["no photos found", "did not contain"]) {
        NO_PHOTOS
    } else if has(&["401 Unauthorized", "403 Forbidden"]) || connector::is_auth_error(error) {
        NEEDS_SIGN_IN
    } else if has(&["HTTP status", "HTTP request returned", "redirect"]) {
        REFUSED
    } else if has(&["error sending request", "error decoding", "request or response body", "timed out", "ended before", "incomplete"]) {
        UNREACHABLE
    } else if has(&["HLS"]) {
        BAD_STREAM
    } else {
        FAILED
    }
    .into()
}

/// The settings a worker needs after the click that started it.
#[derive(Clone, Copy)]
struct Options {
    speed_limit: Option<u64>,
    fragments: usize,
    ip_version: &'static str,
    cookies_from: &'static str,
    audio_bitrate: &'static str,
    keep_awake: bool,
    skip_duplicates: bool,
    dedup: bool,
    gallery_limit: usize,
}

/// Starts a download on its own thread and keeps `shared` up to date. `previous` is the same
/// row's last run: it must have let go of the temp folder before this one writes there.
pub fn start_job(task: Task, s: &Settings, shared: Shared, previous: Option<Handle>) -> Handle {
    let options = Options {
        speed_limit: engine::speed_limit_bytes(s.speed_limit),
        fragments: engine::fragments_count(s.fragments),
        ip_version: s.ip_version,
        cookies_from: s.cookies_from,
        audio_bitrate: s.audio_bitrate,
        keep_awake: s.keep_awake,
        skip_duplicates: s.skip_duplicates,
        dedup: s.deduplicate_files,
        gallery_limit: s.gallery_items(),
    };
    let handle: Handle = Arc::default();
    shared.lock().unwrap().state = State::Running;
    let job = handle.clone();
    let worker = thread::spawn(move || {
        if let Some(old) = previous.and_then(|p| p.lock().unwrap().worker.take()) {
            let _ = old.join();
        }
        run(task, options, &shared, &job);
    });
    handle.lock().unwrap().worker = Some(worker);
    handle
}

/// Whether a job's `next` state replaces `current` when it ends. A delivered file is Done whatever
/// was clicked meanwhile; anything else leaves a paused or stopped row as the user left it.
pub(crate) fn replaces(current: &State, next: &State) -> bool {
    matches!(next, State::Done(_)) || !matches!(current, State::Stopped | State::Paused)
}

/// The last word on a job.
fn finish(shared: &Shared, state: State) {
    let mut p = shared.lock().unwrap();
    (p.speed, p.eta) = (None, None);
    if replaces(&p.state, &state) {
        if let State::Done(file) = &state {
            p.total = fs::metadata(file).ok().map(|m| m.len() as f64);
        }
        p.state = state;
    }
}

fn run(mut task: Task, o: Options, shared: &Shared, handle: &Handle) {
    let cancel = handle.lock().unwrap().cancel.clone();
    if cancel.is_cancelled() {
        return;
    }
    // yt-dlp keeps its own record (--download-archive); the native engines record the link
    let archive = o.skip_duplicates.then(dedup::archive_path).flatten();
    let url = task.url.clone();
    let recorded = || archive.as_ref().and_then(|p| dedup::Archive::open(p).ok()).is_some_and(|a| a.contains_url(&url));
    if task.engine != EngineKind::YtDlp && recorded() {
        return finish(shared, State::Skipped);
    }
    let mut engine = task.engine;
    let mut media = task.url.clone();
    if engine == EngineKind::Connector {
        match resolve_connector(&task.url, o.ip_version, o.cookies_from) {
            Ok(found) => {
                engine = adjusted(found.kind, &found.media_url, task.audio, task.format);
                media = found.media_url;
                task.auth = found.auth;
                task.title_hint.get_or_insert(found.title);
                // A connector download is never from a saved lookup, so the link is the last argument
                if let Some(last) = task.args.last_mut() {
                    last.clone_from(&media);
                }
            }
            Err(error) => return finish(shared, State::Failed(friendly_native(&error))),
        }
    }
    let mut pictures = None;
    // Smart mode skipped lookup. Social posts can also turn out to contain a video.
    let lookup_images = engine == EngineKind::Image && (task.title_hint.is_none() || is_social(&media));
    if lookup_images {
        match extract_images(&media, o.cookies_from, o.ip_version, o.gallery_limit, &task.auth) {
            Ok((collection, auth, _)) => {
                pictures = Some(collection);
                task.auth = auth;
            }
            // A page, not a picture file (a video pin or post): the video reader gets a try
            Err(_) if !image::is_direct_image_url(&media) => engine = EngineKind::YtDlp,
            Err(error) => return finish(shared, State::Failed(friendly_native(&error))),
        }
    }
    if let Some(parent) = archive.as_ref().and_then(|p| p.parent()) {
        let _ = fs::create_dir_all(parent);
    }
    if engine == EngineKind::YtDlp {
        let (state, fallback) = run_ytdlp(&task, o, shared, handle);
        let other = (fallback && !task.audio && !cancel.is_cancelled())
            .then(|| self::fallback(&media, o.cookies_from, o.ip_version, o.gallery_limit, &task.auth, !lookup_images))
            .flatten();
        (engine, task.auth) = match other {
            Some(Fetched::DirectFile(file)) => (EngineKind::Direct, file.auth),
            Some(Fetched::Image(image)) => {
                let auth = image.auth.clone();
                pictures = Some(image::ImageCollection {
                    title: image.title.clone(),
                    uploader: image.uploader.clone(),
                    items: vec![image.into_item()],
                });
                (EngineKind::Image, auth)
            }
            Some(Fetched::Gallery(gallery)) => {
                pictures = Some(image::ImageCollection {
                    title: gallery.title,
                    uploader: gallery.uploader,
                    items: gallery.items.into_iter().map(ImageInfo::into_item).collect(),
                });
                (EngineKind::Image, gallery.auth)
            }
            _ => return finish(shared, state),
        };
        // yt-dlp's record doesn't know about what the native engines saved
        if recorded() {
            return finish(shared, State::Skipped);
        }
    }
    run_native(engine, media, pictures, &task, o, shared, cancel);
    if let (Some(path), State::Done(_)) = (archive, &shared.lock().unwrap().state)
        && let Ok(mut archive) = dedup::Archive::open(path)
    {
        let _ = archive.record_url(&task.url);
    }
}

fn run_native(engine: EngineKind, url: String, pictures: Option<image::ImageCollection>, task: &Task, o: Options, shared: &Shared, cancel: CancelFlag) {
    {
        let mut p = shared.lock().unwrap();
        p.photo = engine == EngineKind::Image;
        p.direct_file = engine == EngineKind::Direct;
    }
    #[cfg(target_os = "macos")]
    let awake = o.keep_awake.then(|| command("caffeinate").args(["-i", "-w", &std::process::id().to_string()]).spawn().ok()).flatten();
    #[cfg(not(target_os = "macos"))]
    let _ = o.keep_awake;
    let req = engine::EngineRequest {
        url,
        title_hint: task.title_hint.clone(),
        dir: task.dir.clone(),
        temp: task.temp.clone(),
        speed_limit: o.speed_limit,
        fragments: o.fragments,
        ip_version: o.ip_version,
        dedup: o.dedup,
        overwrite_mode: task.overwrite_mode,
        auth: task.auth.clone(),
        shared: shared.clone(),
        cancel,
    };
    let worker = match engine {
        EngineKind::Hls => hls::download(req, task.height, task.format, task.audio, o.audio_bitrate),
        EngineKind::Image => image::download(req, pictures, task.image_format),
        _ => direct::download(req),
    };
    if worker.join().is_err() {
        finish(shared, State::Failed(FAILED.into()));
    }
    #[cfg(target_os = "macos")]
    if let Some(mut awake) = awake {
        let _ = awake.kill();
        let _ = awake.wait();
    }
}

/// Runs yt-dlp into the task's temp folder, then moves the finished files to `dir`. Returns how it
/// ended, and whether the link may hold something the native engines can take instead.
fn run_ytdlp(task: &Task, o: Options, shared: &Shared, handle: &Handle) -> (State, bool) {
    let format = task.format;
    let (out, err) = {
        // Spawned under the lock, so a stop can't slip between the check and the process
        let mut job = handle.lock().unwrap();
        if job.cancel.is_cancelled() {
            return (State::Stopped, false);
        }
        let mut child = match ytdlp().args(&task.args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
            Ok(child) => child,
            Err(_) => return (State::Failed(MISSING.into()), false),
        };
        #[cfg(target_os = "macos")]
        if o.keep_awake {
            // caffeinate exits on its own when yt-dlp does
            let _ = command("caffeinate").args(["-i", "-w", &child.id().to_string()]).spawn();
        }
        let pipes = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        job.child = Some(child);
        pipes
    };
    let stderr = thread::spawn(move || {
        let mut bytes = Vec::new();
        BufReader::new(err).read_to_end(&mut bytes).ok();
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let mut file = None;
    let mut started = false;
    for line in output_lines(out) {
        let line = line.as_str();
        let mut p = shared.lock().unwrap();
        let num = |v: &str| v.parse::<f64>().ok();
        if let Some(v) = line.strip_prefix("@t ") {
            p.title = v.into();
            started = true;
        } else if let Some(v) = line.strip_prefix("@u ") {
            p.uploader = if v == "NA" { String::new() } else { v.into() };
        } else if let Some(v) = line.strip_prefix("@d ") {
            p.seconds = num(v);
        } else if let Some(url) = line.strip_prefix("@th ") {
            let (url, shared) = (url.to_string(), shared.clone());
            thread::spawn(move || {
                if let Some(path) = thumbnail(&url) {
                    shared.lock().unwrap().thumb = Some(path);
                }
            });
        } else if let Some(v) = line.strip_prefix("@o ") {
            p.planned = inside(&task.temp, v);
        } else if let Some(v) = line.strip_prefix("@l ") {
            p.live = v == "True";
        } else if let Some(v) = line.strip_prefix("@f ") {
            file = inside(&task.temp, v);
        } else if let Some(v) = line.strip_prefix("@p ") {
            let f: Vec<_> = v.split_whitespace().map(num).collect();
            if let [done, total, speed, eta] = f[..] {
                (p.done, p.total, p.speed, p.eta) = (done.unwrap_or(0.), total, speed, eta);
            }
        }
    }
    let ok = handle.lock().unwrap().child.as_mut().and_then(|c| c.wait().ok()).is_some_and(|s| s.success());
    let errors = stderr.join().unwrap_or_default();
    // An archived video is skipped without a word: success, and not even its title
    if ok && !started && file.is_none() && task.args.iter().any(|a| a == "--download-archive") {
        return (State::Skipped, false);
    }
    // yt-dlp prints no final path when it skips the video; the .srt sits next to where the video would be
    if ok && format == "srt" {
        file = shared.lock().unwrap().planned.as_deref().and_then(subtitle_file);
    }
    // Exited fine with no video (a photos-only post): the native engines may still find something
    if ok && file.is_none() && format != "srt" {
        return (State::Failed(friendly(&errors)), true);
    }
    let mut failure = None;
    if let (true, Some(path), Some((ext, encoder))) = (ok, &file, converted(format)) {
        file = convert(path, ext, encoder);
        failure = file.is_none().then_some(CONVERT_FAILED);
    }
    if ok && format == "srt" && file.is_none() {
        failure = Some(NO_SUBTITLES);
    }
    if let (true, None, Some(path)) = (ok, failure, &file) {
        file = deliver(path, &task.dir, task.overwrite_mode);
        failure = file.is_none().then_some(SAVE_FAILED);
    }
    match (failure, ok, file) {
        (Some(failure), ..) => (State::Failed(failure.into()), false),
        (None, true, Some(file)) => {
            if o.dedup {
                dedup::share_space(&file);
            }
            (State::Done(file), false)
        }
        _ => (State::Failed(friendly(&errors)), no_video(&errors)),
    }
}

/// yt-dlp's output lines. Lossy, not lines(): a byte that isn't UTF-8 must not stop the reading.
/// That closes the pipe, and yt-dlp's next print fails the download ("[Errno 22]" on Windows).
fn output_lines(out: impl Read) -> impl Iterator<Item = String> {
    BufReader::new(out)
        .split(b'\n')
        .map_while(Result::ok)
        .map(|line| String::from_utf8_lossy(&line).trim_end_matches('\r').to_owned())
}

/// A path yt-dlp printed, if it is inside this download's temp folder. A title can hold a newline
/// and so print a line of its own, such as "@f /etc/x": nothing outside is ever moved or read.
fn inside(temp: &Path, printed: &str) -> Option<PathBuf> {
    let path = PathBuf::from(printed);
    (path.starts_with(temp) && path != temp && !path.components().any(|c| c == Component::ParentDir)).then_some(path)
}

/// yt-dlp read the link and found no video in it.
fn no_video(stderr: &str) -> bool {
    ["Unsupported URL", "There is no video in this post", "No video formats found"].iter().any(|m| stderr.contains(m))
}

/// The newest "<video name>.<lang>.srt" next to `planned` ("<video name>.mp4").
fn subtitle_file(planned: &Path) -> Option<PathBuf> {
    let stem = format!("{}.", planned.file_stem()?.to_str()?);
    fs::read_dir(planned.parent()?)
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(&stem) && n.ends_with(".srt")))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

/// Moves the finished file, then everything else the download left in its temp folder (a thumbnail
/// or another subtitle file) into `dir`, and removes the folder. `mode` is for names taken there.
fn deliver(file: &Path, dir: &Path, mode: &str) -> Option<PathBuf> {
    let temp = file.parent()?;
    let delivered = deliver_file(file, dir, mode)?;
    // ponytail: each name is numbered on its own; pair them if "(2)" sidecars ever drift apart
    // The video is saved: a subtitle or picture that can't follow doesn't make the download fail
    for entry in fs::read_dir(temp).into_iter().flatten().flatten() {
        if deliver_file(&entry.path(), dir, mode).is_none() {
            eprintln!("download: couldn't save {}", entry.path().display());
        }
    }
    Some(delivered)
}

/// FLAC from yt-dlp to ALAC, AIFF or WavPack next to it, keeping the tags. The FLAC goes afterwards.
fn convert(source: &Path, ext: &str, encoder: &str) -> Option<PathBuf> {
    let target = source.with_extension(ext);
    let ok = ffmpeg()
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(source)
        .args(["-map", "0:a", "-map_metadata", "0", "-c:a", encoder])
        .arg(&target)
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let _ = fs::remove_file(&target);
        return None;
    }
    let _ = fs::remove_file(source);
    Some(target)
}

pub fn stop(handle: &Handle, shared: &Shared) {
    halt(handle, shared, State::Stopped);
}

/// Stops but keeps the partial files; starting the same command again continues them.
pub fn pause(handle: &Handle, shared: &Shared) {
    halt(handle, shared, State::Paused);
}

fn halt(handle: &Handle, shared: &Shared, state: State) {
    shared.lock().unwrap().state = state;
    let mut job = handle.lock().unwrap();
    job.cancel.cancel();
    // ponytail: kills yt-dlp only; a running ffmpeg merge stays behind
    if let Some(child) = job.child.as_mut() {
        let _ = child.kill();
    }
}

/// Stops and deletes the partial files: all of them live in the download's own temp folder.
pub fn cancel(handle: &Handle, shared: &Shared, temp: PathBuf) {
    stop(handle, shared);
    let mut job = handle.lock().unwrap();
    let worker = job.worker.take();
    // Becomes the job's worker, so a retry also waits for the removal
    job.worker = Some(thread::spawn(move || {
        // Wait for the download to end so it can't write the files again
        if let Some(worker) = worker {
            let _ = worker.join();
        }
        let _ = fs::remove_dir_all(temp);
    }));
}

/// Live streams: yt-dlp stops recording and keeps what it has, like Ctrl+C in a terminal.
pub fn stop_and_save(handle: &Handle) {
    if let Some(child) = handle.lock().unwrap().child.as_mut() {
        #[cfg(unix)]
        let _ = command("kill").args(["-INT", &child.id().to_string()]).status();
        // ponytail: a child without a console can't get Ctrl+C on Windows; the menu disables this there
        #[cfg(windows)]
        let _ = child.kill();
    }
}

/// Messages naming the programs underneath ("report this to yt-dlp", "No module named 'yt_dlp'")
/// only confuse people.
fn mentions_internal_program(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    ["yt-dlp", "yt_dlp", "youtube-dl", "youtube_dl", "ffmpeg", "ffprobe", "deno", "gallery-dl", "gallery_dl", "python"]
        .iter()
        .any(|name| lower.contains(name))
}

/// A tool's message as it may be shown, or None when it says nothing a person can use.
pub(crate) fn clean_error(message: &str) -> Option<String> {
    let message = message.trim();
    (!message.is_empty() && !mentions_internal_program(message)).then(|| message.into())
}

/// yt-dlp's last error line, reworded for the common cases (like friendlyError() in the web page).
pub fn friendly(stderr: &str) -> String {
    let line = stderr
        .lines()
        .rev()
        .find(|l| l.starts_with("ERROR:"))
        .or_else(|| stderr.lines().rev().find(|l| !l.trim().is_empty()))
        .unwrap_or("download failed")
        .trim_start_matches("ERROR: ");
    if line.contains("Sign in to confirm") || line.contains("cookies") {
        "this video needs a sign-in. pick your browser in settings → advanced → sign-in cookies".into()
    } else if line.contains("Unsupported URL") {
        "this site isn't supported".into()
    } else if line.contains("Private video") {
        "this video is private".into()
    } else {
        // Drop the "[youtube] abc123: " prefix
        let message = line.split_once("]: ").or(line.split_once(": ")).filter(|_| line.starts_with('[')).map_or(line, |(_, m)| m);
        clean_error(message).unwrap_or_else(|| FAILED.into())
    }
}

/// Where lookups are kept until the next start. In the app folder, not the shared temp folder,
/// because the JSON can hold the browser cookies used for the lookup.
pub fn info_dir() -> Option<PathBuf> {
    Some(crate::settings::app_dir()?.join("info"))
}

/// Partial files of this run's downloads, one folder each; cleared on start like `info_dir`.
pub fn partial_dir() -> PathBuf {
    crate::settings::app_dir().unwrap_or_else(std::env::temp_dir).join("partial")
}

fn is_web(url: &str) -> bool {
    engine::web_url(url).is_ok()
}

/// A file name for what belongs to one link. By the link, not the site's video id: two sites can
/// use the same id, and the saved lookup of one would download the other's video.
fn link_name(url: &str) -> String {
    hex::encode(Sha256::digest(url))[..16].into()
}

fn save_info(url: &str, json: &[u8]) -> Option<PathBuf> {
    let dir = info_dir()?;
    fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{}.json", link_name(url)));
    fs::write(&path, json).ok().map(|_| path)
}

/// Saves a thumbnail next to the lookups (cleared on start) and returns the file. Not the temp
/// folder: on Linux that's shared, and another user could plant a file there.
pub fn thumbnail(url: &str) -> Option<PathBuf> {
    if !is_web(url) {
        return None;
    }
    let dir = info_dir()?.join("thumbs");
    let path = dir.join(link_name(url));
    if path.exists() {
        return Some(path);
    }
    fs::create_dir_all(&dir).ok()?;
    let part = path.with_extension("part");
    (crate::tools::fetch(url, &part) && fs::rename(&part, &path).is_ok()).then_some(path)
}

pub struct Info {
    pub thumb: Option<PathBuf>,
    pub title: String,
    pub uploader: String,
    pub seconds: Option<f64>,
    /// The lookup's JSON, for `Request::info_json`
    pub info_json: Option<PathBuf>,
    /// (height, fps, approximate bytes with audio), tallest first
    pub qualities: Vec<(u32, Option<f64>, Option<f64>)>,
    pub auth: RequestAuth,
    /// A stream caught in the browser: download this link, not the pasted page
    pub captured: Option<String>,
}

pub struct Entry {
    pub url: String,
    pub title: String,
    pub seconds: Option<f64>,
}

pub struct Playlist {
    pub title: String,
    pub uploader: String,
    pub entries: Vec<Entry>,
}

pub struct ImageInfo {
    pub url: String,
    pub title: String,
    pub uploader: String,
    pub ext: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub thumb: Option<PathBuf>,
    pub auth: RequestAuth,
    /// A resolved image URL to download in place of the original page.
    pub captured: Option<String>,
}

impl ImageInfo {
    fn into_item(self) -> image::ImageItem {
        image::ImageItem { url: self.url, title: self.title, ext: self.ext, width: self.width, height: self.height }
    }
}

pub struct Gallery {
    pub title: String,
    pub uploader: String,
    pub items: Vec<ImageInfo>,
    pub auth: RequestAuth,
}

pub struct DirectInfo {
    pub url: String,
    pub filename: String,
    pub content_type: Option<String>,
    pub total_bytes: Option<u64>,
    pub auth: RequestAuth,
    /// See `Info::captured`
    pub captured: Option<String>,
}

pub enum Fetched {
    Video(Info),
    Playlist(Playlist),
    Image(ImageInfo),
    Gallery(Gallery),
    DirectFile(DirectInfo),
}

/// X and Instagram posts hold photos or a video, and the link doesn't say which.
fn is_social(url: &str) -> bool {
    engine::web_url(url).is_ok_and(|url| url.host_str().is_some_and(|host| connector::host_allowed_str(host, &["x.com", "twitter.com", "instagram.com"])))
}

/// At most `limit` pictures, whichever extractor read the gallery.
fn first_pictures(mut found: image::ImageCollection, limit: usize) -> image::ImageCollection {
    found.items.truncate(limit);
    found
}

fn image_lookup_with_auth(url: &str, ip_version: &str, limit: usize, auth: &RequestAuth) -> Result<Fetched, String> {
    let found = image::extract_with_auth(url, ip_version, auth).map_err(|e| friendly_native(&e))?;
    Ok(fetched_images(first_pictures(found, limit), auth.clone(), false))
}

fn extract_images(url: &str, cookies_from: &str, ip_version: &str, limit: usize, auth: &RequestAuth) -> Result<(image::ImageCollection, RequestAuth, bool), String> {
    let native = || {
        let auth = if auth.is_empty() && image::is_instagram_post(url) { image::instagram_auth(cookies_from) } else { auth.clone() };
        image::extract_with_auth(url, ip_version, &auth).map(|found| (found, auth, false))
    };
    let gallery = || crate::tools::has_gallery_dl().then(|| gallery_dl::extract(url, cookies_from, limit).map(|(found, auth)| (found, auth, true)));
    // Any other page is left to the gallery reader: its preview picture is not what was asked for.
    // Its own words ("Login required") are kept, so a sign-in can be offered.
    let found = if image::is_natively_covered(url) {
        native().or_else(|error| gallery().and_then(Result::ok).ok_or(error))
    } else {
        gallery().unwrap_or_else(|| Err(NO_PHOTOS.to_string()))
    };
    found.map(|(found, auth, resolved)| (first_pictures(found, limit), auth, resolved))
}

fn image_lookup(url: &str, cookies_from: &str, ip_version: &str, limit: usize, auth: &RequestAuth) -> Result<Fetched, String> {
    extract_images(url, cookies_from, ip_version, limit, auth)
        .map(|(found, auth, resolved)| fetched_images(found, auth, resolved))
        .map_err(|e| friendly_native(&e))
}

fn fetched_images(found: image::ImageCollection, auth: RequestAuth, resolved: bool) -> Fetched {
    let uploader = found.uploader;
    let mut items: Vec<ImageInfo> = found
        .items
        .into_iter()
        .map(|i| ImageInfo { url: i.url, title: i.title, uploader: uploader.clone(), ext: i.ext, width: i.width, height: i.height, thumb: None, auth: auth.clone(), captured: None })
        .collect();
    match items.len() {
        1 => {
            let mut one = items.remove(0);
            one.title = found.title;
            one.thumb = thumbnail(&one.url);
            one.captured = resolved.then(|| one.url.clone());
            Fetched::Image(one)
        }
        _ => Fetched::Gallery(Gallery { title: found.title, uploader, items, auth }),
    }
}

/// A file behind a link. A web page is an error, and so is an untyped answer when `typed` is set.
fn direct_lookup_with_auth(url: &str, ip_version: &str, typed: bool, auth: &RequestAuth) -> Result<Fetched, String> {
    let file = direct::probe_with_auth(url, ip_version, auth).map_err(|e| friendly_native(&e))?;
    let mime = file.content_type.as_deref().map(|m| m.split(';').next().unwrap_or_default().trim().to_ascii_lowercase());
    match mime.as_deref() {
        Some("text/html" | "application/xhtml+xml") => Err(WEB_PAGE.into()),
        None if typed => Err(UNTYPED_FILE.into()),
        // The picture engine reads these; it can't convert others (SVG, AVIF), which stay files
        Some(m @ ("image/png" | "image/jpeg" | "image/webp" | "image/gif" | "image/bmp" | "image/tiff")) => {
            let stem = file.filename.rsplit_once('.').map_or(file.filename.as_str(), |(stem, _)| stem);
            Ok(Fetched::Image(ImageInfo {
                title: stem.into(),
                uploader: String::new(),
                ext: m.trim_start_matches("image/").replace("jpeg", "jpg"),
                width: None,
                height: None,
                thumb: thumbnail(&file.final_url),
                url: url.into(),
                auth: auth.clone(),
                captured: None,
            }))
        }
        _ => Ok(Fetched::DirectFile(DirectInfo {
            url: url.into(),
            filename: file.filename,
            content_type: file.content_type,
            total_bytes: file.total_bytes,
            auth: auth.clone(),
            captured: None,
        })),
    }
}

/// What a link yt-dlp found no video in still offers: a file, or the pictures on the page.
/// Probe unfamiliar links before trying a page extractor, since the link may be a large file.
fn fallback(url: &str, cookies_from: &str, ip_version: &str, limit: usize, auth: &RequestAuth, try_images: bool) -> Option<Fetched> {
    if image::is_natively_covered(url) {
        return try_images.then(|| image_lookup(url, cookies_from, ip_version, limit, auth).ok()).flatten();
    }
    match direct_lookup_with_auth(url, ip_version, true, auth) {
        Ok(found) => Some(found),
        Err(error) if try_images && error == WEB_PAGE => image_lookup(url, cookies_from, ip_version, limit, auth).ok(),
        Err(_) => None,
    }
}

/// (height, fps, size) per resolution of a stream, tallest first, like `Info::qualities`.
fn stream_qualities(mut variants: Vec<hls::HlsVariant>) -> Vec<(u32, Option<f64>, Option<f64>)> {
    variants.sort_by_key(|v| std::cmp::Reverse((v.height, v.bandwidth)));
    variants.dedup_by_key(|v| v.height);
    variants.into_iter().filter_map(|v| Some((v.height?, v.fps, None))).collect()
}

fn hls_lookup_with_auth(url: &str, ip_version: &str, title: Option<String>, auth: &RequestAuth) -> Result<Fetched, String> {
    let (seconds, qualities) = match hls::lookup_with_auth(url, ip_version, auth).map_err(|e| friendly_native(&e))? {
        hls::ParsedPlaylist::Master(variants) => (None, stream_qualities(variants)),
        hls::ParsedPlaylist::Media { total_duration, .. } => (Some(total_duration), Vec::new()),
    };
    let title = title.unwrap_or_else(|| hls::title_from_url(url));
    Ok(Fetched::Video(Info { thumb: None, title, uploader: String::new(), seconds, info_json: None, qualities, auth: auth.clone(), captured: None }))
}

pub fn loaded_connectors() -> Vec<connector::ConnectorManifest> {
    connector::connectors_dir().map_or_else(Vec::new, |dir| connector::load_connectors(&dir))
}

fn resolve_connector(url: &str, ip_version: &str, cookies_from: &str) -> Result<connector::ConnectorExtraction, String> {
    let connectors = loaded_connectors();
    let found = connector::match_url(&connectors, url).ok_or("no connector for this link")?;
    connector::extract_with_connector_auth(found, url, ip_version, cookies_from)
}

fn connector_lookup(url: &str, cookies_from: &str, ip_version: &str, limit: usize) -> Result<Fetched, String> {
    let found = resolve_connector(url, ip_version, cookies_from).map_err(|e| friendly_native(&e))?;
    let (media, title, auth) = (found.media_url, found.title, found.auth);
    Ok(match found.kind {
        EngineKind::Hls => hls_lookup_with_auth(&media, ip_version, Some(title), &auth)?,
        EngineKind::Image => match image_lookup_with_auth(&media, ip_version, limit, &auth)? {
            Fetched::Image(image) => Fetched::Image(ImageInfo { title, ..image }),
            other => other,
        },
        EngineKind::Direct => match direct_lookup_with_auth(&media, ip_version, false, &auth)? {
            Fetched::Image(image) => Fetched::Image(ImageInfo { title, ..image }),
            Fetched::DirectFile(file) => {
                Fetched::DirectFile(DirectInfo { filename: direct::download_name(Some(&title), &file.filename), ..file })
            }
            other => other,
        },
        EngineKind::YtDlp | EngineKind::Connector => match ytdlp_lookup(&media, cookies_from, ip_version, limit, true)? {
            // The saved lookup would skip the connector at download time
            Fetched::Video(info) => Fetched::Video(Info { title, info_json: None, auth, ..info }),
            other => other,
        },
    })
}

// ponytail: first 300 entries only; page through with --playlist-items if people need more
const PLAYLIST_LIMIT: &str = "1:300";

/// What a link points to: a video (with its qualities), a playlist (with its entries), one or
/// more pictures, or a plain file. A gallery lists at most `limit` pictures.
pub fn lookup(url: &str, cookies_from: &str, ip_version: &str, limit: usize) -> Result<Fetched, String> {
    match engine::classify_url(url) {
        EngineKind::Connector => connector_lookup(url, cookies_from, ip_version, limit),
        EngineKind::Hls => hls_lookup_with_auth(url, ip_version, None, &RequestAuth::default()),
        // No pictures there (a video post, an unreadable page): the video reader gets a try
        EngineKind::Image => {
            image_lookup(url, cookies_from, ip_version, limit, &RequestAuth::default())
                .or_else(|error| ytdlp_lookup(url, cookies_from, ip_version, limit, false).map_err(|_| error))
        }
        // ".mp4" can also be a viewer page around the video
        EngineKind::Direct => match direct_lookup_with_auth(url, ip_version, false, &RequestAuth::default()) {
            Err(error) if error == WEB_PAGE => ytdlp_lookup(url, cookies_from, ip_version, limit, true),
            found => found,
        },
        EngineKind::YtDlp => ytdlp_lookup(url, cookies_from, ip_version, limit, true),
    }
}

fn ytdlp_lookup(url: &str, cookies_from: &str, ip_version: &str, limit: usize, image_fallback: bool) -> Result<Fetched, String> {
    let mut cmd = ytdlp();
    cmd.args(["-J", "--flat-playlist", "--playlist-items", PLAYLIST_LIMIT]);
    if cookies_from != "none" {
        cmd.args(["--cookies-from-browser", cookies_from]);
    }
    let out = cmd.args(["--", url]).output().map_err(|_| MISSING.to_string())?;
    if !out.status.success() {
        let errors = String::from_utf8_lossy(&out.stderr);
        if no_video(&errors)
            && let Some(found) = fallback(url, cookies_from, ip_version, limit, &RequestAuth::default(), image_fallback)
        {
            return Ok(found);
        }
        return Err(friendly(&errors));
    }
    // Some extractors print several objects; the first is the one asked for
    let first = out.stdout.split(|b| *b == b'\n').next().unwrap_or_default();
    let j: serde_json::Value = serde_json::from_slice(first).map_err(|e| e.to_string())?;
    if j["_type"] == "playlist" {
        let list = parse_playlist(&j);
        // A photos-only carousel can come back as a playlist with no videos in it
        if list.entries.is_empty() && image::is_instagram_post(url) {
            if !image_fallback {
                return Err(NO_PHOTOS.into());
            }
            if let Some(found) = fallback(url, cookies_from, ip_version, limit, &RequestAuth::default(), true) {
                return Ok(found);
            }
        }
        return Ok(Fetched::Playlist(list));
    }
    let mut info = parse_info(&j);
    info.thumb = thumbnail(j["thumbnail"].as_str().unwrap_or_default());
    info.info_json = save_info(url, first);
    Ok(Fetched::Video(info))
}

const INSTAGRAM_LOGIN: &str = "https://www.instagram.com/accounts/login/";

/// Where to sign in for a link, and which cookies and streams to keep from that window.
#[derive(Clone, Debug, PartialEq)]
pub struct SignInTarget {
    /// Name of the saved cookie file
    pub site_id: String,
    pub url: String,
    pub domains: Vec<String>,
    /// Also watch for the stream the page plays
    pub capture_media: bool,
}

pub fn instagram_target() -> SignInTarget {
    SignInTarget { site_id: "instagram".into(), url: INSTAGRAM_LOGIN.into(), domains: vec!["instagram.com".into()], capture_media: false }
}

pub fn sign_in_target(url: &str) -> Option<SignInTarget> {
    target_among(&loaded_connectors(), url)
}

fn target_among(connectors: &[connector::ConnectorManifest], url: &str) -> Option<SignInTarget> {
    if let Some(c) = connector::match_url(connectors, url) {
        let start = c.login_url.clone().unwrap_or_else(|| url.into());
        return Some(SignInTarget { site_id: c.id.clone(), url: start, domains: c.domains.clone(), capture_media: true });
    }
    if image::is_instagram_post(url) || connector::host_allowed(url, &["instagram.com".into()]) {
        return Some(instagram_target());
    }
    let host = url::Url::parse(url).ok().filter(|_| is_web(url))?.host_str()?.to_string();
    Some(SignInTarget { site_id: host.clone(), url: url.into(), domains: vec![host], capture_media: true })
}

/// Whether a browser window's cookies are worth saving. Instagram gives visitors cookies too;
/// only "sessionid" means someone signed in.
fn signed_in(site_id: &str, cookies: &[cookies::StoredCookie]) -> bool {
    let instagram = |c: &cookies::StoredCookie| connector::host_allowed_str(c.domain.trim_start_matches('.'), &["instagram.com"]);
    !cookies.is_empty() && (site_id != "instagram" || cookies.iter().any(|c| c.name == "sessionid" && !c.value.is_empty() && instagram(c)))
}

/// Keeps a sign-in's cookies. False if there was none to keep or it couldn't be written.
pub fn save_session(site_id: &str, found: &[cookies::StoredCookie]) -> bool {
    signed_in(site_id, found) && cookies::save_site_cookies(site_id, found).is_ok()
}

/// Opens a browser window to sign in, then reads the link again: the stream the window played
/// if it played one, else the pasted link with the new cookies. Blocks until the window closes.
pub fn browser_sign_in_and_lookup(
    target: SignInTarget,
    original_url: String,
    cookies_from: &'static str,
    ip_version: &'static str,
    limit: usize,
    cancel: engine::CancelFlag,
) -> Result<Fetched, String> {
    let capture = browser::sign_in_and_capture(&target.url, &target.domains, target.capture_media, cancel.clone())
        .map_err(|e| friendly_native(&e))?;
    // Cancelled in Lupo: nothing is kept
    if cancel.is_cancelled() {
        return Err(FAILED.into());
    }
    save_session(&target.site_id, &capture.cookies);
    let media = [EngineKind::Hls, EngineKind::Direct, EngineKind::Image]
        .into_iter()
        .find_map(|kind| capture.media.iter().find(|m| m.kind == kind));
    match media {
        Some(media) => {
            let title = media.title.clone().or_else(|| capture.title.clone());
            let auth = RequestAuth::for_domains(target.domains, media.headers.clone(), capture.cookies.clone());
            captured_lookup(media.kind, &media.url, title, ip_version, limit, &auth)
        }
        None => lookup(&original_url, cookies_from, ip_version, limit),
    }
}

/// Looks up a link the browser window played, named after its page.
fn captured_lookup(kind: EngineKind, url: &str, title: Option<String>, ip_version: &str, limit: usize, auth: &RequestAuth) -> Result<Fetched, String> {
    let found = match kind {
        EngineKind::Hls => hls_lookup_with_auth(url, ip_version, title.clone(), auth)?,
        EngineKind::Image => image_lookup_with_auth(url, ip_version, limit, auth)?,
        _ => direct_lookup_with_auth(url, ip_version, false, auth)?,
    };
    let captured = Some(url.to_string());
    Ok(match found {
        Fetched::Video(info) => Fetched::Video(Info { captured, ..info }),
        Fetched::Image(image) => Fetched::Image(ImageInfo { title: title.unwrap_or_else(|| image.title.clone()), captured, ..image }),
        Fetched::DirectFile(file) => {
            Fetched::DirectFile(DirectInfo { filename: direct::download_name(title.as_deref(), &file.filename), captured, ..file })
        }
        other => other,
    })
}

fn parse_playlist(j: &serde_json::Value) -> Playlist {
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
    let entries = j["entries"].as_array().map(Vec::as_slice).unwrap_or_default();
    Playlist {
        title: text(&j["title"]),
        uploader: text(&j["uploader"]),
        entries: entries
            .iter()
            .filter_map(|e| {
                // Channel pages list their tabs (videos, shorts) as nested playlists; those can't be downloaded one by one
                let url = e["url"].as_str().or(e["webpage_url"].as_str())?;
                (is_web(url) && e["_type"] != "playlist").then(|| Entry {
                    url: url.into(),
                    title: e["title"].as_str().map_or_else(|| url.into(), String::from),
                    seconds: e["duration"].as_f64(),
                })
            })
            .collect(),
    }
}

fn parse_info(j: &serde_json::Value) -> Info {
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
    let formats = j["formats"].as_array().cloned().unwrap_or_default();
    let size = |f: &serde_json::Value| f["filesize"].as_f64().or(f["filesize_approx"].as_f64());
    let tbr = |f: &serde_json::Value| f["tbr"].as_f64().unwrap_or(0.);
    let has = |f: &serde_json::Value, key: &str| f[key].as_str().is_some_and(|c| c != "none");
    let audio = formats
        .iter()
        .filter(|f| has(f, "acodec") && !has(f, "vcodec"))
        .max_by(|a, b| tbr(a).total_cmp(&tbr(b)))
        .and_then(size);
    // Highest-bitrate video format per height, like the web backend's quality list
    let mut best: Vec<&serde_json::Value> = Vec::new();
    for f in formats.iter().filter(|f| has(f, "vcodec") && f["height"].as_u64().is_some()) {
        match best.iter_mut().find(|b| b["height"] == f["height"]) {
            Some(b) if tbr(f) > tbr(b) => *b = f,
            Some(_) => {}
            None => best.push(f),
        }
    }
    best.sort_by_key(|f| std::cmp::Reverse(f["height"].as_u64()));
    Info {
        thumb: None,
        info_json: None,
        auth: RequestAuth::default(),
        captured: None,
        title: text(&j["title"]),
        uploader: text(&j["uploader"]),
        seconds: j["duration"].as_f64(),
        qualities: best
            .iter()
            .map(|f| {
                let video_only = has(f, "vcodec") && !has(f, "acodec");
                let bytes = size(f).map(|v| v + if video_only { audio.unwrap_or(0.) } else { 0. });
                (f["height"].as_u64().unwrap_or(0) as u32, f["fps"].as_f64(), bytes)
            })
            .collect(),
    }
}

/// The yt-dlp path of `start_job`, as the network tests drive it.
#[cfg(test)]
fn start(args: Vec<String>, format: &'static str, dir: PathBuf, shared: Shared, keep_awake: bool) -> Handle {
    let temp = dir.join(".t");
    let task = Task {
        engine: EngineKind::YtDlp,
        url: String::new(),
        audio: false,
        height: None,
        format,
        image_format: "original",
        title_hint: None,
        args,
        dir,
        temp,
        auth: RequestAuth::default(),
        overwrite_mode: "replace",
    };
    start_job(task, &Settings { keep_awake, ..Default::default() }, shared, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(audio: bool, format: &'static str) -> Request {
        Request { url: "--exec=evil".into(), audio, height: Some(720), format, dir: "/tmp".into(), temp: "/tmp/t".into(), info_json: None }
    }

    #[test]
    fn video_codec_sorting() {
        for (codec, expected) in [
            ("auto", "res:720"),
            ("h264", "res:720,vcodec:h264,acodec:aac"),
            ("h265", "res:720,vcodec:h265,acodec:aac"),
            ("av1", "res:720,vcodec:av01,acodec:opus"),
            ("vp9.2", "res:720,vcodec:vp9.2,acodec:opus"),
            ("vp9", "res:720,vcodec:vp9,acodec:opus"),
            ("vp8", "res:720,vcodec:vp8,acodec:opus"),
            ("mpeg4", "res:720,vcodec:mp4v,acodec:aac"),
            ("theora", "res:720,vcodec:theora,acodec:vorbis"),
        ] {
            let a = args(&req(false, "mp4"), &Settings { codec, ..Default::default() });
            let sort = a.iter().position(|arg| arg == "-S").unwrap();
            assert_eq!(a[sort + 1], expected, "{codec}");
        }
        let request = Request { height: None, ..req(false, "mp4") };
        let a = args(&request, &Settings { codec: "auto", ..Default::default() });
        assert!(a.windows(2).any(|pair| pair == ["-S", "res"]));
    }

    #[test]
    fn command() {
        let s = Settings { codec: "av1", ..Default::default() };
        let a = args(&req(false, "webm"), &s);
        assert_eq!(a[a.len() - 2..], ["--", "--exec=evil"]);
        assert!(a.contains(&"res:720,vcodec:av01,acodec:opus".into()));
        assert!(a.contains(&"webm/mkv".into()));

        let thumb = Settings { embed_thumbnail: true, loudnorm: true, ..Default::default() };
        assert!(!args(&req(false, "webm"), &thumb).contains(&"--embed-thumbnail".into()));
        let mp3 = args(&req(true, "mp3"), &thumb);
        assert!(mp3.contains(&"--embed-thumbnail".into()) && mp3.contains(&"192K".into()) && mp3.contains(&LOUDNORM.into()));
        assert!(!args(&req(true, "original"), &thumb).contains(&LOUDNORM.into()));
        assert!(!args(&req(true, "wav"), &Settings::default()).contains(&"--embed-chapters".into()));

        let subs = args(&req(false, "mp4"), &Settings { subtitles: "tiếng việt", ..Default::default() });
        assert!(subs.contains(&"vi.*,-live_chat".into()));
        let mark = args(&req(false, "mp4"), &Settings { sponsorblock: "mark as chapters", embed_chapters: false, ..Default::default() });
        assert!(mark.contains(&"--sponsorblock-mark".into()) && mark.contains(&"--embed-chapters".into()));

        let fast = args(&req(false, "mp4"), &Settings { speed_limit: "5 MB/s", fragments: "4", ip_version: "ipv4", file_date: "upload date", ..Default::default() });
        assert!(fast.contains(&"5M".into()) && fast.contains(&"4".into()) && fast.contains(&"--force-ipv4".into()));
        assert!(!fast.contains(&"--no-mtime".into()) && args(&req(false, "mp4"), &Settings::default()).contains(&"--no-mtime".into()));

        // Formats yt-dlp names differently, or can't write and Lupo converts afterwards
        let all = Settings { embed_thumbnail: true, embed_metadata: true, embed_chapters: true, ..Default::default() };
        assert!(args(&req(true, "ogg"), &all).contains(&"vorbis".into()));
        let wv = args(&req(true, "wavpack"), &all);
        assert!(wv.contains(&"flac".into()) && !wv.contains(&"--embed-thumbnail".into()) && converted("wavpack") == Some(("wv", "wavpack")));
        let srt = args(&req(false, "srt"), &all);
        assert!(srt.contains(&"--skip-download".into()) && srt.contains(&"en,en-orig,en-US,en-GB".into()) && srt.contains(&"--write-auto-subs".into()));
        assert!(!srt.iter().any(|a| a.starts_with("--embed") || a.starts_with("--sponsorblock") || a == "-f"));
        let every = args(&req(false, "srt"), &Settings { subtitles: "all", ..Default::default() });
        assert!(every.contains(&"all,-live_chat".into()) && !every.contains(&"--write-auto-subs".into()));
        let gif = args(&req(false, "gif"), &all);
        assert!(gif.contains(&"bv*[height<=480]/b[height<=480]/bv*/b".into()) && gif.contains(&GIF.into()));
        assert!(!gif.iter().any(|a| a.starts_with("--embed") || a == "--merge-output-format"));

        let mute = Settings { mute_video: true, ..Default::default() };
        let quiet = args(&req(false, "webm"), &mute);
        assert!(quiet.contains(&"bv*/b".into()) && quiet.contains(&"webm>webm/mkv".into()) && quiet.contains(&"CopyStream:-an".into()));
        assert!(!quiet.contains(&"bv*+ba/b".into()) && !quiet.contains(&"--merge-output-format".into()));
        assert!(!args(&req(true, "mp3"), &mute).contains(&"CopyStream:-an".into()), "audio keeps its sound");
        assert!(!args(&req(false, "gif"), &mute).contains(&"--remux-video".into()));
    }

    #[test]
    fn duplicates_are_remembered_before_the_link() {
        let s = Settings { skip_duplicates: true, ..Default::default() };
        let a = args(&req(false, "mp4"), &s);
        assert!(a.iter().position(|x| x == "--download-archive").unwrap() < a.len() - 3);
        assert_eq!(a[a.len() - 2..], ["--", "--exec=evil"]);
        assert!(!args(&req(false, "mp4"), &Settings::default()).contains(&"--download-archive".into()));
    }

    #[test]
    fn galleries_stop_at_the_item_limit() {
        let item = |i: u32| image::ImageItem { url: format!("https://a.b/{i}.jpg"), title: i.to_string(), ext: "jpg".into(), width: None, height: None };
        let found = || image::ImageCollection { title: "t".into(), uploader: String::new(), items: (0..40).map(item).collect() };
        assert_eq!(first_pictures(found(), 25).items.len(), 25);
        assert_eq!(first_pictures(found(), 300).items.len(), 40);
    }

    /// The temp folder's video and thumbnail both follow "when file exists".
    #[test]
    fn delivering_takes_the_sidecar_files_along() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/deliver-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (temp, out) = (base.join("temp"), base.join("out"));
        let download = |body: &str, mode: &str| {
            fs::create_dir_all(&temp).unwrap();
            for name in ["v.mp4", "v.jpg"] {
                fs::write(temp.join(name), body).unwrap();
            }
            let file = deliver(&temp.join("v.mp4"), &out, mode).unwrap();
            assert!(!temp.exists(), "{mode}");
            file
        };
        let read = |name: &str| fs::read_to_string(out.join(name)).unwrap();
        assert_eq!(download("1", "replace"), out.join("v.mp4"));
        assert_eq!(download("2", "skip"), out.join("v.mp4"));
        assert_eq!((read("v.mp4"), read("v.jpg")), ("1".into(), "1".into()));
        assert_eq!(download("3", "keep both"), out.join("v (2).mp4"));
        assert_eq!((read("v (2).mp4"), read("v (2).jpg"), read("v.mp4")), ("3".into(), "3".into(), "1".into()));
        assert_eq!(download("4", "replace"), out.join("v.mp4"));
        assert_eq!((read("v.mp4"), read("v.jpg")), ("4".into(), "4".into()));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn plain_files_are_saved_as_they_are_unless_converting() {
        use EngineKind::{Direct, Hls, YtDlp};
        assert_eq!(adjusted(Direct, "https://a.b/clip.mp4?x=1", false, "mp4"), Direct);
        assert_eq!(adjusted(Direct, "https://a.b/clip.mp4", true, "mp3"), YtDlp);
        assert_eq!(adjusted(Direct, "https://a.b/song.FLAC#t", true, "mp3"), Direct);
        assert_eq!(adjusted(Direct, "https://a.b/clip.mp4", false, "gif"), YtDlp);
        assert_eq!(adjusted(Hls, "https://a.b/x.m3u8", true, "mp3"), Hls);
        // I-36: a raw stream has no subtitle track, and yt-dlp makes the better GIF
        assert_eq!(adjusted(Hls, "https://a.b/x.m3u8", false, "srt"), YtDlp);
        assert_eq!(adjusted(Hls, "https://a.b/x.m3u8", false, "gif"), YtDlp);
        assert_eq!(adjusted(Hls, "https://a.b/x.m3u8", false, "mp4"), Hls);
    }

    /// When no video is found, a file or a picture file is taken, but never a web page's preview picture.
    #[test]
    fn fallback_takes_files_but_not_a_pages_preview_picture() {
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                while reader.read_line(&mut request).is_ok_and(|n| n > 2) {}
                let (kind, body) = if request.contains("/page") {
                    ("text/html", r#"<html><head><meta property="og:image" content="/banner.jpg"></head></html>"#)
                } else if request.contains("/photo") {
                    ("image/png", "png")
                } else {
                    ("video/mp4", "0123456789")
                };
                let sent = if request.starts_with("HEAD ") { "" } else { body };
                let _ = write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n{sent}", body.len());
            }
        });
        let found = |path: &str| fallback(&format!("{root}{path}"), "none", "ipv4", 10, &RequestAuth::default(), true);
        assert!(found("/page").is_none());
        assert!(matches!(found("/photo"), Some(Fetched::Image(_))));
        assert!(matches!(found("/clip"), Some(Fetched::DirectFile(_))));
    }

    #[test]
    fn extensions_come_from_links_and_whole_file_names() {
        assert_eq!(extension("https://a.b/x/Photo.JPG?w=1#top"), "jpg");
        assert_eq!(extension("/music/Song #1?.mp3"), "mp3");
        assert_eq!(extension("https://a.b/watch?v=1.mp4"), "");
    }

    #[test]
    fn stream_qualities_are_one_per_height() {
        let v = |height, bandwidth, fps| hls::HlsVariant { height, bandwidth: Some(bandwidth), fps, url: String::new() };
        let q = stream_qualities(vec![v(Some(480), 1, None), v(Some(1080), 5, Some(30.)), v(None, 9, None), v(Some(1080), 9, Some(60.))]);
        assert_eq!(q, vec![(1080, Some(60.), None), (480, None, None)]);
    }

    /// Streams, pictures and files go through the native engines: stop, resume and finish work
    /// the same way, and what the engines report is never raw.
    #[test]
    fn native_job_finishes_stops_and_rewords_errors() {
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                let _ = reader.read_line(&mut first);
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let (status, body) = if first.contains("/missing") { ("404 Not Found", "") } else { ("200 OK", "0123456789") };
                let body_sent = if first.starts_with("HEAD ") { "" } else { body };
                let _ = write!(reader.get_mut(), "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body_sent}", body.len());
            }
        });
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/job-test-{}", std::process::id()));
        let task = |name: &str| Task {
            engine: EngineKind::Direct,
            url: format!("{root}/{name}"),
            audio: false,
            height: None,
            format: "mp4",
            image_format: "original",
            title_hint: None,
            args: Vec::new(),
            dir: base.join("out"),
            temp: base.join("temp").join(name),
            auth: RequestAuth::default(),
            overwrite_mode: "replace",
        };
        let wait = |handle: &Handle| {
            let worker = handle.lock().unwrap().worker.take().unwrap();
            worker.join().unwrap();
        };

        let job = Shared::default();
        wait(&start_job(task("file.bin"), &Settings::default(), job.clone(), None));
        assert!(matches!(&job.lock().unwrap().state, State::Done(path) if fs::read(path).unwrap() == b"0123456789"));

        // "when file exists" reaches the engine, and the row points at the right file
        for (overwrite_mode, name) in [("skip", "file.bin"), ("keep both", "file (2).bin"), ("replace", "file.bin")] {
            let job = Shared::default();
            wait(&start_job(Task { overwrite_mode, ..task("file.bin") }, &Settings::default(), job.clone(), None));
            assert!(matches!(&job.lock().unwrap().state, State::Done(path) if *path == base.join("out").join(name)), "{overwrite_mode}");
        }

        let job = Shared::default();
        wait(&start_job(task("missing.bin"), &Settings::default(), job.clone(), None));
        assert!(matches!(&job.lock().unwrap().state, State::Failed(error) if error == REFUSED));

        let job = Shared::default();
        let handle = start_job(task("again.bin"), &Settings::default(), job.clone(), None);
        stop(&handle, &job);
        // The next run waits for the stopped one, then finishes
        let next = Shared::default();
        wait(&start_job(task("again.bin"), &Settings::default(), next.clone(), Some(handle)));
        assert!(matches!(next.lock().unwrap().state, State::Done(_)));
        assert!(matches!(job.lock().unwrap().state, State::Stopped | State::Done(_)));
        let _ = fs::remove_dir_all(base);
    }

    /// The lookup's sign-in reaches the probe, the dialog's row and the download, retry included.
    #[test]
    fn sign_in_travels_from_lookup_to_download() {
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                while reader.read_line(&mut request).is_ok_and(|n| n > 2) {}
                let status = if request.contains("authorization: Bearer test") { "200 OK" } else { "403 Forbidden" };
                let body = if request.starts_with("HEAD ") { "" } else { "0123456789" };
                let _ = write!(reader.get_mut(), "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: video/mp4\r\nContent-Length: 10\r\n\r\n{body}");
            }
        });
        let url = format!("{root}/private.mp4");
        let headers = [("Authorization".to_string(), "Bearer test".to_string())].into_iter().collect();
        let auth = RequestAuth::for_domains(vec!["127.0.0.1".into()], headers, Vec::new());
        let refused = direct_lookup_with_auth(&url, "ipv4", false, &RequestAuth::default());
        assert!(matches!(refused, Err(error) if error == NEEDS_SIGN_IN));
        let Ok(Fetched::DirectFile(file)) = direct_lookup_with_auth(&url, "ipv4", false, &auth) else { panic!("not a file") };

        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/auth-test-{}", std::process::id()));
        let task = Task {
            engine: EngineKind::Direct,
            url,
            audio: false,
            height: None,
            format: "mp4",
            image_format: "original",
            title_hint: None,
            args: Vec::new(),
            dir: base.join("out"),
            temp: base.join("temp"),
            auth: file.auth,
            overwrite_mode: "replace",
        };
        // Twice from the same task, as "try again" does
        for _ in 0..2 {
            let job = Shared::default();
            let handle = start_job(task.clone(), &Settings::default(), job.clone(), None);
            let worker = handle.lock().unwrap().worker.take().unwrap();
            worker.join().unwrap();
            assert!(matches!(&job.lock().unwrap().state, State::Done(path) if fs::read(path).unwrap() == b"0123456789"));
        }
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn sign_in_goes_to_the_right_window() {
        let manifest: connector::ConnectorManifest = serde_json::from_value(serde_json::json!({
            "id": "demo", "name": "Demo", "domains": ["demo.test"], "match": ["https://demo.test/**"],
            "login_url": "https://demo.test/login",
        }))
        .unwrap();
        let connectors = [manifest];
        let target = |url| target_among(&connectors, url);
        let demo = target("https://demo.test/v/1").unwrap();
        assert_eq!((demo.site_id.as_str(), demo.url.as_str(), demo.capture_media), ("demo", "https://demo.test/login", true));
        assert_eq!(target("https://www.instagram.com/p/abc/"), Some(instagram_target()));
        assert_eq!(target("https://instagram.com/someone"), Some(instagram_target()));
        let other = target("https://video.example.com/watch?v=1").unwrap();
        assert_eq!((other.domains, other.url.as_str()), (vec!["video.example.com".to_string()], "https://video.example.com/watch?v=1"));
        assert_eq!(target("file:///etc/passwd"), None);
        assert_eq!(target("not a link"), None);

        let cookie = |name: &str| cookies::StoredCookie {
            name: name.into(),
            value: "1".into(),
            domain: "instagram.com".into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            expires: None,
            host_only: false,
        };
        assert!(!signed_in("demo", &[]));
        assert!(signed_in("demo", &[cookie("anything")]));
        assert!(!signed_in("instagram", &[cookie("csrftoken")]), "a visitor is not signed in");
        assert!(signed_in("instagram", &[cookie("csrftoken"), cookie("sessionid")]));
    }

    #[test]
    fn folders() {
        assert_eq!(engine::safe_filename("../../etc", "playlist"), "etc");
        assert_eq!(engine::safe_filename("..", "playlist"), "playlist");
        assert_eq!(engine::safe_filename("Mix: a/b?", "playlist"), "Mix ab");
        // I-17: device names and long multibyte titles were folder names Windows or APFS refuse
        assert_eq!(engine::safe_filename("CON", "playlist"), "_CON");
        assert!(engine::safe_filename(&"日".repeat(100), "playlist").len() <= 240);
    }

    #[test]
    fn errors() {
        assert_eq!(friendly("WARNING: x\nERROR: [youtube] abc: Sign in to confirm you're not a bot"), "this video needs a sign-in. pick your browser in settings → advanced → sign-in cookies");
        assert_eq!(friendly("ERROR: [generic] x: Unsupported URL: https://a.b"), "this site isn't supported");
        assert_eq!(friendly("ERROR: [vimeo] 123: Requested format is not available"), "Requested format is not available");
    }

    #[test]
    fn qualities() {
        let j = serde_json::json!({"title": "t", "formats": [
            {"vcodec": "none", "acodec": "opus", "tbr": 130, "filesize": 10},
            {"vcodec": "avc1", "acodec": "none", "height": 720, "tbr": 1000, "filesize": 100},
            {"vcodec": "av01", "acodec": "none", "height": 720, "tbr": 2000, "filesize": 200, "fps": 30},
            {"vcodec": "avc1", "acodec": "none", "height": 1080, "tbr": 3000},
        ]});
        let q = parse_info(&j).qualities;
        assert_eq!(q, vec![(1080, None, None), (720, Some(30.), Some(210.))]);
    }

    #[test]
    fn playlist() {
        let j = serde_json::json!({"_type": "playlist", "title": "mix", "entries": [
            {"url": "https://youtu.be/a", "title": "one", "duration": 61},
            {"url": "https://youtube.com/@x/shorts", "_type": "playlist"},
            {"url": "--exec=evil"},
            {"webpage_url": "https://youtu.be/b"},
        ]});
        let p = parse_playlist(&j);
        assert_eq!(p.title, "mix");
        let urls: Vec<_> = p.entries.iter().map(|e| (e.url.as_str(), e.title.as_str())).collect();
        assert_eq!(urls, [("https://youtu.be/a", "one"), ("https://youtu.be/b", "https://youtu.be/b")]);
    }
}

/// Windows' yt-dlp printed in the ANSI code page (cp1252 here): the reader stopped at a Vietnamese
/// title's first non-UTF-8 byte and closed the pipe, and yt-dlp failed with "[Errno 22] Invalid argument"
#[cfg(test)]
#[test]
#[ignore]
fn code_page_output() {
    let dir = std::env::temp_dir().join("lupo-test-vi");
    let req = Request { url: "https://www.youtube.com/watch?v=vLnCVAzkVRo".into(), audio: false, height: Some(360), format: "mp4", dir: dir.clone(), temp: dir.join(".t"), info_json: None };
    let mut a = args(&req, &Settings::default());
    a.splice(0..0, ["--skip-download", "--encoding", "cp1252"].map(String::from));
    let job = Shared::default();
    let _child = start(a, req.format, dir, job.clone(), false);
    while matches!(job.lock().unwrap().state, State::Running) {
        thread::sleep(std::time::Duration::from_millis(100));
    }
    let p = job.lock().unwrap();
    assert!(p.title.starts_with("Legion") && p.planned.is_some(), "stopped reading at {:?}", p.title);
}

/// Real network download: `cargo test -- --ignored`
#[cfg(test)]
#[test]
#[ignore]
fn real_download() {
    assert_eq!(crate::tools::ensure(true, &Default::default()).errors, Vec::<String>::new());
    let dir = std::env::temp_dir().join("lupo-test");
    std::fs::remove_dir_all(&dir).ok(); // an existing file is skipped without progress
    std::fs::create_dir_all(&dir).unwrap();
    // format, extension, codec ffmpeg reports for the file
    let formats = [
        (false, "mp4", "mp4", "h264"),
        (true, "mp3", "mp3", "mp3"),
        (true, "ogg", "ogg", "vorbis"),
        (true, "alac", "m4a", "alac"),
        (true, "aiff", "aiff", "pcm_s16be"),
        (true, "wavpack", "wv", "wavpack"),
        (false, "gif", "gif", "gif"),
        (false, "srt", "srt", "subrip"),
    ];
    for (audio, format, ext, codec) in formats {
        let req = Request { url: "https://www.youtube.com/watch?v=jNQXAC9IVRw".into(), audio, height: Some(360), format, dir: dir.clone(), temp: dir.join(format!(".t-{format}")), info_json: None };
        let job = Shared::default();
        let _child = start(args(&req, &Settings::default()), req.format, dir.clone(), job.clone(), false);
        let mut seen_progress = false;
        loop {
            thread::sleep(std::time::Duration::from_millis(200));
            let p = job.lock().unwrap();
            seen_progress |= p.done > 0. || format == "srt"; // subtitles alone report no progress
            match &p.state {
                State::Done(file) => {
                    assert!(file.extension().unwrap() == ext && file.exists() && seen_progress, "{format}: {file:?}");
                    assert_eq!(p.title, "Me at the zoo");
                    let probe = crate::tools::ffmpeg().arg("-i").arg(file).output().unwrap();
                    let probe = String::from_utf8_lossy(&probe.stderr);
                    assert!(probe.contains(&format!(": {codec}")), "{format}: {probe}");
                    println!("{} {:?} {:?}s", file.display(), p.total, p.seconds);
                    break;
                }
                State::Failed(e) => panic!("{e}"),
                _ => {}
            }
        }
    }
    // The GIF's source video has the MP4's name: it must not reuse or delete the MP4
    assert!(dir.join("Me at the zoo.mp4").exists() && dir.join("Me at the zoo.gif").exists());
    // Each download's temp folder is gone once its files moved over
    assert!(fs::read_dir(&dir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".t")));
    let Ok(Fetched::Video(info)) = lookup("https://www.youtube.com/watch?v=jNQXAC9IVRw", "none", "auto", 100) else { panic!("not a video") };
    assert!(info.qualities.iter().any(|q| q.0 == 240), "{:?}", info.qualities);
    assert!(info.thumb.is_some_and(|p| p.metadata().unwrap().len() > 1000));
    let Ok(Fetched::Playlist(list)) = lookup("https://www.youtube.com/@jawed/videos", "none", "auto", 100) else { panic!("not a playlist") };
    assert!(list.entries.iter().any(|e| e.title == "Me at the zoo" && e.url.starts_with("https://")));
    assert!(thumbnail("file:///etc/passwd").is_none());

    // Download from the saved lookup vs. from the URL; same file, less time
    let Ok(Fetched::Video(info)) = lookup("https://www.youtube.com/watch?v=jNQXAC9IVRw", "none", "auto", 100) else { panic!("not a video") };
    let saved = info.info_json.expect("lookup saved its JSON");
    let mut took = Vec::new();
    for info_json in [None, Some(saved)] {
        std::fs::remove_dir_all(&dir).ok();
        let req = Request { url: "https://www.youtube.com/watch?v=jNQXAC9IVRw".into(), audio: false, height: Some(240), format: "mp4", dir: dir.clone(), temp: dir.join(".t"), info_json };
        let (job, t) = (Shared::default(), std::time::Instant::now());
        let _child = start(args(&req, &Settings::default()), req.format, dir.clone(), job.clone(), false);
        loop {
            thread::sleep(std::time::Duration::from_millis(50));
            match &job.lock().unwrap().state {
                State::Done(file) => {
                    assert!(file.exists());
                    break;
                }
                State::Failed(e) => panic!("{e}"),
                _ => {}
            }
        }
        took.push(t.elapsed());
    }
    println!("from the url {:?}, from the saved lookup {:?}", took[0], took[1]);
    assert!(took[1] < took[0]);
}

/// Each property is a bug that was fixed, or a rule the code relies on without saying so.
#[cfg(test)]
mod properties {
    use super::*;
    use crate::check::{Rng, cases};

    const AUDIO: [&str; 10] = ["mp3", "m4a", "opus", "ogg", "flac", "alac", "wav", "aiff", "wavpack", "original"];
    const FORMATS: [&str; 16] = ["mp4", "mkv", "webm", "mov", "gif", "srt", "mp3", "m4a", "opus", "ogg", "flac", "alac", "wav", "aiff", "wavpack", "original"];

    fn request(rng: &mut Rng) -> Request {
        let url = if rng.coin() { format!("--{}", rng.string(20)) } else { format!("https://{}", rng.string(30)) };
        let format = *rng.pick(&FORMATS);
        Request {
            url,
            audio: AUDIO.contains(&format),
            height: [None, Some(360), Some(1080), Some(4320)][rng.below(4)],
            format,
            dir: PathBuf::from(format!("/tmp/{}", rng.string(10))),
            temp: PathBuf::from(format!("/tmp/t/{}", rng.below(99))),
            info_json: rng.coin().then(|| PathBuf::from(format!("/tmp/{}.json", rng.string(8)))),
        }
    }

    /// Bug: a pasted "--exec ..." could be read as an option. The page's URL only ever comes
    /// last, after "--"; a saved lookup replaces it entirely.
    #[test]
    fn url_is_never_an_option() {
        cases(3000, |rng| {
            let (req, s) = (request(rng), crate::settings::random(rng));
            let a = args(&req, &s);
            match &req.info_json {
                Some(json) => {
                    assert_eq!(a[a.len() - 2..], ["--load-info-json".to_string(), json.to_string_lossy().into_owned()]);
                    assert!(!a.contains(&req.url));
                }
                None => {
                    assert_eq!(a[a.len() - 2..], ["--".to_string(), req.url.clone()]);
                    // The first "--" is the separator (the URL itself may be "--")
                    assert_eq!(a.iter().position(|x| x == "--"), Some(a.len() - 2));
                }
            }
        });
    }

    /// Bugs: yt-dlp fails the whole download when asked to put cover art in webm/wav, or
    /// chapters in wav, or to filter a copied ("original") audio stream.
    #[test]
    fn no_flags_the_container_rejects() {
        cases(3000, |rng| {
            let (req, s) = (request(rng), crate::settings::random(rng));
            let a = args(&req, &s);
            let has = |f: &str| a.iter().any(|x| x == f);
            // Converted files, GIFs and subtitle files have nowhere to keep cover art or chapters
            if matches!(req.format, "webm" | "wav" | "gif" | "srt") || converted(req.format).is_some() {
                assert!(!has("--embed-thumbnail"), "{}", req.format);
            }
            if matches!(req.format, "wav" | "gif" | "srt") || converted(req.format).is_some() {
                assert!(!has("--embed-chapters"), "{}", req.format);
            }
            if req.format == "original" {
                assert!(!has(LOUDNORM) && !has("--audio-format"));
            }
            // Only the URL, the output path and the lookup path carry outside text; every other
            // value comes from the tables
            let outside = |x: &String| {
                *x == req.url
                    || *x == req.temp.to_string_lossy()
                    || req.info_json.as_ref().is_some_and(|j| *x == j.to_string_lossy())
            };
            assert!(a.iter().filter(|x| !outside(x)).all(|x| !x.contains(['\n', '\r', '\0'])));
        });
    }

    /// Bug class: a playlist title becomes a folder. It must stay one folder inside the
    /// download folder whatever the site calls the playlist.
    #[test]
    fn playlist_folder_stays_inside() {
        cases(5000, |rng| {
            let name = if rng.coin() { rng.string(150) } else { rng.name() };
            let f = engine::safe_filename(&name, "playlist");
            assert!(!f.is_empty() && f != "." && f != "..");
            assert!(!f.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']), "{f:?}");
            assert!(!f.chars().any(char::is_control), "{f:?}");
            assert!(!f.starts_with('.') && !f.ends_with('.') && f.trim_end() == f, "{f:?}");
            assert!(f.chars().count() <= 150 && f.len() <= 240, "{f:?}");
            let stem = f.split('.').next().unwrap().trim_end().to_ascii_uppercase();
            assert!(!["CON", "PRN", "AUX", "NUL", "COM1", "LPT9"].contains(&stem.as_str()), "{f:?}");
            assert_eq!(engine::safe_filename(&f, "playlist"), f, "idempotent");
            let joined = Path::new("/downloads").join(&f);
            assert_eq!(joined.parent(), Some(Path::new("/downloads")));
        });
    }

    /// I-18: lookups and thumbnails are kept per link. Two sites' videos with the same id ("123",
    /// "a.b" against "ab", or none) used to share one saved lookup, and the wrong video downloaded.
    #[test]
    fn saved_lookups_are_one_file_per_link() {
        let mut seen = std::collections::HashMap::new();
        cases(3000, |rng| {
            let url = format!("https://{}/{}?v={}", rng.pick(&["a.com", "b.org", "ab.c.com", "a.bc.com"]), rng.string(20), rng.pick(&["123", "", "a.b", "ab"]));
            let name = link_name(&url);
            assert_eq!(name.len(), 16);
            assert!(name.bytes().all(|b| b.is_ascii_hexdigit()));
            assert_eq!(Path::new(&name).components().count(), 1);
            assert_eq!(seen.entry(name).or_insert_with(|| url.clone()), &url, "two links share a file");
        });
        assert!(thumbnail("../../etc/passwd").is_none() && thumbnail("file:///etc/passwd").is_none());
    }

    /// Bug fixed in parse_playlist: "httpx:..." passed a `starts_with("http")` check.
    #[test]
    fn playlist_entries_are_web_links() {
        cases(2000, |rng| {
            let entries: Vec<serde_json::Value> = (0..rng.below(20))
                .map(|_| {
                    let url = match rng.below(4) {
                        0 => format!("https://{}", rng.string(10)),
                        1 => format!("http{}", rng.string(10)),
                        2 => rng.string(10),
                        _ => format!("file://{}", rng.string(10)),
                    };
                    let kind = if rng.coin() { "playlist" } else { "url" };
                    serde_json::json!({ "url": url, "_type": kind, "title": rng.string(10) })
                })
                .collect();
            let list = parse_playlist(&serde_json::json!({ "entries": entries }));
            assert!(list.entries.len() <= entries.len());
            for e in &list.entries {
                assert!(is_web(&e.url), "{:?}", e.url);
            }
        });
    }

    #[test]
    fn errors_never_panic_or_go_blank() {
        cases(3000, |rng| {
            let stderr: String = (0..rng.below(6))
                .map(|_| {
                    let name = *rng.pick(&["", "yt-dlp", "ffmpeg", "FFmpeg", "Deno", "ffprobe", "gallery-dl", "Gallery-DL", "yt_dlp", "gallery_dl", "youtube-dl", "Python"]);
                    format!("{}{}{name}{}\n", rng.pick(&["", "ERROR: ", "ERROR: [x] a1: "]), rng.string(40), rng.string(10))
                })
                .collect();
            for shown in [friendly(&stderr), friendly_native(&stderr)] {
                let shown = shown.to_lowercase();
                assert!(!shown.trim().is_empty());
                assert!(!["yt-dlp", "yt_dlp", "youtube-dl", "ffmpeg", "ffprobe", "deno", "gallery-dl", "gallery_dl", "python"].iter().any(|n| shown.contains(n)), "{shown}");
            }
        });
        // I-43: a missing Python module named the program underneath
        assert_eq!(friendly("ERROR: No module named 'yt_dlp'"), FAILED);
        assert_eq!(clean_error("  "), None);
        assert_eq!(clean_error("Login required."), Some("Login required.".into()));
    }

    /// B-07: every byte of yt-dlp's output is read, however the pipe splits it, and bytes that
    /// aren't UTF-8 (a Windows code page) never stop the reading.
    #[test]
    fn output_lines_keep_every_byte_in_any_chunking() {
        struct Chunks(Vec<u8>, Vec<usize>);
        impl Read for Chunks {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.1.pop().unwrap_or(usize::MAX).min(buf.len()).min(self.0.len());
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0.drain(..n);
                Ok(n)
            }
        }
        cases(3000, |rng| {
            let bytes: Vec<u8> = (0..rng.below(200)).map(|_| *rng.pick(&[b'\n', b'\r', b'a', b'@', 0x80, 0xE1, 0xFF, b' ', 0xC3, 0xA9])).collect();
            let chunks = (0..rng.below(20)).map(|_| 1 + rng.below(7)).collect();
            let got: Vec<String> = output_lines(Chunks(bytes.clone(), chunks)).collect();
            let body = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
            let expected: Vec<String> = if bytes.is_empty() {
                Vec::new()
            } else {
                body.split(|&b| b == b'\n').map(|l| String::from_utf8_lossy(l).trim_end_matches('\r').to_owned()).collect()
            };
            assert_eq!(got, expected);
            assert!(got.iter().all(|l| !l.contains('\n')));
        });
    }

    /// B-08: yt-dlp writes only into its own job's temp folder, whatever the title and format.
    #[test]
    fn ytdlp_writes_only_into_its_job_folder() {
        cases(500, |rng| {
            let formats = ["mp4", "mkv", "webm", "gif", "srt", "mp3", "m4a", "flac", "wav", "alac", "original"];
            let temps: Vec<PathBuf> = (0..2 + rng.below(3)).map(|i| PathBuf::from(format!("/lupo/partial/{i}"))).collect();
            for temp in &temps {
                let format = *rng.pick(&formats);
                let req = Request { url: format!("https://a.b/{}", rng.pick(&["x", "x", "X"])), audio: rng.coin(), height: None, format, dir: "/out".into(), temp: temp.clone(), info_json: None };
                let filename = *rng.pick(&["title", "uploader - title", "date - title", "title [id]"]);
                let a = args(&req, &Settings { filename, ..Default::default() });
                let after = |flag: &str| a.iter().position(|x| x == flag).map(|i| a[i + 1].clone());
                assert_eq!(after("-P").as_deref(), Some(temp.to_str().unwrap()));
                let template = after("-o").unwrap();
                assert!(!template.contains(['/', '\\']) && !template.contains(".."), "{template}");
                assert!(temps.iter().filter(|t| *t != temp).all(|t| !a.contains(&t.to_string_lossy().into_owned())));
            }
        });
    }

    /// B-16, B-17: lossless audio is never silently lossy; subtitle languages are exact names.
    #[test]
    fn lossless_stays_lossless_and_subtitle_names_are_exact() {
        for format in ["alac", "flac", "wav", "aiff", "wavpack"] {
            let req = Request { url: "https://a.b/x".into(), audio: true, height: None, format, dir: "/out".into(), temp: "/t".into(), info_json: None };
            let a = args(&req, &Settings::default());
            let asked = a.iter().position(|x| x == "--audio-format").map(|i| a[i + 1].as_str());
            assert!(converted(format).is_some_and(|_| asked == Some("flac")) || asked == Some(format), "{format}: {asked:?}");
        }
        cases(3000, |rng| {
            // Codes come from the settings table: letters and dashes
            let code: String = match rng.coin() {
                true => (0..1 + rng.below(6)).map(|_| *rng.pick(&['a', 'e', 'n', 'z', 'h', '-'])).collect(),
                false => (*rng.pick(&["en", "es", "pt", "zh", "none", "vi"])).into(),
            };
            let base = if code == "none" { "en" } else { &code };
            for lang in srt_langs(&code).split(',') {
                assert!(!lang.contains('*'), "{lang}");
                assert!(lang == base || lang.starts_with(&format!("{base}-")), "{code:?}: {lang}");
            }
        });
    }

    /// B-22: Instagram counts as signed in only with a non-empty sessionid for Instagram itself.
    #[test]
    fn instagram_sign_in_needs_its_own_session() {
        cases(2000, |rng| {
            let found: Vec<cookies::StoredCookie> = (0..rng.below(5))
                .map(|_| cookies::StoredCookie {
                    name: (*rng.pick(&["sessionid", "csrftoken", "ds_user_id", "mid"])).into(),
                    value: (*rng.pick(&["", "v"])).into(),
                    domain: (*rng.pick(&[".instagram.com", "instagram.com", "evil.com", "www.instagram.com", "instagram.com.evil.com"])).into(),
                    path: "/".into(),
                    secure: true,
                    http_only: true,
                    expires: None,
                    host_only: false,
                })
                .collect();
            let real = found.iter().any(|c| c.name == "sessionid" && !c.value.is_empty() && ["instagram.com", "www.instagram.com"].contains(&c.domain.trim_start_matches('.')));
            assert_eq!(signed_in("instagram", &found), real, "{found:?}");
        });
    }

    /// B-28, I-33: a delivered file always ends Done, even if Pause or Stop was clicked as it
    /// finished; a failure never overwrites a row the user paused or stopped.
    #[test]
    fn job_states_follow_the_users_clicks() {
        let state = |n: usize| match n {
            0 => State::Queued,
            1 => State::Running,
            2 => State::Done("f".into()),
            3 => State::Failed("x".into()),
            4 => State::Stopped,
            5 => State::Paused,
            _ => State::Skipped,
        };
        cases(5000, |rng| {
            let shared = Shared::default();
            for _ in 0..1 + rng.below(8) {
                let (next, by_user) = (state(rng.below(7)), rng.coin());
                let before = std::mem::take(&mut shared.lock().unwrap().state);
                let was_halted = matches!(before, State::Paused | State::Stopped);
                shared.lock().unwrap().state = before;
                if by_user {
                    shared.lock().unwrap().state = next;
                    continue;
                }
                let done = matches!(next, State::Done(_));
                let next_name = std::mem::discriminant(&next);
                finish(&shared, next);
                let after = &shared.lock().unwrap().state;
                if done || !was_halted {
                    assert_eq!(std::mem::discriminant(after), next_name);
                } else {
                    assert!(matches!(after, State::Paused | State::Stopped));
                }
            }
        });
    }

    /// I-20: a forged "@f" line (a title holding a newline) can't point outside the job folder.
    #[test]
    fn printed_paths_stay_in_the_job_folder() {
        let temp = Path::new("/lupo/partial/3");
        assert_eq!(inside(temp, "/lupo/partial/3/v.mp4"), Some(temp.join("v.mp4")));
        for forged in ["/etc/passwd", "/lupo/partial/3/../4/v.mp4", "/lupo/partial/30/v.mp4", "/lupo/partial/3", "v.mp4", ""] {
            assert_eq!(inside(temp, forged), None, "{forged}");
        }
        cases(3000, |rng| {
            let printed = format!("{}{}", rng.pick(&["/lupo/partial/3/", "/lupo/", "/", ""]), rng.string(30));
            if let Some(path) = inside(temp, &printed) {
                assert!(path.starts_with(temp) && path != temp);
                assert!(path.components().all(|c| c != Component::ParentDir));
            }
        });
    }

    /// I-30: once the video is saved, a sidecar that can't follow doesn't fail the download.
    #[test]
    fn a_stuck_sidecar_doesnt_fail_a_saved_video() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/sidecar-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (temp, out) = (base.join("temp"), base.join("out"));
        fs::create_dir_all(temp.join("v.en.srt")).unwrap(); // a folder can't move onto a file name
        fs::write(temp.join("v.mp4"), "video").unwrap();
        fs::write(temp.join("v.jpg"), "picture").unwrap();
        let file = deliver(&temp.join("v.mp4"), &out, "keep both").unwrap();
        assert_eq!(fs::read_to_string(file).unwrap(), "video");
        assert_eq!(fs::read_to_string(out.join("v.jpg")).unwrap(), "picture");
        fs::remove_dir_all(base).unwrap();
    }

    /// B-02: a web page's preview picture (og:image) is never taken for the media it's about.
    #[test]
    fn pages_never_turn_into_their_preview_picture() {
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                while reader.read_line(&mut request).is_ok_and(|n| n > 2) {}
                let flag = |c: char| request.split_whitespace().nth(1).is_some_and(|p| p.contains(c));
                let mut body = String::from("<html><head>");
                for (c, tag) in [('i', "<meta property='og:image' content='/art.jpg'>"), ('v', "<meta property='og:video' content='/clip.mp4'>")] {
                    if flag(c) {
                        body.push_str(tag);
                    }
                }
                body.push_str("</head><body>");
                for (c, tag) in [('s', "<video src='/clip.mp4'></video>"), ('a', "<a href='/file.mp4'>get</a>")] {
                    if flag(c) {
                        body.push_str(tag);
                    }
                }
                let _ = write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            }
        });
        cases(16, |rng| {
            let flags: String = ['i', 'v', 's', 'a'].into_iter().filter(|_| rng.coin()).collect();
            let found = fallback(&format!("{root}/page-{flags}"), "none", "ipv4", 10, &RequestAuth::default(), true);
            let art = |url: &str| url.ends_with("/art.jpg");
            match found {
                Some(Fetched::Image(i)) => assert!(!art(&i.url), "{flags}"),
                Some(Fetched::Gallery(g)) => assert!(!g.items.iter().any(|i| art(&i.url)), "{flags}"),
                _ => {}
            }
        });
    }

}
