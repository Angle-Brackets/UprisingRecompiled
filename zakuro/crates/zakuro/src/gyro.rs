//! Native PC controller gyro (IMU), Wii Remote IR/MotionPlus, and Windows HID gamepad input via `hidapi`.
//!
//! Supports Sony DualSense / DualSense Edge, DualShock 4, Nintendo Switch Pro
//! Controller (including 8BitDo controllers in Switch mode), Nintendo Switch
//! Joy-Con (L & R), Nintendo Wii Remote / Wii Remote Plus (IR camera + MotionPlus
//! via Linux `hid-wiimote` `evdev` and raw HID), and Valve Steam Deck
//! on Windows, Linux (`hidraw` / `evdev`), and macOS.
//! Runs on a lightweight background thread so high-rate HID/IMU packets (60–1000 Hz)
//! are cleanly integrated with zero dropped motion and zero frame-time stalls.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(not(target_os = "android"))]
use std::thread::{self, JoinHandle};
#[cfg(not(target_os = "android"))]
use std::time::{Duration, Instant};

use gilrs::Button;
use crate::settings::GyroSpace;

const SONY_VID: u16 = 0x054C;
const NINTENDO_VID: u16 = 0x057E;
const VALVE_VID: u16 = 0x28DE;
const EIGHTBITDO_VID: u16 = 0x2DC8;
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

/// Live buttons and sticks decoded directly from a DualSense, DualShock 4, Switch Pro /
/// 8BitDo Switch-mode, Joy-Con (single or paired L+R), or Wii Remote HID report.
/// Used on Windows (where WGI `RawGameController` drops wired DualSense input and misreads
/// Switch Pro `0x30` full-mode stick reports) and macOS (where `IOHIDManager` / `gilrs`
/// cannot parse Switch `0x30` Bluetooth reports or combine Joy-Con L+R pairs).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HidGamepadState {
    pub vid: u16,
    pub pid: u16,
    /// Optional companion PID when two split controllers are merged into one logical pad
    /// (e.g. Nintendo Switch Joy-Con (R) `0x2007` + Joy-Con (L) `0x2006`).
    pub companion_pid: Option<u16>,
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
/// DualSense / DualShock 4 ±4g accelerometer sensitivity (`8192 LSB/g`).
const SONY_ACCEL_LSB_PER_G: f32 = 8192.0;
/// 8BitDo D-Input HID IMU sensitivity (±2000 deg/s mapped to ±32767, per SDL_hidapi_8bitdo.c).
const EIGHTBITDO_DPS_PER_LSB: f32 = 2000.0 / 32767.0;
/// Nintendo Switch Pro / Joy-Con / 8BitDo LSM6DS3 ±2000 deg/s sensitivity (70 mdps / LSB).
const SWITCH_PRO_DPS_PER_LSB: f32 = 0.070;
/// Nintendo Switch Pro / Joy-Con / 8BitDo ±8g accelerometer sensitivity (`4096 LSB/g`).
const SWITCH_ACCEL_LSB_PER_G: f32 = 4096.0;
/// Valve Steam Deck ±2g accelerometer sensitivity (`16384 LSB/g`, per SDL_hidapi_steamdeck.c).
const STEAM_DECK_ACCEL_LSB_PER_G: f32 = 16384.0;
const DEG_TO_RAD: f32 = std::f32::consts::PI / 180.0;
/// Complementary-filter time constant (seconds) for fusing accelerometer gravity with gyro integration.
const GRAVITY_COMPLEMENTARY_TAU_SECS: f32 = 0.60;
/// Wii MotionPlus raw 14-bit ADC sensitivity (centered at 8192):
/// slow mode = ±440 deg/s (`440 / 8192`), fast mode = ±2000 deg/s (`2000 / 8192`).
const WIIMOTE_MP_SLOW_DPS_PER_COUNT: f32 = 440.0 / 8192.0;
const WIIMOTE_MP_FAST_DPS_PER_COUNT: f32 = 2000.0 / 8192.0;
/// Linux `hid-wiimote` (`wiimod_mp_in_mp`) multiplies slow-mode raw counts by 9 and scales
/// fast-mode counts to the same linear unit (`8192 * 9 = 73,728` = `440 deg/s`).
#[cfg(any(target_os = "linux", test))]
const WIIMOTE_MP_EVDEV_DPS_PER_UNIT: f32 = 440.0 / (8192.0 * 9.0);
/// Wii Remote IR camera (`1024×768`) delta-to-turns conversion: sweeping across the
/// comfortable ~600 px TV sensor-bar span moves the full 320 px KIU Air reticle cleanly.
const WIIMOTE_IR_TURNS_PER_PX: f32 = 0.00018;
/// Maximum single-frame IR midpoint delta (in 1024×768 camera pixels) accepted before
/// treating the jump as a dot occlusion/re-acquisition transition.
const WIIMOTE_IR_MAX_STEP_PX: f32 = 160.0;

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
    JoyConRight,
    JoyConLeft,
    Wiimote,
    SteamDeck,
    EightBitDoDInput,
}

impl GyroKind {
    pub fn display_name(self) -> &'static str {
        match self {
            GyroKind::DualSense => "DualSense",
            GyroKind::DualShock4 => "DualShock 4",
            GyroKind::SwitchPro => "Switch Pro Controller",
            GyroKind::JoyConRight => "Nintendo Joy-Con (R)",
            GyroKind::JoyConLeft => "Nintendo Joy-Con (L)",
            GyroKind::Wiimote => "Nintendo Wii Remote",
            GyroKind::SteamDeck => "Steam Deck",
            GyroKind::EightBitDoDInput => "8BitDo Controller (D-Input)",
        }
    }

    #[inline]
    pub fn is_switch_family(self) -> bool {
        matches!(self, GyroKind::SwitchPro | GyroKind::JoyConRight | GyroKind::JoyConLeft)
    }

    /// Returns the opposite Joy-Con half when this device is a split Joy-Con.
    #[inline]
    pub fn companion_joycon(self) -> Option<GyroKind> {
        match self {
            GyroKind::JoyConRight => Some(GyroKind::JoyConLeft),
            GyroKind::JoyConLeft => Some(GyroKind::JoyConRight),
            _ => None,
        }
    }

    /// Selection priority across simultaneously connected controllers:
    /// - External controllers always outrank the built-in Steam Deck IMU so docked
    ///   Steam Deck players automatically aim with their external pad/Joy-Con/Wiimote.
    /// - Right Joy-Con outranks Left Joy-Con so an L+R pair aims with the Right Joy-Con
    ///   (matching Nintendo Switch & Sin and Punishment ergonomics).
    #[inline]
    pub fn device_rank(self) -> u8 {
        match self {
            GyroKind::DualSense
            | GyroKind::DualShock4
            | GyroKind::SwitchPro
            | GyroKind::EightBitDoDInput => 40,
            GyroKind::JoyConRight => 35,
            GyroKind::Wiimote => 32,
            GyroKind::JoyConLeft => 30,
            GyroKind::SteamDeck => 10,
        }
    }
}

pub fn identify_device(vid: u16, pid: u16) -> Option<GyroKind> {
    match (vid, pid) {
        (SONY_VID, 0x0CE6 | 0x0DF2) => Some(GyroKind::DualSense),
        (SONY_VID, 0x05C4 | 0x09CC | 0x0BA0) => Some(GyroKind::DualShock4),
        (NINTENDO_VID, 0x2009) => Some(GyroKind::SwitchPro),
        (NINTENDO_VID, 0x2007) => Some(GyroKind::JoyConRight),
        (NINTENDO_VID, 0x2006) => Some(GyroKind::JoyConLeft),
        (NINTENDO_VID, 0x0306 | 0x0330) => Some(GyroKind::Wiimote),
        (VALVE_VID, 0x1205 | 0x12FE) => Some(GyroKind::SteamDeck),
        (EIGHTBITDO_VID, 0x6012 | 0x6011 | 0x6003 | 0x6006 | 0x6009) => {
            Some(GyroKind::EightBitDoDInput)
        }
        _ => None,
    }
}

/// Configuration for the Cemuhook / DSU UDP gyro client (DS4Windows, BetterJoy,
/// DualSenseX, SteamDeckGyroDSU, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DsuConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    /// When `true`, prefer DSU UDP gyro over native HID gyro even when a HID controller is present.
    pub prefer: bool,
}

impl Default for DsuConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            host: "127.0.0.1".to_owned(),
            port: 26760,
            prefer: false,
        }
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
    dsu_config: DsuConfig,
}

/// Manages background HID gyro (and on Windows, native HID gamepad) polling for supported PC controllers,
/// Cemuhook / DSU UDP gyro servers (DS4Windows, BetterJoy, etc.), or Android's built-in gyroscope sensor.
pub struct GyroReader {
    #[cfg_attr(target_os = "android", allow(dead_code))]
    shared: Arc<Mutex<SharedState>>,
    stop: Arc<AtomicBool>,
    gyro_enabled: Arc<AtomicBool>,
    #[cfg_attr(target_os = "android", allow(dead_code))]
    gyro_space: Arc<AtomicU8>,
    #[cfg_attr(target_os = "android", allow(dead_code))]
    native_hid_paused: Arc<AtomicBool>,
    #[cfg(not(target_os = "android"))]
    thread: Option<JoinHandle<()>>,
}

impl GyroReader {
    pub fn start() -> Self {
        let shared = Arc::new(Mutex::new(SharedState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let gyro_enabled = Arc::new(AtomicBool::new(true));
        let gyro_space = Arc::new(AtomicU8::new(GyroSpace::default().to_u8()));
        let native_hid_paused = Arc::new(AtomicBool::new(false));
        #[cfg(not(target_os = "android"))]
        let thread = {
            let shared_bg = Arc::clone(&shared);
            let stop_bg = Arc::clone(&stop);
            let enabled_bg = Arc::clone(&gyro_enabled);
            let space_bg = Arc::clone(&gyro_space);
            let paused_bg = Arc::clone(&native_hid_paused);
            thread::Builder::new()
                .name("zakuro-gyro".into())
                .spawn(move || poll_loop(shared_bg, stop_bg, enabled_bg, space_bg, paused_bg))
                .ok()
        };
        #[cfg(target_os = "android")]
        crate::android_bridge::set_gyro_enabled(true);
        Self {
            shared,
            stop,
            gyro_enabled,
            gyro_space,
            native_hid_paused,
            #[cfg(not(target_os = "android"))]
            thread,
        }
    }

    /// Pauses native HID enumeration/reading when the opt-in SDL3 controller layer owns HIDAPI,
    /// while keeping DSU UDP gyro fallback available.
    pub fn set_native_hid_paused(&self, paused: bool) {
        self.native_hid_paused.store(paused, Ordering::Relaxed);
    }

    /// Updates whether the user has gyro aiming enabled (prevents Steam Deck IMU wake-up
    /// feature reports from firing when the player explicitly turned gyro off).
    pub fn set_enabled(&self, enabled: bool) {
        self.gyro_enabled.store(enabled, Ordering::Relaxed);
        #[cfg(target_os = "android")]
        crate::android_bridge::set_gyro_enabled(enabled);
    }

    /// Updates whether gyro aiming operates in Local (controller-relative) or Global (world/gravity) space.
    pub fn set_gyro_space(&self, space: GyroSpace) {
        self.gyro_space.store(space.to_u8(), Ordering::Relaxed);
    }

    /// Updates Cemuhook / DSU UDP server settings (DS4Windows, BetterJoy, etc.) live.
    pub fn set_dsu_config(&self, config: DsuConfig) {
        if let Ok(mut s) = self.shared.lock() {
            s.dsu_config = config;
        }
    }

    /// Name of the active gyro-capable controller/sensor, if streaming.
    pub fn active_device(&self) -> Option<String> {
        #[cfg(target_os = "android")]
        {
            if self.gyro_enabled.load(Ordering::Relaxed) {
                return Some("Android Device Gyro".to_owned());
            }
            return None;
        }
        #[cfg(not(target_os = "android"))]
        self.shared.lock().ok().and_then(|s| s.device_name.clone())
    }

    /// Latest buttons & stick axes decoded from the connected HID controller, if streaming.
    pub fn gamepad_state(&self) -> Option<HidGamepadState> {
        #[cfg(target_os = "android")]
        {
            return crate::android_bridge::gamepad_state();
        }
        #[cfg(not(target_os = "android"))]
        self.shared.lock().ok().and_then(|s| s.gamepad.clone())
    }

    /// Requests immediate zero-bias recalibration (call when user clicks "Calibrate Gyro").
    pub fn recalibrate(&self) {
        #[cfg(target_os = "android")]
        crate::android_bridge::recalibrate_gyro();
        if let Ok(mut s) = self.shared.lock() {
            s.recalibrate = true;
            s.yaw_turns = 0.0;
            s.pitch_turns = 0.0;
        }
    }

    /// Drains accumulated gyro turns since the previous frame.
    pub fn take_delta(&self) -> GyroDelta {
        #[cfg(target_os = "android")]
        {
            return crate::android_bridge::take_gyro_delta();
        }
        #[cfg(not(target_os = "android"))]
        {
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
}

impl Drop for GyroReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        #[cfg(target_os = "android")]
        crate::android_bridge::set_gyro_enabled(false);
        #[cfg(not(target_os = "android"))]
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

#[inline]
fn norm_u8_7f(v: u8) -> f32 {
    ((v as f32 - 127.0) / 128.0).clamp(-1.0, 1.0)
}

/// Decodes 8BitDo Ultimate 2 / Pro 2 / Pro 3 D-Input HID reports (`0x04` USB / `0x01` BT / `0x03`).
fn parse_8bitdo_dinput_gamepad(buf: &[u8]) -> Option<(HidButtons, (f32, f32), (f32, f32))> {
    if buf.len() < 10 || !matches!(buf[0], 0x04 | 0x01 | 0x03) {
        return None;
    }
    let mut buttons = HidButtons::default();
    apply_sony_hat(&mut buttons, buf[1]);
    let left = (norm_u8_7f(buf[2]), -norm_u8_7f(buf[3]));
    let right = (norm_u8_7f(buf[4]), -norm_u8_7f(buf[5]));
    // 8BitDo D-Input puts R2 at buf[6] and L2 at buf[7].
    buttons.set(Button::RightTrigger2, buf[6] >= TRIGGER_BYTE_THRESHOLD);
    buttons.set(Button::LeftTrigger2, buf[7] >= TRIGGER_BYTE_THRESHOLD);
    let b8 = buf[8];
    buttons.set(Button::South, (b8 & 0x01) != 0);
    buttons.set(Button::East, (b8 & 0x02) != 0);
    buttons.set(Button::West, (b8 & 0x08) != 0);
    buttons.set(Button::North, (b8 & 0x10) != 0);
    buttons.set(Button::LeftTrigger, (b8 & 0x40) != 0);
    buttons.set(Button::RightTrigger, (b8 & 0x80) != 0);
    let b9 = buf[9];
    buttons.set(Button::Select, (b9 & 0x04) != 0);
    buttons.set(Button::Start, (b9 & 0x08) != 0);
    buttons.set(Button::Mode, (b9 & 0x10) != 0);
    buttons.set(Button::LeftThumb, (b9 & 0x20) != 0);
    buttons.set(Button::RightThumb, (b9 & 0x40) != 0);
    Some((buttons, left, right))
}

/// Decodes buttons and normalized sticks (`+x` right, `+y` up) from a native HID report.
/// Supports DualSense (USB `0x01`, BT full `0x31`, BT short `0x01`), DualShock 4 (USB `0x01`,
/// BT `0x11`, BT short `0x01`), 8BitDo D-Input (`0x04`/`0x01`/`0x03`), and Nintendo Switch Pro /
/// Joy-Con / Wii Remote reports.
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
            0x01 if !is_bluetooth && buf.len() >= 64 && !buf[10..].iter().all(|&b| b == 0) => {
                Some(decode_sony_common(
                    buf[1], buf[2], buf[3], buf[4], buf[8], buf[9], buf[10], buf[5], buf[6],
                ))
            }
            0x31 if buf.len() >= 12 => Some(decode_sony_common(
                buf[2], buf[3], buf[4], buf[5], buf[9], buf[10], buf[11], buf[6], buf[7],
            )),
            0x01 if buf.len() >= 10 => Some(decode_sony_common(
                buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7], buf[8], buf[9],
            )),
            _ => None,
        },
        GyroKind::EightBitDoDInput => parse_8bitdo_dinput_gamepad(buf),
        GyroKind::DualShock4 => match id {
            0x01 if buf.len() >= 10 => Some(decode_sony_common(
                buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7], buf[8], buf[9],
            )),
            0x11 if buf.len() >= 12 => Some(decode_sony_common(
                buf[3], buf[4], buf[5], buf[6], buf[7], buf[8], buf[9], buf[10], buf[11],
            )),
            _ => None,
        },
        GyroKind::SwitchPro | GyroKind::JoyConRight | GyroKind::JoyConLeft => {
            if matches!(id, 0x30 | 0x21) && buf.len() >= 12 {
                let b3 = if kind == GyroKind::JoyConLeft { 0 } else { buf[3] };
                let b4 = buf[4];
                let b5 = if kind == GyroKind::JoyConRight { 0 } else { buf[5] };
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
                let (mut left, mut right) = switch_calib.normalize(lx, ly, rx, ry);
                if kind == GyroKind::JoyConRight {
                    left = (0.0, 0.0);
                } else if kind == GyroKind::JoyConLeft {
                    right = (0.0, 0.0);
                }
                Some((buttons, left, right))
            } else if id == 0x3F && buf.len() >= 12 {
                parse_switch_simple_hid_report(kind, buf)
            } else {
                None
            }
        }
        GyroKind::Wiimote => parse_wiimote_gamepad_report(buf),
        GyroKind::SteamDeck => None,
    }
}

