//! Remote access: a connection that this PC opens to the relay in the person's own Cloudflare
//! account (`relay-worker/`), through which their assistants on the internet ask for a fixed list
//! of things. It is off by default and opens no port.
//!
//! What it sends goes through the same engine calls as the window.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use core_storage::{msg_id_to_uuid_string, StorageError, MAX_TEXT_MESSAGE_BYTES};
use core_sync::{ring_crypto_provider, LocalChatEngine, SyncError};
use futures_util::{SinkExt, StreamExt};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch, Semaphore};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{connect_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream};
use tracing::{info, warn};
use url::{Host, Url};
use zeroize::Zeroizing;

use crate::private_file::write_private;
use crate::relay_audit::{AuditEntry, AuditLog};

const CREDENTIALS_FILE: &str = "relay_token";
const PROTOCOL: &str = "1";
/// The relay asks for the same.
pub const MIN_KEY_LENGTH: usize = 24;
const MAX_CONCURRENT: usize = 4;
/// Of all the assistants together, in case the relay stopped limiting them.
const MAX_CALLS_PER_MINUTE: usize = 60;
const MAX_INCOMING: usize = 1024 * 1024;
const MAX_LABEL_CHARS: usize = 24;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const SEND_TIMEOUT: Duration = Duration::from_secs(15);
const PING_EVERY: Duration = Duration::from_secs(30);
/// Without hearing anything for this long, the connection is dead even if Windows has not noticed.
const SILENCE: Duration = Duration::from_secs(75);
const MAX_WAIT: Duration = Duration::from_secs(60);
const JOBS_GRACE: Duration = Duration::from_millis(500);
/// How many calls the settings show.
const RECENT: usize = 30;

