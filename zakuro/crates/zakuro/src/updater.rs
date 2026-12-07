//! In-app GitHub Releases auto-updater for desktop builds (Linux, Windows, macOS).
//!
//! - Uses `curl` (built into macOS, Windows 10/11, and Linux; falls back to `wget`
//!   on minimal Linux systems) so there are zero native TLS cross-compile deps.
//! - Stable channel checks `Angle-Brackets/UprisingRecompiled/releases/latest` and compares
//!   strict semver against `VERSION`.
//! - Pre-release / test channel checks recent GitHub Releases (including the
//!   `snapshots` pre-release) and compares both semver and asset `updated_at`
//!   timestamps against `<data_dir>/updates/installed.json` and the binary mtime,
//!   so testers can one-click self-update on every new test build.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const GITHUB_LATEST_URL: &str =
    "https://api.github.com/repos/Angle-Brackets/UprisingRecompiled/releases/latest";
const GITHUB_RELEASES_URL: &str =
    "https://api.github.com/repos/Angle-Brackets/UprisingRecompiled/releases?per_page=10";
pub const BETA_BUILDS_PAGE_URL: &str =
    "https://github.com/Angle-Brackets/UprisingRecompiled/releases/tag/beta-builds";
const BETA_BUILDS_TAG: &str = "beta-builds";
/// Grace window for `beta-builds` timestamp comparison on the same base semver so a Linux ARM64
/// tarball whose compile mtime is ~5–10 min earlier than CI upload does not immediately re-prompt.
const BETA_SAME_VER_GRACE_SECS: u64 = 20 * 60;

const RAW_VERSION: &str = include_str!("../../../../VERSION");
const MIN_VALID_ASSET_BYTES: u64 = 512 * 1024;
const AUTO_CHECK_DELAY: Duration = Duration::from_secs(4);
const USER_AGENT: &str = "UprisingRecompiled-Updater";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub tag: String,
    pub title: String,
    pub prerelease: bool,
    pub asset_name: String,
    pub download_url: String,
    pub asset_size: u64,
    pub asset_updated_at: String,
    pub notes_summary: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        checked_label: String,
    },
    Available(UpdateInfo),
    Downloading {
        info: UpdateInfo,
        downloaded: u64,
        total: u64,
    },
    Installing {
        tag: String,
    },
    ReadyToRestart {
        tag: String,
        message: String,
        relaunch_target: Option<PathBuf>,
    },
    Failed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct InstalledRecord {
    tag: String,
    asset_updated_at: String,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    updated_at: String,
}

enum WorkerMsg {
    Checked(Result<CheckOutcome, String>),
    Installed(Result<InstallOutcome, String>),
}

enum CheckOutcome {
    UpToDate(String),
    Available(UpdateInfo),
}

struct InstallOutcome {
    tag: String,
    message: String,
    relaunch_target: Option<PathBuf>,
}

pub struct Updater {
    state: UpdateState,
    started_at: Instant,
    auto_checked: bool,
    announced_tag: Option<String>,
    worker_rx: Option<mpsc::Receiver<WorkerMsg>>,
    download_progress: Option<(UpdateInfo, Arc<AtomicU64>)>,
}

/// Environment variable set to `"1"` by RecompLauncher when managing installs & updates.
pub const RECOMPLAUNCHER_ENV: &str = "RECOMPLAUNCHER";

/// Returns true when running under RecompLauncher (`RECOMPLAUNCHER=1`), in which case
/// all in-app self-update checks, downloads, and replacements must stay disabled.
pub fn is_managed_by_recomplauncher() -> bool {
    std::env::var(RECOMPLAUNCHER_ENV)
        .ok()
        .is_some_and(|v| v.trim() == "1")
}

impl Default for Updater {
    fn default() -> Self {
        Self::new()
    }
}

impl Updater {
    pub fn new() -> Self {
        if !is_managed_by_recomplauncher() {
            cleanup_old_binary();
        }
        Self {
            state: UpdateState::Idle,
            started_at: Instant::now(),
            auto_checked: false,
            announced_tag: None,
            worker_rx: None,
            download_progress: None,
        }
    }

