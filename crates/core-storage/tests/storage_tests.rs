use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::PathBuf;
use std::time::Duration;

use core_storage::{
    check_free_space, cleanup_stale_part_files, compute_file_tail_blake3, compute_tail_blake3,
    create_unique_verified_file, decode_postcard_exact, device_id_from_hex, device_id_to_hex,
    encode_postcard, hash_file, hash_reader, msg_id_from_uuid_string, msg_id_to_uuid_string,
    now_unix_ms, part_file_name, publish_staging_to_dir, publish_staging_via_copy_to_dir,
    sanitize_display_name, sanitize_filename, sanitize_mime_type, uuidv7_timestamp_ms,
    verify_contained_target, verify_tail_blake3, write_chunk_and_sync, AttachmentMeta, BlobState,
    DeviceId, InsertOutcome, LocalBlobEntry, MessageBody, MessageRecord, Storage, StorageError,
    TrustedPeer, CHUNK_SIZE_BYTES, DB_SCHEMA_VERSION, MAX_CAPTION_BYTES, MAX_CERT_DER_BYTES,
    MAX_DELTA_BATCH_BYTES, MAX_DELTA_BATCH_COUNT, MAX_DISPLAY_NAME_BYTES, MAX_FILENAME_BYTES,
    MAX_FILE_SIZE_BYTES, MAX_TEXT_MESSAGE_BYTES, MAX_TRUSTED_PEERS, STAGING_DISK_MARGIN_BYTES,
};
use redb::{Database, TableDefinition};
use tempfile::TempDir;

fn open_temp_storage() -> (TempDir, Storage) {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("local_chat.redb");
    let storage = Storage::open(&db_path).expect("open storage");
    (dir, storage)
}

fn make_device_id(seed: u8) -> DeviceId {
    let mut id = [seed; 16];
    id[6] = (id[6] & 0x0f) | 0x40;
    id[8] = (id[8] & 0x3f) | 0x80;
    id
}

fn make_uuid_v7_bytes(ts_ms: u64, tail_seed: u8) -> [u8; 16] {
    let ts_bytes = ts_ms.to_be_bytes();
    let mut id = [tail_seed; 16];
    id[0..6].copy_from_slice(&ts_bytes[2..8]);
    id[6] = (id[6] & 0x0f) | 0x70;
    id[8] = (id[8] & 0x3f) | 0x80;
    id
}

fn make_peer(seed: u8, name: &str) -> TrustedPeer {
    TrustedPeer {
        device_id: make_device_id(seed),
        display_name: name.to_string(),
        cert_sha256: [seed; 32],
        cert_der: vec![seed; 64],
        last_addr: Some(format!("192.168.1.{seed}:41720")),
        paired_at_ms: 1_700_000_000_000,
    }
}

#[test]
fn schema_version_persisted_and_mismatch_rejected() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("nested").join("local_chat.redb");

    {
        let storage = Storage::open(&db_path).unwrap();
        let id = storage.get_or_init_identity("Mi PC").unwrap();
        assert_eq!(id.display_name, "Mi PC");
    }

    // Reabrir con misma versión funciona.
    {
        let _storage = Storage::open(&db_path).unwrap();
    }

    // Alterar db_schema_version a 99 directamente en redb.
    {
        let raw_db = Database::open(&db_path).unwrap();
        let w = raw_db.begin_write().unwrap();
        {
            const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
            let mut meta = w.open_table(META).unwrap();
            meta.insert("db_schema_version", 99u32.to_le_bytes().as_slice())
                .unwrap();
        }
        w.commit().unwrap();
    }

    let err = match Storage::open(&db_path) {
        Ok(_) => panic!("expected SchemaMismatch"),
        Err(e) => e,
    };
    assert!(
        matches!(
            err,
            StorageError::SchemaMismatch {
                found: 99,
                expected: DB_SCHEMA_VERSION
            }
        ),
        "unexpected error: {err:?}"
    );
}

#[test]
fn identity_init_credentials_persistence_and_redacted_debug() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("id.redb");

    let first_id = {
        let storage = Storage::open(&db_path).unwrap();
        let ident = storage.get_or_init_identity("  PC\u{202E} Oficina\n  ").unwrap();
        // UUIDv4 bits
        assert_eq!(ident.device_id[6] >> 4, 4);
        assert_eq!(ident.device_id[8] >> 6, 0b10);
        assert_eq!(ident.display_name, "PC Oficina");
        assert!(ident.identity_key_pkcs8.is_none());
        assert!(ident.identity_cert_der.is_none());

        // Hex roundtrip
        let hex_id = device_id_to_hex(&ident.device_id);
        assert_eq!(hex_id.len(), 32);
        assert_eq!(device_id_from_hex(&hex_id).unwrap(), ident.device_id);

        // Guardar credenciales
        let secret_key = b"SUPER_SECRET_PKCS8_BYTES_DO_NOT_LOG";
        let cert_der = vec![0x30u8; 128];
        storage
            .store_identity_credentials(secret_key, &cert_der)
            .unwrap();

        // Rechazar certificado > MAX_CERT_DER_BYTES
        let big_cert = vec![0x30u8; MAX_CERT_DER_BYTES + 1];
        assert!(matches!(
            storage.store_identity_credentials(secret_key, &big_cert),
            Err(StorageError::LimitExceeded("cert_der"))
        ));

        let loaded = storage.get_or_init_identity("Otro Nombre").unwrap();
        assert_eq!(loaded.device_id, ident.device_id);
        assert_eq!(loaded.display_name, "PC Oficina"); // mantiene nombre persistido
        assert_eq!(loaded.identity_key_pkcs8.as_deref(), Some(&secret_key[..]));
        assert_eq!(loaded.identity_cert_der.as_deref(), Some(cert_der.as_slice()));

        // Debug nunca expone la clave privada
        let debug_str = format!("{loaded:?}");
        assert!(!debug_str.contains("SUPER_SECRET"));
        assert!(debug_str.contains("redacted"));

        let updated = storage.set_display_name("   ").unwrap();
        assert_eq!(updated, "Dispositivo");

        ident.device_id
    };

    let reopened = Storage::open(&db_path).unwrap();
    let ident2 = reopened.get_or_init_identity("Ignorado").unwrap();
    assert_eq!(ident2.device_id, first_id);
    assert_eq!(ident2.display_name, "Dispositivo");
    assert!(ident2.identity_key_pkcs8.is_some());
}

#[test]
fn append_only_local_messages_uuidv7_ordering_and_pagination() {
    let (_dir, storage) = open_temp_storage();
    let ident = storage.get_or_init_identity("PC").unwrap();

    let mut inserted = Vec::new();
    for i in 1..=210usize {
        let rec = storage
            .insert_local_message(MessageBody::Text {
                content: format!("mensaje #{i}"),
            })
            .unwrap();
        assert_eq!(rec.origin_device, ident.device_id);
        assert_eq!(rec.origin_seq, i as u64);
        // Verificar bits de UUIDv7 RFC 9562
        assert_eq!(rec.msg_id[6] >> 4, 7);
        assert_eq!(rec.msg_id[8] >> 6, 0b10);
        // El orden (msg_id) puede adelantarse unos ms sobre la fecha visible en ráfagas.
        assert!(uuidv7_timestamp_ms(&rec.msg_id) >= rec.created_at_ms);

        // Verificar roundtrip UUIDv7 string
        let uuid_str = msg_id_to_uuid_string(&rec.msg_id);
        assert_eq!(msg_id_from_uuid_string(&uuid_str).unwrap(), rec.msg_id);

        if let Some(prev) = inserted.last() {
            let prev: &MessageRecord = prev;
            assert!(
                rec.msg_id > prev.msg_id,
                "UUIDv7 must be strictly monotonic"
            );
        }
        inserted.push(rec);
    }

    // Clamp superior: limit = 500 -> máximo 200
    let top200 = storage.list_messages(None, 500).unwrap();
    assert_eq!(top200.len(), 200);
    assert_eq!(top200[0].origin_seq, 11);
    assert_eq!(top200[199].origin_seq, 210);

    // Clamp inferior: limit = 0 -> mínimo 1
    let only_one = storage.list_messages(None, 0).unwrap();
    assert_eq!(only_one.len(), 1);
    assert_eq!(only_one[0].origin_seq, 210);

    // Paginación completa hacia atrás con before_msg_id exclusivo
    let mut collected = Vec::new();
    let mut cursor: Option<[u8; 16]> = None;
    loop {
        let page = storage.list_messages(cursor, 25).unwrap();
        if page.is_empty() {
            break;
        }
        // Cada página viene en orden ascendente
        for pair in page.windows(2) {
            assert!(pair[0].msg_id < pair[1].msg_id);
        }
        cursor = Some(page[0].msg_id);
        collected.splice(0..0, page);
    }
    assert_eq!(collected.len(), 210);
    assert_eq!(collected, inserted);

    // before_msg_id inexistente -> lista vacía
    let missing = storage.list_messages(Some([0xAB; 16]), 50).unwrap();
    assert!(missing.is_empty());

    // Lookups por msg_id y (origin, seq)
    let m42 = storage
        .get_message_by_origin(ident.device_id, 42)
        .unwrap()
        .unwrap();
    assert_eq!(m42, inserted[41]);
    assert_eq!(storage.get_message(&m42.msg_id).unwrap(), Some(m42));
}

