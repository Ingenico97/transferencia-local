use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use core_storage::{
    cleanup_stale_part_files, now_unix_ms, part_file_name, sanitize_display_name, sanitize_filename,
    sanitize_mime_type, truncate_utf8, AttachmentMeta, BlobState, DeviceId, InsertOutcome,
    AppliedDeletion, DeletionLog, DeletionOutcome, DeletionScope, LocalBlobEntry, MessageBody,
    MessageRecord, Storage, StorageError, TrustedPeer,
    DEFAULT_SYNC_PORT, MAX_CAPTION_BYTES, MAX_CONTROL_FRAME_BYTES, MAX_DELTA_BATCH_COUNT,
    MAX_FILE_SIZE_BYTES, MAX_ORIGINAL_NAME_BYTES, MAX_TEXT_MESSAGE_BYTES,
    ChatMeta, MAX_VERSION_VECTOR_ENTRIES, PAIRING_CONFIRM_TIMEOUT_SECS, PAIRING_TTL_SECS,
    STAGING_PART_TTL_SECS,
};
use quinn::{Connection, Endpoint, VarInt};
use tokio::sync::{broadcast, mpsc, oneshot, watch, Mutex, Notify};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use zeroize::Zeroizing;

use crate::discovery::{
    discover_local_lan_ipv4s, is_allowed_lan_ipv4, select_advertise_ip, DiscoveredPairingHost,
    DiscoveredPeer, DiscoveryEvent, MdnsHandle, MAX_DISCOVERED_PEERS,
};
use crate::error::{SinkError, SyncError};
use crate::identity::{cert_sha256, extract_peer_cert_and_fingerprint, generate_ed25519_identity};
use crate::pairing::{
    parse_qr_uri, spawn_pairing_client, spawn_pairing_host, PairedPeerInfo, PairingClientHandle,
    PairingClientParams, PairingClientTarget, PairingConfirmationRequest, PairingHostHandle,
    PairingHostParams, PairingPayload, PairingTaskEvent, PAIRING_IP_COOLDOWN,
};
use crate::protocol::{
    encode_frame, read_frame, reset_bidi_stream, validate_control_message,
    validate_message_record, write_frame, ControlMessage, FrameError, DELTA_BATCH_MAX_BYTES,
    MAX_DELETIONS_PER_FRAME, MAX_ORIGINALS_PER_REQUEST, ERR_INVALID_FRAME, ERR_LIMIT_EXCEEDED, ERR_REVOKED,
};
use crate::tls::{
    build_sync_client_config_up_to, build_sync_server_config_up_to, negotiated_sync_version,
    TrustStore, FIXED_SNI, SYNC_VERSION,
};
use crate::transfer::{hash_blob_reader, DownloadOutcome, TransferConfig, TransferManager};

const ENGINE_EVENT_CAPACITY: usize = 256;
const RECONNECT_POLL_INTERVAL: Duration = Duration::from_secs(3);
/// Reconnect polls after which the device with the larger id dials too. Normally only the smaller
/// id dials; this covers networks where that side cannot reach or find the other one.
const FALLBACK_DIAL_TICKS: u32 = 2;
const NETWORK_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Network failures in a row before telling the user (short hiccups stay silent).
const NETWORK_FAILURES_BEFORE_NOTICE: u32 = 3;
/// Messages that arrive together are confirmed together.
const ACK_DELAY: Duration = Duration::from_millis(250);
const NOT_YET_RECHECK: Duration = Duration::from_secs(60);
/// How long a connected peer may take to answer before its connection is considered dead.
const LIVENESS_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const LIVENESS_PROBE_STEP: Duration = Duration::from_millis(50);

fn network_retry_delay(failures: u32) -> Duration {
    Duration::from_secs(1u64 << failures.min(6)).min(Duration::from_secs(60))
}

fn local_retry_delay(failures: u32) -> Duration {
    match failures {
        0 | 1 => Duration::from_secs(15),
        2 => Duration::from_secs(60),
        _ => Duration::from_secs(300),
    }
}

/// Random-access read-only source for streaming an outgoing attachment without loading it into RAM.
pub trait BlobReader: Send {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize>;
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Unified platform boundary implemented by `desktop-app` (Documents\Transferencia local)
/// and `core-ffi` (Android `MediaStore.Downloads` + `OpenDocument` URIs).
pub trait BlobSink: Send + Sync {
    /// Publish a fully BLAKE3-verified staging file into the platform inbox without overwriting
    /// existing files, returning the new `local_locator`.
    fn publish_verified_blob(
        &self,
        staging_path: &Path,
        sanitized_name: &str,
        mime_type: &str,
        blake3: &[u8; 32],
    ) -> Result<String, SinkError>;

    /// Check whether `local_locator` still exists and has exact byte length `expected_size`.
    fn blob_exists_with_size(&self, local_locator: &str, expected_size: u64) -> bool;

    /// Open a streaming reader over `local_locator`.
    fn open_blob_reader(&self, local_locator: &str) -> Result<Box<dyn BlobReader>, SinkError>;

    /// Resolve the byte size of an outgoing attachment source before hashing.
    fn resolve_source_meta(&self, source_locator: &str) -> Result<u64, SinkError>;

    /// Folder where received files are published, when it is a real path. `None` means it shares
    /// the storage volume with the staging directory (Android).
    fn destination_dir(&self) -> Option<PathBuf> {
        None
    }

    /// Delete a file from the disk because its message was deleted. Unless `chosen_here` (the
    /// person picked it on this device), it must refuse anything outside the received files
    /// folder and must never ask anything: there may be nobody in front of the screen.
    fn remove_file(&self, local_locator: &str, chosen_here: bool) -> DeletionOutcome;
}

/// Configuration for [`LocalChatEngine`].
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Directory where `local_chat.redb` is stored.
    pub data_dir: PathBuf,
    /// Rust-owned private staging directory for `.part` files (never OS cache dir).
    pub staging_dir: PathBuf,
    /// Human-readable device display name (sanitized to <= 64 UTF-8 bytes).
    pub display_name: String,
    /// `None` tries `DEFAULT_SYNC_PORT` (`41720`) with fallback to ephemeral port `0`.
    pub sync_port: Option<u16>,
    /// Optional explicit IP address to advertise in mDNS and pairing QR URIs.
    pub advertise_ip: Option<String>,
    /// Optional bind IP for QUIC sockets (defaults to `0.0.0.0`; loopback tests set `127.0.0.1`).
    pub bind_ip: Option<IpAddr>,
    /// Enable mDNS discovery/announcement (default `true`; disable in loopback tests).
    pub enable_mdns: bool,
    /// Ephemeral pairing window TTL (defaults to `PAIRING_TTL_SECS = 60`).
    pub pairing_ttl: Duration,
    /// Mutual SAS confirmation timeout (defaults to `PAIRING_CONFIRM_TIMEOUT_SECS = 30`).
    pub pairing_confirm_timeout: Duration,
    /// Per-IP cooldown duration after `PAIRING_IP_FAIL_LIMIT` failures (defaults to 10 s).
    pub pairing_ip_cooldown: Duration,
    /// Disk reserve and timeouts applied to attachment transfers.
    pub transfer: TransferConfig,
    /// Highest `localchat` version to speak. Lowered only by tests, to act as an older app.
    pub max_sync_version: u8,
}

impl EngineConfig {
    pub fn new(
        data_dir: impl Into<PathBuf>,
        staging_dir: impl Into<PathBuf>,
        display_name: impl Into<String>,
    ) -> Self {
        Self {
            data_dir: data_dir.into(),
            staging_dir: staging_dir.into(),
            display_name: display_name.into(),
            sync_port: None,
            advertise_ip: None,
            bind_ip: None,
            enable_mdns: true,
            pairing_ttl: Duration::from_secs(PAIRING_TTL_SECS),
            pairing_confirm_timeout: Duration::from_secs(PAIRING_CONFIRM_TIMEOUT_SECS),
            pairing_ip_cooldown: PAIRING_IP_COOLDOWN,
            transfer: TransferConfig::default(),
            max_sync_version: SYNC_VERSION,
        }
    }
}

/// Summary of the local node's identity and network endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalInfo {
    pub device_id: DeviceId,
    pub display_name: String,
    pub sync_port: u16,
    pub local_ips: Vec<String>,
    pub cert_sha256: [u8; 32],
}

/// View of a paired peer combined with its live connection state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub device_id: DeviceId,
    /// Nickname chosen on this device, else the name the peer announces.
    pub display_name: String,
    /// Name the peer announces for itself.
    pub device_name: String,
    pub cert_sha256: [u8; 32],
    pub online: bool,
    pub last_addr: Option<String>,
    pub paired_at_ms: u64,
}

/// Events broadcast by [`LocalChatEngine`] over `tokio::sync::broadcast`.
#[derive(Debug, Clone)]
pub enum EngineEvent {
    MessageAdded {
        record: MessageRecord,
        blob: Option<LocalBlobEntry>,
    },
    BlobProgress {
        blake3: [u8; 32],
        received_bytes: u64,
        total_bytes: u64,
    },
    BlobStateChanged {
        blake3: [u8; 32],
        state: BlobState,
        local_locator: Option<String>,
    },
    /// An attachment could not be received. `message` is plain Spanish for the UI, which should
    /// offer a manual retry; automatic retries continue with growing pauses.
    BlobDownloadFailed {
        blake3: [u8; 32],
        message: String,
    },
    PeerStatusChanged {
        device_id: DeviceId,
        online: bool,
    },
    PairingConfirmationNeeded {
        session_id: String,
        peer_name: String,
        sas_code: String,
        /// The user revoked this peer before; accepting trusts it again.
        previously_revoked: bool,
    },
    PairingFinished {
        session_id: String,
        success: bool,
        reason: Option<String>,
        /// `false` when only one attempt failed and the pairing window is still open.
        window_closed: bool,
    },
    ActiveTransferCountChanged {
        count: u32,
    },
    /// Messages deleted on this device at once, by the person or by orders from another one.
    MessagesRemoved {
        msg_ids: Vec<[u8; 16]>,
    },
    /// Something in [`ChatMeta`] changed: deliveries, cancellations, deletions or nicknames.
    ChatMetaChanged,
    UploadProgress {
        blake3: [u8; 32],
        device_id: DeviceId,
        sent_bytes: u64,
        total_bytes: u64,
    },
    UploadEnded {
        blake3: [u8; 32],
        device_id: DeviceId,
        completed: bool,
    },
    Warning {
        message: String,
    },
}

/// How deleting several messages at once ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchDeletion {
    /// Messages ordered deleted; the ones already gone do not count.
    pub count: usize,
    /// What happened on this device with each one, if it was included.
    pub here: Vec<DeletionOutcome>,
}

/// Bounded capacity of each authenticated peer's outbound control message channel.
const CONTROL_CHANNEL_CAPACITY: usize = 64;
/// How much of that channel the history may take. The rest is for new messages, which are dropped
/// if it is full, and it bounds the copies of the history in memory.
const MAX_QUEUED_HISTORY: usize = 4;
const QUEUED_HISTORY_STEP: Duration = Duration::from_millis(5);
/// Results of deleted files kept for whoever ordered it here.
const MAX_ENDED_DELETIONS: usize = 4_096;
/// Messages a peer may be waiting for in answer to its `OriginalsRequest`s.
const MAX_OWED_ORIGINALS: usize = 65_536;

struct ActivePeerSession {
    conn: Connection,
    control_tx: mpsc::Sender<ControlMessage>,
    /// True iff this connection matches the canonical tie-breaker direction
    /// (`min(local_id, peer_id)` initiated the QUIC connection).
    is_canonical: bool,
    /// Negotiated `localchat` version: 2 adds `BlobAvailable`, 3 adds deletions.
    version: u8,
    /// Wakes the task that tells this peer about deletions and asks it for missing originals.
    deletions: Arc<Notify>,
    /// Wakes the task that confirms to this peer what we have received.
    ack: Arc<Notify>,
    /// A task is already checking whether this peer still answers.
    probing: Arc<AtomicBool>,
}

/// What was already exchanged about deletions with one connected peer.
#[derive(Default)]
struct PeerDeletions {
    orders: HashSet<[u8; 16]>,
    results: HashSet<([u8; 16], DeviceId)>,
    /// Originals already requested on this connection.
    requested: HashSet<[u8; 16]>,
}

impl PeerDeletions {
    fn note(&mut self, log: &DeletionLog) {
        self.orders.extend(log.orders.iter().map(|o| o.order_id));
        self.results.extend(log.results.iter().map(|r| (r.order_id, r.device_id)));
    }
}

/// The single task responsible for fetching one attachment.
struct DownloadSlot {
    /// Bumped by every kick so the task never misses one while finishing a round.
    generation: u64,
    /// The user pressed retry: skip any remaining pause.
    manual: bool,
    notify: Arc<Notify>,
}

enum DownloadRound {
    /// Received, or already present.
    Done,
    /// Nobody connected can serve it now; a new connection or announcement restarts it.
    Idle,
    /// A connected peer is still receiving it and will announce it.
    Waiting,
    /// Peer busy or network problem.
    Retry { busy: bool, message: String },
    /// This device could not store the file.
    LocalFailure(String),
    Stopped,
}

#[derive(Default)]
struct DialState {
    offline_ticks: u32,
    attempts: u32,
}

/// What a peer asked for and is still to be sent.
#[derive(Default)]
struct Owed {
    /// Only the last vector counts: it includes the ones before.
    delta: Option<BTreeMap<DeviceId, u64>>,
    originals: BTreeSet<[u8; 16]>,
}

struct RunningState {
    endpoint: Endpoint,
    mdns: Option<MdnsHandle>,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    pairing_host: Option<PairingHostHandle>,
    pairing_client: Option<PairingClientHandle>,
    pairing_confirm_tx: mpsc::UnboundedSender<PairingConfirmationRequest>,
    pairing_event_tx: mpsc::UnboundedSender<PairingTaskEvent>,
}

struct EngineCore {
    config: EngineConfig,
    storage: Arc<Storage>,
    blob_sink: Arc<dyn BlobSink>,
    transfer: Arc<TransferManager>,
    trust_store: Arc<TrustStore>,
    device_id: DeviceId,
    display_name: RwLock<String>,
    cert_der: Vec<u8>,
    key_pkcs8_der: Zeroizing<Vec<u8>>,
    cert_sha256: [u8; 32],
    events_tx: broadcast::Sender<EngineEvent>,
    active_sync_port: AtomicU16,
    discovered_peers: RwLock<HashMap<DeviceId, DiscoveredPeer>>,
    active_peers: Mutex<HashMap<DeviceId, ActivePeerSession>>,
    online_peer_ids: RwLock<HashMap<DeviceId, ()>>,
    /// Keyed by address too, so a dial to a stale address never delays one to a fresh address.
    dialing_peers: Mutex<HashSet<(DeviceId, SocketAddr)>>,
    dial_states: Mutex<HashMap<DeviceId, DialState>>,
    pending_attachments: Mutex<HashMap<[u8; 32], AttachmentMeta>>,
    downloads: Mutex<HashMap<[u8; 32], DownloadSlot>>,
    advertised_ip: RwLock<IpAddr>,
    pending_confirmations: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// Only one task at a time deletes files from the disk. How each one ended stays here
    /// for whoever asked for it on this device.
    file_deletions: std::sync::Mutex<HashMap<[u8; 16], DeletionOutcome>>,
    deleting_files: Mutex<()>,
    runtime: Mutex<Option<RunningState>>,
}

