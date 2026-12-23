use thiserror::Error;

use crate::types::DeviceId;

/// Errores del motor de almacenamiento local síncrono (`core-storage`).
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("redb error: {0}")]
    Redb(#[source] Box<redb::Error>),

    #[error("codec error: {0}")]
    Codec(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database schema mismatch: found {found}, expected {expected}")]
    SchemaMismatch { found: u32, expected: u32 },

    #[error("path escapes target directory or traverses symlink")]
    PathEscape,

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("limit exceeded: {0}")]
    LimitExceeded(&'static str),

    #[error("sequence conflict for origin {} seq {seq}", hex::encode(origin))]
    SequenceConflict { origin: DeviceId, seq: u64 },

    #[error("trusted peers limit reached")]
    TrustedPeersFull,

    #[error("record not found")]
    NotFound,
}

impl StorageError {
    /// `true` si otro proceso (u otra instancia de la app) ya tiene abierta la base de datos.
    pub fn is_database_already_open(&self) -> bool {
        matches!(self, Self::Redb(e) if matches!(**e, redb::Error::DatabaseAlreadyOpen))
    }

    /// `true` si la operación se rechazó por falta de espacio libre en disco.
    pub fn is_insufficient_space(&self) -> bool {
        match self {
            Self::LimitExceeded(field) => *field == "insufficient_disk_space",
            Self::Io(e) => {
                e.kind() == std::io::ErrorKind::StorageFull
                    || matches!(e.raw_os_error(), Some(112) | Some(28))
            }
            _ => false,
        }
    }
}

impl From<redb::Error> for StorageError {
    fn from(err: redb::Error) -> Self {
        Self::Redb(Box::new(err))
    }
}

impl From<redb::DatabaseError> for StorageError {
    fn from(err: redb::DatabaseError) -> Self {
        Self::Redb(Box::new(err.into()))
    }
}

impl From<redb::TransactionError> for StorageError {
    fn from(err: redb::TransactionError) -> Self {
        Self::Redb(Box::new(err.into()))
    }
}

impl From<redb::TableError> for StorageError {
    fn from(err: redb::TableError) -> Self {
        Self::Redb(Box::new(err.into()))
    }
}

impl From<redb::StorageError> for StorageError {
    fn from(err: redb::StorageError) -> Self {
        Self::Redb(Box::new(err.into()))
    }
}

impl From<redb::CommitError> for StorageError {
    fn from(err: redb::CommitError) -> Self {
        Self::Redb(Box::new(err.into()))
    }
}
