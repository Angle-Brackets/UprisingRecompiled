//! cfg:u, system configuration blocks (language, region, user name).

use crate::kernel::ipc::{CommandBuffer, Header};
use crate::System;

/// region codes as cfg reports them.
pub const REGION_JAPAN: u8 = 0;
pub const REGION_USA: u8 = 1;
pub const REGION_EUROPE: u8 = 2;

/// language codes.
pub const LANGUAGE_ENGLISH: u8 = 1;

/// the console region a title is for, from the last letter of its product
/// code, which Nintendo gives the destination: J Japan, P Europe, and the
/// Americas otherwise. a title that names no code is taken as a US one.
///
/// the region reaches a title through cfg:u, and a title picks the files it
/// loads by it, NWTexture/USA_en_info.bin and the like, so a European or
/// Japanese dump told it is a US one looks for files its RomFS does not
/// hold and stops with a file-not-found.
pub fn region_for_product_code(product_code: &str) -> u8 {
    match product_code.trim_end_matches(['\0', ' ']).chars().last() {
        Some('J') => REGION_JAPAN,
        Some('P') => REGION_EUROPE,
        _ => REGION_USA,
    }
}

/// base constant used for Mii selector and console-unique hash derivation.
pub const CONSOLE_HASH: u64 = 0x0000_5255_3341_5A55;

/// Derives a deterministic, non-zero 64-bit console-unique hash from `console_id`
/// and the lower 20 bits of `salt` so distinct consoles never collide in local wireless.
/// When `console_id == 0 && (salt & 0x000F_FFFF) == 0`, returns the legacy `CONSOLE_HASH`
/// constant (used by default/test configs; legacy v0.3.4 `CFL_DB.dat` files on consoles
/// with a generated `console_id` are migrated in place by `migrate_legacy_cfl_db_slot0`).
pub fn hash_console_unique(console_id: u64, salt: u32) -> u64 {
    let salt = salt & 0x000F_FFFF;
    if console_id == 0 && salt == 0 {
        return CONSOLE_HASH;
    }
    let mut x = console_id.wrapping_add(CONSOLE_HASH) ^ (salt as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    if x == 0 { CONSOLE_HASH } else { x }
}

/// Derives a deterministic per-console 6-byte MAC address under Nintendo's OUI.
/// Returns `MAC_ADDRESS` (`40:F4:07:00:00:01`) when `console_id == 0`.
pub fn console_mac(console_id: u64) -> [u8; 6] {
    if console_id == 0 {
        return crate::memory::config::MAC_ADDRESS;
    }
    let mut nic = (hash_console_unique(console_id, 0x4D41) as u32) & 0x00FF_FFFF;
    if nic <= 1 {
        nic = 2;
    }
    [0x40, 0xF4, 0x07, (nic >> 16) as u8, (nic >> 8) as u8, nic as u8]
}

/// Derives a deterministic non-zero 48-bit local friend code unique per `console_id`.
pub fn local_friend_code(console_id: u64) -> u64 {
    (hash_console_unique(console_id, 0xF00D) & 0x0000_FFFF_FFFF_FFFF) | 1
}

pub fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    match header.command_id() {
        // GetConfigInfoBlk2(size, block id) with the result written to a
        // static buffer.
        0x0001 => {
            let size = buffer.get(&mut system.memory, 1);
            let block_id = buffer.get(&mut system.memory, 2);
            let out = buffer.get(&mut system.memory, 4);
            write_config_block(system, block_id, out, size);
            buffer.reply(&mut system.memory, 0x0001, &[]);
            true
        }
        // SecureInfoGetRegion
        0x0002 => {
            buffer.reply(&mut system.memory, 0x0002, &[system.config.region as u32]);
            true
        }
        // GenHashConsoleUnique(salt) -> a 64-bit hash.
        0x0003 => {
            let salt = buffer.get(&mut system.memory, 1);
            let hash = hash_console_unique(system.config.console_id, salt);
            buffer.reply(&mut system.memory, 0x0003, &[hash as u32, (hash >> 32) as u32]);
            true
        }
        // GetRegionCanadaUSA
        0x0004 => {
            let is_americas = system.config.region == REGION_USA;
            buffer.reply(&mut system.memory, 0x0004, &[is_americas as u32]);
            true
        }
        // GetSystemModel, 0 = Old3DS, 2 = Old2DS, 3 = New3DS.
        0x0005 => {
            let model = if system.config.new3ds { 3 } else { 0 };
            buffer.reply(&mut system.memory, 0x0005, &[model]);
            true
        }
        // GetModelNintendo2DS, 1 means "not a 2DS".
        0x0006 => {
            buffer.reply(&mut system.memory, 0x0006, &[1]);
            true
        }
        _ => false,
    }
}

