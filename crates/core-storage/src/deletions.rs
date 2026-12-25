//! Borrado sincronizado: órdenes que los equipos guardan y se relevan entre sí, la respuesta de
//! cada equipo y los archivos que falta borrar en este.
//!
//! Una orden no contiene nada del mensaje. No caduca: un equipo puede volver meses después.

use std::collections::{BTreeMap, BTreeSet};

use redb::{ReadableTable, TableDefinition, WriteTransaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::{
    Storage, BLOBS_TABLE, BLOB_RECEIPTS_TABLE, MESSAGES_TABLE, REVOKED_PEERS_TABLE,
    TRUSTED_PEERS_TABLE,
};
use crate::error::StorageError;
use crate::types::{
    decode_postcard_exact, encode_postcard, now_unix_ms, BlobState, DeviceId, LocalBlobEntry,
    MessageBody, MessageRecord, TrustedPeer, DELETED_MARK,
};

type Id = [u8; 16];
type Hash = [u8; 32];

/// `(msg_id, order_id)` -> orden.
const ORDERS_TABLE: TableDefinition<(Id, Id), &[u8]> = TableDefinition::new("deletion_orders");
/// `order_id` -> `msg_id`.
const ORDER_INDEX_TABLE: TableDefinition<Id, Id> = TableDefinition::new("deletion_order_index");
/// `(order_id, equipo)` -> `(resultado, fecha)`.
const RESULTS_TABLE: TableDefinition<(Id, DeviceId), (u8, u64)> =
    TableDefinition::new("deletion_results");
/// Órdenes propias que la persona quitó de la lista.
const DISMISSED_TABLE: TableDefinition<Id, ()> = TableDefinition::new("deletion_dismissed");
/// Archivos que falta borrar del disco, por `order_id`.
const FILE_TASKS_TABLE: TableDefinition<Id, &[u8]> = TableDefinition::new("deletion_file_tasks");
/// Archivos que esta app recibió y guardó: los únicos que otro equipo puede mandar a borrar.
const RECEIVED_FILES_TABLE: TableDefinition<Hash, &str> = TableDefinition::new("received_files");
/// Mensajes de los que solo llegó la marca de borrado sin que nadie ordenara borrarlos aquí.
const MISSING_TABLE: TableDefinition<Id, ()> = TableDefinition::new("missing_originals");
const PEER_PROTOCOL_TABLE: TableDefinition<DeviceId, u8> = TableDefinition::new("peer_protocol");

/// Equipos que puede nombrar una orden.
pub const MAX_DELETION_DEVICES: usize = 16;

/// A quiénes alcanza una orden.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeletionScope {
    /// Todos, incluso los equipos que se emparejen después.
    Everywhere,
    Devices(Vec<DeviceId>),
}

impl DeletionScope {
    pub fn includes(&self, device: &DeviceId) -> bool {
        match self {
            Self::Everywhere => true,
            Self::Devices(ids) => ids.contains(device),
        }
    }
}

/// Orden de borrar un mensaje. Inmutable una vez creada.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletionOrder {
    pub order_id: Id,
    pub issuer: DeviceId,
    pub created_at_ms: u64,
    pub msg_id: Id,
    pub scope: DeletionScope,
    pub delete_files: bool,
    /// Para describirla cuando el mensaje ya no exista: si era un archivo y cuándo se envió.
    pub was_attachment: bool,
    pub message_at_ms: u64,
}

/// Lo que respondió un equipo a una orden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletionResult {
    pub order_id: Id,
    pub device_id: DeviceId,
    /// [`DeletionOutcome::code`]: un número, para que una versión futura pueda agregar otros.
    pub outcome: u8,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionOutcome {
    /// El mensaje ya no está, y no había archivo que borrar.
    Deleted,
    /// Se había borrado antes; de su archivo no se sabe.
    AlreadyDeleted,
    FileDeleted,
    /// El archivo ya no estaba donde se guardó.
    FileMissing,
    /// Abierto en otro programa, o sin permiso.
    FileFailed,
    /// El equipo es quien lo envió: es un original suyo.
    KeptOwn,
    /// No consta que la app lo haya recibido.
    KeptUntracked,
    KeptEdited,
    /// Otro mensaje usa el mismo archivo.
    KeptShared,
    /// Está fuera de la carpeta de recibidos.
    KeptOutside,
    KeptNoRecycleBin,
}

