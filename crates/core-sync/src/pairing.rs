use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use core_storage::{
    sanitize_display_name, DeviceId, MAX_PAIRING_ATTEMPTS, PAIRING_CONFIRM_TIMEOUT_SECS,
    PAIRING_IP_FAIL_LIMIT, PAIRING_TTL_SECS,
};
use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, Mac};
use quinn::VarInt;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};
use url::Url;
use zeroize::Zeroizing;

use crate::error::SyncError;
use crate::identity::{cert_sha256, extract_peer_cert_and_fingerprint};
use crate::protocol::{
    read_frame, reset_bidi_stream, write_frame, FrameError, PairingMessage, PairingMode,
    ERR_INVALID_FRAME, ERR_PAIRING_AUTH_FAILED, ERR_PAIRING_CLOSED, ERR_REVOKED,
};
use crate::tls::{
    build_pairing_manual_client_config, build_pairing_qr_client_config,
    build_pairing_server_config, TrustStore, FIXED_SNI,
};

type HmacSha256 = Hmac<Sha256>;

/// TLS keying material exporter label for `localchat-pair/1`.
pub const PAIRING_EXPORTER_LABEL: &[u8] = b"EXPERIMENTAL-localchat-pair-v1";
/// Per-IP cooldown duration after [`PAIRING_IP_FAIL_LIMIT`] failures.
pub const PAIRING_IP_COOLDOWN: Duration = Duration::from_secs(10);

/// Payload returned to the UI when the host opens a pairing window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingPayload {
    pub session_id: String,
    pub qr_uri: String,
    pub addr: SocketAddr,
    pub manual_code: String,
    pub expires_at_ms: u64,
}

/// Decoded QR URI parameters for QR pairing.
#[derive(Clone)]
pub struct ParsedQrUri {
    pub host_fp: [u8; 32],
    pub tok: Zeroizing<[u8; 16]>,
    pub addr: SocketAddr,
}

impl std::fmt::Debug for ParsedQrUri {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParsedQrUri")
            .field("host_fp", &hex::encode(self.host_fp))
            .field("tok", &"<redacted>")
            .field("addr", &self.addr)
            .finish()
    }
}

/// Verified remote peer data produced on a mutually confirmed pairing session.
#[derive(Debug, Clone)]
pub struct PairedPeerInfo {
    pub device_id: DeviceId,
    pub display_name: String,
    pub cert_sha256: [u8; 32],
    pub cert_der: Vec<u8>,
}

/// Request sent from the pairing task to `LocalChatEngine` to ask the user for SAS confirmation.
pub struct PairingConfirmationRequest {
    pub session_id: String,
    pub peer_name: String,
    pub sas_code: String,
    pub respond: oneshot::Sender<bool>,
}

/// Outcome emitted by a host or client pairing task.
#[derive(Debug)]
pub enum PairingTaskEvent {
    /// A pairing attempt completed successfully; the engine must persist the peer and emit success.
    Completed {
        session_id: String,
        peer: PairedPeerInfo,
        is_host: bool,
    },
    /// A single confirmation attempt was rejected or timed out while the host window remains open.
    AttemptFailed { session_id: String, reason: String },
    /// The pairing window or outgoing attempt terminated completely without pairing.
    Closed {
        session_id: String,
        reason: String,
        is_host: bool,
    },
}

/// Generate a fresh 16-byte random pairing token inside [`Zeroizing`].
pub fn generate_pairing_token() -> Zeroizing<[u8; 16]> {
    let mut tok = Zeroizing::new([0u8; 16]);
    OsRng.fill_bytes(&mut *tok);
    tok
}

/// Generate a random lowercase hex session identifier.
pub fn new_session_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Format the pairing QR URI:
/// `localchat-pair://v1?fp=<64_lower_hex>&tok=<22_char_base64url_nopad>&addr=<ip:pair_port>`.
pub fn format_qr_uri(host_fp: &[u8; 32], tok: &[u8; 16], addr: SocketAddr) -> String {
    let fp_hex = hex::encode(host_fp);
    let tok_b64 = URL_SAFE_NO_PAD.encode(tok);
    format!("localchat-pair://v1?fp={fp_hex}&tok={tok_b64}&addr={addr}")
}

