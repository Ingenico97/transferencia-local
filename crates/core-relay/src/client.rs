use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::prelude::{Engine as _, BASE64_STANDARD};
use core_storage::DeviceId;
use core_sync::{ring_crypto_provider, ExternalContent, ExternalMessage, LocalChatEngine, SyncError};
use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{connect_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream};
use tracing::{info, warn};
use url::Url;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use crate::link::{link_uri, parse_address, parse_link_uri, MIN_KEY_LENGTH};
use crate::seal::{id_from_hex, open, split_head, ContentHead, ItemHead};
use crate::words::{caption, clean_label, with_label};

const PROTOCOL: &str = "2";
/// Name in the chat of what comes from the relay. Each message says which assistant it is from.
const ORIGIN_NAME: &str = "Asistentes";
const MAX_INCOMING: usize = 4 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const SEND_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_WAIT: Duration = Duration::from_secs(60);
/// How long the relay has to answer when there are doubts about the connection.
const NUDGE_WAIT: Duration = Duration::from_secs(10);
/// Between attempts to save something, when there is no space or the folder is missing.
const SAVE_RETRY: Duration = Duration::from_secs(30);
const MAX_SAVE_RETRY: Duration = Duration::from_secs(600);

const CLOSE_REPLACED: u16 = 4001;
const CLOSE_UNLINKED: u16 = 4002;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Pc,
    Android,
}

impl Kind {
    /// Less often on Android, where each one wakes the radio up.
    fn ping_every(self) -> Duration {
        Duration::from_secs(match self {
            Self::Pc => 30,
            Self::Android => 90,
        })
    }

    /// Without hearing anything for this long, the connection is dead even if nobody has noticed.
    fn silence(self) -> Duration {
        Duration::from_secs(match self {
            Self::Pc => 75,
            Self::Android => 200,
        })
    }

