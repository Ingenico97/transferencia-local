//! Side panel with the settings: a short list, and one page for each part. The chat stays visible as
//! the preview.

use core_relay::{LinkCode, LinkedDevice, RelayStatus};
use core_storage::now_unix_ms;
use core_sync::{LocalInfo, PeerInfo};
use egui::{
    pos2, vec2, Button, Color32, FontId, Rect, Response, RichText, Sense, Stroke, TextStyle, Theme, ThemePreference, Ui,
    WidgetInfo, WidgetType,
};

use crate::bridge::BridgeStatus;
use crate::local_time::local_time;
use crate::pairing_ui::{self, render_qr_color_image, PairingUiAction, PairingUiState};
use crate::relay::RelayView;
use crate::relay_audit::AuditEntry;
use crate::icons::{icon_button, paint_icon, Icon};
use crate::settings::{
    palette_seed, parse_bridge_port, Settings, MIN_BRIDGE_PORT, OWN, ZOOM_MAX, ZOOM_MIN,
};
use crate::theme::{bold, contrast, Colors, Seed, PALETTES};
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    Home,
    Devices,
    AddDevice,
    Receive,
    Appearance,
    Assistants,
    Programs,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Page::Home => "Ajustes",
            Page::Devices => "Equipos",
            Page::AddDevice => "Agregar un equipo",
            Page::Receive => "Recibir y avisos",
            Page::Appearance => "Apariencia",
            Page::Assistants => "Asistentes",
            Page::Programs => "Otros programas",
        }
    }

    /// Where "back" goes; `None` on the first page.
    pub fn parent(self) -> Option<Page> {
        match self {
            Page::Home => None,
            Page::AddDevice => Some(Page::Devices),
            _ => Some(Page::Home),
        }
    }
}

pub enum PanelAction {
    Close,
    Open(Page),
    Pairing(PairingUiAction),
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

/// What the pages show.
pub struct PanelInfo<'a> {
    pub peers: &'a [PeerInfo],
    pub local: &'a LocalInfo,
    pub deletions: String,
    pub inbox: String,
    pub has_tray: bool,
    /// Notifications are off in Windows itself.
    pub notifications_blocked: bool,
    pub bridge: BridgeStatus,
    pub relay: RelayView,
}

/// Space at each side of a page, where the background of an [`Entry`] reaches.
const MARGIN: f32 = 8.0;

fn section(ui: &mut Ui, title: &str) {
    let c = Colors::get(ui.ctx());
    ui.add_space(16.0);
    ui.label(RichText::new(title).font(bold(13.5)).color(c.link));
    ui.add_space(2.0);
}

/// What an [`Entry`] shows at its right end.
#[derive(Clone, Copy, PartialEq)]
enum Tail {
    Next,
    Fold(bool),
    Switch(bool),
}

/// Full-width row that is a button in all its area.
struct Entry<'a> {
    icon: Option<Icon>,
    dot: Option<Color32>,
    title: &'a str,
    detail: &'a str,
    detail_color: Color32,
    tail: Tail,
}

