//! Deterministic, copyright-safe runtime extractor for official Kid Icarus: Uprising
//! HUD & dialogue portrait preview sprites from the user's own loaded ROM.
//!
//! No game artwork is ever committed to this repository. Instead, when the user
//! provides their own decrypted Kid Icarus: Uprising ROM (`.cci`/`.3ds`/`.cia`/`.cxi`),
//! [`ensure_official_hud_preview_assets`] opens its RomFS via `zakuro_fs`, decompresses
//! the standard CTR LZ11 / `darc` / `CGFX` (`TXOB`) UI containers, decodes the PICA200
//! textures via `zakuro_gpu::texture::decode_texture`, composites the canonical battle
//! HUD elements into crisp transparent RGBA8 PNGs under `<cache_dir>/`, and writes a
//! versioned stamp (`rom_extracted_v1.stamp`) so subsequent launches return in `<1 ms`.

use std::collections::VecDeque;
use std::path::Path;

use zakuro_fs::{RomFs, RomImage, Title};
use zakuro_gpu::texture::{decode_texture, TextureFormat};

use crate::hud_preview::PreviewAssetKind;

/// Versioned stamp written once all official ROM HUD preview sprites are cached.
pub const STAMP_FILENAME: &str = "rom_extracted_v5.stamp";
const STAMP_CONTENTS: &str = "kiu-official-hud-preview-v5\n";

/// Safety cap on LZ11 decompression output (32 MiB).
const MAX_LZ11_OUTPUT: usize = 32 * 1024 * 1024;

/// Ensures that the canonical official Kid Icarus: Uprising HUD & portrait preview
/// PNGs exist under `cache_dir`, extracting them deterministically from `rom_path`
/// only when the versioned stamp or any expected PNG is missing.
///
/// Returns the number of official HUD preview sprites present/extracted (`0..=9`).
pub fn ensure_official_hud_preview_assets(rom_path: &Path, cache_dir: &Path) -> Result<usize, String> {
    if is_cache_populated(cache_dir) {
        return Ok(PreviewAssetKind::COUNT);
    }

    let started = std::time::Instant::now();
    let title = Title::load(rom_path)
        .map_err(|err| format!("failed to open ROM {}: {err}", rom_path.display()))?;
    let romfs = title
        .romfs
        .as_ref()
        .ok_or_else(|| format!("ROM {} has no RomFS", rom_path.display()))?;
    let image = title.image();

    let count = extract_from_romfs(image, romfs, cache_dir)?;
    if count == PreviewAssetKind::COUNT {
        write_stamp_atomic(cache_dir)?;
    }

    log::info!(
        "hud_rom_assets: prepared {count}/{} official KIU HUD preview sprites in {:.0} ms ({})",
        PreviewAssetKind::COUNT,
        started.elapsed().as_secs_f64() * 1000.0,
        cache_dir.display(),
    );
    Ok(count)
}

/// Fast `<1 ms` check for whether the versioned stamp and all 9 expected PNGs exist.
pub fn is_cache_populated(cache_dir: &Path) -> bool {
    let stamp = cache_dir.join(STAMP_FILENAME);
    if !stamp.is_file() {
        return false;
    }
    PreviewAssetKind::ALL
        .iter()
        .all(|kind| cache_dir.join(kind.filename()).is_file())
}

fn write_stamp_atomic(cache_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let final_path = cache_dir.join(STAMP_FILENAME);
    let tmp_path = cache_dir.join(format!("{STAMP_FILENAME}.tmp"));
    std::fs::write(&tmp_path, STAMP_CONTENTS).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        e.to_string()
    })
}

fn save_canvas_atomic(cache_dir: &Path, kind: PreviewAssetKind, canvas: &RgbaCanvas) -> Result<(), String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let img = image::RgbaImage::from_raw(canvas.width, canvas.height, canvas.pixels.clone())
        .ok_or_else(|| format!("invalid RGBA buffer for {:?}", kind))?;
    let final_path = cache_dir.join(kind.filename());
    let tmp_path = cache_dir.join(format!("{}.png.tmp", kind.file_stem()));
    img.save_with_format(&tmp_path, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        e.to_string()
    })
}

// ---------------------------------------------------------------------------
// RomFS region detection & reading
// ---------------------------------------------------------------------------

fn detect_region_prefix(romfs: &RomFs) -> Option<String> {
    for candidate in ["us", "eu_en", "eu", "jp", "us_en"] {
        let probe = format!("{candidate}/info/common.zrc");
        if romfs.lookup(&probe).is_ok() {
            return Some(candidate.to_owned());
        }
    }
    // Fallback: inspect top-level directories inside RomFS root.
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
        let probe = format!("{}/info/common.zrc", dir.name);
        if romfs.lookup(&probe).is_ok() {
            return Some(dir.name);
        }
    }
    None
}

fn read_romfs_file(image: &RomImage, romfs: &RomFs, path: &str) -> Result<Vec<u8>, String> {
    let entry = romfs
        .lookup(path)
        .map_err(|e| format!("RomFS lookup failed for {path}: {e}"))?;
    let size = usize::try_from(entry.data_size)
        .map_err(|_| format!("RomFS file {path} too large ({})", entry.data_size))?;
    let mut buf = vec![0u8; size];
    let got = image.read_at(romfs.file_data_offset(&entry), &mut buf);
    if got != size {
        return Err(format!("short read for RomFS file {path}: got {got}/{size} bytes"));
    }
    Ok(buf)
}

fn load_romfs_archive(image: &RomImage, romfs: &RomFs, path: &str) -> Result<Vec<u8>, String> {
    let raw = read_romfs_file(image, romfs, path)?;
    if raw.first() == Some(&0x11) {
        decompress_lz11(&raw).map_err(|e| format!("LZ11 decode failed for {path}: {e}"))
    } else {
        Ok(raw)
    }
}

// ---------------------------------------------------------------------------
// Core extraction pipeline
// ---------------------------------------------------------------------------

fn extract_from_romfs(image: &RomImage, romfs: &RomFs, cache_dir: &Path) -> Result<usize, String> {
    let region = detect_region_prefix(romfs)
        .ok_or_else(|| "could not locate Kid Icarus: Uprising info/common.zrc in RomFS".to_owned())?;

    // 1. Common Battle HUD archive (`<region>/info/common.zrc` -> `info/00.bcres`).
    let common_path = format!("{region}/info/common.zrc");
    let common_arc = load_romfs_archive(image, romfs, &common_path)?;
    let common_bcres = darc_find_entry(&common_arc, "info/00.bcres")
        .ok_or_else(|| format!("missing info/00.bcres inside {common_path}"))?;

    let gc_00 = cgfx_decode_texture(common_bcres, "gc_00")?;
    let gm_00 = cgfx_decode_texture(common_bcres, "gm_00")?;
    let gm_01 = cgfx_decode_texture(common_bcres, "gm_01")?;
    let gm_02 = cgfx_decode_texture(common_bcres, "gm_02")?;
    let mr = cgfx_decode_texture(common_bcres, "mr")?;
    let ie_00 = cgfx_decode_texture(common_bcres, "ie_00")?;
    let tgt = cgfx_decode_texture(common_bcres, "tgt").ok();

    // 2. Chapter 1 Dialogue Portraits (`<region>/info/a010.zrc` -> `info/00.bcres`).
    let a010_path = format!("{region}/info/a010.zrc");
    let a010_arc = load_romfs_archive(image, romfs, &a010_path)?;
    let a010_bcres = darc_find_entry(&a010_arc, "info/00.bcres")
        .ok_or_else(|| format!("missing info/00.bcres inside {a010_path}"))?;

    let pit_raw = cgfx_decode_texture(a010_bcres, "FB_000")
        .or_else(|_| cgfx_decode_texture(a010_bcres, "FB_001"))
        .or_else(|_| cgfx_decode_texture(a010_bcres, "FB_004"))?;
    let palutena_raw = cgfx_decode_texture(a010_bcres, "FB_030")
        .or_else(|_| cgfx_decode_texture(a010_bcres, "FB_031"))
        .or_else(|_| cgfx_decode_texture(a010_bcres, "FB_033"))?;

    // 3. Official First Blade artwork (`<region>/menu/wpn/001.bctex`, optional fallback to `tgt`).
    let wpn_path = format!("{region}/menu/wpn/001.bctex");
    let first_blade = read_romfs_file(image, romfs, &wpn_path)
        .ok()
        .and_then(|bytes| cgfx_decode_first_texture(&bytes).ok());

    // 4. Official Chapter 1 Angel Land skybox & clouds (`<region>/stage/a0101.zrc`, optional).
    let sky_textures = load_chapter1_sky(image, romfs, &region);

    let mut written = 0usize;

    // Build and save all 10 canonical official HUD preview assets.
    let portrait_left = build_portrait_sprite(&pit_raw, true, true);
    save_canvas_atomic(cache_dir, PreviewAssetKind::PortraitLeft, &portrait_left)?;
    written += 1;

    let portrait_right = build_portrait_sprite(&palutena_raw, true, false);
    save_canvas_atomic(cache_dir, PreviewAssetKind::PortraitRight, &portrait_right)?;
    written += 1;

    let health = build_health_sprite(&gc_00, &gm_00, &gm_02);
    save_canvas_atomic(cache_dir, PreviewAssetKind::Health, &health)?;
    written += 1;

    let score = build_score_sprite(&gm_00);
    save_canvas_atomic(cache_dir, PreviewAssetKind::Score, &score)?;
    written += 1;

    let counters = build_counters_sprite(&gc_00, &gm_00);
    save_canvas_atomic(cache_dir, PreviewAssetKind::Counters, &counters)?;
    written += 1;

    let powers = build_powers_sprite(&mr, &gc_00, &gm_01);
    save_canvas_atomic(cache_dir, PreviewAssetKind::Powers, &powers)?;
    written += 1;

    let air_orbs = build_air_orbs_sprite(&gc_00, &gm_00);
    save_canvas_atomic(cache_dir, PreviewAssetKind::AirOrbs, &air_orbs)?;
    written += 1;

    let buffs = build_buffs_sprite(&ie_00);
    save_canvas_atomic(cache_dir, PreviewAssetKind::Buffs, &buffs)?;
    written += 1;

    let item_card = build_item_card_sprite(first_blade.as_ref(), tgt.as_ref(), &gm_00, &gm_01, &gm_02);
    save_canvas_atomic(cache_dir, PreviewAssetKind::ItemCard, &item_card)?;
    written += 1;

    let backdrop = build_backdrop_sprite(sky_textures.as_ref(), &gc_00);
    save_canvas_atomic(cache_dir, PreviewAssetKind::Backdrop, &backdrop)?;
    written += 1;

    Ok(written)
}

