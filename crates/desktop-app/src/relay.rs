//! Remote access on the PC: what only it can do for the assistants of the person, which is to take
//! screenshots and send files of its folder. The connection, and what they send to every device,
//! is in `core-relay`. It is off by default and opens no port.
//!
//! What it sends goes through the same engine calls as the window.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::prelude::{Engine as _, BASE64_STANDARD};
use core_relay::{caption, clean_label, with_label, Call, Done, Host, Kind, Received, RelayClient};
use core_storage::{
    check_free_space, hash_file, msg_id_to_uuid_string, sanitize_filename, MessageBody, StorageError,
    MAX_TEXT_MESSAGE_BYTES,
};
use core_sync::{BlobSink, LocalChatEngine, SyncError};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tracing::warn;
use zeroize::Zeroizing;

use crate::bridge::find_in_inbox;
use crate::clipboard::{cleanup_clipboard_temp, encode_rgba_to_staging_png};
use crate::private_file::write_private;
use crate::relay_audit::{AuditEntry, AuditLog};
use crate::screenshot::{self, Screen};
use crate::sink::DesktopBlobSink;

const CREDENTIALS_FILE: &str = "relay_token";
const MAX_CONCURRENT: usize = 4;
/// Of all the assistants together, in case the relay stopped limiting them.
const MAX_CALLS_PER_MINUTE: usize = 60;
const MAX_SCREENSHOTS_PER_MINUTE: usize = 6;
/// Of a file written by an assistant. The free plan of Cloudflare has little time for more.
const MAX_NEW_FILE: usize = 1536 * 1024;
const JOBS_GRACE: Duration = Duration::from_millis(500);
/// How many calls the settings show.
const RECENT: usize = 30;

/// What the settings show.
#[derive(Debug, Clone, Default)]
pub struct RelayView {
    pub link: core_relay::RelayView,
    pub recent: Vec<AuditEntry>,
}

/// The connection with the relay, and what this PC does for it.
pub struct RelayController {
    client: RelayClient,
    shared: Arc<Shared>,
}

struct Shared {
    engine: LocalChatEngine,
    sink: Arc<DesktopBlobSink>,
    data_dir: PathBuf,
    staging_dir: PathBuf,
    path: PathBuf,
    audit: AuditLog,
    recent: Mutex<Vec<AuditEntry>>,
    slots: Arc<Semaphore>,
    calls: Mutex<VecDeque<Instant>>,
    screenshots: Mutex<VecDeque<Instant>>,
    /// The assistants can see the screenshots.
    preview: AtomicBool,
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
        sink: Arc<DesktopBlobSink>,
        data_dir: PathBuf,
        staging_dir: PathBuf,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let path = data_dir.join(CREDENTIALS_FILE);
        let saved = fs::read(&path).ok().map(Zeroizing::new);
        let audit = AuditLog::new(&data_dir);
        let shared = Arc::new(Shared {
            recent: Mutex::new(audit.recent(RECENT)),
            engine: engine.clone(),
            sink,
            data_dir,
            staging_dir,
            path,
            audit,
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT)),
            calls: Mutex::default(),
            screenshots: Mutex::default(),
            preview: AtomicBool::new(false),
            changed: Box::new(changed),
        });
        let host = Arc::clone(&shared) as Arc<dyn Host>;
        let client = RelayClient::new(rt, engine, host, Kind::Pc, saved.as_ref().map(|b| b.as_slice()));
        Self { client, shared }
    }

    pub fn set(&self, on: bool, preview: bool) {
        self.shared.preview.store(preview, Ordering::Relaxed);
        self.client.set(on);
    }

    pub fn view(&self) -> RelayView {
        RelayView {
            link: self.client.view(),
            recent: lock(&self.shared.recent).clone(),
        }
    }

    pub fn client(&self) -> &RelayClient {
        &self.client
    }

    /// Disconnect and give what is being saved a moment to finish.
    pub async fn close(self) {
        self.client.close().await;
        let _ = tokio::time::timeout(
            JOBS_GRACE,
            self.shared.slots.acquire_many(MAX_CONCURRENT as u32),
        )
        .await;
    }
}

