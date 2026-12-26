use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::blob::copy_with_blake3_and_sync;
use crate::error::StorageError;
use crate::types::{
    MAX_DISPLAY_NAME_BYTES, MAX_FILENAME_BYTES, MAX_FILENAME_EXT_BYTES, MAX_FILE_SIZE_BYTES,
    MAX_MIME_TYPE_BYTES, MAX_ORIGINAL_NAME_BYTES,
};

const MAX_COLLISION_PROBES: usize = 100;
const ONEDRIVE_RETRY_ATTEMPTS: usize = 3;
const ONEDRIVE_RETRY_DELAY_MS: u64 = 75;

#[cfg(windows)]
const WINDOWS_ERROR_SHARING_VIOLATION: i32 = 32;

/// Trunca una cadena en la mayor frontera UTF-8 `<= max_bytes`.
pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

fn is_forbidden_filename_char(c: char) -> bool {
    c.is_control()
        || is_bidi_control(c)
        || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

fn is_windows_reserved_stem(upper: &str) -> bool {
    matches!(
        upper,
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn blake3_hex8(blake3: &[u8; 32]) -> String {
    hex::encode(&blake3[..4])
}

/// Divide un nombre ya saneado en `(stem, ext)` usando el último `.` si `ext.len() <= 32`.
fn split_stem_ext(name: &str) -> (&str, &str) {
    if let Some(dot_idx) = name.rfind('.') {
        let ext = &name[dot_idx..];
        if ext.len() <= MAX_FILENAME_EXT_BYTES && dot_idx > 0 {
            return (&name[..dot_idx], ext);
        }
    }
    (name, "")
}

/// Arma `stem + suffix + ext` truncando `stem` en frontera UTF-8 para mantenerse `<= 200` bytes.
fn build_filename_with_suffix(stem: &str, suffix: &str, ext: &str, fallback_hex8: &str) -> String {
    let overhead = suffix.len().saturating_add(ext.len());
    let max_stem_bytes = MAX_FILENAME_BYTES.saturating_sub(overhead);
    let mut trunc = truncate_utf8(stem, max_stem_bytes)
        .trim_end_matches(|c: char| c == '.' || c == ' ' || c.is_whitespace());

    if trunc.is_empty() || trunc == "." || trunc == ".." {
        let fallback_base = format!("archivo_{fallback_hex8}");
        let fallback_trunc = truncate_utf8(&fallback_base, max_stem_bytes);
        return format!("{fallback_trunc}{suffix}{ext}");
    }

    // Re-verificación defensiva por si el truncado dejara un nombre reservado Windows.
    let first_part = trunc
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    if is_windows_reserved_stem(&first_part) {
        let prefixed = format!("_{trunc}");
        let re_trunc = truncate_utf8(&prefixed, max_stem_bytes)
            .trim_end_matches(|c: char| c == '.' || c == ' ' || c.is_whitespace());
        return format!("{re_trunc}{suffix}{ext}");
    }

    trunc = trunc.trim_end_matches(|c: char| c == '.' || c == ' ' || c.is_whitespace());
    format!("{trunc}{suffix}{ext}")
}

/// Sanea un nombre de archivo de forma determinista según las reglas de seguridad de `core-storage`.
pub fn sanitize_filename(raw: &str, blake3: &[u8; 32]) -> String {
    let hex8 = blake3_hex8(blake3);

    // 1. Truncar entrada a MAX_ORIGINAL_NAME_BYTES (255 bytes) en frontera UTF-8.
    let truncated = truncate_utf8(raw, MAX_ORIGINAL_NAME_BYTES);

    // 2. Dividir por `/` y `\`, conservar solo el último segmento no vacío.
    let last_segment = truncated
        .split(['/', '\\'])
        .rfind(|seg| !seg.is_empty())
        .unwrap_or("");

    // 3. Eliminar \0, control ASCII/Unicode, bidi Unicode y caracteres prohibidos Windows.
    let cleaned: String = last_segment
        .chars()
        .filter(|&c| !is_forbidden_filename_char(c))
        .collect();

    // 4. Recortar espacios y puntos al inicio y al final (.env -> env).
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c == ' ' || c.is_whitespace());

    // 7 (temprano). Si queda vacío o es `.` / `..`, usar nombre de respaldo determinista.
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return format!("archivo_{hex8}");
    }

    // 5. Extraer extensión en el último `.` (<= 32 bytes incluyendo `.`).
    let (raw_stem, ext) = split_stem_ext(trimmed);
    let clean_stem = raw_stem.trim_end_matches(|c: char| c == '.' || c == ' ' || c.is_whitespace());

    if clean_stem.is_empty() || clean_stem == "." || clean_stem == ".." {
        return build_filename_with_suffix(&format!("archivo_{hex8}"), "", ext, &hex8);
    }

    // 6. Si el stem previo al primer `.` coincide con un nombre reservado Windows, anteponer `_`.
    let first_part = clean_stem
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let stem = if is_windows_reserved_stem(&first_part) {
        format!("_{clean_stem}")
    } else {
        clean_stem.to_string()
    };

    // 8. Truncar stem en frontera UTF-8 para que stem.len() + ext.len() <= 200 sin punto colgante.
    build_filename_with_suffix(&stem, "", ext, &hex8)
}

/// Sanea el nombre visible de un dispositivo (<= 64 bytes UTF-8, respaldo `"Dispositivo"`).
pub fn sanitize_display_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() && !is_bidi_control(c))
        .collect();
    let trimmed = cleaned.trim();
    let truncated = truncate_utf8(trimmed, MAX_DISPLAY_NAME_BYTES).trim_end();
    if truncated.is_empty() {
        "Dispositivo".to_string()
    } else {
        truncated.to_string()
    }
}

