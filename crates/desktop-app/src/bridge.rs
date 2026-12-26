//! Local bridge: a small HTTP server for programs on this same PC. It is off by default, listens
//! only on `127.0.0.1` and asks for the token stored in `bridge_token`.
//!
//! What it sends goes through the same engine calls as the window, so it is saved, shown and
//! synchronized the same way.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use core_storage::{
    check_free_space, copy_with_blake3_and_sync, device_id_from_hex, msg_id_from_uuid_string,
    msg_id_to_uuid_string, sanitize_filename, BlobState, DeviceId, LocalBlobEntry, MessageBody,
    MessageRecord, StorageError, MAX_CAPTION_BYTES, MAX_FILE_SIZE_BYTES, MAX_LIST_MESSAGES_LIMIT,
};
use core_sync::{BlobSink, LocalChatEngine, SinkError, SyncError};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tracing::{info, warn};
use zeroize::Zeroizing;

use crate::sink::{plain_reason, validate_source_file_meta, DesktopBlobSink};

pub const TOKEN_FILE: &str = "bridge_token";
const TOKEN_BYTES: usize = 32;
const MAX_MESSAGE_BODY: usize = 128 * 1024;
const MAX_FILE_BODY: usize = 16 * 1024;
const MAX_CONCURRENT: usize = 8;
/// Open connections, with a request or not. More than these wait their turn.
const MAX_CONNECTIONS: usize = 64;
/// To send the headers of a request, also the next one of a connection left open.
const HEADER_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
const DEFAULT_LIMIT: usize = 50;
/// To receive a request and to answer a query. Work that sends something has no limit: cutting it
/// halfway could send it anyway, and a retry would send it twice.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long open requests can hold a stop or a change of port.
const STOP_GRACE: Duration = Duration::from_millis(1_000);
const JOBS_GRACE: Duration = Duration::from_millis(500);

type Token = Zeroizing<String>;
type Entry = (MessageRecord, Option<LocalBlobEntry>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeStatus {
    Off,
    Starting,
    On(u16),
    Failed(String),
}

/// Starts, moves and stops the server while the app is running.
pub struct BridgeController {
    /// Port to listen on, or `None` for off. Dropping it ends the supervisor.
    want: watch::Sender<Option<u16>>,
    shared: Arc<Shared>,
    supervisor: JoinHandle<()>,
}

struct Shared {
    engine: LocalChatEngine,
    sink: Arc<DesktopBlobSink>,
    data_dir: PathBuf,
    staging_dir: PathBuf,
    token: RwLock<Option<Token>>,
    status: Mutex<BridgeStatus>,
    /// One permit per request being served, also across changes of port.
    slots: Arc<Semaphore>,
    changed: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn set_status(&self, status: BridgeStatus) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = status;
        (self.changed)();
    }

    fn token_path(&self) -> PathBuf {
        self.data_dir.join(TOKEN_FILE)
    }

    /// Read the token, or create it the first time.
    fn load_token(&self) -> io::Result<()> {
        let mut slot = self.token.write().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            let path = self.token_path();
            let token = match fs::read_to_string(&path).map(Zeroizing::new) {
                Ok(text) if is_token(text.trim()) => Zeroizing::new(text.trim().to_owned()),
                Ok(_) => new_token(),
                Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidData) => {
                    new_token()
                }
                Err(e) => return Err(e),
            };
            // Written again even if it was valid, to restore its permissions.
            write_token(&path, &token)?;
            *slot = Some(token);
        }
        Ok(())
    }
}

impl BridgeController {
    /// `changed` is called when the status changes, to redraw.
    pub fn new(
        rt: &tokio::runtime::Handle,
        engine: LocalChatEngine,
        sink: Arc<DesktopBlobSink>,
        data_dir: PathBuf,
        staging_dir: PathBuf,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            engine,
            sink,
            data_dir,
            staging_dir,
            token: RwLock::new(None),
            status: Mutex::new(BridgeStatus::Off),
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT)),
            changed: Box::new(changed),
        });
        let (want, wanted) = watch::channel(None);
        let supervisor = rt.spawn(supervise(Arc::clone(&shared), wanted));
        Self {
            want,
            shared,
            supervisor,
        }
    }

    /// Listen on `port`, or stop with `None`. Does nothing if that was already asked.
    pub fn set(&self, port: Option<u16>) {
        self.want.send_if_modified(|current| {
            let different = *current != port;
            *current = port;
            different
        });
    }

    pub fn status(&self) -> BridgeStatus {
        self.shared
            .status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn token(&self) -> Option<Token> {
        self.shared
            .token
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replace the token. The previous one stops working at once.
    pub fn rotate_token(&self) -> io::Result<()> {
        let mut slot = self.shared.token.write().unwrap_or_else(|e| e.into_inner());
        let token = new_token();
        write_token(&self.shared.token_path(), &token)?;
        *slot = Some(token);
        info!("local bridge token replaced");
        Ok(())
    }

    /// Stop listening and give what is being saved a moment to finish.
    pub async fn close(self) {
        drop(self.want);
        let _ = self.supervisor.await;
        let _ = tokio::time::timeout(
            JOBS_GRACE,
            self.shared.slots.acquire_many(MAX_CONCURRENT as u32),
        )
        .await;
    }
}

async fn supervise(shared: Arc<Shared>, mut wanted: watch::Receiver<Option<u16>>) {
    let mut running: Option<Server> = None;
    loop {
        let port = *wanted.borrow_and_update();
        if port.is_none() || running.as_ref().map(|s| s.asked_port) != port {
            if let Some(server) = running.take() {
                server.stop().await;
            }
            match port {
                None => shared.set_status(BridgeStatus::Off),
                Some(port) => {
                    shared.set_status(BridgeStatus::Starting);
                    match Server::start(Arc::clone(&shared), port).await {
                        Ok(server) => {
                            info!("local bridge listening on 127.0.0.1:{}", server.port);
                            shared.set_status(BridgeStatus::On(server.port));
                            running = Some(server);
                        }
                        Err(reason) => {
                            warn!("local bridge not started: {reason}");
                            shared.set_status(BridgeStatus::Failed(reason));
                        }
                    }
                }
            }
        }
        if wanted.changed().await.is_err() {
            break;
        }
    }
    if let Some(server) = running {
        server.stop().await;
    }
    shared.set_status(BridgeStatus::Off);
}

struct Server {
    asked_port: u16,
    port: u16,
    bridge: Arc<Bridge>,
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Server {
    async fn start(shared: Arc<Shared>, asked_port: u16) -> Result<Self, String> {
        let for_token = Arc::clone(&shared);
        tokio::task::spawn_blocking(move || for_token.load_token())
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("No se pudo preparar el token: {e}"))?;

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, asked_port)))
            .await
            .map_err(|e| match e.kind() {
                io::ErrorKind::AddrInUse => {
                    format!("Otro programa ya usa el puerto {asked_port}. Elige otro.")
                }
                io::ErrorKind::PermissionDenied => {
                    format!("Windows no permite usar el puerto {asked_port}. Elige otro.")
                }
                _ => format!("No se pudo usar el puerto {asked_port}: {e}"),
            })?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();

        let bridge = Arc::new(Bridge {
            shared,
            port,
            closed: Arc::new(AtomicBool::new(false)),
        });
        let (shutdown, mut stop) = watch::channel(false);
        let app = router(Arc::clone(&bridge));
        let task = tokio::spawn(async move {
            let connections = GracefulShutdown::new();
            let room = Arc::new(Semaphore::new(MAX_CONNECTIONS));
            loop {
                let accept = async {
                    let permit = Arc::clone(&room).acquire_owned().await;
                    (permit, listener.accept().await)
                };
                let (permit, accepted) = tokio::select! {
                    _ = stop.wait_for(|stop| *stop) => break,
                    next = accept => next,
                };
                let stream = match accepted {
                    Ok((stream, _)) => stream,
                    Err(e) => {
                        warn!("local bridge could not accept a connection: {e}");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                };
                let mut http = http1::Builder::new();
                http.timer(TokioTimer::new()).header_read_timeout(HEADER_TIMEOUT);
                let service = TowerToHyperService::new(app.clone());
                let serving = connections.watch(http.serve_connection(TokioIo::new(stream), service));
                tokio::spawn(async move {
                    let _permit = permit;
                    let _ = serving.await;
                });
            }
            drop(listener);
            connections.shutdown().await;
        });
        Ok(Self {
            asked_port,
            port,
            bridge,
            shutdown,
            task,
        })
    }

    async fn stop(mut self) {
        // Connections that outlive the grace period cannot start anything new.
        self.bridge.closed.store(true, Ordering::SeqCst);
        let _ = self.shutdown.send(true);
        if tokio::time::timeout(STOP_GRACE, &mut self.task).await.is_err() {
            self.task.abort();
            let _ = self.task.await;
        }
        info!("local bridge stopped");
    }
}

