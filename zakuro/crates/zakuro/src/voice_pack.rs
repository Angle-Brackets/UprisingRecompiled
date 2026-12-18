//! Toggleable Japanese Voice Pack (Undub) extraction, management, and RomFS
//! overlay support for Kid Icarus: Uprising Recompiled.
//!
//! Supports importing Japanese voice audio from:
//! 1. A **pre-patched Undub ROM** (`.cia`, `.3ds`, `.cci`, `.zcci`, `.cxi`, `.zcia`,
//!    including custom rom-hack Title IDs like `0004000000854200`) by diffing its
//!    RomFS against the user's installed retail USA/EU ROM and extracting only
//!    the differing audio/voice files (~220–250 MB instead of duplicating a 1.6 GB ROM).
//! 2. A **retail Japanese ROM** (`0004000000030000`), mapping `jp/voice/...`
//!    directly onto `us/voice/...` (or `eu/voice/...` for European installs).
//! 3. A **Luma3DS / LayerFS `.zip` archive** containing `romfs/...` (or
//!    `luma/titles/<tid>/romfs/...`).
//!
//! Once extracted into `<data_dir>/voice_packs/<program_id:016X>/jp_undub/romfs/`,
//! the user can freely toggle **Voice Language: English / Japanese (Undub)** in
//! Settings -> Audio & Window and optionally delete the source ROM file to reclaim
//! ~1.6 GB of storage.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use zakuro_fs::romfs::FileEntry;
use zakuro_fs::Title;

const PACK_DIR_NAME: &str = "jp_undub";
const META_FILE_NAME: &str = "meta.json";
const CHUNK_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoicePackMeta {
    pub source_kind: String,
    pub file_count: usize,
    pub size_bytes: u64,
    pub installed_at_unix: u64,
}

#[derive(Debug, Clone)]
pub struct VoicePackImportSuccess {
    pub meta: VoicePackMeta,
    pub source_path: PathBuf,
    pub source_size_bytes: u64,
    pub can_delete_source: bool,
}

#[derive(Debug, Clone, Default)]
pub struct VoicePackProgress {
    pub stage: String,
    pub done: usize,
    pub total: usize,
}

#[derive(Default)]
pub struct VoicePackWorker {
    rx: Option<Receiver<Result<VoicePackImportSuccess, String>>>,
    progress: Arc<Mutex<VoicePackProgress>>,
}

impl VoicePackWorker {
    pub fn is_busy(&self) -> bool {
        self.rx.is_some()
    }

    pub fn progress(&self) -> VoicePackProgress {
        self.progress
            .lock()
            .map(|p| p.clone())
            .unwrap_or_default()
    }

    pub fn start_import(
        &mut self,
        data_dir: PathBuf,
        program_id: u64,
        primary_rom_path: Option<PathBuf>,
        source_path: PathBuf,
    ) {
        if self.is_busy() {
            return;
        }
        let progress = Arc::new(Mutex::new(VoicePackProgress {
            stage: "Inspecting source file...".to_owned(),
            done: 0,
            total: 0,
        }));
        self.progress = Arc::clone(&progress);
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        std::thread::Builder::new()
            .name("kiu-voice-pack".to_owned())
            .spawn(move || {
                let res = import_voice_pack(
                    &data_dir,
                    program_id,
                    primary_rom_path.as_deref(),
                    &source_path,
                    Some(&progress),
                );
                let _ = tx.send(res);
            })
            .ok();
    }

    pub fn poll(&mut self) -> Option<Result<VoicePackImportSuccess, String>> {
        let rx = self.rx.as_ref()?;
        match rx.try_recv() {
            Ok(res) => {
                self.rx = None;
                Some(res)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.rx = None;
                Some(Err("Voice pack import thread terminated unexpectedly.".to_owned()))
            }
        }
    }
}

#[derive(Default)]
pub struct VoicePackUiState {
    pub installed: Option<VoicePackMeta>,
    pub worker: VoicePackWorker,
    /// Optional post-import confirmation `(source_path, size_bytes)` offering to
    /// delete the imported Undub/JP ROM file to reclaim disk space.
    pub pending_delete: Option<(PathBuf, u64)>,
    /// Transient feedback banner `(is_error, message)`.
    pub notice: Option<(bool, String)>,
    /// True after the user toggles voice language while a game is already running.
    pub restart_needed: bool,
}

