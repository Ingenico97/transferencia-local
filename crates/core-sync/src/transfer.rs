use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use core_storage::{
    available_space, check_free_space_with_reserve, compute_file_tail_blake3, hash_file, now_unix_ms, part_file_name,
    same_volume, received_mime_type, sanitize_filename, write_chunk_at, AttachmentMeta, BlobState, DeletionOutcome,
    DeviceId, LocalBlobEntry, Storage, CHUNK_SIZE_BYTES, DISK_RESERVE_BYTES, MAX_CONCURRENT_BLOB_STREAMS, MAX_FILE_SIZE_BYTES,
    MAX_RESUME_RESETS,
};
use quinn::{Connection, RecvStream, SendStream};
use tokio::io::AsyncReadExt;
use tokio::sync::{broadcast, watch, Mutex, Semaphore};
use tracing::{debug, warn};

use crate::error::SyncError;
use crate::identity::fingerprint_eq;
use crate::protocol::{
    read_frame, reset_bidi_stream, write_frame, BlobRequest, BlobResponse, FrameError,
    ERR_INVALID_FRAME, ERR_LIMIT_EXCEEDED,
};
use crate::sync_engine::{BlobReader, BlobSink, EngineEvent};

const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(100);
const PROGRESS_MIN_BYTES: u64 = 1_048_576; // 1 MiB
const PARTIAL_DB_PERSIST_BYTES: u64 = 1_048_576; // persist .part progress every 1 MiB & on abort

/// Time to verify and save even the largest file.
const ANNOUNCEMENT_WAIT: Duration = Duration::from_secs(300);

const DISK_RECHECK_BYTES: u64 = 16_777_216; // re-check free space every 16 MiB

/// Limits applied to every blob stream. Defaults are used in production; tests shorten them.
#[derive(Debug, Clone)]
pub struct TransferConfig {
    /// Free space that downloads must always leave untouched.
    pub disk_reserve_bytes: u64,
    /// Longest wait for the peer to answer a blob request.
    pub response_timeout: Duration,
    /// Longest pause tolerated in the middle of a transfer, in either direction.
    pub stall_timeout: Duration,
    /// How long an upload waits for a free slot before answering `Busy`.
    pub upload_slot_wait: Duration,
}

impl Default for TransferConfig {
    fn default() -> Self {
        Self {
            disk_reserve_bytes: DISK_RESERVE_BYTES,
            response_timeout: Duration::from_secs(30),
            stall_timeout: Duration::from_secs(45),
            upload_slot_wait: Duration::from_secs(10),
        }
    }
}

/// What a peer last told us about a blob it could not serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PeerMark {
    /// It does not have the blob.
    Unavailable,
    /// It is still receiving the blob itself.
    NotYet,
    /// Its file no longer matches the announced hash.
    Changed,
}

/// Outcome of attempting to download a blob from a single peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadOutcome {
    /// Already present locally and verified via [`BlobSink::blob_exists_with_size`].
    AlreadyAvailable,
    /// Another task currently owns the per-`blake3` lease.
    AlreadyInProgress,
    /// Peer reported `Unavailable` (recorded in per-peer negative cache).
    PeerUnavailable,
    /// Peer knows the attachment but is still receiving it.
    PeerNotReady,
    /// Peer has every upload slot taken.
    PeerBusy,
    /// The peer's copy no longer matches the announced hash.
    SourceChanged,
    /// Blob verified with full-file `BLAKE3` and published via [`BlobSink::publish_verified_blob`].
    Published(String),
}

struct ActiveTransferGuard {
    counter: Arc<AtomicU32>,
    events_tx: broadcast::Sender<EngineEvent>,
}

impl ActiveTransferGuard {
    fn acquire(counter: Arc<AtomicU32>, events_tx: broadcast::Sender<EngineEvent>) -> Self {
        let count = counter.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = events_tx.send(EngineEvent::ActiveTransferCountChanged { count });
        Self { counter, events_tx }
    }
}

impl Drop for ActiveTransferGuard {
    fn drop(&mut self) {
        let prev = self.counter.fetch_sub(1, Ordering::SeqCst);
        let count = prev.saturating_sub(1);
        let _ = self
            .events_tx
            .send(EngineEvent::ActiveTransferCountChanged { count });
    }
}

type BlobLockMap = Arc<Mutex<HashMap<[u8; 32], Arc<Mutex<()>>>>>;
type PeerMarks = Arc<RwLock<HashMap<([u8; 32], DeviceId), PeerMark>>>;

/// Manages bounded-memory streaming blob uploads & downloads, per-`blake3` staging locks,
/// stream concurrency (`MAX_CONCURRENT_BLOB_STREAMS = 2` in each direction), O(1) `.part` resume,
/// and the in-memory per-peer negative cache.
///
/// Uploads and downloads have separate slots: with a shared pool, two devices sending to each
/// other could each hold every slot while waiting for the other one forever.
pub struct TransferManager {
    storage: Arc<Storage>,
    blob_sink: Arc<dyn BlobSink>,
    staging_dir: PathBuf,
    events_tx: broadcast::Sender<EngineEvent>,
    config: TransferConfig,
    upload_slots: Arc<Semaphore>,
    download_slots: Arc<Semaphore>,
    active_transfers: Arc<AtomicU32>,
    blob_locks: BlobLockMap,
    peer_marks: PeerMarks,
    /// Attachments the user cancelled here: neither served nor downloaded until retried.
    cancelled: Arc<RwLock<HashSet<[u8; 32]>>>,
}

/// Tells the UI that an upload ended, however it ends.
struct UploadGuard {
    blake3: [u8; 32],
    device_id: DeviceId,
    completed: bool,
    events_tx: broadcast::Sender<EngineEvent>,
}

impl Drop for UploadGuard {
    fn drop(&mut self) {
        let _ = self.events_tx.send(EngineEvent::UploadEnded {
            blake3: self.blake3,
            device_id: self.device_id,
            completed: self.completed,
        });
    }
}

impl TransferManager {
    pub fn new(
        storage: Arc<Storage>,
        blob_sink: Arc<dyn BlobSink>,
        staging_dir: PathBuf,
        events_tx: broadcast::Sender<EngineEvent>,
    ) -> Self {
        Self::with_config(
            storage,
            blob_sink,
            staging_dir,
            events_tx,
            TransferConfig::default(),
        )
    }

