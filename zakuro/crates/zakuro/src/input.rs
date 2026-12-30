//! keyboard to 3DS button mapping.

use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use zakuro_core::services::hid::{InputState, PadState};

use crate::settings::{CameraPanMode, InputAtom, KeyBind, Keys, MouseBind, SprintMode};

/// Frames (at 60 Hz) a dedicated Sprint / Dodge button press stays buffered waiting
/// for KIU's 30 Hz input tick (or for the player to start moving right after pressing).
const SPRINT_TRIGGER_BUFFER_FRAMES: u8 = 6;

/// Drives the dedicated on-foot Sprint / Dodge mailbox word (`host_mailbox[4]`) for
/// both keyboard and controller inputs.
///
/// Only active while KIU is in `GAME_ON_FOOT` and `SprintMode != Classic`; in Classic
/// mode or in Menus / Air Battles / Vehicles it resets cleanly and writes `0`.
#[derive(Debug, Default)]
pub struct SprintController {
    prev_held: bool,
    toggled: bool,
    was_moving: bool,
    air_mode: bool,
    trigger_ttl: u8,
    trigger_sent: bool,
    dodge_prev_held: bool,
    dodge_ttl: u8,
    dodge_sent: bool,
}

impl SprintController {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn is_toggled(&self) -> bool {
        self.toggled
    }

    /// Updates the sprint state machine for one host frame and writes the guest control
    /// bitmask into `mailbox_word` (`host_mailbox[kiu_common::MAILBOX_SPRINT_WORD]`).
    ///
    /// Returns `Some(latched_sprint)` on the exact press edge when
    /// [`SprintMode::ToggleButton`] flips between Always Sprint (`true`) and Walk (`false`).
    pub fn step(
        &mut self,
        mode: SprintMode,
        on_foot: bool,
        button_held: bool,
        moving: bool,
        mailbox_word: &mut u32,
    ) -> Option<bool> {
        let tap_dodge_consumed = *mailbox_word & kiu_common::SPRINT_FLAG_TAP_DODGE_CONSUMED;
        if !on_foot || !mode.is_dedicated() {
            if mode != SprintMode::ToggleButton {
                self.toggled = false;
            }
            self.was_moving = false;
            self.air_mode = false;
            self.trigger_ttl = 0;
            self.trigger_sent = false;
            self.prev_held = button_held;
            *mailbox_word = tap_dodge_consumed;
            return None;
        }
        if self.air_mode {
            self.air_mode = false;
            self.trigger_ttl = 0;
            self.trigger_sent = false;
        }

        // If `override_0060f94c` marked our pending dash trigger as consumed during the
        // previous 30 Hz KIU tick, stop resending immediately so a single press never
        // double-triggers across consecutive ticks.
        if self.trigger_sent && (*mailbox_word & kiu_common::SPRINT_FLAG_CONSUMED) != 0 {
            self.trigger_ttl = 0;
            self.trigger_sent = false;
        }

        let pressed_edge = button_held && !self.prev_held;
        let started_moving = moving && !self.was_moving;
        let mut toggle_flip = None;

        let active = match mode {
            SprintMode::Classic => false,
            SprintMode::HoldButton => {
                self.toggled = false;
                if pressed_edge || (button_held && started_moving) {
                    self.trigger_ttl = SPRINT_TRIGGER_BUFFER_FRAMES;
                }
                button_held
            }
            SprintMode::ToggleButton => {
                if pressed_edge {
                    self.toggled = !self.toggled;
                    toggle_flip = Some(self.toggled);
                    if self.toggled && moving {
                        self.trigger_ttl = SPRINT_TRIGGER_BUFFER_FRAMES;
                    } else if !self.toggled {
                        self.trigger_ttl = 0;
                    }
                } else if self.toggled && started_moving {
                    self.trigger_ttl = SPRINT_TRIGGER_BUFFER_FRAMES;
                }
                self.toggled
            }
        };

        self.prev_held = button_held;
        self.was_moving = moving;

        let mut flags = kiu_common::SPRINT_FLAG_SUPPRESS_FLICK;
        if active {
            flags |= kiu_common::SPRINT_FLAG_ACTIVE;
        }
        if self.trigger_ttl > 0 {
            flags |= kiu_common::SPRINT_FLAG_TRIGGER_DASH;
            self.trigger_ttl -= 1;
            self.trigger_sent = true;
        } else {
            self.trigger_sent = false;
        }
        *mailbox_word = flags | tap_dodge_consumed;
        toggle_flip
    }

    /// Drives the Air Battle manual barrel roll state through dedicated bits
    /// (`SPRINT_FLAG_AIR_*`) of `host_mailbox[4]` when `enabled` is true
    /// (Air Battle with `air_manual_barrel_roll`).
    ///
    /// Suppresses accidental stick-reversal barrel rolls inside KIU's flight
    /// roll handler (`0x004E3774` USA / `0x004E3844` EUR) and triggers a single
    /// native KIU barrel roll in the direction currently held on each rising
    /// edge of the Sprint / Dodge binding, preserving the on-foot `toggled`
    /// sprint latch untouched.
    pub fn step_air_barrel_roll(
        &mut self,
        enabled: bool,
        button_held: bool,
        button_pressed: bool,
        mailbox_word: &mut u32,
    ) {
        /// 10 host 60 Hz frames (~166 ms): bridges rapid-fire / charge-shot states
        /// (`StAirShootRapid` / `StAirShootCharge`, which invoke `0x004E3774` without
        /// consuming `[roll_state + 0x18]`) and buffers across the tail end of a roll
        /// animation, while staying far shorter than a full `StPerform` barrel roll
        /// (~30 frames / ~500 ms) so one press can never double-roll.
        const AIR_ROLL_TRIGGER_BUFFER_FRAMES: u8 = 10;

        let tap_dodge_consumed = *mailbox_word & kiu_common::SPRINT_FLAG_TAP_DODGE_CONSUMED;
        if !enabled {
            self.was_moving = false;
            self.air_mode = false;
            self.trigger_ttl = 0;
            self.trigger_sent = false;
            self.prev_held = button_held;
            *mailbox_word = tap_dodge_consumed;
            return;
        }
        if !self.air_mode {
            self.air_mode = true;
            self.trigger_ttl = 0;
            self.trigger_sent = false;
        }

        let pressed_edge = button_pressed || (button_held && !self.prev_held);
        if pressed_edge {
            self.trigger_ttl = AIR_ROLL_TRIGGER_BUFFER_FRAMES;
        }

        self.prev_held = button_held;
        self.was_moving = false;

        let mut flags = kiu_common::SPRINT_FLAG_AIR_SUPPRESS_ROLL;
        if self.trigger_ttl > 0 {
            flags |= kiu_common::SPRINT_FLAG_AIR_TRIGGER_ROLL;
            self.trigger_ttl -= 1;
            self.trigger_sent = true;
        } else {
            self.trigger_sent = false;
        }
        *mailbox_word = flags | tap_dodge_consumed;
    }

    /// ORs the Dedicated Tap Dodge bit (`SPRINT_FLAG_TAP_DODGE`) into `mailbox_word`
    /// on the press edge of the Dodge binding during Land Battles, without disturbing
    /// Sprint / Manual Air Barrel Roll bits.
    pub fn step_tap_dodge(
        &mut self,
        on_foot: bool,
        dodge_held: bool,
        dodge_pressed: bool,
        mailbox_word: &mut u32,
    ) {
        let consumed = (*mailbox_word & kiu_common::SPRINT_FLAG_TAP_DODGE_CONSUMED) != 0;
        *mailbox_word &= !(kiu_common::SPRINT_FLAG_TAP_DODGE | kiu_common::SPRINT_FLAG_TAP_DODGE_CONSUMED);
        if !on_foot {
            self.dodge_prev_held = dodge_held;
            self.dodge_ttl = 0;
            self.dodge_sent = false;
            return;
        }
        if self.dodge_sent && consumed {
            self.dodge_ttl = 0;
            self.dodge_sent = false;
        }
        if dodge_pressed || (dodge_held && !self.dodge_prev_held) {
            self.dodge_ttl = SPRINT_TRIGGER_BUFFER_FRAMES;
        }
        self.dodge_prev_held = dodge_held;
        if self.dodge_ttl > 0 {
            *mailbox_word |= kiu_common::SPRINT_FLAG_TAP_DODGE;
            self.dodge_ttl -= 1;
            self.dodge_sent = true;
        } else {
            self.dodge_sent = false;
        }
    }
}

/// accumulates key state between frames.
#[derive(Default)]
pub struct Keyboard {
    keys: Keys,
    sprint_mode: SprintMode,
    air_manual_barrel_roll: bool,
    walk_by_default: bool,
    on_foot: bool,
    sprint_latched: bool,
    buttons: PadState,
    /// the circle pad keys held, up, down, left, right.
    circle: [bool; 4],
    /// the C-stick's, the same way.
    c_stick: [bool; 4],
    touch: Option<(u16, u16)>,
    /// how the mouse tilts the console, see InputState::tilt.
    tilt: [f32; 2],
    /// mouse aim: where a stylus that never leaves the bottom screen rests,
    /// moved by the mouse, and how, while it is on.
    aim: Option<(f32, f32)>,
    aim_mode: AimMode,
    /// land aim going back to the middle, and the movement that came
    /// meanwhile, put down once it is there.
    wrap: Option<Wrap>,
    pending: (f32, f32),
    /// the right button, which holds land aim's stylus on the screen.
    held: bool,
    /// land aim's movement while the stylus is up, in bottom screen pixels,
    /// for a game override that turns the camera with it, see take_look.
    look: (f32, f32),
    /// frames in a row the mailbox still held movement the game had not taken (test helper).
    #[cfg(test)]
    untaken: u8,
    /// the kind of play the game last said it was in, and frames since.
    game: Option<AimMode>,
    quiet: u8,
    /// the left button, which fires (L) while aiming.
    fire: bool,
    /// Shift, which pushes the circle pad halfway, to walk (Classic mode, or unbound Shift).
    walk: bool,
    /// Dedicated on-foot Sprint / Air Barrel Roll key currently held.
    sprint_held: bool,
    /// Latched rising edge of Sprint / Air Barrel Roll so quick taps completing between
    /// emulated frames (e.g. during shader hitches or fast mashing) are never dropped.
    sprint_pending: bool,
    /// Remaining frames for a scroll-wheel-bound Sprint / Dodge pulse.
    wheel_sprint: u8,
    /// Dedicated Land Tap Dodge key currently held.
    dodge_held: bool,
    /// Latched rising edge of Land Tap Dodge so quick taps between frames are never dropped.
    dodge_pending: bool,
    /// Remaining frames for a scroll-wheel-bound Tap Dodge pulse.
    wheel_dodge: u8,
    /// Remaining frames for scroll-wheel-bound circle pad / C-stick pulses.
    wheel_circle: [u8; 4],
    wheel_c_stick: [u8; 4],
    /// buttons the mouse holds while aiming: e.g. right-click camera view, and a
    /// wheel notch, which presses for a few frames.
    mouse_buttons: PadState,
    /// Temporary menu navigation buttons (Arrows, NumpadEnter, Right-click/Back = B)
    /// active strictly when battle aiming is off (`!self.aiming()`).
    menu_buttons: PadState,
    wheel: Option<(PadState, u8)>,
    /// Queued, gap-separated scroll-wheel stepping for KIU native menus.
    menu_wheel: MenuWheelNav,
    /// rising-edge / hold trackers for KIU camera recenter & Z-target (`R`, `Middle Click`, `Y`).
    recenter_held: bool,
    recenter_pending: bool,
    center_held: bool,
    center_pending: bool,
    reticle_center_held: bool,
    reticle_center_pending: bool,
    /// holds pure free camera pan/tilt on foot (`RMB` -> `MLKF`) without recentering or firing.
    free_camera_held: bool,
    /// Latched state for `CameraPanMode::Toggle` on foot.
    free_camera_toggled: bool,
    /// Last `CameraPanMode` seen while on foot so switching from Box Aim into Direct Camera
    /// mid-battle emits a one-shot reticle recenter (`MLRC`).
    last_land_camera_mode: Option<CameraPanMode>,
    /// Physical keyboard keys currently held while gameplay input is active.
    held_keys: Vec<KeyCode>,
    /// Physical mouse buttons currently held while gameplay input is active.
    held_mouse: Vec<MouseBind>,
    /// OS modifier state synced from `WindowEvent::ModifiersChanged`.
    modifiers: ModifiersState,
    /// Keys / mouse buttons consumed by an active multi-key combo (`len >= 2`) so releasing
    /// the combo's modifier first does not misfire a single-key binding on the remaining key.
    combo_consumed_keys: Vec<KeyCode>,
    combo_consumed_mouse: Vec<MouseBind>,
    /// Whether Land Battle camera zoom bindings are currently eligible to match & shadow shorter binds.
    zoom_context_active: bool,
    /// in a vehicle, where Exit Vehicle and Vehicle Special tap its touch buttons.
    in_vehicle: bool,
    vehicle_exit_held: bool,
    vehicle_special_held: bool,
    /// a vehicle touch button being tapped, and the frames left: the first lifts the
    /// stylus (mouse aim may hold it elsewhere), the rest hold it on the button.
    vehicle_tap: Option<((u16, u16), u8)>,
}

/// frames a vehicle touch button tap takes, its lift frame included.
const VEHICLE_TAP_FRAMES: u8 = 4;

/// frames an Idol Toss Play Coin touch button tap takes (1 lift frame + 3 held frames).
const IDOL_TOSS_TAP_FRAMES: u8 = 4;

/// Edge-triggered touch pulse generator for Idol Toss's top-left Play Coin button.
#[derive(Debug, Default)]
pub struct IdolTossPlayCoinPulse {
    active: bool,
    pad_held: bool,
    kb_held: bool,
    tap_frames: u8,
}

impl IdolTossPlayCoinPulse {
    pub fn reset(&mut self) {
        self.active = false;
        self.pad_held = false;
        self.kb_held = false;
        self.tap_frames = 0;
    }

    pub fn step(
        &mut self,
        in_idol_toss: bool,
        pad_now: bool,
        kb_now: bool,
        pad_mask: PadState,
        kb_mask: PadState,
        input: &mut InputState,
    ) {
        if !in_idol_toss {
            self.reset();
            return;
        }
        if pad_now {
            input.buttons.remove(pad_mask);
        }
        if kb_now {
            input.buttons.remove(kb_mask);
        }
        if !self.active {
            self.active = true;
            self.pad_held = pad_now;
            self.kb_held = kb_now;
            self.tap_frames = 0;
        } else {
            if (pad_now && !self.pad_held) || (kb_now && !self.kb_held) {
                self.tap_frames = IDOL_TOSS_TAP_FRAMES;
            }
            self.pad_held = pad_now;
            self.kb_held = kb_now;
        }
        if self.tap_frames > 0 {
            input.touch = (self.tap_frames < IDOL_TOSS_TAP_FRAMES)
                .then_some(kiu_common::IDOL_TOSS_PLAY_COIN_TOUCH);
            self.tap_frames -= 1;
        }
    }
}

/// frames a wheel notch holds its button, enough for a game to see it.
const WHEEL_FRAMES: u8 = 4;

/// how the mouse moves the stylus, after Kid Icarus Uprising's two kinds of
/// battle.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum AimMode {
    /// the stylus goes where the mouse does and stops at the edges, the
    /// reticle following it.
    #[default]
    Air,
    /// dragging turns the camera, so an axis that goes too far from the
    /// middle lifts the stylus and puts it back there to drag on.
    Land,
}

/// how far land aim drags across from the middle before going back, in
/// bottom screen pixels: nearly the whole screen, as the camera turns by
/// how far a drag goes and each going back costs a few frames of it.
const LAND_REACH: f32 = 140.0;

/// land aim going back to the middle so a drag can go on. lifting a moving
/// stylus is a flick, which spins the camera on, so it holds still first,
/// then lifts, then comes down in the middle.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Wrap {
    Holding(u8),
    Lifted(u8),
}

/// the host mailbox's first word while mouse look is on foot, "MLK1"; the
/// next two are the movement not yet taken, across and down, as f32 bottom
/// screen pixels. a game override takes them and writes zeros back.
pub const MOUSE_LOOK: u32 = u32::from_le_bytes(*b"MLK1");
/// Z-target / quick turn + behind-Pit camera level (`R` tap on foot).
pub const MOUSE_LOOK_RECENTER: u32 = u32::from_le_bytes(*b"MLKR");
/// Keep tracking locked target while `R` is held on foot.
pub const MOUSE_LOOK_HOLD: u32 = u32::from_le_bytes(*b"MLKH");
/// Dedicated behind-Pit camera + reticle level & center (`Middle Click` on foot).
pub const MOUSE_LOOK_CENTER: u32 = u32::from_le_bytes(*b"MLKC");
/// Reticle-only center on foot (`T` / 3DS `Y`).
pub const MOUSE_RETICLE_CENTER: u32 = u32::from_le_bytes(*b"MLRC");
/// Pure free camera pan/tilt on foot (`RMB` hold): moves camera yaw + pitch directly with no snap or recenter.
pub const MOUSE_LOOK_FREE: u32 = u32::from_le_bytes(*b"MLKF");
/// the same while flying with a game override that moves the reticle, "MAM1".
pub const MOUSE_AIM: u32 = u32::from_le_bytes(*b"MAM1");
/// Reticle recenter while flying ("MAMR").
pub const MOUSE_AIM_RECENTER: u32 = u32::from_le_bytes(*b"MAMR");

