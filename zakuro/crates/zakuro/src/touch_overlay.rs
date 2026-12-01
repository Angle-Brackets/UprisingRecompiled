//! Android multi-touch battle overlay: independent pointer-ID virtual left stick,
//! right-thumb Fire+Aim ring + drag aim, and translucent battle action pills.
//!
//! Designed specifically for Kid Icarus: Uprising (`GAME_ON_FOOT`, `GAME_FLYING`,
//! `GAME_VEHICLE`): automatically hides in non-battle menus (so single-touch acts as a
//! direct 3DS bottom-screen stylus) and in `TouchOverlayMode::Auto` whenever a physical
//! controller is active.

use std::time::{Duration, Instant};

use winit::event::{Touch, TouchPhase};
use zakuro_core::services::hid::{InputState, PadState};

use crate::input::{
    AimContribution, GAME_FLYING, GAME_ON_FOOT, GAME_VEHICLE, MOUSE_AIM, MOUSE_AIM_RECENTER,
    MOUSE_LOOK, MOUSE_LOOK_RECENTER,
};
use crate::settings::TouchOverlayMode;

const LEFT_ZONE_SPLIT: f32 = 0.45;
const SPRINT_RADIAL_THRESHOLD: f32 = 0.92;
const AIM_DRAG_SLOP_PT: f32 = 5.0;
const TAP_MAX_TRAVEL_PT: f32 = 10.0;
const TAP_MAX_DURATION: Duration = Duration::from_millis(240);
const TAP_PULSE_FRAMES: u8 = 3;
/// Logical touch-point to KIU 320x240 bottom-screen delta conversion at default 0.3 aim speed.
const BASE_AIM_PX_PER_PT: f32 = 1.45;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PillKind {
    Pause,
    BottomPeek,
    Recenter,
    PowerLeft,
    PowerUse,
    PowerRight,
    VehicleSpecial,
    VehicleExit,
}

#[derive(Debug, Clone, Copy)]
pub struct PillButton {
    pub kind: PillKind,
    pub rect: [f32; 4], // [x0, y0, x1, y1] in logical points
    pub label: &'static str,
}

#[derive(Debug, Clone)]
pub struct OverlayGeometry {
    pub viewport: (f32, f32),
    pub stick_default_center: (f32, f32),
    pub stick_radius: f32,
    pub fire_ring_center: (f32, f32),
    pub fire_ring_radius: f32,
    pub pills: Vec<PillButton>,
}

