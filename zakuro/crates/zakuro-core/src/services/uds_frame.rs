//! Standard 3DS 802.11 / UDS packet framing matching Azahar `nwm_uds`.
//!
//! Every wireless packet exchanged through [`crate::room::Link`] carries a
//! 2-byte room envelope `[packet_type, channel]` followed by the raw 802.11
//! frame body (without the radiotap/MAC header, since the room layer already
//! provides sender/receiver MAC addresses).

use crate::room::Mac;

/// Maximum number of nodes tracked in an `EAPoL_Logoff` frame or `NodeMap`.
pub(crate) const MAX_NODES: usize = 16;

/// Size of a serialized `NodeInformation` / `EapolNodeInfo` entry in bytes.
pub(crate) const NODE_INFO_SIZE: usize = 0x28;

/// Size of the 8-byte IEEE 802.2 LLC / SNAP header.
pub(crate) const LLC_SIZE: usize = 8;

/// IEEE 802.2 SNAP prefix `[DSAP=0xAA, SSAP=0xAA, Ctrl=0x03, OUI=0x00,0x00,0x00]`.
pub(crate) const LLC_PREFIX: [u8; 6] = [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00];

/// Size of the `SecureDataHeader` immediately following LLC `0x876D`.
pub(crate) const SECURE_DATA_HEADER_SIZE: usize = 14;

/// Size of `EAPoL_Start` after LLC `0x888E`.
pub(crate) const EAPOL_START_SIZE: usize = 0x30;

/// Size of `EAPoL_Logoff` after LLC `0x888E`.
pub(crate) const EAPOL_LOGOFF_SIZE: usize = 0x298;

/// Magic identifying `EAPoL_Start` inside an EAPoL payload.
pub(crate) const EAPOL_START_MAGIC: u16 = 0x0201;

/// Magic identifying `EAPoL_Logoff` inside an EAPoL payload.
pub(crate) const EAPOL_LOGOFF_MAGIC: u16 = 0x0202;

/// Fixed capabilities field advertised in UDS beacons and association responses.
pub(crate) const DEFAULT_CAPABILITIES: u16 = 0x0431;

/// Fixed 6-byte size of an IEEE 802.11 Authentication frame body.
pub(crate) const AUTH_FRAME_SIZE: usize = 6;

/// Fixed 16-byte size of an `AssociationResponseFrame` (6B header + 10B SSID tag).
pub(crate) const ASSOC_RESPONSE_SIZE: usize = 16;

/// Vendor tag ID used to carry a SHA-1 passphrase proof in `Authentication` SEQ1
/// when a non-empty passphrase is configured.
const PASSPHRASE_TAG_ID: u8 = 0xDD;
const PASSPHRASE_TAG_LEN: u8 = 20;

/// Outer packet kind carried in byte 0 of the room envelope `[type, channel, body...]`.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WifiPacketType {
    Beacon = 0x00,
    Data = 0x01,
    Authentication = 0x02,
    AssociationResponse = 0x03,
    Deauthentication = 0x04,
    NodeMap = 0x05,
    /// Zakuro Download Play sub-protocol (namespaced outside Azahar's `0x00..=0x05`).
    Dlp = 0x80,
    /// Zakuro StreetPass Weapon Gem sideband exchange (namespaced outside Azahar's `0x00..=0x05`).
    StreetPass = 0x81,
}

impl WifiPacketType {
    pub(crate) fn from_u8(value: u8) -> Option<Self> {
        match value {
            0x00 => Some(Self::Beacon),
            0x01 => Some(Self::Data),
            0x02 => Some(Self::Authentication),
            0x03 => Some(Self::AssociationResponse),
            0x04 => Some(Self::Deauthentication),
            0x05 => Some(Self::NodeMap),
            0x80 => Some(Self::Dlp),
            0x81 => Some(Self::StreetPass),
            _ => None,
        }
    }
}

/// LLC SNAP EtherType distinguishing 802.11 `Data` sub-frames.
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EtherType {
    SecureData = 0x876D,
    Eapol = 0x888E,
}

impl EtherType {
    pub(crate) fn from_u16(value: u16) -> Option<Self> {
        match value {
            0x876D => Some(Self::SecureData),
            0x888E => Some(Self::Eapol),
            _ => None,
        }
    }
}

/// Wraps a frame body in the `[packet_type, channel, payload...]` room envelope.
pub(crate) fn encode_envelope(packet_type: WifiPacketType, channel: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + payload.len());
    out.push(packet_type as u8);
    out.push(channel);
    out.extend_from_slice(payload);
    out
}

/// Unwraps the `[packet_type, channel, payload...]` room envelope.
pub(crate) fn decode_envelope(bytes: &[u8]) -> Option<(WifiPacketType, u8, &[u8])> {
    if bytes.len() < 2 {
        return None;
    }
    let kind = WifiPacketType::from_u8(bytes[0])?;
    Some((kind, bytes[1], &bytes[2..]))
}

