use core_storage::StorageError;
use thiserror::Error;

/// Error returned by platform-specific [`crate::BlobSink`] implementations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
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

impl From<std::io::Error> for SinkError {
    fn from(err: std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::PermissionDenied => Self::PermissionDenied(err.to_string()),
            std::io::ErrorKind::NotFound => Self::NotFound(err.to_string()),
            std::io::ErrorKind::StorageFull => Self::DiskFull(err.to_string()),
            _ => {
                // Windows ERROR_DISK_FULL (112) / Unix ENOSPC (28)
                if matches!(err.raw_os_error(), Some(112) | Some(28)) {
                    Self::DiskFull(err.to_string())
                } else {
                    Self::Io(err.to_string())
                }
            }
        }
    }
}

/// Unified error type for `core-sync`.
#[derive(Debug, Error)]
pub enum SyncError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("sink error: {0}")]
    Sink(#[from] SinkError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS/crypto error: {0}")]
    Tls(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("protocol error (code {code}): {message}")]
    Protocol { code: u32, message: String },
    #[error("pairing error: {0}")]
    Pairing(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    /// The peer served bytes that do not match the announced BLAKE3: the original file changed.
    #[error("source file changed after it was sent")]
    SourceChanged,
    #[error("engine is not running")]
    NotRunning,
    #[error("not found: {0}")]
    NotFound(String),
}

impl SyncError {
    /// `true` when the failure comes from this device (disk, permissions, folder) rather than
    /// from the network or the other peer.
    pub fn is_local_failure(&self) -> bool {
        matches!(self, Self::Storage(_) | Self::Sink(_) | Self::Io(_))
    }

    /// Plain Spanish explanation of a failed attachment download, ready to show in the UI.
    pub fn download_message(&self) -> String {
        const NO_SPACE: &str = "No hay espacio suficiente en este dispositivo. Libera espacio y \
                                pulsa Reintentar.";
        match self {
            Self::Storage(e) if e.is_insufficient_space() => NO_SPACE.into(),
            Self::Sink(SinkError::DiskFull(_)) => NO_SPACE.into(),
            Self::Io(e) if e.kind() == std::io::ErrorKind::StorageFull => NO_SPACE.into(),
            Self::Sink(SinkError::PermissionDenied(_)) => {
                "No se pudo guardar el archivo: no hay permiso para escribir en la carpeta de \
                 destino."
                    .into()
            }
            Self::Sink(SinkError::NotFound(_)) => {
                "No se pudo guardar el archivo: no se encuentra la carpeta de destino.".into()
            }
            Self::Storage(_) | Self::Sink(_) | Self::Io(_) => {
                "No se pudo guardar el archivo en este dispositivo.".into()
            }
            Self::SourceChanged => {
                "El archivo original cambió después de enviarse. Pide que lo envíen otra vez."
                    .into()
            }
            Self::LimitExceeded(_) => "El archivo supera el tamaño máximo permitido.".into(),
            _ => "No se pudo descargar el archivo: el otro equipo no responde.".into(),
        }
    }
}
