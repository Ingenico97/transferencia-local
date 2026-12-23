//! Color palettes. Each one is three colors (background, text, accent); the rest is derived here.
//!
//! `android/.../ui/theme/Palette.kt` has the same table and formulas; both are tested against
//! `testdata/paletas.txt`.

use egui::{Color32, Context, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Theme};

pub type Rgb = [u8; 3];

const fn hex(v: u32) -> Rgb {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seed {
    pub bg: Rgb,
    pub ink: Rgb,
    pub accent: Rgb,
}

const fn seed(bg: u32, ink: u32, accent: u32) -> Option<Seed> {
    Some(Seed {
        bg: hex(bg),
        ink: hex(ink),
        accent: hex(accent),
    })
}

pub struct Palette {
    pub id: &'static str,
    pub name: &'static str,
    /// Name of the light variant, where its project gives it another one.
    pub light_name: &'static str,
    pub light: Option<Seed>,
    pub dark: Option<Seed>,
}

#[rustfmt::skip]
pub const PALETTES: [Palette; 11] = [
    Palette { id: "original", name: "Original", light_name: "Original", light: seed(0xf7f9fb, 0x17212b, 0x1a5276), dark: seed(0x12181e, 0xe3e9ee, 0x7fb8dc) },
    Palette { id: "catppuccin", name: "Catppuccin", light_name: "Catppuccin", light: seed(0xeff1f5, 0x4c4f69, 0x8839ef), dark: seed(0x1e1e2e, 0xcdd6f4, 0xcba6f7) },
    Palette { id: "dracula", name: "Dracula", light_name: "Dracula", light: seed(0xfffbeb, 0x1f1f1f, 0x644ac9), dark: seed(0x282a36, 0xf8f8f2, 0xbd93f9) },
    Palette { id: "everforest", name: "Everforest", light_name: "Everforest", light: seed(0xfdf6e3, 0x5c6a72, 0x8da101), dark: seed(0x2d353b, 0xd3c6aa, 0xa7c080) },
    Palette { id: "gruvbox", name: "Gruvbox Material", light_name: "Gruvbox Material", light: seed(0xfbf1c7, 0x654735, 0x45707a), dark: seed(0x282828, 0xd4be98, 0xa9b665) },
    Palette { id: "monokai", name: "Monokai", light_name: "", light: None, dark: seed(0x272822, 0xf8f8f2, 0xa6e22e) },
    Palette { id: "nord", name: "Nord", light_name: "", light: None, dark: seed(0x2e3440, 0xd8dee9, 0x88c0d0) },
    Palette { id: "one", name: "One Dark Pro", light_name: "One Light", light: seed(0xfafafa, 0x383a42, 0x4078f2), dark: seed(0x282c34, 0xabb2bf, 0x61afef) },
    Palette { id: "tokyo", name: "Tokyo Night", light_name: "Tokyo Night", light: seed(0xe1e2e7, 0x3760bf, 0x2e7de9), dark: seed(0x1a1b26, 0xc0caf5, 0x7aa2f7) },
    Palette { id: "solarized", name: "Solarized", light_name: "Solarized", light: seed(0xfdf6e3, 0x586e75, 0x268bd2), dark: seed(0x002b36, 0x93a1a1, 0x268bd2) },
    Palette { id: "vesper", name: "Vesper", light_name: "", light: None, dark: seed(0x101010, 0xffffff, 0xffc799) },
];

/// Every color the interface uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colors {
    pub bg: Color32,
    pub ink: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    /// Bubbles of this device and of the others.
    pub mine: Color32,
    pub other: Color32,
    pub surface: Color32,
    pub line: Color32,
    pub muted: Color32,
    pub link: Color32,
    pub code: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub error: Color32,
}

fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    std::array::from_fn(|i| {
        let (x, y) = (f64::from(a[i]), f64::from(b[i]));
        (x + (y - x) * t).round() as u8
    })
}