struct SkyTextures {
    sky_bg: RgbaCanvas,
    clouds_a: Option<RgbaCanvas>,
    clouds_b: Option<RgbaCanvas>,
}

fn load_chapter1_sky(image: &RomImage, romfs: &RomFs, region: &str) -> Option<SkyTextures> {
    let stage_path = format!("{region}/stage/a0101.zrc");
    let stage_arc = load_romfs_archive(image, romfs, &stage_path).ok()?;
    let bind00 = darc_find_entry(&stage_arc, "stage/bind00.arc")?;
    let bcres = darc_find_entry(bind00, "bind/00.bcres")?;
    let sky_bg = cgfx_decode_texture(bcres, "a01m01_bg00").ok()?;
    let clouds_a = cgfx_decode_texture(bcres, "a01m01_kumo00").ok();
    let clouds_b = cgfx_decode_texture(bcres, "a01m01_kumo01").ok();
    Some(SkyTextures { sky_bg, clouds_a, clouds_b })
}

// ---------------------------------------------------------------------------
// Sprite compositors (built strictly from decoded official ROM textures)
// ---------------------------------------------------------------------------

/// Turns an opaque ETC1 portrait (`FB_000` Pit / `FB_030` Palutena) into a crisp
/// transparent RGBA8 sprite by flood-filling only the exterior black background
/// (preserving interior dark shorts/eyes/outlines at 100% alpha), unpremultiplying
/// the 1–2 px anti-aliased edge band, optionally mirroring horizontally so the
/// character faces inward, and cropping tightly while pinning the edge flush.
fn build_portrait_sprite(src: &RgbaCanvas, flip_h: bool, pin_left: bool) -> RgbaCanvas {
    let mut cleaned = clean_portrait_alpha(src);
    if flip_h {
        cleaned = cleaned.flip_horizontal();
    }

    // Find tight bounding box of visible pixels (alpha >= 12).
    let (w, h) = (cleaned.width, cleaned.height);
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    for y in 0..h {
        for x in 0..w {
            if cleaned.pixel(x, y)[3] >= 12 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if min_x > max_x || min_y > max_y {
        return cleaned;
    }

    // Pin bottom flush to screen edge and anchor character side flush to its corner.
    let crop_x0 = if pin_left { 0 } else { min_x.saturating_sub(2) };
    let crop_x1 = if pin_left { (max_x + 3).min(w) } else { w };
    let crop_y0 = min_y.saturating_sub(2);
    let crop_y1 = h;
    cleaned.crop(crop_x0, crop_y0, crop_x1 - crop_x0, crop_y1 - crop_y0)
}

/// Exterior flood-fill black-key + unpremultiplied anti-aliased border cleanup
/// for KIU ETC1 dialogue portraits.
fn clean_portrait_alpha(src: &RgbaCanvas) -> RgbaCanvas {
    let w = src.width as usize;
    let h = src.height as usize;
    let n = w * h;
    let mut is_ext = vec![false; n];
    let mut queue = VecDeque::with_capacity(w * 2 + h * 2);

    let is_dark_bg = |idx: usize| -> bool {
        let p = &src.pixels[idx * 4..idx * 4 + 4];
        let max_c = p[0].max(p[1]).max(p[2]);
        let rg = p[0] as u32 + p[1] as u32;
        max_c <= 18 && rg <= 28
    };

    // Seed flood-fill from all 4 image edges.
    for x in 0..w {
        for y in [0, h.saturating_sub(1)] {
            let idx = y * w + x;
            if !is_ext[idx] && is_dark_bg(idx) {
                is_ext[idx] = true;
                queue.push_back((x, y));
            }
        }
    }
    for y in 0..h {
        for x in [0, w.saturating_sub(1)] {
            let idx = y * w + x;
            if !is_ext[idx] && is_dark_bg(idx) {
                is_ext[idx] = true;
                queue.push_back((x, y));
            }
        }
    }

    // 4-connected BFS through exterior black pixels.
    while let Some((x, y)) = queue.pop_front() {
        let neighbors = [
            (x.wrapping_sub(1), y, x > 0),
            (x + 1, y, x + 1 < w),
            (x, y.wrapping_sub(1), y > 0),
            (x, y + 1, y + 1 < h),
        ];
        for (nx, ny, ok) in neighbors {
            if !ok {
                continue;
            }
            let nidx = ny * w + nx;
            if !is_ext[nidx] && is_dark_bg(nidx) {
                is_ext[nidx] = true;
                queue.push_back((nx, ny));
            }
        }
    }

    // Build output RGBA: exterior -> alpha 0, 1-2px fringe touching exterior -> smooth
    // unpremultiplied alpha, interior -> solid opaque 255.
    let mut out = src.clone();
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            let dst = &mut out.pixels[idx * 4..idx * 4 + 4];
            if is_ext[idx] {
                dst[0] = 0;
                dst[1] = 0;
                dst[2] = 0;
                dst[3] = 0;
                continue;
            }
            // Check whether this interior pixel borders the exterior mask.
            let mut touches_ext = false;
            let y0 = y.saturating_sub(1);
            let y1 = (y + 1).min(h - 1);
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(w - 1);
            'outer: for ny in y0..=y1 {
                for nx in x0..=x1 {
                    if is_ext[ny * w + nx] {
                        touches_ext = true;
                        break 'outer;
                    }
                }
            }
            if !touches_ext {
                dst[3] = 255;
                continue;
            }

            let [r, g, b] = [src.pixels[idx * 4], src.pixels[idx * 4 + 1], src.pixels[idx * 4 + 2]];
            let lum = r as u32 + g as u32 + b as u32;
            // Find brightest non-exterior neighbor within 2 px to estimate unblended color.
            let by0 = y.saturating_sub(2);
            let by1 = (y + 2).min(h - 1);
            let bx0 = x.saturating_sub(2);
            let bx1 = (x + 2).min(w - 1);
            let mut max_lum = lum;
            for ny in by0..=by1 {
                for nx in bx0..=bx1 {
                    let nidx = ny * w + nx;
                    if is_ext[nidx] {
                        continue;
                    }
                    let nl = src.pixels[nidx * 4] as u32
                        + src.pixels[nidx * 4 + 1] as u32
                        + src.pixels[nidx * 4 + 2] as u32;
                    if nl > max_lum {
                        max_lum = nl;
                    }
                }
            }
            if lum <= 24 {
                dst[0] = 0;
                dst[1] = 0;
                dst[2] = 0;
                dst[3] = 0;
            } else if max_lum > lum + 48 {
                let alpha = ((lum as f32 - 12.0) / (max_lum as f32 - 12.0)).clamp(0.12, 1.0);
                let unpremult = |c: u8| ((c as f32) / alpha).round().clamp(0.0, 255.0) as u8;
                dst[0] = unpremult(r);
                dst[1] = unpremult(g);
                dst[2] = unpremult(b);
                dst[3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            } else {
                dst[3] = 255;
            }
        }
    }
    out
}

