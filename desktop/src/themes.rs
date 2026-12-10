//! The colour themes. "auto", "light" and "dark" are the toolkit's own; the others are the
//! palettes below: well-known editor themes and Lupo's own, adjusted only where their text was
//! hard to read (see the tests).

use std::{
    collections::HashMap,
    hash::{BuildHasherDefault, Hasher},
    rc::Rc,
    sync::LazyLock,
};

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode, ThemeRegistry};
use gpui_kit::{App, Window};
use serde_json::json;

pub const LIGHT_START: usize = 3;
pub const DARK_START: usize = 10;

pub const THEMES: [&str; 31] = [
    // System
    "auto",
    "light",
    "dark",
    // Light
    "matinee paper",
    "catppuccin latte",
    "frosted glass",
    "elysian fields",
    "kyoto",
    "solarized light",
    "gruvbox light",
    // Dark: neutrals and OLED
    "noir reel",
    "silver screen",
    "carbon matte",
    "cool kid",
    "octo midnight",
    // Dark: blues and teals
    "tokyo night",
    "obsidian pro",
    "nord",
    "abyssal tide",
    "cobalt vault",
    "solarized dusk",
    "unikoi",
    // Dark: purples and neons
    "catppuccin mocha",
    "dracula",
    "afterhours neon",
    "novo cine",
    // Dark: warm and retro
    "seven",
    "monokai embers",
    "gruvbox dark",
    "freeman",
    "ayu mirage",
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
const PALETTES: [Palette; 28] = [
    // Light
    Palette { name: "matinee paper", mode: Light, background: "#f7f9fc", foreground: "#111827", surface: "#eaeff7", secondary: "#e1e8f3", hover: "#d2ddec", border: "#b8c7dc", muted: "#475569", primary: "#1652cc", primary_hover: "#1142a8", on_primary: "#ffffff", danger: "#c41e3a" },
    Palette { name: "catppuccin latte", mode: Light, background: "#eff1f5", foreground: "#4c4f69", surface: "#e6e9ef", secondary: "#e6e9ef", hover: "#dce0e8", border: "#bcc0cc", muted: "#5c5f77", primary: "#8839ef", primary_hover: "#7728d9", on_primary: "#ffffff", danger: "#c00c33" },
    Palette { name: "frosted glass", mode: Light, background: "#d8f0ff", foreground: "#0c1e36", surface: "#c6e7fc", secondary: "#b8def7", hover: "#a4d2f0", border: "#82bce0", muted: "#2c4c6e", primary: "#4b35d6", primary_hover: "#3b26bd", on_primary: "#ffffff", danger: "#b51d45" },
    Palette { name: "elysian fields", mode: Light, background: "#eef5e6", foreground: "#182b1e", surface: "#e2ecd5", secondary: "#d8e6c8", hover: "#cadcb7", border: "#afc999", muted: "#3f5946", primary: "#1f6e43", primary_hover: "#175935", on_primary: "#f5faf0", danger: "#b02a1d" },
    Palette { name: "kyoto", mode: Light, background: "#fdf0f3", foreground: "#2d161c", surface: "#f7e2e7", secondary: "#f2d6dd", hover: "#e8c3cc", border: "#d9a8b4", muted: "#683c48", primary: "#b81d38", primary_hover: "#96162d", on_primary: "#fff7f8", danger: "#9e1c1c" },
    Palette { name: "solarized light", mode: Light, background: "#fdf6e3", foreground: "#073642", surface: "#eee8d5", secondary: "#eee8d5", hover: "#e4ddc8", border: "#d9d2bf", muted: "#4f656d", primary: "#1d6a9f", primary_hover: "#175782", on_primary: "#fdf6e3", danger: "#b52724" },
    Palette { name: "gruvbox light", mode: Light, background: "#fbf1c7", foreground: "#3c3836", surface: "#f2e5bc", secondary: "#ebdbb2", hover: "#d5c4a1", border: "#d5c4a1", muted: "#595049", primary: "#076678", primary_hover: "#055563", on_primary: "#fbf1c7", danger: "#9d0006" },
    // Dark: neutrals and OLED
    Palette { name: "noir reel", mode: Dark, background: "#000000", foreground: "#f2f4f7", surface: "#0d0d10", secondary: "#18181d", hover: "#24242b", border: "#33333d", muted: "#a1a6b3", primary: "#db1a24", primary_hover: "#b8121b", on_primary: "#ffffff", danger: "#ff6e75" },
    Palette { name: "silver screen", mode: Dark, background: "#121212", foreground: "#f2f2f2", surface: "#1a1a1a", secondary: "#242424", hover: "#323232", border: "#424242", muted: "#adadad", primary: "#f0f0f0", primary_hover: "#ffffff", on_primary: "#121212", danger: "#ff6b6b" },
    Palette { name: "carbon matte", mode: Dark, background: "#151515", foreground: "#f2f5f7", surface: "#1c1c1c", secondary: "#262626", hover: "#333333", border: "#424242", muted: "#a6aeb3", primary: "#26c6da", primary_hover: "#59d6e6", on_primary: "#041d21", danger: "#ff6680" },
    Palette { name: "cool kid", mode: Dark, background: "#101218", foreground: "#f6f8ff", surface: "#171a22", secondary: "#212531", hover: "#2c3242", border: "#394054", muted: "#a5adc4", primary: "#d8ff36", primary_hover: "#e4ff6b", on_primary: "#101218", danger: "#ff5c9a" },
    Palette { name: "octo midnight", mode: Dark, background: "#0d1117", foreground: "#e6edf3", surface: "#161b22", secondary: "#1c232d", hover: "#262f3c", border: "#333d4b", muted: "#929da8", primary: "#3fd96f", primary_hover: "#6be390", on_primary: "#051c0d", danger: "#ff7b72" },
    // Dark: blues and teals
    Palette { name: "tokyo night", mode: Dark, background: "#1a1b26", foreground: "#c0caf5", surface: "#16161e", secondary: "#292e42", hover: "#343a52", border: "#3b4261", muted: "#9aa5ce", primary: "#7aa2f7", primary_hover: "#7dcfff", on_primary: "#16161e", danger: "#f7768e" },
    Palette { name: "obsidian pro", mode: Dark, background: "#232730", foreground: "#e4e9f2", surface: "#1c2028", secondary: "#303644", hover: "#3d4455", border: "#4b5469", muted: "#a7b2c5", primary: "#38b6ff", primary_hover: "#66c7ff", on_primary: "#051824", danger: "#ff7582" },
    Palette { name: "nord", mode: Dark, background: "#2e3440", foreground: "#eceff4", surface: "#3b4252", secondary: "#3b4252", hover: "#434c5e", border: "#4c566a", muted: "#b8c2d6", primary: "#88c0d0", primary_hover: "#8fbcbb", on_primary: "#2e3440", danger: "#e69aa1" },
    Palette { name: "abyssal tide", mode: Dark, background: "#061b38", foreground: "#e8f4ff", surface: "#04142b", secondary: "#0d2b54", hover: "#153c70", border: "#22508c", muted: "#9ec0e6", primary: "#2ce6d0", primary_hover: "#63efe0", on_primary: "#031c19", danger: "#ff7a8a" },
    Palette { name: "cobalt vault", mode: Dark, background: "#143452", foreground: "#ffffff", surface: "#102940", secondary: "#1d476e", hover: "#275885", border: "#356ca1", muted: "#b3d0ea", primary: "#ffc600", primary_hover: "#ffd647", on_primary: "#122436", danger: "#ff93a6" },
    Palette { name: "solarized dusk", mode: Dark, background: "#002b36", foreground: "#fdf6e3", surface: "#00212b", secondary: "#073642", hover: "#0e4654", border: "#1c5a6b", muted: "#a9bdbf", primary: "#f25ca2", primary_hover: "#ff82bd", on_primary: "#210412", danger: "#ff7369" },
    Palette { name: "unikoi", mode: Dark, background: "#082029", foreground: "#f4f1ea", surface: "#06171e", secondary: "#113340", hover: "#1a4555", border: "#27586b", muted: "#9ec0cc", primary: "#ff6e3a", primary_hover: "#ff8c63", on_primary: "#210a02", danger: "#ff7597" },
    // Dark: purples and neons
    Palette { name: "catppuccin mocha", mode: Dark, background: "#1e1e2e", foreground: "#cdd6f4", surface: "#181825", secondary: "#313244", hover: "#45475a", border: "#45475a", muted: "#b0b7ce", primary: "#cba6f7", primary_hover: "#b4befe", on_primary: "#11111b", danger: "#f38ba8" },
    Palette { name: "dracula", mode: Dark, background: "#282a36", foreground: "#f8f8f2", surface: "#21222c", secondary: "#343746", hover: "#44475a", border: "#44475a", muted: "#b4bad6", primary: "#bd93f9", primary_hover: "#caa9fa", on_primary: "#21222c", danger: "#ff7676" },
    Palette { name: "afterhours neon", mode: Dark, background: "#18092e", foreground: "#f5eeff", surface: "#110622", secondary: "#271147", hover: "#361861", border: "#4a2580", muted: "#baa5e3", primary: "#ff47d1", primary_hover: "#ff78de", on_primary: "#1c0419", danger: "#ff6b81" },
    Palette { name: "novo cine", mode: Dark, background: "#280f1c", foreground: "#fcebf0", surface: "#1f0b15", secondary: "#3a1729", hover: "#4c2036", border: "#612b46", muted: "#cfa4b4", primary: "#ff7597", primary_hover: "#ff96b0", on_primary: "#240812", danger: "#ff927a" },
    // Dark: warm and retro
    Palette { name: "seven", mode: Dark, background: "#0f1f16", foreground: "#e5eee2", surface: "#0b1710", secondary: "#1a3023", hover: "#254231", border: "#345642", muted: "#9db8a6", primary: "#d4aa37", primary_hover: "#e4c059", on_primary: "#171204", danger: "#ff7866" },
    Palette { name: "monokai embers", mode: Dark, background: "#272822", foreground: "#f8f8f2", surface: "#1e1f1b", secondary: "#383a30", hover: "#46483b", border: "#545646", muted: "#bfbdb0", primary: "#a6e22e", primary_hover: "#bcf054", on_primary: "#181a12", danger: "#ff74a2" },
    Palette { name: "gruvbox dark", mode: Dark, background: "#282828", foreground: "#ebdbb2", surface: "#32302f", secondary: "#3c3836", hover: "#504945", border: "#504945", muted: "#c6b9a1", primary: "#fabd2f", primary_hover: "#d79921", on_primary: "#282828", danger: "#fc7d6b" },
    Palette { name: "freeman", mode: Dark, background: "#231712", foreground: "#f5e6d3", surface: "#1b110d", secondary: "#32211a", hover: "#422c23", border: "#563a2e", muted: "#c4aa93", primary: "#ff8c1a", primary_hover: "#ffa447", on_primary: "#1c0e04", danger: "#ff6e66" },
    Palette { name: "ayu mirage", mode: Dark, background: "#1b2232", foreground: "#ebe6dc", surface: "#151a27", secondary: "#263046", hover: "#323e59", border: "#404f70", muted: "#a4aec4", primary: "#ff8f6b", primary_hover: "#ffad91", on_primary: "#240a03", danger: "#ff7373" },
];

fn hex_u32(hex: &str) -> u32 {
    u32::from_str_radix(&hex[1..], 16).expect("valid #rrggbb theme colour")
}

struct FnvHasher(u64);

impl Default for FnvHasher {
    fn default() -> Self {
        Self(0xcbf29ce484222325)
    }
}

impl Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
    }
}

