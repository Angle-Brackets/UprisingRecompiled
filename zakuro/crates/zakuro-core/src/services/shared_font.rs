//! a stand-in for the console's shared font. its characters come from a
//! font the host has for Japanese, the alphabets and Japanese a title
//! writes in, or where there is none, printable ASCII from a small bitmap
//! font of our own.

pub use super::prompt_glyphs::{
    DpadHighlight, MouseIcon, PromptDevice, PromptGlyph, PromptGlyphSet, PromptLabel, PsSymbol,
};

/// where the font block a title is handed starts, past the status word and
/// the rest of the block header.
pub const FONT_OFFSET: u32 = 0x80;

/// section offsets inside a BCFNT point at the section's *body*, past its
/// magic and size, and are absolute addresses in the block as mapped.
const SECTION_BODY: u32 = 8;

/// every glyph's cell, in both fonts.
const CELL_WIDTH: u8 = 24;
const CELL_HEIGHT: u8 = 24;
/// cells sit a pixel apart on the sheet, which is where a font's renderer
/// looks for each glyph.
const CELL_STRIDE_X: u16 = CELL_WIDTH as u16 + 1;
const CELL_STRIDE_Y: u16 = CELL_HEIGHT as u16 + 1;
const SHEET_WIDTH: u16 = 256;
const SHEET_HEIGHT: u16 = 256;
const COLUMNS: u16 = SHEET_WIDTH / CELL_STRIDE_X;
const ROWS: u16 = SHEET_HEIGHT / CELL_STRIDE_Y;
/// 4-bit alpha, the format a real shared font's sheets use.
const SHEET_FORMAT_A4: u16 = 11;
/// the GPU takes a texture's address in 8-byte steps, a console's font has
/// its sheets further aligned, to 128 bytes.
const SHEET_ALIGN: u32 = 0x80;
/// the console's own font block, which a title may map no more of.
const BLOCK_LIMIT: u32 = 0x33_2000;
/// characters in a row that get a map of their own rather than going in
/// the list of the rest.
const DIRECT_RUN: usize = 16;

/// the bitmap font enlarges each pixel this much, and moves on less than
/// the cell, its glyphs leave a column or two of their eight blank.
const GLYPH_SCALE: u16 = 3;
const CHARACTER_WIDTH: u8 = 21;

/// the host's font at this many pixels an em, with its baseline on this
/// row of the cell. Real 3DS `cbf_std.bcfnt` has `EM / FINF.height ≈ 0.68..0.73`
/// (`EM ≈ 20..21` inside a 30-px tall cell); `17.5 / 24 = 0.729` matches those
/// proportions so KIU's fixed-width `nw::lyt::TextBox` dialogue lines and
/// power-name bubbles never overflow, while `HOST_BASELINE = 18` leaves 6 px
/// below the baseline so Latin/CJK descenders (`g, j, p, q, y`) never clip.
const EM: f32 = 17.5;
const HOST_BASELINE: u8 = 18;

/// one character, its image in its cell and how wide it is.
#[derive(Clone)]
struct Glyph {
    code: u16,
    /// the cell's pixels, rows of CELL_WIDTH, each 0 to 15.
    alpha: Box<[u8]>,
    /// where the image starts from the pen, how much of it to draw, and
    /// how far the pen moves on.
    left: i8,
    width: u8,
    advance: u8,
}

/// Vector font bytes retained so the GPU can lazily rasterize 4× HD (1024×1024)
/// replacement font sheets on demand with sub-pixel alignment to the 1× BCFNT UVs.
/// Each fallback carries the probe character used to select its subfont in a TTC
/// (`Some('\u{3042}')` for Japanese partners/frontend fonts, `Some('进')` for
/// Simplified Chinese fallbacks).
#[cfg(not(target_os = "horizon"))]
struct HdFontSource {
    primary: Vec<u8>,
    fallbacks: Vec<(Vec<u8>, Option<char>)>,
}

/// a font's glyphs in the order of their characters, the row its baseline
/// is on, and how far its widest characters move the pen.
struct Face {
    glyphs: Vec<Glyph>,
    baseline: u8,
    advance: u8,
    #[cfg(not(target_os = "horizon"))]
    hd_font: Option<std::sync::Arc<HdFontSource>>,
}

/// Ensures the 4× HD vector font sheet replacements are registered in `zakuro-gpu`
/// (idempotent; useful when loading a savestate directly before `apt::get_shared_font`).
/// Disabled on Nintendo Switch (`horizon`) to avoid spawning `rayon` threads or
/// retaining duplicate `pl:u` TTF data in Switch RAM.
pub fn ensure_hd_sheets_registered() {
    #[cfg(not(target_os = "horizon"))]
    {
        static DONE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        DONE.get_or_init(|| {
            if let Some(face) = host_face() {
                let _ = write(1, face);
            }
        });
    }
}

/// builds the font block, laid out for being mapped at base.
pub fn build(base: u32) -> Vec<u8> {
    match host_face() {
        Some(face) => write(base, face),
        None => write(base, &bitmap_face()),
    }
}

/// the font block for face, laid out for being mapped at base.
fn write(base: u32, face: &Face) -> Vec<u8> {
    let glyphs = &face.glyphs;
    let count = glyphs.len() as u32;
    let per_sheet = (COLUMNS * ROWS) as u32;
    let sheets = count.div_ceil(per_sheet).max(1);
    let sheet_size = SHEET_WIDTH as u32 * SHEET_HEIGHT as u32 / 2; // 4 bits per pixel
    let maps = maps(glyphs);

    // sizes first, so every section can be given the address of the next.
    const CFNT_SIZE: u32 = 0x14;
    const FINF_SIZE: u32 = 0x20;
    const TGLP_HEADER_SIZE: u32 = 0x20;
    const CMAP_HEADER_SIZE: u32 = 0x14;
    const CWDH_HEADER_SIZE: u32 = 0x10;

    let finf_at = FONT_OFFSET + CFNT_SIZE;
    let tglp_at = finf_at + FINF_SIZE;
    let sheet_at = align_up(tglp_at + TGLP_HEADER_SIZE, SHEET_ALIGN);
    let cwdh_at = sheet_at + sheets * sheet_size;
    let cwdh_size = CWDH_HEADER_SIZE + align_up(count * 3, 4);
    let mut cmap_at = Vec::with_capacity(maps.len());
    let mut end = cwdh_at + cwdh_size;
    for map in &maps {
        cmap_at.push(end);
        end += CMAP_HEADER_SIZE + align_up(map.payload(), 4);
    }
    let total = end;
    if total > BLOCK_LIMIT {
        log::warn!("the shared font's stand-in takes 0x{total:X} bytes, more than a title may map");
    }

    let mut out = vec![0u8; total as usize];

    // the status word a title polls before it touches anything else, the
    // region's font, the standard one, and how big the font is, which some
    // titles read to tell the font from a resource of their own
    put32(&mut out, 0x00, 2);
    put32(&mut out, 0x04, 1);
    put32(&mut out, 0x08, total - FONT_OFFSET);

    // the file header, CFNU rather than CFNT as the console keeps the font,
    // its pointers already absolute, which the SDK takes as it is instead
    // of turning offsets into pointers a second time
    write_magic(&mut out, FONT_OFFSET, b"CFNU");
    put16(&mut out, FONT_OFFSET + 4, 0xFEFF); // little endian
    put16(&mut out, FONT_OFFSET + 6, CFNT_SIZE as u16);
    put32(&mut out, FONT_OFFSET + 8, 0x0300_0000); // version
    put32(&mut out, FONT_OFFSET + 12, total - FONT_OFFSET);
    put32(&mut out, FONT_OFFSET + 16, 3 + maps.len() as u32); // FINF, TGLP, CWDH, the CMAPs

    // FINF, the font's metrics, and where the other sections are. a
    // character the font lacks shows as its question mark
    let unknown = glyphs.iter().position(|glyph| glyph.code == u16::from(b'?')).unwrap_or(0);
    write_magic(&mut out, finf_at, b"FINF");
    put32(&mut out, finf_at + 4, FINF_SIZE);
    out[finf_at as usize + 8] = 1; // glyph-sheet font
    out[finf_at as usize + 9] = CELL_HEIGHT + 1; // line feed
    put16(&mut out, finf_at + 10, unknown as u16);
    out[finf_at as usize + 12] = 0; // default left spacing
    out[finf_at as usize + 13] = CELL_WIDTH; // default glyph width
    out[finf_at as usize + 14] = face.advance; // default character width
    out[finf_at as usize + 15] = 1; // UTF-16
    put32(&mut out, finf_at + 16, base + tglp_at + SECTION_BODY);
    put32(&mut out, finf_at + 20, base + cwdh_at + SECTION_BODY);
    put32(&mut out, finf_at + 24, base + cmap_at[0] + SECTION_BODY);
    out[finf_at as usize + 28] = CELL_HEIGHT;
    out[finf_at as usize + 29] = CELL_WIDTH;
    out[finf_at as usize + 30] = face.baseline; // ascent

    // TGLP, the sheets the glyph images live in.
    write_magic(&mut out, tglp_at, b"TGLP");
    put32(&mut out, tglp_at + 4, cwdh_at - tglp_at);
    out[tglp_at as usize + 8] = CELL_WIDTH;
    out[tglp_at as usize + 9] = CELL_HEIGHT;
    out[tglp_at as usize + 10] = face.baseline;
    out[tglp_at as usize + 11] = glyphs.iter().map(|glyph| glyph.advance).max().unwrap_or(CELL_WIDTH).max(CELL_WIDTH);
    put32(&mut out, tglp_at + 12, sheet_size);
    put16(&mut out, tglp_at + 16, sheets as u16);
    put16(&mut out, tglp_at + 18, SHEET_FORMAT_A4);
    put16(&mut out, tglp_at + 20, COLUMNS);
    put16(&mut out, tglp_at + 22, ROWS);
    put16(&mut out, tglp_at + 24, SHEET_WIDTH);
    put16(&mut out, tglp_at + 26, SHEET_HEIGHT);
    put32(&mut out, tglp_at + 28, base + sheet_at);
    for (index, glyph) in glyphs.iter().enumerate() {
        let (sheet, cell) = (index as u32 / per_sheet, index as u32 % per_sheet);
        draw_glyph(&mut out[(sheet_at + sheet * sheet_size) as usize..][..sheet_size as usize], cell as u16, glyph);
    }
    // Register lazy 4× native-vector (1024×1024) HD font sheets with zakuro-gpu when
    // building the real mapped font (`base != 0`). Only sheets actually drawn by the
    // game are ever rasterized, giving crisp vector text at 1080p/1440p/4K with zero
    // startup overhead and full compatibility with user texture packs.
    // Gated off on Nintendo Switch (`horizon`) to keep Switch memory & threading untouched.
    #[cfg(not(target_os = "horizon"))]
    if base != 0 {
        if let Some(hd_font) = face.hd_font.as_ref() {
            let mut scratch_rows = Vec::new();
            for sheet in 0..sheets {
                let sheet_slice = &out[(sheet_at + sheet * sheet_size) as usize..][..sheet_size as usize];
                let Some(sheet_hash) = zakuro_gpu::pack::hash(
                    zakuro_gpu::pack::Hashing::Bytes,
                    sheet_slice,
                    zakuro_gpu::texture::TextureFormat::A4,
                    SHEET_WIDTH as u32,
                    SHEET_HEIGHT as u32,
                    &mut scratch_rows,
                ) else {
                    continue;
                };
                let first = (sheet * per_sheet) as usize;
                let end = (first + per_sheet as usize).min(glyphs.len());
                let entries: Vec<(u16, u16, i8)> = glyphs[first..end]
                    .iter()
                    .enumerate()
                    .map(|(cell, g)| (cell as u16, g.code, g.left))
                    .collect();
                let prewarm = entries.iter().any(|&(_, code, _)| {
                    code <= 0x00FF
                        || (0x2000..=0x206F).contains(&code)
                        || (0xE000..=0xE07F).contains(&code)
                });
                let font_src = std::sync::Arc::clone(hd_font);
                let default_prompts = PromptGlyphSet::original_3ds();
                zakuro_gpu::pack::register_builtin(
                    sheet_hash,
                    std::sync::Arc::new(move || render_hd_sheet(&font_src, &entries, Some(&default_prompts))),
                );
                if prewarm {
                    zakuro_gpu::pack::prewarm_builtin(sheet_hash);
                }
            }
        }
    }

    // CWDH, how wide each glyph is.
    write_magic(&mut out, cwdh_at, b"CWDH");
    put32(&mut out, cwdh_at + 4, cwdh_size);
    put16(&mut out, cwdh_at + 8, 0);
    put16(&mut out, cwdh_at + 10, count.saturating_sub(1) as u16);
    put32(&mut out, cwdh_at + 12, 0); // no further width sections
    for (index, glyph) in glyphs.iter().enumerate() {
        let at = (cwdh_at + CWDH_HEADER_SIZE) as usize + index * 3;
        out[at] = glyph.left as u8;
        out[at + 1] = glyph.width;
        out[at + 2] = glyph.advance;
    }

    // CMAP, which glyph each character uses, each map pointing on to the
    // next, runs of characters in a row first and the list of the rest last.
    for (i, (map, &at)) in maps.iter().zip(&cmap_at).enumerate() {
        let next = cmap_at.get(i + 1).map_or(0, |&next| base + next + SECTION_BODY);
        write_magic(&mut out, at, b"CMAP");
        put32(&mut out, at + 4, CMAP_HEADER_SIZE + align_up(map.payload(), 4));
        put32(&mut out, at + 16, next);
        match map {
            Map::Direct { begin, end, first } => {
                put16(&mut out, at + 8, *begin);
                put16(&mut out, at + 10, *end);
                put16(&mut out, at + 12, 0); // direct
                put16(&mut out, at + 20, *first);
            }
            Map::Scan(pairs) => {
                put16(&mut out, at + 8, pairs.first().map_or(0, |pair| pair.0));
                put16(&mut out, at + 10, pairs.last().map_or(0, |pair| pair.0));
                put16(&mut out, at + 12, 2); // scan
                put16(&mut out, at + 20, pairs.len() as u16);
                for (n, &(code, index)) in pairs.iter().enumerate() {
                    put16(&mut out, at + 22 + n as u32 * 4, code);
                    put16(&mut out, at + 24 + n as u32 * 4, index);
                }
            }
        }
    }

    out
}

/// how a CMAP gives the glyph of a character.
enum Map {
    /// characters from begin to end, the glyphs from first on in order.
    Direct { begin: u16, end: u16, first: u16 },
    /// pairs of a character and its glyph, in the order of the characters,
    /// which the SDK searches.
    Scan(Vec<(u16, u16)>),
}

impl Map {
    fn payload(&self) -> u32 {
        match self {
            Map::Direct { .. } => 2,
            Map::Scan(pairs) => 2 + pairs.len() as u32 * 4,
        }
    }
}

/// the maps that give each glyph's character, glyphs in order of their
/// characters: runs of characters in a row each a direct map, the rest in
/// one scanned list after them.
fn maps(glyphs: &[Glyph]) -> Vec<Map> {
    let mut maps = Vec::new();
    let mut rest = Vec::new();
    let mut start = 0;
    while start < glyphs.len() {
        let mut end = start + 1;
        while end < glyphs.len() && glyphs[end].code == glyphs[end - 1].code + 1 {
            end += 1;
        }
        if end - start >= DIRECT_RUN {
            maps.push(Map::Direct { begin: glyphs[start].code, end: glyphs[end - 1].code, first: start as u16 });
        } else {
            rest.extend((start..end).map(|index| (glyphs[index].code, index as u16)));
        }
        start = end;
    }
    if !rest.is_empty() || maps.is_empty() {
        maps.push(Map::Scan(rest));
    }
    maps
}

/// puts a glyph's image in a cell of a sheet, laid out as the GPU reads
/// a texture.
fn draw_glyph(sheet: &mut [u8], cell: u16, glyph: &Glyph) {
    // past the line that starts each cell
    let cell_x = (cell % COLUMNS) * CELL_STRIDE_X + 1;
    let cell_y = (cell / COLUMNS) * CELL_STRIDE_Y + 1;
    for (row, line) in glyph.alpha.chunks(CELL_WIDTH as usize).enumerate() {
        for (column, &alpha) in line.iter().enumerate().filter(|&(_, &alpha)| alpha != 0) {
            let texel = morton_index((cell_x + column as u16) as u32, (cell_y + row as u16) as u32, SHEET_WIDTH as u32);
            // two 4-bit texels per byte, low nibble first.
            sheet[texel as usize / 2] |= (alpha & 0xF) << if texel.is_multiple_of(2) { 0 } else { 4 };
        }
    }
}

