use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, Theme,
    button::{Button, ButtonVariants as _},
    menu::{PopupMenu, PopupMenuItem},
    switch::Switch,
};
use gpui_kit::{
    App, Context, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div, prelude::FluentBuilder as _, px, rgb,
};

use crate::{
    Lupo, Mark,
    download::{self, SignInTarget},
    engine::{CancelFlag, browser, connector, cookies},
    i18n::{self, LANGUAGES, t},
    themes::{self, THEMES},
    add_choice_items, menu_button,
};

/// One row of Settings → advanced → connectors. Read from disk by `refresh_sites`, not on every paint.
pub struct Site {
    id: String,
    name: String,
    domains: String,
    /// `None`: no sign-in page, or no browser that can open one
    login: Option<SignInTarget>,
    signed_in: bool,
}

/// Same choices as the web app's settings, so both send the same options to yt-dlp.
#[derive(Debug, PartialEq)]
pub struct Settings {
    pub theme: &'static str,
    /// How much of the background image shows, see `veil`
    pub background_dim: &'static str,
    pub filename: &'static str,
    /// "when file exists", see `engine::deliver_file`
    pub overwrite_mode: &'static str,
    /// The most pictures read from one gallery link
    pub gallery_limit: &'static str,
    pub show_speed_graph: bool,
    pub codec: &'static str,
    pub mute_video: bool,
    pub subtitles: &'static str,
    pub sponsorblock: &'static str,
    pub audio_bitrate: &'static str,
    pub loudnorm: bool,
    pub embed_metadata: bool,
    pub embed_thumbnail: bool,
    pub embed_chapters: bool,
    pub simultaneous: &'static str,
    pub keep_awake: bool,
    pub cookies_from: &'static str,
    pub notify: bool,
    pub after_download: &'static str,
    pub playlist_folder: bool,
    pub speed_limit: &'static str,
    pub fragments: &'static str,
    pub ip_version: &'static str,
    pub file_date: &'static str,
    pub write_thumbnail: bool,
    pub update_ytdlp: bool,
    pub language: &'static str,
    /// Don't download what was downloaded before
    pub skip_duplicates: bool,
    /// Keep one copy on disk of files with the same content
    pub deduplicate_files: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "auto",
            background_dim: "subtle",
            filename: "title",
            overwrite_mode: "replace",
            gallery_limit: "100",
            show_speed_graph: true,
            codec: "h264",
            mute_video: false,
            subtitles: "none",
            sponsorblock: "keep",
            audio_bitrate: "192",
            loudnorm: false,
            embed_metadata: true,
            embed_thumbnail: false,
            embed_chapters: true,
            simultaneous: "2",
            keep_awake: true,
            cookies_from: "none",
            notify: true,
            after_download: "nothing",
            playlist_folder: true,
            speed_limit: "no limit",
            fragments: "1",
            ip_version: "auto",
            file_date: "download time",
            write_thumbnail: false,
            update_ytdlp: true,
            language: "english",
            skip_duplicates: false,
            deduplicate_files: false,
        }
    }
}

const SECTIONS: [&str; 5] = ["general", "appearance", "downloads", "metadata", "advanced"];

const BG_DIMS: [&str; 4] = ["subtle", "medium", "strong", "clear"];
const FILENAMES: [&str; 4] = ["title", "uploader - title", "date - title", "title [id]"];
const OVERWRITES: [&str; 3] = ["replace", "keep both", "skip"];
const GALLERY_LIMITS: [&str; 4] = ["25", "50", "100", "300"];
const AFTER: [&str; 2] = ["nothing", "show in folder"];
const LIMITS: [&str; 5] = ["no limit", "1 MB/s", "5 MB/s", "10 MB/s", "50 MB/s"];
const FRAGMENTS: [&str; 4] = ["1", "4", "8", "16"];
const IPS: [&str; 3] = ["auto", "ipv4", "ipv6"];
const DATES: [&str; 2] = ["download time", "upload date"];
const CODECS: [&str; 9] = ["auto", "h264", "h265", "av1", "vp9.2", "vp9", "vp8", "mpeg4", "theora"];
const SPONSOR: [&str; 3] = ["keep", "mark as chapters", "remove"];
const BITRATES: [&str; 5] = ["320", "256", "192", "128", "96"];
const SIMULTANEOUS: [&str; 5] = ["1", "2", "4", "6", "8"];
const SUBTITLES: [&str; 16] = [
    "none", "all", "english", "tiếng việt", "español", "français", "deutsch", "português",
    "русский", "日本語", "한국어", "中文", "indonesia", "ไทย", "हिन्दी", "العربية",
];
/// yt-dlp language codes, in the same order as SUBTITLES
const SUBTITLE_CODES: [&str; 16] = [
    "none", "all", "en", "vi", "es", "fr", "de", "pt", "ru", "ja", "ko", "zh", "id", "th", "hi", "ar",
];
const BROWSERS: [&str; 6] = ["none", "chrome", "safari", "firefox", "edge", "brave"];

/// Opacity of the theme's background laid over the picture. Light themes need a little more
/// for dark text to stay readable.
pub fn veil(dim: &str, dark: bool) -> f32 {
    let (in_dark, in_light) = match dim {
        "medium" => (0.86, 0.89),
        "strong" => (0.78, 0.82),
        "clear" => (0.68, 0.72),
        _ => (0.92, 0.94),
    };
    if dark { in_dark } else { in_light }
}

