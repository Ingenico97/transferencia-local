//! Regression tests for the problems found in the v0.1.0 audit.

mod common;

use std::fs;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use core_storage::{AttachmentMeta, BlobState, MessageBody, Storage, MAX_TEXT_MESSAGE_BYTES};
use core_sync::{
    build_pairing_server_config, build_sync_server_config,
    generate_ed25519_identity, read_frame, write_frame, BlobRequest, ControlMessage, EngineEvent,
    PairingMessage,
    TransferConfig, TransferManager, TrustStore, FIXED_SNI,
};
use quinn::Endpoint;
use tokio::sync::{broadcast, watch};

const LONG: Duration = Duration::from_secs(20);

async fn wait_available(node: &TestNode, hash: [u8; 32]) -> String {
    wait_until_blob_state(node, hash, LONG, |e| e.state == BlobState::Available)
        .await
        .local_locator
}

async fn wait_online(node: &TestNode, timeout: Duration) {
    let deadline = tokio::time::Instant::now() + timeout;
    while !node.engine.list_peers().await.unwrap().iter().any(|p| p.online) {
        assert!(tokio::time::Instant::now() < deadline, "peer never came online");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_download_failure(rx: &mut broadcast::Receiver<EngineEvent>, hash: [u8; 32]) -> String {
    wait_for_event(rx, LONG, |e| match e {
        EngineEvent::BlobDownloadFailed { blake3, message } if blake3 == hash => Some(message),
        _ => None,
    })
    .await
}

/// Both devices queue several files while offline and then exchange them at the same time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crossed_transfers_do_not_block_each_other() {
    let a = TestNode::new("Cross-A");
    let b = TestNode::new("Cross-B");
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;
    restart_disconnected(&[&a, &b]).await;

    let mut from_a = Vec::new();
    let mut from_b = Vec::new();
    for i in 0..5u8 {
        from_a.push(send_file(&a, &format!("a{i}.bin"), &sample_data(i, 2 << 20)).await);
        from_b.push(send_file(&b, &format!("b{i}.bin"), &sample_data(100 + i, 2 << 20)).await);
    }
    connect_paired_nodes(&a, &b).await;
    for hash in from_a {
        wait_available(&b, hash).await;
    }
    for hash in from_b {
        wait_available(&a, hash).await;
    }
    a.engine.stop().await;
    b.engine.stop().await;
}

/// A peer that accepts the request and never answers must not hold a download slot forever.
#[tokio::test]
async fn silent_peer_times_out() {
    let tmp = tempfile::TempDir::new().unwrap();
    let storage = Arc::new(Storage::open(&tmp.path().join("db.redb")).unwrap());
    let staging = tmp.path().join("staging");
    fs::create_dir_all(&staging).unwrap();
    let (tx, _rx) = broadcast::channel(16);
    let manager = Arc::new(TransferManager::with_config(
        storage,
        Arc::new(TestBlobSink::new(tmp.path().join("inbox"))),
        staging,
        tx,
        TransferConfig {
            disk_reserve_bytes: 0,
            response_timeout: Duration::from_millis(300),
            ..TransferConfig::default()
        },
    ));

    let (srv_id, cli_id) = ([0x10; 16], [0x20; 16]);
    let srv = generate_ed25519_identity(&srv_id).unwrap();
    let cli = generate_ed25519_identity(&cli_id).unwrap();
    let srv_trust = Arc::new(TrustStore::new());
    srv_trust.upsert_trusted(cli_id, cli.cert_sha256);
    let cli_trust = Arc::new(TrustStore::new());
    cli_trust.upsert_trusted(srv_id, srv.cert_sha256);
    let srv_ep = Endpoint::server(
        build_sync_server_config(&srv.cert_der, &srv.key_pkcs8_der, srv_trust).unwrap(),
        "127.0.0.1:0".parse().unwrap(),
    )
    .unwrap();
    let addr = srv_ep.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let conn = srv_ep.accept().await.unwrap().await.unwrap();
        let (_send, mut recv) = conn.accept_bi().await.unwrap();
        let _: BlobRequest = read_frame(&mut recv).await.unwrap();
        std::future::pending::<()>().await;
    });
    let mut ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    ep.set_default_client_config(
        scripted_client_config(&cli.cert_der, &cli.key_pkcs8_der, cli_trust).unwrap(),
    );
    let conn = ep.connect(addr, FIXED_SNI).unwrap().await.unwrap();
    let (_sd_tx, sd_rx) = watch::channel(false);
    let meta = AttachmentMeta {
        original_name: "x.bin".into(),
        sanitized_name: "x.bin".into(),
        size_bytes: 10,
        mime_type: "application/octet-stream".into(),
        blake3: [7; 32],
        caption: None,
    };
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        Arc::clone(&manager).download_blob_from_peer(srv_id, conn, meta, sd_rx),
    )
    .await
    .expect("must give up on its own");
    assert!(res.is_err());
    assert_eq!(manager.active_transfer_count(), 0);
    server.abort();
}

