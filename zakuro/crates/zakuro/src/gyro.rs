//! Native PC controller gyro (IMU) and Windows HID gamepad input via `hidapi`.
//!
//! Supports Sony DualSense / DualSense Edge, DualShock 4, Nintendo Switch Pro
//! Controller (including 8BitDo controllers in Switch mode), and Valve Steam Deck
//! on Windows, Linux (`hidraw`), and macOS.
//! Runs on a lightweight background thread so high-rate HID/IMU packets (60–1000 Hz)
//! are cleanly integrated with zero dropped motion and zero frame-time stalls.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gilrs::Button;

const SONY_VID: u16 = 0x054C;
const NINTENDO_VID: u16 = 0x057E;
const VALVE_VID: u16 = 0x28DE;
const TRIGGER_BYTE_THRESHOLD: u8 = 102; // ~40% pull, matching gamepad::TRIGGER_THRESHOLD

/// Compact bitmask of standard `gilrs::Button` states decoded from native HID reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HidButtons(pub u32);

impl HidButtons {
    pub const ALL_BUTTONS: [Button; 17] = [
        Button::South,
        Button::East,
        Button::North,
        Button::West,
        Button::LeftTrigger,
        Button::RightTrigger,
        Button::LeftTrigger2,
        Button::RightTrigger2,
        Button::Select,
        Button::Start,
        Button::Mode,
        Button::LeftThumb,
        Button::RightThumb,
        Button::DPadUp,
        Button::DPadDown,
        Button::DPadLeft,
        Button::DPadRight,
    ];

    #[inline]
    fn bit_for(button: Button) -> Option<u32> {
        let idx = match button {
            Button::South => 0,
            Button::East => 1,
            Button::North => 2,
            Button::West => 3,
            Button::LeftTrigger => 4,
            Button::RightTrigger => 5,
            Button::LeftTrigger2 => 6,
            Button::RightTrigger2 => 7,
            Button::Select => 8,
            Button::Start => 9,
            Button::Mode => 10,
            Button::LeftThumb => 11,
            Button::RightThumb => 12,
            Button::DPadUp => 13,
            Button::DPadDown => 14,
            Button::DPadLeft => 15,
            Button::DPadRight => 16,
            _ => return None,
        };
        Some(1u32 << idx)
    }

    #[inline]
    pub fn set(&mut self, button: Button, pressed: bool) {
        if let Some(bit) = Self::bit_for(button) {
            if pressed {
                self.0 |= bit;
            } else {
                self.0 &= !bit;
            }
        }
    }

    #[inline]
    pub fn contains(self, button: Button) -> bool {
        Self::bit_for(button).is_some_and(|bit| (self.0 & bit) != 0)
    }

    /// Buttons newly pressed relative to `prev`.
    pub fn rising_edges(self, prev: HidButtons) -> Vec<Button> {
        let newly = self.0 & !prev.0;
        if newly == 0 {
            return Vec::new();
        }
        Self::ALL_BUTTONS
            .into_iter()
            .filter(|&btn| Self::bit_for(btn).is_some_and(|bit| (newly & bit) != 0))
            .collect()
    }
}

/// Live buttons and sticks decoded directly from a DualSense, DualShock 4, or Switch Pro /
/// 8BitDo Switch-mode HID report (used on Windows where WGI `RawGameController` drops wired
/// DualSense input and misreads Switch Pro `0x30` full-mode stick reports).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HidGamepadState {
    pub vid: u16,
    pub pid: u16,
    pub name: String,
    pub buttons: HidButtons,
    /// Left stick `(x, y)` in `[-1.0, 1.0]` (`+x` right, `+y` up).
    pub left_stick: (f32, f32),
    /// Right stick `(x, y)` in `[-1.0, 1.0]` (`+x` right, `+y` up).
    pub right_stick: (f32, f32),
}

/// Dynamic center + asymmetric per-side span calibration for Nintendo Switch Pro / 8BitDo Switch-mode 12-bit sticks.
#[derive(Debug, Clone, Copy)]
pub struct SwitchStickCalib {
    left_initialized: bool,
    right_initialized: bool,
    left_center: (f32, f32),
    right_center: (f32, f32),
    left_neg_span: (f32, f32),
    left_pos_span: (f32, f32),
    right_neg_span: (f32, f32),
    right_pos_span: (f32, f32),
}

impl Default for SwitchStickCalib {
    fn default() -> Self {
        Self {
            left_initialized: false,
            right_initialized: false,
            left_center: (2048.0, 2048.0),
            right_center: (2048.0, 2048.0),
            left_neg_span: (1350.0, 1350.0),
            left_pos_span: (1350.0, 1350.0),
            right_neg_span: (1350.0, 1350.0),
            right_pos_span: (1350.0, 1350.0),
        }
    }
}

impl SwitchStickCalib {
    #[inline]
    fn is_sane_sample(x: u16, y: u16) -> bool {
        // Reject uninitialized all-zero or saturated all-1s packets at USB/BT bringup.
        !((x == 0 && y == 0) || (x == 4095 && y == 4095))
    }

    #[inline]
    fn normalize_axis(delta: f32, neg_span: &mut f32, pos_span: &mut f32) -> f32 {
        if delta < 0.0 {
            *neg_span = neg_span.max(-delta).min(1850.0);
            (delta / *neg_span).clamp(-1.0, 1.0)
        } else {
            *pos_span = pos_span.max(delta).min(1850.0);
            (delta / *pos_span).clamp(-1.0, 1.0)
        }
    }

    fn normalize(&mut self, lx: u16, ly: u16, rx: u16, ry: u16) -> ((f32, f32), (f32, f32)) {
        let left = if Self::is_sane_sample(lx, ly) {
            let (lx_f, ly_f) = (lx as f32, ly as f32);
            if !self.left_initialized && (1500.0..=2600.0).contains(&lx_f) && (1500.0..=2600.0).contains(&ly_f) {
                self.left_center = (lx_f, ly_f);
                self.left_initialized = true;
            }
            let dlx = lx_f - self.left_center.0;
            let dly = ly_f - self.left_center.1;
            (
                Self::normalize_axis(dlx, &mut self.left_neg_span.0, &mut self.left_pos_span.0),
                Self::normalize_axis(dly, &mut self.left_neg_span.1, &mut self.left_pos_span.1),
            )
        } else {
            (0.0, 0.0)
        };

        let right = if Self::is_sane_sample(rx, ry) {
            let (rx_f, ry_f) = (rx as f32, ry as f32);
            if !self.right_initialized && (1500.0..=2600.0).contains(&rx_f) && (1500.0..=2600.0).contains(&ry_f) {
                self.right_center = (rx_f, ry_f);
                self.right_initialized = true;
            }
            let drx = rx_f - self.right_center.0;
            let dry = ry_f - self.right_center.1;
            (
                Self::normalize_axis(drx, &mut self.right_neg_span.0, &mut self.right_pos_span.0),
                Self::normalize_axis(dry, &mut self.right_neg_span.1, &mut self.right_pos_span.1),
            )
        } else {
            (0.0, 0.0)
        };

        (left, right)
    }
}

/// Standard Bosch BMI055 / BMI270 ±2000 deg/s sensitivity (DS4, DualSense, Steam Deck).
const SONY_DPS_PER_LSB: f32 = 2000.0 / 32768.0;
/// Nintendo Switch Pro LSM6DS3 ±2000 deg/s sensitivity (70 mdps / LSB).
const SWITCH_PRO_DPS_PER_LSB: f32 = 0.070;