/// A path as one settings line: a line break would split it and could set other keys.
fn one_line(path: &std::path::Path) -> String {
    let path = path.to_string_lossy();
    if path.contains(['\n', '\r']) { String::new() } else { path.into_owned() }
}

pub fn subtitle_code(name: &str) -> &'static str {
    SUBTITLES.iter().position(|s| *s == name).map_or("none", |i| SUBTITLE_CODES[i])
}

/// The saved file is `key=value` lines; values are only ever matched against the tables above.
pub type Saved = std::collections::HashMap<String, String>;

/// Where Lupo keeps its settings and its own copy of yt-dlp.
pub fn app_dir() -> Option<std::path::PathBuf> {
    // On Windows a HOME set by Git or MSYS must not move the app folder
    let home = std::path::PathBuf::from(std::env::var_os(if cfg!(windows) { "APPDATA" } else { "HOME" })?);
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Lupo")
    } else if cfg!(windows) {
        home.join("Lupo")
    } else {
        home.join(".config/lupo")
    })
}

fn settings_path() -> Option<std::path::PathBuf> {
    Some(app_dir()?.join("settings.txt"))
}

pub fn load() -> Saved {
    parse(&settings_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default())
}

/// The saved value if it is one of `choices`, else `default`.
pub fn pick(saved: &Saved, key: &str, choices: &[&'static str], default: &'static str) -> &'static str {
    saved.get(key).and_then(|v| choices.iter().find(|c| *c == v)).copied().unwrap_or(default)
}

fn flag(saved: &Saved, key: &str, default: bool) -> bool {
    saved.get(key).map_or(default, |v| v == "true")
}

impl Settings {
    pub fn from_saved(saved: &Saved) -> Self {
        let d = Self::default();
        Self {
            theme: pick(saved, "theme", &THEMES, d.theme),
            background_dim: pick(saved, "background_dim", &BG_DIMS, d.background_dim),
            filename: pick(saved, "filename", &FILENAMES, d.filename),
            overwrite_mode: pick(saved, "overwrite_mode", &OVERWRITES, d.overwrite_mode),
            gallery_limit: pick(saved, "gallery_limit", &GALLERY_LIMITS, d.gallery_limit),
            show_speed_graph: flag(saved, "show_speed_graph", d.show_speed_graph),
            codec: pick(saved, "codec", &CODECS, d.codec),
            mute_video: flag(saved, "mute_video", d.mute_video),
            subtitles: pick(saved, "subtitles", &SUBTITLES, d.subtitles),
            sponsorblock: pick(saved, "sponsorblock", &SPONSOR, d.sponsorblock),
            audio_bitrate: pick(saved, "audio_bitrate", &BITRATES, d.audio_bitrate),
            loudnorm: flag(saved, "loudnorm", d.loudnorm),
            embed_metadata: flag(saved, "embed_metadata", d.embed_metadata),
            embed_thumbnail: flag(saved, "embed_thumbnail", d.embed_thumbnail),
            embed_chapters: flag(saved, "embed_chapters", d.embed_chapters),
            simultaneous: pick(saved, "simultaneous", &SIMULTANEOUS, d.simultaneous),
            keep_awake: flag(saved, "keep_awake", d.keep_awake),
            cookies_from: pick(saved, "cookies_from", &BROWSERS, d.cookies_from),
            notify: flag(saved, "notify", d.notify),
            after_download: pick(saved, "after_download", &AFTER, d.after_download),
            playlist_folder: flag(saved, "playlist_folder", d.playlist_folder),
            speed_limit: pick(saved, "speed_limit", &LIMITS, d.speed_limit),
            fragments: pick(saved, "fragments", &FRAGMENTS, d.fragments),
            ip_version: pick(saved, "ip_version", &IPS, d.ip_version),
            file_date: pick(saved, "file_date", &DATES, d.file_date),
            write_thumbnail: flag(saved, "write_thumbnail", d.write_thumbnail),
            update_ytdlp: flag(saved, "update_ytdlp", d.update_ytdlp),
            language: pick(saved, "language", &LANGUAGES, d.language),
            skip_duplicates: flag(saved, "skip_duplicates", d.skip_duplicates),
            deduplicate_files: flag(saved, "deduplicate_files", d.deduplicate_files),
        }
    }
}

impl Settings {
    pub fn gallery_items(&self) -> usize {
        self.gallery_limit.parse().unwrap_or(100)
    }

    /// The `key=value` lines `from_saved` reads back.
    fn text(&self) -> String {
        let s = self;
        format!(
            "theme={}\nfilename={}\ncodec={}\nmute_video={}\nsubtitles={}\nsponsorblock={}\naudio_bitrate={}\nloudnorm={}\nembed_metadata={}\nembed_thumbnail={}\nembed_chapters={}\nsimultaneous={}\nkeep_awake={}\ncookies_from={}\nnotify={}\nafter_download={}\nplaylist_folder={}\nspeed_limit={}\nfragments={}\nip_version={}\nfile_date={}\nwrite_thumbnail={}\nupdate_ytdlp={}\nlanguage={}\nskip_duplicates={}\ndeduplicate_files={}\nbackground_dim={}\noverwrite_mode={}\ngallery_limit={}\nshow_speed_graph={}\n",
            s.theme, s.filename, s.codec, s.mute_video, s.subtitles, s.sponsorblock, s.audio_bitrate, s.loudnorm,
            s.embed_metadata, s.embed_thumbnail, s.embed_chapters, s.simultaneous, s.keep_awake,
            s.cookies_from, s.notify, s.after_download, s.playlist_folder, s.speed_limit, s.fragments,
            s.ip_version, s.file_date, s.write_thumbnail, s.update_ytdlp, s.language,
            s.skip_duplicates, s.deduplicate_files, s.background_dim,
            s.overwrite_mode, s.gallery_limit, s.show_speed_graph,
        )
    }
}