/// Decodes Nintendo Switch Simple HID (`0x3F`, 12 B) fallback reports so Bluetooth Pro Controllers
/// and Joy-Cons remain playable even before full mode (`0x30`) activates or if the OS rejects
/// Bluetooth HID output reports (`IOHIDDeviceSetReport` on macOS).
fn parse_switch_simple_hid_report(
    kind: GyroKind,
    buf: &[u8],
) -> Option<(HidButtons, (f32, f32), (f32, f32))> {
    if buf.len() < 12 || buf[0] != 0x3F {
        return None;
    }
    let b1 = buf[1];
    let b2 = buf[2];
    let hat = buf[3] & 0x0F;
    let mut buttons = HidButtons::default();
    let norm_u16_x = |lo: u8, hi: u8| -> f32 {
        let raw = u16::from_le_bytes([lo, hi]) as f32;
        ((raw - 32767.5) / 32767.5).clamp(-1.0, 1.0)
    };
    let norm_u16_y_up = |lo: u8, hi: u8| -> f32 {
        // Simple HID (`0x3F`) sticks use standard HID orientation: 0 = UP, 65535 = DOWN.
        let raw = u16::from_le_bytes([lo, hi]) as f32;
        -((raw - 32767.5) / 32767.5).clamp(-1.0, 1.0)
    };
    let hat_to_stick = |dir: u8| -> (f32, f32) {
        const D: f32 = std::f32::consts::FRAC_1_SQRT_2;
        match dir {
            0 => (0.0, 1.0),
            1 => (D, D),
            2 => (1.0, 0.0),
            3 => (D, -D),
            4 => (0.0, -1.0),
            5 => (-D, -D),
            6 => (-1.0, 0.0),
            7 => (-D, D),
            _ => (0.0, 0.0),
        }
    };

    match kind {
        GyroKind::SwitchPro => {
            buttons.set(Button::South, (b1 & 0x01) != 0); // B
            buttons.set(Button::East, (b1 & 0x02) != 0); // A
            buttons.set(Button::West, (b1 & 0x04) != 0); // Y
            buttons.set(Button::North, (b1 & 0x08) != 0); // X
            buttons.set(Button::LeftTrigger, (b1 & 0x10) != 0); // L
            buttons.set(Button::RightTrigger, (b1 & 0x20) != 0); // R
            buttons.set(Button::LeftTrigger2, (b1 & 0x40) != 0); // ZL
            buttons.set(Button::RightTrigger2, (b1 & 0x80) != 0); // ZR
            buttons.set(Button::Select, (b2 & 0x01) != 0); // Minus
            buttons.set(Button::Start, (b2 & 0x02) != 0); // Plus
            buttons.set(Button::LeftThumb, (b2 & 0x04) != 0); // L3
            buttons.set(Button::RightThumb, (b2 & 0x08) != 0); // R3
            buttons.set(Button::Mode, (b2 & 0x10) != 0); // Home
            apply_sony_hat(&mut buttons, hat);
            let left = (norm_u16_x(buf[4], buf[5]), norm_u16_y_up(buf[6], buf[7]));
            let right = (norm_u16_x(buf[8], buf[9]), norm_u16_y_up(buf[10], buf[11]));
            Some((buttons, left, right))
        }
        GyroKind::JoyConLeft => {
            // Simple HID reports Joy-Con (L) sideways; un-rotate to upright orientation.
            buttons.set(Button::DPadLeft, (b1 & 0x01) != 0);
            buttons.set(Button::DPadDown, (b1 & 0x02) != 0);
            buttons.set(Button::DPadUp, (b1 & 0x04) != 0);
            buttons.set(Button::DPadRight, (b1 & 0x08) != 0);
            buttons.set(Button::Select, (b2 & 0x01) != 0); // Minus
            buttons.set(Button::LeftThumb, (b2 & 0x04) != 0); // L3
            buttons.set(Button::LeftTrigger, (b2 & 0x40) != 0); // L
            buttons.set(Button::LeftTrigger2, (b2 & 0x80) != 0); // ZL
            let upright_hat = if hat < 8 { (hat + 6) & 7 } else { 8 };
            Some((buttons, hat_to_stick(upright_hat), (0.0, 0.0)))
        }
        GyroKind::JoyConRight => {
            // Simple HID reports Joy-Con (R) sideways; un-rotate to upright orientation.
            buttons.set(Button::East, (b1 & 0x01) != 0); // A
            buttons.set(Button::North, (b1 & 0x02) != 0); // X
            buttons.set(Button::South, (b1 & 0x04) != 0); // B
            buttons.set(Button::West, (b1 & 0x08) != 0); // Y
            buttons.set(Button::Start, (b2 & 0x02) != 0); // Plus
            buttons.set(Button::RightThumb, (b2 & 0x08) != 0); // R3
            buttons.set(Button::Mode, (b2 & 0x10) != 0); // Home
            buttons.set(Button::RightTrigger, (b2 & 0x40) != 0); // R
            buttons.set(Button::RightTrigger2, (b2 & 0x80) != 0); // ZR
            let upright_hat = if hat < 8 { (hat + 2) & 7 } else { 8 };
            Some((buttons, (0.0, 0.0), hat_to_stick(upright_hat)))
        }
        _ => None,
    }
}

/// Merges decoded buttons and thumbsticks from a paired Joy-Con (L) and Joy-Con (R) into one
/// unified controller state.
pub fn merge_joycon_pair(
    primary_kind: GyroKind,
    primary: Option<(HidButtons, (f32, f32), (f32, f32))>,
    companion: Option<(HidButtons, (f32, f32), (f32, f32))>,
) -> Option<(HidButtons, (f32, f32), (f32, f32))> {
    if primary.is_none() && companion.is_none() {
        return None;
    }
    let (p_btns, p_left, p_right) = primary.unwrap_or_default();
    let (c_btns, c_left, c_right) = companion.unwrap_or_default();
    let buttons = HidButtons(p_btns.0 | c_btns.0);
    let (left, right) = match primary_kind {
        GyroKind::JoyConRight => (c_left, p_right),
        GyroKind::JoyConLeft => (p_left, c_right),
        _ => (p_left, p_right),
    };
    Some((buttons, left, right))
}

/// Decodes raw HID Wii Remote core buttons + Nunchuk passthrough (`0x30`..`0x37`).
fn parse_wiimote_gamepad_report(buf: &[u8]) -> Option<(HidButtons, (f32, f32), (f32, f32))> {
    let id = *buf.first()?;
    if !(0x30..=0x37).contains(&id) || buf.len() < 3 {
        return None;
    }
    let (b1, b2) = (buf[1], buf[2]);
    let mut buttons = HidButtons::default();
    buttons.set(Button::DPadLeft, (b1 & 0x01) != 0);
    buttons.set(Button::DPadRight, (b1 & 0x02) != 0);
    buttons.set(Button::DPadDown, (b1 & 0x04) != 0);
    buttons.set(Button::DPadUp, (b1 & 0x08) != 0);
    buttons.set(Button::Start, (b1 & 0x10) != 0); // Plus (+)
    buttons.set(Button::South, (b2 & 0x01) != 0); // 2
    buttons.set(Button::West, (b2 & 0x02) != 0); // 1
    buttons.set(Button::RightTrigger2, (b2 & 0x04) != 0); // B trigger -> Fire (Sin & Punishment style)
    buttons.set(Button::East, (b2 & 0x08) != 0); // A
    buttons.set(Button::Select, (b2 & 0x10) != 0); // Minus (-)
    buttons.set(Button::Mode, (b2 & 0x80) != 0); // Home

    // Decode Nunchuk analog stick + C/Z buttons when present in MotionPlus passthrough (`ext[5] & 0x02 == 0`).
    let ext: Option<&[u8]> = match id {
        0x35 if buf.len() >= 12 => Some(&buf[6..12]),
        0x36 if buf.len() >= 19 => Some(&buf[13..19]),
        0x37 if buf.len() >= 22 => Some(&buf[16..22]),
        _ => None,
    };
    let mut left = (0.0f32, 0.0f32);
    if let Some(ext) = ext {
        let all_same = ext.iter().all(|&b| b == 0x00) || ext.iter().all(|&b| b == 0xFF);
        if !all_same && (ext[5] & 0x02) == 0 {
            // In MotionPlus Nunchuk passthrough (`0x05`), stick X/Y sit in ext[0]/ext[1] (centered ~128,
            // span ~±100) and Z/C buttons are active-low in ext[5] bits 2 & 3.
            let nx = ((ext[0] as f32 - 128.0) / 100.0).clamp(-1.0, 1.0);
            let ny = ((ext[1] as f32 - 128.0) / 100.0).clamp(-1.0, 1.0);
            left = (nx, ny);
            buttons.set(Button::LeftTrigger2, (ext[5] & 0x04) == 0); // Nunchuk Z -> ZL
            buttons.set(Button::LeftTrigger, (ext[5] & 0x08) == 0); // Nunchuk C -> L
        }
    }
    Some((buttons, left, (0.0, 0.0)))
}

/// Decodes a 6-byte Wii MotionPlus extension packet into raw `(yaw_right_dps, pitch_up_dps)`.
/// Returns `None` for non-MotionPlus packets (e.g. Nunchuk passthrough where `ext[5] & 0x02 == 0`).
pub fn parse_wiimote_motionplus_ext(ext: &[u8]) -> Option<(f32, f32)> {
    if ext.len() < 6 {
        return None;
    }
    if ext.iter().all(|&b| b == 0x00) || ext.iter().all(|&b| b == 0xFF) {
        return None;
    }
    // Bit 1 of byte 5 is 1 for MotionPlus gyro frames and 0 for passthrough extension frames.
    if (ext[5] & 0x02) == 0 {
        return None;
    }
    let yaw_raw = (ext[0] as u16) | (((ext[3] & 0xFC) as u16) << 6);
    let roll_raw = (ext[1] as u16) | (((ext[4] & 0xFC) as u16) << 6);
    let pitch_raw = (ext[2] as u16) | (((ext[5] & 0xFC) as u16) << 6);

    let yaw_scale = if (ext[3] & 0x02) != 0 { WIIMOTE_MP_SLOW_DPS_PER_COUNT } else { WIIMOTE_MP_FAST_DPS_PER_COUNT };
    let roll_scale = if (ext[4] & 0x02) != 0 { WIIMOTE_MP_SLOW_DPS_PER_COUNT } else { WIIMOTE_MP_FAST_DPS_PER_COUNT };
    let pitch_scale = if (ext[3] & 0x01) != 0 { WIIMOTE_MP_SLOW_DPS_PER_COUNT } else { WIIMOTE_MP_FAST_DPS_PER_COUNT };

    // Positive yaw_raw = turning left (CCW), positive roll_raw = rolling right (CW), positive pitch_raw = pitching down.
    let yaw_left_dps = (yaw_raw as f32 - 8192.0) * yaw_scale;
    let roll_cw_dps = (roll_raw as f32 - 8192.0) * roll_scale;
    let pitch_down_dps = (pitch_raw as f32 - 8192.0) * pitch_scale;
    Some((-yaw_left_dps + ROLL_BLEND * roll_cw_dps, -pitch_down_dps))
}

/// Decodes up to 4 Wii Remote IR camera points (`1024×768`; `(1023, 1023)` = hidden) from
/// raw HID report modes `0x33` (12-byte Extended IR), `0x36` (10-byte Basic IR), and `0x37` (10-byte Basic IR).
pub fn parse_wiimote_ir_report(buf: &[u8]) -> Option<[(u16, u16); 4]> {
    let id = *buf.first()?;
    let mut dots = [(1023u16, 1023u16); 4];
    match id {
        0x33 if buf.len() >= 18 => {
            let ir = &buf[6..18];
            for (slot, chunk) in ir.chunks_exact(3).enumerate() {
                if chunk == [0xFF, 0xFF, 0xFF] {
                    continue;
                }
                let x = (chunk[0] as u16) | (((chunk[2] & 0x30) as u16) << 4);
                let y = (chunk[1] as u16) | (((chunk[2] & 0xC0) as u16) << 2);
                dots[slot] = (x, y);
            }
            Some(dots)
        }
        0x36 | 0x37 => {
            let off = if id == 0x36 { 3 } else { 6 };
            if buf.len() < off + 10 {
                return None;
            }
            let ir = &buf[off..off + 10];
            for pair in 0..2 {
                let p = &ir[pair * 5..pair * 5 + 5];
                if !(p[0] == 0xFF && p[1] == 0xFF && (p[2] & 0xF0) == 0xF0) {
                    let x1 = (p[0] as u16) | (((p[2] & 0x30) as u16) << 4);
                    let y1 = (p[1] as u16) | (((p[2] & 0xC0) as u16) << 2);
                    dots[pair * 2] = (x1, y1);
                }
                if !(p[3] == 0xFF && p[4] == 0xFF && (p[2] & 0x0F) == 0x0F) {
                    let x2 = (p[3] as u16) | (((p[2] & 0x03) as u16) << 8);
                    let y2 = (p[4] as u16) | (((p[2] & 0x0C) as u16) << 6);
                    dots[pair * 2 + 1] = (x2, y2);
                }
            }
            Some(dots)
        }
        _ => None,
    }
}

/// Converts Wii Remote IR camera (`1024×768`) sensor-bar LED positions into smooth,
/// jump-guarded `(yaw_right_turns, pitch_up_turns)` deltas for KIU reticle/camera aiming.
#[derive(Default)]
pub struct WiimoteIrTracker {
    prev_mid: Option<(f32, f32)>,
    prev_visible: usize,
}

impl WiimoteIrTracker {
    pub fn reset(&mut self) {
        self.prev_mid = None;
        self.prev_visible = 0;
    }

