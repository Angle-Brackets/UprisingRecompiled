//! Persistent disk cache & lazy `egui` texture store for real captured
//! Kid Icarus: Uprising battle HUD & portrait preview sprites.
//!
//! Captured sprites are stored as lossless PNGs under
//! `<data_dir>/cache/hud_preview/<name>.png`, loaded into CPU RGBA buffers on
//! startup, and uploaded lazily to `egui::TextureHandle` (`TextureOptions::LINEAR`)
//! whenever the HUD customization preview or expanded interactive editor draws.

use std::path::{Path, PathBuf};

/// The 10 real in-game HUD preview assets (9 GPU-capturable + official ROM Air Orbs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreviewAssetKind {
    Backdrop,
    Health,
    Score,
    Counters,
    Powers,
    Buffs,
    ItemCard,
    PortraitLeft,
    PortraitRight,
    AirOrbs,
}

impl PreviewAssetKind {
    pub const COUNT: usize = 10;

    pub const ALL: [PreviewAssetKind; Self::COUNT] = [
        PreviewAssetKind::Backdrop,
        PreviewAssetKind::Health,
        PreviewAssetKind::Score,
        PreviewAssetKind::Counters,
        PreviewAssetKind::Powers,
        PreviewAssetKind::Buffs,
        PreviewAssetKind::ItemCard,
        PreviewAssetKind::PortraitLeft,
        PreviewAssetKind::PortraitRight,
        PreviewAssetKind::AirOrbs,
    ];

    /// Bitmask with all 10 preview asset bits set (`0x03FF`).
    #[allow(dead_code)]
    pub const ALL_MASK: u16 = (1u16 << Self::COUNT) - 1;

    pub const fn index(self) -> usize {
        match self {
            PreviewAssetKind::Backdrop => 0,
            PreviewAssetKind::Health => 1,
            PreviewAssetKind::Score => 2,
            PreviewAssetKind::Counters => 3,
            PreviewAssetKind::Powers => 4,
            PreviewAssetKind::Buffs => 5,
            PreviewAssetKind::ItemCard => 6,
            PreviewAssetKind::PortraitLeft => 7,
            PreviewAssetKind::PortraitRight => 8,
            PreviewAssetKind::AirOrbs => 9,
        }
    }

    pub const fn from_gpu(kind: zakuro_gpu::HudPreviewKind) -> Self {
        match kind {
            zakuro_gpu::HudPreviewKind::Backdrop => PreviewAssetKind::Backdrop,
            zakuro_gpu::HudPreviewKind::Health => PreviewAssetKind::Health,
            zakuro_gpu::HudPreviewKind::Score => PreviewAssetKind::Score,
            zakuro_gpu::HudPreviewKind::Counters => PreviewAssetKind::Counters,
            zakuro_gpu::HudPreviewKind::Powers => PreviewAssetKind::Powers,
            zakuro_gpu::HudPreviewKind::Buffs => PreviewAssetKind::Buffs,
            zakuro_gpu::HudPreviewKind::ItemCard => PreviewAssetKind::ItemCard,
            zakuro_gpu::HudPreviewKind::PortraitLeft => PreviewAssetKind::PortraitLeft,
            zakuro_gpu::HudPreviewKind::PortraitRight => PreviewAssetKind::PortraitRight,
        }
    }

    pub const fn bit(self) -> u16 {
        1u16 << (self.index() as u16)
    }

    pub const fn file_stem(self) -> &'static str {
        match self {
            PreviewAssetKind::Backdrop => "backdrop",
            PreviewAssetKind::Health => "health",
            PreviewAssetKind::Score => "score",
            PreviewAssetKind::Counters => "counters",
            PreviewAssetKind::Powers => "powers",
            PreviewAssetKind::Buffs => "buffs",
            PreviewAssetKind::ItemCard => "item_card",
            PreviewAssetKind::PortraitLeft => "portrait_left",
            PreviewAssetKind::PortraitRight => "portrait_right",
            PreviewAssetKind::AirOrbs => "air_orbs",
        }
    }

    pub const fn filename(self) -> &'static str {
        match self {
            PreviewAssetKind::Backdrop => "backdrop.png",
            PreviewAssetKind::Health => "health.png",
            PreviewAssetKind::Score => "score.png",
            PreviewAssetKind::Counters => "counters.png",
            PreviewAssetKind::Powers => "powers.png",
            PreviewAssetKind::Buffs => "buffs.png",
            PreviewAssetKind::ItemCard => "item_card.png",
            PreviewAssetKind::PortraitLeft => "portrait_left.png",
            PreviewAssetKind::PortraitRight => "portrait_right.png",
            PreviewAssetKind::AirOrbs => "air_orbs.png",
        }
    }
}

/// Returns the on-disk cache directory `<data_dir>/cache/hud_preview`.
pub fn cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("cache").join("hud_preview")
}

