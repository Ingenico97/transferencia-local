use std::time::{Duration, Instant};

use core_storage::{now_unix_ms, DeviceId, PAIRING_CONFIRM_TIMEOUT_SECS};
use core_sync::{DiscoveredPairingHost, LocalInfo, PairingPayload, PeerInfo};
use egui::{Color32, ColorImage, Context, RichText, TextureHandle, TextureOptions, Ui, Vec2};
use crate::theme::Colors;
use qrcode::{Color as QrColor, QrCode};

const SHARED_HISTORY_NOTICE: &str = "Al aceptar, ambos equipos compartirán TODO el historial del chat, incluidos los mensajes y archivos anteriores y los de tus otros equipos. Acepta solo si el otro equipo es tuyo o de alguien de total confianza.";
const REVOKE_NOTICE: &str = "Revocar solo afecta a este equipo: dejará de conectarse con él, pero no borra lo que ya recibió. Si perdiste el dispositivo, revócalo también en tus otros equipos. Si te equivocas, puedes volver a emparejarlo.";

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

/// UI state for the pairing window, QR texture cache, manual form, and peer management.
pub struct PairingUiState {
    pub open: bool,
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
            open: false,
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
    /// Returns `true` if `discovered_hosts` should be refreshed from `engine.list_pairing_hosts()`.
    pub fn should_refresh_hosts(&self) -> bool {
        self.open && self.last_host_poll.elapsed() >= Duration::from_millis(800)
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

/// Render the Pairing & Trusted Devices window and collect any requested actions.
pub fn render_pairing_window(
    ctx: &Context,
    state: &mut PairingUiState,
    local_info: &LocalInfo,
    peers: &[PeerInfo],
) -> Vec<PairingUiAction> {
    let mut actions = Vec::new();
    if !state.open {
        return actions;
    }

    // Keep timers and mDNS host discovery updating smoothly while the window is open.
    ctx.request_repaint_after(Duration::from_millis(500));

    let mut is_open = state.open;
    egui::Window::new("Equipos")
        .open(&mut is_open)
        .default_width(560.0)
        .min_width(480.0)
        .resizable(true)
        .show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                // Status message feedback
                if let Some((is_err, ref msg)) = state.status_message {
                    let color = if is_err {
                        Colors::get(ui.ctx()).error
                    } else {
                        Colors::get(ui.ctx()).ok
                    };
                    ui.colored_label(color, msg);
                    ui.add_space(6.0);
                }

                // Section 1: Host pairing (QR + short manual code)
                render_host_section(ctx, ui, state, local_info, &mut actions);

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);

                // Section 2: Connect to another host (mDNS discovery + short manual form)
                render_join_section(ui, state, &mut actions);

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);

                // Section 3: Trusted peers & revocation
                render_peers_section(ui, state, peers, &mut actions);
            });
        });

    state.open = is_open;
    actions
}

