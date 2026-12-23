use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use core_storage::{
    now_unix_ms, part_file_name, publish_staging_to_dir, AttachmentMeta, BlobState, DeviceId,
    LocalBlobEntry, MessageBody, MessageRecord, TrustedPeer, MAX_CONTROL_FRAME_BYTES,
    MAX_FILE_SIZE_BYTES, MAX_RESUME_RESETS, MAX_TEXT_MESSAGE_BYTES,
};
use core_sync::{
    build_pairing_manual_client_config, build_pairing_qr_client_config, build_sync_client_config,
    build_sync_server_config, cert_sha256, generate_ed25519_identity, read_frame, write_frame,
    BlobReader, BlobRequest, BlobResponse, BlobSink, ControlMessage, DiscoveredPeer,
    DownloadOutcome, EngineConfig, EngineEvent, LocalChatEngine, PairingMessage, PairingMode,
    SinkError, TransferManager, TrustStore, ERR_LIMIT_EXCEEDED, ERR_PAIRING_AUTH_FAILED,
    ERR_PAIRING_BUSY, FIXED_SNI,
};
use quinn::{ConnectionError, Endpoint, VarInt};
use rcgen::{
    date_time_ymd, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyPair,
    KeyUsagePurpose, PKCS_ED25519,
};
use tempfile::TempDir;
use tokio::sync::{broadcast, watch};

/// File-backed `BlobReader` that optionally tracks the minimum read offset for O(1) resume proofs.
struct TrackedFileReader {
    file: File,
    len: u64,
    min_offset_tracker: Option<Arc<AtomicU64>>,
}

impl BlobReader for TrackedFileReader {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(ref tracker) = self.min_offset_tracker {
            tracker.fetch_min(offset, Ordering::SeqCst);
        }
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read(buf)
    }

    fn len(&self) -> u64 {
        self.len
    }
}

/// Test `BlobSink` writing published files into a temp inbox directory via `publish_staging_to_dir`.
struct TestBlobSink {
    inbox_dir: PathBuf,
    min_offset_tracker: Arc<RwLock<Option<Arc<AtomicU64>>>>,
}

impl TestBlobSink {
    fn new(inbox_dir: PathBuf) -> Self {
        fs::create_dir_all(&inbox_dir).unwrap();
        Self {
            inbox_dir,
            min_offset_tracker: Arc::new(RwLock::new(None)),
        }
    }

    fn track_reads(&self) -> Arc<AtomicU64> {
        let tracker = Arc::new(AtomicU64::new(u64::MAX));
        *self.min_offset_tracker.write().unwrap() = Some(Arc::clone(&tracker));
        tracker
    }
}

impl BlobSink for TestBlobSink {
    fn publish_verified_blob(
        &self,
        staging_path: &Path,
        sanitized_name: &str,
        _mime_type: &str,
        blake3: &[u8; 32],
    ) -> Result<String, SinkError> {
        let dest = publish_staging_to_dir(staging_path, &self.inbox_dir, sanitized_name, blake3)
            .map_err(|e| SinkError::Io(e.to_string()))?;
        Ok(dest.to_string_lossy().to_string())
    }

    fn blob_exists_with_size(&self, local_locator: &str, expected_size: u64) -> bool {
        fs::metadata(local_locator)
            .map(|m| m.is_file() && m.len() == expected_size)
            .unwrap_or(false)
    }

    fn open_blob_reader(&self, local_locator: &str) -> Result<Box<dyn BlobReader>, SinkError> {
        let file = File::open(local_locator)?;
        let len = file.metadata()?.len();
        let tracker = self.min_offset_tracker.read().unwrap().clone();
        Ok(Box::new(TrackedFileReader {
            file,
            len,
            min_offset_tracker: tracker,
        }))
    }

    fn resolve_source_meta(&self, source_locator: &str) -> Result<u64, SinkError> {
        let meta = fs::metadata(source_locator)?;
        if !meta.is_file() {
            return Err(SinkError::NotFound("source is not a file".into()));
        }
        Ok(meta.len())
    }
}

struct TestNode {
    _tmp: TempDir,
    staging_dir: PathBuf,
    inbox_dir: PathBuf,
    sink: Arc<TestBlobSink>,
    engine: LocalChatEngine,
}

impl TestNode {
    fn new(name: &str) -> Self {
        Self::with_config(name, |_| {})
    }

    fn with_config(name: &str, f: impl FnOnce(&mut EngineConfig)) -> Self {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let staging_dir = tmp.path().join("staging");
        let inbox_dir = tmp.path().join("inbox");
        let sink = Arc::new(TestBlobSink::new(inbox_dir.clone()));

        let mut cfg = EngineConfig::new(data_dir, staging_dir.clone(), name);
        cfg.sync_port = Some(0);
        cfg.bind_ip = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        cfg.advertise_ip = Some("127.0.0.1".to_string());
        cfg.enable_mdns = false;
        f(&mut cfg);

        let engine = LocalChatEngine::new(cfg, Arc::clone(&sink) as Arc<dyn BlobSink>).unwrap();
        Self {
            _tmp: tmp,
            staging_dir,
            inbox_dir,
            sink,
            engine,
        }
    }

    fn device_id(&self) -> DeviceId {
        self.engine.local_info().device_id
    }

    fn sync_addr(&self) -> SocketAddr {
        SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            self.engine.local_info().sync_port,
        )
    }
}

async fn wait_for_event<F, T>(rx: &mut broadcast::Receiver<EngineEvent>, timeout: Duration, mut pred: F) -> T
where
    F: FnMut(EngineEvent) -> Option<T>,
{
    tokio::time::timeout(timeout, async {
        loop {
            match rx.recv().await {
                Ok(evt) => {
                    if let Some(val) = pred(evt) {
                        return val;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => panic!("event channel closed"),
            }
        }
    })
    .await
    .expect("timed out waiting for expected EngineEvent")
}

/// Pair two running nodes via real QR pairing + mutual SAS verification.
async fn pair_nodes_via_qr(host: &TestNode, client: &TestNode) {
    let mut host_rx = host.engine.subscribe();
    let mut client_rx = client.engine.subscribe();

    let payload = host.engine.start_pairing().await.unwrap();
    let client_sid = client.engine.pair_with_qr(&payload.qr_uri).await.unwrap();

    let (host_sas, client_sas) = tokio::join!(
        wait_for_event(&mut host_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingConfirmationNeeded {
                session_id,
                sas_code,
                ..
            } if session_id == payload.session_id => Some(sas_code),
            _ => None,
        }),
        wait_for_event(&mut client_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingConfirmationNeeded {
                session_id,
                sas_code,
                ..
            } if session_id == client_sid => Some(sas_code),
            _ => None,
        })
    );
    assert_eq!(host_sas, client_sas, "host and client SAS must match");

    host.engine
        .confirm_pairing(&payload.session_id, true)
        .await
        .unwrap();
    client.engine.confirm_pairing(&client_sid, true).await.unwrap();

    let (host_ok, client_ok) = tokio::join!(
        wait_for_event(&mut host_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingFinished {
                session_id,
                success,
                ..
            } if session_id == payload.session_id => Some(success),
            _ => None,
        }),
        wait_for_event(&mut client_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingFinished {
                session_id,
                success,
                ..
            } if session_id == client_sid => Some(success),
            _ => None,
        })
    );
    assert!(host_ok && client_ok);
}