/// Encodes the 8-byte IEEE 802.2 SNAP/LLC header.
pub(crate) fn encode_llc(proto: EtherType) -> [u8; LLC_SIZE] {
    let mut out = [0u8; LLC_SIZE];
    out[..6].copy_from_slice(&LLC_PREFIX);
    out[6..8].copy_from_slice(&(proto as u16).to_be_bytes());
    out
}

/// Decodes an 8-byte IEEE 802.2 SNAP/LLC header and returns the EtherType and trailing payload.
pub(crate) fn decode_llc(bytes: &[u8]) -> Option<(EtherType, &[u8])> {
    if bytes.len() < LLC_SIZE || bytes[..6] != LLC_PREFIX {
        return None;
    }
    let proto = EtherType::from_u16(u16::from_be_bytes([bytes[6], bytes[7]]))?;
    Some((proto, &bytes[LLC_SIZE..]))
}

/// Header placed after LLC `0x876D` for UDS data packets (`SendTo` / `PullPacket`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SecureDataHeader {
    pub(crate) protocol_size: u16,
    pub(crate) securedata_size: u16,
    pub(crate) is_management: u8,
    pub(crate) data_channel: u8,
    pub(crate) sequence_number: u16,
    pub(crate) dest_node_id: u16,
    pub(crate) src_node_id: u16,
}

impl SecureDataHeader {
    pub(crate) fn new(
        payload_len: usize,
        data_channel: u8,
        sequence_number: u16,
        dest_node_id: u16,
        src_node_id: u16,
    ) -> Option<Self> {
        let protocol_size = u16::try_from(payload_len.checked_add(SECURE_DATA_HEADER_SIZE)?).ok()?;
        let securedata_size = protocol_size.checked_sub(4)?;
        Some(Self {
            protocol_size,
            securedata_size,
            is_management: 0,
            data_channel,
            sequence_number,
            dest_node_id,
            src_node_id,
        })
    }

    pub(crate) fn to_bytes(self) -> [u8; SECURE_DATA_HEADER_SIZE] {
        let mut out = [0u8; SECURE_DATA_HEADER_SIZE];
        out[0..2].copy_from_slice(&self.protocol_size.to_be_bytes());
        // Bytes 2..4 reserved zero.
        out[4..6].copy_from_slice(&self.securedata_size.to_be_bytes());
        out[6] = self.is_management;
        out[7] = self.data_channel;
        out[8..10].copy_from_slice(&self.sequence_number.to_be_bytes());
        out[10..12].copy_from_slice(&self.dest_node_id.to_be_bytes());
        out[12..14].copy_from_slice(&self.src_node_id.to_be_bytes());
        out
    }

    pub(crate) fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < SECURE_DATA_HEADER_SIZE {
            return None;
        }
        Some(Self {
            protocol_size: read_u16_be(bytes, 0),
            securedata_size: read_u16_be(bytes, 4),
            is_management: bytes[6],
            data_channel: bytes[7],
            sequence_number: read_u16_be(bytes, 8),
            dest_node_id: read_u16_be(bytes, 10),
            src_node_id: read_u16_be(bytes, 12),
        })
    }
}

