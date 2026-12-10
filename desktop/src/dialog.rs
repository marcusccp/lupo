//! The download dialog shown after paste link when smart mode is off: a quality list for one
//! video, a checklist for a playlist or gallery, or the name and size of a picture or file.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
};
use gpui_kit::{
    App, Context, Div, FontWeight, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, div, prelude::FluentBuilder as _, px,
};

use crate::download::{DirectInfo, Fetched, ImageInfo, SignInTarget, browser_sign_in_and_lookup, loaded_connectors, lookup, sign_in_target};
use crate::engine::{self, CancelFlag, EngineKind, browser, connector, image};
use crate::i18n::{t, tf};
use crate::{Extra, Kind, Lupo, QUALITIES, bytes, duration, height, modal, picker};

pub struct Pending {
    pub url: String,
    /// None while yt-dlp is still reading the link
    pub info: Option<Result<Fetched, String>>,
    pub kind: Kind,
    pub height: Option<u32>,
    /// Playlist entries or gallery pictures to download, by index
    pub picked: Vec<bool>,
    /// Set when the lookup failed in a way a browser sign-in may fix
    pub target: Option<SignInTarget>,
    /// Closes the browser window
    pub sign_in_cancel: Option<CancelFlag>,
    pub signing_in: bool,
}

/// Where to send someone whose link failed, if signing in could help and there is a browser for it.
fn sign_in_offer(url: &str, error: &str) -> Option<SignInTarget> {
    browser::find_chromium()?;
    let helps = connector::is_auth_error(error)
        || error.contains("sign-in")
        || image::is_instagram_post(url)
        || connector::match_url(&loaded_connectors(), url).is_some();
    helps.then(|| sign_in_target(url)).flatten()
}

/// The link and engine a file's row downloads with.
fn direct_row(page: String, connector: Option<EngineKind>, file: DirectInfo) -> (String, Extra) {
    let mut extra = Extra { engine: Some(EngineKind::Direct), auth: file.auth, ..Default::default() };
    if file.captured.is_some() {
        extra.title = Some(file.filename);
        (file.url, extra)
    } else if connector.is_some() {
        // The connector reads its page again, so the row keeps the page link, not the file's
        extra.engine = connector;
        (page, extra)
    } else {
        (file.url, extra)
    }
}

#[test]
fn file_rows_keep_the_link_their_engine_can_read() {
    let file = |captured: Option<&str>| DirectInfo {
        url: "https://cdn.test/v.mp4".into(),
        filename: "Name.mp4".into(),
        content_type: None,
        total_bytes: None,
        auth: Default::default(),
        captured: captured.map(String::from),
    };
    let row = |connector, captured| {
        let (url, extra) = direct_row("https://site.test/page".into(), connector, file(captured));
        (url, extra.engine, extra.title)
    };
    let media = "https://cdn.test/v.mp4".to_string();
    assert_eq!(row(None, None), (media.clone(), Some(EngineKind::Direct), None));
    assert_eq!(row(Some(EngineKind::Connector), None), ("https://site.test/page".into(), Some(EngineKind::Connector), None));
    assert_eq!(row(Some(EngineKind::Connector), Some("x")), (media, Some(EngineKind::Direct), Some("Name.mp4".into())));
}

/// "1200×800 · PNG"
fn picture_meta(image: &ImageInfo) -> String {
    let size = image.width.zip(image.height).map(|(w, h)| format!("{w}×{h}"));
    size.into_iter().chain([image.ext.to_uppercase()]).collect::<Vec<_>>().join(" · ")
}

/// Radio dot (one choice) or checkbox (many).
fn mark(on: bool, round: bool, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .size(px(16.))
        .flex_shrink_0()
        .rounded(if round { px(8.) } else { px(3.) })
        .border_1()
        .border_color(if on { theme.foreground } else { theme.border })
        .when(on && !round, |d| d.bg(theme.foreground).text_color(theme.background))
        .flex()
        .items_center()
        .justify_center()
        .when(on && round, |d| d.child(div().size(px(6.)).rounded_full().bg(theme.foreground)))
        .when(on && !round, |d| d.child(Icon::new(Lucide::Check).size(px(12.))))
}