impl DeletionOutcome {
    const ALL: [Self; 11] = [
        Self::Deleted,
        Self::AlreadyDeleted,
        Self::FileDeleted,
        Self::FileMissing,
        Self::FileFailed,
        Self::KeptOwn,
        Self::KeptUntracked,
        Self::KeptEdited,
        Self::KeptShared,
        Self::KeptOutside,
        Self::KeptNoRecycleBin,
    ];

    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Self {
        Self::ALL.get(usize::from(code)).copied().unwrap_or(Self::Deleted)
    }

    /// El archivo sigue en ese equipo por un motivo que conviene contar. Que alguien conserve su
    /// propio original es lo esperado.
    pub fn is_notable(self) -> bool {
        self.code() >= Self::FileFailed.code() && self != Self::KeptOwn
    }

    /// Texto para la persona, después de «En tal equipo:».
    pub fn label(self) -> &'static str {
        match self {
            Self::Deleted | Self::FileDeleted => "borrado",
            Self::AlreadyDeleted => "ya estaba borrado",
            Self::FileMissing => "borrado; el archivo ya no estaba",
            Self::FileFailed => {
                "borrado, pero no se pudo borrar el archivo: está abierto o falta permiso"
            }
            Self::KeptOwn => "borrado; conserva el archivo porque es su original",
            Self::KeptUntracked => {
                "borrado; conserva el archivo porque llegó antes de la versión 0.5.0 o no consta \
                 que la app lo recibiera"
            }
            Self::KeptEdited => "borrado; conserva el archivo porque se editó después de recibirlo",
            Self::KeptShared => "borrado; conserva el archivo porque otro mensaje también lo usa",
            Self::KeptOutside => {
                "borrado; conserva el archivo porque ya no está en la carpeta de recibidos"
            }
            Self::KeptNoRecycleBin => {
                "borrado; conserva el archivo porque ese disco no tiene Papelera"
            }
        }
    }
}

/// Una orden dada en este equipo y cómo va.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionStatus {
    pub order: DeletionOrder,
    /// Los demás equipos a los que alcanza; `None` mientras no respondan.
    pub devices: Vec<(DeviceId, Option<DeletionOutcome>)>,
    pub dismissed: bool,
}

impl DeletionStatus {
    pub fn is_pending(&self) -> bool {
        self.devices.iter().any(|(_, o)| o.is_none())
    }

    /// Todavía hay algo que contar en la lista de borrados.
    pub fn needs_attention(&self) -> bool {
        self.is_pending()
            || (!self.dismissed
                && self.devices.iter().any(|(_, o)| o.is_some_and(DeletionOutcome::is_notable)))
    }
}

/// Efecto de borrar un mensaje aquí.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedDeletion {
    pub order_id: Id,
    pub msg_id: Id,
    /// El mensaje se veía en este equipo hasta ahora.
    pub was_visible: bool,
    /// Archivo que ya nadie usa: hay que detener sus transferencias.
    pub unused_blob: Option<Hash>,
    /// `None` si falta borrar el archivo.
    pub outcome: Option<DeletionOutcome>,
}

/// Archivo que falta borrar del disco.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTask {
    pub order_id: Id,
    pub blake3: Hash,
    pub locator: String,
    /// Lo pidió la persona en este mismo equipo, viendo qué archivo es.
    pub chosen_here: bool,
}

/// Órdenes y respuestas, tal como se comparten con los demás.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeletionLog {
    pub orders: Vec<DeletionOrder>,
    pub results: Vec<DeletionResult>,
}

