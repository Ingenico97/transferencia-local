use core_storage::{
    validate_deletion_order, DeletionOrder, DeletionResult, DeviceId, MessageBody, MessageRecord, MAX_CAPTION_BYTES, MAX_CONTROL_FRAME_BYTES,
    MAX_DELTA_BATCH_COUNT, MAX_FILENAME_BYTES, MAX_FILE_SIZE_BYTES, MAX_MIME_TYPE_BYTES,
    MAX_ORIGINAL_NAME_BYTES, MAX_TEXT_MESSAGE_BYTES, MAX_VERSION_VECTOR_ENTRIES, PROTOCOL_VERSION,
};
use quinn::{RecvStream, SendStream, VarInt};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::SyncError;

/// QUIC application error codes (see `docs/designs/local_chat.md`).
pub const ERR_INVALID_FRAME: u32 = 1;
pub const ERR_UNSUPPORTED_VERSION: u32 = 2;
pub const ERR_LIMIT_EXCEEDED: u32 = 3;
pub const ERR_PAIRING_CLOSED: u32 = 4;
pub const ERR_PAIRING_BUSY: u32 = 5;
pub const ERR_PAIRING_AUTH_FAILED: u32 = 6;
pub const ERR_REVOKED: u32 = 7;

/// Maximum serialized byte budget per `DeltaBatch` frame (`MAX_CONTROL_FRAME_BYTES - 1_024`).
pub const DELTA_BATCH_MAX_BYTES: usize = MAX_CONTROL_FRAME_BYTES - 1_024;

/// Bidirectional control stream messages on `localchat/1` (fixed postcard variant order).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ControlMessage {
    Hello {
        device_id: DeviceId,
        display_name: String,
        version_vector: Vec<(DeviceId, u64)>,
    },
    DeltaBatch {
        messages: Vec<MessageRecord>,
        has_more: bool,
    },
    DeltaRequest {
        from_vector: Vec<(DeviceId, u64)>,
    },
    NewMessage(MessageRecord),
    /// `localchat/2` only: the sender now holds a complete, verified copy of this blob.
    BlobAvailable {
        blake3: [u8; 32],
    },
    /// `localchat/3` only, right after `Hello`: summary of every deletion the sender knows.
    DeletionDigest {
        digest: [u8; 32],
    },
    /// `localchat/3` only: deletion orders and what each device answered. Anyone may relay them.
    Deletions {
        orders: Vec<DeletionOrder>,
        results: Vec<DeletionResult>,
    },
    /// `localchat/3` only: the sender got only the deletion mark of these messages, but nobody
    /// ordered to delete them there. Answered with a `DeltaBatch` of the ones available.
    OriginalsRequest {
        msg_ids: Vec<[u8; 16]>,
    },
}

/// Most orders, and most results, in one `Deletions` frame.
pub const MAX_DELETIONS_PER_FRAME: usize = 1_024;
pub const MAX_ORIGINALS_PER_REQUEST: usize = 1_024;

/// Request sent on a dedicated blob stream in `localchat/1`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlobRequest {
    pub blake3: [u8; 32],
    pub offset: u64,
    /// Mandatory when `offset > 0`: BLAKE3 hash of `[offset.saturating_sub(65_536)..offset]`.
    pub tail_blake3: Option<[u8; 32]>,
}

/// Response sent on a blob stream in `localchat/1` (followed by raw bytes if `Ok`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum BlobResponse {
    Ok { total_size: u64, start_offset: u64 },
    Unavailable,
    InvalidOffset,
    PrefixMismatch,
    SizeExceeded,
    /// `localchat/2` only: the sender knows the attachment but is still receiving it itself and
    /// will announce `ControlMessage::BlobAvailable` once it is complete.
    NotYet,
    /// `localchat/2` only: every upload slot is taken; ask again later.
    Busy,
    /// `localchat/2` only: the file behind this blob is no longer the one that was sent.
    Changed,
}

/// Pairing mode discriminant for `localchat-pair/1`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum PairingMode {
    Qr = 0,
    Manual = 1,
}

