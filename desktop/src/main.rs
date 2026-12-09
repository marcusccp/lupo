// No console window next to the app on Windows
#![cfg_attr(windows, windows_subsystem = "windows")]

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, Theme,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    progress::Progress,
    switch::Switch,
    tab::{Tab, TabBar},
};
use std::{
    borrow::Cow,
    collections::HashMap,
    path::PathBuf,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

mod background;
mod changelog;
#[cfg(test)]
mod check;
mod dialog;
mod download;
mod engine;
mod i18n;
mod settings;
mod themes;
mod tools;
mod tour;
mod update;

use download::{Handle, Shared, State};
use engine::EngineKind;
use i18n::{t, tf};

gpui_kit::actions!(lupo, [PasteLink, Dismiss, TourNext, TourBack]);
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, Context, Div, Entity, FocusHandle, FontWeight, KeyBinding, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, PathPromptOptions, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TitlebarOptions, WeakEntity, Window, WindowBounds,
    ObjectFit, StyledImage as _, WindowControlArea, WindowDecorations, WindowOptions, div, img,
    black, prelude::FluentBuilder as _, px, relative, size, svg,
};

fn main() {
    // The updater runs this on a downloaded copy to check it works
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return;
    }
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            cx.text_system()
                .add_fonts(FONTS.iter().map(|f| Cow::Borrowed(*f)).collect())
                .expect("bundled fonts load");
            Theme::sync_system_appearance(None, cx);
            settings::style_theme(cx);
            // Cmd/Ctrl+V anywhere but a text field does what "paste link" does
            cx.bind_keys([
                KeyBinding::new(if cfg!(target_os = "macos") { "cmd-v" } else { "ctrl-v" }, PasteLink, Some("Lupo")),
                KeyBinding::new("escape", Dismiss, Some("Lupo")),
                KeyBinding::new("enter", TourNext, Some("Lupo")),
                KeyBinding::new("right", TourNext, Some("Lupo")),
                KeyBinding::new("left", TourBack, Some("Lupo")),
            ]);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1040.), px(660.)),
                    cx,
                ))),
                // Narrower than the default width and the title bar runs out of room for its buttons
                window_min_size: Some(size(px(1040.), px(560.))),
                // Linux: no window-manager title bar over ours; gpui-component draws the resize borders
                window_decorations: cfg!(target_os = "linux").then_some(WindowDecorations::Client),
                // Lupo draws its own flat title bar; macOS keeps the rounded corners and shadow
                titlebar: Some(TitlebarOptions {
                    title: Some("Lupo".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Lupo::new(window, cx)))
                .expect("failed to open window");
        });
}

const FONTS: [&[u8]; 3] = [
    include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf"),
    include_bytes!("../assets/fonts/IBMPlexMono-Medium.ttf"),
    include_bytes!("../assets/fonts/IBMPlexMono-SemiBold.ttf"),
];

/// The resting corgi of the empty list; drawn as a shape in the theme's muted colour.
const EMPTY_CORGI: &[u8] = include_bytes!("../assets/empty-corgi.svg");

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Video,
    Audio,
    Image,
    /// A plain file from a direct link; never a toolbar choice
    File,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Video => "video",
            Kind::Audio => "audio",
            Kind::Image => "image",
            Kind::File => "file",
        }
    }

    fn from_label(label: &str) -> Self {
        match label {
            // A saved "image" from before pictures moved to settings becomes video
            "audio" => Kind::Audio,
            _ => Kind::Video,
        }
    }

    /// What a plain file is, going by its name.
    fn of_file(name: &str) -> Self {
        match download::extension(name).as_str() {
            _ if download::is_audio_file(name) => Kind::Audio,
            "mp4" | "mkv" | "webm" | "mov" | "m4v" | "avi" | "ts" | "flv" | "wmv" => Kind::Video,
            "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "svg" | "avif" => Kind::Image,
            _ => Kind::File,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Downloads,
    Settings,
}

const KINDS: [&str; 2] = ["video", "audio"];
const TOOLBAR_KINDS: [&str; 3] = ["video", "audio", "image"];
const IMAGE_FORMATS: [&str; 4] = ["original", "png", "jpg", "webp"];
const QUALITIES: [&str; 8] = ["best", "2160p", "1440p", "1080p", "720p", "480p", "360p", "240p"];
// "gif" is a silent 480 px clip; "srt" is the subtitles alone
const VIDEO_FORMATS: [&str; 5] = ["mp4", "webm", "mkv", "gif", "srt"];
// "ogg" is Vorbis; "alac" is Apple Lossless in .m4a; "aiff" and "wavpack" are converted by Lupo
const AUDIO_FORMATS: [&str; 10] = ["mp3", "m4a", "opus", "ogg", "flac", "alac", "wav", "aiff", "wavpack", "original"];

/// No bitrate to pick: the sound is kept exactly.
fn lossless(format: &str) -> bool {
    matches!(format, "flac" | "alac" | "wav" | "aiff" | "wavpack")
}
const TABS: [&str; 5] = ["all", "video", "audio", "images", "playlists"];
const SORTS: [&str; 4] = ["newest", "oldest", "title", "size"];

/// What the toolbar shows for "download": the `images` filter tab previews image mode
/// transiently without mutating the saved video/audio mode.
fn toolbar_kind(tab: usize, kind: Kind) -> Kind {
    if tab == 3 { Kind::Image } else { kind }
}

/// Syncs `kind` when the user clicks a filter tab. Returns `true` when `kind` changed.
fn apply_tab(tab: usize, kind: &mut Kind) -> bool {
    let next = match tab {
        1 => Kind::Video,
        2 => Kind::Audio,
        _ => return false,
    };
    if *kind == next {
        return false;
    }
    *kind = next;
    true
}

/// Syncs `tab` and `kind` when the user picks from the toolbar's "download" menu.
fn apply_toolbar_kind(tab: &mut usize, kind: &mut Kind, label: &str) {
    match label {
        "video" => {
            *kind = Kind::Video;
            if matches!(*tab, 2 | 3) {
                *tab = 1;
            }
        }
        "audio" => {
            *kind = Kind::Audio;
            if matches!(*tab, 1 | 3) {
                *tab = 2;
            }
        }
        "image" => {
            *tab = 3;
        }
        _ => {}
    }
}

/// Values and labels shown through `t`, for the translation test.
#[cfg(test)]
pub(crate) fn translated_choices() -> Vec<&'static str> {
    let labels = ["download", "quality", "format", "sort", "best", "original", "lossless", "subtitles", "file", "setting up lupo", "updating lupo", "updating dependencies"];
    TOOLBAR_KINDS.into_iter().chain(TABS).chain(SORTS).chain(labels).collect()
}

