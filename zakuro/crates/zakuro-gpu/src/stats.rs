//! the time the GPU's emulation spends in a frame, by what it is on, so a
//! slow frame can say where its time went.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

/// whether per-draw / per-phase `time()` timers record wall-clock durations.
/// off by default so normal gameplay and headless runs pay zero `clock_gettime`
/// syscalls per draw; enabled when a perf HUD/profiler or test requests timings.
pub static TIMING_ENABLED: AtomicBool = AtomicBool::new(false);

/// returns whether `time()` timers are currently recording durations.
#[inline(always)]
pub fn timing_enabled() -> bool {
    TIMING_ENABLED.load(Ordering::Relaxed)
}

/// enables or disables `time()` wall-clock timers.
pub fn set_timing_enabled(enabled: bool) {
    TIMING_ENABLED.store(enabled, Ordering::Relaxed);
}

/// ZAKURO_PRESENT_PROBE=1: where the CPU time of each shown picture goes, by
/// phase (see PROBE_NAMES), added up in nanoseconds and logged with the
/// frame rate. Off by default, a single relaxed load per phase when off.
pub static PROBE_ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("ZAKURO_PRESENT_PROBE").is_some());
pub static PROBE: [AtomicU64; PROBE_NAMES.len()] = [const { AtomicU64::new(0) }; PROBE_NAMES.len()];
pub const PROBE_NAMES: [&str; 23] = [
    "ui", "replay", "screens", "backend", "fence", "acquire", "record", "submit", "present",
    "rp_begin", "rp_twin", "rp_draw", "rp_xfer", "rp_submit", "rp_other", "rp_mid_submits",
    "twin_copies", "twin_clears", "twin_copy_mpix",
    "rec_overlay", "overlay_tex_uploads", "scr_ref", "cpu_screens",
];
pub const P_UI: usize = 0;
pub const P_REPLAY: usize = 1;
pub const P_SCREENS: usize = 2;
pub const P_BACKEND: usize = 3;
pub const P_FENCE: usize = 4;
pub const P_ACQUIRE: usize = 5;
pub const P_RECORD: usize = 6;
pub const P_SUBMIT: usize = 7;
pub const P_PRESENT: usize = 8;
pub const P_RP_BEGIN: usize = 9;
pub const P_RP_TWIN: usize = 10;
pub const P_RP_DRAW: usize = 11;
pub const P_RP_XFER: usize = 12;
pub const P_RP_SUBMIT: usize = 13;
pub const P_RP_OTHER: usize = 14;
/// counts, not times: batches a replay split into, twins restored by a
/// copy and by a clear, and the megapixels copied
pub const P_RP_MID: usize = 15;
pub const P_TWIN_COPIES: usize = 16;
pub const P_TWIN_CLEARS: usize = 17;
pub const P_TWIN_MPIX: usize = 18;
pub const P_REC_OVERLAY: usize = 19;
/// a count
pub const P_OVERLAY_TEX: usize = 20;
pub const P_SCR_REF: usize = 21;
/// a count: screens shown from pixels the CPU read rather than the GPU's image
pub const P_CPU_SCREENS: usize = 22;

/// adds to a count, when probing.
#[inline(always)]
pub fn probe_count(phase: usize, n: u64) {
    if *PROBE_ON {
        PROBE[phase].fetch_add(n, Ordering::Relaxed);
    }
}

/// a start time when probing, else nothing.
#[inline(always)]
pub fn probe_start() -> Option<Instant> {
    (*PROBE_ON).then(Instant::now)
}

