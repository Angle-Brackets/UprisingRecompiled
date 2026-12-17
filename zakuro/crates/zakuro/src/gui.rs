//! egui, fed the window's events and turned into an overlay the presenters
//! draw over the screens.

use egui::epaint::Primitive;
use egui::{TextureId, ViewportId};
use winit::event::WindowEvent;
use winit::window::Window;

use zakuro_gpu::{Overlay, OverlayMesh, OverlayTexture, OverlayVertex, Stereo, StereoMode};

pub struct Gui {
    pub ctx: egui::Context,
    state: egui_winit::State,
    pad_focus: crate::pad_nav::PadFocusState,
    stereo: Stereo,
    last_cursor_pos: Option<(f64, f64)>,
}

impl Gui {
    pub fn new(window: &Window) -> Gui {
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts(system_fonts()));
        ctx.set_zoom_factor(adaptive_ui_zoom(window));
        let state = egui_winit::State::new(
            ctx.clone(),
            ViewportId::ROOT,
            window,
            Some(window.scale_factor() as f32),
            None,
            Some(8192),
        );
        Gui {
            ctx,
            state,
            pad_focus: crate::pad_nav::PadFocusState::default(),
            stereo: Stereo::default(),
            last_cursor_pos: None,
        }
    }

    /// Configures the active stereoscopic 3D presentation mode so egui overlays
    /// duplicate cleanly across both eyes in `SideBySide` / `HalfSideBySide` and
    /// remap pointer coordinates from either eye half.
    pub fn set_stereo(&mut self, stereo: Stereo) {
        self.stereo = stereo;
    }

    /// Current effective pixels-per-point (native DPI scale × adaptive UI zoom).
    pub fn pixels_per_point(&self) -> f32 {
        self.ctx.pixels_per_point()
    }

    /// hands egui an event, true when it wants it for itself.
    pub fn event(&mut self, window: &Window, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::Resized(new_size) => {
                let sf = window.scale_factor().max(1.0) as f32;
                let zoom = adaptive_ui_zoom_from_raw(new_size.width, new_size.height, sf, self.stereo.mode);
                if (self.ctx.zoom_factor() - zoom).abs() > 0.005 {
                    self.ctx.set_zoom_factor(zoom);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                let size = window.inner_size();
                let sf = (*scale_factor).max(1.0) as f32;
                let zoom = adaptive_ui_zoom_from_raw(size.width, size.height, sf, self.stereo.mode);
                if (self.ctx.zoom_factor() - zoom).abs() > 0.005 {
                    self.ctx.set_zoom_factor(zoom);
                }
            }
            WindowEvent::MouseInput { state: winit::event::ElementState::Pressed, .. } => {
                self.pad_focus.set_focus_visible(false);
                crate::pad_nav::set_row_tip_pinned(&self.ctx, None);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let moved_far = self
                    .last_cursor_pos
                    .is_some_and(|(lx, ly)| (position.x - lx).hypot(position.y - ly) >= 4.0);
                if moved_far || self.last_cursor_pos.is_none() {
                    self.last_cursor_pos = Some((position.x, position.y));
                    if moved_far && self.pad_focus.is_focus_visible() {
                        self.pad_focus.set_focus_visible(false);
                        crate::pad_nav::set_row_tip_pinned(&self.ctx, None);
                    }
                }
            }
            _ => {}
        }
        match event {
            WindowEvent::CursorMoved { device_id, position }
                if matches!(self.stereo.mode, StereoMode::SideBySide | StereoMode::HalfSideBySide) =>
            {
                let width = window.inner_size().width;
                let remapped = WindowEvent::CursorMoved {
                    device_id: *device_id,
                    position: winit::dpi::PhysicalPosition::new(
                        remap_pointer_x_for_stereo(position.x, width, self.stereo.mode),
                        position.y,
                    ),
                };
                self.state.on_window_event(window, &remapped).consumed
            }
            WindowEvent::Touch(touch)
                if matches!(self.stereo.mode, StereoMode::SideBySide | StereoMode::HalfSideBySide) =>
            {
                let width = window.inner_size().width;
                let mut remapped_touch = *touch;
                remapped_touch.location.x =
                    remap_pointer_x_for_stereo(touch.location.x, width, self.stereo.mode);
                let remapped = WindowEvent::Touch(remapped_touch);
                self.state.on_window_event(window, &remapped).consumed
            }
            _ => self.state.on_window_event(window, event).consumed,
        }
    }

    /// whether any egui popup (such as a ComboBox dropdown) is currently open.
    pub fn any_popup_open(&self) -> bool {
        egui::Popup::is_any_open(&self.ctx)
    }

    /// queues synthetic navigation events from the controller navigator for the next frame.
    pub fn queue_pad_events(&mut self, events: impl IntoIterator<Item = egui::Event>) {
        self.pad_focus.queue_events(events);
    }

    /// queues smooth Right Stick scroll delta for the topmost active menu ScrollArea.
    pub fn queue_pad_scroll(&mut self, delta: f32) {
        self.pad_focus.queue_scroll_delta(delta);
    }

    /// queues a Tip button press: the focused settings row shows or hides its hint card.
    pub fn queue_pad_tip_toggle(&mut self) {
        self.pad_focus.queue_tip_toggle();
    }

    /// toggles visibility of the controller focus highlight ring.
    pub fn set_pad_focus_visible(&mut self, visible: bool) {
        self.pad_focus.set_focus_visible(visible);
        if !visible {
            crate::pad_nav::set_row_tip_pinned(&self.ctx, None);
        }
    }

    /// whether controller navigation focus feedback is currently active.
    pub fn pad_focus_visible(&self) -> bool {
        self.pad_focus.is_focus_visible()
    }

    /// informs focus auto-scrolling which KIU Settings tab is currently active (if Settings is open).
    pub fn set_active_settings_tab(&mut self, tab_index: Option<usize>) {
        self.pad_focus.set_active_settings_tab(tab_index);
    }

    /// clears stale widget focus and auto-focuses the first focusable widget once interactable.
    pub fn request_initial_focus(&mut self) {
        self.pad_focus.request_initial_focus(&self.ctx);
    }

    /// resets controller navigation focus state and closes open popups when overlays close.
    pub fn clear_pad_nav(&mut self) {
        self.pad_focus.clear(&self.ctx);
    }

    /// whether egui is using the keyboard or the pointer, in which case the
    /// game should not see them.
    pub fn wants_keyboard(&self) -> bool {
        self.ctx.egui_wants_keyboard_input()
    }

    pub fn focused_id(&self) -> Option<egui::Id> {
        self.ctx.memory(|m| m.focused())
    }

    pub fn surrender_focus(&self) {
        if let Some(id) = self.ctx.memory(|m| m.focused()) {
            self.ctx.memory_mut(|m| m.surrender_focus(id));
        }
    }

    pub fn wants_pointer(&self) -> bool {
        self.ctx.egui_wants_pointer_input()
    }

    /// runs the interface for a frame and returns what to draw.
    ///
    /// When `hide_cursor` is true, overrides egui's platform cursor output to
    /// `CursorIcon::None` so `egui-winit` never calls `window.set_cursor_visible(true)`
    /// behind the app's back (e.g. when the pointer re-enters after `CursorLeft`).
    pub fn frame(&mut self, window: &Window, hide_cursor: bool, mut ui: impl FnMut(&mut egui::Ui)) -> Overlay {
        let size = window.inner_size();
        let zoom = adaptive_ui_zoom_with_stereo(window, self.stereo.mode);
        if (self.ctx.zoom_factor() - zoom).abs() > 0.005 {
            self.ctx.set_zoom_factor(zoom);
        }
        let mut input = self.state.take_egui_input(window);
        if self.stereo.mode == StereoMode::SideBySide && size.width > 1 {
            let half_ratio = (size.width / 2) as f32 / size.width as f32;
            if let Some(rect) = input.screen_rect {
                input.screen_rect = Some(egui::Rect::from_min_size(
                    rect.min,
                    egui::vec2(rect.width() * half_ratio, rect.height()),
                ));
            }
        }
        self.pad_focus.inject_into_raw_input(&self.ctx, &mut input);
        let pad_focus = &mut self.pad_focus;
        let mut output = self.ctx.run_ui(input, |frame_ui| {
            ui(frame_ui);
            pad_focus.post_frame(frame_ui.ctx());
        });
        if hide_cursor {
            output.platform_output.cursor_icon = egui::CursorIcon::None;
            output.platform_output.cursor_image = None;
        }
        self.state.handle_platform_output(window, output.platform_output);
        let pixels_per_point = output.pixels_per_point;
        let base_width = match self.stereo.mode {
            StereoMode::SideBySide => (size.width / 2).max(1),
            _ => size.width,
        };

        let textures = std::mem::take(&mut output.textures_delta.set)
            .into_iter()
            .flat_map(|(id, deltas)| {
                deltas.into_iter().map(move |delta| {
                    let egui::ImageData::Color(image) = &delta.image;
                    OverlayTexture {
                        id: texture(id),
                        offset: delta.pos.map(|[x, y]| [x as u32, y as u32]),
                        size: [image.width() as u32, image.height() as u32],
                        pixels: image.pixels.iter().flat_map(|color| color.to_array()).collect(),
                        linear: delta.options.magnification == egui::TextureFilter::Linear,
                    }
                })
            })
            .collect();
        let meshes = self
            .ctx
            .tessellate(output.shapes, pixels_per_point)
            .into_iter()
            .filter_map(|clipped| {
                let Primitive::Mesh(mesh) = clipped.primitive else { return None };
                let rect = clipped.clip_rect;
                let pixel = |value: f32, most: u32| ((value * pixels_per_point).round().max(0.0) as u32).min(most);
                Some(OverlayMesh {
                    texture: texture(mesh.texture_id),
                    clip: [
                        pixel(rect.min.x, base_width),
                        pixel(rect.min.y, size.height),
                        pixel(rect.max.x, base_width),
                        pixel(rect.max.y, size.height),
                    ],
                    vertices: mesh
                        .vertices
                        .iter()
                        .map(|vertex| OverlayVertex {
                            position: [vertex.pos.x * pixels_per_point, vertex.pos.y * pixels_per_point],
                            uv: [vertex.uv.x, vertex.uv.y],
                            color: vertex.color.to_array(),
                        })
                        .collect(),
                    indices: mesh.indices,
                })
            })
            .collect();
        let meshes = expand_overlay_meshes_for_stereo(meshes, size.width, size.height, self.stereo.mode);
        let free = std::mem::take(&mut output.textures_delta.free).into_iter().map(texture).collect();
        Overlay { textures, meshes, free }
    }
}

