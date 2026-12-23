use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use core_storage::{sanitize_display_name, DeviceId, PROTOCOL_VERSION};
use mdns_sd::{DaemonEvent, IfKind, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::error::SyncError;

/// mDNS-SD service type announced and browsed on the local LAN.
pub const MDNS_SERVICE_TYPE: &str = "_localchat._udp.local.";

/// Maximum number of discovered peers tracked in memory to prevent unauthenticated LAN floods.
pub const MAX_DISCOVERED_PEERS: usize = 64;

/// Capacity of the bounded mDNS event channel. Overflow events are dropped under flood conditions.
pub const MDNS_EVENT_CHANNEL_CAPACITY: usize = 128;

/// Peer discovered on the LAN via mDNS or injected for tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPeer {
    pub device_id: DeviceId,
    pub display_name: Option<String>,
    pub sync_addr: SocketAddr,
    pub pair_addr: Option<SocketAddr>,
}

/// A pairing host discovered via mDNS TXT `pair_port`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPairingHost {
    pub device_id: DeviceId,
    pub display_name: String,
    pub pair_addr: SocketAddr,
}

/// Events produced by the LAN discovery task.
#[derive(Debug, Clone)]
pub enum DiscoveryEvent {
    PeerDiscovered(DiscoveredPeer),
    PeerRemoved { device_id: DeviceId },
}

/// Returns `true` if `ip` belongs to an RFC 1918 private IPv4 address range
/// (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`).
pub fn is_rfc1918_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

/// Returns `true` if `ip` is a permitted local-network IPv4 address (RFC 1918 or link-local
/// `169.254.0.0/16`). Public internet addresses are always rejected.
pub fn is_allowed_lan_ipv4(ip: Ipv4Addr) -> bool {
    is_rfc1918_ipv4(ip) || ip.is_link_local()
}

/// Returns `true` if an interface name appears to belong to a virtual/VPN/container adapter
/// (WSL, Hyper-V, Docker, VirtualBox, VMware, VPN, loopback, etc.).
pub fn is_virtual_interface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    const VIRTUAL_KEYWORDS: &[&str] = &[
        "wsl",
        "vethernet",
        "hyper-v",
        "hyperv",
        "docker",
        "br-",
        "veth",
        "vmnet",
        "vmware",
        "vbox",
        "virtual",
        "tailscale",
        "wireguard",
        "zerotier",
        "hamachi",
        "openvpn",
        "vpn",
        "loopback",
        "teredo",
        "isatap",
        "utun",
        "tun",
        "tap",
        "wg",
        "cni",
        "flannel",
        "podman",
    ];
    VIRTUAL_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// Returns `true` if an interface name indicates a physical Wi-Fi or Ethernet LAN adapter.
pub fn is_preferred_lan_interface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if is_virtual_interface_name(&lower) {
        return false;
    }
    const PREFERRED_KEYWORDS: &[&str] = &[
        "wi-fi",
        "wifi",
        "wlan",
        "wireless",
        "ethernet",
        "eth",
        "en0",
        "en1",
        "enp",
        "eno",
        "wlp",
        "wlo",
    ];
    PREFERRED_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn ipv4_subnet_score(ip: Ipv4Addr) -> u8 {
    let [a, b, c, d] = ip.octets();
    // Prefer typical home/office LAN ranges; deprioritize common virtual bridge defaults
    // (192.168.56.x VirtualBox, 192.168.122.x libvirt, 172.16..31.*.1 WSL/Hyper-V/Docker gateways).
    if a == 192 && b == 168 {
        if c == 56 || c == 122 {
            15
        } else if d == 1 {
            50
        } else {
            90
        }
    } else if a == 10 {
        if d == 1 {
            45
        } else {
            80
        }
    } else if a == 172 && (16..=31).contains(&b) {
        if d == 1 {
            10
        } else {
            60
        }
    } else {
        0
    }
}

