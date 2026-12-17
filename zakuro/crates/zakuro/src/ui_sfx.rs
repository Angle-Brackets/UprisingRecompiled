//! Copyright-safe runtime extractor and UI event helpers for authentic
//! Kid Icarus: Uprising menu sound effects.
//!
//! No copyrighted audio is shipped in this repository. When the user boots
//! their own decrypted Kid Icarus: Uprising ROM (USA, EUR, or JP),
//! [`UiSfxBank::load_from_rom`] reads `resident/02.snd` (`CSAR`) from
//! `<region>/0.arc` (`darc`) in RomFS and decodes four resident `CWAR[0]`
//! DSP-ADPCM `CWAV` clips directly into memory:
//! - Wave 4 (`24000 Hz`, 61 ms)  -> [`UiSfxKind::Click`] (Chapter Select tap/click)
//! - Wave 1 (`24000 Hz`, 430 ms) -> [`UiSfxKind::Confirm`] (KIU confirm chime)
//! - Wave 0 (`24000 Hz`, 143 ms) -> [`UiSfxKind::Back`] (KIU back / cancel)
//! - Wave 18 (`20000 Hz * 1.2 = 24000 Hz`, 45 ms) -> [`UiSfxKind::Scroll`]
//!   (Chapter Select scrollbar tick, pitched 1.2x matching `CWSD[0]` entry 25)

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use zakuro_fs::{RomFs, RomImage, Title};

/// Decoded mono floating-point audio clip ready for lock-free/low-latency
/// mixing on the host audio callback thread.
#[derive(Clone, Debug)]
pub struct UiSfxClip {
    pub samples: Arc<[f32]>,
    pub sample_rate: f64,
}

/// Semantic UI sound effect slots used by the Escape pause menu, Settings,
/// Multiplayer, and HUD editor overlays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UiSfxKind {
    /// Crisp Chapter Select button/option click (`CWAR[0]` wave 4).
    Click,
    /// Primary action confirm chime (`CWAR[0]` wave 1).
    Confirm,
    /// Back / cancel / close (`CWAR[0]` wave 0).
    Back,
    /// Chapter Select scrollbar tick (`CWAR[0]` wave 18 @ 1.2x pitch).
    Scroll,
}

impl UiSfxKind {
    /// Default playback gain calibrated to match KIU's in-game DSP mix.
    pub fn default_gain(self) -> f32 {
        match self {
            UiSfxKind::Click => 0.38,
            UiSfxKind::Confirm => 0.30,
            UiSfxKind::Back => 0.28,
            UiSfxKind::Scroll => 0.20,
        }
    }
}

/// Bank of decoded KIU UI sound effects extracted at runtime from the loaded ROM.
#[derive(Clone, Debug, Default)]
pub struct UiSfxBank {
    pub click: Option<UiSfxClip>,
    pub confirm: Option<UiSfxClip>,
    pub back: Option<UiSfxClip>,
    pub scroll: Option<UiSfxClip>,
}

impl UiSfxBank {
    pub fn clip(&self, kind: UiSfxKind) -> Option<&UiSfxClip> {
        match kind {
            UiSfxKind::Click => self.click.as_ref(),
            UiSfxKind::Confirm => self.confirm.as_ref(),
            UiSfxKind::Back => self.back.as_ref(),
            UiSfxKind::Scroll => self.scroll.as_ref(),
        }
    }

    pub fn loaded_count(&self) -> usize {
        [&self.click, &self.confirm, &self.back, &self.scroll]
            .into_iter()
            .filter(|c| c.is_some())
            .count()
    }

    /// Extracts and decodes the UI SFX clips from a decrypted Kid Icarus: Uprising
    /// ROM image (`.3ds`, `.cci`, `.zcci`, `.cia`, `.cxi`).
    pub fn load_from_rom(rom_path: &Path) -> Result<Self, String> {
        let started = Instant::now();
        let title = Title::load(rom_path)
            .map_err(|err| format!("failed to open ROM {}: {err}", rom_path.display()))?;
        let romfs = title
            .romfs
            .as_ref()
            .ok_or_else(|| format!("ROM {} has no RomFS", rom_path.display()))?;
        let bank = Self::load_from_romfs(title.image(), romfs)?;
        log::info!(
            "ui_sfx: extracted {}/4 KIU menu SFX from ROM in {:.1} ms",
            bank.loaded_count(),
            started.elapsed().as_secs_f64() * 1000.0
        );
        Ok(bank)
    }