/// Official Pit Wing Health Bar (`292x60`, matches sleek in-game laurel-leaf winged HP bar).
fn build_health_sprite(gc_00: &RgbaCanvas, gm_00: &RgbaCanvas, _gm_02: &RgbaCanvas) -> RgbaCanvas {
    let mut canvas = RgbaCanvas::new(292, 60);

    // 1. Official Pit laurel-leaf spearhead health frame from `gm_00 (6, 7, 80, 24)`.
    let frame_raw = gm_00.crop(6, 7, 80, 24);
    let frame_scaled = frame_raw.resize_bilinear(252, 54);
    canvas.composite_over(&frame_scaled, 34, 3, [46, 50, 58, 242]);

    // 2. Slim tapered spearhead channel aligned dead-center inside `gm_00`'s body (`y = 26..39`),
    //    matching Kid Icarus: Uprising's real pointed-tip HP bar proportions.
    let bar_x0 = 60i32;
    let bar_y0 = 26i32;
    let bar_w = 194i32;
    let bar_h = 13i32;
    let tip_len = 11i32;
    let half_h = bar_h as f32 * 0.5;
    let fill_end_x = (bar_w as f32 * 0.84).round() as i32;

    let mut bar = RgbaCanvas::new(bar_w as u32, bar_h as u32);
    for dy in 0..bar_h {
        let cy = (dy as f32 + 0.5 - half_h).abs() / half_h;
        let max_dx = bar_w - (cy * tip_len as f32).round() as i32;
        let ty = dy as f32 / (bar_h - 1).max(1) as f32;
        // Smooth, clean KIU emerald-green glossy fill gradient (no polka-dot status pattern).
        let (fr, fg, fb) = if ty < 0.42 {
            let k = ty / 0.42;
            (lerp_u8(152, 52, k), lerp_u8(252, 224, k), lerp_u8(118, 74, k))
        } else {
            let k = (ty - 0.42) / 0.58;
            (lerp_u8(52, 20, k), lerp_u8(224, 158, k), lerp_u8(74, 46, k))
        };
        for dx in 0..max_dx {
            let on_outer_border = dy == 0 || dy == bar_h - 1 || dx + 2 >= max_dx;
            let color = if on_outer_border {
                // Crisp subtle dark-silver rim framing the tapered channel.
                [176, 184, 192, 220]
            } else if dx < fill_end_x {
                [fr, fg, fb, 255]
            } else {
                // Smooth recessed dark track for the empty tail.
                [50, 56, 64, 228]
            };
            bar.set_pixel(dx as u32, dy as u32, color);
        }
    }
    canvas.composite_over(&bar, bar_x0, bar_y0, [255, 255, 255, 255]);

    // 3. Official White Angel Wing emblem from `gc_00 (2, 4, 32, 21)` crowning the left side.
    let wing = gc_00.crop(2, 4, 32, 21).resize_bilinear(66, 44);
    canvas.composite_over(&wing, 4, 12, [18, 24, 36, 175]);
    canvas.composite_over(&wing, 2, 10, [255, 255, 255, 255]);

    canvas
}

/// Official KIU top-right SCORE badge (`152x56`, matches `layout.score` `[302, 0, 98, 44]`).
fn build_score_sprite(gm_00: &RgbaCanvas) -> RgbaCanvas {
    let mut canvas = RgbaCanvas::new(152, 56);

    // 1. Official dark ornate top-right flourish + official `SCORE` text from `gm_00 (97, 41, 85, 44)`
    //    (stops cleanly at x=182, strictly before the adjacent speech bubble at x=183).
    let flourish = gm_00.crop(97, 41, 85, 44).resize_bilinear(142, 54);
    canvas.composite_over(&flourish, 10, 0, [255, 255, 255, 248]);

    // 2. Official serif outlined digits `012850` from `gm_00` (`y = 116..132`), right-aligned below SCORE.
    let digits = render_gm00_serif_digits(gm_00, "012850", [255, 248, 214, 255]);
    let digits_scaled = digits.resize_bilinear(104, 24);
    let dx = canvas.width.saturating_sub(digits_scaled.width + 10) as i32;
    canvas.composite_over(&digits_scaled, dx, 25, [255, 255, 255, 255]);

    canvas
}

/// Applies a smooth right-edge horizontal alpha fade matching KIU's in-game Counters banner.
fn fade_right_edge(canvas: &mut RgbaCanvas, fade_px: u32) {
    let w = canvas.width;
    if w == 0 || fade_px == 0 {
        return;
    }
    let start_x = w.saturating_sub(fade_px);
    for y in 0..canvas.height {
        for x in start_x..w {
            let t = 1.0 - ((x - start_x) as f32 + 0.5) / fade_px as f32;
            let factor = t.clamp(0.0, 1.0).powf(1.25);
            let mut p = canvas.pixel(x, y);
            p[3] = (p[3] as f32 * factor).round().clamp(0.0, 255.0) as u8;
            canvas.set_pixel(x, y, p);
        }
    }
}

/// Official Battle Counters (`168x70`, exact `69.5:29.0` aspect of `layout.counters`):
/// Translucent frosted-white ornate filigree plaque (`gm_00`) with the top-left purple
/// Intensity pill (`gc_00`, `5.0`), Row 1 = Fiend's Cauldron + plum hearts (`2440`),
/// Row 2 = Red Heart Pouch + crimson total hearts (`12500`).
fn build_counters_sprite(gc_00: &RgbaCanvas, gm_00: &RgbaCanvas) -> RgbaCanvas {
    let mut canvas = RgbaCanvas::new(168, 70);

    // 1. Official frosted-white ornate filigree plaque bars from `gm_00` (`x=2..87`):
    //    top plaque `(2, 149, 85, 28)` + bottom plaque `(4, 178, 83, 32)` with KIU's
    //    signature right-edge soft fade-out.
    let mut top_plaque = gm_00.crop(2, 149, 85, 28).resize_bilinear(128, 34);
    fade_right_edge(&mut top_plaque, 22);
    canvas.composite_over(&top_plaque, 40, 0, [246, 240, 254, 198]);

    let mut bot_plaque = gm_00.crop(4, 178, 83, 32).resize_bilinear(126, 36);
    fade_right_edge(&mut bot_plaque, 22);
    canvas.composite_over(&bot_plaque, 42, 34, [246, 240, 254, 198]);

    // 2. Official purple Intensity pill badge with right-pointing pointer notch from
    //    `gc_00 (225, 1, 31, 17)` + official crisp white intensity digits `5.0` from `gm_00`.
    let intensity_pill = gc_00.crop(225, 1, 31, 17).resize_bilinear(52, 28);
    // Subtle 1px pale-lavender rim matching KIU's in-game pill border.
    for &(ox, oy) in &[(-1, 0), (1, 0), (0, -1), (0, 1)] {
        canvas.composite_over(&intensity_pill, 1 + ox, 6 + oy, [232, 224, 248, 175]);
    }
    canvas.composite_over(&intensity_pill, 1, 6, [255, 255, 255, 255]);

    let intensity_digits = render_gm00_intensity_digits(gm_00, "5.0", [255, 255, 255, 255]);
    let intensity_scaled = intensity_digits.resize_bilinear(30, 14);
    canvas.composite_over(&intensity_scaled, 8, 13, [255, 255, 255, 255]);

    // 3. Row 1: Official purple Fiend's Cauldron icon (`gc_00 (79, 74, 18, 19)`) + dark plum digits `2440`.
    let cauldron = gc_00.crop(79, 74, 18, 19).resize_bilinear(26, 27);
    canvas.composite_over(&cauldron, 53, 4, [255, 255, 255, 255]);
    let cauldron_digits = render_gm00_clean_serif_digits(gm_00, "2440", [66, 50, 94, 255]);
    let cauldron_scaled = cauldron_digits.resize_bilinear(52, 17);
    canvas.composite_over(&cauldron_scaled, 94, 10, [255, 255, 255, 255]);

    // 4. Row 2: Official Red Heart Pouch icon (`gc_00 (43, 74, 18, 21)`) + crimson digits `12500`.
    let heart_pouch = gc_00.crop(43, 74, 18, 21).resize_bilinear(25, 29);
    canvas.composite_over(&heart_pouch, 54, 35, [255, 255, 255, 255]);
    let hearts_digits = render_gm00_clean_serif_digits(gm_00, "12500", [170, 42, 46, 255]);
    let hearts_scaled = hearts_digits.resize_bilinear(65, 17);
    canvas.composite_over(&hearts_scaled, 86, 41, [255, 255, 255, 255]);

    crop_tight_alpha(&canvas, 8)
}

/// Official Ground Battle 3-Slot Power Selector Bar (`164x48`, exact `136:40` aspect of
/// `POWERS_TRAY_ISLAND` matching KIU's real 3-slot bottom-screen power tray).
fn build_powers_sprite(mr: &RgbaCanvas, gc_00: &RgbaCanvas, gm_01: &RgbaCanvas) -> RgbaCanvas {
    let mut canvas = RgbaCanvas::new(164, 48);

    // 1. Official glossy translucent grey tray backing from `gm_01 (14, 179, 102, 33)` cropped flush.
    let bar_tight = crop_tight_alpha(&gm_01.crop(14, 179, 102, 33), 12);
    let bar = bar_tight.resize_bilinear(164, 44);
    canvas.composite_over(&bar, 0, 2, [255, 255, 255, 236]);

    // 2. Official left & right gold selector arrows from `gc_00 (44, 95, 11, 15)` and `(57, 95, 11, 15)`.
    let arrow_l = gc_00.crop(44, 95, 11, 15).resize_bilinear(10, 14);
    let arrow_r = gc_00.crop(57, 95, 11, 15).resize_bilinear(10, 14);
    canvas.composite_over(&arrow_l, 4, 17, [255, 255, 255, 245]);
    canvas.composite_over(&arrow_r, 150, 17, [255, 255, 255, 245]);

    // 3. Three iconic official 32x32 battle power tiles from `mr`:
    //    Aries Armor (0,0), Auto Reticle (64,0) [center selected], Health Recovery (160,0).
    let aries = mr.crop(0, 0, 32, 32).resize_bilinear(32, 32);
    let reticle = mr.crop(64, 0, 32, 32).resize_bilinear(36, 36);
    let recovery = mr.crop(160, 0, 32, 32).resize_bilinear(32, 32);

    // Warm gold active-slot band behind the center selected power (matches in-game KIU tray).
    canvas.fill_rounded_rect(59, 3, 46, 42, 4, [218, 178, 42, 232]);
    canvas.fill_rounded_rect(61, 5, 42, 38, 4, [30, 26, 16, 235]);

    canvas.composite_over(&aries, 20, 8, [235, 235, 235, 240]);
    canvas.composite_over(&reticle, 64, 6, [255, 255, 255, 255]);
    canvas.composite_over(&recovery, 112, 8, [235, 235, 235, 240]);

    crop_tight_alpha(&canvas, 8)
}

