use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use core_storage::{publish_staging_to_dir, StorageError, MAX_FILE_SIZE_BYTES};
use core_sync::{BlobReader, BlobSink, SinkError};

/// Name of the user inbox folder created inside Windows Documents (or user profile fallback).
pub const INBOX_FOLDER_NAME: &str = "Transferencia local";

/// Result of resolving the Windows inbox folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedInbox {
    pub path: PathBuf,
    pub used_fallback: bool,
}

/// Resolve the inbox folder:
/// 1. `dirs::document_dir().map(|d| d.join("Transferencia local"))`
/// 2. Fallback: `%USERPROFILE%\Transferencia local` (with `used_fallback = true`).
pub fn resolve_inbox_dir() -> Result<ResolvedInbox, SinkError> {
    if let Some(docs) = dirs::document_dir() {
        return Ok(ResolvedInbox {
            path: docs.join(INBOX_FOLDER_NAME),
            used_fallback: false,
        });
    }

    let fallback_base = std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
        .ok_or_else(|| {
            SinkError::NotFound(
                "No se pudo determinar la carpeta Documentos ni %USERPROFILE%".into(),
            )
        })?;

    Ok(ResolvedInbox {
        path: fallback_base.join(INBOX_FOLDER_NAME),
        used_fallback: true,
    })
}

/// Validate that a file byte length does not exceed `MAX_FILE_SIZE_BYTES` (4 GiB).
pub fn validate_file_size(size_bytes: u64) -> Result<u64, SinkError> {
    if size_bytes > MAX_FILE_SIZE_BYTES {
        return Err(SinkError::Io(format!(
            "El archivo supera el límite máximo de 4 GiB ({size_bytes} bytes > {MAX_FILE_SIZE_BYTES} bytes)"
        )));
    }
    Ok(size_bytes)
}

/// Validate that `path` points to a regular file (not a directory or symlink) within the 4 GiB cap
/// and return its exact byte length.
pub fn validate_source_file_meta(path: &Path) -> Result<u64, SinkError> {
    if path.as_os_str().is_empty() {
        return Err(SinkError::NotFound("Ruta de archivo vacía".into()));
    }

    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(SinkError::PermissionDenied(
            "No se permiten enlaces simbólicos como archivo de origen".into(),
        ));
    }
    if meta.is_dir() {
        return Err(SinkError::Io(
            "No se pueden enviar carpetas; selecciona archivos individuales".into(),
        ));
    }
    if !meta.is_file() {
        return Err(SinkError::Io(
            "La ruta seleccionada no corresponde a un archivo regular".into(),
        ));
    }

    validate_file_size(meta.len())
}

fn map_storage_error(err: StorageError) -> SinkError {
    match err {
        StorageError::Io(io_err) => SinkError::from(io_err),
        StorageError::PathEscape => SinkError::PermissionDenied(
            "Ruta rechazada: escapa de la carpeta buzón o atraviesa un enlace simbólico".into(),
        ),
        StorageError::NotFound => SinkError::NotFound("Archivo no encontrado".into()),
        StorageError::LimitExceeded(field) => {
            SinkError::Io(format!("Límite excedido al publicar archivo: {field}"))
        }
        other => SinkError::Io(other.to_string()),
    }
}

/// Seekable file reader implementing [`BlobReader::read_at`] cleanly on Windows and Unix.
struct DesktopBlobReader {
    file: File,
    len: u64,
}

impl BlobReader for DesktopBlobReader {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }

        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            self.file.seek_read(buf, offset)
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.file.read_at(buf, offset)
        }

        #[cfg(not(any(windows, unix)))]
        {
            use std::io::{Read, Seek, SeekFrom};
            self.file.seek(SeekFrom::Start(offset))?;
            self.file.read(buf)
        }
    }

    fn len(&self) -> u64 {
        self.len
    }
}

