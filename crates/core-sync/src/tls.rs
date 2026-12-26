use std::collections::HashSet;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use core_storage::{DeviceId, TrustedPeer, MAX_CERT_DER_BYTES, MAX_TRUSTED_PEERS};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls13_signature, CryptoProvider};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::ParsedCertificate;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error as RustlsError,
    PeerIncompatible, ServerConfig, SignatureScheme,
};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};

use crate::error::SyncError;
use crate::identity::{cert_sha256, fingerprint_eq, load_tls_credentials};

/// ALPN of the authenticated main sync channel as spoken by v0.1.0.
pub const SYNC_ALPN: &[u8] = b"localchat/1";
/// ALPN offered first since v0.1.1. Same framing and messages as [`SYNC_ALPN`], plus
/// `ControlMessage::BlobAvailable`, `BlobResponse::NotYet` and `BlobResponse::Busy`, which are
/// only ever sent on connections that negotiated this protocol.
pub const SYNC_ALPN_V2: &[u8] = b"localchat/2";
/// ALPN offered first since v0.5.0: everything in [`SYNC_ALPN_V2`], plus the synchronized deletion
/// messages of `ControlMessage`.
pub const SYNC_ALPN_V3: &[u8] = b"localchat/3";
/// Highest `localchat` version this build speaks.
pub const SYNC_VERSION: u8 = 3;
/// ALPN protocol identifier for the ephemeral pairing channel (commit-then-reveal handshake).
/// v0.1.0 (`localchat-pair/1`) is refused on purpose so an attacker cannot force a downgrade.
pub const PAIRING_ALPN: &[u8] = b"localchat-pair/2";
/// Fixed TLS SNI used on all QUIC connections.
pub const FIXED_SNI: &str = "localchat.internal";

/// Bounded QUIC transport windows (see design NFRs: <= 2 MiB active memory per transfer).
pub const STREAM_RECEIVE_WINDOW: u32 = 1_572_864; // 1.5 MiB
pub const RECEIVE_WINDOW: u32 = 3_670_016; // 3.5 MiB
pub const SEND_WINDOW: u64 = 1_572_864; // 1.5 MiB
pub const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);
pub const MAX_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
pub const MAX_CONCURRENT_BIDI_STREAMS: u32 = 8;
pub const MAX_CONCURRENT_UNI_STREAMS: u32 = 0;

/// Returns the explicit `ring` `CryptoProvider` mandated for `rustls 0.23`.
#[allow(deprecated)]
pub fn ring_crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Entry stored inside [`TrustStore`] for live mTLS fingerprint pinning.
#[derive(Debug, Clone)]
pub struct TrustedCertEntry {
    pub device_id: DeviceId,
    pub cert_sha256: [u8; 32],
}

#[derive(Debug, Default)]
struct TrustSnapshot {
    trusted: Vec<TrustedCertEntry>,
    revoked_devices: HashSet<DeviceId>,
    revoked_fps: Vec<[u8; 32]>,
}

/// Thread-safe, dynamically updatable trust & revocation store read by the TLS verifiers.
#[derive(Debug, Default)]
pub struct TrustStore {
    inner: RwLock<TrustSnapshot>,
}