/// Remaps a physical window X coordinate into egui's single-eye physical X space
/// for `SideBySide` and `HalfSideBySide`, leaving all other stereo modes unchanged.
pub(crate) fn remap_pointer_x_for_stereo(x: f64, window_width: u32, mode: StereoMode) -> f64 {
    if window_width == 0 {
        return x;
    }
    match mode {
        StereoMode::SideBySide => {
            let half = (window_width / 2) as f64;
            if x >= half { x - half } else { x }
        }
        StereoMode::HalfSideBySide => {
            let half = window_width as f64 / 2.0;
            let local = if x >= half { x - half } else { x };
            local * 2.0
        }
        StereoMode::Off | StereoMode::Anaglyph | StereoMode::Interlaced => x,
    }
}

/// Duplicates and transforms tessellated egui `OverlayMesh`es into both eye
/// halves for `SideBySide` and `HalfSideBySide`, clamping each eye's scissor
/// clip rect strictly within its half so nothing bleeds across the center seam.
/// Returns `meshes` untouched for `Off`, `Anaglyph`, and `Interlaced`.
pub(crate) fn expand_overlay_meshes_for_stereo(
    meshes: Vec<OverlayMesh>,
    window_width: u32,
    window_height: u32,
    mode: StereoMode,
) -> Vec<OverlayMesh> {
    match mode {
        StereoMode::Off | StereoMode::Anaglyph | StereoMode::Interlaced => meshes,
        StereoMode::SideBySide => {
            let half_px = window_width / 2;
            let half_f = half_px as f32;
            let mut out = Vec::with_capacity(meshes.len() * 2);
            for mesh in meshes {
                let [c0, c1, c2, c3] = mesh.clip;
                let y0 = c1.min(window_height);
                let y1 = c3.min(window_height);
                let lx0 = c0.min(half_px);
                let lx1 = c2.min(half_px);
                if lx0 < lx1 && y0 < y1 {
                    let right_vertices = mesh
                        .vertices
                        .iter()
                        .map(|v| OverlayVertex {
                            position: [v.position[0] + half_f, v.position[1]],
                            uv: v.uv,
                            color: v.color,
                        })
                        .collect();
                    let right_indices = mesh.indices.clone();
                    let texture_id = mesh.texture;
                    out.push(OverlayMesh {
                        texture: texture_id,
                        clip: [lx0, y0, lx1, y1],
                        vertices: mesh.vertices,
                        indices: mesh.indices,
                    });
                    let rx0 = (lx0 + half_px).min(window_width);
                    let rx1 = (lx1 + half_px).min(window_width);
                    if rx0 < rx1 {
                        out.push(OverlayMesh {
                            texture: texture_id,
                            clip: [rx0, y0, rx1, y1],
                            vertices: right_vertices,
                            indices: right_indices,
                        });
                    }
                }
            }
            out
        }
        StereoMode::HalfSideBySide => {
            let half_px = window_width / 2;
            let half_f = window_width as f32 / 2.0;
            let mut out = Vec::with_capacity(meshes.len() * 2);
            for mesh in meshes {
                let [c0, c1, c2, c3] = mesh.clip;
                let y0 = c1.min(window_height);
                let y1 = c3.min(window_height);
                let lx0 = (c0 / 2).min(half_px);
                let lx1 = c2.div_ceil(2).min(half_px);
                if lx0 < lx1 && y0 < y1 {
                    let left_vertices = mesh
                        .vertices
                        .iter()
                        .map(|v| OverlayVertex {
                            position: [v.position[0] * 0.5, v.position[1]],
                            uv: v.uv,
                            color: v.color,
                        })
                        .collect();
                    let right_vertices = mesh
                        .vertices
                        .iter()
                        .map(|v| OverlayVertex {
                            position: [v.position[0] * 0.5 + half_f, v.position[1]],
                            uv: v.uv,
                            color: v.color,
                        })
                        .collect();
                    let right_indices = mesh.indices.clone();
                    let texture_id = mesh.texture;
                    out.push(OverlayMesh {
                        texture: texture_id,
                        clip: [lx0, y0, lx1, y1],
                        vertices: left_vertices,
                        indices: mesh.indices,
                    });
                    let rx0 = (lx0 + half_px).min(window_width);
                    let rx1 = (lx1 + half_px).min(window_width);
                    if rx0 < rx1 {
                        out.push(OverlayMesh {
                            texture: texture_id,
                            clip: [rx0, y0, rx1, y1],
                            vertices: right_vertices,
                            indices: right_indices,
                        });
                    }
                }
            }
            out
        }
    }
}

