use std::collections::BTreeMap;
use std::fs;
use std::ops::Bound;
use std::path::Path;

use rand::rngs::OsRng;
use rand::RngCore;
use redb::{Database, ReadableTable, ReadableTableMetadata, TableDefinition};
use uuid::{NoContext, Timestamp, Uuid};

use crate::deletions;
use crate::error::StorageError;
use crate::sanitizer::{
    received_mime_type, sanitize_display_name, sanitize_filename, sanitize_mime_type, truncate_utf8,
};
use crate::types::{
    decode_postcard_exact, encode_postcard, now_unix_ms, uuidv7_timestamp_ms, AttachmentMeta,
    BlobState, ChatMeta, DeviceId, InsertOutcome, LocalBlobEntry, LocalIdentity, MessageBody, MessageRecord,
    TrustedPeer, DB_SCHEMA_VERSION, MAX_CAPTION_BYTES, MAX_CERT_DER_BYTES, MAX_DISPLAY_NAME_BYTES,
    MAX_FILENAME_BYTES, MAX_FILE_SIZE_BYTES, MAX_HLC_AHEAD_MS, MAX_LIST_MESSAGES_LIMIT, MAX_MIME_TYPE_BYTES,
    MAX_ORIGINAL_NAME_BYTES, MAX_TEXT_MESSAGE_BYTES, MAX_TRUSTED_PEERS, MAX_UUID_V7_MS,
};

const META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
pub(crate) const TRUSTED_PEERS_TABLE: TableDefinition<DeviceId, &[u8]> = TableDefinition::new("trusted_peers");
pub(crate) const REVOKED_PEERS_TABLE: TableDefinition<DeviceId, u64> = TableDefinition::new("revoked_peers");
pub(crate) const MESSAGES_TABLE: TableDefinition<[u8; 16], &[u8]> = TableDefinition::new("messages");
const ORIGIN_INDEX_TABLE: TableDefinition<(DeviceId, u64), [u8; 16]> =
    TableDefinition::new("origin_index");
const VERSION_VECTOR_TABLE: TableDefinition<DeviceId, u64> = TableDefinition::new("version_vector");
pub(crate) const BLOBS_TABLE: TableDefinition<[u8; 32], &[u8]> = TableDefinition::new("blobs");
// Tablas agregadas en la v0.3.0. Se crean al abrir una base anterior y la v0.2.0 las ignora, así
// que no cambian `DB_SCHEMA_VERSION`.
const PEER_ACKS_TABLE: TableDefinition<DeviceId, u64> = TableDefinition::new("peer_acks");
pub(crate) const BLOB_RECEIPTS_TABLE: TableDefinition<([u8; 32], DeviceId), ()> =
    TableDefinition::new("blob_receipts");
pub(crate) const CANCELLED_BLOBS_TABLE: TableDefinition<[u8; 32], ()> = TableDefinition::new("cancelled_blobs");
const NICKNAMES_TABLE: TableDefinition<DeviceId, &str> = TableDefinition::new("nicknames");

const META_KEY_SCHEMA_VERSION: &str = "db_schema_version";
const META_KEY_DEVICE_ID: &str = "device_id";
const META_KEY_DISPLAY_NAME: &str = "display_name";
const META_KEY_IDENTITY_KEY_PKCS8: &str = "identity_key_pkcs8";
const META_KEY_IDENTITY_CERT_DER: &str = "identity_cert_der";
const META_KEY_LAST_HLC_MS: &str = "last_hlc_ms";
const META_KEY_TRACKING_SINCE_MS: &str = "tracking_since_ms";

/// Almacenamiento local síncrono ACID sobre `redb`.
pub struct Storage {
    pub(crate) db: Database,
}

impl Storage {
    /// Abre o crea la base `redb` en `db_path`, inicializa tablas y valida `DB_SCHEMA_VERSION`.
    pub fn open(db_path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let db = Database::create(db_path)?;

        let write_txn = db.begin_write()?;
        {
            let mut meta = write_txn.open_table(META_TABLE)?;
            let _ = write_txn.open_table(TRUSTED_PEERS_TABLE)?;
            let _ = write_txn.open_table(REVOKED_PEERS_TABLE)?;
            let _ = write_txn.open_table(MESSAGES_TABLE)?;
            let _ = write_txn.open_table(ORIGIN_INDEX_TABLE)?;
            let _ = write_txn.open_table(VERSION_VECTOR_TABLE)?;
            let _ = write_txn.open_table(BLOBS_TABLE)?;
            let _ = write_txn.open_table(PEER_ACKS_TABLE)?;
            let _ = write_txn.open_table(BLOB_RECEIPTS_TABLE)?;
            let _ = write_txn.open_table(CANCELLED_BLOBS_TABLE)?;
            let _ = write_txn.open_table(NICKNAMES_TABLE)?;
            // Agregadas en la v0.5.0, con la misma regla.
            deletions::create_tables(&write_txn)?;

            let existing_version = meta.get(META_KEY_SCHEMA_VERSION)?.map(|v| v.value().to_vec());
            match existing_version {
                Some(bytes) => {
                    let arr: [u8; 4] = bytes.try_into().map_err(|_| {
                        StorageError::Codec("invalid db_schema_version byte length".into())
                    })?;
                    let found = u32::from_le_bytes(arr);
                    if found != DB_SCHEMA_VERSION {
                        return Err(StorageError::SchemaMismatch {
                            found,
                            expected: DB_SCHEMA_VERSION,
                        });
                    }
                }
                None => {
                    meta.insert(
                        META_KEY_SCHEMA_VERSION,
                        DB_SCHEMA_VERSION.to_le_bytes().as_slice(),
                    )?;
                }
            }
            if meta.get(META_KEY_TRACKING_SINCE_MS)?.is_none() {
                meta.insert(
                    META_KEY_TRACKING_SINCE_MS,
                    now_unix_ms().to_le_bytes().as_slice(),
                )?;
            }
        }
        write_txn.commit()?;

        Ok(Self { db })
    }

