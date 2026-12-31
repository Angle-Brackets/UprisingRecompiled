//! nwm::UDS, local wireless. consoles find the networks others put up, join
//! them and pass data through the active room backend using standard 3DS
//! 802.11 UDS packet framing (matching Azahar `nwm_uds`).

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use zakuro_common::result::{Level, Module, ResultCode, Summary};

use crate::kernel::ipc::{CommandBuffer, Descriptor, Header};
use crate::kernel::object::{KObject, ObjectId};
use crate::kernel::sync::ResetType;
use crate::kernel::thread::{nanos_to_ticks, ThreadId, ThreadStatus};
use crate::room::{Mac, BROADCAST};
use crate::services::uds_frame::{
    crypt_beacon_data, decode_data_frame, decode_envelope, decode_node_map, encode_envelope,
    encode_node_map, encode_secure_data_packet, md5_digest, AssociationResponseFrame,
    AuthenticationFrame, DataFrame, EapolConnectionType, EapolLogoff, EapolNodeInfo, EapolStart,
    NodeMapEntry, WifiPacketType, MAX_NODES as FRAME_MAX_NODES,
};
use crate::System;

// what GetConnectionStatus reports the console is
const NOT_CONNECTED: u32 = 3;
const HOST: u32 = 6;
const CONNECTING: u32 = 7;
const CLIENT: u32 = 9;
const SPECTATOR: u32 = 10;
// and why it last changed
const ESTABLISHED: u32 = 1;
const LOST: u32 = 4;

const NETWORK_SIZE: usize = 0x108;
const NODE_SIZE: usize = 0x28;
const MAX_NODES: usize = 16;
const BROADCAST_NODE: u16 = 0xFFFF;
const HOST_NODE: u16 = 1;
const DEFAULT_CHANNEL: u8 = 11;
const APPLICATION_DATA: usize = 0xC8;
/// a host's beacon goes out every 100 time units of 1.024 ms.
const BEACON_NANOS: u64 = 102_400_000;
/// beacons older than this are expired from the scan cache.
const BEACON_EXPIRY_NANOS: u64 = 3_000_000_000;
/// a scan takes about this long on the console.
const SCAN_NANOS: u64 = 300_000_000;
/// joining waits this long for the host.
const JOIN_NANOS: u64 = 5_000_000_000;
const MAX_BINDS: usize = 16;
const MIN_RECEIVE_BUFFER: u32 = 0x5F4;
const MAX_SEND: u32 = 0x5C6;
const MAX_BEACON_FRAME: usize = 0x400;
/// beacons kept between scans, one a host.
const MAX_BEACONS: usize = 15;
const NINTENDO_OUI: [u8; 3] = [0x00, 0x1F, 0x32];
/// the encrypted data of a beacon split between two tags past this.
const FIRST_TAG_DATA: usize = 0xFA;

// Network attributes (network[0x16..0x18], big-endian)
const ATTR_DISABLE_CONNECT_SPECTATORS: u16 = 1 << 0;
const ATTR_DISABLE_CONNECT_CLIENTS: u16 = 1 << 1;
const ATTR_DISABLE_CONNECT_ALL: u16 = 1 << 2;

// Kid Icarus: Uprising wlan_comm_ids across regions (allowed to discover each other).
const KIU_COMM_ID_JPN: u32 = 0x0003_0010;
const KIU_COMM_ID_USA: u32 = 0x0003_0110;
const KIU_COMM_ID_EUR: u32 = 0x0003_0210;

// the results the console gives
const TOO_LARGE: u32 = 1001;
const NOT_AUTHORIZED: u32 = 1002;
const OUT_OF_MEMORY: u32 = 1011;
const NOT_FOUND: u32 = 1018;
const TIMEOUT: u32 = 1022;
const WRONG_STATUS: u32 = 490;

fn result(description: u32, summary: Summary, level: Level) -> u32 {
    ResultCode::new(level, summary, Module::Uds, description).0
}

fn passphrase_hash(network_id: u32, passphrase: &[u8]) -> Option<[u8; 20]> {
    if passphrase.is_empty() {
        return None;
    }
    let mut hasher = Sha1::new();
    hasher.update(network_id.to_be_bytes());
    hasher.update(passphrase);
    Some(hasher.finalize().into())
}

/// a node of a network, its address and how its title describes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Peer {
    node_id: u16,
    mac: Mac,
    node: Vec<u8>,
}

/// what GetConnectionStatus answers.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Status {
    status: u32,
    reason: u32,
    node_id: u16,
    changed: u16,
    nodes: [u16; MAX_NODES],
    total: u8,
    max: u8,
    bitmask: u16,
}

