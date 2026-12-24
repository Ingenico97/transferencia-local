use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use core_storage::{now_unix_ms, MAX_CLIPBOARD_IMAGE_PIXELS};
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use thiserror::Error;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::local_time::local_time;

/// Errors that can occur when reading or encoding clipboard content.
#[derive(Debug, Error)]
pub enum ClipboardError {
    #[error("No se pudo acceder al portapapeles: {0}")]
    Access(String),
    #[error("La imagen del portapapeles tiene dimensiones inválidas ({width}×{height})")]
    InvalidDimensions { width: usize, height: usize },
    #[error("La imagen del portapapeles supera el límite máximo de 64 MP ({pixels} píxeles)")]
    ImageTooLarge { pixels: u64 },
    #[error("Los datos RGBA del portapapeles no coinciden con sus dimensiones")]
    BufferLengthMismatch,
    #[error("Error al codificar la imagen PNG: {0}")]
    Encode(String),
    #[error("Error de E/S al guardar la captura temporal: {0}")]
    Io(#[from] std::io::Error),
}

/// Prepared clipboard image written as PNG inside `staging_dir` (`clip_<uuid>.png`).
#[derive(Debug, Clone)]
pub struct PreparedClipboardImage {
    pub temp_path: PathBuf,
    pub original_name: String,
    pub width: u32,
    pub height: u32,
}

/// Result of reading the system clipboard.
#[derive(Debug, Clone)]
pub enum ClipboardContent {
    /// Copied in File Explorer.
    Files(Vec<PathBuf>),
    Image(PreparedClipboardImage),
    Text(String),
    Empty,
}

/// Validate clipboard image dimensions against `MAX_CLIPBOARD_IMAGE_PIXELS` (64 MP) using
/// checked multiplication before allocating or encoding PNG bytes.
pub fn validate_clipboard_image_dimensions(
    width: usize,
    height: usize,
) -> Result<(u32, u32, u64), ClipboardError> {
    if width == 0 || height == 0 {
        return Err(ClipboardError::InvalidDimensions { width, height });
    }
    let w_u32 =
        u32::try_from(width).map_err(|_| ClipboardError::InvalidDimensions { width, height })?;
    let h_u32 =
        u32::try_from(height).map_err(|_| ClipboardError::InvalidDimensions { width, height })?;

    let pixels = (w_u32 as u64)
        .checked_mul(h_u32 as u64)
        .ok_or(ClipboardError::ImageTooLarge { pixels: u64::MAX })?;

    if pixels > MAX_CLIPBOARD_IMAGE_PIXELS {
        return Err(ClipboardError::ImageTooLarge { pixels });
    }

    Ok((w_u32, h_u32, pixels))
}

/// Readable capture name `captura_<AAAAMMDD_HHMMSS>.png` in local time.
pub fn format_capture_filename(unix_ms: u64) -> String {
    let t = local_time(unix_ms);
    format!(
        "captura_{:04}{:02}{:02}_{:02}{:02}{:02}.png",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    )
}

/// Encode raw RGBA8 bytes from the clipboard into `staging_dir/clip_<uuid>.png` after enforcing
/// the 64 MP pixel limit.
pub fn encode_rgba_to_staging_png(
    staging_dir: &Path,
    width: usize,
    height: usize,
    rgba_bytes: &[u8],
) -> Result<PreparedClipboardImage, ClipboardError> {
    let (w_u32, h_u32, pixels) = validate_clipboard_image_dimensions(width, height)?;
    let expected_len = pixels
        .checked_mul(4)
        .ok_or(ClipboardError::BufferLengthMismatch)?;
    if rgba_bytes.len() as u64 != expected_len {
        return Err(ClipboardError::BufferLengthMismatch);
    }

    fs::create_dir_all(staging_dir)?;
    let file_id = Uuid::now_v7().simple().to_string();
    let temp_path = staging_dir.join(format!("clip_{file_id}.png"));

    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)?;
    let mut writer = BufWriter::new(file);

