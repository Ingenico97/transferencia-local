//! Órdenes de borrado, sin red: quién borra, qué queda y qué archivo se puede tocar.

use std::collections::BTreeMap;

use core_storage::{
    now_unix_ms, AttachmentMeta, BlobState, DeletionLog, DeletionOutcome, DeletionScope, DeviceId,
    InsertOutcome, LocalBlobEntry, MessageBody, MessageRecord, Storage, TrustedPeer,
};
use tempfile::TempDir;

const HASH: [u8; 32] = [7; 32];

struct Device {
    dir: TempDir,
    storage: Storage,
    id: DeviceId,
}

impl Device {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let storage = Storage::open(&dir.path().join("chat.redb")).unwrap();
        let id = storage.get_or_init_identity("Equipo").unwrap().device_id;
        Self { dir, storage, id }
    }

    fn text(&self, content: &str) -> MessageRecord {
        self.storage
            .insert_local_message(MessageBody::Text { content: content.into() })
            .unwrap()
    }

    fn file(&self) -> MessageRecord {
        self.storage
            .insert_local_message(MessageBody::Attachment(AttachmentMeta {
                original_name: "foto.png".into(),
                sanitized_name: String::new(),
                size_bytes: 10,
                mime_type: String::new(),
                blake3: HASH,
                caption: None,
            }))
            .unwrap()
    }

    fn has_blob(&self, locator: &str, received: bool) {
        let entry = LocalBlobEntry {
            blake3: HASH,
            size_bytes: 10,
            local_locator: locator.into(),
            state: BlobState::Available,
            updated_at_ms: 1,
        };
        if received {
            self.storage.record_received_blob(&entry).unwrap();
        } else {
            self.storage.upsert_blob(&entry).unwrap();
        }
    }

    fn trust(&self, other: &Device) {
        self.storage
            .upsert_trusted_peer(&TrustedPeer {
                device_id: other.id,
                display_name: "Otro".into(),
                cert_sha256: [1; 32],
                cert_der: vec![1; 8],
                last_addr: None,
                paired_at_ms: 1,
            })
            .unwrap();
    }

    fn pair(&self, other: &Device) {
        self.trust(other);
        other.trust(self);
    }

    fn messages(&self) -> Vec<MessageRecord> {
        self.storage.list_messages(None, 100).unwrap()
    }

    /// Entrega a `to` lo que le falta, como al conectarse: primero las órdenes.
    fn sync_to(&self, to: &Device) {
        to.storage.receive_deletions(&self.storage.deletion_log().unwrap()).unwrap();
        let vector = to.storage.version_vector().unwrap();
        let (mut batch, _) = self.storage.delta_after(&vector, 1_000_000, 64).unwrap();
        self.storage.hide_deleted_for(&to.id, &mut batch).unwrap();
        for record in &batch {
            to.storage.insert_remote_message(record).unwrap();
        }
    }

    fn delete(&self, msg: &MessageRecord, scope: DeletionScope, files: bool) {
        self.storage.issue_deletion(&msg.msg_id, scope, files, None).unwrap().unwrap();
    }

    fn outcome_of(&self, device: &Device) -> Option<DeletionOutcome> {
        let status = self.storage.deletion_statuses().unwrap().remove(0);
        status.devices.into_iter().find(|(id, _)| *id == device.id).and_then(|(_, o)| o)
    }
}

#[test]
fn everywhere_reaches_everyone_and_nobody_brings_it_back() {
    let (pc, phone, tablet) = (Device::new(), Device::new(), Device::new());
    pc.pair(&phone);
    let secret = pc.text("secreto");
    pc.text("se queda");
    pc.sync_to(&phone);
    assert_eq!(phone.messages().len(), 2);

    pc.delete(&secret, DeletionScope::Everywhere, false);
    assert_eq!(pc.messages().len(), 1);
    assert!(pc.storage.deletion_statuses().unwrap()[0].is_pending());
    pc.sync_to(&phone);
    assert_eq!(phone.messages().len(), 1);
    phone.sync_to(&pc);
    let status = pc.storage.deletion_statuses().unwrap().remove(0);
    assert_eq!(status.devices, [(phone.id, Some(DeletionOutcome::Deleted))]);
    assert!(!status.needs_attention());

    // Un equipo nuevo recibe la orden y nunca el contenido.
    tablet.pair(&phone);
    tablet.pair(&pc);
    phone.sync_to(&tablet);
    assert_eq!(tablet.messages().len(), 1);
    assert!(tablet.storage.missing_originals().unwrap().is_empty());
    assert_eq!(
        tablet.storage.insert_remote_message(&secret).unwrap(),
        InsertOutcome::Duplicate
    );
    assert_eq!(tablet.messages().len(), 1);
    assert_eq!(
        pc.storage.deletion_log().unwrap().orders,
        tablet.storage.deletion_log().unwrap().orders
    );
}