fn parse(text: &str) -> Saved {
    text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect()
}

fn write_atomic(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    let (staging, mut file) = crate::engine::Scratch::create(dir)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&staging.0, path)
}

impl Lupo {
    /// Writes the settings and the toolbar choices atomically; called after every change.
    pub fn save(&self) {
        let save_to = one_line(&self.save_to);
        let background = self.background_image.as_deref().map(one_line).unwrap_or_default();
        let text = format!(
            "{}one_click={}\nkind={}\nquality={}\nvideo_format={}\naudio_format={}\nimage_format={}\ntoured={}\nsave_to={save_to}\nbackground_image={background}\n",
            self.settings.text(),
            self.one_click,
            self.kind.label(),
            self.quality,
            self.video_format,
            self.audio_format,
            self.image_format,
            self.toured,
        );
        if let Some(path) = settings_path() {
            let _ = write_atomic(&path, text.as_bytes());
        }
    }
}

fn section_icon(ix: usize) -> Icon {
    Icon::new(match ix {
        0 => Lucide::Settings,
        1 => Lucide::SunMoon,
        2 => Lucide::Download,
        3 => Lucide::Tag,
        _ => Lucide::SlidersHorizontal,
    })
}

/// IBM Plex Mono and flat corners on top of whichever light or dark palette is active.
pub fn style_theme(cx: &mut App) {
    let theme = Theme::global_mut(cx);
    theme.font_family = "IBM Plex Mono".into();
    theme.mono_font_family = "IBM Plex Mono".into();
    theme.font_size = px(13.);
    // At 4px and up gpui draws the switches as pills
    theme.radius = px(4.);
    theme.radius_lg = px(6.);
    theme.shadow = false;
}

pub fn apply_theme(choice: &str, window: &mut Window, cx: &mut App) {
    themes::apply(choice, window, cx);
    style_theme(cx);
    // After the fonts and corners, so the scrollbars take them too
    Theme::sync_base(cx);
    window.refresh();
}

type Apply = fn(&mut Lupo, &'static str, &mut Window, &mut Context<Lupo>);

/// Two-dot palette preview shown beside each theme name.
fn theme_swatch(name: &str) -> Div {
    let (bg, primary, border) = themes::swatch(name);
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_1()
        .child(div().size(px(12.)).rounded_full().border_1().border_color(rgb(border)).bg(rgb(bg)))
        .child(div().size(px(8.)).rounded_full().bg(rgb(primary)))
}

/// Theme selector with live palette swatches on the button and inside the scrollable menu.
fn theme_select(epoch: u64, current: &'static str, view: WeakEntity<Lupo>, apply: Apply) -> impl IntoElement {
    let menu_view = view.clone();
    menu_button(
        "theme",
        current,
        epoch,
        view,
        |b| {
            b.outline().min_w(px(180.)).child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(theme_swatch(current))
                    .child(t(current).to_string()),
            )
        },
        move |mut menu: PopupMenu, _, _| {
            for (choices, heading) in [
                (&THEMES[..themes::LIGHT_START], t("system")),
                (&THEMES[themes::LIGHT_START..themes::DARK_START], t("light themes")),
                (&THEMES[themes::DARK_START..], t("dark themes")),
            ] {
                menu = menu.separator().label(heading);
                for &choice in choices {
                    let view = menu_view.clone();
                    let label = t(choice).to_string();
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(theme_swatch(choice))
                                .child(label.clone())
                        })
                        .checked(choice == current)
                        .on_click(move |_, window, cx| {
                            view.update(cx, |this, cx| {
                                apply(this, choice, window, cx);
                                this.save();
                                cx.notify();
                            })
                            .ok();
                        }),
                    );
                }
            }
            menu.scrollable(true).max_h(px(340.))
        },
    )
}

/// A bordered dropdown showing the current value.
fn select(
    epoch: u64,
    id: &'static str,
    choices: &'static [&'static str],
    current: &'static str,
    view: WeakEntity<Lupo>,
    apply: Apply,
) -> impl IntoElement {
    let menu_view = view.clone();
    menu_button(
        id,
        current,
        epoch,
        view,
        |b| b.outline().label(t(current)).min_w(px(160.)),
        move |menu: PopupMenu, _, _| {
            let menu = add_choice_items(menu, choices, current, menu_view.clone(), apply);
            // Long lists scroll instead of running off the window
            menu.when(choices.len() > 10, |menu| menu.scrollable(true).max_h(px(300.)))
        },
    )
}

/// Bold label, the control under it, then a muted hint.
fn field(title: &str, hint: &str, control: impl IntoElement, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .items_start()
        .gap_2()
        .child(div().font_weight(FontWeight::MEDIUM).child(title.to_string()))
        .child(control)
        .when(!hint.is_empty(), |b| b.child(field_hint(hint, cx)))
}

fn field_hint(text: &str, cx: &App) -> Div {
    div().text_xs().line_height(px(18.)).text_color(cx.theme().muted_foreground).child(text.to_string())
}