    /// Extracts and decodes the UI SFX clips from an already-opened RomFS.
    pub fn load_from_romfs(image: &RomImage, romfs: &RomFs) -> Result<Self, String> {
        let (arc_path, arc_offset, arc_size) = find_zero_arc(romfs)
            .ok_or_else(|| "could not locate <region>/0.arc in RomFS".to_string())?;
        let snd02 = read_darc_entry_from_image(image, arc_offset, arc_size, "02.snd")
            .ok_or_else(|| format!("could not locate resident/02.snd inside {arc_path}"))?;
        Self::parse_from_csar(&snd02)
    }

    /// Parses the resident `02.snd` (`CSAR`) sound archive and decodes `CWAR[0]`
    /// waves 0, 1, 4, and 18. Individual wave failures degrade silently to `None`
    /// so partial or modded sound archives never crash.
    pub fn parse_from_csar(csar: &[u8]) -> Result<Self, String> {
        let cwar0 = find_first_cwar_in_csar(csar)
            .ok_or_else(|| "could not locate CWAR[0] inside resident/02.snd".to_string())?;
        let click = decode_cwar_wave(cwar0, 4, 1.0).ok();
        let confirm = decode_cwar_wave(cwar0, 1, 1.0).ok();
        let back = decode_cwar_wave(cwar0, 0, 1.0).ok();
        // KIU's CWSD[0] entry 25 pitches wave 18 (20000 Hz) by 1.2x -> 24000 Hz.
        let scroll = decode_cwar_wave(cwar0, 18, 1.2).ok();
        Ok(Self {
            click,
            confirm,
            back,
            scroll,
        })
    }
}

// ---------------------------------------------------------------------------
// egui per-frame UI SFX queue & scrollbar/slider trackers
// ---------------------------------------------------------------------------

const SFX_QUEUE_ID: &str = "kiu_ui_sfx_queue";
const SCROLL_TRACK_ID: &str = "kiu_ui_sfx_scroll_track";
const SLIDER_TRACK_ID: &str = "kiu_ui_sfx_slider_track";

/// Minimum accumulated scroll distance (in logical points) before firing a
/// scrollbar tick. Tuned so a single mouse wheel notch (~40-50 pt) ticks once
/// and smooth drags tick rhythmically without chattering.
const SCROLL_TICK_DISTANCE: f32 = 22.0;
/// Minimum time between consecutive scrollbar ticks (~18 ticks/sec max).
const SCROLL_TICK_COOLDOWN: Duration = Duration::from_millis(55);
/// Single-frame offset jumps larger than this are treated as tab switches or
/// programmatic resets rather than user scrolling.
const SCROLL_JUMP_THRESHOLD: f32 = 240.0;
/// Minimum time between slider drag tick SFX.
const SLIDER_TICK_COOLDOWN: Duration = Duration::from_millis(75);

#[derive(Clone, Default)]
struct PendingSfxQueue {
    events: Vec<UiSfxKind>,
}

#[derive(Clone, Copy)]
struct ScrollEntry {
    last_y: f32,
    accum: f32,
    last_tick: Instant,
    last_seen: Instant,
}

#[derive(Clone, Default)]
struct ScrollTrackers {
    entries: HashMap<egui::Id, ScrollEntry>,
}

#[derive(Clone, Default)]
struct SliderTrackers {
    last_tick: Option<Instant>,
}

/// Enqueues a UI sound effect to be played at the end of the current egui frame.
/// Duplicate sounds of the same kind within a single frame are deduplicated.
pub fn emit(ctx: &egui::Context, kind: UiSfxKind) {
    let id = egui::Id::new(SFX_QUEUE_ID);
    ctx.data_mut(|data| {
        let queue = data.get_temp_mut_or_default::<PendingSfxQueue>(id);
        if !queue.events.contains(&kind) {
            queue.events.push(kind);
        }
    });
}