/// printable ASCII from the 8x8 bitmap font, each pixel enlarged.
fn bitmap_face() -> Face {
    use crate::services::glyphs::GLYPHS;

    let glyphs = GLYPHS
        .iter()
        .enumerate()
        .map(|(index, rows)| {
            let mut alpha = vec![0u8; CELL_WIDTH as usize * CELL_HEIGHT as usize].into_boxed_slice();
            for (row, bits) in rows.iter().enumerate() {
                for column in (0..8).filter(|column| bits >> (7 - column) & 1 != 0) {
                    for dy in 0..GLYPH_SCALE as usize {
                        for dx in 0..GLYPH_SCALE as usize {
                            let (x, y) = (column * GLYPH_SCALE as usize + dx, row * GLYPH_SCALE as usize + dy);
                            alpha[y * CELL_WIDTH as usize + x] = 15;
                        }
                    }
                }
            }
            Glyph { code: 0x20 + index as u16, alpha, left: 0, width: CELL_WIDTH, advance: CHARACTER_WIDTH }
        })
        .collect();
    Face {
        glyphs,
        baseline: CELL_HEIGHT - GLYPH_SCALE as u8,
        advance: CHARACTER_WIDTH,
        #[cfg(not(target_os = "horizon"))]
        hd_font: None,
    }
}

/// the characters the console's font has, near enough: JIS X 0208's, with
/// the NEC row of circled numbers, the Latin alphabets of European titles,
/// and full and half width forms.
fn characters() -> Vec<char> {
    let mut characters: Vec<char> = include_str!("jis0208.txt").chars().filter(|&c| c != '\n').collect();
    let ranges = [
        0x20..=0x7E,
        0xA0..=0x17F,
        0x2010..=0x2027,
        0x2030..=0x203B,
        0x20AC..=0x20AC,
        0x2122..=0x2122,
        0x2190..=0x2199,
        0x2460..=0x2473,
        0x3000..=0x30FF,
        0xE000..=0xE07F,
        0xFF01..=0xFF9F,
        0xFFE0..=0xFFE6,
    ];
    characters.extend(ranges.into_iter().flatten().filter_map(char::from_u32));
    // Simplified Chinese characters used by fan translations of Kid Icarus: Uprising
    // (contributed in issue #4) so translated text renders cleanly instead of '?'.
    characters.extend(include_str!("kiu_cn_chars.txt").chars().filter(|c| !c.is_whitespace()));
    characters.sort_unstable();
    characters.dedup();
    characters
}

/// Stand-in Unicode characters for the 3DS shared font's Private Use Area
/// symbols (`U+E000..=U+E07F`, button prompts and directional arrows) when
/// the host or user-supplied font lacks Nintendo's PUA glyphs.
fn pua_stand_in(character: char) -> Option<char> {
    match character as u32 {
        0xE000 => Some('A'),
        0xE001 => Some('B'),
        0xE002 => Some('X'),
        0xE003 => Some('Y'),
        0xE004 | 0xE052 => Some('L'),
        0xE005 | 0xE053 => Some('R'),
        0xE006 => Some('+'),
        0xE015 => Some('\u{2605}'),
        0xE016 => Some('\u{2606}'),
        0xE017 => Some('\u{2665}'),
        0xE019 | 0xE07C => Some('\u{2192}'),
        0xE01A | 0xE07B => Some('\u{2190}'),
        0xE01B | 0xE079 => Some('\u{2191}'),
        0xE01C | 0xE07A => Some('\u{2193}'),
        0xE073 => Some('\u{2022}'),
        _ => None,
    }
}

/// the host's font for Japanese made into glyphs, the first time a title
/// asks for the shared font, none where the host has no such font.
fn host_face() -> Option<&'static Face> {
    static FACE: std::sync::OnceLock<Option<Face>> = std::sync::OnceLock::new();
    FACE.get_or_init(|| {
        let face = host_font().and_then(|HostFont { path, data, fallbacks, borrowed, active }| {
            let fb_slices: Vec<(&[u8], Option<char>)> = fallbacks.iter().map(|(bytes, probe)| (bytes.as_slice(), *probe)).collect();
            #[allow(unused_mut)]
            let mut face = rasterize_with_fallbacks(&data, &fb_slices)?;
            let glyph_count = face.glyphs.len();
            let fb_count = fb_slices.len();
            #[cfg(not(target_os = "horizon"))]
            {
                face.hd_font = Some(std::sync::Arc::new(HdFontSource { primary: data, fallbacks }));
            }
            log::info!(
                "the shared font's stand-in draws {glyph_count} characters from {} (from {}{borrowed}, +{fb_count} fallback font(s){})",
                path.display(),
                active.origin.describe(),
                if cfg!(not(target_os = "horizon")) { ", 4x HD vector sheets enabled" } else { "" },
            );
            let _ = ACTIVE_FONT.set(active);
            Some(face)
        });
        if face.is_none() {
            log::warn!("no font found can draw a title's text, the shared font's stand-in draws ASCII with its bitmap font");
            let _ = ACTIVE_FONT.set(ActiveFont {
                path: "the built-in bitmap font".into(),
                summary: "the built-in bitmap font (ASCII only)".into(),
                origin: FontOrigin::Bitmap,
                requested: FONT_OVERRIDE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone(),
            });
        }
        face
    })
    .as_ref()
}

/// glyphs for the characters a font has, at EM pixels an em.
#[allow(dead_code)]
fn rasterize(data: &[u8]) -> Option<Face> {
    rasterize_with_fallbacks(data, &[])
}

/// whether `face` has a non-empty outline for `ch` (rejecting `.notdef` and
/// empty-outline stub glyphs such as DroidSansFallback's Latin placeholders).
fn has_glyph_outline(face: &ab_glyph::FontRef<'_>, ch: char) -> bool {
    use ab_glyph::Font;
    let id = face.glyph_id(ch);
    id.0 != 0 && face.outline(id).is_some()
}

/// Opens a font slice, preferring a subfont index in a TrueType Collection
/// that draws `probe` when index 0 lacks it (e.g. NotoSansCJK `.ttc` where
/// JP is index 0 and Simplified Chinese is index 2).
fn open_font_for<'a>(data: &'a [u8], probe: Option<char>) -> Option<ab_glyph::FontRef<'a>> {
    use ab_glyph::FontRef;
    let first = FontRef::try_from_slice_and_index(data, 0).ok()?;
    if let Some(ch) = probe {
        if has_glyph_outline(&first, ch) {
            return Some(first);
        }
        for idx in 1..8u32 {
            let Ok(face) = FontRef::try_from_slice_and_index(data, idx) else { break };
            if has_glyph_outline(&face, ch) {
                return Some(face);
            }
        }
    }
    Some(first)
}

/// Opens `data` with `probe` and, when opening a Japanese face (`Some('\u{3042}')`)
/// from a multi-face TTC whose chosen subfont lacks Simplified Chinese (`'进'`),
/// also returns any Simplified Chinese subfont in the same TTC so callers do not
/// need a duplicate font buffer.
fn open_face_and_sc_subfont<'a>(
    data: &'a [u8],
    probe: Option<char>,
) -> (Option<ab_glyph::FontRef<'a>>, Option<ab_glyph::FontRef<'a>>) {
    use ab_glyph::FontRef;
    let Some(face) = open_font_for(data, probe) else {
        return (None, None);
    };
    let sc = if probe == Some('\u{3042}') && !has_glyph_outline(&face, '进') {
        (0..8u32)
            .map_while(|idx| FontRef::try_from_slice_and_index(data, idx).ok())
            .find(|sub| has_glyph_outline(sub, '进'))
    } else {
        None
    };
    (Some(face), sc)
}

/// Computes BCFNT `CWDH` `(left, glyph_width)` from `ab_glyph`'s `px_bounds`
/// horizontal span, flooring `min_x` and ceiling `max_x` so negative bearings
/// align with the rasterized pixel grid and the rightmost pixel column of a
/// glyph is never truncated off.
fn glyph_horizontal_span(min_x: f32, max_x: f32) -> (i8, u8) {
    let left_px = min_x.floor();
    let right_px = max_x.ceil();
    let left = left_px.clamp(-128.0, 127.0) as i8;
    let drawn = (right_px - left_px).clamp(0.0, CELL_WIDTH as f32) as u8;
    (left, drawn)
}

fn rasterize_with_fallbacks(data: &[u8], fallbacks: &[(&[u8], Option<char>)]) -> Option<Face> {
    use ab_glyph::{point, Font, FontRef, PxScale};

    let (Some(font), primary_sc) = open_face_and_sc_subfont(data, Some('\u{3042}')) else {
        return None;
    };
    let per_unit = EM / font.units_per_em()?;
    let scale = PxScale::from(font.height_unscaled() * per_unit);
    let mut fb_faces: Vec<(FontRef<'_>, f32, PxScale)> = Vec::new();
    let mut deferred_sc: Vec<FontRef<'_>> = Vec::new();
    if let Some(sc) = primary_sc {
        deferred_sc.push(sc);
    }
    for &(bytes, probe) in fallbacks {
        let (face, sc) = open_face_and_sc_subfont(bytes, probe);
        if let Some(f) = face {
            if let Some(upem) = f.units_per_em() {
                let u = EM / upem;
                let s = PxScale::from(f.height_unscaled() * u);
                fb_faces.push((f, u, s));
            }
        }
        if let Some(sc) = sc {
            deferred_sc.push(sc);
        }
    }
    for sc in deferred_sc {
        if let Some(upem) = sc.units_per_em() {
            let u = EM / upem;
            let s = PxScale::from(sc.height_unscaled() * u);
            fb_faces.push((sc, u, s));
        }
    }
    let (width, height) = (CELL_WIDTH as usize, CELL_HEIGHT as usize);
    let raster_one = |font: &FontRef<'_>, per_unit: f32, scale: PxScale, character: char| -> Option<Glyph> {
        let id = font.glyph_id(character);
        if id.0 == 0 {
            return None;
        }
        let advance = (font.h_advance_unscaled(id) * per_unit).round().clamp(0.0, 255.0) as u8;
        let mut alpha = vec![0u8; width * height].into_boxed_slice();
        let (mut left, mut drawn) = (0, 0);
        if let Some(outline) = font.outline_glyph(id.with_scale_and_position(scale, point(0.0, HOST_BASELINE as f32))) {
            let bounds = outline.px_bounds();
            (left, drawn) = glyph_horizontal_span(bounds.min.x, bounds.max.x);
            let min_y = bounds.min.y.floor() as i32;
            outline.draw(|x, y, coverage| {
                let (x, y) = (x as usize, min_y + y as i32);
                if x < width && (0..height as i32).contains(&y) {
                    let pixel = &mut alpha[y as usize * width + x];
                    *pixel = (*pixel).max((coverage * 15.0).round().clamp(0.0, 15.0) as u8);
                }
            });
        } else if !character.is_whitespace() {
            return None;
        }
        Some(Glyph { code: character as u16, alpha, left, width: drawn, advance })
    };
    let raster_chain = |character: char| -> Option<Glyph> {
        raster_one(&font, per_unit, scale, character).or_else(|| {
            fb_faces
                .iter()
                .find_map(|(f, u, s)| raster_one(f, *u, *s, character))
        })
    };
    let default_prompts = PromptGlyphSet::original_3ds();
    let make_glyph = |&character: &char| {
        if let Some(pg) = default_prompts.glyph_for_code(character as u16) {
            let alpha = super::prompt_glyphs::render_prompt_glyph_a4(pg, width, height);
            let (left, drawn, advance) = super::prompt_glyphs::prompt_glyph_metrics(CELL_WIDTH);
            return Some(Glyph { code: character as u16, alpha, left, width: drawn, advance });
        }
        raster_chain(character).or_else(|| {
            let stand_in = pua_stand_in(character)?;
            let mut g = raster_chain(stand_in)?;
            g.code = character as u16;
            Some(g)
        })
    };
    #[cfg(target_os = "horizon")]
    let glyphs: Vec<Glyph> = characters().iter().filter_map(make_glyph).collect();
    #[cfg(not(target_os = "horizon"))]
    let glyphs: Vec<Glyph> = {
        use rayon::prelude::*;
        characters().par_iter().filter_map(make_glyph).collect()
    };
    // a font (plus any system fallback) that lacks kana and basic Latin is unusable
    let has_kana = glyphs.iter().any(|glyph| glyph.code == 0x3042);
    let has_latin = glyphs.iter().any(|glyph| glyph.code == b'A' as u16);
    if !has_kana && !has_latin {
        return None;
    }
    let wide_ref = if has_glyph_outline(&font, '\u{3042}') {
        (font.h_advance_unscaled(font.glyph_id('\u{3042}')) * per_unit).round()
    } else if let Some((f, u, _)) = fb_faces.iter().find(|(f, _, _)| has_glyph_outline(f, '\u{3042}')) {
        (f.h_advance_unscaled(f.glyph_id('\u{3042}')) * *u).round()
    } else {
        EM
    };
    let advance = wide_ref.clamp(0.0, 255.0) as u8;
    Some(Face {
        glyphs,
        baseline: HOST_BASELINE,
        advance,
        #[cfg(not(target_os = "horizon"))]
        hd_font: None,
    })
}

/// Native 4× HD vector rasterizer for a single shared-font sheet (`1024×1024` RGBA8).
/// Mirrors the exact cell layout, baseline, and per-glyph `left` bearing of the 1× `A4`
/// sheet so guest 3DS UVs land on crisp 8-bit anti-aliased vector curves with 0 px shift.
#[cfg(not(target_os = "horizon"))]
fn render_hd_sheet(
    font_src: &HdFontSource,
    entries: &[(u16, u16, i8)],
    prompts: Option<&PromptGlyphSet>,
) -> Result<(u32, u32, Vec<u8>), String> {
    use ab_glyph::{point, Font, FontRef, PxScale};

    const HD_SCALE: u32 = 4;
    const HD_SHEET_W: u32 = SHEET_WIDTH as u32 * HD_SCALE;
    const HD_SHEET_H: u32 = SHEET_HEIGHT as u32 * HD_SCALE;
    const HD_CELL_W: i32 = CELL_WIDTH as i32 * HD_SCALE as i32;
    const HD_CELL_H: i32 = CELL_HEIGHT as i32 * HD_SCALE as i32;
    let em_hd = EM * HD_SCALE as f32;

    let (primary, primary_sc) = open_face_and_sc_subfont(&font_src.primary, Some('\u{3042}'));
    let primary = primary.ok_or_else(|| "primary HD font could not be parsed".to_owned())?;
    let primary_upem = primary.units_per_em().ok_or("primary HD font missing upem")?;
    let primary_scale = PxScale::from(primary.height_unscaled() * (em_hd / primary_upem));

    let mut fb_faces: Vec<(FontRef<'_>, PxScale)> = Vec::new();
    let mut deferred_sc: Vec<FontRef<'_>> = Vec::new();
    if let Some(sc) = primary_sc {
        deferred_sc.push(sc);
    }
    for (bytes, probe) in &font_src.fallbacks {
        let (face, sc) = open_face_and_sc_subfont(bytes, *probe);
        if let Some(f) = face {
            if let Some(upem) = f.units_per_em() {
                let s = PxScale::from(f.height_unscaled() * (em_hd / upem));
                fb_faces.push((f, s));
            }
        }
        if let Some(sc) = sc {
            deferred_sc.push(sc);
        }
    }
    for sc in deferred_sc {
        if let Some(upem) = sc.units_per_em() {
            let s = PxScale::from(sc.height_unscaled() * (em_hd / upem));
            fb_faces.push((sc, s));
        }
    }

    let mut rgba = vec![0u8; (HD_SHEET_W * HD_SHEET_H * 4) as usize];
    let baseline_hd = HOST_BASELINE as f32 * HD_SCALE as f32;

    let draw_with_font = |font: &FontRef<'_>, scale: PxScale, ch: char, cell: u16, left_1x: i8, rgba: &mut [u8]| -> bool {
        let id = font.glyph_id(ch);
        if id.0 == 0 {
            return false;
        }
        let cell_x_hd = (((cell % COLUMNS) * CELL_STRIDE_X + 1) as i32) * HD_SCALE as i32;
        let cell_y_hd = (((cell / COLUMNS) * CELL_STRIDE_Y + 1) as i32) * HD_SCALE as i32;
        let pen = point(-(left_1x as f32) * HD_SCALE as f32, baseline_hd);
        if let Some(outline) = font.outline_glyph(id.with_scale_and_position(scale, pen)) {
            let bounds = outline.px_bounds();
            let min_x = bounds.min.x.floor() as i32;
            let min_y = bounds.min.y.floor() as i32;
            outline.draw(|x, y, coverage| {
                let gx = min_x + x as i32;
                let gy = min_y + y as i32;
                if (0..HD_CELL_W).contains(&gx) && (0..HD_CELL_H).contains(&gy) {
                    let dst_x = (cell_x_hd + gx) as usize;
                    let dst_y = (cell_y_hd + gy) as usize;
                    let a = (coverage * 255.0).round().clamp(0.0, 255.0) as u8;
                    let slot = &mut rgba[(dst_y * HD_SHEET_W as usize + dst_x) * 4 + 3];
                    *slot = (*slot).max(a);
                }
            });
            true
        } else {
            ch.is_whitespace()
        }
    };

    let draw_chain = |ch: char, cell: u16, left_1x: i8, rgba: &mut [u8]| -> bool {
        if draw_with_font(&primary, primary_scale, ch, cell, left_1x, rgba) {
            return true;
        }
        for &(ref f, s) in &fb_faces {
            if draw_with_font(f, s, ch, cell, left_1x, rgba) {
                return true;
            }
        }
        false
    };

    for &(cell, code, left_1x) in entries {
        if let Some(pg) = prompts.and_then(|p| p.glyph_for_code(code)) {
            let cell_x_hd = (((cell % COLUMNS) * CELL_STRIDE_X + 1) as usize) * HD_SCALE as usize;
            let cell_y_hd = (((cell / COLUMNS) * CELL_STRIDE_Y + 1) as usize) * HD_SCALE as usize;
            super::prompt_glyphs::render_prompt_glyph_hd(
                pg,
                &mut rgba,
                HD_SHEET_W as usize,
                cell_x_hd,
                cell_y_hd,
                HD_CELL_W as usize,
                HD_CELL_H as usize,
            );
            continue;
        }
        let Some(ch) = char::from_u32(code as u32) else { continue };
        if !draw_chain(ch, cell, left_1x, &mut rgba) {
            if let Some(stand_in) = pua_stand_in(ch) {
                let _ = draw_chain(stand_in, cell, left_1x, &mut rgba);
            }
        }
    }

    Ok((HD_SHEET_W, HD_SHEET_H, rgba))
}

