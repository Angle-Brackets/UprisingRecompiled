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

/// Decodes a host `NodeMap` payload, capping entries at [`MAX_NODES`].
pub(crate) fn decode_node_map(bytes: &[u8]) -> Option<Vec<NodeMapEntry>> {
    if bytes.len() < 8 {
        return None;
    }
    let count = u64::from_le_bytes(bytes[0..8].try_into().ok()?) as usize;
    if count > MAX_NODES || bytes.len() != 8 + count * 8 {
        return None;
    }
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let base = 8 + i * 8;
        let mac: Mac = bytes[base..base + 6].try_into().ok()?;
        let node_id = read_u16_le(bytes, base + 6);
        entries.push(NodeMapEntry { mac, node_id });
    }
    Some(entries)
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
}
