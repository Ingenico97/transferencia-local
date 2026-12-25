use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::deletions::DeletionStatus;
use crate::error::StorageError;

/// Identificador único de dispositivo de 16 bytes (UUIDv4).
/// En formato texto se representa como 32 caracteres hexadecimales minúsculas sin guiones.
pub type DeviceId = [u8; 16];

// Constantes nombradas de seguridad, límites y protocolo.
pub const DB_SCHEMA_VERSION: u32 = 1;
pub const PROTOCOL_VERSION: u8 = 1;
pub const DEFAULT_SYNC_PORT: u16 = 41720;
pub const MAX_CONTROL_FRAME_BYTES: usize = 1_048_576;
pub const MAX_DELTA_BATCH_COUNT: usize = 64;
pub const MAX_DELTA_BATCH_BYTES: usize = MAX_CONTROL_FRAME_BYTES - 1_024;
pub const MAX_TEXT_MESSAGE_BYTES: usize = 65_536;
pub const MAX_CAPTION_BYTES: usize = 4_096;
pub const MAX_ORIGINAL_NAME_BYTES: usize = 255;
pub const MAX_FILENAME_BYTES: usize = 200;
pub const MAX_FILENAME_EXT_BYTES: usize = 32;
pub const MAX_DISPLAY_NAME_BYTES: usize = 64;
pub const MAX_MIME_TYPE_BYTES: usize = 128;
pub const MAX_CERT_DER_BYTES: usize = 4_096;
pub const MAX_VERSION_VECTOR_ENTRIES: usize = 32;
pub const MAX_FILE_SIZE_BYTES: u64 = 4_294_967_296;
pub const CHUNK_SIZE_BYTES: usize = 65_536;
pub const STAGING_DISK_MARGIN_BYTES: u64 = 16_777_216;
/// Espacio libre que las descargas automáticas nunca consumen (512 MiB), para que un equipo
/// emparejado no pueda llenar el almacenamiento del dispositivo.
pub const DISK_RESERVE_BYTES: u64 = 536_870_912;
/// Adelanto máximo (10 años) que el reloj lógico acepta seguir desde marcas de tiempo remotas.
/// Evita que un valor absurdo sature para siempre los 48 bits de UUIDv7.
pub const MAX_HLC_AHEAD_MS: u64 = 10 * 366 * 24 * 60 * 60 * 1_000;
pub const STAGING_PART_TTL_SECS: u64 = 604_800;
pub const MAX_CONCURRENT_BLOB_STREAMS: usize = 2;
pub const MAX_TRUSTED_PEERS: usize = 4;
pub const MAX_RESUME_RESETS: u32 = 2;
pub const MAX_CLIPBOARD_IMAGE_PIXELS: u64 = 67_108_864;
pub const PAIRING_TTL_SECS: u64 = 60;
pub const PAIRING_CONFIRM_TIMEOUT_SECS: u64 = 30;
pub const MAX_PAIRING_ATTEMPTS: u32 = 5;
pub const PAIRING_IP_FAIL_LIMIT: u32 = 2;
pub const MAX_LIST_MESSAGES_LIMIT: usize = 200;

/// Valor máximo representable en los 48 bits de marca de tiempo de un UUIDv7.
pub const MAX_UUID_V7_MS: u64 = (1u64 << 48) - 1;

/// Identidad local persistida en la tabla `meta`.
#[derive(Clone, PartialEq, Eq)]
pub struct LocalIdentity {
    pub device_id: DeviceId,
    pub display_name: String,
    pub identity_key_pkcs8: Option<Vec<u8>>,
    pub identity_cert_der: Option<Vec<u8>>,
}

impl fmt::Debug for LocalIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalIdentity")
            .field("device_id", &device_id_to_hex(&self.device_id))
            .field("display_name", &self.display_name)
            .field(
                "identity_key_pkcs8",
                &self
                    .identity_key_pkcs8
                    .as_ref()
                    .map(|k| format!("<redacted {} bytes>", k.len())),
            )
            .field(
                "identity_cert_der",
                &self
                    .identity_cert_der
                    .as_ref()
                    .map(|c| format!("<{} bytes>", c.len())),
            )
            .finish()
    }
}

/// Par confiable emparejado y fijado por huella TLS SHA-256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPeer {
    pub device_id: DeviceId,
    pub display_name: String,
    pub cert_sha256: [u8; 32],
    pub cert_der: Vec<u8>,
    pub last_addr: Option<String>,
    pub paired_at_ms: u64,
}

/// Registro inmutable (*append-only*) del hilo cronológico.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRecord {
    pub msg_id: [u8; 16],
    pub origin_device: DeviceId,
    pub origin_seq: u64,
    pub created_at_ms: u64,
    pub body: MessageBody,
}

/// Texto que ocupa el lugar de un mensaje borrado. La sincronización exige secuencias sin huecos,
/// así que el registro sigue existiendo, pero sin contenido. Las versiones que no lo conocen
/// (v0.2.0 y anteriores) muestran «Mensaje borrado»; los separadores invisibles evitan que se
/// confunda con alguien que escribe esas mismas palabras.
pub const DELETED_MARK: &str = "Mensaje borrado\u{2063}\u{2060}\u{2063}\u{2060}\u{2063}";