struct CachedRgba {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

#[derive(Default)]
struct AssetSlot {
    pixels: Option<CachedRgba>,
    texture: Option<egui::TextureHandle>,
    dirty: bool,
}

/// Minimum cropped dimensions for a cached PNG to count as a complete battle HUD
/// sprite (automatically purges stale Practice Range battery-only `score.png` or
/// Hearts-only `counters.png` from earlier builds).
fn meets_min_dimensions(kind: PreviewAssetKind, width: u32, height: u32) -> bool {
    match kind {
        PreviewAssetKind::Backdrop => width >= 200 && height >= 120,
        PreviewAssetKind::Health => width >= 160 && height >= 22,
        PreviewAssetKind::Score => width >= 110 && height >= 24,
        PreviewAssetKind::Counters => width >= 96 && height >= 38,
        PreviewAssetKind::Powers => width >= 56 && height >= 24,
        PreviewAssetKind::AirOrbs => width >= 64 && height >= 24,
        PreviewAssetKind::Buffs => width >= 14 && height >= 14,
        PreviewAssetKind::ItemCard => width >= 110 && height >= 40,
        PreviewAssetKind::PortraitLeft | PreviewAssetKind::PortraitRight => width >= 64 && height >= 64,
    }
}

/// CPU-cached + lazily uploaded GPU textures for the 9 canonical KIU battle HUD preview assets.
#[derive(Default)]
pub struct HudPreviewCache {
    slots: [AssetSlot; PreviewAssetKind::COUNT],
    rom_extracted: bool,
}

impl HudPreviewCache {
    /// Loads any previously cached PNG sprites from `<data_dir>/cache/hud_preview/`.
    pub fn load_from_data_dir(data_dir: Option<&Path>) -> Self {
        match data_dir {
            Some(dir) => Self::load_from_cache_dir(&cache_dir(dir)),
            None => Self::default(),
        }
    }

    /// Loads any previously cached PNG sprites directly from `dir`.
    pub fn load_from_cache_dir(dir: &Path) -> Self {
        let mut cache = Self::default();
        cache.reload_from_cache_dir(dir);
        cache
    }

    /// Reloads all cached PNG sprites from `dir`, marking existing `egui` textures dirty
    /// so freshly ROM-extracted official sprites appear on the next preview frame.
    pub fn reload_from_cache_dir(&mut self, dir: &Path) {
        if !dir.is_dir() {
            return;
        }
        let stamped = crate::hud_rom_assets::is_cache_populated(dir);
        for kind in PreviewAssetKind::ALL {
            let path = dir.join(kind.filename());
            if !path.is_file() {
                continue;
            }
            match image::open(&path) {
                Ok(img) => {
                    let rgba = img.to_rgba8();
                    let (width, height) = rgba.dimensions();
                    if meets_min_dimensions(kind, width, height) {
                        let slot = &mut self.slots[kind.index()];
                        slot.pixels = Some(CachedRgba {
                            width,
                            height,
                            rgba: rgba.into_raw(),
                        });
                        slot.dirty = true;
                    } else if !stamped {
                        // Purge undersized/Practice-Range partial captures from legacy caches.
                        let _ = std::fs::remove_file(&path);
                    }
                }
                Err(error) => {
                    log::warn!("hud_preview: skipping unreadable cache {}: {error}", path.display());
                }
            }
        }
        self.rom_extracted = stamped && self.cached_count() == PreviewAssetKind::COUNT;
    }

    /// Whether the currently loaded cache was deterministically extracted from the user's ROM.
    pub fn is_rom_extracted(&self) -> bool {
        self.rom_extracted
    }

    /// Bitmask of [`PreviewAssetKind`] sprites that are not yet cached.
    pub fn missing_mask(&self) -> u16 {
        let mut mask = 0u16;
        for kind in PreviewAssetKind::ALL {
            if !self.has(kind) {
                mask |= kind.bit();
            }
        }
        mask
    }

    /// Whether a real captured asset is cached for `kind`.
    pub fn has(&self, kind: PreviewAssetKind) -> bool {
        let slot = &self.slots[kind.index()];
        slot.pixels.is_some() || slot.texture.is_some()
    }

    /// Number of real game assets currently cached (`0..=9`).
    pub fn cached_count(&self) -> usize {
        PreviewAssetKind::ALL.iter().filter(|&&k| self.has(k)).count()
    }

    /// Whether at least one real game asset is cached.
    pub fn has_any_real_assets(&self) -> bool {
        self.cached_count() > 0
    }

    /// Ingests a freshly captured RGBA8 sprite from `zakuro-gpu`, persists it to
    /// `<cache_dir>/<name>.png` when `cache_dir` is `Some`, and marks it for lazy
    /// `egui` texture upload on the next preview frame.
    pub fn ingest_rgba(
        &mut self,
        kind: PreviewAssetKind,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        cache_dir: Option<&Path>,
    ) {
        let expected_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4));
        if width == 0 || height == 0 || expected_len != Some(rgba.len()) {
            log::warn!(
                "hud_preview: ignoring invalid {:?} capture ({width}x{height}, {} bytes)",
                kind,
                rgba.len()
            );
            return;
        }