/// State of one listening server.
struct Bridge {
    shared: Arc<Shared>,
    port: u16,
    closed: Arc<AtomicBool>,
}

fn router(bridge: Arc<Bridge>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route(
            "/messages",
            get(list_messages)
                .merge(post(send_message).layer(DefaultBodyLimit::max(MAX_MESSAGE_BODY))),
        )
        .route(
            "/files",
            post(send_file).layer(DefaultBodyLimit::max(MAX_FILE_BODY)),
        )
        .fallback(|| async { ApiError::new(StatusCode::NOT_FOUND, "Esa dirección no existe") })
        .method_not_allowed_fallback(|| async {
            ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "Método no permitido aquí")
        })
        .layer(middleware::from_fn_with_state(Arc::clone(&bridge), guard))
        .with_state(bridge)
}

// ---------------------------------------------------------------------------------------------
// Errors

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn internal(detail: impl std::fmt::Display) -> Self {
        warn!("local bridge request failed: {detail}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "Error interno")
    }

    fn closing() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "El puente se está cerrando")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

impl From<io::Error> for ApiError {
    fn from(e: io::Error) -> Self {
        // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION
        if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) {
            return Self::new(
                StatusCode::LOCKED,
                "Otro programa tiene abierto el archivo. Ciérralo y reintenta.",
            );
        }
        SinkError::from(e).into()
    }
}

impl From<SinkError> for ApiError {
    fn from(e: SinkError) -> Self {
        let status = match &e {
            SinkError::NotFound(_) => StatusCode::NOT_FOUND,
            SinkError::PermissionDenied(_) => StatusCode::FORBIDDEN,
            SinkError::DiskFull(_) => StatusCode::INSUFFICIENT_STORAGE,
            SinkError::Io(_) => return Self::internal(e),
        };
        Self::new(status, plain_reason(&e))
    }
}

impl From<StorageError> for ApiError {
    fn from(e: StorageError) -> Self {
        match e {
            e if e.is_insufficient_space() => Self::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "No hay espacio suficiente en el disco",
            ),
            StorageError::Io(e) => e.into(),
            StorageError::LimitExceeded("file_size") => {
                Self::new(StatusCode::PAYLOAD_TOO_LARGE, "El archivo supera los 4 GiB")
            }
            e => Self::internal(e),
        }
    }
}

impl From<SyncError> for ApiError {
    fn from(e: SyncError) -> Self {
        match e {
            SyncError::Storage(e) => e.into(),
            SyncError::Sink(e) => e.into(),
            SyncError::Io(e) => e.into(),
            e => Self::internal(e),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Checks before every request

async fn guard(State(bridge): State<Arc<Bridge>>, mut req: Request, next: Next) -> Response {
    let mut response = match admit(&bridge, &req) {
        Ok(slot) => {
            // Shared with the work that sends something, which can outlive its connection.
            let slot = Arc::new(slot);
            req.extensions_mut().insert(Arc::clone(&slot));
            next.run(req).await
        }
        Err(e) => e.into_response(),
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // Every answer is JSON. Without the charset, Windows PowerShell 5.1 breaks accents.
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    response
}

fn admit(bridge: &Bridge, req: &Request) -> Result<OwnedSemaphorePermit, ApiError> {
    let headers = req.headers();
    if headers.contains_key(header::ORIGIN) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "No se aceptan peticiones desde páginas web",
        ));
    }
    let host = only(headers, header::HOST);
    let target = req.uri().authority().map(|a| a.as_str());
    if !host.is_some_and(|h| is_own_host(h, bridge.port))
        || !target.is_none_or(|t| is_own_host(t, bridge.port))
    {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "Host no permitido"));
    }
    if req.method() == Method::POST && !is_json(headers) {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Usa Content-Type: application/json",
        ));
    }
    if !is_authorized(&bridge.shared, headers) {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "Falta el token o no es válido",
        ));
    }
    if bridge.closed.load(Ordering::SeqCst) {
        return Err(ApiError::closing());
    }
    Arc::clone(&bridge.shared.slots)
        .try_acquire_owned()
        .map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "Hay demasiadas peticiones a la vez. Reintenta.",
            )
        })
}

/// The value of a header that must appear exactly once.
fn only(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    values.next().is_none().then_some(value)?.to_str().ok()
}

fn is_own_host(host: &str, port: u16) -> bool {
    host.rsplit_once(':').is_some_and(|(name, p)| {
        p == port.to_string() && (name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost"))
    })
}

fn is_json(headers: &HeaderMap) -> bool {
    only(headers, header::CONTENT_TYPE).is_some_and(|value| {
        let mime = value.split(';').next().unwrap_or_default().trim();
        mime.eq_ignore_ascii_case("application/json")
    })
}

fn is_authorized(shared: &Shared, headers: &HeaderMap) -> bool {
    let Some((scheme, given)) =
        only(headers, header::AUTHORIZATION).and_then(|value| value.split_once(' '))
    else {
        return false;
    };
    let token = shared.token.read().unwrap_or_else(|e| e.into_inner());
    scheme.eq_ignore_ascii_case("bearer")
        && token
            .as_ref()
            .is_some_and(|t| bool::from(t.as_bytes().ct_eq(given.trim().as_bytes())))
}

// ---------------------------------------------------------------------------------------------
// Endpoints

fn slot_of(req: &Request) -> Option<Arc<OwnedSemaphorePermit>> {
    req.extensions().get().cloned()
}

async fn read_json<T: DeserializeOwned>(req: Request) -> Result<T, ApiError> {
    let body = tokio::time::timeout(REQUEST_TIMEOUT, Bytes::from_request(req, &()))
        .await
        .map_err(|_| ApiError::new(StatusCode::REQUEST_TIMEOUT, "La petición tardó demasiado"))?
        .map_err(|e| match e.status() {
            StatusCode::PAYLOAD_TOO_LARGE => ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "La petición es demasiado grande",
            ),
            _ => ApiError::bad("No se pudo leer la petición"),
        })?;
    serde_json::from_slice(&body).map_err(|e| ApiError::bad(format!("JSON no válido: {e}")))
}

/// Run work that sends something to its end even if the program that asked hangs up.
async fn finish<T: Send + 'static>(
    slot: Option<Arc<OwnedSemaphorePermit>>,
    work: impl std::future::Future<Output = Result<T, ApiError>> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::spawn(async move {
        let _slot = slot;
        work.await
    })
    .await
    .map_err(ApiError::internal)?
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(ApiError::internal)?
}

async fn in_time<T>(
    work: impl std::future::Future<Output = Result<T, ApiError>>,
) -> Result<T, ApiError> {
    tokio::time::timeout(REQUEST_TIMEOUT, work)
        .await
        .map_err(|_| ApiError::new(StatusCode::GATEWAY_TIMEOUT, "La consulta tardó demasiado"))?
}

