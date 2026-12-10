//! UDP LAN broadcast and multicast discovery (`KIU_LAN_V1`) for direct TCP
//! local wireless rooms.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use zakuro_core::room::PROTOCOL_VERSION;

pub const LAN_DISCOVERY_PORT: u16 = 24874;
pub const LAN_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 75, 73);
pub const LAN_MAGIC: &str = "KIU_LAN_V1";

const ANNOUNCE_INTERVAL: Duration = Duration::from_millis(1500);
const EXPIRY_AGE: Duration = Duration::from_secs(5);
const POLL_STEP: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanBeacon {
    pub magic: String,
    pub nonce: u64,
    pub room_name: String,
    pub host_nickname: String,
    pub tcp_port: u16,
    pub player_count: usize,
    pub max_players: usize,
    pub has_password: bool,
    pub game_name: String,
    pub protocol_version: u32,
}

#[derive(Debug, Clone)]
pub struct DiscoveredLanRoom {
    pub beacon: LanBeacon,
    pub host_ip: Ipv4Addr,
    pub last_seen: Instant,
}

impl DiscoveredLanRoom {
    pub fn connect_address(&self) -> String {
        format!("{}:{}", self.host_ip, self.beacon.tcp_port)
    }
}

/// Generates a per-host random-ish 64-bit nonce using time and address entropy.
pub fn new_lan_nonce() -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    RandomState::new().build_hasher().finish()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LanInterface {
    local_ip: Ipv4Addr,
    broadcast_ip: Option<Ipv4Addr>,
}

/// Computes the directed subnet broadcast IPv4 address for `(local_ip, netmask)`,
/// returning `None` for degenerate masks (`0.0.0.0` or `255.255.255.255`).
fn subnet_broadcast(local_ip: Ipv4Addr, netmask: Ipv4Addr) -> Option<Ipv4Addr> {
    let mask = u32::from(netmask);
    if mask == 0 || mask == u32::MAX {
        return None;
    }
    let bcast = Ipv4Addr::from(u32::from(local_ip) | !mask);
    (!bcast.is_loopback() && !bcast.is_unspecified() && bcast != local_ip).then_some(bcast)
}

/// Probes the OS routing table via a non-transmitting UDP `connect` to discover
/// the primary outbound LAN IPv4 address (and fallback `/24` directed broadcast).
fn probe_primary_lan_ipv4() -> Option<LanInterface> {
    let sock = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    for target in ["192.0.2.1:80", "192.168.1.1:80", "10.255.255.255:80"] {
        if sock.connect(target).is_ok() {
            if let Ok(std::net::SocketAddr::V4(local)) = sock.local_addr() {
                let ip = *local.ip();
                if !ip.is_loopback() && !ip.is_unspecified() {
                    let bcast = subnet_broadcast(ip, Ipv4Addr::new(255, 255, 255, 0));
                    return Some(LanInterface { local_ip: ip, broadcast_ip: bcast });
                }
            }
        }
    }
    None
}

/// Enumerates active, non-loopback IPv4 LAN interfaces so macOS/BSD and multi-homed
/// Linux/Windows machines advertise and listen on the actual Wi-Fi/Ethernet interface
/// (e.g. `en0`, `wlo1`) rather than letting `255.255.255.255` or unset `IP_MULTICAST_IF`
/// silently route out `lo0`, `awdl0`, `docker0`, or a VPN tunnel.
fn active_lan_ipv4_interfaces() -> Vec<LanInterface> {
    let mut out = Vec::new();
    #[cfg(all(unix, not(target_os = "android")))]
    {
        let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `getifaddrs` writes a valid linked list head into `addrs` on return 0,
        // and we release it unconditionally with `freeifaddrs` before leaving the block.
        if unsafe { libc::getifaddrs(&mut addrs) } == 0 && !addrs.is_null() {
            let mut cur = addrs;
            while !cur.is_null() {
                let ifa = unsafe { &*cur };
                cur = ifa.ifa_next;
                let flags = ifa.ifa_flags as i32;
                if (flags & libc::IFF_UP) == 0 || (flags & libc::IFF_LOOPBACK) != 0 {
                    continue;
                }
                if ifa.ifa_addr.is_null() {
                    continue;
                }
                let family = unsafe { (*ifa.ifa_addr).sa_family as i32 };
                if family != libc::AF_INET {
                    continue;
                }
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                let local_ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if local_ip.is_loopback() || local_ip.is_unspecified() {
                    continue;
                }
                let broadcast_ip = if !ifa.ifa_netmask.is_null()
                    && unsafe { (*ifa.ifa_netmask).sa_family as i32 } == libc::AF_INET
                {
                    let mask_sin = unsafe { &*(ifa.ifa_netmask as *const libc::sockaddr_in) };
                    let mask = Ipv4Addr::from(u32::from_be(mask_sin.sin_addr.s_addr));
                    subnet_broadcast(local_ip, mask)
                } else {
                    None
                };
                if !out.iter().any(|existing: &LanInterface| existing.local_ip == local_ip) {
                    out.push(LanInterface { local_ip, broadcast_ip });
                }
            }
            unsafe { libc::freeifaddrs(addrs) };
        }
    }
    if out.is_empty() {
        if let Some(primary) = probe_primary_lan_ipv4() {
            out.push(primary);
        }
    }
    out
}

