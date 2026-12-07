//! frame interpolation, a picture in between each two of a title's own, for
//! titles that draw one every other refresh. the draws of a frame are
//! matched with the frame before's, by what they draw and how near their
//! places are, and each one that moved is drawn a second time with the float
//! uniforms of its shaders halfway between its own and its match's. that
//! draw goes into twins of the buffers it draws into, see the hardware
//! renderer, and the twin of a screen's buffer is the picture in between.
//! the matrices of a draw are mostly what changes, and halfway between two
//! of them is close to the transform halfway between, for the little a
//! thirtieth of a second moves things.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

#[derive(Default)]
pub(crate) struct FastHasher(u64);

impl Hasher for FastHasher {
    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x517C_C1B7_2722_0A95);
        }
    }
    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517C_C1B7_2722_0A95);
    }
    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
    #[inline(always)]
    fn write_u16(&mut self, i: u16) {
        self.write_u64(i as u64);
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

use crate::registers::*;
use crate::shader::{ShaderUnit, Vec4, FLOAT_UNIFORMS};

/// the vertex shader's float uniforms at a draw.
pub(crate) type Uniforms = [Vec4; FLOAT_UNIFORMS];

/// sparse linear interpolation delta for a moving draw's vertex float uniforms.
/// each entry stores `(uniform_index, before_vec4, delta_vec4)` where
/// `delta = now - before` for moving components and `before = now, delta = 0.0`
/// for stationary or stepped components in that vector.
#[derive(Clone, Debug)]
pub(crate) struct UniformDelta {
    pub(crate) entries: Vec<(u8, Vec4, Vec4)>,
}

impl UniformDelta {
    /// writes the interpolated float uniforms at `t` (`0.0..=1.0`) directly into
    /// the leading `FLOAT_UNIFORMS * 4` words of a staged vertex shading block
    /// initialized from `now`.
    pub(crate) fn apply_words(&self, words: &mut [u32], t: f32) {
        for &(uniform, before, delta) in &self.entries {
            let base = uniform as usize * 4;
            if base + 4 <= words.len() {
                for i in 0..4 {
                    words[base + i] = (before[i] + delta[i] * t).to_bits();
                }
            }
        }
    }

    /// evaluates `now` interpolated at `t` (`0.0..=1.0`) into `out`.
    pub(crate) fn evaluate(&self, now: &Uniforms, out: &mut Uniforms, t: f32) {
        *out = *now;
        for &(uniform, before, delta) in &self.entries {
            out[uniform as usize] = std::array::from_fn(|i| before[i] + delta[i] * t);
        }
    }
}

/// Extracts an orthonormal 3x3 rotation matrix `R` (stored row-major), axis
/// scales `s`, view-space translation `T`, and quality metrics `(max_dot, spread)`
/// from three consecutive uniform rows if they form a 3x4 affine transform
/// `M = [R * diag(s) | T]` (standard 3D model-view / bone / reticle matrices,
/// which have orthogonal columns) or `M = [diag(s) * R | T]` (orthogonal rows).
fn orthogonal_matrix(rows: [Vec4; 3]) -> Option<([[f32; 3]; 3], [f32; 3], [f32; 3], f32, f32)> {
    let dot3 = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let t = [rows[0][3], rows[1][3], rows[2][3]];
    if !t.iter().all(|v| v.is_finite()) {
        return None;
    }

    // 1. Check orthogonal columns (`M = [R * diag(s) | T]`): exact even for
    //    non-uniformly scaled 3D bones and rotated reticles.
    let col_fit = || -> Option<([[f32; 3]; 3], [f32; 3], f32, f32)> {
        let mut cols = [[0.0f32; 3]; 3];
        let mut scales = [0.0f32; 3];
        let mut min_s = f32::INFINITY;
        let mut max_s = 0.0f32;
        for j in 0..3 {
            let v = [rows[0][j], rows[1][j], rows[2][j]];
            let s = dot3(v, v).sqrt();
            if !(s > 1e-4 && s.is_finite()) {
                return None;
            }
            scales[j] = s;
            min_s = min_s.min(s);
            max_s = max_s.max(s);
            cols[j] = [v[0] / s, v[1] / s, v[2] / s];
        }
        let spread = max_s / min_s;
        if !(spread <= 10.0) {
            return None;
        }
        let max_dot = dot3(cols[0], cols[1])
            .abs()
            .max(dot3(cols[0], cols[2]).abs())
            .max(dot3(cols[1], cols[2]).abs());
        if max_dot > 0.45 {
            return None;
        }
        let r_rows = [
            [cols[0][0], cols[1][0], cols[2][0]],
            [cols[0][1], cols[1][1], cols[2][1]],
            [cols[0][2], cols[1][2], cols[2][2]],
        ];
        Some((r_rows, scales, max_dot, spread))
    }();

    // 2. Check orthogonal rows (`M = [diag(s) * R | T]`): covers left-scaled 2D/UI transforms.
    let row_fit = || -> Option<([[f32; 3]; 3], [f32; 3], f32, f32)> {
        let mut r_hat = [[0.0f32; 3]; 3];
        let mut scales = [0.0f32; 3];
        let mut min_s = f32::INFINITY;
        let mut max_s = 0.0f32;
        for k in 0..3 {
            let v = [rows[k][0], rows[k][1], rows[k][2]];
            let s = dot3(v, v).sqrt();
            if !(s > 1e-4 && s.is_finite()) {
                return None;
            }
            scales[k] = s;
            min_s = min_s.min(s);
            max_s = max_s.max(s);
            r_hat[k] = [v[0] / s, v[1] / s, v[2] / s];
        }
        let spread = max_s / min_s;
        if !(spread <= 10.0) {
            return None;
        }
        let max_dot = dot3(r_hat[0], r_hat[1])
            .abs()
            .max(dot3(r_hat[0], r_hat[2]).abs())
            .max(dot3(r_hat[1], r_hat[2]).abs());
        if max_dot > 0.45 {
            return None;
        }
        Some((r_hat, scales, max_dot, spread))
    }();

    let best = match (col_fit, row_fit) {
        (Some(c), Some(r)) => if c.2 <= r.2 { Some(c) } else { Some(r) },
        (Some(c), None) => Some(c),
        (None, Some(r)) => Some(r),
        (None, None) => None,
    };
    best.map(|(r, s, max_dot, spread)| (r, s, t, max_dot, spread))
}

/// Rotation-compensated view-space translation step `T_n - (R_n * R_b^T) * T_b`.
/// Because `T` is in view space (independent of per-axis model/bone scales `s`),
/// rotating `T_b` purely by `R_n * R_b^T` accurately cancels camera-turn lever
/// swings for rigid view matrices, non-uniformly scaled bones, and tiny skyboxes.
fn compensated_translation_step(
    r_b: [[f32; 3]; 3],
    t_b: [f32; 3],
    r_n: [[f32; 3]; 3],
    t_n: [f32; 3],
) -> [f32; 3] {
    let dot3 = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let mut diff = [0.0f32; 3];
    for k in 0..3 {
        let mut expected = 0.0f32;
        for j in 0..3 {
            expected += dot3(r_n[k], r_b[j]) * t_b[j];
        }
        diff[k] = t_n[k] - expected;
    }
    diff
}

/// Euclidean length of a 3D vector.
fn norm3(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

/// Determinant of a 3x3 rotation matrix (distinguishes proper rotations from reflections).
fn det3(r: [[f32; 3]; 3]) -> f32 {
    r[0][0] * (r[1][1] * r[2][2] - r[1][2] * r[2][1])
        - r[0][1] * (r[1][0] * r[2][2] - r[1][2] * r[2][0])
        + r[0][2] * (r[1][0] * r[2][1] - r[1][1] * r[2][0])
}

/// Cosine of the 3D rotation angle between orthonormal matrices `r_b` and `r_n`:
/// `(trace(r_n * r_b^T) - 1) / 2`.
fn rot_cos_angle(r_b: [[f32; 3]; 3], r_n: [[f32; 3]; 3]) -> f32 {
    let dot3 = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let trace = dot3(r_n[0], r_b[0]) + dot3(r_n[1], r_b[1]) + dot3(r_n[2], r_b[2]);
    (trace - 1.0) * 0.5
}

/// how much a component's move from one frame to the next may differ from
/// its move the frame before, before the draw counts as a different one, a
/// jump rather than a move, which is drawn as it is. a model in the distance
/// or the camera going on as it went moves as it did however fast, a camera
/// cutting elsewhere, another model taken for this one or a flag kept in a
/// float do not. 0.85 stays strictly below 1.0 (so 0.0 <-> 1.0 shader flags
/// and full camera cuts still jump) while allowing fast PC mouse flicks
/// (up to ~58 degrees per 33 ms frame) to interpolate smoothly instead of
/// dropping back to 30 fps on flick start and stop.
const JUMP: f32 = 0.85;
const JUMP_PART: f32 = 0.25;

/// whether a component a texture's coordinates may read steps from one
/// round value to another, sixty-fourths, as a sprite's offset into its
/// sheet of them does, rather than moves, as a matrix's does.
fn steps(before: f32, now: f32) -> bool {
    let round = |value: f32| (value * 64.0).fract() == 0.0;
    round(before) && round(now)
}

/// how many draws of the frame before drawn the same way a draw's match is
/// looked for among, around its own place among them.
const NEAREST: usize = 32;

/// for how many frames after jumping a draw that jumps again counts as one
/// that keeps jumping rather than as a camera cutting elsewhere. a sprite's
/// animation that steps every other frame jumps every other frame.
const RESTLESS: u8 = 4;

/// the draws of a frame drawn the same way, see key, in the order they
/// came, how far each one's uniforms moved since the frame before, zero
/// for one it had not, how many frames on a jump still counts as one more
/// of its jumps, see RESTLESS, and which of them a draw of the next frame
/// took for its own.
#[derive(Default)]
struct Drawn {
    uniforms: Vec<Uniforms>,
    moves: Vec<Uniforms>,
    restless: Vec<u8>,
    taken: Vec<bool>,
}

/// the draw of the frame before, among those drawn the same way and not
/// taken yet, whose uniforms placing the vertices are nearest a draw's,
/// around its place among them, the one at its place when that is as near.
/// a title can draw a model twice in an order of its own each frame,
/// Majora's Mask 3D draws the two eyes of the 3D the other way round every
/// other frame, and in the order they came they would swap places.
fn nearest(drawn: &Drawn, place: usize, now: &Uniforms, placing: u128) -> Option<usize> {
    let distance = |before: &Uniforms| {
        let mut total = 0.0f32;
        let mut uniforms = placing;
        while uniforms != 0 {
            let uniform = uniforms.trailing_zeros() as usize;
            uniforms &= uniforms - 1;
            total += before[uniform].iter().zip(&now[uniform]).map(|(before, now)| (before - now).abs()).sum::<f32>();
        }
        // NaN as far as anything gets
        if total.is_nan() { f32::INFINITY } else { total }
    };
    let count = drawn.uniforms.len();
    let around = match count <= NEAREST {
        true => 0..count,
        false => place.saturating_sub(NEAREST / 2)..(place + NEAREST / 2).min(count),
    };
    let own = (place < count && !drawn.taken[place]).then(|| (place, distance(&drawn.uniforms[place])));
    if own.is_some_and(|(_, distance)| distance == 0.0) {
        return own.map(|(place, _)| place);
    }
    let others = around.filter(|&i| i != place && !drawn.taken[i]).map(|i| (i, distance(&drawn.uniforms[i])));
    own.into_iter().chain(others).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i)
}

/// what frame interpolation keeps of the draws of a frame and the one before.
#[derive(Default)]
pub(crate) struct Interpolation {
    /// the uniforms of the frame before's draws, by what they drew.
    before: FastMap<u64, Drawn>,
    /// this frame's so far.
    now: FastMap<u64, Drawn>,
    /// uniforms in between given back, for the next ones rather than
    /// allocating.
    spare: Option<Box<Uniforms>>,
    /// cached reachable-program fingerprints keyed by `(raw_fingerprint, entry_point)`
    /// so stale shader RAM past a short shader's `end` never alters a draw's key.
    reachable_fp: FastMap<(u64, u32), u64>,
    /// the uniforms each program places its vertices with, by its
    /// fingerprint, its entry point, its active boolean uniform flags, the
    /// outputs that place them and those of the textures' coordinates, see
    /// ShaderUnit::uniforms_feeding, as `(direct_placing, indexed_placing, shared)`.
    placing: FastMap<(u64, u32, u16, u16, u16), (u128, u128, u128)>,
    /// this frame's counts, see Matches.
    draws: u32,
    matched: u32,
    moved: u32,
    jumped: u32,
    jumping: u32,
    /// active stereo eye pass (`0` = left / mono, `1` = right), included in `key()`
    /// so Left Eye and Right Eye draws never cross-match in Stereo 3D.
    eye: u8,
}

/// how the draws of a frame went, see Interpolation::frame_done. of those
/// the frame before had too, those that moved, those that jumped, and those
/// that jumped a few frames before too, see RESTLESS, as a batch of sprites
/// sorted anew every frame or a flag that flips does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Matches {
    pub draws: u32,
    pub matched: u32,
    pub moved: u32,
    pub jumped: u32,
    pub jumping: u32,
}