#[test]
fn tabs_and_toolbar_stay_in_sync_without_getting_stuck_on_image() {
    let mut kind = Kind::Video;
    let mut seen = Vec::new();
    for tab in [0, 1, 2, 3, 4, 1, 0] {
        apply_tab(tab, &mut kind);
        assert_ne!(kind, Kind::Image, "saved kind must never stick on image");
        seen.push(toolbar_kind(tab, kind));
    }
    assert_eq!(
        seen,
        [Kind::Video, Kind::Video, Kind::Audio, Kind::Image, Kind::Audio, Kind::Video, Kind::Video]
    );

    let (mut tab, mut kind) = (0, Kind::Video);
    apply_toolbar_kind(&mut tab, &mut kind, "image");
    assert_eq!((tab, kind, toolbar_kind(tab, kind)), (3, Kind::Video, Kind::Image));
    tab = 4;
    assert_eq!(toolbar_kind(tab, kind), Kind::Video);

    tab = 3;
    apply_toolbar_kind(&mut tab, &mut kind, "video");
    assert_eq!((tab, kind), (1, Kind::Video));
    tab = 3;
    apply_toolbar_kind(&mut tab, &mut kind, "audio");
    assert_eq!((tab, kind), (2, Kind::Audio));
}

#[test]
fn kinds_heal_and_files_are_sorted_by_name() {
    // "image" left the toolbar; a saved choice of it opens on video
    assert_eq!(Kind::from_label("image"), Kind::Video);
    assert_eq!(Kind::from_label("audio"), Kind::Audio);
    for (name, kind) in [
        ("a.aiff", Kind::Audio),
        ("a.WV", Kind::Audio),
        ("a.m4v", Kind::Video),
        ("a.avi", Kind::Video),
        ("a.jpg", Kind::Image),
        ("a.pdf", Kind::File),
    ] {
        assert_eq!(Kind::of_file(name), kind, "{name}");
    }
}

#[test]
fn sparkline_keeps_its_width() {
    assert_eq!(sparkline(&[]), "▁".repeat(20));
    // 6 ticks per block, slowest to fastest, right-aligned
    let s: Vec<f64> = [4e6; 6].into_iter().chain([7e6; 6]).chain([10e6; 6]).collect();
    assert_eq!(sparkline(&s), format!("{}▁▅█", "▁".repeat(17)));
    // 120 ticks fill the line exactly; a flat speed (or paused, all zero) sits in the middle
    assert_eq!(sparkline(&[0.; 120]), "▄".repeat(20));
}

#[test]
fn reads_links_like_the_website() {
    let text = "https://a.com/1, https://b.com/2\nhttp://c.com\thttps://a.com/1 not-a-link ftp://d.com";
    assert_eq!(links(text), ["https://a.com/1", "https://b.com/2", "http://c.com"]);
    let many: String = (0..60).map(|i| format!("https://e.com/{i} ")).collect();
    assert_eq!(links(&many).len(), 50);
    assert!(links("nothing here").is_empty());
}

/// "1080p" -> Some(1080), "best" -> None
fn height(quality: &str) -> Option<u32> {
    quality.trim_end_matches('p').parse().ok()
}

struct Item {
    /// Stays the same while rows are added and removed, unlike the index
    id: u64,
    /// `task.args` without the saved lookup, for a retry: the lookup's video links expire
    url_args: Vec<String>,
    kind: Kind,
    /// "1080p", "best", "192 kbps"... shown in the row
    quality: String,
    ext: &'static str,
    /// Name of the playlist this came from
    playlist: Option<SharedString>,
    /// The link, the engine, where the file goes and this download's own folder for partial files
    task: download::Task,
    job: Shared,
    child: Option<Handle>,
    /// The last run of this row, which may still be letting go of the temp folder
    previous: Option<Handle>,
    /// The finished toast was shown
    reported: bool,
}

impl Item {
    fn finished(&self) -> bool {
        matches!(self.job.lock().unwrap().state, State::Done(_) | State::Failed(_) | State::Stopped | State::Paused | State::Skipped)
    }
}

/// What a new row knows beyond its link and the toolbar's choices.
#[derive(Default)]
struct Extra {
    thumb: Option<PathBuf>,
    info_json: Option<PathBuf>,
    /// `None`: decided from the link
    engine: Option<EngineKind>,
    title: Option<String>,
    /// The lookup's sign-in, kept in the row's task for the download and every retry
    auth: engine::RequestAuth,
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Done,
    Info,
    Warning,
    Error,
}

/// A notification card at the bottom right.
struct Note {
    id: u64,
    /// Part of the setup or an update: shown under "tasks"
    task: bool,
    mark: Mark,
    title: String,
    detail: String,
    at: Instant,
}

pub struct Lupo {
    one_click: bool,
    kind: Kind,
    quality: &'static str,
    video_format: &'static str,
    audio_format: &'static str,
    pub(crate) image_format: &'static str,
    /// Bumped per menu id whenever a menu closes, so the next one opens fresh without clobbering siblings
    menu_epochs: HashMap<&'static str, u64>,
    show_changelog: bool,
    /// The product tour's current step; `None` while it isn't running
    tour_step: Option<usize>,
    /// The tour was finished or skipped once
    toured: bool,
    save_to: PathBuf,
    /// Drawn behind the app, under a veil set by `Settings::background_dim`
    background_image: Option<PathBuf>,
    video_bg: Option<background::VideoBackground>,
    video_frame: Option<Arc<gpui_kit::RenderImage>>,
    video_frame_version: u64,
    /// Settings → advanced: connectors and Instagram, see `refresh_sites`
    sites: Vec<settings::Site>,
    /// The site whose sign-in window is open from Settings
    site_sign_in: Option<(String, engine::CancelFlag)>,
    tab: usize,
    items: Vec<Item>,
    settings: settings::Settings,
    page: Page,
    section: usize,
    pending: Option<dialog::Pending>,
    /// Lupo's yt-dlp copy has been installed or updated (or that failed and PATH is used)
    ytdlp_ready: bool,
    /// Download progress of yt-dlp, ffmpeg and Deno, shown in a toast while it is `Some`
    setup: tools::Report,
    notes: Vec<Note>,
    next_id: u64,
    search: Entity<InputState>,
    /// Focused at start so Cmd/Ctrl+V reaches `PasteLink`; clicking the window takes it back from the search box
    focus: FocusHandle,
    /// Lowercased search text, kept in sync with `search`
    query: String,
    sort: &'static str,
    /// Total download speed at each tick for the status bar graph, the last 30 s
    speeds: Vec<f64>,
}

/// What the status bar sums over the queued and running downloads.
struct Totals {
    active: usize,
    running: usize,
    done: f64,
    total: f64,
    speed: f64,
}

