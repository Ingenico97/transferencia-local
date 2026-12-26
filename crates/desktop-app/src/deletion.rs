//! Deleting on this PC, on every device or on some of them, and following how it goes.
//! `android/.../Deletion.kt` follows the same rules.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use core_storage::{
    ChatMeta, DeletionOutcome, DeletionScope, DeletionStatus, DeviceId, MessageBody, MessageRecord,
};
use core_sync::{BatchDeletion, PeerInfo};
use egui::{Context, RichText, Ui};

use crate::dialogs::{buttons, keys, window, Answer};
use crate::local_time::local_time;
use crate::sink::INBOX_FOLDER_NAME;
use crate::theme::Colors;

type MsgId = [u8; 16];

/// First `localchat` version that understands deletion orders.
const FIRST_VERSION: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Where {
    Here,
    Everywhere,
    Chosen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub id: DeviceId,
    pub name: String,
    pub online: bool,
    /// Last `localchat` version it used, if known.
    pub version: Option<u8>,
    /// As far as this PC knows, it has not received the message, or its file.
    pub lacks_it: bool,
}

impl Target {
    /// What will happen on it, and whether it needs the attention of the person.
    pub fn situation(&self) -> (&'static str, bool) {
        match (self.version, self.online) {
            (Some(v), _) if v < FIRST_VERSION => {
                ("versión anterior: se borrará cuando la actualices", true)
            }
            (_, true) => ("conectado", false),
            (Some(_), false) => ("desconectado: se borrará cuando vuelva", false),
            (None, false) => ("desconectado: se borrará cuando vuelva con la versión 0.5.0", false),
        }
    }
}

/// One of the messages to delete.
#[derive(Debug, Clone)]
struct Piece {
    msg_id: MsgId,
    mine: bool,
    is_file: bool,
    /// This PC holds the whole message, file included.
    complete_here: bool,
    /// File on this PC that can go to the Recycle Bin.
    file: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DeleteAsk {
    pieces: Vec<Piece>,
    me: DeviceId,
    /// Asked for several messages: only what surely was received and not edited is deleted. It
    /// stays even if another device deletes some of them meanwhile.
    strict: bool,
    targets: Vec<Target>,
    place: Where,
    chosen: BTreeSet<DeviceId>,
    also_file: bool,
}

/// What the person decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub scope: DeletionScope,
    pub delete_files: bool,
    pub chosen_file: Option<String>,
}

/// File of a message that this PC may offer to throw away: the copy the app received, or, if it is
/// from before that was recorded, what is in the folder that only this app uses.
pub fn file_here(
    record: &MessageRecord,
    meta: &ChatMeta,
    locator: Option<&str>,
    inbox: &Path,
) -> Option<String> {
    let MessageBody::Attachment(file) = &record.body else {
        return None;
    };
    if let Some(received) = meta.received.get(&file.blake3) {
        return Some(received.clone());
    }
    let own_folder = inbox.file_name().is_some_and(|n| n == INBOX_FOLDER_NAME);
    locator
        .filter(|l| own_folder && Path::new(l).parent() == Some(inbox))
        .map(str::to_owned)
}

/// Devices that, as far as this one knows, have not received the message or its file.
fn lacking(record: &MessageRecord, me: DeviceId, meta: &ChatMeta, peers: &[PeerInfo]) -> BTreeSet<DeviceId> {
    if record.created_at_ms < meta.tracking_since_ms {
        return BTreeSet::new();
    }
    let mine = record.origin_device == me;
    peers
        .iter()
        .map(|p| p.device_id)
        .filter(|id| *id != record.origin_device)
        .filter(|id| {
            let message = !mine || meta.acks.get(id).is_some_and(|seq| *seq >= record.origin_seq);
            let file = match &record.body {
                MessageBody::Attachment(f) => meta.receipts.get(&f.blake3).is_some_and(|r| r.contains(id)),
                MessageBody::Text { .. } => true,
            };
            !(message && file)
        })
        .collect()
}

