//! game controllers, any the system knows, read through gilrs.

use gilrs::ev::filter::{axis_dpad_to_button, Filter};
use gilrs::{Axis, Button, EventType, Gamepad, Gilrs, GilrsBuilder};
use zakuro_core::services::hid::{InputState, PadState};

use crate::gyro::{GyroDelta, HidButtons, HidGamepadState};
use crate::input::{
    AimContribution, MOUSE_AIM, MOUSE_AIM_RECENTER, MOUSE_LOOK, MOUSE_LOOK_CENTER,
    MOUSE_LOOK_FREE, MOUSE_LOOK_HOLD, MOUSE_LOOK_RECENTER, MOUSE_RETICLE_CENTER,
};
use crate::settings::{ButtonLabels, CameraPanMode, GyroSpace, PadButtons, SprintMode};

/// On Windows, `gilrs` WGI `RawGameController` drops wired DualSense input and misreads
/// Switch Pro / 8BitDo Switch-mode `0x30` full-mode stick packets. On macOS, `gilrs` uses
/// `IOHIDManager` (which cannot parse Switch Pro / Joy-Con `0x30` Bluetooth full reports once
/// gyro/full mode is enabled, drops Bluetooth pads missing `kIOHIDLocationIDKey`, and cannot
/// merge Joy-Con L+R pairs). Native HID gamepad decoding in `gyro.rs` handles DualSense,
/// DualShock 4, Switch Pro, and single/paired Joy-Cons directly on Windows and macOS while
/// keeping Linux (`evdev`) untouched (overridable via `ZAKURO_HID_GAMEPAD=1/0`).
fn default_use_hid_gamepad() -> bool {
    match std::env::var("ZAKURO_HID_GAMEPAD").ok().as_deref() {
        Some("1" | "true" | "yes") => true,
        Some("0" | "false" | "no") => false,
        _ => cfg!(any(target_os = "windows", target_os = "macos", target_os = "android")),
    }
}

/// On Windows, `gilrs` defaults to Windows Gaming Input (`wgi`), which polls controllers on
/// an 8 ms background thread sleep (~125 Hz) and queues diffs over a channel. Polling XInput
/// synchronously on every frame eliminates that 8 ms thread floor for Xbox / XInput controllers
/// (overridable via `ZAKURO_XINPUT=1/0`).
fn default_use_xinput() -> bool {
    match std::env::var("ZAKURO_XINPUT").ok().as_deref() {
        Some("1" | "true" | "yes") => true,
        Some("0" | "false" | "no") => false,
        _ => cfg!(target_os = "windows"),
    }
}

#[cfg(any(windows, test))]
const XINPUT_TRIGGER_THRESHOLD: u8 = 102; // ~40% pull, matching TRIGGER_THRESHOLD and gyro.rs

/// Buttons and normalized sticks (`+x` right, `+y` up) decoded synchronously from XInput.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct XInputPadState {
    pub buttons: HidButtons,
    pub left_stick: (f32, f32),
    pub right_stick: (f32, f32),
}

#[cfg(any(windows, test))]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RawXInputGamepad {
    pub w_buttons: u16,
    pub b_left_trigger: u8,
    pub b_right_trigger: u8,
    pub s_thumb_lx: i16,
    pub s_thumb_ly: i16,
    pub s_thumb_rx: i16,
    pub s_thumb_ry: i16,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct RawXInputState {
    dw_packet_number: u32,
    gamepad: RawXInputGamepad,
}

#[cfg(any(not(target_os = "android"), test))]
#[inline]
pub(crate) fn norm_i16_axis(v: i16) -> f32 {
    if v < 0 {
        (v as f32 / 32768.0).clamp(-1.0, 1.0)
    } else {
        (v as f32 / 32767.0).clamp(-1.0, 1.0)
    }
}

/// Decodes raw XInput buttons, analog triggers, and raw un-deadzoned 16-bit thumbsticks.
#[cfg(any(windows, test))]
pub(crate) fn decode_xinput_gamepad(raw: RawXInputGamepad) -> XInputPadState {
    let mut buttons = HidButtons::default();
    let w = raw.w_buttons;
    buttons.set(Button::DPadUp, (w & 0x0001) != 0);
    buttons.set(Button::DPadDown, (w & 0x0002) != 0);
    buttons.set(Button::DPadLeft, (w & 0x0004) != 0);
    buttons.set(Button::DPadRight, (w & 0x0008) != 0);
    buttons.set(Button::Start, (w & 0x0010) != 0);
    buttons.set(Button::Select, (w & 0x0020) != 0);
    buttons.set(Button::LeftThumb, (w & 0x0040) != 0);
    buttons.set(Button::RightThumb, (w & 0x0080) != 0);
    buttons.set(Button::LeftTrigger, (w & 0x0100) != 0);
    buttons.set(Button::RightTrigger, (w & 0x0200) != 0);
    buttons.set(Button::Mode, (w & 0x0400) != 0); // Xbox Guide (via XInputGetStateEx)
    buttons.set(Button::South, (w & 0x1000) != 0);
    buttons.set(Button::East, (w & 0x2000) != 0);
    buttons.set(Button::West, (w & 0x4000) != 0);
    buttons.set(Button::North, (w & 0x8000) != 0);
    buttons.set(Button::LeftTrigger2, raw.b_left_trigger >= XINPUT_TRIGGER_THRESHOLD);
    buttons.set(Button::RightTrigger2, raw.b_right_trigger >= XINPUT_TRIGGER_THRESHOLD);
    XInputPadState {
        buttons,
        left_stick: (norm_i16_axis(raw.s_thumb_lx), norm_i16_axis(raw.s_thumb_ly)),
        right_stick: (norm_i16_axis(raw.s_thumb_rx), norm_i16_axis(raw.s_thumb_ry)),
    }
}

#[inline]
fn is_split_nintendo_hid(h: &HidGamepadState) -> bool {
    h.vid == 0x057E
        && h.companion_pid.is_none()
        && matches!(h.pid, 0x2006 | 0x2007 | 0x0306 | 0x0330)
}

#[inline]
fn matches_xinput_shadow(pad_uuid: [u8; 16], pad_name: &str, xinput_active: bool) -> bool {
    if !xinput_active {
        return false;
    }
    if pad_uuid == [0u8; 16] {
        return true;
    }
    let lower = pad_name.to_ascii_lowercase();
    lower.contains("xbox")
        || lower.contains("xinput")
        || lower.contains("x-box")
        || lower.contains("steam virtual")
}

#[cfg(windows)]
mod win_xinput {
    use super::{decode_xinput_gamepad, RawXInputState, XInputPadState};

    type XInputGetStateFn = unsafe extern "system" fn(u32, *mut RawXInputState) -> u32;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryA(lp_lib_file_name: *const u8) -> *mut core::ffi::c_void;
        fn GetProcAddress(
            h_module: *mut core::ffi::c_void,
            lp_proc_name: *const u8,
        ) -> *const core::ffi::c_void;
    }

    pub struct XInputApi {
        get_state: XInputGetStateFn,
    }

    impl XInputApi {
        pub fn load() -> Option<Self> {
            for dll in [
                b"xinput1_4.dll\0".as_ptr(),
                b"xinput1_3.dll\0".as_ptr(),
                b"xinput9_1_0.dll\0".as_ptr(),
            ] {
                let module = unsafe { LoadLibraryA(dll) };
                if module.is_null() {
                    continue;
                }
                // Ordinal 100 (`XInputGetStateEx`) exposes the Guide bit (0x0400); fall back to
                // documented `XInputGetState` on older XInput runtimes (`xinput9_1_0.dll`).
                let mut proc = unsafe { GetProcAddress(module, 100usize as *const u8) };
                if proc.is_null() {
                    proc = unsafe { GetProcAddress(module, b"XInputGetState\0".as_ptr()) };
                }
                if !proc.is_null() {
                    let get_state: XInputGetStateFn = unsafe { std::mem::transmute(proc) };
                    return Some(Self { get_state });
                }
            }
            None
        }

        #[inline]
        pub fn poll_slot(&self, user_index: u32) -> Option<XInputPadState> {
            let mut state = RawXInputState::default();
            let res = unsafe { (self.get_state)(user_index, &mut state) };
            if res == 0 {
                Some(decode_xinput_gamepad(state.gamepad))
            } else {
                None
            }
        }
    }
}

struct XInputPoller {
    #[cfg(windows)]
    api: Option<win_xinput::XInputApi>,
    slots: [Option<XInputPadState>; 4],
    last_probe: Option<std::time::Instant>,
}

impl XInputPoller {
    const DISCONNECTED_PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

    fn new(enabled: bool) -> Self {
        #[cfg(windows)]
        let api = enabled.then(win_xinput::XInputApi::load).flatten();
        #[cfg(not(windows))]
        let _ = enabled;
        Self {
            #[cfg(windows)]
            api,
            slots: [None; 4],
            last_probe: None,
        }
    }

    fn refresh(&mut self, probe_disconnected: bool) {
        let should_probe = probe_disconnected
            || self
                .last_probe
                .is_none_or(|t| t.elapsed() >= Self::DISCONNECTED_PROBE_INTERVAL);
        if should_probe {
            self.last_probe = Some(std::time::Instant::now());
        }
        #[cfg(windows)]
        if let Some(api) = &self.api {
            for (idx, slot) in self.slots.iter_mut().enumerate() {
                if slot.is_some() || should_probe {
                    *slot = api.poll_slot(idx as u32);
                }
            }
        }
    }

    fn refresh_connected_only(&mut self) {
        #[cfg(windows)]
        if let Some(api) = &self.api {
            for (idx, slot) in self.slots.iter_mut().enumerate() {
                if slot.is_some() {
                    *slot = api.poll_slot(idx as u32);
                }
            }
        }
    }
}

#[inline]
fn matches_hid_shadow(
    pad_vid: Option<u16>,
    pad_pid: Option<u16>,
    pad_name: &str,
    hid: Option<&HidGamepadState>,
) -> bool {
    let Some(h) = hid else { return false };
    if pad_vid == Some(h.vid)
        && (pad_pid == Some(h.pid) || h.companion_pid.is_some_and(|cp| pad_pid == Some(cp)))
    {
        return true;
    }
    let lower = pad_name.to_ascii_lowercase();
    // Single Joy-Cons (0x2006 / 0x2007) and Wii Remotes (0x0306 / 0x0330) are often paired
    // alongside a companion half (opposite Joy-Con or Nunchuk) or merged by Steam Input into
    // a Steam Virtual Gamepad. Never shadow Steam Virtual or the opposite half for split pads!
    if !is_split_nintendo_hid(h) && lower.contains("steam virtual") {
        return true;
    }
    // Fallback when Windows WGI omits VID/PID (None or 0): match controller family by name so
    // garbled Switch Pro / DualSense WGI readings cannot overwrite or double-fire native HID.
    if matches!(pad_vid, None | Some(0)) {
        match (h.vid, h.pid) {
            (0x057E, 0x2006 | 0x2007) if h.companion_pid.is_some() => {
                lower.contains("joy-con") || lower.contains("joycon")
            }
            (0x057E, 0x2006) => lower.contains("joy-con (l)") || lower.contains("joy-con left"),
            (0x057E, 0x2007) => lower.contains("joy-con (r)") || lower.contains("joy-con right"),
            (0x057E, 0x0306 | 0x0330) => {
                (lower.contains("wii remote") || lower.contains("wiimote")) && !lower.contains("nunchuk")
            }
            (0x057E, _) => {
                (lower.contains("pro controller") || lower.contains("nintendo") || lower.contains("switch"))
                    && !lower.contains("joy-con")
                    && !lower.contains("wii")
            }
            (0x054C, _) => lower.contains("dualsense") || lower.contains("dualshock") || lower.contains("wireless controller"),
            (0x2DC8, _) => lower.contains("8bitdo"),
            _ => false,
        }
    } else {
        false
    }
}

/// Steam launched the game with Steam Input on: SDL is handed only the virtual pads (Steam's
/// remapped buttons and sticks, no motion sensors) and told to ignore the real controllers.
/// Their gyro is then read straight from the device, the way the legacy backend does.
#[cfg(not(target_os = "android"))]
fn steam_virtual_needs_native_gyro(sdl: &crate::sdl_pad::SdlPollState) -> bool {
    sdl.steam_virtual && !sdl.has_gyro
}

#[inline]
fn fold_stick_max(best: &mut (f32, f32), best_mag: &mut f32, stick: (f32, f32)) {
    let (x, y) = (stick.0.clamp(-1.0, 1.0), stick.1.clamp(-1.0, 1.0));
    let mag = x.hypot(y);
    if mag > *best_mag {
        *best = (x, y);
        *best_mag = mag;
    }
}

#[inline]
fn is_system_control_device(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("system control") || lower.contains("consumer control")
}

/// Analog trigger press threshold so digital and analog triggers behave identically.
const TRIGGER_THRESHOLD: f32 = 0.40;

/// KIU right-stick base aiming curve & speeds (matching Switch `uprising_nx::aim`).
const DEFAULT_DEADZONE: f32 = 0.10;
const AIM_LINEAR_GAIN: f32 = 0.35;
const AIR_PX_PER_FRAME: f32 = 6.0;
const LAND_X_PX_PER_FRAME: f32 = 10.0;
const LAND_Y_PX_PER_FRAME: f32 = 7.0;
/// Gyro sensitivity in bottom-screen pixels per `1.0` turn/sec at 60 Hz (matching Switch `aim.rs`).
const AIR_GYRO_PX_PER_TURN_RATE: f32 = 50.0;
const LAND_GYRO_X_PX_PER_TURN_RATE: f32 = 64.0;
const LAND_GYRO_Y_PX_PER_TURN_RATE: f32 = 44.0;
const RECENTER_GRACE_FRAMES: u8 = 4;
const QUIET_FRAMES: u8 = 10;

pub(crate) const VEHICLE_SPECIAL_TOUCH: (u16, u16) = (28, 212);
pub(crate) const VEHICLE_DISMOUNT_TOUCH: (u16, u16) = (86, 218);
const VEHICLE_TAP_FRAMES: u8 = 3;

