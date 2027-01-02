//! `cecd:u` / `cecd:s`, StreetPass mailbox backend backed by `<user_dir>/cecd/`.
//!
//! Keeps `CecdState`'s serialized `postcard` fields strictly identical to the
//! original stub (`state: u32, events: Option<[ObjectId; 2]>`) so existing
//! savestates remain 100% compatible. All mailbox data lives on disk under
//! `<user_dir>/cecd/` using strictly hex-formatted file names (no path traversal)
//! and atomic `.tmp` + `rename` writes.

use std::collections::VecDeque;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static INJECT_MSG_SEQ: AtomicU64 = AtomicU64::new(1);

use chrono::{Datelike, Timelike, Utc};
use sha2::{Digest, Sha256};

use crate::kernel::ipc::{CommandBuffer, Descriptor, Header};
use crate::kernel::object::{KObject, ObjectId};
use crate::kernel::sync::ResetType;
use crate::services::uds_frame::{encode_envelope, WifiPacketType};
use crate::System;

/// Daemon states reported by `GetCecdState` (`0x000E`).
const WORKING: u32 = 0;
const IDLE: u32 = 1;

/// Standard 3DS CEC result codes (Module 66).
pub const CEC_NOT_FOUND: u32 = 0xC881_0BEF;
pub const CEC_BOX_FULL: u32 = 0xC8E1_0BE9;
pub const CEC_CORRUPTED_DATA: u32 = 0xC8E1_0867;
pub const CEC_INVALID_FORMAT: u32 = 0xE0E1_0BFD;

/// CEC binary header magics.
pub const MBOX_LIST_MAGIC: u16 = 0x6868;
pub const MBOX_INFO_MAGIC: u16 = 0x6363;
pub const BOX_INFO_MAGIC: u16 = 0x6262;
pub const OB_INDEX_MAGIC: u16 = 0x6767;
pub const MSG_MAGIC: u16 = 0x6060;

pub const MBOX_LIST_SIZE: usize = 396;
pub const MBOX_LIST_MAX_BOXES: usize = 24;
pub const MBOX_INFO_SIZE: usize = 96;
pub const BOX_INFO_HEADER_SIZE: usize = 32;
pub const MSG_HEADER_SIZE: usize = 0x70;
pub const HMAC_SIZE: usize = 0x20;
const MAX_METADATA_WRITE_BYTES: u32 = 256 * 1024;
const MAX_CEC_MESSAGE_BYTES: usize = 102_400;
const MAX_INJECT_MESSAGE_BYTES: usize = 4_095; // KIU Inbox loop requires strictly < 4096.
const MAX_BOX_MESSAGES_HARD_CAP: usize = 99; // nn::cec 99-slot pointer array cap.
const DEFAULT_INBOX_MAX_MESSAGES: u32 = 50;
const DEFAULT_OUTBOX_MAX_MESSAGES: u32 = 1;
const MAX_PEER_GEM_QUEUE: usize = 16;

const OPT_CREATE: u32 = 0x08;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct CecdState {
    state: u32,
    /// `cecd:u:InfoEvent` and `cecd:u:ChangeStateEvent`.
    events: Option<[ObjectId; 2]>,
    #[serde(skip)]
    msg_id_seq: u64,
    #[serde(skip)]
    peer_gems: VecDeque<([u8; 6], Vec<u8>)>,
}

impl Default for CecdState {
    fn default() -> Self {
        CecdState {
            state: IDLE,
            events: None,
            msg_id_seq: 0,
            peer_gems: VecDeque::new(),
        }
    }
}

/// Drops transient runtime queues after loading a savestate (boxes stay on disk).
pub fn end_after_load(system: &mut System) {
    system.services.cecd.peer_gems.clear();
}

/// Pure-Rust HMAC-SHA256 (Switch-safe, zero extra crypto crates).
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_pad = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        k_pad[..32].copy_from_slice(&hashed);
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5Cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_pad[i];
        opad[i] ^= k_pad[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut tag = [0u8; 32];
    tag.copy_from_slice(&out);
    tag
}

