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
pub const STAMP_FILENAME: &str = "rom_extracted_v8.stamp";
const STAMP_CONTENTS: &str = "kiu-official-hud-preview-v8\n";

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

    let item_card = build_item_card_sprite(first_blade.as_ref(), tgt.as_ref());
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

/// Official Weapon / Item Pickup Icon Sheet (`208x52`, exact `4.0:1` aspect ratio of
/// KIU's slim `260x64` `ITEM_CARD_ISLAND` frosted pickup bar):
/// - Places the bare floating official First Blade icon inside `[6..50, 4..48]` on a
///   transparent canvas (no dark square or gold frame), matching KIU's real in-game pickup
///   toast where the bare item icon floats cleanly inside a translucent frosted light-grey
///   rounded card (full mode) or completely bare on screen (condensed mode).
/// - In full mode, `kiu_options.rs` draws KIU's frosted translucent rounded card backing +
///   item name alongside this icon; in Condensed Pickups mode it crops `u in [0.02..0.26]`
///   directly so ONLY the bare floating weapon icon appears!
fn build_item_card_sprite(
    first_blade: Option<&RgbaCanvas>,
    tgt: Option<&RgbaCanvas>,
) -> RgbaCanvas {
    let mut canvas = RgbaCanvas::new(208, 54);

    // Official bare First Blade icon centered cleanly inside `[6..50, 5..49]` with a soft shadow.
    if let Some(blade) = first_blade {
        let cropped = crop_tight_alpha(blade, 16);
        let fitted = fit_aspect_bilinear(&cropped, 44, 44);
        let bx = 28 - (fitted.width as i32) / 2;
        let by = 27 - (fitted.height as i32) / 2;
        canvas.composite_over(&fitted, bx + 1, by + 2, [16, 18, 24, 96]);
        canvas.composite_over(&fitted, bx, by, [255, 255, 255, 255]);
    } else if let Some(tgt_atlas) = tgt {
        let mini_blade = tgt_atlas.crop(0, 0, 18, 18).resize_bilinear(40, 40);
        canvas.composite_over(&mini_blade, 10, 9, [16, 18, 24, 96]);
        canvas.composite_over(&mini_blade, 9, 7, [255, 255, 255, 255]);
    }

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

// ---------------------------------------------------------------------------
// Pastel Duotone Wash Achievement Badges (Row A, Desktop + Android only)
// ---------------------------------------------------------------------------

#[cfg(not(target_os = "horizon"))]
pub const ACH_PORTRAIT_STAMP_FILENAME: &str = "ach_portraits_v3.stamp";
#[cfg(not(target_os = "horizon"))]
const ACH_PORTRAIT_STAMP_CONTENTS: &str = "kiu-ach-pastel-duotone-v3\n";
#[cfg(not(target_os = "horizon"))]
const ACH_PORTRAIT_SIZE: u32 = 128;

/// Returns `<data_dir>/cache/ach_icons/v3`.
#[cfg(not(target_os = "horizon"))]
pub fn ach_icons_cache_dir(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("cache").join("ach_icons").join("v3")
}

/// Fast `<1 ms` check for whether the versioned stamp and all unlocked + locked
/// achievement portrait badge PNGs exist under `cache_dir`.
#[cfg(not(target_os = "horizon"))]
pub fn is_ach_portrait_cache_populated(cache_dir: &Path) -> bool {
    if !cache_dir.join(ACH_PORTRAIT_STAMP_FILENAME).is_file() {
        return false;
    }
    crate::achievements::PortraitBadge::ALL.iter().all(|badge| {
        cache_dir.join(badge.filename(true)).is_file()
            && cache_dir.join(badge.filename(false)).is_file()
    })
}

/// Primary-color Pastel Duotone Wash ramp for one character badge:
/// maps smooth percentile-normalized luminance continuously across
/// `dark_ink` -> `mid_primary` -> `light_highlight` over warm ivory parchment (`#F9F3E7`)
/// with a subtle matching radial `aura` (zero Sobel noise, zero quantization banding).
#[cfg(not(target_os = "horizon"))]
#[derive(Debug, Clone, Copy)]
pub struct DuotonePalette {
    pub dark_ink: [f32; 3],
    pub mid_primary: [f32; 3],
    pub light_highlight: [f32; 3],
    pub aura: [f32; 3],
}

#[cfg(not(target_os = "horizon"))]
const fn rgb_f32(r: u8, g: u8, b: u8) -> [f32; 3] {
    [r as f32, g as f32, b as f32]
}

#[cfg(not(target_os = "horizon"))]
pub const fn portrait_duotone_palette(badge: crate::achievements::PortraitBadge) -> DuotonePalette {
    use crate::achievements::PortraitBadge as P;
    match badge {
        // Pit: Sky-blue / cerulean
        P::Pit => DuotonePalette {
            dark_ink: rgb_f32(0x1F, 0x4E, 0x78),
            mid_primary: rgb_f32(0x4B, 0x94, 0xD0),
            light_highlight: rgb_f32(0xEB, 0xF5, 0xFD),
            aura: rgb_f32(0xD4, 0xE9, 0xFA),
        },
        // Palutena: Emerald-green
        P::Palutena => DuotonePalette {
            dark_ink: rgb_f32(0x1D, 0x57, 0x40),
            mid_primary: rgb_f32(0x3E, 0x9D, 0x76),
            light_highlight: rgb_f32(0xE8, 0xF8, 0xF0),
            aura: rgb_f32(0xD2, 0xF0, 0xE2),
        },
        // Medusa: Royal purple / violet
        P::Medusa => DuotonePalette {
            dark_ink: rgb_f32(0x43, 0x25, 0x5E),
            mid_primary: rgb_f32(0x86, 0x56, 0xAE),
            light_highlight: rgb_f32(0xF4, 0xEC, 0xFA),
            aura: rgb_f32(0xE6, 0xD8, 0xF3),
        },
        // Magnus: Crimson-rust / umber
        P::Magnus => DuotonePalette {
            dark_ink: rgb_f32(0x5C, 0x23, 0x1D),
            mid_primary: rgb_f32(0xB4, 0x5C, 0x46),
            light_highlight: rgb_f32(0xFA, 0xEE, 0xEA),
            aura: rgb_f32(0xF3, 0xDF, 0xD7),
        },
        // Hewdraw: Sea-teal / jade
        P::Hewdraw => DuotonePalette {
            dark_ink: rgb_f32(0x1E, 0x50, 0x52),
            mid_primary: rgb_f32(0x46, 0x96, 0x96),
            light_highlight: rgb_f32(0xE8, 0xF7, 0xF7),
            aura: rgb_f32(0xD3, 0xEC, 0xEC),
        },
        // Fire Pandora (Ch 5): Electric flame-blue
        P::Pandora => DuotonePalette {
            dark_ink: rgb_f32(0x1A, 0x42, 0x78),
            mid_primary: rgb_f32(0x38, 0x9A, 0xD4),
            light_highlight: rgb_f32(0xE7, 0xF7, 0xFD),
            aura: rgb_f32(0xCF, 0xEC, 0xFA),
        },
        // Dark Pit: Dark plum-purple
        P::DarkPit => DuotonePalette {
            dark_ink: rgb_f32(0x34, 0x21, 0x45),
            mid_primary: rgb_f32(0x74, 0x55, 0x8E),
            light_highlight: rgb_f32(0xF1, 0xEC, 0xF6),
            aura: rgb_f32(0xE3, 0xD9, 0xEC),
        },
        // Poseidon: Ocean-blue
        P::Poseidon => DuotonePalette {
            dark_ink: rgb_f32(0x1B, 0x3F, 0x6B),
            mid_primary: rgb_f32(0x40, 0x7E, 0xB8),
            light_highlight: rgb_f32(0xEA, 0xF3, 0xFC),
            aura: rgb_f32(0xD3, 0xE6, 0xF7),
        },
        // Thanatos: Sinister indigo-purple
        P::Thanatos => DuotonePalette {
            dark_ink: rgb_f32(0x2C, 0x29, 0x60),
            mid_primary: rgb_f32(0x6A, 0x69, 0xB0),
            light_highlight: rgb_f32(0xEF, 0xEF, 0xFA),
            aura: rgb_f32(0xDF, 0xDF, 0xF4),
        },
        // Arlon: Lunar midnight-blue
        P::Arlon => DuotonePalette {
            dark_ink: rgb_f32(0x24, 0x36, 0x56),
            mid_primary: rgb_f32(0x5E, 0x7C, 0xA6),
            light_highlight: rgb_f32(0xED, 0xF2, 0xF9),
            aura: rgb_f32(0xDC, 0xE5, 0xF2),
        },
        // Viridi: Pink & Red (rich crimson-red shadows -> vibrant rose-pink -> blush-ivory)
        P::Viridi => DuotonePalette {
            dark_ink: rgb_f32(0x7A, 0x1E, 0x32),
            mid_primary: rgb_f32(0xD9, 0x64, 0x86),
            light_highlight: rgb_f32(0xFD, 0xF0, 0xF4),
            aura: rgb_f32(0xF9, 0xDC, 0xE5),
        },
        // Phosphora: Electric lightning-gold
        P::Phosphora => DuotonePalette {
            dark_ink: rgb_f32(0x6E, 0x4B, 0x16),
            mid_primary: rgb_f32(0xD4, 0x9E, 0x32),
            light_highlight: rgb_f32(0xFD, 0xF7, 0xE6),
            aura: rgb_f32(0xF8, 0xEC, 0xC8),
        },
        // Hades: Hellfire crimson-magenta
        P::Hades => DuotonePalette {
            dark_ink: rgb_f32(0x69, 0x17, 0x2E),
            mid_primary: rgb_f32(0xC2, 0x40, 0x66),
            light_highlight: rgb_f32(0xFC, 0xEC, 0xF1),
            aura: rgb_f32(0xF7, 0xD6, 0xE0),
        },
        // Pyrrhon: Solar flame orange-red
        P::Pyrrhon => DuotonePalette {
            dark_ink: rgb_f32(0x75, 0x27, 0x17),
            mid_primary: rgb_f32(0xDB, 0x69, 0x38),
            light_highlight: rgb_f32(0xFD, 0xF0, 0xE8),
            aura: rgb_f32(0xF9, 0xDF, 0xD0),
        },
        // Chariot Master: Chariot gold-bronze
        P::ChariotMaster => DuotonePalette {
            dark_ink: rgb_f32(0x5C, 0x43, 0x1C),
            mid_primary: rgb_f32(0xB8, 0x8E, 0x46),
            light_highlight: rgb_f32(0xFA, 0xF4, 0xE6),
            aura: rgb_f32(0xF2, 0xE7, 0xCE),
        },
        // Amazon Pandora (Ch 22): Royal fuchsia-violet
        P::AmazonPandora => DuotonePalette {
            dark_ink: rgb_f32(0x5C, 0x1D, 0x52),
            mid_primary: rgb_f32(0xB8, 0x4F, 0xA6),
            light_highlight: rgb_f32(0xFB, 0xEE, 0xF8),
            aura: rgb_f32(0xF4, 0xDA, 0xF0),
        },
        // Dyntos: Forge ember-bronze
        P::Dyntos => DuotonePalette {
            dark_ink: rgb_f32(0x4E, 0x35, 0x20),
            mid_primary: rgb_f32(0xA6, 0x75, 0x46),
            light_highlight: rgb_f32(0xF9, 0xF2, 0xE8),
            aura: rgb_f32(0xF0, 0xE3, 0xD1),
        },
    }
}

/// Source specification mapping each [`PortraitBadge`] to its dialogue portrait archive
/// (`<region>/info/<archive>`), preferred expressive `FB_NNN` textures inside `info/00.bcres`,
/// and whether to mirror horizontally (`flip_x`) so every character uniformly faces LEFT.
#[cfg(not(target_os = "horizon"))]
struct PortraitSourceSpec {
    badge: crate::achievements::PortraitBadge,
    archive: &'static str,
    textures: &'static [&'static str],
    flip_x: bool,
}

