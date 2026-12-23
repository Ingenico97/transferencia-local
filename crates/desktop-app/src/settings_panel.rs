//! Side panel with every setting in a single list. The chat stays visible as the preview.

use egui::{vec2, Button, Color32, RichText, Sense, Stroke, Theme, ThemePreference, Ui, WidgetInfo, WidgetType};

use crate::icons::{icon_button, Icon};
use crate::settings::{palette_seed, Settings, OWN, ZOOM_MAX, ZOOM_MIN};
use crate::theme::{bold, contrast, Colors, Seed, PALETTES};

pub enum PanelAction {
    Close,
    Devices,
    OpenInbox,
    ChooseInbox,
    DefaultInbox,
    Rename,
    WindowsNotifications,
}

/// Data shown under "Más".
pub struct PanelInfo {
    pub peers: String,
    pub inbox: String,
    pub has_tray: bool,
    /// Notifications are off in Windows itself.
    pub notifications_blocked: bool,
    pub device: String,
    pub sync_port: u16,
}

fn section(ui: &mut Ui, title: &str) {
    let c = Colors::get(ui.ctx());
    ui.add_space(12.0);
    ui.label(RichText::new(title).font(bold(13.5)).color(c.muted));
    ui.add_space(2.0);
}

/// Full-width group of buttons where one is always on.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let c = Colors::get(ui.ctx());
    let mut changed = false;
    ui.columns(options.len(), |cols| {
        for (ui, (option, label)) in cols.iter_mut().zip(options) {
            let on = *value == *option;
            let text = RichText::new(*label).color(if on { c.on_accent } else { c.ink });
            let button = Button::new(text)
                .fill(if on { c.accent } else { c.other })
                .min_size(vec2(ui.available_width(), 34.0));
            let r = ui.vertical_centered(|ui| ui.add(button)).inner;
            r.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, on, *label));
            if r.clicked() && !on {
                *value = *option;
                changed = true;
            }
        }
    });
    changed
}

fn swatch(ui: &mut Ui, name: &str, seed: Seed, on: bool, width: f32) -> bool {
    let current = Colors::get(ui.ctx());
    let c = Colors::new(seed);
    let (rect, response) = ui.allocate_exact_size(vec2(width, 62.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, true, on, name));
    let stroke = if on || response.has_focus() {
        Stroke::new(3.0_f32, current.link)
    } else {
        Stroke::new(1.0_f32, if response.hovered() { current.ink } else { current.line })
    };
    let p = ui.painter();
    p.rect(rect, 10.0, c.bg, stroke, egui::StrokeKind::Inside);
    let galley = p.layout(name.into(), bold(12.5), c.ink, width - 16.0);
    p.galley(rect.min + vec2(9.0, 7.0), galley, c.ink);
    let y = rect.bottom() - 15.0;
    let bar = |x: f32, w: f32, fill: Color32| {
        let r = egui::Rect::from_min_size(egui::pos2(rect.left() + x, y), vec2(w, 7.0));
        p.rect_filled(r, 3.5, fill);
    };
    let inner = width - 22.0;
    bar(9.0, inner * 0.33, c.accent);
    bar(9.0 + inner * 0.33 + 4.0, inner * 0.67, c.mine);
    response.clicked()
}

fn palettes(ui: &mut Ui, settings: &mut Settings, theme: Theme) {
    const GAP: f32 = 7.0;
    let mut items: Vec<(&str, &str, Seed)> = PALETTES
        .iter()
        .filter_map(|p| {
            let name = if theme == Theme::Light { p.light_name } else { p.name };
            Some((p.id, name, palette_seed(p.id, theme)?))
        })
        .collect();
    if let Some(own) = settings.slot(theme).own {
        items.push((OWN, "Mis colores", own));
    }
    let width = ((ui.available_width() - 2.0 * GAP) / 3.0).floor();
    let selected = settings.slot(theme).palette.clone();
    for row in items.chunks(3) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for (id, name, seed) in row {
                if swatch(ui, name, *seed, selected == *id, width) {
                    settings.slot_mut(theme).palette = (*id).into();
                }
            }
        });
    }
}

fn own_colors(ui: &mut Ui, settings: &mut Settings, theme: Theme) {
    let c = Colors::get(ui.ctx());
    let mut seed = settings.seed(theme);
    let before = seed;
    ui.columns(3, |cols| {
        for (ui, (label, value)) in cols.iter_mut().zip([
            ("Fondo", &mut seed.bg),
            ("Texto", &mut seed.ink),
            ("Acento", &mut seed.accent),
        ]) {
            let name = ui.label(RichText::new(label).size(13.0));
            ui.spacing_mut().interact_size = vec2(ui.available_width(), 30.0);
            ui.color_edit_button_srgb(value).labelled_by(name.id);
        }
    });
    if seed != before {
        let slot = settings.slot_mut(theme);
        slot.own = Some(seed);
        slot.palette = OWN.into();
    }
    ui.add_space(4.0);
    let note = if contrast(seed.bg, seed.ink) < 4.5 {
        "Ese texto cuesta leerlo sobre ese fondo, así que la app lo refuerza."
    } else {
        "El texto se lee bien sobre este fondo."
    };
    ui.label(RichText::new(note).size(12.5).color(c.muted));
    if settings.slot(theme).palette == OWN && ui.button("Descartar mis colores").clicked() {
        let slot = settings.slot_mut(theme);
        slot.own = None;
        slot.palette = PALETTES[0].id.into();
    }
}