/// Constant-time byte slice equality check.
#[inline]
pub fn eq_ct(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    let command = header.command_id();
    let reply = |system: &mut System, values: &[u32]| {
        buffer.reply(&mut system.memory, command, values)
    };
    match command {
        // OpenRawFile(program_id, path_type, option, pid) -> (result, file_size)
        0x0001 => {
            let pid = buffer.get(&mut system.memory, 1);
            let path_type = buffer.get(&mut system.memory, 2);
            let option = buffer.get(&mut system.memory, 3);
            let root = cecd_root(&system.services.fs.user_dir);
            let res = open_raw_file(&root, pid, path_type, option);
            match res {
                Ok(size) => reply(system, &[size]),
                Err(code) => {
                    if code != CEC_NOT_FOUND {
                        log::warn!("cecd: OpenRawFile(pid=0x{pid:08X}, pt={path_type}, opt=0x{option:X}) -> 0x{code:08X}");
                    }
                    buffer.reply_error(&mut system.memory, command, code)
                }
            }
        }
        // ReadMessage(pid, is_outbox, msg_id_size, buf_size, msg_id_buf, out_buf) -> (result, bytes_read)
        0x0003 => {
            let pid = buffer.get(&mut system.memory, 1);
            let is_outbox = (buffer.get(&mut system.memory, 2) & 0xFF) != 0;
            let msg_id_size = buffer.get(&mut system.memory, 3);
            let buf_size = buffer.get(&mut system.memory, 4);
            let id_desc = buffer.get(&mut system.memory, 5);
            let id_ptr = buffer.get(&mut system.memory, 6);
            let out_desc = buffer.get(&mut system.memory, 7);
            let out_ptr = buffer.get(&mut system.memory, 8);

            let (result, read_len) = if msg_id_size != 8
                || id_ptr == 0
                || out_ptr == 0
                || !mapped_has_len(id_desc, 8, false)
                || !mapped_has_len(out_desc, buf_size, true)
            {
                (CEC_INVALID_FORMAT, 0)
            } else {
                let mut msg_id = [0u8; 8];
                system.memory.read_bytes(id_ptr, &mut msg_id);
                let root = cecd_root(&system.services.fs.user_dir);
                let path = message_path(&root, pid, is_outbox, &msg_id);
                match fs::read(&path) {
                    Ok(data) => {
                        let copy_len = data.len().min(buf_size as usize);
                        if copy_len > 0 {
                            system.write_from_service(out_ptr, &data[..copy_len]);
                        }
                        (0, copy_len as u32)
                    }
                    Err(_) => (CEC_NOT_FOUND, 0),
                }
            };
            buffer.set(&mut system.memory, 0, Header::new(command, 2, 4).0);
            buffer.set(&mut system.memory, 1, result);
            buffer.set(&mut system.memory, 2, read_len);
            buffer.set(&mut system.memory, 3, id_desc);
            buffer.set(&mut system.memory, 4, id_ptr);
            buffer.set(&mut system.memory, 5, out_desc);
            buffer.set(&mut system.memory, 6, out_ptr);
        }
        // WriteMessageWithHMAC(pid, is_outbox, msg_id_size, msg_size, msg_buf, key_buf, msg_id_inout)
        0x0007 => {
            let pid = buffer.get(&mut system.memory, 1);
            let is_outbox = (buffer.get(&mut system.memory, 2) & 0xFF) != 0;
            let msg_id_size = buffer.get(&mut system.memory, 3);
            let msg_size = buffer.get(&mut system.memory, 4);
            let msg_desc = buffer.get(&mut system.memory, 5);
            let msg_ptr = buffer.get(&mut system.memory, 6);
            let key_desc = buffer.get(&mut system.memory, 7);
            let key_ptr = buffer.get(&mut system.memory, 8);
            let id_desc = buffer.get(&mut system.memory, 9);
            let id_ptr = buffer.get(&mut system.memory, 10);

            let result = if msg_id_size != 8
                || (msg_size as usize) < MSG_HEADER_SIZE + HMAC_SIZE
                || (msg_size as usize) > MAX_CEC_MESSAGE_BYTES
                || msg_ptr == 0
                || key_ptr == 0
                || id_ptr == 0
                || !mapped_has_len(msg_desc, msg_size, false)
                || !mapped_has_len(key_desc, 32, false)
                || !mapped_has_len(id_desc, 8, true)
            {
                CEC_INVALID_FORMAT
            } else {
                let mut msg = vec![0u8; msg_size as usize];
                system.memory.read_bytes(msg_ptr, &mut msg);
                let mut hmac_key = [0u8; 32];
                system.memory.read_bytes(key_ptr, &mut hmac_key);
                let mut msg_id = [0u8; 8];
                system.memory.read_bytes(id_ptr, &mut msg_id);
                if msg_id == [0u8; 8] {
                    msg_id = next_message_id(&mut system.services.cecd.msg_id_seq);
                }
                let root = cecd_root(&system.services.fs.user_dir);
                match write_message_with_hmac(&root, pid, is_outbox, &mut msg, &hmac_key, msg_id, false) {
                    Ok(()) => {
                        system.write_from_service(id_ptr, &msg_id);
                        if is_outbox {
                            log::info!("cecd: WriteMessageWithHMAC wrote Outbox msg ({msg_size}B) for pid=0x{pid:08X}");
                        }
                        0
                    }
                    Err(code) => {
                        log::warn!("cecd: WriteMessageWithHMAC(pid=0x{pid:08X}, outbox={is_outbox}, sz={msg_size}) -> 0x{code:08X}");
                        code
                    }
                }
            };
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 6).0);
            buffer.set(&mut system.memory, 1, result);
            buffer.set(&mut system.memory, 2, msg_desc);
            buffer.set(&mut system.memory, 3, msg_ptr);
            buffer.set(&mut system.memory, 4, key_desc);
            buffer.set(&mut system.memory, 5, key_ptr);
            buffer.set(&mut system.memory, 6, id_desc);
            buffer.set(&mut system.memory, 7, id_ptr);
        }
        // Delete(pid, path_type, is_outbox, msg_id_size, msg_id_buf)
        0x0008 => {
            let pid = buffer.get(&mut system.memory, 1);
            let path_type = buffer.get(&mut system.memory, 2);
            let is_outbox = (buffer.get(&mut system.memory, 3) & 0xFF) != 0;
            let msg_id_size = buffer.get(&mut system.memory, 4);
            let id_desc = buffer.get(&mut system.memory, 5);
            let id_ptr = buffer.get(&mut system.memory, 6);
            let mut msg_id = [0u8; 8];
            let id_valid = if path_type == 6 {
                if msg_id_size == 8 && id_ptr != 0 && mapped_has_len(id_desc, 8, false) {
                    system.memory.read_bytes(id_ptr, &mut msg_id);
                    true
                } else {
                    false
                }
            } else {
                true
            };
            let result = if !id_valid {
                CEC_INVALID_FORMAT
            } else {
                let root = cecd_root(&system.services.fs.user_dir);
                delete_entry(&root, pid, path_type, is_outbox, msg_id)
            };
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
            buffer.set(&mut system.memory, 1, result);
            buffer.set(&mut system.memory, 2, id_desc);
            buffer.set(&mut system.memory, 3, id_ptr);
        }
        // SetData(pid, buf_size, option, buf)
        0x0009 => {
            let pid = buffer.get(&mut system.memory, 1);
            let buf_size = buffer.get(&mut system.memory, 2);
            let option = buffer.get(&mut system.memory, 3);
            let buf_desc = buffer.get(&mut system.memory, 4);
            let buf_ptr = buffer.get(&mut system.memory, 5);
            let result = if buf_size > MAX_METADATA_WRITE_BYTES
                || (buf_size > 0 && (buf_ptr == 0 || !mapped_has_len(buf_desc, buf_size, false)))
            {
                CEC_INVALID_FORMAT
            } else {
                let mut data = vec![0u8; buf_size as usize];
                if !data.is_empty() {
                    system.memory.read_bytes(buf_ptr, &mut data);
                }
                let root = cecd_root(&system.services.fs.user_dir);
                set_data(&root, pid, option, &data)
            };
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
            buffer.set(&mut system.memory, 1, result);
            buffer.set(&mut system.memory, 2, buf_desc);
            buffer.set(&mut system.memory, 3, buf_ptr);
        }
        // ReadData(dest_size, info_type, param_size, param_buf, dest_buf)
        0x000A => {
            let dest_size = buffer.get(&mut system.memory, 1);
            let info_type = buffer.get(&mut system.memory, 2);
            let _param_size = buffer.get(&mut system.memory, 3);
            let param_desc = buffer.get(&mut system.memory, 4);
            let param_ptr = buffer.get(&mut system.memory, 5);
            let dest_desc = buffer.get(&mut system.memory, 6);
            let dest_ptr = buffer.get(&mut system.memory, 7);
            let result = if dest_size > MAX_METADATA_WRITE_BYTES
                || (dest_size > 0 && (dest_ptr == 0 || !mapped_has_len(dest_desc, dest_size, true)))
            {
                CEC_INVALID_FORMAT
            } else {
                let mut out = vec![0u8; dest_size as usize];
                match info_type {
                    // Agreed EULA version >= SMDH offset 0x202C.
                    1 => {
                        let v = 0xFFFFu16.to_le_bytes();
                        let n = out.len().min(v.len());
                        out[..n].copy_from_slice(&v[..n]);
                    }
                    // EULA agreed flag (mandatory for SendMessage).
                    2 => {
                        if let Some(first) = out.first_mut() {
                            *first = 1;
                        }
                    }
                    // Parental control StreetPass restriction flag (0 = allowed).
                    3 => {
                        if let Some(first) = out.first_mut() {
                            *first = 0;
                        }
                    }
                    _ => {}
                }
                if !out.is_empty() {
                    system.write_from_service(dest_ptr, &out);
                }
                0
            };
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 4).0);
            buffer.set(&mut system.memory, 1, result);
            buffer.set(&mut system.memory, 2, param_desc);
            buffer.set(&mut system.memory, 3, param_ptr);
            buffer.set(&mut system.memory, 4, dest_desc);
            buffer.set(&mut system.memory, 5, dest_ptr);
        }
        // Start and Stop: wait on ChangeStateEvent after either transition.
        0x000B | 0x000C => {
            system.services.cecd.state = if command == 0x000B { WORKING } else { IDLE };
            let changed = events(system)[1];
            system.kernel.signal_event(changed);
            reply(system, &[]);
        }
        // GetCecdState
        0x000E => {
            let state = system.services.cecd.state;
            reply(system, &[state]);
        }
        // GetCecInfoEventHandle and GetChangeStateEventHandle
        0x000F | 0x0010 => {
            let object = events(system)[command as usize - 0x000F];
            let handle = system
                .kernel
                .handles
                .create(&mut system.kernel.objects, object, "cecd:u event");
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, Descriptor::handles(1));
            buffer.set(&mut system.memory, 3, handle);
        }
        // OpenAndWrite(buf_size, pid, path_type, option, pid_desc, pid_val, buf_desc, buf_ptr)
        0x0011 => {
            let buf_size = buffer.get(&mut system.memory, 1);
            let pid = buffer.get(&mut system.memory, 2);
            let path_type = buffer.get(&mut system.memory, 3);
            let _option = buffer.get(&mut system.memory, 4);
            let buf_desc = buffer.get(&mut system.memory, 7);
            let buf_ptr = buffer.get(&mut system.memory, 8);
            let result = if buf_size > MAX_METADATA_WRITE_BYTES
                || (buf_size > 0 && (buf_ptr == 0 || !mapped_has_len(buf_desc, buf_size, false)))
            {
                CEC_INVALID_FORMAT
            } else {
                let mut data = vec![0u8; buf_size as usize];
                if !data.is_empty() {
                    system.memory.read_bytes(buf_ptr, &mut data);
                }
                let root = cecd_root(&system.services.fs.user_dir);
                match open_and_write(&root, pid, path_type, &data) {
                    Ok(()) => {
                        if path_type == 2 {
                            log::info!("cecd: created/updated MBoxInfo for pid=0x{pid:08X} ({buf_size}B)");
                        }
                        0
                    }
                    Err(code) => {
                        log::warn!("cecd: OpenAndWrite(pid=0x{pid:08X}, pt={path_type}, sz={buf_size}) -> 0x{code:08X}");
                        code
                    }
                }
            };
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
            buffer.set(&mut system.memory, 1, result);
            buffer.set(&mut system.memory, 2, buf_desc);
            buffer.set(&mut system.memory, 3, buf_ptr);
        }
        // OpenAndRead(buf_size, pid, path_type, option, pid_desc, pid_val, out_desc, out_ptr)
        0x0012 => {
            let buf_size = buffer.get(&mut system.memory, 1);
            let pid = buffer.get(&mut system.memory, 2);
            let path_type = buffer.get(&mut system.memory, 3);
            let _option = buffer.get(&mut system.memory, 4);
            let out_desc = buffer.get(&mut system.memory, 7);
            let out_ptr = buffer.get(&mut system.memory, 8);
            let (result, read_len) = if buf_size > MAX_METADATA_WRITE_BYTES
                || (buf_size > 0 && (out_ptr == 0 || !mapped_has_len(out_desc, buf_size, true)))
            {
                (CEC_INVALID_FORMAT, 0)
            } else {
                let root = cecd_root(&system.services.fs.user_dir);
                match metadata_path(&root, pid, path_type).and_then(|p| fs::read(p).ok()) {
                    Some(data) => {
                        let copy_len = data.len().min(buf_size as usize);
                        if copy_len > 0 {
                            system.write_from_service(out_ptr, &data[..copy_len]);
                        }
                        (0, copy_len as u32)
                    }
                    None => (CEC_NOT_FOUND, 0),
                }
            };
            buffer.set(&mut system.memory, 0, Header::new(command, 2, 2).0);
            buffer.set(&mut system.memory, 1, result);
            buffer.set(&mut system.memory, 2, read_len);
            buffer.set(&mut system.memory, 3, out_desc);
            buffer.set(&mut system.memory, 4, out_ptr);
        }
        _ => return false,
    }
    true
}