impl DeleteAsk {
    /// Each message comes with where its file is, if this PC has it.
    pub fn new(
        records: &[(&MessageRecord, Option<&str>)],
        me: DeviceId,
        meta: &ChatMeta,
        peers: &[PeerInfo],
        inbox: &Path,
    ) -> Self {
        let strict = records.len() > 1;
        let mut missing_in = BTreeSet::new();
        let mut pieces = Vec::new();
        for (record, locator) in records {
            missing_in.extend(lacking(record, me, meta, peers));
            let is_file = matches!(record.body, MessageBody::Attachment(_));
            pieces.push(Piece {
                msg_id: record.msg_id,
                mine: record.origin_device == me,
                is_file,
                complete_here: !is_file || locator.is_some(),
                file: match &record.body {
                    MessageBody::Attachment(file) if strict => meta.received.get(&file.blake3).cloned(),
                    _ => file_here(record, meta, *locator, inbox),
                },
            });
        }
        Self {
            pieces,
            me,
            strict,
            targets: peers
                .iter()
                .map(|p| Target {
                    id: p.device_id,
                    name: p.display_name.clone(),
                    online: p.online,
                    version: meta.protocols.get(&p.device_id).copied(),
                    lacks_it: missing_in.contains(&p.device_id),
                })
                .collect(),
            place: Where::Here,
            chosen: BTreeSet::new(),
            also_file: false,
        }
    }

    pub fn ids(&self) -> Vec<MsgId> {
        self.pieces.iter().map(|p| p.msg_id).collect()
    }

    pub fn is_batch(&self) -> bool {
        self.strict
    }

    /// Another device deleted some of them. `false` when none is left to ask about.
    pub fn forget(&mut self, gone: &[MsgId]) -> bool {
        self.pieces.retain(|p| !gone.contains(&p.msg_id));
        !self.pieces.is_empty()
    }

    pub fn title(&self) -> String {
        if !self.strict {
            return "¿Borrar este mensaje?".into();
        }
        let messages = match self.pieces.len() {
            1 => "1 mensaje".to_owned(),
            n => format!("{n} mensajes"),
        };
        match self.pieces.iter().filter(|p| p.is_file).count() {
            0 => format!("¿Borrar {messages}?"),
            n => format!("¿Borrar {messages} ({n} con archivo)?"),
        }
    }

    fn includes(&self, id: &DeviceId) -> bool {
        match self.place {
            Where::Here => *id == self.me,
            Where::Everywhere => true,
            Where::Chosen => self.chosen.contains(id),
        }
    }

    /// Whether there may be a file to delete with the current choice.
    fn offers_file(&self) -> bool {
        match self.place {
            Where::Here => self.has_file_here(),
            _ => {
                self.pieces.iter().any(|p| p.is_file)
                    && (self.targets.iter().any(|t| self.includes(&t.id))
                        || (self.includes(&self.me) && self.has_file_here()))
            }
        }
    }

    fn has_file_here(&self) -> bool {
        self.pieces.iter().any(|p| p.file.is_some())
    }

    /// Someone keeps the message but could be left without it.
    fn warning(&self) -> Option<String> {
        if self.place == Where::Chosen && self.chosen.is_empty() {
            return None;
        }
        if !self.includes(&self.me) {
            return match self.pieces.iter().filter(|p| !p.complete_here).count() {
                0 => None,
                1 if !self.strict => {
                    Some("Este PC todavía no tiene el archivo. Si lo borras ahora, puede que ya no lo reciba.".into())
                }
                1 => Some("A este PC todavía le falta 1 de los archivos. Si lo borras ahora, puede que ya no lo reciba.".into()),
                n => Some(format!("A este PC todavía le faltan {n} de los archivos. Si los borras ahora, puede que ya no los reciba.")),
            };
        }
        let names: Vec<&str> = self
            .targets
            .iter()
            .filter(|t| t.lacks_it && !self.includes(&t.id))
            .map(|t| t.name.as_str())
            .collect();
        match names.len() {
            0 => None,
            _ if self.strict => {
                let verb = if names.len() == 1 { "reciba" } else { "reciban" };
                Some(format!(
                    "Algunos aún no llegan a {}. Si los borras ahora, puede que ya no los {verb}.",
                    join(&names)
                ))
            }
            1 => Some(format!("Aún no llega a {}. Si lo borras ahora, puede que ya no lo reciba.", names[0])),
            _ => Some(format!("Aún no llega a {}. Si lo borras ahora, puede que ya no lo reciban.", join(&names))),
        }
    }

