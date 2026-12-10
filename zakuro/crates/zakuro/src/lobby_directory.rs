//! Citra / Azahar public multiplayer lobby directory fetcher & JSON parser.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Deserializer};

pub const DEFAULT_LOBBY_URL: &str = "http://88.198.47.46:5000";

/// Kid Icarus: Uprising Title IDs (JPN, USA, EUR).
pub const KIU_TITLE_IDS: [u64; 3] = [
    0x0004_0000_0003_0000,
    0x0004_0000_0003_0100,
    0x0004_0000_0003_0200,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicRoomPlayer {
    pub nickname: String,
    pub game_name: String,
    pub game_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicRoom {
    pub id: String,
    pub name: String,
    pub description: String,
    pub owner: String,
    pub address: String,
    pub port: u16,
    pub preferred_game_name: String,
    pub preferred_game_id: u64,
    pub max_players: u32,
    pub net_version: u32,
    pub has_password: bool,
    pub players: Vec<PublicRoomPlayer>,
}

impl PublicRoom {
    /// Returns true if this room is affiliated with Kid Icarus: Uprising (by preferred title or active players).
    pub fn is_kiu(&self) -> bool {
        if KIU_TITLE_IDS.contains(&self.preferred_game_id)
            || self
                .preferred_game_name
                .to_ascii_lowercase()
                .contains("kid icarus")
        {
            return true;
        }
        self.players.iter().any(|p| {
            KIU_TITLE_IDS.contains(&p.game_id)
                || p.game_name.to_ascii_lowercase().contains("kid icarus")
        })
    }

    pub fn connect_address(&self) -> String {
        if self.address.contains(':') && !self.address.starts_with('[') {
            format!("[{}]:{}", self.address, self.port)
        } else {
            format!("{}:{}", self.address, self.port)
        }
    }

    pub fn is_full(&self) -> bool {
        self.max_players > 0 && self.players.len() >= self.max_players as usize
    }
}

/// Validates and normalizes a lobby base or full URL into a `/lobby` endpoint URL.
pub fn normalize_lobby_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Enter a lobby directory URL.".to_owned());
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("Lobby URL must start with http:// or https://".to_owned());
    }
    if trimmed.ends_with("/lobby") {
        Ok(trimmed.to_owned())
    } else {
        Ok(format!("{trimmed}/lobby"))
    }
}

#[derive(Deserialize)]
struct RawLobbyResponse {
    #[serde(default)]
    rooms: Vec<RawRoom>,
}

#[derive(Deserialize)]
#[serde(default)]
struct RawRoom {
    id: String,
    #[serde(alias = "externalGuid")]
    external_guid: String,
    name: String,
    description: String,
    owner: String,
    address: String,
    port: u16,
    #[serde(alias = "preferredGameName", alias = "preferred_game_name")]
    preferred_game_name: String,
    #[serde(
        alias = "preferredGameId",
        alias = "preferred_game_id",
        deserialize_with = "deserialize_u64_lenient"
    )]
    preferred_game_id: u64,
    #[serde(alias = "maxPlayers", alias = "max_players")]
    max_players: u32,
    #[serde(alias = "netVersion", alias = "net_version")]
    net_version: u32,
    #[serde(alias = "hasPassword", alias = "has_password")]
    has_password: bool,
    active: Option<bool>,
    players: Vec<RawPlayer>,
}

impl Default for RawRoom {
    fn default() -> Self {
        Self {
            id: String::new(),
            external_guid: String::new(),
            name: String::new(),
            description: String::new(),
            owner: String::new(),
            address: String::new(),
            port: 0,
            preferred_game_name: String::new(),
            preferred_game_id: 0,
            max_players: 0,
            net_version: 0,
            has_password: false,
            active: None,
            players: Vec::new(),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawPlayer {
    nickname: String,
    #[serde(alias = "gameName", alias = "game_name")]
    game_name: String,
    #[serde(
        alias = "gameId",
        alias = "game_id",
        deserialize_with = "deserialize_u64_lenient"
    )]
    game_id: u64,
}

fn deserialize_u64_lenient<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Lenient {
        Num(u64),
        Str(String),
        Null,
    }
    match Option::<Lenient>::deserialize(deserializer)? {
        None | Some(Lenient::Null) => Ok(0),
        Some(Lenient::Num(n)) => Ok(n),
        Some(Lenient::Str(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(0)
            } else if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
                Ok(u64::from_str_radix(hex, 16).unwrap_or(0))
            } else {
                Ok(trimmed.parse::<u64>().unwrap_or(0))
            }
        }
    }
}