/// factory values of the stereo camera configuration block.
const STEREO_CAMERA_SETTINGS: [f32; 8] = [
    62.0, 289.0, 76.8, 46.08, 10.0, 5.0, 55.58, 21.57,
];

/// writes one configuration block into guest memory.
fn write_config_block(system: &mut System, block_id: u32, out: u32, size: u32) {
    let mut data = vec![0u8; size as usize];
    match block_id {
        // the console's own number, which local wireless tells consoles
        // apart by
        0x0009_0000 => {
            let id = system.config.console_id.to_le_bytes();
            let length = data.len().min(id.len());
            data[..length].copy_from_slice(&id[..length]);
        }
        // user name, UTF-16, 0x1C bytes, ten characters and the end.
        0x000A_0000 => {
            let name: Vec<u16> = system.config.username.encode_utf16().take(10).collect();
            for (i, unit) in name.iter().enumerate() {
                if i * 2 + 1 < data.len() {
                    data[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
                }
            }
        }
        // birthday, month then day.
        0x000A_0001 => {
            if data.len() >= 2 {
                data[0] = 1;
                data[1] = 1;
            }
        }
        // system language.
        0x000A_0002 => {
            if !data.is_empty() {
                data[0] = system.config.language;
            }
        }
        // country info, the last byte is the country code.
        0x000B_0000 | 0x000B_0001 => {
            if data.len() >= 4 {
                data[3] = if system.config.region == REGION_USA {
                    49 // united States
                } else {
                    110 // united Kingdom
                };
            }
        }
        // EULA version (high agreed version so USA/EUR/JPN titles pass any SMDH requirement).
        0x000D_0000 => {
            if data.len() >= 2 {
                data[0] = 0xFF;
                data[1] = 0x7F;
            }
        }
        // parental controls, disabled.
        0x000C_0000 => {}
        // sound output mode, 1 = stereo.
        0x0007_0001 => {
            if !data.is_empty() {
                data[0] = 1;
            }
        }
        // stereoscopic 3D settings.
        0x0005_0001 => {}
        // the stereo camera's physical parameters, as eight floats, the
        // distance between the eyes and to the screen, the screen's size and so
        // on, in millimetres.
        0x0005_0005 => {
            // zeroes here turned the whole 3D camera into NaN. fuck this block
            for (chunk, value) in data.as_chunks_mut::<4>().0.iter_mut().zip(STEREO_CAMERA_SETTINGS) {
                chunk.copy_from_slice(&value.to_le_bytes());
            }
        }
        other => log::debug!("cfg: block 0x{other:08X} is not implemented, returning zeroes"),
    }
    system.memory.write_bytes(out, &data);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_product_code_gives_the_region() {
        // the destinations real dumps carry in their product code's last
        // letter.
        assert_eq!(region_for_product_code("CTR-P-AG5P"), REGION_EUROPE);
        assert_eq!(region_for_product_code("CTR-P-AREE"), REGION_USA);
        assert_eq!(region_for_product_code("CTR-P-A66J"), REGION_JAPAN);
        // the trailing padding the header holds, and a title that names none.
        assert_eq!(region_for_product_code("CTR-P-AG5P\0\0\0\0\0"), REGION_EUROPE);
        assert_eq!(region_for_product_code(""), REGION_USA);
    }

    #[test]
    fn console_unique_hash_varies_by_console_id_and_salt() {
        let a0 = hash_console_unique(0, 0);
        assert_eq!(a0, CONSOLE_HASH, "console_id=0, salt=0 preserves legacy CONSOLE_HASH");
        // Upper 12 bits of salt are masked off (20-bit salt on 3DS).
        assert_eq!(hash_console_unique(0, 0xFFF0_0000), CONSOLE_HASH);
        assert_eq!(hash_console_unique(42, 0x0001_2345), hash_console_unique(42, 0xABC1_2345));

        let b0 = hash_console_unique(1, 0);
        let c0 = hash_console_unique(2, 0);
        let b1 = hash_console_unique(1, 1);
        assert_ne!(b0, 0);
        assert_ne!(a0, b0);
        assert_ne!(b0, c0);
        assert_ne!(b0, b1);

        // Per-console MAC and local friend code are deterministic and unique.
        assert_eq!(console_mac(0), crate::memory::config::MAC_ADDRESS);
        assert_ne!(console_mac(1), console_mac(0));
        assert_ne!(console_mac(1), console_mac(2));
        assert_ne!(local_friend_code(0), 0);
        assert_ne!(local_friend_code(1), 0);
        assert_ne!(local_friend_code(0), local_friend_code(1));
        assert_ne!(local_friend_code(1), local_friend_code(2));
    }
}