impl Matches {
    /// whether the picture in between looks right. most of the draws were
    /// there the frame before, and few of those that had not jumped lately
    /// jumped now, as everything does when the camera cuts to somewhere else.
    pub fn smooth(&self) -> bool {
        self.moved > 0 && self.matched * 2 >= self.draws && self.jumped * 4 <= self.matched
    }
}

impl Interpolation {
    /// sets the active stereo eye pass (`0` = left / mono, `1` = right) mixed
    /// into draw keys so Stereo 3D left and right eye draws never cross-match.
    pub(crate) fn set_eye(&mut self, eye: u8) {
        self.eye = eye;
    }

    /// the uniforms halfway between the draw's and those of the frame
    /// before's draw that matches it, for drawing it again in between, none
    /// when they are the same or it has no match or it jumped, or nothing
    /// is drawn in between. the draw's own are kept for the next frame's to
    /// match. a draw through a geometry shader is left as it is. give the
    /// uniforms back once drawn with.
    pub(crate) fn draw(
        &mut self,
        registers: &[u32],
        vertex: &ShaderUnit,
        geometry: Option<&ShaderUnit>,
        indexed: bool,
        between: bool,
    ) -> Option<Box<Uniforms>> {
        let delta = self.draw_delta(registers, vertex, geometry, indexed, between)?;
        let mut out = self.spare.take().unwrap_or_else(|| Box::new([[0.0; 4]; FLOAT_UNIFORMS]));
        delta.evaluate(&vertex.float_uniforms, &mut out, 0.5);
        Some(out)
    }

    fn cached_reachable_fp(&mut self, unit: &ShaderUnit) -> u64 {
        const MAX_CACHE: usize = 1024;
        let raw = unit.fingerprint();
        let cache_key = (raw, unit.entry_point);
        if let Some(&fp) = self.reachable_fp.get(&cache_key) {
            return fp;
        }
        if self.reachable_fp.len() >= MAX_CACHE {
            self.reachable_fp.clear();
        }
        let fp = unit.reachable_fingerprint();
        self.reachable_fp.insert(cache_key, fp);
        fp
    }

    /// matches a draw against the previous frame and returns a sparse linear
    /// uniform delta usable at any `t` in `0.0..=1.0`, or `None` if stationary,
    /// unmatched, geometry-shaded, or jumped.
    pub(crate) fn draw_delta(
        &mut self,
        registers: &[u32],
        vertex: &ShaderUnit,
        geometry: Option<&ShaderUnit>,
        indexed: bool,
        between: bool,
    ) -> Option<UniformDelta> {
        self.draws += 1;
        let v_fp = self.cached_reachable_fp(vertex);
        let g_fp = geometry.map(|g| self.cached_reachable_fp(g));
        let key = key(registers, v_fp, vertex.entry_point, g_fp, geometry.map(|g| g.entry_point), indexed, self.eye);
        let now_drawn = self.now.entry(key).or_default();
        now_drawn.uniforms.push(*vertex.float_uniforms);
        now_drawn.moves.push([[0.0; 4]; FLOAT_UNIFORMS]);
        now_drawn.restless.push(0);
        let place = now_drawn.uniforms.len() - 1;
        if !between {
            return None;
        }
        if geometry.is_some() {
            self.matched += self.before.get(&key).is_some_and(|before| place < before.uniforms.len()) as u32;
            return None;
        }
        let (outputs, coordinates) = crate::raster::placing_outputs(registers);
        let placing_key = (v_fp, vertex.entry_point, vertex.bool_uniforms, outputs, coordinates);
        let (direct_placing, indexed_placing, shared_mask) = match self.placing.get(&placing_key) {
            Some(&masks) => masks,
            None => {
                if self.placing.len() >= 1024 {
                    self.placing.clear();
                }
                let masks = vertex.uniforms_feeding(outputs, coordinates);
                self.placing.insert(placing_key, masks);
                masks
            }
        };
        let mask = direct_placing | indexed_placing | shared_mask;
        let indexed_bank = indexed_placing | shared_mask;
        let drawn = self.before.get_mut(&key)?;
        let found = nearest(drawn, place, &now_drawn.uniforms[place], mask)?;
        drawn.taken[found] = true;
        let (before, moved_before, restless) = (&drawn.uniforms[found], &drawn.moves[found], drawn.restless[found]);
        let (now, moved_now, still_restless) = (&now_drawn.uniforms[place], &mut now_drawn.moves[place], &mut now_drawn.restless[place]);
        *still_restless = restless.saturating_sub(1);
        // only the uniforms placing the vertices can move, the rest are as
        // the frame has them, so only those are looked at (a few of the 96)
        let bits = || {
            let mut left = mask;
            std::iter::from_fn(move || {
                (left != 0).then(|| {
                    let uniform = left.trailing_zeros() as usize;
                    left &= left - 1;
                    uniform
                })
            })
        };
        for uniform in bits() {
            moved_now[uniform] = std::array::from_fn(|i| now[uniform][i] - before[uniform][i]);
        }
        self.matched += 1;
        let shared = |uniform: usize| shared_mask & (1 << uniform) != 0;
        // what moves, the components that changed of the uniforms placing
        // the vertices, but for steps of those the coordinates may read
        let moves = |uniform: usize, before: f32, now: f32| before != now && !(shared(uniform) && steps(before, now));
        if !bits().any(|uniform| before[uniform] != now[uniform]) {
            return None;
        }
        let mut entries = Vec::new();
        let mut jumped = false;

        // Detect 3x4 orthogonal affine transform matrices (view matrices, scaled
        // character/bone model-view matrices, skybox matrices, and 2D HUD/reticle
        // transforms) in BOTH direct placing uniforms and indexed bone palettes
        // (never straddling the direct/indexed boundary). Validate rotation in
        // scale-normalized direction space and translation against both rotated
        // camera lever compensation and raw view-space displacement, and enforce
        // whole-skeleton coherence on active bones so fast camera shake + running
        // limb/wing animation never freezes half of Pit's skeleton at `t = 1.0`.
        let mut validated_matrix_mask = 0u128;
        let mut skipped_matrix_mask = 0u128;
        let mut direct_tail: Option<(usize, [f32; 3], [f32; 3], [f32; 3], [f32; 3])> = None;
        let mut bone_root_ref: Option<([f32; 3], [f32; 3], [f32; 3], [f32; 3])> = None;
        let matrix_at = |idx: usize| -> Option<([[f32; 3]; 3], [f32; 3], [f32; 3], [[f32; 3]; 3], [f32; 3], [f32; 3], f32, f32)> {
            let b_rows = [before[idx], before[idx + 1], before[idx + 2]];
            let n_rows = [now[idx], now[idx + 1], now[idx + 2]];
            let (r_b, s_b, t_b, dot_b, spr_b) = orthogonal_matrix(b_rows)?;
            let (r_n, s_n, t_n, dot_n, spr_n) = orthogonal_matrix(n_rows)?;
            Some((r_b, s_b, t_b, r_n, s_n, t_n, dot_b.max(dot_n), spr_b.max(spr_n)))
        };
        let mut u = 0usize;
        while u + 2 < FLOAT_UNIFORMS {
            let triple = 0b111u128 << u;
            let in_direct = (direct_placing & triple) == triple;
            let in_indexed = (indexed_bank & triple) == triple;
            if in_direct || in_indexed {
                if let Some((r_b, s_b, t_b, r_n, s_n, t_n, max_dot, spread)) = matrix_at(u) {
                    // Only look ahead by 1 slot inside the same bank when the current
                    // triple looks noisy/sheared, so an adjacent unrelated uniform
                    // (e.g. row 3 of a 4x4 matrix) never steals rows 0..1 of a clean
                    // 3x4 transform while contiguous bone palettes stay aligned.
                    if (spread > 2.0 || max_dot > 0.08) && u + 3 < FLOAT_UNIFORMS {
                        let next_triple = 0b111u128 << (u + 1);
                        let same_bank = (in_direct && (direct_placing & next_triple) == next_triple)
                            || (in_indexed && (indexed_bank & next_triple) == next_triple);
                        if same_bank {
                            if let Some((_, _, _, _, _, _, next_dot, next_spread)) = matrix_at(u + 1) {
                                if next_spread * 1.35 < spread
                                    || (next_spread <= spread * 1.1 && next_dot + 0.04 < max_dot)
                                {
                                    u += 1;
                                    continue;
                                }
                            }
                        }
                    }
                    let scales_ok = (0..3).all(|k| s_n[k] >= s_b[k] * 0.5 && s_n[k] <= s_b[k] * 2.0);
                    if !scales_ok && in_direct {
                        u += 1;
                        continue;
                    }
                    let mut matrix_valid = scales_ok;
                    if matrix_valid {
                        let prev_rows: [Vec4; 3] = std::array::from_fn(|k| {
                            std::array::from_fn(|i| before[u + k][i] - moved_before[u + k][i])
                        });
                        let prev_mat = orthogonal_matrix(prev_rows).filter(|(_, s_p, _, _, _)| {
                            (0..3).all(|k| s_b[k] >= s_p[k] * 0.5 && s_b[k] <= s_p[k] * 2.0)
                        });
                        let mut rot_step = 0.0f32;
                        let mut rot_accel = 0.0f32;
                        for k in 0..3 {
                            for j in 0..3 {
                                let step = (r_n[k][j] - r_b[k][j]).abs();
                                rot_step = rot_step.max(step);
                                let accel = match prev_mat {
                                    Some((r_p, _, _, _, _)) => ((r_n[k][j] - r_b[k][j]) - (r_b[k][j] - r_p[k][j])).abs(),
                                    None => step,
                                };
                                rot_accel = rot_accel.max(accel);
                            }
                        }
                        let cos_theta = rot_cos_angle(r_b, r_n);
                        let same_handedness = det3(r_b) * det3(r_n) > 0.0;
                        let has_validated_direct = (validated_matrix_mask & direct_placing) != 0;
                        let rot_ok = if in_indexed && has_validated_direct {
                            same_handedness && (rot_step.min(rot_accel) <= JUMP || cos_theta >= -0.75)
                        } else {
                            rot_step.min(rot_accel) <= JUMP
                        };
                        if !rot_ok {
                            matrix_valid = false;
                        } else {
                            let now_phys = compensated_translation_step(r_b, t_b, r_n, t_n);
                            let (t_accel, prev_speed) = match prev_mat {
                                Some((r_p, _, t_p, _, _)) => {
                                    let prev_phys = compensated_translation_step(r_p, t_p, r_b, t_b);
                                    let diff = [
                                        now_phys[0] - prev_phys[0],
                                        now_phys[1] - prev_phys[1],
                                        now_phys[2] - prev_phys[2],
                                    ];
                                    (norm3(diff), norm3(prev_phys))
                                }
                                None => (norm3(now_phys), 0.0),
                            };
                            let raw_now = [t_n[0] - t_b[0], t_n[1] - t_b[1], t_n[2] - t_b[2]];
                            let prev_raw = [moved_before[u][3], moved_before[u + 1][3], moved_before[u + 2][3]];
                            let (raw_accel, prev_raw_speed) = match prev_mat {
                                Some(_) => (
                                    norm3([
                                        raw_now[0] - prev_raw[0],
                                        raw_now[1] - prev_raw[1],
                                        raw_now[2] - prev_raw[2],
                                    ]),
                                    norm3(prev_raw),
                                ),
                                None => (norm3(raw_now), 0.0),
                            };
                            let t_mag = norm3(t_b).max(norm3(t_n));
                            let rot_lever = rot_step.max(rot_accel) * t_mag;
                            let is_identity_rot = rot_step < 1e-4
                                && (r_b[0][0] - 1.0).abs() < 1e-3
                                && (r_b[1][1] - 1.0).abs() < 1e-3
                                && (r_b[2][2] - 1.0).abs() < 1e-3;
                            let base_limit = if is_identity_rot { 160.0 } else { 25.0 };
                            let prev_was_jump = restless == RESTLESS;
                            let comp_ok = t_accel <= base_limit
                                || t_accel <= JUMP_PART * t_mag
                                || t_accel <= 0.5 * prev_speed
                                || t_accel <= 1.2 * rot_lever
                                || norm3(now_phys) <= base_limit
                                || (prev_was_jump && norm3(now_phys) <= JUMP_PART * t_mag);
                            let raw_ok = raw_accel <= base_limit
                                || raw_accel <= JUMP_PART * t_mag
                                || raw_accel <= 0.5 * prev_raw_speed
                                || norm3(raw_now) <= base_limit
                                || (prev_was_jump && norm3(raw_now) <= JUMP_PART * t_mag);
                            if !comp_ok && !raw_ok {
                                matrix_valid = false;
                            }
                        }
                    }
                    if matrix_valid {
                        validated_matrix_mask |= triple;
                        if in_direct {
                            direct_tail = Some((u + 3, s_b, t_b, s_n, t_n));
                        } else if bone_root_ref.is_none() {
                            bone_root_ref = Some((s_b, t_b, s_n, t_n));
                        }
                    } else if in_direct {
                        jumped = true;
                        break;
                    } else {
                        // Distinguish an active character bone near the skeleton's root bone
                        // in BOTH `before` and `now` from a stale leftover bone slot from an
                        // earlier draw: active bones reject the whole draw (zero partial limb
                        // stretching), while leftover slots skip atomically as all 3 rows.
                        let effective_root = bone_root_ref.or_else(|| {
                            direct_tail
                                .filter(|&(end, ..)| end == u)
                                .map(|(_, sb, tb, sn, tn)| (sb, tb, sn, tn))
                        });
                        let is_first_indexed_triple = (validated_matrix_mask & indexed_bank) == 0
                            && (skipped_matrix_mask & indexed_bank) == 0
                            && ((indexed_placing & triple) == triple || (shared_mask & triple) == triple);
                        let is_active_bone = match effective_root {
                            Some((s_root_b, t_root_b, s_root_n, t_root_n)) => {
                                let matches_root = |s_root: [f32; 3], t_root: [f32; 3], s_bone: [f32; 3], t_bone: [f32; 3]| {
                                    let s_root_avg = (s_root[0] + s_root[1] + s_root[2]) / 3.0;
                                    let s_bone_avg = (s_bone[0] + s_bone[1] + s_bone[2]) / 3.0;
                                    let scale_match = s_bone_avg >= s_root_avg * 0.55 && s_bone_avg <= s_root_avg * 1.8;
                                    let dist = norm3([t_bone[0] - t_root[0], t_bone[1] - t_root[1], t_bone[2] - t_root[2]]);
                                    scale_match && dist <= 100.0 * s_root_avg.max(1.0)
                                };
                                matches_root(s_root_b, t_root_b, s_b, t_b)
                                    && matches_root(s_root_n, t_root_n, s_n, t_n)
                            }
                            None => is_first_indexed_triple,
                        };
                        if is_active_bone {
                            jumped = true;
                            break;
                        }
                        skipped_matrix_mask |= triple;
                    }
                    u += 3;
                    continue;
                }
            }
            u += 1;
        }

        // a component jumps when its move differs from its move the frame
        // before by more than JUMP says. NaN and infinity compare false,
        // and jump
        let jumps = |before: f32, now: f32, moved_before: f32| {
            let change = (now - before - moved_before).abs();
            !(change <= JUMP || change <= JUMP_PART * before.abs().max(now.abs()))
        };
        if !jumped {
            for uniform in bits() {
                let (before, now, moved_before) = (&before[uniform], &now[uniform], &moved_before[uniform]);
                if (skipped_matrix_mask & (1u128 << uniform)) != 0 {
                    continue;
                }
                let matrix_ok = (validated_matrix_mask & (1u128 << uniform)) != 0;
                let moving: [bool; 4] = if matrix_ok {
                    std::array::from_fn(|i| before[i] != now[i])
                } else {
                    std::array::from_fn(|i| moves(uniform, before[i], now[i]))
                };
                if !moving.contains(&true) {
                    continue;
                }
                let jumping: [bool; 4] = if matrix_ok {
                    [false; 4]
                } else {
                    std::array::from_fn(|i| moving[i] && jumps(before[i], now[i], moved_before[i]))
                };
                if jumping.contains(&true) {
                    // Only jumping direct position uniforms reject the whole draw here;
                    // stale/non-matrix leftover slots in `indexed_bank` skip cleanly.
                    if (direct_placing & (1u128 << uniform)) != 0 {
                        jumped = true;
                        break;
                    }
                    continue;
                }
                let base: Vec4 = std::array::from_fn(|i| if moving[i] { before[i] } else { now[i] });
                let delta: Vec4 = std::array::from_fn(|i| if moving[i] { now[i] - before[i] } else { 0.0 });
                entries.push((uniform as u8, base, delta));
            }
        }
        if jumped {
            match restless {
                0 => self.jumped += 1,
                _ => self.jumping += 1,
            }
            *still_restless = RESTLESS;
            return None;
        }
        if entries.is_empty() {
            // what moved jumped (shared only), and is as the frame has it
            return None;
        }
        self.moved += 1;
        Some(UniformDelta { entries })
    }