    /// Obtiene o inicializa la identidad local (`device_id` UUIDv4 aleatorio y `display_name` saneado).
    /// Las credenciales criptográficas (`identity_key_pkcs8`, `identity_cert_der`) se almacenan vía
    /// [`Storage::store_identity_credentials`].
    pub fn get_or_init_identity(
        &self,
        default_display_name: &str,
    ) -> Result<LocalIdentity, StorageError> {
        let write_txn = self.db.begin_write()?;
        let identity = {
            let mut meta = write_txn.open_table(META_TABLE)?;

            let device_id = ensure_device_id(&mut meta)?;

            let existing_name = meta
                .get(META_KEY_DISPLAY_NAME)?
                .map(|v| v.value().to_vec());
            let display_name = match existing_name {
                Some(bytes) => String::from_utf8(bytes)
                    .map_err(|e| StorageError::Codec(format!("invalid display_name utf8: {e}")))?,
                None => {
                    let sanitized = sanitize_display_name(default_display_name);
                    meta.insert(META_KEY_DISPLAY_NAME, sanitized.as_bytes())?;
                    sanitized
                }
            };

            let identity_key_pkcs8 = meta
                .get(META_KEY_IDENTITY_KEY_PKCS8)?
                .map(|v| v.value().to_vec());
            let identity_cert_der = meta
                .get(META_KEY_IDENTITY_CERT_DER)?
                .map(|v| v.value().to_vec());

            LocalIdentity {
                device_id,
                display_name,
                identity_key_pkcs8,
                identity_cert_der,
            }
        };
        write_txn.commit()?;

        Ok(identity)
    }

    /// Identificador de este equipo, que ya debe existir.
    pub fn device_id(&self) -> Result<DeviceId, StorageError> {
        let read_txn = self.db.begin_read()?;
        let meta = read_txn.open_table(META_TABLE)?;
        let id = meta.get(META_KEY_DEVICE_ID)?.ok_or(StorageError::NotFound)?;
        id.value()
            .try_into()
            .map_err(|_| StorageError::Codec("invalid device_id length in meta".into()))
    }