fn is_valid_rfc6838_part(part: &str) -> bool {
    let bytes = part.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return false;
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return false;
    }
    bytes[1..].iter().all(|&b| {
        matches!(
            b,
            b'a'..=b'z'
                | b'0'..=b'9'
                | b'!'
                | b'#'
                | b'$'
                | b'&'
                | b'^'
                | b'_'
                | b'.'
                | b'+'
                | b'-'
        )
    })
}

/// Valida o deduce un tipo MIME contra la gramática RFC 6838 simplificada.
pub fn sanitize_mime_type(raw: Option<&str>, filename: &str) -> String {
    const FALLBACK: &str = "application/octet-stream";

    let candidate = match raw {
        Some(value) => value.trim(),
        None => mime_guess::from_path(filename).first_raw().unwrap_or(""),
    };

    let lower = candidate.to_ascii_lowercase();
    if lower.len() > MAX_MIME_TYPE_BYTES {
        return FALLBACK.to_string();
    }

    let Some((top, sub)) = lower.split_once('/') else {
        return FALLBACK.to_string();
    };
    if is_valid_rfc6838_part(top) && is_valid_rfc6838_part(sub) {
        lower
    } else {
        FALLBACK.to_string()
    }
}

/// Tipo de un archivo recibido. Con extensión decide el nombre, que es lo que la persona ve; lo que
/// declara el otro equipo solo sirve sin ella.
pub fn received_mime_type(declared: &str, filename: &str) -> String {
    let has_extension = Path::new(filename).extension().is_some();
    sanitize_mime_type((!has_extension).then_some(declared), filename)
}

/// Valida que un nombre sea un único componente normal de archivo sin separadores ni traversal.
fn validate_single_filename(name: &str) -> Result<(), StorageError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(StorageError::PathEscape);
    }
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(StorageError::PathEscape),
    }
}

/// Verifica internamente que `target_path` resida estrictamente dentro de `canonical_root`
/// (obtenido vía `fs::canonicalize`, preservando prefijo `\\?\` en Windows para rutas > 260 chars)
/// y que no sea un enlace simbólico.
fn verify_contained_target_canonical(
    canonical_root: &Path,
    target_path: &Path,
) -> Result<PathBuf, StorageError> {
    // Rechazar componentes relativos `..` en `target_path`.
    if target_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(StorageError::PathEscape);
    }

    let Some(parent) = target_path.parent() else {
        return Err(StorageError::PathEscape);
    };
    let Some(file_name) = target_path.file_name() else {
        return Err(StorageError::PathEscape);
    };
    let file_name_str = file_name.to_str().ok_or(StorageError::PathEscape)?;
    validate_single_filename(file_name_str)?;

    let canonical_parent = fs::canonicalize(parent).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            StorageError::PathEscape
        } else {
            StorageError::Io(e)
        }
    })?;
    if canonical_parent != canonical_root {
        return Err(StorageError::PathEscape);
    }

    let resolved = canonical_root.join(file_name);
    match fs::symlink_metadata(&resolved) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(StorageError::PathEscape);
            }
            // Comprobar también que el destino existente no resuelva fuera de la raíz (e.g. reparse/junction).
            let canonical_target = fs::canonicalize(&resolved)?;
            if canonical_target.parent() != Some(canonical_root) {
                return Err(StorageError::PathEscape);
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(StorageError::Io(e)),
    }

    Ok(resolved)
}

