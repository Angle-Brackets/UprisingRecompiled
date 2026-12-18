//! Default desktop SDL3 gamepad and IMU backend (`Settings::use_sdl_controller`).
//!
//! Initializes **only** `SDL_INIT_GAMEPAD` (never `SDL_INIT_VIDEO` or `SDL_INIT_AUDIO`)
//! with `SDL_HINT_NO_SIGNAL_HANDLERS = "1"` so `winit` retains exclusive ownership of
//! windows, OS event loops, and process signal handlers.

use std::ffi::{c_char, CStr};
#[cfg(any(target_os = "macos", test))]
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
#[cfg(any(target_os = "macos", test))]
use std::sync::{mpsc, Arc, Mutex};
#[cfg(target_os = "macos")]
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gilrs::Button;
use sdl3_sys::error::SDL_GetError;
use sdl3_sys::events::{
    SDL_Event, SDL_PollEvent, SDL_EVENT_GAMEPAD_ADDED, SDL_EVENT_GAMEPAD_REMOVED,
    SDL_EVENT_GAMEPAD_SENSOR_UPDATE,
};
use sdl3_sys::gamepad::{
    SDL_CloseGamepad, SDL_Gamepad, SDL_GamepadButton, SDL_GamepadConnected,
    SDL_GamepadHasSensor, SDL_GamepadType, SDL_GetGamepadAxis, SDL_GetGamepadButton,
    SDL_GetGamepadGUIDForID, SDL_GetGamepadName, SDL_GetGamepadProduct, SDL_GetGamepadSensorData,
    SDL_GetGamepadSteamHandle, SDL_GetGamepadType, SDL_GetGamepadVendor, SDL_GetGamepads,
    SDL_OpenGamepad, SDL_SetGamepadSensorEnabled,
    SDL_UpdateGamepads, SDL_GAMEPAD_AXIS_LEFTX, SDL_GAMEPAD_AXIS_LEFTY,
    SDL_GAMEPAD_AXIS_LEFT_TRIGGER, SDL_GAMEPAD_AXIS_RIGHTX, SDL_GAMEPAD_AXIS_RIGHTY,
    SDL_GAMEPAD_AXIS_RIGHT_TRIGGER, SDL_GAMEPAD_BUTTON_BACK, SDL_GAMEPAD_BUTTON_DPAD_DOWN,
    SDL_GAMEPAD_BUTTON_DPAD_LEFT, SDL_GAMEPAD_BUTTON_DPAD_RIGHT, SDL_GAMEPAD_BUTTON_DPAD_UP,
    SDL_GAMEPAD_BUTTON_EAST, SDL_GAMEPAD_BUTTON_GUIDE, SDL_GAMEPAD_BUTTON_LEFT_SHOULDER,
    SDL_GAMEPAD_BUTTON_LEFT_STICK, SDL_GAMEPAD_BUTTON_NORTH, SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER,
    SDL_GAMEPAD_BUTTON_RIGHT_STICK, SDL_GAMEPAD_BUTTON_SOUTH, SDL_GAMEPAD_BUTTON_START,
    SDL_GAMEPAD_BUTTON_WEST,
};
use sdl3_sys::hints::{
    SDL_SetHint, SDL_HINT_JOYSTICK_ALLOW_BACKGROUND_EVENTS, SDL_HINT_JOYSTICK_ENHANCED_REPORTS,
    SDL_HINT_JOYSTICK_HIDAPI, SDL_HINT_JOYSTICK_HIDAPI_8BITDO,
    SDL_HINT_JOYSTICK_HIDAPI_COMBINE_JOY_CONS, SDL_HINT_JOYSTICK_HIDAPI_GAMECUBE,
    SDL_HINT_JOYSTICK_HIDAPI_JOY_CONS, SDL_HINT_JOYSTICK_HIDAPI_PS4, SDL_HINT_JOYSTICK_HIDAPI_PS5,
    SDL_HINT_JOYSTICK_HIDAPI_STEAM, SDL_HINT_JOYSTICK_HIDAPI_STEAMDECK,
    SDL_HINT_JOYSTICK_HIDAPI_SWITCH, SDL_HINT_JOYSTICK_HIDAPI_SWITCH2,
    SDL_HINT_JOYSTICK_HIDAPI_WII, SDL_HINT_JOYSTICK_HIDAPI_XBOX, SDL_HINT_NO_SIGNAL_HANDLERS,
};
use sdl3_sys::init::{SDL_InitSubSystem, SDL_QuitSubSystem, SDL_INIT_GAMEPAD};
use sdl3_sys::joystick::{SDL_GetJoystickGUIDInfo, SDL_JoystickID};
use sdl3_sys::sensor::{SDL_SENSOR_ACCEL, SDL_SENSOR_GYRO, SDL_STANDARD_GRAVITY};
use sdl3_sys::stdinc::SDL_free;

use crate::gamepad::{detect_button_style, norm_i16_axis};
use crate::gyro::{GyroDelta, GyroProcessor, HidButtons};
use crate::settings::{ButtonLabels, GyroSpace};

const TRIGGER_THRESHOLD: f32 = 0.40;
const RAD_TO_DEG: f32 = 180.0 / std::f32::consts::PI;
#[cfg(test)]
const ROLL_BLEND: f32 = 0.35;
const RESCAN_INTERVAL: Duration = Duration::from_millis(500);
const GYRO_ACTIVE_TIMEOUT: Duration = Duration::from_millis(500);

/// The Steam Virtual Gamepad's own IDs on Linux and Windows (`USB_VENDOR_VALVE` /
/// `USB_PRODUCT_STEAM_VIRTUAL_GAMEPAD` in SDL). With Steam's `SteamVirtualGamepadInfo` file SDL
/// reports the real controller's name and IDs for it instead, but the GUID keeps these.
const STEAM_VIRTUAL_VID: u16 = 0x28DE;
const STEAM_VIRTUAL_PID: u16 = 0x11FF;

/// Whether a pad is a Steam Input virtual gamepad, from the IDs in its GUID and its Steam handle.
///
/// A game Steam launches gets `SDL_GAMECONTROLLER_IGNORE_DEVICES` listing the controllers Steam
/// Input drives and `SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD=1`, so SDL shows only the
/// virtual pads: Steam's remapped buttons and sticks, but no motion sensors.
fn is_steam_virtual_gamepad(guid_vid: u16, guid_pid: u16, steam_handle: u64) -> bool {
    steam_handle != 0 || (guid_vid == STEAM_VIRTUAL_VID && guid_pid == STEAM_VIRTUAL_PID)
}

