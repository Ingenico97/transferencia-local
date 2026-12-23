use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use core_storage::{
    hash_file, now_unix_ms, sanitize_filename, sanitize_mime_type, AttachmentMeta, BlobState,
    DeviceId, LocalBlobEntry, MessageBody, MessageRecord, StorageError, DB_SCHEMA_VERSION,
    MAX_TEXT_MESSAGE_BYTES,
};
use core_sync::{
    BlobSink, EngineConfig, EngineEvent, LocalChatEngine, LocalInfo, PairingPayload, PeerInfo,
    SinkError, SyncError,
};
use egui::{Color32, Context, Id, Key, Modifiers, RichText, Ui, Vec2};
use tracing::{info, warn};

use crate::clipboard::{
    cleanup_clipboard_temp, is_ctrl_v_held, read_clipboard_content, read_clipboard_image_only,
    ClipboardContent, PasteShortcut, PreparedClipboardImage,
};
use crate::local_time::format_timestamp;
use crate::links::{extract_segments, open_validated_url, TextSegment};
use crate::pairing_ui::{
    render_pairing_window, render_sas_modal, PairingUiAction, PairingUiState,
    PendingSasConfirmation,
};
use crate::sink::{
    open_inbox_folder, open_received_file, validate_source_file_meta, DesktopBlobSink,
    OpenFileOutcome,
};

const INITIAL_PAGE_LIMIT: usize = 100;

/// User-facing startup failure classification (never panics on schema mismatch or corruption).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupErrorKind {
    SchemaMismatch {
        found: u32,
        expected: u32,
        db_path: PathBuf,
    },
    /// Another instance (for example an older version) is using the database.
    AlreadyOpen,
    CorruptedDatabase {
        db_path: PathBuf,
        detail: String,
    },
    Other {
        detail: String,
    },
}

/// Classify a `SyncError` from `LocalChatEngine::new` into a structured UI recovery state.
pub fn classify_startup_error(err: &SyncError, db_path: PathBuf) -> StartupErrorKind {
    match err {
        SyncError::Storage(e) if e.is_database_already_open() => StartupErrorKind::AlreadyOpen,
        SyncError::Storage(StorageError::SchemaMismatch { found, expected }) => {
            StartupErrorKind::SchemaMismatch {
                found: *found,
                expected: *expected,
                db_path,
            }
        }
        SyncError::Storage(StorageError::Redb(e)) => StartupErrorKind::CorruptedDatabase {
            db_path,
            detail: e.to_string(),
        },
        SyncError::Storage(StorageError::Codec(msg)) => StartupErrorKind::CorruptedDatabase {
            db_path,
            detail: msg.clone(),
        },
        other => StartupErrorKind::Other {
            detail: other.to_string(),
        },
    }
}

/// Move a corrupted `local_chat.redb` file aside to `local_chat.redb.corrupt.<timestamp>.bak`
/// so user data is backed up before re-initializing identity.
pub fn backup_corrupted_database(db_path: &Path) -> std::io::Result<PathBuf> {
    let ts = now_unix_ms() / 1_000;
    let file_name = db_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("local_chat.redb");
    let parent = db_path.parent().unwrap_or_else(|| Path::new("."));

    for attempt in 0u32..100 {
        let backup_name = if attempt == 0 {
            format!("{file_name}.corrupt.{ts}.bak")
        } else {
            format!("{file_name}.corrupt.{ts}_{attempt}.bak")
        };
        let backup_path = parent.join(backup_name);
        if !backup_path.exists() {
            fs::rename(db_path, &backup_path)?;
            return Ok(backup_path);
        }
    }

    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "No se pudo reservar un nombre de respaldo único para la base dañada",
    ))
}

/// UI-level attachment transfer/availability state keyed by `blake3`.
#[derive(Debug, Clone)]
enum BlobUiState {
    Available {
        local_locator: String,
    },
    Partial {
        received_bytes: u64,
        total_bytes: u64,
    },
    Pending,
    UnavailableAtSource,
    SourceChanged,
    MissingLocally,
}

impl BlobUiState {
    fn from_entry(entry: Option<&LocalBlobEntry>, total_bytes: u64) -> Self {
        match entry {
            Some(e) => match &e.state {
                BlobState::Available => Self::Available {
                    local_locator: e.local_locator.clone(),
                },
                BlobState::Partial { received_bytes, .. } => Self::Partial {
                    received_bytes: *received_bytes,
                    total_bytes: e.size_bytes.max(total_bytes),
                },
                BlobState::UnavailableAtSource => Self::UnavailableAtSource,
                BlobState::SourceChanged => Self::SourceChanged,
            },
            None => Self::Pending,
        }
    }
}

/// Banner severity displayed in the main chat view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BannerKind {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
struct UiBanner {
    kind: BannerKind,
    text: String,
}

/// Notifications forwarded from Tokio background tasks to the `egui` UI thread.
enum UiNotification {
    Engine(EngineEvent),
    InitialLoaded {
        messages: Vec<(MessageRecord, Option<LocalBlobEntry>)>,
        peers: Vec<PeerInfo>,
        has_more_older: bool,
    },
    OlderLoaded {
        messages: Vec<(MessageRecord, Option<LocalBlobEntry>)>,
        has_more_older: bool,
    },
    OlderLoadFailed(String),
    PeersRefreshed(Vec<PeerInfo>),
    LocalInfoUpdated(LocalInfo),
    PairingStarted(Result<PairingPayload, String>),
    ManualPairStarted(Result<String, String>),
    PeerRevoked(Result<DeviceId, String>),
    ClipboardTextPasted(String),
    Banner(BannerKind, String),
}

/// Active running application state once `LocalChatEngine` opened cleanly.
struct RunningApp {
    engine: LocalChatEngine,
    sink: Arc<DesktopBlobSink>,
    staging_dir: PathBuf,
    local_info: LocalInfo,
    peers: Vec<PeerInfo>,
    messages: Vec<MessageRecord>,
    blobs: HashMap<[u8; 32], BlobUiState>,
    /// Why the last download attempt failed, until it moves forward again.
    blob_errors: HashMap<[u8; 32], String>,
    paste_shortcut: PasteShortcut,
    has_more_older: bool,
    loading_older: bool,
    active_transfers: u32,
    draft_text: String,
    banner: Option<UiBanner>,
    fallback_warning: bool,
    pairing_ui: PairingUiState,
    ui_tx: mpsc::Sender<UiNotification>,
    ui_rx: mpsc::Receiver<UiNotification>,
    egui_ctx: Context,
    scroll_to_bottom_pending: bool,
}

/// Recovery state rendered when `LocalChatEngine::new` fails on startup.
struct StartupErrorState {
    kind: StartupErrorKind,
    config: EngineConfig,
    sink: Arc<DesktopBlobSink>,
    recovery_error: Option<String>,
}

enum AppMode {
    Running(Box<RunningApp>),
    StartupError(Box<StartupErrorState>),
}

/// Main native Windows `eframe::App` for **Transferencia Local**.
pub struct TransferenciaApp {
    rt: Arc<tokio::runtime::Runtime>,
    mode: AppMode,
}

