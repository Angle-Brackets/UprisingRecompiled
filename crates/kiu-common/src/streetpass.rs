//! Kid Icarus: Uprising StreetPass Weapon Gem validator, canonicalizer,
//! `00.SAV` inspector, and `cecCecSystem` readiness reader.
//!
//! Pure Rust (Switch-safe, zero extra crypto/HTTP crates). Mirrors
//! `services/public-lobby-worker/src/streetpass_validate.ts` byte-for-byte.

use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};
use zakuro_core::memory::Memory;
use zakuro_core::services::apt::apt_wrap_tag;
use zakuro_core::services::cecd::{eq_ct, hmac_sha256, HMAC_SIZE, MSG_HEADER_SIZE, MSG_MAGIC};

use crate::kiu_bss;
use crate::streetpass_tables::{SKILL_PARAMS, STAR_PARAMS, WEAPON_NAMES};

/// Shared cross-region CEC program ID (`MakeProgramId(0x300, 0)`).
pub const KIU_CEC_PROGRAM_ID: u32 = 0x0003_0000;
/// Private ID KIU gives its StreetPass box.
pub const KIU_CEC_PRIVATE_ID: u32 = 0xAABB_CCDD;
/// Shared cross-region 32-byte HMAC key verified in USA and EUR retail binaries.
pub const KIU_CEC_HMAC_KEY: [u8; 32] = *b"12345678901234567890123456789012";
/// Exact Weapon Gem body size in bytes (`0x128`).
pub const KIU_GEM_BODY_SIZE: usize = 296;
/// Minimum raw CEC Weapon Gem message size (`0x70 + 296 + 0x20`).
pub const KIU_CEC_MIN_MSG_SIZE: usize = MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE + HMAC_SIZE;
/// Maximum accepted raw CEC message size (KIU Inbox loop requires strictly `< 4096`).
pub const KIU_CEC_MAX_MSG_SIZE: usize = 4_095;

/// `00.SAV` layout constants (verified against retail `code.bin` and real saves).
pub const KIU_SAVE00_SIZE: usize = 0x620C;
pub const KIU_SAVE00_OUTBOX_OFF: usize = 0x04B0;
pub const KIU_SAVE00_OUTBOX_FLAGS_OFF: usize = 0x05D4;
pub const KIU_SAVE00_INBOX_OFF: usize = 0x05D8;
pub const KIU_SAVE00_INBOX_SLOTS: usize = 100;
pub const KIU_SAVE00_INBOX_STRIDE: usize = 0xEC;
pub const KIU_SAVE00_INBOX_CAP: usize = 50;

/// Built-in thank-you gem: Beam Claws, 2.0 ranged / 2.0 melee stars, Speed +2, Health +2,
/// Shot cancellation +1 (value 245).
pub const GIFT_SENDER: &str = "Soupa";
pub const GIFT_WEAPON_ID: u8 = 33;
pub const GIFT_STARS: [u16; 2] = [4, 20];
pub const GIFT_SKILLS: [u16; 3] = [84, 70, 191];
/// Hearts to turn the gift into a weapon. The game's own price for it is 17,300.
pub const GIFT_HEARTS: f32 = 100.0;

/// Offset of the StreetPass status byte inside `SaveDataMgr` (`00.SAV` `0x05D4`). Bits 4, 5 and 6
/// say that save file 1, 2 or 3 uses StreetPass; without its bit a file never shows its gems.
const KIU_SAVE_DATA_MGR_STREETPASS_FLAGS_OFF: u32 = 0x640;
const KIU_SAVE_DATA_MGR_ACTIVE_FILE_OFF: u32 = 0x518;

/// Global `.bss` pointer to KIU's `cecCecSystem` singleton (`0x00D6_35D8` USA/EUR, `-0x68` JPN).
pub const KIU_CEC_SYSTEM_GLOBAL: u32 = 0x00D6_35D8;
/// Global `.bss` pointer to KIU's `SaveDataMgr` singleton (`0x00D6_36C4` USA/EUR, `-0x68` JPN).
pub const KIU_SAVE_DATA_MGR_GLOBAL: u32 = 0x00D6_36C4;
/// Offset of `00.SAV` StreetPass staging slot array inside `SaveDataMgr`.
pub const KIU_SAVE_DATA_MGR_INBOX_OFF: u32 = 0x644;

/// Normalizes Weapon `+4` (`d0`) by keeping `(cat, idx, bit 21)`, unconditionally
/// setting `bit 19` (`is_gem`, set on every retail Outbox gem at `0x002A1B04`) and
/// `bit 20` (mirrored from `bit 19` at `0x0029424C`), and clearing unused bits
/// `[0..9]` and `[22..31]` (real retail `01.SAV` weapons carry non-zero high bits
/// `0x205..0x220` that KIU discards on import).
#[inline]
pub fn canonicalize_weapon_d0(d0: u32) -> u32 {
    (d0 & 0x0027_FC00) | 0x0018_0000
}

/// CFL `APT:Wrap` / `APT:Unwrap` nonce parameters verified at `0x003744BC`.
pub const CFL_WRAP_NONCE_OFFSET: u32 = 12;
pub const CFL_WRAP_NONCE_SIZE: u32 = 10;

/// Canonical extra header size:
/// - Type 4: `"Weapon Gem\0"` UTF-16LE zero-padded to 128 bytes + 8-byte header = 136 bytes.
///   (Matches real retail KIU Outbox gems; strips the 3,200B Type-2 Home Menu icon.)
const CANON_TITLE_UTF16: [u16; 11] = [
    b'W' as u16,
    b'e' as u16,
    b'a' as u16,
    b'p' as u16,
    b'o' as u16,
    b'n' as u16,
    b' ' as u16,
    b'G' as u16,
    b'e' as u16,
    b'm' as u16,
    0,
];
const CANON_HDR_SIZE: usize = MSG_HEADER_SIZE + (8 + 128); // 0xF8 (248 B)
pub const CANON_CEC_MSG_SIZE: usize = CANON_HDR_SIZE + KIU_GEM_BODY_SIZE + HMAC_SIZE; // 576 B

const MAX_EXTRA_HEADERS: usize = 8;
const MAX_TYPE2_BYTES: usize = 3_600; // 40x40 RGB565 icon (real KIU emits 3200 B).
const MAX_TYPE4_BYTES: usize = 128; // UTF-16LE title (real KIU emits 128 B).
const MAX_PROFILE_COUNT: u32 = 999_999_999;

/// Specific reason a candidate StreetPass CEC Weapon Gem was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GemRejectReason {
    BadMessageSize,
    BadMagicOrHeader,
    BadProgramId,
    BadSendMeta,
    BadExtraHeader,
    BadHmac,
    NonZeroPadding,
    BadSenderFlags,
    BadMiiContainer,
    BadSenderName,
    BadProfileStat,
    BadWeaponIdentity,
    BadWeaponStars,
    BadWeaponModifiers,
    BadWeaponExclusion,
    BadWeaponValue,
    BadOccupiedOrTail,
}

impl std::fmt::Display for GemRejectReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// Validated and zero-trust canonicalized Weapon Gem ready to relay or inject.
#[derive(Debug, Clone)]
pub struct ValidatedGem {
    pub canonical_cec: Vec<u8>,
    pub gem_hash: String,
    pub weapon_id: u8,
    pub weapon_value: i32,
    pub sender_name: String,
}

impl ValidatedGem {
    pub fn weapon_name(&self) -> &'static str {
        WEAPON_NAMES
            .get(self.weapon_id as usize)
            .copied()
            .unwrap_or("Unknown Weapon")
    }
}

/// Snapshot of `00.SAV`'s shared StreetPass staging slots and Outbox flags.
#[derive(Debug, Clone, Default)]
pub struct Save00StreetPassInfo {
    pub exists: bool,
    pub occupied_slots: usize,
    pub outbox_flags: u8,
    pub staging_hashes: Vec<String>,
}

/// Snapshot of KIU's live `cecCecSystem` and `cecCecThread` readiness flags.
#[derive(Debug, Clone, Copy, Default)]
pub struct GuestCecReadyState {
    pub sys_flags: u8,
    pub thread_flags: u8,
    pub safe_to_inject: bool,
}

