//! Android multi-touch battle overlay: independent pointer-ID virtual left stick,
//! right-thumb Fire+Aim ring (or dedicated Fire pill + pure-aim drag zone), and
//! translucent battle action pills with display-cutout safe-area insets.
//!
//! Designed specifically for Kid Icarus: Uprising (`GAME_ON_FOOT`, `GAME_FLYING`,
//! `GAME_VEHICLE`): automatically hides in non-battle menus (so single-touch acts as a
//! direct 3DS bottom-screen stylus) and in `TouchOverlayMode::Auto` whenever a physical
//! controller is active.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use winit::event::{Touch, TouchPhase};
use zakuro_core::services::hid::{InputState, PadState};

use crate::input::{
    AimContribution, GAME_FLYING, GAME_ON_FOOT, GAME_VEHICLE, MOUSE_AIM, MOUSE_AIM_RECENTER,
    MOUSE_LOOK, MOUSE_LOOK_FREE, MOUSE_LOOK_RECENTER,
};
use crate::settings::{Settings, TouchOverlayMode};

const LEFT_ZONE_SPLIT: f32 = 0.45;
const SPRINT_RADIAL_THRESHOLD: f32 = 0.92;
const AIM_DRAG_SLOP_PT: f32 = 5.0;
const TAP_MAX_TRAVEL_PT: f32 = 10.0;
const TAP_MAX_DURATION: Duration = Duration::from_millis(240);
const TAP_PULSE_FRAMES: u8 = 3;
const POWER_PULSE_GAP_FRAMES: u8 = 2;
/// Generous thumb hit padding around the live Powers tablet / Air Special Orbs HUD rect (pt).
const POWERS_HUD_SLOP_PT: f32 = 14.0;
/// Horizontal drag distance (pt) across the Ground Powers tablet per D-Pad scroll notch.
const POWERS_SWIPE_STEP_PT: f32 = 16.0;
/// Logical touch-point to KIU 320x240 bottom-screen delta conversion at default 0.3 aim speed.
/// Calibrated so a natural thumb drag produces smooth, controlled reticle & camera motion instead
/// of whipping across the entire screen on tiny movements.
const BASE_AIM_PX_PER_PT: f32 = 0.48;

/// User-customizable touch overlay ergonomics & display-cutout safe-area configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchLayoutConfig {
    /// Display cutout / rounded-corner safe-area insets `[left, top, right, bottom]` in logical points.
    pub safe_insets: [f32; 4],
    /// Global control scale multiplier (`0.65..=1.50`).
    pub scale: f32,
    /// Global overlay opacity multiplier (`0.20..=1.00`).
    pub opacity: f32,
    /// Mirrors stick/aim zones and left/right pills for left-handed play.
    pub left_handed: bool,
    /// Replaces the Fire+Aim ring with a dedicated Fire pill + separate pure-aim drag zone.
    pub separate_fire: bool,
    /// Shows a dedicated on-foot Sprint / Dodge pill.
    pub show_sprint_pill: bool,
    /// Shows an optional on-foot Free Camera toggle pill (`MOUSE_LOOK_FREE`).
    pub show_free_cam_pill: bool,
    /// Live screen-space rectangle `[x0, y0, x1, y1]` (in logical points) of the mirrored
    /// Ground Powers tablet or Air Special Attack Orbs HUD element when visible.
    /// When `Some`, tapping directly on the HUD element activates the selected Power / Special
    /// Attack (`PadState::DOWN`), swiping horizontally on Ground Powers scrolls Left/Right, and
    /// the redundant bottom-center `< Pwr | Use | Pwr >` strip hides automatically.
    /// When `None` (e.g. user hid the Powers / Special Orbs HUD element), fallback pills appear.
    pub powers_hud_rect: Option<[f32; 4]>,
}

impl Default for TouchLayoutConfig {
    fn default() -> Self {
        Self {
            safe_insets: [0.0; 4],
            scale: 1.0,
            opacity: 0.75,
            left_handed: false,
            separate_fire: false,
            show_sprint_pill: true,
            show_free_cam_pill: false,
            powers_hud_rect: None,
        }
    }
}