const SDL_BUTTON_MAP: [(SDL_GamepadButton, Button); 15] = [
    (SDL_GAMEPAD_BUTTON_SOUTH, Button::South),
    (SDL_GAMEPAD_BUTTON_EAST, Button::East),
    (SDL_GAMEPAD_BUTTON_WEST, Button::West),
    (SDL_GAMEPAD_BUTTON_NORTH, Button::North),
    (SDL_GAMEPAD_BUTTON_BACK, Button::Select),
    (SDL_GAMEPAD_BUTTON_GUIDE, Button::Mode),
    (SDL_GAMEPAD_BUTTON_START, Button::Start),
    (SDL_GAMEPAD_BUTTON_LEFT_STICK, Button::LeftThumb),
    (SDL_GAMEPAD_BUTTON_RIGHT_STICK, Button::RightThumb),
    (SDL_GAMEPAD_BUTTON_LEFT_SHOULDER, Button::LeftTrigger),
    (SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER, Button::RightTrigger),
    (SDL_GAMEPAD_BUTTON_DPAD_UP, Button::DPadUp),
    (SDL_GAMEPAD_BUTTON_DPAD_DOWN, Button::DPadDown),
    (SDL_GAMEPAD_BUTTON_DPAD_LEFT, Button::DPadLeft),
    (SDL_GAMEPAD_BUTTON_DPAD_RIGHT, Button::DPadRight),
];

struct SdlPadEntry {
    id: SDL_JoystickID,
    ptr: *mut SDL_Gamepad,
    name: String,
    style: ButtonLabels,
    has_gyro: bool,
    has_accel: bool,
    steam_virtual: bool,
    sensor_enabled: bool,
    accel_enabled: bool,
    processor: GyroProcessor,
    last_sensor_ts_ns: Option<u64>,
    last_wall_ts: Option<Instant>,
    saw_sensor_event: bool,
    saw_accel_event: bool,
}

