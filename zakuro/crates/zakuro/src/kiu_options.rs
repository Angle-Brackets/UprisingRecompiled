//! Unified Kid Icarus: Uprising parchment settings page with smooth page-navigation
//! transitions and category tabs (Graphics, Audio & Window, Controls, Controller, System).

use egui::{pos2, vec2, Color32, CornerRadius, FontId, Margin, RichText, Sense, Shape, Stroke, Ui};

use crate::gamepad::{button_label, GamepadSnapshot};
use crate::menus::{
    bind_name, heavy_title, parchment_button, parchment_frame, smootherstep, vine, Action, Menus, SettingsTab,
    CONTROLS_HINT_ENABLED, INK, PAPER, PAPER_LINE, PAPER_SHADOW, RED,
};
use crate::settings::{
    ButtonLabels, CameraPanMode, CameraSource, Filter, FpsLimit, KeyBind, Keys, Language, MouseBind, PadButtons,
    Renderer, Screens, Settings, SprintMode, Stereo3d, TopShape, WindowMode,
};

/// Parchment inner margin around the unified settings page.
const MARGIN: i8 = 18;
const MUTED_INK: Color32 = Color32::from_rgb(84, 74, 66);

impl Menus {
    /// Unified Kid Icarus parchment settings page with animated horizontal slide navigation.
    /// Shown whenever `options_open` is true, or in KIU mode whenever `settings_open` is true
    /// (and during the brief slide-out transition after closing).
    pub fn options(&mut self, ctx: &egui::Context, settings: &mut Settings, pad_snapshot: Option<&GamepadSnapshot>) -> Vec<Action> {
        let mut actions = Vec::new();
        let eased = self.step_settings_anim(ctx);
        let vis = ((eased - 0.35) / 0.65).clamp(0.0, 1.0);
        if vis <= 0.01 {
            if !self.parchment_settings_target() {
                self.rebinding = None;
                self.rebinding_pad = None;
            }
            return actions;
        }

        let before = settings.clone();
        let screen = ctx.content_rect();
        let outer_pad = 32.0_f32;
        let width = (screen.width() - outer_pad).clamp(320.0, 660.0);
        let max_height = (screen.height() - outer_pad).clamp(240.0, 610.0);
        let slide = (screen.width() * 0.24).clamp(120.0, 300.0);
        let offset_x = slide * (1.0 - eased);
        let frame = parchment_frame(MARGIN, vis);

        let mut close_requested = false;

        egui::Window::new("Settings")
            .id(egui::Id::new("kiu options"))
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .interactable(vis >= 0.95)
            .anchor(egui::Align2::CENTER_CENTER, vec2(offset_x, 0.0))
            .frame(frame)
            .min_width(width)
            .max_width(width)
            .max_height(max_height)
            .show(ctx, |ui| {
                ui.multiply_opacity(vis);
                paper(ui.visuals_mut());
                ui.set_width(width - 2.0 * MARGIN as f32);

                let (title, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                heavy_title(ui.painter(), "SETTINGS", title.center().x, title.min.y, 1.0);
                ui.add_space(6.0);

                // Category tab bar (centered row on desktop, wraps cleanly on narrow screens).
                self.draw_tab_bar(ui);
                ui.add_space(10.0);

                // Scrollable tab content sized to leave room for header + pinned footer.
                let scroll_max_h = (max_height - 215.0).max(110.0);
                let scroll_min_h = scroll_max_h.min(340.0);
                let tab_eased = smootherstep(self.tab_anim);
                let tab_alpha = (0.35 + 0.65 * tab_eased).clamp(0.0, 1.0);
                let tab_shift = ((1.0 - tab_eased) * 14.0 * self.tab_dir).clamp(-14.0, 14.0);

                egui::ScrollArea::vertical()
                    .id_salt(("kiu_settings_scroll", self.settings_tab.index()))
                    .min_scrolled_height(scroll_min_h)
                    .max_height(scroll_max_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.multiply_opacity(tab_alpha);
                        let content_w = (ui.available_width() - 8.0).max(240.0);
                        ui.horizontal(|ui| {
                            if tab_shift > 0.25 {
                                ui.add_space(tab_shift);
                            }
                            ui.vertical(|ui| {
                                ui.set_width((content_w - tab_shift.abs()).max(220.0));
                                match self.settings_tab {
                                    SettingsTab::Graphics => tab_graphics(ui, self, settings, &mut actions),
                                    SettingsTab::AudioWindow => tab_audio_window(ui, settings, &mut actions),
                                    SettingsTab::Controls => tab_controls(ui, self, settings),
                                    SettingsTab::Controller => tab_controller(ui, self, settings, pad_snapshot, &mut actions),
                                    SettingsTab::Mods => tab_mods(ui, self, settings, &mut actions),
                                    SettingsTab::System => tab_system(ui, self, settings, &mut actions),
                                }
                                ui.add_space(6.0);
                            });
                        });
                    });

                ui.add_space(10.0);
                // Subtle parchment rule above pinned Back bar.
                let (rule_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 2.0), Sense::hover());
                ui.painter().line_segment(
                    [pos2(rule_rect.min.x + 8.0, rule_rect.center().y), pos2(rule_rect.max.x - 8.0, rule_rect.center().y)],
                    Stroke::new(1.0, PAPER_SHADOW),
                );
                ui.add_space(10.0);

                // Pinned bottom Back button, centered.
                let back_w = 148.0_f32;
                let back_lead = ((ui.available_width() - back_w) * 0.5).max(0.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(back_lead);
                    if parchment_button(ui, "← Back", vec2(back_w, 32.0), false).clicked() {
                        close_requested = true;
                    }
                });
                ui.add_space(10.0);

                footer(ui, "Esc goes back. Changes save automatically.", vis);

                // Decorative black vines in the parchment's top corners.
                let edge = ui.min_rect().expand(MARGIN as f32);
                let painter = ui.painter().with_clip_rect(ctx.content_rect());
                vine(&painter, edge.min + vec2(7.0, 7.0), vec2(1.0, 0.0), vec2(0.0, 1.0), 36.0);
                vine(&painter, pos2(edge.max.x - 7.0, edge.min.y + 7.0), vec2(-1.0, 0.0), vec2(0.0, 1.0), 36.0);
            });

        if close_requested {
            self.options_open = false;
            self.settings_open = false;
            self.rebinding = None;
            self.rebinding_pad = None;
        }
        if *settings != before {
            actions.push(Action::Settings);
        }
        actions
    }

    fn draw_tab_bar(&mut self, ui: &mut Ui) {
        let gap = 8.0_f32;
        let widths = [88.0_f32, 126.0, 88.0, 98.0, 74.0, 82.0];
        let total_row_w: f32 = widths.iter().sum::<f32>() + gap * (widths.len() as f32 - 1.0);
        let avail = ui.available_width();

        if avail >= total_row_w {
            let lead = (avail - total_row_w) * 0.5;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(lead);
                for (i, (&tab, &w)) in SettingsTab::ALL.iter().zip(&widths).enumerate() {
                    if i > 0 {
                        ui.add_space(gap);
                    }
                    let active = self.settings_tab == tab;
                    if parchment_button(ui, tab.label(), vec2(w, 30.0), active).clicked() && !active {
                        self.tab_dir = if tab.index() >= self.settings_tab.index() { 1.0 } else { -1.0 };
                        self.settings_tab = tab;
                        self.tab_anim = 0.0;
                        self.rebinding = None;
                        self.rebinding_pad = None;
                    }
                }
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (&tab, &w) in SettingsTab::ALL.iter().zip(&widths) {
                    let active = self.settings_tab == tab;
                    let compact_w = w.min(avail * 0.46);
                    if parchment_button(ui, tab.label(), vec2(compact_w, 28.0), active).clicked() && !active {
                        self.tab_dir = if tab.index() >= self.settings_tab.index() { 1.0 } else { -1.0 };
                        self.settings_tab = tab;
                        self.tab_anim = 0.0;
                        self.rebinding = None;
                        self.rebinding_pad = None;
                    }
                }
            });
        }
    }
}

fn label_col_width(ui: &Ui) -> f32 {
    (ui.available_width() * 0.36).clamp(116.0, 195.0)
}

fn combo_width(ui: &Ui) -> f32 {
    (ui.available_width() - label_col_width(ui) - 24.0).clamp(150.0, 320.0)
}