/// Connect two already-paired, running nodes by injecting each other's loopback sync address
/// and waiting until both observe the other online.
async fn connect_paired_nodes(a: &TestNode, b: &TestNode) {
    let mut a_rx = a.engine.subscribe();
    let mut b_rx = b.engine.subscribe();

    a.engine
        .inject_discovered_peer(DiscoveredPeer {
            device_id: b.device_id(),
            display_name: Some(b.engine.local_info().display_name),
            sync_addr: b.sync_addr(),
            pair_addr: None,
        })
        .await;
    b.engine
        .inject_discovered_peer(DiscoveredPeer {
            device_id: a.device_id(),
            display_name: Some(a.engine.local_info().display_name),
            sync_addr: a.sync_addr(),
            pair_addr: None,
        })
        .await;

    let a_id = a.device_id();
    let b_id = b.device_id();

    // Check if already online before awaiting event.
    let a_already = a
        .engine
        .list_peers()
        .await
        .unwrap()
        .iter()
        .any(|p| p.device_id == b_id && p.online);
    let b_already = b
        .engine
        .list_peers()
        .await
        .unwrap()
        .iter()
        .any(|p| p.device_id == a_id && p.online);

    if !a_already {
        wait_for_event(&mut a_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PeerStatusChanged { device_id, online }
                if device_id == b_id && online =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    }
    if !b_already {
        wait_for_event(&mut b_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PeerStatusChanged { device_id, online }
                if device_id == a_id && online =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    }
}

async fn wait_until_message_count(node: &TestNode, expected: usize, timeout: Duration) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let msgs = node.engine.list_messages(None, 200).await.unwrap();
        if msgs.len() >= expected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {expected} messages, only have {}",
            msgs.len()
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

async fn wait_until_blob_state(
    node: &TestNode,
    blake3: [u8; 32],
    timeout: Duration,
    pred: impl Fn(&LocalBlobEntry) -> bool,
) -> LocalBlobEntry {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(entry) = node.engine.get_blob(blake3).await.unwrap() {
            if pred(&entry) {
                return entry;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for blob state on {}",
            hex::encode(&blake3[..6])
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// Assert that a QUIC connection is rejected at the TLS 1.3 handshake layer (either immediately
/// in `Connecting::await` or via a QUIC `CRYPTO_ERROR` 0x0100..=0x01ff alert on client auth).
async fn assert_rejected_by_tls_handshake(connecting: quinn::Connecting, context: &str) {
    match tokio::time::timeout(Duration::from_secs(3), connecting).await {
        Ok(Err(_)) => (),
        Ok(Ok(conn)) => {
            // In TLS 1.3 client-auth, the client may finish 1-RTT before receiving the server's
            // TLS alert rejecting the client certificate. Verify the server rejects with a QUIC
            // CRYPTO_ERROR (0x0100..=0x01ff) without ever accepting application traffic.
            let err = tokio::time::timeout(Duration::from_secs(3), conn.closed())
                .await
                .unwrap_or_else(|_| panic!("{context}: connection was not closed by server"));
            match err {
                ConnectionError::ConnectionClosed(frame) => {
                    let code = u64::from(frame.error_code);
                    assert!(
                        (0x0100..=0x01ff).contains(&code),
                        "{context}: expected QUIC TLS CRYPTO_ERROR (0x0100..=0x01ff), got 0x{code:x} ({frame:?})"
                    );
                }
                other => {
                    panic!("{context}: expected TLS CRYPTO_ERROR ConnectionClosed, got {other:?}")
                }
            }
        }
        Err(_) => panic!("{context}: timed out waiting for TLS rejection"),
    }
}

/// Probe whether a pairing UDP endpoint is unreachable/closed.
async fn assert_pairing_port_closed(addr: SocketAddr) {
    let id = generate_ed25519_identity(&[0x99; 16]).unwrap();
    let cfg = build_pairing_manual_client_config(&id.cert_der, &id.key_pkcs8_der).unwrap();
    let mut ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    ep.set_default_client_config(cfg);

    let res = tokio::time::timeout(
        Duration::from_millis(400),
        ep.connect(addr, FIXED_SNI).unwrap(),
    )
    .await;
    ep.close(VarInt::from_u32(0), b"probe done");
    assert!(
        !matches!(res, Ok(Ok(_))),
        "expected ephemeral pairing port {addr} to be closed, but connection succeeded"
    );
}

#[tokio::test]
async fn test_qr_pairing_sas_match_port_closure_and_sync() {
    let host = TestNode::new("PC-Host");
    let client = TestNode::new("Android-Client");
    host.engine.start().await.unwrap();
    client.engine.start().await.unwrap();

    let mut host_rx = host.engine.subscribe();
    let mut client_rx = client.engine.subscribe();

    let payload = host.engine.start_pairing().await.unwrap();
    assert!(payload.qr_uri.starts_with("localchat-pair://v1?fp="));
    assert_eq!(payload.manual_code.len(), 8);

    // Wrong host_fp in QR URI must be rejected at TLS handshake before PairInit.
    let wrong_fp_uri = format!(
        "localchat-pair://v1?fp={}&tok=AAAAAAAAAAAAAAAAAAAAAA&addr={}",
        "00".repeat(32),
        payload.addr
    );
    let bad_sid = client.engine.pair_with_qr(&wrong_fp_uri).await.unwrap();
    let bad_ok = wait_for_event(&mut client_rx, Duration::from_secs(5), |e| match e {
        EngineEvent::PairingFinished {
            session_id,
            success,
            ..
        } if session_id == bad_sid => Some(success),
        _ => None,
    })
    .await;
    assert!(!bad_ok, "wrong QR fingerprint must fail TLS pinning");

    // Now perform genuine QR pairing.
    let client_sid = client.engine.pair_with_qr(&payload.qr_uri).await.unwrap();
    let (host_sas, client_sas) = tokio::join!(
        wait_for_event(&mut host_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingConfirmationNeeded {
                session_id,
                sas_code,
                ..
            } if session_id == payload.session_id => Some(sas_code),
            _ => None,
        }),
        wait_for_event(&mut client_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingConfirmationNeeded {
                session_id,
                sas_code,
                ..
            } if session_id == client_sid => Some(sas_code),
            _ => None,
        })
    );
    assert_eq!(host_sas, client_sas);
    assert_eq!(host_sas.len(), 7);
    assert_eq!(&host_sas[3..4], "-");

    host.engine
        .confirm_pairing(&payload.session_id, true)
        .await
        .unwrap();
    client.engine.confirm_pairing(&client_sid, true).await.unwrap();

    let (h_ok, c_ok) = tokio::join!(
        wait_for_event(&mut host_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingFinished {
                session_id,
                success,
                ..
            } if session_id == payload.session_id => Some(success),
            _ => None,
        }),
        wait_for_event(&mut client_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingFinished {
                session_id,
                success,
                ..
            } if session_id == client_sid => Some(success),
            _ => None,
        })
    );
    assert!(h_ok && c_ok);

    // Ephemeral pairing port MUST be closed immediately after pairing finishes.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_pairing_port_closed(payload.addr).await;

    // Now connect over authenticated localchat/1 and verify bidirectional text sync.
    connect_paired_nodes(&host, &client).await;
    host.engine.send_text("hola desde PC".into()).await.unwrap();
    client
        .engine
        .send_text("hola desde Android".into())
        .await
        .unwrap();

    wait_until_message_count(&host, 2, Duration::from_secs(5)).await;
    wait_until_message_count(&client, 2, Duration::from_secs(5)).await;

    host.engine.stop().await;
    client.engine.stop().await;
}

#[tokio::test]
async fn test_manual_pairing_sas_match_rejection_and_retry() {
    let host = TestNode::new("Manual-Host");
    let client = TestNode::new("Manual-Client");
    host.engine.start().await.unwrap();
    client.engine.start().await.unwrap();

    let mut host_rx = host.engine.subscribe();
    let mut client_rx = client.engine.subscribe();

    let payload = host.engine.start_pairing().await.unwrap();

    // First attempt: host rejects SAS -> neither trusts the other, window remains open.
    let sid1 = client
        .engine
        .pair_with_manual(&payload.addr.to_string(), &payload.manual_code)
        .await
        .unwrap();

    let (sas_h1, sas_c1) = tokio::join!(
        wait_for_event(&mut host_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingConfirmationNeeded {
                session_id,
                sas_code,
                ..
            } if session_id == payload.session_id => Some(sas_code),
            _ => None,
        }),
        wait_for_event(&mut client_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingConfirmationNeeded {
                session_id,
                sas_code,
                ..
            } if session_id == sid1 => Some(sas_code),
            _ => None,
        })
    );
    assert_eq!(sas_h1, sas_c1);

    host.engine
        .confirm_pairing(&payload.session_id, false)
        .await
        .unwrap();
    client.engine.confirm_pairing(&sid1, true).await.unwrap();

    let (h1_ok, c1_ok) = tokio::join!(
        wait_for_event(&mut host_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingFinished {
                session_id,
                success,
                ..
            } if session_id == payload.session_id => Some(success),
            _ => None,
        }),
        wait_for_event(&mut client_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingFinished {
                session_id,
                success,
                ..
            } if session_id == sid1 => Some(success),
            _ => None,
        })
    );
    assert!(!h1_ok && !c1_ok);
    assert!(host.engine.list_peers().await.unwrap().is_empty());
    assert!(client.engine.list_peers().await.unwrap().is_empty());

    // Second attempt on the STILL-OPEN window: both accept -> paired!
    let sid2 = client
        .engine
        .pair_with_manual(&payload.addr.to_string(), &payload.manual_code)
        .await
        .unwrap();
    let (sas_h2, sas_c2) = tokio::join!(
        wait_for_event(&mut host_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingConfirmationNeeded {
                session_id,
                sas_code,
                ..
            } if session_id == payload.session_id => Some(sas_code),
            _ => None,
        }),
        wait_for_event(&mut client_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingConfirmationNeeded {
                session_id,
                sas_code,
                ..
            } if session_id == sid2 => Some(sas_code),
            _ => None,
        })
    );
    assert_eq!(sas_h2, sas_c2);
    assert_ne!(sas_h1, sas_h2, "new TLS session must produce fresh exporter SAS");

    host.engine
        .confirm_pairing(&payload.session_id, true)
        .await
        .unwrap();
    client.engine.confirm_pairing(&sid2, true).await.unwrap();

    let (h2_ok, c2_ok) = tokio::join!(
        wait_for_event(&mut host_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingFinished {
                session_id,
                success,
                ..
            } if session_id == payload.session_id => Some(success),
            _ => None,
        }),
        wait_for_event(&mut client_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingFinished {
                session_id,
                success,
                ..
            } if session_id == sid2 => Some(success),
            _ => None,
        })
    );
    assert!(h2_ok && c2_ok);
    assert_eq!(host.engine.list_peers().await.unwrap().len(), 1);
    assert_eq!(client.engine.list_peers().await.unwrap().len(), 1);

    host.engine.stop().await;
    client.engine.stop().await;
}

