//! Customizable Battle HUD & Portrait configuration for Kid Icarus: Uprising.
//!
//! Backed by lock-free atomics so the frontend UI and the GPU rasterizer thread
//! can update and read layout settings without contention or frame stalls.

use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

/// Clamp bounds for [`HudConfig::portrait_scale`].
pub const PORTRAIT_SCALE_MIN: f32 = 0.50;
pub const PORTRAIT_SCALE_MAX: f32 = 1.40;

/// Clamp bounds for [`HudConfig::subtitle_scale`].
pub const SUBTITLE_SCALE_MIN: f32 = 0.50;
pub const SUBTITLE_SCALE_MAX: f32 = 1.75;

/// Clamp bounds for [`HudConfig::subtitle_offset`] in `400x240` top-screen coordinates
/// (`[dx, dy]`, where `+dx` shifts right and `+dy` shifts down from bottom-center).
pub const SUBTITLE_OFFSET_X_MIN: f32 = -150.0;
pub const SUBTITLE_OFFSET_X_MAX: f32 = 150.0;
pub const SUBTITLE_OFFSET_Y_MIN: f32 = -195.0;
pub const SUBTITLE_OFFSET_Y_MAX: f32 = 20.0;
pub const DEFAULT_SUBTITLE_OFFSET: [f32; 2] = [0.0, 0.0];

/// Canonical `5:3` width/height and bottom-edge baseline for KIU's 2-line bottom-center
/// battle dialogue subtitle strip in `400x240` top-screen coordinates.
pub const SUBTITLE_PREVIEW_BASE_W: f32 = 196.0;
pub const SUBTITLE_PREVIEW_BASE_H: f32 = 36.0;
pub const SUBTITLE_PREVIEW_BASE_BOTTOM: f32 = 226.0;

/// Clamp bounds for [`HudConfig::power_label_offset`] in `400x240` top-screen coordinates
/// (`[dx, dy]`, where `+dx` shifts right and `+dy` shifts down from bottom-center).
pub const POWER_LABEL_OFFSET_X_MIN: f32 = -160.0;
pub const POWER_LABEL_OFFSET_X_MAX: f32 = 160.0;
pub const POWER_LABEL_OFFSET_Y_MIN: f32 = -205.0;
pub const POWER_LABEL_OFFSET_Y_MAX: f32 = 10.0;
pub const DEFAULT_POWER_LABEL_OFFSET: [f32; 2] = [0.0, 0.0];

/// Canonical `5:3` width/height and bottom-edge baseline for KIU's scrolled power-name
/// label (`PowerLabelMode::Bottom`) in `400x240` top-screen coordinates.
pub const POWER_LABEL_PREVIEW_BASE_W: f32 = 136.0;
pub const POWER_LABEL_PREVIEW_BASE_H: f32 = 18.0;
pub const POWER_LABEL_PREVIEW_BASE_BOTTOM: f32 = 228.0;

/// Default RGB tint for dialogue subtitles and power-name labels (`[255, 255, 255]` = untouched default).
pub const DEFAULT_TEXT_COLOR: [u8; 3] = [255, 255, 255];

/// Clamp bounds for per-element battle HUD scales (`health_scale`, `score_scale`,
/// `counters_scale`, `powers_scale`, `buffs_scale`, `item_card_scale`).
pub const ELEMENT_SCALE_MIN: f32 = 0.50;
pub const ELEMENT_SCALE_MAX: f32 = 1.60;

/// Clamp bounds for [`HudConfig::hud_scale`].
pub const HUD_SCALE_MIN: f32 = 0.60;
pub const HUD_SCALE_MAX: f32 = 1.40;

/// Clamp bounds for [`HudConfig::hud_opacity`].
pub const HUD_OPACITY_MIN: f32 = 0.30;
pub const HUD_OPACITY_MAX: f32 = 1.00;

/// Clamp bounds for per-element mirrored island opacities (`counters_opacity`,
/// `powers_opacity`, `buffs_opacity`, `item_card_opacity`). Like per-element scales,
/// they multiply the global [`HudConfig::hud_opacity`].
pub const ELEMENT_OPACITY_MIN: f32 = 0.30;
pub const ELEMENT_OPACITY_MAX: f32 = 1.00;

/// Coordinate bounds for custom top-left island positions on the `400x240` top screen.
pub const HUD_POS_X_MIN: f32 = 0.0;
pub const HUD_POS_X_MAX: f32 = 400.0;
pub const HUD_POS_Y_MIN: f32 = 0.0;
pub const HUD_POS_Y_MAX: f32 = 240.0;

/// Default top-left coordinates (in `400x240` top-screen space) for each
/// mirrored Battle HUD island.
pub const DEFAULT_COUNTERS_POS: [f32; 2] = [232.0, 3.0];
pub const DEFAULT_POWERS_POS: [f32; 2] = [8.0, 36.0];
pub const DEFAULT_BUFFS_POS: [f32; 2] = [374.0, 40.0];
pub const DEFAULT_ITEM_CARD_POS: [f32; 2] = [269.0, 100.0];
pub const DEFAULT_ITEM_CARD_CONDENSED_POS: [f32; 2] = [360.0, 100.0];

/// Bottom-edge height (`y` in `400x240` top-screen coordinates at `1.0x` scale) of
/// Pit's native top-left Health bar and top-right Score badge. Both scale around
/// their top corner (`(0, 0)` / `(400, 0)`), so their scaled bottom is `BASE * eff_scale`.
pub const HEALTH_BASE_BOTTOM: f32 = 33.5;
pub const SCORE_BASE_BOTTOM: f32 = 35.0;

/// Canonical mirrored Battle HUD island specification: bottom-screen source rectangle
/// `[x0, y0, x1, y1]` (in `320x240` screen space, origin top-left), default top-screen
/// top-left `[to_x, to_y]` (in `400x240` space at `5:3`), and base scale factor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HudIslandSpec {
    pub from: [f32; 4],
    pub to: [f32; 2],
    pub scale: f32,
}

/// Identifies one of the four mirrored bottom-screen Battle HUD islands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HudIslandKind {
    Counters,
    Powers,
    Buffs,
    ItemCard,
}

/// Bottom-screen hit-detection box covering Air Battle Special Attack Orbs,
/// Ground Battle Power Selector Bar, AND the `AboveBar` power speech bubble.
pub const POWERS_DETECT_RECT: [f32; 4] = [0.0, 135.0, 215.0, 240.0];

/// Mirrored Counters island (Fiend's Cauldron Intensity + Hearts) beside SCORE.
pub const COUNTERS_ISLAND: HudIslandSpec = HudIslandSpec {
    from: [196.0, 0.0, 320.0, 52.0],
    to: DEFAULT_COUNTERS_POS,
    scale: 0.56,
};

/// Tight Air Battle Special Attack Orbs island (3 glowing orbs: `x=8..136, y=195..235`,
/// `128x40` bottom px -> `58.88x18.40` top px at `5:3`), zero dead top padding.
pub const AIR_ORBS_ISLAND: HudIslandSpec = HudIslandSpec {
    from: [8.0, 195.0, 136.0, 235.0],
    to: DEFAULT_POWERS_POS,
    scale: 0.46,
};

/// Tight Ground Battle 3-slot Power Selector Bar island when no speech bubble sits
/// above the bar (`PowerLabelMode::Bottom` or `Off`: `x=0..136, y=198..238`,
/// `136x40` bottom px -> `62.56x18.40` top px at `5:3`), zero dead top padding.
pub const POWERS_TRAY_ISLAND: HudIslandSpec = HudIslandSpec {
    from: [0.0, 198.0, 136.0, 238.0],
    to: DEFAULT_POWERS_POS,
    scale: 0.46,
};

/// Ground Battle Power Selector Bar + `AboveBar` speech bubble (`x=0..215, y=150..238`,
/// `215x88` bottom px -> `98.90x40.48` top px at `5:3`).
pub const POWERS_ABOVE_BAR_ISLAND: HudIslandSpec = HudIslandSpec {
    from: [0.0, 150.0, 215.0, 238.0],
    to: [8.0, 34.0],
    scale: 0.46,
};

/// Active buff / held-item status column tucked beneath SCORE along the right edge.
pub const BUFFS_ISLAND: HudIslandSpec = HudIslandSpec {
    from: [280.0, 52.0, 320.0, 160.0],
    to: DEFAULT_BUFFS_POS,
    scale: 0.50,
};

/// Battle item/weapon pickup toast card (`278x73` bottom px -> `~115x32` top px at 16:9,
/// tightly framing KIU's slim frosted 9-slice pickup bar `[23..301, 118..191]` without
/// empty vertical padding), docked below Buffs (`y=40..94`) and clear of portraits (`y=162..240`).
pub const ITEM_CARD_ISLAND: HudIslandSpec = HudIslandSpec {
    from: [23.0, 118.0, 301.0, 191.0],
    to: DEFAULT_ITEM_CARD_POS,
    scale: 0.44,
};

/// Compact icon-only pickup badge (`item_card_condensed == true`), docked cleanly
/// below Buffs along the right edge.
pub const ITEM_CARD_CONDENSED_ISLAND: HudIslandSpec = HudIslandSpec {
    from: [32.0, 117.0, 104.0, 189.0],
    to: DEFAULT_ITEM_CARD_CONDENSED_POS,
    scale: 0.44,
};

