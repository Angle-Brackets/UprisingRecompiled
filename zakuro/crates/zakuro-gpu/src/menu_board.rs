//! Game-agnostic, data-driven `MenuBoard` layout schema and PICA200
//! command-buffer draw-tag side-table.
//!
//! Frontends (such as `kiu-common`) parse declarative TOML board specs into
//! [`MenuBoardSpec`] and tag guest command-buffer address spans with
//! `(model_hash, node_hash, mat_hash, is_text, target_id)`. `zakuro-gpu`
//! consumes both in-band via `Gx::SetMenuBoard` / `Gx::List` with zero
//! texture-size fingerprinting, zero chroma spill on untouched panels, and
//! full Vulkan / OpenGL GLSL 330 / Android / Switch parity.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use std::sync::atomic::{AtomicBool, Ordering};

static MII_RESOURCES_LOADED: AtomicBool = AtomicBool::new(false);

/// Records whether a real 3DS `CFL_Res.dat` Mii resource archive was loaded.
#[inline]
pub fn set_mii_resources_loaded(loaded: bool) {
    MII_RESOURCES_LOADED.store(loaded, Ordering::Relaxed);
}

/// Returns `true` when a real 3DS `CFL_Res.dat` Mii resource archive is loaded.
#[inline]
pub fn mii_resources_loaded() -> bool {
    MII_RESOURCES_LOADED.load(Ordering::Relaxed)
}

/// 64-bit FNV-1a hash used to key model, node, and material names compactly.
/// Returns `0` for empty strings (meaning "untagged / unset").
#[inline]
pub fn fnv1a64(s: &str) -> u64 {
    if s.is_empty() {
        return 0;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in s.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Compact per-draw identity stamped onto a PICA200 command-buffer span.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrawTag {
    /// Model name hash (or menu widget `body_name` hash when `is_text` is true).
    pub model_hash: u64,
    /// Mesh node / MNV name hash (or `"fnt_XX"` anchor hash when `is_text` is true).
    pub node_hash: u64,
    /// Material name hash (or `msg_key` hash when `is_text` is true).
    pub mat_hash: u64,
    /// `true` for `DispStringBuffer::Draw` menu text batches; `false` for CGFX meshes.
    pub is_text: bool,
    /// Guest render-target ID (`0` = Top Left Eye, `1` = Bottom, `2` = Top Right Eye).
    pub target_id: u8,
}

/// Half-open physical command-buffer byte span `[start_paddr, end_paddr)` tagged with `tag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandTagSpan {
    pub start_paddr: u32,
    pub end_paddr: u32,
    pub tag: DrawTag,
}

/// Result of resolving a command packet physical address against a [`CommandTagTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagLookup {
    /// Address lies inside one of the recorded main command-buffer arenas.
    /// `Some(tag)` means inside a tagged draw span; `None` means in an untagged gap.
    InArena(Option<DrawTag>),
    /// Address lies outside all recorded arenas (e.g. a `JUMP0` into a pre-baked
    /// shader-upload buffer). Callers should keep the previous `active_tag` sticky.
    OutsideArena,
}

/// Immutable, sorted per-list snapshot mapping PICA command-buffer physical
/// addresses to [`DrawTag`]s, safe to pass across the async `gpu_thread` and
/// across NO-COPY Stereo 3D dual-eye replays.
#[derive(Debug, Clone, Default)]
pub struct CommandTagTable {
    spans: Vec<CommandTagSpan>,
    /// Running maximum `end_paddr` across `spans[0..=i]` so overlapping spans resolve cleanly.
    prefix_max_end: Vec<u32>,
    /// Coalesced `[start, end)` arena intervals covering recorded spans so jumps
    /// outside the main command buffer (shader uploads) keep `active_tag` sticky.
    arenas: Vec<(u32, u32)>,
    /// Optional hash -> string lookup table for wildcard (`prefix*` / `*sub*`) rules.
    names: HashMap<u64, String>,
}

impl CommandTagTable {
    const ARENA_MERGE_GAP: u32 = 0x8000; // 32 KiB (aligned with staging bucket window)

