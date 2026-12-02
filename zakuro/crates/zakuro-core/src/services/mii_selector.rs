//! the Mii selector, the library applet a title starts to have a Mii picked,
//! for a save file or a racer. there is no list to pick from, so it picks
//! the console's own Mii right away, the one Mii every console has.

use crate::services::cfg::{console_mac, hash_console_unique};

/// the Mii selector's two applet ids, as a system applet and as a title
/// starts it.
pub const APPLET_IDS: [u32; 2] = [0x202, 0x402];

/// a Mii the way titles keep it, its data, two bytes of padding and a
/// checksum of everything before it, big endian.
const STORE_DATA_SIZE: usize = 0x60;
const CHECKSUM: usize = 0x5E;

// where the fields of the selector's answer sit
const GUEST_MII_INDEX: usize = 0x08;
const MII: usize = 0x0C;
/// a guest Mii's name follows the Mii, then the answer ends.
const RESULT_SIZE: usize = 0x84;

/// what the selector hands back, a Mii picked, not a guest, the console's.
pub fn result() -> Vec<u8> {
    result_for("Zakuro", 0)
}

/// what the selector hands back using the configured console nickname and id.
pub fn result_for(name: &str, console_id: u64) -> Vec<u8> {
    let mut result = vec![0; RESULT_SIZE];
    result[GUEST_MII_INDEX..GUEST_MII_INDEX + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    result[MII..MII + STORE_DATA_SIZE].copy_from_slice(&console_mii_named(name, console_id));
    result
}

/// a normal Mii and not a special one, made the day the 3DS came out, in
/// two second steps since 2010.
const MII_ID: u32 = 0x9000_0000 | (421 * 86_400 / 2);

/// Size of `CFL_DB.dat` in Shared Extdata `0xF000000B` (`0x4BD20` bytes).
pub(crate) const CFL_DB_SIZE: usize = 0x4BD20;
const CFL_OWNED_OFFSET: usize = 0x0008;
const CFL_OWNED_STRIDE: usize = 0x5C;
const CFL_OWNED_SLOTS: usize = 100;
const CFL_CFHE_OFFSET: usize = 0x23F8;
const CFL_CFHE_ENTRIES: usize = 3000;
const CFL_CFHE_ENTRY_SIZE: usize = 14;
const CFL_MAIN_CRC_OFFSET: usize = 0xC81E;
const CFL_CFRA_OFFSET: usize = 0xC820;
const CFL_CFRA_CRC_OFFSET: usize = 0xE4BE;

/// Builds a fresh, spec-exact `CFL_DB.dat` (`0x4BD20` bytes) pre-populated with
/// one valid default console Mii in owned slot 0 so titles using Nintendo's `CFL`
/// library (such as Kid Icarus: Uprising's New File flow) always have a Mii ready.
pub(crate) fn build_cfl_db(name: &str, console_id: u64) -> Vec<u8> {
    let mut db = vec![0u8; CFL_DB_SIZE];
    db[0x00..0x04].copy_from_slice(b"CFOG");
    db[0x04..0x08].copy_from_slice(&0x0000_0100u32.to_le_bytes());

    let mii = console_mii_named(name, console_id);
    db[CFL_OWNED_OFFSET..CFL_OWNED_OFFSET + CFL_OWNED_STRIDE]
        .copy_from_slice(&mii[..CFL_OWNED_STRIDE]);

    db[CFL_CFHE_OFFSET..CFL_CFHE_OFFSET + 4].copy_from_slice(b"CFHE");
    db[CFL_CFHE_OFFSET + 4..CFL_CFHE_OFFSET + 8].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    let list_base = CFL_CFHE_OFFSET + 8;
    for i in 0..CFL_CFHE_ENTRIES {
        let entry = list_base + i * CFL_CFHE_ENTRY_SIZE;
        db[entry + 10..entry + 14].copy_from_slice(&[0xFF, 0x7F, 0xFF, 0x7F]);
    }
    let main_crc = crc16(&db[..CFL_MAIN_CRC_OFFSET]);
    db[CFL_MAIN_CRC_OFFSET..CFL_MAIN_CRC_OFFSET + 2].copy_from_slice(&main_crc.to_be_bytes());

    db[CFL_CFRA_OFFSET..CFL_CFRA_OFFSET + 4].copy_from_slice(b"CFRA");
    let cfra_crc = crc16(&db[CFL_CFRA_OFFSET..CFL_CFRA_CRC_OFFSET]);
    db[CFL_CFRA_CRC_OFFSET..CFL_CFRA_CRC_OFFSET + 2].copy_from_slice(&cfra_crc.to_be_bytes());
    db
}

/// If an existing `CFL_DB.dat` has the valid `CFOG` header and size but zero
/// owned Miis in all 100 slots (`0x0008..0x23F8`), injects the console's default
/// Mii into slot 0 and updates the main CRC-16 at `0xC81E`. Returns `true` if modified.
pub(crate) fn seed_cfl_db_if_empty(db: &mut [u8], name: &str, console_id: u64) -> bool {
    if db.len() != CFL_DB_SIZE || &db[0x00..0x04] != b"CFOG" {
        return false;
    }
    let owned_end = CFL_OWNED_OFFSET + CFL_OWNED_SLOTS * CFL_OWNED_STRIDE;
    if db[CFL_OWNED_OFFSET..owned_end].iter().any(|&b| b != 0) {
        return false;
    }
    let mii = console_mii_named(name, console_id);
    db[CFL_OWNED_OFFSET..CFL_OWNED_OFFSET + CFL_OWNED_STRIDE]
        .copy_from_slice(&mii[..CFL_OWNED_STRIDE]);
    let main_crc = crc16(&db[..CFL_MAIN_CRC_OFFSET]);
    db[CFL_MAIN_CRC_OFFSET..CFL_MAIN_CRC_OFFSET + 2].copy_from_slice(&main_crc.to_be_bytes());
    true
}

fn console_mii_id(console_id: u64, console_hash: u64) -> u32 {
    if console_id == 0 {
        MII_ID
    } else {
        0x9000_0000 | (((MII_ID ^ (console_hash as u32)) & 0x0FFF_FFFF) | 1)
    }
}

/// Migrates slot 0 (`0x0008..0x0064`) of a `CFL_DB.dat` / `CFL_OldDB.dat` created
/// by legacy v0.3.4 (which stamped every console with `CONSOLE_HASH`, `MII_ID`,
/// and `MAC_ADDRESS`) to the console's unique `console_id` identity while
/// preserving the Mii's name and appearance, then recomputes the main CRC-16 at
/// `0xC81E`. Returns `true` if modified.
pub(crate) fn migrate_legacy_cfl_db_slot0(db: &mut [u8], console_id: u64) -> bool {
    if console_id == 0 || db.len() != CFL_DB_SIZE || &db[0x00..0x04] != b"CFOG" {
        return false;
    }
    let slot = &mut db[CFL_OWNED_OFFSET..CFL_OWNED_OFFSET + CFL_OWNED_STRIDE];
    let is_legacy = slot[0x04..0x0C] == crate::services::cfg::CONSOLE_HASH.to_le_bytes()
        && slot[0x0C..0x10] == MII_ID.to_be_bytes()
        && slot[0x10..0x16] == crate::memory::config::MAC_ADDRESS;
    if !is_legacy {
        return false;
    }
    let console_hash = hash_console_unique(console_id, 0);
    let mii_id = console_mii_id(console_id, console_hash);
    slot[0x04..0x0C].copy_from_slice(&console_hash.to_le_bytes());
    slot[0x0C..0x10].copy_from_slice(&mii_id.to_be_bytes());
    slot[0x10..0x16].copy_from_slice(&console_mac(console_id));
    let main_crc = crc16(&db[..CFL_MAIN_CRC_OFFSET]);
    db[CFL_MAIN_CRC_OFFSET..CFL_MAIN_CRC_OFFSET + 2].copy_from_slice(&main_crc.to_be_bytes());
    true
}

/// the console's own Mii, named after the console's user as cfg names it,
/// with the face a new male Mii starts with.
pub(crate) fn console_mii_named(name: &str, console_id: u64) -> [u8; STORE_DATA_SIZE] {
    let display = match name.trim() {
        "" => "Player",
        n => n,
    };
    let mut mii = [0u8; STORE_DATA_SIZE];
    // the format's version, allow copying, then made on a 3DS
    mii[0x00] = 3;
    mii[0x01] = 1;
    mii[0x03] = 3 << 4;
    // made on this console, a title's Mii library tells by comparing these
    // bytes with the hash cfg answers for salt 0, as it sits in memory
    let console_hash = hash_console_unique(console_id, 0);
    mii[0x04..0x0C].copy_from_slice(&console_hash.to_le_bytes());
    let mii_id = console_mii_id(console_id, console_hash);
    mii[0x0C..0x10].copy_from_slice(&mii_id.to_be_bytes());
    // with the console's MAC address
    mii[0x10..0x16].copy_from_slice(&console_mac(console_id));
    // male, no birthday and red as the favorite color are all zero
    put_name(&mut mii[0x1A..0x2E], display);
    // height and build
    mii[0x2E] = 64;
    mii[0x2F] = 64;
    // face shape and color, wrinkles and makeup are zero, then the hair and
    // its color
    mii[0x32] = 33;
    mii[0x33] = 1;
    // the eyes' type, color, scale, aspect, rotation, spacing and height
    let eyes = pack(&[(2, 6), (0, 3), (4, 4), (3, 3), (4, 5), (2, 4), (12, 5)]);
    mii[0x34..0x38].copy_from_slice(&eyes.to_le_bytes());
    // eyebrows the same, with a bit unused before the rotation
    let eyebrows = pack(&[(6, 5), (1, 3), (4, 4), (3, 3), (0, 1), (6, 5), (2, 4), (10, 5)]);
    mii[0x38..0x3C].copy_from_slice(&eyebrows.to_le_bytes());
    let halfwords = [
        // the nose's type, scale and height
        pack(&[(1, 5), (4, 4), (9, 5)]),
        // the mouth's type, color, scale and aspect
        pack(&[(23, 6), (0, 3), (4, 4), (3, 3)]),
        // the mouth's height, then no mustache
        pack(&[(13, 5), (0, 3)]),
        // no beard, then the mustache's scale and height
        pack(&[(0, 3), (0, 3), (4, 4), (10, 5)]),
        // no glasses, their color, scale and height
        pack(&[(0, 4), (0, 3), (4, 4), (10, 5)]),
        // no mole, its scale and where it would be
        pack(&[(0, 1), (4, 4), (2, 5), (20, 5)]),
    ];
    for (i, halfword) in halfwords.into_iter().enumerate() {
        mii[0x3C + i * 2..0x3E + i * 2].copy_from_slice(&(halfword as u16).to_le_bytes());
    }
    // the user made it
    put_name(&mut mii[0x48..0x5C], display);
    let checksum = crc16(&mii[..CHECKSUM]);
    mii[CHECKSUM..].copy_from_slice(&checksum.to_be_bytes());
    mii
}

/// fields of the given widths, the first in the lowest bits.
fn pack(fields: &[(u32, u32)]) -> u32 {
    fields.iter().rev().fold(0, |packed, &(value, bits)| packed << bits | value)
}

/// a name of up to ten UTF-16 units.
fn put_name(out: &mut [u8], name: &str) {
    for (i, unit) in name.encode_utf16().take(out.len() / 2).enumerate() {
        out[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
}

/// CRC-16/XMODEM, what Mii data is checked with.
fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |crc, &byte| {
        (0..8).fold(crc ^ (byte as u16) << 8, |crc, _| {
            if crc & 0x8000 != 0 { crc << 1 ^ 0x1021 } else { crc << 1 }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checksum_is_crc16_xmodem() {
        assert_eq!(crc16(b"123456789"), 0x31C3);
    }

    #[test]
    fn fields_pack_from_the_lowest_bits() {
        assert_eq!(pack(&[(1, 5), (4, 4), (9, 5)]), 1 | 4 << 5 | 9 << 9);
    }

    /// the answer reads as a Mii picked, with data a title's checks take.
    #[test]
    fn the_selector_answers_with_the_consoles_mii() {
        let result = result();
        assert_eq!(result.len(), RESULT_SIZE);
        assert_eq!(result[..8], [0; 8], "a Mii was picked, not a guest");
        let mii = &result[MII..MII + STORE_DATA_SIZE];
        assert_eq!(mii[0], 3);
        assert_eq!(u16::from_be_bytes([mii[CHECKSUM], mii[CHECKSUM + 1]]), crc16(&mii[..CHECKSUM]));
        let name: Vec<u16> = mii[0x1A..0x2E].as_chunks::<2>().0.iter().map(|&u| u16::from_le_bytes(u)).collect();
        assert_eq!(String::from_utf16_lossy(&name).trim_end_matches('\0'), "Zakuro");
        // the eyes' height, the last of their fields
        assert_eq!(u32::from_le_bytes(mii[0x34..0x38].try_into().unwrap()) >> 25 & 0x1F, 12);
        // made on this console, Super Mario 3D Land's Mii library compares
        // these eight bytes with the hash it got from cfg
        assert_eq!(mii[0x04..0x0C], crate::services::cfg::CONSOLE_HASH.to_le_bytes());
        assert_eq!(mii[0x04..0x0C], hash_console_unique(0, 0).to_le_bytes());
    }

    #[test]
    fn per_console_mii_matches_cfg_hash_and_mac() {
        for console_id in [0u64, 1, 0x5A4B_0000_0000_0001, 0xDEAD_BEEF_CAFE_BABE] {
            let mii = console_mii_named("Pit", console_id);
            assert_eq!(
                mii[0x04..0x0C],
                hash_console_unique(console_id, 0).to_le_bytes(),
                "system_id must equal GenHashConsoleUnique(0) for console_id={console_id:#x}"
            );
            assert_eq!(mii[0x10..0x16], console_mac(console_id));
            let mii_id = u32::from_be_bytes(mii[0x0C..0x10].try_into().unwrap());
            assert_eq!(mii_id & 0x8000_0000, 0x8000_0000, "normal 3DS Mii ID bit must be set");
            assert_eq!(
                u16::from_be_bytes([mii[CHECKSUM], mii[CHECKSUM + 1]]),
                crc16(&mii[..CHECKSUM])
            );
        }
        let m1 = console_mii_named("Pit", 1);
        let m2 = console_mii_named("Pit", 2);
        assert_ne!(m1[0x04..0x0C], m2[0x04..0x0C]);
        assert_ne!(m1[0x0C..0x10], m2[0x0C..0x10]);
        assert_ne!(m1[0x10..0x16], m2[0x10..0x16]);
    }

    #[test]
    fn cfl_db_has_valid_headers_checksums_and_default_mii() {
        let mut db = build_cfl_db("Pit", 0);
        assert_eq!(db.len(), CFL_DB_SIZE);
        assert_eq!(&db[0..4], b"CFOG");
        assert_eq!(&db[CFL_CFHE_OFFSET..CFL_CFHE_OFFSET + 4], b"CFHE");
        assert_eq!(&db[CFL_CFRA_OFFSET..CFL_CFRA_OFFSET + 4], b"CFRA");
        assert_eq!(
            u16::from_be_bytes([db[CFL_MAIN_CRC_OFFSET], db[CFL_MAIN_CRC_OFFSET + 1]]),
            crc16(&db[..CFL_MAIN_CRC_OFFSET])
        );
        assert_eq!(
            u16::from_be_bytes([db[CFL_CFRA_CRC_OFFSET], db[CFL_CFRA_CRC_OFFSET + 1]]),
            0x4F53
        );
        // Non-empty DB is left untouched by seed_cfl_db_if_empty.
        assert!(!seed_cfl_db_if_empty(&mut db, "Other", 0));

        // An empty CFOG DB (0 owned Miis) gets seeded in slot 0 with updated CRC.
        db[CFL_OWNED_OFFSET..CFL_OWNED_OFFSET + CFL_OWNED_SLOTS * CFL_OWNED_STRIDE].fill(0);
        assert!(seed_cfl_db_if_empty(&mut db, "Pit", 0));
        assert_eq!(db[CFL_OWNED_OFFSET], 3);
        assert_eq!(
            u16::from_be_bytes([db[CFL_MAIN_CRC_OFFSET], db[CFL_MAIN_CRC_OFFSET + 1]]),
            crc16(&db[..CFL_MAIN_CRC_OFFSET])
        );
    }

    #[test]
    fn legacy_cfl_db_slot0_migrates_to_unique_console_id() {
        // Legacy v0.3.4 DB created with console_id = 0 and custom user name/appearance.
        let mut db = build_cfl_db("CustomPit", 0);
        // Customize an appearance byte (height at slot+0x2E) to verify it is preserved.
        db[CFL_OWNED_OFFSET + 0x2E] = 99;
        let orig_name = db[CFL_OWNED_OFFSET + 0x1A..CFL_OWNED_OFFSET + 0x2E].to_vec();
        let orig_creator = db[CFL_OWNED_OFFSET + 0x48..CFL_OWNED_OFFSET + 0x5C].to_vec();

        // console_id == 0 must not migrate.
        assert!(!migrate_legacy_cfl_db_slot0(&mut db, 0));

        // Non-zero console_id migrates slot 0 identity and updates CRC-16.
        let console_id = 0x1234_5678_9ABC_DEF0;
        assert!(migrate_legacy_cfl_db_slot0(&mut db, console_id));

        let expected_hash = hash_console_unique(console_id, 0);
        let expected_mii_id = console_mii_id(console_id, expected_hash);
        let expected_mac = console_mac(console_id);
        let slot = &db[CFL_OWNED_OFFSET..CFL_OWNED_OFFSET + CFL_OWNED_STRIDE];
        assert_eq!(slot[0x04..0x0C], expected_hash.to_le_bytes());
        assert_eq!(slot[0x0C..0x10], expected_mii_id.to_be_bytes());
        assert_eq!(slot[0x10..0x16], expected_mac);
        assert_eq!(slot[0x1A..0x2E], orig_name[..]);
        assert_eq!(slot[0x48..0x5C], orig_creator[..]);
        assert_eq!(slot[0x2E], 99, "appearance bytes must be preserved");
        assert_eq!(
            u16::from_be_bytes([db[CFL_MAIN_CRC_OFFSET], db[CFL_MAIN_CRC_OFFSET + 1]]),
            crc16(&db[..CFL_MAIN_CRC_OFFSET])
        );

        // Idempotent: a second call returns false and leaves DB untouched.
        assert!(!migrate_legacy_cfl_db_slot0(&mut db, console_id));
        // Non-legacy DB (already unique or from real hardware) is never overwritten by a different id.
        assert!(!migrate_legacy_cfl_db_slot0(&mut db, console_id ^ 1));
    }
}