/// a font the embedding frontend hands over (the Switch's own system font,
/// read from its `pl:u` service), tried after any font file the user placed.
static FRONTEND_FONT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
/// secondary CJK fallback font from the embedding frontend (e.g. Switch's
/// `PlSharedFontType_ChineseSimplified`), used for Simplified Chinese glyphs
/// not covered by the primary JP/US/EU system font.
static FRONTEND_CJK_FONT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();

/// gives the stand-in a TrueType font from the frontend. call before the
/// title first asks for the shared font; the data is copied.
pub fn set_frontend_font(data: &[u8]) {
    let _ = FRONTEND_FONT.set(data.to_vec());
}

/// gives the stand-in a secondary CJK fallback TrueType font from the frontend
/// (e.g. Switch's `PlSharedFontType_ChineseSimplified`).
pub fn set_frontend_cjk_font(data: &[u8]) {
    let _ = FRONTEND_CJK_FONT.set(data.to_vec());
}

/// the variable naming a font file to draw with, ahead of the frontend's
/// setting and the search.
pub const FONT_VARIABLE: &str = "ZAKURO_FONT";

/// font files the user may place by hand, tried after the font the
/// ZAKURO_FONT variable or the frontend's setting names. any TrueType or
/// OpenType font with kana and Latin letters in it will do.
const USER_FONT_PATHS: &[&str] = &[
    "sdmc:/switch/uprisingnx/data/font.ttf",
    "sdmc:/switch/uprisingnx/data/font.otf",
    "sdmc:/switch/uprisingnx/data/font.ttc",
    "sdmc:/switch/uprisingnx/font.ttf",
];

/// the font file the frontend's settings name, if any.
static FONT_OVERRIDE: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// names a font file for the stand-in to draw with in place of the one the
/// search finds, None to search. the ZAKURO_FONT variable still comes
/// first. the stand-in is made once, the first time a title asks for the
/// shared font, so a change after that shows at the next start.
pub fn set_font_override(path: Option<std::path::PathBuf>) {
    *FONT_OVERRIDE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = path;
}

/// where the font the stand-in draws with came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontOrigin {
    /// the ZAKURO_FONT variable named it.
    Variable,
    /// the frontend's setting named it.
    Setting,
    /// it was placed by hand where the stand-in looks.
    PlacedByHand,
    /// the search found it among the system's fonts.
    System,
    /// the frontend handed it over.
    Frontend,
    /// no font would do, the small bitmap font of our own draws ASCII.
    Bitmap,
}

impl FontOrigin {
    fn describe(self) -> &'static str {
        match self {
            FontOrigin::Variable => "the ZAKURO_FONT variable",
            FontOrigin::Setting => "the font setting",
            FontOrigin::PlacedByHand => "the places for a font placed by hand",
            FontOrigin::System => "the search of the system's fonts",
            FontOrigin::Frontend => "the frontend",
            FontOrigin::Bitmap => "the built-in bitmap font",
        }
    }
}

/// the font the stand-in was made with, for a frontend to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveFont {
    /// the font file, or a description where there is none.
    pub path: std::path::PathBuf,
    /// its file name and those of any fonts it borrows characters from.
    pub summary: String,
    pub origin: FontOrigin,
    /// the font the frontend's setting named when the stand-in was made.
    pub requested: Option<std::path::PathBuf>,
}

static ACTIVE_FONT: std::sync::OnceLock<ActiveFont> = std::sync::OnceLock::new();

/// the font the stand-in was made with, None until a title first asks for
/// the shared font (or ever, when a dump of the console's font is used).
pub fn active_font() -> Option<&'static ActiveFont> {
    ACTIVE_FONT.get()
}

/// what a font file can draw, as far as the stand-in is concerned: kana for
/// Japanese, the Latin letters and digits every language's text uses, and
/// Simplified Chinese for fan translations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Coverage {
    kana: bool,
    latin: bool,
    simplified: bool,
}

impl Coverage {
    fn complete(self) -> bool {
        self.kana && self.latin
    }

    /// why the font cannot draw a title's text on its own, if it cannot.
    fn lacking(self) -> Option<&'static str> {
        match (self.kana, self.latin) {
            (true, true) => None,
            (true, false) => Some("has Japanese but no Latin letters"),
            (false, true) => Some("has Latin letters but no Japanese"),
            (false, false) => Some("has neither Japanese nor Latin letters"),
        }
    }
}

/// a font file that could not be used, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Unread {
    /// there is no file there, which for the places searched is no news.
    Missing,
    Broken(String),
}

/// the characters a font needs outlines for to count as having kana, and
/// as having the Latin alphabet. DroidSansFallback, which fontconfig names
/// for Japanese on some systems (Batocera), has the kana and no letters.
const KANA_PROBES: &[char] = &['\u{3042}', '\u{30A2}', '\u{3093}'];
const LATIN_PROBES: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// what a font file's face for Japanese (or its first face) can draw, an
/// error where it is no font ab_glyph can read.
fn coverage(data: &[u8]) -> Result<Coverage, String> {
    use ab_glyph::Font;
    let face = open_font_for(data, Some('\u{3042}')).ok_or("is not a font file this build can read")?;
    if face.units_per_em().is_none() {
        return Err("has no units per em".into());
    }
    let draws = |character: char| {
        let id = face.glyph_id(character);
        id.0 != 0 && face.outline(id).is_some()
    };
    Ok(Coverage {
        kana: KANA_PROBES.iter().all(|&character| draws(character)),
        latin: LATIN_PROBES.chars().all(draws),
        simplified: usable_cjk_sc(data),
    })
}

/// maximum font file size `read_font` will load into memory (64 MiB: plenty
/// for large CJK TTCs like NotoSansCJK while refusing ROMs, `/dev/zero`, or FIFOs).
const MAX_FONT_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// a font file read from where it is and looked over.
fn read_font(path: &std::path::Path) -> Result<(Vec<u8>, Coverage), Unread> {
    use std::io::Read;

    let meta = std::fs::metadata(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Unread::Missing,
        _ => Unread::Broken(format!("could not be read ({error})")),
    })?;
    if !meta.is_file() {
        return Err(Unread::Broken("is not a regular file".into()));
    }
    if meta.len() > MAX_FONT_FILE_BYTES {
        return Err(Unread::Broken(format!(
            "is too large ({} bytes; maximum is {} MiB)",
            meta.len(),
            MAX_FONT_FILE_BYTES / (1024 * 1024),
        )));
    }
    let file = std::fs::File::open(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => Unread::Missing,
        _ => Unread::Broken(format!("could not be read ({error})")),
    })?;
    let mut data = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_FONT_FILE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|error| Unread::Broken(format!("could not be read ({error})")))?;
    if data.len() as u64 > MAX_FONT_FILE_BYTES {
        return Err(Unread::Broken(format!(
            "is too large (maximum is {} MiB)",
            MAX_FONT_FILE_BYTES / (1024 * 1024),
        )));
    }
    let coverage = coverage(&data).map_err(Unread::Broken)?;
    Ok((data, coverage))
}

/// what a font file the player picks would draw, said for a frontend to
/// show, or why it cannot be used.
pub fn check_font_file(path: &std::path::Path) -> Result<&'static str, String> {
    let coverage = match read_font(path) {
        Ok((_, coverage)) => coverage,
        Err(Unread::Missing) => return Err("is not there".into()),
        Err(Unread::Broken(why)) => return Err(why),
    };
    match (coverage.kana, coverage.latin) {
        (true, true) => Ok("Japanese and Latin letters"),
        (true, false) => Ok("Japanese only, Latin letters come from a system font"),
        (false, true) => Ok("Latin letters only, Japanese comes from a system font"),
        (false, false) => Err("has neither Japanese nor Latin letters".into()),
    }
}

/// a font file read and looked over.
#[derive(Clone)]
struct Checked {
    path: std::path::PathBuf,
    data: Vec<u8>,
    coverage: Coverage,
}

/// the font the stand-in draws with, and the fonts it borrows the
/// characters it lacks from.
struct Chosen {
    font: Checked,
    origin: FontOrigin,
    partners: Vec<Checked>,
}

type FontLoader<'a> = dyn Fn(&std::path::Path) -> Result<(Vec<u8>, Coverage), Unread> + 'a;
type FontStage<'a> = Box<dyn FnOnce() -> Vec<std::path::PathBuf> + 'a>;

/// the system's fonts, read in turn as the search reaches them, the places
/// most likely first and the ones that take asking fontconfig after.
/// those with kana or Latin letters are kept for pairing.
struct SystemFonts<'a> {
    stages: std::collections::VecDeque<FontStage<'a>>,
    queue: std::collections::VecDeque<std::path::PathBuf>,
    seen: std::collections::HashSet<std::path::PathBuf>,
    read: Vec<Checked>,
    load: &'a FontLoader<'a>,
}

impl<'a> SystemFonts<'a> {
    fn new(stages: Vec<FontStage<'a>>, load: &'a FontLoader<'a>) -> Self {
        Self { stages: stages.into(), queue: Default::default(), seen: Default::default(), read: Vec::new(), load }
    }

    /// keeps a path out of the search, a font already looked at.
    fn pass_over(&mut self, path: &std::path::Path) {
        self.seen.insert(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned()));
    }

    fn next_path(&mut self) -> Option<std::path::PathBuf> {
        loop {
            if let Some(path) = self.queue.pop_front() {
                let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if self.seen.insert(key) {
                    return Some(path);
                }
                continue;
            }
            let stage = self.stages.pop_front()?;
            self.queue.extend(stage());
        }
    }

    /// reads the next font of use, false when there are no more.
    fn read_next(&mut self) -> bool {
        while let Some(path) = self.next_path() {
            match (self.load)(&path) {
                Err(Unread::Missing) => {}
                Err(Unread::Broken(why)) => log::info!("the shared font's stand-in passes over {}: it {why}", path.display()),
                Ok((data, coverage)) => {
                    if let Some(why) = coverage.lacking() {
                        log::info!("the shared font's stand-in found {}, which {why}", path.display());
                    }
                    if coverage.kana || coverage.latin {
                        self.read.push(Checked { path, data, coverage });
                        return true;
                    }
                }
            }
        }
        false
    }

    /// the first of the system's fonts with what is wanted.
    fn find(&mut self, wanted: impl Fn(Coverage) -> bool) -> Option<&Checked> {
        let mut from = 0;
        loop {
            if let Some(at) = self.read[from..].iter().position(|font| wanted(font.coverage)) {
                return Some(&self.read[from + at]);
            }
            from = self.read.len();
            if !self.read_next() {
                return None;
            }
        }
    }
}

/// the fonts to borrow from for what a font lacks, nothing where the
/// frontend's font has it, or why the font cannot be used. a Latin-only
/// font still works on its own when the system has no Japanese font.
fn partners_for(coverage: Coverage, frontend: Option<&Checked>, system: &mut SystemFonts) -> Result<Vec<Checked>, String> {
    let Some(lacking) = coverage.lacking() else { return Ok(Vec::new()) };
    let (wanted, what, required): (fn(Coverage) -> bool, &str, bool) = match (coverage.kana, coverage.latin) {
        (true, _) => (|coverage| coverage.latin, "Latin letters", true),
        (false, true) => (|coverage| coverage.kana, "Japanese", false),
        (false, false) => return Err(lacking.to_owned()),
    };
    if frontend.is_some_and(|font| wanted(font.coverage)) {
        return Ok(Vec::new());
    }
    match system.find(wanted) {
        Some(font) => Ok(vec![font.clone()]),
        None if !required => Ok(Vec::new()),
        None => Err(format!("{lacking}, and no font with {what} was found to go with it")),
    }
}

/// the font the stand-in draws with: the first font named (by the
/// ZAKURO_FONT variable, the frontend's setting, or placed by hand) that
/// can draw a title's text, with a font for what it lacks where it has
/// only Japanese or only Latin letters; failing those the first of the
/// system's fonts with both; then the frontend's; then a font with only
/// Japanese paired with one with Latin letters; then one with Latin
/// letters alone. None leaves the bitmap font.
fn choose_font(named: &[(std::path::PathBuf, FontOrigin)], frontend: Option<&Checked>, system: &mut SystemFonts) -> Option<Chosen> {
    for (path, origin) in named {
        system.pass_over(path);
        let font = match (system.load)(path) {
            Ok((data, coverage)) => Checked { path: path.clone(), data, coverage },
            Err(Unread::Missing) if *origin == FontOrigin::PlacedByHand => continue,
            Err(Unread::Missing) => {
                log::warn!("{}, from {}, is not there; looking for a font instead", path.display(), origin.describe());
                continue;
            }
            Err(Unread::Broken(why)) => {
                log::warn!("{}, from {}, {why}; looking for a font instead", path.display(), origin.describe());
                continue;
            }
        };
        match partners_for(font.coverage, frontend, system) {
            Ok(partners) => return Some(Chosen { font, origin: *origin, partners }),
            Err(why) => log::warn!("{}, from {}, {why}; looking for a font instead", path.display(), origin.describe()),
        }
    }
    if let Some(font) = system.find(Coverage::complete) {
        return Some(Chosen { font: font.clone(), origin: FontOrigin::System, partners: Vec::new() });
    }
    if let Some(font) = frontend.filter(|font| font.coverage.kana) {
        return Some(Chosen { font: font.clone(), origin: FontOrigin::Frontend, partners: Vec::new() });
    }
    if let Some(font) = system.find(|coverage| coverage.kana).cloned() {
        if let Ok(partners) = partners_for(font.coverage, frontend, system) {
            return Some(Chosen { font, origin: FontOrigin::System, partners });
        }
    }
    let font = system.find(|coverage| coverage.latin)?.clone();
    Some(Chosen { font, origin: FontOrigin::System, partners: Vec::new() })
}

/// the fonts named to draw with, in the order they are tried: the
/// ZAKURO_FONT variable's, the frontend setting's, then those placed by hand.
fn named_fonts(variable: Option<std::ffi::OsString>, setting: Option<std::path::PathBuf>) -> Vec<(std::path::PathBuf, FontOrigin)> {
    variable
        .filter(|value| !value.is_empty())
        .map(|value| (value.into(), FontOrigin::Variable))
        .into_iter()
        .chain(setting.map(|path| (path, FontOrigin::Setting)))
        .chain(USER_FONT_PATHS.iter().map(|path| (std::path::PathBuf::from(*path), FontOrigin::PlacedByHand)))
        .collect()
}

/// the font the stand-in draws with, the fonts it falls back on for
/// characters it lacks, and how it came to be chosen.
struct HostFont {
    path: std::path::PathBuf,
    data: Vec<u8>,
    fallbacks: Vec<(Vec<u8>, Option<char>)>,
    /// what it borrows from which font, said for the log.
    borrowed: String,
    active: ActiveFont,
}