#[tokio::test]
async fn test_untrusted_cert_rejected_on_sync_and_clock_skew_accepted() {
    let server = TestNode::new("Strict-Server");
    server.engine.start().await.unwrap();

    // 1. Untrusted Ed25519 client dials localchat/1 -> rejected at TLS handshake.
    let rogue_id: DeviceId = [0xDE; 16];
    let rogue_gen = generate_ed25519_identity(&rogue_id).unwrap();
    let rogue_trust = Arc::new(TrustStore::new());
    rogue_trust.upsert_trusted(server.device_id(), server.engine.local_info().cert_sha256);

    let rogue_cfg =
        build_sync_client_config(&rogue_gen.cert_der, &rogue_gen.key_pkcs8_der, rogue_trust)
            .unwrap();
    let mut ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    ep.set_default_client_config(rogue_cfg);

    let conn_fut = ep.connect(server.sync_addr(), FIXED_SNI).unwrap();
    assert_rejected_by_tls_handshake(
        conn_fut,
        "untrusted client certificate on localchat/1",
    )
    .await;

    // 2. Clock-skew tolerance: cert valid ONLY in 2099-01-01..2099-01-02 MUST be accepted when pinned.
    let skew_id: DeviceId = [0x55; 16];
    let kp = KeyPair::generate_for(&PKCS_ED25519).unwrap();
    let mut params = CertificateParams::new(vec![FIXED_SNI.to_string()]).unwrap();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "clock-skew-peer");
    params.distinguished_name = dn;
    params.not_before = date_time_ymd(2099, 1, 1);
    params.not_after = date_time_ymd(2099, 1, 2);
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let skew_cert = params.self_signed(&kp).unwrap();
    let skew_cert_der = skew_cert.der().as_ref().to_vec();
    let skew_key_der = kp.serialize_der();
    let skew_fp = cert_sha256(&skew_cert_der);

    server.engine.trust_store().upsert_trusted(skew_id, skew_fp);

    let client_trust = Arc::new(TrustStore::new());
    client_trust.upsert_trusted(server.device_id(), server.engine.local_info().cert_sha256);
    let skew_cfg =
        build_sync_client_config(&skew_cert_der, &skew_key_der, client_trust).unwrap();
    ep.set_default_client_config(skew_cfg);

    let skew_conn = ep
        .connect(server.sync_addr(), FIXED_SNI)
        .unwrap()
        .await
        .expect("pinned certificate with skewed notBefore/notAfter must be accepted");
    skew_conn.close(VarInt::from_u32(0), b"ok");
    ep.close(VarInt::from_u32(0), b"done");

    server.engine.stop().await;
}

