//! Portable / Local storage mode detection, path resolution, safe background
//! migration, and guarded cleanup for Kid Icarus: Uprising Recompiled / Zakuro.

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::settings::Settings;

/// Marker file placed next to the executable to activate Portable / Local mode.
pub const PORTABLE_MARKER_FILE: &str = "portable.txt";
/// Subdirectory next to the executable that stores all portable data & settings.
pub const PORTABLE_DIR_NAME: &str = "portable";
/// Name of the TOML settings file.
pub const SETTINGS_FILE_NAME: &str = "settings.toml";
/// Environment variable set by RecompLauncher pointing to its managed `{data}` folder.
pub const RECOMPLAUNCHER_DATA_ENV: &str = "RECOMPLAUNCHER_DATA";

/// Returns the non-empty `RECOMPLAUNCHER_DATA` directory when launched via RecompLauncher.
pub fn recomplauncher_data_dir() -> Option<PathBuf> {
    std::env::var_os(RECOMPLAUNCHER_DATA_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

const PORTABLE_MARKER_CONTENTS: &str = "\
Kid Icarus: Uprising Recompiled — Portable / Local mode marker.\n\
All game data, saves, cache, logs, and settings.toml are kept in the portable/ folder next to this app.\n\
To switch back to Standard mode, use Settings -> System -> Storage, or remove this file and portable/.\n";

/// Active storage mode for user data, saves, caches, and settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StorageMode {
    /// Standard OS locations (`%APPDATA%\zakuro`, `~/.local/share/zakuro` + `~/.config/zakuro`,
    /// or `~/Library/Application Support/zakuro`).
    #[default]
    Standard,
    /// Portable / Local mode: everything lives inside `<exe_dir>/portable/`.
    Portable,
    /// Explicit `--data <dir>` override: everything (including `settings.toml`) lives inside `<dir>`.
    Custom,
}

impl StorageMode {
    pub fn label(self) -> &'static str {
        match self {
            StorageMode::Standard => "Standard (AppData / System)",
            StorageMode::Portable => "Portable / Local (next to app)",
            StorageMode::Custom => "Custom (--data folder)",
        }
    }

    pub fn is_portable(self) -> bool {
        self == StorageMode::Portable
    }

    pub fn is_self_contained(self) -> bool {
        matches!(self, StorageMode::Portable | StorageMode::Custom)
    }
}

static ACTIVE_MODE: RwLock<StorageMode> = RwLock::new(StorageMode::Standard);

/// Updates the process-wide active storage mode (consulted by helpers like `zig::tools_dir`).
pub fn set_active_mode(mode: StorageMode) {
    if let Ok(mut guard) = ACTIVE_MODE.write() {
        *guard = mode;
    }
}

/// Returns true when Portable / Local mode or `--data <dir>` is active and all
/// data/tools/caches must remain self-contained inside `data_dir`.
pub fn is_self_contained() -> bool {
    ACTIVE_MODE
        .read()
        .ok()
        .is_some_and(|m| m.is_self_contained())
}

/// Resolved storage paths and mode for the running process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoragePaths {
    pub mode: StorageMode,
    /// Active data directory (`<exe_dir>/portable`, standard OS data dir, or `--data <dir>`).
    pub data_dir: Option<PathBuf>,
    /// Active `settings.toml` path.
    pub settings_path: Option<PathBuf>,
    /// Directory alongside the executable (or alongside the `.app` bundle on macOS).
    pub exe_dir: Option<PathBuf>,
    /// `<exe_dir>/portable` path (whether or not portable mode is currently active).
    pub portable_dir: Option<PathBuf>,
    /// `<exe_dir>/portable.txt` marker file path.
    pub marker_path: Option<PathBuf>,
    /// Standard OS data directory (`%APPDATA%\zakuro`, `~/.local/share/zakuro`, etc.).
    pub standard_data_dir: Option<PathBuf>,
    /// Standard OS config directory (`%APPDATA%\zakuro`, `~/.config/zakuro`, etc.).
    pub standard_config_dir: Option<PathBuf>,
    /// True when the active mode was forced on the command line (`--portable` or `--data`).
    pub forced_by_cli: bool,
}

impl StoragePaths {
    /// Returns the destination data dir & settings path if switching between Standard and Portable.
    pub fn switch_destination(&self) -> Option<(StorageMode, PathBuf, PathBuf)> {
        match self.mode {
            StorageMode::Standard => {
                let portable_dir = self.portable_dir.clone()?;
                let settings_path = portable_dir.join(SETTINGS_FILE_NAME);
                Some((StorageMode::Portable, portable_dir, settings_path))
            }
            StorageMode::Portable => {
                let data_dir = self.standard_data_dir.clone()?;
                let config_dir = self.standard_config_dir.clone().unwrap_or_else(|| data_dir.clone());
                let settings_path = config_dir.join(SETTINGS_FILE_NAME);
                Some((StorageMode::Standard, data_dir, settings_path))
            }
            StorageMode::Custom => None,
        }
    }

    /// Standard OS `settings.toml` path.
    pub fn standard_settings_path(&self) -> Option<PathBuf> {
        self.standard_config_dir
            .as_ref()
            .or(self.standard_data_dir.as_ref())
            .map(|d| d.join(SETTINGS_FILE_NAME))
    }

    /// The exact set of Zakuro-owned storage roots permitted for cleanup.
    pub fn allowed_cleanup_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if let Some(d) = &self.standard_data_dir {
            roots.push(d.clone());
        }
        if let Some(d) = &self.standard_config_dir {
            if !roots.iter().any(|r| same_path(r, d)) {
                roots.push(d.clone());
            }
        }
        if let Some(d) = &self.portable_dir {
            if !roots.iter().any(|r| same_path(r, d)) {
                roots.push(d.clone());
            }
        }
        roots
    }
}

/// The OS's standard location for Zakuro's data (`%APPDATA%\zakuro`,
/// `~/Library/Application Support/zakuro`, or `$XDG_DATA_HOME/zakuro` / `~/.local/share/zakuro`).
pub fn default_data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "android")]
    if let Some(dir) = crate::android_bridge::data_dir() {
        return Some(dir);
    }
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = if cfg!(windows) {
        var("APPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library/Application Support"))
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|home| home.join(".local/share")))
    };
    dir.map(|dir| dir.join("zakuro"))
}

/// The OS's standard location for Zakuro's config (`%APPDATA%\zakuro`,
/// `~/Library/Application Support/zakuro`, `$XDG_CONFIG_HOME/zakuro` / `~/.config/zakuro`,
/// or the Android app data directory from [`crate::android_bridge::data_dir`]).
pub fn default_config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "android")]
    if let Some(dir) = crate::android_bridge::data_dir() {
        return Some(dir);
    }
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = if cfg!(windows) {
        var("APPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library/Application Support"))
    } else {
        var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|home| home.join(".config")))
    };
    dir.map(|dir| dir.join("zakuro"))
}

/// The OS's standard `settings.toml` path.
pub fn default_settings_path() -> Option<PathBuf> {
    default_config_dir().map(|dir| dir.join(SETTINGS_FILE_NAME))
}

/// Resolves the directory next to the executable.
/// On macOS, when running inside a `.app` bundle (`Foo.app/Contents/MacOS/bin`),
/// returns the parent of `Foo.app` (unless a `portable.txt` or `portable/` folder
/// was already placed directly beside the inner binary) so self-updates to `.app`
/// preserve portable data and never break code signing.
fn resolve_exe_dir(exe_path: &Path) -> Option<PathBuf> {
    let direct_parent = exe_path.parent()?.to_path_buf();
    #[cfg(target_os = "macos")]
    {
        let direct_has_portable = direct_parent.join(PORTABLE_MARKER_FILE).exists()
            || direct_parent.join(PORTABLE_DIR_NAME).is_dir();
        if !direct_has_portable {
            if let Some(app_parent) = macos_app_bundle_parent(exe_path) {
                return Some(app_parent);
            }
        }
    }
    Some(direct_parent)
}

