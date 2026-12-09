use ::image::{Frame, ImageFormat, RgbaImage};
use gpui_kit::RenderImage;
use std::{
    io::{self, Read as _},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

const PICTURES: [&str; 6] = ["png", "jpg", "jpeg", "webp", "gif", "bmp"];
const VIDEOS: [&str; 6] = ["mp4", "webm", "mov", "mkv", "m4v", "avi"];
const FRAME_INTERVAL: Duration = Duration::from_micros(41_667);

pub fn is_picture(path: &Path) -> bool {
    has_extension(path, &PICTURES)
}

pub fn is_video(path: &Path) -> bool {
    has_extension(path, &VIDEOS)
}

pub fn is_supported(path: &Path) -> bool {
    is_picture(path) || is_video(path)
}

fn has_extension(path: &Path, supported: &[&str]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            supported
                .iter()
                .any(|item| extension.eq_ignore_ascii_case(item))
        })
}

#[derive(Default)]
struct FrameSlot {
    frame: Option<Arc<RenderImage>>,
    version: u64,
}

pub struct VideoBackground {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    slot: Arc<Mutex<FrameSlot>>,
}

impl VideoBackground {
    pub fn start(path: PathBuf) -> Self {
        let video = Self {
            path,
            stop: Arc::new(AtomicBool::new(false)),
            active: Arc::new(AtomicBool::new(false)),
            child: Arc::new(Mutex::new(None)),
            slot: Arc::new(Mutex::new(FrameSlot::default())),
        };
        let path = video.path.clone();
        let stop = Arc::clone(&video.stop);
        let active = Arc::clone(&video.active);
        let child = Arc::clone(&video.child);
        let slot = Arc::clone(&video.slot);
        thread::spawn(move || {
            play(&path, &stop, &active, &child, &slot);
            kill_and_reap(&child);
        });
        video
    }

    pub fn set_active(&self, active: bool) {
        self.active.store(active, Relaxed);
    }

