//! Desktop Mod & Texture Pack Manager backend:
//! - Smart archive & folder importer (`.zip` pure-Rust, `.7z`/`.rar`/`.tar.*`, `.ips`/`.bps`, folders)
//! - Zero-double-copy staging via same-filesystem `fs::rename` and direct classified folder copies
//! - Online resolver & downloader (GameBanana API v11, GitHub Releases API, direct archive URLs)
//! - Non-blocking background worker (`ModManagerWorker`) with progress reporting and cancellation

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zakuro_core::mods::{self, ModEntry};

/// GameBanana game ID for Kid Icarus: Uprising (3DS).
pub const KIU_GAMEBANANA_GAME_ID: u64 = 6144;

const USER_AGENT: &str = "UprisingRecompiled/0.3.1";
const COPY_BUF_BYTES: usize = 64 * 1024;
const PROGRESS_FILE_STRIDE: usize = 50;
const PROGRESS_BYTE_STRIDE: u64 = 2 * 1024 * 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Public Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ImportProgress {
    pub phase: String,
    pub detail: String,
    pub fraction: Option<f32>,
    pub done_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteModFile {
    pub filename: String,
    pub size_bytes: Option<u64>,
    pub download_url: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRemoteMod {
    pub name: String,
    pub author: String,
    pub version: String,
    pub category: String,
    pub game_name: String,
    pub is_kiu_game: bool,
    pub source_url: String,
    pub files: Vec<RemoteModFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogMod {
    pub id: u64,
    pub model: String,
    pub name: String,
    pub author: String,
    pub category: String,
    pub profile_url: String,
    pub likes: u64,
    pub views: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedModUrl {
    GameBanana {
        model: String,
        id: u64,
    },
    GitHubRelease {
        owner: String,
        repo: String,
        tag: Option<String>,
    },
    DirectArchive {
        url: String,
        filename: String,
    },
}

// ---------------------------------------------------------------------------
// RAII Cleanup Guards
// ---------------------------------------------------------------------------

struct TempDirGuard {
    path: PathBuf,
    armed: bool,
}

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Process / HTTP Helpers
// ---------------------------------------------------------------------------

fn new_command(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn unix_now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn unique_suffix() -> String {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{}-{}", std::process::id(), unix_now_millis(), seq)
}

fn http_get_text(url: &str, timeout_secs: u32, accept: Option<&str>) -> Result<String, String> {
    let mut curl_cmd = new_command("curl");
    curl_cmd.args([
        "-fsSL",
        "--connect-timeout",
        "15",
        "--max-time",
        &timeout_secs.to_string(),
        "-A",
        USER_AGENT,
    ]);
    if let Some(accept) = accept {
        curl_cmd.args(["-H", &format!("Accept: {accept}")]);
    }
    curl_cmd.arg(url);

    match curl_cmd.output() {
        Ok(out) if out.status.success() => String::from_utf8(out.stdout)
            .map_err(|e| format!("Invalid UTF-8 in server response: {e}")),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            Err(if err.is_empty() {
                format!("HTTP request failed ({})", out.status)
            } else {
                err
            })
        }
        Err(_) => {
            let mut wget_cmd = new_command("wget");
            wget_cmd.args([
                "--quiet",
                "--timeout=15",
                &format!("--user-agent={USER_AGENT}"),
            ]);
            if let Some(accept) = accept {
                wget_cmd.arg(format!("--header=Accept: {accept}"));
            }
            wget_cmd.args(["-O", "-", url]);
            let out = wget_cmd
                .output()
                .map_err(|e| format!("Neither curl nor wget is available ({e})"))?;
            if out.status.success() {
                String::from_utf8(out.stdout)
                    .map_err(|e| format!("Invalid UTF-8 in server response: {e}"))
            } else {
                Err(format!("HTTP request failed ({})", out.status))
            }
        }
    }
}

fn check_cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Cancelled".to_owned())
    } else {
        Ok(())
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

// ---------------------------------------------------------------------------
// Archive & Format Detection
// ---------------------------------------------------------------------------

/// Returns `true` if `path` has a supported mod archive or patch file extension.
pub fn is_supported_mod_archive(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    is_supported_archive_name(name)
}

fn is_supported_archive_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".7z")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".rar")
        || lower.ends_with(".ips")
        || lower.ends_with(".bps")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    SevenZipOrRar,
    Tar,
    SinglePatch,
}

fn detect_archive_kind(path: &Path) -> Option<ArchiveKind> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    if name.ends_with(".zip") {
        Some(ArchiveKind::Zip)
    } else if name.ends_with(".7z") || name.ends_with(".rar") {
        Some(ArchiveKind::SevenZipOrRar)
    } else if name.ends_with(".tar.gz") || name.ends_with(".tgz") || name.ends_with(".tar.xz") {
        Some(ArchiveKind::Tar)
    } else if name.ends_with(".ips") || name.ends_with(".bps") {
        Some(ArchiveKind::SinglePatch)
    } else {
        None
    }
}

fn strip_archive_extension(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    for ext in [".tar.gz", ".tar.xz", ".tgz", ".zip", ".7z", ".rar", ".ips", ".bps"] {
        if lower.ends_with(ext) && name.len() > ext.len() {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

// ---------------------------------------------------------------------------
// Archive Extraction
// ---------------------------------------------------------------------------

fn extract_zip(
    src: &Path,
    staging: &Path,
    progress: &dyn Fn(ImportProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let file =
        fs::File::open(src).map_err(|e| format!("Could not open {}: {e}", src.display()))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Could not read ZIP archive: {e}"))?;

    let total_entries = archive.len();
    let mut total_bytes: u64 = 0;
    let mut total_files: usize = 0;

    for i in 0..total_entries {
        check_cancelled(cancel)?;
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("Could not inspect ZIP entry #{i}: {e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(format!(
                "Archive contains unsafe path traversal entry: {}",
                entry.name()
            ));
        };
        if is_macos_junk_path(&rel) || entry.is_symlink() || entry.is_dir() {
            continue;
        }
        total_bytes = total_bytes.saturating_add(entry.size());
        total_files += 1;
    }

    let total_opt = (total_bytes > 0).then_some(total_bytes);
    progress(ImportProgress {
        phase: "Extracting".to_owned(),
        detail: format!("Extracting {total_files} files..."),
        fraction: Some(0.0),
        done_bytes: 0,
        total_bytes: total_opt,
    });

    let mut done_bytes: u64 = 0;
    let mut done_files: usize = 0;
    let mut last_reported_bytes: u64 = 0;
    let mut last_reported_files: usize = 0;
    let mut buf = vec![0u8; COPY_BUF_BYTES];

    for i in 0..total_entries {
        check_cancelled(cancel)?;
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Could not read ZIP entry #{i}: {e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(format!(
                "Archive contains unsafe path traversal entry: {}",
                entry.name()
            ));
        };
        if rel.as_os_str().is_empty() || is_macos_junk_path(&rel) {
            continue;
        }
        if entry.is_symlink() {
            log::warn!("mod_manager: skipping symlink in ZIP: {}", rel.display());
            continue;
        }

        let out_path = staging.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("Could not create directory {}: {e}", out_path.display()))?;
            continue;
        }

        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create directory {}: {e}", parent.display()))?;
        }

        let mut out_file = fs::File::create(&out_path)
            .map_err(|e| format!("Could not create {}: {e}", out_path.display()))?;
        loop {
            check_cancelled(cancel)?;
            let n = entry
                .read(&mut buf)
                .map_err(|e| format!("Error decompressing {}: {e}", rel.display()))?;
            if n == 0 {
                break;
            }
            out_file
                .write_all(&buf[..n])
                .map_err(|e| format!("Error writing {}: {e}", out_path.display()))?;
            done_bytes = done_bytes.saturating_add(n as u64);

            if done_bytes.saturating_sub(last_reported_bytes) >= PROGRESS_BYTE_STRIDE {
                last_reported_bytes = done_bytes;
                last_reported_files = done_files;
                emit_extract_progress(progress, done_files, total_files, done_bytes, total_opt);
            }
        }

        done_files += 1;
        if done_files.saturating_sub(last_reported_files) >= PROGRESS_FILE_STRIDE {
            last_reported_bytes = done_bytes;
            last_reported_files = done_files;
            emit_extract_progress(progress, done_files, total_files, done_bytes, total_opt);
        }
    }

    emit_extract_progress(progress, done_files, total_files, done_bytes, total_opt);
    Ok(())
}

fn emit_extract_progress(
    progress: &dyn Fn(ImportProgress),
    done_files: usize,
    total_files: usize,
    done_bytes: u64,
    total_bytes: Option<u64>,
) {
    let fraction = match total_bytes {
        Some(total) if total > 0 => Some((done_bytes as f32 / total as f32).clamp(0.0, 1.0)),
        _ if total_files > 0 => Some((done_files as f32 / total_files as f32).clamp(0.0, 1.0)),
        _ => None,
    };
    let detail = match total_bytes {
        Some(total) => format!(
            "{done_files}/{total_files} files ({} / {})",
            format_bytes(done_bytes),
            format_bytes(total)
        ),
        None => format!("{done_files}/{total_files} files"),
    };
    progress(ImportProgress {
        phase: "Extracting".to_owned(),
        detail,
        fraction,
        done_bytes,
        total_bytes,
    });
}

fn run_child_cancellable(
    mut cmd: Command,
    label: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut child = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not run {label}: {e}"))?;

    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Cancelled".to_owned());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let mut err = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut err);
                }
                let err = err.trim();
                return Err(if err.is_empty() {
                    format!("{label} failed ({status})")
                } else {
                    format!("{label} failed: {err}")
                });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                let _ = child.kill();
                return Err(format!("Failed waiting for {label}: {e}"));
            }
        }
    }
}

