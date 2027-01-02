//! Built-in native guest function overrides for Kid Icarus: Uprising
//! (USA `0004000000030100`, `.text` hash `0xD6E028C6175A2B07` and
//! Europe `0004000000030200`, `.text` hash `0xE637090B0A67D52D`).
//!
//! Tracks all 8 KIU control, camera, widescreen, sprint/dodge, reposition-dash,
//! 3D reticle scaling, and Air Battle manual barrel roll patches directly in git
//! (parametrized at compile time over [`KiuRegion`]):
//! 1. `fn_on_foot_mode` & `fn_flying_mode` — On-foot vs air-battle mode reporting (`MAILBOX + 12`).
//! 2. `fn_air_reticle_keep` & `fn_air_reticle_delta` — Air-battle right-stick / gyro reticle delta,
//!    rail-center recenter, and reticle/camera-pan widescreen aspect sync (`cam_mgr + 0x2BC`).
//! 3. `fn_land_camera` — On-foot / vehicle camera right-stick + gyro look, Z-target closest enemy
//!    on `R` / `L3` (tap to snap, hold to track + gyro ratchet), and behind-Pit recenter fallback.
//! 4. `fn_cam_proj_matrix`, `fn_cam_frustum`, `fn_cam_aspect_ratio` — Native 16:9 / 21:9 widescreen
//!    3D projection, frustum culling, and camera aspect sync (`nw::gfx::Camera::GetProjectionMatrix`,
//!    `GetFrustum`, `GetAspectRatio`), updating `PerspectiveProjection.aspect` (`+0x14`) live
//!    for top-screen cameras while leaving bottom-screen (`4:3`) and shadow-map (`1:1`) cameras untouched.
//! 5. `fn_sprint_flick` & `fn_sprint_exit` — Optional dedicated Sprint / Dodge button mode (`MAILBOX + 16`):
//!    suppresses accidental Circle Pad stick-flick dashes while walking and triggers / releases
//!    Pit's native KIU dash + sprint state cleanly on button press / release.
//! 6. `fn_reposition_dash` — Keeps Pit's ground reticle-active flag (`[fighter_state + 0x94] & 0x10`)
//!    set while on-foot mouse/controller aiming (`MLK1` et al.) is active without physical
//!    bottom-screen touch, restoring KIU's native close-range blue reposition dash (`StAround`).
//! 7. `fn_reticle_visual_transform` — Scales KIU's 3D perspective-projected reticle model
//!    (`ReticleVisual::UpdateTransform`) cleanly across Land, Air, Vehicle, Melee, and Sniper modes.
//! 8. `fn_air_barrel_roll` — Optional manual Air Battle barrel roll (`MAILBOX + 16`, `SPRINT_FLAG_AIR_*`):
//!    suppresses KIU's native 120-degree stick-reversal detector in `StGlide`/`StAirShootWait`
//!    (`0x004E3774` USA / `0x004E3844` EUR) and triggers a crisp native barrel roll in the
//!    currently held movement direction when the Sprint / Dodge binding is pressed.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use recomp_abi::{Context, EXIT_UNWIND};

use zakuro_aot::runtime::{mem_read16, mem_read32, mem_read8, mem_write16, mem_write32, mem_write8};
use zakuro_aot::{AotExecContext, CompileOptions, OverrideFn, PluginState};

use crate::hints::{
    is_kiu_program_id, KIU_EUR_PROGRAM_ID, KIU_EUR_TEXT_HASH, KIU_JPN_PROGRAM_ID,
    KIU_USA_PROGRAM_ID, KIU_USA_TEXT_HASH,
};
use crate::{
    unpack_menu_hover, MenuHoverMailbox, MAILBOX_MENU_HOVER_WORD, SPRINT_FLAG_ACTIVE,
    SPRINT_FLAG_AIR_ROLL_CONSUMED, SPRINT_FLAG_AIR_SUPPRESS_ROLL, SPRINT_FLAG_AIR_TRIGGER_ROLL,
    SPRINT_FLAG_CONSUMED, SPRINT_FLAG_SUPPRESS_FLICK, SPRINT_FLAG_TAP_DODGE,
    SPRINT_FLAG_TAP_DODGE_CONSUMED, SPRINT_FLAG_TRIGGER_DASH,
};

/// Classic 4:3 CRT aspect ratio (`320 / 240`).
pub const CLASSIC_4X3_ASPECT: f32 = 4.0 / 3.0;
/// Native 16:10 widescreen aspect ratio (Steam Deck / 16:10 laptops).
pub const WIDE_16X10_ASPECT: f32 = 16.0 / 10.0;
/// Original 3DS top-screen aspect ratio (`400 / 240 = 5:3`).
pub const CONSOLE_ASPECT: f32 = 400.0 / 240.0;
/// Native 16:9 widescreen aspect ratio.
pub const WIDE_16X9_ASPECT: f32 = 16.0 / 9.0;
/// Native 21:9 ultrawide aspect ratio.
pub const WIDE_21X9_ASPECT: f32 = 21.0 / 9.0;

/// Minimum and maximum on-foot camera boom distance multipliers (`1.0` = vanilla KIU).
pub const LAND_CAMERA_DISTANCE_MIN: f32 = 0.75;
pub const LAND_CAMERA_DISTANCE_MAX: f32 = 1.75;
/// Minimum and maximum additive on-foot vertical FOV offset in degrees (`0.0` = vanilla KIU).
pub const LAND_FOV_OFFSET_MIN_DEG: f32 = -10.0;
pub const LAND_FOV_OFFSET_MAX_DEG: f32 = 30.0;
/// Minimum and maximum battle 3D targeting reticle scale multipliers (`1.0` = vanilla KIU).
pub const RETICLE_SCALE_MIN: f32 = 0.50;
pub const RETICLE_SCALE_MAX: f32 = 1.50;

const LAND_VFOV_MIN_RAD: f32 = 25.0 * std::f32::consts::PI / 180.0;
const LAND_VFOV_MAX_RAD: f32 = 85.0 * std::f32::consts::PI / 180.0;
const LAND_DIST_MIN_UNITS: f32 = 2.0;
const LAND_DIST_MAX_UNITS: f32 = 120.0;

static TARGET_ASPECT_BITS: AtomicU32 = AtomicU32::new(CONSOLE_ASPECT.to_bits());
static EXPAND_LAND_PITCH: AtomicBool = AtomicBool::new(true);
static REPOSITION_DASH_LOCK_ON_ONLY: AtomicBool = AtomicBool::new(false);
static MULTIPLAYER_ACTIVE: AtomicBool = AtomicBool::new(false);
static DIALOG_ACTIVE_TICKS: AtomicU32 = AtomicU32::new(0);
static LAND_CAMERA_DISTANCE_BITS: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static LAND_FOV_OFFSET_DEG_BITS: AtomicU32 = AtomicU32::new(0.0_f32.to_bits());
static RETICLE_SCALE_BITS: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());

/// Sets the live battle 3D targeting reticle scale multiplier (`0.50..=1.50`, `1.0` default).
pub fn set_reticle_scale(scale: f32) {
    let clamped = if scale.is_finite() {
        scale.clamp(RETICLE_SCALE_MIN, RETICLE_SCALE_MAX)
    } else {
        1.0
    };
    RETICLE_SCALE_BITS.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Returns the active battle 3D targeting reticle scale multiplier (`0.50..=1.50`).
#[inline]
pub fn reticle_scale() -> f32 {
    let val = f32::from_bits(RETICLE_SCALE_BITS.load(Ordering::Relaxed));
    if val.is_finite() {
        val.clamp(RETICLE_SCALE_MIN, RETICLE_SCALE_MAX)
    } else {
        1.0
    }
}

/// Sets the live target on-foot camera distance multiplier (`0.75..=1.75`, `1.0` default).
pub fn set_land_camera_distance(scale: f32) {
    let clamped = if scale.is_finite() {
        scale.clamp(LAND_CAMERA_DISTANCE_MIN, LAND_CAMERA_DISTANCE_MAX)
    } else {
        1.0
    };
    LAND_CAMERA_DISTANCE_BITS.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Returns the active target on-foot camera distance multiplier (`0.75..=1.75`).
#[inline]
pub fn land_camera_distance() -> f32 {
    let val = f32::from_bits(LAND_CAMERA_DISTANCE_BITS.load(Ordering::Relaxed));
    if val.is_finite() {
        val.clamp(LAND_CAMERA_DISTANCE_MIN, LAND_CAMERA_DISTANCE_MAX)
    } else {
        1.0
    }
}

/// Sets the live additive on-foot vertical FOV offset in degrees (`-10.0..=30.0`, `0.0` default).
pub fn set_land_fov_offset(degrees: f32) {
    let clamped = if degrees.is_finite() {
        degrees.clamp(LAND_FOV_OFFSET_MIN_DEG, LAND_FOV_OFFSET_MAX_DEG)
    } else {
        0.0
    };
    LAND_FOV_OFFSET_DEG_BITS.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Returns the active additive on-foot vertical FOV offset in degrees (`-10.0..=30.0`).
#[inline]
pub fn land_fov_offset() -> f32 {
    let val = f32::from_bits(LAND_FOV_OFFSET_DEG_BITS.load(Ordering::Relaxed));
    if val.is_finite() {
        val.clamp(LAND_FOV_OFFSET_MIN_DEG, LAND_FOV_OFFSET_MAX_DEG)
    } else {
        0.0
    }
}

/// Enables or disables the +10 deg vertical look pitch expansion on foot (`f_007462A4`).
pub fn set_expand_land_pitch(enabled: bool) {
    EXPAND_LAND_PITCH.store(enabled, Ordering::Relaxed);
}

/// Whether +10 deg vertical look pitch expansion on foot is active.
#[inline]
pub fn expand_land_pitch() -> bool {
    EXPAND_LAND_PITCH.load(Ordering::Relaxed)
}

/// Controls whether Pit's close-range blue reposition dash (`StAround`) only
/// triggers while actively locked onto a target via Lock-On (`R` / `L3`),
/// preventing accidental reposition dashes when sweeping the reticle past enemies (#50).
pub fn set_reposition_dash_lock_on_only(enabled: bool) {
    REPOSITION_DASH_LOCK_ON_ONLY.store(enabled, Ordering::Relaxed);
}

/// Whether blue reposition dash is restricted to active Lock-On (#50).
#[inline]
pub fn reposition_dash_lock_on_only() -> bool {
    REPOSITION_DASH_LOCK_ON_ONLY.load(Ordering::Relaxed)
}

/// Toggles multiplayer fair-play mode for KIU AOT overrides (disables Z-Target auto lock-on
/// while connected to or joining a networked multiplayer room).
pub fn set_multiplayer_active(active: bool) {
    MULTIPLAYER_ACTIVE.store(active, Ordering::Relaxed);
}

/// Whether networked multiplayer fair-play mode is active (Z-Targeting disabled).
#[inline]
pub fn multiplayer_active() -> bool {
    MULTIPLAYER_ACTIVE.load(Ordering::Relaxed)
}

static NATIVE_60FPS_WANTED: AtomicBool = AtomicBool::new(false);
static NATIVE_60FPS_ACTIVE: AtomicBool = AtomicBool::new(false);
static TOGETHER_ACTIVE: AtomicBool = AtomicBool::new(false);
static MOVIE_ACTIVE: AtomicBool = AtomicBool::new(false);
static SCHEDULER_PTR: AtomicU32 = AtomicU32::new(0);
static SCHEDULER_REMAINDER: AtomicU32 = AtomicU32::new(0);
static SCHEDULER_RATE_SYNCED: AtomicBool = AtomicBool::new(false);
/// Remaining 60 Hz half-steps during which Continue's initial 2-console-frame checkpoint
/// script window stays open so boss spawns (e.g. Ch. 25 Hades after Continue) are not
/// suppressed when Native 60 FPS halves the initial update step from 2.0 to 1.0.
static CHECKPOINT_OPEN_STEPS: AtomicU32 = AtomicU32::new(0);
/// Live manager pointer (`r5` at `fn_checkpoint_set`) holding the suppression byte at `+0xAC4`.
static CHECKPOINT_MGR_PTR: AtomicU32 = AtomicU32::new(0);
/// Safety-net flag if `fn_event_dispatch` is ever preempted while `[mgr + 0xAC4]` is temporarily 0.
static CHECKPOINT_RESTORE_PENDING: AtomicBool = AtomicBool::new(false);
const CHECKPOINT_SUPPRESS_OFF: u32 = 0xAC4;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct DaybreakSlot {
    locate: u32,
    /// Bits 31..2: 4-byte-aligned actor pointer.
    /// Bit 0 (`1`): marked by `locate580` on current tick, cleared by `controller580`.
    /// Bit 1 (`2`): physics completed on the paired second half-step, cleared by next first half-step.
    actor: u32,
    elapsed: f32,
    pose_valid: bool,
    pose: [u32; 4],
    normal: [u32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DaybreakLocateAction {
    PassThrough,
    SkipFirstHalf,
    RunAccumulated {
        idx: usize,
        elapsed: f32,
        prev_slot: DaybreakSlot,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DaybreakControllerAction {
    PassThrough,
    SkipFirstHalf,
    RunAccumulated {
        idx: usize,
        elapsed: f32,
        prev_slot: DaybreakSlot,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DaybreakContactState {
    /// Slot tracked and waiting for paired second half-step (`contact580 == 0`).
    Skip,
    /// Slot tracked and physics completed on this pair (`contact580 == 1`).
    Ready(usize),
    /// Untracked or ineligible (`contact580 == 2`): run native unchanged.
    PassThrough,
}

/// Exact port of Darkshade's `daybreak_only587.c` unified 64-slot table combining
/// `carry573[64]` and `ground_pose581[64]` for Daybreak pieces (item IDs 58..=60).
struct DaybreakCarryTable {
    slots: [DaybreakSlot; 64],
}

impl DaybreakCarryTable {
    const fn new() -> Self {
        Self {
            slots: [DaybreakSlot {
                locate: 0,
                actor: 0,
                elapsed: 0.0,
                pose_valid: false,
                pose: [0; 4],
                normal: [0; 3],
            }; 64],
        }
    }

    fn clear(&mut self) {
        self.slots = [DaybreakSlot::default(); 64];
    }

    fn forget(&mut self, locate: u32) {
        if locate == 0 {
            return;
        }
        for slot in &mut self.slots {
            if slot.locate == locate {
                *slot = DaybreakSlot::default();
                break;
            }
        }
    }

    fn restore_slot(&mut self, idx: usize, prev: DaybreakSlot) {
        if idx < self.slots.len() {
            self.slots[idx] = prev;
        }
    }

    fn locate_step(&mut self, locate: u32, actor: u32, dt: f32) -> DaybreakLocateAction {
        let mut found_idx: Option<usize> = None;
        let mut empty_idx: Option<usize> = None;
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.locate == locate {
                found_idx = Some(i);
                break;
            }
            if slot.locate == 0 && empty_idx.is_none() {
                empty_idx = Some(i);
            }
        }
        if !(dt > 0.0_f32 && dt < 1.0_f32) {
            if let Some(i) = found_idx {
                self.slots[i] = DaybreakSlot::default();
            }
            return DaybreakLocateAction::PassThrough;
        }
        let (idx, prev_slot) = match found_idx {
            Some(i) => (i, self.slots[i]),
            None => match empty_idx {
                Some(i) => {
                    self.slots[i] = DaybreakSlot {
                        locate,
                        ..DaybreakSlot::default()
                    };
                    (i, DaybreakSlot::default())
                }
                None => return DaybreakLocateAction::PassThrough,
            },
        };
        let slot = &mut self.slots[idx];
        if (slot.actor & !3) != actor {
            slot.elapsed = 0.0_f32;
            slot.pose_valid = false;
        }
        slot.actor = actor | 1;
        if !(slot.elapsed > 0.0_f32) {
            slot.elapsed = dt;
            return DaybreakLocateAction::SkipFirstHalf;
        }
        let elapsed = slot.elapsed + dt;
        slot.actor |= 2;
        // Negative means physics completed; the controller consumes this step.
        slot.elapsed = -elapsed;
        DaybreakLocateAction::RunAccumulated { idx, elapsed, prev_slot }
    }

    fn update_locate_scaled(&mut self, idx: usize, locate: u32, actor: u32, scaled_elapsed: f32) {
        if idx < self.slots.len()
            && self.slots[idx].locate == locate
            && (self.slots[idx].actor & !3) == actor
        {
            self.slots[idx].elapsed = -scaled_elapsed;
        }
    }

    fn controller_step(&mut self, locate: u32, actor: u32) -> DaybreakControllerAction {
        let Some(idx) = self.slots.iter().position(|s| s.locate == locate) else {
            return DaybreakControllerAction::PassThrough;
        };
        let prev_slot = self.slots[idx];
        let slot = &mut self.slots[idx];
        let marked = (slot.actor & 1) != 0;
        slot.actor &= !1;
        if !marked || (slot.actor & !3) != actor {
            slot.locate = 0;
            slot.pose_valid = false;
            return DaybreakControllerAction::PassThrough;
        }
        if slot.elapsed > 0.0_f32 {
            return DaybreakControllerAction::SkipFirstHalf;
        }
        let elapsed = -slot.elapsed;
        slot.elapsed = 0.0_f32;
        DaybreakControllerAction::RunAccumulated { idx, elapsed, prev_slot }
    }

    fn contact(&self, locate: u32, actor: u32) -> DaybreakContactState {
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.locate == locate && (slot.actor & !3) == actor {
                return if (slot.actor & 2) != 0 {
                    DaybreakContactState::Ready(i)
                } else {
                    DaybreakContactState::Skip
                };
            }
        }
        DaybreakContactState::PassThrough
    }

    fn floor_pose_matches(
        &self,
        idx: usize,
        locate: u32,
        actor: u32,
        pose: [u32; 4],
        normal: [u32; 3],
    ) -> bool {
        idx < self.slots.len()
            && self.slots[idx].locate == locate
            && (self.slots[idx].actor & !3) == actor
            && self.slots[idx].pose_valid
            && self.slots[idx].pose == pose
            && self.slots[idx].normal == normal
    }

    fn store_floor_pose(
        &mut self,
        idx: usize,
        locate: u32,
        actor: u32,
        pose: [u32; 4],
        normal: [u32; 3],
    ) {
        if idx < self.slots.len()
            && self.slots[idx].locate == locate
            && (self.slots[idx].actor & !3) == actor
        {
            self.slots[idx].pose_valid = true;
            self.slots[idx].pose = pose;
            self.slots[idx].normal = normal;
        }
    }
}

static DAYBREAK_CARRY: std::sync::Mutex<DaybreakCarryTable> =
    std::sync::Mutex::new(DaybreakCarryTable::new());

/// Requests native 60 FPS gameplay simulation when eligible (disabled automatically
/// in Together Mode and during foreground 30 FPS Moflex movies).
pub fn set_native_60fps_wanted(enabled: bool) {
    NATIVE_60FPS_WANTED.store(enabled, Ordering::Relaxed);
}

#[inline]
pub fn native_60fps_wanted() -> bool {
    NATIVE_60FPS_WANTED.load(Ordering::Relaxed)
}

/// Whether KIU's frame-pacing policy is actively running at native 60 Hz (`true`) or 30 Hz (`false`).
#[inline]
pub fn native_60fps_active() -> bool {
    NATIVE_60FPS_ACTIVE.load(Ordering::Relaxed)
}

/// Sets host-observed Together / multiplayer mode status (forces 30 FPS fallback).
pub fn set_together_active(active: bool) {
    TOGETHER_ACTIVE.store(active, Ordering::Relaxed);
}

#[inline]
pub fn together_active() -> bool {
    TOGETHER_ACTIVE.load(Ordering::Relaxed)
}

/// Sets host-observed foreground 30 FPS movie playback status (e.g. Y2R / How to Play).
pub fn set_movie_active(active: bool) {
    MOVIE_ACTIVE.store(active, Ordering::Relaxed);
}

#[inline]
pub fn movie_active() -> bool {
    MOVIE_ACTIVE.load(Ordering::Relaxed)
}

/// Resets runtime native-60-FPS scheduler & ground-item carry state on ROM boot / save-state load.
pub fn reset_60fps_runtime_state() {
    NATIVE_60FPS_ACTIVE.store(false, Ordering::Relaxed);
    SCHEDULER_PTR.store(0, Ordering::Relaxed);
    SCHEDULER_REMAINDER.store(0, Ordering::Relaxed);
    SCHEDULER_RATE_SYNCED.store(false, Ordering::Relaxed);
    CHECKPOINT_OPEN_STEPS.store(0, Ordering::Relaxed);
    CHECKPOINT_MGR_PTR.store(0, Ordering::Relaxed);
    CHECKPOINT_RESTORE_PENDING.store(false, Ordering::Relaxed);
    if let Ok(mut table) = DAYBREAK_CARRY.lock() {
        table.clear();
    }
}

/// Decrements the guest dialog-active hysteresis counter once per frame and returns
/// `true` while KIU's native `Dialog::UpdateInput` (`0x0072_26C4`) is actively running.
pub fn tick_dialog_active() -> bool {
    let mut cur = DIALOG_ACTIVE_TICKS.load(Ordering::Relaxed);
    loop {
        if cur == 0 {
            return false;
        }
        match DIALOG_ACTIVE_TICKS.compare_exchange_weak(
            cur,
            cur - 1,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return true,
            Err(next) => cur = next,
        }
    }
}

/// Sets the live target 3D camera aspect ratio for KIU top-screen cameras
/// (`4/3` for CRT, `16/10` for Steam Deck, `5/3` for Console, `16/9` for Widescreen,
/// `21/9` for Ultrawide). Takes effect on the very next rendered frame without restarting.
pub fn set_target_aspect(aspect: f32) {
    let clamped = if aspect.is_finite() && aspect >= CLASSIC_4X3_ASPECT - 1e-4 {
        aspect.clamp(CLASSIC_4X3_ASPECT, 3.0)
    } else {
        CONSOLE_ASPECT
    };
    TARGET_ASPECT_BITS.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Returns the active target 3D camera aspect ratio for KIU top-screen cameras.
#[inline]
pub fn target_aspect() -> f32 {
    let val = f32::from_bits(TARGET_ASPECT_BITS.load(Ordering::Relaxed));
    if val.is_finite() && val >= CLASSIC_4X3_ASPECT - 1e-4 {
        val
    } else {
        CONSOLE_ASPECT
    }
}

#[derive(Clone, Copy)]
struct KiuAddresses {
    fn_on_foot_mode: u32,
    fn_flying_mode: u32,
    fn_air_reticle_keep: u32,
    fn_air_reticle_delta: u32,
    fn_land_camera: u32,
    fn_cam_proj_matrix: u32,
    fn_cam_frustum: u32,
    fn_cam_aspect_ratio: u32,
    fn_sprint_flick: u32,
    fn_sprint_exit: u32,
    fn_reposition_dash: u32,
    fn_reticle_visual_transform: u32,
    fn_air_barrel_roll: u32,
    fn_pause_input: u32,
    fn_dialog_input: u32,
    fn_menu_touch_update: u32,
    fn_submit_fighter_marker: u32,
    fn_push_fighter_marker: u32,
    fn_mii_can_enqueue: u32,
    fn_mii_rt_alloc: u32,
    fn_players_update_slot: u32,
    // Group A: Core 60 FPS Timing & Dynamic Switcher (8 hooks)
    fn_sched_init: u32,
    fn_present_vsync: u32,
    fn_present_parity: u32,
    fn_present_alt: u32,
    fn_step_apply: u32,
    fn_sched_update_batch: u32,
    fn_lip_check: u32,
    fn_script_clear_works: u32,
    // Group B: Audio (Doppler), Weapon Cadence, Enemy Reset, Ground & Net Items (10 hooks)
    fn_sound_doppler: u32,
    fn_sound_listener_limit: u32,
    fn_weapon_reload_cmp: u32,
    fn_weapon_interval_cmp: u32,
    fn_enemy_rand_interval: u32,
    fn_daybreak_locate: u32,
    fn_item_destroy: u32,
    fn_net_item_set_deadline: u32,
    fn_net_item_adj_deadline: u32,
    fn_item_tick_timeout: u32,
    // Group C: 4 Vanilla Crash Guards (5 hooks, always active)
    fn_actor_get_component: u32,
    fn_arena_alloc_interval: u32,
    fn_pool_init_sub: u32,
    fn_idol_init_award: u32,
    fn_idol_attach_award: u32,
    // File Select direct delete confirmation hooks (USA & EUR)
    fn_file_select_delete_tick: u32,
    fn_file_select_delete_chord: u32,
    // Chapter 25 Great Sacred Treasure (`TruthShooter`) barrel roll input handler
    fn_truth_shooter_barrel_roll: u32,
    // Native 60 FPS Continue checkpoint window preservation (Ch. 25 Hades after Continue)
    fn_checkpoint_set: u32,
    fn_event_dispatch: u32,
    // Region-independent MenuBoard `(model, node)` command-buffer tagging hooks (5 hooks)
    fn_mesh_render: u32,
    fn_menu_font_render_layer: u32,
    fn_menu_font_draw_slot_actor: u32,
    fn_menu_font_draw_block: u32,
    fn_disp_string_draw: u32,
    // Idol Viewer 1-press Back & dedicated List/Detail pill tab hooks
    fn_idol_viewer_back: u32,
    fn_idol_viewer_pad_b: u32,
    // Options Controls (`MenuID 19`) direct Page 2 + exit-to-Hub & Other (`MenuID 22`) SpotPass disable hooks
    fn_opt_ctrl_init: u32,
    fn_opt_ctrl_on_b: u32,
    fn_opt_ctrl_on_a: u32,
    fn_opt_ctrl_on_touch: u32,
    fn_opt_other_init: u32,
    // Darkshade v643 patches: Daybreak-only cadence, held-fire audio, source velocity limits,
    // Lightning ground posture guard, and Together far-fighter pose update (8 hooks).
    fn_daybreak_controller: u32,
    fn_daybreak_floor: u32,
    fn_daybreak_sound: u32,
    fn_held_fire_audio: u32,
    fn_sound_source_limit_a: u32,
    fn_sound_source_limit_b: u32,
    fn_lightning_posture: u32,
    fn_pose_dist_check: u32,
    // Grounded bullet speed and friction parity at 60 FPS (#105, 3 hooks).
    fn_locate_integrate: u32,
    fn_locate_grounded_gravity: u32,
    fn_locate_friction_alpha: u32,
    /// Hearts to turn a gem into a weapon, for the built-in StreetPass gift.
    fn_gem_hearts_cost: u32,
    /// Together Root (`MenuOnlineTop::OnInit`) — dummies out Far Away while Pretendo Online is unimplemented.
    fn_online_top_init: u32,
    // Non-overridden guest helpers & return-address / data constants
    fn_online_top_get_param: u32,
    fn_opt_ctrl_get_param: u32,
    fn_opt_ctrl_apply_focus: u32,
    fn_opt_ctrl_sync_toggles: u32,
    fn_opt_other_get_param: u32,
    fn_menu_raycast: u32,
    fn_menu_dispatch_down: u32,
    fn_idol_native_work: u32,
    fn_idol_param_key: u32,
    fn_idol_find_param: u32,
    enemy_reset_lr: u32,
    net_item_set_lr_hp: u32,
    net_item_set_lr_cfg: u32,
    net_item_adj_lr_hp: u32,
    net_item_adj_lr_evt: u32,
    wait296_vtable: u32,
    fade296_vtable: u32,
    enemy_list_guard: u32,
    enemy_list_head: u32,
    fighter_list_guard: u32,
    fighter_list_head: u32,
    target_comp_key: u32,
    menu_body_name_key: u32,
    air_reticle_vtable: u32,
    perspective_proj_vtable: u32,
    actor_type_vtable: u32,
    together_pose_lr: u32,
    /// `.bss` offset relative to USA/EUR for globals in `0x00D4_9DE4..0x00DC_5000`
    /// (`0` for USA/EUR, `-0x68` for JPN).
    bss_delta: i32,
}

impl KiuAddresses {
    #[inline]
    const fn bss(&self, usa_addr: u32) -> u32 {
        usa_addr.wrapping_add_signed(self.bss_delta)
    }

    const fn override_addrs(self) -> [u32; 67] {
        [
            self.fn_on_foot_mode,
            self.fn_flying_mode,
            self.fn_air_reticle_keep,
            self.fn_air_reticle_delta,
            self.fn_land_camera,
            self.fn_cam_proj_matrix,
            self.fn_cam_frustum,
            self.fn_cam_aspect_ratio,
            self.fn_sprint_flick,
            self.fn_sprint_exit,
            self.fn_reposition_dash,
            self.fn_reticle_visual_transform,
            self.fn_air_barrel_roll,
            self.fn_pause_input,
            self.fn_dialog_input,
            self.fn_menu_touch_update,
            self.fn_submit_fighter_marker,
            self.fn_push_fighter_marker,
            self.fn_mii_can_enqueue,
            self.fn_mii_rt_alloc,
            self.fn_players_update_slot,
            self.fn_sched_init,
            self.fn_present_vsync,
            self.fn_present_parity,
            self.fn_present_alt,
            self.fn_step_apply,
            self.fn_sched_update_batch,
            self.fn_lip_check,
            self.fn_script_clear_works,
            self.fn_sound_doppler,
            self.fn_sound_listener_limit,
            self.fn_weapon_reload_cmp,
            self.fn_weapon_interval_cmp,
            self.fn_enemy_rand_interval,
            self.fn_daybreak_locate,
            self.fn_item_destroy,
            self.fn_net_item_set_deadline,
            self.fn_net_item_adj_deadline,
            self.fn_item_tick_timeout,
            self.fn_actor_get_component,
            self.fn_arena_alloc_interval,
            self.fn_pool_init_sub,
            self.fn_idol_init_award,
            self.fn_idol_attach_award,
            self.fn_file_select_delete_tick,
            self.fn_file_select_delete_chord,
            self.fn_truth_shooter_barrel_roll,
            self.fn_checkpoint_set,
            self.fn_event_dispatch,
            self.fn_mesh_render,
            self.fn_menu_font_render_layer,
            self.fn_menu_font_draw_slot_actor,
            self.fn_menu_font_draw_block,
            self.fn_disp_string_draw,
            self.fn_daybreak_controller,
            self.fn_daybreak_floor,
            self.fn_daybreak_sound,
            self.fn_held_fire_audio,
            self.fn_sound_source_limit_a,
            self.fn_sound_source_limit_b,
            self.fn_lightning_posture,
            self.fn_pose_dist_check,
            // before `fn_locate_grounded_gravity`, see `override_00405b88`
            self.fn_locate_integrate,
            self.fn_locate_grounded_gravity,
            self.fn_locate_friction_alpha,
            self.fn_gem_hearts_cost,
            self.fn_online_top_init,
        ]
    }
}

const USA_ADDRS: KiuAddresses = KiuAddresses {
    fn_on_foot_mode: 0x006E_A040,
    fn_flying_mode: 0x00A3_EDCC,
    fn_air_reticle_keep: 0x006D_269C,
    fn_air_reticle_delta: 0x006D_2ABC,
    fn_land_camera: 0x0074_62A4,
    fn_cam_proj_matrix: 0x0039_01C4,
    fn_cam_frustum: 0x0056_488C,
    fn_cam_aspect_ratio: 0x0090_DD44,
    fn_sprint_flick: 0x0060_F94C,
    fn_sprint_exit: 0x004B_BF34,
    fn_reposition_dash: 0x004E_CC78,
    fn_reticle_visual_transform: 0x007C_4854,
    fn_air_barrel_roll: 0x004E_3774,
    fn_pause_input: 0x0060_DC7C,
    fn_dialog_input: 0x0072_26C4,
    fn_menu_touch_update: 0x00A3_95E0,
    fn_submit_fighter_marker: 0x007C_D5E0,
    fn_push_fighter_marker: 0x006F_0C94,
    fn_mii_can_enqueue: 0x002D_C310,
    fn_mii_rt_alloc: 0x002D_8BE4,
    fn_players_update_slot: 0x0031_7558,
    fn_sched_init: 0x0048_A794,
    fn_present_vsync: 0x0091_038C,
    fn_present_parity: 0x0091_041C,
    fn_present_alt: 0x0091_669C,
    fn_step_apply: 0x0060_7A4C,
    fn_sched_update_batch: 0x0082_8E34,
    fn_lip_check: 0x0057_A98C,
    fn_script_clear_works: 0x0048_C578,
    fn_sound_doppler: 0x008F_FB4C,
    fn_sound_listener_limit: 0x0092_9C38,
    fn_weapon_reload_cmp: 0x004D_46B4,
    fn_weapon_interval_cmp: 0x004D_4B04,
    fn_enemy_rand_interval: 0x0061_FFFC,
    fn_daybreak_locate: 0x003E_5CD4,
    fn_item_destroy: 0x007F_F96C,
    fn_net_item_set_deadline: 0x00A2_8D10,
    fn_net_item_adj_deadline: 0x00A2_8FCC,
    fn_item_tick_timeout: 0x007C_5E24,
    fn_actor_get_component: 0x0056_45D8,
    fn_arena_alloc_interval: 0x0092_AA2C,
    fn_pool_init_sub: 0x0011_0CA4,
    fn_idol_init_award: 0x002D_BFA8,
    fn_idol_attach_award: 0x002D_8DCC,
    fn_file_select_delete_tick: 0x0030_11BC,
    fn_file_select_delete_chord: 0x0033_7FD0,
    fn_truth_shooter_barrel_roll: 0x004A_C364,
    fn_checkpoint_set: 0x006E_28CC,
    fn_event_dispatch: 0x0075_6D70,
    fn_mesh_render: 0x008D_C140,
    fn_menu_font_render_layer: 0x00A3_5684,
    fn_menu_font_draw_slot_actor: 0x00A3_5C38,
    fn_menu_font_draw_block: 0x00A3_6AF8,
    fn_disp_string_draw: 0x0090_9ACC,
    fn_idol_viewer_back: 0x0029_97BC,
    fn_idol_viewer_pad_b: 0x0024_E040,
    fn_opt_ctrl_init: 0x0024_2360,
    fn_opt_ctrl_on_b: 0x002E_19D0,
    fn_opt_ctrl_on_a: 0x0031_87E4,
    fn_opt_ctrl_on_touch: 0x002E_14DC,
    fn_opt_other_init: 0x0020_71B8,
    fn_daybreak_controller: 0x007E_21F4,
    fn_daybreak_floor: 0x007F_CB88,
    fn_daybreak_sound: 0x007F_DC00,
    fn_held_fire_audio: 0x0050_38C0,
    fn_sound_source_limit_a: 0x0092_8A90,
    fn_sound_source_limit_b: 0x0092_8D14,
    fn_lightning_posture: 0x0046_E8DC,
    fn_pose_dist_check: 0x0041_7C70,
    fn_locate_integrate: 0x0040_5B88,
    fn_locate_grounded_gravity: 0x0040_6608,
    fn_locate_friction_alpha: 0x0042_F94C,
    fn_gem_hearts_cost: 0x002E_6670,
    fn_online_top_init: 0x0027_DAD0,
    fn_online_top_get_param: 0x0035_2E30,
    fn_opt_ctrl_get_param: 0x0032_70EC,
    fn_opt_ctrl_apply_focus: 0x002E_1CF8,
    fn_opt_ctrl_sync_toggles: 0x0031_8DD0,
    fn_opt_other_get_param: 0x002F_3000,
    fn_menu_raycast: 0x00A3_8324,
    fn_menu_dispatch_down: 0x00A3_8728,
    fn_idol_native_work: 0x002F_2DE0,
    fn_idol_param_key: 0x001F_53D8,
    fn_idol_find_param: 0x0032_6D74,
    enemy_reset_lr: 0x0062_0B80,
    net_item_set_lr_hp: 0x007F_B720,
    net_item_set_lr_cfg: 0x007D_1BF8,
    net_item_adj_lr_hp: 0x007D_1658,
    net_item_adj_lr_evt: 0x007C_F3A4,
    wait296_vtable: 0x00D0_C9D0,
    fade296_vtable: 0x00D0_C8E0,
    enemy_list_guard: 0x00D6_3710,
    enemy_list_head: 0x00F2_5A78,
    fighter_list_guard: 0x00D6_3708,
    fighter_list_head: 0x00F2_5A68,
    target_comp_key: 0x00D7_6244,
    menu_body_name_key: 0x00D7_1744,
    air_reticle_vtable: 0x00CF_1B40,
    perspective_proj_vtable: 0x00D2_0080,
    actor_type_vtable: 0x00CA_046C,
    together_pose_lr: 0x0082_3BF8,
    bss_delta: 0,
};

const EUR_ADDRS: KiuAddresses = KiuAddresses {
    fn_on_foot_mode: 0x006E_A18C,
    fn_flying_mode: 0x00A3_F050,
    fn_air_reticle_keep: 0x006D_27E8,
    fn_air_reticle_delta: 0x006D_2C08,
    fn_land_camera: 0x0074_643C,
    fn_cam_proj_matrix: 0x0039_025C,
    fn_cam_frustum: 0x0056_495C,
    fn_cam_aspect_ratio: 0x0090_DEDC,
    fn_sprint_flick: 0x0060_FA98,
    fn_sprint_exit: 0x004B_BFCC,
    fn_reposition_dash: 0x004E_CD48,
    fn_reticle_visual_transform: 0x007C_49EC,
    fn_air_barrel_roll: 0x004E_3844,
    fn_pause_input: 0x0060_DDC8,
    fn_dialog_input: 0x0072_285C,
    fn_menu_touch_update: 0x00A3_9864,
    fn_submit_fighter_marker: 0x007C_D778,
    fn_push_fighter_marker: 0x006F_0DE0,
    fn_mii_can_enqueue: 0x002D_C3A8,
    fn_mii_rt_alloc: 0x002D_8C7C,
    fn_players_update_slot: 0x0031_75F0,
    fn_sched_init: 0x0048_A82C,
    fn_present_vsync: 0x0091_0524,
    fn_present_parity: 0x0091_05B4,
    fn_present_alt: 0x0091_6834,
    fn_step_apply: 0x0060_7B98,
    fn_sched_update_batch: 0x0082_8FCC,
    fn_lip_check: 0x0057_AA5C,
    fn_script_clear_works: 0x0048_C610,
    fn_sound_doppler: 0x008F_FCE4,
    fn_sound_listener_limit: 0x0092_9DD0,
    fn_weapon_reload_cmp: 0x004D_474C,
    fn_weapon_interval_cmp: 0x004D_4B9C,
    fn_enemy_rand_interval: 0x0062_0148,
    fn_daybreak_locate: 0x003E_5D6C,
    fn_item_destroy: 0x007F_FB04,
    fn_net_item_set_deadline: 0x00A2_8F94,
    fn_net_item_adj_deadline: 0x00A2_9250,
    fn_item_tick_timeout: 0x007C_5FBC,
    fn_actor_get_component: 0x0056_46A8,
    fn_arena_alloc_interval: 0x0092_ABC4,
    fn_pool_init_sub: 0x0011_0CC0,
    fn_idol_init_award: 0x002D_C040,
    fn_idol_attach_award: 0x002D_8E64,
    fn_file_select_delete_tick: 0x0030_1254,
    fn_file_select_delete_chord: 0x0033_8068,
    fn_truth_shooter_barrel_roll: 0x004A_C3FC,
    fn_checkpoint_set: 0x006E_2A18,
    fn_event_dispatch: 0x0075_6F08,
    fn_mesh_render: 0x008D_C2D8,
    fn_menu_font_render_layer: 0x00A3_5908,
    fn_menu_font_draw_slot_actor: 0x00A3_5EBC,
    fn_menu_font_draw_block: 0x00A3_6D7C,
    fn_disp_string_draw: 0x0090_9C64,
    fn_idol_viewer_back: 0x0029_983C,
    fn_idol_viewer_pad_b: 0x0024_E044,
    fn_opt_ctrl_init: 0x0024_2364,
    fn_opt_ctrl_on_b: 0x002E_1A68,
    fn_opt_ctrl_on_a: 0x0031_887C,
    fn_opt_ctrl_on_touch: 0x002E_1574,
    fn_opt_other_init: 0x0020_7198,
    fn_daybreak_controller: 0x007E_238C,
    fn_daybreak_floor: 0x007F_CD20,
    fn_daybreak_sound: 0x007F_DD98,
    fn_held_fire_audio: 0x0050_3990,
    fn_sound_source_limit_a: 0x0092_8C28,
    fn_sound_source_limit_b: 0x0092_8EAC,
    fn_lightning_posture: 0x0046_E974,
    fn_pose_dist_check: 0x0041_7D08,
    fn_locate_integrate: 0x0040_5C20,
    fn_locate_grounded_gravity: 0x0040_66A0,
    fn_locate_friction_alpha: 0x0042_F9E4,
    fn_gem_hearts_cost: 0x002E_6708,
    fn_online_top_init: 0x0027_DB50,
    fn_online_top_get_param: 0x0035_2EC8,
    fn_opt_ctrl_get_param: 0x0032_7184,
    fn_opt_ctrl_apply_focus: 0x002E_1D90,
    fn_opt_ctrl_sync_toggles: 0x0031_8E68,
    fn_opt_other_get_param: 0x002F_3098,
    fn_menu_raycast: 0x00A3_85A8,
    fn_menu_dispatch_down: 0x00A3_89AC,
    fn_idol_native_work: 0x002F_2E78,
    fn_idol_param_key: 0x001F_53B8,
    fn_idol_find_param: 0x0032_6E0C,
    enemy_reset_lr: 0x0062_0CCC,
    net_item_set_lr_hp: 0x007F_B8B8,
    net_item_set_lr_cfg: 0x007D_1D90,
    net_item_adj_lr_hp: 0x007D_17F0,
    net_item_adj_lr_evt: 0x007C_F53C,
    wait296_vtable: 0x00D0_CA70,
    fade296_vtable: 0x00D0_C980,
    enemy_list_guard: 0x00D6_3710,
    enemy_list_head: 0x00F2_5A78,
    fighter_list_guard: 0x00D6_3708,
    fighter_list_head: 0x00F2_5A68,
    target_comp_key: 0x00D7_6244,
    menu_body_name_key: 0x00D7_1744,
    air_reticle_vtable: 0x00CF_1BE0,
    perspective_proj_vtable: 0x00D2_0120,
    actor_type_vtable: 0x00CA_046C,
    together_pose_lr: 0x0082_3D90,
    bss_delta: 0,
};

const JPN_ADDRS: KiuAddresses = KiuAddresses {
    fn_on_foot_mode: 0x006E_9F40,
    fn_flying_mode: 0x00A3_EEB8,
    fn_air_reticle_keep: 0x006D_259C,
    fn_air_reticle_delta: 0x006D_29BC,
    fn_land_camera: 0x0074_6110,
    fn_cam_proj_matrix: 0x0039_00BC,
    fn_cam_frustum: 0x0056_4784,
    fn_cam_aspect_ratio: 0x0090_DBBC,
    fn_sprint_flick: 0x0060_F84C,
    fn_sprint_exit: 0x004B_BE2C,
    fn_reposition_dash: 0x004E_CB70,
    fn_reticle_visual_transform: 0x007C_46CC,
    fn_air_barrel_roll: 0x004E_366C,
    fn_pause_input: 0x0060_DB7C,
    fn_dialog_input: 0x0072_2530,
    fn_menu_touch_update: 0x00A3_96CC,
    fn_submit_fighter_marker: 0x007C_D458,
    fn_push_fighter_marker: 0x006F_0B94,
    fn_mii_can_enqueue: 0x002D_C214,
    fn_mii_rt_alloc: 0x002D_8AE8,
    fn_players_update_slot: 0x0031_745C,
    fn_sched_init: 0x0048_A68C,
    fn_present_vsync: 0x0091_0204,
    fn_present_parity: 0x0091_0294,
    fn_present_alt: 0x0091_6514,
    fn_step_apply: 0x0060_794C,
    fn_sched_update_batch: 0x0082_8CAC,
    fn_lip_check: 0x0057_A884,
    fn_script_clear_works: 0x0048_C470,
    fn_sound_doppler: 0x008F_F9C4,
    fn_sound_listener_limit: 0x0092_9AB0,
    fn_weapon_reload_cmp: 0x004D_45AC,
    fn_weapon_interval_cmp: 0x004D_49FC,
    fn_enemy_rand_interval: 0x0061_FEFC,
    fn_daybreak_locate: 0x003E_5BCC,
    fn_item_destroy: 0x007F_F7E4,
    fn_net_item_set_deadline: 0x00A2_8DFC,
    fn_net_item_adj_deadline: 0x00A2_90B8,
    fn_item_tick_timeout: 0x007C_5C9C,
    fn_actor_get_component: 0x0056_44D0,
    fn_arena_alloc_interval: 0x0092_A8A4,
    fn_pool_init_sub: 0x0011_0C80,
    fn_idol_init_award: 0x002D_BEAC,
    fn_idol_attach_award: 0x002D_8CD0,
    fn_file_select_delete_tick: 0x0030_10C0,
    fn_file_select_delete_chord: 0x0033_7EC8,
    fn_truth_shooter_barrel_roll: 0x004A_C25C,
    fn_checkpoint_set: 0x006E_27CC,
    fn_event_dispatch: 0x0075_6BE8,
    fn_mesh_render: 0x008D_BFB8,
    fn_menu_font_render_layer: 0x00A3_5770,
    fn_menu_font_draw_slot_actor: 0x00A3_5D24,
    fn_menu_font_draw_block: 0x00A3_6BE4,
    fn_disp_string_draw: 0x0090_9944,
    fn_idol_viewer_back: 0, // JPN ROM unavailable to verify exact offset
    fn_idol_viewer_pad_b: 0,
    fn_opt_ctrl_init: 0,
    fn_opt_ctrl_on_b: 0,
    fn_opt_ctrl_on_a: 0,
    fn_opt_ctrl_on_touch: 0,
    fn_opt_other_init: 0,
    fn_daybreak_controller: 0x007E_206C,
    fn_daybreak_floor: 0x007F_CA00,
    fn_daybreak_sound: 0x007F_DA78,
    fn_held_fire_audio: 0x0050_37B8,
    fn_sound_source_limit_a: 0x0092_8908,
    fn_sound_source_limit_b: 0x0092_8B8C,
    fn_lightning_posture: 0x0046_E7D4,
    fn_pose_dist_check: 0x0041_7B68,
    fn_locate_integrate: 0x0040_5A80,
    fn_locate_grounded_gravity: 0x0040_6500,
    fn_locate_friction_alpha: 0x0042_F844,
    fn_gem_hearts_cost: 0x002E_6574,
    fn_online_top_init: 0x0027_DA20,
    fn_online_top_get_param: 0x0035_2D28,
    fn_opt_ctrl_get_param: 0,
    fn_opt_ctrl_apply_focus: 0,
    fn_opt_ctrl_sync_toggles: 0,
    fn_opt_other_get_param: 0,
    fn_menu_raycast: 0x00A3_8410,
    fn_menu_dispatch_down: 0x00A3_8814,
    fn_idol_native_work: 0x002F_2CE4,
    fn_idol_param_key: 0x001F_53A4,
    fn_idol_find_param: 0x0032_6C6C,
    enemy_reset_lr: 0x0062_0A80,
    net_item_set_lr_hp: 0x007F_B598,
    net_item_set_lr_cfg: 0x007D_1A70,
    net_item_adj_lr_hp: 0x007D_14D0,
    net_item_adj_lr_evt: 0x007C_F21C,
    wait296_vtable: 0x00D0_C8B0,
    fade296_vtable: 0x00D0_C7C0,
    enemy_list_guard: 0x00D6_36A8,
    enemy_list_head: 0x00F2_5A78,
    fighter_list_guard: 0x00D6_36A0,
    fighter_list_head: 0x00F2_5A68,
    target_comp_key: 0x00D7_61DC,
    menu_body_name_key: 0x00D7_16DC,
    air_reticle_vtable: 0x00CF_1A20,
    perspective_proj_vtable: 0x00D1_FF60,
    actor_type_vtable: 0, // JPN ROM unavailable to verify exact vtable address
    together_pose_lr: 0x0082_3A70,
    bss_delta: -0x68,
};

trait KiuRegion {
    const ADDRS: KiuAddresses;
}

struct Usa;
impl KiuRegion for Usa {
    const ADDRS: KiuAddresses = USA_ADDRS;
}

struct Eur;
impl KiuRegion for Eur {
    const ADDRS: KiuAddresses = EUR_ADDRS;
}

struct Jpn;
impl KiuRegion for Jpn {
    const ADDRS: KiuAddresses = JPN_ADDRS;
}

pub const KIU_USA_OVERRIDE_ADDRS: [u32; 67] = USA_ADDRS.override_addrs();
pub const KIU_EUR_OVERRIDE_ADDRS: [u32; 67] = EUR_ADDRS.override_addrs();
pub const KIU_JPN_OVERRIDE_ADDRS: [u32; 67] = JPN_ADDRS.override_addrs();

pub fn default_plugin_state() -> PluginState {
    let mut state = PluginState::default();
    unsafe {
        *(state.0.as_mut_ptr() as *mut ZTargetState) = ZTargetState::default();
    }
    state
}

pub fn aot_compile_options(program_id: u64) -> CompileOptions {
    CompileOptions {
        fold_text_literals: true,
        emit_vfp_vectors: !is_kiu_program_id(program_id),
    }
}

const fn overrides_for_region<R: KiuRegion>() -> [(u32, OverrideFn); 67] {
    [
        (R::ADDRS.fn_on_foot_mode, override_006ea040::<R>),
        (R::ADDRS.fn_flying_mode, override_00a3edcc::<R>),
        (R::ADDRS.fn_air_reticle_keep, override_006d269c::<R>),
        (R::ADDRS.fn_air_reticle_delta, override_006d2abc::<R>),
        (R::ADDRS.fn_land_camera, override_007462a4::<R>),
        (R::ADDRS.fn_cam_proj_matrix, override_003901c4::<R>),
        (R::ADDRS.fn_cam_frustum, override_0056488c::<R>),
        (R::ADDRS.fn_cam_aspect_ratio, override_0090dd44::<R>),
        (R::ADDRS.fn_sprint_flick, override_0060f94c::<R>),
        (R::ADDRS.fn_sprint_exit, override_004bbf34::<R>),
        (R::ADDRS.fn_reposition_dash, override_004ecc78::<R>),
        (R::ADDRS.fn_reticle_visual_transform, override_007c4854::<R>),
        (R::ADDRS.fn_air_barrel_roll, override_004e3774::<R>),
        (R::ADDRS.fn_pause_input, override_0060dc7c::<R>),
        (R::ADDRS.fn_dialog_input, override_007226c4::<R>),
        (R::ADDRS.fn_menu_touch_update, override_00a395e0::<R>),
        (R::ADDRS.fn_submit_fighter_marker, override_007cd5e0::<R>),
        (R::ADDRS.fn_push_fighter_marker, override_006f0c94::<R>),
        (R::ADDRS.fn_mii_can_enqueue, override_002dc310::<R>),
        (R::ADDRS.fn_mii_rt_alloc, override_002d8be4::<R>),
        (R::ADDRS.fn_players_update_slot, override_00317558::<R>),
        (R::ADDRS.fn_sched_init, override_0048a794::<R>),
        (R::ADDRS.fn_present_vsync, override_0091038c::<R>),
        (R::ADDRS.fn_present_parity, override_0091041c::<R>),
        (R::ADDRS.fn_present_alt, override_0091669c::<R>),
        (R::ADDRS.fn_step_apply, override_00607a4c::<R>),
        (R::ADDRS.fn_sched_update_batch, override_00828e34::<R>),
        (R::ADDRS.fn_lip_check, override_0057a98c::<R>),
        (R::ADDRS.fn_script_clear_works, override_0048c578::<R>),
        (R::ADDRS.fn_sound_doppler, override_008ffb4c::<R>),
        (R::ADDRS.fn_sound_listener_limit, override_00929c38::<R>),
        (R::ADDRS.fn_weapon_reload_cmp, override_004d46b4::<R>),
        (R::ADDRS.fn_weapon_interval_cmp, override_004d4b04::<R>),
        (R::ADDRS.fn_enemy_rand_interval, override_0061fffc::<R>),
        (R::ADDRS.fn_daybreak_locate, override_003e5cd4::<R>),
        (R::ADDRS.fn_item_destroy, override_007ff96c::<R>),
        (R::ADDRS.fn_net_item_set_deadline, override_00a28d10::<R>),
        (R::ADDRS.fn_net_item_adj_deadline, override_00a28fcc::<R>),
        (R::ADDRS.fn_item_tick_timeout, override_007c5e24::<R>),
        (R::ADDRS.fn_actor_get_component, override_005645d8::<R>),
        (R::ADDRS.fn_arena_alloc_interval, override_0092aa2c::<R>),
        (R::ADDRS.fn_pool_init_sub, override_00110ca4::<R>),
        (R::ADDRS.fn_idol_init_award, override_002dbfa8::<R>),
        (R::ADDRS.fn_idol_attach_award, override_002d8dcc::<R>),
        (R::ADDRS.fn_file_select_delete_tick, override_003011bc::<R>),
        (R::ADDRS.fn_file_select_delete_chord, override_00337fd0::<R>),
        (R::ADDRS.fn_truth_shooter_barrel_roll, override_004ac364::<R>),
        (R::ADDRS.fn_checkpoint_set, override_006e28cc::<R>),
        (R::ADDRS.fn_event_dispatch, override_00756d70::<R>),
        (R::ADDRS.fn_mesh_render, override_mesh_render::<R>),
        (R::ADDRS.fn_menu_font_render_layer, override_menu_font_render_layer::<R>),
        (R::ADDRS.fn_menu_font_draw_slot_actor, override_menu_font_draw_slot_actor::<R>),
        (R::ADDRS.fn_menu_font_draw_block, override_menu_font_draw_block::<R>),
        (R::ADDRS.fn_disp_string_draw, override_disp_string_draw::<R>),
        (R::ADDRS.fn_daybreak_controller, override_007e21f4::<R>),
        (R::ADDRS.fn_daybreak_floor, override_007fcb88::<R>),
        (R::ADDRS.fn_daybreak_sound, override_007fdc00::<R>),
        (R::ADDRS.fn_held_fire_audio, override_005038c0::<R>),
        (R::ADDRS.fn_sound_source_limit_a, override_00928a90::<R>),
        (R::ADDRS.fn_sound_source_limit_b, override_00928d14::<R>),
        (R::ADDRS.fn_lightning_posture, override_0046e8dc::<R>),
        (R::ADDRS.fn_pose_dist_check, override_00417c70::<R>),
        (R::ADDRS.fn_locate_integrate, override_00405b88::<R>),
        (R::ADDRS.fn_locate_grounded_gravity, override_00406608::<R>),
        (R::ADDRS.fn_locate_friction_alpha, override_0042f94c::<R>),
        (R::ADDRS.fn_gem_hearts_cost, override_002e6670::<R>),
        (R::ADDRS.fn_online_top_init, override_online_top_init::<R>),
    ]
}

const fn overrides_with_extra<R: KiuRegion>() -> [(u32, OverrideFn); 74] {
    let base = overrides_for_region::<R>();
    let mut out = [(0u32, override_idol_viewer_back::<R> as OverrideFn); 74];
    let mut i = 0;
    while i < 67 {
        out[i] = base[i];
        i += 1;
    }
    out[67] = (R::ADDRS.fn_idol_viewer_back, override_idol_viewer_back::<R>);
    out[68] = (R::ADDRS.fn_idol_viewer_pad_b, override_idol_viewer_pad_b::<R>);
    out[69] = (R::ADDRS.fn_opt_ctrl_init, override_opt_ctrl_init::<R>);
    out[70] = (R::ADDRS.fn_opt_ctrl_on_b, override_opt_ctrl_on_b::<R>);
    out[71] = (R::ADDRS.fn_opt_other_init, override_opt_other_init::<R>);
    out[72] = (R::ADDRS.fn_opt_ctrl_on_a, override_opt_ctrl_on_a::<R>);
    out[73] = (R::ADDRS.fn_opt_ctrl_on_touch, override_opt_ctrl_on_touch::<R>);
    out
}

const USA_OVERRIDES: [(u32, OverrideFn); 74] = overrides_with_extra::<Usa>();
const EUR_OVERRIDES: [(u32, OverrideFn); 74] = overrides_with_extra::<Eur>();
const JPN_OVERRIDES: [(u32, OverrideFn); 67] = overrides_for_region::<Jpn>();

pub fn overrides_for(program_id: u64, text_hash: u64) -> &'static [(u32, OverrideFn)] {
    match (program_id, text_hash) {
        (KIU_USA_PROGRAM_ID, KIU_USA_TEXT_HASH) => &USA_OVERRIDES,
        (KIU_EUR_PROGRAM_ID, KIU_EUR_TEXT_HASH) => &EUR_OVERRIDES,
        (KIU_JPN_PROGRAM_ID, _) => &JPN_OVERRIDES,
        _ => &[],
    }
}

const RECOMP_DEPTH_LIMIT: u32 = 2048;

const MAILBOX: u32 = 0x0700_0000;
const GAME_MODE: u32 = MAILBOX + 12;
const SPRINT_CTRL: u32 = MAILBOX + 16;
const FREE_CAM_DX: u32 = MAILBOX + (crate::MAILBOX_FREE_CAM_DX_WORD as u32) * 4;
const FREE_CAM_DY: u32 = MAILBOX + (crate::MAILBOX_FREE_CAM_DY_WORD as u32) * 4;
const MENU_HOVER: u32 = MAILBOX + (MAILBOX_MENU_HOVER_WORD as u32) * 4;
const GAME_ON_FOOT: u32 = 1;
const GAME_FLYING: u32 = 2;

/// Native bit 11 (`0x800`) returned by `f_0060F94C` to signal a Circle Pad flick / dash trigger.
const KIU_FLICK_BIT: u32 = 0x800;
/// Minimum squared stick deflection (`0.2^2 = 0.04`) required to dash when the dedicated Sprint /
/// Dodge button is pressed so KIU always receives a well-defined dash direction.
const SPRINT_MIN_STICK_SQ: f32 = 0.04;

const MOUSE_AIM: u32 = 0x314D_414D; // "MAM1"
const MOUSE_AIM_RECENTER: u32 = 0x524D_414D; // "MAMR"

const MOUSE_LOOK: u32 = 0x314B_4C4D; // "MLK1"
const MOUSE_LOOK_RECENTER: u32 = 0x524B_4C4D; // "MLKR" (R: Quick Turn / Z-target + reticle center)
const MOUSE_LOOK_HOLD: u32 = 0x484B_4C4D; // "MLKH" (R held: keep tracking locked target)
const MOUSE_LOOK_CENTER: u32 = 0x434B_4C4D; // "MLKC" (L3: dedicated camera + reticle center behind Pit)
const MOUSE_RETICLE_CENTER: u32 = 0x4352_4C4D; // "MLRC" (Y: center on-foot reticle only, keep camera angle)
const MOUSE_LOOK_FREE: u32 = 0x464B_4C4D; // "MLKF" (RMB hold: direct free camera pan/tilt, no snap/recenter)

const YAW_PER_PIXEL: f32 = -0.00408;
const PITCH_PER_PIXEL: f32 = 0.00442;

const PI_F: f32 = std::f32::consts::PI;
/// Tier-1 forward on-screen lock-on range (covers full KIU arenas & Staff/Bow range).
const ZTARGET_MAX_RANGE: f32 = 160.0;
/// Range within which an already-locked target stays tracked while holding R.
const ZTARGET_HOLD_MAX_RANGE: f32 = 220.0;
/// Tier-2 360-degree fallback range when nothing is in front of the camera (e.g. a
/// boss or flanking enemy just dashed past Pit's shoulder).
const ZTARGET_REAR_FALLBACK_RANGE: f32 = 80.0;
const ZTARGET_MIN_DIST_FOOT: f32 = 0.6;
const ZTARGET_MIN_DIST_VEHICLE: f32 = 1.8;
/// Tier-1 forward on-screen cone half-angle: 65 deg (`cos(65 deg)`).
const ZTARGET_FOV_RAD: f32 = 65.0 * PI_F / 180.0;
const ZTARGET_MIN_FWD_DOT: f32 = 0.422_618_27;
const ZTARGET_TAP_TICKS: i16 = 18;
const ZTARGET_SLEW_GAIN: f32 = 0.42;
const ZTARGET_MIN_STEP: f32 = 0.03;
const ZTARGET_MAX_STEP: f32 = 0.55;
/// Angular threshold (~18 deg) under which held Z-target switches from initial
/// snap slew to 1:1 tight Zelda lock tracking so circle-strafing never lags.
const ZTARGET_TIGHT_LOCK_RAD: f32 = 0.32;
/// 30 Hz ticks to keep tracking a locked enemy through brief untargetable
/// hit-stun / hop / flash frames while holding R/L3 before dropping lock.
const ZTARGET_FLICKER_GRACE: u8 = 15;
const ZTARGET_DONE_EPS: f32 = 0.005;
const ZTARGET_PITCH_LIMIT: f32 = 0.75;
/// Extra vertical pitch reach (+10 deg each way, expanding native ~12/15 deg to ~22/25 deg)
/// on foot since the center reticle no longer uses KIU's vertical drag box headroom.
const EXPANDED_PITCH_REACH: f32 = 10.0 * PI_F / 180.0;
const EXPANDED_PITCH_CLAMP: f32 = 1.35;
const ZTARGET_CANCEL_STICK_PX: f32 = 1.5;
/// Horizontal right-stick flick threshold (bottom-screen px/tick) to cycle
/// locked targets left/right while holding R/L3.
const ZTARGET_SWITCH_FLICK_PX: f32 = 5.0;
/// Debounce ticks (at 30 Hz = 0.4s) between right-stick target switches.
const ZTARGET_SWITCH_COOLDOWN: u8 = 12;
/// Sentinel indicating coarse AABB targeting rather than a specific fine hitbox slot.
const ZTARGET_NO_PART: u8 = 0xFF;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ZTargetState {
    pub locked_entity: u32,
    pub active: u8,
    /// Non-zero once initial snap has converged onto `locked_entity` (enables 1:1 tight tracking).
    pub locked_on: u8,
    /// Consecutive ticks `locked_entity` had its targetable flag cleared while still alive in list.
    pub lost_ticks: u8,
    /// Locked fine hitbox index (`0..63`) in `comp + 0x4C`, or `ZTARGET_NO_PART` for AABB.
    pub locked_part: u8,
    pub snap_ticks: i16,
    /// Remaining cooldown ticks after a right-stick target switch while holding R/L3.
    pub switch_cd: u8,
    pub _pad: u8,
    pub fallback_yaw: f32,
}

impl Default for ZTargetState {
    fn default() -> Self {
        Self {
            locked_entity: 0,
            active: 0,
            locked_on: 0,
            lost_ticks: 0,
            locked_part: ZTARGET_NO_PART,
            snap_ticks: 0,
            switch_cd: 0,
            _pad: 0,
            fallback_yaw: 0.0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CameraSmoothState {
    dist_scale: f32,
    fov_offset_deg: f32,
    initialized: u8,
    _pad: [u8; 7],
}

const _: () = assert!(
    std::mem::size_of::<ZTargetState>() <= 16
        && std::mem::size_of::<CameraSmoothState>() <= 16
        && std::mem::size_of::<PluginState>() >= 32
        && std::mem::align_of::<ZTargetState>() <= std::mem::align_of::<PluginState>()
        && std::mem::align_of::<CameraSmoothState>() <= std::mem::align_of::<PluginState>()
);

#[inline(always)]
unsafe fn zstate(state: &mut PluginState) -> &mut ZTargetState {
    let s = unsafe { &mut *(state.0.as_mut_ptr() as *mut ZTargetState) };
    if s.locked_entity == 0 && s.active == 0 && s.locked_part == 0 {
        *s = ZTargetState::default();
    }
    s
}

#[inline(always)]
unsafe fn cam_smooth_state(state: &mut PluginState) -> &mut CameraSmoothState {
    unsafe { &mut *(state.0.as_mut_ptr().add(2) as *mut CameraSmoothState) }
}

#[inline]
fn ztarget_tap_ticks() -> i16 {
    if native_60fps_active() { ZTARGET_TAP_TICKS * 2 } else { ZTARGET_TAP_TICKS }
}

#[inline]
fn ztarget_flicker_grace() -> u8 {
    if native_60fps_active() { ZTARGET_FLICKER_GRACE * 2 } else { ZTARGET_FLICKER_GRACE }
}

#[inline]
fn ztarget_switch_cooldown() -> u8 {
    if native_60fps_active() { ZTARGET_SWITCH_COOLDOWN * 2 } else { ZTARGET_SWITCH_COOLDOWN }
}

/// Exponentially smooths on-foot camera zoom/FOV changes with an explicit simulation rate
/// (`0.25` at 30 Hz, `1 - sqrt(0.75)` at 60 Hz for identical wall-clock damping).
#[inline]
fn step_land_camera_smooth_rate(
    cur: f32,
    target: f32,
    initialized: bool,
    snap_eps: f32,
    is_60fps: bool,
) -> f32 {
    if !initialized || !cur.is_finite() || (target - cur).abs() <= snap_eps {
        target
    } else {
        let alpha = if is_60fps {
            1.0_f32 - 0.75_f32.sqrt()
        } else {
            0.25_f32
        };
        cur + (target - cur) * alpha
    }
}

/// Exponentially smooths on-foot camera zoom/FOV changes at the active simulation rate
/// (`0.25` at 30 Hz, `1 - sqrt(0.75)` at 60 Hz).
#[inline]
pub fn step_land_camera_smooth(cur: f32, target: f32, initialized: bool, snap_eps: f32) -> f32 {
    step_land_camera_smooth_rate(cur, target, initialized, snap_eps, native_60fps_active())
}

/// Computes the overridden land-battle `(new_dist, new_vfov_rad)` given native values and sniper `scope_t`.
///
/// Attenuates both adjustments by `1.0 - scope_t` when `scope_t` is in `0.0..=1.0` so Staff
/// sniper zoom-in stays true to vanilla KIU while normal / dash / vehicle cameras scale smoothly.
#[inline]
pub fn compute_effective_land_camera(
    orig_dist: f32,
    orig_vfov_rad: f32,
    dist_scale: f32,
    fov_offset_deg: f32,
    scope_t: f32,
) -> (Option<f32>, Option<f32>) {
    let attenuation = if scope_t.is_finite() && (0.0..=1.0).contains(&scope_t) {
        1.0 - scope_t
    } else {
        1.0
    };
    let eff_dist_scale = 1.0 + (dist_scale - 1.0) * attenuation;
    let new_dist = if (eff_dist_scale - 1.0).abs() > 1e-4
        && orig_dist.is_finite()
        && (0.5..=200.0).contains(&orig_dist)
    {
        Some((orig_dist * eff_dist_scale).clamp(LAND_DIST_MIN_UNITS, LAND_DIST_MAX_UNITS))
    } else {
        None
    };

    let eff_fov_deg = fov_offset_deg * attenuation;
    let new_vfov = if eff_fov_deg.abs() > 1e-3
        && orig_vfov_rad.is_finite()
        && (0.15..=1.90).contains(&orig_vfov_rad)
    {
        Some((orig_vfov_rad + eff_fov_deg.to_radians()).clamp(LAND_VFOV_MIN_RAD, LAND_VFOV_MAX_RAD))
    } else {
        None
    };

    (new_dist, new_vfov)
}

macro_rules! def_override {
    (fn $name:ident<$r:ident: $tr:ident>($ctx:ident: *mut AotExecContext, $orig:ident: *const u8) $body:block) => {
        #[cfg(target_arch = "x86_64")]
        unsafe extern "sysv64" fn $name<$r: $tr>($ctx: *mut AotExecContext, $orig: *const u8) $body
        #[cfg(not(target_arch = "x86_64"))]
        unsafe extern "C" fn $name<$r: $tr>($ctx: *mut AotExecContext, $orig: *const u8) $body
    };
}

#[inline]
unsafe fn call_original(aot_ctx: *mut AotExecContext, orig_body: *const u8, guest_pc: u32) -> bool {
    let ec = unsafe { &mut *aot_ctx };
    ec.ctx.r[15] = guest_pc;
    ec.ctx.thumb = 0;
    ec.ctx.depth += 1;
    if ec.ctx.depth > RECOMP_DEPTH_LIMIT {
        ec.ctx.depth -= 1;
        ec.ctx.exit = EXIT_UNWIND;
        return false;
    }
    let enter: OverrideFn = unsafe { std::mem::transmute(ec.aot_enter_ptr) };
    unsafe { enter(aot_ctx, orig_body) };
    let ec = unsafe { &mut *aot_ctx };
    ec.ctx.depth -= 1;
    ec.ctx.exit == 0
}

#[inline]
unsafe fn call_original_with_budget(
    aot_ctx: *mut AotExecContext,
    orig_body: *const u8,
    guest_pc: u32,
    min_budget: u64,
) -> bool {
    let orig_budget = unsafe { (*aot_ctx).ctx.budget };
    let boosted = orig_budget.max(min_budget.min(i32::MAX as u64) as i32);
    unsafe { (*aot_ctx).ctx.budget = boosted };
    let ok = unsafe { call_original(aot_ctx, orig_body, guest_pc) };
    let remaining = unsafe { (*aot_ctx).ctx.budget };
    let spent = boosted.saturating_sub(remaining).max(0);
    unsafe {
        (*aot_ctx).ctx.budget = if orig_budget > 0 {
            orig_budget.saturating_sub(spent).max(0)
        } else {
            orig_budget
        };
    }
    ok
}

#[inline]
unsafe fn vfp_s(ctx: &Context, r: usize) -> f32 {
    f32::from_bits(unsafe { *ctx.vfp.add(r & 31) })
}

#[inline]
unsafe fn vfp_set_s(ctx: &mut Context, r: usize, mut val: f32) {
    let fpscr = unsafe { *ctx.fpscr };
    if (fpscr & (1 << 24)) != 0 && val != 0.0 && val.is_subnormal() {
        val = if val.is_sign_negative() { -0.0 } else { 0.0 };
    }
    unsafe { *ctx.vfp.add(r & 31) = val.to_bits() };
}

// ---------------------------------------------------------------------------
// 1. Aim Mode Overrides (`kiu_aim_mode.c`)
// ---------------------------------------------------------------------------

def_override!(fn override_006ea040<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        mem_write32(&mut (*aot_ctx).ctx, GAME_MODE, GAME_ON_FOOT);
        call_original(aot_ctx, orig_body, R::ADDRS.fn_on_foot_mode);
    }
});

def_override!(fn override_00a3edcc<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        mem_write32(&mut (*aot_ctx).ctx, GAME_MODE, GAME_FLYING);
        call_original(aot_ctx, orig_body, R::ADDRS.fn_flying_mode);
    }
});

// ---------------------------------------------------------------------------
// 2. Air-Battle & Orbit Boss Reticle Overrides (`kiu_air_aim.c`)
// ---------------------------------------------------------------------------

def_override!(fn override_006d269c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let reticle = ctx.r[0];
        let player = ctx.r[2];

        let mut preserve_pos: Option<(u32, u32)> = None;
        if valid_heap_ptr(reticle) && mem_read8(ctx, reticle + 0xD5) == 0 {
            let mark = mem_read32(ctx, MAILBOX);
            if mark == MOUSE_AIM || mark == MOUSE_AIM_RECENTER || mark == MOUSE_LOOK || mark == MOUSE_LOOK_FREE {
                // Unconditionally suppress KIU's 0.5s idle auto-centering (`f_006D1FF0`
                // Mode 1) every tick—in both Air Battles and Land Battles—so KIU's
                // auto-center spring never fights the player's gyro or pulls the
                // reticle back toward screen center while aiming or orbiting.
                mem_write32(ctx, reticle + 0x208, 0);
                if valid_heap_ptr(player) {
                    let p_aim = player + 0x98;
                    mem_write32(ctx, p_aim + 0xD8, 0);
                    mem_write32(ctx, p_aim + 0xDC, 0x3F00_0000); // 0.5f
                    mem_write8(ctx, p_aim + 0xE0, 0);
                }

                // Zero Pit/orbit screen-follow velocity (`[reticle + 0x2F4, 0x2F8]`)
                // computed by `f_0076E854` so orbiting in air battles and Chapter 25
                // (Great Sacred Treasure vs Hades) never drags the crosshair off target.
                if mem_read32(ctx, reticle) == R::ADDRS.air_reticle_vtable {
                    mem_write32(ctx, reticle + 0x2F4, 0);
                    mem_write32(ctx, reticle + 0x2F8, 0);
                }

                // When the touchscreen stylus is up (`[reticle + 0x1D0] == 0`), hold
                // `[reticle + 0xA4, 0xA8]` invariant across `f_006D269C` (blocking both
                // follow-drift and `f_006D131C` pull) while still allowing real touch drags.
                if mem_read8(ctx, reticle + 0x1D0) == 0 {
                    preserve_pos = Some((
                        mem_read32(ctx, reticle + 0xA4),
                        mem_read32(ctx, reticle + 0xA8),
                    ));
                }
            }
        }

        if call_original(aot_ctx, orig_body, R::ADDRS.fn_air_reticle_keep) {
            if let Some((orig_x, orig_y)) = preserve_pos {
                let ctx = &mut (*aot_ctx).ctx;
                mem_write32(ctx, reticle + 0xA4, orig_x);
                mem_write32(ctx, reticle + 0xA8, orig_y);
            }
        }
    }
});

// Player camera input ends the game's automatic land camera turns (#81).
//
// Dodges, melee hits, reposition dashes and idling ask the camera manager to turn
// toward a point through `f_003D5F48`, which hands the request by priority to one
// of three turn modules (`f_00809F4C` each tick): `cam_mgr + 0x860` (>= 20000,
// camera mode 4), `cam_mgr + 0x970` (>= 10000, mode 5) or `cam_mgr + 0xA80` (mode 6).
// While the camera mode picker `f_00703268` keeps one selected, `f_00809F4C` runs
// right after `f_007462A4` and every tick rebases on the camera angles and steps
// back toward the goal fixed when the turn started, so our mouse / stick / gyro
// camera delta, added inside `f_007462A4`, is pulled back. Even after the request
// expires (`req == -1`), `f_00809D74` keeps the module selected in `state == 1`
// until `f_00B460B4` sees the camera reach goal tolerance, so dragging away locks
// the camera in continuous snap-back until the player stops moving.
// On hardware, modes 5 and 6 back off when the player steers on the touchscreen
// (`f_007F06AC` / `f_00817754` gate on touch / reticle state, then `f_00809D74`
// sets `state = 2` and drops the mode). Our aim path never touches the screen and
// keeps the reticle active (`flags84 |= 2`), so do the same here: while the player
// steers, end the request, state and fade timer of modes 5 and 6, and drop
// `[cam_mgr + 0x350]` to normal free land camera (`2`) before `f_007F0660` /
// `f_00809F4C` run later in the same tick. Mode 4 is left alone: hardware does not
// cancel it on touch either, and `f_007462A4` already lets stronger input through
// there. A turn the player does not interrupt still plays out as on hardware.

/// Free camera movement (bottom-screen px per 30 Hz tick) that counts as steering,
/// so stick drift and gyro noise do not.
pub const LAND_STEER_MIN_PX: f32 = 0.5;
/// 30 Hz ticks steering lasts after the last camera movement (~0.2 s), bridging
/// ticks where a moving mouse or stick happens to report nothing.
pub const LAND_STEER_HOLD_TICKS: u32 = 6;

/// Turn modules that give way to the player: `(offset, camera_mode)` for
/// `cam_mgr + 0x970` (mode 5) and `cam_mgr + 0xA80` (mode 6).
const PLAYER_CANCELLABLE_TURNS: [(u32, u8); 2] = [(0x970, 5), (0xA80, 6)];
/// `[cam_mgr + 0x350]`: active land camera mode picked by `f_00703268` this tick.
const CAM_MGR_ACTIVE_MODE: u32 = 0x350;
/// Normal free land camera mode (what `f_00703268` picks when an auto-turn yields).
const CAM_MODE_FREE: u8 = 2;
/// Mode 1 normal walk-follow / auto-pitch camera (`cam_mgr + 0x704`, updated by `f_007CAE30`).
const CAM_MODE_NORMAL: u8 = 1;
/// `[cam_mgr + 0x704]`: Mode 1 camera module (`+0x08` fade weight, `+0x0C` fade timer).
const CAM_MGR_MODE1: u32 = 0x704;
/// `[cam_mgr + 0x464]` (`cam_param + 0xB8`, `f32`): Mode 1 walk-follow strength refreshed each
/// tick by `f_007DC0B4` and read solely by `f_007CAB04`. Setting `0.0` during manual on-foot
/// mouse/stick play prevents Magnus/Dog/Girl's 100% strafe walk-follow (`[cam_mgr + 0xBC] == 0`)
/// and Pit's diagonal drift from fighting the player's camera without touching Mode 9 or vehicles.
const CAM_MGR_WALK_FOLLOW_STRENGTH: u32 = 0x464;
/// Minimum lock-retention distance while holding Z-Target on foot so point-blank melee lunges
/// (e.g. Magnus combos) do not drop or swap lock when overlapping an enemy hitbox.
const ZTARGET_LOCKED_MIN_DIST_FOOT: f32 = 0.05;
/// Horizontal pivot-to-target distance band over which Z-Target smoothly shifts its aim origin
/// from the character pivot (`cam + 0x24..0x2C`) toward the camera eye (`cam + 0x00..0x08`),
/// preventing `atan2` flip singularities during point-blank melee combos.
const ZTARGET_MELEE_EYE_BLEND_START: f32 = 5.0;
const ZTARGET_MELEE_EYE_BLEND_END: f32 = 2.0;
/// Maximum per-tick (at 30 Hz) tight-hold angular step during point-blank melee combat.
const ZTARGET_MELEE_MAX_STEP: f32 = 0.18;
/// Aerial / Sky Jump / jump-pad camera mode (`cam_mgr + 0xBC0`, picked by `f_0080A474`).
/// Unlike modes 5 and 6, `f_007462A4` also discards player camera deltas when mode 8 is
/// active (`[sp + 4] == 8`), and `f_0080A474` gates on `[cam_info + 0xCC] == 0`
/// (`cam_mgr + 0x164`, set by `f_006D75A8` while touching the bottom screen or attacking).
const CAM_MODE_AERIAL: u8 = 8;
/// `[cam_mgr + 0xBC0]`: mode 8 aerial / Sky Jump camera module.
const CAM_MGR_MODE8: u32 = 0xBC0;
/// `[cam_mgr + 0xC08]` (`0xBC0 + 0x48`): non-zero while Sky Jump / jump-pad camera is active.
const CAM_MGR_MODE8_ENABLED: u32 = 0xC08;
/// `[cam_mgr + 0x164]` (`cam_info = cam_mgr + 0x98`, `+0xCC`): 1 while touching screen or attacking.
const CAM_INFO_TOUCH_ACTIVE: u32 = 0x164;
/// `[cam_mgr + 0x168]` (`cam_info + 0xD0`): seconds since `CAM_INFO_TOUCH_ACTIVE` last changed.
const CAM_INFO_TOUCH_ELAPSED: u32 = 0x168;
/// `[module + 0x08]`: fade weight (`0.0..1.0`) stepped by `f_007460EC`.
const TURN_FADE: u32 = 0x08;
/// `[module + 0x0C]`: fade timer elapsed time (`f_005BF8B8` / `f_0029F6F8`).
const TURN_FADE_ELAPSED: u32 = 0x0C;
/// `[module + 0x88]`: the request being served, -1 for none.
const TURN_REQUEST: u32 = 0x88;
/// `[module + 0x8C]`: cleared alongside the request when it ends.
const TURN_REQUEST_FLAG: u32 = 0x8C;
/// `[module + 0x11]`: 0 starting, 1 turning/finishing, 2 done.
const TURN_STATE: u32 = 0x11;
const TURN_STATE_DONE: u8 = 2;

/// Land reticle steering seen by `override_006d2abc` this tick (it consumes the
/// reticle delta before `f_007462A4` runs).
static LAND_RETICLE_STEERED: AtomicBool = AtomicBool::new(false);
static LAND_STEER_TICKS: AtomicU32 = AtomicU32::new(0);
/// Latches true once the player steers during an active mode 8 jump (Sky Jump /
/// jump pad) so briefly holding aim steady mid-air does not let mode 8 snap the
/// camera back behind Pit; clears automatically when `[cam_mgr + 0xC08]` drops to 0.
static LAND_AERIAL_CAMERA_RELEASED: AtomicBool = AtomicBool::new(false);

/// Whether one tick of land aim mailbox input is the player steering the camera:
/// a Z-target / recenter command or enough reticle / free camera movement.
/// Centering only the reticle (`MLRC`) keeps the camera, so it is not.
pub fn land_camera_steer_input(mark: u32, dx: f32, dy: f32, cam_dx: f32, cam_dy: f32) -> bool {
    match mark {
        MOUSE_LOOK_RECENTER | MOUSE_LOOK_HOLD | MOUSE_LOOK_CENTER => return true,
        MOUSE_LOOK | MOUSE_LOOK_FREE => {}
        _ => return false,
    }
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    let reticle = finite(dx).hypot(finite(dy));
    let camera = finite(cam_dx).hypot(finite(cam_dy));
    reticle + camera >= LAND_STEER_MIN_PX
}

/// Advances the steering hold: refilled by input, otherwise counts down. The
/// player is steering while the result is non-zero.
pub fn step_land_steer_hold(ticks: u32, input: bool) -> u32 {
    if input {
        if native_60fps_active() {
            LAND_STEER_HOLD_TICKS * 2
        } else {
            LAND_STEER_HOLD_TICKS
        }
    } else {
        ticks.saturating_sub(1)
    }
}

/// Whether a turn module should give way: the player steers while it holds a
/// request, is still finishing a turn (`state != 2` after `req` expired to `-1`),
/// or still has a non-zero fade weight pulling the camera back.
pub fn turn_yields_to_player(steering: bool, request: u32, state: u8, fade: f32) -> bool {
    steering && (request != u32::MAX || state != TURN_STATE_DONE || (fade.is_finite() && fade > 0.0))
}

/// If `f_00703268` selected `cancelled_mode` for this tick, returns `Some(2)`
/// (normal free land camera) so `f_007F0660` / `f_00809F4C` skip the turn later
/// in the same tick instead of pulling the camera back on re-submitted requests.
pub fn cancelled_active_camera_mode(current_mode: u8, cancelled_mode: u8) -> Option<u8> {
    (current_mode == cancelled_mode).then_some(CAM_MODE_FREE)
}

/// Tracks whether the player has taken manual camera control during an active
/// mode 8 aerial launch (Sky Jump / jump pad). Once released, mode 8 stays yielded
/// until Pit lands (`mode8_enabled == false`) so steady mid-air aiming is not
/// yanked back behind Pit.
pub fn step_aerial_camera_release(released: bool, mode8_enabled: bool, steering: bool) -> bool {
    if !mode8_enabled {
        false
    } else {
        released || steering
    }
}

/// Whether `override_006d2abc` should report touch-active camera state
/// (`[cam_mgr + 0x164] = 1`, `[cam_mgr + 0x168] = 0.0`) before `f_00703268` picks
/// this tick's land camera mode (#83).
pub fn should_mark_land_cam_touch_active(steering: bool, aerial_released: bool) -> bool {
    steering || aerial_released
}

/// Bridges player mouse / stick / gyro land steering into KIU's native
/// `[cam_info + 0xCC]` / `[cam_info + 0xD0]` touch-active camera fields right after
/// `f_006D75A8` and right before `f_00703B68` -> `f_00703268` picks this tick's
/// camera mode. On 3DS hardware, touching the bottom screen sets `+0xCC = 1` and
/// resets `+0xD0 = 0.0`, which makes Sky Jump / jump-pad mode 8 (`f_0080A474`)
/// yield cleanly to normal free camera mode 2 so `f_007462A4` accepts player
/// rotation and `f_0080A65C` does not pull the camera back.
unsafe fn sync_land_cam_touch_before_mode_pick(
    ctx: &mut Context,
    cam_mgr: u32,
    mark: u32,
    dx: f32,
    dy: f32,
) {
    if !valid_heap_ptr(cam_mgr) {
        LAND_AERIAL_CAMERA_RELEASED.store(false, Ordering::Relaxed);
        return;
    }
    let (free_dx, free_dy) = unsafe { (read_f32(ctx, FREE_CAM_DX), read_f32(ctx, FREE_CAM_DY)) };
    let steer_now = land_camera_steer_input(mark, dx, dy, free_dx, free_dy);
    let steering = steer_now || LAND_STEER_TICKS.load(Ordering::Relaxed) > 0;
    let mode8_enabled = unsafe { mem_read8(ctx, cam_mgr + CAM_MGR_MODE8_ENABLED) != 0 };
    let aerial_released = step_aerial_camera_release(
        LAND_AERIAL_CAMERA_RELEASED.load(Ordering::Relaxed),
        mode8_enabled,
        steering,
    );
    LAND_AERIAL_CAMERA_RELEASED.store(aerial_released, Ordering::Relaxed);
    if should_mark_land_cam_touch_active(steering, aerial_released) {
        unsafe {
            mem_write8(ctx, cam_mgr + CAM_INFO_TOUCH_ACTIVE, 1);
            mem_write32(ctx, cam_mgr + CAM_INFO_TOUCH_ELAPSED, 0);
            if mode8_enabled {
                mem_write32(ctx, cam_mgr + CAM_MGR_MODE8 + TURN_FADE, 0);
                mem_write32(ctx, cam_mgr + CAM_MGR_MODE8 + TURN_FADE_ELAPSED, 0);
            }
        }
    }
}

/// Whether the host mailbox carries an active manual on-foot camera control command.
#[inline]
pub fn is_manual_land_camera_mark(mark: u32) -> bool {
    matches!(
        mark,
        MOUSE_LOOK
            | MOUSE_LOOK_FREE
            | MOUSE_LOOK_RECENTER
            | MOUSE_LOOK_HOLD
            | MOUSE_LOOK_CENTER
            | MOUSE_RETICLE_CENTER
    )
}

/// Computes the Z-Target aim origin `(ox, oy, oz)` by smoothly blending from the character
/// pivot `(px, py, pz)` toward the camera eye `(ex, ey, ez)` at point-blank melee range
/// (`horiz < 5.0`), eliminating `atan2` flip singularities when lunging through an enemy.
#[inline]
pub fn ztarget_aim_origin(
    px: f32,
    py: f32,
    pz: f32,
    ex: f32,
    ey: f32,
    ez: f32,
    tx: f32,
    tz: f32,
) -> (f32, f32, f32) {
    let horiz = (tx - px).hypot(tz - pz);
    if horiz < ZTARGET_MELEE_EYE_BLEND_START && ex.is_finite() && ey.is_finite() && ez.is_finite() {
        let span = ZTARGET_MELEE_EYE_BLEND_START - ZTARGET_MELEE_EYE_BLEND_END;
        let t = ((ZTARGET_MELEE_EYE_BLEND_START - horiz) / span).clamp(0.0, 1.0);
        (px + (ex - px) * t, py + (ey - py) * t, pz + (ez - pz) * t)
    } else {
        (px, py, pz)
    }
}

/// Computes the per-tick `(dyaw, dpitch)` step while tightly locked onto a Z-Target enemy,
/// scaling for Native 60 FPS and smoothly damping point-blank melee swings (`horiz < 5.0`)
/// so close-range combos never violently whip the camera.
#[inline]
pub fn ztarget_tight_step_rate(
    yaw_err: f32,
    pitch_err: f32,
    horiz: f32,
    is_60fps: bool,
) -> (f32, f32) {
    let rate_scale = if is_60fps { 0.5_f32 } else { 1.0_f32 };
    if horiz < ZTARGET_MELEE_EYE_BLEND_START {
        let cap = ZTARGET_MELEE_MAX_STEP * rate_scale;
        (
            slew_step_rate(yaw_err, is_60fps).clamp(-cap, cap),
            slew_step_rate(pitch_err, is_60fps).clamp(-cap, cap),
        )
    } else {
        let cap = ZTARGET_MAX_STEP * rate_scale;
        (yaw_err.clamp(-cap, cap), pitch_err.clamp(-cap, cap))
    }
}

/// Runs in `f_007462A4`, after this tick's camera mode was picked (`f_00703268`)
/// and before the turn modules (`f_007F0660` / `f_00809F4C` / `f_0080A65C`) run:
/// while the player steers, cancels the turns that hardware lets the player interrupt.
unsafe fn yield_auto_turns_to_player(ctx: &mut Context, cam_mgr: u32) {
    let mark = unsafe { mem_read32(ctx, MAILBOX) };
    let reticle_steered = LAND_RETICLE_STEERED.swap(false, Ordering::Relaxed);
    // No-reticle land actors (Ch 18 Magnus/Dog/Girl, Exo Tank) have `[reticle + 0xD5] == 1`,
    // so `override_006d2abc` leaves `MAILBOX + 4/+8` unconsumed for `override_007462a4`.
    // Inspect them here as well so mouse/stick steering still cancels auto-turns (#97).
    let (mb_dx, mb_dy) = if mark == MOUSE_LOOK || mark == MOUSE_LOOK_FREE {
        unsafe {
            (
                f32::from_bits(mem_read32(ctx, MAILBOX + 4)),
                f32::from_bits(mem_read32(ctx, MAILBOX + 8)),
            )
        }
    } else {
        (0.0, 0.0)
    };
    let (cam_dx, cam_dy) = unsafe { (read_f32(ctx, FREE_CAM_DX), read_f32(ctx, FREE_CAM_DY)) };
    let input = reticle_steered || land_camera_steer_input(mark, mb_dx, mb_dy, cam_dx, cam_dy);
    let ticks = step_land_steer_hold(LAND_STEER_TICKS.load(Ordering::Relaxed), input);
    LAND_STEER_TICKS.store(ticks, Ordering::Relaxed);
    if !valid_heap_ptr(cam_mgr) {
        LAND_AERIAL_CAMERA_RELEASED.store(false, Ordering::Relaxed);
        return;
    }
    let steering = ticks > 0;
    if steering {
        unsafe {
            mem_write8(ctx, cam_mgr + CAM_INFO_TOUCH_ACTIVE, 1);
            mem_write32(ctx, cam_mgr + CAM_INFO_TOUCH_ELAPSED, 0);
        }
    }
    let mode8_enabled = unsafe { mem_read8(ctx, cam_mgr + CAM_MGR_MODE8_ENABLED) != 0 };
    let aerial_released = step_aerial_camera_release(
        LAND_AERIAL_CAMERA_RELEASED.load(Ordering::Relaxed),
        mode8_enabled,
        steering,
    );
    LAND_AERIAL_CAMERA_RELEASED.store(aerial_released, Ordering::Relaxed);
    if aerial_released {
        unsafe {
            mem_write8(ctx, cam_mgr + CAM_INFO_TOUCH_ACTIVE, 1);
            mem_write32(ctx, cam_mgr + CAM_INFO_TOUCH_ELAPSED, 0);
            mem_write32(ctx, cam_mgr + CAM_MGR_MODE8 + TURN_FADE, 0);
            mem_write32(ctx, cam_mgr + CAM_MGR_MODE8 + TURN_FADE_ELAPSED, 0);
            let active_mode = mem_read8(ctx, cam_mgr + CAM_MGR_ACTIVE_MODE);
            if let Some(new_mode) = cancelled_active_camera_mode(active_mode, CAM_MODE_AERIAL) {
                mem_write8(ctx, cam_mgr + CAM_MGR_ACTIVE_MODE, new_mode);
            }
            // Fallback in case `f_00703268` already passed mode 8 via `[sp + 4]`
            // (e.g. first tick after loading a savestate mid-jump): `f_007462A4`
            // discards `s0, s1` whenever stack arg `[sp + 4] == 8`.
            let sp = ctx.r[13];
            if valid_guest_ptr(sp) && mem_read32(ctx, sp + 4) == CAM_MODE_AERIAL as u32 {
                mem_write32(ctx, sp + 4, CAM_MODE_FREE as u32);
            }
        }
    }
    for (offset, turn_mode) in PLAYER_CANCELLABLE_TURNS {
        let module = cam_mgr + offset;
        unsafe {
            let req = mem_read32(ctx, module + TURN_REQUEST);
            let state = mem_read8(ctx, module + TURN_STATE);
            let fade = read_f32(ctx, module + TURN_FADE);
            if turn_yields_to_player(steering, req, state, fade) {
                mem_write32(ctx, module + TURN_REQUEST, u32::MAX);
                mem_write8(ctx, module + TURN_REQUEST_FLAG, 0xFF);
                mem_write8(ctx, module + TURN_STATE, TURN_STATE_DONE);
                mem_write32(ctx, module + TURN_FADE, 0);
                mem_write32(ctx, module + TURN_FADE_ELAPSED, 0);
                let active_mode = mem_read8(ctx, cam_mgr + CAM_MGR_ACTIVE_MODE);
                if let Some(new_mode) = cancelled_active_camera_mode(active_mode, turn_mode) {
                    mem_write8(ctx, cam_mgr + CAM_MGR_ACTIVE_MODE, new_mode);
                }
            }
        }
    }
}

def_override!(fn override_006d2abc<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let (reticle, cam_mgr) = {
            let ctx = &(*aot_ctx).ctx;
            (ctx.r[0], ctx.r[1])
        };

        // Sync `cam_mgr + 0x2BC` FOV coupling before `f_006D2ABC`.
        if valid_guest_ptr(cam_mgr) {
            let ctx = &mut (*aot_ctx).ctx;
            let cur_aspect = read_f32(ctx, cam_mgr + 0x2BC);
            let want_aspect = target_aspect();
            if is_top_screen_camera_aspect(cam_mgr, cur_aspect) && (cur_aspect - want_aspect).abs() > 1e-4 {
                mem_write32(ctx, cam_mgr + 0x2BC, want_aspect.to_bits());
            }
        }

        // Apply reticle deltas / snaps BEFORE `f_006D2ABC` runs (matching `f_006D1FF0` timing):
        // previously we added `(dx, dy)` *after* `call_original`, leaving any downward move past
        // `y = 168` sitting in `[reticle + 0xA8]` until the next tick. On that next tick,
        // `f_006D14F0` (`0x006D1744`) executes `y_max = max(y_max, reticle.y)`, widening the box
        // floor to `reticle.y` so `f_006D2ABC` saw 0 downward overflow and could never pan down.
        // Applying `(dx, dy)` first makes `f_006D2ABC` clamp to `140..260 x 48..168` on the very
        // same tick and feed symmetric up/down camera pan overflow into `[cam_mgr + 0xD38, 0xD3C]`.
        if valid_heap_ptr(reticle) {
            let ctx = &mut (*aot_ctx).ctx;
            // Report `GAME_FLYING` for full-screen Air/Orbit modes (`0x81 == 0`) without
            // clobbering `GAME_ON_FOOT` / `GAME_VEHICLE` when `0x81 != 0`.
            let on_land = mem_read8(ctx, reticle + 0x81) != 0;
            if !on_land {
                mem_write32(ctx, MAILBOX + 12, GAME_FLYING);
                LAND_AERIAL_CAMERA_RELEASED.store(false, Ordering::Relaxed);
            }

            let mark = mem_read32(ctx, MAILBOX);
            if on_land {
                // Bridge mouse/stick/gyro steering into `CAM_INFO_TOUCH_ACTIVE` even for
                // no-reticle land actors (Ch 18 Magnus/Dog/Girl, Exo Tank) where `[reticle + 0xD5] == 1`.
                let (steer_dx, steer_dy) = if mark == MOUSE_LOOK || mark == MOUSE_LOOK_FREE {
                    (
                        f32::from_bits(mem_read32(ctx, MAILBOX + 4)),
                        f32::from_bits(mem_read32(ctx, MAILBOX + 8)),
                    )
                } else {
                    (0.0, 0.0)
                };
                sync_land_cam_touch_before_mode_pick(ctx, cam_mgr, mark, steer_dx, steer_dy);
            }

            if mem_read8(ctx, reticle + 0xD5) == 0 {
                // Keep KIU's aiming reticle active/visible even while the touchscreen stylus is up.
                let flags84 = mem_read32(ctx, reticle + 0x84);
                mem_write32(ctx, reticle + 0x84, flags84 | 2);

                if mark == MOUSE_LOOK_RECENTER
                    || mark == MOUSE_LOOK_HOLD
                    || mark == MOUSE_LOOK_CENTER
                    || mark == MOUSE_RETICLE_CENTER
                {
                    if mark == MOUSE_RETICLE_CENTER {
                        mem_write32(ctx, MAILBOX, MOUSE_LOOK);
                        mem_write32(ctx, MAILBOX + 4, 0);
                        mem_write32(ctx, MAILBOX + 8, 0);
                    }
                    let cx_raw = read_f32(ctx, reticle + 0xE4);
                    let cy_base = read_f32(ctx, reticle + 0xEC);
                    let cx = if cx_raw.is_finite() && cx_raw > 0.0 && cx_raw < 400.0 {
                        cx_raw
                    } else {
                        200.0
                    };
                    let base_y = if cy_base.is_finite() && cy_base > 0.0 && cy_base < 240.0 {
                        cy_base
                    } else {
                        120.0
                    };
                    let ratio = read_crosshair_ratio(ctx, cam_mgr);
                    let cy = (base_y * (1.0 - ratio)).clamp(0.0, 240.0);
                    mem_write32(ctx, reticle + 0xA4, cx.to_bits());
                    mem_write32(ctx, reticle + 0xA8, cy.to_bits());
                    mem_write32(ctx, reticle + 0x208, 0);
                    mem_write32(ctx, reticle + 0x20C, 0);
                } else if mark == MOUSE_AIM_RECENTER {
                    mem_write32(ctx, MAILBOX, MOUSE_AIM);
                    mem_write32(ctx, MAILBOX + 4, 0);
                    mem_write32(ctx, MAILBOX + 8, 0);
                    let cx = f32::from_bits(mem_read32(ctx, reticle + 0x2EC));
                    let cy = f32::from_bits(mem_read32(ctx, reticle + 0x2F0));
                    let x = if cx.is_finite() && cx > 0.0 && cx < 400.0 { cx } else { 200.0 };
                    let y = if cy.is_finite() && cy > 0.0 && cy < 240.0 { cy } else { 120.5 };
                    mem_write32(ctx, reticle + 0xA4, x.to_bits());
                    mem_write32(ctx, reticle + 0xA8, y.to_bits());
                    mem_write32(ctx, reticle + 0x208, 0);
                    mem_write32(ctx, reticle + 0x20C, 0);
                } else if mark == MOUSE_LOOK || mark == MOUSE_AIM || mark == MOUSE_LOOK_FREE {
                    let dx = f32::from_bits(mem_read32(ctx, MAILBOX + 4));
                    let dy = f32::from_bits(mem_read32(ctx, MAILBOX + 8));
                    if land_camera_steer_input(mark, dx, dy, 0.0, 0.0) {
                        LAND_RETICLE_STEERED.store(true, Ordering::Relaxed);
                    }
                    if dx != 0.0 || dy != 0.0 {
                        mem_write32(ctx, MAILBOX + 4, 0);
                        mem_write32(ctx, MAILBOX + 8, 0);
                    }
                    // When purely free-panning (`MLKF`) with 0 reticle delta, keep reticle as-is.
                    if mark != MOUSE_LOOK_FREE || dx != 0.0 || dy != 0.0 {
                        let mut x = f32::from_bits(mem_read32(ctx, reticle + 0xA4));
                        let mut y = f32::from_bits(mem_read32(ctx, reticle + 0xA8));
                        if !x.is_finite() {
                            x = 200.0;
                        }
                        if !y.is_finite() {
                            y = 120.5;
                        }
                        if dx.is_finite() && dy.is_finite() {
                            x += dx;
                            y += dy;
                        }
                        x = x.clamp(0.0, 400.0);
                        y = y.clamp(0.0, 240.0);
                        mem_write32(ctx, reticle + 0xA4, x.to_bits());
                        mem_write32(ctx, reticle + 0xA8, y.to_bits());
                    }
                }
            } else if !on_land {
                LAND_AERIAL_CAMERA_RELEASED.store(false, Ordering::Relaxed);
            }
        }

        if !call_original(aot_ctx, orig_body, R::ADDRS.fn_air_reticle_delta) {
            return;
        }

        if valid_heap_ptr(reticle) {
            let ctx = &mut (*aot_ctx).ctx;
            if mem_read8(ctx, reticle + 0xD5) == 0 {
                let flags84 = mem_read32(ctx, reticle + 0x84);
                mem_write32(ctx, reticle + 0x84, flags84 | 2);
            }
        }
    }
});

// ---------------------------------------------------------------------------
// 3. On-Foot / Vehicle Mouse Look + Z-Targeting (`kiu_mouse_look.c`)
// ---------------------------------------------------------------------------

#[inline]
unsafe fn read_f32(ctx: &mut Context, addr: u32) -> f32 {
    f32::from_bits(unsafe { mem_read32(ctx, addr) })
}

#[inline]
fn valid_heap_ptr(p: u32) -> bool {
    (0x0800_0000..0x1800_0000).contains(&p) && (p & 3) == 0
}

#[inline]
fn valid_data_ptr(p: u32) -> bool {
    (0x0010_0000..0x1800_0000).contains(&p) && (p & 3) == 0
}

#[inline]
fn wrap_pi(a: f32) -> f32 {
    if !a.is_finite() {
        return 0.0;
    }
    const TWO_PI: f32 = 2.0 * PI_F;
    a - (a / TWO_PI).round_ties_even() * TWO_PI
}

#[inline]
fn slew_step_rate(err: f32, is_60fps: bool) -> f32 {
    let (gain, min_step, max_step) = if is_60fps {
        (
            1.0_f32 - (1.0_f32 - ZTARGET_SLEW_GAIN).sqrt(),
            ZTARGET_MIN_STEP * 0.5_f32,
            ZTARGET_MAX_STEP * 0.5_f32,
        )
    } else {
        (ZTARGET_SLEW_GAIN, ZTARGET_MIN_STEP, ZTARGET_MAX_STEP)
    };
    let a = err.abs();
    if a <= min_step {
        return err;
    }
    let step = (a * gain).clamp(min_step, max_step);
    if err < 0.0 { -step } else { step }
}

#[inline]
fn slew_step(err: f32) -> f32 {
    slew_step_rate(err, native_60fps_active())
}

unsafe fn find_target_holder(ctx: &mut Context, addrs: &KiuAddresses, entity: u32) -> u32 {
    let holder = unsafe { mem_read32(ctx, entity + 0x1F0) };
    if valid_heap_ptr(holder) {
        return holder;
    }
    let end_node = entity + 0x1A8;
    let mut cur = unsafe { mem_read32(ctx, entity + 0x1AC) };
    let mut best = end_node;
    for _ in 0..64 {
        if !valid_heap_ptr(cur) {
            break;
        }
        if unsafe { mem_read8(ctx, cur + 0x10) } == 0 {
            break;
        }
        let k = unsafe { mem_read32(ctx, cur + 0x14) };
        if k < addrs.target_comp_key {
            cur = unsafe { mem_read32(ctx, cur + 0x0C) };
        } else {
            best = cur;
            cur = unsafe { mem_read32(ctx, cur + 0x08) };
        }
    }
    if best == end_node || !valid_heap_ptr(best) {
        return 0;
    }
    if unsafe { mem_read32(ctx, best + 0x14) } > addrs.target_comp_key {
        return 0;
    }
    let found = unsafe { mem_read32(ctx, best) };
    let end_val = unsafe { mem_read32(ctx, end_node) };
    if found == end_val || !valid_heap_ptr(found) {
        return 0;
    }
    found
}

#[inline]
fn crosshair_ratio_from_fields(vfov_raw: f32, offset_raw: f32, disabled: bool) -> f32 {
    if disabled || !vfov_raw.is_finite() || !offset_raw.is_finite() || vfov_raw <= 1e-4 {
        return 0.0;
    }
    (offset_raw / (vfov_raw * 0.5)).clamp(-0.2, 0.3)
}

unsafe fn read_crosshair_ratio(ctx: &mut Context, cam_mgr: u32) -> f32 {
    if !valid_heap_ptr(cam_mgr) {
        return 0.0;
    }
    let disabled = unsafe { mem_read8(ctx, cam_mgr + 0xC08) == 1 && mem_read8(ctx, cam_mgr + 0xC04) == 1 };
    let vfov_raw = unsafe { read_f32(ctx, cam_mgr + 0x358) };
    let offset_raw = unsafe { read_f32(ctx, cam_mgr + 0x44C) };
    crosshair_ratio_from_fields(vfov_raw, offset_raw, disabled)
}

/// Computes KIU's on-foot vertical crosshair elevation angle in radians from
/// `f_005928B0` (`code420.c:2406..2570`) and `f_00575F3C` (`code400.c:5416..5431`).
///
/// KIU shifts the on-foot crosshair vertically to `y = 120 * (1 - ratio)` where
/// `ratio = clamp(offset / (vfov * 0.5), -0.2, +0.3)`. Positive `ratio` places
/// the crosshair ABOVE screen center (`y < 120`), so adding the returned angle
/// to `cam + 0x38` (where positive pitch tilts DOWN) places a world target
/// squarely under Pit's crosshair rather than at screen center.
#[inline]
fn crosshair_pitch_offset_from_fields(vfov_raw: f32, offset_raw: f32, disabled: bool) -> f32 {
    let ratio = crosshair_ratio_from_fields(vfov_raw, offset_raw, disabled);
    if ratio == 0.0 {
        return 0.0;
    }
    // `cam_mgr + 0x358` is vertical FOV (convert degrees -> radians if > 3.2).
    let vfov_rad = if vfov_raw > 3.2 { vfov_raw.to_radians() } else { vfov_raw };
    let vfov_rad = if (0.25..=2.2).contains(&vfov_rad) { vfov_rad } else { 60.0_f32.to_radians() };
    (ratio * (vfov_rad * 0.5).tan()).atan()
}

unsafe fn read_crosshair_pitch_offset(ctx: &mut Context, cam: u32) -> f32 {
    let Some(cam_mgr) = cam.checked_sub(0x278) else {
        return 0.0;
    };
    if !valid_heap_ptr(cam_mgr) {
        return 0.0;
    }
    let disabled = unsafe { mem_read8(ctx, cam_mgr + 0xC08) == 1 && mem_read8(ctx, cam_mgr + 0xC04) == 1 };
    let cam_vfov = unsafe { read_f32(ctx, cam + 0x40) };
    let vfov_raw = if cam_vfov.is_finite() && (0.15..=1.90).contains(&cam_vfov) {
        cam_vfov
    } else {
        unsafe { read_f32(ctx, cam_mgr + 0x358) }
    };
    let offset_raw = unsafe { read_f32(ctx, cam_mgr + 0x44C) };
    crosshair_pitch_offset_from_fields(vfov_raw, offset_raw, disabled)
}

/// Clears KIU's native L-tap behind-Pit camera recenter state (`cam_mgr + 0x804 + 0x11`,
/// consumed by `f_00822390` immediately after `f_007462A4`) so quick-tapping Fire while
/// Z-targeting never hijacks the camera away from the locked target.
unsafe fn suppress_native_recenter(ctx: &mut Context, cam: u32) {
    if let Some(cam_mgr) = cam.checked_sub(0x278) {
        if valid_heap_ptr(cam_mgr) {
            unsafe { mem_write8(ctx, cam_mgr + 0x815, 0) };
        }
    }
}

/// Resolves the best world-space aim point `(x, y, z)` and fine hitbox slot (`0..63`,
/// or `ZTARGET_NO_PART` for coarse AABB fallback) for `entity`.
///
/// Uses KIU's live multi-part hitbox array (`comp + 0x4C`, `0x34`-byte entries, active
/// bitset at `comp + 0x50`, world center at `hb + 0x0C..0x14`) when available so bosses
/// and wide/curved enemies aim squarely at an actual active weakpoint/body part instead
/// of empty air at the enclosing AABB midpoint.
#[allow(clippy::too_many_arguments)]
unsafe fn get_target_point(
    ctx: &mut Context,
    addrs: &KiuAddresses,
    entity: u32,
    px: f32,
    py: f32,
    pz: f32,
    aim_fx: f32,
    aim_fy: f32,
    aim_fz: f32,
    preferred_part: u8,
    require_targetable: bool,
) -> Option<((f32, f32, f32), u8)> {
    if !valid_heap_ptr(entity) {
        return None;
    }
    let holder = unsafe { find_target_holder(ctx, addrs, entity) };
    if !valid_heap_ptr(holder) {
        return None;
    }
    let comp = unsafe { mem_read32(ctx, holder + 0x20) };
    if !valid_heap_ptr(comp) {
        return None;
    }
    if (unsafe { mem_read32(ctx, comp + 0x38) } & 1) == 0 {
        return None;
    }
    let flags34 = unsafe { mem_read32(ctx, comp + 0x34) };
    if require_targetable && (flags34 & 4) == 0 {
        return None;
    }

    // Prefer active fine hitboxes (`f_00AEDD2C`, `code734.c:20451`) when present.
    if (flags34 & 2) != 0 {
        let cap = unsafe { mem_read32(ctx, comp + 0x40) };
        let count = unsafe { mem_read32(ctx, comp + 0x44) };
        let hb_arr = unsafe { mem_read32(ctx, comp + 0x4C) };
        let bitset = unsafe { mem_read32(ctx, comp + 0x50) };
        if count > 0 && cap > 0 && cap <= 64 && valid_heap_ptr(hb_arr) && valid_heap_ptr(bitset) {
            // Fast path: keep tracking the previously locked part while still active.
            if (preferred_part as u32) < cap {
                let idx = preferred_part as u32;
                let word = unsafe { mem_read32(ctx, bitset + ((idx >> 5) << 2)) };
                if ((word >> (idx & 31)) & 1) != 0 {
                    let hb = hb_arr + idx * 0x34;
                    let hx = unsafe { read_f32(ctx, hb + 0x0C) };
                    let hy = unsafe { read_f32(ctx, hb + 0x10) };
                    let hz = unsafe { read_f32(ctx, hb + 0x14) };
                    if hx.is_finite() && hy.is_finite() && hz.is_finite() {
                        return Some(((hx, hy, hz), preferred_part));
                    }
                }
            }
            // Otherwise pick the active hitbox best aligned with the crosshair aim ray.
            let mut best_pos: Option<(f32, f32, f32)> = None;
            let mut best_part = ZTARGET_NO_PART;
            let mut best_dot = -2.0_f32;
            for idx in 0..cap {
                let word = unsafe { mem_read32(ctx, bitset + ((idx >> 5) << 2)) };
                if ((word >> (idx & 31)) & 1) == 0 {
                    continue;
                }
                let hb = hb_arr + idx * 0x34;
                let hx = unsafe { read_f32(ctx, hb + 0x0C) };
                let hy = unsafe { read_f32(ctx, hb + 0x10) };
                let hz = unsafe { read_f32(ctx, hb + 0x14) };
                if !(hx.is_finite() && hy.is_finite() && hz.is_finite()) {
                    continue;
                }
                let (dx, dy, dz) = (hx - px, hy - py, hz - pz);
                let d2 = dx * dx + dy * dy + dz * dz;
                if d2 < 1e-4 {
                    continue;
                }
                let dot = (dx * aim_fx + dy * aim_fy + dz * aim_fz) / d2.sqrt();
                if dot > best_dot {
                    best_dot = dot;
                    best_pos = Some((hx, hy, hz));
                    best_part = idx as u8;
                }
            }
            if let Some(pos) = best_pos {
                return Some((pos, best_part));
            }
        }
    }

    // Coarse AABB midpoint fallback (`f_00602430`).
    let x0 = unsafe { read_f32(ctx, comp + 0x54) };
    let y0 = unsafe { read_f32(ctx, comp + 0x58) };
    let z0 = unsafe { read_f32(ctx, comp + 0x5C) };
    let x1 = unsafe { read_f32(ctx, comp + 0x60) };
    let y1 = unsafe { read_f32(ctx, comp + 0x64) };
    let z1 = unsafe { read_f32(ctx, comp + 0x68) };
    if !(x0.is_finite() && y0.is_finite() && z0.is_finite() && x1.is_finite() && y1.is_finite() && z1.is_finite()) {
        return None;
    }
    Some((((x0 + x1) * 0.5, (y0 + y1) * 0.5, (z0 + z1) * 0.5), ZTARGET_NO_PART))
}

unsafe fn entity_in_list(ctx: &mut Context, guard_addr: u32, head_addr: u32, needle: u32) -> bool {
    if (unsafe { mem_read32(ctx, guard_addr) } & 1) == 0 {
        return false;
    }
    let sentinel = unsafe { mem_read32(ctx, head_addr) };
    let mut node = unsafe { mem_read32(ctx, head_addr + 4) };
    for _ in 0..256 {
        if !valid_heap_ptr(node) {
            break;
        }
        let ent = unsafe { mem_read32(ctx, node) };
        if ent == sentinel {
            break;
        }
        if ent == needle {
            return true;
        }
        node = unsafe { mem_read32(ctx, node + 4) };
    }
    false
}

#[allow(clippy::too_many_arguments)]
unsafe fn is_live_target(
    ctx: &mut Context,
    addrs: &KiuAddresses,
    entity: u32,
    pit_entity: u32,
    px: f32,
    py: f32,
    pz: f32,
    aim_fx: f32,
    aim_fy: f32,
    aim_fz: f32,
    preferred_part: u8,
    min_dist: f32,
    max_dist: f32,
    require_targetable: bool,
) -> Option<((f32, f32, f32), u8)> {
    if !valid_heap_ptr(entity) || entity == pit_entity {
        return None;
    }
    let in_lists = unsafe {
        entity_in_list(ctx, addrs.enemy_list_guard, addrs.enemy_list_head, entity)
            || entity_in_list(ctx, addrs.fighter_list_guard, addrs.fighter_list_head, entity)
    };
    if !in_lists {
        return None;
    }
    let ((tx, ty, tz), part) = unsafe {
        get_target_point(ctx, addrs, entity, px, py, pz, aim_fx, aim_fy, aim_fz, preferred_part, require_targetable)
    }?;
    let (dx, dy, dz) = (tx - px, ty - py, tz - pz);
    let d2 = dx * dx + dy * dy + dz * dz;
    if d2 < min_dist * min_dist || d2 > max_dist * max_dist {
        return None;
    }
    Some(((tx, ty, tz), part))
}

#[inline]
fn screen_right_vec(yaw: f32) -> (f32, f32) {
    // In KIU (`YAW_PER_PIXEL < 0`), turning right decreases `yaw`, shifting
    // `(sin(yaw), cos(yaw))` toward `(-cos(yaw), sin(yaw))`.
    let (sy, cy) = yaw.sin_cos();
    (-cy, sy)
}

#[allow(clippy::too_many_arguments)]
unsafe fn scan_entity_list(
    ctx: &mut Context,
    addrs: &KiuAddresses,
    guard_addr: u32,
    head_addr: u32,
    pit_entity: u32,
    exclude_entity: u32,
    switch_dir: i8,
    require_front_cone: bool,
    px: f32,
    py: f32,
    pz: f32,
    aim_fx: f32,
    aim_fy: f32,
    aim_fz: f32,
    right_x: f32,
    right_z: f32,
    min_dist: f32,
    max_dist: f32,
    best_entity: &mut u32,
    best_part: &mut u8,
    best_score: &mut f32,
) {
    if (unsafe { mem_read32(ctx, guard_addr) } & 1) == 0 {
        return;
    }
    let sentinel = unsafe { mem_read32(ctx, head_addr) };
    let mut node = unsafe { mem_read32(ctx, head_addr + 4) };
    let min_d2 = min_dist * min_dist;
    let max_d2 = max_dist * max_dist;
    for _ in 0..256 {
        if !valid_heap_ptr(node) {
            break;
        }
        let ent = unsafe { mem_read32(ctx, node) };
        if ent == sentinel {
            break;
        }
        node = unsafe { mem_read32(ctx, node + 4) };
        if ent == pit_entity || ent == exclude_entity {
            continue;
        }
        let Some(((tx, ty, tz), part)) = (unsafe {
            get_target_point(ctx, addrs, ent, px, py, pz, aim_fx, aim_fy, aim_fz, ZTARGET_NO_PART, true)
        }) else {
            continue;
        };
        let (dx, dy, dz) = (tx - px, ty - py, tz - pz);
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 < min_d2 || d2 > max_d2 {
            continue;
        }
        let dist = d2.sqrt();
        let inv_dist = 1.0 / dist;
        let fwd_dot = (dx * aim_fx + dy * aim_fy + dz * aim_fz) * inv_dist;
        if require_front_cone && fwd_dot < ZTARGET_MIN_FWD_DOT {
            continue;
        }
        let score = if switch_dir != 0 {
            let right_proj = (dx * right_x + dz * right_z) * inv_dist;
            let dir_proj = if switch_dir > 0 { right_proj } else { -right_proj };
            if dir_proj < 0.05 {
                continue;
            }
            dir_proj * (1.0 + dist / 80.0)
        } else if require_front_cone {
            // Tier 1 (on-screen ±65° up to 160u): prioritize the enemy closest to the
            // player's crosshair ray, with a gentle distance weight so closer enemies
            // win ties while sniping across an arena still locks cleanly.
            let ang_err = fwd_dot.clamp(-1.0, 1.0).acos();
            (ang_err / ZTARGET_FOV_RAD) * (1.0 + dist / 80.0) + dist * 0.0025
        } else {
            // Tier 2 (360° fallback up to 80u when nothing is ahead): pick the nearest
            // threat (preferring flanking enemies over directly behind).
            let ang_err = fwd_dot.clamp(-1.0, 1.0).acos();
            dist * (0.65 + 0.35 * (ang_err / PI_F))
        };
        if score < *best_score {
            *best_score = score;
            *best_entity = ent;
            *best_part = part;
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn find_best_target(
    ctx: &mut Context,
    addrs: &KiuAddresses,
    pit_entity: u32,
    exclude_entity: u32,
    switch_dir: i8,
    px: f32,
    py: f32,
    pz: f32,
    cur_yaw: f32,
    aim_pitch: f32,
    min_dist: f32,
    max_dist: f32,
) -> (u32, u8) {
    let (sy, cy) = cur_yaw.sin_cos();
    let (sp, cp) = aim_pitch.sin_cos();
    let aim_fx = sy * cp;
    let aim_fy = -sp;
    let aim_fz = cy * cp;
    let (right_x, right_z) = screen_right_vec(cur_yaw);

    // Tier 1: forward on-screen cone (±65°, up to `max_dist` = 160u).
    let mut best = 0u32;
    let mut best_part = ZTARGET_NO_PART;
    let mut best_score = 1.0e30_f32;
    unsafe {
        scan_entity_list(
            ctx,
            addrs,
            addrs.enemy_list_guard,
            addrs.enemy_list_head,
            pit_entity,
            exclude_entity,
            switch_dir,
            true,
            px,
            py,
            pz,
            aim_fx,
            aim_fy,
            aim_fz,
            right_x,
            right_z,
            min_dist,
            max_dist,
            &mut best,
            &mut best_part,
            &mut best_score,
        );
        scan_entity_list(
            ctx,
            addrs,
            addrs.fighter_list_guard,
            addrs.fighter_list_head,
            pit_entity,
            exclude_entity,
            switch_dir,
            true,
            px,
            py,
            pz,
            aim_fx,
            aim_fy,
            aim_fz,
            right_x,
            right_z,
            min_dist,
            max_dist,
            &mut best,
            &mut best_part,
            &mut best_score,
        );
    }
    if best != 0 || switch_dir != 0 {
        return (best, best_part);
    }

    // Tier 2: nothing visible in front — fall back to a 360° scan within 80u so a
    // boss or flanking enemy that dashed past Pit still locks on immediately.
    let rear_max = max_dist.min(ZTARGET_REAR_FALLBACK_RANGE);
    let mut rear_score = 1.0e30_f32;
    unsafe {
        scan_entity_list(
            ctx,
            addrs,
            addrs.enemy_list_guard,
            addrs.enemy_list_head,
            pit_entity,
            exclude_entity,
            0,
            false,
            px,
            py,
            pz,
            aim_fx,
            aim_fy,
            aim_fz,
            right_x,
            right_z,
            min_dist,
            rear_max,
            &mut best,
            &mut best_part,
            &mut rear_score,
        );
        scan_entity_list(
            ctx,
            addrs,
            addrs.fighter_list_guard,
            addrs.fighter_list_head,
            pit_entity,
            exclude_entity,
            0,
            false,
            px,
            py,
            pz,
            aim_fx,
            aim_fy,
            aim_fz,
            right_x,
            right_z,
            min_dist,
            rear_max,
            &mut best,
            &mut best_part,
            &mut rear_score,
        );
    }
    (best, best_part)
}

/// Applies `(yaw, pitch)` directly to KIU's on-foot camera struct, matching the
/// exact 8-float commit performed by `f_006063E8` (`cam+0x34/0x38`, `cam+0x0C..0x14`
/// forward vector, and `cam+0x00..0x08` eye position) without `f_0090AE6C` spring
/// damping or deadzone stalls.
unsafe fn apply_cam_angles(ctx: &mut Context, cam: u32, yaw: f32, pitch: f32) {
    let yaw = wrap_pi(yaw);
    let pitch = pitch.clamp(-ZTARGET_PITCH_LIMIT, ZTARGET_PITCH_LIMIT);
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    let fx = sy * cp;
    let fy = -sp;
    let fz = cy * cp;
    unsafe {
        mem_write32(ctx, cam + 0x34, yaw.to_bits());
        mem_write32(ctx, cam + 0x38, pitch.to_bits());
        mem_write32(ctx, cam + 0x0C, fx.to_bits());
        mem_write32(ctx, cam + 0x10, fy.to_bits());
        mem_write32(ctx, cam + 0x14, fz.to_bits());
        let dist = read_f32(ctx, cam + 0x30);
        let px = read_f32(ctx, cam + 0x24);
        let py = read_f32(ctx, cam + 0x28);
        let pz = read_f32(ctx, cam + 0x2C);
        if dist.is_finite() && px.is_finite() && py.is_finite() && pz.is_finite() {
            mem_write32(ctx, cam + 0x00, (px - fx * dist).to_bits());
            mem_write32(ctx, cam + 0x04, (py - fy * dist).to_bits());
            mem_write32(ctx, cam + 0x08, (pz - fz * dist).to_bits());
        }
    }
}

def_override!(fn override_007462a4<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ec = &mut *aot_ctx;
        let ctrl = ec.ctx.r[0];
        let cam = ec.ctx.r[1];
        let cam_ok = (0x0800_0278..0x1800_0000).contains(&cam) && (cam & 3) == 0;
        if cam_ok {
            // This tick's camera mode is picked by now (`f_00703268`), and the turn
            // modules (`f_007F0660` / `f_00809F4C`) run right after `f_007462A4`.
            yield_auto_turns_to_player(&mut ec.ctx, cam - 0x278);
        }
        let in_vehicle = cam_ok && mem_read8(&mut ec.ctx, cam - 0xFF) != 0xFF;
        mem_write32(&mut ec.ctx, MAILBOX + 12, if in_vehicle { 3 } else { 1 });

        let mut dist_modified = false;
        if cam_ok {
            let (smooth_dist, smooth_fov) = {
                let target_dist = land_camera_distance();
                let target_fov = land_fov_offset();
                let cs = cam_smooth_state(&mut ec.plugin_state);
                let init = cs.initialized != 0;
                cs.dist_scale = step_land_camera_smooth(cs.dist_scale, target_dist, init, 0.002);
                cs.fov_offset_deg =
                    step_land_camera_smooth(cs.fov_offset_deg, target_fov, init, 0.05);
                cs.initialized = 1;
                (cs.dist_scale, cs.fov_offset_deg)
            };
            let orig_dist = read_f32(&mut ec.ctx, cam + 0x30);
            let orig_vfov = read_f32(&mut ec.ctx, cam + 0x40);
            let cam_mgr = cam - 0x278;
            let scope_t = read_f32(&mut ec.ctx, cam_mgr + 0x358 + 0x18);
            let (new_dist, new_vfov) = compute_effective_land_camera(
                orig_dist,
                orig_vfov,
                smooth_dist,
                smooth_fov,
                scope_t,
            );
            if let Some(vfov) = new_vfov {
                mem_write32(&mut ec.ctx, cam + 0x40, vfov.to_bits());
            }
            if let Some(dist) = new_dist {
                mem_write32(&mut ec.ctx, cam + 0x30, dist.to_bits());
                dist_modified = true;
            }
        }

        let mut direct_angles: Option<(f32, f32)> = None;
        let mark = mem_read32(&mut ec.ctx, MAILBOX);
        if cam_ok && !in_vehicle && is_manual_land_camera_mark(mark) {
            // Suppress Mode 1 walk-follow (`f_007CAB04`, sole consumer of `cam_mgr + 0x464`)
            // during manual on-foot mouse/stick play so Magnus/Dog/Girl's 100% strafe pull
            // (and Pit's diagonal drift) never fights player aiming (#97).
            mem_write32(&mut ec.ctx, (cam - 0x278) + CAM_MGR_WALK_FOLLOW_STRENGTH, 0);
        }
        let mut free_dx = f32::from_bits(mem_read32(&mut ec.ctx, FREE_CAM_DX));
        let mut free_dy = f32::from_bits(mem_read32(&mut ec.ctx, FREE_CAM_DY));
        mem_write32(&mut ec.ctx, FREE_CAM_DX, 0);
        mem_write32(&mut ec.ctx, FREE_CAM_DY, 0);
        if !free_dx.is_finite() {
            free_dx = 0.0;
        }
        if !free_dy.is_finite() {
            free_dy = 0.0;
        }

        if mark == MOUSE_RETICLE_CENTER {
            // `Y` centers only the on-foot reticle (`override_006d2abc`); leave camera untouched,
            // except any concurrent direct free-camera pan delta (`FREE_CAM_DX/DY`).
            *zstate(&mut ec.plugin_state) = ZTargetState::default();
            if free_dx != 0.0 || free_dy != 0.0 {
                let s0 = vfp_s(&ec.ctx, 0);
                let s1 = vfp_s(&ec.ctx, 1);
                vfp_set_s(&mut ec.ctx, 0, s0 + free_dx * YAW_PER_PIXEL);
                vfp_set_s(&mut ec.ctx, 1, s1 + free_dy * PITCH_PER_PIXEL);
            }
        } else if mark == MOUSE_LOOK
            || mark == MOUSE_LOOK_FREE
            || mark == MOUSE_LOOK_RECENTER
            || mark == MOUSE_LOOK_HOLD
            || mark == MOUSE_LOOK_CENTER
        {
            let mut across = f32::from_bits(mem_read32(&mut ec.ctx, MAILBOX + 4));
            let mut down = f32::from_bits(mem_read32(&mut ec.ctx, MAILBOX + 8));
            mem_write32(&mut ec.ctx, MAILBOX + 4, 0);
            mem_write32(&mut ec.ctx, MAILBOX + 8, 0);
            if !across.is_finite() {
                across = 0.0;
            }
            if !down.is_finite() {
                down = 0.0;
            }
            across += free_dx;
            down += free_dy;

            if !cam_ok {
                *zstate(&mut ec.plugin_state) = ZTargetState::default();
                let s0 = vfp_s(&ec.ctx, 0);
                let s1 = vfp_s(&ec.ctx, 1);
                vfp_set_s(&mut ec.ctx, 0, s0 + across * YAW_PER_PIXEL);
                vfp_set_s(&mut ec.ctx, 1, s1 + down * PITCH_PER_PIXEL);
                call_original(aot_ctx, orig_body, R::ADDRS.fn_land_camera);
                return;
            }

            let pit_entity = mem_read32(&mut ec.ctx, cam - 0x1B8);
            let mut pit_yaw = read_f32(&mut ec.ctx, cam - 0x178);
            let ex = read_f32(&mut ec.ctx, cam + 0x00);
            let ey = read_f32(&mut ec.ctx, cam + 0x04);
            let ez = read_f32(&mut ec.ctx, cam + 0x08);
            let px = read_f32(&mut ec.ctx, cam + 0x24);
            let py = read_f32(&mut ec.ctx, cam + 0x28);
            let pz = read_f32(&mut ec.ctx, cam + 0x2C);
            let mut cur_yaw = read_f32(&mut ec.ctx, cam + 0x34);
            let mut cur_pitch = read_f32(&mut ec.ctx, cam + 0x38);
            let min_dist = if in_vehicle { ZTARGET_MIN_DIST_VEHICLE } else { ZTARGET_MIN_DIST_FOOT };

            if !cur_yaw.is_finite() {
                cur_yaw = 0.0;
            }
            if !cur_pitch.is_finite() {
                cur_pitch = 0.0;
            }
            if !pit_yaw.is_finite() {
                pit_yaw = cur_yaw;
            }

            let pitch_off = read_crosshair_pitch_offset(&mut ec.ctx, cam);
            let aim_pitch = cur_pitch - pitch_off;
            let (sy, cy) = cur_yaw.sin_cos();
            let (sp, cp) = aim_pitch.sin_cos();
            let (aim_fx, aim_fy, aim_fz) = (sy * cp, -sp, cy * cp);

            let ztarget_allowed = !multiplayer_active();
            let mut holding = ztarget_allowed && mark == MOUSE_LOOK_HOLD;
            let pos_ok = px.is_finite() && py.is_finite() && pz.is_finite();
            if !ztarget_allowed && zstate(&mut ec.plugin_state).locked_entity != 0 {
                *zstate(&mut ec.plugin_state) = ZTargetState::default();
            }
            if zstate(&mut ec.plugin_state).switch_cd > 0 {
                zstate(&mut ec.plugin_state).switch_cd -= 1;
            }

            if mark == MOUSE_LOOK_CENTER || (mark == MOUSE_LOOK_RECENTER && !ztarget_allowed) {
                // Dedicated behind-Pit recenter (`L3`, or `R` while Z-Targeting is disabled in
                // multiplayer): always snap cleanly behind Pit, never locking onto any target.
                mem_write32(&mut ec.ctx, MAILBOX, MOUSE_LOOK);
                holding = false;
                let z = zstate(&mut ec.plugin_state);
                z.locked_entity = 0;
                z.locked_part = ZTARGET_NO_PART;
                z.fallback_yaw = pit_yaw;
                z.active = 1;
                z.locked_on = 0;
                z.lost_ticks = 0;
                z.switch_cd = 0;
                z.snap_ticks = ztarget_tap_ticks();
            } else if mark == MOUSE_LOOK_RECENTER {
                mem_write32(&mut ec.ctx, MAILBOX, MOUSE_LOOK_HOLD);
                holding = true;
                let (ent, part) = if pos_ok {
                    find_best_target(
                        &mut ec.ctx,
                        &R::ADDRS,
                        pit_entity,
                        0,
                        0,
                        px,
                        py,
                        pz,
                        cur_yaw,
                        aim_pitch,
                        min_dist,
                        ZTARGET_MAX_RANGE,
                    )
                } else {
                    (0, ZTARGET_NO_PART)
                };
                let z = zstate(&mut ec.plugin_state);
                z.locked_entity = ent;
                z.locked_part = part;
                z.fallback_yaw = pit_yaw;
                z.active = 1;
                z.locked_on = 0;
                z.lost_ticks = 0;
                z.switch_cd = 0;
                z.snap_ticks = ztarget_tap_ticks();
            } else if (!holding || zstate(&mut ec.plugin_state).locked_entity == 0)
                && zstate(&mut ec.plugin_state).active != 0
            {
                if across.abs() > ZTARGET_CANCEL_STICK_PX || down.abs() > ZTARGET_CANCEL_STICK_PX {
                    *zstate(&mut ec.plugin_state) = ZTargetState::default();
                }
            }

            // While holding R/L3 locked onto an enemy, flicking the right stick left or
            // right switches lock to the next visible enemy in that direction.
            if ztarget_allowed
                && holding
                && zstate(&mut ec.plugin_state).locked_entity != 0
                && zstate(&mut ec.plugin_state).switch_cd == 0
                && pos_ok
                && across.abs() >= ZTARGET_SWITCH_FLICK_PX
            {
                let dir: i8 = if across > 0.0 { 1 } else { -1 };
                let prev_ent = zstate(&mut ec.plugin_state).locked_entity;
                let (next_ent, next_part) = find_best_target(
                    &mut ec.ctx,
                    &R::ADDRS,
                    pit_entity,
                    prev_ent,
                    dir,
                    px,
                    py,
                    pz,
                    cur_yaw,
                    aim_pitch,
                    min_dist,
                    ZTARGET_MAX_RANGE,
                );
                if next_ent != 0 {
                    let z = zstate(&mut ec.plugin_state);
                    z.locked_entity = next_ent;
                    z.locked_part = next_part;
                    z.active = 1;
                    z.locked_on = 0;
                    z.lost_ticks = 0;
                    z.switch_cd = ztarget_switch_cooldown();
                    z.snap_ticks = ztarget_tap_ticks();
                }
            }

            // While R/L3 is held without a locked target, keep scanning the forward cone
            // so approaching or turning toward an enemy locks on automatically.
            if ztarget_allowed && holding && zstate(&mut ec.plugin_state).locked_entity == 0 && pos_ok {
                let (found, part) = find_best_target(
                    &mut ec.ctx,
                    &R::ADDRS,
                    pit_entity,
                    0,
                    0,
                    px,
                    py,
                    pz,
                    cur_yaw,
                    aim_pitch,
                    min_dist,
                    ZTARGET_MAX_RANGE,
                );
                if found != 0 {
                    let z = zstate(&mut ec.plugin_state);
                    z.locked_entity = found;
                    z.locked_part = part;
                    z.active = 1;
                    z.locked_on = 0;
                    z.lost_ticks = 0;
                    z.snap_ticks = ztarget_tap_ticks();
                }
            }

            if zstate(&mut ec.plugin_state).active != 0 && (holding || zstate(&mut ec.plugin_state).snap_ticks > 0) {
                let mut goal_yaw = zstate(&mut ec.plugin_state).fallback_yaw;
                let mut goal_pitch = 0.0_f32;
                let mut have_goal = false;
                let mut target_pivot_horiz = f32::INFINITY;

                if zstate(&mut ec.plugin_state).locked_entity != 0 {
                    let locked_entity = zstate(&mut ec.plugin_state).locked_entity;
                    let locked_part = zstate(&mut ec.plugin_state).locked_part;
                    let lost_ticks = zstate(&mut ec.plugin_state).lost_ticks;
                    let range = if holding { ZTARGET_HOLD_MAX_RANGE } else { ZTARGET_MAX_RANGE };
                    let lock_min_dist = if holding && !in_vehicle {
                        ZTARGET_LOCKED_MIN_DIST_FOOT
                    } else {
                        min_dist
                    };
                    let live = if pos_ok {
                        match is_live_target(
                            &mut ec.ctx,
                            &R::ADDRS,
                            locked_entity,
                            pit_entity,
                            px,
                            py,
                            pz,
                            aim_fx,
                            aim_fy,
                            aim_fz,
                            locked_part,
                            lock_min_dist,
                            range,
                            true,
                        ) {
                            Some((pos, part)) => {
                                let z = zstate(&mut ec.plugin_state);
                                z.lost_ticks = 0;
                                z.locked_part = part;
                                Some(pos)
                            }
                            None if holding && lost_ticks < ztarget_flicker_grace() => {
                                let soft = is_live_target(
                                    &mut ec.ctx,
                                    &R::ADDRS,
                                    locked_entity,
                                    pit_entity,
                                    px,
                                    py,
                                    pz,
                                    aim_fx,
                                    aim_fy,
                                    aim_fz,
                                    locked_part,
                                    lock_min_dist,
                                    range,
                                    false,
                                );
                                if let Some((pos, part)) = soft {
                                    let z = zstate(&mut ec.plugin_state);
                                    z.lost_ticks = z.lost_ticks.saturating_add(1);
                                    z.locked_part = part;
                                    Some(pos)
                                } else {
                                    None
                                }
                            }
                            None => None,
                        }
                    } else {
                        None
                    };
                    if let Some((tx, ty, tz)) = live {
                        target_pivot_horiz = (tx - px).hypot(tz - pz);
                        let (ox, oy, oz) = ztarget_aim_origin(px, py, pz, ex, ey, ez, tx, tz);
                        let (dx, dy, dz) = (tx - ox, ty - oy, tz - oz);
                        goal_yaw = dx.atan2(dz);
                        // Compensate for KIU's vertical crosshair offset (`f_005928B0`) so the
                        // locked hitbox lands squarely inside Pit's reticle rather than below it.
                        goal_pitch = ((-dy).atan2(dx.hypot(dz)) + pitch_off)
                            .clamp(-ZTARGET_PITCH_LIMIT, ZTARGET_PITCH_LIMIT);
                        have_goal = true;
                    } else if holding && pos_ok {
                        let (next_ent, next_part) = find_best_target(
                            &mut ec.ctx,
                            &R::ADDRS,
                            pit_entity,
                            0,
                            0,
                            px,
                            py,
                            pz,
                            cur_yaw,
                            aim_pitch,
                            min_dist,
                            ZTARGET_MAX_RANGE,
                        );
                        let z = zstate(&mut ec.plugin_state);
                        z.locked_entity = next_ent;
                        z.locked_part = next_part;
                        z.locked_on = 0;
                        z.lost_ticks = 0;
                        let next_center = if next_ent != 0 {
                            get_target_point(
                                &mut ec.ctx,
                                &R::ADDRS,
                                next_ent,
                                px,
                                py,
                                pz,
                                aim_fx,
                                aim_fy,
                                aim_fz,
                                next_part,
                                true,
                            )
                            .map(|(p, _)| p)
                        } else {
                            None
                        };
                        if let Some((tx, ty, tz)) = next_center {
                            target_pivot_horiz = (tx - px).hypot(tz - pz);
                            let (ox, oy, oz) = ztarget_aim_origin(px, py, pz, ex, ey, ez, tx, tz);
                            let (dx, dy, dz) = (tx - ox, ty - oy, tz - oz);
                            goal_yaw = dx.atan2(dz);
                            goal_pitch = ((-dy).atan2(dx.hypot(dz)) + pitch_off)
                                .clamp(-ZTARGET_PITCH_LIMIT, ZTARGET_PITCH_LIMIT);
                            have_goal = true;
                        } else {
                            let z = zstate(&mut ec.plugin_state);
                            z.active = 0;
                            z.snap_ticks = 0;
                        }
                    } else {
                        *zstate(&mut ec.plugin_state) = ZTargetState::default();
                    }
                } else {
                    have_goal = true;
                }

                if have_goal {
                    let yaw_err = wrap_pi(goal_yaw - cur_yaw);
                    let pitch_err = goal_pitch - cur_pitch;
                    let z = zstate(&mut ec.plugin_state);
                    let tight_hold = holding
                        && z.locked_entity != 0
                        && (z.locked_on != 0
                            || (yaw_err.abs() < ZTARGET_TIGHT_LOCK_RAD
                                && pitch_err.abs() < ZTARGET_TIGHT_LOCK_RAD));
                    let (dyaw, dpitch) = if tight_hold {
                        z.locked_on = 1;
                        ztarget_tight_step_rate(
                            yaw_err,
                            pitch_err,
                            target_pivot_horiz,
                            native_60fps_active(),
                        )
                    } else {
                        (slew_step(yaw_err), slew_step(pitch_err))
                    };

                    if valid_heap_ptr(ctrl) {
                        mem_write32(&mut ec.ctx, ctrl + 0x24, 0);
                        mem_write32(&mut ec.ctx, ctrl + 0x38, 0);
                    }
                    suppress_native_recenter(&mut ec.ctx, cam);

                    // Pass zero delta to `f_007462A4` so its spring damper (`f_0090AE6C`)
                    // does not undershoot or stall our Z-target step; we commit the exact
                    // camera angles immediately after `call_original` returns.
                    vfp_set_s(&mut ec.ctx, 0, 0.0);
                    vfp_set_s(&mut ec.ctx, 1, 0.0);
                    direct_angles = Some((cur_yaw + dyaw, cur_pitch + dpitch));

                    let rem_yaw = wrap_pi(goal_yaw - (cur_yaw + dyaw)).abs();
                    let rem_pitch = (goal_pitch - (cur_pitch + dpitch)).abs();
                    let close_enough = rem_yaw < ZTARGET_DONE_EPS && rem_pitch < ZTARGET_DONE_EPS;
                    let z = zstate(&mut ec.plugin_state);
                    if z.snap_ticks > 0 {
                        z.snap_ticks -= 1;
                    }
                    if !holding {
                        if close_enough || z.snap_ticks <= 0 {
                            *z = ZTargetState::default();
                        }
                    } else if z.locked_entity == 0 && (close_enough || z.snap_ticks <= 0) {
                        z.active = 0;
                        z.snap_ticks = 0;
                    }
                }
            } else if !holding {
                *zstate(&mut ec.plugin_state) = ZTargetState::default();
            }

            if direct_angles.is_none() {
                let s0 = vfp_s(&ec.ctx, 0);
                let s1 = vfp_s(&ec.ctx, 1);
                vfp_set_s(&mut ec.ctx, 0, s0 + across * YAW_PER_PIXEL);
                vfp_set_s(&mut ec.ctx, 1, s1 + down * PITCH_PER_PIXEL);
            }
        } else {
            *zstate(&mut ec.plugin_state) = ZTargetState::default();
        }

        let mut pitch_restore: Option<(u32, u32, u32)> = None;
        if !in_vehicle && cam_ok && direct_angles.is_none() && expand_land_pitch() {
            let sp = ec.ctx.r[13];
            let arg0 = mem_read32(&mut ec.ctx, sp);
            if valid_guest_ptr(arg0) {
                let limits = mem_read32(&mut ec.ctx, arg0);
                if valid_guest_ptr(limits) {
                    let orig_down = read_f32(&mut ec.ctx, limits + 0x08);
                    let orig_up = read_f32(&mut ec.ctx, limits + 0x14);
                    if orig_down.is_finite()
                        && orig_up.is_finite()
                        && (0.01..1.25).contains(&orig_down)
                        && (-1.25..-0.01).contains(&orig_up)
                    {
                        let wide_down = (orig_down + EXPANDED_PITCH_REACH).min(EXPANDED_PITCH_CLAMP);
                        let wide_up = (orig_up - EXPANDED_PITCH_REACH).max(-EXPANDED_PITCH_CLAMP);
                        mem_write32(&mut ec.ctx, limits + 0x08, wide_down.to_bits());
                        mem_write32(&mut ec.ctx, limits + 0x14, wide_up.to_bits());
                        pitch_restore = Some((limits, orig_down.to_bits(), orig_up.to_bits()));
                    }
                }
            }
        }

        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_land_camera);
        if let Some((limits, orig_down_bits, orig_up_bits)) = pitch_restore {
            let ctx = &mut (*aot_ctx).ctx;
            mem_write32(ctx, limits + 0x08, orig_down_bits);
            mem_write32(ctx, limits + 0x14, orig_up_bits);
        }
        if completed {
            let ec = &mut *aot_ctx;
            if let Some((new_yaw, new_pitch)) = direct_angles {
                if valid_heap_ptr(ctrl) {
                    mem_write32(&mut ec.ctx, ctrl + 0x24, 0);
                    mem_write32(&mut ec.ctx, ctrl + 0x38, 0);
                }
                suppress_native_recenter(&mut ec.ctx, cam);
                if cam_ok {
                    // Yield Mode 1 (`f_007CAE30`, runs immediately after `f_007462A4`) so its
                    // auto-pitch (`0x007CAFFC`) and walk-follow cannot fight Z-Target angles (#97).
                    let cam_mgr = cam - 0x278;
                    mem_write32(&mut ec.ctx, cam_mgr + CAM_MGR_MODE1 + TURN_FADE, 0);
                    mem_write32(&mut ec.ctx, cam_mgr + CAM_MGR_MODE1 + TURN_FADE_ELAPSED, 0);
                    if mem_read8(&mut ec.ctx, cam_mgr + CAM_MGR_ACTIVE_MODE) == CAM_MODE_NORMAL {
                        mem_write8(&mut ec.ctx, cam_mgr + CAM_MGR_ACTIVE_MODE, CAM_MODE_FREE);
                    }
                }
                apply_cam_angles(&mut ec.ctx, cam, new_yaw, new_pitch);
            } else if cam_ok && dist_modified {
                let dist = read_f32(&mut ec.ctx, cam + 0x30);
                let fx = read_f32(&mut ec.ctx, cam + 0x0C);
                let fy = read_f32(&mut ec.ctx, cam + 0x10);
                let fz = read_f32(&mut ec.ctx, cam + 0x14);
                let px = read_f32(&mut ec.ctx, cam + 0x24);
                let py = read_f32(&mut ec.ctx, cam + 0x28);
                let pz = read_f32(&mut ec.ctx, cam + 0x2C);
                if dist.is_finite()
                    && fx.is_finite()
                    && fy.is_finite()
                    && fz.is_finite()
                    && px.is_finite()
                    && py.is_finite()
                    && pz.is_finite()
                {
                    mem_write32(&mut ec.ctx, cam + 0x00, (px - fx * dist).to_bits());
                    mem_write32(&mut ec.ctx, cam + 0x04, (py - fy * dist).to_bits());
                    mem_write32(&mut ec.ctx, cam + 0x08, (pz - fz * dist).to_bits());
                }
            }
        }
    }
});

// ---------------------------------------------------------------------------
// 4. Native 16:9 / 21:9 Widescreen 3D Projection & Frustum Overrides
// ---------------------------------------------------------------------------

/// Cache-valid bitmask on `nw::gfx::Camera + 0x08` covering cached projection
/// matrix (`0x04`), frustum planes (`0x08`), near/far (`0x10`), aspect/tanHalfFov
/// (`0x20`), and projection inverse/extra (`0x40`).
const NW_CAM_PROJ_CACHE_MASK: u32 = 0x7C;

/// Matches valid aligned guest RAM/data addresses (both static `.data`/`.bss`
/// where `CameraSystem` lives at `0x00E1452C`, and the dynamic heap).
#[inline]
fn valid_guest_ptr(p: u32) -> bool {
    (p & 3) == 0 && ((0x00D3_0000..0x0200_0000).contains(&p) || (0x0800_0000..0x1800_0000).contains(&p))
}

/// Small lock-free ring of `nw::gfx::Camera` guest pointers already identified as
/// top-screen 3D cameras (`aspect >= 1.55`), allowing live `4:3 <-> 5:3 <-> 16:9`
/// switches without ever modifying bottom-screen `4:3` 3D cameras or `1:1` shadow cameras.
static TOP_SCREEN_CAMS: [AtomicU32; 8] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];
static TOP_SCREEN_CAM_CURSOR: AtomicU32 = AtomicU32::new(0);

#[inline]
fn note_top_screen_camera(nw_cam: u32) {
    if nw_cam == 0 {
        return;
    }
    for slot in &TOP_SCREEN_CAMS {
        if slot.load(Ordering::Relaxed) == nw_cam {
            return;
        }
    }
    let idx = (TOP_SCREEN_CAM_CURSOR.fetch_add(1, Ordering::Relaxed) as usize) % TOP_SCREEN_CAMS.len();
    TOP_SCREEN_CAMS[idx].store(nw_cam, Ordering::Relaxed);
}

#[inline]
fn is_known_top_screen_camera(nw_cam: u32) -> bool {
    nw_cam != 0 && TOP_SCREEN_CAMS.iter().any(|slot| slot.load(Ordering::Relaxed) == nw_cam)
}

#[inline]
#[cfg(test)]
fn is_top_screen_aspect(aspect: f32) -> bool {
    is_top_screen_camera_aspect(0, aspect)
}

/// Returns true iff `(nw_cam, aspect)` belongs to a top-screen 3D camera (`5:3`,
/// `16:10`, `16:9`, `21:9`, the active target aspect, or `4:3` on a camera already
/// identified as top-screen), strictly excluding bottom-screen (`4:3`) and
/// offscreen shadow/env-map (`1:1`) cameras.
#[inline]
fn is_top_screen_camera_aspect(nw_cam: u32, aspect: f32) -> bool {
    if !aspect.is_finite() {
        return false;
    }
    if aspect >= 1.55 {
        let want = target_aspect();
        let matched = (aspect - CONSOLE_ASPECT).abs() < 0.02
            || (aspect - WIDE_16X10_ASPECT).abs() < 0.02
            || (aspect - WIDE_16X9_ASPECT).abs() < 0.02
            || (aspect - WIDE_21X9_ASPECT).abs() < 0.02
            || (want >= 1.55 && (aspect - want).abs() < 0.02);
        if matched {
            note_top_screen_camera(nw_cam);
        }
        return matched;
    }
    // Allow 4:3 only for cameras previously seen with a native top-screen aspect
    // so bottom-screen 4:3 3D cameras and 1:1 shadow maps are never altered.
    (aspect - CLASSIC_4X3_ASPECT).abs() < 0.02 && is_known_top_screen_camera(nw_cam)
}

/// Updates `nw_cam`'s attached `PerspectiveProjection.aspect` (`[proj + 0x14]`)
/// to `target_aspect()` and invalidates its cached projection matrix, frustum
/// planes, and aspect cache (`[nw_cam + 0x08] &= !0x7C`) whenever the active
/// aspect or `fovy` changes (including live mid-battle switches and 5:3 savestates).
#[inline]
unsafe fn sync_camera_aspect(ctx: &mut Context, addrs: &KiuAddresses, nw_cam: u32) {
    if !valid_guest_ptr(nw_cam) {
        return;
    }
    let proj = unsafe { mem_read32(ctx, nw_cam + 0x04) };
    if !valid_guest_ptr(proj) {
        return;
    }
    if unsafe { mem_read32(ctx, proj) } != addrs.perspective_proj_vtable {
        return;
    }
    let cur = unsafe { read_f32(ctx, proj + 0x14) };
    if !is_top_screen_camera_aspect(nw_cam, cur) {
        return;
    }
    let want = target_aspect();
    let mut dirty = false;
    if (cur - want).abs() > 1e-4 {
        unsafe {
            mem_write32(ctx, proj + 0x14, want.to_bits());
        }
        dirty = true;
    }
    let flags = unsafe { mem_read32(ctx, nw_cam + 0x08) };
    if !dirty && (flags & 0x20) != 0 {
        let cached_fovy = unsafe { read_f32(ctx, nw_cam + 0x11C) };
        let proj_fovy = unsafe { read_f32(ctx, proj + 0x10) };
        if cached_fovy.is_finite()
            && proj_fovy.is_finite()
            && (cached_fovy - proj_fovy).abs() > 1e-4
        {
            dirty = true;
        }
    }
    if dirty {
        unsafe {
            mem_write32(ctx, nw_cam + 0x08, flags & !NW_CAM_PROJ_CACHE_MASK);
        }
    }
}

// `nw::gfx::Camera::GetProjectionMatrix` (`0x003901C4` USA / `0x0039025C` EUR).
def_override!(fn override_003901c4<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let nw_cam = ctx.r[0];
        sync_camera_aspect(ctx, &R::ADDRS, nw_cam);
        call_original(aot_ctx, orig_body, R::ADDRS.fn_cam_proj_matrix);
    }
});

// `nw::gfx::Camera::GetFrustum` (`0x0056488C` USA / `0x0056495C` EUR).
def_override!(fn override_0056488c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let nw_cam = ctx.r[0];
        sync_camera_aspect(ctx, &R::ADDRS, nw_cam);
        call_original(aot_ctx, orig_body, R::ADDRS.fn_cam_frustum);
    }
});

// `nw::gfx::Camera::GetAspectRatio` (`0x0090DD44` USA / `0x0090DEDC` EUR).
def_override!(fn override_0090dd44<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let nw_cam = ctx.r[0];
        sync_camera_aspect(ctx, &R::ADDRS, nw_cam);
        call_original(aot_ctx, orig_body, R::ADDRS.fn_cam_aspect_ratio);
    }
});

// ---------------------------------------------------------------------------
// 5. Dedicated Sprint / Dodge Button Overrides (`0x0060F94C`, `0x004BBF34`)
// ---------------------------------------------------------------------------

/// South / backward virtual-pad direction bit ORed into KIU's input snapshot
/// when a neutral-stick Tap Dodge falls back to a backstep on land.
const KIU_DIR_SOUTH_BIT: u32 = 0x10;

/// Evaluates the return value (`r0`), updated mailbox word, and whether a neutral
/// backward lean `[0.0, 1.0]` should be written into `stick_ptr` for `f_0060F94C`
/// when Dedicated Tap Dodge (`SPRINT_FLAG_TAP_DODGE`) is requested.
///
/// Works in both Classic and Dedicated Sprint modes:
/// - Moving stick (`len_sq >= SPRINT_MIN_STICK_SQ`): injects `KIU_FLICK_BIT` in the
///   currently held movement direction.
/// - Neutral stick: requests a backward lean (`write_back_lean = true`) and injects
///   `KIU_FLICK_BIT | KIU_DIR_SOUTH_BIT`.
#[inline]
pub fn tap_dodge_land_override_result(
    ctrl: u32,
    orig_ret: u32,
    stick_x: f32,
    stick_y: f32,
) -> Option<(u32, u32, bool)> {
    // Do NOT bail on `SPRINT_FLAG_TAP_DODGE_CONSUMED` within the same KIU tick:
    // at 30 FPS KIU runs `f_0060F94C` on two 60 Hz HID sub-samples back-to-back
    // before `TryStartDash` reads `[ctrl_state + 0x1C]`. If sub-sample #2 returned
    // 0, it would overwrite sub-sample #1's rising edge and neutral lean before
    // `StStand`/`StWalk` ever saw it. Instead, `SprintController::step_tap_dodge`
    // clears `SPRINT_FLAG_TAP_DODGE` on the very next host frame once `CONSUMED`
    // is observed.
    if (ctrl & SPRINT_FLAG_TAP_DODGE) == 0 {
        return None;
    }
    let len_sq = if stick_x.is_finite() && stick_y.is_finite() {
        stick_x * stick_x + stick_y * stick_y
    } else {
        0.0
    };
    let base = if (ctrl & SPRINT_FLAG_SUPPRESS_FLICK) != 0 {
        0
    } else {
        orig_ret
    };
    let neutral = len_sq < SPRINT_MIN_STICK_SQ;
    let ret = base | KIU_FLICK_BIT | if neutral { KIU_DIR_SOUTH_BIT } else { 0 };
    Some((ret, ctrl | SPRINT_FLAG_TAP_DODGE_CONSUMED, neutral))
}

/// Evaluates the return value (`r0`) and updated mailbox word for `f_0060F94C`
/// (KIU's human-player Circle Pad flick detector) given the host sprint control
/// flags and current stick deflection `(stick_x, stick_y)`.
///
/// Returns `None` in Classic mode (`SPRINT_FLAG_SUPPRESS_FLICK == 0`), leaving
/// KIU's native stick-flick result completely untouched.
#[inline]
pub fn sprint_flick_override_result(ctrl: u32, stick_x: f32, stick_y: f32) -> Option<(u32, u32)> {
    if (ctrl & SPRINT_FLAG_SUPPRESS_FLICK) == 0 {
        return None;
    }
    let len_sq = if stick_x.is_finite() && stick_y.is_finite() {
        stick_x * stick_x + stick_y * stick_y
    } else {
        0.0
    };
    if (ctrl & SPRINT_FLAG_TRIGGER_DASH) != 0 && len_sq >= SPRINT_MIN_STICK_SQ {
        Some((KIU_FLICK_BIT, ctrl | SPRINT_FLAG_CONSUMED))
    } else {
        Some((0, ctrl))
    }
}

/// Whether `f_004BBF34` (`StDash` continuous sprint update) should transition Pit
/// cleanly back to `StWalk` because dedicated Sprint / Dodge mode is active and
/// the player has released Sprint (Hold) or toggled Sprint OFF (Toggle).
#[inline]
pub fn should_exit_dash_to_walk(ctrl: u32) -> bool {
    (ctrl & SPRINT_FLAG_SUPPRESS_FLICK) != 0 && (ctrl & SPRINT_FLAG_ACTIVE) == 0
}

#[inline]
unsafe fn read_pit_fighter_entity(ctx: &mut Context, addrs: &KiuAddresses) -> u32 {
    if (unsafe { mem_read32(ctx, addrs.fighter_list_guard) } & 1) == 0 {
        return 0;
    }
    let node = unsafe { mem_read32(ctx, addrs.fighter_list_head + 4) };
    if !valid_heap_ptr(node) {
        return 0;
    }
    let ent = unsafe { mem_read32(ctx, node) };
    if valid_heap_ptr(ent) { ent } else { 0 }
}

/// Canonical right-handed Circle-Pad + Touch-Screen button-to-action table emitted by
/// KIU's `FillKeyConfigTable(move_mode=0, reticle_mode=2)` (`0x003A70C4` USA):
/// - `[0..4]`  (`Y, B, A, X`)             = `[13, 13, 13, 17]` (Attack, Attack, Attack, Special)
/// - `[4..8]`  (`L, R, START, SELECT`)    = `[13, 18, 24, 25]` (Attack, Recenter, Pause, Select)
/// - `[8..12]` (`D-Up, D-Down, D-Right, D-Left`) = `[13, 14, 16, 15]` (Alt Attack, Use/Next/Prev Power)
const KIU_CANONICAL_KEY_TABLE_BYTES: [u8; 12] = [13, 13, 13, 17, 13, 18, 24, 25, 13, 14, 16, 15];
const KIU_CANONICAL_KEY_TABLE: [u32; 3] = [
    u32::from_le_bytes([
        KIU_CANONICAL_KEY_TABLE_BYTES[0],
        KIU_CANONICAL_KEY_TABLE_BYTES[1],
        KIU_CANONICAL_KEY_TABLE_BYTES[2],
        KIU_CANONICAL_KEY_TABLE_BYTES[3],
    ]),
    u32::from_le_bytes([
        KIU_CANONICAL_KEY_TABLE_BYTES[4],
        KIU_CANONICAL_KEY_TABLE_BYTES[5],
        KIU_CANONICAL_KEY_TABLE_BYTES[6],
        KIU_CANONICAL_KEY_TABLE_BYTES[7],
    ]),
    u32::from_le_bytes([
        KIU_CANONICAL_KEY_TABLE_BYTES[8],
        KIU_CANONICAL_KEY_TABLE_BYTES[9],
        KIU_CANONICAL_KEY_TABLE_BYTES[10],
        KIU_CANONICAL_KEY_TABLE_BYTES[11],
    ]),
];

/// Enforces KIU's canonical right-handed Circle-Pad + Touch-Screen control layout in
/// `PlayerInput` (`ctrl_state`), ignoring non-default in-game `Options -> Controls`
/// presets (e.g. D-Pad/ABXY reticle, Left-Handed, or custom button remaps saved inside
/// imported 3DS/Citra/Azahar `01.SAV` files; fixes #34, #46, #47, #61).
///
/// Only touches the live `PlayerInput` struct in RAM — never mutates `01.SAV` on disk
/// and requires no AOT cache rebuild.
#[inline]
unsafe fn enforce_canonical_kiu_controls(ctx: &mut Context, ctrl_state: u32) {
    if !valid_data_ptr(ctrl_state) {
        return;
    }
    unsafe {
        for (i, &word) in KIU_CANONICAL_KEY_TABLE.iter().enumerate() {
            let off = (i as u32) * 4;
            // Land table (`+0x00..+0x0C`) and Air table (`+0x0C..+0x18`).
            if mem_read32(ctx, ctrl_state + off) != word {
                mem_write32(ctx, ctrl_state + off, word);
            }
            if mem_read32(ctx, ctrl_state + 12 + off) != word {
                mem_write32(ctx, ctrl_state + 12 + off, word);
            }
        }
        // Move mode (`+0x1A8`): 0 = Circle Pad (never ABXY).
        if mem_read8(ctx, ctrl_state + 0x1A8) != 0 {
            mem_write8(ctx, ctrl_state + 0x1A8, 0);
        }
        // Reticle mode (`+0x1A9`): 0 = Touch Screen (never D-Pad/ABXY/Circle Pad).
        if mem_read8(ctx, ctrl_state + 0x1A9) != 0 {
            mem_write8(ctx, ctrl_state + 0x1A9, 0);
        }
    }
}

def_override!(fn override_0060f94c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctrl_state = (*aot_ctx).ctx.r[0];
        let stick_ptr = (*aot_ctx).ctx.r[1];
        // Enforce canonical Circle-Pad + Touch-Screen + L-to-Fire controls in `PlayerInput`
        // unconditionally on every active gameplay tick (both Classic and Dedicated Sprint).
        enforce_canonical_kiu_controls(&mut (*aot_ctx).ctx, ctrl_state);
        // Always run KIU's original flick detector so `ControllerState`'s
        // 15-sample stick history ages normally if the user switches back to
        // Classic mode mid-battle.
        if !call_original(aot_ctx, orig_body, R::ADDRS.fn_sprint_flick) {
            return;
        }
        let ctx = &mut (*aot_ctx).ctx;
        let ctrl = mem_read32(ctx, SPRINT_CTRL);
        let (sx, sy) = if valid_data_ptr(stick_ptr) {
            (read_f32(ctx, stick_ptr), read_f32(ctx, stick_ptr + 4))
        } else {
            (0.0, 0.0)
        };
        if let Some((ret_bits, next_ctrl, write_back_lean)) =
            tap_dodge_land_override_result(ctrl, ctx.r[0], sx, sy)
        {
            if write_back_lean && valid_data_ptr(stick_ptr) {
                mem_write32(ctx, stick_ptr, 0.0_f32.to_bits());
                mem_write32(ctx, stick_ptr + 4, 1.0_f32.to_bits());
            }
            if valid_data_ptr(ctrl_state) {
                let prev_held = mem_read32(ctx, ctrl_state + 0x18);
                mem_write32(ctx, ctrl_state + 0x18, prev_held & !KIU_FLICK_BIT);
            }
            if next_ctrl != ctrl {
                mem_write32(ctx, SPRINT_CTRL, next_ctrl);
            }
            ctx.r[0] = ret_bits;
            return;
        }
        if (ctrl & SPRINT_FLAG_SUPPRESS_FLICK) == 0 {
            return;
        }
        if let Some((ret_bits, next_ctrl)) = sprint_flick_override_result(ctrl, sx, sy) {
            if ret_bits != 0 && valid_data_ptr(ctrl_state) {
                // Clear previous-sample bit 11 (`[ctrl_state + 0x18]`) so every
                // 60 Hz HID sample within this 30 Hz KIU tick produces a clean
                // rising edge in `trig_bits` (`[ctrl_state + 0x1C]`), ensuring
                // `StWalk` always receives `[StickInput + 0x12] = 1`.
                let prev_held = mem_read32(ctx, ctrl_state + 0x18);
                mem_write32(ctx, ctrl_state + 0x18, prev_held & !KIU_FLICK_BIT);
            }
            if next_ctrl != ctrl {
                mem_write32(ctx, SPRINT_CTRL, next_ctrl);
            }
            ctx.r[0] = ret_bits;
        }
    }
});

def_override!(fn override_004bbf34<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        {
            let ctx = &mut (*aot_ctx).ctx;
            let ctrl = mem_read32(ctx, SPRINT_CTRL);
            let tap_dodge_break = (ctrl & SPRINT_FLAG_TAP_DODGE) != 0;
            if should_exit_dash_to_walk(ctrl) || tap_dodge_break {
                let move_comp = ctx.r[0];
                let st_dash = ctx.r[1];
                if valid_heap_ptr(move_comp) && valid_heap_ptr(st_dash) {
                    let entity = mem_read32(ctx, move_comp + 0x30);
                    let pit_entity = read_pit_fighter_entity(ctx, &R::ADDRS);
                    if pit_entity != 0 && entity == pit_entity {
                        // In `f_004BBF34` (`StDash`, continuous sprint):
                        // - `[st_dash + 0x24]` (`r5 + 36`) is compared against
                        //   `weapon_dash_speed` at `0x004BC0BC..0x004BC0D4`; setting it
                        //   to `0.0f` clears `r9 = 0` so `0x004BC158` branches to
                        //   `0x004BC940` (native sprint exit).
                        // - `[st_dash + 0xB4]` (`r5 + 180`) is the sprint-release grace
                        //   timer compared against `0.1f`; priming it to `0.15f` exits
                        //   `StDash` smoothly on the very next tick back into `StWalk`
                        //   while leaving `StDashStart` dodge bursts completely untouched.
                        mem_write32(ctx, st_dash + 0x24, 0);
                        mem_write32(ctx, st_dash + 0xB4, 0.15_f32.to_bits());
                        if tap_dodge_break && (ctrl & SPRINT_FLAG_TAP_DODGE_CONSUMED) != 0 {
                            // Clear CONSUMED so the very next tick (now in `StWalk`)
                            // immediately fires a fresh directional `StDashStart` /
                            // `StAround` dodge burst while the player is holding movement.
                            mem_write32(ctx, SPRINT_CTRL, ctrl & !SPRINT_FLAG_TAP_DODGE_CONSUMED);
                        }
                    }
                }
            }
        }

        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_sprint_exit);
    }
});

// ---------------------------------------------------------------------------
// 6. Ground Reposition Dash (`StAround`) Reticle-Active Override (`0x004ECC78`)
// ---------------------------------------------------------------------------

/// Fighter state flag bit 4 (`[fighter_state + 0x94] & 0x10`) set by KIU while
/// the bottom-screen aiming reticle is held down on foot. Tested exclusively by
/// `f_004E928C` (`TryStartDash`) to allow close-range sideways dashes aimed at
/// a nearby enemy to enter `StAround` (the blue reposition dash).
const FIGHTER_FLAG_RETICLE_ACTIVE: u32 = 0x10;
/// Reticle flag bit 4 (`[reticle + 0x84] & 0x10`) set by KIU when ground
/// reticle / touch input is explicitly suppressed.
const RETICLE_FLAG_INPUT_SUPPRESSED: u32 = 0x10;

/// Returns `true` iff `mark` is an active on-foot mouse/controller aim mailbox mark.
#[inline]
pub fn is_land_aim_mailbox(mark: u32) -> bool {
    matches!(
        mark,
        MOUSE_LOOK
            | MOUSE_LOOK_RECENTER
            | MOUSE_LOOK_HOLD
            | MOUSE_LOOK_CENTER
            | MOUSE_RETICLE_CENTER
            | MOUSE_LOOK_FREE
    )
}

/// Returns whether `f_004ECC78(entity, mask, enable)` should preserve Pit's
/// `FIGHTER_FLAG_RETICLE_ACTIVE` (`0x10`) flag while mouse/controller land look
/// is active without physical bottom-screen stylus contact.
#[inline]
pub fn should_force_reticle_active_flag(
    mask: u32,
    enable: u32,
    mailbox_mark: u32,
    is_pit: bool,
    reticle_disabled: bool,
    reticle_input_suppressed: bool,
) -> bool {
    should_force_reticle_active_flag_for_lock_on(
        mask,
        enable,
        mailbox_mark,
        is_pit,
        reticle_disabled,
        reticle_input_suppressed,
        false,
        false,
    )
}

/// Same as [`should_force_reticle_active_flag`], additionally gating the blue
/// reposition dash flag behind an active Z-target lock when `lock_on_only` is enabled (#50).
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn should_force_reticle_active_flag_for_lock_on(
    mask: u32,
    enable: u32,
    mailbox_mark: u32,
    is_pit: bool,
    reticle_disabled: bool,
    reticle_input_suppressed: bool,
    lock_on_only: bool,
    z_locked: bool,
) -> bool {
    mask == FIGHTER_FLAG_RETICLE_ACTIVE
        && enable == 0
        && is_pit
        && is_land_aim_mailbox(mailbox_mark)
        && !reticle_disabled
        && !reticle_input_suppressed
        && (!lock_on_only || z_locked)
}

// `f_004ECC78(entity, mask, enable)` — sets or clears bits in `[fighter_state + 0x94]`.
// Every 30 Hz ground logic tick, `f_004B91A0` -> `f_004D1EFC` updates Pit's bottom-screen
// touch state and calls `f_004ECC78(pit, 0x10, stylus_down)` immediately BEFORE `StWalk` ->
// `f_004E928C` tests `[fighter_state + 0x94] & 0x10` for `StAround` (blue reposition dash).
// Under mouse/controller land look (`MLK1` et al.), the physical 3DS touchscreen is up
// (`stylus_down == 0`), so KIU cleared bit 4 right before every dash check. Keeping bit 4
// enabled for Pit whenever land aim is active (or only while locked onto a target when
// `reposition_dash_lock_on_only` is enabled) and KIU has not disabled/suppressed the
// reticle restores native `StAround` across KB+M, controller, Classic, and Dedicated Sprint
// without synthesizing fake bottom-screen touches or affecting AI fighters / cutscenes.
def_override!(fn override_004ecc78<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ec = &mut *aot_ctx;
        let ctx = &mut ec.ctx;
        let entity = ctx.r[0];
        let mask = ctx.r[1];
        let enable = ctx.r[2];
        if mask == FIGHTER_FLAG_RETICLE_ACTIVE && enable == 0 {
            let mark = mem_read32(ctx, MAILBOX);
            let pit = read_pit_fighter_entity(ctx, &R::ADDRS);
            if pit != 0 && entity == pit && is_land_aim_mailbox(mark) {
                let (reticle_disabled, reticle_input_suppressed) = {
                    let fs = mem_read32(ctx, pit + 0x1EC);
                    if valid_heap_ptr(fs) {
                        let reticle = mem_read32(ctx, fs + 0x28);
                        if valid_heap_ptr(reticle) {
                            let disabled = mem_read8(ctx, reticle + 0xD5) != 0;
                            let suppressed =
                                (mem_read32(ctx, reticle + 0x84) & RETICLE_FLAG_INPUT_SUPPRESSED)
                                    != 0;
                            (disabled, suppressed)
                        } else {
                            (true, false)
                        }
                    } else {
                        (false, false)
                    }
                };
                let lock_on_only = reposition_dash_lock_on_only();
                let z = zstate(&mut ec.plugin_state);
                let z_locked = !multiplayer_active()
                    && z.locked_entity != 0
                    && (mark == MOUSE_LOOK_HOLD || mark == MOUSE_LOOK_RECENTER || z.active != 0);
                if should_force_reticle_active_flag_for_lock_on(
                    mask,
                    enable,
                    mark,
                    true,
                    reticle_disabled,
                    reticle_input_suppressed,
                    lock_on_only,
                    z_locked,
                ) {
                    ctx.r[2] = 1;
                }
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_reposition_dash);
    }
});

/// Scales a positive finite 3D reticle world scale by `mul`, returning `None`
/// if either input or the scaled output is non-positive or non-finite.
#[inline]
fn scale_reticle_world_scale(cur: f32, mul: f32) -> Option<f32> {
    if !(cur.is_finite() && cur > 0.0 && mul.is_finite() && mul > 0.0) {
        return None;
    }
    let scaled = cur * mul;
    if scaled.is_finite() && scaled > 0.0 {
        Some(scaled)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// 7. 3D Targeting Reticle Scale Override (`ReticleVisual::UpdateTransform`)
// ---------------------------------------------------------------------------
// Every frame in Land, Air, Vehicle, Melee, Ranged, and Sniper modes, KIU calls
// `ReticleVisual::UpdateTransform(reticle_vis, visible)` (`0x007C_4854` USA /
// `0x007C_49EC` EUR) to compute perspective billboard world scale (`+0x5C`) and
// upload TRS `{scale, quat, pos}` to both reticle model slots (`+0x60`, `+0x70`)
// via `SetModelTRS`. Scaling both `[reticle_vis + 0x5C]` and each active
// `SceneNode.local_scale` (`[[[handle + 4] + 0x30] + 0x60]`) right after the
// native function returns scales the true stereoscopic 3D reticle cleanly.
def_override!(fn override_007c4854<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let (reticle_vis, visible) = {
            let ctx = &(*aot_ctx).ctx;
            (ctx.r[0], ctx.r[1])
        };
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_reticle_visual_transform);
        if completed && visible != 0 && valid_heap_ptr(reticle_vis) {
            let scale_mul = reticle_scale();
            if (scale_mul - 1.0).abs() > 1e-4 {
                let ec = &mut *aot_ctx;
                let cur_vis = read_f32(&mut ec.ctx, reticle_vis.wrapping_add(0x5C));
                if let Some(scaled) = scale_reticle_world_scale(cur_vis, scale_mul) {
                    mem_write32(&mut ec.ctx, reticle_vis.wrapping_add(0x5C), scaled.to_bits());
                }
                for slot in 0..2u32 {
                    let handle = reticle_vis.wrapping_add(0x60 + slot * 0x10);
                    let wrap = mem_read32(&mut ec.ctx, handle.wrapping_add(4));
                    if !valid_heap_ptr(wrap) {
                        continue;
                    }
                    let node = mem_read32(&mut ec.ctx, wrap.wrapping_add(0x30));
                    if !valid_heap_ptr(node) {
                        continue;
                    }
                    let cur = read_f32(&mut ec.ctx, node.wrapping_add(0x60));
                    if let Some(scaled) = scale_reticle_world_scale(cur, scale_mul) {
                        mem_write32(&mut ec.ctx, node.wrapping_add(0x60), scaled.to_bits());
                    }
                }
            }
        }
    }
});

/// Native KIU Air Battle barrel roll trigger values written to `[roll_state + 0x18]`:
/// `0` = none, `1` = Roll Left (`anmRollingL_` / `anmShotRollingL_`), `2` = Roll Right
/// (`anmRollingR_` / `anmShotRollingR_`).
const KIU_AIR_ROLL_NONE: u8 = 0;
const KIU_AIR_ROLL_LEFT: u8 = 1;
const KIU_AIR_ROLL_RIGHT: u8 = 2;

/// Pure decision helper for [`override_004e3774`] (Air Battle manual barrel roll).
///
/// When `SPRINT_FLAG_AIR_SUPPRESS_ROLL` is set in `ctrl`:
/// - Always suppresses KIU's native 120-degree stick-reversal barrel roll (`0`).
/// - When `SPRINT_FLAG_AIR_TRIGGER_ROLL` is set (and not yet `SPRINT_FLAG_AIR_ROLL_CONSUMED`)
///   and native roll cooldown (`[glide + 0x80]`) is `<= 0.0`, rolls in the currently held
///   direction — or along `last_dir` (defaulting to left `[-1.0, 0.0]`) if neutral — and
///   returns `Some((nx, ny))` velocity seed when neutral or `[glide + 0x48..0x50]` is near-zero
///   (e.g., hovering still or pinned at a screen edge) so KIU's glide roll normalization never
///   divides by zero or silently drops presses.
#[inline]
fn air_barrel_roll_override_decision(
    ctrl: u32,
    stick_x: f32,
    stick_y: f32,
    last_dir: (f32, f32),
    cooldown: f32,
    vx: f32,
    vy: f32,
    vz: f32,
) -> (u8, u32, Option<(f32, f32)>) {
    if (ctrl & SPRINT_FLAG_AIR_SUPPRESS_ROLL) == 0 {
        return (KIU_AIR_ROLL_NONE, ctrl, None);
    }
    // Do NOT bail on `SPRINT_FLAG_AIR_ROLL_CONSUMED` while `SPRINT_FLAG_AIR_TRIGGER_ROLL`
    // is still buffered: KIU invokes `0x004E3774` from all 7 Air Battle states including
    // `StAirShootRapid`, `StAirShootRapidStart`, `StAirShootCharge`, and `0x003FD514`, which
    // never read `[roll_state + 0x18]`, and at 30 FPS a tick can invoke it more than once.
    // Keeping the roll write active across the short host buffer (~166 ms) ensures it lands
    // on the first `StGlide` / `StAirShootWait` / `StAirShootEnd` frame while `StPerform`
    // (~500 ms) prevents any double-roll.
    if (ctrl & SPRINT_FLAG_AIR_TRIGGER_ROLL) == 0 {
        return (KIU_AIR_ROLL_NONE, ctrl, None);
    }
    if !cooldown.is_finite() || cooldown > 0.0 {
        return (KIU_AIR_ROLL_NONE, ctrl, None);
    }
    let has_stick =
        stick_x.is_finite() && stick_y.is_finite() && stick_x * stick_x + stick_y * stick_y >= SPRINT_MIN_STICK_SQ;
    let (dx, dy) = if has_stick { (stick_x, stick_y) } else { last_dir };
    let len = (dx * dx + dy * dy).sqrt();
    if !len.is_finite() || len <= 1e-4 {
        return (KIU_AIR_ROLL_NONE, ctrl, None);
    }
    let vel_ok = vx.is_finite()
        && vy.is_finite()
        && vz.is_finite()
        && vx * vx + vy * vy + vz * vz > 1e-6;
    let seed = if !has_stick || !vel_ok {
        Some((dx / len, -dy / len))
    } else {
        None
    };
    let cmd = if dx > 0.0 { KIU_AIR_ROLL_RIGHT } else { KIU_AIR_ROLL_LEFT };
    (cmd, ctrl | SPRINT_FLAG_AIR_ROLL_CONSUMED, seed)
}

/// Packed last non-zero Air Battle stick direction `(stick_x, stick_y)` so a
/// neutral-stick Manual Barrel Roll in flight rolls along the last movement
/// direction (defaulting to left `[-1.0, 0.0]`).
static LAST_AIR_DODGE_DIR: AtomicU64 = AtomicU64::new(0);

#[inline]
fn load_last_air_dodge_dir() -> (f32, f32) {
    let bits = LAST_AIR_DODGE_DIR.load(Ordering::Relaxed);
    if bits == 0 {
        return (-1.0, 0.0);
    }
    let x = f32::from_bits(bits as u32);
    let y = f32::from_bits((bits >> 32) as u32);
    if x.is_finite() && y.is_finite() && x * x + y * y >= SPRINT_MIN_STICK_SQ {
        (x, y)
    } else {
        (-1.0, 0.0)
    }
}

#[inline]
fn store_last_air_dodge_dir(x: f32, y: f32) {
    if x.is_finite() && y.is_finite() && x * x + y * y >= SPRINT_MIN_STICK_SQ {
        let bits = (x.to_bits() as u64) | ((y.to_bits() as u64) << 32);
        LAST_AIR_DODGE_DIR.store(bits, Ordering::Relaxed);
    }
}

// KIU Air Battle glide input & barrel roll handler (`0x004E3774` USA / `0x004E3844` EUR),
// entered from `StGlide` (`0x004E376C` fallthrough) and `StAirShootWait` / all other
// air flight states (`0x004C4BC4..0x004C4BF0` thunks).
//
// Native KIU checks for a >120-degree stick direction reversal within `rollingInputTime_`
// (12 frames) and writes `1` (Roll Left) or `2` (Roll Right) to `[roll_state + 0x18]`,
// which `StGlide` (`0x004E36AC`) and `StAirShootWait` (`0x004E1AF4` / `0x004E1CAC`)
// immediately consume to transition Pit into `StPerform` (`anmRollingL_/R_` or
// `anmShotRollingL_/R_`) along his normalized glide velocity `[glide + 0x48..0x50]`.
def_override!(fn override_004e3774<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    const ROLL_SENTINEL: u8 = 0xFE;
    unsafe {
        let ec = &mut *aot_ctx;
        let glide_ptr = ec.ctx.r[0];
        let roll_state_ptr = ec.ctx.r[1];
        let input_ctx_ptr = ec.ctx.r[2];
        let time_ctx_ptr = ec.ctx.r[3];

        let state_valid = valid_guest_ptr(roll_state_ptr);
        let pre_ctrl = mem_read32(&mut ec.ctx, SPRINT_CTRL);
        let need_sentinel = state_valid && (pre_ctrl & SPRINT_FLAG_AIR_SUPPRESS_ROLL) != 0;
        let old_roll = if need_sentinel {
            let prev = mem_read8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18));
            mem_write8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18), ROLL_SENTINEL);
            prev
        } else {
            0
        };

        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_air_barrel_roll);
        if !completed || !state_valid {
            if need_sentinel {
                let ec = &mut *aot_ctx;
                if mem_read8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18)) == ROLL_SENTINEL {
                    mem_write8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18), old_roll);
                }
            }
            return;
        }

        let ec = &mut *aot_ctx;
        let post_roll = mem_read8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18));
        if need_sentinel && post_roll == ROLL_SENTINEL {
            // `0x004E37B0` returned non-zero (paused/cutscene), skipping `strb #0, [r4, #24]`
            // at `0x004E37C4`; restore untouched roll byte and exit.
            mem_write8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18), old_roll);
            return;
        }

        if !valid_guest_ptr(glide_ptr)
            || !valid_guest_ptr(input_ctx_ptr)
            || !valid_guest_ptr(time_ctx_ptr)
        {
            return;
        }

        let stick_ptr = mem_read32(&mut ec.ctx, input_ctx_ptr.wrapping_add(0x30));
        if !valid_guest_ptr(stick_ptr) {
            return;
        }
        let stick_x = read_f32(&mut ec.ctx, stick_ptr.wrapping_add(0x08));
        let stick_y = read_f32(&mut ec.ctx, stick_ptr.wrapping_add(0x0C));
        store_last_air_dodge_dir(stick_x, stick_y);

        let ctrl = mem_read32(&mut ec.ctx, SPRINT_CTRL);
        if (ctrl & SPRINT_FLAG_AIR_SUPPRESS_ROLL) == 0 {
            return;
        }

        // Suppress any native stick-reversal barrel roll trigger written by `orig_body`.
        mem_write8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18), KIU_AIR_ROLL_NONE);

        // Verify KIU's native active-flight input guards (`0x004E38B0`: `[input_ctx + 0x2D] != 0`,
        // `0x004E380C`/`0x004E3A80`: `([roll_state + 0x1A] & 1) == 0`, and `dt > 0`).
        let dt = read_f32(&mut ec.ctx, time_ctx_ptr.wrapping_add(12));
        let input_enabled = mem_read8(&mut ec.ctx, input_ctx_ptr.wrapping_add(0x2D)) != 0;
        let roll_locked = (mem_read8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x1A)) & 1) != 0;
        if !dt.is_finite() || dt <= 0.0 || !input_enabled || roll_locked {
            return;
        }

        let new_timer_bits = mem_read32(&mut ec.ctx, roll_state_ptr.wrapping_add(0x04));
        // Keep `timer` bounded so `timer + dt` can never lose float32 precision after hours of flight.
        if f32::from_bits(new_timer_bits) > 1000.0 {
            mem_write32(&mut ec.ctx, roll_state_ptr.wrapping_add(0x04), 0.0_f32.to_bits());
        }

        let cooldown = read_f32(&mut ec.ctx, glide_ptr.wrapping_add(0x80));
        let vx = read_f32(&mut ec.ctx, glide_ptr.wrapping_add(0x48));
        let vy = read_f32(&mut ec.ctx, glide_ptr.wrapping_add(0x4C));
        let vz = read_f32(&mut ec.ctx, glide_ptr.wrapping_add(0x50));

        let (roll_cmd, new_ctrl, seed) = air_barrel_roll_override_decision(
            ctrl,
            stick_x,
            stick_y,
            load_last_air_dodge_dir(),
            cooldown,
            vx,
            vy,
            vz,
        );
        if roll_cmd != KIU_AIR_ROLL_NONE {
            if let Some((sx, sy)) = seed {
                mem_write32(&mut ec.ctx, glide_ptr.wrapping_add(0x48), sx.to_bits());
                mem_write32(&mut ec.ctx, glide_ptr.wrapping_add(0x4C), sy.to_bits());
                mem_write32(&mut ec.ctx, glide_ptr.wrapping_add(0x50), 0.0_f32.to_bits());
            }
            mem_write8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18), roll_cmd);
            if new_ctrl != ctrl {
                mem_write32(&mut ec.ctx, SPRINT_CTRL, new_ctrl);
            }
        }
    }
});

/// Last observed `TruthShooter` (Chapter 25 Great Sacred Treasure) form `moveSpeed`
/// (default `600.0`, from `actor_param::TruthShooterParam` `moveSpeed_` at `0x0068_2E84`).
/// Unlike Pit's `Glider`, `TruthShooter::StPerform` copies `[r0 + 0x40..0x48]` directly
/// without normalizing, so neutral-stick manual rolls seed `(nx * speed, ny * speed, 0.0)`.
static LAST_TRUTH_SHOOTER_SPEED: AtomicU32 = AtomicU32::new(600.0_f32.to_bits());

#[inline]
pub fn truth_shooter_roll_speed(
    prev_speed: f32,
    stick_x: f32,
    stick_y: f32,
    vx: f32,
    vy: f32,
) -> f32 {
    let fallback = if prev_speed.is_finite() && (50.0..=5000.0).contains(&prev_speed) {
        prev_speed
    } else {
        600.0
    };
    if stick_x.is_finite() && stick_y.is_finite() && vx.is_finite() && vy.is_finite() {
        let stick_mag = stick_x.hypot(stick_y);
        let vel_mag = vx.hypot(vy);
        if stick_mag >= 0.1 && vel_mag > 1.0 {
            return (vel_mag / stick_mag).clamp(50.0, 5000.0);
        }
    }
    fallback
}

// Chapter 25 Great Sacred Treasure (`TruthShooter`) barrel roll input handler
// (`0x004A_C364` USA / `0x004A_C3FC` EUR / `0x004A_C25C` JPN), called from all 7
// `TruthShooter` flight/shoot states (`StGlide`, `StAirShoot*`, `StPerform`).
//
// `TruthShooter` has its own clone of the 120-degree stick-reversal barrel roll detector
// separate from Pit's `Glider` (`0x004E_3774`), with cooldown at `[r0 + 0x64]`, unnormalized
// target velocity at `[r0 + 0x40..0x48]`, and no `[roll_state + 0x1A]` lock flag.
def_override!(fn override_004ac364<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    const ROLL_SENTINEL: u8 = 0xFE;
    unsafe {
        let ec = &mut *aot_ctx;
        let shooter_ptr = ec.ctx.r[0];
        let roll_state_ptr = ec.ctx.r[1];
        let input_ctx_ptr = ec.ctx.r[2];
        let time_ctx_ptr = ec.ctx.r[3];

        let state_valid = valid_guest_ptr(roll_state_ptr);
        let pre_ctrl = mem_read32(&mut ec.ctx, SPRINT_CTRL);
        let need_sentinel = state_valid && (pre_ctrl & SPRINT_FLAG_AIR_SUPPRESS_ROLL) != 0;
        let old_roll = if need_sentinel {
            let prev = mem_read8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18));
            mem_write8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18), ROLL_SENTINEL);
            prev
        } else {
            0
        };

        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_truth_shooter_barrel_roll);
        if !completed || !state_valid {
            if need_sentinel {
                let ec = &mut *aot_ctx;
                if mem_read8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18)) == ROLL_SENTINEL {
                    mem_write8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18), old_roll);
                }
            }
            return;
        }

        let ec = &mut *aot_ctx;
        let post_roll = mem_read8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18));
        if need_sentinel && post_roll == ROLL_SENTINEL {
            // Early-returned before `0x004A_C644` (`[r0 + 0x8D] != 0` or `([status + 0x98] & 0x44) != 0`);
            // restore untouched roll byte and exit cleanly.
            mem_write8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18), old_roll);
            return;
        }

        if !valid_guest_ptr(shooter_ptr)
            || !valid_guest_ptr(input_ctx_ptr)
            || !valid_guest_ptr(time_ctx_ptr)
        {
            return;
        }

        let stick_ptr = mem_read32(&mut ec.ctx, input_ctx_ptr.wrapping_add(0x30));
        if !valid_guest_ptr(stick_ptr) {
            return;
        }
        let stick_x = read_f32(&mut ec.ctx, stick_ptr.wrapping_add(0x08));
        let stick_y = read_f32(&mut ec.ctx, stick_ptr.wrapping_add(0x0C));
        store_last_air_dodge_dir(stick_x, stick_y);

        let vx = read_f32(&mut ec.ctx, shooter_ptr.wrapping_add(0x40));
        let vy = read_f32(&mut ec.ctx, shooter_ptr.wrapping_add(0x44));
        let vz = read_f32(&mut ec.ctx, shooter_ptr.wrapping_add(0x48));
        let prev_speed = f32::from_bits(LAST_TRUTH_SHOOTER_SPEED.load(Ordering::Relaxed));
        let speed = truth_shooter_roll_speed(prev_speed, stick_x, stick_y, vx, vy);
        LAST_TRUTH_SHOOTER_SPEED.store(speed.to_bits(), Ordering::Relaxed);

        let ctrl = mem_read32(&mut ec.ctx, SPRINT_CTRL);
        if (ctrl & SPRINT_FLAG_AIR_SUPPRESS_ROLL) == 0 {
            return;
        }

        // Suppress any native stick-reversal barrel roll trigger written by `orig_body`.
        mem_write8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18), KIU_AIR_ROLL_NONE);

        // Verify `TruthShooter`'s active-flight input guards (`[input_ctx + 0x2D] != 0`, `dt > 0`).
        let dt = read_f32(&mut ec.ctx, time_ctx_ptr.wrapping_add(12));
        let input_enabled = mem_read8(&mut ec.ctx, input_ctx_ptr.wrapping_add(0x2D)) != 0;
        if !dt.is_finite() || dt <= 0.0 || !input_enabled {
            return;
        }

        let new_timer_bits = mem_read32(&mut ec.ctx, roll_state_ptr.wrapping_add(0x04));
        if f32::from_bits(new_timer_bits) > 1000.0 {
            mem_write32(&mut ec.ctx, roll_state_ptr.wrapping_add(0x04), 0.0_f32.to_bits());
        }

        let cooldown = read_f32(&mut ec.ctx, shooter_ptr.wrapping_add(0x64));
        let (roll_cmd, new_ctrl, seed) = air_barrel_roll_override_decision(
            ctrl,
            stick_x,
            stick_y,
            load_last_air_dodge_dir(),
            cooldown,
            vx,
            vy,
            vz,
        );
        if roll_cmd != KIU_AIR_ROLL_NONE {
            if let Some((nx, ny)) = seed {
                mem_write32(&mut ec.ctx, shooter_ptr.wrapping_add(0x40), (nx * speed).to_bits());
                mem_write32(&mut ec.ctx, shooter_ptr.wrapping_add(0x44), (ny * speed).to_bits());
                mem_write32(&mut ec.ctx, shooter_ptr.wrapping_add(0x48), 0.0_f32.to_bits());
            }
            mem_write8(&mut ec.ctx, roll_state_ptr.wrapping_add(0x18), roll_cmd);
            if new_ctrl != ctrl {
                mem_write32(&mut ec.ctx, SPRINT_CTRL, new_ctrl);
            }
        }
    }
});

// ---------------------------------------------------------------------------
// 9. Native Menu Mouse Hover Overrides (Pause, Confirmation Dialogs, Frontend)
// ---------------------------------------------------------------------------

/// Dialog focused button text color (`0x190F_0FFF`, from KIU `0x00722A38`).
const DIALOG_COLOR_FOCUSED: u32 = 0x190F_0FFF;
/// Dialog unfocused button text color (`0xC7A7_86FF`, from KIU `0x00722A3C`).
const DIALOG_COLOR_UNFOCUSED: u32 = 0xC7A7_86FF;
/// Dialog ready/interactive bit in `[dialog + 0x270]`.
const DIALOG_FLAG_INTERACTIVE: u32 = 0x0020_0000;

/// Packed last-seen hover state for Pause, Dialog, and Frontend menus:
/// - `PAUSE_HOVER_SEQ`: last movement `seq` applied to `fn_pause_input`
/// - `DIALOG_HOVER_SEQ`: last movement `seq` applied to `fn_dialog_input`
/// - `FRONTEND_HOVER_SEQ`: last movement `seq` applied to `fn_menu_touch_update`
/// - `FRONTEND_HOVER_TARGET`: `(actor_ptr as u64) << 32 | (part_idx as u64)`
static PAUSE_HOVER_SEQ: AtomicU32 = AtomicU32::new(0);
static DIALOG_HOVER_SEQ: AtomicU32 = AtomicU32::new(0);
static FRONTEND_HOVER_SEQ: AtomicU32 = AtomicU32::new(0);
static FRONTEND_HOVER_TARGET: AtomicU64 = AtomicU64::new(0);

/// Resets internal guest menu-hover tracking (e.g. on game restart or unit tests).
pub fn reset_menu_hover_override_state() {
    PAUSE_HOVER_SEQ.store(0, Ordering::Relaxed);
    DIALOG_HOVER_SEQ.store(0, Ordering::Relaxed);
    FRONTEND_HOVER_SEQ.store(0, Ordering::Relaxed);
    FRONTEND_HOVER_TARGET.store(0, Ordering::Relaxed);
    FILE_SELECT_CURRENT_SLOT.store(u8::MAX, Ordering::Relaxed);
}

/// Extracts the save slot index (`0..=2`) for File Select's three 3D book targets
/// (`book_01`/`Book01`, `book_02`/`Book02`, `book_03`/`Book03`).
///
/// In KIU's File Select scene, dispatching `OnClick(0x01)` (`fn_menu_dispatch_down`)
/// on the *already-focused* save book immediately confirms and opens the save file
/// (identical to pressing `A`), so synthetic hover must skip already-focused books.
#[inline]
pub fn file_select_book_slot(body_name: &str, entry_name: &str) -> Option<u8> {
    let parse = |s: &str| -> Option<u8> {
        let low = s.to_ascii_lowercase();
        let rest = low.strip_prefix("book_").or_else(|| low.strip_prefix("book"))?;
        match rest.trim_start_matches('0') {
            "1" => Some(0),
            "2" => Some(1),
            "3" => Some(2),
            _ => None,
        }
    };
    parse(body_name).or_else(|| parse(entry_name))
}

/// Returns `true` when synthetic hover dispatch onto `book_slot` is safe (i.e. the
/// book is *not* already the focused File Select slot, and the current slot is known).
#[inline]
pub fn file_select_book_hover_safe(book_slot: u8, current_slot: u8) -> bool {
    current_slot < 3 && book_slot != current_slot
}

/// Pure decision helper for `override_0060dc7c` (`PauseMenu::UpdateInput`).
///
/// Injects synthetic `touch_held = 1, touch_trigger = 0` at `(hover.x, hover.y)`
/// strictly when:
/// - hover is active, not clicking, and `hover.seq != 0`,
/// - pointer actually moved (`hover.seq != last_seq`),
/// - no real touch/click is active (`real_touch_held == 0 && real_touch_trigger == 0`),
/// - no D-pad/stick direction is active (`pad_dir == -1`),
/// - no Pause Options slider is actively being dragged (`!slider_dragging`).
#[inline]
pub fn pause_hover_should_inject(
    hover: MenuHoverMailbox,
    last_seq: u8,
    real_touch_held: u32,
    real_touch_trigger: u32,
    pad_dir: i32,
    slider_dragging: bool,
) -> bool {
    hover.active
        && !hover.clicking
        && hover.seq != 0
        && hover.seq != last_seq
        && real_touch_held == 0
        && real_touch_trigger == 0
        && pad_dir < 0
        && !slider_dragging
}

/// Pure hitbox hit-test helper for `override_007226c4` (`Dialog::UpdateInput`).
///
/// Matches KIU's native inclusive hitbox bounds `x0 <= hx <= x1 && y0 <= hy <= y1`.
#[inline]
pub fn dialog_hover_hit_index(hx: i32, hy: i32, hitboxes: &[(i16, i16, i16, i16)]) -> Option<usize> {
    for (idx, &(x0, x1, y0, y1)) in hitboxes.iter().enumerate() {
        if hx >= x0 as i32 && hx <= x1 as i32 && hy >= y0 as i32 && hy <= y1 as i32 {
            return Some(idx);
        }
    }
    None
}

/// Returns `true` when a frontend `MenuTouchController` hit target is a safe
/// two-tap focusable button (focuses on `OnClick(0x01)` without immediately
/// confirming/activating) rather than a single-click immediate-action control
/// (Back arrow, Scrollbar, ON/OFF toggle, Sort/Page/Erase/Copy/SingleClick).
#[inline]
pub fn is_safe_frontend_hover_target(body_name: &str, entry_name: &str, hx: u16, hy: u16) -> bool {
    let body_low = body_name.to_ascii_lowercase();
    let entry_low = entry_name.to_ascii_lowercase();

    // Reject empty/unidentified targets conservatively unless an explicit body or mesh name exists.
    if body_low.is_empty() && entry_low.is_empty() {
        return false;
    }

    // Never hover-fire immediate ON/OFF toggle switches (`nh_ON` / `nh_OFF`) in Options.
    if entry_low == "nh_on" || entry_low == "nh_off" {
        return false;
    }

    // Never hover-fire MenuContinue (`510.zrc`) immediate-action OK, scrollbar, or choice buttons,
    // Records scroll arrows (`icon` / `ML_B001*`), Audio volume sliders, or Offerings odometer/offer/notice.
    if body_low == "ok"
        || entry_low == "ok"
        || body_low == "scr"
        || entry_low == "scr"
        || body_low == "sel"
        || entry_low == "sel"
        || body_low == "icon"
        || body_low == "music"
        || body_low == "se"
        || body_low == "voice"
        || body_low == "bgm"
        || body_low == "sfx"
        || body_low == "vol"
        || body_low == "mute"
        || body_low == "ar"
        || body_low == "ar_btn"
        || body_low == "arcam"
        || body_low == "camera"
        || body_low == "photo"
        || body_low == "ar_mode"
        || body_low.contains("barhandle")
        || body_low.contains("knob")
        || body_low == "thumb"
        || body_low.contains("scroll_thumb")
        || body_low.contains("slider_thumb")
        || body_low.contains("handle")
        || body_low == "counter"
        || body_low == "gift"
        || body_low == "warning"
        || body_low.starts_with("mencontinue")
        || body_low.starts_with("mencmnscbar")
        || entry_low.starts_with("bl_b6000")
        || entry_low.starts_with("bl_b400")
        || entry_low.starts_with("ml_b001")
        || entry_low.starts_with("mn_b001")
    {
        return false;
    }

    // Never hover-fire Back buttons, Scrollbars, SingleClick immediate buttons,
    // Page/Sort/Tab/OK/Cancel/Erase/Copy/Cauldron controls.
    for blocked in [
        "back",
        "return",
        "scroll",
        "scrbar",
        "slider",
        "bar",
        "singleclick",
        "single_click",
        "cauldron",
        "nabe",
        "erase",
        "delete",
        "copy",
        "sort",
        "page",
        "tab",
        "arrow",
        "allow",
        "okbutton",
        "howtoplay",
        "manual",
        "arcard",
        "arbutton",
        "gear_btn",
        "x_btn",
        "toggle",
        "switch",
        "close",
        "cancel",
        "dec",
        "inc",
        "plus",
        "minus",
    ] {
        if body_low.contains(blocked) || entry_low.contains(blocked) {
            return false;
        }
    }

    // In KIU's Weapon / Armory list (`WpnBt120` etc.), a single mesh covers the
    // rows, favorite star column (`x < 52`), and right scrollbar (`x >= 264`).
    // Restrict hover to the row body so hovering the scrollbar or star never
    // triggers unintended grabs or favorite toggles.
    if body_low.starts_with("wpnbt") && (!(52..264).contains(&hx) || !(34..206).contains(&hy)) {
        return false;
    }

    true
}

/// Computes the deduplication key for a hovered frontend menu target.
///
/// Multi-row list containers (`WpnBt*`, etc.) share one `(actor, part)` across
/// all visible rows and resolve the focused row from `(x, y)`, so we include a
/// coarse vertical band (`hy / 8`) in their key to allow smooth row-by-row hover.
#[inline]
pub fn frontend_hover_target_key(actor: u32, hit_part: u32, body_name: &str, hy: u16) -> u64 {
    let body_low = body_name.to_ascii_lowercase();
    let band = if body_low.starts_with("wpnbt") {
        (hy / 8) as u64
    } else if body_low.contains("list") {
        // Records rows are ~25 native px tall; avoid firing 3-4 redundant dispatches per row.
        (hy / 24) as u64
    } else {
        0
    };
    ((actor as u64) << 32) | (((hit_part & 0xFFFF) as u64) << 16) | (band & 0xFFFF)
}

#[inline]
unsafe fn find_actor_component(ctx: &mut Context, entity: u32, comp_key: u32) -> u32 {
    if !valid_heap_ptr(entity) {
        return 0;
    }
    let end_node = entity + 0x1A8;
    let mut cur = unsafe { mem_read32(ctx, entity + 0x1AC) };
    let mut best = end_node;
    for _ in 0..64 {
        if !valid_heap_ptr(cur) {
            break;
        }
        if unsafe { mem_read8(ctx, cur + 0x10) } == 0 {
            break;
        }
        let k = unsafe { mem_read32(ctx, cur + 0x14) };
        if k < comp_key {
            cur = unsafe { mem_read32(ctx, cur + 0x0C) };
        } else {
            best = cur;
            cur = unsafe { mem_read32(ctx, cur + 0x08) };
        }
    }
    if best == end_node || !valid_heap_ptr(best) {
        return 0;
    }
    if unsafe { mem_read32(ctx, best + 0x14) } > comp_key {
        return 0;
    }
    let found = unsafe { mem_read32(ctx, best) };
    let end_val = unsafe { mem_read32(ctx, end_node) };
    if found == end_val || !valid_heap_ptr(found) {
        return 0;
    }
    found
}

#[inline]
unsafe fn read_guest_cstr<'a>(ctx: &mut Context, ptr: u32, buf: &'a mut [u8; 64]) -> &'a str {
    if ptr < 0x0010_0000 || ptr >= 0x1800_0000 {
        return "";
    }
    let mut len = 0usize;
    while len < buf.len() {
        let b = unsafe { mem_read8(ctx, ptr.wrapping_add(len as u32)) };
        if b == 0 {
            break;
        }
        if !(0x20..=0x7E).contains(&b) {
            break;
        }
        buf[len] = b;
        len += 1;
    }
    std::str::from_utf8(&buf[..len]).unwrap_or("")
}

#[inline]
unsafe fn call_guest_fn(aot_ctx: *mut AotExecContext, guest_pc: u32) -> bool {
    let loaded = unsafe { (*aot_ctx).loaded_ptr };
    if loaded.is_null() {
        return false;
    }
    let Some(body) = (unsafe { &*loaded }).lookup_uncached(guest_pc) else {
        return false;
    };
    unsafe { call_original(aot_ctx, body, guest_pc) }
}

#[inline]
unsafe fn call_guest_fn_with_budget(
    aot_ctx: *mut AotExecContext,
    guest_pc: u32,
    min_budget: u64,
) -> bool {
    let orig_budget = unsafe { (*aot_ctx).ctx.budget };
    let boosted = orig_budget.max(min_budget.min(i32::MAX as u64) as i32);
    unsafe { (*aot_ctx).ctx.budget = boosted };
    let ok = unsafe { call_guest_fn(aot_ctx, guest_pc) };
    let remaining = unsafe { (*aot_ctx).ctx.budget };
    let spent = boosted.saturating_sub(remaining).max(0);
    unsafe {
        (*aot_ctx).ctx.budget = if orig_budget > 0 {
            orig_budget.saturating_sub(spent).max(0)
        } else {
            orig_budget
        };
    }
    ok
}

// In-battle Pause menu hover (`PauseMenu::UpdateInput`, `0x0060DC7C` USA / `0x0060DDC8` EUR).
//
// KIU's pause sub-handlers (`0xA129F0`, `0xA01DA0`, `0x9E42D0`) natively treat
// `touch_held = 1, touch_trigger = 0` as hover-highlight without activating,
// and activate cleanly on the first real click (`touch_trigger = 1`).
def_override!(fn override_0060dc7c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ec = &mut *aot_ctx;
        let pause_mgr = ec.ctx.r[0];
        let pad_dir = ec.ctx.r[2] as i32;
        let real_touch_held = ec.ctx.r[3];
        let sp = ec.ctx.r[13];
        let real_touch_trigger = mem_read32(&mut ec.ctx, sp);
        let orig_x = mem_read32(&mut ec.ctx, sp.wrapping_add(4));
        let orig_y = mem_read32(&mut ec.ctx, sp.wrapping_add(8));

        let hover = unpack_menu_hover(mem_read32(&mut ec.ctx, MENU_HOVER));
        if !hover.active {
            PAUSE_HOVER_SEQ.store(0, Ordering::Relaxed);
        }
        let last_seq = PAUSE_HOVER_SEQ.load(Ordering::Relaxed) as u8;
        let slider_dragging = valid_guest_ptr(pause_mgr)
            && (mem_read32(&mut ec.ctx, pause_mgr.wrapping_add(0x243C + 0x704)) & 0x10) != 0;

        let inject = pause_hover_should_inject(
            hover,
            last_seq,
            real_touch_held,
            real_touch_trigger,
            pad_dir,
            slider_dragging,
        );

        if inject {
            PAUSE_HOVER_SEQ.store(hover.seq as u32, Ordering::Relaxed);
            ec.ctx.r[3] = 1; // touch_held = 1 (hover highlight)
            mem_write32(&mut ec.ctx, sp, 0); // touch_trigger = 0 (do NOT click/activate)
            mem_write32(&mut ec.ctx, sp.wrapping_add(4), hover.x as u32);
            mem_write32(&mut ec.ctx, sp.wrapping_add(8), hover.y as u32);
        } else if real_touch_held != 0 || real_touch_trigger != 0 || pad_dir >= 0 {
            if hover.seq != 0 {
                PAUSE_HOVER_SEQ.store(hover.seq as u32, Ordering::Relaxed);
            }
        }

        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_pause_input);

        if inject {
            let ec = &mut *aot_ctx;
            mem_write32(&mut ec.ctx, sp, real_touch_trigger);
            mem_write32(&mut ec.ctx, sp.wrapping_add(4), orig_x);
            mem_write32(&mut ec.ctx, sp.wrapping_add(8), orig_y);
        }
    }
});

// Confirmation & System Dialog hover (`Dialog::UpdateInput`, `0x007226C4` USA / `0x0072285C` EUR).
//
// Runs the original handler first so real clicks and D-pad/A/B inputs always take
// priority; then, when the pointer has moved over a dialog button hitbox while the
// dialog is interactive (`[dialog + 0x270] & 0x0020_0000`), updates the highlighted
// button index (`[dialog + 0x294]`) and button text highlight colors without confirming.
def_override!(fn override_007226c4<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let dialog = (*aot_ctx).ctx.r[0];
        if valid_guest_ptr(dialog) {
            let flags = mem_read32(&mut (*aot_ctx).ctx, dialog.wrapping_add(0x270));
            if (flags & DIALOG_FLAG_INTERACTIVE) != 0 {
                // Keep dialog-modal state latched across host frames so Together's
                // 16:9 presenter and touch mapper stay locked on the centered modal.
                DIALOG_ACTIVE_TICKS.store(4, Ordering::Relaxed);
            }
        }
        let prev_sel = if valid_guest_ptr(dialog) {
            mem_read32(&mut (*aot_ctx).ctx, dialog.wrapping_add(0x294)) as i32
        } else {
            -1
        };

        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_dialog_input);
        if !completed || !valid_guest_ptr(dialog) {
            return;
        }

        let ec = &mut *aot_ctx;
        let hover = unpack_menu_hover(mem_read32(&mut ec.ctx, MENU_HOVER));
        if !hover.active {
            DIALOG_HOVER_SEQ.store(0, Ordering::Relaxed);
            return;
        }
        if hover.clicking || hover.seq == 0 {
            if hover.seq != 0 {
                DIALOG_HOVER_SEQ.store(hover.seq as u32, Ordering::Relaxed);
            }
            return;
        }

        let cur_sel = mem_read32(&mut ec.ctx, dialog.wrapping_add(0x294)) as i32;
        if cur_sel != prev_sel {
            // D-pad or click just changed selection on this tick; defer to it.
            DIALOG_HOVER_SEQ.store(hover.seq as u32, Ordering::Relaxed);
            return;
        }

        let last_seq = DIALOG_HOVER_SEQ.load(Ordering::Relaxed) as u8;
        if hover.seq == last_seq {
            return;
        }

        let flags = mem_read32(&mut ec.ctx, dialog.wrapping_add(0x270));
        if (flags & DIALOG_FLAG_INTERACTIVE) == 0 {
            return;
        }

        let btn_count = mem_read32(&mut ec.ctx, dialog.wrapping_add(0x28C)) as i32;
        if !(1..=3).contains(&btn_count) {
            return;
        }

        DIALOG_HOVER_SEQ.store(hover.seq as u32, Ordering::Relaxed);

        let mut hitboxes = [(0i16, 0i16, 0i16, 0i16); 3];
        let count = btn_count as usize;
        for (i, slot) in hitboxes.iter_mut().take(count).enumerate() {
            let base = dialog.wrapping_add(0x2A8 + (i as u32) * 8);
            let w0 = mem_read32(&mut ec.ctx, base);
            let w1 = mem_read32(&mut ec.ctx, base.wrapping_add(4));
            *slot = (
                (w0 & 0xFFFF) as i16,
                (w0 >> 16) as i16,
                (w1 & 0xFFFF) as i16,
                (w1 >> 16) as i16,
            );
        }

        if let Some(hit) = dialog_hover_hit_index(hover.x as i32, hover.y as i32, &hitboxes[..count]) {
            let hit_i32 = hit as i32;
            if hit_i32 != cur_sel {
                mem_write32(&mut ec.ctx, dialog.wrapping_add(0x294), hit as u32);
                let vis = mem_read32(&mut ec.ctx, dialog.wrapping_add(0x2C4));
                mem_write32(&mut ec.ctx, dialog.wrapping_add(0x2C4), vis & !0xE);
                for k in 0..count {
                    let color = if k == hit {
                        DIALOG_COLOR_FOCUSED
                    } else {
                        DIALOG_COLOR_UNFOCUSED
                    };
                    mem_write32(
                        &mut ec.ctx,
                        dialog.wrapping_add(0x314 + (k as u32) * 0x28),
                        color,
                    );
                }
            }
        }
    }
});

// Frontend 3D Menu Touch hover (`MenuTouchController::Update`, `0x00A395E0` USA / `0x00A39864` EUR).
//
// Runs the original update first so real clicks, releases, drags, and 3D model
// orbiting execute untouched. When no real touch is active and the mouse moved to a
// new bottom-screen coordinate on a hover-safe frontend screen, raycasts via KIU's
// own `fn_menu_raycast` (`0x00A38324` USA / `0x00A385A8` EUR), filters out single-click
// immediate-action widgets (Back, Scrollbar, ON/OFF switches, etc.), and focuses the
// hovered button via `fn_menu_dispatch_down` (`0x00A38728` USA / `0x00A389AC` EUR)
// without setting `was_touching` (`[self + 0x2C]`), drag grab, or `OnTouchRelease`.
def_override!(fn override_00a395e0<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let self_ptr = (*aot_ctx).ctx.r[0];
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_menu_touch_update);
        if !completed || !valid_guest_ptr(self_ptr) {
            return;
        }

        let ec = &mut *aot_ctx;
        let hover = unpack_menu_hover(mem_read32(&mut ec.ctx, MENU_HOVER));
        if !hover.active {
            FRONTEND_HOVER_SEQ.store(0, Ordering::Relaxed);
            FRONTEND_HOVER_TARGET.store(0, Ordering::Relaxed);
            return;
        }
        if hover.clicking || !hover.frontend_safe || hover.seq == 0 {
            if hover.clicking {
                FRONTEND_HOVER_TARGET.store(0, Ordering::Relaxed);
            }
            if hover.seq != 0 {
                FRONTEND_HOVER_SEQ.store(hover.seq as u32, Ordering::Relaxed);
            }
            return;
        }

        let last_seq = FRONTEND_HOVER_SEQ.load(Ordering::Relaxed) as u8;
        if hover.seq == last_seq {
            return;
        }

        // Never inject synthetic hover while any real touch, click, drag, orbit, or disable flag is active.
        let touch_trigger = mem_read32(&mut ec.ctx, self_ptr.wrapping_add(0x20));
        let touch_held = mem_read32(&mut ec.ctx, self_ptr.wrapping_add(0x24));
        let touch_release = mem_read32(&mut ec.ctx, self_ptr.wrapping_add(0x28));
        let was_touching = mem_read8(&mut ec.ctx, self_ptr.wrapping_add(0x2C));
        let disabled = mem_read8(&mut ec.ctx, self_ptr.wrapping_add(0x200));
        let drag_obj = mem_read32(&mut ec.ctx, self_ptr.wrapping_add(0x5FC));
        let orbit_active = mem_read8(&mut ec.ctx, self_ptr.wrapping_add(0x604));
        if touch_trigger != 0
            || touch_held != 0
            || touch_release != 0
            || was_touching != 0
            || disabled != 0
            || drag_obj != 0
            || orbit_active != 0
        {
            FRONTEND_HOVER_SEQ.store(hover.seq as u32, Ordering::Relaxed);
            FRONTEND_HOVER_TARGET.store(0, Ordering::Relaxed);
            return;
        }

        FRONTEND_HOVER_SEQ.store(hover.seq as u32, Ordering::Relaxed);

        // Save guest register state before invoking KIU's native raycast & focus helpers.
        let saved_r = ec.ctx.r;
        let saved_flags = (ec.ctx.n, ec.ctx.z, ec.ctx.c, ec.ctx.v, ec.ctx.q, ec.ctx.ge, ec.ctx.thumb);
        let mut saved_vfp = [0u32; 16];
        for (i, slot) in saved_vfp.iter_mut().enumerate() {
            *slot = *ec.ctx.vfp.add(i);
        }

        // Allocate 32 bytes of aligned guest scratch stack space:
        // [scratch + 0..16]  = HitResult { node, part_idx, z, entry }
        // [scratch + 16..24] = [hover_x as f32, hover_y as f32]
        let scratch = (saved_r[13].wrapping_sub(32)) & !7;
        let pos_ptr = scratch.wrapping_add(16);
        mem_write32(&mut ec.ctx, scratch, 0);
        mem_write32(&mut ec.ctx, scratch.wrapping_add(4), u32::MAX);
        mem_write32(&mut ec.ctx, scratch.wrapping_add(8), 0);
        mem_write32(&mut ec.ctx, scratch.wrapping_add(12), 0);
        mem_write32(&mut ec.ctx, pos_ptr, (hover.x as f32).to_bits());
        mem_write32(&mut ec.ctx, pos_ptr.wrapping_add(4), (hover.y as f32).to_bits());

        ec.ctx.r[0] = scratch;
        ec.ctx.r[1] = self_ptr;
        ec.ctx.r[2] = pos_ptr;
        ec.ctx.r[13] = scratch;
        let ray_ok = call_guest_fn(aot_ctx, R::ADDRS.fn_menu_raycast);

        let mut dispatch_safe = false;
        let mut target_key: u64 = 0;

        if ray_ok {
            let ec = &mut *aot_ctx;
            let hit_node = mem_read32(&mut ec.ctx, scratch);
            let hit_part = mem_read32(&mut ec.ctx, scratch.wrapping_add(4));
            let hit_entry = mem_read32(&mut ec.ctx, scratch.wrapping_add(12));

            if valid_guest_ptr(hit_node) && hit_part != u32::MAX && valid_guest_ptr(hit_entry) {
                let actor = mem_read32(&mut ec.ctx, hit_node.wrapping_add(0x38));
                if valid_guest_ptr(actor) {
                    let mut entry_buf = [0u8; 64];
                    let entry_str_ptr = mem_read32(&mut ec.ctx, hit_entry);
                    let entry_name = read_guest_cstr(&mut ec.ctx, entry_str_ptr, &mut entry_buf);

                    let mut body_buf = [0u8; 64];
                    let body_name = {
                        let comp = find_actor_component(
                            &mut ec.ctx,
                            actor,
                            R::ADDRS.menu_body_name_key,
                        );
                        if valid_guest_ptr(comp) {
                            let body_param = mem_read32(&mut ec.ctx, comp.wrapping_add(0x1C));
                            if valid_guest_ptr(body_param) {
                                let name_ptr = mem_read32(&mut ec.ctx, body_param.wrapping_add(0x1C));
                                read_guest_cstr(&mut ec.ctx, name_ptr, &mut body_buf)
                            } else {
                                ""
                            }
                        } else {
                            ""
                        }
                    };

                    let mut safe = is_safe_frontend_hover_target(body_name, entry_name, hover.x, hover.y);
                    if safe && MENU_BOARD_HOVER_ACTIVE.load(Ordering::Relaxed) {
                        safe = !is_menu_board_blocked_hover_target(body_name, entry_name);
                    }
                    if safe {
                        target_key = frontend_hover_target_key(actor, hit_part, body_name, hover.y);
                        if let Some(book_slot) = file_select_book_slot(body_name, entry_name) {
                            let current_slot = FILE_SELECT_CURRENT_SLOT.load(Ordering::Relaxed);
                            if file_select_book_hover_safe(book_slot, current_slot) {
                                if target_key != FRONTEND_HOVER_TARGET.load(Ordering::Relaxed) {
                                    dispatch_safe = true;
                                    // Optimistically advance tracked slot so rapid hover ticks
                                    // before `override_003011bc` runs cannot double-tap it open.
                                    FILE_SELECT_CURRENT_SLOT.store(book_slot, Ordering::Relaxed);
                                }
                            } else {
                                // Already-focused save book (or unknown slot): never dispatch
                                // touch-down on hover, because File Select opens it immediately.
                                FRONTEND_HOVER_TARGET.store(target_key, Ordering::Relaxed);
                            }
                        } else if target_key != FRONTEND_HOVER_TARGET.load(Ordering::Relaxed) {
                            dispatch_safe = true;
                        }
                    } else {
                        FRONTEND_HOVER_TARGET.store(0, Ordering::Relaxed);
                    }
                }
            } else {
                // Pointer moved onto empty space — clear last hovered target so
                // re-entering the same button later highlights it immediately.
                FRONTEND_HOVER_TARGET.store(0, Ordering::Relaxed);
            }
        }

        if dispatch_safe {
            let ec = &mut *aot_ctx;
            FRONTEND_HOVER_TARGET.store(target_key, Ordering::Relaxed);
            ec.ctx.r[0] = self_ptr;
            ec.ctx.r[1] = pos_ptr;
            ec.ctx.r[13] = scratch;
            let _ = call_guest_fn(aot_ctx, R::ADDRS.fn_menu_dispatch_down);
        }

        // Restore guest registers & flags cleanly before returning to caller.
        let ec = &mut *aot_ctx;
        ec.ctx.r = saved_r;
        (ec.ctx.n, ec.ctx.z, ec.ctx.c, ec.ctx.v, ec.ctx.q, ec.ctx.ge, ec.ctx.thumb) = saved_flags;
        for (i, &val) in saved_vfp.iter().enumerate() {
            *ec.ctx.vfp.add(i) = val;
        }
    }
});

const MARKER_OVERRIDE_NONE: u32 = 0;
const MARKER_OVERRIDE_TEAMMATE: u32 = 1;
const MARKER_OVERRIDE_OUT_OF_RANGE_ENEMY: u32 = 2;
const MARKER_ENTRY_BYTES: u32 = 56;
const MARKER_ENTRY_WORDS: usize = 14;
const MARKER_ENTRY_COLOR_OFF: u32 = 0x28;
const MARKER_TEAMMATE_WHITE_RGB: u32 = 0x00FF_FFFF;
const MARKER_OUT_OF_RANGE_GREEN_RGB: u32 = 0x0077_F07C;

/// Transient single-call marker mode passed synchronously from `override_007cd5e0`
/// (`SubmitFighterMarker`) to its direct callee `override_006f0c94` (`PushFighterMarker`).
static MARKER_OVERRIDE_KIND: AtomicU32 = AtomicU32::new(MARKER_OVERRIDE_NONE);

/// Pure post-processing helper for `override_006f0c94` (`PushFighterMarker`) on a
/// contiguous guest slice of `delta` 56-byte marker entries (`delta == 7` or `11`),
/// returning the new entry count to commit at `[renderer + 0x08]`.
fn rewrite_fighter_marker_entries(entries: &mut [[u32; MARKER_ENTRY_WORDS]], kind: u32) -> usize {
    let delta = entries.len();
    if delta != 7 && delta != 11 {
        return delta;
    }
    const COLOR_WORD: usize = (MARKER_ENTRY_COLOR_OFF / 4) as usize;
    match kind {
        MARKER_OVERRIDE_TEAMMATE => {
            // Keep +1 (Weapon Icon) and +2 (Teammate Team HP Bar).
            entries[0] = entries[1];
            entries[1] = entries[2];
            if delta == 11 {
                // Keep +7..+10 (3 name shadows + 1 foreground name) -> +2..+5.
                for i in 0..4 {
                    entries[2 + i] = entries[7 + i];
                }
                // Restore vanilla teammate white text on the foreground name quad (+5).
                entries[5][COLOR_WORD] =
                    (entries[5][COLOR_WORD] & 0xFF00_0000) | MARKER_TEAMMATE_WHITE_RGB;
                6
            } else {
                2
            }
        }
        MARKER_OVERRIDE_OUT_OF_RANGE_ENEMY => {
            // Drop +0 (in-range lock-on diamond), shift +1..+delta down by 1.
            for i in 0..(delta - 1) {
                entries[i] = entries[i + 1];
            }
            // Recolor the 4 corner brackets (originally +3..+6, now +2..+5) to vanilla green.
            for entry in entries.iter_mut().take(6).skip(2) {
                entry[COLOR_WORD] = (entry[COLOR_WORD] & 0xFF00_0000) | MARKER_OUT_OF_RANGE_GREEN_RGB;
            }
            delta - 1
        }
        _ => delta,
    }
}

// ============================================================================
// Override: SubmitFighterMarker (`0x007CD5E0` USA / `0x007CD778` EUR)
// ============================================================================
// KIU natively draws `[Weapon Icon] + [Team-Colored HP Bar] + [Name]` overhead
// ONLY for in-range enemies (`mode == 0`), hiding the HP bar & name on distant
// enemies (`mode == 1`) and showing ONLY a floating white name on teammates
// (`mode == 2`). Local player is already excluded by `FighterMarkerLoop`
// (`0x00A2C2F0`) and double-checked here against `read_pit_fighter_entity`.
//
// Gated strictly on `OnlineManager::initialized` (`[0x00D6_35C0] + 0xB0 != 0`)
// AND active battle engine (`[0x00EE_30A8] == 0x101`) so Solo chapters (e.g.
// Magnus / Dark Pit) and Solo Practice Range are never altered.
def_override!(fn override_007cd5e0<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ec = &mut *aot_ctx;
        // Only modify overhead markers during Together Mode battles / Practice Range.
        let online_mgr = mem_read32(&mut ec.ctx, R::ADDRS.bss(crate::KIU_ONLINE_MGR_GLOBAL));
        let online_active = (0x00D0_0000..0x2000_0000).contains(&online_mgr)
            && (online_mgr & 3) == 0
            && mem_read8(&mut ec.ctx, online_mgr + crate::KIU_ONLINE_MGR_INIT_OFFSET) != 0;
        if !online_active || mem_read32(&mut ec.ctx, 0x00EE_30A8) != 0x101 {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_submit_fighter_marker);
            return;
        }
        let sp = ec.ctx.r[13];
        let target_team = ec.ctx.r[3];
        let fighter = mem_read32(&mut ec.ctx, sp.wrapping_add(4));
        let local_player = read_pit_fighter_entity(&mut ec.ctx, &R::ADDRS);

        // Never alter markers if the local player ever reaches SubmitFighterMarker.
        if fighter != 0 && fighter == local_player {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_submit_fighter_marker);
            return;
        }

        let orig_in_range = mem_read32(&mut ec.ctx, sp.wrapping_add(8));
        let orig_local_team = mem_read32(&mut ec.ctx, sp.wrapping_add(12));
        let is_teammate = target_team == orig_local_team;
        let is_out_of_range_enemy = !is_teammate && orig_in_range == 0;

        let kind = if is_teammate {
            mem_write32(&mut ec.ctx, sp.wrapping_add(8), 1);
            mem_write32(&mut ec.ctx, sp.wrapping_add(12), 0xFFFF_FFFF);
            MARKER_OVERRIDE_TEAMMATE
        } else if is_out_of_range_enemy {
            mem_write32(&mut ec.ctx, sp.wrapping_add(8), 1);
            MARKER_OVERRIDE_OUT_OF_RANGE_ENEMY
        } else {
            MARKER_OVERRIDE_NONE
        };

        MARKER_OVERRIDE_KIND.store(kind, Ordering::Relaxed);
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_submit_fighter_marker);
        MARKER_OVERRIDE_KIND.store(MARKER_OVERRIDE_NONE, Ordering::Relaxed);

        if kind != MARKER_OVERRIDE_NONE {
            let ec = &mut *aot_ctx;
            mem_write32(&mut ec.ctx, sp.wrapping_add(8), orig_in_range);
            mem_write32(&mut ec.ctx, sp.wrapping_add(12), orig_local_team);
        }
    }
});

// ============================================================================
// Override: PushFighterMarker (`0x006F0C94` USA / `0x006F0DE0` EUR)
// ============================================================================
// Post-processes the 56-byte 3D billboard entries just appended by `mode == 0`
// (`+0`: target diamond, `+1`: weapon/angel/status icon, `+2`: team HP bar,
// `+3..+6`: 4 target brackets, `+7..+10`: 3 name shadows + foreground name):
//   - Teammates: strip target diamond & brackets so teammates are NEVER confused
//     with enemies, keep `[Weapon Icon] + [Team-Colored HP Bar] + [White Name]`.
//   - Out-of-range enemies: strip the lock-on diamond and recolor the 4 brackets
//     to vanilla out-of-range green (`0x77F07C`) so players keep accurate range
//     feedback while still seeing `[Weapon Icon] + [Enemy HP Bar] + [Red Name]`.
def_override!(fn override_006f0c94<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let kind = MARKER_OVERRIDE_KIND.load(Ordering::Relaxed);
        if kind == MARKER_OVERRIDE_NONE {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_push_fighter_marker);
            return;
        }

        let renderer = (*aot_ctx).ctx.r[0];
        if !valid_guest_ptr(renderer) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_push_fighter_marker);
            return;
        }

        let old_count = mem_read32(&mut (*aot_ctx).ctx, renderer.wrapping_add(0x08));
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_push_fighter_marker);
        if !completed {
            return;
        }

        let ec = &mut *aot_ctx;
        let new_count = mem_read32(&mut ec.ctx, renderer.wrapping_add(0x08));
        let buf = mem_read32(&mut ec.ctx, renderer.wrapping_add(0x208));
        let delta = new_count.saturating_sub(old_count) as usize;
        if !valid_guest_ptr(buf) || (delta != 7 && delta != 11) {
            return;
        }

        let mut entries = [[0u32; 14]; 11];
        for (i, entry) in entries.iter_mut().take(delta).enumerate() {
            let base = buf.wrapping_add((old_count + i as u32).wrapping_mul(MARKER_ENTRY_BYTES));
            for (w, slot) in entry.iter_mut().enumerate() {
                *slot = mem_read32(&mut ec.ctx, base.wrapping_add((w as u32) * 4));
            }
        }
        let kept = rewrite_fighter_marker_entries(&mut entries[..delta], kind);
        for (i, entry) in entries.iter().take(kept).enumerate() {
            let base = buf.wrapping_add((old_count + i as u32).wrapping_mul(MARKER_ENTRY_BYTES));
            for (w, &val) in entry.iter().enumerate() {
                mem_write32(&mut ec.ctx, base.wrapping_add((w as u32) * 4), val);
            }
        }
        mem_write32(&mut ec.ctx, renderer.wrapping_add(0x08), old_count + kept as u32);
    }
});

const MII_MGR_GLOBAL: u32 = 0x00D6_3658;
const NET_MGR_GLOBAL: u32 = 0x00D6_36B4;
const NET_MGR_PLAYERS_OFFSET: u32 = 0x2AC90;
const NET_MGR_PLAYER_STRIDE: u32 = 0xD0;

/// Returns `true` when `mii_mgr` (`[MiiMgr + 0xF8]`) holds a real dumped `CFL_Res.dat`
/// (non-zero section offsets at `+0x04`) rather than Zakuro's all-zero placeholder.
#[inline]
unsafe fn mii_mgr_has_real_resource(ctx: &mut Context, mii_mgr: u32) -> bool {
    if !valid_guest_ptr(mii_mgr) {
        return false;
    }
    let res_buf = mem_read32(ctx, mii_mgr.wrapping_add(0xF8));
    valid_guest_ptr(res_buf) && mem_read32(ctx, res_buf.wrapping_add(4)) != 0
}

// `MiiMgr::CanEnqueue` (`0x002DC310` USA / `0x002DC3A8` EUR):
// Returns `0` when no real dumped `CFL_Res.dat` is loaded so KIU skips rendering
// corrupted Mii FBOs and falls back to its built-in icons (e.g. `MenOnLocalBt_Dynamic0001`
// little-person silhouette in Together Connection List and the default icon in Friends).
// Always runs `call_original` (a 10-instruction read-only leaf) before overriding `r0 = 0`
// so AOT return state (`r[15] = lr`, `thumb`, `budget`, `exit`) is updated properly even
// when re-entered directly through `LoadedAot::enter()`.
def_override!(fn override_002dc310<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let mii_mgr = (*aot_ctx).ctx.r[0];
        let suppress = !mii_mgr_has_real_resource(&mut (*aot_ctx).ctx, mii_mgr);
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_mii_can_enqueue);
        if completed && suppress {
            (*aot_ctx).ctx.r[0] = 0;
        }
    }
});

// `MiiRT_alloc` (`0x002D8BE4` USA / `0x002D8C7C` EUR):
// Zero-fills freshly allocated Morton-tiled RGBA8 Mii render target buffers (`w * h * 4`
// bytes at `align128([rt + 0x08])`) so Save Select / Profile / StreetPass never display
// uninitialized FCRAM garbage when `CFL_Res.dat` is absent.
def_override!(fn override_002d8be4<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let rt = (*aot_ctx).ctx.r[0];
        let w = (*aot_ctx).ctx.r[2];
        let h = (*aot_ctx).ctx.r[3];
        let sp = (*aot_ctx).ctx.r[13];
        let ext_buf = if valid_guest_ptr(sp) {
            mem_read32(&mut (*aot_ctx).ctx, sp)
        } else {
            1
        };
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_mii_rt_alloc);
        if !completed {
            return;
        }
        let ec = &mut *aot_ctx;
        if ext_buf == 0
            && ec.ctx.r[0] != 0
            && valid_guest_ptr(rt)
            && w > 0
            && w <= 256
            && h > 0
            && h <= 256
        {
            let raw = mem_read32(&mut ec.ctx, rt.wrapping_add(0x08));
            if valid_guest_ptr(raw) {
                let aligned = raw.wrapping_add(127) & !127;
                if valid_guest_ptr(aligned) {
                    let words = w.saturating_mul(h);
                    for i in 0..words {
                        mem_write32(&mut ec.ctx, aligned.wrapping_add(i * 4), 0);
                    }
                }
            }
        }
    }
});

// `Players::UpdateSlot` (`0x00317558` USA / `0x003175F0` EUR):
// In Together's Players list (`sub 5`), when no real `CFL_Res.dat` is present,
// temporarily presents active human slots (`(flags & 5) == 1`) with the CPU icon
// bit (`0x04`) set across the native call so KIU binds its crisp Light Angel /
// Dark Angel / FFA Pit silhouette (`MenOnSeleq02Bt_Dynamic1001/1002/1011..`)
// while preserving the host flag, player name, orange highlight, and weapon.
def_override!(fn override_00317558<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let this_ptr = (*aot_ctx).ctx.r[0];
        let slot_idx = (*aot_ctx).ctx.r[1];
        let player_idx = (*aot_ctx).ctx.r[2];
        let is_empty = (*aot_ctx).ctx.r[3];

        let mut patched_player: Option<(u32, u8, Option<u8>)> = None;
        if is_empty == 0 && player_idx < 16 && valid_guest_ptr(this_ptr) {
            let mii_mgr = mem_read32(&mut (*aot_ctx).ctx, R::ADDRS.bss(MII_MGR_GLOBAL));
            if !mii_mgr_has_real_resource(&mut (*aot_ctx).ctx, mii_mgr) {
                let net_mgr = mem_read32(&mut (*aot_ctx).ctx, R::ADDRS.bss(NET_MGR_GLOBAL));
                if valid_guest_ptr(net_mgr) {
                    let player = net_mgr
                        .wrapping_add(NET_MGR_PLAYERS_OFFSET)
                        .wrapping_add(player_idx.wrapping_mul(NET_MGR_PLAYER_STRIDE));
                    if valid_guest_ptr(player) {
                        let flags = mem_read8(&mut (*aot_ctx).ctx, player.wrapping_add(0x24));
                        if (flags & 0x05) == 0x01 {
                            let ffa_mode = mem_read32(&mut (*aot_ctx).ctx, this_ptr.wrapping_add(0x1EC)) == 1;
                            let mut saved_color = None;
                            if ffa_mode {
                                let cur_color = mem_read8(&mut (*aot_ctx).ctx, player.wrapping_add(0x25));
                                if cur_color > 11 {
                                    saved_color = Some(cur_color);
                                    mem_write8(
                                        &mut (*aot_ctx).ctx,
                                        player.wrapping_add(0x25),
                                        (slot_idx as u8) % 10,
                                    );
                                }
                            }
                            mem_write8(&mut (*aot_ctx).ctx, player.wrapping_add(0x24), flags | 0x04);
                            patched_player = Some((player, flags, saved_color));
                        }
                    }
                }
            }
        }

        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_players_update_slot);

        if let Some((player, orig_flags, saved_color)) = patched_player {
            mem_write8(&mut (*aot_ctx).ctx, player.wrapping_add(0x24), orig_flags);
            if let Some(orig_color) = saved_color {
                mem_write8(&mut (*aot_ctx).ctx, player.wrapping_add(0x25), orig_color);
            }
        }
    }
});

// ---------------------------------------------------------------------------
// 11. Native 60 FPS Timing, Dynamic Switcher, Audio/Cadence/Item Fixes &
//     Vanilla Crash Guards (Darkshade v296..v387, USA + EUR parity)
// ---------------------------------------------------------------------------

/// Global `.bss` pointer to KIU's presentation manager (`0x00D6_3824`, USA & EUR).
const KIU_PRESENT_GLOBAL: u32 = 0x00D6_3824;
/// Global `.bss` float holding active simulation frame units (`2.0` at 30 Hz, `1.0` at 60 Hz).
const KIU_FRAME_UNITS_GLOBAL: u32 = 0x00E1_74E4;
/// Global `.bss` pointer to KIU's world/scene state manager (`0x00D6_35E0`, USA & EUR).
const KIU_WORLD_GLOBAL: u32 = 0x00D6_35E0;
/// Global `.bss` pointer to KIU's active Moflex movie owner (`0x00D4_9450`, USA & EUR).
const KIU_MOVIE_GLOBAL: u32 = 0x00D4_9450;
/// Script wait-work RB-tree search key (`0x00D6_6E20`, USA & EUR).
const KIU_WAITKEY296: u32 = 0x00D6_6E20;
/// Global `.bss` pointer to KIU's screen-fade manager (`0x00D6_3620`, USA & EUR).
const KIU_FADES296: u32 = 0x00D6_3620;

/// Matches Darkshade's `ptr296` / `ptr330` check: 4-byte aligned guest pointer in
/// `.text` / `.rodata` / `.data` / `.bss` / heap / stack / FCRAM (`0x0010_0000..0x2000_0000`).
#[inline]
fn valid_kiu_ptr(p: u32) -> bool {
    (0x0010_0000..0x2000_0000).contains(&p) && (p & 3) == 0
}

#[inline]
fn return_to_lr(ctx: &mut Context) {
    let lr = ctx.r[14];
    ctx.r[15] = lr & !1;
    ctx.thumb = (lr & 1) as u8;
}

#[inline]
unsafe fn vfp_u32(ctx: &Context, r: usize) -> u32 {
    unsafe { *ctx.vfp.add(r & 31) }
}

#[inline]
unsafe fn vfp_set_u32(ctx: &mut Context, r: usize, bits: u32) {
    unsafe { *ctx.vfp.add(r & 31) = bits };
}

struct SavedGuestState {
    r: [u32; 16],
    flags: (u8, u8, u8, u8, u8, u8, u8),
    vfp: [u32; 32],
    fpscr: u32,
}

#[inline]
unsafe fn save_guest_state(ctx: &Context) -> SavedGuestState {
    let mut vfp = [0u32; 32];
    for (i, slot) in vfp.iter_mut().enumerate() {
        *slot = unsafe { *ctx.vfp.add(i) };
    }
    SavedGuestState {
        r: ctx.r,
        flags: (ctx.n, ctx.z, ctx.c, ctx.v, ctx.q, ctx.ge, ctx.thumb),
        vfp,
        fpscr: unsafe { *ctx.fpscr },
    }
}

#[inline]
unsafe fn restore_guest_state(ctx: &mut Context, saved: &SavedGuestState) {
    ctx.r = saved.r;
    (ctx.n, ctx.z, ctx.c, ctx.v, ctx.q, ctx.ge, ctx.thumb) = saved.flags;
    for (i, &val) in saved.vfp.iter().enumerate() {
        unsafe { *ctx.vfp.add(i) = val };
    }
    unsafe { *ctx.fpscr = saved.fpscr };
}

#[inline]
fn valid_kiu_ptr_range(p: u32, bytes: u32) -> bool {
    p >= 0x0010_0000 && p <= 0x2000_0000u32.saturating_sub(bytes) && (p & 3) == 0
}

#[inline]
fn held_fire_counter_next_bits(cur_bits: u32, frame_bits: u32) -> Option<u32> {
    let frame_f = f32::from_bits(frame_bits);
    if frame_bits >= 0x7F80_0000 || !(frame_f > 0.0_f32) || frame_bits == 0x4000_0000 {
        return None;
    }
    let next = f32::from_bits(cur_bits) + frame_f * 0.5_f32;
    Some(if next >= 3.0_f32 { 0.0_f32.to_bits() } else { next.to_bits() })
}

#[inline]
fn sound_velocity_limit_scaled(limit_bits: u32, frame_bits: u32) -> Option<f32> {
    let frame_f = f32::from_bits(frame_bits);
    if frame_bits < 0x7F80_0000 && frame_f > 0.0_f32 && frame_bits != 0x4000_0000 {
        Some(f32::from_bits(limit_bits) * (frame_f * 0.5_f32))
    } else {
        None
    }
}

#[inline]
fn is_daybreak_item_id(char_kind: u8, char_id: u16) -> bool {
    char_kind == 5 && char_id.wrapping_sub(58) < 3
}

#[inline]
unsafe fn is_daybreak_actor(ctx: &mut Context, actor: u32) -> bool {
    if !valid_kiu_ptr(actor) {
        return false;
    }
    let character = unsafe { mem_read32(ctx, actor.wrapping_add(0x1E4)) };
    if !valid_kiu_ptr(character) {
        return false;
    }
    let char_kind = unsafe { mem_read8(ctx, character.wrapping_add(0x2C)) };
    let char_id = unsafe { mem_read16(ctx, character.wrapping_add(0x20)) };
    is_daybreak_item_id(char_kind, char_id)
}

#[inline]
fn lightning_posture_should_keep(limit: f32, vel: [f32; 3]) -> bool {
    let speed2 = vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2];
    let limit2 = limit * limit;
    let a = speed2.to_bits();
    let b = limit2.to_bits();
    limit > 0.0_f32
        && (a & 0x8000_0000) == 0
        && (a & 0x7F80_0000) != 0x7F80_0000
        && (b & 0x7F80_0000) != 0x7F80_0000
        && speed2 > 0.0_f32
        && speed2 < limit2
}

/// Gravity term (`-0.5*g*dt^2`) of a grounded bullet's step at 60 FPS, or `None` to leave it alone.
///
/// `LocateProc::Integrate` drops a bullet by that much even while it rests on the floor, and cuts
/// the step's level travel short where the sweep hits the floor, at `clearance / fall` of it. Half
/// the `dt` is a quarter of the drop, so less is cut and the bullet runs up to 4x too fast (#105).
/// Falling as far as a 30 FPS step does cuts the same fraction off. After a hit the game also
/// moves the bullet back by `pullback` along its path, a fixed length taken twice as often at
/// 60 FPS, so the fall is shortened by what that second pull costs.
///
/// `vertical` and `level` are this step's `vy*dt` and level travel before the cut.
#[inline]
fn grounded_bullet_drop(
    vertical: f32,
    gravity_term: f32,
    level: f32,
    clearance: f32,
    pullback: f32,
) -> Option<f32> {
    // a step that goes up is a bounce
    if !(gravity_term.is_finite() && gravity_term < 0.0 && vertical <= -gravity_term) {
        return None;
    }
    let fall_60 = -(vertical + gravity_term);
    let fall_30 = -(2.0 * vertical + 4.0 * gravity_term);
    // how much of the pull is level, along a path falling `fall_30`
    let pull = |level: f32| pullback * level / level.hypot(fall_30);
    let extra = (pull(level) - 0.5 * pull(2.0 * level)) / level;
    let cut = clearance / fall_30 + if extra.is_finite() { extra } else { 0.0 };
    Some(-((clearance / cut).max(fall_60) + vertical))
}

/// Whether contact friction stops a bullet within one 30 FPS step: `min(friction*30*dt, 1)` is 1
/// at 30 FPS from a friction of 1, and only half of it at 60 FPS.
#[inline]
fn friction_stops_at_30fps(friction_x30: f32) -> bool {
    friction_x30.is_finite() && friction_x30 >= 30.0
}

#[inline]
fn is_together_pose_fighter_chid(chid: u16) -> bool {
    chid <= 2 || chid == 700
}

#[inline]
fn forget_daybreak_carry(locate: u32) {
    if let Ok(mut table) = DAYBREAK_CARRY.lock() {
        table.forget(locate);
    }
}

#[inline]
fn restore_daybreak_slot(idx: usize, prev_slot: DaybreakSlot) {
    if let Ok(mut table) = DAYBREAK_CARRY.lock() {
        table.restore_slot(idx, prev_slot);
    }
}

/// Exact vblank-unit queue conservation from Darkshade `presentation_timing_v330.c` / `scene_timing_v331.c`.
/// Returns `None` when `pending > 0x3FFF_FFFF` (overflow guard).
#[inline]
fn convert_scheduler_queue(
    old_60fps: bool,
    want_60fps: bool,
    pending: u32,
    remainder: u32,
) -> Option<(u32, u32)> {
    if pending > 0x3FFF_FFFF {
        return None;
    }
    let units = pending
        .wrapping_mul(if old_60fps { 1 } else { 2 })
        .wrapping_add(remainder);
    let new_pending = if want_60fps { units } else { units >> 1 };
    let new_remainder = if want_60fps { 0 } else { units & 1 };
    Some((new_pending, new_remainder))
}

/// Syncs `NATIVE_60FPS_ACTIVE` from guest `[present + 0x54]` once after boot or `load_state()`
/// (`reset_60fps_runtime_state()` clears `SCHEDULER_RATE_SYNCED`), so hooks running before the
/// first `apply_frame_policy` (`fn_step_apply`, `fn_sched_update_batch`) observe the loaded
/// save-state's true cadence instead of stale `false`.
#[inline]
unsafe fn sync_60fps_from_present(ctx: &mut Context, present: u32) {
    if valid_kiu_ptr(present) && !SCHEDULER_RATE_SYNCED.swap(true, Ordering::Relaxed) {
        let guest_60fps = unsafe { mem_read32(ctx, present.wrapping_add(0x54)) } == 1;
        NATIVE_60FPS_ACTIVE.store(guest_60fps, Ordering::Relaxed);
    }
}

/// Applies KIU's dynamic 30/60 FPS policy (Darkshade v331/v379):
/// - Real-time demo states `21, 24, 25` stay at 60 FPS (v379 stage-entry policy).
/// - Forces 30 FPS when `!native_60fps_wanted()`, Together Mode is active (host or guest
///   `OnlineManager::initialized`), or a foreground 30 FPS movie is active (host `movie_active()`
///   or guest movie owner `0x00D4_9450` outside title/menu states `3`/`4`).
/// - Defers rate transitions until `SCHEDULER_PTR` is known and no batch is in flight
///   (`[sched + 8] == 0`), so save-state loads never flip rates without converting the queue.
unsafe fn apply_frame_policy<R: KiuRegion>(ctx: &mut Context, present: u32) {
    let mut want = native_60fps_wanted();

    if want {
        let online_mgr = unsafe { mem_read32(ctx, R::ADDRS.bss(crate::KIU_ONLINE_MGR_GLOBAL)) };
        let guest_together = valid_kiu_ptr(online_mgr)
            && unsafe { mem_read8(ctx, online_mgr.wrapping_add(crate::KIU_ONLINE_MGR_INIT_OFFSET)) }
                != 0;
        if together_active() || multiplayer_active() || guest_together {
            want = false;
        }
    }

    if want {
        let world = unsafe { mem_read32(ctx, R::ADDRS.bss(KIU_WORLD_GLOBAL)) };
        let world_state = if valid_kiu_ptr(world) {
            unsafe { mem_read8(ctx, world.wrapping_add(0x12C)) }
        } else {
            255
        };
        if world_state != 3 && world_state != 4 {
            if movie_active() {
                want = false;
            } else {
                let owner = unsafe { mem_read32(ctx, KIU_MOVIE_GLOBAL) };
                if valid_kiu_ptr(owner) && unsafe { mem_read8(ctx, owner.wrapping_add(0x14)) } == 0 {
                    let decoder = unsafe { mem_read32(ctx, owner) };
                    if valid_kiu_ptr(decoder) {
                        let dec_state = unsafe { mem_read8(ctx, decoder.wrapping_add(0xEC)) };
                        if (1..=3).contains(&dec_state) {
                            want = false;
                        }
                    }
                }
            }
        }
    }

    unsafe { sync_60fps_from_present(ctx, present) };

    let cur_active = native_60fps_active();
    let sched = SCHEDULER_PTR.load(Ordering::Relaxed);
    let sched_valid = valid_kiu_ptr(sched);
    if want != cur_active && sched_valid && unsafe { mem_read32(ctx, sched.wrapping_add(8)) } == 0 {
        let pending = unsafe { mem_read32(ctx, sched.wrapping_add(4)) };
        let rem = SCHEDULER_REMAINDER.load(Ordering::Relaxed);
        let Some((new_pending, new_rem)) =
            convert_scheduler_queue(cur_active, want, pending, rem)
        else {
            return;
        };
        unsafe { mem_write32(ctx, sched.wrapping_add(4), new_pending) };
        SCHEDULER_REMAINDER.store(new_rem, Ordering::Relaxed);
        NATIVE_60FPS_ACTIVE.store(want, Ordering::Relaxed);
    }

    if valid_kiu_ptr(present) {
        let active = native_60fps_active();
        unsafe {
            mem_write32(ctx, present.wrapping_add(0x50), if active { 60 } else { 30 });
            mem_write32(ctx, present.wrapping_add(0x54), if active { 1 } else { 2 });
        }
    }
}

/// Exact port of Darkshade's `finish296` (`new3ds_60fps_v296.c`): completes a nearly-finished
/// script wait immediately preceding a white/black fade-in before `Script::ClearWorks` runs.
unsafe fn finish296<R: KiuRegion>(ctx: &mut Context, works: u32) {
    if !valid_kiu_ptr(works) {
        return;
    }
    let wait = unsafe { mem_read32(ctx, works.wrapping_add(0x28)) };
    if !valid_kiu_ptr(wait) || unsafe { mem_read32(ctx, wait) } != R::ADDRS.wait296_vtable {
        return;
    }
    let next = unsafe { mem_read32(ctx, wait.wrapping_add(8)) };
    if !valid_kiu_ptr(next) {
        return;
    }
    let fade = unsafe { mem_read32(ctx, next) };
    if !valid_kiu_ptr(fade)
        || unsafe { mem_read32(ctx, fade) } != R::ADDRS.fade296_vtable
        || unsafe { mem_read8(ctx, fade.wrapping_add(0x18)) } == 0
    {
        return;
    }
    let end = works.wrapping_add(4);
    let mut node = unsafe { mem_read32(ctx, works.wrapping_add(8)) };
    let mut found = end;
    let waitkey = R::ADDRS.bss(KIU_WAITKEY296);
    for _ in 0..64 {
        if !valid_kiu_ptr(node) || unsafe { mem_read8(ctx, node.wrapping_add(0x10)) } == 0 {
            break;
        }
        if unsafe { mem_read32(ctx, node.wrapping_add(0x14)) } < waitkey {
            node = unsafe { mem_read32(ctx, node.wrapping_add(0x0C)) };
        } else {
            found = node;
            node = unsafe { mem_read32(ctx, node.wrapping_add(8)) };
        }
    }
    if found == end || unsafe { mem_read32(ctx, found.wrapping_add(0x14)) } != waitkey {
        return;
    }
    let work = unsafe { mem_read32(ctx, found) };
    if work < 4 || !valid_kiu_ptr(work - 4) {
        return;
    }
    let left = unsafe { read_f32(ctx, (work - 4).wrapping_add(0x24)) };
    if !(left <= 2.0_f32) {
        return;
    }
    let kind = unsafe { mem_read8(ctx, fade.wrapping_add(0x10)) };
    if kind > 1 {
        return;
    }
    let frames = unsafe { read_f32(ctx, fade.wrapping_add(0x14)) };
    let manager = unsafe { mem_read32(ctx, R::ADDRS.bss(KIU_FADES296)) };
    if !valid_kiu_ptr(manager) || !(frames > 0.0_f32) {
        return;
    }
    let screen = unsafe { mem_read8(ctx, fade.wrapping_add(0x12)) } as u32;
    let index = unsafe { mem_read8(ctx, fade.wrapping_add(0x11)) } as u32;
    if screen > 1 || index > 3 {
        return;
    }
    let fader = unsafe { mem_read32(ctx, manager.wrapping_add(0xB8 + 4 * screen)) };
    if !valid_kiu_ptr(fader) {
        return;
    }
    let slot = fader.wrapping_add(0x48 * index + 4);
    unsafe {
        mem_write32(ctx, slot.wrapping_add(0x1C), if kind != 0 { 0 } else { 0xFFFF_FF00 });
        mem_write32(ctx, slot.wrapping_add(0x4C), (-1.0_f32 / frames).to_bits());
        mem_write32(ctx, slot.wrapping_add(0x3C), 0);
    }
}

/// Exact port of Darkshade's `sound_doppler_v348.s` + native Doppler leaf (`0x008F_FB4C`).
fn compute_doppler_pitch(
    speed: f32,
    distance: f32,
    rel: [f32; 3],
    src_vel: [f32; 3],
    ear_vel: [f32; 3],
    factor: u8,
    frame_units: f32,
) -> f32 {
    if speed == 0.0_f32 {
        return 1.0_f32;
    }
    let k = if frame_units > 0.0_f32 {
        0.0625_f32 / frame_units
    } else {
        0.03125_f32
    };
    let scale = (factor as f32) * k;
    let (s3_proj, s4_proj) = if distance > 0.0_f32 {
        let inv = 1.0_f32 / distance;
        let nx = rel[0] * inv;
        let ny = rel[1] * inv;
        let nz = rel[2] * inv;
        let dot_src = (nx * src_vel[0] + ny * src_vel[1]) + nz * src_vel[2];
        let dot_ear = (nx * ear_vel[0] + ny * ear_vel[1]) + nz * ear_vel[2];
        (-dot_src, -dot_ear)
    } else {
        let src_sq = (src_vel[0] * src_vel[0] + src_vel[1] * src_vel[1]) + src_vel[2] * src_vel[2];
        let ear_sq = (ear_vel[0] * ear_vel[0] + ear_vel[1] * ear_vel[1]) + ear_vel[2] * ear_vel[2];
        (-src_sq.sqrt(), ear_sq.sqrt())
    };
    let ear_term = s4_proj * scale;
    let src_term = s3_proj * scale;
    if ear_term > speed {
        0.0_f32
    } else if src_term >= speed {
        f32::from_bits(0x477F_FF00) // 65535.0
    } else {
        (speed - ear_term) / (speed - src_term)
    }
}

/// Exact port of Darkshade's `boundary360` (`weapon_cadence_v360.c`).
fn boundary360(bits: u32, strict: bool, idle: bool, is_60fps: bool) -> u32 {
    let v = f32::from_bits(bits);
    if !is_60fps || !(v > 0.0_f32) || bits >= 0x7F80_0000 {
        return bits;
    }
    let target = v;
    let mut elapsed = 0.0_f32;
    let step = (1.0_f32 / 30.0_f32) * if idle { 3.0_f32 } else { 1.0_f32 };
    let mut ticks: u32 = 0;
    loop {
        elapsed += step;
        ticks += 1;
        let cont = if strict { elapsed <= target } else { elapsed < target };
        if !(cont && ticks < 3600) {
            break;
        }
    }
    if ticks == 3600 {
        return bits;
    }
    ((ticks as f32) * step - 0.000_001_f32).to_bits()
}

/// Exact port of Darkshade's `cadence355` (`animation_timing_v355.c`).
fn cadence355(bits: u32) -> u32 {
    let mut left = f32::from_bits(bits);
    let mut ticks: u32 = 0;
    loop {
        left -= 1.0_f32 / 30.0_f32;
        ticks += 1;
        if !(left >= 0.0_f32 && ticks < 3600) {
            break;
        }
    }
    if left >= 0.0_f32 {
        return bits;
    }
    ((ticks as f32) * (1.0_f32 / 30.0_f32)).to_bits()
}

/// Exact port of Darkshade's `enemy_reset355` (`animation_timing_v355.s`): quantizes the
/// randomized enemy attack interval to the original 30 Hz expiry cadence and carries finite
/// negative overshoot from `[actor + 0x104]` without letting the timer go negative.
fn enemy_reset_cadence355(s0_bits: u32, overshoot_bits: u32) -> u32 {
    if s0_bits >= 0x7F80_0000 || !(f32::from_bits(s0_bits) > 0.0_f32) {
        return s0_bits;
    }
    let mut s0 = f32::from_bits(cadence355(s0_bits));
    if (overshoot_bits & 0x8000_0000) != 0 && overshoot_bits < 0xFF80_0000 {
        let s2 = f32::from_bits(overshoot_bits);
        if s2 < 0.0_f32 {
            s0 += s2;
            if s0 < 0.0_f32 {
                s0 = 0.0_f32;
            }
        }
    }
    s0.to_bits()
}

// --- Group A: Core 60 FPS Timing & Dynamic Switcher (8 hooks) ---

// `fn_sched_init` (`0x0048_A794` USA / `0x0048_A82C` EUR)
def_override!(fn override_0048a794<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let sched_in = (*aot_ctx).ctx.r[0];
        if valid_kiu_ptr(sched_in) {
            SCHEDULER_PTR.store(sched_in, Ordering::Relaxed);
        }
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_sched_init);
        if completed {
            let sched_out = (*aot_ctx).ctx.r[0];
            if valid_kiu_ptr(sched_out) {
                SCHEDULER_PTR.store(sched_out, Ordering::Relaxed);
            }
            SCHEDULER_REMAINDER.store(0, Ordering::Relaxed);
            NATIVE_60FPS_ACTIVE.store(false, Ordering::Relaxed);
        }
    }
});

// `fn_present_vsync` (`0x0091_038C` USA / `0x0091_0524` EUR / `0x0091_0204` JPN)
def_override!(fn override_0091038c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let present = (*aot_ctx).ctx.r[0];
        apply_frame_policy::<R>(&mut (*aot_ctx).ctx, present);
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_present_vsync);
    }
});

// `fn_present_parity` (mid-fn: `0x0091_041C` USA / `0x0091_05B4` EUR)
def_override!(fn override_0091041c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if native_60fps_active() {
            let orig_r2 = (*aot_ctx).ctx.r[2];
            (*aot_ctx).ctx.r[2] = 0;
            let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_present_parity);
            if !completed && (*aot_ctx).ctx.r[15] == R::ADDRS.fn_present_parity {
                (*aot_ctx).ctx.r[2] = orig_r2;
            }
            return;
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_present_parity);
    }
});

// `fn_present_alt` (`0x0091_669C` USA / `0x0091_6834` EUR / `0x0091_6514` JPN)
def_override!(fn override_0091669c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let present = (*aot_ctx).ctx.r[0];
        apply_frame_policy::<R>(&mut (*aot_ctx).ctx, present);
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_present_alt);
    }
});

/// Advances Continue's 2-console-frame checkpoint open window once per game step.
/// At Native 60 FPS (`step = 1.0`), keeps `fn_event_dispatch` open through the second half-step
/// (`2 -> 1 -> 0`) so checkpoint boss spawns (e.g. Ch. 25 Hades) run just like stock 30 FPS.
#[inline]
unsafe fn step_checkpoint_open_window(ctx: &mut Context, sixty_fps: bool) {
    let prev = CHECKPOINT_OPEN_STEPS.load(Ordering::Relaxed);
    let next = if sixty_fps { prev.saturating_sub(1) } else { 0 };
    if next != prev {
        CHECKPOINT_OPEN_STEPS.store(next, Ordering::Relaxed);
    }
    if next == 0 && CHECKPOINT_RESTORE_PENDING.swap(false, Ordering::Relaxed) {
        let mgr = CHECKPOINT_MGR_PTR.load(Ordering::Relaxed);
        if valid_kiu_ptr(mgr) && mem_read8(ctx, mgr.wrapping_add(CHECKPOINT_SUPPRESS_OFF)) == 0 {
            mem_write8(ctx, mgr.wrapping_add(CHECKPOINT_SUPPRESS_OFF), 1);
        }
    }
}

// `fn_step_apply` (`0x0060_7A4C` USA / `0x0060_7B98` EUR)
def_override!(fn override_00607a4c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let present = mem_read32(ctx, R::ADDRS.bss(KIU_PRESENT_GLOBAL));
        sync_60fps_from_present(ctx, present);
        let sixty = native_60fps_active();
        step_checkpoint_open_window(ctx, sixty);
        let clock = ctx.r[0];
        if valid_kiu_ptr(clock) {
            let step: f32 = if sixty { 1.0 } else { 2.0 };
            mem_write32(ctx, clock.wrapping_add(32), step.to_bits());
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_step_apply);
    }
});

// `fn_checkpoint_set` (mid-function, non-loop, idempotent: `strb r0, [r5, #0xAC4]`
// at `0x006E_28CC` USA / `0x006E_2A18` EUR / `0x006E_27CC` JPN).
// Continue sets the checkpoint suppression flag after the first script dispatch. At stock 30 FPS
// that first dispatch already spanned 2 console frames; at Native 60 FPS (1 console frame/step)
// we keep `fn_event_dispatch` open for the remaining half-step so Ch. 25 Hades still spawns.
def_override!(fn override_006e28cc<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if native_60fps_active() {
            let mgr = (*aot_ctx).ctx.r[5];
            if valid_kiu_ptr(mgr) {
                CHECKPOINT_MGR_PTR.store(mgr, Ordering::Relaxed);
                CHECKPOINT_OPEN_STEPS.store(2, Ordering::Relaxed);
                CHECKPOINT_RESTORE_PENDING.store(false, Ordering::Relaxed);
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_checkpoint_set);
    }
});

// `fn_event_dispatch` (clean function entry: `0x0075_6D70` USA / `0x0075_6F08` EUR / `0x0075_6BE8` JPN).
// While `CHECKPOINT_OPEN_STEPS > 0` under Native 60 FPS, temporarily hides `[mgr + 0xAC4]` from
// this dispatcher's loop (leaving the stored flag intact for all other callers after return).
def_override!(fn override_00756d70<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if native_60fps_active() && CHECKPOINT_OPEN_STEPS.load(Ordering::Relaxed) > 0 {
            let mgr = CHECKPOINT_MGR_PTR.load(Ordering::Relaxed);
            if valid_kiu_ptr(mgr) {
                let flag_addr = mgr.wrapping_add(CHECKPOINT_SUPPRESS_OFF);
                let saved = mem_read8(&mut (*aot_ctx).ctx, flag_addr);
                if saved != 0 {
                    mem_write8(&mut (*aot_ctx).ctx, flag_addr, 0);
                    CHECKPOINT_RESTORE_PENDING.store(true, Ordering::Relaxed);
                    let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_event_dispatch);
                    if completed && CHECKPOINT_RESTORE_PENDING.swap(false, Ordering::Relaxed) {
                        if mem_read8(&mut (*aot_ctx).ctx, flag_addr) == 0 {
                            mem_write8(&mut (*aot_ctx).ctx, flag_addr, saved);
                        }
                    }
                    return;
                }
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_event_dispatch);
    }
});

// `fn_sched_update_batch` (`0x0082_8E34` USA / `0x0082_8FCC` EUR)
def_override!(fn override_00828e34<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let sched = (*aot_ctx).ctx.r[0];
        let arg1 = (*aot_ctx).ctx.r[1];
        if valid_kiu_ptr(sched) {
            SCHEDULER_PTR.store(sched, Ordering::Relaxed);
        }
        let present = mem_read32(&mut (*aot_ctx).ctx, R::ADDRS.bss(KIU_PRESENT_GLOBAL));
        sync_60fps_from_present(&mut (*aot_ctx).ctx, present);
        let mut orig_pending: Option<u32> = None;
        if arg1 == 0 && native_60fps_active() && valid_kiu_ptr(sched) {
            let ctx = &mut (*aot_ctx).ctx;
            if valid_kiu_ptr(present) {
                let vblanks = mem_read32(ctx, present.wrapping_add(0xB0));
                let extra = vblanks.wrapping_sub(vblanks >> 1);
                let pending = mem_read32(ctx, sched.wrapping_add(4));
                orig_pending = Some(pending);
                mem_write32(ctx, sched.wrapping_add(4), pending.wrapping_add(extra));
            }
        }
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_sched_update_batch);
        if !completed && (*aot_ctx).ctx.r[15] == R::ADDRS.fn_sched_update_batch {
            if let Some(pending) = orig_pending {
                mem_write32(&mut (*aot_ctx).ctx, sched.wrapping_add(4), pending);
            }
            return;
        }
        if completed && (*aot_ctx).ctx.r[0] == 0 {
            let ctx = &mut (*aot_ctx).ctx;
            let present = mem_read32(ctx, R::ADDRS.bss(KIU_PRESENT_GLOBAL));
            apply_frame_policy::<R>(ctx, present);
        }
    }
});

// `fn_lip_check` (mid-function, non-loop, idempotent: `0x0057_A98C` USA / `0x0057_AA5C` EUR)
def_override!(fn override_0057a98c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if native_60fps_active() {
            (*aot_ctx).ctx.r[0] = 0;
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_lip_check);
    }
});

// `fn_script_clear_works` (`0x0048_C578` USA / `0x0048_C610` EUR)
def_override!(fn override_0048c578<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if native_60fps_active() {
            let works = (*aot_ctx).ctx.r[0];
            finish296::<R>(&mut (*aot_ctx).ctx, works);
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_script_clear_works);
    }
});

// --- Group B: Audio (Doppler), Weapon Cadence, Enemy Reset, Ground & Net Items (10 hooks) ---

// `fn_sound_doppler` (`0x008F_FB4C` USA / `0x008F_FCE4` EUR)
def_override!(fn override_008ffb4c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let frame_units = read_f32(&mut (*aot_ctx).ctx, KIU_FRAME_UNITS_GLOBAL);
        if !(frame_units > 0.0_f32) || frame_units == 2.0_f32 {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_sound_doppler);
            return;
        }
        let ctx = &mut (*aot_ctx).ctx;
        let manager = ctx.r[0];
        let ear = ctx.r[1];
        let actor = ctx.r[2];
        let relative = ctx.r[3];
        let sp = ctx.r[13];
        if !valid_kiu_ptr(manager)
            || !valid_kiu_ptr(ear)
            || !valid_kiu_ptr(actor)
            || !valid_kiu_ptr(relative)
            || !valid_kiu_ptr(sp)
        {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_sound_doppler);
            return;
        }
        let out_ptr = mem_read32(ctx, sp);
        if !valid_kiu_ptr(out_ptr) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_sound_doppler);
            return;
        }
        let speed = read_f32(ctx, manager.wrapping_add(0x24));
        let rel = [
            read_f32(ctx, relative),
            read_f32(ctx, relative.wrapping_add(4)),
            read_f32(ctx, relative.wrapping_add(8)),
        ];
        let src_vel = [
            read_f32(ctx, actor.wrapping_add(0x0C)),
            read_f32(ctx, actor.wrapping_add(0x10)),
            read_f32(ctx, actor.wrapping_add(0x14)),
        ];
        let ear_vel = [
            read_f32(ctx, ear.wrapping_add(0x3C)),
            read_f32(ctx, ear.wrapping_add(0x40)),
            read_f32(ctx, ear.wrapping_add(0x44)),
        ];
        let factor = mem_read8(ctx, actor.wrapping_add(0x29));
        let distance = vfp_s(ctx, 0);
        let pitch = compute_doppler_pitch(speed, distance, rel, src_vel, ear_vel, factor, frame_units);
        mem_write32(ctx, out_ptr, pitch.to_bits());
        return_to_lr(ctx);
    }
});

// `fn_sound_listener_limit` (mid-fn right after `vldr s0, [r3, #0x220]`: `0x0092_9C38` USA / `0x0092_9DD0` EUR)
def_override!(fn override_00929c38<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let mut orig_s0: Option<u32> = None;
        {
            let ctx = &mut (*aot_ctx).ctx;
            let frame_bits = mem_read32(ctx, KIU_FRAME_UNITS_GLOBAL);
            let frame_f = f32::from_bits(frame_bits);
            if frame_bits < 0x7F80_0000 && frame_f > 0.0_f32 && frame_bits != 0x4000_0000 {
                let s0_bits = vfp_u32(ctx, 0);
                orig_s0 = Some(s0_bits);
                let scaled = f32::from_bits(s0_bits) * (frame_f * 0.5_f32);
                vfp_set_s(ctx, 0, scaled);
            }
        }
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_sound_listener_limit);
        if !completed && (*aot_ctx).ctx.r[15] == R::ADDRS.fn_sound_listener_limit {
            if let Some(s0_bits) = orig_s0 {
                vfp_set_u32(&mut (*aot_ctx).ctx, 0, s0_bits);
            }
        }
    }
});

// `fn_weapon_reload_cmp` (mid-fn, non-loop: `0x004D_46B4` USA / `0x004D_474C` EUR)
def_override!(fn override_004d46b4<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let mut orig_s0: Option<u32> = None;
        if native_60fps_active() {
            let ctx = &mut (*aot_ctx).ctx;
            let r4 = ctx.r[4];
            if valid_kiu_ptr(r4) {
                let p34 = mem_read32(ctx, r4.wrapping_add(0x34));
                if valid_kiu_ptr(p34) {
                    let idle = (mem_read32(ctx, p34.wrapping_add(0x94)) & 1) == 0;
                    let s0_bits = vfp_u32(ctx, 0);
                    orig_s0 = Some(s0_bits);
                    vfp_set_u32(ctx, 0, boundary360(s0_bits, true, idle, true));
                }
            }
        }
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_weapon_reload_cmp);
        if !completed && (*aot_ctx).ctx.r[15] == R::ADDRS.fn_weapon_reload_cmp {
            if let Some(s0_bits) = orig_s0 {
                vfp_set_u32(&mut (*aot_ctx).ctx, 0, s0_bits);
            }
        }
    }
});

// `fn_weapon_interval_cmp` (mid-fn, non-loop: `0x004D_4B04` USA / `0x004D_4B9C` EUR)
def_override!(fn override_004d4b04<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let mut orig_s0: Option<u32> = None;
        if native_60fps_active() {
            let ctx = &mut (*aot_ctx).ctx;
            let s0_bits = vfp_u32(ctx, 0);
            orig_s0 = Some(s0_bits);
            vfp_set_u32(ctx, 0, boundary360(s0_bits, false, false, true));
        }
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_weapon_interval_cmp);
        if !completed && (*aot_ctx).ctx.r[15] == R::ADDRS.fn_weapon_interval_cmp {
            if let Some(s0_bits) = orig_s0 {
                vfp_set_u32(&mut (*aot_ctx).ctx, 0, s0_bits);
            }
        }
    }
});

// `fn_enemy_rand_interval` (`0x0061_FFFC` USA / `0x0062_0148` EUR)
def_override!(fn override_0061fffc<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let caller_lr = (*aot_ctx).ctx.r[14];
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_enemy_rand_interval);
        if completed && caller_lr == R::ADDRS.enemy_reset_lr && native_60fps_active() {
            let ctx = &mut (*aot_ctx).ctx;
            let actor = ctx.r[4];
            if valid_kiu_ptr(actor) {
                let s0_bits = vfp_u32(ctx, 0);
                let overshoot_bits = mem_read32(ctx, actor.wrapping_add(0x104));
                vfp_set_u32(ctx, 0, enemy_reset_cadence355(s0_bits, overshoot_bits));
            }
        }
    }
});

// `fn_daybreak_locate` (`0x003E_5CD4` USA / `0x003E_5D6C` EUR / `0x003E_5BCC` JPN, `daybreak_only587.c`)
def_override!(fn override_003e5cd4<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let locate = (*aot_ctx).ctx.r[0];
        let frame = (*aot_ctx).ctx.r[3];
        if !valid_kiu_ptr(locate) || !valid_kiu_ptr(frame) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_locate);
            return;
        }
        let actor = mem_read32(&mut (*aot_ctx).ctx, locate.wrapping_add(0x30));
        if !is_daybreak_actor(&mut (*aot_ctx).ctx, actor) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_locate);
            return;
        }
        let dt_addr = frame.wrapping_add(12);
        let units_addr = frame.wrapping_add(24);
        let dt_bits = mem_read32(&mut (*aot_ctx).ctx, dt_addr);
        let dt = f32::from_bits(dt_bits);
        let frame_units_bits = mem_read32(&mut (*aot_ctx).ctx, KIU_FRAME_UNITS_GLOBAL);
        if !native_60fps_active() || frame_units_bits != 0x3F80_0000 || !(dt > 0.0_f32 && dt < 1.0_f32) {
            forget_daybreak_carry(locate);
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_locate);
            return;
        }
        let action = DAYBREAK_CARRY
            .lock()
            .map(|mut table| table.locate_step(locate, actor, dt))
            .unwrap_or(DaybreakLocateAction::PassThrough);
        match action {
            DaybreakLocateAction::PassThrough => {
                let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_locate);
            }
            DaybreakLocateAction::SkipFirstHalf => {
                (*aot_ctx).ctx.r[0] = 0;
                return_to_lr(&mut (*aot_ctx).ctx);
            }
            DaybreakLocateAction::RunAccumulated { idx, elapsed, prev_slot } => {
                let old_units_bits = mem_read32(&mut (*aot_ctx).ctx, units_addr);
                let old_units = f32::from_bits(old_units_bits);
                mem_write32(&mut (*aot_ctx).ctx, dt_addr, elapsed.to_bits());
                mem_write32(&mut (*aot_ctx).ctx, units_addr, (old_units * (elapsed / dt)).to_bits());
                let completed = call_original_with_budget(
                    aot_ctx,
                    orig_body,
                    R::ADDRS.fn_daybreak_locate,
                    200_000,
                );
                mem_write32(&mut (*aot_ctx).ctx, units_addr, old_units_bits);
                if !completed && (*aot_ctx).ctx.r[15] == R::ADDRS.fn_daybreak_locate {
                    mem_write32(&mut (*aot_ctx).ctx, dt_addr, dt_bits);
                    restore_daybreak_slot(idx, prev_slot);
                } else if completed {
                    let scaled_elapsed = read_f32(&mut (*aot_ctx).ctx, dt_addr);
                    mem_write32(
                        &mut (*aot_ctx).ctx,
                        dt_addr,
                        (scaled_elapsed * (dt / elapsed)).to_bits(),
                    );
                    if let Ok(mut table) = DAYBREAK_CARRY.lock() {
                        table.update_locate_scaled(idx, locate, actor, scaled_elapsed);
                    }
                } else {
                    mem_write32(&mut (*aot_ctx).ctx, dt_addr, dt_bits);
                }
            }
        }
    }
});

// `fn_daybreak_controller` (`0x007E_21F4` USA / `0x007E_238C` EUR / `0x007E_206C` JPN, `daybreak_only587.c`)
def_override!(fn override_007e21f4<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if !native_60fps_active()
            || mem_read32(&mut (*aot_ctx).ctx, KIU_FRAME_UNITS_GLOBAL) != 0x3F80_0000
        {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_controller);
            return;
        }
        let proc_ptr = (*aot_ctx).ctx.r[0];
        let frame = (*aot_ctx).ctx.r[3];
        if !valid_kiu_ptr(proc_ptr) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_controller);
            return;
        }
        let locate = mem_read32(&mut (*aot_ctx).ctx, proc_ptr.wrapping_add(12));
        if !valid_kiu_ptr(locate) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_controller);
            return;
        }
        let actor = mem_read32(&mut (*aot_ctx).ctx, locate.wrapping_add(0x30));
        if !is_daybreak_actor(&mut (*aot_ctx).ctx, actor) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_controller);
            return;
        }
        let action = DAYBREAK_CARRY
            .lock()
            .map(|mut table| table.controller_step(locate, actor))
            .unwrap_or(DaybreakControllerAction::PassThrough);
        match action {
            DaybreakControllerAction::PassThrough => {
                let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_controller);
            }
            DaybreakControllerAction::SkipFirstHalf => {
                (*aot_ctx).ctx.r[0] = 0;
                return_to_lr(&mut (*aot_ctx).ctx);
            }
            DaybreakControllerAction::RunAccumulated { idx, elapsed, prev_slot } => {
                if !valid_kiu_ptr(frame) {
                    let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_controller);
                    return;
                }
                let dt_addr = frame.wrapping_add(12);
                let units_addr = frame.wrapping_add(24);
                let dt_bits = mem_read32(&mut (*aot_ctx).ctx, dt_addr);
                let old_units_bits = mem_read32(&mut (*aot_ctx).ctx, units_addr);
                let dt = f32::from_bits(dt_bits);
                let old_units = f32::from_bits(old_units_bits);
                if !(dt > 0.0_f32 && dt < 1.0_f32 && elapsed > 0.0_f32 && elapsed < 2.0_f32) {
                    let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_controller);
                    return;
                }
                mem_write32(&mut (*aot_ctx).ctx, dt_addr, elapsed.to_bits());
                mem_write32(&mut (*aot_ctx).ctx, units_addr, (old_units * (elapsed / dt)).to_bits());
                let completed = call_original_with_budget(
                    aot_ctx,
                    orig_body,
                    R::ADDRS.fn_daybreak_controller,
                    200_000,
                );
                mem_write32(&mut (*aot_ctx).ctx, dt_addr, dt_bits);
                mem_write32(&mut (*aot_ctx).ctx, units_addr, old_units_bits);
                if !completed && (*aot_ctx).ctx.r[15] == R::ADDRS.fn_daybreak_controller {
                    restore_daybreak_slot(idx, prev_slot);
                }
            }
        }
    }
});

unsafe fn daybreak_contact_for_proc(ctx: &mut Context, proc_ptr: u32) -> (DaybreakContactState, u32, u32) {
    if !native_60fps_active() || unsafe { mem_read32(ctx, KIU_FRAME_UNITS_GLOBAL) } != 0x3F80_0000 {
        return (DaybreakContactState::PassThrough, 0, 0);
    }
    if !valid_kiu_ptr(proc_ptr) {
        return (DaybreakContactState::PassThrough, 0, 0);
    }
    let locate = unsafe { mem_read32(ctx, proc_ptr.wrapping_add(12)) };
    if !valid_kiu_ptr(locate) {
        return (DaybreakContactState::PassThrough, 0, 0);
    }
    let actor = unsafe { mem_read32(ctx, locate.wrapping_add(0x30)) };
    if !unsafe { is_daybreak_actor(ctx, actor) } {
        return (DaybreakContactState::PassThrough, 0, 0);
    }
    let state = DAYBREAK_CARRY
        .lock()
        .map(|table| table.contact(locate, actor))
        .unwrap_or(DaybreakContactState::PassThrough);
    (state, locate, actor)
}

// `fn_daybreak_floor` (`0x007F_CB88` USA / `0x007F_CD20` EUR / `0x007F_CA00` JPN, `daybreak_only587.c`)
def_override!(fn override_007fcb88<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let proc_ptr = (*aot_ctx).ctx.r[0];
        let (state, locate, actor) = daybreak_contact_for_proc(&mut (*aot_ctx).ctx, proc_ptr);
        match state {
            DaybreakContactState::Skip => {
                return_to_lr(&mut (*aot_ctx).ctx);
            }
            DaybreakContactState::PassThrough => {
                let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_floor);
            }
            DaybreakContactState::Ready(idx) => {
                let ctx = &mut (*aot_ctx).ctx;
                let flags = mem_read16(ctx, proc_ptr.wrapping_add(0x1C));
                let loc_flags = mem_read32(ctx, locate.wrapping_add(0x13C));
                if (flags & 0x80) == 0 || (loc_flags & 1) == 0 || (flags & 0x40) != 0 {
                    let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_floor);
                    return;
                }
                let pose = [
                    mem_read32(ctx, actor.wrapping_add(0x64)),
                    mem_read32(ctx, actor.wrapping_add(0x68)),
                    mem_read32(ctx, actor.wrapping_add(0x6C)),
                    mem_read32(ctx, actor.wrapping_add(0x70)),
                ];
                let normal = [
                    mem_read32(ctx, locate.wrapping_add(0xD8)),
                    mem_read32(ctx, locate.wrapping_add(0xDC)),
                    mem_read32(ctx, locate.wrapping_add(0xE0)),
                ];
                let matched = DAYBREAK_CARRY
                    .lock()
                    .map(|table| table.floor_pose_matches(idx, locate, actor, pose, normal))
                    .unwrap_or(false);
                if matched {
                    mem_write16(ctx, proc_ptr.wrapping_add(0x1C), flags | 0x40);
                    return_to_lr(ctx);
                    return;
                }
                let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_floor);
                if completed {
                    let ctx = &mut (*aot_ctx).ctx;
                    let new_pose = [
                        mem_read32(ctx, actor.wrapping_add(0x64)),
                        mem_read32(ctx, actor.wrapping_add(0x68)),
                        mem_read32(ctx, actor.wrapping_add(0x6C)),
                        mem_read32(ctx, actor.wrapping_add(0x70)),
                    ];
                    let new_normal = [
                        mem_read32(ctx, locate.wrapping_add(0xD8)),
                        mem_read32(ctx, locate.wrapping_add(0xDC)),
                        mem_read32(ctx, locate.wrapping_add(0xE0)),
                    ];
                    if let Ok(mut table) = DAYBREAK_CARRY.lock() {
                        table.store_floor_pose(idx, locate, actor, new_pose, new_normal);
                    }
                }
            }
        }
    }
});

// `fn_daybreak_sound` (`0x007F_DC00` USA / `0x007F_DD98` EUR / `0x007F_DA78` JPN, `daybreak_only587.c`,
// AAPCS-VFP: `r0 = proc`, `s0 = units`)
def_override!(fn override_007fdc00<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let proc_ptr = (*aot_ctx).ctx.r[0];
        let (state, _, _) = daybreak_contact_for_proc(&mut (*aot_ctx).ctx, proc_ptr);
        match state {
            DaybreakContactState::Skip => {
                return_to_lr(&mut (*aot_ctx).ctx);
            }
            DaybreakContactState::PassThrough => {
                let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_sound);
            }
            DaybreakContactState::Ready(_) => {
                let orig_s0 = vfp_u32(&(*aot_ctx).ctx, 0);
                vfp_set_s(&mut (*aot_ctx).ctx, 0, f32::from_bits(orig_s0) * 2.0_f32);
                let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_daybreak_sound);
                if !completed && (*aot_ctx).ctx.r[15] == R::ADDRS.fn_daybreak_sound {
                    vfp_set_u32(&mut (*aot_ctx).ctx, 0, orig_s0);
                }
            }
        }
    }
});

// `fn_item_destroy` (`0x007F_F96C` USA / `0x007F_FB04` EUR / `0x007F_F7E4` JPN, `daybreak_only587.c::destroy587`)
def_override!(fn override_007ff96c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let proc_ptr = (*aot_ctx).ctx.r[0];
        if valid_kiu_ptr(proc_ptr) {
            let locate = mem_read32(&mut (*aot_ctx).ctx, proc_ptr.wrapping_add(12));
            if valid_kiu_ptr(locate) {
                let actor = mem_read32(&mut (*aot_ctx).ctx, locate.wrapping_add(0x30));
                if is_daybreak_actor(&mut (*aot_ctx).ctx, actor) {
                    forget_daybreak_carry(locate);
                }
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_item_destroy);
    }
});

// `fn_held_fire_audio` (mid-fn non-loop: `0x0050_38C0` USA / `0x0050_3990` EUR / `0x0050_37B8` JPN,
// `held_fire_audio_v418.s`). Save `r4` before `call_original` because the branch runs straight
// into the function epilogue (`pop {r4-fp, pc}`).
def_override!(fn override_005038c0<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let r4 = (*aot_ctx).ctx.r[4];
        let desired_bc = if valid_kiu_ptr(r4) {
            let ctx = &mut (*aot_ctx).ctx;
            let frame_bits = mem_read32(ctx, KIU_FRAME_UNITS_GLOBAL);
            let cur_bits = mem_read32(ctx, r4.wrapping_add(0xBC));
            held_fire_counter_next_bits(cur_bits, frame_bits)
        } else {
            None
        };
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_held_fire_audio);
        if completed {
            if let Some(next_bits) = desired_bc {
                mem_write32(&mut (*aot_ctx).ctx, r4.wrapping_add(0xBC), next_bits);
            }
        }
    }
});

unsafe fn scale_sound_velocity_limit(
    aot_ctx: *mut AotExecContext,
    orig_body: *const u8,
    site_pc: u32,
    vfp_reg: usize,
) {
    unsafe {
        let mut orig_bits: Option<u32> = None;
        {
            let ctx = &mut (*aot_ctx).ctx;
            let frame_bits = mem_read32(ctx, KIU_FRAME_UNITS_GLOBAL);
            let cur_bits = vfp_u32(ctx, vfp_reg);
            if let Some(scaled) = sound_velocity_limit_scaled(cur_bits, frame_bits) {
                orig_bits = Some(cur_bits);
                vfp_set_s(ctx, vfp_reg, scaled);
            }
        }
        let completed = call_original(aot_ctx, orig_body, site_pc);
        if !completed && (*aot_ctx).ctx.r[15] == site_pc {
            if let Some(cur_bits) = orig_bits {
                vfp_set_u32(&mut (*aot_ctx).ctx, vfp_reg, cur_bits);
            }
        }
    }
}

// `fn_sound_source_limit_a` (mid-fn non-loop right after `vldr s17, [r0, #0x220]`:
// `0x0092_8A90` USA / `0x0092_8C28` EUR / `0x0092_8908` JPN, `source_velocity_v428.s`)
def_override!(fn override_00928a90<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        scale_sound_velocity_limit(aot_ctx, orig_body, R::ADDRS.fn_sound_source_limit_a, 17);
    }
});

// `fn_sound_source_limit_b` (mid-fn non-loop right after `vldr s16, [r0, #0x220]`:
// `0x0092_8D14` USA / `0x0092_8EAC` EUR / `0x0092_8B8C` JPN, `source_velocity_v428.s`)
def_override!(fn override_00928d14<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        scale_sound_velocity_limit(aot_ctx, orig_body, R::ADDRS.fn_sound_source_limit_b, 16);
    }
});

/// Whether `locate` is the `LocateProc` of a bullet (character kind 7) in a native 60 FPS step.
/// Daybreak pieces are items (kind 5), which step at 30 Hz already.
unsafe fn is_60fps_bullet_locate<R: KiuRegion>(ctx: &mut Context, locate: u32) -> bool {
    if !native_60fps_active()
        || unsafe { mem_read32(ctx, KIU_FRAME_UNITS_GLOBAL) } != 0x3F80_0000
        || !valid_kiu_ptr_range(locate, 0x14C)
    {
        return false;
    }
    let actor = unsafe { mem_read32(ctx, locate.wrapping_add(0x30)) };
    if !valid_kiu_ptr_range(actor, 0x1E8)
        || (R::ADDRS.actor_type_vtable != 0
            && unsafe { mem_read32(ctx, actor) } != R::ADDRS.actor_type_vtable)
    {
        return false;
    }
    let character = unsafe { mem_read32(ctx, actor.wrapping_add(0x1E4)) };
    valid_kiu_ptr_range(character, 0x30)
        && unsafe { mem_read32(ctx, character.wrapping_add(0x1C)) } == actor
        && unsafe { mem_read8(ctx, character.wrapping_add(0x2C)) } == 7
}

/// Runs the original from `site_pc` with `s4` replaced, putting it back if the original was
/// preempted before its first instruction and will come through here again.
unsafe fn call_original_with_s4(
    aot_ctx: *mut AotExecContext,
    orig_body: *const u8,
    site_pc: u32,
    s4: Option<f32>,
) {
    unsafe {
        let orig_bits = vfp_u32(&(*aot_ctx).ctx, 4);
        if let Some(value) = s4 {
            vfp_set_s(&mut (*aot_ctx).ctx, 4, value);
        }
        let completed = call_original(aot_ctx, orig_body, site_pc);
        if s4.is_some() && !completed && (*aot_ctx).ctx.r[15] == site_pc {
            vfp_set_u32(&mut (*aot_ctx).ctx, 4, orig_bits);
        }
    }
}

// `LocateProc::Integrate` (`0x0040_5B88` USA / `0x0040_5C20` EUR / `0x0040_5A80` JPN), run as it is.
// A hook owns all the code reachable from its address that no earlier hook has claimed, and runs
// through its own address without stopping. `fn_locate_grounded_gravity` is inside a loop, so on
// its own it would own the code leading up to it and never be called. This hook, listed first,
// claims the loop, and each pass then crosses into the gravity hook.
def_override!(fn override_00405b88<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe { call_original(aot_ctx, orig_body, R::ADDRS.fn_locate_integrate); }
});

// `fn_locate_grounded_gravity` (mid-fn in `LocateProc::Integrate`, at `vadd.f32 s0, s0, s4`:
// `0x0040_6608` USA / `0x0040_66A0` EUR / `0x0040_6500` JPN). `r4` = locate, `s0` = vy*dt,
// `s1`, `s2` = vz*dt, vx*dt, `s4` = -0.5*g*dt^2, `s19` = radius, `s20` = radius + 0.01. It sits in
// the sub-step loop, which a 60 FPS step goes through once.
def_override!(fn override_00406608<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let locate = ctx.r[4];
        // on the floor at the end of the last step
        let grounded = is_60fps_bullet_locate::<R>(ctx, locate)
            && mem_read32(ctx, locate.wrapping_add(0x144)) & 1 != 0;
        let drop = if grounded {
            // swept as a ray (1) or a sphere (2), a hit is pulled back by half the radius
            let swept = matches!(mem_read32(ctx, locate.wrapping_add(0x9C)), 1 | 2);
            let pullback = if swept { 0.5 * vfp_s(ctx, 19) } else { 0.0 };
            let level = vfp_s(ctx, 1).hypot(vfp_s(ctx, 2));
            grounded_bullet_drop(vfp_s(ctx, 0), vfp_s(ctx, 4), level, vfp_s(ctx, 20), pullback)
        } else {
            None
        };
        call_original_with_s4(aot_ctx, orig_body, R::ADDRS.fn_locate_grounded_gravity, drop);
    }
});

// `fn_locate_friction_alpha` (mid-fn in `LocateProc::BounceAndFriction`, at `vmov r3, s4`:
// `0x0042_F94C` USA / `0x0042_F9E4` EUR / `0x0042_F844` JPN). `r4` = locate, `s0` = friction*30,
// `s4` = friction*30*dt, which the next instructions cap at 1.
def_override!(fn override_0042f94c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let locate = ctx.r[4];
        let stop = friction_stops_at_30fps(vfp_s(ctx, 0)) && is_60fps_bullet_locate::<R>(ctx, locate);
        call_original_with_s4(aot_ctx, orig_body, R::ADDRS.fn_locate_friction_alpha, stop.then_some(1.0));
    }
});

unsafe fn keep_lightning_pose583<R: KiuRegion>(ctx: &mut Context, component: u32) -> bool {
    const EXPECTED: &[u8; 32] = b"MID_ITEM_THUND_00:item_thund_00\0";
    if !native_60fps_active()
        || unsafe { mem_read32(ctx, KIU_FRAME_UNITS_GLOBAL) } != 0x3F80_0000
        || !valid_kiu_ptr(component)
    {
        return false;
    }
    let actor = unsafe { mem_read32(ctx, component.wrapping_add(0x30)) };
    let locate = unsafe { mem_read32(ctx, component.wrapping_add(0x38)) };
    if !valid_kiu_ptr_range(actor, 0x1E8) || !valid_kiu_ptr_range(locate, 0x148) {
        return false;
    }
    if R::ADDRS.actor_type_vtable != 0 && unsafe { mem_read32(ctx, actor) } != R::ADDRS.actor_type_vtable {
        return false;
    }
    if unsafe { mem_read32(ctx, locate.wrapping_add(0x30)) } != actor {
        return false;
    }
    let character = unsafe { mem_read32(ctx, actor.wrapping_add(0x1E4)) };
    if !valid_kiu_ptr_range(character, 0x30)
        || unsafe { mem_read32(ctx, character.wrapping_add(0x1C)) } != actor
        || unsafe { mem_read8(ctx, character.wrapping_add(0x2C)) } != 7
    {
        return false;
    }
    let name_ptr = unsafe { mem_read32(ctx, actor.wrapping_add(0x1BC)) };
    if name_ptr < 0x0010_0000 || name_ptr > 0x2000_0000u32 - (EXPECTED.len() as u32) {
        return false;
    }
    for (i, &b) in EXPECTED.iter().enumerate() {
        if unsafe { mem_read8(ctx, name_ptr.wrapping_add(i as u32)) } != b {
            return false;
        }
    }
    if (unsafe { mem_read32(ctx, locate.wrapping_add(0x13C)) } & 1) == 0 {
        return false;
    }
    let limit = unsafe { read_f32(ctx, locate.wrapping_add(0x70)) }
        * unsafe { read_f32(ctx, locate.wrapping_add(0x7C)) };
    let vel = [
        unsafe { read_f32(ctx, locate.wrapping_add(0x44)) },
        unsafe { read_f32(ctx, locate.wrapping_add(0x48)) },
        unsafe { read_f32(ctx, locate.wrapping_add(0x4C)) },
    ];
    lightning_posture_should_keep(limit, vel)
}

// `fn_lightning_posture` (mid-fn non-loop right at `cmp r0, #0x37800000; ble 0x46ea84`:
// `0x0046_E8DC` USA / `0x0046_E974` EUR / `0x0046_E7D4` JPN, `lightning_posture583.c` / `lightning_fast588.s`)
def_override!(fn override_0046e8dc<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let mut orig_r0: Option<u32> = None;
        let component = (*aot_ctx).ctx.r[4];
        if keep_lightning_pose583::<R>(&mut (*aot_ctx).ctx, component) {
            orig_r0 = Some((*aot_ctx).ctx.r[0]);
            (*aot_ctx).ctx.r[0] = 0;
        }
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_lightning_posture);
        if !completed && (*aot_ctx).ctx.r[15] == R::ADDRS.fn_lightning_posture {
            if let Some(r0) = orig_r0 {
                (*aot_ctx).ctx.r[0] = r0;
            }
        }
    }
});

// `fn_pose_dist_check` (clean fn entry: `0x0041_7C70` USA / `0x0041_7D08` EUR / `0x0041_7B68` JPN,
// filtered by `caller_lr == together_pose_lr`, `together_pose_v425.s`).
// Avoids hooking `0x0082_3C1C` inside the actor loop `0x823A34..0x823C48`, where AOT ownership
// would skip the override on iterations 2..N.
def_override!(fn override_00417c70<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let caller_lr = (*aot_ctx).ctx.r[14];
        let model_ctrl = (*aot_ctx).ctx.r[0];
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_pose_dist_check);
        if !completed || caller_lr != R::ADDRS.together_pose_lr || !valid_kiu_ptr(model_ctrl) {
            return;
        }
        let ctx = &mut (*aot_ctx).ctx;
        let flags = mem_read8(ctx, model_ctrl.wrapping_add(0x1C));
        if (flags & 0x02) != 0
            || !native_60fps_active()
            || mem_read32(ctx, KIU_FRAME_UNITS_GLOBAL) != 0x3F80_0000
        {
            return;
        }
        let battle = mem_read32(ctx, R::ADDRS.bss(KIU_WORLD_GLOBAL));
        if !valid_kiu_ptr(battle)
            || mem_read8(ctx, battle.wrapping_add(0x123C)) == 0
            || mem_read8(ctx, battle.wrapping_add(0x123D)) == 0
        {
            return;
        }
        let actor = ctx.r[9];
        if !valid_kiu_ptr(actor) {
            return;
        }
        let character = mem_read32(ctx, actor.wrapping_add(0x1E4));
        if !valid_kiu_ptr(character) {
            return;
        }
        let chid = mem_read16(ctx, character.wrapping_add(0x20));
        if is_together_pose_fighter_chid(chid) {
            mem_write8(ctx, model_ctrl.wrapping_add(0x1C), flags | 0x02);
            // Preserve the exact far-actor ordinal (`sl`) for non-fighter actors.
            ctx.r[10] = ctx.r[10].wrapping_add(1);
        }
    }
});

// `fn_net_item_set_deadline` (`0x00A2_8D10` USA / `0x00A2_8F94` EUR)
def_override!(fn override_00a28d10<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let lr = ctx.r[14];
        let gt = ctx.z == 0 && ctx.n == ctx.v;
        if gt {
            if lr == R::ADDRS.net_item_set_lr_hp {
                let frame = ctx.r[7];
                if valid_kiu_ptr(frame) {
                    let dt = read_f32(ctx, frame.wrapping_add(12));
                    let q = vfp_s(ctx, 16) / vfp_s(ctx, 17);
                    ctx.r[1] = ((q * 1000.0_f32) * dt) as i32 as u32;
                }
            } else if lr == R::ADDRS.net_item_set_lr_cfg {
                let frame = ctx.r[6];
                if valid_kiu_ptr(frame) {
                    let dt = read_f32(ctx, frame.wrapping_add(12));
                    let q = vfp_s(ctx, 2);
                    ctx.r[1] = ((q * 1000.0_f32) * dt) as i32 as u32;
                }
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_net_item_set_deadline);
    }
});

// `fn_net_item_adj_deadline` (`0x00A2_8FCC` USA / `0x00A2_9250` EUR)
def_override!(fn override_00a28fcc<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let lr = ctx.r[14];
        let gt = ctx.z == 0 && ctx.n == ctx.v;
        if gt {
            if lr == R::ADDRS.net_item_adj_lr_hp {
                let frame = ctx.r[6];
                if valid_kiu_ptr(frame) {
                    let dt = read_f32(ctx, frame.wrapping_add(12));
                    let q = vfp_s(ctx, 16);
                    ctx.r[1] = ((q * 1000.0_f32) * dt) as i32 as u32;
                }
            } else if lr == R::ADDRS.net_item_adj_lr_evt {
                let frame = ctx.r[5];
                if valid_kiu_ptr(frame) {
                    let dt = read_f32(ctx, frame.wrapping_add(12));
                    let q = vfp_s(ctx, 17);
                    ctx.r[1] = ((q * 1000.0_f32) * dt) as i32 as u32;
                }
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_net_item_adj_deadline);
    }
});

// `fn_item_tick_timeout` (`0x007C_5E24` USA / `0x007C_5FBC` EUR)
def_override!(fn override_007c5e24<R: KiuRegion>(aot_ctx: *mut AotExecContext, _orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let obj = ctx.r[0];
        if valid_kiu_ptr(obj) {
            let cur = read_f32(ctx, obj.wrapping_add(0x74));
            let frame_units = read_f32(ctx, KIU_FRAME_UNITS_GLOBAL);
            let step = frame_units * (1.0_f32 / 60.0_f32);
            let next = cur - step;
            mem_write32(ctx, obj.wrapping_add(0x74), next.to_bits());
            vfp_set_u32(ctx, 0, next.to_bits());
            vfp_set_u32(ctx, 1, step.to_bits());
        }
        return_to_lr(ctx);
    }
});

// --- Group C: 4 Vanilla Crash Guards (5 hooks, always active even at 30 FPS) ---

// `fn_actor_get_component` (`0x0056_45D8` USA / `0x0056_46A8` EUR, `actor_component_guard_v349.s`)
def_override!(fn override_005645d8<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if (*aot_ctx).ctx.r[0] == 0 {
            return_to_lr(&mut (*aot_ctx).ctx);
            return;
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_actor_get_component);
    }
});

// `fn_arena_alloc_interval` (`0x0092_AA2C` USA / `0x0092_ABC4` EUR, `full_resource_arena_v303.c`)
def_override!(fn override_0092aa2c<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let out = (*aot_ctx).ctx.r[0];
        let arena = (*aot_ctx).ctx.r[1];
        if valid_kiu_ptr(out) && valid_kiu_ptr(arena) {
            let ctx = &mut (*aot_ctx).ctx;
            let first = mem_read32(ctx, arena.wrapping_add(0x9C));
            let last = mem_read32(ctx, arena.wrapping_add(0xA0));
            if valid_kiu_ptr(first) && valid_kiu_ptr(last) {
                let lo = mem_read32(ctx, first.wrapping_add(0x14));
                let hi = mem_read32(ctx, last.wrapping_add(0x14));
                if hi > lo && mem_read32(ctx, arena.wrapping_add(0x54)) >= hi - lo {
                    mem_write32(ctx, out, arena);
                    mem_write32(ctx, out.wrapping_add(4), 0);
                    return_to_lr(ctx);
                    return;
                }
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_arena_alloc_interval);
    }
});

// `fn_pool_init_sub` (`0x0011_0CA4` USA / `0x0011_0CC0` EUR, `resource_pool_failure_v318.s`)
def_override!(fn override_00110ca4<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let bookkeeping = (*aot_ctx).ctx.r[0];
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_pool_init_sub);
        if completed && (*aot_ctx).ctx.r[0] == 0 && valid_kiu_ptr(bookkeeping) {
            let vtable = mem_read32(&mut (*aot_ctx).ctx, bookkeeping);
            if valid_kiu_ptr(vtable) {
                let dtor = mem_read32(&mut (*aot_ctx).ctx, vtable.wrapping_add(4));
                if (0x0010_0000..0x00D0_0000).contains(&dtor) && (dtor & 1) == 0 {
                    let saved = save_guest_state(&(*aot_ctx).ctx);
                    (*aot_ctx).ctx.r[0] = bookkeeping;
                    (*aot_ctx).ctx.r[14] = saved.r[15] | (saved.flags.6 as u32);
                    let _ = call_guest_fn_with_budget(aot_ctx, dtor, 131_072);
                    restore_guest_state(&mut (*aot_ctx).ctx, &saved);
                    (*aot_ctx).ctx.r[0] = 0;
                    (*aot_ctx).ctx.exit = 0;
                }
            }
        }
    }
});

// `fn_idol_init_award` (`0x002D_BFA8` USA / `0x002D_C040` EUR, `idol_award_ready_v387.s`)
def_override!(fn override_002dbfa8<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let owner = (*aot_ctx).ctx.r[0];
        if valid_kiu_ptr(owner) && mem_read32(&mut (*aot_ctx).ctx, owner.wrapping_add(0xD34)) == 0 {
            let retry = |ctx: &mut Context| {
                mem_write32(ctx, owner.wrapping_add(0xD34), 0);
                mem_write32(ctx, owner.wrapping_add(0xD38), 0);
                ctx.r[0] = 0;
                return_to_lr(ctx);
            };
            let body = mem_read32(&mut (*aot_ctx).ctx, owner.wrapping_add(0x7DC));
            if !valid_kiu_ptr(body) {
                retry(&mut (*aot_ctx).ctx);
                return;
            }
            let saved = save_guest_state(&(*aot_ctx).ctx);

            // 1. work = fn_idol_native_work(body)
            (*aot_ctx).ctx.r[0] = body;
            if !call_guest_fn_with_budget(aot_ctx, R::ADDRS.fn_idol_native_work, 131_072) {
                restore_guest_state(&mut (*aot_ctx).ctx, &saved);
                (*aot_ctx).ctx.exit = 0;
                let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_idol_init_award);
                return;
            }
            let work = (*aot_ctx).ctx.r[0];
            if !valid_kiu_ptr(work) {
                restore_guest_state(&mut (*aot_ctx).ctx, &saved);
                retry(&mut (*aot_ctx).ctx);
                return;
            }
            let actor = mem_read32(&mut (*aot_ctx).ctx, work.wrapping_add(0x24));
            if !valid_kiu_ptr(actor) {
                restore_guest_state(&mut (*aot_ctx).ctx, &saved);
                retry(&mut (*aot_ctx).ctx);
                return;
            }

            // 2. key = fn_idol_param_key()
            (*aot_ctx).ctx.r[13] = saved.r[13];
            (*aot_ctx).ctx.r[14] = saved.r[14];
            if !call_guest_fn_with_budget(aot_ctx, R::ADDRS.fn_idol_param_key, 131_072) {
                restore_guest_state(&mut (*aot_ctx).ctx, &saved);
                (*aot_ctx).ctx.exit = 0;
                let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_idol_init_award);
                return;
            }
            let key = (*aot_ctx).ctx.r[0];

            // 3. node = fn_idol_find_param(actor, &key)
            let scratch = saved.r[13].wrapping_sub(8) & !7;
            if !valid_kiu_ptr(scratch) {
                restore_guest_state(&mut (*aot_ctx).ctx, &saved);
                retry(&mut (*aot_ctx).ctx);
                return;
            }
            mem_write32(&mut (*aot_ctx).ctx, scratch, key);
            (*aot_ctx).ctx.r[0] = actor;
            (*aot_ctx).ctx.r[1] = scratch;
            (*aot_ctx).ctx.r[13] = scratch;
            (*aot_ctx).ctx.r[14] = saved.r[14];
            if !call_guest_fn_with_budget(aot_ctx, R::ADDRS.fn_idol_find_param, 131_072) {
                restore_guest_state(&mut (*aot_ctx).ctx, &saved);
                (*aot_ctx).ctx.exit = 0;
                let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_idol_init_award);
                return;
            }
            let node = (*aot_ctx).ctx.r[0];
            restore_guest_state(&mut (*aot_ctx).ctx, &saved);

            if !valid_kiu_ptr(node) {
                retry(&mut (*aot_ctx).ctx);
                return;
            }
            let params = mem_read32(&mut (*aot_ctx).ctx, node.wrapping_add(0x1C));
            if !valid_kiu_ptr(params) {
                retry(&mut (*aot_ctx).ctx);
                return;
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_idol_init_award);
    }
});

// `fn_idol_attach_award` (`0x002D_8DCC` USA / `0x002D_8E64` EUR, `idol_award_ready_v387.s`)
def_override!(fn override_002d8dcc<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let owner = (*aot_ctx).ctx.r[0];
        if valid_kiu_ptr(owner) && mem_read32(&mut (*aot_ctx).ctx, owner.wrapping_add(0xD34)) == 0 {
            return_to_lr(&mut (*aot_ctx).ctx);
            return;
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_idol_attach_award);
    }
});

// ---------------------------------------------------------------------------
// 11. File Select Direct Delete Confirmation (`0x0030_11BC` / `0x0033_7FD0`)
// ---------------------------------------------------------------------------
// On 3DS, deleting a save file on File Select requires holding a 5-button chord
// (`L + R + A + B + X + Y`) for 6 frames while a populated save book is focused.
// These two hooks let PC/controller users click our File Select trash icon or
// press `Delete` to open KIU's own native `"Delete this file?"` confirmation
// dialog directly (preserving all native safety prompts and animations) while
// leaving the original 3DS chord untouched.

/// Global `.bss` pointer to KIU's SaveData manager (`0x00D6_36C4`, USA & EUR).
const SAVE_DATA_MGR_GLOBAL: u32 = 0x00D6_36C4;
/// Byte offset of save slot 0 inside `SaveDataMgr`.
const SAVE_SLOT_BASE_OFF: u32 = 0x6C;
/// Stride in bytes between consecutive save slots (`99 * 4 = 0x18C`).
const SAVE_SLOT_STRIDE: u32 = 0x18C;
/// Byte offset of the populated flag within a save slot entry (`ldrsb [entry + 0x124]`).
const SAVE_SLOT_POPULATED_OFF: u32 = 0x124;
/// `[file_select_ctrl + 0xD4]`: currently focused save book index (`0..=2`).
const FILE_CTRL_SLOT_OFF: u32 = 0xD4;
/// `[file_select_ctrl + 0xD5]`: 6-frame chord hold counter checked before opening the delete dialog.
const FILE_CTRL_CHORD_TICKS_OFF: u32 = 0xD5;
/// `[file_select_ctrl + 0x270]`: delete state machine (`0` idle, `1` enter chord, `2` check chord, `3+` dialogs/delete).
const FILE_CTRL_DELETE_STATE_OFF: u32 = 0x270;
/// `[file_select_ctrl + 0x278]`: flags (`0x04` chord satisfied; `0x02 | 0x40` opening/transitioning a file).
const FILE_CTRL_FLAGS_OFF: u32 = 0x278;
const FILE_CTRL_FLAG_CHORD_DONE: u8 = 0x04;
const FILE_CTRL_FLAGS_BUSY: u8 = 0x42;

/// Currently focused save book index (`0`, `1`, or `2`) on File Select, or `u8::MAX` when inactive.
static FILE_SELECT_CURRENT_SLOT: AtomicU8 = AtomicU8::new(u8::MAX);
/// Currently deletable save book index (`0`, `1`, or `2`), or `u8::MAX` when none.
static FILE_SELECT_DELETABLE_SLOT: AtomicU8 = AtomicU8::new(u8::MAX);
/// Host UI request (trash icon click or keyboard `Delete`) awaiting the next File Select tick.
static FILE_SELECT_DELETE_REQUESTED: AtomicBool = AtomicBool::new(false);
/// One-shot bypass armed in state 1 so `override_00337fd0` satisfies the chord in state 2.
static FILE_SELECT_DELETE_BYPASS: AtomicBool = AtomicBool::new(false);

/// Returns the highlighted save slot index (`0`, `1`, or `2`) when File Select is
/// idle on a populated save book and ready to open KIU's native delete dialog.
pub fn file_select_deletable_slot() -> Option<u8> {
    let slot = FILE_SELECT_DELETABLE_SLOT.load(Ordering::Relaxed);
    (slot < 3).then_some(slot)
}

/// Requests KIU's native `"Delete this file?"` confirmation dialog for the
/// currently highlighted populated save book on the next File Select tick.
pub fn request_file_select_delete() {
    if FILE_SELECT_DELETABLE_SLOT.load(Ordering::Relaxed) < 3 {
        FILE_SELECT_DELETE_REQUESTED.store(true, Ordering::Release);
    }
}

/// Clears transient File Select delete UI state when leaving File Select or unloading a game.
pub fn clear_file_select_delete_state() {
    FILE_SELECT_CURRENT_SLOT.store(u8::MAX, Ordering::Relaxed);
    FILE_SELECT_DELETABLE_SLOT.store(u8::MAX, Ordering::Relaxed);
    FILE_SELECT_DELETE_REQUESTED.store(false, Ordering::Relaxed);
    FILE_SELECT_DELETE_BYPASS.store(false, Ordering::Relaxed);
}

/// Pure eligibility check for File Select direct delete: idle delete state machine
/// (`delete_state == 0`), not opening a file (`flags & 0x42 == 0`), valid book slot
/// (`0..3`), and populated save data.
#[inline]
pub fn file_select_slot_can_delete(
    delete_state: u32,
    flags: u8,
    slot: u8,
    populated: bool,
) -> Option<u8> {
    (delete_state == 0 && (flags & FILE_CTRL_FLAGS_BUSY) == 0 && slot < 3 && populated)
        .then_some(slot)
}

// `fn_file_select_delete_tick` (`0x0030_11BC` USA / `0x0030_1254` EUR)
def_override!(fn override_003011bc<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctrl = (*aot_ctx).ctx.r[0];
        if valid_kiu_ptr(ctrl) {
            let ctx = &mut (*aot_ctx).ctx;
            let delete_state = mem_read32(ctx, ctrl.wrapping_add(FILE_CTRL_DELETE_STATE_OFF));
            let flags = mem_read8(ctx, ctrl.wrapping_add(FILE_CTRL_FLAGS_OFF));
            let slot = mem_read8(ctx, ctrl.wrapping_add(FILE_CTRL_SLOT_OFF));
            FILE_SELECT_CURRENT_SLOT.store(if slot < 3 { slot } else { u8::MAX }, Ordering::Relaxed);
            let save_mgr = mem_read32(ctx, R::ADDRS.bss(SAVE_DATA_MGR_GLOBAL));
            let populated = valid_guest_ptr(save_mgr)
                && slot < 3
                && mem_read8(
                    ctx,
                    save_mgr
                        .wrapping_add(SAVE_SLOT_BASE_OFF)
                        .wrapping_add((slot as u32) * SAVE_SLOT_STRIDE)
                        .wrapping_add(SAVE_SLOT_POPULATED_OFF),
                ) != 0;
            if let Some(deletable) = file_select_slot_can_delete(delete_state, flags, slot, populated) {
                if FILE_SELECT_DELETE_REQUESTED.swap(false, Ordering::AcqRel) {
                    FILE_SELECT_DELETE_BYPASS.store(true, Ordering::Release);
                    FILE_SELECT_DELETABLE_SLOT.store(u8::MAX, Ordering::Relaxed);
                    mem_write32(ctx, ctrl.wrapping_add(FILE_CTRL_DELETE_STATE_OFF), 1);
                } else {
                    FILE_SELECT_DELETABLE_SLOT.store(deletable, Ordering::Relaxed);
                }
            } else {
                FILE_SELECT_DELETABLE_SLOT.store(u8::MAX, Ordering::Relaxed);
                FILE_SELECT_DELETE_REQUESTED.store(false, Ordering::Relaxed);
                if delete_state == 0 || delete_state >= 3 {
                    FILE_SELECT_DELETE_BYPASS.store(false, Ordering::Relaxed);
                }
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_file_select_delete_tick);
    }
});

// `fn_file_select_delete_chord` (`0x0033_7FD0` USA / `0x0033_8068` EUR)
def_override!(fn override_00337fd0<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if FILE_SELECT_DELETE_BYPASS.swap(false, Ordering::AcqRel) {
            let ctrl = (*aot_ctx).ctx.r[0];
            if valid_kiu_ptr(ctrl) {
                let ctx = &mut (*aot_ctx).ctx;
                let flags = mem_read8(ctx, ctrl.wrapping_add(FILE_CTRL_FLAGS_OFF));
                mem_write8(
                    ctx,
                    ctrl.wrapping_add(FILE_CTRL_FLAGS_OFF),
                    flags | FILE_CTRL_FLAG_CHORD_DONE,
                );
                mem_write8(ctx, ctrl.wrapping_add(FILE_CTRL_CHORD_TICKS_OFF), 6);
                return_to_lr(ctx);
                return;
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_file_select_delete_chord);
    }
});

// ---------------------------------------------------------------------------
// Region-Independent MenuBoard `(model, node, material)` Command-Buffer Tagging
// ---------------------------------------------------------------------------

static IDOL_VIEWER_WANT_TOGGLE_LIST: AtomicBool = AtomicBool::new(false);

pub fn request_idol_viewer_toggle_list() {
    IDOL_VIEWER_WANT_TOGGLE_LIST.store(true, Ordering::Relaxed);
}

pub fn clear_idol_viewer_toggle_list() {
    IDOL_VIEWER_WANT_TOGGLE_LIST.store(false, Ordering::Relaxed);
}

static MENU_BOARD_TAGGING_ACTIVE: AtomicBool = AtomicBool::new(false);
static MENU_BOARD_HOVER_ACTIVE: AtomicBool = AtomicBool::new(false);
static MENU_BOARD_SNAPSHOT_ACTIVE: AtomicBool = AtomicBool::new(false);
static MENU_BOARD_DUMP_ARMED: AtomicBool = AtomicBool::new(false);
static MENU_BOARD_DUMP_READY: AtomicBool = AtomicBool::new(false);
static MENU_BOARD_BLOCKED_HOVER: std::sync::OnceLock<std::sync::Mutex<Vec<String>>> =
    std::sync::OnceLock::new();

pub fn set_menu_board_blocked_hover_bodies(bodies: &[String]) {
    let lock = MENU_BOARD_BLOCKED_HOVER.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    if let Ok(mut list) = lock.lock() {
        list.clear();
        list.extend(bodies.iter().map(|s| s.to_ascii_lowercase()));
    }
}

fn hover_pattern_matches(target_low: &str, pat_low: &str) -> bool {
    if pat_low.is_empty() {
        return false;
    }
    let starts_star = pat_low.starts_with('*');
    let ends_star = pat_low.ends_with('*');
    match (starts_star, ends_star) {
        (true, true) if pat_low.len() > 2 => target_low.contains(&pat_low[1..pat_low.len() - 1]),
        (false, true) => target_low.starts_with(&pat_low[..pat_low.len() - 1]),
        (true, false) => target_low.ends_with(&pat_low[1..]),
        _ => target_low == pat_low,
    }
}

fn is_menu_board_blocked_hover_target(body_name: &str, entry_name: &str) -> bool {
    let Some(lock) = MENU_BOARD_BLOCKED_HOVER.get() else {
        return false;
    };
    let Ok(list) = lock.lock() else {
        return false;
    };
    if list.is_empty() {
        return false;
    }
    let body_low = body_name.to_ascii_lowercase();
    let entry_low = entry_name.to_ascii_lowercase();
    list.iter().any(|pat| {
        hover_pattern_matches(&body_low, pat.as_str())
            || hover_pattern_matches(&entry_low, pat.as_str())
    })
}

#[inline]
pub fn is_menu_board_dump_armed() -> bool {
    MENU_BOARD_DUMP_ARMED.load(Ordering::Relaxed)
}

pub fn disarm_menu_board_tag_dump() {
    MENU_BOARD_DUMP_ARMED.store(false, Ordering::Relaxed);
    MENU_BOARD_DUMP_READY.store(false, Ordering::Relaxed);
    if let Ok(mut st) = tag_staging().lock() {
        st.dump_lines.clear();
        st.last_dump = None;
        st.dump_frames_left = 0;
    }
    if !MENU_BOARD_HOVER_ACTIVE.load(Ordering::Relaxed) {
        MENU_BOARD_TAGGING_ACTIVE.store(false, Ordering::Relaxed);
    }
}

struct BufferBucket {
    base_paddr: u32,
    max_paddr: u32,
    last_end: u32,
    last_used_seq: u64,
    spans: Vec<zakuro_gpu::CommandTagSpan>,
}

struct PendingOpenSpan {
    start_paddr: u32,
    tag: zakuro_gpu::DrawTag,
    /// `(prefix, suffix)` formatted around `[{start:08X}..{end:08X})` only when dump is armed.
    dump_parts: Option<(String, String)>,
}

struct CommandTagStaging {
    buckets: Vec<BufferBucket>,
    bucket_seq: u64,
    names: std::collections::HashMap<u64, String>,
    cached: Option<(u32, u32, std::sync::Arc<zakuro_gpu::CommandTagTable>)>,
    dirty: bool,
    pending_open_spans: Vec<PendingOpenSpan>,
    text_layer: i32,
    last_text_target: u8,
    pending_body: String,
    pending_anchor: String,
    pending_msg: String,
    dump_lines: Vec<String>,
    last_dump: Option<Vec<String>>,
    dump_frames_left: u8,
}

impl CommandTagStaging {
    const MAX_OPEN_SPANS: usize = 8;

    fn new() -> Self {
        Self {
            buckets: Vec::new(),
            bucket_seq: 0,
            names: std::collections::HashMap::new(),
            cached: None,
            dirty: false,
            pending_open_spans: Vec::new(),
            text_layer: -1,
            last_text_target: 0xFF,
            pending_body: String::new(),
            pending_anchor: String::new(),
            pending_msg: String::new(),
            dump_lines: Vec::new(),
            last_dump: None,
            dump_frames_left: 0,
        }
    }

    fn clear_pending_text(&mut self) {
        self.pending_body.clear();
        self.pending_anchor.clear();
        self.pending_msg.clear();
        self.last_text_target = 0xFF;
    }

    fn clear_all(&mut self) {
        self.buckets.clear();
        self.names.clear();
        self.cached = None;
        self.dirty = false;
        self.pending_open_spans.clear();
        self.text_layer = -1;
        self.clear_pending_text();
    }

    fn record_span_with_dump(
        &mut self,
        start_paddr: u32,
        end_paddr: u32,
        tag: zakuro_gpu::DrawTag,
        dump_parts: Option<(String, String)>,
    ) {
        if end_paddr <= start_paddr {
            return;
        }
        self.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr,
            end_paddr,
            tag,
        });
        if let Some((prefix, suffix)) = dump_parts {
            if MENU_BOARD_DUMP_ARMED.load(Ordering::Relaxed) && self.dump_lines.len() < 512 {
                self.dump_lines
                    .push(format!("{prefix} [{start_paddr:08X}..{end_paddr:08X}) {suffix}"));
            }
        }
    }

    fn push_open_span(&mut self, open: PendingOpenSpan) {
        self.close_open_span_at(open.start_paddr);
        if self.pending_open_spans.len() >= Self::MAX_OPEN_SPANS {
            self.pending_open_spans.remove(0);
        }
        self.pending_open_spans.push(open);
    }

    fn close_open_span_at(&mut self, cur_paddr: u32) {
        let Some(pos) = self.pending_open_spans.iter().rposition(|open| {
            cur_paddr > open.start_paddr && cur_paddr.saturating_sub(open.start_paddr) <= 0x20000
        }) else {
            return;
        };
        let open = self.pending_open_spans.remove(pos);
        self.record_span_with_dump(open.start_paddr, cur_paddr, open.tag, open.dump_parts);
    }

    fn close_open_span_matching(&mut self, start_paddr: u32, end_paddr: u32) {
        let Some(pos) = self
            .pending_open_spans
            .iter()
            .rposition(|open| open.start_paddr == start_paddr)
        else {
            return;
        };
        let open = self.pending_open_spans.remove(pos);
        if end_paddr > open.start_paddr {
            self.record_span_with_dump(open.start_paddr, end_paddr, open.tag, open.dump_parts);
        }
    }

    fn snapshot_for_list(
        &mut self,
        list_paddr: u32,
        list_size: u32,
    ) -> Option<std::sync::Arc<zakuro_gpu::CommandTagTable>> {
        let list_end = list_paddr.saturating_add(list_size);
        if list_size > 0 {
            let mut idx = 0;
            while idx < self.pending_open_spans.len() {
                let s = self.pending_open_spans[idx].start_paddr;
                if s >= list_paddr && s < list_end {
                    let open = self.pending_open_spans.remove(idx);
                    self.record_span_with_dump(open.start_paddr, list_end, open.tag, open.dump_parts);
                } else {
                    idx += 1;
                }
            }
        }
        self.snapshot_scoped(list_paddr, list_size)
    }

    fn record_span(&mut self, span: zakuro_gpu::CommandTagSpan) {
        self.bucket_seq = self.bucket_seq.wrapping_add(1);
        let seq = self.bucket_seq;
        // Pass 1: prefer appending forward to the most-recently-used active bucket so a
        // fresh shifted frame never jumps back onto a stale overlapping previous-frame bucket.
        let forward_idx = self
            .buckets
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                span.start_paddr >= b.last_end
                    && span.start_paddr <= b.max_paddr.saturating_add(0x8000)
            })
            .max_by_key(|(_, b)| b.last_used_seq)
            .map(|(i, _)| i);
        // Pass 2: fallback to the most-recently-used bucket overlapped by `span` or within
        // `[b.base_paddr, b.max_paddr + 0x8000]`.
        let target_idx = forward_idx.or_else(|| {
            self.buckets
                .iter()
                .enumerate()
                .filter(|(_, b)| {
                    (span.start_paddr < b.max_paddr && span.end_paddr > b.base_paddr)
                        || (span.start_paddr >= b.base_paddr
                            && span.start_paddr <= b.max_paddr.saturating_add(0x8000))
                })
                .max_by_key(|(_, b)| b.last_used_seq)
                .map(|(i, _)| i)
        });
        if let Some(b_idx) = target_idx {
            let prev_seq = self.buckets[b_idx].last_used_seq;
            let old_base = self.buckets[b_idx].base_paddr;
            let rewound = span.start_paddr < self.buckets[b_idx].last_end;
            let mut evict_range: Option<(u32, u32)> = None;
            {
                let b = &mut self.buckets[b_idx];
                if rewound {
                    // Command buffer rewound to start a new frame: replace this buffer's spans
                    // and evict stale overlapping/orphan-tail buckets without killing newer
                    // lower-address buckets created during the current frame.
                    evict_range = Some((
                        old_base.min(span.start_paddr),
                        b.max_paddr.saturating_add(0x20000),
                    ));
                    b.spans.clear();
                    b.base_paddr = span.start_paddr;
                    b.max_paddr = span.end_paddr;
                }
                b.spans.push(span);
                b.last_end = span.end_paddr;
                b.max_paddr = b.max_paddr.max(span.end_paddr);
                b.last_used_seq = seq;
            }
            let mut i = 0;
            let mut kept_idx = b_idx;
            while i < self.buckets.len() {
                if i != kept_idx {
                    let ob = &self.buckets[i];
                    let should_evict = if let Some((old_lo, old_hi)) = evict_range {
                        ob.base_paddr < old_hi
                            && ob.max_paddr > old_lo
                            && (ob.base_paddr >= old_base || ob.last_used_seq <= prev_seq)
                    } else {
                        ob.last_used_seq < prev_seq
                            && ob.base_paddr < span.end_paddr
                            && ob.max_paddr > span.start_paddr
                    };
                    if should_evict {
                        self.buckets.remove(i);
                        if i < kept_idx {
                            kept_idx -= 1;
                        }
                        continue;
                    }
                }
                i += 1;
            }
        } else {
            if self.buckets.len() >= 8 {
                if let Some((evict_idx, _)) = self
                    .buckets
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, b)| b.last_used_seq)
                {
                    self.buckets.remove(evict_idx);
                }
            }
            self.buckets.push(BufferBucket {
                base_paddr: span.start_paddr,
                max_paddr: span.end_paddr,
                last_end: span.end_paddr,
                last_used_seq: seq,
                spans: vec![span],
            });
        }
        self.dirty = true;
    }

    fn record_name(&mut self, s: &str) -> u64 {
        let h = zakuro_gpu::fnv1a64(s);
        if h != 0 && !self.names.contains_key(&h) {
            self.names.insert(h, s.to_owned());
        }
        h
    }

    fn snapshot_scoped(
        &mut self,
        list_paddr: u32,
        list_size: u32,
    ) -> Option<std::sync::Arc<zakuro_gpu::CommandTagTable>> {
        if self.buckets.is_empty() {
            return None;
        }
        if !self.dirty {
            if let Some((cp, cs, tbl)) = &self.cached {
                if *cp == list_paddr && *cs == list_size {
                    return Some(tbl.clone());
                }
            }
        }
        let list_end = list_paddr.saturating_add(list_size);
        let mut all_spans = Vec::new();
        if list_size > 0 {
            for b in &self.buckets {
                if b.base_paddr < list_end && b.max_paddr > list_paddr {
                    all_spans.extend_from_slice(&b.spans);
                }
            }
        }
        if all_spans.is_empty() {
            let total: usize = self.buckets.iter().map(|b| b.spans.len()).sum();
            all_spans.reserve(total);
            for b in &self.buckets {
                all_spans.extend_from_slice(&b.spans);
            }
        }
        if all_spans.is_empty() {
            return None;
        }
        let tbl = std::sync::Arc::new(zakuro_gpu::CommandTagTable::from_spans(
            all_spans,
            self.names.clone(),
        ));
        self.cached = Some((list_paddr, list_size, tbl.clone()));
        self.dirty = false;
        Some(tbl)
    }
}

static COMMAND_TAG_STAGING: std::sync::OnceLock<std::sync::Mutex<CommandTagStaging>> =
    std::sync::OnceLock::new();

fn tag_staging() -> &'static std::sync::Mutex<CommandTagStaging> {
    COMMAND_TAG_STAGING.get_or_init(|| std::sync::Mutex::new(CommandTagStaging::new()))
}

pub fn set_menu_board_tagging_state(tagging: bool, hover_active: bool, snapshot_active: bool) {
    MENU_BOARD_HOVER_ACTIVE.store(hover_active, Ordering::Relaxed);
    MENU_BOARD_SNAPSHOT_ACTIVE.store(snapshot_active, Ordering::Relaxed);
    let want = tagging || hover_active || snapshot_active || MENU_BOARD_DUMP_ARMED.load(Ordering::Relaxed);
    let prev = MENU_BOARD_TAGGING_ACTIVE.swap(want, Ordering::Relaxed);
    if prev && !want {
        if let Ok(mut st) = tag_staging().lock() {
            st.clear_all();
        }
    }
}

pub fn set_menu_board_tagging_active(active: bool) {
    set_menu_board_tagging_state(active, active, active);
}

pub fn arm_menu_board_tag_dump() {
    MENU_BOARD_DUMP_READY.store(false, Ordering::Relaxed);
    MENU_BOARD_DUMP_ARMED.store(true, Ordering::Relaxed);
    MENU_BOARD_TAGGING_ACTIVE.store(true, Ordering::Relaxed);
    if let Ok(mut st) = tag_staging().lock() {
        st.dump_lines.clear();
        st.last_dump = None;
        st.dump_frames_left = 3;
    }
}

pub fn take_menu_board_tag_dump() -> Option<Vec<String>> {
    if !MENU_BOARD_DUMP_READY.load(Ordering::Relaxed) {
        return None;
    }
    MENU_BOARD_DUMP_READY.store(false, Ordering::Relaxed);
    tag_staging().lock().ok()?.last_dump.take()
}

pub fn begin_frame_command_tags() {
    if let Ok(mut st) = tag_staging().lock() {
        if MENU_BOARD_DUMP_ARMED.load(Ordering::Relaxed) {
            if !st.dump_lines.is_empty() {
                st.last_dump = Some(std::mem::take(&mut st.dump_lines));
                MENU_BOARD_DUMP_ARMED.store(false, Ordering::Relaxed);
                MENU_BOARD_DUMP_READY.store(true, Ordering::Relaxed);
                st.dump_frames_left = 0;
                if !MENU_BOARD_HOVER_ACTIVE.load(Ordering::Relaxed) {
                    MENU_BOARD_TAGGING_ACTIVE.store(false, Ordering::Relaxed);
                    st.clear_all();
                    return;
                }
            } else if st.dump_frames_left > 0 {
                st.dump_frames_left -= 1;
                if st.dump_frames_left == 0 {
                    st.last_dump = Some(Vec::new());
                    MENU_BOARD_DUMP_ARMED.store(false, Ordering::Relaxed);
                    MENU_BOARD_DUMP_READY.store(true, Ordering::Relaxed);
                    if !MENU_BOARD_HOVER_ACTIVE.load(Ordering::Relaxed) {
                        MENU_BOARD_TAGGING_ACTIVE.store(false, Ordering::Relaxed);
                        st.clear_all();
                        return;
                    }
                }
            }
        }
        // Keep per-buffer `buckets`, `names`, and in-flight text/span state alive across
        // 60 Hz host ticks because KIU renders menus at 30 Hz into ping-pong double buffers;
        // buffers rewind individually and `clear_all()` / `RenderLayer` / `DispStringBuffer::Draw`
        // reset text state cleanly.
    }
}

/// Returns an immutable snapshot of the current frame's recorded PICA command-buffer
/// draw-tag spans for in-band attachment to `Gx::List`. Zero allocations when idle or unchanged.
pub fn snapshot_frame_command_tags(
    list_paddr: u32,
    list_size: u32,
) -> Option<std::sync::Arc<zakuro_gpu::CommandTagTable>> {
    if !MENU_BOARD_SNAPSHOT_ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let mut st = tag_staging().lock().ok()?;
    st.snapshot_for_list(list_paddr, list_size)
}

#[inline]
fn cmd_vaddr_to_paddr(vaddr: u32) -> Option<u32> {
    if (0x1400_0000..0x1C00_0000).contains(&vaddr) {
        Some(vaddr.wrapping_add(0x0C00_0000))
    } else if (0x1F00_0000..0x1F60_0000).contains(&vaddr) {
        Some(vaddr.wrapping_sub(0x0700_0000))
    } else {
        None
    }
}

#[inline]
unsafe fn resolve_cmd_buf_ptr<R: KiuRegion>(ctx: &mut Context) -> u32 {
    let lit = mem_read32(ctx, R::ADDRS.fn_mesh_render.wrapping_add(0x13C));
    if (0x00D3_0000..0x00F4_0000).contains(&lit) && (lit & 3) == 0 {
        lit
    } else {
        R::ADDRS.bss(0x00D4_D19C)
    }
}

#[inline]
unsafe fn read_cmd_cursor_paddr<R: KiuRegion>(ctx: &mut Context) -> Option<u32> {
    let ptr_addr = resolve_cmd_buf_ptr::<R>(ctx);
    let vaddr = mem_read32(ctx, ptr_addr);
    cmd_vaddr_to_paddr(vaddr)
}

#[inline]
unsafe fn read_render_target_id<R: KiuRegion>(ctx: &mut Context) -> u8 {
    let mgr = mem_read32(ctx, R::ADDRS.bss(KIU_PRESENT_GLOBAL));
    if valid_kiu_ptr(mgr) {
        (mem_read32(ctx, mgr.wrapping_add(0x210)) & 0xFF) as u8
    } else {
        0
    }
}

unsafe fn read_guest_ascii_string(ctx: &mut Context, addr: u32, max_len: usize) -> String {
    let mut out = String::new();
    for i in 0..max_len {
        let byte_addr = addr.wrapping_add(i as u32);
        if !(0x0010_0000..0x2000_0000).contains(&byte_addr) {
            break;
        }
        let b = mem_read8(ctx, byte_addr);
        if b == 0 || !(0x20..=0x7E).contains(&b) {
            break;
        }
        out.push(b as char);
    }
    out
}

unsafe fn read_cgfx_dict_entry_name(ctx: &mut Context, dict_addr: u32, idx: u32) -> String {
    if !valid_kiu_ptr(dict_addr) {
        return String::new();
    }
    let count = mem_read32(ctx, dict_addr.wrapping_add(0x08));
    if count > 4096 || idx >= count {
        return String::new();
    }
    let ent = dict_addr.wrapping_add(0x1C).wrapping_add(idx.wrapping_mul(0x10));
    if !valid_kiu_ptr(ent) {
        return String::new();
    }
    let rel = mem_read32(ctx, ent.wrapping_add(0x08)) as i32;
    if rel == 0 {
        return String::new();
    }
    read_guest_ascii_string(ctx, ent.wrapping_add(0x08).wrapping_add_signed(rel), 64)
}

// `MenuCollectionViewer::OnBack(r0=self)`:
// - When the user clicked the dedicated List/Detail pill tab (`IDOL_VIEWER_WANT_TOGGLE_LIST`),
//   let native `OnBack` run its mode toggle cleanly (switching Detail <-> List).
// - When the user pressed Back normally (click Return or press B), exit straight back to Vault
//   on 1 press instead of forcing a 2-step Detail -> List -> Vault exit!
def_override!(fn override_idol_viewer_back<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let comp = (*aot_ctx).ctx.r[0];
        let want_toggle = IDOL_VIEWER_WANT_TOGGLE_LIST.swap(false, Ordering::Relaxed);
        if valid_kiu_ptr(comp) {
            let mode_addr = comp.wrapping_add(0x16C);
            let mode = mem_read8(&mut (*aot_ctx).ctx, mode_addr) as i8;
            if !want_toggle && mode == 1 {
                // Force exit branch (mode == 2 exits cleanly to Vault in OnBack).
                mem_write8(&mut (*aot_ctx).ctx, mode_addr, 2);
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_idol_viewer_back);
    }
});

// `MenuCollectionViewer::OnPadB(r0=self, r1=event)`:
// Matches `0x0024E040..0x0024E098`: when B is pressed (`ev & 1 != 0`, `comp+0x156 == 0`)
// while in Detail (`mode == 1`), redirect directly to `OnBack` exit (`mode = 2`,
// `comp+0x15E = 2`) unless the user clicked the dedicated List pill tab.
def_override!(fn override_idol_viewer_pad_b<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let comp = ctx.r[0];
        let ev = ctx.r[1];
        if valid_kiu_ptr(comp) && valid_kiu_ptr(ev) {
            let pressed = (mem_read32(ctx, ev) & 1) != 0;
            let blocked = mem_read8(ctx, comp.wrapping_add(0x156)) != 0;
            if pressed && !blocked {
                let mode_addr = comp.wrapping_add(0x16C);
                let mode = mem_read8(ctx, mode_addr) as i8;
                if mode == 1 {
                    let want_toggle = IDOL_VIEWER_WANT_TOGGLE_LIST.swap(false, Ordering::Relaxed);
                    if !want_toggle {
                        mem_write8(ctx, mode_addr, 2);
                        let st_word_addr = comp.wrapping_add(0x15C);
                        let st_word = mem_read32(ctx, st_word_addr);
                        if (st_word >> 16) != 2 {
                            mem_write32(ctx, st_word_addr, (st_word & 0xFFFF) | (2 << 16));
                        }
                    }
                }
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_idol_viewer_pad_b);
    }
});

const KIU_GAME_INFO_GLOBAL_AOT: u32 = 0x00D6_36B4;
const KIU_MENU_BODY_MGR_GLOBAL_AOT: u32 = 0x00D6_3734;
const KIU_MENU_WORK_KEY_AOT: u32 = 0x00D7_681C;

/// Together -> Far Away (Nintendo Network / Friends List `MenuID 29`) is dummied out
/// while Pretendo Online is unimplemented. Whenever Pretendo Online support is added,
/// set this to `false` (or remove the `fn_online_top_init` hook) to bring Far Away back.
const DUMMY_OUT_TOGETHER_FAR_AWAY: bool = true;

/// Copies a KIU `HashString` (`+0x00` hash, `+0x04` `char*` to inline buffer) without
/// clobbering the destination's self-referential `char*` pointer.
#[inline]
unsafe fn copy_hash_string_in_place(ctx: &mut Context, dst: u32, src: u32) {
    if !valid_kiu_ptr(dst) || !valid_kiu_ptr(src) {
        return;
    }
    unsafe {
        let hash = mem_read32(ctx, src);
        let src_str = mem_read32(ctx, src.wrapping_add(4));
        let dst_str = mem_read32(ctx, dst.wrapping_add(4));
        mem_write32(ctx, dst, hash);
        if valid_kiu_ptr(src_str) && valid_kiu_ptr(dst_str) {
            for i in 0..32u32 {
                let b = mem_read8(ctx, src_str.wrapping_add(i));
                mem_write8(ctx, dst_str.wrapping_add(i), b);
                if b == 0 {
                    break;
                }
            }
        }
    }
}

/// Patches `MenuOptionOther`'s in-RAM D-pad navigation list to bypass `caption` (Subtitles)
/// and `itunomani` (SpotPass).
unsafe fn patch_opt_other_nav_list(
    ctx: &mut Context,
    list_ptr: u32,
    name_hs: u32,
    secret_hs: u32,
    return_hs: u32,
    story_cleared: bool,
) {
    if !valid_kiu_ptr(list_ptr) {
        return;
    }
    unsafe {
        let name_hash = mem_read32(ctx, name_hs);
        let secret_hash = mem_read32(ctx, secret_hs);
        let return_hash = mem_read32(ctx, return_hs);
        let sentinel = mem_read32(ctx, list_ptr);
        let mut node = mem_read32(ctx, list_ptr.wrapping_add(4));
        for _ in 0..16 {
            if !valid_kiu_ptr(node) || node == sentinel {
                break;
            }
            let item = mem_read32(ctx, node);
            if valid_kiu_ptr(item) && item != sentinel {
                let body_hash = mem_read32(ctx, item.wrapping_add(0x0C));
                if story_cleared {
                    if body_hash == name_hash {
                        // down -> secret, downLeft -> return
                        copy_hash_string_in_place(ctx, item.wrapping_add(0xBC), secret_hs);
                        copy_hash_string_in_place(ctx, item.wrapping_add(0x16C), return_hs);
                    } else if body_hash == secret_hash {
                        // up -> name
                        copy_hash_string_in_place(ctx, item.wrapping_add(0x90), name_hs);
                    } else if body_hash == return_hash {
                        // up -> secret
                        copy_hash_string_in_place(ctx, item.wrapping_add(0x90), secret_hs);
                    }
                } else if body_hash == name_hash {
                    // down -> return, downLeft -> return
                    copy_hash_string_in_place(ctx, item.wrapping_add(0xBC), return_hs);
                    copy_hash_string_in_place(ctx, item.wrapping_add(0x16C), return_hs);
                } else if body_hash == return_hash {
                    // up -> name
                    copy_hash_string_in_place(ctx, item.wrapping_add(0x90), name_hs);
                }
            }
            let next = mem_read32(ctx, node.wrapping_add(4));
            if next == 0 || next == node {
                break;
            }
            node = next;
        }
    }
}

static OPT_CTRL_RETURN_HASH: AtomicU32 = AtomicU32::new(0);
static OPT_CTRL_RETURN_ADD_HASH: AtomicU32 = AtomicU32::new(0);

#[inline]
unsafe fn mem_read16_le(ctx: &mut Context, addr: u32) -> u16 {
    let lo = unsafe { mem_read8(ctx, addr) } as u16;
    let hi = unsafe { mem_read8(ctx, addr.wrapping_add(1)) } as u16;
    lo | (hi << 8)
}

#[inline]
unsafe fn write_hash_string_ascii(ctx: &mut Context, dst: u32, hash: u32, ascii_nul: &[u8]) {
    if !valid_kiu_ptr(dst) {
        return;
    }
    unsafe {
        mem_write32(ctx, dst, hash);
        let dst_str = mem_read32(ctx, dst.wrapping_add(4));
        if valid_kiu_ptr(dst_str) {
            for (i, &b) in ascii_nul.iter().enumerate() {
                mem_write8(ctx, dst_str.wrapping_add(i as u32), b);
            }
        }
    }
}

// `MenuOptionControl::OnInit(r0=self)`:
// Skips Page 1 (`Control Configuration` / `Reticle/Camera`) by forcing KIU's native
// return-from-`Try It!` branch (`GameInfo+0x2B554 = 3`) before `call_original`, caches
// `"return"` / `"returnAdd"` hashes, and moves initial cursor focus from `test` to `guide`
// on fresh entry from Options Hub (`17`).
def_override!(fn override_opt_ctrl_init<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let self_ptr = (*aot_ctx).ctx.r[0];
        let game_info = mem_read32(&mut (*aot_ctx).ctx, R::ADDRS.bss(KIU_GAME_INFO_GLOBAL_AOT));
        let mut prev_idx = 0u32;
        let idx_addr = if valid_kiu_ptr(game_info) {
            let addr = game_info.wrapping_add(0x2B554);
            prev_idx = mem_read32(&mut (*aot_ctx).ctx, addr);
            mem_write32(&mut (*aot_ctx).ctx, addr, 3);
            addr
        } else {
            0
        };

        let completed = call_original_with_budget(aot_ctx, orig_body, R::ADDRS.fn_opt_ctrl_init, 2_000_000);
        // Clear `GameInfo+0x2B554` back to 0 so `MenuOptionControl::OnUpdate`
        // (`0x241788`) does not take the return-from-`Try It!` branch on Frame 2
        // and snap cursor focus from `guide` back onto `test`.
        if prev_idx != 3
            && idx_addr != 0
            && (completed || (*aot_ctx).ctx.r[15] > R::ADDRS.fn_opt_ctrl_init.wrapping_add(0x364))
        {
            mem_write32(&mut (*aot_ctx).ctx, idx_addr, 0);
        }
        if completed && valid_kiu_ptr(self_ptr) {
            let saved_r = (*aot_ctx).ctx.r;
            let actor = mem_read32(&mut (*aot_ctx).ctx, self_ptr.wrapping_add(0x30));
            if valid_kiu_ptr(actor) && R::ADDRS.fn_opt_ctrl_get_param != 0 {
                (*aot_ctx).ctx.r[0] = actor;
                if call_guest_fn_with_budget(aot_ctx, R::ADDRS.fn_opt_ctrl_get_param, 200_000) {
                    let param = (*aot_ctx).ctx.r[0];
                    if valid_kiu_ptr(param) {
                        {
                            let ctx = &mut (*aot_ctx).ctx;
                            OPT_CTRL_RETURN_HASH.store(
                                mem_read32(ctx, param.wrapping_add(0x1A4)),
                                Ordering::Relaxed,
                            );
                            OPT_CTRL_RETURN_ADD_HASH.store(
                                mem_read32(ctx, param.wrapping_add(0x1D0)),
                                Ordering::Relaxed,
                            );
                        }
                        if prev_idx != 3 {
                            {
                                let ctx = &mut (*aot_ctx).ctx;
                                copy_hash_string_in_place(ctx, self_ptr.wrapping_add(0x9C), param.wrapping_add(0x178));
                                mem_write8(ctx, self_ptr.wrapping_add(0x118), 1);
                                let flags = mem_read8(ctx, self_ptr.wrapping_add(0x11D));
                                mem_write8(ctx, self_ptr.wrapping_add(0x11D), flags & !0x08);
                            }

                            if R::ADDRS.fn_opt_ctrl_apply_focus != 0 {
                                (*aot_ctx).ctx.r[0] = self_ptr;
                                let _ = call_guest_fn_with_budget(aot_ctx, R::ADDRS.fn_opt_ctrl_apply_focus, 200_000);
                            }
                            if R::ADDRS.fn_opt_ctrl_sync_toggles != 0 && (*aot_ctx).ctx.exit == 0 {
                                (*aot_ctx).ctx.r[0] = self_ptr;
                                (*aot_ctx).ctx.r[1] = self_ptr.wrapping_add(0x44);
                                let _ = call_guest_fn_with_budget(aot_ctx, R::ADDRS.fn_opt_ctrl_sync_toggles, 200_000);
                            }

                            if (*aot_ctx).ctx.exit == 0 {
                                let ctx3 = &mut (*aot_ctx).ctx;
                                let work_key = R::ADDRS.bss(KIU_MENU_WORK_KEY_AOT);
                                let test_actor = mem_read32(ctx3, self_ptr.wrapping_add(0xFC));
                                if valid_kiu_ptr(test_actor) {
                                    let work = find_actor_component(ctx3, test_actor, work_key);
                                    if valid_kiu_ptr(work) {
                                        let wf = mem_read32(ctx3, work.wrapping_add(0x64));
                                        mem_write32(ctx3, work.wrapping_add(0x64), wf & !0x2);
                                    }
                                }
                                let guide_actor = mem_read32(ctx3, self_ptr.wrapping_add(0xD8));
                                if valid_kiu_ptr(guide_actor) {
                                    let work = find_actor_component(ctx3, guide_actor, work_key);
                                    if valid_kiu_ptr(work) {
                                        let wf = mem_read32(ctx3, work.wrapping_add(0x64));
                                        mem_write32(ctx3, work.wrapping_add(0x64), wf | 0x2);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if (*aot_ctx).ctx.exit == 0 {
                (*aot_ctx).ctx.r = saved_r;
            }
        }
    }
});

// `MenuOptionControl::OnBButton(r0=self, r1=btn_state)`:
// Temporarily clears the Page-2 flag (`self+0x11D` bit 0) on B-press so KIU executes its
// own native exit-to-Options-Hub (`MenuID 17`) path (`bl 0x2BFD6C` + save + reset_cursor)
// with zero nested `call_guest_fn` calls.
def_override!(fn override_opt_ctrl_on_b<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let self_ptr = (*aot_ctx).ctx.r[0];
        let btn_ptr = (*aot_ctx).ctx.r[1];
        let mut cleared_page2 = false;
        if valid_kiu_ptr(self_ptr) && valid_kiu_ptr(btn_ptr) {
            let ctx = &mut (*aot_ctx).ctx;
            if (mem_read16_le(ctx, btn_ptr) & 1) != 0 {
                let flags = mem_read8(ctx, self_ptr.wrapping_add(0x11D));
                if (flags & 1) != 0 {
                    mem_write8(ctx, self_ptr.wrapping_add(0x11D), flags & !1);
                    cleared_page2 = true;
                }
            }
        }
        let completed = call_original_with_budget(aot_ctx, orig_body, R::ADDRS.fn_opt_ctrl_on_b, 500_000);
        if completed && cleared_page2 && valid_kiu_ptr(self_ptr) {
            let ctx = &mut (*aot_ctx).ctx;
            if mem_read8(ctx, self_ptr.wrapping_add(0x34)) == 0 {
                let flags = mem_read8(ctx, self_ptr.wrapping_add(0x11D));
                mem_write8(ctx, self_ptr.wrapping_add(0x11D), flags | 1);
            }
        }
    }
});

// `MenuOptionControl::OnA(r0=self)`:
// Redirects confirming `"returnAdd"` (Page-2 Back) to `"return"` so KIU executes its
// own native exit-to-Options-Hub (`MenuID 17`) path with zero nested `call_guest_fn` calls.
def_override!(fn override_opt_ctrl_on_a<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let self_ptr = (*aot_ctx).ctx.r[0];
        let ret_hash = OPT_CTRL_RETURN_HASH.load(Ordering::Relaxed);
        let ret_add_hash = OPT_CTRL_RETURN_ADD_HASH.load(Ordering::Relaxed);
        if valid_kiu_ptr(self_ptr) && ret_hash != 0 && ret_add_hash != 0 {
            let ctx = &mut (*aot_ctx).ctx;
            if mem_read32(ctx, self_ptr.wrapping_add(0x44)) == ret_add_hash {
                write_hash_string_ascii(ctx, self_ptr.wrapping_add(0x44), ret_hash, b"return\0");
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_opt_ctrl_on_a);
    }
});

// `MenuOptionControl::OnTouch(r0=self, r1=touch_state)`:
// Temporarily clears the Page-2 flag (`self+0x11D` bit 0) when `"return"` (`self+0x100`)
// is hit so KIU executes its own native exit-to-Options-Hub (`MenuID 17`) path on a single click.
def_override!(fn override_opt_ctrl_on_touch<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let self_ptr = (*aot_ctx).ctx.r[0];
        let touch_ptr = (*aot_ctx).ctx.r[1];
        let mut cleared_page2 = false;
        if valid_kiu_ptr(self_ptr) && valid_kiu_ptr(touch_ptr) {
            let ctx = &mut (*aot_ctx).ctx;
            if (mem_read16_le(ctx, touch_ptr) & 1) != 0
                && mem_read32(ctx, touch_ptr.wrapping_add(0x20)) != 0
            {
                let hit_body = mem_read32(ctx, touch_ptr.wrapping_add(0x14));
                if valid_kiu_ptr(hit_body) {
                    let hit_actor = mem_read32(ctx, hit_body.wrapping_add(0x38));
                    let ret_actor = mem_read32(ctx, self_ptr.wrapping_add(0x100));
                    if hit_actor != 0 && hit_actor == ret_actor {
                        let flags = mem_read8(ctx, self_ptr.wrapping_add(0x11D));
                        if (flags & 1) != 0 {
                            mem_write8(ctx, self_ptr.wrapping_add(0x11D), flags & !1);
                            cleared_page2 = true;
                        }
                    }
                }
            }
        }
        let completed = call_original_with_budget(aot_ctx, orig_body, R::ADDRS.fn_opt_ctrl_on_touch, 500_000);
        if completed && cleared_page2 && valid_kiu_ptr(self_ptr) {
            let ctx = &mut (*aot_ctx).ctx;
            if mem_read8(ctx, self_ptr.wrapping_add(0x34)) == 0 {
                let flags = mem_read8(ctx, self_ptr.wrapping_add(0x11D));
                mem_write8(ctx, self_ptr.wrapping_add(0x11D), flags | 1);
            }
        }
    }
});

// `MenuOptionOther::OnInit(r0=self)`:
// Dummies out Subtitles (`caption`) and SpotPass (`itunomani`) completely (off-screen,
// unraycastable, bypassed in both story-not-cleared and story-cleared D-pad nav lists)
// and moves `Hidden Options` up right beneath `Profile` with exact native spacing.
def_override!(fn override_opt_other_init<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let self_ptr = (*aot_ctx).ctx.r[0];
        let game_info = mem_read32(&mut (*aot_ctx).ctx, R::ADDRS.bss(KIU_GAME_INFO_GLOBAL_AOT));
        if valid_kiu_ptr(game_info) {
            let idx_addr = game_info.wrapping_add(0x2B560);
            let cur_idx = mem_read32(&mut (*aot_ctx).ctx, idx_addr);
            if cur_idx == 1 || cur_idx == 2 {
                mem_write32(&mut (*aot_ctx).ctx, idx_addr, 0);
            }
        }

        let completed = call_original_with_budget(aot_ctx, orig_body, R::ADDRS.fn_opt_other_init, 2_000_000);
        if completed && valid_kiu_ptr(self_ptr) {
            let saved_r = (*aot_ctx).ctx.r;
            let work_key = R::ADDRS.bss(KIU_MENU_WORK_KEY_AOT);
            {
                let ctx = &mut (*aot_ctx).ctx;
                let caption_actor = mem_read32(ctx, self_ptr.wrapping_add(0xEC));
                if valid_kiu_ptr(caption_actor) {
                    mem_write32(ctx, caption_actor.wrapping_add(0x78), 100.0_f32.to_bits());
                    let work = find_actor_component(ctx, caption_actor, work_key);
                    if valid_kiu_ptr(work) {
                        let wf = mem_read32(ctx, work.wrapping_add(0x64));
                        mem_write32(ctx, work.wrapping_add(0x64), wf | 0x4);
                    }
                }
                let itu_actor = mem_read32(ctx, self_ptr.wrapping_add(0xE0));
                if valid_kiu_ptr(itu_actor) {
                    mem_write32(ctx, itu_actor.wrapping_add(0x78), 100.0_f32.to_bits());
                    let work = find_actor_component(ctx, itu_actor, work_key);
                    if valid_kiu_ptr(work) {
                        let wf = mem_read32(ctx, work.wrapping_add(0x64));
                        mem_write32(ctx, work.wrapping_add(0x64), wf | 0x4);
                    }
                }
            }
            let actor = mem_read32(&mut (*aot_ctx).ctx, self_ptr.wrapping_add(0x30));
            if valid_kiu_ptr(actor) && R::ADDRS.fn_opt_other_get_param != 0 {
                (*aot_ctx).ctx.r[0] = actor;
                if call_guest_fn_with_budget(aot_ctx, R::ADDRS.fn_opt_other_get_param, 200_000) {
                    let param = (*aot_ctx).ctx.r[0];
                    if valid_kiu_ptr(param) {
                        let ctx = &mut (*aot_ctx).ctx;
                        let name_hs = param.wrapping_add(0xC8);
                        let secret_hs = param.wrapping_add(0x178);
                        let return_hs = param.wrapping_add(0x1A4);
                        patch_opt_other_nav_list(ctx, param.wrapping_add(0x3B4), name_hs, secret_hs, return_hs, false);
                        patch_opt_other_nav_list(ctx, param.wrapping_add(0x3CC), name_hs, secret_hs, return_hs, true);
                    }
                }
            }
            if (*aot_ctx).ctx.exit == 0 {
                let ctx = &mut (*aot_ctx).ctx;
                let save_mgr = mem_read32(ctx, R::ADDRS.bss(SAVE_DATA_MGR_GLOBAL));
                if valid_kiu_ptr(save_mgr) && (mem_read8(ctx, save_mgr.wrapping_add(0x6691)) & 0x02) != 0 {
                    let secret_actor = mem_read32(ctx, self_ptr.wrapping_add(0xF0));
                    if valid_kiu_ptr(secret_actor) {
                        let y = read_f32(ctx, secret_actor.wrapping_add(0x78));
                        if y.is_finite() && y < 50.0 {
                            mem_write32(ctx, secret_actor.wrapping_add(0x78), (y + 6.2_f32).to_bits());
                        }
                    }
                }
                (*aot_ctx).ctx.r = saved_r;
            }
        }
    }
});

/// Patches `MenuOnlineTop`'s in-RAM D-pad navigation list (`param + 0x3B4`) to bypass
/// `InternetMatch` (Far Away) and close navigation within `{LocalMatch, Equip, Return}`.
/// Re-enabled automatically if `DUMMY_OUT_TOGETHER_FAR_AWAY` is set to `false` once
/// Pretendo Online support is added.
unsafe fn patch_online_top_nav_list(
    ctx: &mut Context,
    list_ptr: u32,
    local_hs: u32,
    equip_hs: u32,
    return_hs: u32,
) {
    if !valid_kiu_ptr(list_ptr) {
        return;
    }
    unsafe {
        let local_hash = mem_read32(ctx, local_hs);
        let equip_hash = mem_read32(ctx, equip_hs);
        let return_hash = mem_read32(ctx, return_hs);
        let sentinel = mem_read32(ctx, list_ptr);
        let mut node = mem_read32(ctx, list_ptr.wrapping_add(4));
        for _ in 0..32 {
            if !valid_kiu_ptr(node) || node == sentinel {
                break;
            }
            let item = mem_read32(ctx, node);
            if valid_kiu_ptr(item) && item != sentinel {
                let body_hash = mem_read32(ctx, item.wrapping_add(0x0C));
                if body_hash == local_hash {
                    // up (+0x90), upRight (+0xE8), upLeft (+0x114) -> Equip
                    copy_hash_string_in_place(ctx, item.wrapping_add(0x90), equip_hs);
                    copy_hash_string_in_place(ctx, item.wrapping_add(0xE8), equip_hs);
                    copy_hash_string_in_place(ctx, item.wrapping_add(0x114), equip_hs);
                } else if body_hash == equip_hash {
                    // down (+0xBC), downRight (+0x140) -> LocalMatch (Nearby)
                    copy_hash_string_in_place(ctx, item.wrapping_add(0xBC), local_hs);
                    copy_hash_string_in_place(ctx, item.wrapping_add(0x140), local_hs);
                } else if body_hash == return_hash {
                    // down (+0xBC), downRight (+0x140), downLeft (+0x16C) -> LocalMatch (Nearby)
                    copy_hash_string_in_place(ctx, item.wrapping_add(0xBC), local_hs);
                    copy_hash_string_in_place(ctx, item.wrapping_add(0x140), local_hs);
                    copy_hash_string_in_place(ctx, item.wrapping_add(0x16C), local_hs);
                }
            }
            node = mem_read32(ctx, node.wrapping_add(4));
        }
    }
}

// `MenuOnlineTop::OnInit(r0=self)`:
// Dummies out Together -> Far Away (`InternetMatch`, unused 3DS Nintendo Network /
// Friends List `MenuID 29`) while Pretendo Online is unimplemented. Whenever Pretendo
// Online support is added, set `DUMMY_OUT_TOGETHER_FAR_AWAY = false` (or remove this
// hook) to bring Far Away back.
def_override!(fn override_online_top_init<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if !DUMMY_OUT_TOGETHER_FAR_AWAY {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_online_top_init);
            return;
        }
        let self_ptr = (*aot_ctx).ctx.r[0];
        let game_info = mem_read32(&mut (*aot_ctx).ctx, R::ADDRS.bss(KIU_GAME_INFO_GLOBAL_AOT));
        if valid_kiu_ptr(game_info) {
            let idx_addr = game_info.wrapping_add(0x2B4E0);
            // Default saved selection 0 is InternetMatch (Far Away); redirect to 1 (Nearby).
            if mem_read32(&mut (*aot_ctx).ctx, idx_addr) == 0 {
                mem_write32(&mut (*aot_ctx).ctx, idx_addr, 1);
            }
        }

        let completed = call_original_with_budget(aot_ctx, orig_body, R::ADDRS.fn_online_top_init, 2_000_000);
        if completed && valid_kiu_ptr(self_ptr) {
            let saved_r = (*aot_ctx).ctx.r;
            let owner_actor = mem_read32(&mut (*aot_ctx).ctx, self_ptr.wrapping_add(0x30));
            if valid_kiu_ptr(owner_actor) && R::ADDRS.fn_online_top_get_param != 0 {
                (*aot_ctx).ctx.r[0] = owner_actor;
                if call_guest_fn_with_budget(aot_ctx, R::ADDRS.fn_online_top_get_param, 200_000) {
                    let param = (*aot_ctx).ctx.r[0];
                    if valid_kiu_ptr(param) {
                        let work_key = R::ADDRS.bss(KIU_MENU_WORK_KEY_AOT);
                        let ctx = &mut (*aot_ctx).ctx;
                        let return_hs = param.wrapping_add(0x18);
                        let internet_hash = mem_read32(ctx, param.wrapping_add(0x44));
                        let local_hs = param.wrapping_add(0x9C);
                        let equip_hs = param.wrapping_add(0xF4);
                        let local_hash = mem_read32(ctx, local_hs);
                        let equip_hash = mem_read32(ctx, equip_hs);

                        patch_online_top_nav_list(ctx, param.wrapping_add(0x3B4), local_hs, equip_hs, return_hs);

                        let head = mem_read32(ctx, R::ADDRS.bss(KIU_MENU_BODY_MGR_GLOBAL_AOT));
                        if valid_kiu_ptr(head) {
                            let mut node = mem_read32(ctx, head.wrapping_add(4));
                            for _ in 0..64 {
                                if !valid_kiu_ptr(node) || node == head {
                                    break;
                                }
                                let actor = mem_read32(ctx, node);
                                if valid_kiu_ptr(actor) && actor != head {
                                    let comp = find_actor_component(ctx, actor, R::ADDRS.menu_body_name_key);
                                    if valid_kiu_ptr(comp) {
                                        let bp = mem_read32(ctx, comp.wrapping_add(0x1C));
                                        if valid_kiu_ptr(bp) {
                                            let body_hash = mem_read32(ctx, bp.wrapping_add(0x18));
                                            if body_hash == internet_hash {
                                                // Push Far Away off-screen on both axes so draw_together_bot
                                                // fast-culls it and disable raycasting/input.
                                                mem_write32(ctx, actor.wrapping_add(0x74), 200.0_f32.to_bits());
                                                mem_write32(ctx, actor.wrapping_add(0x78), 100.0_f32.to_bits());
                                                let work = find_actor_component(ctx, actor, work_key);
                                                if valid_kiu_ptr(work) {
                                                    let wf = mem_read32(ctx, work.wrapping_add(0x64));
                                                    mem_write32(ctx, work.wrapping_add(0x64), wf | 0x4);
                                                }
                                            } else if body_hash == local_hash || body_hash == equip_hash {
                                                // Center Nearby + Gear cleanly where the 3-button stack sat.
                                                let y = read_f32(ctx, actor.wrapping_add(0x78));
                                                if y.is_finite() && y < 1.0 {
                                                    mem_write32(ctx, actor.wrapping_add(0x78), (y + 3.8_f32).to_bits());
                                                }
                                            }
                                        }
                                    }
                                }
                                node = mem_read32(ctx, node.wrapping_add(4));
                            }
                        }
                    }
                }
            }
            if (*aot_ctx).ctx.exit == 0 {
                (*aot_ctx).ctx.r = saved_r;
            }
        }
    }
});

// `nw::gfx::MeshRenderer::Render(r0=renderer, r1=ResMeshData*, r2=Model*)`
def_override!(fn override_mesh_render<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if !MENU_BOARD_TAGGING_ACTIVE.load(Ordering::Relaxed) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_mesh_render);
            return;
        }
        let ctx = &mut (*aot_ctx).ctx;
        let res_mesh = ctx.r[1];
        let model = ctx.r[2];
        let paddr_start = read_cmd_cursor_paddr::<R>(ctx);
        let target_id = read_render_target_id::<R>(ctx);

        let (mut model_name, mut node_name, mut mat_name) =
            (String::new(), String::new(), String::new());
        if valid_kiu_ptr(res_mesh) && valid_kiu_ptr(model) {
            let res_model = mem_read32(ctx, model.wrapping_add(0x08));
            if valid_kiu_ptr(res_model) {
                let m_rel = mem_read32(ctx, res_model.wrapping_add(0x0C)) as i32;
                if m_rel != 0 {
                    model_name = read_guest_ascii_string(
                        ctx,
                        res_model.wrapping_add(0x0C).wrapping_add_signed(m_rel),
                        64,
                    );
                }
                let mnv_idx = (mem_read32(ctx, res_mesh.wrapping_add(0x24)) >> 16) as i16;
                if mnv_idx >= 0 {
                    let mnv_count = mem_read32(ctx, res_model.wrapping_add(0xCC));
                    let mnv_rel = mem_read32(ctx, res_model.wrapping_add(0xD0)) as i32;
                    if mnv_count <= 4096 && (mnv_idx as u32) < mnv_count && mnv_rel != 0 {
                        let mnv_dict = res_model.wrapping_add(0xD0).wrapping_add_signed(mnv_rel);
                        node_name = read_cgfx_dict_entry_name(ctx, mnv_dict, mnv_idx as u32);
                    }
                }
                let mat_idx = mem_read32(ctx, res_mesh.wrapping_add(0x1C));
                let mat_count = mem_read32(ctx, res_model.wrapping_add(0xBC));
                let mat_rel = mem_read32(ctx, res_model.wrapping_add(0xC0)) as i32;
                if mat_count <= 4096 && mat_idx < mat_count && mat_rel != 0 {
                    let mat_dict = res_model.wrapping_add(0xC0).wrapping_add_signed(mat_rel);
                    mat_name = read_cgfx_dict_entry_name(ctx, mat_dict, mat_idx);
                }
            }
        }

        if let Some(start) = paddr_start {
            if let Ok(mut st) = tag_staging().lock() {
                st.close_open_span_at(start);
                if !model_name.is_empty() || !node_name.is_empty() {
                    let mh = st.record_name(&model_name);
                    let nh = st.record_name(&node_name);
                    let ath = st.record_name(&mat_name);
                    let dump_parts = MENU_BOARD_DUMP_ARMED.load(Ordering::Relaxed).then(|| {
                        (
                            format!("MESH t={target_id}"),
                            format!("model={model_name} node={node_name} mat={mat_name}"),
                        )
                    });
                    st.push_open_span(PendingOpenSpan {
                        start_paddr: start,
                        tag: zakuro_gpu::DrawTag {
                            model_hash: mh,
                            node_hash: nh,
                            mat_hash: ath,
                            is_text: false,
                            target_id,
                        },
                        dump_parts,
                    });
                }
            }
        }

        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_mesh_render);
        if completed {
            let paddr_end = read_cmd_cursor_paddr::<R>(&mut (*aot_ctx).ctx);
            if let (Some(start), Some(end)) = (paddr_start, paddr_end) {
                if let Ok(mut st) = tag_staging().lock() {
                    st.close_open_span_matching(start, end);
                }
            }
        }
    }
});

// `KIU::MenuFont::RenderLayer(r0=mgr, r1=layer_id)`
def_override!(fn override_menu_font_render_layer<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if !MENU_BOARD_TAGGING_ACTIVE.load(Ordering::Relaxed) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_menu_font_render_layer);
            return;
        }
        let layer_id = (*aot_ctx).ctx.r[1] as i32;
        if let Ok(mut st) = tag_staging().lock() {
            st.text_layer = layer_id;
            st.clear_pending_text();
        }
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_menu_font_render_layer);
        if completed {
            if let Ok(mut st) = tag_staging().lock() {
                st.text_layer = -1;
                st.clear_pending_text();
            }
        }
    }
});

// `KIU::MenuFont::DrawSlotActor(r0=mgr, r1=screen_id, r2=MenuNode*, r3=Actor*)`
def_override!(fn override_menu_font_draw_slot_actor<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if !MENU_BOARD_TAGGING_ACTIVE.load(Ordering::Relaxed) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_menu_font_draw_slot_actor);
            return;
        }
        let ctx = &mut (*aot_ctx).ctx;
        let actor = ctx.r[3];
        let mut body_name = String::new();
        if valid_kiu_ptr(actor) {
            let comp = find_actor_component(ctx, actor, R::ADDRS.menu_body_name_key);
            if valid_kiu_ptr(comp) {
                let bp = mem_read32(ctx, comp.wrapping_add(0x1C));
                if valid_kiu_ptr(bp) {
                    let sptr = mem_read32(ctx, bp.wrapping_add(0x1C));
                    body_name = read_guest_ascii_string(ctx, sptr, 64);
                }
            }
        }
        if !body_name.is_empty() {
            if let Ok(mut st) = tag_staging().lock() {
                st.pending_body = body_name;
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_menu_font_draw_slot_actor);
    }
});

// `KIU::MenuFont::DrawBlock(r0=mgr, r1=screen_id, r2=MenuNode*, [sp+4]=msg_key, [sp+12]=style_flags)`
def_override!(fn override_menu_font_draw_block<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        // Unconditionally strip KIU's faux-bold bit (0x4) before DrawBlock prints strings twice
        // shifted by +1 px (which renders as 4 HD texels of double-layered ghosted text on Zakuro).
        // Preserves shadow (0x1) and outline (0x2).
        let sp = (*aot_ctx).ctx.r[13];
        if valid_kiu_ptr(sp) {
            let flags_addr = sp.wrapping_add(12);
            let flags = mem_read32(&mut (*aot_ctx).ctx, flags_addr);
            if (flags & 0x4) != 0 {
                mem_write32(&mut (*aot_ctx).ctx, flags_addr, flags & !0x4);
            }
        }
        if !MENU_BOARD_TAGGING_ACTIVE.load(Ordering::Relaxed) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_menu_font_draw_block);
            return;
        }
        let ctx = &mut (*aot_ctx).ctx;
        let node = ctx.r[2];
        let anchor_name = if valid_kiu_ptr(node) {
            let sptr = mem_read32(ctx, node);
            read_guest_ascii_string(ctx, sptr, 32)
        } else {
            String::new()
        };
        let msg_key = if valid_kiu_ptr(sp) {
            let sptr = mem_read32(ctx, sp.wrapping_add(4));
            read_guest_ascii_string(ctx, sptr, 64)
        } else {
            String::new()
        };
        if let Ok(mut st) = tag_staging().lock() {
            if !anchor_name.is_empty() {
                st.pending_anchor = anchor_name;
            }
            if !msg_key.is_empty() {
                st.pending_msg = msg_key;
            }
        }
        let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_menu_font_draw_block);
    }
});

// `nw::font::DispStringBuffer::Draw(r0=writer)`
def_override!(fn override_disp_string_draw<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        if !MENU_BOARD_TAGGING_ACTIVE.load(Ordering::Relaxed) {
            let _ = call_original(aot_ctx, orig_body, R::ADDRS.fn_disp_string_draw);
            return;
        }
        let ctx = &mut (*aot_ctx).ctx;
        let paddr_start = read_cmd_cursor_paddr::<R>(ctx);
        let target_id = read_render_target_id::<R>(ctx);
        if let Ok(mut st) = tag_staging().lock() {
            if let Some(start) = paddr_start {
                st.close_open_span_at(start);
                let body = st.pending_body.clone();
                let anchor = st.pending_anchor.clone();
                let msg = st.pending_msg.clone();
                let layer = st.text_layer;
                let mh = st.record_name(&body);
                let nh = st.record_name(&anchor);
                let ath = st.record_name(&msg);
                let dump_parts = MENU_BOARD_DUMP_ARMED.load(Ordering::Relaxed).then(|| {
                    (
                        format!("TEXT t={target_id} L={layer}"),
                        format!("body={body} anchor={anchor} msg={msg}"),
                    )
                });
                st.push_open_span(PendingOpenSpan {
                    start_paddr: start,
                    tag: zakuro_gpu::DrawTag {
                        model_hash: mh,
                        node_hash: nh,
                        mat_hash: ath,
                        is_text: true,
                        target_id,
                    },
                    dump_parts,
                });
            }
            // On Top screen, DispStringBuffer::Draw runs for Right Eye (2) first, then Left Eye (0).
            if target_id == 2 && st.last_text_target != 2 {
                st.last_text_target = 2;
            } else {
                st.clear_pending_text();
            }
        }
        let completed = call_original(aot_ctx, orig_body, R::ADDRS.fn_disp_string_draw);
        if completed {
            let paddr_end = read_cmd_cursor_paddr::<R>(&mut (*aot_ctx).ctx);
            if let (Some(start), Some(end)) = (paddr_start, paddr_end) {
                if let Ok(mut st) = tag_staging().lock() {
                    st.close_open_span_matching(start, end);
                }
            }
        }
    }
});

/// Whether the weapon at `weapon` is the built-in StreetPass gift, still inside its gem: the exact
/// stats, and the sender's name `0x34` before them.
unsafe fn is_gift_gem_weapon(ctx: &mut Context, weapon: u32) -> bool {
    use crate::streetpass::{GIFT_SENDER, GIFT_SKILLS, GIFT_STARS, GIFT_WEAPON_ID};
    let Some(sender) = weapon.checked_sub(0x34) else {
        return false;
    };
    if !valid_kiu_ptr_range(sender, 0x54) {
        return false;
    }
    // category, index and the gem bit
    let (cat, idx) = (GIFT_WEAPON_ID as u32 / 12, GIFT_WEAPON_ID as u32 % 12);
    let id = (cat << 10) | (idx << 15) | 0x0008_0000;
    if unsafe { mem_read32(ctx, weapon + 4) } & 0x000F_FC00 != id {
        return false;
    }
    let halves = |ctx: &mut Context, at: u32, want: &mut dyn Iterator<Item = u16>, n: u32| {
        (0..n).all(|i| unsafe { mem_read16(ctx, at + i * 2) } == want.next().unwrap_or(0))
    };
    halves(ctx, weapon + 8, &mut GIFT_STARS.into_iter(), 6)
        && halves(ctx, weapon + 20, &mut GIFT_SKILLS.into_iter(), 6)
        && halves(ctx, sender, &mut GIFT_SENDER.encode_utf16(), GIFT_SENDER.len() as u32 + 1)
}

// `fn_gem_hearts_cost` (`0x002E_6670` USA / `0x002E_6708` EUR / `0x002E_6574` JPN): `r0` points at
// a weapon pointer, the price comes back in `s0`. The gem list shows it, checks the player can
// afford it and charges it through here; shop and sell prices do not use it.
def_override!(fn override_002e6670<R: KiuRegion>(aot_ctx: *mut AotExecContext, orig_body: *const u8) {
    unsafe {
        let ctx = &mut (*aot_ctx).ctx;
        let holder = ctx.r[0];
        if valid_kiu_ptr_range(holder, 4) {
            let weapon = mem_read32(ctx, holder);
            if is_gift_gem_weapon(ctx, weapon) {
                vfp_set_s(ctx, 0, crate::streetpass::GIFT_HEARTS);
                return_to_lr(ctx);
                return;
            }
        }
        call_original(aot_ctx, orig_body, R::ADDRS.fn_gem_hearts_cost);
    }
});

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_60FPS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn land_steer_input_counts_steering_not_noise() {
        // Reticle or free camera movement past the threshold steers.
        assert!(land_camera_steer_input(MOUSE_LOOK, 0.6, 0.0, 0.0, 0.0));
        assert!(land_camera_steer_input(MOUSE_LOOK, 0.0, 0.0, -0.4, 0.4));
        assert!(land_camera_steer_input(MOUSE_LOOK_FREE, 0.0, 0.0, 3.0, 0.0));
        // Tiny drift / gyro noise and an idle mailbox do not.
        assert!(!land_camera_steer_input(MOUSE_LOOK, 0.1, -0.1, 0.05, 0.0));
        assert!(!land_camera_steer_input(MOUSE_LOOK, 0.0, 0.0, 0.0, 0.0));
        assert!(!land_camera_steer_input(MOUSE_LOOK, f32::NAN, f32::INFINITY, 0.0, 0.0));
        // Z-target / recenter commands steer, centering only the reticle does not.
        for mark in [MOUSE_LOOK_RECENTER, MOUSE_LOOK_HOLD, MOUSE_LOOK_CENTER] {
            assert!(land_camera_steer_input(mark, 0.0, 0.0, 0.0, 0.0));
        }
        assert!(!land_camera_steer_input(MOUSE_RETICLE_CENTER, 0.0, 0.0, 0.0, 0.0));
        // Flying (and anything that is not land aim) never steers the land camera.
        assert!(!land_camera_steer_input(MOUSE_AIM, 10.0, 0.0, 0.0, 0.0));
        assert!(!land_camera_steer_input(MOUSE_AIM_RECENTER, 0.0, 0.0, 0.0, 0.0));
        assert!(!land_camera_steer_input(0, 10.0, 10.0, 10.0, 10.0));
    }

    #[test]
    fn land_steer_holds_briefly_then_lets_go() {
        let _guard = TEST_60FPS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut ticks = step_land_steer_hold(0, true);
        assert_eq!(ticks, LAND_STEER_HOLD_TICKS);
        // A gap shorter than the hold keeps steering, input refills it.
        for _ in 0..LAND_STEER_HOLD_TICKS - 1 {
            ticks = step_land_steer_hold(ticks, false);
            assert!(ticks > 0);
        }
        ticks = step_land_steer_hold(ticks, true);
        assert_eq!(ticks, LAND_STEER_HOLD_TICKS);
        // Letting go ends steering after the hold so the game's own turns run again.
        for _ in 0..LAND_STEER_HOLD_TICKS {
            ticks = step_land_steer_hold(ticks, false);
        }
        assert_eq!(ticks, 0);
        assert_eq!(step_land_steer_hold(0, false), 0);
    }

    #[test]
    fn auto_turn_yields_only_to_a_steering_player() {
        // A turn holding a request gives way while the player steers.
        assert!(turn_yields_to_player(true, 7, 0, 1.0));
        // A turn whose request already expired (`u32::MAX`) but is still finishing
        // (`state == 1`) or fading out (`fade > 0.0`) also gives way when steering.
        assert!(turn_yields_to_player(true, u32::MAX, 1, 1.0));
        assert!(turn_yields_to_player(true, u32::MAX, 1, 0.0));
        assert!(turn_yields_to_player(true, u32::MAX, 2, 0.5));
        // Not without input, so an uninterrupted turn plays out as on hardware.
        assert!(!turn_yields_to_player(false, 7, 0, 1.0));
        assert!(!turn_yields_to_player(false, u32::MAX, 1, 1.0));
        assert!(!turn_yields_to_player(false, u32::MAX, 2, 0.5));
        // Idle module (no request, done, zero fade) needs no cancellation.
        assert!(!turn_yields_to_player(true, u32::MAX, 2, 0.0));
        assert!(!turn_yields_to_player(true, u32::MAX, 2, f32::NAN));
    }

    #[test]
    fn cancelled_turn_drops_only_matching_active_mode() {
        assert_eq!(cancelled_active_camera_mode(5, 5), Some(2));
        assert_eq!(cancelled_active_camera_mode(6, 6), Some(2));
        // Never disturb mode 4 (forced/scripted turns) or unrelated modes.
        assert_eq!(cancelled_active_camera_mode(4, 5), None);
        assert_eq!(cancelled_active_camera_mode(4, 6), None);
        assert_eq!(cancelled_active_camera_mode(2, 5), None);
        assert_eq!(cancelled_active_camera_mode(1, 6), None);
        assert_eq!(cancelled_active_camera_mode(CAM_MODE_AERIAL, CAM_MODE_AERIAL), Some(CAM_MODE_FREE));
        assert_eq!(cancelled_active_camera_mode(4, CAM_MODE_AERIAL), None);
    }

    #[test]
    fn sky_jump_camera_releases_on_steer_and_resets_on_landing() {
        // Uninterrupted Sky Jump leaves mode 8 alone so camera behaves like hardware.
        let mut released = step_aerial_camera_release(false, true, false);
        assert!(!released);
        assert!(!should_mark_land_cam_touch_active(false, released));

        // The first steering input mid-jump latches mode 8 release.
        released = step_aerial_camera_release(released, true, true);
        assert!(released);
        assert!(should_mark_land_cam_touch_active(true, released));

        // Holding aim steady mid-air (no active steering delta) keeps mode 8 yielded.
        released = step_aerial_camera_release(released, true, false);
        assert!(released);
        assert!(should_mark_land_cam_touch_active(false, released));

        // Landing (`mode8_enabled == false`) clears the latch immediately.
        released = step_aerial_camera_release(released, false, false);
        assert!(!released);
        assert!(!should_mark_land_cam_touch_active(false, released));

        // Steering on the ground still marks touch-active without latching aerial release.
        released = step_aerial_camera_release(released, false, true);
        assert!(!released);
        assert!(should_mark_land_cam_touch_active(true, released));
    }

    #[test]
    fn target_aspect_clamps_and_identifies_top_screen_only() {
        set_target_aspect(WIDE_16X10_ASPECT);
        assert!((target_aspect() - WIDE_16X10_ASPECT).abs() < 1e-6);
        set_target_aspect(WIDE_16X9_ASPECT);
        assert!((target_aspect() - WIDE_16X9_ASPECT).abs() < 1e-6);
        assert!(is_top_screen_aspect(WIDE_16X10_ASPECT));
        assert!(is_top_screen_aspect(CONSOLE_ASPECT));
        assert!(is_top_screen_aspect(WIDE_16X9_ASPECT));
        assert!(is_top_screen_aspect(WIDE_21X9_ASPECT));
        assert!(!is_top_screen_aspect(1.0), "1:1 shadow maps must never be widened");
        assert!(!is_top_screen_aspect(4.0 / 3.0), "4:3 bottom screen must never be widened");
        assert!(!is_top_screen_aspect(f32::NAN));
        assert!(!is_top_screen_aspect(0.0));

        set_target_aspect(0.5);
        assert!((target_aspect() - CONSOLE_ASPECT).abs() < 1e-6);
        set_target_aspect(f32::NAN);
        assert!((target_aspect() - CONSOLE_ASPECT).abs() < 1e-6);
        set_target_aspect(WIDE_21X9_ASPECT);
        assert!((target_aspect() - WIDE_21X9_ASPECT).abs() < 1e-6);
        // Restore default so other tests in the process stay isolated.
        set_target_aspect(CONSOLE_ASPECT);
    }

    #[test]
    fn valid_guest_ptr_accepts_camera_system_bss_and_heap() {
        assert!(valid_guest_ptr(0x00E1_452C), "CameraSystem in .bss must be accepted");
        assert!(valid_guest_ptr(0x0812_3450), "Heap pointer must be accepted");
        assert!(!valid_guest_ptr(0));
        assert!(!valid_guest_ptr(0x0010_0000), ".text is not mutable camera RAM");
        assert!(!valid_guest_ptr(0x0812_3452), "Unaligned pointer must be rejected");
    }

    #[test]
    fn ztarget_state_abi_size_is_16_bytes() {
        assert_eq!(std::mem::size_of::<ZTargetState>(), 16);
        assert_eq!(ZTargetState::default().locked_part, ZTARGET_NO_PART);
    }

    #[test]
    fn sprint_flick_override_classic_vs_dedicated_mode() {
        // Classic mode leaves native flick detection untouched.
        assert_eq!(sprint_flick_override_result(0, 1.0, 0.0), None);
        assert_eq!(sprint_flick_override_result(SPRINT_FLAG_TRIGGER_DASH, 1.0, 0.0), None);

        // Dedicated mode without trigger suppresses all flicks, even full stick deflection.
        assert_eq!(
            sprint_flick_override_result(SPRINT_FLAG_SUPPRESS_FLICK, 1.0, 0.0),
            Some((0, SPRINT_FLAG_SUPPRESS_FLICK))
        );
        assert_eq!(
            sprint_flick_override_result(SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_ACTIVE, 0.0, 1.0),
            Some((0, SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_ACTIVE))
        );

        // Dedicated mode with trigger + deflected stick emits native KIU flick bit (0x800)
        // and marks SPRINT_FLAG_CONSUMED while keeping TRIGGER_DASH set for all 60 Hz samples
        // within the current 30 Hz KIU tick.
        let ctrl = SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_TRIGGER_DASH | SPRINT_FLAG_ACTIVE;
        assert_eq!(
            sprint_flick_override_result(ctrl, 0.0, 1.0),
            Some((KIU_FLICK_BIT, ctrl | SPRINT_FLAG_CONSUMED))
        );

        // Dedicated mode with trigger while stick is neutral does NOT trigger or consume yet
        // (allows brief pre-move button press buffer to fire as soon as movement starts).
        assert_eq!(
            sprint_flick_override_result(ctrl, 0.05, 0.05),
            Some((0, ctrl))
        );
    }

    #[test]
    fn tap_dodge_land_decision_handles_direction_neutral_and_subsamples() {
        // Land: moving stick in Classic mode keeps held direction and injects flick.
        assert_eq!(
            tap_dodge_land_override_result(SPRINT_FLAG_TAP_DODGE, 0x04, -1.0, 0.0),
            Some((0x04 | KIU_FLICK_BIT, SPRINT_FLAG_TAP_DODGE | SPRINT_FLAG_TAP_DODGE_CONSUMED, false))
        );
        // Land: neutral stick in Dedicated mode requests backward lean + South bit.
        let ded = SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_TAP_DODGE;
        assert_eq!(
            tap_dodge_land_override_result(ded, 0x40, 0.0, 0.0),
            Some((KIU_FLICK_BIT | KIU_DIR_SOUTH_BIT, ded | SPRINT_FLAG_TAP_DODGE_CONSUMED, true))
        );
        // Second 60 Hz HID sub-sample in the same KIU tick must still emit the flick
        // so it does not wipe sub-sample #1's `[ctrl_state + 0x1C]` rising edge.
        assert_eq!(
            tap_dodge_land_override_result(ded | SPRINT_FLAG_TAP_DODGE_CONSUMED, 0x40, 0.0, 0.0),
            Some((KIU_FLICK_BIT | KIU_DIR_SOUTH_BIT, ded | SPRINT_FLAG_TAP_DODGE_CONSUMED, true))
        );
        // Land: no tap dodge flag -> None.
        assert_eq!(tap_dodge_land_override_result(0, 0, 1.0, 0.0), None);
    }

    #[test]
    fn should_exit_dash_to_walk_only_in_dedicated_mode_when_inactive() {
        assert!(!should_exit_dash_to_walk(0));
        assert!(!should_exit_dash_to_walk(SPRINT_FLAG_ACTIVE));
        assert!(should_exit_dash_to_walk(SPRINT_FLAG_SUPPRESS_FLICK));
        assert!(!should_exit_dash_to_walk(SPRINT_FLAG_SUPPRESS_FLICK | SPRINT_FLAG_ACTIVE));
    }

    #[test]
    fn override_tables_stay_in_sync_and_within_aot_slot_limit() {
        let usa_extra = [
            0x0029_97BC,
            0x0024_E040,
            0x0024_2360,
            0x002E_19D0,
            0x0020_71B8,
            0x0031_87E4,
            0x002E_14DC,
        ];
        let usa = overrides_for(KIU_USA_PROGRAM_ID, KIU_USA_TEXT_HASH);
        assert_eq!(usa.len(), 74);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS.len(), 67);
        assert!(
            usa.len() <= zakuro_aot::runtime::MAX_OVERRIDES,
            "zakuro-aot runtime supports at most {} override slots",
            zakuro_aot::runtime::MAX_OVERRIDES
        );
        for (i, &addr) in KIU_USA_OVERRIDE_ADDRS.iter().enumerate() {
            assert_eq!(usa[i].0, addr);
        }
        for (offset, &addr) in usa_extra.iter().enumerate() {
            assert_eq!(usa[67 + offset].0, addr);
        }
        let usa_set: std::collections::BTreeSet<u32> = usa.iter().map(|&(a, _)| a).collect();
        assert_eq!(usa_set.len(), usa.len(), "duplicate USA override addr");
        for (i, &(addr, _)) in usa.iter().enumerate() {
            assert_eq!(addr & 3, 0, "USA override addr {i} not 4-byte aligned");
        }

        let eur_extra = [
            0x0029_983C,
            0x0024_E044,
            0x0024_2364,
            0x002E_1A68,
            0x0020_7198,
            0x0031_887C,
            0x002E_1574,
        ];
        let eur = overrides_for(KIU_EUR_PROGRAM_ID, KIU_EUR_TEXT_HASH);
        assert_eq!(eur.len(), 74);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS.len(), 67);
        assert!(
            eur.len() <= zakuro_aot::runtime::MAX_OVERRIDES,
            "zakuro-aot runtime supports at most {} override slots",
            zakuro_aot::runtime::MAX_OVERRIDES
        );
        for (i, &addr) in KIU_EUR_OVERRIDE_ADDRS.iter().enumerate() {
            assert_eq!(eur[i].0, addr);
            assert_ne!(eur[i].0, usa[i].0);
        }
        for (offset, &addr) in eur_extra.iter().enumerate() {
            assert_eq!(eur[67 + offset].0, addr);
            assert_ne!(eur[67 + offset].0, usa[67 + offset].0);
        }
        let eur_set: std::collections::BTreeSet<u32> = eur.iter().map(|&(a, _)| a).collect();
        assert_eq!(eur_set.len(), eur.len(), "duplicate EUR override addr");
        for (i, &(addr, _)) in eur.iter().enumerate() {
            assert_eq!(addr & 3, 0, "EUR override addr {i} not 4-byte aligned");
        }

        let jpn = overrides_for(KIU_JPN_PROGRAM_ID, 0xDEAD_BEEF);
        assert_eq!(jpn.len(), 67);
        assert_eq!(jpn.len(), KIU_JPN_OVERRIDE_ADDRS.len());
        assert!(
            jpn.len() <= zakuro_aot::runtime::MAX_OVERRIDES,
            "zakuro-aot runtime supports at most {} override slots",
            zakuro_aot::runtime::MAX_OVERRIDES
        );
        let jpn_set: std::collections::BTreeSet<u32> = KIU_JPN_OVERRIDE_ADDRS.iter().copied().collect();
        assert_eq!(jpn_set.len(), KIU_JPN_OVERRIDE_ADDRS.len(), "duplicate JPN override addr");
        for (i, &(addr, _)) in jpn.iter().enumerate() {
            assert_eq!(addr, KIU_JPN_OVERRIDE_ADDRS[i]);
            assert_ne!(addr, KIU_USA_OVERRIDE_ADDRS[i]);
            assert_ne!(addr, KIU_EUR_OVERRIDE_ADDRS[i]);
            assert_eq!(addr & 3, 0, "JPN override addr {i} not 4-byte aligned");
        }

        assert!(overrides_for(KIU_EUR_PROGRAM_ID, 0x1234).is_empty());
        assert!(!aot_compile_options(KIU_USA_PROGRAM_ID).emit_vfp_vectors);
        assert!(!aot_compile_options(KIU_EUR_PROGRAM_ID).emit_vfp_vectors);
        assert!(!aot_compile_options(KIU_JPN_PROGRAM_ID).emit_vfp_vectors);
        assert!(aot_compile_options(0x0004_0000_0005_5D00).emit_vfp_vectors);
    }

    #[test]
    fn region_vtables_and_ram_globals_match_usa_and_eur_layouts() {
        assert_eq!(USA_ADDRS.air_reticle_vtable, 0x00CF_1B40);
        assert_eq!(USA_ADDRS.perspective_proj_vtable, 0x00D2_0080);
        assert_eq!(EUR_ADDRS.air_reticle_vtable, 0x00CF_1BE0);
        assert_eq!(EUR_ADDRS.perspective_proj_vtable, 0x00D2_0120);
        assert_eq!(JPN_ADDRS.air_reticle_vtable, 0x00CF_1A20);
        assert_eq!(JPN_ADDRS.perspective_proj_vtable, 0x00D1_FF60);
        assert_eq!(EUR_ADDRS.enemy_list_guard, USA_ADDRS.enemy_list_guard);
        assert_eq!(EUR_ADDRS.fighter_list_guard, USA_ADDRS.fighter_list_guard);
        assert_eq!(JPN_ADDRS.enemy_list_guard, JPN_ADDRS.bss(USA_ADDRS.enemy_list_guard));
        assert_eq!(JPN_ADDRS.fighter_list_guard, JPN_ADDRS.bss(USA_ADDRS.fighter_list_guard));
        assert_eq!(JPN_ADDRS.target_comp_key, JPN_ADDRS.bss(USA_ADDRS.target_comp_key));
        assert_eq!(JPN_ADDRS.menu_body_name_key, JPN_ADDRS.bss(USA_ADDRS.menu_body_name_key));
        assert_eq!(JPN_ADDRS.enemy_list_head, USA_ADDRS.enemy_list_head);
        assert_eq!(JPN_ADDRS.fighter_list_head, USA_ADDRS.fighter_list_head);
    }

    #[test]
    fn crosshair_pitch_offset_matches_kiu_formula() {
        // 60 deg vertical FOV, offset = +0.3 * half_fov -> ratio = +0.3 -> ~+9.83 deg (+0.1715 rad)
        let vfov_deg = 60.0_f32;
        let off_pos = crosshair_pitch_offset_from_fields(vfov_deg, 0.3 * (vfov_deg * 0.5), false);
        assert!((off_pos - (0.3 * (30.0_f32.to_radians()).tan()).atan()).abs() < 1e-5);
        assert!(off_pos > 0.16 && off_pos < 0.18);

        // Same angle in radians produces identical result
        let vfov_rad = vfov_deg.to_radians();
        let off_rad = crosshair_pitch_offset_from_fields(vfov_rad, 0.3 * (vfov_rad * 0.5), false);
        assert!((off_pos - off_rad).abs() < 1e-5);

        // Clamps above +0.3 and below -0.2, returns 0 when disabled
        let off_hi = crosshair_pitch_offset_from_fields(vfov_deg, 100.0, false);
        assert!((off_hi - off_pos).abs() < 1e-5);
        let off_lo = crosshair_pitch_offset_from_fields(vfov_deg, -100.0, false);
        assert!(off_lo < -0.10 && off_lo > -0.13);
        assert_eq!(crosshair_pitch_offset_from_fields(vfov_deg, 10.0, true), 0.0);
    }

    #[test]
    fn screen_right_vec_matches_negative_yaw_right_turn() {
        // At yaw = 0, cam_fwd = (0, 0, +1). Turning right decreases yaw -> x becomes negative.
        let (rx, rz) = screen_right_vec(0.0);
        assert!((rx - (-1.0)).abs() < 1e-6);
        assert!(rz.abs() < 1e-6);
        // At yaw = +pi/2, cam_fwd = (+1, 0, 0). Decreasing yaw moves toward +z.
        let (rx2, rz2) = screen_right_vec(PI_F * 0.5);
        assert!(rx2.abs() < 1e-6);
        assert!((rz2 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn land_aim_mailbox_matches_only_on_foot_look_marks() {
        for mark in [
            MOUSE_LOOK,
            MOUSE_LOOK_RECENTER,
            MOUSE_LOOK_HOLD,
            MOUSE_LOOK_CENTER,
            MOUSE_RETICLE_CENTER,
            MOUSE_LOOK_FREE,
        ] {
            assert!(is_land_aim_mailbox(mark), "expected land aim mark {mark:#010x} to match");
        }
        for mark in [0, MOUSE_AIM, MOUSE_AIM_RECENTER, 0xDEAD_BEEF] {
            assert!(
                !is_land_aim_mailbox(mark),
                "non-land mark {mark:#010x} must not force ground reticle-active flag"
            );
        }
    }

    #[test]
    fn force_reticle_active_flag_gates_on_mask_entity_mailbox_and_reticle_state() {
        // Normal on-foot mouse/controller aim (`MLK1` et al.) keeps bit 4 (`0x10`) set
        // when KIU attempts to clear it (`enable == 0`) because the touchscreen is up.
        for mark in [
            MOUSE_LOOK,
            MOUSE_LOOK_RECENTER,
            MOUSE_LOOK_HOLD,
            MOUSE_LOOK_CENTER,
            MOUSE_RETICLE_CENTER,
            MOUSE_LOOK_FREE,
        ] {
            assert!(should_force_reticle_active_flag(
                FIGHTER_FLAG_RETICLE_ACTIVE,
                0,
                mark,
                true,
                false,
                false,
            ));
        }

        // Already enabled (`enable != 0`): no rewrite needed.
        assert!(!should_force_reticle_active_flag(
            FIGHTER_FLAG_RETICLE_ACTIVE,
            1,
            MOUSE_LOOK,
            true,
            false,
            false,
        ));
        // Other fighter flag masks (`0x20`, `0x4000`) must never be altered.
        assert!(!should_force_reticle_active_flag(0x20, 0, MOUSE_LOOK, true, false, false));
        assert!(!should_force_reticle_active_flag(0x4000, 0, MOUSE_LOOK, true, false, false));
        // Non-Pit entities (AI fighters / Dark Pit / bots) must never be altered.
        assert!(!should_force_reticle_active_flag(
            FIGHTER_FLAG_RETICLE_ACTIVE,
            0,
            MOUSE_LOOK,
            false,
            false,
            false,
        ));
        // Native 3DS mode (`mark == 0`) and Air battles (`MAM1`) must not force the flag.
        assert!(!should_force_reticle_active_flag(
            FIGHTER_FLAG_RETICLE_ACTIVE,
            0,
            0,
            true,
            false,
            false,
        ));
        assert!(!should_force_reticle_active_flag(
            FIGHTER_FLAG_RETICLE_ACTIVE,
            0,
            MOUSE_AIM,
            true,
            false,
            false,
        ));
        // Respect KIU's own reticle-disabled (`+0xD5 != 0`) and input-suppressed (`+0x84 & 0x10`) guards.
        assert!(!should_force_reticle_active_flag(
            FIGHTER_FLAG_RETICLE_ACTIVE,
            0,
            MOUSE_LOOK,
            true,
            true,
            false,
        ));
        assert!(!should_force_reticle_active_flag(
            FIGHTER_FLAG_RETICLE_ACTIVE,
            0,
            MOUSE_LOOK,
            true,
            false,
            true,
        ));
    }

    #[test]
    fn land_camera_atomics_clamp_and_handle_non_finite() {
        let prev_dist = land_camera_distance();
        let prev_fov = land_fov_offset();

        set_land_camera_distance(2.5);
        assert!((land_camera_distance() - LAND_CAMERA_DISTANCE_MAX).abs() < 1e-6);
        set_land_camera_distance(0.1);
        assert!((land_camera_distance() - LAND_CAMERA_DISTANCE_MIN).abs() < 1e-6);
        set_land_camera_distance(f32::NAN);
        assert!((land_camera_distance() - 1.0).abs() < 1e-6);

        set_land_fov_offset(60.0);
        assert!((land_fov_offset() - LAND_FOV_OFFSET_MAX_DEG).abs() < 1e-6);
        set_land_fov_offset(-30.0);
        assert!((land_fov_offset() - LAND_FOV_OFFSET_MIN_DEG).abs() < 1e-6);
        set_land_fov_offset(f32::INFINITY);
        assert!((land_fov_offset() - 0.0).abs() < 1e-6);

        set_land_camera_distance(prev_dist);
        set_land_fov_offset(prev_fov);
    }

    #[test]
    fn land_camera_smoothing_snaps_on_first_tick_and_converges() {
        let _guard = TEST_60FPS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!((step_land_camera_smooth(0.0, 1.35, false, 0.002) - 1.35).abs() < 1e-6);
        assert!((step_land_camera_smooth(f32::NAN, 1.35, true, 0.002) - 1.35).abs() < 1e-6);
        let next = step_land_camera_smooth(1.0, 1.4, true, 0.002);
        assert!((next - 1.1).abs() < 1e-6);
        assert!((step_land_camera_smooth(1.399, 1.4, true, 0.002) - 1.4).abs() < 1e-6);
    }

    #[test]
    fn effective_land_camera_scales_dist_fov_and_preserves_scope_zoom() {
        let base_vfov = 45.0_f32.to_radians();
        let base_dist = 10.0;

        // Neutral defaults leave vanilla KIU untouched.
        assert_eq!(compute_effective_land_camera(base_dist, base_vfov, 1.0, 0.0, 0.0), (None, None));

        // Zoom out 150% + +15 deg FOV with no scope active.
        let (d, f) = compute_effective_land_camera(base_dist, base_vfov, 1.5, 15.0, 0.0);
        assert!((d.unwrap() - 15.0).abs() < 1e-5);
        assert!((f.unwrap() - 60.0_f32.to_radians()).abs() < 1e-5);

        // Staff scope halfway in (scope_t = 0.5) attenuates both offsets by half.
        let (d_half, f_half) = compute_effective_land_camera(base_dist, base_vfov, 1.5, 15.0, 0.5);
        assert!((d_half.unwrap() - 12.5).abs() < 1e-5);
        assert!((f_half.unwrap() - 52.5_f32.to_radians()).abs() < 1e-5);

        // Full sniper scope (scope_t = 1.0) disables both modifications cleanly.
        assert_eq!(compute_effective_land_camera(base_dist, base_vfov, 1.5, 15.0, 1.0), (None, None));

        // Output clamps cleanly to safe physical limits.
        let (d_hi, f_hi) = compute_effective_land_camera(90.0, 75.0_f32.to_radians(), 1.75, 30.0, 0.0);
        assert!((d_hi.unwrap() - LAND_DIST_MAX_UNITS).abs() < 1e-5);
        assert!((f_hi.unwrap() - LAND_VFOV_MAX_RAD).abs() < 1e-5);
        let (d_lo, f_lo) = compute_effective_land_camera(2.0, 28.0_f32.to_radians(), 0.75, -10.0, 0.0);
        assert!((d_lo.unwrap() - LAND_DIST_MIN_UNITS).abs() < 1e-5);
        assert!((f_lo.unwrap() - LAND_VFOV_MIN_RAD).abs() < 1e-5);
    }

    #[test]
    fn plugin_state_keeps_ztarget_and_camera_smooth_disjoint() {
        let mut ps = default_plugin_state();
        unsafe {
            let cs = cam_smooth_state(&mut ps);
            cs.dist_scale = 1.45;
            cs.fov_offset_deg = 12.0;
            cs.initialized = 1;

            *zstate(&mut ps) = ZTargetState {
                locked_entity: 0xDEAD_BEEF,
                active: 1,
                locked_on: 1,
                lost_ticks: 2,
                locked_part: 3,
                snap_ticks: 5,
                switch_cd: 4,
                _pad: 0,
                fallback_yaw: 1.25,
            };
            *zstate(&mut ps) = ZTargetState::default();

            let cs_after = cam_smooth_state(&mut ps);
            assert!((cs_after.dist_scale - 1.45).abs() < 1e-6);
            assert!((cs_after.fov_offset_deg - 12.0).abs() < 1e-6);
            assert_eq!(cs_after.initialized, 1);
        }
    }

    #[test]
    fn reticle_transform_addrs_match_usa_and_eur() {
        assert_eq!(USA_ADDRS.fn_reticle_visual_transform, 0x007C_4854);
        assert_eq!(EUR_ADDRS.fn_reticle_visual_transform, 0x007C_49EC);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[11], 0x007C_4854);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[11], 0x007C_49EC);
    }

    #[test]
    fn reticle_scale_atomics_clamp_and_handle_non_finite() {
        let prev = reticle_scale();

        set_reticle_scale(2.5);
        assert!((reticle_scale() - RETICLE_SCALE_MAX).abs() < 1e-6);
        set_reticle_scale(0.1);
        assert!((reticle_scale() - RETICLE_SCALE_MIN).abs() < 1e-6);
        set_reticle_scale(1.25);
        assert!((reticle_scale() - 1.25).abs() < 1e-6);
        set_reticle_scale(f32::NAN);
        assert!((reticle_scale() - 1.0).abs() < 1e-6);
        set_reticle_scale(f32::INFINITY);
        assert!((reticle_scale() - 1.0).abs() < 1e-6);

        set_reticle_scale(prev);
    }

    #[test]
    fn scale_reticle_world_scale_scales_positive_and_rejects_invalid() {
        assert!((scale_reticle_world_scale(4.0, 1.5).unwrap() - 6.0).abs() < 1e-6);
        assert!((scale_reticle_world_scale(2.0, 0.5).unwrap() - 1.0).abs() < 1e-6);
        assert_eq!(scale_reticle_world_scale(0.0, 1.5), None);
        assert_eq!(scale_reticle_world_scale(-1.0, 1.5), None);
        assert_eq!(scale_reticle_world_scale(4.0, 0.0), None);
        assert_eq!(scale_reticle_world_scale(f32::NAN, 1.5), None);
        assert_eq!(scale_reticle_world_scale(4.0, f32::INFINITY), None);
        assert_eq!(scale_reticle_world_scale(f32::MAX, 2.0), None);
    }

    #[test]
    fn air_barrel_roll_addrs_match_usa_and_eur() {
        assert_eq!(USA_ADDRS.fn_air_barrel_roll, 0x004E_3774);
        assert_eq!(EUR_ADDRS.fn_air_barrel_roll, 0x004E_3844);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[12], 0x004E_3774);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[12], 0x004E_3844);
    }

    #[test]
    fn air_barrel_roll_decision_handles_direction_cooldown_velocity_and_consumption() {
        let suppress = SPRINT_FLAG_AIR_SUPPRESS_ROLL;
        let trig = suppress | SPRINT_FLAG_AIR_TRIGGER_ROLL;
        let consumed = trig | SPRINT_FLAG_AIR_ROLL_CONSUMED;

        // Without suppress flag, never overrides.
        assert_eq!(air_barrel_roll_override_decision(0, 1.0, 0.0, (-1.0, 0.0), 0.0, 1.0, 0.0, 0.0), (0, 0, None));

        // Suppress only (no button press) suppresses native roll.
        assert_eq!(
            air_barrel_roll_override_decision(suppress, 1.0, 0.0, (-1.0, 0.0), 0.0, 1.0, 0.0, 0.0),
            (KIU_AIR_ROLL_NONE, suppress, None)
        );

        // Holding Right / Up-Right triggers Roll Right (2) and marks consumed.
        assert_eq!(
            air_barrel_roll_override_decision(trig, 1.0, 0.0, (-1.0, 0.0), 0.0, 10.0, 0.0, 0.0),
            (KIU_AIR_ROLL_RIGHT, consumed, None)
        );
        assert_eq!(
            air_barrel_roll_override_decision(trig, 0.5, -0.5, (-1.0, 0.0), 0.0, 5.0, 5.0, 0.0),
            (KIU_AIR_ROLL_RIGHT, consumed, None)
        );

        // Holding Left / Down-Left / pure Up triggers Roll Left (1) and marks consumed.
        assert_eq!(
            air_barrel_roll_override_decision(trig, -1.0, 0.0, (1.0, 0.0), 0.0, -10.0, 0.0, 0.0),
            (KIU_AIR_ROLL_LEFT, consumed, None)
        );
        assert_eq!(
            air_barrel_roll_override_decision(trig, 0.0, -1.0, (1.0, 0.0), 0.0, 0.0, 10.0, 0.0),
            (KIU_AIR_ROLL_LEFT, consumed, None)
        );

        // Repeated calls while the short host trigger buffer is active (e.g. non-rolling
        // Air shoot/charge states or duplicate sub-samples) keep emitting roll_cmd so
        // `StAirShootWait` / `StGlide` never misses the press.
        assert_eq!(
            air_barrel_roll_override_decision(consumed, 1.0, 0.0, (-1.0, 0.0), 0.0, 10.0, 0.0, 0.0),
            (KIU_AIR_ROLL_RIGHT, consumed, None)
        );

        // Native cooldown > 0 blocks trigger without consuming (allows buffered press).
        assert_eq!(
            air_barrel_roll_override_decision(trig, 1.0, 0.0, (-1.0, 0.0), 5.0, 10.0, 0.0, 0.0),
            (KIU_AIR_ROLL_NONE, trig, None)
        );

        // Neutral stick falls back to last_dir and seeds velocity so pressing Shift while
        // hovering straight still barrel-rolls safely without dividing by zero.
        assert_eq!(
            air_barrel_roll_override_decision(trig, 0.05, 0.05, (-1.0, 0.0), 0.0, 1.0, 0.0, 0.0),
            (KIU_AIR_ROLL_LEFT, consumed, Some((-1.0, 0.0)))
        );
        // Zero glide velocity (e.g. pinned at screen edge) seeds normalized stick direction.
        assert_eq!(
            air_barrel_roll_override_decision(trig, 1.0, 0.0, (-1.0, 0.0), 0.0, 0.0, 0.0, 0.0),
            (KIU_AIR_ROLL_RIGHT, consumed, Some((1.0, 0.0)))
        );
    }

    #[test]
    fn classic_4x3_aspect_tracks_top_cameras_without_affecting_bottom_4x3_cameras() {
        let prev = target_aspect();
        set_target_aspect(CLASSIC_4X3_ASPECT);
        assert!((target_aspect() - CLASSIC_4X3_ASPECT).abs() < 1e-6);

        let top_cam = 0x08AB_0100;
        let bottom_cam = 0x08AB_0200;
        let shadow_cam = 0x08AB_0300;

        // Fresh bottom-screen 4:3 camera and 1:1 shadow camera are NEVER matched.
        assert!(!is_top_screen_camera_aspect(bottom_cam, CLASSIC_4X3_ASPECT));
        assert!(!is_top_screen_camera_aspect(shadow_cam, 1.0));

        // Top-screen camera initially arrives at 5:3, gets registered, then keeps matching
        // after switching to 4:3 and later back to 16:9.
        assert!(is_top_screen_camera_aspect(top_cam, CONSOLE_ASPECT));
        assert!(is_top_screen_camera_aspect(top_cam, CLASSIC_4X3_ASPECT));
        set_target_aspect(WIDE_16X9_ASPECT);
        assert!(is_top_screen_camera_aspect(top_cam, CLASSIC_4X3_ASPECT));
        assert!(!is_top_screen_camera_aspect(bottom_cam, CLASSIC_4X3_ASPECT));

        set_target_aspect(prev);
    }

    #[test]
    fn reposition_dash_lock_on_only_gates_st_around_behind_active_z_lock() {
        let prev = reposition_dash_lock_on_only();
        set_reposition_dash_lock_on_only(false);
        assert!(!reposition_dash_lock_on_only());
        set_reposition_dash_lock_on_only(true);
        assert!(reposition_dash_lock_on_only());

        // Default (lock_on_only = false): enabled on land aim regardless of lock-on.
        assert!(should_force_reticle_active_flag_for_lock_on(
            FIGHTER_FLAG_RETICLE_ACTIVE,
            0,
            MOUSE_LOOK,
            true,
            false,
            false,
            false,
            false,
        ));
        // Lock-on only enabled: blocked without active Z-target lock, allowed when locked on.
        assert!(!should_force_reticle_active_flag_for_lock_on(
            FIGHTER_FLAG_RETICLE_ACTIVE,
            0,
            MOUSE_LOOK,
            true,
            false,
            false,
            true,
            false,
        ));
        assert!(should_force_reticle_active_flag_for_lock_on(
            FIGHTER_FLAG_RETICLE_ACTIVE,
            0,
            MOUSE_LOOK_HOLD,
            true,
            false,
            false,
            true,
            true,
        ));
        // Even with lock-on active, disabled or suppressed reticle still blocks it.
        assert!(!should_force_reticle_active_flag_for_lock_on(
            FIGHTER_FLAG_RETICLE_ACTIVE,
            0,
            MOUSE_LOOK_HOLD,
            true,
            true,
            false,
            true,
            true,
        ));
        assert!(!should_force_reticle_active_flag_for_lock_on(
            FIGHTER_FLAG_RETICLE_ACTIVE,
            0,
            MOUSE_LOOK_HOLD,
            true,
            false,
            true,
            true,
            true,
        ));

        set_reposition_dash_lock_on_only(prev);
    }

    #[test]
    fn enforce_canonical_kiu_controls_overrides_non_default_in_game_presets() {
        let mut backing = vec![0u8; 0x1000];
        let mut pages = vec![std::ptr::null_mut::<u8>(); 1 << 20];
        let base_vaddr: u32 = 0x0800_0000;
        let page_idx = (base_vaddr >> 12) as usize;
        pages[page_idx] = backing.as_mut_ptr();

        let mut ctx: Context = unsafe { std::mem::zeroed() };
        ctx.read_pages = pages.as_ptr();
        ctx.write_pages = pages.as_ptr();

        let ctrl_state = base_vaddr + 0x100;
        // Seed PlayerInput with issue #34's exact D-Pad reticle preset (`01.SAV @ 0x001AC`:
        // L=18 Recenter, A=13 Fire, B=14 Use Power, D-Pad=26/Reticle, reticle_mode=1)
        // and Left-Handed ABXY preset on air table (`move_mode=1`).
        let broken_dpad_reticle: [u8; 12] = [16, 14, 13, 17, 18, 13, 24, 25, 26, 26, 26, 26];
        let broken_left_handed: [u8; 12] = [26, 26, 26, 26, 18, 13, 24, 25, 17, 14, 16, 15];
        for (i, &b) in broken_dpad_reticle.iter().enumerate() {
            backing[0x100 + i] = b;
        }
        for (i, &b) in broken_left_handed.iter().enumerate() {
            backing[0x100 + 12 + i] = b;
        }
        // Adjacent held-bits word at +0x18 and trailing bytes must remain untouched.
        backing[0x118..0x11C].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        backing[0x100 + 0x1A8] = 1; // move_mode = ABXY
        backing[0x100 + 0x1A9] = 1; // reticle_mode = D-Pad
        backing[0x100 + 0x1AA] = 0x77;

        unsafe {
            // Null / out-of-range pointers are safe no-ops.
            enforce_canonical_kiu_controls(&mut ctx, 0);
            enforce_canonical_kiu_controls(&mut ctx, 0xFFFF_0000);
            // Valid PlayerInput is rewritten to canonical Right-Handed Touch Screen.
            enforce_canonical_kiu_controls(&mut ctx, ctrl_state);
        }

        assert_eq!(&backing[0x100..0x10C], &KIU_CANONICAL_KEY_TABLE_BYTES);
        assert_eq!(&backing[0x10C..0x118], &KIU_CANONICAL_KEY_TABLE_BYTES);
        assert_eq!(backing[0x100 + 0x1A8], 0, "move_mode must be Circle Pad (0)");
        assert_eq!(backing[0x100 + 0x1A9], 0, "reticle_mode must be Touch Screen (0)");
        assert_eq!(
            u32::from_le_bytes(backing[0x118..0x11C].try_into().unwrap()),
            0xDEAD_BEEF,
            "held_bits at +0x18 must not be disturbed"
        );
        assert_eq!(backing[0x100 + 0x1AA], 0x77, "trailing byte at +0x1AA must not be disturbed");
    }

    #[test]
    fn menu_hover_override_addrs_match_usa_and_eur() {
        assert_eq!(KIU_USA_OVERRIDE_ADDRS.len(), 67);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS.len(), 67);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[13], 0x0060_DC7C);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[13], 0x0060_DDC8);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[14], 0x0072_26C4);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[14], 0x0072_285C);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[15], 0x00A3_95E0);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[15], 0x00A3_9864);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[16], 0x007C_D5E0);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[16], 0x007C_D778);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[17], 0x006F_0C94);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[17], 0x006F_0DE0);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[18], 0x002D_C310);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[18], 0x002D_C3A8);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[19], 0x002D_8BE4);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[19], 0x002D_8C7C);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[20], 0x0031_7558);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[20], 0x0031_75F0);
        assert_eq!(USA_ADDRS.fn_menu_raycast + 0x284, EUR_ADDRS.fn_menu_raycast);
        assert_eq!(USA_ADDRS.fn_menu_dispatch_down + 0x284, EUR_ADDRS.fn_menu_dispatch_down);
        assert_eq!(USA_ADDRS.menu_body_name_key, EUR_ADDRS.menu_body_name_key);
    }

    #[test]
    fn fighter_marker_entry_rewrite_strips_teammate_brackets_and_recolors_distant_enemies() {
        let make_batch = || {
            let mut entries = [[0u32; 14]; 11];
            for (i, e) in entries.iter_mut().enumerate() {
                e[0] = 100 + i as u32;
                e[10] = 0xAA_14_28_FA; // Red ABGR at +0x28
            }
            entries[10][10] = 0xAA_1C_50_FF; // Enemy red-orange name foreground
            entries
        };

        // Teammate with name (11 -> 6: icon, hp bar, 4 name quads with white foreground).
        let mut tm = make_batch();
        assert_eq!(rewrite_fighter_marker_entries(&mut tm, MARKER_OVERRIDE_TEAMMATE), 6);
        assert_eq!(tm[0][0], 101); // Weapon icon
        assert_eq!(tm[1][0], 102); // Team-colored HP bar
        assert_eq!(tm[2][0], 107); // Name shadow 0
        assert_eq!(tm[5][0], 110); // Name foreground
        assert_eq!(tm[5][10], 0xAA_FF_FF_FF);

        // Teammate without name yet (7 -> 2: icon, hp bar).
        let mut tm_no_name = make_batch();
        assert_eq!(rewrite_fighter_marker_entries(&mut tm_no_name[..7], MARKER_OVERRIDE_TEAMMATE), 2);
        assert_eq!(tm_no_name[0][0], 101);
        assert_eq!(tm_no_name[1][0], 102);

        // Out-of-range enemy (11 -> 10: drops diamond, keeps icon + hp + 4 green brackets + red name).
        let mut oor = make_batch();
        assert_eq!(rewrite_fighter_marker_entries(&mut oor, MARKER_OVERRIDE_OUT_OF_RANGE_ENEMY), 10);
        assert_eq!(oor[0][0], 101); // Weapon icon
        assert_eq!(oor[1][0], 102); // Enemy HP bar
        for i in 2..6 {
            assert_eq!(oor[i][0], 101 + i as u32);
            assert_eq!(oor[i][10], 0xAA_77_F0_7C); // Vanilla out-of-range green
        }
        assert_eq!(oor[9][0], 110);
        assert_eq!(oor[9][10], 0xAA_1C_50_FF); // Enemy red name preserved
    }

    #[test]
    fn pause_hover_should_inject_respects_stationary_cursor_pad_click_and_slider_drag() {
        let hover = MenuHoverMailbox {
            x: 160,
            y: 130,
            active: true,
            clicking: false,
            frontend_safe: false,
            seq: 5,
        };
        assert!(pause_hover_should_inject(hover, 4, 0, 0, -1, false));
        assert!(!pause_hover_should_inject(hover, 5, 0, 0, -1, false));
        assert!(!pause_hover_should_inject(hover, 4, 1, 0, -1, false));
        assert!(!pause_hover_should_inject(hover, 4, 0, 1, -1, false));
        assert!(!pause_hover_should_inject(
            MenuHoverMailbox { clicking: true, ..hover },
            4,
            0,
            0,
            -1,
            false
        ));
        assert!(!pause_hover_should_inject(hover, 4, 0, 0, 2, false));
        assert!(!pause_hover_should_inject(hover, 4, 0, 0, -1, true));
        assert!(!pause_hover_should_inject(MenuHoverMailbox::default(), 0, 0, 0, -1, false));
    }

    #[test]
    fn dialog_hover_hit_index_matches_inclusive_hitboxes_and_rejects_empty_space() {
        let boxes = [(30i16, 145i16, 140i16, 190i16), (175, 290, 140, 190)];
        assert_eq!(dialog_hover_hit_index(95, 165, &boxes), Some(0));
        assert_eq!(dialog_hover_hit_index(30, 140, &boxes), Some(0));
        assert_eq!(dialog_hover_hit_index(225, 165, &boxes), Some(1));
        assert_eq!(dialog_hover_hit_index(290, 190, &boxes), Some(1));
        assert_eq!(dialog_hover_hit_index(160, 165, &boxes), None);
        assert_eq!(dialog_hover_hit_index(100, 60, &boxes), None);
    }

    #[test]
    fn frontend_hover_target_filter_blocks_single_click_widgets_and_allows_focusable_buttons() {
        assert!(is_safe_frontend_hover_target("book_01", "Book01", 95, 125));
        assert!(is_safe_frontend_hover_target("SinglePlay", "BL_B0000", 115, 45));
        assert!(is_safe_frontend_hover_target("StartMission", "BL_B0000", 160, 185));
        assert!(is_safe_frontend_hover_target("Alter", "BL_B0000", 270, 130));
        assert!(is_safe_frontend_hover_target("BtThumbnail", "ML_B0002", 160, 165));
        assert!(is_safe_frontend_hover_target("WpnBt120", "BL_B0001", 140, 76));

        assert!(!is_safe_frontend_hover_target("Return", "BackN", 18, 220));
        assert!(!is_safe_frontend_hover_target("return", "BL_B0000", 20, 220));
        assert!(!is_safe_frontend_hover_target("BtScrBar", "BL_B0000", 110, 228));
        assert!(!is_safe_frontend_hover_target("WpnPage122", "allow01", 130, 224));
        assert!(!is_safe_frontend_hover_target("OptionToggle", "nh_ON", 180, 90));
        assert!(!is_safe_frontend_hover_target("OptionToggle", "nh_OFF", 220, 90));
        assert!(!is_safe_frontend_hover_target(
            "MenuEquip02BottomSingleClickButton",
            "BL_B0000",
            160,
            210
        ));
        assert!(!is_safe_frontend_hover_target("", "", 160, 120));

        assert!(!is_safe_frontend_hover_target("WpnBt120", "BL_B0001", 40, 76));
        assert!(!is_safe_frontend_hover_target("WpnBt120", "BL_B0001", 282, 76));
        assert!(!is_safe_frontend_hover_target("WpnBt120", "BL_B0001", 140, 14));

        assert_ne!(
            frontend_hover_target_key(0x1405_2C90, 53, "WpnBt120", 52),
            frontend_hover_target_key(0x1405_2C90, 53, "WpnBt120", 76)
        );
        assert_eq!(
            frontend_hover_target_key(0x1404_3758, 1, "SinglePlay", 40),
            frontend_hover_target_key(0x1404_3758, 1, "SinglePlay", 55)
        );
    }

    #[test]
    fn file_select_book_hover_never_dispatches_on_already_focused_or_unknown_slot() {
        assert_eq!(file_select_book_slot("book_01", "Book01"), Some(0));
        assert_eq!(file_select_book_slot("book_02", "BL_B0000"), Some(1));
        assert_eq!(file_select_book_slot("", "Book03"), Some(2));
        assert_eq!(file_select_book_slot("SinglePlay", "BL_B0000"), None);

        // Already-focused book or unknown slot must be blocked so hover never opens the file.
        assert!(!file_select_book_hover_safe(0, 0));
        assert!(!file_select_book_hover_safe(1, 1));
        assert!(!file_select_book_hover_safe(2, 2));
        assert!(!file_select_book_hover_safe(0, u8::MAX));

        // Moving hover onto a *different* save book is safe (focuses it without opening).
        assert!(file_select_book_hover_safe(1, 0));
        assert!(file_select_book_hover_safe(2, 0));
        assert!(file_select_book_hover_safe(0, 2));
    }

    #[test]
    fn file_select_delete_eligibility_gates_on_idle_populated_slot() {
        assert_eq!(file_select_slot_can_delete(0, 0x00, 0, true), Some(0));
        assert_eq!(file_select_slot_can_delete(0, 0x00, 1, true), Some(1));
        assert_eq!(file_select_slot_can_delete(0, 0x00, 2, true), Some(2));
        // Empty slot or out-of-range slot never offers delete.
        assert_eq!(file_select_slot_can_delete(0, 0x00, 0, false), None);
        assert_eq!(file_select_slot_can_delete(0, 0x00, 3, true), None);
        // Active confirmation dialog / delete state machine hides the button.
        assert_eq!(file_select_slot_can_delete(1, 0x00, 0, true), None);
        assert_eq!(file_select_slot_can_delete(3, 0x00, 0, true), None);
        // Opening/transitioning a save file (`flags & 0x42 != 0`) hides the button.
        assert_eq!(file_select_slot_can_delete(0, 0x02, 0, true), None);
        assert_eq!(file_select_slot_can_delete(0, 0x40, 0, true), None);
    }

    #[test]
    fn native_60fps_and_crash_guard_override_tables_unique_and_within_limit() {
        use std::collections::BTreeSet;
        assert_eq!(KIU_USA_OVERRIDE_ADDRS.len(), 67);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS.len(), 67);
        assert!(KIU_USA_OVERRIDE_ADDRS.len() <= zakuro_aot::runtime::MAX_OVERRIDES);
        assert!(KIU_EUR_OVERRIDE_ADDRS.len() <= zakuro_aot::runtime::MAX_OVERRIDES);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[44], 0x0030_11BC);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[44], 0x0030_1254);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[45], 0x0033_7FD0);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[45], 0x0033_8068);

        let usa_set: BTreeSet<u32> = KIU_USA_OVERRIDE_ADDRS.iter().copied().collect();
        let eur_set: BTreeSet<u32> = KIU_EUR_OVERRIDE_ADDRS.iter().copied().collect();
        assert_eq!(usa_set.len(), KIU_USA_OVERRIDE_ADDRS.len(), "duplicate USA override addr");
        assert_eq!(eur_set.len(), KIU_EUR_OVERRIDE_ADDRS.len(), "duplicate EUR override addr");

        // Spot-check all 23 native 60 FPS & crash-guard USA/EUR override addresses.
        let expected: [(usize, u32, u32); 23] = [
            (21, 0x0048_A794, 0x0048_A82C),
            (22, 0x0091_038C, 0x0091_0524),
            (23, 0x0091_041C, 0x0091_05B4),
            (24, 0x0091_669C, 0x0091_6834),
            (25, 0x0060_7A4C, 0x0060_7B98),
            (26, 0x0082_8E34, 0x0082_8FCC),
            (27, 0x0057_A98C, 0x0057_AA5C),
            (28, 0x0048_C578, 0x0048_C610),
            (29, 0x008F_FB4C, 0x008F_FCE4),
            (30, 0x0092_9C38, 0x0092_9DD0),
            (31, 0x004D_46B4, 0x004D_474C),
            (32, 0x004D_4B04, 0x004D_4B9C),
            (33, 0x0061_FFFC, 0x0062_0148),
            (34, 0x003E_5CD4, 0x003E_5D6C),
            (35, 0x007F_F96C, 0x007F_FB04),
            (36, 0x00A2_8D10, 0x00A2_8F94),
            (37, 0x00A2_8FCC, 0x00A2_9250),
            (38, 0x007C_5E24, 0x007C_5FBC),
            (39, 0x0056_45D8, 0x0056_46A8),
            (40, 0x0092_AA2C, 0x0092_ABC4),
            (41, 0x0011_0CA4, 0x0011_0CC0),
            (42, 0x002D_BFA8, 0x002D_C040),
            (43, 0x002D_8DCC, 0x002D_8E64),
        ];
        for (idx, usa_addr, eur_addr) in expected {
            assert_eq!(KIU_USA_OVERRIDE_ADDRS[idx], usa_addr, "USA idx {idx}");
            assert_eq!(KIU_EUR_OVERRIDE_ADDRS[idx], eur_addr, "EUR idx {idx}");
        }
        assert_eq!(USA_ADDRS.wait296_vtable, 0x00D0_C9D0);
        assert_eq!(EUR_ADDRS.wait296_vtable, 0x00D0_CA70);
        assert_eq!(USA_ADDRS.fade296_vtable, 0x00D0_C8E0);
        assert_eq!(EUR_ADDRS.fade296_vtable, 0x00D0_C980);
        let v643_expected: [(usize, u32, u32); 8] = [
            (54, 0x007E_21F4, 0x007E_238C),
            (55, 0x007F_CB88, 0x007F_CD20),
            (56, 0x007F_DC00, 0x007F_DD98),
            (57, 0x0050_38C0, 0x0050_3990),
            (58, 0x0092_8A90, 0x0092_8C28),
            (59, 0x0092_8D14, 0x0092_8EAC),
            (60, 0x0046_E8DC, 0x0046_E974),
            (61, 0x0041_7C70, 0x0041_7D08),
        ];
        for (idx, usa_addr, eur_addr) in v643_expected {
            assert_eq!(KIU_USA_OVERRIDE_ADDRS[idx], usa_addr, "USA v643 idx {idx}");
            assert_eq!(KIU_EUR_OVERRIDE_ADDRS[idx], eur_addr, "EUR v643 idx {idx}");
        }
        assert_eq!(USA_ADDRS.actor_type_vtable, 0x00CA_046C);
        assert_eq!(EUR_ADDRS.actor_type_vtable, 0x00CA_046C);
        assert_eq!(JPN_ADDRS.actor_type_vtable, 0);
        assert_eq!(USA_ADDRS.together_pose_lr, 0x0082_3BF8);
        assert_eq!(EUR_ADDRS.together_pose_lr, 0x0082_3D90);
        assert_eq!(JPN_ADDRS.together_pose_lr, 0x0082_3A70);
    }

    #[test]
    fn weapon_cadence_boundary360_covers_strict_idle_and_special_floats() {
        // Inactive (30 FPS) returns exact input bits untouched.
        let one_tenth = 0.1_f32.to_bits();
        assert_eq!(boundary360(one_tenth, false, false, false), one_tenth);
        assert_eq!(boundary360(one_tenth, true, true, false), one_tenth);

        // Zero, negative, +Inf, and NaN pass through unmodified.
        for special in [0.0_f32.to_bits(), (-0.5_f32).to_bits(), f32::INFINITY.to_bits(), f32::NAN.to_bits()] {
            assert_eq!(boundary360(special, false, false, true), special);
            assert_eq!(boundary360(special, true, true, true), special);
        }

        // Non-strict active (interval): target = 3 * (1/30) = 0.1s takes 3 native 30 Hz ticks -> 3*(1/30) - 1e-6.
        let non_strict = f32::from_bits(boundary360((1.0_f32 / 30.0_f32).to_bits(), false, false, true));
        assert!((non_strict - (1.0_f32 / 30.0_f32 - 1e-6)).abs() < 1e-7);

        // Strict active (reload): elapsed <= target requires one extra tick when target == 1/30 exactly.
        let strict_active = f32::from_bits(boundary360((1.0_f32 / 30.0_f32).to_bits(), true, false, true));
        assert!((strict_active - (2.0_f32 / 30.0_f32 - 1e-6)).abs() < 1e-7);

        // Idle uses 3x step (1/10s per 30 Hz tick): target = 0.05s finishes in 1 tick -> 0.1 - 1e-6.
        let strict_idle = f32::from_bits(boundary360(0.05_f32.to_bits(), true, true, true));
        assert!((strict_idle - (0.1_f32 - 1e-6)).abs() < 1e-7);

        // Pathological huge target (>= 3600 ticks) returns original bits.
        let huge = 500.0_f32.to_bits();
        assert_eq!(boundary360(huge, false, false, true), huge);
    }

    #[test]
    fn enemy_cadence355_quantizes_to_30hz_and_carries_finite_negative_overshoot() {
        // Exact 30 Hz boundary (1/30): strict left >= 0 countdown executes 2 ticks -> 2/30s.
        let q = f32::from_bits(cadence355((1.0_f32 / 30.0_f32).to_bits()));
        assert!((q - 2.0_f32 / 30.0_f32).abs() < 1e-7);

        // Half-step 0.01s finishes in 1 tick -> 1/30s.
        let q1 = f32::from_bits(cadence355(0.01_f32.to_bits()));
        assert!((q1 - 1.0_f32 / 30.0_f32).abs() < 1e-7);

        // Overshoot carry subtracts finite negative remainder.
        let with_overshoot = f32::from_bits(enemy_reset_cadence355(
            (1.0_f32 / 30.0_f32).to_bits(),
            (-0.01_f32).to_bits(),
        ));
        assert!((with_overshoot - (2.0_f32 / 30.0_f32 - 0.01_f32)).abs() < 1e-7);

        // Large negative overshoot clamps cleanly to 0.0 rather than going negative.
        let clamped = f32::from_bits(enemy_reset_cadence355(
            0.01_f32.to_bits(),
            (-5.0_f32).to_bits(),
        ));
        assert_eq!(clamped, 0.0_f32);

        // Non-negative, -Inf, or -NaN overshoot is ignored.
        let base = enemy_reset_cadence355(0.05_f32.to_bits(), 0.0_f32.to_bits());
        assert_eq!(enemy_reset_cadence355(0.05_f32.to_bits(), 0.5_f32.to_bits()), base);
        assert_eq!(enemy_reset_cadence355(0.05_f32.to_bits(), f32::NEG_INFINITY.to_bits()), base);
        assert_eq!(enemy_reset_cadence355(0.05_f32.to_bits(), 0xFFC0_0000), base);
    }

    #[test]
    fn scheduler_queue_conservation_preserves_vblank_units_and_guards_overflow() {
        // 30 -> 60: 3 updates at 30 Hz + 1 remainder = 7 vblank units -> 7 updates at 60 Hz, rem 0.
        assert_eq!(convert_scheduler_queue(false, true, 3, 1), Some((7, 0)));
        // 60 -> 30 (odd): 7 updates at 60 Hz -> 3 updates at 30 Hz, rem 1.
        assert_eq!(convert_scheduler_queue(true, false, 7, 0), Some((3, 1)));
        // 60 -> 30 (even): 6 updates at 60 Hz -> 3 updates at 30 Hz, rem 0.
        assert_eq!(convert_scheduler_queue(true, false, 6, 0), Some((3, 0)));
        // Round-trip 30 -> 60 -> 30 with odd remainder conserves total vblanks exactly.
        let (p60, r60) = convert_scheduler_queue(false, true, 5, 1).unwrap();
        assert_eq!((p60, r60), (11, 0));
        let (p30, r30) = convert_scheduler_queue(true, false, p60, r60).unwrap();
        assert_eq!((p30, r30), (5, 1));
        // Overflow guard rejects pending > 0x3FFF_FFFF.
        assert_eq!(convert_scheduler_queue(false, true, 0x3FFF_FFFF, 0), Some((0x7FFF_FFFE, 0)));
        assert_eq!(convert_scheduler_queue(false, true, 0x4000_0000, 0), None);
    }

    #[test]
    fn daybreak_only587_table_pairs_locate_controller_floor_pose_cache_and_forget() {
        // Only Daybreak item IDs 58..=60 with char_kind == 5 are handled.
        for id in 58..=60u16 {
            assert!(is_daybreak_item_id(5, id));
        }
        for id in [0, 57, 61, u16::MAX] {
            assert!(!is_daybreak_item_id(5, id));
        }
        assert!(!is_daybreak_item_id(4, 58));
        assert!(!is_daybreak_item_id(7, 59));

        let mut table = DaybreakCarryTable::new();
        let dt = 1.0_f32 / 60.0_f32;
        let loc = 0x0810_0000;
        let actor_a = 0x0820_0000;
        let actor_b = 0x0820_1000;
        let pose = [1, 2, 3, 4];
        let normal = [5, 6, 7];

        // First half: locate skips, contact is Skip, controller skips without clearing.
        assert_eq!(table.locate_step(loc, actor_a, dt), DaybreakLocateAction::SkipFirstHalf);
        assert_eq!(table.contact(loc, actor_a), DaybreakContactState::Skip);
        assert_eq!(table.controller_step(loc, actor_a), DaybreakControllerAction::SkipFirstHalf);

        // Second half: locate runs accumulated elapsed, marks Ready(idx), stores negative elapsed.
        let (idx, prev_slot) = match table.locate_step(loc, actor_a, dt) {
            DaybreakLocateAction::RunAccumulated { idx, elapsed, prev_slot } => {
                assert!((elapsed - 1.0_f32 / 30.0_f32).abs() < 1e-7);
                (idx, prev_slot)
            }
            other => panic!("expected RunAccumulated, got {other:?}"),
        };
        assert_eq!(table.contact(loc, actor_a), DaybreakContactState::Ready(idx));
        table.update_locate_scaled(idx, loc, actor_a, 0.030_f32);

        // Floor pose cache hits only after store, and misses on actor change or forget.
        assert!(!table.floor_pose_matches(idx, loc, actor_a, pose, normal));
        table.store_floor_pose(idx, loc, actor_a, pose, normal);
        assert!(table.floor_pose_matches(idx, loc, actor_a, pose, normal));
        assert!(!table.floor_pose_matches(idx, loc, actor_a, [9, 2, 3, 4], normal));

        // Controller consumes the negative scaled elapsed and preserves Ready until next first half.
        match table.controller_step(loc, actor_a) {
            DaybreakControllerAction::RunAccumulated { idx: cidx, elapsed, prev_slot: cprev } => {
                assert_eq!(cidx, idx);
                assert!((elapsed - 0.030_f32).abs() < 1e-7);
                // Preemption restore re-arms the controller handoff cleanly.
                table.restore_slot(cidx, cprev);
            }
            other => panic!("expected controller RunAccumulated, got {other:?}"),
        }
        assert!(matches!(
            table.controller_step(loc, actor_a),
            DaybreakControllerAction::RunAccumulated { .. }
        ));
        assert_eq!(table.contact(loc, actor_a), DaybreakContactState::Ready(idx));

        // Preemption restore on locate rolls back to first-half state.
        table.restore_slot(idx, prev_slot);
        assert_eq!(table.contact(loc, actor_a), DaybreakContactState::Skip);

        // Actor change resets carry and invalidates floor pose cache.
        assert_eq!(table.locate_step(loc, actor_b, dt), DaybreakLocateAction::SkipFirstHalf);
        assert!(!table.floor_pose_matches(idx, loc, actor_b, pose, normal));

        // Unmarked controller call clears the slot (passes through native).
        assert_eq!(table.controller_step(loc, actor_b), DaybreakControllerAction::SkipFirstHalf);
        assert_eq!(table.controller_step(loc, actor_b), DaybreakControllerAction::PassThrough);
        assert_eq!(table.contact(loc, actor_b), DaybreakContactState::PassThrough);

        // Forget clears slot and floor pose cache.
        assert_eq!(table.locate_step(loc, actor_a, dt), DaybreakLocateAction::SkipFirstHalf);
        assert!(matches!(table.locate_step(loc, actor_a, dt), DaybreakLocateAction::RunAccumulated { .. }));
        table.store_floor_pose(idx, loc, actor_a, pose, normal);
        table.forget(loc);
        assert_eq!(table.contact(loc, actor_a), DaybreakContactState::PassThrough);
        assert!(!table.floor_pose_matches(idx, loc, actor_a, pose, normal));

        // Invalid dt forgets existing entry and passes through.
        assert_eq!(table.locate_step(loc, actor_a, dt), DaybreakLocateAction::SkipFirstHalf);
        for bad in [0.0_f32, -0.01_f32, 1.0_f32, f32::INFINITY, f32::NAN] {
            assert_eq!(table.locate_step(loc, actor_a, bad), DaybreakLocateAction::PassThrough);
        }

        // Fill all 64 slots; 65th distinct locate passes through safely without panicking.
        table.clear();
        for i in 0..64u32 {
            assert_eq!(table.locate_step(0x0830_0000 + i * 16, actor_a, dt), DaybreakLocateAction::SkipFirstHalf);
        }
        assert_eq!(table.locate_step(0x0840_0000, actor_a, dt), DaybreakLocateAction::PassThrough);
    }

    #[test]
    fn held_fire_audio_v418_advances_half_step_and_wraps_at_three() {
        let one = 1.0_f32.to_bits();
        let mut cur = 0.0_f32.to_bits();
        let expected = [0.5_f32, 1.0, 1.5, 2.0, 2.5, 0.0];
        for exp in expected {
            cur = held_fire_counter_next_bits(cur, one).expect("60 Hz step must be handled");
            assert_eq!(f32::from_bits(cur), exp);
        }
        for native in [2.0_f32, 0.0, -1.0, f32::INFINITY, f32::NAN] {
            assert_eq!(held_fire_counter_next_bits(0.5_f32.to_bits(), native.to_bits()), None);
        }
    }

    #[test]
    fn source_velocity_v428_scales_only_non_30hz_finite_positive_steps() {
        let limit = 10.0_f32.to_bits();
        assert_eq!(sound_velocity_limit_scaled(limit, 1.0_f32.to_bits()), Some(5.0_f32));
        for native in [2.0_f32, 0.0, -0.5, f32::INFINITY, f32::NAN] {
            assert_eq!(sound_velocity_limit_scaled(limit, native.to_bits()), None);
        }
    }

    #[test]
    fn lightning_posture583_keeps_only_settled_nonzero_subthreshold_velocity() {
        assert!(lightning_posture_should_keep(2.0, [0.5, 0.5, 0.5]));
        assert!(!lightning_posture_should_keep(2.0, [0.0, 0.0, 0.0]));
        assert!(!lightning_posture_should_keep(2.0, [2.0, 0.0, 0.0]));
        assert!(!lightning_posture_should_keep(2.0, [3.0, 0.0, 0.0]));
        assert!(!lightning_posture_should_keep(0.0, [0.5, 0.0, 0.0]));
        assert!(!lightning_posture_should_keep(-1.0, [0.5, 0.0, 0.0]));
        assert!(!lightning_posture_should_keep(f32::NAN, [0.5, 0.0, 0.0]));
        assert!(!lightning_posture_should_keep(f32::INFINITY, [0.5, 0.0, 0.0]));
        assert!(!lightning_posture_should_keep(2.0, [f32::NAN, 0.0, 0.0]));
        assert!(!lightning_posture_should_keep(2.0, [f32::INFINITY, 0.0, 0.0]));
    }

    /// Level travel over 1/30 s of a bullet resting on a floor, the way `LocateProc::Integrate`
    /// sweeps it: each step stops where its fall meets the floor, then is pulled back.
    fn grounded_travel(radius: f32, pullback: f32, gravity: f32, speed: f32, fps: u32, fixed: bool) -> f32 {
        let dt = 1.0 / fps as f32;
        let (level, clearance) = (speed * dt, radius + 0.01);
        let mut drop = -0.5 * gravity * dt * dt;
        if fixed {
            drop = grounded_bullet_drop(0.0, drop, level, clearance, pullback).expect("grounded");
        }
        let hit = clearance / -drop;
        let step = if hit < 1.0 { level * hit - pullback * level / level.hypot(drop) } else { level };
        step * (fps / 30) as f32
    }

    #[test]
    fn grounded_bullets_travel_as_far_at_60_fps_as_at_30() {
        // (radius, pullback, gravity, speed)
        for (radius, pullback, gravity, speed) in [
            (0.5_f32, 0.25_f32, 3600.0_f32, 528.5_f32), // thunder
            (0.0, 0.0, 52.2, 120.0),                     // quakeS
            (0.5, 0.25, 10800.0, 528.0),                 // spike_homing
            (1.0, 0.5, 3600.0, 300.0),                   // wave
        ] {
            let native = grounded_travel(radius, pullback, gravity, speed, 30, false);
            let broken = grounded_travel(radius, pullback, gravity, speed, 60, false);
            let fixed = grounded_travel(radius, pullback, gravity, speed, 60, true);
            assert!(broken / native > 1.9, "g={gravity}: {}x", broken / native);
            assert!((fixed / native - 1.0).abs() < 0.015, "g={gravity}: {}x", fixed / native);
        }
        // Phosphora's pillar, measured in the game at 30 FPS: 4.285 units a step
        let pillar = grounded_travel(0.5, 0.25, 3600.0, 528.5, 30, false);
        assert!((pillar - 4.285).abs() < 0.05, "{pillar}");
    }

    #[test]
    fn grounded_bullet_drop_leaves_bounces_and_invalid_steps_alone() {
        let drop = |vertical, term| grounded_bullet_drop(vertical, term, 8.8, 0.51, 0.0);
        assert_eq!(drop(0.0, -0.5), Some(-2.0));
        // falls 2*0.1 + 4*0.5 at 30 FPS, 0.1 of it from vy here
        assert!((drop(-0.1, -0.5).unwrap() + 2.1).abs() < 1e-6);
        assert!(drop(0.5, -0.5).is_some());
        assert_eq!(drop(0.6, -0.5), None, "an upward step is a bounce");
        for (vertical, term) in [(0.0, 0.0), (0.0, 0.5), (0.0, f32::NAN), (f32::NAN, -0.5), (0.0, f32::NEG_INFINITY)] {
            assert_eq!(drop(vertical, term), None);
        }
        // standing still, or a pull that outweighs the fall: never less than the game's own fall
        assert_eq!(grounded_bullet_drop(0.0, -0.5, 0.0, 0.51, 0.25), Some(-2.0));
        assert_eq!(grounded_bullet_drop(0.0, -0.5, 8.8, 0.1, 50.0), Some(-0.5));
    }

    #[test]
    fn locate_integrate_claims_its_loop_before_the_gravity_hook_inside_it() {
        for (addrs, table) in [
            (&USA_ADDRS, &KIU_USA_OVERRIDE_ADDRS),
            (&EUR_ADDRS, &KIU_EUR_OVERRIDE_ADDRS),
            (&JPN_ADDRS, &KIU_JPN_OVERRIDE_ADDRS),
        ] {
            let at = |addr: u32| table.iter().position(|&a| a == addr).expect("hooked");
            assert!(at(addrs.fn_locate_integrate) < at(addrs.fn_locate_grounded_gravity));
            assert_eq!(addrs.fn_locate_grounded_gravity - addrs.fn_locate_integrate, 0xA80);
        }
    }

    #[test]
    fn only_the_gift_gem_is_cheap_to_open() {
        use crate::streetpass::{build_synthetic_cec_gem, GIFT_SKILLS, GIFT_STARS, GIFT_WEAPON_ID};
        let mut backing = vec![0u8; 0x1000];
        let mut pages = vec![std::ptr::null_mut::<u8>(); 1 << 20];
        let base: u32 = 0x0800_0000;
        pages[(base >> 12) as usize] = backing.as_mut_ptr();
        let mut ctx: Context = unsafe { std::mem::zeroed() };
        ctx.read_pages = pages.as_ptr();
        ctx.write_pages = pages.as_ptr();
        // Each gem's 296-byte body sits after the message header; its weapon is at +0xCC.
        let mut cheap = |sender: &str, weapon: u8, stars: &[u16], skills: &[u16]| {
            let msg = build_synthetic_cec_gem(sender, weapon, stars, skills, 0.0);
            backing[0x100..0x200].copy_from_slice(&msg[0x70..0x170]);
            unsafe { is_gift_gem_weapon(&mut ctx, base + 0x100 + 0xCC) }
        };
        assert!(cheap("Soupa", GIFT_WEAPON_ID, &GIFT_STARS, &GIFT_SKILLS));
        assert!(!cheap("Soup", GIFT_WEAPON_ID, &GIFT_STARS, &GIFT_SKILLS));
        assert!(!cheap("Soupas", GIFT_WEAPON_ID, &GIFT_STARS, &GIFT_SKILLS));
        assert!(!cheap("Soupa", GIFT_WEAPON_ID + 1, &GIFT_STARS, &GIFT_SKILLS));
        assert!(!cheap("Soupa", GIFT_WEAPON_ID, &[12, 20], &GIFT_SKILLS));
        assert!(!cheap("Soupa", GIFT_WEAPON_ID, &GIFT_STARS, &[84, 70, 191, 64]));
        assert!(!unsafe { is_gift_gem_weapon(&mut ctx, 0) });
    }

    #[test]
    fn full_friction_stops_bullets_at_60_fps() {
        assert!(friction_stops_at_30fps(30.0));
        assert!(friction_stops_at_30fps(45.0));
        for partial in [0.0, 29.9, -30.0, f32::NAN, f32::INFINITY] {
            assert!(!friction_stops_at_30fps(partial));
        }
    }

    #[test]
    fn together_pose_v425_matches_only_pit_dark_pit_and_net_pit_chids() {
        for chid in [0u16, 1, 2, 700] {
            assert!(is_together_pose_fighter_chid(chid), "expected chid {chid} allowed");
        }
        for chid in [3u16, 58, 699, 701, u16::MAX] {
            assert!(!is_together_pose_fighter_chid(chid), "expected chid {chid} excluded");
        }
    }

    #[test]
    fn doppler_compensation_matches_darkshade_v348_at_30_60_and_invalid_steps() {
        let speed = 56.666_668_f32;
        let dist = 100.0_f32;
        let rel = [100.0_f32, 0.0, 0.0];
        let ear = [0.0_f32, 0.0, 0.0];
        // Receding emitter from V348-TIMING-AUDIT.md: 0.519084 at 30 Hz and repaired 60 Hz.
        let p30 = compute_doppler_pitch(speed, dist, rel, [52.5, 0.0, 0.0], ear, 32, 2.0);
        let p60 = compute_doppler_pitch(speed, dist, rel, [26.25, 0.0, 0.0], ear, 32, 1.0);
        assert!((p30 - 0.519_084).abs() < 1e-5, "p30={p30}");
        assert!((p60 - p30).abs() < 1e-6, "p60={p60} vs p30={p30}");

        // 0.0, negative, and NaN frame_units fall back to legacy 0.03125 factor (identical to frame_units=2.0).
        for invalid in [0.0_f32, -1.0_f32, f32::NAN] {
            let pf = compute_doppler_pitch(speed, dist, rel, [52.5, 0.0, 0.0], ear, 32, invalid);
            assert_eq!(pf.to_bits(), p30.to_bits());
        }

        // Speed == 0 returns 1.0.
        assert_eq!(compute_doppler_pitch(0.0, dist, rel, [10.0, 0.0, 0.0], ear, 32, 1.0), 1.0);

        // Two 60 Hz camera smooth steps match one 30 Hz step (`(sqrt(0.75))^2 == 0.75`).
        let s30 = step_land_camera_smooth_rate(1.0, 2.0, true, 0.001, false);
        let s60_1 = step_land_camera_smooth_rate(1.0, 2.0, true, 0.001, true);
        let s60_2 = step_land_camera_smooth_rate(s60_1, 2.0, true, 0.001, true);
        assert!((s30 - s60_2).abs() < 1e-6, "s30={s30} vs s60_2={s60_2}");
    }

    #[test]
    fn slew_step_60fps_matches_30fps_convergence_and_halves_step_bounds() {
        // Linear gain region: two 60 Hz steps reduce error identically to one 30 Hz step.
        let err = 0.5_f32;
        let rem30 = err - slew_step_rate(err, false);
        let step1 = slew_step_rate(err, true);
        let rem60 = (err - step1) - slew_step_rate(err - step1, true);
        assert!((rem30 - rem60).abs() < 1e-6, "rem30={rem30} vs rem60={rem60}");

        // Max step is halved at 60 Hz (`ZTARGET_MAX_STEP * 0.5`).
        assert!((slew_step_rate(3.0, false) - ZTARGET_MAX_STEP).abs() < 1e-6);
        assert!((slew_step_rate(3.0, true) - ZTARGET_MAX_STEP * 0.5).abs() < 1e-6);
        assert!((slew_step_rate(-3.0, true) + ZTARGET_MAX_STEP * 0.5).abs() < 1e-6);

        // Min step is halved at 60 Hz (`ZTARGET_MIN_STEP * 0.5`).
        assert!((slew_step_rate(0.02, false) - 0.02).abs() < 1e-6); // <= 0.03 snaps at 30 Hz
        assert!((slew_step_rate(0.02, true) - ZTARGET_MIN_STEP * 0.5).abs() < 1e-6); // clamped to 0.015 at 60 Hz
        assert!((slew_step_rate(0.01, true) - 0.01).abs() < 1e-6); // <= 0.015 snaps at 60 Hz
    }

    #[test]
    fn save_state_scheduler_rate_sync_and_title_movie_exemption() {
        let _guard = TEST_60FPS_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let mut pages = vec![std::ptr::null_mut::<u8>(); 1 << 20];
        let mut bss_page = vec![0u8; 0x1000]; // covers 0x00D6_3000..0x00D6_4000
        let mut movie_page = vec![0u8; 0x1000]; // covers 0x00D4_9000..0x00D4_A000
        let mut heap_page = vec![0u8; 0x1000]; // covers 0x0800_0000..0x0800_1000
        pages[(0x00D6_3000u32 >> 12) as usize] = bss_page.as_mut_ptr();
        pages[(0x00D4_9000u32 >> 12) as usize] = movie_page.as_mut_ptr();
        pages[(0x0800_0000u32 >> 12) as usize] = heap_page.as_mut_ptr();

        let mut ctx: Context = unsafe { std::mem::zeroed() };
        ctx.read_pages = pages.as_ptr();
        ctx.write_pages = pages.as_ptr();

        let present: u32 = 0x0800_0100;
        let sched: u32 = 0x0800_0200;
        let world: u32 = 0x0800_0400;

        unsafe {
            // Point KIU_WORLD_GLOBAL -> world with gameplay state 10.
            mem_write32(&mut ctx, KIU_WORLD_GLOBAL, world);
            mem_write8(&mut ctx, world.wrapping_add(0x12C), 10);

            // Case 1: Load 60 FPS save-state (`[present + 0x54] == 1`, `[sched + 4] == 6`)
            // while host wants 60 FPS -> must NOT double pending queue!
            reset_60fps_runtime_state();
            set_native_60fps_wanted(true);
            set_together_active(false);
            set_movie_active(false);
            SCHEDULER_PTR.store(sched, Ordering::Relaxed);
            mem_write32(&mut ctx, present.wrapping_add(0x50), 60);
            mem_write32(&mut ctx, present.wrapping_add(0x54), 1);
            mem_write32(&mut ctx, sched.wrapping_add(4), 6);
            mem_write32(&mut ctx, sched.wrapping_add(8), 0);

            apply_frame_policy::<Usa>(&mut ctx, present);
            assert!(native_60fps_active(), "60->60 load must stay active at 60 FPS");
            assert_eq!(mem_read32(&mut ctx, sched.wrapping_add(4)), 6, "60->60 load must not double queue");
            assert_eq!(mem_read32(&mut ctx, present.wrapping_add(0x50)), 60);
            assert_eq!(mem_read32(&mut ctx, present.wrapping_add(0x54)), 1);

            // Case 2: Load 60 FPS save-state (`[present + 0x54] == 1`, `[sched + 4] == 7`)
            // while host wants 30 FPS -> must seed active=true then convert 7 -> (3, rem 1)!
            reset_60fps_runtime_state();
            set_native_60fps_wanted(false);
            SCHEDULER_PTR.store(sched, Ordering::Relaxed);
            mem_write32(&mut ctx, present.wrapping_add(0x50), 60);
            mem_write32(&mut ctx, present.wrapping_add(0x54), 1);
            mem_write32(&mut ctx, sched.wrapping_add(4), 7);
            mem_write32(&mut ctx, sched.wrapping_add(8), 0);

            apply_frame_policy::<Usa>(&mut ctx, present);
            assert!(!native_60fps_active(), "60->30 load must transition to 30 FPS");
            assert_eq!(mem_read32(&mut ctx, sched.wrapping_add(4)), 3, "60->30 load must halve pending 7 -> 3");
            assert_eq!(SCHEDULER_REMAINDER.load(Ordering::Relaxed), 1, "odd vblank remainder must be saved");
            assert_eq!(mem_read32(&mut ctx, present.wrapping_add(0x50)), 30);
            assert_eq!(mem_read32(&mut ctx, present.wrapping_add(0x54)), 2);

            // Case 3: Title/menu background Y2R movie exemption (`world_state == 3 || 4`)
            // keeps 60 FPS even when host `movie_active()` is true, while gameplay state `10`
            // drops to 30 FPS.
            reset_60fps_runtime_state();
            set_native_60fps_wanted(true);
            set_movie_active(true);
            SCHEDULER_PTR.store(sched, Ordering::Relaxed);
            mem_write32(&mut ctx, present.wrapping_add(0x54), 1);
            mem_write32(&mut ctx, sched.wrapping_add(4), 4);
            mem_write8(&mut ctx, world.wrapping_add(0x12C), 3);
            apply_frame_policy::<Usa>(&mut ctx, present);
            assert!(native_60fps_active(), "world_state 3 must exempt background Y2R movie");

            mem_write8(&mut ctx, world.wrapping_add(0x12C), 4);
            apply_frame_policy::<Usa>(&mut ctx, present);
            assert!(native_60fps_active(), "world_state 4 must exempt background Y2R movie");

            mem_write8(&mut ctx, world.wrapping_add(0x12C), 10);
            apply_frame_policy::<Usa>(&mut ctx, present);
            assert!(!native_60fps_active(), "foreground movie in state 10 must drop to 30 FPS");

            // Case 4: Save-state load clears SCHEDULER_PTR to 0; if apply_frame_policy runs
            // before fn_sched_update_batch recaptures SCHEDULER_PTR, it must sync active from
            // guest [present + 0x54] and DEFER flipping until SCHEDULER_PTR is captured so the
            // scheduler queue is never left unconverted.
            reset_60fps_runtime_state();
            set_movie_active(false);
            set_native_60fps_wanted(false);
            mem_write32(&mut ctx, present.wrapping_add(0x50), 60);
            mem_write32(&mut ctx, present.wrapping_add(0x54), 1);
            mem_write32(&mut ctx, sched.wrapping_add(4), 7);
            mem_write32(&mut ctx, sched.wrapping_add(8), 0);

            apply_frame_policy::<Usa>(&mut ctx, present);
            assert!(native_60fps_active(), "must stay synced to 60 FPS until SCHEDULER_PTR is recaptured");
            assert_eq!(mem_read32(&mut ctx, sched.wrapping_add(4)), 7, "queue must not convert yet");
            assert_eq!(mem_read32(&mut ctx, present.wrapping_add(0x54)), 1);

            // Once fn_sched_update_batch recaptures SCHEDULER_PTR and finishes its batch,
            // apply_frame_policy converts 7 -> (3, rem 1) and flips to 30 FPS cleanly.
            SCHEDULER_PTR.store(sched, Ordering::Relaxed);
            apply_frame_policy::<Usa>(&mut ctx, present);
            assert!(!native_60fps_active(), "must transition to 30 FPS once SCHEDULER_PTR is known");
            assert_eq!(mem_read32(&mut ctx, sched.wrapping_add(4)), 3);
            assert_eq!(SCHEDULER_REMAINDER.load(Ordering::Relaxed), 1);
            assert_eq!(mem_read32(&mut ctx, present.wrapping_add(0x54)), 2);
        }

        // Restore clean default state for other tests.
        set_movie_active(false);
        set_together_active(false);
        set_native_60fps_wanted(false);
        reset_60fps_runtime_state();
    }

    #[test]
    fn truth_shooter_barrel_roll_addrs_and_speed_tracking() {
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[46], 0x004A_C364);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[46], 0x004A_C3FC);
        assert_eq!(KIU_JPN_OVERRIDE_ADDRS[46], 0x004A_C25C);
        assert_eq!(USA_ADDRS.fn_truth_shooter_barrel_roll, 0x004A_C364);
        assert_eq!(EUR_ADDRS.fn_truth_shooter_barrel_roll, 0x004A_C3FC);
        assert_eq!(JPN_ADDRS.fn_truth_shooter_barrel_roll, 0x004A_C25C);

        // Moving at half stick with velocity 300 recovers moveSpeed = 600.
        assert!((truth_shooter_roll_speed(600.0, 0.5, 0.0, 300.0, 0.0) - 600.0).abs() < 1e-3);
        // Pursuit / Ultralight form moving faster updates speed cleanly.
        assert!((truth_shooter_roll_speed(600.0, 1.0, 0.0, 900.0, 0.0) - 900.0).abs() < 1e-3);
        // Neutral stick keeps previous speed instead of collapsing toward 0.
        assert!((truth_shooter_roll_speed(900.0, 0.0, 0.0, 0.0, 0.0) - 900.0).abs() < 1e-3);
        // Non-finite fallback recovers default 600.0.
        assert!((truth_shooter_roll_speed(f32::NAN, 0.0, 0.0, 0.0, 0.0) - 600.0).abs() < 1e-3);
    }

    #[test]
    fn magnus_camera_and_melee_ztarget_stabilization() {
        assert!(is_manual_land_camera_mark(MOUSE_LOOK));
        assert!(is_manual_land_camera_mark(MOUSE_LOOK_FREE));
        assert!(is_manual_land_camera_mark(MOUSE_LOOK_HOLD));
        assert!(is_manual_land_camera_mark(MOUSE_LOOK_RECENTER));
        assert!(!is_manual_land_camera_mark(MOUSE_AIM));
        assert!(!is_manual_land_camera_mark(0));

        // Far target keeps character pivot unchanged.
        let (ox, oy, oz) = ztarget_aim_origin(0.0, 1.0, 0.0, 0.0, 2.0, -7.5, 0.0, 12.0);
        assert_eq!((ox, oy, oz), (0.0, 1.0, 0.0));

        // Point-blank melee overlap (target at pivot) shifts fully to camera eye (7.5 behind),
        // keeping atan2(dx, dz) pointing smoothly forward instead of flipping 180 deg.
        let (ox, oy, oz) = ztarget_aim_origin(0.0, 1.0, 0.0, 0.0, 2.0, -7.5, 0.0, 0.1);
        assert!((ox - 0.0).abs() < 1e-5 && (oy - 2.0).abs() < 1e-5 && (oz + 7.5).abs() < 1e-5);
        let yaw = (0.0 - ox).atan2(0.1 - oz);
        assert!(yaw.abs() < 1e-4, "overlapping target must keep stable forward yaw, got {yaw}");

        // Mid-blend at horiz = 3.5 (halfway between 5.0 and 2.0) sits halfway to eye.
        let (_, _, oz_mid) = ztarget_aim_origin(0.0, 1.0, 0.0, 0.0, 2.0, -7.5, 0.0, 3.5);
        assert!((oz_mid + 3.75).abs() < 1e-4);

        // Tight hold scales by 0.5 at 60 FPS and damps point-blank melee snaps.
        let (dy30_far, _) = ztarget_tight_step_rate(1.0, 0.0, 10.0, false);
        let (dy60_far, _) = ztarget_tight_step_rate(1.0, 0.0, 10.0, true);
        assert!((dy30_far - ZTARGET_MAX_STEP).abs() < 1e-5);
        assert!((dy60_far - ZTARGET_MAX_STEP * 0.5).abs() < 1e-5);

        let (dy30_melee, _) = ztarget_tight_step_rate(1.0, 0.0, 1.5, false);
        let (dy60_melee, _) = ztarget_tight_step_rate(1.0, 0.0, 1.5, true);
        assert!(dy30_melee <= ZTARGET_MELEE_MAX_STEP + 1e-5);
        assert!(dy60_melee <= ZTARGET_MELEE_MAX_STEP * 0.5 + 1e-5);
        assert!(dy60_melee < dy30_melee);
    }

    #[test]
    fn checkpoint_continue_window_stays_open_for_two_60hz_half_steps() {
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[47], 0x006E_28CC);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[47], 0x006E_2A18);
        assert_eq!(KIU_JPN_OVERRIDE_ADDRS[47], 0x006E_27CC);
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[48], 0x0075_6D70);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[48], 0x0075_6F08);
        assert_eq!(KIU_JPN_OVERRIDE_ADDRS[48], 0x0075_6BE8);

        reset_60fps_runtime_state();
        CHECKPOINT_OPEN_STEPS.store(2, Ordering::Relaxed);
        let mut ctx: Context = unsafe { std::mem::zeroed() };
        // Frame K+1 (second 1.0-frame half-step): 2 -> 1 (still open!)
        unsafe { step_checkpoint_open_window(&mut ctx, true) };
        assert_eq!(CHECKPOINT_OPEN_STEPS.load(Ordering::Relaxed), 1);
        // Frame K+2 (third 1.0-frame step): 1 -> 0 (now closed!)
        unsafe { step_checkpoint_open_window(&mut ctx, true) };
        assert_eq!(CHECKPOINT_OPEN_STEPS.load(Ordering::Relaxed), 0);

        // At 30 FPS, any pending open window closes immediately on the next step.
        CHECKPOINT_OPEN_STEPS.store(2, Ordering::Relaxed);
        unsafe { step_checkpoint_open_window(&mut ctx, false) };
        assert_eq!(CHECKPOINT_OPEN_STEPS.load(Ordering::Relaxed), 0);

        // Reset on load clears everything.
        CHECKPOINT_OPEN_STEPS.store(2, Ordering::Relaxed);
        CHECKPOINT_MGR_PTR.store(0x0800_1000, Ordering::Relaxed);
        CHECKPOINT_RESTORE_PENDING.store(true, Ordering::Relaxed);
        reset_60fps_runtime_state();
        assert_eq!(CHECKPOINT_OPEN_STEPS.load(Ordering::Relaxed), 0);
        assert_eq!(CHECKPOINT_MGR_PTR.load(Ordering::Relaxed), 0);
        assert!(!CHECKPOINT_RESTORE_PENDING.load(Ordering::Relaxed));
    }

    #[test]
    fn command_tag_staging_retains_double_buffers_and_rewinds_independently() {
        let mut st = CommandTagStaging::new();
        let mk = |name: &str, start: u32, end: u32, st: &mut CommandTagStaging| {
            let h = st.record_name(name);
            zakuro_gpu::CommandTagSpan {
                start_paddr: start,
                end_paddr: end,
                tag: zakuro_gpu::DrawTag {
                    model_hash: h,
                    node_hash: 0,
                    mat_hash: 0,
                    is_text: false,
                    target_id: 1,
                },
            }
        };
        let a1 = mk("BufA_Old", 0x20F4_7000, 0x20F4_7400, &mut st);
        st.record_span(a1);
        let a2 = mk("BufA_Top", 0x20FA_F000, 0x20FA_F800, &mut st);
        st.record_span(a2);

        // Simulate 60 Hz host clearing pending text state between 30 Hz frames: buckets must stay!
        st.pending_body.clear();
        st.text_layer = -1;

        let b1 = mk("BufB_Top", 0x20F7_B000, 0x20F7_B500, &mut st);
        st.record_span(b1);
        let b2 = mk("BufB_Bot", 0x20FF_C000, 0x20FF_C800, &mut st);
        st.record_span(b2);

        let snap = st.snapshot_scoped(0, 0).expect("snapshot has both double buffers");
        let mut hint = 0;
        assert_eq!(
            snap.lookup_with_hint(0x20F4_7100, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(a1.tag))
        );
        assert_eq!(
            snap.lookup_with_hint(0x20FA_F200, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(a2.tag))
        );
        assert_eq!(
            snap.lookup_with_hint(0x20F7_B100, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(b1.tag))
        );
        assert_eq!(
            snap.lookup_with_hint(0x20FF_C100, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(b2.tag))
        );

        // Rewind ONLY Buffer A back to 0x20F4_7000: Buffer B and Buffer A_Top must survive!
        let a1_new = mk("BufA_New", 0x20F4_7000, 0x20F4_7200, &mut st);
        st.record_span(a1_new);
        let snap2 = st.snapshot_scoped(0, 0).expect("snapshot after rewind");
        assert_eq!(
            snap2.lookup_with_hint(0x20F4_7100, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(a1_new.tag))
        );
        assert_eq!(
            snap2.lookup_with_hint(0x20F4_7300, &mut hint),
            zakuro_gpu::TagLookup::OutsideArena
        );
        assert_eq!(
            snap2.lookup_with_hint(0x20F7_B100, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(b1.tag))
        );
        assert_eq!(
            snap2.lookup_with_hint(0x20FA_F200, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(a2.tag))
        );
        assert_eq!(
            snap2.lookup_with_hint(0x20FF_C100, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(b2.tag))
        );
    }

    #[test]
    fn command_tag_staging_recovers_preempted_spans_on_next_draw_and_list_submit() {
        let mut st = CommandTagStaging::new();
        let h_bg = st.record_name("MenCmnBg0000");
        let h_tile = st.record_name("MenCollectionTopBt0001");
        let h_last = st.record_name("MenCollectionTopUp0001");
        let mk_tag = |model_hash: u64| zakuro_gpu::DrawTag {
            model_hash,
            node_hash: 0,
            mat_hash: 0,
            is_text: false,
            target_id: 1,
        };

        // 1. Open span preempted mid-list -> closed at exact `next_start` by `close_open_span_at`.
        st.push_open_span(PendingOpenSpan {
            start_paddr: 0x20FB_2150,
            tag: mk_tag(h_bg),
            dump_parts: None,
        });
        st.close_open_span_at(0x20FB_2C70);
        assert!(st.pending_open_spans.is_empty());
        let snap1 = st.snapshot_scoped(0, 0).expect("mid-list recovered span");
        let mut hint = 0;
        assert_eq!(
            snap1.lookup_with_hint(0x20FB_2500, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(mk_tag(h_bg)))
        );

        // 2. Culled 0-byte preempted span is discarded without corrupting adjacent spans.
        st.push_open_span(PendingOpenSpan {
            start_paddr: 0x20FB_2C70,
            tag: mk_tag(h_tile),
            dump_parts: None,
        });
        st.close_open_span_matching(0x20FB_2C70, 0x20FB_2C70);
        assert!(st.pending_open_spans.is_empty());
        let snap2 = st.snapshot_scoped(0, 0).expect("still valid after 0-byte close");
        assert_eq!(
            snap2.lookup_with_hint(0x20FB_2C70, &mut hint),
            zakuro_gpu::TagLookup::OutsideArena
        );

        // 3. Open span preempted on last draw of a list is NOT closed by an unrelated small setup list,
        //    and IS closed at `list_paddr + list_size` by its owning list submit.
        st.push_open_span(PendingOpenSpan {
            start_paddr: 0x20FB_5000,
            tag: mk_tag(h_last),
            dump_parts: None,
        });
        let _ = st.snapshot_for_list(0x20FA_EE50, 0x230);
        assert!(!st.pending_open_spans.is_empty());
        let snap3 = st
            .snapshot_for_list(0x20FB_2000, 0x4000)
            .expect("list-end recovered span");
        assert!(st.pending_open_spans.is_empty());
        assert_eq!(
            snap3.lookup_with_hint(0x20FB_5800, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(mk_tag(h_last)))
        );

        // 4. Small buffer (< 0x1000 bytes) rewinds cleanly when `span.start_paddr < b.last_end`.
        let mut small = CommandTagStaging::new();
        let h_s1 = small.record_name("SmallOld");
        let h_s2 = small.record_name("SmallNew");
        small.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr: 0x20FA_0000,
            end_paddr: 0x20FA_0400,
            tag: mk_tag(h_s1),
        });
        small.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr: 0x20FA_0000,
            end_paddr: 0x20FA_0200,
            tag: mk_tag(h_s2),
        });
        let snap4 = small.snapshot_scoped(0, 0).expect("small rewind");
        assert_eq!(
            snap4.lookup_with_hint(0x20FA_0100, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(mk_tag(h_s2)))
        );
        assert_eq!(
            snap4.lookup_with_hint(0x20FA_0300, &mut hint),
            zakuro_gpu::TagLookup::OutsideArena
        );
    }

    #[test]
    fn command_tag_staging_preemption_setup_buffer_orphan_eviction_and_scoping() {
        let mk_tag = |h: u64| zakuro_gpu::DrawTag {
            model_hash: h,
            node_hash: 0,
            mat_hash: 0,
            is_text: false,
            target_id: 0,
        };
        let mut st = CommandTagStaging::new();
        let h_outer = st.record_name("OuterMesh");
        let h_inner = st.record_name("InnerMesh");
        let h_setup = st.record_name("LowerSetup");
        let h_fresh = st.record_name("FreshMain");
        let h_tail = st.record_name("OrphanTail");
        let mut hint = 0usize;

        // 1. Multi-buffer preemption: outer pending open span survives inner open/close.
        st.push_open_span(PendingOpenSpan {
            start_paddr: 0x2100_0000,
            tag: mk_tag(h_outer),
            dump_parts: None,
        });
        st.push_open_span(PendingOpenSpan {
            start_paddr: 0x2200_0000,
            tag: mk_tag(h_inner),
            dump_parts: None,
        });
        st.close_open_span_at(0x2200_0400);
        st.close_open_span_at(0x2100_0800);

        // 2. Lower-address setup buffer must NOT trigger a rewind wipe on the higher main arena.
        st.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr: 0x2000_1000,
            end_paddr: 0x2000_1200,
            tag: mk_tag(h_setup),
        });
        let scoped_main = st.snapshot_scoped(0x2100_0000, 0x1000).expect("main scoped");
        assert_eq!(
            scoped_main.lookup_with_hint(0x2100_0200, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(mk_tag(h_outer)))
        );
        // Setup buffer (0x2000_1100) and inner buffer (0x2200_0100) excluded from main snapshot.
        assert_eq!(
            scoped_main.lookup_with_hint(0x2000_1100, &mut hint),
            zakuro_gpu::TagLookup::OutsideArena
        );
        assert_eq!(
            scoped_main.lookup_with_hint(0x2200_0100, &mut hint),
            zakuro_gpu::TagLookup::OutsideArena
        );

        // 3. Rewind inside main buffer evicts overlapping orphan tail bucket.
        st.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr: 0x2100_9000,
            end_paddr: 0x2100_9400,
            tag: mk_tag(h_tail),
        });
        st.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr: 0x2100_0000,
            end_paddr: 0x2100_0300,
            tag: mk_tag(h_fresh),
        });
        let after_rewind = st.snapshot_scoped(0x2100_0000, 0x10000).expect("after rewind");
        assert_eq!(
            after_rewind.lookup_with_hint(0x2100_0100, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(mk_tag(h_fresh)))
        );
        assert_eq!(
            after_rewind.lookup_with_hint(0x2100_9100, &mut hint),
            zakuro_gpu::TagLookup::OutsideArena
        );
    }

    #[test]
    fn command_tag_staging_preserves_shifted_earlier_frame_spans() {
        let mk_tag = |h: u64| zakuro_gpu::DrawTag {
            model_hash: h,
            node_hash: 0,
            mat_hash: 0,
            is_text: false,
            target_id: 1,
        };
        let mut st = CommandTagStaging::new();
        let h_bg = st.record_name("MenColViewerBt0000_bg");
        let h_bar = st.record_name("MenColViewerBt0000_bar");
        let h_other = st.record_name("MenColViewerBt0002");
        let mut hint = 0usize;

        // Frame 1: `bg` + `bar` in old bucket [0x20FF_D890, 0x20FF_F520).
        st.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr: 0x20FF_D890,
            end_paddr: 0x20FF_E428,
            tag: mk_tag(h_bg),
        });
        st.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr: 0x20FF_E428,
            end_paddr: 0x20FF_F520,
            tag: mk_tag(h_bar),
        });

        // Case 1: Frame 2 shifts slightly earlier overlapping old_base.
        st.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr: 0x20FF_D400,
            end_paddr: 0x20FF_DF98,
            tag: mk_tag(h_bg),
        });
        st.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr: 0x20FF_DF98,
            end_paddr: 0x20FF_F000,
            tag: mk_tag(h_bar),
        });
        let snap1 = st.snapshot_scoped(0x20FF_D000, 0x3000).expect("snap1");
        assert_eq!(
            snap1.lookup_with_hint(0x20FF_D500, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(mk_tag(h_bg)))
        );
        assert_eq!(
            snap1.lookup_with_hint(0x20FF_E200, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(mk_tag(h_bar)))
        );

        // Case 2: Frame 3 starts far below old_base (new bucket) then crosses into old_base.
        st.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr: 0x20FE_C000,
            end_paddr: 0x20FE_CBF8,
            tag: mk_tag(h_bg),
        });
        st.record_span(zakuro_gpu::CommandTagSpan {
            start_paddr: 0x20FF_D500,
            end_paddr: 0x20FF_E100,
            tag: mk_tag(h_other),
        });
        let snap2 = st.snapshot_scoped(0x20FE_B000, 0x20000).expect("snap2");
        assert_eq!(
            snap2.lookup_with_hint(0x20FE_C100, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(mk_tag(h_bg)))
        );
        assert_eq!(
            snap2.lookup_with_hint(0x20FF_D600, &mut hint),
            zakuro_gpu::TagLookup::InArena(Some(mk_tag(h_other)))
        );
        // Stale Frame 2 `bar` at 0x20FF_E500 must be evicted by rewind onto Frame 2's bucket.
        assert_eq!(
            snap2.lookup_with_hint(0x20FF_E500, &mut hint),
            zakuro_gpu::TagLookup::OutsideArena
        );
    }

    #[test]
    fn online_top_nav_patch_bypasses_far_away() {
        const H_INT: u32 = 0x1111_1111;
        const H_LOC: u32 = 0x2222_2222;
        const H_EQP: u32 = 0x3333_3333;
        const H_RET: u32 = 0x4444_4444;

        const GBASE: u32 = 0x0020_0000;
        let mut backing = vec![0u8; 0x2000];
        let mut page_table = vec![std::ptr::null_mut::<u8>(); (GBASE as usize >> 12) + 2];
        page_table[GBASE as usize >> 12] = backing.as_mut_ptr();
        page_table[(GBASE as usize >> 12) + 1] = unsafe { backing.as_mut_ptr().add(0x1000) };

        let mut ctx: Context = unsafe { std::mem::zeroed() };
        ctx.read_pages = page_table.as_ptr();
        ctx.write_pages = page_table.as_ptr();
        let mem = &mut ctx;

        // Place HashStrings in GBASE+0x0100..0x0200, list at GBASE+0x0300, items at GBASE+0x0400/0x0600/0x0800.
        let write_hs = |c: &mut Context, addr: u32, hash: u32, text: &[u8]| unsafe {
            let saddr = addr.wrapping_add(0x08);
            mem_write32(c, addr, hash);
            mem_write32(c, addr.wrapping_add(4), saddr);
            for (i, &b) in text.iter().enumerate() {
                mem_write8(c, saddr.wrapping_add(i as u32), b);
            }
            mem_write8(c, saddr.wrapping_add(text.len() as u32), 0);
        };
        let (int_hs, loc_hs, eqp_hs, ret_hs) =
            (GBASE + 0x0100, GBASE + 0x0130, GBASE + 0x0160, GBASE + 0x0190);
        write_hs(mem, int_hs, H_INT, b"InternetMatch");
        write_hs(mem, loc_hs, H_LOC, b"LocalMatch");
        write_hs(mem, eqp_hs, H_EQP, b"Equip");
        write_hs(mem, ret_hs, H_RET, b"Return");

        let list_ptr = GBASE + 0x0300;
        let (n0, n1, n2) = (GBASE + 0x0310, GBASE + 0x0320, GBASE + 0x0330);
        let (i_loc, i_eqp, i_ret) = (GBASE + 0x0400, GBASE + 0x0600, GBASE + 0x0800);
        unsafe {
            // Sentinel at list_ptr (node == list_ptr terminates traversal).
            mem_write32(mem, list_ptr, list_ptr);
            mem_write32(mem, list_ptr + 4, n0);
            mem_write32(mem, n0, i_loc);
            mem_write32(mem, n0 + 4, n1);
            mem_write32(mem, n1, i_eqp);
            mem_write32(mem, n1 + 4, n2);
            mem_write32(mem, n2, i_ret);
            mem_write32(mem, n2 + 4, list_ptr);

            mem_write32(mem, i_loc + 0x0C, H_LOC);
            mem_write32(mem, i_eqp + 0x0C, H_EQP);
            mem_write32(mem, i_ret + 0x0C, H_RET);
            for item in [i_loc, i_eqp, i_ret] {
                for off in [0x38u32, 0x64, 0x90, 0xBC, 0xE8, 0x114, 0x140, 0x16C] {
                    let saddr = item + off + 0x08;
                    mem_write32(mem, item + off, H_INT);
                    mem_write32(mem, item + off + 4, saddr);
                    mem_write8(mem, saddr, b'x');
                    mem_write8(mem, saddr + 1, 0);
                }
            }
            // Keep non-InternetMatch links untouched.
            copy_hash_string_in_place(mem, i_loc + 0xBC, eqp_hs);
            copy_hash_string_in_place(mem, i_loc + 0x64, ret_hs);
            copy_hash_string_in_place(mem, i_eqp + 0x90, loc_hs);
            copy_hash_string_in_place(mem, i_eqp + 0x64, ret_hs);
            copy_hash_string_in_place(mem, i_ret + 0x90, loc_hs);
            copy_hash_string_in_place(mem, i_ret + 0x38, eqp_hs);

            patch_online_top_nav_list(mem, list_ptr, loc_hs, eqp_hs, ret_hs);

            // LocalMatch: up / upRight / upLeft -> Equip; down stays Equip, left stays Return.
            for off in [0x90u32, 0xE8, 0x114] {
                assert_eq!(mem_read32(mem, i_loc + off), H_EQP);
            }
            assert_eq!(mem_read32(mem, i_loc + 0xBC), H_EQP);
            assert_eq!(mem_read32(mem, i_loc + 0x64), H_RET);

            // Equip: down / downRight -> LocalMatch; up stays LocalMatch, left stays Return.
            for off in [0xBCu32, 0x140] {
                assert_eq!(mem_read32(mem, i_eqp + off), H_LOC);
            }
            assert_eq!(mem_read32(mem, i_eqp + 0x90), H_LOC);
            assert_eq!(mem_read32(mem, i_eqp + 0x64), H_RET);

            // Return: down / downRight / downLeft -> LocalMatch; up stays LocalMatch, right stays Equip.
            for off in [0xBCu32, 0x140, 0x16C] {
                assert_eq!(mem_read32(mem, i_ret + off), H_LOC);
            }
            assert_eq!(mem_read32(mem, i_ret + 0x90), H_LOC);
            assert_eq!(mem_read32(mem, i_ret + 0x38), H_EQP);
        }

        // Verify all 3 regions wire fn_online_top_init into KIU_*_OVERRIDE_ADDRS.
        assert_eq!(KIU_USA_OVERRIDE_ADDRS[66], 0x0027_DAD0);
        assert_eq!(KIU_EUR_OVERRIDE_ADDRS[66], 0x0027_DB50);
        assert_eq!(KIU_JPN_OVERRIDE_ADDRS[66], 0x0027_DA20);
        assert!(DUMMY_OUT_TOGETHER_FAR_AWAY);
    }
}