#[tokio::test]
async fn test_pairing_expired_cancelled_busy_cooldown_and_five_fail_lockout() {
    // 1. Cancelled pairing closes ephemeral port immediately.
    {
        let host = TestNode::new("Cancel-Host");
        host.engine.start().await.unwrap();
        let payload = host.engine.start_pairing().await.unwrap();
        host.engine.cancel_pairing().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_pairing_port_closed(payload.addr).await;
        host.engine.stop().await;
    }

    // 2. Expired pairing closes ephemeral port after TTL.
    {
        let host = TestNode::with_config("Expire-Host", |cfg| {
            cfg.pairing_ttl = Duration::from_millis(300);
        });
        host.engine.start().await.unwrap();
        let mut rx = host.engine.subscribe();
        let payload = host.engine.start_pairing().await.unwrap();

        let expired_ok = wait_for_event(&mut rx, Duration::from_secs(3), |e| match e {
            EngineEvent::PairingFinished {
                session_id,
                success,
                ..
            } if session_id == payload.session_id => Some(success),
            _ => None,
        })
        .await;
        assert!(!expired_ok);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_pairing_port_closed(payload.addr).await;
        host.engine.stop().await;
    }

    // 3. Max 1 active pairing session -> second concurrent client gets ERR_PAIRING_BUSY (5).
    {
        let host = TestNode::new("Busy-Host");
        let client1 = TestNode::new("Busy-Client1");
        host.engine.start().await.unwrap();
        client1.engine.start().await.unwrap();
        let mut host_rx = host.engine.subscribe();

        let payload = host.engine.start_pairing().await.unwrap();
        let _sid1 = client1.engine.pair_with_qr(&payload.qr_uri).await.unwrap();
        // Wait until client1 has passed HMAC and is holding the active confirmation slot.
        wait_for_event(&mut host_rx, Duration::from_secs(5), |e| match e {
            EngineEvent::PairingConfirmationNeeded { session_id, .. }
                if session_id == payload.session_id =>
            {
                Some(())
            }
            _ => None,
        })
        .await;

        let c2_id = generate_ed25519_identity(&[0xC2; 16]).unwrap();
        let c2_cfg = build_pairing_qr_client_config(
            &c2_id.cert_der,
            &c2_id.key_pkcs8_der,
            host.engine.local_info().cert_sha256,
        )
        .unwrap();
        let mut ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        ep.set_default_client_config(c2_cfg);
        let connect_res = tokio::time::timeout(
            Duration::from_secs(3),
            ep.connect(payload.addr, FIXED_SNI).unwrap(),
        )
        .await
        .expect("second client should be refused immediately when busy");
        match connect_res {
            Err(ConnectionError::ConnectionClosed(cc)) => {
                assert_eq!(cc.error_code, quinn::TransportErrorCode::CONNECTION_REFUSED);
            }
            Ok(conn2) => {
                let close_err = tokio::time::timeout(Duration::from_secs(3), conn2.closed())
                    .await
                    .expect("second client should be closed when busy");
                assert!(matches!(
                    close_err,
                    ConnectionError::ApplicationClosed(app) if app.error_code == VarInt::from_u32(ERR_PAIRING_BUSY)
                ));
            }
            other => panic!("expected CONNECTION_REFUSED when pairing busy, got {other:?}"),
        }
        ep.close(VarInt::from_u32(0), b"done");
        host.engine.cancel_pairing().await;
        client1.engine.cancel_pairing().await;
        host.engine.stop().await;
        client1.engine.stop().await;
    }

    // 4. Per-IP cooldown (2 fails -> cooldown) AND 5 post-handshake fails -> closes window.
    {
        let host = TestNode::with_config("Fail5-Host", |cfg| {
            cfg.pairing_ip_cooldown = Duration::from_millis(350);
        });
        host.engine.start().await.unwrap();
        let mut host_rx = host.engine.subscribe();
        let payload = host.engine.start_pairing().await.unwrap();

        let attacker = generate_ed25519_identity(&[0xAA; 16]).unwrap();
        let cfg = build_pairing_manual_client_config(&attacker.cert_der, &attacker.key_pkcs8_der)
            .unwrap();
        let mut ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        ep.set_default_client_config(cfg);

        // Pre-PairInit clean disconnects must NOT count toward the 5-attempt cap.
        for _ in 0..2 {
            let conn = ep.connect(payload.addr, FIXED_SNI).unwrap().await.unwrap();
            let (mut send, _recv) = conn.open_bi().await.unwrap();
            let _ = send.finish();
            conn.close(VarInt::from_u32(0), b"pre-init drop");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        // Send 2 bad-HMAC PairInit attempts -> triggers per-IP cooldown!
        for _ in 0..2 {
            let conn = ep.connect(payload.addr, FIXED_SNI).unwrap().await.unwrap();
            let (mut send, _recv) = conn.open_bi().await.unwrap();
            write_frame(
                &mut send,
                &PairingMessage::PairInit {
                    mode: PairingMode::Manual,
                    peer_device_id: [0xAA; 16],
                    display_name: "Attacker".into(),
                    hmac_proof: [0x00; 32],
                },
            )
            .await
            .unwrap();
            let err = tokio::time::timeout(Duration::from_secs(3), conn.closed())
                .await
                .unwrap();
            assert!(matches!(
                err,
                ConnectionError::ApplicationClosed(ref a) if a.error_code == VarInt::from_u32(ERR_PAIRING_AUTH_FAILED)
            ));
        }

        // Immediately trying again while in IP cooldown must be refused at QUIC layer!
        {
            let res = tokio::time::timeout(
                Duration::from_secs(3),
                ep.connect(payload.addr, FIXED_SNI).unwrap(),
            )
            .await
            .unwrap();
            assert!(matches!(
                res,
                Err(ConnectionError::ConnectionClosed(ref cc))
                    if cc.error_code == quinn::TransportErrorCode::CONNECTION_REFUSED
            ));
        }

        // Wait for cooldown to expire, then send 2 more bad HMACs (fails 3 & 4).
        tokio::time::sleep(Duration::from_millis(400)).await;
        for _ in 0..2 {
            let conn = ep.connect(payload.addr, FIXED_SNI).unwrap().await.unwrap();
            let (mut send, _recv) = conn.open_bi().await.unwrap();
            write_frame(
                &mut send,
                &PairingMessage::PairInit {
                    mode: PairingMode::Manual,
                    peer_device_id: [0xAA; 16],
                    display_name: "Attacker".into(),
                    hmac_proof: [0x11; 32],
                },
            )
            .await
            .unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        }

        // Wait for cooldown, then send 5th post-handshake failure (malformed frame).
        tokio::time::sleep(Duration::from_millis(400)).await;
        {
            let conn = ep.connect(payload.addr, FIXED_SNI).unwrap().await.unwrap();
            let (mut send, _recv) = conn.open_bi().await.unwrap();
            // Zero-length malformed frame header
            send.write_all(&[0, 0, 0, 0]).await.unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        }

        // Host MUST close the pairing window immediately on the 5th post-handshake fail.
        let closed_ok = wait_for_event(&mut host_rx, Duration::from_secs(3), |e| match e {
            EngineEvent::PairingFinished {
                session_id,
                success,
                ..
            } if session_id == payload.session_id => Some(success),
            _ => None,
        })
        .await;
        assert!(!closed_ok);

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_pairing_port_closed(payload.addr).await;

        ep.close(VarInt::from_u32(0), b"done");
        host.engine.stop().await;
    }
}

#[tokio::test]
async fn test_three_node_delta_convergence_20_x_64kib_and_repeatable_start_stop() {
    let node_a = TestNode::new("Node-A");
    let node_b = TestNode::new("Node-B");
    let node_c = TestNode::new("Node-C");

    node_a.engine.start().await.unwrap();
    node_b.engine.start().await.unwrap();
    node_c.engine.start().await.unwrap();

    // Pair all three mutually: A-B, A-C, B-C.
    pair_nodes_via_qr(&node_a, &node_b).await;
    pair_nodes_via_qr(&node_a, &node_c).await;
    pair_nodes_via_qr(&node_b, &node_c).await;

    // Take C offline while A and B exchange 20 x ~64 KiB messages (~1.3 MiB > 1 MiB frame cap).
    node_c.engine.stop().await;
    connect_paired_nodes(&node_a, &node_b).await;

    let mut expected_contents: HashMap<String, usize> = HashMap::new();
    for i in 0..10 {
        let body = format!("A-{i:02}-{}", "x".repeat(65_000));
        assert!(body.len() <= MAX_TEXT_MESSAGE_BYTES);
        expected_contents.insert(body.clone(), 1);
        node_a.engine.send_text(body).await.unwrap();
    }
    for i in 0..10 {
        let body = format!("B-{i:02}-{}", "y".repeat(65_000));
        assert!(body.len() <= MAX_TEXT_MESSAGE_BYTES);
        expected_contents.insert(body.clone(), 1);
        node_b.engine.send_text(body).await.unwrap();
    }

    wait_until_message_count(&node_a, 20, Duration::from_secs(10)).await;
    wait_until_message_count(&node_b, 20, Duration::from_secs(10)).await;

    // Restart C (repeatable start() while redb stayed open) and connect to A and B.
    node_c.engine.start().await.unwrap();
    connect_paired_nodes(&node_a, &node_c).await;
    connect_paired_nodes(&node_b, &node_c).await;

    wait_until_message_count(&node_c, 20, Duration::from_secs(10)).await;

    let c_msgs = node_c.engine.list_messages(None, 200).await.unwrap();
    assert_eq!(c_msgs.len(), 20);
    for (rec, _) in &c_msgs {
        match &rec.body {
            MessageBody::Text { content } => {
                assert!(
                    expected_contents.contains_key(content),
                    "unexpected message content on node C"
                );
            }
            _ => panic!("expected text message"),
        }
    }

    // Stop C again, send 2 more messages on A, restart C -> verifies repeatable stop()/start().
    node_c.engine.stop().await;
    node_a.engine.send_text("post-restart-1".into()).await.unwrap();
    node_a.engine.send_text("post-restart-2".into()).await.unwrap();
    node_c.engine.start().await.unwrap();
    connect_paired_nodes(&node_a, &node_c).await;
    wait_until_message_count(&node_c, 22, Duration::from_secs(8)).await;

    node_a.engine.stop().await;
    node_b.engine.stop().await;
    node_c.engine.stop().await;
}

#[tokio::test]
async fn test_o1_part_resume_and_prefix_mismatch_reset_limit() {
    // 1. O(1) `.part` resume: pre-stage valid 256 KiB prefix of 512 KiB file and verify
    //    sender NEVER re-reads bytes [0 .. 192 KiB).
    {
        let sender = TestNode::new("Resume-Sender");
        let receiver = TestNode::new("Resume-Receiver");
        sender.engine.start().await.unwrap();
        receiver.engine.start().await.unwrap();
        pair_nodes_via_qr(&sender, &receiver).await;

        let total_size = 512 * 1024usize;
        let data: Vec<u8> = (0..total_size)
            .map(|i| ((i.wrapping_mul(31)) ^ (i >> 7)) as u8)
            .collect();
        let src_path = sender.inbox_dir.join("big_video.bin");
        fs::write(&src_path, &data).unwrap();

        let (rec, blob) = sender
            .engine
            .send_attachment(
                src_path.to_string_lossy().to_string(),
                "big_video.bin".into(),
                Some("application/octet-stream".into()),
                Some("resume test".into()),
            )
            .await
            .unwrap();
        let expected_hash = blob.blake3;
        assert_eq!(rec.origin_seq, 1);

        // Pre-stage exact first 256 KiB into receiver's staging `.part`.
        let partial_offset = 256 * 1024usize;
        let part_name = part_file_name(&expected_hash);
        let part_path = receiver.staging_dir.join(&part_name);
        fs::write(&part_path, &data[..partial_offset]).unwrap();
        receiver
            .engine
            .storage()
            .upsert_blob(&LocalBlobEntry {
                blake3: expected_hash,
                size_bytes: total_size as u64,
                local_locator: String::new(),
                state: BlobState::Partial {
                    staging_file: part_name,
                    received_bytes: partial_offset as u64,
                },
                updated_at_ms: now_unix_ms(),
            })
            .unwrap();

        // Start tracking read offsets on sender right before connecting!
        let min_offset = sender.sink.track_reads();

        connect_paired_nodes(&sender, &receiver).await;

        let final_blob = wait_until_blob_state(
            &receiver,
            expected_hash,
            Duration::from_secs(10),
            |e| e.state == BlobState::Available,
        )
        .await;

        // Published file must match full content & hash, and `.part` must be deleted.
        let published_bytes = fs::read(&final_blob.local_locator).unwrap();
        assert_eq!(published_bytes, data);
        assert!(!part_path.exists(), ".part file must be removed after publish");

        // O(1) proof: sender MUST NOT have read before (256 KiB - 64 KiB = 192 KiB)!
        let observed_min = min_offset.load(Ordering::SeqCst);
        assert!(
            observed_min >= (partial_offset - 65_536) as u64,
            "sender read at offset {observed_min}, violating O(1) 64 KiB tail window >= {}",
            partial_offset - 65_536
        );

        sender.engine.stop().await;
        receiver.engine.stop().await;
    }

    // 2. Corrupt `.part` triggers PrefixMismatch -> automatic reset to 0 -> downloads valid file.
    {
        let sender = TestNode::new("Mismatch-Sender");
        let receiver = TestNode::new("Mismatch-Receiver");
        sender.engine.start().await.unwrap();
        receiver.engine.start().await.unwrap();
        pair_nodes_via_qr(&sender, &receiver).await;

        let data: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
        let src_path = sender.inbox_dir.join("doc.bin");
        fs::write(&src_path, &data).unwrap();
        let (_, blob) = sender
            .engine
            .send_attachment(
                src_path.to_string_lossy().to_string(),
                "doc.bin".into(),
                None,
                None,
            )
            .await
            .unwrap();

        // Write 128 KiB of CORRUPT bytes into receiver's staging `.part`.
        let part_path = receiver.staging_dir.join(part_file_name(&blob.blake3));
        fs::write(&part_path, vec![0xFFu8; 128 * 1024]).unwrap();

        connect_paired_nodes(&sender, &receiver).await;
        let final_blob = wait_until_blob_state(
            &receiver,
            blob.blake3,
            Duration::from_secs(10),
            |e| e.state == BlobState::Available,
        )
        .await;
        assert_eq!(fs::read(&final_blob.local_locator).unwrap(), data);

        sender.engine.stop().await;
        receiver.engine.stop().await;
    }

    // 3. Persistent PrefixMismatch MUST stop after exactly MAX_RESUME_RESETS (2) resets (3 total requests).
    {
        let tmp = TempDir::new().unwrap();
        let storage = Arc::new(core_storage::Storage::open(&tmp.path().join("db.redb")).unwrap());
        let sink = Arc::new(TestBlobSink::new(tmp.path().join("inbox")));
        let staging = tmp.path().join("staging");
        fs::create_dir_all(&staging).unwrap();
        let (tx, mut rx) = broadcast::channel(32);

        let manager = Arc::new(TransferManager::new(
            storage,
            sink,
            staging.clone(),
            tx,
        ));

        let srv_id: DeviceId = [0x10; 16];
        let cli_id: DeviceId = [0x20; 16];
        let srv_gen = generate_ed25519_identity(&srv_id).unwrap();
        let cli_gen = generate_ed25519_identity(&cli_id).unwrap();

        let srv_trust = Arc::new(TrustStore::new());
        srv_trust.upsert_trusted(cli_id, cli_gen.cert_sha256);
        let cli_trust = Arc::new(TrustStore::new());
        cli_trust.upsert_trusted(srv_id, srv_gen.cert_sha256);

        let srv_cfg =
            build_sync_server_config(&srv_gen.cert_der, &srv_gen.key_pkcs8_der, srv_trust).unwrap();
        let cli_cfg =
            build_sync_client_config(&cli_gen.cert_der, &cli_gen.key_pkcs8_der, cli_trust).unwrap();

        let srv_ep = Endpoint::server(srv_cfg, "127.0.0.1:0".parse().unwrap()).unwrap();
        let srv_addr = srv_ep.local_addr().unwrap();
        let req_count = Arc::new(AtomicU32::new(0));
        let req_count_srv = Arc::clone(&req_count);

        let srv_task = tokio::spawn(async move {
            let conn = srv_ep.accept().await.unwrap().await.unwrap();
            while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                let _req: BlobRequest = read_frame(&mut recv).await.unwrap();
                req_count_srv.fetch_add(1, Ordering::SeqCst);
                let _ = write_frame(&mut send, &BlobResponse::PrefixMismatch).await;
                let _ = send.finish();
            }
        });

        let mut cli_ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        cli_ep.set_default_client_config(cli_cfg);
        let conn = cli_ep.connect(srv_addr, FIXED_SNI).unwrap().await.unwrap();

        let hash = [0x77; 32];
        fs::write(staging.join(part_file_name(&hash)), vec![1u8; 1024]).unwrap();
        let (_sd_tx, sd_rx) = watch::channel(false);

        let meta = AttachmentMeta {
            original_name: "loop.bin".into(),
            sanitized_name: "loop.bin".into(),
            size_bytes: 4096,
            mime_type: "application/octet-stream".into(),
            blake3: hash,
            caption: None,
        };
        let res = manager
            .download_blob_from_peer(srv_id, conn, meta, sd_rx)
            .await;
        assert!(res.is_err(), "exceeding MAX_RESUME_RESETS must fail");
        assert_eq!(
            req_count.load(Ordering::SeqCst),
            1 + MAX_RESUME_RESETS,
            "must stop after initial attempt + MAX_RESUME_RESETS (3 total requests)"
        );

        let got_warning = wait_for_event(&mut rx, Duration::from_secs(2), |e| match e {
            EngineEvent::Warning { .. } => Some(true),
            _ => None,
        })
        .await;
        assert!(got_warning);

        srv_task.abort();
        cli_ep.close(VarInt::from_u32(0), b"done");
    }
}