fn command_exists(program: &str) -> bool {
    new_command(program)
        .arg("--help")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

fn extract_7z_or_rar(
    src: &Path,
    staging: &Path,
    progress: &dyn Fn(ImportProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archive");
    progress(ImportProgress {
        phase: "Extracting".to_owned(),
        detail: format!("Extracting {file_name}..."),
        fraction: None,
        done_bytes: 0,
        total_bytes: None,
    });

    for tool in ["7z", "7zz", "7za"] {
        if command_exists(tool) {
            let mut cmd = new_command(tool);
            let mut out_arg = std::ffi::OsString::from("-o");
            out_arg.push(staging.as_os_str());
            cmd.args(["x", "-y"]).arg(out_arg).arg(src);
            return run_child_cancellable(cmd, tool, cancel);
        }
    }

    let mut fallback_tools: Vec<&str> = vec!["bsdtar"];
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        fallback_tools.push("tar");
    }
    for tool in fallback_tools {
        if command_exists(tool) {
            let mut cmd = new_command(tool);
            cmd.arg("-xf").arg(src).arg("-C").arg(staging);
            return run_child_cancellable(cmd, tool, cancel);
        }
    }

    Err(format!(
        "No 7-Zip/RAR extractor is installed to extract '{file_name}'. \
         Install 7-Zip (`7z` or `7zz`), or extract the archive manually and import the extracted folder."
    ))
}

fn extract_tar(
    src: &Path,
    staging: &Path,
    progress: &dyn Fn(ImportProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archive");
    progress(ImportProgress {
        phase: "Extracting".to_owned(),
        detail: format!("Extracting {file_name}..."),
        fraction: None,
        done_bytes: 0,
        total_bytes: None,
    });

    let mut cmd = new_command("tar");
    cmd.arg("-xf").arg(src).arg("-C").arg(staging);
    run_child_cancellable(cmd, "tar", cancel)
}

fn stage_single_patch(src: &Path, staging: &Path) -> Result<(), String> {
    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Patch file has an invalid filename.".to_owned())?;
    let lower = file_name.to_ascii_lowercase();
    let dest = if lower == "code.ips" || lower == "code.bps" {
        let dir = staging.join("exefs");
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Could not create staging exefs dir: {e}"))?;
        dir.join(lower)
    } else {
        let dir = staging.join("romfs_ext");
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Could not create staging romfs_ext dir: {e}"))?;
        dir.join(file_name)
    };
    fs::copy(src, &dest)
        .map_err(|e| format!("Could not copy patch {}: {e}", src.display()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Smart Unwrapper & Classifier
// ---------------------------------------------------------------------------

const KIU_ROMFS_DIRS: &[&str] = &[
    "sound", "info", "menu", "stage", "player", "weapons", "effect", "effects", "demo", "doll",
    "item", "npc", "text", "message", "script", "font", "movie", "model", "layout",
];

const KIU_ROMFS_EXTS: &[&str] = &[
    "bcstm", "bcsar", "zrc", "arc", "szs", "bclim", "bcfnt", "bcwav",
];

const LOOSE_CODE_FILES: &[&str] = &["code.bin", "code.ips", "code.bps"];

#[derive(Debug, Default)]
struct ClassifiedMod {
    textures_dir: Option<PathBuf>,
    romfs_dir: Option<PathBuf>,
    romfs_ext_dir: Option<PathBuf>,
    exefs_dir: Option<PathBuf>,
    loose_exefs_files: Vec<PathBuf>,
    exheader_file: Option<PathBuf>,
    /// True when `romfs_dir` / `textures_dir` also contains loose code/exheader files to exclude.
    romfs_excludes_code: bool,
}

impl ClassifiedMod {
    fn is_empty(&self) -> bool {
        self.textures_dir.is_none()
            && self.romfs_dir.is_none()
            && self.romfs_ext_dir.is_none()
            && self.exefs_dir.is_none()
            && self.loose_exefs_files.is_empty()
            && self.exheader_file.is_none()
    }
}

fn is_macos_junk_path(path: &Path) -> bool {
    for comp in path.components() {
        if let Component::Normal(os) = comp {
            let s = os.to_string_lossy();
            if s == "__MACOSX" || s == ".DS_Store" || s.starts_with("._") {
                return true;
            }
        }
    }
    false
}

fn is_ignorable_wrapper_file(name_lower: &str) -> bool {
    name_lower == ".ds_store"
        || name_lower == "thumbs.db"
        || name_lower == "desktop.ini"
        || name_lower.starts_with("._")
        || name_lower.starts_with("readme")
        || name_lower.starts_with("license")
        || name_lower.starts_with("credits")
        || name_lower.starts_with("changelog")
        || name_lower.ends_with(".txt")
        || name_lower.ends_with(".md")
        || name_lower.ends_with(".url")
}

fn is_title_id_dir(name_lower: &str) -> bool {
    name_lower.len() == 16 && name_lower.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_kiu_romfs_dir_name(name_lower: &str) -> bool {
    KIU_ROMFS_DIRS.contains(&name_lower)
}

fn is_semantic_payload_dir(name_lower: &str) -> bool {
    matches!(name_lower, "textures" | "romfs" | "romfs_ext" | "exefs")
        || is_kiu_romfs_dir_name(name_lower)
}

fn read_dir_entries(dir: &Path) -> Vec<(String, PathBuf, bool)> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf, bool)> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            if name == "__MACOSX" || name == ".DS_Store" || name.starts_with("._") {
                return None;
            }
            let path = e.path();
            let is_dir = path.is_dir();
            Some((name, path, is_dir))
        })
        .collect();
    out.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
    out
}

fn unwrap_single_title_id(dir: PathBuf) -> PathBuf {
    let entries = read_dir_entries(&dir);
    let dirs: Vec<_> = entries.iter().filter(|(_, _, is_dir)| *is_dir).collect();
    let real_files: Vec<_> = entries
        .iter()
        .filter(|(name, _, is_dir)| !*is_dir && !is_ignorable_wrapper_file(&name.to_ascii_lowercase()))
        .collect();
    if real_files.is_empty() && dirs.len() == 1 && is_title_id_dir(&dirs[0].0.to_ascii_lowercase())
    {
        return dirs[0].1.clone();
    }
    dir
}

fn unwrap_root(start: &Path) -> PathBuf {
    let mut cur = start.to_path_buf();
    for _ in 0..12 {
        let entries = read_dir_entries(&cur);
        let dirs: Vec<_> = entries.iter().filter(|(_, _, is_dir)| *is_dir).collect();
        let real_files: Vec<_> = entries
            .iter()
            .filter(|(name, _, is_dir)| {
                !*is_dir && !is_ignorable_wrapper_file(&name.to_ascii_lowercase())
            })
            .collect();

        if !real_files.is_empty() || dirs.len() != 1 {
            break;
        }

        let (ref child_name, ref child_path, _) = dirs[0];
        let lower = child_name.to_ascii_lowercase();

        // Standard 3DS / Citra / Azahar / Luma3DS wrapper layers always unwrap unless
        // `load` has both `textures` and `mods` (handled directly by `classify_dir`).
        if lower == "load" {
            let sub = read_dir_entries(child_path);
            let has_tex = sub
                .iter()
                .any(|(n, _, d)| *d && n.eq_ignore_ascii_case("textures"));
            let has_mods = sub
                .iter()
                .any(|(n, _, d)| *d && n.eq_ignore_ascii_case("mods"));
            if has_tex && has_mods {
                cur = child_path.clone();
                break;
            }
            cur = child_path.clone();
            continue;
        }

        if matches!(lower.as_str(), "sdmc" | "luma" | "titles" | "mods") || is_title_id_dir(&lower)
        {
            cur = child_path.clone();
            continue;
        }

        // Do NOT strip semantic payload folders (`textures`, `romfs`, `romfs_ext`, `exefs`,
        // or KIU RomFS top-level folders like `sound` or `stage`).
        if is_semantic_payload_dir(&lower) {
            break;
        }

        // Arbitrary single-child wrapper folder (e.g. `Kid Icarus Uprising Weapons HD/`).
        cur = child_path.clone();
    }
    cur
}

fn is_texture_filename(name_lower: &str) -> bool {
    name_lower.starts_with("tex1_") && name_lower.ends_with(".png")
}

/// Returns `true` if `dir` looks like a Citra/Azahar texture pack root.
fn is_texture_pack_dir(dir: &Path) -> bool {
    is_texture_pack_dir_rec(dir, 0)
}

fn is_texture_pack_dir_rec(dir: &Path, depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    let entries = read_dir_entries(dir);
    for (name, _, is_dir) in &entries {
        if !*is_dir {
            let lower = name.to_ascii_lowercase();
            if lower == "pack.json" || is_texture_filename(&lower) {
                return true;
            }
        }
    }
    for (_, path, is_dir) in entries {
        if is_dir && is_texture_pack_dir_rec(&path, depth + 1) {
            return true;
        }
    }
    false
}

fn is_unwrapped_kiu_romfs_dir(dir: &Path) -> bool {
    let entries = read_dir_entries(dir);
    for (name, _, is_dir) in &entries {
        if *is_dir && is_kiu_romfs_dir_name(&name.to_ascii_lowercase()) {
            return true;
        }
    }
    contains_romfs_ext_rec(dir, 0)
}

fn contains_romfs_ext_rec(dir: &Path, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    let entries = read_dir_entries(dir);
    for (_, path, is_dir) in entries {
        if is_dir {
            if contains_romfs_ext_rec(&path, depth + 1) {
                return true;
            }
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let ext_lower = ext.to_ascii_lowercase();
            if KIU_ROMFS_EXTS.contains(&ext_lower.as_str()) {
                return true;
            }
        }
    }
    false
}

fn collect_explicit_parts(dir: &Path, out: &mut ClassifiedMod) {
    let entries = read_dir_entries(dir);
    for (name, path, is_dir) in entries {
        let lower = name.to_ascii_lowercase();
        if is_dir {
            match lower.as_str() {
                "textures" if out.textures_dir.is_none() => {
                    out.textures_dir = Some(unwrap_single_title_id(path));
                }
                "romfs" if out.romfs_dir.is_none() => {
                    out.romfs_dir = Some(path);
                }
                "romfs_ext" if out.romfs_ext_dir.is_none() => {
                    out.romfs_ext_dir = Some(path);
                }
                "exefs" if out.exefs_dir.is_none() => {
                    out.exefs_dir = Some(path);
                }
                "mods" => {
                    let sub = unwrap_single_title_id(path);
                    collect_explicit_parts(&sub, out);
                    if out.romfs_dir.is_none()
                        && out.romfs_ext_dir.is_none()
                        && out.exefs_dir.is_none()
                        && is_unwrapped_kiu_romfs_dir(&sub)
                    {
                        out.romfs_dir = Some(sub);
                    }
                }
                "load" => {
                    collect_explicit_parts(&path, out);
                }
                "luma" => {
                    let titles = path.join("titles");
                    if titles.is_dir() {
                        let sub = unwrap_single_title_id(titles);
                        collect_explicit_parts(&sub, out);
                    }
                }
                _ => {}
            }
        } else if LOOSE_CODE_FILES.contains(&lower.as_str()) {
            out.loose_exefs_files.push(path);
        } else if lower == "exheader.bin" && out.exheader_file.is_none() {
            out.exheader_file = Some(path);
        }
    }
}

fn classify_mod_dir(staging_or_src: &Path) -> Result<ClassifiedMod, String> {
    let root = unwrap_root(staging_or_src);
    let mut classified = ClassifiedMod::default();

    collect_explicit_parts(&root, &mut classified);

    // If no explicit `textures/` or `romfs/`/`romfs_ext/` folder was found, inspect `root`
    // directly as either a texture pack or an unwrapped KIU RomFS mod.
    if classified.textures_dir.is_none()
        && classified.romfs_dir.is_none()
        && classified.romfs_ext_dir.is_none()
    {
        if is_texture_pack_dir(&root) {
            classified.textures_dir = Some(root.clone());
            classified.romfs_excludes_code =
                !classified.loose_exefs_files.is_empty() || classified.exheader_file.is_some();
        } else if is_unwrapped_kiu_romfs_dir(&root) {
            classified.romfs_dir = Some(root.clone());
            classified.romfs_excludes_code =
                !classified.loose_exefs_files.is_empty() || classified.exheader_file.is_some();
        }
    }

    if classified.is_empty() {
        let seen: Vec<String> = read_dir_entries(&root)
            .into_iter()
            .take(10)
            .map(|(n, _, is_dir)| if is_dir { format!("{n}/") } else { n })
            .collect();
        let summary = if seen.is_empty() {
            "empty folder/archive".to_owned()
        } else {
            seen.join(", ")
        };
        return Err(format!(
            "Could not recognize a texture pack, RomFS mod, or ExeFS mod (top-level entries: {summary})."
        ));
    }

    Ok(classified)
}

// ---------------------------------------------------------------------------
// pack.json Metadata Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct PackJsonMeta {
    name: String,
    author: String,
    version: String,
    description: String,
}

fn strip_json_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                while chars.next_if(|&ch| ch != '\n').is_some() {}
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for ch in chars.by_ref() {
                    if prev == '*' && ch == '/' {
                        break;
                    }
                    prev = ch;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

fn find_pack_json(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("pack.json");
    if direct.is_file() {
        return Some(direct);
    }
    let mut found: Option<(usize, PathBuf)> = None;
    find_pack_json_rec(dir, 0, &mut found);
    found.map(|(_, p)| p)
}

fn find_pack_json_rec(dir: &Path, depth: usize, best: &mut Option<(usize, PathBuf)>) {
    if depth > 4 {
        return;
    }
    for (name, path, is_dir) in read_dir_entries(dir) {
        if !is_dir && name.eq_ignore_ascii_case("pack.json") {
            let replace = best.as_ref().is_none_or(|(d, _)| depth < *d);
            if replace {
                *best = Some((depth, path));
            }
        } else if is_dir {
            find_pack_json_rec(&path, depth + 1, best);
        }
    }
}

fn read_pack_json_meta(textures_dir: &Path) -> PackJsonMeta {
    let Some(path) = find_pack_json(textures_dir) else {
        return PackJsonMeta::default();
    };
    let Ok(bytes) = fs::read(&path) else {
        return PackJsonMeta::default();
    };
    let text = String::from_utf8_lossy(&bytes);
    let cleaned = strip_json_comments(text.trim_start_matches('\u{feff}'));
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&cleaned) else {
        return PackJsonMeta::default();
    };

    let get_str = |key: &str| -> String {
        match &val[key] {
            serde_json::Value::String(s) => s.trim().to_owned(),
            serde_json::Value::Number(n) => n.to_string(),
            _ => String::new(),
        }
    };

    let author = {
        let a = get_str("author");
        if !a.is_empty() {
            a
        } else if let Some(arr) = val["authors"].as_array() {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            get_str("authors")
        }
    };

    PackJsonMeta {
        name: get_str("name"),
        author,
        version: get_str("version"),
        description: get_str("description"),
    }
}

// ---------------------------------------------------------------------------
// Filesystem Move / Copy / Stats Helpers
// ---------------------------------------------------------------------------

fn count_dir_files_and_bytes(dir: &Path) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    count_rec(dir, &mut files, &mut bytes);
    (files, bytes)
}