/// Messages exchanged on the bidirectional stream of `localchat-pair/2` (fixed variant order):
/// `PairInit` -> `PairChallenge` -> `PairReveal` -> `PairAccept` -> `PairCommit` both ways.
///
/// The client commits to its nonce before seeing the host's, so neither side (nor someone in the
/// middle) can search for values that make the 6-digit codes of two different sessions match.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum PairingMessage {
    PairInit {
        mode: PairingMode,
        peer_device_id: DeviceId,
        display_name: String,
        /// UDP port of the client's main sync endpoint (address fallback when mDNS is filtered).
        sync_port: u16,
        nonce_commitment: [u8; 32],
    },
    PairChallenge {
        host_device_id: DeviceId,
        host_display_name: String,
        host_sync_port: u16,
        host_nonce: [u8; 32],
    },
    /// Opens the commitment and proves the client knows the QR token or manual code.
    PairReveal {
        peer_nonce: [u8; 32],
        proof: [u8; 32],
    },
    /// Proves to the client that the host knows the same secret.
    PairAccept {
        proof: [u8; 32],
    },
    PairCommit {
        accepted: bool,
    },
}

/// Error produced while reading or decoding a framed protocol message.
#[derive(Debug)]
pub enum FrameError {
    /// Clean EOF right at a frame boundary (no partial header read).
    CleanEof,
    /// Protocol violation with the exact QUIC application error code to apply.
    Protocol { code: u32, message: String },
    /// Underlying QUIC or I/O transport error.
    Transport(String),
}

impl FrameError {
    pub fn quic_error_code(&self) -> Option<u32> {
        match self {
            Self::Protocol { code, .. } => Some(*code),
            _ => None,
        }
    }
}

impl From<FrameError> for SyncError {
    fn from(err: FrameError) -> Self {
        match err {
            FrameError::CleanEof => SyncError::Network("stream closed cleanly".into()),
            FrameError::Protocol { code, message } => SyncError::Protocol { code, message },
            FrameError::Transport(msg) => SyncError::Network(msg),
        }
    }
}

/// Encode a serializable message into the wire framing format:
/// `[len: u32 BE][proto_version: u8 = 0x01][postcard payload]`, where `len = 1 + payload.len()`.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, SyncError> {
    let payload = postcard::to_allocvec(msg).map_err(|e| SyncError::Protocol {
        code: ERR_INVALID_FRAME,
        message: format!("postcard encode failed: {e}"),
    })?;
    let total_len = 1usize
        .checked_add(payload.len())
        .ok_or_else(|| SyncError::Protocol {
            code: ERR_LIMIT_EXCEEDED,
            message: "frame length overflow".into(),
        })?;
    if total_len > MAX_CONTROL_FRAME_BYTES {
        return Err(SyncError::Protocol {
            code: ERR_LIMIT_EXCEEDED,
            message: format!("encoded frame length {total_len} exceeds {MAX_CONTROL_FRAME_BYTES}"),
        });
    }
    let mut out = Vec::with_capacity(4 + total_len);
    out.extend_from_slice(&(total_len as u32).to_be_bytes());
    out.push(PROTOCOL_VERSION);
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decode a frame payload (`[proto_version: u8][postcard]`) rejecting invalid lengths,
/// unsupported protocol versions, and any trailing bytes after `postcard::take_from_bytes`.
pub fn decode_frame_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, FrameError> {
    if body.is_empty() {
        return Err(FrameError::Protocol {
            code: ERR_INVALID_FRAME,
            message: "empty frame body (len == 0)".into(),
        });
    }
    if body.len() > MAX_CONTROL_FRAME_BYTES {
        return Err(FrameError::Protocol {
            code: ERR_LIMIT_EXCEEDED,
            message: format!("frame size {} exceeds {MAX_CONTROL_FRAME_BYTES}", body.len()),
        });
    }
    if body[0] != PROTOCOL_VERSION {
        return Err(FrameError::Protocol {
            code: ERR_UNSUPPORTED_VERSION,
            message: format!(
                "unsupported protocol version {}, expected {PROTOCOL_VERSION}",
                body[0]
            ),
        });
    }
    let (msg, remainder) =
        postcard::take_from_bytes::<T>(&body[1..]).map_err(|e| FrameError::Protocol {
            code: ERR_INVALID_FRAME,
            message: format!("postcard decode failed: {e}"),
        })?;
    if !remainder.is_empty() {
        return Err(FrameError::Protocol {
            code: ERR_INVALID_FRAME,
            message: format!("frame has {} trailing bytes", remainder.len()),
        });
    }
    Ok(msg)
}

/// Write a length-prefixed frame to any `AsyncWrite` (including `quinn::SendStream`).
pub async fn write_frame<W, T>(writer: &mut W, msg: &T) -> Result<(), SyncError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = encode_frame(msg)?;
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| SyncError::Network(format!("failed to write frame: {e}")))?;
    Ok(())
}