#[test]
fn future_remote_clock_keeps_order_without_changing_local_dates() {
    let (_dir, storage) = open_temp_storage();
    let remote_id = make_device_id(0x22);
    // Reloj remoto adelantado 4 años.
    let future_ms = now_unix_ms() + 4 * 365 * 24 * 3_600_000;

    let remote_msg = MessageRecord {
        msg_id: make_uuid_v7_bytes(future_ms, 0xFF),
        origin_device: remote_id,
        origin_seq: 1,
        created_at_ms: future_ms,
        body: MessageBody::Text {
            content: "desde el futuro".into(),
        },
    };
    assert_eq!(
        storage.insert_remote_message(&remote_msg).unwrap(),
        InsertOutcome::Inserted
    );

    let local_reply = storage
        .insert_local_message(MessageBody::Text {
            content: "respuesta local".into(),
        })
        .unwrap();

    // La respuesta queda ordenada después, pero con la fecha real de este equipo.
    assert!(local_reply.msg_id > remote_msg.msg_id);
    assert!(local_reply.created_at_ms.abs_diff(now_unix_ms()) < 60_000);

    let ordered = storage.list_messages(None, 10).unwrap();
    assert_eq!(ordered.len(), 2);
    assert_eq!(ordered[0].msg_id, remote_msg.msg_id);
    assert_eq!(ordered[1].msg_id, local_reply.msg_id);
}

#[test]
fn absurd_remote_clock_does_not_saturate_local_ids() {
    let (_dir, storage) = open_temp_storage();
    let absurd = MessageRecord {
        msg_id: make_uuid_v7_bytes((1u64 << 48) - 1, 0xFF),
        origin_device: make_device_id(0x33),
        origin_seq: 1,
        created_at_ms: u64::MAX,
        body: MessageBody::Text {
            content: "año 10889".into(),
        },
    };
    assert_eq!(
        storage.insert_remote_message(&absurd).unwrap(),
        InsertOutcome::Inserted
    );

    let first = storage
        .insert_local_message(MessageBody::Text { content: "a".into() })
        .unwrap();
    let second = storage
        .insert_local_message(MessageBody::Text { content: "b".into() })
        .unwrap();
    assert!(uuidv7_timestamp_ms(&first.msg_id).abs_diff(now_unix_ms()) < 60_000);
    assert!(second.msg_id > first.msg_id);
}

#[test]
fn remote_message_gap_duplicate_conflict_limits_and_resanitization() {
    let (_dir, storage) = open_temp_storage();
    let origin = make_device_id(0x33);

    // seq == 0 rechazado
    let zero_rec = MessageRecord {
        msg_id: make_uuid_v7_bytes(1_700_000_000_000, 1),
        origin_device: origin,
        origin_seq: 0,
        created_at_ms: 1_700_000_000_000,
        body: MessageBody::Text {
            content: "invalid".into(),
        },
    };
    assert!(matches!(
        storage.insert_remote_message(&zero_rec),
        Err(StorageError::InvalidInput(_))
    ));

    // Gap: llega seq 2 antes que seq 1
    let rec2 = MessageRecord {
        msg_id: make_uuid_v7_bytes(1_700_000_000_002, 2),
        origin_device: origin,
        origin_seq: 2,
        created_at_ms: 1_700_000_000_002,
        body: MessageBody::Text {
            content: "segundo".into(),
        },
    };
    assert_eq!(
        storage.insert_remote_message(&rec2).unwrap(),
        InsertOutcome::GapDetected { expected_seq: 1 }
    );
    assert!(storage.version_vector().unwrap().is_empty());

    // Llega seq 1 -> Inserted
    let rec1 = MessageRecord {
        msg_id: make_uuid_v7_bytes(1_700_000_000_001, 1),
        origin_device: origin,
        origin_seq: 1,
        created_at_ms: 1_700_000_000_001,
        body: MessageBody::Text {
            content: "primero".into(),
        },
    };
    assert_eq!(
        storage.insert_remote_message(&rec1).unwrap(),
        InsertOutcome::Inserted
    );
    assert_eq!(storage.version_vector().unwrap().get(&origin), Some(&1));

    // Duplicado exacto -> Duplicate
    assert_eq!(
        storage.insert_remote_message(&rec1).unwrap(),
        InsertOutcome::Duplicate
    );

    // Conflicto: mismo (origin, 1) pero distinto contenido -> SequenceConflict
    let tampered = MessageRecord {
        body: MessageBody::Text {
            content: "alterado".into(),
        },
        ..rec1.clone()
    };
    assert!(matches!(
        storage.insert_remote_message(&tampered),
        Err(StorageError::SequenceConflict { origin: o, seq: 1 }) if o == origin
    ));

    // Conflicto: mismo (origin, 1) pero distinto msg_id -> SequenceConflict
    let tampered_id = MessageRecord {
        msg_id: make_uuid_v7_bytes(1_700_000_000_099, 9),
        ..rec1.clone()
    };
    assert!(matches!(
        storage.insert_remote_message(&tampered_id),
        Err(StorageError::SequenceConflict { origin: o, seq: 1 }) if o == origin
    ));

    // Ahora llega seq 2 -> Inserted
    assert_eq!(
        storage.insert_remote_message(&rec2).unwrap(),
        InsertOutcome::Inserted
    );

    // Adjunto remoto con sanitized_name malicioso -> el receptor SIEMPRE re-sanea original_name
    let hash = [0xABu8; 32];
    let malicious_att = MessageRecord {
        msg_id: make_uuid_v7_bytes(1_700_000_000_003, 3),
        origin_device: origin,
        origin_seq: 3,
        created_at_ms: 1_700_000_000_003,
        body: MessageBody::Attachment(AttachmentMeta {
            original_name: "../../CON\u{202E}.txt".into(),
            sanitized_name: "../../evil.exe".into(), // NO debe confiarse en este campo
            size_bytes: 1234,
            mime_type: "text/html; <script>".into(),
            blake3: hash,
            caption: Some("   ".into()),
        }),
    };
    assert_eq!(
        storage.insert_remote_message(&malicious_att).unwrap(),
        InsertOutcome::Inserted
    );
    // Re-enviar el mismo registro remoto vuelve a ser Duplicate de forma determinista
    assert_eq!(
        storage.insert_remote_message(&malicious_att).unwrap(),
        InsertOutcome::Duplicate
    );
    let stored_att = storage.find_attachment_by_blake3(&hash).unwrap().unwrap();
    assert_eq!(stored_att.sanitized_name, "_CON.txt");
    assert_eq!(stored_att.mime_type, "text/plain");
    assert_eq!(stored_att.caption, None);

    // Límites de texto, archivo, caption y caracteres de control
    assert!(matches!(
        storage.insert_local_message(MessageBody::Text {
            content: "   \n\t ".into(),
        }),
        Err(StorageError::InvalidInput(_))
    ));
    assert!(matches!(
        storage.insert_local_message(MessageBody::Text {
            content: "a".repeat(MAX_TEXT_MESSAGE_BYTES + 1),
        }),
        Err(StorageError::LimitExceeded("text_message"))
    ));
    let oversized_file = MessageRecord {
        msg_id: make_uuid_v7_bytes(1_700_000_000_004, 4),
        origin_device: origin,
        origin_seq: 4,
        created_at_ms: 1_700_000_000_004,
        body: MessageBody::Attachment(AttachmentMeta {
            original_name: "huge.bin".into(),
            sanitized_name: "huge.bin".into(),
            size_bytes: MAX_FILE_SIZE_BYTES + 1,
            mime_type: "application/octet-stream".into(),
            blake3: [1u8; 32],
            caption: None,
        }),
    };
    assert!(matches!(
        storage.insert_remote_message(&oversized_file),
        Err(StorageError::LimitExceeded("file_size"))
    ));

    let oversized_caption = MessageRecord {
        body: MessageBody::Attachment(AttachmentMeta {
            original_name: "ok.bin".into(),
            sanitized_name: "ok.bin".into(),
            size_bytes: 10,
            mime_type: "application/octet-stream".into(),
            blake3: [2u8; 32],
            caption: Some("c".repeat(MAX_CAPTION_BYTES + 1)),
        }),
        ..oversized_file.clone()
    };
    assert!(matches!(
        storage.insert_remote_message(&oversized_caption),
        Err(StorageError::LimitExceeded("caption"))
    ));

    let nul_orig_name = MessageRecord {
        body: MessageBody::Attachment(AttachmentMeta {
            original_name: "bad\0name.txt".into(),
            sanitized_name: "badname.txt".into(),
            size_bytes: 10,
            mime_type: "text/plain".into(),
            blake3: [3u8; 32],
            caption: None,
        }),
        ..oversized_file
    };
    assert!(matches!(
        storage.insert_remote_message(&nul_orig_name),
        Err(StorageError::InvalidInput(_))
    ));
}