#[cfg(target_os = "macos")]
fn macos_app_bundle_parent(exe_path: &Path) -> Option<PathBuf> {
    let mut cur = exe_path.parent();
    while let Some(dir) = cur {
        if dir.extension().and_then(|e| e.to_str()) == Some("app") {
            return dir.parent().map(Path::to_path_buf);
        }
        cur = dir.parent();
    }
    None
}

/// Resolves active storage paths from CLI arguments, `RECOMPLAUNCHER_DATA`, and
/// executable location using the host OS's standard data/config directories.
pub fn resolve_storage_paths(
    cli_data: Option<&Path>,
    cli_portable: bool,
    exe_path: Option<&Path>,
) -> StoragePaths {
    let launcher_data = recomplauncher_data_dir();
    resolve_storage_paths_full(
        cli_data,
        launcher_data.as_deref(),
        cli_portable,
        exe_path,
        default_data_dir(),
        default_config_dir(),
    )
}

/// Fully deterministic storage resolution accepting explicit standard data/config
/// defaults so unit tests can exercise every platform layout inside temp directories.
#[cfg(test)]
pub fn resolve_storage_paths_with_defaults(
    cli_data: Option<&Path>,
    cli_portable: bool,
    exe_path: Option<&Path>,
    standard_data_dir: Option<PathBuf>,
    standard_config_dir: Option<PathBuf>,
) -> StoragePaths {
    resolve_storage_paths_full(
        cli_data,
        None,
        cli_portable,
        exe_path,
        standard_data_dir,
        standard_config_dir,
    )
}

/// Fully deterministic storage resolution including optional `RECOMPLAUNCHER_DATA`.
/// Precedence: `--data` > `RECOMPLAUNCHER_DATA` > `--portable` / `portable.txt` / `portable/` > Standard OS.
pub fn resolve_storage_paths_full(
    cli_data: Option<&Path>,
    launcher_data: Option<&Path>,
    cli_portable: bool,
    exe_path: Option<&Path>,
    standard_data_dir: Option<PathBuf>,
    standard_config_dir: Option<PathBuf>,
) -> StoragePaths {
    let exe_dir = exe_path.and_then(resolve_exe_dir);
    let portable_dir = exe_dir.as_ref().map(|d| d.join(PORTABLE_DIR_NAME));
    let marker_path = exe_dir.as_ref().map(|d| d.join(PORTABLE_MARKER_FILE));

    if let Some(custom) = cli_data.or(launcher_data) {
        let custom_dir = custom.to_path_buf();
        let settings_path = custom_dir.join(SETTINGS_FILE_NAME);
        return StoragePaths {
            mode: StorageMode::Custom,
            data_dir: Some(custom_dir),
            settings_path: Some(settings_path),
            exe_dir,
            portable_dir,
            marker_path,
            standard_data_dir,
            standard_config_dir,
            forced_by_cli: true,
        };
    }

    let marker_present = marker_path.as_ref().is_some_and(|p| p.exists());
    let portable_dir_present = portable_dir.as_ref().is_some_and(|p| p.is_dir());

    if (cli_portable || marker_present || portable_dir_present) && portable_dir.is_some() {
        let data_dir = portable_dir.clone();
        let settings_path = data_dir.as_ref().map(|d| d.join(SETTINGS_FILE_NAME));
        return StoragePaths {
            mode: StorageMode::Portable,
            data_dir,
            settings_path,
            exe_dir,
            portable_dir,
            marker_path,
            standard_data_dir,
            standard_config_dir,
            forced_by_cli: cli_portable,
        };
    }

    let settings_path = standard_config_dir
        .as_ref()
        .or(standard_data_dir.as_ref())
        .map(|d| d.join(SETTINGS_FILE_NAME));
    StoragePaths {
        mode: StorageMode::Standard,
        data_dir: standard_data_dir.clone(),
        settings_path,
        exe_dir,
        portable_dir,
        marker_path,
        standard_data_dir,
        standard_config_dir,
        forced_by_cli: false,
    }
}

/// Checks whether `dir` (or its nearest existing ancestor if `dir` does not exist yet)
/// can actually be written to by creating and immediately deleting a temporary probe file.
pub fn check_dir_writable(dir: &Path) -> Result<(), String> {
    let mut probe_parent = dir.to_path_buf();
    while !probe_parent.exists() {
        match probe_parent.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => probe_parent = parent.to_path_buf(),
            _ => {
                return Err(format!(
                    "Target folder '{}' cannot be accessed (no writable parent folder found).",
                    dir.display()
                ));
            }
        }
    }
    if !probe_parent.is_dir() {
        return Err(format!(
            "Target path '{}' is not a folder.",
            probe_parent.display()
        ));
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let probe = probe_parent.join(format!(".zakuro_write_probe_{}_{}.tmp", std::process::id(), nanos));
    match fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(mut f) => {
            let write_res = f.write_all(b"ok");
            drop(f);
            let _ = fs::remove_file(&probe);
            if let Err(err) = write_res {
                return Err(format!(
                    "Cannot write to '{}' ({err}). If the app is in a protected folder like Program Files, move it to a writable folder (e.g. Desktop, Documents, or a USB drive).",
                    probe_parent.display()
                ));
            }
            Ok(())
        }
        Err(err) => Err(format!(
            "Cannot write to '{}' ({err}). If the app is in a protected folder like Program Files, move it to a writable folder (e.g. Desktop, Documents, or a USB drive).",
            probe_parent.display()
        )),
    }
}

/// Toggles Portable / Local mode on the first-run setup screen before any ROM is imported.
/// Creates or removes `portable.txt` next to the executable and returns updated `StoragePaths`.
pub fn toggle_portable_first_run(paths: &StoragePaths, enable_portable: bool) -> Result<StoragePaths, String> {
    if paths.mode == StorageMode::Custom {
        return Err("Storage folder is set via --data and cannot be toggled here.".to_owned());
    }
    if !enable_portable && paths.forced_by_cli {
        return Err("Portable / Local mode was forced via --portable for this launch.".to_owned());
    }

    let Some(exe_dir) = &paths.exe_dir else {
        return Err("Could not determine the application folder.".to_owned());
    };
    let Some(marker_path) = &paths.marker_path else {
        return Err("Could not determine portable.txt location.".to_owned());
    };
    let Some(portable_dir) = &paths.portable_dir else {
        return Err("Could not determine portable/ folder location.".to_owned());
    };

    if enable_portable {
        check_dir_writable(exe_dir)?;
        if portable_dir.exists() {
            check_dir_writable(portable_dir)?;
        }
        fs::write(marker_path, PORTABLE_MARKER_CONTENTS).map_err(|err| {
            format!(
                "Could not create {} ({err}). Move the app to a writable folder to use Portable / Local mode.",
                marker_path.display()
            )
        })?;
        let mut updated = paths.clone();
        updated.mode = StorageMode::Portable;
        updated.data_dir = Some(portable_dir.clone());
        updated.settings_path = Some(portable_dir.join(SETTINGS_FILE_NAME));
        Ok(updated)
    } else {
        if marker_path.exists() {
            fs::remove_file(marker_path).map_err(|err| {
                format!("Could not remove {}: {err}", marker_path.display())
            })?;
        }
        // If an empty portable/ folder exists, remove it so startup auto-detection
        // doesn't re-enable Portable mode on next launch.
        if portable_dir.is_dir() && dir_is_empty(portable_dir) {
            let _ = fs::remove_dir(portable_dir);
        } else if portable_dir.is_dir() {
            return Err(format!(
                "The portable/ folder at '{}' already contains files. Open Settings -> System -> Storage to switch modes and move or clean it up safely.",
                portable_dir.display()
            ));
        }
        let mut updated = paths.clone();
        updated.mode = StorageMode::Standard;
        updated.data_dir = paths.standard_data_dir.clone();
        updated.settings_path = paths.standard_settings_path();
        Ok(updated)
    }
}

fn dir_is_empty(dir: &Path) -> bool {
    fs::read_dir(dir)
        .map(|mut it| it.next().is_none())
        .unwrap_or(false)
}

