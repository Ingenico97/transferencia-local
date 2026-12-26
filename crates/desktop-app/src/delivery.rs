//! What to say under a message of ours about its way to the other devices.

use std::collections::{HashMap, HashSet};

use core_storage::{ChatMeta, DeviceId, MessageBody, MessageRecord};
use core_sync::PeerInfo;

type Hash = [u8; 32];

/// How long "Enviando…" is believable with someone connected.
const SENDING_MS: u64 = 15_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Delivery {
    /// Nothing worth saying: not ours, no paired devices, or from before deliveries were recorded.
    Unknown,
    Sending,
    /// Bytes going out right now.
    Uploading { sent: u64, total: u64 },
    /// Nobody is connected.
    Waiting,
    /// Someone is connected but has not confirmed it.
    Unconfirmed,
    Interrupted,
    Cancelled,
    /// Some devices have it: how many, of how many.
    Partly(usize, usize),
    Delivered,
}

impl Delivery {
    pub fn label(&self) -> Option<String> {
        Some(match self {
            Self::Unknown | Self::Uploading { .. } => return None,
            Self::Sending => "Enviando…".into(),
            Self::Waiting => "Pendiente, sin conexión".into(),
            Self::Unconfirmed => "Sin confirmar".into(),
            Self::Interrupted => "Envío interrumpido".into(),
            Self::Cancelled => "Envío cancelado".into(),
            Self::Partly(n, total) => format!("Entregado a {n} de {total}"),
            Self::Delivered => "Entregado".into(),
        })
    }

    pub fn can_retry(&self) -> bool {
        matches!(
            self,
            Self::Waiting | Self::Unconfirmed | Self::Interrupted | Self::Cancelled
        )
    }

    pub fn is_problem(&self) -> bool {
        matches!(self, Self::Interrupted | Self::Cancelled)
    }
}

pub struct DeliveryInfo<'a> {
    pub local_id: DeviceId,
    pub meta: &'a ChatMeta,
    pub peers: &'a [PeerInfo],
    pub uploads: &'a HashMap<(Hash, DeviceId), (u64, u64)>,
    pub interrupted: &'a HashSet<Hash>,
    pub now_ms: u64,
}