/// Selects the tight [`HudIslandSpec`] for `HudIslandKind::Powers` based on whether
/// the game is in Air Battle (Special Attack Orbs) or Ground Battle (Power Bar with
/// or without `AboveBar` speech bubble).
#[inline]
pub const fn powers_island_spec(air_mode: bool, label_mode: PowerLabelMode) -> HudIslandSpec {
    if air_mode {
        AIR_ORBS_ISLAND
    } else if matches!(label_mode, PowerLabelMode::AboveBar) {
        POWERS_ABOVE_BAR_ISLAND
    } else {
        POWERS_TRAY_ISLAND
    }
}

/// Returns the canonical [`HudIslandSpec`] for `kind` under `cfg`.
#[inline]
pub const fn island_spec(kind: HudIslandKind, cfg: &HudConfig) -> HudIslandSpec {
    match kind {
        HudIslandKind::Counters => COUNTERS_ISLAND,
        HudIslandKind::Powers => powers_island_spec(cfg.air_mode, cfg.power_label),
        HudIslandKind::Buffs => BUFFS_ISLAND,
        HudIslandKind::ItemCard => {
            if cfg.item_card_condensed {
                ITEM_CARD_CONDENSED_ISLAND
            } else {
                ITEM_CARD_ISLAND
            }
        }
    }
}

/// Shared widescreen-aware Battle HUD island placement solver used identically by
/// BOTH `zakuro-gpu::raster` (live in-game mirroring) and `zakuro::kiu_options`
/// (HUD Layout Designer preview), guaranteeing 1:1 position & scale parity across
/// every anchor (`Default`, corners, `Custom`), scale (`50%..160%`), and aspect ratio.
///
/// Returns `(resolved_scale, [to_x, to_y, width, height])` in `400x240` top-screen space.
#[allow(clippy::too_many_arguments)]
pub fn resolve_island_rect(
    kind: HudIslandKind,
    base: HudIslandSpec,
    anchor: HudAnchor,
    custom_pos: [f32; 2],
    eff_scale: f32,
    show_health: bool,
    health_eff_scale: f32,
    show_score: bool,
    score_eff_scale: f32,
    scale_x: f32,
) -> (f32, [f32; 4]) {
    let eff_scale = clamp_finite(eff_scale, 0.40, 2.0, 1.0);
    let health_s = clamp_finite(health_eff_scale, 0.40, 2.0, 1.0);
    let score_s = clamp_finite(score_eff_scale, 0.40, 2.0, 1.0);
    let scale_x = clamp_finite(scale_x, 0.4, 1.15, 1.0);

    let [x0, y0, x1, y1] = base.from;
    let (src_w, src_h) = ((x1 - x0).max(0.0), (y1 - y0).max(0.0));
    let base_w = src_w * base.scale;
    let scale = base.scale * eff_scale;
    let w_5x3 = src_w * scale;
    let (w, h) = (w_5x3 * scale_x, src_h * scale);

    let health_below_y = HEALTH_BASE_BOTTOM * health_s + 2.5;
    let score_below_y = SCORE_BASE_BOTTOM * score_s + 2.5;

    let [to_x, to_y] = match anchor {
        HudAnchor::Default => {
            let to_x = match kind {
                HudIslandKind::Counters | HudIslandKind::Buffs | HudIslandKind::ItemCard => {
                    let right_margin = (400.0 - (base.to[0] + base_w)) * scale_x;
                    (400.0 - right_margin) - w
                }
                HudIslandKind::Powers => base.to[0] * scale_x,
            };
            let to_y = match kind {
                HudIslandKind::Powers => {
                    if show_health {
                        // Preserve exact clearance beneath Pit's scaled Health bar (`36.0` at 1.0x
                        // for Air Orbs / Power Tray, `34.0` at 1.0x for AboveBar speech bubble).
                        let gap = (base.to[1] - HEALTH_BASE_BOTTOM).max(0.5);
                        HEALTH_BASE_BOTTOM * health_s + gap
                    } else {
                        8.0
                    }
                }
                HudIslandKind::Counters | HudIslandKind::Buffs | HudIslandKind::ItemCard => base.to[1],
            };
            [
                to_x.clamp(0.0, (400.0 - w).max(0.0)),
                to_y.clamp(0.0, (240.0 - h).max(0.0)),
            ]
        }
        HudAnchor::TopLeft | HudAnchor::TopRight | HudAnchor::BottomLeft | HudAnchor::BottomRight => {
            const MARGIN_X: f32 = 2.0;
            const MARGIN_Y: f32 = 2.0;
            let margin_x = MARGIN_X * scale_x;
            let (raw_x, raw_y) = match anchor {
                HudAnchor::TopLeft => (margin_x, if show_health { health_below_y } else { MARGIN_Y }),
                HudAnchor::TopRight => (400.0 - margin_x - w, if show_score { score_below_y } else { MARGIN_Y }),
                HudAnchor::BottomLeft => (margin_x, 240.0 - MARGIN_Y - h),
                HudAnchor::BottomRight => (400.0 - margin_x - w, 240.0 - MARGIN_Y - h),
                HudAnchor::Default | HudAnchor::Custom => unreachable!(),
            };
            [
                raw_x.clamp(0.0, (400.0 - w).max(0.0)),
                raw_y.clamp(0.0, (240.0 - h).max(0.0)),
            ]
        }
        HudAnchor::Custom => {
            let raw_x = if custom_pos[0].is_finite() { custom_pos[0] } else { base.to[0] };
            let raw_y = if custom_pos[1].is_finite() { custom_pos[1] } else { base.to[1] };
            let max_x_5x3 = (400.0 - w_5x3).max(0.0);
            let max_x = (400.0 - w).max(0.0);
            let clamped_x = if max_x_5x3 > 1e-4 && (scale_x - 1.0).abs() > 1e-4 {
                ((raw_x / max_x_5x3).clamp(0.0, 1.0)) * max_x
            } else {
                raw_x.clamp(0.0, max_x)
            };
            let clamped_y = raw_y.clamp(0.0, (240.0 - h).max(0.0));
            [clamped_x, clamped_y]
        }
    };

    (scale, [to_x, to_y, w, h])
}

/// Convenience wrapper resolving a mirrored island's `(resolved_scale, [x, y, w, h])`
/// directly from a [`HudConfig`] and horizontal aspect compensation `scale_x`.
pub fn resolve_island_for_config(kind: HudIslandKind, cfg: &HudConfig, scale_x: f32) -> (f32, [f32; 4]) {
    let base = island_spec(kind, cfg);
    let (anchor, custom_pos, elem_scale) = match kind {
        HudIslandKind::Counters => (cfg.counters_anchor, cfg.counters_pos, cfg.counters_scale),
        HudIslandKind::Powers => (cfg.powers_anchor, cfg.powers_pos, cfg.powers_scale),
        HudIslandKind::Buffs => (cfg.buffs_anchor, cfg.buffs_pos, cfg.buffs_scale),
        HudIslandKind::ItemCard => (cfg.item_card_anchor, cfg.item_card_pos, cfg.item_card_scale),
    };
    let eff_scale = (cfg.hud_scale * elem_scale).clamp(0.40, 2.0);
    let health_eff = (cfg.hud_scale * cfg.health_scale).clamp(0.40, 2.0);
    let score_eff = (cfg.hud_scale * cfg.score_scale).clamp(0.40, 2.0);
    resolve_island_rect(
        kind,
        base,
        anchor,
        custom_pos,
        eff_scale,
        cfg.show_health,
        health_eff,
        cfg.show_score,
        score_eff,
        scale_x,
    )
}

/// Converts a top-left `x` coordinate in aspect-compensated `400x240` screen space
/// (e.g. from the 16:9 HUD Designer canvas at `scale_x = 0.9375`) back into canonical
/// `5:3` `custom_pos[0]` space so [`resolve_island_rect`] reproduces `screen_x` exactly.
pub fn screen_x_to_custom_x(screen_x: f32, w_5x3: f32, scale_x: f32) -> f32 {
    let scale_x = clamp_finite(scale_x, 0.4, 1.15, 1.0);
    let w_5x3 = w_5x3.max(0.0);
    let w = w_5x3 * scale_x;
    let max_x_5x3 = (400.0 - w_5x3).max(0.0);
    let max_x = (400.0 - w).max(0.0);
    if max_x > 1e-4 && (scale_x - 1.0).abs() > 1e-4 {
        ((screen_x / max_x).clamp(0.0, 1.0)) * max_x_5x3
    } else {
        screen_x.clamp(0.0, max_x_5x3)
    }
}