fn count_rec(dir: &Path, files: &mut usize, bytes: &mut u64) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.filter_map(Result::ok) {
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.is_dir() {
                count_rec(&path, files, bytes);
            } else if meta.is_file() {
                *files += 1;
                *bytes = bytes.saturating_add(meta.len());
            }
        }
    }
}

fn copy_file_cancellable(
    src: &Path,
    dst: &Path,
    buf: &mut [u8],
    done_bytes: &mut u64,
    last_reported_bytes: &mut u64,
    done_files: usize,
    total_files: usize,
    total_bytes: Option<u64>,
    progress: &dyn Fn(ImportProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    let mut reader =
        fs::File::open(src).map_err(|e| format!("Could not open {}: {e}", src.display()))?;
    let mut writer =
        fs::File::create(dst).map_err(|e| format!("Could not create {}: {e}", dst.display()))?;
    loop {
        check_cancelled(cancel)?;
        let n = reader
            .read(buf)
            .map_err(|e| format!("Error reading {}: {e}", src.display()))?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| format!("Error writing {}: {e}", dst.display()))?;
        *done_bytes = done_bytes.saturating_add(n as u64);
        if done_bytes.saturating_sub(*last_reported_bytes) >= PROGRESS_BYTE_STRIDE {
            *last_reported_bytes = *done_bytes;
            emit_copy_progress(progress, done_files, total_files, *done_bytes, total_bytes);
        }
    }
    Ok(())
}

fn emit_copy_progress(
    progress: &dyn Fn(ImportProgress),
    done_files: usize,
    total_files: usize,
    done_bytes: u64,
    total_bytes: Option<u64>,
) {
    let fraction = match total_bytes {
        Some(total) if total > 0 => Some((done_bytes as f32 / total as f32).clamp(0.0, 1.0)),
        _ if total_files > 0 => Some((done_files as f32 / total_files as f32).clamp(0.0, 1.0)),
        _ => None,
    };
    let detail = match total_bytes {
        Some(total) => format!(
            "Copied {done_files}/{total_files} files ({} / {})",
            format_bytes(done_bytes),
            format_bytes(total)
        ),
        None => format!("Copied {done_files}/{total_files} files"),
    };
    progress(ImportProgress {
        phase: "Copying".to_owned(),
        detail,
        fraction,
        done_bytes,
        total_bytes,
    });
}

#[allow(clippy::too_many_arguments)]
fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    skip_root_code_files: bool,
    buf: &mut [u8],
    done_files: &mut usize,
    last_reported_files: &mut usize,
    done_bytes: &mut u64,
    last_reported_bytes: &mut u64,
    total_files: usize,
    total_bytes: Option<u64>,
    progress: &dyn Fn(ImportProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("Could not create {}: {e}", dst.display()))?;
    for (name, path, is_dir) in read_dir_entries(src) {
        check_cancelled(cancel)?;
        let lower = name.to_ascii_lowercase();
        if skip_root_code_files
            && !is_dir
            && (LOOSE_CODE_FILES.contains(&lower.as_str()) || lower == "exheader.bin")
        {
            continue;
        }
        let target = dst.join(&name);
        if is_dir {
            copy_dir_recursive(
                &path,
                &target,
                false,
                buf,
                done_files,
                last_reported_files,
                done_bytes,
                last_reported_bytes,
                total_files,
                total_bytes,
                progress,
                cancel,
            )?;
        } else {
            copy_file_cancellable(
                &path,
                &target,
                buf,
                done_bytes,
                last_reported_bytes,
                *done_files,
                total_files,
                total_bytes,
                progress,
                cancel,
            )?;
            *done_files += 1;
            if done_files.saturating_sub(*last_reported_files) >= PROGRESS_FILE_STRIDE {
                *last_reported_files = *done_files;
                *last_reported_bytes = *done_bytes;
                emit_copy_progress(progress, *done_files, total_files, *done_bytes, total_bytes);
            }
        }
    }
    Ok(())
}

/// Moves `src` to `dst` using instant same-filesystem `fs::rename`, falling back to
/// recursive copy + remove only if `rename` fails (e.g. across filesystems).
fn move_dir_instant(
    src: &Path,
    dst: &Path,
    skip_root_code_files: bool,
    progress: &dyn Fn(ImportProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }

    if !skip_root_code_files && !dst.exists() {
        // Strip macOS junk at root before rename if present.
        let macosx = src.join("__MACOSX");
        if macosx.is_dir() {
            let _ = fs::remove_dir_all(macosx);
        }
        if fs::rename(src, dst).is_ok() {
            return Ok(());
        }
    }

    // Fallback: move/copy entries individually (still O(1) per top-level subtree when on same FS).
    fs::create_dir_all(dst).map_err(|e| format!("Could not create {}: {e}", dst.display()))?;
    let mut buf = vec![0u8; COPY_BUF_BYTES];
    let (mut done_files, mut last_files, mut done_bytes, mut last_bytes) = (0, 0, 0, 0);
    for (name, path, is_dir) in read_dir_entries(src) {
        check_cancelled(cancel)?;
        let lower = name.to_ascii_lowercase();
        if skip_root_code_files
            && !is_dir
            && (LOOSE_CODE_FILES.contains(&lower.as_str()) || lower == "exheader.bin")
        {
            continue;
        }
        let target = dst.join(&name);
        if !target.exists() && fs::rename(&path, &target).is_ok() {
            continue;
        }
        if is_dir {
            copy_dir_recursive(
                &path,
                &target,
                false,
                &mut buf,
                &mut done_files,
                &mut last_files,
                &mut done_bytes,
                &mut last_bytes,
                0,
                None,
                progress,
                cancel,
            )?;
            let _ = fs::remove_dir_all(&path);
        } else {
            copy_file_cancellable(
                &path,
                &target,
                &mut buf,
                &mut done_bytes,
                &mut last_bytes,
                done_files,
                0,
                None,
                progress,
                cancel,
            )?;
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

fn move_file_instant(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst)
        .map_err(|e| format!("Could not copy {} to {}: {e}", src.display(), dst.display()))?;
    let _ = fs::remove_file(src);
    Ok(())
}

// ---------------------------------------------------------------------------
// Slugify & Unique ID Generation
// ---------------------------------------------------------------------------

fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len().min(48));
    let mut prev_dash = true;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "mod".to_owned()
    } else {
        trimmed
    }
}

fn unique_mod_slug(
    data_dir: &Path,
    program_id: u64,
    base_name: &str,
    existing_ids: &[String],
) -> String {
    let base = slugify(base_name);
    let lib = mods::library_dir(data_dir, program_id);
    let is_taken = |candidate: &str| -> bool {
        existing_ids.iter().any(|id| id == candidate) || lib.join(candidate).exists()
    };
    if !is_taken(&base) {
        return base;
    }
    for n in 2..10_000 {
        let candidate = format!("{base}-{n}");
        if !is_taken(&candidate) {
            return candidate;
        }
    }
    format!("{base}-{}", unique_suffix())
}

fn default_name_from_path(src: &Path) -> String {
    let raw = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Imported Mod");
    let stem = if src.is_dir() {
        raw
    } else {
        strip_archive_extension(raw)
    };
    let cleaned = if stem.contains(' ') {
        stem.trim().to_owned()
    } else {
        stem.replace('_', " ").trim().to_owned()
    };
    if cleaned.is_empty() {
        "Imported Mod".to_owned()
    } else {
        cleaned
    }
}

// ---------------------------------------------------------------------------
// Smart Local Importer
// ---------------------------------------------------------------------------