/// One frame's aim delta and KIU mailbox command mark from a single input source
/// (mouse/keyboard or gamepad stick+gyro).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AimContribution {
    pub mark: u32,
    pub dx: f32,
    pub dy: f32,
    pub cam_dx: f32,
    pub cam_dy: f32,
}

/// Whether two KIU mailbox marks belong to the same battle mode family (Air vs Land).
pub fn same_aim_family(a: u32, b: u32) -> bool {
    let is_air = |m: u32| matches!(m, MOUSE_AIM | MOUSE_AIM_RECENTER);
    let is_land = |m: u32| {
        matches!(
            m,
            MOUSE_LOOK
                | MOUSE_LOOK_RECENTER
                | MOUSE_LOOK_HOLD
                | MOUSE_LOOK_CENTER
                | MOUSE_RETICLE_CENTER
                | MOUSE_LOOK_FREE
        )
    };
    (is_air(a) && is_air(b)) || (is_land(a) && is_land(b))
}

/// Precedence of KIU mailbox marks so one-shot recenter/center commands beat hold/look marks.
pub fn aim_mark_priority(mark: u32) -> u8 {
    match mark {
        MOUSE_LOOK_RECENTER | MOUSE_AIM_RECENTER => 4,
        MOUSE_LOOK_CENTER => 3,
        MOUSE_RETICLE_CENTER => 2,
        MOUSE_LOOK_HOLD | MOUSE_LOOK_FREE => 1,
        MOUSE_LOOK | MOUSE_AIM => 0,
        _ => 0,
    }
}

/// Downgrades Z-Target lock-on marks (`MLKR` / `MLKH`) while in networked multiplayer so
/// pressing `R` performs a pure behind-Pit camera recenter (`MLKC`) with no auto lock-on.
pub fn strip_ztarget_for_multiplayer(contrib: Option<AimContribution>) -> Option<AimContribution> {
    contrib.map(|mut c| {
        match c.mark {
            MOUSE_LOOK_RECENTER => c.mark = MOUSE_LOOK_CENTER,
            MOUSE_LOOK_HOLD => c.mark = MOUSE_LOOK,
            _ => {}
        }
        c
    })
}

/// Clears any pending Z-Target mailbox mark (`MLKR` / `MLKH`) already sitting in the guest
/// mailbox when multiplayer fair-play mode is active.
pub fn clear_stale_ztarget_mailbox(mailbox: &mut [u32]) {
    if let Some(mark) = mailbox.first_mut() {
        if *mark == MOUSE_LOOK_RECENTER || *mark == MOUSE_LOOK_HOLD {
            *mark = MOUSE_LOOK;
        }
    }
}

/// Combines simultaneous mouse/keyboard and gamepad aim contributions on the same frame:
/// sums their `(dx, dy)` deltas and selects the highest-priority mark.
pub fn merge_aim_contributions(
    a: Option<AimContribution>,
    b: Option<AimContribution>,
) -> Option<AimContribution> {
    match (a, b) {
        (None, None) => None,
        (Some(x), None) | (None, Some(x)) => Some(x),
        (Some(a), Some(b)) => {
            if same_aim_family(a.mark, b.mark) {
                let mark = if aim_mark_priority(a.mark) >= aim_mark_priority(b.mark) {
                    a.mark
                } else {
                    b.mark
                };
                Some(AimContribution {
                    mark,
                    dx: a.dx + b.dx,
                    dy: a.dy + b.dy,
                    cam_dx: a.cam_dx + b.cam_dx,
                    cam_dy: a.cam_dy + b.cam_dy,
                })
            } else if a.dx != 0.0
                || a.dy != 0.0
                || a.cam_dx != 0.0
                || a.cam_dy != 0.0
                || aim_mark_priority(a.mark) > aim_mark_priority(b.mark)
            {
                Some(a)
            } else {
                Some(b)
            }
        }
    }
}

/// Writes a merged `AimContribution` into `host_mailbox[..3]` and direct camera
/// pan slots `host_mailbox[5..7]`, carrying over untaken movement up to `STALE_FRAMES`
/// and preserving unconsumed one-shot recenter/center marks until the 30 Hz guest tick
/// reads them. Leaves `mailbox[3]` and `mailbox[4]` untouched.
pub fn write_aim_mailbox(
    mailbox: &mut [u32],
    untaken: &mut u8,
    contrib: Option<AimContribution>,
) {
    let has_cam_slots = mailbox.len() > kiu_common::MAILBOX_FREE_CAM_DY_WORD;
    let Some(AimContribution { mark, dx, dy, cam_dx, cam_dy }) = contrib else {
        *untaken = 0;
        mailbox[..3].fill(0);
        if has_cam_slots {
            mailbox[kiu_common::MAILBOX_FREE_CAM_DX_WORD] = 0;
            mailbox[kiu_common::MAILBOX_FREE_CAM_DY_WORD] = 0;
        }
        return;
    };
    let cam_waiting = has_cam_slots
        && (mailbox[kiu_common::MAILBOX_FREE_CAM_DX_WORD] != 0
            || mailbox[kiu_common::MAILBOX_FREE_CAM_DY_WORD] != 0);
    let waiting = same_aim_family(mailbox[0], mark)
        && (mailbox[1] != 0 || mailbox[2] != 0 || cam_waiting);
    *untaken = if waiting { untaken.saturating_add(1) } else { 0 };
    let keep = waiting && *untaken <= STALE_FRAMES;
    let carried = |word: u32| if keep { f32::from_bits(word) } else { 0.0 };
    let across = carried(mailbox[1]) + dx;
    let down = carried(mailbox[2]) + dy;
    // Preserve a pending one-shot recenter/center mark until the 30 Hz guest tick consumes it.
    let write_mark = if matches!(
        mailbox[0],
        MOUSE_LOOK_RECENTER | MOUSE_LOOK_CENTER | MOUSE_RETICLE_CENTER | MOUSE_AIM_RECENTER
    ) && matches!(mark, MOUSE_LOOK | MOUSE_LOOK_HOLD | MOUSE_LOOK_FREE | MOUSE_AIM)
    {
        mailbox[0]
    } else {
        mark
    };
    mailbox[..3].copy_from_slice(&[write_mark, across.to_bits(), down.to_bits()]);
    if has_cam_slots {
        let free_x = carried(mailbox[kiu_common::MAILBOX_FREE_CAM_DX_WORD]) + cam_dx;
        let free_y = carried(mailbox[kiu_common::MAILBOX_FREE_CAM_DY_WORD]) + cam_dy;
        mailbox[kiu_common::MAILBOX_FREE_CAM_DX_WORD] = free_x.to_bits();
        mailbox[kiu_common::MAILBOX_FREE_CAM_DY_WORD] = free_y.to_bits();
    }
}

/// the host mailbox's fourth word, which game overrides set every tick to the
/// kind of play going on, and the frontend reads and clears every frame.
pub const GAME_ON_FOOT: u32 = kiu_common::GAME_ON_FOOT;
pub const GAME_FLYING: u32 = kiu_common::GAME_FLYING;
pub const GAME_VEHICLE: u32 = kiu_common::GAME_VEHICLE;

/// frames with no word from the game before aim goes off, as in a menu. the
/// overrides say it once per tick, every second frame for Kid Icarus.
const QUIET_FRAMES: u8 = 10;

/// the mouse moves the reticle or turns the camera straight, so slow movement
/// is eased for small, precise corrections while a quick sweep still goes
/// far: the gain goes smoothly from AIM_SLOW_GAIN at rest to 1 at AIM_KNEE
/// pixels a frame (after the speed setting).
const AIM_SLOW_GAIN: f32 = 0.5;
const AIM_KNEE: f32 = 8.0;

/// a frame's movement through the flying aim's curve, its direction kept.
fn eased(dx: f32, dy: f32) -> (f32, f32) {
    let t = ((dx * dx + dy * dy).sqrt() / AIM_KNEE).min(1.0);
    let gain = AIM_SLOW_GAIN + (1.0 - AIM_SLOW_GAIN) * t * t * (3.0 - 2.0 * t);
    (dx * gain, dy * gain)
}

/// frames movement may wait in the mailbox untaken before it is dropped, so a
/// menu that never takes it does not spin the camera once play goes on. a
/// game takes it once per tick, every second frame for Kid Icarus Uprising.
const STALE_FRAMES: u8 = 4;

/// Frames a single menu scroll-wheel pulse is held (one full 30 Hz KIU tick).
const MENU_WHEEL_HOLD_FRAMES: u8 = 2;
/// Release-gap frames between consecutive menu scroll-wheel steps so KIU sees
/// discrete rising edges without hold auto-repeat double-skipping.
const MENU_WHEEL_GAP_FRAMES: u8 = 2;
/// Maximum queued menu scroll steps to prevent runaway lag from free-spin wheels.
const MENU_WHEEL_MAX_QUEUED: u8 = 6;
/// Trackpad / high-res `PixelDelta` pixels corresponding to one discrete menu step.
pub const MENU_WHEEL_PIXELS_PER_STEP: f32 = 32.0;

/// Queued, gap-separated scroll-wheel navigator for KIU's native menus.
///
/// Accumulates fractional line or pixel scroll deltas and emits crisp 2-frame
/// press / 2-frame release D-pad pulses so rapid wheel ticks never drop edges
/// or trigger KIU's hold auto-repeat double-skip.
#[derive(Debug, Clone, Default)]
pub struct MenuWheelNav {
    accum: f32,
    queued: u8,
    dir: PadState,
    phase_frames: u8,
    holding: bool,
}

impl MenuWheelNav {
    /// Pushes a scroll delta normalized to notch units (`1.0` = one discrete click up,
    /// `-1.0` = one discrete click down) and maps positive/negative directions to
    /// `dir_up` / `dir_down`.
    pub fn push(&mut self, dir_up: PadState, dir_down: PadState, line_delta: f32) -> bool {
        if !line_delta.is_finite() || line_delta == 0.0 {
            return false;
        }
        // Instant reversal: drop leftover fractional accumulation or queued steps
        // from the opposite direction.
        if (self.accum > 0.0 && line_delta < 0.0) || (self.accum < 0.0 && line_delta > 0.0) {
            self.accum = 0.0;
        }
        self.accum += line_delta;
        let steps = self.accum.abs().floor().min(MENU_WHEEL_MAX_QUEUED as f32) as u8;
        if steps == 0 {
            return false;
        }
        let target_dir = if self.accum > 0.0 { dir_up } else { dir_down };
        self.accum -= (steps as f32) * self.accum.signum();

        if !self.holding && self.phase_frames == 0 {
            self.dir = target_dir;
            self.holding = true;
            self.phase_frames = MENU_WHEEL_HOLD_FRAMES;
            self.queued = (steps - 1).min(MENU_WHEEL_MAX_QUEUED);
        } else if self.dir == target_dir {
            self.queued = self.queued.saturating_add(steps).min(MENU_WHEEL_MAX_QUEUED);
        } else {
            // Reversed mid-pulse: force a clean release gap before stepping opposite.
            self.dir = target_dir;
            self.holding = false;
            self.phase_frames = MENU_WHEEL_GAP_FRAMES;
            self.queued = steps.min(MENU_WHEEL_MAX_QUEUED);
        }
        true
    }

    /// Returns the currently pulsed menu navigation D-pad button, if any.
    #[inline]
    pub fn active_button(&self) -> PadState {
        if self.holding && self.phase_frames > 0 {
            self.dir
        } else {
            PadState::default()
        }
    }

    /// Advances the hold/gap cadence by one emulated 60 Hz frame.
    pub fn frame_done(&mut self) {
        if self.holding {
            if self.phase_frames > 1 {
                self.phase_frames -= 1;
            } else {
                self.holding = false;
                self.phase_frames = MENU_WHEEL_GAP_FRAMES;
            }
        } else if self.phase_frames > 0 {
            if self.phase_frames > 1 {
                self.phase_frames -= 1;
            } else if self.queued > 0 {
                self.queued -= 1;
                self.holding = true;
                self.phase_frames = MENU_WHEEL_HOLD_FRAMES;
            } else {
                self.phase_frames = 0;
            }
        } else if self.queued > 0 {
            self.queued -= 1;
            self.holding = true;
            self.phase_frames = MENU_WHEEL_HOLD_FRAMES;
        }
    }

    /// Clears all pending menu wheel pulses and fractional accumulation.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Maps a KIU screen layout to the scroll-wheel `(wheel_up, wheel_down)` D-pad axes.
///
/// Horizontal ribbons (`ChapterSelect`, `FileSelect`) scroll Left/Right, while
/// vertical lists (`WeaponSelect`, `FuseSplitDeck`, `Pause`, `FiendsCauldron`,
/// `SoloHub`, `ModeSelect`, `LargeTop` Options/Records/Offering/Gallery) scroll Up/Down.
#[inline]
pub const fn menu_wheel_axes(layout: zakuro_gpu::ScreenLayout) -> (PadState, PadState) {
    match layout {
        zakuro_gpu::ScreenLayout::ChapterSelect | zakuro_gpu::ScreenLayout::FileSelect => {
            (PadState::LEFT, PadState::RIGHT)
        }
        _ => (PadState::UP, PadState::DOWN),
    }
}

/// Returns `true` when scroll-wheel events should step KIU's native menus rather
/// than hijacking battle gameplay (`scroll_wheel_zoom` / power cycling) or overlays.
#[inline]
pub const fn can_menu_wheel_navigate(
    is_kiu: bool,
    menus_blocking_game: bool,
    touch_overlay_visible: bool,
    keyboard_aiming: bool,
    in_kiu_battle: bool,
) -> bool {
    is_kiu && !menus_blocking_game && !touch_overlay_visible && !keyboard_aiming && !in_kiu_battle
}

/// Tracks PC mouse pointer hover state for KIU's native menus.
///
/// Increments its 6-bit sequence counter strictly on real pointer movement so a
/// stationary mouse cursor NEVER fights keyboard, gamepad, or scroll-wheel menu
/// navigation. Moving onto empty space or outside the bottom screen clears active
/// hover cleanly.
#[derive(Debug, Clone, Default)]
pub struct MenuHoverTracker {
    last_pos: Option<(u16, u16)>,
    seq: u8,
    suppressed_by_nav: bool,
}

impl MenuHoverTracker {
    /// Updates hover state from a real pointer motion event mapped into 3DS
    /// bottom-screen coordinates (`None` when outside the bottom screen).
    pub fn on_pointer_move(&mut self, mapped_pos: Option<(u16, u16)>) {
        match mapped_pos {
            Some(pos) => {
                if self.suppressed_by_nav || self.last_pos != Some(pos) {
                    self.suppressed_by_nav = false;
                    self.last_pos = Some(pos);
                    self.seq = if self.seq >= 63 { 1 } else { self.seq + 1 };
                }
            }
            None => {
                self.suppressed_by_nav = false;
                self.last_pos = None;
            }
        }
    }

    /// Suppresses hover until the user physically moves the mouse again (called
    /// when keyboard, gamepad, or scroll-wheel menu navigation is used).
    pub fn on_non_mouse_nav(&mut self) {
        self.suppressed_by_nav = true;
        self.last_pos = None;
    }

    /// Clears hover completely (e.g. cursor left window, battle started, overlay opened).
    pub fn clear(&mut self) {
        self.last_pos = None;
        self.suppressed_by_nav = false;
    }

    /// Packs the current hover state into `host_mailbox[MAILBOX_MENU_HOVER_WORD]`.
    #[inline]
    pub fn mailbox_word(&self, eligible: bool, clicking: bool, frontend_safe: bool) -> u32 {
        if !eligible || self.suppressed_by_nav {
            return 0;
        }
        let Some((x, y)) = self.last_pos else {
            return 0;
        };
        kiu_common::pack_menu_hover(kiu_common::MenuHoverMailbox {
            x,
            y,
            active: true,
            clicking,
            frontend_safe,
            seq: self.seq,
        })
    }
}

/// frames the stylus holds still, then stays up, going back.
const HOLD_FRAMES: u8 = 2;
const LIFT_FRAMES: u8 = 2;
/// the bottom screen, in its own pixels.
const TOUCH_WIDTH: f32 = 320.0;
const TOUCH_HEIGHT: f32 = 240.0;

impl Keyboard {
    pub fn new(keys: Keys) -> Keyboard {
        Keyboard { keys, ..Keyboard::default() }
    }

    pub fn set_keys(&mut self, keys: Keys) {
        self.keys = keys;
        self.release();
    }

