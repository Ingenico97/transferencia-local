use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use core_storage::{
    hash_file, now_unix_ms, sanitize_filename, BlobState,
    DeviceId, LocalBlobEntry, MessageBody, MessageRecord, StorageError, DB_SCHEMA_VERSION,
    MAX_TEXT_MESSAGE_BYTES,
};
use core_sync::{
    BlobSink, EngineConfig, EngineEvent, LocalChatEngine, LocalInfo, PairingPayload, PeerInfo,
    SinkError, SyncError,
};
use egui::{Color32, Context, Id, Key, Modifiers, RichText, Ui};
use tracing::{info, warn};

use crate::clipboard::{
    cleanup_clipboard_temp, is_ctrl_v_held, read_clipboard_content, read_clipboard_image_only,
    ClipboardContent, PasteShortcut, PreparedClipboardImage,
};
use crate::chat_view::{show_reader, ChatAction, ChatInput, ChatView};
use crate::icons::{accent_icon_button, dot, icon_button, Icon};
use crate::images::Images;
use crate::links::open_validated_url;
use crate::pairing_ui::{
    render_pairing_window, render_sas_modal, PairingUiAction, PairingUiState,
    PendingSasConfirmation,
};
use crate::search::{fold, Filter, Hit, SearchState};
use crate::settings::SettingsStore;
use crate::settings_panel::{self, PanelAction, PanelInfo};
use crate::sink::{
    open_inbox_folder, open_received_file, validate_source_file_meta, DesktopBlobSink,
    OpenFileOutcome,
};
use crate::theme::{bold, install_fonts, Colors};

const INITIAL_PAGE_LIMIT: usize = 100;
/// The largest page the storage gives; used while a search goes through the whole history.
const SEARCH_PAGE_LIMIT: usize = 200;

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
pub enum BlobUiState {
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
    chat: ChatView,
    images: Images,
    search: SearchState,
    settings_open: bool,
    /// Message open in the reading view.
    reading: Option<[u8; 16]>,
    older_failed: bool,
    /// Changes whenever the message list does, so searches know when to run again.
    messages_version: u64,
    /// Until when the reading-size pill stays on screen.
    zoom_pill_until: Option<Instant>,
    /// Wheel or pinch movement not yet turned into a zoom step.
    zoom_rest: f32,
    composer_height: f32,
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
    settings: SettingsStore,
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
        let settings = SettingsStore::load(&config.data_dir);
        install_fonts(&egui_ctx);
        settings.current.apply(&egui_ctx);
        // Ctrl +/- changes the reading size, not the whole interface.
        egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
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

        Self { rt, mode, settings }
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
            if crate::dev_data_dir().is_some() {
                info!("Development data folder in use: network not started");
            } else if let Err(e) = start_engine.start().await {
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
            chat: ChatView::default(),
            images: Images::default(),
            search: SearchState::default(),
            settings_open: false,
            reading: None,
            older_failed: false,
            messages_version: 0,
            zoom_pill_until: None,
            zoom_rest: 0.0,
            composer_height: 0.0,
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
                let before = self.settings.current.clone();
                app.render_ui(ctx, &self.rt, &mut self.settings.current);
                if self.settings.current != before {
                    self.settings.current.apply(ctx);
                    ctx.request_repaint();
                }
                // Not on every step of a slider or color picker being dragged.
                if self.settings.is_dirty() && !ctx.input(|i| i.pointer.any_down()) {
                    self.settings.save_if_changed();
                }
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
        self.settings.save_if_changed();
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
                                Colors::get(ui.ctx()).warn,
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
                                Colors::get(ui.ctx()).error,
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
                                ui.colored_label(Colors::get(ui.ctx()).error, rec_err);
                            }