    pub fn state(&self) -> &UpdateState {
        &self.state
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.state,
            UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Installing { .. }
        )
    }

    /// Triggers the silent startup check once after `AUTO_CHECK_DELAY`.
    pub fn maybe_auto_check(&mut self, enabled: bool, include_prereleases: bool, data_dir: Option<&Path>) {
        if is_managed_by_recomplauncher() || self.auto_checked || !enabled || self.is_busy() {
            return;
        }
        if self.started_at.elapsed() >= AUTO_CHECK_DELAY {
            self.auto_checked = true;
            self.start_check(include_prereleases, data_dir);
        }
    }

    /// Starts an asynchronous GitHub Releases check on a background thread.
    pub fn start_check(&mut self, include_prereleases: bool, data_dir: Option<&Path>) {
        if is_managed_by_recomplauncher() || self.is_busy() {
            return;
        }
        let Some(asset_name) = platform_asset_name() else {
            self.state = UpdateState::Failed(format!(
                "Auto-updater does not have a prebuilt asset for {}/{}.",
                std::env::consts::OS,
                std::env::consts::ARCH
            ));
            return;
        };
        self.state = UpdateState::Checking;
        self.download_progress = None;
        let data_dir = data_dir.map(Path::to_path_buf);
        let (tx, rx) = mpsc::channel();
        self.worker_rx = Some(rx);
        let spawn = std::thread::Builder::new()
            .name("kiu-update-check".to_owned())
            .spawn(move || {
                let res = check_for_update_blocking(asset_name, include_prereleases, data_dir.as_deref());
                let _ = tx.send(WorkerMsg::Checked(res));
            });
        if let Err(err) = spawn {
            self.worker_rx = None;
            self.state = UpdateState::Failed(format!("Could not start update checker: {err}"));
        }
    }

    /// Starts downloading & installing the currently available update in the background.
    /// On Android, opens the direct APK download URL in the system browser/downloader so Android's
    /// package installer can update in place without requiring `REQUEST_INSTALL_PACKAGES`.
    pub fn start_install(&mut self, data_dir: Option<&Path>) {
        if is_managed_by_recomplauncher() {
            return;
        }
        let UpdateState::Available(info) = self.state.clone() else {
            return;
        };
        #[cfg(target_os = "android")]
        {
            if crate::android_bridge::open_url(&info.download_url) {
                self.state = UpdateState::ReadyToRestart {
                    tag: info.tag.clone(),
                    message: "Opened APK download in your browser — tap the finished APK to update in place."
                        .to_owned(),
                    relaunch_target: None,
                };
            } else {
                self.state = UpdateState::Failed("Could not open browser for APK download.".to_owned());
            }
            let _ = data_dir;
            return;
        }
        #[cfg(not(target_os = "android"))]
        {
            let Some(data_dir) = data_dir.map(Path::to_path_buf) else {
                self.state = UpdateState::Failed("No data directory configured for update download.".to_owned());
                return;
            };
            let progress = Arc::new(AtomicU64::new(0));
            self.state = UpdateState::Downloading {
                info: info.clone(),
                downloaded: 0,
                total: info.asset_size,
            };
            self.download_progress = Some((info.clone(), Arc::clone(&progress)));
            let (tx, rx) = mpsc::channel();
            self.worker_rx = Some(rx);
            let spawn = std::thread::Builder::new()
                .name("kiu-update-install".to_owned())
                .spawn(move || {
                    let res = download_and_install_blocking(&info, &data_dir, &progress);
                    let _ = tx.send(WorkerMsg::Installed(res));
                });
            if let Err(err) = spawn {
                self.worker_rx = None;
                self.download_progress = None;
                self.state = UpdateState::Failed(format!("Could not start update installer: {err}"));
            }
        }
    }

    /// Polls background update jobs. Returns `Some(toast_text)` once when a new
    /// update is first discovered so the main window can show a gentle notification.
    pub fn poll(&mut self) -> Option<String> {
        if let Some((info, progress)) = &self.download_progress {
            let bytes = progress.load(Ordering::Relaxed);
            if bytes == u64::MAX {
                self.state = UpdateState::Installing {
                    tag: info.tag.clone(),
                };
            } else {
                self.state = UpdateState::Downloading {
                    info: info.clone(),
                    downloaded: bytes,
                    total: info.asset_size,
                };
            }
        }

        let msg = match &self.worker_rx {
            Some(rx) => match rx.try_recv() {
                Ok(msg) => Some(Ok(msg)),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
            },
            None => None,
        }?;

        self.worker_rx = None;
        self.download_progress = None;

        match msg {
            Ok(WorkerMsg::Checked(Ok(CheckOutcome::UpToDate(label)))) => {
                self.state = UpdateState::UpToDate {
                    checked_label: label,
                };
                None
            }
            Ok(WorkerMsg::Checked(Ok(CheckOutcome::Available(info)))) => {
                let key = format!("{}@{}", info.tag, info.asset_updated_at);
                let toast = if self.announced_tag.as_deref() != Some(key.as_str()) {
                    self.announced_tag = Some(key);
                    let label = if info.tag == BETA_BUILDS_TAG {
                        "Beta update available".to_owned()
                    } else if info.prerelease {
                        format!("Test build available ({})", info.tag)
                    } else {
                        format!("Update available: {}", info.tag)
                    };
                    let verb = if cfg!(target_os = "android") {
                        "download"
                    } else {
                        "install"
                    };
                    Some(format!("{label} — open Settings → System to {verb}"))
                } else {
                    None
                };
                self.state = UpdateState::Available(info);
                toast
            }
            Ok(WorkerMsg::Checked(Err(err))) => {
                log::warn!("updater: check failed: {err}");
                self.state = UpdateState::Failed(err);
                None
            }
            Ok(WorkerMsg::Installed(Ok(outcome))) => {
                log::info!(
                    "updater: installed {} (relaunch_target={:?})",
                    outcome.tag,
                    outcome.relaunch_target
                );
                self.state = UpdateState::ReadyToRestart {
                    tag: outcome.tag,
                    message: outcome.message,
                    relaunch_target: outcome.relaunch_target,
                };
                None
            }
            Ok(WorkerMsg::Installed(Err(err))) => {
                log::warn!("updater: install failed: {err}");
                self.state = UpdateState::Failed(err);
                None
            }
            Err(()) => {
                self.state = UpdateState::Failed("Update worker stopped unexpectedly.".to_owned());
                None
            }
        }
    }
}

/// Current release version string (from repo root `VERSION`, or `KIU_TEST_VERSION` override).
pub fn current_version() -> String {
    if let Ok(override_ver) = std::env::var("KIU_TEST_VERSION") {
        let trimmed = override_ver.trim();
        if !trimmed.is_empty() {
            return trimmed.trim_start_matches('v').to_owned();
        }
    }
    RAW_VERSION.trim().to_owned()
}