const CLOSE_REPLACED: u16 = 4001;
const CLOSE_UNLINKED: u16 = 4002;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RelayStatus {
    #[default]
    Off,
    /// This PC has no relay yet.
    NotLinked,
    Connecting,
    On,
    /// It tries again by itself.
    Retrying(String),
    /// It needs the person: linking again.
    Stopped(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Assistant {
    pub id: String,
    pub label: String,
    pub client: String,
    pub last_used_at_ms: Option<u64>,
}

/// What the settings show.
#[derive(Debug, Clone, Default)]
pub struct RelayView {
    pub status: RelayStatus,
    pub address: Option<String>,
    pub assistants: Vec<Assistant>,
    pub recent: Vec<AuditEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Credentials {
    /// Kept next to the token, so that it is never sent to another address.
    address: String,
    token: Zeroizing<String>,
}

enum Order {
    Link { address: Url, key: Zeroizing<String> },
    Revoke(String),
    Unlink,
}

/// Opens, keeps and closes the connection while the app is running.
pub struct RelayController {
    want: watch::Sender<bool>,
    orders: mpsc::UnboundedSender<Order>,
    shared: Arc<Shared>,
    supervisor: JoinHandle<()>,
}

struct Shared {
    engine: LocalChatEngine,
    path: PathBuf,
    audit: AuditLog,
    credentials: Mutex<Option<Credentials>>,
    view: Mutex<RelayView>,
    slots: Arc<Semaphore>,
    calls: Mutex<VecDeque<Instant>>,
    changed: Box<dyn Fn() + Send + Sync>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl RelayController {
    /// `changed` is called when there is something new to draw.
    pub fn new(
        rt: &tokio::runtime::Handle,
        engine: LocalChatEngine,
        data_dir: PathBuf,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let path = data_dir.join(CREDENTIALS_FILE);
        let credentials = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Credentials>(&Zeroizing::new(bytes)).ok());
        let audit = AuditLog::new(&data_dir);
        let shared = Arc::new(Shared {
            view: Mutex::new(RelayView {
                status: RelayStatus::Off,
                address: credentials.as_ref().map(|c| c.address.clone()),
                assistants: Vec::new(),
                recent: audit.recent(RECENT),
            }),
            engine,
            path,
            audit,
            credentials: Mutex::new(credentials),
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT)),
            calls: Mutex::new(VecDeque::new()),
            changed: Box::new(changed),
        });
        let (want, wanted) = watch::channel(false);
        let (orders, asked) = mpsc::unbounded_channel();
        let supervisor = rt.spawn(supervise(Arc::clone(&shared), wanted, asked));
        Self {
            want,
            orders,
            shared,
            supervisor,
        }
    }

    pub fn set(&self, on: bool) {
        self.want.send_if_modified(|current| std::mem::replace(current, on) != on);
    }

    pub fn view(&self) -> RelayView {
        lock(&self.shared.view).clone()
    }

    /// Link this PC with the owner's key, which is used once and not kept.
    pub fn link(&self, address: &str, key: &str) -> Result<(), String> {
        let address = parse_address(address)?;
        let key = key.trim();
        if key.len() < MIN_KEY_LENGTH || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(format!(
                "La clave única tiene al menos {MIN_KEY_LENGTH} caracteres, sin espacios ni tildes."
            ));
        }
        let key = Zeroizing::new(key.to_owned());
        let _ = self.orders.send(Order::Link { address, key });
        Ok(())
    }

    pub fn revoke(&self, assistant_id: String) {
        let _ = self.orders.send(Order::Revoke(assistant_id));
    }

    pub fn unlink(&self) {
        let _ = self.orders.send(Order::Unlink);
    }

    /// Disconnect and give what is being saved a moment to finish.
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

/// The address of the relay alone, however it was copied.
fn parse_address(text: &str) -> Result<Url, String> {
    let text = text.trim();
    let full = if text.contains("://") {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    let mut url = Url::parse(&full).map_err(|_| "Esa dirección no es válida.".to_owned())?;
    let is_this_pc = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Domain(name)) => name == "localhost",
        _ => false,
    };
    let is_safe = url.scheme() == "https" || (url.scheme() == "http" && is_this_pc);
    if !is_safe || url.host().is_none() || !url.username().is_empty() || url.password().is_some() {
        return Err("La dirección debe empezar con https://".into());
    }
    url.set_path("");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// How a connection ended.
enum End {
    /// It was turned off or the app is closing.
    Asked,
    Retry(String),
    Stop(String),
    Unlinked,
    Link(Url, Zeroizing<String>),
}

enum Way {
    Key(Url, Zeroizing<String>),
    Token(Credentials),
}

async fn supervise(
    shared: Arc<Shared>,
    mut want: watch::Receiver<bool>,
    mut orders: mpsc::UnboundedReceiver<Order>,
) {
    let mut linking: Option<(Url, Zeroizing<String>)> = None;
    let mut stopped: Option<String> = None;
    let mut failures = 0u32;
    loop {
        let on = *want.borrow_and_update();
        let saved = lock(&shared.credentials).clone();
        let way = match (on, linking.take(), &stopped, saved) {
            (false, ..) => {
                stopped = None;
                failures = 0;
                shared.set_status(RelayStatus::Off);
                None
            }
            (true, Some((address, key)), ..) => Some(Way::Key(address, key)),
            (true, None, Some(reason), _) => {
                shared.set_status(RelayStatus::Stopped(reason.clone()));
                None
            }
            (true, None, None, None) => {
                shared.set_status(RelayStatus::NotLinked);
                None
            }
            (true, None, None, Some(credentials)) => Some(Way::Token(credentials)),
        };

        let mut wait = None;
        if let Some(way) = way {
            if failures == 0 {
                shared.set_status(RelayStatus::Connecting);
            }
            match session(&shared, way, &mut want, &mut orders, &mut failures).await {
                End::Asked => {}
                End::Link(address, key) => {
                    stopped = None;
                    linking = Some((address, key));
                }
                End::Unlinked => shared.forget(),
                End::Stop(reason) => {
                    warn!("remote access stopped: {reason}");
                    stopped = Some(reason);
                }
                End::Retry(reason) => {
                    failures = failures.saturating_add(1);
                    if failures == 1 {
                        info!("remote access disconnected: {reason}");
                    }
                    shared.set_status(RelayStatus::Retrying(reason));
                    wait = Some(backoff(failures));
                }
            }
            shared.set_assistants(Vec::new());
            if want.has_changed().is_err() {
                break;
            }
            if wait.is_none() {
                continue;
            }
        }

        // Until something changes or it is time to try again.
        tokio::select! {
            changed = want.changed() => if changed.is_err() { break },
            order = orders.recv() => match order {
                Some(Order::Link { address, key }) => {
                    stopped = None;
                    failures = 0;
                    linking = Some((address, key));
                }
                Some(Order::Unlink) => {
                    stopped = None;
                    failures = 0;
                    shared.forget();
                }
                Some(Order::Revoke(_)) => {}
                None => break,
            },
            () = tokio::time::sleep(wait.unwrap_or_default()), if wait.is_some() => {}
        }
    }
    shared.set_status(RelayStatus::Off);
}

/// 1 s, 2 s, 4 s… up to a minute, and not all at the same time.
fn backoff(failures: u32) -> Duration {
    let top = MAX_WAIT.min(Duration::from_secs(1 << failures.saturating_sub(1).min(6)));
    top.mul_f64(rand::thread_rng().gen_range(0.5..=1.0))
}

async fn connect(address: &str, authorization: &str) -> Result<Socket, WsError> {
    // `http` only passes `parse_address` on this same PC.
    let socket_address = format!("{}/device", address.trim_end_matches('/').replacen("http", "ws", 1));
    let mut request = socket_address.into_client_request()?;
    let mut secret = HeaderValue::from_str(authorization)?;
    secret.set_sensitive(true);
    request.headers_mut().insert("authorization", secret);
    request
        .headers_mut()
        .insert("x-relay-protocol", HeaderValue::from_static(PROTOCOL));

    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let tls = rustls::ClientConfig::builder_with_provider(ring_crypto_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| WsError::Io(io::Error::other(e)))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut config = WebSocketConfig::default();
    config.max_message_size = Some(MAX_INCOMING);
    config.max_frame_size = Some(MAX_INCOMING);
    let (socket, _) = connect_async_tls_with_config(
        request,
        Some(config),
        true,
        Some(Connector::Rustls(Arc::new(tls))),
    )
    .await?;
    Ok(socket)
}

fn why_not_connected(e: &WsError, with_key: bool) -> End {
    let WsError::Http(answer) = e else {
        return End::Retry("Sin conexión con el relevo.".into());
    };
    match (answer.status().as_u16(), with_key) {
        (403, true) => End::Stop("Esa no es la clave única del relevo.".into()),
        (429, true) => End::Stop("Demasiados intentos. Espera diez minutos.".into()),
        (503, true) => End::Stop("Al relevo le falta la clave única en Cloudflare.".into()),
        (401, false) => End::Stop("El relevo ya no reconoce este PC. Vuelve a vincularlo.".into()),
        (400 | 404 | 426, _) => End::Stop(
            "Esa dirección no es de un relevo compatible con esta versión de la app.".into(),
        ),
        // Also when the free daily quota of Cloudflare runs out.
        (status, _) => End::Retry(format!("El relevo no está disponible (error {status}).")),
    }
}

async fn session(
    shared: &Arc<Shared>,
    way: Way,
    want: &mut watch::Receiver<bool>,
    orders: &mut mpsc::UnboundedReceiver<Order>,
    failures: &mut u32,
) -> End {
    let (address, authorization, with_key) = match &way {
        Way::Key(address, key) => (address.as_str(), Zeroizing::new(format!("Owner {}", **key)), true),
        Way::Token(c) => (c.address.as_str(), Zeroizing::new(format!("Bearer {}", *c.token)), false),
    };
    let connected = tokio::select! {
        _ = want.changed() => return End::Asked,
        r = tokio::time::timeout(CONNECT_TIMEOUT, connect(address, &authorization)) => r,
    };
    let mut socket = match connected {
        Ok(Ok(socket)) => socket,
        Ok(Err(e)) => return why_not_connected(&e, with_key),
        Err(_) => return End::Retry("El relevo no respondió.".into()),
    };

    let (answers, mut to_send) = mpsc::unbounded_channel::<String>();
    let mut ping = tokio::time::interval(PING_EVERY);
    let mut heard = Instant::now();
    loop {
        let outgoing = tokio::select! {
            _ = want.changed() => {
                let _ = tokio::time::timeout(Duration::from_millis(300), socket.close(None)).await;
                return End::Asked;
            }
            order = orders.recv() => match order {
                Some(Order::Link { address, key }) => return End::Link(address, key),
                Some(Order::Revoke(id)) => json!({ "type": "revoke", "assistant_id": id }).to_string(),
                Some(Order::Unlink) => {
                    let bye = json!({ "type": "unlink_pc" }).to_string();
                    let _ = tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::text(bye))).await;
                    return End::Unlinked;
                }
                None => return End::Asked,
            },
            _ = ping.tick() => {
                if heard.elapsed() > SILENCE {
                    return End::Retry("Se perdió la conexión con el relevo.".into());
                }
                "ping".to_owned()
            }
            Some(answer) = to_send.recv() => answer,
            message = socket.next() => {
                heard = Instant::now();
                match message {
                    Some(Ok(Message::Text(text))) => {
                        match shared.receive(&text, address, &answers).await {
                            Ok(true) => {
                                *failures = 0;
                                shared.set_status(RelayStatus::On);
                            }
                            Ok(false) => {}
                            Err(end) => return end,
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        return match frame.map(|f| u16::from(f.code)) {
                            Some(CLOSE_REPLACED) => End::Stop(
                                "Este relevo se vinculó con otro PC o con otra ventana de la app.".into(),
                            ),
                            Some(CLOSE_UNLINKED) => End::Unlinked,
                            _ => End::Retry("El relevo cerró la conexión.".into()),
                        };
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => {
                        return End::Retry("Se perdió la conexión con el relevo.".into());
                    }
                }
                continue;
            }
        };
        match tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::text(outgoing))).await {
            Ok(Ok(())) => {}
            _ => return End::Retry("Se perdió la conexión con el relevo.".into()),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Incoming {
    Paired { token: Zeroizing<String> },
    Assistants { items: Vec<Assistant> },
    Call(Call),
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct Call {
    id: String,
    assistant: Caller,
    tool: String,
    #[serde(default)]
    args: Value,
}

#[derive(Deserialize)]
struct Caller {
    id: String,
    label: String,
}

/// What a call did, or why not, in words for the assistant.
type Done = Result<Value, String>;

impl Shared {
    fn set_status(&self, status: RelayStatus) {
        let mut view = lock(&self.view);
        if view.status != status {
            view.status = status;
            drop(view);
            (self.changed)();
        }
    }

    fn set_assistants(&self, assistants: Vec<Assistant>) {
        lock(&self.view).assistants = assistants;
        (self.changed)();
    }

    fn save(&self, credentials: Credentials) -> io::Result<()> {
        let text = Zeroizing::new(serde_json::to_string(&credentials)?);
        write_private(&self.path, text.as_bytes())?;
        lock(&self.view).address = Some(credentials.address.clone());
        *lock(&self.credentials) = Some(credentials);
        info!("this PC was linked to a relay");
        Ok(())
    }

    fn forget(&self) {
        if let Err(e) = fs::remove_file(&self.path) {
            if e.kind() != io::ErrorKind::NotFound {
                warn!("could not delete the relay token: {e}");
            }
        }
        *lock(&self.credentials) = None;
        lock(&self.view).address = None;
        (self.changed)();
    }

    /// `true` when it shows that this PC was accepted.
    async fn receive(
        self: &Arc<Self>,
        text: &str,
        address: &str,
        answers: &mpsc::UnboundedSender<String>,
    ) -> Result<bool, End> {
        // `pong` and whatever a newer relay may add.
        let Ok(message) = serde_json::from_str::<Incoming>(text) else {
            return Ok(false);
        };
        match message {
            Incoming::Unknown => Ok(false),
            Incoming::Paired { token } => {
                let shared = Arc::clone(self);
                let credentials = Credentials {
                    address: address.trim_end_matches('/').to_owned(),
                    token,
                };
                match tokio::task::spawn_blocking(move || shared.save(credentials)).await {
                    Ok(Ok(())) => Ok(false),
                    Ok(Err(e)) => Err(End::Stop(format!("No se pudo guardar el vínculo: {e}"))),
                    Err(e) => Err(End::Stop(format!("No se pudo guardar el vínculo: {e}"))),
                }
            }
            Incoming::Assistants { items } => {
                self.set_assistants(items);
                Ok(true)
            }
            Incoming::Call(call) => {
                let shared = Arc::clone(self);
                let answers = answers.clone();
                // On its own, so that it ends even if the connection drops.
                tokio::spawn(async move {
                    let id = call.id.clone();
                    let answer = match shared.serve(call).await {
                        Ok(data) => json!({ "type": "result", "id": id, "ok": true, "data": data }),
                        Err(error) => json!({ "type": "result", "id": id, "ok": false, "error": error }),
                    };
                    let _ = answers.send(answer.to_string());
                });
                Ok(false)
            }
        }
    }

    async fn serve(self: &Arc<Self>, call: Call) -> Done {
        let label = clean_label(&call.assistant.label);
        let text = call.args.get("texto").and_then(Value::as_str);
        let mut entry = AuditEntry {
            at_ms: now_ms(),
            assistant: label.clone(),
            assistant_id: call.assistant.id.chars().take(64).collect(),
            tool: call.tool.chars().take(64).collect(),
            bytes: text.map_or(0, str::len),
            ok: false,
            error: None,
            msg_id: None,
        };
        let done = match Arc::clone(&self.slots).try_acquire_owned() {
            Err(_) => Err("El PC está ocupado con otras llamadas. Reintenta en unos segundos.".into()),
            Ok(_slot) if !self.has_room() => {
                Err("Demasiadas llamadas seguidas. Espera un minuto.".into())
            }
            Ok(_slot) => {
                let shared = Arc::clone(self);
                match tokio::task::spawn_blocking(move || shared.audit.check()).await {
                    Ok(Ok(())) => match call.tool.as_str() {
                        "listar_equipos" => self.list_devices().await,
                        "enviar_mensaje" => self.send_message(&label, text.unwrap_or_default()).await,
                        _ => Err("Esta versión de la app no sabe hacer eso.".into()),
                    },
                    failed => {
                        warn!("remote call refused, the record cannot be written: {failed:?}");
                        Err("El PC no puede escribir su registro, así que no hizo nada.".into())
                    }
                }
            }
        };
        entry.ok = done.is_ok();
        entry.error = done.as_ref().err().cloned();
        entry.msg_id = done
            .as_ref()
            .ok()
            .and_then(|d| d.get("msg_id")?.as_str().map(str::to_owned));
        let shared = Arc::clone(self);
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(e) = shared.audit.add(&entry) {
                warn!("could not note a remote call: {e}");
            }
            let mut view = lock(&shared.view);
            if let Some(a) = view.assistants.iter_mut().find(|a| a.id == entry.assistant_id) {
                a.last_used_at_ms = Some(entry.at_ms);
            }
            view.recent.insert(0, entry);
            view.recent.truncate(RECENT);
        })
        .await;
        (self.changed)();
        done
    }

    fn has_room(&self) -> bool {
        let mut calls = lock(&self.calls);
        while calls.front().is_some_and(|at| at.elapsed() > Duration::from_secs(60)) {
            calls.pop_front();
        }
        let room = calls.len() < MAX_CALLS_PER_MINUTE;
        if room {
            calls.push_back(Instant::now());
        }
        room
    }

    async fn list_devices(&self) -> Done {
        let peers = self.engine.list_peers().await.map_err(|e| plain_error(&e))?;
        let nicknames = self.engine.chat_meta().await.map_err(|e| plain_error(&e))?.nicknames;
        let devices: Vec<_> = peers
            .into_iter()
            .map(|p| {
                let name = nicknames.get(&p.device_id).cloned().unwrap_or(p.display_name);
                json!({ "nombre": name, "en_linea": p.online })
            })
            .collect();
        Ok(json!({
            "pc": {
                "nombre": self.engine.local_info().display_name,
                "version": env!("CARGO_PKG_VERSION"),
                "en_linea": true,
            },
            "equipos": devices,
        }))
    }

    async fn send_message(&self, label: &str, text: &str) -> Done {
        if text.trim().is_empty() {
            return Err("El texto está vacío.".into());
        }
        let text = with_label(label, text);
        if text.len() > MAX_TEXT_MESSAGE_BYTES {
            return Err("El texto es demasiado largo.".into());
        }
        let record = self.engine.send_text(text).await.map_err(|e| plain_error(&e))?;
        // It is already saved: not knowing who is online is no reason to say that it failed.
        let online = self
            .engine
            .list_peers()
            .await
            .map_or(0, |peers| peers.iter().filter(|p| p.online).count());
        Ok(json!({
            "msg_id": msg_id_to_uuid_string(&record.msg_id),
            "equipos_en_linea": online,
            "nota": if online == 0 {
                "Guardado en el PC. Llegará a los demás equipos cuando vuelvan a la misma red."
            } else {
                "Guardado en el PC y enviado a los equipos en línea."
            },
        }))
    }
}

fn plain_error(e: &SyncError) -> String {
    warn!("remote call failed: {e}");
    match e {
        SyncError::Storage(e) if StorageError::is_insufficient_space(e) => {
            "El PC no tiene espacio en el disco.".into()
        }
        _ => "El PC no pudo hacerlo por un error interno.".into(),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The person chose it when linking. Checked again, since it goes in front of every message.
fn clean_label(given: &str) -> String {
    let label: String = given
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
        .take(MAX_LABEL_CHARS)
        .collect();
    match label.trim() {
        "" => "Asistente".into(),
        label => label.into(),
    }
}

/// On a line of its own when the text starts with a heading, a list or similar, which only count
/// at the start of a line.
fn with_label(label: &str, text: &str) -> String {
    let text = text.trim_start_matches(['\r', '\n']);
    let start = text.trim_start();
    let digits = start.trim_start_matches(|c: char| c.is_ascii_digit());
    let is_block = ["#", ">", "|", "```", "~~~", "- ", "* ", "+ ", "---", "***"]
        .iter()
        .any(|mark| start.starts_with(mark))
        || (digits.len() < start.len() && (digits.starts_with(". ") || digits.starts_with(") ")));
    format!("[{label}]{}{text}", if is_block { "\n" } else { " " })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_storage::MessageBody;
    use core_sync::{BlobSink, EngineConfig};
    use tempfile::TempDir;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;

    const KEY: &str = "clave-de-prueba-0123456789abcdef";

    struct Setup {
        dir: TempDir,
        engine: LocalChatEngine,
        relay: RelayController,
        server: TcpListener,
    }

    type Peer = WebSocketStream<TcpStream>;

    fn engine_in(dir: &TempDir) -> LocalChatEngine {
        let sink = crate::sink::DesktopBlobSink::with_inbox_dir(dir.path().join("recibidos"), false);
        LocalChatEngine::new(
            EngineConfig::new(dir.path().to_path_buf(), dir.path().join("staging"), "PC de prueba"),
            Arc::new(sink.unwrap()) as Arc<dyn BlobSink>,
        )
        .unwrap()
    }

    impl Setup {
        async fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let engine = engine_in(&dir);
            let relay = RelayController::new(
                &tokio::runtime::Handle::current(),
                engine.clone(),
                dir.path().into(),
                || {},
            );
            let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
            Self { dir, engine, relay, server }
        }

        fn address(&self) -> String {
            format!("http://{}", self.server.local_addr().unwrap())
        }

        /// Take the next connection and return it with what it sent to identify itself.
        async fn accept(&self) -> (Peer, String) {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(10), self.server.accept())
                .await
                .expect("a connection")
                .unwrap();
            let mut said = String::new();
            #[allow(clippy::result_large_err)]
            let look = |request: &Request, answer: Response| {
                assert_eq!(request.uri().path(), "/device");
                assert_eq!(request.headers()["x-relay-protocol"], PROTOCOL);
                said = request.headers()["authorization"].to_str().unwrap().to_owned();
                Ok(answer)
            };
            let peer = tokio_tungstenite::accept_hdr_async(stream, look).await.unwrap();
            (peer, said)
        }

        async fn refuse(&self, status: u16) {
            let (stream, _) = self.server.accept().await.unwrap();
            #[allow(clippy::result_large_err)]
            let look = |_: &Request, _: Response| {
                let mut answer = ErrorResponse::new(None);
                *answer.status_mut() = status.try_into().unwrap();
                Err(answer)
            };
            assert!(tokio_tungstenite::accept_hdr_async(stream, look).await.is_err());
        }

        async fn link(&self) -> Peer {
            self.relay.set(true);
            self.wait_for(|s| *s == RelayStatus::NotLinked).await;
            self.relay.link(&self.address(), KEY).unwrap();
            let (mut peer, said) = self.accept().await;
            assert_eq!(said, format!("Owner {KEY}"));
            tell(&mut peer, json!({ "type": "paired", "token": "ab".repeat(32) })).await;
            tell(&mut peer, assistants()).await;
            self.wait_for(|s| *s == RelayStatus::On).await;
            peer
        }

        async fn wait_for(&self, ready: impl Fn(&RelayStatus) -> bool) -> RelayStatus {
            for _ in 0..1_000 {
                let status = self.relay.view().status;
                if ready(&status) {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("it stayed in {:?}", self.relay.view().status);
        }

        fn texts(&self) -> Vec<String> {
            let saved = self.engine.storage().list_messages(None, 200).unwrap();
            saved
                .into_iter()
                .filter_map(|m| match m.body {
                    MessageBody::Text { content } => Some(content),
                    MessageBody::Attachment(_) => None,
                })
                .collect()
        }
    }

    fn assistants() -> Value {
        json!({ "type": "assistants", "items": [{
            "id": "1", "label": "Claude", "client": "claude.ai", "linked_at_ms": 1, "last_used_at_ms": null,
        }] })
    }

    async fn tell(peer: &mut Peer, message: Value) {
        peer.send(Message::text(message.to_string())).await.unwrap();
    }

    async fn hear(peer: &mut Peer) -> Value {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(10), peer.next()).await;
            match message.expect("an answer").unwrap().unwrap() {
                Message::Text(t) if t.as_str() == "ping" => {}
                Message::Text(t) => return serde_json::from_str(&t).unwrap(),
                other => panic!("{other:?}"),
            }
        }
    }

    async fn ask(peer: &mut Peer, tool: &str, args: Value) -> Value {
        let who = json!({ "id": "1", "label": "Claude" });
        tell(peer, json!({ "type": "call", "id": "x", "assistant": who, "tool": tool, "args": args })).await;
        let answer = hear(peer).await;
        assert_eq!((&answer["type"], &answer["id"]), (&json!("result"), &json!("x")));
        answer
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn links_once_serves_calls_and_notes_them() {
        let s = Setup::new().await;
        let mut peer = s.link().await;
        assert_eq!(s.relay.view().assistants[0].label, "Claude");

        let sent = ask(&mut peer, "enviar_mensaje", json!({ "texto": "hola 👋" })).await;
        assert_eq!(sent["ok"], true, "{sent}");
        assert_eq!(s.texts(), ["[Claude] hola 👋"]);
        let list = ask(&mut peer, "listar_equipos", json!({})).await;
        assert_eq!(list["data"]["pc"]["nombre"], "PC de prueba");
        assert_eq!(list["data"]["equipos"], json!([]));

        for (tool, args) in [
            ("enviar_mensaje", json!({ "texto": " \n " })),
            ("enviar_mensaje", json!({ "texto": "a".repeat(MAX_TEXT_MESSAGE_BYTES - 5) })),
            ("enviar_mensaje", json!({})),
            ("enviar_mensaje", json!("x")),
            ("leer_chat", json!({})),
        ] {
            assert_eq!(ask(&mut peer, tool, args).await["ok"], false);
        }
        assert_eq!(s.texts().len(), 1);

        let log = fs::read_to_string(s.dir.path().join(crate::relay_audit::AUDIT_FILE)).unwrap();
        assert_eq!(log.lines().count(), 7);
        assert!(!log.contains("hola"), "never the content");
        let recent = s.relay.view().recent;
        assert_eq!(recent.len(), 7);
        assert_eq!(s.relay.view().assistants[0].last_used_at_ms, Some(recent[0].at_ms));
        assert_eq!(recent[6].msg_id.as_deref(), sent["data"]["msg_id"].as_str());

        s.relay.revoke("1".into());
        assert_eq!(hear(&mut peer).await, json!({ "type": "revoke", "assistant_id": "1" }));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reconnects_with_its_own_token_and_forgets_the_key() {
        let s = Setup::new().await;
        drop(s.link().await);
        let saved = fs::read_to_string(s.dir.path().join(CREDENTIALS_FILE)).unwrap();
        assert!(!saved.contains(KEY));
        let (mut peer, said) = s.accept().await;
        assert_eq!(said, format!("Bearer {}", "ab".repeat(32)));
        tell(&mut peer, assistants()).await;
        s.wait_for(|status| *status == RelayStatus::On).await;

        // Off and on again, also in a new run of the app.
        s.relay.set(false);
        s.wait_for(|status| *status == RelayStatus::Off).await;
        while let Some(Ok(message)) = peer.next().await {
            assert!(matches!(message, Message::Close(_)) || message == Message::text("ping"));
        }
        let again = RelayController::new(
            &tokio::runtime::Handle::current(),
            s.engine.clone(),
            s.dir.path().into(),
            || {},
        );
        assert_eq!(again.view().address, Some(s.address()));
        again.set(true);
        let (_peer, said) = s.accept().await;
        assert!(said.starts_with("Bearer "));
        tokio::time::timeout(Duration::from_secs(2), again.close()).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stops_when_only_the_person_can_fix_it() {
        let s = Setup::new().await;
        let mut peer = s.link().await;
        let replaced = CloseFrame { code: CLOSE_REPLACED.into(), reason: "".into() };
        peer.close(Some(replaced)).await.unwrap();
        let status = s.wait_for(|status| matches!(status, RelayStatus::Stopped(_))).await;
        assert!(matches!(status, RelayStatus::Stopped(r) if r.contains("otro PC")));

        s.relay.link(&s.address(), KEY).unwrap();
        s.refuse(403).await;
        s.wait_for(|status| matches!(status, RelayStatus::Stopped(r) if r.contains("clave"))).await;

        s.relay.set(false);
        s.wait_for(|status| *status == RelayStatus::Off).await;
        s.relay.set(true);
        s.refuse(500).await;
        s.wait_for(|status| matches!(status, RelayStatus::Retrying(_))).await;
        s.refuse(401).await;
        s.wait_for(|status| matches!(status, RelayStatus::Stopped(_))).await;
        let more = tokio::time::timeout(Duration::from_secs(2), s.server.accept()).await;
        assert!(more.is_err(), "it does not insist");

        s.relay.unlink();
        s.wait_for(|status| *status == RelayStatus::NotLinked).await;
        assert!(!s.dir.path().join(CREDENTIALS_FILE).exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn does_nothing_without_its_record_or_beyond_its_limit() {
        let s = Setup::new().await;
        let mut peer = s.link().await;
        let log = s.dir.path().join(crate::relay_audit::AUDIT_FILE);
        fs::create_dir(&log).unwrap();
        assert_eq!(ask(&mut peer, "enviar_mensaje", json!({ "texto": "x" })).await["ok"], false);
        assert!(s.texts().is_empty());
        fs::remove_dir(&log).unwrap();
        for _ in 1..MAX_CALLS_PER_MINUTE {
            assert_eq!(ask(&mut peer, "listar_equipos", json!({})).await["ok"], true);
        }
        assert_eq!(ask(&mut peer, "listar_equipos", json!({})).await["ok"], false);
    }

    #[test]
    fn addresses_are_cleaned_and_never_plain_http() {
        for (given, clean) in [
            ("transferencia-local.ejemplo.workers.dev", "https://transferencia-local.ejemplo.workers.dev/"),
            (" https://a.workers.dev/mcp?x=1#y ", "https://a.workers.dev/"),
            ("http://localhost:8787", "http://localhost:8787/"),
        ] {
            assert_eq!(parse_address(given).unwrap().as_str(), clean);
        }
        for bad in ["", "http://a.workers.dev", "ftp://a", "https://yo:clave@a.dev", "http://192.168.1.2", "https://"] {
            assert!(parse_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn labels_do_not_break_the_message() {
        assert_eq!(with_label("Claude", "hola"), "[Claude] hola");
        assert_eq!(with_label("Claude", "\n\n# Título"), "[Claude]\n# Título");
        assert_eq!(with_label("Claude", "- uno\n- dos"), "[Claude]\n- uno\n- dos");
        assert_eq!(with_label("Claude", "1. uno"), "[Claude]\n1. uno");
        assert_eq!(with_label("Claude", "**Listo**, 3.5"), "[Claude] **Listo**, 3.5");
        assert_eq!(with_label("Claude", "3.5 puntos"), "[Claude] 3.5 puntos");
        assert_eq!(clean_label("[Cla]ude\n"), "Claude");
        assert_eq!(clean_label("[]"), "Asistente");
    }

    #[test]
    fn waits_longer_each_time_up_to_a_minute() {
        for (failures, top) in [(1, 1), (2, 2), (6, 32), (7, 60), (u32::MAX, 60)] {
            let wait = backoff(failures);
            let top = Duration::from_secs(top);
            assert!(wait <= top && wait >= top / 2, "{failures}: {wait:?}");
        }
    }
}