fn row(ui: &mut Ui, title: &str, detail: &str, button: Option<&str>) -> bool {
    let c = Colors::get(ui.ctx());
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(label) = button {
                clicked = ui.button(label).clicked();
            }
            ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(title);
                ui.label(RichText::new(detail).size(12.5).color(c.muted));
            });
        });
    });
    ui.separator();
    clicked
}

pub fn show(ui: &mut Ui, settings: &mut Settings, info: &PanelInfo) -> Option<PanelAction> {
    let mut action = None;
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.heading("Ajustes");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if icon_button(ui, Icon::Close, "Cerrar ajustes").clicked() {
                action = Some(PanelAction::Close);
            }
        });
    });

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            section(ui, "General");
            if row(ui, "Equipos", &info.peers, Some("Ver")) {
                action = Some(PanelAction::Devices);
            }
            if row(ui, "Este PC", &info.device, Some("Cambiar nombre")) {
                action = Some(PanelAction::Rename);
            }

            ui.label("Carpeta de archivos recibidos");
            ui.label(RichText::new(&info.inbox).size(12.5).color(Colors::get(ui.ctx()).muted));
            ui.horizontal(|ui| {
                if ui.button("Abrir").clicked() {
                    action = Some(PanelAction::OpenInbox);
                }
                if ui.button("Cambiar…").clicked() {
                    action = Some(PanelAction::ChooseInbox);
                }
                if settings.inbox.is_some() && ui.button("Usar la original").clicked() {
                    action = Some(PanelAction::DefaultInbox);
                }
            });
            ui.separator();

            if info.has_tray {
                ui.checkbox(&mut settings.close_to_tray, "Al cerrar, seguir junto al reloj")
                    .on_hover_text("Así sigues recibiendo. Para cerrar de verdad: clic derecho en el ícono y «Salir».");
            }
            ui.checkbox(&mut settings.notifications, "Avisar cuando llegue algo")
                .on_hover_text("Solo si no estás mirando la ventana.");
            if settings.notifications && info.notifications_blocked {
                let warn = Colors::get(ui.ctx()).warn;
                ui.label(
                    RichText::new("Windows tiene apagadas las notificaciones, así que no verás los avisos.")
                        .size(12.5)
                        .color(warn),
                );
                if ui.button("Abrir ajustes de Windows").clicked() {
                    action = Some(PanelAction::WindowsNotifications);
                }
            }
            ui.separator();

            section(ui, "Tamaño de lectura");
            ui.horizontal(|ui| {
                if ui.button("A−").on_hover_text("Achicar (Ctrl −)").clicked() {
                    settings.set_zoom(i64::from(settings.zoom) - 10);
                }
                let mut zoom = settings.zoom;
                ui.spacing_mut().slider_width = (ui.available_width() - 128.0).max(60.0);
                let slider = egui::Slider::new(&mut zoom, ZOOM_MIN..=ZOOM_MAX)
                    .step_by(5.0)
                    .show_value(false);
                if ui.add(slider).changed() {
                    settings.zoom = zoom;
                }
                if ui.button("A+").on_hover_text("Agrandar (Ctrl +)").clicked() {
                    settings.set_zoom(i64::from(settings.zoom) + 10);
                }
                if ui
                    .button(format!("{} %", settings.zoom))
                    .on_hover_text("Volver a 100 % (Ctrl 0)")
                    .clicked()
                {
                    settings.zoom = 100;
                }
            });

            section(ui, "Tema");
            segmented(
                ui,
                &mut settings.mode,
                &[
                    (ThemePreference::System, "Sistema"),
                    (ThemePreference::Light, "Claro"),
                    (ThemePreference::Dark, "Oscuro"),
                ],
            );

            let theme = match settings.mode {
                ThemePreference::Light => Theme::Light,
                ThemePreference::Dark => Theme::Dark,
                ThemePreference::System => ui.ctx().theme(),
            };
            if settings.mode == ThemePreference::System {
                section(ui, "Paleta de día");
                ui.push_id("dia", |ui| palettes(ui, settings, Theme::Light));
                section(ui, "Paleta de noche");
                ui.push_id("noche", |ui| palettes(ui, settings, Theme::Dark));
            } else {
                section(ui, "Paleta");
                palettes(ui, settings, theme);
            }

            section(
                ui,
                match (settings.mode, theme) {
                    (ThemePreference::System, Theme::Light) => "Ajustar colores de día",
                    (ThemePreference::System, Theme::Dark) => "Ajustar colores de noche",
                    _ => "Ajustar colores",
                },
            );
            own_colors(ui, settings, theme);

            section(ui, "Más");
            let about = format!(
                "Versión {} · UDP {}",
                env!("CARGO_PKG_VERSION"),
                info.sync_port
            );
            row(ui, "Acerca de", &about, None);
        });
    action
}
