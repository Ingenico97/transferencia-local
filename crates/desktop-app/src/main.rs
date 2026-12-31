#![cfg_attr(
    all(not(debug_assertions), not(test)),
    windows_subsystem = "windows"
)]

mod app;
mod background;
mod bridge;
mod chat_view;
mod clipboard;
mod deletion;
mod delivery;
mod dialogs;
mod icons;
mod images;
mod links;
mod local_time;
mod markdown;
mod notify;
mod pairing_ui;
mod private_file;
mod relay;
mod relay_audit;
mod screenshot;
mod search;
mod selection;
mod settings;
mod settings_panel;
mod single_instance;
mod sink;
mod theme;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use core_storage::{sanitize_display_name, DEFAULT_SYNC_PORT};
use core_sync::{BlobSink, EngineConfig, LocalChatEngine};
use tracing::{info, warn};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

use crate::app::TransferenciaApp;
use crate::sink::DesktopBlobSink;

/// Maximum size of the active log file (`5 MiB`) before rotating to `local_chat.log.1`.
const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024;
const APP_DATA_DIR_NAME: &str = "TransferenciaLocal";
const LOG_FILE_NAME: &str = "local_chat.log";
const WINDOW_TITLE: &str = "Transferencia Local";
const INSTANCE_NAME: &str = "TransferenciaLocal-instance";

/// Thread-safe rotating & redacting file writer (`max_bytes` + 1 rotated `.1` backup).
#[derive(Clone)]
struct RotatingRedactingWriter {
    inner: Arc<Mutex<RotatingFileState>>,
}

struct RotatingFileState {
    path: PathBuf,
    backup_path: PathBuf,
    max_bytes: u64,
    current_size: u64,
    file: Option<File>,
}

impl RotatingRedactingWriter {
    fn new(log_path: PathBuf, max_bytes: u64) -> io::Result<Self> {
        if let Some(parent) = log_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let backup_path = PathBuf::from(format!("{}.1", log_path.display()));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;
        let current_size = file.metadata().map(|m| m.len()).unwrap_or(0);

        Ok(Self {
            inner: Arc::new(Mutex::new(RotatingFileState {
                path: log_path,
                backup_path,
                max_bytes: max_bytes.max(1024),
                current_size,
                file: Some(file),
            })),
        })
    }

    fn write_redacted(&self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        let safe = redact_log_text(&text);
        let safe_bytes = safe.as_bytes();

        let mut guard = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("log writer mutex poisoned"))?;

        if guard.current_size.saturating_add(safe_bytes.len() as u64) > guard.max_bytes {
            guard.rotate()?;
        }

        if let Some(ref mut file) = guard.file {
            file.write_all(safe_bytes)?;
            guard.current_size = guard.current_size.saturating_add(safe_bytes.len() as u64);
        }
        Ok(buf.len())
    }

    fn flush_inner(&self) -> io::Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("log writer mutex poisoned"))?;
        if let Some(ref mut file) = guard.file {
            file.flush()?;
        }
        Ok(())
    }
}

impl RotatingFileState {
    fn rotate(&mut self) -> io::Result<()> {
        if let Some(mut old_file) = self.file.take() {
            let _ = old_file.flush();
            drop(old_file);
        }
        if self.backup_path.exists() {
            let _ = fs::remove_file(&self.backup_path);
        }
        if self.path.exists() {
            let _ = fs::rename(&self.path, &self.backup_path);
        }
        let fresh = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        self.current_size = 0;
        self.file = Some(fresh);
        Ok(())
    }
}

struct RotatingLogHandle {
    writer: RotatingRedactingWriter,
}

impl Write for RotatingLogHandle {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writer.write_redacted(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush_inner()
    }
}

impl<'a> MakeWriter<'a> for RotatingRedactingWriter {
    type Writer = RotatingLogHandle;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingLogHandle {
            writer: self.clone(),
        }
    }
}

/// Defensively redact pairing and bridge tokens, manual codes, private key fields, and message contents
/// from any log line written to disk.
pub fn redact_log_text(input: &str) -> String {
    let mut out = input.to_string();
    for key in [
        "tok=",
        "manual_code=",
        "identity_key_pkcs8=",
        "key_pkcs8=",
        "hmac_proof=",
        "proof=",
        "content=",
        "bridge_token=",
        // As `{:?}` writes them.
        "tok: ",
        "manual_code: ",
        "bridge_token: ",
        "content: ",
        "authorization:",
        "bearer ",
    ] {
        out = redact_key_value_token(&out, key);
    }
    out
}