impl Drop for SdlPadEntry {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was returned by `SDL_OpenGamepad` and is closed once on drop.
            unsafe { SDL_CloseGamepad(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

/// Polled summary returned by `SdlGamepadBackend::poll`.
#[derive(Debug, Clone, Default)]
pub struct SdlPollState {
    pub buttons: HidButtons,
    pub left_stick: (f32, f32),
    pub right_stick: (f32, f32),
    pub connected: Vec<String>,
    pub detected_style: ButtonLabels,
    pub active_gyro_device: Option<String>,
    /// some open pad has a gyro SDL can read.
    pub has_gyro: bool,
    /// some open pad is a Steam Input virtual gamepad (the game was launched by Steam).
    pub steam_virtual: bool,
}

/// Synchronous SDL3 gamepad + IMU driver state (owned on the calling thread on Linux/Windows,
/// and exclusively on the dedicated `zakuro-sdl-pad` worker thread on macOS).
struct SdlGamepadInner {
    pads: Vec<SdlPadEntry>,
    last_rescan: Instant,
    pending_yaw_turns: f32,
    pending_pitch_turns: f32,
    active_gyro_name: Option<String>,
    last_gyro_at: Option<Instant>,
}

impl SdlGamepadInner {
    /// Initializes SDL3's gamepad subsystem with HIDAPI drivers enabled and no video/audio hooks.
    fn new() -> Option<Self> {
        let allow_bg = if crate::updater::is_managed_by_recomplauncher() {
            c"0".as_ptr()
        } else {
            c"1".as_ptr()
        };
        let hints: [(*const c_char, *const c_char); 16] = [
            (SDL_HINT_NO_SIGNAL_HANDLERS, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_ALLOW_BACKGROUND_EVENTS, allow_bg),
            (SDL_HINT_JOYSTICK_ENHANCED_REPORTS, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_PS4, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_PS5, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_SWITCH, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_SWITCH2, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_JOY_CONS, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_COMBINE_JOY_CONS, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_GAMECUBE, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_8BITDO, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_STEAM, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_STEAMDECK, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_WII, c"1".as_ptr()),
            (SDL_HINT_JOYSTICK_HIDAPI_XBOX, c"1".as_ptr()),
        ];
        // SAFETY: All hint keys and values are static NUL-terminated C string literals.
        unsafe {
            for (key, val) in hints {
                SDL_SetHint(key, val);
            }
            if !SDL_InitSubSystem(SDL_INIT_GAMEPAD) {
                let err = CStr::from_ptr(SDL_GetError()).to_string_lossy();
                log::warn!("sdl_pad: SDL_InitSubSystem(GAMEPAD) failed: {err}");
                return None;
            }
        }
        log::info!("sdl_pad: initialized SDL3 Gamepad + HIDAPI layer (Switch / Switch 2 USB enabled)");
        let mut backend = Self {
            pads: Vec::new(),
            last_rescan: Instant::now() - RESCAN_INTERVAL,
            pending_yaw_turns: 0.0,
            pending_pitch_turns: 0.0,
            active_gyro_name: None,
            last_gyro_at: None,
        };
        backend.refresh_pad_list();
        Some(backend)
    }

    /// Pumps SDL3 gamepad/sensor events and samples buttons, triggers, sticks, and IMU deltas.
    pub fn poll(&mut self, gyro_enabled: bool, gyro_space: GyroSpace) -> SdlPollState {
        // SAFETY: SDL gamepad subsystem stays initialized for the lifetime of `self`.
        unsafe { SDL_UpdateGamepads() };

        self.sync_sensor_enable(gyro_enabled);

        let now = Instant::now();
        let mut ev = unsafe { std::mem::zeroed::<SDL_Event>() };
        // SAFETY: `ev` points to initialized stack storage for `SDL_PollEvent`.
        while unsafe { SDL_PollEvent(&mut ev) } {
            let kind = ev.event_type();
            if kind == SDL_EVENT_GAMEPAD_ADDED {
                // SAFETY: `gdevice` is the active union member for `SDL_EVENT_GAMEPAD_ADDED`.
                let id = unsafe { ev.gdevice.which };
                self.open_id(id, gyro_enabled);
            } else if kind == SDL_EVENT_GAMEPAD_REMOVED {
                // SAFETY: `gdevice` is the active union member for `SDL_EVENT_GAMEPAD_REMOVED`.
                let id = unsafe { ev.gdevice.which };
                self.close_id(id);
            } else if kind == SDL_EVENT_GAMEPAD_SENSOR_UPDATE {
                // SAFETY: `gsensor` is the active union member for `SDL_EVENT_GAMEPAD_SENSOR_UPDATE`.
                let gsensor = unsafe { ev.gsensor };
                if gsensor.sensor == SDL_SENSOR_ACCEL.0 {
                    self.handle_accel_sample(gsensor.which, gsensor.data, gsensor.sensor_timestamp);
                } else if gsensor.sensor == SDL_SENSOR_GYRO.0 {
                    self.handle_sensor_sample(
                        gsensor.which,
                        gsensor.data,
                        gsensor.sensor_timestamp,
                        now,
                        gyro_enabled,
                        gyro_space,
                    );
                }
            }
        }

        // Drop disconnected controllers before polling live snapshots.
        self.pads.retain(|pad| {
            // SAFETY: `pad.ptr` is open for each entry in `self.pads`.
            let alive = unsafe { SDL_GamepadConnected(pad.ptr) };
            if !alive {
                log::info!("sdl_pad: disconnected {}", pad.name);
            }
            alive
        });

        // Periodic fallback scan catches virtual/OS pads attached without an ADDED event.
        if self.pads.is_empty() && self.last_rescan.elapsed() >= RESCAN_INTERVAL {
            self.refresh_pad_list();
            self.sync_sensor_enable(gyro_enabled);
        }

        // Fallback sensor read when a backend enables SDL sensors without queued events.
        for idx in 0..self.pads.len() {
            if self.pads[idx].has_accel
                && self.pads[idx].accel_enabled
                && !self.pads[idx].saw_accel_event
            {
                let mut data = [0.0f32; 3];
                let ok = unsafe {
                    SDL_GetGamepadSensorData(
                        self.pads[idx].ptr,
                        SDL_SENSOR_ACCEL,
                        data.as_mut_ptr(),
                        3,
                    )
                };
                if ok && data.iter().any(|&v| v.is_finite() && v.abs() > 1e-4) {
                    let id = self.pads[idx].id;
                    self.handle_accel_sample(id, data, 0);
                }
            }
            if self.pads[idx].has_gyro
                && self.pads[idx].sensor_enabled
                && !self.pads[idx].saw_sensor_event
            {
                let mut data = [0.0f32; 3];
                // SAFETY: `data` has length 3 for `SDL_GetGamepadSensorData`.
                let ok = unsafe {
                    SDL_GetGamepadSensorData(
                        self.pads[idx].ptr,
                        SDL_SENSOR_GYRO,
                        data.as_mut_ptr(),
                        3,
                    )
                };
                if ok && data.iter().any(|&v| v.is_finite() && v.abs() > 1e-6) {
                    let id = self.pads[idx].id;
                    self.handle_sensor_sample(id, data, 0, now, gyro_enabled, gyro_space);
                }
            }
        }

        if !gyro_enabled {
            self.pending_yaw_turns = 0.0;
            self.pending_pitch_turns = 0.0;
        }

        self.collect_state(now, gyro_enabled)
    }

    pub fn recalibrate_gyro(&mut self) {
        self.pending_yaw_turns = 0.0;
        self.pending_pitch_turns = 0.0;
        for pad in &mut self.pads {
            pad.processor.reset();
            pad.last_sensor_ts_ns = None;
            pad.last_wall_ts = None;
        }
    }

    pub fn take_gyro_delta(&mut self) -> GyroDelta {
        let delta = GyroDelta {
            yaw_right_turns: self.pending_yaw_turns,
            pitch_up_turns: self.pending_pitch_turns,
        };
        self.pending_yaw_turns = 0.0;
        self.pending_pitch_turns = 0.0;
        delta
    }

    fn refresh_pad_list(&mut self) {
        self.last_rescan = Instant::now();
        let mut count: core::ffi::c_int = 0;
        // SAFETY: `SDL_GetGamepads` returns an SDL-allocated array freed with `SDL_free`.
        let ids = unsafe { SDL_GetGamepads(&mut count) };
        if ids.is_null() {
            return;
        }
        let slice = unsafe { std::slice::from_raw_parts(ids, count.max(0) as usize) };
        for &id in slice {
            if id != 0 {
                self.open_id(id, false);
            }
        }
        // SAFETY: `ids` was returned non-null by `SDL_GetGamepads`.
        unsafe { SDL_free(ids.cast()) };
    }

    fn open_id(&mut self, id: SDL_JoystickID, gyro_enabled: bool) {
        if self.pads.iter().any(|p| p.id == id) {
            return;
        }
        // SAFETY: `SDL_OpenGamepad` returns null on invalid/removed IDs.
        let ptr = unsafe { SDL_OpenGamepad(id) };
        if ptr.is_null() {
            return;
        }
        // SAFETY: `ptr` is valid; `SDL_GetGamepadName` returns a borrowed static/internal pointer.
        let name = unsafe {
            let raw = SDL_GetGamepadName(ptr);
            if raw.is_null() {
                format!("SDL Gamepad #{}", id.0)
            } else {
                CStr::from_ptr(raw).to_string_lossy().into_owned()
            }
        };
        let sdl_type = unsafe { SDL_GetGamepadType(ptr) };
        let vid = unsafe { SDL_GetGamepadVendor(ptr) };
        let pid = unsafe { SDL_GetGamepadProduct(ptr) };
        let style = sdl_type_to_button_labels(sdl_type, &name);
        let has_gyro = unsafe { SDL_GamepadHasSensor(ptr, SDL_SENSOR_GYRO) };
        let has_accel = unsafe { SDL_GamepadHasSensor(ptr, SDL_SENSOR_ACCEL) };
        let steam_virtual = {
            let (mut guid_vid, mut guid_pid) = (0u16, 0u16);
            // SAFETY: `id` is a live instance and the out-pointers are valid stack slots (or null).
            let handle = unsafe {
                SDL_GetJoystickGUIDInfo(
                    SDL_GetGamepadGUIDForID(id),
                    &mut guid_vid,
                    &mut guid_pid,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                SDL_GetGamepadSteamHandle(ptr)
            };
            is_steam_virtual_gamepad(guid_vid, guid_pid, handle)
        };
        let mut sensor_enabled = false;
        let mut accel_enabled = false;
        if has_gyro && gyro_enabled {
            sensor_enabled = unsafe { SDL_SetGamepadSensorEnabled(ptr, SDL_SENSOR_GYRO, true) };
        }
        if has_accel && gyro_enabled {
            accel_enabled = unsafe { SDL_SetGamepadSensorEnabled(ptr, SDL_SENSOR_ACCEL, true) };
        }
        log::info!(
            "sdl_pad: opened '{name}' ({vid:04x}:{pid:04x}, id={}, type={}, style={style:?}, gyro={has_gyro}, accel={has_accel}{})",
            id.0,
            sdl_type.0,
            if steam_virtual { ", Steam Input virtual gamepad" } else { "" }
        );
        self.pads.push(SdlPadEntry {
            id,
            ptr,
            name,
            style,
            has_gyro,
            has_accel,
            steam_virtual,
            sensor_enabled,
            accel_enabled,
            processor: GyroProcessor::new(),
            last_sensor_ts_ns: None,
            last_wall_ts: None,
            saw_sensor_event: false,
            saw_accel_event: false,
        });
    }

    fn close_id(&mut self, id: SDL_JoystickID) {
        if let Some(pos) = self.pads.iter().position(|p| p.id == id) {
            let removed = self.pads.remove(pos);
            log::info!("sdl_pad: closed '{}'", removed.name);
            if self.active_gyro_name.as_deref() == Some(removed.name.as_str()) {
                self.active_gyro_name = None;
                self.last_gyro_at = None;
            }
        }
    }

    fn sync_sensor_enable(&mut self, gyro_enabled: bool) {
        for pad in &mut self.pads {
            if pad.has_gyro && pad.sensor_enabled != gyro_enabled {
                // SAFETY: `pad.ptr` is open.
                let ok = unsafe { SDL_SetGamepadSensorEnabled(pad.ptr, SDL_SENSOR_GYRO, gyro_enabled) };
                pad.sensor_enabled = if gyro_enabled { ok } else { false };
                pad.processor.reset();
                pad.last_sensor_ts_ns = None;
                pad.last_wall_ts = None;
            }
            if pad.has_accel && pad.accel_enabled != gyro_enabled {
                // SAFETY: `pad.ptr` is open.
                let ok = unsafe { SDL_SetGamepadSensorEnabled(pad.ptr, SDL_SENSOR_ACCEL, gyro_enabled) };
                pad.accel_enabled = if gyro_enabled { ok } else { false };
            }
        }
    }

    fn handle_accel_sample(&mut self, which: SDL_JoystickID, data: [f32; 3], sensor_ts_ns: u64) {
        let Some(pad) = self.pads.iter_mut().find(|p| p.id == which) else {
            return;
        };
        if sensor_ts_ns > 0 {
            pad.saw_accel_event = true;
        }
        let inv_g = 1.0 / SDL_STANDARD_GRAVITY;
        pad.processor.update_accel([data[0] * inv_g, data[1] * inv_g, data[2] * inv_g]);
    }

    fn handle_sensor_sample(
        &mut self,
        which: SDL_JoystickID,
        data: [f32; 3],
        sensor_ts_ns: u64,
        now: Instant,
        gyro_enabled: bool,
        gyro_space: GyroSpace,
    ) {
        let Some(pad) = self.pads.iter_mut().find(|p| p.id == which) else {
            return;
        };
        if sensor_ts_ns > 0 {
            pad.saw_sensor_event = true;
        }
        let dt = compute_sample_dt(
            &mut pad.last_sensor_ts_ns,
            &mut pad.last_wall_ts,
            sensor_ts_ns,
            now,
        );
        if !gyro_enabled {
            return;
        }
        let omega_dps = [data[0] * RAD_TO_DEG, data[1] * RAD_TO_DEG, data[2] * RAD_TO_DEG];
        let (yaw_tps, pitch_tps) = pad.processor.process_gyro(omega_dps, dt, gyro_space);
        self.pending_yaw_turns = (self.pending_yaw_turns + yaw_tps * dt).clamp(-1.0, 1.0);
        self.pending_pitch_turns = (self.pending_pitch_turns + pitch_tps * dt).clamp(-1.0, 1.0);
        self.active_gyro_name = Some(pad.name.clone());
        self.last_gyro_at = Some(now);
    }

    fn collect_state(&self, now: Instant, gyro_enabled: bool) -> SdlPollState {
        let mut out = SdlPollState::default();
        let mut best_l_mag = 0.0f32;
        let mut best_r_mag = 0.0f32;
        let mut picked_style: Option<ButtonLabels> = None;

        for pad in &self.pads {
            out.connected.push(pad.name.clone());
            out.has_gyro |= pad.has_gyro;
            out.steam_virtual |= pad.steam_virtual;
            let (btns, left, right) = read_sdl_pad_state(pad.ptr);
            out.buttons.0 |= btns.0;

            let l_mag = left.0.hypot(left.1);
            if l_mag > best_l_mag {
                best_l_mag = l_mag;
                out.left_stick = left;
            }
            let r_mag = right.0.hypot(right.1);
            if r_mag > best_r_mag {
                best_r_mag = r_mag;
                out.right_stick = right;
            }
            if picked_style.is_none()
                || (btns.0 != 0 || l_mag >= 0.25 || r_mag >= 0.25)
            {
                picked_style = Some(pad.style);
            }
        }

        out.detected_style = picked_style.unwrap_or(ButtonLabels::Generic);
        if gyro_enabled {
            if let Some(at) = self.last_gyro_at {
                if now.saturating_duration_since(at) <= GYRO_ACTIVE_TIMEOUT {
                    out.active_gyro_device = self.active_gyro_name.clone();
                }
            } else if let Some(pad) = self.pads.iter().find(|p| p.has_gyro && p.sensor_enabled) {
                out.active_gyro_device = Some(pad.name.clone());
            }
        }
        out
    }
}

impl Drop for SdlGamepadInner {
    fn drop(&mut self) {
        self.pads.clear();
        // SAFETY: Matches our `SDL_InitSubSystem(SDL_INIT_GAMEPAD)` call.
        unsafe { SDL_QuitSubSystem(SDL_INIT_GAMEPAD) };
    }
}

/// Shared snapshot & gyro accumulator exchanged between the macOS SDL3 worker thread
/// and the `winit` main thread without ever pumping `CFRunLoopGetMain()`.
#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct SdlWorkerShared {
    state: SdlPollState,
    pending_yaw_turns: f32,
    pending_pitch_turns: f32,
}

#[cfg(any(target_os = "macos", test))]
enum SdlWorkerCmd {
    Enable(mpsc::Sender<bool>),
    Disable(mpsc::Sender<()>),
    Recalibrate,
    #[cfg(test)]
    Shutdown,
}

#[cfg(any(target_os = "macos", test))]
trait SdlDriverOps: Sized {
    fn init() -> Option<Self>;
    fn poll(&mut self, gyro_enabled: bool, gyro_space: GyroSpace) -> SdlPollState;
    fn recalibrate_gyro(&mut self);
    fn take_gyro_delta(&mut self) -> GyroDelta;
}

#[cfg(any(target_os = "macos", test))]
impl SdlDriverOps for SdlGamepadInner {
    fn init() -> Option<Self> {
        SdlGamepadInner::new()
    }
    fn poll(&mut self, gyro_enabled: bool, gyro_space: GyroSpace) -> SdlPollState {
        SdlGamepadInner::poll(self, gyro_enabled, gyro_space)
    }
    fn recalibrate_gyro(&mut self) {
        SdlGamepadInner::recalibrate_gyro(self)
    }
    fn take_gyro_delta(&mut self) -> GyroDelta {
        SdlGamepadInner::take_gyro_delta(self)
    }
}

#[cfg(any(target_os = "macos", test))]
struct SdlWorkerHandle {
    tx: Mutex<mpsc::Sender<SdlWorkerCmd>>,
    gyro_enabled: Arc<AtomicBool>,
    gyro_space: Arc<AtomicU8>,
    shared: Arc<Mutex<SdlWorkerShared>>,
}

#[cfg(any(target_os = "macos", test))]
const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(4);
#[cfg(any(target_os = "macos", test))]
const WORKER_INIT_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(any(target_os = "macos", test))]
const WORKER_STOP_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(any(target_os = "macos", test))]
impl SdlWorkerHandle {
    /// Spawns a persistent worker thread that owns all SDL3 calls (`SDL_InitSubSystem`,
    /// `SDL_UpdateGamepads`, `SDL_PollEvent`, `SDL_hid_enumerate`, `SDL_QuitSubSystem`).
    ///
    /// On macOS, SDL3's vendored `hidapi/mac/hid.c` calls
    /// `CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.001, FALSE)` on the calling thread.
    /// Running SDL3 on the macOS main thread inside `winit`'s `resumed()` / `about_to_wait()`
    /// re-enters AppKit and panics `winit::platform_impl::macos::event_handler`. Keeping all
    /// SDL3 calls on a dedicated thread gives `IOHIDManager` its own private `CFRunLoop` and
    /// sets `SDL_MainThreadID`/`SDL_EventsThreadID` to this thread (since `SDL_INIT_VIDEO`
    /// is never used).
    fn spawn<D: SdlDriverOps + 'static>(name: &str) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<SdlWorkerCmd>();
        let gyro_enabled = Arc::new(AtomicBool::new(false));
        let gyro_space = Arc::new(AtomicU8::new(GyroSpace::default().to_u8()));
        let shared = Arc::new(Mutex::new(SdlWorkerShared::default()));
        let worker_gyro = Arc::clone(&gyro_enabled);
        let worker_space = Arc::clone(&gyro_space);
        let worker_shared = Arc::clone(&shared);

        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let mut active: Option<D> = None;
                let handle_cmd = |cmd: SdlWorkerCmd, active: &mut Option<D>| -> bool {
                    match cmd {
                        SdlWorkerCmd::Enable(reply) => {
                            if active.is_none() {
                                *active = D::init();
                            }
                            let ok = active.is_some();
                            if let Some(drv) = active.as_mut() {
                                let gyro = worker_gyro.load(Ordering::Relaxed);
                                let space = GyroSpace::from_u8(worker_space.load(Ordering::Relaxed));
                                let polled = drv.poll(gyro, space);
                                let _ = drv.take_gyro_delta();
                                if let Ok(mut guard) = worker_shared.lock() {
                                    guard.state = polled;
                                    guard.pending_yaw_turns = 0.0;
                                    guard.pending_pitch_turns = 0.0;
                                }
                            }
                            let _ = reply.send(ok);
                            true
                        }
                        SdlWorkerCmd::Disable(reply) => {
                            *active = None;
                            if let Ok(mut guard) = worker_shared.lock() {
                                *guard = SdlWorkerShared::default();
                            }
                            let _ = reply.send(());
                            true
                        }
                        SdlWorkerCmd::Recalibrate => {
                            if let Some(drv) = active.as_mut() {
                                drv.recalibrate_gyro();
                            }
                            if let Ok(mut guard) = worker_shared.lock() {
                                guard.pending_yaw_turns = 0.0;
                                guard.pending_pitch_turns = 0.0;
                            }
                            true
                        }
                        #[cfg(test)]
                        SdlWorkerCmd::Shutdown => {
                            *active = None;
                            false
                        }
                    }
                };

