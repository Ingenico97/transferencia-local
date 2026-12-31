//! Side panel with every setting in a single list. The chat stays visible as the preview.

use core_relay::{LinkCode, LinkedDevice, RelayStatus};
use core_storage::now_unix_ms;
use egui::{vec2, Button, Color32, RichText, Sense, Stroke, Theme, ThemePreference, Ui, WidgetInfo, WidgetType};

use crate::bridge::BridgeStatus;
use crate::local_time::local_time;
use crate::pairing_ui::render_qr_color_image;
use crate::relay::RelayView;
use crate::relay_audit::AuditEntry;
use crate::icons::{icon_button, Icon};
use crate::settings::{
    palette_seed, parse_bridge_port, Settings, MIN_BRIDGE_PORT, OWN, ZOOM_MAX, ZOOM_MIN,
};
use crate::theme::{bold, contrast, Colors, Seed, PALETTES};
use zeroize::Zeroizing;

pub enum PanelAction {
    Close,
    Devices,
    Deletions,
    OpenInbox,
    ChooseInbox,
    DefaultInbox,
    Rename,
    WindowsNotifications,
    CopyBridgeToken,
    RotateBridgeToken,
    LinkRelay { address: String, key: Zeroizing<String> },
    UnlinkRelay,
    CopyRelayAddress,
    RevokeAssistant(String),
    /// Show the QR that links an Android with the relay, or put it away.
    LinkAndroid(bool),
    RemoveLinked(String),
}

/// Data shown under "Más".
pub struct PanelInfo {
    pub peers: String,
    pub deletions: String,
    pub inbox: String,
    pub has_tray: bool,
    /// Notifications are off in Windows itself.
    pub notifications_blocked: bool,
    pub device: String,
    pub sync_port: u16,
    pub bridge: BridgeStatus,
    pub relay: RelayView,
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

/// Text field that only changes the port when the person finishes typing a valid one.
fn port_field(ui: &mut Ui, port: &mut u16) {
    let id = ui.id().with("bridge_port");
    let mut text = ui
        .data(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| port.to_string());
    let label = ui.label("Puerto");
    let field = egui::TextEdit::singleline(&mut text)
        .id(id.with("field"))
        .char_limit(5)
        .desired_width(64.0);
    let r = ui.add(field).labelled_by(label.id);
    if r.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, text.clone()));
        if parse_bridge_port(&text).is_none() {
            let c = Colors::get(ui.ctx());
            let note = format!("De {MIN_BRIDGE_PORT} a {}", u16::MAX);
            ui.label(RichText::new(note).size(12.5).color(c.warn));
        }
    } else {
        if let Some(new) = parse_bridge_port(&text).filter(|_| r.lost_focus()) {
            *port = new;
        }
        ui.data_mut(|d| d.remove::<String>(id));
    }
}

fn bridge(ui: &mut Ui, settings: &mut Settings, status: &BridgeStatus) -> Option<PanelAction> {
    let c = Colors::get(ui.ctx());
    let mut action = None;
    section(ui, "Puente local");
    ui.checkbox(&mut settings.bridge_enabled, "Permitir que otros programas usen el chat");
    ui.label(
        RichText::new(
            "Solo desde este PC. Un programa que tenga el token puede leer todo el chat y enviar \
             mensajes y archivos.",
        )
        .size(12.5)
        .color(c.muted),
    );
    ui.horizontal(|ui| port_field(ui, &mut settings.bridge_port));
    let (text, color) = match status {
        BridgeStatus::Off => ("Apagado".to_owned(), c.muted),
        BridgeStatus::Starting => ("Encendiendo…".to_owned(), c.muted),
        BridgeStatus::On(port) => (format!("Activo en http://127.0.0.1:{port}"), c.ink),
        BridgeStatus::Failed(reason) => (reason.clone(), c.error),
    };
    ui.label(RichText::new(text).size(12.5).color(color));
    // Always there, so that the list does not jump when the bridge is turned on or off.
    ui.add_enabled_ui(matches!(status, BridgeStatus::On(_)), |ui| {
        ui.horizontal(|ui| {
            if ui.button("Copiar token").clicked() {
                action = Some(PanelAction::CopyBridgeToken);
            }
            if ui
                .button("Cambiar token")
                .on_hover_text("El actual deja de servir de inmediato.")
                .clicked()
            {
                action = Some(PanelAction::RotateBridgeToken);
            }
        });
    });
    action
}

fn note(ui: &mut Ui, text: impl Into<String>, color: Color32) {
    ui.label(RichText::new(text).size(12.5).color(color));
}

fn when(at_ms: u64) -> String {
    let t = local_time(at_ms);
    format!("{:02}-{:02} {:02}:{:02}", t.day, t.month, t.hour, t.minute)
}