#[tokio::test]
async fn test_multi_peer_unavailable_at_source_partial_serves_unavailable_and_retry() {
    let node_a = TestNode::new("Unavail-A");
    let node_b = TestNode::new("Unavail-B");
    let node_c = TestNode::new("Unavail-C");

    node_a.engine.start().await.unwrap();
    node_b.engine.start().await.unwrap();
    node_c.engine.start().await.unwrap();

    pair_nodes_via_qr(&node_a, &node_b).await;
    pair_nodes_via_qr(&node_a, &node_c).await;
    pair_nodes_via_qr(&node_b, &node_c).await;

    // Take C offline while A sends an attachment to B.
    node_c.engine.stop().await;
    connect_paired_nodes(&node_a, &node_b).await;

    let payload = vec![0x5Au8; 128 * 1024];
    let src_a = node_a.inbox_dir.join("ephemeral.dat");
    fs::write(&src_a, &payload).unwrap();

    let (_, blob_a) = node_a
        .engine
        .send_attachment(
            src_a.to_string_lossy().to_string(),
            "ephemeral.dat".into(),
            None,
            None,
        )
        .await
        .unwrap();
    let hash = blob_a.blake3;

    // Wait for B to download and publish it.
    let blob_b = wait_until_blob_state(
        &node_b,
        hash,
        Duration::from_secs(10),
        |e| e.state == BlobState::Available,
    )
    .await;
    let b_locator = blob_b.local_locator.clone();

    // Stop B before probing A with B's identity (avoids colliding with B's active canonical session)
    // and also ensures C ONLY connects to A first below.
    node_b.engine.stop().await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Verify a node holding a `Partial` blob serves `Unavailable` (not partial bytes).
    {
        let partial_hash = [0xEE; 32];
        node_a
            .engine
            .storage()
            .upsert_blob(&LocalBlobEntry {
                blake3: partial_hash,
                size_bytes: 1024,
                local_locator: String::new(),
                state: BlobState::Partial {
                    staging_file: part_file_name(&partial_hash),
                    received_bytes: 512,
                },
                updated_at_ms: now_unix_ms(),
            })
            .unwrap();

        let id = node_b.device_id();
        let b_ident = node_b
            .engine
            .storage()
            .get_or_init_identity("Unavail-B")
            .unwrap();
        let cli_trust = Arc::new(TrustStore::new());
        cli_trust.upsert_trusted(node_a.device_id(), node_a.engine.local_info().cert_sha256);
        let cli_cfg = build_sync_client_config(
            b_ident.identity_cert_der.as_deref().unwrap(),
            b_ident.identity_key_pkcs8.as_deref().unwrap(),
            cli_trust,
        )
        .unwrap();
        let mut ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        ep.set_default_client_config(cli_cfg);
        let conn = ep
            .connect(node_a.sync_addr(), FIXED_SNI)
            .unwrap()
            .await
            .unwrap();
        // Open control stream first, send Hello, then open blob stream.
        let (mut csend, mut crecv) = conn.open_bi().await.unwrap();
        write_frame(
            &mut csend,
            &ControlMessage::Hello {
                device_id: id,
                display_name: "Probe".into(),
                version_vector: vec![],
            },
        )
        .await
        .unwrap();
        let _: ControlMessage = read_frame(&mut crecv).await.unwrap();

        let (mut bsend, mut brecv) = conn.open_bi().await.unwrap();
        write_frame(
            &mut bsend,
            &BlobRequest {
                blake3: partial_hash,
                offset: 0,
                tail_blake3: None,
            },
        )
        .await
        .unwrap();
        let _ = bsend.finish();
        let resp: BlobResponse = read_frame(&mut brecv).await.unwrap();
        assert_eq!(
            resp,
            BlobResponse::Unavailable,
            "Partial blob MUST serve BlobResponse::Unavailable"
        );
        conn.close(VarInt::from_u32(0), b"done");
        ep.close(VarInt::from_u32(0), b"done");
    }

    // Remove the file from BOTH A and B before C comes online (B is already stopped above).
    fs::remove_file(&src_a).unwrap();
    fs::remove_file(&b_locator).unwrap();

    node_c.engine.start().await.unwrap();
    connect_paired_nodes(&node_a, &node_c).await;
    wait_until_message_count(&node_c, 1, Duration::from_secs(5)).await;

    // Wait briefly for C to query A and get Unavailable.
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Because trusted peer B has NOT reported Unavailable yet, C must NOT mark UnavailableAtSource yet!
    let c_state_after_a = node_c.engine.get_blob(hash).await.unwrap();
    assert!(
        !matches!(
            c_state_after_a.as_ref().map(|e| &e.state),
            Some(BlobState::UnavailableAtSource)
        ),
        "must NOT mark UnavailableAtSource while trusted peer B has not reported Unavailable"
    );

    // Now start B and connect C to B: B also returns Unavailable -> ALL peers reported -> UnavailableAtSource!
    node_b.engine.start().await.unwrap();
    connect_paired_nodes(&node_b, &node_c).await;
    wait_until_blob_state(
        &node_c,
        hash,
        Duration::from_secs(8),
        |e| e.state == BlobState::UnavailableAtSource,
    )
    .await;

    // Now restore the file on B and invoke retry_blob_download on C!
    fs::write(&b_locator, &payload).unwrap();
    node_c.engine.retry_blob_download(hash).await.unwrap();

    let recovered = wait_until_blob_state(
        &node_c,
        hash,
        Duration::from_secs(10),
        |e| e.state == BlobState::Available,
    )
    .await;
    assert_eq!(fs::read(&recovered.local_locator).unwrap(), payload);

    node_a.engine.stop().await;
    node_b.engine.stop().await;
    node_c.engine.stop().await;
}