    fn noun(self) -> &'static str {
        match self {
            Self::Pc => "este PC",
            Self::Android => "este equipo",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RelayStatus {
    #[default]
    Off,
    /// This device has no relay yet.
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LinkedDevice {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub online: bool,
    pub linked_at_ms: u64,
    pub last_seen_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkCode {
    pub uri: String,
    pub expires_at_ms: u64,
}

/// What the settings show.
#[derive(Debug, Clone, Default)]
pub struct RelayView {
    pub status: RelayStatus,
    pub address: Option<String>,
    /// Which one of `devices` is this.
    pub device_id: Option<String>,
    pub devices: Vec<LinkedDevice>,
    pub assistants: Vec<Assistant>,
    /// To link an Android, after asking for it.
    pub code: Option<LinkCode>,
    /// Why something that arrived is not in the chat yet.
    pub problem: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Credentials {
    /// Kept next to the token, so that it is never sent to another address.
    address: String,
    token: Zeroizing<String>,
    /// Opens what the relay keeps for this device. Missing in what v0.7 saved.
    #[serde(default)]
    secret: Option<Zeroizing<String>>,
}

impl Credentials {
    fn secret(&self) -> Option<StaticSecret> {
        let bytes = Zeroizing::new(BASE64_STANDARD.decode(self.secret.as_deref()?).ok()?);
        Some(StaticSecret::from(<[u8; 32]>::try_from(bytes.as_slice()).ok()?))
    }
}

/// Something that only the PC can do.
#[derive(Debug, Deserialize)]
pub struct Call {
    pub id: String,
    pub assistant: Caller,
    pub tool: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Deserialize)]
pub struct Caller {
    pub id: String,
    pub label: String,
}

/// What a call did, or why not, in words for the assistant.
pub type Done = Result<Value, String>;

/// A message that came from the relay, for the record of what the assistants did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    pub assistant: String,
    pub msg_id: [u8; 16],
    pub bytes: u64,
    /// Name of the file, if it was one.
    pub file: Option<String>,
}

/// What each platform does in its own way.
pub trait Host: Send + Sync + 'static {
    /// Keep the secrets where only this app can read them, or delete them.
    fn save(&self, credentials: Option<&[u8]>) -> io::Result<()>;

    /// There is something new in [`RelayClient::view`].
    fn changed(&self) {}

    /// Whether what arrives can be noted. Without it nothing is saved, and it stays in the relay.
    fn can_note(&self) -> io::Result<()> {
        Ok(())
    }

    fn received(&self, _what: Received) {}

    /// Something is being saved, or not any more. Android must not fall asleep meanwhile.
    fn busy(&self, _on: bool) {}

    fn call(self: Arc<Self>, _call: Call) -> BoxFuture<'static, Done> {
        Box::pin(async { Err("Este equipo no puede hacer eso.".into()) })
    }
}

enum Order {
    Link(Way),
    Revoke(String),
    RemoveDevice(String),
    NewCode,
    Unlink,
    Nudge,
}

/// How this device identifies itself.
enum Way {
    /// The owner's key, the first time on the PC.
    Key(Url, Zeroizing<String>),
    /// The code that the PC shows, the first time on an Android.
    Code(Url, Zeroizing<String>),
    Token(Credentials),
}

/// Opens, keeps and closes the connection while the app is running.
pub struct RelayClient {
    want: watch::Sender<bool>,
    orders: mpsc::UnboundedSender<Order>,
    shared: Arc<Shared>,
    supervisor: JoinHandle<()>,
}

struct Shared {
    engine: LocalChatEngine,
    host: Arc<dyn Host>,
    kind: Kind,
    credentials: Mutex<Option<Credentials>>,
    view: Mutex<RelayView>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl RelayClient {
    /// `saved` is what [`Host::save`] was last given.
    pub fn new(
        rt: &tokio::runtime::Handle,
        engine: LocalChatEngine,
        host: Arc<dyn Host>,
        kind: Kind,
        saved: Option<&[u8]>,
    ) -> Self {
        let credentials = saved.and_then(|bytes| serde_json::from_slice::<Credentials>(bytes).ok());
        let shared = Arc::new(Shared {
            view: Mutex::new(RelayView {
                address: credentials.as_ref().map(|c| c.address.clone()),
                ..Default::default()
            }),
            engine,
            host,
            kind,
            credentials: Mutex::new(credentials),
        });
        let (want, wanted) = watch::channel(false);
        let (orders, asked) = mpsc::unbounded_channel();
        let supervisor = rt.spawn(supervise(Arc::clone(&shared), wanted, asked));
        Self { want, orders, shared, supervisor }
    }

    pub fn set(&self, on: bool) {
        self.want.send_if_modified(|current| std::mem::replace(current, on) != on);
    }

    pub fn view(&self) -> RelayView {
        lock(&self.shared.view).clone()
    }

    pub fn is_linked(&self) -> bool {
        lock(&self.shared.credentials).is_some()
    }

    /// Link this PC with the owner's key, which is used once and not kept.
    pub fn link_with_key(&self, address: &str, key: &str) -> Result<(), String> {
        let address = parse_address(address)?;
        let key = key.trim();
        if key.len() < MIN_KEY_LENGTH || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(format!(
                "La clave única tiene al menos {MIN_KEY_LENGTH} caracteres, sin espacios ni tildes."
            ));
        }
        let _ = self.orders.send(Order::Link(Way::Key(address, Zeroizing::new(key.to_owned()))));
        Ok(())
    }

    /// Link this Android with the QR of the PC.
    pub fn link_with_uri(&self, uri: &str) -> Result<(), String> {
        let (address, code) = parse_link_uri(uri)?;
        let _ = self.orders.send(Order::Link(Way::Code(address, code)));
        Ok(())
    }

    /// Ask for a code to link an Android. It appears in the view.
    pub fn new_code(&self) {
        let _ = self.orders.send(Order::NewCode);
    }

    pub fn forget_code(&self) {
        lock(&self.shared.view).code = None;
    }

    pub fn revoke(&self, assistant_id: String) {
        let _ = self.orders.send(Order::Revoke(assistant_id));
    }

    pub fn remove_device(&self, device_id: String) {
        let _ = self.orders.send(Order::RemoveDevice(device_id));
    }

    pub fn unlink(&self) {
        let _ = self.orders.send(Order::Unlink);
    }

    /// The network changed, or it is a good moment to look: connect now if it was waiting, or
    /// check that the connection is still there.
    pub fn nudge(&self) {
        let _ = self.orders.send(Order::Nudge);
    }