impl Lupo {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = settings::load();
        // Lookups from the last run; their video links have expired
        if let Some(dir) = download::info_dir() {
            let _ = std::fs::remove_dir_all(dir);
        }
        // Partial files of the last run: its list is gone, so nothing can continue them
        let _ = std::fs::remove_dir_all(download::partial_dir());
        let pick = |key, choices: &[&'static str], default| settings::pick(&saved, key, choices, default);
        let home = PathBuf::from(std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default());
        i18n::set(pick("language", &i18n::LANGUAGES, "english"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t("search")));
        cx.subscribe_in(&search, window, |this, state, event: &InputEvent, _, cx| {
            if let InputEvent::Change = event {
                this.query = state.read(cx).value().to_lowercase();
                cx.notify();
            }
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut this = Self {
            focus,
            background_image: saved.get("background_image").map(PathBuf::from).filter(|p| p.is_file()),
            video_bg: None,
            video_frame: None,
            video_frame_version: 0,
            sites: Vec::new(),
            site_sign_in: None,
            setup: tools::Report::default(),
            notes: Vec::new(),
            next_id: 0,
            search,
            query: String::new(),
            sort: "newest",
            speeds: Vec::new(),
            one_click: saved.get("one_click").is_some_and(|v| v == "true"),
            kind: Kind::from_label(pick("kind", &KINDS, "video")),
            image_format: pick("image_format", &IMAGE_FORMATS, "original"),
            menu_epochs: HashMap::new(),
            show_changelog: false,
            tour_step: None,
            toured: saved.get("toured").is_some_and(|v| v == "true"),
            quality: pick("quality", &QUALITIES, "1080p"),
            video_format: pick("video_format", &VIDEO_FORMATS, "mp4"),
            audio_format: pick("audio_format", &AUDIO_FORMATS, "mp3"),
            save_to: saved.get("save_to").map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or(home.join("Downloads")),
            tab: 0,
            items: Vec::new(),
            settings: settings::Settings::from_saved(&saved),
            page: Page::Downloads,
            section: 0,
            pending: None,
            ytdlp_ready: false,
        };
        this.sync_background(window, cx);
        this.refresh_sites();
        update::clean_up();
        let check = this.settings.update_ytdlp && std::env::var_os("LUPO_NO_UPDATE").is_none();
        let report = this.setup.clone();
        let setup = cx.background_executor().spawn(async move {
            let lupo = if check { update::run(&report) } else { update::Update::None };
            // After an update, the new version sets up the dependencies when it starts
            let outcome = match lupo {
                update::Update::Installed(_) => Default::default(),
                _ => tools::ensure(check, &report),
            };
            (lupo, outcome)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (lupo, outcome) = setup.await;
            this.update_in(cx, |this, window, cx| {
                if let update::Update::Installed(target) = &lupo {
                    update::restart(target);
                    cx.quit();
                    return;
                }
                this.ytdlp_ready = true;
                let retry_video = this.video_frame.is_none() && outcome.installed.contains(&"ffmpeg");
                this.setup_finished(lupo, outcome);
                if retry_video {
                    this.video_bg = None;
                }
                this.sync_background(window, cx);
                this.pump();
                cx.notify();
            })
            .ok();
        })
        .detach();
        #[cfg(target_os = "macos")]
        window.set_native_titlebar_visibility(false);
        settings::apply_theme(this.settings.theme, window, cx);
        // Copies download progress from the worker threads into the view
        cx.spawn_in(window, async move |this: WeakEntity<Lupo>, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                if this.update_in(cx, |this, _, cx| this.tick(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(has_video) = this.update_in(cx, |this, window, cx| {
                let Some(bg) = &this.video_bg else {
                    return false;
                };
                bg.set_active(window.is_window_active() && !cx.reduce_motion());
                if let Some(frame) = bg.take_if_newer(&mut this.video_frame_version) {
                    if let Some(old) = this.video_frame.replace(frame) {
                        let _ = window.drop_image(old);
                    }
                    cx.notify();
                }
                true
            }) {
                cx.background_executor().timer(Duration::from_millis(if has_video { 40 } else { 250 })).await;
            }
        })
        .detach();
        this
    }

    pub(crate) fn menu_epoch(&self, id: &'static str) -> u64 {
        self.menu_epochs.get(id).copied().unwrap_or(0)
    }

    pub(crate) fn bump_menu(&mut self, id: &'static str) {
        let entry = self.menu_epochs.entry(id).or_insert(0);
        *entry = entry.wrapping_add(1);
    }

    pub(crate) fn sync_background(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let video = self.background_image.as_ref().filter(|p| p.is_file() && background::is_video(p));
        if let Some(path) = video
            && self.video_bg.as_ref().is_some_and(|bg| bg.path() == path)
        {
            return;
        }

        self.video_bg = None;
        if let Some(old) = self.video_frame.take() {
            let _ = window.drop_image(old);
        }
        self.video_frame_version = 0;
        if let Some(path) = video {
            let bg = background::VideoBackground::start(path.clone());
            bg.set_active(window.is_window_active() && !cx.reduce_motion());
            self.video_bg = Some(bg);
        }
    }

    fn visible(&self) -> impl Iterator<Item = (usize, &Item)> {
        self.items.iter().enumerate().filter(move |(_, item)| match self.tab {
            1 => item.kind == Kind::Video,
            2 => item.kind == Kind::Audio,
            3 => item.kind == Kind::Image,
            4 => item.playlist.is_some(),
            _ => true,
        } && (self.query.is_empty() || {
            let title = item.job.lock().unwrap().title.to_lowercase();
            title.contains(&self.query) || item.task.url.to_lowercase().contains(&self.query)
        }))
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        // The progress card reads `setup` when it draws
        let mut changed = self.setup.lock().unwrap().is_some();
        // Notifications leave on their own; errors stay longer
        let before = self.notes.len();
        self.notes.retain(|n| n.at.elapsed() < Duration::from_secs(if n.mark == Mark::Error { 12 } else { 5 }));
        changed |= self.notes.len() != before;
        let mut news = Vec::new();
        for item in self.items.iter_mut().filter(|i| i.child.is_some() && !i.reported) {
            changed = true;
            {
                // A link can turn out to hold a picture or a plain file after the row was added
                let job = item.job.lock().unwrap();
                if job.photo {
                    item.kind = Kind::Image;
                } else if let State::Done(path) = &job.state
                    && (job.direct_file || matches!(item.task.engine, EngineKind::Direct | EngineKind::Connector) || item.kind == Kind::File)
                {
                    item.kind = Kind::of_file(&path.to_string_lossy());
                }
            }
            if !item.finished() {
                continue;
            }
            item.reported = true;
            let job = item.job.lock().unwrap();
            let title = if job.title.is_empty() { item.task.url.clone() } else { job.title.clone() };
            if let (State::Done(path), "show in folder") = (&job.state, self.settings.after_download) {
                reveal(path);
            }
            // ponytail: in-app cards only; OS notifications need the app bundle (later)
            match &job.state {
                State::Done(_) if self.settings.notify => news.push((Mark::Done, t("downloaded").to_string(), title)),
                State::Failed(err) => news.push((Mark::Error, title, t(err).to_string())),
                State::Skipped => news.push((Mark::Info, t("already downloaded").to_string(), title)),
                _ => {}
            }
        }
        for (mark, title, detail) in news {
            self.notify(false, mark, title, detail);
        }
        self.pump();
        let totals = self.totals();
        if totals.active == 0 {
            self.speeds.clear();
        } else {
            self.speeds.push(if totals.running > 0 { totals.speed } else { 0. });
            if self.speeds.len() > 120 {
                self.speeds.remove(0);
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn totals(&self) -> Totals {
        let mut t = Totals { active: 0, running: 0, done: 0., total: 0., speed: 0. };
        for item in &self.items {
            let job = item.job.lock().unwrap();
            match job.state {
                State::Queued => t.active += 1,
                State::Running | State::Paused => {
                    t.active += 1;
                    t.done += job.done;
                    t.total += job.total.unwrap_or(0.);
                    if matches!(job.state, State::Running) {
                        t.running += 1;
                        t.speed += job.speed.unwrap_or(0.);
                    }
                }
                _ => {}
            }
        }
        t
    }

    /// Starts queued downloads while fewer than "downloads at once" are running.
    fn pump(&mut self) {
        if !self.ytdlp_ready {
            return;
        }
        let limit: usize = self.settings.simultaneous.parse().unwrap_or(2);
        let running = self.items.iter().filter(|i| i.child.is_some() && !i.finished()).count();
        for item in self.items.iter_mut().filter(|i| i.child.is_none()).take(limit.saturating_sub(running)) {
            item.child = Some(download::start_job(item.task.clone(), &self.settings, item.job.clone(), item.previous.take()));
        }
    }

    fn enqueue(&mut self, url: String, kind: Kind, height: Option<u32>, playlist: Option<SharedString>, extra: Extra) {
        // Two copies at once write the same file names and break each other
        if self.items.iter().any(|i| i.task.url == url && !i.finished()) {
            self.notify(false, Mark::Info, t("already downloading"), url);
            return;
        }
        let job = Shared::default();
        {
            let mut job = job.lock().unwrap();
            job.thumb = extra.thumb;
            job.title = extra.title.clone().unwrap_or_default();
        }
        let audio = kind == Kind::Audio;
        let format = if audio { self.audio_format } else { self.video_format };
        let engine = extra.engine.unwrap_or_else(|| download::engine_for(&url, audio, format));
        let kind = match engine {
            EngineKind::Image => Kind::Image,
            EngineKind::Direct => Kind::of_file(&url),
            // A stream or video can't be saved as a picture; a connector decides when it runs
            EngineKind::Hls | EngineKind::YtDlp if kind == Kind::Image => Kind::Video,
            _ => kind,
        };
        let native_file = matches!(engine, EngineKind::Image | EngineKind::Direct);
        let dir = match &playlist {
            Some(name) if self.settings.playlist_folder => self.save_to.join(download::safe_folder(name)),
            _ => self.save_to.clone(),
        };
        self.next_id += 1;
        let temp = download::partial_dir().join(self.next_id.to_string());
        let mut req = download::Request { url: url.clone(), audio, height, format, dir, temp, info_json: None };
        let url_args = download::args(&req, &self.settings);
        req.info_json = extra.info_json;
        let task = download::Task {
            engine,
            args: download::args(&req, &self.settings),
            url,
            audio,
            height,
            format,
            image_format: self.image_format,
            title_hint: extra.title,
            dir: req.dir,
            temp: req.temp,
            auth: extra.auth,
            overwrite_mode: self.settings.overwrite_mode,
        };
        self.items.insert(
            0,
            Item {
                quality: match (audio, height) {
                    _ if native_file => String::new(),
                    (true, _) if format == "original" => "original".into(),
                    (true, _) if lossless(format) => "lossless".into(),
                    (true, _) => format!("{} kbps", self.settings.audio_bitrate),
                    (false, _) if format == "srt" => "subtitles".into(),
                    (false, h) if format == "gif" => format!("{}p", h.unwrap_or(480).min(480)),
                    (false, Some(h)) => format!("{h}p"),
                    (false, None) => "best".into(),
                },
                ext: if engine == EngineKind::Image { self.image_format } else { format },
                playlist,
                task,
                url_args,
                id: self.next_id,
                kind,
                job,
                child: None,
                previous: None,
                reported: false,
            },
        );
        // A new row hidden by the current tab would look like nothing happened
        let visible_in_tab = match self.tab {
            1 => self.items[0].kind == Kind::Video,
            2 => self.items[0].kind == Kind::Audio,
            3 => self.items[0].kind == Kind::Image,
            4 => self.items[0].playlist.is_some(),
            _ => true,
        };
        if !visible_in_tab {
            self.tab = 0;
        }
        self.pump();
    }

    /// Smart mode on: download right away with the toolbar choices. Off: open the dialog first.
    fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
        let urls = links(&text);
        match &urls[..] {
            [] => self.notify(false, Mark::Warning, t("no link copied"), t("copy a video link first, then press paste link")),
            [url] if !self.one_click => self.open_dialog(url.clone(), cx),
            _ => {
                for url in urls {
                    if looks_like_playlist(&url) {
                        self.queue_playlist(url, window, cx);
                    } else {
                        self.enqueue(url, self.kind, height(self.quality).filter(|_| self.kind == Kind::Video), None, Extra::default());
                    }
                }
            }
        }
        cx.notify();
    }

    /// Smart mode: read the playlist, then queue every entry with the toolbar's choices.
    fn queue_playlist(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.notify(false, Mark::Info, t("reading the playlist…"), "");
        let (cookies, ip, limit) = (self.settings.cookies_from, self.settings.ip_version, self.settings.gallery_items());
        // Read as a playlist even in image mode, so each entry's picture is saved, not the page's
        let fetch = cx.background_executor().spawn(async move { download::lookup(&url, cookies, ip, limit).map(|f| (url, f)) });
        cx.spawn_in(window, async move |this, cx| {
            let result = fetch.await;
            this.update_in(cx, |this, _, cx| {
                let h = height(this.quality).filter(|_| this.kind == Kind::Video);
                match result {
                    Ok((url, found)) => this.enqueue_fetched(url, this.kind, h, found, None),
                    Err(err) => this.notify(false, Mark::Error, t("download failed"), t(&err)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t("save here").into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut dirs))) = picked.await
                && let Some(dir) = dirs.pop()
            {
                this.update(cx, |this, cx| {
                    this.save_to = dir;
                    this.save();
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn folder_name(&self) -> SharedString {
        self.save_to.file_name().map_or("…".into(), |n| n.to_string_lossy().into_owned().into())
    }
}

/// 16:9 thumbnail, or a play / music icon until one has loaded.
pub(crate) fn thumb_box(thumb: Option<PathBuf>, kind: Kind, width: f32, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .w(px(width))
        .h(px(width * 9. / 16.))
        .flex_shrink_0()
        .overflow_hidden()
        .rounded(theme.radius)
        .bg(theme.secondary)
        .border_1()
        .border_color(theme.border)
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.muted_foreground)
        .map(|b| match thumb {
            Some(path) => b.child(img(path).size_full().object_fit(ObjectFit::Cover)),
            None => b.child(Icon::new(match kind {
                Kind::Video => Lucide::Play,
                Kind::Audio => Lucide::Music,
                Kind::Image => Lucide::Image,
                Kind::File => Lucide::File,
            })),
        })
}

/// Playlist, album or channel links, read before downloading in smart mode.
/// The links in pasted text, as the website reads them: split on spaces, new lines and commas,
/// each one once, at most 50.
fn links(text: &str) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    for w in text.split(|c: char| c.is_whitespace() || c == ',') {
        if (w.starts_with("https://") || w.starts_with("http://")) && !urls.iter().any(|u| u == w) && urls.len() < 50 {
            urls.push(w.to_string());
        }
    }
    urls
}

fn looks_like_playlist(url: &str) -> bool {
    ["list=", "/playlist", "/sets/", "/album/", "/@", "/channel/", "/c/", "/user/"].iter().any(|p| url.contains(p))
}

/// The total speed over the last 30 s as 20 block characters, like a terminal sparkline.
/// Each character is the average of 6 ticks (1.5 s). Like `spark`, it runs from the slowest
/// to the fastest block, so a steady speed still shows its ups and downs.
fn sparkline(speeds: &[f64]) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let buckets: Vec<f64> = speeds.chunks(6).map(|c| c.iter().sum::<f64>() / c.len() as f64).collect();
    let lo = buckets.iter().cloned().fold(f64::MAX, f64::min);
    let hi = buckets.iter().cloned().fold(0., f64::max);
    let level = |b: f64| if hi - lo < 1. { 3 } else { ((b - lo) / (hi - lo) * 7.).round() as usize };
    let line: String = buckets.iter().map(|&b| BLOCKS[level(b)]).collect();
    // Padded on the left so the line grows from the right and keeps its width
    format!("{line:▁>20}")
}

/// The one card style, for the setup progress and every notification.
fn card(header: bool, icon: Option<Icon>, title: String, detail: String, trailing: Option<AnyElement>, percent: Option<f32>, cx: &App) -> Div {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    div()
        .w(px(380.))
        .flex()
        .flex_col()
        .rounded(theme.radius_lg)
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        // Keeps the progress line inside the rounded corners
        .overflow_hidden()
        // Clicks don't fall through to the rows underneath
        .occlude()
        .when(header, |c| c.child(div().px_3().py_1p5().border_b_1().border_color(theme.border).text_xs().text_color(muted).child(t("tasks"))))
        .child(
            div()
                .flex()
                .items_start()
                .gap_3()
                .px_3()
                .py_2p5()
                // As tall as the title's line, so the icon sits centered on it
                .children(icon.map(|icon| div().h_5().flex().items_center().child(icon)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
                        .when(!detail.is_empty(), |c| c.child(div().text_xs().text_color(muted).child(detail))),
                )
                .children(trailing),
        )
        // A thin line along the bottom edge fills as the work goes
        .children(percent.map(|p| {
            div().h(px(3.)).w_full().bg(theme.secondary).child(div().h_full().w(relative(p.clamp(0., 100.) / 100.)).bg(theme.foreground))
        }))
}


/// Plays the video or song in the computer's own player.
fn open(path: &std::path::Path) {
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(path).spawn();
    #[cfg(windows)]
    let _ = Command::new("explorer").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(path).spawn();
}

/// Shows the file in Finder / Explorer.
fn reveal(path: &std::path::Path) {
    // Deleted since the last render: Finder would follow it into the Trash, so open the folder instead
    let path = if path.exists() { path } else { path.parent().unwrap_or(path) };
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(windows)]
    let _ = Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn();
}

/// Dimmed backdrop with a centered panel; a click outside the panel calls `close`.
pub(crate) fn modal(panel: Div, close: fn(&mut Lupo), cx: &mut Context<Lupo>) -> Div {
    let theme = cx.theme();
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.overlay)
        // Clicks and scrolling stop here instead of reaching the page behind
        .occlude()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                close(this);
                cx.notify();
            }),
        )
        .child(
            panel
                .max_w_full()
                .overflow_hidden()
                .rounded(theme.radius_lg)
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
        )
}

/// A 4K-style toolbar picker: dim label, bright value, caret, popup menu of choices.
#[allow(clippy::too_many_arguments)]
pub(crate) fn picker(
    id: &'static str,
    label: &'static str,
    value: SharedString,
    choices: &'static [&'static str],
    current: &'static str,
    view: WeakEntity<Lupo>,
    apply: fn(&mut Lupo, &'static str),
    epoch: u64,
    cx: &App,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let closed = view.clone();
    // A new id per value and per close: the toolkit caches the menu under the button's id
    Button::new(SharedString::from(format!("{id}:{current}:{epoch}")))
        .ghost()
        .small()
        .dropdown_caret(true)
        .child(div().text_color(muted).child(t(label)))
        // The button's gap is narrower than a space; ml_1 makes "label value" read as two words
        .child(div().ml_1().child(t(&value).to_string()))
        .dropdown_menu(move |mut menu: PopupMenu, _, _| {
            for &choice in choices {
                let view = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(t(choice))
                        .checked(choice == current)
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                apply(this, choice);
                                this.save();
                                cx.notify();
                            })
                            .ok();
                        }),
                );
            }
            menu
        })
        .on_open_change(move |open, _, cx| {
            if !*open {
                closed.update(cx, |this, cx| {
                    this.bump_menu(id);
                    cx.notify();
                })
                .ok();
            }
        })
}

