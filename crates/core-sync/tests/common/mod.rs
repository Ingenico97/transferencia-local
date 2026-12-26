//! Shared loopback nodes for the integration tests.
#![allow(dead_code)]

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use core_storage::{publish_staging_to_dir, DeletionOutcome, DeviceId, LocalBlobEntry};
use core_sync::{
    build_pairing_manual_client_config, build_sync_client_config_up_to, generate_ed25519_identity,
    BlobReader, BlobSink, DiscoveredPeer, EngineConfig, EngineEvent, LocalChatEngine, SinkError,
    SyncError, TrustStore, FIXED_SNI,
};
use quinn::{ConnectionError, Endpoint, VarInt};
use tempfile::TempDir;
use tokio::sync::broadcast;

/// File-backed `BlobReader` that optionally tracks the minimum read offset for O(1) resume proofs.
pub struct TrackedFileReader {
    pub file: File,
    len: u64,
    pub min_offset_tracker: Option<Arc<AtomicU64>>,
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
pub struct TestBlobSink {
    pub inbox_dir: PathBuf,
    /// Next publications fail with this error while the counter is above zero.
    pub fail_publications: AtomicU32,
    pub min_offset_tracker: Arc<RwLock<Option<Arc<AtomicU64>>>>,
    /// As if every file were open in another program.
    pub locked: AtomicBool,
    /// Publications wait here, with the file already saved, while this is set.
    pub hold_publications: AtomicBool,
    pub published: AtomicU32,
}

impl TestBlobSink {
    pub fn new(inbox_dir: PathBuf) -> Self {
        fs::create_dir_all(&inbox_dir).unwrap();
        Self {
            inbox_dir,
            fail_publications: AtomicU32::new(0),
            min_offset_tracker: Arc::new(RwLock::new(None)),
            locked: AtomicBool::new(false),
            hold_publications: AtomicBool::new(false),
            published: AtomicU32::new(0),
        }
    }

    pub fn track_reads(&self) -> Arc<AtomicU64> {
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
        if self.fail_publications.load(Ordering::SeqCst) > 0 {
            self.fail_publications.fetch_sub(1, Ordering::SeqCst);
            return Err(SinkError::PermissionDenied("simulated".into()));
        }
        let dest = publish_staging_to_dir(staging_path, &self.inbox_dir, sanitized_name, blake3)
            .map_err(|e| SinkError::Io(e.to_string()))?;
        self.published.fetch_add(1, Ordering::SeqCst);
        while self.hold_publications.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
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

    fn remove_file(&self, local_locator: &str, chosen_here: bool) -> DeletionOutcome {
        // Same folder even when Windows gives it in its short form (RUNNER~1), as the real app does.
        let real = |dir: &Path| fs::canonicalize(dir).ok();
        if !chosen_here && Path::new(local_locator).parent().and_then(real) != real(&self.inbox_dir) {
            return DeletionOutcome::KeptOutside;
        }
        if self.locked.load(Ordering::SeqCst) {
            return DeletionOutcome::FileFailed;
        }
        match fs::remove_file(local_locator) {
            Ok(()) => DeletionOutcome::FileDeleted,
            Err(_) => DeletionOutcome::FileMissing,
        }
    }

    fn resolve_source_meta(&self, source_locator: &str) -> Result<u64, SinkError> {
        let meta = fs::metadata(source_locator)?;
        if !meta.is_file() {
            return Err(SinkError::NotFound("source is not a file".into()));
        }
        Ok(meta.len())
    }
}

pub struct TestNode {
    pub _tmp: TempDir,
    pub staging_dir: PathBuf,
    pub inbox_dir: PathBuf,
    pub sink: Arc<TestBlobSink>,
    pub engine: LocalChatEngine,
}

impl TestNode {
    pub fn new(name: &str) -> Self {
        Self::with_config(name, |_| {})
    }

    pub fn with_config(name: &str, f: impl FnOnce(&mut EngineConfig)) -> Self {
        Self::open(TempDir::new().unwrap(), name, f)
    }

    /// Close the app and open it again on the same data.
    pub async fn reopen(self, name: &str, f: impl FnOnce(&mut EngineConfig)) -> Self {
        self.engine.stop().await;
        let Self { _tmp, engine, sink, .. } = self;
        let storage = Arc::downgrade(&engine.storage());
        drop((engine, sink));
        // Connections being closed may still hold the database for a moment.
        while storage.strong_count() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Self::open(_tmp, name, f)
    }