/// Root directory for a title's installed Japanese voice pack:
/// `<data_dir>/voice_packs/<program_id:016X>/jp_undub`.
pub fn pack_root(data_dir: &Path, program_id: u64) -> PathBuf {
    data_dir
        .join("voice_packs")
        .join(format!("{program_id:016X}"))
        .join(PACK_DIR_NAME)
}

/// Returns the RomFS overlay root directory for `title.lay_mods_many(...)` when
/// Japanese voice pack mode is active and a valid pack is installed.
pub fn active_overlay_dir(data_dir: &Path, program_id: u64, enabled: bool) -> Option<PathBuf> {
    if !enabled {
        return None;
    }
    let root = pack_root(data_dir, program_id);
    if root.join("romfs").is_dir() {
        Some(root)
    } else {
        None
    }
}

/// Loads metadata for an installed Japanese voice pack, if present and valid.
pub fn load_meta(data_dir: &Path, program_id: u64) -> Option<VoicePackMeta> {
    let root = pack_root(data_dir, program_id);
    if !root.join("romfs").is_dir() {
        return None;
    }
    let meta_path = root.join(META_FILE_NAME);
    let raw = fs::read_to_string(&meta_path).ok()?;
    serde_json::from_str::<VoicePackMeta>(&raw).ok()
}

/// Removes an installed Japanese voice pack from disk.
pub fn remove_voice_pack(data_dir: &Path, program_id: u64) -> Result<(), String> {
    let root = pack_root(data_dir, program_id);
    if root.exists() {
        fs::remove_dir_all(&root)
            .map_err(|e| format!("Failed to remove voice pack at {}: {e}", root.display()))?;
    }
    Ok(())
}

/// Safely deletes an imported source ROM file after extraction, refusing if it
/// points to the active primary ROM.
pub fn delete_source_rom(
    source_path: &Path,
    primary_rom_path: Option<&Path>,
) -> Result<(), String> {
    if is_same_file(source_path, primary_rom_path) {
        return Err("Refused to delete the active primary ROM file.".to_owned());
    }
    if !source_path.is_file() {
        return Err("Source file no longer exists.".to_owned());
    }
    fs::remove_file(source_path)
        .map_err(|e| format!("Could not delete {}: {e}", source_path.display()))
}

fn is_same_file(a: &Path, b: Option<&Path>) -> bool {
    let Some(b) = b else {
        return false;
    };
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn target_region_prefix(program_id: u64) -> &'static str {
    if program_id == kiu_common::KIU_EUR_PROGRAM_ID {
        "eu"
    } else if program_id == kiu_common::KIU_JPN_PROGRAM_ID {
        "jp"
    } else {
        "us"
    }
}

fn update_progress(
    progress: Option<&Arc<Mutex<VoicePackProgress>>>,
    stage: impl Into<String>,
    done: usize,
    total: usize,
) {
    if let Some(p) = progress {
        if let Ok(mut guard) = p.lock() {
            guard.stage = stage.into();
            guard.done = done;
            guard.total = total;
        }
    }
}