/// Verifica que `target_path` resida estrictamente dentro de `inbox_root` (padre canónico exacto)
/// y que no sea un enlace simbólico. Retorna la ruta limpia vía `dunce::simplified`.
pub fn verify_contained_target(inbox_root: &Path, target_path: &Path) -> Result<PathBuf, StorageError> {
    let canonical_root = fs::canonicalize(inbox_root)?;
    let resolved = verify_contained_target_canonical(&canonical_root, target_path)?;
    Ok(dunce::simplified(&resolved).to_path_buf())
}

/// Genera los candidatos deterministas de nombre ante colisión (`stem.ext`, `stem (1..=100).ext`, `stem_<8hex>.ext`).
fn collision_candidates(safe_name: &str, blake3: &[u8; 32]) -> Vec<String> {
    let hex8 = blake3_hex8(blake3);
    let (stem, ext) = split_stem_ext(safe_name);

    let mut out = Vec::with_capacity(MAX_COLLISION_PROBES + 2);
    out.push(safe_name.to_string());
    for i in 1..=MAX_COLLISION_PROBES {
        let suffix = format!(" ({i})");
        out.push(build_filename_with_suffix(stem, &suffix, ext, &hex8));
    }
    let hash_suffix = format!("_{hex8}");
    out.push(build_filename_with_suffix(stem, &hash_suffix, ext, &hex8));
    out
}

/// Crea de forma no destructiva (`create_new(true)`) un archivo único verificado dentro de `inbox_dir`.
///
/// Prueba `stem.ext`, luego `stem (1).ext ..= stem (100).ext`, y finalmente `stem_<8_lower_hex_blake3>.ext`.
/// Retorna la ruta canónica limpia (sin prefijo `\\?\` en Windows cuando aplica vía `dunce`) y el handle abierto.
pub fn create_unique_verified_file(
    inbox_dir: &Path,
    sanitized_name: &str,
    blake3: &[u8; 32],
) -> Result<(PathBuf, File), StorageError> {
    validate_single_filename(sanitized_name)?;
    fs::create_dir_all(inbox_dir)?;
    let root = fs::canonicalize(inbox_dir)?;

    let safe_name = sanitize_filename(sanitized_name, blake3);
    validate_single_filename(&safe_name)?;

    for candidate in collision_candidates(&safe_name, blake3) {
        let candidate_path = root.join(&candidate);
        let verified_path = verify_contained_target_canonical(&root, &candidate_path)?;

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&verified_path)
        {
            Ok(file) => {
                // Re-verificar que el nodo creado no sea un symlink y pertenezca a `root`.
                let meta = fs::symlink_metadata(&verified_path)?;
                if meta.file_type().is_symlink() {
                    let _ = fs::remove_file(&verified_path);
                    return Err(StorageError::PathEscape);
                }
                let final_canonical = fs::canonicalize(&verified_path)?;
                if final_canonical.parent() != Some(root.as_path()) {
                    let _ = fs::remove_file(&verified_path);
                    return Err(StorageError::PathEscape);
                }
                return Ok((dunce::simplified(&final_canonical).to_path_buf(), file));
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(StorageError::Io(e)),
        }
    }

    Err(StorageError::Io(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "all unique filename probes exhausted",
    )))
}

fn is_sharing_violation(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        err.raw_os_error() == Some(WINDOWS_ERROR_SHARING_VIOLATION)
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        false
    }
}

fn retry_on_sharing_violation<T, F>(mut op: F) -> std::io::Result<T>
where
    F: FnMut() -> std::io::Result<T>,
{
    let mut last_err = None;
    for attempt in 0..ONEDRIVE_RETRY_ATTEMPTS {
        match op() {
            Ok(val) => return Ok(val),
            Err(e) if is_sharing_violation(&e) && attempt + 1 < ONEDRIVE_RETRY_ATTEMPTS => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(
                    ONEDRIVE_RETRY_DELAY_MS * (attempt as u64 + 1),
                ));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("sharing violation retries exhausted")))
}

