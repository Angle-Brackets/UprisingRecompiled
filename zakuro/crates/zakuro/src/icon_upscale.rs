//! Pure-Rust edge-directed upscaler for 3DS 48x48 SMDH game icons.
//!
//! Produces a crisp 256x256 RGBA icon for the desktop window / taskbar from the user's own
//! ROM without bundling external neural upscaler models or copyrighted artwork.
//! Uses two passes of perceptual edge-directed 2x interpolation (preserving diagonal contours
//! without stair-stepping) followed by Lanczos3 scaling to 256x256 and a subtle halo-free
//! adaptive sharpen pass.

use std::path::{Path, PathBuf};

/// Output icon side length in pixels (matches standard 256x256 Windows/Linux/macOS taskbar icons).
pub const UPSCALED_ICON_SIZE: u32 = 256;

/// Relative path under `<data_dir>` where the high-res ROM icon PNG is cached.
pub fn cached_rom_icon_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cache").join("rom_icon_v2.png")
}

/// Loads a previously cached upscaled ROM icon `(rgba, width, height)` from `<data_dir>/cache/rom_icon.png`.
pub fn load_cached_rom_icon(data_dir: &Path) -> Option<(Vec<u8>, u32, u32)> {
    let path = cached_rom_icon_path(data_dir);
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    Some((img.into_raw(), w, h))
}

/// Saves the upscaled ROM icon atomically to `<data_dir>/cache/rom_icon_v2.png`.
pub fn save_cached_rom_icon(data_dir: &Path, rgba: &[u8], w: u32, h: u32) {
    let dest = cached_rom_icon_path(data_dir);
    if let Some(parent) = dest.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let Some(img) = image::RgbaImage::from_raw(w, h, rgba.to_vec()) else {
        return;
    };
    let tmp = dest.with_extension("png.tmp");
    if img.save_with_format(&tmp, image::ImageFormat::Png).is_ok() {
        let _ = std::fs::rename(&tmp, &dest);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Wayland `app_id` / X11 `WM_CLASS` used for Kid Icarus: Uprising Recompiled on Linux so
/// Wayland docks/taskbars and Alt-Tab match our `.desktop` entry icon.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
pub const LINUX_DESKTOP_APP_ID: &str = "uprising-recompiled";

/// Persists the clean-room fallback icon PNG under `<data_dir>/cache/fallback_icon.png` on Linux
/// so Wayland has a real on-disk icon path even before the user loads their ROM.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
pub fn ensure_linux_fallback_icon_path(data_dir: &Path, encoded_bytes: &[u8]) -> Option<PathBuf> {
    let dest = data_dir.join("cache").join("fallback_icon.png");
    if dest.is_file() {
        return Some(dest);
    }
    let parent = dest.parent()?;
    std::fs::create_dir_all(parent).ok()?;
    let img = image::load_from_memory(encoded_bytes).ok()?.into_rgba8();
    let tmp = dest.with_extension("png.tmp");
    if img.save_with_format(&tmp, image::ImageFormat::Png).is_ok() && std::fs::rename(&tmp, &dest).is_ok() {
        Some(dest)
    } else {
        let _ = std::fs::remove_file(&tmp);
        None
    }
}

/// Registers/updates `~/.local/share/applications/uprising-recompiled.desktop` (`NoDisplay=true`)
/// pointing `Icon=` at `icon_path` so Linux Wayland compositors (GNOME, KDE, SteamOS Desktop)
/// display our runtime window icon on the dock/taskbar and Alt-Tab switcher.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
pub fn sync_linux_desktop_icon(icon_path: &Path) {
    if crate::updater::is_managed_by_recomplauncher() {
        return;
    }
    let apps_dir = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .map(|base| base.join("applications"));
    let Some(apps_dir) = apps_dir else {
        return;
    };
    if std::fs::create_dir_all(&apps_dir).is_err() {
        return;
    }
    let dest = apps_dir.join(format!("{LINUX_DESKTOP_APP_ID}.desktop"));
    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Kid Icarus: Uprising Recompiled\n\
         Icon={}\n\
         StartupWMClass={LINUX_DESKTOP_APP_ID}\n\
         NoDisplay=true\n",
        icon_path.display()
    );
    if std::fs::read_to_string(&dest).ok().as_deref() == Some(content.as_str()) {
        return;
    }
    let tmp = dest.with_extension("desktop.tmp");
    if std::fs::write(&tmp, content).is_ok() {
        let _ = std::fs::rename(&tmp, &dest);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "android"))))]
