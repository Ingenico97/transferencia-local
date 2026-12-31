//! Puente UniFFI 0.28 para Android (Jetpack Compose) sobre `core-sync` y `core-storage`.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::thread::JoinHandle as StdJoinHandle;

use core_storage::{
    device_id_from_hex, device_id_to_hex, msg_id_from_uuid_string, msg_id_to_uuid_string,
    BlobState, ChatMeta, DeletionOutcome, DeletionScope, DeletionStatus, DeviceId, LocalBlobEntry, MessageBody, MessageRecord, StorageError,
    CHUNK_SIZE_BYTES,
};
use core_relay::{Host, Kind, RelayClient, RelayStatus};
use core_sync::{
    BlobReader, BlobSink, DiscoveredPairingHost, EngineConfig, EngineEvent, LocalChatEngine,
    LocalInfo, PairingPayload, PeerInfo, SinkError as CoreSinkError, SyncError,
};
use tokio::runtime::{Builder as RuntimeBuilder, Runtime};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

uniffi::setup_scaffolding!();

// ---------------------------------------------------------------------------
// UniFFI Records & Enums (exact contract from docs/designs/local_chat.md)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NodeConfig {
    /// Directory where `local_chat.redb` lives (e.g. `context.filesDir` on Android).
    pub data_dir: String,
    /// Private Rust-owned staging directory for `.part` files (e.g. `filesDir/staging`, NOT `cacheDir`).
    pub staging_dir: String,
    /// Human-readable device display name (sanitized to <= 64 UTF-8 bytes).
    pub display_name: String,
    /// `None` attempts `DEFAULT_SYNC_PORT` (`41720`) with fallback to ephemeral port `0`.
    pub sync_port: Option<u16>,
    /// `None` auto-selects the preferred RFC 1918 private IPv4 address.
    pub advertise_ip: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LocalInfoDto {
    pub device_id_hex: String,
    pub display_name: String,
    pub sync_port: u16,
    pub local_ips: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PeerDto {
    pub device_id_hex: String,
    /// Nickname chosen on this device, else `device_name`.
    pub display_name: String,
    /// Name the peer announces for itself.
    pub device_name: String,
    pub cert_fp_hex: String,
    pub online: bool,
    pub last_addr: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairingPayloadDto {
    pub session_id: String,
    pub qr_uri: String,
    pub addr: String,
    pub manual_code: String,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DiscoveredPairingHostDto {
    pub device_id_hex: String,
    pub display_name: String,
    pub addr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum BlobStateDto {
    Available,
    Partial {
        received_bytes: u64,
        total_bytes: u64,
    },
    Pending,
    UnavailableAtSource,
    /// The sender modified the file after sharing it.
    SourceChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum MessageKindDto {
    Text,
    Attachment,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MessageDto {
    /// UUIDv7 with lowercase hyphens (RFC 9562).
    pub msg_id: String,
    /// 32 lowercase hex characters without hyphens.
    pub origin_device_hex: String,
    pub is_local: bool,
    /// Position among the messages of its device; compared with [`ChatMetaDto::acks`].
    pub origin_seq: u64,
    pub created_at_ms: u64,
    pub kind: MessageKindDto,
    /// Message text or attachment caption.
    pub text: Option<String>,
    pub original_name: Option<String>,
    pub sanitized_name: Option<String>,
    pub size_bytes: Option<u64>,
    pub mime_type: Option<String>,
    pub blake3_hex: Option<String>,
    pub local_locator: Option<String>,
    pub blob_state: Option<BlobStateDto>,
}

/// Deliveries, cancellations and nicknames known by this device.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ChatMetaDto {
    /// Device -> last `origin_seq` of ours it confirmed.
    pub acks: HashMap<String, u64>,
    /// File (BLAKE3) -> devices that already hold it.
    pub receipts: HashMap<String, Vec<String>>,
    /// Files whose transfer was cancelled on this device.
    pub cancelled: Vec<String>,
    /// Device -> name chosen on this device.
    pub nicknames: HashMap<String, String>,
    /// Deliveries before this moment were not recorded.
    pub tracking_since_ms: u64,
    /// Deletions ordered on this device that reach others, newest first.
    pub deletions: Vec<DeletionDto>,
    /// File (BLAKE3) -> where the app saved it when it received it.
    pub received: HashMap<String, String>,
    /// Device -> last `localchat` version it used.
    pub protocols: HashMap<String, u8>,
}

/// Which devices delete a message.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum DeletionScopeDto {
    /// Also the ones paired later.
    Everywhere,
    Devices { ids: Vec<String> },
}

/// How a deletion ended on one device.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DeletionOutcomeDto {
    /// Ready to show after the name of the device.
    pub label: String,
    /// The file is still there for a reason the person should know.
    pub notable: bool,
}

/// How deleting several messages at once ended.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BatchDeletionDto {
    /// Messages ordered deleted; the ones already gone do not count.
    pub count: u32,
    /// What happened on this device with each one, if it was included.
    pub here: Vec<DeletionOutcomeDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DeletionAnswerDto {
    pub device_id_hex: String,
    /// `None` while it does not answer.
    pub outcome: Option<DeletionOutcomeDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DeletionDto {
    pub order_id: String,
    pub msg_id: String,
    /// The order also included this device.
    pub includes_here: bool,
    /// Devices it names; `None` is all of them.
    pub only: Option<Vec<String>>,
    pub was_attachment: bool,
    pub message_at_ms: u64,
    pub answers: Vec<DeletionAnswerDto>,
    pub pending: bool,
    /// It is waiting for a device, or left a file behind and nobody dismissed it.
    pub needs_attention: bool,
}

/// What [`PlatformBlobSink::remove_file`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FileRemovalDto {
    Deleted,
    Missing,
    Failed,
    /// Not among the received files.
    Outside,
}

fn outcome_to_dto(outcome: DeletionOutcome) -> DeletionOutcomeDto {
    DeletionOutcomeDto {
        label: outcome.label().into(),
        notable: outcome.is_notable(),
    }
}

fn scope_from_dto(scope: DeletionScopeDto) -> Result<DeletionScope, FfiError> {
    Ok(match scope {
        DeletionScopeDto::Everywhere => DeletionScope::Everywhere,
        DeletionScopeDto::Devices { ids } => DeletionScope::Devices(
            ids.iter().map(|id| parse_device_id_hex(id)).collect::<Result<_, _>>()?,
        ),
    })
}

fn deletion_to_dto(status: &DeletionStatus) -> DeletionDto {
    DeletionDto {
        order_id: msg_id_to_uuid_string(&status.order.order_id),
        msg_id: msg_id_to_uuid_string(&status.order.msg_id),
        includes_here: status.order.scope.includes(&status.order.issuer),
        only: match &status.order.scope {
            DeletionScope::Everywhere => None,
            DeletionScope::Devices(ids) => Some(ids.iter().map(device_id_to_hex).collect()),
        },
        was_attachment: status.order.was_attachment,
        message_at_ms: status.order.message_at_ms,
        answers: status
            .devices
            .iter()
            .map(|(id, outcome)| DeletionAnswerDto {
                device_id_hex: device_id_to_hex(id),
                outcome: outcome.map(outcome_to_dto),
            })
            .collect(),
        pending: status.is_pending(),
        needs_attention: status.needs_attention(),
    }
}

fn chat_meta_to_dto(meta: ChatMeta) -> ChatMetaDto {
    ChatMetaDto {
        acks: meta
            .acks
            .iter()
            .map(|(id, seq)| (device_id_to_hex(id), *seq))
            .collect(),
        receipts: meta
            .receipts
            .iter()
            .map(|(hash, ids)| (hex::encode(hash), ids.iter().map(device_id_to_hex).collect()))
            .collect(),
        cancelled: meta.cancelled.iter().map(hex::encode).collect(),
        nicknames: meta
            .nicknames
            .into_iter()
            .map(|(id, name)| (device_id_to_hex(&id), name))
            .collect(),
        tracking_since_ms: meta.tracking_since_ms,
        deletions: meta.deletions.iter().map(deletion_to_dto).collect(),
        received: meta
            .received
            .into_iter()
            .map(|(hash, locator)| (hex::encode(hash), locator))
            .collect(),
        protocols: meta
            .protocols
            .iter()
            .map(|(id, version)| (device_id_to_hex(id), *version))
            .collect(),
    }
}

// ---------------------------------------------------------------------------
// UniFFI Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum FfiError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("pairing error: {0}")]
    Pairing(String),
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum SinkError {
    #[error("I/O error: {0}")]
    Io(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("disk full: {0}")]
    DiskFull(String),
}

impl From<SinkError> for CoreSinkError {
    fn from(err: SinkError) -> Self {
        match err {
            SinkError::Io(msg) => Self::Io(msg),
            SinkError::PermissionDenied(msg) => Self::PermissionDenied(msg),
            SinkError::NotFound(msg) => Self::NotFound(msg),
            SinkError::DiskFull(msg) => Self::DiskFull(msg),
        }
    }
}

impl From<CoreSinkError> for SinkError {
    fn from(err: CoreSinkError) -> Self {
        match err {
            CoreSinkError::Io(msg) => Self::Io(msg),
            CoreSinkError::PermissionDenied(msg) => Self::PermissionDenied(msg),
            CoreSinkError::NotFound(msg) => Self::NotFound(msg),
            CoreSinkError::DiskFull(msg) => Self::DiskFull(msg),
        }
    }
}

impl From<StorageError> for FfiError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::InvalidInput(msg) => Self::InvalidInput(msg),
            StorageError::LimitExceeded(msg) => Self::LimitExceeded(msg.to_string()),
            StorageError::TrustedPeersFull => Self::LimitExceeded(err.to_string()),
            other => Self::Storage(other.to_string()),
        }
    }
}

