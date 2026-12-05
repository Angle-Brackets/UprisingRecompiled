//! IP-protected Public Rooms transport backed by Cloudflare Durable Object
//! WebSocket room hubs (`wss://<lobby-host>/v1/rooms/:id/ws`).
//!
//! Players connect solely via outbound TLS WebSockets to the public room server,
//! so neither hosts nor joining players ever expose or learn each other's IP
//! address. Control messages (handshake, member roster, chat, ping/pong) use
//! compact JSON text frames while hot `nwm::UDS` packets use batched binary
//! frames (`0x01` client->room, `0x02` room->client).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_websockets::{ClientBuilder, Connector, Limits, Message};
use zakuro_core::room::{
    truncate_utf8, Link, Mac, Member, RoomBackend, MAX_GAME_LEN, MAX_NICKNAME_LEN,
    MAX_PACKET_BODY_LEN, PROTOCOL_VERSION,
};

pub const DEFAULT_PUBLIC_ROOM_URL: &str = "https://uprising-lobby.soupa.workers.dev";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);
const PING_INTERVAL: Duration = Duration::from_secs(2);
const NO_PING: u32 = u32::MAX;
const OUTBOX_CAPACITY: usize = 512;
const MAX_CHAT_HISTORY: usize = 80;
const MAX_BATCH_PACKETS: usize = 64;
const MAX_BATCH_BYTES: usize = 60 * 1024;
const MAX_WS_PAYLOAD: usize = 65_000;

const OP_CLIENT_BATCH: u8 = 0x01;
const OP_SERVER_PACKET: u8 = 0x02;

/// Preferred Cloudflare Durable Object placement region for newly created public rooms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoomRegion {
    #[default]
    Auto,
    NaWest,
    NaEast,
    Eu,
    Apac,
}

impl RoomRegion {
    pub const ALL: [RoomRegion; 5] = [
        RoomRegion::Auto,
        RoomRegion::NaWest,
        RoomRegion::NaEast,
        RoomRegion::Eu,
        RoomRegion::Apac,
    ];

    pub fn code(self) -> &'static str {
        match self {
            RoomRegion::Auto => "auto",
            RoomRegion::NaWest => "wnam",
            RoomRegion::NaEast => "enam",
            RoomRegion::Eu => "weur",
            RoomRegion::Apac => "apac",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RoomRegion::Auto => "Auto (Nearest)",
            RoomRegion::NaWest => "NA-West",
            RoomRegion::NaEast => "NA-East",
            RoomRegion::Eu => "EU",
            RoomRegion::Apac => "APAC",
        }
    }
}

/// Summary of an active IP-protected public room returned by `GET /v1/rooms`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct WsPublicRoom {
    pub id: String,
    pub name: String,
    pub description: String,
    pub region: String,
    pub region_label: String,
    pub host_nickname: String,
    pub has_password: bool,
    pub player_count: usize,
    pub max_players: usize,
    pub protocol_version: u32,
    pub created_at: u64,
}

impl Default for WsPublicRoom {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            region: String::new(),
            region_label: String::new(),
            host_nickname: String::new(),
            has_password: false,
            player_count: 0,
            max_players: 6,
            protocol_version: PROTOCOL_VERSION,
            created_at: 0,
        }
    }
}

impl WsPublicRoom {
    pub fn is_full(&self) -> bool {
        self.max_players > 0 && self.player_count >= self.max_players
    }

    pub fn display_region(&self) -> &str {
        if !self.region_label.is_empty() {
            &self.region_label
        } else if !self.region.is_empty() {
            &self.region
        } else {
            "Global"
        }
    }
}

/// Request payload for creating a new public room on the lobby worker.
#[derive(Debug, Clone, Serialize)]
pub struct CreateWsRoomRequest {
    pub name: String,
    pub description: String,
    pub region: String,
    pub max_players: usize,
    pub password: String,
    pub host_nickname: String,
}

#[derive(Deserialize)]
struct RoomsListResponse {
    #[serde(default)]
    rooms: Vec<WsPublicRoom>,
}

#[derive(Deserialize)]
struct CreateRoomResponse {
    id: String,
    #[serde(default)]
    ws_path: String,
}

#[derive(Deserialize)]
struct ErrorResponse {
    #[serde(default)]
    error: String,
}

#[derive(Serialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum ClientControl<'a> {
    Hello {
        v: u32,
        nick: &'a str,
        pw: &'a str,
    },
    Playing {
        game: &'a str,
    },
    Chat {
        text: &'a str,
    },
    Ping {
        n: u64,
    },
}

#[derive(Deserialize)]
struct WireMember {
    nick: String,
    mac: Mac,
    #[serde(default)]
    game: String,
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum ServerControl {
    Welcome {
        mac: Mac,
        room: String,
        #[serde(default)]
        desc: String,
        #[serde(default)]
        region: String,
        #[serde(default)]
        region_label: String,
    },
    Refused {
        reason: String,
    },
    Members {
        list: Vec<WireMember>,
    },
    Chat {
        from: String,
        text: String,
    },
    Pong {
        n: u64,
    },
}

/// Validates and normalizes the public lobby base URL (`http://` or `https://`, no trailing slash).
pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Public room server URL is empty.".to_owned());
    }
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err("Public room server URL must start with https:// or http://.".to_owned());
    }
    let without_suffix = trimmed
        .strip_suffix("/v1/rooms")
        .or_else(|| trimmed.strip_suffix("/v1"))
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    Ok(without_suffix.to_owned())
}