fn render_host_section(
    ctx: &Context,
    ui: &mut Ui,
    state: &mut PairingUiState,
    local_info: &LocalInfo,
    actions: &mut Vec<PairingUiAction>,
) {
    ui.heading("1. Emparejar un nuevo dispositivo aquí (Anfitrión)");
    ui.label(
        "Pulsa el botón y tendrás 60 segundos para escanear el código QR desde la app en tu celular o tablet.",
    );
    ui.small("Recomendado: el código QR es la forma más segura y rápida. Usa el código manual solo si no puedes escanear (por ejemplo, entre dos PC).");
    ui.small("Emparejar comparte todo el historial del chat entre ambos equipos.");
    ui.add_space(6.0);

    let now_ms = now_unix_ms();
    let payload_opt = state.host_payload.clone();

    if let Some(payload) = payload_opt {
        let remaining_ms = payload.expires_at_ms.saturating_sub(now_ms);
        let remaining_secs = remaining_ms.div_ceil(1_000);

        ui.horizontal(|ui| {
            match state.ensure_qr_texture(ctx, &payload.qr_uri) {
                Ok(tex) => {
                    ui.image((tex.id(), Vec2::splat(200.0)));
                }
                Err(e) => {
                    ui.colored_label(Colors::get(ui.ctx()).error, e);
                }
            }

            ui.add_space(12.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(format!("Tiempo restante: {remaining_secs} s"))
                        .strong()
                        .color(if remaining_secs <= 10 {
                            Colors::get(ui.ctx()).warn
                        } else {
                            Colors::get(ui.ctx()).ok
                        }),
                );
                ui.add_space(8.0);

                ui.label(RichText::new("Escanea este código con la app de Android (recomendado)").strong());
                ui.add_space(8.0);
                ui.small("Si no puedes escanear, escribe estos datos en el otro equipo:");
                ui.label("Dirección de emparejamiento (IP:puerto):");
                ui.horizontal(|ui| {
                    let addr_str = payload.addr.to_string();
                    ui.label(RichText::new(&addr_str).monospace().strong().size(15.0));
                    if ui.small_button("Copiar").clicked() {
                        ui.ctx().copy_text(addr_str);
                    }
                });

                ui.add_space(6.0);
                ui.label("Código manual corto (8 caracteres):");
                ui.horizontal(|ui| {
                    let formatted = format_manual_code_display(&payload.manual_code);
                    ui.label(RichText::new(&formatted).monospace().strong().size(20.0));
                    if ui.small_button("Copiar").clicked() {
                        ui.ctx().copy_text(payload.manual_code.clone());
                    }
                });

                ui.add_space(10.0);
                if ui.button("Cancelar emparejamiento").clicked() {
                    actions.push(PairingUiAction::CancelPairing);
                }
            });
        });

        if !local_info.local_ips.is_empty() {
            ui.add_space(4.0);
            ui.small(format!(
                "IPs LAN detectadas en este equipo: {}",
                local_info.local_ips.join(", ")
            ));
        }
    } else {
        if ui.button("Iniciar emparejamiento (60 s)").clicked() {
            actions.push(PairingUiAction::StartHostPairing);
        }
        if !local_info.local_ips.is_empty() {
            ui.small(format!(
                "Red local detectada: {} (puerto sync {})",
                local_info.local_ips.join(", "),
                local_info.sync_port
            ));
        }
    }
}

fn render_join_section(
    ui: &mut Ui,
    state: &mut PairingUiState,
    actions: &mut Vec<PairingUiAction>,
) {
    ui.heading("2. Conectarse a otro anfitrión en la red local");
    ui.label(
        "Para conectar dos PC. Pulsa «Iniciar emparejamiento» en el otro equipo y copia aquí su dirección y su código de 8 caracteres. Con un celular o tablet es mejor escanear el código QR desde Android.",
    );
    ui.add_space(6.0);

    // Discovered mDNS pairing hosts
    ui.label(RichText::new("Anfitriones disponibles en la LAN (mDNS):").strong());
    if state.discovered_hosts.is_empty() {
        ui.small("Ningún equipo está anunciando emparejamiento abierto en este momento.");
    } else {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            for host in &state.discovered_hosts {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&host.display_name).strong());
                    ui.label(RichText::new(host.pair_addr.to_string()).monospace());
                    if ui.small_button("Usar dirección").clicked() {
                        state.manual_addr = host.pair_addr.to_string();
                    }
                });
            }
        });
    }

    ui.add_space(8.0);

    // Short manual form ONLY (addr + 8-char manual_code; no 64-char fingerprints)
    egui::Grid::new("manual_pairing_grid")
        .num_columns(2)
        .spacing([8.0, 6.0])
        .show(ui, |ui| {
            ui.label("Dirección (IP:puerto):");
            ui.add(
                egui::TextEdit::singleline(&mut state.manual_addr)
                    .hint_text("ej. 192.168.1.25:51234")
                    .desired_width(240.0),
            );
            ui.end_row();

            ui.label("Código manual (8 chars):");
            ui.add(
                egui::TextEdit::singleline(&mut state.manual_code)
                    .hint_text("ej. ABCD-EFGH")
                    .desired_width(180.0),
            );
            ui.end_row();
        });

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let can_connect = state.connecting_session_id.is_none()
            && !state.manual_addr.trim().is_empty()
            && !state.manual_code.trim().is_empty();

        if ui
            .add_enabled(can_connect, egui::Button::new("Conectar y emparejar"))
            .clicked()
        {
            actions.push(PairingUiAction::ConnectManual {
                addr: state.manual_addr.trim().to_string(),
                manual_code: state.manual_code.trim().to_string(),
            });
        }

        if state.connecting_session_id.is_some() {
            ui.spinner();
            ui.label("Conectando con el anfitrión...");
            if ui.small_button("Cancelar").clicked() {
                actions.push(PairingUiAction::CancelPairing);
            }
        }
    });
}

