//! Windows notifications for what arrives while the window is not in front, with buttons that
//! work without opening it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_storage::{BlobState, MessageBody};
use core_sync::{EngineEvent, LocalChatEngine};
use tracing::warn;

use crate::background;
use crate::markdown;
use crate::sink::{can_open_directly, open_received_file, reveal_received_file};

/// What a button does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    CopyText(String),
    OpenUrl(String),
    OpenFile(PathBuf),
    Reveal(PathBuf),
    ShowWindow,
}

impl Action {
    fn run(&self) {
        let result = match self {
            Self::CopyText(text) => arboard::Clipboard::new()
                .and_then(|mut c| c.set_text(text.clone()))
                .map_err(|e| e.to_string()),
            Self::OpenUrl(url) => crate::links::open_validated_url(url),
            Self::OpenFile(path) => open_received_file(path).map(|_| ()).map_err(|e| e.to_string()),
            Self::Reveal(path) => reveal_received_file(path).map_err(|e| e.to_string()),
            Self::ShowWindow => {
                background::show_window();
                Ok(())
            }
        };
        if let Err(e) = result {
            warn!("notification button failed: {e}");
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
    pub buttons: Vec<(&'static str, Action)>,
}

fn shorten(text: &str) -> String {
    const MAX: usize = 180;
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match clean.char_indices().nth(MAX) {
        Some((end, _)) => format!("{}…", &clean[..end]),
        None => clean,
    }
}

pub fn text_notice(sender: &str, content: &str) -> Notice {
    let link = markdown::parse(content)
        .iter()
        .flat_map(|b| b.spans.iter())
        .find_map(|s| s.link.clone());
    // A message that is just a link is copied as that link.
    let mut buttons = vec![("Copiar", Action::CopyText(content.trim().to_string()))];
    buttons.push((
        "Abrir",
        link.map_or(Action::ShowWindow, Action::OpenUrl),
    ));
    Notice {
        title: sender.into(),
        body: shorten(content),
        buttons,
    }
}

pub fn file_notice(sender: &str, name: &str, path: PathBuf) -> Notice {
    let mut buttons = Vec::new();
    if can_open_directly(&path) {
        buttons.push(("Abrir", Action::OpenFile(path.clone())));
    }
    buttons.push(("Mostrar en carpeta", Action::Reveal(path)));
    Notice {
        title: sender.into(),
        body: format!("Archivo recibido: {}", shorten(name)),
        buttons,
    }
}

/// At most a few notifications in a row: a device that was off for days sends everything at once.
struct Burst {
    since: Instant,
    count: u32,
}

impl Burst {
    const MAX: u32 = 4;
    const WINDOW: Duration = Duration::from_secs(12);

    fn new() -> Self {
        Self {
            since: Instant::now(),
            count: 0,
        }
    }

    /// `None`: say nothing. `Some(false)`: say only that there is more.
    fn next(&mut self, now: Instant) -> Option<bool> {
        if now.duration_since(self.since) > Self::WINDOW {
            self.since = now;
            self.count = 0;
        }
        self.count += 1;
        match self.count {
            n if n < Self::MAX => Some(true),
            n if n == Self::MAX => Some(false),
            _ => None,
        }
    }
}

/// Notifications remembered in case one has to be taken back.
const MAX_SHOWN: usize = 200;

/// Follows the engine for as long as the program lives.
pub async fn watch(engine: LocalChatEngine, enabled: Arc<AtomicBool>) {
    let mut events = engine.subscribe();
    let me = engine.local_info().device_id;
    let mut burst = Burst::new();
    // Files announced but not downloaded yet: who sent them and their name.
    let mut expected: HashMap<[u8; 32], (String, String, [u8; 16])> = HashMap::new();
    let mut shown: VecDeque<[u8; 16]> = VecDeque::new();
    let mut deliver = move |shown: &mut VecDeque<[u8; 16]>, notice: Notice, msg_id: [u8; 16]| {
        let (notice, msg_id) = match burst.next(Instant::now()) {
            Some(true) => (notice, Some(msg_id)),
            Some(false) => (Notice {
                title: "Transferencia Local".into(),
                body: "Hay más mensajes nuevos".into(),
                buttons: vec![("Abrir", Action::ShowWindow)],
            }, None),
            None => return,
        };
        if let Some(id) = msg_id {
            if shown.len() >= MAX_SHOWN {
                shown.pop_front();
            }
            shown.push_back(id);
        }
        if let Err(e) = show(notice, msg_id) {
            warn!("could not show a notification: {e}");
        }
    };
    loop {
        let event = match events.recv().await {
            Ok(event) => event,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                // One of the lost events may have been the deletion of something still readable.
                let (storage, shown) = (engine.storage(), shown.clone());
                tokio::task::spawn_blocking(move || {
                    for id in shown {
                        if !matches!(storage.get_message(&id), Ok(Some(m)) if !m.is_deleted()) {
                            remove(id);
                        }
                    }
                });
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
        };
        let wanted = || enabled.load(Ordering::Relaxed) && !background::is_in_front();
        match event {
            EngineEvent::MessageAdded { record, blob } if record.origin_device != me => {
                let sender = sender_name(&engine, record.origin_device).await;
                match record.body {
                    MessageBody::Text { content } if wanted() => {
                        deliver(&mut shown, text_notice(&sender, &content), record.msg_id);
                    }
                    MessageBody::Text { .. } => {}
                    MessageBody::Attachment(meta) => match blob {
                        Some(b) if b.state == BlobState::Available => {
                            if wanted() {
                                let path = PathBuf::from(b.local_locator);
                                deliver(&mut shown, file_notice(&sender, &meta.original_name, path), record.msg_id);
                            }
                        }
                        _ => {
                            expected.insert(meta.blake3, (sender, meta.original_name, record.msg_id));
                        }
                    },
                }
            }
            EngineEvent::BlobStateChanged {
                blake3,
                state: BlobState::Available,
                local_locator: Some(path),
            } => {
                if let Some((sender, name, msg_id)) = expected.remove(&blake3) {
                    if wanted() {
                        deliver(&mut shown, file_notice(&sender, &name, PathBuf::from(path)), msg_id);
                    }
                }
            }
            // What was deleted must not stay readable in a notification.
            EngineEvent::MessagesRemoved { msg_ids } => {
                let gone: HashSet<[u8; 16]> = msg_ids.into_iter().collect();
                expected.retain(|_, (_, _, id)| !gone.contains(id));
                // One call to Windows for each: not here, where events would pile up.
                tokio::task::spawn_blocking(move || gone.into_iter().for_each(remove));
            }
            _ => {}
        }
    }
}

async fn sender_name(engine: &LocalChatEngine, id: [u8; 16]) -> String {
    if let Ok(peers) = engine.list_peers().await {
        if let Some(peer) = peers.into_iter().find(|p| p.device_id == id) {
            return peer.display_name;
        }
    }
    engine
        .chat_meta()
        .await
        .ok()
        .and_then(|m| m.nicknames.get(&id).cloned())
        .unwrap_or_else(|| "Mensaje nuevo".into())
}

#[cfg(windows)]
pub use win::{are_blocked, remove, show};

#[cfg(windows)]
mod win {
    use std::sync::{Mutex, Once};

    use super::{Action, Notice};
    use windows::core::{IInspectable, Interface, HSTRING};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::Win32::System::Registry::{
        RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
    };
    use windows::UI::Notifications::{
        NotificationSetting, ToastActivatedEventArgs, ToastNotification, ToastNotificationManager,
    };

    const APP_ID: &str = "TransferenciaLocal.Escritorio";
    const SHOW: &str = "ventana";

    /// Windows shows this name above the notifications of a program without an installer.
    fn register_name() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let key = HSTRING::from(format!("Software\\Classes\\AppUserModelId\\{APP_ID}"));
            let value = HSTRING::from("DisplayName");
            let name: Vec<u16> = "Transferencia Local\0".encode_utf16().collect();
            // SAFETY: the three buffers are NUL-terminated and outlive the call, and the size is
            // the one of `name` in bytes.
            let result = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    &key,
                    &value,
                    REG_SZ.0,
                    Some(name.as_ptr().cast()),
                    (name.len() * 2) as u32,
                )
            };
            if result.is_err() {
                tracing::warn!("could not register the notification name: {result:?}");
            }
        });
    }

    /// Windows, or the person in its settings, has notifications turned off.
    pub fn are_blocked() -> bool {
        register_name();
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))
            .and_then(|n| n.Setting())
            .is_ok_and(|s| s != NotificationSetting::Enabled)
    }

    pub fn escape(text: &str) -> String {
        text.chars()
            .filter(|c| !c.is_control())
            .map(|c| match c {
                '&' => "&amp;".into(),
                '<' => "&lt;".into(),
                '>' => "&gt;".into(),
                '"' => "&quot;".into(),
                '\'' => "&apos;".into(),
                other => other.to_string(),
            })
            .collect()
    }

    pub fn to_xml(notice: &Notice) -> String {
        let buttons: String = notice
            .buttons
            .iter()
            .enumerate()
            .map(|(i, (label, _))| {
                format!("<action content=\"{}\" arguments=\"{i}\"/>", escape(label))
            })
            .collect();
        format!(
            "<toast launch=\"{SHOW}\"><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual><actions>{buttons}</actions></toast>",
            escape(&notice.title),
            escape(&notice.body),
        )
    }

    const GROUP: &str = "mensajes";

    fn tag(msg_id: [u8; 16]) -> HSTRING {
        HSTRING::from(hex::encode(msg_id))
    }

    /// Take the notification of a message away, on screen or in the notification center.
    pub fn remove(msg_id: [u8; 16]) {
        // Fails when there is none, which is the usual case.
        let _ = ToastNotificationManager::History().and_then(|history| {
            history.RemoveGroupedTagWithId(&tag(msg_id), &HSTRING::from(GROUP), &HSTRING::from(APP_ID))
        });
    }

    pub fn show(notice: Notice, msg_id: Option<[u8; 16]>) -> Result<(), String> {
        // Dropping a notification also drops its button handler.
        static ALIVE: Mutex<Vec<ToastNotification>> = Mutex::new(Vec::new());

        register_name();
        let build = || -> windows::core::Result<ToastNotification> {
            let xml = XmlDocument::new()?;
            xml.LoadXml(&HSTRING::from(to_xml(&notice)))?;
            let toast = ToastNotification::CreateToastNotification(&xml)?;
            if let Some(msg_id) = msg_id {
                toast.SetTag(&tag(msg_id))?;
                toast.SetGroup(&HSTRING::from(GROUP))?;
            }
            let buttons = notice.buttons.clone();
            toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
                move |_, args| {
                    let pressed = args
                        .as_ref()
                        .and_then(|a| a.cast::<ToastActivatedEventArgs>().ok())
                        .and_then(|a| a.Arguments().ok())
                        .map(|a| a.to_string())
                        .unwrap_or_default();
                    match pressed.parse::<usize>().ok().and_then(|i| buttons.get(i)) {
                        Some((_, action)) => action.run(),
                        None => Action::ShowWindow.run(),
                    }
                    Ok(())
                },
            ))?;
            ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?
                .Show(&toast)?;
            Ok(toast)
        };
        let toast = build().map_err(|e| e.to_string())?;
        if let Ok(mut alive) = ALIVE.lock() {
            if alive.len() >= 20 {
                alive.remove(0);
            }
            alive.push(toast);
        }
        Ok(())
    }
}