    /// Updates with the latest 4 IR dot slots (`(x, y)` in `0..1023 × 0..767`; `>= 1023` or `>= 767` = hidden).
    /// Returns `Some((yaw_right_turns, pitch_up_turns))` when 1+ dots are visible, or `None` when
    /// no sensor bar is visible (allowing seamless fallback to MotionPlus gyro).
    pub fn update(&mut self, dots: &[(u16, u16); 4]) -> Option<(f32, f32)> {
        let mut sx = 0.0f32;
        let mut sy = 0.0f32;
        let mut count = 0usize;
        for &(x, y) in dots {
            if x < 1023 && y < 767 {
                sx += x as f32;
                sy += y as f32;
                count += 1;
            }
        }
        if count == 0 {
            self.reset();
            return None;
        }
        let mid = (sx / count as f32, sy / count as f32);
        let delta = match self.prev_mid {
            Some((px, py)) if count == self.prev_visible => {
                let dx = mid.0 - px;
                let dy = mid.1 - py;
                if dx.hypot(dy) <= WIIMOTE_IR_MAX_STEP_PX {
                    // Pointing Wiimote RIGHT moves sensor-bar image LEFT (-dx);
                    // pointing UP moves sensor-bar image DOWN (-dy in Wii camera where y=0 is bottom).
                    (-dx * WIIMOTE_IR_TURNS_PER_PX, -dy * WIIMOTE_IR_TURNS_PER_PX)
                } else {
                    (0.0, 0.0)
                }
            }
            _ => (0.0, 0.0),
        };
        self.prev_mid = Some(mid);
        self.prev_visible = count;
        Some(delta)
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
    if usage_page == 0x01 && matches!(usage, 0x04 | 0x05 | 0x08) {
        Some(3)
    } else if usage_page == 0 {
        // Linux hidraw devices without parsed usage page.
        Some(2)
    } else {
        // Reject audio/vendor/consumer collections on Windows/macOS when gamepad collection exists.
        None
    }
}

/// Standard IEEE 802.3 CRC32 (used by the Cemuhook DSU UDP protocol).
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Builds a 28-byte Cemuhook DSU `0x100001` Port Info query (`DSUC`, v1001) for slots `0..=3`.
pub fn build_dsu_port_info_request(client_id: u32) -> [u8; 28] {
    let mut pkt = [0u8; 28];
    pkt[0..4].copy_from_slice(b"DSUC");
    pkt[4..6].copy_from_slice(&1001u16.to_le_bytes());
    pkt[6..8].copy_from_slice(&12u16.to_le_bytes()); // payload len from offset 16 (4B type + 4B count + 4B slots)
    pkt[12..16].copy_from_slice(&client_id.to_le_bytes());
    pkt[16..20].copy_from_slice(&0x0010_0001u32.to_le_bytes());
    pkt[20..24].copy_from_slice(&4u32.to_le_bytes());
    pkt[24..28].copy_from_slice(&[0, 1, 2, 3]);
    let crc = crc32_ieee(&pkt);
    pkt[8..12].copy_from_slice(&crc.to_le_bytes());
    pkt
}

/// Builds a 28-byte Cemuhook DSU `0x100002` Pad Data subscription request (`DSUC`, v1001).
/// Pass `slot = None` to subscribe to all connected controller slots (DS4Windows / BetterJoy standard),
/// or `Some(slot)` to subscribe to a specific `0..=3` slot.
pub fn build_dsu_data_request(client_id: u32, slot: Option<u8>) -> [u8; 28] {
    let mut pkt = [0u8; 28];
    pkt[0..4].copy_from_slice(b"DSUC");
    pkt[4..6].copy_from_slice(&1001u16.to_le_bytes());
    pkt[6..8].copy_from_slice(&12u16.to_le_bytes()); // payload len from offset 16 (4B type + 8B body)
    pkt[12..16].copy_from_slice(&client_id.to_le_bytes());
    pkt[16..20].copy_from_slice(&0x0010_0002u32.to_le_bytes());
    if let Some(s) = slot {
        pkt[20] = 0x01; // register by slot ID
        pkt[21] = s;
    } else {
        pkt[20] = 0x00; // register all connected controllers
    }
    let crc = crc32_ieee(&pkt);
    pkt[8..12].copy_from_slice(&crc.to_le_bytes());
    pkt
}

/// Decoded gyro sample from a Cemuhook DSU `0x100002` Pad Data response packet (`DSUS`, v1001).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DsuGyroSample {
    pub slot: u8,
    pub timestamp_us: u64,
    /// Local-space horizontal rotation rate (`+` = turning right) in deg/s.
    pub yaw_right_dps: f32,
    /// Local-space vertical rotation rate (`+` = pitching nose up) in deg/s.
    pub pitch_up_dps: f32,
    /// 3-axis angular velocity `[wx, wy, wz]` in deg/s in SDL right-handed coordinates
    /// (`+X` right / pitch-up, `+Y` up / yaw-left, `+Z` toward player / roll-CCW).
    pub gyro_dps: [f32; 3],
    /// Optional 3-axis proper acceleration `[ax, ay, az]` in `g` in SDL coordinates
    /// (at rest flat face-up: `[0, +1, 0]`).
    pub accel_g: Option<[f32; 3]>,
}

/// Parses a Cemuhook DSU `0x100002` server Pad Data response (`>= 100` bytes).
pub fn parse_dsu_pad_data(pkt: &[u8]) -> Option<DsuGyroSample> {
    if pkt.len() < 100 || &pkt[0..4] != b"DSUS" {
        return None;
    }
    let version = u16::from_le_bytes([pkt[4], pkt[5]]);
    if version != 1001 {
        return None;
    }
    let declared_len = u16::from_le_bytes([pkt[6], pkt[7]]) as usize;
    let total_len = 16usize.checked_add(declared_len)?;
    if total_len < 100 || total_len > pkt.len() {
        return None;
    }
    let wire_crc = u32::from_le_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
    let mut check = pkt[..total_len].to_vec();
    check[8..12].fill(0);
    if crc32_ieee(&check) != wire_crc {
        return None;
    }
    let msg_type = u32::from_le_bytes([pkt[16], pkt[17], pkt[18], pkt[19]]);
    if msg_type != 0x0010_0002 {
        return None;
    }
    let slot = pkt[20];
    let state = pkt[21]; // 2 = Connected
    if state != 2 {
        return None;
    }
    let timestamp_us = u64::from_le_bytes(pkt[68..76].try_into().ok()?);
    let ax = f32::from_le_bytes(pkt[76..80].try_into().ok()?);
    let ay = f32::from_le_bytes(pkt[80..84].try_into().ok()?);
    let az = f32::from_le_bytes(pkt[84..88].try_into().ok()?);
    let pitch = f32::from_le_bytes(pkt[88..92].try_into().ok()?);
    let yaw = f32::from_le_bytes(pkt[92..96].try_into().ok()?);
    let roll = f32::from_le_bytes(pkt[96..100].try_into().ok()?);
    if !(pitch.is_finite() && yaw.is_finite() && roll.is_finite()) {
        return None;
    }
    // Cemuhook / DS4Windows convention:
    //   gyro: +pitch = nose up (+X), +yaw = turning right (-Y), +roll = rolling right/CW (-Z).
    //   accel (g): X = -X_sdl, Y = -Y_sdl (-1g flat face-up), Z = +Z_sdl.
    let accel_g = if ax.is_finite() && ay.is_finite() && az.is_finite() {
        let v = [-ax, -ay, az];
        let mag_sq = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
        (mag_sq > 0.04).then_some(v)
    } else {
        None
    };
    Some(DsuGyroSample {
        slot,
        timestamp_us,
        yaw_right_dps: yaw + ROLL_BLEND * roll,
        pitch_up_dps: pitch,
        gyro_dps: [pitch, -yaw, -roll],
        accel_g,
    })
}

/// 3-axis gyro (deg/s) and optional accelerometer (g) decoded in the unified SDL right-handed
/// controller frame (`+X` right / pitch-up, `+Y` up / yaw-left, `+Z` toward player / roll-CCW).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GyroImuSample {
    pub gyro_dps: [f32; 3],
    pub accel_g: Option<[f32; 3]>,
}

/// Parses 3-axis gyro (deg/s) and optional accelerometer (g) in the unified SDL controller frame.
pub fn parse_report_imu(kind: GyroKind, buf: &[u8], is_bluetooth: bool) -> Option<GyroImuSample> {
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
            if buf[base..base + 6].iter().all(|&b| b == 0) {
                return None;
            }
            let wx = i16_le(base)? * SONY_DPS_PER_LSB;
            let wy = i16_le(base + 2)? * SONY_DPS_PER_LSB;
            let wz = i16_le(base + 4)? * SONY_DPS_PER_LSB;
            let accel_g = if buf.len() >= base + 12 && !buf[base + 6..base + 12].iter().all(|&b| b == 0) {
                Some([
                    i16_le(base + 6)? / SONY_ACCEL_LSB_PER_G,
                    i16_le(base + 8)? / SONY_ACCEL_LSB_PER_G,
                    i16_le(base + 10)? / SONY_ACCEL_LSB_PER_G,
                ])
            } else {
                None
            };
            Some(GyroImuSample {
                gyro_dps: [wx, wy, wz],
                accel_g,
            })
        }
        GyroKind::DualShock4 => {
            let base = match *buf.first()? {
                0x01 if !is_bluetooth && buf.len() >= 19 => 13, // USB report
                0x11 if buf.len() >= 21 => 15,                  // Bluetooth extended report
                _ => return None,
            };
            if buf[base..base + 6].iter().all(|&b| b == 0) {
                return None;
            }
            let wx = i16_le(base)? * SONY_DPS_PER_LSB;
            let wy = i16_le(base + 2)? * SONY_DPS_PER_LSB;
            let wz = i16_le(base + 4)? * SONY_DPS_PER_LSB;
            let accel_g = if buf.len() >= base + 12 && !buf[base + 6..base + 12].iter().all(|&b| b == 0) {
                Some([
                    i16_le(base + 6)? / SONY_ACCEL_LSB_PER_G,
                    i16_le(base + 8)? / SONY_ACCEL_LSB_PER_G,
                    i16_le(base + 10)? / SONY_ACCEL_LSB_PER_G,
                ])
            } else {
                None
            };
            Some(GyroImuSample {
                gyro_dps: [wx, wy, wz],
                accel_g,
            })
        }
        GyroKind::SwitchPro | GyroKind::JoyConLeft | GyroKind::JoyConRight => {
            // Standard 60 Hz full input report `0x30`: 3 IMU frames starting at byte 13 (12 B each:
            // 6 B accel XYZ followed by 6 B gyro XYZ).
            if *buf.first()? != 0x30 || buf.len() < 49 {
                return None;
            }
            // When IMU is still disabled (e.g., Linux `hid_nintendo` before `0x40 0x01` is ACK'd),
            // bytes 13..49 are all zeros; ignore so resting bias calibration is not poisoned.
            if buf[13..49].iter().all(|&b| b == 0) {
                return None;
            }
            // LSM6DS3 orientation on Switch Pro & Left Joy-Con (`SDL_hidapi_switch.c` /
            // Linux `hid-nintendo.c`): +X forward (-Z_sdl), +Y left (-X_sdl), +Z up (+Y_sdl).
            // On Right Joy-Con (`0x2007`), physical PCB placement negates raw Y and Z relative
            // to Left Joy-Con & Pro Controller (`SDL_hidapi_switch.c` flips data[0] & data[1]).
            let yz_sign = if kind == GyroKind::JoyConRight { -1.0f32 } else { 1.0f32 };
            let mut sum_g = [0.0f32; 3];
            let mut sum_a = [0.0f32; 3];
            let mut has_accel = false;
            for sample in 0..3 {
                let aoff = 13 + sample * 12;
                let goff = aoff + 6;
                if !buf[aoff..aoff + 6].iter().all(|&b| b == 0) {
                    has_accel = true;
                }
                let ax = i16_le(aoff)? / SWITCH_ACCEL_LSB_PER_G;
                let ay = i16_le(aoff + 2)? / SWITCH_ACCEL_LSB_PER_G * yz_sign;
                let az = i16_le(aoff + 4)? / SWITCH_ACCEL_LSB_PER_G * yz_sign;
                sum_a[0] += -ay;
                sum_a[1] += az;
                sum_a[2] += -ax;

                let gx = i16_le(goff)? * SWITCH_PRO_DPS_PER_LSB;
                let gy = i16_le(goff + 2)? * SWITCH_PRO_DPS_PER_LSB * yz_sign;
                let gz = i16_le(goff + 4)? * SWITCH_PRO_DPS_PER_LSB * yz_sign;
                sum_g[0] += -gy;
                sum_g[1] += gz;
                sum_g[2] += -gx;
            }
            Some(GyroImuSample {
                gyro_dps: [sum_g[0] / 3.0, sum_g[1] / 3.0, sum_g[2] / 3.0],
                accel_g: has_accel.then_some([sum_a[0] / 3.0, sum_a[1] / 3.0, sum_a[2] / 3.0]),
            })
        }
        GyroKind::Wiimote => {
            let ext = match *buf.first()? {
                0x35 if buf.len() >= 12 => &buf[6..12],
                0x36 if buf.len() >= 19 => &buf[13..19],
                0x37 if buf.len() >= 22 => &buf[16..22],
                _ => return None,
            };
            let (yaw_right, pitch_up) = parse_wiimote_motionplus_ext(ext)?;
            Some(GyroImuSample {
                gyro_dps: [pitch_up, -yaw_right, 0.0],
                accel_g: None,
            })
        }
        GyroKind::SteamDeck => {
            // Valve `ID_CONTROLLER_DECK_STATE` (`0x09`) 64-byte HID report:
            //   [0..2] unReportVersion (0x0001), [2] ucType (0x09), [3] ucLength,
            //   [4..8] unPacketNum, [8..16] ulButtons, [16..24] pads, [24..30] accel XYZ,
            //   [30..32] sGyroX (+X), [32..34] sGyroY (-Z), [34..36] sGyroZ (+Y).
            // Matches `SDL_hidapi_steamdeck.c`. Support optional leading 0x00 Report ID byte.
            let base = if buf.len() >= 36 && buf[0] == 0x01 && buf[2] == 0x09 {
                0usize
            } else if buf.len() >= 37 && buf[0] == 0x00 && buf[1] == 0x01 && buf[3] == 0x09 {
                1usize
            } else {
                return None;
            };
            if buf[base + 30..base + 36].iter().all(|&b| b == 0) {
                return None;
            }
            let wx = i16_le(base + 30)? * SONY_DPS_PER_LSB;
            let wz = -i16_le(base + 32)? * SONY_DPS_PER_LSB;
            let wy = i16_le(base + 34)? * SONY_DPS_PER_LSB;
            let accel_g = if !buf[base + 24..base + 30].iter().all(|&b| b == 0) {
                Some([
                    i16_le(base + 24)? / STEAM_DECK_ACCEL_LSB_PER_G,
                    i16_le(base + 28)? / STEAM_DECK_ACCEL_LSB_PER_G,
                    -i16_le(base + 26)? / STEAM_DECK_ACCEL_LSB_PER_G,
                ])
            } else {
                None
            };
            Some(GyroImuSample {
                gyro_dps: [wx, wy, wz],
                accel_g,
            })
        }
        GyroKind::EightBitDoDInput => {
            if buf.len() < 27 || !matches!(buf[0], 0x04 | 0x01) {
                return None;
            }
            if buf[15..27].iter().all(|&b| b == 0) {
                return None;
            }
            let gx = i16_le(21)? * EIGHTBITDO_DPS_PER_LSB;
            let gy = i16_le(23)? * EIGHTBITDO_DPS_PER_LSB;
            let gz = i16_le(25)? * EIGHTBITDO_DPS_PER_LSB;
            let accel_g = if !buf[15..21].iter().all(|&b| b == 0) {
                let ax = i16_le(15)? / SWITCH_ACCEL_LSB_PER_G;
                let ay = i16_le(17)? / SWITCH_ACCEL_LSB_PER_G;
                let az = i16_le(19)? / SWITCH_ACCEL_LSB_PER_G;
                Some([-ay, az, -ax])
            } else {
                None
            };
            // Per SDL_hidapi_8bitdo.c: pitch = -sGyroY, yaw = +sGyroZ, roll = -sGyroX.
            Some(GyroImuSample {
                gyro_dps: [-gy, gz, -gx],
                accel_g,
            })
        }
    }
}

/// Parses raw Local-space `(yaw_right_dps, pitch_up_dps)` in degrees/second from a controller HID report.
pub fn parse_report_dps(kind: GyroKind, buf: &[u8], is_bluetooth: bool) -> Option<(f32, f32)> {
    let sample = parse_report_imu(kind, buf, is_bluetooth)?;
    let [wx, wy, wz] = sample.gyro_dps;
    Some((-(wy + ROLL_BLEND * wz), wx))
}

/// 3-axis MEMS zero-drift bias filter paired with a complementary-filter world-up gravity
/// estimator for switching cleanly between Local (controller-relative) and Global (world/gravity)
/// gyro aiming spaces.
pub(crate) struct GyroProcessor {
    bias: [f32; 3],
    sum: [f32; 3],
    samples: u32,
    calib_elapsed: f32,
    /// Unit vector pointing toward real-world UP (opposite gravity) in controller local SDL axes.
    world_up: [f32; 3],
    has_gravity: bool,
    pending_accel: Option<([f32; 3], f32)>,
}