pub fn sync_linux_desktop_icon(_icon_path: &Path) {}

/// Upscales a square `src_side x src_side` RGBA icon (typically 48x48 from 3DS SMDH)
/// to `UPSCALED_ICON_SIZE x UPSCALED_ICON_SIZE` (256x256) using perceptual edge-directed
/// 2x passes, Lanczos3 resampling, and Anime4K-style gradient push-pull line sharpening.
pub fn upscale_smdh_icon(rgba: &[u8], src_side: u32) -> Option<(Vec<u8>, u32, u32)> {
    if src_side == 0 || rgba.len() != (src_side * src_side * 4) as usize {
        return None;
    }
    // Stage 1: two passes of sharp edge-directed 2x upscaling (48 -> 96 -> 192).
    let (p1, s1) = edge_directed_2x(rgba, src_side, src_side);
    let (p2, s2) = edge_directed_2x(&p1, s1, s1);

    // Stage 2: Lanczos3 resample (192 -> 256).
    let img = image::RgbaImage::from_raw(s2, s2, p2)?;
    let mut work = image::imageops::resize(
        &img,
        UPSCALED_ICON_SIZE,
        UPSCALED_ICON_SIZE,
        image::imageops::FilterType::Lanczos3,
    );

    // Stage 3: Anime4K-style push-pull passes (thin dark outlines & steepen edge transitions
    // without introducing ringing halos or pixel staircases).
    for _ in 0..3 {
        work = anime4k_push_grad(&work, 0.34);
    }
    work = adaptive_unsharp(&work, 0.55, 4.0);
    Some((work.into_raw(), UPSCALED_ICON_SIZE, UPSCALED_ICON_SIZE))
}

#[inline]
fn sample(buf: &[u8], w: u32, h: u32, x: i32, y: i32) -> [f32; 4] {
    let cx = x.clamp(0, w as i32 - 1) as u32;
    let cy = y.clamp(0, h as i32 - 1) as u32;
    let i = ((cy * w + cx) * 4) as usize;
    [buf[i] as f32, buf[i + 1] as f32, buf[i + 2] as f32, buf[i + 3] as f32]
}

/// Perceptual weighted YUV-like distance between two RGBA colors.
#[inline]
fn color_dist(a: [f32; 4], b: [f32; 4]) -> f32 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    let da = a[3] - b[3];
    let dy = 0.299 * dr + 0.587 * dg + 0.114 * db;
    let du = -0.169 * dr - 0.331 * dg + 0.500 * db;
    let dv = 0.500 * dr - 0.419 * dg - 0.081 * db;
    (48.0 * dy.abs() + 7.0 * du.abs() + 6.0 * dv.abs() + 24.0 * da.abs()) / 48.0
}

#[inline]
fn blend(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let s = 1.0 - t;
    [
        a[0] * s + b[0] * t,
        a[1] * s + b[1] * t,
        a[2] * s + b[2] * t,
        a[3] * s + b[3] * t,
    ]
}

#[inline]
fn to_u8(c: [f32; 4]) -> [u8; 4] {
    [
        c[0].round().clamp(0.0, 255.0) as u8,
        c[1].round().clamp(0.0, 255.0) as u8,
        c[2].round().clamp(0.0, 255.0) as u8,
        c[3].round().clamp(0.0, 255.0) as u8,
    ]
}