fn redact_key_value_token(input: &str, key: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(pos) = rest.to_ascii_lowercase().find(key) {
        let written = pos + key.len();
        result.push_str(&rest[..written]);
        result.push_str("<redacted>");

        let after_key = rest[written..].trim_start_matches([' ', '\t']);
        // The scheme and the token are separate words.
        if key == "authorization:" {
            rest = &after_key[after_key.find(['\r', '\n']).unwrap_or(after_key.len())..];
            continue;
        }
        let end = if after_key.starts_with('"') {
            // Skip quoted string value
            let mut chars = after_key.char_indices().skip(1);
            let mut escaped = false;
            let mut close_idx = after_key.len();
            for (idx, ch) in &mut chars {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    close_idx = idx + 1;
                    break;
                }
            }
            close_idx
        } else {
            after_key
                .find(|c: char| c.is_whitespace() || matches!(c, '&' | ',' | ';' | ')' | ']' | '}'))
                .unwrap_or(after_key.len())
        };
        rest = &after_key[end..];
    }

    result.push_str(rest);
    result
}

/// Debug builds only: with `TRANSFERENCIA_DEV_DIR` the app uses that folder for everything and stays
/// off the local network unless `TRANSFERENCIA_DEV_NETWORK` is set too, to try it without touching the
/// real chat.
pub(crate) fn dev_data_dir() -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        std::env::var_os("TRANSFERENCIA_DEV_DIR").map(PathBuf::from)
    } else {
        None
    }
}

/// Resolve `%LOCALAPPDATA%\TransferenciaLocal` (or sensible profile fallback).
fn resolve_app_data_dir() -> PathBuf {
    if let Some(dir) = dev_data_dir() {
        return dir;
    }
    if let Some(local_app_data) = dirs::data_local_dir() {
        return local_app_data.join(APP_DATA_DIR_NAME);
    }
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(profile).join(APP_DATA_DIR_NAME);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DATA_DIR_NAME)
}

fn default_device_display_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "PC Windows".to_string());
    sanitize_display_name(&raw)
}

fn init_logging(logs_dir: &Path) {
    let log_path = logs_dir.join(LOG_FILE_NAME);
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,mdns_sd=warn,quinn=warn,eframe=warn,wgpu=warn"));

    match RotatingRedactingWriter::new(log_path, MAX_LOG_FILE_BYTES) {
        Ok(writer) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_ansi(false)
                .with_writer(writer)
                .try_init();
        }
        Err(_) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .try_init();
        }
    }
}

pub(crate) const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

fn load_app_icon() -> Option<Arc<egui::IconData>> {
    match eframe::icon_data::from_png_bytes(APP_ICON_PNG) {
        Ok(icon) => Some(Arc::new(icon)),
        Err(e) => {
            warn!("failed to decode embedded app icon: {e}");
            None
        }
    }
}

