//! 3DS save file import & export for Kid Icarus: Uprising (USA `0004000000030100`
//! & Europe `0004000000030200`).
//!
//! Decrypted 3DS saves dumped with Checkpoint, JKSM, Citra, Azahar, or exported
//! from Switch UprisingNX (`00.SAV`, `01.SAV`, `02.SAV`, `03.SAV`) are binary-compatible
//! with Zakuro's host archive. Importing backs up any existing live save automatically
//! and writes KIU's required 16-byte `.format` header so fresh installs recognize it.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[allow(dead_code)]
pub const KIU_TITLE_ID_HEX: &str = "0004000000030100";

/// Returns the 16-digit uppercase hex Title ID directory name for `program_id`.
pub fn title_id_hex(program_id: u64) -> String {
    format!("{program_id:016X}")
}

/// Exact 16-byte archive format metadata expected by Kid Icarus: Uprising
/// (`total_size = 0x0004_0000` / 256 KiB, `directories = 1`, `files = 4`,
/// `duplicate_data = 1`).
pub const KIU_SAVE_FORMAT_BYTES: [u8; 16] = [
    0x00, 0x00, 0x04, 0x00,
    0x01, 0x00, 0x00, 0x00,
    0x04, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00,
];

/// Maximum size of a single `.SAV` file we will accept (KIU's entire save archive is 256 KiB).
const MAX_SAV_FILE_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveOpReport {
    pub files: Vec<String>,
    pub backup_dir: Option<PathBuf>,
}

pub fn live_save_dir_for(data_dir: &Path, program_id: u64) -> PathBuf {
    data_dir.join("user").join("savedata").join(title_id_hex(program_id))
}

pub fn live_format_file_for(data_dir: &Path, program_id: u64) -> PathBuf {
    data_dir
        .join("user")
        .join("savedata")
        .join(format!("{}.format", title_id_hex(program_id)))
}

#[allow(dead_code)]
pub fn live_save_dir(data_dir: &Path) -> PathBuf {
    live_save_dir_for(data_dir, kiu_common::KIU_USA_PROGRAM_ID)
}

#[allow(dead_code)]
pub fn live_format_file(data_dir: &Path) -> PathBuf {
    live_format_file_for(data_dir, kiu_common::KIU_USA_PROGRAM_ID)
}

fn is_valid_sav_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name.starts_with('.') {
        return false;
    }
    let is_sav = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sav"));
    if !is_sav {
        return false;
    }
    match fs::metadata(path) {
        Ok(meta) => meta.is_file() && meta.len() > 0 && meta.len() <= MAX_SAV_FILE_BYTES,
        Err(_) => false,
    }
}

fn direct_sav_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_valid_sav_file(p))
        .collect();
    files.sort();
    files
}

fn find_sav_files_recursive(dir: &Path, max_depth: usize) -> Vec<PathBuf> {
    let direct = direct_sav_files(dir);
    if !direct.is_empty() {
        return direct;
    }
    if max_depth == 0 {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.starts_with('.') && n != "__MACOSX")
        })
        .collect();
    subdirs.sort();
    for sub in subdirs {
        let found = find_sav_files_recursive(&sub, max_depth - 1);
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

fn unique_stamped_dir(parent: &Path, prefix: &str) -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let base = parent.join(format!("{prefix}_{secs}"));
    if !base.exists() {
        return base;
    }
    for n in 1u32..1000 {
        let candidate = parent.join(format!("{prefix}_{secs}_{n}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    base
}

fn backup_live_saves_for(data_dir: &Path, program_id: u64) -> Result<Option<PathBuf>, String> {
    let live_dir = live_save_dir_for(data_dir, program_id);
    let existing = direct_sav_files(&live_dir);
    if existing.is_empty() {
        return Ok(None);
    }
    let backups_root = data_dir.join("save_backups");
    let backup_dir = unique_stamped_dir(&backups_root, "backup");
    fs::create_dir_all(&backup_dir)
        .map_err(|e| format!("Could not create backup folder: {e}"))?;
    for src in &existing {
        let Some(name) = src.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let dst = backup_dir.join(name.to_ascii_uppercase());
        fs::copy(src, &dst).map_err(|e| format!("Backup failed for {name}: {e}"))?;
    }
    let fmt = live_format_file_for(data_dir, program_id);
    if fmt.is_file() {
        let _ = fs::copy(&fmt, backup_dir.join(format!("{}.format", title_id_hex(program_id))));
    }
    Ok(Some(backup_dir))
}

fn is_zip_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
}

fn direct_zip_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_zip_file(p))
        .collect();
    files.sort();
    files
}