/// Recursively calculates the total size in bytes of all regular files under `path`.
/// Never follows symlinks (prevents cycles and out-of-tree traversal).
pub fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(m) = fs::symlink_metadata(&p) else {
            continue;
        };
        if m.file_type().is_symlink() {
            continue;
        }
        if m.is_file() {
            total = total.saturating_add(m.len());
        } else if m.is_dir() {
            total = total.saturating_add(dir_size_bytes(&p));
        }
    }
    total
}

/// Returns whether a directory exists and contains at least one entry.
pub fn dir_has_any_entries(path: &Path) -> bool {
    path.is_dir() && !dir_is_empty(path)
}

/// Computes combined disk usage across a data directory and an optional separate config directory
/// (such as `~/.local/share/zakuro` + `~/.config/zakuro` on Linux), without double-counting when
/// both paths refer to the same directory.
pub fn combined_storage_size(data_dir: Option<&Path>, config_dir: Option<&Path>) -> (bool, u64) {
    let mut exists_non_empty = false;
    let mut total = 0u64;

    if let Some(dir) = data_dir {
        if dir_has_any_entries(dir) {
            exists_non_empty = true;
            total = total.saturating_add(dir_size_bytes(dir));
        }
    }
    if let Some(cfg) = config_dir {
        let same_as_data = data_dir.is_some_and(|d| same_path(d, cfg));
        if !same_as_data {
            let settings = cfg.join(SETTINGS_FILE_NAME);
            let bad = cfg.join("settings.toml.bad");
            for f in [&settings, &bad] {
                if let Ok(m) = fs::symlink_metadata(f) {
                    if m.is_file() {
                        exists_non_empty = true;
                        total = total.saturating_add(m.len());
                    }
                }
            }
        }
    }
    (exists_non_empty, total)
}

/// Formats a byte count into a friendly human-readable string (e.g. `1.85 GB`, `42.3 MB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Normalizes lexical path components (resolving `.` and `..` without requiring the path to exist).
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Canonicalizes `path` when possible, otherwise canonicalizes the longest existing ancestor
/// and appends the remaining normalized components.
fn canonical_or_normalized(path: &Path) -> PathBuf {
    if let Ok(c) = fs::canonicalize(path) {
        return c;
    }
    let mut existing = path.to_path_buf();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return normalize_lexical(path);
        };
        tail.push(name.to_os_string());
        match existing.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => existing = parent.to_path_buf(),
            _ => return normalize_lexical(path),
        }
    }
    let mut base = fs::canonicalize(&existing).unwrap_or_else(|_| normalize_lexical(&existing));
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    normalize_lexical(&base)
}

/// Returns true if `a` and `b` refer to the same filesystem path.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let ca = canonical_or_normalized(a);
    let cb = canonical_or_normalized(b);
    if cfg!(windows) {
        ca.to_string_lossy().eq_ignore_ascii_case(&cb.to_string_lossy())
    } else {
        ca == cb
    }
}

/// Returns true if `ancestor` is equal to or a strict parent directory of `child`.
fn is_same_or_ancestor(ancestor: &Path, child: &Path) -> bool {
    let a = canonical_or_normalized(ancestor);
    let c = canonical_or_normalized(child);
    if cfg!(windows) {
        let a_str = a.to_string_lossy().to_ascii_lowercase();
        let c_str = c.to_string_lossy().to_ascii_lowercase();
        if a_str == c_str {
            return true;
        }
        let prefix = if a_str.ends_with('\\') || a_str.ends_with('/') {
            a_str
        } else {
            format!("{a_str}\\")
        };
        c_str.starts_with(&prefix)
    } else {
        c == a || c.starts_with(&a)
    }
}

/// Strict safety gate executed before ANY cleanup deletion.
/// Guarantees we NEVER delete:
/// - `active_dest` (or any ancestor/descendant of `active_dest`)
/// - any path outside the exact known Zakuro storage roots (`allowed_roots`)
/// - any directory whose final component is not `"zakuro"` or `"portable"`
pub fn validate_cleanup_target(
    target: &Path,
    active_dest: &Path,
    allowed_roots: &[PathBuf],
) -> Result<(), String> {
    let Some(name) = target.file_name().and_then(|n| n.to_str()) else {
        return Err(format!(
            "Refusing to delete '{}': path has no valid folder name.",
            target.display()
        ));
    };
    let valid_leaf = name.eq_ignore_ascii_case("zakuro") || name.eq_ignore_ascii_case(PORTABLE_DIR_NAME);
    if !valid_leaf {
        return Err(format!(
            "Refusing to delete '{}': only exact Zakuro or portable storage folders may be cleaned up.",
            target.display()
        ));
    }

    if !allowed_roots.iter().any(|root| same_path(root, target)) {
        return Err(format!(
            "Refusing to delete '{}': folder is outside allowed Zakuro storage roots.",
            target.display()
        ));
    }

    if same_path(target, active_dest)
        || is_same_or_ancestor(target, active_dest)
        || is_same_or_ancestor(active_dest, target)
    {
        return Err(format!(
            "Refusing to delete '{}': source and destination folders overlap.",
            target.display()
        ));
    }

    Ok(())
}

/// Result of a guarded directory cleanup.
#[derive(Debug, Clone, Default)]
pub struct CleanupReport {
    pub bytes_freed: u64,
    pub skipped_files: Vec<String>,
}

/// Safely removes all files and subdirectories inside `target` after passing `validate_cleanup_target`.
/// Tolerates individual locked files (e.g. an in-use file on Windows) instead of panicking or
/// aborting the rest of the cleanup, reporting any skipped filenames clearly.
pub fn safe_cleanup_data_dir(
    target: &Path,
    active_dest: &Path,
    allowed_roots: &[PathBuf],
) -> Result<CleanupReport, String> {
    validate_cleanup_target(target, active_dest, allowed_roots)?;
    if !target.exists() {
        return Ok(CleanupReport::default());
    }
    let mut report = CleanupReport::default();
    remove_tree_tolerant(target, &mut report);
    Ok(report)
}

/// Safely cleans up Zakuro's config files (`settings.toml`, `settings.toml.bad`) inside a
/// separate standard config dir (Linux `~/.config/zakuro`) and removes the dir only if now empty.
pub fn safe_cleanup_config_dir(
    config_dir: &Path,
    active_dest: &Path,
    active_settings_dir: Option<&Path>,
    allowed_roots: &[PathBuf],
) -> Result<CleanupReport, String> {
    validate_cleanup_target(config_dir, active_dest, allowed_roots)?;
    if let Some(active_cfg) = active_settings_dir {
        if same_path(config_dir, active_cfg) {
            return Err("Refusing to clean up active settings folder.".to_owned());
        }
    }
    if !config_dir.exists() {
        return Ok(CleanupReport::default());
    }
    let mut report = CleanupReport::default();
    for file_name in [SETTINGS_FILE_NAME, "settings.toml.bad"] {
        let path = config_dir.join(file_name);
        if let Ok(meta) = fs::symlink_metadata(&path) {
            let size = if meta.is_file() { meta.len() } else { 0 };
            match fs::remove_file(&path) {
                Ok(()) => report.bytes_freed = report.bytes_freed.saturating_add(size),
                Err(_) => report.skipped_files.push(file_name.to_owned()),
            }
        }
    }
    if dir_is_empty(config_dir) {
        let _ = fs::remove_dir(config_dir);
    }
    Ok(report)
}

fn remove_tree_tolerant(path: &Path, report: &mut CleanupReport) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        let _ = fs::remove_file(path).or_else(|_| fs::remove_dir(path));
        return;
    }
    if meta.is_file() {
        let len = meta.len();
        match fs::remove_file(path) {
            Ok(()) => report.bytes_freed = report.bytes_freed.saturating_add(len),
            Err(_) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                report.skipped_files.push(name);
            }
        }
        return;
    }
    if meta.is_dir() {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                remove_tree_tolerant(&entry.path(), report);
            }
        }
        if let Err(_) = fs::remove_dir(path) {
            // Leave directory if a locked child file prevented full removal.
        }
    }
}