/// Converts an HTTP(S) base URL + room WebSocket path into a `ws://` or `wss://` URI.
pub fn build_ws_uri(base_url: &str, ws_path: &str) -> Result<http::Uri, String> {
    let base = normalize_base_url(base_url)?;
    let ws_base = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        return Err("Unsupported public room URL scheme.".to_owned());
    };
    let path = if ws_path.starts_with('/') {
        ws_path.to_owned()
    } else {
        format!("/{ws_path}")
    };
    format!("{ws_base}{path}")
        .parse::<http::Uri>()
        .map_err(|e| format!("Invalid WebSocket room URI: {e}"))
}

/// Encodes `1..=64` outbound UDS packets into a single `0x01` client->room binary WebSocket frame.
pub fn encode_client_batch(packets: &[(Mac, Vec<u8>)]) -> Result<Vec<u8>, String> {
    if packets.is_empty() || packets.len() > MAX_BATCH_PACKETS {
        return Err(format!("invalid batch size: {}", packets.len()));
    }
    let total_len: usize = 2
        + packets
            .iter()
            .map(|(_, body)| 8usize.saturating_add(body.len()))
            .sum::<usize>();
    if total_len > u16::MAX as usize + 1 {
        return Err(format!("batched frame too large ({total_len} bytes)"));
    }
    let mut out = Vec::with_capacity(total_len);
    out.push(OP_CLIENT_BATCH);
    out.push(packets.len() as u8);
    for (dest_mac, body) in packets {
        if body.len() > MAX_WS_PAYLOAD {
            return Err(format!("packet payload too large ({} bytes)", body.len()));
        }
        out.extend_from_slice(dest_mac);
        out.extend_from_slice(&(body.len() as u16).to_le_bytes());
        out.extend_from_slice(body);
    }
    Ok(out)
}

/// Decodes a `0x02` room->client binary WebSocket frame into `(src_mac, payload)`.
pub fn decode_server_packet(frame: &[u8]) -> Option<(Mac, Vec<u8>)> {
    if frame.len() < 9 || frame[0] != OP_SERVER_PACKET {
        return None;
    }
    let src_mac: Mac = frame[1..7].try_into().ok()?;
    let payload_len = u16::from_le_bytes([frame[7], frame[8]]) as usize;
    if frame.len() != 9 + payload_len || payload_len > MAX_WS_PAYLOAD {
        return None;
    }
    Some((src_mac, frame[9..].to_vec()))
}

