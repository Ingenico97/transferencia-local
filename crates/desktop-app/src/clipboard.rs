use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use core_storage::{now_unix_ms, MAX_CLIPBOARD_IMAGE_PIXELS};
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use thiserror::Error;
use tracing::{debug, warn};
use uuid::Uuid;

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

/// Format a deterministic, readable capture name `captura_<YYYYMMDD_HHMMSS>.png` from Unix ms.
pub fn format_capture_filename(unix_ms: u64) -> String {
    let total_secs = unix_ms / 1_000;
    let secs_of_day = total_secs % 86_400;
    let days = (total_secs / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    format!("captura_{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}.png")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01 -> (year, month, day) UTC).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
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

/// Read either an image (encoded as temp PNG in `staging_dir`) or text from the system clipboard.
pub fn read_clipboard_content(staging_dir: &Path) -> Result<ClipboardContent, ClipboardError> {
    let mut clipboard =
        arboard::Clipboard::new().map_err(|e| ClipboardError::Access(e.to_string()))?;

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

/// Check specifically for an image on the system clipboard (used when handling `Ctrl+V` so
/// plain text paste continues to be handled natively by `egui::TextEdit`).
pub fn read_clipboard_image_only(
    staging_dir: &Path,
) -> Result<Option<PreparedClipboardImage>, ClipboardError> {
    let mut clipboard =
        arboard::Clipboard::new().map_err(|e| ClipboardError::Access(e.to_string()))?;

    match clipboard.get_image() {
        Ok(img) => {
            let prepared =
                encode_rgba_to_staging_png(staging_dir, img.width, img.height, img.bytes.as_ref())?;
            Ok(Some(prepared))
        }
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(err) => {
            debug!("clipboard get_image ignored: {err}");
            Ok(None)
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
    fn capture_filename_formats_utc_date() {
        // 2026-12-22 17:35:02 UTC
        assert_eq!(
            format_capture_filename(0),
            "captura_19700101_000000.png"
        );
    }
}