fn extract_sav_files_from_zip(extract_dir: &Path, zip_path: &Path) -> Result<Vec<PathBuf>, String> {
    let file = fs::File::open(zip_path)
        .map_err(|e| format!("Could not open save archive '{}': {e}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("Invalid .zip save archive '{}': {e}", zip_path.display()))?;
    fs::create_dir_all(extract_dir)
        .map_err(|e| format!("Could not prepare save extract folder: {e}"))?;

    let mut extracted = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Could not read zip entry {i}: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name().replace('\\', "/");
        if raw_name.split('/').any(|part| part == "__MACOSX" || part == "..") {
            continue;
        }
        let Some(leaf) = raw_name.rsplit('/').next().filter(|s| !s.is_empty() && !s.starts_with('.')) else {
            continue;
        };
        let is_sav = Path::new(leaf)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("sav"));
        if !is_sav {
            continue;
        }
        let size = entry.size();
        if size == 0 || size > MAX_SAV_FILE_BYTES {
            continue;
        }
        let mut buf = Vec::with_capacity(size as usize);
        (&mut entry)
            .take(MAX_SAV_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("Could not extract {leaf}: {e}"))?;
        if buf.is_empty() || (buf.len() as u64) > MAX_SAV_FILE_BYTES {
            continue;
        }
        let dest = extract_dir.join(leaf.to_ascii_uppercase());
        fs::write(&dest, &buf).map_err(|e| format!("Could not write extracted {leaf}: {e}"))?;
        extracted.push(dest);
    }
    extracted.sort();
    Ok(extracted)
}

/// Validates and collects `.SAV` files from user-selected paths, `.zip` archives,
/// or folders WITHOUT touching the live save directory yet.
pub fn collect_import_files_for(
    data_dir: &Path,
    program_id: u64,
    inputs: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    let mut source_files: Vec<PathBuf> = Vec::new();
    let extract_root = data_dir.join("imported").join("save_zip_extract");
    let mut zip_root_prepared = false;
    let mut zip_idx: usize = 0;
    let mut extract_zip = |zip_path: &Path, out: &mut Vec<PathBuf>| -> Result<(), String> {
        if !zip_root_prepared {
            if extract_root.exists() {
                let _ = fs::remove_dir_all(&extract_root);
            }
            zip_root_prepared = true;
        }
        let sub = extract_root.join(format!("zip_{zip_idx}"));
        zip_idx += 1;
        out.extend(extract_sav_files_from_zip(&sub, zip_path)?);
        Ok(())
    };
    for path in inputs {
        if path.is_dir() {
            source_files.extend(find_sav_files_recursive(path, 3));
            for zip_in_dir in direct_zip_files(path) {
                extract_zip(&zip_in_dir, &mut source_files)?;
            }
        } else if is_zip_file(path) {
            extract_zip(path, &mut source_files)?;
        } else if is_valid_sav_file(path) {
            source_files.push(path.clone());
        }
    }
    source_files.sort();
    source_files.dedup();
    if source_files.is_empty() {
        return Err(
            "No valid .SAV files found (expected decrypted 3DS saves like 00.SAV–03.SAV or a .zip backup, <= 256 KiB each)."
                .to_owned(),
        );
    }

    let has_index = source_files.iter().any(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("00.SAV"))
    });
    if !has_index {
        return Err(
            "Missing 00.SAV — Kid Icarus: Uprising stores save slot headers in 00.SAV. Select 00.SAV together with 01.SAV–03.SAV, or use Import Folder."
                .to_owned(),
        );
    }

    let live_dir = live_save_dir_for(data_dir, program_id);
    // Avoid overwriting files onto themselves if the user picked the live save directory.
    if let (Ok(live_canon), Some(first_parent)) = (fs::canonicalize(&live_dir), source_files[0].parent()) {
        if let Ok(src_canon) = fs::canonicalize(first_parent) {
            if src_canon == live_canon {
                return Err("Selected files are already in the live save folder.".to_owned());
            }
        }
    }

    Ok(source_files)
}

#[allow(dead_code)]
pub fn collect_import_files(data_dir: &Path, inputs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    collect_import_files_for(data_dir, kiu_common::KIU_USA_PROGRAM_ID, inputs)
}

