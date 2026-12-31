use std::time::{Duration, Instant};

use core_storage::{now_unix_ms, DeviceId, PAIRING_CONFIRM_TIMEOUT_SECS};
use core_sync::{DiscoveredPairingHost, PairingPayload, PeerInfo};
use egui::{Color32, ColorImage, Context, RichText, TextureHandle, TextureOptions, Ui, Vec2};
use crate::settings_panel::{fold, main_button};
use crate::theme::{bold, Colors};
use qrcode::{Color as QrColor, QrCode};

const SHARED_HISTORY_NOTICE: &str = "Al aceptar, ambos equipos compartirán TODO el historial del chat, incluidos los mensajes y archivos anteriores y los de tus otros equipos. Acepta solo si el otro equipo es tuyo o de alguien de total confianza.";
const REVOKE_NOTICE: &str = "Este equipo dejará de conectarse con él, pero no se borra lo que ya recibió. Si lo perdiste, quítalo también en tus otros equipos. Si te equivocas, puedes volver a emparejarlo.";

// Accept and reject keep the same colors in every theme: they decide who is trusted.
const BUTTON_INK: Color32 = Color32::WHITE;
const ACCEPT: Color32 = Color32::from_rgb(30, 120, 58);
const REJECT: Color32 = Color32::from_rgb(178, 42, 42);

/// Pending mutual 6-digit SAS verification request emitted by `LocalChatEngine`.
#[derive(Debug, Clone)]
pub struct PendingSasConfirmation {
    pub session_id: String,
    pub peer_name: String,
    pub sas_code: String,
    pub previously_revoked: bool,
    pub received_at: Instant,
}

/// Actions requested by the pairing & peers UI to be dispatched asynchronously by `app.rs`.
#[derive(Debug, Clone)]
pub enum PairingUiAction {
    StartHostPairing,
    CancelPairing,
    ConnectManual { addr: String, manual_code: String },
    ConfirmSas { session_id: String, accept: bool },
    RevokePeer(DeviceId),
    Rename(DeviceId),
}

/// UI state for the pages about devices: QR texture cache, manual form, and peer management.
pub struct PairingUiState {
    pub host_payload: Option<PairingPayload>,
    qr_texture: Option<(String, TextureHandle)>,
    pub manual_addr: String,
    pub manual_code: String,
    pub connecting_session_id: Option<String>,
    pub pending_sas: Option<PendingSasConfirmation>,
    pub status_message: Option<(bool, String)>, // (is_error, message)
    pub confirm_revoke_peer: Option<DeviceId>,
    pub discovered_hosts: Vec<DiscoveredPairingHost>,
    last_host_poll: Instant,
}

impl Default for PairingUiState {
    fn default() -> Self {
        Self {
            host_payload: None,
            qr_texture: None,
            manual_addr: String::new(),
            manual_code: String::new(),
            connecting_session_id: None,
            pending_sas: None,
            status_message: None,
            confirm_revoke_peer: None,
            discovered_hosts: Vec::new(),
            last_host_poll: Instant::now() - Duration::from_secs(5),
        }
    }
}

impl PairingUiState {
    /// Returns `true` if `discovered_hosts` should be refreshed from `engine.list_pairing_hosts()`
    /// while adding a device.
    pub fn should_refresh_hosts(&self) -> bool {
        self.last_host_poll.elapsed() >= Duration::from_millis(800)
    }

    pub fn update_discovered_hosts(&mut self, hosts: Vec<DiscoveredPairingHost>) {
        self.discovered_hosts = hosts;
        self.last_host_poll = Instant::now();
    }

    pub fn set_host_payload(&mut self, payload: PairingPayload) {
        self.host_payload = Some(payload);
        self.qr_texture = None;
        self.status_message = None;
    }

    pub fn clear_host_payload(&mut self) {
        self.host_payload = None;
        self.qr_texture = None;
    }