// ---------------------------------------------------------------------------
// Host StreetPass Integration API
// ---------------------------------------------------------------------------

/// Returns `true` when KIU has created a valid StreetPass box on disk.
pub fn has_box(user_dir: &Path, program_id: u32) -> bool {
    let root = cecd_root(user_dir);
    let Ok(mbox_info) = fs::read(box_dir(&root, program_id).join("MBoxInfo____")) else {
        return false;
    };
    if mbox_info.len() < MBOX_INFO_SIZE
        || u16::from_le_bytes([mbox_info[0], mbox_info[1]]) != MBOX_INFO_MAGIC
    {
        return false;
    }
    let Ok(inbox_info) = fs::read(inbox_dir(&root, program_id).join("BoxInfo_____")) else {
        return false;
    };
    parse_box_info(&inbox_info).is_ok()
}

/// Creates the empty StreetPass box KIU would create with the player's first gem, so it can
/// receive gems before that. An existing box is left alone.
pub fn create_box(
    user_dir: &Path,
    program_id: u32,
    private_id: u32,
    hmac_key: &[u8; 32],
) -> Result<(), String> {
    if has_box(user_dir, program_id) {
        return Ok(());
    }
    let root = cecd_root(user_dir);
    let mut info = vec![0u8; MBOX_INFO_SIZE];
    info[0x00..0x02].copy_from_slice(&MBOX_INFO_MAGIC.to_le_bytes());
    info[0x04..0x08].copy_from_slice(&program_id.to_le_bytes());
    info[0x08..0x0C].copy_from_slice(&private_id.to_le_bytes());
    info[0x0C..0x0E].copy_from_slice(&[1, 1]);
    info[0x10..0x30].copy_from_slice(hmac_key);
    info[0x34..0x40].copy_from_slice(&current_cec_timestamp());
    let inbox = BoxInfo {
        max_batch_size: 0, // as KIU writes it
        ..BoxInfo::default_for(false)
    };
    open_and_write(&root, program_id, 3, &inbox.encode())
        .and_then(|()| open_and_write(&root, program_id, 4, &BoxInfo::default_for(true).encode()))
        .and_then(|()| open_and_write(&root, program_id, 5, &encode_outbox_index(&[])))
        // last: this is what makes the box count as created
        .and_then(|()| open_and_write(&root, program_id, 2, &info))
        .map_err(|code| format!("cecd box creation failed (0x{code:08X})"))
}

/// Returns `true` when `msg_id` is currently present in both the Inbox directory
/// and parsed `BoxInfo_____` for `program_id`.
pub fn inbox_has_message(user_dir: &Path, program_id: u32, msg_id: [u8; 8]) -> bool {
    let root = cecd_root(user_dir);
    if !message_path(&root, program_id, false, &msg_id).is_file() {
        return false;
    }
    let Ok(info_bytes) = fs::read(inbox_dir(&root, program_id).join("BoxInfo_____")) else {
        return false;
    };
    let Ok(info) = parse_box_info(&info_bytes) else {
        return false;
    };
    info.headers.iter().any(|h| h[0x20..0x28] == msg_id)
}

/// Reads the current Outbox message bytes (if one exists) for `program_id`
/// along with the message file's modified timestamp.
pub fn read_outbox_message_with_mtime(
    user_dir: &Path,
    program_id: u32,
) -> Option<(Vec<u8>, Option<SystemTime>)> {
    let root = cecd_root(user_dir);
    let info_bytes = fs::read(outbox_dir(&root, program_id).join("BoxInfo_____")).ok()?;
    let info = parse_box_info(&info_bytes).ok()?;
    let first = info.headers.first()?;
    let mut msg_id = [0u8; 8];
    msg_id.copy_from_slice(&first[0x20..0x28]);
    let msg_path = message_path(&root, program_id, true, &msg_id);
    let bytes = fs::read(&msg_path).ok()?;
    let mtime = fs::metadata(&msg_path).ok().and_then(|m| m.modified().ok());
    Some((bytes, mtime))
}

/// Reads the current Outbox message bytes (if one exists) for `program_id`.
pub fn read_outbox_message(user_dir: &Path, program_id: u32) -> Option<Vec<u8>> {
    read_outbox_message_with_mtime(user_dir, program_id).map(|(b, _)| b)
}

/// Returns the number of messages currently sitting in the Inbox for `program_id`.
pub fn inbox_count(user_dir: &Path, program_id: u32) -> usize {
    let root = cecd_root(user_dir);
    let Ok(info_bytes) = fs::read(inbox_dir(&root, program_id).join("BoxInfo_____")) else {
        return 0;
    };
    parse_box_info(&info_bytes).map_or(0, |info| info.headers.len())
}

/// Injects an already-validated CEC message into `<user_dir>/cecd/<pid>/InBox___/`,
/// assigns a fresh non-zero 8-byte `MessageId`, marks `unopened = 1` / `new_flag = 1`,
/// stamps the current `received` timestamp, recomputes the HMAC-SHA256 trailer, and
/// atomically updates the message file and `BoxInfo`.
pub fn inject_inbox_message(
    user_dir: &Path,
    program_id: u32,
    raw_msg: &[u8],
    hmac_key: &[u8; 32],
) -> Result<[u8; 8], String> {
    if raw_msg.len() < MSG_HEADER_SIZE + HMAC_SIZE || raw_msg.len() > MAX_INJECT_MESSAGE_BYTES {
        return Err(format!("invalid CEC message size {}", raw_msg.len()));
    }
    let root = cecd_root(user_dir);
    if !has_box(user_dir, program_id) {
        return Err("StreetPass box has not been created yet".to_owned());
    }
    let mut msg = raw_msg.to_vec();
    let mut chosen = None;
    for _ in 0..8 {
        let mut seq = INJECT_MSG_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = next_message_id(&mut seq);
        if !message_path(&root, program_id, false, &candidate).exists() {
            chosen = Some(candidate);
            break;
        }
    }
    let chosen = chosen.ok_or_else(|| "could not allocate unique StreetPass MessageId".to_owned())?;
    write_message_with_hmac(&root, program_id, false, &mut msg, hmac_key, chosen, true)
        .map_err(|code| format!("cecd inject failed (0x{code:08X})"))?;
    Ok(chosen)
}

/// Signals `cecd:u:InfoEvent` to wake KIU's background `cecCecThread`.
pub fn signal_info_event(system: &mut System) {
    let info_event = events(system)[0];
    system.kernel.signal_event(info_event);
}

/// Broadcasts a validated StreetPass CEC message over an active direct P2P / LAN room
/// using sideband `WifiPacketType::StreetPass` (`0x81`). Never modifies `ToRoom`/`FromRoom`.
pub fn send_peer_gem(system: &mut System, raw_cec: &[u8]) -> bool {
    if raw_cec.len() < MSG_HEADER_SIZE + HMAC_SIZE || raw_cec.len() > MAX_INJECT_MESSAGE_BYTES {
        return false;
    }
    let Some(room) = system.room.clone().filter(|r| r.open()) else {
        return false;
    };
    let envelope = encode_envelope(WifiPacketType::StreetPass, 0, raw_cec);
    room.send(crate::room::BROADCAST, envelope);
    true
}