/// Windows desktop implementation of [`BlobSink`] delivering verified attachments into
/// `Documentos\Transferencia local` (or `%USERPROFILE%\Transferencia local` fallback).
#[derive(Debug, Clone)]
pub struct DesktopBlobSink {
    inbox_dir: PathBuf,
    used_fallback: bool,
}

impl DesktopBlobSink {
    /// Resolve, create, and canonicalize the default Windows inbox folder.
    pub fn new() -> Result<Self, SinkError> {
        let resolved = resolve_inbox_dir()?;
        Self::with_inbox_dir(resolved.path, resolved.used_fallback)
    }

    /// Construct a sink rooted at an explicit `inbox_dir` (also used in tests).
    pub fn with_inbox_dir(inbox_dir: PathBuf, used_fallback: bool) -> Result<Self, SinkError> {
        fs::create_dir_all(&inbox_dir)?;
        let canonical = dunce::canonicalize(&inbox_dir)?;
        let meta = fs::symlink_metadata(&canonical)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(SinkError::PermissionDenied(
                "La carpeta buzón no es un directorio válido".into(),
            ));
        }

        Ok(Self {
            inbox_dir: canonical,
            used_fallback,
        })
    }

    /// Canonicalized, `dunce`-simplified path to the inbox folder.
    pub fn inbox_dir(&self) -> &Path {
        &self.inbox_dir
    }

    /// Returns `true` if `%USERPROFILE%\Transferencia local` was used because `document_dir()`
    /// was unavailable.
    pub fn used_fallback(&self) -> bool {
        self.used_fallback
    }
}

impl BlobSink for DesktopBlobSink {
    fn publish_verified_blob(
        &self,
        staging_path: &Path,
        sanitized_name: &str,
        _mime_type: &str,
        blake3: &[u8; 32],
    ) -> Result<String, SinkError> {
        let published =
            publish_staging_to_dir(staging_path, &self.inbox_dir, sanitized_name, blake3)
                .map_err(map_storage_error)?;
        let simplified = dunce::simplified(&published);
        simplified
            .to_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| SinkError::Io("La ruta publicada contiene UTF-8 inválido".into()))
    }

    fn blob_exists_with_size(&self, local_locator: &str, expected_size: u64) -> bool {
        if local_locator.is_empty() {
            return false;
        }
        match fs::symlink_metadata(local_locator) {
            Ok(meta) => {
                !meta.file_type().is_symlink() && meta.is_file() && meta.len() == expected_size
            }
            Err(_) => false,
        }
    }

    fn open_blob_reader(&self, local_locator: &str) -> Result<Box<dyn BlobReader>, SinkError> {
        let path = Path::new(local_locator);
        let len = validate_source_file_meta(path)?;
        let file = File::open(path)?;
        let opened_len = validate_file_size(file.metadata()?.len())?;
        if opened_len != len {
            return Err(SinkError::Io(
                "El tamaño del archivo cambió mientras se abría para lectura".into(),
            ));
        }
        Ok(Box::new(DesktopBlobReader {
            file,
            len: opened_len,
        }))
    }

    fn resolve_source_meta(&self, source_locator: &str) -> Result<u64, SinkError> {
        validate_source_file_meta(Path::new(source_locator))
    }
}

/// File extensions treated as executable/script payloads that must NEVER be executed directly
/// via `ShellExecuteExW` when clicking "Abrir archivo"; instead we reveal their containing folder.
const DANGEROUS_EXECUTABLE_EXTENSIONS: &[&str] = &[
    "exe", "bat", "cmd", "ps1", "vbs", "vbe", "js", "jse", "lnk", "scr", "msi", "com", "reg",
    "hta",
];

/// Outcome of [`open_received_file`], allowing the UI to display a clear banner when an
/// executable file's containing folder was opened instead of launching the payload directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenFileOutcome {
    /// Non-executable file opened directly with the OS default handler.
    OpenedFile,
    /// Dangerous executable extension was NOT executed; its containing folder was revealed instead.
    RevealedContainingFolder { folder: PathBuf },
}