async fn health(State(bridge): State<Arc<Bridge>>) -> Result<Response, ApiError> {
    in_time(async {
        let engine = &bridge.shared.engine;
        let info = engine.local_info();
        let peers = engine.list_peers().await?;
        let storage = engine.storage();
        let last_seq = blocking(move || Ok(storage.version_vector()?)).await?;
        let last = |id: &DeviceId| last_seq.get(id).copied().unwrap_or(0);
        let peers: Vec<_> = peers
            .iter()
            .map(|p| {
                json!({
                    "device_id": hex::encode(p.device_id),
                    "display_name": p.display_name,
                    "online": p.online,
                    "last_origin_seq": last(&p.device_id),
                })
            })
            .collect();
        Ok(Json(json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "device_id": hex::encode(info.device_id),
            "display_name": info.display_name,
            "sync_port": info.sync_port,
            "last_origin_seq": last(&info.device_id),
            "peers": peers,
        }))
        .into_response())
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewMessage {
    text: String,
}

async fn send_message(
    State(bridge): State<Arc<Bridge>>,
    req: Request,
) -> Result<Response, ApiError> {
    let slot = slot_of(&req);
    let NewMessage { text } = read_json(req).await?;
    if text.trim().is_empty() {
        return Err(ApiError::bad("El texto está vacío"));
    }
    if text.len() > core_storage::MAX_TEXT_MESSAGE_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "El texto supera los 65536 bytes",
        ));
    }
    let entry = finish(slot, async move {
        let record = bridge.shared.engine.send_text(text).await?;
        describe(&bridge.shared, vec![(record, None)]).await
    })
    .await?;
    Ok((StatusCode::CREATED, Json(entry.into_iter().next())).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewFile {
    path: String,
    #[serde(default)]
    caption: Option<String>,
    /// Send a copy kept in the received files folder, so the original can be deleted or changed.
    #[serde(default = "yes")]
    copy_to_inbox: bool,
}

fn yes() -> bool {
    true
}

async fn send_file(State(bridge): State<Arc<Bridge>>, req: Request) -> Result<Response, ApiError> {
    let slot = slot_of(&req);
    let NewFile {
        path,
        caption,
        copy_to_inbox,
    } = read_json(req).await?;
    if caption.as_ref().is_some_and(|c| c.len() > MAX_CAPTION_BYTES) {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("El comentario supera los {MAX_CAPTION_BYTES} bytes"),
        ));
    }
    let entry = finish(slot, async move {
        let shared = Arc::clone(&bridge.shared);
        let closed = Arc::clone(&bridge.closed);
        let (locator, name) =
            blocking(move || prepare_file(&shared, &path, copy_to_inbox, &closed)).await?;
        if bridge.closed.load(Ordering::SeqCst) {
            discard_copy(copy_to_inbox, &locator);
            return Err(ApiError::closing());
        }
        let sent = bridge
            .shared
            .engine
            .send_attachment(locator.clone(), name, None, caption)
            .await;
        let (record, blob) = match sent {
            Ok(sent) => sent,
            Err(e) => {
                discard_copy(copy_to_inbox, &locator);
                return Err(e.into());
            }
        };
        describe(&bridge.shared, vec![(record, Some(blob))]).await
    })
    .await?;
    Ok((StatusCode::CREATED, Json(entry.into_iter().next())).into_response())
}

/// Remove the copy made for a message that was not sent. Copies always get a name of their own, so
/// this never touches a file that was already there.
fn discard_copy(is_copy: bool, locator: &str) {
    if is_copy {
        let _ = fs::remove_file(locator);
    }
}

/// Check the file and, unless the original is to be used, copy it to the received files folder.
/// Returns its location and the name to show.
fn prepare_file(
    shared: &Shared,
    given: &str,
    copy_to_inbox: bool,
    closed: &AtomicBool,
) -> Result<(String, String), ApiError> {
    let (path, file) = open_source(shared, given)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ApiError::bad("El nombre del archivo no es válido"))?
        .to_owned();
    if !copy_to_inbox {
        let locator = path
            .to_str()
            .ok_or_else(|| ApiError::bad("La ruta no es válida"))?;
        return Ok((locator.to_owned(), name));
    }

    let size = file.metadata()?.len();
    fs::create_dir_all(&shared.staging_dir)?;
    check_free_space(&shared.staging_dir, size)?;
    check_free_space(&shared.sink.inbox_dir(), size)?;
    // With this extension the engine removes it if the app is cut off halfway.
    let staging = shared
        .staging_dir
        .join(format!("puente_{}.part", uuid::Uuid::now_v7().simple()));
    let published = copy_to(&staging, file, closed).and_then(|hash| {
        let safe_name = sanitize_filename(&name, &hash);
        Ok(shared.sink.publish_own_file(&staging, &safe_name, &hash)?)
    });
    // Already gone if it was moved.
    let _ = fs::remove_file(&staging);
    Ok((published?, name))
}

fn copy_to(staging: &Path, source: File, closed: &AtomicBool) -> Result<[u8; 32], ApiError> {
    let mut source = Interruptible {
        inner: source,
        closed,
    };
    let mut dest = File::create_new(staging)?;
    match copy_with_blake3_and_sync(&mut source, &mut dest, MAX_FILE_SIZE_BYTES) {
        Ok((hash, _)) => Ok(hash),
        Err(_) if closed.load(Ordering::SeqCst) => Err(ApiError::closing()),
        Err(e) => Err(e.into()),
    }
}

/// Reader that stops when the bridge closes, so a large copy does not hold the app open.
struct Interruptible<'a> {
    inner: File,
    closed: &'a AtomicBool,
}

impl Read for Interruptible<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(io::Error::other("bridge closed"));
        }
        self.inner.read(buf)
    }
}

/// Open a file named by another program, if it is a regular file on a local disk that is not part
/// of the app's own data. Returns its real location.
fn open_source(shared: &Shared, given: &str) -> Result<(PathBuf, File), ApiError> {
    check_path_shape(given)?;
    let path = Path::new(given);
    if is_network_drive(path) {
        return Err(ApiError::bad("No se aceptan unidades de red"));
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_symlink() && !meta.is_file() {
        return Err(ApiError::bad("La ruta no es de un archivo"));
    }
    if meta.len() > MAX_FILE_SIZE_BYTES {
        return Err(StorageError::LimitExceeded("file_size").into());
    }
    validate_source_file_meta(path)?;

    // A link in a parent folder can lead anywhere: what counts is where the file really is.
    let real = fs::canonicalize(path)?;
    if !is_local_disk(&real) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "El archivo no está en un disco de este PC",
        ));
    }
    let own_data = fs::canonicalize(&shared.data_dir)?;
    let inbox = fs::canonicalize(shared.sink.inbox_dir())?;
    if real.starts_with(&own_data) && !real.starts_with(&inbox) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "No se envían los archivos internos de la app",
        ));
    }
    let mut file = File::open(&real)?;
    // A lock on part of the file only shows when reading.
    let _ = file.read(&mut [0u8; 1])?;
    io::Seek::rewind(&mut file)?;
    Ok((dunce::simplified(&real).to_path_buf(), file))
}

/// Reject by its text alone any path that is not `C:\…`, before touching the disk or the network.
fn check_path_shape(given: &str) -> Result<(), ApiError> {
    if given.is_empty() || given.chars().any(char::is_control) {
        return Err(ApiError::bad("La ruta no es válida"));
    }
    let is_slash = |b: Option<&u8>| matches!(b, Some(b'\\' | b'/'));
    let bytes = given.as_bytes();
    if is_slash(bytes.first()) && is_slash(bytes.get(1)) {
        return Err(ApiError::bad("No se aceptan rutas de red ni de dispositivo"));
    }
    let path = Path::new(given);
    if !path.is_absolute() {
        return Err(ApiError::bad("La ruta debe ser completa, como C:\\carpeta\\archivo.png"));
    }
    if cfg!(windows) {
        for part in path.components() {
            let Component::Normal(name) = part else {
                continue;
            };
            let name = name.to_string_lossy();
            // `file.txt:other` is a hidden stream inside a file.
            if name.contains(':') || is_device_name(&name) {
                return Err(ApiError::bad("La ruta no es de un archivo normal"));
            }
        }
    }
    Ok(())
}

/// Names that Windows reserves for devices, with or without extension.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].iter().any(|port| {
            stem.strip_prefix(port).is_some_and(|n| {
                matches!(n, "¹" | "²" | "³") || (n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
            })
        })
}

fn is_local_disk(real: &Path) -> bool {
    match real.components().next() {
        Some(Component::Prefix(p)) => {
            matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) && !is_network_drive(real)
        }
        _ => !cfg!(windows),
    }
}