/// Parse and strictly validate a `localchat-pair://v1` QR URI.
pub fn parse_qr_uri(uri: &str) -> Result<ParsedQrUri, SyncError> {
    let trimmed = uri.trim();
    let parsed = Url::parse(trimmed)
        .map_err(|e| SyncError::InvalidInput(format!("invalid QR URI: {e}")))?;

    if parsed.scheme() != "localchat-pair" {
        return Err(SyncError::InvalidInput(format!(
            "unsupported QR scheme '{}'",
            parsed.scheme()
        )));
    }
    if parsed.host_str() != Some("v1") {
        return Err(SyncError::InvalidInput(
            "unsupported QR pairing version".into(),
        ));
    }
    if !parsed.path().is_empty() && parsed.path() != "/" {
        return Err(SyncError::InvalidInput("unexpected QR URI path".into()));
    }

    let mut fp_raw: Option<String> = None;
    let mut tok_raw: Option<Zeroizing<String>> = None;
    let mut addr_raw: Option<String> = None;

    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "fp" => {
                if fp_raw.replace(v.into_owned()).is_some() {
                    return Err(SyncError::InvalidInput("duplicate fp parameter".into()));
                }
            }
            "tok" => {
                if tok_raw.replace(Zeroizing::new(v.into_owned())).is_some() {
                    return Err(SyncError::InvalidInput("duplicate tok parameter".into()));
                }
            }
            "addr" => {
                if addr_raw.replace(v.into_owned()).is_some() {
                    return Err(SyncError::InvalidInput("duplicate addr parameter".into()));
                }
            }
            _ => {
                return Err(SyncError::InvalidInput(format!(
                    "unexpected QR URI parameter '{k}'"
                )));
            }
        }
    }

    let fp_str = fp_raw.ok_or_else(|| SyncError::InvalidInput("missing fp parameter".into()))?;
    if fp_str.len() != 64 || !fp_str.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(SyncError::InvalidInput(
            "fp must be 64 hexadecimal characters".into(),
        ));
    }
    let fp_bytes = hex::decode(&fp_str)
        .map_err(|_| SyncError::InvalidInput("invalid hex in fp".into()))?;
    let host_fp: [u8; 32] = fp_bytes
        .try_into()
        .map_err(|_| SyncError::InvalidInput("fp must decode to 32 bytes".into()))?;

    let tok_str = tok_raw.ok_or_else(|| SyncError::InvalidInput("missing tok parameter".into()))?;
    if tok_str.len() != 22 {
        return Err(SyncError::InvalidInput(
            "tok must be 22 base64url characters".into(),
        ));
    }
    let tok_vec = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(tok_str.as_bytes())
            .map_err(|_| SyncError::InvalidInput("invalid base64url in tok".into()))?,
    );
    if tok_vec.len() != 16 {
        return Err(SyncError::InvalidInput(
            "tok must decode to 16 bytes".into(),
        ));
    }
    let mut tok = Zeroizing::new([0u8; 16]);
    tok.copy_from_slice(&tok_vec);

    let addr_str =
        addr_raw.ok_or_else(|| SyncError::InvalidInput("missing addr parameter".into()))?;
    let addr: SocketAddr = addr_str
        .parse()
        .map_err(|_| SyncError::InvalidInput("invalid socket address in addr".into()))?;
    if addr.port() == 0 {
        return Err(SyncError::InvalidInput("addr port must be non-zero".into()));
    }

    Ok(ParsedQrUri { host_fp, tok, addr })
}

/// Derive the 8-character RFC 4648 uppercase Base32 manual code from `tok`:
/// `BASE32_UPPER_NOPAD(SHA-256("manual-v1" || tok))[..8]`.
pub fn derive_manual_code(tok: &[u8; 16]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"manual-v1");
    hasher.update(tok);
    let digest = hasher.finalize();
    let encoded = BASE32_NOPAD.encode(&digest);
    encoded[..8].to_string()
}

/// Normalize and validate a user-entered 8-character RFC 4648 Base32 manual code.
pub fn normalize_manual_code(raw: &str) -> Result<String, SyncError> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.len() != 8 {
        return Err(SyncError::InvalidInput(
            "manual pairing code must be 8 Base32 characters".into(),
        ));
    }
    if !cleaned
        .bytes()
        .all(|b| matches!(b, b'A'..=b'Z' | b'2'..=b'7'))
    {
        return Err(SyncError::InvalidInput(
            "manual pairing code contains invalid Base32 characters".into(),
        ));
    }
    Ok(cleaned)
}

/// Export 32 bytes of TLS keying material bound to the QUIC/TLS 1.3 handshake.
pub fn export_pairing_ekm(conn: &quinn::Connection) -> Result<Zeroizing<[u8; 32]>, SyncError> {
    let mut buf = Zeroizing::new([0u8; 32]);
    conn.export_keying_material(&mut *buf, PAIRING_EXPORTER_LABEL, b"")
        .map_err(|_| SyncError::Tls("TLS keying material export failed".into()))?;
    Ok(buf)
}

fn build_pairing_mac(
    mode: PairingMode,
    secret: &[u8],
    ekm: &[u8; 32],
    peer_fp: &[u8; 32],
    host_fp: &[u8; 32],
) -> Result<HmacSha256, SyncError> {
    let domain: &[u8] = match mode {
        PairingMode::Qr => b"pair-qr-v1",
        PairingMode::Manual => b"pair-manual-v1",
    };
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| SyncError::Tls("failed to initialize HMAC-SHA256".into()))?;
    mac.update(domain);
    mac.update(ekm);
    mac.update(peer_fp);
    mac.update(host_fp);
    Ok(mac)
}

/// Compute the 32-byte pairing `hmac_proof`.
pub fn compute_pairing_hmac(
    mode: PairingMode,
    secret: &[u8],
    ekm: &[u8; 32],
    peer_fp: &[u8; 32],
    host_fp: &[u8; 32],
) -> Result<[u8; 32], SyncError> {
    let mac = build_pairing_mac(mode, secret, ekm, peer_fp, host_fp)?;
    let bytes = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Verify the pairing `hmac_proof` in constant time via `hmac::Mac::verify_slice`.
pub fn verify_pairing_hmac(
    mode: PairingMode,
    secret: &[u8],
    ekm: &[u8; 32],
    peer_fp: &[u8; 32],
    host_fp: &[u8; 32],
    proof: &[u8; 32],
) -> bool {
    match build_pairing_mac(mode, secret, ekm, peer_fp, host_fp) {
        Ok(mac) => mac.verify_slice(proof).is_ok(),
        Err(_) => false,
    }
}

/// Compute the deterministic exporter-bound 6-digit SAS formatted as `"{:03}-{:03}"`.
pub fn compute_sas_code(
    ekm: &[u8; 32],
    host_fp: &[u8; 32],
    peer_fp: &[u8; 32],
    host_device_id: &DeviceId,
    peer_device_id: &DeviceId,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"sas-v1");
    hasher.update(ekm);
    hasher.update(host_fp);
    hasher.update(peer_fp);
    hasher.update(host_device_id);
    hasher.update(peer_device_id);
    let digest = hasher.finalize();
    let raw = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03}-{:03}", raw / 1_000, raw % 1_000)
}