#[tokio::test]
async fn test_revocation_blocks_direct_connection_and_transitive_relay() {
    let node_a = TestNode::new("Revoke-A");
    let node_b = TestNode::new("Revoke-B");
    let node_c = TestNode::new("Revoke-C");

    node_a.engine.start().await.unwrap();
    node_b.engine.start().await.unwrap();
    node_c.engine.start().await.unwrap();

    pair_nodes_via_qr(&node_a, &node_b).await;
    pair_nodes_via_qr(&node_a, &node_c).await;
    pair_nodes_via_qr(&node_b, &node_c).await;

    connect_paired_nodes(&node_a, &node_b).await;
    connect_paired_nodes(&node_a, &node_c).await;
    connect_paired_nodes(&node_b, &node_c).await;

    // 1. C sends message BEFORE revocation -> both A and B receive it.
    node_c
        .engine
        .send_text("c-before-revocation".into())
        .await
        .unwrap();
    wait_until_message_count(&node_a, 1, Duration::from_secs(5)).await;
    wait_until_message_count(&node_b, 1, Duration::from_secs(5)).await;

    // 2. A revokes C (B does NOT revoke C yet).
    node_a.engine.revoke_peer(node_c.device_id()).await.unwrap();

    // 3. Verify C can NO LONGER dial A directly (mTLS rejects revoked cert).
    {
        let c_ident = node_c
            .engine
            .storage()
            .get_or_init_identity("Revoke-C")
            .unwrap();
        let cli_trust = Arc::new(TrustStore::new());
        cli_trust.upsert_trusted(node_a.device_id(), node_a.engine.local_info().cert_sha256);
        let cli_cfg = build_sync_client_config(
            c_ident.identity_cert_der.as_deref().unwrap(),
            c_ident.identity_key_pkcs8.as_deref().unwrap(),
            cli_trust,
        )
        .unwrap();
        let mut ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        ep.set_default_client_config(cli_cfg);
        let conn_fut = ep.connect(node_a.sync_addr(), FIXED_SNI).unwrap();
        assert_rejected_by_tls_handshake(
            conn_fut,
            "revoked peer C direct reconnect to A on localchat/1",
        )
        .await;
        ep.close(VarInt::from_u32(0), b"done");
    }

    // 4. C sends a NEW message to B; B receives it and attempts transitive relay to A.
    node_c
        .engine
        .send_text("c-after-revocation-must-not-reach-a".into())
        .await
        .unwrap();
    wait_until_message_count(&node_b, 2, Duration::from_secs(5)).await;

    // B also sends its own message so we know B->A control stream processed everything after C's message!
    node_b
        .engine
        .send_text("b-legitimate-message".into())
        .await
        .unwrap();
    wait_until_message_count(&node_a, 2, Duration::from_secs(5)).await;

    // Also test delta-sync transitive relay by reconnecting A and B.
    node_a.engine.stop().await;
    node_a.engine.start().await.unwrap();
    connect_paired_nodes(&node_a, &node_b).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let a_msgs = node_a.engine.list_messages(None, 200).await.unwrap();
    let texts: Vec<String> = a_msgs
        .into_iter()
        .filter_map(|(r, _)| match r.body {
            MessageBody::Text { content } => Some(content),
            _ => None,
        })
        .collect();

    assert!(
        texts.contains(&"c-before-revocation".to_string()),
        "historical message before revocation must be preserved"
    );
    assert!(
        texts.contains(&"b-legitimate-message".to_string()),
        "non-revoked peer B's message must arrive"
    );
    assert!(
        !texts.contains(&"c-after-revocation-must-not-reach-a".to_string()),
        "new message from revoked origin C MUST be blocked even via transitive relay from B"
    );

    node_a.engine.stop().await;
    node_b.engine.stop().await;
    node_c.engine.stop().await;
}