fn tab_graphics(ui: &mut Ui, menus: &Menus, settings: &mut Settings, actions: &mut Vec<Action>) {
    let col_w = label_col_width(ui);
    let cw = combo_width(ui);

    plate(ui, "RENDERING");
    egui::Grid::new("kiu_gfx_render")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            row(ui, "Backend", "Graphics API used to present frames. Takes effect on next launch.", |ui| {
                egui::ComboBox::from_id_salt("kiu_renderer")
                    .width(cw)
                    .selected_text(match settings.renderer {
                        Renderer::Vulkan => "Vulkan",
                        Renderer::OpenGl => "OpenGL",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut settings.renderer, Renderer::Vulkan, "Vulkan");
                        ui.selectable_value(&mut settings.renderer, Renderer::OpenGl, "OpenGL");
                    })
                    .response
            });
            row(ui, "Hardware 3D rasterizer", "Draw 3D scenes on your desktop GPU instead of the software rasterizer.", |ui| {
                ui.checkbox(&mut settings.hardware_rasterizer, "")
            });
            let gpu = settings.hardware_rasterizer;
            row(ui, "Internal resolution", "Internal 3D rendering resolution (changes live; up to 16x = 6400x3840).", |ui| {
                ui.add_enabled(
                    gpu,
                    egui::Slider::new(&mut settings.resolution, 1..=zakuro_gpu::MAX_SCALE).custom_formatter(|v, _| {
                        let s = v.round() as u32;
                        format!("{s}x ({}p)", s * 240)
                    }),
                )
            });
            let af_label = |v: u32| if v <= 1 { "Off".to_owned() } else { format!("{v}x") };
            row(ui, "Anisotropic filtering", "Sharpens 3D textures viewed at shallow angles with negligible cost on desktop GPUs.", |ui| {
                ui.add_enabled_ui(gpu && settings.renderer == Renderer::Vulkan, |ui| {
                    egui::ComboBox::from_id_salt("kiu_af")
                        .width(cw)
                        .selected_text(af_label(settings.anisotropy))
                        .show_ui(ui, |ui| {
                            for level in [1u32, 2, 4, 8, 16] {
                                ui.selectable_value(&mut settings.anisotropy, level, af_label(level));
                            }
                        });
                })
                .response
            });
            row(ui, "FPS limit", "Target frame rate. Game speed & audio stay 1x; above 60 FPS, Frame interpolation renders smooth intermediate 3D frames (disable VSync to exceed monitor Hz).", |ui| {
                egui::ComboBox::from_id_salt("kiu_fps_limit")
                    .width(cw)
                    .selected_text(settings.fps_limit.name())
                    .show_ui(ui, |ui| {
                        for limit in FpsLimit::ALL {
                            ui.selectable_value(&mut settings.fps_limit, limit, limit.name());
                        }
                    })
                    .response
            });
            let interpolates = gpu && settings.renderer == Renderer::Vulkan && settings.fps_limit != FpsLimit::Fps30;
            row(ui, "Frame interpolation", "Interpolates 3D motion between Kid Icarus's 30 fps frames to match your FPS limit (60, 90, 120, 144, 165, 240, or Uncapped). Requires GPU + Vulkan.", |ui| {
                ui.add_enabled(interpolates, egui::Checkbox::without_text(&mut settings.frame_interpolation))
            });
            row(ui, "VSync", "Syncs frames to display refresh. Disable for lowest mouse-aim latency or uncapped FPS above your monitor's refresh rate.", |ui| {
                ui.checkbox(&mut settings.vsync, "")
            });
            row(ui, "Texture packs", "Load custom HD texture packs (updates live). Manage packs & RomFS mods in Settings -> Mods.", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.add_enabled(gpu, egui::Checkbox::without_text(&mut settings.texture_packs));
                    if parchment_button(ui, "Manage Mods ->", vec2(126.0, 24.0), false).clicked() {
                        actions.push(Action::OpenModsTab);
                    }
                    if settings.texture_packs && menus.mods.active_texture_count > 0 {
                        ui.label(
                            RichText::new(format!("{} textures", menus.mods.active_texture_count))
                                .small()
                                .color(MUTED_INK),
                        );
                    }
                })
                .response
            });
        });

    ui.add_space(12.0);
    plate(ui, "DISPLAY");
    egui::Grid::new("kiu_gfx_display")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            row(ui, "Window mode", "Windowed, Windowed Borderless (instant Alt+Tab), or Fullscreen. Press F11 or Alt+Enter anytime to toggle.", |ui| {
                egui::ComboBox::from_id_salt("kiu_window_mode")
                    .width(cw)
                    .selected_text(settings.window_mode.name())
                    .show_ui(ui, |ui| {
                        for mode in WindowMode::ALL {
                            if ui.selectable_value(&mut settings.window_mode, mode, mode.name()).clicked() {
                                settings.fullscreen = mode.is_fullscreen_like();
                            }
                        }
                    })
                    .response
            });
            row(ui, "Aspect ratio", "Native 3D widescreen projection with crisp unstretched HUD, reticles, and portraits. Updates live without restarting.", |ui| {
                egui::ComboBox::from_id_salt("kiu_top_shape")
                    .width(cw)
                    .selected_text(settings.top_shape.name())
                    .show_ui(ui, |ui| {
                        for shape in TopShape::ALL {
                            ui.selectable_value(&mut settings.top_shape, shape, shape.name());
                        }
                    })
                    .response
            });
            row(ui, "HUD scale", "Scales health bar, score, powers, and pickup cards in battle (50%-150%).", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.hud_scale, 0.5..=1.5)
                        .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                )
            });
            row(ui, "Reticle scale", "Scales targeting reticle size in battle (50%-150%).", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.reticle_scale, 0.5..=1.5)
                        .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                )
            });
            row(ui, "Screen layout", "How the dual screens are arranged. Press F9 while playing to cycle, F10 to swap.", |ui| {
                egui::ComboBox::from_id_salt("kiu_screens")
                    .width(cw)
                    .selected_text(settings.layout.name())
                    .show_ui(ui, |ui| {
                        for layout in Screens::ALL {
                            ui.selectable_value(&mut settings.layout, layout, layout.name());
                        }
                    })
                    .response
            });
            row(ui, "Upscaling filter", "How screen pixels are filtered when scaled to your window.", |ui| {
                egui::ComboBox::from_id_salt("kiu_filter")
                    .width(cw)
                    .selected_text(settings.filter.name())
                    .show_ui(ui, |ui| {
                        for filter in Filter::ALL {
                            ui.selectable_value(&mut settings.filter, filter, filter.name());
                        }
                    })
                    .response
            });
            row(ui, "Window scale", "Default window size multiplier.", |ui| {
                ui.add(egui::Slider::new(&mut settings.scale, 1..=9))
            });
            row(ui, "Whole pixels only", "Scale by integer multiples only, adding clean borders when needed.", |ui| {
                ui.checkbox(&mut settings.integer_scale, "")
            });
        });

    ui.add_space(12.0);
    plate(ui, "STEREOSCOPIC 3D");
    egui::Grid::new("kiu_gfx_3d")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            row(ui, "3D mode", "Stereoscopic 3D output mode for glasses, 3D displays, or headsets.", |ui| {
                egui::ComboBox::from_id_salt("kiu_3d")
                    .width(cw)
                    .selected_text(settings.stereo.name())
                    .show_ui(ui, |ui| {
                        for stereo in Stereo3d::ALL {
                            ui.selectable_value(&mut settings.stereo, stereo, stereo.name());
                        }
                    })
                    .response
            });
            let stereo = settings.stereo != Stereo3d::Off;
            row(ui, "3D depth", "Stereoscopic depth slider intensity.", |ui| {
                ui.add_enabled(stereo, egui::Slider::new(&mut settings.depth_3d, 0..=100).suffix("%"))
            });
            row(ui, "Swap eyes", "Swap left and right eye views.", |ui| {
                ui.add_enabled(stereo, egui::Checkbox::without_text(&mut settings.swap_eyes))
            });
        });

    ui.add_space(6.0);
    ui.label(
        RichText::new("F9 cycles layouts in-game, F10 swaps single-screen view. Backend changes apply on next launch.")
            .small()
            .color(MUTED_INK),
    );
}

fn tab_audio_window(ui: &mut Ui, settings: &mut Settings, actions: &mut Vec<Action>) {
    let col_w = label_col_width(ui);
    let cw = combo_width(ui);

    plate(ui, "SOUND");
    egui::Grid::new("kiu_sound")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            row(ui, "Master volume", "Overall game audio volume.", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.volume, 0.0..=1.0)
                        .custom_formatter(|value, _| format!("{:.0}%", value * 100.0)),
                )
            });
            row(ui, "Mute", "Silence all game audio.", |ui| ui.checkbox(&mut settings.mute, ""));
        });

    ui.add_space(12.0);
    plate(ui, "WINDOW & OVERLAY");
    egui::Grid::new("kiu_window")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            row(ui, "Window mode", "Choose Windowed, Windowed Borderless, or Fullscreen (F11 / Alt+Enter toggles anytime).", |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    egui::ComboBox::from_id_salt("kiu_audio_window_mode")
                        .width((cw - 96.0).max(130.0))
                        .selected_text(settings.window_mode.name())
                        .show_ui(ui, |ui| {
                            for mode in WindowMode::ALL {
                                if ui.selectable_value(&mut settings.window_mode, mode, mode.name()).clicked() {
                                    settings.fullscreen = mode.is_fullscreen_like();
                                }
                            }
                        });
                    let toggle_label = if settings.window_mode.is_fullscreen_like() { "Windowed" } else { "Fullscreen" };
                    if parchment_button(ui, toggle_label, vec2(88.0, 26.0), false).clicked() {
                        actions.push(Action::Fullscreen);
                    }
                })
                .response
            });
            row(ui, "Pause in background", "Pause automatically when another window takes focus (disabled in multiplayer).", |ui| {
                ui.checkbox(&mut settings.pause_unfocused, "")
            });
            row(ui, "Recapture mouse", "Restore active mouse-aim mode when returning focus to the game window.", |ui| {
                ui.checkbox(&mut settings.recapture_mouse, "")
            });
            row(ui, "Discord status", "Show your live chapter, battle phase (Air / Land / Vehicle), or menu activity on Discord.", |ui| {
                ui.checkbox(&mut settings.discord_presence, "")
            });
            row(ui, "Show frame rate", "Display the live FPS counter in the top-left corner.", |ui| {
                ui.checkbox(&mut settings.show_fps, "")
            });
            if CONTROLS_HINT_ENABLED {
                row(ui, "Show controls panel", "Show the parchment controls guide beside the screens when space allows.", |ui| {
                    ui.checkbox(&mut settings.show_controls, "")
                });
            }
        });
}

fn tab_controls(ui: &mut Ui, menus: &mut Menus, settings: &mut Settings) {
    let col_w = label_col_width(ui);
    let cw = combo_width(ui);

    // Quick-reference banner for fixed mouse & utility shortcuts (mirrors Controller tab's top banner).
    egui::Frame::new()
        .fill(PAPER_LINE)
        .stroke(Stroke::new(1.2, PAPER_SHADOW))
        .corner_radius(6)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Mouse & Fixed Shortcuts").strong().color(INK));
            ui.add_space(2.0);
            ui.label(
                RichText::new("Mouse Move = Aim / Turn · Scroll = Cycle Powers (all mouse buttons & scroll wheel are rebindable below)")
                    .small()
                    .color(MUTED_INK),
            );
            let move_tip = if settings.sprint_mode.is_dedicated() {
                format!(
                    "{} = Sprint / Dodge (On Foot) · H = Hide Pause Bottom · 1 / 2 / 3 = Aim Mode · Tab = Fast Forward · F9 = Cycle Layout · F11 = Fullscreen · Esc = Menu",
                    bind_name(settings.keys.sprint)
                )
            } else {
                "Shift = Walk · H = Hide Pause Bottom · 1 / 2 / 3 = Aim Mode · Tab = Fast Forward · F9 = Cycle Layout · F11 = Fullscreen · Esc = Menu".to_owned()
            };
            ui.label(RichText::new(move_tip).small().color(MUTED_INK));
        });

    ui.add_space(10.0);
    plate(ui, "MOUSE AIM");
    egui::Grid::new("kiu_mouse_aim")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            row(ui, "Aim speed (Air battles)", "Reticle sensitivity in air battles.", |ui| {
                ui.add(egui::Slider::new(&mut settings.air_aim_speed, 0.1..=3.0))
            });
            row(ui, "Aim speed (Land battles)", "Camera turn sensitivity in land battles.", |ui| {
                ui.add(egui::Slider::new(&mut settings.land_aim_speed, 0.1..=5.0))
            });
            row(ui, "Invert Air aim", "Invert horizontal or vertical mouse aim in air battles.", |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let r1 = ui.checkbox(&mut settings.invert_air_aim_x, "Horizontal");
                    let r2 = ui.checkbox(&mut settings.invert_air_aim_y, "Vertical");
                    r1.union(r2)
                })
                .inner
            });
            row(ui, "Invert Land aim", "Invert horizontal or vertical mouse aim in land battles.", |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let r1 = ui.checkbox(&mut settings.invert_land_aim_x, "Horizontal");
                    let r2 = ui.checkbox(&mut settings.invert_land_aim_y, "Vertical");
                    r1.union(r2)
                })
                .inner
            });
            row(ui, "Expanded vertical look (Land)", "Allow looking +10 deg higher and lower on foot (vs original 3DS stylus box limits).", |ui| {
                ui.checkbox(&mut settings.expand_land_pitch, "")
            });
            row(
                ui,
                "Camera pan mode (Land)",
                "How free camera pan behaves on foot for Mouse & Keyboard: Box Aim lets you aim inside the center box and hold/toggle Free Camera Pan to look freely; Direct Camera moves Pit's camera 1:1 at all times.",
                |ui| {
                    egui::ComboBox::from_id_salt("kiu_kb_cam_mode_combo")
                        .width(cw)
                        .selected_text(settings.land_camera_mode.name())
                        .show_ui(ui, |ui| {
                            for mode in CameraPanMode::ALL {
                                ui.selectable_value(&mut settings.land_camera_mode, mode, mode.name());
                            }
                        })
                        .response
                },
            );
        });

    ui.add_space(12.0);
    plate(ui, "SPRINT & DODGE (ON FOOT)");
    egui::Grid::new("kiu_kb_sprint_mode")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            row(
                ui,
                "Sprint / Dodge mode",
                "Keyboard & Mouse sprint mode (independent of Controller). Classic uses WASD snap. Dedicated Button (Hold / Toggle) disables accidental snap dashes on foot and maps dashing & sprinting to the Sprint / Dodge binding below.",
                |ui| {
                    egui::ComboBox::from_id_salt("kiu_kb_sprint_mode_combo")
                        .width(cw)
                        .selected_text(settings.sprint_mode.name())
                        .show_ui(ui, |ui| {
                            for mode in SprintMode::ALL {
                                ui.selectable_value(&mut settings.sprint_mode, mode, mode.name());
                            }
                        })
                        .response
                },
            );
        });

    let was_rebinding = menus.rebinding;
    let mut rebind_btn_clicked = false;
    let mut pending_lmb_rebind: Option<usize> = None;
    let mut pending_unbind: Option<usize> = None;
    {
        let all = settings.keys.all_mut();
        let mut draw_action_grid = |ui: &mut Ui, id: &str, actions: &[(usize, &str)]| {
            egui::Grid::new(id)
                .num_columns(2)
                .min_col_width(col_w)
                .spacing([16.0, 6.0])
                .show(ui, |ui| {
                    for &(idx, action_name) in actions {
                        ui.label(action_name);
                        let active = menus.rebinding == Some(idx);
                        let bound = *all[idx].1;
                        let text = if active {
                            "Press any key / button...".to_owned()
                        } else {
                            bind_name(bound)
                        };
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if parchment_button(ui, &text, vec2(168.0, 26.0), active).clicked() {
                                rebind_btn_clicked = true;
                                if active {
                                    pending_lmb_rebind = Some(idx);
                                    menus.rebinding = None;
                                } else {
                                    menus.rebinding = Some(idx);
                                    menus.rebinding_pad = None;
                                }
                            }
                            if Keys::is_optional(idx) && bound != KeyBind::Unbound {
                                if parchment_button(ui, "×", vec2(28.0, 26.0), false)
                                    .on_hover_text("Clear optional binding (leave unbound)")
                                    .clicked()
                                {
                                    rebind_btn_clicked = true;
                                    pending_unbind = Some(idx);
                                    if menus.rebinding == Some(idx) {
                                        menus.rebinding = None;
                                    }
                                }
                            }
                        });
                        ui.end_row();
                    }
                });
        };

        ui.add_space(12.0);
        plate(ui, "MOVEMENT & COMBAT");
        draw_action_grid(ui, "kiu_kb_combat", &Keys::KIU_COMBAT_ACTIONS);

        ui.add_space(12.0);
        plate(ui, "MENUS & SCREENS");
        draw_action_grid(ui, "kiu_kb_menus", &Keys::KIU_MENU_ACTIONS);

        ui.add_space(10.0);
        egui::CollapsingHeader::new(RichText::new("Extra 3DS Buttons (ZR / C-Stick)").strong().color(INK))
            .id_salt("kiu_kb_extra_header")
            .default_open(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                draw_action_grid(ui, "kiu_kb_extra", &Keys::KIU_EXTRA_ACTIONS);
            });
    }
    if let Some(idx) = pending_lmb_rebind {
        settings.keys.rebind(idx, KeyBind::Mouse(MouseBind::Left));
    }
    if let Some(idx) = pending_unbind {
        settings.keys.rebind(idx, KeyBind::Unbound);
    }

    ui.add_space(10.0);
    let mut reset_clicked = false;
    if parchment_button(ui, "Reset Default Keys", vec2(160.0, 28.0), false).clicked() {
        reset_clicked = true;
        settings.keys = Keys::default();
        menus.rebinding = None;
    }
    // Also bind Left Click if the user left-clicks outside the settings panel while listening,
    // without interfering with sliders, checkboxes, tabs, Reset, or Back inside the panel.
    if let Some(idx) = was_rebinding {
        if menus.rebinding == Some(idx)
            && !rebind_btn_clicked
            && !reset_clicked
            && ui.input(|i| i.pointer.primary_clicked())
            && !ui.ctx().is_pointer_over_egui()
        {
            settings.keys.rebind(idx, KeyBind::Mouse(MouseBind::Left));
            menus.rebinding = None;
        }
    }
    ui.add_space(4.0);
    ui.label(
        RichText::new("Press Esc to cancel. Press any key, mouse button (LMB, RMB, Middle, Mouse 4/5+), or scroll wheel to bind.")
            .small()
            .color(MUTED_INK),
    );
}