    /// Changes bindings while play goes on (Ground <-> Flight): keys still held keep
    /// acting, now as whatever they are bound to.
    pub fn swap_keys(&mut self, keys: Keys) {
        if self.keys != keys {
            self.keys = keys;
            // Preserve pre-existing pending taps without fabricating a spurious rising edge
            // if a key was already held across a Ground <-> Flight transition.
            let prev_sprint_pending = self.sprint_pending;
            let prev_dodge_pending = self.dodge_pending;
            self.recompute_held_actions(None);
            self.sprint_pending = prev_sprint_pending;
            self.dodge_pending = prev_dodge_pending;
        }
    }

    /// Tells the keyboard whether Pit is in a vehicle, where Exit Vehicle and Vehicle
    /// Special tap its touch buttons and the console buttons sharing their keys rest.
    pub fn set_in_vehicle(&mut self, in_vehicle: bool) {
        if self.in_vehicle != in_vehicle {
            self.in_vehicle = in_vehicle;
            self.vehicle_tap = None;
            // a key held into the vehicle does not tap until pressed again
            self.vehicle_exit_held = in_vehicle && self.is_bind_active_held(self.keys.exit_vehicle);
            self.vehicle_special_held = in_vehicle && self.is_bind_active_held(self.keys.vehicle_special);
            self.recompute_held_actions(None);
        }
    }

    pub fn set_sprint_mode(&mut self, mode: SprintMode) {
        if self.sprint_mode != mode {
            self.sprint_mode = mode;
            if mode.is_dedicated()
                && matches!(self.keys.sprint, KeyBind::Key(KeyCode::ShiftLeft | KeyCode::ShiftRight))
            {
                self.walk = false;
            }
        }
    }

    pub fn set_air_manual_barrel_roll(&mut self, enabled: bool) {
        if self.air_manual_barrel_roll != enabled {
            self.air_manual_barrel_roll = enabled;
            if enabled
                && matches!(self.keys.sprint, KeyBind::Key(KeyCode::ShiftLeft | KeyCode::ShiftRight))
            {
                self.walk = false;
            }
        }
    }

    pub fn set_walk_by_default(&mut self, enabled: bool) {
        self.walk_by_default = enabled;
    }

    pub fn set_on_foot(&mut self, on_foot: bool) {
        self.on_foot = on_foot;
    }

    pub fn set_sprint_latched(&mut self, latched: bool) {
        self.sprint_latched = latched;
    }

    pub fn sprint_held(&self) -> bool {
        self.sprint_held || self.wheel_sprint > 0
    }

    pub fn take_sprint_press(&mut self) -> bool {
        std::mem::take(&mut self.sprint_pending)
    }

    pub fn dodge_held(&self) -> bool {
        self.dodge_held || self.wheel_dodge > 0
    }

    pub fn take_dodge_press(&mut self) -> bool {
        std::mem::take(&mut self.dodge_pending)
    }

    /// Whether the bound Idol Toss Play Coin key/combo is currently held and not consumed
    /// by a longer active combo.
    pub fn idol_toss_play_coin_held(&self) -> bool {
        let bind = self.keys.idol_toss_play_coin;
        if bind == KeyBind::Unbound
            || !bind.is_satisfied_held(&self.held_keys, &self.held_mouse, self.modifiers)
        {
            return false;
        }
        match bind {
            KeyBind::Key(code) => !self.combo_consumed_keys.contains(&code),
            KeyBind::Mouse(mb) => !self.combo_consumed_mouse.contains(&mb),
            _ => true,
        }
    }

    /// Returns the 3DS button bits currently sharing the Idol Toss Play Coin key binding.
    pub fn buttons_matching_idol_toss_play_coin(&self) -> PadState {
        self.buttons_matching(self.keys.idol_toss_play_coin)
    }

    /// The live KIU battle aim mode reported by the game overrides, even when mouse aim
    /// has not yet been engaged (e.g. while playing with a gamepad).
    pub fn game_aim_mode(&self) -> Option<AimMode> {
        self.game
    }

    pub fn set_modifiers(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
    }

    pub fn set_zoom_context(&mut self, active: bool) {
        self.zoom_context_active = active;
    }

    pub fn held_keys(&self) -> &[KeyCode] {
        &self.held_keys
    }

    pub fn held_mouse(&self) -> &[MouseBind] {
        &self.held_mouse
    }

    /// lets go of everything, when the game stops seeing the keyboard.
    pub fn release(&mut self) {
        self.buttons = PadState::default();
        self.circle = [false; 4];
        self.c_stick = [false; 4];
        self.touch = None;
        self.tilt = [0.0; 2];
        self.fire = false;
        self.held = false;
        self.walk = false;
        self.sprint_held = false;
        self.sprint_pending = false;
        self.wheel_sprint = 0;
        self.dodge_held = false;
        self.dodge_pending = false;
        self.wheel_dodge = 0;
        self.wheel_circle = [0; 4];
        self.wheel_c_stick = [0; 4];
        // the game's mode is told again once the keyboard is back
        self.game = None;
        self.quiet = 0;
        self.mouse_buttons = PadState::default();
        self.menu_buttons = PadState::default();
        self.wheel = None;
        self.menu_wheel.clear();
        self.recenter_held = false;
        self.recenter_pending = false;
        self.center_held = false;
        self.center_pending = false;
        self.reticle_center_held = false;
        self.reticle_center_pending = false;
        self.free_camera_held = false;
        self.free_camera_toggled = false;
        self.last_land_camera_mode = None;
        self.held_keys.clear();
        self.held_mouse.clear();
        self.modifiers = ModifiersState::empty();
        self.combo_consumed_keys.clear();
        self.combo_consumed_mouse.clear();
        self.zoom_context_active = false;
        self.vehicle_exit_held = false;
        self.vehicle_special_held = false;
        self.vehicle_tap = None;
    }

    /// turns mouse aim on in a mode, the stylus down in the middle, or off.
    pub fn set_aim(&mut self, mode: Option<AimMode>) {
        self.aim = mode.map(|_| (TOUCH_WIDTH / 2.0, TOUCH_HEIGHT / 2.0));
        self.aim_mode = mode.unwrap_or_default();
        self.wrap = None;
        self.pending = (0.0, 0.0);
        self.fire = false;
        self.held = false;
        self.look = (0.0, 0.0);
        if mode.is_some() {
            self.menu_wheel.clear();
        }
        if mode.is_none() {
            self.recenter_held = false;
            self.recenter_pending = false;
            self.center_held = false;
            self.center_pending = false;
            self.reticle_center_held = false;
            self.reticle_center_pending = false;
            self.free_camera_held = false;
            self.free_camera_toggled = false;
            self.last_land_camera_mode = None;
        } else if mode != Some(AimMode::Land) {
            self.free_camera_toggled = false;
            self.last_land_camera_mode = None;
        }
    }

    /// the movement saved for mouse look since it was last taken.
    pub fn take_look(&mut self) -> (f32, f32) {
        std::mem::take(&mut self.look)
    }

    /// clears the game's reported play mode (e.g. when the in-battle pause menu opens).
    pub fn clear_game(&mut self) {
        self.game = None;
        self.quiet = 0;
        self.free_camera_toggled = false;
    }

    /// the aim mode to change to, when what the game says it is doing (a
    /// GAME_ word, 0 for nothing this frame) has changed: on foot, flying,
    /// or off once it has been quiet a while. a mode the player picked stands
    /// until the game changes.
    pub fn game_mode(&mut self, said: u32) -> Option<Option<AimMode>> {
        let mode = match said {
            GAME_ON_FOOT | GAME_VEHICLE => Some(AimMode::Land),
            GAME_FLYING => Some(AimMode::Air),
            _ => None,
        };
        if let Some(mode) = mode {
            self.quiet = 0;
            let changed = self.game.replace(mode) != Some(mode);
            if changed && mode != AimMode::Land {
                self.free_camera_toggled = false;
            }
            return changed.then_some(Some(mode));
        }
        if self.game.is_none() {
            return None;
        }
        self.quiet += 1;
        (self.quiet > QUIET_FRAMES).then(|| {
            self.game = None;
            self.quiet = 0;
            self.free_camera_toggled = false;
            None
        })
    }

    /// Computes this frame's mouse/keyboard KIU aim delta and camera/reticle mark
    /// (`MLK1`/`MLKR`/`MLKH`/`MLKC`/`MLRC`/`MLKF` on foot, `MAM1`/`MAMR` in air), or `None`
    /// when mouse aim is inactive.
    pub fn take_aim_contribution(
        &mut self,
        suppress_sprint_overlap: bool,
        camera_mode: CameraPanMode,
        mouse_acceleration: bool,
    ) -> Option<AimContribution> {
        if camera_mode != CameraPanMode::Toggle {
            self.free_camera_toggled = false;
        }
        if self.aim_mode() == Some(AimMode::Land) {
            if camera_mode == CameraPanMode::AlwaysOn
                && self.last_land_camera_mode.is_some_and(|prev| prev != CameraPanMode::AlwaysOn)
            {
                self.reticle_center_pending = true;
            }
            self.last_land_camera_mode = Some(camera_mode);
        } else {
            self.last_land_camera_mode = None;
        }
        let mut active_buttons =
            self.buttons | self.mouse_buttons | self.wheel.map_or(PadState::default(), |(b, _)| b);
        if suppress_sprint_overlap {
            active_buttons.remove(self.buttons_matching(self.keys.sprint));
        }
        let r_now = active_buttons.contains(PadState::R);
        let y_now = active_buttons.contains(PadState::Y);
        if r_now && !self.recenter_held {
            self.recenter_pending = true;
        }
        if y_now && !self.reticle_center_held {
            self.reticle_center_pending = true;
        }
        self.recenter_held = r_now;
        self.reticle_center_held = y_now;

        let free_active = match self.aim_mode() {
            Some(AimMode::Land) => match camera_mode {
                CameraPanMode::Hold => self.free_camera_held,
                CameraPanMode::Toggle => self.free_camera_toggled,
                CameraPanMode::AlwaysOn => true,
            },
            _ => false,
        };

        let mark = match self.aim_mode() {
            Some(AimMode::Land) => {
                if std::mem::take(&mut self.recenter_pending) {
                    MOUSE_LOOK_RECENTER
                } else if std::mem::take(&mut self.center_pending) {
                    MOUSE_LOOK_CENTER
                } else if std::mem::take(&mut self.reticle_center_pending) {
                    MOUSE_RETICLE_CENTER
                } else if self.recenter_held {
                    MOUSE_LOOK_HOLD
                } else if free_active {
                    MOUSE_LOOK_FREE
                } else {
                    MOUSE_LOOK
                }
            }
            Some(AimMode::Air) if self.flying() => {
                if std::mem::take(&mut self.recenter_pending)
                    || std::mem::take(&mut self.center_pending)
                    || std::mem::take(&mut self.reticle_center_pending)
                {
                    MOUSE_AIM_RECENTER
                } else {
                    MOUSE_AIM
                }
            }
            _ => {
                self.recenter_pending = false;
                self.center_pending = false;
                self.reticle_center_pending = false;
                return None;
            }
        };
        let (dx, dy) = self.take_look();
        let (dx, dy) = if mouse_acceleration { eased(dx, dy) } else { (dx, dy) };
        if free_active {
            Some(AimContribution { mark, dx: 0.0, dy: 0.0, cam_dx: dx, cam_dy: dy })
        } else {
            Some(AimContribution { mark, dx, dy, cam_dx: 0.0, cam_dy: 0.0 })
        }
    }

    /// fills the host mailbox for mouse look: on foot, the movement since the
    /// last frame added to what the game has not taken, plus `R` Z-target/level,
    /// `Middle Click` behind-Pit level/center, and `T`/`Y` reticle center;
    /// otherwise zeros. the game's mode word is left alone.
    #[cfg(test)]
    pub fn feed_mailbox(&mut self, mailbox: &mut [u32]) {
        let contrib = self.take_aim_contribution(false, CameraPanMode::Hold, false);
        write_aim_mailbox(mailbox, &mut self.untaken, contrib);
    }

    /// flying, as the game itself said, so an override moves the reticle and
    /// the stylus is not needed.
    fn flying(&self) -> bool {
        self.aim_mode == AimMode::Air && self.game == Some(AimMode::Air)
    }

    /// the stylus is off the screen: on foot when the right button is not
    /// holding it, and flying when an override aims.
    fn up(&self) -> bool {
        (self.aim_mode == AimMode::Land && !self.held) || self.flying()
    }

    pub fn aiming(&self) -> bool {
        self.aim.is_some()
    }

    /// drags the stylus by a mouse movement, in bottom screen pixels. up and
    /// down stop at the edges; across, land aim goes back to the middle past
    /// its reach and the air's stops at the edges too.
    pub fn aim_by(&mut self, dx: f32, dy: f32) {
        // land aim drags only while the right button holds the stylus down;
        // otherwise the movement is kept for mouse look
        if self.up() {
            if self.aiming() {
                self.look.0 += dx;
                self.look.1 += dy;
            }
            return;
        }
        if self.wrap.is_some() {
            self.pending.0 += dx;
            self.pending.1 += dy;
            return;
        }
        let wraps = self.aim_mode == AimMode::Land;
        let Some((x, y)) = &mut self.aim else { return };
        *y = (*y + dy).clamp(0.0, TOUCH_HEIGHT - 1.0);
        let middle = TOUCH_WIDTH / 2.0;
        let to = *x + dx;
        if wraps && (to - middle).abs() > LAND_REACH {
            *x = middle + LAND_REACH.copysign(to - middle);
            self.wrap = Some(Wrap::Holding(HOLD_FRAMES));
        } else {
            *x = to.clamp(0.0, TOUCH_WIDTH - 1.0);
        }
    }

    /// which way the mouse aims, or none.
    pub fn aim_mode(&self) -> Option<AimMode> {
        self.aiming().then_some(self.aim_mode)
    }

    /// the right button, which puts land aim's stylus down in the middle and
    /// drags it. letting go holds it still first, so lifting is no flick.
    pub fn stylus(&mut self, held: bool) {
        if !self.aiming() || self.aim_mode != AimMode::Land || held == self.held {
            return;
        }
        self.held = held;
        match (held, self.wrap) {
            // pressed again before it lifted: it never left, the drag goes on
            (true, Some(Wrap::Holding(_))) => self.wrap = None,
            // still lifting: it comes down in the middle by itself
            (true, Some(Wrap::Lifted(_))) => {}
            (true, None) => {
                if let Some((x, _)) = &mut self.aim {
                    *x = TOUCH_WIDTH / 2.0;
                }
            }
            // already on its way up
            (false, Some(_)) => self.pending = (0.0, 0.0),
            (false, None) => self.wrap = Some(Wrap::Holding(HOLD_FRAMES)),
        }
    }

    pub fn fire(&mut self, pressed: bool) {
        self.fire = pressed && self.aiming();
    }

    /// holds a button with the mouse while aiming (e.g. RMB camera view).
    pub fn mouse_button(&mut self, button: PadState, pressed: bool) {
        self.mouse_buttons.set(button, pressed && self.aiming());
    }

    /// triggers a dedicated behind-Pit camera level & recenter (`MLKC` on foot / `MAMR` in air).
    pub fn center_camera(&mut self, pressed: bool) {
        let on = pressed && self.aiming();
        if on && !self.center_held {
            self.center_pending = true;
        }
        self.center_held = on;
    }

    /// holds pure free camera pan/tilt on foot (`MLKF`) without centering, swinging behind Pit,
    /// Z-targeting, or firing, and toggles latched free-camera mode on each rising edge.
    pub fn free_camera(&mut self, pressed: bool) {
        let on = pressed && self.aiming();
        if on && !self.free_camera_held {
            self.free_camera_toggled = !self.free_camera_toggled;
        }
        self.free_camera_held = on;
    }

    /// a wheel notch while aiming, pressing a button for a few frames.
    pub fn wheel(&mut self, button: PadState) {
        if self.aiming() {
            self.wheel = Some((button, WHEEL_FRAMES));
        }
    }

    /// Queues gap-separated menu navigation steps from a scroll-wheel delta
    /// (in notch units: `1.0` = one click up, `-1.0` = one click down) while not aiming.
    pub fn menu_wheel_delta(&mut self, dir_up: PadState, dir_down: PadState, line_delta: f32) -> bool {
        if !self.aiming() {
            self.menu_wheel.push(dir_up, dir_down, line_delta)
        } else {
            false
        }
    }

    /// Clears any queued menu scroll-wheel steps (e.g. when entering battle or overlays).
    pub fn clear_menu_wheel(&mut self) {
        self.menu_wheel.clear();
    }

    /// Holds or releases a keyboard/mouse menu navigation button (active only when not aiming).
    pub fn set_menu_button(&mut self, button: PadState, pressed: bool) {
        if !pressed {
            self.menu_buttons.remove(button);
        } else if !self.aiming() {
            self.menu_buttons.insert(button);
        }
    }

    /// Releases all held keyboard/mouse menu navigation buttons (e.g. when entering battle aim).
    pub fn clear_menu_buttons(&mut self) {
        self.menu_buttons = PadState::default();
    }