#[cfg(not(target_os = "horizon"))]
const PORTRAIT_SOURCES: &[PortraitSourceSpec] = {
    use crate::achievements::PortraitBadge as P;
    &[
        PortraitSourceSpec { badge: P::Pit, archive: "a010.zrc", textures: &["FB_004", "FB_000", "FB_001"], flip_x: false },
        PortraitSourceSpec { badge: P::Palutena, archive: "a010.zrc", textures: &["FB_030", "FB_031", "FB_033"], flip_x: true },
        PortraitSourceSpec { badge: P::Medusa, archive: "a010.zrc", textures: &["FB_110", "FB_111", "FB_112"], flip_x: false },
        PortraitSourceSpec { badge: P::Magnus, archive: "g020.zrc", textures: &["FB_140", "FB_141", "FB_142"], flip_x: false },
        PortraitSourceSpec { badge: P::Hewdraw, archive: "a030.zrc", textures: &["FB_220", "FB_221", "FB_222"], flip_x: true },
        PortraitSourceSpec { badge: P::Pandora, archive: "g050.zrc", textures: &["FB_170", "FB_171", "FB_172"], flip_x: false },
        PortraitSourceSpec { badge: P::DarkPit, archive: "a060.zrc", textures: &["FB_090", "FB_091", "FB_092"], flip_x: false },
        PortraitSourceSpec { badge: P::Poseidon, archive: "a070.zrc", textures: &["FB_241", "FB_242", "FB_240"], flip_x: true },
        PortraitSourceSpec { badge: P::Thanatos, archive: "g070.zrc", textures: &["FB_260", "FB_261", "FB_262"], flip_x: true },
        PortraitSourceSpec { badge: P::Arlon, archive: "a130.zrc", textures: &["FB_190", "FB_191", "FB_192"], flip_x: false },
        PortraitSourceSpec { badge: P::Viridi, archive: "a140.zrc", textures: &["FB_050", "FB_052", "FB_053"], flip_x: false },
        PortraitSourceSpec { badge: P::Phosphora, archive: "a140.zrc", textures: &["FB_150", "FB_151", "FB_152"], flip_x: true },
        PortraitSourceSpec { badge: P::Hades, archive: "a140.zrc", textures: &["FB_072", "FB_073", "FB_071"], flip_x: false },
        PortraitSourceSpec { badge: P::Pyrrhon, archive: "a150.zrc", textures: &["FB_130", "FB_131", "FB_132"], flip_x: false },
        PortraitSourceSpec { badge: P::ChariotMaster, archive: "g190.zrc", textures: &["FB_200", "FB_201"], flip_x: false },
        PortraitSourceSpec { badge: P::AmazonPandora, archive: "g220.zrc", textures: &["FB_180", "FB_181", "FB_182"], flip_x: false },
        PortraitSourceSpec { badge: P::Dyntos, archive: "a240.zrc", textures: &["FB_160", "FB_161", "FB_162"], flip_x: true },
    ]
};