impl From<SyncError> for FfiError {
    fn from(err: SyncError) -> Self {
        match err {
            SyncError::InvalidInput(msg) => Self::InvalidInput(msg),
            SyncError::LimitExceeded(msg) => Self::LimitExceeded(msg),
            SyncError::Pairing(msg) => Self::Pairing(msg),
            SyncError::Storage(e) => Self::from(e),
            SyncError::Sink(e) => Self::Storage(e.to_string()),
            SyncError::Io(e) => Self::Storage(e.to_string()),
            SyncError::NotFound(msg) => Self::InvalidInput(msg),
            SyncError::Tls(msg) => Self::Network(msg),
            SyncError::Network(msg) => Self::Network(msg),
            SyncError::Protocol { code, message } => {
                Self::Network(format!("protocol error ({code}): {message}"))
            }
            SyncError::SourceChanged => Self::Storage(err.to_string()),
            SyncError::NotRunning => Self::Network("La sincronización está detenida".into()),
        }
    }
}

fn sink_error_to_io(err: SinkError) -> std::io::Error {
    match err {
        SinkError::Io(msg) => std::io::Error::other(msg),
        SinkError::PermissionDenied(msg) => {
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, msg)
        }
        SinkError::NotFound(msg) => std::io::Error::new(std::io::ErrorKind::NotFound, msg),
        SinkError::DiskFull(msg) => std::io::Error::new(std::io::ErrorKind::StorageFull, msg),
    }
}

// ---------------------------------------------------------------------------
// UniFFI Foreign Callback Interfaces
// ---------------------------------------------------------------------------

#[uniffi::export(with_foreign)]
pub trait PlatformBlobSink: Send + Sync {
    fn publish_verified_blob(
        &self,
        staging_path: String,
        sanitized_name: String,
        mime_type: String,
        blake3_hex: String,
    ) -> Result<String, SinkError>;

    fn blob_exists_with_size(&self, local_locator: String, expected_size: u64) -> bool;

    /// Returns a detached read-only POSIX file descriptor (`ParcelFileDescriptor.detachFd()` on
    /// Android) for zero-copy streaming, or `None` when the provider is not seekable.
    fn open_read_fd(&self, local_locator: String) -> Result<Option<i32>, SinkError>;

    /// Bounded chunk fallback reader (`len <= 65_536`) used when `open_read_fd` returns `None`.
    fn read_chunk(
        &self,
        local_locator: String,
        offset: u64,
        len: u32,
    ) -> Result<Vec<u8>, SinkError>;

    fn resolve_source_size(&self, source_locator: String) -> Result<u64, SinkError>;

    /// Delete a file because its message was deleted. Unless `chosen_here` (the person picked it on
    /// this device), refuse anything the app did not save itself among the received files.
    fn remove_file(&self, local_locator: String, chosen_here: bool) -> FileRemovalDto;
}

#[uniffi::export(with_foreign)]
pub trait UiEventListener: Send + Sync {
    fn on_message_added(&self, msg: MessageDto);
    fn on_blob_progress(&self, blake3_hex: String, received_bytes: u64, total_bytes: u64);
    fn on_blob_state_changed(
        &self,
        blake3_hex: String,
        state: BlobStateDto,
        local_locator: Option<String>,
    );
    /// The download stopped with an error the user should see; `message` is ready to display.
    fn on_blob_download_failed(&self, blake3_hex: String, message: String);
    fn on_peer_status_changed(&self, device_id_hex: String, online: bool);
    fn on_pairing_confirmation_needed(
        &self,
        session_id: String,
        peer_name: String,
        sas_code: String,
        previously_revoked: bool,
    );
    /// `window_closed` is `false` when one attempt failed but the pairing window is still open.
    fn on_pairing_finished(
        &self,
        session_id: String,
        success: bool,
        reason: Option<String>,
        window_closed: bool,
    );
    fn on_active_transfer_count_changed(&self, count: u32);
    fn on_warning(&self, message: String);
    /// Deleted at once, by the person or by orders from another device.
    fn on_messages_removed(&self, msg_ids: Vec<String>);
    /// Some events did not arrive: read again whatever is on screen.
    fn on_events_lost(&self);
    /// Read [`LocalChatNode::chat_meta`] again.
    fn on_chat_meta_changed(&self);
    fn on_upload_progress(
        &self,
        blake3_hex: String,
        device_id_hex: String,
        sent_bytes: u64,
        total_bytes: u64,
    );
    fn on_upload_ended(&self, blake3_hex: String, device_id_hex: String, completed: bool);
    /// Read [`LocalChatNode::relay_view`] again.
    fn on_relay_changed(&self);
    /// Something that came from the relay is being saved, or not any more.
    fn on_relay_busy(&self, busy: bool);
}

/// Where the secrets of the relay are kept, which only this app can read.
#[uniffi::export(with_foreign)]
pub trait RelayStore: Send + Sync {
    fn load(&self) -> Option<Vec<u8>>;
    /// `None` deletes them. `false` if it could not be done.
    fn save(&self, secrets: Option<Vec<u8>>) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum RelayStatusDto {
    Off,
    NotLinked,
    Connecting,
    On,
    Retrying,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RelayViewDto {
    pub status: RelayStatusDto,
    pub linked: bool,
    /// Why it is retrying or stopped, ready to display.
    pub reason: Option<String>,
    pub address: Option<String>,
    /// Why something that arrived is not in the chat yet.
    pub problem: Option<String>,
    /// Names of the linked assistants, while connected.
    pub assistants: Vec<String>,
}

struct FfiRelayHost {
    store: Arc<dyn RelayStore>,
    events: std_mpsc::Sender<CallbackAction>,
}

impl Host for FfiRelayHost {
    fn save(&self, credentials: Option<&[u8]>) -> std::io::Result<()> {
        if self.store.save(credentials.map(<[u8]>::to_vec)) {
            Ok(())
        } else {
            Err(std::io::Error::other("Android no lo permitió"))
        }
    }

    fn changed(&self) {
        let _ = self.events.send(CallbackAction::RelayChanged);
    }

    fn busy(&self, on: bool) {
        let _ = self.events.send(CallbackAction::RelayBusy(on));
    }
}

// ---------------------------------------------------------------------------
// PlatformBlobSink -> core_sync::BlobSink Adapter (OwnedFd + bounded chunk fallback)
// ---------------------------------------------------------------------------

struct FfiBlobSinkAdapter {
    inner: Arc<dyn PlatformBlobSink>,
}

impl FfiBlobSinkAdapter {
    fn new(inner: Arc<dyn PlatformBlobSink>) -> Self {
        Self { inner }
    }
}

#[cfg(unix)]
struct FdBlobReader {
    file: std::fs::File,
    len: u64,
}

#[cfg(unix)]
impl BlobReader for FdBlobReader {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::os::unix::fs::FileExt;
        if buf.is_empty() || offset >= self.len {
            return Ok(0);
        }
        let max_read = buf
            .len()
            .min(usize::try_from(self.len.saturating_sub(offset)).unwrap_or(usize::MAX));
        self.file.read_at(&mut buf[..max_read], offset)
    }

    fn len(&self) -> u64 {
        self.len
    }
}

struct ChunkBlobReader {
    sink: Arc<dyn PlatformBlobSink>,
    local_locator: String,
    len: u64,
}

impl BlobReader for ChunkBlobReader {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() || offset >= self.len {
            return Ok(0);
        }
        let remaining = self.len.saturating_sub(offset);
        let max_req = buf
            .len()
            .min(CHUNK_SIZE_BYTES)
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        if max_req == 0 {
            return Ok(0);
        }
        let chunk = self
            .sink
            .read_chunk(self.local_locator.clone(), offset, max_req as u32)
            .map_err(sink_error_to_io)?;
        if chunk.len() > max_req {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "platform read_chunk returned {} bytes, exceeding requested {max_req}",
                    chunk.len()
                ),
            ));
        }
        let n = chunk.len();
        buf[..n].copy_from_slice(&chunk);
        Ok(n)
    }

    fn len(&self) -> u64 {
        self.len
    }
}