impl Host for Shared {
    fn save(&self, credentials: Option<&[u8]>) -> io::Result<()> {
        match credentials {
            Some(text) => write_private(&self.path, text),
            None => match fs::remove_file(&self.path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        }
    }

    fn changed(&self) {
        (self.changed)();
    }

    fn can_note(&self) -> io::Result<()> {
        self.audit.check()
    }

    fn received(&self, what: Received) {
        self.note(AuditEntry {
            at_ms: now_ms(),
            assistant: what.assistant,
            // The relay does not say it of what every device gets.
            assistant_id: String::new(),
            tool: if what.file.is_some() { "enviar_archivo" } else { "enviar_mensaje" }.into(),
            bytes: what.bytes,
            ok: true,
            error: None,
            msg_id: Some(msg_id_to_uuid_string(&what.msg_id)),
            file: what.file,
            preview: false,
        });
    }

    fn call(self: Arc<Self>, call: Call) -> BoxFuture<'static, Done> {
        Box::pin(async move { self.serve(call).await })
    }
}

impl Shared {
    fn note(&self, entry: AuditEntry) {
        if let Err(e) = self.audit.add(&entry) {
            warn!("could not note a remote call: {e}");
        }
        let mut recent = lock(&self.recent);
        recent.insert(0, entry);
        recent.truncate(RECENT);
        drop(recent);
        (self.changed)();
    }