#[cfg(not(windows))]
pub fn are_blocked() -> bool {
    false
}

#[cfg(not(windows))]
pub fn show(_notice: Notice, _msg_id: Option<[u8; 16]>) -> Result<(), String> {
    Ok(())
}

#[cfg(not(windows))]
pub fn remove(_msg_id: [u8; 16]) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_opens_and_plain_text_goes_to_the_window() {
        let n = text_notice("Celu", "mira https://ejemplo.cl/a?b=1&c=2 ahora");
        assert_eq!(n.buttons[1].1, Action::OpenUrl("https://ejemplo.cl/a?b=1&c=2".into()));
        let n = text_notice("Celu", " hola\n\nchao ");
        assert_eq!(n.body, "hola chao");
        assert_eq!(n.buttons[0].1, Action::CopyText("hola\n\nchao".into()));
        assert_eq!(n.buttons[1].1, Action::ShowWindow);
    }

    #[test]
    fn programs_are_never_opened_from_a_notification() {
        let n = file_notice("Celu", "juego.exe", PathBuf::from("C:/x/juego.exe"));
        assert_eq!(n.buttons.len(), 1);
        assert_eq!(n.buttons[0].0, "Mostrar en carpeta");
        assert_eq!(file_notice("Celu", "a.pdf", PathBuf::from("C:/x/a.pdf")).buttons.len(), 2);
    }

    #[test]
    fn long_history_does_not_flood() {
        let mut b = Burst::new();
        let now = Instant::now();
        let got: Vec<_> = (0..6).map(|_| b.next(now)).collect();
        assert_eq!(got, [Some(true), Some(true), Some(true), Some(false), None, None]);
        assert_eq!(b.next(now + Duration::from_secs(13)), Some(true));
    }

    #[cfg(windows)]
    #[test]
    fn message_text_cannot_break_the_notification() {
        let n = Notice {
            title: "<b>&".into(),
            body: "\"/><action content='x'\u{0}".into(),
            buttons: vec![],
        };
        let xml = win::to_xml(&n);
        assert!(xml.contains("&lt;b&gt;&amp;"));
        assert!(!xml.contains("<action content='x'"));
        assert!(!xml.contains('\u{0}'));
    }
}