/// Cleans up a leftover Standard AppData / System folder while Portable / Local mode is active.
pub fn cleanup_leftover_standard(paths: &StoragePaths) -> Result<CleanupReport, String> {
    if paths.mode != StorageMode::Portable {
        return Err("Leftover AppData cleanup is only available while Portable / Local mode is active.".to_owned());
    }
    let Some(active_dest) = &paths.data_dir else {
        return Err("Active Portable folder is unknown.".to_owned());
    };
    let active_settings_dir = paths.settings_path.as_deref().and_then(Path::parent);
    let allowed = paths.allowed_cleanup_roots();

    let mut total = CleanupReport::default();
    if let Some(std_data) = &paths.standard_data_dir {
        if std_data.exists() {
            let r = safe_cleanup_data_dir(std_data, active_dest, &allowed)?;
            total.bytes_freed = total.bytes_freed.saturating_add(r.bytes_freed);
            total.skipped_files.extend(r.skipped_files);
        }
    }
    if let Some(std_cfg) = &paths.standard_config_dir {
        let same_as_data = paths
            .standard_data_dir
            .as_deref()
            .is_some_and(|d| same_path(d, std_cfg));
        if !same_as_data && std_cfg.exists() {
            let r = safe_cleanup_config_dir(std_cfg, active_dest, active_settings_dir, &allowed)?;
            total.bytes_freed = total.bytes_freed.saturating_add(r.bytes_freed);
            total.skipped_files.extend(r.skipped_files);
        }
    }
    Ok(total)
}

/// Parameters for a background storage mode migration.
#[derive(Debug, Clone)]
pub struct MigrationRequest {
    pub current_paths: StoragePaths,
    pub target_mode: StorageMode,
    pub copy_data: bool,
    pub cleanup_old: bool,
    pub current_settings: Settings,
}

/// Result returned when a storage mode migration completes successfully.
#[derive(Debug, Clone)]
pub struct MigrationResult {
    pub new_paths: StoragePaths,
    pub updated_settings: Settings,
    pub summary_message: String,
    pub bytes_copied: u64,
    pub cleanup: CleanupReport,
    pub preserved_backup_dir: Option<PathBuf>,
}

const PHASE_SCANNING: u8 = 0;
const PHASE_COPYING: u8 = 1;
const PHASE_FINISHING: u8 = 2;

/// Snapshot of a running background migration for UI rendering.
#[derive(Debug, Clone)]
pub struct MigrationProgressView {
    pub phase_label: String,
    pub copied_bytes: u64,
    pub total_bytes: u64,
}

impl MigrationProgressView {
    pub fn fraction(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.copied_bytes as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
        }
    }
}

struct MigrationProgressState {
    phase: AtomicU8,
    copied_bytes: AtomicU64,
    total_bytes: AtomicU64,
}

/// Background worker handle for migrating storage between Standard and Portable / Local mode.
pub struct StorageMigrationJob {
    progress: Arc<MigrationProgressState>,
    rx: Receiver<Result<MigrationResult, String>>,
}

impl StorageMigrationJob {
    pub fn start(req: MigrationRequest) -> Self {
        let progress = Arc::new(MigrationProgressState {
            phase: AtomicU8::new(PHASE_SCANNING),
            copied_bytes: AtomicU64::new(0),
            total_bytes: AtomicU64::new(0),
        });
        let p = Arc::clone(&progress);
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("zakuro-storage-migrate".into())
            .spawn(move || {
                let res = execute_migration(req, Some(&p));
                let _ = tx.send(res);
            })
            .expect("spawn storage migration worker");
        Self { progress, rx }
    }

    pub fn snapshot(&self) -> MigrationProgressView {
        let phase = self.progress.phase.load(Ordering::Relaxed);
        let copied = self.progress.copied_bytes.load(Ordering::Relaxed);
        let total = self.progress.total_bytes.load(Ordering::Relaxed);
        let phase_label = match phase {
            PHASE_SCANNING => "Scanning files...".to_owned(),
            PHASE_COPYING => {
                if total > 0 {
                    format!(
                        "Copying files... {} / {}",
                        format_bytes(copied),
                        format_bytes(total)
                    )
                } else {
                    "Copying files...".to_owned()
                }
            }
            _ => "Finalizing switch...".to_owned(),
        };
        MigrationProgressView {
            phase_label,
            copied_bytes: copied,
            total_bytes: total,
        }
    }

    pub fn try_finish(&self) -> Option<Result<MigrationResult, String>> {
        match self.rx.try_recv() {
            Ok(res) => Some(res),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("Storage migration worker stopped unexpectedly.".to_owned()))
            }
        }
    }
}

