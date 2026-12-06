//! Procedural SDF vector renderer for dynamic in-game button prompt glyphs
//! (Nintendo 3DS PUA codepoints `U+E000..=U+E07E`).
//!
//! Renders resolution-independent, anti-aliased alpha-only button badges for
//! both native 1× `A4` BCFNT glyph cells (`24×24` or real 3DS dump cell sizes)
//! and 4× HD replacement sheets (`96×96` cells inside `1024×1024` RGBA8).

/// Active button prompt visual family for dynamic shared-font glyph replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PromptDevice {
    /// Original Nintendo 3DS system font button icons (`A/B/X/Y`, `L/R`, D-Pad,
    /// Circle Pad). Restores original bytes verbatim when a dumped `shared_font.bin`
    /// is loaded.
    #[default]
    Original3ds,
    /// PC Keyboard & Mouse badges matching live bindings (`LMB`, `RMB`, `WASD`,
    /// `SPC`, `ENT`, `E`, `Q`, `F`, `R`, `X`, `T`, etc.).
    KeyboardMouse,
    /// Xbox / Steam Deck controller prompts (`A/B/X/Y`, `LB/RB`, `LT/RT`, `LS`, D-Pad).
    Xbox,
    /// PlayStation DualSense / DualShock prompts (`×/○/□/△`, `L1/R1`, `L2/R2`, `L`, D-Pad).
    PlayStation,
    /// Nintendo Switch / Joy-Con / Pro Controller prompts (`A/B/X/Y`, `L/R`, `ZL/ZR`, `L`, D-Pad).
    Nintendo,
}

impl PromptDevice {
    /// Canonical lowercase device identifier used by Dolphin-style
    /// `dynamic_input_textures/*.json` mod packs.
    pub const fn pack_key(self) -> &'static str {
        match self {
            PromptDevice::Original3ds => "3ds",
            PromptDevice::KeyboardMouse => "keyboard",
            PromptDevice::Xbox => "xbox",
            PromptDevice::PlayStation => "playstation",
            PromptDevice::Nintendo => "nintendo",
        }
    }
}

/// Compact inline label (up to 4 characters) rendered inside a button/keycap badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PromptLabel {
    chars: [char; 4],
    len: u8,
}

impl PromptLabel {
    pub const fn new(text: &str) -> Self {
        let mut chars = [' '; 4];
        let bytes = text.as_bytes();
        let mut i = 0;
        let mut out = 0;
        while i < bytes.len() && out < 4 {
            // Fast ASCII path for const construction; use `from_str_unicode` for arrows.
            let b = bytes[i];
            if b < 0x80 {
                let c = if b >= b'a' && b <= b'z' {
                    (b - b'a' + b'A') as char
                } else {
                    b as char
                };
                chars[out] = c;
                out += 1;
                i += 1;
            } else {
                i += 1;
            }
        }
        Self { chars, len: out as u8 }
    }

    pub fn from_text(text: &str) -> Self {
        let mut chars = [' '; 4];
        let mut len = 0usize;
        for c in text.chars() {
            if len >= 4 {
                break;
            }
            chars[len] = c.to_ascii_uppercase();
            len += 1;
        }
        Self { chars, len: len as u8 }
    }

    pub fn as_slice(&self) -> &[char] {
        &self.chars[..self.len as usize]
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// PlayStation geometric face button shapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PsSymbol {
    Cross,
    Circle,
    Square,
    Triangle,
}

/// Highlighted mouse button inside the mouse prompt silhouette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseIcon {
    Left,
    Right,
    Middle,
    WheelUp,
    WheelDown,
    Side4,
    Side5,
}

/// Highlighted directional arms on a 4-way D-Pad icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DpadHighlight {
    All,
    Up,
    Down,
    Left,
    Right,
    UpDown,
    LeftRight,
}

/// Visual recipe for one dynamic button prompt glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptGlyph {
    /// Solid circular face button with crisp cutout label (3DS/Xbox/Nintendo `A/B/X/Y`).
    CircleText(PromptLabel),
    /// Solid circular PlayStation button with crisp cutout `×`/`○`/`□`/`△`.
    PsShape(PsSymbol),
    /// Rounded horizontal bumper badge (`L`, `R`, `LB`, `RB`, `L1`, `R1`).
    Bumper(PromptLabel),
    /// Taller rounded trigger badge (`ZL`, `ZR`, `LT`, `RT`, `L2`, `R2`).
    Trigger(PromptLabel),
    /// Outlined beveled keyboard keycap (`E`, `Q`, `F`, `R`, `X`, `T`, `ESC`, `ENT`, `SHF`, etc.).
    Keycap(PromptLabel),
    /// Wide horizontal beveled spacebar keycap (`SPC`).
    Spacebar,
    /// Top-down mouse icon with active button highlighted (`LMB`, `RMB`, `MMB`, wheel, side).
    Mouse(MouseIcon),
    /// 4-way cross D-Pad icon with optional active directional arm highlight.
    Dpad(DpadHighlight),
    /// Nintendo 3DS concentric Circle Pad icon.
    CirclePad,
    /// Thumbstick icon with directional rim ticks (`LS`, `L`).
    AnalogStick(PromptLabel),
    /// Compact 4-key inverted-T movement cluster (`W / A S D` or `↑ / ← ↓ →`).
    WasdCluster([char; 4]),
}

/// All Nintendo 3DS PUA codepoints controlled by dynamic button prompts.
pub const PROMPT_CODEPOINTS: [u16; 18] = [
    0xE000, // A
    0xE001, // B
    0xE002, // X
    0xE003, // Y
    0xE004, // L
    0xE005, // R
    0xE006, // D-Pad (4-way)
    0xE052, // L (alt)
    0xE053, // R (alt)
    0xE054, // ZL
    0xE055, // ZR
    0xE077, // Circle Pad
    0xE079, // D-Pad Up
    0xE07A, // D-Pad Down
    0xE07B, // D-Pad Left
    0xE07C, // D-Pad Right
    0xE07D, // D-Pad Up/Down
    0xE07E, // D-Pad Left/Right
];