#[test]
fn delta_after_respects_byte_budget_count_and_u64_max() {
    let (_dir, storage) = open_temp_storage();
    let ident = storage.get_or_init_identity("NodoA").unwrap();

    // Insertar 20 mensajes de 64 KiB cada uno (~1.28 MiB > MAX_DELTA_BATCH_BYTES)
    let payload_64k = "x".repeat(MAX_TEXT_MESSAGE_BYTES);
    for _ in 0..20 {
        storage
            .insert_local_message(MessageBody::Text {
                content: payload_64k.clone(),
            })
            .unwrap();
    }

    let mut remote_vv = BTreeMap::new();
    let (batch1, has_more1) = storage
        .delta_after(&remote_vv, MAX_DELTA_BATCH_BYTES, MAX_DELTA_BATCH_COUNT)
        .unwrap();
    assert!(has_more1, "20 x 64 KiB must split across multiple batches");
    assert!(!batch1.is_empty() && batch1.len() < 20);
    let batch1_bytes: usize = batch1
        .iter()
        .map(|r| encode_postcard(r).unwrap().len())
        .sum();
    assert!(
        batch1_bytes <= MAX_DELTA_BATCH_BYTES,
        "batch1_bytes={batch1_bytes} exceeded {MAX_DELTA_BATCH_BYTES}"
    );
    // Orden ascendente de origin_seq
    for (idx, rec) in batch1.iter().enumerate() {
        assert_eq!(rec.origin_seq, (idx + 1) as u64);
    }

    let last_seq = batch1.last().unwrap().origin_seq;
    remote_vv.insert(ident.device_id, last_seq);

    let (batch2, has_more2) = storage
        .delta_after(&remote_vv, MAX_DELTA_BATCH_BYTES, MAX_DELTA_BATCH_COUNT)
        .unwrap();
    assert!(!has_more2);
    assert_eq!(batch1.len() + batch2.len(), 20);
    assert_eq!(batch2.first().unwrap().origin_seq, last_seq + 1);
    assert_eq!(batch2.last().unwrap().origin_seq, 20);

    // Límite por max_count exacto vs excedido
    let (exact5, more_after_5) = storage
        .delta_after(&BTreeMap::new(), usize::MAX, 5)
        .unwrap();
    assert_eq!(exact5.len(), 5);
    assert!(more_after_5);

    let (exact20, more_after_20) = storage
        .delta_after(&BTreeMap::new(), usize::MAX, 20)
        .unwrap();
    assert_eq!(exact20.len(), 20);
    assert!(!more_after_20);

    // checked_add(1) ante u64::MAX sin pánico ni desbordamiento
    let mut max_vv = BTreeMap::new();
    max_vv.insert(ident.device_id, u64::MAX);
    let (empty_batch, more_max) = storage
        .delta_after(&max_vv, MAX_DELTA_BATCH_BYTES, MAX_DELTA_BATCH_COUNT)
        .unwrap();
    assert!(empty_batch.is_empty());
    assert!(!more_max);

    // Presupuesto demasiado pequeño incluso para 1 registro -> LimitExceeded (evita bucle infinito)
    assert!(matches!(
        storage.delta_after(&BTreeMap::new(), 16, 64),
        Err(StorageError::LimitExceeded("delta_max_bytes"))
    ));
}

#[test]
fn trusted_peers_limit_update_last_addr_and_revocation() {
    let (_dir, storage) = open_temp_storage();

    // Insertar hasta MAX_TRUSTED_PEERS (4)
    for i in 1..=(MAX_TRUSTED_PEERS as u8) {
        let peer = make_peer(i, &format!("Equipo {i}"));
        storage.upsert_trusted_peer(&peer).unwrap();
    }
    assert_eq!(storage.trusted_peers().unwrap().len(), MAX_TRUSTED_PEERS);

    // Actualizar un par existente cuando len == MAX_TRUSTED_PEERS debe permitirse
    let mut updated_p1 = make_peer(1, "Equipo 1 Renombrado");
    updated_p1.last_addr = Some("192.168.1.99:41720".into());
    storage.upsert_trusted_peer(&updated_p1).unwrap();
    assert_eq!(
        storage
            .get_trusted_peer(updated_p1.device_id)
            .unwrap()
            .unwrap()
            .display_name,
        "Equipo 1 Renombrado"
    );

    // Insertar un 5to par nuevo debe devolver TrustedPeersFull
    let extra_peer = make_peer(99, "Quinto");
    assert!(matches!(
        storage.upsert_trusted_peer(&extra_peer),
        Err(StorageError::TrustedPeersFull)
    ));

    // update_peer_last_addr existente e inexistente
    storage
        .update_peer_last_addr(updated_p1.device_id, "10.0.0.5:41720")
        .unwrap();
    assert_eq!(
        storage
            .get_trusted_peer(updated_p1.device_id)
            .unwrap()
            .unwrap()
            .last_addr
            .as_deref(),
        Some("10.0.0.5:41720")
    );
    assert!(matches!(
        storage.update_peer_last_addr(extra_peer.device_id, "10.0.0.6:41720"),
        Err(StorageError::NotFound)
    ));

    // Insertar un mensaje histórico del par 1 antes de revocarlo
    let hist_msg = MessageRecord {
        msg_id: make_uuid_v7_bytes(1_700_000_000_010, 1),
        origin_device: updated_p1.device_id,
        origin_seq: 1,
        created_at_ms: 1_700_000_000_010,
        body: MessageBody::Text {
            content: "mensaje previo a revocación".into(),
        },
    };
    assert_eq!(
        storage.insert_remote_message(&hist_msg).unwrap(),
        InsertOutcome::Inserted
    );

    // Revocar par 1: sale de trusted_peers, entra a revoked_peers, conserva historial y version_vector
    storage.revoke_peer(updated_p1.device_id).unwrap();
    assert!(storage.is_revoked(updated_p1.device_id).unwrap());
    assert!(storage.revoked_peers().unwrap().contains(&updated_p1.device_id));
    assert!(storage
        .get_trusted_peer(updated_p1.device_id)
        .unwrap()
        .is_none());
    assert_eq!(storage.trusted_peers().unwrap().len(), MAX_TRUSTED_PEERS - 1);
    assert_eq!(
        storage.version_vector().unwrap().get(&updated_p1.device_id),
        Some(&1)
    );
    assert_eq!(
        storage.get_message(&hist_msg.msg_id).unwrap(),
        Some(hist_msg)
    );

    // No se puede volver a confiar un device_id revocado
    assert!(matches!(
        storage.upsert_trusted_peer(&updated_p1),
        Err(StorageError::InvalidInput(_))
    ));

    // Reemparejar a propósito levanta la revocación en una sola operación
    // (se comprueba en `repairing_lifts_revocation_atomically`).

    // Nuevo mensaje originado en par revocado (p.ej. reenvío transitivo) -> OriginRevoked
    let post_revoke = MessageRecord {
        msg_id: make_uuid_v7_bytes(1_700_000_000_020, 2),
        origin_device: updated_p1.device_id,
        origin_seq: 2,
        created_at_ms: 1_700_000_000_020,
        body: MessageBody::Text {
            content: "reenvío no autorizado".into(),
        },
    };
    assert_eq!(
        storage.insert_remote_message(&post_revoke).unwrap(),
        InsertOutcome::OriginRevoked
    );
    assert_eq!(
        storage.version_vector().unwrap().get(&updated_p1.device_id),
        Some(&1)
    );
    assert!(storage.get_message(&post_revoke.msg_id).unwrap().is_none());
}