    pub fn decision(&self) -> Option<Decision> {
        let scope = match self.place {
            Where::Here => DeletionScope::Devices(vec![self.me]),
            Where::Everywhere => DeletionScope::Everywhere,
            Where::Chosen if self.chosen.is_empty() => return None,
            Where::Chosen => DeletionScope::Devices(self.chosen.iter().copied().collect()),
        };
        let delete_files = self.also_file && self.offers_file();
        // With other devices only received files are deleted, so what was sent from here stays.
        let only = self.pieces.first().filter(|_| !self.strict);
        let here = self.includes(&self.me) && only.is_some_and(|p| self.place == Where::Here || !p.mine);
        Some(Decision {
            scope,
            delete_files,
            chosen_file: only.and_then(|p| p.file.clone()).filter(|_| delete_files && here),
        })
    }
}

fn join(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).into(),
        [first @ .., last] => format!("{} y {last}", first.join(", ")),
    }
}

/// What to say when the deletion was done here. The flag asks for a notice that stays.
pub fn notice(decision: &Decision, here: Option<DeletionOutcome>) -> (String, bool) {
    let others = decision.scope == DeletionScope::Everywhere
        || matches!(&decision.scope, DeletionScope::Devices(ids) if ids.len() > 1 || here.is_none());
    match here {
        Some(outcome) if outcome.is_notable() => (format!("En este PC: {}.", outcome.label()), true),
        Some(_) if others => ("Borrado aquí. Los demás lo irán confirmando.".into(), false),
        Some(DeletionOutcome::FileDeleted) => ("Borrado; el archivo está en la Papelera".into(), false),
        Some(_) => ("Borrado de este PC".into(), false),
        None => ("Orden de borrado enviada".into(), false),
    }
}

/// Like [`notice`], once for all the messages deleted together.
pub fn batch_notice(decision: &Decision, me: DeviceId, done: &BatchDeletion) -> (String, bool) {
    let what = match done.count {
        0 => return ("Esos mensajes ya estaban borrados".into(), false),
        1 => "1 mensaje".to_owned(),
        n => format!("{n} mensajes"),
    };
    if done.here.is_empty() {
        return (format!("Orden de borrado enviada para {what}"), false);
    }
    let mut kept: BTreeMap<u8, usize> = BTreeMap::new();
    for outcome in done.here.iter().filter(|o| o.is_notable()) {
        *kept.entry(outcome.code()).or_default() += 1;
    }
    let verb = if done.count == 1 { "Se borró" } else { "Se borraron" };
    if !kept.is_empty() {
        let reasons: Vec<String> = kept
            .iter()
            .map(|(code, n)| {
                let label = DeletionOutcome::from_code(*code).label();
                let why = label.trim_start_matches("borrado; ").trim_start_matches("borrado, pero ");
                format!("en {n}, {why}")
            })
            .collect();
        return (format!("{verb} {what}. En este PC: {}.", reasons.join("; ")), true);
    }
    if decision.scope == DeletionScope::Devices(vec![me]) {
        (format!("{verb} {what} de este PC"), false)
    } else {
        (format!("{verb} {what} aquí. Los demás lo irán confirmando."), false)
    }
}

