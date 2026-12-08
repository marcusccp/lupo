//! yt-dlp, ffmpeg/ffprobe, Deno and gallery-dl, downloaded into Lupo's folder on first run so the app
//! works on a fresh macOS, Windows or Linux machine (gallery-dl through pip on Intel Macs and Linux). yt-dlp is replaced on start when a newer
//! release is out, because YouTube changes often break older versions (HTTP 403).
//!
//! Each tool is unpacked into its own folder. yt-dlp uses its unpacked ("onedir") build:
//! the single-file build re-extracts itself on every run, and macOS re-scans that copy
//! each time (about 20 s per call instead of 0.5 s).

use crate::i18n::{t, tf};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};

/// What the setup is doing right now, for the tasks card. `None` while nothing is being downloaded.
#[derive(Clone, Default)]
pub struct Status {
    /// "setting up lupo", "updating lupo" or "updating dependencies"
    pub title: &'static str,
    pub text: String,
    pub percent: f32,
}
pub type Report = Arc<Mutex<Option<Status>>>;

pub fn report(r: &Report, title: &'static str, text: impl Into<String>, percent: f32) {
    *r.lock().unwrap() = Some(Status { title, text: text.into(), percent });
}

const EXE: &str = if cfg!(windows) { ".exe" } else { "" };
const ARM: bool = cfg!(target_arch = "aarch64");
const OS: &str = if cfg!(windows) { "win" } else if cfg!(target_os = "macos") { "macos" } else { "linux" };

/// The yt-dlp program inside its unpacked folder.
const YTDLP: &str = match (OS.as_bytes()[0], ARM) {
    (b'w', true) => "yt-dlp_arm64.exe",
    (b'w', false) => "yt-dlp.exe",
    (b'm', _) => "yt-dlp_macos",
    (_, true) => "yt-dlp_linux_aarch64",
    _ => "yt-dlp_linux",
};

fn dir() -> Option<PathBuf> {
    Some(crate::settings::app_dir()?.join("tools"))
}

/// A program inside an installed tool's folder.
fn binary(tool: &str, file: &str) -> Option<PathBuf> {
    find(&dir()?.join(tool), file)
}

/// A command that opens no console window. The Windows build is a GUI program, and every
/// console program it starts would otherwise flash a window.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// The PATH extractors run with: Lupo's own, plus Homebrew's folders, which apps opened
/// from Finder don't get.
fn search_path() -> Vec<PathBuf> {
    let mut path: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    path.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
    path
}

/// A program the computer already has, such as an ffmpeg the user installed.
fn on_path(program: &str) -> Option<PathBuf> {
    search_path().into_iter().map(|d| d.join(format!("{program}{EXE}"))).find(|p| p.is_file())
}

/// yt-dlp with Lupo's ffmpeg and Deno, falling back to the computer's own.
/// ffmpeg for Lupo's own conversions (WavPack, AIFF), from the same place yt-dlp gets it.
pub fn ffmpeg() -> Command {
    command(binary("ffmpeg", &format!("ffmpeg{EXE}")).or_else(|| on_path("ffmpeg")).unwrap_or("ffmpeg".into()))
}

pub fn ytdlp() -> Command {
    let mut cmd = command(binary("yt-dlp", YTDLP).or_else(|| on_path("yt-dlp")).unwrap_or("yt-dlp".into()));
    // Into a pipe, Windows' yt-dlp prints in the ANSI code page: a Vietnamese title isn't UTF-8 there
    cmd.args(["--encoding", "utf-8"]);
    if let Some(ffmpeg) = binary("ffmpeg", &format!("ffmpeg{EXE}")) {
        cmd.arg("--ffmpeg-location").arg(ffmpeg.parent().unwrap());
    }
    if let Some(deno) = binary("deno", &format!("deno{EXE}")) {
        cmd.arg("--js-runtimes").arg(format!("deno:{}", deno.display()));
    }
    cmd.env("PATH", std::env::join_paths(search_path()).unwrap_or_default());
    cmd
}

pub fn gallery_dl() -> Option<Command> {
    let path = binary("gallery-dl", &format!("gallery-dl{EXE}")).or_else(|| on_path("gallery-dl"))?;
    let mut cmd = command(path);
    cmd.env("PATH", std::env::join_paths(search_path()).unwrap_or_default());
    Some(cmd)
}

pub fn has_gallery_dl() -> bool {
    gallery_dl().is_some()
}

pub fn fetch(url: &str, to: &Path) -> bool {
    fetch_with_progress(url, to, |_| {})
}

