use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::error::StorageError;
use crate::types::{CHUNK_SIZE_BYTES, MAX_FILE_SIZE_BYTES, STAGING_DISK_MARGIN_BYTES};

/// Nombre relativo canónico de un archivo `.part` en staging: `<blake3_lower_hex>.part`.
pub fn part_file_name(blake3: &[u8; 32]) -> String {
    format!("{}.part", hex::encode(blake3))
}

/// Calcula el hash `BLAKE3` en streaming con búfer acotado de 64 KiB y retorna `(blake3, total_bytes)`.
pub fn hash_reader<R: Read>(mut reader: R) -> Result<([u8; 32], u64), StorageError> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK_SIZE_BYTES];
    let mut total: u64 = 0;

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .ok_or(StorageError::LimitExceeded("file_size"))?;
        if total > MAX_FILE_SIZE_BYTES {
            return Err(StorageError::LimitExceeded("file_size"));
        }
        hasher.update(&buf[..n]);
    }

    Ok((*hasher.finalize().as_bytes(), total))
}

/// Calcula el hash `BLAKE3` de un archivo en streaming con búfer de 64 KiB.
pub fn hash_file(path: &Path) -> Result<([u8; 32], u64), StorageError> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > MAX_FILE_SIZE_BYTES {
        return Err(StorageError::LimitExceeded("file_size"));
    }
    hash_reader(file)
}

/// Calcula el hash `BLAKE3` de la ventana final de hasta 64 KiB `[offset.saturating_sub(65_536)..offset]`
/// en tiempo O(1) sin releer el archivo completo.
pub fn compute_tail_blake3<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
) -> Result<[u8; 32], StorageError> {
    if offset == 0 {
        return Ok(*blake3::hash(&[]).as_bytes());
    }
    let start = offset.saturating_sub(CHUNK_SIZE_BYTES as u64);
    let window_len = usize::try_from(offset - start)
        .map_err(|_| StorageError::InvalidInput("invalid tail window size".into()))?;

    reader.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0u8; window_len];
    reader.read_exact(&mut buf).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            StorageError::InvalidInput(format!("reader shorter than requested offset {offset}"))
        } else {
            StorageError::Io(e)
        }
    })?;

    Ok(*blake3::hash(&buf).as_bytes())
}

/// Conveniencia para calcular la ventana final `BLAKE3` de 64 KiB sobre una ruta de archivo.
pub fn compute_file_tail_blake3(path: &Path, offset: u64) -> Result<[u8; 32], StorageError> {
    let mut file = File::open(path)?;
    compute_tail_blake3(&mut file, offset)
}

/// Verifica si la ventana final de 64 KiB hasta `offset` coincide con `expected`.
pub fn verify_tail_blake3<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    expected: &[u8; 32],
) -> Result<bool, StorageError> {
    let actual = compute_tail_blake3(reader, offset)?;
    Ok(&actual == expected)
}

/// Escribe un fragmento en `offset` sin forzar `fsync` (para streaming de alto rendimiento).
pub fn write_chunk_at(file: &mut File, offset: u64, data: &[u8]) -> Result<(), StorageError> {
    let end = offset
        .checked_add(data.len() as u64)
        .ok_or(StorageError::LimitExceeded("file_size"))?;
    if end > MAX_FILE_SIZE_BYTES {
        return Err(StorageError::LimitExceeded("file_size"));
    }
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(data)?;
    Ok(())
}

/// Escribe un fragmento en `offset` y sincroniza a disco mediante `sync_all()`.
pub fn write_chunk_and_sync(file: &mut File, offset: u64, data: &[u8]) -> Result<(), StorageError> {
    write_chunk_at(file, offset, data)?;
    file.sync_all()?;
    Ok(())
}

/// Copia desde `reader` hacia `dest` en fragmentos de 64 KiB calculando `BLAKE3` incremental
/// y ejecutando `sync_all()` al finalizar.
pub fn copy_with_blake3_and_sync<R: Read>(
    reader: &mut R,
    dest: &mut File,
    max_bytes: u64,
) -> Result<([u8; 32], u64), StorageError> {
    let limit = max_bytes.min(MAX_FILE_SIZE_BYTES);
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK_SIZE_BYTES];
    let mut total: u64 = 0;

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .ok_or(StorageError::LimitExceeded("file_size"))?;
        if total > limit {
            return Err(StorageError::LimitExceeded("file_size"));
        }
        dest.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
    }

    dest.sync_all()?;
    Ok((*hasher.finalize().as_bytes(), total))
}

