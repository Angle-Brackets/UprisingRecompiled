//! A pointer the controller's gyro moves over the game's menus, the way a mouse does: it lives
//! in window pixels, so it maps to the touch screen through the same path as the mouse cursor.

use crate::gyro::GyroDelta;

/// turning that sweeps the pointer over the window's full height (40 degrees).
const TURNS_PER_HEIGHT: f32 = 40.0 / 360.0;
/// turning slower than this (degrees a second) is a resting hand or sensor drift, not pointing.
const STILL_DEG_PER_S: f32 = 2.0;
/// pointing (a fraction of the window height) that brings a hidden pointer back.
const WAKE_FRACTION: f32 = 0.05;
/// frames without pointing before the pointer hides (8 s).
const IDLE_FRAMES: u32 = 480;
/// how a frame's gyro delta is turned into a rate (the game runs at 60 frames a second).
const FRAMES_PER_S: f32 = 60.0;

#[derive(Debug, Default)]
pub struct GyroPointer {
    /// where it is, in window pixels; none while hidden.
    pos: Option<(f32, f32)>,
    /// pointing gathered while hidden, toward waking.
    wake: f32,
    /// frames since it last moved.
    idle: u32,
    recenter_held: bool,
}

impl GyroPointer {
    pub fn position(&self) -> Option<(f32, f32)> {
        self.pos
    }

    pub fn hide(&mut self) {
        self.pos = None;
        self.wake = 0.0;
        self.idle = 0;
    }

    /// Moves the pointer by one frame of gyro turning in a `size` window. `recenter` is the
    /// recenter button held. Returns whether the pointer moved (or appeared).
    pub fn update(&mut self, delta: GyroDelta, size: (f32, f32), speed: f32, recenter: bool) -> bool {
        let (w, h) = (size.0.max(1.0), size.1.max(1.0));
        let center = (w * 0.5, h * 0.5);
        let recenter_now = recenter && !self.recenter_held;
        self.recenter_held = recenter;
        if recenter_now {
            self.pos = Some(center);
            self.wake = 0.0;
            self.idle = 0;
            return true;
        }

        let (yaw, pitch) = (delta.yaw_right_turns, delta.pitch_up_turns);
        let rate = yaw.hypot(pitch) * 360.0 * FRAMES_PER_S;
        let (dx, dy) = if rate.is_finite() && rate >= STILL_DEG_PER_S {
            let px_per_turn = h / TURNS_PER_HEIGHT * speed.clamp(0.2, 3.0);
            (yaw * px_per_turn, -pitch * px_per_turn)
        } else {
            (0.0, 0.0)
        };
        let moved = dx != 0.0 || dy != 0.0;

        let Some((x, y)) = self.pos else {
            self.wake = if moved { self.wake + dx.hypot(dy) } else { self.wake * 0.9 };
            if self.wake >= h * WAKE_FRACTION {
                self.pos = Some(center);
                self.wake = 0.0;
                self.idle = 0;
                return true;
            }
            return false;
        };
        if moved {
            self.pos = Some(((x + dx).clamp(0.0, w - 1.0), (y + dy).clamp(0.0, h - 1.0)));
            self.idle = 0;
        } else {
            self.idle += 1;
            if self.idle > IDLE_FRAMES {
                self.hide();
            } else {
                self.pos = Some((x.clamp(0.0, w - 1.0), y.clamp(0.0, h - 1.0)));
            }
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: (f32, f32) = (1280.0, 720.0);

    fn turn(yaw_deg: f32, pitch_deg: f32) -> GyroDelta {
        GyroDelta { yaw_right_turns: yaw_deg / 360.0, pitch_up_turns: pitch_deg / 360.0 }
    }

    #[test]
    fn it_appears_in_the_middle_once_the_controller_points() {
        let mut pointer = GyroPointer::default();
        assert_eq!(pointer.position(), None);
        // one degree is 18 px here, two frames of it pass the 36 px wake distance
        assert!(!pointer.update(turn(1.0, 0.0), WINDOW, 1.0, false));
        assert!(pointer.update(turn(1.0, 0.0), WINDOW, 1.0, false));
        assert_eq!(pointer.position(), Some((640.0, 360.0)));
    }

    #[test]
    fn drift_and_a_resting_hand_never_move_or_wake_it() {
        let mut pointer = GyroPointer::default();
        // 1.5 degrees a second, for a minute
        for _ in 0..3600 {
            assert!(!pointer.update(turn(0.025, 0.0), WINDOW, 1.0, false));
        }
        assert_eq!(pointer.position(), None);
        pointer.update(turn(0.0, 0.0), WINDOW, 1.0, true);
        for _ in 0..60 {
            pointer.update(turn(0.0, -0.025), WINDOW, 1.0, false);
        }
        assert_eq!(pointer.position(), Some((640.0, 360.0)));
    }

    #[test]
    fn turning_right_and_tilting_up_move_it_right_and_up_within_the_window() {
        let mut pointer = GyroPointer::default();
        pointer.update(turn(0.0, 0.0), WINDOW, 1.0, true);
        pointer.update(turn(0.0, 0.0), WINDOW, 1.0, false);
        // 10 degrees is a quarter of the height
        pointer.update(turn(10.0, 10.0), WINDOW, 1.0, false);
        let (x, y) = pointer.position().unwrap();
        assert!((x - 820.0).abs() < 0.01 && (y - 180.0).abs() < 0.01, "{x}, {y}");
        pointer.update(turn(90.0, -90.0), WINDOW, 1.0, false);
        assert_eq!(pointer.position(), Some((1279.0, 719.0)));
    }

    #[test]
    fn it_hides_when_left_alone_and_recenters_on_the_button() {
        let mut pointer = GyroPointer::default();
        assert!(pointer.update(turn(0.0, 0.0), WINDOW, 1.0, true));
        // held, not pressed again
        assert!(!pointer.update(turn(0.0, 0.0), WINDOW, 1.0, true));
        pointer.update(turn(5.0, 0.0), WINDOW, 1.0, false);
        for _ in 0..=IDLE_FRAMES {
            pointer.update(turn(0.0, 0.0), WINDOW, 1.0, false);
        }
        assert_eq!(pointer.position(), None);
        assert!(pointer.update(turn(0.0, 0.0), WINDOW, 1.0, true));
        assert_eq!(pointer.position(), Some((640.0, 360.0)));
    }

    #[test]
    fn shrinking_the_window_clamps_a_stationary_pointer() {
        let mut pointer = GyroPointer::default();
        pointer.update(turn(0.0, 0.0), WINDOW, 1.0, true);
        pointer.update(turn(0.0, 0.0), WINDOW, 1.0, false);
        pointer.update(turn(90.0, -90.0), WINDOW, 1.0, false);
        assert_eq!(pointer.position(), Some((1279.0, 719.0)));
        pointer.update(turn(0.0, 0.0), (640.0, 480.0), 1.0, false);
        assert_eq!(pointer.position(), Some((639.0, 479.0)));
    }
}