impl TransferenciaApp {
    /// Initialize the application from either a live `LocalChatEngine` or a captured startup
    /// error (`SchemaMismatch`, DB corruption, or I/O error).
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        rt: Arc<tokio::runtime::Runtime>,
        config: EngineConfig,
        sink: Arc<DesktopBlobSink>,
        engine_result: Result<LocalChatEngine, SyncError>,
    ) -> Self {
        let egui_ctx = cc.egui_ctx.clone();
        let mode = match engine_result {
            Ok(engine) => AppMode::Running(Box::new(Self::build_running_app(
                &rt,
                egui_ctx,
                engine,
                sink,
                config.staging_dir,
                None,
            ))),
            Err(err) => {
                let db_path = config.data_dir.join("local_chat.redb");
                let kind = classify_startup_error(&err, db_path);
                warn!("TransferenciaApp starting in recovery mode: {kind:?}");
                AppMode::StartupError(Box::new(StartupErrorState {
                    kind,
                    config,
                    sink,
                    recovery_error: None,
                }))
            }
        };

        Self { rt, mode }
    }

    fn build_running_app(
        rt: &Arc<tokio::runtime::Runtime>,
        egui_ctx: Context,
        engine: LocalChatEngine,
        sink: Arc<DesktopBlobSink>,
        staging_dir: PathBuf,
        initial_banner: Option<UiBanner>,
    ) -> RunningApp {
        let (ui_tx, ui_rx) = mpsc::channel::<UiNotification>();
        let local_info = engine.local_info();
        let fallback_warning = sink.used_fallback();

        // Subscribe BEFORE starting the engine so no initial warning/peer event is missed.
        let mut events_rx = engine.subscribe();
        let fwd_tx = ui_tx.clone();
        let fwd_ctx = egui_ctx.clone();
        let fwd_engine = engine.clone();
        rt.spawn(async move {
            loop {
                match events_rx.recv().await {
                    Ok(evt) => {
                        if fwd_tx.send(UiNotification::Engine(evt)).is_err() {
                            break;
                        }
                        fwd_ctx.request_repaint();
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!("UI event receiver lagged by {skipped} events; refreshing state");
                        if let (Ok(messages), Ok(peers)) = (
                            fwd_engine.list_messages(None, INITIAL_PAGE_LIMIT).await,
                            fwd_engine.list_peers().await,
                        ) {
                            let has_more_older = messages.len() >= INITIAL_PAGE_LIMIT;
                            let _ = fwd_tx.send(UiNotification::InitialLoaded {
                                messages,
                                peers,
                                has_more_older,
                            });
                            fwd_ctx.request_repaint();
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        // Start QUIC endpoint + mDNS and load initial messages & peers asynchronously.
        let start_engine = engine.clone();
        let start_tx = ui_tx.clone();
        let start_ctx = egui_ctx.clone();
        rt.spawn(async move {
            if let Err(e) = start_engine.start().await {
                let _ = start_tx.send(UiNotification::Banner(
                    BannerKind::Error,
                    format!("No se pudo iniciar la red local (QUIC/mDNS): {e}"),
                ));
            } else {
                let _ = start_tx.send(UiNotification::LocalInfoUpdated(start_engine.local_info()));
            }

            match (
                start_engine.list_messages(None, INITIAL_PAGE_LIMIT).await,
                start_engine.list_peers().await,
            ) {
                (Ok(messages), Ok(peers)) => {
                    let has_more_older = messages.len() >= INITIAL_PAGE_LIMIT;
                    let _ = start_tx.send(UiNotification::InitialLoaded {
                        messages,
                        peers,
                        has_more_older,
                    });
                }
                (Err(e), _) | (_, Err(e)) => {
                    let _ = start_tx.send(UiNotification::Banner(
                        BannerKind::Error,
                        format!("Error al cargar el historial local: {e}"),
                    ));
                }
            }
            start_ctx.request_repaint();
        });

        RunningApp {
            engine,
            sink,
            staging_dir,
            local_info,
            peers: Vec::new(),
            messages: Vec::new(),
            blobs: HashMap::new(),
            blob_errors: HashMap::new(),
            paste_shortcut: PasteShortcut::default(),
            has_more_older: false,
            loading_older: false,
            active_transfers: 0,
            draft_text: String::new(),
            banner: initial_banner,
            fallback_warning,
            pairing_ui: PairingUiState::default(),
            ui_tx,
            ui_rx,
            egui_ctx,
            scroll_to_bottom_pending: true,
        }
    }
}

impl eframe::App for TransferenciaApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        let mut recovered_app: Option<RunningApp> = None;

        match &mut self.mode {
            AppMode::Running(app) => {
                app.drain_notifications(&self.rt);
                app.handle_drag_and_drop(ctx, &self.rt);
                app.render_ui(ctx, &self.rt);
            }
            AppMode::StartupError(err_state) => {
                recovered_app = render_startup_error_screen(ctx, &self.rt, err_state);
            }
        }

        if let Some(running) = recovered_app {
            self.mode = AppMode::Running(Box::new(running));
            ctx.request_repaint();
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let AppMode::Running(app) = &self.mode {
            let engine = app.engine.clone();
            info!("Closing desktop window; stopping LocalChatEngine cleanly");
            let _ = self
                .rt
                .block_on(async move { tokio::time::timeout(Duration::from_secs(3), engine.stop()).await });
        }
    }
}

fn render_startup_error_screen(
    ctx: &Context,
    rt: &Arc<tokio::runtime::Runtime>,
    state: &mut StartupErrorState,
) -> Option<RunningApp> {
    let mut recovered = None;

    egui::CentralPanel::default().show(ctx, |ui| {
        ui.add_space(32.0);
        ui.vertical_centered(|ui| {
            ui.heading("Transferencia Local — Atención requerida");
            ui.add_space(16.0);

            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::same(16))
                .show(ui, |ui| {
                    ui.set_max_width(560.0);

                    match &state.kind {
                        StartupErrorKind::SchemaMismatch {
                            found,
                            expected,
                            db_path,
                        } => {
                            ui.colored_label(
                                Color32::from_rgb(200, 120, 20),
                                RichText::new("Versión de base de datos incompatible")
                                    .strong()
                                    .size(16.0),
                            );
                            ui.add_space(8.0);
                            ui.label(format!(
                                "La base de datos local usa el esquema v{found}, pero esta versión de Transferencia Local requiere el esquema v{expected} (esperado v{DB_SCHEMA_VERSION})."
                            ));
                            ui.add_space(6.0);
                            ui.label(
                                "Por seguridad no se ha modificado el archivo. Actualiza la aplicación o respalda manualmente la base antes de continuar.",
                            );
                            ui.add_space(6.0);
                            ui.small(format!("Ubicación: {}", db_path.display()));
                            ui.add_space(14.0);
                            if ui.button("Cerrar aplicación").clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        }
                        StartupErrorKind::AlreadyOpen => {
                            ui.label(
                                RichText::new("La aplicación ya está abierta")
                                    .strong()
                                    .size(16.0),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                "Hay otra ventana de Transferencia Local en uso en este PC. Cierra esta y sigue en la otra. Tus mensajes y equipos emparejados están intactos.",
                            );
                            ui.add_space(14.0);
                            if ui.button("Cerrar").clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        }
                        StartupErrorKind::CorruptedDatabase { db_path, detail } => {
                            ui.colored_label(
                                Color32::from_rgb(205, 55, 55),
                                RichText::new("No se pudo abrir la base de datos local")
                                    .strong()
                                    .size(16.0),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                "El archivo local_chat.redb parece estar dañado.",
                            );
                            ui.add_space(4.0);
                            ui.small(format!("Detalle: {detail}"));
                            ui.small(format!("Ubicación: {}", db_path.display()));
                            ui.add_space(10.0);
                            ui.label(
                                "Puedes respaldar el archivo dañado y reiniciar la identidad local. Después deberás volver a emparejar tus otros dispositivos.",
                            );

                            if let Some(ref rec_err) = state.recovery_error {
                                ui.add_space(6.0);
                                ui.colored_label(Color32::from_rgb(205, 55, 55), rec_err);
                            }

                            ui.add_space(14.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(
                                                "Respaldar base dañada y reiniciar identidad",
                                            )
                                            .color(Color32::WHITE),
                                        )
                                        .fill(Color32::from_rgb(185, 95, 25)),
                                    )
                                    .clicked()
                                {
                                    match backup_corrupted_database(db_path) {
                                        Ok(backup_path) => {
                                            let sink_dyn: Arc<dyn BlobSink> =
                                                Arc::clone(&state.sink) as Arc<dyn BlobSink>;
                                            match LocalChatEngine::new(
                                                state.config.clone(),
                                                sink_dyn,
                                            ) {
                                                Ok(engine) => {
                                                    let banner = UiBanner {
                                                        kind: BannerKind::Warning,
                                                        text: format!(
                                                            "Se respaldó la base dañada en {} y se generó una nueva identidad. Vuelve a emparejar tus dispositivos.",
                                                            backup_path.display()
                                                        ),
                                                    };
                                                    recovered = Some(
                                                        TransferenciaApp::build_running_app(
                                                            rt,
                                                            ctx.clone(),
                                                            engine,
                                                            Arc::clone(&state.sink),
                                                            state.config.staging_dir.clone(),
                                                            Some(banner),
                                                        ),
                                                    );
                                                }
                                                Err(e) => {
                                                    state.recovery_error = Some(format!(
                                                        "Se respaldó el archivo, pero falló la reinicialización: {e}"
                                                    ));
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            state.recovery_error = Some(format!(
                                                "No se pudo mover la base dañada (¿hay otra ventana abierta?): {e}"
                                            ));
                                        }
                                    }
                                }

                                if ui.button("Cerrar").clicked() {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                            });
                        }
                        StartupErrorKind::Other { detail } => {
                            ui.colored_label(
                                Color32::from_rgb(205, 55, 55),
                                RichText::new("Error al iniciar Transferencia Local")
                                    .strong()
                                    .size(16.0),
                            );
                            ui.add_space(8.0);
                            ui.label(detail);
                            if let Some(ref rec_err) = state.recovery_error {
                                ui.add_space(6.0);
                                ui.colored_label(Color32::from_rgb(205, 55, 55), rec_err);
                            }
                            ui.add_space(14.0);
                            ui.horizontal(|ui| {
                                if ui.button("Reintentar").clicked() {
                                    let sink_dyn: Arc<dyn BlobSink> =
                                        Arc::clone(&state.sink) as Arc<dyn BlobSink>;
                                    match LocalChatEngine::new(state.config.clone(), sink_dyn) {
                                        Ok(engine) => {
                                            recovered = Some(TransferenciaApp::build_running_app(
                                                rt,
                                                ctx.clone(),
                                                engine,
                                                Arc::clone(&state.sink),
                                                state.config.staging_dir.clone(),
                                                None,
                                            ));
                                        }
                                        Err(e) => {
                                            state.recovery_error = Some(e.to_string());
                                        }
                                    }
                                }
                                if ui.button("Cerrar").clicked() {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                            });
                        }
                    }
                });
        });
    });

    recovered
}

impl RunningApp {
    fn drain_notifications(&mut self, rt: &Arc<tokio::runtime::Runtime>) {
        let mut need_peer_refresh = false;

        while let Ok(notif) = self.ui_rx.try_recv() {
            match notif {
                UiNotification::InitialLoaded {
                    messages,
                    peers,
                    has_more_older,
                } => {
                    self.messages.clear();
                    self.blobs.clear();
                    for (rec, blob) in messages {
                        self.register_message_and_blob(rec, blob);
                    }
                    self.peers = peers;
                    self.has_more_older = has_more_older;
                    self.loading_older = false;
                    self.scroll_to_bottom_pending = true;
                }
                UiNotification::OlderLoaded {
                    messages,
                    has_more_older,
                } => {
                    for (rec, blob) in messages {
                        self.register_message_and_blob(rec, blob);
                    }
                    self.has_more_older = has_more_older;
                    self.loading_older = false;
                }
                UiNotification::OlderLoadFailed(text) => {
                    self.loading_older = false;
                    self.banner = Some(UiBanner {
                        kind: BannerKind::Error,
                        text,
                    });
                }
                UiNotification::PeersRefreshed(peers) => {
                    self.peers = peers;
                }
                UiNotification::LocalInfoUpdated(info) => {
                    self.local_info = info;
                }
                UiNotification::PairingStarted(res) => match res {
                    Ok(payload) => {
                        self.pairing_ui.set_host_payload(payload);
                    }
                    Err(err) => {
                        self.pairing_ui.status_message = Some((true, err));
                    }
                },
                UiNotification::ManualPairStarted(res) => match res {
                    Ok(session_id) => {
                        self.pairing_ui.connecting_session_id = Some(session_id);
                        self.pairing_ui.status_message =
                            Some((false, "Conectando con el anfitrión...".into()));
                    }
                    Err(err) => {
                        self.pairing_ui.connecting_session_id = None;
                        self.pairing_ui.status_message = Some((true, err));
                    }
                },
                UiNotification::PeerRevoked(res) => match res {
                    Ok(_) => {
                        self.pairing_ui.status_message = Some((
                            false,
                            "Dispositivo revocado en este equipo. Si lo perdiste, revócalo también en tus otros equipos.".into(),
                        ));
                        need_peer_refresh = true;
                    }
                    Err(err) => {
                        self.pairing_ui.status_message = Some((true, err));
                    }
                },
                UiNotification::ClipboardTextPasted(text) => {
                    if !self.draft_text.is_empty() && !self.draft_text.ends_with('\n') {
                        self.draft_text.push(' ');
                    }
                    self.draft_text.push_str(&text);
                }
                UiNotification::Banner(kind, text) => {
                    self.banner = Some(UiBanner { kind, text });
                }
                UiNotification::Engine(evt) => {
                    self.handle_engine_event(evt, &mut need_peer_refresh);
                }
            }
        }

        if need_peer_refresh {
            self.spawn_refresh_peers(rt);
        }

        if self.pairing_ui.should_refresh_hosts() {
            let hosts = self.engine.list_pairing_hosts();
            self.pairing_ui.update_discovered_hosts(hosts);
        }
    }

    fn handle_engine_event(&mut self, evt: EngineEvent, need_peer_refresh: &mut bool) {
        match evt {
            EngineEvent::MessageAdded { record, blob } => {
                self.register_message_and_blob(record, blob);
                self.scroll_to_bottom_pending = true;
            }
            EngineEvent::BlobProgress {
                blake3,
                received_bytes,
                total_bytes,
            } => {
                // Do not overwrite an already Available state with stale progress.
                let already_avail = matches!(
                    self.blobs.get(&blake3),
                    Some(BlobUiState::Available { .. })
                );
                if !already_avail {
                    self.blob_errors.remove(&blake3);
                    self.blobs.insert(
                        blake3,
                        BlobUiState::Partial {
                            received_bytes,
                            total_bytes,
                        },
                    );
                }
            }
            EngineEvent::BlobStateChanged {
                blake3,
                state,
                local_locator,
            } => {
                let total_bytes = self.find_attachment_size(&blake3).unwrap_or(0);
                let next_state = match state {
                    BlobState::Available => BlobUiState::Available {
                        local_locator: local_locator.unwrap_or_default(),
                    },
                    BlobState::Partial { received_bytes, .. } => BlobUiState::Partial {
                        received_bytes,
                        total_bytes,
                    },
                    BlobState::UnavailableAtSource => BlobUiState::UnavailableAtSource,
                    BlobState::SourceChanged => BlobUiState::SourceChanged,
                };
                self.blob_errors.remove(&blake3);
                self.blobs.insert(blake3, next_state);
            }
            EngineEvent::BlobDownloadFailed { blake3, message } => {
                self.blob_errors.insert(blake3, message);
            }
            EngineEvent::PeerStatusChanged { device_id, online } => {
                if let Some(peer) = self.peers.iter_mut().find(|p| p.device_id == device_id) {
                    peer.online = online;
                } else {
                    *need_peer_refresh = true;
                }
            }
            EngineEvent::PairingConfirmationNeeded {
                session_id,
                peer_name,
                sas_code,
                previously_revoked,
            } => {
                self.pairing_ui.pending_sas = Some(PendingSasConfirmation {
                    session_id,
                    peer_name,
                    sas_code,
                    previously_revoked,
                    received_at: Instant::now(),
                });
            }
            EngineEvent::PairingFinished {
                session_id,
                success,
                reason,
                window_closed,
            } => {
                let is_active_host_session = self
                    .pairing_ui
                    .host_payload
                    .as_ref()
                    .map(|p| p.session_id == session_id)
                    .unwrap_or(false);
                if is_active_host_session && window_closed {
                    self.pairing_ui.clear_host_payload();
                }
                if self.pairing_ui.connecting_session_id.as_deref() == Some(session_id.as_str()) {
                    self.pairing_ui.connecting_session_id = None;
                }
                if self
                    .pairing_ui
                    .pending_sas
                    .as_ref()
                    .map(|s| s.session_id == session_id)
                    .unwrap_or(false)
                {
                    self.pairing_ui.pending_sas = None;
                }

                if success {
                    self.pairing_ui.manual_code.clear();
                    self.pairing_ui.status_message =
                        Some((false, "Emparejamiento completado correctamente.".into()));
                    self.banner = Some(UiBanner {
                        kind: BannerKind::Info,
                        text: "Nuevo dispositivo emparejado y listo para sincronizar.".into(),
                    });
                    *need_peer_refresh = true;
                } else {
                    let msg = reason
                        .unwrap_or_else(|| "Emparejamiento cancelado o fallido.".into());
                    self.pairing_ui.status_message = Some((true, msg));
                }
            }
            EngineEvent::ActiveTransferCountChanged { count } => {
                self.active_transfers = count;
            }
            EngineEvent::Warning { message } => {
                self.banner = Some(UiBanner {
                    kind: BannerKind::Warning,
                    text: message,
                });
            }
        }
    }

    fn register_message_and_blob(
        &mut self,
        record: MessageRecord,
        blob: Option<LocalBlobEntry>,
    ) {
        if let MessageBody::Attachment(ref meta) = record.body {
            let state = BlobUiState::from_entry(blob.as_ref(), meta.size_bytes);
            self.blobs.entry(meta.blake3).or_insert(state);
            if let Some(entry) = blob {
                self.blobs.insert(
                    meta.blake3,
                    BlobUiState::from_entry(Some(&entry), meta.size_bytes),
                );
            }
        }

        match self
            .messages
            .binary_search_by_key(&record.msg_id, |m| m.msg_id)
        {
            Ok(idx) => {
                self.messages[idx] = record;
            }
            Err(insert_idx) => {
                self.messages.insert(insert_idx, record);
            }
        }
    }

    fn find_attachment_size(&self, blake3: &[u8; 32]) -> Option<u64> {
        self.messages.iter().rev().find_map(|m| match &m.body {
            MessageBody::Attachment(meta) if &meta.blake3 == blake3 => Some(meta.size_bytes),
            _ => None,
        })
    }

    fn handle_drag_and_drop(&mut self, ctx: &Context, rt: &Arc<tokio::runtime::Runtime>) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }

        let mut paths = Vec::new();
        for file in dropped {
            if let Some(path) = file.path {
                paths.push(path);
            }
        }
        if !paths.is_empty() {
            self.spawn_send_files(rt, paths);
        }
    }

    fn render_ui(&mut self, ctx: &Context, rt: &Arc<tokio::runtime::Runtime>) {
        // Top bar
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.heading("Transferencia Local");
                ui.separator();

                let port_label = if self.local_info.sync_port > 0 {
                    format!(
                        "{} · UDP {}",
                        self.local_info.display_name, self.local_info.sync_port
                    )
                } else {
                    self.local_info.display_name.clone()
                };
                ui.small(port_label);
                ui.separator();

                // Peer online badges
                if self.peers.is_empty() {
                    ui.colored_label(Color32::GRAY, "Sin pares emparejados");
                } else {
                    for peer in &self.peers {
                        let dot_color = if peer.online {
                            Color32::from_rgb(46, 175, 80)
                        } else {
                            Color32::GRAY
                        };
                        let badge_text = format!("⏺ {}", peer.display_name);
                        let resp = ui.colored_label(dot_color, badge_text);
                        resp.on_hover_text(if peer.online {
                            "Conectado en la red local (mTLS)"
                        } else {
                            "Desconectado"
                        });
                    }
                }

                if self.active_transfers > 0 {
                    ui.separator();
                    ui.spinner();
                    ui.small(format!("Transferencias activas: {}", self.active_transfers));
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Abrir carpeta Transferencia local").clicked() {
                        if let Err(e) = open_inbox_folder(self.sink.inbox_dir()) {
                            self.banner = Some(UiBanner {
                                kind: BannerKind::Error,
                                text: format!("No se pudo abrir la carpeta buzón: {e}"),
                            });
                        }
                    }

                    let pair_label = if self.pairing_ui.host_payload.is_some()
                        || self.pairing_ui.pending_sas.is_some()
                    {
                        "Emparejar (activo)"
                    } else if self.peers.len() > 2 {
                        "Emparejar (!)"
                    } else {
                        "Emparejar"
                    };
                    if ui.button(pair_label).clicked() {
                        self.pairing_ui.open = !self.pairing_ui.open;
                    }
                });
            });
            ui.add_space(4.0);
        });

        // Bottom composer panel
        egui::TopBottomPanel::bottom("composer_panel").show(ctx, |ui| {
            self.render_composer(ctx, ui, rt);
        });

        // Central chat thread
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.fallback_warning {
                egui::Frame::group(ui.style())
                    .fill(Color32::from_rgba_unmultiplied(230, 160, 40, 35))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.colored_label(
                                Color32::from_rgb(200, 120, 20),
                                format!(
                                    "Aviso: no se encontró Documentos; los archivos recibidos se guardan en {}",
                                    self.sink.inbox_dir().display()
                                ),
                            );
                            if ui.small_button("Ocultar").clicked() {
                                self.fallback_warning = false;
                            }
                        });
                    });
                ui.add_space(4.0);
            }

            if let Some(banner) = self.banner.clone() {
                let (bg, fg) = match banner.kind {
                    BannerKind::Info => (
                        Color32::from_rgba_unmultiplied(40, 150, 75, 30),
                        Color32::from_rgb(35, 135, 65),
                    ),
                    BannerKind::Warning => (
                        Color32::from_rgba_unmultiplied(230, 160, 40, 35),
                        Color32::from_rgb(195, 115, 20),
                    ),
                    BannerKind::Error => (
                        Color32::from_rgba_unmultiplied(210, 55, 55, 35),
                        Color32::from_rgb(200, 50, 50),
                    ),
                };
                egui::Frame::group(ui.style()).fill(bg).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(fg, &banner.text);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✖").clicked() {
                                self.banner = None;
                            }
                        });
                    });
                });
                ui.add_space(4.0);
            }

            self.render_chat_thread(ui, rt);
        });

        // Drag-and-drop hover overlay
        let hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering_files {
            let screen_rect = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                Id::new("dnd_overlay"),
            ));
            painter.rect_filled(
                screen_rect,
                0.0,
                Color32::from_rgba_unmultiplied(20, 35, 55, 180),
            );
            painter.text(
                screen_rect.center(),
                egui::Align2::CENTER_CENTER,
                "Suelta los archivos aquí para enviarlos (máx. 4 GiB, sin carpetas)",
                egui::FontId::proportional(22.0),
                Color32::WHITE,
            );
        }

        // Pairing & Peers window
        let actions = render_pairing_window(ctx, &mut self.pairing_ui, &self.local_info, &self.peers);
        for action in actions {
            self.dispatch_pairing_action(rt, action);
        }

        // Mutual 6-digit SAS modal (always shown on top when pending)
        if let Some(sas_action) = render_sas_modal(ctx, &mut self.pairing_ui) {
            self.dispatch_pairing_action(rt, sas_action);
        }
    }

    fn render_chat_thread(&mut self, ui: &mut Ui, rt: &Arc<tokio::runtime::Runtime>) {
        let mut retry_hashes: Vec<[u8; 32]> = Vec::new();
        let mut open_paths: Vec<([u8; 32], String)> = Vec::new();
        let mut open_urls: Vec<String> = Vec::new();
        let mut load_older_clicked = false;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if self.has_more_older {
                    ui.vertical_centered(|ui| {
                        let btn = egui::Button::new(if self.loading_older {
                            "Cargando..."
                        } else {
                            "Cargar mensajes anteriores"
                        });
                        if ui.add_enabled(!self.loading_older, btn).clicked() {
                            load_older_clicked = true;
                        }
                    });
                    ui.add_space(8.0);
                }

                if self.messages.is_empty() {
                    ui.add_space(48.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(
                                "Aún no hay mensajes. Escribe una nota, pega una captura (Ctrl+V) o arrastra un archivo aquí.",
                            )
                            .color(Color32::GRAY),
                        );
                    });
                }

                let local_id = self.local_info.device_id;
                let peer_names: HashMap<DeviceId, String> = self
                    .peers
                    .iter()
                    .map(|p| (p.device_id, p.display_name.clone()))
                    .collect();

                let any_peer_online = self.peers.iter().any(|p| p.online);

                for msg in &self.messages {
                    let is_local = msg.origin_device == local_id;
                    let sender_name = if is_local {
                        "Tú".to_string()
                    } else {
                        peer_names
                            .get(&msg.origin_device)
                            .cloned()
                            .unwrap_or_else(|| format!("Equipo {}", hex::encode(&msg.origin_device[..4])))
                    };
                    let time_str = format_timestamp(msg.created_at_ms);

                    let card_fill = if is_local {
                        if ui.visuals().dark_mode {
                            Color32::from_rgb(32, 54, 78)
                        } else {
                            Color32::from_rgb(225, 240, 255)
                        }
                    } else if ui.visuals().dark_mode {
                        Color32::from_rgb(44, 46, 52)
                    } else {
                        Color32::from_rgb(242, 243, 246)
                    };

                    egui::Frame::group(ui.style())
                        .fill(card_fill)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width().min(540.0));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&sender_name).strong().size(12.5));
                                ui.small(RichText::new(&time_str).color(Color32::GRAY));

                                if let MessageBody::Text { content } = &msg.body {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button("Copiar").clicked() {
                                                ui.ctx().copy_text(content.clone());
                                            }
                                        },
                                    );
                                }
                            });
                            ui.add_space(4.0);

                            match &msg.body {
                                MessageBody::Text { content } => {
                                    render_text_with_links(ui, content, &mut open_urls);
                                }
                                MessageBody::Attachment(meta) => {
                                    let state = self.blobs.get(&meta.blake3);
                                    render_attachment_card(
                                        ui,
                                        meta,
                                        state,
                                        self.blob_errors.get(&meta.blake3).map(String::as_str),
                                        any_peer_online,
                                        &mut open_paths,
                                        &mut retry_hashes,
                                        &mut open_urls,
                                    );
                                }
                            }
                        });
                    ui.add_space(6.0);
                }

                if self.scroll_to_bottom_pending {
                    ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                    self.scroll_to_bottom_pending = false;
                }
            });

        if load_older_clicked {
            if let Some(oldest) = self.messages.first().map(|m| m.msg_id) {
                self.loading_older = true;
                let engine = self.engine.clone();
                let tx = self.ui_tx.clone();
                let ctx = self.egui_ctx.clone();
                rt.spawn(async move {
                    match engine.list_messages(Some(oldest), INITIAL_PAGE_LIMIT).await {
                        Ok(messages) => {
                            let has_more_older = messages.len() >= INITIAL_PAGE_LIMIT;
                            let _ = tx.send(UiNotification::OlderLoaded {
                                messages,
                                has_more_older,
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(UiNotification::OlderLoadFailed(format!(
                                "No se pudieron cargar mensajes anteriores: {e}"
                            )));
                        }
                    }
                    ctx.request_repaint();
                });
            }
        }

        for href in open_urls {
            if let Err(err) = open_validated_url(&href) {
                self.banner = Some(UiBanner {
                    kind: BannerKind::Error,
                    text: err,
                });
            }
        }

        for (hash, locator) in open_paths {
            match open_received_file(Path::new(&locator)) {
                Ok(OpenFileOutcome::OpenedFile) => {}
                Ok(OpenFileOutcome::RevealedInFolder) => {
                    self.banner = Some(UiBanner {
                        kind: BannerKind::Info,
                        text: "Por seguridad, este tipo de archivo no se abre directamente. Te lo mostramos seleccionado en su carpeta.".into(),
                    });
                }
                Err(SinkError::NotFound(_)) => {
                    self.blobs.insert(hash, BlobUiState::MissingLocally);
                    self.banner = Some(UiBanner {
                        kind: BannerKind::Warning,
                        text: "El archivo ya no se encuentra en esa ubicación. Si otro dispositivo aún lo tiene, usa «Reintentar descarga».".into(),
                    });
                }
                Err(err) => {
                    self.banner = Some(UiBanner {
                        kind: BannerKind::Error,
                        text: format!("No se pudo abrir el archivo: {err}"),
                    });
                }
            }
        }

        for hash in retry_hashes {
            self.blobs.insert(hash, BlobUiState::Pending);
            self.blob_errors.remove(&hash);
            let engine = self.engine.clone();
            let tx = self.ui_tx.clone();
            let ctx = self.egui_ctx.clone();
            rt.spawn(async move {
                if let Err(e) = engine.retry_blob_download(hash).await {
                    let _ = tx.send(UiNotification::Banner(
                        BannerKind::Error,
                        format!("No se pudo reintentar la descarga: {e}"),
                    ));
                }
                ctx.request_repaint();
            });
        }
    }

    fn render_composer(&mut self, ctx: &Context, ui: &mut Ui, rt: &Arc<tokio::runtime::Runtime>) {
        ui.add_space(4.0);
        let composer_id = Id::new("chat_composer_input");
        let composer_focused = ctx.memory(|m| m.has_focus(composer_id));

        // Enter (without Shift) sends the message; Shift+Enter inserts a newline.
        let mut trigger_send = false;
        if composer_focused
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
        {
            trigger_send = true;
        }

        // Ctrl+V checks for a clipboard image asynchronously; plain text continues to be
        // handled natively by egui::TextEdit without duplicate pasting.
        let (focused, released) = ctx.input(|i| {
            let released = i.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key { key: Key::V, pressed: false, modifiers, .. }
                        if modifiers.command
                )
            });
            (i.focused, released)
        });
        let pasted = self
            .paste_shortcut
            .update(focused && is_ctrl_v_held(), focused && released);
        if pasted && !self.pairing_ui.open {
            self.spawn_paste_image_only(rt);
        }

        ui.horizontal(|ui| {
            let input_width = (ui.available_width() - 250.0).max(180.0);
            egui::ScrollArea::vertical()
                .max_height(96.0)
                .show(ui, |ui| {
                    ui.add_sized(
                        Vec2::new(input_width, 54.0),
                        egui::TextEdit::multiline(&mut self.draft_text)
                            .id(composer_id)
                            .hint_text("Escribe un mensaje (Enter envía, Shift+Enter nueva línea)..."),
                    );
                });

            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    if ui.button("Adjuntar...").clicked() {
                        self.spawn_file_picker(rt);
                    }
                    if ui.button("Pegar").clicked() {
                        self.spawn_paste_button(rt);
                    }
                });
                ui.add_space(4.0);
                let can_send = !self.draft_text.trim().is_empty();
                if ui
                    .add_enabled(
                        can_send,
                        egui::Button::new(RichText::new("Enviar").strong())
                            .min_size(Vec2::new(150.0, 28.0)),
                    )
                    .clicked()
                {
                    trigger_send = true;
                }
            });
        });
        ui.add_space(4.0);

        if trigger_send {
            self.send_draft_text(rt);
        }
    }

    fn send_draft_text(&mut self, rt: &Arc<tokio::runtime::Runtime>) {
        let trimmed = self.draft_text.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.draft_text.len() > MAX_TEXT_MESSAGE_BYTES {
            self.banner = Some(UiBanner {
                kind: BannerKind::Error,
                text: format!(
                    "El mensaje excede el límite de {} KiB.",
                    MAX_TEXT_MESSAGE_BYTES / 1024
                ),
            });
            return;
        }

        let content = std::mem::take(&mut self.draft_text);
        let engine = self.engine.clone();
        let tx = self.ui_tx.clone();
        let ctx = self.egui_ctx.clone();
        rt.spawn(async move {
            if let Err(e) = engine.send_text(content).await {
                let _ = tx.send(UiNotification::Banner(
                    BannerKind::Error,
                    format!("No se pudo enviar el mensaje: {e}"),
                ));
            }
            ctx.request_repaint();
        });
    }

    fn spawn_file_picker(&self, rt: &Arc<tokio::runtime::Runtime>) {
        let engine = self.engine.clone();
        let tx = self.ui_tx.clone();
        let ctx = self.egui_ctx.clone();

        // Run native OS file dialog off the egui thread.
        rt.spawn(async move {
            let picked = tokio::task::spawn_blocking(|| rfd::FileDialog::new().pick_files())
                .await
                .ok()
                .flatten();
            let Some(paths) = picked else {
                return;
            };
            send_file_paths(engine, tx, ctx, paths).await;
        });
    }

    fn spawn_send_files(&self, rt: &Arc<tokio::runtime::Runtime>, paths: Vec<PathBuf>) {
        let engine = self.engine.clone();
        let tx = self.ui_tx.clone();
        let ctx = self.egui_ctx.clone();
        rt.spawn(async move {
            send_file_paths(engine, tx, ctx, paths).await;
        });
    }

    fn spawn_paste_button(&self, rt: &Arc<tokio::runtime::Runtime>) {
        let staging_dir = self.staging_dir.clone();
        let engine = self.engine.clone();
        let sink = Arc::clone(&self.sink);
        let tx = self.ui_tx.clone();
        let ctx = self.egui_ctx.clone();

        rt.spawn(async move {
            let res = tokio::task::spawn_blocking(move || read_clipboard_content(&staging_dir))
                .await
                .map_err(|e| format!("Error interno al leer portapapeles: {e}"));

            match res {
                Ok(Ok(ClipboardContent::Image(prepared))) => {
                    publish_and_send_clipboard_image(engine, sink, prepared, tx, ctx).await;
                }
                Ok(Ok(ClipboardContent::Text(text))) => {
                    let _ = tx.send(UiNotification::ClipboardTextPasted(text));
                    ctx.request_repaint();
                }
                Ok(Ok(ClipboardContent::Empty)) => {
                    let _ = tx.send(UiNotification::Banner(
                        BannerKind::Info,
                        "El portapapeles no contiene texto ni imagen.".into(),
                    ));
                    ctx.request_repaint();
                }
                Ok(Err(err)) => {
                    let _ = tx.send(UiNotification::Banner(BannerKind::Error, err.to_string()));
                    ctx.request_repaint();
                }
                Err(msg) => {
                    let _ = tx.send(UiNotification::Banner(BannerKind::Error, msg));
                    ctx.request_repaint();
                }
            }
        });
    }

    fn spawn_paste_image_only(&self, rt: &Arc<tokio::runtime::Runtime>) {
        let staging_dir = self.staging_dir.clone();
        let engine = self.engine.clone();
        let sink = Arc::clone(&self.sink);
        let tx = self.ui_tx.clone();
        let ctx = self.egui_ctx.clone();

        rt.spawn(async move {
            let res = tokio::task::spawn_blocking(move || read_clipboard_image_only(&staging_dir))
                .await
                .map_err(|e| format!("Error interno al leer imagen del portapapeles: {e}"));

            match res {
                Ok(Ok(Some(prepared))) => {
                    publish_and_send_clipboard_image(engine, sink, prepared, tx, ctx).await;
                }
                Ok(Ok(None)) => {}
                Ok(Err(err)) => {
                    let _ = tx.send(UiNotification::Banner(BannerKind::Error, err.to_string()));
                    ctx.request_repaint();
                }
                Err(msg) => {
                    let _ = tx.send(UiNotification::Banner(BannerKind::Error, msg));
                    ctx.request_repaint();
                }
            }
        });
    }

    fn spawn_refresh_peers(&self, rt: &Arc<tokio::runtime::Runtime>) {
        let engine = self.engine.clone();
        let tx = self.ui_tx.clone();
        let ctx = self.egui_ctx.clone();
        rt.spawn(async move {
            if let Ok(peers) = engine.list_peers().await {
                let _ = tx.send(UiNotification::PeersRefreshed(peers));
                ctx.request_repaint();
            }
        });
    }

    fn dispatch_pairing_action(&mut self, rt: &Arc<tokio::runtime::Runtime>, action: PairingUiAction) {
        let engine = self.engine.clone();
        let tx = self.ui_tx.clone();
        let ctx = self.egui_ctx.clone();

        match action {
            PairingUiAction::StartHostPairing => {
                rt.spawn(async move {
                    let res = engine.start_pairing().await.map_err(|e| e.to_string());
                    let _ = tx.send(UiNotification::PairingStarted(res));
                    ctx.request_repaint();
                });
            }
            PairingUiAction::CancelPairing => {
                self.pairing_ui.clear_host_payload();
                self.pairing_ui.connecting_session_id = None;
                self.pairing_ui.pending_sas = None;
                rt.spawn(async move {
                    engine.cancel_pairing().await;
                    ctx.request_repaint();
                });
            }
            PairingUiAction::ConnectManual { addr, manual_code } => {
                rt.spawn(async move {
                    let res = engine
                        .pair_with_manual(&addr, &manual_code)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx.send(UiNotification::ManualPairStarted(res));
                    ctx.request_repaint();
                });
            }
            PairingUiAction::ConfirmSas { session_id, accept } => {
                rt.spawn(async move {
                    if let Err(e) = engine.confirm_pairing(&session_id, accept).await {
                        let _ = tx.send(UiNotification::Banner(
                            BannerKind::Error,
                            format!("Error al confirmar emparejamiento: {e}"),
                        ));
                    }
                    ctx.request_repaint();
                });
            }
            PairingUiAction::RevokePeer(device_id) => {
                rt.spawn(async move {
                    let res = engine
                        .revoke_peer(device_id)
                        .await
                        .map(|()| device_id)
                        .map_err(|e| e.to_string());
                    let _ = tx.send(UiNotification::PeerRevoked(res));
                    ctx.request_repaint();
                });
            }
        }
    }
}