impl DeletionLog {
    pub fn is_empty(&self) -> bool {
        self.orders.is_empty() && self.results.is_empty()
    }

    /// Resumen que coincide entre dos equipos que saben lo mismo.
    pub fn digest(&self) -> Hash {
        let mut orders: Vec<Id> = self.orders.iter().map(|o| o.order_id).collect();
        let mut results: Vec<(Id, DeviceId)> =
            self.results.iter().map(|r| (r.order_id, r.device_id)).collect();
        orders.sort_unstable();
        results.sort_unstable();
        let mut hasher = blake3::Hasher::new();
        hasher.update(&(orders.len() as u64).to_le_bytes());
        for id in &orders {
            hasher.update(id);
        }
        for (order, device) in &results {
            hasher.update(order);
            hasher.update(device);
        }
        *hasher.finalize().as_bytes()
    }
}

pub(crate) fn create_tables(txn: &WriteTransaction) -> Result<(), StorageError> {
    txn.open_table(ORDERS_TABLE)?;
    txn.open_table(ORDER_INDEX_TABLE)?;
    txn.open_table(RESULTS_TABLE)?;
    txn.open_table(DISMISSED_TABLE)?;
    txn.open_table(FILE_TASKS_TABLE)?;
    txn.open_table(RECEIVED_FILES_TABLE)?;
    txn.open_table(MISSING_TABLE)?;
    txn.open_table(PEER_PROTOCOL_TABLE)?;
    Ok(())
}

fn orders_for<T: ReadableTable<(Id, Id), &'static [u8]>>(
    table: &T,
    msg_id: &Id,
) -> Result<Vec<DeletionOrder>, StorageError> {
    let mut out = Vec::new();
    for item in table.range((*msg_id, [0u8; 16])..=(*msg_id, [0xff; 16]))? {
        out.push(decode_postcard_exact(item?.1.value())?);
    }
    Ok(out)
}

/// Alguna orden ya conocida borra `msg_id` en `device`.
pub(crate) fn is_ordered(
    txn: &WriteTransaction,
    msg_id: &Id,
    device: &DeviceId,
) -> Result<bool, StorageError> {
    let orders = txn.open_table(ORDERS_TABLE)?;
    Ok(orders_for(&orders, msg_id)?.iter().any(|o| o.scope.includes(device)))
}

pub(crate) fn note_missing(txn: &WriteTransaction, msg_id: &Id) -> Result<(), StorageError> {
    txn.open_table(MISSING_TABLE)?.insert(msg_id, &())?;
    Ok(())
}

/// Deja de esperar el original. `true` si se esperaba.
pub(crate) fn take_missing(txn: &WriteTransaction, msg_id: &Id) -> Result<bool, StorageError> {
    let was = txn.open_table(MISSING_TABLE)?.remove(msg_id)?.is_some();
    Ok(was)
}

pub(crate) fn deleted_mark(record: &MessageRecord) -> MessageRecord {
    MessageRecord {
        body: MessageBody::Text { content: DELETED_MARK.into() },
        ..record.clone()
    }
}

/// Lo que había al borrar un mensaje.
pub(crate) struct Erased {
    pub record: MessageRecord,
    /// Entrada olvidada, si nadie más usa el archivo.
    pub blob: Option<LocalBlobEntry>,
    /// Ningún otro mensaje usa el archivo.
    pub unused: Option<Hash>,
}