/// Rejects negative descriptors and reserved stdio descriptors (`0`, `1`, `2`) before
/// transferring ownership into `OwnedFd::from_raw_fd`.
#[cfg(any(unix, test))]
fn validate_detached_fd(raw_fd: i32) -> Result<i32, CoreSinkError> {
    if raw_fd <= 2 {
        return Err(CoreSinkError::Io(format!(
            "invalid file descriptor ({raw_fd}) from platform sink; expected fd > 2"
        )));
    }
    Ok(raw_fd)
}

impl BlobSink for FfiBlobSinkAdapter {
    fn publish_verified_blob(
        &self,
        staging_path: &Path,
        sanitized_name: &str,
        mime_type: &str,
        blake3: &[u8; 32],
    ) -> Result<String, CoreSinkError> {
        self.inner
            .publish_verified_blob(
                staging_path.to_string_lossy().into_owned(),
                sanitized_name.to_string(),
                mime_type.to_string(),
                hex::encode(blake3),
            )
            .map_err(CoreSinkError::from)
    }

    fn blob_exists_with_size(&self, local_locator: &str, expected_size: u64) -> bool {
        self.inner
            .blob_exists_with_size(local_locator.to_string(), expected_size)
    }

    fn open_blob_reader(&self, local_locator: &str) -> Result<Box<dyn BlobReader>, CoreSinkError> {
        let expected_size = self
            .inner
            .resolve_source_size(local_locator.to_string())
            .map_err(CoreSinkError::from)?;

        let fd_opt = self
            .inner
            .open_read_fd(local_locator.to_string())
            .map_err(CoreSinkError::from)?;

        #[cfg(unix)]
        if let Some(raw_fd) = fd_opt {
            use std::io::Seek;
            use std::os::fd::{FromRawFd, OwnedFd};

            let valid_fd = validate_detached_fd(raw_fd)?;
            // SAFETY: `PlatformBlobSink::open_read_fd` transfers sole ownership of a detached
            // read-only POSIX fd (`ParcelFileDescriptor.detachFd()`). We verified `valid_fd > 2`
            // (never negative or stdio 0/1/2) and immediately wrap it in `OwnedFd` -> `File` so
            // Drop always closes it cleanly.
            let owned_fd = unsafe { OwnedFd::from_raw_fd(valid_fd) };
            let mut file = std::fs::File::from(owned_fd);

            // Verify seekability; non-seekable pipes/providers drop `file` and fall back to chunks.
            if file.stream_position().is_ok() {
                let len = file
                    .metadata()
                    .ok()
                    .filter(|m| m.is_file())
                    .map(|m| m.len())
                    .unwrap_or(expected_size);
                return Ok(Box::new(FdBlobReader { file, len }));
            }
            debug!("detached fd for '{local_locator}' is not seekable; falling back to read_chunk");
        }

        #[cfg(not(unix))]
        if fd_opt.is_some() {
            debug!("ignoring Unix fd on non-Unix host; falling back to read_chunk");
        }

        Ok(Box::new(ChunkBlobReader {
            sink: Arc::clone(&self.inner),
            local_locator: local_locator.to_string(),
            len: expected_size,
        }))
    }

    fn remove_file(&self, local_locator: &str, chosen_here: bool) -> DeletionOutcome {
        match self.inner.remove_file(local_locator.to_string(), chosen_here) {
            FileRemovalDto::Deleted => DeletionOutcome::FileDeleted,
            FileRemovalDto::Missing => DeletionOutcome::FileMissing,
            FileRemovalDto::Failed => DeletionOutcome::FileFailed,
            FileRemovalDto::Outside => DeletionOutcome::KeptOutside,
        }
    }

    fn resolve_source_meta(&self, source_locator: &str) -> Result<u64, CoreSinkError> {
        self.inner
            .resolve_source_size(source_locator.to_string())
            .map_err(CoreSinkError::from)
    }
}

// ---------------------------------------------------------------------------
// Conversion & Parsing Helpers
// ---------------------------------------------------------------------------

fn parse_device_id_hex(input: &str) -> Result<DeviceId, FfiError> {
    device_id_from_hex(input.trim()).map_err(|e| FfiError::InvalidInput(e.to_string()))
}

fn parse_blake3_hex(input: &str) -> Result<[u8; 32], FfiError> {
    let trimmed = input.trim();
    if trimmed.len() != 64 {
        return Err(FfiError::InvalidInput(format!(
            "expected 64 hex chars for blake3, got {}",
            trimmed.len()
        )));
    }
    let bytes = hex::decode(trimmed)
        .map_err(|e| FfiError::InvalidInput(format!("invalid blake3 hex: {e}")))?;
    bytes
        .try_into()
        .map_err(|_| FfiError::InvalidInput("invalid blake3 length".into()))
}

fn parse_msg_id_uuid(input: &str) -> Result<[u8; 16], FfiError> {
    msg_id_from_uuid_string(input.trim()).map_err(|e| FfiError::InvalidInput(e.to_string()))
}

fn local_info_to_dto(info: LocalInfo) -> LocalInfoDto {
    LocalInfoDto {
        device_id_hex: device_id_to_hex(&info.device_id),
        display_name: info.display_name,
        sync_port: info.sync_port,
        local_ips: info.local_ips,
    }
}

fn peer_info_to_dto(peer: PeerInfo) -> PeerDto {
    PeerDto {
        device_id_hex: device_id_to_hex(&peer.device_id),
        display_name: peer.display_name,
        device_name: peer.device_name,
        cert_fp_hex: hex::encode(peer.cert_sha256),
        online: peer.online,
        last_addr: peer.last_addr,
    }
}

fn pairing_payload_to_dto(payload: PairingPayload) -> PairingPayloadDto {
    PairingPayloadDto {
        session_id: payload.session_id,
        qr_uri: payload.qr_uri,
        addr: payload.addr.to_string(),
        manual_code: payload.manual_code,
        expires_at_ms: payload.expires_at_ms,
    }
}

fn discovered_host_to_dto(host: DiscoveredPairingHost) -> DiscoveredPairingHostDto {
    DiscoveredPairingHostDto {
        device_id_hex: device_id_to_hex(&host.device_id),
        display_name: host.display_name,
        addr: host.pair_addr.to_string(),
    }
}

fn blob_state_to_dto(state: &BlobState, total_bytes: u64) -> BlobStateDto {
    match state {
        BlobState::Available => BlobStateDto::Available,
        BlobState::Partial { received_bytes, .. } => BlobStateDto::Partial {
            received_bytes: *received_bytes,
            total_bytes,
        },
        BlobState::UnavailableAtSource => BlobStateDto::UnavailableAtSource,
        BlobState::SourceChanged => BlobStateDto::SourceChanged,
    }
}

fn message_to_dto(
    record: &MessageRecord,
    blob: Option<&LocalBlobEntry>,
    local_device_id: &DeviceId,
) -> MessageDto {
    let msg_id = msg_id_to_uuid_string(&record.msg_id);
    let origin_device_hex = device_id_to_hex(&record.origin_device);
    let is_local = record.origin_device == *local_device_id;

    match &record.body {
        MessageBody::Text { content } => MessageDto {
            msg_id,
            origin_device_hex,
            is_local,
            origin_seq: record.origin_seq,
            created_at_ms: record.created_at_ms,
            kind: MessageKindDto::Text,
            text: Some(content.clone()),
            original_name: None,
            sanitized_name: None,
            size_bytes: None,
            mime_type: None,
            blake3_hex: None,
            local_locator: None,
            blob_state: None,
        },
        MessageBody::Attachment(meta) => {
            let (local_locator, blob_state) = match blob {
                Some(entry) => {
                    let loc = if entry.local_locator.is_empty() {
                        None
                    } else {
                        Some(entry.local_locator.clone())
                    };
                    (loc, Some(blob_state_to_dto(&entry.state, meta.size_bytes)))
                }
                None => (None, Some(BlobStateDto::Pending)),
            };
            MessageDto {
                msg_id,
                origin_device_hex,
                is_local,
                origin_seq: record.origin_seq,
                created_at_ms: record.created_at_ms,
                kind: MessageKindDto::Attachment,
                text: meta.caption.clone(),
                original_name: Some(meta.original_name.clone()),
                sanitized_name: Some(meta.sanitized_name.clone()),
                size_bytes: Some(meta.size_bytes),
                mime_type: Some(meta.mime_type.clone()),
                blake3_hex: Some(hex::encode(meta.blake3)),
                local_locator,
                blob_state,
            }
        }
    }
}