/// Validate and send one or more local files off the UI thread, rejecting directories and >4 GiB.
async fn send_file_paths(
    engine: LocalChatEngine,
    tx: mpsc::Sender<UiNotification>,
    ctx: Context,
    paths: Vec<PathBuf>,
) {
    for path in paths {
        let path_for_meta = path.clone();
        let validation = tokio::task::spawn_blocking(move || validate_source_file_meta(&path_for_meta))
            .await
            .map_err(|e| SinkError::Io(format!("error interno de validación: {e}")));

        match validation {
            Ok(Ok(_size)) => {}
            Ok(Err(err)) | Err(err) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("elemento");
                let _ = tx.send(UiNotification::Banner(
                    BannerKind::Error,
                    format!("No se pudo enviar «{name}»: {err}"),
                ));
                ctx.request_repaint();
                continue;
            }
        }

        let Some(locator) = path.to_str().map(ToOwned::to_owned) else {
            let _ = tx.send(UiNotification::Banner(
                BannerKind::Error,
                "La ruta del archivo contiene caracteres UTF-8 no válidos.".into(),
            ));
            ctx.request_repaint();
            continue;
        };

        let original_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("archivo")
            .to_string();

        if let Err(e) = engine
            .send_attachment(locator, original_name.clone(), None, None)
            .await
        {
            let _ = tx.send(UiNotification::Banner(
                BannerKind::Error,
                format!("Error al enviar «{original_name}»: {e}"),
            ));
        }
        ctx.request_repaint();
    }
}