impl MessageRecord {
    /// El contenido de este mensaje se borró aquí o en el equipo que lo entregó.
    pub fn is_deleted(&self) -> bool {
        matches!(&self.body, MessageBody::Text { content } if content == DELETED_MARK)
    }
}

/// Datos locales del chat que no viajan como mensajes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatMeta {
    /// Última secuencia propia que cada equipo confirmó tener.
    pub acks: BTreeMap<DeviceId, u64>,
    /// Equipos que ya tienen completo cada archivo.
    pub receipts: BTreeMap<[u8; 32], BTreeSet<DeviceId>>,
    /// Archivos cuyo envío o descarga se canceló en este equipo.
    pub cancelled: BTreeSet<[u8; 32]>,
    /// Nombres elegidos en este equipo, también para equipos que ya no están emparejados.
    pub nicknames: BTreeMap<DeviceId, String>,
    /// Desde cuándo se registran entregas; de lo anterior no se sabe.
    pub tracking_since_ms: u64,
    /// Borrados pedidos en este equipo que también alcanzan a otros, del más reciente al más antiguo.
    pub deletions: Vec<DeletionStatus>,
    /// Dónde guardó la app cada archivo que recibió.
    pub received: BTreeMap<[u8; 32], String>,
    /// Última versión de `localchat` que usó cada equipo; falta si no se conecta desde la v0.5.0.
    pub protocols: BTreeMap<DeviceId, u8>,
}

/// Contenido de un mensaje (texto plano o metadato de adjunto).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageBody {
    Text { content: String },
    Attachment(AttachmentMeta),
}

/// Metadatos de un archivo adjunto (sin contenido binario en `redb`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub original_name: String,
    pub sanitized_name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub blake3: [u8; 32],
    pub caption: Option<String>,
}

/// Entrada del índice local de archivos deduplicados por `blake3`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalBlobEntry {
    pub blake3: [u8; 32],
    pub size_bytes: u64,
    pub local_locator: String,
    pub state: BlobState,
    pub updated_at_ms: u64,
}

/// Estado local de disponibilidad o descarga parcial de un blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlobState {
    Available,
    Partial {
        staging_file: String,
        received_bytes: u64,
    },
    UnavailableAtSource,
    /// El origen entregó bytes que no coinciden con el `blake3` anunciado: el archivo original
    /// cambió después de enviarse. No se reintenta solo. (Variante añadida al final: `postcard`
    /// codifica por posición.)
    SourceChanged,
}

/// Resultado de intentar insertar un mensaje remoto en el log local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    Inserted,
    /// Aquí solo había llegado la marca de borrado y este es el original.
    Recovered,
    Duplicate,
    GapDetected { expected_seq: u64 },
    OriginRevoked,
}

/// Decodifica `postcard` exigiendo que no queden bytes sobrantes.
pub fn decode_postcard_exact<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, StorageError> {
    let (value, remainder) =
        postcard::take_from_bytes::<T>(bytes).map_err(|e| StorageError::Codec(e.to_string()))?;
    if !remainder.is_empty() {
        return Err(StorageError::Codec(format!(
            "trailing bytes after postcard payload: {} bytes",
            remainder.len()
        )));
    }
    Ok(value)
}

/// Serializa un valor con `postcard`.
pub fn encode_postcard<T: Serialize>(value: &T) -> Result<Vec<u8>, StorageError> {
    postcard::to_allocvec(value).map_err(|e| StorageError::Codec(e.to_string()))
}

/// Convierte un `DeviceId` a 32 caracteres hexadecimales minúsculas sin guiones.
pub fn device_id_to_hex(id: &DeviceId) -> String {
    hex::encode(id)
}

/// Analiza un `DeviceId` desde 32 caracteres hexadecimales.
pub fn device_id_from_hex(s: &str) -> Result<DeviceId, StorageError> {
    if s.len() != 32 {
        return Err(StorageError::InvalidInput(format!(
            "expected 32 hex chars for device_id, got {}",
            s.len()
        )));
    }
    let bytes = hex::decode(s)
        .map_err(|e| StorageError::InvalidInput(format!("invalid device_id hex: {e}")))?;
    let arr: DeviceId = bytes
        .try_into()
        .map_err(|_| StorageError::InvalidInput("invalid device_id length".into()))?;
    Ok(arr)
}

/// Formatea un `msg_id` como UUIDv7 con guiones minúsculas (RFC 9562).
pub fn msg_id_to_uuid_string(msg_id: &[u8; 16]) -> String {
    Uuid::from_bytes(*msg_id).hyphenated().to_string()
}

/// Analiza un UUIDv7 textual hacia `[u8; 16]`.
pub fn msg_id_from_uuid_string(s: &str) -> Result<[u8; 16], StorageError> {
    let parsed = Uuid::parse_str(s)
        .map_err(|e| StorageError::InvalidInput(format!("invalid msg_id uuid: {e}")))?;
    Ok(parsed.into_bytes())
}

/// Extrae la marca de tiempo de 48 bits (en milisegundos Unix) de un UUIDv7.
pub fn uuidv7_timestamp_ms(msg_id: &[u8; 16]) -> u64 {
    u64::from_be_bytes([
        0, 0, msg_id[0], msg_id[1], msg_id[2], msg_id[3], msg_id[4], msg_id[5],
    ])
}

/// Devuelve el tiempo Unix actual en milisegundos (fechas previas a epoch acotadas a 0).
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