impl Entry<'_> {
    fn show(self, ui: &mut Ui) -> Response {
        let c = Colors::get(ui.ctx());
        let enabled = ui.is_enabled();
        let left = if self.icon.is_some() { 48.0 } else { 0.0 };
        let right = if matches!(self.tail, Tail::Switch(_)) { 54.0 } else { 26.0 };
        let dot = if self.dot.is_some() { 16.0 } else { 0.0 };
        let width = (ui.available_width() - left - right).max(40.0);
        let font = TextStyle::Body.resolve(ui.style());
        let p = ui.painter();
        let title = p.layout(self.title.to_owned(), font, c.ink, width - dot);
        let detail = (!self.detail.is_empty())
            .then(|| p.layout(self.detail.to_owned(), FontId::proportional(12.5), self.detail_color, width));
        let text_height = title.size().y + detail.as_ref().map_or(0.0, |d| d.size().y + 2.0);
        let min = if self.icon.is_some() { 58.0 } else { 44.0 };
        let size = vec2(ui.available_width(), (text_height + 14.0).max(min));
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        response.widget_info(|| match self.tail {
            Tail::Switch(on) => WidgetInfo::selected(WidgetType::Checkbox, enabled, on, self.title),
            _ => WidgetInfo::labeled(WidgetType::Button, enabled, format!("{}. {}", self.title, self.detail)),
        });

        let p = ui.painter();
        let area = rect.expand2(vec2(MARGIN, 0.0));
        if enabled && response.hovered() {
            p.rect_filled(area, 10.0, c.other);
        }
        if response.has_focus() {
            p.rect_stroke(area, 10.0, Stroke::new(2.0_f32, c.link), egui::StrokeKind::Inside);
        }
        if let Some(icon) = self.icon {
            let tile = Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(36.0, 36.0));
            p.rect_filled(tile, 10.0, c.mine);
            paint_icon(ui, tile, icon, c.ink);
        }
        let mut at = pos2(rect.left() + left, rect.center().y - text_height / 2.0);
        let line = title.size().y;
        if let Some(color) = self.dot {
            p.circle_filled(pos2(at.x + 4.5, at.y + line / 2.0 + 0.5), 4.0, color);
        }
        p.galley(at + vec2(dot, 0.0), title, c.ink);
        if let Some(detail) = detail {
            at.y += line + 2.0;
            p.galley(at, detail, self.detail_color);
        }
        let mark = |points: [(f32, f32); 3]| {
            let center = pos2(rect.right() - 9.0, rect.center().y);
            let points = points.map(|(x, y)| center + vec2(x, y));
            p.add(egui::Shape::line(points.to_vec(), Stroke::new(1.7_f32, c.muted)));
        };
        match self.tail {
            Tail::Next => mark([(-2.5, -5.0), (2.5, 0.0), (-2.5, 5.0)]),
            Tail::Fold(false) => mark([(-5.0, -2.5), (0.0, 2.5), (5.0, -2.5)]),
            Tail::Fold(true) => mark([(-5.0, 2.5), (0.0, -2.5), (5.0, 2.5)]),
            Tail::Switch(on) => {
                let track = Rect::from_center_size(pos2(rect.right() - 21.0, rect.center().y), vec2(42.0, 24.0));
                let (fill, border, knob, x) = if on {
                    (c.accent, c.accent, c.on_accent, track.right() - 12.0)
                } else {
                    (c.other, c.muted, c.muted, track.left() + 12.0)
                };
                let border = Stroke::new(1.5_f32, border);
                p.rect(track, 12.0, fill, border, egui::StrokeKind::Inside);
                p.circle_filled(pos2(x, track.center().y), 7.0, knob);
            }
        }
        response
    }
}

fn switch(ui: &mut Ui, value: &mut bool, title: &str, detail: &str) {
    let entry = Entry {
        icon: None,
        dot: None,
        title,
        detail,
        detail_color: Colors::get(ui.ctx()).muted,
        tail: Tail::Switch(*value),
    };
    if entry.show(ui).clicked() {
        *value = !*value;
    }
}

/// Row that opens in place what is seldom needed.
pub fn fold(ui: &mut Ui, id: impl std::hash::Hash, dot: Option<Color32>, title: &str, detail: &str, body: impl FnOnce(&mut Ui)) {
    let id = ui.id().with(("fold", id));
    let open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let entry = Entry {
        icon: None,
        dot,
        title,
        detail,
        detail_color: Colors::get(ui.ctx()).muted,
        tail: Tail::Fold(open),
    };
    if entry.show(ui).clicked() {
        ui.data_mut(|d| d.insert_temp(id, !open));
    }
    if open {
        ui.push_id(id, body);
        ui.add_space(6.0);
    }
}

