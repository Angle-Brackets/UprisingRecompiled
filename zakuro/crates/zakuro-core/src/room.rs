//! rooms, where consoles on different computers meet for local wireless
//! play. a room is a server each member keeps a TCP connection to. it gives
//! every member a MAC address and passes what one sends on to the member it
//! is for, or to all the others. what goes through is the members' own, the
//! room never looks inside.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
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
const VERSION: u32 = 1;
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
const PEER_OUTBOX_CAPACITY: usize = 256;
const CLIENT_OUTBOX_CAPACITY: usize = 512;
/// how long joining waits for the room to answer.
const PATIENCE: Duration = Duration::from_secs(5);

/// someone in a room, and the game they play.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub nickname: String,
    pub mac: Mac,
    pub game: String,
}

#[derive(Serialize, Deserialize)]
enum ToRoom {
    Hello { version: u32, nickname: String, password: String },
    /// the game the member plays now, none when it plays nothing.
    Playing(String),
    Packet { to: Mac, body: Vec<u8> },
}

#[derive(Clone, Serialize, Deserialize)]
enum FromRoom {
    Welcome { mac: Mac, name: String },
    Refused(String),
    Members(Vec<Member>),
    Packet { from: Mac, body: Vec<u8> },
}

enum PeerOut {
    Msg(FromRoom),
    Close,
}