/// Imports a local mod archive (`.zip`, `.7z`, `.rar`, `.tar.*`), patch (`.ips`, `.bps`),
/// or directory into `mods/<program_id>/library/<slug>/` and registers it in `mods.json`.
pub fn import_local_path(
    data_dir: &Path,
    program_id: u64,
    src: &Path,
    metadata_override: Option<&ResolvedRemoteMod>,
    progress: &dyn Fn(ImportProgress),
    cancel: &AtomicBool,
) -> Result<ModEntry, String> {
    check_cancelled(cancel)?;
    if !src.exists() {
        return Err(format!("Source path does not exist: {}", src.display()));
    }

    let mods_root = mods::dir(data_dir, program_id);
    fs::create_dir_all(&mods_root)
        .map_err(|e| format!("Could not create mods folder {}: {e}", mods_root.display()))?;

    let is_dir_src = src.is_dir();
    let _staging_guard;
    let inspect_root: PathBuf;

    if is_dir_src {
        // Classify directly from `src` without copying into staging (avoids double-copying 3+ GB!).
        _staging_guard = None;
        inspect_root = src.to_path_buf();
    } else {
        let kind = detect_archive_kind(src).ok_or_else(|| {
            format!(
                "Unsupported file format '{}'. Supported formats: .zip, .7z, .rar, .tar.gz, .tgz, .tar.xz, .ips, .bps, or a folder.",
                src.display()
            )
        })?;
        let staging_dir = mods_root.join(format!(".staging-{}", unique_suffix()));
        fs::create_dir_all(&staging_dir)
            .map_err(|e| format!("Could not create staging directory: {e}"))?;
        _staging_guard = Some(TempDirGuard::new(staging_dir.clone()));

        match kind {
            ArchiveKind::Zip => extract_zip(src, &staging_dir, progress, cancel)?,
            ArchiveKind::SevenZipOrRar => extract_7z_or_rar(src, &staging_dir, progress, cancel)?,
            ArchiveKind::Tar => extract_tar(src, &staging_dir, progress, cancel)?,
            ArchiveKind::SinglePatch => stage_single_patch(src, &staging_dir)?,
        }
        inspect_root = staging_dir;
    }

    check_cancelled(cancel)?;
    progress(ImportProgress {
        phase: "Analyzing".to_owned(),
        detail: "Detecting mod structure...".to_owned(),
        fraction: None,
        done_bytes: 0,
        total_bytes: None,
    });

    let classified = classify_mod_dir(&inspect_root)?;

    // Read `pack.json` metadata before moving if textures were found.
    let pack_meta = classified
        .textures_dir
        .as_deref()
        .map(read_pack_json_meta)
        .unwrap_or_default();

    let display_name = metadata_override
        .map(|m| m.name.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| (!pack_meta.name.is_empty()).then(|| pack_meta.name.clone()))
        .unwrap_or_else(|| default_name_from_path(src));

    let author = metadata_override
        .map(|m| m.author.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or(pack_meta.author);

    let version = metadata_override
        .map(|m| m.version.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or(pack_meta.version);

    let description = pack_meta.description;
    let source_url = metadata_override
        .map(|m| m.source_url.clone())
        .unwrap_or_default();

    let mut manifest = mods::load_manifest(data_dir, program_id);
    let existing_ids: Vec<String> = manifest.mods.iter().map(|m| m.id.clone()).collect();
    let slug = unique_mod_slug(data_dir, program_id, &display_name, &existing_ids);
    let final_dir = mods::entry_dir(data_dir, program_id, &slug);

    fs::create_dir_all(&final_dir)
        .map_err(|e| format!("Could not create mod folder {}: {e}", final_dir.display()))?;
    let mut final_guard = TempDirGuard::new(final_dir.clone());

    if is_dir_src {
        // Compute total bytes/files across classified subtrees for smooth copy progress.
        let mut total_files = 0usize;
        let mut total_bytes = 0u64;
        for dir in [
            classified.textures_dir.as_deref(),
            classified.romfs_dir.as_deref(),
            classified.romfs_ext_dir.as_deref(),
            classified.exefs_dir.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let (f, b) = count_dir_files_and_bytes(dir);
            total_files += f;
            total_bytes = total_bytes.saturating_add(b);
        }
        for file in classified
            .loose_exefs_files
            .iter()
            .chain(classified.exheader_file.iter())
        {
            if let Ok(meta) = fs::metadata(file) {
                total_files += 1;
                total_bytes = total_bytes.saturating_add(meta.len());
            }
        }
        let total_opt = (total_bytes > 0).then_some(total_bytes);
        let mut buf = vec![0u8; COPY_BUF_BYTES];
        let (mut done_files, mut last_files, mut done_bytes, mut last_bytes) = (0, 0, 0, 0);

        if let Some(ref tex) = classified.textures_dir {
            copy_dir_recursive(
                tex,
                &final_dir.join("textures"),
                classified.romfs_excludes_code,
                &mut buf,
                &mut done_files,
                &mut last_files,
                &mut done_bytes,
                &mut last_bytes,
                total_files,
                total_opt,
                progress,
                cancel,
            )?;
        }
        if let Some(ref romfs) = classified.romfs_dir {
            copy_dir_recursive(
                romfs,
                &final_dir.join("romfs"),
                classified.romfs_excludes_code,
                &mut buf,
                &mut done_files,
                &mut last_files,
                &mut done_bytes,
                &mut last_bytes,
                total_files,
                total_opt,
                progress,
                cancel,
            )?;
        }
        if let Some(ref romfs_ext) = classified.romfs_ext_dir {
            copy_dir_recursive(
                romfs_ext,
                &final_dir.join("romfs_ext"),
                false,
                &mut buf,
                &mut done_files,
                &mut last_files,
                &mut done_bytes,
                &mut last_bytes,
                total_files,
                total_opt,
                progress,
                cancel,
            )?;
        }
        if let Some(ref exefs) = classified.exefs_dir {
            copy_dir_recursive(
                exefs,
                &final_dir.join("exefs"),
                false,
                &mut buf,
                &mut done_files,
                &mut last_files,
                &mut done_bytes,
                &mut last_bytes,
                total_files,
                total_opt,
                progress,
                cancel,
            )?;
        }
        for code_file in &classified.loose_exefs_files {
            check_cancelled(cancel)?;
            let name = code_file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("code.bin")
                .to_ascii_lowercase();
            copy_file_cancellable(
                code_file,
                &final_dir.join("exefs").join(name),
                &mut buf,
                &mut done_bytes,
                &mut last_bytes,
                done_files,
                total_files,
                total_opt,
                progress,
                cancel,
            )?;
            done_files += 1;
        }
        if let Some(ref exheader) = classified.exheader_file {
            check_cancelled(cancel)?;
            copy_file_cancellable(
                exheader,
                &final_dir.join("exheader.bin"),
                &mut buf,
                &mut done_bytes,
                &mut last_bytes,
                done_files,
                total_files,
                total_opt,
                progress,
                cancel,
            )?;
        }
    } else {
        // Archive was extracted to staging inside `mods/<id>/` -> O(1) instant `fs::rename`!
        progress(ImportProgress {
            phase: "Installing".to_owned(),
            detail: format!("Installing {display_name}..."),
            fraction: Some(0.95),
            done_bytes: 0,
            total_bytes: None,
        });

        // Move loose files first (in case `textures_dir` / `romfs_dir` is the same folder).
        for code_file in &classified.loose_exefs_files {
            check_cancelled(cancel)?;
            let name = code_file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("code.bin")
                .to_ascii_lowercase();
            move_file_instant(code_file, &final_dir.join("exefs").join(name))?;
        }
        if let Some(ref exheader) = classified.exheader_file {
            check_cancelled(cancel)?;
            move_file_instant(exheader, &final_dir.join("exheader.bin"))?;
        }
        if let Some(ref tex) = classified.textures_dir {
            check_cancelled(cancel)?;
            move_dir_instant(
                tex,
                &final_dir.join("textures"),
                classified.romfs_excludes_code,
                progress,
                cancel,
            )?;
        }
        if let Some(ref romfs) = classified.romfs_dir {
            check_cancelled(cancel)?;
            move_dir_instant(
                romfs,
                &final_dir.join("romfs"),
                classified.romfs_excludes_code,
                progress,
                cancel,
            )?;
        }
        if let Some(ref romfs_ext) = classified.romfs_ext_dir {
            check_cancelled(cancel)?;
            move_dir_instant(romfs_ext, &final_dir.join("romfs_ext"), false, progress, cancel)?;
        }
        if let Some(ref exefs) = classified.exefs_dir {
            check_cancelled(cancel)?;
            move_dir_instant(exefs, &final_dir.join("exefs"), false, progress, cancel)?;
        }
    }

    check_cancelled(cancel)?;

    let has_textures = final_dir.join("textures").is_dir();
    let has_romfs = final_dir.join("romfs").is_dir() || final_dir.join("romfs_ext").is_dir();
    let has_exefs = final_dir.join("exefs").is_dir() || final_dir.join("exheader.bin").is_file();
    let (file_count, size_bytes) = count_dir_files_and_bytes(&final_dir);

    let entry = ModEntry {
        id: slug,
        name: display_name,
        enabled: true,
        author,
        version,
        description,
        source_url,
        has_textures,
        has_romfs,
        has_exefs,
        file_count,
        size_bytes,
        installed_at_unix: unix_now_secs(),
    };

    manifest.mods.insert(0, entry.clone());
    mods::save_manifest(data_dir, program_id, &manifest)?;

    // Commit: keep `final_dir` now that manifest is saved.
    final_guard.disarm();
    Ok(entry)
}

// ---------------------------------------------------------------------------
// Loose Mod Migration & Manifest Management
// ---------------------------------------------------------------------------

fn dir_has_any_file(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let (count, _) = count_dir_files_and_bytes(dir);
    count > 0
}

/// Migrates legacy loose mods (`mods/<id>/textures/`, `romfs/`, `romfs_ext/`, `exefs/`,
/// loose `code.*` / `exheader.bin`) into `mods/<id>/library/<slug>/` via instant `fs::rename`.
pub fn migrate_loose_mods(data_dir: &Path, program_id: u64) -> Result<Vec<ModEntry>, String> {
    let mods_root = mods::dir(data_dir, program_id);
    if !mods_root.is_dir() {
        return Ok(Vec::new());
    }

    let mut manifest = mods::load_manifest(data_dir, program_id);
    let mut migrated = Vec::new();
    let noop_progress = |_: ImportProgress| {};
    let never_cancel = AtomicBool::new(false);

    // 1. Loose textures/
    let loose_textures = mods::textures(data_dir, program_id);
    if dir_has_any_file(&loose_textures) {
        let pack_meta = read_pack_json_meta(&loose_textures);
        let name = if !pack_meta.name.is_empty() {
            pack_meta.name
        } else {
            "Imported Texture Pack".to_owned()
        };
        let existing_ids: Vec<String> = manifest.mods.iter().map(|m| m.id.clone()).collect();
        let slug = unique_mod_slug(data_dir, program_id, &name, &existing_ids);
        let entry_dir = mods::entry_dir(data_dir, program_id, &slug);
        fs::create_dir_all(&entry_dir)
            .map_err(|e| format!("Could not create {}: {e}", entry_dir.display()))?;

        move_dir_instant(
            &loose_textures,
            &entry_dir.join("textures"),
            false,
            &noop_progress,
            &never_cancel,
        )?;
        let (file_count, size_bytes) = count_dir_files_and_bytes(&entry_dir);
        let entry = ModEntry {
            id: slug,
            name,
            enabled: true,
            author: pack_meta.author,
            version: pack_meta.version,
            description: pack_meta.description,
            source_url: String::new(),
            has_textures: true,
            has_romfs: false,
            has_exefs: false,
            file_count,
            size_bytes,
            installed_at_unix: unix_now_secs(),
        };
        manifest.mods.push(entry.clone());
        migrated.push(entry);
    }

    // 2. Loose RomFS / ExeFS
    let loose_romfs = mods_root.join("romfs");
    let loose_romfs_ext = mods_root.join("romfs_ext");
    let loose_exefs = mods_root.join("exefs");
    let loose_exheader = mods_root.join("exheader.bin");
    let loose_codes: Vec<PathBuf> = LOOSE_CODE_FILES
        .iter()
        .map(|name| mods_root.join(name))
        .filter(|p| p.is_file())
        .collect();

    let has_loose_romfs = dir_has_any_file(&loose_romfs);
    let has_loose_romfs_ext = dir_has_any_file(&loose_romfs_ext);
    let has_loose_exefs = dir_has_any_file(&loose_exefs);
    let has_loose_exheader = loose_exheader.is_file();

    if has_loose_romfs
        || has_loose_romfs_ext
        || has_loose_exefs
        || has_loose_exheader
        || !loose_codes.is_empty()
    {
        let name = "Imported Game Mod".to_owned();
        let existing_ids: Vec<String> = manifest.mods.iter().map(|m| m.id.clone()).collect();
        let slug = unique_mod_slug(data_dir, program_id, &name, &existing_ids);
        let entry_dir = mods::entry_dir(data_dir, program_id, &slug);
        fs::create_dir_all(&entry_dir)
            .map_err(|e| format!("Could not create {}: {e}", entry_dir.display()))?;

        if has_loose_romfs {
            move_dir_instant(
                &loose_romfs,
                &entry_dir.join("romfs"),
                false,
                &noop_progress,
                &never_cancel,
            )?;
        }
        if has_loose_romfs_ext {
            move_dir_instant(
                &loose_romfs_ext,
                &entry_dir.join("romfs_ext"),
                false,
                &noop_progress,
                &never_cancel,
            )?;
        }
        if has_loose_exefs {
            move_dir_instant(
                &loose_exefs,
                &entry_dir.join("exefs"),
                false,
                &noop_progress,
                &never_cancel,
            )?;
        }
        for code_path in &loose_codes {
            if let Some(fname) = code_path.file_name() {
                move_file_instant(code_path, &entry_dir.join("exefs").join(fname))?;
            }
        }
        if has_loose_exheader {
            move_file_instant(&loose_exheader, &entry_dir.join("exheader.bin"))?;
        }

        let (file_count, size_bytes) = count_dir_files_and_bytes(&entry_dir);
        let entry = ModEntry {
            id: slug,
            name,
            enabled: true,
            author: String::new(),
            version: String::new(),
            description: String::new(),
            source_url: String::new(),
            has_textures: false,
            has_romfs: has_loose_romfs || has_loose_romfs_ext,
            has_exefs: has_loose_exefs || has_loose_exheader || !loose_codes.is_empty(),
            file_count,
            size_bytes,
            installed_at_unix: unix_now_secs(),
        };
        manifest.mods.push(entry.clone());
        migrated.push(entry);
    }

    if !migrated.is_empty() {
        mods::save_manifest(data_dir, program_id, &manifest)?;
    }

    Ok(migrated)
}

/// Removes a mod from `mods.json` and deletes its directory from `library/<mod_id>`.
pub fn remove_mod(data_dir: &Path, program_id: u64, mod_id: &str) -> Result<ModEntry, String> {
    let mut manifest = mods::load_manifest(data_dir, program_id);
    let idx = manifest
        .mods
        .iter()
        .position(|m| m.id == mod_id)
        .ok_or_else(|| format!("Mod '{mod_id}' not found in manifest."))?;
    let removed = manifest.mods.remove(idx);

    let dir = mods::entry_dir(data_dir, program_id, mod_id);
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| format!("Could not remove mod folder {}: {e}", dir.display()))?;
    }

    mods::save_manifest(data_dir, program_id, &manifest)?;
    Ok(removed)
}