impl OverlayGeometry {
    pub fn compute(logical_size: (f32, f32), in_vehicle: bool) -> Self {
        let w = logical_size.0.max(320.0);
        let h = logical_size.1.max(200.0);
        let min_dim = w.min(h);
        let stick_radius = (min_dim * 0.145).clamp(42.0, 68.0);
        let fire_ring_radius = (min_dim * 0.135).clamp(40.0, 64.0);
        let margin = (min_dim * 0.045).clamp(12.0, 24.0);

        let stick_default_center = (
            (margin + stick_radius * 1.35).min(w * 0.25),
            h - margin - stick_radius * 1.25,
        );
        let fire_ring_center = (
            (w - margin - fire_ring_radius * 1.35).max(w * 0.72),
            h - margin - fire_ring_radius * 1.25,
        );

        let pill_h = (min_dim * 0.075).clamp(26.0, 36.0);
        let pill_w = (pill_h * 2.35).clamp(62.0, 92.0);
        let gap = 8.0;

        let mut pills = Vec::with_capacity(8);
        // Top-left: Pause
        pills.push(PillButton {
            kind: PillKind::Pause,
            rect: [margin, margin, margin + pill_w, margin + pill_h],
            label: "Pause",
        });

        // Top-right: Recenter + Bottom Peek
        let peek_x0 = w - margin - pill_w;
        pills.push(PillButton {
            kind: PillKind::BottomPeek,
            rect: [peek_x0, margin, peek_x0 + pill_w, margin + pill_h],
            label: "Bottom",
        });
        let rec_x0 = peek_x0 - gap - pill_w * 1.05;
        pills.push(PillButton {
            kind: PillKind::Recenter,
            rect: [rec_x0, margin, peek_x0 - gap, margin + pill_h],
            label: "Recenter",
        });

        // Bottom-center power strip (away from left thumb stick & right fire ring)
        let small_w = (pill_h * 1.85).clamp(50.0, 74.0);
        let strip_w = small_w * 3.0 + gap * 2.0;
        let strip_x0 = ((w - strip_w) * 0.5).max(w * 0.32);
        let strip_y0 = h - margin - pill_h;
        pills.push(PillButton {
            kind: PillKind::PowerLeft,
            rect: [strip_x0, strip_y0, strip_x0 + small_w, strip_y0 + pill_h],
            label: "< Pwr",
        });
        pills.push(PillButton {
            kind: PillKind::PowerUse,
            rect: [
                strip_x0 + small_w + gap,
                strip_y0,
                strip_x0 + small_w * 2.0 + gap,
                strip_y0 + pill_h,
            ],
            label: "Use",
        });
        pills.push(PillButton {
            kind: PillKind::PowerRight,
            rect: [
                strip_x0 + (small_w + gap) * 2.0,
                strip_y0,
                strip_x0 + strip_w,
                strip_y0 + pill_h,
            ],
            label: "Pwr >",
        });

        if in_vehicle {
            let veh_y0 = fire_ring_center.1 - fire_ring_radius - gap - pill_h;
            let exit_x0 = w - margin - small_w;
            let act_x0 = exit_x0 - gap - small_w;
            pills.push(PillButton {
                kind: PillKind::VehicleSpecial,
                rect: [act_x0, veh_y0, act_x0 + small_w, veh_y0 + pill_h],
                label: "Boost",
            });
            pills.push(PillButton {
                kind: PillKind::VehicleExit,
                rect: [exit_x0, veh_y0, exit_x0 + small_w, veh_y0 + pill_h],
                label: "Exit",
            });
        }

        Self {
            viewport: (w, h),
            stick_default_center,
            stick_radius,
            fire_ring_center,
            fire_ring_radius,
            pills,
        }
    }