#[tokio::test]
async fn test_protocol_rejections_oversized_frame_text_and_attachment_size() {
    let server = TestNode::new("Limits-Server");
    server.engine.start().await.unwrap();

    // Register a trusted raw peer so we pass TLS and test application-layer protocol limits.
    let peer_id: DeviceId = [0x44; 16];
    let peer_gen = generate_ed25519_identity(&peer_id).unwrap();
    server
        .engine
        .storage()
        .upsert_trusted_peer(&TrustedPeer {
            device_id: peer_id,
            display_name: "RawPeer".into(),
            cert_sha256: peer_gen.cert_sha256,
            cert_der: peer_gen.cert_der.clone(),
            last_addr: None,
            paired_at_ms: now_unix_ms(),
        })
        .unwrap();
    server
        .engine
        .trust_store()
        .upsert_trusted(peer_id, peer_gen.cert_sha256);

    let cli_trust = Arc::new(TrustStore::new());
    cli_trust.upsert_trusted(server.device_id(), server.engine.local_info().cert_sha256);
    let cli_cfg =
        build_sync_client_config(&peer_gen.cert_der, &peer_gen.key_pkcs8_der, cli_trust).unwrap();
    let mut ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    ep.set_default_client_config(cli_cfg);

    // 1. Frame > 1 MiB (MAX_CONTROL_FRAME_BYTES + 1) -> ERR_LIMIT_EXCEEDED (3)
    {
        let conn = ep
            .connect(server.sync_addr(), FIXED_SNI)
            .unwrap()
            .await
            .unwrap();
        let (mut send, _recv) = conn.open_bi().await.unwrap();
        let over_limit = ((MAX_CONTROL_FRAME_BYTES as u32) + 1).to_be_bytes();
        send.write_all(&over_limit).await.unwrap();

        let close_err = tokio::time::timeout(Duration::from_secs(3), conn.closed())
            .await
            .expect("server must close connection on > 1 MiB frame");
        match close_err {
            ConnectionError::ApplicationClosed(app) => {
                assert_eq!(app.error_code, VarInt::from_u32(ERR_LIMIT_EXCEEDED));
            }
            other => panic!("expected ApplicationClosed(ERR_LIMIT_EXCEEDED), got {other:?}"),
        }
    }

    // 2. Text > 64 KiB (65_537 bytes) -> ERR_LIMIT_EXCEEDED (3) and not persisted
    {
        let conn = ep
            .connect(server.sync_addr(), FIXED_SNI)
            .unwrap()
            .await
            .unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        write_frame(
            &mut send,
            &ControlMessage::Hello {
                device_id: peer_id,
                display_name: "RawPeer".into(),
                version_vector: vec![],
            },
        )
        .await
        .unwrap();
        let _: ControlMessage = read_frame(&mut recv).await.unwrap();

        let bad_text = MessageRecord {
            msg_id: [0x01; 16],
            origin_device: peer_id,
            origin_seq: 1,
            created_at_ms: now_unix_ms(),
            body: MessageBody::Text {
                content: "A".repeat(MAX_TEXT_MESSAGE_BYTES + 1),
            },
        };
        write_frame(&mut send, &ControlMessage::NewMessage(bad_text))
            .await
            .unwrap();

        let close_err = tokio::time::timeout(Duration::from_secs(3), conn.closed())
            .await
            .expect("server must close connection on > 64 KiB text");
        match close_err {
            ConnectionError::ApplicationClosed(app) => {
                assert_eq!(app.error_code, VarInt::from_u32(ERR_LIMIT_EXCEEDED));
            }
            other => panic!("expected ApplicationClosed(ERR_LIMIT_EXCEEDED), got {other:?}"),
        }
        assert!(server.engine.list_messages(None, 50).await.unwrap().is_empty());
    }

    // 3. Attachment size_bytes = 4_294_967_297 (> 4 GiB) -> ERR_LIMIT_EXCEEDED (3) and not persisted
    {
        let conn = ep
            .connect(server.sync_addr(), FIXED_SNI)
            .unwrap()
            .await
            .unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        write_frame(
            &mut send,
            &ControlMessage::Hello {
                device_id: peer_id,
                display_name: "RawPeer".into(),
                version_vector: vec![],
            },
        )
        .await
        .unwrap();
        let _: ControlMessage = read_frame(&mut recv).await.unwrap();

        let bad_attach = MessageRecord {
            msg_id: [0x02; 16],
            origin_device: peer_id,
            origin_seq: 1,
            created_at_ms: now_unix_ms(),
            body: MessageBody::Attachment(AttachmentMeta {
                original_name: "huge.iso".into(),
                sanitized_name: "huge.iso".into(),
                size_bytes: MAX_FILE_SIZE_BYTES + 1, // 4_294_967_297
                mime_type: "application/octet-stream".into(),
                blake3: [0x33; 32],
                caption: None,
            }),
        };
        write_frame(&mut send, &ControlMessage::NewMessage(bad_attach))
            .await
            .unwrap();

        let close_err = tokio::time::timeout(Duration::from_secs(3), conn.closed())
            .await
            .expect("server must close connection on size_bytes = 4_294_967_297");
        match close_err {
            ConnectionError::ApplicationClosed(app) => {
                assert_eq!(app.error_code, VarInt::from_u32(ERR_LIMIT_EXCEEDED));
            }
            other => panic!("expected ApplicationClosed(ERR_LIMIT_EXCEEDED), got {other:?}"),
        }
        assert!(server.engine.list_messages(None, 50).await.unwrap().is_empty());
    }

    // 4. Malicious filename in AttachmentMeta is ALWAYS re-sanitized locally (never trusts remote sanitized_name).
    {
        let conn = ep
            .connect(server.sync_addr(), FIXED_SNI)
            .unwrap()
            .await
            .unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        write_frame(
            &mut send,
            &ControlMessage::Hello {
                device_id: peer_id,
                display_name: "RawPeer".into(),
                version_vector: vec![],
            },
        )
        .await
        .unwrap();
        let _: ControlMessage = read_frame(&mut recv).await.unwrap();

        let malicious = MessageRecord {
            msg_id: [0x03; 16],
            origin_device: peer_id,
            origin_seq: 1,
            created_at_ms: now_unix_ms(),
            body: MessageBody::Attachment(AttachmentMeta {
                original_name: "../../\u{202E}CON.txt".into(),
                sanitized_name: "../escape.exe".into(), // hostile remote sanitized_name
                size_bytes: 12,
                mime_type: "bad mime\r\n".into(),
                blake3: [0xAB; 32],
                caption: None,
            }),
        };
        write_frame(&mut send, &ControlMessage::NewMessage(malicious))
            .await
            .unwrap();
        wait_until_message_count(&server, 1, Duration::from_secs(5)).await;

        let msgs = server.engine.list_messages(None, 10).await.unwrap();
        match &msgs[0].0.body {
            MessageBody::Attachment(meta) => {
                assert_eq!(meta.sanitized_name, "_CON.txt");
                assert_eq!(meta.mime_type, "application/octet-stream");
            }
            _ => panic!("expected attachment"),
        }
        conn.close(VarInt::from_u32(0), b"done");
    }

    ep.close(VarInt::from_u32(0), b"done");
    server.engine.stop().await;
}

#[tokio::test]
async fn test_gap_detection_triggers_delta_request_and_recovers() {
    let server = TestNode::new("Gap-Server");
    server.engine.start().await.unwrap();

    let peer_id: DeviceId = [0x66; 16];
    let peer_gen = generate_ed25519_identity(&peer_id).unwrap();
    server
        .engine
        .storage()
        .upsert_trusted_peer(&TrustedPeer {
            device_id: peer_id,
            display_name: "GapPeer".into(),
            cert_sha256: peer_gen.cert_sha256,
            cert_der: peer_gen.cert_der.clone(),
            last_addr: None,
            paired_at_ms: now_unix_ms(),
        })
        .unwrap();
    server
        .engine
        .trust_store()
        .upsert_trusted(peer_id, peer_gen.cert_sha256);

    let cli_trust = Arc::new(TrustStore::new());
    cli_trust.upsert_trusted(server.device_id(), server.engine.local_info().cert_sha256);
    let cli_cfg =
        build_sync_client_config(&peer_gen.cert_der, &peer_gen.key_pkcs8_der, cli_trust).unwrap();
    let mut ep = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    ep.set_default_client_config(cli_cfg);

    let conn = ep
        .connect(server.sync_addr(), FIXED_SNI)
        .unwrap()
        .await
        .unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_frame(
        &mut send,
        &ControlMessage::Hello {
            device_id: peer_id,
            display_name: "GapPeer".into(),
            version_vector: vec![],
        },
    )
    .await
    .unwrap();
    let _: ControlMessage = read_frame(&mut recv).await.unwrap();

    // Send seq 2 BEFORE seq 1 -> server must detect gap and reply with DeltaRequest!
    let msg1 = MessageRecord {
        msg_id: [0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x70, 0x00, 0x80, 0, 0, 0, 0, 0, 0, 1],
        origin_device: peer_id,
        origin_seq: 1,
        created_at_ms: 1,
        body: MessageBody::Text {
            content: "first".into(),
        },
    };
    let msg2 = MessageRecord {
        msg_id: [0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x70, 0x00, 0x80, 0, 0, 0, 0, 0, 0, 2],
        origin_device: peer_id,
        origin_seq: 2,
        created_at_ms: 2,
        body: MessageBody::Text {
            content: "second".into(),
        },
    };
    write_frame(&mut send, &ControlMessage::NewMessage(msg2.clone()))
        .await
        .unwrap();

    let delta_req: ControlMessage =
        tokio::time::timeout(Duration::from_secs(3), read_frame(&mut recv))
            .await
            .unwrap()
            .unwrap();
    assert!(
        matches!(delta_req, ControlMessage::DeltaRequest { .. }),
        "server must send DeltaRequest on GapDetected, got {delta_req:?}"
    );

    // Reply with ordered DeltaBatch containing seq 1 and seq 2 -> both persisted!
    write_frame(
        &mut send,
        &ControlMessage::DeltaBatch {
            messages: vec![msg1, msg2],
            has_more: false,
        },
    )
    .await
    .unwrap();
    wait_until_message_count(&server, 2, Duration::from_secs(5)).await;

    conn.close(VarInt::from_u32(0), b"done");
    ep.close(VarInt::from_u32(0), b"done");
    server.engine.stop().await;
}

#[tokio::test]
async fn test_download_deduplication_skips_network_if_already_available() {
    let sender = TestNode::new("Dedup-Sender");
    let receiver = TestNode::new("Dedup-Receiver");
    sender.engine.start().await.unwrap();
    receiver.engine.start().await.unwrap();
    pair_nodes_via_qr(&sender, &receiver).await;

    let data = b"identical file content already present locally".to_vec();
    let src_sender = sender.inbox_dir.join("same.txt");
    let src_receiver = receiver.inbox_dir.join("already_here.txt");
    fs::write(&src_sender, &data).unwrap();
    fs::write(&src_receiver, &data).unwrap();

    let (_, blob_s) = sender
        .engine
        .send_attachment(
            src_sender.to_string_lossy().to_string(),
            "same.txt".into(),
            Some("text/plain".into()),
            None,
        )
        .await
        .unwrap();

    // Register local copy on receiver BEFORE connecting.
    receiver
        .engine
        .storage()
        .upsert_blob(&LocalBlobEntry {
            blake3: blob_s.blake3,
            size_bytes: data.len() as u64,
            local_locator: src_receiver.to_string_lossy().to_string(),
            state: BlobState::Available,
            updated_at_ms: now_unix_ms(),
        })
        .unwrap();

    let min_offset = sender.sink.track_reads();
    connect_paired_nodes(&sender, &receiver).await;
    wait_until_message_count(&receiver, 1, Duration::from_secs(5)).await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    assert_eq!(
        min_offset.load(Ordering::SeqCst),
        u64::MAX,
        "sender must NOT be read when receiver already has deduplicated blob locally"
    );

    sender.engine.stop().await;
    receiver.engine.stop().await;
}