fn call_in_words(entry: &AuditEntry) -> String {
    let what = match entry.tool.as_str() {
        "listar_equipos" => "vio los equipos",
        "enviar_mensaje" => "envió un mensaje",
        "enviar_archivo" => "envió un archivo",
        "sacar_pantallazo" if entry.preview => "sacó un pantallazo y lo vio",
        "sacar_pantallazo" => "sacó un pantallazo",
        _ => "pidió algo desconocido",
    };
    let mut out = format!("{} · {} {what}", when(entry.at_ms), entry.assistant);
    if let Some(file) = entry.file.as_deref().filter(|_| entry.tool == "enviar_archivo") {
        out.push_str(&format!(": {file}"));
    }
    if let Some(error) = &entry.error {
        out.push_str(&format!(" (no se hizo: {error})"));
    }
    out
}

/// Address and key of the relay, only while this PC is not linked.
fn link_form(ui: &mut Ui, address: Option<&str>) -> Option<PanelAction> {
    let id = ui.id().with("relay_link");
    let (mut url, mut key) = ui
        .data(|d| d.get_temp::<(String, Zeroizing<String>)>(id))
        .unwrap_or_else(|| (address.unwrap_or_default().to_owned(), Zeroizing::default()));
    let label = ui.label("Dirección del relevo");
    ui.add(
        egui::TextEdit::singleline(&mut url)
            .hint_text("https://….workers.dev")
            .desired_width(f32::INFINITY),
    )
    .labelled_by(label.id);
    let label = ui.label("Clave única");
    ui.add(
        egui::TextEdit::singleline(&mut *key)
            .password(true)
            .desired_width(f32::INFINITY),
    )
    .labelled_by(label.id);
    let ready = !url.trim().is_empty() && !key.trim().is_empty();
    let clicked = ui.add_enabled(ready, Button::new("Vincular este PC")).clicked();
    let action = clicked.then(|| PanelAction::LinkRelay {
        address: url.clone(),
        key: std::mem::take(&mut key),
    });
    ui.data_mut(|d| d.insert_temp(id, (url, key)));
    action
}

fn device_detail(device: &LinkedDevice, is_this: bool) -> String {
    match (is_this, device.online) {
        (true, _) => "Este PC".into(),
        (_, true) => "Conectado".into(),
        _ => format!("Visto {}", when(device.last_seen_ms)),
    }
}

/// The ones that get what the assistants send, also away from home.
fn linked_devices(ui: &mut Ui, relay: &RelayView) -> Option<PanelAction> {
    let mut action = None;
    for device in &relay.link.devices {
        let is_this = relay.link.device_id.as_ref() == Some(&device.id);
        ui.push_id(&device.id, |ui| {
            if row(ui, &device.name, &device_detail(device, is_this), (!is_this).then_some("Quitar")) {
                action = Some(PanelAction::RemoveLinked(device.id.clone()));
            }
        });
    }
    match relay.link.code.as_ref().filter(|code| code.expires_at_ms > now_unix_ms()) {
        Some(code) => {
            link_code(ui, code);
            if ui.button("Ocultar el código").clicked() {
                action = Some(PanelAction::LinkAndroid(false));
            }
        }
        None => {
            if ui
                .button("Vincular un Android")
                .on_hover_text("Para que reciba lo que envían los asistentes también fuera de casa o con este PC apagado.")
                .clicked()
            {
                action = Some(PanelAction::LinkAndroid(true));
            }
        }
    }
    action
}

fn link_code(ui: &mut Ui, code: &LinkCode) {
    let c = Colors::get(ui.ctx());
    let id = ui.id().with("relay_code");
    let drawn = ui.data(|d| d.get_temp::<(String, egui::TextureHandle)>(id));
    let texture = match drawn.filter(|(uri, _)| *uri == code.uri) {
        Some((_, texture)) => texture,
        None => match render_qr_color_image(&code.uri, 4) {
            Ok(image) => {
                let texture = ui.ctx().load_texture("relay_code", image, egui::TextureOptions::NEAREST);
                ui.data_mut(|d| d.insert_temp(id, (code.uri.clone(), texture.clone())));
                texture
            }
            Err(e) => return note(ui, e, c.error),
        },
    };
    ui.image((texture.id(), vec2(250.0, 250.0)));
    let left = code.expires_at_ms.saturating_sub(now_unix_ms()).div_ceil(1_000);
    note(ui, "En el Android: Ajustes, Acceso remoto, Escanear el código del PC.", c.ink);
    note(ui, format!("Sirve para un solo equipo. Vence en {}:{:02}.", left / 60, left % 60), c.muted);
    ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
}