/// Ensures that all Pastel Duotone Wash character achievement badges exist under `cache_dir`,
/// extracting and rasterizing them deterministically from the user's own loaded KIU ROM only
/// when the versioned stamp or any expected PNG is missing.
///
/// Returns the number of character badges prepared (`0..=PortraitBadge::ALL.len()`).
#[cfg(not(target_os = "horizon"))]
pub fn ensure_achievement_portrait_stamps(rom_path: &Path, cache_dir: &Path) -> Result<usize, String> {
    if is_ach_portrait_cache_populated(cache_dir) {
        return Ok(crate::achievements::PortraitBadge::ALL.len());
    }

    let started = std::time::Instant::now();
    let title = Title::load(rom_path)
        .map_err(|err| format!("failed to open ROM {}: {err}", rom_path.display()))?;
    let romfs = title
        .romfs
        .as_ref()
        .ok_or_else(|| format!("ROM {} has no RomFS", rom_path.display()))?;
    let image = title.image();

    let count = extract_achievement_portraits_from_romfs(image, romfs, cache_dir)?;
    if count == crate::achievements::PortraitBadge::ALL.len() {
        write_ach_portrait_stamp_atomic(cache_dir)?;
    }

    log::info!(
        "hud_rom_assets: prepared {count}/{} pastel duotone achievement badges in {:.0} ms ({})",
        crate::achievements::PortraitBadge::ALL.len(),
        started.elapsed().as_secs_f64() * 1000.0,
        cache_dir.display(),
    );
    Ok(count)
}