/// Perceptual edge-directed 2x upscaler inspired by xBR/Scale2x-SFX:
/// blends each sub-pixel quadrant toward matching orthogonal neighbors when a clean diagonal
/// contour is detected across the 3x3 neighborhood, avoiding staircase aliasing and blur.
fn edge_directed_2x(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32) {
    let ow = w * 2;
    let oh = h * 2;
    let mut out = vec![0u8; (ow * oh * 4) as usize];

    for y in 0..h as i32 {
        for x in 0..w as i32 {
            // 3x3 neighborhood:
            //   a b c
            //   d e f
            //   g h i
            let a = sample(src, w, h, x - 1, y - 1);
            let b = sample(src, w, h, x, y - 1);
            let c = sample(src, w, h, x + 1, y - 1);
            let d = sample(src, w, h, x - 1, y);
            let e = sample(src, w, h, x, y);
            let f = sample(src, w, h, x + 1, y);
            let g = sample(src, w, h, x - 1, y + 1);
            let h_px = sample(src, w, h, x, y + 1);
            let i = sample(src, w, h, x + 1, y + 1);

            // Evaluate each of the 4 quadrants:
            // TL uses (b, d) vs opposite diagonal (a, e) and (c, g)
            let q = |orth1: [f32; 4], orth2: [f32; 4], corner: [f32; 4], opp1: [f32; 4], opp2: [f32; 4]| -> [u8; 4] {
                let d_orth = color_dist(orth1, orth2);
                let d_diag = color_dist(e, corner);
                let d_e_orth = color_dist(e, orth1).min(color_dist(e, orth2));
                let orth_avg = blend(orth1, orth2, 0.5);

                // Strong diagonal contour between orth1 and orth2 that differs from center `e`.
                let edge_strength = if d_orth + 8.0 < d_diag && d_orth < 46.0 && d_e_orth > d_orth * 0.75 {
                    let cont = color_dist(orth1, opp1) + color_dist(orth2, opp2);
                    if cont < d_diag * 1.5 { 0.65 } else { 0.48 }
                } else if d_e_orth < 14.0 {
                    // Gently smooth flat/gradient interiors while keeping sharp edges unblurred.
                    return to_u8(blend(e, orth_avg, 0.14));
                } else {
                    return to_u8(e);
                };
                to_u8(blend(e, orth_avg, edge_strength))
            };

            let tl = q(b, d, a, c, g);
            let tr = q(b, f, c, a, i);
            let bl = q(h_px, d, g, i, a);
            let br = q(h_px, f, i, g, c);

            let ox = (x as u32) * 2;
            let oy = (y as u32) * 2;
            let mut put = |px: u32, py: u32, col: [u8; 4]| {
                let idx = ((py * ow + px) * 4) as usize;
                out[idx..idx + 4].copy_from_slice(&col);
            };
            put(ox, oy, tl);
            put(ox + 1, oy, tr);
            put(ox, oy + 1, bl);
            put(ox + 1, oy + 1, br);
        }
    }
    (out, ow)
}