/// Text under each message that stays here but was ordered deleted on other devices.
pub fn captions(meta: &ChatMeta, me: DeviceId, names: &HashMap<DeviceId, String>) -> HashMap<MsgId, String> {
    let mut found: HashMap<MsgId, HashMap<DeviceId, Option<DeletionOutcome>>> = HashMap::new();
    for status in meta.deletions.iter().filter(|s| !s.order.scope.includes(&me)) {
        let devices = found.entry(status.order.msg_id).or_default();
        for (id, outcome) in &status.devices {
            // With two orders for the same message, the one that is answered tells more.
            let slot = devices.entry(*id).or_insert(*outcome);
            *slot = slot.or(*outcome);
        }
    }
    found
        .into_iter()
        .filter(|(_, devices)| !devices.is_empty())
        .map(|(msg_id, devices)| {
            let list = |pending: bool, kept: bool| {
                let mut list: Vec<&str> = devices
                    .iter()
                    .filter(|(_, o)| o.is_none() == pending && o.is_some_and(|o| o.is_notable()) == kept)
                    .map(|(id, _)| name_of(names, id))
                    .collect();
                list.sort_unstable();
                join(&list)
            };
            let parts = [
                (list(true, false), "Borrando en ", "…"),
                (list(false, false), "Borrado en ", ""),
                (list(false, true), "Borrado en ", ", que conserva el archivo"),
            ];
            let text: Vec<String> = parts
                .into_iter()
                .filter(|(who, ..)| !who.is_empty())
                .map(|(who, before, after)| format!("{before}{who}{after}"))
                .collect();
            (msg_id, text.join(" · "))
        })
        .collect()
}

fn name_of<'a>(names: &'a HashMap<DeviceId, String>, id: &DeviceId) -> &'a str {
    names.get(id).map_or("Equipo sin nombre", String::as_str)
}

/// Deletions waiting for an answer whose message is no longer here to say so.
pub fn waiting(meta: &ChatMeta, me: DeviceId) -> Option<String> {
    let count = meta
        .deletions
        .iter()
        .filter(|s| s.is_pending() && s.order.scope.includes(&me))
        .count();
    match count {
        0 => None,
        1 => Some("1 borrado pendiente en otro equipo".into()),
        n => Some(format!("{n} borrados pendientes en otros equipos")),
    }
}

pub fn summary(meta: &ChatMeta) -> String {
    let pending = meta.deletions.iter().filter(|s| s.is_pending()).count();
    let kept = meta.deletions.iter().filter(|s| !s.is_pending() && s.needs_attention()).count();
    let pending = match pending {
        0 => None,
        1 => Some("1 pendiente".to_owned()),
        n => Some(format!("{n} pendientes")),
    };
    let kept = match kept {
        0 => None,
        1 => Some("1 archivo conservado".to_owned()),
        n => Some(format!("{n} archivos conservados")),
    };
    let parts: Vec<String> = [pending, kept].into_iter().flatten().collect();
    if parts.is_empty() {
        "Ninguno".into()
    } else {
        parts.join(" · ")
    }
}

pub fn confirm(ctx: &Context, ask: &mut DeleteAsk) -> Answer<Decision> {
    let keys = keys(ctx);
    let mut answer = Answer::Wait;
    window(ctx, &ask.title(), |ui| {
        let c = Colors::get(ui.ctx());
        if ask.targets.is_empty() {
            ui.label("Se borra de este PC.");
        } else {
            ui.radio_value(&mut ask.place, Where::Here, "Solo en este PC");
            ui.radio_value(&mut ask.place, Where::Everywhere, "En todos mis equipos");
            ui.radio_value(&mut ask.place, Where::Chosen, "Elegir equipos");
            ui.add_space(4.0);
            devices(ui, ask);
        }
        if let Some(text) = ask.warning() {
            ui.label(RichText::new(text).color(c.warn));
        }
        if ask.offers_file() {
            ui.add_space(6.0);
            if ask.strict {
                let label = if ask.place == Where::Here {
                    "Enviar también los archivos recibidos a la Papelera"
                } else {
                    "Borrar también los archivos recibidos"
                };
                ui.checkbox(&mut ask.also_file, label);
                if ask.place != Where::Here {
                    note(ui, "En un PC van a la Papelera; en un celular se borran para siempre.");
                }
                note(ui, "Se conservan los originales, los editados y los recibidos antes de la versión 0.5.0.");
            } else if ask.place == Where::Here {
                ui.checkbox(&mut ask.also_file, "Enviar también el archivo a la Papelera");
                let name = ask.pieces[0].file.as_deref().and_then(|f| Path::new(f).file_name());
                let name = name.map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                ui.add(egui::Label::new(RichText::new(name).size(12.5)).truncate());
            } else {
                ui.checkbox(&mut ask.also_file, "Borrar también el archivo recibido");
                note(ui, "En un PC va a la Papelera; en un celular se borra para siempre. El original de quien lo envió no se toca.");
            }
        }
        let decision = ask.decision();
        match buttons(ui, "Borrar", decision.is_some(), keys) {
            Answer::Accept(()) => {
                if let Some(decision) = decision {
                    answer = Answer::Accept(decision);
                }
            }
            Answer::Cancel => answer = Answer::Cancel,
            Answer::Wait => {}
        }
    });
    answer
}