/// Shared widescreen-aware 2-line battle dialogue subtitle strip placement solver for
/// `400x240` top-screen coordinates, preserving 1:1 glyph aspect ratio and clamping
/// cleanly inside `[8..392] x [4..236]`.
///
/// Returns `(effective_scale, [x, y, w, h])` in `400x240` top-screen space.
pub fn resolve_subtitle_rect(
    subtitle_scale: f32,
    subtitle_offset: [f32; 2],
    scale_x: f32,
) -> (f32, [f32; 4]) {
    let scale = clamp_finite(subtitle_scale, SUBTITLE_SCALE_MIN, SUBTITLE_SCALE_MAX, 1.0);
    let scale_x = clamp_finite(scale_x, 0.4, 1.30, 1.0);
    let offset = clamp_subtitle_offset(subtitle_offset);

    let desired_w = SUBTITLE_PREVIEW_BASE_W * scale * scale_x;
    const MAX_W: f32 = 384.0;
    let fit = if desired_w > MAX_W { MAX_W / desired_w } else { 1.0 };
    let eff_scale = scale * fit;
    let w = SUBTITLE_PREVIEW_BASE_W * eff_scale * scale_x;
    let h = SUBTITLE_PREVIEW_BASE_H * eff_scale;

    let min_cx = (8.0 + w * 0.5).min(200.0);
    let max_cx = (392.0 - w * 0.5).max(200.0);
    let cx = (200.0 + offset[0]).clamp(min_cx, max_cx);

    let min_bottom = (4.0 + h).min(236.0);
    let bottom = (SUBTITLE_PREVIEW_BASE_BOTTOM + offset[1]).clamp(min_bottom, 236.0);

    (eff_scale, [cx - w * 0.5, bottom - h, w, h])
}

/// Converts a dragged top-left subtitle box position `[x, y]` and size `[w, h]`
/// (in `400x240` top-screen coordinates) into a clamped `[dx, dy]` [`HudConfig::subtitle_offset`].
pub fn screen_pos_to_subtitle_offset(screen_pos: [f32; 2], size: [f32; 2]) -> [f32; 2] {
    let dx = (screen_pos[0] + size[0] * 0.5) - 200.0;
    let dy = (screen_pos[1] + size[1]) - SUBTITLE_PREVIEW_BASE_BOTTOM;
    clamp_subtitle_offset([dx, dy])
}

/// Shared widescreen-aware placement solver for KIU's scrolled power-name label
/// (`PowerLabelMode::Bottom`) in `400x240` top-screen coordinates.
///
/// Returns `(effective_scale, [x, y, w, h])` in `400x240` top-screen space.
pub fn resolve_power_label_rect(
    hud_scale: f32,
    powers_scale: f32,
    power_label_offset: [f32; 2],
    scale_x: f32,
) -> (f32, [f32; 4]) {
    let hs = clamp_finite(hud_scale, HUD_SCALE_MIN, HUD_SCALE_MAX, 1.0);
    let ps = clamp_finite(powers_scale, ELEMENT_SCALE_MIN, ELEMENT_SCALE_MAX, 1.0);
    let scale = (hs * ps).clamp(0.40, 2.0);
    let scale_x = clamp_finite(scale_x, 0.4, 1.30, 1.0);
    let offset = clamp_power_label_offset(power_label_offset);

    let desired_w = POWER_LABEL_PREVIEW_BASE_W * scale * scale_x;
    const MAX_W: f32 = 384.0;
    let fit = if desired_w > MAX_W { MAX_W / desired_w } else { 1.0 };
    let eff_scale = scale * fit;
    let w = POWER_LABEL_PREVIEW_BASE_W * eff_scale * scale_x;
    let h = POWER_LABEL_PREVIEW_BASE_H * eff_scale;

    let min_cx = (8.0 + w * 0.5).min(200.0);
    let max_cx = (392.0 - w * 0.5).max(200.0);
    let cx = (200.0 + offset[0]).clamp(min_cx, max_cx);

    let min_bottom = (4.0 + h).min(236.0);
    let bottom = (POWER_LABEL_PREVIEW_BASE_BOTTOM + offset[1]).clamp(min_bottom, 236.0);

    (eff_scale, [cx - w * 0.5, bottom - h, w, h])
}

/// Converts a dragged top-left power-name label position `[x, y]` and size `[w, h]`
/// (in `400x240` top-screen coordinates) into a clamped `[dx, dy]` [`HudConfig::power_label_offset`].
pub fn screen_pos_to_power_label_offset(screen_pos: [f32; 2], size: [f32; 2]) -> [f32; 2] {
    let dx = (screen_pos[0] + size[0] * 0.5) - 200.0;
    let dy = (screen_pos[1] + size[1]) - POWER_LABEL_PREVIEW_BASE_BOTTOM;
    clamp_power_label_offset([dx, dy])
}

/// Where the selected land-battle power's name is displayed on the top screen.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PowerLabelMode {
    /// Centered near the bottom of the top screen in crisp white shadowed text.
    #[default]
    Bottom = 0,
    /// Inside the speech bubble directly above the power selector bar.
    AboveBar = 1,
    /// Hidden (power icons only).
    Off = 2,
}

/// Screen anchor for a mirrored Battle HUD island on the 400x240 top screen.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HudAnchor {
    #[default]
    Default = 0,
    TopLeft = 1,
    TopRight = 2,
    BottomLeft = 3,
    BottomRight = 4,
    Custom = 5,
}

impl HudAnchor {
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::TopLeft,
            2 => Self::TopRight,
            3 => Self::BottomLeft,
            4 => Self::BottomRight,
            5 => Self::Custom,
            _ => Self::Default,
        }
    }
}

/// Live configuration for mirrored dialogue portraits, mirrored battle HUD
/// islands, and native top-screen battle HUD elements.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HudConfig {
    pub show_portraits: bool,
    pub show_subtitles: bool,
    pub show_counters: bool,
    pub show_powers: bool,
    pub show_buffs: bool,
    pub show_item_cards: bool,
    pub item_card_condensed: bool,
    pub show_health: bool,
    pub show_score: bool,
    pub air_mode: bool,
    pub power_label: PowerLabelMode,
    pub portrait_scale: f32,       // clamped 0.50..=1.40, default 1.0
    pub subtitle_scale: f32,       // clamped 0.50..=1.75, default 1.0
    pub subtitle_offset: [f32; 2], // clamped [-150..150, -195..20], default [0.0, 0.0]
    pub power_label_offset: [f32; 2], // clamped [-160..160, -205..10], default [0.0, 0.0]
    pub subtitle_color: [u8; 3],      // RGB text tint, default [255, 255, 255]
    pub power_label_color: [u8; 3],   // RGB text tint, default [255, 255, 255]
    pub hud_scale: f32,            // clamped 0.60..=1.40, default 1.0
    pub hud_opacity: f32,          // clamped 0.30..=1.00, default 1.0
    pub health_scale: f32,         // clamped 0.50..=1.60, default 1.0
    pub score_scale: f32,          // clamped 0.50..=1.60, default 1.0
    pub counters_scale: f32,       // clamped 0.50..=1.60, default 1.0
    pub powers_scale: f32,         // clamped 0.50..=1.60, default 1.0
    pub buffs_scale: f32,          // clamped 0.50..=1.60, default 1.0
    pub item_card_scale: f32,      // clamped 0.50..=1.60, default 1.0
    pub counters_opacity: f32,     // clamped 0.30..=1.00, default 1.0 (times hud_opacity)
    pub powers_opacity: f32,       // clamped 0.30..=1.00, default 1.0 (times hud_opacity)
    pub buffs_opacity: f32,        // clamped 0.30..=1.00, default 1.0 (times hud_opacity)
    pub item_card_opacity: f32,    // clamped 0.30..=1.00, default 1.0 (times hud_opacity)
    pub counters_anchor: HudAnchor,
    pub powers_anchor: HudAnchor,
    pub buffs_anchor: HudAnchor,
    pub item_card_anchor: HudAnchor,
    pub counters_pos: [f32; 2],
    pub powers_pos: [f32; 2],
    pub buffs_pos: [f32; 2],
    pub item_card_pos: [f32; 2],
}

impl Default for HudConfig {
    fn default() -> Self {
        Self {
            show_portraits: true,
            show_subtitles: true,
            show_counters: true,
            show_powers: true,
            show_buffs: true,
            show_item_cards: true,
            item_card_condensed: false,
            show_health: true,
            show_score: true,
            air_mode: false,
            power_label: PowerLabelMode::Bottom,
            portrait_scale: 1.0,
            subtitle_scale: 1.0,
            subtitle_offset: DEFAULT_SUBTITLE_OFFSET,
            power_label_offset: DEFAULT_POWER_LABEL_OFFSET,
            subtitle_color: DEFAULT_TEXT_COLOR,
            power_label_color: DEFAULT_TEXT_COLOR,
            hud_scale: 1.0,
            hud_opacity: 1.0,
            health_scale: 1.0,
            score_scale: 1.0,
            counters_scale: 1.0,
            powers_scale: 1.0,
            buffs_scale: 1.0,
            item_card_scale: 1.0,
            counters_opacity: 1.0,
            powers_opacity: 1.0,
            buffs_opacity: 1.0,
            item_card_opacity: 1.0,
            counters_anchor: HudAnchor::Default,
            powers_anchor: HudAnchor::Default,
            buffs_anchor: HudAnchor::Default,
            item_card_anchor: HudAnchor::Default,
            counters_pos: DEFAULT_COUNTERS_POS,
            powers_pos: DEFAULT_POWERS_POS,
            buffs_pos: DEFAULT_BUFFS_POS,
            item_card_pos: DEFAULT_ITEM_CARD_POS,
        }
    }
}

