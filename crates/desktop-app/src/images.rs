//! Thumbnails and full view of images already on this PC, decided by content and not by name, with
//! limits on size and memory; decoding never runs on the UI thread. HEIC photos need the decoder
//! of Windows, which not every PC has.

use std::collections::HashMap;
use std::fs;
use std::io::{BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};

use egui::{pos2, vec2, ColorImage, Context, Rect, Sense, TextureHandle, TextureOptions, Ui};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use tokio::sync::Semaphore;

use crate::icons::{icon_button, Icon};
use crate::theme::Colors;

type Hash = [u8; 32];

const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SIDE: u32 = 16_384;
const MAX_DECODE_BYTES: u64 = 320 * 1024 * 1024;
/// Twice the size it is shown at, for high-density screens.
const THUMB_SIDE: u32 = 640;
const MAX_THUMBS: usize = 48;

/// Cheap check by name, only to know whether it is worth trying.
pub fn looks_like_image(name: &str, size_bytes: u64) -> bool {
    size_bytes <= MAX_FILE_BYTES
        && Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| {
                ["png", "jpg", "jpeg", "webp", "gif", "bmp", "heic", "heif"]
                    .iter()
                    .any(|ok| e.eq_ignore_ascii_case(ok))
            })
}

/// Decodes `path`, shrinking it if any side is over `max_side`.
pub fn load(path: &Path, max_side: u32) -> Result<DynamicImage, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err("no es un archivo de imagen admitido".into());
    }
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut head = [0u8; 12];
    if file.read_exact(&mut head).is_ok() && &head[4..8] == b"ftyp" {
        return load_with_windows(path).map(|img| shrink(img, max_side));
    }
    file.rewind().map_err(|e| e.to_string())?;
    let mut reader = ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    if !matches!(
        reader.format(),
        Some(
            ImageFormat::Png
                | ImageFormat::Jpeg
                | ImageFormat::WebP
                | ImageFormat::Gif
                | ImageFormat::Bmp
        )
    ) {
        return Err("el contenido no es una imagen admitida".into());
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);

    let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    if decoder.total_bytes() > MAX_DECODE_BYTES {
        return Err("la imagen es demasiado grande".into());
    }
    let orientation = decoder.orientation().map_err(|e| e.to_string())?;
    let mut img = shrink(
        DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?,
        max_side,
    );
    img.apply_orientation(orientation);
    Ok(img)
}

fn shrink(img: DynamicImage, max_side: u32) -> DynamicImage {
    if img.width().max(img.height()) > max_side {
        img.thumbnail(max_side, max_side)
    } else {
        img
    }
}

/// HEIC and similar, with the decoders installed in Windows.
#[cfg(windows)]
fn load_with_windows(path: &Path) -> Result<DynamicImage, String> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICImagingFactory,
        WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };

    let decode = || -> windows::core::Result<Option<image::RgbaImage>> {
        // SAFETY: standard COM calls with owned arguments; `CopyPixels` gets a buffer of exactly
        // `stride * height` bytes, checked against the memory limit first.
        unsafe {
            // Fails harmlessly if this thread already has another mode.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let frame = factory
                .CreateDecoderFromFilename(
                    &HSTRING::from(path),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )?
                .GetFrame(0)?;
            let (mut w, mut h) = (0u32, 0u32);
            frame.GetSize(&mut w, &mut h)?;
            let bytes = u64::from(w) * u64::from(h) * 4;
            if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || bytes > MAX_DECODE_BYTES {
                return Ok(None);
            }
            let rgba = factory.CreateFormatConverter()?;
            rgba.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            let mut pixels = vec![0u8; bytes as usize];
            rgba.CopyPixels(std::ptr::null(), w * 4, &mut pixels)?;
            Ok(image::RgbaImage::from_raw(w, h, pixels))
        }
    };
    match decode() {
        Ok(Some(img)) => Ok(img.into()),
        Ok(None) => Err("la imagen es demasiado grande".into()),
        Err(e) => Err(format!("Windows no tiene instalado el lector de este formato ({e})")),
    }
}

#[cfg(not(windows))]
fn load_with_windows(_path: &Path) -> Result<DynamicImage, String> {
    Err("formato no admitido".into())
}

/// Puts the whole image in the clipboard. Slow: call it away from the UI thread.
pub fn copy_to_clipboard(path: &Path) -> Result<(), String> {
    let img = load(path, MAX_SIDE)?.into_rgba8();
    let data = arboard::ImageData {
        width: img.width() as usize,
        height: img.height() as usize,
        bytes: img.into_raw().into(),
    };
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_image(data))
        .map_err(|e| e.to_string())
}

fn to_color_image(img: DynamicImage) -> ColorImage {
    let rgba = img.into_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
}

enum Thumb {
    Loading,
    Ready(TextureHandle),
    Failed,
}

struct Decoded {
    hash: Hash,
    full: bool,
    image: Result<ColorImage, String>,
}