/// Validates every outer CEC, Extra Header, HMAC, Mii, UTF-16, profile, and Weapon
/// anti-cheat/anti-crash invariant, then emits a freshly rebuilt canonical CEC message.
pub fn validate_and_canonicalize_cec_gem(raw: &[u8]) -> Result<ValidatedGem, GemRejectReason> {
    if raw.len() < KIU_CEC_MIN_MSG_SIZE || raw.len() > KIU_CEC_MAX_MSG_SIZE {
        return Err(GemRejectReason::BadMessageSize);
    }

    let magic = read_u16_le(raw, 0x00);
    let pad = read_u16_le(raw, 0x02);
    let msg_size = read_u32_le(raw, 0x04) as usize;
    let hdr_size = read_u32_le(raw, 0x08) as usize;
    let body_size = read_u32_le(raw, 0x0C) as usize;
    if magic != MSG_MAGIC || pad != 0 || msg_size != raw.len() || hdr_size < MSG_HEADER_SIZE {
        return Err(GemRejectReason::BadMagicOrHeader);
    }
    if body_size != KIU_GEM_BODY_SIZE {
        return Err(GemRejectReason::BadMessageSize);
    }
    let expected_total = (hdr_size as u64)
        .checked_add(body_size as u64)
        .and_then(|v| v.checked_add(HMAC_SIZE as u64))
        .ok_or(GemRejectReason::BadMagicOrHeader)?;
    if expected_total != raw.len() as u64 {
        return Err(GemRejectReason::BadMagicOrHeader);
    }

    let program_id = read_u32_le(raw, 0x10);
    if program_id != KIU_CEC_PROGRAM_ID {
        return Err(GemRejectReason::BadProgramId);
    }
    let send_method = raw[0x35];
    let send_count = raw[0x6C];
    let forward_count = raw[0x6D];
    if send_method >= 4 || (send_count > 1 && forward_count > 1) {
        return Err(GemRejectReason::BadSendMeta);
    }

    // Overflow-safe walk of extra headers `[0x70..hdr_size]`.
    let mut off = MSG_HEADER_SIZE;
    let mut eh_count = 0usize;
    while off < hdr_size {
        eh_count += 1;
        if eh_count > MAX_EXTRA_HEADERS || hdr_size - off < 8 {
            return Err(GemRejectReason::BadExtraHeader);
        }
        let eh_type = read_u32_le(raw, off);
        let eh_size = read_u32_le(raw, off + 4) as usize;
        off += 8;
        let padded = (eh_size as u64 + 3) & !3;
        if padded > (hdr_size - off) as u64 {
            return Err(GemRejectReason::BadExtraHeader);
        }
        let eh_data = &raw[off..off + eh_size];
        match eh_type {
            // Type 2: binary 40x40 RGB565 Home Menu icon (3200 B on real KIU).
            2 => {
                if eh_size > MAX_TYPE2_BYTES {
                    return Err(GemRejectReason::BadExtraHeader);
                }
            }
            // Type 4: UTF-16LE title string (128 B "Weapon Gem\0..." on real KIU).
            4 => {
                if eh_size > MAX_TYPE4_BYTES || (eh_size & 1) != 0 {
                    return Err(GemRejectReason::BadExtraHeader);
                }
                let mut saw_nul = false;
                for chunk in eh_data.chunks_exact(2) {
                    let ch = u16::from_le_bytes([chunk[0], chunk[1]]);
                    if ch == 0 {
                        saw_nul = true;
                    } else if saw_nul || !is_safe_utf16_unit(ch) {
                        return Err(GemRejectReason::BadExtraHeader);
                    }
                }
            }
            _ => return Err(GemRejectReason::BadExtraHeader),
        }
        off += padded as usize;
    }
    if off != hdr_size {
        return Err(GemRejectReason::BadExtraHeader);
    }

    // Verify real HMAC-SHA256 over the 296-byte body only.
    let body = &raw[hdr_size..hdr_size + KIU_GEM_BODY_SIZE];
    let sig = &raw[hdr_size + KIU_GEM_BODY_SIZE..hdr_size + KIU_GEM_BODY_SIZE + HMAC_SIZE];
    let expected_mac = hmac_sha256(&KIU_CEC_HMAC_KEY, body);
    if !eq_ct(sig, &expected_mac) {
        return Err(GemRejectReason::BadHmac);
    }

    // Zero-padding invariants.
    if body[0x00..0x0C].iter().any(|&b| b != 0)
        || body[0x94..0x98].iter().any(|&b| b != 0)
        || body[0xCA..0xD0].iter().any(|&b| b != 0)
    {
        return Err(GemRejectReason::NonZeroPadding);
    }

    // Sender flags: reject bit 1 (forged official gift gem) and reserved bits 2..7.
    if (body[0xC8] & !0x01) != 0 || body[0xC9] != 0 {
        return Err(GemRejectReason::BadSenderFlags);
    }

    // Mii container `[0x0C..0x94]`.
    let mii_count = read_u16_le(body, 0x20);
    if mii_count > 1 {
        return Err(GemRejectReason::BadMiiContainer);
    }
    let mii_blob = &body[0x24..0x94]; // 112 B wrapped CFLStoreData
    let mii_nonzero = mii_blob.iter().any(|&b| b != 0);
    if mii_nonzero {
        if mii_count != 1
            || &body[0x0C..0x10] != b"CFPB"
            || body[0x10] != 0x01
            || body[0x11..0x20].iter().any(|&b| b != 0)
            || body[0x22..0x24] != [0, 0]
        {
            return Err(GemRejectReason::BadMiiContainer);
        }
        let plain_mii = &mii_blob[..96];
        let tag = apt_wrap_tag(CFL_WRAP_NONCE_OFFSET, CFL_WRAP_NONCE_SIZE, plain_mii);
        if !eq_ct(&mii_blob[96..112], &tag) {
            return Err(GemRejectReason::BadMiiContainer);
        }
        let crc_want = u16::from_be_bytes([plain_mii[94], plain_mii[95]]);
        if crc16_ccitt_be(&plain_mii[..94]) != crc_want {
            return Err(GemRejectReason::BadMiiContainer);
        }
        // Mii name (`[0x1A..0x2E]`, 10 UTF-16LE) and Creator name (`[0x48..0x5C]`, 10 UTF-16LE).
        for range in [0x1A..0x2E, 0x48..0x5C] {
            let mut saw_nul = false;
            for chunk in plain_mii[range].chunks_exact(2) {
                let ch = u16::from_le_bytes([chunk[0], chunk[1]]);
                if ch == 0 {
                    saw_nul = true;
                } else if saw_nul || !is_safe_utf16_unit(ch) {
                    return Err(GemRejectReason::BadMiiContainer);
                }
            }
        }
    } else if mii_count != 0 {
        return Err(GemRejectReason::BadMiiContainer);
    }

    // Sender Name `[0x98..0xB8]` (16 x UTF-16LE, strictly NUL-terminated at or before [15]).
    let mut name_units = Vec::with_capacity(16);
    let mut saw_nul = false;
    for i in 0..16 {
        let ch = read_u16_le(body, 0x98 + i * 2);
        if ch == 0 {
            saw_nul = true;
        } else if saw_nul || !is_safe_utf16_unit(ch) {
            return Err(GemRejectReason::BadSenderName);
        } else {
            name_units.push(ch);
        }
    }
    if read_u16_le(body, 0x98 + 15 * 2) != 0 {
        return Err(GemRejectReason::BadSenderName);
    }
    let sender_name = String::from_utf16(&name_units).map_err(|_| GemRejectReason::BadSenderName)?;

    // Profile stats (mitigates `swprintf("%.2f")` stack/heap overflow at `0x0021D204`
    // and rejects `-0.0` sign-bit malleability).
    let stat1_bits = read_u32_le(body, 0xB8);
    let hunt_pct_bits = read_u32_le(body, 0xBC);
    if (stat1_bits & 0x8000_0000) != 0 || (hunt_pct_bits & 0x8000_0000) != 0 {
        return Err(GemRejectReason::BadProfileStat);
    }
    let stat1 = f32::from_bits(stat1_bits);
    let hunt_pct = f32::from_bits(hunt_pct_bits);
    let recv_cnt = read_u32_le(body, 0xC0);
    let record_stat = read_u32_le(body, 0xC4);
    if !stat1.is_finite() || !(0.0..=99_999.9).contains(&stat1) {
        return Err(GemRejectReason::BadProfileStat);
    }
    if !hunt_pct.is_finite() || !(0.0..=100.0).contains(&hunt_pct) {
        return Err(GemRejectReason::BadProfileStat);
    }
    if recv_cnt > MAX_PROFILE_COUNT || record_stat > MAX_PROFILE_COUNT {
        return Err(GemRejectReason::BadProfileStat);
    }

    // Weapon struct `[0xCC..0xEC]` (anti-cheat + OOB array crash defense).
    // Do NOT reject on `d0` bits `[0..9]` or `[22..31]` because real retail KIU
    // weapons in `01.SAV` carry non-zero high bits (`0x205..0x220`) that KIU's
    // import copy discards; we mask them out during canonicalization below.
    let d0 = read_u32_le(body, 0xD0);
    let cat = (d0 >> 10) & 0x1F;
    let idx = (d0 >> 15) & 0x0F;
    if cat >= 9 || idx >= 12 {
        return Err(GemRejectReason::BadWeaponIdentity);
    }
    let weapon_id = (cat * 12 + idx) as u8;

    let mut sum = 0.0f32;
    let mut saw_zero_star = false;
    let mut ranged_stars = 0u8;
    let mut melee_stars = 0u8;
    for i in 0..6 {
        let raw_star = read_u16_le(body, 0xD4 + i * 2);
        if (raw_star & 0xFF00) != 0 {
            return Err(GemRejectReason::BadWeaponStars);
        }
        if raw_star == 0 {
            saw_zero_star = true;
            continue;
        }
        if saw_zero_star {
            return Err(GemRejectReason::BadWeaponStars);
        }
        // Strictly reject negative stars (13..=16, 29..=32) and OOB (>= 33).
        if matches!(raw_star, 1..=12) {
            ranged_stars += 1;
            if ranged_stars > 1 {
                return Err(GemRejectReason::BadWeaponStars);
            }
        } else if matches!(raw_star, 17..=28) {
            melee_stars += 1;
            if melee_stars > 1 {
                return Err(GemRejectReason::BadWeaponStars);
            }
        } else {
            return Err(GemRejectReason::BadWeaponStars);
        }
        let sp = STAR_PARAMS[raw_star as usize];
        let cost = f32::from_bits(sp.cost_bits);
        sum += if sp.rank >= 0 { cost } else { -(cost * 0.5) };
    }

    let mut saw_zero_mod = false;
    let mut used_families = [false; 45];
    let mut used_groups = [false; 16];
    for i in 0..6 {
        let raw_mod = read_u16_le(body, 0xE0 + i * 2);
        if (raw_mod & 0xFF00) != 0 {
            return Err(GemRejectReason::BadWeaponModifiers);
        }
        if raw_mod == 0 {
            saw_zero_mod = true;
            continue;
        }
        if saw_zero_mod || raw_mod > 220 {
            return Err(GemRejectReason::BadWeaponModifiers);
        }
        let sk = SKILL_PARAMS[raw_mod as usize];
        let fam = sk.family as usize;
        if fam == 0 || fam >= used_families.len() || used_families[fam] {
            return Err(GemRejectReason::BadWeaponModifiers);
        }
        used_families[fam] = true;
        if sk.limit_group >= 0 {
            let g = sk.limit_group as usize;
            if g >= used_groups.len() || used_groups[g] {
                return Err(GemRejectReason::BadWeaponModifiers);
            }
            used_groups[g] = true;
            if is_weapon_group_excluded(weapon_id, sk.limit_group) {
                return Err(GemRejectReason::BadWeaponExclusion);
            }
        }
        let cost = f32::from_bits(sk.cost_bits);
        sum += if sk.rank >= 0 { cost } else { -(cost * 0.5) };
    }

    // Exact KIU `0x0016281C` f32 Value formula: `100.0f + sum * 2.2f` truncated toward 0.
    let weapon_value = (100.0f32 + sum * 2.2f32) as i32;
    if !(100..=350).contains(&weapon_value) {
        return Err(GemRejectReason::BadWeaponValue);
    }

    // Occupied flag & aux tail (`body[0xED..0xF0]` is 3-byte C struct alignment
    // padding observed non-zero on real retail KIU Outbox gems; `0xF0..0x124` must be 0).
    if body[0xEC] != 1 || body[0xF0..0x124].iter().any(|&b| b != 0) {
        return Err(GemRejectReason::BadOccupiedOrTail);
    }

    // Zero-trust canonicalization: build a fresh minimal CEC envelope.
    let mut canon_body = [0u8; KIU_GEM_BODY_SIZE];
    canon_body.copy_from_slice(body);
    canon_body[0x00..0x0C].fill(0);
    canon_body[0x94..0x98].fill(0);
    canon_body[0xCA..0xD0].fill(0);
    canon_body[0xC8] &= 0x01;
    canon_body[0xC9] = 0;
    if !mii_nonzero {
        canon_body[0x0C..0x94].fill(0);
    }
    let d0_canon = canonicalize_weapon_d0(d0);
    canon_body[0xD0..0xD4].copy_from_slice(&d0_canon.to_le_bytes());
    canon_body[0xEC] = 1;
    canon_body[0xED..0x124].fill(0);
    canon_body[0x124] = 0x05;
    canon_body[0x125..0x128].fill(0);

    let gem_hash = core_gem_hash_hex(&canon_body[0x04..0xEC]);

    let mut out = vec![0u8; CANON_CEC_MSG_SIZE];
    out[0x00..0x02].copy_from_slice(&MSG_MAGIC.to_le_bytes());
    out[0x04..0x08].copy_from_slice(&(CANON_CEC_MSG_SIZE as u32).to_le_bytes());
    out[0x08..0x0C].copy_from_slice(&(CANON_HDR_SIZE as u32).to_le_bytes());
    out[0x0C..0x10].copy_from_slice(&(KIU_GEM_BODY_SIZE as u32).to_le_bytes());
    out[0x10..0x14].copy_from_slice(&KIU_CEC_PROGRAM_ID.to_le_bytes());
    out[0x35] = 3; // send_and_recv

    // Type 4 extra header: `"Weapon Gem\0"` UTF-16LE zero-padded to 128 bytes.
    let eoff = MSG_HEADER_SIZE;
    out[eoff..eoff + 4].copy_from_slice(&4u32.to_le_bytes());
    out[eoff + 4..eoff + 8].copy_from_slice(&128u32.to_le_bytes());
    let title_off = eoff + 8;
    for (i, ch) in CANON_TITLE_UTF16.iter().enumerate() {
        out[title_off + i * 2..title_off + i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
    }

    out[CANON_HDR_SIZE..CANON_HDR_SIZE + KIU_GEM_BODY_SIZE].copy_from_slice(&canon_body);
    let mac = hmac_sha256(&KIU_CEC_HMAC_KEY, &canon_body);
    out[CANON_HDR_SIZE + KIU_GEM_BODY_SIZE..CANON_CEC_MSG_SIZE].copy_from_slice(&mac);

    Ok(ValidatedGem {
        canonical_cec: out,
        gem_hash,
        weapon_id,
        weapon_value,
        sender_name,
    })
}

/// Checks KIU's 5 weapon-specific modifier exclusion lists (`0x00CA87EC`).
#[inline]
pub fn is_weapon_group_excluded(weapon_id: u8, limit_group: i8) -> bool {
    match limit_group {
        5 => weapon_id == 71,
        6 => matches!(
            weapon_id,
            12 | 14 | 16 | 18 | 26 | 27 | 32 | 71 | 96 | 98 | 99 | 101 | 104
        ),
        7 => matches!(weapon_id, 31 | 90 | 91),
        8 | 9 => (60..=71).contains(&weapon_id),
        _ => false,
    }
}

/// Returns `true` for UTF-16 code units safe inside KIU's MSBT/`nw::font` renderer
/// and host egui toasts (bans C0/C1 controls incl. MSBT tag escapes `0x000E`/`0x000F`,
/// `0x007F`, BiDi override/isolate controls, surrogates, and non-characters).
#[inline]
pub fn is_safe_utf16_unit(ch: u16) -> bool {
    !(ch < 0x0020
        || ch == 0x007F
        || (0x0080..=0x009F).contains(&ch)
        || ch == 0x061C
        || (0x200E..=0x200F).contains(&ch)
        || (0x202A..=0x202E).contains(&ch)
        || (0x2066..=0x2069).contains(&ch)
        || (0xD800..=0xDFFF).contains(&ch)
        || ch >= 0xFFFE)
}

/// Standard big-endian CRC-16/CCITT (poly `0x1021`, init `0x0000`) used by `CFLStoreData`.
pub fn crc16_ccitt_be(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Computes the deterministic SHA-256 hex digest over the 232-byte core gem slice `[0x04..0xEC]`.
pub fn core_gem_hash_hex(core_232: &[u8]) -> String {
    let digest = Sha256::digest(core_232);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(hex_nibble(b >> 4));
        out.push(hex_nibble(b & 0x0F));
    }
    out
}

fn hex_nibble(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'a' + (n - 10)) as char,
        _ => unreachable!(),
    }
}