pub fn main_button(ui: &mut Ui, label: &str) -> bool {
    let c = Colors::get(ui.ctx());
    let button = Button::new(RichText::new(label).color(c.on_accent))
        .fill(c.accent)
        .min_size(vec2(ui.available_width(), 38.0));
    ui.add_space(4.0);
    ui.vertical_centered(|ui| ui.add(button)).inner.clicked()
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
    ui.add_space(4.0);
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

fn programs(ui: &mut Ui, settings: &mut Settings, status: &BridgeStatus) -> Option<PanelAction> {
    let c = Colors::get(ui.ctx());
    let mut action = None;
    switch(
        ui,
        &mut settings.bridge_enabled,
        "Permitir que otros programas usen el chat",
        "Solo desde este PC. Un programa que tenga la clave de acceso (token) puede leer todo el chat y \
         enviar mensajes y archivos.",
    );
    ui.horizontal(|ui| port_field(ui, &mut settings.bridge_port));
    let (text, color) = match status {
        BridgeStatus::Off => ("Apagado".to_owned(), c.muted),
        BridgeStatus::Starting => ("Encendiendo…".to_owned(), c.muted),
        BridgeStatus::On(port) => (format!("Activo en http://127.0.0.1:{port}"), c.ink),
        BridgeStatus::Failed(reason) => (reason.clone(), c.error),
    };
    ui.label(RichText::new(text).size(12.5).color(color));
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
            note(
                ui,
                "Reciben lo que envían los asistentes también fuera de casa o con este PC apagado.",
                Colors::get(ui.ctx()).muted,
            );
            if main_button(ui, "Vincular un Android") {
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
    note(ui, "En el Android: Ajustes, Asistentes, Escanear el código del PC.", c.ink);
    note(ui, format!("Sirve para un solo equipo. Vence en {}:{:02}.", left / 60, left % 60), c.muted);
    ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
}

/// State of the relay in a few words, for the list of settings.
fn relay_summary(relay: &core_relay::RelayView, c: &Colors) -> (String, Color32) {
    if relay.problem.is_some() {
        return ("Algo llegó y no se pudo guardar".into(), c.error);
    }
    match &relay.status {
        RelayStatus::Off => ("Apagado".into(), c.muted),
        RelayStatus::NotLinked => ("Falta vincular este PC".into(), c.warn),
        RelayStatus::Connecting => ("Conectando…".into(), c.muted),
        RelayStatus::On if relay.assistants.is_empty() => ("Conectado, sin asistentes".into(), c.muted),
        RelayStatus::On => {
            let names: Vec<_> = relay.assistants.iter().map(|a| a.label.as_str()).collect();
            (format!("Conectado: {}", names.join(", ")), c.muted)
        }
        RelayStatus::Retrying(_) => ("Sin conexión, reintentando…".into(), c.warn),
        RelayStatus::Stopped(_) => ("Detenido. Entra para ver por qué".into(), c.error),
    }
}

fn assistants(ui: &mut Ui, settings: &mut Settings, relay: &RelayView) -> Option<PanelAction> {
    let c = Colors::get(ui.ctx());
    let mut action = None;
    let link = &relay.link;
    switch(
        ui,
        &mut settings.remote_enabled,
        "Permitir mis asistentes de internet",
        "Pueden ver tus equipos, enviar mensajes y archivos al chat y sacar pantallazos de este PC, sin \
         preguntarte. No pueden leer el chat, salvo lo que se vea en un pantallazo.",
    );
    fold(ui, "privacy", None, "Por dónde pasa la información", "", |ui| {
        note(
            ui,
            "Todo pasa por tu cuenta de Cloudflare, que técnicamente podría verlo al llegar. Lo que \
             espera a un equipo apagado se guarda cifrado, hasta 7 días.",
            c.muted,
        );
    });

    let (text, color) = match &link.status {
        RelayStatus::Off | RelayStatus::On => (String::new(), c.ink),
        RelayStatus::NotLinked => ("Falta vincular este PC con tu relevo.".to_owned(), c.ink),
        RelayStatus::Connecting => ("Conectando…".to_owned(), c.muted),
        RelayStatus::Retrying(reason) => (format!("{reason} Reintentando…"), c.warn),
        RelayStatus::Stopped(reason) => (reason.clone(), c.error),
    };
    if !text.is_empty() {
        note(ui, text, color);
    }
    if let Some(problem) = &link.problem {
        note(ui, format!("Hay algo que llegó y no se pudo guardar. {problem}"), c.error);
    }
    if matches!(link.status, RelayStatus::NotLinked | RelayStatus::Stopped(_)) {
        action = link_form(ui, link.address.as_deref()).or(action);
    }

    if link.status == RelayStatus::On {
        section(ui, "Asistentes vinculados");
        if link.assistants.is_empty() {
            note(ui, "Aún no hay ninguno.", c.muted);
        }
        for assistant in &link.assistants {
            let used = assistant
                .last_used_at_ms
                .map_or_else(|| "sin usar".to_owned(), |at| format!("último uso {}", when(at)));
            let detail = format!("{} · {used}", assistant.client);
            fold(ui, &assistant.id, None, &assistant.label, &detail, |ui| {
                if ui.button(RichText::new("Revocar").color(c.error)).clicked() {
                    action = Some(PanelAction::RevokeAssistant(assistant.id.clone()));
                }
                note(ui, "Deja de poder usar el chat de inmediato.", c.muted);
            });
        }
    }
    ui.add_enabled_ui(settings.remote_enabled, |ui| {
        switch(
            ui,
            &mut settings.remote_preview,
            "Mostrarles los pantallazos que pidan",
            "Si lo apagas, el pantallazo llega a tus equipos, pero el asistente no lo ve.",
        );
    });

    if link.status == RelayStatus::On {
        section(ui, "Reciben fuera de casa");
        action = linked_devices(ui, relay).or(action);
    }

    let connection = link
        .address
        .as_deref()
        .filter(|_| settings.remote_enabled && !matches!(link.status, RelayStatus::NotLinked | RelayStatus::Stopped(_)));
    if connection.is_some() || !relay.recent.is_empty() {
        section(ui, "Detalles");
    }
    if let Some(address) = connection {
        fold(ui, "connection", None, "Conexión de este PC", address, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button("Copiar dirección")
                    .on_hover_text("La que se pega en el asistente al agregar el conector.")
                    .clicked()
                {
                    action = Some(PanelAction::CopyRelayAddress);
                }
                if ui
                    .button(RichText::new("Desvincular este PC").color(c.error))
                    .on_hover_text("Para volver a usarlo necesitarás la clave única.")
                    .clicked()
                {
                    action = Some(PanelAction::UnlinkRelay);
                }
            });
        });
    }
    if !relay.recent.is_empty() {
        fold(ui, "log", None, "Registro de llamadas", "Lo que pidió cada asistente", |ui| {
            for entry in &relay.recent {
                note(ui, call_in_words(entry), if entry.ok { c.ink } else { c.warn });
            }
        });
    }
    action
}

