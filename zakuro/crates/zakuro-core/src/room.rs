//! rooms, where consoles on different computers meet for local wireless
//! play. a room is a server (direct TCP or Iroh QUIC P2P) each member connects
//! to through a pluggable [`RoomBackend`]. it gives every member a MAC address
//! and passes what one sends on to the member it is for, or to all the others.
//! what goes through is the members' own, the room never looks inside.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub type Mac = [u8; 6];
/// every member of the room.
pub const BROADCAST: Mac = [0xFF; 6];
/// the port a room listens on unless it is told another.
pub const DEFAULT_PORT: u16 = 24873;
/// rooms and members speaking another version do not meet.
const VERSION: u32 = 2;
/// the largest message, a beacon or a packet with room to spare.
const LARGEST: usize = 64 * 1024;
/// largest raw packet payload relayed inside `ToRoom::Packet` / `FromRoom::Packet`,
/// leaving headroom for framing/envelope serialization within `LARGEST`.
const MAX_PACKET_BODY: usize = LARGEST - 64;
const MAX_NICKNAME: usize = 64;
const MAX_GAME: usize = 128;
const MAX_PASSWORD: usize = 256;
const MAX_HANDSHAKES: usize = 32;
const MAX_MEMBERS: usize = 64;
const MAX_BANNED_PEERS: usize = 256;
const MAX_INBOX_PACKETS: usize = 1024;
const MAX_INBOX_BYTES: usize = 8 * 1024 * 1024;
const HUB_MAX_PACKETS_PER_SEC: u32 = 500;
const HUB_MAX_PLAYING_PER_5S: u32 = 6;
const PEER_OUTBOX_CAPACITY: usize = 256;
const CLIENT_OUTBOX_CAPACITY: usize = 512;
/// how long joining waits for the room to answer.
const PATIENCE: Duration = Duration::from_secs(5);
const PING_INTERVAL: Duration = Duration::from_secs(2);
const NO_PING: u32 = u32::MAX;

pub const PROTOCOL_VERSION: u32 = VERSION;
pub const LARGEST_FRAME: usize = LARGEST;
pub const MAX_PACKET_BODY_LEN: usize = MAX_PACKET_BODY;
pub const MAX_NICKNAME_LEN: usize = MAX_NICKNAME;
pub const MAX_GAME_LEN: usize = MAX_GAME;
pub const MAX_PASSWORD_LEN: usize = MAX_PASSWORD;
pub const MAX_ROOM_MEMBERS: usize = MAX_MEMBERS;
pub const PEER_OUTBOX_CAPACITY_LEN: usize = PEER_OUTBOX_CAPACITY;

/// someone in a room, and the game they play.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub nickname: String,
    pub mac: Mac,
    pub game: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ToRoom {
    Hello { version: u32, nickname: String, password: String },
    /// the game the member plays now, none when it plays nothing.
    Playing(String),
    Packet { to: Mac, body: Vec<u8> },
    Ping(u64),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FromRoom {
    Welcome { mac: Mac, name: String },
    Refused(String),
    Members(Vec<Member>),
    Packet { from: Mac, body: Vec<u8> },
    Pong(u64),
}

/// Server-side sink for pushing room messages to a connected member (TCP peer,
/// Iroh stream peer, or in-process host console).
pub trait HubSink: Send + Sync {
    fn try_send(&self, message: FromRoom) -> bool;
    fn shutdown(&self);
}

/// Backend transport backing a [`Connection`] or [`Link`].
pub trait RoomBackend: Send + Sync {
    fn room_name(&self) -> String;
    fn mac(&self) -> Mac;
    fn open(&self) -> bool;
    fn members(&self) -> Vec<Member>;
    fn member_macs(&self) -> Option<Vec<Mac>>;
    fn playing(&self, game: &str);
    fn send(&self, to: Mac, body: Vec<u8>);
    fn receive(&self) -> Vec<(Mac, Vec<u8>)>;
    fn clear_inbox(&self);
    fn ping_ms(&self) -> Option<u32>;
    /// `true` for networked multiplayer rooms, `false` for solo virtual `local_only()` links.
    fn is_networked(&self) -> bool {
        true
    }
}

enum PeerOut {
    Msg(FromRoom),
    Close,
}

enum Outgoing {
    Message(ToRoom),
    Close,
}

pub fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Serializes a room control/data message into a length-prefixed postcard frame.
pub fn encode_frame<T: Serialize>(message: &T) -> std::io::Result<Vec<u8>> {
    let body = postcard::to_allocvec(message).map_err(std::io::Error::other)?;
    if body.len() > LARGEST {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a message too large for a room",
        ));
    }
    let mut framed = Vec::with_capacity(4 + body.len());
    framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
    framed.extend_from_slice(&body);
    Ok(framed)
}

/// Decodes a postcard payload bounded by [`LARGEST_FRAME`].
pub fn decode_frame_body<T: DeserializeOwned>(body: &[u8]) -> std::io::Result<T> {
    if body.len() > LARGEST {
        return Err(std::io::Error::other("a message too large for a room"));
    }
    postcard::from_bytes(body).map_err(std::io::Error::other)
}

fn write<T: Serialize>(stream: &mut impl Write, message: &T) -> std::io::Result<()> {
    let framed = encode_frame(message)?;
    stream.write_all(&framed)
}

fn read<T: DeserializeOwned>(stream: &mut impl Read) -> std::io::Result<T> {
    let mut length = [0u8; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > LARGEST {
        return Err(std::io::Error::other("a message too large for a room"));
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body)?;
    postcard::from_bytes(&body).map_err(std::io::Error::other)
}

fn read_exact_deadline(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> std::io::Result<()> {
    let mut offset = 0;
    while offset < buf.len() {
        let now = Instant::now();
        if now >= deadline {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "room handshake timed out"));
        }
        let remaining = deadline.duration_since(now).max(Duration::from_millis(1));
        stream.set_read_timeout(Some(remaining))?;
        match stream.read(&mut buf[offset..]) {
            Ok(0) => return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "peer closed stream")),
            Ok(n) => offset += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn read_with_deadline<T: DeserializeOwned>(stream: &mut TcpStream, deadline: Instant) -> std::io::Result<T> {
    let mut length = [0u8; 4];
    read_exact_deadline(stream, &mut length, deadline)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > LARGEST {
        return Err(std::io::Error::other("a message too large for a room"));
    }
    let mut body = vec![0; length];
    read_exact_deadline(stream, &mut body, deadline)?;
    postcard::from_bytes(&body).map_err(std::io::Error::other)
}

/// a room this program holds open for others to join.
pub struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    seats: Arc<Mutex<HubCore>>,
    peer_ips: Arc<Mutex<HashMap<Mac, IpAddr>>>,
    banned_ips: Arc<Mutex<HashSet<IpAddr>>>,
    handshaking: Arc<Mutex<Vec<(u64, TcpStream)>>>,
    #[cfg_attr(not(test), allow(dead_code))]
    active_writers: Arc<AtomicUsize>,
    accept_thread: Option<JoinHandle<()>>,
}