/// Read and decode a single length-prefixed frame from any `AsyncRead` (including `quinn::RecvStream`).
///
/// Validates `1 <= len <= MAX_CONTROL_FRAME_BYTES` BEFORE allocating the frame buffer.
pub async fn read_frame<R, T>(reader: &mut R) -> Result<T, FrameError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    let mut read = 0usize;
    while read < 4 {
        match reader.read(&mut len_buf[read..]).await {
            Ok(0) => {
                if read == 0 {
                    return Err(FrameError::CleanEof);
                }
                return Err(FrameError::Protocol {
                    code: ERR_INVALID_FRAME,
                    message: "unexpected EOF in frame length header".into(),
                });
            }
            Ok(n) => read += n,
            Err(e) => return Err(FrameError::Transport(e.to_string())),
        }
    }

    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 {
        return Err(FrameError::Protocol {
            code: ERR_INVALID_FRAME,
            message: "frame length cannot be 0".into(),
        });
    }
    if len > MAX_CONTROL_FRAME_BYTES {
        return Err(FrameError::Protocol {
            code: ERR_LIMIT_EXCEEDED,
            message: format!("frame length {len} exceeds {MAX_CONTROL_FRAME_BYTES}"),
        });
    }

    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            FrameError::Protocol {
                code: ERR_INVALID_FRAME,
                message: "truncated frame body".into(),
            }
        } else {
            FrameError::Transport(e.to_string())
        }
    })?;

    decode_frame_body(&body)
}

/// Terminate both halves of a QUIC bidirectional stream with an application error code.
pub fn reset_bidi_stream(send: &mut SendStream, recv: &mut RecvStream, code: u32) {
    let var = VarInt::from_u32(code);
    let _ = send.reset(var);
    let _ = recv.stop(var);
}