/// Live controller aim tuning passed from user settings.
#[derive(Debug, Clone, Copy)]
pub struct PadAimSettings {
    pub air_speed: f32,
    pub land_speed: f32,
    pub deadzone: f32,
    pub invert_air_x: bool,
    pub invert_air_y: bool,
    pub invert_land_x: bool,
    pub invert_land_y: bool,
    pub gyro: bool,
    pub gyro_speed: f32,
    pub sprint_mode: SprintMode,
    pub air_manual_barrel_roll: bool,
    pub stick_camera_mode: CameraPanMode,
    pub gyro_camera_mode: CameraPanMode,
}

impl Default for PadAimSettings {
    fn default() -> Self {
        Self {
            air_speed: 1.0,
            land_speed: 1.0,
            deadzone: DEFAULT_DEADZONE,
            invert_air_x: false,
            invert_air_y: false,
            invert_land_x: false,
            invert_land_y: false,
            gyro: true,
            gyro_speed: 1.0,
            sprint_mode: SprintMode::Classic,
            air_manual_barrel_roll: false,
            stick_camera_mode: CameraPanMode::Hold,
            gyro_camera_mode: CameraPanMode::Hold,
        }
    }
}

/// Snapshot of connected controllers, gyro status, and live stick deflection for the settings UI.
#[derive(Debug, Clone, Default)]
pub struct GamepadSnapshot {
    pub connected: Vec<String>,
    pub detected_style: ButtonLabels,
    pub gyro_device: Option<String>,
    pub left_stick: (f32, f32),
    pub right_stick: (f32, f32),
}

fn stick_curve(x: f32, y: f32, deadzone: f32) -> (f32, f32) {
    let dz = deadzone.clamp(0.02, 0.45);
    let mag = x.hypot(y);
    if mag <= dz {
        return (0.0, 0.0);
    }
    let norm = ((mag - dz) / (1.0 - dz)).clamp(0.0, 1.0);
    let curved = AIM_LINEAR_GAIN * norm + (1.0 - AIM_LINEAR_GAIN) * norm * norm;
    let scale = curved / mag;
    (x * scale, y * scale)
}

/// Checks whether a button (digital OR analog trigger past threshold) is held on `pad`.
fn holding_on(pad: Gamepad<'_>, button: Button) -> bool {
    if button == Button::Unknown {
        return false;
    }
    if pad.is_pressed(button) {
        return true;
    }
    if matches!(button, Button::LeftTrigger2 | Button::RightTrigger2) {
        if let Some(data) = pad.button_data(button) {
            return data.value() >= TRIGGER_THRESHOLD;
        }
    }
    false
}

/// Guesses the best button-label style from a controller's reported device name.
pub fn detect_button_style(name: &str) -> ButtonLabels {
    let lower = name.to_ascii_lowercase();
    if lower.contains("dualsense")
        || lower.contains("dualshock")
        || lower.contains("playstation")
        || lower.contains("ps4")
        || lower.contains("ps5")
        || lower.contains("sony")
    {
        ButtonLabels::PlayStation
    } else if lower.contains("nintendo")
        || lower.contains("switch")
        || lower.contains("pro controller")
        || lower.contains("joy-con")
        || lower.contains("joycon")
        || lower.contains("wiimote")
        || lower.contains("wii remote")
    {
        ButtonLabels::Nintendo
    } else if lower.contains("xbox")
        || lower.contains("xinput")
        || lower.contains("x-box")
        || lower.contains("microsoft")
        || lower.contains("steam deck")
        || lower.contains("valve")
    {
        ButtonLabels::Xbox
    } else {
        ButtonLabels::Generic
    }
}

pub struct Gamepads {
    /// none when not yet initialized or the system could not be asked for controllers.
    gilrs: Option<Gilrs>,
    /// true once `Gilrs::new()` has been attempted (deferred on desktop until the window exists
    /// so Windows WGI attaches cleanly to the live HWND).
    gilrs_initialized: bool,
    gyro: Option<crate::gyro::GyroReader>,
    /// true on Windows (or `ZAKURO_HID_GAMEPAD=1`) to read DualSense / DS4 / Switch Pro /
    /// 8BitDo Switch-mode buttons & sticks directly from native HID reports.
    use_hid_gamepad: bool,
    /// Previous frame's native HID button bitmask for rising-edge detection in `poll()`.
    hid_prev_buttons: HidButtons,
    #[cfg(test)]
    test_hid_state: Option<HidGamepadState>,
    /// Opt-in SDL3 controller + gyro backend (`Settings::use_sdl_controller`).
    use_sdl_controller: bool,
    gyro_enabled: bool,
    gyro_space: GyroSpace,
    dsu_prefer: bool,
    #[cfg(not(target_os = "android"))]
    sdl_pad: Option<crate::sdl_pad::SdlGamepadBackend>,
    #[cfg(not(target_os = "android"))]
    sdl_state: crate::sdl_pad::SdlPollState,
    #[cfg(not(target_os = "android"))]
    sdl_prev_buttons: HidButtons,
    /// SDL sees only Steam Input virtual pads, which carry no gyro: the native HID reader runs
    /// alongside for the controllers' own gyro (its buttons stay unused, Steam's remaps win).
    #[cfg(not(target_os = "android"))]
    steam_native_gyro: bool,
    /// true on Windows (or `ZAKURO_XINPUT=1`) for zero-sleep synchronous `XInputGetStateEx` polling.
    use_xinput: bool,
    xinput: XInputPoller,
    xinput_prev_buttons: [HidButtons; 4],
    buttons: PadButtons,
    deadzone: f32,
    /// whether a controller has been touched/used (buttons or sticks past deadzone).
    /// Stays true during hybrid mouse/trackpad + controller play so both work simultaneously.
    active: bool,
    game: u32,
    quiet: u8,
    #[cfg(test)]
    untaken: u8,
    recenter_grace: u8,
    /// Edge-tracking for analog triggers so `poll()` reports trigger pulls cleanly for rebinding.
    lt_analog_held: bool,
    rt_analog_held: bool,
    /// Live held button bitmask mirrored directly from usable `gilrs` events in `poll()`.
    /// Ensures any button or analog trigger that registers during rebinding also registers
    /// identically in-game, even on controllers whose `gilrs` mapping has dual digital+axis
    /// trigger codes where `Gamepad::button_data` / `is_pressed` (`map_rev`) checks the other code.
    gilrs_held: HidButtons,
    recenter_held: bool,
    center_held: bool,
    reticle_center_held: bool,
    recenter_pending: bool,
    center_pending: bool,
    reticle_center_pending: bool,
    free_camera_held: bool,
    free_camera_toggled: bool,
    vehicle_a_held: bool,
    vehicle_b_held: bool,
    vehicle_tap: Option<((u16, u16), u8)>,
    /// Buttons still physically held right after closing an overlay menu; ignored by
    /// gameplay input until the player releases them.
    suppress_until_released: Vec<Button>,
    /// the game is in a menu: the D-pad is the 3DS D-pad, whatever the powers are bound to.
    menu_dpad: bool,
    /// the gyro pointer owns its buttons in the game's menus.
    menu_pointer: bool,
}

impl Gamepads {
    /// Creates `Gamepads` and immediately initializes `gilrs`.
    #[cfg(test)]
    pub fn new(buttons: PadButtons) -> Gamepads {
        let mut pads = Self::new_deferred(buttons);
        pads.ensure_initialized();
        pads
    }

    /// Creates `Gamepads` without initializing `gilrs` yet; call [`Self::ensure_initialized`]
    /// right after the application window is created so Windows WGI attaches to the active HWND.
    pub fn new_deferred(buttons: PadButtons) -> Gamepads {
        let use_xinput = default_use_xinput();
        Gamepads {
            gilrs: None,
            gilrs_initialized: false,
            gyro: None,
            use_hid_gamepad: default_use_hid_gamepad(),
            hid_prev_buttons: HidButtons::default(),
            #[cfg(test)]
            test_hid_state: None,
            use_sdl_controller: false,
            gyro_enabled: true,
            gyro_space: GyroSpace::Local,
            dsu_prefer: false,
            #[cfg(not(target_os = "android"))]
            sdl_pad: None,
            #[cfg(not(target_os = "android"))]
            sdl_state: crate::sdl_pad::SdlPollState::default(),
            #[cfg(not(target_os = "android"))]
            sdl_prev_buttons: HidButtons::default(),
            #[cfg(not(target_os = "android"))]
            steam_native_gyro: false,
            use_xinput,
            xinput: XInputPoller::new(use_xinput),
            xinput_prev_buttons: [HidButtons::default(); 4],
            buttons,
            deadzone: DEFAULT_DEADZONE,
            active: false,
            game: 0,
            quiet: 0,
            #[cfg(test)]
            untaken: 0,
            recenter_grace: 0,
            lt_analog_held: false,
            rt_analog_held: false,
            gilrs_held: HidButtons::default(),
            recenter_held: false,
            center_held: false,
            reticle_center_held: false,
            recenter_pending: false,
            center_pending: false,
            reticle_center_pending: false,
            free_camera_held: false,
            free_camera_toggled: false,
            vehicle_a_held: false,
            vehicle_b_held: false,
            vehicle_tap: None,
            suppress_until_released: Vec::new(),
            menu_dpad: false,
            menu_pointer: false,
        }
    }