struct Peer {
    stream: TcpStream,
    outbox: SyncSender<PeerOut>,
    closed: Arc<AtomicBool>,
}

impl HubSink for Peer {
    /// Enqueues `message` without blocking. Returns `false` if this peer is
    /// already closed or its bounded outbox overflowed; callers must invoke
    /// `shutdown()` after releasing `HubCore`.
    fn try_send(&self, message: FromRoom) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        self.outbox.try_send(PeerOut::Msg(message)).is_ok()
    }

    fn shutdown(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self.outbox.try_send(PeerOut::Close);
        }
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

pub fn shutdown_all(sinks: Vec<Arc<dyn HubSink>>) {
    for sink in sinks {
        sink.shutdown();
    }
}

struct WriterGuard(Arc<AtomicUsize>);

impl Drop for WriterGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct HandshakeGuard {
    id: u64,
    count: Arc<AtomicUsize>,
    handshaking: Arc<Mutex<Vec<(u64, TcpStream)>>>,
}

impl Drop for HandshakeGuard {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::AcqRel);
        if let Ok(mut list) = self.handshaking.lock() {
            list.retain(|(entry_id, _)| *entry_id != self.id);
        }
    }
}

struct MemberRate {
    pkt_window_start: Instant,
    pkts_in_window: u32,
    playing_window_start: Instant,
    playing_in_window: u32,
}

impl MemberRate {
    fn new(now: Instant) -> Self {
        Self {
            pkt_window_start: now,
            pkts_in_window: 0,
            playing_window_start: now,
            playing_in_window: 0,
        }
    }

    fn allow_packet(&mut self, now: Instant) -> bool {
        if now.duration_since(self.pkt_window_start) >= Duration::from_secs(1) {
            self.pkt_window_start = now;
            self.pkts_in_window = 0;
        }
        if self.pkts_in_window >= HUB_MAX_PACKETS_PER_SEC {
            return false;
        }
        self.pkts_in_window += 1;
        true
    }

    fn allow_playing(&mut self, now: Instant) -> bool {
        if now.duration_since(self.playing_window_start) >= Duration::from_secs(5) {
            self.playing_window_start = now;
            self.playing_in_window = 0;
        }
        if self.playing_in_window >= HUB_MAX_PLAYING_PER_5S {
            return false;
        }
        self.playing_in_window += 1;
        true
    }
}

/// Transport-agnostic room seat table and packet router shared by Direct TCP
/// (`Server`) and Iroh QUIC P2P (`P2pHost`).
pub struct HubCore {
    name: String,
    password: String,
    most: usize,
    /// The members, and the sink each is pushed messages through.
    taken: Vec<(Member, Arc<dyn HubSink>)>,
    /// Per-member rate-limiting state.
    rates: HashMap<Mac, MemberRate>,
    /// The last part of the next MAC address handed out.
    next: u32,
}