/// Official Air Battle Special Attack Orbs (`256x80`, exact `128:40` aspect of
/// `AIR_ORBS_ISLAND`): two ready glowing blue swirling Special Attack Orbs decoded
/// straight from `gc_00 (1, 74, 40, 40)` plus one half-charged circular Special
/// Attack gauge from `gm_00 (89, 207, 44, 44)`, floating bare with zero synthetic
/// capsule or gold border — 1:1 with Kid Icarus: Uprising's real Air Battle HUD.
fn build_air_orbs_sprite(gc_00: &RgbaCanvas, gm_00: &RgbaCanvas) -> RgbaCanvas {
    let mut canvas = RgbaCanvas::new(256, 80);

    // Real glowing blue swirling orb from `gc_00` (`40x40`, strictly clear of the
    // adjacent heart-bag at x>=42 and gold border at y>=116).
    let orb_raw = crop_tight_alpha(&gc_00.crop(1, 74, 40, 40), 8);
    let orb = orb_raw.resize_bilinear(76, 76);

    // Composite two ready Special Attack Orbs with KIU's subtle soft dark drop-shadow.
    for orb_x in [0i32, 88i32] {
        canvas.composite_over(&orb, orb_x + 2, 3, [14, 22, 42, 92]);
        canvas.composite_over(&orb, orb_x, 1, [255, 255, 255, 255]);
    }

    // Third slot: real circular charge meter mask from `gm_00 (89, 207, 44, 44)` (La4 disc
    // with peak alpha 68), tinted cool translucent slate-grey above and luminous icy-white
    // below (~45% charged) exactly like KIU's in-game Air Battle Special Attack charge orb.
    let disc_mask = gm_00.crop(89, 207, 44, 44).resize_bilinear(76, 76);
    let mut charging = RgbaCanvas::new(76, 76);
    let fill_line_y = 42u32;
    for y in 0..76 {
        for x in 0..76 {
            let raw_a = disc_mask.pixel(x, y)[3];
            if raw_a == 0 {
                continue;
            }
            let cov = (raw_a as f32 / 68.0).clamp(0.0, 1.0);
            let (r, g, b, base_a) = if y >= fill_line_y {
                (226u8, 238u8, 250u8, 224.0_f32)
            } else {
                (62u8, 74u8, 108u8, 178.0_f32)
            };
            let a = (cov * base_a).round().clamp(0.0, 255.0) as u8;
            charging.set_pixel(x, y, [r, g, b, a]);
        }
    }
    canvas.composite_over(&charging, 176, 1, [255, 255, 255, 255]);

    crop_tight_alpha(&canvas, 8)
}

/// Official Active Buffs Column (`40x108`, exact `20:54` aspect of `layout.buffs`).
fn build_buffs_sprite(ie_00: &RgbaCanvas) -> RgbaCanvas {
    let mut canvas = RgbaCanvas::new(36, 106);

    // 3 iconic official 32x32 battle buff icons from `ie_00`:
    // Aries Armor (32,64), Lightweight (192,64), Angel Wing Recovery (0,0).
    let slots = [
        (ie_00.crop(32, 64, 32, 32), 0i32, 26u32, [255, 196, 64, 240]),
        (ie_00.crop(192, 64, 32, 32), 36i32, 20u32, [96, 226, 255, 240]),
        (ie_00.crop(0, 0, 32, 32), 72i32, 29u32, [120, 245, 132, 240]),
    ];

    for (icon, y, gauge_fill, gauge_color) in slots {
        canvas.fill_rounded_rect(1, y as u32, 34, 34, 5, [16, 20, 32, 205]);
        let scaled = icon.resize_bilinear(28, 28);
        canvas.composite_over(&scaled, 4, y + 1, [255, 255, 255, 255]);
        // Small clean remaining-duration gauge bar directly under each active buff icon.
        canvas.fill_rect(4, (y + 30) as u32, 28, 3, [20, 26, 36, 230]);
        canvas.fill_rect(4, (y + 30) as u32, gauge_fill, 3, gauge_color);
    }

    crop_tight_alpha(&canvas, 8)
}

/// Official Weapon / Item Pickup Toast Card (`192x64`, `3.0:1` aspect ratio):
/// - Full Card mode renders the complete toast banner + First Blade emblem + weapon value `245`.
/// - Condensed Pickups mode crops `u in [0.03..0.333], v in [0.04..0.96]`, framing the exact
///   `[6..62, 4..60]` square First Blade emblem on the left cleanly!
fn build_item_card_sprite(
    first_blade: Option<&RgbaCanvas>,
    tgt: Option<&RgbaCanvas>,
    gm_00: &RgbaCanvas,
    gm_01: &RgbaCanvas,
    gm_02: &RgbaCanvas,
) -> RgbaCanvas {
    let mut canvas = RgbaCanvas::new(192, 64);

    // 1. Right toast banner backing (`[58..192, 7..57]`) built from tightly-cropped `gm_01` pill.
    let pill_tight = crop_tight_alpha(&gm_01.crop(14, 179, 102, 33), 12);
    let pill = pill_tight.resize_bilinear(136, 50);
    canvas.composite_over(&pill, 56, 7, [255, 255, 255, 238]);
    let ribbon = gm_01.crop(1, 119, 173, 27).resize_bilinear(122, 16);
    canvas.composite_over(&ribbon, 64, 9, [255, 232, 160, 110]);

    // 2. Left square emblem (`[5..63, 3..61]`, centered for Condensed Pickups UV crop!).
    canvas.fill_rounded_rect(5, 3, 58, 58, 9, [238, 198, 96, 248]);
    canvas.fill_rounded_rect(7, 5, 54, 54, 7, [24, 34, 56, 245]);
    // Official card glow/frame accent from `gm_02 (4, 4, 96, 34)` softly blended inside badge.
    let glow = gm_02.crop(4, 4, 96, 34).resize_bilinear(50, 18);
    canvas.composite_over(&glow, 9, 7, [255, 255, 255, 42]);

    // Official First Blade icon fitted cleanly inside `[8..60, 6..58]`.
    if let Some(blade) = first_blade {
        let cropped = crop_tight_alpha(blade, 16);
        let fitted = fit_aspect_bilinear(&cropped, 50, 50);
        let bx = 34 - (fitted.width as i32) / 2;
        let by = 32 - (fitted.height as i32) / 2;
        canvas.composite_over(&fitted, bx, by, [255, 255, 255, 255]);
    } else if let Some(tgt_atlas) = tgt {
        let mini_blade = tgt_atlas.crop(0, 0, 18, 18).resize_bilinear(44, 44);
        canvas.composite_over(&mini_blade, 12, 10, [255, 255, 255, 255]);
    }

    // 3. Official Treasure Chest + Weapon Value `245` inside right half of card.
    let chest = gm_00.crop(120, 162, 31, 29).resize_bilinear(26, 24);
    canvas.composite_over(&chest, 70, 20, [255, 224, 120, 255]);

    let val_digits = render_gm00_serif_digits(gm_00, "245", [255, 248, 220, 255]);
    let val_scaled = val_digits.resize_bilinear(66, 25);
    canvas.composite_over(&val_scaled, 104, 19, [255, 255, 255, 255]);

    canvas
}

/// Official Chapter 1 Angel Land Sky Backdrop (`640x360`, crisp 16:9 HD, no HUD reticle).
fn build_sky_backdrop(sky: Option<&SkyTextures>) -> RgbaCanvas {
    if let Some(sky) = sky {
        let mut bg = sky.sky_bg.resize_bilinear(640, 360);
        if let Some(clouds) = &sky.clouds_a {
            let c1 = clouds.resize_bilinear(280, 210).feather_edges(24);
            bg.composite_over(&c1, 24, 126, [255, 255, 255, 118]);
            let c2 = clouds.flip_horizontal().resize_bilinear(300, 220).feather_edges(24);
            bg.composite_over(&c2, 336, 116, [255, 255, 255, 108]);
        }
        if let Some(clouds_b) = &sky.clouds_b {
            let c3 = clouds_b.resize_bilinear(340, 230).feather_edges(28);
            bg.composite_over(&c3, 150, 134, [255, 255, 255, 88]);
        }
        bg
    } else {
        // Fallback crisp Angel Land sky gradient when stage/a0101.zrc is unavailable.
        let mut bg = RgbaCanvas::new(640, 360);
        const STOPS: [(u8, u8, u8); 4] = [
            (28, 92, 178),
            (72, 152, 224),
            (152, 210, 244),
            (116, 198, 196),
        ];
        for y in 0..360 {
            let t = y as f32 / 359.0 * (STOPS.len() - 1) as f32;
            let idx = (t.floor() as usize).min(STOPS.len() - 2);
            let f = t - idx as f32;
            let a = STOPS[idx];
            let b = STOPS[idx + 1];
            let col = [
                lerp_u8(a.0, b.0, f),
                lerp_u8(a.1, b.1, f),
                lerp_u8(a.2, b.2, f),
                255,
            ];
            for x in 0..640 {
                bg.set_pixel(x, y, col);
            }
        }
        bg
    }
}