impl HudConfig {
    /// Final opacity of one mirrored island: the global `hud_opacity` times that
    /// island's own opacity, so Special Orbs / the Power bar and the Counters badge
    /// (Intensity + Hearts) can be faded independently.
    pub fn island_opacity(&self, kind: HudIslandKind) -> f32 {
        let global = clamp_finite(self.hud_opacity, HUD_OPACITY_MIN, HUD_OPACITY_MAX, 1.0);
        let elem = match kind {
            HudIslandKind::Counters => self.counters_opacity,
            HudIslandKind::Powers => self.powers_opacity,
            HudIslandKind::Buffs => self.buffs_opacity,
            HudIslandKind::ItemCard => self.item_card_opacity,
        };
        global * clamp_finite(elem, ELEMENT_OPACITY_MIN, ELEMENT_OPACITY_MAX, 1.0)
    }
}

// Bit layout of HUD_FLAGS:
//   bits  0..=6: show_portraits, show_counters, show_powers, show_buffs,
//                show_item_cards, show_health, show_score
//   bit   7:     item_card_condensed
//   bits  8..11: counters_anchor  (3 bits)
//   bits 12..15: powers_anchor    (3 bits)
//   bits 16..19: buffs_anchor     (3 bits)
//   bits 20..23: item_card_anchor (3 bits)
//   bit  24:     air_mode         (1 = Air Battle Special Orbs, 0 = Ground Battle Powers)
//   bit  25:     show_subtitles   (1 = show battle/dialogue subtitles, 0 = hide)
const DEFAULT_HUD_FLAGS: u32 = 0b0111_1111 | (1 << 25);

static HUD_FLAGS: AtomicU32 = AtomicU32::new(DEFAULT_HUD_FLAGS);
static HUD_PORTRAIT_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_SUBTITLE_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_SUBTITLE_OFFSET: [AtomicU32; 2] = [
    AtomicU32::new(DEFAULT_SUBTITLE_OFFSET[0].to_bits()),
    AtomicU32::new(DEFAULT_SUBTITLE_OFFSET[1].to_bits()),
];
static HUD_POWER_LABEL_OFFSET: [AtomicU32; 2] = [
    AtomicU32::new(DEFAULT_POWER_LABEL_OFFSET[0].to_bits()),
    AtomicU32::new(DEFAULT_POWER_LABEL_OFFSET[1].to_bits()),
];
static HUD_SUBTITLE_COLOR: AtomicU32 = AtomicU32::new(0x00FF_FFFF);
static HUD_POWER_LABEL_COLOR: AtomicU32 = AtomicU32::new(0x00FF_FFFF);
static HUD_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_OPACITY: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_HEALTH_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_SCORE_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_COUNTERS_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_POWERS_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_BUFFS_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_ITEM_CARD_SCALE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_COUNTERS_OPACITY: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_POWERS_OPACITY: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_BUFFS_OPACITY: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_ITEM_CARD_OPACITY: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static HUD_COUNTERS_POS: [AtomicU32; 2] = [
    AtomicU32::new(DEFAULT_COUNTERS_POS[0].to_bits()),
    AtomicU32::new(DEFAULT_COUNTERS_POS[1].to_bits()),
];
static HUD_POWERS_POS: [AtomicU32; 2] = [
    AtomicU32::new(DEFAULT_POWERS_POS[0].to_bits()),
    AtomicU32::new(DEFAULT_POWERS_POS[1].to_bits()),
];
static HUD_BUFFS_POS: [AtomicU32; 2] = [
    AtomicU32::new(DEFAULT_BUFFS_POS[0].to_bits()),
    AtomicU32::new(DEFAULT_BUFFS_POS[1].to_bits()),
];
static HUD_ITEM_CARD_POS: [AtomicU32; 2] = [
    AtomicU32::new(DEFAULT_ITEM_CARD_POS[0].to_bits()),
    AtomicU32::new(DEFAULT_ITEM_CARD_POS[1].to_bits()),
];
static POWER_LABEL_MODE: AtomicU8 = AtomicU8::new(255);
static HUD_CONFIG_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Monotonic counter incremented whenever [`set_hud_config`] or
/// [`set_power_label_mode`] updates HUD settings, allowing hot-path readers
/// to cache [`hud_config`] with a single atomic load.
#[inline]
pub fn hud_config_generation() -> u64 {
    HUD_CONFIG_GENERATION.load(Ordering::Acquire)
}

#[inline]
fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

#[inline]
fn clamp_pos(pos: [f32; 2], fallback: [f32; 2]) -> [f32; 2] {
    [
        clamp_finite(pos[0], HUD_POS_X_MIN, HUD_POS_X_MAX, fallback[0]),
        clamp_finite(pos[1], HUD_POS_Y_MIN, HUD_POS_Y_MAX, fallback[1]),
    ]
}

#[inline]
pub fn clamp_subtitle_offset(offset: [f32; 2]) -> [f32; 2] {
    [
        clamp_finite(offset[0], SUBTITLE_OFFSET_X_MIN, SUBTITLE_OFFSET_X_MAX, DEFAULT_SUBTITLE_OFFSET[0]),
        clamp_finite(offset[1], SUBTITLE_OFFSET_Y_MIN, SUBTITLE_OFFSET_Y_MAX, DEFAULT_SUBTITLE_OFFSET[1]),
    ]
}

#[inline]
pub fn clamp_power_label_offset(offset: [f32; 2]) -> [f32; 2] {
    [
        clamp_finite(
            offset[0],
            POWER_LABEL_OFFSET_X_MIN,
            POWER_LABEL_OFFSET_X_MAX,
            DEFAULT_POWER_LABEL_OFFSET[0],
        ),
        clamp_finite(
            offset[1],
            POWER_LABEL_OFFSET_Y_MIN,
            POWER_LABEL_OFFSET_Y_MAX,
            DEFAULT_POWER_LABEL_OFFSET[1],
        ),
    ]
}

#[inline]
fn store_power_label_offset(dst: &[AtomicU32; 2], offset: [f32; 2]) {
    let clamped = clamp_power_label_offset(offset);
    dst[0].store(clamped[0].to_bits(), Ordering::Relaxed);
    dst[1].store(clamped[1].to_bits(), Ordering::Relaxed);
}

#[inline]
fn load_power_label_offset(src: &[AtomicU32; 2]) -> [f32; 2] {
    clamp_power_label_offset([
        f32::from_bits(src[0].load(Ordering::Relaxed)),
        f32::from_bits(src[1].load(Ordering::Relaxed)),
    ])
}

#[inline]
fn pack_rgb(rgb: [u8; 3]) -> u32 {
    (rgb[0] as u32) | ((rgb[1] as u32) << 8) | ((rgb[2] as u32) << 16)
}

#[inline]
fn unpack_rgb(packed: u32) -> [u8; 3] {
    [(packed & 0xFF) as u8, ((packed >> 8) & 0xFF) as u8, ((packed >> 16) & 0xFF) as u8]
}

#[inline]
fn store_subtitle_offset(dst: &[AtomicU32; 2], offset: [f32; 2]) {
    let clamped = clamp_subtitle_offset(offset);
    dst[0].store(clamped[0].to_bits(), Ordering::Relaxed);
    dst[1].store(clamped[1].to_bits(), Ordering::Relaxed);
}

#[inline]
fn load_subtitle_offset(src: &[AtomicU32; 2]) -> [f32; 2] {
    clamp_subtitle_offset([
        f32::from_bits(src[0].load(Ordering::Relaxed)),
        f32::from_bits(src[1].load(Ordering::Relaxed)),
    ])
}

#[inline]
fn store_pos(dst: &[AtomicU32; 2], pos: [f32; 2], fallback: [f32; 2]) {
    let clamped = clamp_pos(pos, fallback);
    dst[0].store(clamped[0].to_bits(), Ordering::Relaxed);
    dst[1].store(clamped[1].to_bits(), Ordering::Relaxed);
}

#[inline]
fn load_pos(src: &[AtomicU32; 2], fallback: [f32; 2]) -> [f32; 2] {
    clamp_pos(
        [
            f32::from_bits(src[0].load(Ordering::Relaxed)),
            f32::from_bits(src[1].load(Ordering::Relaxed)),
        ],
        fallback,
    )
}

/// Updates the active power label placement mode, keeping [`hud_config`] in sync.
pub fn set_power_label_mode(mode: PowerLabelMode) {
    POWER_LABEL_MODE.store(mode as u8, Ordering::Relaxed);
    HUD_CONFIG_GENERATION.fetch_add(1, Ordering::Release);
}

/// Reads the active power label placement mode (honoring `ZAKURO_POWER_LABEL`
/// until explicitly overridden via [`set_power_label_mode`] or [`set_hud_config`]).
pub fn power_label_mode() -> PowerLabelMode {
    match POWER_LABEL_MODE.load(Ordering::Relaxed) {
        0 => PowerLabelMode::Bottom,
        1 => PowerLabelMode::AboveBar,
        2 => PowerLabelMode::Off,
        _ => {
            static ENV_DEFAULT: OnceLock<PowerLabelMode> = OnceLock::new();
            *ENV_DEFAULT.get_or_init(|| {
                match std::env::var("ZAKURO_POWER_LABEL").ok().as_deref().map(str::trim) {
                    Some("bar" | "above" | "above_bar") => PowerLabelMode::AboveBar,
                    Some("off" | "0" | "none") => PowerLabelMode::Off,
                    _ => PowerLabelMode::Bottom,
                }
            })
        }
    }
}