/// Before any other curl flags: -q skips the user's ~/.curlrc, -g stops a site's URL with
/// {a,b} or [1-9] in it turning into many requests, --proto keeps every hop on http(s)
/// (tests also allow file://, to install updates from a local archive).
const CURL: [&str; 4] = ["-q", "-g", "--proto", if cfg!(test) { "=http,https,file" } else { "=http,https" }];

/// curl's progress bar ("###   45.2%") is parsed for the percentage.
pub fn fetch_with_progress(url: &str, to: &Path, progress: impl Fn(f32)) -> bool {
    // ponytail: curl ships with macOS, Windows 10+ and most Linux installs; swap for an HTTP crate if that bites
    let Ok(mut child) = command("curl")
        .args(CURL)
        .args(["-fSL", "-#", "--max-time", "600", "-o"])
        .arg(to)
        .arg(url)
        .stderr(Stdio::piped())
        .spawn()
    else {
        return false;
    };
    let mut bar = child.stderr.take().unwrap();
    let (mut buf, mut line) = ([0u8; 512], Vec::new());
    while let Ok(n @ 1..) = bar.read(&mut buf) {
        for &b in &buf[..n] {
            if b == b'\r' || b == b'\n' {
                if let Some(p) = percent(&line) {
                    progress(p);
                }
                line.clear();
            } else {
                line.push(b);
            }
        }
    }
    child.wait().is_ok_and(|s| s.success())
}

fn percent(line: &[u8]) -> Option<f32> {
    let p: f32 = std::str::from_utf8(line).ok()?.trim().rsplit(' ').next()?.strip_suffix('%')?.parse().ok()?;
    (0.0..=100.0).contains(&p).then_some(p)
}

/// Each tool: its folder name, the programs it must contain, and the files to download.
fn sources() -> Vec<(&'static str, Vec<String>, Vec<String>)> {
    let ytdlp_zip = match (OS, ARM) {
        ("win", true) => "yt-dlp_win_arm64.zip",
        ("win", false) => "yt-dlp_win.zip",
        ("macos", _) => "yt-dlp_macos.zip",
        (_, true) => "yt-dlp_linux_aarch64.zip",
        _ => "yt-dlp_linux.zip",
    };
    let ffmpeg = if OS == "macos" {
        // yt-dlp's own builds have no macOS version
        let arch = if ARM { "arm64" } else { "amd64" };
        ["ffmpeg", "ffprobe"].map(|b| format!("https://ffmpeg.martin-riedl.de/redirect/latest/macos/{arch}/release/{b}.zip")).to_vec()
    } else {
        let ext = if OS == "win" { "zip" } else { "tar.xz" };
        let arch = if ARM { "arm64" } else { "64" };
        vec![format!("https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-{OS}{arch}-gpl.{ext}")]
    };
    let deno = match (OS, ARM) {
        ("win", true) => "aarch64-pc-windows-msvc",
        ("win", false) => "x86_64-pc-windows-msvc",
        ("macos", true) => "aarch64-apple-darwin",
        ("macos", false) => "x86_64-apple-darwin",
        (_, true) => "aarch64-unknown-linux-gnu",
        _ => "x86_64-unknown-linux-gnu",
    };
    let mut sources = vec![
        ("yt-dlp", vec![YTDLP.into()], vec![format!("https://github.com/yt-dlp/yt-dlp/releases/latest/download/{ytdlp_zip}")]),
        ("ffmpeg", vec![format!("ffmpeg{EXE}"), format!("ffprobe{EXE}")], ffmpeg),
        ("deno", vec![format!("deno{EXE}")], vec![format!("https://github.com/denoland/deno/releases/latest/download/deno-{deno}.zip")]),
    ];
    let gallery = match (OS, ARM) {
        ("macos", true) => Some("gallery-dl_macos"),
        ("win", _) => Some("gallery-dl_windows.exe"),
        _ => None,
    };
    if let Some(asset) = gallery {
        sources.push(("gallery-dl", vec![format!("gallery-dl{EXE}")], vec![format!(
            "https://github.com/gdl-org/builds/releases/latest/download/{asset}"
        )]));
    }
    sources
}

/// What a finished setup did, for the last toast.
#[derive(Default, Debug, PartialEq)]
pub struct Outcome {
    pub installed: Vec<&'static str>,
    pub updated_to: Option<String>,
    pub errors: Vec<String>,
}

/// Installs whatever is missing and, if `update`, replaces yt-dlp when a newer release is out.
/// Blocking; progress goes to `r`.
pub fn ensure(update: bool, r: &Report) -> Outcome {
    match dir() {
        Some(dir) => ensure_in(&dir, update, r, &on_path),
        None => Outcome { errors: vec![t("no app folder").into()], ..Default::default() },
    }
}

