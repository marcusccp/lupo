//! The colour themes. "auto", "light" and "dark" are the toolkit's own; the others are the
//! well-known palettes below, adjusted only where their text was hard to read (see the tests).

use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode, ThemeRegistry};
use gpui_kit::{App, Window};
use serde_json::json;

pub const THEMES: [&str; 11] = [
    "auto",
    "light",
    "dark",
    "catppuccin mocha",
    "nord",
    "gruvbox dark",
    "tokyo night",
    "dracula",
    "catppuccin latte",
    "gruvbox light",
    "solarized light",
];

struct Palette {
    name: &'static str,
    mode: ThemeMode,
    background: &'static str,
    foreground: &'static str,
    /// Menus and popovers
    surface: &'static str,
    /// Hovered rows, secondary buttons, empty thumbnails
    secondary: &'static str,
    hover: &'static str,
    border: &'static str,
    muted: &'static str,
    primary: &'static str,
    primary_hover: &'static str,
    on_primary: &'static str,
    danger: &'static str,
}

use ThemeMode::{Dark, Light};

#[rustfmt::skip]
const PALETTES: [Palette; 8] = [
    Palette { name: "catppuccin mocha", mode: Dark, background: "#1e1e2e", foreground: "#cdd6f4", surface: "#181825", secondary: "#313244", hover: "#45475a", border: "#45475a", muted: "#a6adc8", primary: "#cba6f7", primary_hover: "#b4befe", on_primary: "#11111b", danger: "#f38ba8" },
    Palette { name: "nord", mode: Dark, background: "#2e3440", foreground: "#eceff4", surface: "#3b4252", secondary: "#3b4252", hover: "#434c5e", border: "#4c566a", muted: "#b8c2d6", primary: "#88c0d0", primary_hover: "#8fbcbb", on_primary: "#2e3440", danger: "#e5969d" },
    Palette { name: "gruvbox dark", mode: Dark, background: "#282828", foreground: "#ebdbb2", surface: "#32302f", secondary: "#3c3836", hover: "#504945", border: "#504945", muted: "#bdae93", primary: "#fabd2f", primary_hover: "#d79921", on_primary: "#282828", danger: "#fc6a55" },
    Palette { name: "tokyo night", mode: Dark, background: "#1a1b26", foreground: "#c0caf5", surface: "#16161e", secondary: "#292e42", hover: "#343a52", border: "#3b4261", muted: "#9aa5ce", primary: "#7aa2f7", primary_hover: "#7dcfff", on_primary: "#16161e", danger: "#f7768e" },
    Palette { name: "dracula", mode: Dark, background: "#282a36", foreground: "#f8f8f2", surface: "#21222c", secondary: "#343746", hover: "#44475a", border: "#44475a", muted: "#b4bad6", primary: "#bd93f9", primary_hover: "#caa9fa", on_primary: "#21222c", danger: "#ff7070" },
    Palette { name: "catppuccin latte", mode: Light, background: "#eff1f5", foreground: "#4c4f69", surface: "#e6e9ef", secondary: "#e6e9ef", hover: "#dce0e8", border: "#bcc0cc", muted: "#5c5f77", primary: "#8839ef", primary_hover: "#7728d9", on_primary: "#ffffff", danger: "#c00c33" },
    Palette { name: "gruvbox light", mode: Light, background: "#fbf1c7", foreground: "#3c3836", surface: "#f2e5bc", secondary: "#ebdbb2", hover: "#d5c4a1", border: "#d5c4a1", muted: "#665c54", primary: "#076678", primary_hover: "#055563", on_primary: "#fbf1c7", danger: "#9d0006" },
    Palette { name: "solarized light", mode: Light, background: "#fdf6e3", foreground: "#073642", surface: "#eee8d5", secondary: "#eee8d5", hover: "#e4ddc8", border: "#d9d2bf", muted: "#4f656d", primary: "#1d6a9f", primary_hover: "#175782", on_primary: "#fdf6e3", danger: "#b52724" },
];