fn validate_node_config(config: &NodeConfig) -> Result<EngineConfig, FfiError> {
    if config.data_dir.trim().is_empty() {
        return Err(FfiError::InvalidInput("data_dir cannot be empty".into()));
    }
    if config.staging_dir.trim().is_empty() {
        return Err(FfiError::InvalidInput("staging_dir cannot be empty".into()));
    }

    let advertise_ip = match config.advertise_ip.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) => {
            raw.parse::<IpAddr>().map_err(|_| {
                FfiError::InvalidInput(format!("invalid advertise_ip address: '{raw}'"))
            })?;
            Some(raw.to_string())
        }
    };

    let mut engine_cfg = EngineConfig::new(
        PathBuf::from(&config.data_dir),
        PathBuf::from(&config.staging_dir),
        config.display_name.clone(),
    );
    engine_cfg.sync_port = config.sync_port;
    engine_cfg.advertise_ip = advertise_ip;
    Ok(engine_cfg)
}

// ---------------------------------------------------------------------------
// Ordered Callback Dispatch
// ---------------------------------------------------------------------------

enum CallbackAction {
    RelayChanged,
    RelayBusy(bool),
    MessageAdded(MessageDto),
    BlobProgress {
        blake3_hex: String,
        received_bytes: u64,
        total_bytes: u64,
    },
    BlobStateChanged {
        blake3_hex: String,
        state: BlobStateDto,
        local_locator: Option<String>,
    },
    BlobDownloadFailed {
        blake3_hex: String,
        message: String,
    },
    PeerStatusChanged {
        device_id_hex: String,
        online: bool,
    },
    PairingConfirmationNeeded {
        session_id: String,
        peer_name: String,
        sas_code: String,
        previously_revoked: bool,
    },
    PairingFinished {
        session_id: String,
        success: bool,
        reason: Option<String>,
        window_closed: bool,
    },
    ActiveTransferCountChanged(u32),
    Warning(String),
    MessagesRemoved(Vec<String>),
    EventsLost,
    ChatMetaChanged,
    UploadProgress {
        blake3_hex: String,
        device_id_hex: String,
        sent_bytes: u64,
        total_bytes: u64,
    },
    UploadEnded {
        blake3_hex: String,
        device_id_hex: String,
        completed: bool,
    },
}

fn dispatch_callback(listener: &dyn UiEventListener, action: CallbackAction) {
    match action {
        CallbackAction::MessageAdded(msg) => listener.on_message_added(msg),
        CallbackAction::RelayChanged => listener.on_relay_changed(),
        CallbackAction::RelayBusy(busy) => listener.on_relay_busy(busy),
        CallbackAction::BlobProgress {
            blake3_hex,
            received_bytes,
            total_bytes,
        } => listener.on_blob_progress(blake3_hex, received_bytes, total_bytes),
        CallbackAction::BlobStateChanged {
            blake3_hex,
            state,
            local_locator,
        } => listener.on_blob_state_changed(blake3_hex, state, local_locator),
        CallbackAction::BlobDownloadFailed {
            blake3_hex,
            message,
        } => listener.on_blob_download_failed(blake3_hex, message),
        CallbackAction::PeerStatusChanged {
            device_id_hex,
            online,
        } => listener.on_peer_status_changed(device_id_hex, online),
        CallbackAction::PairingConfirmationNeeded {
            session_id,
            peer_name,
            sas_code,
            previously_revoked,
        } => listener.on_pairing_confirmation_needed(
            session_id,
            peer_name,
            sas_code,
            previously_revoked,
        ),
        CallbackAction::PairingFinished {
            session_id,
            success,
            reason,
            window_closed,
        } => listener.on_pairing_finished(session_id, success, reason, window_closed),
        CallbackAction::ActiveTransferCountChanged(count) => {
            listener.on_active_transfer_count_changed(count)
        }
        CallbackAction::Warning(message) => listener.on_warning(message),
        CallbackAction::MessagesRemoved(msg_ids) => listener.on_messages_removed(msg_ids),
        CallbackAction::EventsLost => listener.on_events_lost(),
        CallbackAction::ChatMetaChanged => listener.on_chat_meta_changed(),
        CallbackAction::UploadProgress {
            blake3_hex,
            device_id_hex,
            sent_bytes,
            total_bytes,
        } => listener.on_upload_progress(blake3_hex, device_id_hex, sent_bytes, total_bytes),
        CallbackAction::UploadEnded {
            blake3_hex,
            device_id_hex,
            completed,
        } => listener.on_upload_ended(blake3_hex, device_id_hex, completed),
    }
}

fn resolve_total_bytes_for_blob(engine: &LocalChatEngine, blake3: &[u8; 32], fallback: u64) -> u64 {
    let storage = engine.storage();
    if let Ok(Some(entry)) = storage.get_blob(blake3) {
        return entry.size_bytes;
    }
    if let Ok(Some(meta)) = storage.find_attachment_by_blake3(blake3) {
        return meta.size_bytes;
    }
    fallback
}

// ---------------------------------------------------------------------------
// UniFFI Object: FileHasher
// ---------------------------------------------------------------------------

/// BLAKE3 of something read in parts, to compare it with [`MessageDto::blake3_hex`].
#[derive(uniffi::Object)]
pub struct FileHasher(Mutex<blake3::Hasher>);

#[uniffi::export]
impl FileHasher {
    #[uniffi::constructor]
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self(Mutex::new(blake3::Hasher::new()))
    }

    pub fn update(&self, part: Vec<u8>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).update(&part);
    }

    pub fn finish_hex(&self) -> String {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).finalize().to_hex().to_string()
    }
}

// ---------------------------------------------------------------------------
// UniFFI Object: LocalChatNode
// ---------------------------------------------------------------------------

#[derive(uniffi::Object)]
pub struct LocalChatNode {
    runtime: Runtime,
    engine: LocalChatEngine,
    relay: Mutex<Option<RelayClient>>,
    local_device_id: DeviceId,
    shutdown_tx: watch::Sender<bool>,
    event_pump: Mutex<Option<JoinHandle<()>>>,
    callback_thread: Mutex<Option<StdJoinHandle<()>>>,
}

#[uniffi::export]
impl LocalChatNode {
    #[uniffi::constructor]
    pub fn new(
        config: NodeConfig,
        blob_sink: Arc<dyn PlatformBlobSink>,
        listener: Arc<dyn UiEventListener>,
        relay_store: Arc<dyn RelayStore>,
    ) -> Result<Self, FfiError> {
        let engine_cfg = validate_node_config(&config)?;
        Self::from_engine_config(engine_cfg, blob_sink, listener, relay_store)
    }

    pub fn local_info(&self) -> LocalInfoDto {
        local_info_to_dto(self.engine.local_info())
    }

    pub fn start(&self) -> Result<(), FfiError> {
        self.runtime
            .block_on(self.engine.start())
            .map_err(FfiError::from)
    }

    pub fn stop(&self) {
        self.runtime.block_on(self.engine.stop());
    }

    /// Files being sent or received right now, to catch up after `on_events_lost`.
    pub fn active_transfers(&self) -> u32 {
        self.engine.active_transfers()
    }

    pub fn send_text(&self, text: String) -> Result<MessageDto, FfiError> {
        let record = self
            .runtime
            .block_on(self.engine.send_text(text))
            .map_err(FfiError::from)?;
        Ok(message_to_dto(&record, None, &self.local_device_id))
    }

    pub fn send_attachment(
        &self,
        source_locator: String,
        original_name: String,
        mime_type: Option<String>,
        caption: Option<String>,
    ) -> Result<MessageDto, FfiError> {
        let (record, blob) = self
            .runtime
            .block_on(self.engine.send_attachment(
                source_locator,
                original_name,
                mime_type,
                caption,
            ))
            .map_err(FfiError::from)?;
        Ok(message_to_dto(&record, Some(&blob), &self.local_device_id))
    }