fn home(ui: &mut Ui, settings: &Settings, info: &PanelInfo) -> Option<PanelAction> {
    let c = Colors::get(ui.ctx());
    let mut action = None;
    let mut open = |ui: &mut Ui, icon, page, title: &str, (detail, detail_color): (String, Color32)| {
        let entry = Entry {
            icon: Some(icon),
            dot: None,
            title,
            detail: &detail,
            detail_color,
            tail: Tail::Next,
        };
        if entry.show(ui).clicked() {
            action = Some(PanelAction::Open(page));
        }
    };

    let online = info.peers.iter().filter(|p| p.online).count();
    let devices = match info.peers.len() {
        0 => "Ninguno emparejado".into(),
        n => format!("{online} de {n} en línea"),
    };
    open(ui, Icon::Devices, Page::Devices, "Equipos", (devices, c.muted));

    let receive = if settings.notifications && info.notifications_blocked {
        ("Windows tiene apagados los avisos".into(), c.warn)
    } else if settings.notifications {
        ("Con avisos".into(), c.muted)
    } else {
        ("Sin avisos".into(), c.muted)
    };
    open(ui, Icon::Bell, Page::Receive, "Recibir y avisos", receive);

    let theme = match settings.mode {
        ThemePreference::System => "Según el sistema",
        ThemePreference::Light => "Claro",
        ThemePreference::Dark => "Oscuro",
    };
    let look = format!("{theme} · letra al {} %", settings.zoom);
    open(ui, Icon::Look, Page::Appearance, "Apariencia", (look, c.muted));
    open(ui, Icon::Assistant, Page::Assistants, "Asistentes", relay_summary(&info.relay.link, &c));

    let bridge = match &info.bridge {
        BridgeStatus::Off => ("Apagado".into(), c.muted),
        BridgeStatus::Starting => ("Encendiendo…".into(), c.muted),
        BridgeStatus::On(_) => ("Activo".into(), c.muted),
        BridgeStatus::Failed(_) => ("No se pudo encender".into(), c.error),
    };
    open(ui, Icon::Plug, Page::Programs, "Otros programas de este PC", bridge);

    ui.add_space(12.0);
    note(ui, format!("Transferencia Local, versión {}", env!("CARGO_PKG_VERSION")), c.muted);
    action
}