fn luminance(c: Rgb) -> f64 {
    let [r, g, b] = c.map(|v| {
        let v = f64::from(v) / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG contrast ratio, from 1 to 21.
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Moves `color` towards black or white until it reads well over all `backgrounds`.
fn readable(color: Rgb, backgrounds: &[Rgb], pole: Rgb, min: f64) -> Rgb {
    (0..=20)
        .map(|step| mix(color, pole, f64::from(step) / 20.0))
        .find(|c| backgrounds.iter().all(|b| contrast(*c, *b) >= min))
        .unwrap_or(pole)
}

pub fn derive_rgb(s: Seed) -> [(&'static str, Rgb); 14] {
    const WHITE: Rgb = [255; 3];
    const DARK: Rgb = [16; 3];
    let pole = if luminance(s.bg) > 0.18 { [0; 3] } else { WHITE };
    let mine = mix(s.bg, s.accent, 0.20);
    let other = mix(s.bg, s.ink, 0.08);
    let surface = mix(s.bg, s.ink, 0.03);
    let code = mix(s.bg, s.ink, 0.14);
    let all = [s.bg, surface, other, mine, code];
    let text = |c| readable(c, &all, pole, 4.5);
    let on_accent = if contrast(WHITE, s.accent) >= contrast(DARK, s.accent) {
        WHITE
    } else {
        DARK
    };
    [
        ("bg", s.bg),
        ("ink", text(s.ink)),
        ("accent", s.accent),
        ("on_accent", on_accent),
        ("mine", mine),
        ("other", other),
        ("surface", surface),
        ("line", mix(s.bg, s.ink, 0.20)),
        ("muted", text(mix(s.ink, s.bg, 0.30))),
        ("link", text(s.accent)),
        ("code", code),
        ("ok", text(hex(0x2eaf50))),
        ("warn", text(hex(0xd08a1e))),
        ("error", text(hex(0xd64545))),
    ]
}

pub fn color(c: Rgb) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

impl Colors {
    pub fn new(s: Seed) -> Self {
        let [bg, ink, accent, on_accent, mine, other, surface, line, muted, link, code, ok, warn, error] =
            derive_rgb(s).map(|(_, c)| color(c));
        Self {
            bg,
            ink,
            accent,
            on_accent,
            mine,
            other,
            surface,
            line,
            muted,
            link,
            code,
            ok,
            warn,
            error,
        }
    }

    /// Colors of the theme in use, stored by [`apply`].
    pub fn get(ctx: &Context) -> Self {
        let id = egui::Id::new(("colors", ctx.theme()));
        ctx.data(|d| d.get_temp(id))
            .unwrap_or_else(|| Self::new(default_seed(ctx.theme())))
    }

    /// Soft background for a notice whose text is `tone`.
    pub fn tint(&self, tone: Color32) -> Color32 {
        let rgb = |c: Color32| [c.r(), c.g(), c.b()];
        color(mix(rgb(self.bg), rgb(tone), 0.10))
    }
}

fn default_seed(theme: Theme) -> Seed {
    let p = &PALETTES[0];
    match theme {
        Theme::Light => p.light,
        Theme::Dark => p.dark,
    }
    .expect("the original palette has both variants")
}

/// Installs the colors that egui uses for `theme`.
pub fn apply(ctx: &Context, theme: Theme, s: Seed) {
    let c = Colors::new(s);
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(("colors", theme)), c));

    let mut v = theme.default_visuals();
    v.override_text_color = None;
    v.panel_fill = c.bg;
    v.window_fill = c.surface;
    v.window_stroke = Stroke::new(1.0_f32, c.line);
    v.extreme_bg_color = c.bg;
    v.faint_bg_color = c.other;
    v.code_bg_color = c.code;
    v.hyperlink_color = c.link;
    v.warn_fg_color = c.warn;
    v.error_fg_color = c.error;
    v.selection.bg_fill = c.accent.gamma_multiply(0.45);
    v.selection.stroke = Stroke::new(1.0_f32, c.ink);
    v.text_cursor.stroke = Stroke::new(2.0_f32, c.link);

    let radius = egui::CornerRadius::same(8);
    let w = &mut v.widgets;
    for (state, fill, border) in [
        (&mut w.noninteractive, c.surface, c.line),
        (&mut w.inactive, c.other, c.line),
        (&mut w.hovered, c.code, c.accent),
        (&mut w.active, c.mine, c.accent),
        (&mut w.open, c.code, c.accent),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0_f32, border);
        state.fg_stroke = Stroke::new(1.0_f32, c.ink);
        state.corner_radius = radius;
        state.expansion = 0.0;
    }
    ctx.set_visuals_of(theme, v);
}

pub const BOLD: &str = "bold";

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD.into()))
}

