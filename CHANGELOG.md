# Changelog

All notable changes to **Kid Icarus: Uprising Recompiled** *(formerly **UprisingNX**)* are documented in this file.

## [0.2.2] - 2026-11-29

### Fixed
- **Controller Right Stick Moving Pit (Desktop):** Consumed the 3DS Circle Pad Pro C-stick (`input.c_stick_x` / `input.c_stick_y`) on desktop so *Kid Icarus: Uprising*'s built-in left-handed Circle Pad Pro handler never moves Pit while aiming with the right stick.
- **Nintendo Switch Pro Controller Gyro Aiming (Desktop):**
  - Sent required neutral rumble bytes (`[0x00, 0x01, 0x40, 0x40, ...]`) with Switch Pro subcommands and added a USB HID handshake fallback (`0x80 0x02` / `0x80 0x04`) for Windows & macOS.
  - Ignored all-zero `0x30` IMU payloads so disabled-IMU frames never poison bias calibration, automatically re-enabled IMU (`0x40 0x01`) when Linux `hid_nintendo` leaves it asleep, and fixed Switch Pro roll-to-yaw sign (`-gz - ROLL_BLEND * gx`).

### Added
- **Invert Horizontal Aim Option:** Added **Invert horizontal aim** toggles right above **Invert vertical aim** in both **Settings → Controller** (`pad_invert_x`) and **Settings → Controls** (`invert_aim_x`).

## [0.2.1] - 2026-11-29

### Fixed
- **Windows & All-Platform High-FPS (>60 FPS) Frame Pacing:**
  - Enabled Windows 1 ms system timer resolution (`timeBeginPeriod(1)` RAII guard) and tuned spin-tail headroom so `90 / 120 / 144 / 165 / 240 FPS` caps no longer oversleep on Windows' default 15.6 ms timer tick.
  - Phase-locked arbitrary-`t` 3D interpolation (`replay_start`) to the scheduled 30 Hz cadence with catch-up clamping and `(epoch, t)` replay deduplication, eliminating periodic 33 ms micro-stutters and preventing `Uncapped` mode from flooding the GPU queue.