fn devices(ui: &mut Ui, info: &PanelInfo, pairing: &mut PairingUiState) -> Option<PanelAction> {
    let c = Colors::get(ui.ctx());
    let mut action = None;
    section(ui, "Este equipo");
    if row(ui, &info.local.display_name, "Así lo ven tus otros equipos", Some("Cambiar nombre")) {
        action = Some(PanelAction::Rename);
    }
    section(ui, "Tus otros equipos");
    if let Some(asked) = pairing_ui::peers_list(ui, pairing, info.peers) {
        action = Some(PanelAction::Pairing(asked));
    }
    if main_button(ui, "Agregar un equipo") {
        action = Some(PanelAction::Open(Page::AddDevice));
    }
    section(ui, "Mensajes borrados");
    if row(ui, "Borrados pendientes", &info.deletions, Some("Ver")) {
        action = Some(PanelAction::Deletions);
    }
    section(ui, "Detalles");
    fold(ui, "network", None, "Red de este equipo", "", |ui| {
        let addresses = if info.local.local_ips.is_empty() {
            "Sin red local".to_owned()
        } else {
            format!("Dirección {}", info.local.local_ips.join(", "))
        };
        note(ui, format!("{addresses} · puerto UDP {}", info.local.sync_port), c.muted);
    });
    action
}

fn receive(ui: &mut Ui, settings: &mut Settings, info: &PanelInfo) -> Option<PanelAction> {
    let c = Colors::get(ui.ctx());
    let mut action = None;
    section(ui, "Avisos");
    switch(
        ui,
        &mut settings.notifications,
        "Avisar cuando llegue algo",
        "Solo si no estás mirando la ventana",
    );
    if settings.notifications && info.notifications_blocked {
        note(
            ui,
            "Windows tiene apagadas las notificaciones, así que no verás los avisos.",
            c.warn,
        );
        if ui.button("Abrir ajustes de Windows").clicked() {
            action = Some(PanelAction::WindowsNotifications);
        }
    }
    if info.has_tray {
        section(ui, "Al cerrar la ventana");
        switch(
            ui,
            &mut settings.close_to_tray,
            "Seguir recibiendo junto al reloj",
            "Para cerrar de verdad: clic derecho en el ícono y «Salir»",
        );
    }
    section(ui, "Archivos recibidos");
    ui.label("Carpeta");
    note(ui, &info.inbox, c.muted);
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
    action
}

