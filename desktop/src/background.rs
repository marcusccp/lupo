use ::image::{
    AnimationDecoder, DynamicImage, Frame, Frames, ImageDecoder, ImageFormat, ImageResult,
    RgbaImage,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
    imageops::FilterType,
};
use gpui_kit::RenderImage;
use std::{
    fs::File,
    future::Future,
    io::{self, BufReader, Read as _},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, ExitStatus, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    task::{Poll, Waker},
    thread,
    time::{Duration, Instant},
};

const PICTURES: [&str; 6] = ["png", "jpg", "jpeg", "webp", "gif", "bmp"];
const VIDEOS: [&str; 14] = [
    "mp4", "webm", "mov", "mkv", "m4v", "avi", "ts", "m2ts", "flv", "wmv", "ogv", "3gp", "mpg",
    "mpeg",
];
const FRAME_INTERVAL: Duration = Duration::from_nanos(41_666_667);
const MAX_WIDTH: u32 = 960;
const MAX_HEIGHT: u32 = 540;
const MAX_ANIMATION_PIXELS: u64 = 16 * 1024 * 1024;
const ANIMATION_CACHE_BYTES: usize = 64 * 1024 * 1024;

pub fn is_picture(path: &Path) -> bool {
    has_extension(path, &PICTURES)
}

pub fn is_video(path: &Path) -> bool {
    has_extension(path, &VIDEOS)
}

pub fn is_supported(path: &Path) -> bool {
    is_picture(path) || is_video(path)
}

