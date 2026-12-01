//! a stand-in for the console's shared font. its characters come from a
//! font the host has for Japanese, the alphabets and Japanese a title
//! writes in, or where there is none, printable ASCII from a small bitmap
//! font of our own.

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
#[cfg(not(target_os = "horizon"))]
struct HdFontSource {
    primary: Vec<u8>,
    fallbacks: Vec<Vec<u8>>,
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
                let font_src = std::sync::Arc::clone(hd_font);
                zakuro_gpu::pack::register_builtin(
                    sheet_hash,
                    std::sync::Arc::new(move || render_hd_sheet(&font_src, &entries)),
                );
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
        let (path, data, fallbacks) = host_font()?;
        let fb_slices: Vec<&[u8]> = fallbacks.iter().map(Vec::as_slice).collect();
        #[allow(unused_mut)]
        let mut face = rasterize_with_fallbacks(&data, &fb_slices)?;
        let glyph_count = face.glyphs.len();
        let fb_count = fb_slices.len();
        #[cfg(not(target_os = "horizon"))]
        {
            face.hd_font = Some(std::sync::Arc::new(HdFontSource { primary: data, fallbacks }));
        }
        log::info!(
            "the shared font's stand-in draws {glyph_count} characters from {} (+{fb_count} fallback font(s){})",
            path.display(),
            if cfg!(not(target_os = "horizon")) { ", 4x HD vector sheets enabled" } else { "" },
        );
        Some(face)
    })
    .as_ref()
}

/// glyphs for the characters a font has, at EM pixels an em.
#[allow(dead_code)]
fn rasterize(data: &[u8]) -> Option<Face> {
    rasterize_with_fallbacks(data, &[])
}

/// Opens a font slice, preferring a subfont index in a TrueType Collection
/// that carries `probe` when index 0 lacks it (e.g. NotoSansCJK `.ttc` where
/// JP is index 0 and Simplified Chinese is index 2).
fn open_font_for<'a>(data: &'a [u8], probe: Option<char>) -> Option<ab_glyph::FontRef<'a>> {
    use ab_glyph::{Font, FontRef};
    let first = FontRef::try_from_slice_and_index(data, 0).ok()?;
    if let Some(ch) = probe {
        if first.glyph_id(ch).0 != 0 {
            return Some(first);
        }
        for idx in 1..8u32 {
            let Ok(face) = FontRef::try_from_slice_and_index(data, idx) else { break };
            if face.glyph_id(ch).0 != 0 {
                return Some(face);
            }
        }
    }
    Some(first)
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