/// Receives a sideband `WifiPacketType::StreetPass` packet from `uds::tick`.
pub(crate) fn take_peer_bytes(system: &mut System, from: [u8; 6], payload: &[u8]) {
    if payload.len() < MSG_HEADER_SIZE + HMAC_SIZE || payload.len() > MAX_INJECT_MESSAGE_BYTES {
        return;
    }
    if system.services.cecd.peer_gems.len() >= MAX_PEER_GEM_QUEUE {
        return;
    }
    system
        .services
        .cecd
        .peer_gems
        .push_back((from, payload.to_vec()));
}

/// Drains peer StreetPass CEC payloads received over direct P2P / LAN rooms.
pub fn take_received_peer_gems(system: &mut System) -> Vec<([u8; 6], Vec<u8>)> {
    system.services.cecd.peer_gems.drain(..).collect()
}

// ---------------------------------------------------------------------------
// Internal Mailbox Persistence & Helpers
// ---------------------------------------------------------------------------

fn mapped_has_len(desc: u32, min_size: u32, write: bool) -> bool {
    match Descriptor::parse(desc) {
        Descriptor::MappedBuffer { size, permission } => {
            size >= min_size
                && if write {
                    permission == 0xC || permission == 0xE
                } else {
                    permission == 0xA || permission == 0xE
                }
        }
        _ => false,
    }
}

fn cecd_root(user_dir: &Path) -> PathBuf {
    user_dir.join("cecd")
}

fn box_dir(root: &Path, pid: u32) -> PathBuf {
    root.join(format!("{pid:08x}"))
}

fn inbox_dir(root: &Path, pid: u32) -> PathBuf {
    box_dir(root, pid).join("InBox___")
}

fn outbox_dir(root: &Path, pid: u32) -> PathBuf {
    box_dir(root, pid).join("OutBox__")
}

fn message_path(root: &Path, pid: u32, is_outbox: bool, msg_id: &[u8; 8]) -> PathBuf {
    let hex = format!(
        "{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        msg_id[0], msg_id[1], msg_id[2], msg_id[3], msg_id[4], msg_id[5], msg_id[6], msg_id[7]
    );
    let dir = if is_outbox {
        outbox_dir(root, pid)
    } else {
        inbox_dir(root, pid)
    };
    dir.join(hex)
}

fn metadata_path(root: &Path, pid: u32, path_type: u32) -> Option<PathBuf> {
    match path_type {
        1 => Some(root.join("MBoxList____")),
        2 => Some(box_dir(root, pid).join("MBoxInfo____")),
        3 => Some(inbox_dir(root, pid).join("BoxInfo_____")),
        4 => Some(outbox_dir(root, pid).join("BoxInfo_____")),
        5 => Some(outbox_dir(root, pid).join("OBIndex_____")),
        101..=199 => Some(box_dir(root, pid).join(format!("MBoxData.{path_type:03}"))),
        _ => None,
    }
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<(), u32> {
    let Some(parent) = path.parent() else {
        return Err(CEC_CORRUPTED_DATA);
    };
    fs::create_dir_all(parent).map_err(|_| CEC_CORRUPTED_DATA)?;
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    let mut f = fs::File::create(&tmp).map_err(|_| CEC_CORRUPTED_DATA)?;
    f.write_all(data).map_err(|_| CEC_CORRUPTED_DATA)?;
    let _ = f.sync_all();
    drop(f);
    fs::rename(&tmp, path).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        CEC_CORRUPTED_DATA
    })
}

fn open_raw_file(root: &Path, pid: u32, path_type: u32, option: u32) -> Result<u32, u32> {
    let create = (option & OPT_CREATE) != 0;
    match path_type {
        10 | 11 | 12 | 13 => {
            let dir = match path_type {
                10 => root.to_path_buf(),
                11 => box_dir(root, pid),
                12 => inbox_dir(root, pid),
                13 => outbox_dir(root, pid),
                _ => unreachable!(),
            };
            if create {
                fs::create_dir_all(&dir).map_err(|_| CEC_CORRUPTED_DATA)?;
                return Ok(0);
            }
            if dir.is_dir() {
                Ok(0)
            } else {
                Err(CEC_NOT_FOUND)
            }
        }
        _ => {
            let path = metadata_path(root, pid, path_type).ok_or(CEC_INVALID_FORMAT)?;
            match fs::metadata(&path) {
                Ok(meta) => Ok(meta.len().min(u32::MAX as u64) as u32),
                Err(_) if create => {
                    atomic_write(&path, &[])?;
                    Ok(0)
                }
                Err(_) => Err(CEC_NOT_FOUND),
            }
        }
    }
}

fn open_and_write(root: &Path, pid: u32, path_type: u32, data: &[u8]) -> Result<(), u32> {
    let path = metadata_path(root, pid, path_type).ok_or(CEC_INVALID_FORMAT)?;
    if path_type == 3 || path_type == 4 {
        if data.len() < BOX_INFO_HEADER_SIZE
            || u16::from_le_bytes([data[0], data[1]]) != BOX_INFO_MAGIC
        {
            return Err(CEC_INVALID_FORMAT);
        }
        if data.len() == BOX_INFO_HEADER_SIZE {
            // Retail `nn::cec::UpdateBoxInfo` writes only the 32-byte BoxInfoHeader
            // after WriteMessageWithHMAC/Delete; preserve existing message headers
            // and current_box_size while applying the 4 writable limit fields.
            let mut info = fs::read(&path)
                .ok()
                .and_then(|b| parse_box_info(&b).ok())
                .unwrap_or_else(|| {
                    let mut d = BoxInfo::default_for(path_type == 4);
                    d.current_box_size = 0;
                    d.headers.clear();
                    d
                });
            info.max_box_size = read_u32_le(data, 0x08);
            info.max_messages = read_u32_le(data, 0x10);
            info.max_batch_size = read_u32_le(data, 0x18);
            info.max_message_size = read_u32_le(data, 0x1C);
            return atomic_write(&path, &info.encode());
        }
        parse_box_info(data)?;
    }
    atomic_write(&path, data)?;
    if path_type == 2 {
        ensure_mbox_list_contains(root, pid)?;
    }
    Ok(())
}

fn delete_entry(root: &Path, pid: u32, path_type: u32, is_outbox: bool, msg_id: [u8; 8]) -> u32 {
    match path_type {
        6 => {
            let path = message_path(root, pid, is_outbox, &msg_id);
            let existed = path.exists();
            let _ = fs::remove_file(&path);
            let _ = remove_from_box_info(root, pid, is_outbox, &msg_id);
            if is_outbox {
                let _ = update_outbox_index(root, pid, |ids| ids.retain(|id| id != &msg_id));
            }
            if existed {
                0
            } else {
                CEC_NOT_FOUND
            }
        }
        11 => {
            let dir = box_dir(root, pid);
            let existed = dir.exists();
            let _ = fs::remove_dir_all(&dir);
            let _ = remove_from_mbox_list(root, pid);
            if existed {
                0
            } else {
                CEC_NOT_FOUND
            }
        }
        101..=199 => {
            let Some(path) = metadata_path(root, pid, path_type) else {
                return CEC_INVALID_FORMAT;
            };
            match fs::remove_file(&path) {
                Ok(()) => 0,
                Err(_) => CEC_NOT_FOUND,
            }
        }
        _ => CEC_INVALID_FORMAT,
    }
}