fn appearance(ui: &mut Ui, settings: &mut Settings) {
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

    section(ui, "Paleta");
    let theme = match settings.mode {
        ThemePreference::Light => Theme::Light,
        ThemePreference::Dark => Theme::Dark,
        // One at a time; the first is the one in use now.
        ThemePreference::System => {
            let id = ui.id().with("half");
            let mut half = ui.data(|d| d.get_temp(id)).unwrap_or_else(|| ui.ctx().theme());
            if segmented(ui, &mut half, &[(Theme::Light, "De día"), (Theme::Dark, "De noche")]) {
                ui.data_mut(|d| d.insert_temp(id, half));
            }
            ui.add_space(4.0);
            half
        }
    };
    ui.push_id(theme, |ui| palettes(ui, settings, theme));
    ui.add_space(4.0);
    fold(ui, "own", None, "Crear mis colores", "Elegir fondo, texto y acento", |ui| {
        own_colors(ui, settings, theme);
    });
}

pub fn show(
    ui: &mut Ui,
    page: Page,
    settings: &mut Settings,
    info: &PanelInfo,
    pairing: &mut PairingUiState,
) -> Option<PanelAction> {
    let mut action = None;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.set_min_height(36.0);
        if let Some(parent) = page.parent() {
            if icon_button(ui, Icon::Back, "Volver (Esc)").clicked() {
                action = Some(PanelAction::Open(parent));
            }
        } else {
            ui.add_space(MARGIN);
        }
        ui.heading(page.title());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if icon_button(ui, Icon::Close, "Cerrar ajustes").clicked() {
                action = Some(PanelAction::Close);
            }
        });
    });

    // Each page keeps its own place.
    egui::ScrollArea::vertical()
        .id_salt(page as u8)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let margin = egui::Margin { left: MARGIN as i8, right: MARGIN as i8 + 4, top: 0, bottom: 16 };
            egui::Frame::new().inner_margin(margin).show(ui, |ui| {
                let asked = match page {
                    Page::Home => home(ui, settings, info),
                    Page::Devices => devices(ui, info, pairing),
                    Page::AddDevice => pairing_ui::add_device_page(ui, pairing).map(PanelAction::Pairing),
                    Page::Receive => receive(ui, settings, info),
                    Page::Appearance => {
                        appearance(ui, settings);
                        None
                    }
                    Page::Assistants => assistants(ui, settings, &info.relay),
                    Page::Programs => programs(ui, settings, &info.bridge),
                };
                action = asked.or(action.take());
            });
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

    #[test]
    fn rows_of_the_first_page_open_theirs() {
        let ctx = egui::Context::default();
        let local = LocalInfo {
            device_id: [0; 16],
            display_name: "PC".into(),
            sync_port: 0,
            local_ips: Vec::new(),
            cert_sha256: [0; 32],
        };
        let info = PanelInfo {
            peers: &[],
            local: &local,
            deletions: String::new(),
            inbox: String::new(),
            has_tray: true,
            notifications_blocked: false,
            bridge: BridgeStatus::Off,
            relay: RelayView::default(),
        };
        let mut settings = Settings::default();
        let mut pairing = PairingUiState::default();
        let mut opened = Vec::new();
        let mut frame = |events: Vec<Event>, opened: &mut Vec<Page>| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let action = show(ui, Page::Home, &mut settings, &info, &mut pairing);
                    if let Some(PanelAction::Open(page)) = action {
                        opened.push(page);
                    }
                });
            });
        };
        frame(vec![], &mut opened);
        // The first stop is the button to close.
        frame(key(Key::Tab), &mut opened);
        for _ in 0..5 {
            frame(key(Key::Tab), &mut opened);
            frame(key(Key::Enter), &mut opened);
        }
        let expected = [Page::Devices, Page::Receive, Page::Appearance, Page::Assistants, Page::Programs];
        assert_eq!(opened, expected);
        assert!(expected.iter().all(|page| page.parent() == Some(Page::Home)));
        assert_eq!(Page::AddDevice.parent(), Some(Page::Devices));
    }
}