    /// Build or retrieve a cached crisp QR `TextureHandle` for the active `PairingPayload`.
    fn ensure_qr_texture(&mut self, ctx: &Context, qr_uri: &str) -> Result<&TextureHandle, String> {
        let needs_rebuild = match &self.qr_texture {
            Some((cached_uri, _)) => cached_uri != qr_uri,
            None => true,
        };

        if needs_rebuild {
            let color_image = render_qr_color_image(qr_uri, 6)?;
            let handle =
                ctx.load_texture("pairing_qr_code", color_image, TextureOptions::NEAREST);
            self.qr_texture = Some((qr_uri.to_string(), handle));
        }

        Ok(&self.qr_texture.as_ref().unwrap().1)
    }
}

/// Render a `qr_uri` into a high-contrast black-on-white `egui::ColorImage` with a 4-module
/// quiet zone for reliable mobile camera scanning.
pub fn render_qr_color_image(qr_uri: &str, module_px: usize) -> Result<ColorImage, String> {
    let code = QrCode::new(qr_uri.as_bytes())
        .map_err(|e| format!("No se pudo generar el código QR: {e}"))?;
    let width_modules = code.width();
    let quiet = 4usize;
    let total_modules = width_modules + quiet * 2;
    let scale = module_px.max(2);
    let side = total_modules * scale;

    let mut pixels = vec![Color32::WHITE; side * side];
    for my in 0..width_modules {
        for mx in 0..width_modules {
            if code[(mx, my)] == QrColor::Dark {
                let px_y0 = (my + quiet) * scale;
                let px_x0 = (mx + quiet) * scale;
                for dy in 0..scale {
                    let row = (px_y0 + dy) * side;
                    for dx in 0..scale {
                        pixels[row + px_x0 + dx] = Color32::BLACK;
                    }
                }
            }
        }
    }

    Ok(ColorImage {
        size: [side, side],
        pixels,
    })
}

/// Format an 8-char Base32 manual code with a hyphen in the middle (`XXXX-XXXX`) for readability.
fn format_manual_code_display(code: &str) -> String {
    if code.len() == 8 {
        format!("{}-{}", &code[..4], &code[4..])
    } else {
        code.to_string()
    }
}

fn status(ui: &mut Ui, state: &PairingUiState) {
    if let Some((is_err, msg)) = &state.status_message {
        let c = Colors::get(ui.ctx());
        ui.add_space(4.0);
        ui.colored_label(if *is_err { c.error } else { c.ok }, msg);
        ui.add_space(4.0);
    }
}

fn muted(ui: &mut Ui, text: impl Into<String>) {
    let c = Colors::get(ui.ctx());
    ui.label(RichText::new(text).size(12.5).color(c.muted));
}

/// Page to add a device: the code of this one and, folded, how to write the code of another PC.
pub fn add_device_page(ui: &mut Ui, state: &mut PairingUiState) -> Option<PairingUiAction> {
    // Keep timers and mDNS host discovery updating while the page is open.
    ui.ctx().request_repaint_after(Duration::from_millis(500));
    let mut action = None;
    status(ui, state);
    ui.label("Escanéalo con la app en tu Android: Ajustes, Equipos, Agregar un equipo.");
    muted(ui, "El otro equipo recibirá todo el historial del chat.");
    ui.add_space(8.0);

    match state.host_payload.clone() {
        Some(payload) => {
            ui.vertical_centered(|ui| match state.ensure_qr_texture(ui.ctx(), &payload.qr_uri) {
                Ok(texture) => {
                    ui.image((texture.id(), Vec2::splat(230.0)));
                }
                Err(e) => {
                    ui.colored_label(Colors::get(ui.ctx()).error, e);
                }
            });
            let left = payload.expires_at_ms.saturating_sub(now_unix_ms()).div_ceil(1_000);
            let c = Colors::get(ui.ctx());
            ui.label(RichText::new(format!("Vence en {left} s")).color(if left <= 10 { c.warn } else { c.ink }));
            fold(ui, "written", None, "¿No puedes escanear?", "Escribe estos datos en el otro equipo", |ui| {
                let address = payload.addr.to_string();
                for (label, shown, copied) in [
                    ("Dirección", address.clone(), address),
                    ("Código", format_manual_code_display(&payload.manual_code), payload.manual_code.clone()),
                ] {
                    muted(ui, label);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(shown).monospace().strong().size(16.0));
                        if ui.button("Copiar").clicked() {
                            ui.ctx().copy_text(copied);
                        }
                    });
                }
            });
            if ui.button("Dejar de mostrar el código").clicked() {
                action = Some(PairingUiAction::CancelPairing);
            }
        }
        None => {
            if main_button(ui, "Mostrar un código nuevo") {
                state.status_message = None;
                action = Some(PairingUiAction::StartHostPairing);
            }
            muted(ui, "Sirve por 60 segundos.");
        }
    }

    ui.add_space(12.0);
    fold(ui, "other_pc", None, "¿Es otro PC?", "Conéctalo escribiendo su código", |ui| {
        if let Some(asked) = join(ui, state) {
            action = Some(asked);
        }
    });
    action
}