/// Imports a Japanese Voice Pack from a pre-patched Undub ROM, a retail
/// Japanese ROM (`0004000000030000`), or a LayerFS `.zip` archive.
pub fn import_voice_pack(
    data_dir: &Path,
    program_id: u64,
    primary_rom_path: Option<&Path>,
    source_path: &Path,
    progress: Option<&Arc<Mutex<VoicePackProgress>>>,
) -> Result<VoicePackImportSuccess, String> {
    if !source_path.exists() {
        return Err(format!("Selected file does not exist: {}", source_path.display()));
    }
    let source_size_bytes = fs::metadata(source_path).map(|m| m.len()).unwrap_or(0);
    let pack_dir = data_dir.join("voice_packs");
    let can_delete_source = source_path.is_file()
        && !is_same_file(source_path, primary_rom_path)
        && !source_path.starts_with(&pack_dir);

    let dest_root = pack_root(data_dir, program_id);
    let parent = dest_root
        .parent()
        .ok_or_else(|| "Invalid voice_packs directory.".to_owned())?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;

    let staging = parent.join(format!("{PACK_DIR_NAME}.staging"));
    let _ = fs::remove_dir_all(&staging);
    let staging_romfs = staging.join("romfs");
    fs::create_dir_all(&staging_romfs)
        .map_err(|e| format!("Failed to create staging dir: {e}"))?;

    let ext = source_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let extract_res = if source_path.is_dir() {
        extract_from_layerfs_dir(source_path, &staging_romfs, program_id, progress)
    } else if ext == "zip" {
        extract_from_layerfs_zip(source_path, &staging_romfs, program_id, progress)
    } else {
        extract_from_rom(source_path, primary_rom_path, &staging_romfs, program_id, progress)
    };

    let (source_kind, file_count, size_bytes) = match extract_res {
        Ok(ok) => ok,
        Err(err) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(err);
        }
    };

    if file_count == 0 {
        let _ = fs::remove_dir_all(&staging);
        return Err(
            "No Japanese voice files were found to extract. Select a decrypted Undub ROM, a Japanese KIU ROM, or a LayerFS voice archive."
                .to_owned(),
        );
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let meta = VoicePackMeta {
        source_kind,
        file_count,
        size_bytes,
        installed_at_unix: now,
    };
    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|e| format!("Failed to serialize voice pack metadata: {e}"))?;
    fs::write(staging.join(META_FILE_NAME), meta_json)
        .map_err(|e| format!("Failed to write voice pack metadata: {e}"))?;

    // Atomic replacement of existing pack directory.
    let backup = parent.join(format!("{PACK_DIR_NAME}.old"));
    let _ = fs::remove_dir_all(&backup);
    if dest_root.exists() {
        fs::rename(&dest_root, &backup)
            .map_err(|e| format!("Failed to prepare existing voice pack replacement: {e}"))?;
    }
    if let Err(err) = fs::rename(&staging, &dest_root) {
        if backup.exists() {
            let _ = fs::rename(&backup, &dest_root);
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(format!("Failed to finalize voice pack install: {err}"));
    }
    let _ = fs::remove_dir_all(&backup);

    log::info!(
        "voice_pack: installed {} ({} files, {:.1} MiB) into {}",
        meta.source_kind,
        meta.file_count,
        meta.size_bytes as f64 / (1024.0 * 1024.0),
        dest_root.display()
    );

    Ok(VoicePackImportSuccess {
        meta,
        source_path: source_path.to_path_buf(),
        source_size_bytes,
        can_delete_source,
    })
}

fn collect_romfs_files(title: &Title) -> Result<BTreeMap<String, FileEntry>, String> {
    let romfs = title
        .romfs
        .as_ref()
        .ok_or_else(|| "ROM has no RomFS partition.".to_owned())?;
    let root = romfs
        .root()
        .map_err(|e| format!("Failed to read RomFS root: {e}"))?;
    let mut out = BTreeMap::new();
    let mut stack = vec![(String::new(), root)];
    while let Some((prefix, dir)) = stack.pop() {
        for (_, file) in romfs.files(&dir) {
            let rel = if prefix.is_empty() {
                file.name.clone()
            } else {
                format!("{prefix}/{}", file.name)
            };
            out.insert(rel, file);
        }
        for (_, sub) in romfs.subdirs(&dir) {
            let sub_prefix = if prefix.is_empty() {
                sub.name.clone()
            } else {
                format!("{prefix}/{}", sub.name)
            };
            stack.push((sub_prefix, sub));
        }
    }
    Ok(out)
}

fn romfs_files_equal(
    a_title: &Title,
    a_entry: &FileEntry,
    b_title: &Title,
    b_entry: &FileEntry,
) -> Result<bool, String> {
    if a_entry.data_size != b_entry.data_size {
        return Ok(false);
    }
    let a_fs = a_title
        .romfs
        .as_ref()
        .ok_or_else(|| "Source ROM missing RomFS".to_owned())?;
    let b_fs = b_title
        .romfs
        .as_ref()
        .ok_or_else(|| "Primary ROM missing RomFS".to_owned())?;
    let a_base = a_fs.file_data_offset(a_entry);
    let b_base = b_fs.file_data_offset(b_entry);
    let mut a_buf = vec![0u8; CHUNK_SIZE];
    let mut b_buf = vec![0u8; CHUNK_SIZE];
    let mut pos = 0u64;
    while pos < a_entry.data_size {
        let len = ((a_entry.data_size - pos) as usize).min(CHUNK_SIZE);
        let ra = a_title.image().read_at(a_base + pos, &mut a_buf[..len]);
        let rb = b_title.image().read_at(b_base + pos, &mut b_buf[..len]);
        if ra != len || rb != len {
            return Err("Unexpected EOF while comparing RomFS files.".to_owned());
        }
        if a_buf[..len] != b_buf[..len] {
            return Ok(false);
        }
        pos += len as u64;
    }
    Ok(true)
}

