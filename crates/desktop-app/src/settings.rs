//! Appearance preferences of this PC, in a small `clave=valor` file next to the database.
//! Anything missing or unreadable falls back to its default.

use std::fs;
use std::path::{Path, PathBuf};

use egui::{Context, Theme, ThemePreference};
use tracing::warn;

use crate::theme::{self, Rgb, Seed, PALETTES};

pub const SETTINGS_FILE: &str = "apariencia.txt";
pub const ZOOM_MIN: u32 = 80;
pub const ZOOM_MAX: u32 = 200;
/// Id of the palette with the person's own colors.
pub const OWN: &str = "propia";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub palette: String,
    pub own: Option<Seed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub mode: ThemePreference,
    pub light: Slot,
    pub dark: Slot,
    /// Reading size in percent.
    pub zoom: u32,
}

impl Default for Settings {
    fn default() -> Self {
        let slot = Slot {
            palette: PALETTES[0].id.into(),
            own: None,
        };
        Self {
            mode: ThemePreference::System,
            light: slot.clone(),
            dark: slot,
            zoom: 100,
        }
    }
}

pub fn palette_seed(id: &str, theme: Theme) -> Option<Seed> {
    let p = PALETTES.iter().find(|p| p.id == id)?;
    match theme {
        Theme::Light => p.light,
        Theme::Dark => p.dark,
    }
}

impl Settings {
    pub fn slot(&self, theme: Theme) -> &Slot {
        match theme {
            Theme::Light => &self.light,
            Theme::Dark => &self.dark,
        }
    }

    pub fn slot_mut(&mut self, theme: Theme) -> &mut Slot {
        match theme {
            Theme::Light => &mut self.light,
            Theme::Dark => &mut self.dark,
        }
    }

    pub fn seed(&self, theme: Theme) -> Seed {
        let slot = self.slot(theme);
        if slot.palette == OWN {
            if let Some(own) = slot.own {
                return own;
            }
        }
        palette_seed(&slot.palette, theme)
            .or_else(|| palette_seed(PALETTES[0].id, theme))
            .expect("the original palette has both variants")
    }

    pub fn set_zoom(&mut self, percent: i64) {
        self.zoom = percent.clamp(i64::from(ZOOM_MIN), i64::from(ZOOM_MAX)) as u32;
    }

    pub fn scale(&self) -> f32 {
        self.zoom as f32 / 100.0
    }

    pub fn apply(&self, ctx: &Context) {
        ctx.set_theme(self.mode);
        for t in [Theme::Light, Theme::Dark] {
            theme::apply(ctx, t, self.seed(t));
        }
    }

    pub fn parse(text: &str) -> Self {
        let mut out = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "tema" => {
                    out.mode = match value {
                        "claro" => ThemePreference::Light,
                        "oscuro" => ThemePreference::Dark,
                        _ => ThemePreference::System,
                    }
                }
                "paleta_dia" => out.light.palette = value.into(),
                "paleta_noche" => out.dark.palette = value.into(),
                "colores_dia" => out.light.own = parse_seed(value),
                "colores_noche" => out.dark.own = parse_seed(value),
                "tamano" => {
                    if let Ok(v) = value.parse::<i64>() {
                        out.set_zoom(v);
                    }
                }
                _ => {}
            }
        }
        for t in [Theme::Light, Theme::Dark] {
            let slot = out.slot_mut(t);
            let valid = if slot.palette == OWN {
                slot.own.is_some()
            } else {
                palette_seed(&slot.palette, t).is_some()
            };
            if !valid {
                slot.palette = PALETTES[0].id.into();
            }
        }
        out
    }

    pub fn to_text(&self) -> String {
        let mode = match self.mode {
            ThemePreference::Light => "claro",
            ThemePreference::Dark => "oscuro",
            ThemePreference::System => "sistema",
        };
        let mut out = format!(
            "tema={mode}\npaleta_dia={}\npaleta_noche={}\ntamano={}\n",
            self.light.palette, self.dark.palette, self.zoom
        );
        for (key, own) in [
            ("colores_dia", self.light.own),
            ("colores_noche", self.dark.own),
        ] {
            if let Some(s) = own {
                out.push_str(&format!(
                    "{key}={} {} {}\n",
                    to_hex(s.bg),
                    to_hex(s.ink),
                    to_hex(s.accent)
                ));
            }
        }
        out
    }
}

fn to_hex(c: Rgb) -> String {
    format!("{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn parse_hex(s: &str) -> Option<Rgb> {
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

fn parse_seed(value: &str) -> Option<Seed> {
    let mut parts = value.split_whitespace().map(parse_hex);
    let (bg, ink, accent) = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(Seed { bg, ink, accent })
}

/// Settings plus the file they live in.
pub struct SettingsStore {
    path: PathBuf,
    pub current: Settings,
    saved: Settings,
}

impl SettingsStore {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(SETTINGS_FILE);
        let current = fs::read_to_string(&path)
            .map(|t| Settings::parse(&t))
            .unwrap_or_default();
        Self {
            path,
            saved: current.clone(),
            current,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.current != self.saved
    }

    pub fn save_if_changed(&mut self) {
        if !self.is_dirty() {
            return;
        }
        // Marked as saved even on failure, so a read-only disk is not retried every frame.
        self.saved = self.current.clone();
        let temp = self.path.with_extension("tmp");
        let result = fs::write(&temp, self.current.to_text())
            .and_then(|()| fs::rename(&temp, &self.path));
        if let Err(e) = result {
            warn!("could not save appearance settings: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_through_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut store = SettingsStore::load(dir.path());
        assert_eq!(store.current, Settings::default());
        store.current.mode = ThemePreference::Dark;
        store.current.light.palette = "solarized".into();
        store.current.dark.palette = OWN.into();
        store.current.dark.own = Some(Seed {
            bg: [1, 2, 3],
            ink: [250, 251, 252],
            accent: [0, 128, 255],
        });
        store.current.set_zoom(135);
        store.save_if_changed();
        assert!(!store.is_dirty());
        assert_eq!(SettingsStore::load(dir.path()).current, store.current);
    }

    #[test]
    fn damaged_or_unknown_values_fall_back() {
        let s = Settings::parse(
            "tema=rosa\npaleta_dia=vesper\npaleta_noche=propia\ntamano=9999\ncolores_noche=xx\nbasura\n",
        );
        assert_eq!(s.mode, ThemePreference::System);
        assert_eq!(s.light.palette, "original", "Vesper has no light variant");
        assert_eq!(s.dark.palette, "original", "own colors were unreadable");
        assert_eq!(s.zoom, ZOOM_MAX);
        assert_eq!(Settings::parse("colores_dia=ñandu1 a b").light.own, None);
    }
}