fn main() -> eframe::Result<()> {
    // Before touching logs or the database, which belong to the instance already running.
    let Some(_instance) = single_instance::acquire(if dev_data_dir().is_some() {
        "TransferenciaLocal-dev"
    } else {
        INSTANCE_NAME
    }) else {
        single_instance::show_already_open(WINDOW_TITLE);
        return Ok(());
    };

    let app_data_dir = resolve_app_data_dir();
    let staging_dir = app_data_dir.join("staging");
    let logs_dir = app_data_dir.join("logs");

    init_logging(&logs_dir);
    info!(
        "Starting Transferencia Local desktop (default sync UDP port {})",
        DEFAULT_SYNC_PORT
    );

    let rt = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("localchat-tokio")
            .build()
            .expect("failed to build Tokio multi-thread runtime"),
    );

    let default_sink = match dev_data_dir() {
        Some(dir) => DesktopBlobSink::with_inbox_dir(dir.join("recibidos"), false),
        None => DesktopBlobSink::new(),
    };
    let sink = match default_sink {
        Ok(s) => Arc::new(s),
        Err(e) => {
            warn!("failed to resolve default inbox dir ({e}); falling back to app data inbox");
            let fallback_inbox = app_data_dir.join(sink::INBOX_FOLDER_NAME);
            Arc::new(
                DesktopBlobSink::with_inbox_dir(fallback_inbox, true)
                    .expect("failed to initialize fallback inbox directory"),
            )
        }
    };

    let settings = settings::SettingsStore::load(&app_data_dir);
    // An unplugged drive must not keep the app from opening: the default folder is used meanwhile.
    let inbox_problem = settings.current.inbox.as_ref().and_then(|dir| {
        sink.set_inbox_dir(dir, &app_data_dir).err().map(|e| {
            warn!("chosen inbox folder not available: {e}");
            format!(
                "No se puede usar la carpeta {}. Por ahora lo recibido se guarda en {}.",
                dir.display(),
                sink.inbox_dir().display()
            )
        })
    });
    clipboard::cleanup_old_captures(&staging_dir);

    let display_name = default_device_display_name();
    let config = EngineConfig::new(app_data_dir, staging_dir, display_name);
    let sink_dyn: Arc<dyn BlobSink> = Arc::clone(&sink) as Arc<dyn BlobSink>;
    let engine_result = LocalChatEngine::new(config.clone(), sink_dyn);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(WINDOW_TITLE)
        .with_inner_size([960.0, 680.0])
        .with_min_inner_size([640.0, 480.0]);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        WINDOW_TITLE,
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(TransferenciaApp::new(
                cc,
                Arc::clone(&rt),
                config,
                sink,
                settings,
                inbox_problem,
                engine_result,
            )))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn log_redaction_strips_tokens_codes_keys_and_contents() {
        let sample = "pair uri localchat-pair://v1?fp=abcd&tok=SECRET_TOKEN_22CHARS&addr=192.168.1.5:50000 manual_code=ABCD2345 content=\"hola secreto\" identity_key_pkcs8=deadbeef";
        let redacted = redact_log_text(sample);
        assert!(!redacted.contains("SECRET_TOKEN_22CHARS"));
        assert!(!redacted.contains("ABCD2345"));
        assert!(!redacted.contains("hola secreto"));
        assert!(!redacted.contains("deadbeef"));
        assert!(redacted.contains("tok=<redacted>"));
        assert!(redacted.contains("manual_code=<redacted>"));
        assert!(redacted.contains("content=<redacted>"));
        assert!(redacted.contains("identity_key_pkcs8=<redacted>"));
        assert!(redacted.contains("addr=192.168.1.5:50000"));
    }

    #[test]
    fn log_redaction_survives_other_spellings() {
        for line in [
            "Authorization: BEARER  0123abcd",
            "authorization:Basic x 0123abcd",
            "header BEARER 0123abcd fin",
            "Bearer   0123abcd",
            "ParsedQrUri { tok: \"0123abcd\" }",
            "Text { content: \"0123 abcd\" }",
        ] {
            let redacted = redact_log_text(line);
            assert!(!redacted.contains("0123") && !redacted.contains("abcd"), "{redacted}");
        }
        assert_eq!(redact_log_text("authorization: x\nsigue"), "authorization:<redacted>\nsigue");
    }

    #[test]
    fn log_redaction_strips_the_bridge_token() {
        let token = "0123456789abcdef".repeat(4);
        for line in [
            format!("Authorization: Bearer {token}"),
            format!("authorization: bearer {token} fin"),
            format!("headers={{\"authorization\": \"Bearer {token}\"}}"),
            format!("bridge_token={token}"),
            format!("bridge_token=\"{token}\""),
        ] {
            let redacted = redact_log_text(&line);
            assert!(!redacted.contains("0123"), "{redacted}");
            assert!(redacted.contains("<redacted>"));
        }
    }

    #[test]
    fn rotating_writer_rotates_to_single_backup_when_cap_exceeded() {
        let tmp = TempDir::new().expect("temp dir");
        let log_path = tmp.path().join("local_chat.log");
        let backup_path = tmp.path().join("local_chat.log.1");

        // Minimum cap enforced is 1024 bytes.
        let writer = RotatingRedactingWriter::new(log_path.clone(), 1024).expect("writer");
        let chunk = "x".repeat(600);
        writer.write_redacted(chunk.as_bytes()).expect("write 1");
        assert!(!backup_path.exists());

        // Second 600-byte write exceeds 1024 and must rotate first file to .1
        writer.write_redacted(chunk.as_bytes()).expect("write 2");
        writer.flush_inner().expect("flush");
        assert!(backup_path.exists());
        assert_eq!(fs::metadata(&backup_path).unwrap().len(), 600);
        assert_eq!(fs::metadata(&log_path).unwrap().len(), 600);
    }

    #[test]
    fn embedded_app_icon_decodes_to_256x256_rgba() {
        let icon = eframe::icon_data::from_png_bytes(APP_ICON_PNG).expect("valid PNG icon");
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    }
}