    /// Initializes `gilrs` once (idempotent). Safe to call right after creating the window.
    /// Wrapped in `catch_unwind` because `gilrs-core`'s Windows WGI backend can panic on
    /// `HRESULT E_NOTIMPL` under Wine/Proton or exotic virtual HID drivers; native HID still works.
    pub fn ensure_initialized(&mut self) {
        if self.gilrs_initialized {
            return;
        }
        self.gilrs_initialized = true;
        #[cfg(target_os = "android")]
        {
            // Android receives physical controllers directly through UprisingActivity JNI events
            // (`crate::android_bridge::gamepad_state`), avoiding Linux `evdev` scanning.
            self.gilrs = None;
            return;
        }
        #[cfg(not(target_os = "android"))]
        {
            // Disable gilrs' default Jitter and hardcoded 10% deadzone filters so fine right-stick
            // deflections reach our single configurable `pad_deadzone` without double-deadzoning.
            self.gilrs = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                GilrsBuilder::new()
                    .with_default_filters(false)
                    .set_update_state(false)
                    .build()
            })) {
                Ok(Ok(gilrs)) => Some(gilrs),
                Ok(Err(error)) => {
                    log::warn!("controllers are not available, {error}");
                    None
                }
                Err(_) => {
                    log::warn!("gilrs controller backend panicked during init; continuing with native HID");
                    None
                }
            };
        }
    }

    /// Returns the active opt-in SDL3 controller snapshot on desktop when enabled and active.
    #[cfg(not(target_os = "android"))]
    #[inline]
    fn active_sdl_state(&self) -> Option<&crate::sdl_pad::SdlPollState> {
        (self.use_sdl_controller && self.sdl_pad.is_some()).then_some(&self.sdl_state)
    }

    /// Returns the active native HID gamepad snapshot (or Android JNI controller snapshot).
    fn active_hid_gamepad(&self) -> Option<HidGamepadState> {
        #[cfg(not(target_os = "android"))]
        if self.active_sdl_state().is_some() {
            return None;
        }
        #[cfg(test)]
        if let Some(state) = &self.test_hid_state {
            return (self.use_hid_gamepad || state.vid == 0x2DC8).then(|| state.clone());
        }
        if !self.use_hid_gamepad && cfg!(target_os = "android") {
            return None;
        }
        #[cfg(target_os = "android")]
        {
            return crate::android_bridge::gamepad_state();
        }
        #[cfg(not(target_os = "android"))]
        {
            let state = self.gyro.as_ref().and_then(|g| g.gamepad_state())?;
            if self.use_hid_gamepad || state.vid == 0x2DC8 {
                Some(state)
            } else {
                None
            }
        }
    }

    /// Suppresses Steam Input's virtual XInput device when a full native HID controller is active
    /// so DualSense / Switch Pro + Steam Input never double-fires alongside native HID.
    fn xinput_suppressed_by_hid(&self, hid: Option<&HidGamepadState>) -> bool {
        let Some(h) = hid else { return false };
        if is_split_nintendo_hid(h) {
            return false;
        }
        let Some(gilrs) = &self.gilrs else { return false };
        let mut has_steam_virtual = false;
        let mut has_non_virtual_wgi = false;
        for (_, pad) in gilrs.gamepads() {
            if !pad.is_connected() || pad.uuid() != [0u8; 16] {
                continue;
            }
            if pad.name().to_ascii_lowercase().contains("steam virtual") {
                has_steam_virtual = true;
            } else {
                has_non_virtual_wgi = true;
            }
        }
        has_steam_virtual && !has_non_virtual_wgi
    }

    fn active_xinput_slots(&self, hid: Option<&HidGamepadState>) -> [Option<XInputPadState>; 4] {
        if !self.use_xinput || self.xinput_suppressed_by_hid(hid) {
            [None; 4]
        } else {
            self.xinput.slots
        }
    }

    /// True if `pad` is a connected, non-system-control `gilrs` gamepad that is NOT already
    /// handled by our native HID decoder or synchronous XInput fast-path.
    fn is_usable_gilrs_pad(
        pad: Gamepad<'_>,
        hid: Option<&HidGamepadState>,
        xinput_active: bool,
    ) -> bool {
        pad.is_connected()
            && !is_system_control_device(pad.name())
            && !matches_hid_shadow(pad.vendor_id(), pad.product_id(), pad.name(), hid)
            && !matches_xinput_shadow(pad.uuid(), pad.name(), xinput_active)
    }

    /// Starts the background HID gyro reader for DualSense / DualShock 4 / Switch Pro / Steam Deck.
    pub fn start_gyro(&mut self) {
        if self.gyro.is_none() {
            let gyro = crate::gyro::GyroReader::start();
            gyro.set_enabled(self.gyro_enabled);
            gyro.set_native_hid_paused(self.native_hid_paused());
            self.gyro = Some(gyro);
        }
    }

    /// The native HID reader stays off while SDL drives the controllers (both would open the
    /// same devices), unless SDL only has Steam Input's gyro-less virtual pads.
    fn native_hid_paused(&self) -> bool {
        #[cfg(not(target_os = "android"))]
        {
            self.use_sdl_controller && !self.steam_native_gyro
        }
        #[cfg(target_os = "android")]
        {
            self.use_sdl_controller
        }
    }

    /// Switches between the legacy (`gilrs` + XInput + `hidapi`) and opt-in SDL3 controller layers.
    pub fn set_use_sdl_controller(&mut self, enabled: bool) {
        #[cfg(target_os = "android")]
        {
            let _ = enabled;
            return;
        }
        #[cfg(not(target_os = "android"))]
        {
            if enabled == self.use_sdl_controller && (!enabled || self.sdl_pad.is_some()) {
                if let Some(gyro) = &self.gyro {
                    gyro.set_native_hid_paused(self.native_hid_paused());
                }
                return;
            }
            self.steam_native_gyro = false;
            if enabled {
                if let Some(gyro) = &self.gyro {
                    gyro.set_native_hid_paused(true);
                }
                self.hid_prev_buttons = HidButtons::default();
                self.gilrs_held = HidButtons::default();
                self.lt_analog_held = false;
                self.rt_analog_held = false;
                self.xinput_prev_buttons = [HidButtons::default(); 4];
                if let Some(sdl) = crate::sdl_pad::SdlGamepadBackend::new() {
                    self.sdl_pad = Some(sdl);
                    self.use_sdl_controller = true;
                    self.sdl_state = crate::sdl_pad::SdlPollState::default();
                    self.sdl_prev_buttons = HidButtons::default();
                } else {
                    self.sdl_pad = None;
                    self.use_sdl_controller = false;
                    if let Some(gyro) = &self.gyro {
                        gyro.set_native_hid_paused(false);
                    }
                }
            } else {
                self.sdl_pad = None;
                self.use_sdl_controller = false;
                self.sdl_state = crate::sdl_pad::SdlPollState::default();
                self.sdl_prev_buttons = HidButtons::default();
                if let Some(gyro) = &self.gyro {
                    gyro.set_native_hid_paused(false);
                }
            }
        }
    }

    /// Informs the background HID reader whether gyro aiming is enabled by the user.
    pub fn set_gyro_enabled(&mut self, enabled: bool) {
        self.gyro_enabled = enabled;
        if let Some(gyro) = &self.gyro {
            gyro.set_enabled(enabled);
        }
    }

    /// Selects Local (controller-relative) vs Global (world/gravity-aligned) gyro aiming space.
    pub fn set_gyro_space(&mut self, space: GyroSpace) {
        self.gyro_space = space;
        if let Some(gyro) = &self.gyro {
            gyro.set_gyro_space(space);
        }
    }

    /// Updates Cemuhook / DSU UDP gyro server settings (DS4Windows, BetterJoy, etc.).
    pub fn set_dsu_config(&mut self, config: crate::gyro::DsuConfig) {
        self.dsu_prefer = config.prefer;
        if let Some(gyro) = &self.gyro {
            gyro.set_dsu_config(config);
        }
    }

    /// Discards any gyro rotation integrated while paused, in menus, or unfocused so resuming
    /// never causes a sudden camera whiplash snap.
    pub fn discard_gyro_delta(&mut self) {
        if let Some(gyro) = &self.gyro {
            let _ = gyro.take_delta();
        }
        #[cfg(not(target_os = "android"))]
        if let Some(sdl) = &mut self.sdl_pad {
            let _ = sdl.take_gyro_delta();
        }
    }

    /// Resets the gyro zero-drift calibration bias immediately.
    pub fn recalibrate_gyro(&mut self) {
        if let Some(gyro) = &self.gyro {
            gyro.recalibrate();
        }
        #[cfg(not(target_os = "android"))]
        if let Some(sdl) = &mut self.sdl_pad {
            sdl.recalibrate_gyro();
        }
    }

    pub fn set_buttons(&mut self, buttons: PadButtons) {
        self.buttons = buttons;
    }

    /// In a game menu the D-pad moves through it as on the console; in play the D-pad slots
    /// are the powers and follow their bindings.
    pub fn set_menu_dpad(&mut self, menu: bool) {
        self.menu_dpad = menu;
    }

    /// The 3DS buttons and the controller buttons that press them right now.
    fn live_map(&self) -> [(PadState, Button); 14] {
        let mut map = menu_dpad_map(self.buttons.map(), self.menu_dpad);
        if self.menu_dpad && self.menu_pointer {
            for (_, bound) in &mut map {
                if *bound == self.buttons.y || *bound == self.buttons.zr {
                    *bound = Button::Unknown;
                }
            }
        }
        map
    }

    pub fn set_deadzone(&mut self, deadzone: f32) {
        self.deadzone = deadzone.clamp(0.03, 0.30);
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn clear_kiu_game(&mut self) {
        self.game = 0;
        self.quiet = 0;
        self.recenter_pending = false;
        self.center_pending = false;
        self.reticle_center_pending = false;
        self.free_camera_held = false;
        self.free_camera_toggled = false;
        self.vehicle_tap = None;
    }

    /// Live connected controller info, gyro availability, and stick deflections for the settings UI.
    pub fn snapshot(&self) -> GamepadSnapshot {
        let gyro_device = self.gyro.as_ref().and_then(|g| g.active_device());
        #[cfg(not(target_os = "android"))]
        if let Some(sdl) = self.active_sdl_state() {
            let picked_gyro = if self.dsu_prefer {
                gyro_device.or_else(|| sdl.active_gyro_device.clone())
            } else {
                sdl.active_gyro_device.clone().or(gyro_device)
            };
            return GamepadSnapshot {
                connected: sdl.connected.clone(),
                detected_style: sdl.detected_style,
                gyro_device: picked_gyro,
                left_stick: sdl.left_stick,
                right_stick: sdl.right_stick,
            };
        }
        let hid = self.active_hid_gamepad();
        let xinput_slots = self.active_xinput_slots(hid.as_ref());
        let xinput_active = xinput_slots.iter().any(Option::is_some);
        let mut connected = Vec::new();
        let mut left_stick = (0.0f32, 0.0f32);
        let mut right_stick = (0.0f32, 0.0f32);
        let mut best_l_mag = 0.0f32;
        let mut best_r_mag = 0.0f32;
        if let Some(h) = &hid {
            connected.push(h.name.clone());
            fold_stick_max(&mut left_stick, &mut best_l_mag, h.left_stick);
            fold_stick_max(&mut right_stick, &mut best_r_mag, h.right_stick);
        }
        let mut xinput_count = 0usize;
        for slot in xinput_slots.iter().flatten() {
            xinput_count += 1;
            connected.push(if xinput_count == 1 {
                "Xbox Controller (XInput)".to_owned()
            } else {
                format!("Xbox Controller (XInput #{xinput_count})")
            });
            fold_stick_max(&mut left_stick, &mut best_l_mag, slot.left_stick);
            fold_stick_max(&mut right_stick, &mut best_r_mag, slot.right_stick);
        }
        if let Some(gilrs) = &self.gilrs {
            for (_, pad) in gilrs.gamepads() {
                if !Self::is_usable_gilrs_pad(pad, hid.as_ref(), xinput_active) {
                    continue;
                }
                connected.push(pad.name().to_owned());
                fold_stick_max(
                    &mut left_stick,
                    &mut best_l_mag,
                    (pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY)),
                );
                fold_stick_max(
                    &mut right_stick,
                    &mut best_r_mag,
                    (pad.value(Axis::RightStickX), pad.value(Axis::RightStickY)),
                );
            }
        }
        let detected_style = connected
            .first()
            .map(|name| detect_button_style(name))
            .or_else(|| gyro_device.as_deref().map(detect_button_style))
            .unwrap_or(ButtonLabels::Generic);
        GamepadSnapshot { connected, detected_style, gyro_device, left_stick, right_stick }
    }

    /// takes in what the controllers did since the last call, and returns the
    /// buttons pressed meanwhile (including analog trigger pulls past threshold).
    pub fn poll(&mut self) -> Vec<Button> {
        #[cfg(not(target_os = "android"))]
        if self.use_sdl_controller {
            if let Some(sdl) = self.sdl_pad.as_mut() {
                let state = sdl.poll(self.gyro_enabled, self.gyro_space);
                let native_gyro = steam_virtual_needs_native_gyro(&state);
                if native_gyro != self.steam_native_gyro {
                    self.steam_native_gyro = native_gyro;
                    if native_gyro {
                        log::info!(
                            "sdl_pad: only Steam Input virtual gamepads, without gyro; reading gyro from the controllers through native HID"
                        );
                    }
                    if let Some(gyro) = &self.gyro {
                        gyro.set_native_hid_paused(!native_gyro);
                    }
                }
                let rising = state.buttons.rising_edges(self.sdl_prev_buttons);
                self.sdl_prev_buttons = state.buttons;
                if state.connected.is_empty() && state.active_gyro_device.is_none() {
                    self.active = false;
                } else if !rising.is_empty()
                    || state.left_stick.0.hypot(state.left_stick.1) > self.deadzone
                    || state.right_stick.0.hypot(state.right_stick.1) > self.deadzone
                {
                    self.active = true;
                }
                self.sdl_state = state;
                return rising;
            }
        }
        let mut pressed = Vec::new();
        let hid = self.active_hid_gamepad();
        if let Some(h) = &hid {
            let rising = h.buttons.rising_edges(self.hid_prev_buttons);
            self.hid_prev_buttons = h.buttons;
            if !rising.is_empty()
                || h.left_stick.0.hypot(h.left_stick.1) > self.deadzone
                || h.right_stick.0.hypot(h.right_stick.1) > self.deadzone
            {
                self.active = true;
            }
            if !rising.is_empty() {
                pressed.extend(rising);
            }
        } else {
            self.hid_prev_buttons = HidButtons::default();
        }
        if self.use_xinput {
            self.xinput.refresh(false);
        }
        let mut xinput_slots = self.active_xinput_slots(hid.as_ref());
        let mut xinput_active = xinput_slots.iter().any(Option::is_some);
        let mut saw_gilrs_connected = false;
        if let Some(gilrs) = &mut self.gilrs {
            while let Some(event) = gilrs.next_event().filter_ev(&axis_dpad_to_button, gilrs) {
                if event.is_dropped() {
                    continue;
                }
                gilrs.update(&event);
                let pad = gilrs.gamepad(event.id);
                let usable = !is_system_control_device(pad.name())
                    && !matches_hid_shadow(pad.vendor_id(), pad.product_id(), pad.name(), hid.as_ref())
                    && !matches_xinput_shadow(pad.uuid(), pad.name(), xinput_active);
                match event.event {
                    EventType::ButtonPressed(button, _) if usable => {
                        if button != Button::Unknown {
                            self.active = true;
                            self.gilrs_held.set(button, true);
                            if button == Button::LeftTrigger2 {
                                self.lt_analog_held = true;
                            } else if button == Button::RightTrigger2 {
                                self.rt_analog_held = true;
                            }
                            if !pressed.contains(&button) {
                                pressed.push(button);
                            }
                        }
                    }
                    EventType::ButtonReleased(button, _) if usable => {
                        if button != Button::Unknown {
                            self.gilrs_held.set(button, false);
                        }
                        if button == Button::LeftTrigger2 {
                            self.lt_analog_held = false;
                        } else if button == Button::RightTrigger2 {
                            self.rt_analog_held = false;
                        }
                    }
                    EventType::ButtonChanged(button @ (Button::LeftTrigger2 | Button::RightTrigger2), val, _)
                        if usable =>
                    {
                        let held = if button == Button::LeftTrigger2 {
                            &mut self.lt_analog_held
                        } else {
                            &mut self.rt_analog_held
                        };
                        if val >= TRIGGER_THRESHOLD && !*held {
                            *held = true;
                            self.gilrs_held.set(button, true);
                            self.active = true;
                            if !pressed.contains(&button) {
                                pressed.push(button);
                            }
                        } else if val < TRIGGER_THRESHOLD * 0.6 {
                            *held = false;
                            self.gilrs_held.set(button, false);
                        }
                    }
                    EventType::Connected => {
                        log::info!("controller connected, {}", pad.name());
                        saw_gilrs_connected = true;
                    }
                    EventType::Disconnected => {
                        log::info!("controller disconnected");
                        self.lt_analog_held = false;
                        self.rt_analog_held = false;
                        self.gilrs_held = HidButtons::default();
                    }
                    _ => {}
                }
            }
        }
        if saw_gilrs_connected && self.use_xinput {
            self.xinput.refresh(true);
            xinput_slots = self.active_xinput_slots(hid.as_ref());
            xinput_active = xinput_slots.iter().any(Option::is_some);
        }
        for (slot, prev_buttons) in xinput_slots.iter().zip(self.xinput_prev_buttons.iter_mut()) {
            if let Some(pad) = slot {
                let rising = pad.buttons.rising_edges(*prev_buttons);
                *prev_buttons = pad.buttons;
                if !rising.is_empty() {
                    self.active = true;
                    for btn in rising {
                        if !pressed.contains(&btn) {
                            pressed.push(btn);
                        }
                    }
                }
            } else {
                *prev_buttons = HidButtons::default();
            }
        }
        let any_usable_gilrs = self.gilrs.as_ref().is_some_and(|g| {
            g.gamepads()
                .any(|(_, pad)| Self::is_usable_gilrs_pad(pad, hid.as_ref(), xinput_active))
        });
        if !any_usable_gilrs {
            self.lt_analog_held = false;
            self.rt_analog_held = false;
            self.gilrs_held = HidButtons::default();
        }
        let any_connected = hid.is_some() || xinput_active || any_usable_gilrs;
        if !any_connected {
            self.active = false;
        }
        pressed
    }

    /// whether a controller holds button down (handles both digital and analog triggers).
    pub fn holding(&self, button: Button) -> bool {
        if button == Button::Unknown {
            return false;
        }
        #[cfg(not(target_os = "android"))]
        if let Some(sdl) = self.active_sdl_state() {
            return sdl.buttons.contains(button);
        }
        let hid = self.active_hid_gamepad();
        if hid.as_ref().is_some_and(|h| h.buttons.contains(button)) {
            return true;
        }
        let xinput_slots = self.active_xinput_slots(hid.as_ref());
        if xinput_slots.iter().flatten().any(|slot| slot.buttons.contains(button)) {
            return true;
        }
        let xinput_active = xinput_slots.iter().any(Option::is_some);
        let any_usable_gilrs = self.gilrs.as_ref().is_some_and(|gilrs| {
            gilrs
                .gamepads()
                .any(|(_, pad)| Self::is_usable_gilrs_pad(pad, hid.as_ref(), xinput_active))
        });
        if any_usable_gilrs && self.gilrs_held.contains(button) {
            return true;
        }
        self.gilrs.as_ref().is_some_and(|gilrs| {
            gilrs
                .gamepads()
                .any(|(_, pad)| Self::is_usable_gilrs_pad(pad, hid.as_ref(), xinput_active) && holding_on(pad, button))
        })
    }

    /// Like [`Self::holding`], but respects post-menu-close `suppress_until_released` so closing
    /// a menu with B/A/R/Y/L3 never leaks a gameplay action (e.g. ejecting Pit from a vehicle).
    #[inline]
    fn holding_gameplay(&self, button: Button) -> bool {
        button != Button::Unknown && !self.suppress_until_released.contains(&button) && self.holding(button)
    }

    /// Reads combined D-pad + Left Stick menu navigation directions `(up, down, left, right)`
    /// without disturbing gameplay input state. Only the D-pad itself counts: the D-pad
    /// slots are powers in Kid Icarus, and a power bound to D-Up must not also move down.
    pub fn nav_directions(&self) -> (bool, bool, bool, bool) {
        #[cfg(not(target_os = "android"))]
        if let Some(sdl) = self.active_sdl_state() {
            let up = sdl.buttons.contains(Button::DPadUp);
            let down = sdl.buttons.contains(Button::DPadDown);
            let left = sdl.buttons.contains(Button::DPadLeft);
            let right = sdl.buttons.contains(Button::DPadRight);
            return crate::pad_nav::stick_and_dpad_to_dirs((up, down, left, right), sdl.left_stick);
        }
        let hid = self.active_hid_gamepad();
        let xinput_slots = self.active_xinput_slots(hid.as_ref());
        let xinput_active = xinput_slots.iter().any(Option::is_some);
        let mut up = false;
        let mut down = false;
        let mut left = false;
        let mut right = false;
        let mut stick = (0.0f32, 0.0f32);
        let mut stick_mag = 0.0f32;
        for (btns, lstick) in hid
            .iter()
            .map(|h| (h.buttons, h.left_stick))
            .chain(xinput_slots.iter().flatten().map(|s| (s.buttons, s.left_stick)))
        {
            up |= btns.contains(Button::DPadUp);
            down |= btns.contains(Button::DPadDown);
            left |= btns.contains(Button::DPadLeft);
            right |= btns.contains(Button::DPadRight);
            fold_stick_max(&mut stick, &mut stick_mag, lstick);
        }
        if let Some(gilrs) = &self.gilrs {
            for (_, pad) in gilrs.gamepads() {
                if !Self::is_usable_gilrs_pad(pad, hid.as_ref(), xinput_active) {
                    continue;
                }
                up |= holding_on(pad, Button::DPadUp)
                    || pad.value(Axis::DPadY) > 0.5;
                down |= holding_on(pad, Button::DPadDown)
                    || pad.value(Axis::DPadY) < -0.5;
                left |= holding_on(pad, Button::DPadLeft)
                    || pad.value(Axis::DPadX) < -0.5;
                right |= holding_on(pad, Button::DPadRight)
                    || pad.value(Axis::DPadX) > 0.5;

                fold_stick_max(&mut stick, &mut stick_mag, (pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY)));
            }
        }
        crate::pad_nav::stick_and_dpad_to_dirs((up, down, left, right), stick)
    }

    /// Records any currently held controller buttons so they are suppressed from gameplay
    /// until released (prevents menu-closing A/B/Select presses from leaking into the game).
    pub fn suppress_held_until_released(&mut self) {
        let mut held = Vec::new();
        for (_, bound) in self.live_map() {
            if bound != Button::Unknown && self.holding(bound) && !held.contains(&bound) {
                held.push(bound);
            }
        }
        for extra in [
            Button::Select,
            Button::Mode,
            Button::DPadUp,
            Button::DPadDown,
            Button::DPadLeft,
            Button::DPadRight,
            self.buttons.sprint,
            self.buttons.dodge,
            self.buttons.free_camera,
            self.buttons.center_camera,
            self.buttons.camera_zoom_in,
            self.buttons.camera_zoom_out,
            self.buttons.camera_zoom_cycle,
            self.buttons.toggle_team_bars,
            self.buttons.vehicle_special,
            self.buttons.exit_vehicle,
            self.buttons.idol_toss_play_coin,
        ] {
            if extra != Button::Unknown && self.holding(extra) && !held.contains(&extra) {
                held.push(extra);
            }
        }
        self.suppress_until_released = held;
    }

    /// Whether the bound controller Sprint / Dodge button is currently held (and not
    /// suppressed after closing a menu).
    pub fn sprint_held(&self) -> bool {
        self.holding_gameplay(self.buttons.sprint)
    }

    /// Whether the bound controller Tap Dodge button is currently held (and not
    /// suppressed after closing a menu).
    pub fn dodge_held(&self) -> bool {
        self.holding_gameplay(self.buttons.dodge)
    }

    /// Whether the bound Idol Toss Play Coin button is currently held (and not
    /// suppressed after closing a menu).
    pub fn idol_toss_play_coin_held(&self) -> bool {
        self.holding_gameplay(self.buttons.idol_toss_play_coin)
    }

    /// Returns the 3DS button bits currently mapped to `target` in the live menu/play map.
    pub fn buttons_matching_pad(&self, target: Button) -> PadState {
        if target == Button::Unknown {
            return PadState::default();
        }
        let mut mask = PadState::default();
        for (pad_btn, bound) in self.live_map() {
            if bound == target {
                mask.insert(pad_btn);
            }
        }
        mask
    }

    /// Clears suppressed buttons once the player has released them.
    pub fn refresh_suppressed(&mut self) {
        if self.suppress_until_released.is_empty() {
            return;
        }
        let still_held: Vec<Button> = self
            .suppress_until_released
            .iter()
            .copied()
            .filter(|&btn| self.holding(btn))
            .collect();
        self.suppress_until_released = still_held;
    }

    /// raw left-stick axes `(x, y)` (up positive) from the controller with largest deflection.
    pub fn left_stick(&self, deadzone: f32) -> (f32, f32) {
        let mut best = (0.0f32, 0.0f32);
        let mut best_mag = deadzone;
        #[cfg(not(target_os = "android"))]
        if let Some(sdl) = self.active_sdl_state() {
            fold_stick_max(&mut best, &mut best_mag, sdl.left_stick);
            return best;
        }
        let hid = self.active_hid_gamepad();
        let xinput_slots = self.active_xinput_slots(hid.as_ref());
        let xinput_active = xinput_slots.iter().any(Option::is_some);
        if let Some(h) = &hid {
            fold_stick_max(&mut best, &mut best_mag, h.left_stick);
        }
        for slot in xinput_slots.iter().flatten() {
            fold_stick_max(&mut best, &mut best_mag, slot.left_stick);
        }
        if let Some(gilrs) = &self.gilrs {
            for (_, pad) in gilrs.gamepads() {
                if !Self::is_usable_gilrs_pad(pad, hid.as_ref(), xinput_active) {
                    continue;
                }
                fold_stick_max(&mut best, &mut best_mag, (pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY)));
            }
        }
        best
    }

    /// raw right-stick axes `(x, y)` (up positive) from the controller with largest deflection.
    pub fn right_stick(&self, deadzone: f32) -> (f32, f32) {
        let mut best = (0.0f32, 0.0f32);
        let mut best_mag = deadzone;
        #[cfg(not(target_os = "android"))]
        if let Some(sdl) = self.active_sdl_state() {
            fold_stick_max(&mut best, &mut best_mag, sdl.right_stick);
            return best;
        }
        let hid = self.active_hid_gamepad();
        let xinput_slots = self.active_xinput_slots(hid.as_ref());
        let xinput_active = xinput_slots.iter().any(Option::is_some);
        if let Some(h) = &hid {
            fold_stick_max(&mut best, &mut best_mag, h.right_stick);
        }
        for slot in xinput_slots.iter().flatten() {
            fold_stick_max(&mut best, &mut best_mag, slot.right_stick);
        }
        if let Some(gilrs) = &self.gilrs {
            for (_, pad) in gilrs.gamepads() {
                if !Self::is_usable_gilrs_pad(pad, hid.as_ref(), xinput_active) {
                    continue;
                }
                fold_stick_max(&mut best, &mut best_mag, (pad.value(Axis::RightStickX), pad.value(Axis::RightStickY)));
            }
        }
        best
    }

    /// Computes this frame's controller aim contribution (`MLK1`/`MAM1` + right-stick/gyro delta
    /// + Z-target/center marks + `ZL`/`ZR`→`L` fire + vehicle `A`/`B` touch pulses) for KIU.
    ///
    /// Returns `None` when no controller has been touched yet or when KIU is out of battle,
    /// keeping pure-KBM users with an idle plugged-in controller free of stick/gyro drift.
    pub fn take_kiu_aim_contribution(
        &mut self,
        said: u32,
        aim: PadAimSettings,
        input: &mut InputState,
    ) -> Option<AimContribution> {
        let gyro_delta = self.take_gyro_delta();
        let dz = aim.deadzone.clamp(0.03, 0.30);
        let left_stick = self.left_stick(dz);
        let right_stick = self.right_stick(dz);
        self.take_kiu_aim_contribution_with(said, aim, input, left_stick, right_stick, gyro_delta)
    }

    /// The controller's rotation since the last call, from whichever gyro is in use (SDL's
    /// own, or DSU over UDP when it is preferred or the only one).
    pub fn take_gyro_delta(&mut self) -> GyroDelta {
        let dsu_delta = self.gyro.as_ref().map(|g| g.take_delta()).unwrap_or_default();
        #[cfg(not(target_os = "android"))]
        let gyro_delta = if self.use_sdl_controller {
            let sdl_delta = self
                .sdl_pad
                .as_mut()
                .map(|s| s.take_gyro_delta())
                .unwrap_or_default();
            let dsu_active = self.gyro.as_ref().and_then(|g| g.active_device()).is_some();
            if dsu_active && (self.dsu_prefer || self.sdl_state.active_gyro_device.is_none()) {
                dsu_delta
            } else {
                sdl_delta
            }
        } else {
            if self.use_xinput {
                self.xinput.refresh_connected_only();
            }
            dsu_delta
        };
        #[cfg(target_os = "android")]
        let gyro_delta = dsu_delta;
        gyro_delta
    }

    /// The gyro pointer's buttons in the game's menus: (tap, recenter). Tap is the ZR
    /// binding; recenter is the player's Recenter Reticle (Y) binding, as in battle.
    pub fn menu_pointer_buttons(&self) -> (bool, bool) {
        (self.holding_gameplay(self.buttons.zr), self.holding_gameplay(self.buttons.y))
    }

    /// While the gyro points at a menu, its tap and recenter buttons belong to it and press
    /// nothing in the game (so recentering never confirms).
    pub fn set_menu_pointer(&mut self, on: bool) {
        self.menu_pointer = on;
    }

    fn take_kiu_aim_contribution_with(
        &mut self,
        said: u32,
        aim: PadAimSettings,
        input: &mut InputState,
        left_stick: (f32, f32),
        right_stick: (f32, f32),
        gyro_delta: GyroDelta,
    ) -> Option<AimContribution> {
        // Always consume the 3DS C-stick (`ir:USER` / `ir:rst`) in KIU so the game's
        // built-in Circle Pad Pro left-handed movement never moves Pit when aiming.
        input.c_stick_x = 0.0;
        input.c_stick_y = 0.0;

        let prev_game = self.game;
        if said != 0 {
            self.game = said;
            self.quiet = 0;
        } else if self.game != 0 {
            self.quiet += 1;
            if self.quiet > QUIET_FRAMES {
                self.game = 0;
                self.quiet = 0;
            }
        }

        let dz = aim.deadzone.clamp(0.03, 0.30);
        let (lx, ly) = left_stick;
        let (rx, ry) = right_stick;
        if lx != 0.0 || ly != 0.0 || rx != 0.0 || ry != 0.0 {
            self.active = true;
        }
        // Only contribute controller gyro/stick when the player has actually touched the
        // controller (buttons or sticks past deadzone), so an idle plugged-in controller
        // on a desk never drifts a pure-KBM player's aim.
        // Exception: on Android, the device's built-in gyroscope can aim alongside touch
        // controls even when no physical controller is connected.
        if !self.active || self.game == 0 {
            self.recenter_held = false;
            self.center_held = false;
            self.reticle_center_held = false;
            self.free_camera_held = false;
            self.free_camera_toggled = false;
            self.recenter_grace = 0;
            self.vehicle_a_held = false;
            self.vehicle_b_held = false;
            self.vehicle_tap = None;
            #[cfg(target_os = "android")]
            if self.game != 0 && aim.gyro && (gyro_delta.yaw_right_turns != 0.0 || gyro_delta.pitch_up_turns != 0.0) {
                let is_air = self.game == kiu_common::GAME_FLYING;
                let (invert_x, invert_y) = if is_air {
                    (aim.invert_air_x, aim.invert_air_y)
                } else {
                    (aim.invert_land_x, aim.invert_land_y)
                };
                let sign_x = if invert_x { -1.0 } else { 1.0 };
                let sign_y = if invert_y { 1.0 } else { -1.0 };
                let gyro_mult = aim.gyro_speed.clamp(0.2, 3.0);
                let gyro_yaw_rate = gyro_delta.yaw_right_turns * 60.0;
                let gyro_pitch_rate = gyro_delta.pitch_up_turns * 60.0;
                let (dx, dy, cam_dx, cam_dy, mark) = if is_air {
                    (
                        gyro_yaw_rate * sign_x * AIR_GYRO_PX_PER_TURN_RATE * gyro_mult,
                        gyro_pitch_rate * sign_y * AIR_GYRO_PX_PER_TURN_RATE * gyro_mult,
                        0.0,
                        0.0,
                        MOUSE_AIM,
                    )
                } else {
                    let gx = gyro_yaw_rate * sign_x * LAND_GYRO_X_PX_PER_TURN_RATE * gyro_mult;
                    let gy = gyro_pitch_rate * sign_y * LAND_GYRO_Y_PX_PER_TURN_RATE * gyro_mult;
                    if aim.gyro_camera_mode == CameraPanMode::AlwaysOn {
                        (0.0, 0.0, gx, gy, MOUSE_LOOK_FREE)
                    } else {
                        (gx, gy, 0.0, 0.0, MOUSE_LOOK)
                    }
                };
                return Some(AimContribution { mark, dx, dy, cam_dx, cam_dy });
            }
            return None;
        }

        let sprint_owns = ((self.game == kiu_common::GAME_ON_FOOT && aim.sprint_mode.is_dedicated())
            || (self.game == kiu_common::GAME_FLYING && aim.air_manual_barrel_roll))
            && self.buttons.sprint != Button::Unknown;
        let sprint_btn = self.buttons.sprint;
        // If an older saved config bound a fire trigger/bumper (L / ZL / ZR) to the same
        // physical button as R (Z-target) or Y (reticle center), fire takes priority so
        // the trigger/bumper never gets stuck on camera recenter instead of firing.
        let fire_owns = |btn: Button| {
            btn != Button::Unknown
                && (btn == self.buttons.l || btn == self.buttons.zl || btn == self.buttons.zr)
        };
        let free_cam_btn = self.buttons.free_camera;
        let free_cam_owns = free_cam_btn != Button::Unknown
            && !(sprint_owns && sprint_btn == free_cam_btn)
            && !fire_owns(free_cam_btn);
        let free_cam_now = free_cam_owns && self.holding_gameplay(free_cam_btn);
        let r_now = !(sprint_owns && sprint_btn == self.buttons.r)
            && !fire_owns(self.buttons.r)
            && self.holding_gameplay(self.buttons.r);
        // Center Camera (default L3) yields to a dedicated Sprint / Barrel Roll, Free Camera Pan
        // or fire on the same button, as the fixed L3 did before it was bindable.
        let center_btn = self.buttons.center_camera;
        let center_now = !(sprint_owns && sprint_btn == center_btn)
            && !(free_cam_owns && free_cam_btn == center_btn)
            && !fire_owns(center_btn)
            && self.holding_gameplay(center_btn);
        let y_now = !(sprint_owns && sprint_btn == self.buttons.y)
            && !fire_owns(self.buttons.y)
            && self.holding_gameplay(self.buttons.y);
        input.buttons.remove(PadState::R | PadState::Y);
        if r_now && !self.recenter_held {
            self.recenter_pending = true;
        }
        if center_now && !self.center_held {
            self.center_pending = true;
        }
        if y_now && !self.reticle_center_held {
            self.reticle_center_pending = true;
        }
        if r_now || center_now || y_now {
            self.recenter_grace = RECENTER_GRACE_FRAMES;
        } else {
            self.recenter_grace = self.recenter_grace.saturating_sub(1);
        }
        self.recenter_held = r_now;
        self.center_held = center_now;
        self.reticle_center_held = y_now;

        // Match Switch UprisingNX: both bumpers (L) and triggers (ZL / ZR) fire in battle.
        if input.buttons.intersects(PadState::ZL | PadState::ZR) {
            input.buttons.remove(PadState::ZL | PadState::ZR);
            input.buttons.insert(PadState::L);
        }

        // Vehicle Special Action (A) and Dismount (B) HUD touch pulses.
        if self.game == kiu_common::GAME_VEHICLE {
            let a_now = self.holding_gameplay(self.buttons.vehicle_special);
            let b_now = self.holding_gameplay(self.buttons.exit_vehicle);
            for (pad_btn, bound) in self.live_map() {
                if bound != Button::Unknown
                    && (bound == self.buttons.vehicle_special || bound == self.buttons.exit_vehicle)
                {
                    input.buttons.remove(pad_btn);
                }
            }
            if prev_game != kiu_common::GAME_VEHICLE {
                // Seed held state on vehicle entry so holding the bound button while boarding
                // does not immediately trigger a vehicle tap on frame 1.
                self.vehicle_a_held = a_now;
                self.vehicle_b_held = b_now;
            } else {
                if a_now && !self.vehicle_a_held {
                    self.vehicle_tap = Some((VEHICLE_SPECIAL_TOUCH, VEHICLE_TAP_FRAMES));
                } else if b_now && !self.vehicle_b_held {
                    self.vehicle_tap = Some((VEHICLE_DISMOUNT_TOUCH, VEHICLE_TAP_FRAMES));
                }
                self.vehicle_a_held = a_now;
                self.vehicle_b_held = b_now;
            }
            if let Some((pos, rem)) = self.vehicle_tap {
                input.touch = Some(pos);
                self.vehicle_tap = (rem > 1).then_some((pos, rem - 1));
            }
        } else {
            self.vehicle_a_held = false;
            self.vehicle_b_held = false;
            self.vehicle_tap = None;
        }

        let (cx, cy) = stick_curve(rx, ry, dz);
        let is_air = self.game == kiu_common::GAME_FLYING;
        let (invert_x, invert_y) = if is_air {
            (aim.invert_air_x, aim.invert_air_y)
        } else {
            (aim.invert_land_x, aim.invert_land_y)
        };
        let sign_x = if invert_x { -1.0 } else { 1.0 };
        let sign_y = if invert_y { 1.0 } else { -1.0 };
        let air_mult = aim.air_speed.clamp(0.2, 3.0);
        let land_mult = aim.land_speed.clamp(0.2, 3.0);
        let gyro_mult = aim.gyro_speed.clamp(0.2, 3.0);
        // Pause gyro while holding R/Y/Center Camera (+ brief settle grace) for comfortable hand ratcheting.
        let use_gyro = aim.gyro && self.recenter_grace == 0;
        let gyro_yaw_rate = if use_gyro { gyro_delta.yaw_right_turns * 60.0 } else { 0.0 };
        let gyro_pitch_rate = if use_gyro { gyro_delta.pitch_up_turns * 60.0 } else { 0.0 };
        let (dx, dy, cam_dx, cam_dy, mark) = if is_air {
            self.free_camera_held = free_cam_now;
            self.free_camera_toggled = false;
            let dx = cx * sign_x * AIR_PX_PER_FRAME * air_mult
                + gyro_yaw_rate * sign_x * AIR_GYRO_PX_PER_TURN_RATE * gyro_mult;
            let dy = cy * sign_y * AIR_PX_PER_FRAME * air_mult
                + gyro_pitch_rate * sign_y * AIR_GYRO_PX_PER_TURN_RATE * gyro_mult;
            let mark = if std::mem::take(&mut self.recenter_pending)
                || std::mem::take(&mut self.center_pending)
                || std::mem::take(&mut self.reticle_center_pending)
            {
                MOUSE_AIM_RECENTER
            } else {
                MOUSE_AIM
            };
            (dx, dy, 0.0, 0.0, mark)
        } else {
            if free_cam_now && !self.free_camera_held {
                self.free_camera_toggled = !self.free_camera_toggled;
            }
            self.free_camera_held = free_cam_now;
            if !matches!(aim.stick_camera_mode, CameraPanMode::Toggle)
                && !matches!(aim.gyro_camera_mode, CameraPanMode::Toggle)
            {
                self.free_camera_toggled = false;
            }
            let stick_dx = cx * sign_x * LAND_X_PX_PER_FRAME * land_mult;
            let stick_dy = cy * sign_y * LAND_Y_PX_PER_FRAME * land_mult;
            let gyro_dx = gyro_yaw_rate * sign_x * LAND_GYRO_X_PX_PER_TURN_RATE * gyro_mult;
            let gyro_dy = gyro_pitch_rate * sign_y * LAND_GYRO_Y_PX_PER_TURN_RATE * gyro_mult;
            let is_free = |mode: CameraPanMode| match mode {
                CameraPanMode::Hold => free_cam_now,
                CameraPanMode::Toggle => self.free_camera_toggled,
                CameraPanMode::AlwaysOn => true,
            };
            let stick_free = is_free(aim.stick_camera_mode);
            let gyro_free = is_free(aim.gyro_camera_mode);
            let (mut dx, mut dy, mut cam_dx, mut cam_dy) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            if stick_free {
                cam_dx += stick_dx;
                cam_dy += stick_dy;
            } else {
                dx += stick_dx;
                dy += stick_dy;
            }
            if gyro_free {
                cam_dx += gyro_dx;
                cam_dy += gyro_dy;
            } else {
                dx += gyro_dx;
                dy += gyro_dy;
            }
            let all_free = stick_free && (!use_gyro || gyro_free);
            let mark = if std::mem::take(&mut self.recenter_pending) {
                MOUSE_LOOK_RECENTER
            } else if std::mem::take(&mut self.center_pending) {
                MOUSE_LOOK_CENTER
            } else if std::mem::take(&mut self.reticle_center_pending) {
                MOUSE_RETICLE_CENTER
            } else if self.recenter_held {
                MOUSE_LOOK_HOLD
            } else if all_free {
                MOUSE_LOOK_FREE
            } else {
                MOUSE_LOOK
            };
            (dx, dy, cam_dx, cam_dy, mark)
        };

        Some(AimContribution { mark, dx, dy, cam_dx, cam_dy })
    }

    /// Drives KIU's `MLK1`/`MAM1` mailbox and Z-targeting from a connected controller (test helper).
    /// Returns `true` when the controller contributed to the mailbox this frame.
    #[cfg(test)]
    pub fn feed_kiu_mailbox(
        &mut self,
        said: u32,
        aim: PadAimSettings,
        input: &mut InputState,
        mailbox: &mut [u32],
    ) -> bool {
        let Some(contrib) = self.take_kiu_aim_contribution(said, aim, input) else {
            return false;
        };
        crate::input::write_aim_mailbox(mailbox, &mut self.untaken, Some(contrib));
        true
    }

    /// what the controllers hold down, over what the keyboard does.
    #[cfg(test)]
    pub fn apply(&self, state: InputState) -> InputState {
        self.apply_filtered(state, false, false, false, false)
    }

    /// Applies controller buttons and sticks to `state`, optionally suppressing the physical
    /// `Button::Select` (Minus / View / Share) button when it is reserved for the KIU menu,
    /// `buttons.sprint` when dedicated Sprint / Dodge mode is active, `buttons.dodge`
    /// during Land Battles so Tap Dodge (default South / B) does not also fire/cancel, and
    /// `buttons.camera_zoom_*` during Land Battles so zoom bindings do not double-fire a 3DS button.
    pub fn apply_filtered(
        &self,
        mut state: InputState,
        suppress_select_button: bool,
        suppress_sprint_button: bool,
        suppress_dodge_button: bool,
        suppress_zoom_buttons: bool,
    ) -> InputState {
        let dz = self.deadzone.max(0.05);
        let mut best_l = (state.circle_x, state.circle_y);
        let mut best_l_mag = best_l.0.hypot(best_l.1).max(dz);
        let mut best_r = (state.c_stick_x, state.c_stick_y);
        let mut best_r_mag = best_r.0.hypot(best_r.1).max(dz);
        let is_suppressed = |bound: Button| -> bool {
            if suppress_select_button && bound == Button::Select {
                return true;
            }
            if suppress_sprint_button
                && self.buttons.sprint != Button::Unknown
                && bound == self.buttons.sprint
            {
                return true;
            }
            if suppress_dodge_button
                && self.buttons.dodge != Button::Unknown
                && bound == self.buttons.dodge
            {
                return true;
            }
            if suppress_zoom_buttons
                && ((self.buttons.camera_zoom_in != Button::Unknown && bound == self.buttons.camera_zoom_in)
                    || (self.buttons.camera_zoom_out != Button::Unknown && bound == self.buttons.camera_zoom_out)
                    || (self.buttons.camera_zoom_cycle != Button::Unknown && bound == self.buttons.camera_zoom_cycle))
            {
                return true;
            }
            self.suppress_until_released.contains(&bound)
        };
        let apply_btns_and_sticks = |state: &mut InputState,
                                     best_l: &mut (f32, f32),
                                     best_l_mag: &mut f32,
                                     best_r: &mut (f32, f32),
                                     best_r_mag: &mut f32,
                                     btns: HidButtons,
                                     lstick: (f32, f32),
                                     rstick: (f32, f32)| {
            for (button, bound) in self.live_map() {
                if is_suppressed(bound) {
                    continue;
                }
                if btns.contains(bound) {
                    state.buttons.set(button, true);
                }
            }
            fold_stick_max(best_l, best_l_mag, lstick);
            fold_stick_max(best_r, best_r_mag, rstick);
        };
        #[cfg(not(target_os = "android"))]
        if let Some(sdl) = self.active_sdl_state() {
            apply_btns_and_sticks(
                &mut state,
                &mut best_l,
                &mut best_l_mag,
                &mut best_r,
                &mut best_r_mag,
                sdl.buttons,
                sdl.left_stick,
                sdl.right_stick,
            );
            state.circle_x = best_l.0;
            state.circle_y = best_l.1;
            state.c_stick_x = best_r.0;
            state.c_stick_y = best_r.1;
            return state;
        }
        let hid = self.active_hid_gamepad();
        let xinput_slots = self.active_xinput_slots(hid.as_ref());
        let xinput_active = xinput_slots.iter().any(Option::is_some);
        for (btns, lstick, rstick) in hid
            .iter()
            .map(|h| (h.buttons, h.left_stick, h.right_stick))
            .chain(xinput_slots.iter().flatten().map(|s| (s.buttons, s.left_stick, s.right_stick)))
        {
            apply_btns_and_sticks(
                &mut state,
                &mut best_l,
                &mut best_l_mag,
                &mut best_r,
                &mut best_r_mag,
                btns,
                lstick,
                rstick,
            );
        }
        if let Some(gilrs) = &self.gilrs {
            for (_, pad) in gilrs.gamepads() {
                if !Self::is_usable_gilrs_pad(pad, hid.as_ref(), xinput_active) {
                    continue;
                }
                for (button, bound) in self.live_map() {
                    if is_suppressed(bound) {
                        continue;
                    }
                    if holding_on(pad, bound) || self.gilrs_held.contains(bound) {
                        state.buttons.set(button, true);
                    }
                }
                // the d-pad of some controllers is a pair of axes; respect suppression & bindings
                let dpad = [
                    (Button::DPadRight, pad.value(Axis::DPadX) > 0.5),
                    (Button::DPadLeft, pad.value(Axis::DPadX) < -0.5),
                    (Button::DPadUp, pad.value(Axis::DPadY) > 0.5),
                    (Button::DPadDown, pad.value(Axis::DPadY) < -0.5),
                ];
                for (dpad_btn, held) in dpad {
                    if !held || is_suppressed(dpad_btn) {
                        continue;
                    }
                    for (button, bound) in self.live_map() {
                        if bound == dpad_btn {
                            state.buttons.set(button, true);
                        }
                    }
                }
                // the left stick is the circle pad and the right one the
                // C-stick, up positive as the console has it
                fold_stick_max(&mut best_l, &mut best_l_mag, (pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY)));
                fold_stick_max(&mut best_r, &mut best_r_mag, (pad.value(Axis::RightStickX), pad.value(Axis::RightStickY)));
            }
        }
        state.circle_x = best_l.0;
        state.circle_y = best_l.1;
        state.c_stick_x = best_r.0;
        state.c_stick_y = best_r.1;
        state
    }
}