impl GyroProcessor {
    pub(crate) const fn new() -> Self {
        Self {
            bias: [0.0; 3],
            sum: [0.0; 3],
            samples: 0,
            calib_elapsed: 0.0,
            world_up: [0.0, 1.0, 0.0],
            has_gravity: false,
            pending_accel: None,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.bias = [0.0; 3];
        self.sum = [0.0; 3];
        self.samples = 0;
        self.calib_elapsed = 0.0;
        // Preserve `world_up` / `has_gravity` across zero-drift recalibrations so Global aim stays
        // aligned immediately, while clearing any stale pending accel sample.
        self.pending_accel = None;
    }

    /// Feeds a proper-acceleration sample `[ax, ay, az]` (in `g`, SDL right-handed coordinates where
    /// flat face-up at rest is `[0, +1, 0]`) into the gravity estimator.
    pub(crate) fn update_accel(&mut self, accel_g: [f32; 3]) {
        if !(accel_g[0].is_finite() && accel_g[1].is_finite() && accel_g[2].is_finite()) {
            return;
        }
        let mag = (accel_g[0] * accel_g[0] + accel_g[1] * accel_g[1] + accel_g[2] * accel_g[2]).sqrt();
        if !(0.25..=4.0).contains(&mag) {
            return;
        }
        let hat = [accel_g[0] / mag, accel_g[1] / mag, accel_g[2] / mag];
        if !self.has_gravity {
            self.world_up = hat;
            self.has_gravity = true;
        }
        self.pending_accel = Some((hat, mag));
    }

    fn step_gravity(&mut self, omega_dps: [f32; 3], dt: f32) {
        if !self.has_gravity {
            return;
        }
        // World-fixed up vector rotates in body frame as du/dt = u x omega.
        let wx = omega_dps[0] * DEG_TO_RAD;
        let wy = omega_dps[1] * DEG_TO_RAD;
        let wz = omega_dps[2] * DEG_TO_RAD;
        let u = self.world_up;
        let nx = u[0] + (u[1] * wz - u[2] * wy) * dt;
        let ny = u[1] + (u[2] * wx - u[0] * wz) * dt;
        let nz = u[2] + (u[0] * wy - u[1] * wx) * dt;
        let len = (nx * nx + ny * ny + nz * nz).sqrt();
        if len > 1e-5 {
            self.world_up = [nx / len, ny / len, nz / len];
        }

        // Fuse with accelerometer only when magnitude is near 1g (ignores violent linear shakes).
        if let Some((a_hat, mag)) = self.pending_accel.take() {
            if (mag - 1.0).abs() <= 0.35 {
                let alpha = (dt / (GRAVITY_COMPLEMENTARY_TAU_SECS + dt)).clamp(0.001, 0.25);
                let bx = self.world_up[0] * (1.0 - alpha) + a_hat[0] * alpha;
                let by = self.world_up[1] * (1.0 - alpha) + a_hat[1] * alpha;
                let bz = self.world_up[2] * (1.0 - alpha) + a_hat[2] * alpha;
                let blen = (bx * bx + by * by + bz * bz).sqrt();
                if blen > 1e-5 {
                    self.world_up = [bx / blen, by / blen, bz / blen];
                }
            }
        }
    }

    /// Removes resting 3D MEMS bias, updates the gravity orientation estimate, projects into either
    /// Local or Global (gravity-aligned) space, and applies radial deadband, returning
    /// `(yaw_right_tps, pitch_up_tps)` in turns/sec.
    pub(crate) fn process_gyro(
        &mut self,
        raw_dps: [f32; 3],
        dt: f32,
        space: GyroSpace,
    ) -> (f32, f32) {
        if !(raw_dps[0].is_finite() && raw_dps[1].is_finite() && raw_dps[2].is_finite()) {
            return (0.0, 0.0);
        }
        let dt = dt.clamp(0.0005, 0.05);
        if self.samples < CALIB_MIN_SAMPLES || self.calib_elapsed < CALIB_MIN_SECS {
            let mag = (raw_dps[0] * raw_dps[0] + raw_dps[1] * raw_dps[1] + raw_dps[2] * raw_dps[2]).sqrt();
            if mag <= CALIB_MAX_DPS {
                self.sum[0] += raw_dps[0];
                self.sum[1] += raw_dps[1];
                self.sum[2] += raw_dps[2];
                self.samples += 1;
                self.calib_elapsed += dt;
                let n = self.samples as f32;
                self.bias = [self.sum[0] / n, self.sum[1] / n, self.sum[2] / n];
            }
            // Keep gravity estimate warm during initial calibration.
            let approx = [
                raw_dps[0] - self.bias[0],
                raw_dps[1] - self.bias[1],
                raw_dps[2] - self.bias[2],
            ];
            self.step_gravity(approx, dt);
            return (0.0, 0.0);
        }

        let w = [
            raw_dps[0] - self.bias[0],
            raw_dps[1] - self.bias[1],
            raw_dps[2] - self.bias[2],
        ];
        let w_mag = (w[0] * w[0] + w[1] * w[1] + w[2] * w[2]).sqrt();
        if w_mag < DRIFT_TRACK_DPS {
            let alpha = (dt / DRIFT_TRACK_TAU_SECS).min(0.05);
            self.bias[0] += w[0] * alpha;
            self.bias[1] += w[1] * alpha;
            self.bias[2] += w[2] * alpha;
        }

        self.step_gravity(w, dt);

        let (yaw_right_dps, pitch_up_dps) = match space {
            GyroSpace::Global if self.has_gravity => {
                let u = self.world_up;
                // Horizontal turn around real-world vertical axis (`-dot(w, u)` = CW looking down = turn right).
                let yaw = -(w[0] * u[0] + w[1] * u[1] + w[2] * u[2]);
                // Orthogonal horizontal-right pitch axis (projection of +X onto horizontal plane
                // perpendicular to `u`): eliminates yaw/pitch cross-talk even when held crooked,
                // with zero gimbal lock at any pitch angle.
                let rx = 1.0 - u[0] * u[0];
                let ry = -u[0] * u[1];
                let rz = -u[0] * u[2];
                let r_len_sq = rx * rx + ry * ry + rz * rz;
                let pitch = if r_len_sq > 0.04 {
                    let inv = 1.0 / r_len_sq.sqrt();
                    (w[0] * rx + w[1] * ry + w[2] * rz) * inv
                } else {
                    w[0]
                };
                (yaw, pitch)
            }
            _ => (-(w[1] + ROLL_BLEND * w[2]), w[0]),
        };

        let yaw_tps = yaw_right_dps / 360.0;
        let pitch_tps = pitch_up_dps / 360.0;
        let mag = yaw_tps.hypot(pitch_tps);
        if mag <= GYRO_DEAD_ZONE_TURNS_PER_SEC {
            return (0.0, 0.0);
        }
        let scale = (mag - GYRO_DEAD_ZONE_TURNS_PER_SEC) / mag;
        (yaw_tps * scale, pitch_tps * scale)
    }
}

pub(crate) struct BiasFilter {
    bias_yaw: f32,
    bias_pitch: f32,
    sum_yaw: f32,
    sum_pitch: f32,
    samples: u32,
    calib_elapsed: f32,
}

impl BiasFilter {
    pub(crate) const fn new() -> Self {
        Self {
            bias_yaw: 0.0,
            bias_pitch: 0.0,
            sum_yaw: 0.0,
            sum_pitch: 0.0,
            samples: 0,
            calib_elapsed: 0.0,
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::new();
    }

    /// Removes resting MEMS bias and applies radial deadband, returning `(yaw_right, pitch_up)` in turns/sec.
    /// Uses elapsed `dt` so calibration duration and drift tracking behave consistently across
    /// 60 Hz (Switch Pro), 250 Hz (Steam Deck / USB DS4), and 500–1000 Hz (DualSense).
    pub(crate) fn filter_turns_per_sec(&mut self, raw_yaw_dps: f32, raw_pitch_dps: f32, dt: f32) -> (f32, f32) {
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

#[cfg(not(target_os = "android"))]
mod desktop_hid {
    use super::*;

    const SWITCH_PRO_NEUTRAL_RUMBLE: [u8; 8] = [0x00, 0x01, 0x40, 0x40, 0x00, 0x01, 0x40, 0x40];

fn send_switch_pro_subcmd(
    dev: &hidapi::HidDevice,
    is_bluetooth: bool,
    counter: &mut u8,
    subcmd: u8,
    arg: u8,
) -> bool {
    // Match SDL_hidapi_switch.c: Bluetooth expects 49-byte output reports (`0x01`),
    // while USB expects 64-byte output reports.
    let len = if is_bluetooth { 49 } else { 64 };
    let mut pkt = [0u8; 64];
    pkt[0] = 0x01;
    pkt[1] = *counter & 0x0F;
    *counter = counter.wrapping_add(1);
    pkt[2..10].copy_from_slice(&SWITCH_PRO_NEUTRAL_RUMBLE);
    pkt[10] = subcmd;
    pkt[11] = arg;
    match dev.write(&pkt[..len]) {
        Ok(_) => true,
        Err(err) => {
            log::debug!("gyro: Switch subcmd 0x{subcmd:02X} (arg 0x{arg:02X}, bt={is_bluetooth}) failed: {err}");
            false
        }
    }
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

/// Writes a small Wii Remote register block via HID Output Report `0x16`.
fn send_wiimote_write_reg(dev: &hidapi::HidDevice, addr: u32, data: &[u8]) {
    let mut pkt = [0u8; 22];
    pkt[0] = 0x16; // Write Memory / Registers
    pkt[1] = 0x04; // Register space bit (0x04)
    pkt[2] = ((addr >> 16) & 0xFF) as u8;
    pkt[3] = ((addr >> 8) & 0xFF) as u8;
    pkt[4] = (addr & 0xFF) as u8;
    let len = data.len().min(16);
    pkt[5] = len as u8;
    pkt[6..6 + len].copy_from_slice(&data[..len]);
    let _ = dev.write(&pkt);
}

/// Initializes a raw-HID Wii Remote / Wii Remote Plus (Windows, macOS, or DolphinBar Mode 4):
/// activates the IR camera (Basic 10-byte mode), wakes MotionPlus in Nunchuk passthrough (`0x05`,
/// falling back gracefully if no Nunchuk is attached), and selects Data Reporting Mode `0x37`
/// (Core Buttons + Accel + 10-byte IR + 6-byte Extension).
fn init_wiimote(dev: &hidapi::HidDevice) {
    // 1. Enable IR pixel clock (0x13) and IR logic (0x1A).
    let _ = dev.write(&[0x13, 0x04]);
    thread::sleep(Duration::from_millis(15));
    let _ = dev.write(&[0x1A, 0x04]);
    thread::sleep(Duration::from_millis(15));
    // 2. Standard WiiBrew IR camera init + Wii sensitivity level 3 + Basic IR mode (0x01).
    send_wiimote_write_reg(dev, 0xB00030, &[0x08]);
    thread::sleep(Duration::from_millis(15));
    send_wiimote_write_reg(dev, 0xB00000, &[0x02, 0x00, 0x00, 0x71, 0x01, 0x00, 0xAA, 0x00, 0x64]);
    thread::sleep(Duration::from_millis(15));
    send_wiimote_write_reg(dev, 0xB0001A, &[0x63, 0x03]);
    thread::sleep(Duration::from_millis(15));
    send_wiimote_write_reg(dev, 0xB00033, &[0x01]);
    thread::sleep(Duration::from_millis(15));
    send_wiimote_write_reg(dev, 0xB00030, &[0x08]);
    thread::sleep(Duration::from_millis(15));
    // 3. Activate MotionPlus in Nunchuk passthrough mode (`0x05` -> interleaved MotionPlus + Nunchuk).
    send_wiimote_write_reg(dev, 0xA600FE, &[0x05]);
    thread::sleep(Duration::from_millis(25));
    // 4. Request continuous Data Reporting Mode `0x37` (Core + Accel + 10 B IR + 6 B Extension).
    let _ = dev.write(&[0x12, 0x04, 0x37]);
}

/// Converts Linux `hid-wiimote` `evdev` MotionPlus `ABS_RX`/`ABS_RY`/`ABS_RZ` units into
/// raw `(yaw_right_dps, pitch_up_dps)` for `BiasFilter`.
#[cfg(any(target_os = "linux", test))]
pub fn parse_wiimote_evdev_mp_dps(abs_rx_yaw: i32, abs_ry_roll: i32, abs_rz_pitch: i32) -> (f32, f32) {
    let yaw_left_dps = abs_rx_yaw as f32 * WIIMOTE_MP_EVDEV_DPS_PER_UNIT;
    let roll_cw_dps = abs_ry_roll as f32 * WIIMOTE_MP_EVDEV_DPS_PER_UNIT;
    let pitch_down_dps = abs_rz_pitch as f32 * WIIMOTE_MP_EVDEV_DPS_PER_UNIT;
    (-yaw_left_dps + ROLL_BLEND * roll_cw_dps, -pitch_down_dps)
}

#[cfg(target_os = "linux")]
mod linux_wiimote_evdev {
    use super::*;
    use std::fs::{self, File, OpenOptions};
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::PathBuf;

    const O_NONBLOCK: i32 = 0o4000;
    const EV_SYN: u16 = 0x00;
    const EV_ABS: u16 = 0x03;
    const SYN_REPORT: u16 = 0x00;
    const ABS_RX: u16 = 0x03;
    const ABS_RY: u16 = 0x04;
    const ABS_RZ: u16 = 0x05;
    const ABS_HAT0X: u16 = 0x10;
    const ABS_HAT0Y: u16 = 0x11;
    const ABS_HAT1X: u16 = 0x12;
    const ABS_HAT1Y: u16 = 0x13;
    const ABS_HAT2X: u16 = 0x14;
    const ABS_HAT2Y: u16 = 0x15;
    const ABS_HAT3X: u16 = 0x16;
    const ABS_HAT3Y: u16 = 0x17;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct InputEvent {
        tv_sec: isize,
        tv_usec: isize,
        kind: u16,
        code: u16,
        value: i32,
    }

    pub struct WiimoteEvdevPaths {
        pub ir: Option<PathBuf>,
        pub mp: Option<PathBuf>,
    }

    /// Scans `/sys/class/input/event*/device/name` for Linux `hid-wiimote` IR and MotionPlus nodes.
    pub fn find_devices() -> Option<WiimoteEvdevPaths> {
        let entries = fs::read_dir("/sys/class/input").ok()?;
        let mut ir = None;
        let mut mp = None;
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(name_str) = fname.to_str() else { continue };
            if !name_str.starts_with("event") {
                continue;
            }
            let dev_name_path = entry.path().join("device/name");
            let Ok(dev_name) = fs::read_to_string(&dev_name_path) else { continue };
            let trimmed = dev_name.trim();
            let dev_node = PathBuf::from("/dev/input").join(name_str);
            if trimmed == "Nintendo Wii Remote IR" && ir.is_none() {
                ir = Some(dev_node);
            } else if trimmed == "Nintendo Wii Remote Motion Plus" && mp.is_none() {
                mp = Some(dev_node);
            }
        }
        if ir.is_some() || mp.is_some() {
            Some(WiimoteEvdevPaths { ir, mp })
        } else {
            None
        }
    }

    fn open_nonblocking(path: &PathBuf) -> Option<File> {
        OpenOptions::new().read(true).custom_flags(O_NONBLOCK).open(path).ok()
    }

    fn drain_events(file: &mut File, out: &mut Vec<InputEvent>) -> Result<(), ()> {
        const EV_SIZE: usize = std::mem::size_of::<InputEvent>();
        let mut raw = [0u8; EV_SIZE * 32];
        loop {
            match file.read(&mut raw) {
                Ok(0) => return Err(()),
                Ok(n) => {
                    for chunk in raw[..n].chunks_exact(EV_SIZE) {
                        let ev = unsafe { std::ptr::read_unaligned(chunk.as_ptr() as *const InputEvent) };
                        out.push(ev);
                    }
                    if n < raw.len() {
                        return Ok(());
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
                Err(_) => return Err(()),
            }
        }
    }

    /// Streams Linux `hid-wiimote` IR camera + MotionPlus gyro into `shared` until disconnect,
    /// shutdown, or a higher-priority external controller appears.
    pub fn run_loop(
        paths: WiimoteEvdevPaths,
        shared: &Arc<Mutex<SharedState>>,
        stop: &Arc<AtomicBool>,
        gyro_enabled: &Arc<AtomicBool>,
    ) {
        let mut ir_file = paths.ir.as_ref().and_then(open_nonblocking);
        let mut mp_file = paths.mp.as_ref().and_then(open_nonblocking);
        if ir_file.is_none() && mp_file.is_none() {
            return;
        }
        let label = match (ir_file.is_some(), mp_file.is_some()) {
            (true, true) => "Nintendo Wii Remote (IR + MotionPlus)",
            (true, false) => "Nintendo Wii Remote (IR)",
            (false, true) => "Nintendo Wii Remote (MotionPlus)",
            (false, false) => return,
        };
        log::info!("gyro: connected {label} via Linux hid-wiimote evdev");
        if let Ok(mut s) = shared.lock() {
            s.device_name = Some(label.to_owned());
            s.recalibrate = false;
        }

        let mut ir_dots = [(1023u16, 1023u16); 4];
        let mut ir_tracker = WiimoteIrTracker::default();
        let mut last_ir_visible: Option<Instant> = None;
        let mut mp_axes = [0i32; 3];
        let mut mp_dirty = false;
        let mut filter = BiasFilter::new();
        let mut last_mp_sample: Option<Instant> = None;
        let mut events = Vec::with_capacity(64);
        let mut last_presence_check = Instant::now();

        while !stop.load(Ordering::Relaxed) {
            if let Ok(mut s) = shared.lock() {
                if s.recalibrate {
                    s.recalibrate = false;
                    filter.reset();
                    ir_tracker.reset();
                }
            }

            let want_gyro = gyro_enabled.load(Ordering::Relaxed);
            let now = Instant::now();
            let mut dyaw_total = 0.0f32;
            let mut dpitch_total = 0.0f32;

            if let Some(f) = ir_file.as_mut() {
                events.clear();
                if drain_events(f, &mut events).is_err() {
                    log::info!("gyro: Wii Remote IR evdev disconnected");
                    ir_file = None;
                } else {
                    for &ev in &events {
                        if ev.kind == EV_ABS {
                            let val = ev.value.clamp(0, 1023) as u16;
                            match ev.code {
                                ABS_HAT0X => ir_dots[0].0 = val,
                                ABS_HAT0Y => ir_dots[0].1 = val,
                                ABS_HAT1X => ir_dots[1].0 = val,
                                ABS_HAT1Y => ir_dots[1].1 = val,
                                ABS_HAT2X => ir_dots[2].0 = val,
                                ABS_HAT2Y => ir_dots[2].1 = val,
                                ABS_HAT3X => ir_dots[3].0 = val,
                                ABS_HAT3Y => ir_dots[3].1 = val,
                                _ => {}
                            }
                        } else if ev.kind == EV_SYN && ev.code == SYN_REPORT {
                            if let Some((dy, dp)) = ir_tracker.update(&ir_dots) {
                                last_ir_visible = Some(now);
                                if want_gyro {
                                    dyaw_total += dy;
                                    dpitch_total += dp;
                                }
                            }
                        }
                    }
                }
            }

            if let Some(f) = mp_file.as_mut() {
                events.clear();
                if drain_events(f, &mut events).is_err() {
                    log::info!("gyro: Wii Remote MotionPlus evdev disconnected");
                    mp_file = None;
                } else {
                    let ir_active = last_ir_visible.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(120));
                    for &ev in &events {
                        if ev.kind == EV_ABS {
                            match ev.code {
                                ABS_RX => {
                                    mp_axes[0] = ev.value;
                                    mp_dirty = true;
                                }
                                ABS_RY => {
                                    mp_axes[1] = ev.value;
                                    mp_dirty = true;
                                }
                                ABS_RZ => {
                                    mp_axes[2] = ev.value;
                                    mp_dirty = true;
                                }
                                _ => {}
                            }
                        } else if ev.kind == EV_SYN && ev.code == SYN_REPORT && mp_dirty {
                            mp_dirty = false;
                            let dt = last_mp_sample
                                .map(|prev| now.saturating_duration_since(prev).as_secs_f32().clamp(0.0005, 0.05))
                                .unwrap_or(1.0 / 100.0);
                            last_mp_sample = Some(now);
                            let (raw_yaw, raw_pitch) = parse_wiimote_evdev_mp_dps(mp_axes[0], mp_axes[1], mp_axes[2]);
                            let (yaw_tps, pitch_tps) = filter.filter_turns_per_sec(raw_yaw, raw_pitch, dt);
                            if want_gyro && !ir_active {
                                dyaw_total += yaw_tps * dt;
                                dpitch_total += pitch_tps * dt;
                            }
                        }
                    }
                }
            }

            if (dyaw_total != 0.0 || dpitch_total != 0.0) && want_gyro {
                if let Ok(mut s) = shared.lock() {
                    s.yaw_turns = (s.yaw_turns + dyaw_total).clamp(-1.0, 1.0);
                    s.pitch_turns = (s.pitch_turns + dpitch_total).clamp(-1.0, 1.0);
                }
            }

            if ir_file.is_none() && mp_file.is_none() {
                break;
            }
            // Periodically verify the sysfs node still exists (handles silent BT sleep/disconnect).
            if last_presence_check.elapsed() >= Duration::from_secs(2) {
                last_presence_check = now;
                let ir_gone = paths.ir.as_ref().is_some_and(|p| !p.exists());
                let mp_gone = paths.mp.as_ref().is_some_and(|p| !p.exists());
                if (paths.ir.is_none() || ir_gone) && (paths.mp.is_none() || mp_gone) {
                    log::info!("gyro: Wii Remote evdev disconnected");
                    break;
                }
            }
            thread::sleep(Duration::from_millis(4));
        }

        if let Ok(mut s) = shared.lock() {
            s.device_name = None;
            s.gamepad = None;
        }
    }
}

fn init_device(
    kind: GyroKind,
    pid: u16,
    dev: &hidapi::HidDevice,
    is_bluetooth: bool,
    gyro_enabled: bool,
    subcmd_counter: &mut u8,
) {
    match kind {
        GyroKind::SwitchPro | GyroKind::JoyConRight | GyroKind::JoyConLeft => {
            // Check if 0x30 full reports + live IMU are already streaming (e.g. Linux `hid_nintendo`
            // or macOS Bluetooth after GameController init); if so, avoid redundant subcommands
            // that could disturb the OS driver or stall macOS Bluetooth `IOHIDDeviceSetReport`.
            let mut probe = [0u8; 64];
            match dev.read_timeout(&mut probe, 30) {
                Ok(n) if n >= 49 && probe[0] == 0x30 => {
                    if !gyro_enabled || parse_report_dps(kind, &probe[..n], is_bluetooth).is_some() {
                        return;
                    }
                    // Already in 0x30 full mode; only enable IMU when gyro is desired.
                    let _ = send_switch_pro_subcmd(dev, is_bluetooth, subcmd_counter, 0x40, 0x01);
                    return;
                }
                _ => {}
            }
            if !is_bluetooth && kind == GyroKind::SwitchPro {
                send_switch_pro_usb_cmd(dev, 0x02); // USB handshake
                thread::sleep(Duration::from_millis(20));
                send_switch_pro_usb_cmd(dev, 0x04); // Force USB HID-only reporting
                thread::sleep(Duration::from_millis(20));
            }
            // Switch to full 60 Hz report mode (0x03, 0x30) and enable IMU (0x40, 0x01) if requested.
            if send_switch_pro_subcmd(dev, is_bluetooth, subcmd_counter, 0x03, 0x30) && gyro_enabled {
                thread::sleep(Duration::from_millis(20));
                let _ = send_switch_pro_subcmd(dev, is_bluetooth, subcmd_counter, 0x40, 0x01);
            }
        }
        GyroKind::Wiimote => {
            init_wiimote(dev);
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
        GyroKind::EightBitDoDInput => {
            if matches!(pid, 0x6003 | 0x6006 | 0x6009) {
                let mut feat = [0u8; 64];
                feat[0] = 0x06;
                let _ = dev.get_feature_report(&mut feat);
            }
        }
    }
}

/// Attempts to subscribe to a Cemuhook / DSU UDP server (DS4Windows, BetterJoy, DualSenseX,
/// SteamDeckGyroDSU) and stream gyro motion while active.
/// Returns `true` if a DSU session ran (so the caller can rescan immediately), or `false` if no
/// DSU server answered the initial probe.
fn try_poll_dsu_session(
    shared: &Arc<Mutex<SharedState>>,
    stop: &Arc<AtomicBool>,
    gyro_enabled: &Arc<AtomicBool>,
    gyro_space: &Arc<AtomicU8>,
) -> bool {
    if !gyro_enabled.load(Ordering::Relaxed) {
        return false;
    }
    let cfg = match shared.lock() {
        Ok(s) => s.dsu_config.clone(),
        Err(_) => return false,
    };
    let host = cfg.host.trim();
    if !cfg.enabled || host.is_empty() || cfg.port == 0 {
        return false;
    }
    let bind_addr = if host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost") {
        "127.0.0.1:0"
    } else {
        "0.0.0.0:0"
    };
    let Ok(sock) = std::net::UdpSocket::bind(bind_addr) else {
        return false;
    };
    let target = format!("{host}:{}", cfg.port);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(35)));
    let client_id = 0x5A4B_5230u32; // "ZKR0"
    let info_req = build_dsu_port_info_request(client_id);
    let all_req = build_dsu_data_request(client_id, None);
    let slot_reqs: [[u8; 28]; 4] = [
        build_dsu_data_request(client_id, Some(0)),
        build_dsu_data_request(client_id, Some(1)),
        build_dsu_data_request(client_id, Some(2)),
        build_dsu_data_request(client_id, Some(3)),
    ];
    let send_probe = || {
        if sock.send_to(&info_req, &target).is_err() {
            return false;
        }
        if sock.send_to(&all_req, &target).is_err() {
            return false;
        }
        for req in &slot_reqs {
            let _ = sock.send_to(req, &target);
        }
        true
    };
    if !send_probe() {
        return false;
    }

    // Probe for ~220 ms so slower local DSU bridges answer on first scan.
    let mut pkt = [0u8; 256];
    let mut first_sample = None;
    let probe_deadline = Instant::now() + Duration::from_millis(220);
    while Instant::now() < probe_deadline {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        if let Ok((n, _)) = sock.recv_from(&mut pkt) {
            if let Some(sample) = parse_dsu_pad_data(&pkt[..n]) {
                first_sample = Some(sample);
                break;
            }
        } else if Instant::now() + Duration::from_millis(20) < probe_deadline {
            let _ = sock.send_to(&all_req, &target);
        }
    }
    let Some(first) = first_sample else {
        return false;
    };

    let active_slot = first.slot;
    let slot_req = build_dsu_data_request(client_id, Some(active_slot));
    let label = format!("DSU UDP ({target} · Slot {})", active_slot + 1);
    log::info!("gyro: connected {label}");
    if let Ok(mut s) = shared.lock() {
        s.device_name = Some(label.clone());
        s.recalibrate = false;
    }

    let mut processor = GyroProcessor::new();
    if let Some(accel_g) = first.accel_g {
        processor.update_accel(accel_g);
    }
    let mut last_ts_us = Some(first.timestamp_us);
    let mut last_pkt_at = Instant::now();
    let mut last_keepalive = Instant::now();

    while !stop.load(Ordering::Relaxed) && gyro_enabled.load(Ordering::Relaxed) {
        if let Ok(mut s) = shared.lock() {
            if s.dsu_config != cfg {
                break;
            }
            if s.recalibrate {
                s.recalibrate = false;
                processor.reset();
            }
        }
        if last_keepalive.elapsed() >= Duration::from_secs(1) {
            last_keepalive = Instant::now();
            let _ = sock.send_to(&all_req, &target);
            let _ = sock.send_to(&slot_req, &target);
        }
        if last_pkt_at.elapsed() >= Duration::from_millis(2500) {
            log::info!("gyro: {label} timed out");
            break;
        }

        match sock.recv_from(&mut pkt) {
            Ok((first_n, _)) => {
                let mut batch_dyaw = 0.0f32;
                let mut batch_dpitch = 0.0f32;
                let space = GyroSpace::from_u8(gyro_space.load(Ordering::Relaxed));
                let mut process = |bytes: &[u8]| {
                    let Some(sample) = parse_dsu_pad_data(bytes) else {
                        return;
                    };
                    if sample.slot != active_slot {
                        return;
                    }
                    let now = Instant::now();
                    let dt = if let Some(prev_us) = last_ts_us {
                        let diff = sample.timestamp_us.saturating_sub(prev_us);
                        if diff > 0 && diff <= 50_000 {
                            (diff as f32 * 1e-6).clamp(0.0005, 0.05)
                        } else {
                            now.saturating_duration_since(last_pkt_at).as_secs_f32().clamp(0.0005, 0.05)
                        }
                    } else {
                        1.0 / 250.0
                    };
                    last_ts_us = Some(sample.timestamp_us);
                    last_pkt_at = now;
                    if let Some(accel_g) = sample.accel_g {
                        processor.update_accel(accel_g);
                    }
                    let (yaw_tps, pitch_tps) =
                        processor.process_gyro(sample.gyro_dps, dt, space);
                    batch_dyaw = (batch_dyaw + yaw_tps * dt).clamp(-1.0, 1.0);
                    batch_dpitch = (batch_dpitch + pitch_tps * dt).clamp(-1.0, 1.0);
                };
                process(&pkt[..first_n]);
                let _ = sock.set_nonblocking(true);
                for _ in 0..63 {
                    match sock.recv_from(&mut pkt) {
                        Ok((n, _)) => process(&pkt[..n]),
                        Err(_) => break,
                    }
                }
                let _ = sock.set_nonblocking(false);
                let _ = sock.set_read_timeout(Some(Duration::from_millis(40)));
                if batch_dyaw != 0.0 || batch_dpitch != 0.0 {
                    if let Ok(mut s) = shared.lock() {
                        s.yaw_turns = (s.yaw_turns + batch_dyaw).clamp(-1.0, 1.0);
                        s.pitch_turns = (s.pitch_turns + batch_dpitch).clamp(-1.0, 1.0);
                    }
                }
            }
            Err(_) => {}
        }
    }

    if let Ok(mut s) = shared.lock() {
        s.device_name = None;
    }
    true
}

struct CompanionJoyCon {
    dev: hidapi::HidDevice,
    kind: GyroKind,
    pid: u16,
    is_bluetooth: bool,
    calib: SwitchStickCalib,
    subcmd_counter: u8,
    simple_hid_reads: u32,
    simple_hid_retries: u32,
    in_simple_hid: bool,
    last_pkt_at: Instant,
    latest_pad: Option<(HidButtons, (f32, f32), (f32, f32))>,
}

fn open_companion_joycon(
    api: &hidapi::HidApi,
    target_kind: GyroKind,
    dead_paths: &[(std::ffi::CString, Instant)],
    buf: &mut [u8; 128],
) -> Option<CompanionJoyCon> {
    let mut matches: Vec<(u8, u16, bool, std::ffi::CString, String)> = api
        .device_list()
        .filter_map(|info| {
            let vid = info.vendor_id();
            let pid = info.product_id();
            let k = identify_device(vid, pid)?;
            if k != target_kind {
                return None;
            }
            let prio = hid_interface_priority(k, info.usage_page(), info.usage(), info.interface_number())?;
            let path = info.path().to_owned();
            if dead_paths.iter().any(|(dp, _)| *dp == path) {
                return None;
            }
            let is_bt = matches!(info.bus_type(), hidapi::BusType::Bluetooth);
            let name = info
                .product_string()
                .filter(|s| !s.trim().is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| k.display_name().to_owned());
            Some((prio, pid, is_bt, path, name))
        })
        .collect();
    matches.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, pid, is_bt, path, name) in matches {
        if let Ok(dev) = api.open_path(&path) {
            log::info!(
                "gyro: paired companion {name} ({:?}, {:04X}:{:04X}, {})",
                target_kind,
                NINTENDO_VID,
                pid,
                if is_bt { "BT" } else { "USB" }
            );
            let mut subcmd_counter = 0u8;
            // Companion half provides buttons & stick only; primary (Joy-Con R) drives gyro.
            init_device(target_kind, pid, &dev, is_bt, false, &mut subcmd_counter);
            for _ in 0..32 {
                match dev.read_timeout(buf, 0) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            return Some(CompanionJoyCon {
                dev,
                kind: target_kind,
                pid,
                is_bluetooth: is_bt,
                calib: SwitchStickCalib::default(),
                subcmd_counter,
                simple_hid_reads: 0,
                simple_hid_retries: 0,
                in_simple_hid: false,
                last_pkt_at: Instant::now(),
                latest_pad: None,
            });
        }
    }
    None
}

pub(super) fn poll_loop(
    shared: Arc<Mutex<SharedState>>,
    stop: Arc<AtomicBool>,
    gyro_enabled: Arc<AtomicBool>,
    gyro_space: Arc<AtomicU8>,
    native_hid_paused: Arc<AtomicBool>,
) {
    let mut api = match hidapi::HidApi::new() {
        Ok(api) => Some(api),
        Err(err) => {
            log::debug!("gyro: hidapi unavailable ({err})");
            None
        }
    };

    // Cooldown list for silent/stale Bluetooth HID nodes (e.g. macOS "twin" IORegistry echoes
    // after reconnect) so we rotate past a dead node to the live streaming one instead of looping.
    let mut dead_paths: Vec<(std::ffi::CString, Instant)> = Vec::new();
    // Backoff window when a Sony HID device (e.g. ViGEm emulated DS4) streams all-zero IMU
    // packets, allowing DSU UDP (DS4Windows) to take over without re-opening the dead HID node.
    let mut sony_zero_imu_block_until: Option<Instant> = None;
    let mut buf = [0u8; 128];
    while !stop.load(Ordering::Relaxed) {
        dead_paths.retain(|(_, ts)| ts.elapsed() < Duration::from_secs(15));
        if sony_zero_imu_block_until.is_some_and(|until| Instant::now() >= until) {
            sony_zero_imu_block_until = None;
        }

        let (dsu_enabled, dsu_prefer) = shared
            .lock()
            .map(|s| (s.dsu_config.enabled, s.dsu_config.prefer))
            .unwrap_or((true, false));

        if native_hid_paused.load(Ordering::Relaxed) {
            if let Ok(mut s) = shared.lock() {
                s.gamepad = None;
            }
            if try_poll_dsu_session(&shared, &stop, &gyro_enabled, &gyro_space) {
                continue;
            }
            if let Ok(mut s) = shared.lock() {
                s.device_name = None;
            }
            for _ in 0..50 {
                if stop.load(Ordering::Relaxed) || !native_hid_paused.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            continue;
        }

        if dsu_enabled
            && dsu_prefer
            && gyro_enabled.load(Ordering::Relaxed)
            && try_poll_dsu_session(&shared, &stop, &gyro_enabled, &gyro_space)
        {
            continue;
        }

        let mut candidates = Vec::new();
        if let Some(api) = api.as_mut() {
            let _ = api.refresh_devices();
            candidates = api
                .device_list()
                .filter_map(|info| {
                    let vid = info.vendor_id();
                    if vid == SONY_VID && sony_zero_imu_block_until.is_some() {
                        return None;
                    }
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
                    let is_dead = dead_paths.iter().any(|(dp, _)| *dp == path);
                    // Prefer fresh paths ahead of recently-silent ghost paths.
                    Some((!is_dead, kind.device_rank(), prio, kind, vid, pid, is_bluetooth, path, name))
                })
                .collect();
            candidates.sort_by(|a, b| (b.0, b.1, b.2).cmp(&(a.0, a.1, a.2)));
        }

        // On Linux/SteamOS, if `hid-wiimote` exposed evdev IR/MotionPlus nodes and no higher-ranked
        // external controller (DualSense/DS4/Switch Pro/Joy-Con R) is present, use Linux evdev directly
        // so we never fight the kernel `hid-wiimote` driver over raw hidraw.
        #[cfg(target_os = "linux")]
        {
            let best_hid_rank = candidates.first().map_or(0, |c| c.1);
            if best_hid_rank <= GyroKind::Wiimote.device_rank() {
                if let Some(evdev_paths) = linux_wiimote_evdev::find_devices() {
                    linux_wiimote_evdev::run_loop(evdev_paths, &shared, &stop, &gyro_enabled);
                    continue;
                }
            }
        }

        // Try matching HID interfaces in descending priority order so a root-only or busy
        // secondary interface can never block an accessible controller/IMU interface.
        let mut opened = None;
        if let Some(api) = api.as_ref() {
            for (_, _, _, kind, vid, pid, is_bluetooth, path, name) in candidates {
                match api.open_path(&path) {
                    Ok(dev) => {
                        opened = Some((dev, kind, vid, pid, is_bluetooth, path, name));
                        break;
                    }
                    Err(err) => {
                        log::debug!("gyro: could not open {name} ({:04X}:{:04X}): {err}", vid, pid);
                    }
                }
            }
        }

        let Some((dev, kind, vid, pid, is_bluetooth, opened_path, name)) = opened else {
            if try_poll_dsu_session(&shared, &stop, &gyro_enabled, &gyro_space) {
                continue;
            }
            if let Ok(mut s) = shared.lock() {
                s.device_name = None;
                s.gamepad = None;
            }
            // Wait up to 1.5 s before rescanning, waking within ~10 ms on shutdown.
            for _ in 0..150 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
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
        init_device(kind, pid, &dev, is_bluetooth, prev_gyro_enabled, &mut subcmd_counter);
        // Drain any reports queued in the OS HID ring buffer during init sleeps so
        // sticks and gyro begin with live zero-backlog packets.
        for _ in 0..64 {
            match dev.read_timeout(&mut buf, 0) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }

        // If a Joy-Con is connected, look for its opposite half right away so Bluetooth L+R
        // Joy-Con pairs act as a single combined dual-stick + gyro controller.
        let mut companion: Option<CompanionJoyCon> = kind
            .companion_joycon()
            .and_then(|comp_kind| api.as_ref().and_then(|a| open_companion_joycon(a, comp_kind, &dead_paths, &mut buf)));

        let display_label = |has_companion: bool, base: &str| -> String {
            if has_companion && kind.companion_joycon().is_some() {
                "Nintendo Joy-Con (L+R)".to_owned()
            } else {
                base.to_owned()
            }
        };
        if let Ok(mut s) = shared.lock() {
            s.device_name = Some(display_label(companion.is_some(), &name));
            s.recalibrate = false;
        }

        let mut processor = GyroProcessor::new();
        let mut switch_calib = SwitchStickCalib::default();
        let mut wiimote_ir = WiimoteIrTracker::default();
        let mut last_wiimote_ir_visible: Option<Instant> = None;
        let mut last_gyro_sample: Option<Instant> = None;
        let mut last_external_scan = Instant::now();
        let mut last_pkt_at = Instant::now();
        let mut received_any_packet = false;
        let mut in_simple_hid = false;
        let mut zero_imu_reads = 0u32;
        let mut wake_attempts = 0u32;
        let mut simple_hid_reads = 0u32;
        let mut simple_hid_retries = 0u32;
        let mut bt_basic_reads = 0u32;
        let mut bt_retry_attempts = 0u32;
        let mut sony_zero_imu_reads = 0u32;
        let mut primary_pad: Option<(HidButtons, (f32, f32), (f32, f32))> = None;
        let mut primary_pad_cleared = false;

        while !stop.load(Ordering::Relaxed) {
            if native_hid_paused.load(Ordering::Relaxed) {
                break;
            }
            let want_gyro = gyro_enabled.load(Ordering::Relaxed);
            let mut dsu_enabled = true;
            if let Ok(mut s) = shared.lock() {
                dsu_enabled = s.dsu_config.enabled;
                if dsu_enabled && s.dsu_config.prefer && want_gyro {
                    break;
                }
                if s.recalibrate {
                    s.recalibrate = false;
                    processor.reset();
                    wiimote_ir.reset();
                }
            }
            // Periodic 2-second scan:
            // - Steam Deck IMU: yield to any external gyro/IR controller.
            // - Solo Joy-Con (L): yield if Joy-Con (R) appears so Right Joy-Con owns IMU & pairs L+R.
            // - Solo Joy-Con (R): hot-attach Joy-Con (L) as companion when it wakes over Bluetooth.
            if last_external_scan.elapsed() >= Duration::from_secs(2)
                && (kind == GyroKind::SteamDeck
                    || kind == GyroKind::JoyConLeft
                    || (kind == GyroKind::JoyConRight && companion.is_none()))
            {
                last_external_scan = Instant::now();
                if kind == GyroKind::SteamDeck {
                    let mut found_external = false;
                    #[cfg(target_os = "linux")]
                    if linux_wiimote_evdev::find_devices().is_some() {
                        found_external = true;
                    }
                    if !found_external {
                        if let Some(api) = api.as_mut() {
                            let _ = api.refresh_devices();
                            found_external = api.device_list().any(|info| {
                                identify_device(info.vendor_id(), info.product_id()).is_some_and(|k| {
                                    k.device_rank() > GyroKind::SteamDeck.device_rank()
                                        && hid_interface_priority(
                                            k,
                                            info.usage_page(),
                                            info.usage(),
                                            info.interface_number(),
                                        )
                                        .is_some()
                                })
                            });
                        }
                    }
                    if found_external {
                        log::info!("gyro: external controller detected; yielding built-in Steam Deck IMU");
                        break;
                    }
                } else if kind == GyroKind::JoyConLeft {
                    if let Some(api) = api.as_mut() {
                        let _ = api.refresh_devices();
                        let found_right = api.device_list().any(|info| {
                            identify_device(info.vendor_id(), info.product_id()) == Some(GyroKind::JoyConRight)
                                && hid_interface_priority(
                                    GyroKind::JoyConRight,
                                    info.usage_page(),
                                    info.usage(),
                                    info.interface_number(),
                                )
                                .is_some()
                                && !dead_paths.iter().any(|(dp, _)| dp.as_c_str() == info.path())
                        });
                        if found_right {
                            log::info!("gyro: Joy-Con (R) detected; reconnecting as paired Joy-Con (L+R)");
                            break;
                        }
                    }
                } else if kind == GyroKind::JoyConRight && companion.is_none() {
                    if let Some(api) = api.as_mut() {
                        let _ = api.refresh_devices();
                        if let Some(comp) = open_companion_joycon(api, GyroKind::JoyConLeft, &dead_paths, &mut buf) {
                            companion = Some(comp);
                            if let Ok(mut s) = shared.lock() {
                                s.device_name = Some(display_label(true, &name));
                            }
                        }
                    }
                }
            }

            if want_gyro && !prev_gyro_enabled {
                // Player re-enabled gyro in settings: reset backoff so Steam Deck / Switch Pro IMU wakes promptly.
                wake_attempts = 0;
                zero_imu_reads = 0;
                sony_zero_imu_reads = 0;
                bt_retry_attempts = 0;
                simple_hid_retries = 0;
                if kind == GyroKind::SteamDeck {
                    send_steam_deck_enable_imu(&dev);
                } else if kind.is_switch_family() {
                    let _ = send_switch_pro_subcmd(&dev, is_bluetooth, &mut subcmd_counter, 0x40, 0x01);
                }
            }
            prev_gyro_enabled = want_gyro;

            let read_ms = if companion.is_some() { 8 } else { 40 };
            let mut pad_dirty = false;
            let mut batch_dyaw = 0.0f32;
            let mut batch_dpitch = 0.0f32;
            let mut primary_disconnect: Option<String> = None;
            let mut abort_for_dsu = false;

            match dev.read_timeout(&mut buf, read_ms) {
                Ok(0) => {
                    let silent = last_pkt_at.elapsed();
                    // In event-driven 0x3F Simple HID mode, Nintendo controllers only emit packets
                    // on input changes; do not clear or force-disconnect on idle silence.
                    if !in_simple_hid {
                        if !primary_pad_cleared && silent >= Duration::from_millis(320) {
                            primary_pad = None;
                            primary_pad_cleared = true;
                            pad_dirty = true;
                        }
                        if silent >= Duration::from_secs(3) {
                            if !received_any_packet {
                                log::info!("gyro: {name} sent no reports for 3s; marking path cooldown");
                                dead_paths.push((opened_path.clone(), Instant::now()));
                            }
                            break;
                        }
                    }
                }
                Ok(first_n) => {
                    last_pkt_at = Instant::now();
                    received_any_packet = true;
                    primary_pad_cleared = false;

                    for pkt_idx in 0..64 {
                        let n = if pkt_idx == 0 {
                            first_n
                        } else {
                            // Drain any queued HID reports non-blockingly so Windows' 32-report
                            // kernel FIFO never delays stick or gyro updates behind stale packets.
                            match dev.read_timeout(&mut buf, 0) {
                                Ok(0) => break,
                                Ok(n) => n,
                                Err(err) => {
                                    primary_disconnect = Some(err.to_string());
                                    break;
                                }
                            }
                        };
                        let now = Instant::now();
                        let pkt = &buf[..n];

                        if kind.is_switch_family() && n > 0 {
                            if pkt[0] == 0x30 {
                                in_simple_hid = false;
                                simple_hid_reads = 0;
                                simple_hid_retries = 0;
                            } else if pkt[0] == 0x3F {
                                in_simple_hid = true;
                            }
                        }

                        let parsed_pad = parse_gamepad_report(kind, pkt, is_bluetooth, &mut switch_calib);
                        let parsed_gyro = parse_report_imu(kind, pkt, is_bluetooth);
                        let parsed_ir = if kind == GyroKind::Wiimote {
                            parse_wiimote_ir_report(pkt).and_then(|dots| wiimote_ir.update(&dots))
                        } else {
                            None
                        };
                        if parsed_ir.is_some() {
                            last_wiimote_ir_visible = Some(now);
                        }

                        if let Some(pad_state) = parsed_pad {
                            primary_pad = Some(pad_state);
                            pad_dirty = true;
                        }
                        if parsed_gyro.is_some() || parsed_ir.is_some() {
                            let ir_active = last_wiimote_ir_visible
                                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(120));
                            let space = GyroSpace::from_u8(gyro_space.load(Ordering::Relaxed));
                            let gyro_integration = parsed_gyro.map(|imu| {
                                zero_imu_reads = 0;
                                sony_zero_imu_reads = 0;
                                wake_attempts = 0;
                                bt_basic_reads = 0;
                                bt_retry_attempts = 0;
                                let dt = last_gyro_sample
                                    .map(|prev| now.saturating_duration_since(prev).as_secs_f32().clamp(0.0005, 0.05))
                                    .unwrap_or(1.0 / 60.0);
                                last_gyro_sample = Some(now);
                                if let Some(accel_g) = imu.accel_g {
                                    processor.update_accel(accel_g);
                                }
                                let (yaw_tps, pitch_tps) = processor.process_gyro(imu.gyro_dps, dt, space);
                                (yaw_tps * dt, pitch_tps * dt)
                            });
                            if let Some((dyaw, dpitch)) = parsed_ir {
                                batch_dyaw = (batch_dyaw + dyaw).clamp(-1.0, 1.0);
                                batch_dpitch = (batch_dpitch + dpitch).clamp(-1.0, 1.0);
                            } else if !ir_active {
                                if let Some((dyaw, dpitch)) = gyro_integration {
                                    batch_dyaw = (batch_dyaw + dyaw).clamp(-1.0, 1.0);
                                    batch_dpitch = (batch_dpitch + dpitch).clamp(-1.0, 1.0);
                                }
                            }
                        }

                        if parsed_gyro.is_none()
                            && want_gyro
                            && dsu_enabled
                            && matches!(kind, GyroKind::DualSense | GyroKind::DualShock4)
                        {
                            let is_sony_imu_pkt = (kind == GyroKind::DualSense
                                && (pkt[0] == 0x31 || (!is_bluetooth && pkt[0] == 0x01 && pkt.len() >= 22)))
                                || (kind == GyroKind::DualShock4
                                    && (pkt[0] == 0x11 || (!is_bluetooth && pkt[0] == 0x01 && pkt.len() >= 19)))
                                || (is_bluetooth && pkt[0] == 0x01 && bt_retry_attempts >= 4);
                            if is_sony_imu_pkt {
                                sony_zero_imu_reads = sony_zero_imu_reads.saturating_add(1);
                                if sony_zero_imu_reads >= 90 {
                                    log::info!(
                                        "gyro: {name} reported {} consecutive zero-IMU packets; backing off Sony HID for 30s to probe DSU",
                                        sony_zero_imu_reads
                                    );
                                    sony_zero_imu_block_until = Some(Instant::now() + Duration::from_secs(30));
                                    abort_for_dsu = true;
                                    break;
                                }
                            }
                        }

                        // Rate-limited, capped IMU wake-up with exponential backoff (never spams HID writes).
                        if parsed_gyro.is_none() && want_gyro && wake_attempts < 5 {
                            let threshold = 15u32.saturating_mul(3u32.saturating_pow(wake_attempts));
                            if kind.is_switch_family() && n >= 49 && pkt[0] == 0x30 {
                                zero_imu_reads = zero_imu_reads.saturating_add(1);
                                if zero_imu_reads >= threshold {
                                    zero_imu_reads = 0;
                                    wake_attempts += 1;
                                    let _ = send_switch_pro_subcmd(&dev, is_bluetooth, &mut subcmd_counter, 0x40, 0x01);
                                }
                            } else if kind == GyroKind::SteamDeck
                                && ((n >= 36 && pkt[0] == 0x01 && pkt[2] == 0x09)
                                    || (n >= 37 && pkt[0] == 0x00 && pkt[1] == 0x01 && pkt[3] == 0x09))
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
                            && pkt[0] == 0x01
                            && bt_retry_attempts < 4
                        {
                            bt_basic_reads = bt_basic_reads.saturating_add(1);
                            let threshold = 20u32.saturating_mul(2u32.saturating_pow(bt_retry_attempts));
                            if bt_basic_reads >= threshold {
                                bt_basic_reads = 0;
                                bt_retry_attempts += 1;
                                request_sony_calibration_feature(kind, &dev, true);
                            }
                        } else if kind.is_switch_family()
                            && n > 0
                            && pkt[0] == 0x3F
                            && simple_hid_retries < 4
                        {
                            // Capped exponential retry to upgrade 0x3F Simple HID into 0x30 full mode
                            // without spamming synchronous macOS Bluetooth `IOHIDDeviceSetReport`.
                            simple_hid_reads = simple_hid_reads.saturating_add(1);
                            let threshold = 5u32.saturating_mul(3u32.saturating_pow(simple_hid_retries));
                            if simple_hid_reads >= threshold {
                                simple_hid_reads = 0;
                                simple_hid_retries += 1;
                                if send_switch_pro_subcmd(&dev, is_bluetooth, &mut subcmd_counter, 0x03, 0x30)
                                    && want_gyro
                                {
                                    let _ = send_switch_pro_subcmd(&dev, is_bluetooth, &mut subcmd_counter, 0x40, 0x01);
                                }
                            }
                        }
                    }
                }
                Err(err) => {
                    primary_disconnect = Some(err.to_string());
                }
            }

            // Poll companion Joy-Con (e.g. Joy-Con L paired with Joy-Con R) non-blockingly.
            let mut drop_companion = false;
            if let Some(comp) = companion.as_mut() {
                let mut got_comp_pkt = false;
                for _ in 0..32 {
                    match comp.dev.read_timeout(&mut buf, 0) {
                        Ok(0) => break,
                        Ok(n) => {
                            got_comp_pkt = true;
                            comp.last_pkt_at = Instant::now();
                            let pkt = &buf[..n];
                            if n > 0 {
                                if pkt[0] == 0x30 {
                                    comp.in_simple_hid = false;
                                    comp.simple_hid_reads = 0;
                                    comp.simple_hid_retries = 0;
                                } else if pkt[0] == 0x3F {
                                    comp.in_simple_hid = true;
                                    if comp.simple_hid_retries < 4 {
                                        comp.simple_hid_reads = comp.simple_hid_reads.saturating_add(1);
                                        let threshold = 5u32.saturating_mul(3u32.saturating_pow(comp.simple_hid_retries));
                                        if comp.simple_hid_reads >= threshold {
                                            comp.simple_hid_reads = 0;
                                            comp.simple_hid_retries += 1;
                                            let _ = send_switch_pro_subcmd(
                                                &comp.dev,
                                                comp.is_bluetooth,
                                                &mut comp.subcmd_counter,
                                                0x03,
                                                0x30,
                                            );
                                        }
                                    }
                                }
                            }
                            if let Some(parsed) =
                                parse_gamepad_report(comp.kind, pkt, comp.is_bluetooth, &mut comp.calib)
                            {
                                comp.latest_pad = Some(parsed);
                                pad_dirty = true;
                            }
                        }
                        Err(err) => {
                            log::info!("gyro: companion {:?} disconnected ({err})", comp.kind);
                            drop_companion = true;
                            break;
                        }
                    }
                }
                if !got_comp_pkt && !comp.in_simple_hid {
                    if comp.last_pkt_at.elapsed() >= Duration::from_secs(3) {
                        log::info!("gyro: companion {:?} timed out", comp.kind);
                        drop_companion = true;
                    } else if comp.last_pkt_at.elapsed() >= Duration::from_millis(320) && comp.latest_pad.is_some() {
                        comp.latest_pad = None;
                        pad_dirty = true;
                    }
                }
            }
            if drop_companion {
                companion = None;
                pad_dirty = true;
                if let Ok(mut s) = shared.lock() {
                    s.device_name = Some(display_label(false, &name));
                }
            }

            if pad_dirty || batch_dyaw != 0.0 || batch_dpitch != 0.0 {
                let merged = if companion.is_some() {
                    merge_joycon_pair(kind, primary_pad, companion.as_ref().and_then(|c| c.latest_pad))
                } else {
                    primary_pad
                };
                let comp_pid = companion.as_ref().map(|c| c.pid);
                let pad_name = display_label(companion.is_some(), &name);
                if let Ok(mut s) = shared.lock() {
                    if pad_dirty {
                        match merged {
                            Some((buttons, left_stick, right_stick)) => match s.gamepad.as_mut() {
                                Some(existing)
                                    if existing.vid == vid
                                        && existing.pid == pid
                                        && existing.companion_pid == comp_pid =>
                                {
                                    existing.buttons = buttons;
                                    existing.left_stick = left_stick;
                                    existing.right_stick = right_stick;
                                }
                                _ => {
                                    s.gamepad = Some(HidGamepadState {
                                        vid,
                                        pid,
                                        companion_pid: comp_pid,
                                        name: pad_name,
                                        buttons,
                                        left_stick,
                                        right_stick,
                                    });
                                }
                            },
                            None => {
                                s.gamepad = None;
                            }
                        }
                    }
                    if batch_dyaw != 0.0 || batch_dpitch != 0.0 {
                        s.yaw_turns = (s.yaw_turns + batch_dyaw).clamp(-1.0, 1.0);
                        s.pitch_turns = (s.pitch_turns + batch_dpitch).clamp(-1.0, 1.0);
                    }
                }
            }

            if abort_for_dsu {
                break;
            }
            if let Some(err) = primary_disconnect {
                log::info!("gyro: {name} disconnected ({err})");
                break;
            }
        }

        if let Ok(mut s) = shared.lock() {
            s.device_name = None;
            s.gamepad = None;
        }
    }
}
}

#[cfg(all(not(target_os = "android"), test))]
pub use desktop_hid::parse_wiimote_evdev_mp_dps;
#[cfg(not(target_os = "android"))]
use desktop_hid::poll_loop;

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

    #[test]
    fn identifies_joycons_and_wiimotes_with_docked_steam_deck_priority() {
        assert_eq!(identify_device(0x057E, 0x2006), Some(GyroKind::JoyConLeft));
        assert_eq!(identify_device(0x057E, 0x2007), Some(GyroKind::JoyConRight));
        assert_eq!(identify_device(0x057E, 0x0306), Some(GyroKind::Wiimote));
        assert_eq!(identify_device(0x057E, 0x0330), Some(GyroKind::Wiimote));

        // Right Joy-Con outranks Left Joy-Con (so L+R pair aims with Right Joy-Con like Switch),
        // and all external controllers outrank the built-in Steam Deck IMU (docked Deck support).
        assert!(GyroKind::JoyConRight.device_rank() > GyroKind::JoyConLeft.device_rank());
        assert!(GyroKind::JoyConLeft.device_rank() > GyroKind::SteamDeck.device_rank());
        assert!(GyroKind::Wiimote.device_rank() > GyroKind::SteamDeck.device_rank());
        assert!(GyroKind::SwitchPro.device_rank() > GyroKind::SteamDeck.device_rank());
    }

    #[test]
    fn parses_joycon_left_and_right_imu_orientation_and_half_isolation() {
        // Right Joy-Con negates raw Y & Z relative to Left Joy-Con / Pro Controller (hid-nintendo.c).
        let mut pkt = [0u8; 49];
        pkt[0] = 0x30;
        for s in 0..3 {
            let off = 13 + s * 12 + 6;
            pkt[off..off + 2].copy_from_slice(&0i16.to_le_bytes());
            pkt[off + 2..off + 4].copy_from_slice(&(-1000i16).to_le_bytes()); // raw gy
            pkt[off + 4..off + 6].copy_from_slice(&(-1000i16).to_le_bytes()); // raw gz
        }
        let (l_yaw, l_pitch) = parse_report_dps(GyroKind::JoyConLeft, &pkt, true).unwrap();
        let (r_yaw, r_pitch) = parse_report_dps(GyroKind::JoyConRight, &pkt, true).unwrap();
        assert!((l_yaw - 70.0).abs() < 0.1 && (l_pitch - 70.0).abs() < 0.1);
        assert!((r_yaw - (-70.0)).abs() < 0.1 && (r_pitch - (-70.0)).abs() < 0.1);

        // Joy-Con (R) must ignore unused left-half bytes/stick and Joy-Con (L) must ignore right-half.
        let mut pad_pkt = [0u8; 49];
        pad_pkt[0] = 0x30;
        pad_pkt[3] = 0x80; // ZR
        pad_pkt[5] = 0x80; // ZL
        let mut calib = SwitchStickCalib::default();
        let (r_btns, r_left, _) = parse_gamepad_report(GyroKind::JoyConRight, &pad_pkt, true, &mut calib).unwrap();
        assert!(r_btns.contains(Button::RightTrigger2) && !r_btns.contains(Button::LeftTrigger2));
        assert_eq!(r_left, (0.0, 0.0));
        let (l_btns, _, l_right) = parse_gamepad_report(GyroKind::JoyConLeft, &pad_pkt, true, &mut calib).unwrap();
        assert!(l_btns.contains(Button::LeftTrigger2) && !l_btns.contains(Button::RightTrigger2));
        assert_eq!(l_right, (0.0, 0.0));
    }

    #[test]
    fn parses_wiimote_motionplus_ir_and_nunchuk_passthrough() {
        // MotionPlus slow-mode gyro packet (ext[5] & 0x02 != 0, slow bits set in ext[3]&0x03 & ext[4]&0x02):
        // yaw_raw = 8192 - 1862 (~-100 dps left -> +100 dps right), roll_raw = 8192, pitch_raw = 8192 - 1862 (~+100 dps up).
        let pack_mp = |yaw: u16, roll: u16, pitch: u16, slow: bool| -> [u8; 6] {
            let s3 = if slow { 0x03 } else { 0x00 };
            let s4 = if slow { 0x02 } else { 0x00 };
            [
                (yaw & 0xFF) as u8,
                (roll & 0xFF) as u8,
                (pitch & 0xFF) as u8,
                (((yaw >> 8) as u8) << 2) | s3,
                (((roll >> 8) as u8) << 2) | s4,
                (((pitch >> 8) as u8) << 2) | 0x02, // bit 1 = MotionPlus frame
            ]
        };
        let mut rpt = [0u8; 22];
        rpt[0] = 0x37;
        rpt[16..22].copy_from_slice(&pack_mp(8192 - 1862, 8192, 8192 - 1862, true));
        let (yaw, pitch) = parse_report_dps(GyroKind::Wiimote, &rpt, true).unwrap();
        assert!((yaw - 100.0).abs() < 0.5, "wiimote yaw={yaw}");
        assert!((pitch - 100.0).abs() < 0.5, "wiimote pitch={pitch}");

        // Linux hid-wiimote evdev MotionPlus units scale identically to raw slow mode * 9.
        #[cfg(not(target_os = "android"))]
        {
            let (ev_yaw, ev_pitch) = parse_wiimote_evdev_mp_dps(-1862 * 9, 0, -1862 * 9);
            assert!((ev_yaw - 100.0).abs() < 0.5, "evdev yaw={ev_yaw}");
            assert!((ev_pitch - 100.0).abs() < 0.5, "evdev pitch={ev_pitch}");
        }

        // Nunchuk passthrough packet (ext[5] & 0x02 == 0) must NOT parse as gyro, and MUST decode stick + B/Z/C!
        let mut nun = [0u8; 22];
        nun[0] = 0x37;
        nun[2] = 0x04; // Wiimote B trigger -> RightTrigger2
        nun[16] = 228; // Nunchuk stick right (+1.0)
        nun[17] = 28;  // Nunchuk stick down (-1.0)
        nun[21] = 0x00; // bit 1 = 0 (passthrough), bit 2 = 0 (Z pressed), bit 3 = 0 (C pressed)
        assert!(parse_report_dps(GyroKind::Wiimote, &nun, true).is_none());
        let mut calib = SwitchStickCalib::default();
        let (btns, left, _) = parse_gamepad_report(GyroKind::Wiimote, &nun, true, &mut calib).unwrap();
        assert!(btns.contains(Button::RightTrigger2)); // Wiimote B
        assert!(btns.contains(Button::LeftTrigger2));  // Nunchuk Z
        assert!(btns.contains(Button::LeftTrigger));   // Nunchuk C
        assert!(left.0 > 0.95 && left.1 < -0.95, "nunchuk stick={left:?}");

        // Wiimote IR tracker: pointing right moves sensor-bar dots left (-dx -> +yaw_right),
        // and losing 1 of 2 dots absorbs the midpoint shift with zero snap!
        let mut ir = WiimoteIrTracker::default();
        assert_eq!(ir.update(&[(500, 380), (600, 380), (1023, 1023), (1023, 1023)]), Some((0.0, 0.0)));
        let (dy, dp) = ir.update(&[(480, 370), (580, 370), (1023, 1023), (1023, 1023)]).unwrap();
        assert!(dy > 0.003 && dp > 0.001, "IR right+up expected +yaw,+pitch, got ({dy}, {dp})");
        // Dot 1 momentarily occluded -> visible count changes 2 -> 1 -> zero snap!
        assert_eq!(ir.update(&[(480, 370), (1023, 1023), (1023, 1023), (1023, 1023)]), Some((0.0, 0.0)));
        // No dots visible -> returns None so MotionPlus gyro seamlessly takes over.
        assert_eq!(ir.update(&[(1023, 1023); 4]), None);
    }

    #[test]
    fn dsu_protocol_request_crc_and_pad_data_roundtrip() {
        // Standard IEEE CRC32 check vector: "123456789" -> 0xCBF43926
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);

        let req = build_dsu_data_request(0x1234_5678, None);
        assert_eq!(&req[0..4], b"DSUC");
        assert_eq!(u16::from_le_bytes([req[4], req[5]]), 1001);
        assert_eq!(u16::from_le_bytes([req[6], req[7]]), 12);
        assert_eq!(u32::from_le_bytes(req[16..20].try_into().unwrap()), 0x0010_0002);
        assert_eq!(req[20], 0); // all slots
        let wire_crc = u32::from_le_bytes(req[8..12].try_into().unwrap());
        let mut check = req;
        check[8..12].fill(0);
        assert_eq!(crc32_ieee(&check), wire_crc);

        // Build a valid 100-byte DS4Windows / Cemuhook `0x100002` Pad Data response.
        let mut rsp = [0u8; 100];
        rsp[0..4].copy_from_slice(b"DSUS");
        rsp[4..6].copy_from_slice(&1001u16.to_le_bytes());
        rsp[6..8].copy_from_slice(&84u16.to_le_bytes());
        rsp[12..16].copy_from_slice(&0xCAFE_BABEu32.to_le_bytes());
        rsp[16..20].copy_from_slice(&0x0010_0002u32.to_le_bytes());
        rsp[20] = 0; // slot 0
        rsp[21] = 2; // Connected
        rsp[22] = 2; // Full gyro
        rsp[31] = 1; // Active
        rsp[68..76].copy_from_slice(&123_456_789u64.to_le_bytes());
        rsp[88..92].copy_from_slice(&45.0_f32.to_le_bytes()); // pitch up
        rsp[92..96].copy_from_slice(&90.0_f32.to_le_bytes()); // yaw right
        rsp[96..100].copy_from_slice(&10.0_f32.to_le_bytes()); // roll right
        let crc = crc32_ieee(&rsp);
        rsp[8..12].copy_from_slice(&crc.to_le_bytes());

        let parsed = parse_dsu_pad_data(&rsp).expect("valid DSU packet must parse");
        assert_eq!(parsed.slot, 0);
        assert_eq!(parsed.timestamp_us, 123_456_789);
        assert!((parsed.pitch_up_dps - 45.0).abs() < 1e-4);
        assert!((parsed.yaw_right_dps - (90.0 + ROLL_BLEND * 10.0)).abs() < 1e-4);

        // Corrupted CRC must be rejected.
        let mut bad_crc = rsp;
        bad_crc[99] ^= 0xFF;
        assert!(parse_dsu_pad_data(&bad_crc).is_none());

        // Disconnected slot must be ignored.
        let mut disc = rsp;
        disc[21] = 0;
        disc[8..12].fill(0);
        let c = crc32_ieee(&disc);
        disc[8..12].copy_from_slice(&c.to_le_bytes());
        assert!(parse_dsu_pad_data(&disc).is_none());
    }

    #[test]
    fn parses_switch_simple_hid_0x3f_and_subcmd_reply_0x21() {
        let mut calib = SwitchStickCalib::default();
        // Switch Pro 0x3F Simple HID fallback (e.g. macOS Bluetooth before/without 0x30 switch):
        // A (0x02), ZL (0x40), Plus (0x02), Hat East (2 = DPadRight), LX right (+1), LY up (+1).
        let mut pro_3f = [0u8; 12];
        pro_3f[0] = 0x3F;
        pro_3f[1] = 0x02 | 0x40;
        pro_3f[2] = 0x02;
        pro_3f[3] = 2;
        pro_3f[4..6].copy_from_slice(&65535u16.to_le_bytes());
        pro_3f[6..8].copy_from_slice(&0u16.to_le_bytes());
        pro_3f[8..10].copy_from_slice(&32768u16.to_le_bytes());
        pro_3f[10..12].copy_from_slice(&32768u16.to_le_bytes());
        let (btns, left, right) = parse_gamepad_report(GyroKind::SwitchPro, &pro_3f, true, &mut calib).unwrap();
        assert!(btns.contains(Button::East));
        assert!(btns.contains(Button::LeftTrigger2));
        assert!(btns.contains(Button::Start));
        assert!(btns.contains(Button::DPadRight));
        assert!(left.0 > 0.99 && left.1 > 0.99, "left={left:?}");
        assert!(right.0.abs() < 0.01 && right.1.abs() < 0.01, "right={right:?}");

        // Subcommand reply 0x21 carries the same 12-byte button/stick header as 0x30.
        let mut reply_21 = [0u8; 49];
        reply_21[0] = 0x21;
        reply_21[3] = 0x80; // ZR
        reply_21[6] = 0x00;
        reply_21[7] = 0x08;
        reply_21[8] = 0x80;
        let (btns21, _, _) = parse_gamepad_report(GyroKind::SwitchPro, &reply_21, true, &mut calib).unwrap();
        assert!(btns21.contains(Button::RightTrigger2));
    }

    #[test]
    fn merges_paired_joycon_l_and_r_buttons_and_sticks() {
        let mut right_btns = HidButtons::default();
        right_btns.set(Button::East, true); // A
        right_btns.set(Button::RightTrigger2, true); // ZR
        let mut left_btns = HidButtons::default();
        left_btns.set(Button::LeftTrigger2, true); // ZL
        left_btns.set(Button::DPadUp, true);

        let (merged_btns, left, right) = merge_joycon_pair(
            GyroKind::JoyConRight,
            Some((right_btns, (0.0, 0.0), (0.6, -0.4))),
            Some((left_btns, (-0.8, 0.9), (0.0, 0.0))),
        )
        .unwrap();
        assert!(merged_btns.contains(Button::East));
        assert!(merged_btns.contains(Button::RightTrigger2));
        assert!(merged_btns.contains(Button::LeftTrigger2));
        assert!(merged_btns.contains(Button::DPadUp));
        assert_eq!(left, (-0.8, 0.9));
        assert_eq!(right, (0.6, -0.4));
    }

    #[test]
    fn parses_8bitdo_dinput_gamepad_and_gyro() {
        assert_eq!(identify_device(0x2DC8, 0x6012), Some(GyroKind::EightBitDoDInput));
        assert_eq!(identify_device(0x2DC8, 0x6011), Some(GyroKind::EightBitDoDInput));
        assert_eq!(identify_device(0x2DC8, 0x6003), Some(GyroKind::EightBitDoDInput));
        assert_eq!(identify_device(0x2DC8, 0x6009), Some(GyroKind::EightBitDoDInput));

        let mut calib = SwitchStickCalib::default();
        let mut pkt = [0u8; 27];
        pkt[0] = 0x04;
        pkt[1] = 0; // D-pad up
        pkt[2] = 0x7F; // LX centered -> 0.0
        pkt[3] = 0x00; // LY full up -> +1.0 (negated ~+0.99)
        pkt[4] = 0xFF; // RX full right -> +1.0
        pkt[5] = 0x7F; // RY centered -> 0.0
        pkt[6] = 200; // R2 analog
        pkt[7] = 200; // L2 analog
        pkt[8] = 0x01 | 0x40; // South + L1
        pkt[9] = 0x08 | 0x20; // Start + L3

        let (btns, left, right) = parse_gamepad_report(GyroKind::EightBitDoDInput, &pkt, false, &mut calib).unwrap();
        assert!(btns.contains(Button::DPadUp));
        assert!(btns.contains(Button::South));
        assert!(btns.contains(Button::LeftTrigger));
        assert!(btns.contains(Button::LeftTrigger2));
        assert!(btns.contains(Button::RightTrigger2));
        assert!(btns.contains(Button::Start));
        assert!(btns.contains(Button::LeftThumb));
        assert_eq!(left.0, 0.0);
        assert!(left.1 > 0.98);
        assert_eq!(right.0, 1.0);
        assert_eq!(right.1, 0.0);

        // All-zero IMU payload must be rejected cleanly.
        assert!(parse_report_dps(GyroKind::EightBitDoDInput, &pkt, false).is_none());

        // Hardware -gy -> +pitch up; -gz -> +yaw right; +gx -> -ROLL_BLEND*gx yaw right.
        let lsb = (100.0 / EIGHTBITDO_DPS_PER_LSB).round() as i16;
        pkt[15] = 1; // non-zero accel sentinel
        pkt[21..23].copy_from_slice(&0i16.to_le_bytes());
        pkt[23..25].copy_from_slice(&(-lsb).to_le_bytes());
        pkt[25..27].copy_from_slice(&(-lsb).to_le_bytes());
        let (yaw, pitch) = parse_report_dps(GyroKind::EightBitDoDInput, &pkt, false).unwrap();
        assert!((yaw - 100.0).abs() < 0.2, "yaw={yaw}");
        assert!((pitch - 100.0).abs() < 0.2, "pitch={pitch}");
    }

    #[test]
    fn dualsense_zero_padded_0x01_and_sony_zero_imu_and_dsu_fixes() {
        let mut calib = SwitchStickCalib::default();
        // Zero-padded 78-byte basic 0x01 report even when OS reports BusType::Unknown (is_bluetooth=false)
        // must still decode basic layout buttons/triggers instead of USB bytes 8..10.
        let mut padded_basic = [0u8; 78];
        padded_basic[0] = 0x01;
        padded_basic[1] = 0x80;
        padded_basic[2] = 0x80;
        padded_basic[3] = 0x80;
        padded_basic[4] = 0x80;
        padded_basic[5] = 0x28; // Cross (0x20) + neutral hat (0x08)
        padded_basic[6] = 0x08; // R2 digital
        padded_basic[9] = 255;  // R2 analog
        let (btns, _, _) = parse_gamepad_report(GyroKind::DualSense, &padded_basic, false, &mut calib).unwrap();
        assert!(btns.contains(Button::South));
        assert!(btns.contains(Button::RightTrigger2));
        // All-zero Sony gyro payload must be ignored (e.g., ViGEm DS4).
        assert!(parse_report_dps(GyroKind::DualSense, &padded_basic, false).is_none());
        assert!(parse_report_dps(GyroKind::DualShock4, &padded_basic, false).is_none());

        // DSU port-info request & Pad Data packet with state=2, active=0 (DS4Windows quirk).
        let info = build_dsu_port_info_request(0x1234_5678);
        assert_eq!(&info[0..4], b"DSUC");
        assert_eq!(u32::from_le_bytes(info[16..20].try_into().unwrap()), 0x0010_0001);
        assert_eq!(u32::from_le_bytes(info[20..24].try_into().unwrap()), 4);
        assert_eq!(&info[24..28], &[0, 1, 2, 3]);
        let mut check_info = info;
        check_info[8..12].fill(0);
        assert_eq!(crc32_ieee(&check_info), u32::from_le_bytes(info[8..12].try_into().unwrap()));

        let mut rsp = [0u8; 100];
        rsp[0..4].copy_from_slice(b"DSUS");
        rsp[4..6].copy_from_slice(&1001u16.to_le_bytes());
        rsp[6..8].copy_from_slice(&84u16.to_le_bytes());
        rsp[16..20].copy_from_slice(&0x0010_0002u32.to_le_bytes());
        rsp[21] = 2; // Connected
        rsp[31] = 0; // active == 0 must STILL be accepted
        rsp[88..92].copy_from_slice(&(-30.0_f32).to_le_bytes());
        rsp[92..96].copy_from_slice(&60.0_f32.to_le_bytes());
        let crc = crc32_ieee(&rsp);
        rsp[8..12].copy_from_slice(&crc.to_le_bytes());
        let dsu = parse_dsu_pad_data(&rsp).expect("Connected state==2 with active==0 must parse");
        assert!((dsu.pitch_up_dps + 30.0).abs() < 1e-4);
        assert!((dsu.yaw_right_dps - 60.0).abs() < 1e-4);
    }

    #[test]
    fn gyro_processor_global_world_space_aligns_yaw_to_gravity() {
        let mut p = GyroProcessor::new();
        // Prime resting calibration at 60 Hz for 0.6 s with flat face-up gravity [0, +1g, 0].
        p.update_accel([0.0, 1.0, 0.0]);
        for _ in 0..40 {
            let (y, pt) = p.process_gyro([0.0, 0.0, 0.0], 1.0 / 60.0, GyroSpace::Global);
            assert_eq!((y, pt), (0.0, 0.0));
        }

        // 1. Flat controller: pure CW yaw around +Y (-180 dps) produces +0.5 turns/s right;
        //    pure roll around +Z produces ZERO yaw in Global space (unlike Local roll blend).
        p.update_accel([0.0, 1.0, 0.0]);
        let (yaw_flat, pitch_flat) = p.process_gyro([0.0, -180.0, 0.0], 1.0 / 60.0, GyroSpace::Global);
        assert!((yaw_flat - (0.5 - GYRO_DEAD_ZONE_TURNS_PER_SEC)).abs() < 0.005, "yaw_flat={yaw_flat}");
        assert!(pitch_flat.abs() < 1e-4, "pitch_flat={pitch_flat}");

        p.update_accel([0.0, 1.0, 0.0]);
        let (yaw_roll_global, _) = p.process_gyro([0.0, 0.0, -180.0], 1.0 / 60.0, GyroSpace::Global);
        let (yaw_roll_local, _) = p.process_gyro([0.0, 0.0, -180.0], 1.0 / 60.0, GyroSpace::Local);
        assert!(yaw_roll_global.abs() < 0.01, "rolling flat controller should not yaw in Global: {yaw_roll_global}");
        assert!(yaw_roll_local > 0.15, "rolling flat controller blends into yaw in Local: {yaw_roll_local}");

        // 2. Controller tilted 45° back (typical couch hold): world-up in body frame is [0, +0.707, -0.707].
        let mut p45 = GyroProcessor::new();
        let s45 = std::f32::consts::FRAC_1_SQRT_2;
        p45.update_accel([0.0, s45, -s45]);
        for _ in 0..40 {
            let _ = p45.process_gyro([0.0, 0.0, 0.0], 1.0 / 60.0, GyroSpace::Global);
        }
        // Turning right around real-world vertical axis: omega = -180 * u = [0, -180*s45, +180*s45].
        let (yaw_global_45, pitch_global_45) =
            p45.process_gyro([0.0, -180.0 * s45, 180.0 * s45], 1.0 / 60.0, GyroSpace::Global);
        let (yaw_local_45, _) =
            p45.process_gyro([0.0, -180.0 * s45, 180.0 * s45], 1.0 / 60.0, GyroSpace::Local);
        assert!(
            (yaw_global_45 - (0.5 - GYRO_DEAD_ZONE_TURNS_PER_SEC)).abs() < 0.005,
            "Global yaw at 45° tilt must stay full 1:1 speed: {yaw_global_45}"
        );
        assert!(pitch_global_45.abs() < 1e-4, "pitch_global_45={pitch_global_45}");
        assert!(yaw_local_45 < 0.30, "Local mode loses speed at 45° back tilt: {yaw_local_45}");

        // 3. Handheld held upright (triggers up): world-up is [0, 0, -1].
        let mut p_up = GyroProcessor::new();
        p_up.update_accel([0.0, 0.0, -1.0]);
        for _ in 0..40 {
            let _ = p_up.process_gyro([0.0, 0.0, 0.0], 1.0 / 60.0, GyroSpace::Global);
        }
        let (yaw_up, pitch_up) = p_up.process_gyro([0.0, 0.0, 180.0], 1.0 / 60.0, GyroSpace::Global);
        assert!((yaw_up - (0.5 - GYRO_DEAD_ZONE_TURNS_PER_SEC)).abs() < 0.005, "yaw_up={yaw_up}");
        assert!(pitch_up.abs() < 1e-4, "pitch_up={pitch_up}");

        // 4. Crooked roll (20° right): horizontal turn produces zero pitch cross-talk.
        let mut p_crooked = GyroProcessor::new();
        let angle = 20.0_f32.to_radians();
        let u = [-angle.sin(), angle.cos(), 0.0];
        p_crooked.update_accel(u);
        for _ in 0..40 {
            let _ = p_crooked.process_gyro([0.0, 0.0, 0.0], 1.0 / 60.0, GyroSpace::Global);
        }
        let (yc, pc) = p_crooked.process_gyro(
            [-180.0 * u[0], -180.0 * u[1], -180.0 * u[2]],
            1.0 / 60.0,
            GyroSpace::Global,
        );
        assert!((yc - (0.5 - GYRO_DEAD_ZONE_TURNS_PER_SEC)).abs() < 0.005, "yc={yc}");
        assert!(pc.abs() < 1e-3, "crooked hold must not leak yaw into pitch: pc={pc}");

        // 5. Fallback to Local when no accelerometer data has ever arrived.
        let mut p_no_accel = GyroProcessor::new();
        for _ in 0..40 {
            let _ = p_no_accel.process_gyro([0.0, 0.0, 0.0], 1.0 / 60.0, GyroSpace::Global);
        }
        let (y_fb, _) = p_no_accel.process_gyro([0.0, 0.0, -180.0], 1.0 / 60.0, GyroSpace::Global);
        assert!(y_fb > 0.15, "without accel, Global falls back to Local roll blend: {y_fb}");
    }

    #[test]
    fn hid_and_dsu_accel_parsing_matches_sdl_world_up_frame() {
        // DualSense USB flat face-up: accel = [0, +8192, 0] -> [0, +1g, 0].
        let mut ds = [0u8; 28];
        ds[0] = 0x01;
        ds[16..18].copy_from_slice(&100i16.to_le_bytes()); // non-zero gyro
        ds[24..26].copy_from_slice(&8192i16.to_le_bytes()); // +1g Y
        let imu = parse_report_imu(GyroKind::DualSense, &ds, false).unwrap();
        let a = imu.accel_g.unwrap();
        assert!((a[0]).abs() < 1e-4 && (a[1] - 1.0).abs() < 1e-4 && (a[2]).abs() < 1e-4);

        // Switch Pro flat face-up: raw +Z = +4096 -> SDL +Y = +1g.
        let mut sp = [0u8; 49];
        sp[0] = 0x30;
        for s in 0..3 {
            let off = 13 + s * 12;
            sp[off + 4..off + 6].copy_from_slice(&4096i16.to_le_bytes());
        }
        let imu_sp = parse_report_imu(GyroKind::SwitchPro, &sp, false).unwrap();
        let a_sp = imu_sp.accel_g.unwrap();
        assert!((a_sp[0]).abs() < 1e-4 && (a_sp[1] - 1.0).abs() < 1e-4 && (a_sp[2]).abs() < 1e-4);

        // Steam Deck flat screen-up: raw +Z = +16384 -> SDL +Y = +1g.
        let mut deck = [0u8; 64];
        deck[0] = 0x01;
        deck[2] = 0x09;
        deck[28..30].copy_from_slice(&16384i16.to_le_bytes());
        deck[30..32].copy_from_slice(&10i16.to_le_bytes());
        let imu_dk = parse_report_imu(GyroKind::SteamDeck, &deck, false).unwrap();
        let a_dk = imu_dk.accel_g.unwrap();
        assert!((a_dk[0]).abs() < 1e-4 && (a_dk[1] - 1.0).abs() < 1e-4 && (a_dk[2]).abs() < 1e-4);

        // DSU flat face-up: Cemuhook sends accel = [0, -1.0, 0] -> SDL [0, +1g, 0].
        let mut rsp = [0u8; 100];
        rsp[0..4].copy_from_slice(b"DSUS");
        rsp[4..6].copy_from_slice(&1001u16.to_le_bytes());
        rsp[6..8].copy_from_slice(&84u16.to_le_bytes());
        rsp[16..20].copy_from_slice(&0x0010_0002u32.to_le_bytes());
        rsp[21] = 2;
        rsp[80..84].copy_from_slice(&(-1.0_f32).to_le_bytes());
        let crc = crc32_ieee(&rsp);
        rsp[8..12].copy_from_slice(&crc.to_le_bytes());
        let dsu = parse_dsu_pad_data(&rsp).unwrap();
        let a_dsu = dsu.accel_g.unwrap();
        assert!((a_dsu[0]).abs() < 1e-4 && (a_dsu[1] - 1.0).abs() < 1e-4 && (a_dsu[2]).abs() < 1e-4);
    }
}