pub enum ThumbView {
    Loading,
    Ready(TextureHandle),
    /// Not an image that can be shown: the normal file card is used.
    None,
}

pub enum ViewerAction {
    OpenFile(Hash),
    Copy(Hash),
}

struct Viewer {
    hash: Hash,
    name: String,
    texture: Option<TextureHandle>,
    error: Option<String>,
    /// 1.0 fits the window.
    zoom: f32,
    /// Image point (0..1) at the center of the window.
    center: egui::Vec2,
}

pub struct Images {
    thumbs: HashMap<Hash, (Thumb, u64)>,
    clock: u64,
    tx: mpsc::Sender<Decoded>,
    rx: mpsc::Receiver<Decoded>,
    slots: Arc<Semaphore>,
    viewer: Option<Viewer>,
}

impl Default for Images {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            thumbs: HashMap::new(),
            clock: 0,
            tx,
            rx,
            slots: Arc::new(Semaphore::new(2)),
            viewer: None,
        }
    }
}

impl Images {
    /// Receives finished images. Call once per frame.
    pub fn poll(&mut self, ctx: &Context) {
        self.clock += 1;
        while let Ok(done) = self.rx.try_recv() {
            let name = format!("img_{}_{}", hex::encode(&done.hash[..8]), done.full);
            if done.full {
                if let Some(v) = self.viewer.as_mut().filter(|v| v.hash == done.hash) {
                    match done.image {
                        Ok(img) => {
                            v.texture = Some(ctx.load_texture(name, img, TextureOptions::LINEAR));
                        }
                        Err(e) => v.error = Some(e),
                    }
                }
            } else {
                let thumb = match done.image {
                    Ok(img) => Thumb::Ready(ctx.load_texture(name, img, TextureOptions::LINEAR)),
                    Err(e) => {
                        tracing::warn!("no thumbnail for an image: {e}");
                        Thumb::Failed
                    }
                };
                self.thumbs.insert(done.hash, (thumb, self.clock));
            }
        }
        if self.thumbs.len() > MAX_THUMBS {
            let mut ages: Vec<(u64, Hash)> = self
                .thumbs
                .iter()
                .filter(|(_, (t, _))| !matches!(t, Thumb::Loading))
                .map(|(h, (_, used))| (*used, *h))
                .collect();
            ages.sort_unstable();
            let extra = self.thumbs.len() - MAX_THUMBS;
            for (used, hash) in ages.into_iter().take(extra) {
                // Never one that is on screen now.
                if used + 2 < self.clock {
                    self.thumbs.remove(&hash);
                }
            }
        }
    }

    fn spawn(&self, rt: &tokio::runtime::Runtime, ctx: &Context, hash: Hash, path: PathBuf, full: bool) {
        let max_side = if full {
            ctx.input(|i| i.max_texture_side).min(8_192) as u32
        } else {
            THUMB_SIDE
        };
        let (tx, ctx, slots) = (self.tx.clone(), ctx.clone(), Arc::clone(&self.slots));
        rt.spawn(async move {
            let _slot = slots.acquire_owned().await;
            // A panic inside a decoder ends as a JoinError, not as a closed app.
            let image =
                tokio::task::spawn_blocking(move || load(&path, max_side).map(to_color_image))
                    .await
                    .unwrap_or_else(|_| Err("la imagen está dañada".into()));
            let _ = tx.send(Decoded { hash, full, image });
            ctx.request_repaint();
        });
    }

    pub fn thumb(
        &mut self,
        rt: &tokio::runtime::Runtime,
        ctx: &Context,
        hash: Hash,
        path: &str,
    ) -> ThumbView {
        if let Some((thumb, used)) = self.thumbs.get_mut(&hash) {
            *used = self.clock;
            return match thumb {
                Thumb::Loading => ThumbView::Loading,
                Thumb::Ready(t) => ThumbView::Ready(t.clone()),
                Thumb::Failed => ThumbView::None,
            };
        }
        self.thumbs.insert(hash, (Thumb::Loading, self.clock));
        self.spawn(rt, ctx, hash, PathBuf::from(path), false);
        ThumbView::Loading
    }

    /// Forgets a result, for example after the file was downloaded again.
    pub fn forget(&mut self, hash: &Hash) {
        self.thumbs.remove(hash);
    }

    pub fn open(&mut self, rt: &tokio::runtime::Runtime, ctx: &Context, hash: Hash, name: String, path: &str) {
        self.viewer = Some(Viewer {
            hash,
            name,
            texture: None,
            error: None,
            zoom: 1.0,
            center: vec2(0.5, 0.5),
        });
        self.spawn(rt, ctx, hash, PathBuf::from(path), true);
    }

    pub fn is_viewing(&self) -> bool {
        self.viewer.is_some()
    }