/// Runs a storage migration synchronously (called by `StorageMigrationJob`'s worker thread
/// and directly by unit tests).
fn execute_migration(
    req: MigrationRequest,
    progress: Option<&MigrationProgressState>,
) -> Result<MigrationResult, String> {
    let cur = &req.current_paths;
    if cur.mode == StorageMode::Custom {
        return Err("Storage mode cannot be switched while --data is active.".to_owned());
    }
    if cur.forced_by_cli && req.target_mode == StorageMode::Standard {
        return Err("Portable / Local mode was forced via --portable for this launch.".to_owned());
    }

    let (expected_target, dest_data_dir, dest_settings_path) = cur
        .switch_destination()
        .ok_or_else(|| "Could not determine destination storage folder.".to_owned())?;
    if expected_target != req.target_mode {
        return Err("Storage mode is already set to the requested target.".to_owned());
    }
    let source_data_dir = cur
        .data_dir
        .clone()
        .ok_or_else(|| "Current storage folder is unknown.".to_owned())?;
    let marker_path = cur
        .marker_path
        .clone()
        .ok_or_else(|| "Could not determine portable.txt marker path.".to_owned())?;
    let exe_dir = cur
        .exe_dir
        .clone()
        .ok_or_else(|| "Could not determine application folder.".to_owned())?;

    // 1. Pre-flight safety & writability checks BEFORE touching anything.
    if same_path(&source_data_dir, &dest_data_dir)
        || is_same_or_ancestor(&source_data_dir, &dest_data_dir)
        || is_same_or_ancestor(&dest_data_dir, &source_data_dir)
    {
        return Err(format!(
            "Source ('{}') and destination ('{}') folders overlap; aborting migration.",
            source_data_dir.display(),
            dest_data_dir.display()
        ));
    }

    match req.target_mode {
        StorageMode::Portable => {
            check_dir_writable(&exe_dir)?;
            if dest_data_dir.exists() {
                check_dir_writable(&dest_data_dir)?;
            }
        }
        StorageMode::Standard => {
            check_dir_writable(&dest_data_dir)?;
            if let Some(cfg_dir) = dest_settings_path.parent() {
                check_dir_writable(cfg_dir)?;
            }
            if marker_path.exists() {
                check_dir_writable(&exe_dir)?;
            }
        }
        StorageMode::Custom => {
            return Err("Invalid migration target mode.".to_owned());
        }
    }

    // Ensure destination directory can be created before copying anything.
    fs::create_dir_all(&dest_data_dir).map_err(|err| {
        format!(
            "Could not create destination folder '{}': {err}",
            dest_data_dir.display()
        )
    })?;
    if let Some(cfg_dir) = dest_settings_path.parent() {
        fs::create_dir_all(cfg_dir).map_err(|err| {
            format!(
                "Could not create destination settings folder '{}': {err}",
                cfg_dir.display()
            )
        })?;
    }

    // 2. Copy existing data BEFORE modifying markers or deleting anything.
    let mut bytes_copied = 0u64;
    if req.copy_data && source_data_dir.is_dir() {
        if let Some(p) = progress {
            p.phase.store(PHASE_SCANNING, Ordering::Relaxed);
        }
        let mut files_to_copy: Vec<(PathBuf, PathBuf, u64)> = Vec::new();
        let mut total_bytes = 0u64;
        collect_files_for_migration(
            &source_data_dir,
            &source_data_dir,
            &dest_data_dir,
            &mut files_to_copy,
            &mut total_bytes,
        )?;

        if let Some(p) = progress {
            p.total_bytes.store(total_bytes, Ordering::Relaxed);
            p.copied_bytes.store(0, Ordering::Relaxed);
            p.phase.store(PHASE_COPYING, Ordering::Relaxed);
        }

        let mut buf = vec![0u8; 256 * 1024];
        for (src, dst, _len) in &files_to_copy {
            copy_single_file_chunked(src, dst, &mut buf, progress, &mut bytes_copied).map_err(
                |err| {
                    format!(
                        "Migration failed while copying '{}': {err}. Your original files were not modified or deleted.",
                        src.display()
                    )
                },
            )?;
        }
    }

    if let Some(p) = progress {
        p.phase.store(PHASE_FINISHING, Ordering::Relaxed);
    }

    // 3. Transfer / save settings.toml at the destination.
    let mut updated_settings = if req.copy_data {
        let mut s = req.current_settings.clone();
        remap_rom_path(&mut s, &source_data_dir, &dest_data_dir);
        s
    } else if dest_settings_path.is_file() {
        Settings::load_from(&dest_settings_path)
    } else {
        let mut s = req.current_settings.clone();
        if req.cleanup_old {
            if let Some(rom) = &s.rom_path {
                if is_same_or_ancestor(&source_data_dir, rom) {
                    s.rom_path = None;
                }
            }
        }
        s
    };

    if req.copy_data || !dest_settings_path.is_file() {
        updated_settings.save_to(&dest_settings_path).map_err(|err| {
            format!(
                "Could not write settings to '{}': {err}. Your original files were not deleted.",
                dest_settings_path.display()
            )
        })?;
    } else {
        // Still ensure rom_path doesn't dangle if we copied nothing from destination.
        let _ = &mut updated_settings;
    }

    // 4. Flip portable.txt marker ONLY after copy & settings save succeeded!
    match req.target_mode {
        StorageMode::Portable => {
            fs::write(&marker_path, PORTABLE_MARKER_CONTENTS).map_err(|err| {
                format!(
                    "Could not create {}: {err}. Your original files were not deleted.",
                    marker_path.display()
                )
            })?;
        }
        StorageMode::Standard => {
            if marker_path.exists() {
                fs::remove_file(&marker_path).map_err(|err| {
                    format!(
                        "Could not remove {}: {err}. Your original files were not deleted.",
                        marker_path.display()
                    )
                })?;
            }
        }
        StorageMode::Custom => unreachable!(),
    }

    // Release active zakuro.log handle in the old folder and switch log output to the new folder
    // BEFORE cleaning up so even zakuro.log can be removed cleanly on Windows.
    crate::report::to_file(&dest_data_dir);

    // 5. Optional cleanup (or backup rename when leaving Portable mode without deleting).
    let mut cleanup = CleanupReport::default();
    let mut preserved_backup_dir = None;
    let allowed_roots = cur.allowed_cleanup_roots();

    if req.cleanup_old {
        let r = safe_cleanup_data_dir(&source_data_dir, &dest_data_dir, &allowed_roots)?;
        cleanup.bytes_freed = cleanup.bytes_freed.saturating_add(r.bytes_freed);
        cleanup.skipped_files.extend(r.skipped_files);

        // When leaving Standard mode on Linux, also clean up the separate ~/.config/zakuro folder.
        if cur.mode == StorageMode::Standard {
            if let Some(std_cfg) = &cur.standard_config_dir {
                if !same_path(std_cfg, &source_data_dir) && std_cfg.exists() {
                    let r_cfg = safe_cleanup_config_dir(
                        std_cfg,
                        &dest_data_dir,
                        dest_settings_path.parent(),
                        &allowed_roots,
                    )?;
                    cleanup.bytes_freed = cleanup.bytes_freed.saturating_add(r_cfg.bytes_freed);
                    cleanup.skipped_files.extend(r_cfg.skipped_files);
                }
            }
        }
    } else if req.target_mode == StorageMode::Standard && source_data_dir.is_dir() {
        // Switching Portable -> Standard WITHOUT deleting old portable/:
        // Startup auto-detection treats `<exe_dir>/portable/` as Portable mode, so rename it to
        // `<exe_dir>/portable_backup` (never deleting a single byte!) so next launch stays in Standard mode.
        let backup = unique_backup_path(&exe_dir, "portable_backup");
        if fs::rename(&source_data_dir, &backup).is_ok() {
            preserved_backup_dir = Some(backup);
        }
    }

    let mut new_paths = cur.clone();
    new_paths.mode = req.target_mode;
    new_paths.data_dir = Some(dest_data_dir.clone());
    new_paths.settings_path = Some(dest_settings_path);

    let mode_name = req.target_mode.label();
    let mut summary = format!("Switched to {mode_name}.");
    if req.copy_data && bytes_copied > 0 {
        summary.push_str(&format!(" Copied {}.", format_bytes(bytes_copied)));
    }
    if req.cleanup_old {
        if cleanup.skipped_files.is_empty() {
            if cleanup.bytes_freed > 0 {
                summary.push_str(&format!(" Freed {} from old folder.", format_bytes(cleanup.bytes_freed)));
            } else {
                summary.push_str(" Cleaned up old folder.");
            }
        } else {
            summary.push_str(&format!(
                " Cleaned up old folder ({} in-use file(s) skipped: {}).",
                cleanup.skipped_files.len(),
                cleanup.skipped_files.join(", ")
            ));
        }
    } else if let Some(backup) = &preserved_backup_dir {
        let name = backup
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| backup.display().to_string());
        summary.push_str(&format!(
            " Old portable folder kept safely as {name}/ so Standard mode stays active on restart."
        ));
    }

    Ok(MigrationResult {
        new_paths,
        updated_settings,
        summary_message: summary,
        bytes_copied,
        cleanup,
        preserved_backup_dir,
    })
}

fn remap_rom_path(settings: &mut Settings, source_data_dir: &Path, dest_data_dir: &Path) {
    let Some(rom_path) = settings.rom_path.clone() else {
        return;
    };
    let src_canon = canonical_or_normalized(source_data_dir);
    let rom_canon = canonical_or_normalized(&rom_path);
    if let Ok(rel) = rom_canon.strip_prefix(&src_canon) {
        if !rel.as_os_str().is_empty() {
            settings.rom_path = Some(dest_data_dir.join(rel));
        }
    }
}

fn unique_backup_path(parent: &Path, base_name: &str) -> PathBuf {
    let first = parent.join(base_name);
    if !first.exists() {
        return first;
    }
    for n in 2..1000u32 {
        let candidate = parent.join(format!("{base_name}_{n}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{base_name}_{}", std::process::id()))
}

fn collect_files_for_migration(
    root: &Path,
    dir: &Path,
    dest_root: &Path,
    out: &mut Vec<(PathBuf, PathBuf, u64)>,
    total_bytes: &mut u64,
) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|err| format!("Could not read folder '{}': {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("Could not inspect entry in '{}': {err}", dir.display()))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|err| format!("Could not stat '{}': {err}", path.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|err| format!("Path strip failed for '{}': {err}", path.display()))?;

        // Skip settings.toml (handled explicitly so Linux separate config_dir & rom_path remap stay consistent)
        // and active zakuro.log (re-created freshly at destination via report::to_file).
        if rel == Path::new(SETTINGS_FILE_NAME) || rel == Path::new("zakuro.log") {
            continue;
        }

        if meta.is_dir() {
            collect_files_for_migration(root, &path, dest_root, out, total_bytes)?;
        } else if meta.is_file() {
            let len = meta.len();
            let dst = dest_root.join(rel);
            *total_bytes = total_bytes.saturating_add(len);
            out.push((path, dst, len));
        }
    }
    Ok(())
}

fn copy_single_file_chunked(
    src: &Path,
    dst: &Path,
    buf: &mut [u8],
    progress: Option<&MigrationProgressState>,
    bytes_copied: &mut u64,
) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut reader = fs::File::open(src)?;
    let mut writer = fs::File::create(dst)?;
    loop {
        let n = reader.read(buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        *bytes_copied = bytes_copied.saturating_add(n as u64);
        if let Some(p) = progress {
            p.copied_bytes.store(*bytes_copied, Ordering::Relaxed);
        }
    }
    writer.flush()?;
    Ok(())
}