fn duration(seconds: f64) -> String {
    let s = seconds as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }
}

fn bytes(b: f64) -> String {
    match b {
        b if b >= 1e9 => format!("{:.1} GB", b / 1e9),
        b if b >= 1e6 => format!("{:.1} MB", b / 1e6),
        b => format!("{:.0} KB", b / 1e3),
    }
}

fn time_left(seconds: f64) -> String {
    match seconds as u64 {
        s if s >= 3600 => tf("{}h {}m left", &[&(s / 3600), &(s / 60 % 60)]),
        s if s >= 60 => tf("{} min left", &[&s.div_ceil(60)]),
        s => tf("{}s left", &[&s]),
    }
}

impl Lupo {
    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        let view = cx.entity().downgrade();
        let shown_kind = toolbar_kind(self.tab, self.kind);
        let (formats, format, format_id): (&'static [&'static str], _, &'static str) = match shown_kind {
            Kind::Audio => (&AUDIO_FORMATS, self.audio_format, "format-audio"),
            Kind::Image => (&IMAGE_FORMATS, self.image_format, "format-image"),
            _ => (&VIDEO_FORMATS, self.video_format, "format-video"),
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            // Lives in the title bar: keep clicks on these from starting a window drag
            // (occlude does it on Windows, stop_propagation on macOS and Linux)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new("paste")
                    .outline()
                    .icon(Lucide::ClipboardPaste)
                    .label(t("paste link"))
                    .min_w(px(140.))
                    .mr_2()
                    .on_click(cx.listener(|this, _, window, cx| this.paste(window, cx))),
            )
            .child(
                Switch::new("one-click")
                    .checked(self.one_click)
                    .tooltip(t("smart mode: paste link downloads right away with these settings, no dialog"))
                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                        this.one_click = *on;
                        this.save();
                        cx.notify();
                    })),
            )
            // Smart mode downloads with these right away; otherwise they are the dialog's starting choices
            .map(|bar| {
                bar.child(picker(
                    "kind",
                    "download",
                    shown_kind.label().into(),
                    &TOOLBAR_KINDS,
                    shown_kind.label(),
                    view.clone(),
                    |this, v| apply_toolbar_kind(&mut this.tab, &mut this.kind, v),
                    self.menu_epoch("kind"),
                    cx,
                ))
                .when(shown_kind == Kind::Video, |bar| {
                    bar.child(picker(
                        "quality",
                        "quality",
                        self.quality.into(),
                        &QUALITIES,
                        self.quality,
                        view.clone(),
                        |this, v| this.quality = v,
                        self.menu_epoch("quality"),
                        cx,
                    ))
                })
                .child(picker(
                    format_id,
                    "format",
                    format.into(),
                    formats,
                    format,
                    view.clone(),
                    |this, v| match toolbar_kind(this.tab, this.kind) {
                        Kind::Audio => this.audio_format = v,
                        Kind::Image => this.image_format = v,
                        _ => this.video_format = v,
                    },
                    self.menu_epoch(format_id),
                    cx,
                ))
            })
            .child(
                Button::new("save-to")
                    .ghost()
                    .small()
                    .icon(Lucide::Folder)
                    .child(div().text_color(cx.theme().muted_foreground).child(t("save to")))
                    .child(div().ml_1().child(self.folder_name()))
                    .tooltip(self.save_to.display().to_string())
                    .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx))),
            )
    }

    fn row(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let job = item.job.lock().unwrap();
        let title = if job.title.is_empty() { item.task.url.clone() } else { job.title.clone() };
        let (meta, failed) = match &job.state {
            State::Queued if !self.ytdlp_ready => (t("getting dependencies ready (first start takes a minute)…").to_string(), false),
            State::Queued => (t("waiting for a free slot").to_string(), false),
            State::Running if job.total.is_none() && job.done == 0. => (t("starting…").into(), false),
            State::Running => {
                let mut m = vec![match job.total {
                    Some(total) if total > 0. => format!("{:.0}% · {}", job.done / total * 100., tf("{} of {}", &[&bytes(job.done), &bytes(total)])),
                    _ => bytes(job.done),
                }];
                m.extend(job.eta.map(time_left));
                m.extend(job.speed.map(|s| format!("{}/s", bytes(s))));
                (m.join(" · "), false)
            }
            State::Done(path) if !path.exists() => (t("file was moved or deleted").into(), false),
            State::Done(path) => {
                let mut m: Vec<String> = job.seconds.map(duration).into_iter().collect();
                m.extend(job.total.map(bytes));
                // A saved picture or plain file keeps whatever type the site sent
                let native = job.photo || matches!(item.task.engine, EngineKind::Direct | EngineKind::Image);
                let ext = if native { download::extension(&path.to_string_lossy()) } else { item.ext.to_string() };
                m.extend([ext.to_uppercase(), t(&item.quality).to_string()].into_iter().filter(|part| !part.is_empty()));
                if !job.uploader.is_empty() {
                    m.push(job.uploader.clone());
                }
                (m.join(" · "), false)
            }
            State::Failed(err) => (t(err).to_string(), true),
            State::Stopped => (t("stopped").into(), false),
            State::Skipped => (t("already downloaded").into(), false),
            State::Paused => match job.total {
                Some(total) if total > 0. => {
                    let sizes = tf("{} of {}", &[&bytes(job.done), &bytes(total)]);
                    (format!("{} · {:.0}% · {sizes}", t("paused"), job.done / total * 100.), false)
                }
                _ => (t("paused").into(), false),
            },
        };
        let progress = match job.state {
            State::Running | State::Paused => Some(job.total.filter(|t| *t > 0.).map_or(0., |t| job.done / t * 100.)),
            _ => None,
        };
        let done_file = match &job.state {
            State::Done(path) => Some(path.clone()).filter(|p| p.exists()),
            _ => None,
        };
        let meta = match (&item.playlist, failed) {
            (Some(name), false) => format!("{meta} · {name}"),
            _ => meta,
        };
        let busy = matches!(job.state, State::Queued | State::Running);
        let id = item.id;
        let running = matches!(job.state, State::Running);
        let paused = matches!(job.state, State::Paused);
        let menu_items = [
            ("cancel", Lucide::CircleX, busy || paused),
            ("pause", Lucide::CirclePause, running),
            ("resume", Lucide::Play, paused || matches!(job.state, State::Stopped)),
            ("stop and save", Lucide::Save, running && job.live && cfg!(unix)),
            ("show in folder", Lucide::FolderOpen, done_file.is_some()),
        ];
        // A finished picture is its own thumbnail
        let thumb = job.thumb.clone().or_else(|| done_file.clone().filter(|_| job.photo || item.kind == Kind::Image));
        let skipped = matches!(job.state, State::Skipped);
        drop(job);

        let action = if busy {
            Button::new(("stop", ix)).outline().icon(Lucide::Square).label(t("stop")).min_w(px(140.)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.job_action(id, "stop");
                    cx.notify();
                },
            ))
        } else if let Some(path) = done_file.clone() {
            Button::new(("open", ix))
                .outline()
                .icon(Lucide::ExternalLink)
                .label(t("open"))
                .min_w(px(140.))
                .on_click(move |_, _, _| open(&path))
        } else if skipped {
            Button::new(("skipped", ix)).outline().icon(Lucide::ListX).label(t("remove from list")).min_w(px(140.)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.job_action(id, "remove from list");
                    cx.notify();
                },
            ))
        } else {
            Button::new(("retry", ix))
                .outline()
                .icon(if paused { Lucide::Play } else { Lucide::RotateCw })
                .label(if paused { t("resume") } else { t("try again") })
                .min_w(px(140.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.job_action(id, "resume");
                    cx.notify();
                }))
        };
        let view = cx.entity().downgrade();
        let more = Button::new(("more", ix)).ghost().icon(Lucide::EllipsisVertical).dropdown_menu(move |mut menu: PopupMenu, _, _| {
            let item = |label: &'static str, icon: Lucide, on: bool| {
                let view = view.clone();
                // The English label is the action's name; only the shown text is translated
                PopupMenuItem::new(t(label)).icon(icon).disabled(!on).on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| {
                        this.job_action(id, label);
                        cx.notify();
                    })
                    .ok();
                })
            };
            for (label, icon, on) in menu_items {
                menu = menu.item(item(label, icon, on));
            }
            menu.separator().item(item("remove from list", Lucide::ListX, true))
        });

        div()
            .id(("row", ix))
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2p5()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .hover(|s| s.bg(theme.secondary))
            .child(thumb_box(thumb, item.kind, 96., cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(title))
                    .child(
                        div()
                            .text_xs()
                            .text_color(if failed { theme.danger } else { theme.muted_foreground })
                            .truncate()
                            .child(meta),
                    )
                    .when_some(progress, |col, p| col.child(Progress::new(("progress", ix)).value(p as f32))),
            )
            .child(more)
            .child(action)
    }

    /// What to say once the setup is over; nothing if nothing happened.
    fn setup_finished(&mut self, lupo: update::Update, outcome: tools::Outcome) {
        self.setup.lock().unwrap().take();
        for err in &outcome.errors {
            eprintln!("dependencies: {err}");
        }
        if !outcome.errors.is_empty() {
            self.notify(true, Mark::Error, t("couldn't get the dependencies"), t("check your internet connection and restart lupo"));
        } else if let update::Update::Failed(err) = lupo {
            self.notify(true, Mark::Error, t("couldn't update lupo"), err);
        } else if let update::Update::Available(new) = lupo {
            self.notify(true, Mark::Info, t("a new lupo is out"), tf("version {}: update it the way you installed it", &[&new]));
        } else if std::env::args().any(|a| a == "--updated") {
            self.notify(true, Mark::Done, t("updating lupo"), t("completed! you may now use lupo!"));
        } else if !outcome.installed.is_empty() {
            self.notify(true, Mark::Done, t("setting up lupo"), t("ready!"));
        } else if outcome.updated_to.is_some() {
            self.notify(true, Mark::Done, t("updating dependencies"), t("ready!"));
        }
        // First run, once the setup card is gone and only if it worked
        if !self.toured && self.page == Page::Downloads && outcome.errors.is_empty() {
            self.tour_step = Some(0);
        }
    }

    /// Adds a notification card; the oldest go first when there are too many.
    fn notify(&mut self, task: bool, mark: Mark, title: impl Into<String>, detail: impl Into<String>) {
        self.next_id += 1;
        let note = Note { id: self.next_id, task, mark, title: title.into(), detail: detail.into(), at: Instant::now() };
        self.notes.push(note);
        if self.notes.len() > 4 {
            self.notes.remove(0);
        }
    }

    /// Bottom right: notifications, then the setup's progress. While something downloads, the
    /// app behind is dimmed and can't be clicked.
    fn cards(&self, cx: &mut Context<Self>) -> Option<Div> {
        let status = self.setup.lock().unwrap().clone();
        if status.is_none() && self.notes.is_empty() {
            return None;
        }
        let busy = status.is_some();
        let notes: Vec<_> = self
            .notes
            .iter()
            .map(|note| {
                let theme = cx.theme();
                let icon = match note.mark {
                    Mark::Done => Icon::new(Lucide::Check),
                    Mark::Info => Icon::new(Lucide::Info).text_color(theme.muted_foreground),
                    Mark::Warning => Icon::new(Lucide::TriangleAlert),
                    Mark::Error => Icon::new(Lucide::CircleX).text_color(theme.danger),
                };
                let id = note.id;
                let close = Button::new(("close-note", id as usize)).ghost().xsmall().icon(Lucide::X).on_click(cx.listener(move |this, _, _, cx| {
                    this.notes.retain(|n| n.id != id);
                    cx.notify();
                }));
                // A finished task keeps its full bar
                let bar = (note.task && note.mark == Mark::Done).then_some(100.);
                card(note.task, Some(icon), note.title.clone(), note.detail.clone(), Some(close.into_any_element()), bar, cx)
            })
            .collect();
        let progress = status.map(|s| {
            let percent = div().text_xs().text_color(cx.theme().muted_foreground).child(format!("{:.0}%", s.percent));
            let icon = Icon::new(Lucide::Download).text_color(cx.theme().muted_foreground);
            card(true, Some(icon), t(s.title).to_string(), s.text, Some(percent.into_any_element()), Some(s.percent), cx)
        });
        Some(
            div()
                .absolute()
                .right_0()
                .bottom_0()
                // Everything under the title bar, so the window can still be moved and closed
                .when(busy, |d| d.left_0().top(px(48.)).bg(black().opacity(0.6)).occlude())
                .flex()
                .flex_col()
                .items_end()
                .justify_end()
                .gap_2()
                .p_4()
                .children(notes)
                .children(progress),
        )
    }

    /// Starts an item again; yt-dlp continues any partial files.
    fn restart(&mut self, ix: usize) {
        let item = &mut self.items[ix];
        item.task.args = item.url_args.clone();
        let (thumb, title) = {
            let old = item.job.lock().unwrap();
            (old.thumb.clone(), old.title.clone())
        };
        item.previous = item.child.take().filter(download::has_worker).or(item.previous.take());
        (item.job, item.reported) = (Shared::default(), false);
        let mut job = item.job.lock().unwrap();
        (job.thumb, job.title) = (thumb, title);
        drop(job);
        self.pump();
    }

    /// The row's buttons and ⋮ menu. Takes the item's id: rows can move between drawing and the click.
    fn job_action(&mut self, id: u64, action: &str) {
        let Some(ix) = self.items.iter().position(|i| i.id == id) else { return };
        let item = &mut self.items[ix];
        match (action, &item.child) {
            ("resume", _) => return self.restart(ix),
            ("show in folder", _) => {
                if let State::Done(path) = &item.job.lock().unwrap().state {
                    reveal(path);
                }
                return;
            }
            ("remove from list", child) => {
                if let Some(child) = child {
                    download::stop(child, &item.job);
                }
                self.items.remove(ix);
                return;
            }
            ("cancel", Some(child)) => download::cancel(child, &item.job, item.task.temp.clone()),
            ("stop", Some(child)) => download::stop(child, &item.job),
            ("pause", Some(child)) => download::pause(child, &item.job),
            ("stop and save", Some(child)) => download::stop_and_save(child),
            ("cancel" | "stop", None) => item.job.lock().unwrap().state = State::Stopped,
            _ => {}
        }
        // Keeps pump() from starting it again
        item.child.get_or_insert_default();
    }
}

