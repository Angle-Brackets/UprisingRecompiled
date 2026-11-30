//! game controllers, any the system knows, read through gilrs.

use gilrs::{Axis, Button, EventType, Gamepad, Gilrs};
use zakuro_core::services::hid::{InputState, PadState};

use crate::gyro::{GyroDelta, HidButtons, HidGamepadState};
use crate::input::{
    AimContribution, MOUSE_AIM, MOUSE_AIM_RECENTER, MOUSE_LOOK, MOUSE_LOOK_CENTER,
    MOUSE_LOOK_HOLD, MOUSE_LOOK_RECENTER, MOUSE_RETICLE_CENTER,
};
use crate::settings::{ButtonLabels, PadButtons, SprintMode};

/// On Windows, `gilrs` WGI `RawGameController` drops wired DualSense input and misreads
/// Switch Pro / 8BitDo Switch-mode `0x30` full-mode stick packets. Native HID gamepad decoding
/// in `gyro.rs` handles DualSense, DualShock 4, and Switch Pro / 8BitDo Switch mode directly
/// while keeping Linux (`evdev`) and macOS untouched (overridable via `ZAKURO_HID_GAMEPAD=1/0`).
fn default_use_hid_gamepad() -> bool {
    match std::env::var("ZAKURO_HID_GAMEPAD").ok().as_deref() {
        Some("1" | "true" | "yes") => true,
        Some("0" | "false" | "no") => false,
        _ => cfg!(any(target_os = "windows", target_os = "android")),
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
    if pad_vid == Some(h.vid) && pad_pid == Some(h.pid) {
        return true;
    }
    let lower = pad_name.to_ascii_lowercase();
    // Single Joy-Cons (0x2006 / 0x2007) and Wii Remotes (0x0306 / 0x0330) are often paired
    // alongside a companion half (opposite Joy-Con or Nunchuk) or merged by Steam Input into
    // a Steam Virtual Gamepad. Never shadow Steam Virtual or the opposite half for split pads!
    let is_split_nintendo = h.vid == 0x057E && matches!(h.pid, 0x2006 | 0x2007 | 0x0306 | 0x0330);
    if !is_split_nintendo && lower.contains("steam virtual") {
        return true;
    }
    // Fallback when Windows WGI omits VID/PID (None or 0): match controller family by name so
    // garbled Switch Pro / DualSense WGI readings cannot overwrite or double-fire native HID.
    if matches!(pad_vid, None | Some(0)) {
        match (h.vid, h.pid) {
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
            _ => false,
        }
    } else {
        false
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

const VEHICLE_SPECIAL_TOUCH: (u16, u16) = (28, 212);
const VEHICLE_DISMOUNT_TOUCH: (u16, u16) = (86, 218);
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
    recenter_held: bool,
    center_held: bool,
    reticle_center_held: bool,
    recenter_pending: bool,
    center_pending: bool,
    reticle_center_pending: bool,
    vehicle_a_held: bool,
    vehicle_b_held: bool,
    vehicle_tap: Option<((u16, u16), u8)>,
    /// Buttons still physically held right after closing an overlay menu; ignored by
    /// gameplay input until the player releases them.
    suppress_until_released: Vec<Button>,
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
        Gamepads {
            gilrs: None,
            gilrs_initialized: false,
            gyro: None,
            use_hid_gamepad: default_use_hid_gamepad(),
            hid_prev_buttons: HidButtons::default(),
            #[cfg(test)]
            test_hid_state: None,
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
            recenter_held: false,
            center_held: false,
            reticle_center_held: false,
            recenter_pending: false,
            center_pending: false,
            reticle_center_pending: false,
            vehicle_a_held: false,
            vehicle_b_held: false,
            vehicle_tap: None,
            suppress_until_released: Vec::new(),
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
            self.gilrs = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(Gilrs::new)) {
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

    /// Returns the active native HID gamepad snapshot (or Android JNI controller snapshot).
    fn active_hid_gamepad(&self) -> Option<HidGamepadState> {
        if !self.use_hid_gamepad {
            return None;
        }
        #[cfg(test)]
        if let Some(state) = &self.test_hid_state {
            return Some(state.clone());
        }
        #[cfg(target_os = "android")]
        {
            return crate::android_bridge::gamepad_state();
        }
        #[cfg(not(target_os = "android"))]
        self.gyro.as_ref().and_then(|g| g.gamepad_state())
    }

    /// True if `pad` is a connected, non-system-control `gilrs` gamepad that is NOT already
    /// handled by our native HID decoder (prevents stuck disconnected state & WGI duplicates).
    fn is_usable_gilrs_pad(pad: Gamepad<'_>, hid: Option<&HidGamepadState>) -> bool {
        pad.is_connected()
            && !is_system_control_device(pad.name())
            && !matches_hid_shadow(pad.vendor_id(), pad.product_id(), pad.name(), hid)
    }

    /// Starts the background HID gyro reader for DualSense / DualShock 4 / Switch Pro / Steam Deck.
    pub fn start_gyro(&mut self) {
        if self.gyro.is_none() {
            self.gyro = Some(crate::gyro::GyroReader::start());
        }
    }

    /// Informs the background HID reader whether gyro aiming is enabled by the user.
    pub fn set_gyro_enabled(&self, enabled: bool) {
        if let Some(gyro) = &self.gyro {
            gyro.set_enabled(enabled);
        }
    }

    /// Discards any gyro rotation integrated while paused, in menus, or unfocused so resuming
    /// never causes a sudden camera whiplash snap.
    pub fn discard_gyro_delta(&self) {
        if let Some(gyro) = &self.gyro {
            let _ = gyro.take_delta();
        }
    }

    /// Resets the gyro zero-drift calibration bias immediately.
    pub fn recalibrate_gyro(&self) {
        if let Some(gyro) = &self.gyro {
            gyro.recalibrate();
        }
    }

    pub fn set_buttons(&mut self, buttons: PadButtons) {
        self.buttons = buttons;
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
        self.vehicle_tap = None;
    }

    /// Live connected controller info, gyro availability, and stick deflections for the settings UI.
    pub fn snapshot(&self) -> GamepadSnapshot {
        let gyro_device = self.gyro.as_ref().and_then(|g| g.active_device());
        let hid = self.active_hid_gamepad();
        let mut connected = Vec::new();
        let mut left_stick = (0.0f32, 0.0f32);
        let mut right_stick = (0.0f32, 0.0f32);
        if let Some(h) = &hid {
            connected.push(h.name.clone());
            left_stick = (h.left_stick.0.clamp(-1.0, 1.0), h.left_stick.1.clamp(-1.0, 1.0));
            right_stick = (h.right_stick.0.clamp(-1.0, 1.0), h.right_stick.1.clamp(-1.0, 1.0));
        }
        if let Some(gilrs) = &self.gilrs {
            for (_, pad) in gilrs.gamepads() {
                if !Self::is_usable_gilrs_pad(pad, hid.as_ref()) {
                    continue;
                }
                connected.push(pad.name().to_owned());
                let (lx, ly) = (pad.value(Axis::LeftStickX).clamp(-1.0, 1.0), pad.value(Axis::LeftStickY).clamp(-1.0, 1.0));
                if lx.hypot(ly) > left_stick.0.hypot(left_stick.1) {
                    left_stick = (lx, ly);
                }
                let (rx, ry) = (pad.value(Axis::RightStickX).clamp(-1.0, 1.0), pad.value(Axis::RightStickY).clamp(-1.0, 1.0));
                if rx.hypot(ry) > right_stick.0.hypot(right_stick.1) {
                    right_stick = (rx, ry);
                }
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
        if let Some(gilrs) = &mut self.gilrs {
            while let Some(event) = gilrs.next_event() {
                let pad = gilrs.gamepad(event.id);
                let usable = !is_system_control_device(pad.name())
                    && !matches_hid_shadow(pad.vendor_id(), pad.product_id(), pad.name(), hid.as_ref());
                match event.event {
                    EventType::ButtonPressed(button, _) if usable => {
                        if button != Button::Unknown {
                            self.active = true;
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
                            self.active = true;
                            if !pressed.contains(&button) {
                                pressed.push(button);
                            }
                        } else if val < TRIGGER_THRESHOLD * 0.6 {
                            *held = false;
                        }
                    }
                    EventType::Connected => {
                        log::info!("controller connected, {}", pad.name());
                    }
                    EventType::Disconnected => {
                        log::info!("controller disconnected");
                        self.lt_analog_held = false;
                        self.rt_analog_held = false;
                    }
                    _ => {}
                }
            }
        }
        let any_connected = hid.is_some()
            || self
                .gilrs
                .as_ref()
                .is_some_and(|g| g.gamepads().any(|(_, pad)| Self::is_usable_gilrs_pad(pad, hid.as_ref())));
        if !any_connected {
            self.active = false;
            self.lt_analog_held = false;
            self.rt_analog_held = false;
        }
        pressed
    }

    /// whether a controller holds button down (handles both digital and analog triggers).
    pub fn holding(&self, button: Button) -> bool {
        if button == Button::Unknown {
            return false;
        }
        let hid = self.active_hid_gamepad();
        if hid.as_ref().is_some_and(|h| h.buttons.contains(button)) {
            return true;
        }
        self.gilrs.as_ref().is_some_and(|gilrs| {
            gilrs
                .gamepads()
                .any(|(_, pad)| Self::is_usable_gilrs_pad(pad, hid.as_ref()) && holding_on(pad, button))
        })
    }

    /// Like [`Self::holding`], but respects post-menu-close `suppress_until_released` so closing
    /// a menu with B/A/R/Y/L3 never leaks a gameplay action (e.g. ejecting Pit from a vehicle).
    #[inline]
    fn holding_gameplay(&self, button: Button) -> bool {
        button != Button::Unknown && !self.suppress_until_released.contains(&button) && self.holding(button)
    }

    /// Reads combined D-pad + Left Stick menu navigation directions `(up, down, left, right)`
    /// without disturbing gameplay input state.
    pub fn nav_directions(&self) -> (bool, bool, bool, bool) {
        let hid = self.active_hid_gamepad();
        let mut up = false;
        let mut down = false;
        let mut left = false;
        let mut right = false;
        let mut stick = (0.0f32, 0.0f32);
        if let Some(h) = &hid {
            up |= h.buttons.contains(Button::DPadUp) || h.buttons.contains(self.buttons.up);
            down |= h.buttons.contains(Button::DPadDown) || h.buttons.contains(self.buttons.down);
            left |= h.buttons.contains(Button::DPadLeft) || h.buttons.contains(self.buttons.left);
            right |= h.buttons.contains(Button::DPadRight) || h.buttons.contains(self.buttons.right);
            stick = (h.left_stick.0.clamp(-1.0, 1.0), h.left_stick.1.clamp(-1.0, 1.0));
        }
        if let Some(gilrs) = &self.gilrs {
            for (_, pad) in gilrs.gamepads() {
                if !Self::is_usable_gilrs_pad(pad, hid.as_ref()) {
                    continue;
                }
                up |= holding_on(pad, Button::DPadUp)
                    || holding_on(pad, self.buttons.up)
                    || pad.value(Axis::DPadY) > 0.5;
                down |= holding_on(pad, Button::DPadDown)
                    || holding_on(pad, self.buttons.down)
                    || pad.value(Axis::DPadY) < -0.5;
                left |= holding_on(pad, Button::DPadLeft)
                    || holding_on(pad, self.buttons.left)
                    || pad.value(Axis::DPadX) < -0.5;
                right |= holding_on(pad, Button::DPadRight)
                    || holding_on(pad, self.buttons.right)
                    || pad.value(Axis::DPadX) > 0.5;

                let (lx, ly) = (
                    pad.value(Axis::LeftStickX).clamp(-1.0, 1.0),
                    pad.value(Axis::LeftStickY).clamp(-1.0, 1.0),
                );
                if lx.hypot(ly) > stick.0.hypot(stick.1) {
                    stick = (lx, ly);
                }
            }
        }
        crate::pad_nav::stick_and_dpad_to_dirs((up, down, left, right), stick)
    }

    /// Records any currently held controller buttons so they are suppressed from gameplay
    /// until released (prevents menu-closing A/B/Select presses from leaking into the game).
    pub fn suppress_held_until_released(&mut self) {
        let mut held = Vec::new();
        for (_, bound) in self.buttons.map() {
            if bound != Button::Unknown && self.holding(bound) && !held.contains(&bound) {
                held.push(bound);
            }
        }
        for extra in [Button::Select, Button::Mode, Button::LeftThumb, self.buttons.sprint] {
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
        let hid = self.active_hid_gamepad();
        let mut best = (0.0f32, 0.0f32);
        let mut best_mag = deadzone;
        if let Some(h) = &hid {
            let (x, y) = (h.left_stick.0.clamp(-1.0, 1.0), h.left_stick.1.clamp(-1.0, 1.0));
            let mag = x.hypot(y);
            if mag > best_mag {
                best = (x, y);
                best_mag = mag;
            }
        }
        if let Some(gilrs) = &self.gilrs {
            for (_, pad) in gilrs.gamepads() {
                if !Self::is_usable_gilrs_pad(pad, hid.as_ref()) {
                    continue;
                }
                let (x, y) = (
                    pad.value(Axis::LeftStickX).clamp(-1.0, 1.0),
                    pad.value(Axis::LeftStickY).clamp(-1.0, 1.0),
                );
                let mag = x.hypot(y);
                if mag > best_mag {
                    best = (x, y);
                    best_mag = mag;
                }
            }
        }
        best
    }

    /// raw right-stick axes `(x, y)` (up positive) from the controller with largest deflection.
    pub fn right_stick(&self, deadzone: f32) -> (f32, f32) {
        let hid = self.active_hid_gamepad();
        let mut best = (0.0f32, 0.0f32);
        let mut best_mag = deadzone;
        if let Some(h) = &hid {
            let (x, y) = (h.right_stick.0.clamp(-1.0, 1.0), h.right_stick.1.clamp(-1.0, 1.0));
            let mag = x.hypot(y);
            if mag > best_mag {
                best = (x, y);
                best_mag = mag;
            }
        }
        if let Some(gilrs) = &self.gilrs {
            for (_, pad) in gilrs.gamepads() {
                if !Self::is_usable_gilrs_pad(pad, hid.as_ref()) {
                    continue;
                }
                let (x, y) = (
                    pad.value(Axis::RightStickX).clamp(-1.0, 1.0),
                    pad.value(Axis::RightStickY).clamp(-1.0, 1.0),
                );
                let mag = x.hypot(y);
                if mag > best_mag {
                    best = (x, y);
                    best_mag = mag;
                }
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
        let gyro_delta = self.gyro.as_ref().map(|g| g.take_delta()).unwrap_or_default();
        let dz = aim.deadzone.clamp(0.03, 0.30);
        let left_stick = self.left_stick(dz);
        let right_stick = self.right_stick(dz);
        self.take_kiu_aim_contribution_with(said, aim, input, left_stick, right_stick, gyro_delta)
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
                let (dx, dy, mark) = if is_air {
                    (
                        gyro_yaw_rate * sign_x * AIR_GYRO_PX_PER_TURN_RATE * gyro_mult,
                        gyro_pitch_rate * sign_y * AIR_GYRO_PX_PER_TURN_RATE * gyro_mult,
                        MOUSE_AIM,
                    )
                } else {
                    (
                        gyro_yaw_rate * sign_x * LAND_GYRO_X_PX_PER_TURN_RATE * gyro_mult,
                        gyro_pitch_rate * sign_y * LAND_GYRO_Y_PX_PER_TURN_RATE * gyro_mult,
                        MOUSE_LOOK,
                    )
                };
                return Some(AimContribution { mark, dx, dy });
            }
            return None;
        }

        let sprint_owns = self.game == kiu_common::GAME_ON_FOOT
            && aim.sprint_mode.is_dedicated()
            && self.buttons.sprint != Button::Unknown;
        let sprint_btn = self.buttons.sprint;
        let r_now = !(sprint_owns && sprint_btn == self.buttons.r) && self.holding_gameplay(self.buttons.r);
        let l3_now = !(sprint_owns && sprint_btn == Button::LeftThumb) && self.holding_gameplay(Button::LeftThumb);
        let y_now = !(sprint_owns && sprint_btn == self.buttons.y) && self.holding_gameplay(self.buttons.y);
        input.buttons.remove(PadState::R | PadState::Y);
        if r_now && !self.recenter_held {
            self.recenter_pending = true;
        }
        if l3_now && !self.center_held {
            self.center_pending = true;
        }
        if y_now && !self.reticle_center_held {
            self.reticle_center_pending = true;
        }
        if r_now || l3_now || y_now {
            self.recenter_grace = RECENTER_GRACE_FRAMES;
        } else {
            self.recenter_grace = self.recenter_grace.saturating_sub(1);
        }
        self.recenter_held = r_now;
        self.center_held = l3_now;
        self.reticle_center_held = y_now;

        // Match Switch UprisingNX: both bumpers (L) and triggers (ZL / ZR) fire in battle.
        if input.buttons.intersects(PadState::ZL | PadState::ZR) {
            input.buttons.remove(PadState::ZL | PadState::ZR);
            input.buttons.insert(PadState::L);
        }

        // Vehicle Special Action (A) and Dismount (B) HUD touch pulses.
        if self.game == kiu_common::GAME_VEHICLE {
            let a_now = self.holding_gameplay(self.buttons.a);
            let b_now = self.holding_gameplay(self.buttons.b);
            input.buttons.remove(PadState::A | PadState::B);
            if a_now && !self.vehicle_a_held {
                self.vehicle_tap = Some((VEHICLE_SPECIAL_TOUCH, VEHICLE_TAP_FRAMES));
            } else if b_now && !self.vehicle_b_held {
                self.vehicle_tap = Some((VEHICLE_DISMOUNT_TOUCH, VEHICLE_TAP_FRAMES));
            }
            self.vehicle_a_held = a_now;
            self.vehicle_b_held = b_now;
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
        // Pause gyro while holding R/Y/L3 (+ brief settle grace) for comfortable hand ratcheting.
        let use_gyro = aim.gyro && self.recenter_grace == 0;
        let gyro_yaw_rate = if use_gyro { gyro_delta.yaw_right_turns * 60.0 } else { 0.0 };
        let gyro_pitch_rate = if use_gyro { gyro_delta.pitch_up_turns * 60.0 } else { 0.0 };
        let (dx, dy, mark) = if is_air {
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
            (dx, dy, mark)
        } else {
            let dx = cx * sign_x * LAND_X_PX_PER_FRAME * land_mult
                + gyro_yaw_rate * sign_x * LAND_GYRO_X_PX_PER_TURN_RATE * gyro_mult;
            let dy = cy * sign_y * LAND_Y_PX_PER_FRAME * land_mult
                + gyro_pitch_rate * sign_y * LAND_GYRO_Y_PX_PER_TURN_RATE * gyro_mult;
            let mark = if std::mem::take(&mut self.recenter_pending) {
                MOUSE_LOOK_RECENTER
            } else if std::mem::take(&mut self.center_pending) {
                MOUSE_LOOK_CENTER
            } else if std::mem::take(&mut self.reticle_center_pending) {
                MOUSE_RETICLE_CENTER
            } else if self.recenter_held {
                MOUSE_LOOK_HOLD
            } else {
                MOUSE_LOOK
            };
            (dx, dy, mark)
        };

        Some(AimContribution { mark, dx, dy })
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
        self.apply_filtered(state, false, false)
    }

    /// Applies controller buttons and sticks to `state`, optionally suppressing the physical
    /// `Button::Select` (Minus / View / Share) button when it is reserved for the KIU menu,
    /// and optionally suppressing `buttons.sprint` when dedicated Sprint / Dodge mode is active
    /// on foot so rebinding Sprint to LB / RB / B does not simultaneously fire or cancel.
    pub fn apply_filtered(
        &self,
        mut state: InputState,
        suppress_select_button: bool,
        suppress_sprint_button: bool,
    ) -> InputState {
        let dz = self.deadzone.max(0.05);
        let hid = self.active_hid_gamepad();
        let mut best_l = (state.circle_x, state.circle_y);
        let mut best_l_mag = best_l.0.hypot(best_l.1).max(dz);
        let mut best_r = (state.c_stick_x, state.c_stick_y);
        let mut best_r_mag = best_r.0.hypot(best_r.1).max(dz);
        if let Some(h) = &hid {
            for (button, bound) in self.buttons.map() {
                if suppress_select_button && bound == Button::Select {
                    continue;
                }
                if suppress_sprint_button
                    && self.buttons.sprint != Button::Unknown
                    && bound == self.buttons.sprint
                {
                    continue;
                }
                if self.suppress_until_released.contains(&bound) {
                    continue;
                }
                if h.buttons.contains(bound) {
                    state.buttons.set(button, true);
                }
            }
            let (lx, ly) = (h.left_stick.0.clamp(-1.0, 1.0), h.left_stick.1.clamp(-1.0, 1.0));
            let l_mag = lx.hypot(ly);
            if l_mag > best_l_mag {
                best_l = (lx, ly);
                best_l_mag = l_mag;
            }
            let (rx, ry) = (h.right_stick.0.clamp(-1.0, 1.0), h.right_stick.1.clamp(-1.0, 1.0));
            let r_mag = rx.hypot(ry);
            if r_mag > best_r_mag {
                best_r = (rx, ry);
                best_r_mag = r_mag;
            }
        }
        if let Some(gilrs) = &self.gilrs {
            for (_, pad) in gilrs.gamepads() {
                if !Self::is_usable_gilrs_pad(pad, hid.as_ref()) {
                    continue;
                }
                for (button, bound) in self.buttons.map() {
                    if suppress_select_button && bound == Button::Select {
                        continue;
                    }
                    if suppress_sprint_button
                        && self.buttons.sprint != Button::Unknown
                        && bound == self.buttons.sprint
                    {
                        continue;
                    }
                    if self.suppress_until_released.contains(&bound) {
                        continue;
                    }
                    if holding_on(pad, bound) {
                        state.buttons.set(button, true);
                    }
                }
                // the d-pad of some controllers is a pair of axes; respect suppression & bindings
                let dpad = [
                    (PadState::RIGHT, Button::DPadRight, pad.value(Axis::DPadX) > 0.5),
                    (PadState::LEFT, Button::DPadLeft, pad.value(Axis::DPadX) < -0.5),
                    (PadState::UP, Button::DPadUp, pad.value(Axis::DPadY) > 0.5),
                    (PadState::DOWN, Button::DPadDown, pad.value(Axis::DPadY) < -0.5),
                ];
                for (button, dpad_btn, held) in dpad {
                    if held && !self.suppress_until_released.contains(&dpad_btn) {
                        state.buttons.set(button, true);
                    }
                }
                // the left stick is the circle pad and the right one the
                // C-stick, up positive as the console has it
                let (x, y) = (
                    pad.value(Axis::LeftStickX).clamp(-1.0, 1.0),
                    pad.value(Axis::LeftStickY).clamp(-1.0, 1.0),
                );
                let l_mag = x.hypot(y);
                if l_mag > best_l_mag {
                    best_l = (x, y);
                    best_l_mag = l_mag;
                }
                let (x, y) = (
                    pad.value(Axis::RightStickX).clamp(-1.0, 1.0),
                    pad.value(Axis::RightStickY).clamp(-1.0, 1.0),
                );
                let r_mag = x.hypot(y);
                if r_mag > best_r_mag {
                    best_r = (x, y);
                    best_r_mag = r_mag;
                }
            }
        }
        state.circle_x = best_l.0;
        state.circle_y = best_l.1;
        state.c_stick_x = best_r.0;
        state.c_stick_y = best_r.1;
        state
    }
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
    fn split_nintendo_hid_shadow_never_blocks_companion_half_or_nunchuk() {
        let jc_r = HidGamepadState { vid: 0x057E, pid: 0x2007, name: "Joy-Con (R)".into(), ..Default::default() };
        assert!(matches_hid_shadow(Some(0x057E), Some(0x2007), "Joy-Con (R)", Some(&jc_r)));
        assert!(!matches_hid_shadow(Some(0x057E), Some(0x2006), "Joy-Con (L)", Some(&jc_r)));
        assert!(!matches_hid_shadow(None, None, "Joy-Con (L)", Some(&jc_r)));
        assert!(!matches_hid_shadow(None, None, "Steam Virtual Gamepad", Some(&jc_r)));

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
        let kb_contrib = kb.take_aim_contribution(false);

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
        let kb_air = kb.take_aim_contribution(false);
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

        let mut input = pads.apply_filtered(InputState::default(), false, false);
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
}