/// Complete mapping of Nintendo 3DS PUA button roles to visual prompt badges.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PromptGlyphSet {
    pub device: PromptDevice,
    pub a: PromptGlyph,
    pub b: PromptGlyph,
    pub x: PromptGlyph,
    pub y: PromptGlyph,
    pub l: PromptGlyph,
    pub r: PromptGlyph,
    pub zl: PromptGlyph,
    pub zr: PromptGlyph,
    pub dpad: PromptGlyph,
    pub dpad_up: PromptGlyph,
    pub dpad_down: PromptGlyph,
    pub dpad_left: PromptGlyph,
    pub dpad_right: PromptGlyph,
    pub dpad_ud: PromptGlyph,
    pub dpad_lr: PromptGlyph,
    pub circle_pad: PromptGlyph,
}

impl Default for PromptGlyphSet {
    fn default() -> Self {
        Self::original_3ds()
    }
}

impl PromptGlyphSet {
    /// Classic Nintendo 3DS button prompts (`A/B/X/Y`, `L/R/ZL/ZR`, D-Pad, Circle Pad).
    pub fn original_3ds() -> Self {
        Self {
            device: PromptDevice::Original3ds,
            a: PromptGlyph::CircleText(PromptLabel::new("A")),
            b: PromptGlyph::CircleText(PromptLabel::new("B")),
            x: PromptGlyph::CircleText(PromptLabel::new("X")),
            y: PromptGlyph::CircleText(PromptLabel::new("Y")),
            l: PromptGlyph::Bumper(PromptLabel::new("L")),
            r: PromptGlyph::Bumper(PromptLabel::new("R")),
            zl: PromptGlyph::Trigger(PromptLabel::new("ZL")),
            zr: PromptGlyph::Trigger(PromptLabel::new("ZR")),
            dpad: PromptGlyph::Dpad(DpadHighlight::All),
            dpad_up: PromptGlyph::Dpad(DpadHighlight::Up),
            dpad_down: PromptGlyph::Dpad(DpadHighlight::Down),
            dpad_left: PromptGlyph::Dpad(DpadHighlight::Left),
            dpad_right: PromptGlyph::Dpad(DpadHighlight::Right),
            dpad_ud: PromptGlyph::Dpad(DpadHighlight::UpDown),
            dpad_lr: PromptGlyph::Dpad(DpadHighlight::LeftRight),
            circle_pad: PromptGlyph::CirclePad,
        }
    }

    /// Default Xbox / Steam Deck prompts matching positional 3DS layout
    /// (`East=B`, `South=A`, `North=Y`, `West=X`, `LB/RB`, `LT/RT`, `LS`).
    pub fn xbox_default() -> Self {
        Self {
            device: PromptDevice::Xbox,
            a: PromptGlyph::CircleText(PromptLabel::new("B")),
            b: PromptGlyph::CircleText(PromptLabel::new("A")),
            x: PromptGlyph::CircleText(PromptLabel::new("Y")),
            y: PromptGlyph::CircleText(PromptLabel::new("X")),
            l: PromptGlyph::Bumper(PromptLabel::new("LB")),
            r: PromptGlyph::Bumper(PromptLabel::new("RB")),
            zl: PromptGlyph::Trigger(PromptLabel::new("LT")),
            zr: PromptGlyph::Trigger(PromptLabel::new("RT")),
            dpad: PromptGlyph::Dpad(DpadHighlight::All),
            dpad_up: PromptGlyph::Dpad(DpadHighlight::Up),
            dpad_down: PromptGlyph::Dpad(DpadHighlight::Down),
            dpad_left: PromptGlyph::Dpad(DpadHighlight::Left),
            dpad_right: PromptGlyph::Dpad(DpadHighlight::Right),
            dpad_ud: PromptGlyph::Dpad(DpadHighlight::UpDown),
            dpad_lr: PromptGlyph::Dpad(DpadHighlight::LeftRight),
            circle_pad: PromptGlyph::AnalogStick(PromptLabel::new("LS")),
        }
    }

    /// Default PlayStation DualSense / DualShock prompts matching positional 3DS layout
    /// (`East=○`, `South=×`, `North=△`, `West=□`, `L1/R1`, `L2/R2`, `L`).
    pub fn playstation_default() -> Self {
        Self {
            device: PromptDevice::PlayStation,
            a: PromptGlyph::PsShape(PsSymbol::Circle),
            b: PromptGlyph::PsShape(PsSymbol::Cross),
            x: PromptGlyph::PsShape(PsSymbol::Triangle),
            y: PromptGlyph::PsShape(PsSymbol::Square),
            l: PromptGlyph::Bumper(PromptLabel::new("L1")),
            r: PromptGlyph::Bumper(PromptLabel::new("R1")),
            zl: PromptGlyph::Trigger(PromptLabel::new("L2")),
            zr: PromptGlyph::Trigger(PromptLabel::new("R2")),
            dpad: PromptGlyph::Dpad(DpadHighlight::All),
            dpad_up: PromptGlyph::Dpad(DpadHighlight::Up),
            dpad_down: PromptGlyph::Dpad(DpadHighlight::Down),
            dpad_left: PromptGlyph::Dpad(DpadHighlight::Left),
            dpad_right: PromptGlyph::Dpad(DpadHighlight::Right),
            dpad_ud: PromptGlyph::Dpad(DpadHighlight::UpDown),
            dpad_lr: PromptGlyph::Dpad(DpadHighlight::LeftRight),
            circle_pad: PromptGlyph::AnalogStick(PromptLabel::new("L")),
        }
    }