impl Lupo {
    fn downloads_page(&self, cx: &mut Context<Self>) -> Div {
        let count = self.visible().count();
        let mut ixs: Vec<usize> = self.visible().map(|(ix, _)| ix).collect();
        // Items are stored newest first
        match self.sort {
            "oldest" => ixs.reverse(),
            "title" => ixs.sort_by_cached_key(|&ix| self.items[ix].job.lock().unwrap().title.to_lowercase()),
            "size" => ixs.sort_by(|&a, &b| {
                let size = |ix: usize| self.items[ix].job.lock().unwrap().total.unwrap_or(0.);
                size(b).total_cmp(&size(a))
            }),
            _ => {}
        }
        let rows: Vec<_> = ixs.into_iter().map(|ix| self.row(ix, &self.items[ix], cx).into_any_element()).collect();
        let status = self.status_bar(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_4()
                    .pt_1()
                    .child(
                        TabBar::new("tabs")
                            .underline()
                            .selected_index(self.tab)
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.tab = *ix;
                                if apply_tab(*ix, &mut this.kind) {
                                    this.save();
                                }
                                cx.notify();
                            }))
                            .children(TABS.iter().map(|&name| Tab::new().label(t(name)))),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(tf(if count == 1 { "{} item" } else { "{} items" }, &[&count])),
                    )
                    .child(
                        Input::new(&self.search)
                            .small()
                            .appearance(false)
                            .cleanable(true)
                            .prefix(Icon::new(Lucide::Search).small().text_color(cx.theme().muted_foreground))
                            .w(px(180.))
                            .ml_2(),
                    )
                    .child(picker("sort", "sort", self.sort.into(), &SORTS, self.sort, cx.entity().downgrade(), |this, v| this.sort = v, self.menu_epoch("sort"), cx)),
            )
            .child(
                div()
                    .id("list")
                    .flex_1()
                    .overflow_y_scroll()
                    .px_4()
                    .py_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(rows)
                    .when(count == 0, |list| {
                        let muted = cx.theme().muted_foreground;
                        let prompt = if !self.query.is_empty() {
                            t("nothing matches the search")
                        } else if self.tab == 3 {
                            t("paste an image or gallery link to save its pictures")
                        } else if self.tab == 4 {
                            t("paste a playlist link to download all of its videos")
                        } else {
                            t("copy a link, then press paste link")
                        };
                        list.items_center().justify_center().child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_4()
                                // A search with no match stays plain text
                                .when(self.query.is_empty(), |stack| {
                                    stack.child(svg().data(EMPTY_CORGI).w(px(160.)).h(px(112.)).text_color(muted).opacity(0.75))
                                })
                                .child(div().text_base().text_color(muted).child(prompt)),
                        )
                    }),
            )
            .children(status)
    }

    /// The bar under the list while anything is queued, running or paused: how many, and all of them as one.
    fn status_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let Totals { active, running, done, total, speed } = self.totals();
        if active == 0 {
            return None;
        }
        let paused = running == 0 && self.items.iter().all(|i| !matches!(i.job.lock().unwrap().state, State::Queued));
        let mut numbers = Vec::new();
        if total > 0. {
            numbers.push(format!("{:.0}% · {}", done / total * 100., tf("{} of {}", &[&bytes(done), &bytes(total)])));
        }
        if !paused {
            numbers.push(format!("{}/s", bytes(speed)));
            if speed > 0. && total > done {
                numbers.push(time_left((total - done) / speed));
            }
        }
        let theme = cx.theme();
        let percent = if total > 0. { (done / total).clamp(0., 1.) as f32 } else { 0. };
        Some(
            div()
                .flex_none()
                .border_t_1()
                .border_color(theme.border)
                .child(div().h(px(2.)).w_full().bg(theme.secondary).child(div().h_full().w(relative(percent)).bg(theme.foreground)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .text_xs()
                        .child(Icon::new(if paused { Lucide::Pause } else { Lucide::Download }).with_size(px(14.)))
                        .child(if paused { t("all paused").to_string() } else { tf("{} downloading", &[&active]) })
                        .child(div().flex_1())
                        .child(div().text_color(theme.muted_foreground).child(numbers.join(" · ")))
                        .when(self.settings.show_speed_graph, |row| row.child(div().text_color(theme.muted_foreground).child(sparkline(&self.speeds)))),
                ),
        )
    }

    /// Flat title bar: drag area plus minimize, zoom and close.
    /// The only bar: the downloads toolbar (or the settings breadcrumb), a drag area, and window buttons.
    fn title_bar(&self, cx: &mut Context<Self>) -> Div {
        // No toolbar while the setup is downloading
        let busy = self.setup.lock().unwrap().is_some();
        let toolbar = (self.page == Page::Downloads && !busy).then(|| self.toolbar(cx));
        let theme = cx.theme();
        // A child icon instead of .icon(), so the icon keeps its own size
        let control = |id: &'static str, icon: Lucide| Button::new(id).ghost().w(px(32.)).h(px(28.)).child(Icon::new(icon).with_size(px(14.)));
        div()
            .h(px(48.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .pl_3()
            .pr_2()
            .border_b_1()
            .border_color(theme.border)
            // Windows moves the window itself from a marked area; macOS and Linux need the call
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .when(self.page == Page::Settings, |bar| {
                bar.child(
                    div()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .mr_2()
                        .child(control("back", Lucide::ArrowLeft).tooltip(t("back to downloads")).on_click(cx.listener(|this, _, _, cx| {
                            this.page = Page::Downloads;
                            cx.notify();
                        }))),
                )
            })
            .when(self.page == Page::Settings, |bar| {
                bar.child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("lupo"))
                    .child(div().text_sm().text_color(theme.muted_foreground).px_2().child("/"))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(t("settings")))
            })
            .children(toolbar)
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .gap_1()
                    // Keep clicks on the buttons from starting a window drag
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        control("settings", Lucide::SlidersHorizontal)
                            .tooltip(t("settings"))
                            .selected(self.page == Page::Settings)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.page = if this.page == Page::Settings { Page::Downloads } else { Page::Settings };
                                if this.page == Page::Settings {
                                    this.refresh_sites();
                                }
                                cx.notify();
                            })),
                    )
                    // The marked areas are for Windows, which handles these three itself
                    // (its zoom_window can maximize but not restore)
                    .child(div().window_control_area(WindowControlArea::Min).child(control("minimize", Lucide::Minus).on_click(|_, window, _| window.minimize_window())))
                    .child(div().window_control_area(WindowControlArea::Max).child(control("zoom", Lucide::Maximize2).on_click(|_, window, _| window.zoom_window())))
                    .child(div().window_control_area(WindowControlArea::Close).child(control("close", Lucide::X).on_click(|_, _, cx| cx.quit()))),
            )
    }
}

