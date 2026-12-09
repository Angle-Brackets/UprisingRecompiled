//! Serverless Iroh QUIC P2P room transport with built-in 0 ms in-process
//! local member support and NAT-traversing invite codes.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use iroh::endpoint::{presets, IncomingAddr, PortmapperConfig};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl, SecretKey, TransportAddr};
use iroh_tickets::endpoint::EndpointTicket;
use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Semaphore};
use zakuro_core::room::{
    decode_frame_body, encode_frame, shutdown_all, truncate_utf8, FromRoom, HubCore, HubSink, Link,
    Mac, Member, RoomBackend, ToRoom, LARGEST_FRAME, MAX_GAME_LEN, MAX_NICKNAME_LEN,
    MAX_PACKET_BODY_LEN, MAX_ROOM_MEMBERS, PEER_OUTBOX_CAPACITY_LEN, PROTOCOL_VERSION,
};

pub const ROOM_ALPN: &[u8] = b"uprising-room/2";

/// Stable per-session client identity key for Iroh P2P joins.
pub type ClientKey = SecretKey;

pub fn generate_client_key() -> ClientKey {
    SecretKey::generate()
}

/// Transport privacy mode for Iroh P2P invite rooms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum P2pPrivacyMode {
    /// Direct hole-punched P2P with automatic relay fallback (lowest ping for trusted friends).
    #[default]
    Hybrid,
    /// Strict relay-only mode (`clear_ip_transports()`, no UDP sockets, no DNS publishing).
    /// Neither host nor client ever exposes or learns the other's IP address.
    RelayOnly,
}

/// Active transport path reported by Iroh for a P2P connection (read-only diagnostic).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum P2pPathKind {
    Direct,
    Relayed { region: Option<String> },
}

/// Snapshot of a P2P connection's active path and QUIC RTT estimate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct P2pPathInfo {
    pub kind: P2pPathKind,
    pub rtt_ms: Option<u32>,
}

impl P2pPathInfo {
    pub fn is_direct(&self) -> bool {
        matches!(self.kind, P2pPathKind::Direct)
    }

    pub fn short_label(&self) -> String {
        match &self.kind {
            P2pPathKind::Direct => "Direct".to_owned(),
            P2pPathKind::Relayed { region: Some(region) } => format!("Relayed ({region})"),
            P2pPathKind::Relayed { region: None } => "Relayed".to_owned(),
        }
    }

    pub fn badge_tag(&self) -> &'static str {
        if self.is_direct() { "Direct" } else { "Relayed" }
    }

    pub fn member_label(&self) -> String {
        match self.rtt_ms {
            Some(ms) => format!("{} · {ms} ms", self.short_label()),
            None => self.short_label(),
        }
    }
}

fn relay_region_label(url: &RelayUrl) -> Option<String> {
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let prefix = host.split('.').next()?;
    if prefix.starts_with("use") {
        Some("US-East".to_owned())
    } else if prefix.starts_with("usw") {
        Some("US-West".to_owned())
    } else if prefix.starts_with("eu") {
        Some("EU".to_owned())
    } else if prefix.starts_with("ap") {
        Some("APAC".to_owned())
    } else if !prefix.is_empty() && prefix.chars().any(|c| c.is_ascii_alphabetic()) {
        Some(prefix.to_owned())
    } else {
        None
    }
}

/// Reads the currently selected Iroh QUIC transmission path (`Direct` UDP vs `Relayed`)
/// without altering transport state or exposing peer IP addresses.
pub(crate) fn summarize_connection_path(conn: &iroh::endpoint::Connection) -> Option<P2pPathInfo> {
    let paths = conn.paths();
    let active = paths
        .iter()
        .find(|p| p.is_selected())
        .or_else(|| paths.iter().find(|p| p.is_ip()))
        .or_else(|| paths.iter().next())?;
    let kind = match active.remote_addr() {
        TransportAddr::Ip(_) => P2pPathKind::Direct,
        TransportAddr::Relay(url) => P2pPathKind::Relayed {
            region: relay_region_label(url),
        },
        _ => {
            if active.is_ip() {
                P2pPathKind::Direct
            } else {
                P2pPathKind::Relayed { region: None }
            }
        }
    };
    let rtt_ms = Some(active.rtt().as_millis().min((NO_PING - 1) as u128) as u32);
    Some(P2pPathInfo { kind, rtt_ms })
}

const PATIENCE: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const ONLINE_TIMEOUT: Duration = Duration::from_secs(4);
const PING_INTERVAL: Duration = Duration::from_secs(2);
const NO_PING: u32 = u32::MAX;
const CLIENT_OUTBOX_CAPACITY: usize = 512;
const MAX_COALESCE_BYTES: usize = 8 * 1024;
const MAX_COALESCE_FRAMES: usize = 32;
const MAX_P2P_HANDSHAKES: usize = 32;
const MAX_BANNED_PEERS: usize = 256;
const MAX_INBOX_PACKETS: usize = 1024;
const MAX_INBOX_BYTES: usize = 8 * 1024 * 1024;

fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .thread_name("zakuro-p2p")
            .build()
            .expect("failed to build zakuro-p2p tokio runtime")
    })
}

pub(crate) fn block_on_p2p<F: std::future::Future>(future: F) -> F::Output {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(future))
    } else {
        runtime().block_on(future)
    }
}

pub(crate) fn spawn_p2p<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    runtime().spawn(future)
}

/// Returns `true` only for official Number 0 / Iroh HTTPS relay hosts so an untrusted
/// invite ticket cannot point a `Hide IP` client at an attacker-controlled server.
pub fn is_trusted_relay_url(url: &RelayUrl) -> bool {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if url.port().is_some_and(|p| p != 443) {
        return false;
    }
    let Some(raw_host) = url.host_str() else {
        return false;
    };
    let host = raw_host.trim_end_matches('.').to_ascii_lowercase();
    host.ends_with(".iroh.link") || host.ends_with(".n0.computer")
}

/// Derives a deterministic per-host client `SecretKey` from the session secret so
/// room bans persist on reconnects to the same host without allowing unrelated hosts
/// to link the same player across different rooms.
fn derive_room_client_key(session_key: &ClientKey, target_id: EndpointId) -> ClientKey {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"uprising-p2p-room-key-v1");
    hasher.update(session_key.to_bytes());
    hasher.update(target_id.as_bytes());
    let digest: [u8; 32] = hasher.finalize().into();
    SecretKey::from_bytes(&digest)
}

/// Strips all direct IP socket addresses AND untrusted relay URLs from an `EndpointAddr`,
/// keeping only allowlisted official Iroh relay URLs.
pub fn strip_ip_addrs(addr: &EndpointAddr) -> EndpointAddr {
    let relays = addr
        .relay_urls()
        .filter(|url| is_trusted_relay_url(url))
        .cloned()
        .map(TransportAddr::Relay);
    EndpointAddr::from_parts(addr.id, relays)
}

fn append_frame<T: Serialize>(buf: &mut Vec<u8>, message: &T) -> std::io::Result<()> {
    let framed = encode_frame(message)?;
    buf.extend_from_slice(&framed);
    Ok(())
}

async fn write_frame<T: Serialize>(
    send: &mut iroh::endpoint::SendStream,
    message: &T,
) -> std::io::Result<()> {
    let framed = encode_frame(message)?;
    send.write_all(&framed)
        .await
        .map_err(std::io::Error::other)?;
    send.flush().await.map_err(std::io::Error::other)
}

async fn flush_batch(
    send: &mut iroh::endpoint::SendStream,
    batch: &mut Vec<u8>,
) -> std::io::Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    send.write_all(batch)
        .await
        .map_err(std::io::Error::other)?;
    batch.clear();
    send.flush().await.map_err(std::io::Error::other)
}

async fn read_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(
    recv: &mut R,
) -> std::io::Result<T> {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf)
        .await
        .map_err(std::io::Error::other)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > LARGEST_FRAME {
        return Err(std::io::Error::other("a message too large for a room"));
    }
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body)
        .await
        .map_err(std::io::Error::other)?;
    decode_frame_body(&body)
}

