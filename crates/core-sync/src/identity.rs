use core_storage::{DeviceId, MAX_CERT_DER_BYTES};
use rcgen::{
    date_time_ymd, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyPair,
    KeyUsagePurpose, PKCS_ED25519,
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::error::SyncError;
use crate::tls::FIXED_SNI;

/// Freshly generated Ed25519 identity keypair and self-signed X.509 certificate.
#[derive(Clone)]
pub struct GeneratedIdentity {
    /// Private key encoded as PKCS#8 DER, zeroized on drop.
    pub key_pkcs8_der: Zeroizing<Vec<u8>>,
    /// Self-signed X.509 certificate in DER format.
    pub cert_der: Vec<u8>,
    /// SHA-256 fingerprint of `cert_der`.
    pub cert_sha256: [u8; 32],
}

impl std::fmt::Debug for GeneratedIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedIdentity")
            .field("key_pkcs8_der", &"<redacted>")
            .field("cert_der_len", &self.cert_der.len())
            .field("cert_sha256", &hex::encode(self.cert_sha256))
            .finish()
    }
}

/// Generate a new Ed25519 keypair and self-signed X.509 certificate using `rcgen` (`PKCS_ED25519`).
///
/// The certificate covers [`FIXED_SNI`] (`"localchat.internal"`) and is valid for both
/// TLS server and client authentication. Calendar validity spans 1975..4096, and custom
/// TLS verifiers also ignore `notBefore`/`notAfter` to tolerate arbitrarily skewed clocks.
pub fn generate_ed25519_identity(device_id: &DeviceId) -> Result<GeneratedIdentity, SyncError> {
    let key_pair = KeyPair::generate_for(&PKCS_ED25519)
        .map_err(|e| SyncError::Tls(format!("failed to generate Ed25519 keypair: {e}")))?;

    let mut params = CertificateParams::new(vec![FIXED_SNI.to_string()])
        .map_err(|e| SyncError::Tls(format!("failed to build certificate params: {e}")))?;

    let mut dn = DistinguishedName::new();
    dn.push(
        DnType::CommonName,
        format!("localchat-{}", hex::encode(&device_id[..6])),
    );
    params.distinguished_name = dn;
    params.not_before = date_time_ymd(1975, 1, 1);
    params.not_after = date_time_ymd(4096, 1, 1);
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];

    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| SyncError::Tls(format!("failed to self-sign Ed25519 certificate: {e}")))?;

    let cert_der = cert.der().as_ref().to_vec();
    if cert_der.len() > MAX_CERT_DER_BYTES {
        return Err(SyncError::LimitExceeded(format!(
            "generated certificate size {} exceeds {}",
            cert_der.len(),
            MAX_CERT_DER_BYTES
        )));
    }

    let key_pkcs8_der = Zeroizing::new(key_pair.serialize_der());
    let cert_sha256 = cert_sha256(&cert_der);

    Ok(GeneratedIdentity {
        key_pkcs8_der,
        cert_der,
        cert_sha256,
    })
}

/// Compute the SHA-256 fingerprint of a DER-encoded X.509 certificate.
pub fn cert_sha256(cert_der: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(cert_der);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Constant-time comparison of two 32-byte SHA-256 certificate fingerprints.
pub fn fingerprint_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    bool::from(a.ct_eq(b))
}

/// Convert raw DER bytes into `rustls_pki_types` certificate chain and PKCS#8 private key.
pub fn load_tls_credentials(
    cert_der: &[u8],
    key_pkcs8_der: &[u8],
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), SyncError> {
    if cert_der.is_empty() || cert_der.len() > MAX_CERT_DER_BYTES {
        return Err(SyncError::Tls(format!(
            "invalid local certificate length: {}",
            cert_der.len()
        )));
    }
    if key_pkcs8_der.is_empty() {
        return Err(SyncError::Tls("empty local PKCS#8 private key".into()));
    }
    let certs = vec![CertificateDer::from(cert_der.to_vec())];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pkcs8_der.to_vec()));
    Ok((certs, key))
}

/// Extract the peer's end-entity certificate DER bytes and SHA-256 fingerprint
/// from an established `quinn::Connection`.
pub fn extract_peer_cert_and_fingerprint(
    conn: &quinn::Connection,
) -> Result<(Vec<u8>, [u8; 32]), SyncError> {
    let identity = conn
        .peer_identity()
        .ok_or_else(|| SyncError::Tls("peer presented no TLS certificate".into()))?;
    let certs = identity
        .downcast::<Vec<CertificateDer<'static>>>()
        .map_err(|_| SyncError::Tls("unexpected peer_identity type".into()))?;
    let leaf = certs
        .first()
        .ok_or_else(|| SyncError::Tls("peer certificate chain is empty".into()))?;
    let der = leaf.as_ref();
    if der.is_empty() || der.len() > MAX_CERT_DER_BYTES {
        return Err(SyncError::LimitExceeded(format!(
            "peer certificate size {} exceeds {}",
            der.len(),
            MAX_CERT_DER_BYTES
        )));
    }
    let fp = cert_sha256(der);
    Ok((der.to_vec(), fp))
}