/// `system` finds programs the computer already has; those aren't downloaded. A system yt-dlp
/// only counts while it is the newest release, since an old one is what breaks YouTube.
fn ensure_in(dir: &Path, update: bool, r: &Report, system: &dyn Fn(&str) -> Option<PathBuf>) -> Outcome {
    let mut out = Outcome::default();
    // The extractors and Deno share the first step. ffmpeg has its own.
    let mut steps: [Vec<_>; 2] = Default::default();
    for (tool, files, urls) in sources() {
        let installed = files.iter().all(|f| find(&dir.join(tool), f).is_some());
        // The unpacked yt-dlp build can't run `yt-dlp -U` ("not supported for unpackaged executables")
        let newer = if installed && update && tool == "yt-dlp" { newer_ytdlp(dir) } else { None };
        if installed && newer.is_none() {
            continue;
        }
        if !installed {
            let names: Vec<&str> = if tool == "yt-dlp" { vec!["yt-dlp"] } else { files.iter().map(|f| f.strip_suffix(EXE).unwrap_or(f)).collect() };
            let found: Option<Vec<PathBuf>> = names.iter().map(|n| system(n)).collect();
            if let Some(found) = found
                && (tool != "yt-dlp" || !update || latest_ytdlp().is_none_or(|latest| version(&found[0]).as_deref() == Some(latest.as_str())))
            {
                continue;
            }
        }
        steps[usize::from(tool == "ffmpeg")].push((tool, files, urls, newer));
    }
    let only_updates = steps.iter().flatten().all(|(.., newer)| newer.is_some());
    let title = if only_updates { "updating dependencies" } else { "setting up lupo" };
    let pending: Vec<_> = steps.into_iter().filter(|step| !step.is_empty()).collect();
    let count = pending.len();
    for (i, step) in pending.into_iter().enumerate() {
        let label = if count > 1 { format!(" ({}/{count})", i + 1) } else { String::new() };
        let total = step.iter().map(|(_, _, urls, _)| urls.len()).sum();
        let mut progress = Step { r, title, label, done: 0, total };
        for (tool, files, urls, newer) in step {
            match install(dir, tool, &files, &urls, &mut progress) {
                Ok(()) if newer.is_some() => out.updated_to = newer,
                Ok(()) => out.installed.push(tool),
                Err(e) => out.errors.push(format!("{tool}: {e}")),
            }
        }
    }
    if needs_pip_gallery()
        && find(&dir.join("gallery-dl"), "gallery-dl").is_none()
        && system("gallery-dl").is_none()
        && let Some(python) = pip_python(system)
    {
        report(r, "setting up lupo", tf("installing dependencies{}", &[&""]), 100.);
        // An extra: Lupo works without it, so a failure here isn't a broken setup
        match pip_gallery(dir, &python) {
            Ok(()) => out.installed.push("gallery-dl"),
            Err(e) => eprintln!("gallery-dl: {e}"),
        }
    }
    out
}

/// gdl-org/builds has no gallery-dl for Intel Macs or ARM Linux, and its Linux x64 build links
/// against a newer glibc than Ubuntu 22.04 / Debian 12 have, so it won't start there.
fn needs_pip_gallery() -> bool {
    matches!((OS, ARM), ("macos", false) | ("linux", _))
}

/// A Python that has pip. macOS's /usr/bin/python3 is only a stub until the command line tools
/// are installed, and running the stub opens their install window.
fn pip_python(system: &dyn Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let python = system("python3").or_else(|| on_path("python3"))?;
    let works = |cmd: &mut Command| cmd.stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    if OS == "macos" && python == Path::new("/usr/bin/python3") && !works(command("xcode-select").arg("-p")) {
        return None;
    }
    works(command(&python).args(["-m", "pip", "--version"])).then_some(python)
}

const PIP_LAUNCHER: &str = r#"import os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.realpath(__file__)), "pkgs"))
import gallery_dl
raise SystemExit(gallery_dl.main())
"#;

/// The launcher starts the Python pip installed for. Opened from Finder, `env python3` would find
/// macOS's stub first, which opens the command line tools' install window.
fn pip_launcher(python: &Path) -> String {
    // A #! line can't hold spaces
    let python = python.to_str().filter(|p| !p.contains(char::is_whitespace)).unwrap_or("/usr/bin/env python3");
    format!("#!{python}\n{PIP_LAUNCHER}")
}

