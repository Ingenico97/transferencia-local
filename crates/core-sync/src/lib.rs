//! Transporte QUIC LAN-only, TLS fijado, descubrimiento mDNS, emparejamiento y sincronización delta.

pub mod discovery;
pub mod error;
pub mod identity;
pub mod pairing;
pub mod protocol;
pub mod sync_engine;
pub mod tls;
pub mod transfer;

pub use discovery::{
    discover_local_lan_ipv4s, is_allowed_lan_ipv4, is_preferred_lan_interface_name,
    is_rfc1918_ipv4, is_virtual_interface_name, mdns_instance_name, select_advertise_ip,
    select_preferred_lan_ipv4, DiscoveredPairingHost, DiscoveredPeer, DiscoveryEvent, MdnsHandle,
    MAX_DISCOVERED_PEERS, MDNS_EVENT_CHANNEL_CAPACITY, MDNS_SERVICE_TYPE,
};
pub use error::{SinkError, SyncError};
pub use identity::{
    cert_sha256, extract_peer_cert_and_fingerprint, fingerprint_eq, generate_ed25519_identity,
    load_tls_credentials, GeneratedIdentity,
};
pub use pairing::{
    derive_manual_code, export_pairing_ekm, format_qr_uri,
    generate_pairing_token, normalize_manual_code, parse_qr_uri,
    PairedPeerInfo, PairingPayload, ParsedQrUri, PAIRING_EXPORTER_LABEL, PAIRING_IP_COOLDOWN,
};
pub use protocol::{
    decode_frame_body, encode_frame, read_frame, reset_bidi_stream, validate_control_message,
    validate_message_record, write_frame, BlobRequest, BlobResponse, ControlMessage, FrameError,
    PairingMessage, PairingMode, DELTA_BATCH_MAX_BYTES, ERR_INVALID_FRAME, ERR_LIMIT_EXCEEDED,
    ERR_PAIRING_AUTH_FAILED, ERR_PAIRING_BUSY, ERR_PAIRING_CLOSED, ERR_REVOKED,
    ERR_UNSUPPORTED_VERSION,
};
pub use sync_engine::{
    BatchDeletion, BlobReader, BlobSink, EngineConfig, EngineEvent, ExternalContent, ExternalMessage,
    ExternalProgress, LocalChatEngine, LocalInfo, PeerInfo,
};
pub use tls::{
    build_pairing_manual_client_config, build_pairing_qr_client_config,
    build_pairing_server_config, build_pairing_transport_config, build_sync_client_config,
    build_sync_client_config_up_to, build_sync_server_config, build_sync_server_config_up_to,
    build_sync_transport_config, negotiated_sync_version, ring_crypto_provider,
    TrustStore,
    TrustedCertEntry, FIXED_SNI, KEEP_ALIVE_INTERVAL, MAX_CONCURRENT_BIDI_STREAMS,
    MAX_CONCURRENT_UNI_STREAMS, MAX_IDLE_TIMEOUT, PAIRING_ALPN, RECEIVE_WINDOW, SEND_WINDOW,
    STREAM_RECEIVE_WINDOW, SYNC_ALPN, SYNC_ALPN_V2, SYNC_ALPN_V3, SYNC_VERSION,
};
pub use transfer::{compute_reader_tail_blake3, hash_blob_reader, DownloadOutcome, TransferConfig, TransferManager};