fn stick_scope(ui: &mut Ui, tag: &str, stick: (f32, f32), deadzone: f32) {
    let size = 46.0_f32;
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter();
    let center = rect.center();
    let radius = size * 0.5 - 2.0;

    // Outer parchment dial + crosshair.
    painter.circle_filled(center, radius, PAPER);
    painter.circle_stroke(center, radius, Stroke::new(1.3, INK));
    painter.line_segment([pos2(center.x - radius + 3.0, center.y), pos2(center.x + radius - 3.0, center.y)], Stroke::new(0.8, PAPER_SHADOW));
    painter.line_segment([pos2(center.x, center.y - radius + 3.0), pos2(center.x, center.y + radius - 3.0)], Stroke::new(0.8, PAPER_SHADOW));

    // Live deadzone ring.
    let dz_r = (deadzone.clamp(0.03, 0.45) * radius).max(2.0);
    painter.circle_filled(center, dz_r, Color32::from_rgba_unmultiplied(222, 32, 36, 26));
    painter.circle_stroke(center, dz_r, Stroke::new(1.0, Color32::from_rgba_unmultiplied(222, 32, 36, 140)));

    // Tiny corner tag (`L` / `R`).
    let label = painter.layout_no_wrap(tag.to_owned(), FontId::proportional(9.5), MUTED_INK);
    painter.galley(pos2(rect.min.x + 2.0, rect.min.y), label, MUTED_INK);

    // Live stick dot (up is +Y from gilrs -> -Y on screen).
    let mag = stick.0.hypot(stick.1);
    let (sx, sy) = if mag > 1.0 { (stick.0 / mag, stick.1 / mag) } else { stick };
    let dot_pos = center + vec2(sx * (radius - 3.5), -sy * (radius - 3.5));
    let active = mag > deadzone;
    painter.circle_filled(dot_pos, 3.6, if active { RED } else { INK });
    painter.circle_stroke(dot_pos, 3.6, Stroke::new(1.0, Color32::WHITE));
}

fn tab_controller(
    ui: &mut Ui,
    menus: &mut Menus,
    settings: &mut Settings,
    pad_snapshot: Option<&GamepadSnapshot>,
    actions: &mut Vec<Action>,
) {
    let default_snap = GamepadSnapshot::default();
    let snap = pad_snapshot.unwrap_or(&default_snap);
    let effective_style = match settings.pad_labels {
        ButtonLabels::Auto => snap.detected_style,
        other => other,
    };

    if !snap.connected.is_empty() || snap.gyro_device.is_some() {
        // Keep the live stick scopes responsive while a controller is attached.
        ui.ctx().request_repaint();
    }

    // Connected controller banner + live L/R stick & deadzone preview.
    egui::Frame::new()
        .fill(PAPER_LINE)
        .stroke(Stroke::new(1.2, PAPER_SHADOW))
        .corner_radius(6)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        let (dot_rect, _) = ui.allocate_exact_size(vec2(10.0, 14.0), Sense::hover());
                        let any_connected = !snap.connected.is_empty() || snap.gyro_device.is_some();
                        let dot_color = if !any_connected {
                            Color32::from_rgb(154, 142, 130)
                        } else {
                            Color32::from_rgb(44, 142, 74)
                        };
                        ui.painter().circle_filled(dot_rect.center(), 4.2, dot_color);
                        ui.painter().circle_stroke(dot_rect.center(), 4.2, Stroke::new(1.0, INK));
                        let heading = match snap.connected.as_slice() {
                            [] => snap
                                .gyro_device
                                .as_ref()
                                .map(|g| format!("{g} (HID)"))
                                .unwrap_or_else(|| "No controller detected".to_owned()),
                            [one] => one.clone(),
                            [first, rest @ ..] => format!("{first} (+{} more)", rest.len()),
                        };
                        ui.label(RichText::new(heading).strong().color(INK));
                    });
                    ui.add_space(2.0);
                    let status_sub = match &snap.gyro_device {
                        Some(g) => format!("Gyro active ({g}) · Hold R / Y / L3 to pause gyro while ratcheting."),
                        None => "Both triggers (LT/RT) and LB fire in battle. Supports DualSense, DS4, Switch Pro & Steam Deck gyro.".to_owned(),
                    };
                    ui.label(RichText::new(status_sub).small().color(MUTED_INK));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    stick_scope(ui, "R", snap.right_stick, settings.pad_deadzone);
                    ui.add_space(6.0);
                    stick_scope(ui, "L", snap.left_stick, settings.pad_deadzone);
                });
            });
        });

    ui.add_space(10.0);
    plate(ui, "LAYOUT PRESET");
    let presets = [
        ("Default (All Fire)", PadButtons::default()),
        ("Swap RB / RT", PadButtons::swap_r_zr()),
        ("No ZL / ZR", PadButtons::no_secondary_triggers()),
    ];
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        for (name, preset) in presets {
            let active = settings.pad == preset;
            if parchment_button(ui, name, vec2(138.0, 28.0), active).clicked() {
                settings.pad = preset;
                menus.rebinding_pad = None;
            }
        }
    });
    ui.add_space(8.0);
    let col_w = label_col_width(ui);
    let cw = combo_width(ui);
    egui::Grid::new("kiu_pad_labels")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            let auto_suffix = if settings.pad_labels == ButtonLabels::Auto {
                match snap.detected_style {
                    ButtonLabels::Xbox => "Auto (Xbox / Deck)",
                    ButtonLabels::PlayStation => "Auto (PlayStation)",
                    ButtonLabels::Nintendo => "Auto (Nintendo)",
                    _ => "Auto (Generic)",
                }
            } else {
                settings.pad_labels.name()
            };
            row(ui, "Button labels", "Choose button names matching your controller (does not change bindings).", |ui| {
                egui::ComboBox::from_id_salt("kiu_pad_label_style")
                    .width(cw)
                    .selected_text(auto_suffix)
                    .show_ui(ui, |ui| {
                        for style in ButtonLabels::ALL {
                            ui.selectable_value(&mut settings.pad_labels, style, style.name());
                        }
                    })
                    .response
            });
        });

    ui.add_space(12.0);
    plate(ui, "STICK & GYRO AIM");
    egui::Grid::new("kiu_pad_aim")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            row(ui, "Aim speed, flying", "Right-stick reticle speed multiplier in air battles.", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.pad_air_speed, 0.3..=2.5)
                        .custom_formatter(|v, _| format!("{v:.2}x")),
                )
            });
            row(ui, "Aim speed, on foot", "Right-stick camera turn speed multiplier in land battles.", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.pad_land_speed, 0.3..=2.5)
                        .custom_formatter(|v, _| format!("{v:.2}x")),
                )
            });
            row(ui, "Stick deadzone", "Inner stick radius ignored to prevent drift (shown by red ring above).", |ui| {
                ui.add(
                    egui::Slider::new(&mut settings.pad_deadzone, 0.03..=0.30)
                        .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                )
            });
            row(ui, "Invert Air aim", "Invert horizontal or vertical stick & gyro aiming in air battles.", |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let r1 = ui.checkbox(&mut settings.pad_invert_air_x, "Horizontal");
                    let r2 = ui.checkbox(&mut settings.pad_invert_air_y, "Vertical");
                    r1.union(r2)
                })
                .inner
            });
            row(ui, "Invert Land aim", "Invert horizontal or vertical stick & gyro aiming in land battles.", |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let r1 = ui.checkbox(&mut settings.pad_invert_land_x, "Horizontal");
                    let r2 = ui.checkbox(&mut settings.pad_invert_land_y, "Vertical");
                    r1.union(r2)
                })
                .inner
            });
            row(ui, "Gyro aiming", "Enable motion / IR aiming on DualSense, DualShock 4, Switch Pro, Joy-Con, Wii Remote, and Steam Deck.", |ui| {
                ui.checkbox(&mut settings.pad_gyro, "")
            });
            row(ui, "Expanded vertical look (Land)", "Allow looking +10 deg higher and lower on foot (vs original 3DS stylus box limits).", |ui| {
                ui.checkbox(&mut settings.expand_land_pitch, "")
            });
            row(
                ui,
                "Right stick camera (Land)",
                "How the controller Right Stick controls camera & reticle on foot (independent of Gyro, so Right Stick can pan the camera directly while Gyro aims the reticle inside the box).",
                |ui| {
                    egui::ComboBox::from_id_salt("kiu_pad_stick_cam_mode_combo")
                        .width(cw)
                        .selected_text(settings.pad_stick_camera_mode.name())
                        .show_ui(ui, |ui| {
                            for mode in CameraPanMode::ALL {
                                ui.selectable_value(&mut settings.pad_stick_camera_mode, mode, mode.name());
                            }
                        })
                        .response
                },
            );
            row(ui, "Gyro sensitivity", "Motion-aim sensitivity multiplier.", |ui| {
                ui.add_enabled(
                    settings.pad_gyro,
                    egui::Slider::new(&mut settings.pad_gyro_speed, 0.2..=3.0)
                        .custom_formatter(|v, _| format!("{v:.2}x")),
                )
            });
            row(
                ui,
                "Gyro camera (Land)",
                "How Gyro controls camera & reticle on foot (independent of Right Stick).",
                |ui| {
                    ui.add_enabled_ui(settings.pad_gyro, |ui| {
                        egui::ComboBox::from_id_salt("kiu_pad_gyro_cam_mode_combo")
                            .width(cw)
                            .selected_text(settings.pad_gyro_camera_mode.name())
                            .show_ui(ui, |ui| {
                                for mode in CameraPanMode::ALL {
                                    ui.selectable_value(&mut settings.pad_gyro_camera_mode, mode, mode.name());
                                }
                            })
                            .response
                    })
                    .inner
                },
            );
            row(ui, "Zero-drift calibration", "Recalibrate resting gyro offset if you notice any slow drift.", |ui| {
                let resp = parchment_button(ui, "Calibrate Gyro", vec2(138.0, 26.0), false);
                if resp.clicked() {
                    actions.push(Action::CalibrateGyro);
                }
                resp
            });
        });

    ui.add_space(12.0);
    plate(ui, "SPRINT & DODGE (ON FOOT)");
    egui::Grid::new("kiu_pad_sprint_mode")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            row(
                ui,
                "Sprint / Dodge mode",
                "Controller sprint mode (independent of Keyboard & Mouse). Classic dashes on Left Stick flick. Dedicated Button (Hold / Toggle) disables accidental stick-flick dashes on foot and uses the Sprint / Dodge button below (default L3 click; rebindable to LB / RB / B / etc.).",
                |ui| {
                    egui::ComboBox::from_id_salt("kiu_pad_sprint_mode_combo")
                        .width(cw)
                        .selected_text(settings.pad_sprint_mode.name())
                        .show_ui(ui, |ui| {
                            for mode in SprintMode::ALL {
                                ui.selectable_value(&mut settings.pad_sprint_mode, mode, mode.name());
                            }
                        })
                        .response
                },
            );
        });

    ui.add_space(12.0);
    plate(ui, "ACTION BINDINGS");
    let mut all = settings.pad.all_mut();
    egui::Grid::new("kiu_pad_actions")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 6.0])
        .show(ui, |ui| {
            for (idx, action_name, optional) in PadButtons::KIU_ACTIONS {
                ui.label(action_name);
                let active = menus.rebinding_pad == Some(idx);
                let bound = *all[idx].1;
                let text = if active {
                    "Press button..."
                } else {
                    button_label(bound, effective_style)
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if parchment_button(ui, text, vec2(138.0, 26.0), active).clicked() {
                        menus.rebinding_pad = Some(idx);
                        menus.rebinding = None;
                    }
                    if optional && bound != gilrs::Button::Unknown {
                        if parchment_button(ui, "×", vec2(28.0, 26.0), false)
                            .on_hover_text("Clear optional binding (leave unbound)")
                            .clicked()
                        {
                            *all[idx].1 = gilrs::Button::Unknown;
                            if menus.rebinding_pad == Some(idx) {
                                menus.rebinding_pad = None;
                            }
                        }
                    }
                });
                ui.end_row();
            }
        });

    ui.add_space(8.0);
    let pad_hint = if settings.pad_sprint_mode.is_dedicated() && settings.pad.sprint == gilrs::Button::LeftThumb {
        "Press Esc to cancel rebinding, or Backspace to unbind. Fixed sticks: Left = Move, Right = Aim, L3 (Click) = Sprint / Dodge (On Foot), R3 (Click) = Bottom screen, Home = Pause."
    } else {
        "Press Esc to cancel rebinding, or Backspace to unbind. Fixed sticks: Left = Move, Right = Aim, L3 (Click) = Center camera, R3 (Click) = Bottom screen, Home = Pause."
    };
    ui.label(RichText::new(pad_hint).small().color(MUTED_INK));
}