/// Drains all UI sound effects queued during the current egui frame.
pub fn take_pending(ctx: &egui::Context) -> Vec<UiSfxKind> {
    let id = egui::Id::new(SFX_QUEUE_ID);
    ctx.data_mut(|data| {
        let queue = data.get_temp_mut_or_default::<PendingSfxQueue>(id);
        std::mem::take(&mut queue.events)
    })
}

/// Tracks vertical scroll offset changes for a `ScrollArea` and emits a KIU
/// scrollbar tick (`UiSfxKind::Scroll`) whenever the user scrolls by at least
/// [`SCROLL_TICK_DISTANCE`] points (rate-limited by [`SCROLL_TICK_COOLDOWN`]).
pub fn track_scroll(ctx: &egui::Context, scroll_id: egui::Id, offset_y: f32) {
    if !offset_y.is_finite() {
        return;
    }
    let now = Instant::now();
    let store_id = egui::Id::new(SCROLL_TRACK_ID);
    let mut should_tick = false;
    ctx.data_mut(|data| {
        let trackers = data.get_temp_mut_or_default::<ScrollTrackers>(store_id);
        // Prune stale scroll areas that haven't been rendered for > 30 seconds.
        if trackers.entries.len() > 32 {
            trackers
                .entries
                .retain(|_, e| now.saturating_duration_since(e.last_seen) < Duration::from_secs(30));
        }
        match trackers.entries.get_mut(&scroll_id) {
            Some(entry) => {
                let stale = now.saturating_duration_since(entry.last_seen) > Duration::from_millis(500);
                entry.last_seen = now;
                if stale {
                    // ScrollArea was hidden (e.g. menu reopened or tab revisited).
                    entry.last_y = offset_y;
                    entry.accum = 0.0;
                    return;
                }
                let dy = (offset_y - entry.last_y).abs();
                entry.last_y = offset_y;
                if dy > SCROLL_JUMP_THRESHOLD {
                    // Programmatic reset / layout jump.
                    entry.accum = 0.0;
                    return;
                }
                if dy >= 0.5 {
                    entry.accum += dy;
                    if entry.accum >= SCROLL_TICK_DISTANCE
                        && now.saturating_duration_since(entry.last_tick) >= SCROLL_TICK_COOLDOWN
                    {
                        entry.accum = 0.0;
                        entry.last_tick = now;
                        should_tick = true;
                    }
                } else if now.saturating_duration_since(entry.last_tick) > Duration::from_millis(250) {
                    entry.accum = 0.0;
                }
            }
            None => {
                trackers.entries.insert(
                    scroll_id,
                    ScrollEntry {
                        last_y: offset_y,
                        accum: 0.0,
                        last_tick: now.checked_sub(SCROLL_TICK_COOLDOWN).unwrap_or(now),
                        last_seen: now,
                    },
                );
            }
        }
    });
    if should_tick {
        emit(ctx, UiSfxKind::Scroll);
    }
}

/// Emits a throttled scroll/tick SFX when a slider or drag-value changes while
/// dragged.
pub fn emit_slider_tick(ctx: &egui::Context) {
    let now = Instant::now();
    let store_id = egui::Id::new(SLIDER_TRACK_ID);
    let mut should_tick = false;
    ctx.data_mut(|data| {
        let state = data.get_temp_mut_or_default::<SliderTrackers>(store_id);
        let ready = state
            .last_tick
            .map_or(true, |last| now.saturating_duration_since(last) >= SLIDER_TICK_COOLDOWN);
        if ready {
            state.last_tick = Some(now);
            should_tick = true;
        }
    });
    if should_tick {
        emit(ctx, UiSfxKind::Scroll);
    }
}

/// Classifies a parchment button click into the most appropriate KIU SFX based
/// on its label and whether it is a primary (red) action button.
pub fn button_sfx_kind(label: &str, primary: bool) -> UiSfxKind {
    let trimmed = label.trim();
    if trimmed == "← Back"
        || trimmed == "Back"
        || trimmed == "Back to Game"
        || trimmed == "Cancel"
        || trimmed == "Close"
        || trimmed == "×"
        || trimmed == "Keep Current"
        || trimmed.starts_with("← ")
    {
        UiSfxKind::Back
    } else if primary {
        UiSfxKind::Confirm
    } else {
        UiSfxKind::Click
    }
}