/// Main P2P LAN-only synchronization engine shared by `desktop-app` and `core-ffi`.
#[derive(Clone)]
pub struct LocalChatEngine {
    core: Arc<EngineCore>,
}

impl LocalChatEngine {
    /// Open `redb`, initialize or load the Ed25519 identity and certificate, load trusted/revoked
    /// peers into the live mTLS verifier, and clean up stale `.part` staging files (> 7 days).
    pub fn new(config: EngineConfig, blob_sink: Arc<dyn BlobSink>) -> Result<Self, SyncError> {
        fs::create_dir_all(&config.data_dir)?;
        fs::create_dir_all(&config.staging_dir)?;

        let db_path = config.data_dir.join("local_chat.redb");
        let storage = Arc::new(Storage::open(&db_path)?);
        let identity = storage.get_or_init_identity(&config.display_name)?;

        let (key_pkcs8_der, cert_der) =
            match (identity.identity_key_pkcs8, identity.identity_cert_der) {
                (Some(key), Some(cert)) if !key.is_empty() && !cert.is_empty() => {
                    (Zeroizing::new(key), cert)
                }
                _ => {
                    let generated = generate_ed25519_identity(&identity.device_id)?;
                    storage
                        .store_identity_credentials(&generated.key_pkcs8_der, &generated.cert_der)?;
                    (generated.key_pkcs8_der, generated.cert_der)
                }
            };

        let cert_fp = cert_sha256(&cert_der);
        let trust_store = Arc::new(TrustStore::new());
        let trusted = storage.trusted_peers()?;
        let revoked = storage.revoked_peers()?;
        trust_store.load(&trusted, &revoked);

        // Clean up orphaned `.part` staging files older than 7 days.
        if let Err(e) = cleanup_stale_part_files(
            &config.staging_dir,
            Duration::from_secs(STAGING_PART_TTL_SECS),
        ) {
            warn!("failed to clean stale .part files: {e}");
        }

        let (events_tx, _) = broadcast::channel(ENGINE_EVENT_CAPACITY);
        let transfer = Arc::new(TransferManager::with_config(
            Arc::clone(&storage),
            Arc::clone(&blob_sink),
            config.staging_dir.clone(),
            events_tx.clone(),
            config.transfer.clone(),
        ));

        let core = Arc::new(EngineCore {
            config,
            storage,
            blob_sink,
            transfer,
            trust_store,
            device_id: identity.device_id,
            display_name: RwLock::new(identity.display_name),
            cert_der,
            key_pkcs8_der,
            cert_sha256: cert_fp,
            events_tx,
            active_sync_port: AtomicU16::new(0),
            discovered_peers: RwLock::new(HashMap::new()),
            active_peers: Mutex::new(HashMap::new()),
            online_peer_ids: RwLock::new(HashMap::new()),
            dialing_peers: Mutex::new(HashSet::new()),
            dial_states: Mutex::new(HashMap::new()),
            pending_attachments: Mutex::new(HashMap::new()),
            downloads: Mutex::new(HashMap::new()),
            advertised_ip: RwLock::new(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            pending_confirmations: Mutex::new(HashMap::new()),
            file_deletions: std::sync::Mutex::new(HashMap::new()),
            deleting_files: Mutex::new(()),
            runtime: Mutex::new(None),
        });

        Ok(Self { core })
    }

    /// Subscribe to real-time [`EngineEvent`] notifications.
    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.core.events_tx.subscribe()
    }

    /// Return local identity details, active UDP sync port, and detected LAN IPv4 addresses.
    pub fn local_info(&self) -> LocalInfo {
        let mut local_ips: Vec<String> = discover_local_lan_ipv4s(&[])
            .into_iter()
            .map(|ip| ip.to_string())
            .collect();
        if let Some(ref explicit) = self.core.config.advertise_ip {
            let trimmed = explicit.trim().to_string();
            if !trimmed.is_empty() && !local_ips.contains(&trimmed) {
                local_ips.insert(0, trimmed);
            }
        }
        LocalInfo {
            device_id: self.core.device_id,
            display_name: self.core.display_name(),
            sync_port: self.core.active_sync_port.load(Ordering::SeqCst),
            local_ips,
            cert_sha256: self.core.cert_sha256,
        }
    }