    /// Default Nintendo Switch / Joy-Con / Pro Controller prompts
    /// (`A/B/X/Y`, `L/R`, `ZL/ZR`, `L` stick, D-Pad).
    pub fn nintendo_default() -> Self {
        Self {
            device: PromptDevice::Nintendo,
            a: PromptGlyph::CircleText(PromptLabel::new("A")),
            b: PromptGlyph::CircleText(PromptLabel::new("B")),
            x: PromptGlyph::CircleText(PromptLabel::new("X")),
            y: PromptGlyph::CircleText(PromptLabel::new("Y")),
            l: PromptGlyph::Bumper(PromptLabel::new("L")),
            r: PromptGlyph::Bumper(PromptLabel::new("R")),
            zl: PromptGlyph::Trigger(PromptLabel::new("ZL")),
            zr: PromptGlyph::Trigger(PromptLabel::new("ZR")),
            dpad: PromptGlyph::Dpad(DpadHighlight::All),
            dpad_up: PromptGlyph::Dpad(DpadHighlight::Up),
            dpad_down: PromptGlyph::Dpad(DpadHighlight::Down),
            dpad_left: PromptGlyph::Dpad(DpadHighlight::Left),
            dpad_right: PromptGlyph::Dpad(DpadHighlight::Right),
            dpad_ud: PromptGlyph::Dpad(DpadHighlight::UpDown),
            dpad_lr: PromptGlyph::Dpad(DpadHighlight::LeftRight),
            circle_pad: PromptGlyph::AnalogStick(PromptLabel::new("L")),
        }
    }

    /// Default Kid Icarus: Uprising Keyboard & Mouse prompts matching `Keys::default()`.
    pub fn keyboard_mouse_default() -> Self {
        Self {
            device: PromptDevice::KeyboardMouse,
            a: PromptGlyph::Keycap(PromptLabel::new("ENT")),
            b: PromptGlyph::Keycap(PromptLabel::new("BS")),
            x: PromptGlyph::Keycap(PromptLabel::new("X")),
            y: PromptGlyph::Keycap(PromptLabel::new("T")),
            l: PromptGlyph::Mouse(MouseIcon::Left),
            r: PromptGlyph::Keycap(PromptLabel::new("R")),
            zl: PromptGlyph::Spacebar,
            zr: PromptGlyph::Keycap(PromptLabel::new("B")),
            dpad: PromptGlyph::WasdCluster(['C', 'Q', 'F', 'E']),
            dpad_up: PromptGlyph::Keycap(PromptLabel::new("C")),
            dpad_down: PromptGlyph::Keycap(PromptLabel::new("F")),
            dpad_left: PromptGlyph::Keycap(PromptLabel::new("Q")),
            dpad_right: PromptGlyph::Keycap(PromptLabel::new("E")),
            dpad_ud: PromptGlyph::Keycap(PromptLabel::new("C/F")),
            dpad_lr: PromptGlyph::Keycap(PromptLabel::new("Q/E")),
            circle_pad: PromptGlyph::WasdCluster(['W', 'A', 'S', 'D']),
        }
    }

    /// Looks up the dynamic prompt glyph for a Nintendo 3DS PUA codepoint, if any.
    pub fn glyph_for_code(&self, code: u16) -> Option<PromptGlyph> {
        match code {
            0xE000 => Some(self.a),
            0xE001 => Some(self.b),
            0xE002 => Some(self.x),
            0xE003 => Some(self.y),
            0xE004 | 0xE052 => Some(self.l),
            0xE005 | 0xE053 => Some(self.r),
            0xE006 => Some(self.dpad),
            0xE054 => Some(self.zl),
            0xE055 => Some(self.zr),
            0xE077 => Some(self.circle_pad),
            0xE079 => Some(self.dpad_up),
            0xE07A => Some(self.dpad_down),
            0xE07B => Some(self.dpad_left),
            0xE07C => Some(self.dpad_right),
            0xE07D => Some(self.dpad_ud),
            0xE07E => Some(self.dpad_lr),
            _ => None,
        }
    }

    /// Returns whether `code` is a Nintendo 3DS PUA button prompt codepoint.
    pub const fn is_prompt_code(code: u16) -> bool {
        matches!(
            code,
            0xE000..=0xE006 | 0xE052..=0xE055 | 0xE077 | 0xE079..=0xE07E
        )
    }
}

/// Renders a prompt glyph into a `cell_w × cell_h` 4-bit alpha (`0..=15`) buffer
/// using 4×4 supersampling for crisp native 3DS 240p legibility.
pub fn render_prompt_glyph_a4(glyph: PromptGlyph, cell_w: usize, cell_h: usize) -> Box<[u8]> {
    let mut alpha = vec![0u8; cell_w * cell_h].into_boxed_slice();
    if cell_w == 0 || cell_h == 0 {
        return alpha;
    }
    // Keep a 1-pixel breathing margin inside the cell so badges sit flush with
    // surrounding text baseline (`HOST_BASELINE = 18` in a 24px cell -> centered at y≈11).
    let (pad_x, pad_top, pad_bot) = badge_padding(cell_w, cell_h);
    let draw_w = (cell_w as f32 - 2.0 * pad_x).max(4.0);
    let draw_h = (cell_h as f32 - pad_top - pad_bot).max(4.0);
    // Use a square aspect inside the drawing box so circles stay perfectly round.
    let side = draw_w.min(draw_h);
    let origin_x = (cell_w as f32 - side) * 0.5;
    let origin_y = pad_top + (draw_h - side) * 0.5;

    const SS: usize = 4;
    let inv_ss = 1.0 / SS as f32;
    let inv_samples = 1.0 / (SS * SS) as f32;

    for py in 0..cell_h {
        for px in 0..cell_w {
            let mut sum = 0.0f32;
            for sy in 0..SS {
                let y = py as f32 + (sy as f32 + 0.5) * inv_ss;
                let ny = (y - origin_y) / side;
                for sx in 0..SS {
                    let x = px as f32 + (sx as f32 + 0.5) * inv_ss;
                    let nx = (x - origin_x) / side;
                    if (-0.08..=1.08).contains(&nx) && (-0.08..=1.08).contains(&ny) {
                        sum += sample_prompt_glyph(glyph, nx, ny);
                    }
                }
            }
            let cov = (sum * inv_samples).clamp(0.0, 1.0);
            alpha[py * cell_w + px] = (cov * 15.0).round().clamp(0.0, 15.0) as u8;
        }
    }
    alpha
}