fn format_mod_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn mod_badge(ui: &mut Ui, label: &str, fill: Color32, text_color: Color32) {
    egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(label).small().strong().color(text_color));
        });
}

fn tab_mods(ui: &mut Ui, menus: &mut Menus, settings: &mut Settings, actions: &mut Vec<Action>) {
    use crate::mod_manager::ModWorkerState;

    let busy = menus.mods.worker.is_busy();
    if busy || menus.mods.worker.catalog_loading {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }

    // --- Section 1: Import Mods & Texture Packs ---
    plate(ui, "IMPORT MODS & TEXTURE PACKS");

    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(!busy && !menus.dialog_open, |ui| {
            if parchment_button(ui, "Import Archive...", vec2(142.0, 28.0), true)
                .on_hover_text("Import a .zip, .7z, .tar.gz, .rar, .ips, or .bps mod or texture pack.")
                .clicked()
            {
                actions.push(Action::ImportModArchive);
            }
            if parchment_button(ui, "Import Folder...", vec2(126.0, 28.0), false)
                .on_hover_text("Import an extracted texture pack or RomFS/ExeFS mod folder.")
                .clicked()
            {
                actions.push(Action::ImportModFolder);
            }
        });
        if parchment_button(ui, "Open Mods Folder", vec2(138.0, 28.0), false)
            .on_hover_text("Open the game's mods folder in your system file manager.")
            .clicked()
        {
            actions.push(Action::OpenModsFolder);
        }
    });

    ui.add_space(4.0);
    ui.label(
        RichText::new("Tip: Drag & drop a .zip archive or mod folder straight onto the window to import it.")
            .small()
            .color(MUTED_INK),
    );

    ui.add_space(8.0);
    // Quick URL importer (GameBanana / GitHub Releases / direct archive URL).
    let avail_w = ui.available_width();
    let btn_w = 122.0_f32;
    let edit_w = (avail_w - btn_w - 10.0).max(140.0);
    let mut trigger_fetch = false;
    ui.horizontal(|ui| {
        ui.add_enabled_ui(!busy, |ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut menus.mods.worker.url_input)
                    .desired_width(edit_w)
                    .hint_text("GameBanana URL (e.g. gamebanana.com/mods/734332), GitHub, or .zip link..."),
            );
            let url_nonempty = !menus.mods.worker.url_input.trim().is_empty();
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && url_nonempty {
                trigger_fetch = true;
            }
            if ui
                .add_enabled_ui(url_nonempty, |ui| {
                    parchment_button(ui, "Fetch & Install", vec2(btn_w, 26.0), false)
                })
                .inner
                .clicked()
            {
                trigger_fetch = true;
            }
        });
    });
    if trigger_fetch {
        let url = menus.mods.worker.url_input.trim().to_owned();
        if !url.is_empty() {
            actions.push(Action::ImportModUrl(url));
        }
    }

    // Active progress or multi-file remote chooser card.
    match &menus.mods.worker.state {
        ModWorkerState::Idle => {}
        ModWorkerState::Busy(prog) => {
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(PAPER_LINE)
                .stroke(Stroke::new(1.0, PAPER_SHADOW))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&prog.phase).strong().color(INK));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if parchment_button(ui, "Cancel", vec2(74.0, 22.0), false).clicked() {
                                actions.push(Action::CancelModImport);
                            }
                        });
                    });
                    if !prog.detail.is_empty() {
                        ui.label(RichText::new(&prog.detail).small().color(MUTED_INK));
                    }
                    ui.add_space(4.0);
                    if let Some(frac) = prog.fraction {
                        let clamped = frac.clamp(0.0, 1.0);
                        let label = if let Some(total) = prog.total_bytes {
                            format!(
                                "{} / {} ({:.0}%)",
                                format_mod_size(prog.done_bytes),
                                format_mod_size(total),
                                clamped * 100.0
                            )
                        } else {
                            format!("{:.0}%", clamped * 100.0)
                        };
                        ui.add(
                            egui::ProgressBar::new(clamped)
                                .desired_width(ui.available_width())
                                .text(label),
                        );
                    } else {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            let label = if prog.done_bytes > 0 {
                                format!("{} processed...", format_mod_size(prog.done_bytes))
                            } else {
                                "Working...".to_owned()
                            };
                            ui.label(RichText::new(label).small().color(MUTED_INK));
                        });
                    }
                });
        }
        ModWorkerState::ChooseRemoteFile(meta) => {
            ui.add_space(8.0);
            let meta = meta.clone();
            egui::Frame::new()
                .fill(PAPER_LINE)
                .stroke(Stroke::new(1.2, RED))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("Choose a file to install: {}", meta.name)).strong().color(INK));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if parchment_button(ui, "Cancel", vec2(74.0, 22.0), false).clicked() {
                                actions.push(Action::CancelModImport);
                            }
                        });
                    });
                    let mut byline = Vec::new();
                    if !meta.author.is_empty() {
                        byline.push(format!("by {}", meta.author));
                    }
                    if !meta.version.is_empty() {
                        byline.push(format!("v{}", meta.version));
                    }
                    if !meta.category.is_empty() {
                        byline.push(meta.category.clone());
                    }
                    if !byline.is_empty() {
                        ui.label(RichText::new(byline.join(" · ")).small().color(MUTED_INK));
                    }
                    if !meta.is_kiu_game && !meta.game_name.is_empty() {
                        ui.label(
                            RichText::new(format!(
                                "Note: Listed under '{}' (not Kid Icarus: Uprising). Install only if you are sure.",
                                meta.game_name
                            ))
                            .small()
                            .strong()
                            .color(Color32::from_rgb(0x9A, 0x4E, 0x00)),
                        );
                    }
                    ui.add_space(6.0);
                    for (idx, file) in meta.files.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                let size = file
                                    .size_bytes
                                    .map(|s| format!(" ({})", format_mod_size(s)))
                                    .unwrap_or_default();
                                ui.label(RichText::new(format!("{}{size}", file.filename)).color(INK));
                                if let Some(desc) = &file.description {
                                    if !desc.trim().is_empty() {
                                        ui.label(RichText::new(desc).small().color(MUTED_INK));
                                    }
                                }
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if parchment_button(ui, "Install", vec2(74.0, 24.0), true).clicked() {
                                    actions.push(Action::InstallRemoteModFile(idx));
                                }
                            });
                        });
                        ui.add_space(3.0);
                    }
                });
        }
    }

    // Built-in GameBanana Kid Icarus: Uprising browser.
    ui.add_space(8.0);
    let was_open = menus.mods.catalog_open;
    let header = egui::CollapsingHeader::new(
        RichText::new("Browse GameBanana (Kid Icarus: Uprising)").strong().color(INK),
    )
    .id_salt("kiu_mods_gb_browser")
    .default_open(false)
    .show(ui, |ui| {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!menus.mods.worker.catalog_loading, |ui| {
                if parchment_button(ui, "Refresh", vec2(84.0, 24.0), false).clicked() {
                    actions.push(Action::RefreshGameBananaCatalog);
                }
            });
            if menus.mods.worker.catalog_loading {
                ui.spinner();
                ui.label(RichText::new("Loading GameBanana mods...").small().color(MUTED_INK));
            } else if let Some(err) = &menus.mods.worker.catalog_error {
                ui.label(RichText::new(err).small().color(RED));
            } else if let Some(list) = &menus.mods.worker.catalog {
                ui.label(
                    RichText::new(format!("{} downloadable mod(s) found", list.len()))
                        .small()
                        .color(MUTED_INK),
                );
            }
        });
        if let Some(list) = menus.mods.worker.catalog.clone() {
            ui.add_space(4.0);
            if list.is_empty() {
                ui.label(RichText::new("No downloadable mods returned.").small().color(MUTED_INK));
            } else {
                for item in &list {
                    egui::Frame::new()
                        .fill(PAPER_LINE)
                        .stroke(Stroke::new(0.8, PAPER_SHADOW))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(&item.name).strong().color(INK));
                                    let mut sub = format!("by {}", item.author);
                                    if !item.category.is_empty() {
                                        sub.push_str(&format!(" · {}", item.category));
                                    }
                                    if item.likes > 0 {
                                        sub.push_str(&format!(" · {} likes", item.likes));
                                    }
                                    ui.label(RichText::new(sub).small().color(MUTED_INK));
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.add_enabled_ui(!busy, |ui| {
                                        if parchment_button(ui, "Install", vec2(74.0, 24.0), false).clicked() {
                                            actions.push(Action::ImportModUrl(item.profile_url.clone()));
                                        }
                                    });
                                });
                            });
                        });
                    ui.add_space(4.0);
                }
            }
        }
    });
    menus.mods.catalog_open = header.openness > 0.5;
    if menus.mods.catalog_open
        && !was_open
        && menus.mods.worker.catalog.is_none()
        && !menus.mods.worker.catalog_loading
    {
        actions.push(Action::RefreshGameBananaCatalog);
    }

    if let Some((is_err, msg)) = &menus.mods.notice {
        ui.add_space(6.0);
        let color = if *is_err { RED } else { Color32::from_rgb(0x1E, 0x6B, 0x3A) };
        ui.label(RichText::new(msg).small().strong().color(color));
    }

    // --- Section 2: Installed Mods & Packs ---
    ui.add_space(12.0);
    plate(ui, "INSTALLED MODS & PACKS");

    // Master texture packs switch + active counts.
    ui.horizontal_wrapped(|ui| {
        ui.add_enabled(
            settings.hardware_rasterizer,
            egui::Checkbox::new(&mut settings.texture_packs, "Enable texture packs (live hot-reload)"),
        );
        if menus.mods.active_texture_count > 0 && settings.texture_packs {
            mod_badge(
                ui,
                &format!("{} textures active", menus.mods.active_texture_count),
                Color32::from_rgb(0xDF, 0xEE, 0xE2),
                Color32::from_rgb(0x1E, 0x5B, 0x32),
            );
        }
        let r = menus.mods.active_romfs_summary;
        let romfs_total = r.replaced + r.added + r.patched + r.removed;
        if romfs_total > 0 {
            mod_badge(
                ui,
                &format!("RomFS: {romfs_total} active"),
                Color32::from_rgb(0xDE, 0xE7, 0xF5),
                Color32::from_rgb(0x1D, 0x45, 0x7A),
            );
        }
    });

    // RomFS / Code pending reset banner.
    if menus.mods.worker.romfs_restart_needed {
        ui.add_space(6.0);
        egui::Frame::new()
            .fill(Color32::from_rgb(0xFB, 0xEE, 0xD7))
            .stroke(Stroke::new(1.0, Color32::from_rgb(0xC9, 0x8A, 0x2C)))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(10, 7))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("RomFS or code mods changed — reset the game to apply.")
                            .small()
                            .strong()
                            .color(Color32::from_rgb(0x7A, 0x43, 0x00)),
                    );
                    if parchment_button(ui, "Apply & Reset Game", vec2(150.0, 24.0), true).clicked() {
                        actions.push(Action::Reset);
                    }
                });
            });
    }

    // Legacy loose folder banner (backwards compatibility + 1-click migration).
    if menus.mods.loose_textures || menus.mods.loose_romfs {
        ui.add_space(6.0);
        let mut kinds = Vec::new();
        if menus.mods.loose_textures {
            kinds.push("textures/");
        }
        if menus.mods.loose_romfs {
            kinds.push("romfs/ or exefs/");
        }
        egui::Frame::new()
            .fill(PAPER_LINE)
            .stroke(Stroke::new(1.0, PAPER_SHADOW))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(10, 7))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Loose files detected in {} (still active at lowest priority).",
                            kinds.join(" & ")
                        ))
                        .small()
                        .color(INK),
                    );
                    ui.add_enabled_ui(!busy, |ui| {
                        if parchment_button(ui, "Move to Mod Library", vec2(154.0, 24.0), false).clicked() {
                            actions.push(Action::MigrateLooseMods);
                        }
                    });
                });
            });
    }

    ui.add_space(8.0);
    let mods_snapshot = menus.mods.manifest.mods.clone();
    if mods_snapshot.is_empty() {
        ui.label(
            RichText::new(
                "No managed mods installed yet. Import a .zip or folder above, paste a GameBanana link, or browse GameBanana mods.",
            )
            .small()
            .italics()
            .color(MUTED_INK),
        );
    } else {
        ui.label(
            RichText::new("Top entry has highest priority when two mods replace the same file or texture.")
                .small()
                .color(MUTED_INK),
        );
        ui.add_space(4.0);
        let count = mods_snapshot.len();
        for (idx, entry) in mods_snapshot.iter().enumerate() {
            let confirming_delete = menus.mods.worker.pending_delete_id.as_deref() == Some(entry.id.as_str());
            egui::Frame::new()
                .fill(if entry.enabled { PAPER } else { PAPER_LINE })
                .stroke(Stroke::new(1.0, PAPER_SHADOW))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let mut enabled = entry.enabled;
                        if ui.checkbox(&mut enabled, "").changed() {
                            actions.push(Action::ToggleMod(entry.id.clone(), enabled));
                        }
                        ui.vertical(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                let name_color = if entry.enabled { INK } else { MUTED_INK };
                                ui.label(RichText::new(&entry.name).strong().color(name_color));
                                if entry.has_textures {
                                    mod_badge(
                                        ui,
                                        "Textures",
                                        Color32::from_rgb(0xDF, 0xEE, 0xE2),
                                        Color32::from_rgb(0x1E, 0x5B, 0x32),
                                    );
                                }
                                if entry.has_romfs {
                                    mod_badge(
                                        ui,
                                        "RomFS",
                                        Color32::from_rgb(0xDE, 0xE7, 0xF5),
                                        Color32::from_rgb(0x1D, 0x45, 0x7A),
                                    );
                                }
                                if entry.has_exefs {
                                    mod_badge(
                                        ui,
                                        "Code",
                                        Color32::from_rgb(0xF5, 0xDF, 0xE2),
                                        Color32::from_rgb(0x88, 0x20, 0x2C),
                                    );
                                }
                            });
                            let mut meta_parts = Vec::new();
                            if !entry.version.is_empty() {
                                meta_parts.push(format!("v{}", entry.version));
                            }
                            if !entry.author.is_empty() {
                                meta_parts.push(format!("by {}", entry.author));
                            }
                            if entry.file_count > 0 {
                                meta_parts.push(format!("{} files", entry.file_count));
                            }
                            if entry.size_bytes > 0 {
                                meta_parts.push(format_mod_size(entry.size_bytes));
                            }
                            if !meta_parts.is_empty() {
                                ui.label(RichText::new(meta_parts.join(" · ")).small().color(MUTED_INK));
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if confirming_delete {
                                if parchment_button(ui, "Confirm", vec2(66.0, 22.0), true).clicked() {
                                    menus.mods.worker.pending_delete_id = None;
                                    actions.push(Action::RemoveMod(entry.id.clone()));
                                }
                                if parchment_button(ui, "Keep", vec2(46.0, 22.0), false).clicked() {
                                    menus.mods.worker.pending_delete_id = None;
                                }
                            } else {
                                if parchment_button(ui, "X", vec2(26.0, 22.0), false)
                                    .on_hover_text("Remove this mod")
                                    .clicked()
                                {
                                    menus.mods.worker.pending_delete_id = Some(entry.id.clone());
                                }
                                if parchment_button(ui, "Dir", vec2(34.0, 22.0), false)
                                    .on_hover_text("Open this mod's folder")
                                    .clicked()
                                {
                                    actions.push(Action::OpenModEntryFolder(entry.id.clone()));
                                }
                                ui.add_enabled_ui(idx + 1 < count, |ui| {
                                    if parchment_button(ui, "v", vec2(24.0, 22.0), false)
                                        .on_hover_text("Lower priority")
                                        .clicked()
                                    {
                                        actions.push(Action::MoveModPriority(entry.id.clone(), 1));
                                    }
                                });
                                ui.add_enabled_ui(idx > 0, |ui| {
                                    if parchment_button(ui, "^", vec2(24.0, 22.0), false)
                                        .on_hover_text("Raise priority")
                                        .clicked()
                                    {
                                        actions.push(Action::MoveModPriority(entry.id.clone(), -1));
                                    }
                                });
                            }
                        });
                    });
                });
            ui.add_space(5.0);
        }
    }
}