/// Expected GitHub Release asset name for the current OS/architecture.
pub fn platform_asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("uprising-recompiled-linux-x64.tar.gz"),
        ("linux", "aarch64") => Some("uprising-recompiled-linux-arm64.tar.gz"),
        ("windows", "x86_64") => Some("uprising-recompiled-windows-x64.zip"),
        ("macos", "aarch64") => Some("uprising-recompiled-macos-arm64.dmg"),
        ("android", "aarch64") => Some("uprising-recompiled-android-arm64-v8a.apk"),
        ("android", "x86_64") => Some("uprising-recompiled-android-x86_64.apk"),
        _ => None,
    }
}

/// Whether this platform's builds are distributed through the rolling `beta-builds` pre-release
/// (Android and Linux ARM64) rather than the stable `/releases/latest` release.
pub const fn is_beta_channel_platform() -> bool {
    cfg!(target_os = "android") || cfg!(all(target_os = "linux", target_arch = "aarch64"))
}

fn is_beta_channel_asset(asset_name: &str) -> bool {
    matches!(
        asset_name,
        "uprising-recompiled-linux-arm64.tar.gz"
            | "uprising-recompiled-android-arm64-v8a.apk"
            | "uprising-recompiled-android-x86_64.apk"
    )
}

/// Launches the updated binary/app bundle (captured BEFORE the swap, since on
/// Linux `/proc/self/exe` follows the renamed/deleted old inode after rename).
pub fn relaunch_updated_app(target: Option<&Path>) -> Result<(), String> {
    let exe = match target {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe().map_err(|e| format!("Could not locate executable: {e}"))?,
    };
    #[cfg(target_os = "macos")]
    {
        if exe.extension().and_then(|e| e.to_str()) == Some("app") {
            Command::new("open")
                .args(["-n", "-a"])
                .arg(&exe)
                .spawn()
                .map_err(|e| format!("Could not relaunch {}: {e}", exe.display()))?;
            return Ok(());
        }
        if let Some(app_bundle) = find_enclosing_app_bundle(&exe) {
            Command::new("open")
                .args(["-n", "-a"])
                .arg(&app_bundle)
                .spawn()
                .map_err(|e| format!("Could not relaunch {}: {e}", app_bundle.display()))?;
            return Ok(());
        }
    }
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    Command::new(&exe)
        .args(args)
        .spawn()
        .map_err(|e| format!("Could not relaunch {}: {e}", exe.display()))?;
    Ok(())
}

/// Removes a leftover `<exe>.old` left behind after a previous Windows/Linux update swap.
pub fn cleanup_old_binary() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let old = old_backup_path(&exe);
    if old.exists() {
        let _ = fs::remove_file(old);
    }
}

fn old_backup_path(exe: &Path) -> PathBuf {
    let mut name = exe.as_os_str().to_os_string();
    name.push(".old");
    PathBuf::from(name)
}