fn rasterize_with_fallbacks(data: &[u8], fallbacks: &[&[u8]]) -> Option<Face> {
    use ab_glyph::{point, Font, FontRef, PxScale};

    let font = open_font_for(data, Some('\u{3042}'))?;
    let per_unit = EM / font.units_per_em()?;
    let scale = PxScale::from(font.height_unscaled() * per_unit);
    let mut fb_faces: Vec<(FontRef<'_>, f32, PxScale)> = Vec::new();
    // If the primary file itself is a multi-face TTC (e.g. NotoSansCJK), also
    // check whether another subfont carries Simplified Chinese ('进') that the primary face lacks.
    if font.glyph_id('进').0 == 0 {
        for idx in 0..8u32 {
            let Ok(sc) = FontRef::try_from_slice_and_index(data, idx) else { break };
            if sc.glyph_id('进').0 != 0 {
                if let Some(upem) = sc.units_per_em() {
                    let u = EM / upem;
                    let s = PxScale::from(sc.height_unscaled() * u);
                    fb_faces.push((sc, u, s));
                    break;
                }
            }
        }
    }
    for bytes in fallbacks {
        if let Some(f) = open_font_for(bytes, Some('进')) {
            if let Some(upem) = f.units_per_em() {
                let u = EM / upem;
                let s = PxScale::from(f.height_unscaled() * u);
                fb_faces.push((f, u, s));
            }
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
    let make_glyph = |&character: &char| {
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
    let wide_ref = if font.glyph_id('\u{3042}').0 != 0 {
        (font.h_advance_unscaled(font.glyph_id('\u{3042}')) * per_unit).round()
    } else if let Some((f, u, _)) = fb_faces.iter().find(|(f, _, _)| f.glyph_id('\u{3042}').0 != 0) {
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
) -> Result<(u32, u32, Vec<u8>), String> {
    use ab_glyph::{point, Font, FontRef, PxScale};

    const HD_SCALE: u32 = 4;
    const HD_SHEET_W: u32 = SHEET_WIDTH as u32 * HD_SCALE;
    const HD_SHEET_H: u32 = SHEET_HEIGHT as u32 * HD_SCALE;
    const HD_CELL_W: i32 = CELL_WIDTH as i32 * HD_SCALE as i32;
    const HD_CELL_H: i32 = CELL_HEIGHT as i32 * HD_SCALE as i32;
    let em_hd = EM * HD_SCALE as f32;

    let primary = open_font_for(&font_src.primary, Some('\u{3042}'))
        .ok_or_else(|| "primary HD font could not be parsed".to_owned())?;
    let primary_upem = primary.units_per_em().ok_or("primary HD font missing upem")?;
    let primary_scale = PxScale::from(primary.height_unscaled() * (em_hd / primary_upem));

    let mut fb_faces: Vec<(FontRef<'_>, PxScale)> = Vec::new();
    if primary.glyph_id('进').0 == 0 {
        for idx in 0..8u32 {
            let Ok(sc) = FontRef::try_from_slice_and_index(&font_src.primary, idx) else { break };
            if sc.glyph_id('进').0 != 0 {
                if let Some(upem) = sc.units_per_em() {
                    let s = PxScale::from(sc.height_unscaled() * (em_hd / upem));
                    fb_faces.push((sc, s));
                    break;
                }
            }
        }
    }
    for bytes in &font_src.fallbacks {
        if let Some(f) = open_font_for(bytes, Some('进')) {
            if let Some(upem) = f.units_per_em() {
                let s = PxScale::from(f.height_unscaled() * (em_hd / upem));
                fb_faces.push((f, s));
            }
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
        }
        true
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

/// font files the user may place by hand: the ZAKURO_FONT variable first,
/// then these. any TrueType/OpenType font with kana in it will do.
const USER_FONT_PATHS: &[&str] = &[
    "sdmc:/switch/uprisingnx/data/font.ttf",
    "sdmc:/switch/uprisingnx/data/font.otf",
    "sdmc:/switch/uprisingnx/data/font.ttc",
    "sdmc:/switch/uprisingnx/font.ttf",
];

/// the first font for Japanese (or user-placed Latin/serif font backed by
/// FRONTEND_FONT / CJK fallbacks for missing glyphs) the host has, and where it is.
fn host_font() -> Option<(std::path::PathBuf, Vec<u8>, Vec<Vec<u8>>)> {
    let frontend = FRONTEND_FONT.get().filter(|d| usable(d)).cloned();
    let cjk_fallback = FRONTEND_CJK_FONT
        .get()
        .filter(|d| usable_cjk_sc(d))
        .cloned()
        .or_else(|| {
            cjk_fallback_candidates()
                .into_iter()
                .find_map(|path| {
                    let data = std::fs::read(&path).ok()?;
                    usable_cjk_sc(&data).then_some(data)
                })
        });
    let user = std::env::var_os("ZAKURO_FONT")
        .map(std::path::PathBuf::from)
        .into_iter()
        .chain(USER_FONT_PATHS.iter().map(std::path::PathBuf::from));
    for path in user {
        if let Ok(data) = std::fs::read(&path) {
            if usable(&data) || (frontend.is_some() && usable_latin(&data)) {
                let mut fallbacks = Vec::new();
                if let Some(f) = frontend {
                    fallbacks.push(f);
                }
                if !usable_cjk_sc(&data) {
                    if let Some(cjk) = cjk_fallback {
                        fallbacks.push(cjk);
                    }
                }
                return Some((path, data, fallbacks));
            }
        }
    }
    let candidates = font_candidates();
    let system_files = candidates.iter().find_map(|path| {
        let data = std::fs::read(path).ok()?;
        let has_kana = usable(&data);
        if !has_kana && !(cfg!(target_os = "android") && usable_latin(&data)) {
            return None;
        }
        let mut fallbacks = Vec::new();
        if !usable_cjk_sc(&data) {
            if let Some(cjk) = cjk_fallback.clone() {
                fallbacks.push(cjk);
            }
        }
        Some((path.clone(), data, fallbacks))
    });
    system_files
        .or_else(|| {
            let data = frontend?;
            let mut fallbacks = Vec::new();
            if !usable_cjk_sc(&data) {
                if let Some(cjk) = cjk_fallback.clone() {
                    fallbacks.push(cjk);
                }
            }
            Some(("the frontend's system font".into(), data, fallbacks))
        })
        .or_else(|| {
            candidates.into_iter().find_map(|path| {
                let data = std::fs::read(&path).ok()?;
                if !usable_latin(&data) {
                    return None;
                }
                let mut fallbacks = Vec::new();
                if let Some(cjk) = cjk_fallback.clone() {
                    fallbacks.push(cjk);
                }
                Some((path, data, fallbacks))
            })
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

/// whether a font file is one the stand-in can use standalone (has kana in any TTC face).
fn usable(data: &[u8]) -> bool {
    use ab_glyph::Font;
    open_font_for(data, Some('\u{3042}')).is_some_and(|font| font.glyph_id('\u{3042}').0 != 0)
}

/// whether a font file (any face in a TTC) covers Simplified Chinese glyphs.
fn usable_cjk_sc(data: &[u8]) -> bool {
    use ab_glyph::Font;
    open_font_for(data, Some('进')).is_some_and(|font| font.glyph_id('进').0 != 0 && font.glyph_id('场').0 != 0)
}

/// whether a user-supplied font file has printable Latin glyphs (missing kana
/// will be filled from FRONTEND_FONT).
fn usable_latin(data: &[u8]) -> bool {
    use ab_glyph::{Font, FontRef};
    FontRef::try_from_slice_and_index(data, 0).is_ok_and(|font| font.glyph_id('A').0 != 0)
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

/// where Linux distributions put Noto's fonts for Japanese, the medium
/// weight nearest the console's, or else the font fontconfig picks.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn font_candidates() -> Vec<std::path::PathBuf> {
    let folders = ["/usr/share/fonts/noto-cjk", "/usr/share/fonts/opentype/noto", "/usr/share/fonts/google-noto-cjk", "/usr/share/fonts/noto"];
    let mut paths: Vec<std::path::PathBuf> = ["NotoSansCJK-Medium.ttc", "NotoSansCJK-Regular.ttc", "NotoSansCJK-Bold.ttc"]
        .iter()
        .flat_map(|name| folders.iter().map(move |folder| std::path::Path::new(folder).join(name)))
        .collect();
    if !paths.iter().any(|path| path.exists()) {
        let matched = std::process::Command::new("fc-match").args(["--format=%{file}", ":lang=ja"]).output();
        if let Some(output) = matched.ok().filter(|output| output.status.success()) {
            paths.push(String::from_utf8_lossy(&output.stdout).into_owned().into());
        }
    }
    paths
}

/// where Linux distributions keep Simplified Chinese fallback fonts.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android"), not(target_os = "horizon")))]
fn cjk_fallback_candidates() -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    let matched = std::process::Command::new("fc-match").args(["--format=%{file}", ":lang=zh-cn"]).output();
    if let Some(output) = matched.ok().filter(|output| output.status.success()) {
        let p = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !p.is_empty() {
            paths.push(std::path::PathBuf::from(p));
        }
    }
    paths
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
        let Some((_, data, _)) = host_font() else {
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
            let (hd_w, hd_h, hd_rgba) = render_hd_sheet(hd_src, &first_sheet_entries).expect("HD sheet renders");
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
}