/// Enables or disables a mod in `mods.json`.
pub fn set_mod_enabled(
    data_dir: &Path,
    program_id: u64,
    mod_id: &str,
    enabled: bool,
) -> Result<ModEntry, String> {
    let mut manifest = mods::load_manifest(data_dir, program_id);
    let entry = manifest
        .mods
        .iter_mut()
        .find(|m| m.id == mod_id)
        .ok_or_else(|| format!("Mod '{mod_id}' not found in manifest."))?;
    entry.enabled = enabled;
    let updated = entry.clone();
    mods::save_manifest(data_dir, program_id, &manifest)?;
    Ok(updated)
}

/// Moves a mod up (`delta < 0`) or down (`delta > 0`) in priority order.
/// Returns `Ok(true)` if its position changed, `Ok(false)` if already at the boundary.
pub fn move_mod_priority(
    data_dir: &Path,
    program_id: u64,
    mod_id: &str,
    delta: isize,
) -> Result<bool, String> {
    let mut manifest = mods::load_manifest(data_dir, program_id);
    let idx = manifest
        .mods
        .iter()
        .position(|m| m.id == mod_id)
        .ok_or_else(|| format!("Mod '{mod_id}' not found in manifest."))?;
    if manifest.mods.len() <= 1 || delta == 0 {
        return Ok(false);
    }
    let max_idx = (manifest.mods.len() - 1) as isize;
    let target = (idx as isize + delta).clamp(0, max_idx) as usize;
    if target == idx {
        return Ok(false);
    }
    let item = manifest.mods.remove(idx);
    manifest.mods.insert(target, item);
    mods::save_manifest(data_dir, program_id, &manifest)?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Online URL Parser, Resolver, Catalog & Downloader
// ---------------------------------------------------------------------------

fn gamebanana_model_from_segment(seg: &str) -> Option<&'static str> {
    match seg.to_ascii_lowercase().as_str() {
        "mods" | "mod" => Some("Mod"),
        "sounds" | "sound" => Some("Sound"),
        "wips" | "wip" => Some("Wip"),
        "tools" | "tool" => Some("Tool"),
        "guis" | "gui" => Some("Gui"),
        "models" | "model" => Some("Model"),
        "skins" | "skin" => Some("Skin"),
        "maps" | "map" => Some("Map"),
        _ => None,
    }
}

fn sanitize_download_filename(raw: &str) -> String {
    let decoded = raw
        .replace("%20", " ")
        .replace("%28", "(")
        .replace("%29", ")")
        .replace("%2B", "+");
    let cleaned: String = decoded
        .chars()
        .filter(|&c| {
            c != '/'
                && c != '\\'
                && c != '\0'
                && c != ':'
                && c != '*'
                && c != '?'
                && c != '"'
                && c != '<'
                && c != '>'
                && c != '|'
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "mod-download.zip".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Parses a GameBanana URL/shorthand/ID, GitHub repo/release URL, or direct archive URL.
pub fn parse_mod_url(input: &str) -> Result<ParsedModUrl, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err("Enter a GameBanana URL/ID, GitHub URL, or direct archive link.".to_owned());
    }
    if raw.chars().any(char::is_whitespace) {
        return Err("URL cannot contain spaces.".to_owned());
    }

    // Bare numeric GameBanana mod ID (e.g. "734332")
    if raw.bytes().all(|b| b.is_ascii_digit()) {
        let id: u64 = raw
            .parse()
            .map_err(|_| format!("Invalid GameBanana ID: '{raw}'"))?;
        if id == 0 {
            return Err("GameBanana ID must be greater than zero.".to_owned());
        }
        return Ok(ParsedModUrl::GameBanana {
            model: "Mod".to_owned(),
            id,
        });
    }

    // Shorthand: `gb:734332`, `gamebanana:734332`, or `gb:sound:12345`
    let lower = raw.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("gb:")
        .or_else(|| lower.strip_prefix("gamebanana:"))
    {
        let parts: Vec<&str> = rest.split(':').filter(|s| !s.is_empty()).collect();
        let (model, id_str) = match parts.as_slice() {
            [id_str] => ("Mod", *id_str),
            [kind, id_str] => (
                gamebanana_model_from_segment(kind)
                    .ok_or_else(|| format!("Unsupported GameBanana type: '{kind}'"))?,
                *id_str,
            ),
            _ => {
                return Err(
                    "Invalid GameBanana shorthand. Expected e.g. 'gb:734332'.".to_owned(),
                )
            }
        };
        let id: u64 = id_str
            .parse()
            .map_err(|_| format!("Invalid GameBanana ID: '{id_str}'"))?;
        if id == 0 {
            return Err("GameBanana ID must be greater than zero.".to_owned());
        }
        return Ok(ParsedModUrl::GameBanana {
            model: model.to_owned(),
            id,
        });
    }

    // Normalize bare `gamebanana.com/...` or `github.com/...`
    let normalized = if lower.starts_with("http://") || lower.starts_with("https://") {
        raw.to_owned()
    } else if lower.starts_with("gamebanana.com/")
        || lower.starts_with("www.gamebanana.com/")
        || lower.starts_with("github.com/")
        || lower.starts_with("www.github.com/")
    {
        format!("https://{raw}")
    } else {
        return Err(
            "Invalid mod URL. Use https://..., a GameBanana link/ID, or a GitHub release URL."
                .to_owned(),
        );
    };

    let after_scheme = normalized
        .split_once("://")
        .map(|(_, r)| r)
        .ok_or_else(|| "Malformed URL.".to_owned())?;
    let without_fragment = after_scheme.split('#').next().unwrap_or(after_scheme);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);

    let (host_raw, path_raw) = match without_query.split_once('/') {
        Some((h, p)) => (h, p),
        None => (without_query, ""),
    };
    let host = host_raw
        .split(':')
        .next()
        .unwrap_or(host_raw)
        .to_ascii_lowercase();
    if host.is_empty() || !host.contains('.') {
        return Err(format!("Invalid host in URL: '{raw}'"));
    }

    let segments: Vec<&str> = path_raw.split('/').filter(|s| !s.is_empty()).collect();

    // GameBanana
    if host == "gamebanana.com" || host == "www.gamebanana.com" {
        if segments.len() >= 2 {
            if let Some(model) = gamebanana_model_from_segment(segments[0]) {
                if let Ok(id) = segments[1].parse::<u64>() {
                    if id > 0 {
                        return Ok(ParsedModUrl::GameBanana {
                            model: model.to_owned(),
                            id,
                        });
                    }
                }
            }
        }
        return Err(
            "Unrecognized GameBanana URL. Expected e.g. https://gamebanana.com/mods/734332."
                .to_owned(),
        );
    }

    // GitHub
    if host == "github.com" || host == "www.github.com" {
        if segments.len() < 2 {
            return Err(
                "Invalid GitHub URL. Expected https://github.com/<owner>/<repo>.".to_owned(),
            );
        }
        let owner = segments[0].to_owned();
        let repo = segments[1].trim_end_matches(".git").to_owned();
        let rest = &segments[2..];

        // Direct asset download under `/releases/download/.../<archive>`
        if rest.len() >= 3 && rest[0] == "releases" && rest[1] == "download" {
            let last = *rest.last().unwrap_or(&"");
            if is_supported_archive_name(last) {
                let filename = sanitize_download_filename(last);
                return Ok(ParsedModUrl::DirectArchive {
                    url: normalized,
                    filename,
                });
            }
        }

        // Direct archive link like `/archive/refs/tags/v1.0.zip`
        if let Some(last) = rest.last() {
            if is_supported_archive_name(last) {
                let filename = sanitize_download_filename(last);
                return Ok(ParsedModUrl::DirectArchive {
                    url: normalized,
                    filename,
                });
            }
        }

        // Specific release tag `/releases/tag/<tag>`
        if rest.len() >= 3 && rest[0] == "releases" && rest[1] == "tag" {
            return Ok(ParsedModUrl::GitHubRelease {
                owner,
                repo,
                tag: Some(rest[2].to_owned()),
            });
        }

        // Repo root or `/releases` or `/releases/latest`
        return Ok(ParsedModUrl::GitHubRelease {
            owner,
            repo,
            tag: None,
        });
    }

    // Generic direct HTTP(S) download URL
    let filename = segments
        .last()
        .copied()
        .filter(|s| is_supported_archive_name(s))
        .map(sanitize_download_filename)
        .unwrap_or_else(|| "mod-download.zip".to_owned());

    Ok(ParsedModUrl::DirectArchive {
        url: normalized,
        filename,
    })
}

/// Resolves a GameBanana, GitHub, or direct archive URL into downloadable file metadata.
pub fn resolve_mod_url(input: &str) -> Result<ResolvedRemoteMod, String> {
    match parse_mod_url(input)? {
        ParsedModUrl::GameBanana { model, id } => resolve_gamebanana_mod(&model, id),
        ParsedModUrl::GitHubRelease { owner, repo, tag } => {
            resolve_github_release(&owner, &repo, tag.as_deref())
        }
        ParsedModUrl::DirectArchive { url, filename } => {
            let name = default_name_from_path(Path::new(&filename));
            Ok(ResolvedRemoteMod {
                name,
                author: String::new(),
                version: String::new(),
                category: "Direct Download".to_owned(),
                game_name: String::new(),
                is_kiu_game: true,
                source_url: url.clone(),
                files: vec![RemoteModFile {
                    filename,
                    size_bytes: None,
                    download_url: url,
                    description: None,
                }],
            })
        }
    }
}