/// `map` as the game reads it: in a menu the D-pad drives the 3DS D-pad and nothing else, so
/// moving a power onto another D-pad direction (Use Power on D-Up) cannot turn menu
/// directions around; in play the bindings stand as they are.
fn menu_dpad_map(mut map: [(PadState, Button); 14], menu: bool) -> [(PadState, Button); 14] {
    if !menu {
        return map;
    }
    const DPAD: [(PadState, Button); 4] = [
        (PadState::UP, Button::DPadUp),
        (PadState::DOWN, Button::DPadDown),
        (PadState::LEFT, Button::DPadLeft),
        (PadState::RIGHT, Button::DPadRight),
    ];
    for (button, bound) in &mut map {
        if let Some((_, own)) = DPAD.iter().find(|(direction, _)| direction == button) {
            *bound = *own;
        } else if DPAD.iter().any(|(_, pad)| pad == bound) {
            *bound = Button::Unknown;
        }
    }
    map
}

/// Controller button name formatted in the chosen glyph style (`Xbox`, `PlayStation`, `Nintendo`, `Generic`).
pub fn button_label(button: Button, style: ButtonLabels) -> &'static str {
    if button == Button::Unknown {
        return "Unbound";
    }
    match style {
        ButtonLabels::Xbox => match button {
            Button::South => "A",
            Button::East => "B",
            Button::North => "Y",
            Button::West => "X",
            Button::LeftTrigger => "LB",
            Button::RightTrigger => "RB",
            Button::LeftTrigger2 => "LT",
            Button::RightTrigger2 => "RT",
            Button::Select => "View",
            Button::Start => "Menu",
            Button::Mode => "Xbox",
            Button::LeftThumb => "LS (Click)",
            Button::RightThumb => "RS (Click)",
            _ => button_name(button),
        },
        ButtonLabels::PlayStation => match button {
            Button::South => "Cross (×)",
            Button::East => "Circle (○)",
            Button::North => "Triangle (△)",
            Button::West => "Square (□)",
            Button::LeftTrigger => "L1",
            Button::RightTrigger => "R1",
            Button::LeftTrigger2 => "L2",
            Button::RightTrigger2 => "R2",
            Button::Select => "Create",
            Button::Start => "Options",
            Button::Mode => "PS",
            Button::LeftThumb => "L3 (Click)",
            Button::RightThumb => "R3 (Click)",
            _ => button_name(button),
        },
        ButtonLabels::Nintendo => match button {
            Button::South => "B",
            Button::East => "A",
            Button::North => "X",
            Button::West => "Y",
            Button::LeftTrigger => "L",
            Button::RightTrigger => "R",
            Button::LeftTrigger2 => "ZL",
            Button::RightTrigger2 => "ZR",
            Button::Select => "Minus (−)",
            Button::Start => "Plus (+)",
            Button::Mode => "Home",
            Button::LeftThumb => "L3 (Click Stick)",
            Button::RightThumb => "R3 (Click Stick)",
            _ => button_name(button),
        },
        ButtonLabels::Auto | ButtonLabels::Generic => button_name(button),
    }
}