#[test]
fn blobs_crud_partial_listing_and_validation() {
    let (_dir, storage) = open_temp_storage();

    let h1 = [0x11u8; 32];
    let h2 = [0x22u8; 32];
    let h3 = [0x33u8; 32];

    let e1 = LocalBlobEntry {
        blake3: h1,
        size_bytes: 1000,
        local_locator: String::new(),
        state: BlobState::Partial {
            staging_file: part_file_name(&h1),
            received_bytes: 512,
        },
        updated_at_ms: 100,
    };
    let e2 = LocalBlobEntry {
        blake3: h2,
        size_bytes: 2048,
        local_locator: r"C:\Users\Test\Documents\Transferencia local\a.bin".into(),
        state: BlobState::Available,
        updated_at_ms: 200,
    };
    let e3 = LocalBlobEntry {
        blake3: h3,
        size_bytes: 4096,
        local_locator: String::new(),
        state: BlobState::UnavailableAtSource,
        updated_at_ms: 300,
    };

    storage.upsert_blob(&e1).unwrap();
    storage.upsert_blob(&e2).unwrap();
    storage.upsert_blob(&e3).unwrap();

    assert_eq!(storage.get_blob(&h1).unwrap(), Some(e1.clone()));
    assert_eq!(storage.list_partial_blobs().unwrap(), vec![e1]);
    assert_eq!(storage.list_blobs().unwrap().len(), 3);
    assert!(storage.delete_blob(&h3).unwrap());
    assert!(!storage.delete_blob(&h3).unwrap());
    assert!(storage.get_blob(&h3).unwrap().is_none());

    // Validaciones de seguridad en upsert_blob
    let bad_part_path = LocalBlobEntry {
        blake3: [0x44; 32],
        size_bytes: 100,
        local_locator: String::new(),
        state: BlobState::Partial {
            staging_file: "../escape.part".into(),
            received_bytes: 10,
        },
        updated_at_ms: 1,
    };
    assert!(matches!(
        storage.upsert_blob(&bad_part_path),
        Err(StorageError::PathEscape)
    ));

    let bad_received = LocalBlobEntry {
        blake3: [0x55; 32],
        size_bytes: 100,
        local_locator: String::new(),
        state: BlobState::Partial {
            staging_file: "ok.part".into(),
            received_bytes: 101,
        },
        updated_at_ms: 1,
    };
    assert!(matches!(
        storage.upsert_blob(&bad_received),
        Err(StorageError::InvalidInput(_))
    ));
}

#[test]
fn postcard_exact_decoder_rejects_trailing_bytes() {
    let peer = make_peer(7, "Tablet");
    let mut bytes = encode_postcard(&peer).unwrap();
    let decoded: TrustedPeer = decode_postcard_exact(&bytes).unwrap();
    assert_eq!(decoded, peer);

    bytes.push(0x00);
    assert!(matches!(
        decode_postcard_exact::<TrustedPeer>(&bytes),
        Err(StorageError::Codec(_))
    ));
}

