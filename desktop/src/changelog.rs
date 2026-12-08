//! "what's new?": CHANGELOG.md, built into the app and shown in a window of its own.

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
};
use gpui_kit::{
    App, Context, Div, FontWeight, InteractiveElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};

use crate::i18n::{t, tf};
use crate::{Lupo, modal};

const TEXT: &str = include_str!("../CHANGELOG.md");

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ChangeKind {
    Added,
    Changed,
    Removed,
}

pub struct Release {
    pub version: String,
    pub items: Vec<(ChangeKind, String)>,
}

/// "## <version>" headings, each followed by "[+] ...", "[\~] ..." and "[-] ..." lines.
pub fn parse(text: &str) -> Vec<Release> {
    let tags = [("[+]", ChangeKind::Added), ("[\\~]", ChangeKind::Changed), ("[~]", ChangeKind::Changed), ("[-]", ChangeKind::Removed)];
    let mut releases: Vec<Release> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(version) = line.strip_prefix("## ") {
            releases.push(Release { version: version.trim().into(), items: Vec::new() });
        } else if let Some(release) = releases.last_mut()
            && let Some((kind, rest)) = tags.iter().find_map(|(tag, kind)| Some((*kind, line.strip_prefix(tag)?)))
        {
            release.items.push((kind, rest.trim().into()));
        }
    }
    releases
}

/// One version's changes. The running version's marks are filled, older ones outlined.
fn changes(release: &Release, current: bool, cx: &App) -> Div {
    let theme = cx.theme();
    div().flex().flex_col().gap_2().children(release.items.iter().map(|(kind, text)| {
        let sign = match kind {
            ChangeKind::Added => "+",
            ChangeKind::Changed => "~",
            ChangeKind::Removed => "-",
        };
        div()
            .flex()
            .items_start()
            .gap_3()
            .child(
                div()
                    .size(px(18.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme.radius)
                    .border_1()
                    .text_xs()
                    .map(|mark| {
                        if current {
                            mark.border_color(theme.foreground).bg(theme.foreground).text_color(theme.background)
                        } else {
                            mark.border_color(theme.border).text_color(theme.muted_foreground)
                        }
                    })
                    .child(sign),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .when(!current, |text| text.text_color(theme.muted_foreground))
                    .child(text.clone()),
            )
    }))
}

impl Lupo {
    pub(crate) fn changelog_modal(&self, cx: &mut Context<Self>) -> Div {
        let releases = parse(TEXT);
        let theme = cx.theme();
        let header = div()
            .flex()
            .items_center()
            .gap_3()
            .px_5()
            .py_3()
            .border_b_1()
            .border_color(theme.border)
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(t("what's new?")))
            .child(
                div()
                    .px_2()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(tf("version {}", &[&env!("CARGO_PKG_VERSION")])),
            )
            .child(div().flex_1())
            .child(Button::new("close-changelog").ghost().small().icon(Lucide::X).on_click(cx.listener(|this, _, _, cx| {
                this.show_changelog = false;
                cx.notify();
            })));
        let body = div()
            .id("changelog")
            .max_h(px(440.))
            .overflow_y_scroll()
            .px_5()
            .py_4()
            .flex()
            .flex_col()
            .gap_4()
            .children(releases.first().map(|latest| changes(latest, true, cx)))
            .child(
                div()
                    .pt_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t("older versions")),
            )
            .children(releases.iter().skip(1).map(|release| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(release.version.clone()))
                    .child(changes(release, false, cx))
            }));
        let footer = div()
            .flex()
            .justify_end()
            .px_5()
            .py_3()
            .border_t_1()
            .border_color(theme.border)
            .child(Button::new("changelog-done").outline().label(t("close")).on_click(cx.listener(|this, _, _, cx| {
                this.show_changelog = false;
                cx.notify();
            })));
        modal(div().w(px(560.)).flex().flex_col().child(header).child(body).child(footer), |this| this.show_changelog = false, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_file_parses_with_this_version_on_top() {
        let releases = parse(TEXT);
        assert_eq!(releases[0].version, env!("CARGO_PKG_VERSION"));
        assert_eq!(releases.last().unwrap().version, "0.1.0");
        assert!(releases.len() > 1 && releases.iter().all(|r| !r.items.is_empty()));
        // Every line that looks like a change was understood
        let marked = TEXT.lines().filter(|l| l.starts_with('[')).count();
        assert_eq!(releases.iter().map(|r| r.items.len()).sum::<usize>(), marked);
        for (_, text) in releases.iter().flat_map(|r| &r.items) {
            let text = text.to_lowercase();
            assert!(!["yt-dlp", "ffmpeg", "ffprobe", "deno", "gallery-dl"].iter().any(|name| text.contains(name)), "{text}");
        }
    }

    #[test]
    fn reads_each_kind_of_change() {
        let releases = parse("intro\n## 2.0\n\n[+] new\n[\\~] changed\n[~] also changed\n[-] gone\nloose text\n## 1.0\n[+] first");
        use ChangeKind::{Added, Changed, Removed};
        let first: Vec<_> = releases[0].items.iter().map(|(k, t)| (*k, t.as_str())).collect();
        assert_eq!(first, [(Added, "new"), (Changed, "changed"), (Changed, "also changed"), (Removed, "gone")]);
        assert_eq!((releases.len(), releases[1].version.as_str()), (2, "1.0"));
        assert!(parse("[+] before any version").is_empty());
    }
}