    /// Start the main QUIC endpoint, mDNS discovery (if enabled), and
    /// background sync/reconnect loops. Idempotent and repeatable across `stop()`/`start()`.
    pub async fn start(&self) -> Result<(), SyncError> {
        let mut runtime_guard = self.core.runtime.lock().await;
        if runtime_guard.is_some() {
            return Ok(());
        }

        // Seed pending/partial attachments from persistent storage.
        self.core.seed_pending_attachments().await?;

        let server_cfg = build_sync_server_config_up_to(
            &self.core.cert_der,
            &self.core.key_pkcs8_der,
            Arc::clone(&self.core.trust_store),
            self.core.config.max_sync_version,
        )?;
        let client_cfg = build_sync_client_config_up_to(
            &self.core.cert_der,
            &self.core.key_pkcs8_der,
            Arc::clone(&self.core.trust_store),
            self.core.config.max_sync_version,
        )?;

        let bind_ip = self
            .core
            .config
            .bind_ip
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));

        let mut endpoint = match self.core.config.sync_port {
            None => {
                let primary = SocketAddr::new(bind_ip, DEFAULT_SYNC_PORT);
                match Endpoint::server(server_cfg.clone(), primary) {
                    Ok(ep) => ep,
                    Err(_) => Endpoint::server(server_cfg, SocketAddr::new(bind_ip, 0))
                        .map_err(|e| SyncError::Network(format!("failed to bind UDP port: {e}")))?,
                }
            }
            Some(port) => Endpoint::server(server_cfg, SocketAddr::new(bind_ip, port))
                .map_err(|e| SyncError::Network(format!("failed to bind UDP port {port}: {e}")))?,
        };
        endpoint.set_default_client_config(client_cfg);

        let actual_port = endpoint
            .local_addr()
            .map_err(|e| SyncError::Network(format!("failed to read local_addr: {e}")))?
            .port();
        self.core
            .active_sync_port
            .store(actual_port, Ordering::SeqCst);

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut tasks = Vec::new();

        // Start mDNS if enabled.
        let advertise_ip = select_advertise_ip(self.core.config.advertise_ip.as_deref(), &[]);
        if let Ok(mut ip) = self.core.advertised_ip.write() {
            *ip = advertise_ip;
        }
        let mdns = if self.core.config.enable_mdns {
            self.core
                .start_mdns(actual_port, advertise_ip, None, shutdown_rx.clone())
        } else {
            None
        };

        // Keep this device findable when the Wi-Fi network or local IP changes.
        if self.core.config.advertise_ip.is_none() && self.core.config.enable_mdns {
            let core_net = Arc::clone(&self.core);
            let mut net_shutdown = shutdown_rx.clone();
            tasks.push(tokio::spawn(async move {
                let mut interval = tokio::time::interval(NETWORK_POLL_INTERVAL);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        _ = net_shutdown.changed() => {
                            if *net_shutdown.borrow() {
                                break;
                            }
                        }
                        _ = interval.tick() => {
                            let Ok(ips) =
                                tokio::task::spawn_blocking(|| discover_local_lan_ipv4s(&[])).await
                            else {
                                continue;
                            };
                            let current = core_net
                                .advertised_ip
                                .read()
                                .map(|ip| *ip)
                                .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
                            if let Some(new_ip) = changed_lan_ip(current, &ips) {
                                core_net.apply_network_change(new_ip).await;
                            }
                        }
                    }
                }
            }));
        }

        // Main QUIC accept loop.
        {
            let core_accept = Arc::clone(&self.core);
            let ep_accept = endpoint.clone();
            let mut accept_shutdown = shutdown_rx.clone();
            tasks.push(tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        _ = accept_shutdown.changed() => {
                            if *accept_shutdown.borrow() {
                                break;
                            }
                        }
                        incoming_opt = ep_accept.accept() => {
                            let Some(incoming) = incoming_opt else { break; };
                            let core_conn = Arc::clone(&core_accept);
                            let conn_shutdown = accept_shutdown.clone();
                            tokio::spawn(async move {
                                match incoming.await {
                                    Ok(conn) => {
                                        core_conn.handle_established_connection(conn, false, None, conn_shutdown).await;
                                    }
                                    Err(e) => {
                                        debug!("rejected incoming sync handshake: {e}");
                                    }
                                }
                            });
                        }
                    }
                }
            }));
        }

        // Periodic reconnect / `last_addr` fallback loop.
        {
            let core_reconn = Arc::clone(&self.core);
            let ep_reconn = endpoint.clone();
            let mut reconn_shutdown = shutdown_rx.clone();
            tasks.push(tokio::spawn(async move {
                let mut interval = tokio::time::interval(RECONNECT_POLL_INTERVAL);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        biased;
                        _ = reconn_shutdown.changed() => {
                            if *reconn_shutdown.borrow() {
                                break;
                            }
                        }
                        _ = interval.tick() => {
                            core_reconn.connect_known_offline_peers(&ep_reconn, &reconn_shutdown).await;
                        }
                    }
                }
            }));
        }

        // Pairing event & confirmation consumer task.
        let (pairing_confirm_tx, mut pairing_confirm_rx) =
            mpsc::unbounded_channel::<PairingConfirmationRequest>();
        let (pairing_event_tx, mut pairing_event_rx) =
            mpsc::unbounded_channel::<PairingTaskEvent>();
        {
            let core_pair = Arc::clone(&self.core);
            let mut pair_shutdown = shutdown_rx.clone();
            tasks.push(tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        _ = pair_shutdown.changed() => {
                            if *pair_shutdown.borrow() {
                                break;
                            }
                        }
                        Some(req) = pairing_confirm_rx.recv() => {
                            {
                                let mut map = core_pair.pending_confirmations.lock().await;
                                map.insert(req.session_id.clone(), req.respond);
                            }
                            let _ = core_pair.events_tx.send(EngineEvent::PairingConfirmationNeeded {
                                session_id: req.session_id,
                                peer_name: req.peer_name,
                                sas_code: req.sas_code,
                                previously_revoked: req.previously_revoked,
                            });
                        }
                        Some(evt) = pairing_event_rx.recv() => {
                            core_pair.handle_pairing_task_event(evt).await;
                        }
                    }
                }
            }));
        }

        *runtime_guard = Some(RunningState {
            endpoint,
            mdns,
            shutdown_tx,
            tasks,
            pairing_host: None,
            pairing_client: None,
            pairing_confirm_tx,
            pairing_event_tx,
        });

        // Files left to delete when the app was closed.
        let core = Arc::clone(&self.core);
        tokio::spawn(async move { core.run_file_deletions().await });

        info!(
            "LocalChatEngine started on UDP port {} (device {})",
            actual_port,
            hex::encode(&self.core.device_id[..6])
        );
        Ok(())
    }

    /// Release UDP sockets and mDNS, cancel any active pairing, abort active transfers while
    /// preserving `.part` files on disk, and keep `redb` open until drop.
    pub async fn stop(&self) {
        let running = {
            let mut guard = self.core.runtime.lock().await;
            guard.take()
        };
        let Some(mut state) = running else {
            return;
        };

        if let Some(host) = state.pairing_host.take() {
            host.cancel();
        }
        if let Some(client) = state.pairing_client.take() {
            client.cancel();
        }
        {
            let mut conf = self.core.pending_confirmations.lock().await;
            conf.clear();
        }

        let _ = state.shutdown_tx.send(true);
        self.core.downloads.lock().await.clear();
        self.core.dial_states.lock().await.clear();

        // Close all active peer connections and notify UI.
        let closed_peers: Vec<DeviceId> = {
            let mut peers = self.core.active_peers.lock().await;
            let ids: Vec<DeviceId> = peers.keys().copied().collect();
            for (_, session) in peers.drain() {
                session.conn.close(VarInt::from_u32(0), b"engine stopped");
            }
            ids
        };
        if let Ok(mut online) = self.core.online_peer_ids.write() {
            online.clear();
        }
        for device_id in closed_peers {
            let _ = self.core.events_tx.send(EngineEvent::PeerStatusChanged {
                device_id,
                online: false,
            });
        }

        state.endpoint.close(VarInt::from_u32(0), b"engine stopped");
        let _ = tokio::time::timeout(Duration::from_millis(200), state.endpoint.wait_idle()).await;

        for handle in state.tasks {
            handle.abort();
        }

        if let Some(mdns) = state.mdns {
            let _ = tokio::task::spawn_blocking(move || mdns.shutdown()).await;
        }

        self.core.active_sync_port.store(0, Ordering::SeqCst);
        info!("LocalChatEngine stopped");
    }

    /// Persist a new local text message and broadcast it to connected peers.
    pub async fn send_text(&self, text: String) -> Result<MessageRecord, SyncError> {
        if text.len() > MAX_TEXT_MESSAGE_BYTES {
            return Err(SyncError::LimitExceeded(format!(
                "text length {} exceeds {MAX_TEXT_MESSAGE_BYTES}",
                text.len()
            )));
        }
        if text.trim().is_empty() {
            return Err(SyncError::InvalidInput("text message cannot be empty".into()));
        }

        let storage = Arc::clone(&self.core.storage);
        let record = tokio::task::spawn_blocking(move || {
            storage.insert_local_message(MessageBody::Text { content: text })
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        let _ = self.core.events_tx.send(EngineEvent::MessageAdded {
            record: record.clone(),
            blob: None,
        });
        self.core.broadcast_new_message(record.clone()).await;
        Ok(record)
    }

    /// Hash an outgoing file incrementally (`64 KiB` streaming `BLAKE3`), record metadata in `redb`
    /// without copying binary data into the database, and broadcast to connected peers.
    pub async fn send_attachment(
        &self,
        source_locator: String,
        original_name: String,
        mime_type: Option<String>,
        caption: Option<String>,
    ) -> Result<(MessageRecord, LocalBlobEntry), SyncError> {
        if let Some(ref c) = caption {
            if c.len() > MAX_CAPTION_BYTES {
                return Err(SyncError::LimitExceeded(format!(
                    "caption length {} exceeds {MAX_CAPTION_BYTES}",
                    c.len()
                )));
            }
        }

        let storage = Arc::clone(&self.core.storage);
        let blob_sink = Arc::clone(&self.core.blob_sink);
        let transfer = Arc::clone(&self.core.transfer);

        let (record, blob_entry) = tokio::task::spawn_blocking(
            move || -> Result<(MessageRecord, LocalBlobEntry), SyncError> {
                let size_bytes = blob_sink.resolve_source_meta(&source_locator)?;
                if size_bytes > MAX_FILE_SIZE_BYTES {
                    return Err(SyncError::LimitExceeded(format!(
                        "attachment size {size_bytes} exceeds {MAX_FILE_SIZE_BYTES}"
                    )));
                }

                let mut reader = blob_sink.open_blob_reader(&source_locator)?;
                let blake3 = hash_blob_reader(&mut *reader, size_bytes)?;

                let cleaned_orig: String =
                    original_name.chars().filter(|c| !c.is_control()).collect();
                let truncated_orig = truncate_utf8(&cleaned_orig, MAX_ORIGINAL_NAME_BYTES).to_string();
                let sanitized_name = sanitize_filename(&truncated_orig, &blake3);
                let final_orig = if truncated_orig.is_empty() {
                    sanitized_name.clone()
                } else {
                    truncated_orig
                };
                let sanitized_mime = sanitize_mime_type(mime_type.as_deref(), &sanitized_name);
                let normalized_caption = caption.filter(|c| !c.trim().is_empty());

                let blob_entry = LocalBlobEntry {
                    blake3,
                    size_bytes,
                    local_locator: source_locator,
                    state: BlobState::Available,
                    updated_at_ms: now_unix_ms(),
                };
                storage.upsert_blob(&blob_entry)?;
                transfer.set_cancelled(blake3, false)?;

                let meta = AttachmentMeta {
                    original_name: final_orig,
                    sanitized_name,
                    size_bytes,
                    mime_type: sanitized_mime,
                    blake3,
                    caption: normalized_caption,
                };
                let record = storage.insert_local_message(MessageBody::Attachment(meta))?;
                Ok((record, blob_entry))
            },
        )
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        let _ = self.core.events_tx.send(EngineEvent::MessageAdded {
            record: record.clone(),
            blob: Some(blob_entry.clone()),
        });
        self.core.broadcast_new_message(record.clone()).await;
        // Peers may remember that we did not have (or had changed) a file with this content.
        self.core.announce_blob_available(blob_entry.blake3).await;
        Ok((record, blob_entry))
    }

    /// List up to `limit` (clamped `1..=200`) chronological messages strictly before `before_msg_id`,
    /// paired with each attachment's current [`LocalBlobEntry`].
    pub async fn list_messages(
        &self,
        before_msg_id: Option<[u8; 16]>,
        limit: usize,
    ) -> Result<Vec<(MessageRecord, Option<LocalBlobEntry>)>, SyncError> {
        let storage = Arc::clone(&self.core.storage);
        tokio::task::spawn_blocking(move || {
            with_blobs(&storage, storage.list_messages(before_msg_id, limit)?)
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?
    }

    /// Like [`Self::list_messages`], but strictly after `after_msg_id` (`None`: from the first one).
    /// An unknown cursor is an error, not an empty page.
    pub async fn list_messages_after(
        &self,
        after_msg_id: Option<[u8; 16]>,
        limit: usize,
    ) -> Result<Vec<(MessageRecord, Option<LocalBlobEntry>)>, SyncError> {
        let storage = Arc::clone(&self.core.storage);
        tokio::task::spawn_blocking(move || {
            with_blobs(&storage, storage.list_messages_after(after_msg_id, limit)?)
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?
    }

    /// Messages written on `origin` after its sequence `after_origin_seq`, deleted ones included.
    /// Sequences have no gaps, so following them neither loses nor repeats messages, even those
    /// written offline that arrive late.
    pub async fn list_messages_by_origin_after(
        &self,
        origin: DeviceId,
        after_origin_seq: u64,
        limit: usize,
    ) -> Result<Vec<(MessageRecord, Option<LocalBlobEntry>)>, SyncError> {
        let storage = Arc::clone(&self.core.storage);
        tokio::task::spawn_blocking(move || {
            let records = storage.list_messages_by_origin_after(&origin, after_origin_seq, limit)?;
            with_blobs(&storage, records)
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?
    }

    /// Files being sent or received right now.
    pub fn active_transfers(&self) -> u32 {
        self.core.transfer.active_transfer_count()
    }

    /// List all trusted peers with live online status.
    pub async fn list_peers(&self) -> Result<Vec<PeerInfo>, SyncError> {
        let storage = Arc::clone(&self.core.storage);
        let online_ids: Vec<DeviceId> = self
            .core
            .online_peer_ids
            .read()
            .map(|g| g.keys().copied().collect())
            .unwrap_or_default();

        tokio::task::spawn_blocking(move || {
            let peers = storage.trusted_peers()?;
            let nicknames = storage.chat_meta()?.nicknames;
            Ok(peers
                .into_iter()
                .map(|p| PeerInfo {
                    online: online_ids.contains(&p.device_id),
                    device_id: p.device_id,
                    display_name: nicknames
                        .get(&p.device_id)
                        .unwrap_or(&p.display_name)
                        .clone(),
                    device_name: p.display_name,
                    cert_sha256: p.cert_sha256,
                    last_addr: p.last_addr,
                    paired_at_ms: p.paired_at_ms,
                })
                .collect())
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?
    }

    /// Deliveries, cancellations and nicknames known by this device.
    pub async fn chat_meta(&self) -> Result<ChatMeta, SyncError> {
        let storage = Arc::clone(&self.core.storage);
        tokio::task::spawn_blocking(move || storage.chat_meta())
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?
            .map_err(SyncError::from)
    }

    /// Delete a message on the devices of `scope`. The ones that are off, or have an older version,
    /// do it when they come back; any other device relays the order. With `delete_files`, each one
    /// also deletes the file, but only if it received it and still keeps it unchanged in its folder
    /// for received files. `chosen_file` is the file the person agreed to delete on this device.
    ///
    /// Returns what happened here, or `None` if this device was not included or no longer had it.
    pub async fn delete_message(
        &self,
        msg_id: [u8; 16],
        scope: DeletionScope,
        delete_files: bool,
        chosen_file: Option<String>,
    ) -> Result<Option<DeletionOutcome>, SyncError> {
        let done = self.delete_all(vec![msg_id], scope, delete_files, chosen_file).await?;
        Ok(done.here.first().copied())
    }

    /// [`Self::delete_message`] for several messages at once, always with the strict rules about
    /// files: only what this app received and nobody edited, never asking anything.
    pub async fn delete_messages(
        &self,
        msg_ids: Vec<[u8; 16]>,
        scope: DeletionScope,
        delete_files: bool,
    ) -> Result<BatchDeletion, SyncError> {
        self.delete_all(msg_ids, scope, delete_files, None).await
    }

    async fn delete_all(
        &self,
        msg_ids: Vec<[u8; 16]>,
        scope: DeletionScope,
        delete_files: bool,
        chosen_file: Option<String>,
    ) -> Result<BatchDeletion, SyncError> {
        let core = &self.core;
        let storage = Arc::clone(&core.storage);
        let issued = tokio::task::spawn_blocking(move || {
            storage.issue_deletions(&msg_ids, scope, delete_files, chosen_file)
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;
        let count = issued.len();
        if count == 0 {
            return Ok(BatchDeletion::default());
        }
        let _ = core.events_tx.send(EngineEvent::ChatMetaChanged);
        core.wake_deletions().await;
        let applied: Vec<AppliedDeletion> = issued.into_iter().filter_map(|(_, a)| a).collect();
        core.after_deletions(&applied).await?;
        if applied.iter().any(|a| a.outcome.is_none()) {
            core.run_file_deletions().await;
        }
        let mut ended = core.file_deletions.lock().unwrap_or_else(|e| e.into_inner());
        let here = applied
            .iter()
            .map(|a| {
                // Without an answer, saving the result failed and it will be tried again on opening.
                a.outcome
                    .or_else(|| ended.remove(&a.order_id))
                    .unwrap_or(DeletionOutcome::FileFailed)
            })
            .collect();
        Ok(BatchDeletion { count, here })
    }

    /// Stop listing every answered deletion; the ones waiting for a device stay.
    pub async fn dismiss_answered_deletions(&self) -> Result<(), SyncError> {
        let storage = Arc::clone(&self.core.storage);
        tokio::task::spawn_blocking(move || storage.dismiss_answered_deletions())
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;
        let _ = self.core.events_tx.send(EngineEvent::ChatMetaChanged);
        Ok(())
    }

    /// Stop listing an answered deletion of [`ChatMeta::deletions`].
    pub async fn dismiss_deletion(&self, order_id: [u8; 16]) -> Result<(), SyncError> {
        let storage = Arc::clone(&self.core.storage);
        tokio::task::spawn_blocking(move || storage.dismiss_deletion(&order_id))
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;
        let _ = self.core.events_tx.send(EngineEvent::ChatMetaChanged);
        Ok(())
    }

    /// Stop sending and receiving an attachment until [`Self::retry_blob_download`].
    pub async fn cancel_transfer(&self, blake3: [u8; 32]) -> Result<(), SyncError> {
        self.core.stop_transfers(blake3).await?;
        let _ = self.core.events_tx.send(EngineEvent::ChatMetaChanged);
        Ok(())
    }

    /// Look for disconnected peers right now and send again whatever the others did not confirm.
    pub async fn retry_delivery(&self) -> Result<(), SyncError> {
        let core = &self.core;
        core.dial_states.lock().await.clear();
        let running = {
            let guard = core.runtime.lock().await;
            guard
                .as_ref()
                .map(|s| (s.endpoint.clone(), s.shutdown_tx.subscribe()))
        };
        let Some((endpoint, shutdown_rx)) = running else {
            return Err(SyncError::NotRunning);
        };
        core.connect_known_offline_peers(&endpoint, &shutdown_rx).await;

        let acks = self.chat_meta().await?.acks;
        let own: Vec<(DeviceId, u64)> = core.read_capped_version_vector().await?;
        let sessions: Vec<(DeviceId, mpsc::Sender<ControlMessage>)> = core
            .active_peers
            .lock()
            .await
            .iter()
            .map(|(id, s)| (*id, s.control_tx.clone()))
            .collect();
        for (peer, tx) in sessions {
            let mut vector: BTreeMap<DeviceId, u64> = own.iter().copied().collect();
            vector.insert(core.device_id, acks.get(&peer).copied().unwrap_or(0));
            core.enqueue_delta_batches(&tx, peer, &vector).await?;
        }
        Ok(())
    }

    /// Name shown on this device for `device_id`; empty goes back to the announced one.
    pub async fn set_nickname(&self, device_id: DeviceId, name: String) -> Result<(), SyncError> {
        let storage = Arc::clone(&self.core.storage);
        tokio::task::spawn_blocking(move || storage.set_nickname(device_id, &name))
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;
        let _ = self.core.events_tx.send(EngineEvent::ChatMetaChanged);
        Ok(())
    }

    /// Change the name this device announces to the others.
    pub async fn set_display_name(&self, name: String) -> Result<String, SyncError> {
        if name.trim().is_empty() {
            return Err(SyncError::InvalidInput("Escribe un nombre.".into()));
        }
        let core = &self.core;
        let storage = Arc::clone(&core.storage);
        let saved = tokio::task::spawn_blocking(move || storage.set_display_name(&name))
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;
        if let Ok(mut current) = core.display_name.write() {
            *current = saved.clone();
        }

        // Names travel when connecting: reconnect now unless that would interrupt something.
        let pairing = core.runtime.lock().await.as_ref().is_some_and(|s| {
            s.pairing_host.is_some() || s.pairing_client.is_some()
        });
        if !pairing && core.transfer.active_transfer_count() == 0 {
            for session in core.active_peers.lock().await.values() {
                session.conn.close(VarInt::from_u32(0), b"renamed");
            }
            let ip = core.advertised_ip.read().ok().map(|ip| *ip);
            if let Some(ip) = ip {
                core.apply_network_change(ip).await;
            }
        }
        Ok(saved)
    }

    /// Lookup a local blob entry by its `BLAKE3` digest.
    pub async fn get_blob(&self, blake3: [u8; 32]) -> Result<Option<LocalBlobEntry>, SyncError> {
        let storage = Arc::clone(&self.core.storage);
        tokio::task::spawn_blocking(move || storage.get_blob(&blake3))
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?
            .map_err(SyncError::from)
    }

    /// Open a separate ephemeral UDP port `0` (`localchat-pair/2`) for pairing (`60 s` TTL)
    /// and advertise `pair_port` via mDNS while open.
    pub async fn start_pairing(&self) -> Result<PairingPayload, SyncError> {
        let mut runtime_guard = self.core.runtime.lock().await;
        let state = runtime_guard.as_mut().ok_or(SyncError::NotRunning)?;

        // Close any previous pairing window first.
        if let Some(prev) = state.pairing_host.take() {
            prev.cancel();
        }

        let observed_ips = state
            .mdns
            .as_ref()
            .map(|m| m.observed_ipv4s())
            .unwrap_or_default();
        let advertise_ip =
            select_advertise_ip(self.core.config.advertise_ip.as_deref(), &observed_ips);
        let bind_ip = self
            .core
            .config
            .bind_ip
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));

        let (payload, handle) = spawn_pairing_host(PairingHostParams {
            bind_ip,
            advertise_ip,
            local_device_id: self.core.device_id,
            local_display_name: self.core.display_name(),
            local_sync_port: self.core.active_sync_port.load(Ordering::SeqCst),
            local_cert_der: self.core.cert_der.clone(),
            local_key_pkcs8_der: self.core.key_pkcs8_der.clone(),
            trust_store: Arc::clone(&self.core.trust_store),
            ttl: self.core.config.pairing_ttl,
            confirm_timeout: self.core.config.pairing_confirm_timeout,
            ip_cooldown: self.core.config.pairing_ip_cooldown,
            confirm_tx: state.pairing_confirm_tx.clone(),
            event_tx: state.pairing_event_tx.clone(),
        })?;

        let sync_port = self.core.active_sync_port.load(Ordering::SeqCst);
        if let Some(ref mdns) = state.mdns {
            if let Err(e) = mdns.update_announcement(sync_port, Some(handle.ephemeral_port)) {
                warn!("failed to advertise pair_port in mDNS: {e}");
            }
        }

        state.pairing_host = Some(handle);
        Ok(payload)
    }

    /// Cancel an active host pairing window and/or outgoing pairing attempt.
    pub async fn cancel_pairing(&self) {
        let mut runtime_guard = self.core.runtime.lock().await;
        if let Some(state) = runtime_guard.as_mut() {
            if let Some(host) = state.pairing_host.take() {
                host.cancel();
                let sync_port = self.core.active_sync_port.load(Ordering::SeqCst);
                if let Some(ref mdns) = state.mdns {
                    let _ = mdns.update_announcement(sync_port, None);
                }
            }
            if let Some(client) = state.pairing_client.take() {
                client.cancel();
            }
        }
        let mut conf = self.core.pending_confirmations.lock().await;
        conf.clear();
    }

    /// Confirm or reject the exporter-bound 6-digit SAS for a pending pairing session.
    pub async fn confirm_pairing(&self, session_id: &str, accept: bool) -> Result<(), SyncError> {
        let sender = {
            let mut conf = self.core.pending_confirmations.lock().await;
            conf.remove(session_id)
        };
        let Some(tx) = sender else {
            return Err(SyncError::NotFound(format!(
                "no pending pairing confirmation for session '{session_id}'"
            )));
        };
        tx.send(accept)
            .map_err(|_| SyncError::Pairing("pairing session already terminated".into()))
    }

    /// Initiate QR pairing using a `localchat-pair://v1?...` URI (strictly pinned to `host_fp`).
    pub async fn pair_with_qr(&self, qr_uri: &str) -> Result<String, SyncError> {
        let parsed = parse_qr_uri(qr_uri)?;
        if !self.core.is_reachable_here(parsed.addr.ip()) {
            return Err(SyncError::InvalidInput(
                "Ese código QR lleva a una dirección que no es de tu red local.".into(),
            ));
        }
        let mut runtime_guard = self.core.runtime.lock().await;
        let state = runtime_guard.as_mut().ok_or(SyncError::NotRunning)?;

        if let Some(prev) = state.pairing_client.take() {
            prev.cancel();
        }

        let handle = spawn_pairing_client(
            PairingClientParams {
                local_device_id: self.core.device_id,
                local_display_name: self.core.display_name(),
                local_sync_port: self.core.active_sync_port.load(Ordering::SeqCst),
                local_cert_der: self.core.cert_der.clone(),
                local_key_pkcs8_der: self.core.key_pkcs8_der.clone(),
                trust_store: Arc::clone(&self.core.trust_store),
                confirm_timeout: self.core.config.pairing_confirm_timeout,
                confirm_tx: state.pairing_confirm_tx.clone(),
                event_tx: state.pairing_event_tx.clone(),
            },
            PairingClientTarget::Qr(parsed),
        )?;

        let session_id = handle.session_id.clone();
        state.pairing_client = Some(handle);
        Ok(session_id)
    }

    /// Initiate manual pairing using a `host:pair_port` address and 8-character Base32 code.
    pub async fn pair_with_manual(
        &self,
        addr: &str,
        manual_code: &str,
    ) -> Result<String, SyncError> {
        let socket_addr: SocketAddr = addr
            .trim()
            .parse()
            .map_err(|_| {
                SyncError::InvalidInput(
                    "La dirección no es válida. Escríbela como 192.168.1.25:51234.".into(),
                )
            })?;
        if socket_addr.port() == 0 {
            return Err(SyncError::InvalidInput(
                "El puerto de la dirección no puede ser 0.".into(),
            ));
        }

        let mut runtime_guard = self.core.runtime.lock().await;
        let state = runtime_guard.as_mut().ok_or(SyncError::NotRunning)?;

        if let Some(prev) = state.pairing_client.take() {
            prev.cancel();
        }

        let handle = spawn_pairing_client(
            PairingClientParams {
                local_device_id: self.core.device_id,
                local_display_name: self.core.display_name(),
                local_sync_port: self.core.active_sync_port.load(Ordering::SeqCst),
                local_cert_der: self.core.cert_der.clone(),
                local_key_pkcs8_der: self.core.key_pkcs8_der.clone(),
                trust_store: Arc::clone(&self.core.trust_store),
                confirm_timeout: self.core.config.pairing_confirm_timeout,
                confirm_tx: state.pairing_confirm_tx.clone(),
                event_tx: state.pairing_event_tx.clone(),
            },
            PairingClientTarget::Manual {
                addr: socket_addr,
                manual_code: manual_code.to_string(),
            },
        )?;

        let session_id = handle.session_id.clone();
        state.pairing_client = Some(handle);
        Ok(session_id)
    }

    /// List peers currently advertising an open pairing port via mDNS.
    pub fn list_pairing_hosts(&self) -> Vec<DiscoveredPairingHost> {
        let Ok(guard) = self.core.discovered_peers.read() else {
            return Vec::new();
        };
        guard
            .values()
            .filter_map(|p| {
                if p.device_id == self.core.device_id {
                    return None;
                }
                let pair_addr = p.pair_addr?;
                Some(DiscoveredPairingHost {
                    device_id: p.device_id,
                    display_name: p
                        .display_name
                        .clone()
                        .unwrap_or_else(|| format!("lc-{}", hex::encode(&p.device_id[..6]))),
                    pair_addr,
                })
            })
            .collect()
    }

    /// Revoke a peer: moves it to `revoked_peers`, updates live mTLS verifiers immediately,
    /// closes any active QUIC session with `ERR_REVOKED`, and blocks future messages or
    /// transitive relays originating from that device (preserving historical messages).
    pub async fn revoke_peer(&self, device_id: DeviceId) -> Result<(), SyncError> {
        let storage = Arc::clone(&self.core.storage);
        let known_fp = tokio::task::spawn_blocking(move || -> Result<Option<[u8; 32]>, SyncError> {
            let fp = storage.get_trusted_peer(device_id)?.map(|p| p.cert_sha256);
            storage.revoke_peer(device_id)?;
            Ok(fp)
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        self.core.trust_store.revoke(device_id, known_fp);
        self.core.transfer.clear_negative_cache_for_peer(&device_id);

        let removed = {
            let mut peers = self.core.active_peers.lock().await;
            peers.remove(&device_id)
        };
        if let Some(session) = removed {
            session
                .conn
                .close(VarInt::from_u32(ERR_REVOKED), b"peer revoked");
            if let Ok(mut online) = self.core.online_peer_ids.write() {
                online.remove(&device_id);
            }
            let _ = self.core.events_tx.send(EngineEvent::PeerStatusChanged {
                device_id,
                online: false,
            });
        }

        // Re-evaluate pending attachments in case all remaining trusted peers already reported Unavailable.
        let pending: Vec<AttachmentMeta> = {
            let map = self.core.pending_attachments.lock().await;
            map.values().cloned().collect()
        };
        for meta in pending {
            let _ = self
                .core
                .transfer
                .evaluate_unavailable_at_source(meta.blake3, meta.size_bytes)
                .await;
        }

        Ok(())
    }

    /// Clear the in-memory per-peer negative cache for `blake3` and query all currently
    /// connected peers to download or resume the attachment.
    pub async fn retry_blob_download(&self, blake3: [u8; 32]) -> Result<(), SyncError> {
        self.core.transfer.clear_negative_cache_for(&blake3);
        if self.core.set_cancelled(blake3, false).await? {
            let _ = self.core.events_tx.send(EngineEvent::ChatMetaChanged);
        }

        let storage = Arc::clone(&self.core.storage);
        let sink = Arc::clone(&self.core.blob_sink);
        let (meta, have_it) = tokio::task::spawn_blocking(move || -> Result<_, SyncError> {
            let mut have_it = false;
            let meta = storage
                .find_attachment_by_blake3(&blake3)?
                .ok_or_else(|| SyncError::NotFound("attachment metadata not found".into()))?;
            if let Some(existing) = storage.get_blob(&blake3)? {
                let stale = match existing.state {
                    BlobState::UnavailableAtSource | BlobState::SourceChanged => true,
                    // The user moved or deleted the received file.
                    BlobState::Available => {
                        !sink.blob_exists_with_size(&existing.local_locator, meta.size_bytes)
                    }
                    BlobState::Partial { .. } => false,
                };
                have_it = existing.state == BlobState::Available && !stale;
                if stale {
                    let _ = storage.delete_blob(&blake3)?;
                }
            }
            Ok((meta, have_it))
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        if have_it {
            // It is the others who are missing it: this makes them ask again.
            self.core.announce_blob_available(blake3).await;
            return Ok(());
        }

        {
            let mut pending = self.core.pending_attachments.lock().await;
            pending.insert(blake3, meta.clone());
        }

        if self.core.connected_peers().await.is_empty() {
            let _ = self.core.events_tx.send(EngineEvent::BlobDownloadFailed {
                blake3,
                message: "No hay otro equipo conectado. La descarga empezará cuando se conecte."
                    .into(),
            });
            return Ok(());
        }
        self.core.kick_download(meta, true).await;
        Ok(())
    }

    /// React to a new local IP address: announce it, drop an open pairing window (its QR points to
    /// the old address) and reconnect. Called by the network watcher.
    pub async fn apply_network_change(&self, new_ip: IpAddr) {
        self.core.apply_network_change(new_ip).await;
    }

    /// Inject a discovered peer address (used by loopback integration tests without UDP 5353
    /// mDNS collisions, or as a manual peer hint).
    pub async fn inject_discovered_peer(&self, peer: DiscoveredPeer) {
        self.core
            .handle_discovery_event(DiscoveryEvent::PeerDiscovered(peer))
            .await;
    }

    /// Return the live `TrustStore` handle (primarily for testing and diagnostics).
    pub fn trust_store(&self) -> Arc<TrustStore> {
        Arc::clone(&self.core.trust_store)
    }

    /// Access the underlying `Storage` handle.
    pub fn storage(&self) -> Arc<Storage> {
        Arc::clone(&self.core.storage)
    }
}

/// Queue a part of something long once the previous ones are on their way. `false` if the
/// connection ended.
async fn send_history(tx: &mpsc::Sender<ControlMessage>, msg: ControlMessage) -> bool {
    while tx.max_capacity() - tx.capacity() >= MAX_QUEUED_HISTORY {
        if tx.is_closed() {
            return false;
        }
        tokio::time::sleep(QUEUED_HISTORY_STEP).await;
    }
    tx.send(msg).await.is_ok()
}

/// Pair each record with what is known here about its attachment.
fn with_blobs(
    storage: &Storage,
    records: Vec<MessageRecord>,
) -> Result<Vec<(MessageRecord, Option<LocalBlobEntry>)>, SyncError> {
    let mut out = Vec::with_capacity(records.len());
    for rec in records {
        let blob = match &rec.body {
            MessageBody::Attachment(meta) => storage.get_blob(&meta.blake3)?,
            MessageBody::Text { .. } => None,
        };
        out.push((rec, blob));
    }
    Ok(out)
}

impl EngineCore {
    fn display_name(&self) -> String {
        self.display_name
            .read()
            .map(|n| n.clone())
            .unwrap_or_default()
    }

    async fn set_cancelled(&self, blake3: [u8; 32], cancelled: bool) -> Result<bool, SyncError> {
        let transfer = Arc::clone(&self.transfer);
        tokio::task::spawn_blocking(move || transfer.set_cancelled(blake3, cancelled))
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?
    }

    async fn stop_transfers(&self, blake3: [u8; 32]) -> Result<(), SyncError> {
        self.set_cancelled(blake3, true).await?;
        self.forget_transfer(&blake3).await;
        Ok(())
    }

    async fn forget_transfer(&self, blake3: &[u8; 32]) {
        self.pending_attachments.lock().await.remove(blake3);
        // A task without its slot ends by itself.
        if let Some(slot) = self.downloads.lock().await.remove(blake3) {
            slot.notify.notify_one();
        }
    }

    /// Finish what the database cannot do when messages are deleted here. Everything goes in one
    /// event: one for each message would overflow the channel.
    async fn after_deletions(&self, applied: &[AppliedDeletion]) -> Result<(), SyncError> {
        let msg_ids: Vec<_> = applied.iter().filter(|a| a.was_visible).map(|a| a.msg_id).collect();
        let unused: Vec<[u8; 32]> = applied.iter().filter_map(|a| a.unused_blob).collect();
        if !msg_ids.is_empty() {
            let _ = self.events_tx.send(EngineEvent::MessagesRemoved { msg_ids });
        }
        if unused.is_empty() {
            return Ok(());
        }
        let transfer = Arc::clone(&self.transfer);
        let hashes = unused.clone();
        tokio::task::spawn_blocking(move || transfer.cancel_all(&hashes))
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;
        for blake3 in &unused {
            self.forget_transfer(blake3).await;
        }
        let staging = self.config.staging_dir.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for blake3 in &unused {
                let _ = fs::remove_file(staging.join(part_file_name(blake3)));
            }
        })
        .await;
        Ok(())
    }

    /// Delete the files whose message is already gone, and note how each one ended.
    async fn run_file_deletions(&self) {
        // One at a time. What only deletes text does not wait here.
        let _working = self.deleting_files.lock().await;
        let storage = Arc::clone(&self.storage);
        let sink = Arc::clone(&self.blob_sink);
        let done = tokio::task::spawn_blocking(move || {
            let mut done = Vec::new();
            let tasks = storage.file_tasks().unwrap_or_else(|e| {
                warn!("could not read the files left to delete: {e}");
                Vec::new()
            });
            for task in tasks {
                let outcome = if task.chosen_here {
                    sink.remove_file(&task.locator, true)
                } else {
                    match is_unchanged(&*sink, &task.locator, &task.blake3) {
                        Ok(true) => sink.remove_file(&task.locator, false),
                        Ok(false) => DeletionOutcome::KeptEdited,
                        Err(SinkError::NotFound(_)) => DeletionOutcome::FileMissing,
                        Err(e) => {
                            warn!("could not check a file before deleting it: {e}");
                            DeletionOutcome::FileFailed
                        }
                    }
                };
                match storage.finish_file_task(&task, outcome) {
                    Ok(()) => {
                        done.push((task.order_id, outcome));
                    }
                    Err(e) => warn!("could not save the result of a deletion: {e}"),
                }
            }
            done
        })
        .await
        .unwrap_or_default();
        if done.is_empty() {
            return;
        }
        {
            let mut ended = self.file_deletions.lock().unwrap_or_else(|e| e.into_inner());
            // Nobody asks for those of other devices, nor for the ones left from another day.
            if ended.len() > MAX_ENDED_DELETIONS {
                ended.clear();
            }
            ended.extend(done);
        }
        let _ = self.events_tx.send(EngineEvent::ChatMetaChanged);
        self.wake_deletions().await;
    }

    /// There is something new about deletions to tell, or to ask, every peer that understands them.
    async fn wake_deletions(&self) {
        for session in self.active_peers.lock().await.values() {
            session.deletions.notify_one();
        }
    }

    async fn deletion_log(&self) -> Result<DeletionLog, SyncError> {
        let storage = Arc::clone(&self.storage);
        tokio::task::spawn_blocking(move || storage.deletion_log())
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?
            .map_err(SyncError::from)
    }

    /// Send a peer the deletions it does not know yet and ask it for the missing originals.
    async fn share_deletions(
        &self,
        control_tx: &mpsc::Sender<ControlMessage>,
        known: &Mutex<PeerDeletions>,
    ) -> Result<(), SyncError> {
        let storage = Arc::clone(&self.storage);
        let (log, missing) = tokio::task::spawn_blocking(move || -> Result<_, StorageError> {
            Ok((storage.deletion_log()?, storage.missing_originals()?))
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        // Not held while sending: the reader needs it, and the peer may be waiting for us to read.
        let (mut orders, results, ask) = {
            let mut known = known.lock().await;
            let orders: Vec<_> = log
                .orders
                .iter()
                .filter(|o| !known.orders.contains(&o.order_id))
                .cloned()
                .collect();
            let results: Vec<_> = log
                .results
                .iter()
                .filter(|r| !known.results.contains(&(r.order_id, r.device_id)))
                .copied()
                .collect();
            known.note(&log);
            let ask: Vec<[u8; 16]> = missing
                .into_iter()
                .filter(|id| known.requested.insert(*id))
                .collect();
            (orders, results, ask)
        };
        // Orders first: a result means nothing without its order. The ones given together travel in
        // the same frame, because they are obeyed together.
        orders.sort_by_key(|o| (o.created_at_ms, o.issuer, o.order_id));
        let mut frame: Vec<core_storage::DeletionOrder> = Vec::new();
        for batch in orders.chunk_by(|a, b| (a.created_at_ms, a.issuer) == (b.created_at_ms, b.issuer)) {
            for part in batch.chunks(MAX_DELETIONS_PER_FRAME) {
                if frame.len() + part.len() > MAX_DELETIONS_PER_FRAME {
                    let orders = std::mem::take(&mut frame);
                    let part = ControlMessage::Deletions { orders, results: Vec::new() };
                    send_history(control_tx, part).await;
                }
                frame.extend_from_slice(part);
            }
        }
        if !frame.is_empty() {
            let part = ControlMessage::Deletions { orders: frame, results: Vec::new() };
            send_history(control_tx, part).await;
        }
        for part in results.chunks(MAX_DELETIONS_PER_FRAME) {
            let part = ControlMessage::Deletions { orders: Vec::new(), results: part.to_vec() };
            send_history(control_tx, part).await;
        }
        for part in ask.chunks(MAX_ORIGINALS_PER_REQUEST) {
            let part = ControlMessage::OriginalsRequest { msg_ids: part.to_vec() };
            send_history(control_tx, part).await;
        }
        Ok(())
    }

    /// Obey and keep what a peer knows about deletions.
    async fn receive_deletions(self: &Arc<Self>, log: DeletionLog) -> Result<(), SyncError> {
        let storage = Arc::clone(&self.storage);
        let (applied, changed) =
            tokio::task::spawn_blocking(move || storage.receive_deletions(&log))
                .await
                .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;
        self.after_deletions(&applied).await?;
        if applied.iter().any(|d| d.outcome.is_none()) {
            // A big file takes a while to check: the conversation goes on meanwhile.
            let core = Arc::clone(self);
            tokio::spawn(async move { core.run_file_deletions().await });
        }
        if changed {
            let _ = self.events_tx.send(EngineEvent::ChatMetaChanged);
            self.wake_deletions().await;
        }
        Ok(())
    }

    /// Answer an `OriginalsRequest` with the messages this device still has.
    async fn send_originals(
        &self,
        control_tx: &mpsc::Sender<ControlMessage>,
        peer_id: DeviceId,
        msg_ids: Vec<[u8; 16]>,
    ) -> Result<(), SyncError> {
        let storage = Arc::clone(&self.storage);
        let records = tokio::task::spawn_blocking(move || -> Result<_, StorageError> {
            let mut records = Vec::new();
            for id in &msg_ids {
                records.extend(storage.get_message(id)?);
            }
            storage.hide_deleted_for(&peer_id, &mut records)?;
            records.retain(|r| !r.is_deleted());
            Ok(records)
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        // The largest message fits 14 times in a frame.
        for part in records.chunks(14) {
            let batch = ControlMessage::DeltaBatch { messages: part.to_vec(), has_more: false };
            if !send_history(control_tx, batch).await {
                break;
            }
        }
        Ok(())
    }

    /// Relay a message just received to the other peers, without its content for those that must
    /// delete it.
    async fn relay_message(&self, record: MessageRecord, from_peer: DeviceId) {
        let sessions: Vec<(DeviceId, mpsc::Sender<ControlMessage>)> = self
            .active_peers
            .lock()
            .await
            .iter()
            .filter(|(id, _)| **id != from_peer)
            .map(|(id, s)| (*id, s.control_tx.clone()))
            .collect();
        if sessions.is_empty() {
            return;
        }
        let storage = Arc::clone(&self.storage);
        let _ = tokio::task::spawn_blocking(move || {
            for (id, tx) in sessions {
                let mut copy = [record.clone()];
                if storage.hide_deleted_for(&id, &mut copy).is_ok() {
                    let [copy] = copy;
                    let _ = tx.try_send(ControlMessage::NewMessage(copy));
                }
            }
        })
        .await;
    }

    /// `vector` is what `peer` says it has: note which of our own messages reached it.
    async fn note_peer_vector(&self, peer: DeviceId, vector: &BTreeMap<DeviceId, u64>) {
        let Some(&seq) = vector.get(&self.device_id) else {
            return;
        };
        let storage = Arc::clone(&self.storage);
        let new = tokio::task::spawn_blocking(move || storage.record_peer_ack(peer, seq)).await;
        if matches!(new, Ok(Ok(true))) {
            let _ = self.events_tx.send(EngineEvent::ChatMetaChanged);
        }
    }

    /// Confirm to every connected peer what this device has received. The confirmation is a normal
    /// `DeltaRequest` with our version vector, which every version already understands; a peer with
    /// nothing newer simply does not answer.
    async fn confirm_received(&self) {
        for session in self.active_peers.lock().await.values() {
            session.ack.notify_one();
        }
    }

    async fn seed_pending_attachments(&self) -> Result<(), SyncError> {
        let storage = Arc::clone(&self.storage);
        let sink = Arc::clone(&self.blob_sink);

        let pending_list =
            tokio::task::spawn_blocking(move || -> Result<Vec<AttachmentMeta>, SyncError> {
                let mut found: HashMap<[u8; 32], AttachmentMeta> = HashMap::new();

                // 1. Check all existing partial blobs.
                for partial in storage.list_partial_blobs()? {
                    if let Some(meta) = storage.find_attachment_by_blake3(&partial.blake3)? {
                        found.insert(meta.blake3, meta);
                    }
                }

                // 2. Scan message pages for attachment records still missing. `UnavailableAtSource`
                // is asked again: the source may have the file back, or be reachable now.
                let mut cursor: Option<[u8; 16]> = None;
                loop {
                    let page = storage.list_messages(cursor, 200)?;
                    if page.is_empty() {
                        break;
                    }
                    let oldest_id = page[0].msg_id;
                    for rec in &page {
                        if let MessageBody::Attachment(meta) = &rec.body {
                            if found.contains_key(&meta.blake3) {
                                continue;
                            }
                            match storage.get_blob(&meta.blake3)? {
                                Some(entry) if entry.state == BlobState::Available => {
                                    if !sink.blob_exists_with_size(
                                        &entry.local_locator,
                                        meta.size_bytes,
                                    ) {
                                        // User deleted/moved it; do not silently re-download unless retried.
                                    }
                                }
                                // Asking again could download the whole changed file each time.
                                Some(entry) if entry.state == BlobState::SourceChanged => {}
                                _ => {
                                    found.insert(meta.blake3, meta.clone());
                                }
                            }
                        }
                    }
                    if page.len() < 200 {
                        break;
                    }
                    cursor = Some(oldest_id);
                }

                Ok(found.into_values().collect())
            })
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        let mut guard = self.pending_attachments.lock().await;
        for meta in pending_list {
            if self.transfer.is_cancelled(&meta.blake3) {
                continue;
            }
            guard.insert(meta.blake3, meta);
        }
        Ok(())
    }

    /// Addresses of the local network, or of this same device while testing.
    fn is_reachable_here(&self, ip: IpAddr) -> bool {
        let testing = self.config.bind_ip.is_some_and(|own| own.is_loopback());
        (testing && ip.is_loopback()) || matches!(ip, IpAddr::V4(v4) if is_allowed_lan_ipv4(v4))
    }

    async fn handle_discovery_event(self: &Arc<Self>, evt: DiscoveryEvent) {
        match evt {
            DiscoveryEvent::PeerDiscovered(peer) => {
                if peer.device_id == self.device_id {
                    return;
                }

                // Never dial or store public internet addresses from unauthenticated discovery.
                if !self.is_reachable_here(peer.sync_addr.ip()) {
                    debug!(
                        "ignoring non-LAN discovery address {} for peer {}",
                        peer.sync_addr,
                        hex::encode(&peer.device_id[..6])
                    );
                    return;
                }

                // Read trust status WITHOUT writing `last_addr` to `redb` pre-mTLS.
                // `last_addr` is persisted strictly after mTLS succeeds in
                // `handle_established_connection`.
                let peer_id = peer.device_id;
                let sync_addr = peer.sync_addr;
                let is_trusted = self.trust_store.is_trusted(&peer_id);

                if let Ok(mut map) = self.discovered_peers.write() {
                    if !map.contains_key(&peer_id) && map.len() >= MAX_DISCOVERED_PEERS {
                        if is_trusted {
                            // Evict an untrusted entry first so trusted peers are never displaced.
                            let evict_id = map
                                .keys()
                                .copied()
                                .find(|id| !self.trust_store.is_trusted(id));
                            if let Some(evict) = evict_id {
                                map.remove(&evict);
                            }
                        } else {
                            // Under flood, do not insert new untrusted peers once at capacity.
                            debug!(
                                "discovered_peers at capacity ({MAX_DISCOVERED_PEERS}); ignoring untrusted peer {}",
                                hex::encode(&peer_id[..6])
                            );
                            return;
                        }
                    }
                    map.insert(peer_id, peer);
                }

                if is_trusted && self.should_initiate_outbound(&peer_id) {
                    self.try_dial_peer_if_running(peer_id, sync_addr).await;
                    self.check_moved_peer(peer_id, sync_addr).await;
                }
            }
            DiscoveryEvent::PeerRemoved { device_id } => {
                if let Ok(mut map) = self.discovered_peers.write() {
                    map.remove(&device_id);
                }
            }
        }
    }

    fn should_initiate_outbound(&self, peer_id: &DeviceId) -> bool {
        self.device_id < *peer_id
    }

    fn is_canonical_connection(&self, peer_id: &DeviceId, is_initiator: bool) -> bool {
        (self.device_id < *peer_id && is_initiator) || (*peer_id < self.device_id && !is_initiator)
    }

    async fn try_dial_peer_if_running(self: &Arc<Self>, peer_id: DeviceId, addr: SocketAddr) {
        let (endpoint, shutdown_rx) = {
            let guard = self.runtime.lock().await;
            let Some(ref state) = *guard else { return };
            (state.endpoint.clone(), state.shutdown_tx.subscribe())
        };
        self.spawn_outbound_dial(endpoint, peer_id, addr, shutdown_rx)
            .await;
    }

    /// A connected peer is announced at another address: it may have restarted without its goodbye
    /// reaching us. Find out now instead of waiting for `MAX_IDLE_TIMEOUT`, and dial it if so.
    async fn check_moved_peer(self: &Arc<Self>, peer_id: DeviceId, addr: SocketAddr) {
        let (conn, control_tx, probing) = {
            let peers = self.active_peers.lock().await;
            let Some(session) = peers.get(&peer_id) else { return };
            if session.conn.close_reason().is_some() || session.conn.remote_address() == addr {
                return;
            }
            if session.probing.swap(true, Ordering::SeqCst) {
                return;
            }
            (
                session.conn.clone(),
                session.control_tx.clone(),
                Arc::clone(&session.probing),
            )
        };
        let core = Arc::clone(self);
        tokio::spawn(async move {
            if !core.peer_answers(&conn, &control_tx).await {
                conn.close(VarInt::from_u32(0), b"peer stopped answering");
                core.try_dial_peer_if_running(peer_id, addr).await;
            }
            probing.store(false, Ordering::SeqCst);
        });
    }

    /// `true` if anything arrives through `conn` shortly after sending the peer something it must
    /// acknowledge. A peer that vanished without a goodbye otherwise looks connected for up to
    /// `MAX_IDLE_TIMEOUT`.
    async fn peer_answers(&self, conn: &Connection, control_tx: &mpsc::Sender<ControlMessage>) -> bool {
        let received_before = conn.stats().udp_rx.datagrams;
        // Harmless for any version: it only repeats what this device already has. If the channel is
        // full, the messages already waiting in it serve the same purpose.
        if let Ok(vv) = self.read_capped_version_vector().await {
            let _ = control_tx.try_send(ControlMessage::DeltaRequest { from_vector: vv });
        }
        let deadline = tokio::time::Instant::now() + LIVENESS_PROBE_TIMEOUT;
        loop {
            if conn.close_reason().is_some() {
                return false;
            }
            if conn.stats().udp_rx.datagrams > received_before {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(LIVENESS_PROBE_STEP).await;
        }
    }

    async fn connect_known_offline_peers(
        self: &Arc<Self>,
        endpoint: &Endpoint,
        shutdown_rx: &watch::Receiver<bool>,
    ) {
        let storage = Arc::clone(&self.storage);
        let trusted = match tokio::task::spawn_blocking(move || storage.trusted_peers()).await {
            Ok(Ok(list)) => list,
            _ => return,
        };

        for peer in trusted {
            let already_online = {
                let peers = self.active_peers.lock().await;
                peers
                    .get(&peer.device_id)
                    .map(|s| s.conn.close_reason().is_none())
                    .unwrap_or(false)
            };
            let attempt = {
                let mut states = self.dial_states.lock().await;
                if already_online {
                    states.remove(&peer.device_id);
                    continue;
                }
                let state = states.entry(peer.device_id).or_default();
                state.offline_ticks = state.offline_ticks.saturating_add(1);
                if !self.should_initiate_outbound(&peer.device_id)
                    && state.offline_ticks <= FALLBACK_DIAL_TICKS
                {
                    continue;
                }
                state.attempts = state.attempts.wrapping_add(1);
                state.attempts - 1
            };

            // Alternate between the live discovered address and the stored `last_addr`: either
            // one may be stale after a router or network change.
            let mut candidates: Vec<SocketAddr> = Vec::with_capacity(2);
            let discovered_addr = self
                .discovered_peers
                .read()
                .ok()
                .and_then(|m| m.get(&peer.device_id).map(|d| d.sync_addr));
            let stored_addr = peer.last_addr.as_deref().and_then(|s| s.parse().ok());
            for addr in [discovered_addr, stored_addr].into_iter().flatten() {
                if !candidates.contains(&addr) {
                    candidates.push(addr);
                }
            }
            if candidates.is_empty() {
                continue;
            }
            let addr = candidates[attempt as usize % candidates.len()];
            self.spawn_outbound_dial(endpoint.clone(), peer.device_id, addr, shutdown_rx.clone())
                .await;
        }
    }

    async fn spawn_outbound_dial(
        self: &Arc<Self>,
        endpoint: Endpoint,
        peer_id: DeviceId,
        addr: SocketAddr,
        shutdown_rx: watch::Receiver<bool>,
    ) {
        if self.trust_store.is_revoked(&peer_id) {
            return;
        }
        {
            let peers = self.active_peers.lock().await;
            if let Some(existing) = peers.get(&peer_id) {
                if existing.conn.close_reason().is_none() {
                    return;
                }
            }
        }
        {
            let mut dialing = self.dialing_peers.lock().await;
            if !dialing.insert((peer_id, addr)) {
                return;
            }
        }

        let core = Arc::clone(self);
        tokio::spawn(async move {
            let connecting = endpoint.connect(addr, FIXED_SNI);
            match connecting {
                Ok(fut) => {
                    match tokio::time::timeout(Duration::from_secs(5), fut).await {
                        Ok(Ok(conn)) => {
                            {
                                let mut dialing = core.dialing_peers.lock().await;
                                dialing.remove(&(peer_id, addr));
                            }
                            core.handle_established_connection(conn, true, Some(addr), shutdown_rx)
                                .await;
                            return;
                        }
                        Ok(Err(e)) => {
                            debug!("outbound connect to {} ({addr}) failed: {e}", hex::encode(&peer_id[..6]));
                        }
                        Err(_) => {
                            debug!("outbound connect to {} ({addr}) timed out", hex::encode(&peer_id[..6]));
                        }
                    }
                }
                Err(e) => {
                    debug!("endpoint.connect error for {addr}: {e}");
                }
            }

            let mut dialing = core.dialing_peers.lock().await;
            dialing.remove(&(peer_id, addr));
        });
    }

    async fn handle_established_connection(
        self: Arc<Self>,
        conn: Connection,
        is_initiator: bool,
        dialed_addr: Option<SocketAddr>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let (_peer_cert, peer_fp) = match extract_peer_cert_and_fingerprint(&conn) {
            Ok(v) => v,
            Err(e) => {
                warn!("closing connection without valid peer cert: {e}");
                conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"invalid peer cert");
                return;
            }
        };

        let Some(peer_id) = self.trust_store.lookup_device_by_fingerprint(&peer_fp) else {
            conn.close(VarInt::from_u32(ERR_REVOKED), b"untrusted or revoked peer");
            return;
        };

        if peer_id == self.device_id {
            conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"self connection");
            return;
        }

        let is_canonical = self.is_canonical_connection(&peer_id, is_initiator);
        let version = negotiated_sync_version(&conn);
        let is_v2 = version >= 2;

        // Open (client) or accept (server) the dedicated bidirectional control stream first.
        let (mut ctrl_send, mut ctrl_recv) = if is_initiator {
            match tokio::time::timeout(Duration::from_secs(10), conn.open_bi()).await {
                Ok(Ok(streams)) => streams,
                _ => {
                    conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"control open failed");
                    return;
                }
            }
        } else {
            match tokio::time::timeout(Duration::from_secs(10), conn.accept_bi()).await {
                Ok(Ok(streams)) => streams,
                _ => {
                    conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"control accept failed");
                    return;
                }
            }
        };

        // Exchange ControlMessage::Hello on both sides.
        let local_vv = match self.read_capped_version_vector().await {
            Ok(vv) => vv,
            Err(_) => {
                conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"vv error");
                return;
            }
        };

        let hello_out = ControlMessage::Hello {
            device_id: self.device_id,
            display_name: self.display_name(),
            version_vector: local_vv,
        };
        if write_frame(&mut ctrl_send, &hello_out).await.is_err() {
            conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"hello send failed");
            return;
        }

        let peer_hello = match tokio::time::timeout(
            Duration::from_secs(10),
            read_frame::<_, ControlMessage>(&mut ctrl_recv),
        )
        .await
        {
            Ok(Ok(msg)) => msg,
            Ok(Err(FrameError::Protocol { code, .. })) => {
                reset_bidi_stream(&mut ctrl_send, &mut ctrl_recv, code);
                conn.close(VarInt::from_u32(code), b"invalid hello frame");
                return;
            }
            _ => {
                conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"hello read failed");
                return;
            }
        };

        if let Err((code, reason)) = validate_control_message(&peer_hello) {
            reset_bidi_stream(&mut ctrl_send, &mut ctrl_recv, code);
            conn.close(VarInt::from_u32(code), reason.as_bytes());
            return;
        }

        let (remote_vv_vec, peer_display_name) = match peer_hello {
            ControlMessage::Hello {
                device_id,
                display_name,
                version_vector,
            } => {
                // Bind Hello device_id strictly to the mTLS-verified peer_id.
                if device_id != peer_id {
                    reset_bidi_stream(&mut ctrl_send, &mut ctrl_recv, ERR_INVALID_FRAME);
                    conn.close(
                        VarInt::from_u32(ERR_INVALID_FRAME),
                        b"hello device_id mismatch",
                    );
                    return;
                }
                (version_vector, sanitize_display_name(&display_name))
            }
            _ => {
                reset_bidi_stream(&mut ctrl_send, &mut ctrl_recv, ERR_INVALID_FRAME);
                conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"expected Hello");
                return;
            }
        };

        // Deletions go before any message, so that a deleted one is never shown on the way.
        let known_deletions = Arc::new(Mutex::new(PeerDeletions::default()));
        if version >= 3 {
            let Ok(log) = self.deletion_log().await else {
                conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"deletions error");
                return;
            };
            let digest = log.digest();
            if write_frame(&mut ctrl_send, &ControlMessage::DeletionDigest { digest })
                .await
                .is_err()
            {
                conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"digest send failed");
                return;
            }
            let answer = tokio::time::timeout(
                Duration::from_secs(10),
                read_frame::<_, ControlMessage>(&mut ctrl_recv),
            )
            .await;
            match answer {
                Ok(Ok(ControlMessage::DeletionDigest { digest: theirs })) => {
                    // The usual case when reconnecting: nothing to send.
                    if theirs == digest {
                        known_deletions.lock().await.note(&log);
                    }
                }
                _ => {
                    conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"expected DeletionDigest");
                    return;
                }
            }
        }

        // Collision resolution via deterministic tie-breaker (smaller device_id wins).
        let (control_tx, mut control_rx) = mpsc::channel::<ControlMessage>(CONTROL_CHANNEL_CAPACITY);
        let stable_id = conn.stable_id();
        let ack = Arc::new(Notify::new());
        let deletions = Arc::new(Notify::new());
        loop {
            let mut peers = self.active_peers.lock().await;
            // Revoking closes the connection it finds here: this one may have started before.
            if self.trust_store.is_revoked(&peer_id) {
                conn.close(VarInt::from_u32(ERR_REVOKED), b"peer revoked");
                return;
            }
            if let Some(existing) = peers.get(&peer_id) {
                if existing.conn.close_reason().is_none() {
                    if existing.is_canonical && !is_canonical {
                        // Normally a duplicate of two simultaneous dials, and the canonical one
                        // wins. But the peer may be back after vanishing without a goodbye: then
                        // the existing connection is dead and must not block the new one.
                        let old_conn = existing.conn.clone();
                        let old_control = existing.control_tx.clone();
                        drop(peers);
                        let old_alive = tokio::select! {
                            // The peer itself discarded the duplicate.
                            _ = conn.closed() => return,
                            alive = self.peer_answers(&old_conn, &old_control) => alive,
                        };
                        if old_alive {
                            conn.close(VarInt::from_u32(0), b"tie-breaker duplicate");
                            return;
                        }
                        old_conn.close(VarInt::from_u32(0), b"peer stopped answering");
                        continue;
                    }
                    // Either new connection is canonical or same-side reconnect: replace old.
                    existing
                        .conn
                        .close(VarInt::from_u32(0), b"replaced by canonical session");
                }
            }
            peers.insert(
                peer_id,
                ActivePeerSession {
                    conn: conn.clone(),
                    control_tx: control_tx.clone(),
                    is_canonical,
                    version,
                    deletions: Arc::clone(&deletions),
                    ack: Arc::clone(&ack),
                    probing: Arc::new(AtomicBool::new(false)),
                },
            );
            break;
        }

        if let Ok(mut online) = self.online_peer_ids.write() {
            online.insert(peer_id, ());
        }
        let _ = self.events_tx.send(EngineEvent::PeerStatusChanged {
            device_id: peer_id,
            online: true,
        });

        // Update peer's stored display_name and `last_addr` if dialed or discovered.
        {
            let storage = Arc::clone(&self.storage);
            // Peers dial from their main sync endpoint, so the remote address of an authenticated
            // incoming connection is also where they can be reached.
            let known_addr = dialed_addr.unwrap_or_else(|| conn.remote_address());
            let new_version = tokio::task::spawn_blocking(move || {
                if let Ok(Some(mut peer)) = storage.get_trusted_peer(peer_id) {
                    let mut changed = false;
                    if peer.display_name != peer_display_name {
                        peer.display_name = peer_display_name;
                        changed = true;
                    }
                    let addr = known_addr.to_string();
                    if peer.last_addr.as_deref() != Some(addr.as_str()) {
                        peer.last_addr = Some(addr);
                        changed = true;
                    }
                    if changed {
                        let _ = storage.upsert_trusted_peer(&peer);
                    }
                }
                storage.record_peer_protocol(peer_id, version)
            })
            .await;
            if matches!(new_version, Ok(Ok(true))) {
                let _ = self.events_tx.send(EngineEvent::ChatMetaChanged);
            }
        }

        // Spawn dedicated writer task for the control stream.
        let writer_conn = conn.clone();
        let mut writer_shutdown = shutdown_rx.clone();
        let writer_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = writer_shutdown.changed() => {
                        if *writer_shutdown.borrow() {
                            break;
                        }
                    }
                    msg_opt = control_rx.recv() => {
                        let Some(msg) = msg_opt else { break; };
                        if let Err(e) = write_frame(&mut ctrl_send, &msg).await {
                            debug!("control stream write failed: {e}");
                            writer_conn.close(VarInt::from_u32(0), b"control write failed");
                            break;
                        }
                    }
                }
            }
        });

        // Everything long goes out from this task and never from the reader below: two peers that
        // stop reading to send each other a long history would wait for each other forever.
        let remote_vv: BTreeMap<DeviceId, u64> = remote_vv_vec.into_iter().collect();
        self.note_peer_vector(peer_id, &remote_vv).await;
        let owed = Arc::new(std::sync::Mutex::new(Owed {
            delta: Some(remote_vv),
            ..Default::default()
        }));
        let asked = Arc::new(Notify::new());
        let history_task = tokio::spawn({
            let core = Arc::clone(&self);
            let tx = control_tx.clone();
            let known = Arc::clone(&known_deletions);
            let owed = Arc::clone(&owed);
            let asked = Arc::clone(&asked);
            async move {
                while !tx.is_closed() {
                    // First, so that a deleted message is never shown on the way.
                    if version >= 3 {
                        if let Err(e) = core.share_deletions(&tx, &known).await {
                            warn!("failed to share deletions: {e}");
                        }
                    }
                    let Owed { delta, originals } =
                        std::mem::take(&mut *owed.lock().unwrap_or_else(|e| e.into_inner()));
                    if let Some(vector) = delta {
                        if let Err(e) = core.enqueue_delta_batches(&tx, peer_id, &vector).await {
                            warn!("failed to send the history: {e}");
                        }
                    }
                    if !originals.is_empty() {
                        let ids = originals.into_iter().collect();
                        if let Err(e) = core.send_originals(&tx, peer_id, ids).await {
                            warn!("failed to answer OriginalsRequest: {e}");
                        }
                    }
                    tokio::select! {
                        _ = deletions.notified() => {}
                        _ = asked.notified() => {}
                    }
                }
            }
        });

        let ack_core = Arc::clone(&self);
        let ack_tx = control_tx.clone();
        let ack_task = tokio::spawn(async move {
            loop {
                ack.notified().await;
                tokio::time::sleep(ACK_DELAY).await;
                let Ok(vv) = ack_core.read_capped_version_vector().await else {
                    continue;
                };
                if ack_tx
                    .send(ControlMessage::DeltaRequest { from_vector: vv })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        // Spawn inbound blob stream acceptor loop on this connection (every bidi stream after control).
        let blob_conn = conn.clone();
        let blob_transfer = Arc::clone(&self.transfer);
        let mut blob_shutdown = shutdown_rx.clone();
        let blob_accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = blob_shutdown.changed() => {
                        if *blob_shutdown.borrow() {
                            break;
                        }
                    }
                    bi_res = blob_conn.accept_bi() => {
                        match bi_res {
                            Ok((b_send, b_recv)) => {
                                let tm = Arc::clone(&blob_transfer);
                                let sd = blob_shutdown.clone();
                                let conn = blob_conn.clone();
                                tokio::spawn(async move {
                                    tm.handle_incoming_blob_stream(conn, b_send, b_recv, peer_id, is_v2, sd)
                                        .await;
                                });
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        });

        // Trigger pending/partial attachment downloads from this newly connected peer.
        self.transfer.clear_transient_marks_for_peer(&peer_id);
        self.kick_pending_downloads().await;

        // Main control stream reader loop.
        loop {
            let msg_res = tokio::select! {
                biased;
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                res = read_frame::<_, ControlMessage>(&mut ctrl_recv) => res,
            };

            let msg = match msg_res {
                Ok(m) => m,
                Err(FrameError::CleanEof) => break,
                Err(FrameError::Protocol { code, message }) => {
                    warn!("closing peer {} control stream (code {code}): {message}", hex::encode(&peer_id[..6]));
                    let _ = ctrl_recv.stop(VarInt::from_u32(code));
                    conn.close(VarInt::from_u32(code), message.as_bytes());
                    break;
                }
                Err(FrameError::Transport(e)) => {
                    debug!("peer {} control stream ended: {e}", hex::encode(&peer_id[..6]));
                    break;
                }
            };

            // Enforce revocation immediately even mid-session.
            if self.trust_store.is_revoked(&peer_id) {
                conn.close(VarInt::from_u32(ERR_REVOKED), b"peer revoked");
                break;
            }

            if let Err((code, reason)) = validate_control_message(&msg) {
                warn!("invalid ControlMessage from {} (code {code}): {reason}", hex::encode(&peer_id[..6]));
                let _ = ctrl_recv.stop(VarInt::from_u32(code));
                conn.close(VarInt::from_u32(code), reason.as_bytes());
                break;
            }

            match msg {
                ControlMessage::Hello { .. } | ControlMessage::DeletionDigest { .. } => {
                    let _ = ctrl_recv.stop(VarInt::from_u32(ERR_INVALID_FRAME));
                    conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"duplicate Hello");
                    break;
                }
                ControlMessage::DeltaRequest { from_vector } => {
                    let from_vector: BTreeMap<DeviceId, u64> = from_vector.into_iter().collect();
                    self.note_peer_vector(peer_id, &from_vector).await;
                    owed.lock().unwrap_or_else(|e| e.into_inner()).delta = Some(from_vector);
                    asked.notify_one();
                }
                ControlMessage::DeltaBatch { messages, has_more } => {
                    let mut saw_gap = false;
                    let mut fatal_err: Option<(u32, String)> = None;

                    for rec in messages {
                        match self.ingest_remote_record(peer_id, &rec).await {
                            Ok(IngestAction::Inserted) => {}
                            Ok(IngestAction::Ignored) => {}
                            Ok(IngestAction::GapDetected) => {
                                saw_gap = true;
                            }
                            Err((code, reason)) => {
                                fatal_err = Some((code, reason));
                                break;
                            }
                        }
                    }

                    if let Some((code, reason)) = fatal_err {
                        let _ = ctrl_recv.stop(VarInt::from_u32(code));
                        conn.close(VarInt::from_u32(code), reason.as_bytes());
                        break;
                    }

                    // Not after every part of a long history: the peer would send the rest again.
                    if !saw_gap && !has_more {
                        self.confirm_received().await;
                    }
                    if saw_gap && !has_more {
                        if let Ok(vv) = self.read_capped_version_vector().await {
                            let _ = control_tx.try_send(ControlMessage::DeltaRequest { from_vector: vv });
                        }
                    }
                }
                ControlMessage::BlobAvailable { blake3 } => {
                    if self.has_attachment(blake3).await {
                        self.transfer.record_receipt(blake3, peer_id).await;
                    }
                    self.handle_blob_available(peer_id, blake3).await;
                }
                ControlMessage::Deletions { orders, results } => {
                    let log = DeletionLog { orders, results };
                    known_deletions.lock().await.note(&log);
                    if let Err(e) = self.receive_deletions(log).await {
                        warn!("failed to apply deletions: {e}");
                    }
                }
                ControlMessage::OriginalsRequest { msg_ids } => {
                    {
                        let mut owed = owed.lock().unwrap_or_else(|e| e.into_inner());
                        let room = MAX_OWED_ORIGINALS.saturating_sub(owed.originals.len());
                        owed.originals.extend(msg_ids.into_iter().take(room));
                    }
                    asked.notify_one();
                }
                ControlMessage::NewMessage(rec) => {
                    match self.ingest_remote_record(peer_id, &rec).await {
                        Ok(IngestAction::Inserted) | Ok(IngestAction::Ignored) => {
                            self.confirm_received().await;
                        }
                        Ok(IngestAction::GapDetected) => {
                            if let Ok(vv) = self.read_capped_version_vector().await {
                                let _ = control_tx
                                    .try_send(ControlMessage::DeltaRequest { from_vector: vv });
                            }
                        }
                        Err((code, reason)) => {
                            let _ = ctrl_recv.stop(VarInt::from_u32(code));
                            conn.close(VarInt::from_u32(code), reason.as_bytes());
                            break;
                        }
                    }
                }
            }
        }

        // The peer may have ended only the control stream, its goodbye being lost. Close our side
        // too, or a download still waiting on this connection would hang until `stall_timeout`.
        conn.close(VarInt::from_u32(0), b"session ended");
        writer_task.abort();
        ack_task.abort();
        history_task.abort();
        blob_accept_task.abort();

        // Remove this session only if it is still the registered connection for `peer_id`.
        let removed_current = {
            let mut peers = self.active_peers.lock().await;
            if peers
                .get(&peer_id)
                .map(|s| s.conn.stable_id() == stable_id)
                .unwrap_or(false)
            {
                peers.remove(&peer_id);
                true
            } else {
                false
            }
        };

        if removed_current {
            if let Ok(mut online) = self.online_peer_ids.write() {
                online.remove(&peer_id);
            }
            let _ = self.events_tx.send(EngineEvent::PeerStatusChanged {
                device_id: peer_id,
                online: false,
            });
        }
    }

    /// Peers announce every file they complete, also those of messages deleted here.
    async fn has_attachment(&self, blake3: [u8; 32]) -> bool {
        let storage = Arc::clone(&self.storage);
        tokio::task::spawn_blocking(move || storage.find_attachment_by_blake3(&blake3))
            .await
            .is_ok_and(|r| matches!(r, Ok(Some(_))))
    }

    async fn read_capped_version_vector(&self) -> Result<Vec<(DeviceId, u64)>, SyncError> {
        let storage = Arc::clone(&self.storage);
        tokio::task::spawn_blocking(move || -> Result<Vec<(DeviceId, u64)>, SyncError> {
            let vv = storage.version_vector()?;
            let mut vec: Vec<(DeviceId, u64)> = vv.into_iter().collect();
            if vec.len() > MAX_VERSION_VECTOR_ENTRIES {
                vec.truncate(MAX_VERSION_VECTOR_ENTRIES);
            }
            Ok(vec)
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?
    }

    async fn enqueue_delta_batches(
        &self,
        control_tx: &mpsc::Sender<ControlMessage>,
        peer_id: DeviceId,
        remote_vv: &BTreeMap<DeviceId, u64>,
    ) -> Result<(), SyncError> {
        let mut cursor = remote_vv.clone();

        loop {
            let storage = Arc::clone(&self.storage);
            let cursor_clone = cursor.clone();
            let (mut batch, mut has_more) = tokio::task::spawn_blocking(move || {
                let (mut batch, has_more) = storage.delta_after(
                    &cursor_clone,
                    DELTA_BATCH_MAX_BYTES,
                    MAX_DELTA_BATCH_COUNT,
                )?;
                storage.hide_deleted_for(&peer_id, &mut batch)?;
                Ok::<_, StorageError>((batch, has_more))
            })
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

            if batch.is_empty() {
                break;
            }

            // Guarantee encoded ControlMessage::DeltaBatch frame strictly fits <= MAX_CONTROL_FRAME_BYTES.
            loop {
                let candidate = ControlMessage::DeltaBatch {
                    messages: batch.clone(),
                    has_more,
                };
                match encode_frame(&candidate) {
                    Ok(bytes) if bytes.len() <= 4 + MAX_CONTROL_FRAME_BYTES => {
                        // Advance cursor only for messages actually transmitted in this batch.
                        for rec in &batch {
                            let entry = cursor.entry(rec.origin_device).or_insert(0);
                            if rec.origin_seq > *entry {
                                *entry = rec.origin_seq;
                            }
                        }
                        if !send_history(control_tx, candidate).await {
                            return Ok(());
                        }
                        break;
                    }
                    _ => {
                        if batch.len() <= 1 {
                            return Err(SyncError::LimitExceeded(
                                "single message exceeds MAX_CONTROL_FRAME_BYTES".into(),
                            ));
                        }
                        batch.pop();
                        has_more = true;
                    }
                }
            }

            if !has_more {
                break;
            }
        }

        Ok(())
    }

    async fn ingest_remote_record(
        self: &Arc<Self>,
        from_peer: DeviceId,
        rec: &MessageRecord,
    ) -> Result<IngestAction, (u32, String)> {
        validate_message_record(rec)?;

        let storage = Arc::clone(&self.storage);
        let sink = Arc::clone(&self.blob_sink);
        let rec_clone = rec.clone();
        let db_res = tokio::task::spawn_blocking(move || {
            let outcome = storage.insert_remote_message(&rec_clone)?;
            let stored = if matches!(outcome, InsertOutcome::Inserted | InsertOutcome::Recovered) {
                let normalized = storage.get_message(&rec_clone.msg_id)?;
                let blob = match normalized.as_ref().map(|r| &r.body) {
                    Some(MessageBody::Attachment(meta)) => storage.get_blob(&meta.blake3)?.map(|b| {
                        let here = b.state == BlobState::Available
                            && sink.blob_exists_with_size(&b.local_locator, meta.size_bytes);
                        (b, here)
                    }),
                    _ => None,
                };
                Some((normalized.unwrap_or(rec_clone), blob))
            } else {
                None
            };
            Ok::<_, StorageError>((outcome, stored))
        })
        .await
        .map_err(|e| (ERR_INVALID_FRAME, format!("spawn_blocking failed: {e}")))?;

        match db_res {
            Ok((
                InsertOutcome::Inserted | InsertOutcome::Recovered,
                Some((stored_rec, existing_blob)),
            )) => {
                if !stored_rec.is_deleted() {
                    let _ = self.events_tx.send(EngineEvent::MessageAdded {
                        record: stored_rec.clone(),
                        blob: existing_blob.as_ref().map(|(b, _)| b.clone()),
                    });
                }

                // Transitive relay to other online peers (not back to sender).
                // What was deleted only here goes on whole to the ones that keep it.
                let relayed = if stored_rec.is_deleted() { rec } else { &stored_rec };
                self.relay_message(relayed.clone(), from_peer).await;
                if rec.is_deleted() {
                    // Perhaps it was deleted only there: another peer may still have it.
                    self.wake_deletions().await;
                }

                // Queue attachment download if not already locally available.
                if let MessageBody::Attachment(meta) = stored_rec.body {
                    // Sent again after being cancelled or deleted here: the person wants it.
                    if self.transfer.is_cancelled(&meta.blake3)
                        && self.set_cancelled(meta.blake3, false).await.is_ok()
                    {
                        let _ = self.events_tx.send(EngineEvent::ChatMetaChanged);
                    }
                    if existing_blob.is_some_and(|(_, here)| here) {
                        self.announce_blob_available(meta.blake3).await;
                    } else {
                        {
                            let mut pending = self.pending_attachments.lock().await;
                            pending.insert(meta.blake3, meta.clone());
                        }
                        self.kick_download(meta, false).await;
                    }
                }

                Ok(IngestAction::Inserted)
            }
            Ok((InsertOutcome::Inserted | InsertOutcome::Recovered, None))
            | Ok((InsertOutcome::Duplicate, _))
            | Ok((InsertOutcome::OriginRevoked, _)) => Ok(IngestAction::Ignored),
            Ok((InsertOutcome::GapDetected { .. }, _)) => Ok(IngestAction::GapDetected),
            Err(StorageError::LimitExceeded(field)) => {
                Err((ERR_LIMIT_EXCEEDED, format!("storage limit exceeded: {field}")))
            }
            Err(StorageError::InvalidInput(msg)) => Err((ERR_INVALID_FRAME, msg)),
            Err(StorageError::SequenceConflict { origin, seq }) => {
                warn!(
                    "ignoring sequence conflict for origin {} seq {seq}",
                    hex::encode(&origin[..6])
                );
                Ok(IngestAction::Ignored)
            }
            Err(e) => {
                warn!("storage error ingesting remote record: {e}");
                Ok(IngestAction::Ignored)
            }
        }
    }

    async fn broadcast_new_message(&self, record: MessageRecord) {
        let senders: Vec<mpsc::Sender<ControlMessage>> = {
            let peers = self.active_peers.lock().await;
            peers.values().map(|s| s.control_tx.clone()).collect()
        };
        for tx in senders {
            let _ = tx.try_send(ControlMessage::NewMessage(record.clone()));
        }
    }

    /// Tell connected peers that this device now holds a complete copy of `blake3`.
    async fn announce_blob_available(&self, blake3: [u8; 32]) {
        let senders: Vec<mpsc::Sender<ControlMessage>> = {
            let peers = self.active_peers.lock().await;
            peers
                .values()
                .filter(|s| s.version >= 2)
                .map(|s| s.control_tx.clone())
                .collect()
        };
        for tx in senders {
            let _ = tx.try_send(ControlMessage::BlobAvailable { blake3 });
        }
    }

    async fn handle_blob_available(self: &Arc<Self>, peer_id: DeviceId, blake3: [u8; 32]) {
        self.transfer.clear_mark(&blake3, &peer_id);
        let known = self.pending_attachments.lock().await.get(&blake3).cloned();
        let meta = match known {
            Some(meta) => Some(meta),
            None => {
                // Not waiting for it in this session: only a changed source is worth reviving.
                let storage = Arc::clone(&self.storage);
                tokio::task::spawn_blocking(move || -> Result<_, StorageError> {
                    match storage.get_blob(&blake3)? {
                        Some(e) if e.state == BlobState::SourceChanged => {
                            storage.find_attachment_by_blake3(&blake3)
                        }
                        _ => Ok(None),
                    }
                })
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
            }
        };
        if let Some(meta) = meta {
            self.pending_attachments
                .lock()
                .await
                .insert(blake3, meta.clone());
            self.kick_download(meta, false).await;
        }
    }

    async fn connected_peers(&self) -> Vec<(DeviceId, Connection)> {
        self.active_peers
            .lock()
            .await
            .iter()
            .filter(|(_, s)| s.conn.close_reason().is_none())
            .map(|(id, s)| (*id, s.conn.clone()))
            .collect()
    }

    async fn kick_pending_downloads(self: &Arc<Self>) {
        let pending: Vec<AttachmentMeta> = {
            let map = self.pending_attachments.lock().await;
            map.values().cloned().collect()
        };
        for meta in pending {
            self.kick_download(meta, false).await;
        }
    }

    /// Start fetching `meta`, or wake the task already responsible for it.
    async fn kick_download(self: &Arc<Self>, meta: AttachmentMeta, manual: bool) {
        if self.transfer.is_cancelled(&meta.blake3) {
            return;
        }
        let shutdown_rx = {
            let guard = self.runtime.lock().await;
            let Some(ref state) = *guard else { return };
            state.shutdown_tx.subscribe()
        };

        let mut downloads = self.downloads.lock().await;
        if let Some(slot) = downloads.get_mut(&meta.blake3) {
            slot.generation = slot.generation.wrapping_add(1);
            slot.manual |= manual;
            slot.notify.notify_one();
            return;
        }
        let notify = Arc::new(Notify::new());
        downloads.insert(
            meta.blake3,
            DownloadSlot {
                generation: 0,
                manual,
                notify: Arc::clone(&notify),
            },
        );
        drop(downloads);

        let core = Arc::clone(self);
        tokio::spawn(async move { core.run_download(meta, notify, shutdown_rx).await });
    }

    /// Fetch one attachment, retrying with growing pauses while a connected peer may have it.
    async fn run_download(
        self: Arc<Self>,
        meta: AttachmentMeta,
        notify: Arc<Notify>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let mut failures = 0u32;
        loop {
            let seen_generation = {
                let mut downloads = self.downloads.lock().await;
                let Some(slot) = own_slot(&mut downloads, &meta.blake3, &notify) else {
                    return;
                };
                if std::mem::take(&mut slot.manual) {
                    failures = 0;
                }
                slot.generation
            };

            let round = self.run_download_round(&meta, &shutdown_rx).await;
            let (delay, only_manual) = match round {
                DownloadRound::Done => {
                    self.pending_attachments.lock().await.remove(&meta.blake3);
                    self.release_slot(&meta.blake3, &notify).await;
                    self.announce_blob_available(meta.blake3).await;
                    return;
                }
                DownloadRound::Stopped => {
                    self.release_slot(&meta.blake3, &notify).await;
                    return;
                }
                DownloadRound::Idle => (None, false),
                DownloadRound::Waiting => (Some(NOT_YET_RECHECK), false),
                DownloadRound::Retry { busy, message } => {
                    failures = failures.saturating_add(1);
                    if !busy && failures == NETWORK_FAILURES_BEFORE_NOTICE {
                        let _ = self.events_tx.send(EngineEvent::BlobDownloadFailed {
                            blake3: meta.blake3,
                            message,
                        });
                    }
                    (Some(network_retry_delay(failures)), false)
                }
                DownloadRound::LocalFailure(message) => {
                    failures = failures.saturating_add(1);
                    let _ = self.events_tx.send(EngineEvent::BlobDownloadFailed {
                        blake3: meta.blake3,
                        message,
                    });
                    (Some(local_retry_delay(failures)), true)
                }
            };

            {
                let mut downloads = self.downloads.lock().await;
                let Some(slot) = own_slot(&mut downloads, &meta.blake3, &notify) else {
                    return;
                };
                // Something happened during the round (e.g. the peer reconnected): go again now.
                if slot.manual || (!only_manual && slot.generation != seen_generation) {
                    continue;
                }
                if delay.is_none() {
                    downloads.remove(&meta.blake3);
                    return;
                }
            }

            let sleep = tokio::time::sleep(delay.unwrap_or_default());
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        self.release_slot(&meta.blake3, &notify).await;
                        return;
                    }
                    _ = &mut sleep => break,
                    _ = notify.notified() => {
                        let mut downloads = self.downloads.lock().await;
                        let Some(slot) = own_slot(&mut downloads, &meta.blake3, &notify) else {
                            return;
                        };
                        // A full disk or missing folder is not fixed by a peer reconnecting.
                        if slot.manual || (!only_manual && slot.generation != seen_generation) {
                            break;
                        }
                    }
                }
            }
        }
    }

    async fn release_slot(&self, blake3: &[u8; 32], notify: &Arc<Notify>) {
        let mut downloads = self.downloads.lock().await;
        if own_slot(&mut downloads, blake3, notify).is_some() {
            downloads.remove(blake3);
        }
    }

    /// Ask every connected peer once.
    async fn run_download_round(
        self: &Arc<Self>,
        meta: &AttachmentMeta,
        shutdown_rx: &watch::Receiver<bool>,
    ) -> DownloadRound {
        let mut not_ready = false;
        let mut retry: Option<(bool, String)> = None;

        for (peer_id, conn) in self.connected_peers().await {
            if *shutdown_rx.borrow() || self.transfer.is_cancelled(&meta.blake3) {
                return DownloadRound::Stopped;
            }
            if self.transfer.is_peer_unavailable(&meta.blake3, &peer_id) {
                continue;
            }
            let outcome = Arc::clone(&self.transfer)
                .download_blob_from_peer(peer_id, conn, meta.clone(), shutdown_rx.clone())
                .await;
            match outcome {
                Ok(DownloadOutcome::Published(_) | DownloadOutcome::AlreadyAvailable) => {
                    return DownloadRound::Done;
                }
                Ok(DownloadOutcome::PeerUnavailable | DownloadOutcome::SourceChanged) => {}
                Ok(DownloadOutcome::PeerNotReady) => not_ready = true,
                Ok(DownloadOutcome::PeerBusy | DownloadOutcome::AlreadyInProgress) => {
                    retry.get_or_insert((true, String::new()));
                }
                Err(e) => {
                    if *shutdown_rx.borrow() || self.transfer.is_cancelled(&meta.blake3) {
                        return DownloadRound::Stopped;
                    }
                    warn!(
                        "download of {} from peer {} failed: {e}",
                        hex::encode(&meta.blake3[..6]),
                        hex::encode(&peer_id[..6])
                    );
                    if e.is_local_failure() {
                        return DownloadRound::LocalFailure(e.download_message());
                    }
                    retry = Some((false, e.download_message()));
                }
            }
        }

        if let Some((busy, message)) = retry {
            return DownloadRound::Retry { busy, message };
        }
        let _ = self
            .transfer
            .settle_source_changed(meta.blake3, meta.size_bytes)
            .await;
        if not_ready {
            DownloadRound::Waiting
        } else {
            DownloadRound::Idle
        }
    }

    /// Start announcing and browsing. `None` if mDNS is unavailable (e.g. no network yet).
    fn start_mdns(
        self: &Arc<Self>,
        sync_port: u16,
        advertise_ip: IpAddr,
        pair_port: Option<u16>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> Option<MdnsHandle> {
        match MdnsHandle::start(
            self.device_id,
            self.display_name(),
            sync_port,
            advertise_ip,
            pair_port,
        ) {
            Ok((handle, mut disc_rx)) => {
                let core = Arc::clone(self);
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = shutdown_rx.changed() => {
                                if *shutdown_rx.borrow() {
                                    break;
                                }
                            }
                            evt = disc_rx.recv() => {
                                let Some(evt) = evt else { break; };
                                core.handle_discovery_event(evt).await;
                            }
                        }
                    }
                });
                Some(handle)
            }
            Err(e) => {
                warn!("mDNS unavailable, falling back to last_addr cache: {e}");
                let _ = self.events_tx.send(EngineEvent::Warning {
                    message: "No se pudo activar la búsqueda automática de equipos en la red. Se \
                              usará la última dirección conocida."
                        .into(),
                });
                None
            }
        }
    }

    async fn apply_network_change(self: &Arc<Self>, new_ip: IpAddr) {
        info!("local network changed; announcing the new address");
        if let Ok(mut ip) = self.advertised_ip.write() {
            *ip = new_ip;
        }
        self.dial_states.lock().await.clear();

        let mut runtime_guard = self.runtime.lock().await;
        let Some(state) = runtime_guard.as_mut() else {
            return;
        };
        if let Some(host) = state.pairing_host.take() {
            host.cancel();
            let _ = self.events_tx.send(EngineEvent::Warning {
                message: "La red cambió: genera un código de emparejamiento nuevo.".into(),
            });
        }
        if self.config.enable_mdns {
            // A fresh daemon joins multicast on the new interface and announces right away.
            if let Some(old) = state.mdns.take() {
                let _ = tokio::task::spawn_blocking(move || old.shutdown()).await;
            }
            let sync_port = self.active_sync_port.load(Ordering::SeqCst);
            state.mdns = self.start_mdns(sync_port, new_ip, None, state.shutdown_tx.subscribe());
        }
    }

    async fn handle_pairing_task_event(self: &Arc<Self>, evt: PairingTaskEvent) {
        match evt {
            PairingTaskEvent::Completed {
                session_id,
                peer,
                is_host,
            } => {
                let save_res = self.persist_paired_peer(&peer).await;
                self.cleanup_pairing_handle(is_host, &session_id).await;

                match save_res {
                    Ok(peer_count) => {
                        let _ = self.events_tx.send(EngineEvent::PairingFinished {
                            session_id,
                            success: true,
                            reason: None,
                            window_closed: true,
                        });
                        if peer_count > 2 {
                            let _ = self.events_tx.send(EngineEvent::Warning {
                                message: format!(
                                    "Hay {peer_count} pares confiables emparejados; recuerda revocar dispositivos antiguos si reemplazaste uno."
                                ),
                            });
                        }
                        // Connect right away; the other side takes over after a few seconds
                        // if this device cannot reach it.
                        if self.should_initiate_outbound(&peer.device_id) {
                            if let Some(addr) = self.pairing_sync_addr(&peer) {
                                self.try_dial_peer_if_running(peer.device_id, addr).await;
                            }
                        }
                    }
                    Err(e) => {
                        warn!("failed to save paired peer: {e}");
                        let _ = self.events_tx.send(EngineEvent::PairingFinished {
                            session_id,
                            success: false,
                            reason: Some(describe_save_error(&e)),
                            window_closed: true,
                        });
                    }
                }
            }
            PairingTaskEvent::AttemptFailed { session_id, reason } => {
                {
                    let mut conf = self.pending_confirmations.lock().await;
                    conf.remove(&session_id);
                }
                let _ = self.events_tx.send(EngineEvent::PairingFinished {
                    session_id,
                    success: false,
                    reason: Some(reason),
                    window_closed: false,
                });
            }
            PairingTaskEvent::Closed {
                session_id,
                reason,
                is_host,
            } => {
                self.cleanup_pairing_handle(is_host, &session_id).await;
                let _ = self.events_tx.send(EngineEvent::PairingFinished {
                    session_id,
                    success: false,
                    reason: Some(reason),
                    window_closed: true,
                });
            }
        }
    }

    async fn cleanup_pairing_handle(&self, is_host: bool, session_id: &str) {
        {
            let mut conf = self.pending_confirmations.lock().await;
            conf.remove(session_id);
        }
        let mut runtime_guard = self.runtime.lock().await;
        if let Some(state) = runtime_guard.as_mut() {
            if is_host {
                let clear = state
                    .pairing_host
                    .as_ref()
                    .map(|h| h.session_id == session_id)
                    .unwrap_or(false);
                if clear {
                    state.pairing_host = None;
                    let sync_port = self.active_sync_port.load(Ordering::SeqCst);
                    if let Some(ref mdns) = state.mdns {
                        let _ = mdns.update_announcement(sync_port, None);
                    }
                }
            } else {
                let clear = state
                    .pairing_client
                    .as_ref()
                    .map(|c| c.session_id == session_id)
                    .unwrap_or(false);
                if clear {
                    state.pairing_client = None;
                }
            }
        }
    }

    /// Where to reach a freshly paired peer: the address it was just talking from, else mDNS.
    fn pairing_sync_addr(&self, peer: &PairedPeerInfo) -> Option<SocketAddr> {
        peer.sync_addr.or_else(|| {
            self.discovered_peers
                .read()
                .ok()
                .and_then(|m| m.get(&peer.device_id).map(|d| d.sync_addr))
        })
    }

    async fn persist_paired_peer(&self, peer: &PairedPeerInfo) -> Result<usize, SyncError> {
        let last_addr = self.pairing_sync_addr(peer).map(|a| a.to_string());

        let trusted_peer = TrustedPeer {
            device_id: peer.device_id,
            display_name: sanitize_display_name(&peer.display_name),
            cert_sha256: peer.cert_sha256,
            cert_der: peer.cert_der.clone(),
            last_addr,
            paired_at_ms: now_unix_ms(),
        };

        let storage = Arc::clone(&self.storage);
        let peer_id = peer.device_id;
        let fp = peer.cert_sha256;
        let count = tokio::task::spawn_blocking(move || -> Result<usize, SyncError> {
            // Both users accepted: this also lifts a previous revocation on purpose.
            storage.trust_paired_peer(&trusted_peer)?;
            Ok(storage.trusted_peers()?.len())
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        self.trust_store.trust_paired(peer_id, fp);
        Ok(count)
    }
}

/// The slot of `blake3`, only if it still belongs to the task holding `notify`.
fn own_slot<'a>(
    downloads: &'a mut HashMap<[u8; 32], DownloadSlot>,
    blake3: &[u8; 32],
    notify: &Arc<Notify>,
) -> Option<&'a mut DownloadSlot> {
    downloads
        .get_mut(blake3)
        .filter(|slot| Arc::ptr_eq(&slot.notify, notify))
}