#[test]
fn sanitizer_filename_all_edge_cases() {
    let hash = [
        0xde, 0xad, 0xbe, 0xef, 0x01, 0x02, 0x03, 0x04, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    // Path traversal POSIX y Windows
    assert_eq!(sanitize_filename("../../script.exe", &hash), "script.exe");
    assert_eq!(
        sanitize_filename(r"..\..\Windows\System32\cmd.exe", &hash),
        "cmd.exe"
    );
    assert_eq!(sanitize_filename("/etc/passwd", &hash), "passwd");
    assert_eq!(sanitize_filename("dir/sub/", &hash), "sub");
    assert_eq!(sanitize_filename("../../", &hash), "archivo_deadbeef");
    assert_eq!(sanitize_filename("..", &hash), "archivo_deadbeef");
    assert_eq!(sanitize_filename(".", &hash), "archivo_deadbeef");
    assert_eq!(sanitize_filename("   ...  ", &hash), "archivo_deadbeef");
    assert_eq!(sanitize_filename("", &hash), "archivo_deadbeef");
    assert_eq!(sanitize_filename("///\\\\\\", &hash), "archivo_deadbeef");

    // Nombres reservados Windows (todas las variantes + mayúsculas/minúsculas + extensiones múltiples)
    assert_eq!(sanitize_filename("CON.txt", &hash), "_CON.txt");
    assert_eq!(sanitize_filename("con", &hash), "_con");
    assert_eq!(sanitize_filename("CONIN$", &hash), "_CONIN$");
    assert_eq!(sanitize_filename("conin$.log", &hash), "_conin$.log");
    assert_eq!(sanitize_filename("CONOUT$", &hash), "_CONOUT$");
    assert_eq!(sanitize_filename("PRN.pdf", &hash), "_PRN.pdf");
    assert_eq!(sanitize_filename("AUX.bin", &hash), "_AUX.bin");
    assert_eq!(sanitize_filename("NUL", &hash), "_NUL");
    assert_eq!(sanitize_filename("COM1.txt", &hash), "_COM1.txt");
    assert_eq!(sanitize_filename("com9", &hash), "_com9");
    assert_eq!(sanitize_filename("LPT1.doc", &hash), "_LPT1.doc");
    assert_eq!(sanitize_filename("lpt9.tar.gz", &hash), "_lpt9.tar.gz");
    assert_eq!(sanitize_filename("CON .txt", &hash), "_CON.txt");

    // \0, controles ASCII, bidi Unicode y prohibidos Windows
    assert_eq!(sanitize_filename("hola\0mundo.txt", &hash), "holamundo.txt");
    assert_eq!(
        sanitize_filename("a\x01\x1F\x7Fb.txt", &hash),
        "ab.txt"
    );
    assert_eq!(
        sanitize_filename("factura_\u{202E}fdp.exe", &hash),
        "factura_fdp.exe"
    );
    assert_eq!(
        sanitize_filename("test\u{202A}\u{202B}\u{202C}\u{202D}\u{2066}\u{2067}\u{2068}\u{2069}.txt", &hash),
        "test.txt"
    );
    assert_eq!(
        sanitize_filename("a<b>c:d\"e|f?g*h.txt", &hash),
        "abcdefgh.txt"
    );
    assert_eq!(sanitize_filename("\0\0\x07", &hash), "archivo_deadbeef");

    // Puntos iniciales/finales y extensiones compuestas
    assert_eq!(sanitize_filename(".env", &hash), "env");
    assert_eq!(sanitize_filename("backup.tar.gz", &hash), "backup.tar.gz");
    assert_eq!(sanitize_filename("foto.jpg...", &hash), "foto.jpg");

    // Extensión de 32 bytes exactos vs 33 bytes (se integra al stem)
    let ext32 = format!("a.{}", "e".repeat(31)); // ".eee..." = 32B
    assert_eq!(sanitize_filename(&ext32, &hash), ext32);
    let long_ext_input = format!("{}.{}", "s".repeat(190), "e".repeat(32)); // ext=33B > 32B -> sin ext, trunca a 200B
    let long_ext_res = sanitize_filename(&long_ext_input, &hash);
    assert_eq!(long_ext_res.len(), MAX_FILENAME_BYTES);
    assert!(!long_ext_res.ends_with('.'));

    // Truncado UTF-8 a 200 bytes preservando extensión y sin punto colgante
    let hanging_dot = format!("{}.tar.gz", "a".repeat(196)); // stem=196+".tar", max_stem=197 -> "a"*196+"." -> recorta punto
    let hanging_res = sanitize_filename(&hanging_dot, &hash);
    assert!(hanging_res.len() <= MAX_FILENAME_BYTES);
    assert_eq!(hanging_res, format!("{}.gz", "a".repeat(196)));

    // Caracteres multibyte UTF-8 (emoji 4 bytes) <= 255B entrada, truncado a <= 200B salida
    let emoji_name = format!("{}.jpeg", "🦀".repeat(55)); // 220 + 5 = 225B <= 255B
    let emoji_res = sanitize_filename(&emoji_name, &hash);
    assert!(emoji_res.len() <= MAX_FILENAME_BYTES);
    assert!(emoji_res.ends_with(".jpeg"));
    assert_eq!(emoji_res, format!("{}.jpeg", "🦀".repeat(48))); // 48*4 + 5 = 197B

    // Entrada > 255 bytes con multibyte en frontera 255
    let huge_utf8 = "ñ".repeat(200); // 400B -> trunca entrada a 254B (127 'ñ'), luego salida a 200B (100 'ñ')
    let huge_res = sanitize_filename(&huge_utf8, &hash);
    assert_eq!(huge_res.len(), 200);
    assert_eq!(huge_res, "ñ".repeat(100));
}

#[test]
fn sanitizer_display_name_and_mime_type() {
    assert_eq!(sanitize_display_name("  Mi\u{202E} Celular\n "), "Mi Celular");
    assert_eq!(sanitize_display_name("   \0\t  "), "Dispositivo");
    let long_name = "é".repeat(50); // 100 bytes
    let truncated = sanitize_display_name(&long_name);
    assert!(truncated.len() <= MAX_DISPLAY_NAME_BYTES);
    assert_eq!(truncated, "é".repeat(32));

    // MIME type
    assert_eq!(sanitize_mime_type(None, "foto.png"), "image/png");
    assert_eq!(
        sanitize_mime_type(None, "archivo.desconocida_xyz"),
        "application/octet-stream"
    );
    assert_eq!(sanitize_mime_type(Some("Image/JPEG"), "x"), "image/jpeg");
    assert_eq!(
        sanitize_mime_type(Some("application/vnd.ms-excel+xml"), "x"),
        "application/vnd.ms-excel+xml"
    );
    assert_eq!(
        sanitize_mime_type(Some("text/html; charset=utf-8"), "a.html"),
        "application/octet-stream"
    );
    assert_eq!(
        sanitize_mime_type(Some("invalid/type/extra"), "a.txt"),
        "application/octet-stream"
    );
    assert_eq!(
        sanitize_mime_type(Some("-bad/sub"), "a.txt"),
        "application/octet-stream"
    );
    let too_long_mime = format!("{}/{}", "a".repeat(64), "b".repeat(10));
    assert_eq!(
        sanitize_mime_type(Some(&too_long_mime), "a.txt"),
        "application/octet-stream"
    );
}

#[test]
fn collision_probes_publish_copy_and_containment() {
    let dir = TempDir::new().unwrap();
    let inbox = dir.path().join("Transferencia local");
    let staging = dir.path().join("staging");
    fs::create_dir_all(&staging).unwrap();

    let hash = [
        0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0,
    ];

    // Probar doc.txt, doc (1).txt .. doc (100).txt y el 102° -> doc_cafebabe.txt
    let (p0, _f0) = create_unique_verified_file(&inbox, "doc.txt", &hash).unwrap();
    assert_eq!(p0.file_name().unwrap(), "doc.txt");
    assert!(!p0.to_string_lossy().starts_with(r"\\?\"));

    for i in 1..=100 {
        let (pi, _fi) = create_unique_verified_file(&inbox, "doc.txt", &hash).unwrap();
        assert_eq!(pi.file_name().unwrap(), format!("doc ({i}).txt").as_str());
    }

    let (p_hash, _fh) = create_unique_verified_file(&inbox, "doc.txt", &hash).unwrap();
    assert_eq!(p_hash.file_name().unwrap(), "doc_cafebabe.txt");

    // Colisión con nombre de 200 bytes exactos mantiene <= 200 bytes al agregar sufijo
    let max_name = format!("{}.txt", "a".repeat(196));
    let (m0, _) = create_unique_verified_file(&inbox, &max_name, &hash).unwrap();
    let (m1, _) = create_unique_verified_file(&inbox, &max_name, &hash).unwrap();
    assert!(m0.file_name().unwrap().len() <= MAX_FILENAME_BYTES);
    assert!(m1.file_name().unwrap().len() <= MAX_FILENAME_BYTES);
    assert!(m1.file_name().unwrap().to_str().unwrap().ends_with(" (1).txt"));

    // Publicación desde staging (same-volume) sin sobrescribir y borrando .part
    let payload1 = b"contenido archivo uno";
    let h1 = *blake3::hash(payload1).as_bytes();
    let part1 = staging.join(part_file_name(&h1));
    fs::write(&part1, payload1).unwrap();
    let pub1 = publish_staging_to_dir(&part1, &inbox, "nota.txt", &h1).unwrap();
    assert_eq!(pub1.file_name().unwrap(), "nota.txt");
    assert_eq!(fs::read(&pub1).unwrap(), payload1);
    assert!(!part1.exists(), "staging .part must be removed after publish");

    // Publicación por copia (.tmp_<8hex> + verificación BLAKE3 + sync_all) sin sobrescribir nota.txt
    let payload2 = b"contenido archivo dos";
    let h2 = *blake3::hash(payload2).as_bytes();
    let part2 = staging.join(part_file_name(&h2));
    fs::write(&part2, payload2).unwrap();
    let pub2 = publish_staging_via_copy_to_dir(&part2, &inbox, "nota.txt", &h2).unwrap();
    assert_eq!(pub2.file_name().unwrap(), "nota (1).txt");
    assert_eq!(fs::read(&pub1).unwrap(), payload1); // intacto
    assert_eq!(fs::read(&pub2).unwrap(), payload2);
    assert!(!part2.exists());

    // Hash incorrecto en publish_staging_via_copy_to_dir -> error y sin archivos .tmp_* residuales
    let part_bad = staging.join("bad.part");
    fs::write(&part_bad, b"corrupto").unwrap();
    let wrong_hash = [0x99u8; 32];
    assert!(matches!(
        publish_staging_via_copy_to_dir(&part_bad, &inbox, "corrupto.bin", &wrong_hash),
        Err(StorageError::InvalidInput(_))
    ));
    assert!(!inbox.join("corrupto.bin").exists());
    for entry in fs::read_dir(&inbox).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().to_string();
        assert!(!name.starts_with(".tmp_"), "leaked temp file: {name}");
    }

    // Rechazo de escape de ruta
    assert!(matches!(
        create_unique_verified_file(&inbox, "../escape.txt", &hash),
        Err(StorageError::PathEscape)
    ));
    assert!(matches!(
        create_unique_verified_file(&inbox, "sub/file.txt", &hash),
        Err(StorageError::PathEscape)
    ));
    let outside_target = dir.path().join("outside.txt");
    assert!(matches!(
        verify_contained_target(&inbox, &outside_target),
        Err(StorageError::PathEscape)
    ));
    assert!(matches!(
        verify_contained_target(&inbox, &inbox.join("../outside.txt")),
        Err(StorageError::PathEscape)
    ));

    // Prueba de enlace simbólico si el entorno permite crearlos (o junction en Windows)
    let outside_secret = dir.path().join("secret.txt");
    fs::write(&outside_secret, b"no tocar").unwrap();
    let symlink_target = inbox.join("link_escape.txt");

    #[cfg(unix)]
    let created_link = std::os::unix::fs::symlink(&outside_secret, &symlink_target).is_ok();
    #[cfg(windows)]
    let created_link = std::os::windows::fs::symlink_file(&outside_secret, &symlink_target).is_ok();

    if created_link {
        assert!(matches!(
            verify_contained_target(&inbox, &symlink_target),
            Err(StorageError::PathEscape)
        ));
        assert!(matches!(
            create_unique_verified_file(&inbox, "link_escape.txt", &hash),
            Err(StorageError::PathEscape)
        ));
    }

    // En Windows también probar directory junction hacia afuera (no requiere privilegios admin)
    #[cfg(windows)]
    {
        let outside_dir = dir.path().join("outside_dir");
        fs::create_dir_all(&outside_dir).unwrap();
        let junction_path = inbox.join("junc");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                junction_path.to_str().unwrap(),
                outside_dir.to_str().unwrap(),
            ])
            .output();
        if let Ok(out) = status {
            if out.status.success() {
                let through_junction: PathBuf = junction_path.join("evil.txt");
                assert!(matches!(
                    verify_contained_target(&inbox, &through_junction),
                    Err(StorageError::PathEscape)
                ));
            }
        }
    }
}

