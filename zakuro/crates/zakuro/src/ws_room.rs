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
    MAX_PACKET_BODY_LEN, MAX_ROOM_MEMBERS, PROTOCOL_VERSION,
};

const MAX_HTTP_ROOMS_BODY: usize = 512 * 1024;
const MAX_HTTP_CREATE_BODY: usize = 16 * 1024;
const MAX_INBOX_PACKETS: usize = 1024;
const MAX_INBOX_BYTES: usize = 8 * 1024 * 1024;

pub const DEFAULT_PUBLIC_ROOM_URL: &str = "https://uprising-lobby.soupa.workers.dev";
pub const CF_INVITE_PREFIX: &str = "uprising-relay:";

/// Formats an unlisted Cloudflare room ID into a shareable invite code.
pub fn format_invite_code(room_id: &str) -> String {
    format!("{CF_INVITE_PREFIX}{}", room_id.trim())
}

/// Parses an unlisted Cloudflare invite code (`uprising-relay:<room_id>`) into its room ID.
pub fn parse_invite_code(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix(CF_INVITE_PREFIX)?.trim();
    if rest.len() < 4 || rest.len() > 64 {
        return None;
    }
    if !rest
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(rest.to_owned())
}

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
    SouthAmerica,
    EuWest,
    EuEast,
    MiddleEast,
    Africa,
    AsiaNe,
    AsiaSe,
    Oceania,
}

impl RoomRegion {
    pub const ALL: [RoomRegion; 11] = [
        RoomRegion::Auto,
        RoomRegion::NaWest,
        RoomRegion::NaEast,
        RoomRegion::SouthAmerica,
        RoomRegion::EuWest,
        RoomRegion::EuEast,
        RoomRegion::MiddleEast,
        RoomRegion::Africa,
        RoomRegion::AsiaNe,
        RoomRegion::AsiaSe,
        RoomRegion::Oceania,
    ];

    pub fn code(self) -> &'static str {
        match self {
            RoomRegion::Auto => "auto",
            RoomRegion::NaWest => "wnam",
            RoomRegion::NaEast => "enam",
            RoomRegion::SouthAmerica => "sam",
            RoomRegion::EuWest => "weur",
            RoomRegion::EuEast => "eeur",
            RoomRegion::MiddleEast => "me",
            RoomRegion::Africa => "afr",
            RoomRegion::AsiaNe => "apac-ne",
            RoomRegion::AsiaSe => "apac-se",
            RoomRegion::Oceania => "oc",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RoomRegion::Auto => "Auto (Nearest)",
            RoomRegion::NaWest => "NA-West",
            RoomRegion::NaEast => "NA-East",
            RoomRegion::SouthAmerica => "South America",
            RoomRegion::EuWest => "EU-West",
            RoomRegion::EuEast => "EU-East",
            RoomRegion::MiddleEast => "Middle East",
            RoomRegion::Africa => "Africa",
            RoomRegion::AsiaNe => "Asia-NE (JP/KR)",
            RoomRegion::AsiaSe => "Asia-SE",
            RoomRegion::Oceania => "Oceania",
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unlisted: bool,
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
    #[serde(default)]
    host_token: Option<String>,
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
        #[serde(skip_serializing_if = "Option::is_none")]
        host_token: Option<&'a str>,
    },
    Playing {
        game: &'a str,
    },
    Chat {
        text: &'a str,
    },
    Ping {
        n: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        rtt_ms: Option<u32>,
    },
    Kick {
        mac: Mac,
        ban: bool,
    },
    #[serde(rename = "streetpass_gem")]
    StreetPassGem {
        v: u8,
        gem_b64: &'a str,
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
        #[serde(default)]
        is_host: bool,
        #[serde(default)]
        host_mac: Option<Mac>,
    },
    Refused {
        reason: String,
    },
    Members {
        list: Vec<WireMember>,
        #[serde(default)]
        host_mac: Option<Mac>,
    },
    Chat {
        from: String,
        text: String,
    },
    System {
        text: String,
    },
    Pong {
        n: u64,
    },
    #[serde(rename = "streetpass_gem")]
    StreetPassGem {
        #[serde(default)]
        v: u8,
        #[allow(dead_code)]
        #[serde(default)]
        from_mac: Mac,
        #[serde(default)]
        from_nick: String,
        #[serde(default)]
        gem_b64: String,
    },
}

fn is_loopback_http_uri(uri: &http::Uri) -> bool {
    if uri.scheme_str() != Some("http") {
        return false;
    }
    let Some(host) = uri.host() else {
        return false;
    };
    host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "[::1]"
        || host == "::1"
}

fn sanitize_wire_text(raw: &str, max_bytes: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    truncate_utf8(cleaned.trim(), max_bytes)
}