    pub fn list_messages(
        &self,
        before_msg_id: Option<String>,
        limit: u32,
    ) -> Result<Vec<MessageDto>, FfiError> {
        let before = match before_msg_id.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(raw) => Some(parse_msg_id_uuid(raw)?),
        };
        let items = self
            .runtime
            .block_on(self.engine.list_messages(before, limit as usize))
            .map_err(FfiError::from)?;
        Ok(items
            .iter()
            .map(|(rec, blob)| message_to_dto(rec, blob.as_ref(), &self.local_device_id))
            .collect())
    }

    pub fn list_peers(&self) -> Result<Vec<PeerDto>, FfiError> {
        let peers = self
            .runtime
            .block_on(self.engine.list_peers())
            .map_err(FfiError::from)?;
        Ok(peers.into_iter().map(peer_info_to_dto).collect())
    }

    pub fn start_pairing(&self) -> Result<PairingPayloadDto, FfiError> {
        let payload = self
            .runtime
            .block_on(self.engine.start_pairing())
            .map_err(FfiError::from)?;
        Ok(pairing_payload_to_dto(payload))
    }

    pub fn cancel_pairing(&self) {
        self.runtime.block_on(self.engine.cancel_pairing());
    }

    pub fn confirm_pairing(&self, session_id: String, accept: bool) -> Result<(), FfiError> {
        if session_id.trim().is_empty() {
            return Err(FfiError::InvalidInput("session_id cannot be empty".into()));
        }
        self.runtime
            .block_on(self.engine.confirm_pairing(session_id.trim(), accept))
            .map_err(FfiError::from)
    }

    pub fn pair_with_qr(&self, qr_uri: String) -> Result<String, FfiError> {
        self.runtime
            .block_on(self.engine.pair_with_qr(&qr_uri))
            .map_err(FfiError::from)
    }

    pub fn pair_with_manual(&self, addr: String, manual_code: String) -> Result<String, FfiError> {
        self.runtime
            .block_on(self.engine.pair_with_manual(&addr, &manual_code))
            .map_err(FfiError::from)
    }

    pub fn list_pairing_hosts(&self) -> Vec<DiscoveredPairingHostDto> {
        self.engine
            .list_pairing_hosts()
            .into_iter()
            .map(discovered_host_to_dto)
            .collect()
    }

    pub fn revoke_peer(&self, device_id_hex: String) -> Result<(), FfiError> {
        let id = parse_device_id_hex(&device_id_hex)?;
        self.runtime
            .block_on(self.engine.revoke_peer(id))
            .map_err(FfiError::from)
    }

    pub fn retry_blob_download(&self, blake3_hex: String) -> Result<(), FfiError> {
        let hash = parse_blake3_hex(&blake3_hex)?;
        self.runtime
            .block_on(self.engine.retry_blob_download(hash))
            .map_err(FfiError::from)
    }

    pub fn chat_meta(&self) -> Result<ChatMetaDto, FfiError> {
        self.runtime
            .block_on(self.engine.chat_meta())
            .map(chat_meta_to_dto)
            .map_err(FfiError::from)
    }

    /// Deletes a message on the devices of `scope`; the ones that are off do it when they return.
    /// `chosen_file` is the file the person agreed to delete here. Returns what happened here, if
    /// this device was included.
    pub fn delete_message(
        &self,
        msg_id: String,
        scope: DeletionScopeDto,
        delete_files: bool,
        chosen_file: Option<String>,
    ) -> Result<Option<DeletionOutcomeDto>, FfiError> {
        let id = parse_msg_id_uuid(&msg_id)?;
        let scope = scope_from_dto(scope)?;
        self.runtime
            .block_on(self.engine.delete_message(id, scope, delete_files, chosen_file))
            .map(|here| here.map(outcome_to_dto))
            .map_err(FfiError::from)
    }

    /// Deletes several messages at once, with the strict rules about files.
    pub fn delete_messages(
        &self,
        msg_ids: Vec<String>,
        scope: DeletionScopeDto,
        delete_files: bool,
    ) -> Result<BatchDeletionDto, FfiError> {
        let ids = msg_ids.iter().map(|id| parse_msg_id_uuid(id)).collect::<Result<_, _>>()?;
        let scope = scope_from_dto(scope)?;
        self.runtime
            .block_on(self.engine.delete_messages(ids, scope, delete_files))
            .map(|done| BatchDeletionDto {
                count: done.count as u32,
                here: done.here.into_iter().map(outcome_to_dto).collect(),
            })
            .map_err(FfiError::from)
    }

    /// Stops listing every answered deletion; the ones waiting for a device stay.
    pub fn dismiss_answered_deletions(&self) -> Result<(), FfiError> {
        self.runtime
            .block_on(self.engine.dismiss_answered_deletions())
            .map_err(FfiError::from)
    }

    /// Stops listing an answered deletion.
    pub fn dismiss_deletion(&self, order_id: String) -> Result<(), FfiError> {
        let id = parse_msg_id_uuid(&order_id)?;
        self.runtime
            .block_on(self.engine.dismiss_deletion(id))
            .map_err(FfiError::from)
    }

    /// Stops sending and receiving a file until `retry_blob_download`.
    pub fn cancel_transfer(&self, blake3_hex: String) -> Result<(), FfiError> {
        let hash = parse_blake3_hex(&blake3_hex)?;
        self.runtime
            .block_on(self.engine.cancel_transfer(hash))
            .map_err(FfiError::from)
    }

    /// Looks for disconnected peers now and sends again what they did not confirm.
    pub fn retry_delivery(&self) -> Result<(), FfiError> {
        self.runtime
            .block_on(self.engine.retry_delivery())
            .map_err(FfiError::from)
    }

    /// Connect with the relay or stop. It works away from home, with or without [`Self::start`].
    pub fn set_relay(&self, on: bool) {
        self.with_relay(|r| r.set(on));
    }

    pub fn relay_view(&self) -> RelayViewDto {
        self.with_relay(|r| {
            let view = r.view();
            let (status, reason) = match view.status {
                RelayStatus::Off => (RelayStatusDto::Off, None),
                RelayStatus::NotLinked => (RelayStatusDto::NotLinked, None),
                RelayStatus::Connecting => (RelayStatusDto::Connecting, None),
                RelayStatus::On => (RelayStatusDto::On, None),
                RelayStatus::Retrying(reason) => (RelayStatusDto::Retrying, Some(reason)),
                RelayStatus::Stopped(reason) => (RelayStatusDto::Stopped, Some(reason)),
            };
            RelayViewDto {
                status,
                linked: r.is_linked(),
                reason,
                address: view.address,
                problem: view.problem,
                assistants: view.assistants.into_iter().map(|a| a.label).collect(),
            }
        })
        .expect("only taken when it is dropped")
    }

    /// With what the QR of the PC says. How it goes is told by [`Self::relay_view`].
    pub fn link_relay(&self, uri: String) -> Result<(), FfiError> {
        self.with_relay(|r| r.link_with_uri(&uri))
            .expect("only taken when it is dropped")
            .map_err(FfiError::InvalidInput)
    }

    pub fn unlink_relay(&self) {
        self.with_relay(RelayClient::unlink);
    }

    /// A good moment to look for what is waiting in the relay.
    pub fn nudge_relay(&self) {
        self.with_relay(RelayClient::nudge);
    }

    /// Name shown on this device for another one; empty removes it.
    pub fn set_nickname(&self, device_id_hex: String, name: String) -> Result<(), FfiError> {
        let id = parse_device_id_hex(&device_id_hex)?;
        self.runtime
            .block_on(self.engine.set_nickname(id, name))
            .map_err(FfiError::from)
    }

    /// Name this device announces to the others.
    pub fn set_display_name(&self, name: String) -> Result<String, FfiError> {
        self.runtime
            .block_on(self.engine.set_display_name(name))
            .map_err(FfiError::from)
    }
}

impl LocalChatNode {
    fn with_relay<T>(&self, work: impl FnOnce(&RelayClient) -> T) -> Option<T> {
        self.relay.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(work)
    }