/// In-process member backend for the console hosting a [`P2pHost`] room (`0 ms` RTT).
struct LocalHubMember {
    room_name: String,
    mac_packed: AtomicU64,
    open: AtomicBool,
    hub: Arc<Mutex<HubCore>>,
    members: Mutex<Option<Vec<Member>>>,
    inbox: Mutex<VecDeque<(Mac, Vec<u8>)>>,
}

impl LocalHubMember {
    fn new(room_name: String, hub: Arc<Mutex<HubCore>>) -> Self {
        Self {
            room_name,
            mac_packed: AtomicU64::new(0),
            open: AtomicBool::new(true),
            hub,
            members: Mutex::new(None),
            inbox: Mutex::new(VecDeque::new()),
        }
    }

    fn set_mac(&self, mac: Mac) {
        let mut raw = [0u8; 8];
        raw[..6].copy_from_slice(&mac);
        self.mac_packed.store(u64::from_le_bytes(raw), Ordering::Release);
    }
}

impl HubSink for LocalHubMember {
    fn try_send(&self, message: FromRoom) -> bool {
        if !self.open.load(Ordering::Acquire) {
            return false;
        }
        match message {
            FromRoom::Members(list) => {
                if let Ok(mut guard) = self.members.lock() {
                    *guard = Some(list);
                }
            }
            FromRoom::Packet { from, body } => {
                if let Ok(mut inbox) = self.inbox.lock() {
                    if inbox.len() >= 4096 {
                        inbox.pop_front();
                    }
                    inbox.push_back((from, body));
                }
            }
            FromRoom::Welcome { .. } | FromRoom::Refused(_) | FromRoom::Pong(_) => {}
        }
        true
    }

    fn shutdown(&self) {
        self.open.store(false, Ordering::Release);
    }
}

impl RoomBackend for LocalHubMember {
    fn room_name(&self) -> String {
        self.room_name.clone()
    }

    fn mac(&self) -> Mac {
        let bytes = self.mac_packed.load(Ordering::Acquire).to_le_bytes();
        bytes[..6].try_into().unwrap()
    }

    fn open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }

    fn members(&self) -> Vec<Member> {
        self.members
            .lock()
            .ok()
            .and_then(|list| list.clone())
            .unwrap_or_default()
    }

    fn member_macs(&self) -> Option<Vec<Mac>> {
        self.members
            .lock()
            .ok()
            .and_then(|list| list.as_ref().map(|m| m.iter().map(|entry| entry.mac).collect()))
    }

    fn playing(&self, game: &str) {
        let failed = {
            let Ok(mut hub) = self.hub.lock() else { return };
            hub.handle_message(
                self.mac(),
                ToRoom::Playing(truncate_utf8(game, MAX_GAME_LEN)),
            )
        };
        shutdown_all(failed);
    }

    fn send(&self, to: Mac, body: Vec<u8>) {
        if body.len() > MAX_PACKET_BODY_LEN {
            log::warn!("p2p host: dropping oversized packet ({} bytes)", body.len());
            return;
        }
        let failed = {
            let Ok(mut hub) = self.hub.lock() else { return };
            hub.handle_message(self.mac(), ToRoom::Packet { to, body })
        };
        shutdown_all(failed);
    }

    fn receive(&self) -> Vec<(Mac, Vec<u8>)> {
        self.inbox
            .lock()
            .map(|mut inbox| inbox.drain(..).collect())
            .unwrap_or_default()
    }

    fn clear_inbox(&self) {
        if let Ok(mut inbox) = self.inbox.lock() {
            inbox.clear();
        }
    }

    fn ping_ms(&self) -> Option<u32> {
        Some(0)
    }
}

struct IrohPeerSink {
    outbox: mpsc::Sender<FromRoom>,
    closed: AtomicBool,
    conn: iroh::endpoint::Connection,
}

impl HubSink for IrohPeerSink {
    fn try_send(&self, message: FromRoom) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        self.outbox.try_send(message).is_ok()
    }

    fn shutdown(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.conn.close(0u32.into(), b"room closed");
        }
    }
}

/// Hosts a room directly over Iroh QUIC P2P and embeds the host player inside the room.
pub struct P2pHost {
    invite_code: String,
    privacy: P2pPrivacyMode,
    endpoint: Option<Endpoint>,
    stop: Arc<AtomicBool>,
    hub: Arc<Mutex<HubCore>>,
    peer_identities: Arc<Mutex<HashMap<Mac, (EndpointId, Option<IpAddr>)>>>,
    peer_conns: Arc<Mutex<HashMap<Mac, iroh::endpoint::Connection>>>,
    banned_endpoints: Arc<Mutex<HashSet<EndpointId>>>,
    banned_ips: Arc<Mutex<HashSet<IpAddr>>>,
    host_local_ips: HashSet<IpAddr>,
    local: Arc<LocalHubMember>,
}

impl P2pHost {
    #[cfg(test)]
    pub fn start(
        name: &str,
        password: &str,
        host_nickname: &str,
        max_members: usize,
    ) -> Result<Self, String> {
        Self::start_with_privacy(name, password, host_nickname, max_members, P2pPrivacyMode::Hybrid)
    }