/// Renders a prompt glyph directly into a 4× HD RGBA8 alpha-only sheet (`RGB = 0`, `A = 0..=255`)
/// at exact sub-pixel alignment with the 1× BCFNT cell.
#[cfg(not(target_os = "horizon"))]
pub fn render_prompt_glyph_hd(
    glyph: PromptGlyph,
    dst_rgba: &mut [u8],
    sheet_w: usize,
    cell_x_hd: usize,
    cell_y_hd: usize,
    cell_w_hd: usize,
    cell_h_hd: usize,
) {
    if cell_w_hd == 0 || cell_h_hd == 0 {
        return;
    }
    let scale = (cell_w_hd as f32 / 24.0).max(1.0);
    let (pad_x_1x, pad_top_1x, pad_bot_1x) = badge_padding(24, 24);
    let pad_x = pad_x_1x * scale;
    let pad_top = pad_top_1x * scale;
    let pad_bot = pad_bot_1x * scale;
    let draw_w = (cell_w_hd as f32 - 2.0 * pad_x).max(4.0);
    let draw_h = (cell_h_hd as f32 - pad_top - pad_bot).max(4.0);
    let side = draw_w.min(draw_h);
    let origin_x = (cell_w_hd as f32 - side) * 0.5;
    let origin_y = pad_top + (draw_h - side) * 0.5;

    const SS: usize = 2;
    let inv_ss = 1.0 / SS as f32;
    let inv_samples = 1.0 / (SS * SS) as f32;

    for py in 0..cell_h_hd {
        let dst_y = cell_y_hd + py;
        for px in 0..cell_w_hd {
            let mut sum = 0.0f32;
            for sy in 0..SS {
                let y = py as f32 + (sy as f32 + 0.5) * inv_ss;
                let ny = (y - origin_y) / side;
                for sx in 0..SS {
                    let x = px as f32 + (sx as f32 + 0.5) * inv_ss;
                    let nx = (x - origin_x) / side;
                    if (-0.08..=1.08).contains(&nx) && (-0.08..=1.08).contains(&ny) {
                        sum += sample_prompt_glyph(glyph, nx, ny);
                    }
                }
            }
            let a = (sum * inv_samples * 255.0).round().clamp(0.0, 255.0) as u8;
            if a != 0 {
                let dst_x = cell_x_hd + px;
                let idx = (dst_y * sheet_w + dst_x) * 4;
                if idx + 3 < dst_rgba.len() {
                    dst_rgba[idx] = 0;
                    dst_rgba[idx + 1] = 0;
                    dst_rgba[idx + 2] = 0;
                    dst_rgba[idx + 3] = a;
                }
            }
        }
    }
}

/// Metrics (`left`, `drawn_width`, `advance`) for a prompt glyph in a `cell_w`-wide cell.
pub fn prompt_glyph_metrics(cell_w: u8) -> (i8, u8, u8) {
    let w = cell_w.saturating_sub(2).max(1);
    (0, w, cell_w.saturating_sub(1).max(w))
}

fn badge_padding(cell_w: usize, cell_h: usize) -> (f32, f32, f32) {
    // Align vertically with Latin capital letters (baseline at ~75% of cell height,
    // cap height ~13px sitting between y=4..18 -> center ~11 in a 24px cell).
    let pad_x = (cell_w as f32 * 0.04).max(1.0);
    let pad_top = (cell_h as f32 * 0.06).max(1.0);
    let pad_bot = (cell_h as f32 * 0.14).max(2.0);
    (pad_x, pad_top, pad_bot)
}