fn note(ui: &mut Ui, text: &str) {
    let muted = Colors::get(ui.ctx()).muted;
    ui.label(RichText::new(text).size(12.5).color(muted));
}

fn devices(ui: &mut Ui, ask: &mut DeleteAsk) {
    let c = Colors::get(ui.ctx());
    match ask.place {
        Where::Here => note(ui, "Los demás conservan su copia."),
        Where::Everywhere => {
            for target in &ask.targets {
                situation(ui, target, c, true);
            }
            note(ui, "Tampoco llegará a los equipos que emparejes después. No se puede deshacer.");
        }
        Where::Chosen => {
            let mut toggle = |ui: &mut Ui, id: DeviceId, name: &str| {
                let mut on = ask.chosen.contains(&id);
                if ui.checkbox(&mut on, name).changed() {
                    if on {
                        ask.chosen.insert(id);
                    } else {
                        ask.chosen.remove(&id);
                    }
                }
            };
            toggle(ui, ask.me, "Este PC");
            for target in &ask.targets {
                toggle(ui, target.id, &target.name);
                ui.indent(target.id, |ui| situation(ui, target, c, false));
            }
            note(ui, "Los que no marques conservan su copia. No se puede deshacer.");
        }
    }
}

fn situation(ui: &mut Ui, target: &Target, c: Colors, with_name: bool) {
    let (text, attention) = target.situation();
    let text = if with_name { format!("{}: {text}", target.name) } else { text.into() };
    let color = if attention { c.warn } else { c.muted };
    ui.label(RichText::new(text).size(12.5).color(color));
}

pub enum ListAction {
    Close,
    Dismiss(MsgId),
    DismissAll,
}

/// Every deletion that is waiting for a device, or that left a file behind.
pub fn list(
    ctx: &Context,
    meta: &ChatMeta,
    peers: &[PeerInfo],
    names: &HashMap<DeviceId, String>,
) -> Option<ListAction> {
    let (enter, escape) = keys(ctx);
    let mut action = (enter || escape).then_some(ListAction::Close);
    let statuses: Vec<&DeletionStatus> = meta.deletions.iter().filter(|s| s.needs_attention()).collect();
    let answered = statuses.iter().filter(|s| !s.is_pending()).count();
    window(ctx, "Borrados pendientes", |ui| {
        let c = Colors::get(ui.ctx());
        if statuses.is_empty() {
            ui.label("No queda ninguno. Todos tus equipos confirmaron.");
        }
        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            for status in statuses {
                ui.push_id(status.order.order_id, |ui| {
                    let what = if status.order.was_attachment { "Archivo" } else { "Mensaje" };
                    let t = local_time(status.order.message_at_ms);
                    ui.label(
                        RichText::new(format!(
                            "{what} del {:02}-{:02}-{} a las {:02}:{:02}",
                            t.day, t.month, t.year, t.hour, t.minute
                        ))
                        .strong(),
                    );
                    for (id, outcome) in &status.devices {
                        let text = match outcome {
                            Some(outcome) => outcome.label().to_owned(),
                            None => pending_text(meta, peers, id),
                        };
                        ui.label(
                            RichText::new(format!("{}: {text}", name_of(names, id))).size(12.5).color(c.muted),
                        );
                    }
                    if !status.is_pending() && ui.link("Quitar de la lista").clicked() {
                        action = Some(ListAction::Dismiss(status.order.order_id));
                    }
                    ui.separator();
                });
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Cerrar").clicked() {
                action = Some(ListAction::Close);
            }
            if answered > 1
                && ui
                    .button("Quitar todos")
                    .on_hover_text("Los que esperan a un equipo siguen en la lista")
                    .clicked()
            {
                action = Some(ListAction::DismissAll);
            }
        });
    });
    action
}