#[cfg(target_os = "macos")]
fn find_enclosing_app_bundle(exe: &Path) -> Option<PathBuf> {
    for ancestor in exe.ancestors() {
        if ancestor.extension().and_then(|e| e.to_str()) == Some("app") {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    let core = s.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Parses an ISO-8601 / RFC-3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into Unix seconds.
fn parse_rfc3339_unix(s: &str) -> Option<u64> {
    let s = s.trim();
    let (date, rest) = s.split_once('T')?;
    let time = rest.strip_suffix('Z').unwrap_or(rest).split(['.', '+', '-']).next()?;
    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    let mut t = time.split(':');
    let hour: u64 = t.next()?.parse().ok()?;
    let min: u64 = t.next()?.parse().ok()?;
    let sec: u64 = t.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    // Howard Hinnant's civil-from-days inverse (UTC days since 1970-01-01).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3600 + min * 60 + sec)
}

/// Extracts an embedded `(major, minor, patch)` version from a rolling beta release title such as
/// `"Beta Test Builds — Android & Linux ARM64 (v0.3.5-beta · abc1234)"`.
fn parse_title_semver(title: &str) -> Option<(u32, u32, u32)> {
    for token in title.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-')) {
        if let Some(rest) = token.strip_prefix(['v', 'V']) {
            if let Some(ver) = parse_semver(rest) {
                return Some(ver);
            }
        }
    }
    None
}

fn current_exe_mtime_unix() -> Option<u64> {
    #[cfg(target_os = "android")]
    {
        return crate::android_bridge::app_installed_unix_secs();
    }
    #[cfg(not(target_os = "android"))]
    {
        let exe = std::env::current_exe().ok()?;
        let meta = fs::metadata(exe).ok()?;
        let mtime = meta.modified().ok()?;
        mtime.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
    }
}

fn installed_record_path(data_dir: &Path) -> PathBuf {
    data_dir.join("updates").join("installed.json")
}

fn load_installed_record(data_dir: Option<&Path>) -> Option<InstalledRecord> {
    let path = installed_record_path(data_dir?);
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn save_installed_record(data_dir: &Path, info: &UpdateInfo) {
    let path = installed_record_path(data_dir);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let rec = InstalledRecord {
        tag: info.tag.clone(),
        asset_updated_at: info.asset_updated_at.clone(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&rec) {
        let _ = fs::write(path, json);
    }
}

fn summarize_notes(body: Option<&str>) -> String {
    let Some(body) = body else {
        return String::new();
    };
    body.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("!["))
        .take(3)
        .collect::<Vec<_>>()
        .join("  ")
}

fn select_update_from_releases(
    releases: &[GhRelease],
    asset_name: &str,
    current_ver: &str,
    include_prereleases: bool,
    installed: Option<&InstalledRecord>,
    exe_mtime_unix: Option<u64>,
) -> CheckOutcome {
    let cur_semver = parse_semver(current_ver).unwrap_or((0, 0, 0));
    let beta_channel = is_beta_channel_asset(asset_name);

    let mut best_stable: Option<UpdateInfo> = None;
    let mut best_prerelease: Option<UpdateInfo> = None;

    for rel in releases {
        if rel.draft {
            continue;
        }
        let is_beta_builds = rel.tag_name == BETA_BUILDS_TAG;
        if rel.prerelease && !include_prereleases && !(beta_channel && is_beta_builds) {
            continue;
        }
        let Some(asset) = rel.assets.iter().find(|a| a.name == asset_name).or_else(|| {
            match asset_name {
                "uprising-recompiled-windows-x64.exe" => rel
                    .assets
                    .iter()
                    .find(|a| a.name == "uprising-recompiled-windows-x64.zip"),
                "uprising-recompiled-windows-x64.zip" => rel
                    .assets
                    .iter()
                    .find(|a| a.name == "uprising-recompiled-windows-x64.exe"),
                _ => None,
            }
        }) else {
            continue;
        };
        let info = UpdateInfo {
            tag: rel.tag_name.clone(),
            title: rel.name.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| rel.tag_name.clone()),
            prerelease: rel.prerelease,
            asset_name: asset.name.clone(),
            download_url: asset.browser_download_url.clone(),
            asset_size: asset.size,
            asset_updated_at: asset.updated_at.clone(),
            notes_summary: summarize_notes(rel.body.as_deref()),
        };

        if let Some(rel_ver) = parse_semver(&rel.tag_name) {
            if rel_ver > cur_semver {
                if best_stable.as_ref().is_none_or(|b| parse_semver(&b.tag) < Some(rel_ver)) {
                    best_stable = Some(info);
                }
                continue;
            }
        }

        if rel.prerelease && (include_prereleases || (beta_channel && is_beta_builds)) && best_prerelease.is_none() {
            best_prerelease = Some(info);
        }
    }

    if let Some(stable) = best_stable {
        return CheckOutcome::Available(stable);
    }

    if let Some(pre) = best_prerelease {
        let already_installed = installed.is_some_and(|rec| {
            rec.tag == pre.tag
                && !pre.asset_updated_at.is_empty()
                && rec.asset_updated_at == pre.asset_updated_at
        });
        if already_installed {
            return CheckOutcome::UpToDate(format!(
                "Up to date ({} · {})",
                pre.tag,
                short_timestamp(&pre.asset_updated_at)
            ));
        }
        if pre.tag == BETA_BUILDS_TAG {
            if let Some(title_ver) = parse_title_semver(&pre.title) {
                if title_ver > cur_semver {
                    return CheckOutcome::Available(pre);
                }
                if title_ver < cur_semver {
                    return CheckOutcome::UpToDate(format!("Up to date (v{current_ver} · Beta)"));
                }
            }
        }
        let grace_secs = if pre.tag == BETA_BUILDS_TAG {
            BETA_SAME_VER_GRACE_SECS
        } else {
            60
        };
        let asset_ts = parse_rfc3339_unix(&pre.asset_updated_at);
        let is_newer_than_exe = match (asset_ts, exe_mtime_unix) {
            (Some(asset_t), Some(exe_t)) => asset_t > exe_t.saturating_add(grace_secs),
            (Some(_), None) => true,
            _ => true,
        };
        if is_newer_than_exe {
            return CheckOutcome::Available(pre);
        }
        let suffix = if pre.tag == BETA_BUILDS_TAG {
            "latest beta"
        } else {
            "latest test build"
        };
        return CheckOutcome::UpToDate(format!(
            "Up to date (v{current_ver} · {suffix} {})",
            short_timestamp(&pre.asset_updated_at)
        ));
    }

    CheckOutcome::UpToDate(format!("Up to date (v{current_ver})"))
}

fn short_timestamp(ts: &str) -> String {
    ts.replace('T', " ").trim_end_matches('Z').to_owned()
}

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

fn http_get_text(url: &str, timeout_secs: u32) -> Result<String, String> {
    #[cfg(target_os = "android")]
    {
        let _ = timeout_secs;
        return crate::android_bridge::http_get_text(url);
    }
    #[cfg(not(target_os = "android"))]
    {
        let curl = new_command("curl")
            .args([
                "-fSL",
                "--connect-timeout",
                "15",
                "--max-time",
                &timeout_secs.to_string(),
                "-H",
                "Accept: application/vnd.github+json",
                "-H",
                &format!("User-Agent: {USER_AGENT}"),
                url,
            ])
            .output();
        match curl {
            Ok(out) if out.status.success() => String::from_utf8(out.stdout)
                .map_err(|e| format!("Invalid UTF-8 in release response: {e}")),
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                Err(if err.is_empty() {
                    format!("HTTP request failed ({})", out.status)
                } else {
                    err
                })
            }
            Err(_) => {
                // Fallback to wget on minimal Linux installations without curl.
                let wget = new_command("wget")
                    .args([
                        "--quiet",
                        "--timeout=15",
                        &format!("--user-agent={USER_AGENT}"),
                        "--header=Accept: application/vnd.github+json",
                        "-O",
                        "-",
                        url,
                    ])
                    .output()
                    .map_err(|e| format!("Neither curl nor wget is available ({e})"))?;
                if wget.status.success() {
                    String::from_utf8(wget.stdout)
                        .map_err(|e| format!("Invalid UTF-8 in release response: {e}"))
                } else {
                    Err(format!("Release check failed ({})", wget.status))
                }
            }
        }
    }
}

fn download_file_with_progress(
    url: &str,
    dest: &Path,
    progress: &Arc<AtomicU64>,
) -> Result<(), String> {
    let _ = fs::remove_file(dest);
    let mut child = new_command("curl")
        .args([
            "-fSL",
            "--connect-timeout",
            "20",
            "--max-time",
            "300",
            "-H",
            &format!("User-Agent: {USER_AGENT}"),
            "-o",
        ])
        .arg(dest)
        .arg(url)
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
                .arg(dest)
                .arg(url)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
        })
        .map_err(|e| format!("Could not start downloader (curl/wget): {e}"))?;

    loop {
        if let Ok(meta) = fs::metadata(dest) {
            progress.store(meta.len(), Ordering::Relaxed);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if let Ok(meta) = fs::metadata(dest) {
                    progress.store(meta.len(), Ordering::Relaxed);
                }
                if status.success() {
                    return Ok(());
                }
                let mut err = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    use std::io::Read;
                    let _ = stderr.read_to_string(&mut err);
                }
                let err = err.trim();
                return Err(if err.is_empty() {
                    format!("Download failed ({status})")
                } else {
                    format!("Download failed: {err}")
                });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(80)),
            Err(e) => return Err(format!("Download wait error: {e}")),
        }
    }
}