#[test]
fn blob_blake3_streaming_tail_64kib_cleanup_and_free_space() {
    let dir = TempDir::new().unwrap();
    let staging = dir.path().join("staging");
    fs::create_dir_all(&staging).unwrap();

    // 1. Streaming BLAKE3 en 0B, <64KiB, ==64KiB y >64KiB (200 KiB)
    for size in [0usize, 123, CHUNK_SIZE_BYTES, 200_000] {
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        let expected = *blake3::hash(&data).as_bytes();
        let (actual, len) = hash_reader(Cursor::new(&data)).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(len, size as u64);
    }

    // 2. write_chunk_and_sync + hash_file + ventana final de 64 KiB
    let file_path = staging.join("stream.bin");
    let total_len = 200_000usize;
    let data: Vec<u8> = (0..total_len).map(|i| ((i * 31) % 256) as u8).collect();
    {
        let mut f = File::create(&file_path).unwrap();
        for (idx, chunk) in data.chunks(CHUNK_SIZE_BYTES).enumerate() {
            let offset = (idx * CHUNK_SIZE_BYTES) as u64;
            write_chunk_and_sync(&mut f, offset, chunk).unwrap();
        }
    }

    let (file_hash, file_size) = hash_file(&file_path).unwrap();
    assert_eq!(file_hash, *blake3::hash(&data).as_bytes());
    assert_eq!(file_size, total_len as u64);

    // Ventana final en offset = 0
    assert_eq!(
        compute_file_tail_blake3(&file_path, 0).unwrap(),
        *blake3::hash(&[]).as_bytes()
    );
    // Ventana final en offset < 64 KiB
    assert_eq!(
        compute_file_tail_blake3(&file_path, 1_000).unwrap(),
        *blake3::hash(&data[..1_000]).as_bytes()
    );
    // Ventana final en offset == 64 KiB
    assert_eq!(
        compute_file_tail_blake3(&file_path, CHUNK_SIZE_BYTES as u64).unwrap(),
        *blake3::hash(&data[..CHUNK_SIZE_BYTES]).as_bytes()
    );
    // Ventana final en offset == 200_000 -> [200_000 - 65_536 .. 200_000]
    let tail_start = total_len - CHUNK_SIZE_BYTES;
    let expected_tail = *blake3::hash(&data[tail_start..total_len]).as_bytes();
    assert_eq!(
        compute_file_tail_blake3(&file_path, total_len as u64).unwrap(),
        expected_tail
    );

    // Mutar 1 byte dentro de la ventana final falla verify_tail_blake3
    let mut mutated = data.clone();
    mutated[tail_start + 10] ^= 0xFF;
    assert!(!verify_tail_blake3(
        &mut Cursor::new(&mutated),
        total_len as u64,
        &expected_tail
    )
    .unwrap());

    // Mutar 1 byte ANTES de la ventana final mantiene verify_tail_blake3 en O(1)
    let mut mutated_prefix = data.clone();
    mutated_prefix[0] ^= 0xFF;
    assert!(verify_tail_blake3(
        &mut Cursor::new(&mutated_prefix),
        total_len as u64,
        &expected_tail
    )
    .unwrap());

    // Offset mayor al largo del archivo falla limpiamente
    assert!(matches!(
        compute_tail_blake3(&mut Cursor::new(&data), (total_len + 1) as u64),
        Err(StorageError::InvalidInput(_))
    ));

    // 3. Limpieza de archivos .part huérfanos
    let part_old = staging.join("old.part");
    let keep_other = staging.join("keep.txt");
    fs::write(&part_old, b"partial").unwrap();
    fs::write(&keep_other, b"keep").unwrap();

    // Con max_age = 7 días no borra un .part recién creado
    assert_eq!(
        cleanup_stale_part_files(&staging, Duration::from_secs(604_800)).unwrap(),
        0
    );
    assert!(part_old.exists());

    // Con max_age = 0 elimina el .part pero respeta otros archivos
    assert_eq!(cleanup_stale_part_files(&staging, Duration::ZERO).unwrap(), 1);
    assert!(!part_old.exists());
    assert!(keep_other.exists());
    // Verificar también que el archivo stream.bin original sigue intacto
    let mut read_back = Vec::new();
    File::open(&file_path)
        .unwrap()
        .read_to_end(&mut read_back)
        .unwrap();
    assert_eq!(read_back.len(), total_len);

    // 4. Verificación de espacio libre
    let avail = check_free_space(&staging, 1024).unwrap();
    assert!(avail >= 1024 + STAGING_DISK_MARGIN_BYTES);

    // Overflow de required_bytes + margen falla con LimitExceeded
    assert!(matches!(
        check_free_space(&staging, u64::MAX),
        Err(StorageError::LimitExceeded("insufficient_disk_space"))
    ));

    #[cfg(windows)]
    {
        // Pedir prácticamente u64::MAX bytes falla contra GetDiskFreeSpaceExW real
        assert!(matches!(
            check_free_space(&staging, u64::MAX - STAGING_DISK_MARGIN_BYTES),
            Err(StorageError::LimitExceeded("insufficient_disk_space"))
        ));
    }

    // Comprobar que write_chunk_and_sync rechaza offsets > MAX_FILE_SIZE_BYTES
    let mut tmp = File::create(staging.join("bounds.bin")).unwrap();
    assert!(matches!(
        write_chunk_and_sync(&mut tmp, MAX_FILE_SIZE_BYTES, b"x"),
        Err(StorageError::LimitExceeded("file_size"))
    ));
}