/// Periodically broadcasts a hosted TCP room's metadata onto the local LAN.
pub struct LanAdvertiser {
    nonce: u64,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<LanBeacon>>,
    thread: Option<JoinHandle<()>>,
}

impl LanAdvertiser {
    pub fn start(mut beacon: LanBeacon) -> Self {
        beacon.magic = LAN_MAGIC.to_owned();
        beacon.protocol_version = PROTOCOL_VERSION;
        let nonce = beacon.nonce;
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(beacon));

        let th_stop = stop.clone();
        let th_state = state.clone();
        let thread = std::thread::Builder::new()
            .name("lan advertise".into())
            .spawn(move || {
                let Ok(sock) = UdpSocket::bind(("0.0.0.0", 0)) else {
                    log::warn!("lan discovery: could not bind advertiser UDP socket");
                    return;
                };
                let _ = sock.set_broadcast(true);
                let _ = sock.set_multicast_loop_v4(true);
                let broadcast_dest = SocketAddrV4::new(Ipv4Addr::BROADCAST, LAN_DISCOVERY_PORT);
                let multicast_dest = SocketAddrV4::new(LAN_MULTICAST_ADDR, LAN_DISCOVERY_PORT);

                let mut last_sent = Instant::now() - ANNOUNCE_INTERVAL;
                let mut warned_send_failure = false;
                while !th_stop.load(Ordering::Acquire) {
                    if last_sent.elapsed() >= ANNOUNCE_INTERVAL {
                        if let Ok(snapshot) = th_state.lock().map(|g| g.clone()) {
                            if let Ok(payload) = serde_json::to_vec(&snapshot) {
                                let mut any_ok = false;
                                if sock.send_to(&payload, broadcast_dest).is_ok() {
                                    any_ok = true;
                                }
                                let ifaces = active_lan_ipv4_interfaces();
                                if ifaces.is_empty() {
                                    if sock.send_to(&payload, multicast_dest).is_ok() {
                                        any_ok = true;
                                    }
                                } else {
                                    for iface in &ifaces {
                                        if let Some(bcast) = iface.broadcast_ip {
                                            if sock
                                                .send_to(&payload, SocketAddrV4::new(bcast, LAN_DISCOVERY_PORT))
                                                .is_ok()
                                            {
                                                any_ok = true;
                                            }
                                        }
                                        let _ = SockRef::from(&sock).set_multicast_if_v4(&iface.local_ip);
                                        if sock.send_to(&payload, multicast_dest).is_ok() {
                                            any_ok = true;
                                        }
                                    }
                                }
                                if !any_ok && !warned_send_failure {
                                    warned_send_failure = true;
                                    log::warn!("lan discovery: failed to send LAN beacon on any interface (check local network / firewall permission)");
                                } else if any_ok {
                                    warned_send_failure = false;
                                }
                            }
                        }
                        last_sent = Instant::now();
                    }
                    std::thread::sleep(POLL_STEP);
                }
            })
            .ok();

        Self { nonce, stop, state, thread }
    }

    pub fn nonce(&self) -> u64 {
        self.nonce
    }

    pub fn update_state(&self, player_count: usize, game_name: &str) {
        if let Ok(mut guard) = self.state.lock() {
            guard.player_count = player_count;
            if guard.game_name != game_name {
                guard.game_name = game_name.to_owned();
            }
        }
    }
}