/// Stores the active Battle HUD & Portrait configuration atomically, clamping
/// float fields into their valid ranges and syncing [`power_label_mode`].
pub fn set_hud_config(cfg: HudConfig) {
    let flags = (cfg.show_portraits as u32)
        | ((cfg.show_counters as u32) << 1)
        | ((cfg.show_powers as u32) << 2)
        | ((cfg.show_buffs as u32) << 3)
        | ((cfg.show_item_cards as u32) << 4)
        | ((cfg.show_health as u32) << 5)
        | ((cfg.show_score as u32) << 6)
        | ((cfg.item_card_condensed as u32) << 7)
        | (((cfg.counters_anchor as u32) & 0x7) << 8)
        | (((cfg.powers_anchor as u32) & 0x7) << 12)
        | (((cfg.buffs_anchor as u32) & 0x7) << 16)
        | (((cfg.item_card_anchor as u32) & 0x7) << 20)
        | ((cfg.air_mode as u32) << 24)
        | ((cfg.show_subtitles as u32) << 25);
    let portrait_scale = clamp_finite(cfg.portrait_scale, PORTRAIT_SCALE_MIN, PORTRAIT_SCALE_MAX, 1.0);
    let subtitle_scale = clamp_finite(cfg.subtitle_scale, SUBTITLE_SCALE_MIN, SUBTITLE_SCALE_MAX, 1.0);
    let hud_scale = clamp_finite(cfg.hud_scale, HUD_SCALE_MIN, HUD_SCALE_MAX, 1.0);
    let hud_opacity = clamp_finite(cfg.hud_opacity, HUD_OPACITY_MIN, HUD_OPACITY_MAX, 1.0);
    let health_scale = clamp_finite(cfg.health_scale, ELEMENT_SCALE_MIN, ELEMENT_SCALE_MAX, 1.0);
    let score_scale = clamp_finite(cfg.score_scale, ELEMENT_SCALE_MIN, ELEMENT_SCALE_MAX, 1.0);
    let counters_scale = clamp_finite(cfg.counters_scale, ELEMENT_SCALE_MIN, ELEMENT_SCALE_MAX, 1.0);
    let powers_scale = clamp_finite(cfg.powers_scale, ELEMENT_SCALE_MIN, ELEMENT_SCALE_MAX, 1.0);
    let buffs_scale = clamp_finite(cfg.buffs_scale, ELEMENT_SCALE_MIN, ELEMENT_SCALE_MAX, 1.0);
    let item_card_scale = clamp_finite(cfg.item_card_scale, ELEMENT_SCALE_MIN, ELEMENT_SCALE_MAX, 1.0);
    let elem_opacity = |v: f32| clamp_finite(v, ELEMENT_OPACITY_MIN, ELEMENT_OPACITY_MAX, 1.0);
    HUD_PORTRAIT_SCALE.store(portrait_scale.to_bits(), Ordering::Relaxed);
    HUD_SUBTITLE_SCALE.store(subtitle_scale.to_bits(), Ordering::Relaxed);
    store_subtitle_offset(&HUD_SUBTITLE_OFFSET, cfg.subtitle_offset);
    store_power_label_offset(&HUD_POWER_LABEL_OFFSET, cfg.power_label_offset);
    HUD_SUBTITLE_COLOR.store(pack_rgb(cfg.subtitle_color), Ordering::Relaxed);
    HUD_POWER_LABEL_COLOR.store(pack_rgb(cfg.power_label_color), Ordering::Relaxed);
    HUD_SCALE.store(hud_scale.to_bits(), Ordering::Relaxed);
    HUD_OPACITY.store(hud_opacity.to_bits(), Ordering::Relaxed);
    HUD_HEALTH_SCALE.store(health_scale.to_bits(), Ordering::Relaxed);
    HUD_SCORE_SCALE.store(score_scale.to_bits(), Ordering::Relaxed);
    HUD_COUNTERS_SCALE.store(counters_scale.to_bits(), Ordering::Relaxed);
    HUD_POWERS_SCALE.store(powers_scale.to_bits(), Ordering::Relaxed);
    HUD_BUFFS_SCALE.store(buffs_scale.to_bits(), Ordering::Relaxed);
    HUD_ITEM_CARD_SCALE.store(item_card_scale.to_bits(), Ordering::Relaxed);
    HUD_COUNTERS_OPACITY.store(elem_opacity(cfg.counters_opacity).to_bits(), Ordering::Relaxed);
    HUD_POWERS_OPACITY.store(elem_opacity(cfg.powers_opacity).to_bits(), Ordering::Relaxed);
    HUD_BUFFS_OPACITY.store(elem_opacity(cfg.buffs_opacity).to_bits(), Ordering::Relaxed);
    HUD_ITEM_CARD_OPACITY.store(elem_opacity(cfg.item_card_opacity).to_bits(), Ordering::Relaxed);
    store_pos(&HUD_COUNTERS_POS, cfg.counters_pos, DEFAULT_COUNTERS_POS);
    store_pos(&HUD_POWERS_POS, cfg.powers_pos, DEFAULT_POWERS_POS);
    store_pos(&HUD_BUFFS_POS, cfg.buffs_pos, DEFAULT_BUFFS_POS);
    store_pos(&HUD_ITEM_CARD_POS, cfg.item_card_pos, DEFAULT_ITEM_CARD_POS);
    HUD_FLAGS.store(flags, Ordering::Release);
    set_power_label_mode(cfg.power_label);
}

/// Reads the current Battle HUD & Portrait configuration atomically.
pub fn hud_config() -> HudConfig {
    let flags = HUD_FLAGS.load(Ordering::Acquire);
    let portrait_scale = clamp_finite(
        f32::from_bits(HUD_PORTRAIT_SCALE.load(Ordering::Relaxed)),
        PORTRAIT_SCALE_MIN,
        PORTRAIT_SCALE_MAX,
        1.0,
    );
    let subtitle_scale = clamp_finite(
        f32::from_bits(HUD_SUBTITLE_SCALE.load(Ordering::Relaxed)),
        SUBTITLE_SCALE_MIN,
        SUBTITLE_SCALE_MAX,
        1.0,
    );
    let hud_scale = clamp_finite(
        f32::from_bits(HUD_SCALE.load(Ordering::Relaxed)),
        HUD_SCALE_MIN,
        HUD_SCALE_MAX,
        1.0,
    );
    let hud_opacity = clamp_finite(
        f32::from_bits(HUD_OPACITY.load(Ordering::Relaxed)),
        HUD_OPACITY_MIN,
        HUD_OPACITY_MAX,
        1.0,
    );
    let load_elem_scale = |atom: &AtomicU32| {
        clamp_finite(
            f32::from_bits(atom.load(Ordering::Relaxed)),
            ELEMENT_SCALE_MIN,
            ELEMENT_SCALE_MAX,
            1.0,
        )
    };
    let load_elem_opacity = |atom: &AtomicU32| {
        clamp_finite(
            f32::from_bits(atom.load(Ordering::Relaxed)),
            ELEMENT_OPACITY_MIN,
            ELEMENT_OPACITY_MAX,
            1.0,
        )
    };
    HudConfig {
        show_portraits: (flags & (1 << 0)) != 0,
        show_subtitles: (flags & (1 << 25)) != 0,
        show_counters: (flags & (1 << 1)) != 0,
        show_powers: (flags & (1 << 2)) != 0,
        show_buffs: (flags & (1 << 3)) != 0,
        show_item_cards: (flags & (1 << 4)) != 0,
        item_card_condensed: (flags & (1 << 7)) != 0,
        show_health: (flags & (1 << 5)) != 0,
        show_score: (flags & (1 << 6)) != 0,
        air_mode: (flags & (1 << 24)) != 0,
        power_label: power_label_mode(),
        portrait_scale,
        subtitle_scale,
        subtitle_offset: load_subtitle_offset(&HUD_SUBTITLE_OFFSET),
        power_label_offset: load_power_label_offset(&HUD_POWER_LABEL_OFFSET),
        subtitle_color: unpack_rgb(HUD_SUBTITLE_COLOR.load(Ordering::Relaxed)),
        power_label_color: unpack_rgb(HUD_POWER_LABEL_COLOR.load(Ordering::Relaxed)),
        hud_scale,
        hud_opacity,
        health_scale: load_elem_scale(&HUD_HEALTH_SCALE),
        score_scale: load_elem_scale(&HUD_SCORE_SCALE),
        counters_scale: load_elem_scale(&HUD_COUNTERS_SCALE),
        powers_scale: load_elem_scale(&HUD_POWERS_SCALE),
        buffs_scale: load_elem_scale(&HUD_BUFFS_SCALE),
        item_card_scale: load_elem_scale(&HUD_ITEM_CARD_SCALE),
        counters_opacity: load_elem_opacity(&HUD_COUNTERS_OPACITY),
        powers_opacity: load_elem_opacity(&HUD_POWERS_OPACITY),
        buffs_opacity: load_elem_opacity(&HUD_BUFFS_OPACITY),
        item_card_opacity: load_elem_opacity(&HUD_ITEM_CARD_OPACITY),
        counters_anchor: HudAnchor::from_u8(((flags >> 8) & 0x7) as u8),
        powers_anchor: HudAnchor::from_u8(((flags >> 12) & 0x7) as u8),
        buffs_anchor: HudAnchor::from_u8(((flags >> 16) & 0x7) as u8),
        item_card_anchor: HudAnchor::from_u8(((flags >> 20) & 0x7) as u8),
        counters_pos: load_pos(&HUD_COUNTERS_POS, DEFAULT_COUNTERS_POS),
        powers_pos: load_pos(&HUD_POWERS_POS, DEFAULT_POWERS_POS),
        buffs_pos: load_pos(&HUD_BUFFS_POS, DEFAULT_BUFFS_POS),
        item_card_pos: load_pos(&HUD_ITEM_CARD_POS, DEFAULT_ITEM_CARD_POS),
    }
}