#[test]
fn forged_future_local_origin_seq_is_rejected() {
    let (_dir, storage) = open_temp_storage();
    let ident = storage.get_or_init_identity("MiPC").unwrap();

    // Antes de enviar ningún mensaje local (current_seq == 0), un par no puede inyectar seq 1 local.
    let forged_seq1 = MessageRecord {
        msg_id: make_uuid_v7_bytes(1_700_000_000_001, 0x11),
        origin_device: ident.device_id,
        origin_seq: 1,
        created_at_ms: 1_700_000_000_001,
        body: MessageBody::Text {
            content: "suplantado".into(),
        },
    };
    let err = storage.insert_remote_message(&forged_seq1).unwrap_err();
    assert!(
        matches!(err, StorageError::InvalidInput(ref m) if m.contains("future local origin_seq")),
        "unexpected error: {err:?}"
    );
    assert!(storage.version_vector().unwrap().is_empty());
    assert!(storage.list_messages(None, 10).unwrap().is_empty());

    // Insertar mensaje local legítimo seq 1.
    let genuine = storage
        .insert_local_message(MessageBody::Text {
            content: "legitimo".into(),
        })
        .unwrap();
    assert_eq!(genuine.origin_seq, 1);

    // Eco idéntico de nuestro propio mensaje seq 1 sigue siendo Duplicate.
    assert_eq!(
        storage.insert_remote_message(&genuine).unwrap(),
        InsertOutcome::Duplicate
    );

    // Alteración de nuestro propio seq 1 sigue siendo SequenceConflict.
    let tampered_local = MessageRecord {
        body: MessageBody::Text {
            content: "alterado".into(),
        },
        ..genuine.clone()
    };
    assert!(matches!(
        storage.insert_remote_message(&tampered_local),
        Err(StorageError::SequenceConflict { origin, seq: 1 }) if origin == ident.device_id
    ));

    // Secuencias futuras falsificadas (contigua seq 2 y salto seq 10) deben rechazarse con InvalidInput.
    for forged_seq in [2u64, 10u64] {
        let forged = MessageRecord {
            msg_id: make_uuid_v7_bytes(1_700_000_000_000 + forged_seq, forged_seq as u8),
            origin_device: ident.device_id,
            origin_seq: forged_seq,
            created_at_ms: 1_700_000_000_000 + forged_seq,
            body: MessageBody::Text {
                content: format!("forged {forged_seq}"),
            },
        };
        let err = storage.insert_remote_message(&forged).unwrap_err();
        assert!(
            matches!(err, StorageError::InvalidInput(ref m) if m.contains("future local origin_seq")),
            "unexpected error for seq {forged_seq}: {err:?}"
        );
    }

    assert_eq!(
        storage.version_vector().unwrap().get(&ident.device_id),
        Some(&1)
    );
    assert_eq!(storage.list_messages(None, 10).unwrap(), vec![genuine]);
}

#[test]
fn repairing_lifts_revocation_atomically() {
    let (_dir, storage) = open_temp_storage();
    let peer = make_peer(7, "Celular");
    storage.upsert_trusted_peer(&peer).unwrap();
    storage.revoke_peer(peer.device_id).unwrap();
    assert!(storage.upsert_trusted_peer(&peer).is_err());

    assert!(storage.trust_paired_peer(&peer).unwrap());
    assert!(!storage.is_revoked(peer.device_id).unwrap());
    assert!(storage.get_trusted_peer(peer.device_id).unwrap().is_some());
    assert!(!storage.trust_paired_peer(&peer).unwrap());

    // Si no cabe (límite de equipos), la revocación debe seguir intacta.
    storage.revoke_peer(peer.device_id).unwrap();
    for i in 20..20 + MAX_TRUSTED_PEERS as u8 {
        storage.upsert_trusted_peer(&make_peer(i, "Otro")).unwrap();
    }
    assert!(matches!(
        storage.trust_paired_peer(&peer),
        Err(StorageError::TrustedPeersFull)
    ));
    assert!(storage.is_revoked(peer.device_id).unwrap());
}

#[test]
fn second_open_is_reported_as_already_open_not_corruption() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("local_chat.redb");
    let first = Storage::open(&path).unwrap();
    let err = Storage::open(&path).err().expect("second open must fail");
    assert!(err.is_database_already_open(), "{err}");
    drop(first);
    Storage::open(&path).expect("reopen after closing");
}

#[test]
fn disk_reserve_is_enforced() {
    let dir = TempDir::new().unwrap();
    let free = core_storage::available_space(dir.path()).unwrap();
    assert!(free > 0);
    let err = core_storage::check_free_space_with_reserve(dir.path(), 1, u64::MAX - 1).unwrap_err();
    assert!(err.is_insufficient_space());
    core_storage::check_free_space_with_reserve(dir.path(), 0, 0).unwrap();
    assert!(core_storage::same_volume(dir.path(), &dir.path().join("no-existe")));
}

fn remote_text(seed: u8, seq: u64, ts_ms: u64, text: &str) -> MessageRecord {
    MessageRecord {
        msg_id: make_uuid_v7_bytes(ts_ms, seq as u8),
        origin_device: make_device_id(seed),
        origin_seq: seq,
        created_at_ms: ts_ms,
        body: MessageBody::Text {
            content: text.into(),
        },
    }
}

fn local_attachment(storage: &Storage, name: &str, blake3: [u8; 32]) -> MessageRecord {
    storage
        .insert_local_message(MessageBody::Attachment(AttachmentMeta {
            original_name: name.into(),
            sanitized_name: String::new(),
            size_bytes: 10,
            mime_type: String::new(),
            blake3,
            caption: None,
        }))
        .unwrap()
}

#[test]
fn deleted_message_leaves_no_content_and_no_gap() {
    let (dir, storage) = open_temp_storage();
    let mut ids = Vec::new();
    for text in ["uno", "secreto-irrepetible", "tres"] {
        let body = MessageBody::Text {
            content: text.into(),
        };
        ids.push(storage.insert_local_message(body).unwrap().msg_id);
    }
    let (old, blob) = storage.delete_message(&ids[1]).unwrap().unwrap();
    assert!(matches!(old.body, MessageBody::Text { content } if content == "secreto-irrepetible"));
    assert!(blob.is_none());
    assert!(storage.delete_message(&ids[1]).unwrap().is_none(), "ya borrado");

    let visible = storage.list_messages(None, 10).unwrap();
    assert_eq!(
        visible.iter().map(|m| m.msg_id).collect::<Vec<_>>(),
        [ids[0], ids[2]]
    );
    // El límite cuenta solo los visibles, y un borrado sirve igual de cursor.
    assert_eq!(storage.list_messages(None, 2).unwrap().len(), 2);
    assert_eq!(storage.list_messages(Some(ids[1]), 5).unwrap().len(), 1);

    // Un equipo nuevo recibe la secuencia completa, sin el contenido.
    let (_dir2, fresh) = open_temp_storage();
    let (batch, _) = storage.delta_after(&BTreeMap::new(), 1_000_000, 64).unwrap();
    assert_eq!(batch.len(), 3);
    assert!(batch[1].is_deleted());
    for record in &batch {
        assert_eq!(
            fresh.insert_remote_message(record).unwrap(),
            InsertOutcome::Inserted
        );
    }
    assert_eq!(fresh.list_messages(None, 10).unwrap().len(), 2);
    drop(storage);
    Storage::open(&dir.path().join("local_chat.redb")).unwrap();
}