/// a controller button as a person would call it (generic positional labels).
pub fn button_name(button: Button) -> &'static str {
    match button {
        Button::South => "Bottom face",
        Button::East => "Right face",
        Button::North => "Top face",
        Button::West => "Left face",
        Button::LeftTrigger => "LB / L1",
        Button::RightTrigger => "RB / R1",
        Button::LeftTrigger2 => "LT / L2",
        Button::RightTrigger2 => "RT / R2",
        Button::Select => "Back / Select",
        Button::Start => "Start",
        Button::Mode => "Home",
        Button::LeftThumb => "L3 (Click Stick)",
        Button::RightThumb => "R3 (Click Stick)",
        Button::DPadUp => "D-pad up",
        Button::DPadDown => "D-pad down",
        Button::DPadLeft => "D-pad left",
        Button::DPadRight => "D-pad right",
        Button::C => "C",
        Button::Z => "Z",
        Button::Unknown => "Unbound",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_power_on_another_dpad_direction_leaves_menu_directions_alone() {
        // the report: Use Power (3DS D-Down) moved to D-Up
        let mut buttons = crate::settings::PadButtons::default();
        buttons.down = Button::DPadUp;
        buttons.select = Button::DPadLeft;
        let pressed_by = |map: [(PadState, Button); 14], pad: Button| {
            map.iter().filter(|(_, bound)| *bound == pad).fold(PadState::empty(), |all, (b, _)| all | *b)
        };

        // in a menu D-Up is up only, D-Down is down again, D-Left is only left
        let menu = super::menu_dpad_map(buttons.map(), true);
        assert_eq!(pressed_by(menu, Button::DPadUp), PadState::UP);
        assert_eq!(pressed_by(menu, Button::DPadDown), PadState::DOWN);
        assert_eq!(pressed_by(menu, Button::DPadLeft), PadState::LEFT);

        // in play D-Up uses the power, as bound
        let play = super::menu_dpad_map(buttons.map(), false);
        assert!(pressed_by(play, Button::DPadUp).contains(PadState::DOWN));
        assert_eq!(pressed_by(play, Button::DPadDown), PadState::empty());
    }

    /// with no controller, or no way to ask for one, the keyboard's input
    /// goes through as it was.
    #[test]
    fn no_controller_leaves_the_keyboard_alone() {
        let gamepads = Gamepads::new(PadButtons::default());
        if gamepads.gilrs.as_ref().is_some_and(|gilrs| gilrs.gamepads().next().is_some()) {
            return;
        }
        let state = InputState { buttons: PadState::A, circle_x: 1.0, circle_y: 0.0, touch: Some((1, 2)), ..InputState::default() };
        let applied = gamepads.apply(state);
        assert_eq!(applied.buttons, PadState::A);
        assert_eq!((applied.circle_x, applied.circle_y, applied.touch), (1.0, 0.0, Some((1, 2))));
    }

    #[test]
    fn detects_controller_glyph_styles_from_name() {
        assert_eq!(detect_button_style("DualSense Wireless Controller"), ButtonLabels::PlayStation);
        assert_eq!(detect_button_style("Nintendo Switch Pro Controller"), ButtonLabels::Nintendo);
        assert_eq!(detect_button_style("Xbox Wireless Controller"), ButtonLabels::Xbox);
        assert_eq!(detect_button_style("Valve Steam Deck"), ButtonLabels::Xbox);
        assert_eq!(detect_button_style("8BitDo SN30"), ButtonLabels::Generic);
        assert_eq!(detect_button_style("Nintendo Wii Remote Nunchuk"), ButtonLabels::Nintendo);
        assert_eq!(detect_button_style("Joy-Con (R)"), ButtonLabels::Nintendo);
    }

    #[test]
    #[cfg(not(target_os = "android"))]
    fn steam_input_virtual_pads_borrow_the_controllers_gyro() {
        use crate::sdl_pad::SdlPollState;
        let pads = |steam_virtual, has_gyro| SdlPollState { steam_virtual, has_gyro, ..SdlPollState::default() };
        // launched by Steam: only the gyro-less virtual pad, so the real pad's gyro is read natively
        assert!(steam_virtual_needs_native_gyro(&pads(true, false)));
        // a pad SDL reads gyro from itself (Steam Input off for it, or no Steam): SDL keeps it
        assert!(!steam_virtual_needs_native_gyro(&pads(true, true)));
        assert!(!steam_virtual_needs_native_gyro(&pads(false, true)));
        // no Steam, no gyro pad, or no pad at all: nothing changes
        assert!(!steam_virtual_needs_native_gyro(&pads(false, false)));
    }

    #[test]
    fn split_nintendo_hid_shadow_never_blocks_companion_half_or_nunchuk() {
        let jc_r = HidGamepadState { vid: 0x057E, pid: 0x2007, name: "Joy-Con (R)".into(), ..Default::default() };
        assert!(matches_hid_shadow(Some(0x057E), Some(0x2007), "Joy-Con (R)", Some(&jc_r)));
        assert!(!matches_hid_shadow(Some(0x057E), Some(0x2006), "Joy-Con (L)", Some(&jc_r)));
        assert!(!matches_hid_shadow(None, None, "Joy-Con (L)", Some(&jc_r)));
        assert!(!matches_hid_shadow(None, None, "Steam Virtual Gamepad", Some(&jc_r)));

        // Once Joy-Con (L) + (R) are paired natively, both halves and Steam Virtual are shadowed.
        let jc_pair = HidGamepadState {
            vid: 0x057E,
            pid: 0x2007,
            companion_pid: Some(0x2006),
            name: "Nintendo Joy-Con (L+R)".into(),
            ..Default::default()
        };
        assert!(matches_hid_shadow(Some(0x057E), Some(0x2007), "Joy-Con (R)", Some(&jc_pair)));
        assert!(matches_hid_shadow(Some(0x057E), Some(0x2006), "Joy-Con (L)", Some(&jc_pair)));
        assert!(matches_hid_shadow(None, None, "Joy-Con (L/R)", Some(&jc_pair)));
        assert!(matches_hid_shadow(None, None, "Steam Virtual Gamepad", Some(&jc_pair)));

        let wii = HidGamepadState { vid: 0x057E, pid: 0x0330, name: "Nintendo Wii Remote".into(), ..Default::default() };
        assert!(matches_hid_shadow(None, None, "Nintendo Wii Remote", Some(&wii)));
        assert!(!matches_hid_shadow(None, None, "Nintendo Wii Remote Nunchuk", Some(&wii)));
    }

    #[test]
    fn button_labels_format_unbound_and_styles_cleanly() {
        assert_eq!(button_label(Button::Unknown, ButtonLabels::Xbox), "Unbound");
        assert_eq!(button_label(Button::East, ButtonLabels::Nintendo), "A");
        assert_eq!(button_label(Button::East, ButtonLabels::Xbox), "B");
        assert_eq!(button_label(Button::East, ButtonLabels::PlayStation), "Circle (○)");
        assert_eq!(button_label(Button::LeftTrigger2, ButtonLabels::PlayStation), "L2");
        assert_eq!(button_label(Button::LeftTrigger2, ButtonLabels::Nintendo), "ZL");
    }

    #[test]
    fn stick_curve_respects_custom_deadzone() {
        assert_eq!(stick_curve(0.12, 0.0, 0.15), (0.0, 0.0));
        let (x, y) = stick_curve(0.60, 0.0, 0.15);
        assert!(x > 0.2 && x < 0.7 && y == 0.0);
        assert_eq!(stick_curve(1.0, 0.0, 0.15), (1.0, 0.0));
    }

    #[test]
    fn triggers_zl_and_zr_both_fire_in_battle_matching_switch() {
        let mut pads = Gamepads::new(PadButtons::default());
        pads.active = true;
        for trigger in [PadState::ZL, PadState::ZR, PadState::L] {
            let mut input = InputState {
                buttons: trigger | PadState::R | PadState::Y,
                ..InputState::default()
            };
            let mut mailbox = [0u32; 4];
            assert!(pads.feed_kiu_mailbox(
                kiu_common::GAME_FLYING,
                PadAimSettings::default(),
                &mut input,
                &mut mailbox,
            ));
            assert!(input.buttons.contains(PadState::L), "{trigger:?} should fire via PadState::L");
            assert!(!input.buttons.intersects(PadState::ZL | PadState::ZR | PadState::R | PadState::Y));
        }
    }

    #[test]
    fn simultaneous_mouse_trackpad_and_gamepad_stick_gyro_merge_into_mailbox() {
        use crate::input::{merge_aim_contributions, write_aim_mailbox, AimMode, Keyboard};
        use crate::settings::Keys;

        let mut kb = Keyboard::new(Keys::default());
        let mut pads = Gamepads::new(PadButtons::default());
        let mut mailbox = [0u32; 4];
        let mut untaken = 0u8;

        // Enter Land battle: keep keyboard.game_mode updated even while gamepad is active.
        assert_eq!(kb.game_mode(kiu_common::GAME_ON_FOOT), Some(Some(AimMode::Land)));
        assert_eq!(kb.game_aim_mode(), Some(AimMode::Land));

        // Player engages trackpad/mouse aim in battle while steering with Left Stick and turning
        // camera with Right Stick + Gyro, AND clicking trackpad (LMB) to fire!
        kb.set_aim(Some(AimMode::Land));
        kb.aim_by(12.0, -4.0); // past AIM_KNEE -> exact (12.0, -4.0)
        kb.fire(true);

        let mut input = kb.state();
        // Simulate gamepad left stick actively steering Pit simultaneously.
        input.circle_x = 0.8;
        input.circle_y = 0.6;
        assert!(input.buttons.contains(PadState::L), "trackpad click fires PadState::L");
        assert_eq!(input.touch, None, "trackpad click in battle must NOT emit bottom-screen touch");

        let gyro = GyroDelta { yaw_right_turns: 0.002, pitch_up_turns: 0.001 };
        let pad_contrib = pads.take_kiu_aim_contribution_with(
            kiu_common::GAME_ON_FOOT,
            PadAimSettings::default(),
            &mut input,
            (0.8, 0.6),
            (1.0, 0.0), // full right on right stick -> +LAND_X_PX_PER_FRAME
            gyro,
        );
        let kb_contrib = kb.take_aim_contribution(false, CameraPanMode::Hold, false);

        assert!(pads.is_active(), "gamepad stays active during hybrid mouse/trackpad play");
        assert!(input.buttons.contains(PadState::L), "PadState::L fire preserved alongside active gamepad");
        assert_eq!((input.circle_x, input.circle_y), (0.8, 0.6));

        let pad_c = pad_contrib.expect("pad should contribute right-stick + gyro");
        let kb_c = kb_contrib.expect("keyboard should contribute trackpad aim");
        let expected_pad_dx = LAND_X_PX_PER_FRAME + (0.002 * 60.0) * LAND_GYRO_X_PX_PER_TURN_RATE;
        let expected_pad_dy = (0.001 * 60.0) * (-1.0) * LAND_GYRO_Y_PX_PER_TURN_RATE;
        assert!((pad_c.dx - expected_pad_dx).abs() < 1e-4);
        assert!((pad_c.dy - expected_pad_dy).abs() < 1e-4);

        let merged = merge_aim_contributions(Some(kb_c), Some(pad_c));
        write_aim_mailbox(&mut mailbox, &mut untaken, merged);
        assert_eq!(mailbox[0], MOUSE_LOOK);
        assert!((f32::from_bits(mailbox[1]) - (12.0 + expected_pad_dx)).abs() < 1e-4);
        assert!((f32::from_bits(mailbox[2]) - (-4.0 + expected_pad_dy)).abs() < 1e-4);

        // Air battle simultaneous merge + one-shot recenter from mouse Middle Click.
        assert_eq!(kb.game_mode(kiu_common::GAME_FLYING), Some(Some(AimMode::Air)));
        kb.set_aim(Some(AimMode::Air));
        kb.aim_by(-10.0, 6.0);
        kb.center_camera(true);
        mailbox = [0u32; 4];
        untaken = 0;

        let mut air_input = kb.state();
        let pad_air = pads.take_kiu_aim_contribution_with(
            kiu_common::GAME_FLYING,
            PadAimSettings::default(),
            &mut air_input,
            (0.0, 0.0),
            (0.0, 1.0), // full up on right stick -> -AIR_PX_PER_FRAME
            GyroDelta::default(),
        );
        let kb_air = kb.take_aim_contribution(false, CameraPanMode::Hold, false);
        let merged_air = merge_aim_contributions(kb_air, pad_air);
        write_aim_mailbox(&mut mailbox, &mut untaken, merged_air);
        assert_eq!(mailbox[0], MOUSE_AIM_RECENTER);
        assert!((f32::from_bits(mailbox[1]) - -10.0).abs() < 1e-4);
        assert!((f32::from_bits(mailbox[2]) - (6.0 - AIR_PX_PER_FRAME)).abs() < 1e-4);
    }

    #[test]
    fn idle_plugged_in_controller_does_not_drift_pure_kbm_aim() {
        let mut pads = Gamepads::new(PadButtons::default());
        assert!(!pads.is_active());
        let mut input = InputState::default();
        // Desk vibration / gyro noise while controller has never been touched must NOT activate
        // the controller or inject gyro drift into KBM aim.
        let noise = GyroDelta { yaw_right_turns: 0.005, pitch_up_turns: -0.004 };
        let contrib = pads.take_kiu_aim_contribution_with(
            kiu_common::GAME_ON_FOOT,
            PadAimSettings::default(),
            &mut input,
            (0.0, 0.0),
            (0.0, 0.0),
            noise,
        );
        assert!(contrib.is_none(), "untouched idle controller must not drift KBM aim");
        assert!(!pads.is_active());
    }

    #[test]
    fn windows_native_hid_gamepad_drives_dualsense_and_switch_pro_even_without_gilrs() {
        let mut pads = Gamepads::new_deferred(PadButtons::default());
        assert!(pads.gilrs.is_none(), "deferred init leaves gilrs uninitialized until window exists");
        pads.use_hid_gamepad = true;

        let mut btns = HidButtons::default();
        btns.set(Button::RightTrigger2, true); // ZR -> fires L in KIU battle
        btns.set(Button::South, true); // B / Cross
        btns.set(Button::DPadUp, true);
        let mut state = HidGamepadState {
            vid: 0x054C,
            pid: 0x0CE6,
            companion_pid: None,
            name: "DualSense Wireless Controller".to_owned(),
            buttons: btns,
            left_stick: (0.90, 0.20),
            right_stick: (-0.50, 0.60),
        };
        pads.test_hid_state = Some(state.clone());

        // Snapshot exposes connected DualSense & live stick deflection with PlayStation style.
        let snap = pads.snapshot();
        assert_eq!(snap.connected, vec!["DualSense Wireless Controller"]);
        assert_eq!(snap.detected_style, ButtonLabels::PlayStation);
        assert!((snap.left_stick.0 - 0.90).abs() < 1e-4 && (snap.left_stick.1 - 0.20).abs() < 1e-4);

        // First poll returns rising edges and activates the controller; second poll returns empty.
        let pressed = pads.poll();
        assert!(pressed.contains(&Button::RightTrigger2));
        assert!(pressed.contains(&Button::South));
        assert!(pressed.contains(&Button::DPadUp));
        assert!(pads.is_active());
        assert!(pads.poll().is_empty(), "held buttons must not re-fire rising edges");

        // holding(), nav_directions(), left_stick(), right_stick(), apply_filtered() all work.
        assert!(pads.holding(Button::RightTrigger2));
        assert_eq!(pads.nav_directions(), (true, false, false, true)); // DPadUp + left stick right
        assert_eq!(pads.left_stick(0.1), (0.90, 0.20));
        assert_eq!(pads.right_stick(0.1), (-0.50, 0.60));

        let mut input = pads.apply_filtered(InputState::default(), false, false, false, false);
        assert!(input.buttons.contains(PadState::ZR));
        assert!(input.buttons.contains(PadState::B));
        assert!((input.circle_x - 0.90).abs() < 1e-4 && (input.circle_y - 0.20).abs() < 1e-4);

        // KIU battle aim contribution converts ZR -> L fire and emits non-inverted right-stick aim.
        let contrib = pads
            .take_kiu_aim_contribution(kiu_common::GAME_ON_FOOT, PadAimSettings::default(), &mut input)
            .expect("native HID DualSense should drive KIU battle aim");
        assert!(input.buttons.contains(PadState::L));
        assert!(contrib.dx < 0.0, "right_stick.x < 0 aims left");
        assert!(contrib.dy < 0.0, "right_stick.y > 0 (up) pitches camera up (negative screen dy)");

        // WGI duplicate shadowing matches exact (vid, pid), Steam Virtual Gamepad, and missing-VID
        // family names, while leaving genuine second Xbox controllers untouched.
        assert!(matches_hid_shadow(Some(0x054C), Some(0x0CE6), "DualSense", Some(&state)));
        assert!(matches_hid_shadow(None, None, "Wireless Controller", Some(&state)));
        assert!(matches_hid_shadow(Some(0x045E), Some(0x028E), "Steam Virtual Gamepad", Some(&state)));
        assert!(!matches_hid_shadow(Some(0x045E), Some(0x02EA), "Xbox Wireless Controller", Some(&state)));

        // Closing Pause with B held while in a KIU vehicle must NOT eject Pit until B is released.
        let mut b_held = HidButtons::default();
        b_held.set(Button::South, true); // default PadButtons::b = Button::South
        state.buttons = b_held;
        pads.test_hid_state = Some(state.clone());
        pads.suppress_held_until_released();
        let mut veh_input = InputState::default();
        let _ = pads.take_kiu_aim_contribution_with(
            kiu_common::GAME_VEHICLE,
            PadAimSettings::default(),
            &mut veh_input,
            (0.0, 0.0),
            (0.0, 0.0),
            GyroDelta::default(),
        );
        assert!(veh_input.touch.is_none(), "suppressed B from closing Pause must not eject Pit from vehicle");
        // Once released and pressed intentionally in gameplay, dismount touch fires cleanly.
        state.buttons = HidButtons::default();
        pads.test_hid_state = Some(state.clone());
        pads.refresh_suppressed();
        state.buttons = b_held;
        pads.test_hid_state = Some(state);
        let mut veh_input2 = InputState::default();
        let _ = pads.take_kiu_aim_contribution_with(
            kiu_common::GAME_VEHICLE,
            PadAimSettings::default(),
            &mut veh_input2,
            (0.0, 0.0),
            (0.0, 0.0),
            GyroDelta::default(),
        );
        assert_eq!(veh_input2.touch, Some(VEHICLE_DISMOUNT_TOUCH));

        // Disconnecting all controllers clears `active` so KBM auto-mouse-aim resumes cleanly.
        pads.test_hid_state = None;
        let _ = pads.poll();
        assert!(!pads.is_active(), "disconnecting last controller must clear active flag");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_keeps_evdev_gilrs_by_default() {
        let pads = Gamepads::new_deferred(PadButtons::default());
        assert!(
            !pads.use_hid_gamepad || std::env::var_os("ZAKURO_HID_GAMEPAD").is_some(),
            "Linux must keep native evdev/gilrs gamepad input untouched by default"
        );
    }

    #[test]
    #[ignore = "live hardware probe requiring a connected Switch Pro / DualSense controller"]
    fn live_hardware_controller_probe() {
        // 1. Default Linux mode: evdev/gilrs + hidraw gyro
        let mut pads = Gamepads::new_deferred(PadButtons::default());
        pads.ensure_initialized();
        pads.start_gyro();
        std::thread::sleep(std::time::Duration::from_millis(450));
        let _ = pads.poll();
        let linux_snap = pads.snapshot();
        eprintln!("LINUX_DEFAULT_SNAP: {linux_snap:?}");
        assert!(!linux_snap.connected.is_empty(), "expected connected controller on Linux");
        assert!(linux_snap.gyro_device.is_some(), "expected gyro device on Linux");
        assert!(linux_snap.left_stick.0.abs() < 0.15 && linux_snap.left_stick.1.abs() < 0.15);

        // 2. Windows native HID mode on the exact same real hardware (verifies 0x30 parsing & WGI shadowing)
        pads.use_hid_gamepad = true;
        let _ = pads.poll();
        let win_hid_snap = pads.snapshot();
        eprintln!("WIN_HID_SNAP: {win_hid_snap:?}");
        assert_eq!(win_hid_snap.connected.len(), 1, "HID mode must shadow duplicate gilrs entry");
        assert!(win_hid_snap.gyro_device.is_some());
        assert!(
            win_hid_snap.left_stick.0.abs() < 0.10 && win_hid_snap.left_stick.1.abs() < 0.10,
            "resting 0x30 left stick must auto-center cleanly: {:?}",
            win_hid_snap.left_stick
        );
        assert!(
            win_hid_snap.right_stick.0.abs() < 0.10 && win_hid_snap.right_stick.1.abs() < 0.10,
            "resting 0x30 right stick must auto-center cleanly: {:?}",
            win_hid_snap.right_stick
        );
    }

    #[test]
    fn air_and_land_invert_independently_for_both_stick_and_gyro() {
        let mut pads = Gamepads::new_deferred(PadButtons::default());
        pads.active = true;
        let aim = PadAimSettings {
            invert_air_x: false,
            invert_air_y: true,
            invert_land_x: true,
            invert_land_y: false,
            ..Default::default()
        };
        let gyro = GyroDelta { yaw_right_turns: 0.002, pitch_up_turns: 0.002 };

        // Air battle: Y inverted (+up stick/gyro -> positive screen dy), X normal (+right -> positive dx).
        let mut input_air = InputState::default();
        let air = pads
            .take_kiu_aim_contribution_with(
                kiu_common::GAME_FLYING,
                aim,
                &mut input_air,
                (0.0, 0.0),
                (0.5, 0.5),
                gyro,
            )
            .expect("air contribution");
        assert!(air.dx > 0.0, "air X not inverted: dx={}", air.dx);
        assert!(air.dy > 0.0, "air Y inverted (+up -> +dy): dy={}", air.dy);

        // Land battle: X inverted (+right -> negative dx), Y normal (+up -> negative screen dy).
        let mut input_land = InputState::default();
        let land = pads
            .take_kiu_aim_contribution_with(
                kiu_common::GAME_ON_FOOT,
                aim,
                &mut input_land,
                (0.0, 0.0),
                (0.5, 0.5),
                gyro,
            )
            .expect("land contribution");
        assert!(land.dx < 0.0, "land X inverted: dx={}", land.dx);
        assert!(land.dy < 0.0, "land Y not inverted (+up -> -dy): dy={}", land.dy);

        // Verify gyro alone also follows Air vs Land inversion identically.
        let mut input_gyro_air = InputState::default();
        let g_air = pads
            .take_kiu_aim_contribution_with(
                kiu_common::GAME_FLYING,
                aim,
                &mut input_gyro_air,
                (0.0, 0.0),
                (0.0, 0.0),
                gyro,
            )
            .expect("gyro air");
        let mut input_gyro_land = InputState::default();
        let g_land = pads
            .take_kiu_aim_contribution_with(
                kiu_common::GAME_ON_FOOT,
                aim,
                &mut input_gyro_land,
                (0.0, 0.0),
                (0.0, 0.0),
                gyro,
            )
            .expect("gyro land");
        assert!(g_air.dx > 0.0 && g_air.dy > 0.0, "gyro air={g_air:?}");
        assert!(g_land.dx < 0.0 && g_land.dy < 0.0, "gyro land={g_land:?}");
    }

    #[test]
    fn decodes_xinput_buttons_triggers_and_sticks_with_zero_deadzone() {
        let all_bits = decode_xinput_gamepad(RawXInputGamepad {
            w_buttons: 0x0001
                | 0x0002
                | 0x0004
                | 0x0008
                | 0x0010
                | 0x0020
                | 0x0040
                | 0x0080
                | 0x0100
                | 0x0200
                | 0x0400
                | 0x1000
                | 0x2000
                | 0x4000
                | 0x8000,
            b_left_trigger: XINPUT_TRIGGER_THRESHOLD - 1,
            b_right_trigger: XINPUT_TRIGGER_THRESHOLD,
            s_thumb_lx: i16::MIN,
            s_thumb_ly: i16::MAX,
            s_thumb_rx: 1638, // ~5% deflection: must NOT be swallowed by any built-in deadzone
            s_thumb_ry: -1638,
        });
        for expected in [
            Button::DPadUp,
            Button::DPadDown,
            Button::DPadLeft,
            Button::DPadRight,
            Button::Start,
            Button::Select,
            Button::LeftThumb,
            Button::RightThumb,
            Button::LeftTrigger,
            Button::RightTrigger,
            Button::Mode,
            Button::South,
            Button::East,
            Button::West,
            Button::North,
            Button::RightTrigger2,
        ] {
            assert!(all_bits.buttons.contains(expected), "expected {expected:?} set");
        }
        assert!(!all_bits.buttons.contains(Button::LeftTrigger2), "101/255 < threshold 102");
        assert!((all_bits.left_stick.0 - -1.0).abs() < 1e-6);
        assert!((all_bits.left_stick.1 - 1.0).abs() < 1e-6);
        assert!(all_bits.right_stick.0 > 0.049 && all_bits.right_stick.0 < 0.051);
        assert!(all_bits.right_stick.1 < -0.049 && all_bits.right_stick.1 > -0.051);

        let rest = decode_xinput_gamepad(RawXInputGamepad::default());
        assert_eq!(rest.left_stick, (0.0, 0.0));
        assert_eq!(rest.right_stick, (0.0, 0.0));
        assert_eq!(rest.buttons, HidButtons::default());
    }

    #[test]
    fn windows_xinput_fast_path_drives_aim_buttons_and_shadows_wgi_duplicates() {
        let mut pads = Gamepads::new_deferred(PadButtons::default());
        pads.use_xinput = true;

        let decoded = decode_xinput_gamepad(RawXInputGamepad {
            w_buttons: 0x0001 | 0x2000, // DPadUp + East (Xbox B -> default PadButtons::a)
            b_left_trigger: 0,
            b_right_trigger: XINPUT_TRIGGER_THRESHOLD,
            s_thumb_lx: (0.85 * 32767.0) as i16,
            s_thumb_ly: (0.25 * 32767.0) as i16,
            s_thumb_rx: (-0.50 * 32768.0) as i16,
            s_thumb_ry: (0.60 * 32767.0) as i16,
        });
        pads.xinput.slots[0] = Some(decoded);

        let snap = pads.snapshot();
        assert_eq!(snap.connected, vec!["Xbox Controller (XInput)"]);
        assert_eq!(snap.detected_style, ButtonLabels::Xbox);
        assert!((snap.left_stick.0 - 0.85).abs() < 1e-3);
        assert!((snap.right_stick.0 - -0.50).abs() < 1e-3);

        let pressed = pads.poll();
        assert!(pressed.contains(&Button::DPadUp));
        assert!(pressed.contains(&Button::East));
        assert!(pressed.contains(&Button::RightTrigger2));
        assert!(pads.is_active());
        assert!(pads.poll().is_empty(), "held XInput buttons must not re-fire rising edges");

        assert!(pads.holding(Button::RightTrigger2));
        assert_eq!(pads.nav_directions(), (true, false, false, true)); // DPadUp + left stick right
        assert!((pads.left_stick(0.10).0 - 0.85).abs() < 1e-3);
        assert!((pads.right_stick(0.10).1 - 0.60).abs() < 1e-3);

        let mut input = pads.apply_filtered(InputState::default(), false, false, false, false);
        assert!(input.buttons.contains(PadState::ZR));
        assert!(input.buttons.contains(PadState::A));
        assert!((input.circle_x - 0.85).abs() < 1e-3);

        let contrib = pads
            .take_kiu_aim_contribution(kiu_common::GAME_ON_FOOT, PadAimSettings::default(), &mut input)
            .expect("XInput fast-path should drive KIU battle aim");
        assert!(input.buttons.contains(PadState::L), "ZR fires PadState::L in battle");
        assert!(contrib.dx < 0.0, "right_stick.x < 0 aims left");
        assert!(contrib.dy < 0.0, "right_stick.y > 0 pitches up (negative screen dy)");

        // WGI nil-UUID Xbox gamepads and Steam Virtual Gamepad are shadowed when XInput is active,
        // while non-XInput DirectInput devices (non-nil UUID + non-Xbox name) remain usable.
        assert!(matches_xinput_shadow([0u8; 16], "Xbox Wireless Controller", true));
        assert!(matches_xinput_shadow([1u8; 16], "Controller (Xbox One For Windows)", true));
        assert!(matches_xinput_shadow([1u8; 16], "Steam Virtual Gamepad", true));
        assert!(!matches_xinput_shadow([1u8; 16], "Mayflash GameCube Adapter", true));
        assert!(!matches_xinput_shadow([0u8; 16], "Xbox Wireless Controller", false));

        // Disconnecting XInput clears active flag cleanly.
        pads.xinput.slots[0] = None;
        let _ = pads.poll();
        assert!(!pads.is_active());
    }

    #[test]
    fn fire_binding_takes_priority_over_duplicate_camera_binding() {
        // Simulate an older saved config where both Fire (L / ZR) and Z-Target (R) or
        // Recenter Reticle (Y) ended up on RT / RB.
        let buttons = PadButtons {
            l: Button::RightTrigger,
            r: Button::RightTrigger,
            zr: Button::RightTrigger2,
            y: Button::RightTrigger2,
            ..PadButtons::default()
        };
        let mut pads = Gamepads::new_deferred(buttons);
        pads.use_xinput = true;
        pads.use_hid_gamepad = false;

        let mut xbtns = HidButtons::default();
        xbtns.set(Button::RightTrigger, true);
        xbtns.set(Button::RightTrigger2, true);
        pads.xinput.slots[0] = Some(XInputPadState {
            buttons: xbtns,
            left_stick: (0.0, 0.0),
            right_stick: (0.0, 0.0),
        });
        let _ = pads.poll();

        let mut input = pads.apply_filtered(InputState::default(), false, false, false, false);
        let contrib = pads
            .take_kiu_aim_contribution(kiu_common::GAME_ON_FOOT, PadAimSettings::default(), &mut input)
            .expect("active gamepad in battle");
        assert!(input.buttons.contains(PadState::L), "RT/RB fire must produce PadState::L");
        assert_eq!(
            contrib.mark, MOUSE_LOOK,
            "duplicate R/Y camera bindings must yield to fire instead of triggering recenter"
        );
    }

    #[test]
    fn center_camera_fires_from_its_bound_button() {
        fn mark(pads: &mut Gamepads, held: &[Button], game: u32, aim: PadAimSettings) -> (u32, PadState) {
            let mut buttons = HidButtons::default();
            for &button in held {
                buttons.set(button, true);
            }
            pads.xinput.slots[0] = Some(XInputPadState { buttons, left_stick: (0.0, 0.0), right_stick: (0.0, 0.0) });
            let _ = pads.poll();
            let mut input = pads.apply_filtered(InputState::default(), false, false, false, false);
            let contrib = pads.take_kiu_aim_contribution(game, aim, &mut input).expect("active gamepad in battle");
            (contrib.mark, input.buttons)
        }
        let foot = kiu_common::GAME_ON_FOOT;
        let aim = PadAimSettings::default();
        let mut pads = Gamepads::new_deferred(PadButtons::default());
        pads.use_xinput = true;
        pads.use_hid_gamepad = false;

        // default: L3 centers the camera behind Pit
        assert_eq!(mark(&mut pads, &[Button::LeftThumb], foot, aim).0, MOUSE_LOOK_CENTER);
        assert_eq!(mark(&mut pads, &[], foot, aim).0, MOUSE_LOOK);

        // moved to R3: R3 centers, L3 is free and does nothing
        pads.set_buttons(PadButtons { center_camera: Button::RightThumb, ..PadButtons::default() });
        let (center, pressed) = mark(&mut pads, &[Button::RightThumb], foot, aim);
        assert_eq!((center, pressed), (MOUSE_LOOK_CENTER, PadState::empty()));
        assert_eq!(mark(&mut pads, &[], foot, aim).0, MOUSE_LOOK);
        let (l3, pressed) = mark(&mut pads, &[Button::LeftThumb], foot, aim);
        assert_eq!((l3, pressed), (MOUSE_LOOK, PadState::empty()));
        assert_eq!(mark(&mut pads, &[], foot, aim).0, MOUSE_LOOK);

        // one-shot: holding it does not keep re-centering
        assert_eq!(mark(&mut pads, &[Button::RightThumb], foot, aim).0, MOUSE_LOOK_CENTER);
        assert_eq!(mark(&mut pads, &[Button::RightThumb], foot, aim).0, MOUSE_LOOK);
        assert_eq!(mark(&mut pads, &[], foot, aim).0, MOUSE_LOOK);

        // in flight it recenters the reticle, as L3 did
        assert_eq!(mark(&mut pads, &[Button::RightThumb], kiu_common::GAME_FLYING, aim).0, MOUSE_AIM_RECENTER);
        assert_eq!(mark(&mut pads, &[], kiu_common::GAME_FLYING, aim).0, MOUSE_AIM);

        // a dedicated Sprint / Dodge on the same button keeps it, as it kept L3
        pads.set_buttons(PadButtons { center_camera: Button::RightThumb, sprint: Button::RightThumb, ..PadButtons::default() });
        let dedicated = PadAimSettings { sprint_mode: SprintMode::HoldButton, ..PadAimSettings::default() };
        assert_eq!(mark(&mut pads, &[Button::RightThumb], foot, dedicated).0, MOUSE_LOOK);
        assert_eq!(mark(&mut pads, &[], foot, dedicated).0, MOUSE_LOOK);
        assert_eq!(mark(&mut pads, &[Button::RightThumb], foot, aim).0, MOUSE_LOOK_CENTER);
        assert_eq!(mark(&mut pads, &[], foot, aim).0, MOUSE_LOOK);

        // unbound: nothing centers
        pads.set_buttons(PadButtons { center_camera: Button::Unknown, ..PadButtons::default() });
        assert_eq!(mark(&mut pads, &[Button::LeftThumb], foot, aim).0, MOUSE_LOOK);
    }

    #[test]
    fn pad_optional_free_camera_binding_emits_mlkf_on_foot() {
        let buttons = PadButtons {
            free_camera: Button::RightThumb,
            ..PadButtons::default()
        };
        let mut pads = Gamepads::new_deferred(buttons);
        pads.use_xinput = true;
        pads.use_hid_gamepad = false;

        let mut xbtns = HidButtons::default();
        xbtns.set(Button::RightThumb, true);
        pads.xinput.slots[0] = Some(XInputPadState {
            buttons: xbtns,
            left_stick: (0.0, 0.0),
            right_stick: (0.5, -0.25),
        });
        let _ = pads.poll();

        let mut input = pads.apply_filtered(InputState::default(), false, false, false, false);
        let contrib = pads
            .take_kiu_aim_contribution(kiu_common::GAME_ON_FOOT, PadAimSettings::default(), &mut input)
            .expect("active gamepad in battle");
        assert_eq!(contrib.mark, MOUSE_LOOK_FREE);
        assert_eq!((contrib.dx, contrib.dy), (0.0, 0.0));
        assert!(contrib.cam_dx > 0.0 && contrib.cam_dy != 0.0);

        // Release free_camera -> back to normal MOUSE_LOOK.
        pads.xinput.slots[0] = Some(XInputPadState {
            buttons: HidButtons::default(),
            left_stick: (0.0, 0.0),
            right_stick: (0.5, -0.25),
        });
        let _ = pads.poll();
        let released = pads
            .take_kiu_aim_contribution(kiu_common::GAME_ON_FOOT, PadAimSettings::default(), &mut input)
            .expect("active gamepad");
        assert_eq!(released.mark, MOUSE_LOOK);
        assert!(released.dx > 0.0 && released.dy != 0.0);
        assert_eq!((released.cam_dx, released.cam_dy), (0.0, 0.0));

        // Independent Stick (AlwaysOn) + Gyro (Hold): Right Stick pans camera (`cam_dx/dy`)
        // while Gyro moves reticle inside KIU's aim box (`dx/dy`) simultaneously.
        let split = PadAimSettings {
            stick_camera_mode: CameraPanMode::AlwaysOn,
            gyro_camera_mode: CameraPanMode::Hold,
            ..Default::default()
        };
        let gyro = GyroDelta { yaw_right_turns: 0.002, pitch_up_turns: -0.001 };
        let both = pads
            .take_kiu_aim_contribution_with(
                kiu_common::GAME_ON_FOOT,
                split,
                &mut input,
                (0.0, 0.0),
                (0.5, 0.0),
                gyro,
            )
            .expect("split stick + gyro");
        assert_eq!(both.mark, MOUSE_LOOK);
        assert!(both.dx > 0.0 && both.dy > 0.0, "gyro drives reticle box aim: {both:?}");
        assert!(both.cam_dx > 0.0 && both.cam_dy == 0.0, "stick drives direct camera pan: {both:?}");

        // Toggle mode: tapping free_camera latches MLKF on across release until tapped again.
        let toggle_aim = PadAimSettings {
            stick_camera_mode: CameraPanMode::Toggle,
            gyro_camera_mode: CameraPanMode::Toggle,
            ..Default::default()
        };
        pads.xinput.slots[0] = Some(XInputPadState {
            buttons: xbtns,
            left_stick: (0.0, 0.0),
            right_stick: (0.5, 0.0),
        });
        let _ = pads.poll();
        assert_eq!(
            pads.take_kiu_aim_contribution(kiu_common::GAME_ON_FOOT, toggle_aim, &mut input)
                .unwrap()
                .mark,
            MOUSE_LOOK_FREE
        );
        pads.xinput.slots[0] = Some(XInputPadState {
            buttons: HidButtons::default(),
            left_stick: (0.0, 0.0),
            right_stick: (0.5, 0.0),
        });
        let _ = pads.poll();
        let latched = pads
            .take_kiu_aim_contribution(kiu_common::GAME_ON_FOOT, toggle_aim, &mut input)
            .unwrap();
        assert_eq!(latched.mark, MOUSE_LOOK_FREE);
        assert!(latched.cam_dx > 0.0);
        pads.xinput.slots[0] = Some(XInputPadState {
            buttons: xbtns,
            left_stick: (0.0, 0.0),
            right_stick: (0.5, 0.0),
        });
        let _ = pads.poll();
        assert_eq!(
            pads.take_kiu_aim_contribution(kiu_common::GAME_ON_FOOT, toggle_aim, &mut input)
                .unwrap()
                .mark,
            MOUSE_LOOK
        );
    }

    #[test]
    fn matches_hid_shadow_covers_8bitdo_dinput() {
        let eightbitdo = HidGamepadState {
            vid: 0x2DC8,
            pid: 0x6012,
            companion_pid: None,
            name: "8BitDo Ultimate 2 Wireless".to_owned(),
            buttons: HidButtons::default(),
            left_stick: (0.0, 0.0),
            right_stick: (0.0, 0.0),
        };
        assert!(matches_hid_shadow(Some(0x2DC8), Some(0x6012), "8BitDo Ultimate 2", Some(&eightbitdo)));
        assert!(matches_hid_shadow(None, None, "8BitDo Ultimate 2 Wireless Controller", Some(&eightbitdo)));
        assert!(!matches_hid_shadow(Some(0x045E), Some(0x02EA), "Xbox Controller", Some(&eightbitdo)));
    }
}