/// Saving fails: the user is told, nothing loops, and "Reintentar" finishes the job.
#[tokio::test]
async fn failed_save_is_reported_once_and_can_be_retried() {
    let a = TestNode::new("Save-A");
    let b = TestNode::new("Save-B");
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;
    connect_paired_nodes(&a, &b).await;

    b.sink.fail_publications.store(100, Ordering::SeqCst);
    let mut rx = b.engine.subscribe();
    let data = sample_data(3, 300_000);
    let hash = send_file(&a, "foto.jpg", &data).await;

    let message = wait_download_failure(&mut rx, hash).await;
    assert!(message.contains("permiso"), "{message}");
    // Automatic retries must pause: no second attempt right away.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(b.sink.fail_publications.load(Ordering::SeqCst), 99);

    b.sink.fail_publications.store(0, Ordering::SeqCst);
    b.engine.retry_blob_download(hash).await.unwrap();
    let path = wait_available(&b, hash).await;
    assert_eq!(fs::read(path).unwrap(), data);
    a.engine.stop().await;
    b.engine.stop().await;
}

/// No mDNS at all: the address learned while pairing is enough, now and after a restart.
#[tokio::test]
async fn paired_devices_connect_without_mdns() {
    let a = TestNode::new("NoMdns-A");
    let b = TestNode::new("NoMdns-B");
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;
    wait_online(&a, Duration::from_secs(8)).await;
    wait_online(&b, Duration::from_secs(8)).await;
    for (node, other) in [(&a, &b), (&b, &a)] {
        let peers = node.engine.list_peers().await.unwrap();
        assert_eq!(peers[0].last_addr, Some(other.sync_addr().to_string()));
    }

    // Only the device with the larger id knows a valid address: it must dial as a fallback.
    restart_disconnected(&[&a, &b]).await;
    let (small, large) = if a.device_id() < b.device_id() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    large
        .engine
        .storage()
        .update_peer_last_addr(small.device_id(), &small.sync_addr().to_string())
        .unwrap();
    wait_online(large, Duration::from_secs(20)).await;
    wait_online(small, Duration::from_secs(5)).await;
    a.engine.stop().await;
    b.engine.stop().await;
}

/// Phone -> PC -> tablet, where phone and tablet are not paired with each other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn third_device_waits_for_the_file_instead_of_marking_it_missing() {
    let hub = TestNode::new("Star-PC");
    let phone = TestNode::new("Star-Phone");
    let tablet = TestNode::new("Star-Tablet");
    for n in [&hub, &phone, &tablet] {
        n.engine.start().await.unwrap();
    }
    pair_nodes_via_qr(&hub, &phone).await;
    pair_nodes_via_qr(&hub, &tablet).await;
    connect_paired_nodes(&hub, &phone).await;
    connect_paired_nodes(&hub, &tablet).await;

    let mut rx = tablet.engine.subscribe();
    let hash = send_file(&phone, "video.mp4", &sample_data(9, 8 << 20)).await;
    wait_available(&tablet, hash).await;
    while let Ok(evt) = rx.try_recv() {
        if let EngineEvent::BlobStateChanged { state, .. } = evt {
            assert_ne!(state, BlobState::UnavailableAtSource);
        }
    }
    for n in [&hub, &phone, &tablet] {
        n.engine.stop().await;
    }
}

