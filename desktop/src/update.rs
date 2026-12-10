//! Lupo updating itself on start: when GitHub has a newer release, download it, check that the
//! new program runs and reports that version, swap it in and restart. Nothing is downloading yet
//! at that point, so no work is lost.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    i18n::{t, tf},
    tools::{self, Report},
};

const REPO: &str = "https://github.com/marcusccp/lupo";
const EXE: &str = if cfg!(windows) { ".exe" } else { "" };

/// What on disk an update replaces.
#[derive(Debug, PartialEq)]
pub enum Target {
    /// macOS: the Lupo.app folder
    App(PathBuf),
    /// Linux (install.sh) and Windows: the program file
    Binary(PathBuf),
    /// Linux: the AppImage file
    AppImage(PathBuf),
}

#[derive(Debug, PartialEq)]
pub enum Update {
    /// Already current, a development build, or GitHub couldn't be reached
    None,
    /// Swapped in; run this to restart
    Installed(Target),
    /// Newer, but Lupo can't write where it is installed (a .deb, .rpm or "everyone" install)
    Available(String),
    Failed(String),
}

/// Checks and, if possible, installs a newer release. Blocking; progress goes to `r`.
pub fn run(r: &Report) -> Update {
    let Some(target) = target() else { return Update::None };
    let Some(version) = latest().filter(|v| newer(v, env!("CARGO_PKG_VERSION"))) else { return Update::None };
    if !writable(parent(&target)) {
        return Update::Available(version);
    }
    let url = format!("{REPO}/releases/download/desktop-v{version}/{}", asset(&target));
    match install(&url, target, &version, r) {
        Ok(target) => Update::Installed(target),
        Err(e) => Update::Failed(e),
    }
}

/// Starts the new version; the caller quits.
pub fn restart(target: &Target) {
    let _ = match target {
        // -n: a new copy, even though this one is still running for a moment
        Target::App(app) => tools::command("open").arg("-n").arg(app).args(["--args", "--updated"]).spawn(),
        Target::Binary(path) | Target::AppImage(path) => tools::command(path).arg("--updated").spawn(),
    };
}

/// Deletes the previous program Windows couldn't remove while it was running.
pub fn clean_up() {
    if cfg!(windows)
        && let Ok(exe) = std::env::current_exe()
    {
        let _ = fs::remove_file(exe.with_extension("exe.old"));
    }
}

/// None for development builds, which must never be overwritten.
fn target() -> Option<Target> {
    if cfg!(debug_assertions) {
        return None;
    }
    let appimage = std::env::var_os("APPIMAGE").filter(|_| cfg!(target_os = "linux"));
    target_of(std::env::current_exe().ok()?, appimage)
}

fn target_of(exe: PathBuf, appimage: Option<OsString>) -> Option<Target> {
    if let Some(path) = appimage {
        return Some(Target::AppImage(path.into()));
    }
    if cfg!(target_os = "macos") {
        let app = exe.parent()?.parent()?.parent()?;
        return (app.extension()? == "app").then(|| Target::App(app.into()));
    }
    // `cargo run --release` runs from target/
    (!exe.components().any(|c| c.as_os_str() == "target")).then_some(Target::Binary(exe))
}

fn parent(target: &Target) -> &Path {
    let (Target::App(p) | Target::Binary(p) | Target::AppImage(p)) = target;
    p.parent().unwrap_or(Path::new("."))
}

fn writable(dir: &Path) -> bool {
    let probe = dir.join(".lupo-write-test");
    let ok = fs::write(&probe, "").is_ok();
    let _ = fs::remove_file(probe);
    ok
}

/// The release file for this system; the same names install.sh and install.ps1 use.
fn asset(target: &Target) -> String {
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    match target {
        Target::App(_) => format!("lupo-macos-{arch}.tar.gz"),
        Target::AppImage(_) => format!("lupo-linux-{arch}.AppImage"),
        Target::Binary(_) if cfg!(windows) => format!("lupo-windows-{arch}.zip"),
        Target::Binary(_) => format!("lupo-linux-{arch}.tar.gz"),
    }
}

fn latest() -> Option<String> {
    release_version(&tools::redirect(&format!("{REPO}/releases/latest"))?)
}