fn group_heading(label: &str, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .pb_2p5()
        .border_b_1()
        .border_color(theme.border)
        .text_base()
        .font_weight(FontWeight::BOLD)
        .text_color(theme.foreground)
        .child(label.to_string())
}

/// Switch first, then its label, like the reference design.
fn toggle(id: &'static str, label: &str, on: bool, view: WeakEntity<Lupo>, apply: fn(&mut Lupo, bool)) -> Div {
    div().flex().items_center().gap_3().child(Switch::new(id).checked(on).on_change(move |on: &bool, _, cx| {
        let on = *on;
        view.update(cx, |this, cx| {
            apply(this, on);
            this.save();
            cx.notify();
        })
        .ok();
    }))
    .child(div().text_sm().child(label.to_string()))
}

fn column() -> Div {
    div().flex_1().min_w_0().flex().flex_col().gap_6()
}

fn toggle_list(rows: impl IntoIterator<Item = Div>) -> Div {
    div().flex().flex_col().gap_4().children(rows)
}

impl Lupo {
    /// Everything redraws in the new language; the search box keeps its own placeholder text.
    fn apply_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        i18n::set(self.settings.language);
        self.search.update(cx, |search, cx| search.set_placeholder(t("search"), window, cx));
    }

    /// Rereads the connectors folder and who is signed in.
    pub(crate) fn refresh_sites(&mut self) {
        connector::invalidate_cache();
        let browser = browser::find_chromium().is_some();
        let mut sites: Vec<Site> = download::loaded_connectors()
            .into_iter()
            .map(|c| Site {
                signed_in: cookies::has_site_cookies(&c.id),
                domains: c.domains.join(", "),
                login: c.login_url.filter(|_| browser).map(|url| SignInTarget {
                    site_id: c.id.clone(),
                    url,
                    domains: c.domains,
                    capture_media: false,
                }),
                name: c.name,
                id: c.id,
            })
            .collect();
        if browser && !sites.iter().any(|site| site.id == "instagram") {
            sites.push(Site {
                id: "instagram".into(),
                name: "instagram".into(),
                domains: "instagram.com".into(),
                signed_in: cookies::has_site_cookies("instagram"),
                login: Some(download::instagram_target()),
            });
        }
        self.sites = sites;
    }

    /// Opens the site's sign-in page; closing that window keeps the cookies.
    fn sign_in_site(&mut self, target: SignInTarget, name: String, cx: &mut Context<Self>) {
        let cancel = CancelFlag::default();
        self.site_sign_in = Some((target.site_id.clone(), cancel.clone()));
        let flag = cancel.clone();
        let work = cx.background_executor().spawn(async move {
            let capture = browser::sign_in_and_capture(&target.url, &target.domains, target.capture_media, flag.clone())?;
            Ok::<_, String>(!flag.is_cancelled() && download::save_session(&target.site_id, &capture.cookies))
        });
        cx.spawn(async move |this, cx| {
            let saved = work.await;
            this.update(cx, |this, cx| {
                this.site_sign_in = None;
                this.refresh_sites();
                if !cancel.is_cancelled() {
                    match saved {
                        Ok(true) => this.notify(false, Mark::Done, t("signed in"), name),
                        Ok(false) => this.notify(false, Mark::Info, t("no sign-in was saved"), name),
                        Err(error) => {
                            eprintln!("sign-in: {error}");
                            this.notify(false, Mark::Error, t("couldn't sign in"), name);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn choose_background(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t("choose background").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(mut files))) = picked.await
                && let Some(file) = files.pop()
            {
                this.update_in(cx, |this, window, cx| {
                    if crate::background::is_supported(&file) {
                        this.background_image = Some(file);
                        this.sync_background(window, cx);
                        this.save();
                    } else {
                        this.notify(false, Mark::Warning, t("that file isn't a supported image, gif or video"), "");
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn background_field(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let name = self.background_image.as_ref().and_then(|p| p.file_name()).map_or_else(|| t("none").to_string(), |n| n.to_string_lossy().into_owned());
        let set = self.background_image.is_some();
        let wp = self.wallpaper.read(cx);
        let media_type = self.background_image.as_ref().and_then(|path| {
            if crate::background::is_video(path) {
                Some(t("looping video"))
            } else if wp.is_animated_frame() {
                Some(t("animated"))
            } else if !wp.has_playback() || wp.has_update() {
                Some(t("image"))
            } else {
                None
            }
        });
        let row = div()
            .flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .px_3()
                    .py_1p5()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .truncate()
                    .child(name),
            )
            .child(Button::new("background-choose").outline().icon(Lucide::Image).label(t("choose")).on_click(cx.listener(|this, _, window, cx| this.choose_background(window, cx))))
            .when(set, |row| {
                row.child(Button::new("background-remove").ghost().label(t("remove background")).on_click(cx.listener(|this, _, window, cx| {
                    this.background_image = None;
                    this.sync_background(window, cx);
                    this.save();
                    cx.notify();
                })))
            });
        let view = cx.entity().downgrade();
        let epoch = self.menu_epoch("background-dim");
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_start()
            .gap_3()
            .children(media_type.map(|label| {
                div()
                    .px_2()
                    .py_0p5()
                    .rounded(theme.radius)
                    .bg(theme.secondary)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(label)
            }))
            .child(row.w_full())
            .child(field_hint(t("choose an image, animated gif or webp, or a looping video."), cx))
            .when(set, |col| {
                col.child(field(
                    t("dim level"),
                    "",
                    select(epoch, "background-dim", &BG_DIMS, self.settings.background_dim, view, |this, v, _, cx| {
                        this.settings.background_dim = v;
                        this.wallpaper.update(cx, |wp, cx| wp.set_dim(v, cx));
                    }),
                    cx,
                ))
            })
    }

    fn connectors_field(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let rows = self.sites.iter().enumerate().map(|(ix, site)| {
            let waiting = self.site_sign_in.as_ref().is_some_and(|(id, _)| *id == site.id);
            let detail = if waiting { t("close the browser window once you're signed in.").to_string() } else { site.domains.clone() };
            let id = site.id.clone();
            let button = if waiting {
                Some(Button::new(("site", ix)).outline().small().label(t("cancel")).on_click(cx.listener(|this, _, _, cx| {
                    if let Some((_, cancel)) = &this.site_sign_in {
                        cancel.cancel();
                    }
                    cx.notify();
                })))
            } else if site.signed_in {
                Some(Button::new(("site", ix)).ghost().small().label(t("sign out")).on_click(cx.listener(move |this, _, _, cx| {
                    if cookies::clear_site_cookies(&id).is_err() {
                        this.notify(false, Mark::Error, t("couldn't sign out"), id.clone());
                    }
                    this.refresh_sites();
                    cx.notify();
                })))
            } else {
                site.login.clone().map(|target| {
                    let name = site.name.clone();
                    Button::new(("site", ix))
                        .outline()
                        .small()
                        .label(t("sign in"))
                        // One sign-in window at a time: they share a browser profile
                        .disabled(self.site_sign_in.is_some())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.sign_in_site(target.clone(), name.clone(), cx);
                            cx.notify();
                        }))
                })
            };
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().truncate().child(site.name.clone()))
                        .child(div().text_xs().text_color(theme.muted_foreground).when(!waiting, |d| d.truncate()).child(detail)),
                )
                .when(site.signed_in, |row| row.child(div().text_xs().text_color(theme.muted_foreground).child(t("signed in"))))
                .children(button)
        });
        let rows: Vec<_> = rows.collect();
        let control = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .children(rows)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(Button::new("connectors").outline().icon(Lucide::FolderOpen).label(t("open folder")).on_click(cx.listener(|this, _, _, cx| {
                        match connector::connectors_dir().filter(|dir| std::fs::create_dir_all(dir).is_ok()) {
                            Some(dir) => crate::open(&dir),
                            None => this.notify(false, Mark::Error, t("couldn't open the folder"), ""),
                        }
                        cx.notify();
                    })))
                    .child(Button::new("connectors-refresh").ghost().icon(Lucide::RefreshCw).label(t("refresh")).on_click(cx.listener(|this, _, _, cx| {
                        this.refresh_sites();
                        cx.notify();
                    }))),
            );
        field(t("connectors"), t("add a .json file here to teach lupo another site. only add files you trust."), control, cx)
    }

    /// What the chosen "file name" looks like, and the folder it lands in.
    fn filename_preview(&self, cx: &App) -> Div {
        const TITLE: &str = "Never Gonna Give You Up";
        let theme = cx.theme();
        // Plain muted text on `secondary` is only 3.8:1 in the light theme
        let quiet = theme.muted_foreground.blend(theme.foreground.opacity(0.3));
        let muted = |text: &'static str| div().flex_shrink_0().text_color(quiet).child(text);
        let name = || div().min_w_0().truncate().font_weight(FontWeight::BOLD).child(TITLE);
        let pill = |text: &'static str| {
            div().flex_shrink_0().px_1p5().text_xs().rounded(theme.radius).border_1().border_color(theme.border).bg(theme.background).child(text)
        };
        let parts = div().flex().items_center().min_w_0().text_sm();
        let parts = match self.settings.filename {
            "uploader - title" => parts.child(pill("Rick Astley")).child(muted(" - ")).child(name()),
            "date - title" => parts.child(pill("2009-10-25")).child(muted(" - ")).child(name()),
            "title [id]" => parts.child(name()).child(pill("[dQw4w9WgXcQ]").ml_1p5()),
            _ => parts.child(name()),
        };
        div()
            .w_full()
            .px_3()
            .py_2p5()
            .flex()
            .flex_col()
            .gap_1()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .child(Icon::new(Lucide::FilePlay).small().text_color(quiet))
                    .child(parts.child(muted(".mp4"))),
            )
            .child(div().text_xs().text_color(quiet).truncate().child(format!("{}/", self.folder_name())))
    }

    fn section_columns(&self, cx: &mut Context<Self>) -> (Div, Div) {
        let view = cx.entity().downgrade();
        // Built first: they need the context to themselves
        let background = (self.section == 1).then(|| self.background_field(cx));
        let connectors = (self.section == 4).then(|| self.connectors_field(cx));
        let s = &self.settings;
        let choice_row = |title: &str, hint: &str, id: &'static str, choices: &'static [&'static str], current: &'static str, apply: Apply| {
            field(title, hint, select(self.menu_epoch(id), id, choices, current, view.clone(), apply), cx)
        };
        let switch = |id: &'static str, label: &str, on: bool, apply: fn(&mut Lupo, bool)| {
            toggle(id, label, on, view.clone(), apply)
        };
        let switch_row = |title: &str, hint: &str, id: &'static str, label: &str, on: bool, apply: fn(&mut Lupo, bool)| {
            field(title, hint, switch(id, label, on, apply), cx)
        };
        match self.section {
            0 => (
                column()
                    .child(group_heading(t("saving"), cx))
                    .child(field(
                        t("download folder"),
                        "",
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_sm()
                                            .px_3()
                                            .py_1p5()
                                            .rounded(cx.theme().radius)
                                            .border_1()
                                            .border_color(cx.theme().border)
                                            .truncate()
                                            .child(self.save_to.display().to_string()),
                                    )
                                    .child(
                                        Button::new("browse")
                                            .outline()
                                            .icon(Lucide::FolderOpen)
                                            .label(t("browse"))
                                            .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx))),
                                    ),
                            )
                            .child(switch("playlist-folder", t("put each playlist in its own folder"), s.playlist_folder, |this, on| this.settings.playlist_folder = on)),
                        cx,
                    ))
                    .child(choice_row(
                        t("when file exists"),
                        t("what happens when the folder already has a file with the same name."),
                        "overwrite",
                        &OVERWRITES,
                        s.overwrite_mode,
                        |this, v, _, _| this.settings.overwrite_mode = v,
                    ))
                    .child(choice_row(
                        t("when a download finishes"),
                        t("show in folder opens the file's folder with the file selected."),
                        "after",
                        &AFTER,
                        s.after_download,
                        |this, v, _, _| this.settings.after_download = v,
                    )),
                column()
                    .child(group_heading(t("naming & app"), cx))
                    .child(field(
                        t("file name"),
                        "",
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap_2()
                            .child(select(self.menu_epoch("filename"), "filename", &FILENAMES, s.filename, view.clone(), |this, v, _, _| this.settings.filename = v))
                            .child(self.filename_preview(cx)),
                        cx,
                    ))
                    .child(choice_row(
                        t("language"),
                        t("the app's language. video titles stay as the site wrote them."),
                        "language",
                        &LANGUAGES,
                        s.language,
                        |this, v, window, cx| {
                            this.settings.language = v;
                            this.apply_language(window, cx);
                        },
                    ))
                    .child(switch("notify", t("notify me when a download finishes"), s.notify, |this, on| this.settings.notify = on)),
            ),
            1 => (
                column()
                    .child(group_heading(t("theme & interface"), cx))
                    .child(field(
                        t("theme"),
                        t("auto follows your computer's light or dark mode."),
                        theme_select(self.menu_epoch("theme"), s.theme, view.clone(), |this, v, window, cx| {
                            this.settings.theme = v;
                            apply_theme(v, window, cx);
                        }),
                        cx,
                    ))
                    .child(switch_row(t("interface"), "", "speed-graph", t("show the speed graph while downloading"), s.show_speed_graph, |this, on| this.settings.show_speed_graph = on)),
                column()
                    .child(group_heading(t("background"), cx))
                    .children(background),
            ),
            2 => (
                column()
                    .child(group_heading(t("video"), cx))
                    .child(choice_row(
                        t("video codec"),
                        t("auto picks the best available codec. h264 offers broad compatibility. if your preferred codec is unavailable, lupo uses another."),
                        "codec",
                        &CODECS,
                        s.codec,
                        |this, v, _, _| this.settings.codec = v,
                    ))
                    .child(switch_row(
                        t("sound"),
                        t("videos are saved without their sound track. audio downloads aren't affected."),
                        "mute",
                        t("mute videos"),
                        s.mute_video,
                        |this, on| this.settings.mute_video = on,
                    ))
                    .child(choice_row(
                        t("subtitles"),
                        t("embeds the uploader's subtitles in this language, if the video has them."),
                        "subtitles",
                        &SUBTITLES,
                        s.subtitles,
                        |this, v, _, _| this.settings.subtitles = v,
                    ))
                    .child(choice_row(
                        t("sponsor segments"),
                        t("youtube only. paid promotions, self-promotion and subscribe reminders, from the community sponsorblock list."),
                        "sponsorblock",
                        &SPONSOR,
                        s.sponsorblock,
                        |this, v, _, _| this.settings.sponsorblock = v,
                    )),
                column()
                    .child(group_heading(t("audio"), cx))
                    .child(choice_row(
                        t("audio bitrate"),
                        t("used when converting to mp3, m4a or opus. a higher bitrate can't add detail the source doesn't have."),
                        "bitrate",
                        &BITRATES,
                        s.audio_bitrate,
                        |this, v, _, _| this.settings.audio_bitrate = v,
                    ))
                    .child(switch_row(
                        t("loudness"),
                        t("brings every track to the loudness streaming apps use (-14 LUFS)."),
                        "loudnorm",
                        t("even out loudness"),
                        s.loudnorm,
                        |this, on| this.settings.loudnorm = on,
                    ))
                    .child(group_heading(t("images"), cx).pt_2())
                    .child(choice_row(
                        t("image format"),
                        t("used when saving pictures or galleries. original keeps the format the site sent."),
                        "image-format",
                        &crate::IMAGE_FORMATS,
                        self.image_format,
                        |this, v, _, _| this.image_format = v,
                    ))
                    .child(choice_row(
                        t("max gallery items"),
                        t("the most pictures lupo reads from one gallery link."),
                        "gallery-limit",
                        &GALLERY_LIMITS,
                        s.gallery_limit,
                        |this, v, _, _| this.settings.gallery_limit = v,
                    )),
            ),
            3 => (
                column()
                    .child(group_heading(t("embed in the file"), cx))
                    .child(toggle_list([
                        switch("metadata", t("title, uploader and date"), s.embed_metadata, |this, on| this.settings.embed_metadata = on),
                        switch("thumbnail", t("thumbnail as cover art"), s.embed_thumbnail, |this, on| this.settings.embed_thumbnail = on),
                        switch("chapters", t("chapters"), s.embed_chapters, |this, on| this.settings.embed_chapters = on),
                    ]))
                    .child(field_hint(t("cover art is skipped for webm and wav files, and chapters for wav files, because those formats can't hold them."), cx)),
                column()
                    .child(group_heading(t("file info"), cx))
                    .child(choice_row(
                        t("file date"),
                        t("the date your file browser shows for the file."),
                        "file-date",
                        &DATES,
                        s.file_date,
                        |this, v, _, _| this.settings.file_date = v,
                    ))
                    .child(switch_row(t("also save"), "", "write-thumbnail", t("the thumbnail as a .jpg next to the file"), s.write_thumbnail, |this, on| this.settings.write_thumbnail = on)),
            ),
            _ => (
                column()
                    .child(group_heading(t("network & storage"), cx))
                    .child(choice_row(
                        t("downloads at once"),
                        t("more at once can be faster, but youtube may block your connection for a while if you go too high."),
                        "simultaneous",
                        &SIMULTANEOUS,
                        s.simultaneous,
                        |this, v, _, _| this.settings.simultaneous = v,
                    ))
                    .child(choice_row(
                        t("parts at once"),
                        t("for sites that send video in small parts. more parts can make those downloads faster."),
                        "fragments",
                        &FRAGMENTS,
                        s.fragments,
                        |this, v, _, _| this.settings.fragments = v,
                    ))
                    .child(choice_row(
                        t("speed limit"),
                        t("per download. leaves room for everything else on your connection."),
                        "speed",
                        &LIMITS,
                        s.speed_limit,
                        |this, v, _, _| this.settings.speed_limit = v,
                    ))
                    .child(choice_row(
                        t("connection"),
                        t("if youtube blocks your downloads, try forcing ipv4 or ipv6."),
                        "ip",
                        &IPS,
                        s.ip_version,
                        |this, v, _, _| this.settings.ip_version = v,
                    ))
                    .child(field(
                        t("duplicates"),
                        t("skipping remembers each link you download. saving space keeps one copy on disk of identical files, so editing one changes them all."),
                        toggle_list([
                            switch("skip-duplicates", t("skip links already downloaded"), s.skip_duplicates, |this, on| this.settings.skip_duplicates = on),
                            switch("dedup", t("save space on identical files"), s.deduplicate_files, |this, on| this.settings.deduplicate_files = on),
                        ]),
                        cx,
                    )),
                column()
                    .child(group_heading(t("accounts & system"), cx))
                    .child(choice_row(
                        t("sign-in cookies"),
                        t("uses your browser's logged-in cookies, so private, age-restricted and members-only videos work. they never leave this computer."),
                        "cookies",
                        &BROWSERS,
                        s.cookies_from,
                        |this, v, _, _| this.settings.cookies_from = v,
                    ))
                    .children(connectors)
                    .child(field(
                        t("system"),
                        t("sites change often, so old dependencies stop working. turn this off only if an update broke something."),
                        toggle_list(
                            // Only macOS has caffeinate; hide the switch where it would do nothing
                            cfg!(target_os = "macos")
                                .then(|| switch("awake", t("keep the computer awake while downloading"), s.keep_awake, |this, on| this.settings.keep_awake = on))
                                .into_iter()
                                .chain([switch("update", t("update lupo and its dependencies on start"), s.update_ytdlp, |this, on| this.settings.update_ytdlp = on)]),
                        ),
                        cx,
                    )),
            ),
        }
    }

    pub fn settings_page(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let tabs = div()
            .flex()
            .flex_wrap()
            .gap_1()
            .pb_2()
            .border_b_1()
            .border_color(theme.border)
            .children(SECTIONS.iter().enumerate().map(|(ix, name)| {
                Button::new(("section", ix))
                    .ghost()
                    .icon(section_icon(ix))
                    .label(t(name))
                    .selected(ix == self.section)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = ix;
                        cx.notify();
                    }))
            }));
        let header = div()
            .flex()
            .items_center()
            .child(div().flex_1().text_2xl().font_weight(FontWeight::SEMIBOLD).child(t("settings")))
            .child(
                Button::new("reset")
                    .outline()
                    .icon(Lucide::RotateCcw)
                    .label(t("reset to default"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.settings = Settings::default();
                        this.background_image = None;
                        this.sync_background(window, cx);
                        apply_theme(this.settings.theme, window, cx);
                        this.apply_language(window, cx);
                        this.save();
                        cx.notify();
                    })),
            );
        let (left, right) = self.section_columns(cx);
        let theme = cx.theme();
        let options = div()
            .id("settings-page")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_10()
            .py_8()
            .flex()
            .flex_col()
            .gap_6()
            .child(header)
            .child(tabs)
            .child(div().flex().gap_10().child(left).child(div().w(px(1.)).bg(theme.border)).child(right));
        // Pinned to the bottom of the window, not trailing after the last option
        let footer = div()
            .flex_shrink_0()
            .flex()
            .justify_between()
            .px_10()
            .py_3()
            .border_t_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .items_center()
            .child(t("changes save automatically"))
            .child(
                Button::new("changelog")
                    .ghost()
                    .xsmall()
                    .label(concat!("lupo v", env!("CARGO_PKG_VERSION")))
                    .tooltip(t("what's new?"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_changelog = true;
                        cx.notify();
                    })),
            );
        div().size_full().flex().flex_col().child(options).child(footer)
    }
}