/// The sender edits the file after sending it, keeping (or not) the same size.
#[tokio::test]
async fn changed_source_file_stops_with_a_clear_state() {
    let a = TestNode::new("Edit-A");
    let b = TestNode::new("Edit-B");
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;
    restart_disconnected(&[&a, &b]).await;

    let original = sample_data(1, 200_000);
    let same_size = send_file(&a, "informe.docx", &original).await;
    let other_size = send_file(&a, "notas.txt", &sample_data(2, 50_000)).await;
    fs::write(a.inbox_dir.join("informe.docx"), sample_data(77, 200_000)).unwrap();
    fs::write(a.inbox_dir.join("notas.txt"), b"corto").unwrap();

    connect_paired_nodes(&a, &b).await;
    for hash in [same_size, other_size] {
        wait_until_blob_state(&b, hash, LONG, |e| e.state == BlobState::SourceChanged).await;
    }

    // Restoring the file and pressing "Reintentar" recovers it.
    fs::write(a.inbox_dir.join("informe.docx"), &original).unwrap();
    b.engine.retry_blob_download(same_size).await.unwrap();
    let path = wait_available(&b, same_size).await;
    assert_eq!(fs::read(path).unwrap(), original);
    a.engine.stop().await;
    b.engine.stop().await;
}

#[tokio::test]
async fn download_never_uses_the_disk_reserve() {
    let a = TestNode::new("Disk-A");
    let b = TestNode::with_config("Disk-B", |cfg| {
        cfg.transfer.disk_reserve_bytes = u64::MAX / 4;
    });
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;
    connect_paired_nodes(&a, &b).await;

    let mut rx = b.engine.subscribe();
    let reads = a.sink.track_reads();
    let path = a.inbox_dir.join("grande.bin");
    fs::write(&path, sample_data(4, 100_000)).unwrap();
    let (_, blob) = a
        .engine
        .send_attachment(path.to_string_lossy().into(), "grande.bin".into(), None, None)
        .await
        .unwrap();
    reads.store(u64::MAX, Ordering::SeqCst);
    let message = wait_download_failure(&mut rx, blob.blake3).await;
    assert!(message.contains("espacio"), "{message}");
    assert_eq!(fs::read_dir(&b.staging_dir).unwrap().count(), 0);
    a.engine.stop().await;
    b.engine.stop().await;
}

/// The sender drops and comes back mid-transfer: the download continues on the new connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_download_resumes_on_reconnect() {
    let a = TestNode::new("Resume-A");
    let b = TestNode::new("Resume-B");
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;
    connect_paired_nodes(&a, &b).await;

    let mut rx = b.engine.subscribe();
    let hash = send_file(&a, "pelicula.mkv", &sample_data(5, 48 << 20)).await;
    wait_for_event(&mut rx, LONG, |e| match e {
        EngineEvent::BlobProgress { received_bytes, .. } if received_bytes > 2 << 20 => Some(()),
        _ => None,
    })
    .await;
    a.engine.stop().await;
    let before = b.engine.get_blob(hash).await.unwrap().unwrap();
    assert_ne!(before.state, BlobState::Available, "the test must interrupt the transfer");

    let reads = a.sink.track_reads();
    a.engine.start().await.unwrap();
    connect_paired_nodes(&a, &b).await;
    wait_until_blob_state(&b, hash, Duration::from_secs(12), |e| {
        e.state == BlobState::Available
    })
    .await;
    assert!(reads.load(Ordering::SeqCst) > 1 << 20, "must resume, not restart");
    a.engine.stop().await;
    b.engine.stop().await;
}

/// Two paired nodes connected through a relay. The first one has the smaller id: it is the one
/// that dials, and the connections it starts win over those of the other.
async fn connect_through_relay() -> (TestNode, TestNode, UdpRelay) {
    let a = TestNode::new("Relay-A");
    let b = TestNode::new("Relay-B");
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;
    restart_disconnected(&[&a, &b]).await;
    let (dialer, other) = if a.device_id() < b.device_id() { (a, b) } else { (b, a) };
    let relay = UdpRelay::between(dialer.sync_addr(), other.sync_addr()).await;
    announce(&dialer, &other, relay.addr).await;
    wait_online(&dialer, Duration::from_secs(10)).await;
    wait_online(&other, Duration::from_secs(10)).await;
    (dialer, other, relay)
}