impl HubCore {
    pub fn new(name: &str, password: &str, most: usize) -> Self {
        Self {
            name: truncate_utf8(name, MAX_NICKNAME),
            password: truncate_utf8(password, MAX_PASSWORD),
            most: most.clamp(2, MAX_MEMBERS),
            taken: Vec::new(),
            rates: HashMap::new(),
            next: 1,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn members(&self) -> Vec<Member> {
        self.taken.iter().map(|(member, _)| member.clone()).collect()
    }

    /// Validates a join handshake, assigns a deterministic `02:5A:4B:...` MAC,
    /// enqueues `Welcome` + initial `Members` onto `sink`, and broadcasts the
    /// updated member list to existing sinks. Returns failed sinks to shut down
    /// after releasing the lock.
    pub fn join(
        &mut self,
        version: u32,
        nickname: String,
        password: String,
        sink: Arc<dyn HubSink>,
    ) -> Result<(Mac, Vec<Arc<dyn HubSink>>), String> {
        if version != VERSION {
            return Err("the room is for another version of Zakuro".to_owned());
        }
        if nickname.len() > MAX_NICKNAME {
            return Err("nickname is too long".to_owned());
        }
        if password.len() > MAX_PASSWORD {
            return Err("password is too long".to_owned());
        }
        if !self.password.is_empty() && password != self.password {
            return Err("the password is wrong".to_owned());
        }
        if self.taken.len() >= self.most {
            return Err("the room is full".to_owned());
        }
        if self.taken.iter().any(|(member, _)| member.nickname == nickname) {
            return Err("someone in the room has that nickname".to_owned());
        }

        let number = self.next;
        self.next += 1;
        let mac = [0x02, 0x5A, 0x4B, (number >> 16) as u8, (number >> 8) as u8, number as u8];
        let welcome = FromRoom::Welcome { mac, name: self.name.clone() };
        self.taken.push((
            Member { nickname, mac, game: String::new() },
            sink.clone(),
        ));
        let initial_members = FromRoom::Members(self.members());
        let mut failed = Vec::new();
        if !sink.try_send(welcome) || !sink.try_send(initial_members) {
            failed.push(sink);
        }
        failed.extend(self.announce(Some(mac)));
        Ok((mac, failed))
    }

    /// Routes an incoming member message and returns any sinks whose outboxes
    /// overflowed or closed so callers can shut them down after unlocking.
    pub fn handle_message(&mut self, from: Mac, message: ToRoom) -> Vec<Arc<dyn HubSink>> {
        if !self.taken.iter().any(|(member, _)| member.mac == from) {
            return Vec::new();
        }
        match message {
            ToRoom::Packet { to, body } => {
                if body.len() > MAX_PACKET_BODY {
                    log::warn!("room: dropping oversized packet ({} bytes) from {from:02X?}", body.len());
                    Vec::new()
                } else {
                    let now = Instant::now();
                    let allowed = self
                        .rates
                        .entry(from)
                        .or_insert_with(|| MemberRate::new(now))
                        .allow_packet(now);
                    if !allowed {
                        return Vec::new();
                    }
                    let packet = FromRoom::Packet { from, body };
                    self.broadcast(Some(from), Some(to), &packet)
                }
            }
            ToRoom::Playing(game) => {
                let game = truncate_utf8(&game, MAX_GAME);
                let Some((member, _)) = self.taken.iter_mut().find(|(member, _)| member.mac == from) else {
                    return Vec::new();
                };
                if member.game == game {
                    return Vec::new();
                }
                let now = Instant::now();
                if !self
                    .rates
                    .entry(from)
                    .or_insert_with(|| MemberRate::new(now))
                    .allow_playing(now)
                {
                    return Vec::new();
                }
                member.game = game;
                self.announce(None)
            }
            ToRoom::Ping(seq) => {
                let mut failed = Vec::new();
                if let Some((_, sink)) = self.taken.iter().find(|(member, _)| member.mac == from) {
                    if !sink.try_send(FromRoom::Pong(seq)) {
                        failed.push(sink.clone());
                    }
                }
                failed
            }
            ToRoom::Hello { .. } => Vec::new(),
        }
    }

    pub fn remove(&mut self, mac: Mac) -> Vec<Arc<dyn HubSink>> {
        self.taken.retain(|(member, _)| member.mac != mac);
        self.rates.remove(&mac);
        self.announce(None)
    }

    /// Removes `mac` from the room, sends them `FromRoom::Refused(reason)` if possible,
    /// and announces the updated member list to everyone else. Returns `(found, failed_sinks)`.
    pub fn kick(&mut self, mac: Mac, reason: &str) -> (bool, Vec<Arc<dyn HubSink>>) {
        let Some(pos) = self.taken.iter().position(|(member, _)| member.mac == mac) else {
            return (false, Vec::new());
        };
        let (_, sink) = self.taken.remove(pos);
        self.rates.remove(&mac);
        let mut failed = Vec::new();
        if !sink.try_send(FromRoom::Refused(reason.to_owned())) {
            failed.push(sink);
        }
        failed.extend(self.announce(None));
        (true, failed)
    }

    pub fn all_sinks(&self) -> Vec<Arc<dyn HubSink>> {
        self.taken.iter().map(|(_, sink)| sink.clone()).collect()
    }

    fn broadcast(
        &self,
        exclude: Option<Mac>,
        to: Option<Mac>,
        message: &FromRoom,
    ) -> Vec<Arc<dyn HubSink>> {
        let mut failed = Vec::new();
        for (member, sink) in &self.taken {
            if exclude.is_some_and(|mac| member.mac == mac) {
                continue;
            }
            if to.is_some_and(|target| target != BROADCAST && member.mac != target) {
                continue;
            }
            if !sink.try_send(message.clone()) {
                failed.push(sink.clone());
            }
        }
        failed
    }

    fn announce(&self, exclude: Option<Mac>) -> Vec<Arc<dyn HubSink>> {
        let members = FromRoom::Members(self.members());
        self.broadcast(exclude, None, &members)
    }
}

impl Server {
    /// opens a room on port, 0 for any free one, for up to most members.
    pub fn start(port: u16, name: &str, password: &str, most: usize) -> std::io::Result<Server> {
        let listener = TcpListener::bind(("0.0.0.0", port))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let seats = Arc::new(Mutex::new(HubCore::new(name, password, most)));
        let peer_ips: Arc<Mutex<HashMap<Mac, IpAddr>>> = Arc::new(Mutex::new(HashMap::new()));
        let banned_ips: Arc<Mutex<HashSet<IpAddr>>> = Arc::new(Mutex::new(HashSet::new()));
        let handshakes = Arc::new(AtomicUsize::new(0));
        let handshaking: Arc<Mutex<Vec<(u64, TcpStream)>>> = Arc::new(Mutex::new(Vec::new()));
        let active_writers = Arc::new(AtomicUsize::new(0));
        let next_handshake_id = AtomicU64::new(1);
        let (stopping, room, ips, banned, hs_list, writers) = (
            stop.clone(),
            seats.clone(),
            peer_ips.clone(),
            banned_ips.clone(),
            handshaking.clone(),
            active_writers.clone(),
        );
        let accept_thread = std::thread::Builder::new().name("room".into()).spawn(move || {
            while !stopping.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, address)) => {
                        if stopping.load(Ordering::Relaxed) {
                            let _ = stream.shutdown(Shutdown::Both);
                            break;
                        }
                        if banned.lock().is_ok_and(|set| set.contains(&address.ip())) {
                            let _ = stream.shutdown(Shutdown::Both);
                            continue;
                        }
                        let claimed = handshakes
                            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                                (current < MAX_HANDSHAKES).then_some(current + 1)
                            })
                            .is_ok();
                        if !claimed {
                            let _ = stream.shutdown(Shutdown::Both);
                            continue;
                        }
                        let id = next_handshake_id.fetch_add(1, Ordering::Relaxed);
                        if let Ok(clone) = stream.try_clone() {
                            if let Ok(mut list) = hs_list.lock() {
                                list.push((id, clone));
                            }
                        }
                        let guard = HandshakeGuard {
                            id,
                            count: handshakes.clone(),
                            handshaking: hs_list.clone(),
                        };
                        let (stopping, room, ips, banned, writers) = (
                            stopping.clone(),
                            room.clone(),
                            ips.clone(),
                            banned.clone(),
                            writers.clone(),
                        );
                        if std::thread::Builder::new()
                            .name("room member".into())
                            .spawn(move || {
                                seat(
                                    stream,
                                    address.ip(),
                                    address.to_string(),
                                    &room,
                                    &ips,
                                    &banned,
                                    &stopping,
                                    guard,
                                    writers,
                                )
                            })
                            .is_err()
                        {
                            let _ = ();
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
                    Err(error) => {
                        log::warn!("the room stopped taking members, {error}");
                        break;
                    }
                }
            }
        })?;
        log::info!("room {name} open on port {port}");
        Ok(Server {
            port,
            stop,
            seats,
            peer_ips,
            banned_ips,
            handshaking,
            active_writers,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn members(&self) -> Vec<Member> {
        self.seats.lock().map(|seats| seats.members()).unwrap_or_default()
    }

    /// Kicks a member from the room, optionally banning their IP address for the
    /// lifetime of this room (ignoring loopback so local hosts cannot self-ban).
    pub fn kick_member(&self, mac: Mac, ban: bool) -> bool {
        let reason = if ban {
            "You were banned from this room."
        } else {
            "You were kicked from this room."
        };
        // Hold `seats` across ban recording and `kick()` to eliminate join-vs-ban TOCTOU races.
        let (kicked, failed) = match self.seats.lock() {
            Ok(mut seats) => {
                let (kicked, failed) = seats.kick(mac, reason);
                if kicked {
                    let peer_ip = self.peer_ips.lock().ok().and_then(|mut ips| ips.remove(&mac));
                    if ban {
                        if let Some(ip) = peer_ip {
                            if !ip.is_loopback() {
                                if let Ok(mut banned) = self.banned_ips.lock() {
                                    if banned.len() < MAX_BANNED_PEERS {
                                        banned.insert(ip);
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

    #[cfg(test)]
    fn active_writers_counter(&self) -> Arc<AtomicUsize> {
        self.active_writers.clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        if let Ok(mut list) = self.handshaking.lock() {
            for (_, stream) in list.drain(..) {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        let sinks = self
            .seats
            .lock()
            .map(|seats| seats.all_sinks())
            .unwrap_or_default();
        shutdown_all(sinks);
    }
}

/// a member's time in the room, from its hello to its leaving.
#[allow(clippy::too_many_arguments)]
fn seat(
    mut stream: TcpStream,
    peer_ip: IpAddr,
    address: String,
    seats: &Mutex<HubCore>,
    peer_ips: &Mutex<HashMap<Mac, IpAddr>>,
    banned_ips: &Mutex<HashSet<IpAddr>>,
    stop: &AtomicBool,
    handshake_guard: HandshakeGuard,
    active_writers: Arc<AtomicUsize>,
) {
    // on Windows a stream takes the listener's not blocking, and the member
    // would be gone at the first read with nothing to read yet
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(PATIENCE));
    let deadline = Instant::now() + PATIENCE;
    let Ok(ToRoom::Hello { version, nickname, password }) = read_with_deadline(&mut stream, deadline) else { return };
    if stop.load(Ordering::Relaxed) {
        return;
    }
    if banned_ips.lock().is_ok_and(|banned| banned.contains(&peer_ip)) {
        let _ = write(&mut stream, &FromRoom::Refused("You are banned from this room.".into()));
        return;
    }
    let _ = stream.set_read_timeout(None);
    let Ok(mut writer_stream) = stream.try_clone() else { return };
    let Ok(shutdown_stream) = stream.try_clone() else { return };
    let _ = writer_stream.set_write_timeout(Some(PATIENCE));
    let (outbox, outgoing) = sync_channel::<PeerOut>(PEER_OUTBOX_CAPACITY);
    let closed = Arc::new(AtomicBool::new(false));
    let peer = Arc::new(Peer { stream: shutdown_stream, outbox, closed: closed.clone() });
    let sink: Arc<dyn HubSink> = peer.clone();
    let (mac, failed_on_join) = {
        let joined = {
            let Ok(mut room) = seats.lock() else { return };
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if banned_ips.lock().is_ok_and(|banned| banned.contains(&peer_ip)) {
                Err("You are banned from this room.".into())
            } else {
                let res = room.join(version, nickname.clone(), password, sink);
                if let Ok((mac, _)) = &res {
                    if let Ok(mut ips) = peer_ips.lock() {
                        ips.insert(*mac, peer_ip);
                    }
                }
                res
            }
        };
        match joined {
            Ok(joined) => joined,
            Err(reason) => {
                let _ = write(&mut stream, &FromRoom::Refused(reason));
                return;
            }
        }
    };
    shutdown_all(failed_on_join);
    drop(handshake_guard);
    // Move ONLY `writer_closed`, `writer_stream`, `outgoing`, and `writer_guard` into
    // the writer thread — NEVER `Arc<Peer>` (which owns `SyncSender<PeerOut>`) — so the
    // writer exits immediately on disconnect or `Server::drop` with zero thread/FD leaks.
    active_writers.fetch_add(1, Ordering::AcqRel);
    let writer_guard = WriterGuard(active_writers);
    let writer_closed = closed;
    if std::thread::Builder::new()
        .name("room member write".into())
        .spawn(move || {
            let _guard = writer_guard;
            for item in outgoing {
                if writer_closed.load(Ordering::Acquire) {
                    break;
                }
                match item {
                    PeerOut::Close => break,
                    PeerOut::Msg(message) => {
                        let is_refused = matches!(message, FromRoom::Refused(_));
                        if write(&mut writer_stream, &message).is_err() || is_refused {
                            let _ = writer_stream.flush();
                            writer_closed.store(true, Ordering::Release);
                            let _ = writer_stream.shutdown(Shutdown::Both);
                            break;
                        }
                    }
                }
            }
        })
        .is_err()
    {
        peer.shutdown();
        if let Ok(mut ips) = peer_ips.lock() {
            ips.remove(&mac);
        }
        let failed = seats
            .lock()
            .ok()
            .map(|mut room| room.remove(mac))
            .unwrap_or_default();
        shutdown_all(failed);
        return;
    }
    log::info!("{nickname} joined the room from {address}");
    while !stop.load(Ordering::Relaxed) {
        let Ok(message) = read::<ToRoom>(&mut stream) else { break };
        let failed = {
            let Ok(mut room) = seats.lock() else { break };
            room.handle_message(mac, message)
        };
        shutdown_all(failed);
    }
    peer.shutdown();
    if let Ok(mut ips) = peer_ips.lock() {
        ips.remove(&mac);
    }
    let failed = seats
        .lock()
        .ok()
        .map(|mut room| room.remove(mac))
        .unwrap_or_default();
    shutdown_all(failed);
    log::info!("{nickname} left the room");
}

/// what the connection to a room and the console's side of it share.
struct Shared {
    mac: Mac,
    room: String,
    open: AtomicBool,
    /// `None` until the server sends its first `FromRoom::Members` list.
    members: Mutex<Option<Vec<Member>>>,
    /// what came for the console, from whom, oldest first.
    inbox: Mutex<VecDeque<(Mac, Vec<u8>)>>,
    ping_ms: AtomicU32,
    pending_ping: Mutex<Option<(u64, Instant)>>,
    disconnect_reason: Mutex<Option<String>>,
}

struct TcpLinkBackend {
    outbox: SyncSender<Outgoing>,
    shared: Arc<Shared>,
}

impl RoomBackend for TcpLinkBackend {
    fn room_name(&self) -> String {
        self.shared.room.clone()
    }

    fn mac(&self) -> Mac {
        self.shared.mac
    }

    fn open(&self) -> bool {
        self.shared.open.load(Ordering::Relaxed)
    }

    fn members(&self) -> Vec<Member> {
        self.shared
            .members
            .lock()
            .ok()
            .and_then(|members| members.clone())
            .unwrap_or_default()
    }

    fn member_macs(&self) -> Option<Vec<Mac>> {
        self.shared
            .members
            .lock()
            .ok()
            .and_then(|members| members.as_ref().map(|list| list.iter().map(|m| m.mac).collect()))
    }

    fn playing(&self, game: &str) {
        let _ = self.outbox.try_send(Outgoing::Message(ToRoom::Playing(truncate_utf8(game, MAX_GAME))));
    }

    fn send(&self, to: Mac, body: Vec<u8>) {
        if body.len() > MAX_PACKET_BODY {
            log::warn!("room: refusing to queue oversized packet ({} bytes)", body.len());
            return;
        }
        let _ = self.outbox.try_send(Outgoing::Message(ToRoom::Packet { to, body }));
    }

    fn receive(&self) -> Vec<(Mac, Vec<u8>)> {
        self.shared.inbox.lock().map(|mut inbox| inbox.drain(..).collect()).unwrap_or_default()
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

/// this program in a room.
pub struct Connection {
    stream: TcpStream,
    backend: Arc<TcpLinkBackend>,
}

impl Connection {
    /// joins the room at address, host:port, under nickname.
    pub fn join(address: &str, nickname: &str, password: &str) -> Result<Connection, String> {
        let targets: Vec<_> = address
            .to_socket_addrs()
            .map_err(|error| format!("{address} is not an address, {error}"))?
            .collect();
        if targets.is_empty() {
            return Err(format!("{address} is not an address"));
        }
        let deadline = Instant::now() + PATIENCE;
        let mut last_error = None;
        let mut stream = None;
        for target in targets {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match TcpStream::connect_timeout(&target, remaining) {
                Ok(connected) => {
                    stream = Some(connected);
                    break;
                }
                Err(error) => last_error = Some(error),
            }
        }
        let mut stream = stream.ok_or_else(|| match last_error {
            Some(error) => format!("could not reach {address}, {error}"),
            None => format!("could not reach {address}, timed out"),
        })?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_write_timeout(Some(PATIENCE));
        let hello = ToRoom::Hello {
            version: VERSION,
            nickname: truncate_utf8(nickname, MAX_NICKNAME),
            password: truncate_utf8(password, MAX_PASSWORD),
        };
        write(&mut stream, &hello).map_err(|error| format!("could not greet the room, {error}"))?;
        let (mac, room) = match read_with_deadline::<FromRoom>(&mut stream, deadline) {
            Ok(FromRoom::Welcome { mac, name }) => (mac, name),
            Ok(FromRoom::Refused(reason)) => return Err(format!("the room turned you away, {reason}")),
            Ok(_) => return Err("the room answered something else".into()),
            Err(error) => return Err(format!("the room did not answer, {error}")),
        };
        stream.set_read_timeout(None).map_err(|error| error.to_string())?;
        let shared = Arc::new(Shared {
            mac,
            room,
            open: AtomicBool::new(true),
            members: Mutex::new(None),
            inbox: Mutex::new(VecDeque::new()),
            ping_ms: AtomicU32::new(NO_PING),
            pending_ping: Mutex::new(None),
            disconnect_reason: Mutex::new(None),
        });

        // what this side sends goes through a thread of its own, the
        // console never waits on the network
        let (outbox, outgoing) = sync_channel::<Outgoing>(CLIENT_OUTBOX_CAPACITY);
        let mut writer = stream.try_clone().map_err(|error| error.to_string())?;
        let _ = writer.set_write_timeout(Some(PATIENCE));
        let sending = shared.clone();
        std::thread::Builder::new()
            .name("room sending".into())
            .spawn(move || {
                let send_ping = |seq: &mut u64, writer: &mut TcpStream, last: &mut Instant| -> bool {
                    let current = *seq;
                    *seq += 1;
                    if let Ok(mut pending) = sending.pending_ping.lock() {
                        *pending = Some((current, Instant::now()));
                    }
                    *last = Instant::now();
                    if write(writer, &ToRoom::Ping(current)).is_err() {
                        sending.open.store(false, Ordering::Relaxed);
                        return false;
                    }
                    true
                };

                let mut ping_seq = 1u64;
                let mut last_ping = Instant::now();
                if send_ping(&mut ping_seq, &mut writer, &mut last_ping) {
                    loop {
                        let wait = PING_INTERVAL.saturating_sub(last_ping.elapsed());
                        match outgoing.recv_timeout(wait) {
                            Ok(Outgoing::Close) | Err(RecvTimeoutError::Disconnected) => break,
                            Ok(Outgoing::Message(message)) => {
                                if write(&mut writer, &message).is_err() {
                                    sending.open.store(false, Ordering::Relaxed);
                                    break;
                                }
                                if last_ping.elapsed() >= PING_INTERVAL
                                    && !send_ping(&mut ping_seq, &mut writer, &mut last_ping)
                                {
                                    break;
                                }
                            }
                            Err(RecvTimeoutError::Timeout) => {
                                if !send_ping(&mut ping_seq, &mut writer, &mut last_ping) {
                                    break;
                                }
                            }
                        }
                    }
                }
                let _ = writer.flush();
                let _ = writer.shutdown(Shutdown::Both);
            })
            .map_err(|error| error.to_string())?;
        let mut reader = stream.try_clone().map_err(|error| error.to_string())?;
        let receiving = shared.clone();
        let close_outbox = outbox.clone();
        std::thread::Builder::new()
            .name("room receiving".into())
            .spawn(move || {
                while let Ok(message) = read::<FromRoom>(&mut reader) {
                    match message {
                        FromRoom::Members(members) => {
                            let bounded: Vec<Member> = members
                                .into_iter()
                                .take(MAX_MEMBERS)
                                .map(|m| Member {
                                    nickname: truncate_utf8(&m.nickname, MAX_NICKNAME),
                                    mac: m.mac,
                                    game: truncate_utf8(&m.game, MAX_GAME),
                                })
                                .collect();
                            if let Ok(mut known) = receiving.members.lock() {
                                *known = Some(bounded);
                            }
                        }
                        FromRoom::Packet { from, body } => {
                            if body.len() > MAX_PACKET_BODY {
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
                receiving.open.store(false, Ordering::Relaxed);
                let _ = close_outbox.try_send(Outgoing::Close);
                log::info!("left the room");
            })
            .map_err(|error| error.to_string())?;
        log::info!("joined the room {} as {nickname}", shared.room);
        let backend = Arc::new(TcpLinkBackend { outbox, shared });
        Ok(Connection { stream, backend })
    }

    /// Returns the shared [`RoomBackend`] handle backing this connection.
    pub fn backend(&self) -> Arc<dyn RoomBackend> {
        self.backend.clone()
    }

    /// the room's name.
    pub fn room(&self) -> &str {
        &self.backend.shared.room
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

    pub fn disconnect_reason(&self) -> Option<String> {
        self.backend
            .shared
            .disconnect_reason
            .lock()
            .ok()
            .and_then(|r| r.clone())
    }

    /// tells the room the game this member plays, none for none.
    pub fn playing(&self, game: &str) {
        self.backend.playing(game);
    }

    /// the console's way into the room, which leaves what came before it.
    pub fn link(&self) -> Link {
        self.backend.clear_inbox();
        Link::from_backend(self.backend.clone())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.backend.shared.open.store(false, Ordering::Relaxed);
        let close_sent = self.backend.outbox.try_send(Outgoing::Close).is_ok();
        // Shut down the read half immediately so `"room receiving"` exits without
        // blocking; keep the write half open when `Outgoing::Close` is queued so
        // `"room sending"` flushes any pending leave packet before closing.
        if close_sent {
            let _ = self.stream.shutdown(Shutdown::Read);
        } else {
            let _ = self.stream.shutdown(Shutdown::Both);
        }
    }
}

struct PairBackend {
    outbox: SyncSender<Outgoing>,
    mac: Mac,
    open: AtomicBool,
    members: Arc<Mutex<Option<Vec<Member>>>>,
    inbox: Arc<Mutex<VecDeque<(Mac, Vec<u8>)>>>,
}

impl RoomBackend for PairBackend {
    fn room_name(&self) -> String {
        "pair".to_owned()
    }

    fn mac(&self) -> Mac {
        self.mac
    }

    fn open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    fn members(&self) -> Vec<Member> {
        self.members
            .lock()
            .ok()
            .and_then(|members| members.clone())
            .unwrap_or_default()
    }

    fn member_macs(&self) -> Option<Vec<Mac>> {
        self.members
            .lock()
            .ok()
            .and_then(|members| members.as_ref().map(|list| list.iter().map(|m| m.mac).collect()))
    }

    fn playing(&self, _game: &str) {}

    fn send(&self, to: Mac, body: Vec<u8>) {
        if body.len() > MAX_PACKET_BODY {
            log::warn!("room: refusing to queue oversized packet ({} bytes)", body.len());
            return;
        }
        let _ = self.outbox.try_send(Outgoing::Message(ToRoom::Packet { to, body }));
    }

    fn receive(&self) -> Vec<(Mac, Vec<u8>)> {
        self.inbox.lock().map(|mut inbox| inbox.drain(..).collect()).unwrap_or_default()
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

/// what the console sends into a room and takes out of it.
#[derive(Clone)]
pub struct Link {
    backend: Arc<dyn RoomBackend>,
}

impl Link {
    pub fn from_backend(backend: Arc<dyn RoomBackend>) -> Self {
        Self { backend }
    }

    pub fn mac(&self) -> Mac {
        self.backend.mac()
    }

    /// whether the room is still there.
    pub fn open(&self) -> bool {
        self.backend.open()
    }

    /// `true` when backed by an actual multiplayer room, `false` for solo `local_only()`.
    pub fn is_networked(&self) -> bool {
        self.backend.is_networked()
    }

    /// the MAC addresses currently present in the room, once the room has
    /// reported its member list.
    pub fn member_macs(&self) -> Option<Vec<Mac>> {
        self.backend.member_macs()
    }

    pub fn ping_ms(&self) -> Option<u32> {
        self.backend.ping_ms()
    }

    /// sends body to the member with the address, or to everyone.
    pub fn send(&self, to: Mac, body: Vec<u8>) {
        self.backend.send(to, body);
    }

    /// what came since the last call, and from whom.
    pub fn receive(&self) -> Vec<(Mac, Vec<u8>)> {
        self.backend.receive()
    }

    /// a link no room is behind, which hands what is sent to the other end
    /// of the pair, for two consoles in one program.
    pub fn pair() -> (Link, Link) {
        let first_mac = [0x02, 0x5A, 0x4B, 0, 0, 1];
        let second_mac = [0x02, 0x5A, 0x4B, 0, 0, 2];
        let initial_members = vec![
            Member { nickname: "first".into(), mac: first_mac, game: String::new() },
            Member { nickname: "second".into(), mac: second_mac, game: String::new() },
        ];
        let make = |mac: Mac| {
            (
                mac,
                Arc::new(Mutex::new(Some(initial_members.clone()))),
                Arc::new(Mutex::new(VecDeque::new())),
            )
        };
        let (first_mac, first_members, first_inbox) = make(first_mac);
        let (second_mac, second_members, second_inbox) = make(second_mac);
        let carry = |from_mac: Mac, to_mac: Mac, to_members: Arc<Mutex<Option<Vec<Member>>>>, to_inbox: Arc<Mutex<VecDeque<(Mac, Vec<u8>)>>>| {
            let (outbox, outgoing) = sync_channel::<Outgoing>(CLIENT_OUTBOX_CAPACITY);
            std::thread::spawn(move || {
                for item in outgoing {
                    match item {
                        Outgoing::Close => break,
                        Outgoing::Message(ToRoom::Packet { to: address, body }) => {
                            if address == BROADCAST || address == to_mac {
                                if let Ok(mut inbox) = to_inbox.lock() {
                                    inbox.push_back((from_mac, body));
                                }
                            }
                        }
                        Outgoing::Message(_) => {}
                    }
                }
                if let Ok(mut members) = to_members.lock() {
                    if let Some(list) = members.as_mut() {
                        list.retain(|member| member.mac != from_mac);
                    }
                }
            });
            outbox
        };
        let first_out = carry(first_mac, second_mac, second_members.clone(), second_inbox.clone());
        let second_out = carry(second_mac, first_mac, first_members.clone(), first_inbox.clone());
        let first_link = Link::from_backend(Arc::new(PairBackend {
            outbox: first_out,
            mac: first_mac,
            open: AtomicBool::new(true),
            members: first_members,
            inbox: first_inbox,
        }));
        let second_link = Link::from_backend(Arc::new(PairBackend {
            outbox: second_out,
            mac: second_mac,
            open: AtomicBool::new(true),
            members: second_members,
            inbox: second_inbox,
        }));
        (first_link, second_link)
    }

    /// A virtual local-wireless link with no network room behind it, allowing solo UDS
    /// host sessions (such as Kid Icarus: Uprising `Together -> Nearby` bot matches).
    pub fn local_only() -> Link {
        struct LocalOnlyBackend;
        impl RoomBackend for LocalOnlyBackend {
            fn room_name(&self) -> String { "local".to_owned() }
            fn mac(&self) -> Mac { [0x02, 0x5A, 0x4B, 0x00, 0x00, 0x01] }
            fn open(&self) -> bool { true }
            fn members(&self) -> Vec<Member> { Vec::new() }
            fn member_macs(&self) -> Option<Vec<Mac>> { Some(Vec::new()) }
            fn playing(&self, _game: &str) {}
            fn send(&self, _to: Mac, _body: Vec<u8>) {}
            fn receive(&self) -> Vec<(Mac, Vec<u8>)> { Vec::new() }
            fn clear_inbox(&self) {}
            fn ping_ms(&self) -> Option<u32> { Some(0) }
            fn is_networked(&self) -> bool { false }
        }
        Link::from_backend(Arc::new(LocalOnlyBackend))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// two members of a room get their own addresses, see each other, and
    /// what one sends to the other or to everyone reaches the other only.
    #[test]
    fn a_room_passes_packets_between_members() {
        let server = Server::start(0, "test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let first = Connection::join(&address, "first", "").unwrap();
        let second = Connection::join(&address, "second", "").unwrap();
        assert_ne!(first.mac(), second.mac());
        assert!(Connection::join(&address, "first", "").is_err(), "a nickname taken");

        let (to_first, to_second) = (first.link(), second.link());
        to_first.send(second.mac(), b"hello".to_vec());
        to_second.send(BROADCAST, b"all".to_vec());
        let wait = |link: &Link| {
            for _ in 0..200 {
                let got = link.receive();
                if !got.is_empty() {
                    return got;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Vec::new()
        };
        assert_eq!(wait(&to_second), vec![(first.mac(), b"hello".to_vec())]);
        assert_eq!(wait(&to_first), vec![(second.mac(), b"all".to_vec())]);
        for _ in 0..200 {
            if first.members().len() == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(first.members().len(), 2);
        drop(second);
        for _ in 0..200 {
            if first.members().len() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(server.members().len(), 1);
    }

    /// BLOCKER-7: a slow/stalled peer that never reads must not block broadcasts
    /// between healthy peers.
    #[test]
    fn stalled_peer_does_not_block_healthy_peers() {
        let server = Server::start(0, "stall-test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());

        // Connect a raw peer that completes Hello and then NEVER reads from its socket.
        let mut stalled = TcpStream::connect(&address).unwrap();
        stalled.set_nodelay(true).unwrap();
        write(
            &mut stalled,
            &ToRoom::Hello {
                version: VERSION,
                nickname: "stalled".into(),
                password: String::new(),
            },
        )
        .unwrap();
        let welcome: FromRoom = read(&mut stalled).unwrap();
        assert!(matches!(welcome, FromRoom::Welcome { .. }));

        let healthy_a = Connection::join(&address, "healthy_a", "").unwrap();
        let healthy_b = Connection::join(&address, "healthy_b", "").unwrap();
        let link_a = healthy_a.link();
        let link_b = healthy_b.link();

        // Flood large broadcasts from healthy_a to saturate the stalled peer's outbox/TCP buffer.
        let payload = vec![0x42u8; 32 * 1024];
        let started = Instant::now();
        for _ in 0..320 {
            link_a.send(BROADCAST, payload.clone());
        }
        link_a.send(healthy_b.mac(), b"ping-after-flood".to_vec());

        // healthy_b must receive the ping well within 2 seconds (never blocked by PATIENCE=5s).
        let mut got_ping = false;
        while started.elapsed() < Duration::from_secs(2) {
            for (from, body) in link_b.receive() {
                if from == healthy_a.mac() && body == b"ping-after-flood" {
                    got_ping = true;
                    break;
                }
            }
            if got_ping {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(got_ping, "healthy peer must receive packet without head-of-line blocking");
        drop(stalled);
    }

    /// BLOCKER-7: oversized nickname and oversized raw packets are rejected without
    /// disconnecting healthy peers.
    #[test]
    fn oversized_nickname_and_packet_rejected_without_affecting_healthy_peers() {
        let server = Server::start(0, "bounds-test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());

        let healthy_a = Connection::join(&address, "alice", "").unwrap();
        let healthy_b = Connection::join(&address, "bob", "").unwrap();
        let link_a = healthy_a.link();
        let link_b = healthy_b.link();

        // Raw client sends an oversized nickname (> MAX_NICKNAME) directly.
        let mut raw_nick = TcpStream::connect(&address).unwrap();
        write(
            &mut raw_nick,
            &ToRoom::Hello {
                version: VERSION,
                nickname: "x".repeat(MAX_NICKNAME + 10),
                password: String::new(),
            },
        )
        .unwrap();
        let reply: FromRoom = read(&mut raw_nick).unwrap();
        assert!(matches!(reply, FromRoom::Refused(_)), "oversized nickname must be refused");

        // Raw client joins cleanly, then sends an oversized frame header (> LARGEST).
        let mut bad_peer = TcpStream::connect(&address).unwrap();
        write(
            &mut bad_peer,
            &ToRoom::Hello {
                version: VERSION,
                nickname: "bad".into(),
                password: String::new(),
            },
        )
        .unwrap();
        let _welcome: FromRoom = read(&mut bad_peer).unwrap();
        let _ = bad_peer.write_all(&((LARGEST as u32 + 128).to_le_bytes()));

        // Healthy peers must remain connected and exchange packets cleanly.
        link_a.send(healthy_b.mac(), b"still-alive".to_vec());
        let mut received = false;
        for _ in 0..200 {
            if link_b.receive().iter().any(|(from, body)| *from == healthy_a.mac() && body == b"still-alive") {
                received = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(received);
        assert!(healthy_a.open());
        assert!(healthy_b.open());
    }

    /// BLOCKER-7: dropping a Server joins the accept thread and frees its port
    /// immediately so re-hosting on the exact same port never fails with EADDRINUSE.
    #[test]
    fn server_drop_releases_port_immediately() {
        let server = Server::start(0, "first", "", 4).unwrap();
        let port = server.port();
        drop(server);

        let rehosted = Server::start(port, "second", "", 4)
            .expect("re-hosting on the same port immediately after drop must succeed");
        assert_eq!(rehosted.port(), port);
    }

    /// BLOCKER #1: every client disconnect and `Server::drop` must immediately
    /// terminate `"room member write"` threads with zero thread/FD leaks.
    #[test]
    fn writer_threads_exit_cleanly_on_disconnect_and_server_drop() {
        let server = Server::start(0, "leak-test", "", 16).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let writers = server.active_writers_counter();

        // Repeated connect/disconnect cycles must return active_writers to 0.
        for i in 0..8 {
            let c1 = Connection::join(&address, &format!("u{i}a"), "").unwrap();
            let c2 = Connection::join(&address, &format!("u{i}b"), "").unwrap();
            for _ in 0..100 {
                if writers.load(Ordering::Acquire) == 2 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(writers.load(Ordering::Acquire), 2);
            drop(c1);
            drop(c2);
            for _ in 0..200 {
                if writers.load(Ordering::Acquire) == 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(writers.load(Ordering::Acquire), 0, "cycle {i} leaked writer thread(s)");
        }

        // Active connections when `Server::drop` runs must also exit writer threads cleanly.
        let active_a = Connection::join(&address, "stay_a", "").unwrap();
        let active_b = Connection::join(&address, "stay_b", "").unwrap();
        for _ in 0..100 {
            if writers.load(Ordering::Acquire) == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(writers.load(Ordering::Acquire), 2);
        drop(server);
        for _ in 0..200 {
            if writers.load(Ordering::Acquire) == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(writers.load(Ordering::Acquire), 0, "Server::drop leaked writer thread(s)");
        drop(active_a);
        drop(active_b);
    }

    /// HIGH #2 + MEDIUM #8: `FromRoom::Members` broadcasts are enqueued in strict
    /// FIFO order under `seats`, and `Connection::drop` flushes queued packets before
    /// closing the write half.
    #[test]
    fn members_broadcast_fifo_order_and_drop_flushes_leave_packet() {
        let server = Server::start(0, "fifo-test", "", 16).unwrap();
        let address = format!("127.0.0.1:{}", server.port());

        let observer = Connection::join(&address, "observer", "").unwrap();
        let observer_link = observer.link();

        // Spawn concurrent short-lived peers that join, announce a game, send a final
        // goodbye packet right before dropping their Connection, and disconnect.
        let mut handles = Vec::new();
        for i in 0..6 {
            let addr = address.clone();
            let obs_mac = observer.mac();
            handles.push(std::thread::spawn(move || {
                let conn = Connection::join(&addr, &format!("peer_{i}"), "").unwrap();
                conn.playing(&format!("Game {i}"));
                let link = conn.link();
                link.send(obs_mac, format!("bye_{i}").into_bytes());
                // Drop immediately after queueing; `Connection::drop` must flush `bye_{i}`.
                drop(conn);
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        // Collect all flushed goodbye packets.
        let mut seen_byes = std::collections::HashSet::new();
        for _ in 0..400 {
            for (_, body) in observer_link.receive() {
                if let Ok(text) = String::from_utf8(body) {
                    if text.starts_with("bye_") {
                        seen_byes.insert(text);
                    }
                }
            }
            if seen_byes.len() == 6 && observer.members().len() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(seen_byes.len(), 6, "Connection::drop must flush queued packets before closing");
        assert_eq!(observer.members(), server.members());
        assert_eq!(observer.members().len(), 1);
    }

    #[test]
    fn connection_ping_resolves_over_loopback() {
        let server = Server::start(0, "ping-test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let conn = Connection::join(&address, "pinger", "").unwrap();
        let link = conn.link();

        let mut measured = None;
        for _ in 0..200 {
            if let Some(ms) = conn.ping_ms() {
                measured = Some(ms);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(measured.is_some(), "ping_ms should populate shortly after connect");
        assert_eq!(link.ping_ms(), measured);
    }

    #[test]
    fn hub_core_routes_packets_members_and_pong() {
        struct CaptureSink(Mutex<Vec<FromRoom>>, AtomicBool);
        impl HubSink for CaptureSink {
            fn try_send(&self, message: FromRoom) -> bool {
                if self.1.load(Ordering::Acquire) {
                    return false;
                }
                self.0.lock().unwrap().push(message);
                true
            }
            fn shutdown(&self) {
                self.1.store(true, Ordering::Release);
            }
        }

        let mut hub = HubCore::new("hub", "", 4);
        let a = Arc::new(CaptureSink(Mutex::new(Vec::new()), AtomicBool::new(false)));
        let b = Arc::new(CaptureSink(Mutex::new(Vec::new()), AtomicBool::new(false)));
        let (mac_a, _) = hub.join(PROTOCOL_VERSION, "alice".into(), "".into(), a.clone()).unwrap();
        let (mac_b, _) = hub.join(PROTOCOL_VERSION, "bob".into(), "".into(), b.clone()).unwrap();
        assert_ne!(mac_a, mac_b);

        hub.handle_message(mac_a, ToRoom::Packet { to: mac_b, body: b"hi".to_vec() });
        hub.handle_message(mac_b, ToRoom::Ping(42));

        let b_msgs = b.0.lock().unwrap();
        assert!(b_msgs.iter().any(|m| matches!(m, FromRoom::Packet { from, body } if *from == mac_a && body == b"hi")));
        assert!(b_msgs.iter().any(|m| matches!(m, FromRoom::Pong(42))));
    }

    #[test]
    fn local_only_link_reports_open_and_drops_outgoing_packets() {
        let link = Link::local_only();
        assert!(link.open());
        link.send(BROADCAST, b"beacon".to_vec());
        assert!(link.receive().is_empty());
    }
}