/// Select the preferred RFC 1918 IPv4 address from `(interface_name, ipv4)` candidates,
/// prioritizing physical Wi-Fi/Ethernet adapters over virtual adapters.
pub fn select_preferred_lan_ipv4(candidates: &[(String, Ipv4Addr)]) -> Option<Ipv4Addr> {
    candidates
        .iter()
        .filter(|(_, ip)| is_rfc1918_ipv4(*ip))
        .max_by_key(|(name, ip)| {
            let iface_rank: u8 = if is_preferred_lan_interface_name(name) {
                3
            } else if !is_virtual_interface_name(name) {
                2
            } else {
                0
            };
            (iface_rank, ipv4_subnet_score(*ip))
        })
        .map(|(_, ip)| *ip)
}

/// Probe the OS kernel routing table (sending zero packets) via UDP `connect` to
/// discover active local RFC 1918 IPv4 addresses. On Windows and Android, kernel
/// interface metrics naturally prefer the active Wi-Fi/Ethernet adapter over virtual adapters.
fn probe_routed_rfc1918_ipv4s() -> Vec<Ipv4Addr> {
    // Only RFC 1918 & LAN multicast targets — no external/public IPs, and UDP connect emits 0 packets.
    const PROBE_TARGETS: &[&str] = &[
        "192.168.255.254:1",
        "10.255.255.254:1",
        "172.16.255.254:1",
        "224.0.0.251:5353",
        "192.168.0.1:1",
        "192.168.1.1:1",
        "10.0.0.1:1",
    ];
    let mut found = Vec::new();
    for target in PROBE_TARGETS {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(target).is_ok() {
                if let Ok(SocketAddr::V4(v4)) = sock.local_addr() {
                    let ip = *v4.ip();
                    if is_rfc1918_ipv4(ip) && !found.contains(&ip) {
                        found.push(ip);
                    }
                }
            }
        }
    }
    found
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn read_proc_fib_trie_rfc1918() -> Vec<Ipv4Addr> {
    let Ok(content) = std::fs::read_to_string("/proc/net/fib_trie") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let lines: Vec<&str> = content.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        if line.contains("/32 host LOCAL") && idx > 0 {
            if let Some(ip_str) = lines[idx - 1].split_whitespace().last() {
                if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                    if is_rfc1918_ipv4(ip) && !found.contains(&ip) {
                        found.push(ip);
                    }
                }
            }
        }
    }
    found
}