/// Anime4K-style gradient push pass: computes Sobel luminance gradient across the image, then
/// pushes each edge pixel toward the sharpest-gradient neighbor (thinning blurry upscaled lines
/// and tightening illustration contours with zero ringing artifacts).
fn anime4k_push_grad(img: &image::RgbaImage, strength: f32) -> image::RgbaImage {
    let (w, h) = img.dimensions();
    let raw = img.as_raw();
    let luma = |x: i32, y: i32| -> f32 {
        let p = sample(raw, w, h, x, y);
        0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2]
    };

    // Precompute gradient magnitude per pixel.
    let mut grad = vec![0.0f32; (w * h) as usize];
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let tl = luma(x - 1, y - 1);
            let tc = luma(x, y - 1);
            let tr = luma(x + 1, y - 1);
            let ml = luma(x - 1, y);
            let mr = luma(x + 1, y);
            let bl = luma(x - 1, y + 1);
            let bc = luma(x, y + 1);
            let br = luma(x + 1, y + 1);
            let gx = -tl - 2.0 * ml - bl + tr + 2.0 * mr + br;
            let gy = -tl - 2.0 * tc - tr + bl + 2.0 * bc + br;
            grad[(y as u32 * w + x as u32) as usize] = (gx * gx + gy * gy).sqrt();
        }
    }
    let g_at = |x: i32, y: i32| -> f32 {
        let cx = x.clamp(0, w as i32 - 1) as u32;
        let cy = y.clamp(0, h as i32 - 1) as u32;
        grad[(cy * w + cx) as usize]
    };

    let mut out = img.clone();
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let cc = sample(raw, w, h, x, y);
            let gc = g_at(x, y);
            if gc < 18.0 {
                continue;
            }
            // Check 4 opposing 3-pixel directional brackets (horizontal, vertical, 2 diagonals),
            // matching Anime4K's `getLargest` gradient push rule.
            let dirs: [((i32, i32), (i32, i32), (i32, i32), (i32, i32), (i32, i32), (i32, i32)); 4] = [
                // top vs bottom
                ((-1, -1), (0, -1), (1, -1), (-1, 1), (0, 1), (1, 1)),
                // left vs right
                ((-1, -1), (-1, 0), (-1, 1), (1, -1), (1, 0), (1, 1)),
                // top-left vs bottom-right
                ((-1, 0), (-1, -1), (0, -1), (1, 0), (1, 1), (0, 1)),
                // top-right vs bottom-left
                ((0, -1), (1, -1), (1, 0), (0, 1), (-1, 1), (-1, 0)),
            ];
            let mut best = cc;
            let mut best_g = gc;
            for (a1, a2, a3, b1, b2, b3) in dirs {
                let ga_min = g_at(x + a1.0, y + a1.1).min(g_at(x + a2.0, y + a2.1)).min(g_at(x + a3.0, y + a3.1));
                let gb_max = g_at(x + b1.0, y + b1.1).max(g_at(x + b2.0, y + b2.1)).max(g_at(x + b3.0, y + b3.1));
                if ga_min > gc && ga_min > gb_max && ga_min > best_g {
                    let avg = blend(
                        blend(sample(raw, w, h, x + a1.0, y + a1.1), sample(raw, w, h, x + a2.0, y + a2.1), 0.5),
                        sample(raw, w, h, x + a3.0, y + a3.1),
                        1.0 / 3.0,
                    );
                    best = blend(cc, avg, strength);
                    best_g = ga_min;
                }
                let gb_min = g_at(x + b1.0, y + b1.1).min(g_at(x + b2.0, y + b2.1)).min(g_at(x + b3.0, y + b3.1));
                let ga_max = g_at(x + a1.0, y + a1.1).max(g_at(x + a2.0, y + a2.1)).max(g_at(x + a3.0, y + a3.1));
                if gb_min > gc && gb_min > ga_max && gb_min > best_g {
                    let avg = blend(
                        blend(sample(raw, w, h, x + b1.0, y + b1.1), sample(raw, w, h, x + b2.0, y + b2.1), 0.5),
                        sample(raw, w, h, x + b3.0, y + b3.1),
                        1.0 / 3.0,
                    );
                    best = blend(cc, avg, strength);
                    best_g = gb_min;
                }
            }
            out.put_pixel(x as u32, y as u32, image::Rgba(to_u8(best)));
        }
    }
    out
}