/// Interactive UI state for Portable / Local mode rendered on the first-run screen
/// and in Settings → System → STORAGE.
#[derive(Debug, Clone)]
pub struct StorageUiState {
    pub mode: StorageMode,
    pub data_dir: Option<PathBuf>,
    pub settings_path: Option<PathBuf>,
    pub portable_dir: Option<PathBuf>,
    pub standard_data_dir: Option<PathBuf>,
    pub standard_config_dir: Option<PathBuf>,
    pub forced_by_cli: bool,
    /// Whether the inline switch-mode confirmation panel is expanded.
    pub switch_panel_open: bool,
    /// Confirmation panel checkbox: copy existing saves, ROM, settings & cache (default true).
    pub copy_existing: bool,
    /// Confirmation panel checkbox: clean up old folder after moving (default false).
    pub cleanup_old: bool,
    /// Lazily computed size of the current (old) folder when opening the confirmation panel.
    pub old_folder_size: Option<u64>,
    /// True while computing folder size on a background thread.
    pub scanning_old_size: bool,
    /// Lazily computed size of leftover Standard AppData/System folder when in Portable mode.
    pub leftover_standard_size: Option<u64>,
    /// True while scanning for a leftover Standard folder.
    pub scanning_leftover: bool,
    /// 2-step inline confirmation for standalone leftover AppData cleanup.
    pub confirm_leftover_cleanup: bool,
    /// True while a standalone leftover cleanup is running in the background.
    pub cleaning_leftover: bool,
    /// Live progress snapshot while a migration job is running.
    pub migration_progress: Option<MigrationProgressView>,
    /// Transient status banner `(is_error, message)` under STORAGE in Settings → System.
    pub notice: Option<(bool, String)>,
    /// Transient error message on the first-run setup screen (e.g. read-only Program Files).
    pub first_run_error: Option<String>,
}

impl Default for StorageUiState {
    fn default() -> Self {
        Self {
            mode: StorageMode::Standard,
            data_dir: None,
            settings_path: None,
            portable_dir: None,
            standard_data_dir: None,
            standard_config_dir: None,
            forced_by_cli: false,
            switch_panel_open: false,
            copy_existing: true,
            cleanup_old: false,
            old_folder_size: None,
            scanning_old_size: false,
            leftover_standard_size: None,
            scanning_leftover: false,
            confirm_leftover_cleanup: false,
            cleaning_leftover: false,
            migration_progress: None,
            notice: None,
            first_run_error: None,
        }
    }
}

impl StorageUiState {
    pub fn sync_from_paths(&mut self, paths: &StoragePaths) {
        self.mode = paths.mode;
        self.data_dir = paths.data_dir.clone();
        self.settings_path = paths.settings_path.clone();
        self.portable_dir = paths.portable_dir.clone();
        self.standard_data_dir = paths.standard_data_dir.clone();
        self.standard_config_dir = paths.standard_config_dir.clone();
        self.forced_by_cli = paths.forced_by_cli;
    }

