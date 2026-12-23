//! Small windows over the chat: what is about to be sent, deleting and naming.

use std::path::{Path, PathBuf};

use core_storage::DeviceId;
use egui::{vec2, Context, Key, Modifiers, RichText, Ui};

use crate::app::format_bytes;
use crate::clipboard::{cleanup_clipboard_temp, PreparedClipboardImage};
use crate::images::{looks_like_image, Images, ThumbView};
use crate::sink::{plain_reason, validate_source_file_meta};
use crate::theme::{bold, Colors};

/// Something dropped, pasted or picked, waiting for the person to confirm.
#[derive(Debug, Clone)]
pub struct Outgoing {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    /// Why it cannot be sent.
    pub problem: Option<String>,
    /// A capture that only exists in the private folder until it is sent.
    pub capture: Option<PreparedClipboardImage>,
}

impl Outgoing {
    /// Reads the disk: call it away from the UI thread.
    pub fn from_path(path: PathBuf) -> Self {
        let name = path
            .file_name()
            .map_or_else(|| "elemento".into(), |n| n.to_string_lossy().into_owned());
        let (size, problem) = match validate_source_file_meta(&path) {
            Ok(size) => (size, None),
            Err(e) => (0, Some(plain_reason(&e))),
        };
        Self {
            path,
            name,
            size,
            problem,
            capture: None,
        }
    }

    pub fn from_capture(capture: PreparedClipboardImage) -> Self {
        Self {
            path: capture.temp_path.clone(),
            name: capture.original_name.clone(),
            size: std::fs::metadata(&capture.temp_path).map_or(0, |m| m.len()),
            problem: None,
            capture: Some(capture),
        }
    }

    fn key(&self) -> [u8; 32] {
        *blake3::hash(self.path.to_string_lossy().as_bytes()).as_bytes()
    }

    pub fn discard(&self) {
        if let Some(capture) = &self.capture {
            cleanup_clipboard_temp(&capture.temp_path);
        }
    }
}

pub enum Answer<T> {
    Wait,
    Cancel,
    Accept(T),
}

fn window(ctx: &Context, title: &str, add: impl FnOnce(&mut Ui)) {
    // Dims the chat and keeps the clicks away from it.
    let frame = egui::Frame::popup(&ctx.style()).inner_margin(18);
    egui::Modal::new(egui::Id::new("dialog")).frame(frame).show(ctx, |ui| {
        ui.set_width(400.0);
        ui.label(RichText::new(title).font(bold(17.0)));
        ui.add_space(8.0);
        add(ui);
    });
}

fn keys(ctx: &Context) -> (bool, bool) {
    ctx.input_mut(|i| {
        (
            i.consume_key(Modifiers::NONE, Key::Enter),
            i.consume_key(Modifiers::NONE, Key::Escape),
        )
    })
}

fn buttons(ui: &mut Ui, accept: &str, enabled: bool, (enter, escape): (bool, bool)) -> Answer<()> {
    let c = Colors::get(ui.ctx());
    let mut answer = Answer::Wait;
    ui.add_space(12.0);
    // Inside a row: on its own, this layout would take all the height of the window.
    ui.horizontal(|ui| ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let button = egui::Button::new(RichText::new(accept).color(c.on_accent))
            .fill(c.accent)
            .min_size(vec2(90.0, 34.0));
        if ui.add_enabled(enabled, button).clicked() || (enter && enabled) {
            answer = Answer::Accept(());
        }
        let cancel = egui::Button::new("Cancelar").min_size(vec2(90.0, 34.0));
        if ui.add(cancel).clicked() || escape {
            answer = Answer::Cancel;
        }
    }));
    answer
}

pub fn confirm_send(
    ctx: &Context,
    rt: &tokio::runtime::Runtime,
    images: &mut Images,
    items: &mut Vec<Outgoing>,
) -> Answer<()> {
    let keys = keys(ctx);
    let good = items.iter().filter(|i| i.problem.is_none()).count();
    let title = match good {
        0 => "No se puede enviar".to_string(),
        1 => "¿Enviar este archivo?".into(),
        n => format!("¿Enviar {n} archivos?"),
    };
    let mut answer = Answer::Wait;
    let mut remove = None;
    window(ctx, &title, |ui| {
        let c = Colors::get(ui.ctx());
        egui::ScrollArea::vertical().max_height(330.0).show(ui, |ui| {
            for (index, item) in items.iter().enumerate() {
                ui.push_id(index, |ui| {
                    ui.horizontal(|ui| {
                        let big = items.len() == 1;
                        if item.problem.is_none() && looks_like_image(&item.name, item.size) {
                            let path = item.path.to_string_lossy();
                            if let ThumbView::Ready(tex) = images.thumb(rt, ui.ctx(), item.key(), &path) {
                                let limit = if big { vec2(180.0, 180.0) } else { vec2(56.0, 44.0) };
                                let natural = tex.size_vec2();
                                let size = natural * (limit / natural).min_elem().min(1.0);
                                ui.add(egui::Image::new((tex.id(), size)).corner_radius(6.0));
                            }
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !big && ui.button("Quitar").clicked() {
                                remove = Some(index);
                            }
                            ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                                ui.add(egui::Label::new(RichText::new(&item.name).strong()).truncate());
                                let (text, color) = match &item.problem {
                                    Some(p) => (p.clone(), c.error),
                                    None => (format_bytes(item.size), c.muted),
                                };
                                ui.label(RichText::new(text).size(12.5).color(color));
                            });
                        });
                    });
                });
                ui.add_space(4.0);
            }
        });
        answer = buttons(ui, "Enviar", good > 0, keys);
    });
    if let Some(index) = remove {
        items.remove(index).discard();
    }
    if items.is_empty() {
        return Answer::Cancel;
    }
    answer
}