        if let Some(dir) = cache_dir {
            if let Err(error) = save_png_atomic(dir, kind, width, height, &rgba) {
                log::warn!(
                    "hud_preview: could not persist {:?} to {}: {error}",
                    kind,
                    dir.display()
                );
            }
        }

        let slot = &mut self.slots[kind.index()];
        slot.pixels = Some(CachedRgba { width, height, rgba });
        slot.dirty = true;
    }

    /// Lazily uploads (or refreshes) the `egui` texture for `kind` using linear filtering
    /// and returns a handle if a real captured asset is available.
    pub fn texture(&mut self, ctx: &egui::Context, kind: PreviewAssetKind) -> Option<&egui::TextureHandle> {
        let slot = &mut self.slots[kind.index()];
        if slot.dirty {
            if let Some(pixels) = &slot.pixels {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [pixels.width as usize, pixels.height as usize],
                    &pixels.rgba,
                );
                match &mut slot.texture {
                    Some(handle) => handle.set(image, egui::TextureOptions::LINEAR),
                    None => {
                        let name = format!("hud_preview_{}", kind.file_stem());
                        slot.texture = Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR));
                    }
                }
            }
            slot.dirty = false;
        }
        slot.texture.as_ref()
    }
}

fn save_png_atomic(dir: &Path, kind: PreviewAssetKind, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let img = image::RgbaImage::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| "invalid RGBA buffer dimensions".to_owned())?;
    let final_path = dir.join(kind.filename());
    let tmp_path = dir.join(format!("{}.png.tmp", kind.file_stem()));
    img.save_with_format(&tmp_path, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        e.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("zakuro_hud_preview_{name}_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_mask_tracks_all_nine_kinds() {
        let mut cache = HudPreviewCache::default();
        assert_eq!(cache.missing_mask(), PreviewAssetKind::ALL_MASK);
        assert_eq!(cache.cached_count(), 0);
        assert!(!cache.has_any_real_assets());

        for (i, kind) in PreviewAssetKind::ALL.iter().copied().enumerate() {
            let rgba = vec![200u8, 120, 60, 255, 10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255];
            cache.ingest_rgba(kind, 2, 2, rgba, None);
            assert!(cache.has(kind));
            assert_eq!(cache.missing_mask() & kind.bit(), 0);
            assert_eq!(cache.cached_count(), i + 1);
            assert!(cache.has_any_real_assets());
        }
        assert_eq!(cache.missing_mask(), 0);
    }

    #[test]
    fn ingest_persists_png_and_reloads_from_disk() {
        let dir = temp_dir("roundtrip");
        let cache_path = cache_dir(&dir);

        let rgba = vec![200u8; 100 * 44 * 4];
        let mut writer = HudPreviewCache::default();
        writer.ingest_rgba(PreviewAssetKind::Counters, 100, 44, rgba, Some(&cache_path));
        // Also persist an undersized Practice-Range battery-only Score sprite to verify auto-purge.
        writer.ingest_rgba(PreviewAssetKind::Score, 34, 24, vec![255u8; 34 * 24 * 4], Some(&cache_path));
        assert!(cache_path.join("counters.png").is_file());
        assert!(cache_path.join("score.png").is_file());

        let mut reader = HudPreviewCache::load_from_data_dir(Some(&dir));
        assert!(reader.has(PreviewAssetKind::Counters));
        assert!(!reader.has(PreviewAssetKind::Score), "undersized Practice-Range score.png must be purged");
        assert!(!cache_path.join("score.png").exists());
        assert_eq!(reader.cached_count(), 1);
        assert_eq!(reader.missing_mask(), PreviewAssetKind::ALL_MASK & !PreviewAssetKind::Counters.bit());

        let ctx = egui::Context::default();
        let tex = reader.texture(&ctx, PreviewAssetKind::Counters).expect("texture uploaded");
        assert_eq!(tex.size(), [100, 44]);
        assert!(reader.texture(&ctx, PreviewAssetKind::Backdrop).is_none());

        // Re-ingesting a larger capture refreshes the existing TextureHandle cleanly.
        let bigger = vec![128u8; 112 * 48 * 4];
        reader.ingest_rgba(PreviewAssetKind::Counters, 112, 48, bigger, Some(&cache_path));
        let refreshed = reader.texture(&ctx, PreviewAssetKind::Counters).expect("texture refreshed");
        assert_eq!(refreshed.size(), [112, 48]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_captures_are_safely_ignored() {
        let mut cache = HudPreviewCache::default();
        cache.ingest_rgba(PreviewAssetKind::Health, 0, 10, vec![], None);
        cache.ingest_rgba(PreviewAssetKind::Health, 4, 4, vec![0u8; 10], None);
        assert!(!cache.has(PreviewAssetKind::Health));
        assert_eq!(cache.missing_mask(), PreviewAssetKind::ALL_MASK);
    }
}