#[cfg(not(target_os = "horizon"))]
fn extract_achievement_portraits_from_romfs(
    image: &RomImage,
    romfs: &RomFs,
    cache_dir: &Path,
) -> Result<usize, String> {
    let region = detect_region_prefix(romfs)
        .ok_or_else(|| "could not locate Kid Icarus: Uprising info/common.zrc in RomFS".to_owned())?;

    // Cache decompressed `.zrc` archives during this single pass so multi-character archives
    // (`a010.zrc`, `a140.zrc`) are only LZ11-decoded once.
    let mut loaded_archives: std::collections::HashMap<&'static str, Vec<u8>> =
        std::collections::HashMap::new();
    let mut written = 0usize;

    for spec in PORTRAIT_SOURCES {
        if !loaded_archives.contains_key(spec.archive) {
            let path = format!("{region}/info/{}", spec.archive);
            match load_romfs_archive(image, romfs, &path) {
                Ok(arc) => {
                    loaded_archives.insert(spec.archive, arc);
                }
                Err(err) => {
                    log::warn!(
                        "hud_rom_assets: skipping portrait {:?} (archive {path} unavailable: {err})",
                        spec.badge
                    );
                    continue;
                }
            }
        }
        let Some(arc) = loaded_archives.get(spec.archive) else {
            continue;
        };
        let Some(bcres) = darc_find_entry(arc, "info/00.bcres") else {
            log::warn!(
                "hud_rom_assets: missing info/00.bcres in {region}/info/{}",
                spec.archive
            );
            continue;
        };

        let mut decoded: Option<RgbaCanvas> = None;
        for tex_name in spec.textures {
            if let Ok(tex) = cgfx_decode_texture(bcres, tex_name) {
                decoded = Some(tex);
                break;
            }
        }
        if decoded.is_none() && spec.badge == crate::achievements::PortraitBadge::Hades {
            let fb_path = format!("{region}/info/a120.zrc");
            if let Ok(fb_arc) = load_romfs_archive(image, romfs, &fb_path) {
                if let Some(fb_bcres) = darc_find_entry(&fb_arc, "info/00.bcres") {
                    decoded = cgfx_decode_texture(fb_bcres, "FB_071").ok();
                }
            }
        }

        let Some(raw) = decoded else {
            log::warn!(
                "hud_rom_assets: no matching portrait texture {:?} in {}",
                spec.textures,
                spec.archive
            );
            continue;
        };

        let palette = portrait_duotone_palette(spec.badge);
        let (unlocked, locked) = render_pastel_duotone_badge(&raw, palette, spec.flip_x);
        save_named_canvas_atomic(cache_dir, &spec.badge.filename(true), &unlocked)?;
        save_named_canvas_atomic(cache_dir, &spec.badge.filename(false), &locked)?;
        written += 1;
    }

    Ok(written)
}

#[cfg(not(target_os = "horizon"))]
fn write_ach_portrait_stamp_atomic(cache_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let final_path = cache_dir.join(ACH_PORTRAIT_STAMP_FILENAME);
    let tmp_path = cache_dir.join(format!("{ACH_PORTRAIT_STAMP_FILENAME}.tmp"));
    std::fs::write(&tmp_path, ACH_PORTRAIT_STAMP_CONTENTS).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        e.to_string()
    })
}

#[cfg(not(target_os = "horizon"))]
fn save_named_canvas_atomic(cache_dir: &Path, filename: &str, canvas: &RgbaCanvas) -> Result<(), String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let img = image::RgbaImage::from_raw(canvas.width, canvas.height, canvas.pixels.clone())
        .ok_or_else(|| format!("invalid RGBA buffer for {filename}"))?;
    let final_path = cache_dir.join(filename);
    let tmp_path = cache_dir.join(format!("{filename}.tmp"));
    img.save_with_format(&tmp_path, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        e.to_string()
    })
}