/// Normalizes a 232-byte `00.SAV` staging core slice (`body[0x04..0xEC]`) so
/// reused slots carrying stale trailing UTF-16 bytes, unused flag bits, or KIU's
/// `d0` bit 20 copy mutation still hash identically to `canon_body[0x04..0xEC]`.
pub fn normalize_staging_slot_core(raw_232: &[u8]) -> [u8; 232] {
    let mut core = [0u8; 232];
    let n = raw_232.len().min(232);
    core[..n].copy_from_slice(&raw_232[..n]);
    core[0x00..0x08].fill(0); // body[0x04..0x0C]
    core[0x90..0x94].fill(0); // body[0x94..0x98]
    // Zero sender-name bytes after the first UTF-16 NUL (`body[0x98..0xB8]`).
    let mut saw_nul = false;
    for i in 0..16 {
        let off = 0x94 + i * 2;
        if saw_nul {
            core[off] = 0;
            core[off + 1] = 0;
        } else if core[off] == 0 && core[off + 1] == 0 {
            saw_nul = true;
        }
    }
    core[0xC4] &= 0x01; // body[0xC8]
    core[0xC5..0xCC].fill(0); // body[0xC9..0xD0]
    let d0 = u32::from_le_bytes([core[0xCC], core[0xCD], core[0xCE], core[0xCF]]);
    let d0_canon = canonicalize_weapon_d0(d0);
    core[0xCC..0xD0].copy_from_slice(&d0_canon.to_le_bytes());
    core
}

/// Inspects `<user_dir>/savedata/<program_id:016X>/00.SAV` for occupied StreetPass
/// staging slots (`0x05D8`, stride `0xEC`, cap 50) and Outbox flags (`0x05D4`).
pub fn inspect_00_sav(user_dir: &Path, program_id: u64) -> Save00StreetPassInfo {
    let path = user_dir
        .join("savedata")
        .join(format!("{program_id:016X}"))
        .join("00.SAV");
    let Ok(bytes) = fs::read(path) else {
        return Save00StreetPassInfo::default();
    };
    if bytes.len() < KIU_SAVE00_SIZE {
        return Save00StreetPassInfo::default();
    }
    let outbox_flags = bytes[KIU_SAVE00_OUTBOX_FLAGS_OFF];
    let mut occupied_slots = 0usize;
    let mut staging_hashes = Vec::new();
    for i in 0..KIU_SAVE00_INBOX_SLOTS {
        let base = KIU_SAVE00_INBOX_OFF + i * KIU_SAVE00_INBOX_STRIDE;
        let occ_off = base + KIU_SAVE00_INBOX_STRIDE;
        if occ_off >= bytes.len() {
            break;
        }
        if bytes[occ_off] != 0 {
            occupied_slots += 1;
            let norm = normalize_staging_slot_core(&bytes[base + 4..base + 0xEC]);
            staging_hashes.push(core_gem_hash_hex(&norm));
        }
    }
    Save00StreetPassInfo {
        exists: true,
        occupied_slots,
        outbox_flags,
        staging_hashes,
    }
}

/// Result of reading the player's outgoing StreetPass gem from `00.SAV`.
#[derive(Debug, Clone)]
pub enum SavedPlayerGem {
    /// `00.SAV` was read in full and contains a valid outgoing player gem.
    Present(ValidatedGem),
    /// `00.SAV` was read in full (`>= KIU_SAVE00_SIZE`) and definitively has no
    /// active StreetPass gem (`flags & 0x70 == 0` or `outbox_occupied == 0`).
    None,
    /// `00.SAV` was missing, truncated, unreadable (I/O error), or held an invalid gem.
    Unreadable,
}

