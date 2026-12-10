//! Citra / Azahar-compatible ENet UDP room client (`network_version = 4`,
//! `IdWifiPacket` 802.11 UDS relay, room member/game sync, and room chat).

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusty_enet as enet;
use sha2::{Digest, Sha256};
use zakuro_core::room::{truncate_utf8, Link, Mac, Member, RoomBackend};

pub const CITRA_NETWORK_VERSION: u32 = 4;
pub const CITRA_DEFAULT_PORT: u16 = 24872;
pub const NO_PREFERRED_MAC: Mac = [0xFF; 6];
pub const MAX_CITRA_CHAT_MESSAGE_BYTES: usize = 500;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
const DISCONNECT_TIMEOUT: Duration = Duration::from_millis(250);
const NO_PING: u32 = u32::MAX;
const OUTBOX_CAPACITY: usize = 512;
const INBOX_CAPACITY: usize = 2048;
const CHAT_HISTORY_LIMIT: usize = 50;
const MAX_PACKET_STRING_LEN: usize = 4096;
const MAX_PACKET_VECTOR_LEN: usize = 64 * 1024;
const MAX_ROOM_MEMBERS: usize = 256;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomMessageType {
    IdJoinRequest = 1,
    IdJoinSuccess = 2,
    IdRoomInformation = 3,
    IdSetGameInfo = 4,
    IdWifiPacket = 5,
    IdChatMessage = 6,
    IdNameCollision = 7,
    IdMacCollision = 8,
    IdVersionMismatch = 9,
    IdWrongPassword = 10,
    IdCloseRoom = 11,
    IdRoomIsFull = 12,
    IdConsoleIdCollision = 13,
    IdStatusMessage = 14,
    IdHostKicked = 15,
    IdHostBanned = 16,
    IdJoinSuccessAsMod = 24,
}

impl RoomMessageType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::IdJoinRequest),
            2 => Some(Self::IdJoinSuccess),
            3 => Some(Self::IdRoomInformation),
            4 => Some(Self::IdSetGameInfo),
            5 => Some(Self::IdWifiPacket),
            6 => Some(Self::IdChatMessage),
            7 => Some(Self::IdNameCollision),
            8 => Some(Self::IdMacCollision),
            9 => Some(Self::IdVersionMismatch),
            10 => Some(Self::IdWrongPassword),
            11 => Some(Self::IdCloseRoom),
            12 => Some(Self::IdRoomIsFull),
            13 => Some(Self::IdConsoleIdCollision),
            14 => Some(Self::IdStatusMessage),
            15 => Some(Self::IdHostKicked),
            16 => Some(Self::IdHostBanned),
            24 => Some(Self::IdJoinSuccessAsMod),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusMessageType {
    MemberJoin = 1,
    MemberLeave = 2,
    MemberKicked = 3,
    MemberBanned = 4,
    AddressUnbanned = 5,
}

impl StatusMessageType {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::MemberJoin),
            2 => Some(Self::MemberLeave),
            3 => Some(Self::MemberKicked),
            4 => Some(Self::MemberBanned),
            5 => Some(Self::AddressUnbanned),
            _ => None,
        }
    }
}

/// Binary packet serializer matching Azahar `Network::Packet` (network / big-endian integers).
#[derive(Default)]
pub struct CitraPacketWriter {
    buf: Vec<u8>,
}

impl CitraPacketWriter {
    pub fn new(msg_type: RoomMessageType) -> Self {
        Self { buf: vec![msg_type as u8] }
    }

    pub fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    pub fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    pub fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    pub fn write_mac(&mut self, mac: Mac) {
        self.buf.extend_from_slice(&mac);
    }

    pub fn write_string(&mut self, s: &str) {
        self.write_u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
    }

