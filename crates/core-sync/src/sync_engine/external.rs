//! Messages that come numbered from outside the home network: the queue of the relay.
//!
//! The relay is one more origin of the history, the same in every device. So whoever gets a message
//! from it and later meets another device at home finds that both have the same one.

use core_storage::{DELETED_MARK, MAX_LIST_MESSAGES_LIMIT};

use super::*;

/// One message of an outside origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalMessage {
    pub origin: DeviceId,
    pub seq: u64,
    pub msg_id: [u8; 16],
    pub created_at_ms: u64,
    pub content: ExternalContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalContent {
    Text(String),
    File {
        name: String,
        caption: Option<String>,
        bytes: Vec<u8>,
    },
    /// There was a message here, but not its content any more. Another device may have it.
    Mark,
}

/// How far this device follows an outside origin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalProgress {
    /// It has all the messages up to this one.
    pub have: u64,
    /// The ones among them whose file has not arrived.
    pub without_file: Vec<u64>,
}

impl LocalChatEngine {
    pub async fn external_progress(&self, origin: DeviceId) -> Result<ExternalProgress, SyncError> {
        let storage = Arc::clone(&self.core.storage);
        let transfer = Arc::clone(&self.core.transfer);
        tokio::task::spawn_blocking(move || {
            let mut progress = ExternalProgress::default();
            loop {
                let page =
                    storage.list_messages_by_origin_after(&origin, progress.have, MAX_LIST_MESSAGES_LIMIT)?;
                let Some(last) = page.last() else {
                    return Ok(progress);
                };
                progress.have = last.origin_seq;
                for record in &page {
                    let MessageBody::Attachment(meta) = &record.body else {
                        continue;
                    };
                    // A file that was here and was moved or changed by the person did arrive.
                    let arrived = storage
                        .get_blob(&meta.blake3)?
                        .is_some_and(|b| matches!(b.state, BlobState::Available));
                    if !arrived && !transfer.is_cancelled(&meta.blake3) {
                        progress.without_file.push(record.origin_seq);
                    }
                }
            }
        })
        .await
        .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))?
    }

    /// Save a message of an outside origin, which may have come from another device already. When it
    /// returns, it is in the history and its file in the folder, unless the person deleted them.
    pub async fn ingest_external(&self, message: ExternalMessage) -> Result<(), SyncError> {
        let core = &self.core;
        let ExternalMessage { origin, seq, msg_id, created_at_ms, content } = message;
        if origin == core.device_id || core.trust_store.is_trusted(&origin) {
            return Err(SyncError::InvalidInput("the origin is a device of the network".into()));
        }
        let (body, bytes) = match content {
            ExternalContent::Text(content) => (MessageBody::Text { content }, None),
            ExternalContent::Mark => (MessageBody::Text { content: DELETED_MARK.into() }, None),
            ExternalContent::File { name, caption, bytes } => {
                let hash = *blake3::hash(&bytes).as_bytes();
                let meta = attachment_meta(&name, None, caption, hash, bytes.len() as u64);
                (MessageBody::Attachment(meta.clone()), Some((meta, bytes)))
            }
        };
        let record = MessageRecord { msg_id, origin_device: origin, origin_seq: seq, created_at_ms, body };

        // Held from before the message is known, so that nobody else downloads the file meanwhile.
        // If this fails they still can.
        let _lease = match &bytes {
            Some((meta, _)) => Some(core.transfer.acquire_blob_lock(meta.blake3).await.lock_owned().await),
            None => None,
        };
        match core.ingest_remote_record(origin, &record).await {
            Ok(IngestAction::Inserted | IngestAction::Ignored) => {}
            Ok(IngestAction::GapDetected) => {
                return Err(SyncError::InvalidInput(format!("a message is missing before {seq}")));
            }
            Err((_, why)) => return Err(SyncError::InvalidInput(why)),
        }
        // Without space it is only noted in the log, which is enough for a peer that offers it again.
        let storage = Arc::clone(&core.storage);
        let saved = tokio::task::spawn_blocking(move || storage.get_message_by_origin(origin, seq))
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;
        if saved.is_none() {
            return Err(SyncError::Io(std::io::Error::other("the message could not be saved")));
        }
        let Some((meta, bytes)) = bytes else {
            return Ok(());
        };
        let transfer = Arc::clone(&core.transfer);
        let hash = meta.blake3;
        let saved = tokio::task::spawn_blocking(move || transfer.save_received(&meta, &bytes))
            .await
            .map_err(|e| SyncError::Network(format!("spawn_blocking failed: {e}")))??;
        if saved {
            core.pending_attachments.lock().await.remove(&hash);
            core.announce_blob_available(hash).await;
        }
        Ok(())
    }
}