// ---------------------------------------------------------------------------
// RomFS / darc / CSAR / CWAR / CWAV / DSP-ADPCM parsing
// ---------------------------------------------------------------------------

fn find_zero_arc(romfs: &RomFs) -> Option<(String, u64, u64)> {
    for candidate in ["us/0.arc", "eu/0.arc", "eu_en/0.arc", "jp/0.arc", "0.arc"] {
        if let Ok(entry) = romfs.lookup(candidate) {
            return Some((
                candidate.to_string(),
                romfs.file_data_offset(&entry),
                entry.data_size,
            ));
        }
    }
    let mut root = romfs.root().ok()?;
    if let Some((_, nameless)) = romfs
        .subdirs(&root)
        .into_iter()
        .find(|(_, d)| d.name.is_empty())
    {
        root = nameless;
    }
    for (_, dir) in romfs.subdirs(&root) {
        if dir.name.is_empty() {
            continue;
        }
        let probe = format!("{}/0.arc", dir.name);
        if let Ok(entry) = romfs.lookup(&probe) {
            return Some((probe, romfs.file_data_offset(&entry), entry.data_size));
        }
    }
    None
}

fn read_u16_le(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_i32_le(data: &[u8], off: usize) -> Option<i32> {
    let b = data.get(off..off + 4)?;
    Some(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_i16_le(data: &[u8], off: usize) -> Option<i16> {
    let b = data.get(off..off + 2)?;
    Some(i16::from_le_bytes([b[0], b[1]]))
}

/// Reads only the `darc` header + entry/name table from `image`, locates the
/// requested filename (e.g. `"02.snd"`), and reads ONLY that file's payload.
fn read_darc_entry_from_image(
    image: &RomImage,
    arc_offset: u64,
    arc_size: u64,
    target_name: &str,
) -> Option<Vec<u8>> {
    if arc_size < 0x1C {
        return None;
    }
    let mut header = [0u8; 0x1C];
    if image.read_at(arc_offset, &mut header) != header.len() {
        return None;
    }
    if &header[0..4] != b"darc" {
        return None;
    }
    let table_off = read_u32_le(&header, 0x10)? as u64;
    let table_len = read_u32_le(&header, 0x14)? as usize;
    if table_off.checked_add(table_len as u64)? > arc_size || table_len < 12 || table_len > 8 * 1024 * 1024 {
        return None;
    }
    let mut table = vec![0u8; table_len];
    if image.read_at(arc_offset + table_off, &mut table) != table.len() {
        return None;
    }

    let total_entries = read_u32_le(&table, 8)? as usize;
    let entries_bytes = total_entries.checked_mul(12)?;
    if entries_bytes > table.len() {
        return None;
    }
    let names_off = entries_bytes;

    for i in 0..total_entries {
        let base = i * 12;
        let name_flags = read_u32_le(&table, base)?;
        let is_dir = (name_flags >> 24) & 1 != 0;
        if is_dir {
            continue;
        }
        let name_rel = (name_flags & 0x00FF_FFFF) as usize;
        let name = read_utf16le_z(&table, names_off.checked_add(name_rel)?)?;
        if name == target_name {
            let file_off = read_u32_le(&table, base + 4)? as u64;
            let file_size = read_u32_le(&table, base + 8)? as usize;
            if file_off.checked_add(file_size as u64)? > arc_size || file_size > 16 * 1024 * 1024 {
                return None;
            }
            let mut out = vec![0u8; file_size];
            if image.read_at(arc_offset + file_off, &mut out) != out.len() {
                return None;
            }
            return Some(out);
        }
    }
    None
}

fn read_utf16le_z(buf: &[u8], start: usize) -> Option<String> {
    if start >= buf.len() {
        return None;
    }
    let mut units = Vec::new();
    let mut p = start;
    while p + 2 <= buf.len() {
        let ch = u16::from_le_bytes([buf[p], buf[p + 1]]);
        if ch == 0 {
            break;
        }
        units.push(ch);
        p += 2;
    }
    String::from_utf16(&units).ok()
}

fn find_first_cwar_in_csar(csar: &[u8]) -> Option<&[u8]> {
    if csar.get(0..4)? != b"CSAR" {
        return None;
    }
    let n_blocks = read_u16_le(csar, 0x10)? as usize;
    let mut file_block = None;
    for i in 0..n_blocks {
        let off = 0x14 + i * 12;
        let type_id = read_u16_le(csar, off)?;
        let blk_off = read_u32_le(csar, off + 4)? as usize;
        let blk_size = read_u32_le(csar, off + 8)? as usize;
        if type_id == 0x2002 && blk_off != 0xFFFF_FFFF {
            file_block = Some((blk_off, blk_size));
            break;
        }
    }
    let (file_off, file_size) = file_block?;
    let file_end = file_off.checked_add(file_size)?.min(csar.len());
    let region = csar.get(file_off..file_end)?;

    // Locate the first valid CWAR header inside the CSAR FILE block.
    let mut pos = 0usize;
    while pos + 0x14 <= region.len() {
        if &region[pos..pos + 4] == b"CWAR" && read_u16_le(region, pos + 4) == Some(0xFEFF) {
            let cwar_size = read_u32_le(region, pos + 0x0C)? as usize;
            if cwar_size >= 0x20 && pos.checked_add(cwar_size)? <= region.len() {
                return Some(&region[pos..pos + cwar_size]);
            }
        }
        pos += 4;
    }
    None
}

fn decode_cwar_wave(cwar: &[u8], wave_index: usize, pitch_scale: f64) -> Result<UiSfxClip, String> {
    if cwar.get(0..4) != Some(b"CWAR") {
        return Err("invalid CWAR header".into());
    }
    let n_blocks = read_u16_le(cwar, 0x10).ok_or("truncated CWAR header")? as usize;
    let mut info_off = None;
    let mut file_off = None;
    for i in 0..n_blocks {
        let base = 0x14 + i * 12;
        let tid = read_u16_le(cwar, base).ok_or("truncated CWAR block table")?;
        let boff = read_u32_le(cwar, base + 4).ok_or("truncated CWAR block offset")? as usize;
        match tid {
            0x6800 => info_off = Some(boff),
            0x6801 => file_off = Some(boff),
            _ => {}
        }
    }
    let info_off = info_off.ok_or("CWAR missing INFO block")?;
    let file_off = file_off.ok_or("CWAR missing FILE block")?;

    let wave_count = info_off
        .checked_add(8)
        .and_then(|o| read_u32_le(cwar, o))
        .ok_or("CWAR missing wave count")? as usize;
    if wave_index >= wave_count {
        return Err(format!("CWAR wave {wave_index} out of range ({wave_count})"));
    }
    let ref_base = info_off
        .checked_add(12)
        .and_then(|o| o.checked_add(wave_index.checked_mul(12)?))
        .ok_or("CWAR wave ref overflow")?;
    let wav_rel = ref_base
        .checked_add(4)
        .and_then(|o| read_u32_le(cwar, o))
        .ok_or("CWAR missing wave offset")? as usize;
    let wav_size = ref_base
        .checked_add(8)
        .and_then(|o| read_u32_le(cwar, o))
        .ok_or("CWAR missing wave size")? as usize;
    if wav_rel == 0xFFFF_FFFF || wav_size == 0 {
        return Err(format!("CWAR wave {wave_index} is empty"));
    }
    let wav_start = file_off
        .checked_add(8)
        .and_then(|v| v.checked_add(wav_rel))
        .ok_or("CWAR wave offset overflow")?;
    let wav_end = wav_start.checked_add(wav_size).ok_or("CWAR wave end overflow")?;
    let wav = cwar
        .get(wav_start..wav_end)
        .ok_or("CWAR wave slice out of bounds")?;
    decode_cwav(wav, pitch_scale)
}

/// Decodes channel 0 of a Nintendo 3DS `CWAV` (`BCWAV`) audio container.
pub fn decode_cwav(wav: &[u8], pitch_scale: f64) -> Result<UiSfxClip, String> {
    if wav.get(0..4) != Some(b"CWAV") {
        return Err("invalid CWAV magic".into());
    }
    let n_blocks = read_u16_le(wav, 0x10).ok_or("truncated CWAV header")? as usize;
    let mut info_off = None;
    let mut data_off = None;
    let mut data_size = 0usize;
    for i in 0..n_blocks {
        let base = 0x14 + i * 12;
        let tid = read_u16_le(wav, base).ok_or("truncated CWAV block table")?;
        let boff = read_u32_le(wav, base + 4).ok_or("truncated CWAV block offset")? as usize;
        let bsize = read_u32_le(wav, base + 8).ok_or("truncated CWAV block size")? as usize;
        match tid {
            0x7000 => info_off = Some(boff),
            0x7001 => {
                data_off = Some(boff);
                data_size = bsize;
            }
            _ => {}
        }
    }
    let info_off = info_off.ok_or("CWAV missing INFO block")?;
    let data_off = data_off.ok_or("CWAV missing DATA block")?;

    let encoding = *info_off
        .checked_add(8)
        .and_then(|o| wav.get(o))
        .ok_or("CWAV missing encoding")?;
    let sample_rate = info_off
        .checked_add(12)
        .and_then(|o| read_u32_le(wav, o))
        .ok_or("CWAV missing sample rate")?;
    let sample_count = info_off
        .checked_add(20)
        .and_then(|o| read_u32_le(wav, o))
        .ok_or("CWAV missing sample count")? as usize;
    if sample_rate == 0 || sample_count == 0 || sample_count > 480_000 {
        return Err(format!("invalid CWAV params rate={sample_rate} count={sample_count}"));
    }

    let ch_table_off = info_off.checked_add(0x1C).ok_or("CWAV ch table overflow")?;
    let ch_count = read_u32_le(wav, ch_table_off).ok_or("CWAV missing channel count")?;
    if ch_count == 0 {
        return Err("CWAV has 0 channels".into());
    }
    let ch0_rel = ch_table_off
        .checked_add(8)
        .and_then(|o| read_i32_le(wav, o))
        .ok_or("CWAV missing ch0 ref")?;
    let ch0_off = (ch_table_off as i64)
        .checked_add(ch0_rel as i64)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or("CWAV invalid ch0 offset")?;
    let samp_rel = ch0_off
        .checked_add(4)
        .and_then(|o| read_i32_le(wav, o))
        .ok_or("CWAV missing sample offset")?;
    let adpcm_rel = ch0_off
        .checked_add(12)
        .and_then(|o| read_i32_le(wav, o))
        .ok_or("CWAV missing ADPCM offset")?;

    let raw_start = (data_off as i64)
        .checked_add(8)
        .and_then(|v| v.checked_add(samp_rel as i64))
        .and_then(|v| usize::try_from(v).ok())
        .ok_or("CWAV invalid sample data offset")?;
    let data_end = data_off
        .checked_add(data_size)
        .ok_or("CWAV data end overflow")?
        .min(wav.len());
    let raw = wav
        .get(raw_start..data_end)
        .ok_or("CWAV sample data out of bounds")?;

    let pcm: Vec<f32> = match encoding {
        // Signed 8-bit PCM
        0 => raw
            .iter()
            .take(sample_count)
            .map(|&b| (b as i8) as f32 / 128.0)
            .collect(),
        // Signed 16-bit LE PCM
        1 => raw
            .chunks_exact(2)
            .take(sample_count)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
            .collect(),
        // Nintendo GC/Wii/3DS DSP-ADPCM
        2 => {
            if adpcm_rel < 0 {
                return Err("CWAV DSP-ADPCM missing AdpcmInfo".into());
            }
            let adpcm_off = (ch0_off as i64)
                .checked_add(adpcm_rel as i64)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or("CWAV invalid ADPCM offset")?;
            let mut coefs = [0i16; 16];
            for (i, slot) in coefs.iter_mut().enumerate() {
                *slot = adpcm_off
                    .checked_add(i * 2)
                    .and_then(|o| read_i16_le(wav, o))
                    .ok_or("CWAV truncated ADPCM coefs")?;
            }
            let yn1 = adpcm_off.checked_add(34).and_then(|o| read_i16_le(wav, o)).unwrap_or(0);
            let yn2 = adpcm_off.checked_add(36).and_then(|o| read_i16_le(wav, o)).unwrap_or(0);
            decode_dsp_adpcm(raw, sample_count, &coefs, yn1, yn2)
        }
        other => return Err(format!("unsupported CWAV encoding {other}")),
    };

    if pcm.is_empty() {
        return Err("decoded CWAV clip was empty".into());
    }

    Ok(UiSfxClip {
        samples: Arc::from(pcm),
        sample_rate: (sample_rate as f64) * pitch_scale.clamp(0.25, 4.0),
    })
}

/// Decodes Nintendo 3DS DSP-ADPCM frames (8 bytes = 1 header + 14 nibbles) into
/// normalized `[-1.0, 1.0]` mono `f32` samples.
pub fn decode_dsp_adpcm(
    data: &[u8],
    count: usize,
    coefs: &[i16; 16],
    mut yn1: i16,
    mut yn2: i16,
) -> Vec<f32> {
    let mut out = Vec::with_capacity(count);
    let mut pos = 0usize;
    while out.len() < count && pos < data.len() {
        let header = data[pos];
        pos += 1;
        let scale = 1i32 << (header & 0x0F);
        let coef_idx = ((header >> 4) & 0x07) as usize;
        let c1 = coefs[coef_idx * 2] as i32;
        let c2 = coefs[coef_idx * 2 + 1] as i32;

        for _ in 0..7 {
            if pos >= data.len() || out.len() >= count {
                break;
            }
            let byte = data[pos];
            pos += 1;
            for shift in [4u8, 0u8] {
                if out.len() >= count {
                    break;
                }
                let raw_nib = ((byte >> shift) & 0x0F) as i64;
                let nib = if raw_nib >= 8 { raw_nib - 16 } else { raw_nib };
                let sample = (((nib * (scale as i64)) << 11)
                    + 1024
                    + (c1 as i64) * (yn1 as i64)
                    + (c2 as i64) * (yn2 as i64))
                    >> 11;
                let clamped = sample.clamp(-32768, 32767) as i16;
                yn2 = yn1;
                yn1 = clamped;
                out.push(clamped as f32 / 32768.0);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsp_adpcm_decodes_known_frame() {
        // Simple predictor (c1 = 0, c2 = 0), scale = 2^4 = 16 -> each nibble * 16.
        let coefs = [0i16; 16];
        // Header 0x04 -> coef_idx=0, scale=16. Nibbles: +1, -1, +2, -2, ...
        let frame = [0x04u8, 0x1F, 0x2E, 0x00, 0x00, 0x00, 0x00, 0x00];
        let samples = decode_dsp_adpcm(&frame, 4, &coefs, 0, 0);
        assert_eq!(samples.len(), 4);
        assert!((samples[0] - 16.0 / 32768.0).abs() < 1e-6);
        assert!((samples[1] - (-16.0) / 32768.0).abs() < 1e-6);
        assert!((samples[2] - 32.0 / 32768.0).abs() < 1e-6);
        assert!((samples[3] - (-32.0) / 32768.0).abs() < 1e-6);
    }

    #[test]
    fn button_sfx_classifies_back_confirm_and_click() {
        assert_eq!(button_sfx_kind("← Back", false), UiSfxKind::Back);
        assert_eq!(button_sfx_kind("Cancel", false), UiSfxKind::Back);
        assert_eq!(button_sfx_kind("Close", false), UiSfxKind::Back);
        assert_eq!(button_sfx_kind("×", false), UiSfxKind::Back);
        assert_eq!(button_sfx_kind("Resume", true), UiSfxKind::Confirm);
        assert_eq!(button_sfx_kind("Settings", false), UiSfxKind::Click);
    }

    #[test]
    fn decode_cwav_pcm16_roundtrip() {
        // Build a minimal valid CWAV with 4 PCM16 samples.
        let mut wav = vec![0u8; 0x90];
        wav[0..4].copy_from_slice(b"CWAV");
        wav[4..6].copy_from_slice(&0xFEFFu16.to_le_bytes());
        wav[6..8].copy_from_slice(&0x40u16.to_le_bytes());
        wav[16..18].copy_from_slice(&2u16.to_le_bytes());
        // INFO block ref at 0x40, size 0x38
        wav[0x14..0x16].copy_from_slice(&0x7000u16.to_le_bytes());
        wav[0x18..0x1C].copy_from_slice(&0x40u32.to_le_bytes());
        wav[0x1C..0x20].copy_from_slice(&0x38u32.to_le_bytes());
        // DATA block ref at 0x78, size 0x18
        wav[0x20..0x22].copy_from_slice(&0x7001u16.to_le_bytes());
        wav[0x24..0x28].copy_from_slice(&0x78u32.to_le_bytes());
        wav[0x28..0x2C].copy_from_slice(&0x18u32.to_le_bytes());

        // INFO block
        wav[0x40..0x44].copy_from_slice(b"INFO");
        wav[0x48] = 1; // PCM16
        wav[0x4C..0x50].copy_from_slice(&24000u32.to_le_bytes());
        wav[0x54..0x58].copy_from_slice(&4u32.to_le_bytes()); // sample count
        wav[0x5C..0x60].copy_from_slice(&1u32.to_le_bytes()); // 1 channel
        // ch0 ref offset relative to 0x5C -> ch0 at 0x68 (rel = 0x0C)
        wav[0x64..0x68].copy_from_slice(&0x0Ci32.to_le_bytes());
        // ch0 at 0x68: sample offset 0, adpcm offset -1
        wav[0x6C..0x70].copy_from_slice(&0i32.to_le_bytes());
        wav[0x74..0x78].copy_from_slice(&(-1i32).to_le_bytes());

        // DATA block at 0x78
        wav[0x78..0x7C].copy_from_slice(b"DATA");
        for (i, &s) in [16384i16, -16384, 8192, 0].iter().enumerate() {
            wav[0x80 + i * 2..0x80 + i * 2 + 2].copy_from_slice(&s.to_le_bytes());
        }

        let clip = decode_cwav(&wav, 1.0).expect("PCM16 CWAV should decode");
        assert_eq!(clip.sample_rate, 24000.0);
        assert_eq!(clip.samples.len(), 4);
        assert!((clip.samples[0] - 0.5).abs() < 1e-5);
        assert!((clip.samples[1] - (-0.5)).abs() < 1e-5);
    }

    #[test]
    fn scroll_tracker_skips_initial_frame_and_ticks_on_scroll() {
        let ctx = egui::Context::default();
        let sid = egui::Id::new("test_scroll");
        // First frame initializes without ticking.
        track_scroll(&ctx, sid, 0.0);
        assert!(take_pending(&ctx).is_empty());
        // Small delta < threshold -> no tick yet.
        track_scroll(&ctx, sid, 10.0);
        assert!(take_pending(&ctx).is_empty());
        // Crossing threshold -> ticks once!
        track_scroll(&ctx, sid, 30.0);
        assert_eq!(take_pending(&ctx), vec![UiSfxKind::Scroll]);
        // Huge programmatic jump -> suppressed.
        track_scroll(&ctx, sid, 500.0);
        assert!(take_pending(&ctx).is_empty());
    }

    #[test]
    fn missing_or_corrupt_data_falls_back_silently_without_panicking() {
        let empty = UiSfxBank::default();
        assert_eq!(empty.loaded_count(), 0);
        assert!(empty.clip(UiSfxKind::Click).is_none());
        assert!(empty.clip(UiSfxKind::Scroll).is_none());
        assert!(UiSfxBank::parse_from_csar(&[]).is_err());
        assert!(UiSfxBank::parse_from_csar(b"CSAR\xFF\xFE\xFF\xFF").is_err());
        assert!(decode_cwav(b"CWAV\xFF\xFE\x40\x00\x00\x00\x00\x00", 1.0).is_err());
        // Extreme ADPCM coefficients must never overflow.
        let extreme = [i16::MIN; 16];
        let samples = decode_dsp_adpcm(&[0x0F, 0x88, 0x77, 0x88, 0x77, 0x88, 0x77, 0x88], 14, &extreme, i16::MIN, i16::MIN);
        assert_eq!(samples.len(), 14);
        assert!(samples.iter().all(|s| s.is_finite() && *s >= -1.0 && *s <= 1.0));
    }
}