/// Computes an adaptive UI zoom factor from the current window size and monitor
/// DPI scale factor so the Escape/Pause menu, Settings sheet, and overlays scale
/// naturally across small windows, desktop monitors, and living-room 1080p/4K TVs.
pub fn adaptive_ui_zoom(window: &Window) -> f32 {
    adaptive_ui_zoom_with_stereo(window, StereoMode::Off)
}

fn adaptive_ui_zoom_with_stereo(window: &Window, stereo_mode: StereoMode) -> f32 {
    let sf = window.scale_factor().max(1.0) as f32;
    let size = window.inner_size();
    adaptive_ui_zoom_from_raw(size.width, size.height, sf, stereo_mode)
}

fn adaptive_ui_zoom_from_raw(width: u32, height: u32, scale_factor: f32, stereo_mode: StereoMode) -> f32 {
    let eye_width = if stereo_mode == StereoMode::SideBySide {
        (width / 2).max(1)
    } else {
        width
    };
    adaptive_ui_zoom_for_dimensions(eye_width, height, scale_factor, cfg!(target_os = "android"))
}

/// Pure UI zoom solver:
/// - **Desktop / TV**: scales proportionally against the `1280×720` reference viewport
///   using `min(logical_w / 1280, logical_h / 720)` so `1280×720` stays `1.0×`,
///   `1920×1080` scales to `1.5×`, `2560×1440` scales to `2.0×`, and `3840×2160` (4K TV)
///   scales to `3.0×` (while dividing by `scale_factor` so high OS DPI never double-scales).
///   Caps effective `pixels_per_point = scale_factor * zoom` at `4.5` to keep the font atlas
///   well within GPU texture limits.
/// - **Android**: gently shrinks only on short mobile screens so menus never clip.
pub(crate) fn adaptive_ui_zoom_for_dimensions(
    eye_width: u32,
    height: u32,
    scale_factor: f32,
    is_android: bool,
) -> f32 {
    let sf = scale_factor.max(1.0);
    if eye_width == 0 || height == 0 {
        return 1.0;
    }
    let logical_w = eye_width as f32 / sf;
    let logical_h = height as f32 / sf;
    if logical_w <= 0.0 || logical_h <= 0.0 {
        return 1.0;
    }
    if is_android {
        let z_h = (logical_h / 540.0).clamp(0.62, 1.0);
        let z_w = (logical_w / 460.0).clamp(0.62, 1.0);
        z_h.min(z_w)
    } else {
        let z_w = logical_w / 1280.0;
        let z_h = logical_h / 720.0;
        let max_zoom = (4.5 / sf).max(1.0);
        z_w.min(z_h).clamp(0.70, max_zoom)
    }
}