#[cfg(windows)]
fn is_network_drive(path: &Path) -> bool {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;

    const DRIVE_REMOTE: u32 = 4;
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    let root = HSTRING::from(format!("{}:\\", char::from(letter)));
    // SAFETY: `root` is a NUL-terminated string that outlives the call.
    unsafe { GetDriveTypeW(&root) == DRIVE_REMOTE }
}

#[cfg(not(windows))]
fn is_network_drive(_path: &Path) -> bool {
    false
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    limit: Option<usize>,
    after_id: Option<String>,
    before_id: Option<String>,
    after_origin_seq: Option<u64>,
    origin_device: Option<String>,
    since_ms: Option<u64>,
    #[serde(default)]
    only_remote: bool,
}

/// Which messages of those read go in the answer.
struct Wanted {
    me: DeviceId,
    origin: Option<DeviceId>,
    since_ms: u64,
    only_remote: bool,
}

impl Wanted {
    fn accepts(&self, record: &MessageRecord) -> bool {
        !record.is_deleted()
            && self.origin.is_none_or(|o| o == record.origin_device)
            && !(self.only_remote && record.origin_device == self.me)
            && record.created_at_ms >= self.since_ms
    }
}

async fn list_messages(
    State(bridge): State<Arc<Bridge>>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(q) = query.map_err(|e| ApiError::bad(e.body_text()))?;
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIST_MESSAGES_LIMIT).contains(&limit) {
        return Err(ApiError::bad(format!(
            "limit va de 1 a {MAX_LIST_MESSAGES_LIMIT}"
        )));
    }
    let cursors = [
        q.after_id.is_some(),
        q.before_id.is_some(),
        q.after_origin_seq.is_some(),
    ];
    if cursors.into_iter().filter(|given| *given).count() > 1 {
        return Err(ApiError::bad(
            "Usa solo uno: after_origin_seq, after_id o before_id",
        ));
    }
    let id = |text: Option<String>, name: &str| {
        text.map(|t| {
            msg_id_from_uuid_string(&t).map_err(|_| ApiError::bad(format!("{name} no es válido")))
        })
        .transpose()
    };
    let after_id = id(q.after_id, "after_id")?;
    let before_id = id(q.before_id, "before_id")?;
    let origin = q
        .origin_device
        .map(|t| device_id_from_hex(&t).map_err(|_| ApiError::bad("origin_device no es válido")))
        .transpose()?;

    in_time(async {
        let engine = &bridge.shared.engine;
        let wanted = Wanted {
            me: engine.local_info().device_id,
            origin,
            since_ms: q.since_ms.unwrap_or(0),
            only_remote: q.only_remote,
        };
        let (entries, has_more, next) = if let Some(seq) = q.after_origin_seq {
            let origin = origin
                .ok_or_else(|| ApiError::bad("after_origin_seq necesita también origin_device"))?;
            let page = engine
                .list_messages_by_origin_after(origin, seq, limit)
                .await?;
            // Also moves past what was deleted or left out.
            let next = page.last().map_or(seq, |(r, _)| r.origin_seq);
            let has_more = page.len() == limit;
            let entries = page.into_iter().filter(|(r, _)| wanted.accepts(r)).collect();
            (entries, has_more, json!({ "next_after_origin_seq": next }))
        } else if let Some(cursor) = after_id {
            let (entries, has_more, next) = read_forward(engine, &wanted, cursor, limit).await?;
            let next = msg_id_to_uuid_string(&next);
            (entries, has_more, json!({ "next_after_id": next }))
        } else {
            let (entries, next) = read_backward(engine, &wanted, before_id, limit).await?;
            let next = next.as_ref().map(msg_id_to_uuid_string);
            (entries, next.is_some(), json!({ "next_before_id": next }))
        };
        let mut answer = next;
        answer["messages"] = json!(describe(&bridge.shared, entries).await?);
        answer["has_more"] = json!(has_more);
        Ok(Json(answer).into_response())
    })
    .await
}

fn unknown_cursor(e: SyncError) -> ApiError {
    match e {
        SyncError::Storage(StorageError::NotFound) => {
            ApiError::new(StatusCode::NOT_FOUND, "No existe un mensaje con ese id")
        }
        e => e.into(),
    }
}

/// Up to `limit` wanted messages after `cursor`, whether there may be more, and the last one read.
async fn read_forward(
    engine: &LocalChatEngine,
    wanted: &Wanted,
    mut cursor: [u8; 16],
    limit: usize,
) -> Result<(Vec<Entry>, bool, [u8; 16]), ApiError> {
    let mut out = Vec::new();
    loop {
        let page = engine
            .list_messages_after(Some(cursor), MAX_LIST_MESSAGES_LIMIT)
            .await
            .map_err(unknown_cursor)?;
        let is_last = page.len() < MAX_LIST_MESSAGES_LIMIT;
        let mut page = page.into_iter();
        while let Some(entry) = page.next() {
            cursor = entry.0.msg_id;
            if wanted.accepts(&entry.0) {
                out.push(entry);
                if out.len() == limit {
                    return Ok((out, page.len() > 0 || !is_last, cursor));
                }
            }
        }
        if is_last {
            return Ok((out, false, cursor));
        }
    }
}

/// The latest `limit` wanted messages before `cursor`, oldest first, and where to go on from.
async fn read_backward(
    engine: &LocalChatEngine,
    wanted: &Wanted,
    mut cursor: Option<[u8; 16]>,
    limit: usize,
) -> Result<(Vec<Entry>, Option<[u8; 16]>), ApiError> {
    if cursor.is_some() {
        // Going backward, the engine answers an unknown cursor with an empty page.
        engine
            .list_messages_after(cursor, 1)
            .await
            .map_err(unknown_cursor)?;
    }
    let mut out = Vec::new();
    let more = 'read: loop {
        let page = engine
            .list_messages(cursor, MAX_LIST_MESSAGES_LIMIT)
            .await?;
        let is_last = page.len() < MAX_LIST_MESSAGES_LIMIT;
        let mut page = page.into_iter().rev();
        while let Some(entry) = page.next() {
            cursor = Some(entry.0.msg_id);
            if wanted.accepts(&entry.0) {
                out.push(entry);
                if out.len() == limit {
                    break 'read page.len() > 0 || !is_last;
                }
            }
        }
        if is_last {
            break false;
        }
    };
    out.reverse();
    Ok((out, cursor.filter(|_| more)))
}

// ---------------------------------------------------------------------------------------------
// Messages as JSON