    async fn serve(self: &Arc<Self>, call: Call) -> Done {
        let label = clean_label(&call.assistant.label);
        let text = call.args.get("texto").and_then(Value::as_str);
        let mut entry = AuditEntry {
            at_ms: now_ms(),
            assistant: label.clone(),
            assistant_id: call.assistant.id.chars().take(64).collect(),
            tool: call.tool.chars().take(64).collect(),
            bytes: text.map_or(0, str::len) as u64,
            ok: false,
            error: None,
            msg_id: None,
            file: None,
            preview: false,
        };
        let done = match Arc::clone(&self.slots).try_acquire_owned() {
            Err(_) => Err("El PC está ocupado con otras llamadas. Reintenta en unos segundos.".into()),
            Ok(_slot) if !has_room(&self.calls, MAX_CALLS_PER_MINUTE) => {
                Err("Demasiadas llamadas seguidas. Espera un minuto.".into())
            }
            Ok(_slot) => {
                let shared = Arc::clone(self);
                match tokio::task::spawn_blocking(move || shared.audit.check()).await {
                    Ok(Ok(())) => match call.tool.as_str() {
                        "listar_equipos" => self.list_devices().await,
                        "enviar_mensaje" => self.send_message(&label, text.unwrap_or_default()).await,
                        "enviar_archivo" => self.send_file(&label, &call.args, &mut entry).await,
                        "sacar_pantallazo" => self.screenshot(&label, &call.args, &mut entry).await,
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
        let _ = tokio::task::spawn_blocking(move || shared.note(entry)).await;
        done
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
        Ok(self.sent(&record.msg_id).await)
    }

    /// The answer when something is already in the chat.
    async fn sent(&self, msg_id: &[u8; 16]) -> Value {
        // It is already saved: not knowing who is online is no reason to say that it failed.
        let online = self
            .engine
            .list_peers()
            .await
            .map_or(0, |peers| peers.iter().filter(|p| p.online).count());
        json!({
            "msg_id": msg_id_to_uuid_string(msg_id),
            "equipos_en_linea": online,
            "nota": if online == 0 {
                "Guardado en el PC. Llegará a los demás equipos cuando vuelvan a la misma red."
            } else {
                "Guardado en el PC y enviado a los equipos en línea."
            },
        })
    }

    async fn send_file(self: &Arc<Self>, label: &str, args: &Value, entry: &mut AuditEntry) -> Done {
        let text = |name: &str| args.get(name).and_then(Value::as_str);
        let name = text("nombre").unwrap_or_default().to_owned();
        let caption = caption(label, text("comentario"))?;
        let shared = Arc::clone(self);
        let (locator, is_new) = match text("modo") {
            Some("carpeta_pc") => {
                let found = blocking(move || find_in_inbox(&shared.data_dir, &shared.sink, &name));
                (found.await?, false)
            }
            Some("contenido_nube") => {
                let bytes = match (text("contenido_texto"), text("contenido_base64")) {
                    (Some(content), None) => content.as_bytes().to_vec(),
                    (None, Some(content)) => BASE64_STANDARD
                        .decode(content)
                        .map_err(|_| "El contenido en base64 no es válido.".to_owned())?,
                    _ => return Err("Falta el contenido, o viene de las dos formas a la vez.".into()),
                };
                if name.trim().is_empty() || bytes.is_empty() {
                    return Err("Falta el nombre o el contenido del archivo.".into());
                }
                if bytes.len() > MAX_NEW_FILE {
                    return Err("El archivo supera 1,5 MB.".into());
                }
                (blocking(move || shared.save_new_file(&name, &bytes)).await?, true)
            }
            _ => return Err("El modo debe ser carpeta_pc o contenido_nube.".into()),
        };
        self.send_saved(locator, is_new, caption, None, entry).await
    }

    /// Keep a file written by an assistant in the received files folder, marked as coming from the
    /// internet: Windows is careful when opening it.
    fn save_new_file(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        // With this extension the engine removes it if the app is cut off halfway.
        let staging = self
            .staging_dir
            .join(format!("remoto_{}.part", uuid::Uuid::now_v7().simple()));
        let saved = (|| -> Result<String, SyncError> {
            fs::create_dir_all(&self.staging_dir)?;
            check_free_space(&self.sink.inbox_dir(), bytes.len() as u64)?;
            fs::write(&staging, bytes)?;
            let (hash, _) = hash_file(&staging)?;
            let safe_name = sanitize_filename(name, &hash);
            Ok(self.sink.publish_verified_blob(&staging, &safe_name, "", &hash)?)
        })();
        // Already gone if it was moved.
        let _ = fs::remove_file(&staging);
        saved.map(PathBuf::from).map_err(|e| plain_error(&e))
    }

    async fn screenshot(self: &Arc<Self>, label: &str, args: &Value, entry: &mut AuditEntry) -> Done {
        let screen = match args.get("monitor").and_then(Value::as_str) {
            None | Some("principal") => Screen::Main,
            Some("todos") => Screen::All,
            Some(_) => return Err("El monitor debe ser principal o todos.".into()),
        };
        let caption = caption(label, args.get("comentario").and_then(Value::as_str))?;
        let asked = args.get("incluir_vista_previa").and_then(Value::as_bool) == Some(true);
        let with_preview = asked && self.preview.load(Ordering::Relaxed);
        if !has_room(&self.screenshots, MAX_SCREENSHOTS_PER_MINUTE) {
            return Err("Demasiados pantallazos seguidos. Espera un minuto.".into());
        }
        let shared = Arc::clone(self);
        let (locator, size, preview) = blocking(move || {
            let image = screenshot::capture(screen)?;
            let locator = shared.save_screenshot(&image)?;
            // The capture is worth sending even without it.
            let preview = with_preview.then(|| screenshot::preview(&image)).and_then(|made| {
                made.inspect_err(|e| warn!("no preview of the screenshot: {e}")).ok()
            });
            Ok((locator, image.dimensions(), preview))
        })
        .await?;
        let mut answer = self
            .send_saved(locator, true, caption, Some("image/png"), entry)
            .await?;
        answer["ancho"] = json!(size.0);
        answer["alto"] = json!(size.1);
        if let Some(preview) = preview {
            entry.preview = true;
            answer["vista_previa"] = json!({
                "mime_type": "image/jpeg",
                "base64": BASE64_STANDARD.encode(preview),
            });
        } else if asked {
            answer["aviso"] = json!(if with_preview {
                "No se pudo preparar la vista previa."
            } else {
                "La persona desactivó la vista previa para los asistentes."
            });
        }
        Ok(answer)
    }

    fn save_screenshot(&self, image: &image::RgbaImage) -> Result<PathBuf, String> {
        let failed = |e: &dyn std::fmt::Display| {
            warn!("could not save a screenshot: {e}");
            "El PC no pudo guardar el pantallazo.".to_owned()
        };
        let (width, height) = image.dimensions();
        let png = encode_rgba_to_staging_png(&self.staging_dir, width as usize, height as usize, image)
            .map_err(|e| failed(&e))?;
        let saved = (|| -> Result<String, SyncError> {
            let (hash, _) = hash_file(&png.temp_path)?;
            let safe_name = sanitize_filename(&png.original_name, &hash);
            Ok(self.sink.publish_own_file(&png.temp_path, &safe_name, &hash)?)
        })();
        cleanup_clipboard_temp(&png.temp_path);
        saved.map(PathBuf::from).map_err(|e| failed(&e))
    }

    /// `is_new` files were made for this message, and go away if it cannot be sent.
    async fn send_saved(
        &self,
        path: PathBuf,
        is_new: bool,
        caption: String,
        mime_type: Option<&str>,
        entry: &mut AuditEntry,
    ) -> Done {
        let part = |text: Option<&str>| text.map(str::to_owned).ok_or("El nombre no es válido.");
        let name = part(path.file_name().and_then(|n| n.to_str()))?;
        let locator = part(path.to_str())?;
        entry.file = Some(name.clone());
        let sent = self
            .engine
            .send_attachment(locator, name.clone(), mime_type.map(str::to_owned), Some(caption))
            .await;
        let (record, _) = sent.map_err(|e| {
            if is_new {
                let _ = fs::remove_file(&path);
            }
            plain_error(&e)
        })?;
        let mut answer = self.sent(&record.msg_id).await;
        if let MessageBody::Attachment(a) = &record.body {
            entry.bytes = a.size_bytes;
            answer["nombre"] = json!(name);
            answer["bytes"] = json!(a.size_bytes);
        }
        Ok(answer)
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|e| {
        warn!("remote call failed: {e}");
        Err("El PC no pudo hacerlo por un error interno.".into())
    })
}

/// Whether one more fits in this minute, counting it if so.
fn has_room(times: &Mutex<VecDeque<Instant>>, most: usize) -> bool {
    let mut times = lock(times);
    while times.front().is_some_and(|at| at.elapsed() > Duration::from_secs(60)) {
        times.pop_front();
    }
    let room = times.len() < most;
    if room {
        times.push_back(Instant::now());
    }
    room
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

#[cfg(test)]
mod tests {
    use super::*;
    use core_relay::RelayStatus;
    use core_storage::MAX_CAPTION_BYTES;
    use core_sync::EngineConfig;
    use futures_util::{SinkExt, StreamExt};
    use tempfile::TempDir;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::WebSocketStream;

    const KEY: &str = "clave-de-prueba-0123456789abcdef";

    struct Setup {
        dir: TempDir,
        engine: LocalChatEngine,
        sink: Arc<DesktopBlobSink>,
        relay: RelayController,
        server: TcpListener,
    }

    type Peer = WebSocketStream<TcpStream>;

    fn engine_in(dir: &TempDir) -> (LocalChatEngine, Arc<DesktopBlobSink>) {
        let sink = DesktopBlobSink::with_inbox_dir(dir.path().join("recibidos"), false);
        let sink = Arc::new(sink.unwrap());
        let engine = LocalChatEngine::new(
            EngineConfig::new(dir.path().to_path_buf(), dir.path().join("staging"), "PC de prueba"),
            Arc::clone(&sink) as Arc<dyn BlobSink>,
        )
        .unwrap();
        (engine, sink)
    }

    fn controller(dir: &TempDir, engine: &LocalChatEngine, sink: &Arc<DesktopBlobSink>) -> RelayController {
        RelayController::new(
            &tokio::runtime::Handle::current(),
            engine.clone(),
            Arc::clone(sink),
            dir.path().into(),
            dir.path().join("staging"),
            || {},
        )
    }

    impl Setup {
        async fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let (engine, sink) = engine_in(&dir);
            let relay = controller(&dir, &engine, &sink);
            let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
            Self { dir, engine, sink, relay, server }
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
                assert_eq!(request.headers()["x-relay-protocol"], "2");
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
            self.relay.set(true, true);
            self.wait_for(|s| *s == RelayStatus::NotLinked).await;
            self.relay.client().link_with_key(&self.address(), KEY).unwrap();
            let (mut peer, said) = self.accept().await;
            assert_eq!(said, format!("Owner {KEY}"));
            tell(&mut peer, json!({ "type": "paired", "token": "ab".repeat(32) })).await;
            self.welcome(&mut peer).await;
            peer
        }

        /// Accept it, and return what it says of itself.
        async fn welcome(&self, peer: &mut Peer) -> Value {
            tell(peer, json!({ "type": "welcome", "relay_id": "09".repeat(16), "device_id": "pc" })).await;
            tell(peer, assistants()).await;
            let hello = hear(peer).await;
            assert_eq!(hello["type"], "hello");
            // The list arrives after the welcome, which is what turns the status on.
            self.wait_for(|s| *s == RelayStatus::On && !self.relay.view().link.assistants.is_empty()).await;
            hello
        }

        async fn wait_for(&self, ready: impl Fn(&RelayStatus) -> bool) -> RelayStatus {
            for _ in 0..1_000 {
                let status = self.relay.view().link.status;
                if ready(&status) {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("it stayed in {:?}", self.relay.view().link.status);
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
        assert_eq!(s.relay.view().link.assistants[0].label, "Claude");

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
        assert_eq!(recent[6].msg_id.as_deref(), sent["data"]["msg_id"].as_str());

        s.relay.client().revoke("1".into());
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
        let hello = s.welcome(&mut peer).await;
        assert_eq!((&hello["have"], &hello["except"]), (&json!(0), &json!([])));

        // Off and on again, also in a new run of the app.
        s.relay.set(false, true);
        s.wait_for(|status| *status == RelayStatus::Off).await;
        while let Some(Ok(message)) = peer.next().await {
            assert!(matches!(message, Message::Close(_)) || message == Message::text("ping"));
        }
        let again = controller(&s.dir, &s.engine, &s.sink);
        assert_eq!(again.view().link.address, Some(s.address()));
        again.set(true, true);
        let (_peer, said) = s.accept().await;
        assert!(said.starts_with("Bearer "));
        tokio::time::timeout(Duration::from_secs(2), again.close()).await.unwrap();
    }

    /// The item of `testdata/relay_seal.json`, which was sealed by another program.
    #[tokio::test(flavor = "multi_thread")]
    async fn saves_what_waited_in_the_relay_and_says_so() {
        let v: Value = serde_json::from_str(include_str!("../../../testdata/relay_seal.json")).unwrap();
        let s = Setup::new().await;
        let link = json!({ "address": s.address(), "token": "ab".repeat(32), "secret": v["device"]["private_key"] });
        fs::write(s.dir.path().join(CREDENTIALS_FILE), link.to_string()).unwrap();
        let relay = controller(&s.dir, &s.engine, &s.sink);
        relay.set(true, true);
        let (mut peer, _) = s.accept().await;
        tell(&mut peer, json!({ "type": "welcome", "relay_id": v["relay_id"], "device_id": "pc" })).await;
        assert_eq!(hear(&mut peer).await["public_key"], v["device"]["public_key"]);

        let mut head = v["item"].clone();
        let data = head.as_object_mut().unwrap().remove("data").unwrap();
        head["type"] = json!("item");
        let head = head.to_string();
        let mut frame = (head.len() as u32).to_be_bytes().to_vec();
        frame.extend(head.as_bytes());
        frame.extend(BASE64_STANDARD.decode(data.as_str().unwrap()).unwrap());
        // Without its record it stays in the relay.
        let log = s.dir.path().join(crate::relay_audit::AUDIT_FILE);
        fs::create_dir(&log).unwrap();
        peer.send(Message::binary(frame.clone())).await.unwrap();
        while relay.view().link.problem.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(s.engine.storage().list_messages(None, 10).unwrap().is_empty());
        fs::remove_dir(&log).unwrap();

        // Twice, as when the confirmation is lost.
        for _ in 0..2 {
            peer.send(Message::binary(frame.clone())).await.unwrap();
            assert_eq!(hear(&mut peer).await, json!({ "type": "ack", "seq": 1 }));
        }
        let saved = s.engine.storage().list_messages(None, 10).unwrap();
        assert_eq!(saved.len(), 1);
        let MessageBody::Attachment(file) = &saved[0].body else { panic!("not a file") };
        assert_eq!(file.original_name, "año 2026.txt");
        assert_eq!(file.caption.as_deref(), Some("[Claude] ¿Lo ves? 👋"));
        assert_eq!(fs::read(s.sink.inbox_dir().join("año 2026.txt")).unwrap(), b"hola\n");
        assert_eq!(fs::read_dir(s.sink.inbox_dir()).unwrap().count(), 1);
        assert_eq!(relay.view().recent[0].file.as_deref(), Some("año 2026.txt"));
        assert_eq!(relay.view().link.problem, None);

        // It says what it has when it comes back, and leaves room for what cannot be opened.
        drop(peer);
        let (mut peer, _) = s.accept().await;
        tell(&mut peer, json!({ "type": "welcome", "relay_id": v["relay_id"], "device_id": "pc" })).await;
        assert_eq!(hear(&mut peer).await["have"], 1);
        let head = head.replace(r#""seq":1"#, r#""seq":2"#).replace("019b75d2a5007abc", "019b75d2a5007abd");
        let mut frame = (head.len() as u32).to_be_bytes().to_vec();
        frame.extend(head.as_bytes());
        frame.extend([0; 64]);
        peer.send(Message::binary(frame)).await.unwrap();
        assert_eq!(hear(&mut peer).await, json!({ "type": "ack", "seq": 2 }));
        assert_eq!(s.engine.storage().list_messages(None, 10).unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stops_when_only_the_person_can_fix_it() {
        let s = Setup::new().await;
        let mut peer = s.link().await;
        let replaced = CloseFrame { code: 4001.into(), reason: "".into() };
        peer.close(Some(replaced)).await.unwrap();
        let status = s.wait_for(|status| matches!(status, RelayStatus::Stopped(_))).await;
        assert!(matches!(status, RelayStatus::Stopped(r) if r.contains("otro PC")));

        s.relay.client().link_with_key(&s.address(), KEY).unwrap();
        s.refuse(403).await;
        s.wait_for(|status| matches!(status, RelayStatus::Stopped(r) if r.contains("clave"))).await;

        s.relay.set(false, true);
        s.wait_for(|status| *status == RelayStatus::Off).await;
        s.relay.set(true, true);
        s.refuse(500).await;
        s.wait_for(|status| matches!(status, RelayStatus::Retrying(_))).await;
        s.refuse(401).await;
        s.wait_for(|status| matches!(status, RelayStatus::Stopped(_))).await;
        let more = tokio::time::timeout(Duration::from_secs(2), s.server.accept()).await;
        assert!(more.is_err(), "it does not insist");

        s.relay.client().unlink();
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

    #[tokio::test(flavor = "multi_thread")]
    async fn sends_files_of_the_folder_and_written_by_the_assistant() {
        let s = Setup::new().await;
        let mut peer = s.link().await;
        let inbox = s.sink.inbox_dir();
        fs::write(inbox.join("informe.pdf"), "contenido").unwrap();
        let sent = ask(
            &mut peer,
            "enviar_archivo",
            json!({ "modo": "carpeta_pc", "nombre": "informe.pdf", "comentario": "- revisa" }),
        )
        .await;
        assert_eq!((&sent["ok"], &sent["data"]["bytes"]), (&json!(true), &json!(9)), "{sent}");
        assert_eq!(fs::read_dir(&inbox).unwrap().count(), 1, "the original is sent, not a copy");

        for (name, content) in [
            ("notas/../día.md", json!({ "contenido_texto": "# ñ" })),
            ("foto.bin", json!({ "contenido_base64": "AAEC/w==" })),
        ] {
            let mut args = content;
            args["modo"] = json!("contenido_nube");
            args["nombre"] = json!(name);
            let sent = ask(&mut peer, "enviar_archivo", args).await;
            assert_eq!(sent["ok"], true, "{sent}");
            let path = inbox.join(sent["data"]["nombre"].as_str().unwrap());
            assert!(path.is_file());
            if cfg!(windows) {
                let mark = fs::read_to_string(format!("{}:Zone.Identifier", path.display())).unwrap();
                assert!(mark.contains("ZoneId=3"), "it came from the internet");
            }
        }
        assert_eq!(fs::read_to_string(inbox.join("día.md")).unwrap(), "# ñ");
        assert_eq!(fs::read(inbox.join("foto.bin")).unwrap(), [0, 1, 2, 255]);

        let big = "a".repeat(MAX_NEW_FILE + 1);
        for args in [
            json!({}),
            json!({ "modo": "carpeta_pc", "nombre": "../relay_token" }),
            json!({ "modo": "url", "nombre": "a" }),
            json!({ "modo": "contenido_nube", "nombre": "a.txt" }),
            json!({ "modo": "contenido_nube", "nombre": "a.txt", "contenido_texto": "x", "contenido_base64": "eA==" }),
            json!({ "modo": "contenido_nube", "nombre": "a.txt", "contenido_base64": "%%" }),
            json!({ "modo": "contenido_nube", "nombre": " ", "contenido_texto": "x" }),
            json!({ "modo": "contenido_nube", "nombre": "a.txt", "contenido_texto": big }),
            json!({ "modo": "carpeta_pc", "nombre": "informe.pdf", "comentario": "a".repeat(MAX_CAPTION_BYTES) }),
        ] {
            assert_eq!(ask(&mut peer, "enviar_archivo", args).await["ok"], false);
        }
        assert_eq!(fs::read_dir(&inbox).unwrap().count(), 3);
        let captions: Vec<_> = s
            .engine
            .storage()
            .list_messages(None, 200)
            .unwrap()
            .into_iter()
            .filter_map(|m| match m.body {
                MessageBody::Attachment(a) => a.caption,
                MessageBody::Text { .. } => None,
            })
            .collect();
        assert_eq!(captions, ["[Claude]\n- revisa", "[Claude]", "[Claude]"]);
        let recent = s.relay.view().recent;
        assert_eq!(recent.iter().filter_map(|e| e.file.as_deref()).count(), 3);
    }

    #[test]
    fn a_screenshot_is_saved_whole() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _inside = runtime.enter();
        let dir = TempDir::new().unwrap();
        let (engine, sink) = engine_in(&dir);
        let relay = controller(&dir, &engine, &sink);
        let image = image::RgbaImage::from_pixel(40, 30, image::Rgba([1, 2, 3, 255]));
        let path = relay.shared.save_screenshot(&image).unwrap();
        assert!(path.starts_with(sink.inbox_dir()));
        assert_eq!(image::open(&path).unwrap().to_rgba8(), image);
    }

    /// Needs a desktop that is not locked, like the one in `screenshot`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn sends_the_real_screen_and_shows_it_only_if_allowed() {
        let s = Setup::new().await;
        let mut peer = s.link().await;
        let args = json!({ "incluir_vista_previa": true });
        let seen = ask(&mut peer, "sacar_pantallazo", args.clone()).await;
        assert_eq!(seen["ok"], true, "{}", seen["error"]);
        let image = BASE64_STANDARD.decode(seen["data"]["vista_previa"]["base64"].as_str().unwrap());
        assert!(image::load_from_memory(&image.unwrap()).is_ok());
        s.relay.set(true, false);
        let unseen = ask(&mut peer, "sacar_pantallazo", args).await;
        assert!(unseen["data"]["vista_previa"].is_null() && unseen["data"]["aviso"].is_string());
        let plain = ask(&mut peer, "sacar_pantallazo", json!({ "monitor": "todos" })).await;
        assert!(plain["ok"] == true && plain["data"]["aviso"].is_null());
        let seen: Vec<_> = s.relay.view().recent.iter().map(|e| e.preview).collect();
        assert_eq!(seen, [false, false, true]);
        for _ in 3..MAX_SCREENSHOTS_PER_MINUTE {
            assert_eq!(ask(&mut peer, "sacar_pantallazo", json!({})).await["ok"], true);
        }
        assert_eq!(ask(&mut peer, "sacar_pantallazo", json!({})).await["ok"], false);
    }
}