fn tab_system(ui: &mut Ui, menus: &mut Menus, settings: &mut Settings, actions: &mut Vec<Action>) {
    let kiu_mode = menus.kiu_mode;
    let col_w = label_col_width(ui);
    let cw = combo_width(ui);

    plate(ui, if kiu_mode { "GAME DATA" } else { "GAMES" });
    egui::Grid::new("kiu_sys_rom")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            if kiu_mode {
                row(ui, "Imported ROM", "Your decrypted USA or European Kid Icarus: Uprising ROM copied into app data.", |ui| {
                    ui.vertical(|ui| {
                        match &settings.rom_path {
                            Some(path) => {
                                let display = path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| path.display().to_string());
                                ui.label(RichText::new(display).strong().color(INK))
                                    .on_hover_text(path.display().to_string());
                            }
                            None => {
                                ui.label(RichText::new("Not imported yet").color(MUTED_INK));
                            }
                        }
                        ui.add_space(4.0);
                        if parchment_button(ui, "Change ROM...", vec2(138.0, 28.0), false).clicked() {
                            actions.push(Action::ChangeRom);
                        }
                    })
                    .response
                });
            } else {
                row(ui, "Games folder", "Folder scanned for titles.", |ui| {
                    ui.horizontal(|ui| {
                        match &settings.games {
                            Some(folder) => ui.label(folder.display().to_string()),
                            None => ui.label(RichText::new("none").color(MUTED_INK)),
                        };
                        if parchment_button(ui, "Choose...", vec2(96.0, 26.0), false).clicked() {
                            actions.push(Action::ChooseFolder);
                        }
                    })
                    .response
                });
            }
        });

    ui.add_space(12.0);
    plate(ui, "STORAGE");
    draw_storage_section(ui, menus, col_w, actions);

    if kiu_mode {
        ui.add_space(12.0);
        plate(ui, "3DS SAVE DATA");
        egui::Grid::new("kiu_sys_saves")
            .num_columns(2)
            .min_col_width(col_w)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                row(
                    ui,
                    "Import 3DS save",
                    "Import decrypted 00.SAV–03.SAV files or a Checkpoint / JKSM / Citra / Azahar / Switch save folder. Replaces active save after backing it up to save_backups/.",
                    |ui| {
                        ui.add_enabled_ui(!menus.dialog_open, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if parchment_button(ui, "Import .SAV Files...", vec2(148.0, 28.0), true).clicked() {
                                    actions.push(Action::ImportSaveFiles);
                                }
                                if parchment_button(ui, "Import Folder...", vec2(126.0, 28.0), false).clicked() {
                                    actions.push(Action::ImportSaveFolder);
                                }
                            });
                        })
                        .response
                    },
                );
                row(
                    ui,
                    "Backup & folder",
                    "Export a 3DS/Switch-compatible backup or open the live save folder.",
                    |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.add_enabled_ui(!menus.dialog_open, |ui| {
                                if parchment_button(ui, "Export Backup...", vec2(134.0, 28.0), false).clicked() {
                                    actions.push(Action::ExportSave);
                                }
                            });
                            if parchment_button(ui, "Open Save Folder", vec2(134.0, 28.0), false).clicked() {
                                actions.push(Action::OpenSaveFolder);
                            }
                        })
                        .response
                    },
                );
            });
        if menus.dialog_open {
            ui.add_space(4.0);
            ui.label(RichText::new("Waiting for system file picker...").small().italics().color(MUTED_INK));
        } else if let Some((is_err, msg)) = &menus.save_notice {
            ui.add_space(4.0);
            let color = if *is_err { RED } else { Color32::from_rgb(0x1E, 0x6B, 0x3A) };
            ui.label(RichText::new(msg).small().strong().color(color));
        }

        ui.add_space(12.0);
        plate(ui, "UPDATES");
        let cur_ver = crate::updater::current_version();
        if crate::updater::is_managed_by_recomplauncher() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(format!("v{cur_ver}")).strong().color(INK));
                ui.label(
                    RichText::new("— RecompLauncher keeps this app up to date.")
                        .small()
                        .color(MUTED_INK),
                );
            });
        } else {
        let update_state = menus.update_state.clone();
        let busy = matches!(
            update_state,
            crate::updater::UpdateState::Checking
                | crate::updater::UpdateState::Downloading { .. }
                | crate::updater::UpdateState::Installing { .. }
        );
        egui::Grid::new("kiu_sys_updates")
            .num_columns(2)
            .min_col_width(col_w)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                row(
                    ui,
                    "App updates",
                    "Check GitHub Releases (Angle-Brackets/UprisingRecompiled) and self-update in place.",
                    |ui| {
                        ui.vertical(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("v{cur_ver}"))
                                        .strong()
                                        .color(INK),
                                );
                                ui.add_space(6.0);
                                ui.add_enabled_ui(!busy, |ui| {
                                    if parchment_button(ui, "Check for Updates", vec2(142.0, 28.0), false).clicked() {
                                        actions.push(Action::CheckForUpdates);
                                    }
                                });
                                match &update_state {
                                    crate::updater::UpdateState::Available(_) => {
                                        if parchment_button(ui, "Download & Install", vec2(148.0, 28.0), true).clicked() {
                                            actions.push(Action::InstallUpdate);
                                        }
                                    }
                                    crate::updater::UpdateState::ReadyToRestart { relaunch_target: Some(_), .. } => {
                                        if parchment_button(ui, "Restart Now", vec2(120.0, 28.0), true).clicked() {
                                            actions.push(Action::RestartToUpdate);
                                        }
                                    }
                                    _ => {}
                                }
                            });

                            ui.add_space(4.0);
                            match &update_state {
                                crate::updater::UpdateState::Idle => {
                                    ui.label(RichText::new("Not checked yet.").small().color(MUTED_INK));
                                }
                                crate::updater::UpdateState::Checking => {
                                    ui.label(RichText::new("Checking GitHub Releases...").small().italics().color(MUTED_INK));
                                }
                                crate::updater::UpdateState::UpToDate { checked_label } => {
                                    ui.label(
                                        RichText::new(checked_label)
                                            .small()
                                            .strong()
                                            .color(Color32::from_rgb(0x1E, 0x6B, 0x3A)),
                                    );
                                }
                                crate::updater::UpdateState::Available(info) => {
                                    let size_mb = info.asset_size as f64 / (1024.0 * 1024.0);
                                    let kind = if info.prerelease { "Test build" } else { "Release" };
                                    ui.label(
                                        RichText::new(format!(
                                            "{kind} available: {} ({size_mb:.1} MiB)",
                                            info.title
                                        ))
                                        .small()
                                        .strong()
                                        .color(Color32::from_rgb(0x9A, 0x4E, 0x00)),
                                    );
                                    if !info.notes_summary.is_empty() {
                                        ui.label(RichText::new(&info.notes_summary).small().color(MUTED_INK));
                                    }
                                }
                                crate::updater::UpdateState::Downloading { info, downloaded, total } => {
                                    let frac = if *total > 0 {
                                        (*downloaded as f32 / *total as f32).clamp(0.0, 1.0)
                                    } else {
                                        0.0
                                    };
                                    let dl_mb = *downloaded as f64 / (1024.0 * 1024.0);
                                    let tot_mb = *total as f64 / (1024.0 * 1024.0);
                                    let text = if *total > 0 {
                                        format!("Downloading {} — {dl_mb:.1} / {tot_mb:.1} MiB ({:.0}%)", info.tag, frac * 100.0)
                                    } else {
                                        format!("Downloading {} — {dl_mb:.1} MiB", info.tag)
                                    };
                                    ui.add(egui::ProgressBar::new(frac).desired_width(280.0).text(text));
                                }
                                crate::updater::UpdateState::Installing { tag } => {
                                    ui.label(
                                        RichText::new(format!("Installing {tag}..."))
                                            .small()
                                            .strong()
                                            .color(INK),
                                    );
                                }
                                crate::updater::UpdateState::ReadyToRestart { message, .. } => {
                                    ui.label(
                                        RichText::new(message)
                                            .small()
                                            .strong()
                                            .color(Color32::from_rgb(0x1E, 0x6B, 0x3A)),
                                    );
                                }
                                crate::updater::UpdateState::Failed(err) => {
                                    ui.label(RichText::new(err).small().strong().color(RED));
                                }
                            }
                        })
                        .response
                    },
                );
                row(
                    ui,
                    "Check on startup",
                    "Silently check GitHub Releases a few seconds after launching.",
                    |ui| ui.checkbox(&mut settings.check_updates_on_startup, ""),
                );
                row(
                    ui,
                    "Include pre-release test builds",
                    "Also check snapshot / pre-release builds uploaded during testing.",
                    |ui| {
                        let resp = ui.checkbox(&mut settings.update_prereleases, "");
                        if resp.changed() && !busy {
                            actions.push(Action::CheckForUpdates);
                        }
                        resp
                    },
                );
            });
        }
    }

    ui.add_space(12.0);
    plate(ui, "EMULATION");
    egui::Grid::new("kiu_sys_emu")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            row(
                ui,
                "Player nickname",
                "Console & default Mii nickname (up to 10 characters). Applies on next launch or Reset.",
                |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut settings.nickname)
                            .char_limit(10)
                            .desired_width(cw)
                            .hint_text("Player"),
                    )
                },
            );
            let (lang_desc, supported_langs, shown_lang) = match menus.kiu_program_id {
                Some(pid) if pid == kiu_common::KIU_USA_PROGRAM_ID => (
                    "In-game text and subtitles (USA ROM supports English, French, and Spanish with English voiceovers; German and Italian require the European release). Applies on next launch or Reset.",
                    Language::kiu_supported_for_program(Some(pid)),
                    settings.language.clamp_for_kiu_program(pid),
                ),
                Some(pid) => (
                    "In-game text and subtitles (European ROM supports English, French, German, Italian, and Spanish). Applies on next launch or Reset.",
                    Language::kiu_supported_for_program(Some(pid)),
                    settings.language.clamp_for_kiu_program(pid),
                ),
                None => (
                    "In-game text and subtitles (USA ROM supports EN/FR/ES; European ROM supports EN/FR/DE/IT/ES). Applies on next launch or Reset.",
                    Language::kiu_supported_for_program(None),
                    settings.language.clamp_for_kiu_eur(),
                ),
            };
            row(ui, "System language", lang_desc, |ui| {
                egui::ComboBox::from_id_salt("kiu_lang")
                    .width(cw)
                    .selected_text(shown_lang.name())
                    .show_ui(ui, |ui| {
                        for &language in supported_langs {
                            ui.selectable_value(&mut settings.language, language, language.name());
                        }
                    })
                    .response
            });
            row(ui, "Camera source", "What the virtual camera sees (useful for AR Idol Cards).", |ui| {
                egui::ComboBox::from_id_salt("kiu_cam")
                    .width(cw)
                    .selected_text(settings.camera.name())
                    .show_ui(ui, |ui| {
                        for source in CameraSource::ALL {
                            ui.selectable_value(&mut settings.camera, source, source.name());
                        }
                    })
                    .response
            });
            if settings.camera == CameraSource::Picture {
                row(ui, "Camera picture", "Static image fed to the virtual camera.", |ui| {
                    ui.horizontal(|ui| {
                        match &settings.camera_picture {
                            Some(path) => ui.label(
                                path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                            ),
                            None => ui.label(RichText::new("none").color(MUTED_INK)),
                        };
                        if parchment_button(ui, "Choose...", vec2(96.0, 26.0), false).clicked() {
                            actions.push(Action::ChooseCameraPicture);
                        }
                    })
                    .response
                });
            }
            row(ui, "CPU execution", "Native AOT recompiled code runs at full speed; interpreter is for debugging only.", |ui| {
                ui.vertical(|ui| {
                    ui.radio_value(&mut settings.recompiled, true, "Native AOT recompiled code");
                    ui.radio_value(&mut settings.recompiled, false, "Interpreter only (debug)");
                })
                .response
            });
        });

    ui.add_space(6.0);
    ui.label(
        RichText::new("Language and CPU mode changes apply on next launch or Reset.")
            .small()
            .color(MUTED_INK),
    );
}