/// Player-space roll-to-yaw blend so aiming stays intuitive whether holding the pad flat or tilted.
const ROLL_BLEND: f32 = 0.35;
/// Radial deadband in turns/sec (`0.0025` turns/s = `0.9 deg/s`, matching Switch `aim.rs`).
const GYRO_DEAD_ZONE_TURNS_PER_SEC: f32 = 0.0025;
/// Maximum raw rate (deg/s) considered stationary for automatic zero-drift calibration.
const CALIB_MAX_DPS: f32 = 12.0;
/// Minimum stationary samples AND elapsed duration (seconds) for initial calibration so
/// 60 Hz (Switch Pro) and 250–1000 Hz (Steam Deck / DualSense) controllers calibrate evenly.
const CALIB_MIN_SAMPLES: u32 = 30;
const CALIB_MIN_SECS: f32 = 0.45;
/// Gentle online drift-tracking threshold (deg/s) when resting on a desk or held still.
const DRIFT_TRACK_DPS: f32 = 1.8;
/// Online drift-tracking time constant (seconds) so high-rate pads don't eat slow tracking.
const DRIFT_TRACK_TAU_SECS: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GyroKind {
    DualSense,
    DualShock4,
    SwitchPro,
    SteamDeck,
}

impl GyroKind {
    pub fn display_name(self) -> &'static str {
        match self {
            GyroKind::DualSense => "DualSense",
            GyroKind::DualShock4 => "DualShock 4",
            GyroKind::SwitchPro => "Switch Pro Controller",
            GyroKind::SteamDeck => "Steam Deck",
        }
    }
}

pub fn identify_device(vid: u16, pid: u16) -> Option<GyroKind> {
    match (vid, pid) {
        (SONY_VID, 0x0CE6 | 0x0DF2) => Some(GyroKind::DualSense),
        (SONY_VID, 0x05C4 | 0x09CC | 0x0BA0) => Some(GyroKind::DualShock4),
        (NINTENDO_VID, 0x2009) => Some(GyroKind::SwitchPro),
        (VALVE_VID, 0x1205 | 0x12FE) => Some(GyroKind::SteamDeck),
        _ => None,
    }
}

/// Integrated gyro turns (`+yaw_right` turns right, `+pitch_up` aims up) accumulated since last drain.
#[derive(Debug, Clone, Copy, Default)]
pub struct GyroDelta {
    /// Integrated horizontal rotation in full turns (`1.0` = 360° right).
    pub yaw_right_turns: f32,
    /// Integrated vertical rotation in full turns (`1.0` = 360° up).
    pub pitch_up_turns: f32,
}

#[derive(Default)]
struct SharedState {
    device_name: Option<String>,
    gamepad: Option<HidGamepadState>,
    yaw_turns: f32,
    pitch_turns: f32,
    recalibrate: bool,
}