/// Evaluates coverage `[0.0, 1.0]` for `glyph` at normalized coordinates `(nx, ny) ∈ [0, 1]²`.
pub fn sample_prompt_glyph(glyph: PromptGlyph, nx: f32, ny: f32) -> f32 {
    // Centered coordinates in [-1, 1]²
    let x = nx * 2.0 - 1.0;
    let y = ny * 2.0 - 1.0;

    match glyph {
        PromptGlyph::CircleText(label) => {
            let outer = sd_circle(x, y, 0.94);
            if outer > 0.0 {
                return 0.0;
            }
            let text_d = sd_label(label, x, y, 0.92, 0.86, 0.105);
            if text_d < 0.0 { 0.0 } else { 1.0 }
        }
        PromptGlyph::PsShape(sym) => {
            let outer = sd_circle(x, y, 0.94);
            if outer > 0.0 {
                return 0.0;
            }
            let cut = match sym {
                PsSymbol::Cross => {
                    let a = sd_segment(x, y, -0.44, -0.44, 0.44, 0.44) - 0.115;
                    let b = sd_segment(x, y, 0.44, -0.44, -0.44, 0.44) - 0.115;
                    a.min(b)
                }
                PsSymbol::Circle => {
                    (sd_circle(x, y, 0.48)).abs() - 0.115
                }
                PsSymbol::Square => {
                    (sd_round_box(x, y, 0.42, 0.42, 0.04)).abs() - 0.105
                }
                PsSymbol::Triangle => {
                    // Equilateral triangle centered visually inside the circle
                    let (ax, ay) = (0.0, -0.52);
                    let (bx, by) = (-0.50, 0.36);
                    let (cx, cy) = (0.50, 0.36);
                    let d1 = sd_segment(x, y, ax, ay, bx, by);
                    let d2 = sd_segment(x, y, bx, by, cx, cy);
                    let d3 = sd_segment(x, y, cx, cy, ax, ay);
                    d1.min(d2).min(d3) - 0.105
                }
            };
            if cut < 0.0 { 0.0 } else { 1.0 }
        }
        PromptGlyph::Bumper(label) => {
            // Classic shoulder bumper: sleek horizontal pill with soft rounded top corners
            let outer = sd_round_box(x, y, 0.94, 0.64, 0.36);
            if outer > 0.0 {
                return 0.0;
            }
            let text_d = sd_label(label, x, y, 1.24, 0.66, 0.092);
            if text_d < 0.0 { 0.0 } else { 1.0 }
        }
        PromptGlyph::Trigger(label) => {
            // Classic trigger shield: slightly taller rounded silhouette with fuller bottom
            let top_narrow = if y < 0.0 { 0.08 * (-y) } else { 0.0 };
            let outer = sd_round_box(x, y, 0.90 - top_narrow, 0.80, 0.30);
            if outer > 0.0 {
                return 0.0;
            }
            let text_d = sd_label(label, x, y + 0.02, 1.18, 0.72, 0.092);
            if text_d < 0.0 { 0.0 } else { 1.0 }
        }
        PromptGlyph::Keycap(label) => {
            // Outlined beveled keyboard keycap: crisp rounded outer shell, thicker bottom
            // 3D keycap skirt, and bright solid label inside for razor-sharp 1-3 char legibility.
            let outer = sd_round_box(x, y, 0.95, 0.92, 0.24);
            if outer > 0.0 {
                return 0.0;
            }
            // Inner face shifted slightly upward to leave a distinctive 3D keycap bottom bezel
            let inner = sd_round_box(x, y + 0.07, 0.78, 0.67, 0.14);
            if inner > 0.0 {
                return 1.0;
            }
            let stroke = match label.len {
                0..=1 => 0.098,
                2 => 0.076,
                _ => 0.056,
            };
            let text_d = sd_label(label, x, y + 0.08, 1.32, 0.88, stroke);
            if text_d < 0.0 { 1.0 } else { 0.0 }
        }
        PromptGlyph::Spacebar => {
            // Wide low-profile spacebar keycap with crisp `SPC` label
            let outer = sd_round_box(x, y, 0.97, 0.62, 0.20);
            if outer > 0.0 {
                return 0.0;
            }
            let inner = sd_round_box(x, y + 0.06, 0.82, 0.40, 0.10);
            if inner > 0.0 {
                return 1.0;
            }
            let text_d = sd_label(PromptLabel::new("SPC"), x, y + 0.06, 1.36, 0.56, 0.055);
            if text_d < 0.0 { 1.0 } else { 0.0 }
        }
        PromptGlyph::Mouse(icon) => sample_mouse_icon(icon, x, y),
        PromptGlyph::Dpad(highlight) => sample_dpad_icon(highlight, x, y),
        PromptGlyph::CirclePad => {
            // Concentric double-ring Nintendo 3DS Circle Pad
            let outer_ring = (sd_circle(x, y, 0.87)).abs() - 0.08;
            let inner_pad = sd_circle(x, y, 0.46);
            if outer_ring < 0.0 || inner_pad < 0.0 { 1.0 } else { 0.0 }
        }
        PromptGlyph::AnalogStick(label) => {
            // Thumbstick cap with subtle 4-way directional rim ticks
            let rim_tick = |tx: f32, ty: f32| sd_circle(x - tx, y - ty, 0.095);
            let ticks = rim_tick(0.0, -0.89)
                .min(rim_tick(0.0, 0.89))
                .min(rim_tick(-0.89, 0.0))
                .min(rim_tick(0.89, 0.0));
            if ticks < 0.0 {
                return 1.0;
            }
            let cap = sd_circle(x, y, 0.72);
            if cap > 0.0 {
                return 0.0;
            }
            let stroke = if label.len >= 2 { 0.068 } else { 0.088 };
            let text_d = sd_label(label, x, y, 0.84, 0.64, stroke);
            if text_d < 0.0 { 0.0 } else { 1.0 }
        }
        PromptGlyph::WasdCluster(keys) => sample_wasd_cluster(keys, x, y),
    }
}

fn sample_mouse_icon(icon: MouseIcon, x: f32, y: f32) -> f32 {
    // Sleek top-down mouse body centered at (0, 0)
    let body = sd_round_box(x, y, 0.68, 0.94, 0.56);
    // Optional side buttons on the left flank for Side4/Side5
    if matches!(icon, MouseIcon::Side4 | MouseIcon::Side5) {
        let side_y = if icon == MouseIcon::Side4 { -0.22 } else { 0.18 };
        let nub = sd_round_box(x + 0.78, y - side_y, 0.12, 0.18, 0.06);
        if nub < 0.0 {
            return 1.0;
        }
    }
    if body > 0.0 {
        return 0.0;
    }
    let inner = sd_round_box(x, y, 0.54, 0.80, 0.44);
    // Outer mouse outline shell
    if inner > 0.0 {
        return 1.0;
    }
    // Horizontal divider separating top buttons from palm rest (at y = -0.04)
    let horiz = (y + 0.04).abs() - 0.065;
    if horiz < 0.0 {
        return 1.0;
    }
    // Scroll wheel pill at center top (x ∈ [-0.11, 0.11], y ∈ [-0.66, -0.22])
    let wheel = sd_round_box(x, y + 0.44, 0.11, 0.22, 0.09);
    // Vertical split between LMB and RMB above the divider
    let vert = if y < -0.04 { x.abs() - 0.055 } else { 1.0 };

    match icon {
        MouseIcon::Left => {
            // Left button solidly filled (leaving clean gutter around scroll wheel & split)
            if y < -0.10 && x < -0.06 && wheel > 0.06 {
                return 1.0;
            }
            if vert < 0.0 || wheel < 0.0 { 1.0 } else { 0.0 }
        }
        MouseIcon::Right => {
            if y < -0.10 && x > 0.06 && wheel > 0.06 {
                return 1.0;
            }
            if vert < 0.0 || wheel < 0.0 { 1.0 } else { 0.0 }
        }
        MouseIcon::Middle => {
            let big_wheel = sd_round_box(x, y + 0.44, 0.16, 0.26, 0.12);
            if big_wheel < 0.0 || vert < 0.0 { 1.0 } else { 0.0 }
        }
        MouseIcon::WheelUp => {
            let arrow = sd_segment(x, y, 0.0, 0.22, -0.22, 0.48)
                .min(sd_segment(x, y, 0.0, 0.22, 0.22, 0.48))
                - 0.08;
            if wheel < 0.0 || vert < 0.0 || arrow < 0.0 { 1.0 } else { 0.0 }
        }
        MouseIcon::WheelDown => {
            let arrow = sd_segment(x, y, 0.0, 0.56, -0.22, 0.30)
                .min(sd_segment(x, y, 0.0, 0.56, 0.22, 0.30))
                - 0.08;
            if wheel < 0.0 || vert < 0.0 || arrow < 0.0 { 1.0 } else { 0.0 }
        }
        MouseIcon::Side4 | MouseIcon::Side5 => {
            if wheel < 0.0 || vert < 0.0 { 1.0 } else { 0.0 }
        }
    }
}