/// Cambia el mensaje por la marca de borrado y olvida su archivo si nadie más lo usa. `None` si no
/// existe o ya estaba borrado.
pub(crate) fn erase(txn: &WriteTransaction, msg_id: &Id) -> Result<Option<Erased>, StorageError> {
    let mut messages = txn.open_table(MESSAGES_TABLE)?;
    let Some(bytes) = messages.get(msg_id)?.map(|v| v.value().to_vec()) else {
        return Ok(None);
    };
    let old: MessageRecord = decode_postcard_exact(&bytes)?;
    if old.is_deleted() {
        return Ok(None);
    }
    messages.insert(msg_id, encode_postcard(&deleted_mark(&old))?.as_slice())?;

    let (mut blob, mut unused) = (None, None);
    if let MessageBody::Attachment(meta) = &old.body {
        let mut used = false;
        for item in messages.iter()? {
            let record: MessageRecord = decode_postcard_exact(item?.1.value())?;
            if matches!(&record.body, MessageBody::Attachment(m) if m.blake3 == meta.blake3) {
                used = true;
                break;
            }
        }
        if !used {
            unused = Some(meta.blake3);
            blob = match txn.open_table(BLOBS_TABLE)?.remove(&meta.blake3)? {
                Some(v) => Some(decode_postcard_exact(v.value())?),
                None => None,
            };
            txn.open_table(BLOB_RECEIPTS_TABLE)?.retain_in(
                (meta.blake3, [0u8; 16])..=(meta.blake3, [0xff; 16]),
                |_, _| false,
            )?;
        }
    }
    Ok(Some(Erased { record: old, blob, unused }))
}

fn store_result(
    txn: &WriteTransaction,
    order_id: &Id,
    device: &DeviceId,
    outcome: DeletionOutcome,
) -> Result<(), StorageError> {
    // Una orden solo para este equipo no se guarda ni se comparte.
    if txn.open_table(ORDER_INDEX_TABLE)?.get(order_id)?.is_none() {
        return Ok(());
    }
    txn.open_table(RESULTS_TABLE)?
        .insert(&(*order_id, *device), &(outcome.code(), now_unix_ms()))?;
    Ok(())
}

/// Cumple `order` en este equipo. `chosen_file` es el archivo que la persona aceptó borrar aquí;
/// sin él solo se borra lo que consta como recibido.
fn apply(
    txn: &WriteTransaction,
    order: &DeletionOrder,
    me: &DeviceId,
    chosen_file: Option<String>,
) -> Result<AppliedDeletion, StorageError> {
    let was_missing = take_missing(txn, &order.msg_id)?;
    let mut applied = AppliedDeletion {
        order_id: order.order_id,
        msg_id: order.msg_id,
        was_visible: false,
        unused_blob: None,
        outcome: Some(DeletionOutcome::Deleted),
    };
    match erase(txn, &order.msg_id)? {
        None => {
            // La orden puede llegar antes que el mensaje: `insert_remote_message` la respeta.
            let known = txn.open_table(MESSAGES_TABLE)?.get(&order.msg_id)?.is_some();
            if known && !was_missing {
                applied.outcome = Some(DeletionOutcome::AlreadyDeleted);
            }
        }
        Some(erased) => {
            applied.was_visible = true;
            applied.unused_blob = erased.unused;
            if order.delete_files {
                applied.outcome = file_outcome(txn, order, me, &erased, chosen_file)?;
            }
        }
    }
    if let Some(outcome) = applied.outcome {
        store_result(txn, &order.order_id, me, outcome)?;
    }
    Ok(applied)
}

/// Decide qué pasa con el archivo; `None` si queda encargado en [`FILE_TASKS_TABLE`].
fn file_outcome(
    txn: &WriteTransaction,
    order: &DeletionOrder,
    me: &DeviceId,
    erased: &Erased,
    chosen_file: Option<String>,
) -> Result<Option<DeletionOutcome>, StorageError> {
    let MessageBody::Attachment(meta) = &erased.record.body else {
        return Ok(Some(DeletionOutcome::Deleted));
    };
    if erased.unused.is_none() {
        return Ok(Some(DeletionOutcome::KeptShared));
    }
    let chosen_here = chosen_file.is_some();
    let received = txn
        .open_table(RECEIVED_FILES_TABLE)?
        .get(&meta.blake3)?
        .map(|v| v.value().to_owned());
    let Some(locator) = chosen_file.or(received) else {
        let has_file = erased.blob.as_ref().is_some_and(|b| b.state == BlobState::Available);
        return Ok(Some(if !has_file {
            DeletionOutcome::Deleted
        } else if erased.record.origin_device == *me {
            DeletionOutcome::KeptOwn
        } else {
            DeletionOutcome::KeptUntracked
        }));
    };
    let task = FileTask {
        order_id: order.order_id,
        blake3: meta.blake3,
        locator,
        chosen_here,
    };
    txn.open_table(FILE_TASKS_TABLE)?
        .insert(&order.order_id, encode_postcard(&task)?.as_slice())?;
    Ok(None)
}