    pub fn start_with_privacy(
        name: &str,
        password: &str,
        host_nickname: &str,
        max_members: usize,
        privacy: P2pPrivacyMode,
    ) -> Result<Self, String> {
        let hub = Arc::new(Mutex::new(HubCore::new(name, password, max_members)));
        let room_name = hub.lock().map(|h| h.name().to_owned()).unwrap_or_else(|_| name.to_owned());
        let local = Arc::new(LocalHubMember::new(room_name.clone(), hub.clone()));
        let (mac, _) = hub
            .lock()
            .map_err(|_| "room hub poisoned".to_owned())?
            .join(
                PROTOCOL_VERSION,
                truncate_utf8(host_nickname, MAX_NICKNAME_LEN),
                password.to_owned(),
                local.clone(),
            )?;
        local.set_mac(mac);

        let (endpoint, invite_code) = block_on_p2p(async {
            let endpoint = match privacy {
                P2pPrivacyMode::Hybrid => Endpoint::builder(presets::N0)
                    .alpns(vec![ROOM_ALPN.to_vec()])
                    .bind()
                    .await
                    .map_err(|e| format!("could not start P2P endpoint: {e}"))?,
                P2pPrivacyMode::RelayOnly => Endpoint::builder(presets::Minimal)
                    .clear_ip_transports()
                    .portmapper_config(PortmapperConfig::Disabled)
                    .relay_mode(RelayMode::Default)
                    .alpns(vec![ROOM_ALPN.to_vec()])
                    .bind()
                    .await
                    .map_err(|e| format!("could not start relay-only P2P endpoint: {e}"))?,
            };
            match privacy {
                P2pPrivacyMode::Hybrid => {
                    // Give relay discovery a short head-start so the generated ticket works across NATs;
                    // on offline networks, direct/LAN socket addresses remain valid.
                    let _ = tokio::time::timeout(ONLINE_TIMEOUT, endpoint.online()).await;
                }
                P2pPrivacyMode::RelayOnly => {
                    if tokio::time::timeout(CONNECT_TIMEOUT, endpoint.online())
                        .await
                        .is_err()
                    {
                        let _ = tokio::time::timeout(Duration::from_millis(300), endpoint.close())
                            .await;
                        return Err(
                            "Could not reach Iroh relay server for IP-hidden hosting.".to_owned(),
                        );
                    }
                }
            }
            let addr = match privacy {
                P2pPrivacyMode::Hybrid => endpoint.addr(),
                P2pPrivacyMode::RelayOnly => {
                    let raw = endpoint.addr();
                    debug_assert!(
                        raw.ip_addrs().next().is_none(),
                        "relay-only endpoint must never expose direct IP addresses"
                    );
                    let clean = strip_ip_addrs(&raw);
                    if clean.relay_urls().next().is_none() {
                        let _ = tokio::time::timeout(Duration::from_millis(300), endpoint.close())
                            .await;
                        return Err(
                            "Relay-only endpoint did not obtain a relay URL.".to_owned(),
                        );
                    }
                    clean
                }
            };
            let invite_code = EndpointTicket::new(addr).to_string();
            Ok::<_, String>((endpoint, invite_code))
        })?;

        let host_local_ips: HashSet<IpAddr> = endpoint
            .addr()
            .ip_addrs()
            .map(|sa| sa.ip())
            .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let peer_identities: Arc<Mutex<HashMap<Mac, (EndpointId, Option<IpAddr>)>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let peer_conns: Arc<Mutex<HashMap<Mac, iroh::endpoint::Connection>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let banned_endpoints: Arc<Mutex<HashSet<EndpointId>>> =
            Arc::new(Mutex::new(HashSet::new()));
        let banned_ips: Arc<Mutex<HashSet<IpAddr>>> = Arc::new(Mutex::new(HashSet::new()));
        let accept_ep = endpoint.clone();
        let accept_stop = stop.clone();
        let accept_hub = hub.clone();
        let accept_identities = peer_identities.clone();
        let accept_conns = peer_conns.clone();
        let accept_banned_eps = banned_endpoints.clone();
        let accept_banned_ips = banned_ips.clone();
        let handshake_sem = Arc::new(Semaphore::new(MAX_P2P_HANDSHAKES));

        runtime().spawn(async move {
            while let Some(incoming) = accept_ep.accept().await {
                if accept_stop.load(Ordering::Acquire) {
                    break;
                }
                let remote_ip = match incoming.remote_addr() {
                    IncomingAddr::Ip(addr) => Some(addr.ip()),
                    _ => None,
                };
                if remote_ip
                    .is_some_and(|ip| accept_banned_ips.lock().is_ok_and(|banned| banned.contains(&ip)))
                {
                    incoming.refuse();
                    continue;
                }
                let Ok(permit) = handshake_sem.clone().try_acquire_owned() else {
                    incoming.refuse();
                    continue;
                };
                let hub = accept_hub.clone();
                let stop = accept_stop.clone();
                let identities = accept_identities.clone();
                let conns = accept_conns.clone();
                let banned_eps = accept_banned_eps.clone();
                let banned_ips = accept_banned_ips.clone();
                tokio::spawn(async move {
                    let conn = match tokio::time::timeout(PATIENCE, incoming).await {
                        Ok(Ok(conn)) => conn,
                        Ok(Err(e)) => {
                            log::warn!("p2p host: incoming QUIC handshake failed: {e}");
                            return;
                        }
                        Err(_) => {
                            log::warn!("p2p host: incoming QUIC handshake timed out");
                            return;
                        }
                    };
                    serve_iroh_peer(
                        conn,
                        remote_ip,
                        hub,
                        identities,
                        conns,
                        banned_eps,
                        banned_ips,
                        stop,
                        permit,
                    )
                    .await;
                });
            }
        });

        log::info!(
            "p2p room '{room_name}' hosted (mac={mac:02X?}, relay_only={})",
            privacy == P2pPrivacyMode::RelayOnly
        );
        Ok(Self {
            invite_code,
            privacy,
            endpoint: Some(endpoint),
            stop,
            hub,
            peer_identities,
            peer_conns,
            banned_endpoints,
            banned_ips,
            host_local_ips,
            local,
        })
    }

    pub fn peer_path_info(&self, mac: Mac) -> Option<P2pPathInfo> {
        let conn = self.peer_conns.lock().ok()?.get(&mac)?.clone();
        summarize_connection_path(&conn)
    }

    /// Returns the highest active QUIC RTT (in ms) across currently connected P2P peers,
    /// or `None` when no remote peers have joined yet.
    pub fn max_peer_rtt_ms(&self) -> Option<u32> {
        let conns: Vec<iroh::endpoint::Connection> = self
            .peer_conns
            .lock()
            .ok()?
            .values()
            .cloned()
            .collect();
        conns
            .iter()
            .filter_map(|conn| summarize_connection_path(conn).and_then(|info| info.rtt_ms))
            .max()
    }

    pub fn is_relay_only(&self) -> bool {
        self.privacy == P2pPrivacyMode::RelayOnly
    }

    pub fn invite_code(&self) -> &str {
        &self.invite_code
    }

    pub fn room_name(&self) -> String {
        self.local.room_name()
    }

    pub fn mac(&self) -> Mac {
        self.local.mac()
    }