/// Subtle edge-preserving unsharp mask with local neighborhood clamping (zero ringing halos).
pub(crate) fn adaptive_unsharp(img: &image::RgbaImage, amount: f32, threshold: f32) -> image::RgbaImage {
    let (w, h) = img.dimensions();
    let raw = img.as_raw();
    let mut out = img.clone();

    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let c = sample(raw, w, h, x, y);
            let n = sample(raw, w, h, x, y - 1);
            let s = sample(raw, w, h, x, y + 1);
            let l = sample(raw, w, h, x - 1, y);
            let r = sample(raw, w, h, x + 1, y);

            let mut px = [0u8; 4];
            for ch in 0..3 {
                let blur = (c[ch] * 4.0 + n[ch] + s[ch] + l[ch] + r[ch]) / 8.0;
                let diff = c[ch] - blur;
                let boosted = if diff.abs() > threshold {
                    let lo = c[ch].min(n[ch]).min(s[ch]).min(l[ch]).min(r[ch]);
                    let hi = c[ch].max(n[ch]).max(s[ch]).max(l[ch]).max(r[ch]);
                    (c[ch] + diff * amount).clamp(lo - 4.0, hi + 4.0)
                } else {
                    c[ch]
                };
                px[ch] = boosted.round().clamp(0.0, 255.0) as u8;
            }
            px[3] = c[3].round().clamp(0.0, 255.0) as u8;
            out.put_pixel(x as u32, y as u32, image::Rgba(px));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upscales_48x48_diagonal_icon_cleanly_to_256x256() {
        let side = 48u32;
        let mut rgba = vec![0u8; (side * side * 4) as usize];
        for y in 0..side {
            for x in 0..side {
                let i = ((y * side + x) * 4) as usize;
                let col = if x + y < side { [245, 248, 255, 255] } else { [24, 64, 148, 255] };
                rgba[i..i + 4].copy_from_slice(&col);
            }
        }
        let (up, w, h) = upscale_smdh_icon(&rgba, side).expect("upscale succeeds");
        assert_eq!((w, h), (UPSCALED_ICON_SIZE, UPSCALED_ICON_SIZE));
        assert_eq!(up.len(), (UPSCALED_ICON_SIZE * UPSCALED_ICON_SIZE * 4) as usize);
        // Top-left corner stays crisp bright ivory, bottom-right stays deep sky blue.
        assert!(up[0] > 235 && up[2] > 240);
        let br = ((255 * 256 + 255) * 4) as usize;
        assert!(up[br] < 40 && up[br + 2] > 130);
    }

    #[test]
    fn cached_rom_icon_roundtrips_on_disk() {
        let dir = std::env::temp_dir().join(format!(
            "zakuro_icon_cache_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let rgba = vec![120u8; (16 * 16 * 4) as usize];
        save_cached_rom_icon(&dir, &rgba, 16, 16);
        let (loaded, w, h) = load_cached_rom_icon(&dir).expect("cached icon reloads");
        assert_eq!((w, h), (16, 16));
        assert_eq!(loaded, rgba);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "requires local KIU ROM to render side-by-side upscale comparison"]
    fn render_real_smdh_upscale_comparison() {
        let rom_path = std::env::var("KIU_VERIFY_ROM").expect("set KIU_VERIFY_ROM");
        let out_path = std::env::var("KIU_ICON_COMPARE_OUT").expect("set KIU_ICON_COMPARE_OUT");
        let title = zakuro_fs::Title::load(Path::new(&rom_path)).expect("load ROM");
        let smdh = crate::library::Smdh::parse(title.exefs_file("icon").expect("SMDH icon")).expect("parse SMDH");
        let src = image::RgbaImage::from_raw(48, 48, smdh.icon.clone()).expect("48x48");
        let nearest = image::imageops::resize(&src, 256, 256, image::imageops::FilterType::Nearest);
        let bilinear = image::imageops::resize(&src, 256, 256, image::imageops::FilterType::Triangle);
        let (up_raw, w, h) = upscale_smdh_icon(&smdh.icon, 48).expect("upscale");
        let upscaled = image::RgbaImage::from_raw(w, h, up_raw).expect("256x256");

        let mut sheet = image::RgbaImage::from_pixel(256 * 3 + 64, 256 + 48, image::Rgba([22, 24, 32, 255]));
        image::imageops::overlay(&mut sheet, &nearest, 16, 24);
        image::imageops::overlay(&mut sheet, &bilinear, 256 + 32, 24);
        image::imageops::overlay(&mut sheet, &upscaled, 512 + 48, 24);
        sheet.save(&out_path).expect("save comparison PNG");
    }
}