#[test]
fn another_device_relays_the_order_and_keeps_its_copy() {
    let (pc, phone, tablet) = (Device::new(), Device::new(), Device::new());
    pc.pair(&phone);
    pc.pair(&tablet);
    phone.pair(&tablet);
    let msg = pc.text("solo sobra en el celular");
    pc.sync_to(&phone);
    pc.sync_to(&tablet);
    pc.delete(&msg, DeletionScope::Devices(vec![phone.id]), false);
    pc.sync_to(&tablet);
    // El PC ya no participa.
    tablet.sync_to(&phone);
    assert!(phone.messages().is_empty());
    assert_eq!((pc.messages().len(), tablet.messages().len()), (1, 1));

    // La respuesta vuelve por el mismo camino.
    phone.sync_to(&tablet);
    tablet.sync_to(&pc);
    assert_eq!(pc.outcome_of(&phone), Some(DeletionOutcome::Deleted));
}

#[test]
fn an_order_may_arrive_before_its_message() {
    let (pc, phone) = (Device::new(), Device::new());
    pc.pair(&phone);
    let msg = pc.text("tarde");
    let original = msg.clone();
    pc.delete(&msg, DeletionScope::Devices(vec![phone.id]), false);
    phone.storage.receive_deletions(&pc.storage.deletion_log().unwrap()).unwrap();
    assert_eq!(
        phone.storage.insert_remote_message(&original).unwrap(),
        InsertOutcome::Inserted
    );
    assert!(phone.messages().is_empty());
    // El número no se salta: quien lee por secuencia sigue avanzando.
    let read = phone.storage.list_messages_by_origin_after(&pc.id, 0, 10).unwrap();
    assert_eq!((read.len(), read[0].is_deleted()), (1, true));
    assert_eq!(phone.storage.version_vector().unwrap(), BTreeMap::from([(pc.id, 1)]));
}

#[test]
fn a_mark_without_an_order_waits_for_the_original() {
    let (pc, phone, tablet) = (Device::new(), Device::new(), Device::new());
    let msg = pc.text("la tablet lo conserva");
    pc.sync_to(&phone);
    phone.delete(&msg, DeletionScope::Devices(vec![phone.id]), false);
    assert!(phone.storage.deletion_log().unwrap().is_empty(), "no hay nada que compartir");

    phone.sync_to(&tablet);
    assert!(tablet.messages().is_empty());
    assert_eq!(tablet.storage.missing_originals().unwrap(), [msg.msg_id]);
    assert_eq!(tablet.storage.insert_remote_message(&msg).unwrap(), InsertOutcome::Recovered);
    assert_eq!(tablet.messages(), std::slice::from_ref(&msg));
    assert!(tablet.storage.missing_originals().unwrap().is_empty());

    // Lo borrado a propósito no vuelve.
    assert_eq!(phone.storage.insert_remote_message(&msg).unwrap(), InsertOutcome::Duplicate);
    assert!(phone.messages().is_empty());
}

#[test]
fn a_remote_order_only_touches_received_files() {
    // El original de quien lo envió, aunque esté en la carpeta de recibidos.
    let (pc, phone) = (Device::new(), Device::new());
    pc.trust(&phone);
    phone.trust(&pc);
    let msg = pc.file();
    pc.has_blob("C:/Escritorio/foto.png", false);
    pc.sync_to(&phone);
    phone.has_blob("content://downloads/1", true);
    phone.delete(&msg, DeletionScope::Everywhere, true);
    phone.sync_to(&pc);
    pc.sync_to(&phone);
    assert!(pc.storage.file_tasks().unwrap().is_empty());
    assert_eq!(phone.outcome_of(&pc), Some(DeletionOutcome::KeptOwn));
    assert!(!phone.storage.deletion_statuses().unwrap()[0].needs_attention(), "es lo esperado");

    // El recibido queda encargado y sobrevive a un cierre de la app.
    let Device { dir, storage, id } = phone;
    drop(storage);
    let storage = Storage::open(&dir.path().join("chat.redb")).unwrap();
    let phone = Device { dir, storage, id };
    let task = phone.storage.file_tasks().unwrap().remove(0);
    assert_eq!((task.locator.as_str(), task.chosen_here), ("content://downloads/1", false));
    phone.storage.finish_file_task(&task, DeletionOutcome::FileDeleted).unwrap();
    assert!(phone.storage.file_tasks().unwrap().is_empty());
    assert!(phone.storage.received_files().unwrap().is_empty());
}