impl TrustStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the full trusted and revoked sets from persistent storage.
    pub fn load(&self, trusted_peers: &[TrustedPeer], revoked_devices: &[DeviceId]) {
        if let Ok(mut guard) = self.inner.write() {
            guard.revoked_devices = revoked_devices.iter().copied().collect();
            guard.trusted = trusted_peers
                .iter()
                .filter(|p| !guard.revoked_devices.contains(&p.device_id))
                .map(|p| TrustedCertEntry {
                    device_id: p.device_id,
                    cert_sha256: p.cert_sha256,
                })
                .collect();
        }
    }

    /// Add or update a trusted peer (ignored if the device is revoked).
    pub fn upsert_trusted(&self, device_id: DeviceId, cert_sha256: [u8; 32]) {
        if let Ok(mut guard) = self.inner.write() {
            if guard.revoked_devices.contains(&device_id) {
                return;
            }
            if let Some(existing) = guard.trusted.iter_mut().find(|e| e.device_id == device_id) {
                existing.cert_sha256 = cert_sha256;
            } else {
                guard.trusted.push(TrustedCertEntry {
                    device_id,
                    cert_sha256,
                });
            }
        }
    }

    /// Revoke a peer immediately, recording both its `device_id` and any known fingerprint.
    pub fn revoke(&self, device_id: DeviceId, known_fp: Option<[u8; 32]>) {
        if let Ok(mut guard) = self.inner.write() {
            guard.revoked_devices.insert(device_id);
            let mut removed_fps = Vec::new();
            guard.trusted.retain(|entry| {
                if entry.device_id == device_id {
                    removed_fps.push(entry.cert_sha256);
                    false
                } else {
                    true
                }
            });
            for fp in removed_fps.into_iter().chain(known_fp) {
                if !guard.revoked_fps.iter().any(|r| fingerprint_eq(r, &fp)) {
                    guard.revoked_fps.push(fp);
                }
            }
        }
    }

    /// Trust a peer after a mutually confirmed pairing, lifting any previous revocation of that
    /// device or fingerprint.
    pub fn trust_paired(&self, device_id: DeviceId, cert_sha256: [u8; 32]) {
        if let Ok(mut guard) = self.inner.write() {
            guard.revoked_devices.remove(&device_id);
            guard.revoked_fps.retain(|fp| !fingerprint_eq(fp, &cert_sha256));
        }
        self.upsert_trusted(device_id, cert_sha256);
    }

    /// Returns `true` if `device_id` is currently trusted and not revoked.
    pub fn is_trusted(&self, device_id: &DeviceId) -> bool {
        self.inner
            .read()
            .map(|guard| {
                !guard.revoked_devices.contains(device_id)
                    && guard.trusted.iter().any(|e| &e.device_id == device_id)
            })
            .unwrap_or(false)
    }

    /// Returns `true` if `device_id` has been revoked.
    pub fn is_revoked(&self, device_id: &DeviceId) -> bool {
        self.inner
            .read()
            .map(|g| g.revoked_devices.contains(device_id))
            .unwrap_or(true)
    }

    /// Device ids are public and chosen by each device: one already trusted must not take the place
    /// of its certificate by pairing again with another.
    pub fn is_trusted_with_other_cert(&self, device_id: &DeviceId, cert_sha256: &[u8; 32]) -> bool {
        self.inner.read().is_ok_and(|g| {
            g.trusted
                .iter()
                .any(|e| &e.device_id == device_id && !fingerprint_eq(&e.cert_sha256, cert_sha256))
        })
    }

    /// Returns `true` if `device_id` can be paired without exceeding `MAX_TRUSTED_PEERS`.
    /// A revoked device may be paired again: both users must accept it explicitly.
    pub fn can_accept_peer(&self, device_id: &DeviceId) -> bool {
        self.inner
            .read()
            .map(|g| {
                g.trusted.iter().any(|e| &e.device_id == device_id)
                    || g.trusted.len() < MAX_TRUSTED_PEERS
            })
            .unwrap_or(false)
    }

    /// Look up the trusted `DeviceId` for a verified certificate SHA-256 fingerprint
    /// using constant-time comparison.
    pub fn lookup_device_by_fingerprint(&self, fp: &[u8; 32]) -> Option<DeviceId> {
        let guard = self.inner.read().ok()?;
        let mut revoked_hit = false;
        for rfp in &guard.revoked_fps {
            if fingerprint_eq(rfp, fp) {
                revoked_hit = true;
            }
        }
        if revoked_hit {
            return None;
        }
        let mut matched: Option<DeviceId> = None;
        for entry in &guard.trusted {
            if fingerprint_eq(&entry.cert_sha256, fp)
                && !guard.revoked_devices.contains(&entry.device_id)
            {
                matched = Some(entry.device_id);
            }
        }
        matched
    }

    /// Check if `fp` is trusted and NOT revoked using constant-time comparisons.
    fn verify_fingerprint(&self, fp: &[u8; 32]) -> Result<(), RustlsError> {
        let guard = self
            .inner
            .read()
            .map_err(|_| RustlsError::General("trust store lock poisoned".into()))?;

        let mut is_revoked = false;
        for rfp in &guard.revoked_fps {
            if fingerprint_eq(rfp, fp) {
                is_revoked = true;
            }
        }
        if is_revoked {
            return Err(RustlsError::InvalidCertificate(CertificateError::Revoked));
        }

        let mut is_trusted = false;
        for entry in &guard.trusted {
            if fingerprint_eq(&entry.cert_sha256, fp)
                && !guard.revoked_devices.contains(&entry.device_id)
            {
                is_trusted = true;
            }
        }

        if is_trusted {
            Ok(())
        } else {
            Err(RustlsError::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ))
        }
    }
}