/// Publish a temporary clipboard PNG from `staging_dir` into `Transferencia local`, clean up
/// the temp `clip_<uuid>.png` file unconditionally, and broadcast the attachment.
async fn publish_and_send_clipboard_image(
    engine: LocalChatEngine,
    sink: Arc<DesktopBlobSink>,
    prepared: PreparedClipboardImage,
    tx: mpsc::Sender<UiNotification>,
    ctx: Context,
) {
    info!(
        "Publishing clipboard capture ({}x{})",
        prepared.width, prepared.height
    );
    let temp_path = prepared.temp_path.clone();
    let original_name = prepared.original_name.clone();
    let sink_clone = Arc::clone(&sink);

    let publish_res = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let (blake3, _len) =
            hash_file(&temp_path).map_err(|e| format!("Error al calcular hash de captura: {e}"))?;
        let safe_name = sanitize_filename(&original_name, &blake3);
        let published = sink_clone
            .publish_own_file(&temp_path, &safe_name, &blake3)
            .map_err(|e| format!("No se pudo guardar la captura en Transferencia local: {e}"))?;
        cleanup_clipboard_temp(&temp_path);
        Ok(published)
    })
    .await;

    // Defensive cleanup if task panicked or failed prior to removing temp_path.
    cleanup_clipboard_temp(&prepared.temp_path);

    match publish_res {
        Ok(Ok(published_locator)) => {
            if let Err(e) = engine
                .send_attachment(
                    published_locator,
                    prepared.original_name,
                    Some("image/png".to_string()),
                    None,
                )
                .await
            {
                let _ = tx.send(UiNotification::Banner(
                    BannerKind::Error,
                    format!("No se pudo enviar la captura del portapapeles: {e}"),
                ));
            }
        }
        Ok(Err(err)) => {
            let _ = tx.send(UiNotification::Banner(BannerKind::Error, err));
        }
        Err(e) => {
            let _ = tx.send(UiNotification::Banner(
                BannerKind::Error,
                format!("Error interno al procesar la captura: {e}"),
            ));
        }
    }
    ctx.request_repaint();
}