fn create_temp_file_in_dir(root: &Path, hex8: &str) -> Result<(PathBuf, File), StorageError> {
    for attempt in 0u32..100 {
        let name = if attempt == 0 {
            format!(".tmp_{hex8}")
        } else {
            format!(".tmp_{hex8}_{attempt}")
        };
        let tmp_path = root.join(&name);
        let verified = verify_contained_target_canonical(root, &tmp_path)?;
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&verified)
        {
            Ok(f) => return Ok((verified, f)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(StorageError::Io(e)),
        }
    }
    Err(StorageError::Io(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "could not allocate temporary publish file",
    )))
}

/// Publica un archivo desde `staging_path` hacia `inbox_dir` copiando siempre a `.tmp_<8_hex>`
/// dentro de `inbox_dir`, verificando `BLAKE3`, ejecutando `sync_all()`, publicando sin
/// sobrescribir (con reintento ante `ERROR_SHARING_VIOLATION = 32`) y eliminando `staging_path`.
pub fn publish_staging_via_copy_to_dir(
    staging_path: &Path,
    inbox_dir: &Path,
    sanitized_name: &str,
    expected_blake3: &[u8; 32],
) -> Result<PathBuf, StorageError> {
    validate_single_filename(sanitized_name)?;
    let staging_meta = fs::symlink_metadata(staging_path)?;
    if staging_meta.file_type().is_symlink() || !staging_meta.is_file() {
        return Err(StorageError::PathEscape);
    }

    fs::create_dir_all(inbox_dir)?;
    let root = fs::canonicalize(inbox_dir)?;
    let safe_name = sanitize_filename(sanitized_name, expected_blake3);
    validate_single_filename(&safe_name)?;

    let hex8 = blake3_hex8(expected_blake3);
    let (tmp_path, mut tmp_file) = create_temp_file_in_dir(&root, &hex8)?;

    let copy_result = (|| -> Result<(), StorageError> {
        let mut src = File::open(staging_path)?;
        let (computed_hash, _written) =
            copy_with_blake3_and_sync(&mut src, &mut tmp_file, MAX_FILE_SIZE_BYTES)?;
        if &computed_hash != expected_blake3 {
            return Err(StorageError::InvalidInput(
                "blake3 mismatch while publishing staging file".into(),
            ));
        }
        Ok(())
    })();

    drop(tmp_file);
    if let Err(err) = copy_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    // Intentar enlazar atómicamente sin sobrescribir dentro del mismo directorio `inbox_dir`.
    let candidates = collision_candidates(&safe_name, expected_blake3);
    let mut hard_link_unsupported = false;

    for candidate in &candidates {
        let candidate_path = root.join(candidate);
        let verified_path = match verify_contained_target_canonical(&root, &candidate_path) {
            Ok(p) => p,
            Err(e) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(e);
            }
        };

        match retry_on_sharing_violation(|| fs::hard_link(&tmp_path, &verified_path)) {
            Ok(()) => {
                let final_canonical = fs::canonicalize(&verified_path)?;
                if final_canonical.parent() != Some(root.as_path()) {
                    let _ = fs::remove_file(&verified_path);
                    let _ = fs::remove_file(&tmp_path);
                    return Err(StorageError::PathEscape);
                }
                let _ = retry_on_sharing_violation(|| fs::remove_file(&tmp_path));
                let _ = retry_on_sharing_violation(|| fs::remove_file(staging_path));
                return Ok(dunce::simplified(&final_canonical).to_path_buf());
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => {
                hard_link_unsupported = true;
                break;
            }
        }
    }

    if hard_link_unsupported {
        // Respaldo para volúmenes sin soporte de hard-links (ej. FAT32/exFAT/OneDrive virtual):
        // reservar nombre único con create_new(true) y renombrar con reintento ante OneDrive.
        let (reserved_path, reserved_file) =
            match create_unique_verified_file(&root, &safe_name, expected_blake3) {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(e);
                }
            };
        drop(reserved_file);

        let reserved_canonical = fs::canonicalize(&reserved_path)?;
        if let Err(e) = retry_on_sharing_violation(|| fs::rename(&tmp_path, &reserved_canonical)) {
            let _ = fs::remove_file(&reserved_canonical);
            let _ = fs::remove_file(&tmp_path);
            return Err(StorageError::Io(e));
        }
        let _ = retry_on_sharing_violation(|| fs::remove_file(staging_path));
        return Ok(dunce::simplified(&reserved_canonical).to_path_buf());
    }

    let _ = fs::remove_file(&tmp_path);
    Err(StorageError::Io(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "all unique filename probes exhausted",
    )))
}