fn build_tls_client_config() -> Result<Arc<rustls::ClientConfig>, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let root_store =
        rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS protocol config error: {e}"))?
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn shared_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let tls_config = (*build_tls_client_config()?).clone();
            reqwest::Client::builder()
                .tls_backend_preconfigured(tls_config)
                .timeout(Duration::from_secs(10))
                .user_agent("UprisingRecompiled/2.0")
                .build()
                .map_err(|e| format!("Failed to build HTTP client: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn shared_ws_connector() -> Result<&'static Connector, String> {
    static CONNECTOR: OnceLock<Result<Connector, String>> = OnceLock::new();
    CONNECTOR
        .get_or_init(|| {
            let tls_config = build_tls_client_config()?;
            Ok(Connector::Rustls(tokio_rustls::TlsConnector::from(tls_config)))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Fetches active IP-protected public rooms from `GET <base_url>/v1/rooms`.
pub fn fetch_public_rooms(raw_base_url: &str) -> Result<Vec<WsPublicRoom>, String> {
    let base = normalize_base_url(raw_base_url)?;
    let url = format!("{base}/v1/rooms");
    let client = shared_http_client()?.clone();
    let body = crate::p2p::block_on_p2p(async move {
        let resp = client
            .get(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| format!("Could not reach public room server ({e})"))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("Failed to read public rooms response: {e}"))?;
        if !status.is_success() {
            let msg = serde_json::from_str::<ErrorResponse>(&text)
                .ok()
                .map(|e| e.error)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Server returned HTTP {status}"));
            return Err(msg);
        }
        Ok(text)
    })?;

    let parsed: RoomsListResponse =
        serde_json::from_str(&body).map_err(|e| format!("Invalid public rooms JSON: {e}"))?;
    let mut rooms: Vec<WsPublicRoom> = parsed
        .rooms
        .into_iter()
        .filter(|r| !r.id.is_empty() && r.protocol_version == PROTOCOL_VERSION)
        .collect();
    rooms.sort_by(|a, b| {
        b.player_count
            .cmp(&a.player_count)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
    Ok(rooms)
}

enum OutMsg {
    Packet(Mac, Vec<u8>),
    Playing(String),
    Chat(String),
    Close,
}

struct WsShared {
    room_id: String,
    room_name: String,
    description: String,
    region_label: String,
    mac: Mac,
    open: AtomicBool,
    close_notify: tokio::sync::Notify,
    members: Mutex<Option<Vec<Member>>>,
    inbox: Mutex<VecDeque<(Mac, Vec<u8>)>>,
    chat_lines: Mutex<VecDeque<String>>,
    ping_ms: AtomicU32,
    pending_ping: Mutex<Option<(u64, Instant)>>,
}

impl WsShared {
    fn push_chat(&self, line: String) {
        if let Ok(mut chat) = self.chat_lines.lock() {
            if chat.len() >= MAX_CHAT_HISTORY {
                chat.pop_front();
            }
            chat.push_back(line);
        }
    }
}

struct WsRoomBackend {
    outbox: mpsc::Sender<OutMsg>,
    shared: Arc<WsShared>,
}

impl RoomBackend for WsRoomBackend {
    fn room_name(&self) -> String {
        self.shared.room_name.clone()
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
        let _ = self
            .outbox
            .try_send(OutMsg::Playing(truncate_utf8(game, MAX_GAME_LEN)));
    }

    fn send(&self, to: Mac, body: Vec<u8>) {
        if body.len() > MAX_PACKET_BODY_LEN || body.len() > MAX_WS_PAYLOAD {
            log::warn!("ws_room: dropping oversized packet ({} bytes)", body.len());
            return;
        }
        let _ = self.outbox.try_send(OutMsg::Packet(to, body));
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

/// Active connection to an IP-protected Cloudflare Durable Object WebSocket room.
pub struct WsRoomConnection {
    backend: Arc<WsRoomBackend>,
}

impl WsRoomConnection {
    /// Creates a new public room on the worker and immediately connects as the first member.
    pub fn create_and_join(
        raw_base_url: &str,
        req: CreateWsRoomRequest,
        nickname: &str,
        password: &str,
    ) -> Result<Self, String> {
        let base = normalize_base_url(raw_base_url)?;
        let create_url = format!("{base}/v1/rooms");
        let client = shared_http_client()?.clone();
        let created = crate::p2p::block_on_p2p(async move {
            let resp = client
                .post(&create_url)
                .header(reqwest::header::ACCEPT, "application/json")
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(
                    serde_json::to_string(&req)
                        .map_err(|e| format!("Failed to serialize room request: {e}"))?,
                )
                .send()
                .await
                .map_err(|e| format!("Could not reach public room server ({e})"))?;
            let status = resp.status();
            let text = resp
                .text()
                .await
                .map_err(|e| format!("Failed to read create room response: {e}"))?;
            if !status.is_success() {
                let msg = serde_json::from_str::<ErrorResponse>(&text)
                    .ok()
                    .map(|e| e.error)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Could not create room (HTTP {status})"));
                return Err(msg);
            }
            serde_json::from_str::<CreateRoomResponse>(&text)
                .map_err(|e| format!("Invalid create room response: {e}"))
        })?;

        let ws_path = if created.ws_path.is_empty() {
            format!("/v1/rooms/{}/ws", created.id)
        } else {
            created.ws_path
        };
        Self::connect_ws(&base, &created.id, &ws_path, nickname, password)
    }

    /// Joins an existing public room on the worker by its room ID.
    pub fn join(
        raw_base_url: &str,
        room_id: &str,
        nickname: &str,
        password: &str,
    ) -> Result<Self, String> {
        let base = normalize_base_url(raw_base_url)?;
        let id = room_id.trim();
        if id.is_empty() {
            return Err("Missing public room ID.".to_owned());
        }
        let ws_path = format!("/v1/rooms/{id}/ws");
        Self::connect_ws(&base, id, &ws_path, nickname, password)
    }

    fn connect_ws(
        base_url: &str,
        room_id: &str,
        ws_path: &str,
        nickname: &str,
        password: &str,
    ) -> Result<Self, String> {
        let uri = build_ws_uri(base_url, ws_path)?;
        let use_tls = uri.scheme_str() == Some("wss");
        let host = uri
            .host()
            .ok_or_else(|| "Public room URL is missing a host.".to_owned())?
            .trim_matches(|c| c == '[' || c == ']')
            .to_owned();
        let port = uri.port_u16().unwrap_or(if use_tls { 443 } else { 80 });
        let nick = truncate_utf8(nickname.trim(), MAX_NICKNAME_LEN);
        let nick = if nick.is_empty() {
            "Player".to_owned()
        } else {
            nick
        };
        let pass = password.to_owned();
        let room_id_owned = room_id.to_owned();

        let (ws_stream, mac, room_name, description, region_label, initial_members, initial_chat) =
            crate::p2p::block_on_p2p(async move {
                let tcp = tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    tokio::net::TcpStream::connect((host.as_str(), port)),
                )
                .await
                .map_err(|_| "Timed out connecting to public room server.".to_owned())?
                .map_err(|e| format!("Could not connect to public room server: {e}"))?;
                let _ = tcp.set_nodelay(true);

                let stream = if use_tls {
                    let connector = shared_ws_connector()?;
                    tokio::time::timeout(CONNECT_TIMEOUT, connector.wrap(&host, tcp))
                        .await
                        .map_err(|_| "Timed out during TLS handshake with public room.".to_owned())?
                        .map_err(|e| format!("TLS handshake failed: {e}"))?
                } else {
                    Connector::Plain
                        .wrap(&host, tcp)
                        .await
                        .map_err(|e| format!("Could not wrap stream: {e}"))?
                };

                let builder = ClientBuilder::from_uri(uri)
                    .limits(Limits::default().max_payload_len(Some(128 * 1024)));
                let (mut ws, _) = tokio::time::timeout(CONNECT_TIMEOUT, builder.connect_on(stream))
                    .await
                    .map_err(|_| "Timed out upgrading public room WebSocket.".to_owned())?
                    .map_err(|e| {
                        let msg = e.to_string();
                        if msg.contains("404") {
                            "This public room is closed or no longer exists.".to_owned()
                        } else if msg.contains("429") {
                            "Too many pending connections to this room. Try again shortly."
                                .to_owned()
                        } else {
                            format!("Could not connect to public room: {msg}")
                        }
                    })?;

                let hello_json = serde_json::to_string(&ClientControl::Hello {
                    v: PROTOCOL_VERSION,
                    nick: &nick,
                    pw: &pass,
                })
                .map_err(|e| format!("Failed to encode hello: {e}"))?;
                tokio::time::timeout(HANDSHAKE_TIMEOUT, ws.send(Message::text(hello_json)))
                    .await
                    .map_err(|_| "Timed out sending room greeting.".to_owned())?
                    .map_err(|e| format!("Failed to greet public room: {e}"))?;

                let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
                let mut buffered_members: Option<Vec<Member>> = None;
                let mut buffered_chat: Vec<String> = Vec::new();
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err("Public room did not answer in time.".to_owned());
                    }
                    let next = tokio::time::timeout(remaining, ws.next())
                        .await
                        .map_err(|_| "Public room did not answer in time.".to_owned())?;
                    match next {
                        Some(Ok(msg)) if msg.is_text() => {
                            let Some(text) = msg.as_text() else { continue };
                            match serde_json::from_str::<ServerControl>(text) {
                                Ok(ServerControl::Welcome {
                                    mac,
                                    room,
                                    desc,
                                    region,
                                    region_label,
                                }) => {
                                    let label = if !region_label.is_empty() {
                                        region_label
                                    } else {
                                        region
                                    };
                                    return Ok((
                                        ws,
                                        mac,
                                        room,
                                        desc,
                                        label,
                                        buffered_members,
                                        buffered_chat,
                                    ));
                                }
                                Ok(ServerControl::Refused { reason }) => {
                                    let _ = tokio::time::timeout(
                                        Duration::from_millis(500),
                                        ws.close(),
                                    )
                                    .await;
                                    return Err(format!("The room turned you away: {reason}"));
                                }
                                Ok(ServerControl::Members { list }) => {
                                    buffered_members = Some(
                                        list.into_iter()
                                            .map(|m| Member {
                                                nickname: m.nick,
                                                mac: m.mac,
                                                game: m.game,
                                            })
                                            .collect(),
                                    );
                                }
                                Ok(ServerControl::Chat { from, text }) => {
                                    buffered_chat.push(format!("{from}: {text}"));
                                }
                                Ok(_) | Err(_) => continue,
                            }
                        }
                        Some(Ok(msg)) if msg.is_close() => {
                            return Err("Public room closed the connection.".to_owned());
                        }
                        Some(Ok(_)) => continue,
                        Some(Err(e)) => {
                            return Err(format!("Public room handshake failed: {e}"));
                        }
                        None => {
                            return Err("Public room closed before welcoming.".to_owned());
                        }
                    }
                }
            })?;

        let shared = Arc::new(WsShared {
            room_id: room_id_owned,
            room_name,
            description,
            region_label,
            mac,
            open: AtomicBool::new(true),
            close_notify: tokio::sync::Notify::new(),
            members: Mutex::new(initial_members),
            inbox: Mutex::new(VecDeque::new()),
            chat_lines: Mutex::new(VecDeque::new()),
            ping_ms: AtomicU32::new(NO_PING),
            pending_ping: Mutex::new(None),
        });
        shared.push_chat(format!(
            "* Connected to IP-protected room ({}).",
            if shared.region_label.is_empty() {
                "Global"
            } else {
                &shared.region_label
            }
        ));
        for line in initial_chat {
            shared.push_chat(line);
        }

        let (outbox, mut outgoing) = mpsc::channel::<OutMsg>(OUTBOX_CAPACITY);
        let (mut ws_sink, mut ws_reader) = ws_stream.split();

        let writer_shared = shared.clone();
        crate::p2p::spawn_p2p(async move {
            let mut ping_seq = 1u64;
            let mut ping_tick = tokio::time::interval(PING_INTERVAL);
            ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut last_ping = Instant::now() - PING_INTERVAL;
            let mut batch: Vec<(Mac, Vec<u8>)> = Vec::with_capacity(16);
            let mut deferred_control: Option<OutMsg> = None;

            loop {
                if !writer_shared.open.load(Ordering::Acquire) {
                    let _ = tokio::time::timeout(Duration::from_secs(2), ws_sink.close()).await;
                    break;
                }

                // Ensure RTT pings are never starved under sustained packet bursts.
                if last_ping.elapsed() >= PING_INTERVAL {
                    let seq = ping_seq;
                    ping_seq += 1;
                    last_ping = Instant::now();
                    if let Ok(mut pending) = writer_shared.pending_ping.lock() {
                        *pending = Some((seq, last_ping));
                    }
                    if let Ok(json) = serde_json::to_string(&ClientControl::Ping { n: seq }) {
                        if ws_sink.send(Message::text(json)).await.is_err() {
                            writer_shared.open.store(false, Ordering::Release);
                            break;
                        }
                    }
                }

                let first = if let Some(ctrl) = deferred_control.take() {
                    Some(ctrl)
                } else {
                    tokio::select! {
                        _ = writer_shared.close_notify.notified() => Some(OutMsg::Close),
                        msg = outgoing.recv() => msg,
                        _ = ping_tick.tick() => continue,
                    }
                };

                match first {
                    Some(OutMsg::Packet(dest, body)) => {
                        batch.clear();
                        let mut batch_bytes = 2 + 8 + body.len();
                        batch.push((dest, body));
                        // Drain any immediately available outbound packets into one binary WS frame.
                        while batch.len() < MAX_BATCH_PACKETS {
                            match outgoing.try_recv() {
                                Ok(OutMsg::Packet(d, b)) => {
                                    if batch_bytes + 8 + b.len() > MAX_BATCH_BYTES {
                                        deferred_control = Some(OutMsg::Packet(d, b));
                                        break;
                                    }
                                    batch_bytes += 8 + b.len();
                                    batch.push((d, b));
                                }
                                Ok(other) => {
                                    deferred_control = Some(other);
                                    break;
                                }
                                Err(_) => break,
                            }
                        }
                        if let Ok(frame) = encode_client_batch(&batch) {
                            if ws_sink.send(Message::binary(frame)).await.is_err() {
                                writer_shared.open.store(false, Ordering::Release);
                                break;
                            }
                        }
                    }
                    Some(OutMsg::Playing(game)) => {
                        if let Ok(json) = serde_json::to_string(&ClientControl::Playing { game: &game }) {
                            if ws_sink.send(Message::text(json)).await.is_err() {
                                writer_shared.open.store(false, Ordering::Release);
                                break;
                            }
                        }
                    }
                    Some(OutMsg::Chat(text)) => {
                        if let Ok(json) = serde_json::to_string(&ClientControl::Chat { text: &text }) {
                            if ws_sink.send(Message::text(json)).await.is_err() {
                                writer_shared.open.store(false, Ordering::Release);
                                break;
                            }
                        }
                    }
                    Some(OutMsg::Close) | None => {
                        let _ = tokio::time::timeout(Duration::from_secs(2), ws_sink.close()).await;
                        break;
                    }
                }
            }
            writer_shared.open.store(false, Ordering::Release);
            writer_shared.close_notify.notify_waiters();
        });

        let reader_shared = shared.clone();
        let reader_outbox = outbox.clone();
        crate::p2p::spawn_p2p(async move {
            loop {
                let item = tokio::select! {
                    _ = reader_shared.close_notify.notified() => break,
                    next = ws_reader.next() => match next {
                        Some(item) => item,
                        None => break,
                    },
                };
                match item {
                    Ok(msg) if msg.is_binary() => {
                        if let Some((from, body)) = decode_server_packet(msg.as_payload()) {
                            if let Ok(mut inbox) = reader_shared.inbox.lock() {
                                if inbox.len() >= 4096 {
                                    inbox.pop_front();
                                }
                                inbox.push_back((from, body));
                            }
                        }
                    }
                    Ok(msg) if msg.is_text() => {
                        let Some(text) = msg.as_text() else { continue };
                        match serde_json::from_str::<ServerControl>(text) {
                            Ok(ServerControl::Members { list }) => {
                                let members: Vec<Member> = list
                                    .into_iter()
                                    .map(|m| Member {
                                        nickname: m.nick,
                                        mac: m.mac,
                                        game: m.game,
                                    })
                                    .collect();
                                if let Ok(mut guard) = reader_shared.members.lock() {
                                    *guard = Some(members);
                                }
                            }
                            Ok(ServerControl::Chat { from, text }) => {
                                reader_shared.push_chat(format!("{from}: {text}"));
                            }
                            Ok(ServerControl::Pong { n }) => {
                                if let Ok(mut pending) = reader_shared.pending_ping.lock() {
                                    if let Some((seq, sent)) = *pending {
                                        if seq == n {
                                            let rtt = sent
                                                .elapsed()
                                                .as_millis()
                                                .min((NO_PING - 1) as u128)
                                                as u32;
                                            reader_shared.ping_ms.store(rtt, Ordering::Relaxed);
                                            *pending = None;
                                        }
                                    }
                                }
                            }
                            Ok(ServerControl::Refused { reason }) => {
                                reader_shared.push_chat(format!("* Disconnected: {reason}"));
                                break;
                            }
                            Ok(ServerControl::Welcome { .. }) | Err(_) => {}
                        }
                    }
                    Ok(msg) if msg.is_close() => break,
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            reader_shared.open.store(false, Ordering::Release);
            reader_shared.close_notify.notify_waiters();
            let _ = reader_outbox.try_send(OutMsg::Close);
        });

        log::info!(
            "ws_room: connected to '{}' ({}, mac={:02X?})",
            shared.room_name,
            shared.room_id,
            shared.mac
        );

        Ok(Self {
            backend: Arc::new(WsRoomBackend { outbox, shared }),
        })
    }

    #[cfg(test)]
    pub fn room_id(&self) -> &str {
        &self.backend.shared.room_id
    }

    pub fn room_name(&self) -> String {
        self.backend.shared.room_name.clone()
    }

    pub fn description(&self) -> Option<String> {
        let d = &self.backend.shared.description;
        (!d.is_empty()).then(|| d.clone())
    }

    pub fn region_label(&self) -> Option<String> {
        let r = &self.backend.shared.region_label;
        (!r.is_empty()).then(|| r.clone())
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

    pub fn playing(&self, game: &str) {
        self.backend.playing(game);
    }

    pub fn chat_lines(&self) -> Vec<String> {
        self.backend
            .shared
            .chat_lines
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn send_chat(&self, message: &str) {
        let trimmed = message.trim();
        if trimmed.is_empty() {
            return;
        }
        let clean = truncate_utf8(trimmed, 200);
        let _ = self.backend.outbox.try_send(OutMsg::Chat(clean));
    }

    pub fn link(&self) -> Link {
        self.backend.clear_inbox();
        Link::from_backend(self.backend.clone())
    }
}

impl Drop for WsRoomConnection {
    fn drop(&mut self) {
        self.backend.shared.open.store(false, Ordering::Release);
        self.backend.shared.close_notify.notify_waiters();
        let _ = self.backend.outbox.try_send(OutMsg::Close);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_websockets::ServerBuilder;

    #[test]
    fn normalize_url_and_ws_uri_conversion() {
        assert_eq!(
            normalize_base_url("https://uprising-lobby.soupa.workers.dev/").unwrap(),
            "https://uprising-lobby.soupa.workers.dev"
        );
        assert_eq!(
            normalize_base_url("http://127.0.0.1:8787/v1/rooms").unwrap(),
            "http://127.0.0.1:8787"
        );
        assert!(normalize_base_url("").is_err());
        assert!(normalize_base_url("ftp://example.com").is_err());

        assert_eq!(
            build_ws_uri("https://uprising-lobby.soupa.workers.dev", "/v1/rooms/rm_1/ws")
                .unwrap()
                .to_string(),
            "wss://uprising-lobby.soupa.workers.dev/v1/rooms/rm_1/ws"
        );
        assert_eq!(
            build_ws_uri("http://127.0.0.1:8787", "v1/rooms/rm_1/ws")
                .unwrap()
                .to_string(),
            "ws://127.0.0.1:8787/v1/rooms/rm_1/ws"
        );
    }

    #[test]
    fn binary_batch_and_server_packet_codec_roundtrip() {
        let mac_a: Mac = [0x02, 0x5A, 0x4B, 0x00, 0x00, 0x02];
        let mac_b: Mac = [0xFF; 6];
        let encoded = encode_client_batch(&[
            (mac_a, b"hello".to_vec()),
            (mac_b, b"world!".to_vec()),
        ])
        .unwrap();
        assert_eq!(encoded[0], OP_CLIENT_BATCH);
        assert_eq!(encoded[1], 2);
        assert_eq!(&encoded[2..8], &mac_a);
        assert_eq!(u16::from_le_bytes([encoded[8], encoded[9]]), 5);
        assert_eq!(&encoded[10..15], b"hello");
        assert_eq!(&encoded[15..21], &mac_b);
        assert_eq!(u16::from_le_bytes([encoded[21], encoded[22]]), 6);
        assert_eq!(&encoded[23..29], b"world!");

        assert!(encode_client_batch(&[]).is_err());

        let mut server_frame = vec![OP_SERVER_PACKET];
        server_frame.extend_from_slice(&mac_a);
        server_frame.extend_from_slice(&(4u16).to_le_bytes());
        server_frame.extend_from_slice(b"test");
        assert_eq!(decode_server_packet(&server_frame), Some((mac_a, b"test".to_vec())));
        // Truncated or extra trailing byte must be rejected.
        assert_eq!(decode_server_packet(&server_frame[..8]), None);
        server_frame.push(0);
        assert_eq!(decode_server_packet(&server_frame), None);
    }

    #[test]
    fn ws_room_client_handshake_binary_relay_chat_and_refusal() {
        let addr = crate::p2p::block_on_p2p(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                // Accept two sequential connections: first wrong password (refused), second valid.
                for _ in 0..2 {
                    let Ok((stream, _)) = listener.accept().await else { break };
                    let Ok((_, mut ws)) = ServerBuilder::new().accept(stream).await else { break };
                    let Some(Ok(msg)) = ws.next().await else { break };
                    let v: serde_json::Value =
                        serde_json::from_str(msg.as_text().unwrap()).unwrap();
                    if v["pw"].as_str().unwrap_or("") != "secret" {
                        let _ = ws
                            .send(Message::text(
                                r#"{"t":"refused","reason":"Wrong room password."}"#,
                            ))
                            .await;
                        let _ = ws.close().await;
                        continue;
                    }
                    let _ = ws
                        .send(Message::text(
                            r#"{"t":"welcome","mac":[2,90,75,0,0,1],"room":"Skyworld","desc":"Test","region":"enam","region_label":"NA-East"}"#,
                        ))
                        .await;
                    let _ = ws
                        .send(Message::text(
                            r#"{"t":"members","list":[{"nick":"Pit","mac":[2,90,75,0,0,1],"game":""}]}"#,
                        ))
                        .await;

                    while let Some(Ok(frame)) = ws.next().await {
                        if frame.is_binary() {
                            let b = frame.as_payload();
                            assert_eq!(b[0], OP_CLIENT_BATCH);
                            assert_eq!(b[1], 1);
                            let len = u16::from_le_bytes([b[8], b[9]]) as usize;
                            let payload = &b[10..10 + len];
                            let mut echo = vec![OP_SERVER_PACKET, 2, 90, 75, 0, 0, 2];
                            echo.extend_from_slice(&(payload.len() as u16).to_le_bytes());
                            echo.extend_from_slice(payload);
                            let _ = ws.send(Message::binary(echo)).await;
                        } else if frame.is_text() {
                            let val: serde_json::Value =
                                serde_json::from_str(frame.as_text().unwrap()).unwrap();
                            match val["t"].as_str() {
                                Some("chat") => {
                                    let reply = serde_json::json!({
                                        "t": "chat",
                                        "from": "Pit",
                                        "text": val["text"]
                                    });
                                    let _ = ws.send(Message::text(reply.to_string())).await;
                                }
                                Some("ping") => {
                                    let reply = serde_json::json!({
                                        "t": "pong",
                                        "n": val["n"]
                                    });
                                    let _ = ws.send(Message::text(reply.to_string())).await;
                                }
                                _ => {}
                            }
                        } else if frame.is_close() {
                            break;
                        }
                    }
                }
            });
            addr
        });

        let base = format!("http://{addr}");

        // Wrong password returns a clear refusal message.
        let err = match WsRoomConnection::join(&base, "rm_0000000000000001", "Pit", "wrong") {
            Ok(_) => panic!("wrong password should have been refused"),
            Err(err) => err,
        };
        assert!(err.contains("Wrong room password"), "unexpected error: {err}");

        // Correct password succeeds, relays binary UDS packets and chat.
        let conn = WsRoomConnection::join(&base, "rm_0000000000000001", "Pit", "secret")
            .expect("valid join should succeed");
        assert_eq!(conn.room_id(), "rm_0000000000000001");
        assert_eq!(conn.room_name(), "Skyworld");
        assert_eq!(conn.region_label().as_deref(), Some("NA-East"));

        let link = conn.link();
        link.send([0xFF; 6], b"uds-payload".to_vec());
        conn.send_chat("hello world");

        let mut received = Vec::new();
        for _ in 0..40 {
            received.extend(link.receive());
            if !received.is_empty() && conn.chat_lines().iter().any(|l| l.contains("Pit: hello world")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(received, vec![([2, 90, 75, 0, 0, 2], b"uds-payload".to_vec())]);
        assert!(conn.chat_lines().iter().any(|l| l.contains("Pit: hello world")));
    }

    #[test]
    #[ignore = "live E2E test against deployed Cloudflare Durable Object worker"]
    fn two_consoles_kiu_uds_handshake_and_data_over_live_cloudflare_ws() {
        use zakuro_core::kernel::ipc::{CommandBuffer, Descriptor};
        use zakuro_core::kernel::thread::nanos_to_ticks;
        use zakuro_core::memory::{MemoryState, Permission};
        use zakuro_core::services::{handle_request, uds, Target};
        use zakuro_core::{Config, System};

        let base = std::env::var("UPRISING_LOBBY_URL")
            .unwrap_or_else(|_| DEFAULT_PUBLIC_ROOM_URL.to_owned());

        let host_ws = WsRoomConnection::create_and_join(
            &base,
            CreateWsRoomRequest {
                name: "CI Live Smoke Test".into(),
                description: "Automated E2E verification".into(),
                region: RoomRegion::Auto.code().into(),
                max_players: 6,
                password: "e2e-password".into(),
                host_nickname: "Pit".into(),
            },
            "Pit",
            "e2e-password",
        )
        .expect("create_and_join on live Cloudflare worker");
        let room_id = host_ws.room_id().to_owned();

        // Confirm the room is visible in GET /v1/rooms and contains zero IP fields.
        let rooms = fetch_public_rooms(&base).expect("fetch_public_rooms");
        let found = rooms
            .iter()
            .find(|r| r.id == room_id)
            .expect("created room must appear in GET /v1/rooms once creator joins");
        assert_eq!(found.name, "CI Live Smoke Test");
        assert_eq!(found.player_count, 1);
        assert!(found.has_password);

        // Wrong password must be rejected cleanly by RoomDO.
        let bad_pw = WsRoomConnection::join(&base, &room_id, "DarkPit", "wrong-pw")
            .err()
            .expect("wrong password must be refused");
        assert!(bad_pw.contains("Wrong room password"), "got: {bad_pw}");

        // Second console joins over live TLS WebSocket.
        let client_ws = WsRoomConnection::join(&base, &room_id, "DarkPit", "e2e-password")
            .expect("second client join");

        // Verify live chat and ping RTT over Cloudflare Edge.
        host_ws.send_chat("ready for match");
        let mut got_chat = false;
        let mut got_ping = false;
        for _ in 0..80 {
            if client_ws.chat_lines().iter().any(|l| l.contains("Pit: ready for match")) {
                got_chat = true;
            }
            if host_ws.ping_ms().is_some() && client_ws.ping_ms().is_some() {
                got_ping = true;
            }
            if got_chat && got_ping {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(got_chat, "client must receive host chat over live Cloudflare DO");
        assert!(got_ping, "both consoles must measure live ping RTT");
        println!(
            "LIVE CLOUDFLARE RTT: host={}ms client={}ms region={:?}",
            host_ws.ping_ms().unwrap(),
            client_ws.ping_ms().unwrap(),
            host_ws.region_label()
        );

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

        let host_link = host_ws.link();
        let host_mac = host_link.mac();
        let (mut host, host_buf) = make_console(host_link, 'H');
        let (mut client, client_buf) = make_console(client_ws.link(), 'C');

        let mut net = vec![0u8; 0x108];
        net[0x10..0x14].copy_from_slice(&0x0003_0110u32.to_be_bytes());
        net[0x14] = 1;
        net[0x18..0x1C].copy_from_slice(&0x1122_3344u32.to_be_bytes());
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
            std::thread::sleep(Duration::from_millis(15));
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
            "KIU EUR client must discover KIU USA beacon over live Cloudflare WebSocket DO"
        );

        net[0..6].copy_from_slice(&host_mac);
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
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(connected, "client must complete 802.11 UDS handshake over live Cloudflare DO");

        assert_eq!(ipc_req(&mut host, &host_buf, &[0x0012_0100, 1, 0x5F4, 1, 0xFFFF]), 0);
        assert_eq!(ipc_req(&mut client, &client_buf, &[0x0012_0100, 2, 0x5F4, 1, 0xFFFF]), 0);

        client.memory.write_bytes(0x0800_0800, b"cf-edge-match");
        assert_eq!(
            ipc_req(
                &mut client,
                &client_buf,
                &[0x0017_0182, 0, 1, 1, 4, 13, 0, Descriptor::static_buffer(13, 0), 0x0800_0800]
            ),
            0
        );
        for _ in 0..120 {
            uds::tick(&mut host);
            uds::tick(&mut client);
            let _ = ipc_req(&mut host, &host_buf, &[0x0014_00C0, 1, 0x172, 0x5C8]);
            if host_buf.get(&mut host.memory, 2) == 13 {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(host_buf.get(&mut host.memory, 2), 13);
        let mut got = [0u8; 13];
        host.memory.read_bytes(0x0800_3000, &mut got);
        assert_eq!(&got, b"cf-edge-match");

        // Clean teardown of UDS + both WebSockets, then verify room auto-unlists from DirectoryDO.
        assert_eq!(ipc_req(&mut host, &host_buf, &[0x0008_0000]), 0);
        assert_eq!(ipc_req(&mut client, &client_buf, &[0x000A_0000]), 0);
        drop(host);
        drop(client);
        drop(host_ws);
        drop(client_ws);

        let mut unlisted = false;
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(150));
            let remaining = fetch_public_rooms(&base).expect("fetch_public_rooms after drop");
            if remaining.iter().all(|r| r.id != room_id) {
                unlisted = true;
                break;
            }
        }
        assert!(unlisted, "room {room_id} must auto-unlist immediately when last player leaves");

        // Re-joining the closed room must fail cleanly with closed-room error (HTTP 404).
        let closed_err = WsRoomConnection::join(&base, &room_id, "Pit", "e2e-password")
            .err()
            .expect("joining closed room must fail");
        assert!(
            closed_err.contains("closed") || closed_err.contains("no longer exists"),
            "unexpected closed-room error: {closed_err}"
        );
    }
}