/// Return ranked local RFC 1918 IPv4 addresses, preferring the active default-route
/// Wi-Fi/Ethernet interface over virtual adapters.
pub fn discover_local_lan_ipv4s(extra_observed: &[Ipv4Addr]) -> Vec<Ipv4Addr> {
    let routed = probe_routed_rfc1918_ipv4s();
    let primary_route = routed.first().copied();

    let mut set = HashSet::new();
    let mut all = Vec::new();

    for ip in routed.into_iter().chain(extra_observed.iter().copied()) {
        if is_rfc1918_ipv4(ip) && set.insert(ip) {
            all.push(ip);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        for ip in read_proc_fib_trie_rfc1918() {
            if is_rfc1918_ipv4(ip) && set.insert(ip) {
                all.push(ip);
            }
        }
    }

    all.sort_by_key(|ip| {
        let is_primary = u8::from(Some(*ip) == primary_route);
        std::cmp::Reverse((is_primary, ipv4_subnet_score(*ip)))
    });
    all
}

/// Select the IP address to advertise in mDNS / pairing QR URIs.
///
/// Honors an explicit user override (`advertise_ip`), otherwise selects the best
/// RFC 1918 LAN IPv4 address, falling back to `127.0.0.1` if offline.
pub fn select_advertise_ip(override_ip: Option<&str>, extra_observed: &[Ipv4Addr]) -> IpAddr {
    if let Some(raw) = override_ip {
        if let Ok(ip) = raw.trim().parse::<IpAddr>() {
            return ip;
        }
    }
    discover_local_lan_ipv4s(extra_observed)
        .into_iter()
        .next()
        .map(IpAddr::V4)
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

/// Build the mDNS instance name `lc-<first 12 lowercase hex chars of device_id>`.
pub fn mdns_instance_name(device_id: &DeviceId) -> String {
    format!("lc-{}", hex::encode(&device_id[..6]))
}

fn build_service_info(
    device_id: &DeviceId,
    display_name: &str,
    sync_port: u16,
    advertise_ip: IpAddr,
    pair_port: Option<u16>,
) -> Result<ServiceInfo, SyncError> {
    let instance = mdns_instance_name(device_id);
    let host_name = format!("{instance}.local.");
    let mut props: Vec<(String, String)> = vec![
        ("id".to_string(), hex::encode(device_id)),
        ("v".to_string(), PROTOCOL_VERSION.to_string()),
        ("port".to_string(), sync_port.to_string()),
        ("name".to_string(), sanitize_display_name(display_name)),
    ];
    if let Some(pp) = pair_port {
        props.push(("pair_port".to_string(), pp.to_string()));
    }
    let prop_refs: Vec<(&str, &str)> = props
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    ServiceInfo::new(
        MDNS_SERVICE_TYPE,
        &instance,
        &host_name,
        advertise_ip,
        sync_port,
        &prop_refs[..],
    )
    .map_err(|e| SyncError::Network(format!("failed to construct mDNS ServiceInfo: {e}")))
}

fn parse_device_id_hex(hex_str: &str) -> Option<DeviceId> {
    if hex_str.len() != 32 {
        return None;
    }
    let bytes = hex::decode(hex_str).ok()?;
    let arr: [u8; 16] = bytes.try_into().ok()?;
    Some(arr)
}

fn parse_resolved_service(
    info: &ServiceInfo,
    local_device_id: &DeviceId,
) -> Option<DiscoveredPeer> {
    let id_hex = info.get_property_val_str("id")?;
    let device_id = parse_device_id_hex(id_hex)?;

    // Strictly filter self-discovery.
    if device_id == *local_device_id {
        return None;
    }

    // Require protocol version == 1.
    let v_str = info.get_property_val_str("v")?;
    if v_str.parse::<u8>().ok()? != PROTOCOL_VERSION {
        return None;
    }

    let sync_port = info
        .get_property_val_str("port")
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or_else(|| info.get_port());
    if sync_port == 0 {
        return None;
    }

    let pair_port = info
        .get_property_val_str("pair_port")
        .and_then(|p| p.parse::<u16>().ok())
        .filter(|&p| p > 0);

    let display_name = info
        .get_property_val_str("name")
        .map(sanitize_display_name);

    // Accept ONLY RFC 1918 or link-local IPv4 addresses (never public internet or arbitrary IPv6).
    let v4_addrs: Vec<Ipv4Addr> = info.get_addresses_v4().into_iter().copied().collect();
    let best_ip: IpAddr = v4_addrs
        .into_iter()
        .filter(|ip| is_allowed_lan_ipv4(*ip))
        .max_by_key(|ip| {
            if is_rfc1918_ipv4(*ip) {
                ipv4_subnet_score(*ip) + 10
            } else {
                1
            }
        })
        .map(IpAddr::V4)?;

    let sync_addr = SocketAddr::new(best_ip, sync_port);
    let pair_addr = pair_port.map(|pp| SocketAddr::new(best_ip, pp));

    Some(DiscoveredPeer {
        device_id,
        display_name,
        sync_addr,
        pair_addr,
    })
}

/// Active mDNS-SD discovery handle that announces this node and browses for LAN peers.
pub struct MdnsHandle {
    daemon: ServiceDaemon,
    fullname: String,
    local_device_id: DeviceId,
    display_name: String,
    advertise_ip: IpAddr,
    observed_ips: Arc<RwLock<Vec<Ipv4Addr>>>,
    browse_task: JoinHandle<()>,
    monitor_task: JoinHandle<()>,
}

impl MdnsHandle {
    /// Start the `mdns-sd` daemon, announce `_localchat._udp.local.`, and browse for peers.
    pub fn start(
        local_device_id: DeviceId,
        display_name: String,
        sync_port: u16,
        advertise_ip: IpAddr,
        pair_port: Option<u16>,
    ) -> Result<(Self, mpsc::Receiver<DiscoveryEvent>), SyncError> {
        let daemon = ServiceDaemon::new()
            .map_err(|e| SyncError::Network(format!("failed to start mDNS daemon: {e}")))?;

        // Restrict mDNS to IPv4 LAN interfaces.
        if let Err(e) = daemon.disable_interface(IfKind::IPv6) {
            debug!("could not disable IPv6 on mDNS daemon: {e}");
        }

        let service_info = build_service_info(
            &local_device_id,
            &display_name,
            sync_port,
            advertise_ip,
            pair_port,
        )?;
        let fullname = service_info.get_fullname().to_string();

        daemon
            .register(service_info)
            .map_err(|e| SyncError::Network(format!("failed to register mDNS service: {e}")))?;

        let browse_rx = daemon
            .browse(MDNS_SERVICE_TYPE)
            .map_err(|e| SyncError::Network(format!("failed to browse mDNS service: {e}")))?;

        let observed_ips = Arc::new(RwLock::new(Vec::<Ipv4Addr>::new()));
        let observed_for_mon = Arc::clone(&observed_ips);
        let monitor_task = match daemon.monitor() {
            Ok(mon_rx) => tokio::spawn(async move {
                while let Ok(evt) = mon_rx.recv_async().await {
                    match evt {
                        DaemonEvent::IpAdd(IpAddr::V4(v4)) if is_rfc1918_ipv4(v4) => {
                            if let Ok(mut guard) = observed_for_mon.write() {
                                if !guard.contains(&v4) {
                                    guard.push(v4);
                                }
                            }
                        }
                        DaemonEvent::IpDel(IpAddr::V4(v4)) => {
                            if let Ok(mut guard) = observed_for_mon.write() {
                                guard.retain(|ip| *ip != v4);
                            }
                        }
                        _ => {}
                    }
                }
            }),
            Err(e) => {
                debug!("mDNS monitor unavailable: {e}");
                tokio::spawn(async {})
            }
        };

        let (event_tx, event_rx) = mpsc::channel(MDNS_EVENT_CHANNEL_CAPACITY);
        let browse_task = tokio::spawn(async move {
            let mut fullname_to_id: HashMap<String, DeviceId> = HashMap::new();
            while let Ok(evt) = browse_rx.recv_async().await {
                match evt {
                    ServiceEvent::ServiceResolved(info) => {
                        if let Some(peer) = parse_resolved_service(&info, &local_device_id) {
                            let fullname = info.get_fullname().to_string();
                            if !fullname_to_id.contains_key(&fullname)
                                && fullname_to_id.len() >= MAX_DISCOVERED_PEERS
                            {
                                if let Some(evict_key) = fullname_to_id.keys().next().cloned() {
                                    fullname_to_id.remove(&evict_key);
                                }
                            }
                            fullname_to_id.insert(fullname, peer.device_id);
                            match event_tx.try_send(DiscoveryEvent::PeerDiscovered(peer)) {
                                Ok(()) => {}
                                Err(mpsc::error::TrySendError::Full(_)) => {
                                    debug!("mDNS event channel full; dropping PeerDiscovered");
                                }
                                Err(mpsc::error::TrySendError::Closed(_)) => break,
                            }
                        }
                    }
                    ServiceEvent::ServiceRemoved(_ty, removed_fullname) => {
                        if let Some(device_id) = fullname_to_id.remove(&removed_fullname) {
                            match event_tx.try_send(DiscoveryEvent::PeerRemoved { device_id }) {
                                Ok(()) => {}
                                Err(mpsc::error::TrySendError::Full(_)) => {
                                    debug!("mDNS event channel full; dropping PeerRemoved");
                                }
                                Err(mpsc::error::TrySendError::Closed(_)) => break,
                            }
                        }
                    }
                    ServiceEvent::SearchStopped(_) => break,
                    _ => {}
                }
            }
        });

        Ok((
            Self {
                daemon,
                fullname,
                local_device_id,
                display_name,
                advertise_ip,
                observed_ips,
                browse_task,
                monitor_task,
            },
            event_rx,
        ))
    }

    /// Update the mDNS TXT record (e.g. adding or removing `pair_port` when pairing opens/closes).
    pub fn update_announcement(
        &self,
        sync_port: u16,
        pair_port: Option<u16>,
    ) -> Result<(), SyncError> {
        let info = build_service_info(
            &self.local_device_id,
            &self.display_name,
            sync_port,
            self.advertise_ip,
            pair_port,
        )?;
        self.daemon
            .register(info)
            .map_err(|e| SyncError::Network(format!("failed to update mDNS announcement: {e}")))
    }

    /// Return any RFC 1918 IPv4 addresses observed by the mDNS daemon.
    pub fn observed_ipv4s(&self) -> Vec<Ipv4Addr> {
        self.observed_ips
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Unregister the service and shut down the background mDNS daemon.
    pub fn shutdown(self) {
        self.browse_task.abort();
        self.monitor_task.abort();
        let _ = self.daemon.stop_browse(MDNS_SERVICE_TYPE);
        if let Ok(rx) = self.daemon.unregister(&self.fullname) {
            let _ = rx.recv_timeout(Duration::from_millis(200));
        }
        match self.daemon.shutdown() {
            Ok(rx) => {
                let _ = rx.recv_timeout(Duration::from_millis(300));
            }
            Err(e) => warn!("error shutting down mDNS daemon: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc1918_classification() {
        assert!(is_rfc1918_ipv4(Ipv4Addr::new(10, 0, 0, 5)));
        assert!(is_rfc1918_ipv4(Ipv4Addr::new(172, 16, 0, 1)));
        assert!(is_rfc1918_ipv4(Ipv4Addr::new(172, 31, 255, 254)));
        assert!(is_rfc1918_ipv4(Ipv4Addr::new(192, 168, 1, 42)));

        assert!(!is_rfc1918_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_rfc1918_ipv4(Ipv4Addr::new(169, 254, 1, 2)));
        assert!(!is_rfc1918_ipv4(Ipv4Addr::new(172, 15, 0, 1)));
        assert!(!is_rfc1918_ipv4(Ipv4Addr::new(172, 32, 0, 1)));
        assert!(!is_rfc1918_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(!is_rfc1918_ipv4(Ipv4Addr::new(8, 8, 8, 8)));
    }

    #[test]
    fn prefers_wifi_ethernet_over_virtual_adapters() {
        let candidates = vec![
            (
                "vEthernet (WSL (Hyper-V firewall))".to_string(),
                Ipv4Addr::new(172, 24, 112, 1),
            ),
            ("docker0".to_string(), Ipv4Addr::new(172, 17, 0, 1)),
            ("Tailscale".to_string(), Ipv4Addr::new(100, 77, 1, 2)),
            ("Wi-Fi".to_string(), Ipv4Addr::new(192, 168, 1, 55)),
        ];
        assert_eq!(
            select_preferred_lan_ipv4(&candidates),
            Some(Ipv4Addr::new(192, 168, 1, 55))
        );
    }

    #[test]
    fn mdns_instance_name_uses_first_12_hex() {
        let id: DeviceId = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(mdns_instance_name(&id), "lc-0123456789ab");
    }

    #[test]
    fn parse_resolved_service_rejects_public_ips_and_accepts_lan() {
        let local_id: DeviceId = [0xAA; 16];
        let remote_id: DeviceId = [0xBB; 16];
        let id_hex = hex::encode(remote_id);
        let props = [
            ("id", id_hex.as_str()),
            ("v", "1"),
            ("port", "41720"),
            ("name", "PeerLAN"),
        ];

        // Public IPv4 must be rejected.
        let public_info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            "lc-bbbbbbbbbbbb",
            "peer-pub.local.",
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            41720,
            &props[..],
        )
        .unwrap();
        assert!(parse_resolved_service(&public_info, &local_id).is_none());

        // RFC 1918 IPv4 must be accepted.
        let lan_info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            "lc-bbbbbbbbbbbb",
            "peer-lan.local.",
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 99)),
            41720,
            &props[..],
        )
        .unwrap();
        let parsed = parse_resolved_service(&lan_info, &local_id).unwrap();
        assert_eq!(parsed.device_id, remote_id);
        assert_eq!(
            parsed.sync_addr,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 99)), 41720)
        );
        assert!(is_allowed_lan_ipv4(Ipv4Addr::new(169, 254, 10, 2)));
        assert!(!is_allowed_lan_ipv4(Ipv4Addr::new(1, 1, 1, 1)));
    }
}