/// Uses the fonts of Windows itself; egui's own remain as a fallback for missing symbols.
pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let dir = std::env::var_os("SystemRoot")
        .map(|root| std::path::PathBuf::from(root).join("Fonts"))
        .unwrap_or_default();
    let mut load = |name: &str, file: &str| -> bool {
        match std::fs::read(dir.join(file)) {
            Ok(bytes) => {
                fonts
                    .font_data
                    .insert(name.into(), FontData::from_owned(bytes).into());
                true
            }
            Err(_) => false,
        }
    };
    let regular = load("segoe", "segoeui.ttf");
    let strong = load("segoe-bold", "segoeuib.ttf");
    let mono = load("consolas", "consola.ttf");
    let symbols = load("segoe-symbol", "seguisym.ttf");

    let mut stack = |family: FontFamily, first: Option<&str>| {
        let base = if family == FontFamily::Monospace {
            FontFamily::Monospace
        } else {
            FontFamily::Proportional
        };
        let mut names = fonts.families.get(&base).cloned().unwrap_or_default();
        if symbols {
            names.push("segoe-symbol".into());
        }
        if let Some(first) = first {
            names.insert(0, first.into());
        }
        fonts.families.insert(family, names);
    };
    // The bold family goes first: it copies the default list before Segoe is added to it.
    stack(FontFamily::Name(BOLD.into()), strong.then_some("segoe-bold"));
    stack(FontFamily::Proportional, regular.then_some("segoe"));
    stack(FontFamily::Monospace, mono.then_some("consolas"));
    ctx.set_fonts(fonts);

    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, bold(18.0)),
            (TextStyle::Body, FontId::proportional(14.5)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Small, FontId::proportional(12.5)),
            (TextStyle::Monospace, FontId::monospace(13.5)),
        ]
        .into();
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = 30.0;
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.scroll = egui::style::ScrollStyle::solid();
        style.spacing.scroll.bar_width = 8.0;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> String {
        let show = |c: Rgb| format!("{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
        let mut out = String::from(
            "# Colores calculados por theme.rs (Windows); Palette.kt (Android) debe dar los mismos.\n",
        );
        for p in &PALETTES {
            for (slot, name, s) in [("claro", p.light_name, p.light), ("oscuro", p.name, p.dark)] {
                let Some(s) = s else { continue };
                out.push_str(&format!("{}|{slot}|{name}", p.id));
                for (key, c) in derive_rgb(s) {
                    out.push_str(&format!("|{key}={}", show(c)));
                }
                out.push('\n');
            }
        }
        out
    }

    #[test]
    fn matches_shared_table() {
        let expected = include_str!("../../../testdata/paletas.txt").replace("\r\n", "\n");
        assert_eq!(table(), expected, "\n{}", table());
    }

    #[test]
    fn text_is_readable_even_with_bad_custom_colors() {
        let bad = Seed {
            bg: [128; 3],
            ink: [130; 3],
            accent: [127; 3],
        };
        let seeds = PALETTES.iter().flat_map(|p| [p.light, p.dark]).flatten();
        for s in seeds.chain([bad]) {
            let c: std::collections::HashMap<_, _> = derive_rgb(s).into_iter().collect();
            for bg in ["bg", "surface", "other", "mine", "code"] {
                for fg in ["ink", "muted", "link", "ok", "warn", "error"] {
                    let ratio = contrast(c[fg], c[bg]);
                    assert!(ratio >= 4.5, "{fg} sobre {bg}: {ratio:.2} {s:?}");
                }
            }
            assert!(contrast(c["on_accent"], c["accent"]) >= 4.0);
        }
    }
}