/// Official Chapter 1 Angel Land Sky Backdrop (`640x360`, crisp 16:9 HD):
/// Uses `a01m01_bg00` + edge-feathered `a01m01_kumo00` / `a01m01_kumo01` from `stage/a0101.zrc`
/// with the official green targeting reticle (`gc_00 (131, 72, 46, 44)`) at center.
fn build_backdrop_sprite(sky: Option<&SkyTextures>, gc_00: &RgbaCanvas) -> RgbaCanvas {
    let mut canvas = build_sky_backdrop(sky);

    // Subtle official KIU green targeting reticle from `gc_00 (131, 72, 46, 44)` — strictly
    // below the y=64..68 color strips so zero stray pixels appear above the ring!
    let reticle = gc_00.crop(131, 72, 46, 44).resize_bilinear(46, 44);
    canvas.composite_over(&reticle, 320 - 23, 178 - 22, [255, 255, 255, 165]);

    canvas
}

/// Composes a crisp 256×256 full-bleed desktop window / taskbar icon strictly from the
/// user's own loaded Kid Icarus: Uprising ROM:
/// - Background: Chapter 1 Angel Land skybox & clouds (`stage/a0101.zrc`)
/// - Foreground: Pit's cheerful grinning portrait (`info/a010.zrc` -> `FB_020`), facing
///   left with his right wing aligned flush to the right-hand edge and tunic flush to the
///   bottom edge, over a soft sky drop shadow.
pub fn compose_kiu_rom_icon_from_title(title: &Title) -> Option<(Vec<u8>, u32, u32)> {
    const ICON_SIZE: u32 = crate::icon_upscale::UPSCALED_ICON_SIZE;

    let romfs = title.romfs.as_ref()?;
    let image = title.image();
    let region = detect_region_prefix(romfs)?;

    // Decode Pit's playful grinning portrait (`FB_020`, native left-facing, right-wing flush).
    let a010_path = format!("{region}/info/a010.zrc");
    let a010_arc = load_romfs_archive(image, romfs, &a010_path).ok()?;
    let a010_bcres = darc_find_entry(&a010_arc, "info/00.bcres")?;
    let pit_raw = cgfx_decode_texture(a010_bcres, "FB_020")
        .or_else(|_| cgfx_decode_texture(a010_bcres, "FB_001"))
        .or_else(|_| cgfx_decode_texture(a010_bcres, "FB_000"))
        .ok()?;

    // Keep native left-facing orientation (`flip_h = false`) and right/bottom flush pinning (`pin_left = false`).
    let pit_clean = build_portrait_sprite(&pit_raw, false, false);
    // Trim any transparent margin on the left/top while keeping the right & bottom edges flush.
    let (pw, ph) = (pit_clean.width, pit_clean.height);
    let mut min_x = pw;
    let mut min_y = ph;
    for y in 0..ph {
        for x in 0..pw {
            if pit_clean.pixel(x, y)[3] >= 8 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
            }
        }
    }
    let pit_trimmed = if min_x < pw && min_y < ph {
        pit_clean.crop(min_x, min_y, pw - min_x, ph - min_y)
    } else {
        pit_clean
    };

    // Build reticle-free Angel Land skybox and crop a vivid square 360x360 slice.
    let sky_textures = load_chapter1_sky(image, romfs, &region);
    let sky_wide = build_sky_backdrop(sky_textures.as_ref());
    let sky_crop = sky_wide.crop(140, 0, 360, 360);
    let sky_img = image::RgbaImage::from_raw(sky_crop.width, sky_crop.height, sky_crop.pixels)?;
    let mut canvas = image::imageops::resize(
        &sky_img,
        ICON_SIZE,
        ICON_SIZE,
        image::imageops::FilterType::Lanczos3,
    );

    // Subtle vibrancy & brightness lift on the sky backdrop so the icon pops on dark taskbars.
    for px in canvas.pixels_mut() {
        let r = px[0] as f32;
        let g = px[1] as f32;
        let b = px[2] as f32;
        let luma = 0.299 * r + 0.587 * g + 0.114 * b;
        px[0] = ((luma + (r - luma) * 1.12) * 1.03).round().clamp(0.0, 255.0) as u8;
        px[1] = ((luma + (g - luma) * 1.12) * 1.03).round().clamp(0.0, 255.0) as u8;
        px[2] = ((luma + (b - luma) * 1.12) * 1.03).round().clamp(0.0, 255.0) as u8;
        px[3] = 255;
    }

    // Scale Pit so his width fills the 256px square cleanly (right wing aligned flush to x = 256,
    // left wing reaching x = 0, top wing tip meeting the top-right cleanly, tunic flush to bottom).
    let pit_img = image::RgbaImage::from_raw(pit_trimmed.width, pit_trimmed.height, pit_trimmed.pixels)?;
    let target_w = ICON_SIZE;
    let target_h = ((pit_trimmed.height as f32 * target_w as f32) / pit_trimmed.width.max(1) as f32)
        .round()
        .max(1.0) as u32;
    let pit_resized = image::imageops::resize(
        &pit_img,
        target_w,
        target_h,
        image::imageops::FilterType::Lanczos3,
    );
    // Gentle halo-free edge sharpening on Pit's RGB while preserving smooth alpha.
    let pit_sharp = crate::icon_upscale::adaptive_unsharp(&pit_resized, 0.42, 3.0);

    let px_off: i32 = ICON_SIZE as i32 - target_w as i32; // 0 -> right wing flush to right edge
    let py_off: i32 = -2; // right wing meets top-right cleanly while laurel sits nicely framed

    // Soft navy drop shadow behind Pit (separable 9-tap box blur approximates Gaussian radius ~4).
    let mut shadow_alpha = vec![0.0f32; (ICON_SIZE * ICON_SIZE) as usize];
    for y in 0..ICON_SIZE as i32 {
        let sy = y - (py_off + 4);
        if sy < 0 || sy >= target_h as i32 {
            continue;
        }
        for x in 0..ICON_SIZE as i32 {
            let sx = x - px_off;
            if sx < 0 || sx >= target_w as i32 {
                continue;
            }
            let a = pit_sharp.get_pixel(sx as u32, sy as u32)[3] as f32 / 255.0;
            shadow_alpha[(y as u32 * ICON_SIZE + x as u32) as usize] = a * (70.0 / 255.0);
        }
    }
    let shadow_alpha = box_blur_2d(&shadow_alpha, ICON_SIZE as usize, ICON_SIZE as usize, 4);
    let shadow_alpha = box_blur_2d(&shadow_alpha, ICON_SIZE as usize, ICON_SIZE as usize, 4);

    // Composite shadow then Pit over the Angel Land skybox.
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let sa = shadow_alpha[(y * ICON_SIZE + x) as usize];
            if sa > 0.001 {
                let dst = canvas.get_pixel_mut(x, y);
                let inv = 1.0 - sa;
                dst[0] = (10.0 * sa + dst[0] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                dst[1] = (18.0 * sa + dst[1] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                dst[2] = (40.0 * sa + dst[2] as f32 * inv).round().clamp(0.0, 255.0) as u8;
            }
            let sx = x as i32 - px_off;
            let sy = y as i32 - py_off;
            if sx >= 0 && sx < target_w as i32 && sy >= 0 && sy < target_h as i32 {
                let src = pit_sharp.get_pixel(sx as u32, sy as u32);
                let a = src[3] as f32 / 255.0;
                if a > 0.001 {
                    let dst = canvas.get_pixel_mut(x, y);
                    let inv = 1.0 - a;
                    dst[0] = (src[0] as f32 * a + dst[0] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                    dst[1] = (src[1] as f32 * a + dst[1] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                    dst[2] = (src[2] as f32 * a + dst[2] as f32 * inv).round().clamp(0.0, 255.0) as u8;
                    dst[3] = 255;
                }
            }
        }
    }

    Some((canvas.into_raw(), ICON_SIZE, ICON_SIZE))
}

fn box_blur_2d(src: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    let mut tmp = vec![0.0f32; w * h];
    let r = radius as isize;
    let denom = (radius * 2 + 1) as f32;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut sum = 0.0f32;
            for dx in -r..=r {
                let cx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                sum += src[row + cx];
            }
            tmp[row + x] = sum / denom;
        }
    }
    let mut out = vec![0.0f32; w * h];
    for x in 0..w {
        for y in 0..h {
            let mut sum = 0.0f32;
            for dy in -r..=r {
                let cy = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                sum += tmp[cy * w + x];
            }
            out[y * w + x] = sum / denom;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Official `gm_00` digit glyph stitchers
// ---------------------------------------------------------------------------

/// Official small white Intensity digits `0..9` & `.` (`x = 0..75, y = 86..95`) in `gm_00`.
fn render_gm00_intensity_digits(gm_00: &RgbaCanvas, text: &str, tint: [u8; 4]) -> RgbaCanvas {
    let mut glyphs: Vec<RgbaCanvas> = Vec::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '0'..='9' => {
                let idx = (ch as u32) - ('0' as u32);
                glyphs.push(gm_00.crop(idx * 7, 86, 7, 9));
            }
            '.' => {
                glyphs.push(gm_00.crop(70, 86, 5, 9));
            }
            _ => {}
        }
    }
    stitch_glyphs(&glyphs, 1, tint)
}

/// Official clean un-outlined serif Counter digits `0..9` (`x = 130..230, y = 117..130`) in `gm_00`.
fn render_gm00_clean_serif_digits(gm_00: &RgbaCanvas, text: &str, tint: [u8; 4]) -> RgbaCanvas {
    let mut glyphs: Vec<RgbaCanvas> = Vec::with_capacity(text.len());
    for ch in text.chars() {
        if let '0'..='9' = ch {
            let idx = (ch as u32) - ('0' as u32);
            glyphs.push(gm_00.crop(130 + idx * 10, 117, 10, 13));
        }
    }
    stitch_glyphs(&glyphs, 0, tint)
}