/// Encodes `LLC(0x876D) + SecureDataHeader + payload`.
pub(crate) fn encode_secure_data_packet(
    data_channel: u8,
    sequence_number: u16,
    dest_node_id: u16,
    src_node_id: u16,
    payload: &[u8],
) -> Option<Vec<u8>> {
    let header = SecureDataHeader::new(
        payload.len(),
        data_channel,
        sequence_number,
        dest_node_id,
        src_node_id,
    )?;
    let mut out = Vec::with_capacity(LLC_SIZE + SECURE_DATA_HEADER_SIZE + payload.len());
    out.extend_from_slice(&encode_llc(EtherType::SecureData));
    out.extend_from_slice(&header.to_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

/// Decodes `SecureDataHeader + payload` after the LLC `0x876D` header.
pub(crate) fn decode_secure_data_body(bytes: &[u8]) -> Option<(SecureDataHeader, &[u8])> {
    let header = SecureDataHeader::from_bytes(bytes)?;
    let proto_len = header.protocol_size as usize;
    if proto_len < SECURE_DATA_HEADER_SIZE
        || proto_len > bytes.len()
        || header.securedata_size as usize + 4 != proto_len
    {
        return None;
    }
    Some((header, &bytes[SECURE_DATA_HEADER_SIZE..proto_len]))
}

/// 40-byte `NodeInfo` structure used inside EAPoL frames (big-endian) and 3DS IPC (little-endian).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct EapolNodeInfo {
    pub(crate) friend_code_seed: u64,
    pub(crate) username: [u16; 10],
    pub(crate) network_node_id: u16,
}

impl EapolNodeInfo {
    /// Parses a 3DS little-endian `NodeInformation` slice (zero-padding if shorter than 40 bytes).
    pub(crate) fn from_le_slice(bytes: &[u8]) -> Self {
        let mut padded = [0u8; NODE_INFO_SIZE];
        let copy_len = bytes.len().min(NODE_INFO_SIZE);
        padded[..copy_len].copy_from_slice(&bytes[..copy_len]);
        Self::from_ordered_bytes(&padded, u64::from_le_bytes, u16::from_le_bytes)
    }

    /// Serializes as a 3DS little-endian `NodeInformation` buffer (40 bytes).
    pub(crate) fn to_le_bytes(self) -> [u8; NODE_INFO_SIZE] {
        self.to_ordered_bytes(u64::to_le_bytes, u16::to_le_bytes)
    }

    /// Parses a big-endian wire `EAPoL_NodeInfo` (40 bytes).
    pub(crate) fn from_be_bytes(bytes: &[u8]) -> Option<Self> {
        let exact: &[u8; NODE_INFO_SIZE] = bytes.get(..NODE_INFO_SIZE)?.try_into().ok()?;
        Some(Self::from_ordered_bytes(exact, u64::from_be_bytes, u16::from_be_bytes))
    }

    /// Serializes as a big-endian wire `EAPoL_NodeInfo` (40 bytes).
    pub(crate) fn to_be_bytes(self) -> [u8; NODE_INFO_SIZE] {
        self.to_ordered_bytes(u64::to_be_bytes, u16::to_be_bytes)
    }

    fn from_ordered_bytes(
        bytes: &[u8; NODE_INFO_SIZE],
        read_u64: fn([u8; 8]) -> u64,
        read_u16: fn([u8; 2]) -> u16,
    ) -> Self {
        let friend_code_seed = read_u64(bytes[0..8].try_into().unwrap());
        let username = std::array::from_fn(|i| {
            read_u16([bytes[8 + i * 2], bytes[9 + i * 2]])
        });
        let network_node_id = read_u16([bytes[0x20], bytes[0x21]]);
        Self { friend_code_seed, username, network_node_id }
    }

    fn to_ordered_bytes(
        self,
        write_u64: fn(u64) -> [u8; 8],
        write_u16: fn(u16) -> [u8; 2],
    ) -> [u8; NODE_INFO_SIZE] {
        let mut out = [0u8; NODE_INFO_SIZE];
        out[0..8].copy_from_slice(&write_u64(self.friend_code_seed));
        for (i, &unit) in self.username.iter().enumerate() {
            out[8 + i * 2..10 + i * 2].copy_from_slice(&write_u16(unit));
        }
        out[0x20..0x22].copy_from_slice(&write_u16(self.network_node_id));
        out
    }
}

/// Role requested in an `EAPoL_Start` frame.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EapolConnectionType {
    Client = 1,
    Spectator = 2,
}

impl EapolConnectionType {
    pub(crate) fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Client),
            2 => Some(Self::Spectator),
            _ => None,
        }
    }
}

/// `EAPoL_Start` body (`0x30` = 48 bytes after LLC `0x888E`), sent by the joining console.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EapolStart {
    pub(crate) assoc_id: u16,
    pub(crate) conn_type: EapolConnectionType,
    pub(crate) node: EapolNodeInfo,
}

impl EapolStart {
    /// Encodes `LLC(0x888E) + EAPoL_Start`.
    pub(crate) fn encode_packet(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(LLC_SIZE + EAPOL_START_SIZE);
        out.extend_from_slice(&encode_llc(EtherType::Eapol));
        out.extend_from_slice(&EAPOL_START_MAGIC.to_be_bytes());
        out.extend_from_slice(&self.assoc_id.to_be_bytes());
        out.push(self.conn_type as u8);
        out.extend_from_slice(&[0u8; 3]);
        out.extend_from_slice(&self.node.to_be_bytes());
        out
    }

    pub(crate) fn from_body(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != EAPOL_START_SIZE {
            return None;
        }
        if read_u16_be(bytes, 0) != EAPOL_START_MAGIC {
            return None;
        }
        let assoc_id = read_u16_be(bytes, 2);
        let conn_type = EapolConnectionType::from_u8(bytes[4])?;
        let node = EapolNodeInfo::from_be_bytes(&bytes[8..8 + NODE_INFO_SIZE])?;
        Some(Self { assoc_id, conn_type, node })
    }
}

/// `EAPoL_Logoff` body (`0x298` = 664 bytes after LLC `0x888E`), broadcast by the host
/// on every peer join or leave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EapolLogoff {
    pub(crate) assigned_node_id: u16,
    pub(crate) client_mac: Mac,
    pub(crate) connected_nodes: u8,
    pub(crate) max_nodes: u8,
    pub(crate) nodes: [EapolNodeInfo; MAX_NODES],
}