fn check_for_update_blocking(
    asset_name: &str,
    include_prereleases: bool,
    data_dir: Option<&Path>,
) -> Result<CheckOutcome, String> {
    let fetch_all = include_prereleases || is_beta_channel_asset(asset_name);
    let url = if let Ok(custom) = std::env::var("KIU_UPDATE_API_URL") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            trimmed.to_owned()
        } else if fetch_all {
            GITHUB_RELEASES_URL.to_owned()
        } else {
            GITHUB_LATEST_URL.to_owned()
        }
    } else if fetch_all {
        GITHUB_RELEASES_URL.to_owned()
    } else {
        GITHUB_LATEST_URL.to_owned()
    };

    let body = http_get_text(&url, 20)?;
    let releases: Vec<GhRelease> = if body.trim_start().starts_with('[') {
        serde_json::from_str(&body).map_err(|e| format!("Could not parse GitHub releases list: {e}"))?
    } else {
        let one: GhRelease = serde_json::from_str(&body)
            .map_err(|e| format!("Could not parse GitHub release: {e}"))?;
        vec![one]
    };

    let cur_ver = current_version();
    let installed = load_installed_record(data_dir);
    let exe_mtime = current_exe_mtime_unix();
    Ok(select_update_from_releases(
        &releases,
        asset_name,
        &cur_ver,
        include_prereleases,
        installed.as_ref(),
        exe_mtime,
    ))
}

fn download_and_install_blocking(
    info: &UpdateInfo,
    data_dir: &Path,
    progress: &Arc<AtomicU64>,
) -> Result<InstallOutcome, String> {
    let updates_dir = data_dir.join("updates");
    fs::create_dir_all(&updates_dir)
        .map_err(|e| format!("Could not create updates folder: {e}"))?;

    let part_path = updates_dir.join(format!("{}.part", info.asset_name));
    let final_path = updates_dir.join(&info.asset_name);

    download_file_with_progress(&info.download_url, &part_path, progress)?;

    let meta = fs::metadata(&part_path).map_err(|e| format!("Downloaded file missing: {e}"))?;
    if meta.len() < MIN_VALID_ASSET_BYTES {
        let _ = fs::remove_file(&part_path);
        return Err(format!(
            "Downloaded file is unexpectedly small ({} bytes).",
            meta.len()
        ));
    }
    if info.asset_size > 0 && meta.len() != info.asset_size {
        let _ = fs::remove_file(&part_path);
        return Err(format!(
            "Download size mismatch ({} of {} bytes).",
            meta.len(),
            info.asset_size
        ));
    }
    let _ = fs::remove_file(&final_path);
    fs::rename(&part_path, &final_path)
        .map_err(|e| format!("Could not finalize downloaded asset: {e}"))?;

    // Signal UI to switch from download bar to "Installing..."
    progress.store(u64::MAX, Ordering::Relaxed);

    let outcome = install_downloaded_asset(&final_path, info)?;
    save_installed_record(data_dir, info);
    Ok(outcome)
}