impl DeliveryInfo<'_> {
    pub fn of(&self, record: &MessageRecord) -> Delivery {
        if record.origin_device != self.local_id || self.peers.is_empty() {
            return Delivery::Unknown;
        }
        let file = match &record.body {
            MessageBody::Attachment(meta) => Some(meta.blake3),
            MessageBody::Text { .. } => None,
        };
        if let Some(hash) = file {
            // With several devices, the one furthest behind.
            let slowest = self
                .uploads
                .iter()
                .filter(|((h, _), _)| *h == hash)
                .map(|(_, progress)| *progress)
                .min_by_key(|(sent, total)| {
                    u128::from(*sent) * u128::from(u64::MAX) / u128::from((*total).max(1))
                });
            if let Some((sent, total)) = slowest {
                return Delivery::Uploading { sent, total };
            }
            if self.meta.cancelled.contains(&hash) {
                return Delivery::Cancelled;
            }
        }
        if record.created_at_ms < self.meta.tracking_since_ms {
            return Delivery::Unknown;
        }
        let has_it = |peer: &&PeerInfo| {
            let id = peer.device_id;
            self.meta.acks.get(&id).is_some_and(|seq| *seq >= record.origin_seq)
                && file.is_none_or(|h| self.meta.receipts.get(&h).is_some_and(|r| r.contains(&id)))
        };
        // Whoever was ordered to delete it is not expected to have it.
        let peers: Vec<&PeerInfo> = self
            .peers
            .iter()
            .filter(|p| {
                !self.meta.deletions.iter().any(|d| {
                    d.order.msg_id == record.msg_id && d.order.scope.includes(&p.device_id)
                })
            })
            .collect();
        if peers.is_empty() {
            return Delivery::Unknown;
        }
        let total = peers.len();
        let done = peers.iter().copied().filter(has_it).count();
        if done == total {
            return Delivery::Delivered;
        }
        if file.is_some_and(|h| self.interrupted.contains(&h)) {
            return Delivery::Interrupted;
        }
        if done > 0 {
            return Delivery::Partly(done, total);
        }
        if !peers.iter().any(|p| p.online) {
            return Delivery::Waiting;
        }
        if self.now_ms.saturating_sub(record.created_at_ms) < SENDING_MS {
            Delivery::Sending
        } else {
            Delivery::Unconfirmed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_storage::{AttachmentMeta, DeletionOrder, DeletionScope, DeletionStatus};
    use std::collections::BTreeSet;

    const ME: DeviceId = [1; 16];
    const HASH: Hash = [7; 32];

    fn peer(id: u8, online: bool) -> PeerInfo {
        PeerInfo {
            device_id: [id; 16],
            display_name: String::new(),
            device_name: String::new(),
            cert_sha256: [0; 32],
            online,
            last_addr: None,
            paired_at_ms: 0,
        }
    }

    fn record(seq: u64, file: bool) -> MessageRecord {
        let body = if file {
            MessageBody::Attachment(AttachmentMeta {
                original_name: "a".into(),
                sanitized_name: "a".into(),
                size_bytes: 1,
                mime_type: String::new(),
                blake3: HASH,
                caption: None,
            })
        } else {
            MessageBody::Text { content: "x".into() }
        };
        MessageRecord {
            msg_id: [0; 16],
            origin_device: ME,
            origin_seq: seq,
            created_at_ms: 100_000,
            body,
        }
    }

    #[test]
    fn follows_a_message_and_a_file() {
        let mut meta = ChatMeta::default();
        let mut uploads = HashMap::new();
        let mut interrupted = HashSet::new();
        let mut peers = vec![peer(2, false), peer(3, false)];
        macro_rules! state {
            ($file:expr, $now:expr) => {
                DeliveryInfo {
                    local_id: ME,
                    meta: &meta,
                    peers: &peers,
                    uploads: &uploads,
                    interrupted: &interrupted,
                    now_ms: $now,
                }
                .of(&record(5, $file))
            };
        }
        assert_eq!(state!(false, 100_001), Delivery::Waiting);
        peers[0].online = true;
        assert_eq!(state!(false, 100_001), Delivery::Sending);
        assert_eq!(state!(false, 200_000), Delivery::Unconfirmed);
        meta.acks.insert([2; 16], 5);
        assert_eq!(state!(false, 200_000), Delivery::Partly(1, 2));
        assert_eq!(state!(true, 200_000), Delivery::Unconfirmed, "the file is still missing");
        meta.acks.insert([3; 16], 9);
        assert_eq!(state!(false, 200_000), Delivery::Delivered);

        uploads.insert((HASH, [2; 16]), (90, 100));
        uploads.insert((HASH, [3; 16]), (10, 100));
        assert_eq!(state!(true, 200_000), Delivery::Uploading { sent: 10, total: 100 });
        uploads.clear();
        interrupted.insert(HASH);
        assert_eq!(state!(true, 200_000), Delivery::Interrupted);
        meta.receipts.insert(HASH, BTreeSet::from([[2; 16], [3; 16]]));
        assert_eq!(state!(true, 200_000), Delivery::Delivered);
        // One of them was ordered to delete it: only the other one counts.
        meta.receipts.clear();
        interrupted.clear();
        meta.acks.remove(&[2; 16]);
        meta.deletions = vec![DeletionStatus {
            order: DeletionOrder {
                order_id: [0; 16],
                issuer: ME,
                created_at_ms: 1,
                msg_id: [0; 16],
                scope: DeletionScope::Devices(vec![[2; 16]]),
                delete_files: false,
                was_attachment: false,
                message_at_ms: 1,
            },
            devices: vec![],
            dismissed: false,
        }];
        assert_eq!(state!(false, 200_000), Delivery::Delivered);
        meta.cancelled.insert(HASH);
        assert_eq!(state!(true, 200_000), Delivery::Cancelled);

        meta.tracking_since_ms = 150_000;
        assert_eq!(state!(false, 200_000), Delivery::Unknown);
        peers.clear();
        assert_eq!(state!(false, 200_000), Delivery::Unknown);
    }
}