#[derive(Serialize)]
struct MessageView {
    msg_id: String,
    origin_device: String,
    origin_name: Option<String>,
    origin_seq: u64,
    is_local: bool,
    created_at_ms: u64,
    #[serde(flatten)]
    body: BodyView,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum BodyView {
    Text { text: String },
    File { file: FileView },
}

#[derive(Serialize)]
struct FileView {
    name: String,
    size_bytes: u64,
    mime_type: String,
    blake3: String,
    caption: Option<String>,
    /// `available`, `downloading`, `pending`, `cancelled`, `unavailable_at_source`,
    /// `source_changed` or `missing`.
    state: &'static str,
    received_bytes: u64,
    /// Only when it is complete on this PC.
    path: Option<String>,
}

async fn describe(shared: &Shared, entries: Vec<Entry>) -> Result<Vec<MessageView>, ApiError> {
    let info = shared.engine.local_info();
    let meta = shared.engine.chat_meta().await?;
    let mut names: HashMap<DeviceId, String> = shared
        .engine
        .list_peers()
        .await?
        .into_iter()
        .map(|p| (p.device_id, p.display_name))
        .collect();
    names.extend(meta.nicknames);
    names.insert(info.device_id, info.display_name);
    let cancelled = meta.cancelled;
    let sink = Arc::clone(&shared.sink);

    // Looks at the files on disk.
    blocking(move || {
        Ok(entries
            .into_iter()
            .map(|(record, blob)| MessageView {
                msg_id: msg_id_to_uuid_string(&record.msg_id),
                origin_device: hex::encode(record.origin_device),
                origin_name: names.get(&record.origin_device).cloned(),
                origin_seq: record.origin_seq,
                is_local: record.origin_device == info.device_id,
                created_at_ms: record.created_at_ms,
                body: match record.body {
                    MessageBody::Text { content } => BodyView::Text { text: content },
                    MessageBody::Attachment(a) => {
                        let is_cancelled = cancelled.contains(&a.blake3);
                        let (state, received_bytes, path) =
                            file_state(&sink, blob, a.size_bytes, is_cancelled);
                        BodyView::File {
                            file: FileView {
                                name: a.original_name,
                                size_bytes: a.size_bytes,
                                mime_type: a.mime_type,
                                blake3: hex::encode(a.blake3),
                                caption: a.caption,
                                state,
                                received_bytes,
                                path,
                            },
                        }
                    }
                },
            })
            .collect())
    })
    .await
}

fn file_state(
    sink: &DesktopBlobSink,
    blob: Option<LocalBlobEntry>,
    size: u64,
    is_cancelled: bool,
) -> (&'static str, u64, Option<String>) {
    let received = match &blob {
        Some(LocalBlobEntry {
            state: BlobState::Partial { received_bytes, .. },
            ..
        }) => *received_bytes,
        _ => 0,
    };
    match blob {
        Some(b) if b.state == BlobState::Available => {
            if sink.blob_exists_with_size(&b.local_locator, size) {
                ("available", size, Some(b.local_locator))
            } else {
                ("missing", 0, None)
            }
        }
        _ if is_cancelled => ("cancelled", received, None),
        None => ("pending", 0, None),
        Some(b) => match b.state {
            BlobState::UnavailableAtSource => ("unavailable_at_source", 0, None),
            BlobState::SourceChanged => ("source_changed", 0, None),
            _ => ("downloading", received, None),
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Token

fn new_token() -> Token {
    let mut bytes = Zeroizing::new([0u8; TOKEN_BYTES]);
    OsRng.fill_bytes(&mut *bytes);
    Zeroizing::new(hex::encode(*bytes))
}

fn is_token(text: &str) -> bool {
    text.len() == TOKEN_BYTES * 2 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Replace the token file in one step. The new file belongs to the current user and nobody else
/// can read it from the moment it exists.
fn write_token(path: &Path, token: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::now_v7().simple()));
    let result = create_private(&temp)
        .and_then(|mut file| {
            file.write_all(token.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(windows)]
fn create_private(path: &Path) -> io::Result<File> {
    use std::os::windows::io::FromRawHandle;
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    };

    // Owner: the user. Protected from inheritance (`P`), with full access for the user only.
    let sid = current_user_sid()?;
    let rules = HSTRING::from(format!("O:{sid}D:P(A;;FA;;;{sid})"));
    let name = HSTRING::from(path);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the strings are NUL-terminated and outlive the calls; `descriptor` is allocated by
    // Windows, used only while valid and freed once; the handle is owned only by the `File`.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &rules,
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let handle = CreateFileW(
            &name,
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            Some(&attributes),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            HANDLE::default(),
        );
        let _ = LocalFree(HLOCAL(descriptor.0));
        Ok(File::from_raw_handle(handle?.0))
    }
}

#[cfg(windows)]
fn current_user_sid() -> io::Result<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // SAFETY: the buffer has the size Windows asked for and the alignment of `TOKEN_USER`, and
    // outlives the SID that points into it; the handle and the string are released once.
    unsafe {
        let mut process = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut process)?;
        let mut size = 0u32;
        // Fails on purpose: it only tells the size.
        let _ = GetTokenInformation(process, TokenUser, None, 0, &mut size);
        let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
        let read = GetTokenInformation(
            process,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size,
            &mut size,
        );
        let _ = CloseHandle(process);
        read?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let sid = text.to_string();
        let _ = LocalFree(HLOCAL(text.0.cast()));
        sid.map_err(io::Error::other)
    }
}

#[cfg(unix)]
fn create_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_storage::{
        AttachmentMeta, DeletionLog, DeletionOrder, DeletionScope, InsertOutcome,
    };
    use core_sync::{EngineConfig, EngineEvent};
    use serde_json::Value;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    const ANDROID: DeviceId = [7; 16];

    struct Setup {
        dir: TempDir,
        engine: LocalChatEngine,
        bridge: BridgeController,
        port: u16,
    }

    async fn wait_for(
        bridge: &BridgeController,
        ready: impl Fn(&BridgeStatus) -> bool,
    ) -> BridgeStatus {
        for _ in 0..500 {
            let status = bridge.status();
            if ready(&status) {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the bridge stayed in {:?}", bridge.status());
    }

    async fn wait_until_on(bridge: &BridgeController) -> u16 {
        match wait_for(bridge, |s| matches!(s, BridgeStatus::On(_) | BridgeStatus::Failed(_))).await
        {
            BridgeStatus::On(port) => port,
            other => panic!("{other:?}"),
        }
    }

    impl Setup {
        async fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let data = dir.path().join("datos");
            let staging = data.join("staging");
            let sink = Arc::new(
                DesktopBlobSink::with_inbox_dir(dir.path().join("recibidos"), false).unwrap(),
            );
            let engine = LocalChatEngine::new(
                EngineConfig::new(data.clone(), staging.clone(), "PC de prueba"),
                Arc::clone(&sink) as Arc<dyn BlobSink>,
            )
            .unwrap();
            let bridge = BridgeController::new(
                &tokio::runtime::Handle::current(),
                engine.clone(),
                sink,
                data,
                staging,
                || {},
            );
            assert_eq!(bridge.status(), BridgeStatus::Off);
            bridge.set(Some(0));
            let port = wait_until_on(&bridge).await;
            Self {
                dir,
                engine,
                bridge,
                port,
            }
        }

        fn auth(&self) -> String {
            format!("Authorization: Bearer {}", *self.bridge.token().unwrap())
        }

        fn host(&self) -> String {
            format!("Host: 127.0.0.1:{}", self.port)
        }

        async fn raw(&self, line: &str, headers: &[&str], body: &str) -> (u16, Value) {
            raw(self.port, line, headers, body).await
        }

        async fn get(&self, target: &str) -> (u16, Value) {
            let (host, auth) = (self.host(), self.auth());
            self.raw(&format!("GET {target}"), &[&host, &auth], "").await
        }

        async fn post(&self, target: &str, body: Value) -> (u16, Value) {
            let (host, auth) = (self.host(), self.auth());
            let headers = [&host, &auth, "Content-Type: application/json"];
            self.raw(&format!("POST {target}"), &headers, &body.to_string())
                .await
        }

        fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.dir.path().join(name);
            fs::write(&path, bytes).unwrap();
            path
        }

        fn receive(&self, seq: u64, created_at_ms: u64, body: MessageBody) -> MessageRecord {
            let record = MessageRecord {
                msg_id: msg_id_of(seq, created_at_ms),
                origin_device: ANDROID,
                origin_seq: seq,
                created_at_ms,
                body,
            };
            assert_eq!(
                self.engine.storage().insert_remote_message(&record).unwrap(),
                InsertOutcome::Inserted
            );
            record
        }

        fn receive_text(&self, seq: u64, created_at_ms: u64, text: &str) -> MessageRecord {
            let content = text.into();
            self.receive(seq, created_at_ms, MessageBody::Text { content })
        }

        fn saved(&self) -> usize {
            self.engine.storage().list_messages(None, 200).unwrap().len()
        }
    }

    fn msg_id_of(seq: u64, created_at_ms: u64) -> [u8; 16] {
        let mut msg_id = [seq as u8; 16];
        msg_id[..6].copy_from_slice(&created_at_ms.to_be_bytes()[2..]);
        msg_id[6] = 0x70;
        msg_id[8] = 0x80;
        msg_id
    }

    /// A request written by hand, to control every header.
    async fn raw(port: u16, line: &str, headers: &[&str], body: &str) -> (u16, Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut request = format!("{line} HTTP/1.1\r\nConnection: close\r\n");
        for h in headers {
            request.push_str(&format!("{h}\r\n"));
        }
        request.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        // The server may answer and close before reading a body it rejects.
        let _ = stream.write_all(request.as_bytes()).await;
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer).await;
        let answer = String::from_utf8(answer).unwrap();
        let status = answer
            .split(' ')
            .nth(1)
            .unwrap_or_else(|| panic!("no answer to {line}"))
            .parse()
            .unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let head = head.to_lowercase();
        assert!(head.contains("cache-control: no-store"));
        assert!(head.contains("content-type: application/json; charset=utf-8"));
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    fn png() -> Vec<u8> {
        let mut out = io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(3, 2, image::Rgba([10, 200, 30, 255]))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn texts(answer: &Value) -> Vec<&str> {
        let messages = answer["messages"].as_array().unwrap();
        messages.iter().map(|m| m["text"].as_str().unwrap()).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rejects_whoever_should_not_enter() {
        let s = Setup::new().await;
        let (host, auth) = (s.host(), s.auth());
        let json = "Content-Type: application/json";
        let body = r#"{"text":"no debería entrar"}"#;
        let token = s.bridge.token().unwrap();

        let wrong = format!("Authorization: Bearer {}", "0".repeat(64));
        let short = format!("Authorization: Bearer {}", &token[..63]);
        let basic = format!("Authorization: Basic {}", *token);
        for headers in [
            vec![&*host],
            vec![&*host, &*wrong],
            vec![&*host, &*short],
            vec![&*host, &*basic],
            vec![&*host, "Authorization: Bearer "],
            vec![&*host, &*auth, &*auth],
        ] {
            assert_eq!(s.raw("GET /health", &headers, "").await.0, 401, "{headers:?}");
            let mut post = headers.clone();
            post.push(json);
            assert_eq!(s.raw("POST /messages", &post, body).await.0, 401);
        }

        for origin in ["https://evil.test", "null", "http://127.0.0.1"] {
            let origin = format!("Origin: {origin}");
            for line in ["GET /health", "GET /messages", "POST /messages", "POST /files"] {
                let r = s.raw(line, &[&host, &auth, json, &origin], body).await;
                assert_eq!(r.0, 403, "{line} {origin}");
            }
        }

        for bad in [
            format!("evil.local:{}", s.port),
            "127.0.0.1".into(),
            "127.0.0.1:1".into(),
            format!("127.0.0.1.evil.test:{}", s.port),
            format!("evil.test@127.0.0.1:{}", s.port),
            format!("0.0.0.0:{}", s.port),
        ] {
            let bad = format!("Host: {bad}");
            assert_eq!(s.raw("GET /health", &[&bad, &auth], "").await.0, 403, "{bad}");
        }
        assert_eq!(s.raw("GET /health", &[&auth], "").await.0, 403, "no Host");
        let elsewhere = format!("GET http://evil.test:{}/health", s.port);
        assert_eq!(s.raw(&elsewhere, &[&host, &auth], "").await.0, 403);
        let localhost = format!("Host: localhost:{}", s.port);
        assert_eq!(s.raw("GET /health", &[&localhost, &auth], "").await.0, 200);

        for kind in [
            "Content-Type: text/plain",
            "Content-Type: application/x-www-form-urlencoded",
            "Content-Type: application/json-patch+json",
            "X-Nada: 1",
        ] {
            for line in ["POST /messages", "POST /files"] {
                let r = s.raw(line, &[&host, &auth, kind], body).await;
                assert_eq!(r.0, 415, "{line} {kind}");
            }
        }
        assert_eq!(s.saved(), 0, "nothing rejected was saved");

        let with_charset = "Content-Type: application/json; charset=utf-8";
        let r = s.raw("POST /messages", &[&host, &auth, with_charset], body).await;
        assert_eq!(r.0, 201);
        s.bridge.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rejects_bad_requests_and_excess() {
        let s = Setup::new().await;
        for (body, status) in [
            (json!({ "text": "  \n" }), 400),
            (json!({ "text": 5 }), 400),
            (json!({}), 400),
            (json!({ "text": "a", "otro": 1 }), 400),
            (json!({ "text": "a".repeat(65_537) }), 413),
            (json!({ "text": "a".repeat(200_000) }), 413),
        ] {
            assert_eq!(s.post("/messages", body).await.0, status);
        }
        let long = json!({ "path": "C:\\a.png", "caption": "a".repeat(20_000) });
        assert_eq!(s.post("/files", long).await.0, 413);
        let long = json!({ "path": "C:\\a.png", "caption": "a".repeat(5_000) });
        assert_eq!(s.post("/files", long).await.0, 413);
        assert_eq!(s.saved(), 0);
        let exact = json!({ "text": "a".repeat(65_536) });
        assert_eq!(s.post("/messages", exact).await.0, 201);

        for query in [
            "limit=0",
            "limit=201",
            "limit=x",
            "after_id=zzz",
            "origin_device=12",
            "after_origin_seq=0",
            "otro=1",
            "after_id=01890000-0000-7000-8000-000000000000&after_origin_seq=1",
        ] {
            assert_eq!(s.get(&format!("/messages?{query}")).await.0, 400, "{query}");
        }
        for cursor in ["after_id", "before_id"] {
            let target = format!("/messages?{cursor}=01890000-0000-7000-8000-000000000000");
            assert_eq!(s.get(&target).await.0, 404);
        }
        assert_eq!(s.get("/nada").await.0, 404);
        assert_eq!(s.get("/files").await.0, 405);

        let all = s.bridge.shared.slots.acquire_many(MAX_CONCURRENT as u32).await;
        assert_eq!(s.get("/health").await.0, 503);
        drop(all);
        assert_eq!(s.get("/health").await.0, 200);
        s.bridge.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sends_text_and_shows_it_in_the_window() {
        let s = Setup::new().await;
        let (status, health) = s.get("/health").await;
        assert_eq!(status, 200);
        assert_eq!(health["status"], "ok");
        assert_eq!(health["display_name"], "PC de prueba");
        assert_eq!(health["last_origin_seq"], 0);

        let mut events = s.engine.subscribe();
        let text = "**Señal** de compra\n- ñandú 🦤";
        let (status, sent) = s.post("/messages", json!({ "text": text })).await;
        assert_eq!(status, 201);
        assert_eq!(sent["type"], "text");
        assert_eq!(sent["text"], text);
        assert_eq!(sent["is_local"], true);
        assert_eq!(sent["origin_seq"], 1);
        assert_eq!(sent["origin_device"], health["device_id"]);
        let Ok(EngineEvent::MessageAdded { record, .. }) = events.try_recv() else {
            panic!("the window was not told");
        };
        assert_eq!(msg_id_to_uuid_string(&record.msg_id), sent["msg_id"]);
        assert_eq!(texts(&s.get("/messages").await.1), [text]);
        assert_eq!(s.get("/health").await.1["last_origin_seq"], 1);
        s.bridge.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sends_a_png_as_a_copy_that_outlives_the_original() {
        let s = Setup::new().await;
        let bytes = png();
        let source = s.file("gráfico.png", &bytes);
        let body = json!({ "path": source, "caption": "EUR/USD" });
        let (status, sent) = s.post("/files", body).await;
        assert_eq!(status, 201, "{sent}");
        let file = &sent["file"];
        assert_eq!(sent["type"], "file");
        assert_eq!(file["name"], "gráfico.png");
        assert_eq!(file["mime_type"], "image/png");
        assert_eq!(file["caption"], "EUR/USD");
        assert_eq!(file["state"], "available");
        assert_eq!(file["blake3"], blake3::hash(&bytes).to_hex().as_str());

        let copy = PathBuf::from(file["path"].as_str().unwrap());
        let inbox = dunce::canonicalize(s.dir.path().join("recibidos")).unwrap();
        assert_eq!(copy.parent(), Some(inbox.as_path()));
        fs::remove_file(&source).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), bytes);
        let staging = s.dir.path().join("datos").join("staging");
        assert_eq!(fs::read_dir(staging).unwrap().count(), 0, "no leftovers");
        assert_eq!(s.get("/messages").await.1["messages"][0], sent);

        fs::remove_file(&copy).unwrap();
        let file = &s.get("/messages").await.1["messages"][0]["file"];
        assert_eq!(file["state"], "missing");
        assert_eq!(file["path"], Value::Null);

        // Without a copy, the original is what gets shared.
        let source = s.file("directo.png", &bytes);
        let body = json!({ "path": source, "copy_to_inbox": false });
        let (status, sent) = s.post("/files", body).await;
        assert_eq!(status, 201);
        let shared = PathBuf::from(sent["file"]["path"].as_str().unwrap());
        assert_eq!(shared, dunce::canonicalize(&source).unwrap());
        assert_eq!(fs::read_dir(&inbox).unwrap().count(), 0);
        s.bridge.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rejects_paths_that_are_not_plain_local_files() {
        let s = Setup::new().await;
        let ok = s.file("ok.png", &png());
        let ok_text = ok.to_str().unwrap();
        let data = s.dir.path().join("datos");
        let mut cases = vec![
            (String::new(), 400),
            ("ok.png".into(), 400),
            (".\\ok.png".into(), 400),
            ("..\\ok.png".into(), 400),
            (s.dir.path().to_str().unwrap().into(), 400),
            (format!("{ok_text}.no"), 404),
            (data.join(TOKEN_FILE).to_str().unwrap().into(), 403),
            (
                format!("{}\\staging\\..\\{TOKEN_FILE}", data.display()),
                403,
            ),
            (data.join("local_chat.redb").to_str().unwrap().into(), 403),
        ];
        if cfg!(windows) {
            for path in [
                "\\\\servidor\\carpeta\\a.png",
                "//servidor/carpeta/a.png",
                "\\/servidor\\carpeta\\a.png",
                "\\\\?\\UNC\\servidor\\carpeta\\a.png",
                "\\\\.\\PhysicalDrive0",
                "\\\\.\\pipe\\algo",
                "C:ok.png",
                "\\ok.png",
                "C:\\Windows\\NUL",
                "C:\\Windows\\com1.txt",
            ] {
                cases.push((path.into(), 400));
            }
            cases.push((format!("\\\\?\\{ok_text}"), 400));
            cases.push((format!("{ok_text}:oculto"), 400));
        }
        for (path, status) in cases {
            for copy in [true, false] {
                let body = json!({ "path": path, "copy_to_inbox": copy });
                let r = s.post("/files", body).await;
                assert_eq!(r.0, status, "{path}: {}", r.1);
            }
        }
        assert_eq!(s.saved(), 0);
        s.bridge.close().await;
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread")]
    async fn rejects_links_and_waits_for_locked_files() {
        use std::os::windows::fs::{symlink_file, OpenOptionsExt};

        let s = Setup::new().await;
        let source = s.file("ocupado.png", &png());
        let held = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&source)
            .unwrap();
        for copy in [true, false] {
            let body = json!({ "path": source, "copy_to_inbox": copy });
            assert_eq!(s.post("/files", body).await.0, 423);
        }
        drop(held);
        assert_eq!(s.post("/files", json!({ "path": source })).await.0, 201);

        // A junction needs no permission: it must not be a way into the app's own data.
        let junction = s.dir.path().join("atajo");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(s.dir.path().join("datos"))
            .output()
            .unwrap();
        assert!(made.status.success());
        let itself = s.post("/files", json!({ "path": junction })).await;
        assert_eq!(itself.0, 403, "Windows treats it as a link, like a symlink");
        let hidden = junction.join(TOKEN_FILE);
        assert_eq!(s.post("/files", json!({ "path": hidden })).await.0, 403);

        let link = s.dir.path().join("enlace.png");
        match symlink_file(&source, &link) {
            Ok(()) => assert_eq!(s.post("/files", json!({ "path": link })).await.0, 403),
            // Windows only lets administrators and developer mode create them.
            Err(e) => eprintln!("SYMLINK NOT TESTED: {e}"),
        }
        s.bridge.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn silent_connections_do_not_block_the_rest() {
        let s = Setup::new().await;
        let mut silent = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            silent.push(tokio::net::TcpStream::connect(("127.0.0.1", s.port)).await.unwrap());
        }
        // It waits for its turn, and gets it when they are cut off.
        assert_eq!(s.get("/health").await.0, 200);
        s.bridge.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn polling_by_origin_seq_neither_loses_nor_repeats() {
        let s = Setup::new().await;
        let (_, mine) = s.post("/messages", json!({ "text": "del PC" })).await;
        let now = mine["created_at_ms"].as_u64().unwrap();
        let android = hex::encode(ANDROID);
        let poll = |seq: u64, limit: usize| {
            format!("/messages?origin_device={android}&after_origin_seq={seq}&limit={limit}")
        };

        let (status, empty) = s.get(&poll(0, 10)).await;
        assert_eq!(status, 200);
        assert_eq!(empty["next_after_origin_seq"], 0);
        assert_eq!(empty["has_more"], false);

        // Written offline an hour ago: it arrives now with an older id than the last one here.
        for (seq, text) in [(1, "uno"), (2, "dos"), (3, "tres"), (4, "cuatro"), (5, "cinco")] {
            s.receive_text(seq, now - 3_600_000 + seq, text);
        }
        let by_id = format!("/messages?after_id={}", mine["msg_id"].as_str().unwrap());
        assert!(texts(&s.get(&by_id).await.1).is_empty(), "this is why it is not enough");

        let deleted = s.engine.storage().list_messages_by_origin_after(&ANDROID, 2, 1).unwrap();
        let here = DeletionScope::Devices(vec![s.engine.local_info().device_id]);
        s.engine.delete_message(deleted[0].msg_id, here, false, None).await.unwrap();
        // Another device orders to delete "cinco", which is here, and "siete", which is not yet.
        s.engine
            .storage()
            .upsert_trusted_peer(&core_storage::TrustedPeer {
                device_id: ANDROID,
                display_name: "Celular".into(),
                cert_sha256: [1; 32],
                cert_der: vec![1; 8],
                last_addr: None,
                paired_at_ms: 1,
            })
            .unwrap();
        let later = [(5, now - 3_600_000 + 5), (7, now + 7)];
        let orders = later.map(|(seq, created_at_ms)| DeletionOrder {
            order_id: [seq as u8; 16],
            issuer: ANDROID,
            created_at_ms: now,
            msg_id: msg_id_of(seq, created_at_ms),
            scope: DeletionScope::Everywhere,
            delete_files: false,
            was_attachment: false,
            message_at_ms: created_at_ms,
        });
        let log = DeletionLog { orders: orders.to_vec(), results: Vec::new() };
        s.engine.storage().receive_deletions(&log).unwrap();

        let mut seen = Vec::new();
        let mut cursor = 0;
        loop {
            let (_, page) = s.get(&poll(cursor, 1)).await;
            seen.extend(texts(&page).into_iter().map(str::to_owned));
            let next = page["next_after_origin_seq"].as_u64().unwrap();
            if page["has_more"] == false {
                break;
            }
            assert!(next > cursor, "always moves on, also past what was deleted");
            cursor = next;
        }
        assert_eq!(seen, ["uno", "dos", "cuatro"]);
        assert_eq!(cursor, 5);

        s.receive_text(6, now - 1, "seis");
        assert_eq!(texts(&s.get(&poll(cursor, 10)).await.1), ["seis"]);
        s.receive_text(7, now + 7, "siete");
        s.receive_text(8, now + 8, "ocho");
        let (_, page) = s.get(&poll(6, 10)).await;
        assert_eq!(texts(&page), ["ocho"]);
        assert_eq!(page["next_after_origin_seq"], 8);
        s.bridge.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn filters_and_pages_the_history() {
        let s = Setup::new().await;
        let (_, first) = s.post("/messages", json!({ "text": "pc 1" })).await;
        let now = first["created_at_ms"].as_u64().unwrap();
        for seq in 1..=3 {
            s.receive_text(seq, now + 1_000 * seq, &format!("android {seq}"));
        }
        s.post("/messages", json!({ "text": "pc 2" })).await;
        let get = |query: String| {
            let s = &s;
            async move {
                let (status, answer) = s.get(&format!("/messages?{query}")).await;
                assert_eq!(status, 200, "{answer}");
                answer
            }
        };

        let all = get("".into()).await;
        assert_eq!(texts(&all), ["pc 1", "android 1", "android 2", "android 3", "pc 2"]);
        assert_eq!(all["has_more"], false);
        assert_eq!(all["messages"][1]["is_local"], false);
        assert_eq!(all["messages"][1]["origin_device"], hex::encode(ANDROID));

        let last = get("only_remote=true&limit=2".into()).await;
        assert_eq!(texts(&last), ["android 2", "android 3"]);
        assert_eq!(last["has_more"], true);
        let before = last["next_before_id"].as_str().unwrap();
        let older = get(format!("only_remote=true&before_id={before}")).await;
        assert_eq!(texts(&older), ["android 1"]);

        let start = first["msg_id"].as_str().unwrap();
        let page = get(format!("after_id={start}&only_remote=true&limit=2")).await;
        assert_eq!(texts(&page), ["android 1", "android 2"]);
        let next = page["next_after_id"].as_str().unwrap();
        let rest = get(format!("after_id={next}")).await;
        assert_eq!(texts(&rest), ["android 3", "pc 2"]);
        assert_eq!(rest["has_more"], false);

        let recent = get(format!("since_ms={}&only_remote=true", now + 2_000)).await;
        assert_eq!(texts(&recent), ["android 2", "android 3"]);
        s.bridge.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tells_when_a_received_file_is_ready() {
        let s = Setup::new().await;
        let bytes = png();
        let hash = *blake3::hash(&bytes).as_bytes();
        s.receive(
            1,
            1_700_000_000_000,
            MessageBody::Attachment(AttachmentMeta {
                original_name: "foto.png".into(),
                sanitized_name: "foto.png".into(),
                size_bytes: bytes.len() as u64,
                mime_type: "image/png".into(),
                blake3: hash,
                caption: None,
            }),
        );
        let target = format!(
            "/messages?origin_device={}&after_origin_seq=0",
            hex::encode(ANDROID)
        );
        let set = |state: BlobState, locator: &str| {
            let entry = LocalBlobEntry {
                blake3: hash,
                size_bytes: bytes.len() as u64,
                local_locator: locator.into(),
                state,
                updated_at_ms: 1,
            };
            s.engine.storage().upsert_blob(&entry).unwrap();
        };
        let file = || async { s.get(&target).await.1["messages"][0]["file"].clone() };

        assert_eq!(file().await["state"], "pending");
        set(
            BlobState::Partial {
                staging_file: "a.part".into(),
                received_bytes: 9,
            },
            "",
        );
        let half = file().await;
        assert_eq!(half["state"], "downloading");
        assert_eq!(half["received_bytes"], 9);
        assert_eq!(half["path"], Value::Null);
        let done = s.file("foto.png", &bytes);
        set(BlobState::Available, done.to_str().unwrap());
        let ready = file().await;
        assert_eq!(ready["state"], "available");
        assert_eq!(ready["path"], done.to_str().unwrap());
        s.bridge.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn token_rotates_live_and_survives_a_restart() {
        let s = Setup::new().await;
        let (host, old) = (s.host(), s.auth());
        let path = s.dir.path().join("datos").join(TOKEN_FILE);
        assert!(is_token(&fs::read_to_string(&path).unwrap()));
        assert_eq!(s.get("/health").await.0, 200);

        s.bridge.rotate_token().unwrap();
        assert_ne!(s.auth(), old);
        assert_eq!(s.raw("GET /health", &[&host, &old], "").await.0, 401);
        assert_eq!(s.get("/health").await.0, 200);
        let saved = fs::read_to_string(&path).unwrap();
        assert_eq!(*s.bridge.token().unwrap(), saved);

        let shared = &s.bridge.shared;
        *shared.token.write().unwrap() = None;
        shared.load_token().unwrap();
        assert_eq!(*s.bridge.token().unwrap(), saved, "the saved one is used");
        fs::write(&path, "roto").unwrap();
        *shared.token.write().unwrap() = None;
        shared.load_token().unwrap();
        assert!(is_token(&s.bridge.token().unwrap()));
        assert_ne!(*s.bridge.token().unwrap(), saved);
        let left = fs::read_dir(s.dir.path().join("datos"))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "tmp"))
            .count();
        assert_eq!(left, 0);
        s.bridge.close().await;
    }

    #[cfg(windows)]
    #[test]
    fn only_the_current_user_can_open_the_token() {
        use windows::core::{HSTRING, PWSTR};
        use windows::Win32::Foundation::{LocalFree, HLOCAL};
        use windows::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW,
            ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
            SDDL_REVISION_1, SE_FILE_OBJECT,
        };
        use windows::Win32::Security::{
            DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        };

        let parts = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        // Both sides are written by Windows, which shortens some accounts (`LA`, the built-in
        // administrator).
        let as_text = |descriptor: PSECURITY_DESCRIPTOR| {
            let mut text = PWSTR::null();
            // SAFETY: Windows allocates both, which are read while valid and freed once.
            unsafe {
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor,
                    SDDL_REVISION_1,
                    parts,
                    &mut text,
                    None,
                )
                .unwrap();
                let rules = text.to_string().unwrap();
                let _ = LocalFree(HLOCAL(text.0.cast()));
                let _ = LocalFree(HLOCAL(descriptor.0));
                rules
            }
        };

        let dir = TempDir::new().unwrap();
        let path = dir.path().join(TOKEN_FILE);
        // Also when replacing a file that anyone could read.
        fs::write(&path, "x").unwrap();
        write_token(&path, &new_token()).unwrap();
        assert!(is_token(&fs::read_to_string(&path).unwrap()));

        let sid = current_user_sid().unwrap();
        let mut real = PSECURITY_DESCRIPTOR::default();
        let mut expected = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the strings outlive the calls, and `as_text` frees each result once.
        unsafe {
            GetNamedSecurityInfoW(
                &HSTRING::from(path.as_path()),
                SE_FILE_OBJECT,
                parts,
                None,
                None,
                None,
                None,
                &mut real,
            )
            .ok()
            .unwrap();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(format!("O:{sid}D:P(A;;FA;;;{sid})")),
                SDDL_REVISION_1,
                &mut expected,
                None,
            )
            .unwrap();
        }
        assert_eq!(as_text(real), as_text(expected));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stops_cleanly_and_reports_a_busy_port() {
        let s = Setup::new().await;
        let (port, host, auth) = (s.port, s.host(), s.auth());
        // A program that never finishes its request must not hold the bridge open.
        let mut stuck = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stuck.write_all(b"GET /health HTT").await.unwrap();

        s.bridge.set(None);
        wait_for(&s.bridge, |status| *status == BridgeStatus::Off).await;
        let busy = std::net::TcpListener::bind(("127.0.0.1", port)).expect("the port is free");
        let rest = format!("P/1.1\r\n{host}\r\n{auth}\r\nConnection: close\r\n\r\n");
        let _ = stuck.write_all(rest.as_bytes()).await;
        let mut answer = String::new();
        let _ = stuck.read_to_string(&mut answer).await;
        assert!(!answer.contains(" 200 "), "a connection from before can do nothing");

        s.bridge.set(Some(port));
        let failed = wait_for(&s.bridge, |status| matches!(status, BridgeStatus::Failed(_))).await;
        assert!(matches!(failed, BridgeStatus::Failed(r) if r.contains(&port.to_string())));
        drop(busy);
        s.bridge.set(None);
        wait_for(&s.bridge, |status| *status == BridgeStatus::Off).await;
        s.bridge.set(Some(port));
        assert_eq!(wait_until_on(&s.bridge).await, port);
        assert_eq!(s.get("/health").await.0, 200, "same token after turning it back on");

        // Same order as when the app closes.
        s.bridge.close().await;
        s.engine.stop().await;
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
        std::net::TcpListener::bind(("127.0.0.1", port)).expect("the port is free");
    }

    #[test]
    fn closing_interrupts_a_copy_and_leaves_nothing_sent() {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("a.bin");
        fs::write(&source, vec![1u8; 200_000]).unwrap();
        let staging = dir.path().join("a.part");
        let closed = AtomicBool::new(true);
        let e = copy_to(&staging, File::open(&source).unwrap(), &closed).unwrap_err();
        assert_eq!(e.status, StatusCode::SERVICE_UNAVAILABLE);
    }
}