fn resolve_gamebanana_mod(model: &str, id: u64) -> Result<ResolvedRemoteMod, String> {
    let api_url = format!("https://gamebanana.com/apiv11/{model}/{id}/ProfilePage");
    let body = http_get_text(&api_url, 20, Some("application/json"))?;
    let json: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| format!("Could not parse GameBanana API response: {e}"))?;

    if let Some(err_msg) = json["_sErrorMessage"].as_str() {
        if !err_msg.trim().is_empty() {
            return Err(format!("GameBanana error: {}", err_msg.trim()));
        }
    }

    let name = json["_sName"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("GameBanana {model} #{id} was not found."))?
        .to_owned();

    let author = json["_aSubmitter"]["_sName"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_owned();
    let version = json["_sVersion"].as_str().unwrap_or("").trim().to_owned();
    let category = json["_aCategory"]["_sName"]
        .as_str()
        .or_else(|| json["_aRootCategory"]["_sName"].as_str())
        .unwrap_or("")
        .trim()
        .to_owned();
    let game_id = json["_aGame"]["_idRow"].as_u64().unwrap_or(0);
    let game_name = json["_aGame"]["_sName"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_owned();
    let source_url = json["_sProfileUrl"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("https://gamebanana.com/{}s/{id}", model.to_ascii_lowercase()));

    let mut files = Vec::new();
    if let Some(arr) = json["_aFiles"].as_array() {
        for item in arr {
            let Some(download_url) = item["_sDownloadUrl"].as_str().filter(|s| !s.is_empty())
            else {
                continue;
            };
            let filename = item["_sFile"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(sanitize_download_filename)
                .unwrap_or_else(|| "mod-download.zip".to_owned());
            let size_bytes = item["_nFilesize"].as_u64().filter(|&n| n > 0);
            let description = item["_sDescription"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            files.push(RemoteModFile {
                filename,
                size_bytes,
                download_url: download_url.to_owned(),
                description,
            });
        }
    }

    if files.is_empty() {
        return Err(format!(
            "GameBanana submission '{name}' has no downloadable files."
        ));
    }

    Ok(ResolvedRemoteMod {
        name,
        author,
        version,
        category,
        game_name,
        is_kiu_game: game_id == KIU_GAMEBANANA_GAME_ID,
        source_url,
        files,
    })
}

fn resolve_github_release(
    owner: &str,
    repo: &str,
    tag: Option<&str>,
) -> Result<ResolvedRemoteMod, String> {
    let api_url = match tag {
        Some(t) => format!("https://api.github.com/repos/{owner}/{repo}/releases/tags/{t}"),
        None => format!("https://api.github.com/repos/{owner}/{repo}/releases/latest"),
    };
    let body = http_get_text(&api_url, 20, Some("application/vnd.github+json"))?;
    let json: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| format!("Could not parse GitHub release response: {e}"))?;

    let tag_name = json["tag_name"].as_str().unwrap_or("").trim().to_owned();
    let name = json["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| repo.to_owned());
    let author = json["author"]["login"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(owner)
        .to_owned();
    let source_url = json["html_url"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("https://github.com/{owner}/{repo}/releases"));

    let mut files = Vec::new();
    if let Some(assets) = json["assets"].as_array() {
        for asset in assets {
            let Some(filename) = asset["name"].as_str() else {
                continue;
            };
            if !is_supported_archive_name(filename) {
                continue;
            }
            let Some(download_url) = asset["browser_download_url"]
                .as_str()
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let size_bytes = asset["size"].as_u64().filter(|&n| n > 0);
            let description = asset["label"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            files.push(RemoteModFile {
                filename: sanitize_download_filename(filename),
                size_bytes,
                download_url: download_url.to_owned(),
                description,
            });
        }
    }

    if files.is_empty() {
        return Err(format!(
            "GitHub release for {owner}/{repo} does not contain any supported mod archives (.zip, .7z, .tar.gz, .ips, .bps)."
        ));
    }

    Ok(ResolvedRemoteMod {
        name,
        author,
        version: tag_name,
        category: "GitHub Release".to_owned(),
        game_name: String::new(),
        is_kiu_game: true,
        source_url,
        files,
    })
}

/// Fetches a page of Kid Icarus: Uprising mods & sound packs from GameBanana API v11.
pub fn fetch_gamebanana_kiu_catalog(page: u32) -> Result<Vec<CatalogMod>, String> {
    let page = page.max(1);
    let url = format!(
        "https://gamebanana.com/apiv11/Game/{KIU_GAMEBANANA_GAME_ID}/Subfeed?_nPage={page}&_sSort=default"
    );
    let body = http_get_text(&url, 20, Some("application/json"))?;
    let json: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| format!("Could not parse GameBanana catalog response: {e}"))?;

    let records = json["_aRecords"]
        .as_array()
        .ok_or_else(|| "Unexpected GameBanana catalog payload (missing _aRecords).".to_owned())?;

    let mut items = Vec::new();
    for rec in records {
        let model = rec["_sModelName"].as_str().unwrap_or("");
        if model != "Mod" && model != "Sound" {
            continue;
        }
        let Some(id) = rec["_idRow"].as_u64().filter(|&n| n > 0) else {
            continue;
        };
        let Some(name) = rec["_sName"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let author = rec["_aSubmitter"]["_sName"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_owned();
        let category = rec["_aRootCategory"]["_sName"]
            .as_str()
            .or_else(|| rec["_aCategory"]["_sName"].as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        let profile_url = rec["_sProfileUrl"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "https://gamebanana.com/{}s/{id}",
                    model.to_ascii_lowercase()
                )
            });
        let likes = rec["_nLikeCount"].as_u64().unwrap_or(0);
        let views = rec["_nViewCount"].as_u64().unwrap_or(0);

        items.push(CatalogMod {
            id,
            model: model.to_owned(),
            name: name.to_owned(),
            author,
            category,
            profile_url,
            likes,
            views,
        });
    }

    Ok(items)
}

/// Downloads a resolved remote file with live progress & cancellation, then installs it via
/// [`import_local_path`]. Always cleans up the temporary download file.
pub fn download_and_install_remote(
    data_dir: &Path,
    program_id: u64,
    meta: &ResolvedRemoteMod,
    file: &RemoteModFile,
    progress: &dyn Fn(ImportProgress),
    cancel: &AtomicBool,
) -> Result<ModEntry, String> {
    check_cancelled(cancel)?;

    let mods_root = mods::dir(data_dir, program_id);
    fs::create_dir_all(&mods_root)
        .map_err(|e| format!("Could not create mods folder {}: {e}", mods_root.display()))?;

    let safe_name = sanitize_download_filename(&file.filename);
    let tmp_file = mods_root.join(format!(".download-{}-{safe_name}", unique_suffix()));
    let _tmp_guard = TempFileGuard::new(tmp_file.clone());

    progress(ImportProgress {
        phase: "Downloading".to_owned(),
        detail: format!("Connecting for {safe_name}..."),
        fraction: file.size_bytes.map(|_| 0.0),
        done_bytes: 0,
        total_bytes: file.size_bytes,
    });

    let mut child = new_command("curl")
        .args(["-fSL", "--connect-timeout", "20", "-A", USER_AGENT, "-o"])
        .arg(&tmp_file)
        .arg(&file.download_url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .or_else(|_| {
            new_command("wget")
                .args([
                    "--quiet",
                    "--timeout=20",
                    &format!("--user-agent={USER_AGENT}"),
                    "-O",
                ])
                .arg(&tmp_file)
                .arg(&file.download_url)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
        })
        .map_err(|e| format!("Could not start downloader (curl/wget): {e}"))?;

    let started = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Cancelled".to_owned());
        }

        let done_bytes = fs::metadata(&tmp_file).map(|m| m.len()).unwrap_or(0);
        let elapsed = started.elapsed().as_secs_f64().max(0.05);
        let rate_bytes_per_sec = (done_bytes as f64 / elapsed) as u64;
        let fraction = file
            .size_bytes
            .filter(|&t| t > 0)
            .map(|t| (done_bytes as f32 / t as f32).clamp(0.0, 1.0));
        let detail = match file.size_bytes {
            Some(total) => format!(
                "{} / {} ({}/s)",
                format_bytes(done_bytes),
                format_bytes(total),
                format_bytes(rate_bytes_per_sec)
            ),
            None => format!(
                "{} ({}/s)",
                format_bytes(done_bytes),
                format_bytes(rate_bytes_per_sec)
            ),
        };
        progress(ImportProgress {
            phase: "Downloading".to_owned(),
            detail,
            fraction,
            done_bytes,
            total_bytes: file.size_bytes,
        });

        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    break;
                }
                let mut err = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut err);
                }
                let err = err.trim();
                return Err(if err.is_empty() {
                    format!("Download failed ({status})")
                } else {
                    format!("Download failed: {err}")
                });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(150)),
            Err(e) => {
                let _ = child.kill();
                return Err(format!("Download wait error: {e}"));
            }
        }
    }

    let downloaded_len = fs::metadata(&tmp_file)
        .map_err(|e| format!("Downloaded file missing: {e}"))?
        .len();
    if downloaded_len == 0 {
        return Err("Downloaded file was empty.".to_owned());
    }

    import_local_path(data_dir, program_id, &tmp_file, Some(meta), progress, cancel)
}

// ---------------------------------------------------------------------------
// Non-Blocking Background Worker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum ModWorkerState {
    Idle,
    Busy(ImportProgress),
    ChooseRemoteFile(ResolvedRemoteMod),
}

#[derive(Debug, Clone)]
pub enum ModWorkerEvent {
    Installed(ModEntry),
    CatalogLoaded(Vec<CatalogMod>),
    CatalogError(String),
    Notice(String),
    Error(String),
}

enum JobMsg {
    Progress(ImportProgress),
    ChooseFile(ResolvedRemoteMod),
    Finished(Result<ModEntry, String>),
}

pub struct ModManagerWorker {
    pub state: ModWorkerState,
    pub catalog: Option<Vec<CatalogMod>>,
    pub catalog_loading: bool,
    pub catalog_error: Option<String>,
    pub url_input: String,
    pub pending_delete_id: Option<String>,
    pub romfs_restart_needed: bool,
    job_rx: Option<mpsc::Receiver<JobMsg>>,
    catalog_rx: Option<mpsc::Receiver<Result<Vec<CatalogMod>, String>>>,
    cancel_flag: Option<Arc<AtomicBool>>,
}

impl Default for ModManagerWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl ModManagerWorker {
    pub fn new() -> Self {
        Self {
            state: ModWorkerState::Idle,
            catalog: None,
            catalog_loading: false,
            catalog_error: None,
            url_input: String::new(),
            pending_delete_id: None,
            romfs_restart_needed: false,
            job_rx: None,
            catalog_rx: None,
            cancel_flag: None,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.state, ModWorkerState::Busy(_))
    }

    pub fn cancel(&self) {
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn start_local_import(&mut self, data_dir: PathBuf, program_id: u64, src: PathBuf) {
        if self.is_busy() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let label = src
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("mod")
            .to_owned();
        self.state = ModWorkerState::Busy(ImportProgress {
            phase: "Preparing".to_owned(),
            detail: format!("Importing {label}..."),
            fraction: None,
            done_bytes: 0,
            total_bytes: None,
        });
        self.job_rx = Some(rx);
        self.cancel_flag = Some(Arc::clone(&cancel));

        let spawn = std::thread::Builder::new()
            .name("kiu-mod-import".to_owned())
            .spawn(move || {
                let tx_prog = tx.clone();
                let res = import_local_path(
                    &data_dir,
                    program_id,
                    &src,
                    None,
                    &|p| {
                        let _ = tx_prog.send(JobMsg::Progress(p));
                    },
                    &cancel,
                );
                let _ = tx.send(JobMsg::Finished(res));
            });

        if let Err(err) = spawn {
            self.state = ModWorkerState::Idle;
            self.job_rx = None;
            self.cancel_flag = None;
            log::error!("mod_manager: failed to spawn import thread: {err}");
        }
    }

    pub fn start_url_fetch(&mut self, data_dir: PathBuf, program_id: u64, url: String) {
        if self.is_busy() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        self.state = ModWorkerState::Busy(ImportProgress {
            phase: "Resolving".to_owned(),
            detail: format!("Fetching metadata for {url}..."),
            fraction: None,
            done_bytes: 0,
            total_bytes: None,
        });
        self.job_rx = Some(rx);
        self.cancel_flag = Some(Arc::clone(&cancel));

        let spawn = std::thread::Builder::new()
            .name("kiu-mod-fetch".to_owned())
            .spawn(move || {
                let resolved = match resolve_mod_url(&url) {
                    Ok(meta) => meta,
                    Err(err) => {
                        let _ = tx.send(JobMsg::Finished(Err(err)));
                        return;
                    }
                };
                if cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(JobMsg::Finished(Err("Cancelled".to_owned())));
                    return;
                }
                if resolved.files.len() == 1 {
                    let tx_prog = tx.clone();
                    let res = download_and_install_remote(
                        &data_dir,
                        program_id,
                        &resolved,
                        &resolved.files[0],
                        &|p| {
                            let _ = tx_prog.send(JobMsg::Progress(p));
                        },
                        &cancel,
                    );
                    let _ = tx.send(JobMsg::Finished(res));
                } else {
                    let _ = tx.send(JobMsg::ChooseFile(resolved));
                }
            });

        if let Err(err) = spawn {
            self.state = ModWorkerState::Idle;
            self.job_rx = None;
            self.cancel_flag = None;
            log::error!("mod_manager: failed to spawn URL fetch thread: {err}");
        }
    }