                loop {
                    if active.is_none() {
                        match rx.recv() {
                            Ok(cmd) => {
                                if !handle_cmd(cmd, &mut active) {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                        continue;
                    }

                    match rx.recv_timeout(WORKER_POLL_INTERVAL) {
                        Ok(cmd) => {
                            if !handle_cmd(cmd, &mut active) {
                                break;
                            }
                            while let Ok(cmd) = rx.try_recv() {
                                if !handle_cmd(cmd, &mut active) {
                                    return;
                                }
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }

                    if let Some(drv) = active.as_mut() {
                        let gyro = worker_gyro.load(Ordering::Relaxed);
                        let space = GyroSpace::from_u8(worker_space.load(Ordering::Relaxed));
                        let polled = drv.poll(gyro, space);
                        let delta = drv.take_gyro_delta();
                        if let Ok(mut guard) = worker_shared.lock() {
                            guard.state = polled;
                            if gyro {
                                guard.pending_yaw_turns =
                                    (guard.pending_yaw_turns + delta.yaw_right_turns).clamp(-1.0, 1.0);
                                guard.pending_pitch_turns =
                                    (guard.pending_pitch_turns + delta.pitch_up_turns).clamp(-1.0, 1.0);
                            } else {
                                guard.pending_yaw_turns = 0.0;
                                guard.pending_pitch_turns = 0.0;
                            }
                        }
                    }
                }
            })
            .ok()?;

        Some(Self {
            tx: Mutex::new(tx),
            gyro_enabled,
            gyro_space,
            shared,
        })
    }

    fn send(&self, cmd: SdlWorkerCmd) -> bool {
        self.tx
            .lock()
            .ok()
            .is_some_and(|tx| tx.send(cmd).is_ok())
    }

    fn enable(&self) -> bool {
        let (reply_tx, reply_rx) = mpsc::channel();
        if !self.send(SdlWorkerCmd::Enable(reply_tx)) {
            return false;
        }
        reply_rx.recv_timeout(WORKER_INIT_TIMEOUT).unwrap_or(false)
    }

    fn disable(&self) {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.send(SdlWorkerCmd::Disable(reply_tx)) {
            let _ = reply_rx.recv_timeout(WORKER_STOP_TIMEOUT);
        }
    }

    fn poll(&self, gyro_enabled: bool, gyro_space: GyroSpace) -> SdlPollState {
        self.gyro_enabled.store(gyro_enabled, Ordering::Relaxed);
        self.gyro_space.store(gyro_space.to_u8(), Ordering::Relaxed);
        if let Ok(mut guard) = self.shared.lock() {
            if !gyro_enabled {
                guard.pending_yaw_turns = 0.0;
                guard.pending_pitch_turns = 0.0;
            }
            guard.state.clone()
        } else {
            SdlPollState::default()
        }
    }

    fn recalibrate_gyro(&self) {
        if let Ok(mut guard) = self.shared.lock() {
            guard.pending_yaw_turns = 0.0;
            guard.pending_pitch_turns = 0.0;
        }
        let _ = self.send(SdlWorkerCmd::Recalibrate);
    }

    fn take_gyro_delta(&self) -> GyroDelta {
        if let Ok(mut guard) = self.shared.lock() {
            let delta = GyroDelta {
                yaw_right_turns: guard.pending_yaw_turns,
                pitch_up_turns: guard.pending_pitch_turns,
            };
            guard.pending_yaw_turns = 0.0;
            guard.pending_pitch_turns = 0.0;
            delta
        } else {
            GyroDelta::default()
        }
    }
}

/// SDL3 gamepad + IMU driver wrapper kept isolated behind `Settings::use_sdl_controller`.
#[cfg(not(target_os = "macos"))]
pub struct SdlGamepadBackend(SdlGamepadInner);

#[cfg(not(target_os = "macos"))]
impl SdlGamepadBackend {
    pub fn new() -> Option<Self> {
        SdlGamepadInner::new().map(Self)
    }

    pub fn poll(&mut self, gyro_enabled: bool, gyro_space: GyroSpace) -> SdlPollState {
        self.0.poll(gyro_enabled, gyro_space)
    }

    pub fn recalibrate_gyro(&mut self) {
        self.0.recalibrate_gyro();
    }

    pub fn take_gyro_delta(&mut self) -> GyroDelta {
        self.0.take_gyro_delta()
    }
}

/// macOS SDL3 gamepad + IMU backend backed by a persistent background thread so SDL3's
/// `IOHIDManager` / `CFRunLoopRunInMode` never re-enters `winit`'s main-thread AppKit handler.
#[cfg(target_os = "macos")]
pub struct SdlGamepadBackend {
    worker: &'static SdlWorkerHandle,
}

#[cfg(target_os = "macos")]
static MACOS_SDL_WORKER: OnceLock<Option<SdlWorkerHandle>> = OnceLock::new();

#[cfg(target_os = "macos")]
impl SdlGamepadBackend {
    pub fn new() -> Option<Self> {
        let worker = MACOS_SDL_WORKER
            .get_or_init(|| SdlWorkerHandle::spawn::<SdlGamepadInner>("zakuro-sdl-pad"))
            .as_ref()?;
        if worker.enable() {
            Some(Self { worker })
        } else {
            None
        }
    }

    pub fn poll(&mut self, gyro_enabled: bool, gyro_space: GyroSpace) -> SdlPollState {
        self.worker.poll(gyro_enabled, gyro_space)
    }

    pub fn recalibrate_gyro(&mut self) {
        self.worker.recalibrate_gyro();
    }

    pub fn take_gyro_delta(&mut self) -> GyroDelta {
        self.worker.take_gyro_delta()
    }
}

#[cfg(target_os = "macos")]
impl Drop for SdlGamepadBackend {
    fn drop(&mut self) {
        self.worker.disable();
    }
}

fn read_sdl_pad_state(ptr: *mut SDL_Gamepad) -> (HidButtons, (f32, f32), (f32, f32)) {
    let mut buttons = HidButtons::default();
    for &(sdl_btn, gilrs_btn) in &SDL_BUTTON_MAP {
        // SAFETY: `ptr` is an open `SDL_Gamepad` handle.
        if unsafe { SDL_GetGamepadButton(ptr, sdl_btn) } {
            buttons.set(gilrs_btn, true);
        }
    }
    let lt = unsafe { SDL_GetGamepadAxis(ptr, SDL_GAMEPAD_AXIS_LEFT_TRIGGER) };
    let rt = unsafe { SDL_GetGamepadAxis(ptr, SDL_GAMEPAD_AXIS_RIGHT_TRIGGER) };
    buttons.set(Button::LeftTrigger2, sdl_trigger_pressed(lt));
    buttons.set(Button::RightTrigger2, sdl_trigger_pressed(rt));

    let lx = unsafe { SDL_GetGamepadAxis(ptr, SDL_GAMEPAD_AXIS_LEFTX) };
    let ly = unsafe { SDL_GetGamepadAxis(ptr, SDL_GAMEPAD_AXIS_LEFTY) };
    let rx = unsafe { SDL_GetGamepadAxis(ptr, SDL_GAMEPAD_AXIS_RIGHTX) };
    let ry = unsafe { SDL_GetGamepadAxis(ptr, SDL_GAMEPAD_AXIS_RIGHTY) };
    (buttons, sdl_stick_xy(lx, ly), sdl_stick_xy(rx, ry))
}

#[inline]
fn compute_sample_dt(
    last_sensor_ts_ns: &mut Option<u64>,
    last_wall_ts: &mut Option<Instant>,
    sensor_ts_ns: u64,
    now: Instant,
) -> f32 {
    if sensor_ts_ns > 0 {
        let dt = last_sensor_ts_ns
            .filter(|&prev| sensor_ts_ns > prev)
            .map(|prev| ((sensor_ts_ns - prev) as f32 * 1e-9).clamp(0.0005, 0.05))
            .unwrap_or(1.0 / 250.0);
        *last_sensor_ts_ns = Some(sensor_ts_ns);
        *last_wall_ts = Some(now);
        return dt;
    }
    let dt = last_wall_ts
        .map(|prev| now.saturating_duration_since(prev).as_secs_f32().clamp(0.0005, 0.05))
        .unwrap_or(1.0 / 250.0);
    *last_wall_ts = Some(now);
    dt
}

/// Converts SDL3 stick axis integers (`+X` right, `+Y` down) into Zakuro `(+x right, +y up)` floats.
#[inline]
pub fn sdl_stick_xy(raw_x: i16, raw_y: i16) -> (f32, f32) {
    (norm_i16_axis(raw_x), -norm_i16_axis(raw_y))
}

/// Returns `true` when SDL3 analog trigger `0..=32767` exceeds `TRIGGER_THRESHOLD`.
#[inline]
pub fn sdl_trigger_pressed(raw: i16) -> bool {
    (raw.max(0) as f32 / 32767.0) >= TRIGGER_THRESHOLD
}

/// Maps `SDL_SENSOR_GYRO` (`[pitch_rad_s, yaw_ccw_rad_s, roll_ccw_rad_s]`) into `(yaw_right_dps, pitch_up_dps)`.
#[cfg(test)]
#[inline]
pub fn sdl_gyro_rad_to_dps(data: [f32; 3]) -> (f32, f32) {
    let pitch_up_dps = data[0] * RAD_TO_DEG;
    let yaw_right_dps = -(data[1] + ROLL_BLEND * data[2]) * RAD_TO_DEG;
    (yaw_right_dps, pitch_up_dps)
}

/// Resolves face-button prompt style from `SDL_GetGamepadType` with controller-name fallback.
pub fn sdl_type_to_button_labels(ty: SDL_GamepadType, name: &str) -> ButtonLabels {
    match ty {
        SDL_GamepadType::PS3 | SDL_GamepadType::PS4 | SDL_GamepadType::PS5 => {
            ButtonLabels::PlayStation
        }
        SDL_GamepadType::NINTENDO_SWITCH_PRO
        | SDL_GamepadType::NINTENDO_SWITCH_JOYCON_LEFT
        | SDL_GamepadType::NINTENDO_SWITCH_JOYCON_RIGHT
        | SDL_GamepadType::NINTENDO_SWITCH_JOYCON_PAIR
        | SDL_GamepadType::GAMECUBE => ButtonLabels::Nintendo,
        SDL_GamepadType::XBOX360 | SDL_GamepadType::XBOXONE => ButtonLabels::Xbox,
        _ => {
            let detected = detect_button_style(name);
            if matches!(detected, ButtonLabels::Generic | ButtonLabels::Auto)
                && ty == SDL_GamepadType::STANDARD
            {
                ButtonLabels::Xbox
            } else {
                detected
            }
        }
    }
}

/// Maps SDL3's standard gamepad button index into `gilrs::Button` (exposed for unit tests).
#[cfg(test)]
fn map_sdl_button(btn: SDL_GamepadButton) -> Option<Button> {
    SDL_BUTTON_MAP
        .iter()
        .find_map(|&(s, g)| (s == btn).then_some(g))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdl3_sys::gamepad::SDL_GamepadAxis;

    #[test]
    fn tells_steam_virtual_gamepads_from_real_ones() {
        // no SteamVirtualGamepadInfo: SDL shows it as itself
        assert!(is_steam_virtual_gamepad(0x28DE, 0x11FF, 0));
        // with it: the real pad's IDs are reported, the Steam handle gives it away
        assert!(is_steam_virtual_gamepad(0x054C, 0x0CE6, 0x1234_5678));
        // a real DualSense, Steam Deck and Steam Controller are not virtual
        assert!(!is_steam_virtual_gamepad(0x054C, 0x0CE6, 0));
        assert!(!is_steam_virtual_gamepad(0x28DE, 0x1205, 0));
        assert!(!is_steam_virtual_gamepad(0x28DE, 0x1102, 0));
    }

    #[test]
    fn sdl_stick_and_trigger_normalization_matches_zakuro_conventions() {
        assert_eq!(sdl_stick_xy(0, 0), (0.0, 0.0));
        // SDL up is -32768 -> Zakuro +y up (+1.0)
        assert_eq!(sdl_stick_xy(-32768, -32768), (-1.0, 1.0));
        // SDL down is +32767 -> Zakuro -y down (-1.0)
        assert_eq!(sdl_stick_xy(32767, 32767), (1.0, -1.0));

        assert!(!sdl_trigger_pressed(0));
        assert!(!sdl_trigger_pressed(13000));
        assert!(sdl_trigger_pressed(13107));
        assert!(sdl_trigger_pressed(32767));
    }

    #[test]
    fn sdl_gyro_conversion_matches_yaw_right_pitch_up_and_roll_blend() {
        let deg_180 = std::f32::consts::PI;
        // +180 deg/s pitch around +X -> +180 dps pitch up
        let (yaw, pitch) = sdl_gyro_rad_to_dps([deg_180, 0.0, 0.0]);
        assert!(yaw.abs() < 1e-4);
        assert!((pitch - 180.0).abs() < 1e-3);

        // -180 deg/s yaw around +Y (CW turn right) -> +180 dps yaw right
        let (yaw, pitch) = sdl_gyro_rad_to_dps([0.0, -deg_180, 0.0]);
        assert!((yaw - 180.0).abs() < 1e-3);
        assert!(pitch.abs() < 1e-4);

        // CW roll (-Z rotation) blends right yaw proportionally to ROLL_BLEND
        let (yaw, pitch) = sdl_gyro_rad_to_dps([0.0, 0.0, -deg_180]);
        assert!((yaw - 180.0 * ROLL_BLEND).abs() < 1e-3);
        assert!(pitch.abs() < 1e-4);
    }

    #[test]
    fn sdl_type_and_button_mapping_cover_ps5_xbox_switch_and_8bitdo() {
        assert_eq!(
            sdl_type_to_button_labels(SDL_GamepadType::PS5, "DualSense Wireless Controller"),
            ButtonLabels::PlayStation
        );
        assert_eq!(
            sdl_type_to_button_labels(SDL_GamepadType::NINTENDO_SWITCH_PRO, "Pro Controller"),
            ButtonLabels::Nintendo
        );
        assert_eq!(
            sdl_type_to_button_labels(SDL_GamepadType::XBOXONE, "Xbox Wireless Controller"),
            ButtonLabels::Xbox
        );
        assert_eq!(map_sdl_button(SDL_GAMEPAD_BUTTON_SOUTH), Some(Button::South));
        assert_eq!(map_sdl_button(SDL_GAMEPAD_BUTTON_BACK), Some(Button::Select));
        assert_eq!(map_sdl_button(SDL_GAMEPAD_BUTTON_START), Some(Button::Start));
        // Triggers are sampled from axes, not SDL_GamepadButton entries.
        let _: SDL_GamepadAxis = SDL_GAMEPAD_AXIS_LEFT_TRIGGER;
    }

    #[test]
    fn worker_handle_runs_all_sdl_calls_off_main_thread_and_preserves_thread_affinity() {
        use std::sync::atomic::AtomicUsize;
        use std::thread::ThreadId;

        static CALLER_THREAD: Mutex<Option<ThreadId>> = Mutex::new(None);
        static WORKER_THREAD: Mutex<Option<ThreadId>> = Mutex::new(None);
        static INIT_COUNT: AtomicUsize = AtomicUsize::new(0);
        static DROP_COUNT: AtomicUsize = AtomicUsize::new(0);
        static RECAL_COUNT: AtomicUsize = AtomicUsize::new(0);

        *CALLER_THREAD.lock().unwrap() = Some(std::thread::current().id());
        *WORKER_THREAD.lock().unwrap() = None;
        INIT_COUNT.store(0, Ordering::SeqCst);
        DROP_COUNT.store(0, Ordering::SeqCst);
        RECAL_COUNT.store(0, Ordering::SeqCst);

        struct FakeDriver {
            ticks: usize,
        }

        impl FakeDriver {
            fn assert_on_worker() {
                let cur = std::thread::current().id();
                assert_ne!(
                    Some(cur),
                    *CALLER_THREAD.lock().unwrap(),
                    "SDL driver call must never run on the winit/main thread"
                );
                let mut slot = WORKER_THREAD.lock().unwrap();
                if let Some(prev) = *slot {
                    assert_eq!(prev, cur, "SDL driver must keep single-thread affinity across toggles");
                } else {
                    *slot = Some(cur);
                }
            }
        }

        impl SdlDriverOps for FakeDriver {
            fn init() -> Option<Self> {
                Self::assert_on_worker();
                INIT_COUNT.fetch_add(1, Ordering::SeqCst);
                Some(Self { ticks: 0 })
            }

            fn poll(&mut self, gyro_enabled: bool, _gyro_space: GyroSpace) -> SdlPollState {
                Self::assert_on_worker();
                self.ticks += 1;
                SdlPollState {
                    connected: vec!["Switch 2 Pro Controller".to_owned()],
                    detected_style: ButtonLabels::Nintendo,
                    active_gyro_device: gyro_enabled.then(|| "Switch 2 Pro Controller".to_owned()),
                    ..SdlPollState::default()
                }
            }

            fn recalibrate_gyro(&mut self) {
                Self::assert_on_worker();
                RECAL_COUNT.fetch_add(1, Ordering::SeqCst);
            }

            fn take_gyro_delta(&mut self) -> GyroDelta {
                Self::assert_on_worker();
                GyroDelta {
                    yaw_right_turns: 0.01,
                    pitch_up_turns: -0.005,
                }
            }
        }

        impl Drop for FakeDriver {
            fn drop(&mut self) {
                Self::assert_on_worker();
                DROP_COUNT.fetch_add(1, Ordering::SeqCst);
            }
        }

        fn assert_sync<T: Send + Sync>() {}
        assert_sync::<SdlWorkerHandle>();

        let worker = SdlWorkerHandle::spawn::<FakeDriver>("test-sdl-worker").expect("spawn worker");
        assert!(worker.enable());
        assert_eq!(INIT_COUNT.load(Ordering::SeqCst), 1);

        let polled = worker.poll(true, GyroSpace::Global);
        assert_eq!(polled.connected, vec!["Switch 2 Pro Controller"]);
        assert_eq!(polled.detected_style, ButtonLabels::Nintendo);

        // Wait briefly for at least one 4ms worker poll cycle to accumulate gyro delta.
        std::thread::sleep(Duration::from_millis(20));
        let delta = worker.take_gyro_delta();
        assert!(delta.yaw_right_turns > 0.0, "expected accumulated yaw delta");
        assert!(delta.pitch_up_turns < 0.0, "expected accumulated pitch delta");

        // Recalibrate resets pending gyro on the worker thread.
        worker.recalibrate_gyro();
        std::thread::sleep(Duration::from_millis(12));
        assert!(RECAL_COUNT.load(Ordering::SeqCst) >= 1);

        // Disable & re-enable must tear down and re-init on the exact same worker thread.
        worker.disable();
        assert_eq!(DROP_COUNT.load(Ordering::SeqCst), 1);
        assert!(worker.poll(false, GyroSpace::Local).connected.is_empty());

        assert!(worker.enable());
        assert_eq!(INIT_COUNT.load(Ordering::SeqCst), 2);
        worker.disable();
        assert_eq!(DROP_COUNT.load(Ordering::SeqCst), 2);

        let _ = worker.send(SdlWorkerCmd::Shutdown);
    }
}