/// `gone` disappears without its goodbye arriving, so `stays` still believes it is connected.
async fn vanish_and_restart(gone: &TestNode, stays: &TestNode, relay: &UdpRelay) {
    relay.cut();
    gone.engine.stop().await;
    gone.engine.start().await.unwrap();
    assert!(
        stays.engine.list_peers().await.unwrap().iter().any(|p| p.online),
        "the test needs the goodbye to be lost"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peer_back_at_another_address_after_a_lost_goodbye_is_dialed_again() {
    let (dialer, other, relay) = connect_through_relay().await;
    vanish_and_restart(&other, &dialer, &relay).await;
    announce(&dialer, &other, other.sync_addr()).await;
    wait_online(&other, Duration::from_secs(15)).await;
    other.engine.send_text("de vuelta".into()).await.unwrap();
    wait_until_message_count(&dialer, 1, Duration::from_secs(5)).await;
    dialer.engine.stop().await;
    other.engine.stop().await;
}

/// The device that should dial knows nothing: the returning one has to get in by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn peer_back_after_a_lost_goodbye_is_not_rejected_as_a_duplicate() {
    let (dialer, other, relay) = connect_through_relay().await;
    vanish_and_restart(&other, &dialer, &relay).await;
    announce(&other, &dialer, dialer.sync_addr()).await;
    // Queued before connecting, so that only a session that lasts can deliver it.
    other.engine.send_text("de vuelta".into()).await.unwrap();
    wait_until_message_count(&dialer, 1, Duration::from_secs(30)).await;
    dialer.engine.stop().await;
    other.engine.stop().await;
}

/// A second address for a peer that is fine must not cost it its connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connected_peer_announced_at_another_address_stays_connected() {
    let (dialer, other, _relay) = connect_through_relay().await;
    let mut rx = dialer.engine.subscribe();
    announce(&dialer, &other, other.sync_addr()).await;
    let went_offline = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(EngineEvent::PeerStatusChanged { .. }) = rx.recv().await {
                return;
            }
        }
    })
    .await;
    assert!(went_offline.is_err(), "a healthy connection was replaced");
    dialer.engine.stop().await;
    other.engine.stop().await;
}

/// Only the end of the control stream arrives, not the goodbye: a download waiting on that
/// connection must end with it instead of hanging until its own timeout.
#[tokio::test]
async fn download_does_not_outlive_the_control_stream() {
    let a = TestNode::new("Eof-A");
    let b = TestNode::new("Eof-B");
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;
    b.engine.stop().await;
    send_file(&b, "colgado.bin", &sample_data(6, 1 << 20)).await;
    let (record, _) = b.engine.list_messages(None, 1).await.unwrap().remove(0);

    let ident = b.engine.storage().get_or_init_identity("Eof-B").unwrap();
    let trust = Arc::new(TrustStore::new());
    trust.upsert_trusted(a.device_id(), a.engine.local_info().cert_sha256);
    let mut ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    ep.set_default_client_config(
        scripted_client_config(
            ident.identity_cert_der.as_deref().unwrap(),
            ident.identity_key_pkcs8.as_deref().unwrap(),
            trust,
        )
        .unwrap(),
    );
    let conn = ep.connect(a.sync_addr(), FIXED_SNI).unwrap().await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    let hello = ControlMessage::Hello {
        device_id: b.device_id(),
        display_name: "Eof-B".into(),
        version_vector: vec![],
    };
    write_frame(&mut send, &hello).await.unwrap();
    let _: ControlMessage = read_frame(&mut recv).await.unwrap();
    write_frame(&mut send, &ControlMessage::NewMessage(record)).await.unwrap();
    // Take the request for the file and never answer it.
    let _request = tokio::time::timeout(Duration::from_secs(5), conn.accept_bi())
        .await
        .expect("the file was never requested")
        .unwrap();
    send.finish().unwrap();
    tokio::time::timeout(Duration::from_secs(5), conn.closed())
        .await
        .expect("the connection was left open");
    a.engine.stop().await;
}