/// a file's name, for saying which fonts are drawn with.
fn file_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// builds the ordered `(font_bytes, ttc_probe)` fallback chain: Japanese/Latin
/// partners and frontend font probed for Japanese (`'\u{3042}'`), followed by
/// an optional Simplified Chinese fallback (`'进'`) only when neither the
/// primary font nor any partner/frontend font already carries Simplified Chinese.
fn assemble_fallbacks(
    chosen_simplified: bool,
    chosen_origin: FontOrigin,
    partners: Vec<Checked>,
    frontend: Option<Checked>,
    load_cjk_fallback: impl FnOnce() -> Option<Vec<u8>>,
) -> Vec<(Vec<u8>, Option<char>)> {
    let has_simplified = chosen_simplified
        || partners.iter().any(|partner| partner.coverage.simplified)
        || (chosen_origin != FontOrigin::Frontend && frontend.as_ref().is_some_and(|font| font.coverage.simplified));
    let mut fallbacks: Vec<(Vec<u8>, Option<char>)> = partners
        .into_iter()
        .map(|partner| (partner.data, Some('\u{3042}')))
        .collect();
    if chosen_origin != FontOrigin::Frontend {
        if let Some(font) = frontend {
            fallbacks.push((font.data, Some('\u{3042}')));
        }
    }
    if !has_simplified {
        if let Some(cjk) = load_cjk_fallback() {
            fallbacks.push((cjk, Some('进')));
        }
    }
    fallbacks
}

/// the font for Japanese and Latin letters the stand-in draws with (see
/// choose_font), with the frontend's font and one for Simplified Chinese
/// behind it for characters it lacks.
fn host_font() -> Option<HostFont> {
    let frontend = FRONTEND_FONT
        .get()
        .and_then(|data| Some(Checked { path: "the frontend's system font".into(), data: data.clone(), coverage: coverage(data).ok()? }))
        .filter(|font| font.coverage.kana || font.coverage.latin);
    let requested = FONT_OVERRIDE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let named = named_fonts(std::env::var_os(FONT_VARIABLE), requested.clone());
    let load = |path: &std::path::Path| read_font(path);
    let mut system = SystemFonts::new(
        vec![Box::new(font_candidates) as FontStage, Box::new(fontconfig_candidates), Box::new(latin_candidates)],
        &load,
    );
    let chosen = choose_font(&named, frontend.as_ref(), &mut system)?;

    let borrowed: String = chosen
        .partners
        .iter()
        .map(|partner| {
            let what = if partner.coverage.latin && !chosen.font.coverage.latin { "Latin letters" } else { "Japanese" };
            format!(", {what} from {}", file_name(&partner.path))
        })
        .collect();
    let summary = format!("{}{borrowed}", file_name(&chosen.font.path));
    let fallbacks = assemble_fallbacks(
        chosen.font.coverage.simplified,
        chosen.origin,
        chosen.partners,
        frontend,
        || {
            FRONTEND_CJK_FONT
                .get()
                .filter(|d| usable_cjk_sc(d))
                .cloned()
                .or_else(|| {
                    cjk_fallback_candidates().into_iter().find_map(|path| {
                        let (data, cov) = read_font(&path).ok()?;
                        cov.simplified.then_some(data)
                    })
                })
        },
    );
    Some(HostFont {
        borrowed,
        active: ActiveFont { path: chosen.font.path.clone(), summary, origin: chosen.origin, requested },
        path: chosen.font.path,
        data: chosen.font.data,
        fallbacks,
    })
}

/// System font paths searched on Android for the Japanese/CJK-capable vector font.
#[cfg(any(target_os = "android", test))]
const ANDROID_FONT_CANDIDATES: &[&str] = &[
    "/system/fonts/NotoSansCJK-Medium.ttc",
    "/system/fonts/NotoSansCJK-Regular.ttc",
    "/system/fonts/NotoSansCJK-Bold.ttc",
    "/system/fonts/NotoSerifCJK-Regular.ttc",
    "/system/fonts/DroidSansFallback.ttf",
];

/// Latin fallback system fonts on Android when a stripped ROM omits `NotoSansCJK`.
#[cfg(target_os = "android")]
const ANDROID_LATIN_FALLBACKS: &[&str] = &[
    "/system/fonts/RobotoStatic-Regular.ttf",
    "/system/fonts/Roboto-Regular.ttf",
    "/system/fonts/SourceSansPro-Regular.ttf",
];

/// whether a font file (any face in a TTC) covers Simplified Chinese glyphs.
fn usable_cjk_sc(data: &[u8]) -> bool {
    open_font_for(data, Some('进')).is_some_and(|font| has_glyph_outline(&font, '进') && has_glyph_outline(&font, '场'))
}

/// where Windows keeps its system fonts (Japanese-capable first for full 3DS
/// shared-font coverage, falling back to always-installed Latin fonts so
/// English/EU Windows installs without Japanese supplemental fonts never drop
/// to the blocky bitmap fallback).
#[cfg(windows)]
fn font_candidates() -> Vec<std::path::PathBuf> {
    let folder = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    ["YuGothM.ttc", "meiryo.ttc", "msgothic.ttc", "segoeui.ttf", "arial.ttf"]
        .iter()
        .map(|name| folder.join(name))
        .collect()
}

/// where Windows keeps Simplified Chinese fallback fonts.
#[cfg(windows)]
fn cjk_fallback_candidates() -> Vec<std::path::PathBuf> {
    let folder = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    ["msyh.ttc", "simhei.ttf", "simsun.ttc"].iter().map(|name| folder.join(name)).collect()
}

/// Latin fonts every Windows install has, for a Japanese font without
/// Latin letters to borrow from.
#[cfg(windows)]
fn latin_candidates() -> Vec<std::path::PathBuf> {
    let folder = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    ["segoeui.ttf", "arial.ttf"].iter().map(|name| folder.join(name)).collect()
}

/// where macOS keeps its fonts for Japanese.
#[cfg(target_os = "macos")]
fn font_candidates() -> Vec<std::path::PathBuf> {
    ["/System/Library/Fonts/ヒラギノ角ゴシック W4.ttc", "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc"]
        .iter()
        .map(std::path::PathBuf::from)
        .collect()
}

/// where macOS keeps Simplified Chinese fallback fonts.
#[cfg(target_os = "macos")]
fn cjk_fallback_candidates() -> Vec<std::path::PathBuf> {
    [
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/System/Library/Fonts/Supplemental/Songti.ttc",
    ]
    .iter()
    .map(std::path::PathBuf::from)
    .collect()
}

/// Latin fonts macOS has, for a Japanese font without Latin letters to
/// borrow from.
#[cfg(target_os = "macos")]
fn latin_candidates() -> Vec<std::path::PathBuf> {
    ["/System/Library/Fonts/Helvetica.ttc", "/System/Library/Fonts/Supplemental/Arial.ttf", "/Library/Fonts/Arial.ttf"]
        .iter()
        .map(std::path::PathBuf::from)
        .collect()
}

/// where Android stores system fonts (AOSP `/system/fonts/`).
#[cfg(target_os = "android")]
fn font_candidates() -> Vec<std::path::PathBuf> {
    ANDROID_FONT_CANDIDATES
        .iter()
        .chain(ANDROID_LATIN_FALLBACKS.iter())
        .map(std::path::PathBuf::from)
        .collect()
}

/// where Android keeps Simplified Chinese fallback fonts.
#[cfg(target_os = "android")]
fn cjk_fallback_candidates() -> Vec<std::path::PathBuf> {
    ANDROID_FONT_CANDIDATES.iter().map(std::path::PathBuf::from).collect()
}

/// Android's Latin fonts, for a font for Japanese without Latin letters
/// (`DroidSansFallback.ttf`) to borrow from.
#[cfg(target_os = "android")]
fn latin_candidates() -> Vec<std::path::PathBuf> {
    ANDROID_LATIN_FALLBACKS.iter().map(std::path::PathBuf::from).collect()
}

/// only Linux asks fontconfig; elsewhere the places searched are all known.
#[cfg(any(windows, target_os = "macos", target_os = "android"))]
fn fontconfig_candidates() -> Vec<std::path::PathBuf> {
    Vec::new()
}

/// where Linux distributions put Noto's fonts for Japanese, the medium
/// weight nearest the console's. the font fontconfig picks comes after
/// (fontconfig_candidates).
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn font_candidates() -> Vec<std::path::PathBuf> {
    let folders = ["/usr/share/fonts/noto-cjk", "/usr/share/fonts/opentype/noto", "/usr/share/fonts/google-noto-cjk", "/usr/share/fonts/noto"];
    ["NotoSansCJK-Medium.ttc", "NotoSansCJK-Regular.ttc", "NotoSansCJK-Bold.ttc"]
        .iter()
        .flat_map(|name| folders.iter().map(move |folder| std::path::Path::new(folder).join(name)))
        .collect()
}

/// the font file fontconfig picks for a pattern, which it names even when
/// the system has no font for the language asked for.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "horizon")))]
fn fontconfig_match(pattern: &str) -> Option<std::path::PathBuf> {
    let output = std::process::Command::new("fc-match").args(["--format=%{file}", pattern]).output().ok()?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !path.is_empty()).then(|| path.into())
}

/// the font fontconfig picks for Japanese, asked for only when the places
/// Noto's fonts go have none that will do.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "horizon")))]
fn fontconfig_candidates() -> Vec<std::path::PathBuf> {
    fontconfig_match(":lang=ja").into_iter().collect()
}