impl EapolLogoff {
    /// Encodes `LLC(0x888E) + EAPoL_Logoff`.
    pub(crate) fn encode_packet(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(LLC_SIZE + EAPOL_LOGOFF_SIZE);
        out.extend_from_slice(&encode_llc(EtherType::Eapol));
        let start = out.len();
        out.resize(start + EAPOL_LOGOFF_SIZE, 0);
        let body = &mut out[start..];
        body[0..2].copy_from_slice(&EAPOL_LOGOFF_MAGIC.to_be_bytes());
        // Bytes 2..4 zeroed.
        body[4..6].copy_from_slice(&self.assigned_node_id.to_be_bytes());
        body[6..12].copy_from_slice(&self.client_mac);
        // Bytes 12..18 zeroed.
        body[18] = self.connected_nodes;
        body[19] = self.max_nodes;
        // Bytes 20..24 zeroed.
        for (i, node) in self.nodes.iter().enumerate() {
            let offset = 24 + i * NODE_INFO_SIZE;
            body[offset..offset + NODE_INFO_SIZE].copy_from_slice(&node.to_be_bytes());
        }
        out
    }

    pub(crate) fn from_body(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != EAPOL_LOGOFF_SIZE {
            return None;
        }
        if read_u16_be(bytes, 0) != EAPOL_LOGOFF_MAGIC {
            return None;
        }
        let assigned_node_id = read_u16_be(bytes, 4);
        let client_mac: Mac = bytes[6..12].try_into().ok()?;
        let connected_nodes = bytes[18];
        let max_nodes = bytes[19];
        let mut nodes = [EapolNodeInfo::default(); MAX_NODES];
        for (i, slot) in nodes.iter_mut().enumerate() {
            let offset = 24 + i * NODE_INFO_SIZE;
            *slot = EapolNodeInfo::from_be_bytes(&bytes[offset..offset + NODE_INFO_SIZE])?;
        }
        Some(Self {
            assigned_node_id,
            client_mac,
            connected_nodes,
            max_nodes,
            nodes,
        })
    }
}

/// Decoded payload of a [`WifiPacketType::Data`] packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DataFrame<'a> {
    SecureData(SecureDataHeader, &'a [u8]),
    EapolStart(EapolStart),
    EapolLogoff(EapolLogoff),
}

/// Decodes a [`WifiPacketType::Data`] frame starting at its LLC/SNAP header.
pub(crate) fn decode_data_frame(bytes: &[u8]) -> Option<DataFrame<'_>> {
    let (proto, body) = decode_llc(bytes)?;
    match proto {
        EtherType::SecureData => {
            let (header, payload) = decode_secure_data_body(body)?;
            Some(DataFrame::SecureData(header, payload))
        }
        EtherType::Eapol => {
            if body.len() < 2 {
                return None;
            }
            match read_u16_be(body, 0) {
                EAPOL_START_MAGIC => EapolStart::from_body(body).map(DataFrame::EapolStart),
                EAPOL_LOGOFF_MAGIC => EapolLogoff::from_body(body).map(DataFrame::EapolLogoff),
                _ => None,
            }
        }
    }
}

/// 802.11 Authentication management frame (6 bytes fixed, plus optional
/// 22-byte vendor passphrase hash IE when a non-empty passphrase is supplied).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AuthenticationFrame {
    pub(crate) auth_algorithm: u16,
    pub(crate) auth_seq: u16,
    pub(crate) status_code: u16,
    pub(crate) passphrase_hash: Option<[u8; 20]>,
}

impl AuthenticationFrame {
    pub(crate) fn seq1(passphrase_hash: Option<[u8; 20]>) -> Self {
        Self { auth_algorithm: 0, auth_seq: 1, status_code: 0, passphrase_hash }
    }

    pub(crate) fn seq2() -> Self {
        Self { auth_algorithm: 0, auth_seq: 2, status_code: 0, passphrase_hash: None }
    }

    pub(crate) fn to_bytes(self) -> Vec<u8> {
        let extra = if self.passphrase_hash.is_some() { 22 } else { 0 };
        let mut out = Vec::with_capacity(AUTH_FRAME_SIZE + extra);
        out.extend_from_slice(&self.auth_algorithm.to_le_bytes());
        out.extend_from_slice(&self.auth_seq.to_le_bytes());
        out.extend_from_slice(&self.status_code.to_le_bytes());
        if let Some(hash) = self.passphrase_hash {
            out.push(PASSPHRASE_TAG_ID);
            out.push(PASSPHRASE_TAG_LEN);
            out.extend_from_slice(&hash);
        }
        out
    }

    pub(crate) fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < AUTH_FRAME_SIZE {
            return None;
        }
        let auth_algorithm = read_u16_le(bytes, 0);
        let auth_seq = read_u16_le(bytes, 2);
        let status_code = read_u16_le(bytes, 4);
        let tail = &bytes[AUTH_FRAME_SIZE..];
        let passphrase_hash = if tail.len() >= 22
            && tail[0] == PASSPHRASE_TAG_ID
            && tail[1] == PASSPHRASE_TAG_LEN
        {
            Some(tail[2..22].try_into().ok()?)
        } else {
            None
        };
        Some(Self { auth_algorithm, auth_seq, status_code, passphrase_hash })
    }
}