impl Drop for LanAdvertiser {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Listens for LAN room beacons on [`LAN_DISCOVERY_PORT`] without blocking the UI thread.
pub struct LanBrowser {
    stop: Arc<AtomicBool>,
    local_nonce: Arc<Mutex<Option<u64>>>,
    rooms: Arc<Mutex<Vec<DiscoveredLanRoom>>>,
    thread: Option<JoinHandle<()>>,
}

impl LanBrowser {
    pub fn start(local_nonce: Option<u64>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let local_nonce = Arc::new(Mutex::new(local_nonce));
        let rooms = Arc::new(Mutex::new(Vec::new()));

        let th_stop = stop.clone();
        let th_nonce = local_nonce.clone();
        let th_rooms = rooms.clone();
        let thread = std::thread::Builder::new()
            .name("lan browse".into())
            .spawn(move || {
                let Some(sock) = bind_discovery_listener() else {
                    log::warn!("lan discovery: could not listen on UDP port {LAN_DISCOVERY_PORT}");
                    return;
                };
                let mut buf = [0u8; 2048];
                while !th_stop.load(Ordering::Acquire) {
                    let now = Instant::now();
                    if let Ok(mut list) = th_rooms.lock() {
                        prune_expired(&mut list, now);
                    }
                    match sock.recv_from(&mut buf) {
                        Ok((len, std::net::SocketAddr::V4(src))) => {
                            let ignore_nonce = th_nonce.lock().ok().and_then(|g| *g);
                            if let Ok(mut list) = th_rooms.lock() {
                                ingest_packet(&mut list, &buf[..len], *src.ip(), ignore_nonce, now);
                            }
                        }
                        Ok(_) => {}
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) => {}
                        Err(e) => {
                            log::debug!("lan discovery recv stopped: {e}");
                            break;
                        }
                    }
                }
            })
            .ok();

        Self { stop, local_nonce, rooms, thread }
    }

    pub fn update_local_nonce(&self, nonce: Option<u64>) {
        if let Ok(mut guard) = self.local_nonce.lock() {
            *guard = nonce;
        }
    }

    pub fn rooms(&self) -> Vec<DiscoveredLanRoom> {
        let now = Instant::now();
        let Ok(mut guard) = self.rooms.lock() else {
            return Vec::new();
        };
        prune_expired(&mut guard, now);
        guard.clone()
    }
}

impl Drop for LanBrowser {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn bind_discovery_listener() -> Option<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok()?;
    let _ = sock.set_reuse_address(true);
    #[cfg(unix)]
    let _ = sock.set_reuse_port(true);
    let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, LAN_DISCOVERY_PORT);
    sock.bind(&addr.into()).ok()?;
    let udp: UdpSocket = sock.into();
    let _ = udp.set_read_timeout(Some(POLL_STEP));
    let mut joined_any = false;
    for iface in active_lan_ipv4_interfaces() {
        if udp.join_multicast_v4(&LAN_MULTICAST_ADDR, &iface.local_ip).is_ok() {
            joined_any = true;
        }
    }
    if !joined_any {
        let _ = udp.join_multicast_v4(&LAN_MULTICAST_ADDR, &Ipv4Addr::UNSPECIFIED);
    }
    Some(udp)
}

fn ingest_packet(
    rooms: &mut Vec<DiscoveredLanRoom>,
    bytes: &[u8],
    host_ip: Ipv4Addr,
    local_nonce: Option<u64>,
    now: Instant,
) {
    let Ok(beacon) = serde_json::from_slice::<LanBeacon>(bytes) else {
        return;
    };
    if beacon.magic != LAN_MAGIC || beacon.protocol_version != PROTOCOL_VERSION || beacon.tcp_port == 0 {
        return;
    }
    if local_nonce.is_some_and(|mine| mine == beacon.nonce) {
        return;
    }

    if let Some(existing) = rooms
        .iter_mut()
        .find(|entry| entry.host_ip == host_ip && entry.beacon.tcp_port == beacon.tcp_port)
    {
        existing.beacon = beacon;
        existing.last_seen = now;
    } else {
        rooms.push(DiscoveredLanRoom { beacon, host_ip, last_seen: now });
        rooms.sort_by(|a, b| {
            a.beacon
                .room_name
                .cmp(&b.beacon.room_name)
                .then(a.host_ip.cmp(&b.host_ip))
                .then(a.beacon.tcp_port.cmp(&b.beacon.tcp_port))
        });
    }
}