impl Storage {
    /// Borra `msg_id` donde diga `scope`. Si solo alcanza a este equipo no queda orden que
    /// compartir. `None` si el mensaje no existe o ya estaba borrado aquí. El segundo valor falta
    /// cuando la orden no incluye a este equipo.
    pub fn issue_deletion(
        &self,
        msg_id: &Id,
        scope: DeletionScope,
        delete_files: bool,
        chosen_file: Option<String>,
    ) -> Result<Option<(DeletionOrder, Option<AppliedDeletion>)>, StorageError> {
        if let DeletionScope::Devices(ids) = &scope {
            if ids.is_empty() || ids.len() > MAX_DELETION_DEVICES {
                return Err(StorageError::InvalidInput("no devices to delete from".into()));
            }
        }
        let me = self.device_id()?;
        let Some(record) = self.get_message(msg_id)?.filter(|r| !r.is_deleted()) else {
            return Ok(None);
        };
        let order = DeletionOrder {
            order_id: Uuid::now_v7().into_bytes(),
            issuer: me,
            created_at_ms: now_unix_ms(),
            msg_id: *msg_id,
            scope,
            delete_files,
            was_attachment: matches!(record.body, MessageBody::Attachment(_)),
            message_at_ms: record.created_at_ms,
        };
        let only_here = order.scope == DeletionScope::Devices(vec![me]);
        let txn = self.db.begin_write()?;
        if !only_here {
            insert_order(&txn, &order)?;
        }
        let applied = if order.scope.includes(&me) {
            Some(apply(&txn, &order, &me, chosen_file)?)
        } else {
            None
        };
        txn.commit()?;
        Ok(Some((order, applied)))
    }

    /// Guarda lo que otro equipo sabe y cumple aquí las órdenes nuevas. El segundo valor dice si
    /// había alguna novedad.
    pub fn receive_deletions(
        &self,
        log: &DeletionLog,
    ) -> Result<(Vec<AppliedDeletion>, bool), StorageError> {
        let me = self.device_id()?;
        let mut applied = Vec::new();
        let mut changed = false;
        let txn = self.db.begin_write()?;
        for order in &log.orders {
            // Un equipo revocado ya no manda aquí.
            if txn.open_table(REVOKED_PEERS_TABLE)?.get(&order.issuer)?.is_some()
                || !insert_order(&txn, order)?
            {
                continue;
            }
            changed = true;
            if order.scope.includes(&me) {
                applied.push(apply(&txn, order, &me, None)?);
            }
        }
        for result in &log.results {
            // Lo que pasó en este equipo solo lo dice este equipo.
            if result.device_id == me
                || txn.open_table(ORDER_INDEX_TABLE)?.get(&result.order_id)?.is_none()
            {
                continue;
            }
            let mut results = txn.open_table(RESULTS_TABLE)?;
            let key = (result.order_id, result.device_id);
            if results.get(&key)?.is_none() {
                results.insert(&key, &(result.outcome, result.at_ms))?;
                changed = true;
            }
        }
        if changed {
            txn.commit()?;
        } else {
            txn.abort()?;
        }
        Ok((applied, changed))
    }

    /// Todo lo que este equipo sabe de órdenes y respuestas.
    pub fn deletion_log(&self) -> Result<DeletionLog, StorageError> {
        let txn = self.db.begin_read()?;
        let mut log = DeletionLog::default();
        for item in txn.open_table(ORDERS_TABLE)?.iter()? {
            log.orders.push(decode_postcard_exact(item?.1.value())?);
        }
        for item in txn.open_table(RESULTS_TABLE)?.iter()? {
            let (key, value) = item?;
            let ((order_id, device_id), (outcome, at_ms)) = (key.value(), value.value());
            log.results.push(DeletionResult { order_id, device_id, outcome, at_ms });
        }
        Ok(log)
    }