/// 802.11 Association Response frame (6B fixed header + 10B SSID IE containing
/// uppercase ASCII hex `network_id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AssociationResponseFrame {
    pub(crate) capabilities: u16,
    pub(crate) status_code: u16,
    pub(crate) assoc_id: u16,
    pub(crate) network_id: u32,
}

impl AssociationResponseFrame {
    pub(crate) fn new(assoc_id: u16, network_id: u32) -> Self {
        Self {
            capabilities: DEFAULT_CAPABILITIES,
            status_code: 0,
            assoc_id: assoc_id | 0xC000,
            network_id,
        }
    }

    pub(crate) fn to_bytes(self) -> [u8; ASSOC_RESPONSE_SIZE] {
        let mut out = [0u8; ASSOC_RESPONSE_SIZE];
        out[0..2].copy_from_slice(&self.capabilities.to_le_bytes());
        out[2..4].copy_from_slice(&self.status_code.to_le_bytes());
        out[4..6].copy_from_slice(&self.assoc_id.to_le_bytes());
        out[6] = 0x00; // SSID element ID
        out[7] = 0x08; // SSID length = 8 ASCII hex digits
        out[8..16].copy_from_slice(&encode_network_ssid(self.network_id));
        out
    }

    pub(crate) fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < ASSOC_RESPONSE_SIZE || bytes[6] != 0x00 || bytes[7] != 0x08 {
            return None;
        }
        let capabilities = read_u16_le(bytes, 0);
        let status_code = read_u16_le(bytes, 2);
        let assoc_id = read_u16_le(bytes, 4);
        let ssid_str = std::str::from_utf8(&bytes[8..16]).ok()?;
        let network_id = u32::from_str_radix(ssid_str, 16).ok()?;
        Some(Self { capabilities, status_code, assoc_id, network_id })
    }
}

/// Formats a 32-bit `network_id` as an 8-byte uppercase ASCII hex SSID.
pub(crate) fn encode_network_ssid(network_id: u32) -> [u8; 8] {
    let hex = format!("{network_id:08X}");
    hex.as_bytes().try_into().unwrap()
}

/// Entry inside a host `NodeMap` broadcast mapping MAC addresses to network node IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NodeMapEntry {
    pub(crate) mac: Mac,
    pub(crate) node_id: u16,
}

/// Serializes `[num_entries: u64_le]` followed by `[mac: [u8; 6], node_id: u16_le]` records.
pub(crate) fn encode_node_map(entries: &[NodeMapEntry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + entries.len() * 8);
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    for entry in entries {
        out.extend_from_slice(&entry.mac);
        out.extend_from_slice(&entry.node_id.to_le_bytes());
    }
    out
}

/// Decodes a host `NodeMap` payload (supporting both 64-bit and 32-bit `size_t` counts),
/// capping entries at [`MAX_NODES`].
pub(crate) fn decode_node_map(bytes: &[u8]) -> Option<Vec<NodeMapEntry>> {
    let (count, header_len) = if bytes.len() >= 8 && bytes.len() % 8 == 0 {
        let count = usize::try_from(u64::from_le_bytes(bytes[0..8].try_into().ok()?)).ok()?;
        (count, 8)
    } else if bytes.len() >= 4 && bytes.len() % 8 == 4 {
        let count = usize::try_from(u32::from_le_bytes(bytes[0..4].try_into().ok()?)).ok()?;
        (count, 4)
    } else {
        return None;
    };
    if count > MAX_NODES || bytes.len() != header_len + count * 8 {
        return None;
    }
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let base = header_len + i * 8;
        let mac: Mac = bytes[base..base + 6].try_into().ok()?;
        let node_id = read_u16_le(bytes, base + 6);
        entries.push(NodeMapEntry { mac, node_id });
    }
    Some(entries)
}

/// Computes the 16-byte AES-CTR IV used by Azahar/3DS `nwm::UDS` for beacon node tags.
pub(crate) fn beacon_crypto_ctr(network: &[u8]) -> Option<[u8; 16]> {
    if network.len() < 0x1C {
        return None;
    }
    let wlan_comm_id = u32::from_be_bytes(network[0x10..0x14].try_into().ok()?);
    let network_id = u32::from_be_bytes(network[0x18..0x1C].try_into().ok()?);
    let mut ctr = [0u8; 16];
    ctr[0..6].copy_from_slice(&network[0..6]);
    ctr[6..10].copy_from_slice(&wlan_comm_id.to_le_bytes());
    ctr[10] = network[0x14];
    ctr[12..16].copy_from_slice(&network_id.to_le_bytes());
    Some(ctr)
}

/// Encrypts or decrypts UDS beacon node tag payload using Azahar's all-zero AES-128-CTR key.
pub(crate) fn crypt_beacon_data(network: &[u8], data: &mut [u8]) {
    if let Some(ctr) = beacon_crypto_ctr(network) {
        aes128_ctr_apply(&[0u8; 16], &ctr, data);
    }
}

