//! Built-in indirect-branch control-flow hints (pure integer word deltas, zero
//! ROM code) for Kid Icarus: Uprising (USA `0004000000030100`, Europe
//! `0004000000030200`, and Japan `0004000000030000`), plus optional external
//! `.hints` text parsing.

pub const KIU_JPN_PROGRAM_ID: u64 = 0x0004_0000_0003_0000;
pub const KIU_JPN_TEXT_BASE: u32 = 0x0010_0000;

pub const KIU_USA_PROGRAM_ID: u64 = 0x0004_0000_0003_0100;
pub const KIU_USA_TEXT_HASH: u64 = 0xD6E0_28C6_175A_2B07;
pub const KIU_USA_TEXT_BASE: u32 = 0x0010_0000;

pub const KIU_EUR_PROGRAM_ID: u64 = 0x0004_0000_0003_0200;
pub const KIU_EUR_TEXT_HASH: u64 = 0xE637_090B_0A67_D52D;
pub const KIU_EUR_TEXT_BASE: u32 = 0x0010_0000;

static KIU_USA_DELTAS: &[u8] = include_bytes!("hints_kiu_usa.bin");
static KIU_EUR_DELTAS: &[u8] = include_bytes!("hints_kiu_eur.bin");
static KIU_JPN_DELTAS: &[u8] = include_bytes!("hints_kiu_jpn.bin");

/// Returns `true` if `program_id` is a supported Kid Icarus: Uprising release
/// (USA `0004000000030100`, Europe `0004000000030200`, or Japan `0004000000030000`).
#[inline]
pub const fn is_kiu_program_id(program_id: u64) -> bool {
    matches!(
        program_id,
        KIU_USA_PROGRAM_ID | KIU_EUR_PROGRAM_ID | KIU_JPN_PROGRAM_ID
    )
}

/// Resolves the canonical supported Kid Icarus: Uprising program ID
/// (`KIU_USA_PROGRAM_ID` or `KIU_EUR_PROGRAM_ID`) from a ROM's declared
/// `program_id` and `.text` FNV-1a hash.
///
/// Accepts official USA/EUR Title IDs as well as custom-Title-ID ROM hacks and
/// Undubs (for example `0004000000854200`) whose `.text` matches retail USA 1.0
/// or EUR 1.0.
#[inline]
pub const fn canonical_kiu_program_id(program_id: u64, text_hash: u64) -> Option<u64> {
    if is_kiu_program_id(program_id) {
        Some(program_id)
    } else if text_hash == KIU_USA_TEXT_HASH {
        Some(KIU_USA_PROGRAM_ID)
    } else if text_hash == KIU_EUR_TEXT_HASH {
        Some(KIU_EUR_PROGRAM_ID)
    } else {
        None
    }
}

/// Canonical 3DS product code for a supported KIU program ID (`CTR-P-AKDE` for
/// USA, `CTR-P-AKDP` for Europe, `CTR-P-AKDJ` for Japan).
#[inline]
pub const fn canonical_kiu_product_code(program_id: u64) -> Option<&'static str> {
    match program_id {
        KIU_USA_PROGRAM_ID => Some("CTR-P-AKDE"),
        KIU_EUR_PROGRAM_ID => Some("CTR-P-AKDP"),
        KIU_JPN_PROGRAM_ID => Some("CTR-P-AKDJ"),
        _ => None,
    }
}

/// Returns the default `.text` FNV-1a hash associated with `program_id`.
#[inline]
pub const fn default_text_hash(program_id: u64) -> u64 {
    match program_id {
        KIU_EUR_PROGRAM_ID => KIU_EUR_TEXT_HASH,
        _ => KIU_USA_TEXT_HASH,
    }
}