    /// Órdenes dadas en este equipo, de la más reciente a la más antigua.
    pub fn deletion_statuses(&self) -> Result<Vec<DeletionStatus>, StorageError> {
        let log = self.deletion_log()?;
        if log.orders.is_empty() {
            return Ok(Vec::new());
        }
        let me = self.device_id()?;
        let mut answers: BTreeMap<Id, BTreeMap<DeviceId, DeletionOutcome>> = BTreeMap::new();
        for r in log.results.iter().filter(|r| r.device_id != me) {
            answers
                .entry(r.order_id)
                .or_default()
                .insert(r.device_id, DeletionOutcome::from_code(r.outcome));
        }
        let txn = self.db.begin_read()?;
        let mut peers: Vec<TrustedPeer> = Vec::new();
        for item in txn.open_table(TRUSTED_PEERS_TABLE)?.iter()? {
            peers.push(decode_postcard_exact(item?.1.value())?);
        }
        let dismissed = txn.open_table(DISMISSED_TABLE)?;
        let mut out = Vec::new();
        for order in log.orders.into_iter().filter(|o| o.issuer == me) {
            let mut devices: BTreeMap<DeviceId, Option<DeletionOutcome>> = answers
                .remove(&order.order_id)
                .unwrap_or_default()
                .into_iter()
                .map(|(id, outcome)| (id, Some(outcome)))
                .collect();
            for peer in &peers {
                // Los equipos emparejados después también la cumplen, pero nadie los espera.
                let expected = match &order.scope {
                    DeletionScope::Everywhere => peer.paired_at_ms <= order.created_at_ms,
                    DeletionScope::Devices(ids) => ids.contains(&peer.device_id),
                };
                if expected {
                    devices.entry(peer.device_id).or_insert(None);
                }
            }
            out.push(DeletionStatus {
                dismissed: dismissed.get(&order.order_id)?.is_some(),
                devices: devices.into_iter().collect(),
                order,
            });
        }
        out.sort_by_key(|s| std::cmp::Reverse((s.order.created_at_ms, s.order.order_id)));
        Ok(out)
    }

    /// Quita de la lista una orden ya respondida.
    pub fn dismiss_deletion(&self, order_id: &Id) -> Result<(), StorageError> {
        let txn = self.db.begin_write()?;
        txn.open_table(DISMISSED_TABLE)?.insert(order_id, &())?;
        txn.commit()?;
        Ok(())
    }

    /// Cambia por la marca de borrado los mensajes que `device` debe borrar: su contenido no tiene
    /// que volver a viajar hasta ahí, aunque su versión todavía no entienda la orden.
    pub fn hide_deleted_for(
        &self,
        device: &DeviceId,
        records: &mut [MessageRecord],
    ) -> Result<(), StorageError> {
        let txn = self.db.begin_read()?;
        let orders = txn.open_table(ORDERS_TABLE)?;
        for record in records.iter_mut().filter(|r| !r.is_deleted()) {
            if orders_for(&orders, &record.msg_id)?.iter().any(|o| o.scope.includes(device)) {
                *record = deleted_mark(record);
            }
        }
        Ok(())
    }

    /// Mensajes que faltan aquí porque quien los entregó ya los había borrado.
    pub fn missing_originals(&self) -> Result<Vec<Id>, StorageError> {
        let txn = self.db.begin_read()?;
        let mut out = Vec::new();
        for item in txn.open_table(MISSING_TABLE)?.iter()? {
            out.push(item?.0.value());
        }
        Ok(out)
    }

    pub fn file_tasks(&self) -> Result<Vec<FileTask>, StorageError> {
        let txn = self.db.begin_read()?;
        let mut out = Vec::new();
        for item in txn.open_table(FILE_TASKS_TABLE)?.iter()? {
            out.push(decode_postcard_exact(item?.1.value())?);
        }
        Ok(out)
    }