#[cfg(not(target_os = "horizon"))]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(not(target_os = "horizon"))]
fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let k = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * k,
        a[1] + (b[1] - a[1]) * k,
        a[2] + (b[2] - a[2]) * k,
    ]
}

/// Premultiplied bilinear RGBA sample from `cleaned` (returns zero outside source bounds,
/// except when `clamp_bottom` is true and `fy` extends past the flush bottom bust edge so
/// the bust anchors seamlessly into the bottom rim of the circular badge).
#[cfg(not(target_os = "horizon"))]
fn sample_bilinear_premult(src: &RgbaCanvas, fx: f32, fy: f32, clamp_bottom: bool) -> [f32; 4] {
    if src.width == 0 || src.height == 0 {
        return [0.0; 4];
    }
    if fx < -0.5 || fy < -0.5 || fx > src.width as f32 - 0.5 {
        return [0.0; 4];
    }
    if !clamp_bottom && fy > src.height as f32 - 0.5 {
        return [0.0; 4];
    }
    let sx = fx.clamp(0.0, (src.width - 1) as f32);
    let sy = fy.clamp(0.0, (src.height - 1) as f32);
    let x0 = sx.floor() as u32;
    let y0 = sy.floor() as u32;
    let x1 = (x0 + 1).min(src.width - 1);
    let y1 = (y0 + 1).min(src.height - 1);
    let tx = sx - x0 as f32;
    let ty = sy - y0 as f32;

    let p00 = src.pixel(x0, y0);
    let p10 = src.pixel(x1, y0);
    let p01 = src.pixel(x0, y1);
    let p11 = src.pixel(x1, y1);

    let a00 = p00[3] as f32 / 255.0;
    let a10 = p10[3] as f32 / 255.0;
    let a01 = p01[3] as f32 / 255.0;
    let a11 = p11[3] as f32 / 255.0;

    let a_top = a00 + (a10 - a00) * tx;
    let a_bot = a01 + (a11 - a01) * tx;
    let a = (a_top + (a_bot - a_top) * ty).clamp(0.0, 1.0);
    let mut out = [0.0f32; 4];
    out[3] = a;
    if a > 1e-4 {
        for c in 0..3 {
            let c00 = p00[c] as f32 * a00;
            let c10 = p10[c] as f32 * a10;
            let c01 = p01[c] as f32 * a01;
            let c11 = p11[c] as f32 * a11;
            let top = c00 + (c10 - c00) * tx;
            let bot = c01 + (c11 - c01) * tx;
            out[c] = top + (bot - top) * ty;
        }
    }
    out
}

/// Gentle 3-tap separable Gaussian blur (`sigma ≈ 0.58`) for silky anti-aliased portrait edges.
#[cfg(not(target_os = "horizon"))]
fn smooth_alpha_gentle(src: &[f32], size: usize) -> Vec<f32> {
    const K: [f32; 3] = [0.22, 0.56, 0.22];
    let mut tmp = vec![0.0f32; size * size];
    let mut dst = vec![0.0f32; size * size];

    for y in 0..size {
        let row = y * size;
        for x in 0..size {
            let xm = x.saturating_sub(1);
            let xp = (x + 1).min(size - 1);
            tmp[row + x] = src[row + xm] * K[0] + src[row + x] * K[1] + src[row + xp] * K[2];
        }
    }
    for y in 0..size {
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(size - 1);
        for x in 0..size {
            dst[y * size + x] =
                tmp[ym * size + x] * K[0] + tmp[y * size + x] * K[1] + tmp[yp * size + x] * K[2];
        }
    }
    dst
}