    fn open(tmp: TempDir, name: &str, f: impl FnOnce(&mut EngineConfig)) -> Self {
        let data_dir = tmp.path().join("data");
        let staging_dir = tmp.path().join("staging");
        let inbox_dir = tmp.path().join("inbox");
        let sink = Arc::new(TestBlobSink::new(inbox_dir.clone()));

        let mut cfg = EngineConfig::new(data_dir, staging_dir.clone(), name);
        cfg.sync_port = Some(0);
        cfg.bind_ip = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
        cfg.advertise_ip = Some("127.0.0.1".to_string());
        cfg.enable_mdns = false;
        cfg.transfer.disk_reserve_bytes = 0;
        f(&mut cfg);

        // When reopening, the last owner may still be closing the database file.
        let mut tries = 0;
        let engine = loop {
            match LocalChatEngine::new(cfg.clone(), Arc::clone(&sink) as Arc<dyn BlobSink>) {
                Ok(engine) => break engine,
                Err(_) if tries < 100 => tries += 1,
                Err(e) => panic!("could not open the engine: {e}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        Self {
            _tmp: tmp,
            staging_dir,
            inbox_dir,
            sink,
            engine,
        }
    }

    pub fn device_id(&self) -> DeviceId {
        self.engine.local_info().device_id
    }

    pub fn sync_addr(&self) -> SocketAddr {
        SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            self.engine.local_info().sync_port,
        )
    }
}

pub async fn wait_for_event<F, T>(rx: &mut broadcast::Receiver<EngineEvent>, timeout: Duration, mut pred: F) -> T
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
pub async fn pair_nodes_via_qr(host: &TestNode, client: &TestNode) {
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
pub async fn connect_paired_nodes(a: &TestNode, b: &TestNode) {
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

pub async fn wait_until_message_count(node: &TestNode, expected: usize, timeout: Duration) {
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

pub async fn wait_until_blob_state(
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
pub async fn assert_rejected_by_tls_handshake(connecting: quinn::Connecting, context: &str) {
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
pub async fn assert_pairing_port_closed(addr: SocketAddr) {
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

/// Restart paired nodes so their ports change: known addresses go stale and nobody reconnects
/// until the test calls [`connect_paired_nodes`].
pub async fn restart_disconnected(nodes: &[&TestNode]) {
    for n in nodes {
        n.engine.stop().await;
    }
    for n in nodes {
        n.engine.start().await.unwrap();
    }
}

/// Write `data` in the node's folder and send it as an attachment.
pub async fn send_file(node: &TestNode, name: &str, data: &[u8]) -> [u8; 32] {
    let path = node.inbox_dir.join(name);
    fs::write(&path, data).unwrap();
    let (_, blob) = node
        .engine
        .send_attachment(path.to_string_lossy().to_string(), name.into(), None, None)
        .await
        .unwrap();
    blob.blake3
}

/// Deterministic content that differs for every `seed`.
pub fn sample_data(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[2] ^ seed)
        .collect()
}

/// Forwards UDP between two nodes that only know each other by its address, until it is cut.
/// Cutting it is how a goodbye gets lost: neither side learns that the other one is gone.
pub struct UdpRelay {
    pub addr: SocketAddr,
    cut: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl UdpRelay {
    pub async fn between(a: SocketAddr, b: SocketAddr) -> Self {
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let cut = Arc::new(AtomicBool::new(false));
        let is_cut = Arc::clone(&cut);
        let task = tokio::spawn(async move {
            let mut buf = vec![0u8; 65_536];
            loop {
                // Windows reports here that an earlier datagram found nobody listening.
                let Ok((len, from)) = socket.recv_from(&mut buf).await else { continue };
                if is_cut.load(Ordering::SeqCst) {
                    continue;
                }
                let to = if from == a { b } else { a };
                let _ = socket.send_to(&buf[..len], to).await;
            }
        });
        Self { addr, cut, task }
    }

    pub fn cut(&self) {
        self.cut.store(true, Ordering::SeqCst);
    }
}

impl Drop for UdpRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Tell `node` that `peer` is reachable at `addr`.
pub async fn announce(node: &TestNode, peer: &TestNode, addr: SocketAddr) {
    node.engine
        .inject_discovered_peer(DiscoveredPeer {
            device_id: peer.device_id(),
            display_name: None,
            sync_addr: addr,
            pair_addr: None,
        })
        .await;
}

/// TLS configuration for a peer whose messages the test writes by hand, as a v0.4.0 app would.
pub fn scripted_client_config(
    cert_der: &[u8],
    key_pkcs8_der: &[u8],
    trust: Arc<TrustStore>,
) -> Result<quinn::ClientConfig, SyncError> {
    build_sync_client_config_up_to(cert_der, key_pkcs8_der, trust, 2)
}

pub async fn eventually(what: &str, mut check: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !check().await {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}