    pub fn write_bytes(&mut self, data: &[u8]) {
        self.write_u32(data.len() as u32);
        self.buf.extend_from_slice(data);
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}

/// Binary packet deserializer matching Azahar `Network::Packet` (big-endian integers).
pub struct CitraPacketReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> CitraPacketReader<'a> {
    pub fn new(data: &'a [u8]) -> Option<(u8, Self)> {
        let (&msg_type, rest) = data.split_first()?;
        let _ = rest;
        Some((msg_type, Self { data, pos: 1 }))
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    pub fn read_u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    pub fn read_u16(&mut self) -> Option<u16> {
        let bytes: [u8; 2] = self.take(2)?.try_into().ok()?;
        Some(u16::from_be_bytes(bytes))
    }

    pub fn read_u32(&mut self) -> Option<u32> {
        let bytes: [u8; 4] = self.take(4)?.try_into().ok()?;
        Some(u32::from_be_bytes(bytes))
    }

    pub fn read_u64(&mut self) -> Option<u64> {
        let bytes: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(u64::from_be_bytes(bytes))
    }

    pub fn read_mac(&mut self) -> Option<Mac> {
        self.take(6)?.try_into().ok()
    }

    pub fn read_string(&mut self) -> Option<String> {
        let len = self.read_u32()? as usize;
        if len > MAX_PACKET_STRING_LEN {
            return None;
        }
        let raw = self.take(len)?;
        Some(String::from_utf8_lossy(raw).into_owned())
    }

    pub fn read_bytes(&mut self) -> Option<Vec<u8>> {
        let len = self.read_u32()? as usize;
        if len > MAX_PACKET_VECTOR_LEN {
            return None;
        }
        Some(self.take(len)?.to_vec())
    }
}

/// Sanitizes a nickname to satisfy Citra/Azahar's `^[ a-zA-Z0-9._-]{4,20}$` check.
pub fn sanitize_citra_nickname(raw: &str) -> String {
    let mut filtered: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
        .collect();
    filtered = filtered.trim().to_owned();
    if filtered.is_empty() {
        return "Player".to_owned();
    }
    if filtered.len() > 20 {
        filtered.truncate(20);
        filtered = filtered.trim_end().to_owned();
    }
    while filtered.len() < 4 {
        filtered.push('_');
    }
    filtered
}

/// Computes a Citra-compatible console ID SHA-256 hex digest. When `console_id == 0`,
/// mixes in a monotonic/time salt so two uninitialized consoles do not collide.
pub fn console_id_hash(console_id: u64) -> String {
    static NEXT_NONCE: AtomicU64 = AtomicU64::new(1);
    let mut hasher = Sha256::new();
    hasher.update(console_id.to_le_bytes());
    if console_id == 0 {
        let seq = NEXT_NONCE.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        hasher.update(seq.to_le_bytes());
        hasher.update(nanos.to_le_bytes());
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Resolves `"host:port"`, `"[ipv6]:port"`, or bare `"host"` (defaulting to port `24872`).
pub fn resolve_citra_address(input: &str) -> Result<SocketAddr, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter a server address (for example 192.168.1.20:24872).".to_owned());
    }
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return Ok(addr);
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, CITRA_DEFAULT_PORT));
    }
    let host_port = if trimmed.starts_with('[') || trimmed.matches(':').count() == 1 {
        trimmed.to_owned()
    } else if !trimmed.contains(':') {
        format!("{trimmed}:{CITRA_DEFAULT_PORT}")
    } else {
        return Err(format!("Invalid room address '{trimmed}'"));
    };

    let mut addrs: Vec<SocketAddr> = host_port
        .to_socket_addrs()
        .map_err(|e| format!("Could not resolve '{host_port}': {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("No network address found for '{host_port}'"));
    }
    // Prefer IPv4 when DNS returns both, since many community Citra servers bind 0.0.0.0.
    addrs.sort_by_key(|a| if a.is_ipv4() { 0 } else { 1 });
    Ok(addrs[0])
}

#[derive(Debug)]
struct ParsedRoomInfo {
    name: String,
    description: String,
    members: Vec<Member>,
}

fn parse_room_information(reader: &mut CitraPacketReader<'_>) -> Option<ParsedRoomInfo> {
    let name = reader.read_string()?;
    let description = reader.read_string()?;
    let _member_slots = reader.read_u32()?;
    let _port = reader.read_u16()?;
    let _preferred_game = reader.read_string()?;
    let _host_username = reader.read_string()?;
    let num_members = reader.read_u32()? as usize;
    if num_members > MAX_ROOM_MEMBERS {
        return None;
    }
    let mut members = Vec::with_capacity(num_members);
    for _ in 0..num_members {
        let nickname = reader.read_string()?;
        let mac = reader.read_mac()?;
        let game_name = reader.read_string()?;
        let _game_id = reader.read_u64()?;
        let _username = reader.read_string()?;
        let _display_name = reader.read_string()?;
        let _avatar_url = reader.read_string()?;
        members.push(Member {
            nickname,
            mac,
            game: game_name,
        });
    }
    Some(ParsedRoomInfo {
        name,
        description,
        members,
    })
}

fn encode_join_request(nickname: &str, console_hash: &str, password: &str) -> Vec<u8> {
    let mut w = CitraPacketWriter::new(RoomMessageType::IdJoinRequest);
    w.write_string(nickname);
    w.write_string(console_hash);
    w.write_mac(NO_PREFERRED_MAC);
    w.write_u32(CITRA_NETWORK_VERSION);
    w.write_string(password);
    w.write_string("");
    w.finish()
}

fn encode_set_game_info(game_name: &str, title_id: u64) -> Vec<u8> {
    let mut w = CitraPacketWriter::new(RoomMessageType::IdSetGameInfo);
    w.write_string(game_name);
    w.write_u64(title_id);
    w.finish()
}

fn encode_wifi_packet(
    pkt_type: u8,
    channel: u8,
    transmitter: Mac,
    destination: Mac,
    data: &[u8],
) -> Vec<u8> {
    let mut w = CitraPacketWriter::new(RoomMessageType::IdWifiPacket);
    w.write_u8(pkt_type);
    w.write_u8(channel);
    w.write_mac(transmitter);
    w.write_mac(destination);
    w.write_bytes(data);
    w.finish()
}

fn encode_chat_message(message: &str) -> Vec<u8> {
    let clean = truncate_utf8(message.trim(), MAX_CITRA_CHAT_MESSAGE_BYTES);
    let mut w = CitraPacketWriter::new(RoomMessageType::IdChatMessage);
    w.write_string(&clean);
    w.finish()
}

enum CitraCmd {
    SendWifi {
        pkt_type: u8,
        channel: u8,
        destination: Mac,
        data: Vec<u8>,
    },
    SetGameInfo {
        name: String,
        title_id: u64,
    },
    SendChat(String),
    Close,
}

struct CitraShared {
    mac: Mac,
    nickname: String,
    room_name: Mutex<String>,
    room_description: Mutex<String>,
    open: AtomicBool,
    ping_ms: AtomicU32,
    members: Mutex<Vec<Member>>,
    inbox: Mutex<VecDeque<(Mac, Vec<u8>)>>,
    chat: Mutex<VecDeque<String>>,
}