/// Deterministically transforms a decoded Kid Icarus: Uprising dialogue portrait texture into a
/// **Row A — Pastel Duotone Wash** circular badge pair (`128×128` RGBA):
/// - **Unlocked (`0`)**: Smooth continuous percentile-normalized luminance ramp
///   (`dark_ink` -> `mid_primary` -> `light_highlight`) with gentle S-curve contrast over warm
///   ivory parchment (`#F9F3E7`) and a soft matching radial aura — zero Sobel noise, zero banding.
/// - **Locked (`1`)**: Smooth muted parchment-gray continuous duotone (`#8A8073 -> #BEB5A7 -> #ECE5D8`)
///   over neutral warm parchment (`#EFE8DB`).
#[cfg(not(target_os = "horizon"))]
pub fn render_pastel_duotone_badge(
    src: &RgbaCanvas,
    palette: DuotonePalette,
    flip_x: bool,
) -> (RgbaCanvas, RgbaCanvas) {
    let size = ACH_PORTRAIT_SIZE;
    let size_usize = size as usize;
    let n_pix = size_usize * size_usize;

    // Step 1: Preserve native ETC1A4 alpha if present; otherwise key exterior black (ETC1).
    let total_src = (src.width as usize).saturating_mul(src.height as usize).max(1);
    let transparent_src = src.pixels.chunks_exact(4).filter(|p| p[3] < 128).count();
    let mut cleaned = if transparent_src * 20 >= total_src {
        src.clone()
    } else {
        clean_portrait_alpha(src)
    };
    if flip_x {
        cleaned = cleaned.flip_horizontal();
    }

    // Step 2: Consistent bust framing anchored cleanly to the bottom rim with comfortable
    // top/side headroom inside the 128x128 circular badge.
    let (sw, sh) = (cleaned.width, cleaned.height);
    let mut min_x = sw;
    let mut min_y = sh;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    for y in 0..sh {
        for x in 0..sw {
            if cleaned.pixel(x, y)[3] >= 48 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }

    let center_f = size as f32 * 0.5;
    let circle_r = size as f32 * 0.5 - 1.25;
    let bust_bottom_flush = min_y <= max_y && max_y + 4 >= sh;

    let (src_cx, src_anchor_y, dst_anchor_y, scale) = if min_x <= max_x && min_y <= max_y {
        let bw = (max_x - min_x + 1) as f32;
        let bh = (max_y - min_y + 1) as f32;

        let upper_y_end = min_y + ((bh * 0.65).ceil() as u32).max(1);
        let mut sum_x = 0.0f32;
        let mut sum_w = 0.0f32;
        for y in min_y..upper_y_end.min(sh) {
            for x in min_x..=max_x {
                let a = cleaned.pixel(x, y)[3] as f32 / 255.0;
                if a > 0.25 {
                    sum_x += (x as f32 + 0.5) * a;
                    sum_w += a;
                }
            }
        }
        let bbox_cx = (min_x as f32 + max_x as f32 + 1.0) * 0.5;
        let mass_cx = if sum_w > 0.0 { sum_x / sum_w } else { bbox_cx };
        let cx = bbox_cx * 0.68 + mass_cx * 0.32;

        let (anchor_src_y, anchor_dst_y) = if bust_bottom_flush {
            (max_y as f32 + 1.0, center_f + circle_r + 0.5)
        } else {
            ((min_y as f32 + max_y as f32 + 1.0) * 0.5, center_f)
        };

        let check_y_limit = if bust_bottom_flush {
            min_y + ((bh * 0.62).ceil() as u32).max(1)
        } else {
            max_y + 1
        };

        let mut check_pts: Vec<(f32, f32)> = Vec::new();
        for y in min_y..check_y_limit.min(sh) {
            let mut row_l = None;
            let mut row_r = None;
            for x in min_x..=max_x {
                if cleaned.pixel(x, y)[3] >= 64 {
                    if row_l.is_none() {
                        row_l = Some(x);
                    }
                    row_r = Some(x);
                }
            }
            if let (Some(xl), Some(xr)) = (row_l, row_r) {
                check_pts.push((xl as f32 + 0.5, y as f32 + 0.5));
                if xr != xl {
                    check_pts.push((xr as f32 + 0.5, y as f32 + 0.5));
                }
            }
        }

        let scale_v = if bust_bottom_flush {
            (1.82 * circle_r) / bh.max(1.0)
        } else {
            (1.68 * circle_r) / bh.max(1.0)
        };
        let scale_h = (1.76 * circle_r) / bw.max(1.0);
        let base_scale = scale_v.min(scale_h);

        let safe_r = circle_r * 0.90;
        let safe_r2 = safe_r * safe_r;
        let fits_upper = |s: f32| -> bool {
            for &(px, py) in &check_pts {
                let rx = (px - cx) * s;
                let ry = (anchor_dst_y + (py - anchor_src_y) * s) - center_f;
                if ry <= circle_r * 0.35 && rx * rx + ry * ry > safe_r2 {
                    return false;
                }
            }
            true
        };

        let mut chosen = base_scale * 0.80;
        for step in 0..=16 {
            let candidate = base_scale * (1.0 - step as f32 * 0.02);
            if fits_upper(candidate) {
                chosen = candidate;
                break;
            }
        }
        (cx, anchor_src_y, anchor_dst_y, chosen)
    } else {
        let s = size as f32 / (sw.max(sh).max(1) as f32);
        (sw as f32 * 0.5, sh as f32 * 0.5, center_f, s)
    };

    // Step 3: 2x2 supersampled premultiplied bilinear resample into 128x128 luma + alpha buffers.
    let mut raw_luma = vec![0.0f32; n_pix];
    let mut raw_alpha = vec![0.0f32; n_pix];
    let mut opaque_lumas = Vec::with_capacity(n_pix);
    let inv_scale = 1.0 / scale.max(1e-4);

    for y in 0..size {
        for x in 0..size {
            let mut acc_r = 0.0f32;
            let mut acc_g = 0.0f32;
            let mut acc_b = 0.0f32;
            let mut acc_a = 0.0f32;
            for sy in 0..2 {
                for sx in 0..2 {
                    let u = x as f32 + (sx as f32 + 0.5) * 0.5;
                    let v = y as f32 + (sy as f32 + 0.5) * 0.5;
                    let fx = src_cx + (u - center_f) * inv_scale - 0.5;
                    let fy = src_anchor_y + (v - dst_anchor_y) * inv_scale - 0.5;
                    let s = sample_bilinear_premult(&cleaned, fx, fy, bust_bottom_flush);
                    acc_r += s[0];
                    acc_g += s[1];
                    acc_b += s[2];
                    acc_a += s[3];
                }
            }
            let a = (acc_a * 0.25).clamp(0.0, 1.0);
            let luma = if acc_a > 1e-4 {
                let r = (acc_r / acc_a) / 255.0;
                let g = (acc_g / acc_a) / 255.0;
                let b = (acc_b / acc_a) / 255.0;
                (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let idx = (y * size + x) as usize;
            raw_luma[idx] = luma;
            raw_alpha[idx] = a;

            let dx = x as f32 + 0.5 - center_f;
            let dy = y as f32 + 0.5 - center_f;
            if a >= 0.5 && (dx * dx + dy * dy).sqrt() <= circle_r - 1.0 {
                opaque_lumas.push(luma);
            }
        }
    }

    // Step 4: Smooth 5th..95th percentile luminance normalization + gentle S-curve (NO Sobel, NO banding).
    let (p_lo, p_hi) = if opaque_lumas.len() >= 16 {
        opaque_lumas.sort_by(|a, b| a.total_cmp(b));
        let lo_idx = ((opaque_lumas.len() - 1) as f32 * 0.05).round() as usize;
        let hi_idx = ((opaque_lumas.len() - 1) as f32 * 0.95).round() as usize;
        let lo = opaque_lumas[lo_idx];
        let hi = opaque_lumas[hi_idx].max(lo + 0.22);
        (lo, hi)
    } else {
        (0.0, 1.0)
    };

    let smoothed_alpha = smooth_alpha_gentle(&raw_alpha, size_usize);

    // Warm luminous ivory parchment disc (#F9F3E7) & Locked neutral warm parchment (#EFE8DB)
    const PAPER_BG: [f32; 3] = rgb_f32(0xF9, 0xF3, 0xE7);
    const LOCKED_BG: [f32; 3] = rgb_f32(0xEF, 0xE8, 0xDB);
    const LOCKED_AURA: [f32; 3] = rgb_f32(0xF7, 0xF2, 0xE8);
    const LOCKED_DARK: [f32; 3] = rgb_f32(0x8A, 0x80, 0x73);
    const LOCKED_MID: [f32; 3] = rgb_f32(0xBE, 0xB5, 0xA7);
    const LOCKED_HI: [f32; 3] = rgb_f32(0xEC, 0xE5, 0xD8);

    let mut unlocked = RgbaCanvas::new(size, size);
    let mut locked = RgbaCanvas::new(size, size);

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - center_f;
            let dy = y as f32 + 0.5 - center_f;
            let dist = (dx * dx + dy * dy).sqrt();
            let circle_cov = (circle_r - dist + 0.5).clamp(0.0, 1.0);
            if circle_cov <= 0.0 {
                continue;
            }

            let idx = (y * size + x) as usize;
            let mask = smoothstep(0.32, 0.65, smoothed_alpha[idx]);

            // Subtle dreamy radial pastel aura behind the portrait.
            let aura_d = (dx * dx + (dy - circle_r * 0.06).powi(2)).sqrt() / (circle_r * 0.92);
            let aura_w = smoothstep(1.0, 0.0, aura_d).powf(1.25);

            let bg_u = lerp_rgb(PAPER_BG, palette.aura, aura_w);
            let bg_l = lerp_rgb(LOCKED_BG, LOCKED_AURA, aura_w * 0.55);

            let (out_u, out_l) = if mask > 0.001 {
                let lin = ((raw_luma[idx] - p_lo) / (p_hi - p_lo)).clamp(0.0, 1.0);
                let v = 0.28 * lin + 0.72 * smoothstep(0.0, 1.0, lin);

                let col_u = if v < 0.52 {
                    lerp_rgb(palette.dark_ink, palette.mid_primary, v / 0.52)
                } else {
                    lerp_rgb(palette.mid_primary, palette.light_highlight, (v - 0.52) / 0.48)
                };
                let col_l = if v < 0.52 {
                    lerp_rgb(LOCKED_DARK, LOCKED_MID, v / 0.52)
                } else {
                    lerp_rgb(LOCKED_MID, LOCKED_HI, (v - 0.52) / 0.48)
                };
                (lerp_rgb(bg_u, col_u, mask), lerp_rgb(bg_l, col_l, mask))
            } else {
                (bg_u, bg_l)
            };

            let out_a = (circle_cov * 255.0).round().clamp(0.0, 255.0) as u8;
            unlocked.set_pixel(
                x,
                y,
                [
                    out_u[0].round().clamp(0.0, 255.0) as u8,
                    out_u[1].round().clamp(0.0, 255.0) as u8,
                    out_u[2].round().clamp(0.0, 255.0) as u8,
                    out_a,
                ],
            );
            locked.set_pixel(
                x,
                y,
                [
                    out_l[0].round().clamp(0.0, 255.0) as u8,
                    out_l[1].round().clamp(0.0, 255.0) as u8,
                    out_l[2].round().clamp(0.0, 255.0) as u8,
                    out_a,
                ],
            );
        }
    }

    (unlocked, locked)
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

    #[cfg(not(target_os = "horizon"))]
    #[test]
    fn pastel_duotone_badge_is_deterministic_128x128_circular_and_supports_flip_x() {
        // Synthetic asymmetric gradient portrait (dark left half, bright right half) on black bg:
        // tests determinism, smooth continuous duotone ramp, circular mask, and horizontal flip_x.
        let mut src = RgbaCanvas::new(128, 128);
        for y in 0..128u32 {
            for x in 0..128u32 {
                let dx = x as f32 - 64.0;
                let dy = y as f32 - 66.0;
                if dx * dx + dy * dy <= 42.0 * 42.0 {
                    let v = if x < 64 { 40u8 } else { 230u8 };
                    src.set_pixel(x, y, [v, v, v, 255]);
                } else {
                    src.set_pixel(x, y, [0, 0, 0, 255]);
                }
            }
        }

        let viridi_pal = portrait_duotone_palette(crate::achievements::PortraitBadge::Viridi);
        let (u1, l1) = render_pastel_duotone_badge(&src, viridi_pal, false);
        let (u2, l2) = render_pastel_duotone_badge(&src, viridi_pal, false);
        let (u_flip, _) = render_pastel_duotone_badge(&src, viridi_pal, true);
        assert_eq!((u1.width, u1.height), (128, 128));
        assert_eq!((l1.width, l1.height), (128, 128));
        assert_eq!(u1.pixels, u2.pixels, "unlocked badge must be deterministic");
        assert_eq!(l1.pixels, l2.pixels, "locked badge must be deterministic");

        // Corners outside the 128x128 circle MUST be transparent.
        assert_eq!(u1.pixel(0, 0)[3], 0);
        assert_eq!(u1.pixel(127, 0)[3], 0);
        assert_eq!(u1.pixel(0, 127)[3], 0);
        assert_eq!(u1.pixel(127, 127)[3], 0);
        assert_eq!(u1.pixel(64, 64)[3], 255);

        // Dark left half maps to deep crimson-red, bright right half maps to blush-ivory;
        // flip_x swaps left and right cleanly!
        let left_px = u1.pixel(44, 64);
        let right_px = u1.pixel(84, 64);
        assert!(
            left_px[0] < right_px[0] && left_px[0] > left_px[1],
            "expected Viridi dark crimson left < bright blush right: left={left_px:?}, right={right_px:?}"
        );
        let flip_left = u_flip.pixel(44, 64);
        let flip_right = u_flip.pixel(84, 64);
        assert!(
            flip_left[0] > flip_right[0],
            "flip_x must mirror dark/light halves: flip_left={flip_left:?}, flip_right={flip_right:?}"
        );
        assert_eq!(
            crate::achievements::PortraitBadge::ALL.len(),
            17,
            "all 17 KIU characters (including split Fire Pandora & Amazon Pandora) must be present"
        );
    }

    #[cfg(not(target_os = "horizon"))]
    #[test]
    fn ach_portrait_stamp_cache_short_circuits_when_populated() {
        let dir = temp_dir("ach_portrait_fast_path");
        assert!(!is_ach_portrait_cache_populated(&dir));
        for badge in crate::achievements::PortraitBadge::ALL {
            std::fs::write(dir.join(badge.filename(true)), b"stub").unwrap();
            std::fs::write(dir.join(badge.filename(false)), b"stub").unwrap();
        }
        assert!(!is_ach_portrait_cache_populated(&dir), "missing stamp file must require extraction");
        write_ach_portrait_stamp_atomic(&dir).unwrap();
        assert!(is_ach_portrait_cache_populated(&dir));

        let fake_rom = dir.join("missing.cci");
        let count = ensure_achievement_portrait_stamps(&fake_rom, &dir).unwrap();
        assert_eq!(count, crate::achievements::PortraitBadge::ALL.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_os = "horizon"))]
    #[test]
    #[ignore = "requires local KIU ROM to extract & verify minimalist portrait stamps"]
    fn extract_and_verify_real_rom_portrait_stamps() {
        let rom_path = std::env::var("KIU_VERIFY_ROM").expect("set KIU_VERIFY_ROM");
        let cache_dir = std::env::var("KIU_STAMP_CACHE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| temp_dir("real_rom_stamps"));
        let _ = std::fs::remove_dir_all(&cache_dir);
        let started = std::time::Instant::now();
        let count = ensure_achievement_portrait_stamps(Path::new(&rom_path), &cache_dir)
            .expect("extract achievement portrait stamps");
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(
            count,
            crate::achievements::PortraitBadge::ALL.len(),
            "all {} character portrait stamps must extract cleanly",
            crate::achievements::PortraitBadge::ALL.len()
        );
        assert!(is_ach_portrait_cache_populated(&cache_dir));

        // Second call must short-circuit via stamp file in <5ms.
        let t2 = std::time::Instant::now();
        let count2 = ensure_achievement_portrait_stamps(Path::new(&rom_path), &cache_dir).unwrap();
        let fast_ms = t2.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(count2, count);
        eprintln!("Extracted {count} portrait stamps in {elapsed_ms:.0} ms (cached check: {fast_ms:.2} ms)");
    }
}