/// Backs up any existing live save and installs already-validated `source_files`
/// into `<data_dir>/user/savedata/<program_id:016X>/`.
pub fn install_import_files_for(
    data_dir: &Path,
    program_id: u64,
    source_files: &[PathBuf],
) -> Result<SaveOpReport, String> {
    let live_dir = live_save_dir_for(data_dir, program_id);
    let backup_dir = backup_live_saves_for(data_dir, program_id)?;

    fs::create_dir_all(&live_dir).map_err(|e| format!("Could not create save folder: {e}"))?;
    for old in direct_sav_files(&live_dir) {
        let _ = fs::remove_file(old);
    }

    let mut imported_names = Vec::with_capacity(source_files.len());
    for src in source_files {
        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "Invalid save filename".to_owned())?
            .to_ascii_uppercase();
        let dst = live_dir.join(&name);
        fs::copy(src, &dst).map_err(|e| format!("Could not copy {name}: {e}"))?;
        imported_names.push(name);
    }

    let fmt_path = live_format_file_for(data_dir, program_id);
    if let Some(parent) = fmt_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(&fmt_path, KIU_SAVE_FORMAT_BYTES)
        .map_err(|e| format!("Could not write save format header: {e}"))?;

    Ok(SaveOpReport {
        files: imported_names,
        backup_dir,
    })
}

#[allow(dead_code)]
pub fn install_import_files(data_dir: &Path, source_files: &[PathBuf]) -> Result<SaveOpReport, String> {
    install_import_files_for(data_dir, kiu_common::KIU_USA_PROGRAM_ID, source_files)
}

/// Imports one or more `.SAV` files (or a Checkpoint / JKSM / Citra / Azahar save folder)
/// into `<data_dir>/user/savedata/<program_id:016X>/`, backing up any existing live save first.
#[cfg(test)]
pub fn import_from_paths_for(
    data_dir: &Path,
    program_id: u64,
    inputs: &[PathBuf],
) -> Result<SaveOpReport, String> {
    let source_files = collect_import_files_for(data_dir, program_id, inputs)?;
    install_import_files_for(data_dir, program_id, &source_files)
}

#[cfg(test)]
pub fn import_from_paths(data_dir: &Path, inputs: &[PathBuf]) -> Result<SaveOpReport, String> {
    import_from_paths_for(data_dir, kiu_common::KIU_USA_PROGRAM_ID, inputs)
}

/// Exports all live `.SAV` files into `dest_dir` (compatible with Checkpoint, Citra, Azahar, and Switch).
pub fn export_to_dir_for(
    data_dir: &Path,
    program_id: u64,
    dest_dir: &Path,
) -> Result<Vec<String>, String> {
    let live_dir = live_save_dir_for(data_dir, program_id);
    let live_files = direct_sav_files(&live_dir);
    if live_files.is_empty() {
        return Err("No live save files found yet — start the game once to create a save.".to_owned());
    }
    fs::create_dir_all(dest_dir).map_err(|e| format!("Could not create export folder: {e}"))?;
    let mut exported = Vec::with_capacity(live_files.len());
    for src in &live_files {
        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "Invalid save filename".to_owned())?
            .to_ascii_uppercase();
        let dst = dest_dir.join(&name);
        fs::copy(src, &dst).map_err(|e| format!("Could not export {name}: {e}"))?;
        exported.push(name);
    }
    Ok(exported)
}

/// Exports all live `.SAV` files into a deflate-compressed `.zip` archive at `dest_zip`
/// (atomically via a `.tmp` sibling). Compatible with Import .SAV Files on Android & PC
/// as well as manual extraction for Checkpoint, Citra, Azahar, and Switch.
#[allow(dead_code)]
pub fn export_to_zip_for(
    data_dir: &Path,
    program_id: u64,
    dest_zip: &Path,
) -> Result<Vec<String>, String> {
    let live_dir = live_save_dir_for(data_dir, program_id);
    let live_files = direct_sav_files(&live_dir);
    if live_files.is_empty() {
        return Err("No live save files found yet — start the game once to create a save.".to_owned());
    }
    if let Some(parent) = dest_zip.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Could not create export folder: {e}"))?;
    }
    let tmp_path = dest_zip.with_extension("zip.tmp");
    let file = fs::File::create(&tmp_path)
        .map_err(|e| format!("Could not create save backup archive: {e}"))?;
    let mut writer = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut exported = Vec::with_capacity(live_files.len());
    for src in &live_files {
        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "Invalid save filename".to_owned())?
            .to_ascii_uppercase();
        let bytes = fs::read(src).map_err(|e| format!("Could not read {name}: {e}"))?;
        writer
            .start_file(&name, opts)
            .map_err(|e| format!("Could not start zip entry {name}: {e}"))?;
        writer
            .write_all(&bytes)
            .map_err(|e| format!("Could not write zip entry {name}: {e}"))?;
        exported.push(name);
    }
    writer
        .finish()
        .map_err(|e| format!("Could not finalize save backup archive: {e}"))?;
    if dest_zip.exists() {
        let _ = fs::remove_file(dest_zip);
    }
    fs::rename(&tmp_path, dest_zip)
        .map_err(|e| format!("Could not save backup archive: {e}"))?;
    Ok(exported)
}