#[derive(Debug, Clone)]
pub struct DeleteAsk {
    pub msg_id: [u8; 16],
    /// The file received with the message, when it can be thrown away too.
    pub file: Option<String>,
    pub also_file: bool,
    /// Another device is still missing it.
    pub undelivered: bool,
}

pub fn confirm_delete(ctx: &Context, ask: &mut DeleteAsk) -> Answer<()> {
    let keys = keys(ctx);
    let mut answer = Answer::Wait;
    window(ctx, "¿Borrar de este PC?", |ui| {
        ui.label("Se borra solo en este equipo. Los demás conservan su copia.");
        if ask.undelivered {
            let warn = Colors::get(ui.ctx()).warn;
            ui.label(
                RichText::new("Aún no llega a todos tus equipos. Si lo borras ahora, puede que ya no lo reciban.")
                    .color(warn),
            );
        }
        if let Some(path) = &ask.file {
            ui.add_space(6.0);
            let name = Path::new(path)
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            ui.checkbox(&mut ask.also_file, "Enviar también el archivo a la Papelera");
            ui.add(egui::Label::new(RichText::new(name).size(12.5)).truncate());
        }
        answer = buttons(ui, "Borrar", true, keys);
    });
    answer
}

/// The first time the window is closed. `Accept(true)` stays next to the clock.
pub fn explain_tray(ctx: &Context) -> Answer<bool> {
    let (enter, escape) = keys(ctx);
    let mut answer = Answer::Wait;
    window(ctx, "¿Seguir recibiendo con la ventana cerrada?", |ui| {
        ui.label("La app puede quedarse junto al reloj de Windows y seguir recibiendo mensajes y archivos. Para volver a verla, haz clic en su ícono; para cerrarla, clic derecho y «Salir».");
        ui.label(
            RichText::new("Puedes cambiarlo después en Ajustes.")
                .size(12.5)
                .color(Colors::get(ui.ctx()).muted),
        );
        match buttons(ui, "Seguir junto al reloj", true, (enter, false)) {
            Answer::Accept(()) => answer = Answer::Accept(true),
            Answer::Cancel => answer = Answer::Cancel,
            Answer::Wait => {}
        }
        if ui.link("Cerrar siempre del todo").clicked() {
            answer = Answer::Accept(false);
        }
    });
    if escape {
        answer = Answer::Cancel;
    }
    answer
}

#[derive(Debug, Clone)]
pub struct RenameAsk {
    /// `None` is this PC.
    pub device: Option<DeviceId>,
    /// Name the device gives itself, if known.
    pub announced: String,
    pub text: String,
    pub focused: bool,
}

pub fn rename(ctx: &Context, ask: &mut RenameAsk) -> Answer<()> {
    let keys = keys(ctx);
    let mut answer = Answer::Wait;
    let own = ask.device.is_none();
    window(ctx, if own { "Nombre de este PC" } else { "Nombre del equipo" }, |ui| {
        let r = ui.add(
            egui::TextEdit::singleline(&mut ask.text)
                .hint_text(if ask.announced.is_empty() { "Por ejemplo, Celular de Ana" } else { &ask.announced })
                .char_limit(40)
                .margin(egui::Margin::symmetric(10, 8))
                .desired_width(f32::INFINITY),
        );
        if !std::mem::replace(&mut ask.focused, true) {
            r.request_focus();
        }
        ui.label(
            RichText::new(if own {
                "Así te verán tus otros equipos."
            } else {
                "Solo cambia en este PC. Déjalo vacío para volver al nombre original."
            })
            .size(12.5)
            .color(Colors::get(ui.ctx()).muted),
        );
        answer = buttons(ui, "Guardar", !own || !ask.text.trim().is_empty(), keys);
    });
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_listed_with_their_problem() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("química.txt");
        std::fs::write(&file, b"hola").unwrap();
        let ok = Outgoing::from_path(file);
        assert_eq!((ok.name.as_str(), ok.size, ok.problem.is_none()), ("química.txt", 4, true));
        assert!(Outgoing::from_path(dir.path().into()).problem.is_some());
        assert!(Outgoing::from_path(dir.path().join("nada")).problem.is_some());
    }
}