    /// ends a frame the game has seen, putting a lifted stylus down again.
    pub fn frame_done(&mut self) {
        self.wrap = match self.wrap {
            Some(Wrap::Holding(frames)) if frames > 1 => Some(Wrap::Holding(frames - 1)),
            Some(Wrap::Holding(_)) => Some(Wrap::Lifted(LIFT_FRAMES)),
            Some(Wrap::Lifted(frames)) if frames > 1 => Some(Wrap::Lifted(frames - 1)),
            Some(Wrap::Lifted(_)) => {
                // down in the middle, then on with what came meanwhile
                if let Some((x, _)) = &mut self.aim {
                    *x = TOUCH_WIDTH / 2.0;
                }
                let (dx, dy) = std::mem::take(&mut self.pending);
                self.wrap = None;
                self.aim_by(dx.clamp(-LAND_REACH, LAND_REACH), dy);
                // which may have gone past its reach again
                self.wrap
            }
            None => None,
        };
        self.wheel = self.wheel.and_then(|(button, frames)| (frames > 1).then_some((button, frames - 1)));
        self.menu_wheel.frame_done();
        self.wheel_sprint = self.wheel_sprint.saturating_sub(1);
        self.wheel_dodge = self.wheel_dodge.saturating_sub(1);
        self.vehicle_tap = self.vehicle_tap.and_then(|(pos, frames)| (frames > 1).then_some((pos, frames - 1)));
        for rem in self.wheel_circle.iter_mut().chain(self.wheel_c_stick.iter_mut()) {
            *rem = rem.saturating_sub(1);
        }
    }

    fn buttons_matching(&self, bind: KeyBind) -> PadState {
        if bind == KeyBind::Unbound {
            return PadState::default();
        }
        let keys = &self.keys;
        let mut mask = PadState::default();
        for (bound, button) in [
            (keys.a, PadState::A),
            (keys.b, PadState::B),
            (keys.x, PadState::X),
            (keys.y, PadState::Y),
            (keys.l, PadState::L),
            (keys.r, PadState::R),
            (keys.start, PadState::START),
            (keys.select, PadState::SELECT),
            (keys.up, PadState::UP),
            (keys.down, PadState::DOWN),
            (keys.left, PadState::LEFT),
            (keys.right, PadState::RIGHT),
            (keys.zl, PadState::ZL),
            (keys.zr, PadState::ZR),
        ] {
            if bound == bind {
                mask.insert(button);
            }
        }
        mask
    }

    fn is_bind_active_held(&self, bind: KeyBind) -> bool {
        if !self.keys.is_active_held_in(
            bind,
            &self.held_keys,
            &self.held_mouse,
            self.modifiers,
            self.zoom_context_active,
            self.in_vehicle,
        ) {
            return false;
        }
        match bind {
            KeyBind::Key(code) => !self.combo_consumed_keys.contains(&code),
            KeyBind::Mouse(mb) => !self.combo_consumed_mouse.contains(&mb),
            _ => true,
        }
    }

    fn recompute_held_actions(&mut self, trigger: Option<InputAtom>) {
        // Any multi-key combo (`len >= 2`) that is currently active consumes its non-modifier
        // atoms (and its trigger atom) so releasing the modifier first cannot misfire a single-key bind.
        for slot in self.keys.active_slots_in(self.zoom_context_active, self.in_vehicle) {
            if !slot.is_combo()
                || !self.keys.is_active_held_in(
                    slot,
                    &self.held_keys,
                    &self.held_mouse,
                    self.modifiers,
                    self.zoom_context_active,
                    self.in_vehicle,
                )
            {
                continue;
            }
            let (parts, len) = slot.atoms();
            for &atom in &parts[..len] {
                match atom {
                    InputAtom::Key(code) => {
                        if (!atom.is_modifier() || trigger == Some(InputAtom::Key(code)))
                            && !self.combo_consumed_keys.contains(&code)
                        {
                            self.combo_consumed_keys.push(code);
                        }
                    }
                    InputAtom::Mouse(mb) if !mb.is_wheel() => {
                        if !self.combo_consumed_mouse.contains(&mb) {
                            self.combo_consumed_mouse.push(mb);
                        }
                    }
                    InputAtom::Mod(m) => {
                        if let Some(InputAtom::Key(code)) = trigger {
                            if m.matches_key(code) && !self.combo_consumed_keys.contains(&code) {
                                self.combo_consumed_keys.push(code);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        let keys = &self.keys;
        let mut buttons = PadState::default();
        for (bound, button) in [
            (keys.a, PadState::A),
            (keys.b, PadState::B),
            (keys.x, PadState::X),
            (keys.y, PadState::Y),
            (keys.l, PadState::L),
            (keys.r, PadState::R),
            (keys.start, PadState::START),
            (keys.select, PadState::SELECT),
            (keys.up, PadState::UP),
            (keys.down, PadState::DOWN),
            (keys.left, PadState::LEFT),
            (keys.right, PadState::RIGHT),
            (keys.zl, PadState::ZL),
            (keys.zr, PadState::ZR),
        ] {
            if self.is_bind_active_held(bound) {
                buttons.insert(button);
            }
        }
        self.buttons = buttons;

        let circle_binds = [
            keys.circle_up,
            keys.circle_down,
            keys.circle_left,
            keys.circle_right,
        ];
        for (i, bound) in circle_binds.into_iter().enumerate() {
            self.circle[i] = self.is_bind_active_held(bound);
        }

        let c_stick_binds = [keys.c_up, keys.c_down, keys.c_left, keys.c_right];
        for (i, bound) in c_stick_binds.into_iter().enumerate() {
            self.c_stick[i] = self.is_bind_active_held(bound);
        }

        let prev_sprint = self.sprint_held;
        let prev_dodge = self.dodge_held;
        self.sprint_held = self.is_bind_active_held(keys.sprint);
        self.dodge_held = self.is_bind_active_held(keys.dodge);
        if self.sprint_held && !prev_sprint {
            self.sprint_pending = true;
        }
        if self.dodge_held && !prev_dodge {
            self.dodge_pending = true;
        }

        // Vehicle touch buttons, tapped on the press.
        let exit_now = self.in_vehicle && self.is_bind_active_held(self.keys.exit_vehicle);
        let special_now = self.in_vehicle && self.is_bind_active_held(self.keys.vehicle_special);
        if exit_now && !self.vehicle_exit_held {
            self.vehicle_tap = Some((crate::gamepad::VEHICLE_DISMOUNT_TOUCH, VEHICLE_TAP_FRAMES));
        } else if special_now && !self.vehicle_special_held {
            self.vehicle_tap = Some((crate::gamepad::VEHICLE_SPECIAL_TOUCH, VEHICLE_TAP_FRAMES));
        }
        self.vehicle_exit_held = exit_now;
        self.vehicle_special_held = special_now;

        // Only drive camera actions when no non-camera action shares the exact same binding
        // (protects older configs that bound e.g. Right Click to R before `free_camera` existed).
        let free_bind = self.keys.free_camera;
        let center_bind = self.keys.center_camera;
        let free_active = self.is_bind_active_held(free_bind)
            && !self.keys.binds_non_camera_in(free_bind, self.in_vehicle);
        let center_active = self.is_bind_active_held(center_bind)
            && !self.keys.binds_non_camera_in(center_bind, self.in_vehicle);
        self.free_camera(free_active);
        self.center_camera(center_active);

        // Classic walk modifier: Shift walks whenever it is held and not driving a button,
        // camera bind, active combo, or dedicated sprint / manual barrel roll binding.
        self.walk = [KeyCode::ShiftLeft, KeyCode::ShiftRight].into_iter().any(|code| {
            if !self.held_keys.contains(&code) || self.combo_consumed_keys.contains(&code) {
                return false;
            }
            let bind = KeyBind::Key(code);
            if self.keys.is_shadowed_held_in(
                bind,
                &self.held_keys,
                &self.held_mouse,
                self.modifiers,
                self.zoom_context_active,
                self.in_vehicle,
            ) {
                return false;
            }
            let is_sprint_key = bind == self.keys.sprint;
            let is_vehicle_key = bind == self.keys.exit_vehicle || bind == self.keys.vehicle_special;
            self.buttons_matching(bind).is_empty()
                && !(self.in_vehicle && is_vehicle_key)
                && bind != self.keys.free_camera
                && bind != self.keys.center_camera
                && bind != self.keys.dodge
                && !((self.sprint_mode.is_dedicated() || self.air_manual_barrel_roll) && is_sprint_key)
        });
    }

    /// Dispatches a mouse button press/release against explicit `Keys` bindings (single-button
    /// and multi-key combos). Returns `true` when `bind` matched an explicit binding (so callers
    /// must not also fire default mouse shortcuts for this button).
    pub fn mouse_bind(&mut self, bind: MouseBind, pressed: bool) -> bool {
        if bind.is_wheel() {
            return false;
        }
        if pressed {
            if !self.held_mouse.contains(&bind) {
                self.held_mouse.push(bind);
            }
            let matched = self.keys.matches_any_held_in(
                InputAtom::Mouse(bind),
                &self.held_keys,
                &self.held_mouse,
                self.modifiers,
                self.zoom_context_active,
                self.in_vehicle,
            );
            self.recompute_held_actions(Some(InputAtom::Mouse(bind)));
            matched
        } else {
            let was_combo = self.keys.matches_any_held_in(
                InputAtom::Mouse(bind),
                &self.held_keys,
                &self.held_mouse,
                self.modifiers,
                self.zoom_context_active,
                self.in_vehicle,
            );
            self.held_mouse.retain(|&m| m != bind);
            self.combo_consumed_mouse.retain(|&m| m != bind);
            self.recompute_held_actions(None);
            was_combo || self.keys.binds(bind)
        }
    }

    /// Dispatches a scroll wheel notch (`WheelUp` / `WheelDown`) against explicit `Keys`
    /// bindings (both bare wheel and multi-key combos like `Shift + WheelUp`), holding the
    /// bound action for `WHEEL_FRAMES` ticks so KIU reliably sees it.
    /// Returns `true` when any explicit binding matched (suppressing the default power-cycling
    /// wheel shortcut).
    pub fn mouse_wheel_bind(&mut self, bind: MouseBind) -> bool {
        if !bind.is_wheel() {
            return false;
        }
        if !self.keys.matches_any_wheel_in(
            bind,
            &self.held_keys,
            &self.held_mouse,
            self.modifiers,
            self.zoom_context_active,
            self.in_vehicle,
        ) {
            return false;
        }
        let active = |slot: KeyBind| {
            self.keys.is_active_wheel_in(
                slot,
                bind,
                &self.held_keys,
                &self.held_mouse,
                self.modifiers,
                self.zoom_context_active,
                self.in_vehicle,
            )
        };
        if self.in_vehicle {
            if active(self.keys.exit_vehicle) {
                self.vehicle_tap = Some((crate::gamepad::VEHICLE_DISMOUNT_TOUCH, VEHICLE_TAP_FRAMES));
            } else if active(self.keys.vehicle_special) {
                self.vehicle_tap = Some((crate::gamepad::VEHICLE_SPECIAL_TOUCH, VEHICLE_TAP_FRAMES));
            }
        }
        let is_sprint = active(self.keys.sprint);
        if is_sprint {
            self.wheel_sprint = WHEEL_FRAMES;
            self.sprint_pending = true;
        }
        let is_dodge = active(self.keys.dodge);
        if is_dodge {
            self.wheel_dodge = WHEEL_FRAMES;
            self.dodge_pending = true;
        }
        let mut matched = PadState::default();
        for (bound, button) in [
            (self.keys.a, PadState::A),
            (self.keys.b, PadState::B),
            (self.keys.x, PadState::X),
            (self.keys.y, PadState::Y),
            (self.keys.l, PadState::L),
            (self.keys.r, PadState::R),
            (self.keys.start, PadState::START),
            (self.keys.select, PadState::SELECT),
            (self.keys.up, PadState::UP),
            (self.keys.down, PadState::DOWN),
            (self.keys.left, PadState::LEFT),
            (self.keys.right, PadState::RIGHT),
            (self.keys.zl, PadState::ZL),
            (self.keys.zr, PadState::ZR),
        ] {
            if active(bound) {
                matched.insert(button);
            }
        }
        if !matched.is_empty() {
            self.wheel = Some((matched, WHEEL_FRAMES));
        }
        let circle = [
            self.keys.circle_up,
            self.keys.circle_down,
            self.keys.circle_left,
            self.keys.circle_right,
        ];
        let c_stick = [self.keys.c_up, self.keys.c_down, self.keys.c_left, self.keys.c_right];
        let mut stick_matched = false;
        for (i, bound) in circle.into_iter().enumerate() {
            if active(bound) {
                self.wheel_circle[i] = WHEEL_FRAMES;
                stick_matched = true;
            }
        }
        for (i, bound) in c_stick.into_iter().enumerate() {
            if active(bound) {
                self.wheel_c_stick[i] = WHEEL_FRAMES;
                stick_matched = true;
            }
        }
        if active(self.keys.center_camera) && matched.is_empty() && !is_sprint && !is_dodge && !stick_matched {
            self.center_camera(true);
            self.center_camera(false);
        }
        true
    }

    pub fn key(&mut self, key: PhysicalKey, pressed: bool) {
        let PhysicalKey::Code(code) = key else {
            return;
        };
        if pressed {
            if !self.held_keys.contains(&code) {
                self.held_keys.push(code);
            }
            self.recompute_held_actions(Some(InputAtom::Key(code)));
        } else {
            self.held_keys.retain(|&k| k != code);
            self.combo_consumed_keys.retain(|&k| k != code);
            self.recompute_held_actions(None);
        }
    }

    /// records a click on the bottom screen, in screen pixels, or its release.
    pub fn touch(&mut self, position: Option<(u16, u16)>) {
        self.touch = position;
    }

    /// records the tilt the mouse gives the console.
    pub fn tilt(&mut self, tilt: [f32; 2]) {
        self.tilt = tilt;
    }

    #[cfg(test)]
    pub fn state(&self) -> InputState {
        self.state_for(false)
    }

    /// Returns the keyboard's current 3DS input state. When `suppress_sprint_overlap` is
    /// true (dedicated Sprint/Dodge mode active on foot), any 3DS button sharing the same
    /// physical binding as `keys.sprint` is suppressed so sprinting does not double-trigger it.
    pub fn state_for(&self, suppress_sprint_overlap: bool) -> InputState {
        // holding two opposite keys cancels out, which is what a real stick
        // would do
        let axis = |plus: bool, minus: bool| plus as i8 as f32 - minus as i8 as f32;
        let pace = if self.walk_by_default && self.on_foot && !self.in_vehicle {
            let run_requested = match self.sprint_mode {
                SprintMode::Classic => self.walk || (self.air_manual_barrel_roll && self.sprint_held()),
                SprintMode::HoldButton => self.sprint_held(),
                SprintMode::ToggleButton => self.sprint_latched,
            };
            if run_requested { 1.0 } else { 0.5 }
        } else if self.walk {
            0.5
        } else {
            1.0
        };
        let up = self.circle[0] || self.wheel_circle[0] > 0;
        let down = self.circle[1] || self.wheel_circle[1] > 0;
        let left = self.circle[2] || self.wheel_circle[2] > 0;
        let right = self.circle[3] || self.wheel_circle[3] > 0;
        let c_up = self.c_stick[0] || self.wheel_c_stick[0] > 0;
        let c_down = self.c_stick[1] || self.wheel_c_stick[1] > 0;
        let c_left = self.c_stick[2] || self.wheel_c_stick[2] > 0;
        let c_right = self.c_stick[3] || self.wheel_c_stick[3] > 0;
        let mut buttons = self.buttons | self.mouse_buttons;
        if !self.aiming() {
            buttons |= self.menu_buttons | self.menu_wheel.active_button();
        }
        if let Some((button, _)) = self.wheel {
            buttons.insert(button);
        }
        if suppress_sprint_overlap && self.sprint_held() {
            let overlap = self.buttons_matching(self.keys.sprint);
            buttons.remove(overlap);
        }
        if self.on_foot
            && self.dodge_held()
            && self.keys.dodge != KeyBind::Unbound
        {
            let overlap = self.buttons_matching(self.keys.dodge);
            buttons.remove(overlap);
        }
        if self.fire {
            buttons.set(PadState::L, true);
        }
        if self.in_vehicle {
            // the vehicle keys tap touch buttons only, as the controller's do
            buttons.remove(self.buttons_matching(self.keys.exit_vehicle));
            buttons.remove(self.buttons_matching(self.keys.vehicle_special));
        }
        if let Some((pos, frames)) = self.vehicle_tap {
            return InputState {
                buttons,
                circle_x: axis(right, left) * pace,
                circle_y: axis(up, down) * pace,
                c_stick_x: axis(c_right, c_left),
                c_stick_y: axis(c_up, c_down),
                touch: (frames < VEHICLE_TAP_FRAMES).then_some(pos),
                tilt: self.tilt,
            };
        }
        let touch = match self.aim {
            Some(_) if matches!(self.wrap, Some(Wrap::Lifted(_))) => None,
            Some(_) if self.wrap.is_none() && self.up() => None,
            Some((x, y)) => Some((x as u16, y as u16)),
            None => self.touch,
        };
        InputState {
            buttons,
            circle_x: axis(right, left) * pace,
            circle_y: axis(up, down) * pace,
            c_stick_x: axis(c_right, c_left),
            c_stick_y: axis(c_up, c_down),
            touch,
            tilt: self.tilt,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_keys_carry_over_a_ground_flight_switch() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.key(PhysicalKey::Code(KeyCode::KeyW), true);
        assert_eq!(keyboard.state().circle_y, 1.0);
        // flight with W on Fire: the held W fires now, without being pressed again
        keyboard.swap_keys(Keys { circle_up: KeyBind::Key(KeyCode::KeyI), l: KeyBind::Key(KeyCode::KeyW), ..Keys::default() });
        assert_eq!(keyboard.state().circle_y, 0.0);
        assert!(keyboard.state().buttons.contains(PadState::L));
        keyboard.swap_keys(Keys::default());
        assert_eq!(keyboard.state().circle_y, 1.0);
        assert!(!keyboard.state().buttons.contains(PadState::L));
    }

    #[test]
    fn exit_vehicle_taps_the_dismount_button_only_in_a_vehicle() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.key(PhysicalKey::Code(KeyCode::KeyF), true);
        assert!(keyboard.state().buttons.contains(PadState::DOWN), "on foot F is Use Power");
        assert_eq!(keyboard.state().touch, None);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyF), false);

        keyboard.set_in_vehicle(true);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyF), true);
        let lift = keyboard.state();
        assert_eq!(lift.touch, None, "the stylus lifts first");
        assert!(!lift.buttons.contains(PadState::DOWN), "in a vehicle F only exits");
        let mut held = 0;
        for _ in 0..6 {
            keyboard.frame_done();
            if keyboard.state().touch == Some(crate::gamepad::VEHICLE_DISMOUNT_TOUCH) {
                held += 1;
            }
        }
        assert_eq!(held, 3, "then holds the Dismount button for three frames and lets go");
        assert_eq!(keyboard.state().touch, None);
        keyboard.frame_done();
        assert_eq!(keyboard.state().touch, None, "holding F does not tap again");
    }

    #[test]
    fn vehicle_special_taps_its_button_and_does_not_walk() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.set_in_vehicle(true);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyW), true);
        keyboard.key(PhysicalKey::Code(KeyCode::ShiftLeft), true);
        assert_eq!(keyboard.state().circle_y, 1.0, "Shift is the vehicle's special, not walk");
        keyboard.frame_done();
        assert_eq!(keyboard.state().touch, Some(crate::gamepad::VEHICLE_SPECIAL_TOUCH));
        keyboard.set_in_vehicle(false);
        assert_eq!(keyboard.state().circle_y, 0.5, "on foot Shift walks again");
        assert_eq!(keyboard.state().touch, None);
    }