fn join(ui: &mut Ui, state: &mut PairingUiState) -> Option<PairingUiAction> {
    let mut action = None;
    muted(ui, "En el otro PC abre esta misma página y copia aquí su dirección y su código, en «¿No puedes escanear?».");
    for host in &state.discovered_hosts {
        ui.horizontal(|ui| {
            ui.label(RichText::new(&host.display_name).font(bold(14.0)));
            if ui.button("Usar su dirección").clicked() {
                state.manual_addr = host.pair_addr.to_string();
            }
        });
    }
    let label = ui.label("Dirección");
    ui.add(
        egui::TextEdit::singleline(&mut state.manual_addr)
            .hint_text("192.168.1.25:51234")
            .desired_width(f32::INFINITY),
    )
    .labelled_by(label.id);
    let label = ui.label("Código de 8 letras y números");
    ui.add(
        egui::TextEdit::singleline(&mut state.manual_code)
            .hint_text("ABCD-EFGH")
            .desired_width(f32::INFINITY),
    )
    .labelled_by(label.id);

    if state.connecting_session_id.is_some() {
        ui.horizontal(|ui| {
            ui.spinner();
            if ui.button("Cancelar").clicked() {
                action = Some(PairingUiAction::CancelPairing);
            }
        });
    } else {
        let ready = !state.manual_addr.trim().is_empty() && !state.manual_code.trim().is_empty();
        if ui.add_enabled_ui(ready, |ui| main_button(ui, "Conectar")).inner {
            action = Some(PairingUiAction::ConnectManual {
                addr: state.manual_addr.trim().to_string(),
                manual_code: state.manual_code.trim().to_string(),
            });
        }
    }
    action
}

/// Paired devices, each with what can be done with it folded inside.
pub fn peers_list(ui: &mut Ui, state: &mut PairingUiState, peers: &[PeerInfo]) -> Option<PairingUiAction> {
    let mut action = None;
    status(ui, state);
    if peers.is_empty() {
        muted(ui, "Aún no hay equipos emparejados.");
    }
    for peer in peers {
        let c = Colors::get(ui.ctx());
        let (dot, detail) = if peer.online { (c.ok, "En línea") } else { (c.muted, "Desconectado") };
        fold(ui, peer.device_id, Some(dot), &peer.display_name, detail, |ui| {
            if let Some(asked) = peer_options(ui, state, peer) {
                action = Some(asked);
            }
        });
    }
    if peers.len() > 2 {
        muted(ui, "Si reemplazaste alguno de estos equipos, quita el antiguo.");
    }
    action
}

fn peer_options(ui: &mut Ui, state: &mut PairingUiState, peer: &PeerInfo) -> Option<PairingUiAction> {
    let c = Colors::get(ui.ctx());
    let mut action = None;
    if state.confirm_revoke_peer == Some(peer.device_id) {
        ui.colored_label(c.warn, REVOKE_NOTICE);
        ui.horizontal(|ui| {
            let button = egui::Button::new(RichText::new("Quitar este equipo").color(BUTTON_INK)).fill(REJECT);
            if ui.add(button).clicked() {
                state.confirm_revoke_peer = None;
                action = Some(PairingUiAction::RevokePeer(peer.device_id));
            }
            if ui.button("Cancelar").clicked() {
                state.confirm_revoke_peer = None;
            }
        });
        return action;
    }
    ui.horizontal(|ui| {
        if ui.button("Cambiar nombre").clicked() {
            action = Some(PairingUiAction::Rename(peer.device_id));
        }
        if ui.button(RichText::new("Quitar").color(c.error)).clicked() {
            state.confirm_revoke_peer = Some(peer.device_id);
        }
    });
    let address = peer.last_addr.as_deref().unwrap_or("sin dirección conocida");
    muted(ui, format!("Identificador {} · {address}", hex::encode(&peer.device_id[..6])));
    action
}