    #[inline]
    fn hit_pill(&self, pos: (f32, f32)) -> Option<PillKind> {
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

#[derive(Debug, Default)]
pub struct TouchFrameOutput {
    pub pause_pressed: bool,
    pub bottom_peek_pressed: bool,
    pub sprint_held: bool,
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
    in_vehicle: bool,
    left: Option<ActiveLeftStick>,
    right: Option<ActiveRightAim>,
    held_pills: Vec<(u64, PillKind)>,
    pending_aim_dx: f32,
    pending_aim_dy: f32,
    pending_recenter: bool,
    pending_pause: bool,
    pending_bottom_peek: bool,
    tap_fire_frames: u8,
    pending_power_pulse: Option<(PadState, u8)>,
    pending_vehicle_pulse: Option<((u16, u16), u8)>,
}

impl TouchOverlay {
    pub fn is_visible(&self) -> bool {
        self.visible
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

    /// Updates overlay visibility and screen geometry, cleanly releasing all active
    /// pointers if the overlay hides.
    pub fn sync_state(&mut self, visible: bool, logical_size: (f32, f32), game_mode: u32) {
        self.logical_size = (logical_size.0.max(320.0), logical_size.1.max(200.0));
        self.in_vehicle = game_mode == GAME_VEHICLE;
        if self.visible && !visible {
            self.reset();
        }
        self.visible = visible;
    }

    pub fn reset(&mut self) {
        self.left = None;
        self.right = None;
        self.held_pills.clear();
        self.pending_aim_dx = 0.0;
        self.pending_aim_dy = 0.0;
        self.pending_recenter = false;
        self.pending_pause = false;
        self.pending_bottom_peek = false;
        self.tap_fire_frames = 0;
        self.pending_power_pulse = None;
        self.pending_vehicle_pulse = None;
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
        let geom = OverlayGeometry::compute(self.logical_size, self.in_vehicle);
        match phase {
            TouchPhase::Started => {
                // 1. Check translucent edge/pill buttons first so pressing them never moves aim/stick.
                if let Some(kind) = geom.hit_pill(pos) {
                    self.held_pills.push((id, kind));
                    match kind {
                        PillKind::Pause => self.pending_pause = true,
                        PillKind::BottomPeek => self.pending_bottom_peek = true,
                        PillKind::Recenter => self.pending_recenter = true,
                        PillKind::PowerLeft => {
                            self.pending_power_pulse = Some((PadState::LEFT, TAP_PULSE_FRAMES));
                        }
                        PillKind::PowerUse => {
                            self.pending_power_pulse = Some((PadState::DOWN, TAP_PULSE_FRAMES));
                        }
                        PillKind::PowerRight => {
                            self.pending_power_pulse = Some((PadState::RIGHT, TAP_PULSE_FRAMES));
                        }
                        PillKind::VehicleSpecial => {
                            self.pending_vehicle_pulse = Some(((28, 212), TAP_PULSE_FRAMES));
                        }
                        PillKind::VehicleExit => {
                            self.pending_vehicle_pulse = Some(((86, 218), TAP_PULSE_FRAMES));
                        }
                    }
                    return true;
                }

                // 2. Left zone (~45%): floating virtual Circle Pad anchored at touch-down.
                if pos.0 < geom.viewport.0 * LEFT_ZONE_SPLIT && self.left.is_none() {
                    let r = geom.stick_radius;
                    let ax = pos.0.clamp(r + 8.0, geom.viewport.0 * LEFT_ZONE_SPLIT - r * 0.5);
                    let ay = pos.1.clamp(r + 8.0, geom.viewport.1 - r - 8.0);
                    self.left = Some(ActiveLeftStick {
                        id,
                        anchor: (ax, ay),
                        current: pos,
                        vector: (0.0, 0.0),
                        sprint: false,
                    });
                    return true;
                }

                // 3. Right zone (~55%): Fire+Aim ring OR free-aim drag/tap zone.
                if pos.0 >= geom.viewport.0 * LEFT_ZONE_SPLIT && self.right.is_none() {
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
    /// and returns touch `AimContribution` + Pause / Bottom Peek / Sprint flags.
    pub fn apply_frame(
        &mut self,
        game_mode: u32,
        aim_settings: &TouchAimSettings,
        input: &mut InputState,
    ) -> TouchFrameOutput {
        let mut out = TouchFrameOutput {
            pause_pressed: std::mem::take(&mut self.pending_pause),
            bottom_peek_pressed: std::mem::take(&mut self.pending_bottom_peek),
            sprint_held: false,
            aim: None,
        };
        if !self.visible {
            return out;
        }

        // Left virtual Circle Pad
        if let Some(stick) = self.left {
            let mag = stick.vector.0.hypot(stick.vector.1);
            if mag > 0.04 {
                if input.circle_x == 0.0 && input.circle_y == 0.0 {
                    input.circle_x = stick.vector.0.clamp(-1.0, 1.0);
                    input.circle_y = stick.vector.1.clamp(-1.0, 1.0);
                }
            }
            if game_mode == GAME_ON_FOOT && stick.sprint {
                out.sprint_held = true;
            }
        }

        // Held edge pills + brief D-pad / vehicle tap pulses
        if self.pill_held(PillKind::PowerLeft) {
            input.buttons.insert(PadState::LEFT);
        }
        if self.pill_held(PillKind::PowerUse) {
            input.buttons.insert(PadState::DOWN);
        }
        if self.pill_held(PillKind::PowerRight) {
            input.buttons.insert(PadState::RIGHT);
        }
        if let Some((btn, rem)) = self.pending_power_pulse {
            input.buttons.insert(btn);
            self.pending_power_pulse = (rem > 1).then_some((btn, rem - 1));
        }
        if let Some((pos, rem)) = self.pending_vehicle_pulse {
            input.touch = Some(pos);
            self.pending_vehicle_pulse = (rem > 1).then_some((pos, rem - 1));
        }

        // Right-thumb Fire (`PadState::L`): active when holding inside the Fire+Aim ring,
        // dragging on free-aim when `fire_while_aiming` is enabled, or brief quick-tap pulse.
        let ring_firing = self.right.is_some_and(|r| r.started_in_fire_ring);
        let drag_firing = aim_settings.fire_while_aiming && self.right.is_some_and(|r| r.dragging);
        let tap_firing = if self.tap_fire_frames > 0 {
            self.tap_fire_frames -= 1;
            true
        } else {
            false
        };
        if ring_firing || drag_firing || tap_firing {
            input.buttons.insert(PadState::L);
        }

        // Aim delta & Recenter -> KIU AimContribution (`MAM1`/`MLK1`)
        let raw_dx = std::mem::take(&mut self.pending_aim_dx);
        let raw_dy = std::mem::take(&mut self.pending_aim_dy);
        let recenter = std::mem::take(&mut self.pending_recenter);

        if game_mode != 0 && (raw_dx != 0.0 || raw_dy != 0.0 || recenter) {
            let is_air = game_mode == GAME_FLYING;
            let (speed, ix, iy) = if is_air {
                (aim_settings.air_speed, aim_settings.invert_air_x, aim_settings.invert_air_y)
            } else {
                (aim_settings.land_speed, aim_settings.invert_land_x, aim_settings.invert_land_y)
            };
            let sens = (speed / 0.3).clamp(0.25, 3.0) * BASE_AIM_PX_PER_PT;
            let dx = raw_dx * sens * if ix { -1.0 } else { 1.0 };
            let dy = raw_dy * sens * if iy { -1.0 } else { 1.0 };
            let mark = match (is_air, recenter) {
                (true, true) => MOUSE_AIM_RECENTER,
                (true, false) => MOUSE_AIM,
                (false, true) => MOUSE_LOOK_RECENTER,
                (false, false) => MOUSE_LOOK,
            };
            out.aim = Some(AimContribution {
                mark,
                dx,
                dy,
                cam_dx: 0.0,
                cam_dy: 0.0,
            });
        }

        out
    }

    /// Renders translucent virtual controls using egui's background/foreground painter.
    pub fn draw(&self, ctx: &egui::Context, game_mode: u32, bottom_peeking: bool) {
        if !self.visible {
            return;
        }
        let geom = OverlayGeometry::compute(self.logical_size, game_mode == GAME_VEHICLE);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("android_touch_overlay"),
        ));

        // 1. Virtual Left Stick
        let (stick_center, stick_active) = match self.left {
            Some(s) => (s.anchor, true),
            None => (geom.stick_default_center, false),
        };
        let fill_alpha = if stick_active { 46 } else { 24 };
        let stroke_alpha = if stick_active { 160 } else { 85 };
        let center_p = egui::pos2(stick_center.0, stick_center.1);
        painter.circle(
            center_p,
            geom.stick_radius,
            egui::Color32::from_rgba_unmultiplied(18, 22, 32, fill_alpha),
            egui::Stroke::new(2.0, egui::Color32::from_rgba_unmultiplied(235, 240, 250, stroke_alpha)),
        );
        let knob_offset = if let Some(s) = self.left {
            // Recall stick.vector.1 is +y up; screen +y is down.
            egui::vec2(s.vector.0 * geom.stick_radius * 0.65, -s.vector.1 * geom.stick_radius * 0.65)
        } else {
            egui::vec2(0.0, 0.0)
        };
        let knob_color = if self.left.is_some_and(|s| s.sprint) {
            egui::Color32::from_rgba_unmultiplied(120, 215, 255, 190)
        } else {
            egui::Color32::from_rgba_unmultiplied(240, 245, 255, if stick_active { 175 } else { 95 })
        };
        painter.circle_filled(center_p + knob_offset, geom.stick_radius * 0.38, knob_color);

        // 2. Right-thumb Fire + Aim Ring
        let ring_firing = self.right.is_some_and(|r| r.started_in_fire_ring);
        let ring_center = egui::pos2(geom.fire_ring_center.0, geom.fire_ring_center.1);
        let ring_fill = if ring_firing {
            egui::Color32::from_rgba_unmultiplied(255, 130, 80, 72)
        } else {
            egui::Color32::from_rgba_unmultiplied(18, 22, 32, 28)
        };
        let ring_stroke = if ring_firing {
            egui::Color32::from_rgba_unmultiplied(255, 190, 120, 210)
        } else {
            egui::Color32::from_rgba_unmultiplied(235, 240, 250, 100)
        };
        painter.circle(ring_center, geom.fire_ring_radius, ring_fill, egui::Stroke::new(2.2, ring_stroke));
        painter.text(
            ring_center,
            egui::Align2::CENTER_CENTER,
            "FIRE\nAIM",
            egui::FontId::proportional(11.5),
            egui::Color32::from_rgba_unmultiplied(245, 248, 255, if ring_firing { 235 } else { 150 }),
        );

        // 3. Translucent action/power/peek pills
        for pill in &geom.pills {
            let held = self.pill_held(pill.kind)
                || (pill.kind == PillKind::BottomPeek && bottom_peeking);
            let rect = egui::Rect::from_min_max(
                egui::pos2(pill.rect[0], pill.rect[1]),
                egui::pos2(pill.rect[2], pill.rect[3]),
            );
            let bg = if held {
                egui::Color32::from_rgba_unmultiplied(90, 170, 255, 125)
            } else {
                egui::Color32::from_rgba_unmultiplied(20, 24, 34, 88)
            };
            let border = egui::Color32::from_rgba_unmultiplied(230, 236, 248, if held { 220 } else { 95 });
            painter.rect(rect, 9.0, bg, egui::Stroke::new(1.2, border), egui::StrokeKind::Inside);
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                pill.label,
                egui::FontId::proportional(12.0),
                egui::Color32::from_rgba_unmultiplied(245, 248, 255, 220),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multitouch_stick_and_fire_aim_work_independently() {
        let mut overlay = TouchOverlay::default();
        let size = (960.0, 540.0);
        overlay.sync_state(true, size, GAME_ON_FOOT);
        let geom = OverlayGeometry::compute(size, false);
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
        assert!(out.sprint_held, ">=92% radial stick triggers sprint/dodge");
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
        assert!(!out3.sprint_held);
    }

    #[test]
    fn free_aim_drag_respects_fire_while_aiming_and_tap_melee() {
        let mut overlay = TouchOverlay::default();
        overlay.sync_state(true, (960.0, 540.0), GAME_ON_FOOT);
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
        overlay.sync_state(true, size, GAME_FLYING);
        let geom = OverlayGeometry::compute(size, false);
        let pill_center = |k: PillKind| {
            let p = geom.pills.iter().find(|p| p.kind == k).unwrap();
            ((p.rect[0] + p.rect[2]) * 0.5, (p.rect[1] + p.rect[3]) * 0.5)
        };
        let t0 = Instant::now();
        overlay.handle_pointer(10, TouchPhase::Started, pill_center(PillKind::Recenter), t0);
        overlay.handle_pointer(11, TouchPhase::Started, pill_center(PillKind::BottomPeek), t0);
        overlay.handle_pointer(12, TouchPhase::Started, pill_center(PillKind::PowerUse), t0);

        let mut input = InputState::default();
        let out = overlay.apply_frame(GAME_FLYING, &TouchAimSettings::default(), &mut input);
        assert!(out.bottom_peek_pressed);
        assert!(input.buttons.contains(PadState::DOWN));
        assert_eq!(out.aim.unwrap().mark, MOUSE_AIM_RECENTER);

        // Hiding resets any held pointers.
        overlay.sync_state(false, size, 0);
        assert!(!overlay.is_visible());
    }
}