fn draw_storage_section(ui: &mut Ui, menus: &mut Menus, col_w: f32, actions: &mut Vec<Action>) {
    use crate::storage::{format_bytes, StorageMode};

    let mode = menus.storage.mode;
    let migrating = menus.storage.migration_progress.is_some();
    let busy = migrating || menus.storage.cleaning_leftover;
    let can_switch = !menus.storage.forced_by_cli && mode != StorageMode::Custom;

    let folder_hint = match (&menus.storage.data_dir, &menus.storage.settings_path) {
        (Some(data), Some(cfg)) => format!(
            "Data folder: {}\nSettings file: {}",
            data.display(),
            cfg.display()
        ),
        (Some(data), None) => format!("Data folder: {}", data.display()),
        _ => "Active storage location for game data, saves, cache, and settings.".to_owned(),
    };

    egui::Grid::new("kiu_sys_storage")
        .num_columns(2)
        .min_col_width(col_w)
        .spacing([16.0, 8.0])
        .show(ui, |ui| {
            row(
                ui,
                "Storage mode",
                "Portable / Local mode keeps all game data, saves, cache, and settings.toml in a portable/ folder next to the app.",
                |ui| {
                    let (fill, stroke_col, text_col) = if mode.is_portable() {
                        (
                            Color32::from_rgb(228, 243, 232),
                            Color32::from_rgb(0x1E, 0x6B, 0x3A),
                            Color32::from_rgb(0x18, 0x56, 0x2E),
                        )
                    } else {
                        (PAPER_LINE, PAPER_SHADOW, INK)
                    };
                    egui::Frame::new()
                        .fill(fill)
                        .stroke(Stroke::new(1.1, stroke_col))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(9, 4))
                        .show(ui, |ui| {
                            ui.label(RichText::new(mode.label()).strong().size(12.0).color(text_col));
                        })
                        .response
                },
            );

            row(ui, "Data folder", &folder_hint, |ui| {
                ui.vertical(|ui| {
                    let path_text = menus
                        .storage
                        .data_dir
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "Not configured".to_owned());
                    ui.add(
                        egui::Label::new(RichText::new(&path_text).size(12.0).color(INK)).wrap(),
                    )
                    .on_hover_text(&folder_hint);

                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if parchment_button(ui, "Open Folder", vec2(106.0, 26.0), false).clicked() {
                            actions.push(Action::OpenDataFolder);
                        }
                        if can_switch {
                            ui.add_enabled_ui(!busy, |ui| {
                                let (label, btn_w) = match mode {
                                    StorageMode::Standard => ("Switch to Portable / Local Mode...", 228.0),
                                    StorageMode::Portable => ("Switch to Standard Mode...", 192.0),
                                    StorageMode::Custom => ("", 0.0),
                                };
                                if parchment_button(ui, label, vec2(btn_w, 26.0), false).clicked() {
                                    let opening = !menus.storage.switch_panel_open;
                                    menus.storage.switch_panel_open = opening;
                                    if opening {
                                        menus.storage.copy_existing = true;
                                        menus.storage.cleanup_old = false;
                                        menus.storage.confirm_leftover_cleanup = false;
                                        menus.storage.notice = None;
                                        actions.push(Action::PrepareStorageSwitch);
                                    }
                                }
                            });
                        } else if menus.storage.forced_by_cli {
                            let reason = if mode == StorageMode::Custom {
                                "Set via --data for this launch."
                            } else {
                                "Forced via --portable for this launch."
                            };
                            ui.label(RichText::new(reason).small().italics().color(MUTED_INK));
                        }
                    });
                })
                .response
            });
        });

    if let Some(prog) = &menus.storage.migration_progress {
        ui.add_space(8.0);
        egui::Frame::new()
            .fill(PAPER_LINE)
            .stroke(Stroke::new(1.0, PAPER_SHADOW))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(&prog.phase_label).small().strong().color(INK));
                ui.add_space(4.0);
                let mut bar = egui::ProgressBar::new(prog.fraction())
                    .desired_width(ui.available_width())
                    .animate(true);
                if prog.total_bytes > 0 {
                    bar = bar.show_percentage();
                }
                ui.add(bar);
            });
        ui.ctx().request_repaint();
    } else if menus.storage.switch_panel_open && can_switch {
        ui.add_space(8.0);
        egui::Frame::new()
            .fill(PAPER_LINE)
            .stroke(Stroke::new(1.2, PAPER_SHADOW))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let heading = match mode {
                    StorageMode::Standard => "Switch to Portable / Local Mode",
                    StorageMode::Portable => "Switch to Standard Mode",
                    StorageMode::Custom => "",
                };
                ui.label(RichText::new(heading).strong().size(13.5).color(INK));
                ui.add_space(3.0);

                if let Some(dest) = menus.storage.destination_preview() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Destination: {}", dest.display()))
                                .size(11.5)
                                .color(MUTED_INK),
                        )
                        .wrap(),
                    );
                }

                ui.add_space(6.0);
                ui.checkbox(
                    &mut menus.storage.copy_existing,
                    "Copy existing saves, ROM, settings & cache to new folder",
                );

                let cleanup_label = match mode {
                    StorageMode::Standard => "Clean up old AppData / System folder after moving",
                    StorageMode::Portable => "Clean up old Portable / Local folder after moving",
                    StorageMode::Custom => "",
                };
                ui.checkbox(&mut menus.storage.cleanup_old, cleanup_label);

                let old_path_str = menus
                    .storage
                    .data_dir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "Unknown".to_owned());
                let size_str = if menus.storage.scanning_old_size {
                    "calculating size...".to_owned()
                } else if let Some(bytes) = menus.storage.old_folder_size {
                    format!("~{}", format_bytes(bytes))
                } else {
                    "empty".to_owned()
                };
                ui.indent("storage_old_folder_detail", |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Old folder: {old_path_str} ({size_str})"))
                                .size(11.5)
                                .color(MUTED_INK),
                        )
                        .wrap(),
                    );
                    if menus.storage.cleanup_old {
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Files are copied and verified first. Old folder is only removed after the move succeeds.",
                                )
                                .size(11.5)
                                .italics()
                                .color(MUTED_INK),
                            )
                            .wrap(),
                        );
                    } else if mode == StorageMode::Portable {
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Old portable/ folder will be preserved as portable_backup/ so Standard mode stays active.",
                                )
                                .size(11.5)
                                .italics()
                                .color(MUTED_INK),
                            )
                            .wrap(),
                        );
                    }
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let confirm_label = if menus.storage.copy_existing {
                        "Switch & Move"
                    } else {
                        "Switch Mode"
                    };
                    if parchment_button(ui, confirm_label, vec2(132.0, 28.0), true).clicked() {
                        actions.push(Action::ConfirmStorageSwitch {
                            copy_existing: menus.storage.copy_existing,
                            cleanup_old: menus.storage.cleanup_old,
                        });
                    }
                    ui.add_space(6.0);
                    if parchment_button(ui, "Cancel", vec2(84.0, 28.0), false).clicked() {
                        menus.storage.switch_panel_open = false;
                    }
                });
            });
    } else if mode == StorageMode::Portable {
        if let Some(leftover_bytes) = menus.storage.leftover_standard_size {
            let size_label = format_bytes(leftover_bytes);
            let std_path = menus
                .storage
                .standard_data_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(PAPER_LINE)
                .stroke(Stroke::new(1.0, PAPER_SHADOW))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if menus.storage.cleaning_leftover {
                        ui.label(
                            RichText::new("Cleaning up leftover AppData / System folder...")
                                .small()
                                .italics()
                                .color(MUTED_INK),
                        );
                        ui.ctx().request_repaint();
                    } else if !menus.storage.confirm_leftover_cleanup {
                        ui.horizontal_wrapped(|ui| {
                            if parchment_button(
                                ui,
                                &format!("Clean up leftover AppData folder (~{size_label})"),
                                vec2(276.0, 26.0),
                                false,
                            )
                            .on_hover_text(&std_path)
                            .clicked()
                            {
                                menus.storage.confirm_leftover_cleanup = true;
                                menus.storage.notice = None;
                            }
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&std_path).small().color(MUTED_INK),
                                )
                                .wrap(),
                            );
                        });
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "Delete leftover AppData / System folder (~{size_label})?"
                            ))
                            .small()
                            .strong()
                            .color(RED),
                        );
                        ui.add(
                            egui::Label::new(RichText::new(&std_path).small().color(MUTED_INK))
                                .wrap(),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if parchment_button(ui, "Confirm Delete", vec2(128.0, 26.0), true).clicked() {
                                menus.storage.confirm_leftover_cleanup = false;
                                actions.push(Action::CleanupLeftoverStandard);
                            }
                            ui.add_space(6.0);
                            if parchment_button(ui, "Cancel", vec2(80.0, 26.0), false).clicked() {
                                menus.storage.confirm_leftover_cleanup = false;
                            }
                        });
                    }
                });
        }
    }

    if let Some((is_err, msg)) = &menus.storage.notice {
        ui.add_space(6.0);
        let color = if *is_err {
            RED
        } else {
            Color32::from_rgb(0x1E, 0x6B, 0x3A)
        };
        ui.add(egui::Label::new(RichText::new(msg).small().strong().color(color)).wrap());
    }
}