/// Identifies a real in-game Battle HUD or Portrait asset snapshot captured
/// passively during gameplay for copyright-safe local preview caching.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HudPreviewKind {
    Backdrop = 0,      // 400x240 RGBA8 top-screen battle frame
    Health = 1,        // Top-left native health bar crop (RGBA8)
    Score = 2,         // Top-right native score crop (RGBA8)
    Counters = 3,      // Transparent RGBA8 battle counters island
    Powers = 4,        // Transparent RGBA8 power bar / air orbs island
    Buffs = 5,         // Transparent RGBA8 active buff icons island
    ItemCard = 6,      // Transparent RGBA8 item pickup card island
    PortraitLeft = 7,  // Transparent RGBA8 left dialogue portrait
    PortraitRight = 8, // Transparent RGBA8 right dialogue portrait
}

impl HudPreviewKind {
    /// Bit flag corresponding to this element in the capture mask.
    #[inline]
    pub const fn bit(self) -> u16 {
        1u16 << (self as u8)
    }

    /// Capture bitmask requesting all nine [`HudPreviewKind`] variants.
    pub const ALL_MASK: u16 = (1u16 << 9) - 1;
}

/// Tightly-packed top-down RGBA8 image captured from live in-game HUD draws.
#[derive(Clone, Debug)]
pub struct HudPreviewCapture {
    pub kind: HudPreviewKind,
    pub width: u32,
    pub height: u32,
    /// Tightly-packed RGBA8 pixels (`width * height * 4` bytes, top-down).
    pub rgba: Vec<u8>,
}

static HUD_PREVIEW_CAPTURE_MASK: AtomicU16 = AtomicU16::new(0);
static HUD_PREVIEW_CAPTURES: Mutex<Vec<HudPreviewCapture>> = Mutex::new(Vec::new());

/// Enable/disable passive one-shot capture of missing HUD preview sprites during battle.
///
/// Each bit `1u16 << (kind as u8)` requests at most one capture of `kind`, which
/// automatically clears that bit atomically as soon as a valid non-empty image is
/// captured.
pub fn set_hud_preview_capture_mask(mask: u16) {
    HUD_PREVIEW_CAPTURE_MASK.store(mask & HudPreviewKind::ALL_MASK, Ordering::Release);
}

/// Reads the current pending HUD preview capture bitmask.
#[inline]
pub fn hud_preview_capture_mask() -> u16 {
    HUD_PREVIEW_CAPTURE_MASK.load(Ordering::Acquire)
}

/// Drain any newly captured HUD preview RGBA images (called from PC frontend once per frame).
pub fn take_hud_preview_captures() -> Vec<HudPreviewCapture> {
    let mut queue = HUD_PREVIEW_CAPTURES.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *queue)
}

/// Atomically clears `capture.kind`'s bit and enqueues `capture` if it was still requested.
pub(crate) fn push_hud_preview_capture(capture: HudPreviewCapture) -> bool {
    if capture.width == 0 || capture.height == 0 {
        return false;
    }
    let expected_len = match (capture.width as usize)
        .checked_mul(capture.height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
    {
        Some(len) if len == capture.rgba.len() => len,
        _ => return false,
    };
    debug_assert_eq!(expected_len, capture.rgba.len());
    let bit = capture.kind.bit();
    if (HUD_PREVIEW_CAPTURE_MASK.fetch_and(!bit, Ordering::AcqRel) & bit) != 0 {
        let mut queue = HUD_PREVIEW_CAPTURES.lock().unwrap_or_else(|e| e.into_inner());
        queue.retain(|existing| existing.kind != capture.kind);
        queue.push(capture);
        true
    } else {
        false
    }
}

/// Returns whether an upright RGBA8 top-screen frame has enough visible luminance
/// to be a real battle frame rather than a black fade/transition frame.
pub(crate) fn is_non_black_frame(rgba: &[u8], width: u32, height: u32) -> bool {
    let total = (width as usize).saturating_mul(height as usize);
    if total == 0 || rgba.len() < total * 4 {
        return false;
    }
    let min_bright = (total / 20).max(1);
    let mut bright = 0usize;
    for px in rgba[..total * 4].chunks_exact(4) {
        if px[0].max(px[1]).max(px[2]) >= 16 {
            bright += 1;
            if bright >= min_bright {
                return true;
            }
        }
    }
    false
}

/// Captures a `400x240` RGBA8 battle [`HudPreviewKind::Backdrop`] from an upright
/// top-screen RGBA8 image (of any positive resolution, e.g. `400x240` or scaled
/// `400*S x 240*S` from Vulkan `upright_picture`).
///
/// Returns `true` if `Backdrop` was requested, the image was non-black, and the
/// capture was queued (atomically clearing `HudPreviewKind::Backdrop.bit()`).
/// Black or fade-out frames are rejected without clearing the capture bit so a
/// later visible frame can be captured.
pub fn capture_top_screen_preview(rgba: &[u8], width: u32, height: u32) -> bool {
    if (hud_preview_capture_mask() & HudPreviewKind::Backdrop.bit()) == 0 {
        return false;
    }
    if width == 0 || height == 0 {
        return false;
    }
    let Some(needed) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return false;
    };
    if rgba.len() < needed {
        return false;
    }

    const DST_W: u32 = 400;
    const DST_H: u32 = 240;
    let mut out = vec![0u8; (DST_W * DST_H * 4) as usize];
    if width == DST_W && height == DST_H {
        out.copy_from_slice(&rgba[..needed]);
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
    } else {
        let src_w = width as usize;
        let src_h = height as usize;
        for dy in 0..DST_H as usize {
            let y0 = dy * src_h / DST_H as usize;
            let y1 = (((dy + 1) * src_h).div_ceil(DST_H as usize)).max(y0 + 1).min(src_h);
            for dx in 0..DST_W as usize {
                let x0 = dx * src_w / DST_W as usize;
                let x1 = (((dx + 1) * src_w).div_ceil(DST_W as usize)).max(x0 + 1).min(src_w);
                let mut sum = [0u32; 3];
                let mut count = 0u32;
                for sy in y0..y1 {
                    let row_base = sy * src_w * 4;
                    for sx in x0..x1 {
                        let off = row_base + sx * 4;
                        sum[0] += rgba[off] as u32;
                        sum[1] += rgba[off + 1] as u32;
                        sum[2] += rgba[off + 2] as u32;
                        count += 1;
                    }
                }
                let dst = (dy * DST_W as usize + dx) * 4;
                if count > 0 {
                    out[dst] = ((sum[0] + count / 2) / count) as u8;
                    out[dst + 1] = ((sum[1] + count / 2) / count) as u8;
                    out[dst + 2] = ((sum[2] + count / 2) / count) as u8;
                }
                out[dst + 3] = 255;
            }
        }
    }

    if !is_non_black_frame(&out, DST_W, DST_H) {
        return false;
    }

    push_hud_preview_capture(HudPreviewCapture {
        kind: HudPreviewKind::Backdrop,
        width: DST_W,
        height: DST_H,
        rgba: out,
    })
}