/// Inspects the player's outgoing StreetPass gem in `<user_dir>/savedata/<program_id:016X>/00.SAV`,
/// distinguishing a valid gem, a clean save with no gem, and a missing/partial/corrupt read.
pub fn inspect_saved_player_gem(user_dir: &Path, program_id: u64) -> SavedPlayerGem {
    let path = user_dir
        .join("savedata")
        .join(format!("{program_id:016X}"))
        .join("00.SAV");
    let Ok(save) = fs::read(path) else {
        return SavedPlayerGem::Unreadable;
    };
    if save.len() < KIU_SAVE00_SIZE {
        return SavedPlayerGem::Unreadable;
    }
    let saved = &save[KIU_SAVE00_OUTBOX_OFF..KIU_SAVE00_OUTBOX_OFF + KIU_GEM_BODY_SIZE];
    // No save file uses StreetPass, or the one that does has not made a gem.
    if save[KIU_SAVE00_OUTBOX_FLAGS_OFF] & 0x70 == 0 || saved[0xEC] == 0 {
        return SavedPlayerGem::None;
    }
    match validate_and_canonicalize_cec_gem(&saved_gem_message(saved)) {
        Ok(gem) => SavedPlayerGem::Present(gem),
        Err(_) => SavedPlayerGem::Unreadable,
    }
}

/// The gem the player has set for exchange, read from `<user_dir>/savedata/<program_id:016X>/00.SAV`.
/// The StreetPass menu shows this copy, and a save brought over from a 3DS has only this one: its
/// Outbox stayed on the console.
pub fn read_saved_player_gem(user_dir: &Path, program_id: u64) -> Option<ValidatedGem> {
    match inspect_saved_player_gem(user_dir, program_id) {
        SavedPlayerGem::Present(gem) => Some(gem),
        SavedPlayerGem::None | SavedPlayerGem::Unreadable => None,
    }
}

/// Builds the message KIU writes to its Outbox from the copy of the gem in `00.SAV`. They hold the
/// same data, except that the Outbox has the Mii wrapped and without its "favorite" mark.
fn saved_gem_message(saved: &[u8]) -> Vec<u8> {
    const MII_SIZE: usize = 96;
    let mut body = [0u8; KIU_GEM_BODY_SIZE];
    body[0x98..0xCA].copy_from_slice(&saved[0x98..0xCA]);
    body[0xD0..0xED].copy_from_slice(&saved[0xD0..0xED]);
    let mut mii = [0u8; MII_SIZE];
    mii.copy_from_slice(&saved[0x0C..0x0C + MII_SIZE]);
    let crc = |mii: &[u8; MII_SIZE]| crc16_ccitt_be(&mii[..94]).to_be_bytes();
    if mii.iter().any(|&b| b != 0) && mii[94..] == crc(&mii) {
        mii[0x19] &= !0x40;
        let sum = crc(&mii);
        mii[94..].copy_from_slice(&sum);
        body[0x0C..0x10].copy_from_slice(b"CFPB");
        body[0x10] = 1;
        body[0x20] = 1;
        body[0x24..0x24 + MII_SIZE].copy_from_slice(&mii);
        let tag = apt_wrap_tag(CFL_WRAP_NONCE_OFFSET, CFL_WRAP_NONCE_SIZE, &mii);
        body[0x24 + MII_SIZE..0x94].copy_from_slice(&tag);
    }
    sign_gem_body(&body)
}

/// Reads the live occupied StreetPass staging-slot count directly from KIU's
/// in-RAM `00.SAV` array (`[kiu_bss(0x00D6_36C4)] + 0x644`, stride `0xEC`).
pub fn read_guest_ram_staging_count(memory: &mut Memory) -> Option<usize> {
    let valid_ptr = |p: u32| (0x00D0_0000..0x2000_0000).contains(&p) && (p & 3) == 0;
    let save_mgr = memory.peek32(kiu_bss(KIU_SAVE_DATA_MGR_GLOBAL));
    if !valid_ptr(save_mgr) {
        return None;
    }
    let arr_base = save_mgr.wrapping_add(KIU_SAVE_DATA_MGR_INBOX_OFF);
    let mut count = 0usize;
    let mut occ = [0u8; 1];
    for i in 0..KIU_SAVE00_INBOX_SLOTS {
        let slot = arr_base.wrapping_add((i * KIU_SAVE00_INBOX_STRIDE) as u32);
        memory.read_bytes(slot.wrapping_add(KIU_SAVE00_INBOX_STRIDE as u32), &mut occ);
        if occ[0] != 0 {
            count += 1;
        }
    }
    Some(count)
}

/// Reads the canonical gem hashes of all occupied StreetPass staging slots in
/// KIU's in-RAM `00.SAV` array (`[kiu_bss(0x00D6_36C4)] + 0x644`, stride `0xEC`).
pub fn read_guest_ram_staging_hashes(memory: &mut Memory) -> Option<Vec<String>> {
    let valid_ptr = |p: u32| (0x00D0_0000..0x2000_0000).contains(&p) && (p & 3) == 0;
    let save_mgr = memory.peek32(kiu_bss(KIU_SAVE_DATA_MGR_GLOBAL));
    if !valid_ptr(save_mgr) {
        return None;
    }
    let arr_base = save_mgr.wrapping_add(KIU_SAVE_DATA_MGR_INBOX_OFF);
    let mut hashes = Vec::new();
    let mut occ = [0u8; 1];
    let mut core_raw = [0u8; 232];
    for i in 0..KIU_SAVE00_INBOX_SLOTS {
        let slot = arr_base.wrapping_add((i * KIU_SAVE00_INBOX_STRIDE) as u32);
        memory.read_bytes(slot.wrapping_add(KIU_SAVE00_INBOX_STRIDE as u32), &mut occ);
        if occ[0] != 0 {
            memory.read_bytes(slot.wrapping_add(4), &mut core_raw);
            let norm = normalize_staging_slot_core(&core_raw);
            hashes.push(core_gem_hash_hex(&norm));
        }
    }
    Some(hashes)
}

/// Marks the loaded save file as using StreetPass, as the game does when the player creates
/// their first gem, unless some file already is. The game saves it with the next gem it stores.
pub fn activate_guest_streetpass_file(memory: &mut Memory) {
    let save_mgr = memory.peek32(kiu_bss(KIU_SAVE_DATA_MGR_GLOBAL));
    if !(0x00D0_0000..0x2000_0000).contains(&save_mgr) || (save_mgr & 3) != 0 {
        return;
    }
    let (mut file, mut flags) = ([0u8; 1], [0u8; 1]);
    memory.read_bytes(save_mgr.wrapping_add(KIU_SAVE_DATA_MGR_ACTIVE_FILE_OFF), &mut file);
    let flags_at = save_mgr.wrapping_add(KIU_SAVE_DATA_MGR_STREETPASS_FLAGS_OFF);
    memory.read_bytes(flags_at, &mut flags);
    if let Some(flags) = streetpass_flags_activated(flags[0], file[0]) {
        memory.write_bytes(flags_at, &[flags]);
    }
}

fn streetpass_flags_activated(flags: u8, file: u8) -> Option<u8> {
    (flags & 0x70 == 0 && file < 3).then(|| flags | (0x10 << file))
}

/// Reads KIU's live `cecCecSystem` (`0x00D6_35D8`) and `cecCecThread` readiness flags.
/// Only safe to inject & signal `InfoEvent` when `sys_flags` has none of bits
/// `{0, 1, 2, 3, 6, 7}` set (`0xCF` mask: idle, not terminating/stopped/suspended/busy)
/// AND `cecCecThread+0x68` has bit 2 (`0x04`, waiting on `InfoEvent`) set and bit 3
/// (`0x08`, pending main-thread copy to `00.SAV`) clear.
pub fn read_guest_cec_ready_state(memory: &mut Memory) -> Option<GuestCecReadyState> {
    let valid_ptr = |p: u32| (0x00D0_0000..0x2000_0000).contains(&p) && (p & 3) == 0;
    let sys = memory.peek32(kiu_bss(KIU_CEC_SYSTEM_GLOBAL));
    if !valid_ptr(sys) {
        return None;
    }
    let mut sys_b = [0u8; 1];
    memory.read_bytes(sys.wrapping_add(0x80), &mut sys_b);
    let sys_flags = sys_b[0];
    let thread = memory.peek32(sys.wrapping_add(0x74));
    let thread_flags = if valid_ptr(thread) {
        let mut tb = [0u8; 1];
        memory.read_bytes(thread.wrapping_add(0x68), &mut tb);
        tb[0]
    } else {
        0
    };
    let safe_to_inject = (sys_flags & 0xCF) == 0 && (thread_flags & 0x0C) == 0x04;
    Some(GuestCecReadyState {
        sys_flags,
        thread_flags,
        safe_to_inject,
    })
}

/// Strict RFC 4648 base64 encoder (pure Rust, Switch-safe).
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Strict RFC 4648 base64 decoder (rejects whitespace, invalid chars, and bad padding).
pub fn base64_decode(input: &str) -> Result<Vec<u8>, &'static str> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    if (input.len() & 3) != 0 {
        return Err("invalid base64 length");
    }
    let val = |b: u8| -> Result<u8, &'static str> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err("invalid base64 character"),
        }
    };
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for (ci, chunk) in bytes.chunks_exact(4).enumerate() {
        let last = ci + 1 == bytes.len() / 4;
        let p2 = chunk[2] == b'=';
        let p3 = chunk[3] == b'=';
        if (p2 && !p3) || ((p2 || p3) && !last) {
            return Err("invalid base64 padding");
        }
        let v0 = val(chunk[0])?;
        let v1 = val(chunk[1])?;
        let v2 = if p2 { 0 } else { val(chunk[2])? };
        let v3 = if p3 { 0 } else { val(chunk[3])? };
        if p2 && (v1 & 0x0F) != 0 {
            return Err("non-canonical base64 padding bits");
        }
        if p3 && !p2 && (v2 & 0x03) != 0 {
            return Err("non-canonical base64 padding bits");
        }
        out.push((v0 << 2) | (v1 >> 4));
        if !p2 {
            out.push(((v1 & 0x0F) << 4) | (v2 >> 2));
        }
        if !p3 {
            out.push(((v2 & 0x03) << 6) | v3);
        }
    }
    Ok(out)
}