/// Applies AES-128-CTR keystream XOR in-place (NIST SP 800-38A big-endian counter increment).
pub(crate) fn aes128_ctr_apply(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    let mut counter = *iv;
    for chunk in data.chunks_mut(16) {
        let keystream = aes128_encrypt_block(key, counter);
        for (byte, ks) in chunk.iter_mut().zip(keystream.iter()) {
            *byte ^= *ks;
        }
        for c in counter.iter_mut().rev() {
            *c = c.wrapping_add(1);
            if *c != 0 {
                break;
            }
        }
    }
}

/// FIPS-197 forward-only AES-128 block cipher (used by UDS beacon CTR encryption).
fn aes128_encrypt_block(key: &[u8; 16], input: [u8; 16]) -> [u8; 16] {
    #[rustfmt::skip]
    const SBOX: [u8; 256] = [
        0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
        0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
        0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
        0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
        0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
        0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
        0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
        0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
        0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
        0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
        0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
        0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
        0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
        0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
        0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
        0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
    ];
    const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];
    let xtime = |x: u8| -> u8 { (x << 1) ^ (((x >> 7) & 1) * 0x1b) };

    let mut round_keys = [0u8; 176];
    round_keys[..16].copy_from_slice(key);
    for round in 0..10 {
        let prev = (round * 16)..(round * 16 + 16);
        let next_start = (round + 1) * 16;
        let mut t = [
            SBOX[round_keys[prev.start + 13] as usize] ^ RCON[round],
            SBOX[round_keys[prev.start + 14] as usize],
            SBOX[round_keys[prev.start + 15] as usize],
            SBOX[round_keys[prev.start + 12] as usize],
        ];
        for col in 0..4 {
            let src = prev.start + col * 4;
            let dst = next_start + col * 4;
            for i in 0..4 {
                t[i] ^= round_keys[src + i];
                round_keys[dst + i] = t[i];
            }
        }
    }

    let mut state = input;
    for (s, k) in state.iter_mut().zip(&round_keys[..16]) {
        *s ^= *k;
    }

    for round in 1..=10 {
        for s in &mut state {
            *s = SBOX[*s as usize];
        }
        // ShiftRows (column-major 4x4 state)
        state = [
            state[0], state[5], state[10], state[15],
            state[4], state[9], state[14], state[3],
            state[8], state[13], state[2], state[7],
            state[12], state[1], state[6], state[11],
        ];
        if round < 10 {
            for col in 0..4 {
                let c = col * 4;
                let (a0, a1, a2, a3) = (state[c], state[c + 1], state[c + 2], state[c + 3]);
                let xor_all = a0 ^ a1 ^ a2 ^ a3;
                state[c] ^= xor_all ^ xtime(a0 ^ a1);
                state[c + 1] ^= xor_all ^ xtime(a1 ^ a2);
                state[c + 2] ^= xor_all ^ xtime(a2 ^ a3);
                state[c + 3] ^= xor_all ^ xtime(a3 ^ a0);
            }
        }
        let rk = &round_keys[round * 16..(round + 1) * 16];
        for (s, k) in state.iter_mut().zip(rk) {
            *s ^= *k;
        }
    }
    state
}

/// RFC-1321 MD5 message digest (used in Azahar `BeaconData::md5_hash`).
pub(crate) fn md5_digest(data: &[u8]) -> [u8; 16] {
    #[rustfmt::skip]
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5,  9, 14, 20, 5,  9, 14, 20, 5,  9, 14, 20, 5,  9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    #[rustfmt::skip]
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (0x6745_2301u32, 0xefcd_ab89u32, 0x98ba_dcfeu32, 0x1032_5476u32);
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]).rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