    pub fn take_if_newer(&self, seen_version: &mut u64) -> Option<Arc<RenderImage>> {
        let slot = self.slot.lock().unwrap();
        if slot.version == *seen_version {
            return None;
        }
        *seen_version = slot.version;
        slot.frame.clone()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for VideoBackground {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        kill_and_reap(&self.child);
    }
}

fn spawn_decoder(
    command: &mut Command,
    stop: &AtomicBool,
    child: &Mutex<Option<Child>>,
) -> io::Result<ChildStdout> {
    // Spawn under the same lock as Drop so it cannot miss a newly started decoder.
    let mut child = child.lock().unwrap();
    if stop.load(Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let decoder = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let decoder = child.insert(decoder);
    Ok(decoder.stdout.take().expect("decoder stdout is piped"))
}

fn kill_and_reap(child: &Mutex<Option<Child>>) {
    // Hold the lock until reaped so Drop waits even if the worker got here first.
    let mut child = child.lock().unwrap();
    if let Some(mut decoder) = child.take() {
        let _ = decoder.kill();
        let _ = decoder.wait();
    }
}

fn wait_for_poster(stop: &AtomicBool, child: &Mutex<Option<Child>>) -> Option<ExitStatus> {
    while !stop.load(Relaxed) {
        {
            // Leave the lock available for Drop if stdout closes before the decoder exits.
            let mut child = child.lock().unwrap();
            if let Some(status) = child.as_mut()?.try_wait().ok()? {
                child.take();
                return Some(status);
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    None
}

fn poster(path: &Path, stop: &AtomicBool, child: &Mutex<Option<Child>>) -> Option<RgbaImage> {
    let mut command = crate::tools::ffmpeg();
    command.args(["-v", "error", "-i"]).arg(path).args([
        "-frames:v",
        "1",
        "-vf",
        "scale='min(1280,iw)':'min(720,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2",
        "-f",
        "image2pipe",
        "-vcodec",
        "png",
        "pipe:1",
    ]);
    let mut stdout = spawn_decoder(&mut command, stop, child).ok()?;
    let mut bytes = Vec::new();
    stdout.read_to_end(&mut bytes).ok()?;
    if !wait_for_poster(stop, child)?.success() || stop.load(Relaxed) {
        return None;
    }
    let mut image = ::image::load_from_memory_with_format(&bytes, ImageFormat::Png)
        .ok()?
        .into_rgba8();
    if image.width() == 0 || image.height() == 0 {
        return None;
    }
    rgba_to_bgra(image.as_mut());
    Some(image)
}

fn rgba_to_bgra(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

fn publish(slot: &Mutex<FrameSlot>, image: RgbaImage) {
    let frame = Arc::new(RenderImage::new(vec![Frame::new(image)]));
    let mut slot = slot.lock().unwrap();
    slot.frame = Some(frame);
    slot.version += 1;
}

fn play(
    path: &Path,
    stop: &AtomicBool,
    active: &AtomicBool,
    child: &Mutex<Option<Child>>,
    slot: &Mutex<FrameSlot>,
) {
    let Some(poster) = poster(path, stop, child) else {
        return;
    };
    let (width, height) = poster.dimensions();
    publish(slot, poster);

    let mut command = crate::tools::ffmpeg();
    command
        .args(["-v", "error", "-stream_loop", "-1", "-i"])
        .arg(path)
        .args([
            "-an",
            "-sn",
            "-dn",
            "-vf",
            &format!("fps=24,scale={width}:{height}:flags=bilinear"),
            "-pix_fmt",
            "bgra",
            "-f",
            "rawvideo",
            "pipe:1",
        ]);
    let Ok(mut stdout) = spawn_decoder(&mut command, stop, child) else {
        return;
    };

    let frame_len = width as usize * height as usize * 4;
    let mut next_frame = Instant::now();
    while !stop.load(Relaxed) {
        if !active.load(Relaxed) {
            // Let pipe backpressure pause the decoder while the wallpaper is still.
            thread::sleep(Duration::from_millis(80));
            continue;
        }
        let mut bytes = vec![0; frame_len];
        if stdout.read_exact(&mut bytes).is_err() || stop.load(Relaxed) {
            break;
        }
        publish(
            slot,
            RgbaImage::from_raw(width, height, bytes).expect("complete BGRA frame"),
        );

        next_frame += FRAME_INTERVAL;
        let now = Instant::now();
        if now > next_frame + Duration::from_millis(200) {
            next_frame = now;
        }
        thread::sleep(next_frame.saturating_duration_since(now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_checks() {
        for name in [
            "wall.png",
            "wall.JPG",
            "wall.jpeg",
            "wall.WebP",
            "wall.GIF",
            "wall.bmp",
        ] {
            let path = Path::new(name);
            assert!(
                is_picture(path) && is_supported(path) && !is_video(path),
                "{name}"
            );
        }
        for name in [
            "wall.mp4",
            "wall.WebM",
            "wall.MOV",
            "wall.mkv",
            "wall.M4V",
            "wall.avi",
        ] {
            let path = Path::new(name);
            assert!(
                is_video(path) && is_supported(path) && !is_picture(path),
                "{name}"
            );
        }
        for name in ["wall.txt", "wall.mp3", "wall", ".gif"] {
            let path = Path::new(name);
            assert!(
                !is_picture(path) && !is_video(path) && !is_supported(path),
                "{name}"
            );
        }
    }

    #[test]
    fn rgba_to_bgra_swaps_red_and_blue() {
        let mut pixels = [255, 10, 20, 200, 0, 30, 255, 64];
        rgba_to_bgra(&mut pixels);
        assert_eq!(pixels, [20, 10, 255, 200, 255, 30, 0, 64]);
    }

    #[test]
    fn decodes_looping_video_frames_and_cleans_up_ffmpeg() {
        if crate::tools::ffmpeg().arg("-version").output().is_err() {
            eprintln!("skipping video background test: decoder unavailable");
            return;
        }

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir =
            std::env::temp_dir().join(format!("lupo-video-background-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let dir = TempDir(dir);
        let path = dir.0.join("wallpaper.mp4");
        let output = crate::tools::ffmpeg()
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:rate=24:duration=0.5",
                "-c:v",
                "mpeg4",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );

        let video = VideoBackground::start(path);
        let mut seen = 0;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut next = || loop {
            if let Some(frame) = video.take_if_newer(&mut seen) {
                let size = frame.size(0);
                assert_eq!((size.width.0, size.height.0), (64, 64));
                break seen;
            }
            assert!(Instant::now() < deadline, "video stopped at frame {seen}");
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(next(), 1);
        thread::sleep(Duration::from_millis(120));
        assert_eq!(video.slot.lock().unwrap().version, 1);
        video.set_active(true);
        while next() <= 13 {}

        let child = Arc::clone(&video.child);
        #[cfg(unix)]
        let pid = child.lock().unwrap().as_ref().unwrap().id().to_string();
        drop(video);
        assert!(child.lock().unwrap().is_none());
        #[cfg(unix)]
        assert!(
            !Command::new("ps")
                .args(["-p", &pid, "-o", "pid="])
                .output()
                .unwrap()
                .status
                .success()
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&child) != 1 {
            assert!(Instant::now() < deadline, "video worker did not exit");
            thread::sleep(Duration::from_millis(10));
        }
    }
}