/// adds the time since `start` to a phase, when probing.
#[inline(always)]
pub fn probe(phase: usize, start: Option<Instant>) {
    if let Some(start) = start {
        PROBE[phase].fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

/// adds the time until it is dropped to a phase, when probing.
pub struct ProbeGuard(usize, Option<Instant>);

impl ProbeGuard {
    #[inline(always)]
    pub fn new(phase: usize) -> Self {
        ProbeGuard(phase, probe_start())
    }
}

impl Drop for ProbeGuard {
    #[inline(always)]
    fn drop(&mut self) {
        probe(self.0, self.1);
    }
}

/// the phases' average per shown picture since the last report, starting afresh.
pub fn probe_report(shown: u64) -> Option<String> {
    if !*PROBE_ON {
        return None;
    }
    let n = shown.max(1) as f64;
    let parts: Vec<String> = PROBE_NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let v = PROBE[i].swap(0, Ordering::Relaxed) as f64;
            if i == P_TWIN_MPIX {
                format!("{name}={:.2}", v / 1e6 / n)
            } else if (P_RP_MID..=P_TWIN_CLEARS).contains(&i) || i == P_OVERLAY_TEX || i == P_CPU_SCREENS {
                format!("{name}={:.2}", v / n)
            } else {
                format!("{name}={:.3}", v / 1e6 / n)
            }
        })
        .collect();
    Some(parts.join(" "))
}

/// nanoseconds, since the last take.
pub static DRAWING: AtomicU64 = AtomicU64::new(0);
pub static SHADING: AtomicU64 = AtomicU64::new(0);
pub static TEXTURES: AtomicU64 = AtomicU64::new(0);
pub static WAITING: AtomicU64 = AtomicU64::new(0);
pub static DRAWS: AtomicU64 = AtomicU64::new(0);
/// the rest of the console's frame, which zakuro-core times: its recompiled
/// code, its services and syscalls, the end of the frame and the sound.
pub static RECOMPILED: AtomicU64 = AtomicU64::new(0);
pub static SERVICES: AtomicU64 = AtomicU64::new(0);
pub static FRAME_END: AtomicU64 = AtomicU64::new(0);
pub static AUDIO: AtomicU64 = AtomicU64::new(0);
/// what the GPU drew brought back for the CPU's reads and writes, and how often.
pub static SYNC: AtomicU64 = AtomicU64::new(0);
pub static SYNCS: AtomicU64 = AtomicU64::new(0);
/// time in the host GPU's side of a draw (Hardware::draw: state, pipelines,
/// uploads, the Vulkan recording), inside DRAWING.
pub static HARDWARE: AtomicU64 = AtomicU64::new(0);
/// time the GPU's thread waited for vertices a helper was shading, see
/// raster::finish_pending.
pub static SHADE_WAIT: AtomicU64 = AtomicU64::new(0);
/// time the shader compile thread spent compiling or reading back code, and
/// how many programs, since the last take: not on the GPU's thread, but on
/// the cores it shares.
pub static JIT_NS: AtomicU64 = AtomicU64::new(0);
pub static JIT_PROGRAMS: AtomicU64 = AtomicU64::new(0);
/// the renderer waiting for the Vulkan queue the presenter holds, in
/// nanoseconds, and how long the presenter held it.
pub static QUEUE_WAIT_NS: AtomicU64 = AtomicU64::new(0);
pub static QUEUE_HELD_NS: AtomicU64 = AtomicU64::new(0);
/// the CPU's side waiting for the GPU's thread to finish, by who waits: the
/// scheduler with everything blocked, a guarded read or write, anything that
/// reaches for the GPU, and how long, in nanoseconds, and how often.
pub static BARRIER_NS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
pub static BARRIER_COUNT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
pub const BARRIER_NAMES: [&str; 3] = ["idle", "guard", "deref"];
/// write-backs of what the GPU drew to guest memory, each a wait for the
/// GPU, by what asked for them (see WRITE_BACK_NAMES), and their time.
pub static WRITE_BACKS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
pub static WRITE_BACK: AtomicU64 = AtomicU64::new(0);
pub const WRITE_BACK_NAMES: [&str; 6] = ["overlap", "beside", "fill", "flush", "sync", "other"];
pub const BACK_OVERLAP: usize = 0;
pub const BACK_BESIDE: usize = 1;
pub const BACK_FILL: usize = 2;
pub const BACK_FLUSH: usize = 3;
pub const BACK_SYNC: usize = 4;