/// The file is still, byte by byte, the one that was received.
fn is_unchanged(
    sink: &dyn BlobSink,
    locator: &str,
    blake3: &[u8; 32],
) -> Result<bool, SinkError> {
    let mut reader = sink.open_blob_reader(locator)?;
    let len = reader.len();
    match hash_blob_reader(&mut *reader, len) {
        Ok(actual) => Ok(actual == *blake3),
        Err(e) => Err(SinkError::Io(e.to_string())),
    }
}

/// New address to announce, or `None` while the current one is still valid or there is no network.
fn changed_lan_ip(current: IpAddr, available: &[Ipv4Addr]) -> Option<IpAddr> {
    if available.iter().any(|ip| IpAddr::V4(*ip) == current) {
        return None;
    }
    available.first().copied().map(IpAddr::V4)
}

fn describe_save_error(err: &SyncError) -> String {
    match err {
        SyncError::Storage(StorageError::TrustedPeersFull) => {
            "Este equipo ya tiene el máximo de equipos emparejados. Revoca uno que ya no uses."
                .into()
        }
        _ => "No se pudo guardar el emparejamiento en este equipo.".into(),
    }
}

enum IngestAction {
    Inserted,
    Ignored,
    GapDetected,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_change_is_detected_only_when_the_current_ip_is_gone() {
        let home = Ipv4Addr::new(192, 168, 1, 20);
        let office = Ipv4Addr::new(10, 0, 0, 7);
        let offline = IpAddr::V4(Ipv4Addr::LOCALHOST);
        assert_eq!(changed_lan_ip(IpAddr::V4(home), &[office, home]), None);
        assert_eq!(changed_lan_ip(IpAddr::V4(home), &[]), None);
        assert_eq!(
            changed_lan_ip(IpAddr::V4(home), &[office]),
            Some(IpAddr::V4(office))
        );
        // The app was opened before the Wi-Fi connected.
        assert_eq!(changed_lan_ip(offline, &[home]), Some(IpAddr::V4(home)));
    }

    #[test]
    fn retries_always_pause() {
        for failures in 1..40 {
            assert!(network_retry_delay(failures) >= Duration::from_secs(2));
            assert!(network_retry_delay(failures) <= Duration::from_secs(60));
            assert!(local_retry_delay(failures) >= Duration::from_secs(15));
        }
    }
}