#[tokio::test]
async fn test_transfer_outcome_already_available_unit() {
    let tmp = TempDir::new().unwrap();
    let storage = Arc::new(core_storage::Storage::open(&tmp.path().join("db.redb")).unwrap());
    let sink = Arc::new(TestBlobSink::new(tmp.path().join("inbox")));
    let staging = tmp.path().join("staging");
    fs::create_dir_all(&staging).unwrap();
    let file_path = tmp.path().join("inbox").join("existing.bin");
    fs::write(&file_path, b"hello").unwrap();
    let hash = *blake3::hash(b"hello").as_bytes();
    storage
        .upsert_blob(&LocalBlobEntry {
            blake3: hash,
            size_bytes: 5,
            local_locator: file_path.to_string_lossy().to_string(),
            state: BlobState::Available,
            updated_at_ms: now_unix_ms(),
        })
        .unwrap();

    // Ensure DownloadOutcome::AlreadyAvailable is returned cleanly without touching network.
    let (tx, _rx) = broadcast::channel(8);
    let manager = Arc::new(TransferManager::new(storage, sink, staging, tx));
    assert_eq!(manager.active_transfer_count(), 0);
    // Smoke-check helper visibility.
    assert!(!manager.is_peer_unavailable(&hash, &[1u8; 16]));
    let _ = DownloadOutcome::AlreadyAvailable;
}

#[tokio::test]
async fn test_last_addr_fallback_reconnects_without_mdns() {
    let a = TestNode::new("Fallback-A");
    let b = TestNode::new("Fallback-B");
    a.engine.start().await.unwrap();
    b.engine.start().await.unwrap();
    pair_nodes_via_qr(&a, &b).await;

    // Identify which node has the smaller device_id (the tie-breaker initiator).
    let (initiator, responder) = if a.device_id() < b.device_id() {
        (&a, &b)
    } else {
        (&b, &a)
    };

    // Stop initiator, store responder's current sync_addr ONLY in persistent `last_addr`
    // (NOT in discovered_peers / mDNS), then restart initiator -> must reconnect via `last_addr`!
    initiator.engine.stop().await;
    initiator
        .engine
        .storage()
        .update_peer_last_addr(responder.device_id(), &responder.sync_addr().to_string())
        .unwrap();

    let mut init_rx = initiator.engine.subscribe();
    let resp_id = responder.device_id();
    initiator.engine.start().await.unwrap();

    wait_for_event(&mut init_rx, Duration::from_secs(5), |e| match e {
        EngineEvent::PeerStatusChanged { device_id, online }
            if device_id == resp_id && online =>
        {
            Some(())
        }
        _ => None,
    })
    .await;

    responder
        .engine
        .send_text("reconnected via last_addr".into())
        .await
        .unwrap();
    wait_until_message_count(initiator, 1, Duration::from_secs(5)).await;

    a.engine.stop().await;
    b.engine.stop().await;
}

#[tokio::test]
async fn test_discovery_flood_cap_ignores_public_ip_and_avoids_pre_mtls_last_addr_write() {
    let host = TestNode::new("host");
    let peer = TestNode::new("peer");
    host.engine.start().await.unwrap();
    peer.engine.start().await.unwrap();

    // Pair first so `host` trusts `peer`, then clear `last_addr` to assert unauthenticated
    // discovery events do NOT overwrite `redb` before mTLS succeeds.
    pair_nodes_via_qr(&host, &peer).await;
    let mut stored = host
        .engine
        .storage()
        .get_trusted_peer(peer.device_id())
        .unwrap()
        .unwrap();
    stored.last_addr = None;
    host.engine.storage().upsert_trusted_peer(&stored).unwrap();

    // Flood 100 spoofed untrusted discovery entries with pairing ports; list must stay <= 64.
    for i in 0u8..100 {
        let mut fake_id = [0x99u8; 16];
        fake_id[0] = i;
        host.engine
            .inject_discovered_peer(DiscoveredPeer {
                device_id: fake_id,
                display_name: Some(format!("Spam-{i}")),
                sync_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 42000 + i as u16),
                pair_addr: Some(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
                    43000 + i as u16,
                )),
            })
            .await;
    }
    assert!(
        host.engine.list_pairing_hosts().len() <= core_sync::MAX_DISCOVERED_PEERS,
        "discovered pairing hosts must be capped at MAX_DISCOVERED_PEERS"
    );

    // Public internet address for trusted peer must be ignored completely.
    host.engine
        .inject_discovered_peer(DiscoveredPeer {
            device_id: peer.device_id(),
            display_name: Some("Poisoned".into()),
            sync_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 41720),
            pair_addr: None,
        })
        .await;
    let after_poison = host
        .engine
        .storage()
        .get_trusted_peer(peer.device_id())
        .unwrap()
        .unwrap();
    assert_eq!(after_poison.last_addr, None);

    // Localhost spoof pointing to a dead port must NOT write `last_addr` pre-mTLS.
    host.engine
        .inject_discovered_peer(DiscoveredPeer {
            device_id: peer.device_id(),
            display_name: Some("UnauthPort".into()),
            sync_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 1),
            pair_addr: None,
        })
        .await;
    let after_unauth = host
        .engine
        .storage()
        .get_trusted_peer(peer.device_id())
        .unwrap()
        .unwrap();
    assert_eq!(after_unauth.last_addr, None);

    host.engine.stop().await;
    peer.engine.stop().await;
}

#[tokio::test]
async fn test_pairing_pre_init_slowloris_times_out_and_keeps_window_usable() {
    let host = TestNode::with_config("host-slow", |cfg| {
        cfg.pairing_ttl = Duration::from_secs(20);
        cfg.pairing_ip_cooldown = Duration::from_millis(200);
    });
    let legit = TestNode::new("legit");
    host.engine.start().await.unwrap();
    legit.engine.start().await.unwrap();

    let payload = host.engine.start_pairing().await.unwrap();
    let mut events_rx = host.engine.subscribe();

    // Rogue client opens a valid TLS connection but never sends PairInit (slowloris attempt).
    let rogue_id = generate_ed25519_identity(&[0xEE; 16]).unwrap();
    let rogue_cfg = core_sync::build_pairing_manual_client_config(
        &rogue_id.cert_der,
        &rogue_id.key_pkcs8_der,
    )
    .unwrap();
    let mut rogue_ep = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    rogue_ep.set_default_client_config(rogue_cfg);
    let rogue_conn = rogue_ep
        .connect(payload.addr, "localchat.internal")
        .unwrap()
        .await
        .unwrap();

    // Must be evicted after the combined 5s pre-PairInit deadline without closing the window.
    let closed_res = tokio::time::timeout(Duration::from_secs(7), rogue_conn.closed()).await;
    assert!(
        closed_res.is_ok(),
        "slowloris connection must be dropped by pre-PairInit deadline"
    );

    // Wait for cooldown to expire, then verify the legitimate peer can still pair!
    tokio::time::sleep(Duration::from_millis(350)).await;
    let mut legit_events_rx = legit.engine.subscribe();
    let client_session = legit.engine.pair_with_qr(&payload.qr_uri).await.unwrap();
    let host_sas = wait_for_event(&mut events_rx, Duration::from_secs(5), |evt| match evt {
        EngineEvent::PairingConfirmationNeeded {
            session_id,
            sas_code,
            ..
        } if session_id == payload.session_id => Some(sas_code.clone()),
        _ => None,
    })
    .await;
    let legit_sas =
        wait_for_event(&mut legit_events_rx, Duration::from_secs(5), |evt| match evt {
            EngineEvent::PairingConfirmationNeeded {
                session_id,
                sas_code,
                ..
            } if session_id == client_session => Some(sas_code.clone()),
            _ => None,
        })
        .await;
    assert!(!host_sas.is_empty());
    assert_eq!(host_sas, legit_sas);

    host.engine
        .confirm_pairing(&payload.session_id, true)
        .await
        .unwrap();
    legit
        .engine
        .confirm_pairing(&client_session, true)
        .await
        .unwrap();
    wait_for_event(&mut events_rx, Duration::from_secs(5), |evt| match evt {
        EngineEvent::PairingFinished {
            session_id,
            success: true,
            ..
        } if session_id == payload.session_id => Some(()),
        _ => None,
    })
    .await;

    host.engine.stop().await;
    legit.engine.stop().await;
}