/// Returns `true` if `path` has a dangerous Windows executable/script extension.
pub fn is_dangerous_executable_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let trimmed = ext.trim_end_matches(['.', ' ']);
    DANGEROUS_EXECUTABLE_EXTENSIONS
        .iter()
        .any(|danger| trimmed.eq_ignore_ascii_case(danger))
}

fn resolve_open_received_target(path: &Path) -> Result<(PathBuf, OpenFileOutcome), SinkError> {
    if path.as_os_str().is_empty() {
        return Err(SinkError::NotFound("Ruta de archivo vacía".into()));
    }
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(SinkError::PermissionDenied(
            "No se abrirá un enlace simbólico por seguridad".into(),
        ));
    }
    if !meta.is_file() {
        return Err(SinkError::NotFound(
            "El archivo ya no existe en su ubicación".into(),
        ));
    }

    let canonical = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if is_dangerous_executable_extension(&canonical) {
        let parent = canonical.parent().ok_or_else(|| {
            SinkError::PermissionDenied(
                "No se pudo determinar la carpeta contenedora del archivo ejecutable".into(),
            )
        })?;
        let parent_canonical = dunce::canonicalize(parent)?;
        let parent_meta = fs::symlink_metadata(&parent_canonical)?;
        if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
            return Err(SinkError::PermissionDenied(
                "La carpeta contenedora no es un directorio válido".into(),
            ));
        }
        let clean_folder = dunce::simplified(&parent_canonical).to_path_buf();
        return Ok((
            clean_folder.clone(),
            OpenFileOutcome::RevealedContainingFolder {
                folder: clean_folder,
            },
        ));
    }

    let clean_file = dunce::simplified(&canonical).to_path_buf();
    Ok((clean_file, OpenFileOutcome::OpenedFile))
}

fn open_received_file_with_opener<F>(
    path: &Path,
    opener: F,
) -> Result<OpenFileOutcome, SinkError>
where
    F: FnOnce(&Path) -> Result<(), SinkError>,
{
    let (target, outcome) = resolve_open_received_target(path)?;
    opener(&target)?;
    Ok(outcome)
}

/// Open a received or sent regular file safely with the OS default handler (`open::that_detached`),
/// stripping `\\?\` via `dunce::simplified` and without shell interpolation.
///
/// For dangerous executable extensions (`.exe`, `.bat`, `.cmd`, `.ps1`, `.vbs`, `.vbe`, `.js`,
/// `.jse`, `.lnk`, `.scr`, `.msi`, `.com`, `.reg`, `.hta`), opens the containing folder instead
/// of executing the file directly.
pub fn open_received_file(path: &Path) -> Result<OpenFileOutcome, SinkError> {
    open_received_file_with_opener(path, |target| {
        if target.is_dir() {
            open_inbox_folder(target)
        } else {
            open::that_detached(dunce::simplified(target)).map_err(SinkError::from)
        }
    })
}