/// Render text preserving newlines and turning strictly validated `http`/`https` URLs into
/// clickable links while leaving all other schemes as plain non-clickable text.
fn render_text_with_links(ui: &mut Ui, content: &str, clicked_urls: &mut Vec<String>) {
    for line in content.split('\n') {
        if line.is_empty() {
            ui.add_space(6.0);
            continue;
        }
        let segments = extract_segments(line);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for seg in segments {
                match seg {
                    TextSegment::Plain(text) => {
                        for chunk in split_preserving_spaces(text) {
                            ui.label(chunk);
                        }
                    }
                    TextSegment::Link { display, href } => {
                        let resp = ui.link(display).on_hover_text(&href);
                        if resp.clicked() {
                            clicked_urls.push(href);
                        }
                    }
                }
            }
        });
    }
}

/// Split plain text on ASCII space boundaries (preserving each space) for clean inline wrapping.
fn split_preserving_spaces(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b' ' {
            out.push(&text[start..=idx]);
            start = idx + 1;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn render_attachment_card(
    ui: &mut Ui,
    meta: &AttachmentMeta,
    state: Option<&BlobUiState>,
    error: Option<&str>,
    any_peer_online: bool,
    open_paths: &mut Vec<([u8; 32], String)>,
    retry_hashes: &mut Vec<[u8; 32]>,
    clicked_urls: &mut Vec<String>,
) {
    // Always re-sanitize locally for display; never trust remote sanitized_name/mime_type.
    let safe_name = sanitize_filename(&meta.original_name, &meta.blake3);
    let safe_mime = sanitize_mime_type(Some(&meta.mime_type), &safe_name);
    let size_text = format_bytes(meta.size_bytes);

    egui::Frame::group(ui.style())
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.label(RichText::new(&safe_name).strong());
            ui.small(format!("{size_text} · {safe_mime}"));

            if let Some(ref caption) = meta.caption {
                if !caption.trim().is_empty() {
                    ui.add_space(4.0);
                    render_text_with_links(ui, caption, clicked_urls);
                }
            }

            ui.add_space(6.0);

            // A failure replaces the progress bar, which would look like it is still advancing.
            let available = matches!(state, Some(BlobUiState::Available { .. }));
            if let Some(error) = error.filter(|_| !available) {
                ui.colored_label(Color32::from_rgb(205, 55, 55), error);
                if ui.button("Reintentar").clicked() {
                    retry_hashes.push(meta.blake3);
                }
                return;
            }

            match state {
                Some(BlobUiState::Available { local_locator }) if !local_locator.is_empty() => {
                    ui.horizontal(|ui| {
                        ui.colored_label(Color32::from_rgb(46, 175, 80), "Disponible");
                        if ui.button("Abrir archivo").clicked() {
                            open_paths.push((meta.blake3, local_locator.clone()));
                        }
                    });
                }
                Some(BlobUiState::Partial {
                    received_bytes,
                    total_bytes,
                }) => {
                    let denom = (*total_bytes).max(1) as f32;
                    let fraction = ((*received_bytes as f32) / denom).clamp(0.0, 1.0);
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .show_percentage()
                            .text(format!(
                                "{} {} / {}",
                                if any_peer_online {
                                    "Descargando"
                                } else {
                                    "En pausa hasta reconectar:"
                                },
                                format_bytes(*received_bytes),
                                format_bytes(*total_bytes)
                            )),
                    );
                }
                Some(BlobUiState::UnavailableAtSource) => {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            Color32::from_rgb(205, 130, 30),
                            "Archivo no disponible en el origen",
                        );
                        if ui.button("Reintentar descarga").clicked() {
                            retry_hashes.push(meta.blake3);
                        }
                    });
                }
                Some(BlobUiState::SourceChanged) => {
                    ui.colored_label(
                        Color32::from_rgb(205, 130, 30),
                        "El archivo original cambió después de enviarse. Pide que lo envíen otra vez.",
                    );
                    if ui.button("Reintentar descarga").clicked() {
                        retry_hashes.push(meta.blake3);
                    }
                }
                Some(BlobUiState::MissingLocally) => {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            Color32::from_rgb(205, 130, 30),
                            "Archivo movido o borrado localmente",
                        );
                        if ui.button("Reintentar descarga").clicked() {
                            retry_hashes.push(meta.blake3);
                        }
                    });
                }
                _ => {
                    ui.horizontal(|ui| {
                        ui.colored_label(Color32::GRAY, "Pendiente de descarga");
                        if ui.small_button("Reintentar descarga").clicked() {
                            retry_hashes.push(meta.blake3);
                        }
                    });
                }
            }
        });
}