#[test]
fn files_without_proof_or_still_in_use_are_kept() {
    let (pc, phone) = (Device::new(), Device::new());
    pc.pair(&phone);
    // Recibido por una versión anterior: no consta.
    let old = pc.file();
    pc.sync_to(&phone);
    phone.has_blob("content://downloads/1", false);
    pc.delete(&old, DeletionScope::Devices(vec![phone.id]), true);
    pc.sync_to(&phone);
    phone.sync_to(&pc);
    assert_eq!(pc.outcome_of(&phone), Some(DeletionOutcome::KeptUntracked));
    let status = || pc.storage.deletion_statuses().unwrap().remove(0);
    assert!(status().needs_attention() && !status().is_pending());
    pc.storage.dismiss_deletion(&status().order.order_id).unwrap();
    assert!(!status().needs_attention());

    let (first, second) = (pc.file(), pc.file());
    pc.sync_to(&phone);
    phone.has_blob("content://downloads/2", true);
    std::thread::sleep(std::time::Duration::from_millis(3));
    pc.delete(&first, DeletionScope::Devices(vec![phone.id]), true);
    pc.sync_to(&phone);
    phone.sync_to(&pc);
    assert_eq!(pc.outcome_of(&phone), Some(DeletionOutcome::KeptShared));
    assert!(phone.storage.get_blob(&HASH).unwrap().is_some());

    std::thread::sleep(std::time::Duration::from_millis(3));
    pc.delete(&second, DeletionScope::Devices(vec![phone.id]), true);
    pc.sync_to(&phone);
    assert_eq!(phone.storage.file_tasks().unwrap()[0].locator, "content://downloads/2");
    assert_eq!(phone.messages().len(), 0);
}

#[test]
fn deleting_here_uses_the_received_copy_and_not_the_original() {
    let (pc, phone) = (Device::new(), Device::new());
    let sent = phone.file();
    phone.sync_to(&pc);
    pc.has_blob("C:/Recibidos/foto.png", true);
    let own = pc.file();
    pc.has_blob("C:/Escritorio/foto.png", false);
    let here = || DeletionScope::Devices(vec![pc.id]);
    pc.delete(&own, here(), false);
    pc.delete(&sent, here(), true);
    assert_eq!(pc.storage.file_tasks().unwrap()[0].locator, "C:/Recibidos/foto.png");
    assert!(pc.storage.deletion_log().unwrap().is_empty());
}

#[test]
fn a_revoked_device_gives_no_orders_and_nobody_answers_for_us() {
    let (pc, phone) = (Device::new(), Device::new());
    pc.pair(&phone);
    let msg = pc.text("mío");
    pc.sync_to(&phone);
    phone.delete(&msg, DeletionScope::Everywhere, false);
    let log = phone.storage.deletion_log().unwrap();
    pc.storage.revoke_peer(phone.id).unwrap();
    let (applied, changed) = pc.storage.receive_deletions(&log).unwrap();
    assert!(applied.is_empty() && !changed);
    assert_eq!(pc.messages().len(), 1);

    let (a, b) = (Device::new(), Device::new());
    a.pair(&b);
    let msg = a.text("hola");
    a.delete(&msg, DeletionScope::Devices(vec![b.id]), false);
    let mut log = a.storage.deletion_log().unwrap();
    log.results.push(core_storage::DeletionResult {
        order_id: log.orders[0].order_id,
        device_id: b.id,
        outcome: DeletionOutcome::FileFailed.code(),
        at_ms: now_unix_ms(),
    });
    b.storage.receive_deletions(&log).unwrap();
    let own = b.storage.deletion_log().unwrap().results;
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].outcome, DeletionOutcome::Deleted.code());
}

#[test]
fn waits_only_for_devices_that_can_answer() {
    let (pc, phone, later) = (Device::new(), Device::new(), Device::new());
    pc.trust(&phone);
    let msg = pc.text("x");
    pc.delete(&msg, DeletionScope::Everywhere, false);
    pc.storage
        .upsert_trusted_peer(&TrustedPeer {
            device_id: later.id,
            display_name: "Nuevo".into(),
            cert_sha256: [2; 32],
            cert_der: vec![2; 8],
            last_addr: None,
            paired_at_ms: now_unix_ms() + 1_000,
        })
        .unwrap();
    let devices = || pc.storage.deletion_statuses().unwrap()[0].devices.clone();
    assert_eq!(devices(), [(phone.id, None)]);
    pc.storage.revoke_peer(phone.id).unwrap();
    assert!(devices().is_empty());
}