    /// takes back the uniforms draw gave.
    pub(crate) fn give_back(&mut self, uniforms: Box<Uniforms>) {
        self.spare = Some(uniforms);
    }

    /// evaluates `delta` at `t` into the reusable spare uniforms buffer.
    pub(crate) fn evaluate_spare(&mut self, delta: &UniformDelta, now: &Uniforms, t: f32) -> Box<Uniforms> {
        let mut out = self.spare.take().unwrap_or_else(|| Box::new([[0.0; 4]; FLOAT_UNIFORMS]));
        delta.evaluate(now, &mut out, t);
        out
    }

    /// the frame is done, its draws are the ones the next frame's match,
    /// and how they matched the frame before's.
    pub(crate) fn frame_done(&mut self) -> Matches {
        let matches = Matches { draws: self.draws, matched: self.matched, moved: self.moved, jumped: self.jumped, jumping: self.jumping };
        let mut older = std::mem::replace(&mut self.before, std::mem::take(&mut self.now));
        for drawn in self.before.values_mut() {
            drawn.taken.clear();
            drawn.taken.resize(drawn.uniforms.len(), false);
        }
        // emptied, with the lists of the draws that frame had, which the
        // next one mostly draws too
        older.retain(|_, drawn| {
            let kept = !drawn.uniforms.is_empty();
            drawn.uniforms.clear();
            drawn.moves.clear();
            drawn.restless.clear();
            kept
        });
        self.now = older;
        (self.draws, self.matched, self.moved, self.jumped, self.jumping) = (0, 0, 0, 0, 0);
        self.eye = 0;
        matches
    }
}