/// A single settings row: label on the left, control on the right, both with hover explanation.
fn row(ui: &mut Ui, name: &str, hint: &str, add: impl FnOnce(&mut Ui) -> egui::Response) {
    ui.label(name).on_hover_text(hint);
    add(ui).on_hover_text(hint);
    ui.end_row();
}

/// Section heading: white uppercase text on a slanted black Kid Icarus plate.
fn plate(ui: &mut Ui, name: &str) {
    let (slant, pad) = (4.0, 7.0);
    let galley = ui.painter().layout_no_wrap(name.to_owned(), FontId::proportional(11.0), Color32::WHITE);
    let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(2.0 * pad + slant, 4.0), Sense::hover());
    let points = vec![
        pos2(rect.min.x + slant, rect.min.y),
        rect.right_top(),
        pos2(rect.max.x - slant, rect.max.y),
        rect.left_bottom(),
    ];
    ui.painter().add(Shape::convex_polygon(points, INK, Stroke::NONE));
    ui.painter()
        .galley(pos2(rect.min.x + pad + slant / 2.0, rect.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
    ui.add_space(4.0);
}

/// Dark ink advice strip at the foot of the parchment card.
fn footer(ui: &mut Ui, text: &str, alpha: f32) {
    let corner = CornerRadius { nw: 0, ne: 0, sw: 8, se: 8 };
    egui::Frame::new()
        .fill(INK.gamma_multiply(alpha))
        .corner_radius(corner)
        .inner_margin(Margin::symmetric(MARGIN, 6))
        .outer_margin(Margin { left: -MARGIN, right: -MARGIN, top: 0, bottom: -MARGIN })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(text).color(Color32::WHITE).small());
            });
        });
}