/// Official serif outlined SCORE digits `0..9` (`y = 116..132`, full unclipped serifs) in `gm_00`.
fn render_gm00_serif_digits(gm_00: &RgbaCanvas, text: &str, tint: [u8; 4]) -> RgbaCanvas {
    const SERIF_SPANS: [(u32, u32); 10] = [
        (0, 12),
        (14, 23),
        (27, 38),
        (40, 51),
        (53, 64),
        (66, 77),
        (79, 90),
        (92, 104),
        (105, 116),
        (118, 129),
    ];
    let mut glyphs: Vec<RgbaCanvas> = Vec::with_capacity(text.len());
    for ch in text.chars() {
        if let '0'..='9' = ch {
            let (x0, x1) = SERIF_SPANS[(ch as usize) - ('0' as usize)];
            glyphs.push(gm_00.crop(x0, 116, x1 - x0, 16));
        }
    }
    stitch_glyphs(&glyphs, 1, tint)
}

fn stitch_glyphs(glyphs: &[RgbaCanvas], spacing: u32, tint: [u8; 4]) -> RgbaCanvas {
    if glyphs.is_empty() {
        return RgbaCanvas::new(1, 1);
    }
    let total_w: u32 = glyphs.iter().map(|g| g.width).sum::<u32>()
        + spacing.saturating_mul(glyphs.len().saturating_sub(1) as u32);
    let max_h: u32 = glyphs.iter().map(|g| g.height).max().unwrap_or(1);
    let mut out = RgbaCanvas::new(total_w.max(1), max_h.max(1));
    let mut cursor = 0i32;
    for g in glyphs {
        out.composite_over(g, cursor, 0, tint);
        cursor += (g.width + spacing) as i32;
    }
    out
}

fn crop_tight_alpha(src: &RgbaCanvas, min_alpha: u8) -> RgbaCanvas {
    let (w, h) = (src.width, src.height);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0u32, 0u32);
    for y in 0..h {
        for x in 0..w {
            if src.pixel(x, y)[3] >= min_alpha {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if x0 > x1 || y0 > y1 {
        return src.clone();
    }
    src.crop(x0, y0, x1 - x0 + 1, y1 - y0 + 1)
}

fn fit_aspect_bilinear(src: &RgbaCanvas, max_w: u32, max_h: u32) -> RgbaCanvas {
    if src.width == 0 || src.height == 0 {
        return src.clone();
    }
    let scale = (max_w as f32 / src.width as f32).min(max_h as f32 / src.height as f32);
    let dst_w = ((src.width as f32 * scale).round() as u32).max(1);
    let dst_h = ((src.height as f32 * scale).round() as u32).max(1);
    src.resize_bilinear(dst_w, dst_h)
}

#[inline]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t.clamp(0.0, 1.0))
        .round()
        .clamp(0.0, 255.0) as u8
}

// ---------------------------------------------------------------------------
// Nintendo CTR Container Decoders: LZ11, DARC, CGFX (TXOB)
// ---------------------------------------------------------------------------

/// Decompresses a Nintendo CTR LZ11 stream (magic byte `0x11`).
pub(crate) fn decompress_lz11(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 4 || data[0] != 0x11 {
        return Err("not an LZ11 stream".to_owned());
    }
    let mut size = (data[1] as usize) | ((data[2] as usize) << 8) | ((data[3] as usize) << 16);
    let mut pos = 4usize;
    if size == 0 {
        if data.len() < 8 {
            return Err("truncated LZ11 extended header".to_owned());
        }
        size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        pos = 8;
    }
    if size > MAX_LZ11_OUTPUT {
        return Err(format!("LZ11 output size {size} exceeds safety cap"));
    }

    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let Some(&flags) = data.get(pos) else {
            return Err("unexpected EOF reading LZ11 flags".to_owned());
        };
        pos += 1;
        for bit in 0..8 {
            if out.len() >= size {
                break;
            }
            if (flags & (0x80 >> bit)) == 0 {
                let Some(&lit) = data.get(pos) else {
                    return Err("unexpected EOF reading LZ11 literal".to_owned());
                };
                out.push(lit);
                pos += 1;
                continue;
            }
            let Some(&b0) = data.get(pos) else {
                return Err("unexpected EOF reading LZ11 back-reference".to_owned());
            };
            let ind = b0 >> 4;
            let (length, disp) = match ind {
                0 => {
                    let (Some(&b1), Some(&b2)) = (data.get(pos + 1), data.get(pos + 2)) else {
                        return Err("truncated LZ11 3-byte back-reference".to_owned());
                    };
                    pos += 3;
                    let len = ((((b0 & 0x0F) as usize) << 4) | ((b1 >> 4) as usize)) + 0x11;
                    let d = ((((b1 & 0x0F) as usize) << 8) | (b2 as usize)) + 1;
                    (len, d)
                }
                1 => {
                    let (Some(&b1), Some(&b2), Some(&b3)) =
                        (data.get(pos + 1), data.get(pos + 2), data.get(pos + 3))
                    else {
                        return Err("truncated LZ11 4-byte back-reference".to_owned());
                    };
                    pos += 4;
                    let len = ((((b0 & 0x0F) as usize) << 12)
                        | ((b1 as usize) << 4)
                        | ((b2 >> 4) as usize))
                        + 0x111;
                    let d = ((((b2 & 0x0F) as usize) << 8) | (b3 as usize)) + 1;
                    (len, d)
                }
                _ => {
                    let Some(&b1) = data.get(pos + 1) else {
                        return Err("truncated LZ11 2-byte back-reference".to_owned());
                    };
                    pos += 2;
                    let len = (ind as usize) + 1;
                    let d = ((((b0 & 0x0F) as usize) << 8) | (b1 as usize)) + 1;
                    (len, d)
                }
            };
            if disp > out.len() {
                return Err(format!("invalid LZ11 back-reference disp={disp} at out_len={}", out.len()));
            }
            let start = out.len() - disp;
            for i in 0..length {
                if out.len() >= size {
                    break;
                }
                let byte = out[start + i];
                out.push(byte);
            }
        }
    }
    Ok(out)
}

/// Locates a file by slash-separated path (case-insensitive) inside a `darc` archive.
pub(crate) fn darc_find_entry<'a>(darc: &'a [u8], wanted_path: &str) -> Option<&'a [u8]> {
    if darc.len() < 0x1C || &darc[0..4] != b"darc" {
        return None;
    }
    let table_off = read_u32_le(darc, 0x10)? as usize;
    let root_count = read_u32_le(darc, table_off + 8)? as usize;
    if root_count == 0 {
        return None;
    }
    let table_bytes = root_count.checked_mul(12)?;
    let names_off = table_off.checked_add(table_bytes)?;
    if names_off > darc.len() {
        return None;
    }

    let read_name = |name_rel: usize| -> Option<String> {
        let start = names_off.checked_add(name_rel)?;
        let mut end = start;
        while end + 2 <= darc.len() {
            if darc[end] == 0 && darc[end + 1] == 0 {
                break;
            }
            end += 2;
        }
        let units: Vec<u16> = darc
            .get(start..end)?
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Some(String::from_utf16_lossy(&units))
    };

    let mut stack: Vec<(usize, String)> = Vec::new();
    for i in 1..root_count {
        while stack.last().is_some_and(|(end_idx, _)| i >= *end_idx) {
            stack.pop();
        }
        let entry_off = table_off + i * 12;
        let word = read_u32_le(darc, entry_off)?;
        let a = read_u32_le(darc, entry_off + 4)? as usize;
        let b = read_u32_le(darc, entry_off + 8)? as usize;
        let nm = read_name((word & 0x00FF_FFFF) as usize)?;
        if (word & 0x0100_0000) != 0 {
            stack.push((b, nm));
        } else {
            let mut full = String::new();
            for (_, dir) in &stack {
                if !dir.is_empty() {
                    if !full.is_empty() {
                        full.push('/');
                    }
                    full.push_str(dir);
                }
            }
            if !full.is_empty() {
                full.push('/');
            }
            full.push_str(&nm);
            if full.eq_ignore_ascii_case(wanted_path) {
                return darc.get(a..a.checked_add(b)?);
            }
        }
    }
    None
}

struct CgfxTextureRef<'a> {
    name: String,
    width: u32,
    height: u32,
    hw_format: u32,
    pixels: &'a [u8],
}