fn pending_text(meta: &ChatMeta, peers: &[PeerInfo], id: &DeviceId) -> String {
    let online = peers.iter().any(|p| p.device_id == *id && p.online);
    match meta.protocols.get(id) {
        Some(v) if *v < FIRST_VERSION => "pendiente; tiene una versión anterior y lo borrará cuando la actualices",
        _ if online => "pendiente; está conectado y lo está procesando",
        _ => "pendiente; lo borrará cuando se conecte",
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_storage::{AttachmentMeta, DeletionOrder};

    const ME: DeviceId = [1; 16];
    const PHONE: DeviceId = [2; 16];
    const TABLET: DeviceId = [3; 16];
    const HASH: [u8; 32] = [7; 32];

    fn peer(id: DeviceId, name: &str, online: bool) -> PeerInfo {
        PeerInfo {
            device_id: id,
            display_name: name.into(),
            device_name: name.into(),
            cert_sha256: [0; 32],
            online,
            last_addr: None,
            paired_at_ms: 0,
        }
    }

    fn peers() -> Vec<PeerInfo> {
        vec![peer(PHONE, "Celular", true), peer(TABLET, "Tablet", false)]
    }

    fn file(origin: DeviceId) -> MessageRecord {
        MessageRecord {
            msg_id: [9; 16],
            origin_device: origin,
            origin_seq: 5,
            created_at_ms: 100,
            body: MessageBody::Attachment(AttachmentMeta {
                original_name: "a.png".into(),
                sanitized_name: "a.png".into(),
                size_bytes: 1,
                mime_type: String::new(),
                blake3: HASH,
                caption: None,
            }),
        }
    }

    fn ask(record: &MessageRecord, meta: &ChatMeta, locator: Option<&str>) -> DeleteAsk {
        DeleteAsk::new(&[(record, locator)], ME, meta, &peers(), Path::new("C:/D/Transferencia local"))
    }

    #[test]
    fn an_original_is_never_offered() {
        let mut meta = ChatMeta::default();
        let received = file(PHONE);
        // The same file had been sent from the desktop: that is what the chat opens.
        assert_eq!(ask(&received, &meta, Some("C:/Escritorio/a.png")).pieces[0].file, None);
        // Received by an older version, in the folder of the app.
        let old = "C:/D/Transferencia local/a.png";
        assert_eq!(ask(&received, &meta, Some(old)).pieces[0].file.as_deref(), Some(old));
        // With another folder nothing proves it.
        let desktop = Path::new("C:/Escritorio");
        assert_eq!(file_here(&received, &meta, Some("C:/Escritorio/a.png"), desktop), None);
        // The recorded copy wins over the original.
        meta.received.insert(HASH, "C:/Escritorio/recibido.png".into());
        let found = file_here(&received, &meta, Some("C:/Escritorio/a.png"), desktop);
        assert_eq!(found.as_deref(), Some("C:/Escritorio/recibido.png"));
    }

    #[test]
    fn the_choice_becomes_an_order() {
        let meta = ChatMeta::default();
        let path = "C:/D/Transferencia local/a.png";
        let mut a = ask(&file(PHONE), &meta, Some(path));
        let here = a.decision().unwrap();
        assert_eq!(here.scope, DeletionScope::Devices(vec![ME]));
        assert!(!here.delete_files && here.chosen_file.is_none(), "off unless asked");
        a.also_file = true;
        assert_eq!(a.decision().unwrap().chosen_file.as_deref(), Some(path));

        a.place = Where::Chosen;
        assert_eq!(a.decision(), None, "nobody chosen yet");
        a.chosen.insert(TABLET);
        let tablet = a.decision().unwrap();
        assert_eq!(tablet.scope, DeletionScope::Devices(vec![TABLET]));
        assert!(tablet.delete_files && tablet.chosen_file.is_none());

        // A capture sent from here stays when deleting everywhere.
        let mut own = ask(&file(ME), &meta, Some(path));
        own.also_file = true;
        assert!(own.decision().unwrap().chosen_file.is_some(), "asked for on this PC");
        own.place = Where::Everywhere;
        let all = own.decision().unwrap();
        assert!(all.delete_files && all.chosen_file.is_none());
    }

    #[test]
    fn warns_only_about_who_would_be_left_without_it() {
        let mut meta = ChatMeta::default();
        meta.acks.insert(PHONE, 5);
        meta.receipts.insert(HASH, BTreeSet::from([PHONE]));
        let mut a = ask(&file(ME), &meta, Some("C:/x/a.png"));
        assert!(a.warning().unwrap().contains("Tablet"));
        a.place = Where::Everywhere;
        assert_eq!(a.warning(), None);
        a.place = Where::Chosen;
        a.chosen.insert(PHONE);
        assert_eq!(a.warning(), None, "this PC still has it for the tablet");
        a.chosen.insert(ME);
        assert!(a.warning().unwrap().contains("Tablet"));

        // This PC keeps it, but the file never arrived.
        let mut b = ask(&file(PHONE), &meta, None);
        b.place = Where::Chosen;
        b.chosen.insert(PHONE);
        assert!(b.warning().unwrap().contains("Este PC"));
    }

    #[test]
    fn older_versions_are_announced() {
        let mut meta = ChatMeta::default();
        meta.protocols.insert(PHONE, 2);
        meta.protocols.insert(TABLET, 3);
        let a = ask(&file(ME), &meta, None);
        assert!(a.targets[0].situation().1);
        assert_eq!(a.targets[1].situation(), ("desconectado: se borrará cuando vuelva", false));
    }

    #[test]
    fn follows_each_device() {
        let status = |scope: DeletionScope, devices: Vec<(DeviceId, Option<DeletionOutcome>)>| DeletionStatus {
            order: DeletionOrder {
                order_id: [4; 16],
                issuer: ME,
                created_at_ms: 1,
                msg_id: [9; 16],
                scope,
                delete_files: true,
                was_attachment: true,
                message_at_ms: 1,
            },
            devices,
            dismissed: false,
        };
        let names = HashMap::from([(PHONE, "Celular".to_owned()), (TABLET, "Tablet".to_owned())]);
        let mut meta = ChatMeta::default();
        assert_eq!((waiting(&meta, ME), summary(&meta).as_str()), (None, "Ninguno"));

        let some = DeletionScope::Devices(vec![PHONE, TABLET]);
        meta.deletions = vec![status(some.clone(), vec![(PHONE, None), (TABLET, Some(DeletionOutcome::FileDeleted))])];
        assert_eq!(captions(&meta, ME, &names)[&[9; 16]], "Borrando en Celular… · Borrado en Tablet");
        assert_eq!(waiting(&meta, ME), None, "said under the message");
        assert_eq!(summary(&meta), "1 pendiente");

        meta.deletions = vec![status(some, vec![(PHONE, Some(DeletionOutcome::KeptEdited))])];
        assert_eq!(captions(&meta, ME, &names)[&[9; 16]], "Borrado en Celular, que conserva el archivo");
        assert_eq!(summary(&meta), "1 archivo conservado");

        meta.deletions = vec![status(DeletionScope::Everywhere, vec![(PHONE, None)])];
        assert!(captions(&meta, ME, &names).is_empty());
        assert_eq!(waiting(&meta, ME).unwrap(), "1 borrado pendiente en otro equipo");
    }

    #[test]
    fn several_messages_follow_the_strict_rules() {
        let mut meta = ChatMeta::default();
        let old = "C:/D/Transferencia local/a.png";
        let text = MessageRecord {
            msg_id: [8; 16],
            body: MessageBody::Text { content: "hola".into() },
            ..file(ME)
        };
        let (received, own) = (file(PHONE), MessageRecord { msg_id: [7; 16], ..file(ME) });
        let all = [(&received, Some(old)), (&own, Some(old)), (&text, None)];
        let inbox = Path::new("C:/D/Transferencia local");
        let new = |meta: &ChatMeta| DeleteAsk::new(&all, ME, meta, &peers(), inbox);
        let mut a = new(&meta);
        assert_eq!(a.title(), "¿Borrar 3 mensajes (2 con archivo)?");
        assert!(!a.offers_file(), "nothing proves that it was received");
        meta.received.insert(HASH, old.into());
        meta.acks.insert(PHONE, 5);
        meta.receipts.insert(HASH, BTreeSet::from([PHONE]));
        a = new(&meta);
        a.also_file = true;
        let here = a.decision().unwrap();
        assert!(here.delete_files && here.chosen_file.is_none());
        let warning = a.warning().unwrap();
        assert!(warning.contains("Tablet") && !warning.contains("Celular"), "{warning}");

        // Another device deletes some meanwhile: the rules stay the same.
        assert!(a.forget(&[[8; 16], [7; 16]]));
        assert_eq!(a.title(), "¿Borrar 1 mensaje (1 con archivo)?");
        assert!(a.decision().unwrap().chosen_file.is_none());
        assert!(!a.forget(&[received.msg_id]));
    }

    #[test]
    fn a_batch_ends_with_a_single_notice() {
        use DeletionOutcome::*;
        let here = Decision {
            scope: DeletionScope::Devices(vec![ME]),
            delete_files: true,
            chosen_file: None,
        };
        let done = |here: &[DeletionOutcome]| BatchDeletion { count: here.len(), here: here.to_vec() };
        let say = |d: &Decision, done| batch_notice(d, ME, &done);
        assert_eq!(say(&here, done(&[Deleted, FileDeleted])), ("Se borraron 2 mensajes de este PC".into(), false));
        let (text, stays) = say(&here, done(&[KeptEdited, Deleted, FileFailed, KeptEdited]));
        assert!(stays);
        assert_eq!(
            text,
            "Se borraron 4 mensajes. En este PC: en 1, no se pudo borrar el archivo: está abierto o falta \
             permiso; en 2, conserva el archivo porque se editó después de recibirlo."
        );
        let all = Decision { scope: DeletionScope::Everywhere, ..here.clone() };
        assert!(say(&all, done(&[Deleted, KeptOwn])).0.contains("Los demás"));
        let others = BatchDeletion { count: 2, here: Vec::new() };
        assert_eq!(say(&all, others).0, "Orden de borrado enviada para 2 mensajes");
        assert!(say(&here, BatchDeletion::default()).0.contains("ya estaban"));
    }

    #[test]
    fn says_what_happened_here() {
        let only_here = Decision {
            scope: DeletionScope::Devices(vec![ME]),
            delete_files: true,
            chosen_file: None,
        };
        assert!(!notice(&only_here, Some(DeletionOutcome::FileDeleted)).1);
        let (text, stays) = notice(&only_here, Some(DeletionOutcome::FileFailed));
        assert!(stays && text.contains("no se pudo borrar el archivo"), "{text}");
        let all = Decision { scope: DeletionScope::Everywhere, ..only_here };
        assert!(notice(&all, Some(DeletionOutcome::KeptOwn)).0.starts_with("Borrado aquí"));
        assert_eq!(notice(&all, None).0, "Orden de borrado enviada");
    }
}