/// fonts with Latin letters, for a font for Japanese without them
/// (Batocera's DroidSansFallback) to borrow from: the one fontconfig picks,
/// then where distributions put DejaVu, Liberation and Noto Sans.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "horizon")))]
fn latin_candidates() -> Vec<std::path::PathBuf> {
    fontconfig_match("sans-serif:lang=en")
        .into_iter()
        .chain(
            [
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
                "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            ]
            .iter()
            .map(std::path::PathBuf::from),
        )
        .collect()
}

/// where Linux distributions keep Simplified Chinese fallback fonts.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "horizon")))]
fn cjk_fallback_candidates() -> Vec<std::path::PathBuf> {
    fontconfig_match(":lang=zh-cn").into_iter().collect()
}

/// the Switch has no fontconfig, nor fonts of its own in files; the
/// frontend hands its system font over (set_frontend_font).
#[cfg(target_os = "horizon")]
fn fontconfig_candidates() -> Vec<std::path::PathBuf> {
    Vec::new()
}

#[cfg(target_os = "horizon")]
fn latin_candidates() -> Vec<std::path::PathBuf> {
    Vec::new()
}

/// Nintendo Switch supplies its Simplified Chinese system font via `set_frontend_cjk_font`.
#[cfg(target_os = "horizon")]
fn cjk_fallback_candidates() -> Vec<std::path::PathBuf> {
    Vec::new()
}

/// moves a font block's internal pointers to the address the guest has just
/// mapped it at, from wherever it was laid out for before, a dump's console
/// or an earlier mapping.
pub fn relocate(memory: &mut crate::memory::Memory, block: u32, paddr: u32) {
    use zakuro_cpu::Bus;

    let header = block + FONT_OFFSET;
    let mut magic = [0u8; 4];
    memory.read_bytes(header, &mut magic);
    if &magic != b"CFNU" && &magic != b"CFNT" {
        return;
    }

    let header_size = memory.read16(header + 6) as u32;
    let sections = memory.read32(header + 16);
    let (mut finf, mut tglp) = (None, None);
    let mut at = header + header_size;
    for _ in 0..sections.min(16) {
        let mut magic = [0u8; 4];
        memory.read_bytes(at, &mut magic);
        let size = memory.read32(at + 4);
        match &magic {
            b"FINF" => finf = finf.or(Some(at)),
            b"TGLP" => tglp = tglp.or(Some(at)),
            _ => {}
        }
        if size == 0 || (finf.is_some() && tglp.is_some()) {
            break;
        }
        at += size;
    }
    let (Some(finf), Some(tglp)) = (finf, tglp) else { return };

    // FINF's pointer to TGLP tells where the block was laid out for
    let laid_out = memory.read32(finf + 16).wrapping_sub(tglp - block + SECTION_BODY);
    let delta = block.wrapping_sub(laid_out);
    if delta == 0 {
        return;
    }
    // the block is mapped read-only, so the edits go to the physical pages
    // behind it rather than through the guest's view of them.
    let moved = |memory: &mut crate::memory::Memory, at: u32| -> u32 {
        let pointer = memory.read32(at);
        let moved = pointer.wrapping_add(delta);
        memory.write_physical(paddr + (at - block), &moved.to_le_bytes());
        moved
    };
    // FINF's three, the sheet's, then the widths and maps chained on, each
    // pointing at the body of the next past its magic and size
    for field in [16, 20, 24] {
        moved(memory, finf + field);
    }
    moved(memory, tglp + 28);
    for (first, link) in [(finf + 20, 4), (finf + 24, 8)] {
        let mut body = memory.read32(first);
        for _ in 0..256 {
            if memory.read32(body + link) == 0 {
                break;
            }
            body = moved(memory, body + link);
        }
    }

    log::debug!("relocated the shared font for its mapping at 0x{block:08X}");
}

/// Snapshot of original PUA prompt glyph pixels & `CWDH` widths captured before
/// the first live dynamic-prompt patch, so switching back to `Original3ds` on a
/// dumped console `shared_font.bin` restores its exact bytes bit-for-bit.
#[derive(Default)]
pub struct OriginalPromptBackup {
    /// Whether the mapped font is Zakuro's generated stand-in (false = user dump).
    pub generated_standin: bool,
    /// `codepoint -> (cell_w, cell_h, alpha_a4_pixels, cwdh_3bytes)`
    entries: std::collections::HashMap<u16, (u8, u8, Box<[u8]>, Option<[u8; 3]>)>,
}

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let slice = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let slice = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_cell_a4(
    sheet: &[u8],
    sheet_w: u16,
    cell_w: u8,
    cell_h: u8,
    columns: u16,
    cell: u16,
) -> Box<[u8]> {
    let stride_x = cell_w as u16 + 1;
    let stride_y = cell_h as u16 + 1;
    let cell_x = (cell % columns) * stride_x + 1;
    let cell_y = (cell / columns) * stride_y + 1;
    let mut alpha = vec![0u8; cell_w as usize * cell_h as usize].into_boxed_slice();
    for row in 0..cell_h as usize {
        for col in 0..cell_w as usize {
            let texel = morton_index(
                (cell_x + col as u16) as u32,
                (cell_y + row as u16) as u32,
                sheet_w as u32,
            );
            let byte_idx = texel as usize / 2;
            if let Some(&byte) = sheet.get(byte_idx) {
                let nibble = if texel.is_multiple_of(2) { byte & 0xF } else { byte >> 4 };
                alpha[row * cell_w as usize + col] = nibble;
            }
        }
    }
    alpha
}

fn write_cell_a4(
    sheet: &mut [u8],
    sheet_w: u16,
    cell_w: u8,
    cell_h: u8,
    columns: u16,
    cell: u16,
    alpha: &[u8],
) {
    let stride_x = cell_w as u16 + 1;
    let stride_y = cell_h as u16 + 1;
    let cell_x = (cell % columns) * stride_x + 1;
    let cell_y = (cell / columns) * stride_y + 1;
    for row in 0..cell_h as usize {
        for col in 0..cell_w as usize {
            let texel = morton_index(
                (cell_x + col as u16) as u32,
                (cell_y + row as u16) as u32,
                sheet_w as u32,
            );
            let byte_idx = texel as usize / 2;
            if let Some(byte) = sheet.get_mut(byte_idx) {
                let val = alpha.get(row * cell_w as usize + col).copied().unwrap_or(0) & 0xF;
                if texel.is_multiple_of(2) {
                    *byte = (*byte & 0xF0) | val;
                } else {
                    *byte = (*byte & 0x0F) | (val << 4);
                }
            }
        }
    }
}

/// Patches Nintendo 3DS PUA button prompt glyphs in-place inside a raw BCFNT
/// shared-font block (either generated stand-in or a real console `shared_font.bin`
/// dump), and registers updated 4× HD vector replacement sheets on desktop/Android.
///
/// Returns the list of modified `(byte_offset, byte_len)` ranges inside `block`
/// so callers can write back only the touched regions (or empty if the block is
/// not a valid A4 BCFNT).
#[cfg(not(target_os = "horizon"))]
pub fn patch_bcfnt_bytes(
    block: &mut [u8],
    prompts: &PromptGlyphSet,
    backup: &mut Option<OriginalPromptBackup>,
    generated_standin: bool,
) -> Vec<(usize, usize)> {
    let header = FONT_OFFSET as usize;
    let Some(magic) = block.get(header..header + 4) else {
        return Vec::new();
    };
    if magic != b"CFNU" && magic != b"CFNT" {
        return Vec::new();
    }
    let Some(header_size) = read_u16_le(block, header + 6).map(usize::from) else {
        return Vec::new();
    };
    let Some(sections) = read_u32_le(block, header + 16) else {
        return Vec::new();
    };
    let (mut finf, mut tglp) = (None, None);
    let mut at = header + header_size;
    for _ in 0..sections.min(16) {
        let Some(sec_magic) = block.get(at..at + 4) else { break };
        let Some(sec_size) = read_u32_le(block, at + 4).map(|v| v as usize) else { break };
        match sec_magic {
            b"FINF" => finf = finf.or(Some(at)),
            b"TGLP" => tglp = tglp.or(Some(at)),
            _ => {}
        }
        if sec_size == 0 || (finf.is_some() && tglp.is_some()) {
            break;
        }
        at = at.saturating_add(sec_size);
    }
    let (Some(finf), Some(tglp)) = (finf, tglp) else {
        return Vec::new();
    };

    let Some(finf_tglp_ptr) = read_u32_le(block, finf + 16) else { return Vec::new() };
    let Some(finf_cwdh_ptr) = read_u32_le(block, finf + 20) else { return Vec::new() };
    let Some(finf_cmap_ptr) = read_u32_le(block, finf + 24) else { return Vec::new() };

    let laid_out = finf_tglp_ptr.wrapping_sub(tglp as u32 + SECTION_BODY);
    let to_off = |ptr: u32| -> Option<usize> {
        if ptr == 0 {
            return None;
        }
        let off = ptr.wrapping_sub(laid_out) as usize;
        (off < block.len()).then_some(off)
    };

    let cell_w = *block.get(tglp + 8).unwrap_or(&0);
    let cell_h = *block.get(tglp + 9).unwrap_or(&0);
    let Some(sheet_size) = read_u32_le(block, tglp + 12).map(|v| v as usize) else { return Vec::new() };
    let Some(sheet_count) = read_u16_le(block, tglp + 16) else { return Vec::new() };
    let Some(sheet_format) = read_u16_le(block, tglp + 18) else { return Vec::new() };
    let Some(columns) = read_u16_le(block, tglp + 20) else { return Vec::new() };
    let Some(rows) = read_u16_le(block, tglp + 22) else { return Vec::new() };
    let Some(sheet_w) = read_u16_le(block, tglp + 24) else { return Vec::new() };
    let Some(sheet_h) = read_u16_le(block, tglp + 26) else { return Vec::new() };
    let Some(sheet_ptr) = read_u32_le(block, tglp + 28) else { return Vec::new() };
    let Some(sheet_base) = to_off(sheet_ptr) else { return Vec::new() };

    if sheet_format != SHEET_FORMAT_A4 || cell_w == 0 || cell_h == 0 || columns == 0 || rows == 0 {
        return Vec::new();
    }
    let per_sheet = columns as u32 * rows as u32;
    if per_sheet == 0 || sheet_base + sheet_size * sheet_count as usize > block.len() {
        return Vec::new();
    }

    // Walk CMAP chain to build `glyph_index -> code` (for HD sheet regeneration) and
    // locate all present prompt PUA codepoints.
    let mut prompt_targets: Vec<(u16, u16)> = Vec::new();
    let mut glyph_to_code: std::collections::HashMap<u16, u16> = std::collections::HashMap::new();
    let mut cmap_ptr = finf_cmap_ptr;
    for _ in 0..256 {
        let Some(body) = to_off(cmap_ptr) else { break };
        let Some(begin) = read_u16_le(block, body) else { break };
        let Some(end) = read_u16_le(block, body + 2) else { break };
        let Some(method) = read_u16_le(block, body + 4) else { break };
        let next = read_u32_le(block, body + 8).unwrap_or(0);
        match method {
            0 => {
                if let Some(first) = read_u16_le(block, body + 12) {
                    for code in begin..=end {
                        let glyph = first.wrapping_add(code - begin);
                        glyph_to_code.entry(glyph).or_insert(code);
                        if PromptGlyphSet::is_prompt_code(code) {
                            prompt_targets.push((code, glyph));
                        }
                    }
                }
            }
            1 => {
                let count = (end.saturating_sub(begin)) as usize + 1;
                for i in 0..count {
                    let Some(glyph) = read_u16_le(block, body + 12 + i * 2) else { break };
                    if glyph != 0xFFFF {
                        let code = begin + i as u16;
                        glyph_to_code.entry(glyph).or_insert(code);
                        if PromptGlyphSet::is_prompt_code(code) {
                            prompt_targets.push((code, glyph));
                        }
                    }
                }
            }
            2 => {
                if let Some(count) = read_u16_le(block, body + 12) {
                    for n in 0..count as usize {
                        let Some(code) = read_u16_le(block, body + 14 + n * 4) else { break };
                        let Some(glyph) = read_u16_le(block, body + 16 + n * 4) else { break };
                        if glyph != 0xFFFF {
                            glyph_to_code.entry(glyph).or_insert(code);
                            if PromptGlyphSet::is_prompt_code(code) {
                                prompt_targets.push((code, glyph));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        if next == 0 {
            break;
        }
        cmap_ptr = next;
    }
    if prompt_targets.is_empty() {
        return Vec::new();
    }

    // Locate CWDH section ranges `(start_glyph, end_glyph, entries_offset)` so we
    // can inspect/update each glyph's `(left, width, advance)` cleanly.
    let mut cwdh_sections: Vec<(u16, u16, usize)> = Vec::new();
    let mut cwdh_ptr = finf_cwdh_ptr;
    for _ in 0..256 {
        let Some(body) = to_off(cwdh_ptr) else { break };
        let Some(start_idx) = read_u16_le(block, body) else { break };
        let Some(end_idx) = read_u16_le(block, body + 2) else { break };
        let next = read_u32_le(block, body + 4).unwrap_or(0);
        cwdh_sections.push((start_idx, end_idx, body + 8));
        if next == 0 {
            break;
        }
        cwdh_ptr = next;
    }
    let block_len = block.len();
    let cwdh_offset_of = |glyph: u16| -> Option<usize> {
        for &(s, e, base_off) in &cwdh_sections {
            if glyph >= s && glyph <= e {
                let off = base_off + (glyph - s) as usize * 3;
                if off + 3 <= block_len {
                    return Some(off);
                }
            }
        }
        None
    };

    let is_standin = generated_standin
        && sheet_w == SHEET_WIDTH
        && sheet_h == SHEET_HEIGHT
        && cell_w == CELL_WIDTH
        && cell_h == CELL_HEIGHT;

    // Capture original pixels + widths once before first modification.
    let backup_ref = backup.get_or_insert_with(|| OriginalPromptBackup {
        generated_standin: is_standin,
        entries: std::collections::HashMap::new(),
    });
    for &(code, glyph) in &prompt_targets {
        if backup_ref.entries.contains_key(&code) {
            continue;
        }
        let sheet_idx = glyph as u32 / per_sheet;
        let cell = (glyph as u32 % per_sheet) as u16;
        if sheet_idx >= sheet_count as u32 {
            continue;
        }
        let s_off = sheet_base + sheet_idx as usize * sheet_size;
        let orig_alpha = read_cell_a4(&block[s_off..s_off + sheet_size], sheet_w, cell_w, cell_h, columns, cell);
        let orig_cwdh = cwdh_offset_of(glyph).map(|o| [block[o], block[o + 1], block[o + 2]]);
        backup_ref.entries.insert(code, (cell_w, cell_h, orig_alpha, orig_cwdh));
    }

    let mut dirty_ranges: Vec<(usize, usize)> = Vec::new();
    let mut touched_sheets: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();

    for &(code, glyph) in &prompt_targets {
        let sheet_idx = glyph as u32 / per_sheet;
        let cell = (glyph as u32 % per_sheet) as u16;
        if sheet_idx >= sheet_count as u32 {
            continue;
        }
        let s_off = sheet_base + sheet_idx as usize * sheet_size;
        let restore_dump = prompts.device == PromptDevice::Original3ds && !backup_ref.generated_standin;
        if restore_dump {
            if let Some(&(bw, bh, ref orig_alpha, orig_cwdh)) = backup_ref.entries.get(&code) {
                if bw == cell_w && bh == cell_h {
                    write_cell_a4(&mut block[s_off..s_off + sheet_size], sheet_w, cell_w, cell_h, columns, cell, orig_alpha);
                    touched_sheets.insert(sheet_idx);
                    if let (Some(off), Some(bytes)) = (cwdh_offset_of(glyph), orig_cwdh) {
                        block[off..off + 3].copy_from_slice(&bytes);
                        dirty_ranges.push((off, 3));
                    }
                }
            }
            continue;
        }
        let Some(pg) = prompts.glyph_for_code(code) else {
            continue;
        };
        let alpha = super::prompt_glyphs::render_prompt_glyph_a4(pg, cell_w as usize, cell_h as usize);
        write_cell_a4(&mut block[s_off..s_off + sheet_size], sheet_w, cell_w, cell_h, columns, cell, &alpha);
        touched_sheets.insert(sheet_idx);
        if let Some(off) = cwdh_offset_of(glyph) {
            let (left, drawn, adv) = super::prompt_glyphs::prompt_glyph_metrics(cell_w);
            block[off] = left as u8;
            block[off + 1] = drawn;
            block[off + 2] = adv;
            dirty_ranges.push((off, 3));
        }
    }

    let mut scratch_rows = Vec::new();
    for &sheet_idx in &touched_sheets {
        let s_off = sheet_base + sheet_idx as usize * sheet_size;
        dirty_ranges.push((s_off, sheet_size));

        // Update the 4× HD native-vector sheet replacement for stand-in 256×256 A4 sheets
        // so 3×/4×/4K internal resolution gets razor-sharp 96×96 prompt glyphs immediately!
        if sheet_w == SHEET_WIDTH
            && sheet_h == SHEET_HEIGHT
            && cell_w == CELL_WIDTH
            && cell_h == CELL_HEIGHT
        {
            if let Some(hd_font) = host_face().and_then(|f| f.hd_font.as_ref()) {
                let sheet_slice = &block[s_off..s_off + sheet_size];
                if let Some(sheet_hash) = zakuro_gpu::pack::hash(
                    zakuro_gpu::pack::Hashing::Bytes,
                    sheet_slice,
                    zakuro_gpu::texture::TextureFormat::A4,
                    SHEET_WIDTH as u32,
                    SHEET_HEIGHT as u32,
                    &mut scratch_rows,
                ) {
                    let first_glyph = sheet_idx * per_sheet;
                    let mut entries: Vec<(u16, u16, i8)> = Vec::with_capacity(per_sheet as usize);
                    for cell in 0..per_sheet {
                        let g = (first_glyph + cell) as u16;
                        if let Some(&code) = glyph_to_code.get(&g) {
                            let left = cwdh_offset_of(g).map_or(0, |o| block[o] as i8);
                            entries.push((cell as u16, code, left));
                        }
                    }
                    let font_src = std::sync::Arc::clone(hd_font);
                    let prompts_owned = prompts.clone();
                    zakuro_gpu::pack::register_builtin_dynamic(
                        sheet_idx,
                        sheet_hash,
                        std::sync::Arc::new(move || render_hd_sheet(&font_src, &entries, Some(&prompts_owned))),
                    );
                }
            }
        }
    }

    dirty_ranges
}

/// Live-patches Nintendo 3DS PUA button prompt glyphs inside the currently mapped
/// `SharedFont` physical memory block (`paddr`, `size`), so the GPU picks up the
/// updated 1× A4 and 4× HD vector glyphs on the very next frame with zero restart.
///
/// Zero-overhead no-op on Nintendo Switch (`horizon`).
pub fn patch_mapped_font(
    memory: &mut crate::memory::Memory,
    paddr: u32,
    size: u32,
    prompts: &PromptGlyphSet,
    backup: &mut Option<OriginalPromptBackup>,
    generated_standin: bool,
) -> bool {
    #[cfg(target_os = "horizon")]
    {
        let _ = (memory, paddr, size, prompts, backup, generated_standin);
        false
    }
    #[cfg(not(target_os = "horizon"))]
    {
        let len = (size as usize).min(BLOCK_LIMIT as usize + 0x1000);
        if len <= FONT_OFFSET as usize + 0x20 {
            return false;
        }
        let mut block = vec![0u8; len];
        memory.read_physical(paddr, &mut block);
        let dirty = patch_bcfnt_bytes(&mut block, prompts, backup, generated_standin);
        if dirty.is_empty() {
            return false;
        }
        for (off, range_len) in dirty {
            memory.write_physical(paddr + off as u32, &block[off..off + range_len]);
        }
        true
    }
}

/// index of a texel in a PICA-tiled image, 8x8 tiles in raster order, and a
/// Z-order curve inside each tile.
fn morton_index(x: u32, y: u32, width: u32) -> u32 {
    let (tile_x, tile_y) = (x / 8, y / 8);
    let (px, py) = (x % 8, y % 8);
    let mut inside = 0;
    for bit in 0..3 {
        inside |= ((px >> bit) & 1) << (2 * bit);
        inside |= ((py >> bit) & 1) << (2 * bit + 1);
    }
    (tile_y * (width / 8) + tile_x) * 64 + inside
}

fn write_magic(out: &mut [u8], at: u32, magic: &[u8; 4]) {
    out[at as usize..at as usize + 4].copy_from_slice(magic);
}

fn put32(out: &mut [u8], at: u32, value: u32) {
    out[at as usize..at as usize + 4].copy_from_slice(&value.to_le_bytes());
}

fn put16(out: &mut [u8], at: u32, value: u16) {
    out[at as usize..at as usize + 2].copy_from_slice(&value.to_le_bytes());
}

fn align_up(value: u32, align: u32) -> u32 {
    value.div_ceil(align) * align
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read16(data: &[u8], at: u32) -> u16 {
        u16::from_le_bytes(data[at as usize..at as usize + 2].try_into().unwrap())
    }

    fn read32(data: &[u8], at: u32) -> u32 {
        u32::from_le_bytes(data[at as usize..at as usize + 4].try_into().unwrap())
    }

    const BASE: u32 = 0x1800_0000;
    const FINF: u32 = FONT_OFFSET + 0x14;

    /// the glyph a character has, the way a title's font library finds it:
    /// down the maps from FINF's first, a direct one counting from its
    /// first glyph, a scanned one searched.
    fn glyph_of(font: &[u8], code: u16) -> Option<u16> {
        let mut body = read32(font, FINF + 24);
        while body != 0 {
            let at = body - BASE - SECTION_BODY;
            let (begin, end, method) = (read16(font, at + 8), read16(font, at + 10), read16(font, at + 12));
            if (begin..=end).contains(&code) {
                match method {
                    0 => return Some(read16(font, at + 20) + (code - begin)),
                    2 => {
                        let count = read16(font, at + 20) as u32;
                        let pairs: Vec<(u16, u16)> = (0..count).map(|n| (read16(font, at + 22 + n * 4), read16(font, at + 24 + n * 4))).collect();
                        if let Ok(found) = pairs.binary_search_by_key(&code, |pair| pair.0) {
                            return Some(pairs[found].1);
                        }
                    }
                    _ => panic!("map method {method}"),
                }
            }
            body = read32(font, at + 16);
        }
        None
    }

    /// the 4-bit alpha of a pixel of a glyph's cell.
    fn pixel(font: &[u8], glyph: u16, x: u16, y: u16) -> u8 {
        let tglp = read32(font, FINF + 16) - BASE - SECTION_BODY;
        let sheet_size = read32(font, tglp + 12);
        let sheet_at = read32(font, tglp + 28) - BASE;
        let per_sheet = (COLUMNS * ROWS) as u32;
        let (sheet, cell) = (glyph as u32 / per_sheet, glyph % per_sheet as u16);
        let texel = morton_index(((cell % COLUMNS) * CELL_STRIDE_X + 1 + x) as u32, ((cell / COLUMNS) * CELL_STRIDE_Y + 1 + y) as u32, SHEET_WIDTH as u32);
        let byte = font[(sheet_at + sheet * sheet_size + texel / 2) as usize];
        if texel.is_multiple_of(2) { byte & 0xF } else { byte >> 4 }
    }

    /// a face of the given characters, each with one pixel lit where its
    /// character says, and its code for a width.
    fn face_of(codes: &[u16]) -> Face {
        let glyphs = codes
            .iter()
            .map(|&code| {
                let mut alpha = vec![0u8; CELL_WIDTH as usize * CELL_HEIGHT as usize].into_boxed_slice();
                alpha[(code as usize % CELL_HEIGHT as usize) * CELL_WIDTH as usize + code as usize % CELL_WIDTH as usize] = 9;
                Glyph { code, alpha, left: -1, width: 20, advance: (code % 23) as u8 }
            })
            .collect();
        Face {
            glyphs,
            baseline: 20,
            advance: 22,
            #[cfg(not(target_os = "horizon"))]
            hd_font: None,
        }
    }

    /// walks the block the way a title's font loader does, check the status,
    /// find the header, then follow each section offset and confirm it lands
    /// on that section's magic.
    #[test]
    fn the_block_parses_as_a_font() {
        let font = write(BASE, &bitmap_face());

        assert_eq!(read32(&font, 0), 2, "the status word should say loaded");
        assert_eq!(&font[0x80..0x84], b"CFNU");
        assert_eq!(read32(&font, FONT_OFFSET + 16), 4, "four sections");
        assert_eq!(
            read32(&font, FONT_OFFSET + 12) as usize,
            font.len() - FONT_OFFSET as usize,
            "the recorded size should match the block"
        );

        // FINF follows the header, and its three offsets are absolute.
        assert_eq!(&font[FINF as usize..FINF as usize + 4], b"FINF");
        for (offset_at, magic) in [(16, b"TGLP"), (20, b"CWDH"), (24, b"CMAP")] {
            let pointer = read32(&font, FINF + offset_at);
            // the offset points past the magic and size, so step back.
            let at = (pointer - BASE - SECTION_BODY) as usize;
            assert_eq!(
                &font[at..at + 4],
                magic,
                "offset at +{offset_at} should reach {}",
                std::str::from_utf8(magic).unwrap()
            );
        }
        assert_eq!(glyph_of(&font, u16::from(b'A')), Some(0x41 - 0x20));
        assert_eq!(glyph_of(&font, 0x3042), None);
    }

    /// the sheets are where the GPU can be pointed at, an address it takes
    /// in 8-byte steps. one 4 bytes off had it read every glyph shifted.
    #[test]
    fn the_glyph_sheets_are_aligned() {
        let font = write(BASE, &face_of(&(0x20..0x400).collect::<Vec<u16>>()));
        let tglp = read32(&font, FINF + 16) - BASE - SECTION_BODY;
        assert_eq!(read32(&font, tglp + 28) % SHEET_ALIGN, 0);
        assert_eq!(read32(&font, tglp + 12) % SHEET_ALIGN, 0, "and each sheet after the first");
    }

    /// the sheets have to be entirely inside the block, or a title reading a
    /// glyph walks off the end of the mapping.
    #[test]
    fn the_glyph_sheets_are_within_the_block() {
        for face in [bitmap_face(), face_of(&(0x20..0x1000).collect::<Vec<u16>>())] {
            let font = write(BASE, &face);
            let tglp = read32(&font, FINF + 16) - BASE - SECTION_BODY;
            let sheets = read16(&font, tglp + 16) as u32;
            let end = read32(&font, tglp + 28) - BASE + sheets * read32(&font, tglp + 12);
            assert!(end <= read32(&font, FINF + 20) - BASE - SECTION_BODY, "the sheets run into the widths");
            assert!(sheets as usize * (COLUMNS * ROWS) as usize >= face.glyphs.len());
        }
    }

    /// every character finds its own glyph, in runs of characters in a row
    /// and scattered ones alike, the glyph's pixel and widths where it put
    /// them, and a character the font lacks finds none.
    #[test]
    fn every_character_finds_its_glyph() {
        let mut codes: Vec<u16> = (0x20..=0x7E).collect();
        codes.extend([0xA9, 0xE9, 0x2026]);
        codes.extend(0x3041..=0x3096);
        codes.extend([0x4E00, 0x4E03, 0x4E07, 0x4E09, 0x4E0A, 0x6F22, 0x9F8D, 0xFF1F]);
        let face = face_of(&codes);
        let font = write(BASE, &face);
        assert!(read32(&font, FONT_OFFSET + 16) > 4, "runs and a list of the rest");
        let cwdh = read32(&font, FINF + 20) - BASE - SECTION_BODY + 0x10;
        for (index, &code) in codes.iter().enumerate() {
            assert_eq!(glyph_of(&font, code), Some(index as u16), "character {code:04X}");
            let (x, y) = (code % CELL_WIDTH as u16, code % CELL_HEIGHT as u16);
            assert_eq!(pixel(&font, index as u16, x, y), 9, "character {code:04X}'s pixel");
            let widths = &font[(cwdh + index as u32 * 3) as usize..][..3];
            assert_eq!(widths, [0xFF, 20, (code % 23) as u8], "character {code:04X}'s widths");
        }
        for missing in [0x1F, 0x7F, 0x3040, 0x4E01, 0xFFFF] {
            assert_eq!(glyph_of(&font, missing), None, "character {missing:04X}");
        }
    }

    /// with a host system font, Latin always has glyphs with something drawn,
    /// kana/kanji draw when a Japanese-capable host font is installed, and the
    /// block stays as small as the console's.
    #[test]
    fn the_host_font_draws_japanese() {
        let Some(face) = host_face() else {
            eprintln!("no host system font on this host");
            return;
        };
        let font = write(BASE, face);
        assert!(font.len() as u32 <= BLOCK_LIMIT, "0x{:X} bytes", font.len());
        let chars: &[char] = if glyph_of(&font, 'あ' as u16).is_some() {
            &['あ', 'ア', '漢', '字', 'A', 'z', 'é', '！', '・']
        } else {
            eprintln!("host font is Latin-only (no Japanese supplemental font installed)");
            &['A', 'z', 'é']
        };
        for &character in chars {
            let glyph = glyph_of(&font, character as u16).unwrap_or_else(|| panic!("no glyph for {character}"));
            let lit = (0..CELL_HEIGHT as u16).flat_map(|y| (0..CELL_WIDTH as u16).map(move |x| (x, y))).filter(|&(x, y)| pixel(&font, glyph, x, y) != 0).count();
            assert!(lit > 4, "{character} has {lit} pixels drawn");
        }
        assert!(glyph_of(&font, ' ' as u16).is_some());
    }

    /// Simplified Chinese characters from fan translations (issue #4) are included in
    /// the stand-in charset, rasterize cleanly on hosts with CJK coverage, and keep the
    /// complete shared font block within the 3DS mapping limit (`BLOCK_LIMIT`).
    #[test]
    fn simplified_chinese_characters_are_included_and_fit_block_limit() {
        let chars = characters();
        for ch in ['进', '场', '战', '魔', '王', '格', '龙', '龟', '斗', '地'] {
            assert!(chars.contains(&ch), "characters() missing Simplified Chinese glyph {ch}");
        }
        if let Some(face) = host_face() {
            let font = write(BASE, face);
            assert!(
                font.len() as u32 <= BLOCK_LIMIT,
                "shared font block 0x{:X} exceeds BLOCK_LIMIT 0x{:X}",
                font.len(),
                BLOCK_LIMIT
            );
            // On hosts with a Simplified Chinese font (e.g. NotoSansCJK / msyh / PingFang),
            // verify the exact issue #4 repro characters ('进', '场') have lit pixels.
            if glyph_of(&font, '进' as u16).is_some() {
                for ch in ['进', '场', '战', '龙'] {
                    let glyph = glyph_of(&font, ch as u16).unwrap_or_else(|| panic!("missing glyph for {ch}"));
                    let lit = (0..CELL_HEIGHT as u16)
                        .flat_map(|y| (0..CELL_WIDTH as u16).map(move |x| (x, y)))
                        .filter(|&(x, y)| pixel(&font, glyph, x, y) != 0)
                        .count();
                    assert!(lit > 4, "{ch} has only {lit} pixels drawn");
                }
            }
        }
    }

    /// Verifies stand-in font proportions match 3DS `cbf_std.bcfnt`, `glyph_horizontal_span`
    /// floors `min_x` and ceils `max_x` (never truncating the rightmost pixel column),
    /// and Latin/Latin-1/CJK glyphs have zero ascender/descender/width clipping while
    /// keeping the full block within `BLOCK_LIMIT`.
    #[test]
    fn host_font_metrics_match_3ds_proportions_without_glyph_clipping() {
        let ratio = EM / CELL_HEIGHT as f32;
        assert!(
            (0.68..=0.75).contains(&ratio),
            "EM / CELL_HEIGHT ({ratio:.3}) should match real 3DS cbf_std.bcfnt (~0.68..0.73)"
        );
        assert!(
            CELL_HEIGHT - HOST_BASELINE >= 5,
            "need >= 5 px below baseline for Latin descenders (got {})",
            CELL_HEIGHT - HOST_BASELINE
        );

        // Negative min_x floors instead of truncating toward zero; drawn rounds up via ceil - floor.
        assert_eq!(glyph_horizontal_span(-0.4, 12.1), (-1, 14));
        assert_eq!(glyph_horizontal_span(-1.2, 8.0), (-2, 10));
        assert_eq!(glyph_horizontal_span(0.2, 10.3), (0, 11));
        assert_eq!(glyph_horizontal_span(0.0, 30.0), (0, CELL_WIDTH));

        use ab_glyph::{point, Font, FontRef, PxScale};
        let Some(HostFont { data, .. }) = host_font() else {
            return;
        };
        let font_ref = FontRef::try_from_slice_and_index(&data, 0).unwrap();
        let per_unit = EM / font_ref.units_per_em().unwrap();
        let scale = PxScale::from(font_ref.height_unscaled() * per_unit);
        for ch in [
            'A', 'g', 'j', 'p', 'q', 'y', 'M', 'W', 'À', 'Å', 'É', 'ç', 'あ', 'ア', '漢', '字',
        ] {
            let id = font_ref.glyph_id(ch);
            if id.0 == 0 {
                continue;
            }
            let outline = font_ref
                .outline_glyph(id.with_scale_and_position(scale, point(0.0, HOST_BASELINE as f32)))
                .unwrap_or_else(|| panic!("expected outline for '{ch}'"));
            let b = outline.px_bounds();
            assert!(
                b.min.y.floor() >= 0.0,
                "glyph '{ch}' ascender clipped above cell: min.y={}",
                b.min.y
            );
            assert!(
                b.max.y.ceil() <= CELL_HEIGHT as f32,
                "glyph '{ch}' descender clipped below cell: max.y={} > {CELL_HEIGHT}",
                b.max.y
            );
            let span_w = b.max.x.ceil() - b.min.x.floor();
            assert!(
                span_w <= CELL_WIDTH as f32,
                "glyph '{ch}' width clipped past cell: width={span_w} > {CELL_WIDTH}"
            );
        }

        let face = host_face().expect("host_face available");
        let font = write(BASE, face);
        assert!(
            font.len() as u32 <= BLOCK_LIMIT,
            "shared font block 0x{:X} exceeds BLOCK_LIMIT 0x{:X}",
            font.len(),
            BLOCK_LIMIT
        );
        // Confirm Latin descenders actually draw pixels below HOST_BASELINE.
        for ch in ['g', 'j', 'p', 'q', 'y'] {
            let glyph = glyph_of(&font, ch as u16).unwrap_or_else(|| panic!("missing '{ch}'"));
            let descender_lit = (HOST_BASELINE as u16..CELL_HEIGHT as u16)
                .flat_map(|y| (0..CELL_WIDTH as u16).map(move |x| (x, y)))
                .filter(|&(x, y)| pixel(&font, glyph, x, y) != 0)
                .count();
            assert!(
                descender_lit >= 4,
                "descender '{ch}' should have >= 4 lit pixels below baseline {HOST_BASELINE}, got {descender_lit}"
            );
        }

        // Verify 4× HD vector font sheet generation produces crisp 1024×1024 RGBA8 glyphs.
        #[cfg(not(target_os = "horizon"))]
        {
            let hd_src = face.hd_font.as_ref().expect("host_face retains vector font source");
            let per_sheet = (COLUMNS * ROWS) as usize;
            let first_sheet_entries: Vec<(u16, u16, i8)> = face.glyphs[..per_sheet.min(face.glyphs.len())]
                .iter()
                .enumerate()
                .map(|(cell, g)| (cell as u16, g.code, g.left))
                .collect();
            let (hd_w, hd_h, hd_rgba) = render_hd_sheet(hd_src, &first_sheet_entries, Some(&PromptGlyphSet::original_3ds())).expect("HD sheet renders");
            assert_eq!((hd_w, hd_h), (1024, 1024));
            assert_eq!(hd_rgba.len(), 1024 * 1024 * 4);
            let lit_hd = hd_rgba.chunks_exact(4).filter(|p| p[3] >= 128).count();
            assert!(lit_hd > 5_000, "expected crisp 4× HD glyph pixels, got {lit_hd}");
            // All RGB channels must stay 0 (matching A4 alpha-only texture format).
            assert!(hd_rgba.chunks_exact(4).all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0));

            // Verify end-to-end built-in GPU texture replacement lookup matches the 1× A4 sheet bytes.
            let sheet_start = align_up(FONT_OFFSET + 0x14 + 0x20 + 0x20, SHEET_ALIGN) as usize;
            let sheet_len = (SHEET_WIDTH as usize * SHEET_HEIGHT as usize) / 2;
            let mut rows = Vec::new();
            let mat = zakuro_gpu::pack::find_builtin_for_test(
                &font[sheet_start..sheet_start + sheet_len],
                zakuro_gpu::texture::TextureFormat::A4,
                SHEET_WIDTH as u32,
                SHEET_HEIGHT as u32,
                &mut rows,
            )
            .expect("sheet 0 must resolve to built-in 4× HD replacement Material");
            let _ = mat.picture(4096);
            let mut got = None;
            for _ in 0..100 {
                if let Some(pic) = mat.picture(4096) {
                    got = Some(pic);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let pic = got.expect("4× HD font sheet should finish rasterizing asynchronously");
            assert_eq!((pic.width, pic.height), (1024, 1024));
            assert!(pic.levels.len() >= 10, "expected full mipmap chain down to 1x1");
        }
    }

    #[test]
    fn android_system_font_candidates_include_aosp_cjk() {
        assert!(ANDROID_FONT_CANDIDATES.contains(&"/system/fonts/NotoSansCJK-Regular.ttc"));
        assert!(ANDROID_FONT_CANDIDATES.contains(&"/system/fonts/NotoSerifCJK-Regular.ttc"));
    }

    #[test]
    fn dynamic_prompt_glyphs_render_for_all_devices_and_hot_swap_cleanly() {
        use super::super::prompt_glyphs::{
            render_prompt_glyph_a4, render_prompt_glyph_hd, PROMPT_CODEPOINTS,
        };

        let sets = [
            PromptGlyphSet::original_3ds(),
            PromptGlyphSet::keyboard_mouse_default(),
            PromptGlyphSet::xbox_default(),
            PromptGlyphSet::playstation_default(),
            PromptGlyphSet::nintendo_default(),
        ];

        // Every PUA codepoint across all 5 devices renders crisp non-empty pixels at 1x and 4x HD.
        for set in &sets {
            for &code in &PROMPT_CODEPOINTS {
                let pg = set.glyph_for_code(code).expect("every prompt codepoint maps to a glyph");
                let a4 = render_prompt_glyph_a4(pg, CELL_WIDTH as usize, CELL_HEIGHT as usize);
                let lit_1x = a4.iter().filter(|&&v| v >= 8).count();
                assert!(
                    lit_1x >= 20,
                    "{:?} code 0x{code:04X} ({pg:?}) has too few 1x lit pixels: {lit_1x}",
                    set.device
                );
                #[cfg(not(target_os = "horizon"))]
                {
                    let mut hd = vec![0u8; 96 * 96 * 4];
                    render_prompt_glyph_hd(pg, &mut hd, 96, 0, 0, 96, 96);
                    let lit_hd = hd.chunks_exact(4).filter(|p| p[3] >= 128).count();
                    assert!(
                        lit_hd >= 300,
                        "{:?} code 0x{code:04X} ({pg:?}) has too few 4x HD lit pixels: {lit_hd}",
                        set.device
                    );
                    assert!(
                        hd.chunks_exact(4).all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0),
                        "4x HD prompt glyph must stay alpha-only (RGB=0)"
                    );
                }
            }
        }

        // Verify distinct renders for A (U+E000) across KB+M, Xbox, PlayStation, Nintendo.
        let a_kbm = render_prompt_glyph_a4(PromptGlyphSet::keyboard_mouse_default().a, 24, 24);
        let a_xbox = render_prompt_glyph_a4(PromptGlyphSet::xbox_default().a, 24, 24);
        let a_ps = render_prompt_glyph_a4(PromptGlyphSet::playstation_default().a, 24, 24);
        let a_nin = render_prompt_glyph_a4(PromptGlyphSet::nintendo_default().a, 24, 24);
        assert_ne!(a_kbm, a_xbox);
        assert_ne!(a_xbox, a_ps);
        assert_ne!(a_ps, a_nin);
        assert_ne!(a_kbm, a_ps);

        // Live hot-swap on a real generated shared font block:
        // Original3ds -> KB+M -> PlayStation -> Xbox -> Nintendo -> Original3ds.
        #[cfg(not(target_os = "horizon"))]
        {
            let Some(face) = host_face() else {
                return;
            };
            let mut block = write(BASE, face);
            let a_glyph_idx = glyph_of(&block, b'A' as u16).expect("Latin A present");
            let pua_a_idx = glyph_of(&block, 0xE000).expect("PUA A (U+E000) present");
            let pua_l_idx = glyph_of(&block, 0xE004).expect("PUA L (U+E004) present");
            let pua_cpad_idx = glyph_of(&block, 0xE077).expect("PUA Circle Pad (U+E077) present");

            let snapshot_glyph = |font: &[u8], glyph_idx: u16| -> Vec<u8> {
                (0..CELL_HEIGHT as u16)
                    .flat_map(|y| (0..CELL_WIDTH as u16).map(move |x| pixel(font, glyph_idx, x, y)))
                    .collect()
            };
            let latin_a_before = snapshot_glyph(&block, a_glyph_idx);
            let pua_a_orig = snapshot_glyph(&block, pua_a_idx);

            let mut backup = None;

            // 1) KB+M
            let dirty = patch_bcfnt_bytes(&mut block, &PromptGlyphSet::keyboard_mouse_default(), &mut backup, true);
            assert!(!dirty.is_empty());
            let pua_a_kbm = snapshot_glyph(&block, pua_a_idx);
            let pua_l_kbm = snapshot_glyph(&block, pua_l_idx);
            let pua_cpad_kbm = snapshot_glyph(&block, pua_cpad_idx);
            assert_ne!(pua_a_kbm, pua_a_orig, "KB+M must update U+E000");

            // 2) PlayStation
            let dirty = patch_bcfnt_bytes(&mut block, &PromptGlyphSet::playstation_default(), &mut backup, true);
            assert!(!dirty.is_empty());
            let pua_a_ps = snapshot_glyph(&block, pua_a_idx);
            let pua_l_ps = snapshot_glyph(&block, pua_l_idx);
            assert_ne!(pua_a_ps, pua_a_kbm, "PlayStation must update U+E000");
            assert_ne!(pua_l_ps, pua_l_kbm, "PlayStation must update U+E004 (L1 vs LMB)");

            // 3) Xbox
            let dirty = patch_bcfnt_bytes(&mut block, &PromptGlyphSet::xbox_default(), &mut backup, true);
            assert!(!dirty.is_empty());
            let pua_a_xbox = snapshot_glyph(&block, pua_a_idx);
            let pua_cpad_xbox = snapshot_glyph(&block, pua_cpad_idx);
            assert_ne!(pua_a_xbox, pua_a_ps, "Xbox must update U+E000");
            assert_ne!(pua_cpad_xbox, pua_cpad_kbm, "Xbox LS must differ from KB+M WASD");

            // 4) Back to KB+M
            let dirty = patch_bcfnt_bytes(&mut block, &PromptGlyphSet::keyboard_mouse_default(), &mut backup, true);
            assert!(!dirty.is_empty());
            assert_eq!(snapshot_glyph(&block, pua_a_idx), pua_a_kbm);

            // Non-PUA Latin glyphs must never be altered by prompt hot-swaps!
            assert_eq!(snapshot_glyph(&block, a_glyph_idx), latin_a_before);

            // Verify 4x HD dynamic sheet is registered and rasterizes cleanly for the patched sheet!
            let tglp = read32(&block, FINF + 16) - BASE - SECTION_BODY;
            let sheet_size = read32(&block, tglp + 12) as usize;
            let sheet_at = (read32(&block, tglp + 28) - BASE) as usize;
            let per_sheet = (COLUMNS * ROWS) as u32;
            let pua_sheet = pua_a_idx as u32 / per_sheet;
            let sheet_bytes = &block[sheet_at + pua_sheet as usize * sheet_size..][..sheet_size];
            let mut rows = Vec::new();
            let mat = zakuro_gpu::pack::find_builtin_for_test(
                sheet_bytes,
                zakuro_gpu::texture::TextureFormat::A4,
                SHEET_WIDTH as u32,
                SHEET_HEIGHT as u32,
                &mut rows,
            )
            .expect("hot-swapped PUA sheet must resolve to dynamic 4x HD Material");
            let mut pic = None;
            for _ in 0..200 {
                if let Some(p) = mat.picture(4096) {
                    pic = Some(p);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let pic = pic.expect("4x HD dynamic prompt sheet should finish rasterizing");
            assert_eq!((pic.width, pic.height), (1024, 1024));

            // 5) Simulated real dumped shared_font.bin restores original bytes bit-for-bit on Original3ds!
            let mut dump_block = write(BASE, face);
            let dump_orig = dump_block.clone();
            let mut dump_backup = None;
            assert!(!patch_bcfnt_bytes(&mut dump_block, &PromptGlyphSet::playstation_default(), &mut dump_backup, false).is_empty());
            assert_ne!(dump_block, dump_orig);
            assert!(!patch_bcfnt_bytes(&mut dump_block, &PromptGlyphSet::original_3ds(), &mut dump_backup, false).is_empty());
            assert_eq!(dump_block, dump_orig, "switching back to Original3ds must restore dumped font bit-for-bit");
        }
    }

    /// coverage of a font in the tests below: what it has, by letter.
    fn has(kana: bool, latin: bool) -> Result<Coverage, Unread> {
        Ok(Coverage { kana, latin, simplified: false })
    }

    /// a loader over made-up files, each path's coverage or why it cannot
    /// be read, counting the reads; a font's data is its path.
    fn made_up(files: &[(&str, Result<Coverage, Unread>)]) -> (impl Fn(&std::path::Path) -> Result<(Vec<u8>, Coverage), Unread>, std::rc::Rc<std::cell::Cell<usize>>) {
        let files: std::collections::HashMap<std::path::PathBuf, Result<Coverage, Unread>> =
            files.iter().map(|(path, coverage)| (path.into(), coverage.clone())).collect();
        let reads = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = reads.clone();
        let load = move |path: &std::path::Path| {
            counted.set(counted.get() + 1);
            let coverage = files.get(path).cloned().unwrap_or(Err(Unread::Missing))?;
            Ok((path.to_string_lossy().into_owned().into_bytes(), coverage))
        };
        (load, reads)
    }

    fn paths(list: &[&str]) -> Vec<std::path::PathBuf> {
        list.iter().map(std::path::PathBuf::from).collect()
    }

    fn stages<'a>(list: &[&[&str]]) -> Vec<FontStage<'a>> {
        list.iter()
            .map(|stage| {
                let stage = paths(stage);
                Box::new(move || stage) as FontStage<'a>
            })
            .collect()
    }

    fn chosen_names(chosen: &Chosen) -> (String, FontOrigin, Vec<String>) {
        let name = |font: &Checked| font.path.display().to_string();
        (name(&chosen.font), chosen.origin, chosen.partners.iter().map(name).collect())
    }

    /// the ZAKURO_FONT variable comes before the setting, the setting
    /// before fonts placed by hand, and an empty variable names nothing.
    #[test]
    fn fonts_are_named_by_the_variable_then_the_setting() {
        let named = named_fonts(Some("/variable.ttf".into()), Some("/setting.ttf".into()));
        assert_eq!(named[0], ("/variable.ttf".into(), FontOrigin::Variable));
        assert_eq!(named[1], ("/setting.ttf".into(), FontOrigin::Setting));
        assert!(named[2..].iter().all(|(_, origin)| *origin == FontOrigin::PlacedByHand));
        let named = named_fonts(Some("".into()), Some("/setting.ttf".into()));
        assert_eq!(named[0], ("/setting.ttf".into(), FontOrigin::Setting));
        assert_eq!(named_fonts(None, None).len(), USER_FONT_PATHS.len());
    }

    /// a named font that will do is drawn with ahead of the system's, the
    /// variable's ahead of the setting's.
    #[test]
    fn a_named_font_comes_before_the_search() {
        let (load, _) = made_up(&[("/variable.ttf", has(true, true)), ("/setting.ttc", has(true, true)), ("/noto.ttc", has(true, true))]);
        let named = [("/variable.ttf".into(), FontOrigin::Variable), ("/setting.ttc".into(), FontOrigin::Setting)];
        let mut system = SystemFonts::new(stages(&[&["/noto.ttc"]]), &load);
        let chosen = choose_font(&named, None, &mut system).unwrap();
        assert_eq!(chosen_names(&chosen), ("/variable.ttf".into(), FontOrigin::Variable, vec![]));

        let mut system = SystemFonts::new(stages(&[&["/noto.ttc"]]), &load);
        let chosen = choose_font(&named[1..], None, &mut system).unwrap();
        assert_eq!(chosen_names(&chosen), ("/setting.ttc".into(), FontOrigin::Setting, vec![]));
    }

    /// a named font that is not there, is no font, or has neither kana nor
    /// letters leaves the choice to the search.
    #[test]
    fn a_named_font_that_will_not_do_falls_back_to_the_search() {
        let (load, _) = made_up(&[
            ("/broken.ttf", Err(Unread::Broken("is not a font file this build can read".into()))),
            ("/symbols.ttf", has(false, false)),
            ("/noto.ttc", has(true, true)),
        ]);
        for named in ["/broken.ttf", "/symbols.ttf", "/gone.ttf"] {
            let mut system = SystemFonts::new(stages(&[&["/noto.ttc"]]), &load);
            let chosen = choose_font(&[(named.into(), FontOrigin::Setting)], None, &mut system).unwrap();
            assert_eq!(chosen_names(&chosen), ("/noto.ttc".into(), FontOrigin::System, vec![]), "{named}");
        }
    }

    /// a font for Japanese without Latin letters, which fontconfig names on
    /// Batocera, is passed over for one with both, even one found later.
    #[test]
    fn a_font_without_latin_letters_is_passed_over() {
        let (load, _) = made_up(&[("/droid/DroidSansFallback.ttf", has(true, false)), ("/noto.ttc", has(true, true)), ("/dejavu.ttf", has(false, true))]);
        let mut system = SystemFonts::new(stages(&[&["/missing.ttc", "/droid/DroidSansFallback.ttf"], &["/noto.ttc"], &["/dejavu.ttf"]]), &load);
        let chosen = choose_font(&[], None, &mut system).unwrap();
        assert_eq!(chosen_names(&chosen), ("/noto.ttc".into(), FontOrigin::System, vec![]));
    }

    /// with no font that has both, the font for Japanese borrows its Latin
    /// letters from a Latin font, ahead of a Latin font alone.
    #[test]
    fn a_font_for_japanese_alone_borrows_latin_letters() {
        let (load, _) = made_up(&[("/droid.ttf", has(true, false)), ("/dejavu.ttf", has(false, true))]);
        let mut system = SystemFonts::new(stages(&[&["/droid.ttf"], &[], &["/dejavu.ttf"]]), &load);
        let chosen = choose_font(&[], None, &mut system).unwrap();
        assert_eq!(chosen_names(&chosen), ("/droid.ttf".into(), FontOrigin::System, vec!["/dejavu.ttf".into()]));

        // no Latin font at all: Japanese alone would draw no English, which
        // the bitmap font at least does.
        let mut system = SystemFonts::new(stages(&[&["/droid.ttf"]]), &load);
        assert!(choose_font(&[], None, &mut system).is_none());

        // a Latin font alone still beats the bitmap font.
        let mut system = SystemFonts::new(stages(&[&["/dejavu.ttf"]]), &load);
        let chosen = choose_font(&[], None, &mut system).unwrap();
        assert_eq!(chosen_names(&chosen), ("/dejavu.ttf".into(), FontOrigin::System, vec![]));
    }

    /// a named font with only Latin letters (or only Japanese) is drawn
    /// with, borrowing the rest from the system's fonts or the frontend's.
    #[test]
    fn a_named_font_borrows_what_it_lacks() {
        let (load, _) = made_up(&[("/serif.ttf", has(false, true)), ("/kana.ttf", has(true, false)), ("/noto.ttc", has(true, true))]);
        let mut system = SystemFonts::new(stages(&[&["/noto.ttc"]]), &load);
        let chosen = choose_font(&[("/serif.ttf".into(), FontOrigin::Setting)], None, &mut system).unwrap();
        assert_eq!(chosen_names(&chosen), ("/serif.ttf".into(), FontOrigin::Setting, vec!["/noto.ttc".into()]));

        let frontend = Checked { path: "frontend".into(), data: Vec::new(), coverage: Coverage { kana: true, latin: true, simplified: false } };
        let mut system = SystemFonts::new(stages(&[&["/noto.ttc"]]), &load);
        let chosen = choose_font(&[("/kana.ttf".into(), FontOrigin::PlacedByHand)], Some(&frontend), &mut system).unwrap();
        assert_eq!(chosen_names(&chosen), ("/kana.ttf".into(), FontOrigin::PlacedByHand, vec![]), "the frontend's font has the letters");

        // a named font for Japanese alone takes its letters from a system font.
        let mut system = SystemFonts::new(stages(&[&["/serif.ttf"]]), &load);
        let chosen = choose_font(&[("/kana.ttf".into(), FontOrigin::Setting)], None, &mut system).unwrap();
        assert_eq!(chosen_names(&chosen), ("/kana.ttf".into(), FontOrigin::Setting, vec!["/serif.ttf".into()]));
    }

    /// later places are only asked for (fontconfig run) once the search
    /// reaches them, and a font named twice is read once.
    #[test]
    fn the_search_reads_no_further_than_it_needs() {
        let (load, reads) = made_up(&[("/noto.ttc", has(true, true))]);
        let asked = std::rc::Rc::new(std::cell::Cell::new(false));
        let later = asked.clone();
        let mut system = SystemFonts::new(
            vec![
                Box::new(|| paths(&["/gone.ttc", "/noto.ttc", "/noto.ttc"])) as FontStage,
                Box::new(move || {
                    later.set(true);
                    paths(&["/fc-match.ttf"])
                }),
            ],
            &load,
        );
        let chosen = choose_font(&[("/noto.ttc".into(), FontOrigin::Setting)], None, &mut system).unwrap();
        assert_eq!(chosen.origin, FontOrigin::Setting);
        assert!(!asked.get());
        assert_eq!(reads.get(), 1);

        let (load, reads) = made_up(&[("/droid.ttf", has(true, false))]);
        let mut system = SystemFonts::new(stages(&[&["/droid.ttf", "/droid.ttf"], &["/droid.ttf"]]), &load);
        assert!(choose_font(&[], None, &mut system).is_none());
        assert_eq!(reads.get(), 1, "a font found twice is read once");
    }

    /// a file that is no font is said to be none, not taken for one.
    #[test]
    fn files_that_are_no_fonts_are_turned_down() {
        assert!(coverage(b"not a font, just some bytes that go on for a while").is_err());
        let dir = std::env::temp_dir().join(format!("zakuro-font-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let junk = dir.join("junk.ttf");
        std::fs::write(&junk, b"junk").unwrap();
        assert!(matches!(read_font(&junk), Err(Unread::Broken(_))));
        assert!(check_font_file(&junk).is_err());
        assert_eq!(read_font(&dir.join("gone.ttf")).err(), Some(Unread::Missing));
        assert!(check_font_file(&dir.join("gone.ttf")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// DroidSansFallback, where it is installed, has kana and no Latin
    /// letters, and drawn with a Latin font behind it has both.
    #[test]
    fn droid_sans_fallback_borrows_its_latin_letters() {
        let droid = [
            "/usr/share/fonts/truetype/droid/DroidSansFallback.ttf",
            "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
            "/usr/share/fonts-droid-fallback/truetype/DroidSansFallback.ttf",
        ]
        .iter()
        .find_map(|path| std::fs::read(path).ok());
        let Some(droid) = droid else {
            eprintln!("no DroidSansFallback on this host");
            return;
        };
        let droid_coverage = coverage(&droid).unwrap();
        assert!(droid_coverage.kana && !droid_coverage.latin, "{droid_coverage:?}");
        let Some(latin) = latin_candidates().into_iter().find_map(|path| {
            let (data, coverage) = read_font(&path).ok()?;
            coverage.latin.then_some(data)
        }) else {
            eprintln!("no Latin font on this host");
            return;
        };
        let face = rasterize_with_fallbacks(&droid, &[(&latin, Some('\u{3042}'))]).unwrap();
        for character in ['A', 'z', '0', '\u{3042}'] {
            let glyph = face.glyphs.iter().find(|glyph| glyph.code == character as u16).unwrap_or_else(|| panic!("no {character}"));
            assert!(glyph.alpha.iter().filter(|&&alpha| alpha != 0).count() > 4, "{character} draws nothing");
        }
    }

    /// Builds a minimal valid TrueType font (or single face for a TTC) with
    /// optional rectangular outlines for each listed BMP character. `None`
    /// produces a mapped glyph (`id.0 != 0`) with an empty `glyf` outline.
    fn build_sfnt_face(glyphs: &[(char, Option<(i16, i16, i16, i16)>)], base_offset: u32) -> Vec<u8> {
        let mut sorted: Vec<(u16, Option<(i16, i16, i16, i16)>)> = glyphs
            .iter()
            .map(|&(ch, rect)| (ch as u16, rect))
            .collect();
        sorted.sort_by_key(|&(code, _)| code);
        let num_glyphs = (sorted.len() + 1) as u16;

        // glyf + loca (long 32-bit offsets)
        let mut glyf = Vec::new();
        let mut loca_offsets: Vec<u32> = Vec::with_capacity(num_glyphs as usize + 1);
        loca_offsets.push(0); // .notdef start
        loca_offsets.push(0); // .notdef end (empty)
        for &(_, rect) in &sorted {
            if let Some((x0, y0, x1, y1)) = rect {
                glyf.extend_from_slice(&1i16.to_be_bytes()); // numberOfContours
                glyf.extend_from_slice(&x0.to_be_bytes());
                glyf.extend_from_slice(&y0.to_be_bytes());
                glyf.extend_from_slice(&x1.to_be_bytes());
                glyf.extend_from_slice(&y1.to_be_bytes());
                glyf.extend_from_slice(&3u16.to_be_bytes()); // endPtsOfContours[0]
                glyf.extend_from_slice(&0u16.to_be_bytes()); // instructionLength
                glyf.extend_from_slice(&[1u8, 1, 1, 1]); // 4 on-curve points, 16-bit deltas
                for dx in [x0, x1 - x0, 0, x0 - x1] {
                    glyf.extend_from_slice(&dx.to_be_bytes());
                }
                for dy in [y0, 0, y1 - y0, 0] {
                    glyf.extend_from_slice(&dy.to_be_bytes());
                }
                while glyf.len() % 4 != 0 {
                    glyf.push(0);
                }
            }
            loca_offsets.push(glyf.len() as u32);
        }
        if glyf.is_empty() {
            glyf.resize(4, 0);
        }
        let mut loca = Vec::with_capacity(loca_offsets.len() * 4);
        for off in loca_offsets {
            loca.extend_from_slice(&off.to_be_bytes());
        }

        // cmap format 4 (platform 3, encoding 1)
        let seg_count = (sorted.len() + 1) as u16;
        let seg_count_x2 = seg_count * 2;
        let max_pow2 = 1u16 << (15 - seg_count.leading_zeros());
        let search_range = max_pow2 * 2;
        let entry_selector = max_pow2.trailing_zeros() as u16;
        let range_shift = seg_count_x2 - search_range;
        let subtable_len = 16 + seg_count * 8;
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes()); // version
        cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables
        cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID = Windows
        cmap.extend_from_slice(&1u16.to_be_bytes()); // encodingID = Unicode BMP
        cmap.extend_from_slice(&12u32.to_be_bytes()); // offset to subtable
        cmap.extend_from_slice(&4u16.to_be_bytes()); // format = 4
        cmap.extend_from_slice(&subtable_len.to_be_bytes());
        cmap.extend_from_slice(&0u16.to_be_bytes()); // language
        cmap.extend_from_slice(&seg_count_x2.to_be_bytes());
        cmap.extend_from_slice(&search_range.to_be_bytes());
        cmap.extend_from_slice(&entry_selector.to_be_bytes());
        cmap.extend_from_slice(&range_shift.to_be_bytes());
        for &(code, _) in &sorted {
            cmap.extend_from_slice(&code.to_be_bytes());
        }
        cmap.extend_from_slice(&0xFFFFu16.to_be_bytes());
        cmap.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
        for &(code, _) in &sorted {
            cmap.extend_from_slice(&code.to_be_bytes());
        }
        cmap.extend_from_slice(&0xFFFFu16.to_be_bytes());
        for (idx, &(code, _)) in sorted.iter().enumerate() {
            let gid = (idx + 1) as u16;
            let delta = gid.wrapping_sub(code) as i16;
            cmap.extend_from_slice(&delta.to_be_bytes());
        }
        cmap.extend_from_slice(&1i16.to_be_bytes());
        for _ in 0..seg_count {
            cmap.extend_from_slice(&0u16.to_be_bytes());
        }

        // head (54 bytes)
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
        head[36..38].copy_from_slice(&0i16.to_be_bytes());
        head[38..40].copy_from_slice(&(-200i16).to_be_bytes());
        head[40..42].copy_from_slice(&1000i16.to_be_bytes());
        head[42..44].copy_from_slice(&800i16.to_be_bytes());
        head[50..52].copy_from_slice(&1i16.to_be_bytes()); // indexToLocFormat = long

        // hhea (36 bytes)
        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&800i16.to_be_bytes()); // ascent
        hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes()); // descent
        hhea[10..12].copy_from_slice(&600u16.to_be_bytes()); // advanceWidthMax
        hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes()); // numberOfHMetrics

        // hmtx
        let mut hmtx = Vec::with_capacity(num_glyphs as usize * 4);
        for _ in 0..num_glyphs {
            hmtx.extend_from_slice(&600u16.to_be_bytes());
            hmtx.extend_from_slice(&0i16.to_be_bytes());
        }

        // maxp (32 bytes, version 1.0)
        let mut maxp = vec![0u8; 32];
        maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
        maxp[6..8].copy_from_slice(&4u16.to_be_bytes()); // maxPoints
        maxp[8..10].copy_from_slice(&1u16.to_be_bytes()); // maxContours

        let tables: [(&[u8; 4], Vec<u8>); 7] = [
            (b"cmap", cmap),
            (b"glyf", glyf),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", loca),
            (b"maxp", maxp),
        ];

        let dir_size = 12 + tables.len() * 16;
        let mut out = Vec::new();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        out.extend_from_slice(&64u16.to_be_bytes());
        out.extend_from_slice(&2u16.to_be_bytes());
        out.extend_from_slice(&48u16.to_be_bytes());

        let mut data_offset = base_offset + dir_size as u32;
        for (tag, data) in &tables {
            out.extend_from_slice(*tag);
            out.extend_from_slice(&0u32.to_be_bytes()); // checksum
            out.extend_from_slice(&data_offset.to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let padded = (data.len() + 3) & !3;
            data_offset += padded as u32;
        }
        for (_, data) in tables {
            out.extend_from_slice(&data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    fn build_test_ttf(glyphs: &[(char, Option<(i16, i16, i16, i16)>)]) -> Vec<u8> {
        build_sfnt_face(glyphs, 0)
    }

    fn build_test_ttc(faces: &[&[(char, Option<(i16, i16, i16, i16)>)]]) -> Vec<u8> {
        let header_size = 12 + faces.len() * 4;
        let mut face_blobs = Vec::with_capacity(faces.len());
        let mut offsets = Vec::with_capacity(faces.len());
        let mut cur = header_size as u32;
        for &face in faces {
            offsets.push(cur);
            let blob = build_sfnt_face(face, cur);
            cur += blob.len() as u32;
            face_blobs.push(blob);
        }
        let mut out = Vec::with_capacity(cur as usize);
        out.extend_from_slice(b"ttcf");
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&(faces.len() as u32).to_be_bytes());
        for off in offsets {
            out.extend_from_slice(&off.to_be_bytes());
        }
        for blob in face_blobs {
            out.extend_from_slice(&blob);
        }
        out
    }

    /// Bug 1: a user-selected Latin-only font must still be used (with empty
    /// partners) even when the system has no Japanese font installed, instead
    /// of being rejected and replaced by a different system Latin font.
    #[test]
    fn latin_only_named_font_is_accepted_without_japanese_system_font() {
        let (load, _) = made_up(&[
            ("/custom-latin.ttf", has(false, true)),
            ("/system-latin.ttf", has(false, true)),
            ("/kana-only.ttf", has(true, false)),
            ("/symbols.ttf", has(false, false)),
        ]);

        // System has only another Latin font -> keep the user's chosen Latin font!
        let mut system = SystemFonts::new(stages(&[&["/system-latin.ttf"]]), &load);
        let chosen = choose_font(&[("/custom-latin.ttf".into(), FontOrigin::Setting)], None, &mut system).unwrap();
        assert_eq!(chosen_names(&chosen), ("/custom-latin.ttf".into(), FontOrigin::Setting, vec![]));

        // System has no fonts at all -> still keep the user's chosen Latin font!
        let mut system = SystemFonts::new(stages(&[&[]]), &load);
        let chosen = choose_font(&[("/custom-latin.ttf".into(), FontOrigin::Variable)], None, &mut system).unwrap();
        assert_eq!(chosen_names(&chosen), ("/custom-latin.ttf".into(), FontOrigin::Variable, vec![]));

        // A user font with neither Latin nor kana is still rejected.
        let mut system = SystemFonts::new(stages(&[&["/system-latin.ttf"]]), &load);
        let chosen = choose_font(&[("/symbols.ttf".into(), FontOrigin::Setting)], None, &mut system).unwrap();
        assert_eq!(chosen_names(&chosen), ("/system-latin.ttf".into(), FontOrigin::System, vec![]));

        // A kana-only user font with no Latin font anywhere is still rejected.
        let mut system = SystemFonts::new(stages(&[&[]]), &load);
        assert!(choose_font(&[("/kana-only.ttf".into(), FontOrigin::Setting)], None, &mut system).is_none());
    }

    /// Bug 2: mapped empty-outline stub glyphs (`id.0 != 0` with no outline)
    /// must fall through to fallback faces in both 1× A4 and 4× HD rendering,
    /// while true whitespace characters (`' '`, `'\u{3000}'`) still preserve
    /// their advance without pixels.
    #[test]
    fn empty_outline_stub_glyphs_fall_through_while_whitespace_keeps_advance() {
        let primary = build_test_ttf(&[
            (' ', None),
            ('\u{3000}', None),
            ('A', None), // stub glyph: mapped in cmap, empty outline!
            ('\u{3042}', Some((100, 100, 700, 700))),
        ]);
        let fallback = build_test_ttf(&[
            ('A', Some((100, 100, 700, 700))),
        ]);

        let face = rasterize_with_fallbacks(&primary, &[(&fallback, Some('\u{3042}'))]).unwrap();

        let glyph_a = face.glyphs.iter().find(|g| g.code == b'A' as u16).expect("'A' should fall through to fallback");
        let lit_a = glyph_a.alpha.iter().filter(|&&a| a != 0).count();
        assert!(lit_a > 10, "'A' stub must fall through and draw lit pixels, got {lit_a}");

        for ws in [' ', '\u{3000}'] {
            let g = face.glyphs.iter().find(|g| g.code == ws as u16).unwrap_or_else(|| panic!("whitespace {ws:?} missing"));
            assert!(g.advance > 0, "whitespace {ws:?} should preserve advance");
            assert!(g.alpha.iter().all(|&a| a == 0), "whitespace {ws:?} should have no lit pixels");
        }

        #[cfg(not(target_os = "horizon"))]
        {
            let hd_src = HdFontSource {
                primary,
                fallbacks: vec![(fallback, Some('\u{3042}'))],
            };
            let entries = [(0u16, b'A' as u16, glyph_a.left), (1u16, b' ' as u16, 0)];
            let (_, _, rgba) = render_hd_sheet(&hd_src, &entries, None).unwrap();
            let lit_hd = rgba.chunks_exact(4).filter(|p| p[3] >= 128).count();
            assert!(lit_hd > 100, "4x HD 'A' stub must fall through to fallback, got {lit_hd} lit pixels");
        }
    }

    /// Bug 3: Japanese partner TTCs must open their Japanese subfont (`'\u{3042}'`)
    /// rather than Simplified Chinese (`'进'`), still extract any SC subfont in
    /// the same TTC for SC-only characters, and skip loading a duplicate CJK
    /// fallback buffer when a partner already covers Simplified Chinese.
    #[test]
    fn japanese_partner_ttc_uses_jp_face_and_avoids_duplicate_cjk_fallback() {
        let primary_latin = build_test_ttf(&[('A', Some((100, 100, 700, 700)))]);
        // Face 0 = Japanese (has 'あ' and a LARGE '漢', lacks '进')
        // Face 1 = Simplified Chinese (has 'あ', a TINY '漢', and '进' / '场')
        let partner_ttc = build_test_ttc(&[
            &[
                ('\u{3042}', Some((100, 100, 700, 700))),
                ('漢', Some((50, 50, 900, 750))),
            ],
            &[
                ('\u{3042}', Some((100, 100, 700, 700))),
                ('漢', Some((100, 100, 220, 220))),
                ('进', Some((100, 100, 700, 700))),
                ('场', Some((100, 100, 700, 700))),
            ],
        ]);

        // Assembling fallbacks with a partner that already has `simplified: true`
        // must tag the partner with `Some('\u{3042}')` and NOT invoke `load_cjk_fallback`.
        let partner_checked = Checked {
            path: "/noto-cjk.ttc".into(),
            data: partner_ttc.clone(),
            coverage: Coverage { kana: true, latin: false, simplified: true },
        };
        let mut cjk_loaded = false;
        let fallbacks = assemble_fallbacks(false, FontOrigin::Setting, vec![partner_checked], None, || {
            cjk_loaded = true;
            Some(vec![1, 2, 3])
        });
        assert!(!cjk_loaded, "must not load duplicate CJK fallback when a partner already has simplified coverage");
        assert_eq!(fallbacks.len(), 1);
        assert_eq!(fallbacks[0].1, Some('\u{3042}'));

        // Without simplified coverage anywhere, CJK fallback IS loaded and tagged `Some('进')`.
        let jp_only_partner = Checked {
            path: "/jp-only.ttf".into(),
            data: vec![9],
            coverage: Coverage { kana: true, latin: false, simplified: false },
        };
        let fallbacks_with_cjk = assemble_fallbacks(false, FontOrigin::Setting, vec![jp_only_partner], None, || {
            Some(vec![42])
        });
        assert_eq!(fallbacks_with_cjk.len(), 2);
        assert_eq!(fallbacks_with_cjk[0].1, Some('\u{3042}'));
        assert_eq!(fallbacks_with_cjk[1].1, Some('进'));

        // Rasterizing with `(partner_ttc, Some('\u{3042}'))` draws the LARGE JP '漢'
        // (face 0) AND still draws '进' from the SC subfont (face 1).
        let face = rasterize_with_fallbacks(&primary_latin, &[(&partner_ttc, Some('\u{3042}'))]).unwrap();
        let han = face.glyphs.iter().find(|g| g.code == '漢' as u16).expect("'漢' present");
        let lit_han = han.alpha.iter().filter(|&&a| a != 0).count();
        assert!(lit_han > 80, "'漢' should use large JP face 0, not tiny SC face 1 (got {lit_han} lit px)");
        let jin = face.glyphs.iter().find(|g| g.code == '进' as u16).expect("'进' present from TTC SC subfont");
        let lit_jin = jin.alpha.iter().filter(|&&a| a != 0).count();
        assert!(lit_jin > 10, "'进' should draw from TTC SC subfont (got {lit_jin} lit px)");

        #[cfg(not(target_os = "horizon"))]
        {
            let hd_src = HdFontSource {
                primary: primary_latin,
                fallbacks: vec![(partner_ttc, Some('\u{3042}'))],
            };
            let (_, _, rgba_han) = render_hd_sheet(&hd_src, &[(0, '漢' as u16, han.left)], None).unwrap();
            let lit_han_hd = rgba_han.chunks_exact(4).filter(|p| p[3] >= 128).count();
            assert!(lit_han_hd > 1500, "4x HD '漢' should use large JP face 0 (got {lit_han_hd} lit px)");

            let (_, _, rgba_jin) = render_hd_sheet(&hd_src, &[(0, '进' as u16, jin.left)], None).unwrap();
            let lit_jin_hd = rgba_jin.chunks_exact(4).filter(|p| p[3] >= 128).count();
            assert!(lit_jin_hd > 100, "4x HD '进' should draw from TTC SC subfont (got {lit_jin_hd} lit px)");
        }
    }

    /// Bug 4: `read_font` rejects non-regular files (directories, devices) and
    /// oversized files (> 64 MiB) before reading them into memory.
    #[test]
    fn read_font_rejects_non_regular_and_oversized_files() {
        let dir = std::env::temp_dir().join(format!("zakuro-font-bounds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // Directory is not a regular file.
        match read_font(&dir) {
            Err(Unread::Broken(why)) => assert!(why.contains("regular file"), "unexpected error: {why}"),
            other => panic!("expected Unread::Broken for directory, got {other:?}"),
        }

        // Oversized sparse file (> MAX_FONT_FILE_BYTES) is rejected without reading.
        let huge = dir.join("huge.ttf");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(MAX_FONT_FILE_BYTES + 1).unwrap();
        drop(file);
        match read_font(&huge) {
            Err(Unread::Broken(why)) => assert!(why.contains("too large"), "unexpected error: {why}"),
            other => panic!("expected Unread::Broken for oversized file, got {other:?}"),
        }
        assert!(check_font_file(&huge).is_err());

        #[cfg(unix)]
        {
            match read_font(std::path::Path::new("/dev/null")) {
                Err(Unread::Broken(why)) => assert!(why.contains("regular file"), "unexpected error: {why}"),
                other => panic!("expected Unread::Broken for /dev/null, got {other:?}"),
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

}