/// Parchment widget styling: crisp ink on white, crimson when hovered/selected.
fn paper(visuals: &mut egui::Visuals) {
    visuals.override_text_color = Some(INK);
    visuals.extreme_bg_color = Color32::WHITE;
    visuals.slider_trailing_fill = true;
    visuals.selection.bg_fill = RED;
    visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    let widgets = &mut visuals.widgets;
    for (widget, edge) in [(&mut widgets.inactive, INK), (&mut widgets.hovered, RED), (&mut widgets.active, RED), (&mut widgets.open, RED)] {
        widget.bg_fill = Color32::WHITE;
        widget.weak_bg_fill = Color32::WHITE;
        widget.bg_stroke = Stroke::new(1.2, edge);
        widget.fg_stroke = Stroke::new(1.5, INK);
    }
    widgets.hovered.weak_bg_fill = PAPER_LINE;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, INK);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0, INK);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The unified settings page on a screen this size, after it settles.
    fn shown(width: f32, height: f32) -> (egui::Rect, egui::Rect) {
        let ctx = egui::Context::default();
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        menus.settings_open = true;
        let mut settings = Settings::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(width, height));
        for _ in 0..3 {
            let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            ctx.run_ui(input, |ui| {
                assert!(menus.options(ui.ctx(), &mut settings, None).is_empty(), "nothing changed, nothing to do");
            })
            .drop_without_applying_deltas();
        }
        (ctx.memory(|memory| memory.area_rect(egui::Id::new("kiu options"))).unwrap(), screen)
    }

    #[test]
    fn the_options_fit_the_smallest_window_and_a_wide_one() {
        for (width, height) in [(400.0, 480.0), (1280.0, 720.0)] {
            let (window, screen) = shown(width, height);
            assert!(screen.contains_rect(window), "{window:?} in {screen:?}");
        }
    }

    #[test]
    fn the_options_open_tall_enough_to_read_on_a_big_window() {
        let (window, _) = shown(1920.0, 1080.0);
        assert!(window.height() > 300.0, "{window:?}");
    }

    #[test]
    fn closed_options_show_nothing() {
        let ctx = egui::Context::default();
        let mut menus = Menus::default();
        let mut settings = Settings::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            menus.options(ui.ctx(), &mut settings, None);
        })
        .drop_without_applying_deltas();
        assert!(ctx.memory(|memory| memory.area_rect(egui::Id::new("kiu options"))).is_none());
    }

    #[test]
    fn all_settings_tabs_render_cleanly_within_viewport() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(1280.0, 720.0));
        for tab in SettingsTab::ALL {
            let ctx = egui::Context::default();
            let mut menus = Menus::default();
            menus.kiu_mode = true;
            menus.settings_open = true;
            menus.settings_tab = tab;
            let mut settings = Settings::default();
            for _ in 0..3 {
                let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                ctx.run_ui(input, |ui| {
                    assert!(menus.options(ui.ctx(), &mut settings, None).is_empty());
                })
                .drop_without_applying_deltas();
            }
            let rect = ctx.memory(|m| m.area_rect(egui::Id::new("kiu options"))).unwrap();
            assert!(screen.contains_rect(rect), "tab {tab:?}: {rect:?} not in {screen:?}");
        }
    }

    #[test]
    fn page_navigation_animates_smoothly_between_setup_and_settings() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(1280.0, 720.0));
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        let mut settings = Settings::default();

        // Frame 0: settled on setup page (anim == 0.0).
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(0.0), ..Default::default() }, |ui| {
            menus.kiu_setup(ui, &crate::menus::KiuSetupStage::NeedsRom { notice: None, hovered_file: false });
            menus.options(ui.ctx(), &mut settings, None);
        })
        .drop_without_applying_deltas();
        assert_eq!(menus.settings_anim, 0.0);

        // User opens Settings -> advance through midpoint and settle.
        menus.settings_open = true;
        let mut saw_mid = false;
        for step in 1..=20 {
            let t = step as f64 * 0.025;
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(t), ..Default::default() }, |ui| {
                menus.kiu_setup(ui, &crate::menus::KiuSetupStage::NeedsRom { notice: None, hovered_file: false });
                menus.options(ui.ctx(), &mut settings, None);
            })
            .drop_without_applying_deltas();
            if menus.settings_anim > 0.1 && menus.settings_anim < 0.9 {
                saw_mid = true;
            }
        }
        assert!(saw_mid, "expected smooth intermediate animation frames");
        assert!((menus.settings_anim - 1.0).abs() < 1e-4, "expected settled at 1.0, got {}", menus.settings_anim);

        // User navigates back -> animates smoothly back to 0.0.
        menus.settings_open = false;
        let mut saw_back_mid = false;
        for step in 21..=45 {
            let t = step as f64 * 0.025;
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(t), ..Default::default() }, |ui| {
                menus.kiu_setup(ui, &crate::menus::KiuSetupStage::NeedsRom { notice: None, hovered_file: false });
                menus.options(ui.ctx(), &mut settings, None);
            })
            .drop_without_applying_deltas();
            if menus.settings_anim > 0.1 && menus.settings_anim < 0.9 {
                saw_back_mid = true;
            }
        }
        assert!(saw_back_mid, "expected smooth reverse animation frames");
        assert!(menus.settings_anim.abs() < 1e-4, "expected settled at 0.0, got {}", menus.settings_anim);
    }

    #[test]
    fn storage_ui_states_render_cleanly_on_setup_and_system_tab() {
        use crate::storage::{MigrationProgressView, StorageMode};
        use egui::{Pos2, Rect};
        use std::path::PathBuf;

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut settings = Settings::default();
        settings.rom_path = Some(PathBuf::from("/home/player/.local/share/zakuro/game/kiu.3ds"));

        // 1. First-run setup screen (Standard & Portable + error banner)
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        menus.storage.mode = StorageMode::Portable;
        menus.storage.data_dir = Some(PathBuf::from("/home/player/Games/UprisingRecompiled/portable"));
        menus.storage.first_run_error = Some("Cannot write to C:\\Program Files\\UprisingRecompiled".to_owned());
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let _ = menus.kiu_setup(ui, &crate::menus::KiuSetupStage::NeedsRom { notice: None, hovered_file: false });
        })
        .drop_without_applying_deltas();

        // 2. Settings -> System tab across all STORAGE states
        menus.settings_open = true;
        menus.settings_anim = 1.0;
        menus.settings_tab = SettingsTab::System;
        menus.storage.first_run_error = None;
        menus.storage.standard_data_dir = Some(PathBuf::from("/home/player/.local/share/zakuro"));
        menus.storage.portable_dir = Some(PathBuf::from("/home/player/Games/UprisingRecompiled/portable"));

        // 2a. Standard with expanded switch confirmation panel
        menus.storage.mode = StorageMode::Standard;
        menus.storage.data_dir = menus.storage.standard_data_dir.clone();
        menus.storage.switch_panel_open = true;
        menus.storage.copy_existing = true;
        menus.storage.cleanup_old = true;
        menus.storage.old_folder_size = Some(1_986_422_374);
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let _ = menus.options(ui.ctx(), &mut settings, None);
        })
        .drop_without_applying_deltas();

        // 2b. Active migration progress bar
        menus.storage.migration_progress = Some(MigrationProgressView {
            phase_label: "Copying files... 640.0 MB / 1.85 GB".to_owned(),
            copied_bytes: 671_088_640,
            total_bytes: 1_986_422_374,
        });
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let _ = menus.options(ui.ctx(), &mut settings, None);
        })
        .drop_without_applying_deltas();

        // 2c. Portable mode with standalone leftover AppData cleanup (collapsed & 2-step confirm)
        menus.storage.migration_progress = None;
        menus.storage.switch_panel_open = false;
        menus.storage.mode = StorageMode::Portable;
        menus.storage.data_dir = menus.storage.portable_dir.clone();
        menus.storage.leftover_standard_size = Some(1_986_422_374);
        for confirm in [false, true] {
            menus.storage.confirm_leftover_cleanup = confirm;
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let _ = menus.options(ui.ctx(), &mut settings, None);
            })
            .drop_without_applying_deltas();
        }
    }

    /// Headless 1280x720 PNG rasterizer for visually inspecting the Portable / Local mode UI
    /// on both the first-run KIU setup screen (`KIU_PORTABLE_FIRST_RUN_OUT`) and Settings -> System
    /// with the STORAGE confirmation panel expanded (`KIU_PORTABLE_SYSTEM_OUT`).
    #[test]
    #[ignore = "set KIU_PORTABLE_FIRST_RUN_OUT and KIU_PORTABLE_SYSTEM_OUT to render previews"]
    fn render_portable_mode_ui_previews() {
        use crate::storage::StorageMode;
        use egui::{Pos2, Rect};
        use std::collections::HashMap;
        use std::path::{Path, PathBuf};

        let first_run_out = PathBuf::from(
            std::env::var("KIU_PORTABLE_FIRST_RUN_OUT")
                .expect("set KIU_PORTABLE_FIRST_RUN_OUT to output PNG path"),
        );
        let system_out = PathBuf::from(
            std::env::var("KIU_PORTABLE_SYSTEM_OUT")
                .expect("set KIU_PORTABLE_SYSTEM_OUT to output PNG path"),
        );

        let rasterize = |save_to: &Path, mut draw: Box<dyn FnMut(&mut egui::Ui)>| {
            const W: u32 = 1280;
            const H: u32 = 720;
            let ctx = egui::Context::default();
            for candidate in [
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            ] {
                if let Ok(bytes) = std::fs::read(candidate) {
                    let mut fonts = egui::FontDefinitions::default();
                    fonts
                        .font_data
                        .insert("sys_fallback".to_owned(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
                    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                        fonts.families.entry(family).or_default().push("sys_fallback".to_owned());
                    }
                    ctx.set_fonts(fonts);
                    break;
                }
            }

            let mut textures: HashMap<egui::TextureId, (u32, u32, Vec<[u8; 4]>)> = HashMap::new();
            let mut final_primitives = Vec::new();
            for frame in 0..6 {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(W as f32, H as f32))),
                        time: Some(frame as f64 * 0.15),
                        ..Default::default()
                    },
                    |ui| draw(ui),
                );
                for (id, deltas) in std::mem::take(&mut out.textures_delta.set) {
                    for delta in deltas {
                        let egui::ImageData::Color(img) = delta.image;
                        let (tw, th) = (img.width() as u32, img.height() as u32);
                        if let Some([ox, oy]) = delta.pos {
                            if let Some((ew, _eh, pix)) = textures.get_mut(&id) {
                                for y in 0..th {
                                    for x in 0..tw {
                                        let dst = ((oy as u32 + y) * *ew + (ox as u32 + x)) as usize;
                                        if dst < pix.len() {
                                            pix[dst] = img.pixels[(y * tw + x) as usize].to_array();
                                        }
                                    }
                                }
                            }
                        } else {
                            let pix = img.pixels.iter().map(|c| c.to_array()).collect();
                            textures.insert(id, (tw, th, pix));
                        }
                    }
                }
                let _ = std::mem::take(&mut out.textures_delta.free);
                if frame == 5 {
                    final_primitives = ctx.tessellate(std::mem::take(&mut out.shapes), 1.0);
                }
            }

            let mut fb = vec![[18u8, 16, 22, 255]; (W * H) as usize];
            let sample_tex = |id: egui::TextureId, u: f32, v: f32| -> [f32; 4] {
                let Some((tw, th, pix)) = textures.get(&id) else {
                    return [1.0, 1.0, 1.0, 1.0];
                };
                let fx = (u.clamp(0.0, 1.0) * (*tw as f32) - 0.5).clamp(0.0, (*tw - 1) as f32);
                let fy = (v.clamp(0.0, 1.0) * (*th as f32) - 0.5).clamp(0.0, (*th - 1) as f32);
                let x0 = fx.floor() as u32;
                let y0 = fy.floor() as u32;
                let x1 = (x0 + 1).min(*tw - 1);
                let y1 = (y0 + 1).min(*th - 1);
                let tx = fx - x0 as f32;
                let ty = fy - y0 as f32;
                let p00 = pix[(y0 * *tw + x0) as usize];
                let p10 = pix[(y0 * *tw + x1) as usize];
                let p01 = pix[(y1 * *tw + x0) as usize];
                let p11 = pix[(y1 * *tw + x1) as usize];
                let mut out = [0.0f32; 4];
                for c in 0..4 {
                    let top = p00[c] as f32 * (1.0 - tx) + p10[c] as f32 * tx;
                    let bot = p01[c] as f32 * (1.0 - tx) + p11[c] as f32 * tx;
                    out[c] = (top * (1.0 - ty) + bot * ty) / 255.0;
                }
                out
            };

            for clipped in final_primitives {
                let egui::epaint::Primitive::Mesh(mesh) = clipped.primitive else {
                    continue;
                };
                let cx0 = (clipped.clip_rect.min.x.floor() as i32).clamp(0, W as i32);
                let cy0 = (clipped.clip_rect.min.y.floor() as i32).clamp(0, H as i32);
                let cx1 = (clipped.clip_rect.max.x.ceil() as i32).clamp(0, W as i32);
                let cy1 = (clipped.clip_rect.max.y.ceil() as i32).clamp(0, H as i32);
                for tri in mesh.indices.chunks_exact(3) {
                    let v0 = mesh.vertices[tri[0] as usize];
                    let v1 = mesh.vertices[tri[1] as usize];
                    let v2 = mesh.vertices[tri[2] as usize];
                    let min_x = v0.pos.x.min(v1.pos.x).min(v2.pos.x).floor() as i32;
                    let max_x = v0.pos.x.max(v1.pos.x).max(v2.pos.x).ceil() as i32;
                    let min_y = v0.pos.y.min(v1.pos.y).min(v2.pos.y).floor() as i32;
                    let max_y = v0.pos.y.max(v1.pos.y).max(v2.pos.y).ceil() as i32;
                    let bx0 = min_x.max(cx0);
                    let bx1 = max_x.min(cx1 - 1);
                    let by0 = min_y.max(cy0);
                    let by1 = max_y.min(cy1 - 1);
                    if bx0 > bx1 || by0 > by1 {
                        continue;
                    }
                    let area = (v1.pos.x - v0.pos.x) * (v2.pos.y - v0.pos.y)
                        - (v2.pos.x - v0.pos.x) * (v1.pos.y - v0.pos.y);
                    if area.abs() < 1e-5 {
                        continue;
                    }
                    let inv_area = 1.0 / area;
                    let c0 = v0.color.to_array();
                    let c1 = v1.color.to_array();
                    let c2 = v2.color.to_array();
                    for py in by0..=by1 {
                        let y = py as f32 + 0.5;
                        for px in bx0..=bx1 {
                            let x = px as f32 + 0.5;
                            let w0 = ((v1.pos.x - x) * (v2.pos.y - y) - (v2.pos.x - x) * (v1.pos.y - y)) * inv_area;
                            let w1 = ((v2.pos.x - x) * (v0.pos.y - y) - (v0.pos.x - x) * (v2.pos.y - y)) * inv_area;
                            let w2 = 1.0 - w0 - w1;
                            if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                                continue;
                            }
                            let u = w0 * v0.uv.x + w1 * v1.uv.x + w2 * v2.uv.x;
                            let v = w0 * v0.uv.y + w1 * v1.uv.y + w2 * v2.uv.y;
                            let tex = sample_tex(mesh.texture_id, u, v);
                            let mut sr = [0.0f32; 4];
                            for i in 0..4 {
                                let vc = (w0 * c0[i] as f32 + w1 * c1[i] as f32 + w2 * c2[i] as f32) / 255.0;
                                sr[i] = vc * tex[i];
                            }
                            let dst = &mut fb[(py as u32 * W + px as u32) as usize];
                            let inv_a = (1.0 - sr[3]).clamp(0.0, 1.0);
                            dst[0] = ((sr[0] + (dst[0] as f32 / 255.0) * inv_a) * 255.0).round().clamp(0.0, 255.0) as u8;
                            dst[1] = ((sr[1] + (dst[1] as f32 / 255.0) * inv_a) * 255.0).round().clamp(0.0, 255.0) as u8;
                            dst[2] = ((sr[2] + (dst[2] as f32 / 255.0) * inv_a) * 255.0).round().clamp(0.0, 255.0) as u8;
                            dst[3] = 255;
                        }
                    }
                }
            }

            if let Some(parent) = save_to.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let raw: Vec<u8> = fb.into_iter().flat_map(|p| p).collect();
            let img = image::RgbaImage::from_raw(W, H, raw).expect("valid 1280x720 buffer");
            img.save(save_to).expect("saved preview PNG");
        };

        // Scene 1: First-run KIU Setup screen showing Portable / Local mode checkbox
        {
            let mut menus = Menus::default();
            menus.kiu_mode = true;
            menus.storage.mode = StorageMode::Portable;
            menus.storage.data_dir = Some(PathBuf::from("C:\\Games\\UprisingRecompiled\\portable"));
            menus.storage.portable_dir = menus.storage.data_dir.clone();
            menus.storage.standard_data_dir = Some(PathBuf::from("C:\\Users\\Pit\\AppData\\Roaming\\zakuro"));
            rasterize(
                &first_run_out,
                Box::new(move |ui| {
                    let _ = menus.kiu_setup(
                        ui,
                        &crate::menus::KiuSetupStage::NeedsRom {
                            notice: None,
                            hovered_file: false,
                        },
                    );
                }),
            );
        }

        // Scene 2: Settings -> System tab with STORAGE section & expanded migration / cleanup panel
        {
            let mut menus = Menus::default();
            menus.kiu_mode = true;
            menus.settings_open = true;
            menus.settings_anim = 1.0;
            menus.settings_tab = SettingsTab::System;
            menus.storage.mode = StorageMode::Standard;
            menus.storage.data_dir = Some(PathBuf::from("C:\\Users\\Pit\\AppData\\Roaming\\zakuro"));
            menus.storage.settings_path = Some(PathBuf::from("C:\\Users\\Pit\\AppData\\Roaming\\zakuro\\settings.toml"));
            menus.storage.standard_data_dir = menus.storage.data_dir.clone();
            menus.storage.portable_dir = Some(PathBuf::from("D:\\Games\\UprisingRecompiled\\portable"));
            menus.storage.switch_panel_open = true;
            menus.storage.copy_existing = true;
            menus.storage.cleanup_old = true;
            menus.storage.old_folder_size = Some(1_986_422_374);
            let mut settings = Settings::default();
            settings.rom_path = Some(PathBuf::from("/home/pit/.local/share/zakuro/game/kiu.3ds"));
                rasterize(
                &system_out,
                Box::new(move |ui| {
                    let _ = menus.options(ui.ctx(), &mut settings, None);
                }),
            );
        }
    }
}