impl CitraShared {
    fn push_chat(&self, line: String) {
        if let Ok(mut chat) = self.chat.lock() {
            while chat.len() >= CHAT_HISTORY_LIMIT {
                chat.pop_front();
            }
            chat.push_back(line);
        }
    }

    fn apply_room_info(&self, info: ParsedRoomInfo) {
        if let Ok(mut name) = self.room_name.lock() {
            *name = info.name;
        }
        if let Ok(mut desc) = self.room_description.lock() {
            *desc = info.description;
        }
        if let Ok(mut members) = self.members.lock() {
            *members = info.members;
        }
    }

    fn handle_packet(&self, data: &[u8]) {
        let Some((msg_raw, mut reader)) = CitraPacketReader::new(data) else {
            return;
        };
        let Some(msg_type) = RoomMessageType::from_u8(msg_raw) else {
            return;
        };
        match msg_type {
            RoomMessageType::IdWifiPacket => {
                let Some(pkt_type) = reader.read_u8() else { return };
                let Some(channel) = reader.read_u8() else { return };
                let Some(transmitter) = reader.read_mac() else { return };
                let Some(destination) = reader.read_mac() else { return };
                let Some(payload) = reader.read_bytes() else { return };
                // Only standard Citra/Azahar 802.11 frames (0..=5), never self-echoed
                // or addressed to another peer.
                if pkt_type > 5
                    || transmitter == self.mac
                    || (destination != [0xFF; 6] && destination != self.mac)
                {
                    return;
                }
                let mut envelope = Vec::with_capacity(2 + payload.len());
                envelope.push(pkt_type);
                envelope.push(channel);
                envelope.extend_from_slice(&payload);
                if let Ok(mut inbox) = self.inbox.lock() {
                    while inbox.len() >= INBOX_CAPACITY {
                        inbox.pop_front();
                    }
                    inbox.push_back((transmitter, envelope));
                }
            }
            RoomMessageType::IdRoomInformation => {
                if let Some(info) = parse_room_information(&mut reader) {
                    self.apply_room_info(info);
                }
            }
            RoomMessageType::IdChatMessage => {
                let Some(nick) = reader.read_string() else { return };
                let Some(_username) = reader.read_string() else { return };
                let Some(mut msg) = reader.read_string() else { return };
                if let Some(nul) = msg.find('\0') {
                    msg.truncate(nul);
                }
                let msg = sanitize_chat_text(&msg);
                if !msg.is_empty() {
                    self.push_chat(format!("{nick}: {msg}"));
                }
            }
            RoomMessageType::IdStatusMessage => {
                let Some(kind_raw) = reader.read_u8() else { return };
                let Some(nick) = reader.read_string() else { return };
                let _username = reader.read_string();
                let summary = match StatusMessageType::from_u8(kind_raw) {
                    Some(StatusMessageType::MemberJoin) => format!("* {nick} joined the room"),
                    Some(StatusMessageType::MemberLeave) => format!("* {nick} left the room"),
                    Some(StatusMessageType::MemberKicked) => format!("* {nick} was kicked"),
                    Some(StatusMessageType::MemberBanned) => format!("* {nick} was banned"),
                    Some(StatusMessageType::AddressUnbanned) => format!("* {nick} was unbanned"),
                    None => return,
                };
                self.push_chat(summary);
            }
            RoomMessageType::IdCloseRoom
            | RoomMessageType::IdHostKicked
            | RoomMessageType::IdHostBanned => {
                self.open.store(false, Ordering::Release);
            }
            _ => {}
        }
    }
}