    /// Full view: wheel, pinch or double click to zoom, drag to move.
    pub fn show_viewer(&mut self, ui: &mut Ui) -> Option<ViewerAction> {
        let v = self.viewer.as_mut()?;
        let mut close = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let mut action = None;
        let c = Colors::get(ui.ctx());

        ui.horizontal(|ui| {
            if icon_button(ui, Icon::Back, "Volver al chat").clicked() {
                close = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Abrir archivo").clicked() {
                    action = Some(ViewerAction::OpenFile(v.hash));
                }
                if ui.button("Copiar imagen").clicked() {
                    action = Some(ViewerAction::Copy(v.hash));
                }
                if ui
                    .add_enabled(v.zoom != 1.0, egui::Button::new(format!("{:.0} %", v.zoom * 100.0)))
                    .on_hover_text("Volver a ver la imagen completa")
                    .clicked()
                {
                    v.zoom = 1.0;
                    v.center = vec2(0.5, 0.5);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(&v.name).strong()).truncate());
                });
            });
        });
        ui.add_space(6.0);

        let (area, response) =
            ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        ui.painter().rect_filled(area, 8.0, c.code);
        if let Some(tex) = &v.texture {
            let natural = tex.size_vec2() / ui.ctx().pixels_per_point();
            let fit = (area.size() / natural).min_elem().min(1.0);
            let max_zoom = (8.0 / fit).max(4.0);
            let base = natural * fit;

            let pointer = response.hover_pos().unwrap_or(area.center());
            let mut target = v.zoom;
            if response.hovered() {
                let (pinch, wheel) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta.y));
                target *= pinch * (wheel * 0.004).exp();
            }
            if response.double_clicked() {
                target = if v.zoom > 1.0 { 1.0 } else { 2.5 };
            }
            target = target.clamp(1.0, max_zoom);
            if target != v.zoom {
                // The point under the pointer stays under the pointer.
                let offset = pointer - area.center();
                v.center += offset / (base * v.zoom) - offset / (base * target);
                v.zoom = target;
            }
            let size = base * v.zoom;
            v.center -= response.drag_delta() / size;
            for d in 0..2 {
                let half = (area.size()[d] / size[d] / 2.0).min(0.5);
                v.center[d] = v.center[d].clamp(half, 1.0 - half);
            }
            let min = area.center() - v.center * size;
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter().with_clip_rect(area).image(
                tex.id(),
                Rect::from_min_size(min, size),
                uv,
                egui::Color32::WHITE,
            );
            if v.zoom > 1.0 {
                response.on_hover_cursor(egui::CursorIcon::Grab);
            }
        } else {
            let text = match &v.error {
                Some(e) => format!("No se pudo mostrar la imagen: {e}"),
                None => "Abriendo imagen…".into(),
            };
            ui.painter().text(
                area.center(),
                egui::Align2::CENTER_CENTER,
                text,
                egui::FontId::proportional(15.0),
                c.ink,
            );
        }
        if close {
            self.viewer = None;
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_common_formats_by_content_and_shrinks() {
        let dir = tempfile::TempDir::new().unwrap();
        let img = DynamicImage::new_rgb8(1000, 500);
        for (name, format) in [("a.png", ImageFormat::Png), ("b.jpg", ImageFormat::Jpeg),
            ("c.webp", ImageFormat::WebP),
            ("d.gif", ImageFormat::Gif),
            ("e.bmp", ImageFormat::Bmp),
        ] {
            let path = dir.path().join(name);
            img.save_with_format(&path, format).unwrap();
            let small = load(&path, 200).unwrap();
            assert_eq!((small.width(), small.height()), (200, 100));
            assert_eq!(load(&path, 4_000).unwrap().width(), 1000);
        }
    }

    #[test]
    fn rejects_other_content_whatever_its_name() {
        let dir = tempfile::TempDir::new().unwrap();
        for (name, bytes) in [
            ("falso.png", &b"MZ\x90\x00 programa"[..]),
            ("gif.png", &b"GIF89a\x01\x00\x01\x00\x00\x00\x00"[..]),
            ("cortado.png", &b"\x89PNG\r\n\x1a\n\x00\x00"[..]),
            ("vacio.jpg", &b""[..]),
            ("falso.heic", &b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00"[..]),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, bytes).unwrap();
            assert!(load(&path, 100).is_err(), "{name}");
        }
        assert!(load(dir.path(), 100).is_err());
    }

    #[test]
    fn rejects_huge_dimensions_before_reserving_memory() {
        // A valid PNG header that announces 60000x60000 pixels.
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png.extend(60_000u32.to_be_bytes());
        png.extend(60_000u32.to_be_bytes());
        png.extend([8, 6, 0, 0, 0]);
        png.extend([0, 0, 0, 0]);
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("bomba.png");
        fs::write(&path, png).unwrap();
        assert!(load(&path, 100).is_err());
    }

    #[test]
    fn name_filter() {
        assert!(looks_like_image("Foto.JPG", 10));
        assert!(!looks_like_image("foto.svg", 10));
        assert!(!looks_like_image("foto.png", MAX_FILE_BYTES + 1));
    }
}