/// Parses an Azahar/Citra `/lobby` JSON payload into filtered, sorted rooms.
pub fn parse_public_rooms_json(body: &str) -> Result<Vec<PublicRoom>, String> {
    let parsed: RawLobbyResponse =
        serde_json::from_str(body).map_err(|e| format!("Invalid lobby JSON: {e}"))?;

    let mut out: Vec<PublicRoom> = parsed
        .rooms
        .into_iter()
        .filter(|r| {
            r.active.unwrap_or(true)
                && !r.address.trim().is_empty()
                && r.port > 0
                && (r.net_version == 0 || r.net_version == crate::citra_room::CITRA_NETWORK_VERSION)
        })
        .map(|r| {
            let id = if !r.id.is_empty() {
                r.id
            } else if !r.external_guid.is_empty() {
                r.external_guid
            } else {
                format!("{}:{}", r.address.trim(), r.port)
            };
            PublicRoom {
                id,
                name: r.name,
                description: r.description,
                owner: r.owner,
                address: r.address.trim().to_owned(),
                port: r.port,
                preferred_game_name: r.preferred_game_name,
                preferred_game_id: r.preferred_game_id,
                max_players: r.max_players,
                net_version: r.net_version,
                has_password: r.has_password,
                players: r
                    .players
                    .into_iter()
                    .map(|p| PublicRoomPlayer {
                        nickname: p.nickname,
                        game_name: p.game_name,
                        game_id: p.game_id,
                    })
                    .collect(),
            }
        })
        .collect();

    out.sort_by(|a, b| {
        (!a.is_kiu())
            .cmp(&(!b.is_kiu()))
            .then_with(|| b.players.len().cmp(&a.players.len()))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    Ok(out)
}

fn shared_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let root_store = rustls::RootCertStore::from_iter(
                webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
            );
            let tls_config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| format!("TLS protocol config error: {e}"))?
                .with_root_certificates(root_store)
                .with_no_client_auth();
            reqwest::Client::builder()
                .tls_backend_preconfigured(tls_config)
                .timeout(Duration::from_secs(10))
                .user_agent("UprisingRecompiled/1.0")
                .build()
                .map_err(|e| format!("Failed to construct HTTP client: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Fetches and parses active public rooms from a Citra/Azahar lobby directory endpoint.
pub fn fetch_public_rooms(raw_url: &str) -> Result<Vec<PublicRoom>, String> {
    let url = normalize_lobby_url(raw_url)?;
    let client = shared_http_client()?.clone();
    let body = crate::p2p::block_on_p2p(async move {
        let resp = client
            .get(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| format!("Could not reach lobby directory ({e})"))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("Lobby directory returned HTTP {status}"));
        }
        resp.text()
            .await
            .map_err(|e| format!("Failed to read lobby response: {e}"))
    })?;
    parse_public_rooms_json(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_lobby_url_handles_base_full_and_invalid() {
        assert_eq!(
            normalize_lobby_url("http://88.198.47.46:5000").unwrap(),
            "http://88.198.47.46:5000/lobby"
        );
        assert_eq!(
            normalize_lobby_url("  https://example.org/lobby/  ").unwrap(),
            "https://example.org/lobby"
        );
        assert!(normalize_lobby_url("").is_err());
        assert!(normalize_lobby_url("ftp://example.org").is_err());
    }

    #[test]
    fn parse_public_rooms_json_filters_sorts_and_detects_kiu() {
        let sample = r#"{
            "rooms": [
                {
                    "active": true,
                    "address": "78.47.239.197",
                    "description": "For Monster Hunter!",
                    "externalGuid": "78.47.239.197-5013",
                    "hasPassword": false,
                    "id": "78.47.239.197-5013",
                    "maxPlayers": 4,
                    "name": "Monster Hunter Hall",
                    "netVersion": 4,
                    "owner": "",
                    "players": [
                        { "gameId": 1125899908509952, "gameName": "MONSTER HUNTER XX", "nickname": "Poke" },
                        { "gameId": 1125899908509952, "gameName": "MONSTER HUNTER XX", "nickname": "Bennett" }
                    ],
                    "port": 5013,
                    "preferredGameId": 1125899908047104,
                    "preferredGameName": "Monster Hunter 4 Ultimate"
                },
                {
                    "active": false,
                    "address": "1.2.3.4",
                    "maxPlayers": 4,
                    "name": "Offline Ghost Room",
                    "netVersion": 4,
                    "port": 24872
                },
                {
                    "active": true,
                    "address": "5.6.7.8",
                    "maxPlayers": 6,
                    "name": "Old NetVersion Room",
                    "netVersion": 3,
                    "port": 24872
                },
                {
                    "active": true,
                    "address": "198.51.100.42",
                    "description": "USA/EUR Light vs Dark",
                    "hasPassword": true,
                    "maxPlayers": 6,
                    "name": "Skyworld Together",
                    "netVersion": 4,
                    "owner": "Palutena",
                    "players": [
                        { "gameId": 1125899906842880, "gameName": "Kid Icarus: Uprising", "nickname": "Pit_" }
                    ],
                    "port": 24872,
                    "preferredGameId": 1125899906842880,
                    "preferredGameName": "Kid Icarus: Uprising"
                }
            ]
        }"#;

        let rooms = parse_public_rooms_json(sample).expect("parse sample");
        assert_eq!(rooms.len(), 2, "inactive and netVersion!=4 rooms filtered out");
        // KIU room sorted first despite fewer players!
        assert_eq!(rooms[0].name, "Skyworld Together");
        assert!(rooms[0].is_kiu());
        assert!(rooms[0].has_password);
        assert_eq!(rooms[0].connect_address(), "198.51.100.42:24872");
        assert_eq!(rooms[0].players.len(), 1);

        assert_eq!(rooms[1].name, "Monster Hunter Hall");
        assert!(!rooms[1].is_kiu());
        assert_eq!(rooms[1].players.len(), 2);
    }
}