#[cfg(test)]
pub(crate) struct HudTestGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl HudTestGuard {
    pub(crate) fn lock() -> Self {
        static MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let lock = MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        reset_hud_test_globals();
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for HudTestGuard {
    fn drop(&mut self) {
        reset_hud_test_globals();
    }
}

/// Puts every process-wide HUD knob a test may change back to its default, so a
/// test that sets a 16:9 aspect or a larger HUD scale can't move the elements
/// another test measures.
#[cfg(test)]
fn reset_hud_test_globals() {
    set_hud_config(HudConfig::default());
    set_hud_preview_capture_mask(0);
    let _ = take_hud_preview_captures();
    crate::set_top_aspect(crate::CONSOLE_ASPECT);
    crate::set_hud_scale(1.0);
    crate::set_reticle_scale(1.0);
    crate::set_dual_screen_active(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_config_atomic_roundtrip_and_clamping() {
        let _guard = HudTestGuard::lock();

        // Default config sanity
        assert_eq!(hud_config(), HudConfig::default());
        assert_eq!(HudAnchor::from_u8(5), HudAnchor::Custom);
        assert_eq!(HudAnchor::Custom as u8, 5);

        // Full custom config roundtrip (including HudAnchor::Custom, custom coordinates, subtitles, and per-element scales)
        let custom = HudConfig {
            show_portraits: false,
            show_subtitles: false,
            show_counters: false,
            show_powers: true,
            show_buffs: false,
            show_item_cards: true,
            item_card_condensed: true,
            show_health: false,
            show_score: true,
            air_mode: true,
            power_label: PowerLabelMode::AboveBar,
            portrait_scale: 1.25,
            subtitle_scale: 1.45,
            subtitle_offset: [-24.5, -36.0],
            power_label_offset: [22.0, -48.0],
            subtitle_color: [255, 224, 102],
            power_label_color: [135, 232, 255],
            hud_scale: 0.85,
            hud_opacity: 0.65,
            health_scale: 1.35,
            score_scale: 0.75,
            counters_scale: 1.15,
            powers_scale: 1.50,
            buffs_scale: 0.65,
            item_card_scale: 1.20,
            counters_opacity: 0.45,
            powers_opacity: 0.95,
            buffs_opacity: 0.60,
            item_card_opacity: 0.80,
            counters_anchor: HudAnchor::Custom,
            powers_anchor: HudAnchor::BottomRight,
            buffs_anchor: HudAnchor::Custom,
            item_card_anchor: HudAnchor::TopRight,
            counters_pos: [120.5, 42.25],
            powers_pos: [18.0, 150.0],
            buffs_pos: [330.0, 95.5],
            item_card_pos: [210.0, 110.0],
        };
        set_hud_config(custom);
        assert_eq!(hud_config(), custom);
        assert_eq!(power_label_mode(), PowerLabelMode::AboveBar);

        // Out-of-bounds low clamping
        set_hud_config(HudConfig {
            portrait_scale: 0.05,
            subtitle_scale: 0.05,
            subtitle_offset: [-999.0, -999.0],
            hud_scale: -2.0,
            hud_opacity: 0.0,
            health_scale: 0.01,
            score_scale: -1.0,
            counters_scale: 0.10,
            powers_scale: 0.0,
            buffs_scale: -0.5,
            item_card_scale: 0.25,
            counters_opacity: 0.0,
            powers_opacity: -1.0,
            buffs_opacity: 0.10,
            item_card_opacity: 0.29,
            counters_pos: [-50.0, -10.0],
            powers_pos: [-1.0, -999.0],
            ..custom
        });
        let clamped_low = hud_config();
        assert_eq!(clamped_low.portrait_scale, PORTRAIT_SCALE_MIN);
        assert_eq!(clamped_low.subtitle_scale, SUBTITLE_SCALE_MIN);
        assert_eq!(clamped_low.subtitle_offset, [SUBTITLE_OFFSET_X_MIN, SUBTITLE_OFFSET_Y_MIN]);
        assert_eq!(clamped_low.hud_scale, HUD_SCALE_MIN);
        assert_eq!(clamped_low.hud_opacity, HUD_OPACITY_MIN);
        assert_eq!(clamped_low.health_scale, ELEMENT_SCALE_MIN);
        assert_eq!(clamped_low.score_scale, ELEMENT_SCALE_MIN);
        assert_eq!(clamped_low.counters_scale, ELEMENT_SCALE_MIN);
        assert_eq!(clamped_low.powers_scale, ELEMENT_SCALE_MIN);
        assert_eq!(clamped_low.buffs_scale, ELEMENT_SCALE_MIN);
        assert_eq!(clamped_low.item_card_scale, ELEMENT_SCALE_MIN);
        assert_eq!(clamped_low.counters_opacity, ELEMENT_OPACITY_MIN);
        assert_eq!(clamped_low.powers_opacity, ELEMENT_OPACITY_MIN);
        assert_eq!(clamped_low.buffs_opacity, ELEMENT_OPACITY_MIN);
        assert_eq!(clamped_low.item_card_opacity, ELEMENT_OPACITY_MIN);
        assert_eq!(clamped_low.counters_pos, [HUD_POS_X_MIN, HUD_POS_Y_MIN]);
        assert_eq!(clamped_low.powers_pos, [HUD_POS_X_MIN, HUD_POS_Y_MIN]);

        // Out-of-bounds high clamping
        set_hud_config(HudConfig {
            portrait_scale: 5.0,
            subtitle_scale: 9.0,
            subtitle_offset: [999.0, 999.0],
            hud_scale: 99.0,
            hud_opacity: 2.5,
            health_scale: 3.0,
            score_scale: 4.5,
            counters_scale: 2.2,
            powers_scale: 9.0,
            buffs_scale: 1.9,
            item_card_scale: 10.0,
            counters_opacity: 1.5,
            powers_opacity: 7.0,
            buffs_opacity: 1.01,
            item_card_opacity: 3.0,
            buffs_pos: [900.0, 500.0],
            item_card_pos: [401.0, 241.0],
            ..custom
        });
        let clamped_high = hud_config();
        assert_eq!(clamped_high.portrait_scale, PORTRAIT_SCALE_MAX);
        assert_eq!(clamped_high.subtitle_scale, SUBTITLE_SCALE_MAX);
        assert_eq!(clamped_high.subtitle_offset, [SUBTITLE_OFFSET_X_MAX, SUBTITLE_OFFSET_Y_MAX]);
        assert_eq!(clamped_high.hud_scale, HUD_SCALE_MAX);
        assert_eq!(clamped_high.hud_opacity, HUD_OPACITY_MAX);
        assert_eq!(clamped_high.health_scale, ELEMENT_SCALE_MAX);
        assert_eq!(clamped_high.score_scale, ELEMENT_SCALE_MAX);
        assert_eq!(clamped_high.counters_scale, ELEMENT_SCALE_MAX);
        assert_eq!(clamped_high.powers_scale, ELEMENT_SCALE_MAX);
        assert_eq!(clamped_high.buffs_scale, ELEMENT_SCALE_MAX);
        assert_eq!(clamped_high.item_card_scale, ELEMENT_SCALE_MAX);
        assert_eq!(clamped_high.counters_opacity, ELEMENT_OPACITY_MAX);
        assert_eq!(clamped_high.powers_opacity, ELEMENT_OPACITY_MAX);
        assert_eq!(clamped_high.buffs_opacity, ELEMENT_OPACITY_MAX);
        assert_eq!(clamped_high.item_card_opacity, ELEMENT_OPACITY_MAX);
        assert_eq!(clamped_high.buffs_pos, [HUD_POS_X_MAX, HUD_POS_Y_MAX]);
        assert_eq!(clamped_high.item_card_pos, [HUD_POS_X_MAX, HUD_POS_Y_MAX]);

        // Non-finite values fall back to defaults
        set_hud_config(HudConfig {
            portrait_scale: f32::NAN,
            subtitle_scale: f32::INFINITY,
            subtitle_offset: [f32::NAN, f32::NEG_INFINITY],
            hud_scale: f32::INFINITY,
            hud_opacity: f32::NEG_INFINITY,
            health_scale: f32::NAN,
            score_scale: f32::INFINITY,
            counters_scale: f32::NEG_INFINITY,
            powers_scale: f32::NAN,
            buffs_scale: f32::INFINITY,
            item_card_scale: f32::NEG_INFINITY,
            counters_opacity: f32::NAN,
            powers_opacity: f32::INFINITY,
            buffs_opacity: f32::NEG_INFINITY,
            item_card_opacity: f32::NAN,
            counters_pos: [f32::NAN, f32::INFINITY],
            powers_pos: [f32::NEG_INFINITY, f32::NAN],
            buffs_pos: [f32::INFINITY, 50.0],
            item_card_pos: [100.0, f32::NAN],
            ..custom
        });
        let finite = hud_config();
        assert_eq!(finite.portrait_scale, 1.0);
        assert_eq!(finite.subtitle_scale, 1.0);
        assert_eq!(finite.subtitle_offset, DEFAULT_SUBTITLE_OFFSET);
        assert_eq!(finite.hud_scale, 1.0);
        assert_eq!(finite.hud_opacity, 1.0);
        assert_eq!(finite.health_scale, 1.0);
        assert_eq!(finite.score_scale, 1.0);
        assert_eq!(finite.counters_scale, 1.0);
        assert_eq!(finite.powers_scale, 1.0);
        assert_eq!(finite.buffs_scale, 1.0);
        assert_eq!(finite.item_card_scale, 1.0);
        assert_eq!(finite.counters_opacity, 1.0);
        assert_eq!(finite.powers_opacity, 1.0);
        assert_eq!(finite.buffs_opacity, 1.0);
        assert_eq!(finite.item_card_opacity, 1.0);
        assert_eq!(finite.counters_pos, DEFAULT_COUNTERS_POS);
        assert_eq!(finite.powers_pos, DEFAULT_POWERS_POS);
        assert_eq!(finite.buffs_pos, [DEFAULT_BUFFS_POS[0], 50.0]);
        assert_eq!(finite.item_card_pos, [100.0, DEFAULT_ITEM_CARD_POS[1]]);
    }

    #[test]
    fn island_opacity_is_global_times_element() {
        let cfg = HudConfig {
            hud_opacity: 0.80,
            counters_opacity: 0.50,
            powers_opacity: 1.0,
            ..HudConfig::default()
        };
        // Orbs / Power bar and the Counters badge fade independently.
        assert!((cfg.island_opacity(HudIslandKind::Powers) - 0.80).abs() < 1e-6);
        assert!((cfg.island_opacity(HudIslandKind::Counters) - 0.40).abs() < 1e-6);
        assert!((cfg.island_opacity(HudIslandKind::Buffs) - 0.80).abs() < 1e-6);
        assert!((cfg.island_opacity(HudIslandKind::ItemCard) - 0.80).abs() < 1e-6);
        // Default element opacity leaves every island at exactly the global opacity.
        let legacy = HudConfig { hud_opacity: 0.65, ..HudConfig::default() };
        for kind in [HudIslandKind::Counters, HudIslandKind::Powers, HudIslandKind::Buffs, HudIslandKind::ItemCard] {
            assert_eq!(legacy.island_opacity(kind), 0.65);
        }
    }

    #[test]
    fn power_label_mode_stays_in_sync_both_ways() {
        let _guard = HudTestGuard::lock();

        // Updating via legacy set_power_label_mode reflects in hud_config()
        set_power_label_mode(PowerLabelMode::Off);
        assert_eq!(power_label_mode(), PowerLabelMode::Off);
        assert_eq!(hud_config().power_label, PowerLabelMode::Off);

        set_power_label_mode(PowerLabelMode::AboveBar);
        assert_eq!(power_label_mode(), PowerLabelMode::AboveBar);
        assert_eq!(hud_config().power_label, PowerLabelMode::AboveBar);

        // Updating via set_hud_config reflects in power_label_mode()
        set_hud_config(HudConfig {
            power_label: PowerLabelMode::Bottom,
            show_portraits: false,
            ..HudConfig::default()
        });
        assert_eq!(power_label_mode(), PowerLabelMode::Bottom);
        assert_eq!(hud_config().power_label, PowerLabelMode::Bottom);
        assert!(!hud_config().show_portraits);

        // Legacy set_power_label_mode preserves all other HudConfig fields
        set_power_label_mode(PowerLabelMode::Off);
        let cfg = hud_config();
        assert_eq!(cfg.power_label, PowerLabelMode::Off);
        assert!(!cfg.show_portraits);
    }

    #[test]
    fn hud_preview_capture_mask_bit_clearing_and_drain() {
        let _guard = HudTestGuard::lock();

        let mask = HudPreviewKind::Counters.bit() | HudPreviewKind::PortraitLeft.bit();
        set_hud_preview_capture_mask(mask);
        assert_eq!(hud_preview_capture_mask(), mask);

        // Unrequested kind is ignored and does not enqueue
        assert!(!push_hud_preview_capture(HudPreviewCapture {
            kind: HudPreviewKind::Buffs,
            width: 2,
            height: 2,
            rgba: vec![255; 16],
        }));
        assert!(take_hud_preview_captures().is_empty());
        assert_eq!(hud_preview_capture_mask(), mask);

        // Requested kind pushes once and clears its bit atomically
        assert!(push_hud_preview_capture(HudPreviewCapture {
            kind: HudPreviewKind::Counters,
            width: 4,
            height: 2,
            rgba: vec![200; 32],
        }));
        assert_eq!(hud_preview_capture_mask(), HudPreviewKind::PortraitLeft.bit());

        // Second capture of same kind is a no-op (one-shot)
        assert!(!push_hud_preview_capture(HudPreviewCapture {
            kind: HudPreviewKind::Counters,
            width: 4,
            height: 2,
            rgba: vec![100; 32],
        }));

        // Push second requested kind
        assert!(push_hud_preview_capture(HudPreviewCapture {
            kind: HudPreviewKind::PortraitLeft,
            width: 3,
            height: 3,
            rgba: vec![180; 36],
        }));
        assert_eq!(hud_preview_capture_mask(), 0);

        let drained = take_hud_preview_captures();
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].kind, HudPreviewKind::Counters);
        assert_eq!((drained[0].width, drained[0].height), (4, 2));
        assert_eq!(drained[1].kind, HudPreviewKind::PortraitLeft);
        assert_eq!((drained[1].width, drained[1].height), (3, 3));

        // Subsequent drain is empty
        assert!(take_hud_preview_captures().is_empty());
    }

    #[test]
    fn capture_top_screen_preview_downscales_and_rejects_black_frames() {
        let _guard = HudTestGuard::lock();

        set_hud_preview_capture_mask(HudPreviewKind::Backdrop.bit());

        // All-black frame must be rejected without clearing the Backdrop bit
        let black = vec![0u8; 400 * 240 * 4];
        assert!(!capture_top_screen_preview(&black, 400, 240));
        assert_eq!(hud_preview_capture_mask(), HudPreviewKind::Backdrop.bit());
        assert!(take_hud_preview_captures().is_empty());

        // Scaled 2x (800x480) visible frame downscales cleanly to 400x240 opaque RGBA8
        let mut frame_2x = vec![0u8; 800 * 480 * 4];
        for px in frame_2x.chunks_exact_mut(4) {
            px[0] = 64;
            px[1] = 128;
            px[2] = 220;
            px[3] = 120; // should be normalized to 255 opaque
        }
        assert!(capture_top_screen_preview(&frame_2x, 800, 480));
        assert_eq!(hud_preview_capture_mask(), 0);

        // Second call is ignored because Backdrop bit was cleared
        assert!(!capture_top_screen_preview(&frame_2x, 800, 480));

        let captures = take_hud_preview_captures();
        assert_eq!(captures.len(), 1);
        assert_eq!(captures[0].kind, HudPreviewKind::Backdrop);
        assert_eq!((captures[0].width, captures[0].height), (400, 240));
        assert_eq!(captures[0].rgba.len(), 400 * 240 * 4);
        assert_eq!(&captures[0].rgba[0..4], &[64, 128, 220, 255]);
    }

    #[test]
    fn resolve_subtitle_rect_scales_and_roundtrips_offset() {
        let sx = 15.0 / 16.0;
        let (eff1, r1) = resolve_subtitle_rect(1.0, [0.0, 0.0], sx);
        assert!((eff1 - 1.0).abs() < 1e-6);
        assert!((r1[0] + r1[2] * 0.5 - 200.0).abs() < 1e-4, "centered horizontally");
        assert!((r1[1] + r1[3] - SUBTITLE_PREVIEW_BASE_BOTTOM).abs() < 1e-4, "bottom anchored");

        let (eff15, r15) = resolve_subtitle_rect(1.5, [0.0, 0.0], sx);
        assert!((eff15 - 1.5).abs() < 1e-6);
        assert!((r15[2] / r1[2] - 1.5).abs() < 1e-4, "width scales by 1.5x");
        assert!((r15[3] / r1[3] - 1.5).abs() < 1e-4, "height scales by 1.5x (1:1 aspect)");
        assert!((r15[1] + r15[3] - SUBTITLE_PREVIEW_BASE_BOTTOM).abs() < 1e-4, "bottom stays anchored");

        let offset = [28.0, -42.0];
        let (_, r_off) = resolve_subtitle_rect(1.25, offset, sx);
        let recovered = screen_pos_to_subtitle_offset([r_off[0], r_off[1]], [r_off[2], r_off[3]]);
        assert!((recovered[0] - offset[0]).abs() < 1e-3);
        assert!((recovered[1] - offset[1]).abs() < 1e-3);
    }

    #[test]
    fn resolve_power_label_rect_and_atomic_text_colors_roundtrip() {
        let _guard = HudTestGuard::lock();
        let sx = 15.0 / 16.0;
        let (eff0, r0) = resolve_power_label_rect(1.0, 1.0, [0.0, 0.0], sx);
        assert!((eff0 - 1.0).abs() < 1e-6);
        assert!((r0[0] + r0[2] * 0.5 - 200.0).abs() < 1e-4, "centered horizontally");
        assert!((r0[1] + r0[3] - POWER_LABEL_PREVIEW_BASE_BOTTOM).abs() < 1e-4, "bottom anchored");

        let offset = [-42.0, -55.0];
        let (_, r_off) = resolve_power_label_rect(1.0, 1.0, offset, sx);
        let recovered = screen_pos_to_power_label_offset([r_off[0], r_off[1]], [r_off[2], r_off[3]]);
        assert!((recovered[0] - offset[0]).abs() < 1e-3);
        assert!((recovered[1] - offset[1]).abs() < 1e-3);

        let mut cfg = HudConfig::default();
        cfg.power_label_offset = [32.0, -48.0];
        cfg.subtitle_color = [255, 224, 102];
        cfg.power_label_color = [135, 232, 255];
        set_hud_config(cfg);
        let got = hud_config();
        assert_eq!(got.power_label_offset, [32.0, -48.0]);
        assert_eq!(got.subtitle_color, [255, 224, 102]);
        assert_eq!(got.power_label_color, [135, 232, 255]);

        // Extreme / NaN offsets clamp safely.
        cfg.power_label_offset = [f32::NAN, -999.0];
        set_hud_config(cfg);
        let clamped = hud_config();
        assert_eq!(clamped.power_label_offset, [0.0, POWER_LABEL_OFFSET_Y_MIN]);
    }
}