fn sample_dpad_icon(highlight: DpadHighlight, x: f32, y: f32) -> f32 {
    // Classic 4-way cross: union of horizontal and vertical rounded bars
    let hbar = sd_round_box(x, y, 0.92, 0.33, 0.10);
    let vbar = sd_round_box(x, y, 0.33, 0.92, 0.10);
    let cross = hbar.min(vbar);
    if cross > 0.0 {
        return 0.0;
    }
    if highlight == DpadHighlight::All {
        // Solid D-Pad with small recessed center dimple
        let dimple = sd_circle(x, y, 0.17);
        return if dimple < 0.0 { 0.0 } else { 1.0 };
    }
    // Outer border of the entire D-Pad cross
    let inner_cross = sd_round_box(x, y, 0.78, 0.19, 0.05)
        .min(sd_round_box(x, y, 0.19, 0.78, 0.05));
    if inner_cross > 0.0 {
        return 1.0;
    }
    // Solidly fill the active directional arm(s)
    let filled = match highlight {
        DpadHighlight::All => true,
        DpadHighlight::Up => y < -0.22,
        DpadHighlight::Down => y > 0.22,
        DpadHighlight::Left => x < -0.22,
        DpadHighlight::Right => x > 0.22,
        DpadHighlight::UpDown => y.abs() > 0.22,
        DpadHighlight::LeftRight => x.abs() > 0.22,
    };
    if filled { 1.0 } else { 0.0 }
}

fn sample_wasd_cluster(keys: [char; 4], x: f32, y: f32) -> f32 {
    // 4-key inverted-T cluster: top center = keys[0] (W), bottom L/M/R = keys[1..=3] (A, S, D).
    // Each mini-keycap is a crisp solid rounded square with a bold cutout character so all 4
    // keys read cleanly even at 24×24 and look razor-sharp at 96×96.
    let key_half_w = 0.285;
    let key_half_h = 0.38;
    let centers = [
        (0.0, -0.44, keys[0]),
        (-0.64, 0.44, keys[1]),
        (0.0, 0.44, keys[2]),
        (0.64, 0.44, keys[3]),
    ];
    for (cx, cy, ch) in centers {
        let lx = x - cx;
        let ly = y - cy;
        let box_d = sd_round_box(lx, ly, key_half_w, key_half_h, 0.09);
        if box_d <= 0.0 {
            // Normalize into [0, 1]² inside this mini-keycap
            let u = (lx / (key_half_w * 0.62) + 1.0) * 0.5;
            let v = (ly / (key_half_h * 0.62) + 1.0) * 0.5;
            if (-0.15..=1.15).contains(&u) && (-0.15..=1.15).contains(&v) {
                let d = sd_char(ch, u, v) - 0.145;
                if d < 0.0 {
                    return 0.0;
                }
            }
            return 1.0;
        }
    }
    0.0
}

/// Evaluates the SDF of a centered 1–4 character label inside a bounding box `(box_w, box_h)`.
fn sd_label(label: PromptLabel, x: f32, y: f32, box_w: f32, box_h: f32, stroke: f32) -> f32 {
    let chars = label.as_slice();
    let n = chars.len();
    if n == 0 {
        return 1.0;
    }
    let gap = match n {
        1 => 0.0,
        2 => 0.14,
        _ => 0.09,
    };
    let char_h = match n {
        1 => box_h,
        2 => box_h * 0.88,
        3 => box_h * 0.72,
        _ => box_h * 0.60,
    };
    let max_char_w = (box_w - gap * (n - 1) as f32) / n as f32;
    let char_w = max_char_w.min(char_h * 0.72);
    let total_w = char_w * n as f32 + gap * (n - 1) as f32;
    let start_x = -total_w * 0.5;
    let top_y = -char_h * 0.5;

    let mut best = 10.0f32;
    for (i, &ch) in chars.iter().enumerate() {
        let cx0 = start_x + i as f32 * (char_w + gap);
        let u = (x - cx0) / char_w;
        let v = (y - top_y) / char_h;
        // Scale SDF back into badge-space units using average glyph dimension
        let scale = char_w.min(char_h);
        let d = sd_char(ch, u, v) * scale - stroke;
        best = best.min(d);
    }
    best
}