pub fn may_animate(path: &Path) -> bool {
    is_video(path) || has_extension(path, &["gif", "webp"])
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

#[derive(Clone)]
pub enum PlaybackUpdate {
    Static,
    Frame(Arc<RenderImage>),
}

#[derive(Default)]
struct NotifyState {
    version: u64,
    closed: bool,
    waker: Option<Waker>,
}

#[derive(Default)]
struct FrameSlot {
    update: Mutex<Option<PlaybackUpdate>>,
    version: AtomicU64,
    waiter: Mutex<NotifyState>,
}

impl FrameSlot {
    fn publish(&self, update: PlaybackUpdate) {
        {
            let mut latest = self.update.lock().unwrap();
            *latest = Some(update);
        }
        let waker = {
            let mut waiter = self.waiter.lock().unwrap();
            waiter.version = waiter.version.wrapping_add(1);
            self.version.store(waiter.version, Relaxed);
            waiter.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn close(&self) {
        let waker = {
            let mut waiter = self.waiter.lock().unwrap();
            waiter.closed = true;
            waiter.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

#[derive(Default)]
struct Playback {
    stop: AtomicBool,
    focus: Mutex<WindowFocus>,
    changed: Condvar,
}

#[derive(Default)]
struct WindowFocus {
    active: bool,
    resumes: u64,
}

struct FrameClock {
    next_frame: Instant,
    resumes: u64,
}

impl FrameClock {
    fn new(playback: &Playback) -> Self {
        Self {
            next_frame: Instant::now(),
            resumes: playback.focus.lock().unwrap().resumes,
        }
    }

    fn wait(&mut self, playback: &Playback) -> bool {
        let mut focus = playback.focus.lock().unwrap();
        while !playback.stop.load(Relaxed) {
            if !focus.active {
                focus = playback.changed.wait(focus).unwrap();
                continue;
            }
            if self.resumes != focus.resumes {
                self.resumes = focus.resumes;
                self.next_frame = Instant::now();
            }
            let delay = self.next_frame.saturating_duration_since(Instant::now());
            if delay.is_zero() {
                return true;
            }
            (focus, _) = playback.changed.wait_timeout(focus, delay).unwrap();
        }
        false
    }

    fn advance(&mut self, interval: Duration) {
        self.next_frame += interval;
        let now = Instant::now();
        if self.next_frame < now {
            self.next_frame = now + interval;
        }
    }
}

pub struct BackgroundPlayback {
    path: PathBuf,
    playback: Arc<Playback>,
    child: Arc<Mutex<Option<Child>>>,
    slot: Arc<FrameSlot>,
}

impl BackgroundPlayback {
    pub fn start(path: PathBuf, active: bool) -> Self {
        let background = Self {
            path,
            playback: Arc::default(),
            child: Arc::default(),
            slot: Arc::default(),
        };
        background.set_active(active);
        let path = background.path.clone();
        let playback = Arc::clone(&background.playback);
        let child = Arc::clone(&background.child);
        let slot = Arc::clone(&background.slot);
        thread::spawn(move || {
            if is_video(&path)
                || play_animation(&path, &playback, &slot) == AnimationResult::TooLarge
            {
                play_video(&path, &playback, &child, &slot);
            }
            slot.close();
            kill_and_reap(&child);
        });
        background
    }

    pub fn set_active(&self, active: bool) {
        let mut focus = self.playback.focus.lock().unwrap();
        if focus.active != active {
            focus.active = active;
            focus.resumes += u64::from(active);
            self.playback.changed.notify_one();
        }
    }

    pub fn take_if_newer(&self, seen_version: &mut u64) -> Option<PlaybackUpdate> {
        if self.slot.version.load(Relaxed) == *seen_version {
            return None;
        }
        let update = self.slot.update.lock().unwrap().clone();
        *seen_version = self.slot.waiter.lock().unwrap().version;
        update
    }

    pub fn wait_for_update(
        &self,
        seen_version: u64,
    ) -> impl Future<Output = bool> + Send + 'static + use<> {
        let slot = Arc::clone(&self.slot);
        std::future::poll_fn(move |cx| {
            let mut waiter = slot.waiter.lock().unwrap();
            if waiter.version != seen_version {
                return Poll::Ready(true);
            }
            if waiter.closed {
                return Poll::Ready(false);
            }
            waiter.waker = Some(cx.waker().clone());
            Poll::Pending
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for BackgroundPlayback {
    fn drop(&mut self) {
        {
            let _focus = self.playback.focus.lock().unwrap();
            self.playback.stop.store(true, Relaxed);
            self.playback.changed.notify_one();
        }
        self.slot.close();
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
        "scale='min(960,iw)':'min(540,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2",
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
    let (pairs, rem) = pixels.as_chunks_mut::<8>();
    for pair in pairs {
        let v = u64::from_le_bytes(*pair);
        let swapped = (v & 0xFF00_FF00_FF00_FF00)
            | ((v & 0x00FF_0000_00FF_0000) >> 16)
            | ((v & 0x0000_00FF_0000_00FF) << 16);
        *pair = swapped.to_le_bytes();
    }
    for pixel in rem.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

#[cfg(test)]
pub(crate) fn bench_rgba_to_bgra(pixels: &mut [u8]) {
    rgba_to_bgra(pixels);
}

fn render_frame(image: RgbaImage) -> Arc<RenderImage> {
    Arc::new(RenderImage::new(vec![Frame::new(image)]))
}

fn play_video(path: &Path, playback: &Playback, child: &Mutex<Option<Child>>, slot: &FrameSlot) {
    let Some(poster) = poster(path, &playback.stop, child) else {
        return;
    };
    let (width, height) = poster.dimensions();
    slot.publish(PlaybackUpdate::Frame(render_frame(poster)));

    let mut command = crate::tools::ffmpeg();
    command
        .args([
            "-v",
            "error",
            "-threads",
            "2",
            "-flags2",
            "fast",
            "-stream_loop",
            "-1",
            "-i",
        ])
        .arg(path)
        .args([
            "-an",
            "-sn",
            "-dn",
            "-vf",
            &format!("fps=24,scale={width}:{height}:flags=fast_bilinear"),
            "-pix_fmt",
            "bgra",
            "-f",
            "rawvideo",
            "pipe:1",
        ]);
    let Ok(stdout) = spawn_decoder(&mut command, &playback.stop, child) else {
        return;
    };

    let frame_len = width as usize * height as usize * 4;
    let mut stdout = BufReader::with_capacity(frame_len, stdout);
    let mut clock = FrameClock::new(playback);
    while clock.wait(playback) {
        let mut bytes = vec![0; frame_len];
        if stdout.read_exact(&mut bytes).is_err() || !clock.wait(playback) {
            break;
        }
        let image = RgbaImage::from_raw(width, height, bytes).expect("complete BGRA frame");
        slot.publish(PlaybackUpdate::Frame(render_frame(image)));
        clock.advance(FRAME_INTERVAL);
    }
}

enum AnimationSource {
    Frames(Frames<'static>),
    Static,
    TooLarge,
}

fn bounded_frames(decoder: impl AnimationDecoder<'static> + ImageDecoder) -> AnimationSource {
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_ANIMATION_PIXELS {
        return AnimationSource::TooLarge;
    }
    AnimationSource::Frames(decoder.into_frames())
}

fn animation_source(path: &Path) -> ImageResult<AnimationSource> {
    let reader = BufReader::new(File::open(path)?);
    if has_extension(path, &["webp"]) {
        let decoder = WebPDecoder::new(reader)?;
        Ok(if decoder.has_animation() {
            bounded_frames(decoder)
        } else {
            AnimationSource::Static
        })
    } else {
        Ok(bounded_frames(GifDecoder::new(reader)?))
    }
}

fn prepared_frame(frame: Frame) -> (Arc<RenderImage>, Duration, usize) {
    let (numer, denom) = frame.delay().numer_denom_ms();
    let nanos = (u64::from(numer) * 1_000_000 / u64::from(denom)).clamp(20_000_000, 2_000_000_000);
    let mut image = frame.into_buffer();
    if image.width() > MAX_WIDTH || image.height() > MAX_HEIGHT {
        image = DynamicImage::ImageRgba8(image)
            .resize(MAX_WIDTH, MAX_HEIGHT, FilterType::Triangle)
            .into_rgba8();
    }
    let bytes = image.len();
    rgba_to_bgra(image.as_mut());
    (render_frame(image), Duration::from_nanos(nanos), bytes)
}

#[derive(PartialEq, Eq)]
enum AnimationResult {
    Done,
    TooLarge,
}

fn play_animation(path: &Path, playback: &Playback, slot: &FrameSlot) -> AnimationResult {
    let mut frames = match animation_source(path) {
        Ok(AnimationSource::Frames(frames)) => frames,
        Ok(AnimationSource::TooLarge) => return AnimationResult::TooLarge,
        Ok(AnimationSource::Static) | Err(_) => {
            slot.publish(PlaybackUpdate::Static);
            return AnimationResult::Done;
        }
    };
    let (Some(Ok(first)), Some(Ok(second))) = (frames.next(), frames.next()) else {
        slot.publish(PlaybackUpdate::Static);
        return AnimationResult::Done;
    };

    let mut clock = FrameClock::new(playback);
    let (first, delay, bytes) = prepared_frame(first);
    slot.publish(PlaybackUpdate::Frame(first.clone()));
    clock.advance(delay);
    let mut cache = vec![(first, delay)];
    let mut cached_bytes = bytes.max(4096);
    for frame in std::iter::once(Ok(second)).chain(frames) {
        if playback.stop.load(Relaxed) {
            return AnimationResult::Done;
        }
        let Ok(frame) = frame else { break };
        let (frame, delay, bytes) = prepared_frame(frame);
        cached_bytes += bytes.max(4096);
        if cached_bytes > ANIMATION_CACHE_BYTES {
            return AnimationResult::TooLarge;
        }
        cache.push((frame, delay));
    }
    // The poster was already published, so start with the second frame.
    for (frame, delay) in cache.iter().cycle().skip(1) {
        if !clock.wait(playback) {
            break;
        }
        slot.publish(PlaybackUpdate::Frame(frame.clone()));
        clock.advance(*delay);
    }
    AnimationResult::Done
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::image::{Delay, Rgba, codecs::gif::GifEncoder};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("lupo-{label}-{}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn next_update(background: &BackgroundPlayback, seen: &mut u64) -> PlaybackUpdate {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(update) = background.take_if_newer(seen) {
                return update;
            }
            assert!(
                Instant::now() < deadline,
                "playback stopped at frame {seen}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn next_frame(background: &BackgroundPlayback, seen: &mut u64) -> Arc<RenderImage> {
        match next_update(background, seen) {
            PlaybackUpdate::Frame(frame) => frame,
            PlaybackUpdate::Static => panic!("expected an animated background"),
        }
    }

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
            "wall.ts",
            "wall.M2TS",
            "wall.flv",
            "wall.wmv",
            "wall.ogv",
            "wall.3gp",
            "wall.mpg",
            "wall.MPEG",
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

        // Odd pixel count covers tail path after u64 pairs
        let mut odd = [1, 2, 3, 4, 10, 20, 30, 40, 100, 150, 200, 250];
        rgba_to_bgra(&mut odd);
        assert_eq!(odd, [3, 2, 1, 4, 30, 20, 10, 40, 200, 150, 100, 250]);
    }

    #[test]
    fn animated_gif_loops_and_waits_for_focus() {
        let dir = TempDir::new("gif-background");
        let path = dir.0.join("wallpaper.gif");
        let mut encoder = GifEncoder::new(File::create(&path).unwrap());
        for color in [[250, 0, 10, 255], [10, 20, 200, 255]] {
            encoder
                .encode_frame(Frame::from_parts(
                    RgbaImage::from_pixel(1000, 600, Rgba(color)),
                    0,
                    0,
                    Delay::from_numer_denom_ms(250, 1),
                ))
                .unwrap();
        }
        drop(encoder);

        let background = BackgroundPlayback::start(path, false);
        let mut seen = 0;
        let first = next_frame(&background, &mut seen);
        let size = first.size(0);
        assert_eq!((size.width.0, size.height.0), (900, 540));
        assert_eq!(first.as_bytes(0).unwrap()[..4], [10, 0, 250, 255]);
        thread::sleep(Duration::from_millis(300));
        assert!(background.take_if_newer(&mut seen).is_none());

        background.set_active(true);
        let second = next_frame(&background, &mut seen);
        assert_eq!(second.as_bytes(0).unwrap()[..4], [200, 20, 10, 255]);
        thread::sleep(Duration::from_millis(40));
        assert!(background.take_if_newer(&mut seen).is_none());
        let looped = next_frame(&background, &mut seen);
        assert!(Arc::ptr_eq(&looped, &first));

        background.set_active(false);
        thread::sleep(Duration::from_millis(300));
        assert!(background.take_if_newer(&mut seen).is_none());
        background.set_active(true);
        assert!(Arc::ptr_eq(&next_frame(&background, &mut seen), &second));
    }

    #[test]
    fn single_frame_gif_and_webp_use_the_static_image_path() {
        let dir = TempDir::new("static-background");
        let image = RgbaImage::from_pixel(4, 4, Rgba([45u8, 60, 75, 255]));
        for ext in ["gif", "webp"] {
            let path = dir.0.join(format!("still.{ext}"));
            image.save(&path).unwrap();
            let background = BackgroundPlayback::start(path, true);
            let mut seen = 0;
            assert!(matches!(
                next_update(&background, &mut seen),
                PlaybackUpdate::Static
            ));
            assert!(background.take_if_newer(&mut seen).is_none());
        }
    }

    #[test]
    fn decodes_looping_video_frames_and_cleans_up_ffmpeg() {
        if crate::tools::ffmpeg().arg("-version").output().is_err() {
            eprintln!("skipping video background test: decoder unavailable");
            return;
        }

        let dir = TempDir::new("video-background");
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

        let video = BackgroundPlayback::start(path, false);
        let mut seen = 0;
        let mut next = || {
            let size = next_frame(&video, &mut seen).size(0);
            assert_eq!((size.width.0, size.height.0), (64, 64));
            seen
        };
        assert_eq!(next(), 1);
        thread::sleep(Duration::from_millis(120));
        assert_eq!(video.slot.version.load(Relaxed), 1);
        video.set_active(true);
        while next() <= 16 {}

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