fn cgfx_parse_textures(buf: &[u8]) -> Result<Vec<CgfxTextureRef<'_>>, String> {
    if buf.len() < 0x20 || &buf[0..4] != b"CGFX" {
        return Err("not a CGFX container".to_owned());
    }
    let header_len = read_u16_le(buf, 0x06).ok_or("truncated CGFX header")? as usize;
    let data_off = if buf.get(header_len..header_len + 4) == Some(b"DATA") {
        header_len
    } else {
        buf.windows(4)
            .position(|w| w == b"DATA")
            .ok_or("CGFX missing DATA chunk")?
    };

    // DATA header has 16 (count, rel_offset) pairs starting at data_off + 0x08; index 1 is Textures.
    let tex_pair_pos = data_off + 0x08 + 8;
    let tex_count = read_u32_le(buf, tex_pair_pos).ok_or("truncated DATA texture pair")? as usize;
    let tex_dict_rel = read_i32_le(buf, tex_pair_pos + 4).ok_or("truncated DATA texture dict rel")?;
    if tex_count == 0 || tex_dict_rel == 0 {
        return Ok(Vec::new());
    }
    let dict_off = rel_offset(tex_pair_pos + 4, tex_dict_rel).ok_or("bad texture DICT offset")?;
    let dict_entries = parse_cgfx_dict(buf, dict_off)?;

    let mut out = Vec::with_capacity(dict_entries.len());
    for (name, txob_off) in dict_entries {
        if buf.get(txob_off + 4..txob_off + 8) != Some(b"TXOB") {
            continue;
        }
        let height = read_u32_le(buf, txob_off + 0x18).ok_or("truncated TXOB height")?;
        let width = read_u32_le(buf, txob_off + 0x1C).ok_or("truncated TXOB width")?;
        let hw_format = read_u32_le(buf, txob_off + 0x34).ok_or("truncated TXOB format")?;
        let img_size = read_u32_le(buf, txob_off + 0x44).ok_or("truncated TXOB image size")? as usize;
        let img_rel = read_i32_le(buf, txob_off + 0x48).ok_or("truncated TXOB image rel")?;
        let img_off = rel_offset(txob_off + 0x48, img_rel).ok_or("bad TXOB image offset")?;
        let pixels = buf
            .get(img_off..img_off.checked_add(img_size).ok_or("TXOB image overflow")?)
            .ok_or("TXOB image out of bounds")?;
        out.push(CgfxTextureRef {
            name,
            width,
            height,
            hw_format,
            pixels,
        });
    }
    Ok(out)
}

fn parse_cgfx_dict(buf: &[u8], dict_off: usize) -> Result<Vec<(String, usize)>, String> {
    if buf.get(dict_off..dict_off + 4) != Some(b"DICT") {
        return Err("expected CGFX DICT magic".to_owned());
    }
    let count = read_u32_le(buf, dict_off + 8).ok_or("truncated DICT count")? as usize;
    let mut entries = Vec::with_capacity(count);
    // Root node sits at +0x0C (16 bytes); real entries begin at +0x1C.
    for i in 0..count {
        let pos = dict_off + 0x1C + i * 16;
        let name_rel = read_i32_le(buf, pos + 8).ok_or("truncated DICT name rel")?;
        let data_rel = read_i32_le(buf, pos + 12).ok_or("truncated DICT data rel")?;
        let name = if name_rel != 0 {
            rel_offset(pos + 8, name_rel)
                .map(|off| read_cstr(buf, off))
                .unwrap_or_default()
        } else {
            String::new()
        };
        if let Some(data_off) = rel_offset(pos + 12, data_rel) {
            entries.push((name, data_off));
        }
    }
    Ok(entries)
}

fn cgfx_decode_texture(buf: &[u8], texture_name: &str) -> Result<RgbaCanvas, String> {
    let textures = cgfx_parse_textures(buf)?;
    let tex = textures
        .into_iter()
        .find(|t| t.name.eq_ignore_ascii_case(texture_name))
        .ok_or_else(|| format!("CGFX texture '{texture_name}' not found"))?;
    decode_cgfx_ref(&tex)
}

fn cgfx_decode_first_texture(buf: &[u8]) -> Result<RgbaCanvas, String> {
    let textures = cgfx_parse_textures(buf)?;
    let tex = textures
        .into_iter()
        .next()
        .ok_or_else(|| "CGFX contains no textures".to_owned())?;
    decode_cgfx_ref(&tex)
}