    pub fn with_config(
        storage: Arc<Storage>,
        blob_sink: Arc<dyn BlobSink>,
        staging_dir: PathBuf,
        events_tx: broadcast::Sender<EngineEvent>,
        config: TransferConfig,
    ) -> Self {
        let cancelled = storage.chat_meta().map(|m| m.cancelled).unwrap_or_default();
        Self {
            cancelled: Arc::new(RwLock::new(cancelled.into_iter().collect())),
            storage,
            blob_sink,
            staging_dir,
            events_tx,
            config,
            upload_slots: Arc::new(Semaphore::new(MAX_CONCURRENT_BLOB_STREAMS)),
            download_slots: Arc::new(Semaphore::new(MAX_CONCURRENT_BLOB_STREAMS)),
            active_transfers: Arc::new(AtomicU32::new(0)),
            blob_locks: Arc::new(Mutex::new(HashMap::new())),
            peer_marks: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn active_transfer_count(&self) -> u32 {
        self.active_transfers.load(Ordering::SeqCst)
    }

    pub fn is_cancelled(&self, blake3: &[u8; 32]) -> bool {
        self.cancelled.read().is_ok_and(|g| g.contains(blake3))
    }

    /// Stop (or allow again) every transfer of `blake3`. Running ones notice within one chunk.
    /// Returns `true` if it changed.
    pub fn set_cancelled(&self, blake3: [u8; 32], cancelled: bool) -> Result<bool, SyncError> {
        let changed = self.storage.set_blob_cancelled(blake3, cancelled)?;
        if let Ok(mut guard) = self.cancelled.write() {
            if cancelled {
                guard.insert(blake3);
            } else {
                guard.remove(&blake3);
            }
        }
        Ok(changed)
    }

    /// [`Self::set_cancelled`] for every file of a deletion.
    pub fn cancel_all(&self, hashes: &[[u8; 32]]) -> Result<(), SyncError> {
        self.storage.cancel_blobs(hashes)?;
        if let Ok(mut guard) = self.cancelled.write() {
            guard.extend(hashes);
        }
        Ok(())
    }

    /// Returns `true` if asking `peer_id` for `blake3` again in this session is pointless.
    pub fn is_peer_unavailable(&self, blake3: &[u8; 32], peer_id: &DeviceId) -> bool {
        matches!(
            self.peer_mark(blake3, peer_id),
            Some(PeerMark::Unavailable | PeerMark::Changed)
        )
    }

    fn peer_mark(&self, blake3: &[u8; 32], peer_id: &DeviceId) -> Option<PeerMark> {
        self.peer_marks
            .read()
            .ok()
            .and_then(|g| g.get(&(*blake3, *peer_id)).copied())
    }

    fn set_peer_mark(&self, blake3: [u8; 32], peer_id: DeviceId, mark: PeerMark) {
        if let Ok(mut guard) = self.peer_marks.write() {
            guard.insert((blake3, peer_id), mark);
        }
    }

    /// Record that `peer_id` does not have `blake3`.
    pub fn mark_peer_unavailable(&self, blake3: [u8; 32], peer_id: DeviceId) {
        self.set_peer_mark(blake3, peer_id, PeerMark::Unavailable);
    }

    /// Clear all per-peer marks for `blake3` (invoked by `retry_blob_download`).
    pub fn clear_negative_cache_for(&self, blake3: &[u8; 32]) {
        if let Ok(mut guard) = self.peer_marks.write() {
            guard.retain(|(hash, _), _| hash != blake3);
        }
    }

    /// Clear all marks for a revoked peer.
    pub fn clear_negative_cache_for_peer(&self, peer_id: &DeviceId) {
        if let Ok(mut guard) = self.peer_marks.write() {
            guard.retain(|(_, id), _| id != peer_id);
        }
    }

    /// Forget "does not have it" answers when a peer reconnects: it may have received the blob in
    /// the meantime. A changed source file stays marked until the user retries or it is re-sent.
    pub fn clear_transient_marks_for_peer(&self, peer_id: &DeviceId) {
        if let Ok(mut guard) = self.peer_marks.write() {
            guard.retain(|(_, id), mark| id != peer_id || *mark == PeerMark::Changed);
        }
    }

    /// `peer_id` announced that it now holds `blake3`.
    pub fn clear_mark(&self, blake3: &[u8; 32], peer_id: &DeviceId) {
        if let Ok(mut guard) = self.peer_marks.write() {
            guard.remove(&(*blake3, *peer_id));
        }
    }

    /// Settle the visible state of a blob nobody can serve right now:
    /// - [`BlobState::SourceChanged`] as soon as a peer served different bytes, or
    /// - [`BlobState::UnavailableAtSource`] once EVERY trusted peer said it does not have it.
    async fn settle_unavailable(
        &self,
        blake3: [u8; 32],
        size_bytes: u64,
        only_if_changed: bool,
    ) -> Result<bool, SyncError> {
        let storage = Arc::clone(&self.storage);
        let peer_marks = Arc::clone(&self.peer_marks);

        let new_state = tokio::task::spawn_blocking(move || -> Result<Option<BlobState>, SyncError> {
            let existing = storage.get_blob(&blake3)?.map(|e| e.state);
            // Never downgrade an already available blob.
            if existing == Some(BlobState::Available) {
                return Ok(None);
            }

            let trusted = storage.trusted_peers()?;
            let marks: Vec<Option<PeerMark>> = {
                let guard = peer_marks
                    .read()
                    .map_err(|_| SyncError::Network("peer marks poisoned".into()))?;
                trusted
                    .iter()
                    .map(|p| guard.get(&(blake3, p.device_id)).copied())
                    .collect()
            };

            let state = if marks.contains(&Some(PeerMark::Changed)) {
                BlobState::SourceChanged
            } else if !only_if_changed
                && !marks.is_empty()
                && marks.iter().all(|m| *m == Some(PeerMark::Unavailable))
            {
                BlobState::UnavailableAtSource
            } else {
                return Ok(None);
            };
            if existing.as_ref() == Some(&state) {
                return Ok(None);
            }

            storage.upsert_blob(&LocalBlobEntry {
                blake3,
                size_bytes,
                local_locator: String::new(),
                state: state.clone(),
                updated_at_ms: now_unix_ms(),
            })?;
            Ok(Some(state))
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        let Some(state) = new_state else {
            return Ok(false);
        };
        let _ = self.events_tx.send(EngineEvent::BlobStateChanged {
            blake3,
            state,
            local_locator: None,
        });
        Ok(true)
    }

    /// If EVERY currently trusted peer reported it cannot serve `blake3`, transition the local
    /// blob entry accordingly and emit an event.
    pub async fn evaluate_unavailable_at_source(
        &self,
        blake3: [u8; 32],
        size_bytes: u64,
    ) -> Result<bool, SyncError> {
        self.settle_unavailable(blake3, size_bytes, false).await
    }

    /// Show the attachment as changed at its source if any peer served different bytes.
    pub async fn settle_source_changed(
        &self,
        blake3: [u8; 32],
        size_bytes: u64,
    ) -> Result<bool, SyncError> {
        self.settle_unavailable(blake3, size_bytes, true).await
    }

    /// `true` if this device still expects to receive `blake3` from someone other than
    /// `requester`. Ignoring the requester (and peers that are waiting too) prevents devices from
    /// waiting for each other forever once the source is gone.
    fn is_expecting(
        storage: &Storage,
        peer_marks: &PeerMarks,
        blake3: &[u8; 32],
        requester: &DeviceId,
    ) -> bool {
        let Ok(trusted) = storage.trusted_peers() else {
            return false;
        };
        let Ok(marks) = peer_marks.read() else {
            return false;
        };
        trusted
            .iter()
            .any(|p| p.device_id != *requester && !marks.contains_key(&(*blake3, p.device_id)))
    }

    /// Verify that `remaining` more bytes in staging plus the final `total` byte copy in the
    /// destination folder leave the reserve untouched.
    fn check_space_blocking(
        staging_dir: &Path,
        sink: &dyn BlobSink,
        remaining: u64,
        total: u64,
        reserve: u64,
    ) -> Result<(), SyncError> {
        match sink.destination_dir() {
            Some(dest) if !same_volume(staging_dir, &dest) => {
                check_free_space_with_reserve(staging_dir, remaining, reserve)?;
                // A destination we cannot inspect (e.g. unplugged drive) fails on publish instead.
                if available_space(&dest).is_ok() {
                    check_free_space_with_reserve(&dest, total, reserve)?;
                }
            }
            _ => {
                check_free_space_with_reserve(
                    staging_dir,
                    remaining.saturating_add(total),
                    reserve,
                )?;
            }
        }
        Ok(())
    }

    pub(crate) async fn acquire_blob_lock(&self, blake3: [u8; 32]) -> Arc<Mutex<()>> {
        let mut map = self.blob_locks.lock().await;
        // Opportunistically prune idle per-blob mutexes no longer held by any transfer task.
        map.retain(|k, v| *k == blake3 || Arc::strong_count(v) > 1);
        Arc::clone(map.entry(blake3).or_insert_with(|| Arc::new(Mutex::new(()))))
    }

    /// Serve an incoming blob request stream.
    ///
    /// Never serves partial content. `peer_is_v2` tells whether the peer understands the more
    /// precise `NotYet` / `Busy` / `Changed` answers; v0.1.0 peers get `Unavailable` instead.
    pub async fn handle_incoming_blob_stream(
        self: Arc<Self>,
        conn: Connection,
        mut send: SendStream,
        mut recv: RecvStream,
        requester: DeviceId,
        peer_is_v2: bool,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let request = tokio::time::timeout(
            self.config.response_timeout,
            read_frame::<_, BlobRequest>(&mut recv),
        )
        .await
        .unwrap_or_else(|_| Err(FrameError::Transport("request timed out".into())));
        let req = match request {
            Ok(r) => r,
            Err(FrameError::CleanEof) => return,
            Err(FrameError::Protocol { code, message }) => {
                debug!("invalid BlobRequest frame (code {code}): {message}");
                reset_bidi_stream(&mut send, &mut recv, code);
                return;
            }
            Err(FrameError::Transport(msg)) => {
                debug!("BlobRequest transport error: {msg}");
                return;
            }
        };

        if req.offset > MAX_FILE_SIZE_BYTES {
            let _ = write_frame(&mut send, &BlobResponse::SizeExceeded).await;
            let _ = send.finish();
            return;
        }
        if req.offset > 0 && req.tail_blake3.is_none() {
            let _ = write_frame(&mut send, &BlobResponse::InvalidOffset).await;
            let _ = send.finish();
            return;
        }

        if self.is_cancelled(&req.blake3) {
            let _ = write_frame(&mut send, &BlobResponse::Unavailable).await;
            let _ = send.finish();
            return;
        }

        // Lookup blob metadata and open reader + validate offset and O(1) trailing 64 KiB hash.
        let storage = Arc::clone(&self.storage);
        let blob_sink = Arc::clone(&self.blob_sink);
        let peer_marks = Arc::clone(&self.peer_marks);
        let req_clone = req.clone();

        enum PrepResult {
            Ready {
                reader: Box<dyn BlobReader>,
                total_size: u64,
                start_offset: u64,
            },
            Respond(BlobResponse),
        }

        let prep = tokio::task::spawn_blocking(move || -> PrepResult {
            let not_yet_or_unavailable = || {
                let expecting = peer_is_v2
                    && Self::is_expecting(&storage, &peer_marks, &req_clone.blake3, &requester);
                PrepResult::Respond(if expecting {
                    BlobResponse::NotYet
                } else {
                    BlobResponse::Unavailable
                })
            };
            let entry = match storage.get_blob(&req_clone.blake3) {
                Ok(Some(e)) => e,
                Ok(None)
                    if matches!(
                        storage.find_attachment_by_blake3(&req_clone.blake3),
                        Ok(Some(_))
                    ) =>
                {
                    return not_yet_or_unavailable();
                }
                _ => return PrepResult::Respond(BlobResponse::Unavailable),
            };

            if matches!(entry.state, BlobState::Partial { .. }) {
                return not_yet_or_unavailable();
            }
            if entry.state != BlobState::Available || entry.local_locator.is_empty() {
                return PrepResult::Respond(BlobResponse::Unavailable);
            }
            if entry.size_bytes > MAX_FILE_SIZE_BYTES {
                return PrepResult::Respond(BlobResponse::SizeExceeded);
            }

            let mut reader = match blob_sink.open_blob_reader(&entry.local_locator) {
                Ok(r) => r,
                Err(_) => return PrepResult::Respond(BlobResponse::Unavailable),
            };

            let total_size = reader.len();
            if total_size > MAX_FILE_SIZE_BYTES {
                return PrepResult::Respond(BlobResponse::SizeExceeded);
            }
            if total_size != entry.size_bytes {
                // Backing file changed on disk; refuse to serve mismatched content.
                return PrepResult::Respond(if peer_is_v2 {
                    BlobResponse::Changed
                } else {
                    BlobResponse::Unavailable
                });
            }
            if req_clone.offset > total_size {
                return PrepResult::Respond(BlobResponse::InvalidOffset);
            }

            if req_clone.offset > 0 {
                let expected_tail = req_clone.tail_blake3.unwrap();
                match compute_reader_tail_blake3(&mut *reader, req_clone.offset) {
                    Ok(actual_tail) => {
                        if !fingerprint_eq(&actual_tail, &expected_tail) {
                            return PrepResult::Respond(BlobResponse::PrefixMismatch);
                        }
                    }
                    Err(_) => return PrepResult::Respond(BlobResponse::Unavailable),
                }
            }

            PrepResult::Ready {
                reader,
                total_size,
                start_offset: req_clone.offset,
            }
        })
        .await;

        let (mut reader, total_size, start_offset) = match prep {
            Ok(PrepResult::Ready {
                reader,
                total_size,
                start_offset,
            }) => (reader, total_size, start_offset),
            Ok(PrepResult::Respond(resp)) => {
                let _ = write_frame(&mut send, &resp).await;
                let _ = send.finish();
                return;
            }
            Err(_) => {
                let _ = write_frame(&mut send, &BlobResponse::Unavailable).await;
                let _ = send.finish();
                return;
            }
        };

        // Wait briefly for an upload slot; the peer releases its own slot and asks again if busy.
        let _permit = tokio::select! {
            _ = shutdown_rx.changed() => {
                let _ = send.reset(quinn::VarInt::from_u32(0));
                return;
            }
            _ = tokio::time::sleep(self.config.upload_slot_wait), if peer_is_v2 => {
                let _ = write_frame(&mut send, &BlobResponse::Busy).await;
                let _ = send.finish();
                return;
            }
            res = self.upload_slots.clone().acquire_owned() => {
                match res {
                    Ok(p) => p,
                    Err(_) => return,
                }
            }
        };

        let _active_guard =
            ActiveTransferGuard::acquire(Arc::clone(&self.active_transfers), self.events_tx.clone());

        if write_frame(
            &mut send,
            &BlobResponse::Ok {
                total_size,
                start_offset,
            },
        )
        .await
        .is_err()
        {
            return;
        }

        let mut upload = UploadGuard {
            blake3: req.blake3,
            device_id: requester,
            completed: false,
            events_tx: self.events_tx.clone(),
        };
        let mut offset = start_offset;
        let mut buf = vec![0u8; CHUNK_SIZE_BYTES];
        let mut last_progress: Option<(Instant, u64)> = None;

        while offset < total_size {
            if *shutdown_rx.borrow() || self.is_cancelled(&req.blake3) {
                let _ = send.reset(quinn::VarInt::from_u32(0));
                return;
            }
            if last_progress.is_none_or(|(at, bytes)| {
                at.elapsed() >= PROGRESS_MIN_INTERVAL && offset > bytes
            }) {
                last_progress = Some((Instant::now(), offset));
                let _ = self.events_tx.send(EngineEvent::UploadProgress {
                    blake3: req.blake3,
                    device_id: requester,
                    sent_bytes: offset,
                    total_bytes: total_size,
                });
            }

            let to_read = ((total_size - offset) as usize).min(CHUNK_SIZE_BYTES);
            let read_res = tokio::task::spawn_blocking(move || {
                let res = reader.read_at(offset, &mut buf[..to_read]);
                (reader, buf, res)
            })
            .await;

            let (returned_reader, returned_buf, io_res) = match read_res {
                Ok(v) => v,
                Err(_) => {
                    let _ = send.reset(quinn::VarInt::from_u32(ERR_INVALID_FRAME));
                    return;
                }
            };
            reader = returned_reader;
            buf = returned_buf;

            match io_res {
                Ok(0) => {
                    warn!("blob reader returned unexpected EOF at offset {offset}/{total_size}");
                    let _ = send.reset(quinn::VarInt::from_u32(ERR_INVALID_FRAME));
                    return;
                }
                Ok(n) => {
                    let write_fut =
                        tokio::time::timeout(self.config.stall_timeout, send.write_all(&buf[..n]));
                    tokio::select! {
                        _ = shutdown_rx.changed() => {
                            let _ = send.reset(quinn::VarInt::from_u32(0));
                            return;
                        }
                        res = write_fut => {
                            match res {
                                Ok(Ok(())) => {}
                                Ok(Err(_)) => return,
                                Err(_) => {
                                    debug!("peer stopped reading a blob; releasing the slot");
                                    let _ = send.reset(quinn::VarInt::from_u32(0));
                                    return;
                                }
                            }
                        }
                    }
                    offset += n as u64;
                }
                Err(e) => {
                    warn!("blob reader I/O error at offset {offset}: {e}");
                    let _ = send.reset(quinn::VarInt::from_u32(ERR_INVALID_FRAME));
                    return;
                }
            }
        }

        let _ = send.finish();
        // `Ok(None)`: the peer acknowledged every byte.
        let acknowledged = tokio::select! {
            _ = shutdown_rx.changed() => false,
            res = tokio::time::timeout(self.config.stall_timeout, send.stopped()) => {
                matches!(res, Ok(Ok(None)))
            }
        };
        upload.completed = acknowledged;
        if !acknowledged {
            return;
        }
        if !peer_is_v2 {
            self.record_receipt(req.blake3, requester).await;
            return;
        }
        // It has the bytes, but may still fail to verify or save them: it announces the file once
        // it is safe. If the connection ends before that, having every byte is the best answer.
        let manager = Arc::clone(&self);
        tokio::spawn(async move {
            tokio::select! {
                _ = conn.closed() => manager.record_receipt(req.blake3, requester).await,
                _ = tokio::time::sleep(ANNOUNCEMENT_WAIT) => {}
            }
        });
    }

    /// Remember that `peer_id` holds a complete copy of `blake3`.
    pub async fn record_receipt(&self, blake3: [u8; 32], peer_id: DeviceId) {
        let storage = Arc::clone(&self.storage);
        let new =
            tokio::task::spawn_blocking(move || storage.record_blob_receipt(blake3, peer_id)).await;
        if matches!(new, Ok(Ok(true))) {
            let _ = self.events_tx.send(EngineEvent::ChatMetaChanged);
        }
    }

    /// Download an attachment blob from a connected peer with O(1) `.part` resume,
    /// `PrefixMismatch` auto-reset (max 2 resets), mandatory full-file `BLAKE3` check,
    /// and local filename/MIME re-sanitization before [`BlobSink::publish_verified_blob`].
    pub async fn download_blob_from_peer(
        self: Arc<Self>,
        peer_id: DeviceId,
        conn: Connection,
        meta: AttachmentMeta,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> Result<DownloadOutcome, SyncError> {
        if meta.size_bytes > MAX_FILE_SIZE_BYTES {
            return Err(SyncError::LimitExceeded(format!(
                "attachment size {} exceeds {MAX_FILE_SIZE_BYTES}",
                meta.size_bytes
            )));
        }

        // Skip if this peer already reported Unavailable in this session.
        if self.is_peer_unavailable(&meta.blake3, &peer_id) {
            return Ok(DownloadOutcome::PeerUnavailable);
        }

        // Deduplication check before taking any network resources.
        {
            let storage = Arc::clone(&self.storage);
            let sink = Arc::clone(&self.blob_sink);
            let hash = meta.blake3;
            let expected_size = meta.size_bytes;
            let already = tokio::task::spawn_blocking(move || -> Result<bool, SyncError> {
                if let Some(entry) = storage.get_blob(&hash)? {
                    if entry.state == BlobState::Available
                        && !entry.local_locator.is_empty()
                        && sink.blob_exists_with_size(&entry.local_locator, expected_size)
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

            if already {
                return Ok(DownloadOutcome::AlreadyAvailable);
            }
        }

        // Per-blake3 exclusive lease so two peers never write the same `.part` concurrently.
        let blob_lock = self.acquire_blob_lock(meta.blake3).await;
        let Ok(_blob_guard) = blob_lock.try_lock_owned() else {
            return Ok(DownloadOutcome::AlreadyInProgress);
        };

        // Re-check deduplication under lock.
        {
            let storage = Arc::clone(&self.storage);
            let sink = Arc::clone(&self.blob_sink);
            let hash = meta.blake3;
            let expected_size = meta.size_bytes;
            let already = tokio::task::spawn_blocking(move || -> Result<bool, SyncError> {
                if let Some(entry) = storage.get_blob(&hash)? {
                    if entry.state == BlobState::Available
                        && !entry.local_locator.is_empty()
                        && sink.blob_exists_with_size(&entry.local_locator, expected_size)
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

            if already {
                return Ok(DownloadOutcome::AlreadyAvailable);
            }
        }

        // Acquire a download slot (max 2 concurrent downloads).
        let _permit = tokio::select! {
            _ = shutdown_rx.changed() => {
                return Err(SyncError::Network("download cancelled on shutdown".into()));
            }
            _ = conn.closed() => {
                return Err(SyncError::Network("connection closed while waiting for a slot".into()));
            }
            res = self.download_slots.clone().acquire_owned() => {
                res.map_err(|_| SyncError::Network("transfer semaphore closed".into()))?
            }
        };

        let _active_guard =
            ActiveTransferGuard::acquire(Arc::clone(&self.active_transfers), self.events_tx.clone());

        let staging_file_name = part_file_name(&meta.blake3);
        let part_path = self.staging_dir.join(&staging_file_name);

        let mut resets: u32 = 0;

        loop {
            if *shutdown_rx.borrow() {
                return Err(SyncError::Network("download cancelled on shutdown".into()));
            }

            // Inspect existing `.part` file, verify free space, and compute O(1) trailing 64 KiB hash.
            let staging_dir_clone = self.staging_dir.clone();
            let part_path_clone = part_path.clone();
            let expected_size = meta.size_bytes;
            let sink = Arc::clone(&self.blob_sink);
            let reserve = self.config.disk_reserve_bytes;

            let (offset, tail_blake3) = tokio::task::spawn_blocking(
                move || -> Result<(u64, Option<[u8; 32]>), SyncError> {
                    fs::create_dir_all(&staging_dir_clone)?;

                    let mut offset = if part_path_clone.exists() {
                        let meta_fs = fs::symlink_metadata(&part_path_clone)?;
                        if meta_fs.file_type().is_symlink() || !meta_fs.is_file() {
                            return Err(SyncError::InvalidInput(
                                "staging .part path is not a regular file".into(),
                            ));
                        }
                        meta_fs.len()
                    } else {
                        0
                    };

                    if offset > expected_size {
                        // Removed and not emptied: it could be another name of a published file.
                        fs::remove_file(&part_path_clone)?;
                        offset = 0;
                    }

                    let remaining = expected_size.saturating_sub(offset);
                    Self::check_space_blocking(
                        &staging_dir_clone,
                        &*sink,
                        remaining,
                        expected_size,
                        reserve,
                    )?;

                    let tail = if offset > 0 {
                        Some(compute_file_tail_blake3(&part_path_clone, offset)?)
                    } else {
                        None
                    };

                    Ok((offset, tail))
                },
            )
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

            // Open dedicated QUIC bidirectional stream for this blob attempt.
            let (mut send, mut recv) = tokio::time::timeout(self.config.response_timeout, conn.open_bi())
                .await
                .map_err(|_| SyncError::Network("opening a blob stream timed out".into()))?
                .map_err(|e| SyncError::Network(format!("failed to open blob stream: {e}")))?;

            write_frame(
                &mut send,
                &BlobRequest {
                    blake3: meta.blake3,
                    offset,
                    tail_blake3,
                },
            )
            .await?;
            let _ = send.finish();

            let response = tokio::select! {
                _ = shutdown_rx.changed() => {
                    let _ = recv.stop(quinn::VarInt::from_u32(0));
                    return Err(SyncError::Network("download cancelled on shutdown".into()));
                }
                _ = tokio::time::sleep(self.config.response_timeout) => {
                    let _ = recv.stop(quinn::VarInt::from_u32(0));
                    return Err(SyncError::Network("peer did not answer the blob request".into()));
                }
                res = read_frame::<_, BlobResponse>(&mut recv) => {
                    res.map_err(|e| {
                        if let Some(code) = e.quic_error_code() {
                            let _ = recv.stop(quinn::VarInt::from_u32(code));
                        }
                        SyncError::from(e)
                    })?
                }
            };

            match response {
                BlobResponse::Unavailable => {
                    self.mark_peer_unavailable(meta.blake3, peer_id);
                    let _ = self
                        .evaluate_unavailable_at_source(meta.blake3, meta.size_bytes)
                        .await;
                    return Ok(DownloadOutcome::PeerUnavailable);
                }
                BlobResponse::NotYet => {
                    self.set_peer_mark(meta.blake3, peer_id, PeerMark::NotYet);
                    return Ok(DownloadOutcome::PeerNotReady);
                }
                BlobResponse::Busy => return Ok(DownloadOutcome::PeerBusy),
                BlobResponse::Changed => {
                    self.discard_changed_part(&part_path).await;
                    self.set_peer_mark(meta.blake3, peer_id, PeerMark::Changed);
                    return Ok(DownloadOutcome::SourceChanged);
                }
                BlobResponse::SizeExceeded => {
                    return Err(SyncError::LimitExceeded(
                        "peer reported SizeExceeded".into(),
                    ));
                }
                BlobResponse::PrefixMismatch | BlobResponse::InvalidOffset => {
                    if resets < MAX_RESUME_RESETS {
                        resets += 1;
                        warn!(
                            "blob {} resume mismatch (reset {resets}/{MAX_RESUME_RESETS}), restarting .part",
                            hex::encode(&meta.blake3[..6])
                        );
                        self.reset_part_file(&part_path, &staging_file_name, meta.blake3, meta.size_bytes)
                            .await?;
                        continue;
                    }
                    let _ = self.events_tx.send(EngineEvent::Warning {
                        message: format!("No se pudo reanudar la descarga de «{}».", meta.original_name),
                    });
                    return Err(SyncError::Network(format!(
                        "blob {} exceeded MAX_RESUME_RESETS ({MAX_RESUME_RESETS})",
                        hex::encode(&meta.blake3[..6])
                    )));
                }
                BlobResponse::Ok {
                    total_size,
                    start_offset,
                } => {
                    if total_size != meta.size_bytes {
                        let _ = recv.stop(quinn::VarInt::from_u32(0));
                        self.discard_changed_part(&part_path).await;
                        self.set_peer_mark(meta.blake3, peer_id, PeerMark::Changed);
                        return Ok(DownloadOutcome::SourceChanged);
                    }
                    if start_offset != offset {
                        let _ = recv.stop(quinn::VarInt::from_u32(ERR_INVALID_FRAME));
                        if resets < MAX_RESUME_RESETS {
                            resets += 1;
                            self.reset_part_file(
                                &part_path,
                                &staging_file_name,
                                meta.blake3,
                                meta.size_bytes,
                            )
                            .await?;
                            continue;
                        }
                        return Err(SyncError::Protocol {
                            code: ERR_INVALID_FRAME,
                            message: "peer returned a mismatched start_offset".into(),
                        });
                    }

                    // Stream raw bytes into `.part` file.
                    self.receive_blob_chunks(
                        &mut recv,
                        &part_path,
                        &staging_file_name,
                        meta.blake3,
                        start_offset,
                        total_size,
                        &mut shutdown_rx,
                    )
                    .await?;

                    // Mandatory full-file BLAKE3 verification before publishing.
                    let part_verify = part_path.clone();
                    let expected_hash = meta.blake3;
                    let verify_res =
                        tokio::task::spawn_blocking(move || -> Result<([u8; 32], u64), SyncError> {
                            let (actual_hash, actual_len) = hash_file(&part_verify)?;
                            Ok((actual_hash, actual_len))
                        })
                        .await
                        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

                    if verify_res.1 != total_size || !fingerprint_eq(&verify_res.0, &expected_hash)
                    {
                        warn!(
                            "full-file BLAKE3 verification failed for {}",
                            hex::encode(&meta.blake3[..6])
                        );
                        // A resumed `.part` may mix bytes from two versions: start over once.
                        // The stream itself is authenticated, so a whole copy that does not match
                        // means the peer's file is no longer the one that was sent.
                        if start_offset > 0 {
                            self.reset_part_file(
                                &part_path,
                                &staging_file_name,
                                meta.blake3,
                                meta.size_bytes,
                            )
                            .await?;
                            continue;
                        }
                        self.discard_changed_part(&part_path).await;
                        self.set_peer_mark(meta.blake3, peer_id, PeerMark::Changed);
                        return Ok(DownloadOutcome::SourceChanged);
                    }

                    // Re-sanitize locally (NEVER trust remote sanitized_name / mime_type).
                    let safe_name = sanitize_filename(&meta.original_name, &meta.blake3);
                    let safe_mime = received_mime_type(&meta.mime_type, &safe_name);

                    let this = Arc::clone(&self);
                    let part_pub = part_path.clone();
                    let blake3 = meta.blake3;
                    let local_locator = tokio::task::spawn_blocking(move || {
                        this.publish_part(&part_pub, &safe_name, &safe_mime, blake3, total_size)
                    })
                    .await
                    .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

                    let _ = self.events_tx.send(EngineEvent::BlobStateChanged {
                        blake3: meta.blake3,
                        state: BlobState::Available,
                        local_locator: Some(local_locator.clone()),
                    });

                    return Ok(DownloadOutcome::Published(local_locator));
                }
            }
        }
    }

    /// Move a whole and verified `.part` to the folder of received files, and note it as received.
    fn publish_part(
        &self,
        part: &Path,
        safe_name: &str,
        safe_mime: &str,
        blake3: [u8; 32],
        size_bytes: u64,
    ) -> Result<String, SyncError> {
        // Its message may have been deleted while verifying it.
        if self.is_cancelled(&blake3) {
            let _ = fs::remove_file(part);
            return Err(SyncError::Network("download cancelled".into()));
        }
        let locator = self.blob_sink.publish_verified_blob(part, safe_name, safe_mime, &blake3)?;
        // Clean up staging `.part` if the sink copied rather than moved it.
        let _ = fs::remove_file(part);

        let entry = LocalBlobEntry {
            blake3,
            size_bytes,
            local_locator: locator.clone(),
            state: BlobState::Available,
            updated_at_ms: now_unix_ms(),
        };
        if !self.storage.record_received_blob(&entry)? {
            // Deleted or cancelled while it was being saved.
            let outcome = self.blob_sink.remove_file(&locator, false);
            if outcome != DeletionOutcome::FileDeleted {
                warn!("a file no longer wanted was left behind: {outcome:?}");
            }
            return Err(SyncError::Network("download cancelled".into()));
        }
        Ok(locator)
    }

    /// Save a file that came whole from outside the network, with the lease of its hash held.
    /// `false` if it was already here or nobody wants it any more.
    pub(crate) fn save_received(&self, meta: &AttachmentMeta, bytes: &[u8]) -> Result<bool, SyncError> {
        if let Some(entry) = self.storage.get_blob(&meta.blake3)? {
            if entry.state == BlobState::Available
                && self.blob_sink.blob_exists_with_size(&entry.local_locator, meta.size_bytes)
            {
                return Ok(false);
            }
        }
        if self.is_cancelled(&meta.blake3) || !self.storage.is_blob_wanted(&meta.blake3)? {
            return Ok(false);
        }
        fs::create_dir_all(&self.staging_dir)?;
        let folder = self.blob_sink.destination_dir().unwrap_or_else(|| self.staging_dir.clone());
        core_storage::check_free_space(&folder, meta.size_bytes)?;
        // The one of the downloads: what they had of it is of no use any more.
        let part = self.staging_dir.join(part_file_name(&meta.blake3));
        fs::write(&part, bytes)?;
        let safe_name = sanitize_filename(&meta.original_name, &meta.blake3);
        let safe_mime = received_mime_type(&meta.mime_type, &safe_name);
        let published = self.publish_part(&part, &safe_name, &safe_mime, meta.blake3, meta.size_bytes);
        let _ = fs::remove_file(&part);
        let locator = match published {
            Ok(locator) => locator,
            Err(SyncError::Network(_)) => return Ok(false),
            Err(e) => return Err(e),
        };
        let _ = self.events_tx.send(EngineEvent::BlobStateChanged {
            blake3: meta.blake3,
            state: BlobState::Available,
            local_locator: Some(locator),
        });
        Ok(true)
    }

    async fn discard_changed_part(&self, part_path: &Path) {
        let part = part_path.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || fs::remove_file(part)).await;
    }

    async fn reset_part_file(
        &self,
        part_path: &Path,
        staging_file_name: &str,
        blake3: [u8; 32],
        size_bytes: u64,
    ) -> Result<(), SyncError> {
        let part = part_path.to_path_buf();
        let storage = Arc::clone(&self.storage);
        let staging_name = staging_file_name.to_string();
        tokio::task::spawn_blocking(move || -> Result<(), SyncError> {
            if part.exists() {
                fs::remove_file(&part)?;
            }
            storage.upsert_blob(&LocalBlobEntry {
                blake3,
                size_bytes,
                local_locator: String::new(),
                state: BlobState::Partial {
                    staging_file: staging_name,
                    received_bytes: 0,
                },
                updated_at_ms: now_unix_ms(),
            })?;
            Ok(())
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn receive_blob_chunks(
        &self,
        recv: &mut RecvStream,
        part_path: &Path,
        staging_file_name: &str,
        blake3: [u8; 32],
        start_offset: u64,
        total_size: u64,
        shutdown_rx: &mut watch::Receiver<bool>,
    ) -> Result<(), SyncError> {
        let part_open = part_path.to_path_buf();
        let mut file = tokio::task::spawn_blocking(move || -> Result<File, SyncError> {
            let f = OpenOptions::new()
                .create(true)
                .write(true)
                .read(true)
                .truncate(false)
                .open(&part_open)?;
            f.set_len(start_offset)?;
            Ok(f)
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        let mut received = start_offset;
        let mut last_persisted = start_offset;
        let mut last_space_check = start_offset;
        let mut last_progress_at = Instant::now() - PROGRESS_MIN_INTERVAL;
        let mut last_progress_bytes = start_offset;
        let mut net_buf = vec![0u8; CHUNK_SIZE_BYTES];

        // Persist initial Partial state if starting a non-empty transfer.
        if total_size > 0 {
            self.persist_partial(blake3, total_size, staging_file_name, received)
                .await;
            let _ = self.events_tx.send(EngineEvent::BlobStateChanged {
                blake3,
                state: BlobState::Partial {
                    staging_file: staging_file_name.to_string(),
                    received_bytes: received,
                },
                local_locator: None,
            });
        }

        while received < total_size {
            if self.is_cancelled(&blake3) {
                let _ = recv.stop(quinn::VarInt::from_u32(0));
                Self::sync_and_drop_file(file).await;
                self.persist_partial(blake3, total_size, staging_file_name, received)
                    .await;
                return Err(SyncError::Network("download cancelled by the user".into()));
            }
            let max_chunk = ((total_size - received) as usize).min(CHUNK_SIZE_BYTES);
            let read_res = tokio::select! {
                biased;
                _ = shutdown_rx.changed() => {
                    let _ = recv.stop(quinn::VarInt::from_u32(0));
                    Self::sync_and_drop_file(file).await;
                    self.persist_partial(blake3, total_size, staging_file_name, received).await;
                    let _ = self.events_tx.send(EngineEvent::BlobStateChanged {
                        blake3,
                        state: BlobState::Partial {
                            staging_file: staging_file_name.to_string(),
                            received_bytes: received,
                        },
                        local_locator: None,
                    });
                    return Err(SyncError::Network("blob transfer aborted on shutdown".into()));
                }
                res = tokio::time::timeout(
                    self.config.stall_timeout,
                    recv.read(&mut net_buf[..max_chunk]),
                ) => res,
            };
            let read_res = match read_res {
                Ok(res) => res.map_err(|e| e.to_string()),
                Err(_) => {
                    let _ = recv.stop(quinn::VarInt::from_u32(0));
                    Err("peer stopped sending".to_string())
                }
            };

            let n = match read_res {
                Ok(Some(n)) if n > 0 => n,
                Ok(Some(_)) | Ok(None) => {
                    Self::sync_and_drop_file(file).await;
                    self.persist_partial(blake3, total_size, staging_file_name, received)
                        .await;
                    let _ = self.events_tx.send(EngineEvent::BlobStateChanged {
                        blake3,
                        state: BlobState::Partial {
                            staging_file: staging_file_name.to_string(),
                            received_bytes: received,
                        },
                        local_locator: None,
                    });
                    return Err(SyncError::Network(format!(
                        "blob stream ended early at {received}/{total_size}"
                    )));
                }
                Err(e) => {
                    Self::sync_and_drop_file(file).await;
                    self.persist_partial(blake3, total_size, staging_file_name, received)
                        .await;
                    let _ = self.events_tx.send(EngineEvent::BlobStateChanged {
                        blake3,
                        state: BlobState::Partial {
                            staging_file: staging_file_name.to_string(),
                            received_bytes: received,
                        },
                        local_locator: None,
                    });
                    return Err(SyncError::Network(format!("blob stream read error: {e}")));
                }
            };

            let write_offset = received;
            let write_res = tokio::task::spawn_blocking(move || {
                let res = write_chunk_at(&mut file, write_offset, &net_buf[..n]);
                (file, net_buf, res)
            })
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?;

            file = write_res.0;
            net_buf = write_res.1;
            if let Err(e) = write_res.2 {
                Self::sync_and_drop_file(file).await;
                self.persist_partial(blake3, total_size, staging_file_name, received)
                    .await;
                return Err(SyncError::Storage(e));
            }

            received += n as u64;

            if received.saturating_sub(last_persisted) >= PARTIAL_DB_PERSIST_BYTES {
                self.persist_partial(blake3, total_size, staging_file_name, received)
                    .await;
                last_persisted = received;
            }

            // Other downloads or programs may be filling the disk meanwhile.
            if received.saturating_sub(last_space_check) >= DISK_RECHECK_BYTES {
                last_space_check = received;
                let staging_dir = self.staging_dir.clone();
                let sink = Arc::clone(&self.blob_sink);
                let reserve = self.config.disk_reserve_bytes;
                let space = tokio::task::spawn_blocking(move || {
                    Self::check_space_blocking(
                        &staging_dir,
                        &*sink,
                        total_size - received,
                        total_size,
                        reserve,
                    )
                })
                .await
                .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?;
                if let Err(e) = space {
                    let _ = recv.stop(quinn::VarInt::from_u32(0));
                    Self::sync_and_drop_file(file).await;
                    self.persist_partial(blake3, total_size, staging_file_name, received)
                        .await;
                    return Err(e);
                }
            }

            let now = Instant::now();
            if received < total_size
                && (now.duration_since(last_progress_at) >= PROGRESS_MIN_INTERVAL
                    || received.saturating_sub(last_progress_bytes) >= PROGRESS_MIN_BYTES)
            {
                let _ = self.events_tx.send(EngineEvent::BlobProgress {
                    blake3,
                    received_bytes: received,
                    total_bytes: total_size,
                });
                last_progress_at = now;
                last_progress_bytes = received;
            }
        }

        // Verify no excess trailing bytes beyond `total_size`.
        let mut extra = [0u8; 1];
        let tail_read = tokio::time::timeout(
            self.config.stall_timeout,
            AsyncReadExt::read(recv, &mut extra),
        )
        .await;
        if let Ok(Ok(n)) = tail_read {
            if n > 0 {
                let _ = recv.stop(quinn::VarInt::from_u32(ERR_LIMIT_EXCEEDED));
                Self::sync_and_drop_file(file).await;
                return Err(SyncError::Protocol {
                    code: ERR_LIMIT_EXCEEDED,
                    message: "peer sent bytes beyond declared total_size".into(),
                });
            }
        }

        // Flush .part to disk before full-file BLAKE3 check.
        tokio::task::spawn_blocking(move || file.sync_all())
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        // Always emit final 100% progress event.
        let _ = self.events_tx.send(EngineEvent::BlobProgress {
            blake3,
            received_bytes: total_size,
            total_bytes: total_size,
        });

        Ok(())
    }

    async fn sync_and_drop_file(file: File) {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = file.sync_all();
        })
        .await;
    }

    async fn persist_partial(
        &self,
        blake3: [u8; 32],
        size_bytes: u64,
        staging_file_name: &str,
        received_bytes: u64,
    ) {
        let storage = Arc::clone(&self.storage);
        let staging_file = staging_file_name.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = storage.upsert_blob(&LocalBlobEntry {
                blake3,
                size_bytes,
                local_locator: String::new(),
                state: BlobState::Partial {
                    staging_file,
                    received_bytes,
                },
                updated_at_ms: now_unix_ms(),
            });
        })
        .await;
    }
}

/// Compute O(1) trailing 64 KiB BLAKE3 hash over `[offset.saturating_sub(65_536)..offset]`
/// using [`BlobReader::read_at`].
pub fn compute_reader_tail_blake3(
    reader: &mut dyn BlobReader,
    offset: u64,
) -> std::io::Result<[u8; 32]> {
    if offset == 0 {
        return Ok(*blake3::hash(&[]).as_bytes());
    }
    let start = offset.saturating_sub(CHUNK_SIZE_BYTES as u64);
    let window_len = usize::try_from(offset - start)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid window"))?;

    let mut buf = vec![0u8; window_len];
    let mut filled = 0usize;
    while filled < window_len {
        let n = reader.read_at(start + filled as u64, &mut buf[filled..])?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "blob reader ended before requested offset",
            ));
        }
        filled += n;
    }

    Ok(*blake3::hash(&buf).as_bytes())
}

/// Compute full incremental streaming BLAKE3 hash over a [`BlobReader`] in 64 KiB chunks.
pub fn hash_blob_reader(
    reader: &mut dyn BlobReader,
    expected_size: u64,
) -> Result<[u8; 32], SyncError> {
    if expected_size > MAX_FILE_SIZE_BYTES {
        return Err(SyncError::LimitExceeded(format!(
            "file size {expected_size} exceeds {MAX_FILE_SIZE_BYTES}"
        )));
    }
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK_SIZE_BYTES];
    let mut offset: u64 = 0;

    while offset < expected_size {
        let to_read = ((expected_size - offset) as usize).min(CHUNK_SIZE_BYTES);
        let n = reader.read_at(offset, &mut buf[..to_read])?;
        if n == 0 {
            return Err(SyncError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("source blob ended early at {offset}/{expected_size}"),
            )));
        }
        hasher.update(&buf[..n]);
        offset += n as u64;
    }

    Ok(*hasher.finalize().as_bytes())
}
