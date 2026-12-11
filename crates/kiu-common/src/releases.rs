//! the retail releases of Kid Icarus: Uprising the ROM check recognizes, by
//! the two hashes each one's NCCH header records: the ExeFS's (code, banner,
//! icon) and the RomFS's, which seals the RomFS's whole hash tree and so
//! every byte of game data. both describe the content, not the container,
//! so a release has the same ones as a .3ds, .cci, .cia or .zcci.
//!
//! a ROM whose check finds every block matching and whose hashes are a
//! release's here is that release, unmodified. to add one, take the 32
//! bytes at 0x1C0 and 0x1E0 of the NCCH header of a dump that checks out,
//! ideally one matching No-Intro.

use crate::hints::{KIU_EUR_PROGRAM_ID, KIU_USA_PROGRAM_ID};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownRelease {
    /// as No-Intro names it.
    pub name: &'static str,
    pub program_id: u64,
    pub exefs: [u8; 32],
    pub romfs: [u8; 32],
}

/// USA (Rev 0) and Japan are still to be added, from dumps that check out.
pub const KIU_KNOWN_RELEASES: &[KnownRelease] = &[
    KnownRelease {
        name: "USA (Rev 1)",
        program_id: KIU_USA_PROGRAM_ID,
        exefs: hex32("2c51a6c386a2506c1a515862b68ec4ae591594aa9b44026d30ea02b1ce1e4374"),
        romfs: hex32("5eaca242caaf79fe20f47c47a9313c43ec987158f111d178bfa408ed32214176"),
    },
    KnownRelease {
        name: "Europe",
        program_id: KIU_EUR_PROGRAM_ID,
        exefs: hex32("31f491a1181fbdbf72bb7642ca70ae5195f0985fff342b483a223987256fe073"),
        romfs: hex32("4239dfb869f904acbf88ea0c7d5f5acff13da02b83a757f27898e9aeab085e05"),
    },
];

/// what a ROM's hashes say about which release it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseMatch {
    /// both hashes are the release's.
    Official(&'static KnownRelease),
    /// the code is the release's, the game data is not: an undub, a
    /// translation or another RomFS mod.
    ModifiedData(&'static KnownRelease),
    /// the game data is the release's, the code is not: a code patch.
    ModifiedCode(&'static KnownRelease),
    /// neither is a release's this table knows.
    Unknown,
}

/// the release whose hashes these are, by the RomFS's first, which says
/// the most. None for a hash not recorded, or not vouched for by a check.
pub fn identify_release(exefs: Option<[u8; 32]>, romfs: Option<[u8; 32]>) -> ReleaseMatch {
    let by_romfs = romfs.and_then(|hash| KIU_KNOWN_RELEASES.iter().find(|r| r.romfs == hash));
    let by_exefs = exefs.and_then(|hash| KIU_KNOWN_RELEASES.iter().find(|r| r.exefs == hash));
    match (by_romfs, by_exefs) {
        (Some(data), Some(code)) if data == code => ReleaseMatch::Official(data),
        (Some(data), _) => ReleaseMatch::ModifiedCode(data),
        (None, Some(code)) => ReleaseMatch::ModifiedData(code),
        (None, None) => ReleaseMatch::Unknown,
    }
}

/// 64 hex digits as their 32 bytes, at compile time.
const fn hex32(hex: &str) -> [u8; 32] {
    const fn digit(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => panic!("not a hex digit"),
        }
    }
    let bytes = hex.as_bytes();
    assert!(bytes.len() == 64, "a SHA-256 hash is 64 hex digits");
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = digit(bytes[2 * i]) << 4 | digit(bytes[2 * i + 1]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_is_named_by_both_its_hashes() {
        let usa = &KIU_KNOWN_RELEASES[0];
        let eur = &KIU_KNOWN_RELEASES[1];
        assert_eq!(usa.romfs[..4], [0x5e, 0xac, 0xa2, 0x42]);
        assert_eq!(identify_release(Some(usa.exefs), Some(usa.romfs)), ReleaseMatch::Official(usa));
        assert_eq!(identify_release(Some(eur.exefs), Some(eur.romfs)), ReleaseMatch::Official(eur));
    }

    #[test]
    fn one_hash_of_a_release_is_a_modified_copy_of_it() {
        let usa = &KIU_KNOWN_RELEASES[0];
        let other = [0x11; 32];
        assert_eq!(identify_release(Some(usa.exefs), Some(other)), ReleaseMatch::ModifiedData(usa));
        assert_eq!(identify_release(Some(other), Some(usa.romfs)), ReleaseMatch::ModifiedCode(usa));
        assert_eq!(identify_release(Some(usa.exefs), None), ReleaseMatch::ModifiedData(usa));
    }

    #[test]
    fn hashes_of_two_releases_or_none_say_little() {
        let (usa, eur) = (&KIU_KNOWN_RELEASES[0], &KIU_KNOWN_RELEASES[1]);
        assert_eq!(identify_release(Some(eur.exefs), Some(usa.romfs)), ReleaseMatch::ModifiedCode(usa));
        assert_eq!(identify_release(Some([1; 32]), Some([2; 32])), ReleaseMatch::Unknown);
        assert_eq!(identify_release(None, None), ReleaseMatch::Unknown);
    }

    #[test]
    fn releases_are_distinct() {
        for (i, a) in KIU_KNOWN_RELEASES.iter().enumerate() {
            for b in &KIU_KNOWN_RELEASES[i + 1..] {
                assert!(a.exefs != b.exefs && a.romfs != b.romfs, "{} and {}", a.name, b.name);
            }
        }
    }
}