fn decode_cgfx_ref(tex: &CgfxTextureRef<'_>) -> Result<RgbaCanvas, String> {
    let fmt = TextureFormat::from_raw(tex.hw_format);
    if matches!(fmt, TextureFormat::Unknown(_)) {
        return Err(format!("unsupported PICA texture format {} for {}", tex.hw_format, tex.name));
    }
    if tex.width == 0 || tex.height == 0 || tex.width > 2048 || tex.height > 2048 {
        return Err(format!("invalid dimensions {}x{} for {}", tex.width, tex.height, tex.name));
    }
    let decoded = decode_texture(tex.pixels, fmt, tex.width, tex.height);
    let mut pixels = Vec::with_capacity(decoded.len() * 4);
    for px in decoded {
        pixels.extend_from_slice(&px);
    }
    Ok(RgbaCanvas {
        width: tex.width,
        height: tex.height,
        pixels,
    })
}

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let b = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let b = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_i32_le(buf: &[u8], off: usize) -> Option<i32> {
    let b = buf.get(off..off + 4)?;
    Some(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn rel_offset(base: usize, rel: i32) -> Option<usize> {
    base.checked_add_signed(rel as isize)
}

fn read_cstr(buf: &[u8], off: usize) -> String {
    let Some(slice) = buf.get(off..) else {
        return String::new();
    };
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).into_owned()
}

// ---------------------------------------------------------------------------
// Lightweight RGBA8 Canvas Helper
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct RgbaCanvas {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaCanvas {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0u8; (width as usize) * (height as usize) * 4],
        }
    }

    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.pixels[idx],
            self.pixels[idx + 1],
            self.pixels[idx + 2],
            self.pixels[idx + 3],
        ]
    }

    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        self.pixels[idx..idx + 4].copy_from_slice(&rgba);
    }

    pub fn crop(&self, x0: u32, y0: u32, w: u32, h: u32) -> Self {
        let cw = w.min(self.width.saturating_sub(x0)).max(1);
        let ch = h.min(self.height.saturating_sub(y0)).max(1);
        let mut out = Self::new(cw, ch);
        for y in 0..ch {
            let src_start = (((y0 + y) as usize) * (self.width as usize) + (x0 as usize)) * 4;
            let dst_start = (y as usize) * (cw as usize) * 4;
            let row_bytes = (cw as usize) * 4;
            if src_start + row_bytes <= self.pixels.len() {
                out.pixels[dst_start..dst_start + row_bytes]
                    .copy_from_slice(&self.pixels[src_start..src_start + row_bytes]);
            }
        }
        out
    }

    pub fn flip_horizontal(&self) -> Self {
        let mut out = Self::new(self.width, self.height);
        for y in 0..self.height {
            for x in 0..self.width {
                out.set_pixel(self.width - 1 - x, y, self.pixel(x, y));
            }
        }
        out
    }

    /// Softly fades alpha over `margin` pixels along all four borders so tiled cloud sprites
    /// blend seamlessly into the sky backdrop without rectangular seams.
    pub fn feather_edges(&self, margin: u32) -> Self {
        let mut out = self.clone();
        if margin == 0 || self.width == 0 || self.height == 0 {
            return out;
        }
        let m = margin as f32;
        for y in 0..self.height {
            let dy = (y.min(self.height - 1 - y) as f32 / m).clamp(0.0, 1.0);
            for x in 0..self.width {
                let dx = (x.min(self.width - 1 - x) as f32 / m).clamp(0.0, 1.0);
                let fade = dx * dy;
                if fade < 1.0 {
                    let mut px = out.pixel(x, y);
                    px[3] = ((px[3] as f32) * fade).round().clamp(0.0, 255.0) as u8;
                    out.set_pixel(x, y, px);
                }
            }
        }
        out
    }

    /// Premultiplied-alpha bilinear resize so transparent edges never bleed dark fringe.
    pub fn resize_bilinear(&self, dst_w: u32, dst_h: u32) -> Self {
        let dst_w = dst_w.max(1);
        let dst_h = dst_h.max(1);
        if self.width == dst_w && self.height == dst_h {
            return self.clone();
        }
        let mut out = Self::new(dst_w, dst_h);
        let sx_scale = self.width as f32 / dst_w as f32;
        let sy_scale = self.height as f32 / dst_h as f32;
        for dy in 0..dst_h {
            let sy = ((dy as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, (self.height - 1) as f32);
            let y0 = sy.floor() as u32;
            let y1 = (y0 + 1).min(self.height - 1);
            let fy = sy - y0 as f32;
            for dx in 0..dst_w {
                let sx = ((dx as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, (self.width - 1) as f32);
                let x0 = sx.floor() as u32;
                let x1 = (x0 + 1).min(self.width - 1);
                let fx = sx - x0 as f32;

                let p00 = self.pixel(x0, y0);
                let p10 = self.pixel(x1, y0);
                let p01 = self.pixel(x0, y1);
                let p11 = self.pixel(x1, y1);

                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;

                let mut pr = 0.0f32;
                let mut pg = 0.0f32;
                let mut pb = 0.0f32;
                let mut pa = 0.0f32;
                for (p, w) in [(p00, w00), (p10, w10), (p01, w01), (p11, w11)] {
                    let a = (p[3] as f32 / 255.0) * w;
                    pr += p[0] as f32 * a;
                    pg += p[1] as f32 * a;
                    pb += p[2] as f32 * a;
                    pa += a;
                }
                let rgba = if pa > 1e-4 {
                    [
                        (pr / pa).round().clamp(0.0, 255.0) as u8,
                        (pg / pa).round().clamp(0.0, 255.0) as u8,
                        (pb / pa).round().clamp(0.0, 255.0) as u8,
                        (pa * 255.0).round().clamp(0.0, 255.0) as u8,
                    ]
                } else {
                    [0, 0, 0, 0]
                };
                out.set_pixel(dx, dy, rgba);
            }
        }
        out
    }

    /// Porter-Duff `source-over` compositing of `src` onto `self` at `(dst_x, dst_y)` with `tint`.
    pub fn composite_over(&mut self, src: &RgbaCanvas, dst_x: i32, dst_y: i32, tint: [u8; 4]) {
        let tr = tint[0] as f32 / 255.0;
        let tg = tint[1] as f32 / 255.0;
        let tb = tint[2] as f32 / 255.0;
        let ta = tint[3] as f32 / 255.0;
        for sy in 0..src.height {
            let ty = dst_y + sy as i32;
            if ty < 0 || ty >= self.height as i32 {
                continue;
            }
            for sx in 0..src.width {
                let tx = dst_x + sx as i32;
                if tx < 0 || tx >= self.width as i32 {
                    continue;
                }
                let sp = src.pixel(sx, sy);
                let sa = (sp[3] as f32 / 255.0) * ta;
                if sa <= 0.001 {
                    continue;
                }
                let sr = sp[0] as f32 * tr;
                let sg = sp[1] as f32 * tg;
                let sb = sp[2] as f32 * tb;

                let dp = self.pixel(tx as u32, ty as u32);
                let da = dp[3] as f32 / 255.0;
                let out_a = sa + da * (1.0 - sa);
                if out_a <= 0.0001 {
                    continue;
                }
                let out_r = (sr * sa + dp[0] as f32 * da * (1.0 - sa)) / out_a;
                let out_g = (sg * sa + dp[1] as f32 * da * (1.0 - sa)) / out_a;
                let out_b = (sb * sa + dp[2] as f32 * da * (1.0 - sa)) / out_a;
                self.set_pixel(
                    tx as u32,
                    ty as u32,
                    [
                        out_r.round().clamp(0.0, 255.0) as u8,
                        out_g.round().clamp(0.0, 255.0) as u8,
                        out_b.round().clamp(0.0, 255.0) as u8,
                        (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
                    ],
                );
            }
        }
    }

    pub fn fill_rect(&mut self, x0: u32, y0: u32, w: u32, h: u32, color: [u8; 4]) {
        let mut patch = Self::new(w.max(1), h.max(1));
        for px in patch.pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&color);
        }
        self.composite_over(&patch, x0 as i32, y0 as i32, [255, 255, 255, 255]);
    }

    pub fn fill_rounded_rect(&mut self, x0: u32, y0: u32, w: u32, h: u32, radius: u32, color: [u8; 4]) {
        if w == 0 || h == 0 {
            return;
        }
        let r = (radius as f32).min(w as f32 * 0.5).min(h as f32 * 0.5);
        let mut patch = Self::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 + 0.5;
                let fy = y as f32 + 0.5;
                let cx = fx.clamp(r, w as f32 - r);
                let cy = fy.clamp(r, h as f32 - r);
                let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
                let cov = (r - dist + 0.5).clamp(0.0, 1.0);
                if cov > 0.0 {
                    patch.set_pixel(
                        x,
                        y,
                        [
                            color[0],
                            color[1],
                            color[2],
                            ((color[3] as f32) * cov).round().clamp(0.0, 255.0) as u8,
                        ],
                    );
                }
            }
        }
        self.composite_over(&patch, x0 as i32, y0 as i32, [255, 255, 255, 255]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("zakuro_hud_rom_assets_{name}_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lz11_roundtrips_literals_and_backrefs() {
        // Uncompressed: "ABABABABAB" (10 bytes)
        // Literal 'A', Literal 'B', backref len=8 (ind=7 -> 0x70), disp=2 (disp-1 = 1 -> 0x01)
        // Flags: 0b0010_0000 = 0x20
        let stream = [
            0x11, 10, 0, 0, // magic + 24-bit size = 10
            0x20, // flags: bit 0=lit, bit 1=lit, bit 2=ref
            b'A', b'B', 0x70, 0x01, // len=7+1=8, disp=1+1=2
        ];
        let decoded = decompress_lz11(&stream).expect("valid LZ11");
        assert_eq!(decoded, b"ABABABABAB");
    }

    #[test]
    fn lz11_rejects_bad_magic_and_out_of_bounds_disp() {
        assert!(decompress_lz11(&[0x10, 4, 0, 0, 0, 1, 2, 3, 4]).is_err());
        // disp=5 when output is empty
        assert!(decompress_lz11(&[0x11, 4, 0, 0, 0x80, 0x30, 0x04]).is_err());
    }

    #[test]
    fn darc_find_entry_locates_nested_file_case_insensitively() {
        // Build minimal synthetic darc with root, dir "info", file "00.bcres" -> b"CGFX"
        let mut names = Vec::<u8>::new();
        let mut push_utf16 = |s: &str| -> u32 {
            let off = names.len() as u32;
            for u in s.encode_utf16() {
                names.extend_from_slice(&u.to_le_bytes());
            }
            names.extend_from_slice(&0u16.to_le_bytes());
            off
        };
        let n_root = push_utf16("");
        let n_dir = push_utf16("info");
        let n_file = push_utf16("00.bcres");

        let table_off = 0x1Cu32;
        let root_count = 3u32;
        let data_off = table_off + root_count * 12 + names.len() as u32;
        let payload = b"CGFX_TEST";

        let mut darc = Vec::new();
        darc.extend_from_slice(b"darc");
        darc.extend_from_slice(&0xFEFFu16.to_le_bytes());
        darc.extend_from_slice(&0x1Cu16.to_le_bytes());
        darc.extend_from_slice(&0x0100_0000u32.to_le_bytes());
        darc.extend_from_slice(&(data_off + payload.len() as u32).to_le_bytes());
        darc.extend_from_slice(&table_off.to_le_bytes());
        darc.extend_from_slice(&(root_count * 12 + names.len() as u32).to_le_bytes());
        darc.extend_from_slice(&data_off.to_le_bytes());

        // Entry 0: root dir (end=3)
        darc.extend_from_slice(&(0x0100_0000u32 | n_root).to_le_bytes());
        darc.extend_from_slice(&0u32.to_le_bytes());
        darc.extend_from_slice(&root_count.to_le_bytes());
        // Entry 1: dir "info" (end=3)
        darc.extend_from_slice(&(0x0100_0000u32 | n_dir).to_le_bytes());
        darc.extend_from_slice(&0u32.to_le_bytes());
        darc.extend_from_slice(&3u32.to_le_bytes());
        // Entry 2: file "00.bcres"
        darc.extend_from_slice(&n_file.to_le_bytes());
        darc.extend_from_slice(&data_off.to_le_bytes());
        darc.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        darc.extend_from_slice(&names);
        darc.extend_from_slice(payload);

        assert_eq!(darc_find_entry(&darc, "info/00.bcres"), Some(&payload[..]));
        assert_eq!(darc_find_entry(&darc, "INFO/00.BCRES"), Some(&payload[..]));
        assert_eq!(darc_find_entry(&darc, "info/missing.bcres"), None);
    }

    #[test]
    fn portrait_cleanup_keys_exterior_black_while_keeping_interior_black_opaque() {
        // 12x12 image: black exterior border, bright white ring (x/y in 2..10),
        // and pure-black interior pupil (x/y in 5..7) that MUST stay opaque!
        let mut src = RgbaCanvas::new(12, 12);
        for y in 0..12 {
            for x in 0..12 {
                let inside_ring = (2..10).contains(&x) && (2..10).contains(&y);
                let inside_pupil = (5..7).contains(&x) && (5..7).contains(&y);
                if inside_ring && !inside_pupil {
                    src.set_pixel(x, y, [240, 220, 200, 255]);
                } else {
                    src.set_pixel(x, y, [0, 0, 0, 255]);
                }
            }
        }
        let cleaned = clean_portrait_alpha(&src);
        assert_eq!(cleaned.pixel(0, 0)[3], 0, "exterior black must become transparent");
        assert_eq!(cleaned.pixel(1, 1)[3], 0, "exterior black near edge must become transparent");
        assert_eq!(cleaned.pixel(3, 3)[3], 255, "solid character interior must stay opaque");
        assert_eq!(
            cleaned.pixel(5, 5)[3],
            255,
            "interior pure-black detail (shorts/eyes) must remain 100% opaque"
        );
    }

    #[test]
    fn stamp_cache_check_short_circuits_when_all_assets_exist() {
        let dir = temp_dir("stamp_fast_path");
        assert!(!is_cache_populated(&dir));

        for kind in PreviewAssetKind::ALL {
            std::fs::write(dir.join(kind.filename()), b"stub").unwrap();
        }
        assert!(!is_cache_populated(&dir), "missing stamp must require extraction");

        write_stamp_atomic(&dir).unwrap();
        assert!(is_cache_populated(&dir));

        // Even with a non-existent ROM path, populated cache short-circuits in <1 ms!
        let fake_rom = dir.join("does_not_exist.cci");
        let count = ensure_official_hud_preview_assets(&fake_rom, &dir).unwrap();
        assert_eq!(count, PreviewAssetKind::COUNT);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "requires local KIU ROM to verify runtime 256x256 ROM icon composition"]
    fn compose_kiu_rom_icon_from_real_rom() {
        let rom_path = std::env::var("KIU_VERIFY_ROM").expect("set KIU_VERIFY_ROM");
        let title = Title::load(Path::new(&rom_path)).expect("load KIU ROM");
        let started = std::time::Instant::now();
        let (rgba, w, h) = compose_kiu_rom_icon_from_title(&title).expect("compose KIU ROM icon");
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        assert_eq!((w, h), (256, 256));
        assert_eq!(rgba.len(), 256 * 256 * 4);
        if let Ok(out) = std::env::var("KIU_ROM_ICON_OUT") {
            let img = image::RgbaImage::from_raw(w, h, rgba).expect("valid RGBA");
            img.save(&out).expect("save composed icon");
            eprintln!("Wrote {out} ({w}x{h}) in {elapsed_ms:.1} ms");
        }
    }
}