/// Format byte sizes in human-readable binary units.
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MIB {
        format!("{:.1} KiB", (bytes as f64) / KIB)
    } else if (bytes as f64) < GIB {
        format!("{:.2} MiB", (bytes as f64) / MIB)
    } else {
        format!("{:.2} GiB", (bytes as f64) / GIB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn classifies_schema_mismatch_and_corruption_without_panicking() {
        let path = PathBuf::from("local_chat.redb");

        let mismatch = SyncError::Storage(StorageError::SchemaMismatch {
            found: 99,
            expected: 1,
        });
        assert_eq!(
            classify_startup_error(&mismatch, path.clone()),
            StartupErrorKind::SchemaMismatch {
                found: 99,
                expected: 1,
                db_path: path.clone(),
            }
        );

        let codec_err = SyncError::Storage(StorageError::Codec("corrupt header".into()));
        assert!(matches!(
            classify_startup_error(&codec_err, path),
            StartupErrorKind::CorruptedDatabase { .. }
        ));
    }

    #[test]
    fn database_in_use_never_offers_to_reset_the_identity() {
        let dir = TempDir::new().expect("temp dir");
        let db = dir.path().join("local_chat.redb");
        let _open = core_storage::Storage::open(&db).expect("first instance");
        let err = SyncError::from(core_storage::Storage::open(&db).err().expect("in use"));
        assert_eq!(
            classify_startup_error(&err, db),
            StartupErrorKind::AlreadyOpen
        );
    }

    #[test]
    fn backup_corrupted_database_moves_file_safely() {
        let dir = TempDir::new().expect("temp dir");
        let db = dir.path().join("local_chat.redb");
        fs::write(&db, b"not a valid redb file").expect("write corrupt db");

        let backup = backup_corrupted_database(&db).expect("backup db");
        assert!(!db.exists(), "original corrupt db should be moved");
        assert!(backup.exists(), "backup file must exist");
        assert_eq!(fs::read(&backup).unwrap(), b"not a valid redb file");
    }

    #[test]
    fn format_bytes_readable_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1_048_576), "1.00 MiB");
        assert_eq!(format_bytes(4_294_967_296), "4.00 GiB");
    }
}