/// Resolution-independent geometric vector SDF for uppercase Latin, digits,
/// arrows, and common keyboard symbols in unit box `u ∈ [0, 1], v ∈ [0, 1]`.
fn sd_char(ch: char, u: f32, v: f32) -> f32 {
    let seg = |x0: f32, y0: f32, x1: f32, y1: f32| sd_segment(u, v, x0, y0, x1, y1);
    let segs = |list: &[(f32, f32, f32, f32)]| -> f32 {
        let mut d = 10.0f32;
        for &(x0, y0, x1, y1) in list {
            d = d.min(seg(x0, y0, x1, y1));
        }
        d
    };

    match ch {
        'A' => segs(&[(0.06, 0.98, 0.50, 0.04), (0.94, 0.98, 0.50, 0.04), (0.22, 0.66, 0.78, 0.66)]),
        'B' => segs(&[
            (0.12, 0.04, 0.12, 0.96),
            (0.12, 0.04, 0.66, 0.04),
            (0.66, 0.04, 0.86, 0.16),
            (0.86, 0.16, 0.86, 0.36),
            (0.86, 0.36, 0.66, 0.48),
            (0.12, 0.48, 0.70, 0.48),
            (0.70, 0.48, 0.90, 0.60),
            (0.90, 0.60, 0.90, 0.84),
            (0.90, 0.84, 0.70, 0.96),
            (0.12, 0.96, 0.70, 0.96),
        ]),
        'C' => segs(&[
            (0.88, 0.18, 0.68, 0.04),
            (0.68, 0.04, 0.32, 0.04),
            (0.32, 0.04, 0.10, 0.24),
            (0.10, 0.24, 0.10, 0.76),
            (0.10, 0.76, 0.32, 0.96),
            (0.32, 0.96, 0.68, 0.96),
            (0.68, 0.96, 0.88, 0.82),
        ]),
        'D' => segs(&[
            (0.12, 0.04, 0.12, 0.96),
            (0.12, 0.04, 0.58, 0.04),
            (0.58, 0.04, 0.88, 0.24),
            (0.88, 0.24, 0.88, 0.76),
            (0.88, 0.76, 0.58, 0.96),
            (0.12, 0.96, 0.58, 0.96),
        ]),
        'E' => segs(&[
            (0.14, 0.04, 0.14, 0.96),
            (0.14, 0.04, 0.88, 0.04),
            (0.14, 0.49, 0.76, 0.49),
            (0.14, 0.96, 0.88, 0.96),
        ]),
        'F' => segs(&[
            (0.14, 0.04, 0.14, 0.96),
            (0.14, 0.04, 0.88, 0.04),
            (0.14, 0.50, 0.76, 0.50),
        ]),
        'G' => segs(&[
            (0.88, 0.18, 0.68, 0.04),
            (0.68, 0.04, 0.32, 0.04),
            (0.32, 0.04, 0.10, 0.24),
            (0.10, 0.24, 0.10, 0.76),
            (0.10, 0.76, 0.32, 0.96),
            (0.32, 0.96, 0.74, 0.96),
            (0.74, 0.96, 0.90, 0.78),
            (0.90, 0.78, 0.90, 0.52),
            (0.52, 0.52, 0.90, 0.52),
        ]),
        'H' => segs(&[(0.12, 0.04, 0.12, 0.96), (0.88, 0.04, 0.88, 0.96), (0.12, 0.50, 0.88, 0.50)]),
        'I' => segs(&[(0.50, 0.04, 0.50, 0.96), (0.24, 0.04, 0.76, 0.04), (0.24, 0.96, 0.76, 0.96)]),
        'J' => segs(&[
            (0.78, 0.04, 0.78, 0.76),
            (0.78, 0.76, 0.58, 0.96),
            (0.58, 0.96, 0.28, 0.96),
            (0.28, 0.96, 0.12, 0.80),
        ]),
        'K' => segs(&[(0.14, 0.04, 0.14, 0.96), (0.88, 0.04, 0.18, 0.54), (0.34, 0.44, 0.90, 0.96)]),
        'L' => segs(&[(0.16, 0.04, 0.16, 0.96), (0.16, 0.96, 0.88, 0.96)]),
        'M' => segs(&[
            (0.08, 0.96, 0.08, 0.04),
            (0.08, 0.04, 0.50, 0.62),
            (0.92, 0.04, 0.50, 0.62),
            (0.92, 0.04, 0.92, 0.96),
        ]),
        'N' => segs(&[(0.12, 0.96, 0.12, 0.04), (0.12, 0.04, 0.88, 0.96), (0.88, 0.96, 0.88, 0.04)]),
        'O' => (sd_round_box(u - 0.5, v - 0.5, 0.40, 0.46, 0.30)).abs(),
        'P' => segs(&[
            (0.14, 0.04, 0.14, 0.96),
            (0.14, 0.04, 0.68, 0.04),
            (0.68, 0.04, 0.88, 0.18),
            (0.88, 0.18, 0.88, 0.42),
            (0.88, 0.42, 0.68, 0.56),
            (0.14, 0.56, 0.68, 0.56),
        ]),
        'Q' => {
            let o = (sd_round_box(u - 0.5, v - 0.48, 0.38, 0.44, 0.28)).abs();
            o.min(seg(0.56, 0.68, 0.92, 0.98))
        }
        'R' => segs(&[
            (0.14, 0.04, 0.14, 0.96),
            (0.14, 0.04, 0.68, 0.04),
            (0.68, 0.04, 0.88, 0.18),
            (0.88, 0.18, 0.88, 0.38),
            (0.88, 0.38, 0.68, 0.52),
            (0.14, 0.52, 0.68, 0.52),
            (0.52, 0.52, 0.90, 0.96),
        ]),
        'S' => segs(&[
            (0.86, 0.18, 0.68, 0.04),
            (0.68, 0.04, 0.30, 0.04),
            (0.30, 0.04, 0.12, 0.18),
            (0.12, 0.18, 0.12, 0.36),
            (0.12, 0.36, 0.30, 0.48),
            (0.30, 0.48, 0.70, 0.52),
            (0.70, 0.52, 0.88, 0.66),
            (0.88, 0.66, 0.88, 0.82),
            (0.88, 0.82, 0.70, 0.96),
            (0.70, 0.96, 0.30, 0.96),
            (0.30, 0.96, 0.12, 0.82),
        ]),
        'T' => segs(&[(0.06, 0.04, 0.94, 0.04), (0.50, 0.04, 0.50, 0.96)]),
        'U' => segs(&[
            (0.12, 0.04, 0.12, 0.74),
            (0.12, 0.74, 0.32, 0.96),
            (0.32, 0.96, 0.68, 0.96),
            (0.68, 0.96, 0.88, 0.74),
            (0.88, 0.74, 0.88, 0.04),
        ]),
        'V' => segs(&[(0.08, 0.04, 0.50, 0.96), (0.92, 0.04, 0.50, 0.96)]),
        'W' => segs(&[
            (0.06, 0.04, 0.24, 0.96),
            (0.24, 0.96, 0.50, 0.38),
            (0.50, 0.38, 0.76, 0.96),
            (0.76, 0.96, 0.94, 0.04),
        ]),
        'X' => segs(&[(0.10, 0.04, 0.90, 0.96), (0.90, 0.04, 0.10, 0.96)]),
        'Y' => segs(&[(0.08, 0.04, 0.50, 0.52), (0.92, 0.04, 0.50, 0.52), (0.50, 0.52, 0.50, 0.96)]),
        'Z' => segs(&[(0.10, 0.04, 0.90, 0.04), (0.90, 0.04, 0.10, 0.96), (0.10, 0.96, 0.90, 0.96)]),
        '0' => {
            let o = (sd_round_box(u - 0.5, v - 0.5, 0.38, 0.46, 0.28)).abs();
            o.min(seg(0.24, 0.76, 0.76, 0.24))
        }
        '1' => segs(&[(0.24, 0.24, 0.52, 0.04), (0.52, 0.04, 0.52, 0.96), (0.22, 0.96, 0.82, 0.96)]),
        '2' => segs(&[
            (0.14, 0.24, 0.34, 0.04),
            (0.34, 0.04, 0.72, 0.04),
            (0.72, 0.04, 0.88, 0.22),
            (0.88, 0.22, 0.88, 0.38),
            (0.88, 0.38, 0.12, 0.96),
            (0.12, 0.96, 0.90, 0.96),
        ]),
        '3' => segs(&[
            (0.14, 0.16, 0.34, 0.04),
            (0.34, 0.04, 0.74, 0.04),
            (0.74, 0.04, 0.88, 0.22),
            (0.88, 0.22, 0.72, 0.48),
            (0.40, 0.48, 0.72, 0.48),
            (0.72, 0.48, 0.90, 0.72),
            (0.90, 0.72, 0.74, 0.96),
            (0.74, 0.96, 0.32, 0.96),
            (0.32, 0.96, 0.12, 0.82),
        ]),
        '4' => segs(&[(0.72, 0.96, 0.72, 0.04), (0.72, 0.04, 0.10, 0.66), (0.10, 0.66, 0.92, 0.66)]),
        '5' => segs(&[
            (0.86, 0.04, 0.16, 0.04),
            (0.16, 0.04, 0.14, 0.48),
            (0.14, 0.48, 0.70, 0.48),
            (0.70, 0.48, 0.88, 0.66),
            (0.88, 0.66, 0.88, 0.80),
            (0.88, 0.80, 0.68, 0.96),
            (0.68, 0.96, 0.28, 0.96),
            (0.28, 0.96, 0.12, 0.82),
        ]),
        '6' => segs(&[
            (0.82, 0.14, 0.62, 0.04),
            (0.62, 0.04, 0.32, 0.04),
            (0.32, 0.04, 0.12, 0.28),
            (0.12, 0.28, 0.12, 0.78),
            (0.12, 0.78, 0.32, 0.96),
            (0.32, 0.96, 0.72, 0.96),
            (0.72, 0.96, 0.88, 0.78),
            (0.88, 0.78, 0.88, 0.62),
            (0.88, 0.62, 0.70, 0.48),
            (0.70, 0.48, 0.14, 0.48),
        ]),
        '7' => segs(&[(0.10, 0.04, 0.90, 0.04), (0.90, 0.04, 0.34, 0.96)]),
        '8' => {
            let top = (sd_round_box(u - 0.5, v - 0.27, 0.34, 0.23, 0.18)).abs();
            let bot = (sd_round_box(u - 0.5, v - 0.73, 0.38, 0.23, 0.18)).abs();
            top.min(bot)
        }
        '9' => segs(&[
            (0.18, 0.86, 0.38, 0.96),
            (0.38, 0.96, 0.68, 0.96),
            (0.68, 0.96, 0.88, 0.72),
            (0.88, 0.72, 0.88, 0.22),
            (0.88, 0.22, 0.68, 0.04),
            (0.68, 0.04, 0.28, 0.04),
            (0.28, 0.04, 0.12, 0.22),
            (0.12, 0.22, 0.12, 0.38),
            (0.12, 0.38, 0.30, 0.52),
            (0.30, 0.52, 0.86, 0.52),
        ]),
        '+' => segs(&[(0.50, 0.14, 0.50, 0.86), (0.14, 0.50, 0.86, 0.50)]),
        '-' => seg(0.14, 0.50, 0.86, 0.50),
        '/' => seg(0.18, 0.92, 0.82, 0.08),
        '.' => sd_circle(u - 0.50, v - 0.86, 0.08),
        '↑' => segs(&[(0.50, 0.10, 0.50, 0.92), (0.50, 0.10, 0.16, 0.44), (0.50, 0.10, 0.84, 0.44)]),
        '↓' => segs(&[(0.50, 0.08, 0.50, 0.90), (0.50, 0.90, 0.16, 0.56), (0.50, 0.90, 0.84, 0.56)]),
        '←' => segs(&[(0.10, 0.50, 0.92, 0.50), (0.10, 0.50, 0.44, 0.16), (0.10, 0.50, 0.44, 0.84)]),
        '→' => segs(&[(0.08, 0.50, 0.90, 0.50), (0.90, 0.50, 0.56, 0.16), (0.90, 0.50, 0.56, 0.84)]),
        '↵' => segs(&[
            (0.84, 0.14, 0.84, 0.60),
            (0.84, 0.60, 0.16, 0.60),
            (0.16, 0.60, 0.42, 0.36),
            (0.16, 0.60, 0.42, 0.84),
        ]),
        '⌫' => segs(&[
            (0.10, 0.50, 0.34, 0.16),
            (0.34, 0.16, 0.92, 0.16),
            (0.92, 0.16, 0.92, 0.84),
            (0.92, 0.84, 0.34, 0.84),
            (0.34, 0.84, 0.10, 0.50),
            (0.46, 0.34, 0.76, 0.66),
            (0.76, 0.34, 0.46, 0.66),
        ]),
        '⇧' => segs(&[
            (0.50, 0.10, 0.10, 0.52),
            (0.50, 0.10, 0.90, 0.52),
            (0.10, 0.52, 0.32, 0.52),
            (0.90, 0.52, 0.68, 0.52),
            (0.32, 0.52, 0.32, 0.90),
            (0.68, 0.52, 0.68, 0.90),
            (0.32, 0.90, 0.68, 0.90),
        ]),
        _ => segs(&[
            (0.18, 0.24, 0.36, 0.06),
            (0.36, 0.06, 0.68, 0.06),
            (0.68, 0.06, 0.84, 0.24),
            (0.84, 0.24, 0.50, 0.56),
            (0.50, 0.56, 0.50, 0.68),
            (0.50, 0.88, 0.50, 0.92),
        ]),
    }
}

#[inline]
fn sd_circle(x: f32, y: f32, r: f32) -> f32 {
    x.hypot(y) - r
}

#[inline]
fn sd_round_box(x: f32, y: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = x.abs() - (bx - r);
    let qy = y.abs() - (by - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 1e-8 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pax - bax * h).hypot(pay - bay * h)
}