impl TouchLayoutConfig {
    /// Clamps numeric fields into safe ergonomic bounds so invalid inputs never break geometry.
    pub fn sanitized(mut self) -> Self {
        for inset in &mut self.safe_insets {
            *inset = if inset.is_finite() { inset.max(0.0) } else { 0.0 };
        }
        self.scale = if self.scale.is_finite() {
            self.scale.clamp(Settings::TOUCH_SCALE_MIN, Settings::TOUCH_SCALE_MAX)
        } else {
            1.0
        };
        self.opacity = if self.opacity.is_finite() {
            self.opacity.clamp(Settings::TOUCH_OPACITY_MIN, Settings::TOUCH_OPACITY_MAX)
        } else {
            0.75
        };
        self.powers_hud_rect = self.powers_hud_rect.filter(|r| {
            r.iter().all(|v| v.is_finite()) && r[2] > r[0] + 4.0 && r[3] > r[1] + 4.0
        });
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PillKind {
    /// Real in-game Kid Icarus: Uprising Pause (3DS `START` button).
    Pause,
    /// Recompiled Settings / Pause overlay (`☰`).
    Menu,
    BottomPeek,
    Recenter,
    PowerLeft,
    PowerUse,
    PowerRight,
    VehicleSpecial,
    VehicleExit,
    Sprint,
    FreeCam,
    Fire,
}

#[derive(Debug, Clone, Copy)]
pub struct PillButton {
    pub kind: PillKind,
    pub rect: [f32; 4], // [x0, y0, x1, y1] in logical points
    pub label: &'static str,
}

#[derive(Debug, Clone)]
pub struct OverlayGeometry {
    /// Safe playable rectangle `[x0, y0, x1, y1]` inside display cutouts and rounded corners.
    pub safe_rect: [f32; 4],
    /// Horizontal boundary X separating the stick zone and the aim zone.
    pub zone_split_x: f32,
    pub left_handed: bool,
    pub separate_fire: bool,
    pub stick_default_center: (f32, f32),
    pub stick_radius: f32,
    pub fire_ring_center: (f32, f32),
    pub fire_ring_radius: f32,
    pub pills: Vec<PillButton>,
}

impl OverlayGeometry {
    pub fn compute(logical_size: (f32, f32), game_mode: u32, config: &TouchLayoutConfig) -> Self {
        let cfg = config.sanitized();
        let w = logical_size.0.max(320.0);
        let h = logical_size.1.max(200.0);

        // Clamp display-cutout insets so extreme cutouts never collapse the playable safe rect.
        let (mut in_l, mut in_t, mut in_r, mut in_b) = (
            cfg.safe_insets[0],
            cfg.safe_insets[1],
            cfg.safe_insets[2],
            cfg.safe_insets[3],
        );
        let max_hx = (w - 160.0).max(0.0);
        let h_sum = in_l + in_r;
        if h_sum > max_hx && h_sum > 0.0 {
            let k = max_hx / h_sum;
            in_l *= k;
            in_r *= k;
        }
        let max_vy = (h - 120.0).max(0.0);
        let v_sum = in_t + in_b;
        if v_sum > max_vy && v_sum > 0.0 {
            let k = max_vy / v_sum;
            in_t *= k;
            in_b *= k;
        }
        let safe_x0 = in_l;
        let safe_y0 = in_t;
        let safe_x1 = w - in_r;
        let safe_y1 = h - in_b;
        let safe_w = (safe_x1 - safe_x0).max(160.0);
        let safe_h = (safe_y1 - safe_y0).max(120.0);
        let min_dim = safe_w.min(safe_h);

        let scale = cfg.scale;
        let margin = (min_dim * 0.04).clamp(10.0, 22.0);
        let max_stick_r = (safe_h * 0.28).min(safe_w * 0.18).max(28.0);
        let max_fire_r = (safe_h * 0.26).min(safe_w * 0.17).max(26.0);
        let stick_radius = ((min_dim * 0.145).clamp(42.0, 68.0) * scale).clamp(26.0, max_stick_r);
        let fire_ring_radius = ((min_dim * 0.135).clamp(40.0, 64.0) * scale).clamp(24.0, max_fire_r);

        // Canonical right-handed centers inside safe_rect (mirrored below if `left_handed`).
        let mut stick_cx = (safe_x0 + margin + stick_radius * 1.25)
            .min(safe_x0 + safe_w * 0.25)
            .clamp(safe_x0 + stick_radius, (safe_x1 - stick_radius).max(safe_x0 + stick_radius));
        let stick_cy = (safe_y1 - margin - stick_radius * 1.15)
            .clamp(safe_y0 + stick_radius, (safe_y1 - stick_radius).max(safe_y0 + stick_radius));

        let mut fire_cx = (safe_x1 - margin - fire_ring_radius * 1.25)
            .max(safe_x0 + safe_w * 0.75)
            .clamp(
                safe_x0 + fire_ring_radius,
                (safe_x1 - fire_ring_radius).max(safe_x0 + fire_ring_radius),
            );
        let fire_cy = (safe_y1 - margin - fire_ring_radius * 1.15)
            .clamp(
                safe_y0 + fire_ring_radius,
                (safe_y1 - fire_ring_radius).max(safe_y0 + fire_ring_radius),
            );

        let gap = (8.0 * scale).clamp(5.0, 14.0);
        let pill_h = ((min_dim * 0.075).clamp(26.0, 36.0) * scale).clamp(20.0, (safe_h * 0.14).max(22.0));
        let max_top_pill_w = ((safe_w - 2.0 * margin - 2.0 * gap) / 3.05).max(32.0);
        let pill_w = (pill_h * 2.35).clamp(50.0, 128.0).min(max_top_pill_w);

        let max_small_w = (((safe_w * 0.44).min(safe_w - 2.0 * margin) - 2.0 * gap) / 3.0).max(30.0);
        let small_w = (pill_h * 1.85).clamp(42.0, 104.0).min(max_small_w);

        let mut pills = Vec::with_capacity(12);

        // Top-center utility cluster: `[ Pause ] [ ☰ ] [ Recenter ] [ Bottom ]` centered in the
        // open sky gap between Pit's top-left Health bar and top-right Counters/SCORE so none of
        // the native HUD elements are obscured. Mirrors its internal order in left-handed mode.
        let top_pill_h = (pill_h * 0.88).clamp(20.0, 32.0).min((safe_h * 0.13).max(20.0));
        let top_gap = (6.0 * scale).clamp(4.0, 10.0);
        let top_y0 = safe_y0 + (margin * 0.5).clamp(4.0, 12.0);
        let top_y1 = (top_y0 + top_pill_h).min(safe_y1 - margin);

        let mut pause_w = (top_pill_h * 1.95).clamp(46.0, 72.0);
        let mut menu_w = (top_pill_h * 1.20).clamp(30.0, 44.0);
        let mut rec_w_top = (top_pill_h * 2.35).clamp(56.0, 86.0);
        let mut peek_w = (top_pill_h * 1.95).clamp(46.0, 72.0);
        let raw_top_total = pause_w + menu_w + rec_w_top + peek_w + top_gap * 3.0;
        let max_top_bar_w = (safe_w * 0.48).min(safe_w - 2.0 * margin).max(150.0);
        if raw_top_total > max_top_bar_w {
            let avail_pills = (max_top_bar_w - top_gap * 3.0).max(120.0);
            let k = avail_pills / (pause_w + menu_w + rec_w_top + peek_w);
            pause_w *= k;
            menu_w *= k;
            rec_w_top *= k;
            peek_w *= k;
        }
        let top_total_w = pause_w + menu_w + rec_w_top + peek_w + top_gap * 3.0;
        // Center on the true physical screen midpoint `w * 0.5` (clamped inside safe_rect so an
        // asymmetric left/right camera punch-hole cutout never pulls the top bar off-center).
        let mut tx = ((w - top_total_w) * 0.5)
            .clamp(safe_x0 + margin, (safe_x1 - margin - top_total_w).max(safe_x0 + margin));
        let top_bar_x0 = tx;
        let top_bar_x1 = (tx + top_total_w).min(safe_x1 - margin);

        pills.push(PillButton {
            kind: PillKind::Pause,
            rect: [tx, top_y0, tx + pause_w, top_y1],
            label: "Pause",
        });
        tx += pause_w + top_gap;
        pills.push(PillButton {
            kind: PillKind::Menu,
            rect: [tx, top_y0, tx + menu_w, top_y1],
            label: "",
        });
        tx += menu_w + top_gap;
        pills.push(PillButton {
            kind: PillKind::Recenter,
            rect: [tx, top_y0, tx + rec_w_top, top_y1],
            label: "Recenter",
        });
        tx += rec_w_top + top_gap;
        pills.push(PillButton {
            kind: PillKind::BottomPeek,
            rect: [tx, top_y0, top_bar_x1, top_y1],
            label: "Bottom",
        });

        // Bottom-center fallback power strip: only shown when the Powers / Air Special Orbs HUD
        // element itself is hidden (`powers_hud_rect.is_none()`). When visible, players tap & swipe
        // directly on the live Powers tablet or Air Special Orbs HUD!
        let strip_w = if game_mode == GAME_FLYING {
            (small_w * 1.35).min(safe_w * 0.35)
        } else {
            small_w * 3.0 + gap * 2.0
        };
        let strip_x0 = (safe_x0 + (safe_w - strip_w) * 0.5)
            .clamp(safe_x0 + margin, (safe_x1 - margin - strip_w).max(safe_x0 + margin));
        let strip_y1 = safe_y1 - margin;
        let strip_y0 = (strip_y1 - pill_h).max(safe_y0 + margin);
        if cfg.powers_hud_rect.is_none() {
            if game_mode == GAME_FLYING {
                pills.push(PillButton {
                    kind: PillKind::PowerUse,
                    rect: [strip_x0, strip_y0, strip_x0 + strip_w, strip_y1],
                    label: "Special",
                });
            } else {
                pills.push(PillButton {
                    kind: PillKind::PowerLeft,
                    rect: [strip_x0, strip_y0, strip_x0 + small_w, strip_y1],
                    label: "< Pwr",
                });
                pills.push(PillButton {
                    kind: PillKind::PowerUse,
                    rect: [
                        strip_x0 + small_w + gap,
                        strip_y0,
                        strip_x0 + small_w * 2.0 + gap,
                        strip_y1,
                    ],
                    label: "Use",
                });
                pills.push(PillButton {
                    kind: PillKind::PowerRight,
                    rect: [
                        strip_x0 + (small_w + gap) * 2.0,
                        strip_y0,
                        strip_x0 + strip_w,
                        strip_y1,
                    ],
                    label: "Pwr >",
                });
            }
        }

        // Dedicated Fire pill when `separate_fire` is enabled (replaces the Fire+Aim ring).
        let fire_top = if cfg.separate_fire {
            let fire_w = (fire_ring_radius * 1.70).clamp(56.0, (safe_w * 0.24).max(56.0));
            let fire_h = (fire_ring_radius * 1.20).clamp(40.0, (safe_h * 0.24).max(40.0));
            let min_fx0 = (strip_x0 + strip_w + gap).min(safe_x1 - margin - fire_w);
            let fx0 = (fire_cx - fire_w * 0.5).clamp(
                (safe_x0 + margin).max(min_fx0),
                (safe_x1 - margin - fire_w).max(safe_x0 + margin),
            );
            let fy0 = (fire_cy - fire_h * 0.5).clamp(
                top_y1 + gap,
                (safe_y1 - margin - fire_h).max(top_y1 + gap),
            );
            let fx1 = (fx0 + fire_w).min(safe_x1 - margin);
            let fy1 = (fy0 + fire_h).min(safe_y1 - margin);
            fire_cx = (fx0 + fx1) * 0.5;
            pills.push(PillButton {
                kind: PillKind::Fire,
                rect: [fx0, fy0, fx1, fy1],
                label: "FIRE",
            });
            fy0
        } else {
            fire_cy - fire_ring_radius
        };

        // Right-side action row above the fire area (Sprint / Free Cam on foot, or Boost / Exit in vehicle).
        let action_y0 = (fire_top - gap - pill_h)
            .max(top_y1 + gap)
            .min((safe_y1 - margin - pill_h).max(safe_y0 + margin));
        let action_y1 = (action_y0 + pill_h).min(safe_y1 - margin);

        if game_mode == GAME_VEHICLE {
            let exit_x1 = safe_x1 - margin;
            let exit_x0 = (exit_x1 - small_w).max(safe_x0 + margin);
            let act_x1 = (exit_x0 - gap).max(safe_x0 + margin);
            let act_x0 = (act_x1 - small_w).max(safe_x0 + margin);
            pills.push(PillButton {
                kind: PillKind::VehicleSpecial,
                rect: [act_x0, action_y0, act_x1, action_y1],
                label: "Boost",
            });
            pills.push(PillButton {
                kind: PillKind::VehicleExit,
                rect: [exit_x0, action_y0, exit_x1, action_y1],
                label: "Exit",
            });
        } else if game_mode == GAME_ON_FOOT {
            let mut cursor_right = safe_x1 - margin;
            if cfg.show_sprint_pill {
                let sprint_w = (pill_w * 0.90).clamp(52.0, 108.0).min(safe_w * 0.25);
                let x0 = (cursor_right - sprint_w).max(safe_x0 + margin);
                pills.push(PillButton {
                    kind: PillKind::Sprint,
                    rect: [x0, action_y0, cursor_right, action_y1],
                    label: "Sprint",
                });
                cursor_right = (x0 - gap).max(safe_x0 + margin);
            }
            if cfg.show_free_cam_pill {
                let cam_w = pill_w.clamp(62.0, 120.0).min(safe_w * 0.28);
                let x0 = (cursor_right - cam_w).max(safe_x0 + margin);
                pills.push(PillButton {
                    kind: PillKind::FreeCam,
                    rect: [x0, action_y0, cursor_right, action_y1],
                    label: "Free Cam",
                });
            }
        }

        // Mirror horizontally around `safe_rect` center for left-handed layout (and mirror the
        // top-center utility bar around its own physical-center midpoint so it stays dead-center).
        let zone_split_x = if cfg.left_handed {
            let mirror_x = |x: f32| safe_x0 + safe_x1 - x;
            let mirror_top_x = |x: f32| top_bar_x0 + top_bar_x1 - x;
            stick_cx = mirror_x(stick_cx);
            fire_cx = mirror_x(fire_cx);
            for pill in &mut pills {
                if matches!(
                    pill.kind,
                    PillKind::Pause | PillKind::Menu | PillKind::Recenter | PillKind::BottomPeek
                ) {
                    let [x0, y0, x1, y1] = pill.rect;
                    pill.rect = [mirror_top_x(x1), y0, mirror_top_x(x0), y1];
                } else if !matches!(pill.kind, PillKind::PowerLeft | PillKind::PowerUse | PillKind::PowerRight) {
                    let [x0, y0, x1, y1] = pill.rect;
                    pill.rect = [mirror_x(x1), y0, mirror_x(x0), y1];
                }
            }
            safe_x1 - safe_w * LEFT_ZONE_SPLIT
        } else {
            safe_x0 + safe_w * LEFT_ZONE_SPLIT
        };

        Self {
            safe_rect: [safe_x0, safe_y0, safe_x1, safe_y1],
            zone_split_x,
            left_handed: cfg.left_handed,
            separate_fire: cfg.separate_fire,
            stick_default_center: (stick_cx, stick_cy),
            stick_radius,
            fire_ring_center: (fire_cx, fire_cy),
            fire_ring_radius,
            pills,
        }
    }

    #[inline]
    pub fn is_stick_zone(&self, pos: (f32, f32)) -> bool {
        if self.left_handed {
            pos.0 >= self.zone_split_x
        } else {
            pos.0 < self.zone_split_x
        }
    }

    #[inline]
    pub fn is_aim_zone(&self, pos: (f32, f32)) -> bool {
        !self.is_stick_zone(pos)
    }

    #[inline]
    fn hit_pill(&self, pos: (f32, f32)) -> Option<PillKind> {
        // Exact hit first so tightly spaced pills always pick the exact button touched.
        if let Some(kind) = self.pills.iter().find_map(|p| {
            let [x0, y0, x1, y1] = p.rect;
            (pos.0 >= x0 && pos.0 <= x1 && pos.1 >= y0 && pos.1 <= y1).then_some(p.kind)
        }) {
            return Some(kind);
        }
        // Generous +6pt hit slop around pills for thumb comfort.
        const SLOP: f32 = 6.0;
        self.pills.iter().find_map(|p| {
            let [x0, y0, x1, y1] = p.rect;
            (pos.0 >= x0 - SLOP && pos.0 <= x1 + SLOP && pos.1 >= y0 - SLOP && pos.1 <= y1 + SLOP)
                .then_some(p.kind)
        })
    }

    #[inline]
    fn in_fire_ring(&self, pos: (f32, f32)) -> bool {
        if self.separate_fire {
            return false;
        }
        let dx = pos.0 - self.fire_ring_center.0;
        let dy = pos.1 - self.fire_ring_center.1;
        dx.hypot(dy) <= self.fire_ring_radius * 1.15
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveLeftStick {
    id: u64,
    anchor: (f32, f32),
    current: (f32, f32),
    vector: (f32, f32),
    sprint: bool,
}

#[derive(Debug, Clone, Copy)]
struct ActiveRightAim {
    id: u64,
    started_at: Instant,
    last: (f32, f32),
    total_travel: f32,
    started_in_fire_ring: bool,
    dragging: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PowersZone {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy)]
struct ActivePowersTouch {
    id: u64,
    start_zone: PowersZone,
    last_step_x: f32,
    swiped: bool,
    is_air: bool,
}

#[derive(Debug, Default)]
pub struct TouchFrameOutput {
    /// Set when the user taps the compact `☰` Recomp Menu pill on the battle overlay.
    pub menu_pressed: bool,
    pub bottom_peek_pressed: bool,
    /// True when the dedicated `Sprint` touch pill is held or tapped this frame.
    /// Used for Toggle / PersistentToggle / Hold sprint without radial stick pushes spam-toggling.
    pub sprint_pill_held: bool,
    /// True when the virtual left stick is pushed past the 92% outer sprint ring (used in Hold mode).
    pub stick_radial_sprint: bool,
    pub aim: Option<AimContribution>,
}

#[derive(Debug, Clone)]
pub struct TouchAimSettings {
    pub fire_while_aiming: bool,
    pub air_speed: f32,
    pub land_speed: f32,
    pub invert_air_x: bool,
    pub invert_air_y: bool,
    pub invert_land_x: bool,
    pub invert_land_y: bool,
}

impl Default for TouchAimSettings {
    fn default() -> Self {
        Self {
            fire_while_aiming: true,
            air_speed: 0.3,
            land_speed: 0.3,
            invert_air_x: false,
            invert_air_y: false,
            invert_land_x: false,
            invert_land_y: false,
        }
    }
}

/// Independent multi-touch virtual controller state machine for KIU battles.
#[derive(Debug, Default)]
pub struct TouchOverlay {
    visible: bool,
    logical_size: (f32, f32),
    game_mode: u32,
    layout: TouchLayoutConfig,
    left: Option<ActiveLeftStick>,
    right: Option<ActiveRightAim>,
    powers_touch: Option<ActivePowersTouch>,
    powers_feedback: Option<(PowersZone, Instant)>,
    held_pills: Vec<(u64, PillKind)>,
    pending_aim_dx: f32,
    pending_aim_dy: f32,
    pending_recenter: bool,
    pending_menu: bool,
    start_pulse_frames: u8,
    pending_bottom_peek: bool,
    pending_sprint_tap: bool,
    free_cam_toggled: bool,
    tap_fire_frames: u8,
    active_power_pulse: Option<(PadState, u8)>,
    power_pulse_gap: u8,
    pending_power_queue: VecDeque<PadState>,
    pending_vehicle_pulse: Option<((u16, u16), u8)>,
}

impl TouchOverlay {
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn free_cam_active(&self) -> bool {
        self.free_cam_toggled && self.game_mode == GAME_ON_FOOT
    }

    /// Evaluates whether the battle touch overlay should be shown this frame.
    /// Automatically hides in non-battle menus, overlays, or when `Auto` detects
    /// an active physical controller.
    pub fn should_show(
        mode: TouchOverlayMode,
        in_battle: bool,
        physical_pad_active: bool,
        overlay_blocking: bool,
    ) -> bool {
        if overlay_blocking || !in_battle {
            return false;
        }
        match mode {
            TouchOverlayMode::Off => false,
            TouchOverlayMode::AlwaysOn => true,
            TouchOverlayMode::Auto => !physical_pad_active,
        }
    }

    /// Updates overlay visibility, screen geometry, battle mode, and layout configuration,
    /// cleanly releasing all active pointers if the overlay hides.
    pub fn sync_state(
        &mut self,
        visible: bool,
        logical_size: (f32, f32),
        game_mode: u32,
        layout: TouchLayoutConfig,
    ) {
        self.logical_size = (logical_size.0.max(320.0), logical_size.1.max(200.0));
        self.game_mode = game_mode;
        self.layout = layout.sanitized();
        if game_mode != GAME_ON_FOOT || !self.layout.show_free_cam_pill {
            self.free_cam_toggled = false;
        }
        if self.layout.powers_hud_rect.is_none() {
            self.powers_touch = None;
        }
        if self.visible && !visible {
            self.reset();
        }
        self.visible = visible;
    }

    pub fn reset(&mut self) {
        self.left = None;
        self.right = None;
        self.powers_touch = None;
        self.powers_feedback = None;
        self.held_pills.clear();
        self.pending_aim_dx = 0.0;
        self.pending_aim_dy = 0.0;
        self.pending_recenter = false;
        self.pending_menu = false;
        self.start_pulse_frames = 0;
        self.pending_bottom_peek = false;
        self.pending_sprint_tap = false;
        self.free_cam_toggled = false;
        self.tap_fire_frames = 0;
        self.active_power_pulse = None;
        self.power_pulse_gap = 0;
        self.pending_power_queue.clear();
        self.pending_vehicle_pulse = None;
    }

    fn enqueue_power(&mut self, btn: PadState) {
        if self.pending_power_queue.len() < 8 {
            self.pending_power_queue.push_back(btn);
        }
    }

    #[inline]
    fn powers_hud_zone(&self, pos: (f32, f32)) -> Option<PowersZone> {
        let [x0, y0, x1, y1] = self.layout.powers_hud_rect?;
        if pos.0 < x0 - POWERS_HUD_SLOP_PT
            || pos.0 > x1 + POWERS_HUD_SLOP_PT
            || pos.1 < y0 - POWERS_HUD_SLOP_PT
            || pos.1 > y1 + POWERS_HUD_SLOP_PT
        {
            return None;
        }
        if self.game_mode == GAME_FLYING {
            return Some(PowersZone::Center);
        }
        let w = (x1 - x0).max(1.0);
        let left_split = x0 + w * 0.28;
        let right_split = x0 + w * 0.72;
        if pos.0 < left_split {
            Some(PowersZone::Left)
        } else if pos.0 > right_split {
            Some(PowersZone::Right)
        } else {
            Some(PowersZone::Center)
        }
    }

    /// Consumes a `winit` touch event converted to logical points (`physical / scale_factor`).
    /// Returns `true` if the overlay owns/handled the touch event (blocking single-touch fallback).
    pub fn handle_winit_touch(&mut self, touch: Touch, scale_factor: f32) -> bool {
        let scale = scale_factor.max(0.25);
        let pos = (touch.location.x as f32 / scale, touch.location.y as f32 / scale);
        self.handle_pointer(touch.id, touch.phase, pos, Instant::now())
    }

    /// Testable pointer-ID event handler in logical points.
    pub fn handle_pointer(&mut self, id: u64, phase: TouchPhase, pos: (f32, f32), now: Instant) -> bool {
        if !self.visible {
            return false;
        }
        let geom = OverlayGeometry::compute(self.logical_size, self.game_mode, &self.layout);
        match phase {
            TouchPhase::Started => {
                // 1. Check translucent edge/pill buttons first so pressing them never moves aim/stick.
                if let Some(kind) = geom.hit_pill(pos) {
                    self.held_pills.push((id, kind));
                    match kind {
                        PillKind::Pause => {
                            // Real 3DS START button -> in-game Kid Icarus: Uprising pause menu.
                            self.start_pulse_frames = self.start_pulse_frames.max(TAP_PULSE_FRAMES);
                        }
                        PillKind::Menu => self.pending_menu = true,
                        PillKind::BottomPeek => self.pending_bottom_peek = true,
                        PillKind::Recenter => self.pending_recenter = true,
                        PillKind::PowerLeft => self.enqueue_power(PadState::LEFT),
                        PillKind::PowerUse => self.enqueue_power(PadState::DOWN),
                        PillKind::PowerRight => self.enqueue_power(PadState::RIGHT),
                        PillKind::VehicleSpecial => {
                            self.pending_vehicle_pulse = Some(((28, 212), TAP_PULSE_FRAMES));
                        }
                        PillKind::VehicleExit => {
                            self.pending_vehicle_pulse = Some(((86, 218), TAP_PULSE_FRAMES));
                        }
                        PillKind::Sprint => {
                            self.pending_sprint_tap = true;
                        }
                        PillKind::FreeCam => {
                            if self.game_mode == GAME_ON_FOOT {
                                self.free_cam_toggled = !self.free_cam_toggled;
                            }
                        }
                        PillKind::Fire => {
                            // Ensure even a sub-frame quick tap registers a shot/melee confirm,
                            // while sustained hold fires continuously via `held_pills`.
                            self.tap_fire_frames = self.tap_fire_frames.max(TAP_PULSE_FRAMES);
                        }
                    }
                    return true;
                }

                // 2. Direct touch/swipe on the live Powers tablet (Ground) or Special Attack Orbs (Air)
                // wherever the player positioned it in the HUD Layout Designer (disabled if hidden).
                if self.powers_touch.is_none() {
                    if let Some(zone) = self.powers_hud_zone(pos) {
                        self.powers_touch = Some(ActivePowersTouch {
                            id,
                            start_zone: zone,
                            last_step_x: pos.0,
                            swiped: false,
                            is_air: self.game_mode == GAME_FLYING,
                        });
                        self.powers_feedback = Some((zone, now + Duration::from_millis(220)));
                        return true;
                    }
                }

                // 3. Stick zone (~45%, left in right-handed mode, right in left-handed mode):
                // floating virtual Circle Pad anchored at touch-down inside safe_rect.
                if geom.is_stick_zone(pos) && self.left.is_none() {
                    let [sx0, sy0, sx1, sy1] = geom.safe_rect;
                    let r = geom.stick_radius;
                    let (ax_min, ax_max) = if geom.left_handed {
                        let max = (sx1 - r - 4.0).max(sx0 + r);
                        let min = (geom.zone_split_x + r * 0.5).min(max);
                        (min, max)
                    } else {
                        let min = (sx0 + r + 4.0).min(sx1 - r);
                        let max = (geom.zone_split_x - r * 0.5).max(min);
                        (min, max)
                    };
                    let ay_min = (sy0 + r + 4.0).min(sy1 - r);
                    let ay_max = (sy1 - r - 4.0).max(ay_min);
                    let ax = pos.0.clamp(ax_min, ax_max);
                    let ay = pos.1.clamp(ay_min, ay_max);
                    self.left = Some(ActiveLeftStick {
                        id,
                        anchor: (ax, ay),
                        current: pos,
                        vector: (0.0, 0.0),
                        sprint: false,
                    });
                    return true;
                }

                // 4. Aim zone (~55%, right in right-handed mode, left in left-handed mode):
                // Fire+Aim ring OR pure free-aim drag/tap zone.
                if geom.is_aim_zone(pos) && self.right.is_none() {
                    self.right = Some(ActiveRightAim {
                        id,
                        started_at: now,
                        last: pos,
                        total_travel: 0.0,
                        started_in_fire_ring: geom.in_fire_ring(pos),
                        dragging: false,
                    });
                    return true;
                }

                // Fallback capture while overlay is visible so stray 3rd fingers don't poke bottom screen.
                true
            }
            TouchPhase::Moved => {
                if let Some(mut pt) = self.powers_touch {
                    if pt.id == id {
                        if !pt.is_air {
                            // Horizontal swipe across Ground Powers tablet scrolls through Powers
                            // (swipe left -> next power on the right; swipe right -> previous power on the left).
                            let mut dx = pos.0 - pt.last_step_x;
                            while dx.abs() >= POWERS_SWIPE_STEP_PT {
                                let (step_btn, zone) = if dx < 0.0 {
                                    (PadState::RIGHT, PowersZone::Right)
                                } else {
                                    (PadState::LEFT, PowersZone::Left)
                                };
                                self.enqueue_power(step_btn);
                                pt.last_step_x += POWERS_SWIPE_STEP_PT.copysign(dx);
                                pt.swiped = true;
                                self.powers_feedback = Some((zone, now + Duration::from_millis(220)));
                                dx = pos.0 - pt.last_step_x;
                            }
                        }
                        self.powers_touch = Some(pt);
                        return true;
                    }
                }
                if let Some(stick) = &mut self.left {
                    if stick.id == id {
                        stick.current = pos;
                        let dx = pos.0 - stick.anchor.0;
                        let dy = pos.1 - stick.anchor.1;
                        let dist = dx.hypot(dy);
                        let norm = (dist / geom.stick_radius).min(1.0);
                        if dist > 1e-4 {
                            let scale = norm / dist;
                            // +y is up on the 3DS Circle Pad.
                            stick.vector = (dx * scale, -dy * scale);
                        } else {
                            stick.vector = (0.0, 0.0);
                        }
                        stick.sprint = dist >= geom.stick_radius * SPRINT_RADIAL_THRESHOLD;
                        return true;
                    }
                }
                if let Some(aim) = &mut self.right {
                    if aim.id == id {
                        let dx = pos.0 - aim.last.0;
                        let dy = pos.1 - aim.last.1;
                        let step = dx.hypot(dy);
                        aim.last = pos;
                        aim.total_travel += step;
                        if aim.total_travel >= AIM_DRAG_SLOP_PT {
                            aim.dragging = true;
                        }
                        self.pending_aim_dx += dx;
                        self.pending_aim_dy += dy;
                        return true;
                    }
                }
                true
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if let Some(pt) = self.powers_touch.take_if(|p| p.id == id) {
                    if matches!(phase, TouchPhase::Ended) && !pt.swiped {
                        // Ground Powers tablet: tap left ‹ -> scroll Left, tap center -> activate,
                        // tap right › -> scroll Right. Air Special Orbs: tap anywhere -> Special Attack.
                        let btn = if pt.is_air {
                            PadState::DOWN
                        } else {
                            match pt.start_zone {
                                PowersZone::Left => PadState::LEFT,
                                PowersZone::Center => PadState::DOWN,
                                PowersZone::Right => PadState::RIGHT,
                            }
                        };
                        self.enqueue_power(btn);
                        self.powers_feedback = Some((pt.start_zone, now + Duration::from_millis(200)));
                    }
                    return true;
                }
                let prev_len = self.held_pills.len();
                self.held_pills.retain(|&(pid, _)| pid != id);
                if self.held_pills.len() != prev_len {
                    return true;
                }
                if self.left.is_some_and(|s| s.id == id) {
                    self.left = None;
                    return true;
                }
                if let Some(aim) = self.right.take_if(|a| a.id == id) {
                    if matches!(phase, TouchPhase::Ended)
                        && !self.layout.separate_fire
                        && !self.free_cam_active()
                        && !aim.started_in_fire_ring
                        && aim.total_travel <= TAP_MAX_TRAVEL_PT
                        && now.saturating_duration_since(aim.started_at) <= TAP_MAX_DURATION
                    {
                        self.tap_fire_frames = TAP_PULSE_FRAMES;
                    }
                    return true;
                }
                true
            }
        }
    }

    fn pill_held(&self, kind: PillKind) -> bool {
        self.held_pills.iter().any(|&(_, k)| k == kind)
    }

    /// Merges active virtual stick/buttons/aim deltas into `input` for one emulation frame
    /// and returns touch `AimContribution` + Menu / Bottom Peek / Sprint flags.
    pub fn apply_frame(
        &mut self,
        game_mode: u32,
        aim_settings: &TouchAimSettings,
        input: &mut InputState,
    ) -> TouchFrameOutput {
        let mut out = TouchFrameOutput {
            menu_pressed: std::mem::take(&mut self.pending_menu),
            bottom_peek_pressed: std::mem::take(&mut self.pending_bottom_peek),
            sprint_pill_held: false,
            stick_radial_sprint: false,
            aim: None,
        };
        if game_mode != GAME_ON_FOOT {
            self.free_cam_toggled = false;
        }
        if !self.visible {
            return out;
        }

        // Virtual Circle Pad
        if let Some(stick) = self.left {
            let mag = stick.vector.0.hypot(stick.vector.1);
            if mag > 0.04 {
                if input.circle_x == 0.0 && input.circle_y == 0.0 {
                    input.circle_x = stick.vector.0.clamp(-1.0, 1.0);
                    input.circle_y = stick.vector.1.clamp(-1.0, 1.0);
                }
            }
            if game_mode == GAME_ON_FOOT && stick.sprint {
                out.stick_radial_sprint = true;
            }
        }

        // Dedicated Sprint / Dodge pill on foot
        let sprint_tap = std::mem::take(&mut self.pending_sprint_tap);
        if game_mode == GAME_ON_FOOT && (self.pill_held(PillKind::Sprint) || sprint_tap) {
            out.sprint_pill_held = true;
        }

        // Real in-game KIU Pause (`PadState::START`)
        let start_pulsing = if self.start_pulse_frames > 0 {
            self.start_pulse_frames -= 1;
            true
        } else {
            false
        };
        if self.pill_held(PillKind::Pause) || start_pulsing {
            input.buttons.insert(PadState::START);
        }

        // Held edge pills + queued D-pad power/special pulses (with a brief release gap between
        // consecutive swipe steps so KIU's edge detector registers every scroll notch cleanly).
        if self.pill_held(PillKind::PowerLeft) {
            input.buttons.insert(PadState::LEFT);
        }
        if self.pill_held(PillKind::PowerUse) {
            input.buttons.insert(PadState::DOWN);
        }
        if self.pill_held(PillKind::PowerRight) {
            input.buttons.insert(PadState::RIGHT);
        }
        if let Some((btn, rem)) = self.active_power_pulse {
            input.buttons.insert(btn);
            if rem > 1 {
                self.active_power_pulse = Some((btn, rem - 1));
            } else {
                self.active_power_pulse = None;
                self.power_pulse_gap = POWER_PULSE_GAP_FRAMES;
            }
        } else if self.power_pulse_gap > 0 {
            self.power_pulse_gap -= 1;
        } else if let Some(next_btn) = self.pending_power_queue.pop_front() {
            input.buttons.insert(next_btn);
            if TAP_PULSE_FRAMES > 1 {
                self.active_power_pulse = Some((next_btn, TAP_PULSE_FRAMES - 1));
            } else {
                self.power_pulse_gap = POWER_PULSE_GAP_FRAMES;
            }
        }
        if let Some((pos, rem)) = self.pending_vehicle_pulse {
            input.touch = Some(pos);
            self.pending_vehicle_pulse = (rem > 1).then_some((pos, rem - 1));
        }

        let free_cam_active = game_mode == GAME_ON_FOOT && self.free_cam_toggled;

        // Fire (`PadState::L`):
        // - In `separate_fire` mode, dedicated `PillKind::Fire` (and its brief tap pulse) fires L
        //   while dragging in the aim zone is pure aim without firing.
        // - Otherwise, holding inside the Fire+Aim ring, dragging on free-aim when
        //   `fire_while_aiming` is enabled (and not in Free Camera mode), or quick-tap fires L.
        let pill_firing = self.pill_held(PillKind::Fire);
        let ring_firing = !self.layout.separate_fire && self.right.is_some_and(|r| r.started_in_fire_ring);
        let drag_firing = !self.layout.separate_fire
            && !free_cam_active
            && aim_settings.fire_while_aiming
            && self.right.is_some_and(|r| r.dragging);
        let tap_firing = if self.tap_fire_frames > 0 {
            self.tap_fire_frames -= 1;
            true
        } else {
            false
        };
        if pill_firing || ring_firing || drag_firing || tap_firing {
            input.buttons.insert(PadState::L);
        }

        // Aim delta & Recenter -> KIU AimContribution (`MAM1` / `MLK1` / `MLKF`)
        let raw_dx = std::mem::take(&mut self.pending_aim_dx);
        let raw_dy = std::mem::take(&mut self.pending_aim_dy);
        let recenter = std::mem::take(&mut self.pending_recenter);

        if game_mode != 0 && (raw_dx != 0.0 || raw_dy != 0.0 || recenter || free_cam_active) {
            let is_air = game_mode == GAME_FLYING;
            let (speed, ix, iy) = if is_air {
                (aim_settings.air_speed, aim_settings.invert_air_x, aim_settings.invert_air_y)
            } else {
                (aim_settings.land_speed, aim_settings.invert_land_x, aim_settings.invert_land_y)
            };
            let sens = (speed / 0.3).clamp(0.15, 3.5) * BASE_AIM_PX_PER_PT;
            let dx = raw_dx * sens * if ix { -1.0 } else { 1.0 };
            let dy = raw_dy * sens * if iy { -1.0 } else { 1.0 };
            let mark = match (is_air, recenter, free_cam_active) {
                (true, true, _) => MOUSE_AIM_RECENTER,
                (true, false, _) => MOUSE_AIM,
                (false, true, _) => MOUSE_LOOK_RECENTER,
                (false, false, true) => MOUSE_LOOK_FREE,
                (false, false, false) => MOUSE_LOOK,
            };
            out.aim = Some(if free_cam_active {
                AimContribution {
                    mark,
                    dx: 0.0,
                    dy: 0.0,
                    cam_dx: dx,
                    cam_dy: dy,
                }
            } else {
                AimContribution {
                    mark,
                    dx,
                    dy,
                    cam_dx: 0.0,
                    cam_dy: 0.0,
                }
            });
        }

        out
    }

    /// Renders translucent virtual controls using egui's foreground painter with KIU styling
    /// and global `layout.opacity` scaling.
    pub fn draw(&self, ctx: &egui::Context, game_mode: u32, bottom_peeking: bool, sprint_latched: bool) {
        if !self.visible {
            return;
        }
        let geom = OverlayGeometry::compute(self.logical_size, game_mode, &self.layout);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("android_touch_overlay"),
        ));
        let opacity = self.layout.opacity;
        let scale = self.layout.scale;
        let free_cam_on = game_mode == GAME_ON_FOOT && self.free_cam_toggled;
        let sprint_on = game_mode == GAME_ON_FOOT && (sprint_latched || self.pill_held(PillKind::Sprint));

        // 1. Virtual Stick
        let (stick_center, stick_active) = match self.left {
            Some(s) => (s.anchor, true),
            None => (geom.stick_default_center, false),
        };
        let sprinting = sprint_on || (game_mode == GAME_ON_FOOT && self.left.is_some_and(|s| s.sprint));
        let center_p = egui::pos2(stick_center.0, stick_center.1);
        painter.circle(
            center_p,
            geom.stick_radius,
            rgba_opacity(22, 20, 26, if stick_active { 68 } else { 38 }, opacity),
            egui::Stroke::new(
                2.0,
                if sprinting {
                    rgba_opacity(145, 225, 255, 225, opacity)
                } else {
                    rgba_opacity(242, 232, 208, if stick_active { 205 } else { 118 }, opacity)
                },
            ),
        );
        let knob_offset = if let Some(s) = self.left {
            // Recall stick.vector.1 is +y up; screen +y is down.
            egui::vec2(s.vector.0 * geom.stick_radius * 0.65, -s.vector.1 * geom.stick_radius * 0.65)
        } else {
            egui::vec2(0.0, 0.0)
        };
        let knob_color = if sprinting {
            rgba_opacity(120, 215, 255, 230, opacity)
        } else {
            rgba_opacity(248, 240, 220, if stick_active { 215 } else { 128 }, opacity)
        };
        painter.circle_filled(center_p + knob_offset, geom.stick_radius * 0.38, knob_color);

        // 2. Combined Fire + Aim Ring (hidden when `separate_fire` uses the dedicated Fire pill)
        if !geom.separate_fire {
            let ring_firing = self.right.is_some_and(|r| r.started_in_fire_ring);
            let ring_center = egui::pos2(geom.fire_ring_center.0, geom.fire_ring_center.1);
            let ring_fill = if ring_firing {
                rgba_opacity(245, 128, 68, 108, opacity)
            } else {
                rgba_opacity(22, 20, 26, 44, opacity)
            };
            let ring_stroke = if ring_firing {
                rgba_opacity(255, 204, 130, 245, opacity)
            } else {
                rgba_opacity(242, 232, 208, 135, opacity)
            };
            painter.circle(ring_center, geom.fire_ring_radius, ring_fill, egui::Stroke::new(2.2, ring_stroke));
            painter.text(
                ring_center,
                egui::Align2::CENTER_CENTER,
                "FIRE\nAIM",
                egui::FontId::proportional((11.5 * scale).clamp(9.0, 16.0)),
                rgba_opacity(250, 244, 228, if ring_firing { 250 } else { 185 }, opacity),
            );
        }

        // 3. Translucent KIU-styled action, power, peek, Sprint, Free Cam & Fire pills
        let base_font = (12.0 * scale).clamp(9.5, 16.0);
        let fire_font = (13.5 * scale).clamp(11.0, 18.0);
        for pill in &geom.pills {
            let held = self.pill_held(pill.kind);
            let active = match pill.kind {
                PillKind::BottomPeek => held || bottom_peeking,
                PillKind::FreeCam => held || free_cam_on,
                PillKind::Sprint => held || sprint_on,
                _ => held,
            };
            let rect = egui::Rect::from_min_max(
                egui::pos2(pill.rect[0], pill.rect[1]),
                egui::pos2(pill.rect[2], pill.rect[3]),
            );
            let (bg, border, text_col, stroke_w, font_sz) = match pill.kind {
                PillKind::Fire => {
                    if active {
                        (
                            rgba_opacity(235, 112, 52, 185, opacity),
                            rgba_opacity(255, 214, 136, 255, opacity),
                            rgba_opacity(255, 250, 238, 255, opacity),
                            2.2,
                            fire_font,
                        )
                    } else {
                        (
                            rgba_opacity(68, 34, 22, 132, opacity),
                            rgba_opacity(245, 182, 110, 185, opacity),
                            rgba_opacity(255, 238, 212, 235, opacity),
                            1.8,
                            fire_font,
                        )
                    }
                }
                PillKind::Sprint => {
                    if active {
                        (
                            rgba_opacity(66, 178, 242, 178, opacity),
                            rgba_opacity(175, 236, 255, 250, opacity),
                            rgba_opacity(250, 253, 255, 255, opacity),
                            1.6,
                            base_font,
                        )
                    } else {
                        (
                            rgba_opacity(22, 26, 36, 118, opacity),
                            rgba_opacity(164, 214, 242, 140, opacity),
                            rgba_opacity(236, 246, 255, 230, opacity),
                            1.3,
                            base_font,
                        )
                    }
                }
                PillKind::FreeCam => {
                    if active {
                        (
                            rgba_opacity(212, 154, 52, 185, opacity),
                            rgba_opacity(255, 228, 146, 255, opacity),
                            rgba_opacity(255, 252, 240, 255, opacity),
                            1.6,
                            base_font,
                        )
                    } else {
                        (
                            rgba_opacity(26, 24, 30, 118, opacity),
                            rgba_opacity(236, 214, 162, 132, opacity),
                            rgba_opacity(246, 240, 224, 230, opacity),
                            1.2,
                            base_font,
                        )
                    }
                }
                _ => {
                    if active {
                        (
                            rgba_opacity(90, 170, 255, 165, opacity),
                            rgba_opacity(242, 236, 220, 245, opacity),
                            rgba_opacity(252, 250, 244, 255, opacity),
                            1.4,
                            base_font,
                        )
                    } else {
                        (
                            rgba_opacity(24, 22, 28, 114, opacity),
                            rgba_opacity(235, 226, 206, 128, opacity),
                            rgba_opacity(248, 243, 232, 235, opacity),
                            1.2,
                            base_font,
                        )
                    }
                }
            };
            let rounding = if pill.kind == PillKind::Fire {
                (rect.height() * 0.34).clamp(10.0, 22.0)
            } else {
                (9.0 * scale).clamp(6.0, 14.0)
            };
            painter.rect(rect, rounding, bg, egui::Stroke::new(stroke_w, border), egui::StrokeKind::Inside);
            if pill.kind == PillKind::Menu {
                // Draw 3 crisp horizontal bars (matching the outside-battle `☰` menu button).
                let bar_w = (rect.width() * 0.44).clamp(10.0, 18.0);
                let cx = rect.center().x;
                let cy = rect.center().y;
                let dy = (rect.height() * 0.17).clamp(3.5, 6.0);
                let bar_stroke = egui::Stroke::new(1.8, text_col);
                for offset in [-dy, 0.0, dy] {
                    painter.line_segment(
                        [egui::pos2(cx - bar_w * 0.5, cy + offset), egui::pos2(cx + bar_w * 0.5, cy + offset)],
                        bar_stroke,
                    );
                }
            } else {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    pill.label,
                    egui::FontId::proportional(font_sz),
                    text_col,
                );
            }
        }

        // 4. Subtle ‹ / › tap cues on the Ground Powers tablet + tactile zone glow on tap/swipe.
        if let Some([x0, y0, x1, y1]) = self.layout.powers_hud_rect {
            let is_air = game_mode == GAME_FLYING;
            let w = (x1 - x0).max(1.0);
            let h = (y1 - y0).max(1.0);
            let active_zone = self
                .powers_touch
                .map(|p| p.start_zone)
                .or_else(|| self.powers_feedback.and_then(|(z, until)| (Instant::now() < until).then_some(z)));

            if !is_air {
                // Sleek translucent ‹ and › edge tap badges hugging the left & right slots of the
                // Powers tablet so scrolling requires only a single effortless tap (or light swipe).
                let badge_w = (w * 0.22).clamp(16.0, 26.0);
                let badge_h = (h * 0.72).clamp(16.0, 28.0);
                let cy = (y0 + y1) * 0.5;
                let left_badge = egui::Rect::from_center_size(
                    egui::pos2((x0 + badge_w * 0.35).max(geom.safe_rect[0] + badge_w * 0.5 + 2.0), cy),
                    egui::vec2(badge_w, badge_h),
                );
                let right_badge = egui::Rect::from_center_size(
                    egui::pos2((x1 - badge_w * 0.35).min(geom.safe_rect[2] - badge_w * 0.5 - 2.0), cy),
                    egui::vec2(badge_w, badge_h),
                );
                let chev_font = egui::FontId::proportional((badge_h * 0.70).clamp(11.0, 17.0));
                for (zone, badge, glyph) in [
                    (PowersZone::Left, left_badge, "‹"),
                    (PowersZone::Right, right_badge, "›"),
                ] {
                    let lit = active_zone == Some(zone);
                    let (bg, border, fg) = if lit {
                        (
                            rgba_opacity(246, 204, 96, 155, opacity),
                            rgba_opacity(255, 238, 170, 245, opacity),
                            rgba_opacity(30, 22, 16, 255, opacity),
                        )
                    } else {
                        (
                            rgba_opacity(20, 18, 24, 92, opacity),
                            rgba_opacity(242, 224, 176, 130, opacity),
                            rgba_opacity(252, 244, 220, 220, opacity),
                        )
                    };
                    painter.rect(badge, 6.0, bg, egui::Stroke::new(1.1, border), egui::StrokeKind::Inside);
                    painter.text(badge.center(), egui::Align2::CENTER_CENTER, glyph, chev_font.clone(), fg);
                }
            }

            if let Some(zone) = active_zone {
                let highlight_rect = if is_air {
                    egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x1, y1)).expand(4.0)
                } else {
                    match zone {
                        PowersZone::Left => egui::Rect::from_min_max(egui::pos2(x0, y0), egui::pos2(x0 + w * 0.30, y1)).expand(2.0),
                        PowersZone::Center => egui::Rect::from_min_max(egui::pos2(x0 + w * 0.28, y0), egui::pos2(x0 + w * 0.72, y1)).expand(3.0),
                        PowersZone::Right => egui::Rect::from_min_max(egui::pos2(x0 + w * 0.70, y0), egui::pos2(x1, y1)).expand(2.0),
                    }
                };
                let (fill, stroke) = if is_air {
                    (
                        rgba_opacity(110, 200, 255, 58, opacity),
                        rgba_opacity(185, 236, 255, 235, opacity),
                    )
                } else {
                    (
                        rgba_opacity(250, 212, 110, 58, opacity),
                        rgba_opacity(255, 232, 150, 235, opacity),
                    )
                };
                painter.rect(highlight_rect, 7.0, fill, egui::Stroke::new(2.0, stroke), egui::StrokeKind::Inside);
            }
        }
    }
}