/// Selectable row shared by playlist entries and gallery pictures.
fn checklist_row(
    id: (&'static str, usize),
    ix: usize,
    title: String,
    detail: String,
    on: bool,
    view: WeakEntity<Lupo>,
    cx: &App,
) -> impl gpui_kit::IntoElement {
    let theme = cx.theme();
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_3()
        .px_3()
        .py_1p5()
        .rounded(theme.radius)
        .hover(|r| r.bg(theme.secondary))
        .child(mark(on, false, cx))
        .child(div().w(px(28.)).text_xs().text_color(theme.muted_foreground).child(format!("{}", ix + 1)))
        .child(div().flex_1().min_w_0().text_sm().truncate().child(title))
        .child(div().text_xs().text_color(theme.muted_foreground).child(detail))
        .on_click(move |_, _, cx| {
            view.update(cx, |this, cx| {
                if let Some(on) = this.pending.as_mut().and_then(|p| p.picked.get_mut(ix)) {
                    *on = !*on;
                }
                cx.notify();
            })
            .ok();
        })
}

impl Lupo {
    pub(crate) fn open_dialog(&mut self, url: String, cx: &mut Context<Self>) {
        self.close_dialog();
        self.pending = Some(Pending {
            url: url.clone(),
            info: None,
            kind: self.kind,
            height: height(self.quality),
            picked: Vec::new(),
            target: None,
            sign_in_cancel: None,
            signing_in: false,
        });
        let (cookies, ip) = (self.settings.cookies_from, self.settings.ip_version);
        let limit = self.settings.gallery_items();
        let fetch = cx.background_executor().spawn({
            let url = url.clone();
            async move { lookup(&url, cookies, ip, limit) }
        });
        cx.spawn(async move |this, cx| {
            let info = fetch.await;
            this.update(cx, |this, cx| {
                // The dialog may have been closed, or reopened for another link
                if this.pending.as_ref().is_some_and(|p| p.url == url) {
                    this.show_found(info);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Puts a lookup's answer into the open dialog.
    fn show_found(&mut self, info: Result<Fetched, String>) {
        let Some(p) = self.pending.as_mut() else { return };
        (p.target, p.sign_in_cancel, p.signing_in) = (None, None, false);
        match &info {
            Ok(Fetched::Video(i)) => {
                if p.kind != Kind::Audio {
                    p.kind = Kind::Video;
                }
                // Keep the toolbar's quality if this video has it, else take the tallest
                if !i.qualities.iter().any(|q| Some(q.0) == p.height) {
                    p.height = i.qualities.first().map(|q| q.0);
                }
            }
            Ok(Fetched::Playlist(list)) => p.picked = vec![true; list.entries.len()],
            Ok(Fetched::Image(_)) => p.kind = Kind::Image,
            Ok(Fetched::Gallery(gallery)) => {
                p.kind = Kind::Image;
                p.picked = vec![true; gallery.items.len()];
            }
            Ok(Fetched::DirectFile(file)) => p.kind = Kind::of_file(&file.filename),
            Err(error) => p.target = sign_in_offer(&p.url, error),
        }
        p.info = Some(info);
    }

    /// Every way out of the dialog, so a sign-in window never outlives it.
    pub(crate) fn close_dialog(&mut self) {
        if let Some(cancel) = self.pending.take().and_then(|p| p.sign_in_cancel) {
            cancel.cancel();
        }
    }

    fn sign_in_from_dialog(&mut self, cx: &mut Context<Self>) {
        let (cookies, ip, limit) = (self.settings.cookies_from, self.settings.ip_version, self.settings.gallery_items());
        let Some(p) = self.pending.as_mut() else { return };
        let Some(target) = p.target.clone() else { return };
        let cancel = CancelFlag::default();
        (p.sign_in_cancel, p.signing_in) = (Some(cancel.clone()), true);
        let url = p.url.clone();
        let flag = cancel.clone();
        let fetch = cx.background_executor().spawn(async move { browser_sign_in_and_lookup(target, url, cookies, ip, limit, flag) });
        cx.spawn(async move |this, cx| {
            let info = fetch.await;
            this.update(cx, |this, cx| {
                // Cancelled or closed: a newer dialog must not get this answer
                if !cancel.is_cancelled() {
                    this.show_found(info);
                    this.refresh_sites();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn cancel_sign_in(&mut self) {
        if let Some(p) = self.pending.as_mut() {
            p.signing_in = false;
            if let Some(cancel) = p.sign_in_cancel.take() {
                cancel.cancel();
            }
        }
    }

    pub(crate) fn dialog(&self, cx: &mut Context<Self>) -> Div {
        let p = self.pending.as_ref().expect("dialog without a link");
        let view = cx.entity().downgrade();
        let theme = cx.theme();
        let found = p.info.as_ref().and_then(|info| info.as_ref().ok());
        let file = matches!(found, Some(Fetched::DirectFile(_)));
        let pictures = matches!(found, Some(Fetched::Image(_) | Fetched::Gallery(_)));
        // A plain file is saved as it is, whatever its kind
        let audio = p.kind == Kind::Audio && !file;
        let (formats, format, format_suffix) = self.format_options(p.kind);
        let muted = |text: String| div().text_xs().text_color(theme.muted_foreground).truncate().child(text);
        let (video, list) = match found {
            Some(Fetched::Video(v)) => (Some(v), None),
            Some(Fetched::Playlist(l)) => (None, Some(l)),
            _ => (None, None),
        };
        let gallery = match found {
            Some(Fetched::Gallery(g)) => Some(g),
            _ => None,
        };
        let checklist = list.is_some() || gallery.is_some();
        let picked = p.picked.iter().filter(|on| **on).count();

        let title = match found {
            Some(Fetched::Playlist(l)) => tf("download playlist: {} of {}", &[&picked, &l.entries.len()]),
            Some(Fetched::Gallery(g)) => tf("download gallery: {} of {}", &[&picked, &g.items.len()]),
            Some(Fetched::Image(_)) => t("download image").into(),
            Some(Fetched::DirectFile(_)) => t("download file").into(),
            _ if audio => t("download audio").into(),
            _ => t("download video").into(),
        };
        let described = |name: &str, meta: Vec<String>| {
            div()
                .flex_1()
                .min_w_0()
                .child(div().font_weight(FontWeight::MEDIUM).truncate().child(name.to_string()))
                .child(muted(meta.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")))
        };
        let media = match &p.info {
            None => div().flex_1().min_w_0().child(t("reading the link…")).child(muted(p.url.clone())),
            Some(Err(err)) => {
                let column = div().flex_1().min_w_0().flex().flex_col().items_start().child(div().w_full().truncate().child(p.url.clone()));
                if p.signing_in {
                    let hint = if p.target.as_ref().is_some_and(|target| target.capture_media) {
                        t("play the video in that window, or close it once you're signed in.")
                    } else {
                        t("close the browser window once you're signed in.")
                    };
                    column
                        .child(div().text_xs().child(t("waiting for browser sign-in…")))
                        .child(div().text_xs().text_color(theme.muted_foreground).child(hint))
                        .child(Button::new("sign-in-cancel").outline().small().mt_2().label(t("cancel")).on_click(cx.listener(|this, _, _, cx| {
                            this.cancel_sign_in();
                            cx.notify();
                        })))
                } else {
                    column.child(div().text_xs().text_color(theme.danger).child(crate::safe_ui_error(t(err), t("download failed")))).when(p.target.is_some(), |column| {
                        column.child(Button::new("sign-in").outline().small().mt_2().icon(Lucide::LogIn).label(t("sign in in browser")).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.sign_in_from_dialog(cx);
                                cx.notify();
                            },
                        )))
                    })
                }
            }
            Some(Ok(Fetched::Video(info))) => {
                let mut meta: Vec<String> = info.seconds.map(duration).into_iter().collect();
                meta.push(info.uploader.clone());
                described(&info.title, meta)
            }
            Some(Ok(Fetched::Playlist(list))) => {
                let total: f64 = list.entries.iter().filter_map(|e| e.seconds).sum();
                let mut meta = vec![tf("{} videos", &[&list.entries.len()])];
                if total > 0. {
                    meta.push(duration(total));
                }
                meta.push(list.uploader.clone());
                described(&list.title, meta)
            }
            Some(Ok(Fetched::Image(image))) => described(&image.title, vec![picture_meta(image), image.uploader.clone()]),
            Some(Ok(Fetched::Gallery(g))) => described(&g.title, vec![tf("{} images", &[&g.items.len()]), g.uploader.clone()]),
            Some(Ok(Fetched::DirectFile(file))) => described(
                &file.filename,
                vec![
                    file.total_bytes.map(|n| bytes(n as f64)).unwrap_or_default(),
                    file.content_type.clone().unwrap_or_default(),
                ],
            ),
        };

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .px_5()
            .pt_4()
            .pb_3()
            .border_b_1()
            .border_color(theme.border)
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(Button::new("close-dialog").ghost().small().icon(Lucide::X).on_click(cx.listener(|this, _, _, cx| {
                this.close_dialog();
                cx.notify();
            })));

        let preview = match found {
            Some(Fetched::Video(v)) => v.thumb.clone(),
            Some(Fetched::Image(image)) => image.thumb.clone(),
            _ => None,
        };
        let thumb = crate::thumb_box(preview, p.kind, 96., cx);

        let quality = p.height.map_or("best".to_string(), |h| format!("{h}p"));
        let options = div()
            .flex()
            .items_center()
            .gap_2()
            .when(!pictures && !file, |o| {
                o.child(picker(
                    "dialog-kind",
                    "download",
                    p.kind.label().into(),
                    &crate::KINDS,
                    p.kind.label(),
                    view.clone(),
                    |this, v| {
                        if let Some(p) = &mut this.pending {
                            p.kind = Kind::from_label(v);
                        }
                    },
                    self.menu_epoch("dialog-kind"),
                    cx,
                ))
            })
            // One video lists its real qualities below; a playlist uses one setting for all
            .when(list.is_some() && !audio, |o| {
                o.child(picker(
                    "dialog-quality",
                    "quality",
                    quality.clone().into(),
                    &QUALITIES,
                    QUALITIES.iter().find(|q| **q == quality).copied().unwrap_or("best"),
                    view.clone(),
                    |this, v| {
                        if let Some(p) = &mut this.pending {
                            p.height = height(v);
                        }
                    },
                    self.menu_epoch("dialog-quality"),
                    cx,
                ))
            })
            .when(!file, |o| {
                let format_id = match format_suffix {
                    "audio" => "dialog-format-audio",
                    "image" => "dialog-format-image",
                    _ => "dialog-format-video",
                };
                o.child(picker(
                    format_id,
                    "format",
                    format.into(),
                    formats,
                    format,
                    view.clone(),
                    |this, v| {
                        if let Some(kind) = this.pending.as_ref().map(|p| p.kind) {
                            this.set_format(kind, v);
                        }
                    },
                    self.menu_epoch(format_id),
                    cx,
                ))
            })
            .when(checklist, |o| {
                let all = picked == p.picked.len();
                o.child(div().flex_1()).child(
                    div()
                        .id("pick-all")
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_sm()
                        .child(mark(all, false, cx))
                        .child(t("select all"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(p) = &mut this.pending {
                                p.picked.fill(!all);
                            }
                            cx.notify();
                        })),
                )
            });

        let picture_rows: Vec<_> = gallery
            .iter()
            .flat_map(|g| g.items.iter().enumerate())
            .map(|(ix, image)| {
                let on = p.picked.get(ix).copied().unwrap_or(false);
                checklist_row(("picture", ix), ix, image.title.clone(), picture_meta(image), on, view.clone(), cx)
            })
            .collect();

        let qualities = match video {
            Some(v) if !audio => v.qualities.as_slice(),
            _ => &[],
        };
        let quality_rows = qualities.iter().enumerate().map(|(ix, &(h, fps, size))| {
            let on = p.height == Some(h);
            div()
                .id(("quality", ix))
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .rounded(theme.radius)
                .when(on, |r| r.bg(theme.secondary))
                .hover(|r| r.bg(theme.secondary))
                .child(mark(on, true, cx))
                .child(div().w(px(80.)).child(format!("{h}p")))
                .child(div().flex_1().text_color(theme.muted_foreground).child(fps.map_or(String::new(), |f| format!("{f:.0}fps"))))
                .child(div().text_color(theme.muted_foreground).child(size.map_or(String::new(), |s| format!("~{}", bytes(s)))))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(p) = &mut this.pending {
                        p.height = Some(h);
                    }
                    cx.notify();
                }))
        });
        let entry_rows: Vec<_> = list
            .iter()
            .flat_map(|l| l.entries.iter().enumerate())
            .map(|(ix, entry)| {
                let on = p.picked.get(ix).copied().unwrap_or(false);
                checklist_row(("entry", ix), ix, entry.title.clone(), entry.seconds.map(duration).unwrap_or_default(), on, view.clone(), cx)
            })
            .collect();

        let body = div()
            .id("dialog-body")
            .max_h(px(300.))
            .overflow_y_scroll()
            .px_5()
            .py_3()
            .flex()
            .flex_col()
            .gap_1()
            .when(audio, |b| {
                b.child(muted(if format == "original" {
                    t("keeps the original audio stream, no conversion.").into()
                } else if crate::lossless(format) {
                    tf("converted to {}, lossless.", &[&format])
                } else {
                    tf("converted to {} at {} kbps. the bitrate is in settings → downloads.", &[&format, &self.settings.audio_bitrate])
                }))
            })
            .when(video.is_some() && !audio && format == "srt", |b| {
                b.child(muted(t("saves only the subtitles, as an .srt file. the language is in settings → downloads.").into()))
            })
            .when(video.is_some() && !audio && format == "gif", |b| {
                b.child(muted(t("a gif is 480 px wide at most, without sound.").into()))
            })
            .when(!audio && format != "srt" && video.is_some() && qualities.is_empty(), |b| {
                b.child(muted(t("this site lists no qualities; the best one is downloaded.").into()))
            })
            .when(audio || format != "srt", |b| b.children(quality_rows))
            .children(entry_rows)
            .children(picture_rows);

        let ready = if checklist { picked > 0 } else { found.is_some() };
        let label = if checklist {
            tf(if picked == 1 { "download {} item" } else { "download {} items" }, &[&picked])
        } else {
            t("download").to_string()
        };
        let footer = div()
            .flex()
            .items_center()
            .gap_2()
            .px_5()
            .py_3()
            .border_t_1()
            .border_color(theme.border)
            .child(
                Button::new("dialog-folder")
                    .ghost()
                    .small()
                    .icon(Lucide::Folder)
                    .label(self.folder_name())
                    .tooltip(t("save to"))
                    .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx))),
            )
            .child(div().flex_1())
            .child(Button::new("dialog-cancel").ghost().label(t("cancel")).on_click(cx.listener(|this, _, _, cx| {
                this.close_dialog();
                cx.notify();
            })))
            .child(
                Button::new("dialog-download")
                    .primary()
                    .icon(Lucide::Download)
                    .label(label)
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(p) = this.pending.take()
                            && let Some(Ok(found)) = p.info
                        {
                            let h = p.height.filter(|_| p.kind == Kind::Video);
                            this.enqueue_fetched(p.url, p.kind, h, found, Some(p.picked));
                        }
                        cx.notify();
                    })),
            );

        modal(
            div()
                .w(px(640.))
                .flex()
                .flex_col()
                .child(header)
                .child(div().flex().items_center().gap_3().px_5().py_3().child(thumb).child(media))
                .child(div().px_5().pb_1().child(options))
                .child(body)
                .child(footer),
            Lupo::close_dialog,
            cx,
        )
    }

    /// Queues what a lookup found. `picked` is the dialog's checklist; `None` takes everything.
    pub(crate) fn enqueue_fetched(&mut self, url: String, kind: Kind, height: Option<u32>, found: Fetched, picked: Option<Vec<bool>>) {
        // A connector link is read again when the download runs: its media links can expire
        let connector = (engine::classify_url(&url) == EngineKind::Connector).then_some(EngineKind::Connector);
        let picked = |ix: usize| picked.as_ref().is_none_or(|p| p.get(ix) == Some(&true));
        match found {
            Fetched::Playlist(list) => {
                let name: SharedString = list.title.into();
                let entries: Vec<_> = list.entries.into_iter().enumerate().filter(|(ix, _)| picked(*ix)).collect();
                // New rows go on top, so add the last entry first to keep the playlist's order
                for (_, entry) in entries.into_iter().rev() {
                    self.enqueue(entry.url, kind, height, Some(name.clone()), Extra::default());
                }
            }
            Fetched::Video(v) => {
                // A stream caught in the browser is downloaded as it is; the page is not read again
                let (url, engine, title) = match v.captured {
                    Some(stream) => (stream, Some(EngineKind::Hls), Some(v.title)),
                    None => {
                        let stream = if engine::classify_url(&url) == EngineKind::Hls { EngineKind::Hls } else { EngineKind::YtDlp };
                        (url, connector.or(Some(stream)), None)
                    }
                };
                let extra = Extra { thumb: v.thumb, info_json: v.info_json, engine, title, auth: v.auth };
                self.enqueue(url, kind, height, None, extra);
            }
            Fetched::Image(image) => {
                let (url, engine) = match image.captured {
                    Some(picture) => (picture, Some(EngineKind::Image)),
                    None => (url, connector.or(Some(EngineKind::Image))),
                };
                let extra = Extra { thumb: image.thumb, engine, title: Some(image.title), auth: image.auth, ..Default::default() };
                self.enqueue(url, Kind::Image, None, None, extra);
            }
            Fetched::Gallery(gallery) => {
                let items: Vec<_> = gallery.items.into_iter().enumerate().filter(|(ix, _)| picked(*ix)).collect();
                for (ix, image) in items.into_iter().rev() {
                    // Numbered, so one picture can't replace another
                    let title = format!("{:.120} - {:03}", gallery.title, ix + 1);
                    let extra = Extra { engine: Some(EngineKind::Image), title: Some(title), auth: gallery.auth.clone(), ..Default::default() };
                    self.enqueue(image.url, Kind::Image, None, None, extra);
                }
            }
            Fetched::DirectFile(file) => {
                let kind = Kind::of_file(&file.filename);
                let (url, extra) = direct_row(url, connector, file);
                self.enqueue(url, kind, None, None, extra);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// B-05: every element/picker id reachable from `dialog` is distinct, including format pickers per kind.
    #[test]
    fn dialog_element_ids_are_unique() {
        let src = include_str!("dialog.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap();
        let mut ids = Vec::new();
        for pat in [".id(\"", "Button::new(\"", "picker(\"", ".id((\"", "Button::new((\""] {
            for (at, _) in prod.match_indices(pat) {
                let rest = &prod[at + pat.len()..];
                if let Some(end) = rest.find('"') {
                    ids.push(rest[..end].to_string());
                }
            }
        }
        for fmt_id in ["dialog-format-video", "dialog-format-audio", "dialog-format-image"] {
            assert!(prod.contains(&format!("\"{fmt_id}\"")), "missing {fmt_id}");
            ids.push(fmt_id.to_string());
        }
        assert!(ids.len() >= 10, "expected >=10 ids in dialog.rs, found {ids:?}");
        let mut unique = std::collections::HashSet::new();
        for id in &ids {
            assert!(unique.insert(id.clone()), "duplicate dialog id: {id:?}");
        }
    }
}