/// Manages background HID gyro (and on Windows, native HID gamepad) polling for supported PC controllers.
pub struct GyroReader {
    shared: Arc<Mutex<SharedState>>,
    stop: Arc<AtomicBool>,
    gyro_enabled: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl GyroReader {
    pub fn start() -> Self {
        let shared = Arc::new(Mutex::new(SharedState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let gyro_enabled = Arc::new(AtomicBool::new(true));
        let shared_bg = Arc::clone(&shared);
        let stop_bg = Arc::clone(&stop);
        let enabled_bg = Arc::clone(&gyro_enabled);
        let thread = thread::Builder::new()
            .name("zakuro-gyro".into())
            .spawn(move || poll_loop(shared_bg, stop_bg, enabled_bg))
            .ok();
        Self { shared, stop, gyro_enabled, thread }
    }

    /// Updates whether the user has gyro aiming enabled (prevents Steam Deck IMU wake-up
    /// feature reports from firing when the player explicitly turned gyro off).
    pub fn set_enabled(&self, enabled: bool) {
        self.gyro_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Name of the active gyro-capable HID controller, if one is connected and streaming.
    pub fn active_device(&self) -> Option<String> {
        self.shared.lock().ok().and_then(|s| s.device_name.clone())
    }

    /// Latest buttons & stick axes decoded from the connected HID controller, if streaming.
    pub fn gamepad_state(&self) -> Option<HidGamepadState> {
        self.shared.lock().ok().and_then(|s| s.gamepad.clone())
    }

    /// Requests immediate zero-bias recalibration (call when user clicks "Calibrate Gyro").
    pub fn recalibrate(&self) {
        if let Ok(mut s) = self.shared.lock() {
            s.recalibrate = true;
            s.yaw_turns = 0.0;
            s.pitch_turns = 0.0;
        }
    }

    /// Drains accumulated gyro turns since the previous frame.
    pub fn take_delta(&self) -> GyroDelta {
        let Ok(mut s) = self.shared.lock() else {
            return GyroDelta::default();
        };
        let delta = GyroDelta {
            yaw_right_turns: s.yaw_turns,
            pitch_up_turns: s.pitch_turns,
        };
        s.yaw_turns = 0.0;
        s.pitch_turns = 0.0;
        delta
    }
}

impl Drop for GyroReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn apply_sony_hat(buttons: &mut HidButtons, hat: u8) {
    let (up, right, down, left) = match hat & 0x0F {
        0 => (true, false, false, false),
        1 => (true, true, false, false),
        2 => (false, true, false, false),
        3 => (false, true, true, false),
        4 => (false, false, true, false),
        5 => (false, false, true, true),
        6 => (false, false, false, true),
        7 => (true, false, false, true),
        _ => (false, false, false, false),
    };
    buttons.set(Button::DPadUp, up);
    buttons.set(Button::DPadRight, right);
    buttons.set(Button::DPadDown, down);
    buttons.set(Button::DPadLeft, left);
}

#[inline]
fn norm_u8_x(v: u8) -> f32 {
    ((v as f32 - 127.5) / 127.5).clamp(-1.0, 1.0)
}

#[inline]
fn norm_u8_y_up(v: u8) -> f32 {
    // Standard HID / Sony sticks report 0 = UP, 255 = DOWN; convert to +1.0 = UP, -1.0 = DOWN.
    -((v as f32 - 127.5) / 127.5).clamp(-1.0, 1.0)
}

fn decode_sony_common(
    lx: u8,
    ly: u8,
    rx: u8,
    ry: u8,
    b0: u8,
    b1: u8,
    b2: u8,
    l2_analog: u8,
    r2_analog: u8,
) -> (HidButtons, (f32, f32), (f32, f32)) {
    let mut buttons = HidButtons::default();
    apply_sony_hat(&mut buttons, b0);
    buttons.set(Button::West, (b0 & 0x10) != 0); // Square
    buttons.set(Button::South, (b0 & 0x20) != 0); // Cross
    buttons.set(Button::East, (b0 & 0x40) != 0); // Circle
    buttons.set(Button::North, (b0 & 0x80) != 0); // Triangle

    buttons.set(Button::LeftTrigger, (b1 & 0x01) != 0); // L1
    buttons.set(Button::RightTrigger, (b1 & 0x02) != 0); // R1
    buttons.set(Button::LeftTrigger2, (b1 & 0x04) != 0 || l2_analog >= TRIGGER_BYTE_THRESHOLD); // L2
    buttons.set(Button::RightTrigger2, (b1 & 0x08) != 0 || r2_analog >= TRIGGER_BYTE_THRESHOLD); // R2
    buttons.set(Button::Select, (b1 & 0x10) != 0); // Create / Share
    buttons.set(Button::Start, (b1 & 0x20) != 0); // Options
    buttons.set(Button::LeftThumb, (b1 & 0x40) != 0); // L3
    buttons.set(Button::RightThumb, (b1 & 0x80) != 0); // R3
    buttons.set(Button::Mode, (b2 & 0x01) != 0); // PS

    let left = (norm_u8_x(lx), norm_u8_y_up(ly));
    let right = (norm_u8_x(rx), norm_u8_y_up(ry));
    (buttons, left, right)
}

/// Decodes buttons and normalized sticks (`+x` right, `+y` up) from a native HID report.
/// Supports DualSense (USB `0x01`, BT full `0x31`, BT short `0x01`), DualShock 4 (USB `0x01`,
/// BT `0x11`, BT short `0x01`), and Nintendo Switch Pro / 8BitDo Switch-mode (`0x30` full 60 Hz report).
///
/// `is_bluetooth` is critical on Windows because `ReadFile` zero-pads BT short `0x01` reports
/// to `InputReportByteLength` (78 B), which would otherwise be misclassified as USB `0x01`
/// (where button bytes and trigger bytes are swapped).
pub fn parse_gamepad_report(
    kind: GyroKind,
    buf: &[u8],
    is_bluetooth: bool,
    switch_calib: &mut SwitchStickCalib,
) -> Option<(HidButtons, (f32, f32), (f32, f32))> {
    let id = *buf.first()?;
    match kind {
        GyroKind::DualSense => match id {
            0x01 if !is_bluetooth && buf.len() >= 64 => Some(decode_sony_common(
                buf[1], buf[2], buf[3], buf[4], buf[8], buf[9], buf[10], buf[5], buf[6],
            )),
            0x31 if buf.len() >= 12 => Some(decode_sony_common(
                buf[2], buf[3], buf[4], buf[5], buf[9], buf[10], buf[11], buf[6], buf[7],
            )),
            0x01 if buf.len() >= 10 => Some(decode_sony_common(
                buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7], buf[8], buf[9],
            )),
            _ => None,
        },
        GyroKind::DualShock4 => match id {
            0x01 if buf.len() >= 10 => Some(decode_sony_common(
                buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7], buf[8], buf[9],
            )),
            0x11 if buf.len() >= 12 => Some(decode_sony_common(
                buf[3], buf[4], buf[5], buf[6], buf[7], buf[8], buf[9], buf[10], buf[11],
            )),
            _ => None,
        },
        GyroKind::SwitchPro => {
            if id != 0x30 || buf.len() < 12 {
                return None;
            }
            let (b3, b4, b5) = (buf[3], buf[4], buf[5]);
            let mut buttons = HidButtons::default();
            // Right byte (buf[3]): Y, X, B, A, SR, SL, R, ZR
            buttons.set(Button::West, (b3 & 0x01) != 0); // Y
            buttons.set(Button::North, (b3 & 0x02) != 0); // X
            buttons.set(Button::South, (b3 & 0x04) != 0); // B
            buttons.set(Button::East, (b3 & 0x08) != 0); // A
            buttons.set(Button::RightTrigger, (b3 & 0x40) != 0); // R
            buttons.set(Button::RightTrigger2, (b3 & 0x80) != 0); // ZR
            // Shared byte (buf[4]): Minus, Plus, R3, L3, Home, Capture
            buttons.set(Button::Select, (b4 & 0x01) != 0); // Minus
            buttons.set(Button::Start, (b4 & 0x02) != 0); // Plus
            buttons.set(Button::RightThumb, (b4 & 0x04) != 0); // R3
            buttons.set(Button::LeftThumb, (b4 & 0x08) != 0); // L3
            buttons.set(Button::Mode, (b4 & 0x10) != 0); // Home
            // Left byte (buf[5]): Down, Up, Right, Left, SR, SL, L, ZL
            buttons.set(Button::DPadDown, (b5 & 0x01) != 0);
            buttons.set(Button::DPadUp, (b5 & 0x02) != 0);
            buttons.set(Button::DPadRight, (b5 & 0x04) != 0);
            buttons.set(Button::DPadLeft, (b5 & 0x08) != 0);
            buttons.set(Button::LeftTrigger, (b5 & 0x40) != 0); // L
            buttons.set(Button::LeftTrigger2, (b5 & 0x80) != 0); // ZL

            // Packed 12-bit unsigned sticks: +X = right, +Y = up natively in Nintendo 0x30 reports.
            let lx = (buf[6] as u16) | (((buf[7] & 0x0F) as u16) << 8);
            let ly = ((buf[7] >> 4) as u16) | ((buf[8] as u16) << 4);
            let rx = (buf[9] as u16) | (((buf[10] & 0x0F) as u16) << 8);
            let ry = ((buf[10] >> 4) as u16) | ((buf[11] as u16) << 4);
            let (left, right) = switch_calib.normalize(lx, ly, rx, ry);
            Some((buttons, left, right))
        }
        GyroKind::SteamDeck => None,
    }
}

/// Scores a HID interface so:
/// - Steam Deck (`28DE:1205` / `12FE`) strictly opens **interface 2** (the Valve controller + IMU
///   collection, vendor usage page `0xFFFF`), rejecting lizard-mode mouse (interface 0) and
///   keyboard (interface 1) interfaces that lack IMU packets and are often root-only on SteamOS.
/// - DualSense / DS4 / Switch Pro prefer the Generic Desktop Gamepad/Joystick collection
///   (`usage_page == 0x01`, `usage == 0x04 | 0x05`) on Windows/macOS instead of audio/vendor
///   collections, while Linux `hidraw` (which often reports `usage_page == 0`) still matches cleanly.
pub fn hid_interface_priority(kind: GyroKind, usage_page: u16, usage: u16, interface_number: i32) -> Option<u8> {
    if kind == GyroKind::SteamDeck {
        // USB interfaces 0 (mouse) and 1 (keyboard) never emit 0x09 IMU reports.
        if interface_number == 2 {
            return Some(3);
        }
        if interface_number >= 0 {
            return None;
        }
        // Fallback for OS backends where interface_number is unavailable (-1): require vendor page.
        return matches!(usage_page, 0xFFFF | 0xFF00).then_some(2);
    }
    if usage_page == 0x01 && matches!(usage, 0x04 | 0x05) {
        Some(3)
    } else if usage_page == 0 {
        // Linux hidraw devices without parsed usage page.
        Some(2)
    } else {
        // Reject audio/vendor/consumer collections on Windows/macOS when gamepad collection exists.
        None
    }
}

/// Parses raw `(yaw_right_dps, pitch_up_dps)` in degrees/second from a controller HID report.
pub fn parse_report_dps(kind: GyroKind, buf: &[u8], is_bluetooth: bool) -> Option<(f32, f32)> {
    let i16_le = |off: usize| -> Option<f32> {
        let bytes: [u8; 2] = buf.get(off..off + 2)?.try_into().ok()?;
        Some(i16::from_le_bytes(bytes) as f32)
    };

    match kind {
        GyroKind::DualSense => {
            let base = match *buf.first()? {
                0x01 if !is_bluetooth && buf.len() >= 22 => 16, // USB full report
                0x31 if buf.len() >= 23 => 17,                  // Bluetooth full report
                _ => return None,
            };
            let pitch = i16_le(base)? * SONY_DPS_PER_LSB;
            let yaw = i16_le(base + 2)? * SONY_DPS_PER_LSB;
            let roll = i16_le(base + 4)? * SONY_DPS_PER_LSB;
            Some((-(yaw + ROLL_BLEND * roll), pitch))
        }
        GyroKind::DualShock4 => {
            let base = match *buf.first()? {
                0x01 if !is_bluetooth && buf.len() >= 19 => 13, // USB report
                0x11 if buf.len() >= 21 => 15,                  // Bluetooth extended report
                _ => return None,
            };
            let pitch = i16_le(base)? * SONY_DPS_PER_LSB;
            let yaw = i16_le(base + 2)? * SONY_DPS_PER_LSB;
            let roll = i16_le(base + 4)? * SONY_DPS_PER_LSB;
            Some((-(yaw + ROLL_BLEND * roll), pitch))
        }
        GyroKind::SwitchPro => {
            // Standard 60 Hz full input report `0x30`: 3 IMU frames starting at byte 13 (12 B each).
            if *buf.first()? != 0x30 || buf.len() < 49 {
                return None;
            }
            // When IMU is still disabled (e.g., Linux `hid_nintendo` before `0x40 0x01` is ACK'd),
            // bytes 13..49 are all zeros; ignore so resting bias calibration is not poisoned.
            if buf[13..49].iter().all(|&b| b == 0) {
                return None;
            }
            // LSM6DS3 orientation on Switch Pro (`SDL_hidapi_switch.c` `SendSensorUpdate` /
            // Linux `hid-nintendo.c`): +X forward (USB-C), +Y left, +Z up.
            // Mapping to standard player/SDL space (+pitch up, +yaw left, +roll CCW):
            //   pitch = -gy, yaw = +gz, roll = -gx
            //   => (-(yaw + ROLL_BLEND * roll), pitch) = (-gz + ROLL_BLEND * gx, -gy).
            let mut sum_yaw = 0.0f32;
            let mut sum_pitch = 0.0f32;
            for sample in 0..3 {
                let off = 13 + sample * 12 + 6;
                let gx = i16_le(off)? * SWITCH_PRO_DPS_PER_LSB;
                let gy = i16_le(off + 2)? * SWITCH_PRO_DPS_PER_LSB;
                let gz = i16_le(off + 4)? * SWITCH_PRO_DPS_PER_LSB;
                sum_yaw += -gz + ROLL_BLEND * gx;
                sum_pitch += -gy;
            }
            Some((sum_yaw / 3.0, sum_pitch / 3.0))
        }
        GyroKind::SteamDeck => {
            // Valve `ID_CONTROLLER_DECK_STATE` (`0x09`) 64-byte HID report:
            //   [0..2] unReportVersion (0x0001), [2] ucType (0x09), [3] ucLength,
            //   [4..8] unPacketNum, [8..16] ulButtons, [16..24] pads, [24..30] accel XYZ,
            //   [30..32] sGyroX (+pitch up), [32..34] sGyroY (-roll CCW), [34..36] sGyroZ (+yaw left).
            // Matches Linux `drivers/hid/hid-steam.c` (`steam_do_deck_sensors_event`) and
            // SDL `SDL_hidapi_steamdeck.c`. Support optional leading 0x00 Report ID byte.
            let base = if buf.len() >= 36 && buf[0] == 0x01 && buf[2] == 0x09 {
                0usize
            } else if buf.len() >= 37 && buf[0] == 0x00 && buf[1] == 0x01 && buf[3] == 0x09 {
                1usize
            } else {
                return None;
            };
            // When the Deck's IMU is asleep/disabled (e.g. Steam Input layout with gyro off),
            // bytes 30..36 are all zeros; ignore so resting bias calibration isn't poisoned.
            if buf[base + 30..base + 36].iter().all(|&b| b == 0) {
                return None;
            }
            let pitch = i16_le(base + 30)? * SONY_DPS_PER_LSB;
            let roll = -i16_le(base + 32)? * SONY_DPS_PER_LSB;
            let yaw = i16_le(base + 34)? * SONY_DPS_PER_LSB;
            Some((-(yaw + ROLL_BLEND * roll), pitch))
        }
    }
}

struct BiasFilter {
    bias_yaw: f32,
    bias_pitch: f32,
    sum_yaw: f32,
    sum_pitch: f32,
    samples: u32,
    calib_elapsed: f32,
}

impl BiasFilter {
    fn new() -> Self {
        Self {
            bias_yaw: 0.0,
            bias_pitch: 0.0,
            sum_yaw: 0.0,
            sum_pitch: 0.0,
            samples: 0,
            calib_elapsed: 0.0,
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    /// Removes resting MEMS bias and applies radial deadband, returning `(yaw_right, pitch_up)` in turns/sec.
    /// Uses elapsed `dt` so calibration duration and drift tracking behave consistently across
    /// 60 Hz (Switch Pro), 250 Hz (Steam Deck / USB DS4), and 500–1000 Hz (DualSense).
    fn filter_turns_per_sec(&mut self, raw_yaw_dps: f32, raw_pitch_dps: f32, dt: f32) -> (f32, f32) {
        if !raw_yaw_dps.is_finite() || !raw_pitch_dps.is_finite() {
            return (0.0, 0.0);
        }
        let dt = dt.clamp(0.0005, 0.05);
        if self.samples < CALIB_MIN_SAMPLES || self.calib_elapsed < CALIB_MIN_SECS {
            if raw_yaw_dps.hypot(raw_pitch_dps) <= CALIB_MAX_DPS {
                self.sum_yaw += raw_yaw_dps;
                self.sum_pitch += raw_pitch_dps;
                self.samples += 1;
                self.calib_elapsed += dt;
                self.bias_yaw = self.sum_yaw / self.samples as f32;
                self.bias_pitch = self.sum_pitch / self.samples as f32;
            }
            return (0.0, 0.0);
        }
        let dy = raw_yaw_dps - self.bias_yaw;
        let dp = raw_pitch_dps - self.bias_pitch;
        if dy.hypot(dp) < DRIFT_TRACK_DPS {
            let alpha = (dt / DRIFT_TRACK_TAU_SECS).min(0.05);
            self.bias_yaw += dy * alpha;
            self.bias_pitch += dp * alpha;
        }
        let yaw_tps = dy / 360.0;
        let pitch_tps = dp / 360.0;
        let mag = yaw_tps.hypot(pitch_tps);
        if mag <= GYRO_DEAD_ZONE_TURNS_PER_SEC {
            return (0.0, 0.0);
        }
        let scale = (mag - GYRO_DEAD_ZONE_TURNS_PER_SEC) / mag;
        (yaw_tps * scale, pitch_tps * scale)
    }
}

const SWITCH_PRO_NEUTRAL_RUMBLE: [u8; 8] = [0x00, 0x01, 0x40, 0x40, 0x00, 0x01, 0x40, 0x40];

fn send_switch_pro_subcmd(dev: &hidapi::HidDevice, counter: &mut u8, subcmd: u8, arg: u8) {
    let mut pkt = [0u8; 49];
    pkt[0] = 0x01;
    pkt[1] = *counter & 0x0F;
    *counter = counter.wrapping_add(1);
    pkt[2..10].copy_from_slice(&SWITCH_PRO_NEUTRAL_RUMBLE);
    pkt[10] = subcmd;
    pkt[11] = arg;
    let _ = dev.write(&pkt);
}

fn send_switch_pro_usb_cmd(dev: &hidapi::HidDevice, cmd: u8) {
    // Pad to 64 bytes so macOS IOHIDDeviceSetReport and Windows HID drivers accept the packet.
    let mut pkt = [0u8; 64];
    pkt[0] = 0x80;
    pkt[1] = cmd;
    let _ = dev.write(&pkt);
}

/// Requests Bluetooth full-report IMU mode on DualSense (`0x05`) and DualShock 4 (`0x05` BT / `0x02` USB).
fn request_sony_calibration_feature(kind: GyroKind, dev: &hidapi::HidDevice, is_bluetooth: bool) {
    let mut feat = [0u8; 64];
    match kind {
        GyroKind::DualSense => {
            feat[0] = 0x05;
            let _ = dev.get_feature_report(&mut feat);
        }
        GyroKind::DualShock4 => {
            // Bluetooth DS4 requires feature report 0x05 (41 B) to switch from 10-byte basic 0x01
            // into full 78-byte 0x11 IMU mode; USB DS4 uses 0x02.
            feat[0] = if is_bluetooth { 0x05 } else { 0x02 };
            if dev.get_feature_report(&mut feat).is_err() && is_bluetooth {
                feat = [0u8; 64];
                feat[0] = 0x02;
                let _ = dev.get_feature_report(&mut feat);
            }
        }
        _ => {}
    }
}

/// Enables raw gyro + accel streaming on the Steam Deck (`STEAM_REG_GYRO_MODE = 0x30`,
/// value `0x0018 = SEND_RAW_GYRO | SEND_RAW_ACCEL`) via `ID_SET_SETTINGS_VALUES` (`0x87`).
/// Touches only the IMU register so Steam Input button/trackpad/lizard-mode state is untouched.
fn send_steam_deck_enable_imu(dev: &hidapi::HidDevice) {
    let mut feat = [0u8; 65];
    feat[0] = 0x00; // HID Report ID 0
    feat[1] = 0x87; // ID_SET_SETTINGS_VALUES / STEAM_CMD_WRITE_REGISTER
    feat[2] = 0x03; // 3 payload bytes: 1-byte register + 2-byte little-endian value
    feat[3] = 0x30; // STEAM_REG_GYRO_MODE / SETTING_IMU_MODE
    feat[4] = 0x18; // SEND_RAW_ACCEL (0x08) | SEND_RAW_GYRO (0x10)
    feat[5] = 0x00;
    let _ = dev.send_feature_report(&feat);
}

fn init_device(
    kind: GyroKind,
    dev: &hidapi::HidDevice,
    is_bluetooth: bool,
    gyro_enabled: bool,
    subcmd_counter: &mut u8,
) {
    match kind {
        GyroKind::SwitchPro => {
            // Check if 0x30 full reports + live IMU are already streaming (e.g. Linux `hid_nintendo`);
            // if so, avoid redundant subcommands that could disturb the OS driver.
            let mut probe = [0u8; 64];
            match dev.read_timeout(&mut probe, 30) {
                Ok(n) if n >= 49 && probe[0] == 0x30 => {
                    if parse_report_dps(GyroKind::SwitchPro, &probe[..n], is_bluetooth).is_some() {
                        return;
                    }
                    // Already in 0x30 full mode; only enable IMU when gyro is desired.
                    if gyro_enabled {
                        send_switch_pro_subcmd(dev, subcmd_counter, 0x40, 0x01);
                    }
                    return;
                }
                _ => {}
            }
            if !is_bluetooth {
                send_switch_pro_usb_cmd(dev, 0x02); // USB handshake
                thread::sleep(Duration::from_millis(20));
                send_switch_pro_usb_cmd(dev, 0x04); // Force USB HID-only reporting
                thread::sleep(Duration::from_millis(20));
            }
            // Switch to full 60 Hz report mode (0x03, 0x30) and enable IMU (0x40, 0x01).
            send_switch_pro_subcmd(dev, subcmd_counter, 0x03, 0x30);
            thread::sleep(Duration::from_millis(20));
            send_switch_pro_subcmd(dev, subcmd_counter, 0x40, 0x01);
        }
        GyroKind::DualSense | GyroKind::DualShock4 => {
            request_sony_calibration_feature(kind, dev, is_bluetooth);
        }
        GyroKind::SteamDeck => {
            if !gyro_enabled {
                return;
            }
            // If the Deck IMU isn't already streaming non-zero gyro samples (e.g. Desktop Mode
            // without Steam, or Gaming Mode layout with Steam gyro off), wake the IMU register.
            let mut probe = [0u8; 128];
            let already_active = matches!(
                dev.read_timeout(&mut probe, 30),
                Ok(n) if parse_report_dps(GyroKind::SteamDeck, &probe[..n], false).is_some()
            );
            if !already_active {
                send_steam_deck_enable_imu(dev);
            }
        }
    }
}

fn poll_loop(shared: Arc<Mutex<SharedState>>, stop: Arc<AtomicBool>, gyro_enabled: Arc<AtomicBool>) {
    let mut api = match hidapi::HidApi::new() {
        Ok(api) => api,
        Err(err) => {
            log::debug!("gyro: hidapi unavailable ({err}); PC gyro aiming disabled");
            return;
        }
    };

    let mut buf = [0u8; 128];
    while !stop.load(Ordering::Relaxed) {
        let _ = api.refresh_devices();
        let mut candidates: Vec<_> = api
            .device_list()
            .filter_map(|info| {
                let vid = info.vendor_id();
                let pid = info.product_id();
                let kind = identify_device(vid, pid)?;
                let iface = info.interface_number();
                let prio = hid_interface_priority(kind, info.usage_page(), info.usage(), iface)?;
                let is_bluetooth = matches!(info.bus_type(), hidapi::BusType::Bluetooth);
                let path = info.path().to_owned();
                let name = info
                    .product_string()
                    .filter(|s| !s.trim().is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| kind.display_name().to_owned());
                Some((prio, kind, vid, pid, is_bluetooth, path, name))
            })
            .collect();
        candidates.sort_by(|a, b| b.0.cmp(&a.0));

        // Try matching HID interfaces in descending priority order so a root-only or busy
        // secondary interface can never block an accessible controller/IMU interface.
        let mut opened = None;
        for (_, kind, vid, pid, is_bluetooth, path, name) in candidates {
            match api.open_path(&path) {
                Ok(dev) => {
                    opened = Some((dev, kind, vid, pid, is_bluetooth, name));
                    break;
                }
                Err(err) => {
                    log::debug!("gyro: could not open {name} ({:04X}:{:04X}): {err}", vid, pid);
                }
            }
        }

        let Some((dev, kind, vid, pid, is_bluetooth, name)) = opened else {
            if let Ok(mut s) = shared.lock() {
                s.device_name = None;
                s.gamepad = None;
            }
            // Wait up to 1.5 s before rescanning, waking quickly on shutdown.
            for _ in 0..15 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            continue;
        };

        log::info!(
            "gyro: connected {name} ({:?}, {:04X}:{:04X}, {})",
            kind,
            vid,
            pid,
            if is_bluetooth { "BT" } else { "USB" }
        );
        let mut subcmd_counter = 0u8;
        let mut prev_gyro_enabled = gyro_enabled.load(Ordering::Relaxed);
        init_device(kind, &dev, is_bluetooth, prev_gyro_enabled, &mut subcmd_counter);
        if let Ok(mut s) = shared.lock() {
            s.device_name = Some(name.clone());
            s.recalibrate = false;
        }

        let mut filter = BiasFilter::new();
        let mut switch_calib = SwitchStickCalib::default();
        let mut last_gyro_sample: Option<Instant> = None;
        let mut empty_reads = 0u32;
        let mut zero_imu_reads = 0u32;
        let mut wake_attempts = 0u32;
        let mut simple_hid_reads = 0u32;
        let mut bt_basic_reads = 0u32;
        let mut bt_retry_attempts = 0u32;

        while !stop.load(Ordering::Relaxed) {
            let want_gyro = gyro_enabled.load(Ordering::Relaxed);
            if want_gyro && !prev_gyro_enabled {
                // Player re-enabled gyro in settings: reset backoff so Steam Deck / Switch Pro IMU wakes promptly.
                wake_attempts = 0;
                zero_imu_reads = 0;
                bt_retry_attempts = 0;
                if kind == GyroKind::SteamDeck {
                    send_steam_deck_enable_imu(&dev);
                }
            }
            prev_gyro_enabled = want_gyro;

            if let Ok(mut s) = shared.lock() {
                if s.recalibrate {
                    s.recalibrate = false;
                    filter.reset();
                }
            }

            match dev.read_timeout(&mut buf, 40) {
                Ok(0) => {
                    empty_reads = empty_reads.saturating_add(1);
                    if empty_reads == 8 {
                        // ~320 ms of silence on a 60–1000 Hz stream: release held buttons/sticks
                        // promptly so a dropped BT controller never latches inputs for seconds.
                        if let Ok(mut s) = shared.lock() {
                            s.gamepad = None;
                        }
                    }
                    if empty_reads > 75 {
                        // ~3 seconds of silence; re-enumerate in case device disconnected.
                        break;
                    }
                }
                Ok(n) => {
                    empty_reads = 0;
                    let now = Instant::now();

                    let parsed_pad = parse_gamepad_report(kind, &buf[..n], is_bluetooth, &mut switch_calib);
                    let parsed_gyro = parse_report_dps(kind, &buf[..n], is_bluetooth);

                    if parsed_pad.is_some() || parsed_gyro.is_some() {
                        let gyro_integration = parsed_gyro.map(|(raw_yaw_dps, raw_pitch_dps)| {
                            zero_imu_reads = 0;
                            wake_attempts = 0;
                            bt_basic_reads = 0;
                            bt_retry_attempts = 0;
                            let dt = last_gyro_sample
                                .map(|prev| now.saturating_duration_since(prev).as_secs_f32().clamp(0.0005, 0.05))
                                .unwrap_or(1.0 / 60.0);
                            last_gyro_sample = Some(now);
                            let (yaw_tps, pitch_tps) = filter.filter_turns_per_sec(raw_yaw_dps, raw_pitch_dps, dt);
                            (yaw_tps * dt, pitch_tps * dt)
                        });
                        if let Ok(mut s) = shared.lock() {
                            if let Some((buttons, left_stick, right_stick)) = parsed_pad {
                                simple_hid_reads = 0;
                                s.gamepad = Some(HidGamepadState {
                                    vid,
                                    pid,
                                    name: name.clone(),
                                    buttons,
                                    left_stick,
                                    right_stick,
                                });
                            }
                            if let Some((dyaw, dpitch)) = gyro_integration {
                                s.yaw_turns = (s.yaw_turns + dyaw).clamp(-1.0, 1.0);
                                s.pitch_turns = (s.pitch_turns + dpitch).clamp(-1.0, 1.0);
                            }
                        }
                    }

                    // Rate-limited, capped IMU wake-up with exponential backoff (never spams HID writes).
                    if parsed_gyro.is_none() && want_gyro && wake_attempts < 5 {
                        let threshold = 15u32.saturating_mul(3u32.saturating_pow(wake_attempts));
                        if kind == GyroKind::SwitchPro && n >= 49 && buf[0] == 0x30 {
                            zero_imu_reads = zero_imu_reads.saturating_add(1);
                            if zero_imu_reads >= threshold {
                                zero_imu_reads = 0;
                                wake_attempts += 1;
                                send_switch_pro_subcmd(&dev, &mut subcmd_counter, 0x40, 0x01);
                            }
                        } else if kind == GyroKind::SteamDeck
                            && ((n >= 36 && buf[0] == 0x01 && buf[2] == 0x09)
                                || (n >= 37 && buf[0] == 0x00 && buf[1] == 0x01 && buf[3] == 0x09))
                        {
                            zero_imu_reads = zero_imu_reads.saturating_add(1);
                            if zero_imu_reads >= threshold {
                                zero_imu_reads = 0;
                                wake_attempts += 1;
                                send_steam_deck_enable_imu(&dev);
                            }
                        }
                    }

                    // Rate-limited Bluetooth Sony full-report retry if BT stays in basic 0x01 mode.
                    if parsed_gyro.is_none()
                        && is_bluetooth
                        && matches!(kind, GyroKind::DualSense | GyroKind::DualShock4)
                        && n > 0
                        && buf[0] == 0x01
                        && bt_retry_attempts < 4
                    {
                        bt_basic_reads = bt_basic_reads.saturating_add(1);
                        let threshold = 20u32.saturating_mul(2u32.saturating_pow(bt_retry_attempts));
                        if bt_basic_reads >= threshold {
                            bt_basic_reads = 0;
                            bt_retry_attempts += 1;
                            request_sony_calibration_feature(kind, &dev, true);
                        }
                    } else if kind == GyroKind::SwitchPro && n > 0 && buf[0] == 0x3F {
                        // Switch Pro / 8BitDo Switch controller still in Simple HID mode (e.g. Bluetooth);
                        // re-request 0x30 full report mode + IMU enable so buttons, sticks & gyro stream cleanly.
                        simple_hid_reads = simple_hid_reads.saturating_add(1);
                        if simple_hid_reads >= 5 {
                            simple_hid_reads = 0;
                            send_switch_pro_subcmd(&dev, &mut subcmd_counter, 0x03, 0x30);
                            if want_gyro {
                                send_switch_pro_subcmd(&dev, &mut subcmd_counter, 0x40, 0x01);
                            }
                        }
                    }
                }
                Err(err) => {
                    log::info!("gyro: {name} disconnected ({err})");
                    break;
                }
            }
        }

        if let Ok(mut s) = shared.lock() {
            s.device_name = None;
            s.gamepad = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_major_gyro_controllers() {
        assert_eq!(identify_device(0x054C, 0x0CE6), Some(GyroKind::DualSense));
        assert_eq!(identify_device(0x054C, 0x0DF2), Some(GyroKind::DualSense));
        assert_eq!(identify_device(0x054C, 0x09CC), Some(GyroKind::DualShock4));
        assert_eq!(identify_device(0x057E, 0x2009), Some(GyroKind::SwitchPro));
        assert_eq!(identify_device(0x28DE, 0x1205), Some(GyroKind::SteamDeck));
        assert_eq!(identify_device(0x045E, 0x02EA), None); // Xbox One (no gyro)
    }

    #[test]
    fn parses_dualsense_usb_and_bt_reports() {
        let mut usb = [0u8; 64];
        usb[0] = 0x01;
        usb[16..18].copy_from_slice(&1638i16.to_le_bytes()); // +100 dps pitch up
        usb[18..20].copy_from_slice(&(-1638i16).to_le_bytes()); // -100 dps yaw -> +100 dps right
        let (yaw, pitch) = parse_report_dps(GyroKind::DualSense, &usb, false).unwrap();
        assert!((yaw - 100.0).abs() < 0.2, "yaw={yaw}");
        assert!((pitch - 100.0).abs() < 0.2, "pitch={pitch}");

        // Windows zero-padded 78-byte BT basic 0x01 report must NOT be misclassified as USB gyro.
        let mut bt_basic = [0u8; 78];
        bt_basic[0] = 0x01;
        assert!(parse_report_dps(GyroKind::DualSense, &bt_basic, true).is_none());
        assert!(parse_report_dps(GyroKind::DualShock4, &bt_basic, true).is_none());

        let mut bt = [0u8; 78];
        bt[0] = 0x31;
        bt[17..19].copy_from_slice(&1638i16.to_le_bytes());
        bt[19..21].copy_from_slice(&(-1638i16).to_le_bytes());
        let (bt_yaw, bt_pitch) = parse_report_dps(GyroKind::DualSense, &bt, true).unwrap();
        assert!((bt_yaw - yaw).abs() < 1e-4);
        assert!((bt_pitch - pitch).abs() < 1e-4);
    }

    #[test]
    fn parses_switch_pro_3_sample_report() {
        // All-zero IMU payload (disabled IMU) must return None so resting bias isn't poisoned.
        let mut zero_pkt = [0u8; 49];
        zero_pkt[0] = 0x30;
        assert!(parse_report_dps(GyroKind::SwitchPro, &zero_pkt, false).is_none());

        // Per SDL_hidapi_switch.c / hid-nintendo.c: pitch = -gy, yaw = +gz, roll = -gx.
        // So gy = -1000 -> +70 dps pitch up, gz = -1000 -> +70 dps yaw right, gx = +1000 -> +ROLL_BLEND*70 yaw right.
        let mut pkt = [0u8; 49];
        pkt[0] = 0x30;
        for s in 0..3 {
            let off = 13 + s * 12 + 6;
            pkt[off..off + 2].copy_from_slice(&0i16.to_le_bytes());
            pkt[off + 2..off + 4].copy_from_slice(&(-1000i16).to_le_bytes()); // +70 dps pitch up
            pkt[off + 4..off + 6].copy_from_slice(&(-1000i16).to_le_bytes()); // +70 dps yaw right
        }
        let (yaw, pitch) = parse_report_dps(GyroKind::SwitchPro, &pkt, false).unwrap();
        assert!((yaw - 70.0).abs() < 0.05, "yaw={yaw}");
        assert!((pitch - 70.0).abs() < 0.05, "pitch={pitch}");

        // Rolling right (+gx) blends positively into right yaw (+ROLL_BLEND * 70 dps).
        let mut roll_pkt = [0u8; 49];
        roll_pkt[0] = 0x30;
        for s in 0..3 {
            let off = 13 + s * 12 + 6;
            roll_pkt[off..off + 2].copy_from_slice(&1000i16.to_le_bytes());
        }
        let (roll_yaw, roll_pitch) = parse_report_dps(GyroKind::SwitchPro, &roll_pkt, false).unwrap();
        assert!((roll_yaw - 70.0 * ROLL_BLEND).abs() < 0.05, "roll_yaw={roll_yaw}");
        assert!(roll_pitch.abs() < 0.05, "roll_pitch={roll_pitch}");
    }

    #[test]
    fn bias_filter_calibrates_and_suppresses_resting_drift() {
        let mut f = BiasFilter::new();
        // Even at 1000 Hz (dt = 1ms), 40 samples (40 ms) is NOT enough to finish calibration.
        for _ in 0..40 {
            assert_eq!(f.filter_turns_per_sec(2.5, -1.5, 0.001), (0.0, 0.0));
        }
        // Complete calibration over >= 0.45s (at 60 Hz, 30 samples = 0.50s).
        for _ in 0..30 {
            assert_eq!(f.filter_turns_per_sec(2.5, -1.5, 1.0 / 60.0), (0.0, 0.0));
        }
        // Stationary bias is completely nulled out.
        assert_eq!(f.filter_turns_per_sec(2.5, -1.5, 1.0 / 60.0), (0.0, 0.0));
        // Intentional 90 deg/s right turn passes cleanly (~0.25 turns/s minus tiny deadband).
        let (yaw, pitch) = f.filter_turns_per_sec(92.5, -1.5, 1.0 / 60.0);
        assert!(yaw > 0.24 && yaw < 0.26, "yaw={yaw}");
        assert!(pitch.abs() < 0.005, "pitch={pitch}");
    }

    #[test]
    fn parses_dualsense_and_ds4_gamepad_buttons_and_sticks() {
        let mut calib = SwitchStickCalib::default();
        // DualSense USB (0x01, 64 B): left stick up-right, right stick down-left, Cross + L1 + R2 analog + DPadUp
        let mut usb = [0u8; 64];
        usb[0] = 0x01;
        usb[1] = 255; // LX right (+1.0)
        usb[2] = 0; // LY up (+1.0)
        usb[3] = 0; // RX left (-1.0)
        usb[4] = 255; // RY down (-1.0)
        usb[5] = 0; // L2 analog released
        usb[6] = 200; // R2 analog pressed
        usb[8] = 0x00 | 0x20; // Hat N (DPadUp) + Cross (South)
        usb[9] = 0x01 | 0x20; // L1 (LeftTrigger) + Options (Start)
        usb[10] = 0x01; // PS (Mode)
        let (btns, left, right) = parse_gamepad_report(GyroKind::DualSense, &usb, false, &mut calib).unwrap();
        assert!(btns.contains(Button::South));
        assert!(btns.contains(Button::DPadUp));
        assert!(btns.contains(Button::LeftTrigger));
        assert!(btns.contains(Button::RightTrigger2));
        assert!(!btns.contains(Button::LeftTrigger2));
        assert!(btns.contains(Button::Start));
        assert!(btns.contains(Button::Mode));
        assert!(left.0 > 0.99 && left.1 > 0.99, "left={left:?}");
        assert!(right.0 < -0.99 && right.1 < -0.99, "right={right:?}");

        // Windows zero-padded 78-byte DualSense BT short 0x01: buttons are at buf[5..8], triggers at buf[8..10]!
        let mut bt_short = [0u8; 78];
        bt_short[0] = 0x01;
        bt_short[1] = 128;
        bt_short[2] = 128;
        bt_short[3] = 128;
        bt_short[4] = 128;
        bt_short[5] = 0x08 | 0x20; // Neutral hat + Cross (South)
        bt_short[6] = 0x01; // L1 (LeftTrigger)
        bt_short[8] = 0; // L2 released
        bt_short[9] = 220; // R2 pulled
        let (bts_btns, _, _) = parse_gamepad_report(GyroKind::DualSense, &bt_short, true, &mut calib).unwrap();
        assert!(bts_btns.contains(Button::South), "BT short 0x01 Cross must decode at buf[5]");
        assert!(bts_btns.contains(Button::LeftTrigger));
        assert!(bts_btns.contains(Button::RightTrigger2), "BT short 0x01 R2 must decode at buf[9]");
        assert!(!bts_btns.contains(Button::DPadUp));

        // DualSense BT full (0x31, 78 B): shifted +1 byte
        let mut bt = [0u8; 78];
        bt[0] = 0x31;
        bt[2] = 128;
        bt[3] = 0; // LY up
        bt[4] = 128;
        bt[5] = 128;
        bt[9] = 0x08 | 0x40; // Hat neutral + Circle (East)
        bt[10] = 0x02 | 0x40; // R1 + L3
        let (bt_btns, bt_left, _) = parse_gamepad_report(GyroKind::DualSense, &bt, true, &mut calib).unwrap();
        assert!(bt_btns.contains(Button::East));
        assert!(bt_btns.contains(Button::RightTrigger));
        assert!(bt_btns.contains(Button::LeftThumb));
        assert!(!bt_btns.contains(Button::DPadUp));
        assert!(bt_left.1 > 0.99);

        // DualShock 4 USB (0x01, 64 B)
        let mut ds4 = [0u8; 64];
        ds4[0] = 0x01;
        ds4[1] = 0; // LX left
        ds4[2] = 0; // LY up
        ds4[3] = 128;
        ds4[4] = 128;
        ds4[5] = 0x02 | 0x10; // Hat E (DPadRight) + Square (West)
        ds4[8] = 220; // L2 analog
        let (ds4_btns, ds4_left, _) = parse_gamepad_report(GyroKind::DualShock4, &ds4, false, &mut calib).unwrap();
        assert!(ds4_btns.contains(Button::West));
        assert!(ds4_btns.contains(Button::DPadRight));
        assert!(ds4_btns.contains(Button::LeftTrigger2));
        assert!(ds4_left.0 < -0.99 && ds4_left.1 > 0.99);
    }

    #[test]
    fn parses_switch_pro_and_8bitdo_0x30_report_with_non_inverted_sticks() {
        let pack_stick = |x: u16, y: u16| -> [u8; 3] {
            [(x & 0xFF) as u8, (((x >> 8) & 0x0F) | ((y & 0x0F) << 4)) as u8, ((y >> 4) & 0xFF) as u8]
        };
        let mut calib = SwitchStickCalib::default();

        // Startup garbage (0, 0) packet must NOT poison center or inflate spans!
        let mut garbage = [0u8; 49];
        garbage[0] = 0x30;
        let (_, gl, gr) = parse_gamepad_report(GyroKind::SwitchPro, &garbage, false, &mut calib).unwrap();
        assert_eq!(gl, (0.0, 0.0));
        assert_eq!(gr, (0.0, 0.0));

        // Next valid packet at resting offset (e.g. 2010, 2090) calibrates dead center cleanly.
        let mut rest = [0u8; 49];
        rest[0] = 0x30;
        rest[6..9].copy_from_slice(&pack_stick(2010, 2090));
        rest[9..12].copy_from_slice(&pack_stick(2040, 2000));
        let (btns0, l0, r0) = parse_gamepad_report(GyroKind::SwitchPro, &rest, false, &mut calib).unwrap();
        assert_eq!(btns0.0, 0);
        assert!(l0.0.abs() < 1e-4 && l0.1.abs() < 1e-4, "rest left={l0:?}");
        assert!(r0.0.abs() < 1e-4 && r0.1.abs() < 1e-4, "rest right={r0:?}");

        // Push Left Stick UP-RIGHT (higher X, higher Y) and Right Stick DOWN-LEFT (lower X, lower Y).
        let mut active = [0u8; 49];
        active[0] = 0x30;
        active[3] = 0x08 | 0x80; // A (East) + ZR (RightTrigger2)
        active[4] = 0x01 | 0x08; // Minus (Select) + L3 (LeftThumb)
        active[5] = 0x02 | 0x40; // DPadUp + L (LeftTrigger)
        active[6..9].copy_from_slice(&pack_stick(3600, 3650)); // Right (+1), Up (+1)
        active[9..12].copy_from_slice(&pack_stick(400, 450)); // Left (-1), Down (-1)
        let (btns, left, right) = parse_gamepad_report(GyroKind::SwitchPro, &active, false, &mut calib).unwrap();
        assert!(btns.contains(Button::East));
        assert!(btns.contains(Button::RightTrigger2));
        assert!(btns.contains(Button::Select));
        assert!(btns.contains(Button::LeftThumb));
        assert!(btns.contains(Button::DPadUp));
        assert!(btns.contains(Button::LeftTrigger));
        assert!(left.0 > 0.95 && left.1 > 0.95, "Switch Pro up-right must be +X,+Y, got {left:?}");
        assert!(right.0 < -0.95 && right.1 < -0.95, "Switch Pro down-left must be -X,-Y, got {right:?}");

        // Asymmetric shorter negative side (2010 - 1350 = 660) must still reach -1.0 independently of +span!
        let mut asym = [0u8; 49];
        asym[0] = 0x30;
        asym[6..9].copy_from_slice(&pack_stick(660, 2090));
        asym[9..12].copy_from_slice(&pack_stick(2040, 2000));
        let (_, left_neg, _) = parse_gamepad_report(GyroKind::SwitchPro, &asym, false, &mut calib).unwrap();
        assert!(left_neg.0 <= -0.99, "asymmetric neg side should hit -1.0, got {left_neg:?}");
    }

    #[test]
    fn hid_interface_priority_selects_gamepad_on_windows_and_hidraw_on_linux() {
        assert_eq!(hid_interface_priority(GyroKind::DualSense, 0x01, 0x05, 3), Some(3));
        assert_eq!(hid_interface_priority(GyroKind::DualSense, 0x0C, 0x01, 3), None); // Audio/Consumer rejected
        assert_eq!(hid_interface_priority(GyroKind::DualSense, 0xFF00, 0x01, 3), None); // Vendor rejected
        assert_eq!(hid_interface_priority(GyroKind::DualSense, 0x00, 0x00, 3), Some(2)); // Linux hidraw accepted

        // Steam Deck: MUST reject interface 0 (mouse) and 1 (keyboard) and pick interface 2 (controller/IMU).
        assert_eq!(hid_interface_priority(GyroKind::SteamDeck, 0x01, 0x02, 0), None);
        assert_eq!(hid_interface_priority(GyroKind::SteamDeck, 0x00, 0x00, 0), None);
        assert_eq!(hid_interface_priority(GyroKind::SteamDeck, 0x01, 0x06, 1), None);
        assert_eq!(hid_interface_priority(GyroKind::SteamDeck, 0x00, 0x00, 1), None);
        assert_eq!(hid_interface_priority(GyroKind::SteamDeck, 0xFFFF, 0x01, 2), Some(3));
        assert_eq!(hid_interface_priority(GyroKind::SteamDeck, 0x00, 0x00, 2), Some(3));
        assert_eq!(hid_interface_priority(GyroKind::SteamDeck, 0xFFFF, 0x01, -1), Some(2));
        assert_eq!(hid_interface_priority(GyroKind::SteamDeck, 0x01, 0x02, -1), None);
    }

    #[test]
    fn parses_steam_deck_0x09_report_at_kernel_offsets_and_ignores_quaternions() {
        assert_eq!(identify_device(0x28DE, 0x1205), Some(GyroKind::SteamDeck));
        assert_eq!(identify_device(0x28DE, 0x12FE), Some(GyroKind::SteamDeck));

        // Sleeping IMU (zeros in 30..36, even with non-zero quaternion in 36..44) must return None.
        let mut sleeping = [0u8; 64];
        sleeping[0] = 0x01;
        sleeping[2] = 0x09;
        sleeping[3] = 0x38;
        sleeping[36..38].copy_from_slice(&16384i16.to_le_bytes()); // sGyroQuatW
        sleeping[38..40].copy_from_slice(&(-12000i16).to_le_bytes()); // sGyroQuatX
        assert!(parse_report_dps(GyroKind::SteamDeck, &sleeping, false).is_none());

        // Active 64-byte Linux hidraw packet: +100 dps pitch up (sGyroX@30), 0 roll (sGyroY@32),
        // -100 dps yaw left -> +100 dps yaw right (sGyroZ@34), plus large quaternion at 36..44.
        let mut pkt = sleeping;
        pkt[30..32].copy_from_slice(&1638i16.to_le_bytes()); // sGyroX (+pitch up)
        pkt[32..34].copy_from_slice(&0i16.to_le_bytes()); // sGyroY (-roll CCW)
        pkt[34..36].copy_from_slice(&(-1638i16).to_le_bytes()); // sGyroZ (+yaw left -> +100 dps right)
        let (yaw, pitch) = parse_report_dps(GyroKind::SteamDeck, &pkt, false).unwrap();
        assert!((yaw - 100.0).abs() < 0.2, "yaw={yaw}");
        assert!((pitch - 100.0).abs() < 0.2, "pitch={pitch}");

        // 65-byte report with leading 0x00 Report ID parses identically.
        let mut pkt65 = [0u8; 65];
        pkt65[1..65].copy_from_slice(&pkt);
        let (yaw65, pitch65) = parse_report_dps(GyroKind::SteamDeck, &pkt65, false).unwrap();
        assert!((yaw65 - yaw).abs() < 1e-4);
        assert!((pitch65 - pitch).abs() < 1e-4);
    }
}