    fn from_engine_config(
        engine_cfg: EngineConfig,
        blob_sink: Arc<dyn PlatformBlobSink>,
        listener: Arc<dyn UiEventListener>,
        relay_store: Arc<dyn RelayStore>,
    ) -> Result<Self, FfiError> {
        let runtime = RuntimeBuilder::new_multi_thread()
            .enable_all()
            .thread_name("localchat-rt")
            .build()
            .map_err(|e| FfiError::Network(format!("failed to create Tokio runtime: {e}")))?;

        let sink_adapter: Arc<dyn BlobSink> = Arc::new(FfiBlobSinkAdapter::new(blob_sink));
        let engine = LocalChatEngine::new(engine_cfg, sink_adapter).map_err(FfiError::from)?;
        let local_device_id = engine.local_info().device_id;

        // Subscribe before any start() call so no events are missed.
        let mut events_rx = engine.subscribe();
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        // Single dedicated callback thread preserves strict FIFO event ordering without ever
        // blocking Tokio async worker threads.
        let (cb_tx, cb_rx) = std_mpsc::channel::<CallbackAction>();
        let callback_thread = std::thread::Builder::new()
            .name("localchat-ui-cb".to_string())
            .spawn(move || {
                while let Ok(action) = cb_rx.recv() {
                    dispatch_callback(&*listener, action);
                }
            })
            .map_err(|e| FfiError::Network(format!("failed to spawn UI callback thread: {e}")))?;

        let secrets = relay_store.load();
        let host = Arc::new(FfiRelayHost { store: relay_store, events: cb_tx.clone() });
        let relay = RelayClient::new(runtime.handle(), engine.clone(), host, Kind::Android, secrets.as_deref());

        let engine_for_pump = engine.clone();
        let event_pump = runtime.spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    res = events_rx.recv() => {
                        match res {
                            Ok(event) => {
                                let action = match event {
                                    EngineEvent::MessageAdded { record, blob } => {
                                        CallbackAction::MessageAdded(message_to_dto(
                                            &record,
                                            blob.as_ref(),
                                            &local_device_id,
                                        ))
                                    }
                                    EngineEvent::BlobProgress {
                                        blake3,
                                        received_bytes,
                                        total_bytes,
                                    } => CallbackAction::BlobProgress {
                                        blake3_hex: hex::encode(blake3),
                                        received_bytes,
                                        total_bytes,
                                    },
                                    EngineEvent::BlobStateChanged {
                                        blake3,
                                        state,
                                        local_locator,
                                    } => {
                                        let total_bytes = match &state {
                                            BlobState::Partial { received_bytes, .. } => {
                                                let eng = engine_for_pump.clone();
                                                let fallback = *received_bytes;
                                                tokio::task::spawn_blocking(move || {
                                                    resolve_total_bytes_for_blob(&eng, &blake3, fallback)
                                                })
                                                .await
                                                .unwrap_or(fallback)
                                            }
                                            _ => 0,
                                        };
                                        CallbackAction::BlobStateChanged {
                                            blake3_hex: hex::encode(blake3),
                                            state: blob_state_to_dto(&state, total_bytes),
                                            local_locator,
                                        }
                                    }
                                    EngineEvent::BlobDownloadFailed { blake3, message } => {
                                        CallbackAction::BlobDownloadFailed {
                                            blake3_hex: hex::encode(blake3),
                                            message,
                                        }
                                    }
                                    EngineEvent::PeerStatusChanged { device_id, online } => {
                                        CallbackAction::PeerStatusChanged {
                                            device_id_hex: device_id_to_hex(&device_id),
                                            online,
                                        }
                                    }
                                    EngineEvent::PairingConfirmationNeeded {
                                        session_id,
                                        peer_name,
                                        sas_code,
                                        previously_revoked,
                                    } => CallbackAction::PairingConfirmationNeeded {
                                        session_id,
                                        peer_name,
                                        sas_code,
                                        previously_revoked,
                                    },
                                    EngineEvent::PairingFinished {
                                        session_id,
                                        success,
                                        reason,
                                        window_closed,
                                    } => CallbackAction::PairingFinished {
                                        session_id,
                                        success,
                                        reason,
                                        window_closed,
                                    },
                                    EngineEvent::ActiveTransferCountChanged { count } => {
                                        CallbackAction::ActiveTransferCountChanged(count)
                                    }
                                    EngineEvent::Warning { message } => {
                                        CallbackAction::Warning(message)
                                    }
                                    EngineEvent::MessagesRemoved { msg_ids } => {
                                        CallbackAction::MessagesRemoved(
                                            msg_ids.iter().map(msg_id_to_uuid_string).collect(),
                                        )
                                    }
                                    EngineEvent::ChatMetaChanged => CallbackAction::ChatMetaChanged,
                                    EngineEvent::UploadProgress {
                                        blake3,
                                        device_id,
                                        sent_bytes,
                                        total_bytes,
                                    } => CallbackAction::UploadProgress {
                                        blake3_hex: hex::encode(blake3),
                                        device_id_hex: device_id_to_hex(&device_id),
                                        sent_bytes,
                                        total_bytes,
                                    },
                                    EngineEvent::UploadEnded {
                                        blake3,
                                        device_id,
                                        completed,
                                    } => CallbackAction::UploadEnded {
                                        blake3_hex: hex::encode(blake3),
                                        device_id_hex: device_id_to_hex(&device_id),
                                        completed,
                                    },
                                };
                                if cb_tx.send(action).is_err() {
                                    break;
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                warn!("core-ffi UI event listener lagged by {skipped} events");
                                let _ = cb_tx.send(CallbackAction::EventsLost);
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        });

        Ok(Self {
            runtime,
            engine,
            relay: Mutex::new(Some(relay)),
            local_device_id,
            shutdown_tx,
            event_pump: Mutex::new(Some(event_pump)),
            callback_thread: Mutex::new(Some(callback_thread)),
        })
    }
}

impl Drop for LocalChatNode {
    fn drop(&mut self) {
        // It holds a way to the callback thread, which ends when nobody else does.
        if let Some(relay) = self.relay.lock().ok().and_then(|mut r| r.take()) {
            self.runtime.block_on(relay.close());
        }
        self.runtime.block_on(self.engine.stop());
        let _ = self.shutdown_tx.send(true);
        if let Ok(mut guard) = self.event_pump.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
                let _ = self.runtime.block_on(handle);
            }
        }
        if let Ok(mut guard) = self.callback_thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use core_storage::AttachmentMeta;
    use std::collections::HashMap;
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    #[test]
    fn a_file_read_in_parts_has_the_hash_of_the_whole() {
        let data: Vec<u8> = (0..200_000u32).map(|n| n as u8).collect();
        let hasher = FileHasher::new();
        data.chunks(65_536).for_each(|part| hasher.update(part.to_vec()));
        assert_eq!(hasher.finish_hex(), hex::encode(blake3::hash(&data).as_bytes()));
    }

    struct MemoryPlatformSink {
        blobs: Mutex<HashMap<String, Vec<u8>>>,
        read_chunk_calls: AtomicUsize,
        oversized_chunk_mode: bool,
    }

    impl MemoryPlatformSink {
        fn new() -> Self {
            Self {
                blobs: Mutex::new(HashMap::new()),
                read_chunk_calls: AtomicUsize::new(0),
                oversized_chunk_mode: false,
            }
        }

        fn insert(&self, locator: &str, data: Vec<u8>) {
            self.blobs
                .lock()
                .unwrap()
                .insert(locator.to_string(), data);
        }
    }

    impl PlatformBlobSink for MemoryPlatformSink {
        fn publish_verified_blob(
            &self,
            staging_path: String,
            sanitized_name: String,
            _mime_type: String,
            blake3_hex: String,
        ) -> Result<String, SinkError> {
            let bytes = std::fs::read(&staging_path)
                .map_err(|e| SinkError::Io(format!("read staging failed: {e}")))?;
            let locator = format!("content://media/external/downloads/{blake3_hex}/{sanitized_name}");
            self.blobs.lock().unwrap().insert(locator.clone(), bytes);
            Ok(locator)
        }

        fn blob_exists_with_size(&self, local_locator: String, expected_size: u64) -> bool {
            self.blobs
                .lock()
                .unwrap()
                .get(&local_locator)
                .map(|b| b.len() as u64 == expected_size)
                .unwrap_or(false)
        }

        fn open_read_fd(&self, _local_locator: String) -> Result<Option<i32>, SinkError> {
            Ok(None)
        }

        fn read_chunk(
            &self,
            local_locator: String,
            offset: u64,
            len: u32,
        ) -> Result<Vec<u8>, SinkError> {
            self.read_chunk_calls.fetch_add(1, Ordering::SeqCst);
            if self.oversized_chunk_mode {
                return Ok(vec![0xAA; (len as usize) + 16]);
            }
            let guard = self.blobs.lock().unwrap();
            let Some(data) = guard.get(&local_locator) else {
                return Err(SinkError::NotFound(format!("missing {local_locator}")));
            };
            let start = usize::try_from(offset).unwrap_or(data.len()).min(data.len());
            let end = start.saturating_add(len as usize).min(data.len());
            Ok(data[start..end].to_vec())
        }

        fn remove_file(&self, local_locator: String, _chosen_here: bool) -> FileRemovalDto {
            match self.blobs.lock().unwrap().remove(&local_locator) {
                Some(_) => FileRemovalDto::Deleted,
                None => FileRemovalDto::Missing,
            }
        }

        fn resolve_source_size(&self, source_locator: String) -> Result<u64, SinkError> {
            self.blobs
                .lock()
                .unwrap()
                .get(&source_locator)
                .map(|b| b.len() as u64)
                .ok_or_else(|| SinkError::NotFound(format!("missing {source_locator}")))
        }
    }

    #[derive(Default)]
    struct RecordingListener {
        messages: Mutex<Vec<MessageDto>>,
        warnings: Mutex<Vec<String>>,
        removed: Mutex<Vec<Vec<String>>>,
    }

    impl UiEventListener for RecordingListener {
        fn on_message_added(&self, msg: MessageDto) {
            self.messages.lock().unwrap().push(msg);
        }
        fn on_blob_progress(&self, _blake3_hex: String, _received_bytes: u64, _total_bytes: u64) {}
        fn on_blob_state_changed(
            &self,
            _blake3_hex: String,
            _state: BlobStateDto,
            _local_locator: Option<String>,
        ) {
        }
        fn on_blob_download_failed(&self, _blake3_hex: String, _message: String) {}
        fn on_peer_status_changed(&self, _device_id_hex: String, _online: bool) {}
        fn on_pairing_confirmation_needed(
            &self,
            _session_id: String,
            _peer_name: String,
            _sas_code: String,
            _previously_revoked: bool,
        ) {
        }
        fn on_pairing_finished(
            &self,
            _session_id: String,
            _success: bool,
            _reason: Option<String>,
            _window_closed: bool,
        ) {
        }
        fn on_active_transfer_count_changed(&self, _count: u32) {}
        fn on_warning(&self, message: String) {
            self.warnings.lock().unwrap().push(message);
        }
        fn on_messages_removed(&self, msg_ids: Vec<String>) {
            self.removed.lock().unwrap().push(msg_ids);
        }
        fn on_events_lost(&self) {}
        fn on_chat_meta_changed(&self) {}
        fn on_upload_progress(&self, _hash: String, _device: String, _sent: u64, _total: u64) {}
        fn on_upload_ended(&self, _hash: String, _device: String, _completed: bool) {}
        fn on_relay_changed(&self) {}
        fn on_relay_busy(&self, _busy: bool) {}
    }

    #[derive(Default)]
    struct MemoryStore(Mutex<Option<Vec<u8>>>);

    impl RelayStore for MemoryStore {
        fn load(&self) -> Option<Vec<u8>> {
            self.0.lock().unwrap().clone()
        }
        fn save(&self, secrets: Option<Vec<u8>>) -> bool {
            *self.0.lock().unwrap() = secrets;
            true
        }
    }

    #[test]
    fn detached_fd_validation_rejects_negative_and_stdio_descriptors() {
        for bad in [-100, -1, 0, 1, 2] {
            assert!(
                matches!(validate_detached_fd(bad), Err(CoreSinkError::Io(_))),
                "expected fd {bad} to be rejected"
            );
        }
        assert_eq!(validate_detached_fd(3), Ok(3));
        assert_eq!(validate_detached_fd(42), Ok(42));
    }

    #[test]
    fn hex_and_uuid_parsing_validation() {
        let dev_hex = "0123456789abcdef0123456789abcdef";
        let dev = parse_device_id_hex(dev_hex).expect("valid device id");
        assert_eq!(device_id_to_hex(&dev), dev_hex);
        assert!(matches!(
            parse_device_id_hex("0123"),
            Err(FfiError::InvalidInput(_))
        ));
        assert!(matches!(
            parse_device_id_hex("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
            Err(FfiError::InvalidInput(_))
        ));

        let hash_hex = "ab".repeat(32);
        let hash = parse_blake3_hex(&hash_hex).expect("valid blake3");
        assert_eq!(hash, [0xAB; 32]);
        assert!(matches!(
            parse_blake3_hex("ab"),
            Err(FfiError::InvalidInput(_))
        ));
        assert!(matches!(
            parse_blake3_hex(&"gg".repeat(32)),
            Err(FfiError::InvalidInput(_))
        ));

        let msg_id = [0x01, 0x90, 0, 0, 0, 1, 0x70, 0, 0x80, 0, 1, 2, 3, 4, 5, 6];
        let uuid_str = msg_id_to_uuid_string(&msg_id);
        assert_eq!(parse_msg_id_uuid(&uuid_str).unwrap(), msg_id);
        assert!(matches!(
            parse_msg_id_uuid("not-a-uuid"),
            Err(FfiError::InvalidInput(_))
        ));
    }

    #[test]
    fn dto_conversions_cover_text_attachment_peer_and_pairing() {
        let local_id: DeviceId = [0x11; 16];
        let remote_id: DeviceId = [0x22; 16];
        let msg_id = [0x01, 0x8f, 0, 0, 0, 1, 0x70, 0, 0x80, 0, 0, 0, 0, 0, 0, 1];
        let hash = [0xCD; 32];

        let text_rec = MessageRecord {
            msg_id,
            origin_device: local_id,
            origin_seq: 1,
            created_at_ms: 1_700_000_000_000,
            body: MessageBody::Text {
                content: "Hola LAN".into(),
            },
        };
        let text_dto = message_to_dto(&text_rec, None, &local_id);
        assert_eq!(text_dto.kind, MessageKindDto::Text);
        assert!(text_dto.is_local);
        assert_eq!(text_dto.text.as_deref(), Some("Hola LAN"));
        assert!(text_dto.blob_state.is_none());

        let att_rec = MessageRecord {
            msg_id,
            origin_device: remote_id,
            origin_seq: 2,
            created_at_ms: 1_700_000_001_000,
            body: MessageBody::Attachment(AttachmentMeta {
                original_name: "foto.jpg".into(),
                sanitized_name: "foto.jpg".into(),
                size_bytes: 2048,
                mime_type: "image/jpeg".into(),
                blake3: hash,
                caption: Some("playa".into()),
            }),
        };

        // Missing local blob entry maps to Pending.
        let pending_dto = message_to_dto(&att_rec, None, &local_id);
        assert_eq!(pending_dto.kind, MessageKindDto::Attachment);
        assert!(!pending_dto.is_local);
        assert_eq!(pending_dto.blob_state, Some(BlobStateDto::Pending));
        assert_eq!(pending_dto.blake3_hex, Some(hex::encode(hash)));
        assert_eq!(pending_dto.text.as_deref(), Some("playa"));

        // Partial blob maps to Partial with total_bytes from AttachmentMeta.
        let partial_entry = LocalBlobEntry {
            blake3: hash,
            size_bytes: 2048,
            local_locator: String::new(),
            state: BlobState::Partial {
                staging_file: "cd.part".into(),
                received_bytes: 1024,
            },
            updated_at_ms: 1_700_000_002_000,
        };
        let partial_dto = message_to_dto(&att_rec, Some(&partial_entry), &local_id);
        assert_eq!(
            partial_dto.blob_state,
            Some(BlobStateDto::Partial {
                received_bytes: 1024,
                total_bytes: 2048
            })
        );
        assert!(partial_dto.local_locator.is_none());

        // Peer, PairingPayload, and DiscoveredPairingHost DTOs.
        let peer_dto = peer_info_to_dto(PeerInfo {
            device_id: remote_id,
            display_name: "Tablet".into(),
            device_name: "Pixel".into(),
            cert_sha256: [0x55; 32],
            online: true,
            last_addr: Some("192.168.1.20:41720".into()),
            paired_at_ms: 10,
        });
        assert_eq!(peer_dto.device_id_hex, "22".repeat(16));
        assert_eq!(peer_dto.cert_fp_hex, "55".repeat(32));
        assert!(peer_dto.online);

        let host_dto = discovered_host_to_dto(DiscoveredPairingHost {
            device_id: remote_id,
            display_name: "PC".into(),
            pair_addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 10), 55123)),
        });
        assert_eq!(host_dto.addr, "192.168.1.10:55123");