    /// Disconnect. Something that was being saved finishes, or comes again next time.
    pub async fn close(self) {
        drop(self.want);
        let _ = self.supervisor.await;
    }
}

/// How a connection ended.
enum End {
    /// It was turned off or the app is closing.
    Asked,
    Retry(String),
    Stop(String),
    Unlinked,
    Link(Way),
}

async fn supervise(
    shared: Arc<Shared>,
    mut want: watch::Receiver<bool>,
    mut orders: mpsc::UnboundedReceiver<Order>,
) {
    let mut linking: Option<Way> = None;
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
            (true, Some(way), ..) => Some(way),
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
            let first_time = !matches!(way, Way::Token(_));
            match session(&shared, way, &mut want, &mut orders, &mut failures).await {
                End::Asked => {}
                End::Link(way) => {
                    stopped = None;
                    linking = Some(way);
                }
                End::Unlinked => shared.forget(),
                End::Stop(reason) => {
                    warn!("remote access stopped: {reason}");
                    stopped = Some(reason);
                }
                // The key and the code are not kept to try again.
                End::Retry(reason) if first_time && !shared.is_linked() => stopped = Some(reason),
                End::Retry(reason) => {
                    failures = failures.saturating_add(1);
                    if failures == 1 {
                        info!("remote access disconnected: {reason}");
                    }
                    shared.set_status(RelayStatus::Retrying(reason));
                    wait = Some(backoff(failures));
                }
            }
            shared.clear_connection();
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
                Some(Order::Link(way)) => {
                    stopped = None;
                    failures = 0;
                    linking = Some(way);
                }
                Some(Order::Unlink) => {
                    stopped = None;
                    failures = 0;
                    shared.forget();
                }
                Some(Order::Nudge | Order::Revoke(_) | Order::RemoveDevice(_) | Order::NewCode) => {}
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
    // `http` only passes `parse_address` on this same device.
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

fn why_not_connected(e: &WsError, way: &Way, kind: Kind) -> End {
    let WsError::Http(answer) = e else {
        return End::Retry("Sin conexión con el relevo.".into());
    };
    match (answer.status().as_u16(), way) {
        (403, Way::Key(..)) => End::Stop("Esa no es la clave única del relevo.".into()),
        (429, Way::Key(..)) => End::Stop("Demasiados intentos. Espera diez minutos.".into()),
        (503, Way::Key(..)) => End::Stop("Al relevo le falta la clave única en Cloudflare.".into()),
        (401, Way::Code(..)) => End::Stop("Ese código ya se usó o venció. Pide otro en el PC.".into()),
        (409, Way::Code(..)) => End::Stop("El relevo ya tiene demasiados equipos. Quita alguno en el PC.".into()),
        (401, Way::Token(_)) => End::Stop(format!("El relevo ya no reconoce {}. Vuelve a vincularlo.", kind.noun())),
        (400, _) => End::Stop("El relevo es de una versión anterior. Hay que actualizarlo en Cloudflare.".into()),
        (404 | 426, _) => End::Stop("Esa dirección no es de un relevo.".into()),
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
    let (address, authorization) = match &way {
        Way::Key(address, key) => (address.as_str(), Zeroizing::new(format!("Owner {}", **key))),
        Way::Code(address, code) => (address.as_str(), Zeroizing::new(format!("Code {}", **code))),
        Way::Token(c) => (c.address.as_str(), Zeroizing::new(format!("Bearer {}", *c.token))),
    };
    let connected = tokio::select! {
        _ = want.changed() => return End::Asked,
        r = tokio::time::timeout(CONNECT_TIMEOUT, connect(address, &authorization)) => r,
    };
    let mut socket = match connected {
        Ok(Ok(socket)) => socket,
        Ok(Err(e)) => return why_not_connected(&e, &way, shared.kind),
        Err(_) => return End::Retry("El relevo no respondió.".into()),
    };

    let (answers, mut to_send) = mpsc::unbounded_channel::<String>();
    // What is being saved stops with the connection: the relay sends it again.
    let mut saving = JoinSet::new();
    let mut relay_id: Option<DeviceId> = None;
    let mut ping = tokio::time::interval(shared.kind.ping_every());
    let mut heard = Instant::now();
    let mut answer_by: Option<tokio::time::Instant> = None;
    let lost = || End::Retry("Se perdió la conexión con el relevo.".into());
    loop {
        let outgoing = tokio::select! {
            _ = want.changed() => {
                let _ = tokio::time::timeout(Duration::from_millis(300), socket.close(None)).await;
                return End::Asked;
            }
            order = orders.recv() => match order {
                Some(Order::Link(way)) => return End::Link(way),
                Some(Order::Revoke(id)) => json!({ "type": "revoke", "assistant_id": id }).to_string(),
                Some(Order::RemoveDevice(id)) => json!({ "type": "remove_device", "device_id": id }).to_string(),
                Some(Order::NewCode) => json!({ "type": "new_code" }).to_string(),
                Some(Order::Nudge) => {
                    answer_by.get_or_insert_with(|| tokio::time::Instant::now() + NUDGE_WAIT);
                    "ping".to_owned()
                }
                Some(Order::Unlink) => {
                    let bye = json!({ "type": "unlink" }).to_string();
                    let _ = tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::text(bye))).await;
                    return End::Unlinked;
                }
                None => return End::Asked,
            },
            () = async { tokio::time::sleep_until(answer_by.expect("checked")).await }, if answer_by.is_some() => {
                return lost();
            }
            _ = ping.tick() => {
                if heard.elapsed() > shared.kind.silence() {
                    return lost();
                }
                "ping".to_owned()
            }
            Some(answer) = to_send.recv() => answer,
            message = socket.next() => {
                heard = Instant::now();
                answer_by = None;
                match message {
                    Some(Ok(Message::Text(text))) => {
                        match shared.receive(&text, address, &answers, &mut saving, &mut relay_id).await {
                            Ok(true) => {
                                *failures = 0;
                                shared.set_status(RelayStatus::On);
                            }
                            Ok(false) => {}
                            Err(end) => return end,
                        }
                    }
                    Some(Ok(Message::Binary(frame))) => {
                        let Some(relay_id) = relay_id else { continue };
                        let (shared, answers) = (Arc::clone(shared), answers.clone());
                        saving.spawn(async move {
                            let _busy = Busy::new(&shared);
                            shared.take_item(relay_id, &frame, &answers).await;
                        });
                    }
                    Some(Ok(Message::Close(frame))) => {
                        return match frame.map(|f| u16::from(f.code)) {
                            Some(CLOSE_REPLACED) => End::Stop(match shared.kind {
                                Kind::Pc => "Este relevo se vinculó con otro PC o con otra ventana de la app.".into(),
                                Kind::Android => "Este vínculo se está usando desde otra copia de la app.".into(),
                            }),
                            Some(CLOSE_UNLINKED) => End::Unlinked,
                            _ => End::Retry("El relevo cerró la conexión.".into()),
                        };
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => return lost(),
                }
                continue;
            }
        };
        match tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::text(outgoing))).await {
            Ok(Ok(())) => {}
            _ => return lost(),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Incoming {
    Paired { token: Zeroizing<String> },
    Welcome { relay_id: String, device_id: String },
    Assistants { items: Vec<Assistant> },
    Devices { items: Vec<LinkedDevice> },
    Code { code: String, expires_at_ms: u64 },
    Marks { items: Vec<MarkHead> },
    Call(Call),
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct MarkHead {
    seq: u64,
    msg_id: String,
    created_at_ms: u64,
}

fn ack(seq: u64) -> String {
    json!({ "type": "ack", "seq": seq }).to_string()
}

/// Also ends when the connection drops halfway.
struct Busy(Arc<Shared>);

impl Busy {
    fn new(shared: &Arc<Shared>) -> Self {
        shared.host.busy(true);
        Self(Arc::clone(shared))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.host.busy(false);
    }
}

impl Shared {
    fn set_status(&self, status: RelayStatus) {
        let mut view = lock(&self.view);
        if view.status != status {
            view.status = status;
            drop(view);
            self.host.changed();
        }
    }

    fn change(&self, change: impl FnOnce(&mut RelayView)) {
        change(&mut lock(&self.view));
        self.host.changed();
    }

    fn clear_connection(&self) {
        self.change(|v| {
            v.assistants.clear();
            v.devices.clear();
            v.code = None;
            v.problem = None;
        });
    }

    fn is_linked(&self) -> bool {
        lock(&self.credentials).is_some()
    }

    async fn save(self: &Arc<Self>, credentials: Credentials) -> Result<(), End> {
        let shared = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let text = Zeroizing::new(serde_json::to_vec(&credentials)?);
            shared.host.save(Some(&text))?;
            lock(&shared.view).address = Some(credentials.address.clone());
            *lock(&shared.credentials) = Some(credentials);
            Ok(())
        })
        .await
        .unwrap_or_else(|e| Err(io::Error::other(e)))
        .map_err(|e| End::Stop(format!("No se pudo guardar el vínculo: {e}")))
    }

    fn forget(&self) {
        if let Err(e) = self.host.save(None) {
            warn!("could not delete the relay token: {e}");
        }
        *lock(&self.credentials) = None;
        self.change(|v| {
            v.address = None;
            v.device_id = None;
        });
    }

    /// The key of this device, made the first time.
    async fn secret(self: &Arc<Self>) -> Result<StaticSecret, End> {
        let Some(mut credentials) = lock(&self.credentials).clone() else {
            return Err(End::Retry("El relevo no terminó de vincular.".into()));
        };
        if let Some(secret) = credentials.secret() {
            return Ok(secret);
        }
        let secret = StaticSecret::from(rand::random::<[u8; 32]>());
        credentials.secret = Some(Zeroizing::new(BASE64_STANDARD.encode(secret.as_bytes())));
        // Before anyone seals something for it.
        self.save(credentials).await?;
        Ok(secret)
    }

    /// `true` when it shows that this device was accepted.
    async fn receive(
        self: &Arc<Self>,
        text: &str,
        address: &str,
        answers: &mpsc::UnboundedSender<String>,
        saving: &mut JoinSet<()>,
        relay_id: &mut Option<DeviceId>,
    ) -> Result<bool, End> {
        // `pong` and whatever a newer relay may add.
        let Ok(message) = serde_json::from_str::<Incoming>(text) else {
            return Ok(false);
        };
        match message {
            Incoming::Unknown => {}
            Incoming::Paired { token } => {
                // The same key as before, if there was one: something may be waiting for it.
                let secret = lock(&self.credentials).as_ref().and_then(|c| c.secret.clone());
                let address = address.trim_end_matches('/').to_owned();
                self.save(Credentials { address, token, secret }).await?;
                info!("this device was linked to a relay");
            }
            Incoming::Welcome { relay_id: id, device_id } => {
                let origin = id_from_hex(&id).ok_or_else(|| End::Retry("El relevo respondió algo extraño.".into()))?;
                let hello = self.hello(origin).await?;
                *relay_id = Some(origin);
                self.change(|v| v.device_id = Some(device_id));
                let _ = answers.send(hello);
                return Ok(true);
            }
            Incoming::Assistants { items } => self.change(|v| v.assistants = items),
            Incoming::Devices { items } => self.change(|v| {
                // The code was used, and is good only once.
                if items.len() > v.devices.len() && !v.devices.is_empty() {
                    v.code = None;
                }
                v.devices = items;
            }),
            Incoming::Code { code, expires_at_ms } => {
                let uri = link_uri(address, &code);
                self.change(|v| v.code = Some(LinkCode { uri, expires_at_ms }));
            }
            Incoming::Marks { items } => {
                let Some(origin) = *relay_id else { return Ok(false) };
                let (shared, answers) = (Arc::clone(self), answers.clone());
                saving.spawn(async move {
                    let _busy = Busy::new(&shared);
                    shared.take_marks(origin, items, &answers).await;
                });
            }
            Incoming::Call(call) => {
                let (host, answers) = (Arc::clone(&self.host), answers.clone());
                // On its own, so that it ends even if the connection drops.
                tokio::spawn(async move {
                    let id = call.id.clone();
                    let answer = match host.call(call).await {
                        Ok(data) => json!({ "type": "result", "id": id, "ok": true, "data": data }),
                        Err(error) => json!({ "type": "result", "id": id, "ok": false, "error": error }),
                    };
                    let _ = answers.send(answer.to_string());
                });
            }
        }
        Ok(false)
    }

    /// Who this device is and what it already has, perhaps from another one at home.
    async fn hello(self: &Arc<Self>, origin: DeviceId) -> Result<String, End> {
        let secret = self.secret().await?;
        let failed = |e: SyncError| End::Retry(format!("No se pudo leer el historial: {e}"));
        let progress = self.engine.external_progress(origin).await.map_err(failed)?;
        let named = self.engine.chat_meta().await.map_err(failed)?.nicknames.contains_key(&origin);
        if !named {
            self.engine.set_nickname(origin, ORIGIN_NAME.into()).await.map_err(failed)?;
        }
        Ok(json!({
            "type": "hello",
            "name": self.engine.local_info().display_name,
            "public_key": BASE64_STANDARD.encode(PublicKey::from(&secret).as_bytes()),
            "have": progress.have,
            "except": progress.without_file.into_iter().collect::<BTreeSet<_>>(),
        })
        .to_string())
    }

    /// Save it, insisting while it cannot be, and only then say so to the relay.
    async fn take_item(&self, origin: DeviceId, frame: &[u8], answers: &mpsc::UnboundedSender<String>) {
        let Some((head, sealed)) = split_head::<ItemHead>(frame) else {
            warn!("the relay sent something that is not a message");
            return;
        };
        let Some(msg_id) = id_from_hex(&head.msg_id) else { return };
        let message = |content| ExternalMessage {
            origin,
            seq: head.seq,
            msg_id,
            created_at_ms: head.created_at_ms,
            content,
        };
        let secret = lock(&self.credentials).as_ref().and_then(Credentials::secret);
        let content = secret
            .and_then(|secret| open(&origin, &secret, &head, sealed))
            .and_then(|content| read_content(&content));
        let Some((content, assistant)) = content else {
            // Its place is kept, or nothing else would ever arrive.
            warn!("message {} of the relay could not be opened", head.seq);
            self.insist(message(ExternalContent::Mark)).await;
            let _ = answers.send(ack(head.seq));
            return;
        };
        let (bytes, file) = match &content {
            ExternalContent::Text(text) => (text.len(), None),
            ExternalContent::File { name, bytes, .. } => (bytes.len(), Some(name.clone())),
            ExternalContent::Mark => (0, None),
        };
        self.insist(message(content)).await;
        self.host.received(Received { assistant, msg_id, bytes: bytes as u64, file });
        let _ = answers.send(ack(head.seq));
    }

    async fn take_marks(&self, origin: DeviceId, items: Vec<MarkHead>, answers: &mpsc::UnboundedSender<String>) {
        let mut last = None;
        for MarkHead { seq, msg_id, created_at_ms } in items {
            let Some(msg_id) = id_from_hex(&msg_id) else { return };
            self.insist(ExternalMessage { origin, seq, msg_id, created_at_ms, content: ExternalContent::Mark })
                .await;
            last = Some(seq);
        }
        if let Some(seq) = last {
            let _ = answers.send(ack(seq));
        }
    }

    async fn insist(&self, message: ExternalMessage) {
        let mut wait = SAVE_RETRY;
        loop {
            let failed = match self.host.can_note() {
                Ok(()) => match self.engine.ingest_external(message.clone()).await {
                    Ok(()) => {
                        if lock(&self.view).problem.is_some() {
                            self.change(|v| v.problem = None);
                        }
                        return;
                    }
                    // It is not going to be right later. An empty mark in its place always is.
                    Err(SyncError::InvalidInput(e)) if message.content != ExternalContent::Mark => {
                        warn!("message {} of the relay refused: {e}", message.seq);
                        let mark = ExternalMessage { content: ExternalContent::Mark, ..message.clone() };
                        Box::pin(self.insist(mark)).await;
                        return;
                    }
                    Err(e) => {
                        warn!("message {} of the relay not saved: {e}", message.seq);
                        e.download_message()
                    }
                },
                Err(e) => {
                    warn!("message {} of the relay not saved, the record cannot be written: {e}", message.seq);
                    "No se puede escribir el registro de llamadas.".into()
                }
            };
            self.change(|v| v.problem = Some(failed));
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(MAX_SAVE_RETRY);
        }
    }
}

/// The message as it goes in the chat, and who it is from.
fn read_content(content: &[u8]) -> Option<(ExternalContent, String)> {
    let (head, file) = split_head::<ContentHead>(content)?;
    Some(match head {
        ContentHead::Text { label, text } => {
            let label = clean_label(&label);
            (ExternalContent::Text(with_label(&label, &text)), label)
        }
        ContentHead::File { label, name, comment } => {
            let label = clean_label(&label);
            // The relay already measured it. The file matters more than what is said of it.
            let caption = caption(&label, comment.as_deref()).unwrap_or_else(|_| format!("[{label}]"));
            (ExternalContent::File { name, caption: Some(caption), bytes: file.to_vec() }, label)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_longer_each_time_up_to_a_minute() {
        for (failures, top) in [(1, 1), (2, 2), (6, 32), (7, 60), (u32::MAX, 60)] {
            let wait = backoff(failures);
            let top = Duration::from_secs(top);
            assert!(wait <= top && wait >= top / 2, "{failures}: {wait:?}");
        }
    }

    #[test]
    fn the_link_of_v0_7_is_still_good() {
        let old = json!({ "address": "https://a.workers.dev", "token": "ab".repeat(32) }).to_string();
        let read: Credentials = serde_json::from_str(&old).unwrap();
        assert!(read.secret().is_none());
    }
}
