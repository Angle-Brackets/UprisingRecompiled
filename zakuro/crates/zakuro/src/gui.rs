//! egui, fed the window's events and turned into an overlay the presenters
//! draw over the screens.

use egui::epaint::Primitive;
use egui::{TextureId, ViewportId};
use winit::event::WindowEvent;
use winit::window::Window;

use zakuro_gpu::{Overlay, OverlayMesh, OverlayTexture, OverlayVertex};

pub struct Gui {
    pub ctx: egui::Context,
    state: egui_winit::State,
    pad_focus: crate::pad_nav::PadFocusState,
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
        Gui { ctx, state, pad_focus: crate::pad_nav::PadFocusState::default() }
    }

    /// Current effective pixels-per-point (native DPI scale × adaptive UI zoom).
    pub fn pixels_per_point(&self) -> f32 {
        self.ctx.pixels_per_point()
    }

    /// hands egui an event, true when it wants it for itself.
    pub fn event(&mut self, window: &Window, event: &WindowEvent) -> bool {
        if matches!(
            event,
            WindowEvent::MouseInput { state: winit::event::ElementState::Pressed, .. }
        ) {
            self.pad_focus.set_focus_visible(false);
        }
        self.state.on_window_event(window, event).consumed
    }

    /// whether any egui popup (such as a ComboBox dropdown) is currently open.
    pub fn any_popup_open(&self) -> bool {
        egui::Popup::is_any_open(&self.ctx)
    }

    /// queues synthetic navigation events from the controller navigator for the next frame.
    pub fn queue_pad_events(&mut self, events: impl IntoIterator<Item = egui::Event>) {
        self.pad_focus.queue_events(events);
    }

    /// toggles visibility of the controller focus highlight ring.
    pub fn set_pad_focus_visible(&mut self, visible: bool) {
        self.pad_focus.set_focus_visible(visible);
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

    pub fn wants_pointer(&self) -> bool {
        self.ctx.egui_wants_pointer_input()
    }

    /// runs the interface for a frame and returns what to draw.
    pub fn frame(&mut self, window: &Window, mut ui: impl FnMut(&mut egui::Ui)) -> Overlay {
        let zoom = adaptive_ui_zoom(window);
        if (self.ctx.zoom_factor() - zoom).abs() > 0.005 {
            self.ctx.set_zoom_factor(zoom);
        }
        let mut input = self.state.take_egui_input(window);
        self.pad_focus.inject_into_raw_input(&self.ctx, &mut input);
        let pad_focus = &mut self.pad_focus;
        let mut output = self.ctx.run_ui(input, |frame_ui| {
            ui(frame_ui);
            pad_focus.post_frame(frame_ui.ctx());
        });
        self.state.handle_platform_output(window, output.platform_output);
        let pixels_per_point = output.pixels_per_point;
        let size = window.inner_size();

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
                        pixel(rect.min.x, size.width),
                        pixel(rect.min.y, size.height),
                        pixel(rect.max.x, size.width),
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
        let free = std::mem::take(&mut output.textures_delta.free).into_iter().map(texture).collect();
        Overlay { textures, meshes, free }
    }
}

/// Computes a gentle UI zoom factor on short mobile screens so menus, tabs,
/// and the Pause sheet stay readable without clipping off the top/bottom.
pub fn adaptive_ui_zoom(window: &Window) -> f32 {
    #[cfg(target_os = "android")]
    {
        let sf = window.scale_factor().max(1.0) as f32;
        let size = window.inner_size();
        let logical_w = size.width as f32 / sf;
        let logical_h = size.height as f32 / sf;
        if logical_w <= 0.0 || logical_h <= 0.0 {
            return 1.0;
        }
        let z_h = (logical_h / 540.0).clamp(0.62, 1.0);
        let z_w = (logical_w / 460.0).clamp(0.62, 1.0);
        z_h.min(z_w)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = window;
        1.0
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
}