#[inline]
fn rgba_opacity(r: u8, g: u8, b: u8, base_a: u8, opacity: f32) -> egui::Color32 {
    let a = ((base_a as f32) * opacity.clamp(Settings::TOUCH_OPACITY_MIN, Settings::TOUCH_OPACITY_MAX))
        .round()
        .clamp(0.0, 255.0) as u8;
    egui::Color32::from_rgba_unmultiplied(r, g, b, a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::SprintController;
    use crate::settings::SprintMode;

    fn pill_center(geom: &OverlayGeometry, kind: PillKind) -> (f32, f32) {
        let p = geom
            .pills
            .iter()
            .find(|p| p.kind == kind)
            .unwrap_or_else(|| panic!("expected pill {kind:?} to be present"));
        ((p.rect[0] + p.rect[2]) * 0.5, (p.rect[1] + p.rect[3]) * 0.5)
    }

    #[test]
    fn multitouch_stick_and_fire_aim_work_independently() {
        let mut overlay = TouchOverlay::default();
        let size = (960.0, 540.0);
        let cfg = TouchLayoutConfig::default();
        overlay.sync_state(true, size, GAME_ON_FOOT, cfg);
        let geom = OverlayGeometry::compute(size, GAME_ON_FOOT, &cfg);
        let t0 = Instant::now();

        // Touch down on left side anchors stick, touch down in fire ring starts firing.
        assert!(overlay.handle_pointer(1, TouchPhase::Started, (160.0, 360.0), t0));
        assert!(overlay.handle_pointer(2, TouchPhase::Started, geom.fire_ring_center, t0));

        // Drag left stick straight up beyond 92% threshold (sprint) while aiming right+up with right thumb.
        overlay.handle_pointer(1, TouchPhase::Moved, (160.0, 360.0 - geom.stick_radius), t0);
        overlay.handle_pointer(
            2,
            TouchPhase::Moved,
            (geom.fire_ring_center.0 + 40.0, geom.fire_ring_center.1 - 20.0),
            t0,
        );

        let mut input = InputState::default();
        let out = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut input);
        assert!(input.circle_y > 0.95, "left stick pushed up: {}", input.circle_y);
        assert!(out.stick_radial_sprint, ">=92% radial stick sets stick_radial_sprint");
        assert!(!out.sprint_pill_held, "radial stick must stay separate from Sprint toggle pill");
        assert!(input.buttons.contains(PadState::L), "fire ring holds L");
        let aim = out.aim.expect("right thumb drag emits aim contribution");
        assert_eq!(aim.mark, MOUSE_LOOK);
        assert!(aim.dx > 0.0 && aim.dy < 0.0);

        // Lifting right thumb keeps left stick steering intact.
        overlay.handle_pointer(2, TouchPhase::Ended, geom.fire_ring_center, t0);
        let mut input2 = InputState::default();
        let out2 = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut input2);
        assert!(input2.circle_y > 0.95);
        assert!(!input2.buttons.contains(PadState::L));
        assert!(out2.aim.is_none());

        // Lifting left thumb resets circle pad cleanly.
        overlay.handle_pointer(1, TouchPhase::Ended, (160.0, 280.0), t0);
        let mut input3 = InputState::default();
        let out3 = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut input3);
        assert_eq!((input3.circle_x, input3.circle_y), (0.0, 0.0));
        assert!(!out3.stick_radial_sprint);
        assert!(!out3.sprint_pill_held);
    }

    #[test]
    fn free_aim_drag_respects_fire_while_aiming_and_tap_melee() {
        let mut overlay = TouchOverlay::default();
        let cfg = TouchLayoutConfig::default();
        overlay.sync_state(true, (960.0, 540.0), GAME_ON_FOOT, cfg);
        let t0 = Instant::now();

        // Free-aim area in upper-right clear of fire ring and pills.
        let p0 = (640.0, 220.0);
        overlay.handle_pointer(7, TouchPhase::Started, p0, t0);
        overlay.handle_pointer(7, TouchPhase::Moved, (670.0, 230.0), t0);

        // With fire_while_aiming = true, dragging aims AND holds L.
        let mut input = InputState::default();
        let out = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut input);
        assert!(input.buttons.contains(PadState::L));
        assert!(out.aim.is_some());

        // With fire_while_aiming = false, dragging aims WITHOUT holding L.
        overlay.handle_pointer(7, TouchPhase::Moved, (690.0, 235.0), t0);
        let mut input_no_fire = InputState::default();
        let out_no_fire = overlay.apply_frame(
            GAME_ON_FOOT,
            &TouchAimSettings { fire_while_aiming: false, ..Default::default() },
            &mut input_no_fire,
        );
        assert!(!input_no_fire.buttons.contains(PadState::L));
        assert!(out_no_fire.aim.is_some());
        overlay.handle_pointer(7, TouchPhase::Ended, (690.0, 235.0), t0 + Duration::from_millis(300));

        // Quick tap triggers short melee/confirm L pulse without latching after expiry.
        overlay.handle_pointer(8, TouchPhase::Started, (640.0, 220.0), t0);
        overlay.handle_pointer(8, TouchPhase::Ended, (642.0, 221.0), t0 + Duration::from_millis(80));
        let mut tap_input = InputState::default();
        overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut tap_input);
        assert!(tap_input.buttons.contains(PadState::L));
    }

    #[test]
    fn pills_and_visibility_rules_behave_cleanly() {
        assert!(!TouchOverlay::should_show(TouchOverlayMode::Auto, false, false, false));
        assert!(!TouchOverlay::should_show(TouchOverlayMode::Auto, true, true, false));
        assert!(!TouchOverlay::should_show(TouchOverlayMode::Auto, true, false, true));
        assert!(TouchOverlay::should_show(TouchOverlayMode::Auto, true, false, false));
        assert!(TouchOverlay::should_show(TouchOverlayMode::AlwaysOn, true, true, false));
        assert!(!TouchOverlay::should_show(TouchOverlayMode::Off, true, false, false));

        let mut overlay = TouchOverlay::default();
        let size = (960.0, 540.0);
        let cfg = TouchLayoutConfig::default();
        overlay.sync_state(true, size, GAME_FLYING, cfg);
        let geom = OverlayGeometry::compute(size, GAME_FLYING, &cfg);
        let t0 = Instant::now();
        overlay.handle_pointer(10, TouchPhase::Started, pill_center(&geom, PillKind::Recenter), t0);
        overlay.handle_pointer(11, TouchPhase::Started, pill_center(&geom, PillKind::BottomPeek), t0);
        overlay.handle_pointer(12, TouchPhase::Started, pill_center(&geom, PillKind::PowerUse), t0);

        let mut input = InputState::default();
        let out = overlay.apply_frame(GAME_FLYING, &TouchAimSettings::default(), &mut input);
        assert!(out.bottom_peek_pressed);
        assert!(input.buttons.contains(PadState::DOWN));
        assert_eq!(out.aim.unwrap().mark, MOUSE_AIM_RECENTER);

        // Hiding resets any held pointers.
        overlay.sync_state(false, size, 0, cfg);
        assert!(!overlay.is_visible());
    }

    #[test]
    fn safe_area_cutout_insets_keep_all_controls_inside_safe_rect() {
        let size = (960.0, 440.0);
        let insets = [64.0, 30.0, 48.0, 26.0];
        let safe_x0 = insets[0];
        let safe_y0 = insets[1];
        let safe_x1 = size.0 - insets[2];
        let safe_y1 = size.1 - insets[3];

        for &(left_handed, separate_fire, scale) in &[
            (false, false, 1.0),
            (true, false, 1.0),
            (false, true, 1.35),
            (true, true, 1.50),
            (false, false, 0.65),
        ] {
            let cfg = TouchLayoutConfig {
                safe_insets: insets,
                scale,
                opacity: 0.75,
                left_handed,
                separate_fire,
                show_sprint_pill: true,
                show_free_cam_pill: true,
                powers_hud_rect: None,
            };
            for &mode in &[GAME_ON_FOOT, GAME_FLYING, GAME_VEHICLE] {
                let geom = OverlayGeometry::compute(size, mode, &cfg);
                assert_eq!(geom.safe_rect, [safe_x0, safe_y0, safe_x1, safe_y1]);

                // Stick circle stays completely clear of all four display cutouts.
                assert!(
                    geom.stick_default_center.0 - geom.stick_radius >= safe_x0 - 1e-3,
                    "stick left edge invaded cutout (lh={left_handed}, sf={separate_fire}, s={scale})"
                );
                assert!(
                    geom.stick_default_center.0 + geom.stick_radius <= safe_x1 + 1e-3,
                    "stick right edge invaded cutout"
                );
                assert!(
                    geom.stick_default_center.1 - geom.stick_radius >= safe_y0 - 1e-3,
                    "stick top edge invaded cutout"
                );
                assert!(
                    geom.stick_default_center.1 + geom.stick_radius <= safe_y1 + 1e-3,
                    "stick bottom edge invaded cutout"
                );

                // Fire ring stays completely clear of all four cutouts.
                assert!(geom.fire_ring_center.0 - geom.fire_ring_radius >= safe_x0 - 1e-3);
                assert!(geom.fire_ring_center.0 + geom.fire_ring_radius <= safe_x1 + 1e-3);
                assert!(geom.fire_ring_center.1 - geom.fire_ring_radius >= safe_y0 - 1e-3);
                assert!(geom.fire_ring_center.1 + geom.fire_ring_radius <= safe_y1 + 1e-3);

                // Every pill stays strictly inside safe_rect with positive dimensions.
                for pill in &geom.pills {
                    let [x0, y0, x1, y1] = pill.rect;
                    assert!(x1 > x0 && y1 > y0, "pill {:?} degenerate: {:?}", pill.kind, pill.rect);
                    assert!(
                        x0 >= safe_x0 - 1e-3 && x1 <= safe_x1 + 1e-3 && y0 >= safe_y0 - 1e-3 && y1 <= safe_y1 + 1e-3,
                        "pill {:?} ({:?}) invaded cutout safe_rect {:?}",
                        pill.kind,
                        pill.rect,
                        geom.safe_rect
                    );
                }
            }
        }
    }

    #[test]
    fn left_handed_layout_mirrors_pills_and_swaps_stick_and_aim_zones() {
        let size = (960.0, 540.0);
        let rh_cfg = TouchLayoutConfig {
            show_sprint_pill: true,
            show_free_cam_pill: true,
            ..Default::default()
        };
        let lh_cfg = TouchLayoutConfig {
            left_handed: true,
            ..rh_cfg
        };
        let rh = OverlayGeometry::compute(size, GAME_ON_FOOT, &rh_cfg);
        let lh = OverlayGeometry::compute(size, GAME_ON_FOOT, &lh_cfg);

        // Stick moves to right half, fire ring moves to left half.
        assert!(rh.stick_default_center.0 < size.0 * 0.5);
        assert!(lh.stick_default_center.0 > size.0 * 0.5);
        assert!(rh.fire_ring_center.0 > size.0 * 0.5);
        assert!(lh.fire_ring_center.0 < size.0 * 0.5);

        // Pause mirrors from top-left to top-right; Bottom/Recenter mirror from top-right to top-left.
        assert!(pill_center(&rh, PillKind::Pause).0 < size.0 * 0.5);
        assert!(pill_center(&lh, PillKind::Pause).0 > size.0 * 0.5);
        assert!(pill_center(&rh, PillKind::BottomPeek).0 > size.0 * 0.5);
        assert!(pill_center(&lh, PillKind::BottomPeek).0 < size.0 * 0.5);
        assert!(pill_center(&rh, PillKind::Sprint).0 > size.0 * 0.5);
        assert!(pill_center(&lh, PillKind::Sprint).0 < size.0 * 0.5);

        // Power strip stays in left-to-right `< Pwr | Use | Pwr >` order even when mirrored.
        assert!(pill_center(&lh, PillKind::PowerLeft).0 < pill_center(&lh, PillKind::PowerUse).0);
        assert!(pill_center(&lh, PillKind::PowerUse).0 < pill_center(&lh, PillKind::PowerRight).0);

        // Touch zones swap: touching right side drives stick, touching left side drives fire + aim.
        let mut overlay = TouchOverlay::default();
        overlay.sync_state(true, size, GAME_ON_FOOT, lh_cfg);
        let t0 = Instant::now();

        let right_stick_start = (size.0 - 150.0, 360.0);
        assert!(overlay.handle_pointer(1, TouchPhase::Started, right_stick_start, t0));
        assert!(overlay.handle_pointer(2, TouchPhase::Started, lh.fire_ring_center, t0));

        overlay.handle_pointer(1, TouchPhase::Moved, (right_stick_start.0 + lh.stick_radius, right_stick_start.1), t0);
        overlay.handle_pointer(
            2,
            TouchPhase::Moved,
            (lh.fire_ring_center.0 - 30.0, lh.fire_ring_center.1 + 15.0),
            t0,
        );

        let mut input = InputState::default();
        let out = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut input);
        assert!(input.circle_x > 0.95, "right-side stick steers circle_x: {}", input.circle_x);
        assert!(input.buttons.contains(PadState::L), "left-side fire ring fires L");
        let aim = out.aim.expect("left-side aim drag emits aim contribution");
        assert!(aim.dx < 0.0 && aim.dy > 0.0);
    }

    #[test]
    fn dedicated_sprint_pill_and_free_cam_toggle_pill_work_on_foot_and_reset() {
        let size = (960.0, 540.0);
        let cfg = TouchLayoutConfig {
            show_sprint_pill: true,
            show_free_cam_pill: true,
            ..Default::default()
        };
        let geom = OverlayGeometry::compute(size, GAME_ON_FOOT, &cfg);
        assert!(geom.pills.iter().any(|p| p.kind == PillKind::Sprint));
        assert!(geom.pills.iter().any(|p| p.kind == PillKind::FreeCam));

        // Sprint & FreeCam pills are on-foot only (hidden in Air and Vehicle modes).
        let air_geom = OverlayGeometry::compute(size, GAME_FLYING, &cfg);
        assert!(!air_geom.pills.iter().any(|p| matches!(p.kind, PillKind::Sprint | PillKind::FreeCam)));
        let veh_geom = OverlayGeometry::compute(size, GAME_VEHICLE, &cfg);
        assert!(!veh_geom.pills.iter().any(|p| matches!(p.kind, PillKind::Sprint | PillKind::FreeCam)));

        let mut overlay = TouchOverlay::default();
        overlay.sync_state(true, size, GAME_ON_FOOT, cfg);
        let t0 = Instant::now();

        // Holding Sprint pill sets `out.sprint_pill_held = true` and integrates with SprintController.
        let sprint_pt = pill_center(&geom, PillKind::Sprint);
        overlay.handle_pointer(20, TouchPhase::Started, sprint_pt, t0);
        let mut input = InputState::default();
        let out = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut input);
        assert!(out.sprint_pill_held);

        let mut sc = SprintController::default();
        let mut word = 0u32;
        let flip = sc.step(SprintMode::PersistentToggle, true, out.sprint_pill_held, true, &mut word);
        assert_eq!(flip, Some(true));
        assert_ne!(word & kiu_common::SPRINT_FLAG_ACTIVE, 0);

        overlay.handle_pointer(20, TouchPhase::Ended, sprint_pt, t0);
        let out_rel = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut InputState::default());
        assert!(!out_rel.sprint_pill_held);

        // Tapping Free Cam pill toggles on-foot MOUSE_LOOK_FREE and routes drag deltas to cam_dx/cam_dy without firing.
        let cam_pt = pill_center(&geom, PillKind::FreeCam);
        overlay.handle_pointer(21, TouchPhase::Started, cam_pt, t0);
        overlay.handle_pointer(21, TouchPhase::Ended, cam_pt, t0 + Duration::from_millis(60));
        assert!(overlay.free_cam_active());

        // Dragging aim zone while Free Cam is toggled emits MOUSE_LOOK_FREE with cam_dx/cam_dy and does NOT fire L.
        overlay.handle_pointer(22, TouchPhase::Started, (640.0, 220.0), t0);
        overlay.handle_pointer(22, TouchPhase::Moved, (680.0, 200.0), t0);
        let mut cam_input = InputState::default();
        let cam_out = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut cam_input);
        assert!(!cam_input.buttons.contains(PadState::L), "free-cam drag must not auto-fire");
        let aim = cam_out.aim.expect("free-cam drag emits aim contribution");
        assert_eq!(aim.mark, MOUSE_LOOK_FREE);
        assert_eq!((aim.dx, aim.dy), (0.0, 0.0));
        assert!(aim.cam_dx > 0.0 && aim.cam_dy < 0.0);
        overlay.handle_pointer(22, TouchPhase::Ended, (680.0, 200.0), t0 + Duration::from_millis(120));

        // Tapping Free Cam again turns it off cleanly.
        overlay.handle_pointer(23, TouchPhase::Started, cam_pt, t0);
        overlay.handle_pointer(23, TouchPhase::Ended, cam_pt, t0 + Duration::from_millis(60));
        assert!(!overlay.free_cam_active());

        // Re-enable Free Cam, then verify leaving on-foot battle (e.g. entering GAME_FLYING) auto-resets it.
        overlay.handle_pointer(24, TouchPhase::Started, cam_pt, t0);
        overlay.handle_pointer(24, TouchPhase::Ended, cam_pt, t0 + Duration::from_millis(60));
        assert!(overlay.free_cam_active());
        overlay.sync_state(true, size, GAME_FLYING, cfg);
        assert!(!overlay.free_cam_active(), "leaving on-foot must auto-reset free camera");
    }

    #[test]
    fn separate_fire_pill_and_pure_aim_drag_work_simultaneously() {
        let size = (960.0, 540.0);
        let cfg = TouchLayoutConfig {
            separate_fire: true,
            ..Default::default()
        };
        let geom = OverlayGeometry::compute(size, GAME_ON_FOOT, &cfg);
        let fire_pt = pill_center(&geom, PillKind::Fire);

        let mut overlay = TouchOverlay::default();
        overlay.sync_state(true, size, GAME_ON_FOOT, cfg);
        let t0 = Instant::now();

        // Dragging in the aim zone alone aims WITHOUT firing even if `fire_while_aiming` is true.
        overlay.handle_pointer(30, TouchPhase::Started, (640.0, 220.0), t0);
        overlay.handle_pointer(30, TouchPhase::Moved, (675.0, 210.0), t0);
        let mut pure_aim_input = InputState::default();
        let pure_aim_out = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut pure_aim_input);
        assert!(!pure_aim_input.buttons.contains(PadState::L), "separate_fire aim drag must NOT fire L");
        let aim1 = pure_aim_out.aim.expect("pure aim drag still emits aim contribution");
        assert_eq!(aim1.mark, MOUSE_LOOK);
        assert!(aim1.dx > 0.0 && aim1.dy < 0.0);

        // Simultaneously hold left stick (id 31) + Fire pill (id 32) while continuing aim drag (id 30).
        overlay.handle_pointer(31, TouchPhase::Started, (160.0, 360.0), t0);
        overlay.handle_pointer(31, TouchPhase::Moved, (160.0 + geom.stick_radius * 0.7, 360.0), t0);
        overlay.handle_pointer(32, TouchPhase::Started, fire_pt, t0);
        overlay.handle_pointer(30, TouchPhase::Moved, (705.0, 215.0), t0);

        let mut combo_input = InputState::default();
        let combo_out = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut combo_input);
        assert!(combo_input.circle_x > 0.5, "stick movement active");
        assert!(combo_input.buttons.contains(PadState::L), "dedicated Fire pill fires L");
        let aim2 = combo_out.aim.expect("simultaneous aim drag continues while firing");
        assert!(aim2.dx > 0.0 && aim2.dy > 0.0);

        // Releasing Fire pill stops L (after initial tap pulse expires) while aim drag keeps working.
        overlay.handle_pointer(32, TouchPhase::Ended, fire_pt, t0 + Duration::from_millis(100));
        for _ in 0..TAP_PULSE_FRAMES {
            overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut InputState::default());
        }
        overlay.handle_pointer(30, TouchPhase::Moved, (730.0, 220.0), t0 + Duration::from_millis(150));
        let mut after_release = InputState::default();
        let after_out = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut after_release);
        assert!(!after_release.buttons.contains(PadState::L), "L released after Fire pill lifted");
        assert!(after_out.aim.is_some(), "aim drag unaffected by lifting Fire pill");
    }

    #[test]
    fn pause_sends_3ds_start_and_menu_pill_opens_recomp_menu() {
        let size = (960.0, 540.0);
        let cfg = TouchLayoutConfig::default();
        let geom = OverlayGeometry::compute(size, GAME_ON_FOOT, &cfg);
        let mut overlay = TouchOverlay::default();
        overlay.sync_state(true, size, GAME_ON_FOOT, cfg);
        let t0 = Instant::now();

        // Tapping Pause sends real 3DS START (in-game KIU pause), NOT Recomp menu,
        // and the top-center bar stays strictly clear of top-left Health and top-right Score.
        let pause_pt = pill_center(&geom, PillKind::Pause);
        let menu_pt = pill_center(&geom, PillKind::Menu);
        assert!(pause_pt.0 > size.0 * 0.30 && pause_pt.0 < size.0 * 0.50, "Pause sits top-center: {pause_pt:?}");
        assert!(menu_pt.0 > size.0 * 0.35 && menu_pt.0 < size.0 * 0.55, "Menu sits top-center: {menu_pt:?}");
        overlay.handle_pointer(40, TouchPhase::Started, pause_pt, t0);
        overlay.handle_pointer(40, TouchPhase::Ended, pause_pt, t0 + Duration::from_millis(40));
        let mut input = InputState::default();
        let out = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut input);
        assert!(input.buttons.contains(PadState::START), "Pause pill must send 3DS START");
        assert!(!out.menu_pressed, "Pause pill must not open Recomp Settings menu");

        // Tapping Menu (`☰`) sets `menu_pressed` without sending START.
        for _ in 0..TAP_PULSE_FRAMES {
            overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut InputState::default());
        }
        overlay.handle_pointer(41, TouchPhase::Started, menu_pt, t0);
        overlay.handle_pointer(41, TouchPhase::Ended, menu_pt, t0 + Duration::from_millis(40));
        let mut input2 = InputState::default();
        let out2 = overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut input2);
        assert!(out2.menu_pressed, "Menu pill must open Recomp Settings menu");
        assert!(!input2.buttons.contains(PadState::START));
    }

    #[test]
    fn direct_touch_and_swipe_on_powers_hud_activates_and_scrolls() {
        let size = (960.0, 540.0);
        let hud_rect = [20.0, 82.0, 175.0, 128.0];
        let cfg = TouchLayoutConfig {
            powers_hud_rect: Some(hud_rect),
            ..Default::default()
        };
        let geom = OverlayGeometry::compute(size, GAME_ON_FOOT, &cfg);
        // Redundant bottom `< Pwr | Use | Pwr >` pills hide when live Powers HUD rect is active.
        assert!(!geom.pills.iter().any(|p| matches!(p.kind, PillKind::PowerLeft | PillKind::PowerUse | PillKind::PowerRight)));

        let mut overlay = TouchOverlay::default();
        overlay.sync_state(true, size, GAME_ON_FOOT, cfg);
        let t0 = Instant::now();

        // 1. Clean tap on center of Powers tablet activates the selected Power (`PadState::DOWN`) without moving stick.
        overlay.handle_pointer(50, TouchPhase::Started, (98.0, 105.0), t0);
        overlay.handle_pointer(50, TouchPhase::Ended, (100.0, 106.0), t0 + Duration::from_millis(60));
        let mut tap_in = InputState::default();
        overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut tap_in);
        assert!(tap_in.buttons.contains(PadState::DOWN), "center tap on Powers tablet activates Power");
        assert_eq!((tap_in.circle_x, tap_in.circle_y), (0.0, 0.0), "Powers tap must not steer left stick");

        // Drain pulse + gap.
        for _ in 0..(TAP_PULSE_FRAMES + POWER_PULSE_GAP_FRAMES + 1) {
            overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut InputState::default());
        }

        // 1b. Tap left ‹ edge scrolls Left (`PadState::LEFT`), tap right › edge scrolls Right (`PadState::RIGHT`).
        overlay.handle_pointer(55, TouchPhase::Started, (30.0, 105.0), t0);
        overlay.handle_pointer(55, TouchPhase::Ended, (30.0, 105.0), t0 + Duration::from_millis(50));
        let mut left_in = InputState::default();
        overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut left_in);
        assert!(left_in.buttons.contains(PadState::LEFT), "left-edge tap scrolls Powers Left");
        for _ in 0..(TAP_PULSE_FRAMES + POWER_PULSE_GAP_FRAMES + 1) {
            overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut InputState::default());
        }
        overlay.handle_pointer(56, TouchPhase::Started, (165.0, 105.0), t0);
        overlay.handle_pointer(56, TouchPhase::Ended, (165.0, 105.0), t0 + Duration::from_millis(50));
        let mut right_in = InputState::default();
        overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut right_in);
        assert!(right_in.buttons.contains(PadState::RIGHT), "right-edge tap scrolls Powers Right");
        for _ in 0..(TAP_PULSE_FRAMES + POWER_PULSE_GAP_FRAMES + 1) {
            overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut InputState::default());
        }

        // 1c. Asymmetric left cutout still keeps the top utility bar centered on physical screen center.
        let notch_geom = OverlayGeometry::compute(
            (1200.0, 540.0),
            GAME_ON_FOOT,
            &TouchLayoutConfig {
                safe_insets: [64.0, 0.0, 0.0, 0.0],
                ..Default::default()
            },
        );
        let top_min_x = notch_geom
            .pills
            .iter()
            .filter(|p| matches!(p.kind, PillKind::Pause | PillKind::Menu | PillKind::Recenter | PillKind::BottomPeek))
            .map(|p| p.rect[0])
            .fold(f32::INFINITY, f32::min);
        let top_max_x = notch_geom
            .pills
            .iter()
            .filter(|p| matches!(p.kind, PillKind::Pause | PillKind::Menu | PillKind::Recenter | PillKind::BottomPeek))
            .map(|p| p.rect[2])
            .fold(f32::NEG_INFINITY, f32::max);
        let bar_mid = (top_min_x + top_max_x) * 0.5;
        assert!((bar_mid - 600.0).abs() < 1.5, "top bar should be physically centered at 600.0, got {bar_mid}");

        // 2. Horizontal swipe left across Powers tablet queues two `PadState::RIGHT` scroll notches
        // and does NOT activate `PadState::DOWN` on release.
        overlay.handle_pointer(51, TouchPhase::Started, (150.0, 105.0), t0);
        overlay.handle_pointer(51, TouchPhase::Moved, (150.0 - POWERS_SWIPE_STEP_PT * 2.2, 106.0), t0);
        overlay.handle_pointer(51, TouchPhase::Ended, (150.0 - POWERS_SWIPE_STEP_PT * 2.2, 106.0), t0);

        let mut right_edges = 0u32;
        let mut prev_right = false;
        let mut saw_down = false;
        for _ in 0..20 {
            let mut f_in = InputState::default();
            overlay.apply_frame(GAME_ON_FOOT, &TouchAimSettings::default(), &mut f_in);
            let now_right = f_in.buttons.contains(PadState::RIGHT);
            if now_right && !prev_right {
                right_edges += 1;
            }
            prev_right = now_right;
            saw_down |= f_in.buttons.contains(PadState::DOWN);
        }
        assert_eq!(right_edges, 2, "two swipe steps must produce two distinct D-Pad Right pulses");
        assert!(!saw_down, "swiping Powers must not activate Power on release");

        // 3. In Air Combat, tapping the Special Attack Orbs triggers `PadState::DOWN` (Special Attack).
        overlay.sync_state(true, size, GAME_FLYING, cfg);
        overlay.handle_pointer(52, TouchPhase::Started, (80.0, 105.0), t0);
        overlay.handle_pointer(52, TouchPhase::Ended, (82.0, 105.0), t0 + Duration::from_millis(50));
        let mut air_in = InputState::default();
        overlay.apply_frame(GAME_FLYING, &TouchAimSettings::default(), &mut air_in);
        assert!(air_in.buttons.contains(PadState::DOWN), "tapping Air Special Orbs triggers Special Attack");
    }
}