/// draws that took a slower way while a faster one was not ready, by kind,
/// see FALLBACK_NAMES: shaded on the CPU, a program still being translated,
/// the generic pipeline, the pipeline without the lighting's constants.
pub static FALLBACKS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
pub const FALLBACK_NAMES: [&str; 4] = ["cpu shaded", "translating", "generic", "unspecialized"];
pub const FALL_CPU: usize = 0;
pub const FALL_TRANSLATING: usize = 1;
pub const FALL_GENERIC: usize = 2;
pub const FALL_UNSPECIALIZED: usize = 3;

/// counts a draw that fell back, see FALLBACKS.
pub fn fell_back(kind: usize) {
    FALLBACKS[kind].fetch_add(1, Ordering::Relaxed);
}

/// counts a write-back of surfaces for a reason, when there are any.
pub fn write_back(why: usize, surfaces: usize) {
    if surfaces > 0 {
        WRITE_BACKS[why].fetch_add(1, Ordering::Relaxed);
    }
}

/// what a frame spent, in milliseconds, and the draws it made.
#[derive(Debug, Clone, Copy, Default)]
pub struct Spent {
    pub drawing: f64,
    pub shading: f64,
    pub textures: f64,
    pub waiting: f64,
    pub draws: u64,
    pub recompiled: f64,
    pub services: f64,
    pub frame_end: f64,
    pub audio: f64,
    pub sync: f64,
    pub syncs: u64,
    pub write_backs: [u64; 6],
    pub write_back: f64,
    pub hardware: f64,
    pub shade_wait: f64,
    pub jit: f64,
    pub jit_programs: u64,
    pub fallbacks: [u64; 4],
}

/// what was spent since the last take, starting afresh.
pub fn take() -> Spent {
    let ms = |counter: &AtomicU64| counter.swap(0, Ordering::Relaxed) as f64 / 1e6;
    Spent {
        drawing: ms(&DRAWING),
        shading: ms(&SHADING),
        textures: ms(&TEXTURES),
        waiting: ms(&WAITING),
        draws: DRAWS.swap(0, Ordering::Relaxed),
        recompiled: ms(&RECOMPILED),
        services: ms(&SERVICES),
        frame_end: ms(&FRAME_END),
        audio: ms(&AUDIO),
        sync: ms(&SYNC),
        syncs: SYNCS.swap(0, Ordering::Relaxed),
        write_backs: std::array::from_fn(|i| WRITE_BACKS[i].swap(0, Ordering::Relaxed)),
        write_back: ms(&WRITE_BACK),
        hardware: ms(&HARDWARE),
        shade_wait: ms(&SHADE_WAIT),
        jit: ms(&JIT_NS),
        jit_programs: JIT_PROGRAMS.swap(0, Ordering::Relaxed),
        fallbacks: std::array::from_fn(|i| FALLBACKS[i].swap(0, Ordering::Relaxed)),
    }
}

/// adds the time until it is dropped to a counter when `TIMING_ENABLED` is true.
pub struct Timer(Option<(&'static AtomicU64, Instant)>);

#[inline(always)]
pub fn time(counter: &'static AtomicU64) -> Timer {
    if TIMING_ENABLED.load(Ordering::Relaxed) {
        Timer(Some((counter, Instant::now())))
    } else {
        Timer(None)
    }
}

impl Drop for Timer {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some((counter, started)) = self.0 {
            counter.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timer_adds_to_its_counter_until_taken() {
        set_timing_enabled(false);
        take();
        {
            let _timer = time(&SHADING);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(take().shading, 0.0);

        set_timing_enabled(true);
        take();
        {
            let _timer = time(&SHADING);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(take().shading >= 2.0);
        assert_eq!(take().shading, 0.0);
        set_timing_enabled(false);
    }
}