    #[test]
    fn keys_press_the_buttons_they_are_bound_to() {
        let mut keyboard = Keyboard::new(Keys { a: KeyBind::Key(KeyCode::KeyK), ..Keys::default() });
        keyboard.key(PhysicalKey::Code(KeyCode::KeyK), true);
        assert!(keyboard.state().buttons.contains(PadState::A));
        keyboard.key(PhysicalKey::Code(KeyCode::Enter), true);
        assert!(!keyboard.state().buttons.contains(PadState::B), "Enter is no longer bound to anything");
    }

    #[test]
    fn the_c_stick_keys_push_the_c_stick() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.key(PhysicalKey::Code(KeyCode::Numpad8), true);
        keyboard.key(PhysicalKey::Code(KeyCode::Numpad4), true);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyB), true);
        let state = keyboard.state();
        assert_eq!((state.c_stick_x, state.c_stick_y), (-1.0, 1.0));
        assert_eq!((state.circle_x, state.circle_y), (0.0, 0.0));
        assert!(state.buttons.contains(PadState::ZR));
    }

    #[test]
    fn air_aim_follows_the_mouse_and_stops_at_the_edges() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.set_aim(Some(AimMode::Air));
        keyboard.aim_by(10.0, -20.0);
        assert_eq!(keyboard.state().touch, Some((170, 100)));
        keyboard.fire(true);
        assert!(keyboard.state().buttons.contains(PadState::L));
        keyboard.aim_by(500.0, 500.0);
        assert_eq!(keyboard.state().touch, Some((319, 239)), "held at the corner, not back in the middle");
        keyboard.set_aim(None);
        assert_eq!(keyboard.state().touch, None);
        assert!(!keyboard.state().buttons.contains(PadState::L));
    }

    #[test]
    fn land_aim_holds_still_then_lifts_then_goes_on_from_the_middle() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.set_aim(Some(AimMode::Land));
        keyboard.stylus(true);
        keyboard.aim_by(0.0, 20.0);
        keyboard.aim_by(150.0, 0.0);
        // still at the edge of its reach, so lifting is no flick
        assert_eq!(keyboard.state().touch, Some((300, 140)));
        keyboard.aim_by(30.0, 0.0);
        for _ in 0..HOLD_FRAMES {
            assert_eq!(keyboard.state().touch, Some((300, 140)), "holding still, the movement waits");
            keyboard.frame_done();
        }
        for _ in 0..LIFT_FRAMES {
            assert_eq!(keyboard.state().touch, None, "lifted");
            keyboard.frame_done();
        }
        assert_eq!(keyboard.state().touch, Some((190, 140)), "down in the middle, on by what came meanwhile, y kept");
        keyboard.aim_by(0.0, 500.0);
        assert_eq!(keyboard.state().touch, Some((190, 239)), "up and down stop at the edge");
    }

    #[test]
    fn land_aim_drags_only_while_the_right_button_holds_the_stylus() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.set_aim(Some(AimMode::Land));
        keyboard.aim_by(30.0, 0.0);
        assert_eq!(keyboard.state().touch, None, "up until the right button");
        keyboard.stylus(true);
        assert_eq!(keyboard.state().touch, Some((160, 120)), "down in the middle");
        keyboard.aim_by(20.0, 10.0);
        assert_eq!(keyboard.state().touch, Some((180, 130)));
        keyboard.stylus(false);
        keyboard.aim_by(40.0, 0.0);
        for _ in 0..HOLD_FRAMES {
            assert_eq!(keyboard.state().touch, Some((180, 130)), "holds still before lifting, no flick");
            keyboard.frame_done();
        }
        for _ in 0..LIFT_FRAMES + 3 {
            assert_eq!(keyboard.state().touch, None, "stays up");
            keyboard.frame_done();
        }
        keyboard.stylus(true);
        assert_eq!(keyboard.state().touch, Some((160, 130)), "down in the middle again, y kept");
        keyboard.stylus(false);
        keyboard.stylus(true);
        keyboard.aim_by(5.0, 0.0);
        assert_eq!(keyboard.state().touch, Some((165, 130)), "pressed again before lifting, the drag goes on");
        keyboard.key(PhysicalKey::Code(KeyCode::Space), true);
        assert!(keyboard.state().buttons.contains(PadState::ZL), "Space fires via alt fire ZL");
        assert!(keyboard.mouse_bind(MouseBind::Left, true));
        assert!(keyboard.state().buttons.contains(PadState::L), "Left Click fires via L");
    }

    #[test]
    fn land_aim_without_the_stylus_saves_the_movement_for_mouse_look() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.set_aim(Some(AimMode::Land));
        keyboard.aim_by(10.0, -4.0);
        keyboard.aim_by(5.0, 1.0);
        assert_eq!(keyboard.state().touch, None, "the stylus stays up");
        assert_eq!(keyboard.take_look(), (15.0, -3.0));
        assert_eq!(keyboard.take_look(), (0.0, 0.0), "taken once");
        keyboard.stylus(true);
        keyboard.aim_by(10.0, 0.0);
        assert_eq!(keyboard.take_look(), (0.0, 0.0), "a held stylus drags instead");
        keyboard.set_aim(Some(AimMode::Air));
        keyboard.aim_by(10.0, 0.0);
        assert_eq!(keyboard.take_look(), (0.0, 0.0), "only on foot");
    }

    #[test]
    fn mouse_look_waits_in_the_mailbox_until_the_game_takes_it() {
        let mut keyboard = Keyboard::new(Keys::default());
        let mut mailbox = [7u32; 4];
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(mailbox, [0, 0, 0, 7], "aim off writes nothing, the game's word is left");
        keyboard.set_aim(Some(AimMode::Land));
        keyboard.aim_by(10.0, -2.0);
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(mailbox[..3], [MOUSE_LOOK, 10f32.to_bits(), (-2f32).to_bits()]);
        // quick movement, past the easing curve's knee, so the numbers stay
        keyboard.aim_by(AIM_KNEE, 0.0);
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(f32::from_bits(mailbox[1]), 10.0 + AIM_KNEE, "not taken yet, so it adds up");
        mailbox[1] = 0;
        mailbox[2] = 0;
        keyboard.aim_by(500.0, 0.0);
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(f32::from_bits(mailbox[1]), 500.0, "fast movement is not cut short");
        for _ in 0..STALE_FRAMES {
            keyboard.aim_by(AIM_KNEE, 0.0);
            keyboard.feed_mailbox(&mut mailbox);
        }
        assert_eq!(f32::from_bits(mailbox[1]), 500.0 + AIM_KNEE * STALE_FRAMES as f32, "a game tick can take a few frames");
        keyboard.aim_by(AIM_KNEE, 0.0);
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(f32::from_bits(mailbox[1]), AIM_KNEE, "left untaken longer, as in a menu, it is dropped");
        keyboard.set_aim(Some(AimMode::Air));
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(mailbox, [0, 0, 0, 7], "only on foot");
    }

    #[test]
    fn the_game_mode_override_picks_the_aim_mode() {
        let mut keyboard = Keyboard::new(Keys::default());
        assert_eq!(keyboard.game_mode(0), None, "no override, nothing changes");
        assert_eq!(keyboard.game_mode(GAME_ON_FOOT), Some(Some(AimMode::Land)));
        assert_eq!(keyboard.game_mode(0), None, "between ticks");
        assert_eq!(keyboard.game_mode(GAME_ON_FOOT), None, "already on foot, a key the player pressed stands");
        assert_eq!(keyboard.game_mode(GAME_FLYING), Some(Some(AimMode::Air)));
        for _ in 0..QUIET_FRAMES {
            assert_eq!(keyboard.game_mode(0), None);
        }
        assert_eq!(keyboard.game_mode(0), Some(None), "quiet for long, a menu: aim off");
        assert_eq!(keyboard.game_mode(0), None, "said once");
        assert_eq!(keyboard.game_mode(GAME_FLYING), Some(Some(AimMode::Air)), "back in play");
    }

    #[test]
    fn flying_aims_through_the_mailbox_once_the_game_says_it_flies() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.set_aim(Some(AimMode::Air));
        keyboard.aim_by(10.0, 0.0);
        assert_eq!(keyboard.state().touch, Some((170, 120)), "without the game's word, the stylus as before");
        assert_eq!(keyboard.game_mode(GAME_FLYING), Some(Some(AimMode::Air)));
        keyboard.set_aim(Some(AimMode::Air));
        keyboard.aim_by(10.0, -4.0);
        assert_eq!(keyboard.state().touch, None, "the stylus stays up");
        let mut mailbox = [0u32; 4];
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(mailbox[..3], [MOUSE_AIM, 10f32.to_bits(), (-4f32).to_bits()]);
    }

    #[test]
    fn flying_aim_eases_slow_movement_and_keeps_quick_sweeps() {
        let (x, y) = eased(1.0, 0.0);
        assert!(x >= AIM_SLOW_GAIN && x < AIM_SLOW_GAIN + 0.05 && y == 0.0, "slow: about the slow gain, {x}");
        assert_eq!(eased(AIM_KNEE * 2.0, 0.0), (AIM_KNEE * 2.0, 0.0), "quick: untouched");
        let (x, y) = eased(3.0, 4.0);
        assert!((y / x - 4.0 / 3.0).abs() < 1e-5, "the direction is kept");
        let mut previous = 0.0;
        for step in 1..=40 {
            let moved = eased(step as f32 * 0.5, 0.0).0;
            assert!(moved > previous, "more movement always moves further");
            previous = moved;
        }
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.game_mode(GAME_FLYING);
        keyboard.set_aim(Some(AimMode::Air));
        keyboard.aim_by(1.0, 0.0);
        let raw_air = keyboard.take_aim_contribution(false, CameraPanMode::AlwaysOn, false).unwrap();
        assert_eq!(raw_air.dx, 1.0, "default raw mouse aim keeps 1:1 linear flying movement");
        keyboard.aim_by(1.0, 0.0);
        let eased_air = keyboard.take_aim_contribution(false, CameraPanMode::AlwaysOn, true).unwrap();
        assert_eq!(eased_air.dx, eased(1.0, 0.0).0, "opt-in mouse acceleration eases flying movement");

        keyboard.set_aim(Some(AimMode::Land));
        keyboard.aim_by(1.0, 0.0);
        let raw_land = keyboard.take_aim_contribution(false, CameraPanMode::AlwaysOn, false).unwrap();
        assert_eq!(raw_land.cam_dx, 1.0, "default raw mouse aim keeps 1:1 linear land camera movement");
        keyboard.aim_by(1.0, 0.0);
        let eased_land = keyboard.take_aim_contribution(false, CameraPanMode::AlwaysOn, true).unwrap();
        assert_eq!(eased_land.cam_dx, eased(1.0, 0.0).0, "opt-in mouse acceleration eases land camera movement");
    }

    #[test]
    fn a_wheel_notch_presses_for_a_few_frames_while_aiming() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.wheel(PadState::RIGHT);
        assert!(!keyboard.state().buttons.contains(PadState::RIGHT), "not without aim");
        keyboard.set_aim(Some(AimMode::Land));
        keyboard.wheel(PadState::RIGHT);
        for _ in 0..WHEEL_FRAMES {
            assert!(keyboard.state().buttons.contains(PadState::RIGHT));
            keyboard.frame_done();
        }
        assert!(!keyboard.state().buttons.contains(PadState::RIGHT));
        keyboard.mouse_button(PadState::DOWN, true);
        assert!(keyboard.state().buttons.contains(PadState::DOWN));
    }

    #[test]
    fn shift_walks() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.key(PhysicalKey::Code(KeyCode::KeyD), true);
        keyboard.key(PhysicalKey::Code(KeyCode::ShiftLeft), true);
        assert_eq!(keyboard.state().circle_x, 0.5);
    }

    #[test]
    fn walk_by_default_throttles_on_foot_and_restores_on_shift_or_sprint() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.set_walk_by_default(true);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyW), true);

        // Menus / flight (`on_foot == false`) stay at full 1.0 pace.
        assert_eq!(keyboard.state().circle_y, 1.0);

        // On foot in Classic mode: walks at 0.5 by default, Shift runs at 1.0.
        keyboard.set_on_foot(true);
        assert_eq!(keyboard.state().circle_y, 0.5);
        keyboard.key(PhysicalKey::Code(KeyCode::ShiftLeft), true);
        assert_eq!(keyboard.state().circle_y, 1.0);
        // Works even when Air Manual Barrel Roll is also enabled.
        keyboard.set_air_manual_barrel_roll(true);
        assert_eq!(keyboard.state().circle_y, 1.0);
        keyboard.key(PhysicalKey::Code(KeyCode::ShiftLeft), false);
        assert_eq!(keyboard.state().circle_y, 0.5);

        // Dedicated Hold mode: walks at 0.5 until Sprint is held.
        keyboard.set_sprint_mode(SprintMode::HoldButton);
        assert_eq!(keyboard.state().circle_y, 0.5);
        keyboard.key(PhysicalKey::Code(KeyCode::ShiftLeft), true);
        assert_eq!(keyboard.state().circle_y, 1.0);
        keyboard.key(PhysicalKey::Code(KeyCode::ShiftLeft), false);

        // Dedicated Toggle mode: follows latched sprint state.
        keyboard.set_sprint_mode(SprintMode::ToggleButton);
        assert_eq!(keyboard.state().circle_y, 0.5);
        keyboard.set_sprint_latched(true);
        assert_eq!(keyboard.state().circle_y, 1.0);
        keyboard.set_sprint_latched(false);

        // Vehicles stay at full 1.0 pace even if on_foot were set.
        keyboard.set_in_vehicle(true);
        assert_eq!(keyboard.state().circle_y, 1.0);
    }

    #[test]
    fn opposite_circle_keys_cancel_out() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.key(PhysicalKey::Code(KeyCode::KeyA), true);
        assert_eq!(keyboard.state().circle_x, -1.0);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyD), true);
        assert_eq!(keyboard.state().circle_x, 0.0);
        keyboard.release();
        assert_eq!(keyboard.state().circle_x, 0.0);
    }

    #[test]
    fn kbm_recenter_and_camera_level_write_mailbox_marks() {
        let mut keyboard = Keyboard::new(Keys::default());
        keyboard.game_mode(GAME_ON_FOOT);
        keyboard.set_aim(Some(AimMode::Land));
        let mut mailbox = [0u32; 4];

        // R key: rising edge sends MLKR (Z-target / level behind Pit), held sends MLKH once guest consumes MLKR.
        keyboard.key(PhysicalKey::Code(KeyCode::KeyR), true);
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(mailbox[0], MOUSE_LOOK_RECENTER);
        // Guest has not consumed MLKR yet: next host frame must preserve MLKR.
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(mailbox[0], MOUSE_LOOK_RECENTER);
        // Guest consumes MLKR -> writes MLKH; while still holding R, host keeps MLKH.
        mailbox[0] = MOUSE_LOOK_HOLD;
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(mailbox[0], MOUSE_LOOK_HOLD);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyR), false);
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(mailbox[0], MOUSE_LOOK);

        // Middle click: dedicated behind-Pit camera level & center (MLKC).
        keyboard.center_camera(true);
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(mailbox[0], MOUSE_LOOK_CENTER);
        keyboard.center_camera(false);
        mailbox[0] = MOUSE_LOOK;

        // T key (3DS Y): reticle-only center on foot (MLRC).
        keyboard.key(PhysicalKey::Code(KeyCode::KeyT), true);
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(mailbox[0], MOUSE_RETICLE_CENTER);
        keyboard.key(PhysicalKey::Code(KeyCode::KeyT), false);

        // Air battle: middle-click / R / T all recenter the air reticle (MAMR).
        keyboard.game_mode(GAME_FLYING);
        keyboard.set_aim(Some(AimMode::Air));
        mailbox = [0u32; 4];
        keyboard.center_camera(true);
        keyboard.feed_mailbox(&mut mailbox);
        assert_eq!(mailbox[0], MOUSE_AIM_RECENTER);
        keyboard.center_camera(false);
    }

    #[test]
    fn sprint_controller_classic_and_off_foot_leave_mailbox_zero() {
        let mut sc = SprintController::default();
        let mut word = 0u32;

        sc.step(SprintMode::Classic, true, true, true, &mut word);
        assert_eq!(word, 0);
        // Release before switching modes so next press is a clean rising edge.
        sc.step(SprintMode::Classic, true, false, true, &mut word);
        assert_eq!(word, 0);

        // In Hold mode, Menus / Air Battles / Vehicles write 0; in Toggle mode, mailbox clears while preserving toggle.
        sc.step(SprintMode::ToggleButton, true, true, true, &mut word);
        assert!(sc.is_toggled());
        assert_ne!(word, 0);
        sc.step(SprintMode::ToggleButton, false, false, true, &mut word);
        assert_eq!(word, 0);
        assert!(sc.is_toggled());
        sc.step(SprintMode::Classic, false, false, true, &mut word);
        assert_eq!(word, 0);
        assert!(!sc.is_toggled());
    }

    #[test]
    fn sprint_controller_hold_mode_triggers_once_and_releases_cleanly() {
        use kiu_common::{
            SPRINT_FLAG_ACTIVE, SPRINT_FLAG_CONSUMED, SPRINT_FLAG_SUPPRESS_FLICK, SPRINT_FLAG_TRIGGER_DASH,
        };
        let mut sc = SprintController::default();
        let mut word = 0u32;

        // Walking without holding Sprint: flick suppressed, no trigger, not active.
        sc.step(SprintMode::HoldButton, true, false, true, &mut word);
        assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK);

        // Press Sprint while moving -> sets SUPPRESS | ACTIVE | TRIGGER_DASH.
        sc.step(SprintMode::HoldButton, true, true, true, &mut word);
        assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_ACTIVE | SPRINT_FLAG_TRIGGER_DASH);

        // Guest marks CONSUMED; next host frame clears TRIGGER_DASH and keeps SUPPRESS | ACTIVE.
        word |= SPRINT_FLAG_CONSUMED;
        sc.step(SprintMode::HoldButton, true, true, true, &mut word);
        assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_ACTIVE);

        // Releasing Sprint clears ACTIVE so `override_004e3774` drops smoothly back to walking.
        sc.step(SprintMode::HoldButton, true, false, true, &mut word);
        assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK);

        // Holding Sprint across stop -> start moving re-triggers a dash seamlessly.
        sc.step(SprintMode::HoldButton, true, true, false, &mut word);
        word |= SPRINT_FLAG_CONSUMED;
        sc.step(SprintMode::HoldButton, true, true, true, &mut word);
        assert_ne!(word & SPRINT_FLAG_TRIGGER_DASH, 0);
    }

    #[test]
    fn sprint_controller_toggle_mode_stays_latched_across_stops_and_pauses() {
        use kiu_common::{
            SPRINT_FLAG_ACTIVE, SPRINT_FLAG_CONSUMED, SPRINT_FLAG_SUPPRESS_FLICK,
            SPRINT_FLAG_TRIGGER_DASH,
        };
        let mut sc = SprintController::default();
        let mut word = 0u32;

        // Starts in Walk: moving suppresses stick-flick dashes without activating sprint.
        assert_eq!(sc.step(SprintMode::ToggleButton, true, false, true, &mut word), None);
        assert!(!sc.is_toggled());
        assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK);

        // First press while standing still toggles Always Sprint without emitting a dash yet.
        assert_eq!(sc.step(SprintMode::ToggleButton, true, true, false, &mut word), Some(true));
        assert!(sc.is_toggled());
        assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_ACTIVE);
        sc.step(SprintMode::ToggleButton, true, false, false, &mut word);

        // Starting to move immediately fires the dash trigger into sprint.
        sc.step(SprintMode::ToggleButton, true, false, true, &mut word);
        assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_ACTIVE | SPRINT_FLAG_TRIGGER_DASH);
        word |= SPRINT_FLAG_CONSUMED;
        sc.step(SprintMode::ToggleButton, true, false, true, &mut word);
        assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_ACTIVE);

        // Stopping for 60 frames (~1 second) does NOT cancel ToggleButton.
        for _ in 0..60 {
            sc.step(SprintMode::ToggleButton, true, false, false, &mut word);
            assert!(sc.is_toggled());
            assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_ACTIVE);
        }

        // Resuming movement automatically re-triggers dash into sprint.
        sc.step(SprintMode::ToggleButton, true, false, true, &mut word);
        assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_ACTIVE | SPRINT_FLAG_TRIGGER_DASH);

        // Brief pause / off-foot clears mailbox word while preserving the latched Always Sprint state.
        sc.step(SprintMode::ToggleButton, false, false, false, &mut word);
        assert_eq!(word, 0);
        assert!(sc.is_toggled());

        // Returning on foot & moving immediately sprints again.
        sc.step(SprintMode::ToggleButton, true, false, true, &mut word);
        assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_ACTIVE | SPRINT_FLAG_TRIGGER_DASH);

        // Second press switches back to Walk immediately.
        assert_eq!(sc.step(SprintMode::ToggleButton, true, true, true, &mut word), Some(false));
        assert!(!sc.is_toggled());
        assert_eq!(word, SPRINT_FLAG_SUPPRESS_FLICK);
    }

    #[test]
    fn keyboard_shift_acts_as_sprint_in_dedicated_mode_without_slow_walking() {
        let mut kb = Keyboard::new(Keys::default());
        kb.set_sprint_mode(SprintMode::HoldButton);
        kb.key(PhysicalKey::Code(KeyCode::KeyW), true);
        kb.key(PhysicalKey::Code(KeyCode::ShiftLeft), true);
        assert!(kb.sprint_held());
        assert_eq!(kb.state().circle_y, 1.0, "Left Shift should not halve speed in dedicated sprint mode");

        // Unbound Right Shift still slow-walks when held.
        kb.key(PhysicalKey::Code(KeyCode::ShiftRight), true);
        assert_eq!(kb.state().circle_y, 0.5);
        kb.key(PhysicalKey::Code(KeyCode::ShiftRight), false);

        // Switching back to Classic restores Left Shift slow-walk.
        kb.set_sprint_mode(SprintMode::Classic);
        kb.key(PhysicalKey::Code(KeyCode::ShiftLeft), true);
        assert_eq!(kb.state().circle_y, 0.5);
    }

    #[test]
    fn extra_mouse_buttons_and_wheel_trigger_bound_actions_and_override_defaults() {
        let keys = Keys {
            left: KeyBind::Mouse(MouseBind::Back),
            right: KeyBind::Mouse(MouseBind::Forward),
            down: KeyBind::Mouse(MouseBind::WheelDown),
            sprint: KeyBind::Mouse(MouseBind::WheelUp),
            up: KeyBind::Mouse(MouseBind::Middle),
            r: KeyBind::Mouse(MouseBind::Right),
            ..Keys::default()
        };
        let mut kb = Keyboard::new(keys.clone());
        kb.set_sprint_mode(SprintMode::HoldButton);
        kb.game_mode(GAME_ON_FOOT);
        kb.set_aim(Some(AimMode::Land));

        // Mouse 4 (Back) & Mouse 5 (Forward) press Previous / Next Power cleanly.
        assert!(kb.mouse_bind(MouseBind::Back, true));
        assert!(kb.state().buttons.contains(PadState::LEFT));
        assert!(!kb.state().buttons.contains(PadState::RIGHT));
        assert!(kb.mouse_bind(MouseBind::Back, false));
        assert!(!kb.state().buttons.contains(PadState::LEFT));

        assert!(kb.mouse_bind(MouseBind::Forward, true));
        assert!(kb.state().buttons.contains(PadState::RIGHT));
        assert!(kb.mouse_bind(MouseBind::Forward, false));
        assert!(!kb.state().buttons.contains(PadState::RIGHT));

        // Unbound extra mouse button returns false (not claimed); default Left Click is bound to L.
        assert!(!kb.mouse_bind(MouseBind::Other(7), true));
        assert!(kb.mouse_bind(MouseBind::Left, true));
        assert!(kb.state().buttons.contains(PadState::L));
        assert!(kb.mouse_bind(MouseBind::Left, false));

        // Middle Click bound to Change Camera View (D-Up): claims Middle Click so default
        // center_camera (MLKC) must NOT also trigger.
        assert!(kb.mouse_bind(MouseBind::Middle, true));
        assert!(kb.state().buttons.contains(PadState::UP));
        let contrib = kb.take_aim_contribution(false, CameraPanMode::Hold, false).unwrap();
        assert_eq!(contrib.mark, MOUSE_LOOK, "bound Middle Click must not trigger default MLKC");
        assert!(kb.mouse_bind(MouseBind::Middle, false));

        // Right Click bound to Z-Target (R): triggers MLKR via mailbox and does NOT trigger D-Up.
        assert!(kb.mouse_bind(MouseBind::Right, true));
        assert!(kb.state().buttons.contains(PadState::R));
        assert!(!kb.state().buttons.contains(PadState::UP));
        let contrib = kb.take_aim_contribution(false, CameraPanMode::Hold, false).unwrap();
        assert_eq!(contrib.mark, MOUSE_LOOK_RECENTER);
        assert!(kb.mouse_bind(MouseBind::Right, false));
        let _ = kb.take_aim_contribution(false, CameraPanMode::Hold, false);

        // Dedicated Sprint bound to same key as R must NOT fire MLKR when suppress_sprint_overlap is true.
        let mut keys_sprint_r = Keys::default();
        keys_sprint_r.sprint = KeyBind::Key(KeyCode::KeyR);
        keys_sprint_r.r = KeyBind::Key(KeyCode::KeyR);
        kb.set_keys(keys_sprint_r);
        kb.key(PhysicalKey::Code(KeyCode::KeyR), true);
        let suppressed_contrib = kb.take_aim_contribution(true, CameraPanMode::Hold, false).unwrap();
        assert_eq!(suppressed_contrib.mark, MOUSE_LOOK, "dedicated sprint overlapping R must not recenter");
        kb.key(PhysicalKey::Code(KeyCode::KeyR), false);
        kb.set_keys(keys);

        // Scroll Down bound to Use Power (D-Down): holds D-Down for WHEEL_FRAMES ticks and
        // returns true so default D-Right power cycling does NOT double-trigger!
        assert!(kb.mouse_wheel_bind(MouseBind::WheelDown));
        for _ in 0..WHEEL_FRAMES {
            let btns = kb.state().buttons;
            assert!(btns.contains(PadState::DOWN));
            assert!(!btns.contains(PadState::RIGHT), "default WheelDown D-Right must not fire");
            kb.frame_done();
        }
        assert!(!kb.state().buttons.contains(PadState::DOWN));

        // Scroll Up bound to Sprint / Dodge: pulses sprint_held() for WHEEL_FRAMES ticks and
        // returns true so default D-Left does NOT fire!
        assert!(kb.mouse_wheel_bind(MouseBind::WheelUp));
        for _ in 0..WHEEL_FRAMES {
            assert!(kb.sprint_held());
            assert!(!kb.state().buttons.contains(PadState::LEFT));
            kb.frame_done();
        }
        assert!(!kb.sprint_held());
    }

    #[test]
    fn merge_aim_contributions_sums_deltas_and_preserves_highest_priority_mark() {
        // Mouse look + controller right-stick land look sum cleanly on the same frame.
        let mouse = Some(AimContribution { mark: MOUSE_LOOK, dx: 4.5, dy: -2.0, cam_dx: 1.0, cam_dy: -0.5 });
        let pad = Some(AimContribution { mark: MOUSE_LOOK_HOLD, dx: 3.0, dy: 1.5, cam_dx: 2.0, cam_dy: 1.25 });
        let merged = merge_aim_contributions(mouse, pad).unwrap();
        assert_eq!(merged.mark, MOUSE_LOOK_HOLD);
        assert!((merged.dx - 7.5).abs() < 1e-6);
        assert!((merged.dy - -0.5).abs() < 1e-6);
        assert!((merged.cam_dx - 3.0).abs() < 1e-6);
        assert!((merged.cam_dy - 0.75).abs() < 1e-6);

        // One-shot recenter from either source beats hold / plain look.
        let m_recenter = Some(AimContribution { mark: MOUSE_LOOK_RECENTER, dx: 1.0, dy: 0.0, ..Default::default() });
        let p_hold = Some(AimContribution { mark: MOUSE_LOOK_HOLD, dx: 2.0, dy: 3.0, ..Default::default() });
        let merged = merge_aim_contributions(m_recenter, p_hold).unwrap();
        assert_eq!(merged.mark, MOUSE_LOOK_RECENTER);
        assert_eq!((merged.dx, merged.dy), (3.0, 3.0));

        let m_look = Some(AimContribution { mark: MOUSE_LOOK, dx: -1.5, dy: 0.5, ..Default::default() });
        let p_center = Some(AimContribution { mark: MOUSE_LOOK_CENTER, dx: 0.0, dy: 0.0, ..Default::default() });
        let merged = merge_aim_contributions(m_look, p_center).unwrap();
        assert_eq!(merged.mark, MOUSE_LOOK_CENTER);
        assert_eq!((merged.dx, merged.dy), (-1.5, 0.5));

        // Air battle: MAMR beats MAM1 and sums reticle deltas.
        let m_air = Some(AimContribution { mark: MOUSE_AIM, dx: 5.0, dy: -3.0, ..Default::default() });
        let p_air = Some(AimContribution { mark: MOUSE_AIM_RECENTER, dx: -1.0, dy: 2.0, ..Default::default() });
        let merged = merge_aim_contributions(m_air, p_air).unwrap();
        assert_eq!(merged.mark, MOUSE_AIM_RECENTER);
        assert_eq!((merged.dx, merged.dy), (4.0, -1.0));

        // Writing merged contributions into mailbox accumulates untaken deltas (both reticle and
        // direct camera slots) and preserves pending one-shot marks until consumed by the guest.
        let mut mailbox = [0u32; 8];
        let mut untaken = 0u8;
        write_aim_mailbox(
            &mut mailbox,
            &mut untaken,
            Some(AimContribution { mark: MOUSE_LOOK_RECENTER, dx: 4.0, dy: -1.0, cam_dx: 1.5, cam_dy: -2.0 }),
        );
        assert_eq!(mailbox[0], MOUSE_LOOK_RECENTER);
        assert_eq!(f32::from_bits(mailbox[1]), 4.0);
        assert_eq!(f32::from_bits(mailbox[2]), -1.0);
        assert_eq!(f32::from_bits(mailbox[kiu_common::MAILBOX_FREE_CAM_DX_WORD]), 1.5);
        assert_eq!(f32::from_bits(mailbox[kiu_common::MAILBOX_FREE_CAM_DY_WORD]), -2.0);

        // Next host frame before guest consumes: MLKR is preserved and both channels add up.
        write_aim_mailbox(
            &mut mailbox,
            &mut untaken,
            Some(AimContribution { mark: MOUSE_LOOK, dx: 2.5, dy: 3.5, cam_dx: 0.5, cam_dy: 4.0 }),
        );
        assert_eq!(mailbox[0], MOUSE_LOOK_RECENTER);
        assert_eq!(f32::from_bits(mailbox[1]), 6.5);
        assert_eq!(f32::from_bits(mailbox[2]), 2.5);
        assert_eq!(f32::from_bits(mailbox[kiu_common::MAILBOX_FREE_CAM_DX_WORD]), 2.0);
        assert_eq!(f32::from_bits(mailbox[kiu_common::MAILBOX_FREE_CAM_DY_WORD]), 2.0);
    }

    #[test]
    fn menu_buttons_and_wheel_work_in_menus_and_do_not_bleed_into_aiming() {
        let mut kb = Keyboard::new(Keys::default());
        kb.set_aim(None);

        kb.set_menu_button(PadState::B, true);
        kb.set_menu_button(PadState::UP, true);
        let btns = kb.state().buttons;
        assert!(btns.contains(PadState::B));
        assert!(btns.contains(PadState::UP));

        // Entering aim mode suppresses menu_buttons so arrows/right-click/Back don't bleed into battle.
        kb.set_aim(Some(AimMode::Land));
        assert!(!kb.state().buttons.contains(PadState::B));
        assert!(!kb.state().buttons.contains(PadState::UP));

        // release() clears any latched menu_buttons before returning to menus.
        kb.release();
        kb.set_aim(None);
        assert!(!kb.state().buttons.contains(PadState::B));
        assert!(!kb.state().buttons.contains(PadState::UP));

        // Wheel scroll in menus pulses the requested navigation button for MENU_WHEEL_HOLD_FRAMES ticks.
        assert!(kb.menu_wheel_delta(PadState::UP, PadState::DOWN, -1.0));
        for _ in 0..MENU_WHEEL_HOLD_FRAMES {
            assert!(kb.state().buttons.contains(PadState::DOWN));
            kb.frame_done();
        }
        assert!(!kb.state().buttons.contains(PadState::DOWN));
    }

    #[test]
    fn right_click_default_drives_free_camera_pan_without_centering_or_firing() {
        let mut kb = Keyboard::new(Keys::default());
        kb.set_aim(Some(AimMode::Land));

        // Holding default Right Click (`Keys::default().free_camera`) emits MLKF directly without
        // centering, swinging behind Pit, Z-targeting, or firing, and routes deltas to cam_dx/dy.
        assert!(kb.mouse_bind(MouseBind::Right, true));
        assert!(!kb.state().buttons.intersects(PadState::L | PadState::R | PadState::UP));
        kb.aim_by(8.0, -4.0);
        let held = kb.take_aim_contribution(false, CameraPanMode::Hold, false).unwrap();
        assert_eq!(held.mark, MOUSE_LOOK_FREE);
        assert_eq!((held.dx, held.dy), (0.0, 0.0));
        assert_eq!((held.cam_dx, held.cam_dy), (8.0, -4.0));

        // Releasing returns cleanly to normal MOUSE_LOOK.
        assert!(kb.mouse_bind(MouseBind::Right, false));
        let released = kb.take_aim_contribution(false, CameraPanMode::Hold, false).unwrap();
        assert_eq!(released.mark, MOUSE_LOOK);

        // Default Middle Click drives Center Camera (`MLKC`).
        assert!(kb.mouse_bind(MouseBind::Middle, true));
        let centered = kb.take_aim_contribution(false, CameraPanMode::Hold, false).unwrap();
        assert_eq!(centered.mark, MOUSE_LOOK_CENTER);
        assert!(kb.mouse_bind(MouseBind::Middle, false));

        // Rebinding Free Camera Pan to Left Alt & Center Camera to V works from keyboard keys,
        // and Right Click is now unbound.
        let mut custom = Keys::default();
        custom.rebind(24, KeyBind::Key(KeyCode::AltLeft));
        custom.rebind(25, KeyBind::Key(KeyCode::KeyV));
        kb.set_keys(custom);
        kb.set_aim(Some(AimMode::Land));
        assert!(!kb.mouse_bind(MouseBind::Right, true));
        kb.key(PhysicalKey::Code(KeyCode::AltLeft), true);
        assert_eq!(kb.take_aim_contribution(false, CameraPanMode::Hold, false).unwrap().mark, MOUSE_LOOK_FREE);
        kb.key(PhysicalKey::Code(KeyCode::AltLeft), false);
        kb.key(PhysicalKey::Code(KeyCode::KeyV), true);
        assert_eq!(kb.take_aim_contribution(false, CameraPanMode::Hold, false).unwrap().mark, MOUSE_LOOK_CENTER);
        kb.key(PhysicalKey::Code(KeyCode::KeyV), false);

        // Toggle mode: tapping Right Click (via custom Alt) toggles MLKF on/off cleanly, and
        // leaving Land / entering Air resets the toggle.
        kb.key(PhysicalKey::Code(KeyCode::AltLeft), true);
        assert_eq!(kb.take_aim_contribution(false, CameraPanMode::Toggle, false).unwrap().mark, MOUSE_LOOK_FREE);
        kb.key(PhysicalKey::Code(KeyCode::AltLeft), false);
        kb.aim_by(6.0, 3.0);
        let latched = kb.take_aim_contribution(false, CameraPanMode::Toggle, false).unwrap();
        assert_eq!(latched.mark, MOUSE_LOOK_FREE);
        assert_eq!((latched.cam_dx, latched.cam_dy), (6.0, 3.0));
        kb.key(PhysicalKey::Code(KeyCode::AltLeft), true);
        kb.key(PhysicalKey::Code(KeyCode::AltLeft), false);
        assert_eq!(kb.take_aim_contribution(false, CameraPanMode::Toggle, false).unwrap().mark, MOUSE_LOOK);

        // Switching mid-battle from Toggle/Hold into AlwaysOn emits a one-shot reticle center
        // while routing mouse deltas directly to the camera, then steady-state MLKF thereafter.
        kb.aim_by(-5.0, 4.0);
        let switch_to_always = kb.take_aim_contribution(false, CameraPanMode::AlwaysOn, false).unwrap();
        assert_eq!(switch_to_always.mark, MOUSE_RETICLE_CENTER);
        assert_eq!((switch_to_always.dx, switch_to_always.dy), (0.0, 0.0));
        assert_eq!((switch_to_always.cam_dx, switch_to_always.cam_dy), (-5.0, 4.0));

        kb.aim_by(-3.0, 2.0);
        let always = kb.take_aim_contribution(false, CameraPanMode::AlwaysOn, false).unwrap();
        assert_eq!(always.mark, MOUSE_LOOK_FREE);
        assert_eq!((always.dx, always.dy), (0.0, 0.0));
        assert_eq!((always.cam_dx, always.cam_dy), (-3.0, 2.0));

        // In Air Battle, Free Camera Pan modes leave normal MOUSE_AIM untouched (no recenter/fire).
        kb.game_mode(GAME_FLYING);
        kb.set_aim(Some(AimMode::Air));
        kb.key(PhysicalKey::Code(KeyCode::AltLeft), true);
        let air = kb.take_aim_contribution(false, CameraPanMode::AlwaysOn, false).unwrap();
        assert_eq!(air.mark, MOUSE_AIM);
        assert_eq!((air.cam_dx, air.cam_dy), (0.0, 0.0));
    }

    #[test]
    fn strip_ztarget_for_multiplayer_downgrades_lock_on_marks_only() {
        let recenter = strip_ztarget_for_multiplayer(Some(AimContribution {
            mark: MOUSE_LOOK_RECENTER,
            dx: 2.0,
            dy: -1.0,
            cam_dx: 0.0,
            cam_dy: 0.0,
        }))
        .unwrap();
        assert_eq!(recenter.mark, MOUSE_LOOK_CENTER);
        assert_eq!((recenter.dx, recenter.dy), (2.0, -1.0));

        let hold = strip_ztarget_for_multiplayer(Some(AimContribution {
            mark: MOUSE_LOOK_HOLD,
            dx: 1.0,
            dy: 3.0,
            cam_dx: 0.0,
            cam_dy: 0.0,
        }))
        .unwrap();
        assert_eq!(hold.mark, MOUSE_LOOK);

        for unchanged in [MOUSE_LOOK, MOUSE_LOOK_CENTER, MOUSE_RETICLE_CENTER, MOUSE_AIM] {
            let out = strip_ztarget_for_multiplayer(Some(AimContribution {
                mark: unchanged,
                dx: 0.0,
                dy: 0.0,
                cam_dx: 0.0,
                cam_dy: 0.0,
            }))
            .unwrap();
            assert_eq!(out.mark, unchanged);
        }

        let mut mailbox = [MOUSE_LOOK_RECENTER, 0, 0];
        clear_stale_ztarget_mailbox(&mut mailbox);
        assert_eq!(mailbox[0], MOUSE_LOOK);
        mailbox[0] = MOUSE_LOOK_HOLD;
        clear_stale_ztarget_mailbox(&mut mailbox);
        assert_eq!(mailbox[0], MOUSE_LOOK);
        mailbox[0] = MOUSE_LOOK_CENTER;
        clear_stale_ztarget_mailbox(&mut mailbox);
        assert_eq!(mailbox[0], MOUSE_LOOK_CENTER);
    }

    #[test]
    fn air_manual_barrel_roll_suppresses_flicks_triggers_once_and_preserves_land_toggle() {
        let mut sc = SprintController::default();
        let mut word = 0u32;

        // Latch ToggleButton sprint on foot first so we can verify Air Battle preserves it.
        assert_eq!(sc.step(SprintMode::ToggleButton, true, true, true, &mut word), Some(true));
        assert!(sc.is_toggled());
        sc.step(SprintMode::ToggleButton, true, false, true, &mut word);

        // Enter Air Battle with manual barrel roll enabled and button released:
        // stick-reversal rolls are suppressed via dedicated Air bits, no trigger
        // is emitted yet, and Land toggle stays latched.
        sc.step_air_barrel_roll(true, false, false, &mut word);
        assert_eq!(word, kiu_common::SPRINT_FLAG_AIR_SUPPRESS_ROLL);
        assert!(sc.is_toggled());

        // Pressing Sprint / Dodge emits AIR_TRIGGER_ROLL alongside AIR_SUPPRESS_ROLL
        // and stays buffered for 10 frames even if a non-rolling Air state sets CONSUMED.
        sc.step_air_barrel_roll(true, true, true, &mut word);
        assert_eq!(
            word,
            kiu_common::SPRINT_FLAG_AIR_SUPPRESS_ROLL | kiu_common::SPRINT_FLAG_AIR_TRIGGER_ROLL
        );
        word |= kiu_common::SPRINT_FLAG_AIR_ROLL_CONSUMED;
        for _ in 0..9 {
            sc.step_air_barrel_roll(true, true, false, &mut word);
            assert_eq!(
                word,
                kiu_common::SPRINT_FLAG_AIR_SUPPRESS_ROLL | kiu_common::SPRINT_FLAG_AIR_TRIGGER_ROLL
            );
        }
        // After the 10-frame buffer expires, holding the button does NOT re-trigger.
        sc.step_air_barrel_roll(true, true, false, &mut word);
        assert_eq!(word, kiu_common::SPRINT_FLAG_AIR_SUPPRESS_ROLL);

        // Releasing and pressing again triggers a fresh barrel roll cleanly.
        sc.step_air_barrel_roll(true, false, false, &mut word);
        assert_eq!(word, kiu_common::SPRINT_FLAG_AIR_SUPPRESS_ROLL);
        sc.step_air_barrel_roll(true, true, true, &mut word);
        assert_eq!(
            word,
            kiu_common::SPRINT_FLAG_AIR_SUPPRESS_ROLL | kiu_common::SPRINT_FLAG_AIR_TRIGGER_ROLL
        );

        // Turning manual barrel roll off clears the mailbox word cleanly.
        sc.step_air_barrel_roll(false, false, false, &mut word);
        assert_eq!(word, 0);
        assert!(sc.is_toggled());

        // Keyboard with Classic Land sprint + Air Manual Barrel Roll does not slow Left Shift to 0.5x walk,
        // and a fast press+release between frames is preserved by `take_sprint_press()`.
        let mut kb = Keyboard::new(Keys::default());
        kb.set_sprint_mode(SprintMode::Classic);
        kb.set_air_manual_barrel_roll(true);
        kb.key(PhysicalKey::Code(KeyCode::KeyA), true);
        kb.key(PhysicalKey::Code(KeyCode::ShiftLeft), true);
        let st = kb.state_for(true);
        assert_eq!(st.circle_x, -1.0);
        assert!(kb.sprint_held());
        kb.key(PhysicalKey::Code(KeyCode::ShiftLeft), false);
        assert!(!kb.sprint_held());
        assert!(kb.take_sprint_press(), "fast Shift tap between frames must latch");
        assert!(!kb.take_sprint_press(), "latch drains once consumed");
        sc.step_air_barrel_roll(true, false, true, &mut word);
        assert_ne!(word & kiu_common::SPRINT_FLAG_AIR_TRIGGER_ROLL, 0);
    }

    #[test]
    fn release_clears_menu_cancel_touch_and_binds_across_aim_transitions() {
        let mut kb = Keyboard::new(Keys::default());

        // Press RMB menu cancel (B) and LMB bottom-screen touch while on a menu (not aiming).
        kb.set_menu_button(PadState::B, true);
        kb.touch(Some((160, 120)));
        let menu_st = kb.state();
        assert!(menu_st.buttons.contains(PadState::B));
        assert_eq!(menu_st.touch, Some((160, 120)));

        // Transition into aiming mid-click (e.g., exiting Pause back to battle before mouse-up).
        kb.set_aim(Some(AimMode::Land));
        // Unconditional release clears menu_buttons and touch even while aiming is active.
        kb.set_menu_button(PadState::B, false);
        kb.touch(None);
        kb.mouse_bind(MouseBind::Left, false);
        kb.mouse_bind(MouseBind::Right, false);

        // Returning to the next menu must NOT see a stuck B press or stuck bottom-screen touch.
        kb.set_aim(None);
        let next_menu_st = kb.state();
        assert!(!next_menu_st.buttons.contains(PadState::B));
        assert_eq!(next_menu_st.touch, None);

        // `clear_menu_buttons()` also clears held menu buttons cleanly on aim entry.
        kb.set_menu_button(PadState::B, true);
        assert!(kb.state().buttons.contains(PadState::B));
        kb.clear_menu_buttons();
        assert!(!kb.state().buttons.contains(PadState::B));
    }

    #[test]
    fn multi_key_combos_shadow_single_binds_and_prevent_tail_misfire() {
        use crate::settings::ModifierKey;

        let keys = Keys {
            // Bare E = D-Right, Shift + E = R, Q + E = A, Ctrl + WheelUp = X, Bare WheelUp = UP,
            // MouseBack + G = B (MouseBack is unbound singly!).
            right: KeyBind::Key(KeyCode::KeyE),
            left: KeyBind::Key(KeyCode::KeyQ),
            r: KeyBind::combo([InputAtom::Mod(ModifierKey::Shift), InputAtom::Key(KeyCode::KeyE)]),
            a: KeyBind::combo([InputAtom::Key(KeyCode::KeyQ), InputAtom::Key(KeyCode::KeyE)]),
            x: KeyBind::combo([InputAtom::Mod(ModifierKey::Ctrl), InputAtom::Mouse(MouseBind::WheelUp)]),
            up: KeyBind::Mouse(MouseBind::WheelUp),
            b: KeyBind::combo([InputAtom::Mouse(MouseBind::Back), InputAtom::Key(KeyCode::KeyG)]),
            camera_zoom_in: KeyBind::combo([
                InputAtom::Mod(ModifierKey::Ctrl),
                InputAtom::Key(KeyCode::Equal),
            ]),
            ..Keys::default()
        };
        let mut kb = Keyboard::new(keys);
        kb.set_sprint_mode(SprintMode::HoldButton);
        kb.set_zoom_context(true);

        // 1. Shift + E activates R and shadows bare E (D-Right).
        kb.key(PhysicalKey::Code(KeyCode::ShiftLeft), true);
        kb.key(PhysicalKey::Code(KeyCode::KeyE), true);
        assert!(kb.state().buttons.contains(PadState::R));
        assert!(!kb.state().buttons.contains(PadState::RIGHT), "Shift+E must shadow bare E");

        // Releasing Shift BEFORE E releases R and must NOT misfire bare E while E is still held!
        kb.key(PhysicalKey::Code(KeyCode::ShiftLeft), false);
        assert!(!kb.state().buttons.contains(PadState::R));
        assert!(!kb.state().buttons.contains(PadState::RIGHT), "releasing modifier first must not misfire E");

        // Once E is released and tapped fresh, bare E fires D-Right normally.
        kb.key(PhysicalKey::Code(KeyCode::KeyE), false);
        kb.key(PhysicalKey::Code(KeyCode::KeyE), true);
        assert!(kb.state().buttons.contains(PadState::RIGHT));
        kb.key(PhysicalKey::Code(KeyCode::KeyE), false);
        assert!(!kb.state().buttons.contains(PadState::RIGHT));

        // 2. Non-modifier chord Q + E activates A and suppresses both Q and E, with no tail misfire.
        kb.key(PhysicalKey::Code(KeyCode::KeyQ), true);
        assert!(kb.state().buttons.contains(PadState::LEFT));
        kb.key(PhysicalKey::Code(KeyCode::KeyE), true);
        assert!(kb.state().buttons.contains(PadState::A));
        assert!(!kb.state().buttons.contains(PadState::LEFT));
        assert!(!kb.state().buttons.contains(PadState::RIGHT));
        kb.key(PhysicalKey::Code(KeyCode::KeyQ), false);
        assert!(!kb.state().buttons.contains(PadState::A));
        assert!(!kb.state().buttons.contains(PadState::RIGHT));
        kb.key(PhysicalKey::Code(KeyCode::KeyE), false);

        // 3. Holding W (Move Forward) while pressing Ctrl + Equal (Zoom In) keeps Pit moving forward.
        kb.key(PhysicalKey::Code(KeyCode::KeyW), true);
        kb.key(PhysicalKey::Code(KeyCode::ControlLeft), true);
        kb.key(PhysicalKey::Code(KeyCode::Equal), true);
        assert_eq!(kb.state().circle_y, 1.0);
        kb.key(PhysicalKey::Code(KeyCode::Equal), false);
        kb.key(PhysicalKey::Code(KeyCode::ControlLeft), false);
        kb.key(PhysicalKey::Code(KeyCode::KeyW), false);

        // 4. Wheel combo Ctrl + WheelUp fires X (even with Right Ctrl) and shadows bare WheelUp (UP).
        kb.key(PhysicalKey::Code(KeyCode::ControlRight), true);
        assert!(kb.mouse_wheel_bind(MouseBind::WheelUp));
        assert!(kb.state().buttons.contains(PadState::X));
        assert!(!kb.state().buttons.contains(PadState::UP));
        for _ in 0..WHEEL_FRAMES {
            kb.frame_done();
        }
        kb.key(PhysicalKey::Code(KeyCode::ControlRight), false);
        // Bare WheelUp without Ctrl fires UP cleanly.
        assert!(kb.mouse_wheel_bind(MouseBind::WheelUp));
        assert!(kb.state().buttons.contains(PadState::UP));
        assert!(!kb.state().buttons.contains(PadState::X));
        for _ in 0..WHEEL_FRAMES {
            kb.frame_done();
        }

        // 5. Mouse button + key combo works even when the mouse button is unbound singly.
        assert!(!kb.mouse_bind(MouseBind::Back, true));
        kb.key(PhysicalKey::Code(KeyCode::KeyG), true);
        assert!(kb.state().buttons.contains(PadState::B));
        kb.key(PhysicalKey::Code(KeyCode::KeyG), false);
        assert!(!kb.state().buttons.contains(PadState::B));
        kb.mouse_bind(MouseBind::Back, false);
    }

    #[test]
    fn menu_hover_tracker_stationary_mouse_never_fights_keyboard_or_gamepad_nav() {
        let mut tracker = MenuHoverTracker::default();
        assert_eq!(tracker.mailbox_word(true, false, true), 0);

        // Moving onto a menu button activates hover with seq = 1.
        tracker.on_pointer_move(Some((160, 130)));
        let w1 = kiu_common::unpack_menu_hover(tracker.mailbox_word(true, false, true));
        assert!(w1.active);
        assert!(!w1.clicking);
        assert!(w1.frontend_safe);
        assert_eq!((w1.x, w1.y, w1.seq), (160, 130, 1));

        // Re-reporting the exact same coordinate (stationary mouse) does NOT advance seq.
        tracker.on_pointer_move(Some((160, 130)));
        let w_same = kiu_common::unpack_menu_hover(tracker.mailbox_word(true, false, true));
        assert_eq!(w_same.seq, 1);

        // Keyboard / gamepad / scroll-wheel nav suppresses stationary hover immediately.
        tracker.on_non_mouse_nav();
        assert_eq!(tracker.mailbox_word(true, false, true), 0);

        // Moving the mouse again (even on the exact same button pixel!) re-enables with a fresh seq.
        tracker.on_pointer_move(Some((160, 130)));
        let w2 = kiu_common::unpack_menu_hover(tracker.mailbox_word(true, false, true));
        assert!(w2.active);
        assert_eq!(w2.seq, 2);

        // Clicking flags MENU_HOVER_FLAG_CLICKING so guest hover never interferes with click confirm.
        let w_click = kiu_common::unpack_menu_hover(tracker.mailbox_word(true, true, true));
        assert!(w_click.active && w_click.clicking);

        // Moving off the bottom screen (empty space) clears active hover cleanly.
        tracker.on_pointer_move(None);
        assert_eq!(tracker.mailbox_word(true, false, true), 0);

        // Ineligible contexts (battle, overlay, hidden pause) always emit 0.
        tracker.on_pointer_move(Some((120, 60)));
        assert_eq!(tracker.mailbox_word(false, false, true), 0);
    }

    #[test]
    fn menu_wheel_nav_steps_cleanly_without_double_skip_or_dropped_ticks() {
        let mut kb = Keyboard::new(Keys::default());

        // Single notch down: 2 frames ON (one full 30 Hz KIU tick), then cleanly OFF.
        assert!(kb.menu_wheel_delta(PadState::LEFT, PadState::RIGHT, -1.0));
        assert!(kb.state().buttons.contains(PadState::RIGHT));
        kb.frame_done();
        assert!(kb.state().buttons.contains(PadState::RIGHT));
        kb.frame_done();
        assert!(!kb.state().buttons.contains(PadState::RIGHT));

        // 3 rapid notches in one burst: emit 3 discrete pulses separated by release gaps (never merged!).
        let mut nav = MenuWheelNav::default();
        assert!(nav.push(PadState::UP, PadState::DOWN, -1.0));
        assert!(nav.push(PadState::UP, PadState::DOWN, -1.0));
        assert!(nav.push(PadState::UP, PadState::DOWN, -1.0));
        let mut rising_edges = 0u32;
        let mut prev_down = false;
        for _ in 0..20 {
            let down = nav.active_button().contains(PadState::DOWN);
            if down && !prev_down {
                rising_edges += 1;
            }
            prev_down = down;
            nav.frame_done();
        }
        assert_eq!(rising_edges, 3, "3 rapid wheel ticks must produce 3 discrete rising edges");

        // Fractional trackpad pixel deltas accumulate until a full step is reached.
        let mut px_nav = MenuWheelNav::default();
        assert!(!px_nav.push(PadState::UP, PadState::DOWN, 12.0 / MENU_WHEEL_PIXELS_PER_STEP));
        assert!(!px_nav.push(PadState::UP, PadState::DOWN, 12.0 / MENU_WHEEL_PIXELS_PER_STEP));
        assert!(px_nav.push(PadState::UP, PadState::DOWN, 12.0 / MENU_WHEEL_PIXELS_PER_STEP));
        assert_eq!(px_nav.active_button(), PadState::UP);

        // Instant direction reversal cancels opposite queued steps cleanly.
        assert!(px_nav.push(PadState::UP, PadState::DOWN, -1.0));
        assert!(px_nav.active_button().is_empty(), "reversal inserts release gap first");
        for _ in 0..MENU_WHEEL_GAP_FRAMES {
            px_nav.frame_done();
        }
        assert_eq!(px_nav.active_button(), PadState::DOWN);

        // Entering battle aim immediately clears queued menu wheel navigation.
        for _ in 0..MENU_WHEEL_GAP_FRAMES {
            kb.frame_done();
        }
        kb.menu_wheel_delta(PadState::UP, PadState::DOWN, -2.0);
        assert!(kb.state().buttons.contains(PadState::DOWN));
        kb.set_aim(Some(AimMode::Land));
        assert!(!kb.state().buttons.contains(PadState::DOWN));
        assert!(!kb.menu_wheel_delta(PadState::UP, PadState::DOWN, -1.0));
    }

    #[test]
    fn menu_wheel_gate_and_axes_protect_battle_and_scroll_wheel_zoom() {
        // Menus (not in battle, not aiming, no overlays): allowed.
        assert!(can_menu_wheel_navigate(true, false, false, false, false));
        // Land/Air Battle (even on gamepad when keyboard_aiming == false!): MUST NOT hijack zoom/battle!
        assert!(!can_menu_wheel_navigate(true, false, false, false, true));
        // Active mouse aim: MUST NOT hijack power cycling / zoom!
        assert!(!can_menu_wheel_navigate(true, false, false, true, false));
        // Touch overlay visible or Zakuro menu open: MUST NOT bleed into KIU!
        assert!(!can_menu_wheel_navigate(true, false, true, false, false));
        assert!(!can_menu_wheel_navigate(true, true, false, false, false));
        // Non-KIU title: disabled.
        assert!(!can_menu_wheel_navigate(false, false, false, false, false));

        // Horizontal ribbons map to LEFT/RIGHT; vertical lists & Pause map to UP/DOWN.
        assert_eq!(menu_wheel_axes(zakuro_gpu::ScreenLayout::ChapterSelect), (PadState::LEFT, PadState::RIGHT));
        assert_eq!(menu_wheel_axes(zakuro_gpu::ScreenLayout::FileSelect), (PadState::LEFT, PadState::RIGHT));
        assert_eq!(menu_wheel_axes(zakuro_gpu::ScreenLayout::WeaponSelect), (PadState::UP, PadState::DOWN));
        assert_eq!(menu_wheel_axes(zakuro_gpu::ScreenLayout::Pause), (PadState::UP, PadState::DOWN));
        assert_eq!(menu_wheel_axes(zakuro_gpu::ScreenLayout::FiendsCauldron), (PadState::UP, PadState::DOWN));
        assert_eq!(menu_wheel_axes(zakuro_gpu::ScreenLayout::LargeTop), (PadState::UP, PadState::DOWN));
    }

    #[test]
    fn menu_hover_respects_2d_sbs_and_half_sbs_pointer_unmapping() {
        use zakuro_gpu::{stereo_unmap_pointer, ScreenLayout, Stereo, StereoMode};
        let top_w = zakuro_gpu::backend::TOP_WIDTH;
        let layout = ScreenLayout::ChapterSelect;
        let u = 0.55_f32;
        let v = 0.72_f32;

        // 2D 1920x1080 reference
        let base_pt = kiu_common::touch_on_bottom(1920, 1080, top_w, false, layout, 0, 0, u * 1920.0, v * 1080.0)
            .expect("2D hit");
        let mut t_2d = MenuHoverTracker::default();
        t_2d.on_pointer_move(Some(base_pt));
        let m_2d = kiu_common::unpack_menu_hover(t_2d.mailbox_word(true, false, true));

        // Full SBS 3840x1080 (both left and right eyes)
        let sbs = Stereo { mode: StereoMode::SideBySide, swap: false };
        for eye_x in [0.0_f32, 1920.0] {
            let (ew, eh, ex, ey) = stereo_unmap_pointer(3840, 1080, sbs, eye_x + u * 1920.0, v * 1080.0);
            let pt = kiu_common::touch_on_bottom(ew, eh, top_w, false, layout, 0, 0, ex, ey).expect("SBS hit");
            let mut t = MenuHoverTracker::default();
            t.on_pointer_move(Some(pt));
            let m = kiu_common::unpack_menu_hover(t.mailbox_word(true, false, true));
            assert_eq!((m.x, m.y), (m_2d.x, m_2d.y), "SBS hover must match 2D exactly");
        }

        // Half-SBS 1920x1080 (both left and right eyes)
        let hsbs = Stereo { mode: StereoMode::HalfSideBySide, swap: false };
        for eye_x in [0.0_f32, 960.0] {
            let (ew, eh, ex, ey) = stereo_unmap_pointer(1920, 1080, hsbs, eye_x + u * 960.0, v * 1080.0);
            let pt = kiu_common::touch_on_bottom(ew, eh, top_w, false, layout, 0, 0, ex, ey).expect("Half-SBS hit");
        let mut t = MenuHoverTracker::default();
        t.on_pointer_move(Some(pt));
        let m = kiu_common::unpack_menu_hover(t.mailbox_word(true, false, true));
        assert_eq!((m.x, m.y), (m_2d.x, m_2d.y), "Half-SBS hover must match 2D exactly");
        }
    }

    #[test]
    fn sprint_step_preserves_tap_dodge_consumed_so_dodge_fires_once() {
        let mut sc = SprintController::default();
        let mut word = 0u32;

        // Frame 1: press Tap Dodge in Classic mode on foot -> SPRINT_FLAG_TAP_DODGE set.
        sc.step(SprintMode::Classic, true, false, false, &mut word);
        sc.step_tap_dodge(true, true, true, &mut word);
        assert_ne!(word & kiu_common::SPRINT_FLAG_TAP_DODGE, 0);

        // Guest override consumes Tap Dodge on Tick 1.
        word |= kiu_common::SPRINT_FLAG_TAP_DODGE_CONSUMED;

        // Frame 2: `step()` runs before `step_tap_dodge()` and must preserve CONSUMED
        // so `step_tap_dodge()` immediately cancels the remaining TTL buffer.
        sc.step(SprintMode::Classic, true, false, false, &mut word);
        sc.step_tap_dodge(true, true, false, &mut word);
        assert_eq!(word & kiu_common::SPRINT_FLAG_TAP_DODGE, 0, "must not re-fire after guest consumed");
        assert_eq!(word & kiu_common::SPRINT_FLAG_TAP_DODGE_CONSUMED, 0, "consumed ack must be cleared");

        // Fast press+release between frames still fires via `dodge_pressed = true`.
        sc.step_tap_dodge(true, false, true, &mut word);
        assert_ne!(word & kiu_common::SPRINT_FLAG_TAP_DODGE, 0);

        // Off-foot (e.g. Air Battle), Tap Dodge stays inactive (Air uses Barrel Roll).
        sc.step_tap_dodge(false, false, false, &mut word);
        sc.step_tap_dodge(false, true, true, &mut word);
        assert_eq!(word & kiu_common::SPRINT_FLAG_TAP_DODGE, 0);
    }

    #[test]
    fn idol_toss_play_coin_pulse_behavior() {
        let mut pulse = IdolTossPlayCoinPulse::default();
        let coin_touch = Some(kiu_common::IDOL_TOSS_PLAY_COIN_TOUCH);

        // Outside Idol Toss: does nothing, does not strip buttons or inject touch.
        let mut inp = InputState { buttons: PadState::X | PadState::A, touch: Some((10, 20)), ..Default::default() };
        pulse.step(false, true, true, PadState::X, PadState::X, &mut inp);
        assert_eq!(inp.buttons, PadState::X | PadState::A);
        assert_eq!(inp.touch, Some((10, 20)));

        // Button held across entry: seeds held state, strips bit, does NOT fire on frame 1.
        let mut inp = InputState { buttons: PadState::X | PadState::A, ..Default::default() };
        pulse.step(true, true, false, PadState::X, PadState::Y, &mut inp);
        assert_eq!(inp.buttons, PadState::A);
        assert_eq!(inp.touch, None);

        // Release then press on pad: lift frame (None), then 3 frames of Play Coin touch, then stops.
        let mut inp = InputState::default();
        pulse.step(true, false, false, PadState::X, PadState::Y, &mut inp);
        assert_eq!(inp.touch, None);

        let mut seen_touches = Vec::new();
        for frame in 0..5 {
            let mut inp = InputState {
                buttons: PadState::X | PadState::B,
                touch: Some((99, 99)),
                ..Default::default()
            };
            pulse.step(true, frame == 0, false, PadState::X, PadState::Y, &mut inp);
            assert_eq!(
                inp.buttons,
                if frame == 0 { PadState::B } else { PadState::X | PadState::B },
                "frame {frame} button stripping mismatch"
            );
            seen_touches.push(inp.touch);
        }
        assert_eq!(
            seen_touches,
            vec![None, coin_touch, coin_touch, coin_touch, Some((99, 99))]
        );

        // Keyboard rising edge strips kb_mask only and emits the same pulse sequence.
        let mut inp = InputState { buttons: PadState::Y | PadState::A, ..Default::default() };
        pulse.step(true, false, true, PadState::X, PadState::Y, &mut inp);
        assert_eq!(inp.buttons, PadState::A);
        assert_eq!(inp.touch, None); // lift frame

        // Leaving Idol Toss mid-pulse immediately cancels remaining frames.
        let mut inp = InputState { buttons: PadState::Y, touch: Some((5, 5)), ..Default::default() };
        pulse.step(false, false, false, PadState::X, PadState::Y, &mut inp);
        assert_eq!(inp.buttons, PadState::Y);
        assert_eq!(inp.touch, Some((5, 5)));

        // Re-entering Idol Toss with nothing held does not emit leftover touch.
        let mut inp = InputState::default();
        pulse.step(true, false, false, PadState::X, PadState::Y, &mut inp);
        assert_eq!(inp.touch, None);
    }
}