#[test]
fn forward_reading_pages_without_losses_or_repeats() {
    let (_dir, storage) = open_temp_storage();
    let mut ids = Vec::new();
    for n in 0..5 {
        let body = MessageBody::Text {
            content: format!("mensaje {n}"),
        };
        ids.push(storage.insert_local_message(body).unwrap().msg_id);
    }
    storage.delete_message(&ids[2]).unwrap().unwrap();
    let after = |cursor, limit| {
        storage
            .list_messages_after(cursor, limit)
            .unwrap()
            .iter()
            .map(|m| m.msg_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(after(None, 2), [ids[0], ids[1]]);
    assert_eq!(after(Some(ids[1]), 2), [ids[3], ids[4]], "salta el borrado");
    assert_eq!(after(Some(ids[2]), 1), [ids[3]], "un borrado sirve de cursor");
    assert!(after(Some(ids[4]), 10).is_empty());
    assert!(matches!(
        storage.list_messages_after(Some([9; 16]), 10),
        Err(StorageError::NotFound)
    ));

    let me = storage.get_or_init_identity("PC").unwrap().device_id;
    let page = storage.list_messages_by_origin_after(&me, 1, 2).unwrap();
    assert_eq!(page.iter().map(|m| m.origin_seq).collect::<Vec<_>>(), [2, 3]);
    assert!(page[1].is_deleted(), "el borrado se informa para poder avanzar");
    let rest = storage.list_messages_by_origin_after(&me, 3, 200).unwrap();
    assert_eq!(rest.iter().map(|m| m.origin_seq).collect::<Vec<_>>(), [4, 5]);
    for seq in [5, u64::MAX] {
        assert!(storage.list_messages_by_origin_after(&me, seq, 200).unwrap().is_empty());
    }
}

/// Un mensaje escrito sin conexión llega después que otros más nuevos: por `msg_id` quedaría atrás,
/// por secuencia de origen no.
#[test]
fn late_offline_message_is_found_by_origin_sequence() {
    let (_dir, storage) = open_temp_storage();
    let mine = storage
        .insert_local_message(MessageBody::Text {
            content: "desde el PC".into(),
        })
        .unwrap();
    let late = remote_text(7, 1, mine.created_at_ms - 60_000, "sin conexión");
    storage.insert_remote_message(&late).unwrap();

    assert!(storage.list_messages_after(Some(mine.msg_id), 10).unwrap().is_empty());
    let found = storage
        .list_messages_by_origin_after(&late.origin_device, 0, 10)
        .unwrap();
    assert_eq!(found, [late]);
}

#[test]
fn deletions_stay_local_when_both_copies_meet() {
    let (_dir, storage) = open_temp_storage();
    let original = remote_text(7, 1, 1_700_000_000_000, "hola");
    let mark = MessageRecord {
        body: MessageBody::Text {
            content: core_storage::DELETED_MARK.into(),
        },
        ..original.clone()
    };
    storage.insert_remote_message(&original).unwrap();
    assert_eq!(
        storage.insert_remote_message(&mark).unwrap(),
        InsertOutcome::Duplicate
    );
    assert_eq!(storage.list_messages(None, 10).unwrap(), vec![original.clone()]);

    storage.delete_message(&original.msg_id).unwrap().unwrap();
    assert_eq!(
        storage.insert_remote_message(&original).unwrap(),
        InsertOutcome::Duplicate
    );
    assert!(storage.list_messages(None, 10).unwrap().is_empty());
}

#[test]
fn file_is_forgotten_only_with_its_last_message() {
    let (_dir, storage) = open_temp_storage();
    let hash = [9u8; 32];
    storage
        .upsert_blob(&LocalBlobEntry {
            blake3: hash,
            size_bytes: 10,
            local_locator: "C:/x/foto.png".into(),
            state: BlobState::Available,
            updated_at_ms: 1,
        })
        .unwrap();
    let first = local_attachment(&storage, "foto.png", hash);
    let second = local_attachment(&storage, "foto.png", hash);
    assert!(storage.record_blob_receipt(hash, make_device_id(3)).unwrap());
    assert!(!storage.record_blob_receipt(hash, make_device_id(3)).unwrap());

    let (_, blob) = storage.delete_message(&first.msg_id).unwrap().unwrap();
    assert!(blob.is_none());
    assert!(storage.get_blob(&hash).unwrap().is_some());

    let (_, blob) = storage.delete_message(&second.msg_id).unwrap().unwrap();
    assert_eq!(blob.unwrap().local_locator, "C:/x/foto.png");
    assert!(storage.get_blob(&hash).unwrap().is_none());
    assert!(storage.chat_meta().unwrap().receipts.is_empty());
}

#[test]
fn nicknames_acks_and_cancellations_persist() {
    let (dir, storage) = open_temp_storage();
    let (a, b) = (make_device_id(1), make_device_id(2));
    storage.set_nickname(a, "  Celular de Ñuño ").unwrap();
    storage.set_nickname(b, "x").unwrap();
    storage.set_nickname(b, " ").unwrap();
    assert!(storage.record_peer_ack(a, 5).unwrap());
    assert!(!storage.record_peer_ack(a, 4).unwrap(), "nunca retrocede");
    assert!(storage.set_blob_cancelled([1; 32], true).unwrap());
    assert!(!storage.set_blob_cancelled([1; 32], true).unwrap());
    let since = storage.chat_meta().unwrap().tracking_since_ms;
    drop(storage);

    let storage = Storage::open(&dir.path().join("local_chat.redb")).unwrap();
    let meta = storage.chat_meta().unwrap();
    assert_eq!(meta.nicknames, BTreeMap::from([(a, "Celular de Ñuño".to_string())]));
    assert_eq!(meta.acks, BTreeMap::from([(a, 5)]));
    assert_eq!(meta.cancelled.len(), 1);
    assert_eq!(meta.tracking_since_ms, since);
    assert!(storage.set_blob_cancelled([1; 32], false).unwrap());
}

#[test]
fn unpaired_device_keeps_a_readable_name() {
    let (_dir, storage) = open_temp_storage();
    let peer = make_peer(4, "Galaxy S23");
    storage.upsert_trusted_peer(&peer).unwrap();
    storage.revoke_peer(peer.device_id).unwrap();
    let names = storage.chat_meta().unwrap().nicknames;
    assert_eq!(names.get(&peer.device_id).unwrap(), "Galaxy S23");
}

#[test]
fn accents_and_other_alphabets_survive_in_file_names() {
    for name in [
        "protocolo_químico_2ª_versión.pdf",
        "Año nuevo — ñandú & cía. (1).docx",
        "Übergröße.png",
        "写真 📷.jpg",
        "i\u{301}ndice.txt",
    ] {
        assert_eq!(sanitize_filename(name, &[0; 32]), name);
    }
    assert_eq!(sanitize_filename("¿qué: tal?*.txt", &[0; 32]), "¿qué tal.txt");
}

#[test]
fn a_received_file_has_the_type_of_its_name() {
    use core_storage::received_mime_type;
    assert_eq!(received_mime_type("text/html", "foto.png"), "image/png");
    assert_eq!(received_mime_type("image/png", "raro.desconocida_xyz"), "application/octet-stream");
    assert_eq!(received_mime_type("Image/PNG", "sin_extension"), "image/png");
    assert_eq!(received_mime_type("no es un tipo", "sin_extension"), "application/octet-stream");
}

/// Un antivirus puede tener abierto lo recién descargado y no dejar quitarlo.
#[cfg(windows)]
#[test]
fn what_is_left_of_a_download_never_leads_to_the_published_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = TempDir::new().unwrap();
    let (staging, inbox) = (tmp.path().join("staging"), tmp.path().join("inbox"));
    fs::create_dir_all(&staging).unwrap();
    let data = b"contenido".to_vec();
    let hash = *blake3::hash(&data).as_bytes();
    let part = staging.join(part_file_name(&hash));

    // 1 | 2: deja leer y escribir, pero no borrar ni renombrar.
    fs::write(&part, &data).unwrap();
    let held = fs::OpenOptions::new().read(true).share_mode(1 | 2).open(&part).unwrap();
    let published = publish_staging_to_dir(&part, &inbox, "nota.txt", &hash).unwrap();
    assert!(part.exists());
    fs::write(&part, b"otra descarga").unwrap();
    assert_eq!(fs::read(&published).unwrap(), data);
    drop(held);
    fs::remove_file(&part).unwrap();

    // Si no se puede publicar, la descarga queda como estaba.
    fs::write(&part, &data).unwrap();
    assert!(publish_staging_to_dir(&part, &inbox, "../fuera.txt", &hash).is_err());
    assert_eq!(fs::read(&part).unwrap(), data);
    publish_staging_to_dir(&part, &inbox, "nota.txt", &hash).unwrap();
    assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
}