/// Publica un archivo validado en `staging_path` dentro de `inbox_dir`: ver [`publish_staging_as`].
///
/// Antes lo renombra a un nombre irrepetible. Si Windows no deja quitarlo después de enlazarlo (un
/// antivirus lo tiene abierto), lo que queda es otro nombre del archivo ya publicado: con el nombre
/// original, una descarga nueva lo vaciaría y el archivo de la persona con él.
pub fn publish_staging_to_dir(
    staging_path: &Path,
    inbox_dir: &Path,
    sanitized_name: &str,
    expected_blake3: &[u8; 32],
) -> Result<PathBuf, StorageError> {
    let staging_meta = fs::symlink_metadata(staging_path)?;
    if staging_meta.file_type().is_symlink() || !staging_meta.is_file() {
        return Err(StorageError::PathEscape);
    }
    // Con esta extensión se limpia solo, como cualquier resto de una descarga.
    let unique = staging_path.with_file_name(format!("publicado_{}.part", uuid::Uuid::now_v7().simple()));
    if retry_on_sharing_violation(|| fs::rename(staging_path, &unique)).is_err() {
        return publish_staging_via_copy_to_dir(staging_path, inbox_dir, sanitized_name, expected_blake3);
    }
    let published = publish_staging_as(&unique, inbox_dir, sanitized_name, expected_blake3);
    if published.is_err() {
        // Para que se pueda reintentar sin descargarlo otra vez.
        let _ = retry_on_sharing_violation(|| fs::rename(&unique, staging_path));
    }
    published
}

/// Publica un archivo validado en `staging_path` dentro de `inbox_dir` sin sobrescribir archivos
/// existentes, verificando contención canónica y symlinks. Si `staging_path` e `inbox_dir` están
/// en volúmenes distintos (o no admiten hard-link), recurre a copia segura con `.tmp_<8_hex>`,
/// verificación `BLAKE3` y `sync_all()`.
fn publish_staging_as(
    staging_path: &Path,
    inbox_dir: &Path,
    sanitized_name: &str,
    expected_blake3: &[u8; 32],
) -> Result<PathBuf, StorageError> {
    validate_single_filename(sanitized_name)?;
    let staging_meta = fs::symlink_metadata(staging_path)?;
    if staging_meta.file_type().is_symlink() || !staging_meta.is_file() {
        return Err(StorageError::PathEscape);
    }

    fs::create_dir_all(inbox_dir)?;
    let root = fs::canonicalize(inbox_dir)?;
    let safe_name = sanitize_filename(sanitized_name, expected_blake3);
    validate_single_filename(&safe_name)?;

    for candidate in collision_candidates(&safe_name, expected_blake3) {
        let candidate_path = root.join(&candidate);
        let verified_path = verify_contained_target_canonical(&root, &candidate_path)?;

        match retry_on_sharing_violation(|| fs::hard_link(staging_path, &verified_path)) {
            Ok(()) => {
                let final_canonical = fs::canonicalize(&verified_path)?;
                if final_canonical.parent() != Some(root.as_path()) {
                    let _ = fs::remove_file(&verified_path);
                    return Err(StorageError::PathEscape);
                }
                let _ = retry_on_sharing_violation(|| fs::remove_file(staging_path));
                return Ok(dunce::simplified(&final_canonical).to_path_buf());
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => {
                // Cruce de volumen (ERROR_NOT_SAME_DEVICE = 17 / EXDEV) o FS sin hard-links:
                // copiar hacia `.tmp_<8_hex>` en `inbox_dir`, recalcular BLAKE3 y `sync_all()`.
                return publish_staging_via_copy_to_dir(
                    staging_path,
                    &root,
                    &safe_name,
                    expected_blake3,
                );
            }
        }
    }

    Err(StorageError::Io(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "all unique filename probes exhausted",
    )))
}