    let encode_result = (|| -> Result<(), ClipboardError> {
        let encoder = PngEncoder::new(&mut writer);
        encoder
            .write_image(rgba_bytes, w_u32, h_u32, ExtendedColorType::Rgba8)
            .map_err(|e| ClipboardError::Encode(e.to_string()))?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        Ok(())
    })();

    if let Err(err) = encode_result {
        drop(writer);
        cleanup_clipboard_temp(&temp_path);
        return Err(err);
    }

    let original_name = format_capture_filename(now_unix_ms());
    Ok(PreparedClipboardImage {
        temp_path,
        original_name,
        width: w_u32,
        height: h_u32,
    })
}

/// Copy something secret without leaving it in the Windows clipboard history or its cloud copy.
pub fn copy_secret(text: &str) -> Result<(), arboard::Error> {
    let mut clipboard = arboard::Clipboard::new()?;
    let set = clipboard.set();
    #[cfg(windows)]
    let set = {
        use arboard::SetExtWindows;
        set.exclude_from_history().exclude_from_cloud()
    };
    set.text(text)
}

fn read_files(clipboard: &mut arboard::Clipboard) -> Option<Vec<PathBuf>> {
    clipboard
        .get()
        .file_list()
        .ok()
        .filter(|files| !files.is_empty())
}

/// Read files, an image (encoded as temp PNG in `staging_dir`) or text from the system clipboard.
pub fn read_clipboard_content(staging_dir: &Path) -> Result<ClipboardContent, ClipboardError> {
    let mut clipboard =
        arboard::Clipboard::new().map_err(|e| ClipboardError::Access(e.to_string()))?;

    if let Some(files) = read_files(&mut clipboard) {
        return Ok(ClipboardContent::Files(files));
    }
    // Word and Excel copy a picture of the text next to it: the text is what people expect.
    if let Ok(text) = clipboard.get_text() {
        if !text.trim().is_empty() {
            return Ok(ClipboardContent::Text(text));
        }
    }

    match clipboard.get_image() {
        Ok(img) => {
            let prepared =
                encode_rgba_to_staging_png(staging_dir, img.width, img.height, img.bytes.as_ref())?;
            return Ok(ClipboardContent::Image(prepared));
        }
        Err(arboard::Error::ContentNotAvailable) => {}
        Err(err) => {
            debug!("clipboard image not available: {err}");
        }
    }

    match clipboard.get_text() {
        Ok(text) if !text.trim().is_empty() => Ok(ClipboardContent::Text(text)),
        Ok(_) | Err(arboard::Error::ContentNotAvailable) => Ok(ClipboardContent::Empty),
        Err(err) => Err(ClipboardError::Access(err.to_string())),
    }
}

/// What `Ctrl+V` has to add to what the text field already pasted by itself: files and images.
pub fn read_clipboard_beyond_text(staging_dir: &Path) -> Result<ClipboardContent, ClipboardError> {
    match read_clipboard_content(staging_dir)? {
        ClipboardContent::Text(_) => Ok(ClipboardContent::Empty),
        other => Ok(other),
    }
}

/// Captures left behind if the program closed before they were sent.
pub fn cleanup_old_captures(staging_dir: &Path) {
    let Ok(entries) = fs::read_dir(staging_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("clip_") && name.ends_with(".png") {
            cleanup_clipboard_temp(&entry.path());
        }
    }
}

/// Remove a temporary clipboard PNG file from `staging_dir` after sending/publishing completes.
pub fn cleanup_clipboard_temp(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!("failed to clean up temp clipboard file: {e}"),
    }
}

/// Detects `Ctrl+V` by the physical state of the keys. egui swallows the shortcut and reports
/// nothing when the clipboard has no text, which is exactly the case of a screenshot.
#[derive(Default)]
pub struct PasteShortcut {
    was_down: bool,
}

impl PasteShortcut {
    /// `held`: both keys are down now. `released`: a V release with Ctrl arrived this frame, which
    /// covers a press so short that no frame saw it. Returns `true` once per press.
    pub fn update(&mut self, held: bool, released: bool) -> bool {
        let fire = !self.was_down && (held || released);
        self.was_down = held;
        fire
    }
}