/// Version of `localchat` negotiated by an established sync connection.
pub fn negotiated_sync_version(conn: &quinn::Connection) -> u8 {
    let protocol = conn
        .handshake_data()
        .and_then(|data| {
            data.downcast::<quinn::crypto::rustls::HandshakeData>()
                .ok()
        })
        .and_then(|data| data.protocol);
    match protocol.as_deref() {
        Some(SYNC_ALPN_V3) => 3,
        Some(SYNC_ALPN_V2) => 2,
        _ => 1,
    }
}

/// Protocols to offer, newest first.
fn sync_alpns(max_version: u8) -> Vec<Vec<u8>> {
    [(3, SYNC_ALPN_V3), (2, SYNC_ALPN_V2), (1, SYNC_ALPN)]
        .into_iter()
        .filter(|(version, _)| *version <= max_version)
        .map(|(_, alpn)| alpn.to_vec())
        .collect()
}

/// Parse an end-entity certificate without enforcing `notBefore`/`notAfter` calendar bounds.
fn validate_leaf_cert_structure(
    end_entity: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
) -> Result<(), RustlsError> {
    if !intermediates.is_empty() {
        return Err(RustlsError::InvalidCertificate(
            CertificateError::BadEncoding,
        ));
    }
    if end_entity.as_ref().is_empty() || end_entity.as_ref().len() > MAX_CERT_DER_BYTES {
        return Err(RustlsError::InvalidCertificate(
            CertificateError::BadEncoding,
        ));
    }
    // Parses ASN.1 DER and SubjectPublicKeyInfo without validating notBefore/notAfter.
    let _parsed = ParsedCertificate::try_from(end_entity)?;
    Ok(())
}

