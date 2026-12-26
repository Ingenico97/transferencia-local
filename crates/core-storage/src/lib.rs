//! Almacenamiento local `redb`, saneamiento determinista y streaming `BLAKE3`.

pub mod blob;
pub mod db;
pub mod deletions;
pub mod error;
pub mod sanitizer;
pub mod types;

pub use blob::{
    available_space, check_free_space, check_free_space_with_reserve, cleanup_stale_part_files, compute_file_tail_blake3, compute_tail_blake3,
    copy_with_blake3_and_sync, hash_file, hash_reader, part_file_name, same_volume, verify_tail_blake3,
    write_chunk_and_sync, write_chunk_at,
};
pub use db::Storage;
pub use deletions::{
    validate_deletion_order, AppliedDeletion, DeletionLog, DeletionOrder, DeletionOutcome,
    DeletionResult, DeletionScope, DeletionStatus, FileTask, MAX_DELETIONS_AT_ONCE,
    MAX_DELETION_DEVICES,
};
pub use error::StorageError;
pub use sanitizer::{
    create_unique_verified_file, publish_staging_to_dir, publish_staging_via_copy_to_dir,
    received_mime_type, sanitize_display_name, sanitize_filename, sanitize_mime_type, truncate_utf8,
    verify_contained_target,
};
pub use types::{
    decode_postcard_exact, device_id_from_hex, device_id_to_hex, encode_postcard,
    msg_id_from_uuid_string, msg_id_to_uuid_string, now_unix_ms, uuidv7_timestamp_ms,
    AttachmentMeta, BlobState, ChatMeta, DeviceId, DELETED_MARK, InsertOutcome, LocalBlobEntry, LocalIdentity, MessageBody,
    MessageRecord, TrustedPeer, CHUNK_SIZE_BYTES, DB_SCHEMA_VERSION, DEFAULT_SYNC_PORT,
    DISK_RESERVE_BYTES,
    MAX_CAPTION_BYTES, MAX_CERT_DER_BYTES, MAX_CLIPBOARD_IMAGE_PIXELS, MAX_CONCURRENT_BLOB_STREAMS,
    MAX_CONTROL_FRAME_BYTES, MAX_DELTA_BATCH_BYTES, MAX_DELTA_BATCH_COUNT, MAX_DISPLAY_NAME_BYTES,
    MAX_FILENAME_BYTES, MAX_FILENAME_EXT_BYTES, MAX_FILE_SIZE_BYTES, MAX_HLC_AHEAD_MS, MAX_LIST_MESSAGES_LIMIT,
    MAX_MIME_TYPE_BYTES, MAX_ORIGINAL_NAME_BYTES, MAX_PAIRING_ATTEMPTS, MAX_RESUME_RESETS,
    MAX_TEXT_MESSAGE_BYTES, MAX_TRUSTED_PEERS, MAX_UUID_V7_MS, MAX_VERSION_VECTOR_ENTRIES,
    PAIRING_CONFIRM_TIMEOUT_SECS, PAIRING_IP_FAIL_LIMIT, PAIRING_TTL_SECS, PROTOCOL_VERSION,
    STAGING_DISK_MARGIN_BYTES, STAGING_PART_TTL_SECS,
};