#[cfg(target_os = "linux")]
fn install_downloaded_asset(tarball: &Path, info: &UpdateInfo) -> Result<InstallOutcome, String> {
    let head = read_head::<2>(tarball)?;
    if head != [0x1F, 0x8B] {
        return Err("Downloaded Linux archive is not a valid .tar.gz file.".to_owned());
    }
    let exe = std::env::current_exe().map_err(|e| format!("Could not locate current binary: {e}"))?;
    let exe_dir = exe
        .parent()
        .ok_or_else(|| "Current binary has no parent directory.".to_owned())?;

    let stage_dir = tarball
        .parent()
        .unwrap_or(exe_dir)
        .join(format!("extract_{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage_dir);
    fs::create_dir_all(&stage_dir).map_err(|e| format!("Could not create extract dir: {e}"))?;

    let status = new_command("tar")
        .args(["-xzf"])
        .arg(tarball)
        .arg("-C")
        .arg(&stage_dir)
        .status()
        .map_err(|e| format!("Could not run tar: {e}"))?;
    if !status.success() {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(format!("Failed to extract update archive ({status})."));
    }

    let extracted = stage_dir.join("uprising-recompiled");
    if !extracted.is_file() {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err("Update archive did not contain uprising-recompiled.".to_owned());
    }
    let elf = read_head::<4>(&extracted)?;
    if elf != *b"\x7fELF" {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err("Extracted binary is not a valid Linux ELF executable.".to_owned());
    }

    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(&extracted, fs::Permissions::from_mode(0o755));

    // Pre-flight shared-library / GLIBC compatibility check before touching the live binary.
    if let Ok(ldd_out) = new_command("ldd").arg(&extracted).output() {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&ldd_out.stdout),
            String::from_utf8_lossy(&ldd_out.stderr)
        );
        if let Some(missing) = combined
            .lines()
            .map(str::trim)
            .find(|l| l.contains("not found"))
        {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(format!(
                "Downloaded Linux build is incompatible with this system ({missing}). Keeping current binary."
            ));
        }
    }

    let new_in_place = exe_dir.join(".uprising-recompiled.new");
    let old_backup = old_backup_path(&exe);
    if let Err(err) = fs::copy(&extracted, &new_in_place) {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(format!(
            "Could not write update next to {} ({err}). Check folder permissions.",
            exe.display()
        ));
    }
    let _ = fs::remove_dir_all(&stage_dir);

    let _ = fs::set_permissions(&new_in_place, fs::Permissions::from_mode(0o755));

    let _ = fs::remove_file(&old_backup);
    fs::rename(&exe, &old_backup).map_err(|e| {
        let _ = fs::remove_file(&new_in_place);
        format!("Could not swap existing binary: {e}")
    })?;
    if let Err(err) = fs::rename(&new_in_place, &exe) {
        let _ = fs::rename(&old_backup, &exe);
        let _ = fs::remove_file(&new_in_place);
        return Err(format!("Could not install new binary (rolled back): {err}"));
    }
    let _ = fs::remove_file(&old_backup);

    Ok(InstallOutcome {
        tag: info.tag.clone(),
        message: format!("Installed {} — click Restart Now to launch the new build.", info.tag),
        relaunch_target: Some(exe),
    })
}

#[cfg(target_os = "windows")]
fn install_downloaded_asset(downloaded_asset: &Path, info: &UpdateInfo) -> Result<InstallOutcome, String> {
    let head = read_head::<2>(downloaded_asset)?;
    let exe = std::env::current_exe().map_err(|e| format!("Could not locate current binary: {e}"))?;
    let exe_dir = exe
        .parent()
        .ok_or_else(|| "Current binary has no parent directory.".to_owned())?;

    let new_in_place = exe_dir.join("uprising-recompiled.new.exe");
    let old_backup = old_backup_path(&exe);
    if head == *b"MZ" {
        fs::copy(downloaded_asset, &new_in_place).map_err(|e| {
            format!(
                "Could not stage update next to {} ({e}). Try moving the app to a writable folder.",
                exe.display()
            )
        })?;
    } else if head == *b"PK" {
        let stage_dir = exe_dir.join(format!("uprising-recompiled-stage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&stage_dir);
        fs::create_dir_all(&stage_dir).map_err(|e| {
            format!(
                "Could not create update staging directory {} ({e}). Try moving the app to a writable folder.",
                stage_dir.display()
            )
        })?;
        let stage_res = (|| -> Result<(), String> {
            let tar_ok = new_command("tar")
                .args(["-xf"])
                .arg(downloaded_asset)
                .arg("-C")
                .arg(&stage_dir)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !tar_ok {
                let staged_zip = stage_dir.join("update.zip");
                fs::copy(downloaded_asset, &staged_zip)
                    .map_err(|e| format!("Could not copy update archive for extraction: {e}"))?;
                let ps_ok = new_command("powershell")
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        "Expand-Archive -LiteralPath $env:ZAKURO_ZIP -DestinationPath $env:ZAKURO_STAGE -Force",
                    ])
                    .env("ZAKURO_ZIP", &staged_zip)
                    .env("ZAKURO_STAGE", &stage_dir)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                let _ = fs::remove_file(&staged_zip);
                if !ps_ok {
                    return Err("Could not extract Windows .zip update archive.".to_owned());
                }
            }
            let extracted_exe = [
                stage_dir.join("uprising-recompiled.exe"),
                stage_dir.join("uprising-recompiled-windows-x64.exe"),
            ]
            .into_iter()
            .find(|p| p.is_file())
            .ok_or_else(|| "Windows update archive did not contain uprising-recompiled.exe.".to_owned())?;
            if read_head::<2>(&extracted_exe)? != *b"MZ" {
                return Err("Extracted Windows update is not a valid .exe executable.".to_owned());
            }
            fs::copy(&extracted_exe, &new_in_place).map_err(|e| {
                format!(
                    "Could not stage update next to {} ({e}). Try moving the app to a writable folder.",
                    exe.display()
                )
            })?;
            let manifest = stage_dir.join("recomplauncher.json");
            if manifest.is_file() {
                let _ = fs::copy(&manifest, exe_dir.join("recomplauncher.json"));
            }
            Ok(())
        })();
        let _ = fs::remove_dir_all(&stage_dir);
        stage_res?;
    } else {
        return Err("Downloaded Windows update is not a valid .exe executable or .zip archive.".to_owned());
    }

    let _ = fs::remove_file(&old_backup);
    // Windows permits renaming a running .exe even though overwriting it directly fails.
    fs::rename(&exe, &old_backup).map_err(|e| {
        let _ = fs::remove_file(&new_in_place);
        format!("Could not rename running executable: {e}")
    })?;
    if let Err(err) = fs::rename(&new_in_place, &exe) {
        let _ = fs::rename(&old_backup, &exe);
        let _ = fs::remove_file(&new_in_place);
        return Err(format!("Could not swap updated executable (rolled back): {err}"));
    }

    Ok(InstallOutcome {
        tag: info.tag.clone(),
        message: format!("Installed {} — click Restart Now to launch the new build.", info.tag),
        relaunch_target: Some(exe),
    })
}