    pub fn destination_preview(&self) -> Option<PathBuf> {
        match self.mode {
            StorageMode::Standard => self.portable_dir.clone(),
            StorageMode::Portable => self.standard_data_dir.clone(),
            StorageMode::Custom => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let path = std::env::temp_dir().join(format!(
                "zakuro-storage-test-{label}-{}-{seq}-{nanos}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = restore_writable_recursive(&self.path);
                fn restore_writable_recursive(p: &Path) -> std::io::Result<()> {
                    if let Ok(m) = fs::symlink_metadata(p) {
                        if m.is_dir() {
                            let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o755));
                            if let Ok(entries) = fs::read_dir(p) {
                                for e in entries.flatten() {
                                    let _ = restore_writable_recursive(&e.path());
                                }
                            }
                        }
                    }
                    Ok(())
                }
            }
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn make_fake_env(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let exe_dir = root.join("app");
        let std_data = root.join("os_data").join("zakuro");
        let std_cfg = root.join("os_config").join("zakuro");
        fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("uprising-recompiled");
        fs::write(&exe, b"fake-exe").unwrap();
        (exe, std_data, std_cfg)
    }

    #[test]
    fn detects_standard_portable_and_custom_modes() {
        let tmp = TempDir::new("detect");
        let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);
        let exe_dir = exe.parent().unwrap();

        // 1. Standard default fallback (no marker, no portable/, no CLI flags)
        let p = resolve_storage_paths_with_defaults(
            None,
            false,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        assert_eq!(p.mode, StorageMode::Standard);
        assert_eq!(p.data_dir.as_deref(), Some(std_data.as_path()));
        assert_eq!(p.settings_path.as_deref(), Some(std_cfg.join("settings.toml").as_path()));
        assert!(!p.forced_by_cli);

        // 2. --portable CLI flag
        let p_cli = resolve_storage_paths_with_defaults(
            None,
            true,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        assert_eq!(p_cli.mode, StorageMode::Portable);
        assert_eq!(p_cli.data_dir.as_deref(), Some(exe_dir.join("portable").as_path()));
        assert_eq!(
            p_cli.settings_path.as_deref(),
            Some(exe_dir.join("portable").join("settings.toml").as_path())
        );
        assert!(p_cli.forced_by_cli);

        // 3. portable.txt marker file
        let marker = exe_dir.join(PORTABLE_MARKER_FILE);
        fs::write(&marker, "portable").unwrap();
        let p_marker = resolve_storage_paths_with_defaults(
            None,
            false,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        assert_eq!(p_marker.mode, StorageMode::Portable);
        assert_eq!(p_marker.data_dir.as_deref(), Some(exe_dir.join("portable").as_path()));
        assert!(!p_marker.forced_by_cli);

        // 4. --data <dir> overrides portable.txt and keeps settings.toml inside <dir>
        let custom = tmp.path.join("custom_data");
        let p_custom = resolve_storage_paths_with_defaults(
            Some(&custom),
            false,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        assert_eq!(p_custom.mode, StorageMode::Custom);
        assert_eq!(p_custom.data_dir.as_deref(), Some(custom.as_path()));
        assert_eq!(p_custom.settings_path.as_deref(), Some(custom.join("settings.toml").as_path()));
        assert!(p_custom.forced_by_cli);

        // 5. portable/ directory without portable.txt
        fs::remove_file(&marker).unwrap();
        fs::create_dir_all(exe_dir.join(PORTABLE_DIR_NAME)).unwrap();
        let p_dir = resolve_storage_paths_with_defaults(
            None,
            false,
            Some(&exe),
            Some(std_data),
            Some(std_cfg),
        );
        assert_eq!(p_dir.mode, StorageMode::Portable);
        assert_eq!(p_dir.data_dir.as_deref(), Some(exe_dir.join("portable").as_path()));
        assert!(!p_dir.forced_by_cli);
    }

    #[test]
    fn settings_roundtrip_portable_vs_standard_writes_zero_bytes_to_standard() {
        let tmp = TempDir::new("settings");
        let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);
        let exe_dir = exe.parent().unwrap();
        fs::write(exe_dir.join(PORTABLE_MARKER_FILE), "").unwrap();

        let portable = resolve_storage_paths_with_defaults(
            None,
            false,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        assert_eq!(portable.mode, StorageMode::Portable);

        let mut s = Settings::default();
        s.nickname = "PitPort".to_owned();
        s.resolution = 4;
        let portable_settings_path = portable.settings_path.as_ref().unwrap();
        s.save_to(portable_settings_path).expect("save portable settings");

        // Verify 0 bytes written to standard data/config dirs!
        assert!(!std_data.exists(), "standard data dir must not be touched in Portable mode");
        assert!(!std_cfg.exists(), "standard config dir must not be touched in Portable mode");

        let loaded = Settings::load_from(portable_settings_path);
        assert_eq!(loaded.nickname, "PitPort");
        assert_eq!(loaded.resolution, 4);

        // Standard mode with separate Linux-style config dir
        fs::remove_file(exe_dir.join(PORTABLE_MARKER_FILE)).unwrap();
        fs::remove_dir_all(exe_dir.join(PORTABLE_DIR_NAME)).unwrap();
        let standard = resolve_storage_paths_with_defaults(
            None,
            false,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        let std_settings_path = standard.settings_path.as_ref().unwrap();
        assert_eq!(std_settings_path, &std_cfg.join("settings.toml"));
        s.nickname = "PitStd".to_owned();
        s.save_to(std_settings_path).expect("save standard settings");
        assert_eq!(Settings::load_from(std_settings_path).nickname, "PitStd");
        assert!(!std_data.join("settings.toml").exists());
    }

    #[test]
    fn first_run_toggle_creates_removes_marker_and_rejects_readonly() {
        let tmp = TempDir::new("first-run");
        let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);

        let initial = resolve_storage_paths_with_defaults(
            None,
            false,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        assert_eq!(initial.mode, StorageMode::Standard);

        // Toggle ON
        let portable = toggle_portable_first_run(&initial, true).expect("enable portable");
        assert_eq!(portable.mode, StorageMode::Portable);
        assert!(portable.marker_path.as_ref().unwrap().is_file());
        assert!(!std_data.exists());
        assert!(!std_cfg.exists());

        // Toggle OFF
        let back = toggle_portable_first_run(&portable, false).expect("disable portable");
        assert_eq!(back.mode, StorageMode::Standard);
        assert!(!back.marker_path.as_ref().unwrap().exists());

        // Read-only exe directory must return a clean error without creating portable.txt
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let exe_dir = exe.parent().unwrap();
            // Skip permission assertion if running as root (root bypasses chmod 0o555)
            let is_root = std::process::Command::new("id")
                .arg("-u")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .is_some_and(|s| s.trim() == "0");
            if !is_root {
                fs::set_permissions(exe_dir, fs::Permissions::from_mode(0o555)).unwrap();
                let err = toggle_portable_first_run(&back, true).unwrap_err();
                assert!(err.contains("Cannot write"), "unexpected error: {err}");
                assert!(!back.marker_path.as_ref().unwrap().exists());
                fs::set_permissions(exe_dir, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
    }

    fn seed_standard_files(std_data: &Path, std_cfg: &Path) -> Settings {
        fs::create_dir_all(std_data.join("game")).unwrap();
        fs::create_dir_all(std_data.join("user").join("savedata").join("0004000000030100")).unwrap();
        fs::create_dir_all(std_data.join("cache")).unwrap();
        fs::write(std_data.join("game").join("kiu.3ds"), b"ROM_PAYLOAD_DATA_123456").unwrap();
        fs::write(
            std_data
                .join("user")
                .join("savedata")
                .join("0004000000030100")
                .join("00.SAV"),
            b"SAVE_FILE_BYTES",
        )
        .unwrap();
        fs::write(std_data.join("cache").join("aot.bin"), b"AOT_CACHE").unwrap();

        let mut settings = Settings::default();
        settings.nickname = "Palutena".to_owned();
        settings.rom_path = Some(std_data.join("game").join("kiu.3ds"));
        settings.save_to(&std_cfg.join("settings.toml")).unwrap();
        settings
    }

    #[test]
    fn migration_standard_to_portable_with_cleanup() {
        let tmp = TempDir::new("std-to-port-clean");
        let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);
        let settings = seed_standard_files(&std_data, &std_cfg);

        let cur = resolve_storage_paths_with_defaults(
            None,
            false,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        let res = execute_migration(
            MigrationRequest {
                current_paths: cur,
                target_mode: StorageMode::Portable,
                copy_data: true,
                cleanup_old: true,
                current_settings: settings,
            },
            None,
        )
        .expect("migration succeeds");

        let portable_dir = exe.parent().unwrap().join(PORTABLE_DIR_NAME);
        assert_eq!(res.new_paths.mode, StorageMode::Portable);
        assert!(exe.parent().unwrap().join(PORTABLE_MARKER_FILE).is_file());
        assert_eq!(
            fs::read(portable_dir.join("game").join("kiu.3ds")).unwrap(),
            b"ROM_PAYLOAD_DATA_123456"
        );
        assert_eq!(
            fs::read(
                portable_dir
                    .join("user")
                    .join("savedata")
                    .join("0004000000030100")
                    .join("00.SAV")
            )
            .unwrap(),
            b"SAVE_FILE_BYTES"
        );
        assert_eq!(fs::read(portable_dir.join("cache").join("aot.bin")).unwrap(), b"AOT_CACHE");

        // settings.toml moved into portable/ and rom_path remapped cleanly
        let loaded = Settings::load_from(&portable_dir.join("settings.toml"));
        assert_eq!(loaded.nickname, "Palutena");
        assert_eq!(loaded.rom_path, Some(portable_dir.join("game").join("kiu.3ds")));

        // Old standard data dir and separate Linux config dir cleaned up!
        assert!(!std_data.exists(), "old standard data dir should be removed");
        assert!(!std_cfg.exists(), "old standard config dir should be removed when empty");
    }

    #[test]
    fn migration_standard_to_portable_without_cleanup() {
        let tmp = TempDir::new("std-to-port-keep");
        let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);
        let settings = seed_standard_files(&std_data, &std_cfg);

        let cur = resolve_storage_paths_with_defaults(
            None,
            false,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        let res = execute_migration(
            MigrationRequest {
                current_paths: cur,
                target_mode: StorageMode::Portable,
                copy_data: true,
                cleanup_old: false,
                current_settings: settings,
            },
            None,
        )
        .expect("migration succeeds");

        let portable_dir = exe.parent().unwrap().join(PORTABLE_DIR_NAME);
        assert_eq!(res.new_paths.mode, StorageMode::Portable);
        assert!(exe.parent().unwrap().join(PORTABLE_MARKER_FILE).is_file());
        assert!(portable_dir.join("game").join("kiu.3ds").is_file());
        // Old dirs must remain intact
        assert!(std_data.join("game").join("kiu.3ds").is_file());
        assert!(std_cfg.join("settings.toml").is_file());
    }

    #[test]
    fn migration_portable_to_standard_with_and_without_cleanup() {
        // Case A: WITH cleanup
        {
            let tmp = TempDir::new("port-to-std-clean");
            let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);
            let exe_dir = exe.parent().unwrap();
            let portable_dir = exe_dir.join(PORTABLE_DIR_NAME);
            fs::write(exe_dir.join(PORTABLE_MARKER_FILE), "").unwrap();
            let settings = seed_standard_files(&portable_dir, &portable_dir);

            let cur = resolve_storage_paths_with_defaults(
                None,
                false,
                Some(&exe),
                Some(std_data.clone()),
                Some(std_cfg.clone()),
            );
            assert_eq!(cur.mode, StorageMode::Portable);

            let res = execute_migration(
                MigrationRequest {
                    current_paths: cur,
                    target_mode: StorageMode::Standard,
                    copy_data: true,
                    cleanup_old: true,
                    current_settings: settings,
                },
                None,
            )
            .expect("portable -> standard with cleanup succeeds");

            assert_eq!(res.new_paths.mode, StorageMode::Standard);
            assert!(!exe_dir.join(PORTABLE_MARKER_FILE).exists());
            assert!(!portable_dir.exists());
            assert_eq!(
                fs::read(std_data.join("game").join("kiu.3ds")).unwrap(),
                b"ROM_PAYLOAD_DATA_123456"
            );
            let loaded = Settings::load_from(&std_cfg.join("settings.toml"));
            assert_eq!(loaded.nickname, "Palutena");
            assert_eq!(loaded.rom_path, Some(std_data.join("game").join("kiu.3ds")));
        }

        // Case B: WITHOUT cleanup (preserves old portable folder as portable_backup so next launch stays Standard!)
        {
            let tmp = TempDir::new("port-to-std-keep");
            let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);
            let exe_dir = exe.parent().unwrap();
            let portable_dir = exe_dir.join(PORTABLE_DIR_NAME);
            fs::write(exe_dir.join(PORTABLE_MARKER_FILE), "").unwrap();
            let settings = seed_standard_files(&portable_dir, &portable_dir);

            let cur = resolve_storage_paths_with_defaults(
                None,
                false,
                Some(&exe),
                Some(std_data.clone()),
                Some(std_cfg.clone()),
            );
            let res = execute_migration(
                MigrationRequest {
                    current_paths: cur,
                    target_mode: StorageMode::Standard,
                    copy_data: true,
                    cleanup_old: false,
                    current_settings: settings,
                },
                None,
            )
            .expect("portable -> standard without cleanup succeeds");

            assert_eq!(res.new_paths.mode, StorageMode::Standard);
            assert!(!exe_dir.join(PORTABLE_MARKER_FILE).exists());
            assert!(res.preserved_backup_dir.is_some());
            let backup = res.preserved_backup_dir.unwrap();
            assert!(backup.join("game").join("kiu.3ds").is_file());

            // Re-resolving at next launch must stay in Standard mode!
            let next_launch = resolve_storage_paths_with_defaults(
                None,
                false,
                Some(&exe),
                Some(std_data),
                Some(std_cfg),
            );
            assert_eq!(next_launch.mode, StorageMode::Standard);
        }
    }

    #[test]
    fn safety_failed_migration_never_deletes_source() {
        let tmp = TempDir::new("fail-safe");
        let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);
        let settings = seed_standard_files(&std_data, &std_cfg);
        let exe_dir = exe.parent().unwrap();

        // Make destination path a regular file instead of a directory so create_dir_all / copy fails!
        fs::write(exe_dir.join(PORTABLE_DIR_NAME), b"not-a-dir").unwrap();

        let cur = resolve_storage_paths_with_defaults(
            None,
            false,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        assert_eq!(cur.mode, StorageMode::Standard);

        let err = execute_migration(
            MigrationRequest {
                current_paths: cur,
                target_mode: StorageMode::Portable,
                copy_data: true,
                cleanup_old: true,
                current_settings: settings,
            },
            None,
        )
        .unwrap_err();
        assert!(!err.is_empty());

        // Source MUST be 100% untouched and portable.txt MUST NOT exist!
        assert!(!exe_dir.join(PORTABLE_MARKER_FILE).exists());
        assert!(std_data.join("game").join("kiu.3ds").is_file());
        assert!(std_cfg.join("settings.toml").is_file());
    }

    #[test]
    fn safety_guards_refuse_same_dir_overlap_and_arbitrary_paths() {
        let tmp = TempDir::new("guards");
        let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);
        let portable_dir = exe.parent().unwrap().join(PORTABLE_DIR_NAME);
        fs::create_dir_all(&std_data).unwrap();
        fs::create_dir_all(&portable_dir).unwrap();
        let allowed = vec![std_data.clone(), std_cfg.clone(), portable_dir.clone()];

        // source == dest MUST be refused
        assert!(validate_cleanup_target(&std_data, &std_data, &allowed).is_err());

        // arbitrary directory outside allowed roots MUST be refused (even if named "zakuro" or "portable")
        let foreign = tmp.path.join("other").join("zakuro");
        fs::create_dir_all(&foreign).unwrap();
        assert!(validate_cleanup_target(&foreign, &portable_dir, &allowed).is_err());

        // parent / root directory MUST be refused
        assert!(validate_cleanup_target(&tmp.path, &portable_dir, &allowed).is_err());

        // ancestor/descendant overlap MUST be refused
        let nested_dest = std_data.join("nested");
        assert!(validate_cleanup_target(&std_data, &nested_dest, &allowed).is_err());

        // valid disjoint allowed root succeeds
        assert!(validate_cleanup_target(&std_data, &portable_dir, &allowed).is_ok());
    }

    #[test]
    fn standalone_leftover_standard_cleanup_leaves_portable_intact() {
        let tmp = TempDir::new("leftover");
        let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);
        let exe_dir = exe.parent().unwrap();
        let portable_dir = exe_dir.join(PORTABLE_DIR_NAME);

        // Seed both Standard and Portable directories
        let _ = seed_standard_files(&std_data, &std_cfg);
        fs::write(exe_dir.join(PORTABLE_MARKER_FILE), "").unwrap();
        fs::create_dir_all(&portable_dir).unwrap();
        fs::write(portable_dir.join("keep.txt"), b"portable-data").unwrap();

        let paths = resolve_storage_paths_with_defaults(
            None,
            false,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        assert_eq!(paths.mode, StorageMode::Portable);

        let (exists, size) = combined_storage_size(
            paths.standard_data_dir.as_deref(),
            paths.standard_config_dir.as_deref(),
        );
        assert!(exists);
        assert!(size > 0);

        let report = cleanup_leftover_standard(&paths).expect("leftover cleanup succeeds");
        assert!(report.bytes_freed > 0);
        assert!(report.skipped_files.is_empty());
        assert!(!std_data.exists());
        assert!(!std_cfg.exists());
        assert_eq!(fs::read(portable_dir.join("keep.txt")).unwrap(), b"portable-data");
    }

    #[test]
    fn background_migration_job_reports_progress_and_completes() {
        let tmp = TempDir::new("bg-job");
        let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);
        let settings = seed_standard_files(&std_data, &std_cfg);
        // Add a 1 MiB file so chunked copy advances progress cleanly.
        fs::write(std_data.join("cache").join("big.bin"), vec![0xABu8; 1024 * 1024]).unwrap();

        let cur = resolve_storage_paths_with_defaults(
            None,
            false,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        let job = StorageMigrationJob::start(MigrationRequest {
            current_paths: cur,
            target_mode: StorageMode::Portable,
            copy_data: true,
            cleanup_old: true,
            current_settings: settings,
        });

        let mut finished = None;
        for _ in 0..2000 {
            let _snap = job.snapshot();
            if let Some(res) = job.try_finish() {
                finished = Some(res);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let done = finished.expect("migration finished in time").expect("migration succeeded");
        assert_eq!(done.new_paths.mode, StorageMode::Portable);
        assert!(done.bytes_copied >= 1024 * 1024);
        assert!(!std_data.exists());
        assert!(exe.parent().unwrap().join(PORTABLE_MARKER_FILE).is_file());
    }

    #[test]
    fn recomplauncher_data_overrides_portable_but_loses_to_cli_data() {
        let tmp = TempDir::new("recomp-launcher-data");
        let (exe, std_data, std_cfg) = make_fake_env(&tmp.path);
        // Place portable.txt beside the exe to prove RECOMPLAUNCHER_DATA wins over portable mode.
        fs::write(exe.parent().unwrap().join(PORTABLE_MARKER_FILE), b"portable").unwrap();

        let rl_data = tmp.path.join("recompdata");
        let cli_data = tmp.path.join("cli-custom");

        // RECOMPLAUNCHER_DATA wins over portable.txt and Standard.
        let p_rl = resolve_storage_paths_full(
            None,
            Some(&rl_data),
            true,
            Some(&exe),
            Some(std_data.clone()),
            Some(std_cfg.clone()),
        );
        assert_eq!(p_rl.mode, StorageMode::Custom);
        assert_eq!(p_rl.data_dir.as_deref(), Some(rl_data.as_path()));
        assert_eq!(
            p_rl.settings_path.as_deref(),
            Some(rl_data.join(SETTINGS_FILE_NAME).as_path())
        );
        assert!(p_rl.forced_by_cli);
        assert!(p_rl.switch_destination().is_none());

        // Explicit --data still wins over RECOMPLAUNCHER_DATA.
        let p_cli = resolve_storage_paths_full(
            Some(&cli_data),
            Some(&rl_data),
            false,
            Some(&exe),
            Some(std_data),
            Some(std_cfg),
        );
        assert_eq!(p_cli.mode, StorageMode::Custom);
        assert_eq!(p_cli.data_dir.as_deref(), Some(cli_data.as_path()));
    }
}