#[cfg(windows)]
pub fn is_ctrl_v_held() -> bool {
    const VK_CONTROL: i32 = 0x11;
    const VK_MENU: i32 = 0x12;
    const VK_V: i32 = 0x56;

    #[link(name = "user32")]
    extern "system" {
        fn GetAsyncKeyState(key: i32) -> i16;
    }

    // SAFETY: GetAsyncKeyState takes a plain virtual-key code and has no memory requirements.
    let down = |key| unsafe { GetAsyncKeyState(key) } < 0;
    // AltGr is reported as Ctrl+Alt.
    down(VK_CONTROL) && down(VK_V) && !down(VK_MENU)
}

#[cfg(not(windows))]
pub fn is_ctrl_v_held() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn dimension_cap_allows_exact_64mp_and_rejects_above() {
        // 8192 * 8192 = 67_108_864 == MAX_CLIPBOARD_IMAGE_PIXELS
        let (w, h, px) = validate_clipboard_image_dimensions(8192, 8192).expect("exact 64 MP ok");
        assert_eq!((w, h, px), (8192, 8192, MAX_CLIPBOARD_IMAGE_PIXELS));

        // 8193 * 8192 > 64 MP
        let err = validate_clipboard_image_dimensions(8193, 8192)
            .expect_err("exceeding 64 MP must fail");
        assert!(matches!(err, ClipboardError::ImageTooLarge { .. }));

        // Overflow / huge dimensions
        let err_ovf = validate_clipboard_image_dimensions(usize::MAX, 2)
            .expect_err("overflow dimensions must fail");
        assert!(matches!(
            err_ovf,
            ClipboardError::InvalidDimensions { .. } | ClipboardError::ImageTooLarge { .. }
        ));

        // Zero dimensions rejected
        let err_zero = validate_clipboard_image_dimensions(0, 100).expect_err("zero width");
        assert!(matches!(err_zero, ClipboardError::InvalidDimensions { .. }));
    }

    #[test]
    fn encode_rgba_writes_valid_png_and_cleanup_deletes_it() {
        let staging = TempDir::new().expect("staging");
        // 2x2 solid RGBA image
        let rgba = vec![255u8; 2 * 2 * 4];
        let prepared = encode_rgba_to_staging_png(staging.path(), 2, 2, &rgba)
            .expect("encode 2x2 png");
        assert!(prepared.temp_path.exists());
        assert!(prepared
            .temp_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap()
            .starts_with("clip_"));
        assert!(prepared.original_name.starts_with("captura_"));
        assert!(prepared.original_name.ends_with(".png"));

        // Verify PNG magic signature
        let bytes = fs::read(&prepared.temp_path).expect("read png");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");

        cleanup_clipboard_temp(&prepared.temp_path);
        assert!(!prepared.temp_path.exists());
        // Cleanup is idempotent
        cleanup_clipboard_temp(&prepared.temp_path);
    }

    #[test]
    fn encode_rgba_rejects_mismatched_buffer() {
        let staging = TempDir::new().expect("staging");
        let err = encode_rgba_to_staging_png(staging.path(), 2, 2, &[0u8; 8])
            .expect_err("short buffer");
        assert!(matches!(err, ClipboardError::BufferLengthMismatch));
    }

    #[test]
    fn capture_filename_uses_local_time() {
        let ms = 1_766_424_902_000;
        let t = local_time(ms);
        let name = format_capture_filename(ms);
        assert!(name.starts_with(&format!("captura_{:04}{:02}{:02}_", t.year, t.month, t.day)));
        assert!(name.ends_with(&format!("{:02}{:02}.png", t.minute, t.second)));
    }

    #[test]
    fn ctrl_v_fires_once_per_press() {
        let mut shortcut = PasteShortcut::default();
        assert!(!shortcut.update(false, false));
        assert!(shortcut.update(true, false));
        assert!(!shortcut.update(true, false), "key repeat");
        assert!(!shortcut.update(false, true), "release of the same press");
        assert!(shortcut.update(true, false), "second press");
        assert!(!shortcut.update(false, false));
        assert!(shortcut.update(false, true), "press too short to be seen held");
    }
}