fn remote(ui: &mut Ui, settings: &mut Settings, relay: &RelayView) -> Option<PanelAction> {
    let c = Colors::get(ui.ctx());
    let mut action = None;
    section(ui, "Acceso remoto");
    ui.checkbox(&mut settings.remote_enabled, "Permitir mis asistentes de internet");
    note(
        ui,
        "Los que vincules podrán ver tus equipos, enviar mensajes y archivos al chat y sacar \
         pantallazos de este PC, sin preguntarte. No pueden leer el chat, salvo lo que se vea en \
         un pantallazo. Todo pasa por tu cuenta de Cloudflare, que técnicamente podría verlo al \
         llegar. Lo que espera a un equipo apagado se guarda cifrado, hasta 7 días.",
        c.muted,
    );
    ui.add_enabled_ui(settings.remote_enabled, |ui| {
        ui.checkbox(&mut settings.remote_preview, "Mostrarles los pantallazos que pidan")
            .on_hover_text("Si lo apagas, el pantallazo llega a tus equipos, pero el asistente no lo ve.");
    });
    let (text, color) = match &relay.link.status {
        RelayStatus::Off => ("Apagado".to_owned(), c.muted),
        RelayStatus::NotLinked => ("Falta vincular este PC con tu relevo.".to_owned(), c.ink),
        RelayStatus::Connecting => ("Conectando…".to_owned(), c.muted),
        RelayStatus::On => ("Conectado".to_owned(), c.ink),
        RelayStatus::Retrying(reason) => (format!("{reason} Reintentando…"), c.warn),
        RelayStatus::Stopped(reason) => (reason.clone(), c.error),
    };
    note(ui, text, color);
    if let Some(problem) = &relay.link.problem {
        note(ui, format!("Hay algo que llegó y no se pudo guardar. {problem}"), c.error);
    }

    if matches!(relay.link.status, RelayStatus::NotLinked | RelayStatus::Stopped(_)) {
        action = link_form(ui, relay.link.address.as_deref()).or(action);
    } else if let Some(address) = relay.link.address.as_deref().filter(|_| settings.remote_enabled) {
        note(ui, address, c.muted);
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Copiar dirección")
                .on_hover_text("La que se pega en el asistente al agregar el conector.")
                .clicked()
            {
                action = Some(PanelAction::CopyRelayAddress);
            }
            if ui
                .button("Desvincular este PC")
                .on_hover_text("Para volver a usarlo necesitarás la clave única.")
                .clicked()
            {
                action = Some(PanelAction::UnlinkRelay);
            }
        });
    }

    if relay.link.status == RelayStatus::On {
        ui.add_space(4.0);
        action = linked_devices(ui, relay).or(action);
        ui.add_space(4.0);
        if relay.link.assistants.is_empty() {
            note(ui, "Aún no hay asistentes vinculados.", c.muted);
        }
        for assistant in &relay.link.assistants {
            let used = assistant
                .last_used_at_ms
                .map_or_else(|| "sin usar".to_owned(), |at| format!("último uso {}", when(at)));
            ui.push_id(&assistant.id, |ui| {
                let detail = format!("{} · {used}", assistant.client);
                if row(ui, &assistant.label, &detail, Some("Revocar")) {
                    action = Some(PanelAction::RevokeAssistant(assistant.id.clone()));
                }
            });
        }
    }
    if !relay.recent.is_empty() {
        egui::CollapsingHeader::new("Registro de llamadas")
            .id_salt("relay_log")
            .show(ui, |ui| {
                for entry in &relay.recent {
                    note(ui, call_in_words(entry), if entry.ok { c.ink } else { c.warn });
                }
            });
    }
    action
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
            if row(ui, "Borrados pendientes", &info.deletions, Some("Ver")) {
                action = Some(PanelAction::Deletions);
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

            if let Some(asked) = bridge(ui, settings, &info.bridge) {
                action = Some(asked);
            }
            if let Some(asked) = remote(ui, settings, &info.relay) {
                action = Some(asked);
            }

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

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers};

    fn frame(ctx: &egui::Context, port: &mut u16, events: Vec<Event>) {
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| port_field(ui, port));
        });
    }

    fn key(key: Key) -> Vec<Event> {
        let event = |pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        vec![event(true), event(false)]
    }

    #[test]
    fn port_changes_only_when_a_valid_one_is_finished() {
        let ctx = egui::Context::default();
        let mut port = 41_721;
        let mut edit = |typed: &str| {
            frame(&ctx, &mut port, vec![]);
            frame(&ctx, &mut port, key(Key::Tab));
            frame(&ctx, &mut port, key(Key::End));
            for _ in 0..5 {
                frame(&ctx, &mut port, key(Key::Backspace));
            }
            let before = port;
            for c in typed.chars() {
                frame(&ctx, &mut port, vec![Event::Text(c.into())]);
                assert_eq!(port, before, "not while typing");
            }
            frame(&ctx, &mut port, key(Key::Enter));
            frame(&ctx, &mut port, vec![]);
            port
        };
        assert_eq!(edit("41735"), 41_735);
        assert_eq!(edit("80"), 41_735, "too low");
        assert_eq!(edit("99999"), 41_735, "too high");
        assert_eq!(edit(""), 41_735);
        assert_eq!(edit("50000"), 50_000);
    }
}