fn write_romfs_file(title: &Title, entry: &FileEntry, dest: &Path) -> Result<u64, String> {
    let romfs = title
        .romfs
        .as_ref()
        .ok_or_else(|| "ROM missing RomFS".to_owned())?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
    }
    let mut out = fs::File::create(dest)
        .map_err(|e| format!("Failed to create {}: {e}", dest.display()))?;
    let base = romfs.file_data_offset(entry);
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut pos = 0u64;
    while pos < entry.data_size {
        let len = ((entry.data_size - pos) as usize).min(CHUNK_SIZE);
        let read = title.image().read_at(base + pos, &mut buf[..len]);
        if read != len {
            return Err(format!("Short read extracting {}", entry.name));
        }
        out.write_all(&buf[..len])
            .map_err(|e| format!("Write error for {}: {e}", dest.display()))?;
        pos += len as u64;
    }
    Ok(entry.data_size)
}

fn safe_join_rel(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = root.to_path_buf();
    let mut any = false;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(part) => {
                out.push(part);
                any = true;
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    any.then_some(out)
}

fn extract_from_rom(
    source_path: &Path,
    primary_rom_path: Option<&Path>,
    staging_romfs: &Path,
    primary_program_id: u64,
    progress: Option<&Arc<Mutex<VoicePackProgress>>>,
) -> Result<(String, usize, u64), String> {
    update_progress(progress, "Opening source ROM...", 0, 0);
    let src_title = Title::load(source_path).map_err(|err| {
        if matches!(
            err,
            zakuro_fs::FsError::Encrypted(_) | zakuro_fs::FsError::EncryptedCia
        ) {
            "The selected ROM is still encrypted. Please decrypt it first using GodMode9."
                .to_owned()
        } else {
            format!("Could not open source ROM: {err}")
        }
    })?;

    let src_pid = src_title.program_id();
    let src_text_hash = src_title
        .code()
        .ok()
        .map(|code| zakuro_core::zakuro_aot::discover::Image::text_hash(&src_title.exheader, &code))
        .unwrap_or(0);
    let src_canon = kiu_common::canonical_kiu_program_id(src_pid, src_text_hash);
    let target_region = target_region_prefix(primary_program_id);

    // Case 1: Retail Japanese ROM (0004000000030000) -> extract jp/voice/... mapped to us/voice/... or eu/voice/...
    if src_pid == kiu_common::KIU_JPN_PROGRAM_ID {
        update_progress(progress, "Indexing Japanese ROM voice streams...", 0, 0);
        let src_files = collect_romfs_files(&src_title)?;
        let voice_entries: Vec<(String, FileEntry)> = src_files
            .into_iter()
            .filter_map(|(rel, entry)| {
                let rest = rel
                    .strip_prefix("jp/voice/")
                    .or_else(|| rel.strip_prefix("voice/"))?;
                Some((format!("{target_region}/voice/{rest}"), entry))
            })
            .collect();
        let total = voice_entries.len();
        let mut total_bytes = 0u64;
        for (idx, (dest_rel, entry)) in voice_entries.into_iter().enumerate() {
            update_progress(
                progress,
                format!("Extracting Japanese voice streams ({}/{total})...", idx + 1),
                idx + 1,
                total,
            );
            if let Some(dest) = safe_join_rel(staging_romfs, &dest_rel) {
                total_bytes += write_romfs_file(&src_title, &entry, &dest)?;
            }
        }
        return Ok(("Japanese ROM (voice streams)".to_owned(), total, total_bytes));
    }

    // Case 2: Pre-patched Undub ROM (USA/EUR retail Title ID or custom Title ID matching USA/EUR .text hash).
    let Some(src_canon_id) = src_canon else {
        return Err(format!(
            "Unsupported ROM (Title ID {:016X}). Select a decrypted Kid Icarus: Uprising Undub ROM, a Japanese KIU ROM (0004000000030000), or a LayerFS .zip archive.",
            src_pid
        ));
    };

    update_progress(progress, "Indexing Undub ROM RomFS...", 0, 0);
    let src_files = collect_romfs_files(&src_title)?;
    let src_region = target_region_prefix(src_canon_id);

    // Try opening the primary retail ROM to diff and extract ONLY differing files.
    let primary_title = primary_rom_path
        .filter(|p| !is_same_file(source_path, Some(p)))
        .and_then(|p| Title::load(p).ok());

    let mut to_extract: Vec<(String, FileEntry)> = Vec::new();
    if let Some(ref base_title) = primary_title {
        update_progress(progress, "Comparing Undub ROM against installed ROM...", 0, src_files.len());
        let base_files = collect_romfs_files(base_title)?;
        let total_scan = src_files.len();
        for (idx, (rel, src_entry)) in src_files.into_iter().enumerate() {
            if idx % 128 == 0 {
                update_progress(
                    progress,
                    format!("Comparing RomFS ({idx}/{total_scan})..."),
                    idx,
                    total_scan,
                );
            }
            // Cross-region safety: if user has EU primary + USA undub (or vice versa),
            // only map the voice/ directory so localized text/menus aren't clobbered.
            let mapped_rel = if src_region != target_region {
                let src_voice_prefix = format!("{src_region}/voice/");
                let Some(rest) = rel.strip_prefix(&src_voice_prefix) else {
                    continue;
                };
                format!("{target_region}/voice/{rest}")
            } else {
                rel
            };

            let differs = match base_files.get(&mapped_rel) {
                Some(base_entry) => !romfs_files_equal(&src_title, &src_entry, base_title, base_entry)?,
                None => true,
            };
            if differs {
                to_extract.push((mapped_rel, src_entry));
            }
        }
        if to_extract.is_empty() {
            return Err(
                "No voice differences found — this ROM appears identical to your currently installed ROM. Make sure you selected the Undub ROM (not your English copy)."
                    .to_owned(),
            );
        }
    } else {
        // Fallback if no distinct primary ROM is available: extract voice/ streams only.
        let src_voice_prefix = format!("{src_region}/voice/");
        for (rel, entry) in src_files {
            if let Some(rest) = rel.strip_prefix(&src_voice_prefix) {
                to_extract.push((format!("{target_region}/voice/{rest}"), entry));
            }
        }
    }

    let total = to_extract.len();
    let mut total_bytes = 0u64;
    for (idx, (dest_rel, entry)) in to_extract.into_iter().enumerate() {
        update_progress(
            progress,
            format!("Extracting Japanese voice files ({}/{total})...", idx + 1),
            idx + 1,
            total,
        );
        if let Some(dest) = safe_join_rel(staging_romfs, &dest_rel) {
            total_bytes += write_romfs_file(&src_title, &entry, &dest)?;
        }
    }

    let label = if src_region == target_region {
        "Undub ROM (full audio diff)".to_owned()
    } else {
        "Undub ROM (voice streams)".to_owned()
    };
    Ok((label, total, total_bytes))
}

/// Normalizes a LayerFS archive/folder path into a relative RomFS path
/// (e.g. `luma/titles/0004000000030100/romfs/us/voice/stream/foo.bcstm` ->
/// `us/voice/stream/foo.bcstm`, or `eu/voice/stream/foo.bcstm` for EU installs).
pub fn normalize_layerfs_voice_path(raw: &str, primary_program_id: u64) -> Option<String> {
    let cleaned = raw.replace('\\', "/");
    let parts: Vec<&str> = cleaned
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if parts.is_empty() || parts.contains(&"..") {
        return None;
    }

    // 1. If path contains a `romfs` segment, take everything after it.
    let rel = if let Some(pos) = parts
        .iter()
        .position(|p| p.eq_ignore_ascii_case("romfs"))
    {
        let tail = &parts[pos + 1..];
        if tail.is_empty() {
            return None;
        }
        tail.join("/")
    } else if let Some(pos) = parts
        .iter()
        .position(|p| matches!(p.to_ascii_lowercase().as_str(), "us" | "eu" | "jp"))
    {
        parts[pos..].join("/")
    } else if let Some(pos) = parts.iter().position(|p| p.eq_ignore_ascii_case("voice")) {
        let region = target_region_prefix(primary_program_id);
        format!("{region}/{}", parts[pos..].join("/"))
    } else {
        return None;
    };

    // Map jp/voice/ or cross-region voice/ into the active primary ROM's region prefix.
    let target_region = target_region_prefix(primary_program_id);
    if let Some(rest) = rel.strip_prefix("jp/voice/") {
        return Some(format!("{target_region}/voice/{rest}"));
    }
    if target_region == "eu" {
        if let Some(rest) = rel.strip_prefix("us/voice/") {
            return Some(format!("eu/voice/{rest}"));
        }
    } else if target_region == "us" {
        if let Some(rest) = rel.strip_prefix("eu/voice/") {
            return Some(format!("us/voice/{rest}"));
        }
    }
    Some(rel)
}

fn extract_from_layerfs_zip(
    zip_path: &Path,
    staging_romfs: &Path,
    primary_program_id: u64,
    progress: Option<&Arc<Mutex<VoicePackProgress>>>,
) -> Result<(String, usize, u64), String> {
    update_progress(progress, "Reading LayerFS archive...", 0, 0);
    let file = fs::File::open(zip_path)
        .map_err(|e| format!("Could not open {}: {e}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("Invalid .zip archive: {e}"))?;

    let total = archive.len();
    let mut count = 0usize;
    let mut total_bytes = 0u64;
    for i in 0..total {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Zip read error at entry {i}: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let Some(rel) = normalize_layerfs_voice_path(entry.name(), primary_program_id) else {
            continue;
        };
        let Some(dest) = safe_join_rel(staging_romfs, &rel) else {
            continue;
        };
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
        let mut out = fs::File::create(&dest)
            .map_err(|e| format!("Failed to create {}: {e}", dest.display()))?;
        let written = io::copy(&mut entry, &mut out)
            .map_err(|e| format!("Failed to extract {rel}: {e}"))?;
        count += 1;
        total_bytes += written;
        if count % 32 == 0 || i + 1 == total {
            update_progress(
                progress,
                format!("Extracting LayerFS voice files ({count})..."),
                i + 1,
                total,
            );
        }
    }
    Ok(("LayerFS archive".to_owned(), count, total_bytes))
}

fn extract_from_layerfs_dir(
    dir_path: &Path,
    staging_romfs: &Path,
    primary_program_id: u64,
    progress: Option<&Arc<Mutex<VoicePackProgress>>>,
) -> Result<(String, usize, u64), String> {
    update_progress(progress, "Scanning LayerFS folder...", 0, 0);
    let mut files = Vec::new();
    let mut stack = vec![dir_path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir)
            .map_err(|e| format!("Could not read {}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                files.push(p);
            }
        }
    }
    let total = files.len();
    let mut count = 0usize;
    let mut total_bytes = 0u64;
    for (idx, src) in files.into_iter().enumerate() {
        let Ok(rel_raw) = src.strip_prefix(dir_path) else {
            continue;
        };
        let Some(rel) = normalize_layerfs_voice_path(&rel_raw.to_string_lossy(), primary_program_id)
        else {
            continue;
        };
        let Some(dest) = safe_join_rel(staging_romfs, &rel) else {
            continue;
        };
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
        let mut r = fs::File::open(&src)
            .map_err(|e| format!("Failed to read {}: {e}", src.display()))?;
        let mut w = fs::File::create(&dest)
            .map_err(|e| format!("Failed to create {}: {e}", dest.display()))?;
        let mut buf = vec![0u8; CHUNK_SIZE];
        loop {
            let n = r
                .read(&mut buf)
                .map_err(|e| format!("Read error on {}: {e}", src.display()))?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])
                .map_err(|e| format!("Write error on {}: {e}", dest.display()))?;
            total_bytes += n as u64;
        }
        count += 1;
        if count % 32 == 0 || idx + 1 == total {
            update_progress(
                progress,
                format!("Copying LayerFS voice files ({count}/{total})..."),
                idx + 1,
                total,
            );
        }
    }
    Ok(("LayerFS folder".to_owned(), count, total_bytes))
}