    /// Persiste la clave privada Ed25519 (PKCS#8 DER) y el certificado X.509 DER locales en `meta`.
    pub fn store_identity_credentials(
        &self,
        key_pkcs8: &[u8],
        cert_der: &[u8],
    ) -> Result<(), StorageError> {
        if key_pkcs8.is_empty() {
            return Err(StorageError::InvalidInput(
                "identity_key_pkcs8 cannot be empty".into(),
            ));
        }
        if cert_der.is_empty() {
            return Err(StorageError::InvalidInput(
                "identity_cert_der cannot be empty".into(),
            ));
        }
        if cert_der.len() > MAX_CERT_DER_BYTES {
            return Err(StorageError::LimitExceeded("cert_der"));
        }

        let write_txn = self.db.begin_write()?;
        {
            let mut meta = write_txn.open_table(META_TABLE)?;
            meta.insert(META_KEY_IDENTITY_KEY_PKCS8, key_pkcs8)?;
            meta.insert(META_KEY_IDENTITY_CERT_DER, cert_der)?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Actualiza y sanea el `display_name` local en `meta`.
    pub fn set_display_name(&self, display_name: &str) -> Result<String, StorageError> {
        let sanitized = sanitize_display_name(display_name);
        let write_txn = self.db.begin_write()?;
        {
            let mut meta = write_txn.open_table(META_TABLE)?;
            meta.insert(META_KEY_DISPLAY_NAME, sanitized.as_bytes())?;
        }
        write_txn.commit()?;
        Ok(sanitized)
    }

    /// Inserta un mensaje creado localmente asignando `msg_id` UUIDv7 (con reloj lógico híbrido HLC)
    /// y la siguiente secuencia monótona para el `device_id` local.
    pub fn insert_local_message(&self, body: MessageBody) -> Result<MessageRecord, StorageError> {
        let normalized_body = validate_and_normalize_local_body(body)?;

        let write_txn = self.db.begin_write()?;
        let record = {
            let mut meta = write_txn.open_table(META_TABLE)?;
            let mut messages = write_txn.open_table(MESSAGES_TABLE)?;
            let mut origin_index = write_txn.open_table(ORIGIN_INDEX_TABLE)?;
            let mut version_vector = write_txn.open_table(VERSION_VECTOR_TABLE)?;

            let origin_device = ensure_device_id(&mut meta)?;
            let current_seq = version_vector
                .get(&origin_device)?
                .map(|v| v.value())
                .unwrap_or(0);
            let origin_seq = current_seq
                .checked_add(1)
                .ok_or(StorageError::LimitExceeded("origin_seq"))?;

            // El reloj lógico (HLC) solo ordena: va dentro de `msg_id` y puede adelantarse para que
            // una respuesta quede después de lo que responde. La fecha visible (`created_at_ms`)
            // es siempre la del reloj local, aunque otro equipo tenga el suyo adelantado.
            let wall_ms = now_unix_ms().min(MAX_UUID_V7_MS);
            let prev_hlc_ms = match read_last_hlc_ms(&meta)? {
                prev if prev > max_trusted_hlc_ms(wall_ms) => 0,
                prev => prev,
            };
            let hlc_ms = if prev_hlc_ms == 0 {
                wall_ms
            } else {
                wall_ms.max(prev_hlc_ms.saturating_add(1)).min(MAX_UUID_V7_MS)
            };

            let mut msg_id = build_uuid_v7(hlc_ms);
            // Guardia defensiva contra colisión fortuita de UUIDv7.
            while messages.get(&msg_id)?.is_some() {
                msg_id = build_uuid_v7(hlc_ms);
            }

            let record = MessageRecord {
                msg_id,
                origin_device,
                origin_seq,
                created_at_ms: wall_ms,
                body: normalized_body,
            };
            let encoded = encode_postcard(&record)?;

            messages.insert(&record.msg_id, encoded.as_slice())?;
            origin_index.insert(&(origin_device, origin_seq), &record.msg_id)?;
            version_vector.insert(&origin_device, &origin_seq)?;
            meta.insert(META_KEY_LAST_HLC_MS, hlc_ms.to_le_bytes().as_slice())?;

            record
        };
        write_txn.commit()?;

        Ok(record)
    }

    /// Inserta un mensaje recibido desde un par validando revocación, duplicados, conflictos de
    /// secuencia, huecos contiguos y re-saneamiento local de adjuntos.
    pub fn insert_remote_message(
        &self,
        record: &MessageRecord,
    ) -> Result<InsertOutcome, StorageError> {
        if record.origin_seq == 0 {
            return Err(StorageError::InvalidInput(
                "origin_seq must be >= 1".into(),
            ));
        }

        let normalized_body = validate_and_normalize_remote_body(&record.body)?;
        let normalized_record = MessageRecord {
            msg_id: record.msg_id,
            origin_device: record.origin_device,
            origin_seq: record.origin_seq,
            created_at_ms: record.created_at_ms,
            body: normalized_body,
        };

        let write_txn = self.db.begin_write()?;
        let outcome = 'done: {
            let mut meta = write_txn.open_table(META_TABLE)?;
            let revoked_peers = write_txn.open_table(REVOKED_PEERS_TABLE)?;
            let mut messages = write_txn.open_table(MESSAGES_TABLE)?;
            let mut origin_index = write_txn.open_table(ORIGIN_INDEX_TABLE)?;
            let mut version_vector = write_txn.open_table(VERSION_VECTOR_TABLE)?;

            if revoked_peers.get(&normalized_record.origin_device)?.is_some() {
                return Ok(InsertOutcome::OriginRevoked);
            }

            let current_seq = version_vector
                .get(&normalized_record.origin_device)?
                .map(|v| v.value())
                .unwrap_or(0);

            if let Some(local_id_guard) = meta.get(META_KEY_DEVICE_ID)? {
                let local_device_id: DeviceId = local_id_guard
                    .value()
                    .try_into()
                    .map_err(|_| StorageError::Codec("invalid device_id length in meta".into()))?;
                if normalized_record.origin_device == local_device_id
                    && normalized_record.origin_seq > current_seq
                {
                    return Err(StorageError::InvalidInput(
                        "cannot accept remote message with future local origin_seq".into(),
                    ));
                }
            }

            if normalized_record.origin_seq <= current_seq {
                let existing_msg_id = origin_index
                    .get(&(normalized_record.origin_device, normalized_record.origin_seq))?
                    .map(|v| v.value());
                let Some(existing_msg_id) = existing_msg_id else {
                    return Err(StorageError::SequenceConflict {
                        origin: normalized_record.origin_device,
                        seq: normalized_record.origin_seq,
                    });
                };

                let existing_bytes = messages
                    .get(&existing_msg_id)?
                    .ok_or(StorageError::SequenceConflict {
                        origin: normalized_record.origin_device,
                        seq: normalized_record.origin_seq,
                    })?
                    .value()
                    .to_vec();
                let existing_record: MessageRecord = decode_postcard_exact(&existing_bytes)?;

                // Otro equipo puede haber borrado lo que aquí se conserva, o al revés: cada uno
                // mantiene lo suyo.
                let same_slot = existing_record.msg_id == normalized_record.msg_id
                    && (existing_record.is_deleted() || normalized_record.is_deleted());
                // Salvo que aquí solo hubiera llegado la marca: entonces este es el original.
                if same_slot
                    && !normalized_record.is_deleted()
                    && existing_record.created_at_ms == normalized_record.created_at_ms
                    && deletions::take_missing(&write_txn, &existing_msg_id)?
                {
                    messages.insert(
                        &existing_msg_id,
                        encode_postcard(&normalized_record)?.as_slice(),
                    )?;
                    break 'done InsertOutcome::Recovered;
                }
                if existing_record == normalized_record || same_slot {
                    return Ok(InsertOutcome::Duplicate);
                }
                return Err(StorageError::SequenceConflict {
                    origin: normalized_record.origin_device,
                    seq: normalized_record.origin_seq,
                });
            }

            let expected_seq = current_seq
                .checked_add(1)
                .ok_or(StorageError::LimitExceeded("origin_seq"))?;
            if normalized_record.origin_seq != expected_seq {
                return Ok(InsertOutcome::GapDetected { expected_seq });
            }

            // Nunca sobrescribir un msg_id existente de otro mensaje (log append-only).
            if messages.get(&normalized_record.msg_id)?.is_some() {
                return Err(StorageError::SequenceConflict {
                    origin: normalized_record.origin_device,
                    seq: normalized_record.origin_seq,
                });
            }

            // La orden de borrarlo puede haber llegado antes que él.
            let ordered = match meta.get(META_KEY_DEVICE_ID)? {
                Some(id) => match DeviceId::try_from(id.value()) {
                    Ok(me) => deletions::is_ordered(&write_txn, &normalized_record.msg_id, &me)?,
                    Err(_) => false,
                },
                None => false,
            };
            let stored = if ordered {
                deletions::deleted_mark(&normalized_record)
            } else {
                normalized_record.clone()
            };
            if normalized_record.is_deleted() && !ordered {
                deletions::note_missing(&write_txn, &normalized_record.msg_id)?;
            }
            let encoded = encode_postcard(&stored)?;
            messages.insert(&normalized_record.msg_id, encoded.as_slice())?;
            origin_index.insert(
                &(normalized_record.origin_device, normalized_record.origin_seq),
                &normalized_record.msg_id,
            )?;
            version_vector.insert(
                &normalized_record.origin_device,
                &normalized_record.origin_seq,
            )?;

            let prev_hlc_ms = read_last_hlc_ms(&meta)?;
            let remote_ms = uuidv7_timestamp_ms(&normalized_record.msg_id)
                .max(normalized_record.created_at_ms.min(MAX_UUID_V7_MS))
                .min(MAX_UUID_V7_MS);
            // Marcas absurdamente futuras se guardan en el historial, pero no arrastran el reloj.
            if remote_ms > prev_hlc_ms && remote_ms <= max_trusted_hlc_ms(now_unix_ms()) {
                meta.insert(META_KEY_LAST_HLC_MS, remote_ms.to_le_bytes().as_slice())?;
            }

            InsertOutcome::Inserted
        };
        write_txn.commit()?;

        Ok(outcome)
    }

    /// Lista hasta `limit` mensajes (acotado a `1..=200`) estrictamente anteriores a `before_msg_id`,
    /// en orden cronológico ascendente y sin los borrados. Si `before_msg_id` no existe, devuelve lista vacía.
    pub fn list_messages(
        &self,
        before_msg_id: Option<[u8; 16]>,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        let clamped_limit = limit.clamp(1, MAX_LIST_MESSAGES_LIMIT);
        let read_txn = self.db.begin_read()?;
        let messages = read_txn.open_table(MESSAGES_TABLE)?;

        let mut records = Vec::with_capacity(clamped_limit);

        match before_msg_id {
            None => {
                collect_visible(messages.iter()?.rev(), clamped_limit, &mut records)?;
            }
            Some(cursor) => {
                if messages.get(&cursor)?.is_none() {
                    return Ok(Vec::new());
                }
                collect_visible(messages.range(..cursor)?.rev(), clamped_limit, &mut records)?;
            }
        }

        records.reverse();
        Ok(records)
    }

    /// Lista hasta `limit` mensajes (acotado a `1..=200`) estrictamente posteriores a `after_msg_id`,
    /// en orden cronológico ascendente y sin los borrados; con `None`, desde el primero. Si
    /// `after_msg_id` no existe devuelve `NotFound`: una lista vacía parecería «no hay novedades».
    ///
    /// Un mensaje escrito sin conexión llega con un `msg_id` anterior a otros ya leídos. Para no
    /// perder ninguno hay que usar [`Self::list_messages_by_origin_after`].
    pub fn list_messages_after(
        &self,
        after_msg_id: Option<[u8; 16]>,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        let clamped_limit = limit.clamp(1, MAX_LIST_MESSAGES_LIMIT);
        let read_txn = self.db.begin_read()?;
        let messages = read_txn.open_table(MESSAGES_TABLE)?;

        let mut records = Vec::with_capacity(clamped_limit);
        match after_msg_id {
            None => collect_visible(messages.iter()?, clamped_limit, &mut records)?,
            Some(cursor) => {
                if messages.get(&cursor)?.is_none() {
                    return Err(StorageError::NotFound);
                }
                let later = (Bound::Excluded(cursor), Bound::Unbounded);
                collect_visible(messages.range::<[u8; 16]>(later)?, clamped_limit, &mut records)?;
            }
        }
        Ok(records)
    }

    /// Lista hasta `limit` mensajes (acotado a `1..=200`) escritos en `origin` con secuencia mayor
    /// que `after_origin_seq`, en orden de secuencia. Las secuencias de un equipo llegan siempre sin
    /// huecos, así que avanzar con la última recibida no pierde ni repite mensajes. Incluye los
    /// borrados (ver [`MessageRecord::is_deleted`]) para que quien consulta también avance sobre ellos.
    pub fn list_messages_by_origin_after(
        &self,
        origin: &DeviceId,
        after_origin_seq: u64,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        let clamped_limit = limit.clamp(1, MAX_LIST_MESSAGES_LIMIT);
        let Some(first) = after_origin_seq.checked_add(1) else {
            return Ok(Vec::new());
        };
        let read_txn = self.db.begin_read()?;
        let origin_index = read_txn.open_table(ORIGIN_INDEX_TABLE)?;
        let messages = read_txn.open_table(MESSAGES_TABLE)?;

        let mut records = Vec::new();
        for entry in origin_index
            .range((*origin, first)..=(*origin, u64::MAX))?
            .take(clamped_limit)
        {
            let (_, msg_id) = entry?;
            let raw = messages.get(&msg_id.value())?.ok_or(StorageError::NotFound)?;
            records.push(decode_postcard_exact(raw.value())?);
        }
        Ok(records)
    }

    /// Borra el contenido de un mensaje en este equipo y deja [`crate::DELETED_MARK`] en su lugar, que es
    /// lo que recibirá quien se sincronice después. Devuelve el mensaje que había, o `None` si no
    /// existe o ya estaba borrado. Si era el último que usaba un archivo, también olvida dónde está
    /// ese archivo (sin tocar el archivo) y el segundo valor es la entrada olvidada.
    #[allow(clippy::type_complexity)]
    pub fn delete_message(
        &self,
        msg_id: &[u8; 16],
    ) -> Result<Option<(MessageRecord, Option<LocalBlobEntry>)>, StorageError> {
        let write_txn = self.db.begin_write()?;
        let _ = deletions::take_missing(&write_txn, msg_id)?;
        let Some(erased) = deletions::erase(&write_txn, &[*msg_id])?.pop().flatten() else {
            return Ok(None);
        };
        write_txn.commit()?;
        Ok(Some((erased.record, erased.blob)))
    }

    /// Anota que `peer` ya tiene los mensajes propios hasta `seq`. `true` si es una novedad.
    pub fn record_peer_ack(&self, peer: DeviceId, seq: u64) -> Result<bool, StorageError> {
        {
            let read_txn = self.db.begin_read()?;
            let known = read_txn.open_table(PEER_ACKS_TABLE)?.get(&peer)?.map(|v| v.value());
            if known.unwrap_or(0) >= seq {
                return Ok(false);
            }
        }
        let write_txn = self.db.begin_write()?;
        write_txn.open_table(PEER_ACKS_TABLE)?.insert(&peer, &seq)?;
        write_txn.commit()?;
        Ok(true)
    }

    /// Anota que `peer` tiene completo el archivo. `true` si es una novedad.
    pub fn record_blob_receipt(
        &self,
        blake3: [u8; 32],
        peer: DeviceId,
    ) -> Result<bool, StorageError> {
        let write_txn = self.db.begin_write()?;
        let new = write_txn
            .open_table(BLOB_RECEIPTS_TABLE)?
            .insert(&(blake3, peer), &())?
            .is_none();
        write_txn.commit()?;
        Ok(new)
    }

    /// Marca varios archivos como cancelados en este equipo.
    pub fn cancel_blobs(&self, hashes: &[[u8; 32]]) -> Result<(), StorageError> {
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(CANCELLED_BLOBS_TABLE)?;
            for hash in hashes {
                table.insert(hash, &())?;
            }
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Marca o desmarca un archivo como cancelado en este equipo. `true` si cambió.
    pub fn set_blob_cancelled(
        &self,
        blake3: [u8; 32],
        cancelled: bool,
    ) -> Result<bool, StorageError> {
        let write_txn = self.db.begin_write()?;
        let changed = {
            let mut table = write_txn.open_table(CANCELLED_BLOBS_TABLE)?;
            let was = if cancelled {
                table.insert(&blake3, &())?.is_some()
            } else {
                table.remove(&blake3)?.is_some()
            };
            was != cancelled
        };
        write_txn.commit()?;
        Ok(changed)
    }

    /// Pone un nombre propio de este equipo a `id`; vacío lo quita.
    pub fn set_nickname(&self, id: DeviceId, name: &str) -> Result<(), StorageError> {
        let write_txn = self.db.begin_write()?;
        {
            let mut table = write_txn.open_table(NICKNAMES_TABLE)?;
            if name.trim().is_empty() {
                table.remove(&id)?;
            } else {
                table.insert(&id, sanitize_display_name(name).as_str())?;
            }
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Apodos, entregas, cancelaciones y borrados guardados en este equipo.
    pub fn chat_meta(&self) -> Result<ChatMeta, StorageError> {
        let mut out = ChatMeta {
            deletions: self.deletion_statuses()?,
            received: self.received_files()?,
            protocols: self.peer_protocols()?,
            ..Default::default()
        };
        let read_txn = self.db.begin_read()?;
        for item in read_txn.open_table(PEER_ACKS_TABLE)?.iter()? {
            let (k, v) = item?;
            out.acks.insert(k.value(), v.value());
        }
        for item in read_txn.open_table(BLOB_RECEIPTS_TABLE)?.iter()? {
            let (k, _) = item?;
            let (blake3, peer) = k.value();
            out.receipts
                .entry(blake3)
                .or_default()
                .insert(peer);
        }
        for item in read_txn.open_table(CANCELLED_BLOBS_TABLE)?.iter()? {
            out.cancelled.insert(item?.0.value());
        }
        for item in read_txn.open_table(NICKNAMES_TABLE)?.iter()? {
            let (k, v) = item?;
            out.nicknames.insert(k.value(), v.value().to_string());
        }
        let meta = read_txn.open_table(META_TABLE)?;
        if let Some(v) = meta.get(META_KEY_TRACKING_SINCE_MS)? {
            out.tracking_since_ms = v
                .value()
                .try_into()
                .map(u64::from_le_bytes)
                .map_err(|_| StorageError::Codec("invalid tracking_since_ms length".into()))?;
        }
        Ok(out)
    }

    /// Recupera un mensaje por su `msg_id`.
    pub fn get_message(&self, msg_id: &[u8; 16]) -> Result<Option<MessageRecord>, StorageError> {
        let read_txn = self.db.begin_read()?;
        let messages = read_txn.open_table(MESSAGES_TABLE)?;
        match messages.get(msg_id)? {
            Some(val) => Ok(Some(decode_postcard_exact(val.value())?)),
            None => Ok(None),
        }
    }

    /// Recupera un mensaje por `(origin_device, origin_seq)`.
    pub fn get_message_by_origin(
        &self,
        origin: DeviceId,
        seq: u64,
    ) -> Result<Option<MessageRecord>, StorageError> {
        let read_txn = self.db.begin_read()?;
        let origin_index = read_txn.open_table(ORIGIN_INDEX_TABLE)?;
        let messages = read_txn.open_table(MESSAGES_TABLE)?;
        let Some(msg_id_guard) = origin_index.get(&(origin, seq))? else {
            return Ok(None);
        };
        let msg_id = msg_id_guard.value();
        match messages.get(&msg_id)? {
            Some(val) => Ok(Some(decode_postcard_exact(val.value())?)),
            None => Ok(None),
        }
    }

    /// Busca el primer metadato de adjunto en el historial que coincida con `blake3`.
    pub fn find_attachment_by_blake3(
        &self,
        blake3: &[u8; 32],
    ) -> Result<Option<AttachmentMeta>, StorageError> {
        let read_txn = self.db.begin_read()?;
        let messages = read_txn.open_table(MESSAGES_TABLE)?;
        for item in messages.iter()? {
            let (_, val) = item?;
            let record: MessageRecord = decode_postcard_exact(val.value())?;
            if let MessageBody::Attachment(meta) = record.body {
                if &meta.blake3 == blake3 {
                    return Ok(Some(meta));
                }
            }
        }
        Ok(None)
    }

    /// Devuelve el siguiente lote delta de mensajes faltantes respecto a `remote_vv`, en orden
    /// ascendente por `origin_seq`, acotado tanto por `max_count` como por presupuesto `max_bytes`.
    /// Retorna `(mensajes, has_more)`.
    pub fn delta_after(
        &self,
        remote_vv: &BTreeMap<DeviceId, u64>,
        max_bytes: usize,
        max_count: usize,
    ) -> Result<(Vec<MessageRecord>, bool), StorageError> {
        let read_txn = self.db.begin_read()?;
        let version_vector = read_txn.open_table(VERSION_VECTOR_TABLE)?;
        let origin_index = read_txn.open_table(ORIGIN_INDEX_TABLE)?;
        let messages = read_txn.open_table(MESSAGES_TABLE)?;

        let mut batch = Vec::new();
        let mut used_bytes: usize = 0;
        let mut has_more = false;

        'outer: for vv_entry in version_vector.iter()? {
            let (origin_guard, local_max_guard) = vv_entry?;
            let origin = origin_guard.value();
            let local_max = local_max_guard.value();
            let remote_seq = remote_vv.get(&origin).copied().unwrap_or(0);

            if remote_seq >= local_max {
                continue;
            }
            let Some(start_seq) = remote_seq.checked_add(1) else {
                continue;
            };

            for idx_entry in origin_index.range((origin, start_seq)..=(origin, local_max))? {
                let (_, msg_id_guard) = idx_entry?;
                let msg_id = msg_id_guard.value();
                let raw_guard = messages.get(&msg_id)?.ok_or(StorageError::NotFound)?;
                let raw_bytes = raw_guard.value();
                let rec_size = raw_bytes.len();

                if batch.len() >= max_count {
                    has_more = true;
                    break 'outer;
                }
                if used_bytes.saturating_add(rec_size) > max_bytes {
                    if batch.is_empty() {
                        return Err(StorageError::LimitExceeded("delta_max_bytes"));
                    }
                    has_more = true;
                    break 'outer;
                }

                let record: MessageRecord = decode_postcard_exact(raw_bytes)?;
                used_bytes += rec_size;
                batch.push(record);
            }
        }

        Ok((batch, has_more))
    }

    /// Devuelve el vector de versiones local completo (`DeviceId -> max_contiguous_seq`).
    pub fn version_vector(&self) -> Result<BTreeMap<DeviceId, u64>, StorageError> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(VERSION_VECTOR_TABLE)?;
        let mut out = BTreeMap::new();
        for entry in table.iter()? {
            let (k, v) = entry?;
            out.insert(k.value(), v.value());
        }
        Ok(out)
    }

    /// Lista todos los pares confiables almacenados.
    pub fn trusted_peers(&self) -> Result<Vec<TrustedPeer>, StorageError> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(TRUSTED_PEERS_TABLE)?;
        let mut peers = Vec::new();
        for entry in table.iter()? {
            let (_, val) = entry?;
            peers.push(decode_postcard_exact(val.value())?);
        }
        Ok(peers)
    }

    /// Obtiene un par confiable por `device_id`.
    pub fn get_trusted_peer(&self, id: DeviceId) -> Result<Option<TrustedPeer>, StorageError> {
        let read_txn = self.db.begin_read()?;
        let table = read_txn.open_table(TRUSTED_PEERS_TABLE)?;
        match table.get(&id)? {
            Some(val) => Ok(Some(decode_postcard_exact(val.value())?)),
            None => Ok(None),
        }
    }

    /// Inserta o actualiza un par confiable. Permite actualizar un `device_id` existente cuando
    /// `len == MAX_TRUSTED_PEERS`, y retorna `TrustedPeersFull` para un nuevo par sobre el límite.
    pub fn upsert_trusted_peer(&self, peer: &TrustedPeer) -> Result<(), StorageError> {
        self.write_trusted_peer(peer, false)
    }

    /// Confía en `peer` tras un emparejamiento aceptado en ambos equipos. A diferencia de
    /// [`Storage::upsert_trusted_peer`], levanta en la misma transacción una revocación previa.
    /// Devuelve `true` si el equipo estaba revocado.
    pub fn trust_paired_peer(&self, peer: &TrustedPeer) -> Result<bool, StorageError> {
        let was_revoked = self.is_revoked(peer.device_id)?;
        self.write_trusted_peer(peer, true)?;
        Ok(was_revoked)
    }

    fn write_trusted_peer(
        &self,
        peer: &TrustedPeer,
        lift_revocation: bool,
    ) -> Result<(), StorageError> {
        if peer.cert_der.is_empty() {
            return Err(StorageError::InvalidInput(
                "peer cert_der cannot be empty".into(),
            ));
        }
        if peer.cert_der.len() > MAX_CERT_DER_BYTES {
            return Err(StorageError::LimitExceeded("cert_der"));
        }
        if peer.display_name.len() > MAX_DISPLAY_NAME_BYTES {
            return Err(StorageError::LimitExceeded("display_name"));
        }

        let sanitized_peer = TrustedPeer {
            device_id: peer.device_id,
            display_name: sanitize_display_name(&peer.display_name),
            cert_sha256: peer.cert_sha256,
            cert_der: peer.cert_der.clone(),
            last_addr: peer.last_addr.clone(),
            paired_at_ms: peer.paired_at_ms,
        };
        let encoded = encode_postcard(&sanitized_peer)?;

        let write_txn = self.db.begin_write()?;
        {
            let mut revoked = write_txn.open_table(REVOKED_PEERS_TABLE)?;
            if lift_revocation {
                let _ = revoked.remove(&peer.device_id)?;
            } else if revoked.get(&peer.device_id)?.is_some() {
                return Err(StorageError::InvalidInput(
                    "cannot trust a revoked device_id".into(),
                ));
            }

            let mut peers = write_txn.open_table(TRUSTED_PEERS_TABLE)?;
            let exists = peers.get(&peer.device_id)?.is_some();
            if !exists && peers.len()? >= MAX_TRUSTED_PEERS as u64 {
                return Err(StorageError::TrustedPeersFull);
            }
            peers.insert(&peer.device_id, encoded.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Actualiza la última dirección conocida (`ip:port`) de un par confiable como respaldo a mDNS.
    pub fn update_peer_last_addr(&self, id: DeviceId, addr: &str) -> Result<(), StorageError> {
        let trimmed = addr.trim();
        if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(|c| c.is_control()) {
            return Err(StorageError::InvalidInput("invalid peer address".into()));
        }

        let write_txn = self.db.begin_write()?;
        {
            let mut peers = write_txn.open_table(TRUSTED_PEERS_TABLE)?;
            let existing_bytes = peers
                .get(&id)?
                .ok_or(StorageError::NotFound)?
                .value()
                .to_vec();
            let mut peer: TrustedPeer = decode_postcard_exact(&existing_bytes)?;
            peer.last_addr = Some(trimmed.to_string());
            let encoded = encode_postcard(&peer)?;
            peers.insert(&id, encoded.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Revoca un par moviéndolo de `trusted_peers` a `revoked_peers`, conservando `messages` y
    /// `version_vector` intactos.
    pub fn revoke_peer(&self, id: DeviceId) -> Result<(), StorageError> {
        let revoked_at = now_unix_ms();
        let write_txn = self.db.begin_write()?;
        {
            let mut peers = write_txn.open_table(TRUSTED_PEERS_TABLE)?;
            let mut revoked = write_txn.open_table(REVOKED_PEERS_TABLE)?;
            // El historial sigue mostrando sus mensajes: que conserven un nombre legible.
            if let Some(old) = peers.remove(&id)? {
                let peer: TrustedPeer = decode_postcard_exact(old.value())?;
                let mut nicknames = write_txn.open_table(NICKNAMES_TABLE)?;
                if nicknames.get(&id)?.is_none() {
                    nicknames.insert(&id, peer.display_name.as_str())?;
                }
            }
            revoked.insert(&id, &revoked_at)?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Indica si `id` se encuentra en `revoked_peers`.
    pub fn is_revoked(&self, id: DeviceId) -> Result<bool, StorageError> {
        let read_txn = self.db.begin_read()?;
        let revoked = read_txn.open_table(REVOKED_PEERS_TABLE)?;
        Ok(revoked.get(&id)?.is_some())
    }

    /// Devuelve todos los `DeviceId` revocados localmente.
    pub fn revoked_peers(&self) -> Result<Vec<DeviceId>, StorageError> {
        let read_txn = self.db.begin_read()?;
        let revoked = read_txn.open_table(REVOKED_PEERS_TABLE)?;
        let mut out = Vec::new();
        for entry in revoked.iter()? {
            let (k, _) = entry?;
            out.push(k.value());
        }
        Ok(out)
    }

    /// Obtiene una entrada del índice local de blobs por su `blake3`.
    pub fn get_blob(&self, blake3: &[u8; 32]) -> Result<Option<LocalBlobEntry>, StorageError> {
        let read_txn = self.db.begin_read()?;
        let blobs = read_txn.open_table(BLOBS_TABLE)?;
        match blobs.get(blake3)? {
            Some(val) => Ok(Some(decode_postcard_exact(val.value())?)),
            None => Ok(None),
        }
    }

    /// Inserta o actualiza el estado local de un blob indexado por `blake3`.
    pub fn upsert_blob(&self, entry: &LocalBlobEntry) -> Result<(), StorageError> {
        if entry.size_bytes > MAX_FILE_SIZE_BYTES {
            return Err(StorageError::LimitExceeded("file_size"));
        }
        if let BlobState::Partial {
            staging_file,
            received_bytes,
        } = &entry.state
        {
            if *received_bytes > entry.size_bytes {
                return Err(StorageError::InvalidInput(
                    "received_bytes cannot exceed size_bytes".into(),
                ));
            }
            if staging_file.is_empty()
                || staging_file.contains('/')
                || staging_file.contains('\\')
                || staging_file.contains("..")
                || staging_file.contains('\0')
            {
                return Err(StorageError::PathEscape);
            }
        }

        let encoded = encode_postcard(entry)?;
        let write_txn = self.db.begin_write()?;
        {
            let mut blobs = write_txn.open_table(BLOBS_TABLE)?;
            blobs.insert(&entry.blake3, encoded.as_slice())?;
        }
        write_txn.commit()?;
        Ok(())
    }

    /// Lista todos los blobs actualmente en estado `BlobState::Partial`.
    pub fn list_partial_blobs(&self) -> Result<Vec<LocalBlobEntry>, StorageError> {
        let read_txn = self.db.begin_read()?;
        let blobs = read_txn.open_table(BLOBS_TABLE)?;
        let mut out = Vec::new();
        for item in blobs.iter()? {
            let (_, val) = item?;
            let entry: LocalBlobEntry = decode_postcard_exact(val.value())?;
            if matches!(entry.state, BlobState::Partial { .. }) {
                out.push(entry);
            }
        }
        Ok(out)
    }

    /// Lista todas las entradas locales de blobs.
    pub fn list_blobs(&self) -> Result<Vec<LocalBlobEntry>, StorageError> {
        let read_txn = self.db.begin_read()?;
        let blobs = read_txn.open_table(BLOBS_TABLE)?;
        let mut out = Vec::new();
        for item in blobs.iter()? {
            let (_, val) = item?;
            out.push(decode_postcard_exact(val.value())?);
        }
        Ok(out)
    }

    /// Elimina una entrada del índice local de blobs. Retorna `true` si existía.
    pub fn delete_blob(&self, blake3: &[u8; 32]) -> Result<bool, StorageError> {
        let write_txn = self.db.begin_write()?;
        let removed = {
            let mut blobs = write_txn.open_table(BLOBS_TABLE)?;
            let existed = blobs.remove(blake3)?.is_some();
            existed
        };
        write_txn.commit()?;
        Ok(removed)
    }
}

fn collect_visible<'a>(
    items: impl Iterator<
        Item = Result<
            (redb::AccessGuard<'a, [u8; 16]>, redb::AccessGuard<'a, &'static [u8]>),
            redb::StorageError,
        >,
    >,
    limit: usize,
    out: &mut Vec<MessageRecord>,
) -> Result<(), StorageError> {
    for item in items {
        let (_, val) = item?;
        let record: MessageRecord = decode_postcard_exact(val.value())?;
        if !record.is_deleted() {
            out.push(record);
            if out.len() == limit {
                break;
            }
        }
    }
    Ok(())
}

fn generate_uuid_v4_device_id() -> DeviceId {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // versión 4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // variante RFC 4122 / 9562
    bytes
}

fn ensure_device_id(meta: &mut redb::Table<'_, &str, &[u8]>) -> Result<DeviceId, StorageError> {
    let existing = meta.get(META_KEY_DEVICE_ID)?.map(|v| v.value().to_vec());
    match existing {
        Some(bytes) => bytes
            .try_into()
            .map_err(|_| StorageError::Codec("invalid device_id length in meta".into())),
        None => {
            let id = generate_uuid_v4_device_id();
            meta.insert(META_KEY_DEVICE_ID, id.as_slice())?;
            Ok(id)
        }
    }
}

/// Mayor marca lógica que se acepta como referencia respecto del reloj local.
fn max_trusted_hlc_ms(wall_ms: u64) -> u64 {
    wall_ms.saturating_add(MAX_HLC_AHEAD_MS).min(MAX_UUID_V7_MS - 1)
}

fn read_last_hlc_ms(meta: &redb::Table<'_, &str, &[u8]>) -> Result<u64, StorageError> {
    let Some(guard) = meta.get(META_KEY_LAST_HLC_MS)? else {
        return Ok(0);
    };
    let arr: [u8; 8] = guard
        .value()
        .try_into()
        .map_err(|_| StorageError::Codec("invalid last_hlc_ms length in meta".into()))?;
    Ok(u64::from_le_bytes(arr))
}

fn build_uuid_v7(ts_ms: u64) -> [u8; 16] {
    let clamped = ts_ms.min(MAX_UUID_V7_MS);
    let secs = clamped / 1_000;
    let nanos = ((clamped % 1_000) * 1_000_000) as u32;
    let ts = Timestamp::from_unix(NoContext, secs, nanos);
    Uuid::new_v7(ts).into_bytes()
}

fn normalize_caption(caption: Option<String>) -> Result<Option<String>, StorageError> {
    match caption {
        None => Ok(None),
        Some(c) => {
            if c.len() > MAX_CAPTION_BYTES {
                return Err(StorageError::LimitExceeded("caption"));
            }
            if c.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(c))
            }
        }
    }
}

fn validate_and_normalize_local_body(body: MessageBody) -> Result<MessageBody, StorageError> {
    match body {
        MessageBody::Text { content } => {
            if content.len() > MAX_TEXT_MESSAGE_BYTES {
                return Err(StorageError::LimitExceeded("text_message"));
            }
            if content.trim().is_empty() {
                return Err(StorageError::InvalidInput(
                    "text message cannot be empty".into(),
                ));
            }
            Ok(MessageBody::Text { content })
        }
        MessageBody::Attachment(meta) => {
            if meta.size_bytes > MAX_FILE_SIZE_BYTES {
                return Err(StorageError::LimitExceeded("file_size"));
            }
            let cleaned_orig: String = meta
                .original_name
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            let truncated_orig = truncate_utf8(&cleaned_orig, MAX_ORIGINAL_NAME_BYTES).to_string();
            let sanitized_name = sanitize_filename(&truncated_orig, &meta.blake3);
            let original_name = if truncated_orig.is_empty() {
                sanitized_name.clone()
            } else {
                truncated_orig
            };
            let mime_raw = if meta.mime_type.trim().is_empty() {
                None
            } else {
                Some(meta.mime_type.as_str())
            };
            let mime_type = sanitize_mime_type(mime_raw, &sanitized_name);
            let caption = normalize_caption(meta.caption)?;

            Ok(MessageBody::Attachment(AttachmentMeta {
                original_name,
                sanitized_name,
                size_bytes: meta.size_bytes,
                mime_type,
                blake3: meta.blake3,
                caption,
            }))
        }
    }
}

fn validate_and_normalize_remote_body(body: &MessageBody) -> Result<MessageBody, StorageError> {
    match body {
        MessageBody::Text { content } => {
            if content.len() > MAX_TEXT_MESSAGE_BYTES {
                return Err(StorageError::LimitExceeded("text_message"));
            }
            if content.trim().is_empty() {
                return Err(StorageError::InvalidInput(
                    "text message cannot be empty".into(),
                ));
            }
            Ok(MessageBody::Text {
                content: content.clone(),
            })
        }
        MessageBody::Attachment(meta) => {
            if meta.size_bytes > MAX_FILE_SIZE_BYTES {
                return Err(StorageError::LimitExceeded("file_size"));
            }
            if meta.original_name.len() > MAX_ORIGINAL_NAME_BYTES {
                return Err(StorageError::LimitExceeded("original_name"));
            }
            if meta.original_name.chars().any(|c| c.is_control()) {
                return Err(StorageError::InvalidInput(
                    "original_name cannot contain control characters".into(),
                ));
            }
            if meta.sanitized_name.len() > MAX_FILENAME_BYTES {
                return Err(StorageError::LimitExceeded("sanitized_name"));
            }
            if meta.mime_type.len() > MAX_MIME_TYPE_BYTES {
                return Err(StorageError::LimitExceeded("mime_type"));
            }
            let caption = normalize_caption(meta.caption.clone())?;
            // El receptor SIEMPRE re-sanea `original_name` localmente y nunca confía en `sanitized_name` remoto.
            let sanitized_name = sanitize_filename(&meta.original_name, &meta.blake3);
            let mime_type = received_mime_type(&meta.mime_type, &sanitized_name);

            Ok(MessageBody::Attachment(AttachmentMeta {
                original_name: meta.original_name.clone(),
                sanitized_name,
                size_bytes: meta.size_bytes,
                mime_type,
                blake3: meta.blake3,
                caption,
            }))
        }
    }
}