/// what a draw draws, the same from frame to frame for a model drawn the
/// same way, its reachable programs, the active layout of its vertex arrays
/// and the buffers it draws into and its first texture. not where the arrays
/// are (including `REG_VERTEX_OFFSET`, which is ignored for indexed draws and
/// used as a ring-buffer cursor for streamed non-indexed draws): Kid Icarus:
/// Uprising streams its vertices through a ring, so a model's arrays are
/// somewhere else every frame, and keyed by address or stale vertex offset
/// more than half its draws had no match and nothing was drawn in between.
fn key(
    registers: &[u32],
    vertex_fp: u64,
    vertex_entry: u32,
    geometry_fp: Option<u64>,
    geometry_entry: Option<u32>,
    indexed: bool,
    eye: u8,
) -> u64 {
    let mix = |hash: u64, word: u64| (hash.rotate_left(5) ^ word).wrapping_mul(0x517C_C1B7_2722_0A95);
    // from an odd start, so that words of zero still count
    let mut hash = mix(mix(0x9E37_79B9_7F4A_7C15, vertex_fp), vertex_entry as u64);
    if let (Some(g_fp), Some(g_entry)) = (geometry_fp, geometry_entry) {
        hash = mix(mix(mix(hash, 1), g_fp), g_entry as u64);
    }
    // Hash only the active attribute formats and active loaders (component_count > 0
    // feeding at least one attribute < num_attrs) so stale unused loader slots
    // left over from prior skinned/3D draws never break matching for 2D/HUD or
    // simpler meshes.
    let num_attrs = (((registers[REG_VS_NUM_INPUT_ATTRIBUTES] & 0xF) + 1) as usize).min(12);
    let fmt_mask = if num_attrs >= 12 { (1u64 << 48) - 1 } else { (1u64 << (num_attrs * 4)) - 1 };
    let attr_formats = (registers[REG_ATTRIBUTE_FORMAT_LOW] as u64
        | (((registers[REG_ATTRIBUTE_FORMAT_HIGH] & 0xFFFF) as u64) << 32))
        & fmt_mask;
    let fixed_mask = ((registers[REG_ATTRIBUTE_FORMAT_HIGH] >> 16) & 0xFFF) & ((1u32 << num_attrs) - 1);
    hash = mix(hash, num_attrs as u64);
    hash = mix(hash, attr_formats);
    hash = mix(hash, fixed_mask as u64);
    for i in 0..REG_ATTRIBUTE_LOADER_COUNT {
        let base = REG_ATTRIBUTE_LOADER + i * REG_ATTRIBUTE_LOADER_STRIDE;
        let word1 = registers[base + 1];
        let word2 = registers[base + 2];
        let comp_count = ((word2 >> 28) & 0xF).min(12);
        if comp_count == 0 {
            continue;
        }
        let comps = word1 as u64 | (((word2 & 0xFFFF) as u64) << 32);
        let feeds_active = (0..comp_count).any(|slot| ((comps >> (slot * 4)) & 0xF) < num_attrs as u64);
        if !feeds_active {
            continue;
        }
        let comp_mask = if comp_count >= 12 { (1u64 << 48) - 1 } else { (1u64 << (comp_count * 4)) - 1 };
        let stride = (word2 >> 16) & 0xFF;
        hash = mix(hash, ((i as u64) << 16) | ((comp_count as u64) << 8) | stride as u64);
        hash = mix(hash, comps & comp_mask);
    }
    hash = mix(hash, indexed as u64);
    if indexed {
        hash = mix(hash, (registers[REG_INDEX_ARRAY] >> 31) as u64);
    }
    // Key by framebuffer dimensions & formats rather than raw VRAM addresses so
    // double-buffered 3D color/depth render targets (e.g. KIU's 0x18000000 / 0x18080000
    // swap) keep matching cleanly from frame to frame while distinct offscreen passes
    // (shadow maps, bloom, bottom screen) stay separate.
    // `REG_VERTEX_OFFSET` is intentionally omitted: PICA200 ignores it for indexed
    // draws (leaving stale offsets from prior non-indexed particle/ribbon draws),
    // and non-indexed ring-buffered draws advance it frame-to-frame.
    let others = [
        REG_VERTEX_COUNT,
        REG_PRIMITIVE_CONFIG,
        REG_GEOSTAGE_CONFIG,
        REG_FRAMEBUFFER_DIMENSIONS,
        REG_COLOR_BUFFER_FORMAT,
        REG_DEPTH_BUFFER_FORMAT,
        REG_TEXTURE0_ADDRESS,
    ];
    for register in others {
        hash = mix(hash, registers[register] as u64);
    }
    hash = mix(hash, eye as u64);
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registers(vertices: u32) -> Vec<u32> {
        let mut registers = vec![0; 0x300];
        registers[REG_VERTEX_COUNT] = vertices;
        registers
    }

    fn unit(x: f32) -> ShaderUnit {
        let mut unit = ShaderUnit::new();
        unit.float_uniforms[0] = [1.0, 0.0, 0.0, x];
        unit.float_uniforms[1] = [0.0, 1.0, 0.0, 2.0];
        unit
    }

    /// a draw that moved between two frames is drawn in between halfway,
    /// one that stayed or is new is not drawn again, and draws of the same
    /// model match in the order they come.
    /// a model whose vertices are somewhere else every frame, streamed
    /// through a ring, is still the same draw; one with another layout is not.
    #[test]
    fn draws_match_wherever_their_vertices_are() {
        let mut interpolation = Interpolation::default();
        let mut at = registers(3);
        at[REG_ATTRIBUTE_BASE] = 0x1000;
        at[REG_ATTRIBUTE_LOADER] = 0x20;
        at[REG_INDEX_ARRAY] = 0x8000_0100;
        assert!(interpolation.draw(&at, &unit(0.0), None, true, true).is_none());
        interpolation.frame_done();

        let mut moved = at.clone();
        moved[REG_ATTRIBUTE_BASE] = 0x2000;
        moved[REG_ATTRIBUTE_LOADER] = 0x40;
        moved[REG_INDEX_ARRAY] = 0x8000_0200;
        let between = interpolation.draw(&moved, &unit(0.5), None, true, true).expect("the same model");
        interpolation.give_back(between);
        let mut other = moved.clone();
        other[REG_ATTRIBUTE_FORMAT_LOW] = 1;
        assert!(interpolation.draw(&other, &unit(0.5), None, true, true).is_none(), "another layout");
        assert_eq!(interpolation.frame_done(), Matches { draws: 2, matched: 1, moved: 1, jumped: 0, jumping: 0 });
    }

    #[test]
    fn draws_match_the_frame_before_in_order() {
        let mut interpolation = Interpolation::default();
        assert!(interpolation.draw(&registers(3), &unit(0.0), None, true, true).is_none(), "nothing before");
        assert!(interpolation.draw(&registers(3), &unit(4.0), None, true, true).is_none());
        assert!(interpolation.draw(&registers(6), &unit(1.0), None, true, true).is_none());
        let first = interpolation.frame_done();
        assert_eq!(first, Matches { draws: 3, matched: 0, moved: 0, jumped: 0, jumping: 0 });
        assert!(!first.smooth());

        let between = interpolation.draw(&registers(3), &unit(0.5), None, true, true).expect("moved");
        assert_eq!(between[0], [1.0, 0.0, 0.0, 0.25]);
        assert_eq!(between[1], [0.0, 1.0, 0.0, 2.0]);
        interpolation.give_back(between);
        let between = interpolation.draw(&registers(3), &unit(4.2), None, true, true).expect("the second matches the second");
        assert!((between[0][3] - 4.1).abs() < 1e-6);
        interpolation.give_back(between);
        assert!(interpolation.draw(&registers(6), &unit(1.0), None, true, true).is_none(), "stayed");
        assert!(interpolation.draw(&registers(9), &unit(1.0), None, true, true).is_none(), "new");
        let second = interpolation.frame_done();
        assert_eq!(second, Matches { draws: 4, matched: 3, moved: 2, jumped: 0, jumping: 0 });
        assert!(second.smooth());
    }

    /// a uniform the coordinates may read too that jumps is as the frame has
    /// it, while what only places the vertices moves, and the draw does not
    /// count as a jump.
    #[test]
    fn a_shared_uniform_that_jumps_stays_as_the_frame_has_it() {
        // o0.x = c0 . v0, o0.y = c[a0.x + 20] . v0, o2 = c[a0.x + 20]
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (0x20 << 12);
        program.program[1] = (0x02 << 26) | (1 << 19) | ((0x20 + 20) << 12) | 1;
        program.program[2] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[3] = 0x22 << 26;
        program.descriptors[0] = 0x8 | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.descriptors[1] = 0x4 | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        let at = |x: f32, shared: f32| {
            let mut unit = program.clone();
            unit.float_uniforms[0] = [1.0, 0.0, 0.0, x];
            unit.float_uniforms[20] = [shared, 0.0, 0.0, 0.0];
            unit
        };
        let mut interpolation = Interpolation::default();
        for (x, shared) in [(0.0, 0.3), (0.1, 5.0)] {
            if let Some(between) = interpolation.draw(&registers, &at(x, shared), None, true, true) {
                interpolation.give_back(between);
            }
            interpolation.frame_done();
        }
        let between = interpolation.draw(&registers, &at(0.2, -5.0), None, true, true).expect("its place moved");
        assert!((between[0][3] - 0.15).abs() < 1e-6);
        assert_eq!(between[20][0], -5.0, "the shared one as the frame has it");
        interpolation.give_back(between);
        assert_eq!(interpolation.frame_done().jumped, 0);
        assert!(interpolation.draw(&registers, &at(0.2, 6.0), None, true, true).is_none(), "only the shared one changed, and jumped");
    }

    /// a model going on as it went moves in between however fast, through
    /// zero too, once it has moved a frame. its first move that fast jumps.
    #[test]
    fn going_on_as_before_moves_however_fast() {
        let mut interpolation = Interpolation::default();
        let mut moved = Vec::new();
        for x in [-16.3, -5.7, 5.1, 16.2, 27.5] {
            let between = interpolation.draw(&registers(3), &unit(x), None, true, true);
            moved.push(between.is_some());
            if let Some(between) = between {
                interpolation.give_back(between);
            }
            interpolation.frame_done();
        }
        assert_eq!(moved, [false, false, true, true, true], "nothing before, then the first move jumps");
    }

    /// a draw that jumps frame after frame, a batch of sprites sorted anew
    /// each frame, is drawn as it is and counts apart, the frame is still
    /// smooth for the rest of its draws. one that jumps after moving counts
    /// as a jump.
    #[test]
    fn draws_that_keep_jumping_count_apart() {
        let mut interpolation = Interpolation::default();
        let mut frame = |batch: f32, model: f32| {
            let batch = interpolation.draw(&registers(3), &unit(batch), None, true, true);
            let model = interpolation.draw(&registers(4), &unit(model), None, true, true);
            for between in [batch, model].into_iter().flatten() {
                interpolation.give_back(between);
            }
            interpolation.frame_done()
        };
        frame(0.0, 0.0);
        frame(5.0, 0.1);
        assert_eq!(frame(-5.0, 0.2), Matches { draws: 2, matched: 2, moved: 1, jumped: 0, jumping: 1 });
        let matches = frame(5.0, 0.3);
        assert!(matches.smooth() && matches.jumping == 1);
        assert_eq!(frame(-5.0, 9.0).jumped, 1, "the model jumped after moving");
        // an animation stepping every other frame
        let mut interpolation = Interpolation::default();
        let jumps: Vec<(u32, u32)> = [0.0, 0.0, 5.0, 5.0, 10.0, 10.0, 15.0]
            .into_iter()
            .map(|x| {
                if let Some(between) = interpolation.draw(&registers(3), &unit(x), None, true, true) {
                    interpolation.give_back(between);
                }
                let matches = interpolation.frame_done();
                (matches.jumped, matches.jumping)
            })
            .collect();
        assert_eq!(jumps, [(0, 0), (0, 0), (1, 0), (0, 0), (0, 1), (0, 0), (0, 1)]);
    }

    /// a model drawn twice, the two eyes of the 3D, in the other order the
    /// next frame, matches the draw nearest it, not the one in its place.
    #[test]
    fn draws_drawn_the_other_way_round_match_the_nearest() {
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers(3), &unit(-3.7), None, true, true);
        interpolation.draw(&registers(3), &unit(3.7), None, true, true);
        interpolation.frame_done();
        let right = interpolation.draw(&registers(3), &unit(3.8), None, true, true).expect("the right eye");
        assert!((right[0][3] - 3.75).abs() < 1e-6);
        interpolation.give_back(right);
        let left = interpolation.draw(&registers(3), &unit(-3.6), None, true, true).expect("the left eye");
        assert!((left[0][3] + 3.65).abs() < 1e-6);
        interpolation.give_back(left);
        assert_eq!(interpolation.frame_done(), Matches { draws: 2, matched: 2, moved: 2, jumped: 0, jumping: 0 });
    }

    /// a draw whose uniforms jump, as a matrix does when the camera cuts or
    /// a flag kept in a float flips, is drawn as it is, and a frame where
    /// most of them jump is not smooth.
    #[test]
    fn jumps_are_not_drawn_in_between() {
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers(3), &unit(100.0), None, true, true);
        interpolation.draw(&registers(4), &unit(0.0), None, true, true);
        interpolation.frame_done();
        let between = interpolation.draw(&registers(3), &unit(120.0), None, true, true).expect("a fifth of its distance");
        interpolation.give_back(between);
        assert!(interpolation.draw(&registers(4), &unit(1.0), None, true, true).is_none(), "a flag flipped");
        let matches = interpolation.frame_done();
        assert_eq!(matches, Matches { draws: 2, matched: 2, moved: 1, jumped: 1, jumping: 0 });
        assert!(!matches.smooth());
        interpolation.draw(&registers(3), &unit(200.0), None, true, true);
        assert_eq!(interpolation.frame_done().jumped, 1, "five sixths of its distance");
    }

    /// a draw through a geometry shader is drawn as it is, and never
    /// matches one without it.
    #[test]
    fn geometry_shaders_are_drawn_as_they_are() {
        let mut interpolation = Interpolation::default();
        let geometry = unit(0.0);
        interpolation.draw(&registers(3), &unit(0.0), Some(&geometry), true, true);
        interpolation.frame_done();
        assert!(interpolation.draw(&registers(3), &unit(0.2), None, true, true).is_none(), "no geometry stage");
        assert!(interpolation.draw(&registers(3), &unit(0.2), Some(&geometry), true, true).is_none());
        assert_eq!(interpolation.frame_done(), Matches { draws: 2, matched: 1, moved: 0, jumped: 0, jumping: 0 });
    }

    /// only the uniforms that place the vertices move in between, a
    /// texture's offset into a sheet of sprites stays as the frame has it,
    /// and its jumping does not count.
    #[test]
    fn only_what_places_the_vertices_moves() {
        // o0 = c0 . v0, o2 = c1, with o0 the position and o2 a texture's
        // coordinates
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (0x20 << 12);
        program.program[1] = (0x13 << 26) | (0x02 << 21) | (0x21 << 12);
        program.program[2] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        let at = |x: f32, sprite: f32| {
            let mut unit = program.clone();
            unit.float_uniforms[0] = [1.0, 0.0, 0.0, x];
            unit.float_uniforms[1] = [sprite, 0.0, 0.0, 0.0];
            unit
        };
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers, &at(0.0, 0.25), None, true, true);
        interpolation.frame_done();
        let between = interpolation.draw(&registers, &at(0.4, 0.5), None, true, true).expect("moved");
        assert_eq!(between[0], [1.0, 0.0, 0.0, 0.2]);
        assert_eq!(between[1], [0.5, 0.0, 0.0, 0.0], "the next sprite, not half of each");
        interpolation.give_back(between);
        interpolation.frame_done();
        assert!(interpolation.draw(&registers, &at(0.4, 0.75), None, true, true).is_none(), "only the sprite changed");
        interpolation.frame_done();
        assert!(interpolation.draw(&registers, &at(0.6, 9.0), None, true, true).is_some(), "the sprite's jump does not count");
    }

    /// uniforms the coordinates may read through an address register too,
    /// a block that holds both a sprite's place and its offset into its
    /// sheet, move but for steps between round values, the offsets'.
    #[test]
    fn shared_uniforms_move_but_for_round_steps() {
        // o0 = c[a0.x + 20] . v0, o2 = c[a0.x + 20]
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[1] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 20) << 12);
        program.program[2] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut registers = registers(3);
        registers[REG_SHADER_OUTPUT_TOTAL] = 3;
        registers[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        registers[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;
        let at = |x: f32| {
            let mut unit = program.clone();
            unit.float_uniforms[20] = [1.0, 0.0, 0.0, x];
            unit
        };
        let mut interpolation = Interpolation::default();
        interpolation.draw(&registers, &at(0.25), None, true, true);
        interpolation.frame_done();
        assert!(interpolation.draw(&registers, &at(0.5), None, true, true).is_none(), "a step between round values");
        interpolation.frame_done();
        interpolation.draw(&registers, &at(0.3), None, true, true);
        interpolation.frame_done();
        let between = interpolation.draw(&registers, &at(0.4), None, true, true).expect("a move");
        assert!((between[20][3] - 0.35).abs() < 1e-6);
    }

    #[test]
    fn draw_delta_evaluates_smoothly_at_arbitrary_t() {
        let mut interpolation = Interpolation::default();
        assert!(interpolation.draw_delta(&registers(3), &unit(1.0), None, true, true).is_none());
        interpolation.frame_done();
        let now_unit = unit(1.4);
        let delta = interpolation.draw_delta(&registers(3), &now_unit, None, true, true).expect("moved");

        let mut words: Vec<u32> = now_unit.float_uniforms.as_flattened().iter().map(|v| v.to_bits()).collect();
        for (t, expected) in [(0.0f32, 1.0), (0.25, 1.1), (0.5, 1.2), (0.75, 1.3), (1.0, 1.4)] {
            let mut w = words.clone();
            delta.apply_words(&mut w, t);
            let actual = f32::from_bits(w[3]);
            assert!((actual - expected).abs() < 1e-5, "at t={t}: got {actual}, expected {expected}");
            // Stationary uniform stays untouched.
            assert_eq!(f32::from_bits(w[7]), 2.0);
        }
        words.clear();
    }

    #[test]
    fn fast_mouse_flick_stays_smooth_while_flag_and_cut_jump() {
        let mut interpolation = Interpolation::default();
        let rot_unit = |angle_deg: f32| {
            let rad = angle_deg.to_radians();
            let mut u = unit(0.0);
            u.float_uniforms[0] = [rad.cos(), -rad.sin(), 0.0, 0.0];
            u.float_uniforms[1] = [rad.sin(), rad.cos(), 0.0, 0.0];
            u
        };

        // Frame 1: stationary at 0 deg.
        interpolation.draw(&registers(3), &rot_unit(0.0), None, true, true);
        interpolation.frame_done();

        // Frame 2: sudden 45-degree mouse flick (sin(45) ~= 0.707 > old 0.5, < 0.85).
        let flick = interpolation.draw(&registers(3), &rot_unit(45.0), None, true, true).expect("45 deg flick must interpolate");
        interpolation.give_back(flick);
        assert!(interpolation.frame_done().smooth());

        // Frame 3: mouse flick stops abruptly (0 deg delta after 45 deg delta).
        assert!(interpolation.draw(&registers(3), &rot_unit(45.0), None, true, true).is_none());
        let stopped = interpolation.frame_done();
        assert_eq!(stopped.jumped, 0, "stopping after a 45 deg flick must not count as a jump");

        // Frame 4: sudden 120-degree camera cut must still jump and suppress interpolation.
        assert!(interpolation.draw(&registers(3), &rot_unit(165.0), None, true, true).is_none());
        assert_eq!(interpolation.frame_done().jumped, 1, "120 deg camera cut must jump");
    }

    #[test]
    fn rigid_view_matrix_rotation_far_from_origin_does_not_false_jump() {
        let mut interpolation = Interpolation::default();
        // Build a 3x4 view matrix `M = [R(yaw) | -R(yaw) * P]` at world position `P` (~2000 units from origin).
        let view_unit = |yaw_deg: f32, pos: [f32; 3]| {
            let r = yaw_deg.to_radians();
            let (c, s) = (r.cos(), r.sin());
            let r0 = [c, 0.0, s];
            let r1 = [0.0, 1.0, 0.0];
            let r2 = [-s, 0.0, c];
            let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
            let mut u = ShaderUnit::new();
            u.float_uniforms[0] = [r0[0], r0[1], r0[2], -dot(r0, pos)];
            u.float_uniforms[1] = [r1[0], r1[1], r1[2], -dot(r1, pos)];
            u.float_uniforms[2] = [r2[0], r2[1], r2[2], -dot(r2, pos)];
            u
        };

        let regs = registers(3);
        interpolation.draw(&regs, &view_unit(0.0, [2000.0, 20.0, 1500.0]), None, true, true);
        interpolation.frame_done();

        // Small 3-degree turn swings Tx/Tz by >100 world units, yet world position only stepped 4 units:
        // must interpolate smoothly with zero false jumps!
        let turned = interpolation
            .draw(&regs, &view_unit(3.0, [2004.0, 20.0, 1500.0]), None, true, true)
            .expect("3 deg turn far from origin must interpolate");
        interpolation.give_back(turned);
        assert!(interpolation.frame_done().smooth());

        // Reversing turn direction (-3 deg -> +2 deg) swings Tx/Tz by >150 units in the opposite sign:
        // must STILL stay smooth!
        let reversed = interpolation
            .draw(&regs, &view_unit(-2.0, [2006.0, 20.0, 1502.0]), None, true, true)
            .expect("reversing turn far from origin must interpolate");
        interpolation.give_back(reversed);
        assert!(interpolation.frame_done().smooth());

        // Real camera cut (teleport 1500 units away with same orientation) must still jump.
        assert!(
            interpolation.draw(&regs, &view_unit(-2.0, [500.0, 20.0, 200.0]), None, true, true).is_none(),
            "real world-space camera teleport must jump"
        );
        assert_eq!(interpolation.frame_done().jumped, 1);
    }

    #[test]
    fn scaled_bone_skybox_and_2d_cursor_matrices_stay_smooth() {
        let regs = registers(3);

        // 1. Non-uniform scaled character/bone matrix (Pit s ~ 12..19) rotating 15 deg.
        let mut interp = Interpolation::default();
        let bone = |yaw_deg: f32, tx: f32| {
            let r = yaw_deg.to_radians();
            let (c, s) = (r.cos(), r.sin());
            let mut u = ShaderUnit::new();
            u.float_uniforms[0] = [12.0 * c, 0.0, 12.0 * s, tx];
            u.float_uniforms[1] = [0.0, 19.0, 0.0, -70.0];
            u.float_uniforms[2] = [-8.5 * s, 0.0, 8.5 * c, 150.0];
            u
        };
        interp.draw(&regs, &bone(0.0, 290.0), None, true, true);
        interp.frame_done();
        let between = interp.draw(&regs, &bone(15.0, 296.0), None, true, true).expect("scaled bone 15 deg turn must interpolate");
        interp.give_back(between);
        assert!(interp.frame_done().smooth());

        // 2. Tiny-scale skybox matrix (`s = 0.004`, `T = -2100`) moving slightly must not divide-by-s blow up.
        let mut interp = Interpolation::default();
        let sky = |yaw_deg: f32, tx: f32| {
            let r = yaw_deg.to_radians();
            let (c, s) = (r.cos(), r.sin());
            let mut u = ShaderUnit::new();
            u.float_uniforms[0] = [0.004 * c, 0.0, 0.004 * s, tx];
            u.float_uniforms[1] = [0.0, 0.004, 0.0, 60.0];
            u.float_uniforms[2] = [-0.004 * s, 0.0, 0.004 * c, 240.0];
            u
        };
        interp.draw(&regs, &sky(0.0, -2100.0), None, true, true);
        interp.frame_done();
        let between = interp.draw(&regs, &sky(4.0, -2094.0), None, true, true).expect("tiny-scale skybox must interpolate");
        interp.give_back(between);
        assert!(interp.frame_done().smooth());

        // 3. Fast 2D cursor/HUD flick (identity rotation, 100 px reversal) must stay smooth.
        let mut interp = Interpolation::default();
        let hud = |x: f32, y: f32| {
            let mut u = ShaderUnit::new();
            u.float_uniforms[0] = [1.0, 0.0, 0.0, x];
            u.float_uniforms[1] = [0.0, 1.0, 0.0, y];
            u.float_uniforms[2] = [0.0, 0.0, 1.0, 0.0];
            u
        };
        interp.draw(&regs, &hud(0.0, 0.0), None, true, true);
        interp.frame_done();
        let b1 = interp.draw(&regs, &hud(60.0, -20.0), None, true, true).expect("60px cursor flick must interpolate");
        interp.give_back(b1);
        assert!(interp.frame_done().smooth());
        let b2 = interp.draw(&regs, &hud(-30.0, 10.0), None, true, true).expect("cursor reversal must interpolate");
        interp.give_back(b2);
        assert!(interp.frame_done().smooth());
    }

    #[test]
    fn double_buffered_color_and_depth_addresses_still_match_draws() {
        let mut interpolation = Interpolation::default();
        let mut buf_a = registers(150);
        buf_a[REG_FRAMEBUFFER_DIMENSIONS] = (399 << 12) | 240;
        buf_a[REG_COLOR_BUFFER_FORMAT] = 0;
        buf_a[REG_COLOR_BUFFER_ADDRESS] = 0x300_0000;
        buf_a[REG_DEPTH_BUFFER_ADDRESS] = 0x306_0000;

        let mut buf_b = buf_a.clone();
        buf_b[REG_COLOR_BUFFER_ADDRESS] = 0x301_0000;
        buf_b[REG_DEPTH_BUFFER_ADDRESS] = 0x307_0000;

        interpolation.draw(&buf_a, &unit(1.0), None, true, true);
        interpolation.frame_done();
        let between = interpolation
            .draw(&buf_b, &unit(1.4), None, true, true)
            .expect("double-buffered render target swap must keep matching");
        interpolation.give_back(between);
        assert!(interpolation.frame_done().smooth());
    }

    /// Skinned bone palettes and multi-arc 3D reticles store 3x4 model-view bone
    /// matrices in `shared` (indexed via `a0.x` by both position and texcoord/normal
    /// paths). All 3 rows of every active bone must validate and interpolate atomically
    /// across fast camera flicks (including round-step components), while an unused
    /// leftover jumped bone slot skips atomically as a whole 3-row matrix.
    #[test]
    fn shared_skinned_bone_matrices_interpolate_atomically_without_row_tearing() {
        // o0 = c[a0.x + 32] . v0, o2 = c[a0.x + 32]  => c[32..96] are all `shared`
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (1 << 19) | ((0x20 + 32) << 12);
        program.program[1] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 32) << 12);
        program.program[2] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut regs = registers(36);
        regs[REG_SHADER_OUTPUT_TOTAL] = 3;
        regs[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        regs[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;

        // Build a 3x4 model-view bone matrix `M = [R_yaw * diag(s) | R_yaw * p]`
        let write_bone = |u: &mut ShaderUnit, base: usize, yaw_deg: f32, s: [f32; 3], p: [f32; 3]| {
            let r = yaw_deg.to_radians();
            let (c, sn) = (r.cos(), r.sin());
            let t = [c * p[0] + sn * p[2], p[1], -sn * p[0] + c * p[2]];
            u.float_uniforms[base] = [c * s[0], 0.0, sn * s[2], t[0]];
            u.float_uniforms[base + 1] = [0.0, s[1], 0.0, t[1]];
            u.float_uniforms[base + 2] = [-sn * s[0], 0.0, c * s[2], t[2]];
        };

        let mut frame_before = program.clone();
        // Bones 0..2 at c[32..40]: active scaled bones rotating under a fast camera flick.
        write_bone(&mut frame_before, 32, 0.0, [15.0, 15.0, 15.0], [0.0, -95.0, -525.0]);
        write_bone(&mut frame_before, 35, 0.0, [15.0, 15.0, 15.0], [10.0, -95.0, -525.0]);
        // Bone 3 at c[41..43]: leftover unused slot from a prior draw that flips 180 deg.
        write_bone(&mut frame_before, 41, 0.0, [1.0, 1.0, 1.0], [100.0, -120.0, -540.0]);

        let mut frame_now = program.clone();
        // Fast 16-degree flick swings Tx by ~145 units (far above scalar JUMP = 0.85).
        write_bone(&mut frame_now, 32, 16.0, [15.0, 15.0, 15.0], [0.0, -94.0, -525.0]);
        write_bone(&mut frame_now, 35, 16.0, [15.0, 15.0, 15.0], [10.0, -94.0, -525.0]);
        write_bone(&mut frame_now, 41, 180.0, [1.0, 1.0, 1.0], [-160.0, -120.0, -480.0]);

        let mut interpolation = Interpolation::default();
        assert!(interpolation.draw(&regs, &frame_before, None, true, true).is_none());
        interpolation.frame_done();

        let between = interpolation
            .draw(&regs, &frame_now, None, true, true)
            .expect("active shared bone matrices must interpolate cleanly");
        // Every row of both active bones (32..34 and 35..37) must be halfway between before and now —
        // zero rows frozen at `now` (which previously sheared Pit's torso and split the reticle).
        for row in 32..38 {
            for col in 0..4 {
                let expected = 0.5 * (frame_before.float_uniforms[row][col] + frame_now.float_uniforms[row][col]);
                assert!(
                    (between[row][col] - expected).abs() < 1e-4,
                    "active shared bone row {row} col {col} tore: got {}, expected {expected}",
                    between[row][col]
                );
            }
        }
        // The 180-deg jumped leftover bone slot (41..43) must skip atomically as all 3 rows at `now`.
        for row in 41..44 {
            assert_eq!(
                between[row], frame_now.float_uniforms[row],
                "jumped shared bone slot row {row} must stay atomically at `now`"
            );
        }
        interpolation.give_back(between);
        assert!(interpolation.frame_done().smooth());
    }

    /// Non-uniformly scaled rotated 3D model-view matrices `M = [R * diag(s) | T]`
    /// have orthogonal columns (not rows), and an adjacent non-matrix uniform right
    /// before them (e.g. `u=28` before `u=29..31`) must never steal rows `0..1`.
    #[test]
    fn column_orthogonal_rotated_matrix_and_lookahead_alignment_stay_smooth() {
        let regs = registers(6);
        let make_unit = |yaw_deg: f32, p: [f32; 3]| {
            let r = yaw_deg.to_radians();
            let (c, sn) = (r.cos(), r.sin());
            let s = [4.97f32, 4.97, 3.11];
            let t = [c * p[0] + sn * p[2], p[1], -sn * p[0] + c * p[2]];
            let mut u = ShaderUnit::new();
            // Adjacent unrelated uniform at u=28 with mismatched scale/components.
            u.float_uniforms[28] = [1.0, 0.35, 17.91, 0.055];
            // Clean 3x4 column-orthogonal matrix at u=29..31 (at 45 deg, row dot is ~0.44 > 0.25!).
            u.float_uniforms[29] = [c * s[0], 0.0, sn * s[2], t[0]];
            u.float_uniforms[30] = [0.0, s[1], 0.0, t[1]];
            u.float_uniforms[31] = [-sn * s[0], 0.0, c * s[2], t[2]];
            u
        };

        let mut interpolation = Interpolation::default();
        let before = make_unit(45.0, [0.0, 0.2, 76.0]);
        let now = make_unit(60.0, [0.0, 0.18, 76.0]);
        interpolation.draw(&regs, &before, None, true, true);
        interpolation.frame_done();

        let between = interpolation
            .draw(&regs, &now, None, true, true)
            .expect("45->60 deg non-uniform column-orthogonal matrix at u=29..31 must not false-jump");
        for row in 29..32 {
            for col in 0..4 {
                let expected = 0.5 * (before.float_uniforms[row][col] + now.float_uniforms[row][col]);
                assert!(
                    (between[row][col] - expected).abs() < 1e-4,
                    "row {row} col {col}: got {}, expected {expected}",
                    between[row][col]
                );
            }
        }
        interpolation.give_back(between);
        assert!(interpolation.frame_done().smooth());
    }

    /// Running + violent left-right camera shaking combined with locally flapping
    /// wings / swinging arms (`c[32..]` in indexed/shared bone bank) must keep all
    /// active bones smooth across reversal frames without freezing any limb at `now`.
    #[test]
    fn camera_shake_reversal_and_flapping_limb_stay_smooth() {
        // o0 = c[a0.x + 32] . v0, o2 = c[a0.x + 32]  => c[32..96] are in `shared`
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (1 << 19) | ((0x20 + 32) << 12);
        program.program[1] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 32) << 12);
        program.program[2] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut regs = registers(36);
        regs[REG_SHADER_OUTPUT_TOTAL] = 3;
        regs[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        regs[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;

        let write_bone = |u: &mut ShaderUnit, base: usize, yaw_deg: f32, pitch_deg: f32, s: [f32; 3], t: [f32; 3]| {
            let (cy, sy) = (yaw_deg.to_radians().cos(), yaw_deg.to_radians().sin());
            let (cp, sp) = (pitch_deg.to_radians().cos(), pitch_deg.to_radians().sin());
            // R_y(yaw) * R_x(pitch) * diag(s)
            u.float_uniforms[base] = [cy * s[0], sy * sp * s[1], sy * cp * s[2], t[0]];
            u.float_uniforms[base + 1] = [0.0, cp * s[1], -sp * s[2], t[1]];
            u.float_uniforms[base + 2] = [-sy * s[0], cy * sp * s[1], cy * cp * s[2], t[2]];
        };

        let make_frame = |cam_yaw: f32, limb_flap: f32| {
            let mut u = program.clone();
            // Bone 0 (torso/root at c[32..34]) moves smoothly with camera yaw.
            write_bone(&mut u, 32, cam_yaw, 0.0, [1.0, 1.0, 1.0], [0.0, -20.0, -100.0]);
            // Bone 1 (wing/arm at c[35..37]) rotates strongly locally while keeping
            // T near Pit's shoulder (`T` does not orbit around origin via R_limb!).
            write_bone(&mut u, 35, cam_yaw, limb_flap, [1.1, 0.9, 1.0], [2.0, -18.0, -98.0]);
            u
        };

        let f0 = make_frame(-28.0, -20.0);
        let f1 = make_frame(0.0, 5.0);
        // Violent camera shake reversal (0 -> -28 -> +28) + wing flap reversal.
        let f2 = make_frame(28.0, 25.0);

        let mut interpolation = Interpolation::default();
        assert!(interpolation.draw(&regs, &f0, None, true, true).is_none());
        interpolation.frame_done();
        if let Some(b1) = interpolation.draw(&regs, &f1, None, true, true) {
            interpolation.give_back(b1);
        }
        interpolation.frame_done();

        let between = interpolation
            .draw(&regs, &f2, None, true, true)
            .expect("camera shake reversal + flapping wing must interpolate smoothly");
        for row in 32..38 {
            for col in 0..4 {
                let expected = 0.5 * (f1.float_uniforms[row][col] + f2.float_uniforms[row][col]);
                assert!(
                    (between[row][col] - expected).abs() < 1e-4,
                    "bone row {row} col {col} froze/tore during shake reversal: got {}, expected {expected}",
                    between[row][col]
                );
            }
        }
        interpolation.give_back(between);
        assert!(interpolation.frame_done().smooth());
    }

    /// If an active limb bone near the character's root bone genuinely teleports or
    /// flips >90 degrees, the entire draw must fall back cleanly to `now` (`None`,
    /// `jumped = 1`) rather than interpolating the torso and freezing only that limb.
    /// Meanwhile, a distant/different-scale leftover bone slot in `shared` must still
    /// skip atomically without rejecting the active character or reticle.
    #[test]
    fn active_skinned_bone_extreme_jump_rejects_whole_draw_without_stretching() {
        // c0..2 direct root matrix (for distance/scale reference), c[a0.x + 32] shared bones
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (0x10 << 21) | (0x20 << 12); // r0 = c0 . v0
        program.program[1] = (0x02 << 26) | (0x11 << 21) | (0x21 << 12); // r1 = c1 . v0
        program.program[2] = (0x02 << 26) | (0x12 << 21) | (0x22 << 12); // r2 = c2 . v0
        program.program[3] = (0x00 << 26) | (0x10 << 21) | (0x10 << 12) | (0x11 << 7); // r0 = r0 + r1
        program.program[4] = (0x00 << 26) | (0x00 << 21) | (0x10 << 12) | (0x12 << 7); // o0 = r0 + r2
        program.program[5] = (0x02 << 26) | (1 << 19) | ((0x20 + 32) << 12); // o0 = c[a0.x + 32] . v0
        program.program[6] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 32) << 12); // o2 = c[a0.x + 32]
        program.program[7] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut regs = registers(36);
        regs[REG_SHADER_OUTPUT_TOTAL] = 3;
        regs[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        regs[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;

        let write_mat = |u: &mut ShaderUnit, base: usize, yaw_deg: f32, s: f32, t: [f32; 3]| {
            let (c, sn) = (yaw_deg.to_radians().cos(), yaw_deg.to_radians().sin());
            u.float_uniforms[base] = [c * s, 0.0, sn * s, t[0]];
            u.float_uniforms[base + 1] = [0.0, s, 0.0, t[1]];
            u.float_uniforms[base + 2] = [-sn * s, 0.0, c * s, t[2]];
        };

        // Case A: Active limb bone at c[32..34] (same scale s=1.0, nearby T=[15, 0, -100]) flips 175 deg
        // while root c[0..2] barely moves -> WHOLE draw must jump (`is_none()`), zero partial tearing!
        let mut before = program.clone();
        write_mat(&mut before, 0, 0.0, 1.0, [0.0, 0.0, -100.0]);
        write_mat(&mut before, 32, 0.0, 1.0, [15.0, 0.0, -100.0]);

        let mut now = program.clone();
        write_mat(&mut now, 0, 2.0, 1.0, [1.0, 0.0, -100.0]);
        write_mat(&mut now, 32, 175.0, 1.0, [15.0, 0.0, -100.0]);

        let mut interp = Interpolation::default();
        interp.draw(&regs, &before, None, true, true);
        interp.frame_done();
        assert!(
            interp.draw(&regs, &now, None, true, true).is_none(),
            "extreme jump of an active limb bone must reject the whole draw rather than stretching Pit"
        );
        assert_eq!(interp.frame_done().jumped, 1);

        // Case B: Distant/mismatched-scale leftover bone slot (c[35..37] with s=15.0 at T=[600, -120, -600])
        // snaps 180 deg, while root c[0..2] (s=1.0, T=[0,0,-100]) and active bone c[32..34] (s=1.0) move
        // smoothly -> must interpolate active matrices and skip c[35..37] atomically.
        let mut before_b = program.clone();
        write_mat(&mut before_b, 0, 0.0, 1.0, [0.0, 0.0, -100.0]);
        write_mat(&mut before_b, 32, 0.0, 1.0, [5.0, 0.0, -100.0]);
        write_mat(&mut before_b, 35, 0.0, 15.0, [600.0, -120.0, -600.0]);

        let mut now_b = program.clone();
        write_mat(&mut now_b, 0, 5.0, 1.0, [2.0, 0.0, -100.0]);
        write_mat(&mut now_b, 32, 5.0, 1.0, [7.0, 0.0, -100.0]);
        write_mat(&mut now_b, 35, 180.0, 15.0, [-600.0, -120.0, -600.0]);

        let mut interp_b = Interpolation::default();
        interp_b.draw(&regs, &before_b, None, true, true);
        interp_b.frame_done();
        let between = interp_b
            .draw(&regs, &now_b, None, true, true)
            .expect("leftover distant bone slot must skip without breaking active character");
        assert!((between[32][3] - 6.0).abs() < 1e-4);
        assert_eq!(between[35], now_b.float_uniforms[35]);
        assert_eq!(between[36], now_b.float_uniforms[36]);
        assert_eq!(between[37], now_b.float_uniforms[37]);
        interp_b.give_back(between);
        assert!(interp_b.frame_done().smooth());
    }

    /// When a vertex shader gates skeletal skinning (`c[a0.x + 32]`) behind a boolean
    /// uniform (`IfU b0`), non-skinned static draws (`bool_uniforms = 0`) must ignore
    /// stale leftover values sitting in `c[32..]` while skinned draws (`bool_uniforms = 1`)
    /// still track and interpolate them.
    #[test]
    fn bool_uniform_disabled_skinning_branch_ignores_leftover_bones() {
        let mut program = ShaderUnit::new();
        // 0: IfU b0, dest=2 (else), count=1
        // 1: dp4 o0, c[a0.x + 32], v0   (then: skinned path)
        // 2: dp4 o0, c0, v0             (else: static path)
        // 3: End
        program.program[0] = (0x27 << 26) | (2 << 10) | 1;
        program.program[1] = (0x02 << 26) | (1 << 19) | ((0x20 + 32) << 12);
        program.program[2] = (0x02 << 26) | (0x20 << 12);
        program.program[3] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let regs = registers(3);

        // Static draw (b0 = 0): leftover c[32] jumps wildly, yet c0 moves smoothly and interpolates.
        let make_static = |x: f32, stale_bone: f32| {
            let mut u = program.clone();
            u.bool_uniforms = 0;
            u.float_uniforms[0] = [1.0, 0.0, 0.0, x];
            u.float_uniforms[32] = [stale_bone, 0.0, 0.0, 0.0];
            u
        };
        let mut interp = Interpolation::default();
        interp.draw(&regs, &make_static(1.0, -50.0), None, true, true);
        interp.frame_done();
        let between = interp
            .draw(&regs, &make_static(1.4, 99.0), None, true, true)
            .expect("static mesh with b0=0 must ignore stale c[32]");
        assert!((between[0][3] - 1.2).abs() < 1e-5);
        assert_eq!(between[32][0], 99.0, "untouched leftover c[32] remains at `now`");
        interp.give_back(between);
        assert!(interp.frame_done().smooth());

        // Skinned draw (b0 = 1): c[32] IS active and interpolates smoothly.
        let make_skinned = |tx: f32| {
            let mut u = program.clone();
            u.bool_uniforms = 1;
            u.float_uniforms[32] = [1.0, 0.0, 0.0, tx];
            u
        };
        let mut interp_s = Interpolation::default();
        interp_s.draw(&regs, &make_skinned(1.0), None, true, true);
        interp_s.frame_done();
        let between_s = interp_s
            .draw(&regs, &make_skinned(1.4), None, true, true)
            .expect("skinned mesh with b0=1 must interpolate c[32]");
        assert!((between_s[32][3] - 1.2).abs() < 1e-5);
        interp_s.give_back(between_s);
        assert!(interp_s.frame_done().smooth());
    }

    /// World-space skeletal limbs under a validated direct camera view matrix can whip
    /// through >60 deg (`cos_theta >= -0.75`, positive determinant) in one 30 fps frame
    /// during running + camera skew/shake; all 3 rows of both view and bone matrices must
    /// interpolate smoothly without tearing sub-meshes apart.
    #[test]
    fn fast_world_space_limb_rotation_under_validated_view_matrix_stays_smooth() {
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (0x10 << 21) | (0x20 << 12); // r0 = c0 . v0
        program.program[1] = (0x02 << 26) | (0x11 << 21) | (0x21 << 12); // r1 = c1 . v0
        program.program[2] = (0x02 << 26) | (0x12 << 21) | (0x22 << 12); // r2 = c2 . v0
        program.program[3] = (0x00 << 26) | (0x10 << 21) | (0x10 << 12) | (0x11 << 7); // r0 = r0 + r1
        program.program[4] = (0x00 << 26) | (0x00 << 21) | (0x10 << 12) | (0x12 << 7); // o0 = r0 + r2
        program.program[5] = (0x02 << 26) | (1 << 19) | ((0x20 + 32) << 12); // o0 = c[a0.x + 32] . v0
        program.program[6] = (0x13 << 26) | (0x02 << 21) | (1 << 19) | ((0x20 + 32) << 12); // o2 = c[a0.x + 32]
        program.program[7] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let mut regs = registers(36);
        regs[REG_SHADER_OUTPUT_TOTAL] = 3;
        regs[REG_SHADER_OUTPUT_MAP] = 0x0302_0100;
        regs[REG_SHADER_OUTPUT_MAP + 2] = 0x1F1F_0D0C;

        let write_mat = |u: &mut ShaderUnit, base: usize, yaw_deg: f32, s: f32, t: [f32; 3]| {
            let (c, sn) = (yaw_deg.to_radians().cos(), yaw_deg.to_radians().sin());
            u.float_uniforms[base] = [c * s, 0.0, sn * s, t[0]];
            u.float_uniforms[base + 1] = [0.0, s, 0.0, t[1]];
            u.float_uniforms[base + 2] = [-sn * s, 0.0, c * s, t[2]];
        };

        let mut before = program.clone();
        write_mat(&mut before, 0, 0.0, 1.0, [0.0, 0.0, -50.0]);
        write_mat(&mut before, 32, 0.0, 1.0, [10.0, 0.0, -45.0]);

        let mut now = program.clone();
        // Direct view matrix rotates smoothly (20 deg <= JUMP); world-space limb whips 110 deg (cos = -0.342 >= -0.75).
        write_mat(&mut now, 0, 20.0, 1.0, [1.0, 0.0, -50.0]);
        write_mat(&mut now, 32, 110.0, 1.0, [12.0, 0.0, -44.0]);

        let mut interp = Interpolation::default();
        interp.draw(&regs, &before, None, true, true);
        interp.frame_done();
        let between = interp
            .draw(&regs, &now, None, true, true)
            .expect("110-deg proper limb rotation under valid direct view matrix must stay smooth");
        for row in [0usize, 1, 2, 32, 33, 34] {
            for col in 0..4 {
                let expected = 0.5 * (before.float_uniforms[row][col] + now.float_uniforms[row][col]);
                assert!(
                    (between[row][col] - expected).abs() < 1e-4,
                    "row {row} col {col}: got {}, expected {expected}",
                    between[row][col]
                );
            }
        }
        interp.give_back(between);
        assert!(interp.frame_done().smooth());
    }

    /// When `bool_uniforms` pruning leaves `shared_mask == 0` (`indexed_placing` only):
    /// 1. A jumping non-matrix stale slot in `indexed_placing` does not trigger scalar rejection.
    /// 2. Direct view matrix `c[0..2]` does not pollute `bone_root_ref` for `c[29..]`.
    /// 3. Leftover slots whose `now` looks near `bone_root_ref` while `before` was distant or
    ///    mismatched-scale skip atomically instead of rejecting the whole draw.
    #[test]
    fn indexed_placing_stale_non_matrix_and_before_now_leftover_isolation() {
        // Direct view c[0..2] + indexed c[a0.x + 29] feeding only position o0 (no texcoord reads -> shared == 0).
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (0x10 << 21) | (0x20 << 12); // r0 = c0 . v0
        program.program[1] = (0x02 << 26) | (0x11 << 21) | (0x21 << 12); // r1 = c1 . v0
        program.program[2] = (0x02 << 26) | (0x12 << 21) | (0x22 << 12); // r2 = c2 . v0
        program.program[3] = (0x00 << 26) | (0x10 << 21) | (0x10 << 12) | (0x11 << 7); // r0 = r0 + r1
        program.program[4] = (0x00 << 26) | (0x13 << 21) | (0x10 << 12) | (0x12 << 7); // r3 = r0 + r2
        program.program[5] = (0x02 << 26) | (0x14 << 21) | (1 << 19) | ((0x20 + 29) << 12); // r4 = c[a0.x + 29] . v0
        program.program[6] = (0x00 << 26) | (0x00 << 21) | (0x13 << 12) | (0x14 << 7); // o0 = r3 + r4
        program.program[7] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();
        let regs = registers(36);

        let write_mat = |u: &mut ShaderUnit, base: usize, yaw_deg: f32, s: f32, t: [f32; 3]| {
            let (c, sn) = (yaw_deg.to_radians().cos(), yaw_deg.to_radians().sin());
            u.float_uniforms[base] = [c * s, 0.0, sn * s, t[0]];
            u.float_uniforms[base + 1] = [0.0, s, 0.0, t[1]];
            u.float_uniforms[base + 2] = [-sn * s, 0.0, c * s, t[2]];
        };

        let mut before = program.clone();
        // Direct view at origin [0,0,0]; Bone 0 at [500,0,0].
        write_mat(&mut before, 0, 0.0, 1.0, [0.0, 0.0, 0.0]);
        write_mat(&mut before, 29, 0.0, 1.0, [500.0, 0.0, 0.0]);
        // Stale c[32..34] sits near direct view [2,0,0] (far from Bone 0) and flips 180 deg.
        write_mat(&mut before, 32, 0.0, 1.0, [2.0, 0.0, 0.0]);
        // Stale c[35..37] sits 3900 units away in `before`, happens to land near Bone 0 in `now`.
        write_mat(&mut before, 35, 0.0, 1.0, [3900.0, 0.0, 0.0]);
        // Stale c[38..40] has scale 5.0 in `before`, scale 1.0 near Bone 0 in `now`.
        write_mat(&mut before, 38, 0.0, 5.0, [506.0, 0.0, 0.0]);
        // Jumping non-matrix stale vector at c[50] in `indexed_placing`.
        before.float_uniforms[50] = [0.0, 0.0, 0.0, -10.0];

        let mut now = program.clone();
        write_mat(&mut now, 0, 5.0, 1.0, [1.0, 0.0, 0.0]);
        write_mat(&mut now, 29, 5.0, 1.0, [502.0, 0.0, 0.0]);
        write_mat(&mut now, 32, 180.0, 1.0, [2.0, 0.0, 0.0]);
        write_mat(&mut now, 35, 175.0, 1.0, [505.0, 0.0, 0.0]);
        write_mat(&mut now, 38, 0.0, 1.0, [506.0, 0.0, 0.0]);
        now.float_uniforms[50] = [0.0, 0.0, 0.0, 50.0];

        let mut interp = Interpolation::default();
        interp.draw(&regs, &before, None, true, true);
        interp.frame_done();
        let between = interp
            .draw(&regs, &now, None, true, true)
            .expect("leftover/stale indexed slots must skip cleanly without rejecting active draw");
        assert!((between[29][3] - 501.0).abs() < 1e-4, "Bone 0 should interpolate");
        for stale in [32usize, 33, 34, 35, 36, 37, 38, 39, 40, 50] {
            assert_eq!(between[stale], now.float_uniforms[stale], "stale uniform {stale} stays at now");
        }
        interp.give_back(between);
        assert!(interp.frame_done().smooth());
    }

    /// Stale `REG_VERTEX_OFFSET` changes left behind by prior non-indexed particle/ribbon
    /// draws must not invalidate indexed 3D mesh keys, and stale `REG_INDEX_ARRAY` format
    /// bits must not invalidate non-indexed draws.
    #[test]
    fn stale_vertex_offset_across_indexed_draws_still_matches() {
        let mut interp = Interpolation::default();
        let mut regs = registers(528);
        regs[REG_VERTEX_OFFSET] = 0;
        regs[REG_INDEX_ARRAY] = 0x8000_0000;
        assert!(interp.draw(&regs, &unit(0.0), None, true, true).is_none());
        interp.frame_done();

        // Simulate a non-indexed particle draw leaving REG_VERTEX_OFFSET = 7 before
        // the next frame's indexed 3D meshes.
        regs[REG_VERTEX_OFFSET] = 7;
        let between = interp
            .draw(&regs, &unit(0.4), None, true, true)
            .expect("indexed draw must match despite stale REG_VERTEX_OFFSET");
        assert!((between[0][3] - 0.2).abs() < 1e-6);
        interp.give_back(between);
        assert!(interp.frame_done().smooth());

        // Non-indexed draws must also ignore stale REG_INDEX_ARRAY format bits and
        // ring-buffered REG_VERTEX_OFFSET advances.
        let mut non_idx = registers(6);
        non_idx[REG_VERTEX_OFFSET] = 2;
        non_idx[REG_INDEX_ARRAY] = 0x0000_0000;
        interp.draw(&non_idx, &unit(1.0), None, false, true);
        interp.frame_done();

        non_idx[REG_VERTEX_OFFSET] = 14;
        non_idx[REG_INDEX_ARRAY] = 0x8000_0000;
        let between = interp
            .draw(&non_idx, &unit(1.4), None, false, true)
            .expect("non-indexed draw must match despite stale REG_INDEX_ARRAY and ring offset");
        assert!((between[0][3] - 1.2).abs() < 1e-6);
        interp.give_back(between);
        assert!(interp.frame_done().smooth());
    }

    /// Stale unused attribute loaders (`component_count == 0` or referencing only
    /// inactive attributes >= `num_attrs`) left over from prior skinned 3D draws
    /// must not break matching, while real changes to an active loader still separate keys.
    #[test]
    fn stale_unused_attribute_loaders_do_not_break_matching() {
        let mut interp = Interpolation::default();
        let mut regs = registers(6);
        // 2 active attributes (0 and 1), loader 0 active with 2 components, stride 16.
        regs[REG_VS_NUM_INPUT_ATTRIBUTES] = 1; // 2 attributes (0, 1)
        regs[REG_ATTRIBUTE_FORMAT_LOW] = 0x0000_00FF;
        regs[REG_ATTRIBUTE_FORMAT_HIGH] = 1 << 28;
        let l0 = REG_ATTRIBUTE_LOADER;
        regs[l0 + 1] = 0x0000_0010; // attrs 0, 1
        regs[l0 + 2] = (2 << 28) | (16 << 16);

        interp.draw(&regs, &unit(0.0), None, true, true);
        interp.frame_done();

        // Dirty disabled loaders 4 & 5 (`component_count == 0`), an inactive loader 3
        // pointing only at attribute 5 (>= num_attrs), and stale high format nibbles.
        let mut dirty = regs.clone();
        dirty[REG_ATTRIBUTE_LOADER + 4 * REG_ATTRIBUTE_LOADER_STRIDE + 1] = 4;
        dirty[REG_ATTRIBUTE_LOADER + 5 * REG_ATTRIBUTE_LOADER_STRIDE + 1] = 5;
        dirty[REG_ATTRIBUTE_LOADER + 3 * REG_ATTRIBUTE_LOADER_STRIDE + 1] = 5;
        dirty[REG_ATTRIBUTE_LOADER + 3 * REG_ATTRIBUTE_LOADER_STRIDE + 2] = (1 << 28) | (8 << 16);
        dirty[REG_ATTRIBUTE_FORMAT_LOW] |= 0xABCD_0000; // attrs 4..7 unused

        let between = interp
            .draw(&dirty, &unit(0.4), None, true, true)
            .expect("stale unused loaders and inactive attribute formats must not break matching");
        assert!((between[0][3] - 0.2).abs() < 1e-6);
        interp.give_back(between);

        // Changing the active loader's stride MUST still produce a distinct key.
        let mut active_changed = regs.clone();
        active_changed[l0 + 2] = (2 << 28) | (24 << 16);
        assert!(
            interp.draw(&active_changed, &unit(0.4), None, true, true).is_none(),
            "changing an active loader stride must separate keys"
        );
        let m = interp.frame_done();
        assert_eq!((m.draws, m.matched, m.moved), (2, 1, 1));
    }

    /// Stale instructions and operand descriptors left in shader RAM past a short
    /// shader's `end` must not alter its interpolation key, while changing a
    /// reachable instruction or operand descriptor must separate keys.
    #[test]
    fn stale_shader_ram_past_end_does_not_break_reachable_fingerprint() {
        let make_short_shader = |x: f32, stale_insn: u32, stale_desc: u32, reach_desc: u32| {
            let mut s = ShaderUnit::new();
            // pc=0: DP4 o0, c0, v0 (uses descriptor 0); pc=1: END
            s.program[0] = (0x02 << 26) | (0x20 << 12);
            s.program[1] = 0x22 << 26;
            // Unreachable leftover code from an earlier longer 3D shader at pc=40..42
            s.program[40] = stale_insn;
            s.program[41] = stale_insn ^ 0x1234_5678;
            s.descriptors[0] = reach_desc;
            s.descriptors[15] = stale_desc;
            s.prepare();
            s.float_uniforms[0] = [1.0, 0.0, 0.0, x];
            s
        };
        let reach_desc_a = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        let reach_desc_b = 0x7 | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        let regs = registers(6);

        let mut interp = Interpolation::default();
        let f0 = make_short_shader(0.0, 0x0000_0000, 0x0000_0000, reach_desc_a);
        interp.draw(&regs, &f0, None, true, true);
        interp.frame_done();

        // Same reachable program, completely different leftover code & unused descriptor past END.
        let f1 = make_short_shader(0.4, 0xDEAD_BEEF, 0xCAFE_BABE, reach_desc_a);
        assert_ne!(f0.fingerprint(), f1.fingerprint(), "raw fingerprints differ due to stale RAM");
        let between = interp
            .draw(&regs, &f1, None, true, true)
            .expect("stale shader RAM past END must not break matching");
        assert!((between[0][3] - 0.2).abs() < 1e-6);
        interp.give_back(between);

        // Changing a reachable operand descriptor MUST change the key.
        let f_diff = make_short_shader(0.4, 0xDEAD_BEEF, 0xCAFE_BABE, reach_desc_b);
        assert!(
            interp.draw(&regs, &f_diff, None, true, true).is_none(),
            "modifying a reachable descriptor must separate keys"
        );
        let m = interp.frame_done();
        assert_eq!((m.draws, m.matched, m.moved), (2, 1, 1));
    }

    /// Real camera cuts across the scene must still fail `smooth()`, while a single
    /// object that teleports (e.g. recycled projectile pool slot) is rejected on the
    /// teleport frame and immediately resumes smooth interpolation on the very next
    /// continuous frame without being poisoned by the teleport's stale delta.
    #[test]
    fn camera_cut_rejected_and_post_teleport_recovers_immediately() {
        let mut program = ShaderUnit::new();
        program.program[0] = (0x02 << 26) | (0x20 << 12);
        program.program[1] = (0x02 << 26) | (0x21 << 12);
        program.program[2] = (0x02 << 26) | (0x22 << 12);
        program.program[3] = 0x22 << 26;
        program.descriptors[0] = 0xF | (0b00_01_10_11 << 5) | (0b00_01_10_11 << 14);
        program.prepare();

        let mat_unit = |yaw_deg: f32, t: [f32; 3]| {
            let mut u = program.clone();
            let (c, s) = (yaw_deg.to_radians().cos(), yaw_deg.to_radians().sin());
            u.float_uniforms[0] = [c, 0.0, s, t[0]];
            u.float_uniforms[1] = [0.0, 1.0, 0.0, t[1]];
            u.float_uniforms[2] = [-s, 0.0, c, t[2]];
            u
        };

        // 1. Real camera cut across 4 world meshes must fail smooth().
        let mut interp = Interpolation::default();
        for v in [10u32, 20, 30, 40] {
            interp.draw(&registers(v), &mat_unit(0.0, [0.0, 0.0, -100.0]), None, true, true);
        }
        interp.frame_done();
        for v in [10u32, 20, 30, 40] {
            assert!(
                interp
                    .draw(&registers(v), &mat_unit(180.0, [5000.0, 2000.0, -9000.0]), None, true, true)
                    .is_none(),
                "camera cut draw must jump"
            );
        }
        let cut = interp.frame_done();
        assert_eq!(cut.jumped, 4);
        assert!(!cut.smooth(), "real camera cut must return smooth() == false");

        // 2. Single recycled projectile teleporting 133,500 units is rejected on the
        //    teleport frames, then immediately interpolates on the next smooth step.
        let mut interp = Interpolation::default();
        let proj_regs = registers(27);
        let world_regs = registers(528);
        let positions: &[[f32; 3]] = &[
            [-39871.0, 19906.0, -40608.0],
            [75908.0, 43805.0, -100823.0], // teleport out (133k units) -> reject
            [-39441.0, 20203.0, -35969.0], // teleport back (133k units) -> reject
            [-39085.0, 20318.0, -33555.0], // smooth flight (2.4k / 57k = 4.2%) -> interpolate!
        ];
        let mut proj_interp = Vec::new();
        for (i, &pos) in positions.iter().enumerate() {
            let p = interp.draw(&proj_regs, &mat_unit(0.0, pos), None, true, true);
            proj_interp.push(p.is_some());
            if let Some(b) = p {
                interp.give_back(b);
            }
            if let Some(w) = interp.draw(&world_regs, &mat_unit(i as f32, [0.0, 0.0, -100.0 - i as f32]), None, true, true) {
                interp.give_back(w);
            }
            interp.frame_done();
        }
        assert_eq!(
            proj_interp,
            vec![false, false, false, true],
            "teleport frames must be rejected while first smooth frame recovers immediately"
        );
    }

    /// In Stereo 3D, Left Eye (`eye = 0`) and Right Eye (`eye = 1`) draws with
    /// identical shader, attributes, texture, and a small horizontal stereo shift
    /// must NEVER cross-match each other even when camera motion crosses the
    /// previous frame's other-eye position (which would otherwise cause violent
    /// stereo-jump flicker and `Matches::smooth()` 30<->60/120 Hz oscillation).
    #[test]
    fn stereo_eye_tag_prevents_left_right_cross_matching() {
        let mut interp = Interpolation::default();
        let regs = registers(36);
        let stereo_shift = 0.30_f32;
        let motion_step = 0.28_f32; // nearly equal to stereo_shift -> without eye tag, Left(t+1) is closer to Right(t) than Left(t)!

        // Frame 0: Left Eye at x = 0.0, Right Eye at x = +0.30.
        // Also simulate an extra culled mesh that only appears in Left Eye on frame 0
        // and disappears on frame 1 so `place` indices shift!
        interp.set_eye(0);
        assert!(interp.draw(&regs, &unit(0.0), None, true, true).is_none());
        assert!(interp.draw(&regs, &unit(5.0), None, true, true).is_none());
        interp.set_eye(1);
        assert!(interp.draw(&regs, &unit(stereo_shift), None, true, true).is_none());
        interp.frame_done();

        // Frame 1: Camera pans by +0.28 -> Left Eye is at +0.28 (distance 0.02 from Frame 0 Right Eye,
        // distance 0.28 from Frame 0 Left Eye!), Right Eye is at +0.58.
        // Left Eye MUST match Frame 0 Left Eye (0.0 -> 0.28, midpoint 0.14), NOT Frame 0 Right Eye (0.30)!
        // Right Eye MUST match Frame 0 Right Eye (0.30 -> 0.58, midpoint 0.44)!
        interp.set_eye(0);
        let left_mid = interp.draw(&regs, &unit(motion_step), None, true, true).expect("left eye matches left eye");
        assert!(
            (left_mid[0][3] - 0.14).abs() < 1e-5,
            "left eye cross-matched right eye! got {}, expected 0.14",
            left_mid[0][3]
        );
        interp.give_back(left_mid);

        interp.set_eye(1);
        let right_mid = interp
            .draw(&regs, &unit(stereo_shift + motion_step), None, true, true)
            .expect("right eye matches right eye");
        assert!(
            (right_mid[0][3] - 0.44).abs() < 1e-5,
            "right eye cross-matched left eye! got {}, expected 0.44",
            right_mid[0][3]
        );
        interp.give_back(right_mid);

        let m = interp.frame_done();
        assert!(m.smooth(), "stereo frame must be smooth: {m:?}");
        assert_eq!(m, Matches { draws: 2, matched: 2, moved: 2, jumped: 0, jumping: 0 });

        // Double-buffering color target addresses must keep matching the exact same eye across frames.
        let mut regs_b = regs.clone();
        regs_b[REG_COLOR_BUFFER_ADDRESS] = 0x1808_0000 >> 3;
        interp.set_eye(0);
        let left_mid2 = interp.draw(&regs_b, &unit(motion_step * 2.0), None, true, true).expect("left matches across double-buffer");
        assert!((left_mid2[0][3] - (motion_step * 1.5)).abs() < 1e-5);
        interp.give_back(left_mid2);
        interp.set_eye(1);
        let right_mid2 = interp
            .draw(&regs_b, &unit(stereo_shift + motion_step * 2.0), None, true, true)
            .expect("right matches across double-buffer");
        assert!((right_mid2[0][3] - (stereo_shift + motion_step * 1.5)).abs() < 1e-5);
        interp.give_back(right_mid2);
        assert!(interp.frame_done().smooth());
    }
}