/// Like `install`, but pip fetches the packages into Lupo's folder and a small script starts them.
fn pip_gallery(dir: &Path, python: &Path) -> Result<(), String> {
    let work = dir.join("gallery-dl.part");
    let build = || -> Result<(), String> {
        let err = |e: std::io::Error| e.to_string();
        let _ = fs::remove_dir_all(&work);
        let packages = work.join("pkgs");
        fs::create_dir_all(&packages).map_err(err)?;
        let out = command(python)
            .args(["-m", "pip", "install", "--no-input", "--disable-pip-version-check", "--quiet", "--target"])
            .arg(&packages)
            .arg("gallery-dl")
            .output()
            .map_err(err)?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        let launcher = work.join("gallery-dl");
        fs::write(&launcher, pip_launcher(python)).map_err(err)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).map_err(err)?;
        }
        let target = dir.join("gallery-dl");
        let _ = fs::remove_file(&target).or_else(|_| fs::remove_dir_all(&target));
        fs::rename(&work, target).map_err(err)
    };
    build().inspect_err(|_| {
        let _ = fs::remove_dir_all(&work);
    })
}

/// One step on the tasks card, such as "downloading dependencies (1/2)". Its bar covers every
/// download in the step.
struct Step<'a> {
    r: &'a Report,
    title: &'static str,
    label: String,
    done: usize,
    total: usize,
}

impl Step<'_> {
    /// `current` is how far the download in progress is, 0 to 100.
    fn show(&self, text: &str, current: f32) {
        let percent = (self.done as f32 * 100. + current) / self.total as f32;
        report(self.r, self.title, tf(text, &[&self.label]), percent);
    }
}

/// The latest release's version, when it isn't the installed one.
fn version(program: &Path) -> Option<String> {
    let out = command(program).arg("--version").output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn newer_ytdlp(dir: &Path) -> Option<String> {
    let current = version(&find(&dir.join("yt-dlp"), YTDLP)?)?;
    let latest = latest_ytdlp()?;
    (latest != current).then_some(latest)
}

/// GitHub answers /releases/latest with a redirect to /releases/tag/<version>.
fn latest_ytdlp() -> Option<String> {
    version_from_redirect(&redirect("https://github.com/yt-dlp/yt-dlp/releases/latest")?)
}

/// Where `url` redirects to, without following it.
pub fn redirect(url: &str) -> Option<String> {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let out = command("curl")
        .args(CURL)
        .args(["-fsS", "--max-time", "15", "-o", null, "-w", "%{redirect_url}"])
        .arg(url)
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn version_from_redirect(url: &str) -> Option<String> {
    let v = url.trim().rsplit_once("/tag/")?.1;
    (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')).then(|| v.to_string())
}

/// Downloads into `<tool>.part`, then renames it to `<tool>`. A failed attempt
/// deletes its `.part` folder, so nothing is left behind either way.
fn install(dir: &Path, tool: &str, files: &[String], urls: &[String], step: &mut Step) -> Result<(), String> {
    let work = dir.join(format!("{tool}.part"));
    let result = install_into(dir, &work, tool, files, urls, step);
    if result.is_err() {
        let _ = fs::remove_dir_all(&work);
    }
    result
}

fn install_into(dir: &Path, work: &Path, tool: &str, files: &[String], urls: &[String], step: &mut Step) -> Result<(), String> {
    let err = |e: std::io::Error| e.to_string();
    let _ = fs::remove_dir_all(work);
    fs::create_dir_all(work).map_err(err)?;
    for (i, url) in urls.iter().enumerate() {
        let archive = work.join(format!("download-{i}"));
        step.show("downloading dependencies{}", 0.);
        if !fetch_with_progress(url, &archive, |p| step.show("downloading dependencies{}", p)) {
            return Err(tf("couldn't download {}", &[url]));
        }
        step.show("installing dependencies{}", 100.);
        if [".zip", ".tar.xz", ".tar.gz"].iter().any(|ext| url.ends_with(ext)) {
            if !unpack(&archive, work) {
                return Err(tf("couldn't unpack {}", &[url]));
            }
            fs::remove_file(archive).map_err(err)?;
        } else {
            fs::rename(archive, work.join(&files[0])).map_err(err)?;
        }
        step.done += 1;
    }
    for file in files {
        let found = find(work, file).ok_or_else(|| tf("{} not in the download", &[file]))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&found, fs::Permissions::from_mode(0o755)).map_err(err)?;
        }
    }
    let target = dir.join(tool);
    // A single file here is the layout from older builds
    let _ = fs::remove_file(&target).or_else(|_| fs::remove_dir_all(&target));
    fs::rename(work, target).map_err(err)
}

/// zip and tar.xz. bsdtar (macOS, Windows 10+) reads both; GNU tar on Linux can't read zip,
/// so zips it refuses are unpacked here, and no unzip or Python is needed.
pub fn unpack(archive: &Path, to: &Path) -> bool {
    let ok = |cmd: &mut Command| cmd.stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    // Windows' own tar, not a GNU tar from Git or MSYS that may come first on PATH
    let tar = match std::env::var_os("SystemRoot") {
        Some(root) if cfg!(windows) => Path::new(&root).join("System32").join("tar.exe"),
        _ => PathBuf::from("tar"),
    };
    ok(command(tar).arg("-xf").arg(archive).arg("-C").arg(to)) || unzip(archive, to).is_some()
}

/// A plain zip reader: stored and deflated files, unix permissions kept (yt-dlp must stay
/// runnable). Paths that would land outside `to` are refused. No zip64: our zips are < 4 GB.
fn unzip(archive: &Path, to: &Path) -> Option<()> {
    let zip = fs::read(archive).ok()?;
    let u16_at = |i: usize| Some(u16::from_le_bytes(zip.get(i..i + 2)?.try_into().ok()?) as usize);
    let u32_at = |i: usize| Some(u32::from_le_bytes(zip.get(i..i + 4)?.try_into().ok()?) as usize);
    // The end record is the last thing in the file, after a comment of up to 64 KB
    let end = (0..zip.len().saturating_sub(21)).rev().take(65_557).find(|&i| u32_at(i) == Some(0x0605_4b50))?;
    let mut at = u32_at(end + 16)?;
    for _ in 0..u16_at(end + 10)? {
        if u32_at(at)? != 0x0201_4b50 {
            return None;
        }
        let (method, crc, packed, size) = (u16_at(at + 10)?, u32_at(at + 16)?, u32_at(at + 20)?, u32_at(at + 24)?);
        let (name_len, extra_len, comment_len) = (u16_at(at + 28)?, u16_at(at + 30)?, u16_at(at + 32)?);
        let (mode, local) = (u32_at(at + 38)? >> 16, u32_at(at + 42)?);
        let name = std::str::from_utf8(zip.get(at + 46..at + 46 + name_len)?).ok()?;
        at += 46 + name_len + extra_len + comment_len;

        let rel = Path::new(name.trim_end_matches('/'));
        if !rel.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
            return None;
        }
        let path = to.join(rel);
        if name.ends_with('/') {
            fs::create_dir_all(&path).ok()?;
            continue;
        }
        if u32_at(local)? != 0x0403_4b50 {
            return None;
        }
        let start = local + 30 + u16_at(local + 26)? + u16_at(local + 28)?;
        let data = zip.get(start..start + packed)?;
        let bytes = match method {
            0 => data.to_vec(),
            8 => {
                let mut out = Vec::with_capacity(size);
                flate2::read::DeflateDecoder::new(data).read_to_end(&mut out).ok()?;
                out
            }
            _ => return None,
        };
        let mut sum = flate2::Crc::new();
        sum.update(&bytes);
        if bytes.len() != size || sum.sum() as usize != crc {
            return None;
        }
        fs::create_dir_all(path.parent()?).ok()?;
        fs::write(&path, bytes).ok()?;
        #[cfg(unix)]
        if mode & 0o777 != 0 {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode as u32 & 0o777)).ok()?;
        }
        #[cfg(not(unix))]
        let _ = mode;
    }
    Some(())
}