fn set_data(root: &Path, pid: u32, option: u32, data: &[u8]) -> u32 {
    match option {
        // Rebuild OutboxIndex from Outbox BoxInfo.
        0 => {
            let ids = fs::read(outbox_dir(root, pid).join("BoxInfo_____"))
                .ok()
                .and_then(|b| parse_box_info(&b).ok())
                .map(|info| {
                    info.headers
                        .iter()
                        .map(|hdr| {
                            let mut id = [0u8; 8];
                            id.copy_from_slice(&hdr[0x20..0x28]);
                            id
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let bytes = encode_outbox_index(&ids);
            match atomic_write(&outbox_dir(root, pid).join("OBIndex_____"), &bytes) {
                Ok(()) => 0,
                Err(code) => code,
            }
        }
        // Append 8-byte MessageId to OutboxIndex.
        2 => {
            if data.len() < 8 {
                return CEC_INVALID_FORMAT;
            }
            let mut id = [0u8; 8];
            id.copy_from_slice(&data[..8]);
            match update_outbox_index(root, pid, |ids| {
                if !ids.contains(&id) && ids.len() < MAX_BOX_MESSAGES_HARD_CAP {
                    ids.push(id);
                }
            }) {
                Ok(()) => 0,
                Err(code) => code,
            }
        }
        // Remove 8-byte MessageId from OutboxIndex.
        3 => {
            if data.len() < 8 {
                return CEC_INVALID_FORMAT;
            }
            let mut id = [0u8; 8];
            id.copy_from_slice(&data[..8]);
            match update_outbox_index(root, pid, |ids| ids.retain(|x| x != &id)) {
                Ok(()) => 0,
                Err(code) => code,
            }
        }
        // Flush / synchronize MBoxList.
        5 => {
            if box_dir(root, pid).join("MBoxInfo____").is_file() {
                if let Err(code) = ensure_mbox_list_contains(root, pid) {
                    return code;
                }
            }
            0
        }
        _ => 0,
    }
}

struct BoxInfo {
    max_box_size: u32,
    current_box_size: u32,
    max_messages: u32,
    max_batch_size: u32,
    max_message_size: u32,
    headers: Vec<[u8; MSG_HEADER_SIZE]>,
}

impl BoxInfo {
    fn default_for(is_outbox: bool) -> Self {
        if is_outbox {
            BoxInfo {
                max_box_size: 0x0000_1728,
                current_box_size: 0,
                max_messages: DEFAULT_OUTBOX_MAX_MESSAGES,
                max_batch_size: 102_400,
                max_message_size: 102_400,
                headers: Vec::new(),
            }
        } else {
            BoxInfo {
                max_box_size: 0x0003_72D0,
                current_box_size: 0,
                max_messages: DEFAULT_INBOX_MAX_MESSAGES,
                max_batch_size: 102_400,
                max_message_size: 102_400,
                headers: Vec::new(),
            }
        }
    }

    fn encode(&self) -> Vec<u8> {
        let count = self.headers.len().min(MAX_BOX_MESSAGES_HARD_CAP);
        let file_size = (BOX_INFO_HEADER_SIZE + count * MSG_HEADER_SIZE) as u32;
        let mut out = vec![0u8; file_size as usize];
        out[0x00..0x02].copy_from_slice(&BOX_INFO_MAGIC.to_le_bytes());
        out[0x04..0x08].copy_from_slice(&file_size.to_le_bytes());
        out[0x08..0x0C].copy_from_slice(&self.max_box_size.to_le_bytes());
        out[0x0C..0x10].copy_from_slice(&self.current_box_size.to_le_bytes());
        out[0x10..0x14].copy_from_slice(&self.max_messages.to_le_bytes());
        out[0x14..0x18].copy_from_slice(&(count as u32).to_le_bytes());
        out[0x18..0x1C].copy_from_slice(&self.max_batch_size.to_le_bytes());
        out[0x1C..0x20].copy_from_slice(&self.max_message_size.to_le_bytes());
        for (i, hdr) in self.headers.iter().take(count).enumerate() {
            let off = BOX_INFO_HEADER_SIZE + i * MSG_HEADER_SIZE;
            out[off..off + MSG_HEADER_SIZE].copy_from_slice(hdr);
        }
        out
    }
}

fn parse_box_info(bytes: &[u8]) -> Result<BoxInfo, u32> {
    if bytes.len() < BOX_INFO_HEADER_SIZE {
        return Err(CEC_CORRUPTED_DATA);
    }
    let magic = u16::from_le_bytes([bytes[0], bytes[1]]);
    if magic != BOX_INFO_MAGIC {
        return Err(CEC_CORRUPTED_DATA);
    }
    let max_box_size = read_u32_le(bytes, 0x08);
    let current_box_size = read_u32_le(bytes, 0x0C);
    let max_messages = read_u32_le(bytes, 0x10);
    let num_messages = read_u32_le(bytes, 0x14) as usize;
    let max_batch_size = read_u32_le(bytes, 0x18);
    let max_message_size = read_u32_le(bytes, 0x1C);
    if num_messages > MAX_BOX_MESSAGES_HARD_CAP {
        return Err(CEC_CORRUPTED_DATA);
    }
    let expected = BOX_INFO_HEADER_SIZE + num_messages * MSG_HEADER_SIZE;
    if bytes.len() < expected {
        return Err(CEC_CORRUPTED_DATA);
    }
    let mut headers = Vec::with_capacity(num_messages);
    for i in 0..num_messages {
        let off = BOX_INFO_HEADER_SIZE + i * MSG_HEADER_SIZE;
        let mut hdr = [0u8; MSG_HEADER_SIZE];
        hdr.copy_from_slice(&bytes[off..off + MSG_HEADER_SIZE]);
        headers.push(hdr);
    }
    Ok(BoxInfo {
        max_box_size,
        current_box_size,
        max_messages,
        max_batch_size,
        max_message_size,
        headers,
    })
}

fn write_message_with_hmac(
    root: &Path,
    pid: u32,
    is_outbox: bool,
    msg: &mut [u8],
    hmac_key: &[u8; 32],
    msg_id: [u8; 8],
    mark_received: bool,
) -> Result<(), u32> {
    if msg.len() < MSG_HEADER_SIZE + HMAC_SIZE {
        return Err(CEC_INVALID_FORMAT);
    }
    let magic = u16::from_le_bytes([msg[0], msg[1]]);
    if magic != MSG_MAGIC {
        return Err(CEC_INVALID_FORMAT);
    }
    let hdr_size = read_u32_le(msg, 0x08) as usize;
    let body_size = read_u32_le(msg, 0x0C) as usize;
    if hdr_size < MSG_HEADER_SIZE {
        return Err(CEC_INVALID_FORMAT);
    }
    let total = (hdr_size as u64)
        .checked_add(body_size as u64)
        .and_then(|v| v.checked_add(HMAC_SIZE as u64))
        .ok_or(CEC_INVALID_FORMAT)?;
    if total > msg.len() as u64 {
        return Err(CEC_INVALID_FORMAT);
    }
    let total_usize = total as usize;

    // Stamp message_size, program_id, message_id, timestamps, and flags.
    msg[0x04..0x08].copy_from_slice(&(total_usize as u32).to_le_bytes());
    msg[0x10..0x14].copy_from_slice(&pid.to_le_bytes());
    msg[0x20..0x28].copy_from_slice(&msg_id);
    let now = current_cec_timestamp();
    if msg[0x60..0x6C].iter().all(|&b| b == 0) {
        msg[0x60..0x6C].copy_from_slice(&now);
    }
    if mark_received {
        msg[0x36] = 1; // unopened
        msg[0x37] = 1; // new_flag
        msg[0x54..0x60].copy_from_slice(&now);
    } else if msg[0x48..0x54].iter().all(|&b| b == 0) {
        msg[0x48..0x54].copy_from_slice(&now);
    }

    // Compute real HMAC-SHA256 over body only (per 3DS cecd spec).
    let mac = hmac_sha256(hmac_key, &msg[hdr_size..hdr_size + body_size]);
    msg[hdr_size + body_size..total_usize].copy_from_slice(&mac);

    let mut hdr = [0u8; MSG_HEADER_SIZE];
    hdr.copy_from_slice(&msg[..MSG_HEADER_SIZE]);

    let dir = if is_outbox {
        outbox_dir(root, pid)
    } else {
        inbox_dir(root, pid)
    };
    let info_path = dir.join("BoxInfo_____");
    let mut info = fs::read(&info_path)
        .ok()
        .and_then(|b| parse_box_info(&b).ok())
        .unwrap_or_else(|| BoxInfo::default_for(is_outbox));
    let cap = (info.max_messages as usize).min(MAX_BOX_MESSAGES_HARD_CAP);
    if info.max_message_size > 0 && total_usize > info.max_message_size as usize {
        return Err(CEC_BOX_FULL);
    }

    let next_box_size = if let Some(pos) = info.headers.iter().position(|h| h[0x20..0x28] == msg_id) {
        let old_size = read_u32_le(&info.headers[pos], 0x04);
        let base = info.current_box_size.saturating_sub(old_size);
        let next = base.saturating_add(total_usize as u32);
        if info.max_box_size > 0 && next > info.max_box_size {
            return Err(CEC_BOX_FULL);
        }
        info.headers[pos] = hdr;
        next
    } else {
        if info.max_messages == 0 || info.headers.len() >= cap {
            return Err(CEC_BOX_FULL);
        }
        let next = info.current_box_size.saturating_add(total_usize as u32);
        if info.max_box_size > 0 && next > info.max_box_size {
            return Err(CEC_BOX_FULL);
        }
        info.headers.push(hdr);
        next
    };
    info.current_box_size = next_box_size;

    atomic_write(&message_path(root, pid, is_outbox, &msg_id), &msg[..total_usize])?;
    atomic_write(&info_path, &info.encode())?;
    Ok(())
}

fn remove_from_box_info(root: &Path, pid: u32, is_outbox: bool, msg_id: &[u8; 8]) -> Result<(), u32> {
    let dir = if is_outbox {
        outbox_dir(root, pid)
    } else {
        inbox_dir(root, pid)
    };
    let info_path = dir.join("BoxInfo_____");
    let Ok(bytes) = fs::read(&info_path) else {
        return Ok(());
    };
    let Ok(mut info) = parse_box_info(&bytes) else {
        return Ok(());
    };
    let before = info.headers.len();
    info.headers.retain(|h| {
        if &h[0x20..0x28] == msg_id {
            let sz = read_u32_le(h, 0x04);
            info.current_box_size = info.current_box_size.saturating_sub(sz);
            false
        } else {
            true
        }
    });
    if info.headers.len() != before {
        atomic_write(&info_path, &info.encode())?;
    }
    Ok(())
}

fn encode_outbox_index(ids: &[[u8; 8]]) -> Vec<u8> {
    let count = ids.len().min(MAX_BOX_MESSAGES_HARD_CAP);
    let mut out = vec![0u8; 8 + count * 8];
    out[0x00..0x02].copy_from_slice(&OB_INDEX_MAGIC.to_le_bytes());
    out[0x04..0x08].copy_from_slice(&(count as u32).to_le_bytes());
    for (i, id) in ids.iter().take(count).enumerate() {
        out[8 + i * 8..8 + i * 8 + 8].copy_from_slice(id);
    }
    out
}

fn update_outbox_index<F: FnOnce(&mut Vec<[u8; 8]>)>(
    root: &Path,
    pid: u32,
    f: F,
) -> Result<(), u32> {
    let path = outbox_dir(root, pid).join("OBIndex_____");
    let mut ids = Vec::new();
    if let Ok(bytes) = fs::read(&path) {
        if bytes.len() >= 8 && u16::from_le_bytes([bytes[0], bytes[1]]) == OB_INDEX_MAGIC {
            let count = (read_u32_le(&bytes, 0x04) as usize).min((bytes.len() - 8) / 8);
            for i in 0..count {
                let mut id = [0u8; 8];
                id.copy_from_slice(&bytes[8 + i * 8..8 + i * 8 + 8]);
                ids.push(id);
            }
        }
    }
    f(&mut ids);
    atomic_write(&path, &encode_outbox_index(&ids))
}

fn load_mbox_list(root: &Path) -> Vec<String> {
    let path = root.join("MBoxList____");
    let Ok(bytes) = fs::read(&path) else {
        return Vec::new();
    };
    if bytes.len() < MBOX_LIST_SIZE || u16::from_le_bytes([bytes[0], bytes[1]]) != MBOX_LIST_MAGIC {
        return Vec::new();
    }
    let count = (read_u32_le(&bytes, 0x08) as usize).min(MBOX_LIST_MAX_BOXES);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let slot = &bytes[0x0C + i * 16..0x0C + (i + 1) * 16];
        let end = slot.iter().position(|&b| b == 0).unwrap_or(slot.len());
        if let Ok(s) = std::str::from_utf8(&slot[..end]) {
            if !s.is_empty() {
                out.push(s.to_owned());
            }
        }
    }
    out
}

fn save_mbox_list(root: &Path, names: &[String]) -> Result<(), u32> {
    let count = names.len().min(MBOX_LIST_MAX_BOXES);
    let mut out = vec![0u8; MBOX_LIST_SIZE];
    out[0x00..0x02].copy_from_slice(&MBOX_LIST_MAGIC.to_le_bytes());
    out[0x04..0x08].copy_from_slice(&1u32.to_le_bytes());
    out[0x08..0x0C].copy_from_slice(&(count as u32).to_le_bytes());
    for (i, name) in names.iter().take(count).enumerate() {
        let n = name.len().min(15);
        out[0x0C + i * 16..0x0C + i * 16 + n].copy_from_slice(&name.as_bytes()[..n]);
    }
    atomic_write(&root.join("MBoxList____"), &out)
}

fn ensure_mbox_list_contains(root: &Path, pid: u32) -> Result<(), u32> {
    let name = format!("{pid:08x}");
    let mut names = load_mbox_list(root);
    if !names.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
        if names.len() >= MBOX_LIST_MAX_BOXES {
            return Err(CEC_BOX_FULL);
        }
        names.push(name);
        save_mbox_list(root, &names)?;
    }
    Ok(())
}

fn remove_from_mbox_list(root: &Path, pid: u32) -> Result<(), u32> {
    let name = format!("{pid:08x}");
    let mut names = load_mbox_list(root);
    let before = names.len();
    names.retain(|s| !s.eq_ignore_ascii_case(&name));
    if names.len() != before {
        save_mbox_list(root, &names)?;
    }
    Ok(())
}

fn current_cec_timestamp() -> [u8; 12] {
    let now = Utc::now();
    let mut out = [0u8; 12];
    out[0..4].copy_from_slice(&(now.year() as u32).to_le_bytes());
    out[4] = now.month() as u8;
    out[5] = now.day() as u8;
    out[6] = now.weekday().num_days_from_sunday() as u8;
    out[7] = now.hour() as u8;
    out[8] = now.minute() as u8;
    out[9] = now.second() as u8;
    let ms = (now.nanosecond() / 1_000_000) as u16;
    out[10..12].copy_from_slice(&ms.to_le_bytes());
    out
}

fn next_message_id(seq: &mut u64) -> [u8; 8] {
    *seq = seq.wrapping_add(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos()) as u64;
    let mut z = nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xBF58_476D_1CE4_E5B9;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z = z ^ (z >> 31);
    if z == 0 {
        z = 1;
    }
    z.to_le_bytes()
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

/// Lazily creates `cecd:u:InfoEvent` and `cecd:u:ChangeStateEvent`.
fn events(system: &mut System) -> [ObjectId; 2] {
    if let Some(events) = system.services.cecd.events {
        return events;
    }
    let events = ["cecd:u:InfoEvent", "cecd:u:ChangeStateEvent"].map(|name| {
        let object = system
            .kernel
            .objects
            .insert(KObject::Event(crate::kernel::sync::Event::new(
                ResetType::OneShot,
                name,
            )));
        // Service retains its own reference so closing guest handles does not drop them.
        system.kernel.objects.add_ref(object);
        object
    });
    system.services.cecd.events = Some(events);
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryRegion, MemoryState, Permission};
    use crate::services::{handle_request, Target};

    fn unique_tmp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("unx_cecd_{tag}_{}_{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_sample_msg(body: &[u8]) -> Vec<u8> {
        let total = MSG_HEADER_SIZE + body.len() + HMAC_SIZE;
        let mut msg = vec![0u8; total];
        msg[0..2].copy_from_slice(&MSG_MAGIC.to_le_bytes());
        msg[4..8].copy_from_slice(&(total as u32).to_le_bytes());
        msg[8..12].copy_from_slice(&(MSG_HEADER_SIZE as u32).to_le_bytes());
        msg[12..16].copy_from_slice(&(body.len() as u32).to_le_bytes());
        msg[0x10..0x14].copy_from_slice(&0x0003_0000u32.to_le_bytes());
        msg[MSG_HEADER_SIZE..MSG_HEADER_SIZE + body.len()].copy_from_slice(body);
        msg
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_vector_1() {
        let key = [0x0Bu8; 20];
        let mac = hmac_sha256(&key, b"Hi There");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn created_box_takes_a_message_and_an_existing_box_is_kept() {
        let dir = unique_tmp_dir("create_box");
        let pid = 0x0003_0000;
        let key = [7u8; 32];
        create_box(&dir, pid, 0xAABB_CCDD, &key).unwrap();
        assert!(has_box(&dir, pid));
        assert_eq!(load_mbox_list(&cecd_root(&dir)), ["00030000"]);
        assert!(read_outbox_message(&dir, pid).is_none());
        let id = inject_inbox_message(&dir, pid, &build_sample_msg(&[1, 2, 3, 4]), &key).unwrap();
        create_box(&dir, pid, 0xAABB_CCDD, &key).unwrap();
        assert!(inbox_has_message(&dir, pid, id));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cecd_ipc_box_lifecycle_eula_gate_hmac_and_box_full() {
        let tmp = unique_tmp_dir("lifecycle");
        let (mut system, buffer) = crate::services::tests::system_with_thread();
        system.services.fs.user_dir = tmp.clone();
        let p = system.memory.phys.allocate(MemoryRegion::Base, 0x4000).unwrap();
        system.memory.map(0x0800_0000, p.addr, 0x4000, Permission::READ | Permission::WRITE, MemoryState::Private);
        let pid = 0x0003_0000u32;
        let key = *b"12345678901234567890123456789012";

        // 1. OpenAndRead missing MBoxList -> CEC_NOT_FOUND.
        buffer.set(&mut system.memory, 0, Header::new(0x0012, 4, 4).0);
        buffer.set(&mut system.memory, 1, 396);
        buffer.set(&mut system.memory, 2, pid);
        buffer.set(&mut system.memory, 3, 1);
        buffer.set(&mut system.memory, 4, 0x12);
        buffer.set(&mut system.memory, 5, 0x20);
        buffer.set(&mut system.memory, 6, 0);
        buffer.set(&mut system.memory, 7, (396 << 4) | 0xC);
        buffer.set(&mut system.memory, 8, 0x0800_0000);
        handle_request(&mut system, Target::service("cecd:u".into(), 0));
        assert_eq!(buffer.get(&mut system.memory, 1), CEC_NOT_FOUND);

        // 2. ReadData EULA gate returns 0xFFFF, 1, 0.
        for (info_type, expected) in [(1u32, vec![0xFFu8, 0xFF]), (2, vec![1]), (3, vec![0])] {
            let sz = expected.len() as u32;
            buffer.set(&mut system.memory, 0, Header::new(0x000A, 3, 4).0);
            buffer.set(&mut system.memory, 1, sz);
            buffer.set(&mut system.memory, 2, info_type);
            buffer.set(&mut system.memory, 3, 0);
            buffer.set(&mut system.memory, 4, 0xA);
            buffer.set(&mut system.memory, 5, 0);
            buffer.set(&mut system.memory, 6, (sz << 4) | 0xC);
            buffer.set(&mut system.memory, 7, 0x0800_0000);
            handle_request(&mut system, Target::service("cecd:u".into(), 0));
            assert_eq!(buffer.get(&mut system.memory, 1), 0);
            let mut got = vec![0u8; expected.len()];
            system.memory.read_bytes(0x0800_0000, &mut got);
            assert_eq!(got, expected);
        }

        // 3. Create dirs (10,11,12,13) + write MBoxInfo (2) + Inbox BoxInfo (3) + Outbox BoxInfo (4).
        for pt in [10u32, 11, 12, 13] {
            buffer.set(&mut system.memory, 0, Header::new(0x0001, 3, 2).0);
            buffer.set(&mut system.memory, 1, pid);
            buffer.set(&mut system.memory, 2, pt);
            buffer.set(&mut system.memory, 3, OPT_CREATE);
            handle_request(&mut system, Target::service("cecd:u".into(), 0));
            assert_eq!(buffer.get(&mut system.memory, 1), 0);
        }
        let mbox_info = vec![0x63u8; MBOX_INFO_SIZE];
        system.memory.write_bytes(0x0800_0000, &mbox_info);
        buffer.set(&mut system.memory, 0, Header::new(0x0011, 4, 4).0);
        buffer.set(&mut system.memory, 1, MBOX_INFO_SIZE as u32);
        buffer.set(&mut system.memory, 2, pid);
        buffer.set(&mut system.memory, 3, 2);
        buffer.set(&mut system.memory, 4, 0x14);
        buffer.set(&mut system.memory, 7, ((MBOX_INFO_SIZE as u32) << 4) | 0xA);
        buffer.set(&mut system.memory, 8, 0x0800_0000);
        handle_request(&mut system, Target::service("cecd:u".into(), 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);

        for (pt, is_outbox) in [(3u32, false), (4, true)] {
            let bi = BoxInfo::default_for(is_outbox).encode();
            system.memory.write_bytes(0x0800_0000, &bi);
            buffer.set(&mut system.memory, 0, Header::new(0x0011, 4, 4).0);
            buffer.set(&mut system.memory, 1, bi.len() as u32);
            buffer.set(&mut system.memory, 2, pid);
            buffer.set(&mut system.memory, 3, pt);
            buffer.set(&mut system.memory, 4, 0x14);
            buffer.set(&mut system.memory, 7, ((bi.len() as u32) << 4) | 0xA);
            buffer.set(&mut system.memory, 8, 0x0800_0000);
            handle_request(&mut system, Target::service("cecd:u".into(), 0));
            assert_eq!(buffer.get(&mut system.memory, 1), 0);
        }
        assert!(has_box(&tmp, pid));

        // 4. WriteMessageWithHMAC into Outbox (descriptor 0xE RW for msg_id!).
        let body = [0x42u8; 296];
        let msg = build_sample_msg(&body);
        let msg_ptr = 0x0800_0100u32;
        let key_ptr = 0x0800_0800u32;
        let id_ptr = 0x0800_0900u32;
        let out_ptr = 0x0800_1000u32;
        system.memory.write_bytes(msg_ptr, &msg);
        system.memory.write_bytes(key_ptr, &key);
        system.memory.write_bytes(id_ptr, &[0u8; 8]);
        buffer.set(&mut system.memory, 0, Header::new(0x0007, 4, 6).0);
        buffer.set(&mut system.memory, 1, pid);
        buffer.set(&mut system.memory, 2, 1); // outbox
        buffer.set(&mut system.memory, 3, 8);
        buffer.set(&mut system.memory, 4, msg.len() as u32);
        buffer.set(&mut system.memory, 5, ((msg.len() as u32) << 4) | 0xA);
        buffer.set(&mut system.memory, 6, msg_ptr);
        buffer.set(&mut system.memory, 7, (32 << 4) | 0xA);
        buffer.set(&mut system.memory, 8, key_ptr);
        buffer.set(&mut system.memory, 9, (8 << 4) | 0xE);
        buffer.set(&mut system.memory, 10, id_ptr);
        handle_request(&mut system, Target::service("cecd:u".into(), 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        let mut msg_id = [0u8; 8];
        system.memory.read_bytes(id_ptr, &mut msg_id);
        assert_ne!(msg_id, [0u8; 8]);

        // SetData opt=2 appends msg_id to OutboxIndex.
        buffer.set(&mut system.memory, 0, Header::new(0x0009, 3, 2).0);
        buffer.set(&mut system.memory, 1, pid);
        buffer.set(&mut system.memory, 2, 8);
        buffer.set(&mut system.memory, 3, 2);
        buffer.set(&mut system.memory, 4, (8 << 4) | 0xA);
        buffer.set(&mut system.memory, 5, id_ptr);
        handle_request(&mut system, Target::service("cecd:u".into(), 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);

        // ReadMessage recovers exact message with valid HMAC-SHA256.
        buffer.set(&mut system.memory, 0, Header::new(0x0003, 4, 4).0);
        buffer.set(&mut system.memory, 1, pid);
        buffer.set(&mut system.memory, 2, 1);
        buffer.set(&mut system.memory, 3, 8);
        buffer.set(&mut system.memory, 4, 1024);
        buffer.set(&mut system.memory, 5, (8 << 4) | 0xA);
        buffer.set(&mut system.memory, 6, id_ptr);
        buffer.set(&mut system.memory, 7, (1024 << 4) | 0xC);
        buffer.set(&mut system.memory, 8, out_ptr);
        handle_request(&mut system, Target::service("cecd:u".into(), 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        let read_len = buffer.get(&mut system.memory, 2) as usize;
        assert_eq!(read_len, msg.len());
        let mut recovered = vec![0u8; read_len];
        system.memory.read_bytes(out_ptr, &mut recovered);
        assert_eq!(&recovered[0x20..0x28], &msg_id);
        let expected_mac = hmac_sha256(&key, &body);
        assert_eq!(&recovered[MSG_HEADER_SIZE + body.len()..], &expected_mac);
        assert_eq!(read_outbox_message(&tmp, pid).as_deref(), Some(recovered.as_slice()));

        // Writing a 2nd distinct outbox message hits CEC_BOX_FULL.
        system.memory.write_bytes(id_ptr, &[0u8; 8]);
        buffer.set(&mut system.memory, 0, Header::new(0x0007, 4, 6).0);
        buffer.set(&mut system.memory, 1, pid);
        buffer.set(&mut system.memory, 2, 1);
        buffer.set(&mut system.memory, 3, 8);
        buffer.set(&mut system.memory, 4, msg.len() as u32);
        buffer.set(&mut system.memory, 5, ((msg.len() as u32) << 4) | 0xA);
        buffer.set(&mut system.memory, 6, msg_ptr);
        buffer.set(&mut system.memory, 7, (32 << 4) | 0xA);
        buffer.set(&mut system.memory, 8, key_ptr);
        buffer.set(&mut system.memory, 9, (8 << 4) | 0xE);
        buffer.set(&mut system.memory, 10, id_ptr);
        handle_request(&mut system, Target::service("cecd:u".into(), 0));
        assert_eq!(buffer.get(&mut system.memory, 1), CEC_BOX_FULL);

        // Delete outbox msg -> empty again.
        system.memory.write_bytes(id_ptr, &msg_id);
        buffer.set(&mut system.memory, 0, Header::new(0x0008, 4, 2).0);
        buffer.set(&mut system.memory, 1, pid);
        buffer.set(&mut system.memory, 2, 6);
        buffer.set(&mut system.memory, 3, 1);
        buffer.set(&mut system.memory, 4, 8);
        buffer.set(&mut system.memory, 5, (8 << 4) | 0xA);
        buffer.set(&mut system.memory, 6, id_ptr);
        handle_request(&mut system, Target::service("cecd:u".into(), 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        assert!(read_outbox_message(&tmp, pid).is_none());

        // 5. Host inject_inbox_message up to 50 cap; 51st fails; InfoEvent signals.
        for _ in 0..50 {
            inject_inbox_message(&tmp, pid, &msg, &key).expect("inject inbox");
        }
        assert_eq!(inbox_count(&tmp, pid), 50);
        assert!(inject_inbox_message(&tmp, pid, &msg, &key).is_err());

        signal_info_event(&mut system);
        let ev_obj = events(&mut system)[0];
        let signaled = match system.kernel.objects.get(ev_obj) {
            Some(KObject::Event(ev)) => ev.signaled,
            _ => false,
        };
        assert!(signaled);
        assert!(system.services.unimplemented.is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn open_and_write_32b_header_preserves_headers_and_limits() {
        let tmp = unique_tmp_dir("open_and_write_hdr");
        let pid = 0x0003_0000u32;
        let key = *b"12345678901234567890123456789012";
        let (mut system, buffer) = crate::services::tests::system_with_thread();
        system.services.fs.user_dir = tmp.clone();
        let p = system.memory.phys.allocate(MemoryRegion::Base, 0x4000).unwrap();
        system.memory.map(0x0800_0000, p.addr, 0x4000, Permission::READ | Permission::WRITE, MemoryState::Private);

        // 0-byte OPT_CREATE placeholders must NOT make has_box() true.
        for pt in [2u32, 3, 4] {
            assert!(open_raw_file(&cecd_root(&tmp), pid, pt, OPT_CREATE).is_ok());
        }
        assert!(!has_box(&tmp, pid));

        let mut mbox_info = vec![0u8; MBOX_INFO_SIZE];
        mbox_info[0..2].copy_from_slice(&MBOX_INFO_MAGIC.to_le_bytes());
        assert!(open_and_write(&cecd_root(&tmp), pid, 2, &mbox_info).is_ok());
        assert!(open_and_write(&cecd_root(&tmp), pid, 3, &BoxInfo::default_for(false).encode()).is_ok());
        assert!(open_and_write(&cecd_root(&tmp), pid, 4, &BoxInfo::default_for(true).encode()).is_ok());
        assert!(has_box(&tmp, pid));

        // Write Outbox gem, then simulate UpdateBoxInfo calling 0x0011 with 32B header only.
        let body = [0x55u8; 296];
        let msg = build_sample_msg(&body);
        let msg_ptr = 0x0800_0100u32;
        let key_ptr = 0x0800_0800u32;
        let id_ptr = 0x0800_0900u32;
        system.memory.write_bytes(msg_ptr, &msg);
        system.memory.write_bytes(key_ptr, &key);
        system.memory.write_bytes(id_ptr, &[0u8; 8]);
        buffer.set(&mut system.memory, 0, Header::new(0x0007, 4, 6).0);
        buffer.set(&mut system.memory, 1, pid);
        buffer.set(&mut system.memory, 2, 1);
        buffer.set(&mut system.memory, 3, 8);
        buffer.set(&mut system.memory, 4, msg.len() as u32);
        buffer.set(&mut system.memory, 5, ((msg.len() as u32) << 4) | 0xA);
        buffer.set(&mut system.memory, 6, msg_ptr);
        buffer.set(&mut system.memory, 7, (32 << 4) | 0xA);
        buffer.set(&mut system.memory, 8, key_ptr);
        buffer.set(&mut system.memory, 9, (8 << 4) | 0xE);
        buffer.set(&mut system.memory, 10, id_ptr);
        handle_request(&mut system, Target::service("cecd:u".into(), 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        assert!(read_outbox_message(&tmp, pid).is_some());

        let mut hdr32 = [0u8; BOX_INFO_HEADER_SIZE];
        hdr32[0..2].copy_from_slice(&BOX_INFO_MAGIC.to_le_bytes());
        hdr32[0x04..0x08].copy_from_slice(&(BOX_INFO_HEADER_SIZE as u32).to_le_bytes());
        hdr32[0x08..0x0C].copy_from_slice(&0x2000u32.to_le_bytes());
        hdr32[0x10..0x14].copy_from_slice(&1u32.to_le_bytes());
        hdr32[0x18..0x1C].copy_from_slice(&102_400u32.to_le_bytes());
        hdr32[0x1C..0x20].copy_from_slice(&4_096u32.to_le_bytes());
        assert!(open_and_write(&cecd_root(&tmp), pid, 4, &hdr32).is_ok());
        assert!(read_outbox_message(&tmp, pid).is_some());

        // Inject 2 Inbox messages, delete 1, call 0x0011 with 32B header -> remaining survives.
        let id1 = inject_inbox_message(&tmp, pid, &msg, &key).unwrap();
        let id2 = inject_inbox_message(&tmp, pid, &msg, &key).unwrap();
        assert!(inbox_has_message(&tmp, pid, id1));
        assert!(inbox_has_message(&tmp, pid, id2));
        assert_eq!(delete_entry(&cecd_root(&tmp), pid, 6, false, id1), 0);
        assert!(!inbox_has_message(&tmp, pid, id1));
        assert!(inbox_has_message(&tmp, pid, id2));
        let mut inbox_hdr32 = hdr32;
        inbox_hdr32[0x08..0x0C].copy_from_slice(&0x372D0u32.to_le_bytes());
        inbox_hdr32[0x10..0x14].copy_from_slice(&50u32.to_le_bytes());
        assert!(open_and_write(&cecd_root(&tmp), pid, 3, &inbox_hdr32).is_ok());
        assert_eq!(inbox_count(&tmp, pid), 1);
        assert!(inbox_has_message(&tmp, pid, id2));

        // Corrupt/truncated BoxInfo (> 32B with bad num_messages) must be rejected.
        let mut bad_bi = vec![0u8; 40];
        bad_bi[0..2].copy_from_slice(&BOX_INFO_MAGIC.to_le_bytes());
        bad_bi[0x14..0x18].copy_from_slice(&5u32.to_le_bytes());
        assert_eq!(open_and_write(&cecd_root(&tmp), pid, 3, &bad_bi), Err(CEC_CORRUPTED_DATA));

        // max_messages == 0, max_message_size, and max_box_size enforcement.
        let mut zero_cap = BoxInfo::default_for(false);
        zero_cap.max_messages = 0;
        zero_cap.headers.clear();
        assert!(open_and_write(&cecd_root(&tmp), pid, 3, &zero_cap.encode()).is_ok());
        assert!(inject_inbox_message(&tmp, pid, &msg, &key).is_err());

        let mut small_msg_cap = BoxInfo::default_for(false);
        small_msg_cap.max_message_size = 100;
        assert!(open_and_write(&cecd_root(&tmp), pid, 3, &small_msg_cap.encode()).is_ok());
        assert!(inject_inbox_message(&tmp, pid, &msg, &key).is_err());

        let mut small_box_cap = BoxInfo::default_for(false);
        small_box_cap.max_box_size = 200;
        assert!(open_and_write(&cecd_root(&tmp), pid, 3, &small_box_cap.encode()).is_ok());
        assert!(inject_inbox_message(&tmp, pid, &msg, &key).is_err());

        let _ = fs::remove_dir_all(&tmp);
    }
}