impl Status {
    fn words(&self) -> [u32; 12] {
        let mut bytes = [0u8; 0x30];
        bytes[0..4].copy_from_slice(&self.status.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.reason.to_le_bytes());
        bytes[8..10].copy_from_slice(&self.node_id.to_le_bytes());
        bytes[10..12].copy_from_slice(&self.changed.to_le_bytes());
        for (i, node) in self.nodes.iter().enumerate() {
            bytes[12 + i * 2..14 + i * 2].copy_from_slice(&node.to_le_bytes());
        }
        bytes[0x2C] = self.total;
        bytes[0x2D] = self.max;
        bytes[0x2E..0x30].copy_from_slice(&self.bitmask.to_le_bytes());
        std::array::from_fn(|i| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
    }

    /// the nodes of a network as the status lists them, what changed told
    /// apart from what it had.
    fn take_peers(&mut self, peers: &[Peer]) {
        let before = self.bitmask;
        self.nodes = [0; MAX_NODES];
        self.bitmask = 0;
        for peer in peers.iter().filter(|peer| (1..=MAX_NODES as u16).contains(&peer.node_id)) {
            let index = peer.node_id as usize - 1;
            self.nodes[index] = peer.node_id;
            self.bitmask |= 1 << index;
        }
        self.total = self.bitmask.count_ones() as u8;
        self.changed |= before ^ self.bitmask;
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Bind {
    id: u32,
    channel: u8,
    /// the node it takes data from, any for BROADCAST_NODE.
    from: u16,
    event: ObjectId,
    /// what came, from which node, oldest first.
    queue: VecDeque<(u16, Vec<u8>)>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Beacon {
    mac: Mac,
    channel: u8,
    frame: Vec<u8>,
    received_at: u64,
}

/// a title waiting on ConnectNetwork2 for the host to answer.
#[derive(Debug, Serialize, Deserialize)]
struct Joining {
    thread: ThreadId,
    event: ObjectId,
    until: u64,
    spectator: bool,
}

/// a title waiting on RecvBeaconBroadcastData for the scan window to finish.
#[derive(Debug, Serialize, Deserialize)]
struct Scanning {
    thread: ThreadId,
    event: ObjectId,
    cancel_event: Option<ObjectId>,
    until: u64,
    pointer: u32,
    size: u32,
    wanted: Mac,
    channel_mask: u16,
    comm_id: u32,
    id8: u8,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct UdsState {
    initialized: bool,
    status_event: Option<ObjectId>,
    /// the console's own node, as its title describes it.
    node: Vec<u8>,
    status: Status,
    /// the network hosted or joined, the host's address, and the
    /// passphrase a host takes.
    network: Vec<u8>,
    host: Option<Mac>,
    passphrase: Vec<u8>,
    /// the nodes in it, the host first.
    peers: Vec<Peer>,
    /// spectators connected to a hosted network.
    spectators: Vec<Mac>,
    /// peers that passed `Authentication` SEQ1 on the active hosted network.
    #[serde(default)]
    authenticated_peers: Vec<Mac>,
    /// latest MAC-to-node-id table received via `NodeMap`.
    #[serde(default)]
    node_map: Vec<(Mac, u16)>,
    #[serde(default)]
    tx_sequence: u16,
    binds: Vec<Bind>,
    beacons: VecDeque<Beacon>,
    next_beacon: Option<u64>,
    joining: Option<Joining>,
    scanning: Option<Scanning>,
}

impl UdsState {
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    fn network_id(&self) -> u32 {
        self.network.get(0x18..0x1C).map_or(0, |id| u32::from_be_bytes(id.try_into().unwrap()))
    }

    fn channel(&self) -> u8 {
        self.network.get(6).copied().filter(|&ch| ch != 0).unwrap_or(DEFAULT_CHANNEL)
    }

    fn connected(&self) -> bool {
        matches!(self.status.status, HOST | CLIENT | SPECTATOR)
    }
}

pub fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    // with no room wireless is off, the way the offline answer has it,
    // unless a title already started on it in one
    if !system.services.uds.initialized && system.room.as_ref().is_none_or(|room| !room.open()) {
        return false;
    }
    let command = header.command_id();
    let word = |system: &mut System, index: u32| buffer.get(&mut system.memory, index);
    match command {
        // Initialize(size, node, block) / InitializeWithVersion(size, node,
        // version, block)
        0x0001 | 0x001B => {
            let node: Vec<u8> = (2..12).flat_map(|i| word(system, i).to_le_bytes()).collect();
            let event = initialize(system, node);
            let handle = system.kernel.handles.create(&mut system.kernel.objects, event, "UDS status event");
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, Descriptor::handles(1));
            buffer.set(&mut system.memory, 3, handle);
            return true;
        }
        // Scrap / Finalize
        0x0002 | 0x0003 => {
            log::info!("uds: shutdown (cmd 0x{command:04X})");
            leave_with_reason(system, 0);
            cancel_scan(system);
            clear_binds(system);
            signal_status(system);
            if let Some(event) = system.services.uds.status_event.take() {
                system.kernel.objects.release(event);
            }
            let uds = &mut system.services.uds;
            uds.initialized = false;
            uds.beacons.clear();
            uds.status = Status { status: NOT_CONNECTED, ..Status::default() };
            buffer.reply(&mut system.memory, command, &[]);
            return true;
        }
        _ => {}
    }
    if !system.services.uds.initialized {
        reply_result(system, buffer, command, result(WRONG_STATUS, Summary::InvalidState, Level::Status));
        return true;
    }
    match command {
        // CreateNetwork2(passphrase size, network, passphrase)
        0x001D => {
            let pointer = word(system, 3);
            let network = read(system, pointer, NETWORK_SIZE);
            let size = word(system, 1).min(0xFF) as usize;
            let pointer = word(system, 5);
            let passphrase = read(system, pointer, size);
            let code = host(system, network, passphrase);
            reply_result(system, buffer, command, code);
        }
        // DestroyNetwork
        0x0008 => {
            if system.services.uds.status.status != HOST {
                reply_result(system, buffer, command, result(WRONG_STATUS, Summary::InvalidState, Level::Status));
                return true;
            }
            log::info!("uds: destroying network {:08X}", system.services.uds.network_id());
            leave_with_reason(system, 0);
            clear_binds(system);
            signal_status(system);
            reply_result(system, buffer, command, 0);
        }
        // DisconnectNetwork, which a host may not
        0x000A => {
            if system.services.uds.status.status == HOST {
                reply_result(system, buffer, command, result(WRONG_STATUS, Summary::InvalidState, Level::Status));
                return true;
            }
            log::info!("uds: disconnecting from network {:08X}", system.services.uds.network_id());
            leave_with_reason(system, 0);
            clear_binds(system);
            signal_status(system);
            reply_result(system, buffer, command, 0);
        }
        // EjectClient(node)
        0x0005 => {
            let node_id = word(system, 1) as u16;
            if node_id == HOST_NODE {
                reply_result(system, buffer, command, result(NOT_AUTHORIZED, Summary::WrongArgument, Level::Usage));
                return true;
            }
            if system.services.uds.status.status != HOST {
                reply_result(system, buffer, command, result(NOT_AUTHORIZED, Summary::InvalidState, Level::Usage));
                return true;
            }
            let channel = system.services.uds.channel();
            if node_id == BROADCAST_NODE {
                let targets: Vec<Mac> = system
                    .services
                    .uds
                    .peers
                    .iter()
                    .filter(|peer| peer.node_id != HOST_NODE)
                    .map(|peer| peer.mac)
                    .collect();
                for mac in targets {
                    send_frame(system, mac, WifiPacketType::Deauthentication, channel, &[]);
                    drop_peer(system, mac);
                }
            } else if let Some(peer) = system
                .services
                .uds
                .peers
                .iter()
                .find(|peer| peer.node_id == node_id)
                .cloned()
            {
                send_frame(system, peer.mac, WifiPacketType::Deauthentication, channel, &[]);
                drop_peer(system, peer.mac);
            }
            reply_result(system, buffer, command, 0);
        }
        // UpdateNetworkAttribute(bits, set)
        0x0007 => {
            let (bits, set) = (word(system, 1) as u16, word(system, 2) & 0xFF != 0);
            let uds = &mut system.services.uds;
            if uds.status.status == HOST && uds.network.len() == NETWORK_SIZE {
                let mut attributes = u16::from_be_bytes([uds.network[0x16], uds.network[0x17]]);
                if set {
                    attributes |= bits;
                } else {
                    attributes &= !bits;
                }
                uds.network[0x16..0x18].copy_from_slice(&attributes.to_be_bytes());
            }
            reply_result(system, buffer, command, 0);
        }
        // GetConnectionStatus, the changes it reports told only once
        0x000B => {
            let status = system.services.uds.status;
            system.services.uds.status.changed = 0;
            buffer.reply(&mut system.memory, command, &status.words());
        }
        // two values no title acts on
        0x000C => buffer.reply(&mut system.memory, command, &[0, 0]),
        // GetNodeInformation(node)
        0x000D => {
            let node_id = word(system, 1) as u16;
            match system.services.uds.peers.iter().find(|peer| peer.node_id == node_id) {
                Some(peer) => {
                    let node = node_bytes(peer);
                    let words: Vec<u32> = node.chunks(4).map(|word| u32::from_le_bytes(word.try_into().unwrap())).collect();
                    buffer.reply(&mut system.memory, command, &words);
                }
                None => reply_result(system, buffer, command, result(NOT_FOUND, Summary::WrongArgument, Level::Usage)),
            }
        }
        // RecvBeaconBroadcastData / StartScan(size, scan input, comm id, id8, event, buffer)
        0x000F => {
            let size = word(system, 1);
            if size < 0xC {
                reply_result(system, buffer, command, result(TOO_LARGE, Summary::WrongArgument, Level::Usage));
                return true;
            }
            if system.services.uds.scanning.is_some()
                || system.services.uds.status.status == HOST
                || system.services.uds.joining.is_some()
            {
                reply_result(system, buffer, command, result(WRONG_STATUS, Summary::InvalidState, Level::Status));
                return true;
            }
            let channel_mask = (word(system, 3) & 0xFFFF) as u16;
            let mac: Vec<u8> = [4, 5].iter().flat_map(|&i| word(system, i).to_le_bytes()).take(6).collect();
            let wanted: Mac = mac.try_into().unwrap();
            let comm_id = word(system, 15);
            let id8 = (word(system, 16) & 0xFF) as u8;
            let cancel_handle = word(system, 18);
            let pointer = word(system, 20);
            start_scan(system, buffer, pointer, size, wanted, channel_mask, comm_id, id8, cancel_handle);
        }
        // SetApplicationData(size, data)
        0x0010 => {
            if system.services.uds.status.status != HOST {
                reply_result(system, buffer, command, result(WRONG_STATUS, Summary::InvalidState, Level::Status));
                return true;
            }
            let size = word(system, 1) as usize;
            if size > APPLICATION_DATA {
                reply_result(system, buffer, command, result(TOO_LARGE, Summary::WrongArgument, Level::Usage));
                return true;
            }
            let pointer = word(system, 3);
            let data = read(system, pointer, size);
            let now = system.cpu.cycles;
            let beacon_frame = {
                let uds = &mut system.services.uds;
                if uds.network.len() == NETWORK_SIZE {
                    uds.network[0x3F] = size as u8;
                    uds.network[0x40..0x40 + size].copy_from_slice(&data);
                    uds.network[0x40 + size..0x40 + APPLICATION_DATA].fill(0);
                    uds.next_beacon = Some(now.saturating_add(nanos_to_ticks(BEACON_NANOS)));
                    Some((uds.channel(), beacon(&uds.network, &uds.peers)))
                } else {
                    None
                }
            };
            if let Some((channel, frame)) = beacon_frame {
                send_frame(system, BROADCAST, WifiPacketType::Beacon, channel, &frame);
            }
            reply_result(system, buffer, command, 0);
        }
        // GetApplicationData(size), into the title's static buffer
        0x0011 => {
            let room = word(system, 1) as usize;
            let uds = &system.services.uds;
            if !uds.connected() {
                reply_result(system, buffer, command, result(WRONG_STATUS, Summary::InvalidState, Level::Status));
                return true;
            }
            let size = uds.network.get(0x3F).map_or(0, |&size| size as usize).min(APPLICATION_DATA);
            if room < size {
                reply_result(system, buffer, command, result(TOO_LARGE, Summary::WrongArgument, Level::Usage));
                return true;
            }
            if size == 0 {
                reply_static(system, buffer, command, &[0], &[], 0);
                return true;
            }
            let Some(data) = uds.network.get(0x40..0x40 + size).map(|slice| slice.to_vec()) else {
                reply_result(system, buffer, command, result(WRONG_STATUS, Summary::InvalidState, Level::Status));
                return true;
            };
            let destination = reply_static(system, buffer, command, &[size as u32], &data, data.len());
            log::debug!("uds: the application data went to 0x{destination:08X}");
        }
        // Bind(bind id, receive buffer size, data channel, node)
        0x0012 => {
            let (id, size, channel, from) = (word(system, 1), word(system, 2), word(system, 3) as u8, word(system, 4) as u16);
            let replacing = system.services.uds.binds.iter().any(|bind| bind.id == id);
            let code = if id == 0 || channel == 0 {
                Some(result(NOT_AUTHORIZED, Summary::WrongArgument, Level::Usage))
            } else if !replacing && system.services.uds.binds.len() >= MAX_BINDS {
                Some(result(OUT_OF_MEMORY, Summary::OutOfResource, Level::Status))
            } else if size < MIN_RECEIVE_BUFFER {
                Some(result(TOO_LARGE, Summary::WrongArgument, Level::Usage))
            } else {
                None
            };
            if let Some(code) = code {
                reply_result(system, buffer, command, code);
                return true;
            }
            if let Some(index) = system.services.uds.binds.iter().position(|bind| bind.id == id) {
                let old = system.services.uds.binds.remove(index);
                system.kernel.signal_event(old.event);
                system.kernel.objects.release(old.event);
            }
            let event = system.kernel.objects.insert(KObject::Event(crate::kernel::sync::Event::new(ResetType::OneShot, "UDS bind")));
            // the service keeps it for the bind's life
            system.kernel.objects.add_ref(event);
            system.services.uds.binds.push(Bind { id, channel, from, event, queue: VecDeque::new() });
            let handle = system.kernel.handles.create(&mut system.kernel.objects, event, "UDS bind event");
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, Descriptor::handles(1));
            buffer.set(&mut system.memory, 3, handle);
        }
        // Unbind(bind id)
        0x0013 => {
            let id = word(system, 1);
            if id == 0 {
                reply_result(system, buffer, command, result(NOT_AUTHORIZED, Summary::WrongArgument, Level::Usage));
                return true;
            }
            if let Some(index) = system.services.uds.binds.iter().position(|bind| bind.id == id) {
                let bind = system.services.uds.binds.remove(index);
                system.kernel.signal_event(bind.event);
                system.kernel.objects.release(bind.event);
            }
            buffer.reply(&mut system.memory, command, &[id, 0, 0, 0]);
        }
        // PullPacket(bind id, buffer words, buffer size)
        0x0014 => {
            let (id, words, most) = (word(system, 1), word(system, 2), word(system, 3));
            let room = (words.min(0x172) << 2) as usize;
            let tls = system.kernel.current().map_or(0, |thread| thread.tls);
            let (_, capacity) = buffer.static_buffer(&mut system.memory, tls, 0);
            let effective_max = (most as usize).min(room).min(capacity as usize);
            let uds = &mut system.services.uds;
            let Some(bind) = uds.binds.iter_mut().find(|bind| bind.id == id).filter(|_| matches!(uds.status.status, HOST | CLIENT | SPECTATOR)) else {
                reply_result(system, buffer, command, result(NOT_AUTHORIZED, Summary::InvalidState, Level::Status));
                return true;
            };
            match bind.queue.front() {
                Some((_, payload)) if payload.len() > effective_max => {
                    reply_result(system, buffer, command, result(TOO_LARGE, Summary::WrongArgument, Level::Usage));
                }
                Some(_) => {
                    let (from, payload) = bind.queue.pop_front().unwrap();
                    let more = !bind.queue.is_empty();
                    let event = bind.event;
                    reply_static(system, buffer, command, &[payload.len() as u32, from as u32], &payload, payload.len());
                    if more {
                        system.kernel.signal_event(event);
                    }
                }
                None => {
                    reply_static(system, buffer, command, &[0, 0], &[], 0);
                }
            }
        }
        // SendTo(?, node, data channel, buffer words, size, flags, data)
        0x0017 => {
            let (to, channel, size, flags) = (word(system, 2) as u16, word(system, 3) as u8, word(system, 5), word(system, 6) as u8);
            let pointer = word(system, 8);
            let code = send_to(system, to, channel, size, flags, pointer);
            reply_result(system, buffer, command, code);
        }
        // GetChannel
        0x001A => {
            let uds = &system.services.uds;
            let channel = if uds.connected() { uds.network.get(6).copied().filter(|&c| c != 0).unwrap_or(DEFAULT_CHANNEL) } else { 0 };
            buffer.reply(&mut system.memory, command, &[channel as u32]);
        }
        // ConnectNetwork2(type, passphrase size, network, passphrase), which
        // returns once the host answers
        0x001E => {
            let spectator = word(system, 1) & 0xFF == 2;
            let size = word(system, 2).min(0xFF) as usize;
            let pointer = word(system, 4);
            let network = read(system, pointer, NETWORK_SIZE);
            let pointer = word(system, 6);
            let passphrase = read(system, pointer, size);
            join(system, buffer, network, passphrase, spectator);
        }
        // GetNodeInformationList(network, tag 0, tag 1), the nodes a
        // beacon lists, into the title's static buffer
        0x001F => {
            let pointer = word(system, 2);
            let network = read(system, pointer, NETWORK_SIZE);
            let tag = |system: &mut System, descriptor: u32, pointer: u32| {
                let size = match Descriptor::parse(descriptor) {
                    Descriptor::StaticBuffer { size, .. } => size as usize,
                    _ => 0,
                };
                read(system, pointer, size.min(0x100))
            };
            let (descriptor, pointer) = (word(system, 3), word(system, 4));
            let first = tag(system, descriptor, pointer);
            let (descriptor, pointer) = (word(system, 5), word(system, 6));
            let second = tag(system, descriptor, pointer);
            let nodes = beacon_nodes(&network, &first, &second);
            reply_static(system, buffer, command, &[], &nodes, nodes.len());
        }
        // the rest take settings no console here needs, SetMaxSendDelay,
        // Flush, SetProbeResponseParam, ScanOnConnection and those unnamed
        0x0006 | 0x0015 | 0x0016 | 0x0018 | 0x0019 | 0x001C | 0x0020 | 0x0021 | 0x0022 => {
            reply_result(system, buffer, command, 0);
        }
        0x0023 => buffer.reply(&mut system.memory, command, &[0]),
        _ => return false,
    }
    true
}

fn reply_result(system: &mut System, buffer: &CommandBuffer, command: u16, code: u32) {
    if code == 0 {
        buffer.reply(&mut system.memory, command, &[]);
    } else {
        buffer.reply_error(&mut system.memory, command, code);
    }
}

/// replies with words and bytes in the title's first static buffer, as many
/// as length, zeroes past them. where the bytes went comes back.
fn reply_static(system: &mut System, buffer: &CommandBuffer, command: u16, words: &[u32], bytes: &[u8], length: usize) -> u32 {
    let tls = system.kernel.current().map_or(0, |thread| thread.tls);
    let (destination, capacity) = buffer.static_buffer(&mut system.memory, tls, 0);
    let length = length.min(capacity as usize);
    let mut out = vec![0u8; length];
    let copied = bytes.len().min(length);
    out[..copied].copy_from_slice(&bytes[..copied]);
    system.memory.write_bytes(destination, &out);
    let normal = words.len() as u32 + 1;
    buffer.set(&mut system.memory, 0, Header::new(command, normal, 2).0);
    buffer.set(&mut system.memory, 1, 0);
    for (i, &value) in words.iter().enumerate() {
        buffer.set(&mut system.memory, 2 + i as u32, value);
    }
    buffer.set(&mut system.memory, normal + 1, Descriptor::static_buffer(length as u32, 0));
    buffer.set(&mut system.memory, normal + 2, destination);
    destination
}

fn read(system: &mut System, pointer: u32, size: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; size];
    system.memory.read_bytes(pointer, &mut bytes);
    bytes
}

/// the console's own node, with the id it has in the network.
fn node_bytes(peer: &Peer) -> Vec<u8> {
    let mut node = peer.node.clone();
    node.resize(NODE_SIZE, 0);
    node[0x20..0x22].copy_from_slice(&peer.node_id.to_le_bytes());
    node
}

fn signal_status(system: &mut System) {
    if let Some(event) = system.services.uds.status_event {
        system.kernel.signal_event(event);
    }
}

fn send_frame(system: &System, to: Mac, packet_type: WifiPacketType, channel: u8, payload: &[u8]) {
    let Some(room) = &system.room else { return };
    room.send(to, encode_envelope(packet_type, channel, payload));
}

fn thread_waiting_on(system: &System, thread_id: ThreadId, event: ObjectId) -> bool {
    system.kernel.threads.get(thread_id as usize).is_some_and(|thread| {
        thread.status == ThreadStatus::WaitSync && thread.wait_objects.contains(&event)
    })
}

fn clear_binds(system: &mut System) {
    let binds = std::mem::take(&mut system.services.uds.binds);
    for bind in binds {
        system.kernel.signal_event(bind.event);
        system.kernel.objects.release(bind.event);
    }
}

fn cancel_scan(system: &mut System) {
    if let Some(scanning) = system.services.uds.scanning.take() {
        if thread_waiting_on(system, scanning.thread, scanning.event) {
            let tls = system.kernel.thread(scanning.thread).tls;
            reply_result(
                system,
                &CommandBuffer::new(tls),
                0x000F,
                result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
            );
        }
        system.kernel.signal_event(scanning.event);
        system.kernel.objects.release(scanning.event);
        if let Some(cancel_event) = scanning.cancel_event {
            system.kernel.objects.release(cancel_event);
        }
    }
}

fn consume_cancel_event(system: &mut System, cancel_event: ObjectId) -> bool {
    if let Some(KObject::Event(event)) = system.kernel.objects.get_mut(cancel_event) {
        if event.signaled {
            if event.reset_type == ResetType::OneShot {
                event.signaled = false;
            }
            return true;
        }
    }
    false
}

fn random_network_id(cycles: u64) -> u32 {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(cycles);
    hasher.write_u64(seq);
    let id = hasher.finish() as u32;
    if id == 0 { 1 } else { id }
}

/// starts the service, or starts it over, with the title's node.
fn initialize(system: &mut System, node: Vec<u8>) -> ObjectId {
    leave(system);
    cancel_scan(system);
    clear_binds(system);
    let event = match system.services.uds.status_event {
        Some(event) => {
            system.kernel.clear_event(event);
            event
        }
        None => {
            let event = system.kernel.objects.insert(KObject::Event(crate::kernel::sync::Event::new(ResetType::OneShot, "UDS status")));
            // signalled whenever the status changes, kept whatever the
            // title does with its handle
            system.kernel.objects.add_ref(event);
            event
        }
    };
    let uds = &mut system.services.uds;
    uds.status_event = Some(event);
    uds.node = node;
    uds.initialized = true;
    uds.status = Status { status: NOT_CONNECTED, ..Status::default() };
    uds.beacons.clear();
    event
}

/// puts a network up, the console its host and first node.
fn host(system: &mut System, mut network: Vec<u8>, passphrase: Vec<u8>) -> u32 {
    if system.services.uds.status.status != NOT_CONNECTED || system.services.uds.joining.is_some() {
        return result(WRONG_STATUS, Summary::InvalidState, Level::Status);
    }
    let Some(mac) = system.room.as_ref().filter(|room| room.open()).map(|room| room.mac()) else {
        return result(NOT_AUTHORIZED, Summary::InvalidState, Level::Status);
    };
    cancel_scan(system);
    let max = network[0x1D].clamp(2, MAX_NODES as u8);
    network[0..6].copy_from_slice(&mac);
    if network[6] == 0 {
        network[6] = DEFAULT_CHANNEL;
    }
    network[0x0C..0x0F].copy_from_slice(&NINTENDO_OUI);
    network[0x0F] = 21;
    let tick = system.cpu.cycles;
    if network[0x18..0x1C] == [0; 4] {
        let id = random_network_id(tick);
        network[0x18..0x1C].copy_from_slice(&id.to_be_bytes());
    }
    network[0x1C] = 1;
    network[0x1D] = max;
    network[0x3F] = network[0x3F].min(APPLICATION_DATA as u8);
    let uds = &mut system.services.uds;
    let me = Peer { node_id: HOST_NODE, mac, node: uds.node.clone() };
    uds.peers = vec![me];
    uds.spectators.clear();
    uds.authenticated_peers.clear();
    uds.node_map.clear();
    uds.tx_sequence = 0;
    uds.network = network;
    uds.passphrase = passphrase;
    uds.host = Some(mac);
    uds.status = Status { status: HOST, reason: ESTABLISHED, node_id: HOST_NODE, max, ..Status::default() };
    let peers = uds.peers.clone();
    uds.status.take_peers(&peers);
    uds.next_beacon = Some(tick);
    log::debug!("uds: hosting network {:08X} for up to {max}", uds.network_id());
    signal_status(system);
    0
}

/// asks the host of a network to take the console in, the title waiting
/// until it answers or JOIN_NANOS go by.
fn join(system: &mut System, buffer: &CommandBuffer, network: Vec<u8>, passphrase: Vec<u8>, spectator: bool) {
    if system.services.uds.status.status != NOT_CONNECTED || system.services.uds.joining.is_some() {
        reply_result(system, buffer, 0x001E, result(WRONG_STATUS, Summary::InvalidState, Level::Status));
        return;
    }
    if system.room.as_ref().is_none_or(|room| !room.open()) {
        reply_result(system, buffer, 0x001E, zakuro_common::result::errors::UDS_WIRELESS_OFF.0);
        return;
    }
    let Some(thread) = system.kernel.current_thread else {
        reply_result(system, buffer, 0x001E, result(NOT_AUTHORIZED, Summary::InvalidState, Level::Status));
        return;
    };
    cancel_scan(system);
    let host: Mac = network[0..6].try_into().unwrap();
    let network_id = u32::from_be_bytes(network[0x18..0x1C].try_into().unwrap());
    let channel = if network[6] == 0 { DEFAULT_CHANNEL } else { network[6] };
    let auth = AuthenticationFrame::seq1(passphrase_hash(network_id, &passphrase)).to_bytes();
    send_frame(system, host, WifiPacketType::Authentication, channel, &auth);
    let event = system.kernel.objects.insert(KObject::Event(crate::kernel::sync::Event::new(ResetType::OneShot, "UDS join")));
    system.kernel.objects.add_ref(event);
    let tick = system.cpu.cycles;
    let wait = nanos_to_ticks(JOIN_NANOS);
    // Pass `None` as the kernel wait timeout so `uds::tick` is the sole
    // authority resolving `uds.joining` and writing the IPC reply.
    system.kernel.begin_wait(vec![event], false, None, tick);
    let uds = &mut system.services.uds;
    uds.node_map.clear();
    uds.tx_sequence = 0;
    uds.network = network;
    uds.host = Some(host);
    uds.status.status = CONNECTING;
    uds.joining = Some(Joining { thread, event, until: tick.saturating_add(wait), spectator });
    log::info!("uds: joining network {network_id:08X} of {}", mac_text(&host));
}

/// Synchronises `SharedPage[0x60..0x66]` with the active room's MAC while
/// connected, or restores the console's deterministic MAC when offline.
pub fn sync_shared_page_mac(system: &mut System) {
    let mac = system
        .room
        .as_ref()
        .filter(|room| room.open())
        .map(|room| room.mac())
        .unwrap_or_else(|| crate::services::cfg::console_mac(system.config.console_id));
    crate::memory::config::set_mac_address(system.memory.phys.shared_page_mut(), mac);
}

/// leaves the network the console is in, or ends the one it hosts, before the
/// frontend drops the room connection.
pub fn disconnect_room(system: &mut System) {
    if system.services.uds.initialized
        && (system.services.uds.status.status != NOT_CONNECTED || system.services.uds.joining.is_some())
    {
        leave_with_reason(system, LOST);
    }
    cancel_scan(system);
    let mac = crate::services::cfg::console_mac(system.config.console_id);
    crate::memory::config::set_mac_address(system.memory.phys.shared_page_mut(), mac);
}

/// cleans up any stale wireless session restored from a saved state without
/// touching the live room.
pub(crate) fn end_after_load(system: &mut System) {
    if let Some(room) = &system.room {
        let _ = room.receive();
    }
    sync_shared_page_mac(system);
    if !system.services.uds.initialized {
        return;
    }
    system.services.uds.beacons.clear();
    if system.services.uds.status.status != NOT_CONNECTED || system.services.uds.joining.is_some() {
        end_with_join_reply(
            system,
            NOT_CONNECTED,
            LOST,
            result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
        );
    }
    cancel_scan(system);
}

/// leaves the network the console is in, or ends the one it hosts.
fn leave(system: &mut System) {
    let reason = system.services.uds.status.reason;
    leave_with_reason(system, reason);
}

fn leave_with_reason(system: &mut System, reason: u32) {
    let uds = &system.services.uds;
    let channel = uds.channel();
    match uds.status.status {
        HOST => {
            let mut targets: Vec<Mac> = uds
                .peers
                .iter()
                .filter(|peer| peer.node_id != HOST_NODE)
                .map(|peer| peer.mac)
                .collect();
            for &mac in &uds.spectators {
                if !targets.contains(&mac) {
                    targets.push(mac);
                }
            }
            for mac in targets {
                send_frame(system, mac, WifiPacketType::Deauthentication, channel, &[]);
            }
            log::debug!("uds: the network is down");
        }
        CLIENT | SPECTATOR | CONNECTING => {
            if let Some(host) = uds.host {
                send_frame(system, host, WifiPacketType::Deauthentication, channel, &[]);
            }
        }
        _ => {}
    }
    end_with_join_reply(
        system,
        NOT_CONNECTED,
        reason,
        result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
    );
}

/// out of the network, the reason given, and the title told.
fn end(system: &mut System, status: u32, reason: u32) {
    end_with_join_reply(
        system,
        status,
        reason,
        result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
    );
}

fn end_with_join_reply(system: &mut System, status: u32, reason: u32, join_code: u32) {
    cancel_scan(system);
    let was = system.services.uds.status.status;
    if let Some(joining) = system.services.uds.joining.take() {
        if thread_waiting_on(system, joining.thread, joining.event) {
            let tls = system.kernel.thread(joining.thread).tls;
            reply_result(system, &CommandBuffer::new(tls), 0x001E, join_code);
        }
        system.kernel.signal_event(joining.event);
        system.kernel.objects.release(joining.event);
    }
    let bind_events: Vec<ObjectId> = {
        let uds = &mut system.services.uds;
        uds.peers.clear();
        uds.spectators.clear();
    uds.authenticated_peers.clear();
        uds.node_map.clear();
        uds.tx_sequence = 0;
        uds.network.clear();
        uds.host = None;
        uds.next_beacon = None;
        uds.passphrase.clear();
        let mut events = Vec::with_capacity(uds.binds.len());
        for bind in &mut uds.binds {
            bind.queue.clear();
            events.push(bind.event);
        }
        let node_id = uds.status.node_id;
        uds.status = Status { status, reason, node_id, ..Status::default() };
        events
    };
    for event in bind_events {
        system.kernel.signal_event(event);
    }
    if was != status {
        signal_status(system);
    }
}

/// a node leaves the network the console hosts.
fn drop_peer(system: &mut System, mac: Mac) {
    let uds = &mut system.services.uds;
    uds.spectators.retain(|&spectator| spectator != mac);
    uds.authenticated_peers.retain(|&peer_mac| peer_mac != mac);
    let removed_node_id = uds
        .peers
        .iter()
        .find(|peer| peer.mac == mac && peer.node_id != HOST_NODE)
        .map(|peer| peer.node_id);
    let Some(removed_node_id) = removed_node_id else {
        return;
    };
    uds.peers.retain(|peer| peer.mac != mac || peer.node_id == HOST_NODE);
    let peers = uds.peers.clone();
    uds.status.take_peers(&peers);
    let total = uds.status.total;
    if let Some(count) = uds.network.get_mut(0x1C) {
        *count = total;
    }
    tell_peers(system, None, removed_node_id, mac);
    signal_status(system);
}

/// Broadcasts `NodeMap` followed by `EAPoL_Logoff` to connected peers and spectators
/// (or to `only_target` when unicast-refreshing an already-joined peer).
fn tell_peers(system: &mut System, exclude: Option<Mac>, assigned_node_id: u16, client_mac: Mac) {
    tell_peers_scoped(system, None, exclude, assigned_node_id, client_mac);
}

fn tell_peers_scoped(
    system: &mut System,
    only_target: Option<Mac>,
    exclude: Option<Mac>,
    assigned_node_id: u16,
    client_mac: Mac,
) {
    let uds = &system.services.uds;
    let peers = uds.peers.clone();
    let total = uds.status.total;
    let max = uds.status.max;
    let channel = uds.channel();
    let targets: Vec<Mac> = if let Some(target) = only_target {
        vec![target]
    } else {
        let mut list: Vec<Mac> = peers
            .iter()
            .filter(|peer| peer.node_id != HOST_NODE && exclude != Some(peer.mac))
            .map(|peer| peer.mac)
            .collect();
        for &mac in &uds.spectators {
            if exclude != Some(mac) && !list.contains(&mac) {
                list.push(mac);
            }
        }
        list
    };
    if targets.is_empty() {
        return;
    }

    let map_entries: Vec<NodeMapEntry> = peers
        .iter()
        .map(|peer| NodeMapEntry { mac: peer.mac, node_id: peer.node_id })
        .collect();
    let map_bytes = encode_node_map(&map_entries);

    let mut nodes = [EapolNodeInfo::default(); FRAME_MAX_NODES];
    for peer in &peers {
        if (1..=FRAME_MAX_NODES as u16).contains(&peer.node_id) {
            let mut info = EapolNodeInfo::from_le_slice(&peer.node);
            info.network_node_id = peer.node_id;
            nodes[peer.node_id as usize - 1] = info;
        }
    }
    let logoff_bytes = EapolLogoff {
        assigned_node_id,
        client_mac,
        connected_nodes: total,
        max_nodes: max,
        nodes,
    }
    .encode_packet();

    for mac in targets {
        // NodeMap MUST arrive before EAPoL_Logoff so clients resolve peer MACs first.
        send_frame(system, mac, WifiPacketType::NodeMap, channel, &map_bytes);
        send_frame(system, mac, WifiPacketType::Data, channel, &logoff_bytes);
    }
}

fn send_to(system: &mut System, to: u16, channel: u8, size: u32, flags: u8, pointer: u32) -> u32 {
    let uds = &system.services.uds;
    if !matches!(uds.status.status, HOST | CLIENT) {
        return result(NOT_AUTHORIZED, Summary::InvalidState, Level::Status);
    }
    if channel == 0 || (flags & 0x06) == 0x06 {
        return result(NOT_AUTHORIZED, Summary::WrongArgument, Level::Usage);
    }
    if to == 0 || to == uds.status.node_id {
        return result(NOT_FOUND, Summary::WrongArgument, Level::Status);
    }
    if size > MAX_SEND {
        return result(TOO_LARGE, Summary::WrongArgument, Level::Usage);
    }
    let broadcast = to == BROADCAST_NODE || flags & 0x2 != 0;
    let mac = if broadcast {
        BROADCAST
    } else if to == HOST_NODE {
        match uds.host {
            Some(host) => host,
            None => return result(NOT_FOUND, Summary::WrongArgument, Level::Status),
        }
    } else {
        match uds.peers.iter().find(|peer| peer.node_id == to) {
            Some(peer) => peer.mac,
            None => return result(NOT_FOUND, Summary::WrongArgument, Level::Status),
        }
    };
    let dest_node = if broadcast { BROADCAST_NODE } else { to };
    let src_node = uds.status.node_id;
    let wifi_channel = uds.channel();
    let seq = {
        let uds = &mut system.services.uds;
        let current = uds.tx_sequence;
        uds.tx_sequence = current.wrapping_add(1);
        current
    };
    let payload = read(system, pointer, size as usize);
    let Some(packet) = encode_secure_data_packet(channel, seq, dest_node, src_node, &payload) else {
        return result(TOO_LARGE, Summary::WrongArgument, Level::Usage);
    };
    send_frame(system, mac, WifiPacketType::Data, wifi_channel, &packet);
    0
}

fn expire_beacons(uds: &mut UdsState, now: u64) {
    let expiry = nanos_to_ticks(BEACON_EXPIRY_NANOS);
    uds.beacons.retain(|beacon| now.saturating_sub(beacon.received_at) <= expiry);
}

/// Finds Nintendo's Tag 21 (network info) payload inside an 802.11 beacon frame.
fn parse_tag21(frame: &[u8]) -> Option<&[u8]> {
    let mut pos = 12; // past 802.11 fixed fields (timestamp + interval + capability)
    while pos + 2 <= frame.len() {
        let tag_id = frame[pos];
        let tag_len = frame[pos + 1] as usize;
        let data_start = pos + 2;
        let data_end = data_start.checked_add(tag_len)?;
        if data_end > frame.len() {
            break;
        }
        let data = &frame[data_start..data_end];
        if tag_id == 0xDD && data.len() >= 9 && data[0..3] == NINTENDO_OUI && data[3] == 21 {
            return Some(data);
        }
        pos = data_end;
    }
    None
}

fn kiu_cross_region_match(a: u32, b: u32) -> bool {
    let is_kiu = |id: u32| matches!(id, KIU_COMM_ID_JPN | KIU_COMM_ID_USA | KIU_COMM_ID_EUR);
    is_kiu(a) && is_kiu(b)
}

fn beacon_matches(beacon: &Beacon, wanted: Mac, channel_mask: u16, req_comm_id: u32, req_id8: u8) -> bool {
    if wanted != BROADCAST && beacon.mac != wanted {
        return false;
    }
    if channel_mask != 0
        && (!(1..=16).contains(&beacon.channel) || (channel_mask & (1u16 << (beacon.channel - 1))) == 0)
    {
        return false;
    }
    if req_comm_id != 0 || (req_id8 != 0xFF && req_id8 != 0) {
        let Some(tag21) = parse_tag21(&beacon.frame) else {
            return false;
        };
        let beacon_comm_id = u32::from_be_bytes(tag21[4..8].try_into().unwrap());
        let beacon_id8 = tag21[8];
        if req_comm_id != 0 && beacon_comm_id != req_comm_id && !kiu_cross_region_match(req_comm_id, beacon_comm_id) {
            return false;
        }
        if req_id8 != 0xFF && req_id8 != 0 && beacon_id8 != req_id8 {
            return false;
        }
    }
    true
}

/// Starts an asynchronous scan window; matching beacons are collected and
/// written into the title's buffer when `SCAN_NANOS` elapses or `input_event`
/// signals in `uds::tick`.
#[allow(clippy::too_many_arguments)]
fn start_scan(
    system: &mut System,
    buffer: &CommandBuffer,
    pointer: u32,
    size: u32,
    wanted: Mac,
    channel_mask: u16,
    comm_id: u32,
    id8: u8,
    cancel_handle: u32,
) {
    let cancel_event = if cancel_handle != 0 {
        system.kernel.resolve(cancel_handle).filter(|&id| {
            matches!(system.kernel.objects.get(id), Some(KObject::Event(_)))
        })
    } else {
        None
    };
    if cancel_event.is_some_and(|ev| consume_cancel_event(system, ev)) {
        write_beacons(system, pointer, size, wanted, channel_mask, comm_id, id8);
        reply_result(system, buffer, 0x000F, 0);
        return;
    }
    let Some(thread) = system.kernel.current_thread else {
        write_beacons(system, pointer, size, wanted, channel_mask, comm_id, id8);
        reply_result(system, buffer, 0x000F, 0);
        return;
    };
    if let Some(ev) = cancel_event {
        system.kernel.objects.add_ref(ev);
    }
    let event = system.kernel.objects.insert(KObject::Event(crate::kernel::sync::Event::new(ResetType::OneShot, "UDS scan")));
    system.kernel.objects.add_ref(event);
    let tick = system.cpu.cycles;
    let wait = nanos_to_ticks(SCAN_NANOS);
    system.kernel.begin_wait(vec![event], false, None, tick);
    system.services.uds.scanning = Some(Scanning {
        thread,
        event,
        cancel_event,
        until: tick.saturating_add(wait),
        pointer,
        size,
        wanted,
        channel_mask,
        comm_id,
        id8,
    });
}

fn finish_scan(system: &mut System, scanning: Scanning) {
    if thread_waiting_on(system, scanning.thread, scanning.event) {
        write_beacons(
            system,
            scanning.pointer,
            scanning.size,
            scanning.wanted,
            scanning.channel_mask,
            scanning.comm_id,
            scanning.id8,
        );
        let tls = system.kernel.thread(scanning.thread).tls;
        CommandBuffer::new(tls).reply(&mut system.memory, 0x000F, &[]);
    }
    system.kernel.signal_event(scanning.event);
    system.kernel.objects.release(scanning.event);
    if let Some(cancel_event) = scanning.cancel_event {
        system.kernel.objects.release(cancel_event);
    }
}

/// writes the matching beacons heard into the title's buffer, 4-byte aligned,
/// leaving any overflow beacons in `uds.beacons` for the next scan.
fn write_beacons(
    system: &mut System,
    pointer: u32,
    size: u32,
    wanted: Mac,
    channel_mask: u16,
    comm_id: u32,
    id8: u8,
) {
    let now = system.cpu.cycles;
    let uds = &mut system.services.uds;
    expire_beacons(uds, now);

    let mut out = vec![0u8; 0xC];
    let mut count = 0u32;
    let mut kept = VecDeque::with_capacity(uds.beacons.len());
    let mut full = false;

    while let Some(beacon) = uds.beacons.pop_front() {
        if !full && beacon_matches(&beacon, wanted, channel_mask, comm_id, id8) {
            let unpadded = 0x1C + beacon.frame.len();
            let aligned_len = (unpadded + 3) & !3;
            if out.len() + aligned_len <= size as usize {
                let mut entry = [0u8; 0x1C];
                entry[0..4].copy_from_slice(&(aligned_len as u32).to_le_bytes());
                entry[5] = beacon.channel;
                entry[8..14].copy_from_slice(&beacon.mac);
                entry[0x14..0x18].copy_from_slice(&(beacon.frame.len() as u32).to_le_bytes());
                entry[0x18..0x1C].copy_from_slice(&0x1Cu32.to_le_bytes());
                out.extend_from_slice(&entry);
                out.extend_from_slice(&beacon.frame);
                out.resize(out.len() + (aligned_len - unpadded), 0);
                count += 1;
                continue;
            } else {
                full = true;
            }
        }
        kept.push_back(beacon);
    }
    uds.beacons = kept;

    let total = out.len() as u32;
    out[0..4].copy_from_slice(&size.to_le_bytes());
    out[4..8].copy_from_slice(&total.to_le_bytes());
    out[8..12].copy_from_slice(&count.to_le_bytes());
    system.memory.write_bytes(pointer, &out);
}

/// a host's beacon, the way a title reads one out of a scan: the fixed
/// fields of an 802.11 beacon, an SSID of eight zeroes, then Nintendo's
/// tags (NetworkInfo + AES-128-CTR encrypted node tags matching Azahar `nwm_uds`).
fn beacon(network: &[u8], peers: &[Peer]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(0x200);
    // up for 15 minutes, every 100 time units, its capabilities
    frame.extend_from_slice(&900_000_000u64.to_le_bytes());
    frame.extend_from_slice(&100u16.to_le_bytes());
    frame.extend_from_slice(&0x0431u16.to_le_bytes());
    frame.extend_from_slice(&[0u8, 8]);
    frame.extend_from_slice(&[0u8; 8]);
    frame.extend_from_slice(&[0xDD, 7, 0x00, 0x1F, 0x32, 20, 0x0A, 0x00, 0x00]);

    // the network, from its OUI on, hashed with its hash zeroed
    let appdata = (network[0x3F] as usize).min(APPLICATION_DATA);
    let mut info = network[0x0C..0x0C + 0x1F].to_vec();
    info.extend_from_slice(&[0; 0x14]);
    info.push(appdata as u8);
    info.extend_from_slice(&network[0x40..0x40 + appdata]);
    let hash: [u8; 20] = Sha1::digest(&info).into();
    info[0x1F..0x33].copy_from_slice(&hash);
    frame.push(0xDD);
    frame.push(info.len() as u8);
    frame.extend_from_slice(&info);

    // the nodes, the host first, big-endian, with MD5 + AES-128-CTR encryption
    let max = (network[0x1D] as usize).min(MAX_NODES);
    let mut nodes = vec![0u8; 0x12];
    let mask = peers.iter().filter(|peer| (1..=max as u16).contains(&peer.node_id)).fold(0u16, |mask, peer| mask | 1 << (peer.node_id - 1));
    nodes[0x10..0x12].copy_from_slice(&mask.to_be_bytes());
    for index in 0..max {
        let mut entry = [0u8; 0x1E];
        if let Some(peer) = peers.iter().find(|peer| peer.node_id as usize == index + 1) {
            let node = node_bytes(peer);
            entry[0..8].copy_from_slice(&u64::from_le_bytes(node[0..8].try_into().unwrap()).to_be_bytes());
            for i in 0..10 {
                let unit = u16::from_le_bytes([node[8 + i * 2], node[9 + i * 2]]);
                entry[8 + i * 2..10 + i * 2].copy_from_slice(&unit.to_be_bytes());
            }
            entry[0x1C..0x1E].copy_from_slice(&peer.node_id.to_be_bytes());
        }
        nodes.extend_from_slice(&entry);
    }
    let md5 = md5_digest(&nodes[0x10..]);
    nodes[0..0x10].copy_from_slice(&md5);
    crypt_beacon_data(network, &mut nodes);
    for (kind, part) in [(24u8, &nodes[..nodes.len().min(FIRST_TAG_DATA)]), (25, &nodes[nodes.len().min(FIRST_TAG_DATA)..])] {
        if kind == 25 && part.is_empty() {
            break;
        }
        frame.push(0xDD);
        frame.push((4 + part.len()) as u8);
        frame.extend_from_slice(&NINTENDO_OUI);
        frame.push(kind);
        frame.extend_from_slice(part);
    }
    frame
}

/// the nodes a beacon's tags list, sixteen NodeInfo little-endian.
fn beacon_nodes(network: &[u8], first: &[u8], second: &[u8]) -> Vec<u8> {
    let mut data = first.get(4..).unwrap_or_default().to_vec();
    data.extend_from_slice(second.get(4..).unwrap_or_default());
    crypt_beacon_data(network, &mut data);
    let max = (network[0x1D] as usize).min(MAX_NODES);
    let mut out = vec![0u8; NODE_SIZE * MAX_NODES];
    for index in 0..max {
        let Some(entry) = data.get(0x12 + index * 0x1E..0x12 + (index + 1) * 0x1E) else { break };
        let node = &mut out[index * NODE_SIZE..(index + 1) * NODE_SIZE];
        node[0..8].copy_from_slice(&u64::from_be_bytes(entry[0..8].try_into().unwrap()).to_le_bytes());
        for i in 0..10 {
            let unit = u16::from_be_bytes([entry[8 + i * 2], entry[9 + i * 2]]);
            node[8 + i * 2..10 + i * 2].copy_from_slice(&unit.to_le_bytes());
        }
        node[0x20..0x22].copy_from_slice(&u16::from_be_bytes([entry[0x1C], entry[0x1D]]).to_le_bytes());
    }
    out
}

fn mac_text(mac: &Mac) -> String {
    mac.iter().map(|byte| format!("{byte:02X}")).collect::<Vec<_>>().join(":")
}

/// what came through the room, the beacon due, and a join or scan that finished.
pub fn tick(system: &mut System) {
    let now = system.cpu.cycles;

    // Resolve join timeouts BEFORE draining incoming messages so a late
    // `Welcome` arriving at or after `until` can never race with timeout or
    // touch live guest TLS.
    if system.services.uds.initialized
        && system.services.uds.joining.as_ref().is_some_and(|joining| joining.until <= now)
    {
        log::info!("uds: the host never answered");
        end_with_join_reply(
            system,
            NOT_CONNECTED,
            LOST,
            result(TIMEOUT, Summary::Canceled, Level::Status),
        );
    }

    sync_shared_page_mac(system);
    if let Some(room) = system.room.clone() {
        for (from, body) in room.receive() {
            match decode_envelope(&body) {
                Some((WifiPacketType::Dlp, _, payload)) => {
                    crate::services::dlp::take_bytes(system, from, payload);
                }
                Some((WifiPacketType::StreetPass, _, payload)) => {
                    crate::services::cecd::take_peer_bytes(system, from, payload);
                }
                Some((packet_type, channel, payload)) if system.services.uds.initialized => {
                    take_packet(system, from, packet_type, channel, payload);
                }
                Some(_) => {}
                None => log::warn!(
                    "uds: {} sent an invalid envelope ({} bytes)",
                    mac_text(&from),
                    body.len()
                ),
            }
        }
    }

    if !system.services.uds.initialized {
        return;
    }

    let Some(room) = system.room.clone().filter(|room| room.open()) else {
        if system.services.uds.status.status != NOT_CONNECTED || system.services.uds.joining.is_some() {
            log::info!("uds: the room is gone, and the network with it");
            end_with_join_reply(
                system,
                NOT_CONNECTED,
                LOST,
                result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
            );
        }
        cancel_scan(system);
        return;
    };

    // Prune ghost beacons, peers, spectators, or disconnected host using the
    // room's authoritative live member list.
    if let Some(live_macs) = room.member_macs() {
        system.services.uds.beacons.retain(|beacon| live_macs.contains(&beacon.mac));
        match system.services.uds.status.status {
            HOST => {
                let gone: Vec<Mac> = system
                    .services
                    .uds
                    .peers
                    .iter()
                    .filter(|peer| peer.node_id != HOST_NODE && !live_macs.contains(&peer.mac))
                    .map(|peer| peer.mac)
                    .collect();
                for mac in gone {
                    log::info!("uds: peer {} left the room", mac_text(&mac));
                    drop_peer(system, mac);
                }
                system.services.uds.spectators.retain(|mac| live_macs.contains(mac));
            }
            CLIENT | SPECTATOR | CONNECTING => {
                if let Some(host) = system.services.uds.host {
                    if !live_macs.contains(&host) {
                        log::info!("uds: host {} left the room", mac_text(&host));
                        end_with_join_reply(
                            system,
                            NOT_CONNECTED,
                            LOST,
                            result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    expire_beacons(&mut system.services.uds, now);

    let scan_done = match system.services.uds.scanning.as_ref() {
        Some(scanning) if scanning.until <= now => true,
        Some(scanning) => scanning
            .cancel_event
            .is_some_and(|ev| consume_cancel_event(system, ev)),
        None => false,
    };
    if scan_done {
        if let Some(scanning) = system.services.uds.scanning.take() {
            finish_scan(system, scanning);
        }
    }

    let beacon_out = {
        let uds = &mut system.services.uds;
        if let Some(at) = uds.next_beacon.filter(|&at| at <= now) {
            let period = nanos_to_ticks(BEACON_NANOS);
            uds.next_beacon = Some(at + period * ((now - at) / period + 1));
            if uds.network.len() == NETWORK_SIZE {
                Some((uds.channel(), beacon(&uds.network, &uds.peers)))
            } else {
                None
            }
        } else {
            None
        }
    };
    if let Some((channel, frame)) = beacon_out {
        send_frame(system, BROADCAST, WifiPacketType::Beacon, channel, &frame);
    }
}

fn network_connect_disabled(network: &[u8], spectator: Option<bool>) -> Option<u16> {
    if network.len() != NETWORK_SIZE {
        return None;
    }
    let attrs = u16::from_be_bytes([network[0x16], network[0x17]]);
    let disabled = (attrs & ATTR_DISABLE_CONNECT_ALL) != 0
        || match spectator {
            Some(true) => (attrs & ATTR_DISABLE_CONNECT_SPECTATORS) != 0,
            Some(false) => (attrs & ATTR_DISABLE_CONNECT_CLIENTS) != 0,
            None => false,
        };
    disabled.then_some(attrs)
}

fn reconstruct_logoff_peers(
    logoff: &EapolLogoff,
    node_map: &[(Mac, u16)],
    host_mac: Mac,
    allow_missing_peer_macs: bool,
) -> Option<Vec<Peer>> {
    if !(2..=MAX_NODES as u8).contains(&logoff.max_nodes)
        || logoff.connected_nodes > logoff.max_nodes
    {
        return None;
    }
    let mut peers = Vec::new();
    for &entry in &logoff.nodes {
        let node_id = entry.network_node_id;
        if node_id == 0 {
            continue;
        }
        if node_id > logoff.max_nodes as u16 || peers.iter().any(|p: &Peer| p.node_id == node_id) {
            return None;
        }
        let mac = node_map
            .iter()
            .find(|&&(_, id)| id == node_id)
            .map(|&(mac, _)| mac)
            .or_else(|| (node_id == HOST_NODE).then_some(host_mac))
            .or_else(|| allow_missing_peer_macs.then_some([0; 6]))?;
        peers.push(Peer { node_id, mac, node: entry.to_le_bytes().to_vec() });
    }
    peers.sort_by_key(|peer| peer.node_id);
    if !peers.iter().any(|peer| peer.node_id == HOST_NODE) {
        return None;
    }
    Some(peers)
}

fn take_packet(
    system: &mut System,
    from: Mac,
    packet_type: WifiPacketType,
    channel: u8,
    payload: &[u8],
) {
    match packet_type {
        WifiPacketType::Beacon => handle_beacon(system, from, channel, payload),
        WifiPacketType::Authentication => handle_authentication(system, from, payload),
        WifiPacketType::AssociationResponse => handle_assoc_response(system, from, payload),
        WifiPacketType::Deauthentication => handle_deauthentication(system, from),
        WifiPacketType::NodeMap => handle_node_map(system, from, payload),
        WifiPacketType::Data => handle_data_packet(system, from, payload),
        WifiPacketType::Dlp | WifiPacketType::StreetPass => {}
    }
}

fn handle_beacon(system: &mut System, from: Mac, channel: u8, payload: &[u8]) {
    let status = system.services.uds.status.status;
    if payload.len() > MAX_BEACON_FRAME || status == HOST {
        return;
    }
    // Refresh application data from the connected host's latest beacon.
    if matches!(status, CLIENT | SPECTATOR) && system.services.uds.host == Some(from) {
        if let Some(tag21) = parse_tag21(payload) {
            if tag21.get(0x0C..0x10) == Some(&system.services.uds.network_id().to_be_bytes()[..]) {
                if let Some(&app_len_byte) = tag21.get(0x33) {
                    let app_len = (app_len_byte as usize).min(APPLICATION_DATA);
                    if let Some(app_data) = tag21.get(0x34..0x34 + app_len) {
                        let uds = &mut system.services.uds;
                        if uds.network.len() == NETWORK_SIZE {
                            uds.network[0x3F] = app_len as u8;
                            uds.network[0x40..0x40 + app_len].copy_from_slice(app_data);
                            uds.network[0x40 + app_len..0x40 + APPLICATION_DATA].fill(0);
                        }
                    }
                }
            }
        }
    }
    let received_at = system.cpu.cycles;
    let beacons = &mut system.services.uds.beacons;
    beacons.retain(|beacon| beacon.mac != from);
    if beacons.len() >= MAX_BEACONS {
        beacons.pop_front();
    }
    beacons.push_back(Beacon {
        mac: from,
        channel,
        frame: payload.to_vec(),
        received_at,
    });
}

fn handle_authentication(system: &mut System, from: Mac, payload: &[u8]) {
    let Some(auth) = AuthenticationFrame::from_bytes(payload) else {
        log::warn!("uds: {} sent a malformed Authentication frame", mac_text(&from));
        return;
    };
    let uds = &system.services.uds;
    match auth.auth_seq {
        1 => {
            if uds.status.status != HOST {
                return;
            }
            let channel = uds.channel();
            if auth.status_code != 0 {
                send_frame(system, from, WifiPacketType::Deauthentication, channel, &[]);
                return;
            }
            if let Some(attrs) = network_connect_disabled(&uds.network, None) {
                log::info!("uds: {} refused by network attributes (0x{attrs:04X})", mac_text(&from));
                send_frame(system, from, WifiPacketType::Deauthentication, channel, &[]);
                return;
            }
            if let Some(provided) = auth.passphrase_hash {
                if Some(provided) != passphrase_hash(uds.network_id(), &uds.passphrase) {
                    log::info!("uds: {} asked to join with the wrong network or passphrase", mac_text(&from));
                    send_frame(system, from, WifiPacketType::Deauthentication, channel, &[]);
                    return;
                }
            }
            let assoc_slot = uds
                .peers
                .iter()
                .find(|peer| peer.mac == from)
                .map(|peer| peer.node_id)
                .or_else(|| {
                    (2..=uds.status.max as u16)
                        .find(|id| uds.peers.iter().all(|peer| peer.node_id != *id))
                })
                .unwrap_or(1);
            let network_id = uds.network_id();
            {
                let auth_list = &mut system.services.uds.authenticated_peers;
                if !auth_list.contains(&from) {
                    if auth_list.len() >= 64 {
                        auth_list.remove(0);
                    }
                    auth_list.push(from);
                }
            }
            send_frame(
                system,
                from,
                WifiPacketType::Authentication,
                channel,
                &AuthenticationFrame::seq2().to_bytes(),
            );
            send_frame(
                system,
                from,
                WifiPacketType::AssociationResponse,
                channel,
                &AssociationResponseFrame::new(assoc_slot, network_id).to_bytes(),
            );
        }
        2 => {
            if uds.joining.is_some() && uds.host == Some(from) && auth.status_code != 0 {
                log::info!("uds: {} refused Authentication SEQ2 (status {})", mac_text(&from), auth.status_code);
                end_with_join_reply(
                    system,
                    NOT_CONNECTED,
                    LOST,
                    result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
                );
            }
        }
        _ => {}
    }
}

fn handle_assoc_response(system: &mut System, from: Mac, payload: &[u8]) {
    let now = system.cpu.cycles;
    let uds = &system.services.uds;
    if uds.status.status != CONNECTING || uds.host != Some(from) {
        return;
    }
    let Some(joining) = &uds.joining else { return };
    if now >= joining.until {
        return;
    }
    let Some(resp) = AssociationResponseFrame::from_bytes(payload) else {
        log::warn!("uds: {} sent a malformed AssociationResponse", mac_text(&from));
        end_with_join_reply(
            system,
            NOT_CONNECTED,
            LOST,
            result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
        );
        return;
    };
    if resp.status_code != 0 || resp.network_id != uds.network_id() {
        log::info!(
            "uds: {} refused association (status {}, net {:08X})",
            mac_text(&from),
            resp.status_code,
            resp.network_id
        );
        end_with_join_reply(
            system,
            NOT_CONNECTED,
            LOST,
            result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
        );
        return;
    }
    let conn_type = if joining.spectator {
        EapolConnectionType::Spectator
    } else {
        EapolConnectionType::Client
    };
    let start = EapolStart {
        assoc_id: resp.assoc_id & 0x3FFF,
        conn_type,
        node: EapolNodeInfo::from_le_slice(&uds.node),
    };
    send_frame(
        system,
        from,
        WifiPacketType::Data,
        uds.channel(),
        &start.encode_packet(),
    );
}

fn handle_deauthentication(system: &mut System, from: Mac) {
    let status = system.services.uds.status.status;
    match status {
        HOST => drop_peer(system, from),
        CLIENT | SPECTATOR | CONNECTING if system.services.uds.host == Some(from) => {
            log::info!("uds: the host ended the network, or turned this console away");
            end_with_join_reply(
                system,
                NOT_CONNECTED,
                LOST,
                result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
            );
        }
        _ => {}
    }
}

fn handle_node_map(system: &mut System, from: Mac, payload: &[u8]) {
    let uds = &mut system.services.uds;
    if (!uds.joining.is_some() && !matches!(uds.status.status, CLIENT | SPECTATOR))
        || uds.host != Some(from)
    {
        return;
    }
    let Some(entries) = decode_node_map(payload) else {
        log::warn!("uds: {} sent a malformed NodeMap", mac_text(&from));
        return;
    };
    uds.node_map = entries
        .into_iter()
        .map(|entry| (entry.mac, entry.node_id))
        .collect();
}

fn handle_data_packet(system: &mut System, from: Mac, payload: &[u8]) {
    let Some(frame) = decode_data_frame(payload) else {
        log::warn!("uds: {} sent a malformed Data frame", mac_text(&from));
        return;
    };
    match frame {
        DataFrame::EapolStart(start) => handle_eapol_start(system, from, start),
        DataFrame::EapolLogoff(logoff) => handle_eapol_logoff(system, from, logoff),
        DataFrame::SecureData(header, body) => handle_secure_data(system, from, payload, header, body),
    }
}

fn handle_eapol_start(system: &mut System, from: Mac, start: EapolStart) {
    let uds = &system.services.uds;
    if uds.status.status != HOST {
        return;
    }
    let channel = uds.channel();
    if !uds.authenticated_peers.contains(&from)
        && !uds.peers.iter().any(|peer| peer.mac == from)
        && !uds.spectators.contains(&from)
    {
        log::info!("uds: {} sent EAPoL_Start without prior Authentication SEQ1", mac_text(&from));
        send_frame(system, from, WifiPacketType::Deauthentication, channel, &[]);
        return;
    }
    let spectator = start.conn_type == EapolConnectionType::Spectator;
    if let Some(attrs) = network_connect_disabled(&uds.network, Some(spectator)) {
        log::info!("uds: {} refused by network attributes (0x{attrs:04X})", mac_text(&from));
        send_frame(system, from, WifiPacketType::Deauthentication, channel, &[]);
        return;
    }
    let node_id = match uds.peers.iter().find(|peer| peer.mac == from) {
        Some(peer) => peer.node_id,
        None if spectator => 0,
        None => match (2..=uds.status.max as u16)
            .find(|id| uds.peers.iter().all(|peer| peer.node_id != *id))
        {
            Some(id) => id,
            None => {
                log::info!("uds: {} asked to join a full network", mac_text(&from));
                send_frame(system, from, WifiPacketType::Deauthentication, channel, &[]);
                return;
            }
        },
    };

    let node_le = start.node.to_le_bytes().to_vec();
    let uds = &mut system.services.uds;
    let mut changed = false;
    let mut spectator_added = false;
    if node_id == 0 {
        if !uds.spectators.contains(&from) {
            uds.spectators.push(from);
            spectator_added = true;
        }
    } else if !uds.peers.iter().any(|peer| peer.mac == from) {
        uds.peers.push(Peer { node_id, mac: from, node: node_le });
        let peers = uds.peers.clone();
        uds.status.take_peers(&peers);
        let total = uds.status.total;
        if let Some(slot) = uds.network.get_mut(0x1C) {
            *slot = total;
        }
        changed = true;
    }
    log::info!("uds: {} joined as node {node_id}", mac_text(&from));
    if changed || spectator_added {
        tell_peers(system, None, node_id, from);
    } else {
        // Already-joined peer re-sending EAPoL_Start gets a unicast refresh only (no room-wide broadcast amplification).
        tell_peers_scoped(system, Some(from), None, node_id, from);
    }
    if changed {
        signal_status(system);
    }
}

fn handle_eapol_logoff(system: &mut System, from: Mac, logoff: EapolLogoff) {
    let now = system.cpu.cycles;
    let local_mac = system.room.as_ref().map(|room| room.mac()).unwrap_or_default();
    let uds = &mut system.services.uds;
    if uds.host != Some(from) {
        return;
    }

    let allow_missing_peer_macs = uds.joining.as_ref().is_some_and(|joining| joining.spectator)
        || uds.status.status == SPECTATOR;
    let Some(peers) = reconstruct_logoff_peers(&logoff, &uds.node_map, from, allow_missing_peer_macs) else {
        log::warn!("uds: {} sent a malformed EAPoL_Logoff", mac_text(&from));
        if uds.joining.is_some() {
            end_with_join_reply(
                system,
                NOT_CONNECTED,
                LOST,
                result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
            );
        }
        return;
    };

    if let Some(joining) = uds.joining.take() {
        if (logoff.client_mac != local_mac && logoff.client_mac != [0u8; 6]) || now >= joining.until {
            uds.joining = Some(joining);
            return;
        }
        let valid_assignment = if joining.spectator {
            logoff.assigned_node_id == 0
        } else {
            (2..=logoff.max_nodes as u16).contains(&logoff.assigned_node_id)
                && peers.iter().any(|peer| peer.node_id == logoff.assigned_node_id)
        };
        if !valid_assignment || uds.network.len() != NETWORK_SIZE {
            log::warn!("uds: {} sent an invalid node assignment {}", mac_text(&from), logoff.assigned_node_id);
            uds.joining = Some(joining);
            end_with_join_reply(
                system,
                NOT_CONNECTED,
                LOST,
                result(NOT_AUTHORIZED, Summary::Canceled, Level::Status),
            );
            return;
        }

        let max = logoff.max_nodes.clamp(2, MAX_NODES as u8);
        uds.network[0x1C] = peers.len() as u8;
        uds.network[0x1D] = max;
        uds.peers = peers.clone();
        uds.status = Status {
            status: if joining.spectator { SPECTATOR } else { CLIENT },
            reason: ESTABLISHED,
            node_id: logoff.assigned_node_id,
            max,
            ..Status::default()
        };
        uds.status.take_peers(&peers);
        if thread_waiting_on(system, joining.thread, joining.event) {
            let tls = system.kernel.thread(joining.thread).tls;
            CommandBuffer::new(tls).reply(&mut system.memory, 0x001E, &[]);
        }
        system.kernel.signal_event(joining.event);
        system.kernel.objects.release(joining.event);
        log::info!("uds: joined as node {}", logoff.assigned_node_id);
        signal_status(system);
        return;
    }

    let status = uds.status.status;
    if !matches!(status, CLIENT | SPECTATOR) {
        return;
    }
    if status == CLIENT && !peers.iter().any(|peer| peer.node_id == uds.status.node_id) {
        log::info!("uds: removed from network by host {}", mac_text(&from));
        end(system, NOT_CONNECTED, LOST);
        return;
    }
    if uds.peers == peers {
        return;
    }
    uds.peers = peers.clone();
    if let Some(count) = uds.network.get_mut(0x1C) {
        *count = peers.len() as u8;
    }
    uds.status.take_peers(&peers);
    signal_status(system);
}

fn handle_secure_data(
    system: &mut System,
    from: Mac,
    raw_payload: &[u8],
    header: crate::services::uds_frame::SecureDataHeader,
    payload: &[u8],
) {
    let relay_target = {
        let uds = &system.services.uds;
        if !uds.connected()
            || payload.len() > MAX_SEND as usize
            || header.src_node_id == uds.status.node_id
        {
            return;
        }
        if uds.status.status == HOST {
            let Some(expected_node) = uds
                .peers
                .iter()
                .find(|peer| peer.mac == from)
                .map(|peer| peer.node_id)
            else {
                return;
            };
            if header.src_node_id != expected_node {
                log::warn!(
                    "uds: {} spoofed source node_id {} (expected {expected_node})",
                    mac_text(&from),
                    header.src_node_id
                );
                return;
            }
            if header.dest_node_id != HOST_NODE && header.dest_node_id != BROADCAST_NODE {
                uds.peers
                    .iter()
                    .find(|peer| peer.node_id == header.dest_node_id)
                    .map(|peer| (peer.mac, uds.channel()))
            } else {
                None
            }
        } else {
            if header.dest_node_id != BROADCAST_NODE && header.dest_node_id != uds.status.node_id {
                return;
            }
            let valid_sender = if uds.host == Some(from) {
                uds.peers.iter().any(|peer| peer.node_id == header.src_node_id)
            } else {
                uds.peers
                    .iter()
                    .find(|peer| peer.mac == from)
                    .is_some_and(|peer| peer.node_id == header.src_node_id)
            };
            if !valid_sender {
                log::warn!(
                    "uds: {} sent SecureData from unmapped/spoofed node_id {}",
                    mac_text(&from),
                    header.src_node_id
                );
                return;
            }
            if header.dest_node_id != BROADCAST_NODE && header.dest_node_id != uds.status.node_id {
                return;
            }
            None
        }
    };

    if let Some((dest_mac, channel)) = relay_target {
        send_frame(system, dest_mac, WifiPacketType::Data, channel, raw_payload);
        return;
    }

    let uds = &mut system.services.uds;
    if header.dest_node_id != BROADCAST_NODE && header.dest_node_id != uds.status.node_id {
        return;
    }
    let mut events = Vec::new();
    for bind in uds.binds.iter_mut().filter(|bind| {
        bind.channel == header.data_channel
            && (bind.from == BROADCAST_NODE || bind.from == header.src_node_id)
    }) {
        // a title that stopped pulling does not have them pile up
        if bind.queue.len() >= 256 {
            bind.queue.pop_front();
        }
        bind.queue.push_back((header.src_node_id, payload.to_vec()));
        events.push(bind.event);
    }
    for event in events {
        system.kernel.signal_event(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::Link;
    use crate::services::tests::system_with_thread;
    use crate::services::{handle_request, Target};

    /// a system in a room, its title's buffers mapped at 0x0800_0000, and a
    /// static buffer to receive into.
    fn console(link: Link) -> (System, CommandBuffer) {
        let (mut system, buffer) = system_with_thread();
        system.room = Some(link);
        let page = system.memory.phys.allocate(crate::memory::MemoryRegion::Application, 0x4000).unwrap();
        system.memory.map(0x0800_0000, page.addr, 0x4000, crate::memory::Permission::RW, crate::memory::MemoryState::Private);
        let tls = system.kernel.current().unwrap().tls;
        system.memory.write_bytes(tls + 0x180, &Descriptor::static_buffer(0x1000, 0).to_le_bytes());
        system.memory.write_bytes(tls + 0x184, &0x0800_3000u32.to_le_bytes());
        (system, buffer)
    }

    fn request(system: &mut System, buffer: &CommandBuffer, words: &[u32]) -> u32 {
        for (i, word) in words.iter().enumerate() {
            buffer.set(&mut system.memory, i as u32, *word);
        }
        handle_request(system, Target::service("nwm::UDS".into(), 0));
        buffer.get(&mut system.memory, 1)
    }

    /// lets what was sent arrive, and the consoles take it.
    fn settle(consoles: &mut [&mut System]) {
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            for system in consoles.iter_mut() {
                tick(system);
            }
        }
    }

    fn initialize(system: &mut System, buffer: &CommandBuffer, name: char) {
        let mut words = vec![0x001B_0302, 0x1000];
        let mut node = [0u8; 40];
        node[0..8].copy_from_slice(&0x1234_5678u64.to_le_bytes());
        node[8..10].copy_from_slice(&(name as u16).to_le_bytes());
        words.extend(node.chunks(4).map(|word| u32::from_le_bytes(word.try_into().unwrap())));
        words.extend([0x400, 0, 0]);
        assert_eq!(request(system, buffer, &words), 0);
    }

    /// one console hosts a network, the other finds it scanning, reads its
    /// nodes, joins with the passphrase and the two pass data both ways.
    #[test]
    fn two_consoles_meet_and_talk() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client, &client_buffer, 'C');

        // the network, comm id 0xABCD, id 7, network id 0x11223344, up to 4
        let mut network = vec![0u8; NETWORK_SIZE];
        network[0x10..0x14].copy_from_slice(&0xABCDu32.to_be_bytes());
        network[0x14] = 7;
        network[0x18..0x1C].copy_from_slice(&0x1122_3344u32.to_be_bytes());
        network[0x1D] = 4;
        host.memory.write_bytes(0x0800_0000, &network);
        host.memory.write_bytes(0x0800_0200, b"password");
        let passphrase = Descriptor::static_buffer(8, 0);
        assert_eq!(request(&mut host, &host_buffer, &[0x001D_0044, 8, Descriptor::static_buffer(0x108, 1), 0x0800_0000, passphrase, 0x0800_0200]), 0);
        assert_eq!(host.services.uds.status.status, HOST);

        // a beacon goes out, and an async scan finds it once SCAN_NANOS elapses
        settle(&mut [&mut host, &mut client]);
        let mut scan = vec![0x000F_0404, 0x1000];
        scan.extend([0u32; 13]);
        scan[4] = 0xFFFF_FFFF;
        scan[5] = 0xFFFF;
        scan.extend([0xABCD, 7, 0, 0, (0x1000 << 4) | 12, 0x0800_1000]);
        request(&mut client, &client_buffer, &scan);
        assert!(client.services.uds.scanning.is_some());
        client.cpu.cycles += nanos_to_ticks(SCAN_NANOS);
        tick(&mut client);
        assert_eq!(client_buffer.get(&mut client.memory, 1), 0);
        let mut reply = vec![0u8; 0x400];
        client.memory.read_bytes(0x0800_1000, &mut reply);
        assert_eq!(u32::from_le_bytes(reply[8..12].try_into().unwrap()), 1, "one beacon");
        let entry_total = u32::from_le_bytes(reply[0xC..0x10].try_into().unwrap()) as usize;
        let frame_len = u32::from_le_bytes(reply[0xC + 0x14..0xC + 0x18].try_into().unwrap()) as usize;
        let data_offset = u32::from_le_bytes(reply[0xC + 0x18..0xC + 0x1C].try_into().unwrap()) as usize;
        assert_eq!(data_offset, 0x1C);
        assert_eq!(entry_total, (0x1C + frame_len + 3) & !3);
        let frame = &reply[0xC + 0x1C..0xC + 0x1C + frame_len];
        // the network's tag, after the fixed fields, the SSID and the first tag
        let info = &frame[12 + 10 + 9..];
        assert_eq!(&info[0..2], &[0xDD, 0x34]);
        assert_eq!(&info[2..6], &[0x00, 0x1F, 0x32, 21]);
        assert_eq!(&info[6..10], &0xABCDu32.to_be_bytes());
        let mut hashed = info[2..2 + 0x34].to_vec();
        hashed[0x1F..0x33].fill(0);
        let hash: [u8; 20] = Sha1::digest(&hashed).into();
        assert_eq!(&info[2 + 0x1F..2 + 0x33], &hash);

        // the nodes of the beacon, through GetNodeInformationList
        let tag0 = &info[2 + 0x34..];
        assert_eq!(tag0[0], 0xDD);
        let tag0 = &tag0[2..2 + tag0[1] as usize];
        client.memory.write_bytes(0x0800_0400, tag0);
        let mut seen = network.clone();
        seen[0..6].copy_from_slice(&host.room.as_ref().unwrap().mac());
        client.memory.write_bytes(0x0800_0000, &seen);
        let words = [
            0x001F_0006,
            Descriptor::static_buffer(0x108, 1),
            0x0800_0000,
            Descriptor::static_buffer(tag0.len() as u32, 2),
            0x0800_0400,
            Descriptor::static_buffer(0, 3),
            0x0800_0600,
        ];
        assert_eq!(request(&mut client, &client_buffer, &words), 0);
        let mut nodes = [0u8; 0x80];
        client.memory.read_bytes(0x0800_3000, &mut nodes);
        assert_eq!(u64::from_le_bytes(nodes[0..8].try_into().unwrap()), 0x1234_5678);
        assert_eq!(u16::from_le_bytes([nodes[8], nodes[9]]), 'H' as u16);
        assert_eq!(u16::from_le_bytes([nodes[0x20], nodes[0x21]]), 1);

        // a wrong passphrase is turned away with NOT_AUTHORIZED and LOST
        client.memory.write_bytes(0x0800_0200, b"wrongpass");
        let wrong = [0x001E_0084, 1, 9, Descriptor::static_buffer(0x108, 1), 0x0800_0000, Descriptor::static_buffer(9, 0), 0x0800_0200];
        request(&mut client, &client_buffer, &wrong);
        settle(&mut [&mut host, &mut client]);
        assert_eq!(client.services.uds.status.status, NOT_CONNECTED);
        assert_eq!(client.services.uds.status.reason, LOST);
        assert_eq!(
            client_buffer.get(&mut client.memory, 1),
            result(NOT_AUTHORIZED, Summary::Canceled, Level::Status)
        );

        // and the right one let in, as node 2
        client.memory.write_bytes(0x0800_0200, b"password");
        let connect = [0x001E_0084, 1, 8, Descriptor::static_buffer(0x108, 1), 0x0800_0000, passphrase, 0x0800_0200];
        request(&mut client, &client_buffer, &connect);
        assert_eq!(client.services.uds.status.status, CONNECTING);
        settle(&mut [&mut host, &mut client]);
        assert_eq!(client.services.uds.status.status, CLIENT);
        assert_eq!(client.services.uds.status.node_id, 2);
        assert_eq!(client_buffer.get(&mut client.memory, 1), 0, "ConnectNetwork2 succeeded");
        assert_eq!(host.services.uds.status.total, 2);
        let status = host.services.uds.status.words();
        assert_eq!(status[0], HOST);
        assert_eq!(status[11] >> 16, 0b11, "nodes 1 and 2");

        // both bind channel 1 and send to each other
        for (system, buffer) in [(&mut host, &host_buffer), (&mut client, &client_buffer)] {
            assert_eq!(request(system, buffer, &[0x0012_0100, 1, 0x5F4, 1, BROADCAST_NODE as u32]), 0);
        }
        client.memory.write_bytes(0x0800_0800, b"from the client");
        assert_eq!(request(&mut client, &client_buffer, &[0x0017_0182, 0, 1, 1, 4, 15, 0, Descriptor::static_buffer(15, 0), 0x0800_0800]), 0);
        host.memory.write_bytes(0x0800_0800, b"to everyone");
        assert_eq!(request(&mut host, &host_buffer, &[0x0017_0182, 0, BROADCAST_NODE as u32, 1, 3, 11, 0, Descriptor::static_buffer(11, 0), 0x0800_0800]), 0);
        settle(&mut [&mut host, &mut client]);
        let pull = |system: &mut System, buffer: &CommandBuffer| {
            assert_eq!(request(system, buffer, &[0x0014_00C0, 1, 0x172, 0x5C8]), 0);
            let (size, from) = (buffer.get(&mut system.memory, 2), buffer.get(&mut system.memory, 3));
            let mut data = vec![0u8; size as usize];
            system.memory.read_bytes(0x0800_3000, &mut data);
            (data, from)
        };
        assert_eq!(pull(&mut host, &host_buffer), (b"from the client".to_vec(), 2));
        assert_eq!(pull(&mut client, &client_buffer), (b"to everyone".to_vec(), 1));
        assert_eq!(pull(&mut client, &client_buffer).0, Vec::<u8>::new(), "nothing more");

        // the client leaves, and the host sees it go
        assert_eq!(request(&mut client, &client_buffer, &[0x000A_0000]), 0);
        settle(&mut [&mut host, &mut client]);
        assert_eq!(host.services.uds.status.total, 1);
        assert_eq!(client.services.uds.status.status, NOT_CONNECTED);
    }

    /// with no room, wireless is off as it was.
    #[test]
    fn no_room_is_wireless_off() {
        let (mut system, buffer) = system_with_thread();
        let mut words = vec![0x001B_0302, 0x1000];
        words.extend([0u32; 10]);
        words.extend([0x400, 0, 0]);
        assert_eq!(request(&mut system, &buffer, &words), zakuro_common::result::errors::UDS_WIRELESS_OFF.0);
    }

    fn make_network(comm_id: u32, id8: u8, network_id: u32, channel: u8) -> Vec<u8> {
        let mut network = vec![0u8; NETWORK_SIZE];
        network[6] = channel;
        network[0x0C..0x0F].copy_from_slice(&NINTENDO_OUI);
        network[0x0F] = 21;
        network[0x10..0x14].copy_from_slice(&comm_id.to_be_bytes());
        network[0x14] = id8;
        network[0x18..0x1C].copy_from_slice(&network_id.to_be_bytes());
        network[0x1D] = 4;
        network
    }

    fn host_network(host: &mut System, host_buffer: &CommandBuffer, network: &[u8], pass: &[u8]) -> u32 {
        host.memory.write_bytes(0x0800_0000, network);
        host.memory.write_bytes(0x0800_0200, pass);
        let pass_desc = Descriptor::static_buffer(pass.len() as u32, 0);
        request(
            host,
            host_buffer,
            &[
                0x001D_0044,
                pass.len() as u32,
                Descriptor::static_buffer(NETWORK_SIZE as u32, 1),
                0x0800_0000,
                pass_desc,
                0x0800_0200,
            ],
        )
    }

    fn connect_client(client: &mut System, client_buffer: &CommandBuffer, host_mac: Mac, network: &[u8], pass: &[u8], kind: u32) {
        let mut target = network.to_vec();
        target[0..6].copy_from_slice(&host_mac);
        client.memory.write_bytes(0x0800_0000, &target);
        client.memory.write_bytes(0x0800_0200, pass);
        let pass_desc = Descriptor::static_buffer(pass.len() as u32, 0);
        let words = [
            0x001E_0084,
            kind,
            pass.len() as u32,
            Descriptor::static_buffer(NETWORK_SIZE as u32, 1),
            0x0800_0000,
            pass_desc,
            0x0800_0200,
        ];
        request(client, client_buffer, &words);
    }

    fn run_scan(
        client: &mut System,
        client_buffer: &CommandBuffer,
        size: u32,
        channel_mask: u16,
        wanted: Mac,
        comm_id: u32,
        id8: u8,
    ) -> u32 {
        let mut scan = vec![0x000F_0404, size];
        scan.extend([0u32; 13]);
        scan[3] = channel_mask as u32;
        scan[4] = u32::from_le_bytes(wanted[0..4].try_into().unwrap());
        scan[5] = u16::from_le_bytes(wanted[4..6].try_into().unwrap()) as u32;
        scan.extend([comm_id, id8 as u32, 0, 0, (size << 4) | 12, 0x0800_1000]);
        let code = request(client, client_buffer, &scan);
        if client.services.uds.scanning.is_some() {
            client.cpu.cycles += nanos_to_ticks(SCAN_NANOS);
            tick(client);
            return client_buffer.get(&mut client.memory, 1);
        }
        code
    }

    /// BLOCKER-1: an untrusted short `Welcome` must be rejected and never panic `GetApplicationData`.
    #[test]
    fn untrusted_short_welcome_rejected_and_get_appdata_safe() {
        let (first, second) = Link::pair();
        let (mut fake_host, _) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut client, &client_buffer, 'C');

        let host_mac = fake_host.room.as_ref().unwrap().mac();
        let network = make_network(0xABCD, 1, 0x1122_3344, 11);
        connect_client(&mut client, &client_buffer, host_mac, &network, b"pw", 1);
        assert_eq!(client.services.uds.status.status, CONNECTING);

        // Send a malformed EAPoL_Logoff (no prior NodeMap and invalid node_id/max_nodes)
        let client_mac = client.room.as_ref().unwrap().mac();
        let bad_logoff = EapolLogoff {
            assigned_node_id: 2,
            client_mac,
            connected_nodes: 1,
            max_nodes: 0,
            nodes: [EapolNodeInfo::default(); FRAME_MAX_NODES],
        }
        .encode_packet();
        send_frame(&fake_host, client_mac, WifiPacketType::Data, 11, &bad_logoff);
        settle(&mut [&mut fake_host, &mut client]);

        assert_eq!(client.services.uds.status.status, NOT_CONNECTED);
        assert_eq!(
            client_buffer.get(&mut client.memory, 1),
            result(NOT_AUTHORIZED, Summary::Canceled, Level::Status)
        );

        // GetApplicationData when disconnected returns WRONG_STATUS without panicking.
        assert_eq!(
            request(&mut client, &client_buffer, &[0x0011_0040, 0xC8]),
            result(WRONG_STATUS, Summary::InvalidState, Level::Status)
        );
    }

    /// BLOCKER-2 + MEDIUM-2: BeaconEntry[0x14..0x18] == frame.len(), 4-byte aligned,
    /// overflow beacons stay queued, and size < 0xC fails with TOO_LARGE.
    #[test]
    fn beacon_entry_abi_alignment_and_overflow() {
        let (first, second) = Link::pair();
        let (_unused, _) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut client, &client_buffer, 'C');

        // Size < 0xC rejected immediately.
        assert_eq!(
            run_scan(&mut client, &client_buffer, 8, 0, BROADCAST, 0, 0),
            result(TOO_LARGE, Summary::WrongArgument, Level::Usage)
        );

        // Push two beacons with unaligned frame lengths (odd sizes 35 and 37) from live MACs.
        let now = client.cpu.cycles;
        let mac1 = [0x02, 0x5A, 0x4B, 0, 0, 1];
        let mac2 = [0x02, 0x5A, 0x4B, 0, 0, 2];
        let frame1 = vec![0xAA; 35]; // 0x1C + 35 = 63 -> aligned 64
        let frame2 = vec![0xBB; 37]; // 0x1C + 37 = 65 -> aligned 68
        client.services.uds.beacons.push_back(Beacon { mac: mac1, channel: 6, frame: frame1.clone(), received_at: now });
        client.services.uds.beacons.push_back(Beacon { mac: mac2, channel: 11, frame: frame2.clone(), received_at: now });

        // Buffer large enough for header (12) + entry1 (64) = 76, too small for entry2 (+68 = 144).
        assert_eq!(run_scan(&mut client, &client_buffer, 100, 0, BROADCAST, 0, 0), 0);
        let mut out = vec![0u8; 100];
        client.memory.read_bytes(0x0800_1000, &mut out);
        assert_eq!(u32::from_le_bytes(out[0..4].try_into().unwrap()), 100);
        assert_eq!(u32::from_le_bytes(out[4..8].try_into().unwrap()), 12 + 64);
        assert_eq!(u32::from_le_bytes(out[8..12].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(out[12..16].try_into().unwrap()), 64, "aligned entry size");
        assert_eq!(u32::from_le_bytes(out[12 + 0x14..12 + 0x18].try_into().unwrap()), 35, "unpadded frame.len()");
        assert_eq!(u32::from_le_bytes(out[12 + 0x18..12 + 0x1C].try_into().unwrap()), 0x1C);
        assert_eq!(&out[12 + 0x1C..12 + 0x1C + 35], &frame1[..]);
        assert_eq!(out[12 + 0x1C + 35], 0, "padding byte zeroed");

        // Overflow beacon must still be present for the next scan!
        assert_eq!(client.services.uds.beacons.len(), 1);
        assert_eq!(run_scan(&mut client, &client_buffer, 200, 0, BROADCAST, 0, 0), 0);
        let mut out2 = vec![0u8; 200];
        client.memory.read_bytes(0x0800_1000, &mut out2);
        assert_eq!(u32::from_le_bytes(out2[8..12].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(out2[12..16].try_into().unwrap()), 68);
        assert_eq!(u32::from_le_bytes(out2[12 + 0x14..12 + 0x18].try_into().unwrap()), 37);
        assert!(client.services.uds.beacons.is_empty());
    }

    /// BLOCKER-3: ConnectNetwork2 timeout resolves cleanly and a late Welcome never corrupts guest TLS.
    #[test]
    fn connect_timeout_ignores_late_welcome_without_corrupting_tls() {
        let (first, second) = Link::pair();
        let (mut host, _) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut client, &client_buffer, 'C');

        let host_mac = host.room.as_ref().unwrap().mac();
        let network = make_network(0xABCD, 1, 0x2233_4455, 11);
        connect_client(&mut client, &client_buffer, host_mac, &network, b"pw", 1);
        assert_eq!(client.services.uds.status.status, CONNECTING);
        // Kernel wait has no independent timeout (`wakeup_at == None`)
        assert_eq!(client.kernel.current().unwrap().wakeup_at, None);

        // Advance past JOIN_NANOS and tick -> timeout wins cleanly.
        client.cpu.cycles += nanos_to_ticks(JOIN_NANOS);
        tick(&mut client);
        assert_eq!(client.services.uds.status.status, NOT_CONNECTED);
        assert_eq!(
            client_buffer.get(&mut client.memory, 1),
            result(TIMEOUT, Summary::Canceled, Level::Status)
        );

        // Simulate the guest thread waking up and reusing its TLS command buffer.
        client_buffer.set(&mut client.memory, 0, 0xDEAD_BEEF);
        client_buffer.set(&mut client.memory, 1, 0xCAFE_BABE);

        // Now a late NodeMap + EAPoL_Logoff arrives from the host.
        let client_mac = client.room.as_ref().unwrap().mac();
        let node_map = encode_node_map(&[
            NodeMapEntry { mac: host_mac, node_id: 1 },
            NodeMapEntry { mac: client_mac, node_id: 2 },
        ]);
        let mut nodes = [EapolNodeInfo::default(); FRAME_MAX_NODES];
        nodes[0] = EapolNodeInfo { network_node_id: 1, ..Default::default() };
        nodes[1] = EapolNodeInfo { network_node_id: 2, ..Default::default() };
        let late_logoff = EapolLogoff {
            assigned_node_id: 2,
            client_mac,
            connected_nodes: 2,
            max_nodes: 4,
            nodes,
        }
        .encode_packet();
        send_frame(&host, client_mac, WifiPacketType::NodeMap, 11, &node_map);
        send_frame(&host, client_mac, WifiPacketType::Data, 11, &late_logoff);
        settle(&mut [&mut host, &mut client]);

        // TLS must be completely untouched and client must remain NOT_CONNECTED.
        assert_eq!(client_buffer.get(&mut client.memory, 0), 0xDEAD_BEEF);
        assert_eq!(client_buffer.get(&mut client.memory, 1), 0xCAFE_BABE);
        assert_eq!(client.services.uds.status.status, NOT_CONNECTED);
    }

    /// BLOCKER-4 + MEDIUM-7 + HIGH-4: multiple queued packets re-signal bind.event,
    /// empty PullPacket does not zero room bytes, and oversized payload returns TOO_LARGE.
    #[test]
    fn bind_resignals_on_queued_packets_and_empty_pull_does_not_zero() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client, &client_buffer, 'C');

        let network = make_network(0xABCD, 1, 0x5566_7788, 11);
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"pw"), 0);
        connect_client(&mut client, &client_buffer, host.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        settle(&mut [&mut host, &mut client]);

        assert_eq!(request(&mut client, &client_buffer, &[0x0012_0100, 1, 0x5F4, 1, BROADCAST_NODE as u32]), 0);
        let bind_event = client.services.uds.binds[0].event;

        // Send two packets from host before client pulls either.
        host.memory.write_bytes(0x0800_0800, b"first!");
        assert_eq!(request(&mut host, &host_buffer, &[0x0017_0182, 0, BROADCAST_NODE as u32, 1, 2, 6, 0, Descriptor::static_buffer(6, 0), 0x0800_0800]), 0);
        host.memory.write_bytes(0x0800_0800, b"second_pkt");
        assert_eq!(request(&mut host, &host_buffer, &[0x0017_0182, 0, BROADCAST_NODE as u32, 1, 3, 10, 0, Descriptor::static_buffer(10, 0), 0x0800_0800]), 0);
        settle(&mut [&mut host, &mut client]);

        // Simulate WaitSynchronization consuming the OneShot signal.
        if let Some(KObject::Event(ev)) = client.kernel.objects.get_mut(bind_event) {
            assert!(ev.signaled);
            ev.signaled = false;
        }

        // Pull first packet -> event MUST be re-signaled because packet #2 is still queued!
        assert_eq!(request(&mut client, &client_buffer, &[0x0014_00C0, 1, 0x172, 0x5C8]), 0);
        assert_eq!(client_buffer.get(&mut client.memory, 2), 6);
        let signaled = matches!(client.kernel.objects.get(bind_event), Some(KObject::Event(ev)) if ev.signaled);
        assert!(signaled, "bind.event must be re-signaled while queue is non-empty");

        // Trying to pull 10-byte packet with buffer_words=2 (room=8) must return TOO_LARGE without popping.
        assert_eq!(
            request(&mut client, &client_buffer, &[0x0014_00C0, 1, 2, 0x5C8]),
            result(TOO_LARGE, Summary::WrongArgument, Level::Usage)
        );
        assert_eq!(client.services.uds.binds[0].queue.len(), 1);

        // Consume signal and pull second packet -> queue empty so event stays unsignaled.
        if let Some(KObject::Event(ev)) = client.kernel.objects.get_mut(bind_event) {
            ev.signaled = false;
        }
        assert_eq!(request(&mut client, &client_buffer, &[0x0014_00C0, 1, 0x172, 0x5C8]), 0);
        assert_eq!(client_buffer.get(&mut client.memory, 2), 10);
        let signaled = matches!(client.kernel.objects.get(bind_event), Some(KObject::Event(ev)) if ev.signaled);
        assert!(!signaled, "bind.event should not re-signal when queue drains");

        // Sentinel in static buffer must NOT be zeroed by an empty PullPacket (MEDIUM-7).
        client.memory.write_bytes(0x0800_3000, &[0x5A; 16]);
        assert_eq!(request(&mut client, &client_buffer, &[0x0014_00C0, 1, 0x172, 0x5C8]), 0);
        assert_eq!(client_buffer.get(&mut client.memory, 2), 0);
        let mut after = [0u8; 16];
        client.memory.read_bytes(0x0800_3000, &mut after);
        assert_eq!(after, [0x5A; 16]);
    }

    /// BLOCKER-5: ghost peer pruning on drop & disconnect_room cleanly fire LOST.
    #[test]
    fn ghost_peer_pruning_and_disconnect_room_fire_lost() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client, &client_buffer, 'C');

        let network = make_network(0xABCD, 1, 0x1020_3040, 11);
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"pw"), 0);
        connect_client(&mut client, &client_buffer, host.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        settle(&mut [&mut host, &mut client]);
        assert_eq!(host.services.uds.status.total, 2);

        // Simulate abrupt room drop on client (no Wireless::Leave sent).
        client.room = None;
        settle(&mut [&mut host, &mut client]);

        // Host must prune the ghost peer via member_macs(), and client must transition to NOT_CONNECTED/LOST.
        assert_eq!(host.services.uds.status.total, 1);
        assert_eq!(client.services.uds.status.status, NOT_CONNECTED);
        assert_eq!(client.services.uds.status.reason, LOST);

        // Now test disconnect_room on an active host.
        let (first2, second2) = Link::pair();
        let (mut host2, host_buffer2) = console(first2);
        let (mut client2, client_buffer2) = console(second2);
        initialize(&mut host2, &host_buffer2, 'H');
        initialize(&mut client2, &client_buffer2, 'C');
        assert_eq!(host_network(&mut host2, &host_buffer2, &network, b"pw"), 0);
        connect_client(&mut client2, &client_buffer2, host2.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        settle(&mut [&mut host2, &mut client2]);
        assert_eq!(client2.services.uds.status.status, CLIENT);

        disconnect_room(&mut host2);
        assert_eq!(host2.services.uds.status.status, NOT_CONNECTED);
        assert_eq!(host2.services.uds.status.reason, LOST);
        settle(&mut [&mut host2, &mut client2]);
        assert_eq!(client2.services.uds.status.status, NOT_CONNECTED);
        assert_eq!(client2.services.uds.status.reason, LOST);
    }

    /// BLOCKER-6: CreateNetwork2 assigns non-zero network_id when guest passes 0,
    /// and rejects hosting while already connected.
    #[test]
    fn create_network_assigns_nonzero_id_and_rejects_duplicate_host() {
        let (first, _second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        initialize(&mut host, &host_buffer, 'H');

        let network = make_network(0xABCD, 1, 0, 11);
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"pw"), 0);
        assert_ne!(host.services.uds.network_id(), 0);

        // Second CreateNetwork2 while already HOST must fail with WRONG_STATUS.
        assert_eq!(
            host_network(&mut host, &host_buffer, &network, b"pw"),
            result(WRONG_STATUS, Summary::InvalidState, Level::Status)
        );
    }

    /// HIGH-3: SetApplicationData is host-only and propagates to connected clients.
    #[test]
    fn set_application_data_host_only_and_propagates_to_client() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client, &client_buffer, 'C');

        let network = make_network(0xABCD, 1, 0x3344_5566, 11);
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"pw"), 0);
        connect_client(&mut client, &client_buffer, host.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        settle(&mut [&mut host, &mut client]);

        // Client calling SetApplicationData must fail with WRONG_STATUS.
        client.memory.write_bytes(0x0800_0900, b"nope");
        assert_eq!(
            request(&mut client, &client_buffer, &[0x0010_0042, 4, Descriptor::static_buffer(4, 0), 0x0800_0900]),
            result(WRONG_STATUS, Summary::InvalidState, Level::Status)
        );

        // Host updates application data -> client receives it via fresh beacon.
        host.memory.write_bytes(0x0800_0900, b"lobby-ready-v2");
        assert_eq!(
            request(&mut host, &host_buffer, &[0x0010_0042, 14, Descriptor::static_buffer(14, 0), 0x0800_0900]),
            0
        );
        settle(&mut [&mut host, &mut client]);

        // Client reads back updated appdata via GetApplicationData.
        assert_eq!(request(&mut client, &client_buffer, &[0x0011_0040, 4]), result(TOO_LARGE, Summary::WrongArgument, Level::Usage));
        assert_eq!(request(&mut client, &client_buffer, &[0x0011_0040, 0xC8]), 0);
        assert_eq!(client_buffer.get(&mut client.memory, 2), 14);
        let mut got = [0u8; 14];
        client.memory.read_bytes(0x0800_3000, &mut got);
        assert_eq!(&got, b"lobby-ready-v2");
    }

    /// HIGH-5: spoofed source node_id in Wireless::Data is rejected.
    #[test]
    fn spoofed_source_node_id_in_data_is_rejected() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client, &client_buffer, 'C');

        let network = make_network(0xABCD, 1, 0x7788_99AA, 11);
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"pw"), 0);
        connect_client(&mut client, &client_buffer, host.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        settle(&mut [&mut host, &mut client]);

        assert_eq!(request(&mut host, &host_buffer, &[0x0012_0100, 1, 0x5F4, 1, BROADCAST_NODE as u32]), 0);

        // Client (node 2) sends a forged packet claiming `from: 1` (host) or `from: 3`.
        let forged = encode_secure_data_packet(1, 0, HOST_NODE, 3, b"spoofed").unwrap();
        send_frame(&client, host.room.as_ref().unwrap().mac(), WifiPacketType::Data, 11, &forged);
        settle(&mut [&mut host, &mut client]);

        assert!(host.services.uds.binds[0].queue.is_empty(), "spoofed node_id must be dropped");
    }

    /// HIGH-1 + HIGH-2: wlan_comm_id filters unrelated titles while allowing KIU USA <-> EUR,
    /// and beacons expire after 3 seconds.
    #[test]
    fn wlan_comm_id_filtering_kiu_cross_region_and_expiry() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client, &client_buffer, 'C');

        // Host creates a KIU USA network on channel 6.
        let usa_net = make_network(KIU_COMM_ID_USA, 3, 0x1234_5678, 6);
        assert_eq!(host_network(&mut host, &host_buffer, &usa_net, b"pw"), 0);
        settle(&mut [&mut host, &mut client]);

        // Unrelated title comm_id must NOT match (beacon remains queued!).
        assert_eq!(run_scan(&mut client, &client_buffer, 0x1000, 0, BROADCAST, 0x0009_9999, 3), 0);
        let mut out = vec![0u8; 0x20];
        client.memory.read_bytes(0x0800_1000, &mut out);
        assert_eq!(u32::from_le_bytes(out[8..12].try_into().unwrap()), 0);
        assert_eq!(client.services.uds.beacons.len(), 1);

        // Wrong channel mask (channel 1 only, bit 0) must NOT match channel 6.
        assert_eq!(run_scan(&mut client, &client_buffer, 0x1000, 1 << 0, BROADCAST, KIU_COMM_ID_EUR, 3), 0);
        client.memory.read_bytes(0x0800_1000, &mut out);
        assert_eq!(u32::from_le_bytes(out[8..12].try_into().unwrap()), 0);

        // KIU EUR comm_id + channel 6 bit (1 << 5) MUST match KIU USA!
        assert_eq!(run_scan(&mut client, &client_buffer, 0x1000, 1 << 5, BROADCAST, KIU_COMM_ID_EUR, 3), 0);
        client.memory.read_bytes(0x0800_1000, &mut out);
        assert_eq!(u32::from_le_bytes(out[8..12].try_into().unwrap()), 1);

        // Fresh beacon expires after BEACON_EXPIRY_NANOS (3s).
        let now = client.cpu.cycles;
        client.services.uds.beacons.push_back(Beacon {
            mac: host.room.as_ref().unwrap().mac(),
            channel: 6,
            frame: beacon(&host.services.uds.network, &host.services.uds.peers),
            received_at: now,
        });
        client.cpu.cycles = now + nanos_to_ticks(BEACON_EXPIRY_NANOS) + 1;
        tick(&mut client);
        assert!(client.services.uds.beacons.is_empty(), "stale beacon must expire after 3s");
    }

    /// MEDIUM-1 + MEDIUM-3 + HIGH-8: Unbind replies with 4 output words,
    /// bind event refcounts do not leak, and network attributes refuse joins.
    #[test]
    fn unbind_four_word_reply_refcount_cleanup_and_network_attributes() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client, &client_buffer, 'C');

        // Bind, overwrite same id, then Unbind -> verify 4-word reply Header(0x0013, 5, 0)
        // and verify kernel event objects are released cleanly.
        assert_eq!(request(&mut host, &host_buffer, &[0x0012_0100, 1, 0x5F4, 1, BROADCAST_NODE as u32]), 0);
        let first_handle = host_buffer.get(&mut host.memory, 3);
        let first_event = host.services.uds.binds[0].event;
        assert_eq!(host.kernel.objects.refcount(first_event), 2);

        // Replacing bind id 1 releases the service's ref on the first event.
        assert_eq!(request(&mut host, &host_buffer, &[0x0012_0100, 1, 0x5F4, 2, BROADCAST_NODE as u32]), 0);
        assert_eq!(host.kernel.objects.refcount(first_event), 1);
        host.kernel.handles.close(&mut host.kernel.objects, first_handle);
        assert_eq!(host.kernel.objects.refcount(first_event), 0);

        let second_handle = host_buffer.get(&mut host.memory, 3);
        let second_event = host.services.uds.binds[0].event;
        assert_eq!(request(&mut host, &host_buffer, &[0x0013_0040, 1]), 0);
        assert_eq!(host_buffer.get(&mut host.memory, 0), Header::new(0x0013, 5, 0).0);
        assert_eq!(host.kernel.objects.refcount(second_event), 1);
        host.kernel.handles.close(&mut host.kernel.objects, second_handle);
        assert_eq!(host.kernel.objects.refcount(second_event), 0);

        // Host network with DisableConnectClients attribute set via UpdateNetworkAttribute.
        let network = make_network(0xABCD, 1, 0xAABB_CCDD, 11);
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"pw"), 0);
        assert_eq!(request(&mut host, &host_buffer, &[0x0007_0080, ATTR_DISABLE_CONNECT_CLIENTS as u32, 1]), 0);

        // Client join must be refused.
        connect_client(&mut client, &client_buffer, host.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        settle(&mut [&mut host, &mut client]);
        assert_eq!(client.services.uds.status.status, NOT_CONNECTED);
        assert_eq!(
            client_buffer.get(&mut client.memory, 1),
            result(NOT_AUTHORIZED, Summary::Canceled, Level::Status)
        );
    }

    /// MEDIUM-4 + MEDIUM-5 + LOW-2: spectators receive Leave on DestroyNetwork,
    /// save-state load cleans up stale sessions, and invalid SendTo channel/flags fail.
    #[test]
    fn spectators_receive_leave_savestate_cleans_up_and_send_to_validates() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut spectator, spec_buffer) = console(second);
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut spectator, &spec_buffer, 'S');

        let network = make_network(0xABCD, 1, 0xCAFE_1234, 11);
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"pw"), 0);
        // Connect as spectator (type == 2).
        connect_client(&mut spectator, &spec_buffer, host.room.as_ref().unwrap().mac(), &network, b"pw", 2);
        settle(&mut [&mut host, &mut spectator]);
        assert_eq!(spectator.services.uds.status.status, SPECTATOR);
        assert_eq!(host.services.uds.spectators.len(), 1);

        // Invalid SendTo channel == 0 and conflicting flags (0x06) must be rejected.
        assert_eq!(
            request(&mut host, &host_buffer, &[0x0017_0182, 0, BROADCAST_NODE as u32, 0, 1, 4, 0, Descriptor::static_buffer(4, 0), 0x0800_0800]),
            result(NOT_AUTHORIZED, Summary::WrongArgument, Level::Usage)
        );
        assert_eq!(
            request(&mut host, &host_buffer, &[0x0017_0182, 0, BROADCAST_NODE as u32, 1, 1, 4, 0x06, Descriptor::static_buffer(4, 0), 0x0800_0800]),
            result(NOT_AUTHORIZED, Summary::WrongArgument, Level::Usage)
        );

        // Save state while spectator is connected, then destroy host network so spectator receives Leave.
        let saved = spectator.save_state().unwrap();
        assert_eq!(request(&mut host, &host_buffer, &[0x0008_0000]), 0);
        settle(&mut [&mut host, &mut spectator]);
        assert_eq!(spectator.services.uds.status.status, NOT_CONNECTED);
        assert_eq!(spectator.services.uds.status.reason, LOST);

        // Loading the savestate must NOT resurrect a stale SPECTATOR session.
        spectator.load_state(&saved).unwrap();
        assert_eq!(spectator.services.uds.status.status, NOT_CONNECTED);
        assert_eq!(spectator.services.uds.status.reason, LOST);
    }

    /// HIGH #4 + HIGH #5: uninitialized `0x000F`/`0x001E` return `WRONG_STATUS`
    /// without parking the calling thread, and `0x000F` is rejected while HOST or joining.
    #[test]
    fn uninitialized_and_conflicting_states_return_wrong_status() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut client, client_buffer) = console(second);

        // Before Initialize, 0x000F and 0x001E must fail immediately with WRONG_STATUS
        // and leave the calling thread runnable (never parked in WaitSync).
        assert_eq!(
            run_scan(&mut client, &client_buffer, 0x1000, 0, BROADCAST, 0, 0),
            result(WRONG_STATUS, Summary::InvalidState, Level::Status)
        );
        assert!(client.services.uds.scanning.is_none());
        assert_ne!(client.kernel.current().unwrap().status, ThreadStatus::WaitSync);

        let network = make_network(0xABCD, 1, 0x9988_7766, 11);
        connect_client(&mut client, &client_buffer, host.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        assert_eq!(
            client_buffer.get(&mut client.memory, 1),
            result(WRONG_STATUS, Summary::InvalidState, Level::Status)
        );
        assert!(client.services.uds.joining.is_none());
        assert_ne!(client.kernel.current().unwrap().status, ThreadStatus::WaitSync);

        // Once initialized: HOST rejects 0x000F, and CONNECTING/joining rejects 0x000F.
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client, &client_buffer, 'C');
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"pw"), 0);
        assert_eq!(
            run_scan(&mut host, &host_buffer, 0x1000, 0, BROADCAST, 0, 0),
            result(WRONG_STATUS, Summary::InvalidState, Level::Status)
        );

        // Start a ConnectNetwork2 (not yet answered) -> 0x000F rejected with WRONG_STATUS.
        connect_client(&mut client, &client_buffer, host.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        assert!(client.services.uds.joining.is_some());
        assert_eq!(
            run_scan(&mut client, &client_buffer, 0x1000, 0, BROADCAST, 0, 0),
            result(WRONG_STATUS, Summary::InvalidState, Level::Status)
        );
    }

    /// MEDIUM #6: `0x000F` `input_event` cancels an active scan early (and finishes
    /// immediately if already signaled), consuming OneShot signal and releasing refs.
    #[test]
    fn scan_input_event_cancels_early_and_releases_refcount() {
        let (first, second) = Link::pair();
        let (_unused, _) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut client, &client_buffer, 'C');

        let (cancel_obj, cancel_handle) = client.kernel.create_event(ResetType::OneShot, "scan cancel");
        assert_eq!(client.kernel.objects.refcount(cancel_obj), 1);

        let build_scan = |handle: u32| {
            let mut scan = vec![0x000F_0404, 0x1000];
            scan.extend([0u32; 13]);
            scan[4] = 0xFFFF_FFFF;
            scan[5] = 0xFFFF;
            scan.extend([0, 0, Descriptor::handles(1), handle, (0x1000 << 4) | 12, 0x0800_1000]);
            scan
        };

        // Case 1: signaled mid-scan before SCAN_NANOS elapses.
        request(&mut client, &client_buffer, &build_scan(cancel_handle));
        assert!(client.services.uds.scanning.is_some());
        assert_eq!(client.kernel.objects.refcount(cancel_obj), 2);

        // Signal cancel_event without advancing cycles to `until`.
        client.kernel.signal_event(cancel_obj);
        tick(&mut client);
        assert!(client.services.uds.scanning.is_none(), "scan must finish early on input_event");
        assert_eq!(client_buffer.get(&mut client.memory, 1), 0);
        assert_eq!(client.kernel.objects.refcount(cancel_obj), 1, "cancel_event ref must be released");
        let still_signaled = matches!(client.kernel.objects.get(cancel_obj), Some(KObject::Event(ev)) if ev.signaled);
        assert!(!still_signaled, "OneShot cancel_event must be consumed");

        // Case 2: already signaled before calling 0x000F -> completes synchronously without waiting.
        client.kernel.signal_event(cancel_obj);
        assert_eq!(request(&mut client, &client_buffer, &build_scan(cancel_handle)), 0);
        assert!(client.services.uds.scanning.is_none());
        assert_eq!(client.kernel.objects.refcount(cancel_obj), 1);
        let still_signaled = matches!(client.kernel.objects.get(cancel_obj), Some(KObject::Event(ev)) if ev.signaled);
        assert!(!still_signaled);
    }

    /// MEDIUM #7 + LOW #11: `load_state` sends `Wireless::Leave` to live peers before
    /// overwriting state, drains stale room inbox packets, and beacon appdata refresh
    /// ignores beacons whose `network_id` does not match the connected network.
    #[test]
    fn load_state_sends_leave_drains_inbox_and_beacon_checks_network_id() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client, &client_buffer, 'C');

        // Save client's clean disconnected state before joining.
        let clean_state = client.save_state().unwrap();

        let network = make_network(0xABCD, 1, 0x1357_2468, 11);
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"pw"), 0);
        connect_client(&mut client, &client_buffer, host.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        settle(&mut [&mut host, &mut client]);
        assert_eq!(host.services.uds.status.total, 2);

        // Set real appdata on host -> client receives it.
        host.memory.write_bytes(0x0800_0900, b"good-data");
        assert_eq!(
            request(&mut host, &host_buffer, &[0x0010_0042, 9, Descriptor::static_buffer(9, 0), 0x0800_0900]),
            0
        );
        settle(&mut [&mut host, &mut client]);

        // Inject a beacon from the host MAC with a DIFFERENT network_id -> must NOT overwrite appdata.
        let mut bogus_net = make_network(0xABCD, 1, 0xDEAD_BEEF, 11);
        bogus_net[0x3F] = 5;
        bogus_net[0x40..0x45].copy_from_slice(b"bogus");
        let bogus_frame = beacon(&bogus_net, &host.services.uds.peers);
        send_frame(&host, client.room.as_ref().unwrap().mac(), WifiPacketType::Beacon, 11, &bogus_frame);
        settle(&mut [&mut host, &mut client]);
        assert_eq!(request(&mut client, &client_buffer, &[0x0011_0040, 0xC8]), 0);
        assert_eq!(client_buffer.get(&mut client.memory, 2), 9);
        let mut got = [0u8; 9];
        client.memory.read_bytes(0x0800_3000, &mut got);
        assert_eq!(&got, b"good-data");

        // Queue a stale packet to client's room inbox right before client loads `clean_state`.
        send_frame(
            &host,
            client.room.as_ref().unwrap().mac(),
            WifiPacketType::NodeMap,
            11,
            &encode_node_map(&[]),
        );
        std::thread::sleep(std::time::Duration::from_millis(20));

        // Load the saved state while client is actively connected -> host MUST receive Leave,
        // and client's stale room inbox MUST be drained.
        client.load_state(&clean_state).unwrap();
        assert!(client.room.as_ref().unwrap().receive().is_empty(), "stale inbox must be drained on load_state");
        settle(&mut [&mut host, &mut client]);
        assert_eq!(host.services.uds.status.total, 1, "host must receive Wireless::Leave from pre-load disconnect");
    }

    /// HIGH #2: Dropping a `System` while connected to a room calls
    /// `uds::disconnect_room` so peers receive `Wireless::Leave` immediately.
    #[test]
    fn dropping_system_sends_leave_to_peers() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client, &client_buffer, 'C');

        let network = make_network(0xCAFE, 1, 0x2468_1357, 11);
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"pw"), 0);
        connect_client(&mut client, &client_buffer, host.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        settle(&mut [&mut host, &mut client]);
        assert_eq!(host.services.uds.status.total, 2);

        // Drop client while keeping its Link's room alive (only client System drops).
        drop(client);
        settle(&mut [&mut host]);
        assert_eq!(host.services.uds.status.total, 1, "host must drop client after System::drop sends Leave");

        // Now test host drop notifying a connected client.
        let (third, fourth) = Link::pair();
        let (mut host2, host2_buffer) = console(third);
        let (mut client2, client2_buffer) = console(fourth);
        initialize(&mut host2, &host2_buffer, 'H');
        initialize(&mut client2, &client2_buffer, 'C');
        assert_eq!(host_network(&mut host2, &host2_buffer, &network, b"pw"), 0);
        connect_client(&mut client2, &client2_buffer, host2.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        settle(&mut [&mut host2, &mut client2]);
        assert_eq!(client2.services.uds.status.status, CLIENT);

        drop(host2);
        settle(&mut [&mut client2]);
        assert_eq!(client2.services.uds.status.status, NOT_CONNECTED, "client must disconnect after host System::drop sends Leave");
    }

    /// LOW #3: `SharedPage[0x60..0x66]` MAC syncs to the active room MAC on
    /// `sync_shared_page_mac` / online `tick`, and restores to `cfg::console_mac`
    /// on `disconnect_room`, `end_after_load`, and offline `tick`.
    #[test]
    fn shared_page_mac_syncs_and_restores_console_mac() {
        let (first, _second) = Link::pair();
        let room_mac = first.mac();
        let (mut system, _buffer) = console(first);
        system.config.console_id = 0x5A4B_0000_0000_0042;
        let console_mac = crate::services::cfg::console_mac(system.config.console_id);
        assert_ne!(room_mac, console_mac);

        let read_mac = |sys: &mut System| -> [u8; 6] {
            sys.memory.phys.shared_page_mut()[0x60..0x66].try_into().unwrap()
        };

        // Immediate sync via sync_shared_page_mac (called by link_room).
        sync_shared_page_mac(&mut system);
        assert_eq!(read_mac(&mut system), room_mac);

        // disconnect_room restores console_mac even while `system.room` is still attached.
        disconnect_room(&mut system);
        assert_eq!(read_mac(&mut system), console_mac);

        // Online tick re-applies room_mac.
        tick(&mut system);
        assert_eq!(read_mac(&mut system), room_mac);

        // Offline tick restores console_mac once room is detached.
        system.room = None;
        tick(&mut system);
        assert_eq!(read_mac(&mut system), console_mac);

        // end_after_load restores console_mac when offline (e.g. stale room MAC from save state).
        crate::memory::config::set_mac_address(system.memory.phys.shared_page_mut(), room_mac);
        assert_eq!(read_mac(&mut system), room_mac);
        end_after_load(&mut system);
        assert_eq!(read_mac(&mut system), console_mac);
    }

    #[test]
    fn azahar_interop_6byte_auth_zero_mac_logoff_and_host_relayed_data() {
        let server = crate::room::Server::start(0, "Azahar UDS", "", 8).unwrap();
        let addr = format!("127.0.0.1:{}", server.port());
        let conn1 = crate::room::Connection::join(&addr, "Host", "").unwrap();
        let conn2 = crate::room::Connection::join(&addr, "Client2", "").unwrap();
        let conn3 = crate::room::Connection::join(&addr, "Azahar3", "").unwrap();
        for _ in 0..200 {
            if conn1.members().len() == 3
                && conn2.members().len() == 3
                && conn3.members().len() == 3
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (mut host, host_buffer) = console(conn1.link());
        let (mut client2, client2_buffer) = console(conn2.link());
        let (mut azahar3, azahar3_buffer) = console(conn3.link());
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client2, &client2_buffer, '2');
        initialize(&mut azahar3, &azahar3_buffer, '3');

        let host_mac = host.room.as_ref().unwrap().mac();
        let client2_mac = client2.room.as_ref().unwrap().mac();
        let network = make_network(KIU_COMM_ID_USA, 3, 0xCAFE_BEEF, 11);
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"secret-pw"), 0);
        settle(&mut [&mut host, &mut client2, &mut azahar3]);

        // (a) Wrong passphrase with IE tag is still rejected, while 6-byte Azahar SEQ1 (no IE tag)
        //     is accepted by the passphrase-protected host.
        let mut seen_net = network.clone();
        seen_net[0..6].copy_from_slice(&host_mac);
        connect_client(&mut azahar3, &azahar3_buffer, host_mac, &seen_net, b"wrong", 1);
        settle(&mut [&mut host, &mut azahar3]);
        assert_eq!(azahar3.services.uds.status.status, NOT_CONNECTED);

        // Simulate Azahar sending 6-byte AuthenticationFrame SEQ1 (no passphrase hash IE).
        connect_client(&mut client2, &client2_buffer, host_mac, &seen_net, b"secret-pw", 1);
        settle(&mut [&mut host, &mut client2]);
        assert_eq!(client2.services.uds.status.status, CLIENT);
        assert_eq!(client2.services.uds.status.node_id, 2);

        // Send raw 6-byte Authentication SEQ1 + EAPoL_Start from azahar3 -> completes node 3 join.
        send_frame(
            &azahar3,
            host_mac,
            WifiPacketType::Authentication,
            11,
            &AuthenticationFrame::seq1(None).to_bytes(),
        );
        let start3 = EapolStart {
            assoc_id: 3,
            conn_type: EapolConnectionType::Client,
            node: EapolNodeInfo { friend_code_seed: 0x9999, ..Default::default() },
        }
        .encode_packet();
        send_frame(&azahar3, host_mac, WifiPacketType::Data, 11, &start3);
        settle(&mut [&mut host, &mut client2, &mut azahar3]);
        assert_eq!(host.services.uds.status.total, 3);
        assert_eq!(client2.services.uds.status.total, 3);

        // (c) Verify beacon Tag 24 payload is encrypted (doesn't expose plaintext friend_code_seed)
        //     and round-trips via GetNodeInformationList.
        let frame = beacon(&host.services.uds.network, &host.services.uds.peers);
        let tag24_pos = frame.windows(6).position(|w| w[0] == 0xDD && w[2..6] == [0x00, 0x1F, 0x32, 24]).unwrap();
        let tag24_len = frame[tag24_pos + 1] as usize;
        let tag24_body = &frame[tag24_pos + 2..tag24_pos + 2 + tag24_len];
        let seed_bytes = 0x1234_5678u64.to_be_bytes();
        assert!(!tag24_body.windows(8).any(|w| w == seed_bytes), "beacon Tag 24 must be AES-CTR encrypted");
        client2.memory.write_bytes(0x0800_0000, &seen_net);
        client2.memory.write_bytes(0x0800_0400, tag24_body);
        assert_eq!(
            request(
                &mut client2,
                &client2_buffer,
                &[
                    0x001F_0006,
                    Descriptor::static_buffer(NETWORK_SIZE as u32, 1),
                    0x0800_0000,
                    Descriptor::static_buffer(tag24_body.len() as u32, 2),
                    0x0800_0400,
                    Descriptor::static_buffer(0, 3),
                    0x0800_0600,
                ],
            ),
            0
        );
        let mut decoded_nodes = [0u8; 0x80];
        client2.memory.read_bytes(0x0800_3000, &mut decoded_nodes);
        assert_eq!(u64::from_le_bytes(decoded_nodes[0..8].try_into().unwrap()), 0x1234_5678);

        // (b) Azahar EAPoL_Logoff with `client_mac == [0; 6]` completes a joining client.
        let (pair_host, pair_client) = Link::pair();
        let (mut azahar_host, _) = console(pair_host);
        let (mut azahar_joiner, azahar_joiner_buf) = console(pair_client);
        initialize(&mut azahar_joiner, &azahar_joiner_buf, '4');
        let az_host_mac = azahar_host.room.as_ref().unwrap().mac();
        let az_joiner_mac = azahar_joiner.room.as_ref().unwrap().mac();
        connect_client(&mut azahar_joiner, &azahar_joiner_buf, az_host_mac, &seen_net, b"", 1);
        assert_eq!(azahar_joiner.services.uds.status.status, CONNECTING);
        let nmap4 = encode_node_map(&[
            NodeMapEntry { mac: az_host_mac, node_id: 1 },
            NodeMapEntry { mac: az_joiner_mac, node_id: 2 },
        ]);
        let mut nodes4 = [EapolNodeInfo::default(); FRAME_MAX_NODES];
        nodes4[0] = EapolNodeInfo { network_node_id: 1, ..Default::default() };
        nodes4[1] = EapolNodeInfo { network_node_id: 2, ..Default::default() };
        let zero_mac_logoff = EapolLogoff {
            assigned_node_id: 2,
            client_mac: [0; 6],
            connected_nodes: 2,
            max_nodes: 4,
            nodes: nodes4,
        }
        .encode_packet();
        send_frame(&azahar_host, az_joiner_mac, WifiPacketType::NodeMap, 11, &nmap4);
        send_frame(&azahar_host, az_joiner_mac, WifiPacketType::Data, 11, &zero_mac_logoff);
        settle(&mut [&mut azahar_host, &mut azahar_joiner]);
        assert_eq!(azahar_joiner.services.uds.status.status, CLIENT);
        assert_eq!(azahar_joiner.services.uds.status.node_id, 2);

        // (d) & (e) Zakuro host relays unicast node 2 -> node 3 SecureData sent to AP (`host_mac`),
        //     direct SendTo(3) reaches node 3 directly, and client2 accepts host-relayed packets.
        assert_eq!(request(&mut client2, &client2_buffer, &[0x0012_0100, 1, 0x5F4, 2, BROADCAST_NODE as u32]), 0);
        // Drain prior control frames from azahar3's room inbox so we only inspect relayed data.
        let _ = azahar3.room.as_ref().unwrap().receive();
        client2.memory.write_bytes(0x0800_0800, b"c2-to-c3");
        assert_eq!(
            request(&mut client2, &client2_buffer, &[0x0017_0182, 0, 3, 2, 3, 8, 0, Descriptor::static_buffer(8, 0), 0x0800_0800]),
            0
        );
        // Also send a node 2 -> node 3 SecureData to `host_mac` to exercise AP relay on host.
        let via_ap = encode_secure_data_packet(2, 8, 3, 2, b"ap-relay").unwrap();
        send_frame(&client2, host_mac, WifiPacketType::Data, 11, &via_ap);
        // Meanwhile, simulate host relaying a SecureData from node 3 to client2 (node 2).
        let relayed_from_host = encode_secure_data_packet(2, 7, 2, 3, b"relayed-3").unwrap();
        send_frame(&host, client2_mac, WifiPacketType::Data, 11, &relayed_from_host);
        settle(&mut [&mut host, &mut client2]);

        assert_eq!(request(&mut client2, &client2_buffer, &[0x0014_00C0, 1, 0x172, 0x5C8]), 0);
        assert_eq!(client2_buffer.get(&mut client2.memory, 2), 9);
        assert_eq!(client2_buffer.get(&mut client2.memory, 3), 3);
        let mut got = [0u8; 9];
        client2.memory.read_bytes(0x0800_3000, &mut got);
        assert_eq!(&got, b"relayed-3");

        // Verify azahar3's raw room inbox received both direct `c2-to-c3` and host-relayed `ap-relay`.
        let azahar3_msgs = azahar3.room.as_ref().unwrap().receive();
        assert!(
            azahar3_msgs.iter().any(|(from, body)| {
                *from == client2_mac
                    && matches!(
                        decode_envelope(body),
                        Some((WifiPacketType::Data, 11, p))
                            if matches!(decode_data_frame(p), Some(DataFrame::SecureData(h, b)) if h.src_node_id == 2 && h.dest_node_id == 3 && b == b"c2-to-c3")
                    )
            }),
            "direct SendTo(3) must reach node 3"
        );
        assert!(
            azahar3_msgs.iter().any(|(from, body)| {
                *from == host_mac
                    && matches!(
                        decode_envelope(body),
                        Some((WifiPacketType::Data, 11, p))
                            if matches!(decode_data_frame(p), Some(DataFrame::SecureData(h, b)) if h.src_node_id == 2 && h.dest_node_id == 3 && b == b"ap-relay")
                    )
            }),
            "host must relay client-2 unicast SecureData sent via AP to client-3"
        );
    }

    #[test]
    fn solo_local_only_hosts_with_non_zero_network_id_and_destroys_cleanly() {
        let (mut host, host_buffer) = console(Link::local_only());
        initialize(&mut host, &host_buffer, 'S');
        let mut network = vec![0u8; NETWORK_SIZE];
        network[0x10..0x14].copy_from_slice(&0xCAFEu32.to_be_bytes());
        network[0x14] = 1;
        // Leave network[0x18..0x1C] zeroed to exercise defensive ID assignment.
        network[0x1D] = 4;
        host.memory.write_bytes(0x0800_0000, &network);
        host.memory.write_bytes(0x0800_0200, b"solo");
        let passphrase = Descriptor::static_buffer(4, 0);
        assert_eq!(
            request(
                &mut host,
                &host_buffer,
                &[0x001D_0044, 4, Descriptor::static_buffer(0x108, 1), 0x0800_0000, passphrase, 0x0800_0200]
            ),
            0
        );
        assert_eq!(host.services.uds.status.status, HOST);
        assert_eq!(host.services.uds.status.node_id, HOST_NODE);
        assert_ne!(host.services.uds.network_id(), 0);
        assert_eq!(request(&mut host, &host_buffer, &[0x0008_0000]), 0);
        assert_eq!(host.services.uds.status.status, NOT_CONNECTED);
    }

    #[test]
    fn teardown_signals_bind_and_status_events_and_eject_broadcast_works() {
        let (first, second) = Link::pair();
        let (mut host, host_buffer) = console(first);
        let (mut client, client_buffer) = console(second);
        initialize(&mut host, &host_buffer, 'H');
        initialize(&mut client, &client_buffer, 'C');

        let is_signaled = |system: &System, id: ObjectId| {
            matches!(system.kernel.objects.get(id), Some(KObject::Event(ev)) if ev.signaled)
        };

        let network = make_network(0xABCD, 1, 0xFACE_0001, 11);
        assert_eq!(host_network(&mut host, &host_buffer, &network, b"pw"), 0);
        connect_client(&mut client, &client_buffer, host.room.as_ref().unwrap().mac(), &network, b"pw", 1);
        settle(&mut [&mut host, &mut client]);
        assert_eq!(client.services.uds.status.status, CLIENT);

        // Bind on both consoles and clear their status events so we can observe teardown signals.
        assert_eq!(request(&mut host, &host_buffer, &[0x0012_0100, 7, 0x5F4, 1, BROADCAST_NODE as u32]), 0);
        let host_bind_event = host.services.uds.binds[0].event;
        assert!(!is_signaled(&host, host_bind_event));
        // Unbind(0) must be rejected; Unbind(7) must signal bind.event and return bind_node_id in word 2.
        assert_eq!(
            request(&mut host, &host_buffer, &[0x0013_0040, 0]),
            result(NOT_AUTHORIZED, Summary::WrongArgument, Level::Usage)
        );
        assert_eq!(request(&mut host, &host_buffer, &[0x0013_0040, 7]), 0);
        assert_eq!(host_buffer.get(&mut host.memory, 2), 7);
        assert!(is_signaled(&host, host_bind_event), "Unbind must signal bind.event to wake receive threads");

        // Re-bind on both host and client, then test EjectClient(HOST_NODE) rejection & EjectClient(BROADCAST_NODE).
        assert_eq!(request(&mut host, &host_buffer, &[0x0012_0100, 1, 0x5F4, 1, BROADCAST_NODE as u32]), 0);
        assert_eq!(request(&mut client, &client_buffer, &[0x0012_0100, 1, 0x5F4, 1, BROADCAST_NODE as u32]), 0);
        let host_bind2 = host.services.uds.binds[0].event;
        let client_bind = client.services.uds.binds[0].event;
        let client_status = client.services.uds.status_event.unwrap();
        client.kernel.clear_event(client_status);

        assert_eq!(
            request(&mut host, &host_buffer, &[0x0005_0040, HOST_NODE as u32]),
            result(NOT_AUTHORIZED, Summary::WrongArgument, Level::Usage)
        );
        assert_eq!(request(&mut host, &host_buffer, &[0x0005_0040, BROADCAST_NODE as u32]), 0);
        settle(&mut [&mut host, &mut client]);
        assert_eq!(host.services.uds.peers.len(), 1, "EjectClient(0xFFFF) must drop all non-host peers");
        assert_eq!(client.services.uds.status.status, NOT_CONNECTED);
        assert!(is_signaled(&client, client_bind), "Deauthentication must signal client bind.event");
        assert!(is_signaled(&client, client_status), "Deauthentication must signal client status_event");

        // Even after already NOT_CONNECTED, DisconnectNetwork must still signal status_event and clear binds.
        client.kernel.clear_event(client_status);
        client.kernel.clear_event(client_bind);
        assert_eq!(request(&mut client, &client_buffer, &[0x000A_0000]), 0);
        assert!(is_signaled(&client, client_status), "DisconnectNetwork must signal status_event");
        assert!(is_signaled(&client, client_bind), "DisconnectNetwork must signal bind.event");
        assert!(client.services.uds.binds.is_empty());

        // DestroyNetwork on host must signal host's bind.event and status_event and clear binds.
        let host_status = host.services.uds.status_event.unwrap();
        host.kernel.clear_event(host_status);
        assert!(!is_signaled(&host, host_bind2));
        assert_eq!(request(&mut host, &host_buffer, &[0x0008_0000]), 0);
        assert!(is_signaled(&host, host_bind2), "DestroyNetwork must signal bind.event");
        assert!(is_signaled(&host, host_status), "DestroyNetwork must signal status_event");
        assert!(host.services.uds.binds.is_empty());

        // Shutdown must signal status_event even when already NOT_CONNECTED, and next Initialize gets a fresh unsignaled event.
        host.kernel.clear_event(host_status);
        assert_eq!(request(&mut host, &host_buffer, &[0x0003_0000]), 0);
        assert!(is_signaled(&host, host_status), "Shutdown must signal old status_event");
        assert!(host.services.uds.status_event.is_none());
        initialize(&mut host, &host_buffer, 'H');
        let fresh_status = host.services.uds.status_event.unwrap();
        assert!(!is_signaled(&host, fresh_status), "Re-initialized UDS status_event must start unsignaled");
    }
}