fn read_u16_be(bytes: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u16_le(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_round_trip_and_invalid_type() {
        let pkt = encode_envelope(WifiPacketType::Data, 11, &[1, 2, 3]);
        assert_eq!(pkt, vec![0x01, 11, 1, 2, 3]);
        assert_eq!(
            decode_envelope(&pkt),
            Some((WifiPacketType::Data, 11, &[1u8, 2, 3][..]))
        );
        assert_eq!(decode_envelope(&[0x7F, 11]), None);
        assert_eq!(decode_envelope(&[0x01]), None);
    }

    #[test]
    fn secure_data_packet_byte_layout_matches_azahar() {
        let payload = b"hello world";
        let bytes = encode_secure_data_packet(3, 0x0102, 0xFFFF, 1, payload).unwrap();
        // 8B LLC + 14B SecureDataHeader + 11B payload = 33 bytes
        assert_eq!(bytes.len(), 33);
        assert_eq!(&bytes[0..8], &[0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00, 0x87, 0x6D]);
        // protocol_size = 11 + 14 = 25 (0x0019) BE
        assert_eq!(&bytes[8..10], &[0x00, 0x19]);
        assert_eq!(&bytes[10..12], &[0x00, 0x00]);
        // securedata_size = 11 + 10 = 21 (0x0015) BE
        assert_eq!(&bytes[12..14], &[0x00, 0x15]);
        assert_eq!(bytes[14], 0); // is_management
        assert_eq!(bytes[15], 3); // data_channel
        assert_eq!(&bytes[16..18], &[0x01, 0x02]); // sequence_number BE
        assert_eq!(&bytes[18..20], &[0xFF, 0xFF]); // dest_node_id BE
        assert_eq!(&bytes[20..22], &[0x00, 0x01]); // src_node_id BE
        assert_eq!(&bytes[22..], payload);

        let decoded = decode_data_frame(&bytes);
        let Some(DataFrame::SecureData(header, out_payload)) = decoded else {
            panic!("expected SecureData");
        };
        assert_eq!(header.protocol_size, 25);
        assert_eq!(header.securedata_size, 21);
        assert_eq!(header.data_channel, 3);
        assert_eq!(header.sequence_number, 0x0102);
        assert_eq!(header.dest_node_id, 0xFFFF);
        assert_eq!(header.src_node_id, 1);
        assert_eq!(out_payload, payload);

        // Tampered securedata_size must be rejected.
        let mut corrupt = bytes.clone();
        corrupt[13] = 99;
        assert_eq!(decode_data_frame(&corrupt), None);
    }

    #[test]
    fn eapol_node_info_le_be_conversion_round_trip() {
        let mut le = [0u8; NODE_INFO_SIZE];
        le[0..8].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        le[8..10].copy_from_slice(&('P' as u16).to_le_bytes());
        le[10..12].copy_from_slice(&('i' as u16).to_le_bytes());
        le[0x20..0x22].copy_from_slice(&2u16.to_le_bytes());

        let node = EapolNodeInfo::from_le_slice(&le);
        let be = node.to_be_bytes();
        assert_eq!(&be[0..8], &0x1122_3344_5566_7788u64.to_be_bytes());
        assert_eq!(&be[8..10], &('P' as u16).to_be_bytes());
        assert_eq!(&be[10..12], &('i' as u16).to_be_bytes());
        assert_eq!(&be[0x20..0x22], &2u16.to_be_bytes());

        let back = EapolNodeInfo::from_be_bytes(&be).unwrap();
        assert_eq!(back, node);
        assert_eq!(back.to_le_bytes(), le);
    }

    #[test]
    fn eapol_start_and_logoff_exact_wire_sizes() {
        let mut node = EapolNodeInfo::default();
        node.friend_code_seed = 0xCAFE_BABE;
        node.username[0] = 'K' as u16;
        node.network_node_id = 0;

        let start = EapolStart {
            assoc_id: 0xC002,
            conn_type: EapolConnectionType::Client,
            node,
        };
        let start_pkt = start.encode_packet();
        assert_eq!(start_pkt.len(), LLC_SIZE + EAPOL_START_SIZE);
        assert_eq!(&start_pkt[6..8], &[0x88, 0x8E]);
        assert_eq!(&start_pkt[8..10], &[0x02, 0x01]);
        assert_eq!(decode_data_frame(&start_pkt), Some(DataFrame::EapolStart(start)));

        let mut nodes = [EapolNodeInfo::default(); MAX_NODES];
        nodes[0] = EapolNodeInfo { network_node_id: 1, ..node };
        nodes[1] = EapolNodeInfo { network_node_id: 2, ..node };
        let logoff = EapolLogoff {
            assigned_node_id: 2,
            client_mac: [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC],
            connected_nodes: 2,
            max_nodes: 6,
            nodes,
        };
        let logoff_pkt = logoff.encode_packet();
        assert_eq!(logoff_pkt.len(), LLC_SIZE + EAPOL_LOGOFF_SIZE);
        assert_eq!(&logoff_pkt[8..10], &[0x02, 0x02]);
        assert_eq!(decode_data_frame(&logoff_pkt), Some(DataFrame::EapolLogoff(logoff)));
    }

    #[test]
    fn auth_assoc_and_node_map_byte_layouts() {
        let plain_auth = AuthenticationFrame::seq1(None).to_bytes();
        assert_eq!(plain_auth, vec![0, 0, 1, 0, 0, 0]);
        assert_eq!(
            AuthenticationFrame::from_bytes(&plain_auth),
            Some(AuthenticationFrame::seq1(None))
        );

        let hash = [0xAB; 20];
        let protected_auth = AuthenticationFrame::seq1(Some(hash)).to_bytes();
        assert_eq!(protected_auth.len(), 28);
        assert_eq!(
            AuthenticationFrame::from_bytes(&protected_auth),
            Some(AuthenticationFrame::seq1(Some(hash)))
        );

        let assoc = AssociationResponseFrame::new(2, 0x0A1B_2C3D);
        let assoc_bytes = assoc.to_bytes();
        assert_eq!(assoc_bytes.len(), ASSOC_RESPONSE_SIZE);
        assert_eq!(&assoc_bytes[4..6], &0xC002u16.to_le_bytes());
        assert_eq!(&assoc_bytes[6..16], b"\x00\x080A1B2C3D");
        assert_eq!(AssociationResponseFrame::from_bytes(&assoc_bytes), Some(assoc));

        let map = vec![
            NodeMapEntry { mac: [1, 2, 3, 4, 5, 6], node_id: 1 },
            NodeMapEntry { mac: [7, 8, 9, 10, 11, 12], node_id: 2 },
        ];
        let map_bytes = encode_node_map(&map);
        assert_eq!(map_bytes.len(), 8 + 16);
        assert_eq!(decode_node_map(&map_bytes), Some(map));

        // Oversized node map count rejected.
        let mut bad_map = Vec::new();
        bad_map.extend_from_slice(&(999u64).to_le_bytes());
        assert_eq!(decode_node_map(&bad_map), None);
    }

    #[test]
    fn aes128_ctr_nist_sp800_38a_vector() {
        // FIPS-197 Appendix B single block.
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6,
            0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let pt_block: [u8; 16] = [
            0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d,
            0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37, 0x07, 0x34,
        ];
        let expected_block: [u8; 16] = [
            0x39, 0x25, 0x84, 0x1d, 0x02, 0xdc, 0x09, 0xfb,
            0xdc, 0x11, 0x85, 0x97, 0x19, 0x6a, 0x0b, 0x32,
        ];
        assert_eq!(aes128_encrypt_block(&key, pt_block), expected_block);

        // NIST SP 800-38A F.5.1 CTR-AES128 multi-block vector.
        let iv: [u8; 16] = [
            0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7,
            0xf8, 0xf9, 0xfa, 0xfb, 0xfc, 0xfd, 0xfe, 0xff,
        ];
        let mut buf: Vec<u8> = vec![
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17, 0x2a,
            0xae, 0x2d, 0x8a, 0x57, 0x1e, 0x03, 0xac, 0x9c, 0x9e, 0xb7, 0x6f, 0xac, 0x45, 0xaf, 0x8e, 0x51,
            0x30, 0xc8, 0x1c, 0x46, 0xa3, 0x5c, 0xe4, 0x11, 0xe5, 0xfb, 0xc1, 0x19, 0x1a, 0x0a, 0x52, 0xef,
            0xf6, 0x9f, 0x24, 0x45, 0xdf, 0x4f, 0x9b, 0x17, 0xad, 0x2b, 0x41, 0x7b, 0xe6, 0x6c, 0x37, 0x10,
        ];
        let expected: Vec<u8> = vec![
            0x87, 0x4d, 0x61, 0x91, 0xb6, 0x20, 0xe3, 0x26, 0x1b, 0xef, 0x68, 0x64, 0x99, 0x0d, 0xb6, 0xce,
            0x98, 0x06, 0xf6, 0x6b, 0x79, 0x70, 0xfd, 0xff, 0x86, 0x17, 0x18, 0x7b, 0xb9, 0xff, 0xfd, 0xff,
            0x5a, 0xe4, 0xdf, 0x3e, 0xdb, 0xd5, 0xd3, 0x5e, 0x5b, 0x4f, 0x09, 0x02, 0x0d, 0xb0, 0x3e, 0xab,
            0x1e, 0x03, 0x1d, 0xda, 0x2f, 0xbe, 0x03, 0xd1, 0x79, 0x21, 0x70, 0xa0, 0xf3, 0x00, 0x9c, 0xee,
        ];
        let orig = buf.clone();
        aes128_ctr_apply(&key, &iv, &mut buf);
        assert_eq!(buf, expected);
        aes128_ctr_apply(&key, &iv, &mut buf);
        assert_eq!(buf, orig);
    }

    #[test]
    fn md5_rfc1321_vectors() {
        let hex = |bytes: [u8; 16]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(md5_digest(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(md5_digest(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex(md5_digest(b"message digest")),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
    }

    #[test]
    fn decode_node_map_accepts_32bit_and_64bit_headers() {
        let e1 = NodeMapEntry { mac: [1, 2, 3, 4, 5, 6], node_id: 1 };
        let e2 = NodeMapEntry { mac: [7, 8, 9, 10, 11, 12], node_id: 2 };

        let mut buf64 = Vec::new();
        buf64.extend_from_slice(&2u64.to_le_bytes());
        buf64.extend_from_slice(&e1.mac);
        buf64.extend_from_slice(&e1.node_id.to_le_bytes());
        buf64.extend_from_slice(&e2.mac);
        buf64.extend_from_slice(&e2.node_id.to_le_bytes());
        assert_eq!(decode_node_map(&buf64), Some(vec![e1, e2]));

        let mut buf32 = Vec::new();
        buf32.extend_from_slice(&2u32.to_le_bytes());
        buf32.extend_from_slice(&e1.mac);
        buf32.extend_from_slice(&e1.node_id.to_le_bytes());
        buf32.extend_from_slice(&e2.mac);
        buf32.extend_from_slice(&e2.node_id.to_le_bytes());
        assert_eq!(decode_node_map(&buf32), Some(vec![e1, e2]));
    }
}