/// Builds a valid, properly HMAC-signed CEC Weapon Gem (useful for tests & local QA seeding).
pub fn build_synthetic_cec_gem(
    sender_name: &str,
    weapon_id: u8,
    stars: &[u16],
    skills: &[u16],
    hunt_pct: f32,
) -> Vec<u8> {
    let mut body = [0u8; KIU_GEM_BODY_SIZE];
    // Sender name UTF-16LE (max 15 chars + NUL).
    for (i, ch) in sender_name.encode_utf16().take(15).enumerate() {
        body[0x98 + i * 2..0x98 + i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
    }
    body[0xB8..0xBC].copy_from_slice(&12.5f32.to_le_bytes());
    body[0xBC..0xC0].copy_from_slice(&hunt_pct.to_le_bytes());
    body[0xC0..0xC4].copy_from_slice(&3u32.to_le_bytes());
    body[0xC4..0xC8].copy_from_slice(&42u32.to_le_bytes());
    let cat = (weapon_id / 12) as u32;
    let idx = (weapon_id % 12) as u32;
    let d0 = (cat << 10) | (idx << 15) | 0x0018_0000;
    body[0xD0..0xD4].copy_from_slice(&d0.to_le_bytes());
    for (i, &s) in stars.iter().take(6).enumerate() {
        body[0xD4 + i * 2..0xD4 + i * 2 + 2].copy_from_slice(&s.to_le_bytes());
    }
    for (i, &m) in skills.iter().take(6).enumerate() {
        body[0xE0 + i * 2..0xE0 + i * 2 + 2].copy_from_slice(&m.to_le_bytes());
    }
    body[0xEC] = 1;
    body[0x124] = 0x05;
    sign_gem_body(&body)
}

/// Wraps a gem body in a minimal signed message.
fn sign_gem_body(body: &[u8; KIU_GEM_BODY_SIZE]) -> Vec<u8> {
    let mut msg = vec![0u8; KIU_CEC_MIN_MSG_SIZE];
    msg[0x00..0x02].copy_from_slice(&MSG_MAGIC.to_le_bytes());
    msg[0x04..0x08].copy_from_slice(&(KIU_CEC_MIN_MSG_SIZE as u32).to_le_bytes());
    msg[0x08..0x0C].copy_from_slice(&(MSG_HEADER_SIZE as u32).to_le_bytes());
    msg[0x0C..0x10].copy_from_slice(&(KIU_GEM_BODY_SIZE as u32).to_le_bytes());
    msg[0x10..0x14].copy_from_slice(&KIU_CEC_PROGRAM_ID.to_le_bytes());
    msg[0x35] = 3;
    msg[MSG_HEADER_SIZE..MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE].copy_from_slice(body);
    let mac = hmac_sha256(&KIU_CEC_HMAC_KEY, body);
    msg[MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE..].copy_from_slice(&mac);
    msg
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resign(msg: &mut [u8]) {
        let hdr = read_u32_le(msg, 0x08) as usize;
        let body = read_u32_le(msg, 0x0C) as usize;
        let mac = hmac_sha256(&KIU_CEC_HMAC_KEY, &msg[hdr..hdr + body]);
        msg[hdr + body..hdr + body + HMAC_SIZE].copy_from_slice(&mac);
    }

    #[test]
    fn activating_a_file_never_takes_streetpass_from_another() {
        assert_eq!(streetpass_flags_activated(0x08, 0), Some(0x18));
        assert_eq!(streetpass_flags_activated(0x08, 1), Some(0x28));
        assert_eq!(streetpass_flags_activated(0x08, 2), Some(0x48));
        assert_eq!(streetpass_flags_activated(0x1D, 1), None);
        assert_eq!(streetpass_flags_activated(0x08, 3), None);
    }

    /// Writes a `00.SAV` holding a gem the way the game stores it, and the Outbox copy of it.
    fn save_with_gem(dir: &Path, program_id: u64, flags: u8) -> Vec<u8> {
        let mut plain = [0u8; 96];
        plain[0] = 3;
        plain[0x19] = 0x44;
        let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        plain[0x1A..0x20].copy_from_slice(&utf16("Pit"));
        plain[0x48..0x52].copy_from_slice(&utf16("Maker"));
        let crc = crc16_ccitt_be(&plain[..94]).to_be_bytes();
        plain[94..].copy_from_slice(&crc);

        let mut outbox = base_gem();
        let body = &mut outbox[MSG_HEADER_SIZE..MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE];
        let mut save = vec![0u8; KIU_SAVE00_SIZE];
        let saved = &mut save[KIU_SAVE00_OUTBOX_OFF..KIU_SAVE00_OUTBOX_OFF + KIU_GEM_BODY_SIZE];
        saved.copy_from_slice(body);
        saved[0x0C..0x6C].copy_from_slice(&plain);
        saved[0x70..0x74].copy_from_slice(b"junk");
        saved[0x124] = flags;
        let folder = dir.join("savedata").join(format!("{program_id:016X}"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("00.SAV"), &save).unwrap();

        let mut shared = plain;
        shared[0x19] = 0x04;
        let crc = crc16_ccitt_be(&shared[..94]).to_be_bytes();
        shared[94..].copy_from_slice(&crc);
        body[0x0C..0x11].copy_from_slice(b"CFPB\x01");
        body[0x20] = 1;
        body[0x24..0x84].copy_from_slice(&shared);
        body[0x84..0x94].copy_from_slice(&apt_wrap_tag(CFL_WRAP_NONCE_OFFSET, CFL_WRAP_NONCE_SIZE, &shared));
        resign(&mut outbox);
        outbox
    }

    #[test]
    fn gem_in_the_save_matches_the_outbox_copy() {
        let dir = std::env::temp_dir().join(format!("unx_sp_saved_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(read_saved_player_gem(&dir, 1).is_none(), "no save");
        let outbox = save_with_gem(&dir, 1, 0x1D);
        let saved = read_saved_player_gem(&dir, 1).expect("gem in save");
        let outbox = validate_and_canonicalize_cec_gem(&outbox).unwrap();
        assert_eq!(saved.gem_hash, outbox.gem_hash);
        assert_eq!(saved.canonical_cec, outbox.canonical_cec);
        save_with_gem(&dir, 1, 0x08);
        assert!(read_saved_player_gem(&dir, 1).is_none(), "no file uses StreetPass");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_saved_player_gem_distinguishes_present_none_and_unreadable() {
        let dir = std::env::temp_dir().join(format!("unx_sp_inspect_saved_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let save_path = dir.join("savedata").join(format!("{:016X}", 1u64)).join("00.SAV");

        // Missing file -> Unreadable.
        assert!(matches!(inspect_saved_player_gem(&dir, 1), SavedPlayerGem::Unreadable));

        // Truncated (partial) file -> Unreadable.
        fs::create_dir_all(save_path.parent().unwrap()).unwrap();
        fs::write(&save_path, vec![0u8; KIU_SAVE00_SIZE - 1]).unwrap();
        assert!(matches!(inspect_saved_player_gem(&dir, 1), SavedPlayerGem::Unreadable));

        // Full-size save with flags = 0x08 -> None.
        let mut clean = vec![0u8; KIU_SAVE00_SIZE];
        clean[KIU_SAVE00_OUTBOX_FLAGS_OFF] = 0x08;
        fs::write(&save_path, &clean).unwrap();
        assert!(matches!(inspect_saved_player_gem(&dir, 1), SavedPlayerGem::None));

        // Full-size save with flags = 0x1D and occ = 0 -> None.
        clean[KIU_SAVE00_OUTBOX_FLAGS_OFF] = 0x1D;
        clean[KIU_SAVE00_OUTBOX_OFF + 0xEC] = 0;
        fs::write(&save_path, &clean).unwrap();
        assert!(matches!(inspect_saved_player_gem(&dir, 1), SavedPlayerGem::None));

        // Full-size save with flags = 0x1D and occ = 1 but invalid weapon bytes -> Unreadable.
        clean[KIU_SAVE00_OUTBOX_OFF + 0xEC] = 1;
        clean[KIU_SAVE00_OUTBOX_OFF + 0xD0..KIU_SAVE00_OUTBOX_OFF + 0xD4]
            .copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        fs::write(&save_path, &clean).unwrap();
        assert!(matches!(inspect_saved_player_gem(&dir, 1), SavedPlayerGem::Unreadable));

        // Valid saved gem -> Present.
        save_with_gem(&dir, 1, 0x1D);
        assert!(matches!(inspect_saved_player_gem(&dir, 1), SavedPlayerGem::Present(_)));

        let _ = fs::remove_dir_all(&dir);
    }

    fn base_gem() -> Vec<u8> {
        build_synthetic_cec_gem("Pit", 0, &[6, 20], &[4, 86, 130], 50.25)
    }

    #[test]
    fn valid_gem_canonicalizes_and_matches_golden_hash() {
        let raw = base_gem();
        let v = validate_and_canonicalize_cec_gem(&raw).expect("valid gem");
        assert_eq!(v.canonical_cec.len(), CANON_CEC_MSG_SIZE);
        assert_eq!(v.weapon_id, 0);
        assert_eq!(v.weapon_name(), "First Blade");
        assert_eq!(v.sender_name, "Pit");
        assert!((100..=350).contains(&v.weapon_value), "val={}", v.weapon_value);
        // Re-validating canonical output is idempotent with identical hash.
        let v2 = validate_and_canonicalize_cec_gem(&v.canonical_cec).expect("idempotent");
        assert_eq!(v.gem_hash, v2.gem_hash);
        assert_eq!(v.canonical_cec, v2.canonical_cec);
    }

    #[test]
    fn adversarial_outer_envelope_and_hmac_attacks_rejected() {
        let raw = base_gem();

        // 1. Truncated / oversized.
        assert_eq!(
            validate_and_canonicalize_cec_gem(&raw[..439]).unwrap_err(),
            GemRejectReason::BadMessageSize
        );
        let mut big = vec![0u8; 4096];
        big[..raw.len()].copy_from_slice(&raw);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&big).unwrap_err(),
            GemRejectReason::BadMessageSize
        );

        // 2. Bad magic.
        let mut m = raw.clone();
        m[0] ^= 1;
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadMagicOrHeader
        );

        // 3. header_size < 0x70 underflow attack.
        let mut m = raw.clone();
        m[0x08..0x0C].copy_from_slice(&0x6Fu32.to_le_bytes());
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadMagicOrHeader
        );

        // 4. body_size != 296 (stale RAM import bug).
        let mut m = raw.clone();
        m[0x0C..0x10].copy_from_slice(&295u32.to_le_bytes());
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadMessageSize
        );

        // 5. Wrong program_id.
        let mut m = raw.clone();
        m[0x10..0x14].copy_from_slice(&0x0003_0100u32.to_le_bytes());
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadProgramId
        );

        // 6. Bad send_method and send_count/forward_count combo.
        let mut m = raw.clone();
        m[0x35] = 4;
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadSendMeta
        );
        let mut m = raw.clone();
        m[0x6C] = 2;
        m[0x6D] = 2;
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadSendMeta
        );

        // 7. 1-bit HMAC flip.
        let mut m = raw.clone();
        m[raw.len() - 1] ^= 0x01;
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadHmac
        );

        // 8. 17 extra headers (overflows nn::cec 16-entry array).
        let mut eh = Vec::new();
        for _ in 0..17 {
            eh.extend_from_slice(&4u32.to_le_bytes());
            eh.extend_from_slice(&0u32.to_le_bytes());
        }
        let hdr_sz = MSG_HEADER_SIZE + eh.len();
        let total = hdr_sz + KIU_GEM_BODY_SIZE + HMAC_SIZE;
        let mut m = vec![0u8; total];
        m[..MSG_HEADER_SIZE].copy_from_slice(&raw[..MSG_HEADER_SIZE]);
        m[0x04..0x08].copy_from_slice(&(total as u32).to_le_bytes());
        m[0x08..0x0C].copy_from_slice(&(hdr_sz as u32).to_le_bytes());
        m[MSG_HEADER_SIZE..hdr_sz].copy_from_slice(&eh);
        m[hdr_sz..hdr_sz + KIU_GEM_BODY_SIZE]
            .copy_from_slice(&raw[MSG_HEADER_SIZE..MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE]);
        resign(&mut m);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadExtraHeader
        );

        // 9. Extra header type-4 (UTF-16 title) with MSBT 0x000E control code.
        let m_len = (MSG_HEADER_SIZE + 12 + KIU_GEM_BODY_SIZE + HMAC_SIZE) as u32;
        let mut m = vec![0u8; m_len as usize];
        let hdr_sz = MSG_HEADER_SIZE + 12;
        m[..MSG_HEADER_SIZE].copy_from_slice(&raw[..MSG_HEADER_SIZE]);
        m[0x04..0x08].copy_from_slice(&m_len.to_le_bytes());
        m[0x08..0x0C].copy_from_slice(&(hdr_sz as u32).to_le_bytes());
        m[MSG_HEADER_SIZE..MSG_HEADER_SIZE + 4].copy_from_slice(&4u32.to_le_bytes());
        m[MSG_HEADER_SIZE + 4..MSG_HEADER_SIZE + 8].copy_from_slice(&4u32.to_le_bytes());
        m[MSG_HEADER_SIZE + 8..MSG_HEADER_SIZE + 10].copy_from_slice(&0x000Eu16.to_le_bytes());
        m[hdr_sz..hdr_sz + KIU_GEM_BODY_SIZE]
            .copy_from_slice(&raw[MSG_HEADER_SIZE..MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE]);
        resign(&mut m);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadExtraHeader
        );

        // 9b. Real retail KIU shape: EH type 2 (3200B binary icon) + EH type 4 (128B UTF-16
        //     title) + body[0xED..0xEF] = [0xF8, 0xF2] + body[0x124] = 0x0D passes & strips to 576B.
        let hdr_sz = MSG_HEADER_SIZE + (8 + 3200) + (8 + 128);
        let total = hdr_sz + KIU_GEM_BODY_SIZE + HMAC_SIZE;
        let mut rk = vec![0u8; total];
        rk[..MSG_HEADER_SIZE].copy_from_slice(&raw[..MSG_HEADER_SIZE]);
        rk[0x04..0x08].copy_from_slice(&(total as u32).to_le_bytes());
        rk[0x08..0x0C].copy_from_slice(&(hdr_sz as u32).to_le_bytes());
        rk[0x6C] = 0xFF;
        rk[0x6D] = 1;
        let mut p = MSG_HEADER_SIZE;
        rk[p..p + 4].copy_from_slice(&2u32.to_le_bytes());
        rk[p + 4..p + 8].copy_from_slice(&3200u32.to_le_bytes());
        rk[p + 8..p + 8 + 3200].fill(0xEE); // non-UTF16 binary icon bytes
        p += 8 + 3200;
        rk[p..p + 4].copy_from_slice(&4u32.to_le_bytes());
        rk[p + 4..p + 8].copy_from_slice(&128u32.to_le_bytes());
        for (i, ch) in CANON_TITLE_UTF16.iter().enumerate() {
            rk[p + 8 + i * 2..p + 8 + i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
        }
        rk[hdr_sz..hdr_sz + KIU_GEM_BODY_SIZE]
            .copy_from_slice(&raw[MSG_HEADER_SIZE..MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE]);
        rk[hdr_sz + 0xED] = 0xF8;
        rk[hdr_sz + 0xEE] = 0xF2;
        rk[hdr_sz + 0x124] = 0x0D;
        resign(&mut rk);
        let rv = validate_and_canonicalize_cec_gem(&rk).expect("real KIU shape must pass");
        assert_eq!(rv.canonical_cec.len(), CANON_CEC_MSG_SIZE);
        assert_eq!(rv.canonical_cec[CANON_HDR_SIZE + 0xED], 0);
        assert_eq!(rv.canonical_cec[CANON_HDR_SIZE + 0x124], 0x05);

        // 10. Extra header with unknown type 99.
        let m_len = (MSG_HEADER_SIZE + 8 + KIU_GEM_BODY_SIZE + HMAC_SIZE) as u32;
        let mut m = vec![0u8; m_len as usize];
        let hdr_sz = MSG_HEADER_SIZE + 8;
        m[..MSG_HEADER_SIZE].copy_from_slice(&raw[..MSG_HEADER_SIZE]);
        m[0x04..0x08].copy_from_slice(&m_len.to_le_bytes());
        m[0x08..0x0C].copy_from_slice(&(hdr_sz as u32).to_le_bytes());
        m[MSG_HEADER_SIZE..MSG_HEADER_SIZE + 4].copy_from_slice(&99u32.to_le_bytes());
        m[hdr_sz..hdr_sz + KIU_GEM_BODY_SIZE]
            .copy_from_slice(&raw[MSG_HEADER_SIZE..MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE]);
        resign(&mut m);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadExtraHeader
        );
    }

    #[test]
    fn adversarial_payload_crash_and_mii_attacks_rejected() {
        let raw = base_gem();

        // 1. Treasure Hunt % stack/heap overflow (1e30f, NaN, Inf, -1.0, 100.1).
        for bad_f32 in [1e30f32, f32::NAN, f32::INFINITY, -1.0, 100.01] {
            let mut m = raw.clone();
            m[MSG_HEADER_SIZE + 0xBC..MSG_HEADER_SIZE + 0xC0]
                .copy_from_slice(&bad_f32.to_le_bytes());
            resign(&mut m);
            assert_eq!(
                validate_and_canonicalize_cec_gem(&m).unwrap_err(),
                GemRejectReason::BadProfileStat
            );
        }

        // 2. Stat1 overflow.
        let mut m = raw.clone();
        m[MSG_HEADER_SIZE + 0xB8..MSG_HEADER_SIZE + 0xBC]
            .copy_from_slice(&1e20f32.to_le_bytes());
        resign(&mut m);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadProfileStat
        );

        // 3. Sender Name MSBT 0x000E, 0x000F, unpaired surrogate, missing NUL, non-zero after NUL.
        for bad_unit in [0x000Eu16, 0x000F, 0x0001, 0x007F, 0xD800, 0xFFFF] {
            let mut m = raw.clone();
            m[MSG_HEADER_SIZE + 0x98..MSG_HEADER_SIZE + 0x9A]
                .copy_from_slice(&bad_unit.to_le_bytes());
            resign(&mut m);
            assert_eq!(
                validate_and_canonicalize_cec_gem(&m).unwrap_err(),
                GemRejectReason::BadSenderName
            );
        }
        let mut m = raw.clone();
        for i in 0..16 {
            m[MSG_HEADER_SIZE + 0x98 + i * 2..MSG_HEADER_SIZE + 0x98 + i * 2 + 2]
                .copy_from_slice(&(b'A' as u16).to_le_bytes());
        }
        resign(&mut m);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadSenderName
        );
        let mut m = raw.clone();
        m[MSG_HEADER_SIZE + 0x98 + 10..MSG_HEADER_SIZE + 0x98 + 12]
            .copy_from_slice(&(b'X' as u16).to_le_bytes());
        resign(&mut m);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadSenderName
        );

        // 4. Forged official gift gem (body[0xC8] = 0x02).
        let mut m = raw.clone();
        m[MSG_HEADER_SIZE + 0xC8] = 0x02;
        resign(&mut m);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadSenderFlags
        );

        // 5. Valid wrapped Mii (with CFPB header) passes; bad header, CRC, or 0x000E rejected.
        let mut plain_mii = [0u8; 96];
        plain_mii[0x1A..0x1C].copy_from_slice(&(b'M' as u16).to_le_bytes());
        let crc = crc16_ccitt_be(&plain_mii[..94]);
        plain_mii[94..96].copy_from_slice(&crc.to_be_bytes());
        let tag = apt_wrap_tag(CFL_WRAP_NONCE_OFFSET, CFL_WRAP_NONCE_SIZE, &plain_mii);
        let mut m = raw.clone();
        m[MSG_HEADER_SIZE + 0x0C..MSG_HEADER_SIZE + 0x10].copy_from_slice(b"CFPB");
        m[MSG_HEADER_SIZE + 0x10] = 0x01;
        m[MSG_HEADER_SIZE + 0x20..MSG_HEADER_SIZE + 0x22].copy_from_slice(&1u16.to_le_bytes());
        m[MSG_HEADER_SIZE + 0x24..MSG_HEADER_SIZE + 0x84].copy_from_slice(&plain_mii);
        m[MSG_HEADER_SIZE + 0x84..MSG_HEADER_SIZE + 0x94].copy_from_slice(&tag);
        resign(&mut m);
        assert!(validate_and_canonicalize_cec_gem(&m).is_ok());

        // Corrupt CFPB magic, presence bitmask, or padding bytes.
        let mut bad_hdr = m.clone();
        bad_hdr[MSG_HEADER_SIZE + 0x0C] = b'X';
        resign(&mut bad_hdr);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&bad_hdr).unwrap_err(),
            GemRejectReason::BadMiiContainer
        );
        let mut bad_mask = m.clone();
        bad_mask[MSG_HEADER_SIZE + 0x10] = 0x00;
        resign(&mut bad_mask);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&bad_mask).unwrap_err(),
            GemRejectReason::BadMiiContainer
        );
        let mut bad_pad = m.clone();
        bad_pad[MSG_HEADER_SIZE + 0x22] = 0x01;
        resign(&mut bad_pad);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&bad_pad).unwrap_err(),
            GemRejectReason::BadMiiContainer
        );

        // Bad Mii CRC (with valid APT tag).
        let mut bad_mii = plain_mii;
        bad_mii[95] ^= 0xFF;
        let bad_tag = apt_wrap_tag(CFL_WRAP_NONCE_OFFSET, CFL_WRAP_NONCE_SIZE, &bad_mii);
        let mut m2 = m.clone();
        m2[MSG_HEADER_SIZE + 0x24..MSG_HEADER_SIZE + 0x84].copy_from_slice(&bad_mii);
        m2[MSG_HEADER_SIZE + 0x84..MSG_HEADER_SIZE + 0x94].copy_from_slice(&bad_tag);
        resign(&mut m2);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m2).unwrap_err(),
            GemRejectReason::BadMiiContainer
        );

        // Mii name containing 0x000E escape or Creator name containing 0x000E escape.
        let mut e_mii = plain_mii;
        e_mii[0x1A..0x1C].copy_from_slice(&0x000Eu16.to_le_bytes());
        let ecrc = crc16_ccitt_be(&e_mii[..94]);
        e_mii[94..96].copy_from_slice(&ecrc.to_be_bytes());
        let etag = apt_wrap_tag(CFL_WRAP_NONCE_OFFSET, CFL_WRAP_NONCE_SIZE, &e_mii);
        let mut m3 = m.clone();
        m3[MSG_HEADER_SIZE + 0x24..MSG_HEADER_SIZE + 0x84].copy_from_slice(&e_mii);
        m3[MSG_HEADER_SIZE + 0x84..MSG_HEADER_SIZE + 0x94].copy_from_slice(&etag);
        resign(&mut m3);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m3).unwrap_err(),
            GemRejectReason::BadMiiContainer
        );

        let mut c_mii = plain_mii;
        c_mii[0x48..0x4A].copy_from_slice(&0x000Eu16.to_le_bytes());
        let ccrc = crc16_ccitt_be(&c_mii[..94]);
        c_mii[94..96].copy_from_slice(&ccrc.to_be_bytes());
        let ctag = apt_wrap_tag(CFL_WRAP_NONCE_OFFSET, CFL_WRAP_NONCE_SIZE, &c_mii);
        let mut m4 = m;
        m4[MSG_HEADER_SIZE + 0x24..MSG_HEADER_SIZE + 0x84].copy_from_slice(&c_mii);
        m4[MSG_HEADER_SIZE + 0x84..MSG_HEADER_SIZE + 0x94].copy_from_slice(&ctag);
        resign(&mut m4);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m4).unwrap_err(),
            GemRejectReason::BadMiiContainer
        );

        // 6. Non-zero padding / occupied=0 / dirty aux tail.
        let mut m = raw.clone();
        m[MSG_HEADER_SIZE] = 1;
        resign(&mut m);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::NonZeroPadding
        );
        let mut m = raw.clone();
        m[MSG_HEADER_SIZE + 0xEC] = 0;
        resign(&mut m);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadOccupiedOrTail
        );
        let mut m = raw.clone();
        m[MSG_HEADER_SIZE + 0xF0] = 0xAA;
        resign(&mut m);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadOccupiedOrTail
        );
    }

    #[test]
    fn adversarial_weapon_anticheat_and_oob_attacks_rejected() {
        // OOB skill index 221.
        let g = build_synthetic_cec_gem("Hax", 0, &[1], &[221], 10.0);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&g).unwrap_err(),
            GemRejectReason::BadWeaponModifiers
        );

        // OOB star index 33 & illegal negative stars 13, 29.
        for bad_star in [13u16, 16, 29, 32, 33, 255] {
            let g = build_synthetic_cec_gem("Hax", 0, &[bad_star], &[], 10.0);
            assert_eq!(
                validate_and_canonicalize_cec_gem(&g).unwrap_err(),
                GemRejectReason::BadWeaponStars
            );
        }

        // Duplicate ranged stars (2 ranged entries) & non-zero after zero.
        assert_eq!(
            validate_and_canonicalize_cec_gem(&build_synthetic_cec_gem("Hax", 0, &[1, 2], &[], 0.0))
                .unwrap_err(),
            GemRejectReason::BadWeaponStars
        );
        assert_eq!(
            validate_and_canonicalize_cec_gem(&build_synthetic_cec_gem("Hax", 0, &[0, 1], &[], 0.0))
                .unwrap_err(),
            GemRejectReason::BadWeaponStars
        );

        // 6x duplicate addLimitGroup==-1 modifier (`Melee dash attack +4` = 58).
        assert_eq!(
            validate_and_canonicalize_cec_gem(&build_synthetic_cec_gem(
                "Hax",
                0,
                &[],
                &[58, 58, 58, 58, 58, 58],
                0.0
            ))
            .unwrap_err(),
            GemRejectReason::BadWeaponModifiers
        );

        // Same limit group (Shot def + Overall def = 106, 134 -> grp=1).
        assert_eq!(
            validate_and_canonicalize_cec_gem(&build_synthetic_cec_gem(
                "Hax",
                0,
                &[],
                &[106, 134],
                0.0
            ))
            .unwrap_err(),
            GemRejectReason::BadWeaponModifiers
        );

        // Same family 36 (Shot Range +1 = 179 grp 5, Shot Range -1 = 182 grp 6).
        assert_eq!(
            validate_and_canonicalize_cec_gem(&build_synthetic_cec_gem(
                "Hax",
                0,
                &[],
                &[179, 182],
                0.0
            ))
            .unwrap_err(),
            GemRejectReason::BadWeaponModifiers
        );

        // All 5 weapon-specific exclusions.
        assert_eq!(
            validate_and_canonicalize_cec_gem(&build_synthetic_cec_gem("Hax", 71, &[], &[179], 0.0))
                .unwrap_err(),
            GemRejectReason::BadWeaponExclusion
        );
        assert_eq!(
            validate_and_canonicalize_cec_gem(&build_synthetic_cec_gem("Hax", 12, &[], &[182], 0.0))
                .unwrap_err(),
            GemRejectReason::BadWeaponExclusion
        );
        assert_eq!(
            validate_and_canonicalize_cec_gem(&build_synthetic_cec_gem("Hax", 31, &[], &[185], 0.0))
                .unwrap_err(),
            GemRejectReason::BadWeaponExclusion
        );
        assert_eq!(
            validate_and_canonicalize_cec_gem(&build_synthetic_cec_gem("Hax", 60, &[], &[25], 0.0))
                .unwrap_err(),
            GemRejectReason::BadWeaponExclusion
        );
        assert_eq!(
            validate_and_canonicalize_cec_gem(&build_synthetic_cec_gem("Hax", 65, &[], &[31], 0.0))
                .unwrap_err(),
            GemRejectReason::BadWeaponExclusion
        );

        // Over-value (> 350): 6★/6★ + Overall def +8 + Item atk +4 + Miracle atk +4 + Health +6 + Speed +4 + Shot homing +3.
        let over = build_synthetic_cec_gem("Hax", 0, &[12, 28], &[134, 68, 64, 74, 86, 187], 0.0);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&over).unwrap_err(),
            GemRejectReason::BadWeaponValue
        );

        // Sub-100 value bypass (negative value): only negative mods.
        let under = build_synthetic_cec_gem("Hax", 0, &[], &[138, 90, 78], 0.0);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&under).unwrap_err(),
            GemRejectReason::BadWeaponValue
        );

        // Invalid cat=9 / idx=12 rejected.
        let mut m = base_gem();
        let bad_d0 = (9u32 << 10) | (0u32 << 15);
        m[MSG_HEADER_SIZE + 0xD0..MSG_HEADER_SIZE + 0xD4].copy_from_slice(&bad_d0.to_le_bytes());
        resign(&mut m);
        assert_eq!(
            validate_and_canonicalize_cec_gem(&m).unwrap_err(),
            GemRejectReason::BadWeaponIdentity
        );

        // Real 01.SAV-style d0 with high 10 bits (0x20A -> 0x8284_0C00) and bit19=1, bit20=0
        // MUST pass and canonicalize with high bits cleared and bit20 synchronized to bit19.
        let mut m = base_gem();
        let real_d0 = 0x8284_0C00u32 | (1u32 << 19) | 0x0001u32;
        m[MSG_HEADER_SIZE + 0xD0..MSG_HEADER_SIZE + 0xD4].copy_from_slice(&real_d0.to_le_bytes());
        resign(&mut m);
        let ok = validate_and_canonicalize_cec_gem(&m).expect("real 01.SAV d0 must pass");
        let canon_d0 = read_u32_le(&ok.canonical_cec, CANON_HDR_SIZE + 0xD0);
        assert_eq!(canon_d0 & !0x003F_FC00, 0);
        assert_eq!((canon_d0 >> 19) & 1, 1);
        assert_eq!((canon_d0 >> 20) & 1, 1);

        // Forged gem with bit19=0 and bit20=0 must canonicalize with both bit19=1 and bit20=1.
        let mut m = base_gem();
        let no_gem_bits_d0 = 0x0000_0C00u32;
        m[MSG_HEADER_SIZE + 0xD0..MSG_HEADER_SIZE + 0xD4]
            .copy_from_slice(&no_gem_bits_d0.to_le_bytes());
        resign(&mut m);
        let ok = validate_and_canonicalize_cec_gem(&m).expect("forged bit19=0 canonicalizes");
        let canon_d0 = read_u32_le(&ok.canonical_cec, CANON_HDR_SIZE + 0xD0);
        assert_eq!((canon_d0 >> 19) & 1, 1);
        assert_eq!((canon_d0 >> 20) & 1, 1);
    }

    #[test]
    fn c1_bidi_neg_zero_and_staging_norm_and_ready_gates() {
        let raw = base_gem();
        // C1 control (0x0085), BiDi override (0x202E), isolate (0x2066).
        for bad_unit in [0x0085u16, 0x061C, 0x200E, 0x202E, 0x2066] {
            let mut m = raw.clone();
            m[MSG_HEADER_SIZE + 0x98..MSG_HEADER_SIZE + 0x9A]
                .copy_from_slice(&bad_unit.to_le_bytes());
            resign(&mut m);
            assert_eq!(
                validate_and_canonicalize_cec_gem(&m).unwrap_err(),
                GemRejectReason::BadSenderName
            );
        }
        // IEEE-754 -0.0 rejected for both stat1 and hunt_pct.
        for off in [0xB8usize, 0xBCusize] {
            let mut m = raw.clone();
            m[MSG_HEADER_SIZE + off..MSG_HEADER_SIZE + off + 4]
                .copy_from_slice(&0x8000_0000u32.to_le_bytes());
            resign(&mut m);
            assert_eq!(
                validate_and_canonicalize_cec_gem(&m).unwrap_err(),
                GemRejectReason::BadProfileStat
            );
        }
        // Reused 00.SAV slot with stale trailing name bytes + bit20 flip matches canon hash.
        let mut real_out = raw.clone();
        let d0_out = 0x8284_0C00u32 | (1u32 << 19);
        real_out[MSG_HEADER_SIZE + 0xD0..MSG_HEADER_SIZE + 0xD4]
            .copy_from_slice(&d0_out.to_le_bytes());
        resign(&mut real_out);
        let validated = validate_and_canonicalize_cec_gem(&real_out).unwrap();
        let mut slot = [0u8; 232];
        slot.copy_from_slice(&real_out[MSG_HEADER_SIZE + 0x04..MSG_HEADER_SIZE + 0xEC]);
        slot[0x94 + 20] = b'Z'; // stale byte past NUL
        slot[0xCC..0xD0].copy_from_slice(&(d0_out | (1 << 20) | 0x05).to_le_bytes());
        let norm = normalize_staging_slot_core(&slot);
        assert_eq!(core_gem_hash_hex(&norm), validated.gem_hash);

        // read_guest_cec_ready_state rejects pending-drain bit 3 and busy sys_flags.
        use zakuro_core::memory::{MemoryRegion, MemoryState, Permission};
        let mut mem = Memory::new(false, 64 * 1024 * 1024);
        let b_bss = mem.phys.allocate(MemoryRegion::Application, 0x1000).unwrap();
        mem.map(kiu_bss(KIU_CEC_SYSTEM_GLOBAL) & !0xFFF, b_bss.addr, 0x1000, Permission::RW, MemoryState::Private);
        let b_sys = mem.phys.allocate(MemoryRegion::Application, 0x1000).unwrap();
        mem.map(0x00D8_0000, b_sys.addr, 0x1000, Permission::RW, MemoryState::Private);
        let b_thr = mem.phys.allocate(MemoryRegion::Application, 0x1000).unwrap();
        mem.map(0x00D9_0000, b_thr.addr, 0x1000, Permission::RW, MemoryState::Private);
        let sys_ptr = 0x00D8_0000u32;
        let thr_ptr = 0x00D9_0000u32;
        mem.write_bytes(kiu_bss(KIU_CEC_SYSTEM_GLOBAL), &sys_ptr.to_le_bytes());
        mem.write_bytes(sys_ptr + 0x74, &thr_ptr.to_le_bytes());
        mem.write_bytes(sys_ptr + 0x80, &[0x00]);
        mem.write_bytes(thr_ptr + 0x68, &[0x04]);
        assert!(read_guest_cec_ready_state(&mut mem).unwrap().safe_to_inject);
        mem.write_bytes(thr_ptr + 0x68, &[0x0C]); // bit 3 pending drain
        assert!(!read_guest_cec_ready_state(&mut mem).unwrap().safe_to_inject);
        mem.write_bytes(thr_ptr + 0x68, &[0x04]);
        for busy in [0x01u8, 0x02, 0x04, 0x08, 0x40, 0x80] {
            mem.write_bytes(sys_ptr + 0x80, &[busy]);
            assert!(!read_guest_cec_ready_state(&mut mem).unwrap().safe_to_inject);
        }
    }

    #[test]
    fn base64_strict_roundtrip_and_padding_checks() {
        for len in [0usize, 1, 2, 3, 4, 17, 296, 608] {
            let data: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let enc = base64_encode(&data);
            assert_eq!(base64_decode(&enc).unwrap(), data);
        }
        assert!(base64_decode("abc").is_err());
        assert!(base64_decode("ab=c").is_err());
        assert!(base64_decode("AB==").is_err()); // non-zero trailing pad bits
        assert!(base64_decode("ab cd").is_err());
    }

    #[test]
    fn cross_language_golden_parity_vector() {
        let mut raw = build_synthetic_cec_gem("Pit", 0, &[6, 20], &[4, 86, 130], 50.25);
        // Add real 01.SAV-style d0 (hi10 = 0x20A, bit19=1, bit0=1) and valid CFPB wrapped Mii.
        let real_d0 = 0x8284_0000u32 | (1u32 << 19) | 0x0001u32;
        raw[MSG_HEADER_SIZE + 0xD0..MSG_HEADER_SIZE + 0xD4]
            .copy_from_slice(&real_d0.to_le_bytes());
        let mut plain_mii = [0u8; 96];
        plain_mii[0x1A..0x1C].copy_from_slice(&(b'M' as u16).to_le_bytes());
        let crc = crc16_ccitt_be(&plain_mii[..94]);
        plain_mii[94..96].copy_from_slice(&crc.to_be_bytes());
        let tag = apt_wrap_tag(CFL_WRAP_NONCE_OFFSET, CFL_WRAP_NONCE_SIZE, &plain_mii);
        raw[MSG_HEADER_SIZE + 0x0C..MSG_HEADER_SIZE + 0x10].copy_from_slice(b"CFPB");
        raw[MSG_HEADER_SIZE + 0x10] = 0x01;
        raw[MSG_HEADER_SIZE + 0x20..MSG_HEADER_SIZE + 0x22].copy_from_slice(&1u16.to_le_bytes());
        raw[MSG_HEADER_SIZE + 0x24..MSG_HEADER_SIZE + 0x84].copy_from_slice(&plain_mii);
        raw[MSG_HEADER_SIZE + 0x84..MSG_HEADER_SIZE + 0x94].copy_from_slice(&tag);
        resign(&mut raw);

        let v = validate_and_canonicalize_cec_gem(&raw).expect("golden vector valid");
        let b64 = base64_encode(&v.canonical_cec);
        const GOLDEN_HASH_576: &str =
            "bcba5cfc5f3c32cd6ab5fcc9683ec8a9f24a37ca13993720cf7c1109be806be6";
        const GOLDEN_B64_576: &str = "YGAAAEACAAD4AAAAKAEAAAAAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAAACAAAAAVwBlAGEAcABvAG4AIABHAGUAbQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABDRlBCAQAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE0AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAASrzzwS75vs3ZrMPoqP5SG7IDAAAAAFAAaQB0AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABIQQAASUIDAAAAKgAAAAAAAAAAAAAAAAAcAAYAFAAAAAAAAAAAAAQAVgCCAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABQAAABMnmVu/ucfRR/uXBZ/1E+7OmvaLtnqkouBoxlaUCFdW";
        assert_eq!(v.gem_hash, GOLDEN_HASH_576);
        assert_eq!(b64, GOLDEN_B64_576);
    }
}