    pub fn start_remote_file_install(
        &mut self,
        data_dir: PathBuf,
        program_id: u64,
        meta: ResolvedRemoteMod,
        file_index: usize,
    ) {
        if self.is_busy() {
            return;
        }
        let Some(file) = meta.files.get(file_index).cloned() else {
            self.state = ModWorkerState::Idle;
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        self.state = ModWorkerState::Busy(ImportProgress {
            phase: "Downloading".to_owned(),
            detail: format!("Starting download of {}...", file.filename),
            fraction: file.size_bytes.map(|_| 0.0),
            done_bytes: 0,
            total_bytes: file.size_bytes,
        });
        self.job_rx = Some(rx);
        self.cancel_flag = Some(Arc::clone(&cancel));

        let spawn = std::thread::Builder::new()
            .name("kiu-mod-download".to_owned())
            .spawn(move || {
                let tx_prog = tx.clone();
                let res = download_and_install_remote(
                    &data_dir,
                    program_id,
                    &meta,
                    &file,
                    &|p| {
                        let _ = tx_prog.send(JobMsg::Progress(p));
                    },
                    &cancel,
                );
                let _ = tx.send(JobMsg::Finished(res));
            });

        if let Err(err) = spawn {
            self.state = ModWorkerState::Idle;
            self.job_rx = None;
            self.cancel_flag = None;
            log::error!("mod_manager: failed to spawn remote install thread: {err}");
        }
    }

    pub fn start_catalog_fetch(&mut self) {
        if self.catalog_loading {
            return;
        }
        self.catalog_loading = true;
        self.catalog_error = None;
        let (tx, rx) = mpsc::channel();
        self.catalog_rx = Some(rx);

        let spawn = std::thread::Builder::new()
            .name("kiu-gb-catalog".to_owned())
            .spawn(move || {
                let _ = tx.send(fetch_gamebanana_kiu_catalog(1));
            });

        if let Err(err) = spawn {
            self.catalog_loading = false;
            self.catalog_rx = None;
            self.catalog_error = Some(format!("Could not start catalog fetch: {err}"));
        }
    }

    pub fn poll(&mut self) -> Vec<ModWorkerEvent> {
        let mut events = Vec::new();

        // Drain active import/download job channel
        let mut clear_job = false;
        if let Some(rx) = &self.job_rx {
            loop {
                match rx.try_recv() {
                    Ok(JobMsg::Progress(prog)) => {
                        self.state = ModWorkerState::Busy(prog);
                    }
                    Ok(JobMsg::ChooseFile(meta)) => {
                        self.state = ModWorkerState::ChooseRemoteFile(meta);
                        clear_job = true;
                        break;
                    }
                    Ok(JobMsg::Finished(Ok(entry))) => {
                        if entry.has_romfs || entry.has_exefs {
                            self.romfs_restart_needed = true;
                        }
                        self.state = ModWorkerState::Idle;
                        events.push(ModWorkerEvent::Installed(entry));
                        clear_job = true;
                        break;
                    }
                    Ok(JobMsg::Finished(Err(err))) => {
                        self.state = ModWorkerState::Idle;
                        if err == "Cancelled" {
                            events.push(ModWorkerEvent::Notice("Import cancelled.".to_owned()));
                        } else {
                            events.push(ModWorkerEvent::Error(err));
                        }
                        clear_job = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.state = ModWorkerState::Idle;
                        events.push(ModWorkerEvent::Error(
                            "Mod worker stopped unexpectedly.".to_owned(),
                        ));
                        clear_job = true;
                        break;
                    }
                }
            }
        }
        if clear_job {
            self.job_rx = None;
            self.cancel_flag = None;
        }

        // Drain GameBanana catalog fetch channel
        let mut clear_catalog = false;
        if let Some(rx) = &self.catalog_rx {
            match rx.try_recv() {
                Ok(Ok(items)) => {
                    self.catalog_loading = false;
                    self.catalog_error = None;
                    self.catalog = Some(items.clone());
                    events.push(ModWorkerEvent::CatalogLoaded(items));
                    clear_catalog = true;
                }
                Ok(Err(err)) => {
                    self.catalog_loading = false;
                    self.catalog_error = Some(err.clone());
                    events.push(ModWorkerEvent::CatalogError(err));
                    clear_catalog = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.catalog_loading = false;
                    let err = "Catalog worker stopped unexpectedly.".to_owned();
                    self.catalog_error = Some(err.clone());
                    events.push(ModWorkerEvent::CatalogError(err));
                    clear_catalog = true;
                }
            }
        }
        if clear_catalog {
            self.catalog_rx = None;
        }

        events
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    const TEST_TID: u64 = 0x0004_0000_0003_0100;

    fn make_temp_workspace(label: &str) -> TempDirGuard {
        let dir = std::env::temp_dir().join(format!(
            "zakuro-mod-mgr-test-{label}-{}",
            unique_suffix()
        ));
        fs::create_dir_all(&dir).expect("create temp test workspace");
        TempDirGuard::new(dir)
    }

    fn write_test_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = fs::File::create(path).expect("create test zip");
        let mut zip = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            zip.start_file(*name, opts).expect("start zip entry");
            zip.write_all(data).expect("write zip entry");
        }
        zip.finish().expect("finish zip");
    }

    #[test]
    fn parse_mod_url_variants() {
        assert_eq!(
            parse_mod_url("https://gamebanana.com/mods/734332").unwrap(),
            ParsedModUrl::GameBanana {
                model: "Mod".to_owned(),
                id: 734332,
            }
        );
        assert_eq!(
            parse_mod_url("https://www.gamebanana.com/mods/734332/?foo=1#bar").unwrap(),
            ParsedModUrl::GameBanana {
                model: "Mod".to_owned(),
                id: 734332,
            }
        );
        assert_eq!(
            parse_mod_url("http://gamebanana.com/sounds/12345/").unwrap(),
            ParsedModUrl::GameBanana {
                model: "Sound".to_owned(),
                id: 12345,
            }
        );
        assert_eq!(
            parse_mod_url("gb:734332").unwrap(),
            ParsedModUrl::GameBanana {
                model: "Mod".to_owned(),
                id: 734332,
            }
        );
        assert_eq!(
            parse_mod_url("gamebanana:734332").unwrap(),
            ParsedModUrl::GameBanana {
                model: "Mod".to_owned(),
                id: 734332,
            }
        );
        assert_eq!(
            parse_mod_url("734332").unwrap(),
            ParsedModUrl::GameBanana {
                model: "Mod".to_owned(),
                id: 734332,
            }
        );
        assert_eq!(
            parse_mod_url("https://github.com/Angle-Brackets/UprisingRecompiled").unwrap(),
            ParsedModUrl::GitHubRelease {
                owner: "Angle-Brackets".to_owned(),
                repo: "UprisingRecompiled".to_owned(),
                tag: None,
            }
        );
        assert_eq!(
            parse_mod_url(
                "https://github.com/Angle-Brackets/UprisingRecompiled/releases/tag/v0.3.1"
            )
            .unwrap(),
            ParsedModUrl::GitHubRelease {
                owner: "Angle-Brackets".to_owned(),
                repo: "UprisingRecompiled".to_owned(),
                tag: Some("v0.3.1".to_owned()),
            }
        );
        assert_eq!(
            parse_mod_url(
                "https://github.com/user/repo/releases/download/v1.0/my_mod.zip"
            )
            .unwrap(),
            ParsedModUrl::DirectArchive {
                url: "https://github.com/user/repo/releases/download/v1.0/my_mod.zip".to_owned(),
                filename: "my_mod.zip".to_owned(),
            }
        );
        assert_eq!(
            parse_mod_url("https://cdn.example.org/files/weapons_hd.zip?token=abc").unwrap(),
            ParsedModUrl::DirectArchive {
                url: "https://cdn.example.org/files/weapons_hd.zip?token=abc".to_owned(),
                filename: "weapons_hd.zip".to_owned(),
            }
        );

        assert!(parse_mod_url("").is_err());
        assert!(parse_mod_url("not a url").is_err());
        assert!(parse_mod_url("ftp://example.com/mod.zip").is_err());
        assert!(parse_mod_url("0").is_err());
        assert!(parse_mod_url("https://gamebanana.com/games/6144").is_err());
    }

    #[test]
    fn supported_archive_extensions() {
        assert!(is_supported_mod_archive(Path::new("pack.ZIP")));
        assert!(is_supported_mod_archive(Path::new("pack.7z")));
        assert!(is_supported_mod_archive(Path::new("pack.tar.gz")));
        assert!(is_supported_mod_archive(Path::new("pack.TGZ")));
        assert!(is_supported_mod_archive(Path::new("pack.tar.xz")));
        assert!(is_supported_mod_archive(Path::new("pack.rar")));
        assert!(is_supported_mod_archive(Path::new("code.ips")));
        assert!(is_supported_mod_archive(Path::new("code.BPS")));
        assert!(!is_supported_mod_archive(Path::new("readme.txt")));
        assert!(!is_supported_mod_archive(Path::new("image.png")));
    }

    #[test]
    fn import_nested_texture_pack_zip() {
        let ws = make_temp_workspace("tex-zip");
        let data_dir = ws.path.join("data");
        let zip_path = ws.path.join("Weapons HD (1.4.2).zip");
        let pack_json = br#"{
            // Citra/Azahar style comments
            "author": "PitArtist",
            "version": "1.4.2",
            "description": "High-res weapons",
            /* block comment */
            "options": { "use_new_hash": true }
        }"#;
        write_test_zip(
            &zip_path,
            &[
                ("Outer/Inner/pack.json", pack_json),
                (
                    "Outer/Inner/effects/tex1_8x8_00000000000000AA_13_mip0.png",
                    b"PNGDATA",
                ),
            ],
        );

        let cancel = AtomicBool::new(false);
        let entry = import_local_path(&data_dir, TEST_TID, &zip_path, None, &|_| {}, &cancel)
            .expect("import texture pack");

        assert!(entry.has_textures);
        assert!(!entry.has_romfs);
        assert!(!entry.has_exefs);
        assert!(entry.enabled);
        assert_eq!(entry.author, "PitArtist");
        assert_eq!(entry.version, "1.4.2");
        assert_eq!(entry.description, "High-res weapons");
        assert_eq!(entry.file_count, 2);