enum Outgoing {
    Message(ToRoom),
    Close,
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn write<T: Serialize>(stream: &mut impl Write, message: &T) -> std::io::Result<()> {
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
    seats: Arc<Mutex<Seats>>,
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

impl Peer {
    /// Enqueues `message` without blocking. Returns `false` if this peer is
    /// already closed or its bounded outbox overflowed; callers must invoke
    /// `shutdown()` after releasing `seats`.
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

fn shutdown_all(peers: Vec<Arc<Peer>>) {
    for peer in peers {
        peer.shutdown();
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

struct Seats {
    name: String,
    password: String,
    most: usize,
    /// the members, and the peer socket each is written to through.
    taken: Vec<(Member, Arc<Peer>)>,
    /// the last part of the next MAC address handed out.
    next: u32,
}

impl Seats {
    fn members(&self) -> Vec<Member> {
        self.taken.iter().map(|(member, _)| member.clone()).collect()
    }

    /// Enqueues `message` into every matching peer's bounded outbox while `seats`
    /// is held, preserving strict global FIFO ordering with zero socket I/O under
    /// the lock. Returns any failed/overflowed peers to shut down after unlocking.
    fn broadcast(&self, exclude: Option<Mac>, to: Option<Mac>, message: &FromRoom) -> Vec<Arc<Peer>> {
        let mut failed = Vec::new();
        for (member, peer) in &self.taken {
            if exclude.is_some_and(|mac| member.mac == mac) {
                continue;
            }
            if to.is_some_and(|target| target != BROADCAST && member.mac != target) {
                continue;
            }
            if !peer.try_send(message.clone()) {
                failed.push(peer.clone());
            }
        }
        failed
    }

    /// Enqueues a fresh `FromRoom::Members` snapshot while `seats` is held.
    fn announce(&self, exclude: Option<Mac>) -> Vec<Arc<Peer>> {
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
        let seats = Arc::new(Mutex::new(Seats {
            name: truncate_utf8(name, MAX_NICKNAME),
            password: truncate_utf8(password, MAX_PASSWORD),
            most: most.clamp(2, MAX_MEMBERS),
            taken: Vec::new(),
            next: 1,
        }));
        let handshakes = Arc::new(AtomicUsize::new(0));
        let handshaking: Arc<Mutex<Vec<(u64, TcpStream)>>> = Arc::new(Mutex::new(Vec::new()));
        let active_writers = Arc::new(AtomicUsize::new(0));
        let next_handshake_id = AtomicU64::new(1);
        let (stopping, room, hs_list, writers) = (
            stop.clone(),
            seats.clone(),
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
                        let (stopping, room, writers) = (stopping.clone(), room.clone(), writers.clone());
                        if std::thread::Builder::new()
                            .name("room member".into())
                            .spawn(move || seat(stream, address.to_string(), &room, &stopping, guard, writers))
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
        let peers: Vec<Arc<Peer>> = self
            .seats
            .lock()
            .map(|seats| seats.taken.iter().map(|(_, peer)| peer.clone()).collect())
            .unwrap_or_default();
        for peer in peers {
            peer.shutdown();
        }
    }
}

/// a member's time in the room, from its hello to its leaving.
fn seat(
    mut stream: TcpStream,
    address: String,
    seats: &Mutex<Seats>,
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
    let _ = stream.set_read_timeout(None);
    let Ok(mut writer_stream) = stream.try_clone() else { return };
    let Ok(shutdown_stream) = stream.try_clone() else { return };
    let _ = writer_stream.set_write_timeout(Some(PATIENCE));
    let (outbox, outgoing) = sync_channel::<PeerOut>(PEER_OUTBOX_CAPACITY);
    let closed = Arc::new(AtomicBool::new(false));
    let peer = Arc::new(Peer { stream: shutdown_stream, outbox, closed: closed.clone() });
    let (mac, failed_on_join) = {
        let joined = {
            let Ok(mut room) = seats.lock() else { return };
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let refusal = if version != VERSION {
                Some("the room is for another version of Zakuro".to_owned())
            } else if nickname.len() > MAX_NICKNAME {
                Some("nickname is too long".to_owned())
            } else if password.len() > MAX_PASSWORD {
                Some("password is too long".to_owned())
            } else if !room.password.is_empty() && password != room.password {
                Some("the password is wrong".to_owned())
            } else if room.taken.len() >= room.most {
                Some("the room is full".to_owned())
            } else if room.taken.iter().any(|(member, _)| member.nickname == nickname) {
                Some("someone in the room has that nickname".to_owned())
            } else {
                None
            };
            if let Some(reason) = refusal {
                Err(reason)
            } else {
                // locally administered addresses, Z and K, then the member's number
                let number = room.next;
                room.next += 1;
                let mac = [0x02, 0x5A, 0x4B, (number >> 16) as u8, (number >> 8) as u8, number as u8];
                let welcome = FromRoom::Welcome { mac, name: room.name.clone() };
                room.taken.push((Member { nickname: nickname.clone(), mac, game: String::new() }, peer.clone()));
                let initial_members = FromRoom::Members(room.members());
                // Enqueue Welcome and initial Members onto this brand-new peer's bounded channel
                // AND announce to existing peers while still holding `seats`, guaranteeing strict
                // global FIFO ordering of `FromRoom::Members` with zero socket I/O under `seats`.
                let _ = peer.outbox.try_send(PeerOut::Msg(welcome));
                let _ = peer.outbox.try_send(PeerOut::Msg(initial_members));
                let failed = room.announce(Some(mac));
                Ok((mac, failed))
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
                        if write(&mut writer_stream, &message).is_err() {
                            // Abort immediately on any write failure/timeout so partial frames
                            // can never corrupt the TCP stream.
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
        let failed = seats
            .lock()
            .ok()
            .map(|mut room| {
                room.taken.retain(|(member, _)| member.mac != mac);
                room.announce(None)
            })
            .unwrap_or_default();
        shutdown_all(failed);
        return;
    }
    log::info!("{nickname} joined the room from {address}");
    while !stop.load(Ordering::Relaxed) {
        let Ok(message) = read::<ToRoom>(&mut stream) else { break };
        let failed = {
            let Ok(mut room) = seats.lock() else { break };
            match message {
                ToRoom::Packet { to, body } => {
                    if body.len() > MAX_PACKET_BODY {
                        log::warn!("room: dropping oversized packet ({} bytes) from {nickname}", body.len());
                        Vec::new()
                    } else {
                        let packet = FromRoom::Packet { from: mac, body };
                        room.broadcast(Some(mac), Some(to), &packet)
                    }
                }
                ToRoom::Playing(game) => {
                    let game = truncate_utf8(&game, MAX_GAME);
                    if let Some((member, _)) = room.taken.iter_mut().find(|(member, _)| member.mac == mac) {
                        member.game = game;
                    }
                    room.announce(None)
                }
                ToRoom::Hello { .. } => Vec::new(),
            }
        };
        shutdown_all(failed);
    }
    peer.shutdown();
    let failed = seats
        .lock()
        .ok()
        .map(|mut room| {
            room.taken.retain(|(member, _)| member.mac != mac);
            room.announce(None)
        })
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
}

/// this program in a room.
pub struct Connection {
    stream: TcpStream,
    outbox: SyncSender<Outgoing>,
    shared: Arc<Shared>,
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
                for item in outgoing {
                    match item {
                        Outgoing::Close => break,
                        Outgoing::Message(message) => {
                            if write(&mut writer, &message).is_err() {
                                sending.open.store(false, Ordering::Relaxed);
                                break;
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
                            if let Ok(mut known) = receiving.members.lock() {
                                *known = Some(members);
                            }
                        }
                        FromRoom::Packet { from, body } => {
                            if let Ok(mut inbox) = receiving.inbox.lock() {
                                // a console that stopped taking them does not
                                // pile them up for good
                                if inbox.len() >= 4096 {
                                    inbox.pop_front();
                                }
                                inbox.push_back((from, body));
                            }
                        }
                        FromRoom::Welcome { .. } | FromRoom::Refused(_) => {}
                    }
                }
                receiving.open.store(false, Ordering::Relaxed);
                let _ = close_outbox.try_send(Outgoing::Close);
                log::info!("left the room");
            })
            .map_err(|error| error.to_string())?;
        log::info!("joined the room {} as {nickname}", shared.room);
        Ok(Connection { stream, outbox, shared })
    }

    /// the room's name.
    pub fn room(&self) -> &str {
        &self.shared.room
    }

    pub fn mac(&self) -> Mac {
        self.shared.mac
    }

    pub fn open(&self) -> bool {
        self.shared.open.load(Ordering::Relaxed)
    }

    pub fn members(&self) -> Vec<Member> {
        self.shared
            .members
            .lock()
            .ok()
            .and_then(|members| members.clone())
            .unwrap_or_default()
    }

    /// tells the room the game this member plays, none for none.
    pub fn playing(&self, game: &str) {
        let _ = self.outbox.try_send(Outgoing::Message(ToRoom::Playing(truncate_utf8(game, MAX_GAME))));
    }

    /// the console's way into the room, which leaves what came before it.
    pub fn link(&self) -> Link {
        if let Ok(mut inbox) = self.shared.inbox.lock() {
            inbox.clear();
        }
        Link { outbox: self.outbox.clone(), shared: self.shared.clone() }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shared.open.store(false, Ordering::Relaxed);
        let close_sent = self.outbox.try_send(Outgoing::Close).is_ok();
        // Shut down the read half immediately so `"room receiving"` exits without
        // blocking; keep the write half open when `Outgoing::Close` is queued so
        // `"room sending"` flushes any pending `Wireless::Leave` before closing.
        if close_sent {
            let _ = self.stream.shutdown(Shutdown::Read);
        } else {
            let _ = self.stream.shutdown(Shutdown::Both);
        }
    }
}

/// what the console sends into a room and takes out of it.
#[derive(Clone)]
pub struct Link {
    outbox: SyncSender<Outgoing>,
    shared: Arc<Shared>,
}

impl Link {
    pub fn mac(&self) -> Mac {
        self.shared.mac
    }

    /// whether the room is still there.
    pub fn open(&self) -> bool {
        self.shared.open.load(Ordering::Relaxed)
    }

    /// the MAC addresses currently present in the room, once the room has
    /// reported its member list.
    pub fn member_macs(&self) -> Option<Vec<Mac>> {
        self.shared
            .members
            .lock()
            .ok()
            .and_then(|members| members.as_ref().map(|list| list.iter().map(|m| m.mac).collect()))
    }

    /// sends body to the member with the address, or to everyone.
    pub fn send(&self, to: Mac, body: Vec<u8>) {
        if body.len() > MAX_PACKET_BODY {
            log::warn!("room: refusing to queue oversized packet ({} bytes)", body.len());
            return;
        }
        let _ = self.outbox.try_send(Outgoing::Message(ToRoom::Packet { to, body }));
    }

    /// what came since the last call, and from whom.
    pub fn receive(&self) -> Vec<(Mac, Vec<u8>)> {
        self.shared.inbox.lock().map(|mut inbox| inbox.drain(..).collect()).unwrap_or_default()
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
            Arc::new(Shared {
                mac,
                room: "pair".into(),
                open: AtomicBool::new(true),
                members: Mutex::new(Some(initial_members.clone())),
                inbox: Mutex::new(VecDeque::new()),
            })
        };
        let (first, second) = (make(first_mac), make(second_mac));
        let carry = |from: Arc<Shared>, to: Arc<Shared>| {
            let (outbox, outgoing) = sync_channel::<Outgoing>(CLIENT_OUTBOX_CAPACITY);
            std::thread::spawn(move || {
                for item in outgoing {
                    match item {
                        Outgoing::Close => break,
                        Outgoing::Message(ToRoom::Packet { to: address, body }) => {
                            if address == BROADCAST || address == to.mac {
                                if let Ok(mut inbox) = to.inbox.lock() {
                                    inbox.push_back((from.mac, body));
                                }
                            }
                        }
                        Outgoing::Message(_) => {}
                    }
                }
                if let Ok(mut members) = to.members.lock() {
                    if let Some(list) = members.as_mut() {
                        list.retain(|member| member.mac != from.mac);
                    }
                }
            });
            outbox
        };
        let first_link = Link { outbox: carry(first.clone(), second.clone()), shared: first.clone() };
        let second_link = Link { outbox: carry(second.clone(), first.clone()), shared: second };
        (first_link, second_link)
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
        assert_eq!(
            observer.members(),
            server.members(),
            "observer must end on the final authoritative Members snapshot in FIFO order"
        );
        assert_eq!(observer.members().len(), 1);
    }
}
