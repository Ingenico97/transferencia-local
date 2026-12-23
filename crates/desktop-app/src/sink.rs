use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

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
        StorageError::PathEscape => SinkError::PermissionDenied(
            "Ruta rechazada: escapa de la carpeta buzón o atraviesa un enlace simbólico".into(),
        ),
        StorageError::NotFound => SinkError::NotFound("Archivo no encontrado".into()),
        e if e.is_insufficient_space() => SinkError::DiskFull("Sin espacio en el disco".into()),
        StorageError::Io(io_err) => SinkError::from(io_err),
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
#[derive(Debug)]
pub struct DesktopBlobSink {
    /// Can change while running, from the settings.
    inbox_dir: RwLock<PathBuf>,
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
        Ok(Self {
            inbox_dir: RwLock::new(prepare_inbox(&inbox_dir)?),
            used_fallback,
        })
    }

    /// Canonicalized, `dunce`-simplified path to the inbox folder.
    pub fn inbox_dir(&self) -> PathBuf {
        self.inbox_dir
            .read()
            .map_or_else(|e| e.into_inner().clone(), |g| g.clone())
    }

    /// New files go to `dir` from now on; the ones already received stay where they are.
    pub fn set_inbox_dir(&self, dir: &Path) -> Result<PathBuf, SinkError> {
        let ready = prepare_inbox(dir)?;
        // Better to know now than when a file arrives.
        let probe = ready.join(format!(".prueba_{}", uuid::Uuid::now_v7().simple()));
        fs::write(&probe, b"")?;
        let _ = fs::remove_file(&probe);
        match self.inbox_dir.write() {
            Ok(mut g) => *g = ready.clone(),
            Err(e) => *e.into_inner() = ready.clone(),
        }
        Ok(ready)
    }

    /// Returns `true` if `%USERPROFILE%\Transferencia local` was used because `document_dir()`
    /// was unavailable.
    pub fn used_fallback(&self) -> bool {
        self.used_fallback
    }
}

/// The reason alone, without the English category that the error type puts first.
pub fn plain_reason(e: &SinkError) -> String {
    match e {
        SinkError::Io(m)
        | SinkError::PermissionDenied(m)
        | SinkError::NotFound(m)
        | SinkError::DiskFull(m) => m.clone(),
    }
}

fn prepare_inbox(dir: &Path) -> Result<PathBuf, SinkError> {
    fs::create_dir_all(dir)?;
    let canonical = dunce::canonicalize(dir)?;
    let meta = fs::symlink_metadata(&canonical)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(SinkError::PermissionDenied(
            "La carpeta de recibidos no es válida".into(),
        ));
    }
    Ok(canonical)
}

/// Mark a received file like a browser download ("Mark of the Web"), so SmartScreen and Office
/// Protected View treat it with care. Best effort: FAT/exFAT drives cannot store the mark.
#[cfg(windows)]
fn mark_as_received(path: &Path) {
    let mut stream = path.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    if let Err(e) = fs::write(PathBuf::from(stream), b"[ZoneTransfer]\r\nZoneId=3\r\n") {
        tracing::warn!("could not mark a received file: {e}");
    }
}

#[cfg(not(windows))]
fn mark_as_received(_path: &Path) {}

impl DesktopBlobSink {
    /// Move a staging file into the inbox. Used directly for this PC's own screenshots.
    pub fn publish_own_file(
        &self,
        staging_path: &Path,
        sanitized_name: &str,
        blake3: &[u8; 32],
    ) -> Result<String, SinkError> {
        let published =
            publish_staging_to_dir(staging_path, &self.inbox_dir(), sanitized_name, blake3)
                .map_err(map_storage_error)?;
        let simplified = dunce::simplified(&published);
        simplified
            .to_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| SinkError::Io("La ruta publicada contiene UTF-8 inválido".into()))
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
        let locator = self.publish_own_file(staging_path, sanitized_name, blake3)?;
        mark_as_received(Path::new(&locator));
        Ok(locator)
    }

    fn destination_dir(&self) -> Option<PathBuf> {
        Some(self.inbox_dir())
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

/// Types opened directly by "Abrir archivo": photos, video, audio and plain documents. Everything
/// else (programs, scripts, installers, shortcuts, archives, web pages, macro-enabled documents
/// and unknown types) is only shown selected in its folder.
const DIRECT_OPEN_EXTENSIONS: &[&str] = &[
    // Images
    "png", "jpg", "jpeg", "gif", "bmp", "webp", "heic", "heif", "avif", "tif", "tiff",
    // Video
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "3gp", "mpg", "mpeg",
    // Audio
    "mp3", "wav", "ogg", "opus", "m4a", "aac", "flac", "amr",
    // Documents
    "pdf", "txt", "csv", "docx", "xlsx", "pptx", "odt", "ods", "odp", "epub",
];

/// Outcome of [`open_received_file`], so the UI can explain why a file was not opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenFileOutcome {
    /// Opened with the default program.
    OpenedFile,
    /// Not a known safe type: File Explorer shows it selected instead.
    RevealedInFolder,
}

/// Returns `true` if `path` has one of the [`DIRECT_OPEN_EXTENSIONS`].
pub fn can_open_directly(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            DIRECT_OPEN_EXTENSIONS
                .iter()
                .any(|safe| ext.eq_ignore_ascii_case(safe))
        })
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

    let canonical = dunce::canonicalize(path)?;
    let clean_file = dunce::simplified(&canonical).to_path_buf();
    let outcome = if can_open_directly(&clean_file) {
        OpenFileOutcome::OpenedFile
    } else {
        OpenFileOutcome::RevealedInFolder
    };
    Ok((clean_file, outcome))
}