impl Render for Lupo {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title_bar = self.title_bar(cx);
        let page = match self.page {
            Page::Downloads => self.downloads_page(cx),
            Page::Settings => self.settings_page(cx),
        };
        let dialog = self.pending.is_some().then(|| self.dialog(cx));
        // The tour points at the downloads page, and waits behind the download dialog
        let tour = (self.page == Page::Downloads && self.pending.is_none()).then(|| self.tour_overlay(cx)).flatten();
        let changelog = self.show_changelog.then(|| self.changelog_modal(cx));
        let cards = self.cards(cx);
        let wallpaper = self.background_image.clone().filter(|p| p.is_file());
        let wallpaper = wallpaper.and_then(|path| {
            if background::is_video(&path) {
                self.video_frame.clone().map(|frame| {
                    img(gpui_kit::ImageSource::Render(frame)).size_full().object_fit(ObjectFit::Cover).into_any_element()
                })
            } else {
                let id = SharedString::from(format!("wallpaper:{}", path.display()));
                Some(img(path).id(id).size_full().object_fit(ObjectFit::Cover).into_any_element())
            }
        });
        let veil = cx.theme().background.opacity(settings::veil(self.settings.background_dim, cx.theme().is_dark()));
        div()
            .track_focus(&self.focus)
            .key_context("Lupo")
            .on_action(cx.listener(|this, _: &PasteLink, window, cx| {
                // Not over the settings page or an open dialog
                if matches!(this.page, Page::Downloads) && this.pending.is_none() && !this.show_changelog {
                    this.paste(window, cx);
                }
            }))
            // The tour's buttons aren't in the Tab order, so the keyboard drives it with these
            .on_action(cx.listener(|this, _: &TourNext, _, cx| this.tour_key(tour::Move::Next, cx)))
            .on_action(cx.listener(|this, _: &TourBack, _, cx| this.tour_key(tour::Move::Back, cx)))
            // Escape closes whatever is on top
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| {
                if this.show_changelog {
                    this.show_changelog = false;
                } else if this.pending.is_some() {
                    this.close_dialog();
                } else if this.page == Page::Downloads && this.tour_step.is_some() {
                    this.end_tour();
                }
                cx.notify();
            }))
            .size_full()
            .relative()
            .flex()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // The veil keeps text readable over the wallpaper.
            .when_some(wallpaper, |root, image| {
                root.child(div().absolute().inset_0().overflow_hidden().child(image))
                    .child(div().absolute().inset_0().bg(veil))
            })
            .child(div().flex_1().min_w_0().flex().flex_col().child(title_bar).child(div().flex_1().min_h_0().child(page)))
            .children(dialog)
            .children(tour)
            .children(changelog)
            .children(cards)
    }
}