/// Render the mutual 6-digit SAS confirmation dialog whenever a pairing handshake reaches
/// verification. Visible whatever is open.
pub fn render_sas_modal(ctx: &Context, state: &mut PairingUiState) -> Option<PairingUiAction> {
    let pending = state.pending_sas.clone()?;
    ctx.request_repaint_after(Duration::from_millis(500));

    let elapsed = pending.received_at.elapsed().as_secs();
    let remaining = PAIRING_CONFIRM_TIMEOUT_SECS.saturating_sub(elapsed);
    let mut action = None;

    egui::Window::new("Confirmar código de verificación")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_max_width(400.0);
            ui.label(format!(
                "Emparejar con: {}",
                pending.peer_name
            ));
            ui.add_space(8.0);
            ui.label("Verifica que ambos dispositivos muestren exactamente el mismo código de 6 dígitos:");
            ui.add_space(10.0);

            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(&pending.sas_code)
                        .monospace()
                        .strong()
                        .size(34.0),
                );
            });

            ui.add_space(6.0);
            ui.vertical_centered(|ui| {
                ui.small(format!("Tiempo para confirmar: {remaining} s"));
            });
            ui.add_space(10.0);

            egui::Frame::group(ui.style())
                .fill({
                let c = Colors::get(ui.ctx());
                c.tint(c.warn)
            })
                .show(ui, |ui| {
                    ui.label(RichText::new(SHARED_HISTORY_NOTICE).strong());
                    if pending.previously_revoked {
                        ui.add_space(4.0);
                        ui.colored_label(
                            Colors::get(ui.ctx()).error,
                            "Antes quitaste este equipo. Si aceptas, volverá a ser de confianza.",
                        );
                    }
                });
            ui.add_space(12.0);

            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Coincide, emparejar").color(BUTTON_INK))
                            .fill(ACCEPT),
                    )
                    .clicked()
                {
                    action = Some(PairingUiAction::ConfirmSas {
                        session_id: pending.session_id.clone(),
                        accept: true,
                    });
                }

                if ui
                    .add(
                        egui::Button::new(RichText::new("Rechazar").color(BUTTON_INK))
                            .fill(REJECT),
                    )
                    .clicked()
                {
                    action = Some(PairingUiAction::ConfirmSas {
                        session_id: pending.session_id.clone(),
                        accept: false,
                    });
                }
            });
        });

    if action.is_some() {
        state.pending_sas = None;
    }

    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_color_image_has_square_dimensions_and_quiet_zone() {
        let uri = "localchat-pair://v1?fp=0000000000000000000000000000000000000000000000000000000000000000&tok=AAAAAAAAAAAAAAAAAAAAAA&addr=192.168.1.10:51234";
        let img = render_qr_color_image(uri, 4).expect("render qr");
        assert_eq!(img.size[0], img.size[1]);
        assert!(img.size[0] > 32);
        // Top-left corner belongs to white quiet zone.
        assert_eq!(img.pixels[0], Color32::WHITE);
        // Must contain dark QR modules as well.
        assert!(img.pixels.contains(&Color32::BLACK));
    }

    #[test]
    fn symbols_used_in_the_interface_exist_in_the_bundled_fonts() {
        let ctx = Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            for (symbol, size) in [('⏺', 14.0), ('✖', 10.0), ('«', 14.0), ('·', 10.0)] {
                let font = egui::FontId::proportional(size);
                assert!(ctx.fonts(|f| f.has_glyph(&font, symbol)), "{symbol}");
            }
        });
    }

    #[test]
    fn manual_code_display_inserts_hyphen() {
        assert_eq!(format_manual_code_display("ABCD2345"), "ABCD-2345");
        assert_eq!(format_manual_code_display("SHORT"), "SHORT");
    }
}