    /// Anota en qué terminó el archivo de una orden.
    pub fn finish_file_task(
        &self,
        task: &FileTask,
        outcome: DeletionOutcome,
    ) -> Result<(), StorageError> {
        let me = self.device_id()?;
        let txn = self.db.begin_write()?;
        {
            txn.open_table(FILE_TASKS_TABLE)?.remove(&task.order_id)?;
            store_result(&txn, &task.order_id, &me, outcome)?;
            if matches!(outcome, DeletionOutcome::FileDeleted | DeletionOutcome::FileMissing) {
                let mut received = txn.open_table(RECEIVED_FILES_TABLE)?;
                // Puede haberse recibido de nuevo mientras tanto, en otro archivo.
                let same = received
                    .get(&task.blake3)?
                    .is_some_and(|v| v.value() == task.locator);
                if same {
                    received.remove(&task.blake3)?;
                }
            }
        }
        txn.commit()?;
        Ok(())
    }

    /// Guarda un archivo que la app acaba de recibir, dejando constancia de que es recibido.
    pub fn record_received_blob(&self, entry: &LocalBlobEntry) -> Result<(), StorageError> {
        let encoded = encode_postcard(entry)?;
        let txn = self.db.begin_write()?;
        txn.open_table(BLOBS_TABLE)?.insert(&entry.blake3, encoded.as_slice())?;
        txn.open_table(RECEIVED_FILES_TABLE)?
            .insert(&entry.blake3, entry.local_locator.as_str())?;
        txn.commit()?;
        Ok(())
    }

    /// Dónde guardó la app cada archivo que recibió.
    pub fn received_files(&self) -> Result<BTreeMap<Hash, String>, StorageError> {
        let txn = self.db.begin_read()?;
        let mut out = BTreeMap::new();
        for item in txn.open_table(RECEIVED_FILES_TABLE)?.iter()? {
            let (k, v) = item?;
            out.insert(k.value(), v.value().to_owned());
        }
        Ok(out)
    }

    /// Recuerda la última versión de `localchat` que usó un equipo.
    pub fn record_peer_protocol(&self, peer: DeviceId, version: u8) -> Result<bool, StorageError> {
        if self.peer_protocols()?.get(&peer) == Some(&version) {
            return Ok(false);
        }
        let txn = self.db.begin_write()?;
        txn.open_table(PEER_PROTOCOL_TABLE)?.insert(&peer, &version)?;
        txn.commit()?;
        Ok(true)
    }

    pub fn peer_protocols(&self) -> Result<BTreeMap<DeviceId, u8>, StorageError> {
        let txn = self.db.begin_read()?;
        let mut out = BTreeMap::new();
        for item in txn.open_table(PEER_PROTOCOL_TABLE)?.iter()? {
            let (k, v) = item?;
            out.insert(k.value(), v.value());
        }
        Ok(out)
    }
}

/// `false` si ya se conocía.
fn insert_order(txn: &WriteTransaction, order: &DeletionOrder) -> Result<bool, StorageError> {
    let mut index = txn.open_table(ORDER_INDEX_TABLE)?;
    if index.get(&order.order_id)?.is_some() {
        return Ok(false);
    }
    index.insert(&order.order_id, &order.msg_id)?;
    txn.open_table(ORDERS_TABLE)?
        .insert(&(order.msg_id, order.order_id), encode_postcard(order)?.as_slice())?;
    Ok(true)
}

/// Límites de lo que otro equipo puede mandar.
pub fn validate_deletion_order(order: &DeletionOrder) -> Result<(), &'static str> {
    if let DeletionScope::Devices(ids) = &order.scope {
        if ids.is_empty() || ids.len() > MAX_DELETION_DEVICES {
            return Err("invalid number of devices in a deletion order");
        }
        if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
            return Err("repeated device in a deletion order");
        }
    }
    Ok(())
}