#[allow(dead_code)]
pub fn export_to_dir(data_dir: &Path, dest_dir: &Path) -> Result<Vec<String>, String> {
    export_to_dir_for(data_dir, kiu_common::KIU_USA_PROGRAM_ID, dest_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zakuro-saves-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn imports_folder_backs_up_existing_and_writes_format_header() {
        let data = temp_dir("import-data");
        let src_root = temp_dir("import-src");
        let nested = src_root.join("Checkpoint").join("KIU_Backup");
        fs::create_dir_all(&nested).unwrap();

        // Pre-populate an existing live save so backup is verified.
        let live = live_save_dir(&data);
        fs::create_dir_all(&live).unwrap();
        fs::write(live.join("00.SAV"), b"old-save-data").unwrap();

        // Create incoming 3DS saves (lowercase + macOS AppleDouble junk to ignore).
        fs::write(nested.join("00.sav"), b"new-slot-0").unwrap();
        fs::write(nested.join("01.SAV"), b"new-slot-1").unwrap();
        fs::write(nested.join("._00.SAV"), b"appledouble").unwrap();

        let report = import_from_paths(&data, &[src_root.clone()]).unwrap();
        assert_eq!(report.files, vec!["00.SAV", "01.SAV"]);
        let backup = report.backup_dir.expect("expected existing save backup");
        assert_eq!(fs::read(backup.join("00.SAV")).unwrap(), b"old-save-data");
        assert_eq!(fs::read(live.join("00.SAV")).unwrap(), b"new-slot-0");
        assert_eq!(fs::read(live.join("01.SAV")).unwrap(), b"new-slot-1");
        assert_eq!(fs::read(live_format_file(&data)).unwrap(), KIU_SAVE_FORMAT_BYTES);

        // Verify export roundtrip.
        let export_dir = temp_dir("export-dst");
        let exported = export_to_dir(&data, &export_dir).unwrap();
        assert_eq!(exported, vec!["00.SAV", "01.SAV"]);
        assert_eq!(fs::read(export_dir.join("00.SAV")).unwrap(), b"new-slot-0");

        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&src_root);
        let _ = fs::remove_dir_all(&export_dir);
    }

    #[test]
    fn rejects_empty_or_oversized_files() {
        let data = temp_dir("reject-data");
        let src = temp_dir("reject-src");
        fs::write(src.join("00.SAV"), b"").unwrap();
        fs::write(src.join("01.SAV"), vec![0u8; (MAX_SAV_FILE_BYTES + 1) as usize]).unwrap();

        assert!(import_from_paths(&data, &[src.clone()]).is_err());

        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&src);
    }

    #[test]
    fn rejects_slot_only_import_without_00_sav_and_leaves_live_save_intact() {
        let data = temp_dir("missing-00-data");
        let src = temp_dir("missing-00-src");
        let live = live_save_dir(&data);
        fs::create_dir_all(&live).unwrap();
        fs::write(live.join("00.SAV"), b"original-00").unwrap();
        fs::write(live.join("01.SAV"), b"original-01").unwrap();

        fs::write(src.join("01.SAV"), b"only-slot-1").unwrap();

        let err = import_from_paths(&data, &[src.join("01.SAV")]).unwrap_err();
        assert!(err.contains("00.SAV"), "unexpected error: {err}");
        // Existing live save must be completely untouched.
        assert_eq!(fs::read(live.join("00.SAV")).unwrap(), b"original-00");
        assert_eq!(fs::read(live.join("01.SAV")).unwrap(), b"original-01");

        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&src);
    }

    #[test]
    fn eur_title_id_uses_eu_savedata_and_format_path() {
        let data = temp_dir("eur-data");
        let src = temp_dir("eur-src");
        fs::write(src.join("00.SAV"), b"eur-slot-0").unwrap();
        fs::write(src.join("01.SAV"), b"eur-slot-1").unwrap();

        let eur_pid = kiu_common::KIU_EUR_PROGRAM_ID;
        let report = import_from_paths_for(&data, eur_pid, &[src.clone()]).unwrap();
        assert_eq!(report.files, vec!["00.SAV", "01.SAV"]);

        let eur_live = live_save_dir_for(&data, eur_pid);
        assert!(eur_live.ends_with("0004000000030200"));
        assert_eq!(fs::read(eur_live.join("00.SAV")).unwrap(), b"eur-slot-0");
        assert_eq!(
            fs::read(live_format_file_for(&data, eur_pid)).unwrap(),
            KIU_SAVE_FORMAT_BYTES
        );
        // USA folder must not be touched.
        assert!(!live_save_dir(&data).exists());

        let export_dir = temp_dir("eur-export");
        let exported = export_to_dir_for(&data, eur_pid, &export_dir).unwrap();
        assert_eq!(exported, vec!["00.SAV", "01.SAV"]);
        assert_eq!(fs::read(export_dir.join("01.SAV")).unwrap(), b"eur-slot-1");

        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&export_dir);
    }

    #[test]
    fn export_to_zip_and_reimport_roundtrip() {
        let data = temp_dir("zip-data");
        let live = live_save_dir(&data);
        fs::create_dir_all(&live).unwrap();
        fs::write(live.join("00.SAV"), b"zip-header-00").unwrap();
        fs::write(live.join("01.SAV"), b"zip-slot-01").unwrap();

        let zip_path = data.join("save_backups").join("kiu-backup.zip");
        let exported = export_to_zip_for(&data, kiu_common::KIU_USA_PROGRAM_ID, &zip_path).unwrap();
        assert_eq!(exported, vec!["00.SAV", "01.SAV"]);
        assert!(zip_path.is_file());

        // Import into a brand-new fresh data dir directly from the .zip archive.
        let fresh = temp_dir("zip-fresh");
        let report = import_from_paths(&fresh, &[zip_path]).unwrap();
        assert_eq!(report.files, vec!["00.SAV", "01.SAV"]);
        assert_eq!(fs::read(live_save_dir(&fresh).join("00.SAV")).unwrap(), b"zip-header-00");
        assert_eq!(fs::read(live_save_dir(&fresh).join("01.SAV")).unwrap(), b"zip-slot-01");
        assert_eq!(fs::read(live_format_file(&fresh)).unwrap(), KIU_SAVE_FORMAT_BYTES);

        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&fresh);
    }

    #[test]
    fn import_multiple_zips_and_dir_with_zip_preserves_all_files() {
        let data = temp_dir("multi-zip-data");
        let batch = temp_dir("multi-zip-batch");

        let write_zip = |path: &Path, name: &str, bytes: &[u8]| {
            let f = fs::File::create(path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file(name, opts).unwrap();
            zw.write_all(bytes).unwrap();
            zw.finish().unwrap();
        };

        let z0 = batch.join("part0.zip");
        let z1 = batch.join("part1.zip");
        write_zip(&z0, "00.SAV", b"from-zip-0");
        write_zip(&z1, "01.SAV", b"from-zip-1");

        // Passing both .zip files directly must not wipe zip_0 when extracting zip_1.
        let report = import_from_paths(&data, &[z0.clone(), z1.clone()]).unwrap();
        assert_eq!(report.files, vec!["00.SAV", "01.SAV"]);
        assert_eq!(fs::read(live_save_dir(&data).join("00.SAV")).unwrap(), b"from-zip-0");
        assert_eq!(fs::read(live_save_dir(&data).join("01.SAV")).unwrap(), b"from-zip-1");

        // Passing a directory containing mixed .zip + .SAV files (e.g. Android batch dir) works too.
        let fresh = temp_dir("dir-zip-fresh");
        fs::write(batch.join("02.SAV"), b"direct-sav-2").unwrap();
        let report2 = import_from_paths(&fresh, &[batch.clone()]).unwrap();
        assert_eq!(report2.files, vec!["00.SAV", "01.SAV", "02.SAV"]);
        assert_eq!(fs::read(live_save_dir(&fresh).join("00.SAV")).unwrap(), b"from-zip-0");
        assert_eq!(fs::read(live_save_dir(&fresh).join("01.SAV")).unwrap(), b"from-zip-1");
        assert_eq!(fs::read(live_save_dir(&fresh).join("02.SAV")).unwrap(), b"direct-sav-2");

        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&batch);
        let _ = fs::remove_dir_all(&fresh);
    }
}