/// Archives keep the programs in different subfolders.
fn find(dir: &Path, file: &str) -> Option<PathBuf> {
    let entries: Vec<_> = fs::read_dir(dir).ok()?.flatten().collect();
    // Check this folder before descending (yt-dlp's _internal holds thousands of files)
    entries.iter().find(|e| e.file_name() == file && e.path().is_file()).map(|e| e.path()).or_else(|| {
        entries.iter().filter(|e| e.path().is_dir() && e.file_name() != "_internal").find_map(|e| find(&e.path(), file))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ytdlp_prints_utf8() {
        let args: Vec<_> = ytdlp().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[..2], ["--encoding", "utf-8"]);
    }

    #[test]
    fn step_bar_only_moves_forward() {
        let r = Report::default();
        let mut step = Step { r: &r, title: "setting up lupo", label: " (2/2)".into(), done: 0, total: 2 };
        let percent = || r.lock().unwrap().as_ref().unwrap().percent;
        let mut last = 0.;
        for _ in 0..step.total {
            for current in [0., 37.5, 100.] {
                step.show("downloading dependencies{}", current);
                assert!(percent() >= last && percent() <= 100.);
                last = percent();
            }
            step.done += 1;
        }
        assert_eq!(last, 100.);
        assert_eq!(r.lock().unwrap().as_ref().unwrap().text, "downloading dependencies (2/2)");
    }

    #[test]
    fn parsing() {
        assert_eq!(version_from_redirect("https://github.com/yt-dlp/yt-dlp/releases/tag/2026.11.23\n"), Some("2026.11.23".into()));
        assert_eq!(version_from_redirect("https://github.com/yt-dlp/yt-dlp/releases/tag/../../x"), None);
        assert_eq!(version_from_redirect(""), None);
        assert_eq!(percent(b"######################                       45.2%"), Some(45.2));
        assert_eq!(percent(b"  100.0%"), Some(100.));
        assert_eq!(percent(b"curl: (22) 404"), None);
        assert_eq!(percent(b"250%"), None);
    }

    /// A zip as GitHub's release zips are laid out: (name, bytes, unix mode, deflated?)
    fn zip_of(files: &[(&str, &[u8], u32, bool)]) -> Vec<u8> {
        use std::io::Write;
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for &(name, data, mode, deflate) in files {
            let packed = if deflate {
                let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let mut crc = flate2::Crc::new();
            crc.update(data);
            let fields = |sig: u32| {
                let mut h = sig.to_le_bytes().to_vec();
                for v in [20u16, 0, if deflate { 8 } else { 0 }, 0, 0] {
                    h.extend(v.to_le_bytes());
                }
                for v in [crc.sum(), packed.len() as u32, data.len() as u32] {
                    h.extend(v.to_le_bytes());
                }
                h
            };
            let offset = out.len() as u32;
            out.extend(fields(0x0403_4b50));
            out.extend([(name.len() as u16).to_le_bytes(), [0, 0]].concat());
            out.extend(name.as_bytes());
            out.extend(&packed);
            let mut c = fields(0x0201_4b50);
            c.splice(4..4, 20u16.to_le_bytes()); // "made by" comes before the shared fields here
            for v in [name.len() as u16, 0, 0, 0, 0] {
                c.extend(v.to_le_bytes());
            }
            c.extend((mode << 16).to_le_bytes());
            c.extend(offset.to_le_bytes());
            c.extend(name.as_bytes());
            central.extend(c);
        }
        let (cd_at, cd_len, n) = (out.len() as u32, central.len() as u32, files.len() as u16);
        out.extend(central);
        out.extend(0x0605_4b50u32.to_le_bytes());
        for v in [0u16, 0, n, n] {
            out.extend(v.to_le_bytes());
        }
        out.extend([cd_len.to_le_bytes(), cd_at.to_le_bytes()].concat());
        out.extend(b"\0\0");
        out
    }

    /// Bug: on Linux without unzip or Python, the dependencies couldn't be unpacked at all.
    #[test]
    fn unzips_without_other_programs() {
        let dir = std::env::temp_dir().join("lupo-unzip-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let big = b"yt-dlp ".repeat(5000);
        let archive = dir.join("a.zip");
        fs::write(&archive, zip_of(&[("yt-dlp_linux/", b"", 0o755, false), ("yt-dlp_linux/yt-dlp", &big, 0o755, true), ("yt-dlp_linux/_internal/x.txt", b"hi", 0o644, false)])).unwrap();
        let out = dir.join("out");
        assert!(unzip(&archive, &out).is_some());
        assert_eq!(fs::read(out.join("yt-dlp_linux/yt-dlp")).unwrap(), big);
        assert_eq!(fs::read(out.join("yt-dlp_linux/_internal/x.txt")).unwrap(), b"hi");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(out.join("yt-dlp_linux/yt-dlp")).unwrap().permissions().mode() & 0o777, 0o755);
        }

        // Nothing may land outside the folder, and a damaged file is refused
        for name in ["../evil", "/evil", "a/../../evil"] {
            fs::write(&archive, zip_of(&[(name, b"x", 0o644, false)])).unwrap();
            assert!(unzip(&archive, &dir.join("out2")).is_none(), "{name}");
        }
        assert!(!dir.join("evil").exists());
        let mut broken = zip_of(&[("f", b"hello", 0o644, false)]);
        broken[30 + 1] ^= 1; // a byte of the file's contents
        fs::write(&archive, broken).unwrap();
        assert!(unzip(&archive, &dir.join("out3")).is_none());
        // Random bytes never panic
        let mut rng = crate::check::Rng::new(5);
        for _ in 0..300 {
            let mut z = zip_of(&[("d/", b"", 0o755, false), ("d/f", b"data data data", 0o644, true)]);
            for _ in 0..rng.below(4) + 1 {
                let i = rng.below(z.len());
                z[i] = rng.below(256) as u8;
            }
            fs::write(&archive, z).unwrap();
            let _ = unzip(&archive, &dir.join("out4"));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The real release zips, unpacked here and by tar, must give the same files byte for byte.
    #[test]
    #[ignore = "downloads about 80 MB"]
    fn unzips_real_release_zips() {
        let dir = std::env::temp_dir().join("lupo-unzip-real");
        let _ = fs::remove_dir_all(&dir);
        for url in [
            "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux.zip",
            "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-unknown-linux-gnu.zip",
        ] {
            let (archive, ours, theirs) = (dir.join("a.zip"), dir.join("ours"), dir.join("theirs"));
            let _ = (fs::remove_dir_all(&ours), fs::remove_dir_all(&theirs));
            fs::create_dir_all(&theirs).unwrap();
            assert!(fetch(url, &archive), "{url}");
            assert!(unzip(&archive, &ours).is_some(), "{url}");
            assert!(Command::new("tar").arg("-xf").arg(&archive).arg("-C").arg(&theirs).status().unwrap().success());
            let files = |root: &Path| {
                let mut all = Vec::new();
                let mut stack = vec![root.to_path_buf()];
                while let Some(d) = stack.pop() {
                    for e in fs::read_dir(d).unwrap().flatten() {
                        if e.file_type().unwrap().is_dir() {
                            stack.push(e.path());
                        } else {
                            all.push(e.path().strip_prefix(root).unwrap().to_path_buf());
                        }
                    }
                }
                all.sort();
                all
            };
            let list = files(&theirs);
            assert!(!list.is_empty());
            assert_eq!(files(&ours), list, "{url}");
            for f in &list {
                assert_eq!(fs::read(ours.join(f)).unwrap(), fs::read(theirs.join(f)).unwrap(), "{}", f.display());
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
                    assert_eq!(mode(ours.join(f)), mode(theirs.join(f)), "{}", f.display());
                }
            }
            println!("{url}: {} files identical", list.len());
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Programs the computer already has are used, not downloaded again.
    #[test]
    fn skips_what_the_computer_has() {
        let dir = std::env::temp_dir().join("lupo-skip-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let r = Report::default();
        // No network needed: nothing is missing
        assert_eq!(ensure_in(&dir, false, &r, &|n| Some(PathBuf::from(n))), Outcome::default());
        assert!(r.lock().unwrap().is_none(), "no setup card");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A download that fails leaves no .part folder or half-downloaded archive behind.
    #[test]
    fn failed_install_leaves_nothing() {
        let dir = std::env::temp_dir().join("lupo-failed-install");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let r = Report::default();
        let mut step = Step { r: &r, title: "", label: String::new(), done: 0, total: 1 };
        assert!(install(&dir, "x", &["x".into()], &["http://127.0.0.1:9/nothing.zip".into()], &mut step).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn installs_a_standalone_binary() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/lupo-raw-install-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let raw = dir.join(format!("release-binary{EXE}"));
        let bytes = b"standalone release bytes";
        fs::write(&raw, bytes).unwrap();
        let url = url::Url::from_file_path(raw).unwrap().to_string();
        let file = format!("gallery-dl{EXE}");
        let r = Report::default();
        let mut step = Step { r: &r, title: "", label: String::new(), done: 0, total: 1 };
        install(&dir, "gallery-dl", std::slice::from_ref(&file), &[url], &mut step).unwrap();
        let installed = dir.join("gallery-dl").join(file);
        assert_eq!(fs::read(&installed).unwrap(), bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(installed).unwrap().permissions().mode() & 0o777, 0o755);
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        assert_eq!(fs::read_dir(dir.join("gallery-dl")).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    /// Offline: a stand-in Python plays pip, then the computer's own runs the launcher.
    #[cfg(unix)]
    #[test]
    fn pip_gallery_installs_a_launcher() {
        use std::os::unix::fs::PermissionsExt;
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/lupo-pip-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("tools");
        fs::create_dir_all(&dir).unwrap();
        let fake = |name: &str, script: &str| {
            let path = root.join(name);
            fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };

        assert!(pip_gallery(&dir, &fake("broken", "exit 1")).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "no .part left behind");

        let pip = fake(
            "python3",
            r#"while [ "$1" != "--target" ]; do shift; done
mkdir -p "$2/gallery_dl"
printf 'def main():\n    print("from pkgs")\n    return 0\n' > "$2/gallery_dl/__init__.py""#,
        );
        pip_gallery(&dir, &pip).unwrap();
        let left: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["gallery-dl"]);
        let launcher = find(&dir.join("gallery-dl"), "gallery-dl").unwrap();
        assert_eq!(launcher, dir.join("gallery-dl/gallery-dl"));
        assert_eq!(fs::read_to_string(&launcher).unwrap(), format!("#!{}\n{PIP_LAUNCHER}", pip.display()));
        assert!(pip_launcher(Path::new("/a b/python3")).starts_with("#!/usr/bin/env python3\n"));
        assert_eq!(fs::metadata(&launcher).unwrap().permissions().mode() & 0o777, 0o755);
        assert!(dir.join("gallery-dl/pkgs/gallery_dl/__init__.py").is_file());
        // The stand-in can't run Python, so the computer's own runs the launcher's script
        if let Some(python) = on_path("python3") {
            let out = command(python).arg(&launcher).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), "from pkgs\n", "{}", String::from_utf8_lossy(&out.stderr));
        }
        fs::remove_dir_all(root).unwrap();
    }

    /// The real pip install, as Intel Macs and Linux get it.
    #[test]
    #[ignore = "downloads gallery-dl from PyPI"]
    fn pip_installs_the_real_gallery_downloader() {
        let dir = std::env::temp_dir().join("lupo-pip-real");
        let _ = fs::remove_dir_all(&dir);
        pip_gallery(&dir, &pip_python(&|_| None).expect("python3 with pip")).unwrap();
        let out = command(find(&dir.join("gallery-dl"), "gallery-dl").unwrap()).arg("--version").output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        println!("version {}", String::from_utf8_lossy(&out.stdout).trim());
        assert!(!dir.join("gallery-dl.part").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Whatever curl or GitHub send back, the toast only ever gets 0-100% and a dotted number.
    #[test]
    fn parsers_stay_in_range() {
        crate::check::cases(5000, |rng| {
            let line = rng.string(30);
            if let Some(p) = percent(line.as_bytes()) {
                assert!((0.0..=100.0).contains(&p), "{line:?}");
            }
            let url = format!("https://github.com/x/releases/tag/{}", rng.string(12));
            if let Some(v) = version_from_redirect(&url) {
                assert!(!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || b == b'.'), "{v:?}");
            }
            let p = rng.below(1001) as f32 / 10.;
            assert_eq!(percent(format!("####   {p:.1}%").as_bytes()), Some((p * 10.).round() / 10.));
        });
    }

    /// A clean install of all supported tools, as a new user gets it. CI runs this on each OS.
    #[test]
    #[ignore = "downloads about 200 MB"]
    fn installs_everything() {
        let dir = std::env::temp_dir().join("lupo-install-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let r = Report::default();
        let out = ensure_in(&dir, false, &r, &|_| None);
        let sources = sources();
        let mut expected: Vec<_> = sources.iter().map(|(tool, _, _)| *tool).collect();
        expected.sort_by_key(|tool| *tool == "ffmpeg");
        let pip_gallery = needs_pip_gallery() && pip_python(&|_| None).is_some();
        if pip_gallery {
            expected.push("gallery-dl");
        }
        assert_eq!(out, Outcome { installed: expected.clone(), ..Default::default() });
        // Only the tool folders: no archives, no .part folders
        let mut left: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        expected.sort_unstable();
        assert_eq!(left, expected);
        let mut checks: Vec<_> = sources.into_iter().map(|(tool, files, _)| (tool, files)).collect();
        if pip_gallery {
            checks.push(("gallery-dl", vec![format!("gallery-dl{EXE}")]));
        }
        for (tool, files) in checks {
            for file in files {
                let path = find(&dir.join(tool), &file).unwrap();
                let flag = if tool == "ffmpeg" { "-version" } else { "--version" };
                let out = command(&path).arg(flag).output().unwrap();
                assert!(out.status.success(), "{} {flag}: {}", path.display(), String::from_utf8_lossy(&out.stderr).trim());
                println!("{}", String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or_default());
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Installs an old yt-dlp in a scratch folder, then checks `ensure_in` replaces it with the latest.
    #[test]
    #[ignore = "downloads yt-dlp twice"]
    fn updates_old_ytdlp() {
        let dir = std::env::temp_dir().join("lupo-update-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Only yt-dlp needs a real executable in this test.
        let system = |tool: &str| (tool != "yt-dlp").then(|| PathBuf::from(tool));
        let (tool, files, urls) = sources().into_iter().next().unwrap();
        let old = urls[0].replace("latest/download", "download/2026.10.21");
        let r = Report::default();
        let mut step = Step { r: &r, title: "setting up lupo", label: String::new(), done: 0, total: 1 };
        install(&dir, tool, &files, &[old], &mut step).unwrap();
        let version = |d: &Path| {
            let out = Command::new(find(&d.join("yt-dlp"), YTDLP).unwrap()).arg("--version").output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        assert_eq!(version(&dir), "2026.10.21");

        let latest = latest_ytdlp().unwrap();
        let out = ensure_in(&dir, true, &r, &system);
        assert_eq!(out, Outcome { updated_to: Some(latest.clone()), ..Default::default() });
        assert_eq!(version(&dir), latest);
        let status = r.lock().unwrap().clone().unwrap();
        assert_eq!((status.title, status.text.as_str(), status.percent), ("updating dependencies", "installing dependencies", 100.));
        // Already current: no download
        assert_eq!(ensure_in(&dir, true, &r, &system), Outcome::default());
        fs::remove_dir_all(&dir).unwrap();
    }
}