                            ui.add_space(14.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(
                                                "Respaldar base dañada y reiniciar identidad",
                                            )
                                            .color(Colors::get(ui.ctx()).on_accent),
                                        )
                                        .fill(Colors::get(ui.ctx()).accent),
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
                                Colors::get(ui.ctx()).error,
                                RichText::new("Error al iniciar Transferencia Local")
                                    .strong()
                                    .size(16.0),
                            );
                            ui.add_space(8.0);
                            ui.label(detail);
                            if let Some(ref rec_err) = state.recovery_error {
                                ui.add_space(6.0);
                                ui.colored_label(Colors::get(ui.ctx()).error, rec_err);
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
                    self.chat.clear();
                    for (rec, blob) in messages {
                        self.register_message_and_blob(rec, blob);
                    }
                    self.peers = peers;
                    self.has_more_older = has_more_older;
                    self.loading_older = false;
                    self.older_failed = false;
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
                    self.older_failed = true;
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
                let known = self
                    .messages
                    .binary_search_by_key(&record.msg_id, |m| m.msg_id)
                    .is_ok();
                let mine = record.origin_device == self.local_info.device_id;
                self.register_message_and_blob(record, blob);
                if mine && !self.search.open {
                    self.chat.go_to_bottom();
                } else if !known && !mine && !self.chat.at_bottom {
                    self.chat.unseen += 1;
                }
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
                self.images.forget(&blake3);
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

        self.messages_version += 1;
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

    /// Reading size with Ctrl and the wheel, touchpad pinch, or Ctrl with `+`, `-` and `0`.
    fn handle_zoom_input(&mut self, ctx: &Context, settings: &mut crate::settings::Settings) {
        const STEP: i64 = 5;
        let mut zoom = i64::from(settings.zoom);
        self.zoom_rest += ctx.input(|i| i.zoom_delta()).ln() * 50.0;
        // Whole steps only: every new size makes egui draw all its letters again.
        let steps = (self.zoom_rest / STEP as f32).trunc();
        self.zoom_rest -= steps * STEP as f32;
        zoom += steps as i64 * STEP;
        ctx.input_mut(|i| {
            if i.consume_key(Modifiers::COMMAND, Key::Plus)
                || i.consume_key(Modifiers::COMMAND, Key::Equals)
            {
                zoom += 10;
            }
            if i.consume_key(Modifiers::COMMAND, Key::Minus) {
                zoom -= 10;
            }
            if i.consume_key(Modifiers::COMMAND, Key::Num0) {
                zoom = 100;
            }
        });
        if zoom != i64::from(settings.zoom) {
            settings.set_zoom(zoom);
            self.show_zoom_pill();
        }
    }

    fn show_zoom_pill(&mut self) {
        self.zoom_pill_until = Some(Instant::now() + Duration::from_millis(2_500));
    }

    fn render_zoom_pill(&mut self, ctx: &Context, area: egui::Rect, settings: &mut crate::settings::Settings) {
        let Some(until) = self.zoom_pill_until else {
            return;
        };
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            self.zoom_pill_until = None;
            return;
        }
        ctx.request_repaint_after(left);
        let c = Colors::get(ctx);
        let before = settings.zoom;
        let mut reset = false;
        let r = egui::Area::new(Id::new("zoom_pill"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::CENTER_TOP)
            .fixed_pos(area.center_top() + egui::vec2(0.0, 10.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(c.surface)
                    .stroke(egui::Stroke::new(1.0_f32, c.line))
                    .corner_radius(20.0)
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("−").on_hover_text("Achicar").clicked() {
                                settings.set_zoom(i64::from(before) - 10);
                            }
                            reset = ui
                                .button(RichText::new(format!("{before} %")).strong())
                                .on_hover_text("Volver a 100 %")
                                .clicked();
                            if ui.button("+").on_hover_text("Agrandar").clicked() {
                                settings.set_zoom(i64::from(before) + 10);
                            }
                        });
                    });
            })
            .response;
        if reset {
            settings.zoom = 100;
        }
        if settings.zoom != before || r.contains_pointer() {
            self.show_zoom_pill();
        }
    }

    fn render_ui(
        &mut self,
        ctx: &Context,
        rt: &Arc<tokio::runtime::Runtime>,
        settings: &mut crate::settings::Settings,
    ) {
        self.images.poll(ctx);
        let c = Colors::get(ctx);

        if self.images.is_viewing() {
            egui::CentralPanel::default().show(ctx, |ui| {
                if let Some(hash) = self.images.show_viewer(ui) {
                    if let Some(BlobUiState::Available { local_locator }) = self.blobs.get(&hash) {
                        let path = local_locator.clone();
                        self.open_file(hash, &path);
                    }
                }
            });
            self.render_windows(ctx, rt);
            return;
        }

        self.handle_zoom_input(ctx, settings);
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) && self.reading.is_none() {
            self.search.open = true;
            self.search.focus_input = true;
        }

        let bar = egui::Frame::new()
            .fill(c.surface)
            .inner_margin(egui::Margin::symmetric(12, 8));
        if self.reading.is_none() {
            egui::TopBottomPanel::top("top_bar")
                .frame(bar)
                .show(ctx, |ui| {
                    if self.search.open {
                        self.render_search_bar(ui);
                    } else {
                        self.render_top_bar(ui);
                    }
                });

            if self.settings_open {
                let info = PanelInfo {
                    peers: match self.peers.len() {
                        0 => "Ninguno emparejado".into(),
                        1 => "1 emparejado".into(),
                        n => format!("{n} emparejados"),
                    },
                    inbox: self.sink.inbox_dir().display().to_string(),
                    device: self.local_info.display_name.clone(),
                    sync_port: self.local_info.sync_port,
                };
                let action = egui::SidePanel::right("settings_panel")
                    .exact_width(330.0)
                    .resizable(false)
                    .frame(bar)
                    .show(ctx, |ui| settings_panel::show(ui, settings, &info))
                    .inner;
                match action {
                    Some(PanelAction::Close) => self.settings_open = false,
                    Some(PanelAction::Devices) => self.pairing_ui.open = true,
                    Some(PanelAction::OpenInbox) => self.open_inbox(),
                    None => {}
                }
            }

            egui::TopBottomPanel::bottom("composer_panel")
                .frame(bar)
                .show(ctx, |ui| self.render_composer(ctx, ui, rt));
        }

        let central = egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(c.bg)
                    .inner_margin(egui::Margin::symmetric(4, 6)),
            )
            .show(ctx, |ui| {
                self.render_banners(ui);
                self.render_chat(ui, rt, settings.scale());
            });
        self.render_zoom_pill(ctx, central.response.rect, settings);

        // Drag-and-drop hover overlay
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let screen_rect = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                Id::new("dnd_overlay"),
            ));
            painter.rect_filled(screen_rect, 0.0, Color32::from_black_alpha(190));
            painter.text(
                screen_rect.center(),
                egui::Align2::CENTER_CENTER,
                "Suelta los archivos aquí para enviarlos (máx. 4 GiB, sin carpetas)",
                egui::FontId::proportional(20.0),
                Color32::WHITE,
            );
        }

        self.render_windows(ctx, rt);
    }

    /// Pairing window and 6-digit confirmation, always on top of whatever is open.
    fn render_windows(&mut self, ctx: &Context, rt: &Arc<tokio::runtime::Runtime>) {
        let actions = render_pairing_window(ctx, &mut self.pairing_ui, &self.local_info, &self.peers);
        for action in actions {
            self.dispatch_pairing_action(rt, action);
        }
        if let Some(sas_action) = render_sas_modal(ctx, &mut self.pairing_ui) {
            self.dispatch_pairing_action(rt, sas_action);
        }
    }

    fn open_inbox(&mut self) {
        if let Err(e) = open_inbox_folder(self.sink.inbox_dir()) {
            self.banner = Some(UiBanner {
                kind: BannerKind::Error,
                text: format!("No se pudo abrir la carpeta de recibidos: {e}"),
            });
        }
    }

    fn render_top_bar(&mut self, ui: &mut Ui) {
        let c = Colors::get(ui.ctx());
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, Icon::Settings, "Ajustes").clicked() {
                    self.settings_open = !self.settings_open;
                }
                if icon_button(ui, Icon::Folder, "Abrir carpeta de recibidos").clicked() {
                    self.open_inbox();
                }
                if icon_button(ui, Icon::Search, "Buscar (Ctrl F)").clicked() {
                    self.search.open = true;
                    self.search.focus_input = true;
                }
                let pairing_active =
                    self.pairing_ui.host_payload.is_some() || self.pairing_ui.pending_sas.is_some();
                if self.peers.is_empty() || pairing_active {
                    let label = if pairing_active { "Emparejando…" } else { "Emparejar" };
                    let button = egui::Button::new(RichText::new(label).color(c.on_accent)).fill(c.accent);
                    if ui.add(button).clicked() {
                        self.pairing_ui.open = !self.pairing_ui.open;
                    }
                }
                if self.active_transfers > 0 {
                    ui.label(
                        RichText::new(match self.active_transfers {
                            1 => "1 transferencia".to_string(),
                            n => format!("{n} transferencias"),
                        })
                        .size(12.5)
                        .color(c.muted),
                    );
                    ui.add(egui::Spinner::new().size(16.0));
                }

                ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add(egui::Label::new(RichText::new("Transferencia Local").font(bold(15.5))).selectable(false));
                    let status = ui
                        .scope_builder(
                            egui::UiBuilder::new()
                                .id_salt("peers_status")
                                .sense(egui::Sense::click()),
                            |ui| {
                                ui.spacing_mut().interact_size.y = 18.0;
                                ui.horizontal(|ui| self.render_peer_status(ui, c));
                            },
                        )
                        .response;
                    status.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Ver equipos")
                    });
                    if status
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Ver equipos y emparejar")
                        .clicked()
                    {
                        self.pairing_ui.open = !self.pairing_ui.open;
                    }
                });
            });
        });
    }

    fn render_peer_status(&self, ui: &mut Ui, c: Colors) {
        ui.spacing_mut().item_spacing.x = 4.0;
        let text = |t: String| egui::Label::new(RichText::new(t).size(12.5).color(c.muted)).selectable(false);
        if self.peers.is_empty() {
            ui.add(text("Sin equipos emparejados".into()));
        }
        for peer in &self.peers {
            dot(ui, if peer.online { c.ok } else { c.muted });
            let state = if peer.online { "" } else { " (desconectado)" };
            ui.add(text(format!("{}{state}", peer.display_name)));
            ui.add_space(6.0);
        }
    }

    fn render_search_bar(&mut self, ui: &mut Ui) {
        let c = Colors::get(ui.ctx());
        let input_id = Id::new("chat_search_input");
        let mut close = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let mut step = 0;
        // Enter goes back in time, like the arrow up; Shift+Enter comes forward.
        if ui.ctx().memory(|m| m.has_focus(input_id)) {
            ui.input_mut(|i| {
                if i.consume_key(Modifiers::SHIFT, Key::Enter) {
                    step = 1;
                } else if i.consume_key(Modifiers::NONE, Key::Enter) {
                    step = -1;
                }
            });
        }

        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(ui, Icon::Close, "Cerrar búsqueda (Esc)").clicked() {
                    close = true;
                }
                if !self.search.query.is_empty() {
                    if icon_button(ui, Icon::Down, "Resultado más nuevo (Shift Enter)").clicked() {
                        step = 1;
                    }
                    if icon_button(ui, Icon::Up, "Resultado más antiguo (Enter)").clicked() {
                        step = -1;
                    }
                    let count = match self.search.position() {
                        Some(n) => format!("{n} de {}", self.search.hits.len()),
                        None if self.has_more_older => "Buscando…".into(),
                        None => "Sin resultados".into(),
                    };
                    ui.label(RichText::new(count).color(c.muted));
                }
                if self.has_more_older && self.loading_older {
                    ui.add(egui::Spinner::new().size(16.0))
                        .on_hover_text("Revisando mensajes antiguos");
                }
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.search.query)
                        .id(input_id)
                        .hint_text("Buscar en el chat")
                        .margin(egui::Margin::symmetric(10, 8))
                        .desired_width(f32::INFINITY),
                );
                if std::mem::take(&mut self.search.focus_input) {
                    r.request_focus();
                }
            });
        });
        ui.horizontal(|ui| {
            for (filter, label) in [
                (Filter::All, "Todo"),
                (Filter::Links, "Enlaces"),
                (Filter::Files, "Archivos"),
            ] {
                let on = self.search.filter == filter;
                let text = RichText::new(label).color(if on { c.on_accent } else { c.ink });
                let button = egui::Button::new(text)
                    .fill(if on { c.accent } else { c.other })
                    .corner_radius(15.0);
                let r = ui.add(button);
                r.widget_info(|| {
                    egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, on, label)
                });
                if r.clicked() && !on {
                    self.search.filter = filter;
                    self.chat.go_to_bottom();
                }
            }
        });

        if step != 0 {
            self.search.step(step);
            self.go_to_current_hit();
        }
        if close {
            self.close_search();
        }
    }

    fn go_to_current_hit(&mut self) {
        if let Some(hit) = self.search.current {
            self.chat.go_to(hit.msg_id);
        }
    }

    /// Back to the whole chat, staying at the match that was selected.
    fn close_search(&mut self) {
        let hit = self.search.current;
        self.search.close();
        if let Some(hit) = hit {
            self.chat.go_to(hit.msg_id);
        }
    }

    /// Runs the search again if the query, the filter or the messages changed.
    fn update_search(&mut self) {
        if !self.search.open {
            return;
        }
        let stamp = (
            self.search.query.clone(),
            self.search.filter,
            self.messages_version,
        );
        if self.search.stamp.as_ref() == Some(&stamp) {
            return;
        }
        self.search.stamp = Some(stamp);
        self.search.needle = fold(self.search.query.trim());

        let filtering = self.search.is_filtering();
        let mut visible = Vec::new();
        let mut hits = Vec::new();
        for (index, record) in self.messages.iter().enumerate() {
            let parsed = self.chat.parsed(record);
            let passes = match self.search.filter {
                Filter::All => true,
                Filter::Links => parsed.has_links(),
                Filter::Files => parsed.file_name.is_some(),
            };
            if !passes {
                continue;
            }
            let count = if self.search.needle.is_empty() {
                0
            } else {
                parsed.count_hits(&self.search.needle)
            };
            hits.extend((0..count).map(|occurrence| Hit {
                msg_id: record.msg_id,
                occurrence,
            }));
            if filtering && (count > 0 || self.search.needle.is_empty()) {
                visible.push(index);
            }
        }
        self.search.visible = filtering.then_some(visible);
        if self.search.set_hits(hits) {
            self.go_to_current_hit();
        }
    }

    fn render_banners(&mut self, ui: &mut Ui) {
        let c = Colors::get(ui.ctx());
        let notice = |ui: &mut Ui, tone: Color32, text: &str, button: &str| -> bool {
            let mut closed = false;
            egui::Frame::new()
                .fill(c.tint(tone))
                .corner_radius(8.0)
                .inner_margin(egui::Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            closed = ui.button(button).clicked();
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true), |ui| {
                                ui.label(RichText::new(text).color(tone));
                            });
                        });
                    });
                });
            ui.add_space(4.0);
            closed
        };
        if self.fallback_warning {
            let text = format!(
                "Aviso: no se encontró Documentos; los archivos recibidos se guardan en {}",
                self.sink.inbox_dir().display()
            );
            if notice(ui, c.warn, &text, "Ocultar") {
                self.fallback_warning = false;
            }
        }
        if let Some(banner) = &self.banner {
            let tone = match banner.kind {
                BannerKind::Info => c.ok,
                BannerKind::Warning => c.warn,
                BannerKind::Error => c.error,
            };
            if notice(ui, tone, &banner.text, "Cerrar") {
                self.banner = None;
            }
        }
    }

    fn render_chat(&mut self, ui: &mut Ui, rt: &Arc<tokio::runtime::Runtime>, scale: f32) {
        self.update_search();

        if self.messages.is_empty() && !self.has_more_older {
            let c = Colors::get(ui.ctx());
            ui.add_space(ui.available_height() * 0.3);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("Aún no hay mensajes").font(bold(18.0)));
                let text = if self.peers.is_empty() {
                    "Empareja tu celular, tablet u otro PC de la misma red para empezar."
                } else {
                    "Escribe una nota, pega una captura con Ctrl V o arrastra un archivo aquí."
                };
                ui.label(RichText::new(text).color(c.muted));
                ui.add_space(8.0);
                if self.peers.is_empty() {
                    let button = egui::Button::new(
                        RichText::new("Emparejar un equipo").font(bold(15.0)).color(c.on_accent),
                    )
                    .fill(c.accent)
                    .min_size(egui::vec2(200.0, 42.0));
                    if ui.add(button).clicked() {
                        self.pairing_ui.open = true;
                    }
                }
            });
            return;
        }
        if self.search.is_filtering() && self.search.visible.as_ref().is_some_and(Vec::is_empty) && !self.has_more_older {
            ui.add_space(48.0);
            ui.vertical_centered(|ui| ui.label("Nada coincide con esa búsqueda."));
            return;
        }

        let peer_names: HashMap<DeviceId, String> = self
            .peers
            .iter()
            .map(|p| (p.device_id, p.display_name.clone()))
            .collect();
        let input = ChatInput {
            messages: &self.messages,
            visible: self.search.visible.as_deref(),
            blobs: &self.blobs,
            blob_errors: &self.blob_errors,
            peer_names: &peer_names,
            any_peer_online: self.peers.iter().any(|p| p.online),
            local_id: self.local_info.device_id,
            scale,
            needle: &self.search.needle,
            current_hit: self.search.current,
            has_more_older: self.has_more_older,
            loading_older: self.loading_older,
            older_failed: self.older_failed,
            rt,
        };

        let reading = self
            .reading
            .and_then(|id| self.messages.iter().find(|m| m.msg_id == id));
        let actions = if let Some(record) = reading {
            let parsed = self.chat.parsed(record);
            let (actions, close) = show_reader(ui, &input, &mut self.images, record, &parsed);
            if close {
                self.reading = None;
            }
            actions
        } else {
            self.reading = None;
            self.chat.show(ui, &input, &mut self.images)
        };

        for action in actions {
            match action {
                ChatAction::OpenUrl(href) => {
                    if let Err(text) = open_validated_url(&href) {
                        self.banner = Some(UiBanner {
                            kind: BannerKind::Error,
                            text,
                        });
                    }
                }
                ChatAction::OpenFile(hash, path) => self.open_file(hash, &path),
                ChatAction::ViewImage(hash, name, path) => {
                    self.images.open(rt, ui.ctx(), hash, name, &path);
                }
                ChatAction::Retry(hash) => self.retry_download(rt, hash),
                ChatAction::Read(id) => self.reading = Some(id),
                ChatAction::ShowInChat(id) => {
                    self.search.close();
                    self.chat.go_to(id);
                }
                ChatAction::LoadOlder => self.load_older(rt),
            }
        }

        // A search covers the whole history, not only what is loaded.
        if self.search.open && !self.older_failed {
            self.load_older(rt);
        }
    }

    fn load_older(&mut self, rt: &Arc<tokio::runtime::Runtime>) {
        if self.loading_older || !self.has_more_older {
            return;
        }
        let Some(oldest) = self.messages.first().map(|m| m.msg_id) else {
            return;
        };
        self.loading_older = true;
        self.older_failed = false;
        let limit = if self.search.open {
            SEARCH_PAGE_LIMIT
        } else {
            INITIAL_PAGE_LIMIT
        };
        let engine = self.engine.clone();
        let tx = self.ui_tx.clone();
        let ctx = self.egui_ctx.clone();
        rt.spawn(async move {
            let _ = tx.send(match engine.list_messages(Some(oldest), limit).await {
                Ok(messages) => UiNotification::OlderLoaded {
                    has_more_older: messages.len() >= limit,
                    messages,
                },
                Err(e) => UiNotification::OlderLoadFailed(format!(
                    "No se pudieron cargar mensajes anteriores: {e}"
                )),
            });
            ctx.request_repaint();
        });
    }

    fn open_file(&mut self, hash: [u8; 32], locator: &str) {
        let (kind, text) = match open_received_file(Path::new(locator)) {
            Ok(OpenFileOutcome::OpenedFile) => return,
            Ok(OpenFileOutcome::RevealedInFolder) => (
                BannerKind::Info,
                "Por seguridad, este tipo de archivo no se abre directamente. Te lo mostramos seleccionado en su carpeta.".to_string(),
            ),
            Err(SinkError::NotFound(_)) => {
                self.blobs.insert(hash, BlobUiState::MissingLocally);
                (
                    BannerKind::Warning,
                    "El archivo ya no se encuentra en esa ubicación. Si otro dispositivo aún lo tiene, usa «Reintentar descarga».".to_string(),
                )
            }
            Err(err) => (
                BannerKind::Error,
                format!("No se pudo abrir el archivo: {err}"),
            ),
        };
        self.banner = Some(UiBanner { kind, text });
    }

    fn retry_download(&mut self, rt: &Arc<tokio::runtime::Runtime>, hash: [u8; 32]) {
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

    fn render_composer(&mut self, ctx: &Context, ui: &mut Ui, rt: &Arc<tokio::runtime::Runtime>) {
        let composer_id = Id::new("chat_composer_input");
        let composer_focused = ctx.memory(|m| m.has_focus(composer_id));

        // Enter (without Shift) sends the message; Shift+Enter inserts a newline.
        let mut trigger_send = false;
        // `consume_key` ignores an extra Shift, so it is checked apart.
        if composer_focused
            && ctx.input_mut(|i| !i.modifiers.shift && i.consume_key(Modifiers::NONE, Key::Enter))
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
            let plus = icon_button(ui, Icon::Plus, "Adjuntar o pegar");
            let popup = Id::new("attach_menu");
            if plus.clicked() {
                ui.memory_mut(|m| m.toggle_popup(popup));
            }
            egui::popup_above_or_below_widget(
                ui,
                popup,
                &plus,
                egui::AboveOrBelow::Above,
                egui::PopupCloseBehavior::CloseOnClick,
                |ui| {
                    ui.set_min_width(210.0);
                    if ui.button("Elegir archivos…").clicked() {
                        self.spawn_file_picker(rt);
                    }
                    if ui.button("Pegar del portapapeles").clicked() {
                        self.spawn_paste_button(rt);
                    }
                },
            );

            let field_width = ui.available_width() - 36.0 - ui.spacing().item_spacing.x;
            // The panel is as tall as its content, so the field has to ask for its own height.
            let height = self.composer_height.clamp(36.0, 140.0);
            let field = egui::ScrollArea::vertical()
                .id_salt("composer_scroll")
                .max_height(140.0)
                .min_scrolled_height(height)
                .max_width(field_width)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.draft_text)
                            .id(composer_id)
                            .desired_rows(1)
                            .desired_width(field_width - 20.0)
                            .margin(egui::Margin::symmetric(10, 8))
                            .hint_text("Escribe un mensaje"),
                    );
                });
            if (field.content_size.y - self.composer_height).abs() > 0.5 {
                self.composer_height = field.content_size.y;
                ctx.request_repaint();
            }

            let can_send = !self.draft_text.trim().is_empty();
            if accent_icon_button(ui, Icon::Send, "Enviar (Enter)", can_send).clicked() {
                trigger_send = true;
            }
        });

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