/// Elimina archivos `.part` huérfanos dentro de `staging_dir` cuya antigüedad supere `max_age`.
/// No sigue enlaces simbólicos ni toca archivos que no terminen en `.part`.
pub fn cleanup_stale_part_files(
    staging_dir: &Path,
    max_age: Duration,
) -> Result<usize, StorageError> {
    if !staging_dir.exists() {
        return Ok(0);
    }

    let now = SystemTime::now();
    let mut removed = 0usize;

    for entry_res in fs::read_dir(staging_dir)? {
        let entry = entry_res?;
        let file_type = entry.file_type()?;
        if !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if !name_str.ends_with(".part") {
            continue;
        }

        let metadata = entry.metadata()?;
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        // Si el reloj fue retrocedido (`modified > now`), no borrar el archivo.
        let Ok(age) = now.duration_since(modified) else {
            continue;
        };

        if age >= max_age && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }

    Ok(removed)
}

#[cfg(windows)]
fn query_available_space(path: &Path) -> Result<u64, std::io::Error> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            lpDirectoryName: *const u16,
            lpFreeBytesAvailableToCaller: *mut u64,
            lpTotalNumberOfBytes: *mut u64,
            lpTotalNumberOfFreeBytes: *mut u64,
        ) -> i32;
    }

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_avail: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut total_free: u64 = 0;

    // SAFETY: `wide` es una cadena UTF-16 terminada en NUL válida y los tres punteros de salida
    // apuntan a `u64` inicializados y alineados en el stack durante toda la llamada Win32.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_avail,
            &mut total_bytes,
            &mut total_free,
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(free_avail)
    }
}

#[cfg(unix)]
fn query_available_space(path: &Path) -> Result<u64, std::io::Error> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path contains interior NUL byte",
        )
    })?;
    let mut stat = MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: `c_path` es una cadena C terminada en NUL válida y `stat` apunta a memoria
    // correctamente alineada de tamaño `size_of::<libc::statvfs>()`.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `statvfs` devolvió 0, inicializando la estructura completa.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    #[allow(clippy::unnecessary_cast)]
    let avail_blocks = stat.f_bavail as u64;
    Ok(avail_blocks.saturating_mul(block_size))
}

fn find_existing_ancestor(dir: &Path) -> Result<&Path, StorageError> {
    let mut current = Some(dir);
    while let Some(path) = current {
        if path.exists() {
            return Ok(path);
        }
        current = path.parent();
    }
    Err(StorageError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "no existing ancestor directory found",
    )))
}

/// Bytes libres en el volumen que contiene `dir` (o su ancestro existente más cercano).
///
/// Usa `GetDiskFreeSpaceExW` en Windows y `libc::statvfs` en Unix/Android.
pub fn available_space(dir: &Path) -> Result<u64, StorageError> {
    let existing = find_existing_ancestor(dir)?;
    #[cfg(any(windows, unix))]
    {
        Ok(query_available_space(existing)?)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = fs::metadata(existing)?;
        Ok(u64::MAX)
    }
}

/// Comprueba que el volumen de `dir` tenga al menos `required_bytes + reserve_bytes` libres y
/// devuelve los bytes disponibles detectados.
pub fn check_free_space_with_reserve(
    dir: &Path,
    required_bytes: u64,
    reserve_bytes: u64,
) -> Result<u64, StorageError> {
    let needed = required_bytes
        .checked_add(reserve_bytes)
        .ok_or(StorageError::LimitExceeded("insufficient_disk_space"))?;
    let available = available_space(dir)?;
    if available < needed {
        return Err(StorageError::LimitExceeded("insufficient_disk_space"));
    }
    Ok(available)
}

/// Igual que [`check_free_space_with_reserve`] con el margen mínimo `STAGING_DISK_MARGIN_BYTES`.
pub fn check_free_space(dir: &Path, required_bytes: u64) -> Result<u64, StorageError> {
    check_free_space_with_reserve(dir, required_bytes, STAGING_DISK_MARGIN_BYTES)
}

/// Indica si ambas rutas (o sus ancestros existentes) están en el mismo volumen. Ante la duda
/// devuelve `false`, para que quien llame compruebe ambos por separado.
pub fn same_volume(a: &Path, b: &Path) -> bool {
    let (Ok(a), Ok(b)) = (find_existing_ancestor(a), find_existing_ancestor(b)) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(ma), Ok(mb)) => ma.dev() == mb.dev(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca.components().next() == cb.components().next(),
            _ => false,
        }
    }
}