/// Formats a byte count cleanly for UI prompts (`1.62 GB`, `224 MB`, etc.).
pub fn format_size(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zakuro_fs::testing::{ncch, write};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zakuro-voice-pack-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn undub_rom_diff_extracts_only_changed_files() {
        let data = temp_dir("undub-diff");
        let primary = write(
            "vp-primary",
            "usa.cxi",
            &ncch(
                kiu_common::KIU_USA_PROGRAM_ID,
                Some(&[1u8; 16]),
                &[
                    ("us/voice/stream/TALK_A01_001.bcstm", b"EN_VOICE_1"),
                    ("us/voice/stream/TALK_A01_002.bcstm", b"EN_VOICE_2"),
                    ("us/stage/ch1.arc", b"SAME_STAGE_DATA"),
                ],
            ),
        );
        let undub = write(
            "vp-undub",
            "undub.cxi",
            &ncch(
                kiu_common::KIU_USA_PROGRAM_ID,
                Some(&[1u8; 16]),
                &[
                    ("us/voice/stream/TALK_A01_001.bcstm", b"JP_VOICE_1_LONGER"),
                    ("us/voice/stream/TALK_A01_002.bcstm", b"JP_VOICE_2"),
                    ("us/stage/ch1.arc", b"SAME_STAGE_DATA"),
                ],
            ),
        );

        let res = import_voice_pack(
            &data,
            kiu_common::KIU_USA_PROGRAM_ID,
            Some(&primary),
            &undub,
            None,
        )
        .expect("undub diff import should succeed");

        assert_eq!(res.meta.file_count, 2);
        assert!(res.can_delete_source);
        let overlay = active_overlay_dir(&data, kiu_common::KIU_USA_PROGRAM_ID, true)
            .expect("overlay should be active when enabled");
        assert!(active_overlay_dir(&data, kiu_common::KIU_USA_PROGRAM_ID, false).is_none());
        assert_eq!(
            fs::read(overlay.join("romfs/us/voice/stream/TALK_A01_001.bcstm")).unwrap(),
            b"JP_VOICE_1_LONGER"
        );
        assert!(!overlay.join("romfs/us/stage/ch1.arc").exists());
        assert_eq!(load_meta(&data, kiu_common::KIU_USA_PROGRAM_ID), Some(res.meta));

        // Refuse to delete primary ROM, allow deleting the imported source ROM.
        assert!(delete_source_rom(&primary, Some(&primary)).is_err());
        assert!(delete_source_rom(&undub, Some(&primary)).is_ok());
        assert!(!undub.exists());

        remove_voice_pack(&data, kiu_common::KIU_USA_PROGRAM_ID).unwrap();
        assert!(load_meta(&data, kiu_common::KIU_USA_PROGRAM_ID).is_none());
    }

    #[test]
    fn identical_rom_import_reports_clear_error() {
        let data = temp_dir("identical");
        let bytes = ncch(
            kiu_common::KIU_USA_PROGRAM_ID,
            Some(&[1u8; 16]),
            &[("us/voice/stream/TALK_A01_001.bcstm", b"EN_VOICE")],
        );
        let primary = write("vp-id-a", "usa_a.cxi", &bytes);
        let dup = write("vp-id-b", "usa_b.cxi", &bytes);

        let err = import_voice_pack(
            &data,
            kiu_common::KIU_USA_PROGRAM_ID,
            Some(&primary),
            &dup,
            None,
        )
        .unwrap_err();
        assert!(err.contains("No voice differences found"), "got: {err}");
        assert!(load_meta(&data, kiu_common::KIU_USA_PROGRAM_ID).is_none());
    }

    #[test]
    fn retail_jp_rom_maps_voice_streams_to_usa_and_eur() {
        let data = temp_dir("jp-rom");
        let jp = write(
            "vp-jp",
            "jp.cxi",
            &ncch(
                kiu_common::KIU_JPN_PROGRAM_ID,
                Some(&[9u8; 16]),
                &[
                    ("jp/voice/stream/TALK_A01_001.bcstm", b"JP_STREAM"),
                    ("jp/menu/title.arc", b"JP_MENU_IGNORED"),
                ],
            ),
        );

        let res = import_voice_pack(&data, kiu_common::KIU_EUR_PROGRAM_ID, None, &jp, None)
            .expect("JP ROM import for EU primary should succeed");
        assert_eq!(res.meta.file_count, 1);
        let overlay = active_overlay_dir(&data, kiu_common::KIU_EUR_PROGRAM_ID, true).unwrap();
        assert_eq!(
            fs::read(overlay.join("romfs/eu/voice/stream/TALK_A01_001.bcstm")).unwrap(),
            b"JP_STREAM"
        );
        assert!(!overlay.join("romfs/jp/menu/title.arc").exists());
    }

    #[test]
    fn layerfs_path_normalization_handles_luma_and_region_mapping() {
        assert_eq!(
            normalize_layerfs_voice_path(
                "luma/titles/0004000000030100/romfs/us/voice/stream/TALK_A01_001.bcstm",
                kiu_common::KIU_USA_PROGRAM_ID,
            ),
            Some("us/voice/stream/TALK_A01_001.bcstm".to_owned())
        );
        assert_eq!(
            normalize_layerfs_voice_path(
                "luma/titles/0004000000030100/romfs/us/voice/stream/TALK_A01_001.bcstm",
                kiu_common::KIU_EUR_PROGRAM_ID,
            ),
            Some("eu/voice/stream/TALK_A01_001.bcstm".to_owned())
        );
        assert_eq!(
            normalize_layerfs_voice_path("../escape/romfs/us/voice/x.bcstm", kiu_common::KIU_USA_PROGRAM_ID),
            None
        );
    }

    #[test]
    #[ignore = "requires local roms/Kid Icarus Uprising Undub.cia and USA retail ROM"]
    fn real_undub_cia_validates_and_diffs_cleanly() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let undub = root.join("roms/Kid Icarus Uprising Undub.cia");
        let usa = root.join("roms/Kid Icarus - Uprising (USA) (En,Fr,Es) (Rev 1).cci");
        assert!(undub.is_file(), "missing {}", undub.display());
        assert!(usa.is_file(), "missing {}", usa.display());

        // 1. Direct Undub ROM validation must normalize custom TID (0004000000854200) & product code ('homuhomu').
        let validated = kiu_common::validate_kiu_rom(&undub, "").expect("Undub CIA should validate");
        assert_eq!(validated.program_id(), kiu_common::KIU_USA_PROGRAM_ID);
        assert_eq!(validated.ncch.product_code, "CTR-P-AKDE");
        let code = validated.code().expect("read .code");
        let text_hash = zakuro_core::zakuro_aot::discover::Image::text_hash(&validated.exheader, &code);
        assert_eq!(text_hash, kiu_common::KIU_USA_TEXT_HASH);

        // 2. Voice pack RomFS diff against retail USA ROM must extract only differing files into a temp dir.
        let data = temp_dir("real-undub-cia");
        let res = import_voice_pack(
            &data,
            kiu_common::KIU_USA_PROGRAM_ID,
            Some(&usa),
            &undub,
            None,
        )
        .expect("real undub voice pack extraction should succeed");
        eprintln!(
            "REAL UNDUB DIFF: kind={} files={} size={} ({} bytes) can_delete={}",
            res.meta.source_kind,
            res.meta.file_count,
            format_size(res.meta.size_bytes),
            res.meta.size_bytes,
            res.can_delete_source
        );
        assert!(res.meta.file_count >= 1000, "expected >= 1000 voice files, got {}", res.meta.file_count);
        assert!(res.can_delete_source);

        // 3. Verify LayeredRomFs mounts the extracted pack cleanly over the retail USA ROM!
        let mut base = kiu_common::validate_kiu_rom(&usa, "").expect("load USA ROM");
        let overlay = active_overlay_dir(&data, kiu_common::KIU_USA_PROGRAM_ID, true).unwrap();
        let summary = zakuro_core::mods::lay_with_extra(&mut base, Some(&data), &[overlay]);
        eprintln!(
            "LAYERED OVER USA ROM: replaced={} added={} patched={} removed={}",
            summary.replaced, summary.added, summary.patched, summary.removed
        );
        assert!(summary.replaced >= 1000);
        let _ = fs::remove_dir_all(&data);
    }
}