- **Simplified Chinese Shared Font Support (Fixes #4):**
  - Added Simplified Chinese CJK characters (`kiu_cn_chars.txt`, thanks to `@jinchongr117-collab`) to the 3DS shared font stand-in (`8,180` glyphs, comfortably within `BLOCK_LIMIT`).
  - Added automatic Simplified Chinese fallback font loading across all four platforms: `PlSharedFontType_ChineseSimplified` on Nintendo Switch, `msyh.ttc`/`simhei.ttf` on Windows, `PingFang.ttc`/`STHeiti` on macOS, and `NotoSansCJK` SC subfont / `fc-match :lang=zh-cn` on Linux.

## [0.2.0] - 2026-11-28

### Added
- **Native PC & macOS Port (`uprising-recompiled`):** Self-bootstrapping ahead-of-time (AOT) recompilation of *Kid Icarus: Uprising* now runs natively on **Windows (x64)**, **macOS (Apple Silicon `arm64`)**, and **Linux / Steam Deck (x64)** alongside **Nintendo Switch**.
  - **x86-64 AOT Backend:** Direct ARMv6K / Thumb-1 / VFPv2 → x86-64 compiler (`zakuro/crates/zakuro-aot/src/compiler_x64/`) with 1.0× instruction deduplication, direct-mapped icache, and fast first-launch ROM compilation.
  - **macOS Apple Silicon Support:** Native `MAP_JIT` + `pthread_jit_write_protect_np` + 16 KiB page support, bundled `MoltenVK >= 1.3.0` (`VK_KHR_portability_enumeration` / `VK_KHR_portability_subset`), `.app` + `.dmg` bundler (`scripts/pc/build-macos.sh`), Hardened Runtime entitlements, and automated Apple Developer ID signing + notarization in CI.
  - **Up to 16× HD Upscaling & Hardware-Aware Defaults:** Vulkan 1.3 renderer with automatic first-launch quality/resolution profiling matched to your GPU class and monitor resolution.
  - **High-Refresh & Uncapped FPS (`30 / 60 / 90 / 120 / 144 / 165 / 240 / Uncapped`):** Selectable FPS limit in **Settings → Graphics** backed by a double-buffered arbitrary-`t` GPU 3D frame interpolation engine that renders smooth intermediate 3D frames on the fly while keeping emulation speed and audio locked to 1×.
  - **Display Modes (`Windowed`, `Windowed Borderless`, `Fullscreen`):** Full window-mode selector in **Settings → Graphics** and **Audio & Window** (`F11` / `Alt+Enter` toggle) with proper Wayland/desktop size and decoration restoration on exiting fullscreen.
  - **Keyboard + Mouse, Twin-Stick & Native HID Gyro Aiming:** Direct 1:1 mouse aiming (`WASD` move, `LMB` fire, `Hold RMB` camera view, `Middle Click` / `R` camera level & Z-target, `T` center reticle, `F` use power, scroll cycle powers, rebindable `F2` toggle bottom screen), Switch-parity twin-stick + Z-targeting (`L`/`ZL`/`ZR` fire), and native HID gyroscope support (`hidapi`) for DualSense, DualShock 4, Switch Pro, and Steam Deck controllers.
  - **Unified Kid Icarus Parchment UI:** Animated 5-tab Settings screen (`Graphics`, `Audio & Window`, `Controls`, `Controller`, `System`) with action-first keyboard & controller bindings, live stick/deadzone visualizer, auto-detected button glyph styles (`Xbox` / `PlayStation` / `Nintendo`), first-launch ROM importer, and in-game `Esc` Pause menu.
  - **In-App 3DS Save Importer/Exporter:** Import/export decrypted `.SAV` files or Checkpoint/Citra folders from **Settings → System → Save Data** with automatic timestamped backups, validation, non-blocking OS file pickers, and instant reload.
  - **Cross-Platform Desktop Auto-Updater:** Silent startup update check and one-click in-app updates (Linux `.tar.gz` with `ldd` pre-flight check, Windows `.exe`, signed+notarized macOS `.dmg`) with Stable and opt-in Pre-release channels.
- **3-Platform Desktop CI:** GitHub Actions (`tag-build.yml`) builds Linux (`ubuntu-24.04` / `glibc <= 2.39`), Windows x64, and signed+notarized macOS Apple Silicon `.dmg`, and runs native Apple Silicon `zakuro-aot` tests on `macos-15`.

### Fixed
- **Fresh-install "Select a Mii." progression & deadlock (PC & Nintendo Switch):**
  - Automatically seeds a valid default console Mii database (`CFL_DB.dat` / `CFL_OldDB.dat`) and `frd:u::GetMyMii` using your configured Player Nickname when no Mii exists, so brand-new installs can create new save files immediately without needing a dumped 3DS NAND.
  - Fixed `APT::IsRegistered(0x401..=0x4FF)` returning `true` prematurely before `PrepareToStartLibraryApplet`, which caused KIU's Mii Selector (`0x402`) flow to deadlock on a blank bottom screen waiting for `SIGNAL_RESPONSE`.
- **5 AArch64 AOT compiler correctness fixes (benefits both Nintendo Switch and Apple Silicon):**
  - `STREX*` now unconditionally clears the exclusive monitor on both pass and fail.
  - `UMULLS` / `SMULLS` / `UMLALS` / `SMLALS` no longer corrupt guest `CPSR.C` when testing the 64-bit zero flag.
  - Added `STALE_PTR` checks on function entry so patched/stale direct-called and tail-jumped callees unwind cleanly after `LoadedAot::check()`.
  - Lowered `VCVTR` natively via `FRINTI` + `FCVTZS`/`FCVTZU` (honoring `FPSCR.RMode` and `FPSCR.FZ` with zero interpreter fallbacks).
  - Isolated host `FPCR` across `LoadedAot::enter` and Rust helper calls.

---

## [0.1.3] - 2026-11-26

### Fixed
- **1-line & chapter-intro battle subtitle alignment:** Fixed a regression from `v0.1.1` where short/medium single-line subtitles (narrower than `200 px` or shorter than `20 px`) were rejected by `is_top_subtitle_quad` and left-aligned instead of centered. Also made 512×128 glyph line tracking (`note_text`) unconditional and preserved `text_lines` across transitions/pauses so the opening subtitle of a chapter, post-cutscene lines, and mid-dialogue pauses stay centered while keeping Chapter End bonus labels untouched.
- **Arms Altar Redeem Hearts blackout:** Fixed a false-positive in Chapter Select detection (`chapter_step`) that triggered prematurely on `512x256 Etc1` → `128x128 Etc1A4` when hovering **Redeem Hearts** (*Buy weapons.*) in Arms Altar, blacking out the temple background and squishing the buttons. Chapter Select now waits for its `256x64 Etc1` stage preview banner before activating.

### Documentation
- Added a minimalist Switch controls diagram (`docs/controls.svg`) to `README.md`.

---

## [0.1.2] - 2026-11-25

### Added
- **Minecraft-style `versions.json` manifest:** In-app Switch auto-updater now reads `versions.json` directly from the rolling `snapshots` archive release (avoiding GitHub REST API rate limits, with automatic fallback to the GitHub Releases API).
- **In-app Version History picker:** Added **Settings → Save & System → Version history** to browse past official releases (and archived snapshots on the Pre-release channel) and upgrade or roll back directly on the Switch.
- **Rolling `snapshots` pre-release archive:** Consolidated pre-release / RC binaries under a single rolling `snapshots` pre-release with `scripts/snapshot.sh`.

---

## [0.1.1] - 2026-11-25

### Fixed
- **Land Battle Y-axis inversion (#1):** Pushing the right stick or tilting the gyro upward on foot now consistently aims upward.
- **Orbit & air-battle reticle stability:** Suppressed idle auto-centering and orbit screen-follow drift so the crosshair stays locked on target while strafing or orbiting (including the Chapter 25 Great Sacred Treasure battle).
- **Chapter End bonus alignment:** Prevented Chapter End bonus labels from being intercepted and shifted by battle subtitle centering.

### Added
- **Separate Air & Ground Invert Y settings:** Independent **Invert Y (air)** and **Invert Y (ground)** toggles in **Settings → Controls** with automatic migration of existing `settings.ini` values.
- **Upgraded Z-targeting & split recenter controls:** Split **R** (Quick Turn / 2-tier Z-targeting + reticle center), **Y** (reticle-only center on foot), and **L3** (behind-Pit camera + reticle center).
- **Merged 16:9 in-battle Pause screen:** Main Pause, Options/Controls/Volume, Quit Confirmation, and Remove Display (photo mode) render seamlessly over the frozen top screen.
- **Opt-in Pre-release update channel:** Added **Settings → Save & System → Update channel** (`Stable` vs `Pre-release`).

---

## [0.1.0] - 2026-11-24

### Added
- First public release of **UprisingNX**: self-bootstrapping ARMv6K → AArch64 AOT recompiler on Nintendo Switch, native 16:9 presentation, dual-stick + gyro aiming, 2-zone Z-targeting, baked-in 493-key PICA200 shader warmup, 3DS save import/export, and in-app OTA auto-updater.