#[test]
fn equal_knowledge_gives_equal_digests() {
    let (pc, phone) = (Device::new(), Device::new());
    pc.pair(&phone);
    let empty = DeletionLog::default().digest();
    assert_eq!(pc.storage.deletion_log().unwrap().digest(), empty);
    for n in 0..5 {
        let msg = pc.text(&format!("m{n}"));
        pc.delete(&msg, DeletionScope::Everywhere, false);
    }
    pc.sync_to(&phone);
    let digest = |d: &Device| d.storage.deletion_log().unwrap().digest();
    assert_ne!(digest(&pc), digest(&phone), "falta la respuesta del celular");
    phone.sync_to(&pc);
    assert_eq!(digest(&pc), digest(&phone));
    assert_ne!(digest(&pc), empty);
}

#[test]
fn unknown_outcomes_from_newer_versions_count_as_deleted() {
    assert_eq!(DeletionOutcome::from_code(200), DeletionOutcome::Deleted);
    for code in 0..11 {
        assert_eq!(DeletionOutcome::from_code(code).code(), code);
    }
}

#[test]
fn messages_with_the_same_file_deleted_together_leave_no_false_notice() {
    let (pc, phone) = (Device::new(), Device::new());
    pc.pair(&phone);
    let ids: Vec<_> = (0..2).map(|_| pc.file().msg_id).collect();
    pc.sync_to(&phone);
    phone.has_blob("C:/recibidos/foto.png", true);

    let issued = pc.storage.issue_deletions(&ids, DeletionScope::Everywhere, true, None).unwrap();
    assert_eq!(issued.len(), 2);
    assert!(issued.iter().all(|(_, a)| a.as_ref().unwrap().outcome == Some(DeletionOutcome::Deleted)));

    let log = pc.storage.deletion_log().unwrap();
    let (applied, _) = phone.storage.receive_deletions(&log).unwrap();
    let outcomes: Vec<_> = applied.iter().map(|a| a.outcome).collect();
    assert_eq!(outcomes, [Some(DeletionOutcome::Deleted), None]);
    assert_eq!(applied[1].unused_blob, Some(HASH));
    let tasks = phone.storage.file_tasks().unwrap();
    assert_eq!(tasks.len(), 1, "the file is deleted once");
    assert!(!tasks[0].chosen_here, "with the strict rules");
}

#[test]
fn a_file_still_used_by_a_message_that_stays_is_kept() {
    let (pc, phone) = (Device::new(), Device::new());
    pc.trust(&phone);
    let ids: Vec<_> = (0..3).map(|_| pc.file().msg_id).collect();
    pc.sync_to(&phone);
    phone.has_blob("C:/recibidos/foto.png", true);
    let me = DeletionScope::Devices(vec![phone.id]);
    let issued = phone.storage.issue_deletions(&ids[..2], me.clone(), true, None).unwrap();
    for (_, applied) in &issued {
        let applied = applied.as_ref().unwrap();
        assert_eq!((applied.outcome, applied.unused_blob), (Some(DeletionOutcome::KeptShared), None));
    }
    assert!(phone.storage.file_tasks().unwrap().is_empty());
    // Repetidos y ya borrados no cuentan.
    let again = [ids[0], ids[2], ids[2]];
    assert_eq!(phone.storage.issue_deletions(&again, me, true, None).unwrap().len(), 1);
    assert_eq!(phone.storage.file_tasks().unwrap().len(), 1);
}

#[test]
fn a_batch_has_limits() {
    let pc = Device::new();
    let ids: Vec<_> = (0..2).map(|n| pc.text(&n.to_string()).msg_id).collect();
    let chosen = Some("C:/recibidos/foto.png".to_string());
    assert!(pc.storage.issue_deletions(&ids, DeletionScope::Everywhere, true, chosen).is_err());
    let many = vec![[1; 16]; core_storage::MAX_DELETIONS_AT_ONCE + 1];
    assert!(pc.storage.issue_deletions(&many, DeletionScope::Everywhere, false, None).is_err());
    assert_eq!(pc.messages().len(), 2);
}

#[test]
fn dismissing_all_keeps_the_ones_that_wait() {
    let (pc, phone) = (Device::new(), Device::new());
    pc.pair(&phone);
    let ids: Vec<_> = (0..3).map(|_| pc.file().msg_id).collect();
    pc.sync_to(&phone);
    phone.has_blob("C:/recibidos/foto.png", true);
    // El tercero sigue usando el archivo, así que los dos primeros dejan aviso.
    pc.storage.issue_deletions(&ids[..2], DeletionScope::Everywhere, true, None).unwrap();
    pc.sync_to(&phone);
    phone.sync_to(&pc);
    let waiting = pc.text("pendiente");
    pc.delete(&waiting, DeletionScope::Everywhere, false);
    let listed = || {
        let all = pc.storage.deletion_statuses().unwrap();
        all.iter().filter(|s| s.needs_attention()).count()
    };
    assert_eq!(listed(), 3);
    assert_eq!(pc.storage.dismiss_answered_deletions().unwrap(), 2);
    assert_eq!(listed(), 1);
}