impl Palette {
    fn json(&self) -> serde_json::Value {
        let p = self;
        let dark = p.mode.is_dark();
        json!({
            "name": p.name,
            "mode": if dark { "dark" } else { "light" },
            "colors": {
                "background": p.background,
                "foreground": p.foreground,
                "popover.background": p.surface,
                "popover.foreground": p.foreground,
                "border": p.border,
                "input.border": p.border,
                "secondary.background": p.secondary,
                "secondary.foreground": p.foreground,
                "secondary.hover.background": p.hover,
                "secondary.active.background": p.hover,
                "muted.background": p.secondary,
                "muted.foreground": p.muted,
                "accent.background": p.secondary,
                "accent.foreground": p.foreground,
                "primary.background": p.primary,
                "primary.foreground": p.on_primary,
                "primary.hover.background": p.primary_hover,
                "primary.active.background": p.primary_hover,
                "danger.background": p.danger,
                "danger.foreground": p.on_primary,
                "switch.background": p.hover,
                "switch.thumb.background": if dark { p.foreground } else { p.background },
                "progress.bar.background": p.primary,
                "selection.background": p.hover,
                "overlay": if dark { "#00000099" } else { "#00000055" },
                "tab_bar.background": p.background,
                "tab.background": p.background,
                "tab.foreground": p.muted,
                "tab.active.background": p.background,
                "tab.active.foreground": p.foreground,
                "scrollbar.background": p.background,
                "scrollbar.thumb.background": p.hover,
                "ring": p.primary,
            }
        })
    }
}

fn preset(name: &str) -> Option<ThemeConfig> {
    let palette = PALETTES.iter().find(|p| p.name == name)?;
    serde_json::from_value(palette.json()).ok()
}

/// Switches the colours. The caller restores its own fonts and corners afterwards.
pub fn apply(choice: &str, window: &mut Window, cx: &mut App) {
    // Applying a preset replaces the stored light or dark theme, so put the toolkit's back first
    let registry = ThemeRegistry::global(cx);
    let (light, dark) = (registry.default_light_theme().clone(), registry.default_dark_theme().clone());
    let theme = Theme::global_mut(cx);
    (theme.light_theme, theme.dark_theme) = (light, dark);
    match preset(choice) {
        Some(config) => Theme::global_mut(cx).apply_config(&Rc::new(config)),
        None => match choice {
            "light" => Theme::change(Light, Some(window), cx),
            "dark" => Theme::change(Dark, Some(window), cx),
            _ => Theme::sync_system_appearance(Some(window), cx),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_parses_with_its_mode_and_every_colour_is_read() {
        let dark = ["catppuccin mocha", "nord", "gruvbox dark", "tokyo night", "dracula"];
        for name in &THEMES[3..] {
            let config = preset(name).unwrap_or_else(|| panic!("{name} does not parse"));
            assert_eq!(config.name.as_ref(), *name);
            assert_eq!(config.mode.is_dark(), dark.contains(name), "{name}");
            // A misspelt key is ignored in silence, so each one must survive a round trip
            let read = serde_json::to_value(&config.colors).unwrap();
            let written = PALETTES.iter().find(|p| p.name == *name).unwrap().json();
            for (key, value) in written["colors"].as_object().unwrap() {
                assert_eq!(&read[key], value, "{name}: {key}");
            }
        }
        assert!(["auto", "light", "dark"].iter().all(|name| preset(name).is_none()));
        assert_eq!(PALETTES.len(), THEMES.len() - 3);
    }

    /// WCAG 2 contrast ratio of two "#rrggbb" colours.
    fn contrast(a: &str, b: &str) -> f64 {
        let luminance = |hex: &str| {
            let n = u32::from_str_radix(&hex[1..], 16).unwrap();
            let channel = |shift: u32| {
                let c = f64::from((n >> shift) & 255) / 255.;
                if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_is_readable_in_every_preset() {
        let mut low = Vec::new();
        for p in &PALETTES {
            for (what, text, back) in [
                ("text", p.foreground, p.background),
                ("menu text", p.foreground, p.surface),
                ("text on a hovered row", p.foreground, p.secondary),
                ("muted text", p.muted, p.background),
                ("muted text on a hovered row", p.muted, p.secondary),
                ("button text", p.on_primary, p.primary),
                ("hovered button text", p.on_primary, p.primary_hover),
                ("error text", p.danger, p.background),
            ] {
                let ratio = contrast(text, back);
                if ratio < 4.5 {
                    low.push(format!("{}: {what} {ratio:.2}", p.name));
                }
            }
        }
        assert!(low.is_empty(), "{low:#?}");
    }
}