/// Open the `Transferencia local` inbox folder in File Explorer safely without shell interpolation.
pub fn open_inbox_folder(inbox_dir: &Path) -> Result<(), SinkError> {
    fs::create_dir_all(inbox_dir)?;
    let canonical = dunce::canonicalize(inbox_dir)?;
    let meta = fs::symlink_metadata(&canonical)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(SinkError::PermissionDenied(
            "La carpeta buzón no es un directorio válido".into(),
        ));
    }
    let clean = dunce::simplified(&canonical);
    open::that_detached(clean).map_err(SinkError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn write_temp_staging(dir: &Path, name: &str, bytes: &[u8]) -> (PathBuf, [u8; 32]) {
        let path = dir.join(name);
        let mut f = File::create(&path).expect("create staging file");
        f.write_all(bytes).expect("write staging bytes");
        f.sync_all().expect("sync staging");
        let hash = *blake3::hash(bytes).as_bytes();
        (path, hash)
    }

    #[test]
    fn publish_verified_blob_and_collision_probes() {
        let staging_tmp = TempDir::new().expect("staging dir");
        let inbox_tmp = TempDir::new().expect("inbox dir");
        let sink = DesktopBlobSink::with_inbox_dir(inbox_tmp.path().to_path_buf(), false)
            .expect("create sink");

        let (part1, hash1) = write_temp_staging(staging_tmp.path(), "a.part", b"hello world 1");
        let loc1 = sink
            .publish_verified_blob(&part1, "nota.txt", "text/plain", &hash1)
            .expect("publish first");
        let p1 = PathBuf::from(&loc1);
        assert_eq!(p1.file_name().and_then(|n| n.to_str()), Some("nota.txt"));
        assert!(sink.blob_exists_with_size(&loc1, 13));
        assert!(!sink.blob_exists_with_size(&loc1, 12));
        assert!(!part1.exists(), "staging file should be removed");

        // Second file with same name must not overwrite and must get `(1)`.
        let (part2, hash2) = write_temp_staging(staging_tmp.path(), "b.part", b"hello world 22");
        let loc2 = sink
            .publish_verified_blob(&part2, "nota.txt", "text/plain", &hash2)
            .expect("publish collision");
        let p2 = PathBuf::from(&loc2);
        assert_eq!(
            p2.file_name().and_then(|n| n.to_str()),
            Some("nota (1).txt")
        );
        assert_eq!(fs::read(&p1).unwrap(), b"hello world 1");
        assert_eq!(fs::read(&p2).unwrap(), b"hello world 22");
        assert!(sink.blob_exists_with_size(&loc2, 14));
    }

    #[test]
    fn publish_rejects_path_traversal_containment() {
        let staging_tmp = TempDir::new().expect("staging dir");
        let inbox_tmp = TempDir::new().expect("inbox dir");
        let sink = DesktopBlobSink::with_inbox_dir(inbox_tmp.path().to_path_buf(), false)
            .expect("create sink");

        let (part, hash) = write_temp_staging(staging_tmp.path(), "evil.part", b"payload");
        let err = sink
            .publish_verified_blob(&part, "..\\escape.exe", "application/octet-stream", &hash)
            .expect_err("must reject traversal");
        assert!(matches!(err, SinkError::PermissionDenied(_)));

        let err2 = sink
            .publish_verified_blob(&part, "../escape.exe", "application/octet-stream", &hash)
            .expect_err("must reject unix traversal");
        assert!(matches!(err2, SinkError::PermissionDenied(_)));
    }

    #[test]
    fn resolve_source_meta_rejects_directories_and_oversized_files() {
        let tmp = TempDir::new().expect("temp dir");
        let sink = DesktopBlobSink::with_inbox_dir(tmp.path().join("inbox"), false).expect("sink");

        // Reject directory
        let sub_dir = tmp.path().join("folder");
        fs::create_dir(&sub_dir).expect("mkdir");
        let dir_err = sink
            .resolve_source_meta(sub_dir.to_str().unwrap())
            .expect_err("directories must be rejected");
        assert!(matches!(dir_err, SinkError::Io(_)));

        // Accept regular file
        let file_path = tmp.path().join("ok.bin");
        fs::write(&file_path, b"abcdef").expect("write");
        assert_eq!(
            sink.resolve_source_meta(file_path.to_str().unwrap())
                .expect("valid file"),
            6
        );

        // Verify > 4 GiB rejection via metadata size helper
        assert_eq!(
            validate_file_size(MAX_FILE_SIZE_BYTES).expect("exact 4 GiB allowed"),
            MAX_FILE_SIZE_BYTES
        );
        let over_err =
            validate_file_size(MAX_FILE_SIZE_BYTES + 1).expect_err("4 GiB + 1 must fail");
        assert!(matches!(over_err, SinkError::Io(_)));
    }

    #[test]
    fn blob_reader_random_access_and_exists_check() {
        let tmp = TempDir::new().expect("temp dir");
        let sink = DesktopBlobSink::with_inbox_dir(tmp.path().join("inbox"), false).expect("sink");
        let file_path = tmp.path().join("sample.dat");
        fs::write(&file_path, b"0123456789abcdef").expect("write");
        let loc = file_path.to_str().unwrap();

        assert!(sink.blob_exists_with_size(loc, 16));
        assert!(!sink.blob_exists_with_size(loc, 15));
        assert!(!sink.blob_exists_with_size("", 0));
        assert!(!sink.blob_exists_with_size(tmp.path().to_str().unwrap(), 0));

        let mut reader = sink.open_blob_reader(loc).expect("open reader");
        assert_eq!(reader.len(), 16);
        let mut buf = [0u8; 4];
        let n = reader.read_at(10, &mut buf).expect("read_at");
        assert_eq!(n, 4);
        assert_eq!(&buf, b"abcd");

        let eof = reader.read_at(16, &mut buf).expect("read_at eof");
        assert_eq!(eof, 0);
    }

    #[test]
    fn resolve_inbox_dir_ends_with_transferencia_local() {
        let resolved = resolve_inbox_dir().expect("resolve inbox dir");
        assert_eq!(
            resolved.path.file_name().and_then(|n| n.to_str()),
            Some(INBOX_FOLDER_NAME)
        );
    }

    #[test]
    fn open_received_file_reveals_folder_for_dangerous_extensions_instead_of_executing() {
        let tmp = TempDir::new().expect("temp dir");
        let expected_folder = dunce::canonicalize(tmp.path()).expect("canonical tmp");

        let dangerous_names = [
            "setup.exe",
            "INSTALLER.EXE",
            "run.bat",
            "script.cmd",
            "payload.ps1",
            "Payload.Ps1",
            "macro.vbs",
            "encoded.vbe",
            "dropper.js",
            "dropper.jse",
            "shortcut.lnk",
            "screensaver.scr",
            "package.msi",
            "legacy.com",
            "tweaks.reg",
            "app.hta",
        ];

        for name in dangerous_names {
            let file_path = tmp.path().join(name);
            fs::write(&file_path, b"dummy").expect("write dummy executable");

            assert!(
                is_dangerous_executable_extension(&file_path),
                "expected {name} to be flagged as dangerous"
            );

            let mut opened_target: Option<PathBuf> = None;
            let outcome = open_received_file_with_opener(&file_path, |target| {
                opened_target = Some(target.to_path_buf());
                Ok(())
            })
            .expect("dangerous file should reveal containing folder without error");

            assert_eq!(
                outcome,
                OpenFileOutcome::RevealedContainingFolder {
                    folder: expected_folder.clone(),
                },
                "expected RevealedContainingFolder for {name}"
            );
            assert_eq!(
                opened_target.as_deref(),
                Some(expected_folder.as_path()),
                "opener must receive containing directory, NEVER executable file {name}"
            );
        }

        // Safe non-executable files still open directly.
        let safe_path = tmp.path().join("documento.pdf");
        fs::write(&safe_path, b"%PDF-1.7").expect("write pdf");
        assert!(!is_dangerous_executable_extension(&safe_path));

        let mut safe_opened: Option<PathBuf> = None;
        let safe_outcome = open_received_file_with_opener(&safe_path, |target| {
            safe_opened = Some(target.to_path_buf());
            Ok(())
        })
        .expect("safe file should open directly");
        assert_eq!(safe_outcome, OpenFileOutcome::OpenedFile);
        assert_eq!(
            safe_opened.as_deref(),
            Some(dunce::canonicalize(&safe_path).unwrap().as_path())
        );
    }
}