fn sanitize_chat_text(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c == ' ' || !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

struct CitraBackend {
    shared: Arc<CitraShared>,
    outbox: SyncSender<CitraCmd>,
}

impl RoomBackend for CitraBackend {
    fn room_name(&self) -> String {
        self.shared
            .room_name
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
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
            .map(|m| m.clone())
            .unwrap_or_default()
    }

    fn member_macs(&self) -> Option<Vec<Mac>> {
        if !self.open() {
            return None;
        }
        let macs: Vec<Mac> = self
            .shared
            .members
            .lock()
            .ok()?
            .iter()
            .map(|m| m.mac)
            .collect();
        (!macs.is_empty()).then_some(macs)
    }

    fn playing(&self, game: &str) {
        if !self.open() {
            return;
        }
        let _ = self.outbox.try_send(CitraCmd::SetGameInfo {
            name: game.to_owned(),
            title_id: 0,
        });
    }

    fn send(&self, to: Mac, body: Vec<u8>) {
        if !self.open() || body.len() < 2 {
            return;
        }
        let pkt_type = body[0];
        let channel = body[1];
        // Ignore Zakuro-only subprotocols (e.g., Download Play 0x80).
        if pkt_type > 5 {
            return;
        }
        let _ = self.outbox.try_send(CitraCmd::SendWifi {
            pkt_type,
            channel,
            destination: to,
            data: body[2..].to_vec(),
        });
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
        let ping = self.shared.ping_ms.load(Ordering::Relaxed);
        (ping != NO_PING).then_some(ping)
    }
}

/// Connected Citra/Azahar ENet UDP room client.
pub struct CitraRoomConnection {
    backend: Arc<CitraBackend>,
    worker: Option<JoinHandle<()>>,
}

impl CitraRoomConnection {
    pub fn join(
        address: &str,
        nickname: &str,
        password: &str,
        console_id: u64,
        initial_game: (&str, u64),
    ) -> Result<Self, String> {
        let remote_addr = resolve_citra_address(address)?;
        let bind_addr: SocketAddr = match remote_addr {
            SocketAddr::V4(_) => SocketAddr::from(([0, 0, 0, 0], 0)),
            SocketAddr::V6(_) => SocketAddr::from(([0u16; 8], 0)),
        };
        let socket = UdpSocket::bind(bind_addr)
            .map_err(|e| format!("Failed to open UDP socket for {remote_addr}: {e}"))?;

        let mut host = enet::Host::new(
            socket,
            enet::HostSettings {
                peer_limit: 1,
                channel_limit: 1,
                compressor: None,
                checksum: None,
                ..Default::default()
            },
        )
        .map_err(|e| format!("Failed to initialize ENet client: {e:?}"))?;

        let peer_id = host
            .connect(remote_addr, 1, 0)
            .map_err(|e| format!("ENet connect failed: {e:?}"))?
            .id();

        let connect_deadline = Instant::now() + CONNECT_TIMEOUT;
        let mut connected = false;
        while Instant::now() < connect_deadline {
            let mut progressed = false;
            while let Some(event) = host
                .service()
                .map_err(|e| format!("ENet connection error: {e}"))?
            {
                progressed = true;
                match event {
                    enet::Event::Connect { .. } => {
                        connected = true;
                        break;
                    }
                    enet::Event::Disconnect { .. } => {
                        return Err(format!("Could not connect to room at {remote_addr}"));
                    }
                    enet::Event::Receive { .. } => {}
                }
            }
            if connected {
                break;
            }
            if !progressed {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        if !connected {
            return Err(format!("Timed out connecting to room at {remote_addr}"));
        }

        let clean_nick = sanitize_citra_nickname(nickname);
        let id_hash = console_id_hash(console_id);
        let join_pkt = enet::Packet::reliable(encode_join_request(&clean_nick, &id_hash, password));
        host.peer_mut(peer_id)
            .send(0, &join_pkt)
            .map_err(|e| format!("Failed to send join request: {e:?}"))?;
        host.flush();

        let shared = Arc::new(CitraShared {
            mac: NO_PREFERRED_MAC,
            nickname: clean_nick.clone(),
            room_name: Mutex::new(remote_addr.to_string()),
            room_description: Mutex::new(String::new()),
            open: AtomicBool::new(true),
            ping_ms: AtomicU32::new(NO_PING),
            members: Mutex::new(Vec::new()),
            inbox: Mutex::new(VecDeque::new()),
            chat: Mutex::new(VecDeque::new()),
        });

        let join_deadline = Instant::now() + JOIN_TIMEOUT;
        let mut assigned_mac: Option<Mac> = None;
        while Instant::now() < join_deadline {
            let mut progressed = false;
            while let Some(event) = host
                .service()
                .map_err(|e| format!("ENet error waiting for join reply: {e}"))?
            {
                progressed = true;
                match event {
                    enet::Event::Receive { packet, .. } => {
                        let data = packet.data();
                        let Some((msg_raw, mut reader)) = CitraPacketReader::new(data) else {
                            continue;
                        };
                        match RoomMessageType::from_u8(msg_raw) {
                            Some(RoomMessageType::IdRoomInformation) => {
                                if let Some(info) = parse_room_information(&mut reader) {
                                    shared.apply_room_info(info);
                                }
                            }
                            Some(RoomMessageType::IdJoinSuccess)
                            | Some(RoomMessageType::IdJoinSuccessAsMod) => {
                                let mac = reader.read_mac().ok_or_else(|| {
                                    "Server sent malformed JoinSuccess packet".to_owned()
                                })?;
                                assigned_mac = Some(mac);
                                break;
                            }
                            Some(RoomMessageType::IdWrongPassword) => {
                                disconnect_gracefully(&mut host, peer_id);
                                return Err("Incorrect room password.".to_owned());
                            }
                            Some(RoomMessageType::IdNameCollision) => {
                                disconnect_gracefully(&mut host, peer_id);
                                return Err(format!(
                                    "Nickname '{clean_nick}' is already taken in this room."
                                ));
                            }
                            Some(RoomMessageType::IdMacCollision) => {
                                disconnect_gracefully(&mut host, peer_id);
                                return Err("MAC address collision in room.".to_owned());
                            }
                            Some(RoomMessageType::IdConsoleIdCollision) => {
                                disconnect_gracefully(&mut host, peer_id);
                                return Err(
                                    "Someone in the room is using the same Console ID.".to_owned(),
                                );
                            }
                            Some(RoomMessageType::IdVersionMismatch) => {
                                disconnect_gracefully(&mut host, peer_id);
                                return Err(
                                    "Room protocol version mismatch (expected Citra/Azahar v4)."
                                        .to_owned(),
                                );
                            }
                            Some(RoomMessageType::IdRoomIsFull) => {
                                disconnect_gracefully(&mut host, peer_id);
                                return Err("The room is full.".to_owned());
                            }
                            Some(RoomMessageType::IdHostBanned) => {
                                disconnect_gracefully(&mut host, peer_id);
                                return Err("You are banned from this room.".to_owned());
                            }
                            Some(RoomMessageType::IdCloseRoom) => {
                                return Err("The room closed during join.".to_owned());
                            }
                            _ => {}
                        }
                    }
                    enet::Event::Disconnect { .. } => {
                        return Err("Disconnected by room before join completed.".to_owned());
                    }
                    enet::Event::Connect { .. } => {}
                }
            }
            if assigned_mac.is_some() {
                break;
            }
            if !progressed {
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        let Some(mac) = assigned_mac else {
            disconnect_gracefully(&mut host, peer_id);
            return Err("Timed out waiting for room join response.".to_owned());
        };

        let mut shared = match Arc::try_unwrap(shared) {
            Ok(inner) => inner,
            Err(_) => unreachable!("unique CitraShared before worker spawn"),
        };
        shared.mac = mac;
        let shared = Arc::new(shared);

        if !initial_game.0.is_empty() || initial_game.1 != 0 {
            let game_pkt =
                enet::Packet::reliable(encode_set_game_info(initial_game.0, initial_game.1));
            let _ = host.peer_mut(peer_id).send(0, &game_pkt);
            host.flush();
        }
        host.peer_mut(peer_id).set_ping_interval(1000);

        let (outbox, rx) = mpsc::sync_channel::<CitraCmd>(OUTBOX_CAPACITY);
        let shared_worker = shared.clone();
        let worker = std::thread::Builder::new()
            .name("citra-enet".into())
            .spawn(move || run_enet_loop(host, peer_id, mac, shared_worker, rx))
            .map_err(|e| format!("Failed to spawn ENet room thread: {e}"))?;

        Ok(Self {
            backend: Arc::new(CitraBackend { shared, outbox }),
            worker: Some(worker),
        })
    }

    pub fn link(&self) -> Link {
        self.backend.clear_inbox();
        Link::from_backend(self.backend.clone())
    }

    pub fn room_name(&self) -> String {
        self.backend.room_name()
    }

    pub fn room_description(&self) -> String {
        self.backend
            .shared
            .room_description
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    #[cfg_attr(not(test), allow(dead_code))]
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

    pub fn set_game_info(&self, game_name: &str, title_id: u64) {
        if !self.open() {
            return;
        }
        let _ = self.backend.outbox.try_send(CitraCmd::SetGameInfo {
            name: game_name.to_owned(),
            title_id,
        });
    }

    pub fn send_chat(&self, message: &str) {
        if !self.open() {
            return;
        }
        let clean = sanitize_chat_text(&truncate_utf8(
            message.trim(),
            MAX_CITRA_CHAT_MESSAGE_BYTES,
        ));
        if clean.is_empty() {
            return;
        }
        // Citra/Azahar servers broadcast chat only to other peers, so append a local copy.
        self.backend
            .shared
            .push_chat(format!("{}: {clean}", self.backend.shared.nickname));
        let _ = self
            .backend
            .outbox
            .try_send(CitraCmd::SendChat(clean));
    }

    pub fn chat_lines(&self) -> Vec<String> {
        self.backend
            .shared
            .chat
            .lock()
            .map(|c| c.iter().cloned().collect())
            .unwrap_or_default()
    }
}

impl Drop for CitraRoomConnection {
    fn drop(&mut self) {
        self.backend.shared.open.store(false, Ordering::Release);
        let _ = self.backend.outbox.try_send(CitraCmd::Close);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn run_enet_loop(
    mut host: enet::Host<UdpSocket>,
    peer_id: enet::PeerID,
    my_mac: Mac,
    shared: Arc<CitraShared>,
    rx: mpsc::Receiver<CitraCmd>,
) {
    let mut last_ping_update = Instant::now();
    'outer: while shared.open.load(Ordering::Acquire) {
        let mut did_work = false;
        for _ in 0..OUTBOX_CAPACITY {
            match rx.try_recv() {
                Ok(CitraCmd::SendWifi {
                    pkt_type,
                    channel,
                    destination,
                    data,
                }) => {
                    did_work = true;
                    let raw = encode_wifi_packet(pkt_type, channel, my_mac, destination, &data);
                    let pkt = enet::Packet::reliable(raw);
                    let _ = host.peer_mut(peer_id).send(0, &pkt);
                }
                Ok(CitraCmd::SetGameInfo { name, title_id }) => {
                    did_work = true;
                    let pkt = enet::Packet::reliable(encode_set_game_info(&name, title_id));
                    let _ = host.peer_mut(peer_id).send(0, &pkt);
                }
                Ok(CitraCmd::SendChat(msg)) => {
                    did_work = true;
                    let pkt = enet::Packet::reliable(encode_chat_message(&msg));
                    let _ = host.peer_mut(peer_id).send(0, &pkt);
                }
                Ok(CitraCmd::Close) => {
                    shared.open.store(false, Ordering::Release);
                    break 'outer;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    shared.open.store(false, Ordering::Release);
                    break 'outer;
                }
            }
        }

        loop {
            match host.service() {
                Ok(Some(enet::Event::Receive { packet, .. })) => {
                    did_work = true;
                    shared.handle_packet(packet.data());
                    if !shared.open.load(Ordering::Acquire) {
                        break 'outer;
                    }
                }
                Ok(Some(enet::Event::Disconnect { .. })) => {
                    shared.open.store(false, Ordering::Release);
                    break 'outer;
                }
                Ok(Some(enet::Event::Connect { .. })) => {}
                Ok(None) => break,
                Err(err) => {
                    log::warn!("citra-enet socket error: {err}");
                    shared.open.store(false, Ordering::Release);
                    break 'outer;
                }
            }
        }

        if did_work {
            host.flush();
        }
        if last_ping_update.elapsed() >= Duration::from_millis(250) {
            last_ping_update = Instant::now();
            let peer = host.peer(peer_id);
            if peer.connected() {
                let rtt = peer.round_trip_time().as_millis().min(u32::MAX as u128) as u32;
                shared.ping_ms.store(rtt, Ordering::Relaxed);
            }
        }
        std::thread::sleep(if did_work {
            Duration::from_millis(1)
        } else {
            Duration::from_millis(3)
        });
    }

    shared.open.store(false, Ordering::Release);
    disconnect_gracefully(&mut host, peer_id);
}

fn disconnect_gracefully(host: &mut enet::Host<UdpSocket>, peer_id: enet::PeerID) {
    let peer = host.peer_mut(peer_id);
    if !peer.connected() {
        return;
    }
    peer.disconnect(0);
    host.flush();
    let deadline = Instant::now() + DISCONNECT_TIMEOUT;
    while Instant::now() < deadline {
        match host.service() {
            Ok(Some(enet::Event::Disconnect { .. })) => return,
            Ok(Some(_)) => {}
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break,
        }
    }
    host.peer_mut(peer_id).reset();
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockMember {
        peer_id: enet::PeerID,
        nickname: String,
        mac: Mac,
        game_name: String,
        game_id: u64,
    }

    struct MockAzaharRoom {
        port: u16,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl MockAzaharRoom {
        fn start(room_name: &str, description: &str, password: &str) -> Self {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            let port = socket.local_addr().unwrap().port();
            let mut host = enet::Host::new(
                socket,
                enet::HostSettings {
                    peer_limit: 16,
                    channel_limit: 1,
                    compressor: None,
                    checksum: None,
                    ..Default::default()
                },
            )
            .unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_w = stop.clone();
            let room_name = room_name.to_owned();
            let description = description.to_owned();
            let password = password.to_owned();

            let thread = std::thread::spawn(move || {
                let mut members: Vec<MockMember> = Vec::new();
                let mut next_mac = 1u8;

                let broadcast_info = |host: &mut enet::Host<UdpSocket>, members: &[MockMember]| {
                    let mut w = CitraPacketWriter::new(RoomMessageType::IdRoomInformation);
                    w.write_string(&room_name);
                    w.write_string(&description);
                    w.write_u32(8);
                    w.write_u16(port);
                    w.write_string("Kid Icarus: Uprising");
                    w.write_string("");
                    w.write_u32(members.len() as u32);
                    for m in members {
                        w.write_string(&m.nickname);
                        w.write_mac(m.mac);
                        w.write_string(&m.game_name);
                        w.write_u64(m.game_id);
                        w.write_string("");
                        w.write_string("");
                        w.write_string("");
                    }
                    let pkt = enet::Packet::reliable(w.finish());
                    host.broadcast(0, &pkt);
                };

                while !stop_w.load(Ordering::Acquire) {
                    while let Ok(Some(event)) = host.service() {
                        match event {
                            enet::Event::Receive { peer, packet, .. } => {
                                let pid = peer.id();
                                let data = packet.data().to_vec();
                                let Some((msg_raw, mut reader)) = CitraPacketReader::new(&data) else {
                                    continue;
                                };
                                match RoomMessageType::from_u8(msg_raw) {
                                    Some(RoomMessageType::IdJoinRequest) => {
                                        let nick = reader.read_string().unwrap_or_default();
                                        let _cid = reader.read_string();
                                        let _pref_mac = reader.read_mac();
                                        let ver = reader.read_u32().unwrap_or(0);
                                        let pw = reader.read_string().unwrap_or_default();
                                        let _tok = reader.read_string();

                                        if ver != CITRA_NETWORK_VERSION {
                                            let mut w = CitraPacketWriter::new(RoomMessageType::IdVersionMismatch);
                                            w.write_u32(CITRA_NETWORK_VERSION);
                                            let _ = host.peer_mut(pid).send(0, &enet::Packet::reliable(w.finish()));
                                            continue;
                                        }
                                        if pw != password {
                                            let w = CitraPacketWriter::new(RoomMessageType::IdWrongPassword);
                                            let _ = host.peer_mut(pid).send(0, &enet::Packet::reliable(w.finish()));
                                            continue;
                                        }
                                        if members.iter().any(|m| m.nickname == nick) {
                                            let w = CitraPacketWriter::new(RoomMessageType::IdNameCollision);
                                            let _ = host.peer_mut(pid).send(0, &enet::Packet::reliable(w.finish()));
                                            continue;
                                        }
                                        let mac = [0x00, 0x1F, 0x32, 0xAA, 0xBB, next_mac];
                                        next_mac = next_mac.wrapping_add(1);
                                        members.push(MockMember {
                                            peer_id: pid,
                                            nickname: nick.clone(),
                                            mac,
                                            game_name: String::new(),
                                            game_id: 0,
                                        });
                                        // Azahar broadcasts IdRoomInformation before sending IdJoinSuccess.
                                        broadcast_info(&mut host, &members);
                                        let mut sw = CitraPacketWriter::new(RoomMessageType::IdStatusMessage);
                                        sw.write_u8(StatusMessageType::MemberJoin as u8);
                                        sw.write_string(&nick);
                                        sw.write_string("");
                                        host.broadcast(0, &enet::Packet::reliable(sw.finish()));

                                        let mut jw = CitraPacketWriter::new(RoomMessageType::IdJoinSuccess);
                                        jw.write_mac(mac);
                                        let _ = host.peer_mut(pid).send(0, &enet::Packet::reliable(jw.finish()));
                                    }
                                    Some(RoomMessageType::IdSetGameInfo) => {
                                        let game_name = reader.read_string().unwrap_or_default();
                                        let game_id = reader.read_u64().unwrap_or(0);
                                        if let Some(m) = members.iter_mut().find(|m| m.peer_id == pid) {
                                            m.game_name = game_name;
                                            m.game_id = game_id;
                                        }
                                        broadcast_info(&mut host, &members);
                                    }
                                    Some(RoomMessageType::IdChatMessage) => {
                                        let msg = reader.read_string().unwrap_or_default();
                                        let nick = members
                                            .iter()
                                            .find(|m| m.peer_id == pid)
                                            .map(|m| m.nickname.clone())
                                            .unwrap_or_default();
                                        let mut cw = CitraPacketWriter::new(RoomMessageType::IdChatMessage);
                                        cw.write_string(&nick);
                                        cw.write_string("");
                                        cw.write_string(&msg);
                                        let pkt = enet::Packet::reliable(cw.finish());
                                        for m in &members {
                                            if m.peer_id != pid {
                                                let _ = host.peer_mut(m.peer_id).send(0, &pkt);
                                            }
                                        }
                                    }
                                    Some(RoomMessageType::IdWifiPacket) => {
                                        let _ptype = reader.read_u8();
                                        let _ch = reader.read_u8();
                                        let _tx = reader.read_mac();
                                        let Some(dst) = reader.read_mac() else { continue };
                                        let pkt = enet::Packet::reliable(data);
                                        if dst == [0xFF; 6] {
                                            for m in &members {
                                                if m.peer_id != pid {
                                                    let _ = host.peer_mut(m.peer_id).send(0, &pkt);
                                                }
                                            }
                                        } else if let Some(target) = members.iter().find(|m| m.mac == dst) {
                                            let _ = host.peer_mut(target.peer_id).send(0, &pkt);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            enet::Event::Disconnect { peer, .. } => {
                                let pid = peer.id();
                                members.retain(|m| m.peer_id != pid);
                                broadcast_info(&mut host, &members);
                            }
                            enet::Event::Connect { .. } => {}
                        }
                    }
                    host.flush();
                    std::thread::sleep(Duration::from_millis(2));
                }
            });

            Self {
                port,
                stop,
                thread: Some(thread),
            }
        }

        fn address(&self) -> String {
            format!("127.0.0.1:{}", self.port)
        }
    }

    impl Drop for MockAzaharRoom {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    #[test]
    fn citra_packet_round_trip_big_endian_layout() {
        let raw_join = encode_join_request("DarkPit", "deadbeef", "skyworld");
        let (msg, mut r) = CitraPacketReader::new(&raw_join).unwrap();
        assert_eq!(msg, RoomMessageType::IdJoinRequest as u8);
        assert_eq!(r.read_string().as_deref(), Some("DarkPit"));
        assert_eq!(r.read_string().as_deref(), Some("deadbeef"));
        assert_eq!(r.read_mac(), Some(NO_PREFERRED_MAC));
        assert_eq!(r.read_u32(), Some(4));
        assert_eq!(r.read_string().as_deref(), Some("skyworld"));
        assert_eq!(r.read_string().as_deref(), Some(""));

        let wifi = encode_wifi_packet(
            1,
            11,
            [0x00, 0x1F, 0x32, 1, 2, 3],
            [0xFF; 6],
            b"payload",
        );
        let (msg2, mut r2) = CitraPacketReader::new(&wifi).unwrap();
        assert_eq!(msg2, RoomMessageType::IdWifiPacket as u8);
        assert_eq!(r2.read_u8(), Some(1));
        assert_eq!(r2.read_u8(), Some(11));
        assert_eq!(r2.read_mac(), Some([0x00, 0x1F, 0x32, 1, 2, 3]));
        assert_eq!(r2.read_mac(), Some([0xFF; 6]));
        assert_eq!(r2.read_bytes().as_deref(), Some(b"payload".as_slice()));

        let game = encode_set_game_info("Kid Icarus: Uprising", 0x0004_0000_0003_0100);
        let (msg3, mut r3) = CitraPacketReader::new(&game).unwrap();
        assert_eq!(msg3, RoomMessageType::IdSetGameInfo as u8);
        assert_eq!(r3.read_string().as_deref(), Some("Kid Icarus: Uprising"));
        assert_eq!(r3.read_u64(), Some(0x0004_0000_0003_0100));
    }

    #[test]
    fn nickname_sanitization_and_address_parsing() {
        assert_eq!(sanitize_citra_nickname("Pit"), "Pit_");
        assert_eq!(sanitize_citra_nickname("!!!"), "Player");
        assert_eq!(
            sanitize_citra_nickname("Lady_Palutena_Of_Skyworld_123"),
            "Lady_Palutena_Of_Sky"
        );
        assert_eq!(
            resolve_citra_address("127.0.0.1").unwrap(),
            SocketAddr::from(([127, 0, 0, 1], CITRA_DEFAULT_PORT))
        );
        assert_eq!(
            resolve_citra_address("127.0.0.1:24999").unwrap(),
            SocketAddr::from(([127, 0, 0, 1], 24999))
        );
        assert_eq!(
            resolve_citra_address("[::1]:24872").unwrap(),
            "[::1]:24872".parse::<SocketAddr>().unwrap()
        );
        assert!(resolve_citra_address("   ").is_err());
    }

    #[test]
    fn citra_room_join_refusals_members_game_info_and_chat() {
        let server = MockAzaharRoom::start("Azahar LVD Lobby", "Light vs Dark all welcome", "icarus");
        let err = CitraRoomConnection::join(
            &server.address(),
            "Pit",
            "wrongpw",
            0,
            ("Kid Icarus: Uprising", 0x0004_0000_0003_0100),
        )
        .err()
        .expect("wrong password must fail");
        assert!(err.contains("password"), "got: {err}");

        let c1 = CitraRoomConnection::join(
            &server.address(),
            "Pit",
            "icarus",
            0,
            ("Kid Icarus: Uprising", 0x0004_0000_0003_0100),
        )
        .expect("c1 join");
        assert_eq!(c1.room_name(), "Azahar LVD Lobby");
        assert_eq!(c1.room_description(), "Light vs Dark all welcome");

        // Nickname collision with "Pit" (sanitized "Pit_").
        let dup = CitraRoomConnection::join(&server.address(), "Pit", "icarus", 0, ("", 0))
            .err()
            .expect("duplicate nick must fail");
        assert!(dup.contains("already taken"), "got: {dup}");

        let c2 = CitraRoomConnection::join(&server.address(), "DarkPit", "icarus", 0, ("", 0))
            .expect("c2 join");
        c2.set_game_info("Kid Icarus: Uprising", 0x0004_0000_0003_0200);
        c1.send_chat("Ready for Light vs. Dark!");

        let mut synced = false;
        for _ in 0..200 {
            let m = c1.members();
            let c1_chat = c1.chat_lines();
            let c2_chat = c2.chat_lines();
            if m.len() == 2
                && m.iter().all(|p| p.game == "Kid Icarus: Uprising")
                && c1_chat.iter().any(|l| l.contains("Ready for Light vs. Dark!"))
                && c2_chat.iter().any(|l| l.contains("Ready for Light vs. Dark!"))
            {
                synced = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(synced, "members and chat must sync across ENet room");
        assert_ne!(c1.mac(), c2.mac());
    }

    #[test]
    fn two_consoles_kiu_uds_handshake_and_data_over_citra_enet() {
        use zakuro_core::kernel::ipc::{CommandBuffer, Descriptor};
        use zakuro_core::kernel::thread::nanos_to_ticks;
        use zakuro_core::memory::{MemoryState, Permission};
        use zakuro_core::services::{handle_request, uds, Target};
        use zakuro_core::{Config, System};

        let server = MockAzaharRoom::start("KIU Public Server", "", "");
        let c1 = CitraRoomConnection::join(
            &server.address(),
            "Pit",
            "",
            0,
            ("Kid Icarus: Uprising", 0x0004_0000_0003_0100),
        )
        .expect("c1 join");
        let c2 = CitraRoomConnection::join(
            &server.address(),
            "DarkPit",
            "",
            0,
            ("Kid Icarus: Uprising", 0x0004_0000_0003_0200),
        )
        .expect("c2 join");

        for _ in 0..200 {
            if c1.members().len() == 2 && c2.members().len() == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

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
            node[0..8].copy_from_slice(&0xFACE_B00Cu64.to_le_bytes());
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

        let (mut host, host_buf) = make_console(c1.link(), 'H');
        let (mut client, client_buf) = make_console(c2.link(), 'C');

        let mut net = vec![0u8; 0x108];
        net[0x10..0x14].copy_from_slice(&0x0003_0110u32.to_be_bytes());
        net[0x14] = 1;
        net[0x18..0x1C].copy_from_slice(&0x2468_ACE0u32.to_be_bytes());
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
        let mut scan_reply = vec![0u8; 0x200];
        client.memory.read_bytes(0x0800_1000, &mut scan_reply);
        assert_eq!(
            u32::from_le_bytes(scan_reply[8..12].try_into().unwrap()),
            1,
            "KIU EUR client must discover KIU USA beacon over Citra ENet"
        );

        net[0..6].copy_from_slice(&c1.mac());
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
        assert!(connected, "client must finish 802.11 UDS handshake over Citra ENet");

        assert_eq!(ipc_req(&mut host, &host_buf, &[0x0012_0100, 1, 0x5F4, 1, 0xFFFF]), 0);
        assert_eq!(ipc_req(&mut client, &client_buf, &[0x0012_0100, 2, 0x5F4, 1, 0xFFFF]), 0);

        client.memory.write_bytes(0x0800_0800, b"azahar-enet-tx");
        assert_eq!(
            ipc_req(
                &mut client,
                &client_buf,
                &[0x0017_0182, 0, 1, 1, 4, 14, 0, Descriptor::static_buffer(14, 0), 0x0800_0800]
            ),
            0
        );
        for _ in 0..100 {
            uds::tick(&mut host);
            uds::tick(&mut client);
            let _ = ipc_req(&mut host, &host_buf, &[0x0014_00C0, 1, 0x172, 0x5C8]);
            if host_buf.get(&mut host.memory, 2) == 14 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(host_buf.get(&mut host.memory, 2), 14);
        let mut received = [0u8; 14];
        host.memory.read_bytes(0x0800_3000, &mut received);
        assert_eq!(&received, b"azahar-enet-tx");

        host.memory.write_bytes(0x0800_0800, b"palutena-rx");
        assert_eq!(
            ipc_req(
                &mut host,
                &host_buf,
                &[0x0017_0182, 0, 0xFFFF, 1, 5, 11, 0, Descriptor::static_buffer(11, 0), 0x0800_0800]
            ),
            0
        );
        for _ in 0..100 {
            uds::tick(&mut host);
            uds::tick(&mut client);
            let _ = ipc_req(&mut client, &client_buf, &[0x0014_00C0, 2, 0x172, 0x5C8]);
            if client_buf.get(&mut client.memory, 2) == 11 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(client_buf.get(&mut client.memory, 2), 11);
        let mut got_client = [0u8; 11];
        client.memory.read_bytes(0x0800_3000, &mut got_client);
        assert_eq!(&got_client, b"palutena-rx");
    }
}
