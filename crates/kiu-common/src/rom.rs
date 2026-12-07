//! Shared Kid Icarus: Uprising (USA `0004000000030100` & Europe
//! `0004000000030200`) ROM discovery and validation shared by both Switch
//! (`uprising_nx`) and PC (`uprising-recompiled`).

use std::path::Path;

use zakuro_fs::{FsError, Title};

use crate::{
    canonical_kiu_product_code, canonical_kiu_program_id, is_kiu_program_id, KIU_JPN_PROGRAM_ID,
};

#[derive(Debug, Clone)]
pub struct RomNotice {
    pub heading: String,
    pub paragraphs: Vec<String>,
}

impl RomNotice {
    pub fn missing_rom(dir_hint: &str) -> Self {
        Self {
            heading: "ROM Required".to_owned(),
            paragraphs: vec![
                "Select or provide a decrypted USA or European copy of Kid Icarus: Uprising (.cia, .3ds, .cci, or .zcci):".to_owned(),
                dir_hint.to_owned(),
                String::new(),
                "Any filename works (for example: baserom.cia, baserom.3ds, baserom.cci, or baserom.zcci).".to_owned(),
                "Dump and decrypt your cartridge or eShop title on your 3DS using GodMode9.".to_owned(),
            ],
        }
    }

    pub fn encrypted_rom(name: &str, dir_hint: &str) -> Self {
        Self {
            heading: "Encrypted ROM Detected".to_owned(),
            paragraphs: vec![
                format!("Found '{name}', but it is still encrypted."),
                String::new(),
                "Please export a decrypted .cia, .3ds, or .cci using GodMode9 on your 3DS (NCSD/CIA image options -> Build CIA / Decrypt file) and try again:".to_owned(),
                dir_hint.to_owned(),
            ],
        }
    }

    pub fn wrong_title(name: &str, found_id: u64, dir_hint: &str) -> Self {
        let region_hint = match found_id {
            KIU_JPN_PROGRAM_ID => " (this is the Japanese release)",
            _ => "",
        };
        Self {
            heading: "Unsupported ROM Version".to_owned(),
            paragraphs: vec![
                format!("Found '{name}' with Title ID {found_id:016X}{region_hint}."),
                String::new(),
                "This port supports the USA (0004000000030100, CTR-P-AKDE) and European (0004000000030200, CTR-P-AKDP) releases of Kid Icarus: Uprising.".to_owned(),
                dir_hint.to_owned(),
            ],
        }
    }

    pub fn truncated_rom(name: &str, actual_bytes: u64, required_bytes: u64, dir_hint: &str) -> Self {
        let actual_mib = actual_bytes as f64 / (1024.0 * 1024.0);
        let required_mib = required_bytes as f64 / (1024.0 * 1024.0);
        Self {
            heading: "Incomplete / Truncated ROM".to_owned(),
            paragraphs: vec![
                format!(
                    "Found '{name}', but the file is incomplete ({actual_mib:.1} MiB readable; the game's RomFS requires at least {required_mib:.1} MiB)."
                ),
                String::new(),
                "An incomplete or over-trimmed ROM dump will hang or black-screen when loading tutorials, voices, or chapters. Please re-dump or re-copy the full decrypted ROM and select it again:".to_owned(),
                dir_hint.to_owned(),
            ],
        }
    }

    pub fn unreadable(name: &str, err: &str) -> Self {
        Self {
            heading: "Could Not Open ROM".to_owned(),
            paragraphs: vec![
                format!("Failed to read '{name}': {err}"),
                String::new(),
                "Verify the file is a valid decrypted .cia, .3ds, .cci, or .zcci dump.".to_owned(),
            ],
        }
    }
}

/// Validates that `path` is a decrypted Kid Icarus: Uprising ROM (USA `0004000000030100`,
/// Europe `0004000000030200`, or a custom-Title-ID Undub/ROM-hack whose `.text`
/// matches retail USA 1.0 or Europe 1.0).
///
/// When a custom-Title-ID Undub/ROM-hack matches a supported `.text` hash, its
/// in-memory `program_id` and `product_code` are normalized to the canonical
/// USA or European values so AOT caches, overrides, saves, mods, and region
/// detection all work seamlessly.
pub fn validate_kiu_rom(path: &Path, dir_hint: &str) -> Result<Title, RomNotice> {
    if !path.is_file() {
        return Err(RomNotice::missing_rom(dir_hint));
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("rom")
        .to_owned();
    let title = match Title::load(path) {
        Ok(title) if is_kiu_program_id(title.program_id()) => title,
        Ok(mut title) => {
            let mut matched = false;
            if let Ok(code_bytes) = title.code() {
                let text_hash =
                    zakuro_aot::discover::Image::text_hash(&title.exheader, &code_bytes);
                if let Some(canon_id) = canonical_kiu_program_id(title.program_id(), text_hash) {
                    title.ncch.program_id = canon_id;
                    if let Some(code) = canonical_kiu_product_code(canon_id) {
                        title.ncch.product_code = code.to_owned();
                    }
                    matched = true;
                }
            }
            if !matched {
                return Err(RomNotice::wrong_title(&name, title.program_id(), dir_hint));
            }
            title
        }
        Err(FsError::Encrypted(_) | FsError::EncryptedCia) => {
            return Err(RomNotice::encrypted_rom(&name, dir_hint));
        }
        Err(err) => return Err(RomNotice::unreadable(&name, &err.to_string())),
    };
    if let Err((actual, required)) = title.validate_romfs_integrity() {
        return Err(RomNotice::truncated_rom(&name, actual, required, dir_hint));
    }
    Ok(title)
}

/// Backwards-compatible alias for [`validate_kiu_rom`].
pub fn validate_kiu_usa_rom(path: &Path, dir_hint: &str) -> Result<Title, RomNotice> {
    validate_kiu_rom(path, dir_hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_title_notice_mentions_supported_title_ids_and_jp_hint() {
        let wrong = RomNotice::wrong_title("test.3ds", 0x0004_0000_0003_0000, "/roms");
        assert!(wrong.paragraphs[0].contains("Japanese release"));
        assert!(wrong.paragraphs[2].contains("0004000000030100"));
        assert!(wrong.paragraphs[2].contains("0004000000030200"));
    }

    #[test]
    fn truncated_rom_notice_reports_actual_and_required_mib() {
        let notice = RomNotice::truncated_rom(
            "kid_icarus.3ds",
            1024 * 1024 * 1024,
            1600 * 1024 * 1024,
            "/roms",
        );
        assert_eq!(notice.heading, "Incomplete / Truncated ROM");
        assert!(notice.paragraphs[0].contains("1024.0 MiB"));
        assert!(notice.paragraphs[0].contains("1600.0 MiB"));
    }
}