    pub fn from_spans(mut spans: Vec<CommandTagSpan>, names: HashMap<u64, String>) -> Self {
        spans.retain(|s| s.end_paddr > s.start_paddr);
        spans.sort_unstable_by_key(|s| (s.start_paddr, std::cmp::Reverse(s.end_paddr)));
        let mut prefix_max_end = Vec::with_capacity(spans.len());
        let mut running_max = 0u32;
        let mut arenas: Vec<(u32, u32)> = Vec::new();
        for s in &spans {
            running_max = running_max.max(s.end_paddr);
            prefix_max_end.push(running_max);
            if let Some(last) = arenas.last_mut() {
                if s.start_paddr <= last.1.saturating_add(Self::ARENA_MERGE_GAP) {
                    last.1 = last.1.max(s.end_paddr);
                    continue;
                }
            }
            arenas.push((s.start_paddr, s.end_paddr));
        }
        Self { spans, prefix_max_end, arenas, names }
    }

    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    pub fn len(&self) -> usize {
        self.spans.len()
    }

    pub fn name_of(&self, hash: u64) -> Option<&str> {
        if hash == 0 {
            return None;
        }
        self.names.get(&hash).map(String::as_str)
    }

    /// Resolves `cmd_paddr` against the submitted main command list `[list_paddr, list_end)`.
    /// Inside the main list, untagged gaps always reset to `InArena(None)` (even past the
    /// final tagged span). Outside the main list (e.g. a `JUMP0` into a static shader/material
    /// upload buffer), falls back to arena lookup and otherwise returns `OutsideArena` so the
    /// previous draw tag stays sticky.
    pub fn lookup_in_list(
        &self,
        cmd_paddr: u32,
        list_paddr: u32,
        list_end: u32,
        hint: &mut usize,
    ) -> TagLookup {
        if self.spans.is_empty() {
            return TagLookup::OutsideArena;
        }
        if list_end > list_paddr && cmd_paddr >= list_paddr && cmd_paddr < list_end {
            return match self.lookup_with_hint(cmd_paddr, hint) {
                TagLookup::InArena(tag) => TagLookup::InArena(tag),
                TagLookup::OutsideArena => TagLookup::InArena(None),
            };
        }
        self.lookup_with_hint(cmd_paddr, hint)
    }

    /// Resolves `cmd_paddr` using a monotonic scan hint (O(1) on forward command lists)
    /// with binary-search + enclosing-span fallback on overlaps/jumps/replays.
    pub fn lookup_with_hint(&self, cmd_paddr: u32, hint: &mut usize) -> TagLookup {
        if self.spans.is_empty() {
            return TagLookup::OutsideArena;
        }
        let in_arena = self
            .arenas
            .iter()
            .any(|&(lo, hi)| cmd_paddr >= lo && cmd_paddr < hi);
        if !in_arena {
            return TagLookup::OutsideArena;
        }
        let n = self.spans.len();
        if *hint < n {
            let s = &self.spans[*hint];
            if cmd_paddr >= s.start_paddr && cmd_paddr < s.end_paddr {
                return TagLookup::InArena(Some(s.tag));
            }
            if cmd_paddr >= s.end_paddr {
                let mut idx = *hint + 1;
                while idx < n && self.spans[idx].start_paddr <= cmd_paddr {
                    if cmd_paddr < self.spans[idx].end_paddr {
                        *hint = idx;
                        return TagLookup::InArena(Some(self.spans[idx].tag));
                    }
                    idx += 1;
                }
                *hint = idx.saturating_sub(1).min(n - 1);
                // Check enclosing outer spans if an earlier span extends past `cmd_paddr`.
                if self.prefix_max_end[*hint] > cmd_paddr {
                    for j in (0..=*hint).rev() {
                        if self.prefix_max_end[j] <= cmd_paddr {
                            break;
                        }
                        if cmd_paddr >= self.spans[j].start_paddr && cmd_paddr < self.spans[j].end_paddr {
                            *hint = j;
                            return TagLookup::InArena(Some(self.spans[j].tag));
                        }
                    }
                }
                return TagLookup::InArena(None);
            }
        }
        let pos = self.spans.partition_point(|s| s.start_paddr <= cmd_paddr);
        if pos > 0 {
            for j in (0..pos).rev() {
                if self.prefix_max_end[j] <= cmd_paddr {
                    break;
                }
                if cmd_paddr < self.spans[j].end_paddr {
                    *hint = j;
                    return TagLookup::InArena(Some(self.spans[j].tag));
                }
            }
            *hint = pos - 1;
        } else {
            *hint = 0;
        }
        TagLookup::InArena(None)
    }
}