#[tokio::test]
async fn revoked_device_can_be_paired_again_on_purpose() {
    let a = TestNode::new("Again-A");
    let b = TestNode::new("Again-B");
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;
    connect_paired_nodes(&a, &b).await;
    a.engine.revoke_peer(b.device_id()).await.unwrap();
    assert!(a.engine.list_peers().await.unwrap().is_empty());
    // Written while revoked: must arrive only after pairing again.
    b.engine.send_text("mientras estaba revocado".into()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(a.engine.list_messages(None, 10).await.unwrap().is_empty());

    let mut rx = a.engine.subscribe();
    pair_nodes_via_qr(&a, &b).await;
    let flagged = wait_for_event(&mut rx, Duration::from_secs(5), |e| match e {
        EngineEvent::PairingConfirmationNeeded {
            previously_revoked, ..
        } => Some(previously_revoked),
        _ => None,
    })
    .await;
    assert!(flagged, "the user must be told this device was revoked before");
    wait_online(&a, Duration::from_secs(20)).await;
    wait_until_message_count(&a, 1, Duration::from_secs(10)).await;
    a.engine.stop().await;
    b.engine.stop().await;
}

/// Someone on the network answers instead of the real host without knowing the manual code.
#[tokio::test]
async fn manual_pairing_rejects_a_host_that_does_not_know_the_code() {
    let rogue = generate_ed25519_identity(&[0xBA; 16]).unwrap();
    let ep = Endpoint::server(
        build_pairing_server_config(&rogue.cert_der, &rogue.key_pkcs8_der).unwrap(),
        "127.0.0.1:0".parse().unwrap(),
    )
    .unwrap();
    let addr = ep.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let conn = ep.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let _: PairingMessage = read_frame(&mut recv).await.unwrap();
        write_frame(
            &mut send,
            &PairingMessage::PairChallenge {
                host_device_id: [0xBA; 16],
                host_display_name: "PC de casa".into(),
                host_sync_port: 41720,
                host_nonce: [1; 32],
            },
        )
        .await
        .unwrap();
        let _: PairingMessage = read_frame(&mut recv).await.unwrap();
        let _ = write_frame(&mut send, &PairingMessage::PairAccept { proof: [2; 32] }).await;
        conn.closed().await;
    });

    let client = TestNode::new("Victim");
    client.engine.start().await.unwrap();
    let mut rx = client.engine.subscribe();
    client
        .engine
        .pair_with_manual(&addr.to_string(), "ABCDEFGH")
        .await
        .unwrap();
    let reason = wait_for_event(&mut rx, LONG, |e| match e {
        EngineEvent::PairingConfirmationNeeded { .. } => {
            panic!("must never ask the user to confirm an impostor")
        }
        EngineEvent::PairingFinished {
            success, reason, ..
        } => {
            assert!(!success);
            reason
        }
        _ => None,
    })
    .await;
    assert!(reason.contains("no conoce el código"), "{reason}");
    assert!(client.engine.list_peers().await.unwrap().is_empty());
    server.abort();
    client.engine.stop().await;
}

/// A network change closes the pairing window (its QR has the old address) and warns the user.
#[tokio::test]
async fn network_change_invalidates_the_open_pairing_window() {
    let a = TestNode::new("Net-A");
    a.engine.start().await.unwrap();
    let payload = a.engine.start_pairing().await.unwrap();
    let mut rx = a.engine.subscribe();
    a.engine
        .apply_network_change("192.168.50.7".parse().unwrap())
        .await;
    let ok = wait_for_event(&mut rx, Duration::from_secs(5), |e| match e {
        EngineEvent::PairingFinished {
            session_id,
            success,
            ..
        } if session_id == payload.session_id => Some(success),
        _ => None,
    })
    .await;
    assert!(!ok);
    a.engine.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_long_histories_cross_without_blocking_each_other() {
    let a = TestNode::new("A");
    let b = TestNode::new("B");
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;
    restart_disconnected(&[&a, &b]).await;
    // More than what fits in the control channel plus the window of the stream, on each side.
    const EACH: usize = 1_100;
    let write = |node: &TestNode| {
        let storage = node.engine.storage();
        tokio::task::spawn_blocking(move || {
            let content = "x".repeat(MAX_TEXT_MESSAGE_BYTES);
            for _ in 0..EACH {
                storage.insert_local_message(MessageBody::Text { content: content.clone() }).unwrap();
            }
        })
    };
    let (x, y) = tokio::join!(write(&a), write(&b));
    x.unwrap();
    y.unwrap();
    connect_paired_nodes(&a, &b).await;
    let seen = |node: &TestNode, from: &TestNode| {
        node.engine.storage().version_vector().unwrap().get(&from.device_id()).copied()
    };
    // However slow the machine is, something must keep arriving.
    let mut last = (None, None);
    let mut since = tokio::time::Instant::now();
    while last != (Some(EACH as u64), Some(EACH as u64)) {
        let now = (seen(&a, &b), seen(&b, &a));
        if now != last {
            last = now;
            since = tokio::time::Instant::now();
        }
        assert!(since.elapsed() < LONG, "stuck at {last:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