/// egui's two kinds of texture in one space of ids.
fn texture(id: TextureId) -> u64 {
    match id {
        TextureId::Managed(n) => n * 2,
        TextureId::User(n) => n * 2 + 1,
    }
}

/// egui's own fonts, then extra ones to fall back on for what they lack.
/// game names come in Japanese, Korean and Chinese, whose characters
/// egui's fonts have none of and drew as boxes.
fn fonts(extra: Vec<Vec<u8>>) -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    for (i, font) in extra.into_iter().enumerate() {
        let name = format!("system {i}");
        fonts.font_data.insert(name.clone(), std::sync::Arc::new(egui::FontData::from_owned(font)));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.entry(family).or_default().push(name.clone());
        }
    }
    fonts
}

/// the system's fonts for Japanese, Korean and Chinese, the first one
/// there of each kind that has the kind's characters.
fn system_fonts() -> Vec<Vec<u8>> {
    font_candidates()
        .into_iter()
        .filter_map(|(character, paths)| first_drawing(character, paths.iter().filter_map(|path| std::fs::read(path).ok())))
        .collect()
}

/// the first of fonts with a glyph for character (checking TTC subfont faces too).
/// fontconfig names a font even when the system has none for the language asked for.
fn first_drawing(character: char, fonts: impl IntoIterator<Item = Vec<u8>>) -> Option<Vec<u8>> {
    use ab_glyph::Font;
    fonts.into_iter().find(|font| {
        (0..8u32).any(|idx| {
            ab_glyph::FontRef::try_from_slice_and_index(font, idx)
                .is_ok_and(|face| face.glyph_id(character).0 != 0)
        })
    })
}

/// where Windows keeps fonts for Japanese, Korean and Chinese, each kind
/// a character of its own and the fonts to try in turn.
#[cfg(windows)]
fn font_candidates() -> Vec<(char, Vec<std::path::PathBuf>)> {
    let folder = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    let kinds: [(char, &[&str]); 3] = [('あ', &["YuGothM.ttc", "meiryo.ttc", "msgothic.ttc"]), ('한', &["malgun.ttf"]), ('汉', &["msyh.ttc", "simsun.ttc"])];
    kinds.iter().map(|(character, names)| (*character, names.iter().map(|name| folder.join(name)).collect())).collect()
}

