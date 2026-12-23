use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use core_storage::{
    check_free_space, compute_file_tail_blake3, hash_file, now_unix_ms, part_file_name,
    sanitize_filename, sanitize_mime_type, write_chunk_at, AttachmentMeta, BlobState, DeviceId,
    LocalBlobEntry, Storage, CHUNK_SIZE_BYTES, MAX_CONCURRENT_BLOB_STREAMS, MAX_FILE_SIZE_BYTES,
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

/// Outcome of attempting to download a blob from a single peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadOutcome {
    /// Already present locally and verified via [`BlobSink::blob_exists_with_size`].
    AlreadyAvailable,
    /// Another task currently owns the per-`blake3` lease.
    AlreadyInProgress,
    /// Peer reported `Unavailable` (recorded in per-peer negative cache).
    PeerUnavailable,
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
type NegativePeerCache = Arc<RwLock<HashSet<([u8; 32], DeviceId)>>>;

/// Manages bounded-memory streaming blob uploads & downloads, per-`blake3` staging locks,
/// global stream concurrency (`MAX_CONCURRENT_BLOB_STREAMS = 2`), O(1) `.part` resume,
/// and the in-memory per-peer negative cache.
pub struct TransferManager {
    storage: Arc<Storage>,
    blob_sink: Arc<dyn BlobSink>,
    staging_dir: PathBuf,
    events_tx: broadcast::Sender<EngineEvent>,
    stream_semaphore: Arc<Semaphore>,
    active_transfers: Arc<AtomicU32>,
    blob_locks: BlobLockMap,
    negative_cache: NegativePeerCache,
}

impl TransferManager {
    pub fn new(
        storage: Arc<Storage>,
        blob_sink: Arc<dyn BlobSink>,
        staging_dir: PathBuf,
        events_tx: broadcast::Sender<EngineEvent>,
    ) -> Self {
        Self {
            storage,
            blob_sink,
            staging_dir,
            events_tx,
            stream_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_BLOB_STREAMS)),
            active_transfers: Arc::new(AtomicU32::new(0)),
            blob_locks: Arc::new(Mutex::new(HashMap::new())),
            negative_cache: Arc::new(RwLock::new(HashSet::new())),
        }
    }

    pub fn active_transfer_count(&self) -> u32 {
        self.active_transfers.load(Ordering::SeqCst)
    }

    /// Returns `true` if `(blake3, peer_id)` previously returned `Unavailable` in this session.
    pub fn is_peer_unavailable(&self, blake3: &[u8; 32], peer_id: &DeviceId) -> bool {
        self.negative_cache
            .read()
            .map(|g| g.contains(&(*blake3, *peer_id)))
            .unwrap_or(false)
    }

    /// Record that `peer_id` does not have `blake3`.
    pub fn mark_peer_unavailable(&self, blake3: [u8; 32], peer_id: DeviceId) {
        if let Ok(mut guard) = self.negative_cache.write() {
            guard.insert((blake3, peer_id));
        }
    }

    /// Clear all per-peer negative cache entries for `blake3` (invoked by `retry_blob_download`).
    pub fn clear_negative_cache_for(&self, blake3: &[u8; 32]) {
        if let Ok(mut guard) = self.negative_cache.write() {
            guard.retain(|(hash, _)| hash != blake3);
        }
    }

    /// Clear all negative cache entries for a revoked peer.
    pub fn clear_negative_cache_for_peer(&self, peer_id: &DeviceId) {
        if let Ok(mut guard) = self.negative_cache.write() {
            guard.retain(|(_, id)| id != peer_id);
        }
    }

    /// If EVERY currently trusted peer has reported `Unavailable` for `blake3`, transition
    /// the local blob entry to [`BlobState::UnavailableAtSource`] and emit an event.
    pub async fn evaluate_unavailable_at_source(
        &self,
        blake3: [u8; 32],
        size_bytes: u64,
    ) -> Result<bool, SyncError> {
        let storage = Arc::clone(&self.storage);
        let negative_cache = Arc::clone(&self.negative_cache);

        let became_unavailable = tokio::task::spawn_blocking(move || -> Result<bool, SyncError> {
            // Never downgrade an already available blob.
            if let Some(existing) = storage.get_blob(&blake3)? {
                if existing.state == BlobState::Available {
                    return Ok(false);
                }
            }

            let trusted = storage.trusted_peers()?;
            if trusted.is_empty() {
                return Ok(false);
            }

            let all_reported = {
                let guard = negative_cache
                    .read()
                    .map_err(|_| SyncError::Network("negative cache poisoned".into()))?;
                trusted
                    .iter()
                    .all(|p| guard.contains(&(blake3, p.device_id)))
            };

            if !all_reported {
                return Ok(false);
            }

            let entry = LocalBlobEntry {
                blake3,
                size_bytes,
                local_locator: String::new(),
                state: BlobState::UnavailableAtSource,
                updated_at_ms: now_unix_ms(),
            };
            storage.upsert_blob(&entry)?;
            Ok(true)
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;

        if became_unavailable {
            let _ = self.events_tx.send(EngineEvent::BlobStateChanged {
                blake3,
                state: BlobState::UnavailableAtSource,
                local_locator: None,
            });
        }
        Ok(became_unavailable)
    }

    async fn acquire_blob_lock(&self, blake3: [u8; 32]) -> Arc<Mutex<()>> {
        let mut map = self.blob_locks.lock().await;
        // Opportunistically prune idle per-blob mutexes no longer held by any transfer task.
        map.retain(|k, v| *k == blake3 || Arc::strong_count(v) > 1);
        Arc::clone(map.entry(blake3).or_insert_with(|| Arc::new(Mutex::new(()))))
    }

    /// Serve an incoming blob request stream on `localchat/1`.
    ///
    /// Serves `Unavailable` whenever the local blob is missing, `Partial`, `UnavailableAtSource`,
    /// or its backing file was moved/deleted/resized externally.
    pub async fn handle_incoming_blob_stream(
        self: Arc<Self>,
        mut send: SendStream,
        mut recv: RecvStream,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let req = match read_frame::<_, BlobRequest>(&mut recv).await {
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

        // Lookup blob metadata and open reader + validate offset and O(1) trailing 64 KiB hash.
        let storage = Arc::clone(&self.storage);
        let blob_sink = Arc::clone(&self.blob_sink);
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
            let entry = match storage.get_blob(&req_clone.blake3) {
                Ok(Some(e)) => e,
                _ => return PrepResult::Respond(BlobResponse::Unavailable),
            };

            // Partial and UnavailableAtSource MUST serve Unavailable.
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
                return PrepResult::Respond(BlobResponse::Unavailable);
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

        // Acquire global concurrency permit (max 2 concurrent blob streams across the node).
        let _permit = tokio::select! {
            _ = shutdown_rx.changed() => {
                let _ = send.reset(quinn::VarInt::from_u32(0));
                return;
            }
            res = self.stream_semaphore.clone().acquire_owned() => {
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

        let mut offset = start_offset;
        let mut buf = vec![0u8; CHUNK_SIZE_BYTES];

        while offset < total_size {
            if *shutdown_rx.borrow() {
                let _ = send.reset(quinn::VarInt::from_u32(0));
                return;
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
                    let write_fut = send.write_all(&buf[..n]);
                    tokio::select! {
                        _ = shutdown_rx.changed() => {
                            let _ = send.reset(quinn::VarInt::from_u32(0));
                            return;
                        }
                        res = write_fut => {
                            if res.is_err() {
                                return;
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

        // Acquire global concurrency semaphore permit (max 2 concurrent blob streams).
        let _permit = tokio::select! {
            _ = shutdown_rx.changed() => {
                return Err(SyncError::Network("download cancelled on shutdown".into()));
            }
            res = self.stream_semaphore.clone().acquire_owned() => {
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
                        let f = OpenOptions::new()
                            .write(true)
                            .truncate(true)
                            .open(&part_path_clone)?;
                        f.sync_all()?;
                        offset = 0;
                    }

                    let remaining = expected_size.saturating_sub(offset);
                    check_free_space(&staging_dir_clone, remaining)?;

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
            let (mut send, mut recv) = conn
                .open_bi()
                .await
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
                    let msg = format!(
                        "blob {} exceeded MAX_RESUME_RESETS ({MAX_RESUME_RESETS})",
                        hex::encode(&meta.blake3[..6])
                    );
                    let _ = self.events_tx.send(EngineEvent::Warning {
                        message: msg.clone(),
                    });
                    return Err(SyncError::Network(msg));
                }
                BlobResponse::Ok {
                    total_size,
                    start_offset,
                } => {
                    if total_size != meta.size_bytes || start_offset != offset {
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
                            message: "peer returned mismatched total_size or start_offset".into(),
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
                        let part_rm = part_path.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            let _ = fs::remove_file(&part_rm);
                        })
                        .await;
                        let msg = "downloaded file failed BLAKE3 integrity verification".to_string();
                        let _ = self.events_tx.send(EngineEvent::Warning {
                            message: msg.clone(),
                        });
                        return Err(SyncError::Network(msg));
                    }

                    // Re-sanitize locally (NEVER trust remote sanitized_name / mime_type).
                    let safe_name = sanitize_filename(&meta.original_name, &meta.blake3);
                    let safe_mime = sanitize_mime_type(Some(&meta.mime_type), &safe_name);

                    let sink = Arc::clone(&self.blob_sink);
                    let storage = Arc::clone(&self.storage);
                    let part_pub = part_path.clone();
                    let blake3 = meta.blake3;

                    let local_locator =
                        tokio::task::spawn_blocking(move || -> Result<String, SyncError> {
                            let locator = sink.publish_verified_blob(
                                &part_pub,
                                &safe_name,
                                &safe_mime,
                                &blake3,
                            )?;
                            // Clean up staging `.part` if the sink copied rather than moved it.
                            let _ = fs::remove_file(&part_pub);

                            let entry = LocalBlobEntry {
                                blake3,
                                size_bytes: total_size,
                                local_locator: locator.clone(),
                                state: BlobState::Available,
                                updated_at_ms: now_unix_ms(),
                            };
                            storage.upsert_blob(&entry)?;
                            Ok(locator)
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
                let f = OpenOptions::new().write(true).truncate(true).open(&part)?;
                f.sync_all()?;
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
                res = recv.read(&mut net_buf[..max_chunk]) => res,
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
        if let Ok(n) = AsyncReadExt::read(recv, &mut extra).await {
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
