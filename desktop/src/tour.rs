//! The first-run product tour: five coach marks pointing at the real controls.

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
};
use gpui_kit::{
    Context, Div, FontWeight, InteractiveElement as _, MouseButton, ParentElement as _, Styled as _,
    black, div, prelude::FluentBuilder as _, px,
};

use crate::{Lupo, Page};
use crate::i18n::t;

pub const STEPS: usize = 5;

struct Step {
    title: &'static str,
    body: &'static str,
    /// The card and its pointer are placed from the right edge instead of the left
    right: bool,
    x: f32,
    y: f32,
}

#[rustfmt::skip]
const TOUR: [Step; STEPS] = [
    Step { title: "paste a link", body: "copy a video, audio, image, gallery, playlist or file link, then press paste link (cmd+v or ctrl+v).", right: false, x: 16., y: 56. },
    Step { title: "smart mode", body: "on: paste link downloads right away with the toolbar choices. off: you pick quality, format or pictures first.", right: false, x: 156., y: 56. },
    Step { title: "pickers and folder", body: "switch between video, audio and image, choose the quality and format, and set where files are saved.", right: false, x: 256., y: 56. },
    Step { title: "your downloads", body: "filter by all, video, audio, images or playlists, search and sort. pause, resume or open each file from its row.", right: false, x: 32., y: 108. },
    Step { title: "settings", body: "themes, duplicate skipping, sign-in cookies and the connectors folder live here. the version at the bottom shows what's new.", right: true, x: 24., y: 56. },
];

#[derive(Clone, Copy)]
pub enum Move {
    Next,
    Back,
    Skip,
}

/// The step after a button press; `None` ends the tour.
pub fn advance(step: usize, action: Move) -> Option<usize> {
    match action {
        Move::Next => Some(step + 1).filter(|next| *next < STEPS),
        Move::Back => Some(step.saturating_sub(1)),
        Move::Skip => None,
    }
}

/// Where a step's control is in the title bar and tabs: its centre from the card's edge, and the
/// box to ring when its size doesn't depend on the language. Spacing follows `rem` (the font
/// size); the buttons' widths are fixed pixels (see `toolbar` and `title_bar`).
fn target(step: usize, rem: f32) -> (f32, Option<(f32, f32, f32, f32)>) {
    let paste = 0.75 * rem;
    let switch = paste + 140. + 0.75 * rem;
    // Settings is the first of four 32 px buttons at the right edge
    let settings = 0.5 * rem + 3. * (32. + 0.25 * rem);
    match step {
        0 => (paste + 70., Some((paste, 11., 140., 26.))),
        1 => (switch + 18., Some((switch - 3., 12., 42., 24.))),
        2 => (switch + 130., None),
        3 => (48., None),
        _ => (settings + 16., Some((settings, 10., 32., 28.))),
    }
}

impl Lupo {
    pub(crate) fn end_tour(&mut self) {
        (self.tour_step, self.toured) = (None, true);
        self.save();
    }

    /// A tour key; passed on when the tour isn't what's on screen.
    pub(crate) fn tour_key(&mut self, action: Move, cx: &mut Context<Self>) {
        if self.tour_step.is_none() || self.page != Page::Downloads || self.pending.is_some() || self.show_changelog {
            return cx.propagate();
        }
        self.move_tour(action);
        cx.notify();
    }

    fn move_tour(&mut self, action: Move) {
        match self.tour_step.and_then(|step| advance(step, action)) {
            Some(step) => self.tour_step = Some(step),
            None => self.end_tour(),
        }
    }

    pub(crate) fn tour_overlay(&self, cx: &mut Context<Self>) -> Option<Div> {
        let ix = self.tour_step?.min(STEPS - 1);
        let step = &TOUR[ix];
        let theme = cx.theme();
        let (centre, ring) = target(ix, f32::from(theme.font_size));
        let button = |id: &'static str, label: &str, action: Move| {
            Button::new(id).small().label(label.to_string()).on_click(cx.listener(move |this, _, _, cx| {
                this.move_tour(action);
                cx.notify();
            }))
        };
        // Everything under the title bar, so the window can still be moved and closed
        let backdrop = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .top(px(48.))
            .bg(black().opacity(0.45))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.end_tour();
                    cx.notify();
                }),
            );
        let from_edge = |el: Div, x: f32| if step.right { el.right(px(x)) } else { el.left(px(x)) };
        let pointer = from_edge(div().absolute().top(px(step.y - 11.)).w(px(12.)), centre - 6.)
            .text_xs()
            .line_height(px(12.))
            .text_center()
            .text_color(theme.foreground)
            .child("▲");
        let card = from_edge(div().absolute().top(px(step.y)), step.x)
            .w(px(360.))
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.foreground)
            .bg(theme.background)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("{} / {STEPS}", ix + 1))
                    .child(button("tour-skip", t("skip"), Move::Skip).ghost()),
            )
            .child(div().font_weight(FontWeight::SEMIBOLD).child(t(step.title)))
            .child(div().text_sm().text_color(theme.muted_foreground).child(t(step.body)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pt_2()
                    .children((0..STEPS).map(|dot| {
                        let fill = if dot == ix { theme.foreground } else { theme.muted_foreground.opacity(0.4) };
                        div().size(px(6.)).rounded_full().bg(fill)
                    }))
                    .child(div().flex_1())
                    .when(ix > 0, |row| row.child(button("tour-back", t("back"), Move::Back).ghost()))
                    .child(button("tour-next", if ix + 1 == STEPS { t("done") } else { t("next") }, Move::Next).primary()),
            );
        Some(
            div()
                .absolute()
                .inset_0()
                .child(backdrop)
                .children(ring.map(|(x, y, w, h)| {
                    from_edge(div().absolute().top(px(y)).w(px(w)).h(px(h)), x)
                        .rounded(theme.radius)
                        .border_2()
                        .border_color(theme.foreground)
                }))
                .child(pointer)
                .child(card),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_and_back_stay_in_range_and_the_last_step_ends() {
        let mut step = Some(0);
        let mut seen = 0;
        while let Some(ix) = step {
            assert!(ix < STEPS);
            seen += 1;
            step = advance(ix, Move::Next);
        }
        assert_eq!(seen, STEPS);
        assert_eq!(advance(0, Move::Back), Some(0));
        assert_eq!(advance(3, Move::Back), Some(2));
        assert!((0..STEPS).all(|ix| advance(ix, Move::Skip).is_none()));
    }

    #[test]
    fn every_step_is_translated_and_points_inside_its_card() {
        for (ix, step) in TOUR.iter().enumerate() {
            assert!(crate::i18n::has(step.title), "{}", step.title);
            assert!(crate::i18n::has(step.body), "{}", step.body);
            let (centre, _) = target(ix, 13.);
            assert!(centre > step.x && centre < step.x + 360., "step {ix}: pointer at {centre}");
        }
    }
}