#[cfg(target_os = "macos")]
fn install_downloaded_asset(dmg_path: &Path, info: &UpdateInfo) -> Result<InstallOutcome, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not locate current binary: {e}"))?;
    let Some(current_app) = find_enclosing_app_bundle(&exe) else {
        // Running as a standalone binary outside a .app bundle: open the notarized DMG in Finder.
        let _ = new_command("open").arg(dmg_path).spawn();
        return Ok(InstallOutcome {
            tag: info.tag.clone(),
            message: format!("Downloaded {} and opened the .dmg installer.", info.tag),
            relaunch_target: None,
        });
    };
    let Some(app_parent) = current_app.parent() else {
        let _ = new_command("open").arg(dmg_path).spawn();
        return Ok(InstallOutcome {
            tag: info.tag.clone(),
            message: format!("Downloaded {} and opened the .dmg installer.", info.tag),
            relaunch_target: None,
        });
    };

    let mount_point = dmg_path
        .parent()
        .unwrap_or(app_parent)
        .join(format!("mnt_{}", std::process::id()));
    let _ = fs::create_dir_all(&mount_point);

    let attach = new_command("hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mount_point)
        .arg(dmg_path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Could not mount update DMG: {e}"))?;
    if !attach.status.success() {
        let _ = fs::remove_dir_all(&mount_point);
        return Err(format!(
            "Failed to mount DMG: {}",
            String::from_utf8_lossy(&attach.stderr).trim()
        ));
    }

    let result = (|| -> Result<InstallOutcome, String> {
        let new_app = fs::read_dir(&mount_point)
            .map_err(|e| format!("Could not inspect mounted DMG: {e}"))?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().and_then(|e| e.to_str()) == Some("app"))
            .ok_or_else(|| "Mounted DMG did not contain a .app bundle.".to_owned())?;

        // Stage into the app's parent folder with ditto to preserve code signatures & stapled tickets.
        let staged_app = app_parent.join(".uprising-update.app");
        let backup_app = app_parent.join(".uprising-old.app");
        let _ = fs::remove_dir_all(&staged_app);

        let copy_ok = new_command("ditto")
            .arg(&new_app)
            .arg(&staged_app)
            .status()
            .is_ok_and(|s| s.success());
        if !copy_ok {
            // Likely a read-only mount (e.g. launched directly from DMG) or /Applications needing admin.
            let _ = fs::remove_dir_all(&staged_app);
            let _ = new_command("open").arg(dmg_path).spawn();
            return Ok(InstallOutcome {
                tag: info.tag.clone(),
                message: format!(
                    "Downloaded {} — drag the new app into Applications from the opened DMG.",
                    info.tag
                ),
                relaunch_target: None,
            });
        }

        let _ = fs::remove_dir_all(&backup_app);
        fs::rename(&current_app, &backup_app).map_err(|e| {
            let _ = fs::remove_dir_all(&staged_app);
            format!("Could not replace app bundle: {e}")
        })?;
        if let Err(err) = fs::rename(&staged_app, &current_app) {
            let _ = fs::rename(&backup_app, &current_app);
            let _ = fs::remove_dir_all(&staged_app);
            return Err(format!("Could not move updated app into place (rolled back): {err}"));
        }
        let _ = fs::remove_dir_all(&backup_app);

        Ok(InstallOutcome {
            tag: info.tag.clone(),
            message: format!("Installed {} — click Restart Now to launch the new build.", info.tag),
            relaunch_target: Some(current_app.clone()),
        })
    })();

    let _ = new_command("hdiutil")
        .args(["detach", "-force"])
        .arg(&mount_point)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = fs::remove_dir_all(&mount_point);
    result
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
fn install_downloaded_asset(_path: &Path, _info: &UpdateInfo) -> Result<InstallOutcome, String> {
    Err("Self-update is not supported on this platform.".to_owned())
}

fn read_head<const N: usize>(path: &Path) -> Result<[u8; N], String> {
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let mut buf = [0u8; N];
    file.read_exact(&mut buf)
        .map_err(|e| format!("Downloaded file truncated ({}): {e}", path.display()))?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_release(tag: &str, prerelease: bool, asset: &str, updated_at: &str) -> GhRelease {
        GhRelease {
            tag_name: tag.to_owned(),
            name: Some(format!("Release {tag}")),
            prerelease,
            draft: false,
            body: Some("Bug fixes and polish.".to_owned()),
            assets: vec![GhAsset {
                name: asset.to_owned(),
                browser_download_url: format!("https://example.invalid/{asset}"),
                size: 10_000_000,
                updated_at: updated_at.to_owned(),
            }],
        }
    }

    #[test]
    fn parses_semver_and_rfc3339_timestamps() {
        assert_eq!(parse_semver("v0.2.0"), Some((0, 2, 0)));
        assert_eq!(parse_semver("0.2.1-rc1"), Some((0, 2, 1)));
        assert_eq!(parse_semver("snapshots"), None);
        assert_eq!(parse_rfc3339_unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_unix("2026-11-28T18:00:00Z"), Some(1_795_888_800));
    }

    #[test]
    fn stable_channel_ignores_prereleases_and_detects_newer_semver() {
        let asset = "uprising-recompiled-linux-x64.tar.gz";
        let releases = vec![
            mk_release("snapshots", true, asset, "2026-11-28T20:00:00Z"),
            mk_release("v0.2.0", false, asset, "2026-11-28T18:00:00Z"),
        ];
        assert!(matches!(
            select_update_from_releases(&releases, asset, "0.2.0", false, None, Some(1_795_880_000)),
            CheckOutcome::UpToDate(_)
        ));
        assert!(matches!(
            select_update_from_releases(&releases, asset, "0.1.9", false, None, Some(1_795_880_000)),
            CheckOutcome::Available(info) if info.tag == "v0.2.0"
        ));
    }

    #[test]
    fn prerelease_channel_tracks_snapshot_updates_by_timestamp_and_installed_record() {
        let asset = "uprising-recompiled-linux-x64.tar.gz";
        let releases = vec![
            mk_release("snapshots", true, asset, "2026-11-28T20:00:00Z"),
            mk_release("v0.1.3", false, "uprising_nx.nro", "2026-11-26T00:00:00Z"),
        ];
        let old_exe_ts = parse_rfc3339_unix("2026-11-28T18:00:00Z").unwrap();
        assert!(matches!(
            select_update_from_releases(&releases, asset, "0.2.0", true, None, Some(old_exe_ts)),
            CheckOutcome::Available(info) if info.tag == "snapshots" && info.prerelease
        ));
        // Once installed, the same snapshot timestamp is reported as up to date.
        let installed = InstalledRecord {
            tag: "snapshots".to_owned(),
            asset_updated_at: "2026-11-28T20:00:00Z".to_owned(),
        };
        assert!(matches!(
            select_update_from_releases(&releases, asset, "0.2.0", true, Some(&installed), Some(old_exe_ts)),
            CheckOutcome::UpToDate(_)
        ));
    }

    #[test]
    fn windows_selector_falls_back_to_zip_archive_when_standalone_exe_is_absent() {
        let primary = "uprising-recompiled-windows-x64.exe";
        let fallback_zip = "uprising-recompiled-windows-x64.zip";
        let releases = vec![mk_release("v0.3.3", false, fallback_zip, "2026-11-30T12:00:00Z")];
        assert!(matches!(
            select_update_from_releases(&releases, primary, "0.3.2", false, None, Some(1_795_880_000)),
            CheckOutcome::Available(info) if info.tag == "v0.3.3" && info.asset_name == fallback_zip
        ));
    }

    #[test]
    fn beta_channel_assets_track_beta_builds_without_opt_in_and_respect_title_semver() {
        for asset in [
            "uprising-recompiled-linux-arm64.tar.gz",
            "uprising-recompiled-android-arm64-v8a.apk",
        ] {
            let mut beta_rel = mk_release("beta-builds", true, asset, "2026-12-03T12:15:00Z");
            beta_rel.name = Some("Beta Test Builds — Android & Linux ARM64 (v0.3.6-beta · deadbee)".to_owned());
            let releases = vec![beta_rel];
            let now_ts = parse_rfc3339_unix("2026-12-03T12:10:00Z").unwrap();

            // Even with `include_prereleases = false`, beta-channel platforms detect newer beta-builds semver.
            assert!(matches!(
                select_update_from_releases(&releases, asset, "0.3.5", false, None, Some(now_ts)),
                CheckOutcome::Available(info) if info.tag == "beta-builds" && info.asset_name == asset
            ));

            // Same base semver within 20-minute CI compile-to-upload grace window is UpToDate.
            assert!(matches!(
                select_update_from_releases(&releases, asset, "0.3.6", false, None, Some(now_ts)),
                CheckOutcome::UpToDate(_)
            ));

            // Same base semver uploaded a full day later IS detected as a new beta rebuild.
            let old_install_ts = parse_rfc3339_unix("2026-12-02T12:00:00Z").unwrap();
            assert!(matches!(
                select_update_from_releases(&releases, asset, "0.3.6", false, None, Some(old_install_ts)),
                CheckOutcome::Available(info) if info.tag == "beta-builds"
            ));

            // Newer local semver is never downgraded to an older beta-builds release.
            assert!(matches!(
                select_update_from_releases(&releases, asset, "0.3.7", false, None, Some(old_install_ts)),
                CheckOutcome::UpToDate(_)
            ));
        }
    }
}