type SwatchMap = HashMap<&'static str, (u32, u32, u32), BuildHasherDefault<FnvHasher>>;

/// (background, primary accent, border) preview colours for the Settings theme menu.
pub fn swatch(name: &str) -> (u32, u32, u32) {
    static SWATCHES: LazyLock<SwatchMap> = LazyLock::new(|| {
            let mut map = HashMap::with_capacity_and_hasher(
                PALETTES.len() + 2,
                BuildHasherDefault::default(),
            );
            for p in &PALETTES {
                map.insert(p.name, (hex_u32(p.background), hex_u32(p.primary), hex_u32(p.border)));
            }
            map.insert("light", (0xffffff, 0x18181b, 0xd4d4d8));
            map.insert("dark", (0x09090b, 0xfafafa, 0x3f3f46));
            map
        });
    SWATCHES.get(name).copied().unwrap_or((0xfafafa, 0x18181b, 0x8e8e93))
}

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
    // Share the toolkit's string-based theme deserializer.
    serde_json::from_str(&palette.json().to_string()).ok()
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
        let dark = [
            "catppuccin mocha", "nord", "gruvbox dark", "tokyo night", "dracula",
            "cool kid",
            "freeman",
            "silver screen",
            "noir reel",
            "novo cine",
            "afterhours neon",
            "seven",
            "unikoi",
            "abyssal tide",
            "monokai embers",
            "solarized dusk",
            "obsidian pro",
            "octo midnight",
            "carbon matte",
            "cobalt vault",
            "ayu mirage",
        ];
        assert_eq!(dark.len(), 21);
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
                ("muted text on hover", p.muted, p.hover),
                ("button text", p.on_primary, p.primary),
                ("hovered button text", p.on_primary, p.primary_hover),
                ("error text", p.danger, p.background),
                ("error text on a hovered row", p.danger, p.secondary),
            ] {
                let ratio = contrast(text, back);
                if ratio < 4.5 {
                    low.push(format!("{}: {what} {ratio:.2}", p.name));
                }
            }
        }
        assert!(low.is_empty(), "{low:#?}");
    }

    fn rgb_distance(a: &str, b: &str) -> f64 {
        let channels = |hex: &str| {
            let n = hex_u32(hex);
            [f64::from((n >> 16) & 255), f64::from((n >> 8) & 255), f64::from(n & 255)]
        };
        let (ca, cb) = (channels(a), channels(b));
        ((ca[0] - cb[0]).powi(2) + (ca[1] - cb[1]).powi(2) + (ca[2] - cb[2]).powi(2)).sqrt()
    }

    #[test]
    fn presets_are_visually_distinct() {
        let mut close = Vec::new();
        let original = [
            "catppuccin mocha",
            "nord",
            "gruvbox dark",
            "tokyo night",
            "dracula",
            "catppuccin latte",
            "gruvbox light",
            "solarized light",
        ];
        for (i, a) in PALETTES.iter().enumerate() {
            if original.contains(&a.name) {
                continue;
            }
            for (j, b) in PALETTES.iter().enumerate() {
                if i == j || a.mode.is_dark() != b.mode.is_dark() {
                    continue;
                }
                let score = rgb_distance(a.background, b.background) + rgb_distance(a.primary, b.primary);
                if score < 70. {
                    close.push(format!("{} vs {}: {score:.1}", a.name, b.name));
                }
            }
        }
        assert!(close.is_empty(), "{close:#?}");
    }
}