fn render_peers_section(
    ui: &mut Ui,
    state: &mut PairingUiState,
    peers: &[PeerInfo],
    actions: &mut Vec<PairingUiAction>,
) {
    ui.heading(format!("3. Dispositivos emparejados ({})", peers.len()));

    if peers.len() > 2 {
        egui::Frame::group(ui.style())
            .fill({
                let c = Colors::get(ui.ctx());
                c.tint(c.warn)
            })
            .show(ui, |ui| {
                ui.colored_label(
                    Colors::get(ui.ctx()).warn,
                    format!(
                        "Aviso: hay {} dispositivos remotos emparejados. Para el uso normal de 3 equipos propios (2 pares remotos), recuerda revocar cualquier dispositivo antiguo que hayas reemplazado.",
                        peers.len()
                    ),
                );
            });
        ui.add_space(6.0);
    }

    if peers.is_empty() {
        ui.label("Aún no hay dispositivos emparejados.");
        return;
    }

    for peer in peers {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (dot_color, status_text) = if peer.online {
                    (Colors::get(ui.ctx()).ok, "En línea")
                } else {
                    (Colors::get(ui.ctx()).muted, "Desconectado")
                };
                ui.colored_label(dot_color, "⏺");
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&peer.display_name).strong());
                        ui.small(status_text);
                    });
                    let short_id = hex::encode(&peer.device_id[..6]);
                    let addr_note = peer
                        .last_addr
                        .as_deref()
                        .unwrap_or("sin dirección conocida");
                    ui.small(format!("ID: {short_id} · Última IP: {addr_note}"));
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if state.confirm_revoke_peer == Some(peer.device_id) {
                        if ui.small_button("Cancelar").clicked() {
                            state.confirm_revoke_peer = None;
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Confirmar revocación").color(BUTTON_INK),
                                )
                                .fill(REJECT),
                            )
                            .clicked()
                        {
                            state.confirm_revoke_peer = None;
                            actions.push(PairingUiAction::RevokePeer(peer.device_id));
                        }
                    } else {
                        if ui.button("Revocar dispositivo").clicked() {
                            state.confirm_revoke_peer = Some(peer.device_id);
                        }
                        if ui.button("Cambiar nombre").clicked() {
                            actions.push(PairingUiAction::Rename(peer.device_id));
                        }
                    }
                });
            });
            if state.confirm_revoke_peer == Some(peer.device_id) {
                ui.add_space(4.0);
                ui.colored_label(Colors::get(ui.ctx()).warn, REVOKE_NOTICE);
            }
        });
        ui.add_space(4.0);
    }
}

/// Render the mutual 6-digit SAS confirmation dialog whenever a pairing handshake reaches
/// verification. Visible regardless of whether the main pairing window is open.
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
                            "Antes revocaste este equipo. Si aceptas, volverá a ser de confianza.",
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