fn verify_ed25519_tls13_sig(
    provider: &CryptoProvider,
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, RustlsError> {
    if dss.scheme != SignatureScheme::ED25519 {
        return Err(RustlsError::PeerIncompatible(
            PeerIncompatible::NoSignatureSchemesInCommon,
        ));
    }
    verify_tls13_signature(message, cert, dss, &provider.signature_verification_algorithms)
}

/// Strict sync server certificate verifier: accepts ONLY certificates whose
/// SHA-256 fingerprint is in `TrustStore` and not revoked (clock-skew tolerant).
#[derive(Debug)]
struct SyncServerCertVerifier {
    trust_store: Arc<TrustStore>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for SyncServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        validate_leaf_cert_structure(end_entity, intermediates)?;
        let fp = cert_sha256(end_entity.as_ref());
        self.trust_store.verify_fingerprint(&fp)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Err(RustlsError::PeerIncompatible(
            PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_ed25519_tls13_sig(&self.provider, message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// Strict sync client certificate verifier: mandatory mTLS accepting ONLY
/// fingerprints in `TrustStore` and not revoked (clock-skew tolerant).
#[derive(Debug)]
struct SyncClientCertVerifier {
    trust_store: Arc<TrustStore>,
    provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for SyncClientCertVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, RustlsError> {
        validate_leaf_cert_structure(end_entity, intermediates)?;
        let fp = cert_sha256(end_entity.as_ref());
        self.trust_store.verify_fingerprint(&fp)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Err(RustlsError::PeerIncompatible(
            PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_ed25519_tls13_sig(&self.provider, message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// `localchat-pair/2` host client verifier: requires a valid self-signed Ed25519 client
/// certificate during the ephemeral pairing window so the host can bind `peer_fp` via
/// TLS exporter HMAC and 6-digit SAS.
#[derive(Debug)]
struct PairingHostClientVerifier {
    provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for PairingHostClientVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, RustlsError> {
        validate_leaf_cert_structure(end_entity, intermediates)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Err(RustlsError::PeerIncompatible(
            PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_ed25519_tls13_sig(&self.provider, message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// `localchat-pair/2` QR client server verifier: strictly pins the host's SHA-256 fingerprint
/// extracted from the QR URI using constant-time comparison (ignoring calendar validity).
#[derive(Debug)]
struct PairingQrServerVerifier {
    expected_host_fp: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PairingQrServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        validate_leaf_cert_structure(end_entity, intermediates)?;
        let fp = cert_sha256(end_entity.as_ref());
        if fingerprint_eq(&fp, &self.expected_host_fp) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(RustlsError::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Err(RustlsError::PeerIncompatible(
            PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_ed25519_tls13_sig(&self.provider, message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// `localchat-pair/2` manual client server verifier: accepts a valid self-signed Ed25519
/// certificate during handshake; trust is established exclusively after exporter-bound
/// HMAC + mutual visual 6-digit SAS confirmation.
#[derive(Debug)]
struct PairingManualServerVerifier {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PairingManualServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        validate_leaf_cert_structure(end_entity, intermediates)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Err(RustlsError::PeerIncompatible(
            PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_ed25519_tls13_sig(&self.provider, message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// Construct the bounded `quinn::TransportConfig` for the main sync endpoint.
pub fn build_sync_transport_config() -> Arc<quinn::TransportConfig> {
    let mut tc = quinn::TransportConfig::default();
    tc.stream_receive_window(quinn::VarInt::from_u32(STREAM_RECEIVE_WINDOW));
    tc.receive_window(quinn::VarInt::from_u32(RECEIVE_WINDOW));
    tc.send_window(SEND_WINDOW);
    tc.keep_alive_interval(Some(KEEP_ALIVE_INTERVAL));
    tc.max_idle_timeout(Some(
        quinn::IdleTimeout::try_from(MAX_IDLE_TIMEOUT).expect("45s fits in QUIC IdleTimeout"),
    ));
    tc.max_concurrent_bidi_streams(quinn::VarInt::from_u32(MAX_CONCURRENT_BIDI_STREAMS));
    tc.max_concurrent_uni_streams(quinn::VarInt::from_u32(MAX_CONCURRENT_UNI_STREAMS));
    Arc::new(tc)
}

/// Construct a tightly bounded `quinn::TransportConfig` for the ephemeral `localchat-pair/2` endpoint.
pub fn build_pairing_transport_config() -> Arc<quinn::TransportConfig> {
    let mut tc = quinn::TransportConfig::default();
    tc.stream_receive_window(quinn::VarInt::from_u32(262_144));
    tc.receive_window(quinn::VarInt::from_u32(524_288));
    tc.send_window(262_144);
    tc.keep_alive_interval(Some(Duration::from_secs(10)));
    tc.max_idle_timeout(Some(
        quinn::IdleTimeout::try_from(Duration::from_secs(40))
            .expect("40s fits in QUIC IdleTimeout"),
    ));
    tc.max_concurrent_bidi_streams(quinn::VarInt::from_u32(2));
    tc.max_concurrent_uni_streams(quinn::VarInt::from_u32(0));
    Arc::new(tc)
}

/// Build the `quinn::ServerConfig` for the main endpoint (strict pinned mTLS).
pub fn build_sync_server_config(
    cert_der: &[u8],
    key_pkcs8_der: &[u8],
    trust_store: Arc<TrustStore>,
) -> Result<quinn::ServerConfig, SyncError> {
    build_sync_server_config_up_to(cert_der, key_pkcs8_der, trust_store, SYNC_VERSION)
}

/// Like [`build_sync_server_config`], but behaving as a build that only speaks up to `max_version`.
pub fn build_sync_server_config_up_to(
    cert_der: &[u8],
    key_pkcs8_der: &[u8],
    trust_store: Arc<TrustStore>,
    max_version: u8,
) -> Result<quinn::ServerConfig, SyncError> {
    let provider = ring_crypto_provider();
    let (certs, key) = load_tls_credentials(cert_der, key_pkcs8_der)?;
    let verifier = Arc::new(SyncClientCertVerifier {
        trust_store,
        provider: Arc::clone(&provider),
    });

    let mut tls = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| SyncError::Tls(format!("TLS 1.3 server config failed: {e}")))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)
        .map_err(|e| SyncError::Tls(format!("failed to load server identity: {e}")))?;

    tls.alpn_protocols = sync_alpns(max_version);
    tls.max_early_data_size = 0;

    let quic_crypto = QuicServerConfig::try_from(tls)
        .map_err(|e| SyncError::Tls(format!("QuicServerConfig conversion failed: {e}")))?;

    let mut server_cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
    server_cfg.transport_config(build_sync_transport_config());
    server_cfg.max_incoming(16);
    server_cfg.incoming_buffer_size(512 * 1024);
    server_cfg.incoming_buffer_size_total(2 * 1024 * 1024);
    Ok(server_cfg)
}

/// Build the `quinn::ClientConfig` for the main endpoint (strict pinned mTLS).
pub fn build_sync_client_config(
    cert_der: &[u8],
    key_pkcs8_der: &[u8],
    trust_store: Arc<TrustStore>,
) -> Result<quinn::ClientConfig, SyncError> {
    build_sync_client_config_up_to(cert_der, key_pkcs8_der, trust_store, SYNC_VERSION)
}

/// Like [`build_sync_client_config`], but behaving as a build that only speaks up to `max_version`.
pub fn build_sync_client_config_up_to(
    cert_der: &[u8],
    key_pkcs8_der: &[u8],
    trust_store: Arc<TrustStore>,
    max_version: u8,
) -> Result<quinn::ClientConfig, SyncError> {
    let provider = ring_crypto_provider();
    let (certs, key) = load_tls_credentials(cert_der, key_pkcs8_der)?;
    let verifier = Arc::new(SyncServerCertVerifier {
        trust_store,
        provider: Arc::clone(&provider),
    });

    let mut tls = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| SyncError::Tls(format!("TLS 1.3 client config failed: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(certs, key)
        .map_err(|e| SyncError::Tls(format!("failed to load client identity: {e}")))?;

    tls.alpn_protocols = sync_alpns(max_version);
    tls.enable_early_data = false;

    let quic_crypto = QuicClientConfig::try_from(tls)
        .map_err(|e| SyncError::Tls(format!("QuicClientConfig conversion failed: {e}")))?;

    let mut client_cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
    client_cfg.transport_config(build_sync_transport_config());
    Ok(client_cfg)
}

/// Build the `quinn::ServerConfig` for the ephemeral `localchat-pair/2` host endpoint.
pub fn build_pairing_server_config(
    cert_der: &[u8],
    key_pkcs8_der: &[u8],
) -> Result<quinn::ServerConfig, SyncError> {
    let provider = ring_crypto_provider();
    let (certs, key) = load_tls_credentials(cert_der, key_pkcs8_der)?;
    let verifier = Arc::new(PairingHostClientVerifier {
        provider: Arc::clone(&provider),
    });

    let mut tls = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| SyncError::Tls(format!("TLS 1.3 pairing server config failed: {e}")))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)
        .map_err(|e| SyncError::Tls(format!("failed to load pairing server identity: {e}")))?;

    tls.alpn_protocols = vec![PAIRING_ALPN.to_vec()];
    tls.max_early_data_size = 0;

    let quic_crypto = QuicServerConfig::try_from(tls)
        .map_err(|e| SyncError::Tls(format!("pairing QuicServerConfig failed: {e}")))?;

    let mut server_cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
    server_cfg.transport_config(build_pairing_transport_config());
    server_cfg.max_incoming(4);
    server_cfg.incoming_buffer_size(64 * 1024);
    server_cfg.incoming_buffer_size_total(256 * 1024);
    Ok(server_cfg)
}

/// Build the `quinn::ClientConfig` for `localchat-pair/2` QR pairing (pinned host fingerprint).
pub fn build_pairing_qr_client_config(
    cert_der: &[u8],
    key_pkcs8_der: &[u8],
    expected_host_fp: [u8; 32],
) -> Result<quinn::ClientConfig, SyncError> {
    let provider = ring_crypto_provider();
    let (certs, key) = load_tls_credentials(cert_der, key_pkcs8_der)?;
    let verifier = Arc::new(PairingQrServerVerifier {
        expected_host_fp,
        provider: Arc::clone(&provider),
    });

    let mut tls = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| SyncError::Tls(format!("TLS 1.3 pairing QR client failed: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(certs, key)
        .map_err(|e| SyncError::Tls(format!("failed to load pairing client identity: {e}")))?;

    tls.alpn_protocols = vec![PAIRING_ALPN.to_vec()];
    tls.enable_early_data = false;

    let quic_crypto = QuicClientConfig::try_from(tls)
        .map_err(|e| SyncError::Tls(format!("pairing QR QuicClientConfig failed: {e}")))?;

    let mut client_cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
    client_cfg.transport_config(build_pairing_transport_config());
    Ok(client_cfg)
}

/// Build the `quinn::ClientConfig` for `localchat-pair/2` manual pairing (exporter + SAS bound).
pub fn build_pairing_manual_client_config(
    cert_der: &[u8],
    key_pkcs8_der: &[u8],
) -> Result<quinn::ClientConfig, SyncError> {
    let provider = ring_crypto_provider();
    let (certs, key) = load_tls_credentials(cert_der, key_pkcs8_der)?;
    let verifier = Arc::new(PairingManualServerVerifier {
        provider: Arc::clone(&provider),
    });

    let mut tls = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| SyncError::Tls(format!("TLS 1.3 pairing manual client failed: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(certs, key)
        .map_err(|e| SyncError::Tls(format!("failed to load pairing client identity: {e}")))?;

    tls.alpn_protocols = vec![PAIRING_ALPN.to_vec()];
    tls.enable_early_data = false;

    let quic_crypto = QuicClientConfig::try_from(tls)
        .map_err(|e| SyncError::Tls(format!("pairing manual QuicClientConfig failed: {e}")))?;

    let mut client_cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
    client_cfg.transport_config(build_pairing_transport_config());
    Ok(client_cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trusted_device_id_keeps_its_certificate() {
        let store = TrustStore::new();
        store.trust_paired([1; 16], [1; 32]);
        assert!(store.is_trusted_with_other_cert(&[1; 16], &[2; 32]));
        assert!(!store.is_trusted_with_other_cert(&[1; 16], &[1; 32]), "pairing again is fine");
        assert!(!store.is_trusted_with_other_cert(&[2; 16], &[2; 32]));
        store.revoke([1; 16], None);
        assert!(!store.is_trusted_with_other_cert(&[1; 16], &[2; 32]), "revoked first");
    }
}