/// Parameters for launching an ephemeral host pairing window.
pub struct PairingHostParams {
    pub bind_ip: IpAddr,
    pub advertise_ip: IpAddr,
    pub local_device_id: DeviceId,
    pub local_display_name: String,
    pub local_cert_der: Vec<u8>,
    pub local_key_pkcs8_der: Zeroizing<Vec<u8>>,
    pub trust_store: Arc<TrustStore>,
    pub ttl: Duration,
    pub confirm_timeout: Duration,
    pub ip_cooldown: Duration,
    pub confirm_tx: mpsc::UnboundedSender<PairingConfirmationRequest>,
    pub event_tx: mpsc::UnboundedSender<PairingTaskEvent>,
}

/// Handle to an active ephemeral pairing host window (`localchat-pair/1`).
pub struct PairingHostHandle {
    pub session_id: String,
    pub ephemeral_port: u16,
    cancel_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl PairingHostHandle {
    pub fn cancel(&self) {
        let _ = self.cancel_tx.send(true);
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

impl Drop for PairingHostHandle {
    fn drop(&mut self) {
        let _ = self.cancel_tx.send(true);
    }
}

/// Handle to an active outgoing client pairing attempt.
pub struct PairingClientHandle {
    pub session_id: String,
    cancel_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl PairingClientHandle {
    pub fn cancel(&self) {
        let _ = self.cancel_tx.send(true);
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

impl Drop for PairingClientHandle {
    fn drop(&mut self) {
        let _ = self.cancel_tx.send(true);
    }
}

#[derive(Default)]
struct IpFailState {
    fails_since_cooldown: u32,
    cooldown_until: Option<Instant>,
}

/// Combined deadline for TLS handshake + `accept_bi` + reading `PairInit` to prevent slowloris
/// starvation of the single active pairing slot.
const PRE_PAIR_INIT_DEADLINE: Duration = Duration::from_secs(5);

/// Per-IP cooldown applied after a pre-`PairInit` timeout (does not consume the 5-attempt cap).
const PRE_PAIR_INIT_COOLDOWN: Duration = Duration::from_secs(5);

enum HostSessionOutcome {
    Success(PairedPeerInfo),
    /// Malformed `PairInit` or invalid HMAC post-handshake (counts toward the 5-attempt cap & IP cooldown).
    PostHandshakeFail { ip: IpAddr, reason: String },
    /// Pre-`PairInit` timeout (applies short per-IP cooldown without consuming global 5-attempt cap).
    PreInitTimeout { ip: IpAddr },
    /// User rejected or confirmation timed out (does NOT count toward the 5-attempt cap).
    UserOrPeerRejected { reason: String },
    /// Pre-`PairInit` drop, busy, or revoked (does NOT count toward the 5-attempt cap).
    NonPenalizingDrop,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

/// Open an ephemeral UDP port `0` dedicated to `localchat-pair/1` for `params.ttl` (default 60 s).
pub fn spawn_pairing_host(
    params: PairingHostParams,
) -> Result<(PairingPayload, PairingHostHandle), SyncError> {
    let server_cfg =
        build_pairing_server_config(&params.local_cert_der, &params.local_key_pkcs8_der)?;
    let bind_addr = SocketAddr::new(params.bind_ip, 0);
    let endpoint = quinn::Endpoint::server(server_cfg, bind_addr)
        .map_err(|e| SyncError::Network(format!("failed to bind ephemeral pairing socket: {e}")))?;

    let ephemeral_port = endpoint
        .local_addr()
        .map_err(|e| SyncError::Network(format!("failed to query pairing local addr: {e}")))?
        .port();

    let host_fp = cert_sha256(&params.local_cert_der);
    let tok = generate_pairing_token();
    let manual_code = derive_manual_code(&tok);
    let advertised_addr = SocketAddr::new(params.advertise_ip, ephemeral_port);
    let qr_uri = format_qr_uri(&host_fp, &tok, advertised_addr);
    let session_id = new_session_id();
    let ttl = if params.ttl.is_zero() {
        Duration::from_secs(PAIRING_TTL_SECS)
    } else {
        params.ttl
    };
    let confirm_timeout = if params.confirm_timeout.is_zero() {
        Duration::from_secs(PAIRING_CONFIRM_TIMEOUT_SECS)
    } else {
        params.confirm_timeout
    };
    let ip_cooldown = params.ip_cooldown;
    let expires_at_ms = now_unix_ms().saturating_add(ttl.as_millis() as u64);

    let payload = PairingPayload {
        session_id: session_id.clone(),
        qr_uri,
        addr: advertised_addr,
        manual_code: manual_code.clone(),
        expires_at_ms,
    };

    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let session_id_task = session_id.clone();

    let task = tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + ttl;
        let active_session = Arc::new(AtomicBool::new(false));
        let in_confirmation = Arc::new(AtomicBool::new(false));
        let (outcome_tx, mut outcome_rx) = mpsc::unbounded_channel::<HostSessionOutcome>();
        let mut ip_fails: HashMap<IpAddr, IpFailState> = HashMap::new();
        let mut post_handshake_fails: u32 = 0;

        let local_display_name = sanitize_display_name(&params.local_display_name);
        let manual_code_secret = Zeroizing::new(manual_code.into_bytes());

        let close_reason: Option<String>;

        loop {
            let allow_ttl_expiry = !in_confirmation.load(Ordering::SeqCst);
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        close_reason = Some("pairing cancelled".to_string());
                        break;
                    }
                }
                _ = tokio::time::sleep_until(deadline), if allow_ttl_expiry => {
                    close_reason = Some("pairing window expired".to_string());
                    break;
                }
                Some(outcome) = outcome_rx.recv() => {
                    active_session.store(false, Ordering::SeqCst);
                    in_confirmation.store(false, Ordering::SeqCst);
                    match outcome {
                        HostSessionOutcome::Success(peer) => {
                            let _ = params.event_tx.send(PairingTaskEvent::Completed {
                                session_id: session_id_task.clone(),
                                peer,
                                is_host: true,
                            });
                            close_reason = None;
                            break;
                        }
                        HostSessionOutcome::PostHandshakeFail { ip, reason } => {
                            post_handshake_fails = post_handshake_fails.saturating_add(1);
                            let entry = ip_fails.entry(ip).or_default();
                            entry.fails_since_cooldown = entry.fails_since_cooldown.saturating_add(1);
                            if entry.fails_since_cooldown >= PAIRING_IP_FAIL_LIMIT {
                                if !ip_cooldown.is_zero() {
                                    entry.cooldown_until = Some(Instant::now() + ip_cooldown);
                                }
                                entry.fails_since_cooldown = 0;
                            }
                            debug!(
                                "pairing post-handshake failure ({post_handshake_fails}/{MAX_PAIRING_ATTEMPTS}): {reason}"
                            );
                            if post_handshake_fails >= MAX_PAIRING_ATTEMPTS {
                                close_reason = Some(
                                    "pairing window closed after maximum failed attempts".to_string()
                                );
                                break;
                            }
                        }
                        HostSessionOutcome::UserOrPeerRejected { reason } => {
                            let _ = params.event_tx.send(PairingTaskEvent::AttemptFailed {
                                session_id: session_id_task.clone(),
                                reason,
                            });
                            // If TTL already elapsed while confirming, close now.
                            if tokio::time::Instant::now() >= deadline {
                                close_reason = Some("pairing window expired".to_string());
                                break;
                            }
                        }
                        HostSessionOutcome::PreInitTimeout { ip } => {
                            let entry = ip_fails.entry(ip).or_default();
                            let timeout_cd = if ip_cooldown.is_zero() {
                                PRE_PAIR_INIT_COOLDOWN
                            } else {
                                ip_cooldown.min(PRE_PAIR_INIT_COOLDOWN)
                            };
                            entry.cooldown_until = Some(Instant::now() + timeout_cd);
                            debug!("pairing pre-PairInit timeout from {ip}; applied {timeout_cd:?} cooldown");
                            if tokio::time::Instant::now() >= deadline {
                                close_reason = Some("pairing window expired".to_string());
                                break;
                            }
                        }
                        HostSessionOutcome::NonPenalizingDrop => {
                            if tokio::time::Instant::now() >= deadline {
                                close_reason = Some("pairing window expired".to_string());
                                break;
                            }
                        }
                    }
                }
                incoming_opt = endpoint.accept() => {
                    let Some(incoming) = incoming_opt else {
                        close_reason = Some("pairing endpoint closed".to_string());
                        break;
                    };
                    let remote_ip = incoming.remote_address().ip();

                    // Check per-IP cooldown first.
                    let in_cooldown = ip_fails
                        .get(&remote_ip)
                        .and_then(|s| s.cooldown_until)
                        .map(|until| Instant::now() < until)
                        .unwrap_or(false);
                    if in_cooldown {
                        incoming.refuse();
                        continue;
                    }

                    // Enforce at most 1 active pairing session at a time.
                    if active_session
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_err()
                    {
                        incoming.refuse();
                        continue;
                    }

                    let tok_clone = tok.clone();
                    let manual_clone = manual_code_secret.clone();
                    let trust_store = Arc::clone(&params.trust_store);
                    let confirm_tx = params.confirm_tx.clone();
                    let outcome_tx_clone = outcome_tx.clone();
                    let in_conf_clone = Arc::clone(&in_confirmation);
                    let session_id_clone = session_id_task.clone();
                    let local_display_clone = local_display_name.clone();
                    let local_device_id = params.local_device_id;
                    let mut session_cancel_rx = cancel_rx.clone();

                    tokio::spawn(async move {
                        let outcome = handle_host_pairing_connection(
                            incoming,
                            remote_ip,
                            host_fp,
                            local_device_id,
                            local_display_clone,
                            tok_clone,
                            manual_clone,
                            trust_store,
                            confirm_timeout,
                            session_id_clone,
                            confirm_tx,
                            in_conf_clone,
                            &mut session_cancel_rx,
                        )
                        .await;
                        let _ = outcome_tx_clone.send(outcome);
                    });
                }
            }
        }

        // Immediately close the ephemeral UDP endpoint.
        let close_code = if close_reason.is_some() {
            ERR_PAIRING_CLOSED
        } else {
            0
        };
        endpoint.close(VarInt::from_u32(close_code), b"pairing finished");
        let _ = tokio::time::timeout(Duration::from_millis(150), endpoint.wait_idle()).await;

        if let Some(reason) = close_reason {
            let _ = params.event_tx.send(PairingTaskEvent::Closed {
                session_id: session_id_task,
                reason,
                is_host: true,
            });
        }
    });

    Ok((
        payload,
        PairingHostHandle {
            session_id,
            ephemeral_port,
            cancel_tx,
            task,
        },
    ))
}

#[allow(clippy::too_many_arguments)]
async fn handle_host_pairing_connection(
    incoming: quinn::Incoming,
    remote_ip: IpAddr,
    host_fp: [u8; 32],
    local_device_id: DeviceId,
    local_display_name: String,
    tok: Zeroizing<[u8; 16]>,
    manual_code_secret: Zeroizing<Vec<u8>>,
    trust_store: Arc<TrustStore>,
    confirm_timeout: Duration,
    session_id: String,
    confirm_tx: mpsc::UnboundedSender<PairingConfirmationRequest>,
    in_confirmation: Arc<AtomicBool>,
    cancel_rx: &mut watch::Receiver<bool>,
) -> HostSessionOutcome {
    // Single combined deadline across TLS handshake + accept_bi + reading PairInit.
    let pre_init_deadline = tokio::time::Instant::now() + PRE_PAIR_INIT_DEADLINE;

    // TLS handshake failure does NOT count toward MAX_PAIRING_ATTEMPTS.
    let conn = match tokio::time::timeout_at(pre_init_deadline, incoming).await {
        Ok(Ok(c)) => c,
        Err(_) => return HostSessionOutcome::PreInitTimeout { ip: remote_ip },
        Ok(Err(_)) => return HostSessionOutcome::NonPenalizingDrop,
    };

    let (peer_cert_der, peer_fp) = match extract_peer_cert_and_fingerprint(&conn) {
        Ok(v) => v,
        Err(_) => {
            conn.close(
                VarInt::from_u32(ERR_PAIRING_AUTH_FAILED),
                b"missing client cert",
            );
            return HostSessionOutcome::NonPenalizingDrop;
        }
    };

    let ekm = match export_pairing_ekm(&conn) {
        Ok(k) => k,
        Err(_) => {
            conn.close(VarInt::from_u32(ERR_PAIRING_AUTH_FAILED), b"ekm failed");
            return HostSessionOutcome::NonPenalizingDrop;
        }
    };

    // Wait for the client's single bidirectional pairing stream within the combined deadline.
    let (mut send, mut recv) = match tokio::time::timeout_at(pre_init_deadline, conn.accept_bi())
        .await
    {
        Ok(Ok(streams)) => streams,
        Err(_) => {
            conn.close(VarInt::from_u32(ERR_PAIRING_CLOSED), b"pre-init timeout");
            return HostSessionOutcome::PreInitTimeout { ip: remote_ip };
        }
        Ok(Err(_)) => {
            conn.close(VarInt::from_u32(ERR_PAIRING_CLOSED), b"no pairing stream");
            return HostSessionOutcome::NonPenalizingDrop;
        }
    };

    // Read PairInit within the combined deadline. Clean EOF / transport drop does NOT penalize;
    // timeout applies a short per-IP cooldown without consuming MAX_PAIRING_ATTEMPTS.
    let first_msg = match tokio::time::timeout_at(
        pre_init_deadline,
        read_frame::<_, PairingMessage>(&mut recv),
    )
    .await
    {
        Ok(Ok(msg)) => msg,
        Err(_) => {
            conn.close(VarInt::from_u32(ERR_PAIRING_CLOSED), b"pre-init timeout");
            return HostSessionOutcome::PreInitTimeout { ip: remote_ip };
        }
        Ok(Err(FrameError::CleanEof)) | Ok(Err(FrameError::Transport(_))) => {
            conn.close(VarInt::from_u32(ERR_PAIRING_CLOSED), b"closed pre-init");
            return HostSessionOutcome::NonPenalizingDrop;
        }
        Ok(Err(FrameError::Protocol { code, message })) => {
            reset_bidi_stream(&mut send, &mut recv, code);
            conn.close(VarInt::from_u32(code), b"malformed PairInit");
            return HostSessionOutcome::PostHandshakeFail {
                ip: remote_ip,
                reason: message,
            };
        }
    };

    let (mode, peer_device_id, peer_raw_name, hmac_proof) = match first_msg {
        PairingMessage::PairInit {
            mode,
            peer_device_id,
            display_name,
            hmac_proof,
        } => (mode, peer_device_id, display_name, hmac_proof),
        _ => {
            reset_bidi_stream(&mut send, &mut recv, ERR_INVALID_FRAME);
            conn.close(
                VarInt::from_u32(ERR_INVALID_FRAME),
                b"expected PairInit",
            );
            return HostSessionOutcome::PostHandshakeFail {
                ip: remote_ip,
                reason: "unexpected message variant before PairInit".into(),
            };
        }
    };

    // Verify HMAC in constant time.
    let secret: &[u8] = match mode {
        PairingMode::Qr => tok.as_slice(),
        PairingMode::Manual => manual_code_secret.as_slice(),
    };
    if !verify_pairing_hmac(mode, secret, &ekm, &peer_fp, &host_fp, &hmac_proof) {
        reset_bidi_stream(&mut send, &mut recv, ERR_PAIRING_AUTH_FAILED);
        conn.close(
            VarInt::from_u32(ERR_PAIRING_AUTH_FAILED),
            b"invalid pairing HMAC",
        );
        return HostSessionOutcome::PostHandshakeFail {
            ip: remote_ip,
            reason: "HMAC verification failed".into(),
        };
    }

    if peer_device_id == local_device_id {
        conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"cannot pair with self");
        return HostSessionOutcome::NonPenalizingDrop;
    }
    if trust_store.is_revoked(&peer_device_id) {
        conn.close(VarInt::from_u32(ERR_REVOKED), b"peer revoked");
        return HostSessionOutcome::NonPenalizingDrop;
    }
    if !trust_store.can_accept_peer(&peer_device_id) {
        conn.close(
            VarInt::from_u32(ERR_PAIRING_CLOSED),
            b"trusted peers limit reached",
        );
        return HostSessionOutcome::UserOrPeerRejected {
            reason: "trusted peers limit reached".into(),
        };
    }

    let peer_display_name = sanitize_display_name(&peer_raw_name);

    // Send PairChallenge.
    if write_frame(
        &mut send,
        &PairingMessage::PairChallenge {
            host_device_id: local_device_id,
            host_display_name: local_display_name,
        },
    )
    .await
    .is_err()
    {
        return HostSessionOutcome::NonPenalizingDrop;
    }

    // Derive deterministic 6-digit SAS and request local user confirmation.
    let sas_code = compute_sas_code(&ekm, &host_fp, &peer_fp, &local_device_id, &peer_device_id);
    in_confirmation.store(true, Ordering::SeqCst);

    let (user_tx, user_rx) = oneshot::channel();
    if confirm_tx
        .send(PairingConfirmationRequest {
            session_id,
            peer_name: peer_display_name.clone(),
            sas_code,
            respond: user_tx,
        })
        .is_err()
    {
        conn.close(VarInt::from_u32(ERR_PAIRING_CLOSED), b"engine dropped");
        return HostSessionOutcome::NonPenalizingDrop;
    }

    // Exchange bidirectional PairCommit within confirm_timeout (30s).
    match exchange_pair_commit(&mut send, &mut recv, user_rx, confirm_timeout, cancel_rx).await {
        Ok(true) => {
            let _ = send.finish();
            // Briefly wait so the peer observes our PairCommit before closing.
            tokio::time::sleep(Duration::from_millis(50)).await;
            conn.close(VarInt::from_u32(0), b"paired");
            HostSessionOutcome::Success(PairedPeerInfo {
                device_id: peer_device_id,
                display_name: peer_display_name,
                cert_sha256: peer_fp,
                cert_der: peer_cert_der,
            })
        }
        Ok(false) => {
            let _ = send.finish();
            tokio::time::sleep(Duration::from_millis(30)).await;
            conn.close(VarInt::from_u32(ERR_PAIRING_CLOSED), b"rejected");
            HostSessionOutcome::UserOrPeerRejected {
                reason: "pairing rejected".into(),
            }
        }
        Err(reason) => {
            conn.close(VarInt::from_u32(ERR_PAIRING_CLOSED), b"confirm failed");
            HostSessionOutcome::UserOrPeerRejected { reason }
        }
    }
}

/// Parameters for launching an outgoing client pairing attempt (QR or manual).
pub struct PairingClientParams {
    pub local_device_id: DeviceId,
    pub local_display_name: String,
    pub local_cert_der: Vec<u8>,
    pub local_key_pkcs8_der: Zeroizing<Vec<u8>>,
    pub trust_store: Arc<TrustStore>,
    pub confirm_timeout: Duration,
    pub confirm_tx: mpsc::UnboundedSender<PairingConfirmationRequest>,
    pub event_tx: mpsc::UnboundedSender<PairingTaskEvent>,
}

/// Target specification for an outgoing pairing attempt.
pub enum PairingClientTarget {
    Qr(ParsedQrUri),
    Manual {
        addr: SocketAddr,
        manual_code: String,
    },
}

/// Spawn an outgoing client pairing task over `localchat-pair/1`.
pub fn spawn_pairing_client(
    params: PairingClientParams,
    target: PairingClientTarget,
) -> Result<PairingClientHandle, SyncError> {
    let (addr, mode, secret, client_cfg) = match target {
        PairingClientTarget::Qr(parsed) => {
            let cfg = build_pairing_qr_client_config(
                &params.local_cert_der,
                &params.local_key_pkcs8_der,
                parsed.host_fp,
            )?;
            (
                parsed.addr,
                PairingMode::Qr,
                Zeroizing::new(parsed.tok.to_vec()),
                cfg,
            )
        }
        PairingClientTarget::Manual { addr, manual_code } => {
            let normalized = normalize_manual_code(&manual_code)?;
            let cfg = build_pairing_manual_client_config(
                &params.local_cert_der,
                &params.local_key_pkcs8_der,
            )?;
            (
                addr,
                PairingMode::Manual,
                Zeroizing::new(normalized.into_bytes()),
                cfg,
            )
        }
    };

    let bind_addr: SocketAddr = if addr.is_ipv6() {
        SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED), 0)
    } else if addr.ip().is_loopback() {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };

    let mut endpoint = quinn::Endpoint::client(bind_addr)
        .map_err(|e| SyncError::Network(format!("failed to create pairing client socket: {e}")))?;
    endpoint.set_default_client_config(client_cfg);

    let session_id = new_session_id();
    let confirm_timeout = if params.confirm_timeout.is_zero() {
        Duration::from_secs(PAIRING_CONFIRM_TIMEOUT_SECS)
    } else {
        params.confirm_timeout
    };
    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let session_id_task = session_id.clone();

    let task = tokio::spawn(async move {
        let result = run_client_pairing(
            &endpoint,
            addr,
            mode,
            secret,
            &params,
            &session_id_task,
            confirm_timeout,
            &mut cancel_rx,
        )
        .await;

        endpoint.close(VarInt::from_u32(0), b"pairing client done");
        let _ = tokio::time::timeout(Duration::from_millis(100), endpoint.wait_idle()).await;

        match result {
            Ok(peer) => {
                let _ = params.event_tx.send(PairingTaskEvent::Completed {
                    session_id: session_id_task,
                    peer,
                    is_host: false,
                });
            }
            Err(reason) => {
                let _ = params.event_tx.send(PairingTaskEvent::Closed {
                    session_id: session_id_task,
                    reason,
                    is_host: false,
                });
            }
        }
    });

    Ok(PairingClientHandle {
        session_id,
        cancel_tx,
        task,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_client_pairing(
    endpoint: &quinn::Endpoint,
    addr: SocketAddr,
    mode: PairingMode,
    secret: Zeroizing<Vec<u8>>,
    params: &PairingClientParams,
    session_id: &str,
    confirm_timeout: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<PairedPeerInfo, String> {
    let connecting = endpoint
        .connect(addr, FIXED_SNI)
        .map_err(|e| format!("pairing connect failed: {e}"))?;

    let conn = tokio::select! {
        _ = cancel_rx.changed() => {
            return Err("pairing cancelled".to_string());
        }
        res = tokio::time::timeout(Duration::from_secs(10), connecting) => {
            match res {
                Ok(Ok(c)) => c,
                Ok(Err(e)) => return Err(format!("pairing handshake failed: {e}")),
                Err(_) => return Err("pairing connection timed out".to_string()),
            }
        }
    };

    let (host_cert_der, host_fp) =
        extract_peer_cert_and_fingerprint(&conn).map_err(|e| e.to_string())?;
    let peer_fp = cert_sha256(&params.local_cert_der);
    let ekm = export_pairing_ekm(&conn).map_err(|e| e.to_string())?;
    let hmac_proof = compute_pairing_hmac(mode, &secret, &ekm, &peer_fp, &host_fp)
        .map_err(|e| e.to_string())?;

    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|e| format!("failed to open pairing stream: {e}"))?;

    write_frame(
        &mut send,
        &PairingMessage::PairInit {
            mode,
            peer_device_id: params.local_device_id,
            display_name: sanitize_display_name(&params.local_display_name),
            hmac_proof,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    let challenge = tokio::select! {
        _ = cancel_rx.changed() => {
            conn.close(VarInt::from_u32(ERR_PAIRING_CLOSED), b"cancelled");
            return Err("pairing cancelled".to_string());
        }
        res = tokio::time::timeout(Duration::from_secs(10), read_frame::<_, PairingMessage>(&mut recv)) => {
            match res {
                Ok(Ok(msg)) => msg,
                Ok(Err(e)) => return Err(format!("pairing challenge failed: {:?}", e)),
                Err(_) => return Err("pairing challenge timed out".to_string()),
            }
        }
    };

    let (host_device_id, host_raw_name) = match challenge {
        PairingMessage::PairChallenge {
            host_device_id,
            host_display_name,
        } => (host_device_id, host_display_name),
        _ => {
            reset_bidi_stream(&mut send, &mut recv, ERR_INVALID_FRAME);
            return Err("unexpected message instead of PairChallenge".to_string());
        }
    };

    if host_device_id == params.local_device_id {
        conn.close(VarInt::from_u32(ERR_INVALID_FRAME), b"cannot pair with self");
        return Err("cannot pair with self".to_string());
    }
    if params.trust_store.is_revoked(&host_device_id) {
        conn.close(VarInt::from_u32(ERR_REVOKED), b"host revoked");
        return Err("host device is revoked".to_string());
    }
    if !params.trust_store.can_accept_peer(&host_device_id) {
        conn.close(
            VarInt::from_u32(ERR_PAIRING_CLOSED),
            b"trusted peers limit reached",
        );
        return Err("trusted peers limit reached".to_string());
    }

    let host_display_name = sanitize_display_name(&host_raw_name);
    let sas_code = compute_sas_code(
        &ekm,
        &host_fp,
        &peer_fp,
        &host_device_id,
        &params.local_device_id,
    );

    let (user_tx, user_rx) = oneshot::channel();
    params
        .confirm_tx
        .send(PairingConfirmationRequest {
            session_id: session_id.to_string(),
            peer_name: host_display_name.clone(),
            sas_code,
            respond: user_tx,
        })
        .map_err(|_| "engine unavailable".to_string())?;

    match exchange_pair_commit(&mut send, &mut recv, user_rx, confirm_timeout, cancel_rx).await {
        Ok(true) => {
            let _ = send.finish();
            tokio::time::sleep(Duration::from_millis(50)).await;
            conn.close(VarInt::from_u32(0), b"paired");
            Ok(PairedPeerInfo {
                device_id: host_device_id,
                display_name: host_display_name,
                cert_sha256: host_fp,
                cert_der: host_cert_der,
            })
        }
        Ok(false) => {
            let _ = send.finish();
            tokio::time::sleep(Duration::from_millis(30)).await;
            conn.close(VarInt::from_u32(ERR_PAIRING_CLOSED), b"rejected");
            Err("pairing rejected".to_string())
        }
        Err(reason) => {
            conn.close(VarInt::from_u32(ERR_PAIRING_CLOSED), b"confirm failed");
            Err(reason)
        }
    }
}

/// Concurrently await the local user's SAS confirmation decision and the peer's `PairCommit`,
/// sending our own `PairCommit` immediately upon local decision. Returns `Ok(true)` ONLY if
/// both sides accept within `confirm_timeout`.
async fn exchange_pair_commit(
    send: &mut quinn::SendStream,
    recv: &mut quinn::RecvStream,
    mut user_rx: oneshot::Receiver<bool>,
    confirm_timeout: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<bool, String> {
    let deadline = tokio::time::Instant::now() + confirm_timeout;
    let mut local_decision: Option<bool> = None;
    let mut remote_decision: Option<bool> = None;

    while local_decision.is_none() || remote_decision.is_none() {
        tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    if local_decision.is_none() {
                        let _ = write_frame(send, &PairingMessage::PairCommit { accepted: false }).await;
                    }
                    return Err("pairing cancelled".to_string());
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                if local_decision.is_none() {
                    let _ = write_frame(send, &PairingMessage::PairCommit { accepted: false }).await;
                }
                return Err("pairing confirmation timed out".to_string());
            }
            res = &mut user_rx, if local_decision.is_none() => {
                let accepted = res.unwrap_or(false);
                local_decision = Some(accepted);
                if let Err(e) = write_frame(send, &PairingMessage::PairCommit { accepted }).await {
                    warn!("failed to send PairCommit: {e}");
                    return Err("failed to send pairing confirmation".to_string());
                }
                if !accepted {
                    return Ok(false);
                }
            }
            res = read_frame::<_, PairingMessage>(recv), if remote_decision.is_none() => {
                match res {
                    Ok(PairingMessage::PairCommit { accepted }) => {
                        remote_decision = Some(accepted);
                        if !accepted {
                            if local_decision.is_none() {
                                let _ = write_frame(send, &PairingMessage::PairCommit { accepted: false }).await;
                            }
                            return Ok(false);
                        }
                    }
                    Ok(_) => {
                        reset_bidi_stream(send, recv, ERR_INVALID_FRAME);
                        return Err("unexpected message during PairCommit".to_string());
                    }
                    Err(e) => {
                        return Err(format!("peer disconnected during confirmation: {:?}", e));
                    }
                }
            }
        }
    }

    Ok(local_decision == Some(true) && remote_decision == Some(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_uri_roundtrip_and_manual_code_format() {
        let host_fp = [0x42u8; 32];
        let tok = generate_pairing_token();
        let addr: SocketAddr = "192.168.1.25:51234".parse().unwrap();

        let uri = format_qr_uri(&host_fp, &tok, addr);
        assert!(uri.starts_with("localchat-pair://v1?fp="));

        let parsed = parse_qr_uri(&uri).unwrap();
        assert_eq!(parsed.host_fp, host_fp);
        assert_eq!(*parsed.tok, *tok);
        assert_eq!(parsed.addr, addr);

        let manual = derive_manual_code(&tok);
        assert_eq!(manual.len(), 8);
        assert_eq!(
            normalize_manual_code(&format!(" {}-{} ", manual[..4].to_lowercase(), &manual[4..]))
                .unwrap(),
            manual
        );
    }

    #[test]
    fn hmac_and_sas_are_deterministic_and_bound() {
        let tok = [0x11u8; 16];
        let ekm = [0x22u8; 32];
        let host_fp = [0x33u8; 32];
        let peer_fp = [0x44u8; 32];
        let host_id = [0x55u8; 16];
        let peer_id = [0x66u8; 16];

        let proof = compute_pairing_hmac(PairingMode::Qr, &tok, &ekm, &peer_fp, &host_fp).unwrap();
        assert!(verify_pairing_hmac(
            PairingMode::Qr,
            &tok,
            &ekm,
            &peer_fp,
            &host_fp,
            &proof
        ));
        assert!(!verify_pairing_hmac(
            PairingMode::Manual,
            &tok,
            &ekm,
            &peer_fp,
            &host_fp,
            &proof
        ));

        let mut wrong_ekm = ekm;
        wrong_ekm[0] ^= 0xFF;
        assert!(!verify_pairing_hmac(
            PairingMode::Qr,
            &tok,
            &wrong_ekm,
            &peer_fp,
            &host_fp,
            &proof
        ));

        let sas1 = compute_sas_code(&ekm, &host_fp, &peer_fp, &host_id, &peer_id);
        let sas2 = compute_sas_code(&wrong_ekm, &host_fp, &peer_fp, &host_id, &peer_id);
        assert_eq!(sas1.len(), 7);
        assert_eq!(sas1.as_bytes()[3], b'-');
        assert_ne!(sas1, sas2);
    }
}