pub(crate) async fn read_bounded_http_text(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, String> {
    if let Some(len) = resp.content_length() {
        if len as usize > max_bytes {
            return Err("Public room server response was too large.".to_owned());
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Failed to read public room server response: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err("Public room server response was too large.".to_owned());
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|_| "Public room server returned invalid UTF-8.".to_owned())
}

/// Validates and normalizes the public lobby base URL (`https://`, or `http://` on loopback only).
pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Public room server URL is empty.".to_owned());
    }
    if trimmed.contains('#') {
        return Err("Public room server URL must not contain a fragment.".to_owned());
    }
    let uri: http::Uri = trimmed
        .parse()
        .map_err(|_| "Public room server URL is invalid.".to_owned())?;
    let Some(authority) = uri.authority() else {
        return Err("Public room server URL must include a host.".to_owned());
    };
    if authority.as_str().contains('@') {
        return Err("Public room server URL must not contain userinfo.".to_owned());
    }
    if uri.query().is_some() {
        return Err("Public room server URL must not contain a query string.".to_owned());
    }
    if uri.scheme_str() != Some("https") && !is_loopback_http_uri(&uri) {
        return Err(
            "Public room server URL must use https:// (plain http:// is only allowed on localhost)."
                .to_owned(),
        );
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

pub(crate) fn shared_http_client() -> Result<&'static reqwest::Client, String> {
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
        let text = read_bounded_http_text(resp, MAX_HTTP_ROOMS_BODY).await?;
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
    Kick { mac: Mac, ban: bool },
    StreetPassGem(String),
    Close,
}

#[derive(Debug, Clone)]
pub struct ReceivedPeerGem {
    pub from_nick: String,
    pub gem_b64: String,
}

struct WsShared {
    room_id: String,
    room_name: String,
    description: String,
    region_label: String,
    mac: Mac,
    is_host: AtomicBool,
    open: AtomicBool,
    close_notify: tokio::sync::Notify,
    members: Mutex<Option<Vec<Member>>>,
    inbox: Mutex<VecDeque<(Mac, Vec<u8>)>>,
    chat_lines: Mutex<VecDeque<String>>,
    streetpass_inbox: Mutex<VecDeque<ReceivedPeerGem>>,
    ping_ms: AtomicU32,
    pending_ping: Mutex<Option<(u64, Instant)>>,
    disconnect_reason: Mutex<Option<String>>,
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
    unlisted: bool,
    invite_code: Option<String>,
}

impl WsRoomConnection {
    /// Creates a new public (or unlisted private) room on the worker and immediately connects.
    pub fn create_and_join(
        raw_base_url: &str,
        req: CreateWsRoomRequest,
        nickname: &str,
        password: &str,
    ) -> Result<Self, String> {
        let is_unlisted = req.unlisted;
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
            let text = read_bounded_http_text(resp, MAX_HTTP_CREATE_BODY).await?;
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
        let invite_code = is_unlisted.then(|| format_invite_code(&created.id));
        Self::connect_ws(
            &base,
            &created.id,
            &ws_path,
            nickname,
            password,
            is_unlisted,
            invite_code,
            created.host_token,
        )
    }

    /// Creates an unlisted IP-protected private room on the worker and connects as host.
    pub fn create_and_join_unlisted(
        raw_base_url: &str,
        name: &str,
        nickname: &str,
        password: &str,
        max_players: usize,
    ) -> Result<Self, String> {
        let req = CreateWsRoomRequest {
            name: name.to_owned(),
            description: String::new(),
            region: RoomRegion::Auto.code().to_owned(),
            max_players: max_players.clamp(2, 6),
            password: password.to_owned(),
            host_nickname: nickname.to_owned(),
            unlisted: true,
        };
        Self::create_and_join(raw_base_url, req, nickname, password)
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
        Self::connect_ws(&base, id, &ws_path, nickname, password, false, None, None)
    }

    /// Joins an unlisted IP-protected private room using its `uprising-relay:<room_id>` invite code.
    pub fn join_invite(
        raw_base_url: &str,
        invite_code: &str,
        nickname: &str,
        password: &str,
    ) -> Result<Self, String> {
        let room_id = parse_invite_code(invite_code)
            .ok_or_else(|| "Invalid private relay invite code.".to_owned())?;
        let base = normalize_base_url(raw_base_url)?;
        let ws_path = format!("/v1/rooms/{room_id}/ws");
        let canonical = format_invite_code(&room_id);
        Self::connect_ws(
            &base,
            &room_id,
            &ws_path,
            nickname,
            password,
            true,
            Some(canonical),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn connect_ws(
        base_url: &str,
        room_id: &str,
        ws_path: &str,
        nickname: &str,
        password: &str,
        unlisted: bool,
        invite_code: Option<String>,
        host_token: Option<String>,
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

        let (
            ws_stream,
            mac,
            room_name,
            description,
            region_label,
            initial_is_host,
            initial_members,
            initial_chat,
        ) = crate::p2p::block_on_p2p(async move {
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
                        if msg.contains("403") {
                            "You are banned from this room.".to_owned()
                        } else if msg.contains("404") {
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
                    host_token: host_token.as_deref(),
                })
                .map_err(|e| format!("Failed to encode hello: {e}"))?;
                tokio::time::timeout(HANDSHAKE_TIMEOUT, ws.send(Message::text(hello_json)))
                    .await
                    .map_err(|_| "Timed out sending room greeting.".to_owned())?
                    .map_err(|e| format!("Failed to greet public room: {e}"))?;

                let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
                let mut buffered_members: Option<Vec<Member>> = None;
                let mut buffered_chat: VecDeque<String> = VecDeque::new();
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
                                    is_host,
                                    host_mac,
                                }) => {
                                    let label = if !region_label.is_empty() {
                                        sanitize_wire_text(&region_label, 32)
                                    } else {
                                        sanitize_wire_text(&region, 32)
                                    };
                                    let effective_is_host =
                                        is_host || host_mac.is_some_and(|hm| hm == mac);
                                    return Ok((
                                        ws,
                                        mac,
                                        sanitize_wire_text(&room, 64),
                                        sanitize_wire_text(&desc, 160),
                                        label,
                                        effective_is_host,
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
                                    let clean = sanitize_wire_text(&reason, 256);
                                    return Err(format!("The room turned you away: {clean}"));
                                }
                                Ok(ServerControl::Members { list, .. }) => {
                                    buffered_members = Some(
                                        list.into_iter()
                                            .take(MAX_ROOM_MEMBERS)
                                            .map(|m| Member {
                                                nickname: sanitize_wire_text(
                                                    &m.nick,
                                                    MAX_NICKNAME_LEN,
                                                ),
                                                mac: m.mac,
                                                game: sanitize_wire_text(&m.game, MAX_GAME_LEN),
                                            })
                                            .collect(),
                                    );
                                }
                                Ok(ServerControl::Chat { from, text }) => {
                                    if buffered_chat.len() >= MAX_CHAT_HISTORY {
                                        buffered_chat.pop_front();
                                    }
                                    let from = sanitize_wire_text(&from, MAX_NICKNAME_LEN);
                                    let text = sanitize_wire_text(&text, 256);
                                    buffered_chat.push_back(format!("{from}: {text}"));
                                }
                                Ok(ServerControl::System { text }) => {
                                    if buffered_chat.len() >= MAX_CHAT_HISTORY {
                                        buffered_chat.pop_front();
                                    }
                                    let text = sanitize_wire_text(&text, 256);
                                    buffered_chat.push_back(format!("* {text}"));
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
            is_host: AtomicBool::new(initial_is_host),
            open: AtomicBool::new(true),
            close_notify: tokio::sync::Notify::new(),
            members: Mutex::new(initial_members),
            inbox: Mutex::new(VecDeque::new()),
            chat_lines: Mutex::new(VecDeque::new()),
            streetpass_inbox: Mutex::new(VecDeque::new()),
            ping_ms: AtomicU32::new(NO_PING),
            pending_ping: Mutex::new(None),
            disconnect_reason: Mutex::new(None),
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
                    let reported_rtt = match writer_shared.ping_ms.load(Ordering::Relaxed) {
                        NO_PING => None,
                        ms => Some(ms),
                    };
                    if let Ok(json) = serde_json::to_string(&ClientControl::Ping {
                        n: seq,
                        rtt_ms: reported_rtt,
                    }) {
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
                    Some(OutMsg::Kick { mac, ban }) => {
                        if let Ok(json) = serde_json::to_string(&ClientControl::Kick { mac, ban }) {
                            if ws_sink.send(Message::text(json)).await.is_err() {
                                writer_shared.open.store(false, Ordering::Release);
                                break;
                            }
                        }
                    }
                    Some(OutMsg::StreetPassGem(gem_b64)) => {
                        if let Ok(json) = serde_json::to_string(&ClientControl::StreetPassGem {
                            v: 1,
                            gem_b64: &gem_b64,
                        }) {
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
                    }
                    Ok(msg) if msg.is_text() => {
                        let Some(text) = msg.as_text() else { continue };
                        match serde_json::from_str::<ServerControl>(text) {
                            Ok(ServerControl::Members { list, host_mac }) => {
                                if let Some(hm) = host_mac {
                                    reader_shared
                                        .is_host
                                        .store(hm == reader_shared.mac, Ordering::Release);
                                }
                                let members: Vec<Member> = list
                                    .into_iter()
                                    .take(MAX_ROOM_MEMBERS)
                                    .map(|m| Member {
                                        nickname: sanitize_wire_text(&m.nick, MAX_NICKNAME_LEN),
                                        mac: m.mac,
                                        game: sanitize_wire_text(&m.game, MAX_GAME_LEN),
                                    })
                                    .collect();
                                if let Ok(mut guard) = reader_shared.members.lock() {
                                    *guard = Some(members);
                                }
                            }
                            Ok(ServerControl::Chat { from, text }) => {
                                let from = sanitize_wire_text(&from, MAX_NICKNAME_LEN);
                                let text = sanitize_wire_text(&text, 256);
                                reader_shared.push_chat(format!("{from}: {text}"));
                            }
                            Ok(ServerControl::System { text }) => {
                                let text = sanitize_wire_text(&text, 256);
                                reader_shared.push_chat(format!("* {text}"));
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
                                let clean = sanitize_wire_text(&reason, 256);
                                if let Ok(mut slot) = reader_shared.disconnect_reason.lock() {
                                    *slot = Some(clean.clone());
                                }
                                reader_shared.push_chat(format!("* Disconnected: {clean}"));
                                break;
                            }
                            Ok(ServerControl::StreetPassGem {
                                v,
                                from_nick,
                                gem_b64,
                                ..
                            }) => {
                                if v == 1 && !gem_b64.is_empty() && gem_b64.len() <= 6_000 {
                                    if let Ok(mut q) = reader_shared.streetpass_inbox.lock() {
                                        if q.len() < 16 {
                                            q.push_back(ReceivedPeerGem {
                                                from_nick: sanitize_wire_text(&from_nick, MAX_NICKNAME_LEN),
                                                gem_b64,
                                            });
                                        }
                                    }
                                }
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

        let logged_id = if unlisted { "<unlisted>" } else { &shared.room_id };
        log::info!(
            "ws_room: connected to '{}' ({}, mac={:02X?})",
            shared.room_name,
            logged_id,
            shared.mac
        );

        Ok(Self {
            backend: Arc::new(WsRoomBackend { outbox, shared }),
            unlisted,
            invite_code,
        })
    }

    pub fn is_unlisted(&self) -> bool {
        self.unlisted
    }

    pub fn invite_code(&self) -> Option<&str> {
        self.invite_code.as_deref()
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

    pub fn mac(&self) -> Mac {
        self.backend.mac()
    }

    pub fn is_host(&self) -> bool {
        self.backend.shared.is_host.load(Ordering::Acquire)
    }

    pub fn kick_member(&self, mac: Mac, ban: bool) -> bool {
        if !self.is_host() || mac == self.backend.shared.mac {
            return false;
        }
        self.backend.outbox.try_send(OutMsg::Kick { mac, ban }).is_ok()
    }

    pub fn disconnect_reason(&self) -> Option<String> {
        self.backend
            .shared
            .disconnect_reason
            .lock()
            .ok()
            .and_then(|r| r.clone())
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

    pub fn send_streetpass_gem(&self, gem_b64: String) {
        if !gem_b64.is_empty() && gem_b64.len() <= 6_000 {
            let _ = self.backend.outbox.try_send(OutMsg::StreetPassGem(gem_b64));
        }
    }

    pub fn take_streetpass_gems(&self) -> Vec<ReceivedPeerGem> {
        self.backend
            .shared
            .streetpass_inbox
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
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
    fn streetpass_gem_wire_tag_matches_worker() {
        let out = serde_json::to_value(ClientControl::StreetPassGem {
            v: 1,
            gem_b64: "AAAA",
        })
        .expect("serialize ClientControl::StreetPassGem");
        assert_eq!(out["t"], "streetpass_gem");
        assert_eq!(out["v"], 1);
        assert_eq!(out["gem_b64"], "AAAA");

        let parsed: ServerControl = serde_json::from_str(
            r#"{"t":"streetpass_gem","v":1,"from_mac":[2,90,75,0,0,1],"from_nick":"Alpha","gem_b64":"AAAA"}"#,
        )
        .expect("deserialize ServerControl::StreetPassGem");
        match parsed {
            ServerControl::StreetPassGem {
                v,
                from_nick,
                gem_b64,
                ..
            } => {
                assert_eq!(v, 1);
                assert_eq!(from_nick, "Alpha");
                assert_eq!(gem_b64, "AAAA");
            }
            _ => panic!("expected ServerControl::StreetPassGem"),
        }
    }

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
        assert!(
            normalize_base_url("http://example.com").is_err(),
            "remote plain http:// must be rejected"
        );
        assert_eq!(
            normalize_base_url("http://localhost:8787/").unwrap(),
            "http://localhost:8787"
        );
        assert_eq!(
            normalize_base_url("http://[::1]:8787/").unwrap(),
            "http://[::1]:8787"
        );
        assert!(normalize_base_url("http://localhost:80@evil.example").is_err());
        assert!(normalize_base_url("http://[::1]@evil.example").is_err());
        assert!(normalize_base_url("http://127.0.0.1?@evil.example").is_err());
        assert!(normalize_base_url("http://127.0.0.1#@evil.example").is_err());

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
    fn unlisted_invite_code_roundtrips_and_rejects_invalid() {
        let code = format_invite_code("rm_abc123def456");
        assert_eq!(code, "uprising-relay:rm_abc123def456");
        assert_eq!(parse_invite_code(&code).as_deref(), Some("rm_abc123def456"));
        assert_eq!(
            parse_invite_code("  uprising-relay:rm_abc123def456 \n").as_deref(),
            Some("rm_abc123def456")
        );
        assert!(parse_invite_code("endpointaaec123456").is_none());
        assert!(parse_invite_code("uprising-relay:rm_1/../../evil").is_none());
        assert!(parse_invite_code("uprising-relay:ab").is_none());
        assert!(parse_invite_code("").is_none());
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
    fn ws_room_kick_control_host_promotion_and_mid_session_refusal() {
        let target_mac: Mac = [0x02, 0x5A, 0x4B, 0x00, 0x00, 0x02];
        let self_mac: Mac = [0x02, 0x5A, 0x4B, 0x00, 0x00, 0x01];
        let (kick_tx, kick_rx) = std::sync::mpsc::channel::<serde_json::Value>();

        let addr = crate::p2p::block_on_p2p(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let Ok((stream, _)) = listener.accept().await else { return };
                let Ok((_, mut ws)) = ServerBuilder::new().accept(stream).await else { return };
                let Some(Ok(_hello)) = ws.next().await else { return };
                let welcome = serde_json::json!({
                    "t": "welcome",
                    "mac": self_mac,
                    "room": "Mod Test",
                    "desc": "",
                    "region": "enam",
                    "region_label": "NA-East",
                    "is_host": true,
                    "host_mac": self_mac,
                });
                let _ = ws.send(Message::text(welcome.to_string())).await;
                while let Some(Ok(msg)) = ws.next().await {
                    if !msg.is_text() {
                        continue;
                    }
                    let Ok(val) = serde_json::from_str::<serde_json::Value>(msg.as_text().unwrap()) else {
                        continue;
                    };
                    if val["t"] == "kick" {
                        let _ = kick_tx.send(val);
                        // Demote host via members host_mac update, then send mid-session refusal.
                        let members = serde_json::json!({
                            "t": "members",
                            "list": [{ "nick": "Pit", "mac": self_mac, "game": "" }],
                            "host_mac": target_mac,
                        });
                        let _ = ws.send(Message::text(members.to_string())).await;
                        let refused = serde_json::json!({
                            "t": "refused",
                            "reason": "You were kicked from this room.",
                        });
                        let _ = ws.send(Message::text(refused.to_string())).await;
                        let _ = ws.close().await;
                        break;
                    }
                }
            });
            addr
        });

        let base = format!("http://{addr}");
        let conn = WsRoomConnection::join(&base, "rm_modtest", "Pit", "").expect("join mock ws");
        assert!(conn.is_host());
        assert!(!conn.kick_member(self_mac, false), "host cannot kick self");
        assert!(conn.kick_member(target_mac, true));

        let received = kick_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("server must receive kick JSON frame");
        assert_eq!(received["t"], "kick");
        assert_eq!(received["ban"], true);
        assert_eq!(received["mac"], serde_json::json!(target_mac));

        for _ in 0..100 {
            if !conn.open() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!conn.open());
        assert!(!conn.is_host(), "members host_mac update must clear is_host");
        assert_eq!(
            conn.disconnect_reason().as_deref(),
            Some("You were kicked from this room.")
        );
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
                unlisted: false,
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

    #[test]
    #[ignore = "live network ping & multi-client perf benchmark across P2P Direct, P2P Relay-Only, and Cloudflare Dedicated Room"]
    fn mp_transport_ping_and_perf_benchmark() {
        use crate::p2p::{P2pConnection, P2pHost, P2pPrivacyMode};
        use zakuro_core::room::BROADCAST;

        const TAG_ECHO_REQ: u8 = 0xE1;
        const TAG_ECHO_RSP: u8 = 0xE2;
        const TAG_LOAD_BCAST: u8 = 0xB1;
        const LOAD_PAYLOAD_LEN: usize = 256;
        const LOAD_TICKS: usize = 90; // 3.0 s at KIU's 30 Hz UDS tick rate
        const TICK_INTERVAL: Duration = Duration::from_micros(33_333);

        struct RttStats {
            n: usize,
            p50: f64,
            p95: f64,
            p99: f64,
            max: f64,
            jitter: f64,
        }

        fn summarize_rtts(samples_ms: &[f64]) -> RttStats {
            if samples_ms.is_empty() {
                return RttStats { n: 0, p50: 0.0, p95: 0.0, p99: 0.0, max: 0.0, jitter: 0.0 };
            }
            let mut sorted = samples_ms.to_vec();
            sorted.sort_by(|a, b| a.total_cmp(b));
            let pct = |p: f64| -> f64 {
                let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
                sorted[idx.min(sorted.len() - 1)]
            };
            let jitter = if samples_ms.len() >= 2 {
                let sum: f64 = samples_ms.windows(2).map(|w| (w[1] - w[0]).abs()).sum();
                sum / (samples_ms.len() - 1) as f64
            } else {
                0.0
            };
            RttStats {
                n: samples_ms.len(),
                p50: pct(0.50),
                p95: pct(0.95),
                p99: pct(0.99),
                max: *sorted.last().unwrap(),
                jitter,
            }
        }

        fn measure_echo_series(
            sender: &Link,
            responder: &Link,
            probes: usize,
            spacing: Duration,
        ) -> RttStats {
            let dst = responder.mac();
            let src = sender.mac();
            let mut rtts = Vec::with_capacity(probes);
            // Drain any stale packets first.
            let _ = sender.receive();
            let _ = responder.receive();

            for seq in 0..probes as u32 {
                let mut req = vec![0u8; 32];
                req[0] = TAG_ECHO_REQ;
                req[1..5].copy_from_slice(&seq.to_le_bytes());
                let t0 = Instant::now();
                sender.send(dst, req);

                let deadline = t0 + Duration::from_secs(3);
                let mut got_rsp = false;
                while Instant::now() < deadline {
                    for (from, pkt) in responder.receive() {
                        if pkt.len() >= 5 && pkt[0] == TAG_ECHO_REQ {
                            let mut rsp = pkt;
                            rsp[0] = TAG_ECHO_RSP;
                            responder.send(from, rsp);
                        }
                    }
                    for (from, pkt) in sender.receive() {
                        if from == dst
                            && pkt.len() >= 5
                            && pkt[0] == TAG_ECHO_RSP
                            && u32::from_le_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]) == seq
                        {
                            rtts.push(t0.elapsed().as_secs_f64() * 1000.0);
                            got_rsp = true;
                            break;
                        }
                    }
                    if got_rsp {
                        break;
                    }
                    std::thread::sleep(Duration::from_micros(250));
                }
                let _ = src;
                if !spacing.is_zero() {
                    std::thread::sleep(spacing);
                }
            }
            summarize_rtts(&rtts)
        }

        fn run_loaded_benchmark(
            mode_name: &str,
            clients: usize,
            setup_ms: f64,
            links: &[Link],
            reported_pings: &[Option<u32>],
        ) {
            assert_eq!(links.len(), clients);
            let idle_hc = measure_echo_series(&links[1], &links[0], 15, Duration::from_millis(15));
            let idle_cc = if clients >= 3 {
                Some(measure_echo_series(&links[1], &links[2], 15, Duration::from_millis(15)))
            } else {
                None
            };

            // Drain before load phase.
            for l in links {
                let _ = l.receive();
            }

            let mut expected_bcast: usize = 0;
            let mut received_bcast: usize = 0;
            let mut loaded_hc_rtts: Vec<f64> = Vec::new();
            let mut loaded_cc_rtts: Vec<f64> = Vec::new();
            let mut pending_hc: std::collections::HashMap<u32, Instant> = std::collections::HashMap::new();
            let mut pending_cc: std::collections::HashMap<u32, Instant> = std::collections::HashMap::new();

            let load_start = Instant::now();
            for tick in 0..LOAD_TICKS {
                let target = load_start + TICK_INTERVAL * tick as u32;
                // Every client broadcasts a 256-byte UDS state packet at 30 Hz.
                for (i, link) in links.iter().enumerate() {
                    let mut pkt = vec![0u8; LOAD_PAYLOAD_LEN];
                    pkt[0] = TAG_LOAD_BCAST;
                    pkt[1] = i as u8;
                    pkt[2..6].copy_from_slice(&(tick as u32).to_le_bytes());
                    link.send(BROADCAST, pkt);
                    expected_bcast += clients - 1;
                }

                // Every 3rd tick (10 Hz), inject loaded echo probes: C1->Host and (if N>=3) C1->C2.
                if tick % 3 == 0 {
                    let seq = tick as u32;
                    let mut req = vec![0u8; 32];
                    req[0] = TAG_ECHO_REQ;
                    req[1..5].copy_from_slice(&seq.to_le_bytes());
                    pending_hc.insert(seq, Instant::now());
                    links[1].send(links[0].mac(), req.clone());
                    if clients >= 3 {
                        pending_cc.insert(seq, Instant::now());
                        links[1].send(links[2].mac(), req);
                    }
                }

                // Poll all links tightly until next 30 Hz tick.
                let next_tick = load_start + TICK_INTERVAL * (tick as u32 + 1);
                while Instant::now() < next_tick {
                    for (idx, link) in links.iter().enumerate() {
                        for (from, pkt) in link.receive() {
                            if pkt.is_empty() {
                                continue;
                            }
                            match pkt[0] {
                                TAG_LOAD_BCAST => {
                                    received_bcast += 1;
                                }
                                TAG_ECHO_REQ if pkt.len() >= 5 => {
                                    let mut rsp = pkt;
                                    rsp[0] = TAG_ECHO_RSP;
                                    link.send(from, rsp);
                                }
                                TAG_ECHO_RSP if idx == 1 && pkt.len() >= 5 => {
                                    let seq = u32::from_le_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]);
                                    if from == links[0].mac() {
                                        if let Some(t0) = pending_hc.remove(&seq) {
                                            loaded_hc_rtts.push(t0.elapsed().as_secs_f64() * 1000.0);
                                        }
                                    } else if clients >= 3 && from == links[2].mac() {
                                        if let Some(t0) = pending_cc.remove(&seq) {
                                            loaded_cc_rtts.push(t0.elapsed().as_secs_f64() * 1000.0);
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_micros(300));
                }
                let _ = target;
            }

            // Final 400 ms drain for in-flight tail packets.
            let drain_end = Instant::now() + Duration::from_millis(400);
            while Instant::now() < drain_end {
                for (idx, link) in links.iter().enumerate() {
                    for (from, pkt) in link.receive() {
                        if pkt.is_empty() {
                            continue;
                        }
                        match pkt[0] {
                            TAG_LOAD_BCAST => received_bcast += 1,
                            TAG_ECHO_REQ if pkt.len() >= 5 => {
                                let mut rsp = pkt;
                                rsp[0] = TAG_ECHO_RSP;
                                link.send(from, rsp);
                            }
                            TAG_ECHO_RSP if idx == 1 && pkt.len() >= 5 => {
                                let seq = u32::from_le_bytes([pkt[1], pkt[2], pkt[3], pkt[4]]);
                                if from == links[0].mac() {
                                    if let Some(t0) = pending_hc.remove(&seq) {
                                        loaded_hc_rtts.push(t0.elapsed().as_secs_f64() * 1000.0);
                                    }
                                } else if clients >= 3 && from == links[2].mac() {
                                    if let Some(t0) = pending_cc.remove(&seq) {
                                        loaded_cc_rtts.push(t0.elapsed().as_secs_f64() * 1000.0);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let elapsed_s = load_start.elapsed().as_secs_f64();
            let load_hc = summarize_rtts(&loaded_hc_rtts);
            let load_cc = summarize_rtts(&loaded_cc_rtts);
            let delivery_pct = if expected_bcast > 0 {
                (received_bcast as f64 / expected_bcast as f64) * 100.0
            } else {
                100.0
            };
            let pkt_per_sec = received_bcast as f64 / elapsed_s;
            let kib_per_sec = (received_bcast * LOAD_PAYLOAD_LEN) as f64 / 1024.0 / elapsed_s;

            println!("\n=== {mode_name} | {clients}P ===");
            println!("  Setup+Join:     {setup_ms:.1} ms | reported heartbeat pings: {reported_pings:?}");
            println!(
                "  Idle  C1<->H:   p50={:.2}ms  p95={:.2}ms  p99={:.2}ms  max={:.2}ms  jitter={:.2}ms (n={})",
                idle_hc.p50, idle_hc.p95, idle_hc.p99, idle_hc.max, idle_hc.jitter, idle_hc.n
            );
            if let Some(cc) = idle_cc {
                println!(
                    "  Idle  C1<->C2:  p50={:.2}ms  p95={:.2}ms  p99={:.2}ms  max={:.2}ms  jitter={:.2}ms (n={})",
                    cc.p50, cc.p95, cc.p99, cc.max, cc.jitter, cc.n
                );
            }
            println!(
                "  30Hz  C1<->H:   p50={:.2}ms  p95={:.2}ms  p99={:.2}ms  max={:.2}ms  jitter={:.2}ms (n={})",
                load_hc.p50, load_hc.p95, load_hc.p99, load_hc.max, load_hc.jitter, load_hc.n
            );
            if clients >= 3 {
                println!(
                    "  30Hz  C1<->C2:  p50={:.2}ms  p95={:.2}ms  p99={:.2}ms  max={:.2}ms  jitter={:.2}ms (n={})",
                    load_cc.p50, load_cc.p95, load_cc.p99, load_cc.max, load_cc.jitter, load_cc.n
                );
            }
            println!(
                "  30Hz  Delivery: {received_bcast}/{expected_bcast} ({delivery_pct:.2}%) | {pkt_per_sec:.1} rx pkt/s | {kib_per_sec:.1} KiB/s"
            );
        }

        // 1. Iroh P2P Direct (Hybrid, Hide IP = OFF)
        for clients in [2usize, 4, 6] {
            let t0 = Instant::now();
            let host = P2pHost::start_with_privacy(
                "Bench Direct",
                "",
                "Host",
                clients,
                P2pPrivacyMode::Hybrid,
            )
            .expect("start hybrid host");
            let code = host.invite_code().to_owned();
            let mut conns = Vec::with_capacity(clients - 1);
            for i in 1..clients {
                let c = P2pConnection::join_with_privacy(
                    &code,
                    &format!("P{i}"),
                    "",
                    P2pPrivacyMode::Hybrid,
                )
                .expect("join hybrid peer");
                conns.push(c);
            }
            // Wait for member roster propagation + first ping heartbeat.
            let deadline = Instant::now() + Duration::from_secs(6);
            while Instant::now() < deadline && host.members().len() < clients {
                std::thread::sleep(Duration::from_millis(20));
            }
            let setup_ms = t0.elapsed().as_secs_f64() * 1000.0;
            // Allow 2.2s so built-in 2s ping heartbeat populates once too.
            std::thread::sleep(Duration::from_millis(2200));
            let mut links = Vec::with_capacity(clients);
            links.push(host.link());
            let mut pings = vec![Some(0)];
            for c in &conns {
                links.push(c.link());
                pings.push(c.ping_ms());
            }
            run_loaded_benchmark("P2P Direct (Hide IP OFF)", clients, setup_ms, &links, &pings);
            drop(links);
            drop(conns);
            drop(host);
        }

        // 2. Unlisted Cloudflare Private Invite Room (Hide IP ON)
        let cf_url = std::env::var("UPRISING_BENCH_LOBBY_URL")
            .unwrap_or_else(|_| DEFAULT_PUBLIC_ROOM_URL.to_owned());
        for clients in [2usize, 4, 6] {
            let t0 = Instant::now();
            let host = WsRoomConnection::create_and_join_unlisted(
                &cf_url,
                &format!("Private Relay {clients}P"),
                "Host",
                "bench-private-secret",
                clients,
            )
            .expect("create unlisted CF room");
            let invite_code = host
                .invite_code()
                .expect("unlisted room must expose invite code")
                .to_owned();
            let room_id = host.room_id().to_owned();
            assert!(host.is_unlisted());

            // Verify unlisted room NEVER appears in public directory listing.
            if let Ok(public_rooms) = fetch_public_rooms(&cf_url) {
                assert!(
                    public_rooms.iter().all(|r| r.id != room_id),
                    "unlisted private room {room_id} leaked into GET /v1/rooms!"
                );
            }

            let mut conns = Vec::with_capacity(clients - 1);
            for i in 1..clients {
                let c = WsRoomConnection::join_invite(
                    &cf_url,
                    &invite_code,
                    &format!("P{i}"),
                    "bench-private-secret",
                )
                .expect("join unlisted CF invite room");
                conns.push(c);
            }
            let deadline = Instant::now() + Duration::from_secs(6);
            while Instant::now() < deadline && host.members().len() < clients {
                std::thread::sleep(Duration::from_millis(20));
            }
            let setup_ms = t0.elapsed().as_secs_f64() * 1000.0;
            std::thread::sleep(Duration::from_millis(2200));
            let mut links = Vec::with_capacity(clients);
            links.push(host.link());
            let mut pings = vec![host.ping_ms()];
            for c in &conns {
                links.push(c.link());
                pings.push(c.ping_ms());
            }
            run_loaded_benchmark(
                "Private Cloud Relay (Hide IP ON, Unlisted)",
                clients,
                setup_ms,
                &links,
                &pings,
            );
            drop(links);
            drop(conns);
            drop(host);
        }

        // 3. Dedicated Public Room via Cloudflare Worker
        for clients in [2usize, 4, 6] {
            let t0 = Instant::now();
            let host = WsRoomConnection::create_and_join(
                &cf_url,
                CreateWsRoomRequest {
                    name: format!("Perf Bench {clients}P"),
                    description: "Automated latency test".into(),
                    region: "auto".into(),
                    max_players: clients,
                    password: "bench-only-secret".into(),
                    host_nickname: "Host".into(),
                    unlisted: false,
                },
                "Host",
                "bench-only-secret",
            )
            .expect("create CF room");
            let room_id = host.room_id().to_owned();
            let mut conns = Vec::with_capacity(clients - 1);
            for i in 1..clients {
                let c = WsRoomConnection::join(
                    &cf_url,
                    &room_id,
                    &format!("P{i}"),
                    "bench-only-secret",
                )
                .expect("join CF room");
                conns.push(c);
            }
            let deadline = Instant::now() + Duration::from_secs(6);
            while Instant::now() < deadline && host.members().len() < clients {
                std::thread::sleep(Duration::from_millis(20));
            }
            let setup_ms = t0.elapsed().as_secs_f64() * 1000.0;
            std::thread::sleep(Duration::from_millis(2200));
            let mut links = Vec::with_capacity(clients);
            links.push(host.link());
            let mut pings = vec![host.ping_ms()];
            for c in &conns {
                links.push(c.link());
                pings.push(c.ping_ms());
            }
            run_loaded_benchmark("Cloudflare Dedicated Public Room", clients, setup_ms, &links, &pings);
            drop(links);
            drop(conns);
            drop(host);

            // Verify zero ghost room after simultaneous N-client disconnect!
            let mut unlisted = false;
            for _ in 0..25 {
                std::thread::sleep(Duration::from_millis(120));
                if let Ok(rooms) = fetch_public_rooms(&cf_url) {
                    if rooms.iter().all(|r| r.id != room_id) {
                        unlisted = true;
                        break;
                    }
                }
            }
            println!("  Teardown check: room {room_id} auto-unlisted = {unlisted}");
            assert!(unlisted, "CF room {room_id} remained listed after simultaneous {clients}P disconnect");
        }
    }
}