/// ".../releases/tag/desktop-v1.2.3" -> "1.2.3"
fn release_version(url: &str) -> Option<String> {
    let v = url.trim().rsplit_once("/tag/desktop-v")?.1;
    parts(v).map(|_| v.to_string())
}

fn parts(version: &str) -> Option<[u32; 3]> {
    let mut numbers = version.split('.').map(|n| n.parse().ok().filter(|_| n.bytes().all(|b| b.is_ascii_digit())));
    let parts = [numbers.next()??, numbers.next()??, numbers.next()??];
    numbers.next().is_none().then_some(parts)
}

/// Only ever forwards: an older or unreadable version is never installed.
pub(crate) fn newer(latest: &str, current: &str) -> bool {
    matches!((parts(latest), parts(current)), (Some(a), Some(b)) if a > b)
}

/// Downloads next to the target (same disk, so the swap is a rename), checks it, swaps it in.
fn install(url: &str, target: Target, version: &str, r: &Report) -> Result<Target, String> {
    let err = |e: std::io::Error| e.to_string();
    let work = parent(&target).join(".lupo-update");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(err)?;
    let result = (|| {
        // Two steps on one bar: the download fills the first half, checking the files the rest
        let title = "updating lupo";
        let name = format!("lupo {version}");
        let what = format!("{} (1/2)", tf("downloading {}", &[&name]));
        let check = format!("{} (2/2)", t("checking files"));
        let archive = work.join("download");
        tools::report(r, title, &what, 0.);
        if !tools::fetch_with_progress(url, &archive, |p| tools::report(r, title, &what, p / 2.)) {
            return Err(tf("couldn't download {}", &[&name]));
        }
        tools::report(r, title, &check, 50.);
        let (new, program) = match &target {
            Target::AppImage(_) => (archive.clone(), archive.clone()),
            _ => {
                if !tools::unpack(&archive, &work) {
                    return Err(t("couldn't unpack the update").into());
                }
                tools::report(r, title, &check, 75.);
                match &target {
                    Target::App(_) => (work.join("Lupo.app"), work.join("Lupo.app/Contents/MacOS/lupo")),
                    _ => (work.join(format!("lupo{EXE}")), work.join(format!("lupo{EXE}"))),
                }
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).map_err(err)?;
        }
        if reported_version(&program).as_deref() != Some(version) {
            return Err(t("the downloaded update doesn't run").into());
        }
        swap(&new, &target, &work).map_err(err)?;
        // Long enough to read before Lupo closes and reopens as the new version
        tools::report(r, title, t("completed! you may now use lupo!"), 100.);
        std::thread::sleep(Duration::from_millis(900));
        Ok(())
    })();
    let _ = fs::remove_dir_all(&work);
    result.map(|()| target)
}

/// `program --version`, giving up after 30 s so a broken download can't hang the start. Its
/// output is read while it runs: a program printing more than a pipe holds can't stall it.
fn reported_version(program: &Path) -> Option<String> {
    let ran = crate::engine::run_capped(tools::command(program).arg("--version"), Duration::from_secs(30), 1 << 20, None).ok()?;
    ran.status.success().then(|| String::from_utf8_lossy(&ran.stdout).trim().to_string())
}