        let installed_dir = mods::entry_dir(&data_dir, TEST_TID, &entry.id);
        assert!(installed_dir.join("textures/pack.json").is_file());
        assert!(installed_dir
            .join("textures/effects/tex1_8x8_00000000000000AA_13_mip0.png")
            .is_file());
    }

    #[test]
    fn import_explicit_romfs_zip() {
        let ws = make_temp_workspace("explicit-romfs");
        let data_dir = ws.path.join("data");
        let zip_path = ws.path.join("bgm_overhaul.zip");
        write_test_zip(
            &zip_path,
            &[
                ("README.txt", b"Enjoy the music!"),
                ("MyMusicMod/romfs/sound/stream/bgm.bcstm", b"BCSTM"),
            ],
        );

        let cancel = AtomicBool::new(false);
        let entry = import_local_path(&data_dir, TEST_TID, &zip_path, None, &|_| {}, &cancel)
            .expect("import explicit romfs");

        assert!(!entry.has_textures);
        assert!(entry.has_romfs);
        assert!(!entry.has_exefs);
        let installed_dir = mods::entry_dir(&data_dir, TEST_TID, &entry.id);
        assert!(installed_dir.join("romfs/sound/stream/bgm.bcstm").is_file());
    }

    #[test]
    fn import_unwrapped_romfs_zip() {
        let ws = make_temp_workspace("unwrapped-romfs");
        let data_dir = ws.path.join("data");
        let zip_path = ws.path.join("bgm_unwrapped.zip");
        write_test_zip(&zip_path, &[("sound/stream/bgm.bcstm", b"BCSTM")]);

        let cancel = AtomicBool::new(false);
        let entry = import_local_path(&data_dir, TEST_TID, &zip_path, None, &|_| {}, &cancel)
            .expect("import unwrapped romfs");

        assert!(entry.has_romfs);
        assert!(!entry.has_textures);
        let installed_dir = mods::entry_dir(&data_dir, TEST_TID, &entry.id);
        assert!(installed_dir.join("romfs/sound/stream/bgm.bcstm").is_file());
    }

    #[test]
    fn import_hybrid_mod_zip() {
        let ws = make_temp_workspace("hybrid-zip");
        let data_dir = ws.path.join("data");
        let zip_path = ws.path.join("complete_overhaul.zip");
        write_test_zip(
            &zip_path,
            &[
                (
                    "Overhaul/textures/tex1_16x16_1234567890ABCDEF_0.png",
                    b"PNG",
                ),
                ("Overhaul/romfs/sound/stream/bgm.bcstm", b"BCSTM"),
                ("Overhaul/exefs/code.ips", b"PATCHEOF"),
            ],
        );

        let cancel = AtomicBool::new(false);
        let entry = import_local_path(&data_dir, TEST_TID, &zip_path, None, &|_| {}, &cancel)
            .expect("import hybrid mod");

        assert!(entry.has_textures);
        assert!(entry.has_romfs);
        assert!(entry.has_exefs);
        let installed_dir = mods::entry_dir(&data_dir, TEST_TID, &entry.id);
        assert!(installed_dir
            .join("textures/tex1_16x16_1234567890ABCDEF_0.png")
            .is_file());
        assert!(installed_dir.join("romfs/sound/stream/bgm.bcstm").is_file());
        assert!(installed_dir.join("exefs/code.ips").is_file());
    }

    #[test]
    fn import_rejects_zip_slip() {
        let ws = make_temp_workspace("zip-slip");
        let data_dir = ws.path.join("data");
        let zip_path = ws.path.join("evil.zip");
        write_test_zip(
            &zip_path,
            &[
                ("../../evil.txt", b"pwned"),
                ("romfs/sound/stream/bgm.bcstm", b"BCSTM"),
            ],
        );

        let cancel = AtomicBool::new(false);
        let res = import_local_path(&data_dir, TEST_TID, &zip_path, None, &|_| {}, &cancel);
        assert!(res.is_err(), "Zip Slip archive must be rejected");
        assert!(!ws.path.join("evil.txt").exists());
        assert!(!data_dir.join("evil.txt").exists());
    }

    #[test]
    fn migrate_loose_mods_moves_textures_and_romfs() {
        let ws = make_temp_workspace("migrate-loose");
        let data_dir = ws.path.join("data");
        let mods_dir = mods::dir(&data_dir, TEST_TID);
        fs::create_dir_all(mods_dir.join("textures")).unwrap();
        fs::write(
            mods_dir.join("textures/pack.json"),
            r#"{"name": "Legacy HD", "author": "LegacyDev", "version": "1.0"}"#,
        )
        .unwrap();
        fs::write(
            mods_dir.join("textures/tex1_8x8_0000000000000001_0.png"),
            b"PNG",
        )
        .unwrap();
        fs::create_dir_all(mods_dir.join("romfs/sound")).unwrap();
        fs::write(mods_dir.join("romfs/sound/test.bcstm"), b"AUDIO").unwrap();
        fs::write(mods_dir.join("code.ips"), b"PATCHEOF").unwrap();

        let migrated = migrate_loose_mods(&data_dir, TEST_TID).expect("migrate loose mods");
        assert_eq!(migrated.len(), 2);

        let tex_entry = migrated.iter().find(|m| m.has_textures).expect("tex entry");
        assert_eq!(tex_entry.name, "Legacy HD");
        assert_eq!(tex_entry.author, "LegacyDev");
        assert!(mods::entry_dir(&data_dir, TEST_TID, &tex_entry.id)
            .join("textures/pack.json")
            .is_file());
        assert!(!mods_dir.join("textures").exists());

        let romfs_entry = migrated.iter().find(|m| m.has_romfs).expect("romfs entry");
        assert!(romfs_entry.has_exefs);
        let romfs_dir = mods::entry_dir(&data_dir, TEST_TID, &romfs_entry.id);
        assert!(romfs_dir.join("romfs/sound/test.bcstm").is_file());
        assert!(romfs_dir.join("exefs/code.ips").is_file());
        assert!(!mods_dir.join("romfs").exists());
        assert!(!mods_dir.join("code.ips").exists());

        let manifest = mods::load_manifest(&data_dir, TEST_TID);
        assert_eq!(manifest.mods.len(), 2);
    }

    #[test]
    fn manifest_enable_reorder_remove() {
        let ws = make_temp_workspace("manifest-ops");
        let data_dir = ws.path.join("data");
        let zip_a = ws.path.join("mod_a.zip");
        let zip_b = ws.path.join("mod_b.zip");
        write_test_zip(&zip_a, &[("romfs/sound/a.bcstm", b"A")]);
        write_test_zip(&zip_b, &[("romfs/sound/b.bcstm", b"B")]);

        let cancel = AtomicBool::new(false);
        let a = import_local_path(&data_dir, TEST_TID, &zip_a, None, &|_| {}, &cancel).unwrap();
        let b = import_local_path(&data_dir, TEST_TID, &zip_b, None, &|_| {}, &cancel).unwrap();

        // Newly installed mod is inserted at index 0: [b, a]
        let m = mods::load_manifest(&data_dir, TEST_TID);
        assert_eq!(m.mods[0].id, b.id);
        assert_eq!(m.mods[1].id, a.id);

        // Toggle enabled
        let toggled = set_mod_enabled(&data_dir, TEST_TID, &b.id, false).unwrap();
        assert!(!toggled.enabled);
        assert!(!mods::load_manifest(&data_dir, TEST_TID).mods[0].enabled);

        // Priority reorder: move `a` up -> [a, b]
        assert!(move_mod_priority(&data_dir, TEST_TID, &a.id, -1).unwrap());
        let m = mods::load_manifest(&data_dir, TEST_TID);
        assert_eq!(m.mods[0].id, a.id);
        assert_eq!(m.mods[1].id, b.id);
        // Moving `a` further up is a no-op
        assert!(!move_mod_priority(&data_dir, TEST_TID, &a.id, -1).unwrap());

        // Remove `b`
        let removed = remove_mod(&data_dir, TEST_TID, &b.id).unwrap();
        assert_eq!(removed.id, b.id);
        assert!(!mods::entry_dir(&data_dir, TEST_TID, &b.id).exists());
        assert_eq!(mods::load_manifest(&data_dir, TEST_TID).mods.len(), 1);
    }

    #[test]
    #[ignore = "live end-to-end test using GameBanana API, local 2.8GB Weapons HD zip, and real KIU ROM"]
    fn real_mods_e2e() {
        let ws = make_temp_workspace("real-e2e");
        let data_dir = ws.path.join("data");
        let cancel = AtomicBool::new(false);

        // 1. Live GameBanana KIU catalog
        let catalog = fetch_gamebanana_kiu_catalog(1).expect("fetch GameBanana KIU catalog");
        println!("GameBanana KIU catalog ({} entries):", catalog.len());
        for c in &catalog {
            println!("  [{}] #{} {} by {} ({})", c.model, c.id, c.name, c.author, c.category);
        }
        assert!(catalog.iter().any(|c| c.id == 734332), "CD Quality Soundtrack must appear in catalog");

        // 2. Live GameBanana resolution of #734332 (CD Quality Soundtrack)
        let soundtrack = resolve_mod_url("https://gamebanana.com/mods/734332").expect("resolve 734332");
        println!(
            "Resolved #734332: '{}' by {} v{} (kiu={}, {} file(s))",
            soundtrack.name, soundtrack.author, soundtrack.version, soundtrack.is_kiu_game, soundtrack.files.len()
        );
        assert!(soundtrack.is_kiu_game);
        assert!(!soundtrack.files.is_empty());

        // 3. Live download + install of #248300 (Dark Pit Over Pit, 4.3MB Luma zip) & overlay onto real KIU ROM
        let dark_pit = resolve_mod_url("https://gamebanana.com/mods/248300").expect("resolve 248300");
        println!(
            "Downloading #248300 '{}' ({})...",
            dark_pit.name, dark_pit.files[0].filename
        );
        let dp_entry = download_and_install_remote(
            &data_dir,
            TEST_TID,
            &dark_pit,
            &dark_pit.files[0],
            &|_| {},
            &cancel,
        )
        .expect("install Dark Pit Over Pit");
        println!(
            "Installed '{}': id={}, romfs={}, textures={}, exefs={}, files={}, bytes={}",
            dp_entry.name, dp_entry.id, dp_entry.has_romfs, dp_entry.has_textures, dp_entry.has_exefs, dp_entry.file_count, dp_entry.size_bytes
        );
        assert!(dp_entry.has_romfs, "Dark Pit Over Pit should be classified as RomFS");

        let rom_path = Path::new("/home/ankitjoju/.local/share/zakuro/game/kid_icarus_uprising.cci");
        if rom_path.is_file() {
            let mut title = zakuro_fs::Title::load(rom_path).expect("load real KIU ROM");
            let summary = mods::lay(&mut title, Some(&data_dir));
            println!("Real ROM LayeredFS summary for Dark Pit Over Pit: {summary:?}");
            assert!(summary.replaced > 0 || summary.added > 0, "Dark Pit mod must replace/add real ROM files");
        }

        // 4. Real local 2.8GB Weapons HD zip import + Pack::open_many verification
        let hd_zip = Path::new("/home/ankitjoju/Downloads/Kid Icarus Uprising Weapons HD (1.4.2).zip");
        if hd_zip.is_file() {
            let t0 = Instant::now();
            let progress_ticks = AtomicU64::new(0);
            let hd_entry = import_local_path(
                &data_dir,
                TEST_TID,
                hd_zip,
                None,
                &|_| {
                    progress_ticks.fetch_add(1, Ordering::Relaxed);
                },
                &cancel,
            )
            .expect("import 2.8GB Weapons HD zip");
            println!(
                "Imported 2.8GB zip in {:.2?} ({} progress ticks): name='{}', author='{}', version='{}', textures={}, files={}, bytes={}",
                t0.elapsed(), progress_ticks.load(Ordering::Relaxed), hd_entry.name, hd_entry.author, hd_entry.version, hd_entry.has_textures, hd_entry.file_count, hd_entry.size_bytes
            );
            assert!(hd_entry.has_textures);
            assert_eq!(hd_entry.author, "simplysanatori");
            assert_eq!(hd_entry.version, "1.4.2");

            let tex_dirs = mods::active_texture_dirs(&data_dir, TEST_TID);
            let pack = zakuro_gpu::pack::Pack::open_many(&tex_dirs).expect("open stacked texture pack");
            println!("Pack::open_many loaded {} pictures!", pack.picture_count());
            assert_eq!(pack.picture_count(), 9706);
        }
    }
}