/// Every saved key and the values it accepts (`None` = true/false).
#[cfg(test)]
pub(crate) const CHOICES: &[(&str, Option<&[&str]>)] = &[
    ("theme", Some(&THEMES)),
    ("filename", Some(&FILENAMES)),
    ("codec", Some(&CODECS)),
    ("subtitles", Some(&SUBTITLES)),
    ("sponsorblock", Some(&SPONSOR)),
    ("mute_video", None),
    ("audio_bitrate", Some(&BITRATES)),
    ("loudnorm", None),
    ("embed_metadata", None),
    ("embed_thumbnail", None),
    ("embed_chapters", None),
    ("simultaneous", Some(&SIMULTANEOUS)),
    ("keep_awake", None),
    ("cookies_from", Some(&BROWSERS)),
    ("notify", None),
    ("after_download", Some(&AFTER)),
    ("playlist_folder", None),
    ("speed_limit", Some(&LIMITS)),
    ("fragments", Some(&FRAGMENTS)),
    ("ip_version", Some(&IPS)),
    ("file_date", Some(&DATES)),
    ("write_thumbnail", None),
    ("update_ytdlp", None),
    ("language", Some(&LANGUAGES)),
    ("skip_duplicates", None),
    ("deduplicate_files", None),
    ("background_dim", Some(&BG_DIMS)),
    ("overwrite_mode", Some(&OVERWRITES)),
    ("gallery_limit", Some(&GALLERY_LIMITS)),
    ("show_speed_graph", None),
];