/// Optional reserved chroma-key clear painted on the bottom buffer for a `MenuBoard`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChromaKey {
    #[default]
    None,
    Magenta,
    Cyan,
    Green,
    Blue,
}

impl ChromaKey {
    #[inline]
    pub const fn as_rgb(self) -> [f32; 3] {
        match self {
            ChromaKey::None => [0.0, 0.0, 0.0],
            ChromaKey::Magenta => [1.0, 0.0, 1.0],
            ChromaKey::Cyan => [0.0, 1.0, 1.0],
            ChromaKey::Green => [0.0, 1.0, 0.0],
            ChromaKey::Blue => [0.0, 0.0, 1.0],
        }
    }

    /// Packed `0xAABBGGRR` matching `rasterize_solid_mask`.
    #[inline]
    pub const fn as_abgr(self) -> u32 {
        match self {
            ChromaKey::None => 0xFF00_0000,
            ChromaKey::Magenta => 0xFFFF_00FF,
            ChromaKey::Cyan => 0xFFFF_FF00,
            ChromaKey::Green => 0xFF00_FF00,
            ChromaKey::Blue => 0xFFFF_0000,
        }
    }

    /// Integer code passed to `present_board.frag` (`crop.pad0`).
    #[inline]
    pub const fn shader_code(self) -> u8 {
        match self {
            ChromaKey::None => 0,
            ChromaKey::Magenta => 1,
            ChromaKey::Cyan => 2,
            ChromaKey::Green => 3,
            ChromaKey::Blue => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardScreen {
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PivotKind {
    #[default]
    Center,
    Origin,
    Custom { x: f32, y: f32 },
}

#[inline]
fn default_one() -> f32 {
    1.0
}

#[inline]
fn default_true() -> bool {
    true
}

#[inline]
fn default_bot_rect() -> [f32; 4] {
    [0.0, 0.0, 426.66666, 240.0]
}

#[inline]
fn default_modal_dim() -> f32 {
    0.55
}

#[inline]
fn default_modal_rect() -> [f32; 4] {
    [85.33333, 24.0, 256.0, 192.0]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeAction {
    Keep,
    Hide,
    /// Repaint the draw's triangles with solid `chroma_key` preserving draw order (depth
    /// writes disabled), with optional transform so scroll clip masks (e.g. `mask_U` / `mask_B`)
    /// move in lockstep with transformed list rows.
    PaintChroma {
        #[serde(default = "default_one")]
        scale_x: f32,
        #[serde(default = "default_one")]
        scale_y: f32,
        #[serde(default)]
        offset_x: f32,
        #[serde(default)]
        offset_y: f32,
        #[serde(default)]
        pivot: PivotKind,
    },
    Transform {
        #[serde(default = "default_one")]
        scale_x: f32,
        #[serde(default = "default_one")]
        scale_y: f32,
        #[serde(default)]
        offset_x: f32,
        #[serde(default)]
        offset_y: f32,
        #[serde(default)]
        pivot: PivotKind,
        /// Optional clip rectangle in target screen coordinates (`[x0, y0, x1, y1]`).
        #[serde(default)]
        clip_rect: Option<[f32; 4]>,
        /// Optional native bottom-screen hitbox (`[x0, y0, x1, y1]`) that maps through
        /// this transform's inverse for automatic touch/mouse inversion (e.g. pinned Back).
        #[serde(default)]
        touch_box: Option<[f32; 4]>,
        /// Optional upward-flight lift `[threshold_y, extra_gain]` in native screen coords:
        /// when a draw's native Y center rises above `threshold_y` (`cy < threshold_y`),
        /// adds `(cy - threshold_y) * extra_gain` to `offset_y` without vertically stretching
        /// the sprite (used by Offering's `MenColGifBt0003` hearts so they rest above the
        /// bottom dock and fly completely off the top of the 16:9 canvas when offered).
        #[serde(default)]
        flight_lift: Option<[f32; 2]>,
    },
    /// Rejects off-screen parked modals; otherwise latches `modal_seen`, disables depth
    /// testing for subsequent modal draws, and dims the top backdrop.
    ModalLatch,
}

#[derive(Debug, Clone, Default)]
enum CompiledPattern {
    #[default]
    Any,
    Exact(u64),
    Prefix(String),
    Suffix(String),
    Contains(String),
}

impl CompiledPattern {
    fn compile(raw: &str) -> Self {
        let s = raw.trim();
        if s.is_empty() || s == "*" {
            return CompiledPattern::Any;
        }
        let starts_star = s.starts_with('*');
        let ends_star = s.ends_with('*');
        match (starts_star, ends_star) {
            (false, false) => CompiledPattern::Exact(fnv1a64(s)),
            (false, true) => CompiledPattern::Prefix(s[..s.len() - 1].to_owned()),
            (true, false) => CompiledPattern::Suffix(s[1..].to_owned()),
            (true, true) if s.len() > 2 => CompiledPattern::Contains(s[1..s.len() - 1].to_owned()),
            _ => CompiledPattern::Any,
        }
    }

    #[inline]
    fn matches(&self, hash: u64, table: Option<&CommandTagTable>) -> bool {
        match self {
            CompiledPattern::Any => true,
            CompiledPattern::Exact(h) => hash == *h,
            CompiledPattern::Prefix(p) => table
                .and_then(|t| t.name_of(hash))
                .is_some_and(|s| s.starts_with(p.as_str())),
            CompiledPattern::Suffix(sfx) => table
                .and_then(|t| t.name_of(hash))
                .is_some_and(|s| s.ends_with(sfx.as_str())),
            CompiledPattern::Contains(sub) => table
                .and_then(|t| t.name_of(hash))
                .is_some_and(|s| s.contains(sub.as_str())),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardRule {
    pub screen: BoardScreen,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub node: String,
    #[serde(default)]
    pub mat: String,
    #[serde(default)]
    pub is_text: Option<bool>,
    /// Optional native-space bounding-box filter (`[left, top, right, bottom]`), matching
    /// when the draw's bbox overlaps (for splitting shared meshes / text regions).
    #[serde(default)]
    pub native_bbox: Option<[f32; 4]>,
    #[serde(default)]
    pub after_modal: Option<bool>,
    /// Restricts this rule based on whether a real 3DS `CFL_Res.dat` Mii archive
    /// was loaded (`Some(true)` = only when missing, `Some(false)` = only when present).
    #[serde(default)]
    pub when_no_mii: Option<bool>,
    pub action: NodeAction,
    /// Optional alternate action when `MenuBoardSpec::collapsible` is collapsed
    /// (`collapse_t = 1.0`), smoothly interpolated for matching transforms/chroma masks.
    #[serde(default)]
    pub collapsed_action: Option<NodeAction>,
    #[serde(skip)]
    model_pat: CompiledPattern,
    #[serde(skip)]
    node_pat: CompiledPattern,
    #[serde(skip)]
    mat_pat: CompiledPattern,
}

impl BoardRule {
    pub fn compile(&mut self) {
        self.model_pat = CompiledPattern::compile(&self.model);
        self.node_pat = CompiledPattern::compile(&self.node);
        self.mat_pat = CompiledPattern::compile(&self.mat);
    }

    #[inline]
    pub fn matches_tag(
        &self,
        screen: BoardScreen,
        tag: Option<DrawTag>,
        modal_seen: bool,
        table: Option<&CommandTagTable>,
    ) -> bool {
        if self.screen != screen {
            return false;
        }
        if let Some(want_modal) = self.after_modal {
            if modal_seen != want_modal {
                return false;
            }
        }
        if let Some(want_no_mii) = self.when_no_mii {
            if !mii_resources_loaded() != want_no_mii {
                return false;
            }
        }
        let Some(tag) = tag else {
            return matches!(self.model_pat, CompiledPattern::Any)
                && matches!(self.node_pat, CompiledPattern::Any)
                && matches!(self.mat_pat, CompiledPattern::Any)
                && self.is_text.is_none();
        };
        if let Some(want_text) = self.is_text {
            if tag.is_text != want_text {
                return false;
            }
        }
        self.model_pat.matches(tag.model_hash, table)
            && self.node_pat.matches(tag.node_hash, table)
            && self.mat_pat.matches(tag.mat_hash, table)
    }

    #[inline]
    pub fn bbox_overlaps(&self, draw_bbox: [f32; 4]) -> bool {
        let Some([rl, rt, rr, rb]) = self.native_bbox else {
            return true;
        };
        draw_bbox[2] >= rl && draw_bbox[0] <= rr && draw_bbox[3] >= rt && draw_bbox[1] <= rb
    }
}

/// Complete declarative layout spec for a single `MenuID` rendered through `ScreenLayout::MenuBoard`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MenuBoardSpec {
    pub menu_id: u8,
    pub name: String,
    #[serde(default)]
    pub chroma_key: ChromaKey,
    /// Placement rectangle `[x, y, w, h]` of the `320x240` bottom screen inside
    /// the logical `426.66666 x 240.0` 16:9 canvas.
    #[serde(default = "default_bot_rect")]
    pub bot_rect: [f32; 4],
    #[serde(default = "default_modal_dim")]
    pub modal_dim: f32,
    #[serde(default = "default_modal_rect")]
    pub modal_rect: [f32; 4],
    #[serde(default = "default_true")]
    pub hover_safe: bool,
    #[serde(default)]
    pub blocked_hover_bodies: Vec<String>,
    /// Allows the shared HUD collapse/dismiss hotkey (`H` / `Start (+)`) to toggle `collapsed_action`.
    #[serde(default)]
    pub collapsible: bool,
    /// Starts collapsed (`collapse_t = 1.0`) when entering this board so pull-tabs
    /// dock cleanly at the screen edge instead of floating over the 3D showcase.
    #[serde(default)]
    pub default_collapsed: bool,
    /// Optional slide-out pull-tab `[expanded_x, collapsed_x, y, w, h]` in logical
    /// `426.66666 x 240.0` canvas coordinates (drawn by `present_board.frag`).
    #[serde(default)]
    pub collapse_tab: Option<[f32; 5]>,
    /// Draws a secondary List/Detail toggle pill directly beneath `collapse_tab` when expanded.
    #[serde(default)]
    pub list_tab: bool,
    /// Optional `0.0..=1.0` readability lift applied to dark-green foreground UI text
    /// when composited over dark camera pixels (used by AR Cards).
    #[serde(default)]
    pub ar_text_lift: f32,
    #[serde(default)]
    pub rules: Vec<BoardRule>,
}

impl MenuBoardSpec {
    pub fn compile(&mut self) {
        for r in &mut self.rules {
            r.compile();
        }
    }

    /// Interpolates the logical `[x, y, w, h]` pull-tab rectangle for `collapse_t` in `0.0..=1.0`.
    #[inline]
    pub fn effective_tab_rect(&self, collapse_t: f32) -> [f32; 4] {
        let Some([ex, cx, y, w, h]) = self.collapse_tab else {
            return [0.0; 4];
        };
        let t = collapse_t.clamp(0.0, 1.0);
        let st = t * t * (3.0 - 2.0 * t);
        [ex + (cx - ex) * st, y, w, h]
    }

    /// Logical `[x, y, w, h]` rectangle for the secondary List/Detail toggle pill directly
    /// beneath `collapse_tab` (empty when `list_tab` is disabled or card is collapsed).
    #[inline]
    pub fn effective_list_tab_rect(&self, collapse_t: f32) -> [f32; 4] {
        if !self.list_tab || collapse_t >= 0.05 {
            return [0.0; 4];
        }
        let [tx, ty, tw, th] = self.effective_tab_rect(collapse_t);
        if tw <= 0.5 || th <= 0.5 {
            return [0.0; 4];
        }
        [tx, ty + th + 6.0, tw, th]
    }
}

/// Lightweight per-frame presenter parameters for `ScreenLayout::MenuBoard`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MenuBoardPresentParams {
    pub bot_rect: [f32; 4],
    /// `0` = opaque/none, `1` = magenta, `2` = cyan, `3` = green, `4` = blue.
    pub chroma_mode: u8,
    /// `0.0..=1.0` darkening factor applied to the top backdrop when a modal is active.
    pub modal_dim: f32,
    /// Logical `[x, y, w, h]` pull-tab rectangle (`w == 0` disables the tab).
    pub tab_rect: [f32; 4],
    /// Chevron direction inside the pull-tab (`+1.0` = `>`, `-1.0` = `<`).
    pub tab_dir: f32,
    /// `0.0..=1.0` lift applied to green UI text over dark camera feeds.
    pub ar_text_lift: f32,
    /// Secondary List/Detail pill icon (`0.0` hidden, `+1.0` List `≡`, `-1.0` Card).
    pub list_tab_mode: f32,
}

impl Default for MenuBoardPresentParams {
    fn default() -> Self {
        Self {
            bot_rect: default_bot_rect(),
            chroma_mode: 0,
            modal_dim: 0.0,
            tab_rect: [0.0; 4],
            tab_dir: 1.0,
            ar_text_lift: 0.0,
            list_tab_mode: 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a64_empty_and_distinct() {
        assert_eq!(fnv1a64(""), 0);
        assert_ne!(fnv1a64("MenOptionTopUp0000"), fnv1a64("MenOptionTopUp0001"));
        assert_eq!(fnv1a64("NN_U0000"), fnv1a64("NN_U0000"));
    }

    #[test]
    fn command_tag_table_handles_spans_gaps_and_sticky_jumps() {
        let t1 = DrawTag {
            model_hash: fnv1a64("ModelA"),
            node_hash: fnv1a64("Node1"),
            mat_hash: 0,
            is_text: false,
            target_id: 0,
        };
        let t2 = DrawTag {
            model_hash: fnv1a64("ModelB"),
            node_hash: fnv1a64("Node2"),
            mat_hash: 0,
            is_text: true,
            target_id: 1,
        };
        let tbl = CommandTagTable::from_spans(
            vec![
                CommandTagSpan { start_paddr: 0x2000_0200, end_paddr: 0x2000_0280, tag: t2 },
                CommandTagSpan { start_paddr: 0x2000_0100, end_paddr: 0x2000_0160, tag: t1 },
            ],
            HashMap::new(),
        );
        let mut hint = 0usize;
        assert_eq!(tbl.lookup_with_hint(0x2000_0080, &mut hint), TagLookup::OutsideArena);
        assert_eq!(tbl.lookup_with_hint(0x2000_0120, &mut hint), TagLookup::InArena(Some(t1)));
        assert_eq!(tbl.lookup_with_hint(0x2000_0180, &mut hint), TagLookup::InArena(None));
        assert_eq!(tbl.lookup_with_hint(0x2000_0240, &mut hint), TagLookup::InArena(Some(t2)));
        // Backward jump stays exact.
        assert_eq!(tbl.lookup_with_hint(0x2000_0100, &mut hint), TagLookup::InArena(Some(t1)));
        // Jump into external shader buffer outside arena -> sticky.
        assert_eq!(tbl.lookup_with_hint(0x2200_0000, &mut hint), TagLookup::OutsideArena);
    }

    #[test]
    fn rule_matching_supports_exact_prefix_suffix_contains_and_modal() {
        let mut names = HashMap::new();
        let m_hash = fnv1a64("MenOptionTopUp0001");
        let n_hash = fnv1a64("NN_U0005");
        let mat_hash = fnv1a64("Bt0002_base");
        let other_mat_hash = fnv1a64("Bt0002_waku");
        names.insert(m_hash, "MenOptionTopUp0001".to_owned());
        names.insert(n_hash, "NN_U0005".to_owned());
        names.insert(mat_hash, "Bt0002_base".to_owned());
        names.insert(other_mat_hash, "Bt0002_waku".to_owned());
        let tag = DrawTag {
            model_hash: m_hash,
            node_hash: n_hash,
            mat_hash,
            is_text: false,
            target_id: 0,
        };
        let other_mat_tag = DrawTag {
            mat_hash: other_mat_hash,
            ..tag
        };
        let tbl = CommandTagTable::from_spans(
            vec![CommandTagSpan { start_paddr: 0x2000_0000, end_paddr: 0x2000_0010, tag }],
            names,
        );

        let mut rule = BoardRule {
            screen: BoardScreen::Top,
            model: "MenOptionTopUp*".to_owned(),
            node: "*0005".to_owned(),
            mat: "Bt0002_base".to_owned(),
            is_text: Some(false),
            native_bbox: None,
            after_modal: Some(false),
            when_no_mii: None,
            action: NodeAction::Hide,
            collapsed_action: None,
            model_pat: CompiledPattern::Any,
            node_pat: CompiledPattern::Any,
            mat_pat: CompiledPattern::Any,
        };
        rule.compile();
        assert!(rule.matches_tag(BoardScreen::Top, Some(tag), false, Some(&tbl)));
        assert!(!rule.matches_tag(BoardScreen::Top, Some(other_mat_tag), false, Some(&tbl)));
        assert!(!rule.matches_tag(BoardScreen::Top, None, false, Some(&tbl)));
        assert!(!rule.matches_tag(BoardScreen::Bottom, Some(tag), false, Some(&tbl)));
        assert!(!rule.matches_tag(BoardScreen::Top, Some(tag), true, Some(&tbl)));
    }

    #[test]
    fn command_tag_table_resolves_enclosing_outer_span_after_nested_inner() {
        let mk = |name: &str| DrawTag {
            model_hash: fnv1a64(name),
            node_hash: 0,
            mat_hash: 0,
            is_text: false,
            target_id: 1,
        };
        let outer = mk("Outer");
        let inner = mk("Inner");
        let tbl = CommandTagTable::from_spans(
            vec![
                CommandTagSpan { start_paddr: 0x2000_0100, end_paddr: 0x2000_0300, tag: outer },
                CommandTagSpan { start_paddr: 0x2000_0150, end_paddr: 0x2000_0200, tag: inner },
            ],
            HashMap::new(),
        );
        let mut hint = 0;
        assert_eq!(tbl.lookup_with_hint(0x2000_0160, &mut hint), TagLookup::InArena(Some(outer)));
        assert_eq!(tbl.lookup_with_hint(0x2000_0250, &mut hint), TagLookup::InArena(Some(outer)));
        let mut hint_from_inner = 1;
        assert_eq!(
            tbl.lookup_with_hint(0x2000_0250, &mut hint_from_inner),
            TagLookup::InArena(Some(outer))
        );
    }

    #[test]
    fn command_tag_table_lookup_in_list_resets_gaps_and_preserves_jump0_outside() {
        let tag = DrawTag {
            model_hash: fnv1a64("ListModel"),
            node_hash: 0,
            mat_hash: 0,
            is_text: false,
            target_id: 1,
        };
        let tbl = CommandTagTable::from_spans(
            vec![CommandTagSpan {
                start_paddr: 0x2000_0100,
                end_paddr: 0x2000_0200,
                tag,
            }],
            HashMap::new(),
        );
        let mut hint = 0usize;
        assert_eq!(
            tbl.lookup_in_list(0x2000_0140, 0x2000_0000, 0x2000_0500, &mut hint),
            TagLookup::InArena(Some(tag))
        );
        // Past the final span, still inside [list_paddr, list_end): must reset to InArena(None).
        assert_eq!(
            tbl.lookup_in_list(0x2000_0380, 0x2000_0000, 0x2000_0500, &mut hint),
            TagLookup::InArena(None)
        );
        // Outside [list_paddr, list_end) (e.g. JUMP0 target): must return OutsideArena.
        assert_eq!(
            tbl.lookup_in_list(0x2050_0000, 0x2000_0000, 0x2000_0500, &mut hint),
            TagLookup::OutsideArena
        );
    }

    #[test]
    fn board_rule_when_no_mii_tracks_archive_state() {
        let mut rule_missing = BoardRule {
            screen: BoardScreen::Top,
            model: "MenPresentSeedUp0002".to_owned(),
            node: "NN_U0211".to_owned(),
            mat: "Dynamic_04".to_owned(),
            is_text: Some(false),
            native_bbox: None,
            after_modal: None,
            when_no_mii: Some(true),
            action: NodeAction::Hide,
            collapsed_action: None,
            model_pat: CompiledPattern::Any,
            node_pat: CompiledPattern::Any,
            mat_pat: CompiledPattern::Any,
        };
        let mut rule_present = rule_missing.clone();
        rule_present.when_no_mii = Some(false);
        rule_missing.compile();
        rule_present.compile();

        let tag = DrawTag {
            model_hash: fnv1a64("MenPresentSeedUp0002"),
            node_hash: fnv1a64("NN_U0211"),
            mat_hash: fnv1a64("Dynamic_04"),
            is_text: false,
            target_id: 0,
        };

        set_mii_resources_loaded(false);
        assert!(rule_missing.matches_tag(BoardScreen::Top, Some(tag), false, None));
        assert!(!rule_present.matches_tag(BoardScreen::Top, Some(tag), false, None));

        set_mii_resources_loaded(true);
        assert!(!rule_missing.matches_tag(BoardScreen::Top, Some(tag), false, None));
        assert!(rule_present.matches_tag(BoardScreen::Top, Some(tag), false, None));

        set_mii_resources_loaded(false);
    }
}