/// Validate semantic size and field limits on a [`MessageRecord`] received over the network.
pub fn validate_message_record(record: &MessageRecord) -> Result<(), (u32, String)> {
    if record.origin_seq == 0 {
        return Err((
            ERR_INVALID_FRAME,
            "origin_seq must be >= 1".to_string(),
        ));
    }
    match &record.body {
        MessageBody::Text { content } => {
            if content.len() > MAX_TEXT_MESSAGE_BYTES {
                return Err((
                    ERR_LIMIT_EXCEEDED,
                    format!(
                        "text length {} exceeds {MAX_TEXT_MESSAGE_BYTES}",
                        content.len()
                    ),
                ));
            }
            if content.trim().is_empty() {
                return Err((ERR_INVALID_FRAME, "empty text message".to_string()));
            }
        }
        MessageBody::Attachment(meta) => {
            if meta.size_bytes > MAX_FILE_SIZE_BYTES {
                return Err((
                    ERR_LIMIT_EXCEEDED,
                    format!(
                        "attachment size {} exceeds {MAX_FILE_SIZE_BYTES}",
                        meta.size_bytes
                    ),
                ));
            }
            if meta.original_name.len() > MAX_ORIGINAL_NAME_BYTES {
                return Err((
                    ERR_LIMIT_EXCEEDED,
                    format!(
                        "original_name length {} exceeds {MAX_ORIGINAL_NAME_BYTES}",
                        meta.original_name.len()
                    ),
                ));
            }
            if meta.original_name.chars().any(|c| c.is_control()) {
                return Err((
                    ERR_INVALID_FRAME,
                    "original_name cannot contain control characters".to_string(),
                ));
            }
            if meta.sanitized_name.len() > MAX_FILENAME_BYTES {
                return Err((
                    ERR_LIMIT_EXCEEDED,
                    format!(
                        "sanitized_name length {} exceeds {MAX_FILENAME_BYTES}",
                        meta.sanitized_name.len()
                    ),
                ));
            }
            if meta.mime_type.len() > MAX_MIME_TYPE_BYTES {
                return Err((
                    ERR_LIMIT_EXCEEDED,
                    format!(
                        "mime_type length {} exceeds {MAX_MIME_TYPE_BYTES}",
                        meta.mime_type.len()
                    ),
                ));
            }
            if let Some(caption) = &meta.caption {
                if caption.len() > MAX_CAPTION_BYTES {
                    return Err((
                        ERR_LIMIT_EXCEEDED,
                        format!(
                            "caption length {} exceeds {MAX_CAPTION_BYTES}",
                            caption.len()
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Validate limits on an incoming [`ControlMessage`].
pub fn validate_control_message(msg: &ControlMessage) -> Result<(), (u32, String)> {
    match msg {
        ControlMessage::Hello { version_vector, .. } => {
            if version_vector.len() > MAX_VERSION_VECTOR_ENTRIES {
                return Err((
                    ERR_LIMIT_EXCEEDED,
                    format!(
                        "version_vector length {} exceeds {MAX_VERSION_VECTOR_ENTRIES}",
                        version_vector.len()
                    ),
                ));
            }
            Ok(())
        }
        ControlMessage::DeltaRequest { from_vector } => {
            if from_vector.len() > MAX_VERSION_VECTOR_ENTRIES {
                return Err((
                    ERR_LIMIT_EXCEEDED,
                    format!(
                        "from_vector length {} exceeds {MAX_VERSION_VECTOR_ENTRIES}",
                        from_vector.len()
                    ),
                ));
            }
            Ok(())
        }
        ControlMessage::DeltaBatch { messages, .. } => {
            if messages.len() > MAX_DELTA_BATCH_COUNT {
                return Err((
                    ERR_LIMIT_EXCEEDED,
                    format!(
                        "DeltaBatch message count {} exceeds {MAX_DELTA_BATCH_COUNT}",
                        messages.len()
                    ),
                ));
            }
            for rec in messages {
                validate_message_record(rec)?;
            }
            Ok(())
        }
        ControlMessage::NewMessage(rec) => validate_message_record(rec),
        ControlMessage::BlobAvailable { .. } | ControlMessage::DeletionDigest { .. } => Ok(()),
        ControlMessage::Deletions { orders, results } => {
            if orders.len() > MAX_DELETIONS_PER_FRAME || results.len() > MAX_DELETIONS_PER_FRAME {
                return Err((ERR_LIMIT_EXCEEDED, "too many deletions in one frame".into()));
            }
            for order in orders {
                validate_deletion_order(order).map_err(|e| (ERR_INVALID_FRAME, e.to_string()))?;
            }
            Ok(())
        }
        ControlMessage::OriginalsRequest { msg_ids } => {
            if msg_ids.len() > MAX_ORIGINALS_PER_REQUEST {
                return Err((ERR_LIMIT_EXCEEDED, "too many originals requested".into()));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn framing_roundtrip_and_rejects_violations() {
        let req = BlobRequest {
            blake3: [0xAB; 32],
            offset: 65_536,
            tail_blake3: Some([0xCD; 32]),
        };
        let encoded = encode_frame(&req).unwrap();
        let mut cursor = std::io::Cursor::new(encoded.clone());
        let decoded: BlobRequest = read_frame(&mut cursor).await.unwrap();
        assert_eq!(decoded, req);

        // Trailing bytes rejected with ERR_INVALID_FRAME
        let mut bad_trailing = encoded.clone();
        let orig_len = u32::from_be_bytes(bad_trailing[0..4].try_into().unwrap());
        bad_trailing[0..4].copy_from_slice(&(orig_len + 1).to_be_bytes());
        bad_trailing.push(0x99);
        let err = read_frame::<_, BlobRequest>(&mut std::io::Cursor::new(bad_trailing))
            .await
            .unwrap_err();
        assert_eq!(err.quic_error_code(), Some(ERR_INVALID_FRAME));

        // Wrong protocol version rejected with ERR_UNSUPPORTED_VERSION
        let mut bad_ver = encoded.clone();
        bad_ver[4] = 0x02;
        let err = read_frame::<_, BlobRequest>(&mut std::io::Cursor::new(bad_ver))
            .await
            .unwrap_err();
        assert_eq!(err.quic_error_code(), Some(ERR_UNSUPPORTED_VERSION));

        // Zero length rejected with ERR_INVALID_FRAME
        let err = read_frame::<_, BlobRequest>(&mut std::io::Cursor::new(vec![0, 0, 0, 0]))
            .await
            .unwrap_err();
        assert_eq!(err.quic_error_code(), Some(ERR_INVALID_FRAME));

        // Over-limit length rejected with ERR_LIMIT_EXCEEDED without allocating
        let too_big = ((MAX_CONTROL_FRAME_BYTES as u32) + 1).to_be_bytes().to_vec();
        let err = read_frame::<_, BlobRequest>(&mut std::io::Cursor::new(too_big))
            .await
            .unwrap_err();
        assert_eq!(err.quic_error_code(), Some(ERR_LIMIT_EXCEEDED));

        // Clean EOF at boundary
        let mut pipe_buf = Vec::new();
        pipe_buf.write_all(&[]).await.unwrap();
        let err = read_frame::<_, BlobRequest>(&mut std::io::Cursor::new(pipe_buf))
            .await
            .unwrap_err();
        assert!(matches!(err, FrameError::CleanEof));
    }
}