    /// Kicks a member from the room, optionally banning their Iroh endpoint ID
    /// (and non-loopback/non-host remote IP when direct) for the lifetime of this room.
    pub fn kick_member(&self, mac: Mac, ban: bool) -> bool {
        if mac == self.local.mac() {
            return false;
        }
        let reason = if ban {
            "You were banned from this room."
        } else {
            "You were kicked from this room."
        };
        // Hold `hub` across ban recording and `kick()` to eliminate join-vs-ban TOCTOU races.
        let (kicked, failed) = match self.hub.lock() {
            Ok(mut hub) => {
                let (kicked, failed) = hub.kick(mac, reason);
                if kicked {
                    if let Ok(mut conns) = self.peer_conns.lock() {
                        conns.remove(&mac);
                    }
                    let identity = self
                        .peer_identities
                        .lock()
                        .ok()
                        .and_then(|mut ids| ids.remove(&mac));
                    if ban {
                        if let Some((endpoint_id, remote_ip)) = identity {
                            if let Ok(mut banned) = self.banned_endpoints.lock() {
                                if banned.len() < MAX_BANNED_PEERS {
                                    banned.insert(endpoint_id);
                                }
                            }
                            if let Some(ip) = remote_ip {
                                if !ip.is_loopback() && !self.host_local_ips.contains(&ip) {
                                    if let Ok(mut banned) = self.banned_ips.lock() {
                                        if banned.len() < MAX_BANNED_PEERS {
                                            banned.insert(ip);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                (kicked, failed)
            }
            Err(_) => (false, Vec::new()),
        };
        shutdown_all(failed);
        kicked
    }

    pub fn open(&self) -> bool {
        self.local.open()
    }

    pub fn members(&self) -> Vec<Member> {
        self.local.members()
    }

    pub fn backend(&self) -> Arc<dyn RoomBackend> {
        self.local.clone()
    }

    pub fn link(&self) -> Link {
        self.local.clear_inbox();
        Link::from_backend(self.local.clone())
    }
}

impl Drop for P2pHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.local.shutdown();
        if let Ok(hub) = self.hub.lock() {
            let sinks = hub.all_sinks();
            drop(hub);
            shutdown_all(sinks);
        }
        if let Some(endpoint) = self.endpoint.take() {
            if tokio::runtime::Handle::try_current().is_ok() {
                runtime().spawn(async move {
                    endpoint.close().await;
                });
            } else {
                runtime().block_on(async move {
                    let _ = tokio::time::timeout(Duration::from_millis(400), endpoint.close()).await;
                });
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve_iroh_peer(
    conn: iroh::endpoint::Connection,
    remote_ip: Option<IpAddr>,
    hub: Arc<Mutex<HubCore>>,
    peer_identities: Arc<Mutex<HashMap<Mac, (EndpointId, Option<IpAddr>)>>>,
    peer_conns: Arc<Mutex<HashMap<Mac, iroh::endpoint::Connection>>>,
    banned_endpoints: Arc<Mutex<HashSet<EndpointId>>>,
    banned_ips: Arc<Mutex<HashSet<IpAddr>>>,
    stop: Arc<AtomicBool>,
    handshake_permit: tokio::sync::OwnedSemaphorePermit,
) {
    let remote_id = conn.remote_id();
    let (mut send, recv) = match tokio::time::timeout(PATIENCE, conn.accept_bi()).await {
        Ok(Ok(streams)) => streams,
        Ok(Err(e)) => {
            log::warn!("p2p host: accept_bi failed: {e}");
            conn.close(0u32.into(), b"handshake failed");
            return;
        }
        Err(_) => {
            log::warn!("p2p host: accept_bi timed out");
            conn.close(0u32.into(), b"handshake timeout");
            return;
        }
    };

    let early_banned = banned_endpoints
        .lock()
        .is_ok_and(|banned| banned.contains(&remote_id))
        || remote_ip.is_some_and(|ip| banned_ips.lock().is_ok_and(|banned| banned.contains(&ip)));
    if early_banned {
        log::warn!("p2p host: refused banned peer ({remote_id})");
        let _ = write_frame(
            &mut send,
            &FromRoom::Refused("You are banned from this room.".to_owned()),
        )
        .await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_millis(400), send.stopped()).await;
        conn.close(0u32.into(), b"banned");
        return;
    }

    let mut recv = BufReader::with_capacity(16 * 1024, recv);

    let (version, nickname, password) =
        match tokio::time::timeout(PATIENCE, read_frame::<_, ToRoom>(&mut recv)).await {
            Ok(Ok(ToRoom::Hello { version, nickname, password })) => (version, nickname, password),
            Ok(Ok(_)) => {
                log::warn!("p2p host: peer sent non-Hello first frame");
                conn.close(0u32.into(), b"invalid hello");
                return;
            }
            Ok(Err(e)) => {
                log::warn!("p2p host: failed to read Hello frame: {e}");
                conn.close(0u32.into(), b"invalid hello");
                return;
            }
            Err(_) => {
                log::warn!("p2p host: Hello read timed out");
                conn.close(0u32.into(), b"hello timeout");
                return;
            }
        };

    if stop.load(Ordering::Acquire) {
        conn.close(0u32.into(), b"room closed");
        return;
    }

    let (outbox_tx, mut outbox_rx) = mpsc::channel::<FromRoom>(PEER_OUTBOX_CAPACITY_LEN);
    let peer = Arc::new(IrohPeerSink {
        outbox: outbox_tx,
        closed: AtomicBool::new(false),
        conn: conn.clone(),
    });
    let sink: Arc<dyn HubSink> = peer.clone();

    let joined = {
        let Ok(mut guard) = hub.lock() else { return };
        if stop.load(Ordering::Acquire) {
            return;
        }
        let is_banned = banned_endpoints
            .lock()
            .is_ok_and(|banned| banned.contains(&remote_id))
            || remote_ip.is_some_and(|ip| banned_ips.lock().is_ok_and(|banned| banned.contains(&ip)));
        if is_banned {
            Err("You are banned from this room.".to_owned())
        } else {
            let res = guard.join(version, nickname.clone(), password, sink);
            if let Ok((mac, _)) = &res {
                if let Ok(mut ids) = peer_identities.lock() {
                    ids.insert(*mac, (remote_id, remote_ip));
                }
                if let Ok(mut conns) = peer_conns.lock() {
                    conns.insert(*mac, conn.clone());
                }
            }
            res
        }
    };

    let (mac, failed_on_join) = match joined {
        Ok(res) => res,
        Err(reason) => {
            log::warn!("p2p host: refused '{nickname}': {reason}");
            let _ = write_frame(&mut send, &FromRoom::Refused(reason)).await;
            let _ = send.finish();
            // Let the peer read and acknowledge the Refused frame before closing the QUIC connection.
            let _ = tokio::time::timeout(Duration::from_millis(400), send.stopped()).await;
            conn.close(0u32.into(), b"refused");
            return;
        }
    };
    drop(handshake_permit);
    shutdown_all(failed_on_join);

    let writer_peer = peer.clone();
    let writer_task = tokio::spawn(async move {
        let mut batch = Vec::with_capacity(MAX_COALESCE_BYTES);
        while let Some(msg) = outbox_rx.recv().await {
            if writer_peer.closed.load(Ordering::Acquire) {
                break;
            }
            let mut saw_refused = matches!(msg, FromRoom::Refused(_));
            if append_frame(&mut batch, &msg).is_err() {
                writer_peer.shutdown();
                break;
            }
            let mut frames = 1usize;

            // Drain any frames already queued without adding artificial latency.
            while !saw_refused && frames < MAX_COALESCE_FRAMES && batch.len() < MAX_COALESCE_BYTES {
                match outbox_rx.try_recv() {
                    Ok(next) => {
                        if matches!(next, FromRoom::Refused(_)) {
                            saw_refused = true;
                        }
                        if append_frame(&mut batch, &next).is_err() {
                            writer_peer.shutdown();
                            return;
                        }
                        frames += 1;
                    }
                    Err(_) => break,
                }
            }

            if flush_batch(&mut send, &mut batch).await.is_err() {
                writer_peer.shutdown();
                break;
            }
            if saw_refused {
                let _ = send.finish();
                let _ = tokio::time::timeout(Duration::from_millis(300), send.stopped()).await;
                writer_peer.shutdown();
                break;
            }
        }
    });

    let mut last_path_kind = summarize_connection_path(&conn).map(|info| {
        log::info!(
            "p2p: {nickname} joined the room via {}",
            info.member_label()
        );
        info.kind
    });
    if last_path_kind.is_none() {
        log::info!("p2p: {nickname} joined the room");
    }
    while !stop.load(Ordering::Acquire) {
        let Ok(message) = read_frame::<_, ToRoom>(&mut recv).await else {
            break;
        };
        if matches!(message, ToRoom::Ping(_)) {
            if let Some(info) = summarize_connection_path(&conn) {
                if last_path_kind.as_ref() != Some(&info.kind) {
                    log::info!(
                        "p2p host: '{nickname}' path switched -> {}",
                        info.member_label()
                    );
                    last_path_kind = Some(info.kind);
                }
            }
        }
        let failed = {
            let Ok(mut guard) = hub.lock() else { break };
            guard.handle_message(mac, message)
        };
        shutdown_all(failed);
    }

    peer.shutdown();
    writer_task.abort();
    if let Ok(mut conns) = peer_conns.lock() {
        conns.remove(&mac);
    }
    if let Ok(mut ids) = peer_identities.lock() {
        ids.remove(&mac);
    }
    let failed = hub
        .lock()
        .ok()
        .map(|mut guard| guard.remove(mac))
        .unwrap_or_default();
    shutdown_all(failed);
    log::info!("p2p: {nickname} left the room");
}

enum ClientOut {
    Message(ToRoom),
    Close,
}

struct P2pShared {
    mac: Mac,
    room: String,
    open: AtomicBool,
    members: Mutex<Option<Vec<Member>>>,
    inbox: Mutex<VecDeque<(Mac, Vec<u8>)>>,
    ping_ms: AtomicU32,
    pending_ping: Mutex<Option<(u64, Instant)>>,
    disconnect_reason: Mutex<Option<String>>,
}

struct P2pClientBackend {
    outbox: mpsc::Sender<ClientOut>,
    shared: Arc<P2pShared>,
}

impl RoomBackend for P2pClientBackend {
    fn room_name(&self) -> String {
        self.shared.room.clone()
    }

    fn mac(&self) -> Mac {
        self.shared.mac
    }

    fn open(&self) -> bool {
        self.shared.open.load(Ordering::Acquire)
    }

    fn members(&self) -> Vec<Member> {
        self.shared
            .members
            .lock()
            .ok()
            .and_then(|list| list.clone())
            .unwrap_or_default()
    }

    fn member_macs(&self) -> Option<Vec<Mac>> {
        self.shared
            .members
            .lock()
            .ok()
            .and_then(|list| list.as_ref().map(|m| m.iter().map(|entry| entry.mac).collect()))
    }

    fn playing(&self, game: &str) {
        let _ = self.outbox.try_send(ClientOut::Message(ToRoom::Playing(truncate_utf8(
            game,
            MAX_GAME_LEN,
        ))));
    }

    fn send(&self, to: Mac, body: Vec<u8>) {
        if body.len() > MAX_PACKET_BODY_LEN {
            log::warn!("p2p client: dropping oversized packet ({} bytes)", body.len());
            return;
        }
        let _ = self
            .outbox
            .try_send(ClientOut::Message(ToRoom::Packet { to, body }));
    }

    fn receive(&self) -> Vec<(Mac, Vec<u8>)> {
        self.shared
            .inbox
            .lock()
            .map(|mut inbox| inbox.drain(..).collect())
            .unwrap_or_default()
    }

    fn clear_inbox(&self) {
        if let Ok(mut inbox) = self.shared.inbox.lock() {
            inbox.clear();
        }
    }

    fn ping_ms(&self) -> Option<u32> {
        let val = self.shared.ping_ms.load(Ordering::Relaxed);
        (val != NO_PING).then_some(val)
    }
}

/// Client connection to an Iroh QUIC P2P room.
pub struct P2pConnection {
    invite_code: String,
    privacy: P2pPrivacyMode,
    conn: iroh::endpoint::Connection,
    endpoint: Option<Endpoint>,
    backend: Arc<P2pClientBackend>,
}

impl P2pConnection {
    #[cfg(test)]
    pub fn join(invite_code: &str, nickname: &str, password: &str) -> Result<Self, String> {
        Self::join_with_privacy(invite_code, nickname, password, P2pPrivacyMode::Hybrid)
    }

    pub fn join_with_privacy(
        invite_code: &str,
        nickname: &str,
        password: &str,
        requested_privacy: P2pPrivacyMode,
    ) -> Result<Self, String> {
        Self::join_with_privacy_and_key(invite_code, nickname, password, requested_privacy, None)
    }

    pub fn join_with_privacy_and_key(
        invite_code: &str,
        nickname: &str,
        password: &str,
        requested_privacy: P2pPrivacyMode,
        secret_key: Option<SecretKey>,
    ) -> Result<Self, String> {
        let trimmed = invite_code.trim().to_owned();
        let ticket: EndpointTicket = trimmed
            .parse()
            .map_err(|e| format!("invalid invite code: {e}"))?;

        let ticket_has_ips = ticket.endpoint_addr().ip_addrs().next().is_some();
        let effective_privacy = if requested_privacy == P2pPrivacyMode::RelayOnly || !ticket_has_ips {
            P2pPrivacyMode::RelayOnly
        } else {
            P2pPrivacyMode::Hybrid
        };
        let target_addr = match effective_privacy {
            P2pPrivacyMode::Hybrid => ticket.endpoint_addr().clone(),
            P2pPrivacyMode::RelayOnly => strip_ip_addrs(ticket.endpoint_addr()),
        };

        if effective_privacy == P2pPrivacyMode::RelayOnly
            && target_addr.relay_urls().next().is_none()
        {
            return Err(if ticket_has_ips {
                "This invite code has no relay server (direct/LAN-only). Disable 'Hide IP (Relay-Only)' if you trust this host."
                    .to_owned()
            } else {
                "This invite code contains no reachable relay or network addresses.".to_owned()
            });
        }

        let nick = truncate_utf8(nickname, MAX_NICKNAME_LEN);
        let pass = password.to_owned();
        let room_secret_key =
            secret_key.map(|key| derive_room_client_key(&key, target_addr.id));

        let (endpoint, conn, mut send, recv, mac, room_name) = block_on_p2p(async move {
            let endpoint = match effective_privacy {
                P2pPrivacyMode::Hybrid => {
                    let mut builder = Endpoint::builder(presets::N0);
                    if let Some(key) = room_secret_key {
                        builder = builder.secret_key(key);
                    }
                    builder
                        .bind()
                        .await
                        .map_err(|e| format!("could not start P2P endpoint: {e}"))?
                }
                P2pPrivacyMode::RelayOnly => {
                    let mut builder = Endpoint::builder(presets::Minimal)
                        .clear_ip_transports()
                        .portmapper_config(PortmapperConfig::Disabled)
                        .relay_mode(RelayMode::Default);
                    if let Some(key) = room_secret_key {
                        builder = builder.secret_key(key);
                    }
                    let ep = builder
                        .bind()
                        .await
                        .map_err(|e| format!("could not start relay-only P2P endpoint: {e}"))?;
                    if tokio::time::timeout(CONNECT_TIMEOUT, ep.online())
                        .await
                        .is_err()
                    {
                        let _ = tokio::time::timeout(Duration::from_millis(300), ep.close()).await;
                        return Err(
                            "Could not reach Iroh relay server for IP-hidden join.".to_owned(),
                        );
                    }
                    ep
                }
            };

            let handshake = async {
                let conn = tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    endpoint.connect(target_addr, ROOM_ALPN),
                )
                .await
                .map_err(|_| "timed out connecting to host".to_owned())?
                .map_err(|e| format!("could not connect to host: {e}"))?;

                let (mut send, mut recv) = tokio::time::timeout(PATIENCE, conn.open_bi())
                    .await
                    .map_err(|_| "timed out opening room stream".to_owned())?
                    .map_err(|e| format!("could not open room stream: {e}"))?;

                let hello = ToRoom::Hello {
                    version: PROTOCOL_VERSION,
                    nickname: nick,
                    password: pass,
                };
                tokio::time::timeout(PATIENCE, write_frame(&mut send, &hello))
                    .await
                    .map_err(|_| "timed out sending greeting".to_owned())?
                    .map_err(|e| format!("could not greet the room: {e}"))?;

                let reply = tokio::time::timeout(PATIENCE, read_frame::<_, FromRoom>(&mut recv))
                    .await
                    .map_err(|_| "the room did not answer in time".to_owned())?
                    .map_err(|e| format!("the room did not answer: {e}"))?;

                let (mac, room_name) = match reply {
                    FromRoom::Welcome { mac, name } => (mac, name),
                    FromRoom::Refused(reason) => {
                        return Err(format!("the room turned you away: {reason}"));
                    }
                    _ => return Err("the room answered something unexpected".to_owned()),
                };
                Ok::<_, String>((conn, send, recv, mac, room_name))
            }
            .await;

            match handshake {
                Ok((conn, send, recv, mac, room_name)) => {
                    Ok((endpoint, conn, send, recv, mac, room_name))
                }
                Err(err) => {
                    let _ = tokio::time::timeout(Duration::from_millis(300), endpoint.close()).await;
                    Err(err)
                }
            }
        })?;

        let shared = Arc::new(P2pShared {
            mac,
            room: room_name,
            open: AtomicBool::new(true),
            members: Mutex::new(None),
            inbox: Mutex::new(VecDeque::new()),
            ping_ms: AtomicU32::new(NO_PING),
            pending_ping: Mutex::new(None),
            disconnect_reason: Mutex::new(None),
        });

        let (outbox, mut outgoing) = mpsc::channel::<ClientOut>(CLIENT_OUTBOX_CAPACITY);
        let sending = shared.clone();
        let send_conn = conn.clone();
        let initial_path_kind = summarize_connection_path(&conn).map(|info| {
            log::info!(
                "p2p client: connected to '{}' via {}",
                shared.room,
                info.member_label()
            );
            info.kind
        });
        runtime().spawn(async move {
            let mut ping_seq = 1u64;
            let mut ping_tick = tokio::time::interval(PING_INTERVAL);
            let mut batch = Vec::with_capacity(MAX_COALESCE_BYTES);
            let mut last_path_kind = initial_path_kind;
            loop {
                tokio::select! {
                    biased;
                    maybe_out = outgoing.recv() => {
                        match maybe_out {
                            Some(ClientOut::Message(msg)) => {
                                if append_frame(&mut batch, &msg).is_err() {
                                    sending.open.store(false, Ordering::Release);
                                    break;
                                }
                                let mut frames = 1usize;
                                let mut closed = false;
                                while frames < MAX_COALESCE_FRAMES && batch.len() < MAX_COALESCE_BYTES {
                                    match outgoing.try_recv() {
                                        Ok(ClientOut::Message(next)) => {
                                            if append_frame(&mut batch, &next).is_err() {
                                                sending.open.store(false, Ordering::Release);
                                                closed = true;
                                                break;
                                            }
                                            frames += 1;
                                        }
                                        Ok(ClientOut::Close) => {
                                            closed = true;
                                            break;
                                        }
                                        Err(_) => break,
                                    }
                                }
                                if flush_batch(&mut send, &mut batch).await.is_err() {
                                    sending.open.store(false, Ordering::Release);
                                    break;
                                }
                                if closed {
                                    break;
                                }
                            }
                            Some(ClientOut::Close) | None => break,
                        }
                    }
                    _ = ping_tick.tick() => {
                        if let Some(info) = summarize_connection_path(&send_conn) {
                            if last_path_kind.as_ref() != Some(&info.kind) {
                                log::info!(
                                    "p2p client: active path switched -> {}",
                                    info.member_label()
                                );
                                last_path_kind = Some(info.kind);
                            }
                        }
                        let seq = ping_seq;
                        ping_seq += 1;
                        if let Ok(mut pending) = sending.pending_ping.lock() {
                            *pending = Some((seq, Instant::now()));
                        }
                        if write_frame(&mut send, &ToRoom::Ping(seq)).await.is_err() {
                            sending.open.store(false, Ordering::Release);
                            break;
                        }
                    }
                }
            }
            let _ = send.finish();
            send_conn.close(0u32.into(), b"client closed");
        });

        let receiving = shared.clone();
        let recv_outbox = outbox.clone();
        let mut recv = BufReader::with_capacity(16 * 1024, recv);
        runtime().spawn(async move {
            while let Ok(message) = read_frame::<_, FromRoom>(&mut recv).await {
                match message {
                    FromRoom::Members(list) => {
                        let bounded: Vec<Member> = list
                            .into_iter()
                            .take(MAX_ROOM_MEMBERS)
                            .map(|m| Member {
                                nickname: truncate_utf8(&m.nickname, MAX_NICKNAME_LEN),
                                mac: m.mac,
                                game: truncate_utf8(&m.game, MAX_GAME_LEN),
                            })
                            .collect();
                        if let Ok(mut known) = receiving.members.lock() {
                            *known = Some(bounded);
                        }
                    }
                    FromRoom::Packet { from, body } => {
                        if body.len() > MAX_PACKET_BODY_LEN {
                            continue;
                        }
                        if let Ok(mut inbox) = receiving.inbox.lock() {
                            let mut total_bytes: usize =
                                inbox.iter().map(|(_, b)| b.len()).sum();
                            while inbox.len() >= MAX_INBOX_PACKETS
                                || total_bytes.saturating_add(body.len()) > MAX_INBOX_BYTES
                            {
                                if let Some((_, dropped)) = inbox.pop_front() {
                                    total_bytes = total_bytes.saturating_sub(dropped.len());
                                } else {
                                    break;
                                }
                            }
                            inbox.push_back((from, body));
                        }
                    }
                    FromRoom::Pong(seq) => {
                        if let Ok(mut pending) = receiving.pending_ping.lock() {
                            if let Some((pending_seq, sent_at)) = *pending {
                                if pending_seq == seq {
                                    *pending = None;
                                    let ms = sent_at
                                        .elapsed()
                                        .as_millis()
                                        .min((NO_PING - 1) as u128)
                                        as u32;
                                    receiving.ping_ms.store(ms, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                    FromRoom::Refused(reason) => {
                        if let Ok(mut slot) = receiving.disconnect_reason.lock() {
                            *slot = Some(truncate_utf8(&reason, 256));
                        }
                        break;
                    }
                    FromRoom::Welcome { .. } => {}
                }
            }
            receiving.open.store(false, Ordering::Release);
            let _ = recv_outbox.try_send(ClientOut::Close);
            log::info!("p2p: left the room");
        });

        let backend = Arc::new(P2pClientBackend { outbox, shared });
        Ok(Self {
            invite_code: trimmed,
            privacy: effective_privacy,
            conn,
            endpoint: Some(endpoint),
            backend,
        })
    }

    pub fn is_relay_only(&self) -> bool {
        self.privacy == P2pPrivacyMode::RelayOnly
    }

    pub fn invite_code(&self) -> &str {
        &self.invite_code
    }

    pub fn room_name(&self) -> String {
        self.backend.room_name()
    }

    pub fn mac(&self) -> Mac {
        self.backend.mac()
    }

    pub fn open(&self) -> bool {
        self.backend.open()
    }

    pub fn members(&self) -> Vec<Member> {
        self.backend.members()
    }

    pub fn ping_ms(&self) -> Option<u32> {
        self.backend.ping_ms()
    }

    pub fn path_info(&self) -> Option<P2pPathInfo> {
        summarize_connection_path(&self.conn)
    }

    pub fn disconnect_reason(&self) -> Option<String> {
        self.backend
            .shared
            .disconnect_reason
            .lock()
            .ok()
            .and_then(|r| r.clone())
    }

    pub fn playing(&self, game: &str) {
        self.backend.playing(game);
    }

    #[cfg(test)]
    pub fn backend(&self) -> Arc<dyn RoomBackend> {
        self.backend.clone()
    }

    pub fn link(&self) -> Link {
        self.backend.clear_inbox();
        Link::from_backend(self.backend.clone())
    }
}

impl Drop for P2pConnection {
    fn drop(&mut self) {
        self.backend.shared.open.store(false, Ordering::Release);
        let _ = self.backend.outbox.try_send(ClientOut::Close);
        self.conn.close(0u32.into(), b"client dropped");
        if let Some(endpoint) = self.endpoint.take() {
            if tokio::runtime::Handle::try_current().is_ok() {
                runtime().spawn(async move {
                    endpoint.close().await;
                });
            } else {
                runtime().block_on(async move {
                    let _ = tokio::time::timeout(Duration::from_millis(400), endpoint.close()).await;
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zakuro_core::room::BROADCAST;

    #[test]
    fn invalid_invite_code_returns_error() {
        let err = P2pConnection::join("not-a-valid-iroh-ticket", "Player", "")
            .err()
            .expect("invalid invite code must fail");
        assert!(err.contains("invalid invite code"));
    }

    #[test]
    fn p2p_host_and_client_exchange_packets_and_measure_ping() {
        let host = P2pHost::start("Skyworld P2P", "secret", "Pit", 8).expect("host start");
        assert!(!host.invite_code().is_empty());
        assert_eq!(host.backend().ping_ms(), Some(0));

        // Wrong password refused cleanly.
        assert!(P2pConnection::join(host.invite_code(), "DarkPit", "wrong").is_err());

        let client = P2pConnection::join(host.invite_code(), "DarkPit", "secret")
            .expect("client should join host over loopback Iroh");
        assert_ne!(host.mac(), client.mac());
        assert_eq!(client.room_name(), "Skyworld P2P");

        let host_link = host.link();
        let client_link = client.link();
        host_link.send(client.mac(), b"ping-packet".to_vec());
        client_link.send(BROADCAST, b"pong-packet".to_vec());

        let wait_packet = |link: &Link, from_mac: Mac, expected: &[u8]| {
            for _ in 0..400 {
                let msgs = link.receive();
                if msgs
                    .iter()
                    .any(|(from, body)| *from == from_mac && body == expected)
                {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            false
        };

        assert!(wait_packet(&client_link, host.mac(), b"ping-packet"));
        assert!(wait_packet(&host_link, client.mac(), b"pong-packet"));

        let mut measured = None;
        for _ in 0..400 {
            if let Some(ms) = client.ping_ms() {
                measured = Some(ms);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(measured.is_some(), "P2P client should measure RTT ms");
        assert_eq!(client.backend().ping_ms(), measured);
        assert_eq!(host.members().len(), 2);

        drop(client);
        for _ in 0..400 {
            if host.members().len() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(host.members().len(), 1);
    }

    #[test]
    fn two_consoles_kiu_uds_handshake_and_data_over_p2p() {
        use zakuro_core::kernel::ipc::{CommandBuffer, Descriptor};
        use zakuro_core::kernel::thread::nanos_to_ticks;
        use zakuro_core::memory::{MemoryState, Permission};
        use zakuro_core::services::{handle_request, uds, Target};
        use zakuro_core::{Config, System};

        let make_console = |link: Link, name: char| -> (System, CommandBuffer) {
            let mut system = System::new(Config::default());
            let id = system.kernel.create_thread("main", 0x0010_0000, 0x1000_0000, 0, 0x30, 0);
            system.map_tls_page(id);
            system.kernel.current_thread = Some(id);
            let buffer = CommandBuffer::new(system.kernel.thread(id).tls);
            system.room = Some(link);
            let page = system
                .memory
                .phys
                .allocate(zakuro_core::memory::MemoryRegion::Application, 0x4000)
                .unwrap();
            system.memory.map(
                0x0800_0000,
                page.addr,
                0x4000,
                Permission::RW,
                MemoryState::Private,
            );
            let tls = system.kernel.current().unwrap().tls;
            system
                .memory
                .write_bytes(tls + 0x180, &Descriptor::static_buffer(0x1000, 0).to_le_bytes());
            system
                .memory
                .write_bytes(tls + 0x184, &0x0800_3000u32.to_le_bytes());

            let mut init = vec![0x001B_0302, 0x1000];
            let mut node = [0u8; 40];
            node[0..8].copy_from_slice(&0xCAFE_BABEu64.to_le_bytes());
            node[8..10].copy_from_slice(&(name as u16).to_le_bytes());
            init.extend(node.chunks(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())));
            init.extend([0x400, 0, 0]);
            for (i, w) in init.iter().enumerate() {
                buffer.set(&mut system.memory, i as u32, *w);
            }
            handle_request(&mut system, Target::service("nwm::UDS".into(), 0));
            assert_eq!(buffer.get(&mut system.memory, 1), 0);
            (system, buffer)
        };

        let ipc_req = |system: &mut System, buffer: &CommandBuffer, words: &[u32]| -> u32 {
            for (i, w) in words.iter().enumerate() {
                buffer.set(&mut system.memory, i as u32, *w);
            }
            handle_request(system, Target::service("nwm::UDS".into(), 0));
            buffer.get(&mut system.memory, 1)
        };

        let host_p2p = P2pHost::start("KIU Test", "", "Pit", 6).expect("p2p host");
        let client_p2p =
            P2pConnection::join(host_p2p.invite_code(), "DarkPit", "").expect("p2p join");

        let (mut host, host_buf) = make_console(host_p2p.link(), 'H');
        let (mut client, client_buf) = make_console(client_p2p.link(), 'C');

        // Host creates a KIU USA network (`0x0003_0110`), up to 4 players.
        let mut net = vec![0u8; 0x108];
        net[0x10..0x14].copy_from_slice(&0x0003_0110u32.to_be_bytes());
        net[0x14] = 1;
        net[0x18..0x1C].copy_from_slice(&0x5566_7788u32.to_be_bytes());
        net[0x1D] = 4;
        host.memory.write_bytes(0x0800_0000, &net);
        let create = [
            0x001D_0044,
            0,
            Descriptor::static_buffer(0x108, 1),
            0x0800_0000,
            Descriptor::static_buffer(0, 0),
            0x0800_0200,
        ];
        assert_eq!(ipc_req(&mut host, &host_buf, &create), 0);

        // Wait for beacon propagation over Iroh QUIC -> scan as KIU EUR (`0x0003_0210`).
        for _ in 0..80 {
            uds::tick(&mut host);
            uds::tick(&mut client);
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut scan = vec![0x000F_0404, 0x1000];
        scan.extend([0u32; 13]);
        scan[4] = 0xFFFF_FFFF;
        scan[5] = 0xFFFF;
        scan.extend([0x0003_0210, 1, 0, 0, (0x1000 << 4) | 12, 0x0800_1000]);
        ipc_req(&mut client, &client_buf, &scan);
        client.cpu.cycles += nanos_to_ticks(300_000_000);
        uds::tick(&mut client);
        let mut scan_reply = vec![0u8; 0x80];
        client.memory.read_bytes(0x0800_1000, &mut scan_reply);
        assert_eq!(
            u32::from_le_bytes(scan_reply[8..12].try_into().unwrap()),
            1,
            "KIU EUR client must discover KIU USA beacon over Iroh P2P"
        );

        // Client connects using host's MAC inside the network struct.
        net[0..6].copy_from_slice(&host_p2p.mac());
        client.memory.write_bytes(0x0800_0000, &net);
        let connect = [
            0x001E_0084,
            1,
            0,
            Descriptor::static_buffer(0x108, 1),
            0x0800_0000,
            Descriptor::static_buffer(0, 0),
            0x0800_0200,
        ];
        ipc_req(&mut client, &client_buf, &connect);
        let mut connected = false;
        for _ in 0..200 {
            uds::tick(&mut host);
            uds::tick(&mut client);
            let _ = ipc_req(&mut client, &client_buf, &[0x000B_0000]);
            if client_buf.get(&mut client.memory, 2) == 9 {
                connected = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(connected, "client should finish 802.11 UDS handshake over Iroh P2P");

        // Bind data channel 1 on both consoles and verify bidirectional 802.11 SecureData delivery.
        assert_eq!(ipc_req(&mut host, &host_buf, &[0x0012_0100, 1, 0x5F4, 1, 0xFFFF]), 0);
        assert_eq!(ipc_req(&mut client, &client_buf, &[0x0012_0100, 2, 0x5F4, 1, 0xFFFF]), 0);

        client.memory.write_bytes(0x0800_0800, b"light-vs-dark");
        assert_eq!(
            ipc_req(
                &mut client,
                &client_buf,
                &[0x0017_0182, 0, 1, 1, 4, 13, 0, Descriptor::static_buffer(13, 0), 0x0800_0800]
            ),
            0
        );
        for _ in 0..100 {
            uds::tick(&mut host);
            uds::tick(&mut client);
            let _ = ipc_req(&mut host, &host_buf, &[0x0014_00C0, 1, 0x172, 0x5C8]);
            if host_buf.get(&mut host.memory, 2) == 13 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(host_buf.get(&mut host.memory, 2), 13);
        let mut received = [0u8; 13];
        host.memory.read_bytes(0x0800_3000, &mut received);
        assert_eq!(&received, b"light-vs-dark");

        // Also test host -> client broadcast over SecureData.
        host.memory.write_bytes(0x0800_0800, b"pit-wins");
        assert_eq!(
            ipc_req(
                &mut host,
                &host_buf,
                &[0x0017_0182, 0, 0xFFFF, 1, 5, 8, 0, Descriptor::static_buffer(8, 0), 0x0800_0800]
            ),
            0
        );
        for _ in 0..100 {
            uds::tick(&mut host);
            uds::tick(&mut client);
            let _ = ipc_req(&mut client, &client_buf, &[0x0014_00C0, 2, 0x172, 0x5C8]);
            if client_buf.get(&mut client.memory, 2) == 8 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(client_buf.get(&mut client.memory, 2), 8);
        let mut got_client = [0u8; 8];
        client.memory.read_bytes(0x0800_3000, &mut got_client);
        assert_eq!(&got_client, b"pit-wins");
    }

    #[test]
    fn p2p_refused_wrong_password_and_duplicate_nick_return_clear_reason() {
        let host = P2pHost::start("Locked Room", "secret", "Pit", 6).expect("p2p host");
        let err_pw = P2pConnection::join(host.invite_code(), "DarkPit", "wrong")
            .err()
            .expect("wrong password must be refused");
        assert!(
            err_pw.contains("password is wrong"),
            "expected clear wrong-password reason, got: {err_pw}"
        );

        let err_nick = P2pConnection::join(host.invite_code(), "Pit", "secret")
            .err()
            .expect("duplicate nickname must be refused");
        assert!(
            err_nick.contains("nickname"),
            "expected clear duplicate-nickname reason, got: {err_nick}"
        );
    }

    #[test]
    fn p2p_host_kick_and_ban_disconnects_and_blocks_rejoin() {
        let host = P2pHost::start("Moderation Room", "", "Pit", 6).expect("p2p host");
        let client_key = SecretKey::generate();

        // Host cannot kick themselves.
        assert!(!host.kick_member(host.mac(), false));

        // Join as Client A and kick (not ban) -> disconnects with kicked reason, can rejoin.
        let client_a = P2pConnection::join_with_privacy_and_key(
            host.invite_code(),
            "DarkPit",
            "",
            P2pPrivacyMode::Hybrid,
            Some(client_key.clone()),
        )
        .expect("client A initial join");
        let a_mac = client_a.mac();
        assert!(host.kick_member(a_mac, false));

        for _ in 0..100 {
            if !client_a.open() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!client_a.open(), "kicked client must disconnect");
        assert!(
            client_a
                .disconnect_reason()
                .as_deref()
                .is_some_and(|r| r.contains("kicked")),
            "expected kicked disconnect reason, got: {:?}",
            client_a.disconnect_reason()
        );
        drop(client_a);

        // Rejoin after kick (not ban) must succeed.
        let client_a2 = P2pConnection::join_with_privacy_and_key(
            host.invite_code(),
            "DarkPit",
            "",
            P2pPrivacyMode::Hybrid,
            Some(client_key.clone()),
        )
        .expect("kicked client should be allowed to rejoin");

        // Now ban Client A -> disconnects with banned reason and blocks rejoin with same key.
        assert!(host.kick_member(client_a2.mac(), true));
        for _ in 0..100 {
            if !client_a2.open() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!client_a2.open(), "banned client must disconnect");
        assert!(
            client_a2
                .disconnect_reason()
                .as_deref()
                .is_some_and(|r| r.contains("banned")),
            "expected banned disconnect reason, got: {:?}",
            client_a2.disconnect_reason()
        );
        drop(client_a2);

        let err_rejoin = P2pConnection::join_with_privacy_and_key(
            host.invite_code(),
            "DarkPitRenamed",
            "",
            P2pPrivacyMode::Hybrid,
            Some(client_key),
        )
        .err()
        .expect("banned endpoint must be refused on rejoin");
        assert!(
            err_rejoin.contains("banned"),
            "expected banned refusal reason, got: {err_rejoin}"
        );

        // Another client with a different endpoint key can still join.
        let client_b = P2pConnection::join_with_privacy_and_key(
            host.invite_code(),
            "Palutena",
            "",
            P2pPrivacyMode::Hybrid,
            Some(SecretKey::generate()),
        )
        .expect("unbanned peer must still be able to join");
        assert!(client_b.open());
    }

    #[test]
    fn relay_only_endpoint_and_strip_ip_addrs_never_expose_ips() {
        let addr = block_on_p2p(async {
            let ep = Endpoint::builder(presets::Minimal)
                .clear_ip_transports()
                .relay_mode(RelayMode::Default)
                .bind()
                .await
                .expect("bind relay-only endpoint");
            let addr = ep.addr();
            let _ = tokio::time::timeout(Duration::from_millis(200), ep.close()).await;
            addr
        });
        assert!(
            addr.ip_addrs().next().is_none(),
            "clear_ip_transports() endpoint must have zero direct IP addresses"
        );

        let fake_ip: std::net::SocketAddr = "203.0.113.10:12345".parse().unwrap();
        let fake_relay: iroh::RelayUrl = "https://use1-1.relay.n0.iroh-canary.iroh.link./"
            .parse()
            .unwrap();
        let mixed = EndpointAddr::from_parts(
            addr.id,
            [
                TransportAddr::Ip(fake_ip),
                TransportAddr::Relay(fake_relay.clone()),
            ],
        );
        let stripped = strip_ip_addrs(&mixed);
        assert_eq!(stripped.id, addr.id);
        assert!(stripped.ip_addrs().next().is_none());
        let relays: Vec<_> = stripped.relay_urls().cloned().collect();
        assert_eq!(relays, vec![fake_relay]);

        // Relay-only join against a direct-IP-only ticket must fail fast with a clear message.
        let ip_only = EndpointAddr::from_parts(addr.id, [TransportAddr::Ip(fake_ip)]);
        let ip_only_ticket = EndpointTicket::new(ip_only).to_string();
        let err = P2pConnection::join_with_privacy(
            &ip_only_ticket,
            "Pit",
            "",
            P2pPrivacyMode::RelayOnly,
        )
        .err()
        .expect("relay-only join against IP-only ticket must fail");
        assert!(
            err.contains("no relay server"),
            "expected clear relay-only error, got: {err}"
        );

        // Attacker-controlled RelayUrl must be stripped and rejected in RelayOnly mode!
        let evil_relay: iroh::RelayUrl = "https://attacker.example/".parse().unwrap();
        let evil_addr = EndpointAddr::from_parts(addr.id, [TransportAddr::Relay(evil_relay)]);
        assert!(
            strip_ip_addrs(&evil_addr).relay_urls().next().is_none(),
            "untrusted relay URL must be stripped"
        );
        let evil_ticket = EndpointTicket::new(evil_addr).to_string();
        assert!(
            P2pConnection::join_with_privacy(&evil_ticket, "Pit", "", P2pPrivacyMode::RelayOnly)
                .is_err(),
            "untrusted attacker relay URL must be rejected under Hide IP"
        );

        // Per-host client key derivation must be deterministic for the same host and unlinkable across hosts.
        let session = generate_client_key();
        let host_a = generate_client_key().public();
        let host_b = generate_client_key().public();
        assert_eq!(
            derive_room_client_key(&session, host_a).public(),
            derive_room_client_key(&session, host_a).public()
        );
        assert_ne!(
            derive_room_client_key(&session, host_a).public(),
            derive_room_client_key(&session, host_b).public()
        );
    }

    #[test]
    fn p2p_path_info_formats_direct_and_relay_regions() {
        let direct = P2pPathInfo {
            kind: P2pPathKind::Direct,
            rtt_ms: Some(42),
        };
        assert!(direct.is_direct());
        assert_eq!(direct.short_label(), "Direct");
        assert_eq!(direct.badge_tag(), "Direct");
        assert_eq!(direct.member_label(), "Direct · 42 ms");

        let use1: RelayUrl = "https://use1-1.relay.n0.iroh.link./".parse().unwrap();
        let usw1: RelayUrl = "https://usw1-1.relay.n0.iroh.link./".parse().unwrap();
        let euc1: RelayUrl = "https://euc1-1.relay.n0.iroh.link./".parse().unwrap();
        let aps1: RelayUrl = "https://aps1-1.relay.n0.iroh.link./".parse().unwrap();
        assert_eq!(relay_region_label(&use1).as_deref(), Some("US-East"));
        assert_eq!(relay_region_label(&usw1).as_deref(), Some("US-West"));
        assert_eq!(relay_region_label(&euc1).as_deref(), Some("EU"));
        assert_eq!(relay_region_label(&aps1).as_deref(), Some("APAC"));

        let relayed = P2pPathInfo {
            kind: P2pPathKind::Relayed {
                region: relay_region_label(&use1),
            },
            rtt_ms: Some(121),
        };
        assert!(!relayed.is_direct());
        assert_eq!(relayed.short_label(), "Relayed (US-East)");
        assert_eq!(relayed.badge_tag(), "Relayed");
        assert_eq!(relayed.member_label(), "Relayed (US-East) · 121 ms");
    }

    #[test]
    #[ignore = "live network test over Number 0 Iroh relay"]
    fn relay_only_host_and_client_exchange_packets_over_live_n0_relay() {
        let host = P2pHost::start_with_privacy(
            "Relay Only Test",
            "pw",
            "Pit",
            6,
            P2pPrivacyMode::RelayOnly,
        )
        .expect("relay-only host start");
        assert!(host.is_relay_only());
        let parsed: EndpointTicket = host.invite_code().parse().expect("valid ticket");
        assert!(
            parsed.endpoint_addr().ip_addrs().next().is_none(),
            "relay-only invite ticket must contain zero IP addresses"
        );
        assert!(
            parsed.endpoint_addr().relay_urls().next().is_some(),
            "relay-only invite ticket must contain a relay URL"
        );

        let client = P2pConnection::join_with_privacy(
            host.invite_code(),
            "DarkPit",
            "pw",
            P2pPrivacyMode::RelayOnly,
        )
        .expect("relay-only client join");
        assert!(client.is_relay_only());

        let host_link = host.link();
        let client_link = client.link();
        host_link.send(client.mac(), b"relay-hi".to_vec());
        let mut received = false;
        for _ in 0..200 {
            if client_link
                .receive()
                .iter()
                .any(|(from, body)| *from == host.mac() && body == b"relay-hi")
            {
                received = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(received, "packet must arrive over live Iroh relay-only path");
    }
}