fn prune_expired(rooms: &mut Vec<DiscoveredLanRoom>, now: Instant) {
    rooms.retain(|entry| now.saturating_duration_since(entry.last_seen) <= EXPIRY_AGE);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_beacon(nonce: u64, tcp_port: u16) -> LanBeacon {
        LanBeacon {
            magic: LAN_MAGIC.into(),
            nonce,
            room_name: "Palutena Temple".into(),
            host_nickname: "Pit".into(),
            tcp_port,
            player_count: 2,
            max_players: 6,
            has_password: false,
            game_name: "Kid Icarus: Uprising".into(),
            protocol_version: PROTOCOL_VERSION,
        }
    }

    #[test]
    fn beacon_json_validation_self_nonce_and_expiry() {
        let now = Instant::now();
        let mut rooms = Vec::new();
        let mine = 0x1234_5678;

        // Self-beacon filtered out.
        let mine_bytes = serde_json::to_vec(&sample_beacon(mine, 24873)).unwrap();
        ingest_packet(&mut rooms, &mine_bytes, Ipv4Addr::new(192, 168, 1, 10), Some(mine), now);
        assert!(rooms.is_empty());

        // Wrong magic and wrong version ignored.
        let mut bad_magic = sample_beacon(99, 24873);
        bad_magic.magic = "OTHER".into();
        ingest_packet(
            &mut rooms,
            &serde_json::to_vec(&bad_magic).unwrap(),
            Ipv4Addr::new(192, 168, 1, 11),
            Some(mine),
            now,
        );
        let mut bad_ver = sample_beacon(99, 24873);
        bad_ver.protocol_version = PROTOCOL_VERSION + 99;
        ingest_packet(
            &mut rooms,
            &serde_json::to_vec(&bad_ver).unwrap(),
            Ipv4Addr::new(192, 168, 1, 11),
            Some(mine),
            now,
        );
        assert!(rooms.is_empty());

        // Valid remote beacon recorded and updated in-place.
        let peer_bytes = serde_json::to_vec(&sample_beacon(99, 24873)).unwrap();
        let peer_ip = Ipv4Addr::new(192, 168, 1, 20);
        ingest_packet(&mut rooms, &peer_bytes, peer_ip, Some(mine), now);
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].connect_address(), "192.168.1.20:24873");

        let mut updated = sample_beacon(99, 24873);
        updated.player_count = 4;
        ingest_packet(
            &mut rooms,
            &serde_json::to_vec(&updated).unwrap(),
            peer_ip,
            Some(mine),
            now + Duration::from_secs(2),
        );
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].beacon.player_count, 4);

        // Expires after > 5s from last seen.
        prune_expired(&mut rooms, now + Duration::from_secs(8));
        assert!(rooms.is_empty());
    }

    #[test]
    fn subnet_broadcast_and_interface_enumeration_are_valid() {
        assert_eq!(
            subnet_broadcast(Ipv4Addr::new(192, 168, 86, 194), Ipv4Addr::new(255, 255, 255, 0)),
            Some(Ipv4Addr::new(192, 168, 86, 255))
        );
        assert_eq!(
            subnet_broadcast(Ipv4Addr::new(10, 0, 4, 12), Ipv4Addr::new(255, 255, 252, 0)),
            Some(Ipv4Addr::new(10, 0, 7, 255))
        );
        assert_eq!(subnet_broadcast(Ipv4Addr::new(192, 168, 1, 2), Ipv4Addr::new(255, 255, 255, 255)), None);
        assert_eq!(subnet_broadcast(Ipv4Addr::new(192, 168, 1, 2), Ipv4Addr::new(0, 0, 0, 0)), None);

        for iface in active_lan_ipv4_interfaces() {
            assert!(!iface.local_ip.is_loopback());
            assert!(!iface.local_ip.is_unspecified());
            if let Some(bcast) = iface.broadcast_ip {
                assert!(!bcast.is_loopback());
                assert_ne!(bcast, iface.local_ip);
            }
        }
    }
}