fn decode_word_deltas(text_base: u32, deltas: &[u8], capacity: usize) -> Vec<u32> {
    let mut out = Vec::with_capacity(capacity);
    let mut word = text_base / 4;
    let mut i = 0;
    while i < deltas.len() {
        let mut delta = 0u32;
        let mut shift = 0u32;
        loop {
            let b = deltas[i];
            i += 1;
            delta |= ((b & 0x7F) as u32) << shift;
            if b & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
        word = word.wrapping_add(delta);
        out.push(word * 4);
    }
    out
}

/// Decodes the built-in hint addresses for `(program_id, text_hash)`, if known.
pub fn builtin_hints(program_id: u64, text_hash: u64) -> Vec<u32> {
    match (program_id, text_hash) {
        (KIU_USA_PROGRAM_ID, KIU_USA_TEXT_HASH) => {
            decode_word_deltas(KIU_USA_TEXT_BASE, KIU_USA_DELTAS, 37_100)
        }
        (KIU_EUR_PROGRAM_ID, KIU_EUR_TEXT_HASH) => {
            decode_word_deltas(KIU_EUR_TEXT_BASE, KIU_EUR_DELTAS, 37_100)
        }
        (KIU_JPN_PROGRAM_ID, _) => {
            decode_word_deltas(KIU_JPN_TEXT_BASE, KIU_JPN_DELTAS, 36_000)
        }
        _ => Vec::new(),
    }
}

pub fn builtin_hints_for(program_id: u64, text_hash: u64) -> Vec<u32> {
    builtin_hints(program_id, text_hash)
}

/// Parses hexadecimal hint addresses from a `.hints` text file.
pub fn parse_hints_text(text: &str) -> Vec<u32> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('='))
        .filter_map(|l| u32::from_str_radix(l.trim_start_matches("0x"), 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_kiu_usa_hints() {
        let hints = builtin_hints(KIU_USA_PROGRAM_ID, KIU_USA_TEXT_HASH);
        assert_eq!(hints.len(), 37_037);
        assert_eq!(hints.first().copied(), Some(0x0010_004C));
        assert_eq!(hints.last().copied(), Some(0x00C9_3804));
        assert!(hints.windows(2).all(|w| w[0] < w[1] && w[0] & 3 == 0));
    }

    #[test]
    fn decodes_kiu_eur_hints() {
        let hints = builtin_hints(KIU_EUR_PROGRAM_ID, KIU_EUR_TEXT_HASH);
        assert_eq!(hints.len(), 37_004);
        assert_eq!(hints.first().copied(), Some(0x0010_004C));
        assert_eq!(hints.last().copied(), Some(0x00C9_3A84));
        assert!(hints
            .iter()
            .all(|&a| a >= KIU_EUR_TEXT_BASE && a < 0x00C9_5370));
        assert!(hints.windows(2).all(|w| w[0] < w[1] && w[0] & 3 == 0));
    }

    #[test]
    fn decodes_kiu_jpn_hints() {
        let hints = builtin_hints(KIU_JPN_PROGRAM_ID, 0);
        assert_eq!(hints.len(), 35_663);
        assert_eq!(hints.first().copied(), Some(0x0010_004C));
        assert_eq!(hints.last().copied(), Some(0x00C9_3750));
        assert!(hints
            .iter()
            .all(|&a| a >= KIU_JPN_TEXT_BASE && a < 0x00CA_0000));
        assert!(hints.windows(2).all(|w| w[0] < w[1] && w[0] & 3 == 0));
    }

    #[test]
    fn region_helpers_identify_usa_eur_and_jpn() {
        assert!(is_kiu_program_id(KIU_USA_PROGRAM_ID));
        assert!(is_kiu_program_id(KIU_EUR_PROGRAM_ID));
        assert!(is_kiu_program_id(KIU_JPN_PROGRAM_ID));
        assert_eq!(default_text_hash(KIU_USA_PROGRAM_ID), KIU_USA_TEXT_HASH);
        assert_eq!(default_text_hash(KIU_EUR_PROGRAM_ID), KIU_EUR_TEXT_HASH);
        // Custom rom-hack / Undub Title ID with retail USA/EUR .text hash resolves canonically.
        assert_eq!(
            canonical_kiu_program_id(0x0004_0000_0085_4200, KIU_USA_TEXT_HASH),
            Some(KIU_USA_PROGRAM_ID)
        );
        assert_eq!(
            canonical_kiu_program_id(0x0004_0000_0085_4200, KIU_EUR_TEXT_HASH),
            Some(KIU_EUR_PROGRAM_ID)
        );
        assert_eq!(
            canonical_kiu_program_id(0x0004_0000_0085_4200, 0x1234),
            None
        );
        assert_eq!(canonical_kiu_product_code(KIU_USA_PROGRAM_ID), Some("CTR-P-AKDE"));
        assert_eq!(canonical_kiu_product_code(KIU_EUR_PROGRAM_ID), Some("CTR-P-AKDP"));
        assert_eq!(canonical_kiu_product_code(KIU_JPN_PROGRAM_ID), Some("CTR-P-AKDJ"));
    }
}