/// The setting values shown through `t`, for the translation test.
#[cfg(test)]
pub(crate) fn translated_choices() -> Vec<&'static str> {
    let words = ["no limit", "none", "all", "auto"];
    THEMES.into_iter().chain(FILENAMES).chain(AFTER).chain(DATES).chain(SPONSOR).chain(SECTIONS).chain(BG_DIMS).chain(OVERWRITES).chain(words).collect()
}

/// Any valid combination of settings.
#[cfg(test)]
pub(crate) fn random(rng: &mut crate::check::Rng) -> Settings {
    let saved = CHOICES
        .iter()
        .map(|(key, choices)| {
            let value = match choices {
                Some(c) => rng.pick(c).to_string(),
                None => rng.coin().to_string(),
            };
            (key.to_string(), value)
        })
        .collect();
    Settings::from_saved(&saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::cases;

    #[test]
    fn saved_file_round_trips() {
        cases(2000, |rng| {
            let s = random(rng);
            assert_eq!(Settings::from_saved(&parse(&s.text())), s);
        });
    }

    /// Whatever the file holds (edited by hand, from an older version, garbage), every value
    /// that comes out is one of the choices.
    #[test]
    fn values_are_always_choices() {
        let keys: Vec<&str> = CHOICES.iter().map(|(k, _)| *k).collect();
        cases(2000, |rng| {
            let mut text = String::new();
            for _ in 0..rng.below(40) {
                let key = if rng.coin() { rng.pick(&keys).to_string() } else { rng.string(8) };
                text += &format!("{key}={}\n", rng.string(12));
            }
            let saved = parse(&Settings::from_saved(&parse(&text)).text());
            assert_eq!(saved.len(), CHOICES.len(), "every key written once");
            for (key, choices) in CHOICES {
                let v = &saved[*key];
                match choices {
                    Some(c) => assert!(c.contains(&v.as_str()), "{key}={v:?}"),
                    None => assert!(v == "true" || v == "false", "{key}={v:?}"),
                }
            }
        });
    }

    #[test]
    fn background_pictures() {
        use crate::background::is_supported;
        use std::path::Path;
        for name in ["/a/Wall.JPeG", "b.webp", "wall.gif", "wall.png", "wall.bmp", "clip.mp4", "clip.WebM", "clip.MOV", "clip.mkv", "clip.m4v", "clip.avi"] {
            assert!(is_supported(Path::new(name)), "{name}");
        }
        for name in ["wall.txt", "wall.mp3", "/a/png"] {
            assert!(!is_supported(Path::new(name)), "{name}");
        }
        assert_eq!(one_line(Path::new("/a=b/w.png")), "/a=b/w.png");
        assert_eq!(one_line(Path::new("/a\ntheme=dark.png")), "");
        assert_eq!(one_line(Path::new("/a\rtheme=dark.mp4")), "");
        // Each step shows more of the picture, and none hides it or the veil entirely
        for dark in [true, false] {
            let veils = BG_DIMS.map(|dim| veil(dim, dark));
            assert!(veils.windows(2).all(|w| w[0] > w[1]) && veils[0] < 1. && veils[3] > 0.);
        }
    }

    #[test]
    fn defaults() {
        assert_eq!(Settings::from_saved(&Saved::new()), Settings::default());
        assert_eq!(Settings::from_saved(&parse(&Settings::default().text())), Settings::default());
    }

    /// I-27: settings writes go through a sibling staging file and rename atomically.
    #[test]
    fn write_atomic_replaces_without_leaving_staging_files() {
        let dir = std::env::temp_dir().join(format!("lupo-settings-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.txt");
        write_atomic(&path, b"theme=nord\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "theme=nord\n");
        write_atomic(&path, b"theme=dracula\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "theme=dracula\n");
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(entries, ["settings.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