/// where macOS keeps fonts for Japanese, Korean and Chinese.
#[cfg(target_os = "macos")]
fn font_candidates() -> Vec<(char, Vec<std::path::PathBuf>)> {
    let kinds: [(char, &[&str]); 3] = [
        ('あ', &["/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc", "/System/Library/Fonts/Hiragino Sans GB.ttc"]),
        ('한', &["/System/Library/Fonts/AppleSDGothicNeo.ttc"]),
        ('汉', &["/System/Library/Fonts/PingFang.ttc"]),
    ];
    kinds.iter().map(|(character, paths)| (*character, paths.iter().map(std::path::PathBuf::from).collect())).collect()
}

/// where Linux distributions put Noto's collection, which has Japanese,
/// Korean and Chinese all in one, or else the font fontconfig picks for
/// Japanese.
#[cfg(all(unix, not(target_os = "macos")))]
fn font_candidates() -> Vec<(char, Vec<std::path::PathBuf>)> {
    let paths: Vec<std::path::PathBuf> = [
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/system/fonts/NotoSansCJK-Regular.ttc",
        "/system/fonts/NotoSerifCJK-Regular.ttc",
        "/system/fonts/DroidSansFallback.ttf",
    ]
    .iter()
    .map(std::path::PathBuf::from)
    .collect();
    #[cfg(not(target_os = "android"))]
    let mut paths = paths;
    #[cfg(not(target_os = "android"))]
    if !paths.iter().any(|path| path.exists()) {
        let matched = std::process::Command::new("fc-match").args(["--format=%{file}", ":lang=ja"]).output();
        if let Some(output) = matched.ok().filter(|output| output.status.success()) {
            paths.push(String::from_utf8_lossy(&output.stdout).into_owned().into());
        }
    }
    vec![('あ', paths)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::text::{Fonts, TextOptions};

    /// Japanese names have every character to draw with the system's
    /// fonts, where the system has them, and none with egui's alone. only
    /// their Japanese characters are asked about, epaint says no for any
    /// character the font with its replacement glyph has, Hack's letters
    /// for monospace among them.
    #[test]
    fn japanese_names_are_drawn_with_the_system_fonts() {
        let name = "イナズマイレブン・クロノストーン";
        let mut plain = Fonts::new(TextOptions::default(), fonts(Vec::new()));
        assert!(!plain.has_glyphs(&egui::FontId::proportional(14.0), name), "egui's own fonts have no Japanese");
        let found = system_fonts();
        if first_drawing('あ', found.clone()).is_none() {
            eprintln!("no font for Japanese on this system");
            return;
        }
        let mut with = Fonts::new(TextOptions::default(), fonts(found));
        for font in [egui::FontId::proportional(14.0), egui::FontId::monospace(14.0)] {
            assert!(with.has_glyphs(&font, name), "{font:?}");
        }
    }

    /// a font without the characters asked for is passed over, like the
    /// one fontconfig names on a system with no font for Japanese.
    #[test]
    fn fonts_without_japanese_are_passed_over() {
        let latin = egui::FontDefinitions::default().font_data["Ubuntu-Light"].font.to_vec();
        assert_eq!(first_drawing('あ', [latin.clone()]), None);
        assert_eq!(first_drawing('A', [latin.clone()]), Some(latin));
    }

    #[test]
    fn sbs_and_half_sbs_duplicate_overlay_meshes_and_remap_pointer_x() {
        let sample_mesh = |clip: [u32; 4], xs: [f32; 2], ys: [f32; 2]| OverlayMesh {
            texture: 42,
            clip,
            vertices: vec![
                OverlayVertex { position: [xs[0], ys[0]], uv: [0.0, 0.0], color: [255; 4] },
                OverlayVertex { position: [xs[1], ys[0]], uv: [1.0, 0.0], color: [255; 4] },
                OverlayVertex { position: [xs[1], ys[1]], uv: [1.0, 1.0], color: [255; 4] },
            ],
            indices: vec![0, 1, 2],
        };

        // Full SBS 3840x1200 (2x 1920x1200 AR glasses):
        // Centered menu in one eye [660..1260] + top-right toast [1560..1920]
        let sbs_out = expand_overlay_meshes_for_stereo(
            vec![
                sample_mesh([660, 200, 1260, 1000], [660.0, 1260.0], [200.0, 1000.0]),
                sample_mesh([1560, 20, 1925, 110], [1560.0, 1925.0], [20.0, 110.0]),
            ],
            3840,
            1200,
            StereoMode::SideBySide,
        );
        assert_eq!(sbs_out.len(), 4);
        // Menu left & right halves
        assert_eq!(sbs_out[0].clip, [660, 200, 1260, 1000]);
        assert_eq!(sbs_out[0].vertices[0].position, [660.0, 200.0]);
        assert_eq!(sbs_out[1].clip, [2580, 200, 3180, 1000]);
        assert_eq!(sbs_out[1].vertices[0].position, [2580.0, 200.0]);
        // Toast clamped strictly to left half [..1920] and right half [..3840]
        assert_eq!(sbs_out[2].clip, [1560, 20, 1920, 110]);
        assert_eq!(sbs_out[3].clip, [3480, 20, 3840, 110]);

        // Pointer remapping for Full SBS 3840x1200
        assert!((remap_pointer_x_for_stereo(960.0, 3840, StereoMode::SideBySide) - 960.0).abs() < 1e-6);
        assert!((remap_pointer_x_for_stereo(2880.0, 3840, StereoMode::SideBySide) - 960.0).abs() < 1e-6);

        // Half-SBS 1920x1080:
        let hsbs_out = expand_overlay_meshes_for_stereo(
            vec![sample_mesh([400, 100, 1520, 900], [400.0, 1520.0], [100.0, 900.0])],
            1920,
            1080,
            StereoMode::HalfSideBySide,
        );
        assert_eq!(hsbs_out.len(), 2);
        assert_eq!(hsbs_out[0].clip, [200, 100, 760, 900]);
        assert_eq!(hsbs_out[0].vertices[0].position, [200.0, 100.0]);
        assert_eq!(hsbs_out[0].vertices[1].position, [760.0, 100.0]);
        assert_eq!(hsbs_out[1].clip, [1160, 100, 1720, 900]);
        assert_eq!(hsbs_out[1].vertices[0].position, [1160.0, 100.0]);
        assert_eq!(hsbs_out[1].vertices[1].position, [1720.0, 100.0]);

        // Pointer remapping for Half-SBS 1920x1080
        assert!((remap_pointer_x_for_stereo(480.0, 1920, StereoMode::HalfSideBySide) - 960.0).abs() < 1e-6);
        assert!((remap_pointer_x_for_stereo(1440.0, 1920, StereoMode::HalfSideBySide) - 960.0).abs() < 1e-6);

        // Off / Anaglyph / Interlaced pass through unchanged
        for mode in [StereoMode::Off, StereoMode::Anaglyph, StereoMode::Interlaced] {
            let untouched = expand_overlay_meshes_for_stereo(
                vec![sample_mesh([100, 50, 500, 400], [100.0, 500.0], [50.0, 400.0])],
                1920,
                1080,
                mode,
            );
            assert_eq!(untouched.len(), 1);
            assert_eq!(untouched[0].clip, [100, 50, 500, 400]);
            assert!((remap_pointer_x_for_stereo(1234.0, 1920, mode) - 1234.0).abs() < 1e-6);
        }
    }

    /// Renders a real KIU Parchment Settings menu (with the 0..=300% 3D Depth slider
    /// set to 200% + Side by Side) and an Achievement Toast through `expand_overlay_meshes_for_stereo`
    /// onto a 3840x1200 Full SBS PNG (written to `ZAKURO_SBS_VERIFY_PNG`) and verifies
    /// Left [0..1920] and Right [1920..3840] halves are pixel-identical.
    #[test]
    #[ignore]
    fn render_sbs_menu_verification_png() {
        let out_path = std::env::var("ZAKURO_SBS_VERIFY_PNG")
            .expect("set ZAKURO_SBS_VERIFY_PNG to output PNG path");
        let (w, h) = (3840u32, 1200u32);
        let half = w / 2;

        let ctx = egui::Context::default();
        ctx.set_fonts(fonts(Vec::new()));
        let mut menus = crate::menus::Menus::default();
        menus.kiu_mode = true;
        menus.options_open = true;
        menus.settings_tab = crate::menus::SettingsTab::Graphics;
        menus.toast = Some(("3D Depth set to 200% — Full SBS Active".to_owned(), std::time::Instant::now()));
        let mut settings = crate::settings::Settings::default();
        settings.stereo = crate::settings::Stereo3d::SideBySide;
        settings.depth_3d = 200;
        let mut hud_preview = crate::hud_preview::HudPreviewCache::default();

        // Run 2 frames so egui finishes initial font atlas + layout settlement cleanly.
        let mut textures_map: std::collections::HashMap<u64, (u32, u32, Vec<u8>)> = std::collections::HashMap::new();
        let mut final_meshes = Vec::new();
        for step in 0..2 {
            let mut input = egui::RawInput::default();
            input.time = Some(step as f64 * 0.05);
            input.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(half as f32, h as f32),
            ));
            let mut output = ctx.run_ui(input, |ui| {
                let _ = menus.options(ui.ctx(), &mut settings, None, &mut hud_preview);
                menus.draw_toast(ui.ctx());
            });
            for (id, deltas) in std::mem::take(&mut output.textures_delta.set) {
                let tid = texture(id);
                for delta in deltas {
                    let egui::ImageData::Color(img) = &delta.image;
                    let tw = img.width() as u32;
                    let th = img.height() as u32;
                    let rgba: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                    match delta.pos {
                        None => {
                            textures_map.insert(tid, (tw, th, rgba));
                        }
                        Some([ox, oy]) => {
                            if let Some((ew, _, buf)) = textures_map.get_mut(&tid) {
                                for row in 0..th {
                                    let dst_off = (((oy as u32 + row) * *ew + ox as u32) * 4) as usize;
                                    let src_off = (row * tw * 4) as usize;
                                    let len = (tw * 4) as usize;
                                    buf[dst_off..dst_off + len].copy_from_slice(&rgba[src_off..src_off + len]);
                                }
                            }
                        }
                    }
                }
            }
            output.textures_delta.clear();
            if step == 1 {
                let ppp = output.pixels_per_point;
                let base_meshes: Vec<OverlayMesh> = ctx
                    .tessellate(output.shapes, ppp)
                    .into_iter()
                    .filter_map(|clipped| {
                        let Primitive::Mesh(mesh) = clipped.primitive else { return None };
                        let rect = clipped.clip_rect;
                        let pixel = |v: f32, most: u32| ((v * ppp).round().max(0.0) as u32).min(most);
                        Some(OverlayMesh {
                            texture: texture(mesh.texture_id),
                            clip: [
                                pixel(rect.min.x, half),
                                pixel(rect.min.y, h),
                                pixel(rect.max.x, half),
                                pixel(rect.max.y, h),
                            ],
                            vertices: mesh
                                .vertices
                                .iter()
                                .map(|v| OverlayVertex {
                                    position: [v.pos.x * ppp, v.pos.y * ppp],
                                    uv: [v.uv.x, v.uv.y],
                                    color: v.color.to_array(),
                                })
                                .collect(),
                            indices: mesh.indices,
                        })
                    })
                    .collect();
                final_meshes = expand_overlay_meshes_for_stereo(base_meshes, w, h, StereoMode::SideBySide);
            }
        }
        assert!(!final_meshes.is_empty(), "expected non-empty SBS overlay meshes");

        // Software-rasterize the exact OverlayMesh list into a 3840x1200 RGBA canvas.
        let mut fb = vec![0u8; (w * h * 4) as usize];
        for px in fb.chunks_exact_mut(4) {
            px.copy_from_slice(&[22, 26, 36, 255]);
        }
        let sample = |tex: &(u32, u32, Vec<u8>), u: f32, v: f32| -> [f32; 4] {
            let (tw, th, data) = tex;
            let fx = (u.clamp(0.0, 1.0) * (*tw as f32 - 1.0)).max(0.0);
            let fy = (v.clamp(0.0, 1.0) * (*th as f32 - 1.0)).max(0.0);
            let x0 = (fx.floor() as u32).min(tw - 1);
            let y0 = (fy.floor() as u32).min(th - 1);
            let x1 = (x0 + 1).min(tw - 1);
            let y1 = (y0 + 1).min(th - 1);
            let tx = fx - x0 as f32;
            let ty = fy - y0 as f32;
            let get = |x: u32, y: u32| {
                let i = ((y * *tw + x) * 4) as usize;
                [data[i] as f32 / 255.0, data[i + 1] as f32 / 255.0, data[i + 2] as f32 / 255.0, data[i + 3] as f32 / 255.0]
            };
            let c00 = get(x0, y0);
            let c10 = get(x1, y0);
            let c01 = get(x0, y1);
            let c11 = get(x1, y1);
            std::array::from_fn(|k| {
                let a = c00[k] * (1.0 - tx) + c10[k] * tx;
                let b = c01[k] * (1.0 - tx) + c11[k] * tx;
                a * (1.0 - ty) + b * ty
            })
        };
        for mesh in &final_meshes {
            let Some(tex) = textures_map.get(&mesh.texture) else { continue };
            let [cx0, cy0, cx1, cy1] = mesh.clip;
            let (cx1, cy1) = (cx1.min(w), cy1.min(h));
            if cx0 >= cx1 || cy0 >= cy1 {
                continue;
            }
            for tri in mesh.indices.chunks_exact(3) {
                let v0 = mesh.vertices[tri[0] as usize];
                let v1 = mesh.vertices[tri[1] as usize];
                let v2 = mesh.vertices[tri[2] as usize];
                let min_x = (v0.position[0].min(v1.position[0]).min(v2.position[0]).floor().max(cx0 as f32)) as u32;
                let max_x = (v0.position[0].max(v1.position[0]).max(v2.position[0]).ceil().min(cx1 as f32)) as u32;
                let min_y = (v0.position[1].min(v1.position[1]).min(v2.position[1]).floor().max(cy0 as f32)) as u32;
                let max_y = (v0.position[1].max(v1.position[1]).max(v2.position[1]).ceil().min(cy1 as f32)) as u32;
                let edge = |a: [f32; 2], b: [f32; 2], p: [f32; 2]| (p[0] - a[0]) * (b[1] - a[1]) - (p[1] - a[1]) * (b[0] - a[0]);
                let area = edge(v0.position, v1.position, v2.position);
                if area.abs() < 1e-5 {
                    continue;
                }
                let is_top_left = |a: [f32; 2], b: [f32; 2]| {
                    (b[1] == a[1] && b[0] < a[0]) || b[1] > a[1]
                };
                let (e0_tl, e1_tl, e2_tl) = if area > 0.0 {
                    (is_top_left(v1.position, v2.position), is_top_left(v2.position, v0.position), is_top_left(v0.position, v1.position))
                } else {
                    (is_top_left(v2.position, v1.position), is_top_left(v0.position, v2.position), is_top_left(v1.position, v0.position))
                };
                let inv_area = 1.0 / area;
                for y in min_y..max_y {
                    for x in min_x..max_x {
                        let p = [x as f32 + 0.5, y as f32 + 0.5];
                        let w0 = edge(v1.position, v2.position, p) * inv_area;
                        let w1 = edge(v2.position, v0.position, p) * inv_area;
                        let w2 = edge(v0.position, v1.position, p) * inv_area;
                        let inside = (w0 > 0.0 || (w0 == 0.0 && e0_tl))
                            && (w1 > 0.0 || (w1 == 0.0 && e1_tl))
                            && (w2 > 0.0 || (w2 == 0.0 && e2_tl));
                        if inside {
                            let u = w0 * v0.uv[0] + w1 * v1.uv[0] + w2 * v2.uv[0];
                            let v = w0 * v0.uv[1] + w1 * v1.uv[1] + w2 * v2.uv[1];
                            let tc = sample(tex, u, v);
                            let vc: [f32; 4] = std::array::from_fn(|k| {
                                (w0 * v0.color[k] as f32 + w1 * v1.color[k] as f32 + w2 * v2.color[k] as f32) / 255.0
                            });
                            let src = [vc[0] * tc[0], vc[1] * tc[1], vc[2] * tc[2], vc[3] * tc[3]];
                            let dst_i = ((y * w + x) * 4) as usize;
                            let inv_a = 1.0 - src[3];
                            for k in 0..3 {
                                let dst = fb[dst_i + k] as f32 / 255.0;
                                fb[dst_i + k] = ((src[k] + dst * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                            }
                            fb[dst_i + 3] = 255;
                        }
                    }
                }
            }
        }

        // Verify Left half [0..1920] and Right half [1920..3840] match across every pixel!
        let mut non_bg = 0usize;
        for y in 0..h {
            for x in 0..half {
                let li = ((y * w + x) * 4) as usize;
                let ri = ((y * w + x + half) * 4) as usize;
                for c in 0..4 {
                    let diff = fb[li + c].abs_diff(fb[ri + c]);
                    assert!(
                        diff <= 1,
                        "SBS mismatch at ({x}, {y}) ch {c}: left={:?}, right={:?}",
                        &fb[li..li + 4],
                        &fb[ri..ri + 4]
                    );
                }
                if fb[li] != 22 || fb[li + 1] != 26 || fb[li + 2] != 36 {
                    non_bg += 1;
                }
            }
        }
        assert!(non_bg > 200_000, "expected full parchment settings menu rendered, got {non_bg} px");

        let out = std::path::Path::new(&out_path);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let img = image::RgbaImage::from_raw(w, h, fb).unwrap();
        img.save(out).expect("save SBS menu PNG");
    }

    #[test]
    fn desktop_adaptive_ui_zoom_scales_across_monitors_and_tvs() {
        let approx = |a: f32, b: f32| (a - b).abs() < 1e-3;

        // 720p reference stays 1.0x
        assert!(approx(adaptive_ui_zoom_for_dimensions(1280, 720, 1.0, false), 1.0));
        // 1080p monitor / TV -> 1.5x
        assert!(approx(adaptive_ui_zoom_for_dimensions(1920, 1080, 1.0, false), 1.5));
        // 1440p monitor / TV -> 2.0x
        assert!(approx(adaptive_ui_zoom_for_dimensions(2560, 1440, 1.0, false), 2.0));
        // 4K TV at 100%, 150%, 200%, 300% OS DPI -> always effective ppp = 3.0 (never double-scales!)
        for sf in [1.0_f32, 1.5, 2.0, 3.0] {
            let zoom = adaptive_ui_zoom_for_dimensions(3840, 2160, sf, false);
            assert!(
                approx(zoom * sf, 3.0),
                "4K @ {sf}x DPI: zoom={zoom}, effective ppp={}",
                zoom * sf
            );
        }
        // Ultrawide 3440x1440 is bounded by height (2.0x) so menus never clip vertically
        assert!(approx(adaptive_ui_zoom_for_dimensions(3440, 1440, 1.0, false), 2.0));
        // Side-by-side 3D splits width per eye (3840x1200 -> 1920x1200 eye -> 1.5x)
        assert!(approx(adaptive_ui_zoom_from_raw(3840, 1200, 1.0, StereoMode::SideBySide), 1.5));
        // Small desktop window clamps cleanly at 0.70x floor
        assert!(approx(adaptive_ui_zoom_for_dimensions(640, 360, 1.0, false), 0.70));
        // 8K caps effective pixels_per_point at 4.5 to keep font atlas safe
        let z8k = adaptive_ui_zoom_for_dimensions(7680, 4320, 1.0, false);
        assert!(approx(z8k, 4.5));
        // Android mobile retains its <= 1.0 gentle shrink formula
        assert!(approx(adaptive_ui_zoom_for_dimensions(2400, 1080, 3.0, true), 360.0 / 540.0));
    }
}