/// Puts `new` where the target is. On failure the old version is still in place.
fn swap(new: &Path, target: &Target, work: &Path) -> std::io::Result<()> {
    match target {
        // A folder can't be renamed over another, so move the old one aside first
        Target::App(app) => {
            let old = work.join("old.app");
            fs::rename(app, &old)?;
            fs::rename(new, app).inspect_err(|_| {
                let _ = fs::rename(&old, app);
            })
        }
        // Windows can rename a running program but not overwrite it
        Target::Binary(path) if cfg!(windows) => {
            let old = path.with_extension("exe.old");
            let _ = fs::remove_file(&old);
            fs::rename(path, &old)?;
            fs::rename(new, path).inspect_err(|_| {
                let _ = fs::rename(&old, path);
            })
        }
        Target::Binary(path) | Target::AppImage(path) => fs::rename(new, path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::cases;

    #[test]
    fn versions() {
        assert_eq!(release_version("https://github.com/marcusccp/lupo/releases/tag/desktop-v0.1.1\n"), Some("0.1.1".into()));
        for bad in ["", "https://github.com/marcusccp/lupo/releases", "x/tag/desktop-v1.2", "x/tag/desktop-v1.2.3.4", "x/tag/desktop-v../../x", "x/tag/desktop-v+1.2.3"] {
            assert_eq!(release_version(bad), None, "{bad}");
        }
        assert!(newer("0.1.1", "0.1.0") && newer("0.10.0", "0.9.9") && newer("1.0.0", "0.99.99"));
        assert!(!newer("0.1.0", "0.1.0") && !newer("0.1.0", "0.1.1") && !newer("junk", "0.1.0"));
    }

    /// An update never goes backwards, and never "updates" to the version already running.
    #[test]
    fn only_forwards() {
        cases(3000, |rng| {
            let mut v = || format!("{}.{}.{}", rng.below(3), rng.below(12), rng.below(12));
            let (a, b) = (v(), v());
            assert!(!newer(&a, &a));
            assert!(!(newer(&a, &b) && newer(&b, &a)), "{a} {b}");
            assert_eq!(newer(&a, &b), parts(&a) > parts(&b));
            let junk = rng.string(10);
            if parts(&junk).is_none() {
                assert!(!newer(&junk, &a) && !newer(&a, &junk));
            }
        });
    }

    #[test]
    fn development_builds_are_left_alone() {
        assert_eq!(target(), None); // tests are debug builds
        assert_eq!(target_of("/home/a/lupo/desktop/target/release/lupo".into(), None), None);
        if cfg!(target_os = "macos") {
            let app = target_of("/Applications/Lupo.app/Contents/MacOS/lupo".into(), None);
            assert_eq!(app, Some(Target::App("/Applications/Lupo.app".into())));
        }
    }

    /// A fake program that answers --version, packed the way a release is, then installed over
    /// an old one. A download that reports the wrong version must leave the old one in place.
    #[cfg(unix)]
    #[test]
    fn swaps_only_a_working_update() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join("lupo-update-swap-test");
        let _ = fs::remove_dir_all(&root);
        let (pack, home) = (root.join("pack"), root.join("home"));
        let script = |path: &Path, says: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("#!/bin/sh\necho {says}\n")).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let in_app = "Lupo.app/Contents/MacOS/lupo";
        for (name, target, inside) in [
            ("bin", Target::Binary(home.join("lupo")), "lupo"),
            ("app", Target::App(home.join("Lupo.app")), in_app),
        ] {
            let installed = home.join(inside);
            script(&installed, "0.1.0");
            let dir = pack.join(name);
            script(&dir.join(inside), "0.2.0");
            let archive = root.join(format!("{name}.tar.gz"));
            let top = if name == "app" { "Lupo.app" } else { "lupo" };
            assert!(tools::command("tar").arg("-czf").arg(&archive).arg("-C").arg(&dir).arg(top).status().unwrap().success());
            let url = format!("file://{}", archive.display());
            let r = Report::default();

            let wrong = match &target {
                Target::App(p) => Target::App(p.clone()),
                Target::Binary(p) | Target::AppImage(p) => Target::Binary(p.clone()),
            };
            assert!(install(&url, wrong, "0.3.0", &r).is_err());
            assert_eq!(reported_version(&installed).as_deref(), Some("0.1.0"), "{name}: old one kept");

            install(&url, target, "0.2.0", &r).unwrap();
            assert_eq!(reported_version(&installed).as_deref(), Some("0.2.0"), "{name}: replaced");
            assert!(!home.join(".lupo-update").exists());
        }
        fs::remove_dir_all(&root).unwrap();
    }

    /// I-32: a program that floods its output while printing a version still answers quickly.
    #[cfg(unix)]
    #[test]
    fn version_probe_survives_floods() {
        use std::os::unix::fs::PermissionsExt;
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/lupo-flood-{}", std::process::id()));
        fs::write(&script, "#!/bin/sh\nhead -c 300000 /dev/zero | tr '\\0' x >&2\necho 1.2.3\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let start = std::time::Instant::now();
        assert_eq!(reported_version(&script).as_deref(), Some("1.2.3"));
        assert!(start.elapsed() < Duration::from_secs(10));
        fs::remove_file(script).unwrap();
    }
}