fn open_received_file_with<F>(path: &Path, act: F) -> Result<OpenFileOutcome, SinkError>
where
    F: FnOnce(&Path, &OpenFileOutcome) -> Result<(), SinkError>,
{
    let (target, outcome) = resolve_open_received_target(path)?;
    act(&target, &outcome)?;
    Ok(outcome)
}

/// Open a received or sent file with its default program if its type is known to be safe;
/// otherwise show it selected in File Explorer without running anything.
pub fn open_received_file(path: &Path) -> Result<OpenFileOutcome, SinkError> {
    open_received_file_with(path, |target, outcome| match outcome {
        OpenFileOutcome::OpenedFile => open::that_detached(target).map_err(SinkError::from),
        OpenFileOutcome::RevealedInFolder => reveal_in_folder(target),
    })
}

/// Show a file selected in File Explorer.
pub fn reveal_received_file(path: &Path) -> Result<(), SinkError> {
    let (target, _) = resolve_open_received_target(path)?;
    reveal_in_folder(&target)
}

/// Move a file to the Recycle Bin.
#[cfg(windows)]
pub fn recycle_file(path: &Path) -> Result<(), SinkError> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW,
    };

    let (target, _) = resolve_open_received_target(path)?;
    // The list of paths ends with two NULs.
    let from: Vec<u16> = target.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut operation = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT
            | FOF_WANTNUKEWARNING)
            .0 as u16,
        ..Default::default()
    };
    // SAFETY: `from` is a double-NUL-terminated list that outlives the call.
    let code = unsafe { SHFileOperationW(&mut operation) };
    if code != 0 || operation.fAnyOperationsAborted.as_bool() {
        return Err(SinkError::Io(format!("Windows no pudo moverlo (código {code})")));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn recycle_file(_path: &Path) -> Result<(), SinkError> {
    Err(SinkError::Io("no disponible en este sistema".into()))
}

#[cfg(windows)]
fn reveal_in_folder(file: &Path) -> Result<(), SinkError> {
    use std::os::windows::process::CommandExt;

    let explorer = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("explorer.exe"))
        .unwrap_or_else(|| PathBuf::from("explorer.exe"));
    // Explorer parses this argument itself. Windows file names cannot contain quotes, so the
    // quoted path cannot end early.
    let mut argument = std::ffi::OsString::from("/select,\"");
    argument.push(file);
    argument.push("\"");
    std::process::Command::new(explorer)
        .raw_arg(argument)
        .spawn()?;
    Ok(())
}

#[cfg(not(windows))]
fn reveal_in_folder(file: &Path) -> Result<(), SinkError> {
    let folder = file
        .parent()
        .ok_or_else(|| SinkError::NotFound("No se encontró la carpeta del archivo".into()))?;
    open::that_detached(folder).map_err(SinkError::from)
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
    fn only_known_safe_types_are_opened_directly() {
        let tmp = TempDir::new().expect("temp dir");
        let run = |name: &str| {
            let file_path = tmp.path().join(name);
            fs::write(&file_path, b"dummy").expect("write dummy file");
            let mut opened: Option<PathBuf> = None;
            let outcome = open_received_file_with(&file_path, |target, _| {
                opened = Some(target.to_path_buf());
                Ok(())
            })
            .expect("resolve target");
            assert_eq!(opened, Some(dunce::canonicalize(&file_path).unwrap()));
            outcome
        };

        for name in [
            "setup.exe", "INSTALLER.EXE", "run.bat", "payload.Ps1", "dropper.js", "shortcut.lnk",
            "package.msi", "app.hta",
            // Missing from the v0.1.0 block list.
            "tool.jar", "script.wsf", "disk.iso", "help.chm", "panel.cpl", "macro.docm",
            "link.url", "store.appx", "page.html", "drawing.svg", "files.zip", "sin_extension",
            "foto.jpg.exe",
        ] {
            assert_eq!(run(name), OpenFileOutcome::RevealedInFolder, "{name}");
        }
        for name in ["foto.JPG", "video.mp4", "nota de voz.ogg", "documento.pdf", "tabla.xlsx"] {
            assert_eq!(run(name), OpenFileOutcome::OpenedFile, "{name}");
        }
    }

    #[test]
    #[cfg(windows)]
    fn received_files_carry_the_mark_of_the_web_but_own_captures_do_not() {
        let staging = TempDir::new().expect("staging dir");
        let inbox = TempDir::new().expect("inbox dir");
        let sink = DesktopBlobSink::with_inbox_dir(inbox.path().to_path_buf(), false).unwrap();
        let mark = |locator: &str| fs::read_to_string(format!("{locator}:Zone.Identifier"));

        let (part, hash) = write_temp_staging(staging.path(), "a.part", b"received");
        let received = sink
            .publish_verified_blob(&part, "programa.exe", "application/octet-stream", &hash)
            .unwrap();
        assert!(mark(&received).unwrap().contains("ZoneId=3"));
        assert_eq!(fs::read(&received).unwrap(), b"received");
        assert!(sink.blob_exists_with_size(&received, 8));

        let (part, hash) = write_temp_staging(staging.path(), "b.part", b"own");
        let own = sink.publish_own_file(&part, "captura.png", &hash).unwrap();
        assert!(mark(&own).is_err());
    }
}