        let payload_dto = pairing_payload_to_dto(PairingPayload {
            session_id: "sess1".into(),
            qr_uri: "localchat-pair://v1?fp=00&tok=aa&addr=192.168.1.10:55123".into(),
            addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 10), 55123)),
            manual_code: "ABCDEFGH".into(),
            expires_at_ms: 99999,
        });
        assert_eq!(payload_dto.manual_code, "ABCDEFGH");
        assert_eq!(payload_dto.addr, "192.168.1.10:55123");
    }

    #[test]
    fn ffi_error_mapping_preserves_categories() {
        assert!(matches!(
            FfiError::from(SyncError::InvalidInput("bad".into())),
            FfiError::InvalidInput(_)
        ));
        assert!(matches!(
            FfiError::from(SyncError::LimitExceeded("too big".into())),
            FfiError::LimitExceeded(_)
        ));
        assert!(matches!(
            FfiError::from(SyncError::Pairing("timeout".into())),
            FfiError::Pairing(_)
        ));
        assert!(matches!(
            FfiError::from(SyncError::NotRunning),
            FfiError::Network(_)
        ));
        assert!(matches!(
            FfiError::from(SyncError::Storage(StorageError::TrustedPeersFull)),
            FfiError::LimitExceeded(_)
        ));
        assert!(matches!(
            FfiError::from(SyncError::Storage(StorageError::SchemaMismatch {
                found: 2,
                expected: 1
            })),
            FfiError::Storage(_)
        ));
    }

    #[test]
    fn chunk_fallback_reader_enforces_64kib_cap_and_guards_oversized_response() {
        let sink = Arc::new(MemoryPlatformSink::new());
        let data: Vec<u8> = (0..(CHUNK_SIZE_BYTES * 2 + 123))
            .map(|i| (i % 251) as u8)
            .collect();
        sink.insert("content://doc/big", data.clone());

        let adapter = FfiBlobSinkAdapter::new(sink.clone());
        let mut reader = adapter
            .open_blob_reader("content://doc/big")
            .expect("open chunk reader");
        assert_eq!(reader.len(), data.len() as u64);

        // Request a 128 KiB buffer; reader must cap each read_chunk call to <= 64 KiB.
        let mut out = Vec::new();
        let mut big_buf = vec![0u8; CHUNK_SIZE_BYTES * 2];
        let mut offset = 0u64;
        while offset < reader.len() {
            let n = reader.read_at(offset, &mut big_buf).expect("read_at");
            assert!(n > 0 && n <= CHUNK_SIZE_BYTES);
            out.extend_from_slice(&big_buf[..n]);
            offset += n as u64;
        }
        assert_eq!(out, data);
        assert_eq!(reader.read_at(offset, &mut big_buf).unwrap(), 0);
        assert_eq!(sink.read_chunk_calls.load(Ordering::SeqCst), 3);

        // Misbehaving callback returning more bytes than requested must return InvalidData.
        let bad_sink = Arc::new(MemoryPlatformSink {
            blobs: Mutex::new(HashMap::from([("content://bad".into(), vec![1u8; 64])])),
            read_chunk_calls: AtomicUsize::new(0),
            oversized_chunk_mode: true,
        });
        let bad_adapter = FfiBlobSinkAdapter::new(bad_sink);
        let mut bad_reader = bad_adapter.open_blob_reader("content://bad").unwrap();
        let mut small = [0u8; 16];
        let err = bad_reader.read_at(0, &mut small).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn node_config_validation_and_local_node_roundtrip() {
        let bad_cfg = NodeConfig {
            data_dir: "".into(),
            staging_dir: "s".into(),
            display_name: "Pixel".into(),
            sync_port: None,
            advertise_ip: None,
        };
        assert!(matches!(
            validate_node_config(&bad_cfg),
            Err(FfiError::InvalidInput(_))
        ));

        let bad_ip_cfg = NodeConfig {
            data_dir: "d".into(),
            staging_dir: "s".into(),
            display_name: "Pixel".into(),
            sync_port: None,
            advertise_ip: Some("not-an-ip".into()),
        };
        assert!(matches!(
            validate_node_config(&bad_ip_cfg),
            Err(FfiError::InvalidInput(_))
        ));

        // Full LocalChatNode smoke test (loopback, mDNS disabled for isolated unit test).
        let dir = TempDir::new().unwrap();
        let sink = Arc::new(MemoryPlatformSink::new());
        let payload = b"contenido de prueba para core-ffi".to_vec();
        let expected_hash = blake3::hash(&payload);
        sink.insert("content://doc/sample", payload);

        let listener = Arc::new(RecordingListener::default());
        let mut engine_cfg = EngineConfig::new(
            dir.path().join("data"),
            dir.path().join("staging"),
            "Celular Test",
        );
        engine_cfg.bind_ip = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        engine_cfg.sync_port = Some(0);
        engine_cfg.enable_mdns = false;

        let node = LocalChatNode::from_engine_config(engine_cfg, sink, listener.clone(), Arc::new(MemoryStore::default()))
            .expect("create node");
        node.set_relay(true);
        assert!(!node.relay_view().linked);
        assert!(matches!(node.link_relay("https://otra.cosa".into()), Err(FfiError::InvalidInput(_))));
        node.start().expect("start node");
        assert_ne!(node.local_info().sync_port, 0);

        let msg1 = node.send_text("Hola desde FFI".into()).expect("send_text");
        assert_eq!(msg1.kind, MessageKindDto::Text);
        assert!(msg1.is_local);

        let msg2 = node
            .send_attachment(
                "content://doc/sample".into(),
                "nota.txt".into(),
                Some("text/plain".into()),
                Some("adjunto".into()),
            )
            .expect("send_attachment");
        assert_eq!(msg2.kind, MessageKindDto::Attachment);
        assert_eq!(
            msg2.blake3_hex.as_deref(),
            Some(expected_hash.to_hex().as_str())
        );
        assert_eq!(msg2.blob_state, Some(BlobStateDto::Available));

        let listed = node.list_messages(None, 50).expect("list_messages");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].msg_id, msg1.msg_id);
        assert_eq!(listed[1].msg_id, msg2.msg_id);

        // Validation error on bad before_msg_id and bad hex.
        assert!(matches!(
            node.list_messages(Some("bad-uuid".into()), 10),
            Err(FfiError::InvalidInput(_))
        ));
        assert!(matches!(
            node.revoke_peer("short".into()),
            Err(FfiError::InvalidInput(_))
        ));
        assert!(matches!(
            node.retry_blob_download("short".into()),
            Err(FfiError::InvalidInput(_))
        ));

        // Deleting here reports what happened; an order for others is listed until they answer.
        let here = DeletionScopeDto::Devices { ids: vec![node.local_info().device_id_hex] };
        let done = node
            .delete_message(msg2.msg_id.clone(), here, true, Some("content://doc/sample".into()))
            .expect("delete_message")
            .expect("deleted here");
        assert_eq!((done.label.as_str(), done.notable), ("borrado", false));
        assert_eq!(node.list_messages(None, 50).unwrap().len(), 1);
        assert!(node.chat_meta().unwrap().deletions.is_empty());
        let other = DeletionScopeDto::Devices { ids: vec!["22".repeat(16)] };
        let here = node.delete_message(msg1.msg_id.clone(), other, false, None).unwrap();
        assert!(here.is_none(), "this device keeps it");
        let listed = node.chat_meta().unwrap().deletions.remove(0);
        assert_eq!((listed.msg_id == msg1.msg_id, listed.includes_here), (true, false));
        node.dismiss_deletion(listed.order_id).unwrap();
        node.send_text("otro".into()).unwrap();

        // Several at once arrive as a single notice.
        let ids: Vec<String> =
            (0..3).map(|n| node.send_text(format!("lote {n}")).unwrap().msg_id).collect();
        let here = DeletionScopeDto::Devices { ids: vec![node.local_info().device_id_hex] };
        let done = node.delete_messages(ids.clone(), here.clone(), true).unwrap();
        assert_eq!((done.count, done.here.len()), (3, 3));
        assert_eq!(node.delete_messages(ids.clone(), here, true).unwrap().count, 0);
        node.dismiss_answered_deletions().unwrap();
        let told = || listener.removed.lock().unwrap().contains(&ids);
        for _ in 0..100 {
            if told() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(told());

        // Stop keeps redb open so list_messages still works, and start() is repeatable.
        node.stop();
        assert_eq!(node.local_info().sync_port, 0);
        assert_eq!(node.list_messages(None, 50).unwrap().len(), 2);
        node.start().expect("restart node");
        assert_ne!(node.local_info().sync_port, 0);
        node.stop();
    }
}
