//! Kid Icarus: Uprising parchment Multiplayer modal (Invite/Friends Iroh P2P,
//! LAN Auto-Discovery, Public Rooms & Pretendo roadmaps) and gameplay corner badge.

use std::time::{Duration, Instant};

use egui::{vec2, Align2, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};

use crate::lan_discovery::DiscoveredLanRoom;
use crate::library::ICON_SIZE;
use crate::menus::{
    heavy_title, parchment_button, parchment_frame, setup_parchment_visuals, vine, Action,
    DlpView, Menus, RoomView, INK, ORANGE, PAPER, PAPER_SHADOW, RED,
};
#[cfg(test)]
use crate::menus::RoomMemberView;
use crate::settings::Settings;

/// Tabs on the Multiplayer parchment dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MpTab {
    #[default]
    InviteFriends,
    Lan,
    PublicRooms,
    PretendoOnline,
}

impl MpTab {
    pub const ALL: [MpTab; 4] = [
        MpTab::InviteFriends,
        MpTab::Lan,
        MpTab::PublicRooms,
        MpTab::PretendoOnline,
    ];

    pub const ENABLED: [MpTab; 3] = [
        MpTab::InviteFriends,
        MpTab::Lan,
        MpTab::PublicRooms,
    ];

    pub fn index(self) -> usize {
        match self {
            MpTab::InviteFriends => 0,
            MpTab::Lan => 1,
            MpTab::PublicRooms => 2,
            MpTab::PretendoOnline => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MpTab::InviteFriends => "Invite / Friends",
            MpTab::Lan => "LAN",
            MpTab::PublicRooms => "Public Rooms",
            MpTab::PretendoOnline => "Pretendo Online",
        }
    }
}

const LVD_BG_PNG: &[u8] = include_bytes!("../assets/light_vs_dark_bg.png");
const LVD_BG_ASPECT: f32 = 520.0 / 1136.0;

/// Pending password prompt when joining a locked Public, LAN, or Citra/Azahar room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingLockedJoin {
    WsPublic { room_id: String, room_name: String },
    Lan { address: String, room_name: String },
    Citra { address: String, room_name: String },
}

impl PendingLockedJoin {
    fn room_name(&self) -> &str {
        match self {
            Self::WsPublic { room_name, .. }
            | Self::Lan { room_name, .. }
            | Self::Citra { room_name, .. } => room_name,
        }
    }
}

/// Ephemeral UI state for the Multiplayer modal.
pub struct MpUiState {
    pub tab: MpTab,
    pub tab_anim: f32,
    pub tab_dir: f32,
    tab_anim_time: Option<f64>,
    pub invite_host_mode: bool,
    pub invite_input: String,
    pub join_password: String,
    pub pending_locked_join: Option<PendingLockedJoin>,
    pub locked_join_password: String,
    pub locked_join_focus_requested: bool,
    pub reveal_invite_code: bool,
    pub direct_drawer_open: bool,
    pub legacy_citra_open: bool,
    pub ws_host_open: bool,
    pub ws_server_drawer_open: bool,
    pub ws_room_desc: String,
    pub ws_region: crate::ws_room::RoomRegion,
    pub ws_max_players: usize,
    pub ws_host_password: String,
    pub ws_rooms: Vec<crate::ws_room::WsPublicRoom>,
    pub ws_rooms_loading: bool,
    pub ws_rooms_error: Option<String>,
    pub ws_rooms_fetched: bool,
    pub copied_until: Option<Instant>,
    pub connecting_label: String,
    pub public_rooms: Vec<crate::lobby_directory::PublicRoom>,
    pub public_rooms_loading: bool,
    pub public_rooms_error: Option<String>,
    pub public_rooms_fetched: bool,
    pub chat_input: String,
    lvd_bg_tex: Option<egui::TextureHandle>,
}

impl Default for MpUiState {
    fn default() -> Self {
        Self {
            tab: MpTab::default(),
            tab_anim: 1.0,
            tab_dir: 1.0,
            tab_anim_time: None,
            invite_host_mode: false,
            invite_input: String::new(),
            join_password: String::new(),
            pending_locked_join: None,
            locked_join_password: String::new(),
            locked_join_focus_requested: false,
            reveal_invite_code: false,
            direct_drawer_open: false,
            legacy_citra_open: false,
            ws_host_open: false,
            ws_server_drawer_open: false,
            ws_room_desc: String::new(),
            ws_region: crate::ws_room::RoomRegion::Auto,
            ws_max_players: 6,
            ws_host_password: String::new(),
            ws_rooms: Vec::new(),
            ws_rooms_loading: false,
            ws_rooms_error: None,
            ws_rooms_fetched: false,
            copied_until: None,
            connecting_label: String::new(),
            public_rooms: Vec::new(),
            public_rooms_loading: false,
            public_rooms_error: None,
            public_rooms_fetched: false,
            chat_input: String::new(),
            lvd_bg_tex: None,
        }
    }
}

impl MpUiState {
    /// Switches to `tab` with a subtle directional slide-and-fade transition.
    pub fn select_tab(&mut self, tab: MpTab) {
        if self.tab != tab {
            self.tab_dir = if tab.index() >= self.tab.index() { 1.0 } else { -1.0 };
            self.tab = tab;
            self.tab_anim = 0.0;
        }
        self.pending_locked_join = None;
        self.locked_join_password.clear();
    }

    /// Cycles between enabled Multiplayer tabs (`dir > 0.0` next, `dir < 0.0` previous).
    pub fn cycle_tab(&mut self, dir: f32) {
        let enabled = MpTab::ENABLED;
        let cur = enabled.iter().position(|&t| t == self.tab).unwrap_or(0);
        let next = if dir >= 0.0 {
            enabled[(cur + 1) % enabled.len()]
        } else {
            enabled[(cur + enabled.len() - 1) % enabled.len()]
        };
        self.tab_dir = if dir >= 0.0 { 1.0 } else { -1.0 };
        self.tab = next;
        self.tab_anim = 0.0;
        self.pending_locked_join = None;
        self.locked_join_password.clear();
    }

    /// Advances the tab transition animation once per frame and returns eased progress `0.0..=1.0`.
    fn step_tab_anim(&mut self, ctx: &egui::Context) -> f32 {
        const TAB_SECS: f32 = 0.18;
        let now = ctx.input(|i| i.time);
        match self.tab_anim_time {
            None => {
                self.tab_anim_time = Some(now);
            }
            Some(prev) => {
                let dt = (now - prev).clamp(0.0, 0.05) as f32;
                if dt > 0.0 {
                    self.tab_anim_time = Some(now);
                    if self.tab_anim < 1.0 {
                        self.tab_anim = (self.tab_anim + dt / TAB_SECS).min(1.0);
                    }
                }
            }
        }
        if self.tab_anim < 1.0 {
            ctx.request_repaint();
        }
        crate::menus::smootherstep(self.tab_anim)
    }
}

fn ensure_lvd_bg_texture<'a>(
    ctx: &egui::Context,
    slot: &'a mut Option<egui::TextureHandle>,
) -> Option<&'a egui::TextureHandle> {
    if slot.is_none() {
        if let Ok(img) = image::load_from_memory(LVD_BG_PNG) {
            let rgba = img.to_rgba8();
            let color_img = egui::ColorImage::from_rgba_unmultiplied(
                [rgba.width() as usize, rgba.height() as usize],
                rgba.as_raw(),
            );
            *slot = Some(ctx.load_texture(
                "kiu_mp_lvd_bg",
                color_img,
                egui::TextureOptions::LINEAR,
            ));
        }
    }
    slot.as_ref()
}

fn section_card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(240, 232, 217, 204))
        .stroke(Stroke::new(1.0, PAPER_SHADOW))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

/// Renders a vertically centered single-line `TextEdit` so both typed text and hint text
/// sit cleanly in the middle of the input box (never floating near the top border).
fn singleline_input<'a>(
    ui: &mut egui::Ui,
    text: &'a mut String,
    width: f32,
    height: f32,
    configure: impl FnOnce(egui::TextEdit<'a>) -> egui::TextEdit<'a>,
) -> egui::Response {
    let edit = egui::TextEdit::singleline(text)
        .desired_width(width)
        .min_size(vec2(width, height))
        .vertical_align(egui::Align::Center);
    ui.add(configure(edit))
}

fn draw_pill(ui: &mut egui::Ui, text: &str, fill: Color32, text_color: Color32, border: Color32) {
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(text_color));
        });
}

/// Draws a crisp vector padlock icon (`locked = true`: closed crimson padlock;
/// `locked = false`: open green padlock) with a descriptive hover tooltip.
fn draw_lock_icon(ui: &mut egui::Ui, locked: bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    if locked {
        let color = Color32::from_rgb(176, 46, 32);
        let shackle_r = 3.2;
        let shackle_cy = c.y - 2.3;
        let mut pts = Vec::with_capacity(11);
        pts.push(egui::pos2(c.x - shackle_r, c.y + 0.3));
        for i in 0..=8 {
            let angle = std::f32::consts::PI * (1.0 - (i as f32) / 8.0);
            pts.push(egui::pos2(
                c.x + shackle_r * angle.cos(),
                shackle_cy - shackle_r * angle.sin(),
            ));
        }
        pts.push(egui::pos2(c.x + shackle_r, c.y + 0.3));
        p.add(egui::Shape::line(pts, Stroke::new(1.6, color)));
        let body = egui::Rect::from_center_size(egui::pos2(c.x, c.y + 3.0), vec2(10.0, 7.2));
        p.rect_filled(body, CornerRadius::same(2), color);
        p.circle_filled(body.center(), 1.25, PAPER);
    } else {
        let color = Color32::from_rgb(44, 134, 68);
        let shackle_r = 3.2;
        let shackle_cx = c.x + 1.2;
        let shackle_cy = c.y - 2.8;
        let mut pts = Vec::with_capacity(10);
        pts.push(egui::pos2(shackle_cx - shackle_r, c.y + 0.3));
        for i in 0..=8 {
            let angle = std::f32::consts::PI * (1.0 - (i as f32) / 8.0);
            pts.push(egui::pos2(
                shackle_cx + shackle_r * angle.cos(),
                shackle_cy - shackle_r * angle.sin(),
            ));
        }
        p.add(egui::Shape::line(pts, Stroke::new(1.5, color)));
        let body = egui::Rect::from_center_size(egui::pos2(c.x - 0.8, c.y + 3.0), vec2(10.0, 7.2));
        p.rect_filled(body, CornerRadius::same(2), color);
        p.circle_filled(body.center(), 1.25, PAPER);
    }
    resp.on_hover_text(if locked {
        "Password protected"
    } else {
        "Open room (no password)"
    });
}

/// Renders an inline password prompt banner when joining a locked room.
fn draw_locked_join_prompt(
    ui: &mut egui::Ui,
    menus: &mut Menus,
    actions: &mut Vec<Action>,
) {
    let Some(pending) = menus.mp_ui.pending_locked_join.clone() else {
        return;
    };
    egui::Frame::new()
        .fill(Color32::from_rgb(252, 240, 232))
        .stroke(Stroke::new(1.2, Color32::from_rgb(200, 96, 78)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                draw_lock_icon(ui, true);
                ui.label(
                    RichText::new(format!(
                        "Enter password for \"{}\"",
                        truncate_preview(pending.room_name(), 34)
                    ))
                    .strong()
                    .color(INK),
                );
            });
            ui.add_space(6.0);
            let mut submit = false;
            let mut cancel = false;
            ui.horizontal(|ui| {
                let join_w = 72.0;
                let cancel_w = 68.0;
                let field_w = (ui.available_width() - join_w - cancel_w - 12.0).max(110.0);
                let resp = singleline_input(
                    ui,
                    &mut menus.mp_ui.locked_join_password,
                    field_w,
                    24.0,
                    |e| e.password(true).hint_text("Room password"),
                );
                if menus.mp_ui.locked_join_focus_requested {
                    resp.request_focus();
                    menus.mp_ui.locked_join_focus_requested = false;
                }
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    cancel = true;
                }
                ui.add_space(4.0);
                if parchment_button(ui, "Join", vec2(join_w, 24.0), true).clicked() {
                    submit = true;
                }
                ui.add_space(4.0);
                if parchment_button(ui, "Cancel", vec2(cancel_w, 24.0), false).clicked() {
                    cancel = true;
                }
            });
            if submit {
                let password = menus.mp_ui.locked_join_password.clone();
                menus.mp_ui.pending_locked_join = None;
                menus.mp_ui.locked_join_password.clear();
                match pending {
                    PendingLockedJoin::WsPublic { room_id, .. } => {
                        actions.push(Action::JoinWsPublicRoom { room_id, password });
                    }
                    PendingLockedJoin::Lan { address, .. } => {
                        menus.room_password = password;
                        actions.push(Action::JoinDirectRoom(address));
                    }
                    PendingLockedJoin::Citra { address, .. } => {
                        actions.push(Action::JoinCitraRoom { address, password });
                    }
                }
            } else if cancel {
                menus.mp_ui.pending_locked_join = None;
                menus.mp_ui.locked_join_password.clear();
            }
        });
    ui.add_space(8.0);
}

/// Draws the centered KIU parchment Multiplayer modal.
pub fn draw_multiplayer_modal(
    ctx: &egui::Context,
    menus: &mut Menus,
    settings: &mut Settings,
    room: Option<&RoomView>,
    connecting: bool,
    lan_rooms: &[DiscoveredLanRoom],
) -> Vec<Action> {
    let mut actions = Vec::new();
    let before = settings.clone();
    let screen = ctx.content_rect();

    // Dark scrim capturing background pointer events while the modal is open.
    // Kept in `Order::Middle` (and ordered below the modal) so `Order::Foreground`
    // popups like ComboBox dropdowns always render strictly above the modal!
    let scrim_resp = egui::Area::new(egui::Id::new("kiu_multiplayer_scrim"))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
            ui.painter().rect_filled(rect, 0.0, Color32::from_black_alpha(145));
            if resp.clicked() {
                menus.multiplayer_open = false;
            }
        });

    let panel_w = (screen.width() - 28.0).clamp(320.0, 568.0);
    let scroll_max_h = (screen.height() - 185.0).clamp(140.0, 420.0);

    let modal_resp = egui::Area::new(egui::Id::new("kiu_multiplayer_modal"))
        .order(egui::Order::Middle)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.scope(|ui| {
                setup_parchment_visuals(ui.visuals_mut());
                ui.set_width(panel_w);
                parchment_frame(16, 0.985).show(ui, |ui| {
                    ui.set_width((panel_w - 32.0).max(260.0));
                    let inner_w = ui.available_width();
                    let lvd_bg_slot = ui.painter().add(egui::Shape::Noop);
                    let lvd_fade_slot = ui.painter().add(egui::Shape::Noop);

                    // Header row: centered KIU title + Close button in the corner.
                    let title_rect =
                        ui.allocate_exact_size(Vec2::new(inner_w, 34.0), egui::Sense::hover()).0;
                    let title_y = heavy_title(
                        ui.painter(),
                        "MULTIPLAYER",
                        title_rect.center().x,
                        title_rect.min.y + 2.0,
                        1.0,
                    );
                    let close_btn_rect = egui::Rect::from_min_size(
                        egui::pos2(title_rect.max.x - 54.0, title_rect.min.y + 3.0),
                        vec2(30.0, 26.0),
                    );
                    let mut close_ui =
                        ui.new_child(egui::UiBuilder::new().max_rect(close_btn_rect));
                    let dismiss_tip = if room.is_some() {
                        "Close this menu (keeps your room connection active)"
                    } else {
                        "Close Multiplayer menu"
                    };
                    if parchment_button(&mut close_ui, "×", vec2(30.0, 26.0), false)
                        .on_hover_text(dismiss_tip)
                        .clicked()
                    {
                        menus.multiplayer_open = false;
                    }
                    let _ = title_y;
                    ui.add_space(6.0);

                    // Console / player nickname strip.
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Nickname").strong().color(INK));
                        ui.add_space(4.0);
                        let nick_resp = singleline_input(
                            ui,
                            &mut settings.nickname,
                            126.0,
                            24.0,
                            |e| e.char_limit(10).hint_text("Player"),
                        )
                        .on_hover_text(
                                "Saved automatically and shown as your name in Together multiplayer.",
                            );
                        if nick_resp.changed() {
                            settings.save();
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new("802.11 UDS · v2")
                                    .size(11.0)
                                    .color(Color32::from_rgb(72, 62, 58)),
                            );
                        });
                    });
                    ui.add_space(6.0);

                    let rule_rect =
                        ui.allocate_exact_size(Vec2::new(inner_w, 2.0), egui::Sense::hover()).0;
                    ui.painter().line_segment(
                        [rule_rect.left_center(), rule_rect.right_center()],
                        Stroke::new(1.0, PAPER_SHADOW),
                    );
                    ui.add_space(8.0);

                    match room {
                        Some(room) => {
                            draw_connected_room(ui, menus, room, scroll_max_h, &mut actions);
                        }
                        None if connecting => {
                            draw_connecting_view(ui, &menus.mp_ui.connecting_label, &mut actions);
                        }
                        None => {
                            draw_disconnected_tabs(
                                ui,
                                menus,
                                settings,
                                lan_rooms,
                                scroll_max_h,
                                &mut actions,
                            );
                        }
                    }

                    let edge = ui.min_rect().expand(16.0);
                    let inner_bg = edge.shrink(1.5);
                    if let Some(tex) = ensure_lvd_bg_texture(ui.ctx(), &mut menus.mp_ui.lvd_bg_tex) {
                        let art_h = (inner_bg.width() * LVD_BG_ASPECT).min(inner_bg.height());
                        let art_rect = egui::Rect::from_min_size(
                            inner_bg.min,
                            Vec2::new(inner_bg.width(), art_h),
                        );
                        let uv_bottom = (art_h / (inner_bg.width() * LVD_BG_ASPECT)).min(1.0);
                        let art_shape = egui::epaint::RectShape::filled(
                            art_rect,
                            CornerRadius {
                                nw: 7,
                                ne: 7,
                                sw: if art_h + 1.0 >= inner_bg.height() { 7 } else { 0 },
                                se: if art_h + 1.0 >= inner_bg.height() { 7 } else { 0 },
                            },
                            Color32::WHITE,
                        )
                        .with_texture(
                            tex.id(),
                            egui::Rect::from_min_max(
                                egui::pos2(0.0, 0.0),
                                egui::pos2(1.0, uv_bottom),
                            ),
                        );
                        ui.painter().set(lvd_bg_slot, art_shape);

                        // Smoothly fade the bottom ~48px of the artwork into `#F3EBDD` when the panel is taller.
                        if art_h + 2.0 < inner_bg.height() {
                            let fade_top = (art_rect.max.y - 52.0).max(art_rect.min.y);
                            let mut fade_mesh = egui::Mesh::default();
                            let i0 = fade_mesh.vertices.len() as u32;
                            fade_mesh.vertices.push(egui::epaint::Vertex {
                                pos: egui::pos2(art_rect.min.x, fade_top),
                                uv: egui::epaint::WHITE_UV,
                                color: Color32::from_rgba_unmultiplied(243, 235, 221, 0),
                            });
                            fade_mesh.vertices.push(egui::epaint::Vertex {
                                pos: egui::pos2(art_rect.max.x, fade_top),
                                uv: egui::epaint::WHITE_UV,
                                color: Color32::from_rgba_unmultiplied(243, 235, 221, 0),
                            });
                            fade_mesh.vertices.push(egui::epaint::Vertex {
                                pos: egui::pos2(art_rect.max.x, art_rect.max.y + 1.0),
                                uv: egui::epaint::WHITE_UV,
                                color: PAPER,
                            });
                            fade_mesh.vertices.push(egui::epaint::Vertex {
                                pos: egui::pos2(art_rect.min.x, art_rect.max.y + 1.0),
                                uv: egui::epaint::WHITE_UV,
                                color: PAPER,
                            });
                            fade_mesh.add_triangle(i0, i0 + 1, i0 + 2);
                            fade_mesh.add_triangle(i0, i0 + 2, i0 + 3);
                            ui.painter().set(lvd_fade_slot, egui::Shape::mesh(fade_mesh));
                        }
                    }

                    let painter = ui.painter().with_clip_rect(screen);
                    vine(
                        &painter,
                        edge.min + Vec2::new(7.0, 7.0),
                        Vec2::new(1.0, 0.0),
                        Vec2::new(0.0, 1.0),
                        24.0,
                    );
                    vine(
                        &painter,
                        egui::pos2(edge.max.x - 7.0, edge.min.y + 7.0),
                        Vec2::new(-1.0, 0.0),
                        Vec2::new(0.0, 1.0),
                        24.0,
                    );
                });
            });
        });
    // Keep scrim -> modal strictly ordered at the top of `Order::Middle` so the modal
    // always sits above the scrim and Escape/Options menus, while `Order::Foreground`
    // popups (Region / Max Players ComboBox dropdowns) remain cleanly above the modal!
    ctx.move_to_top(scrim_resp.response.layer_id);
    ctx.move_to_top(modal_resp.response.layer_id);

    if *settings != before {
        actions.push(Action::Settings);
    }
    actions
}

fn draw_connecting_view(ui: &mut egui::Ui, label: &str, actions: &mut Vec<Action>) {
    section_card(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let spinner_w = 24.0;
                let lead = ((ui.available_width() - 180.0 - spinner_w) * 0.5).max(0.0);
                ui.add_space(lead);
                ui.spinner();
                ui.add_space(6.0);
                ui.label(
                    RichText::new(if label.is_empty() {
                        "Connecting to room..."
                    } else {
                        label
                    })
                    .strong()
                    .size(14.5)
                    .color(INK),
                );
            });
            ui.add_space(12.0);
            if parchment_button(ui, "Cancel", vec2(116.0, 30.0), false).clicked() {
                actions.push(Action::LeaveRoom);
            }
            ui.add_space(8.0);
        });
    });
}

fn draw_connected_room(
    ui: &mut egui::Ui,
    menus: &mut Menus,
    room: &RoomView,
    scroll_max_h: f32,
    actions: &mut Vec<Action>,
) {
    let copied_active = menus
        .mp_ui
        .copied_until
        .is_some_and(|until| Instant::now() < until);
    if copied_active {
        ui.ctx().request_repaint_after(Duration::from_millis(200));
    }

    let scroll_out = egui::ScrollArea::vertical()
        .id_salt("mp_connected_scroll")
        .max_height(scroll_max_h)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            section_card(ui, |ui| {
                ui.horizontal(|ui| {
                    draw_lock_icon(ui, room.has_password);
                    ui.label(RichText::new(&room.name).strong().size(15.5).color(INK));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let ping_text = match (room.is_host, room.ping_ms) {
                            (true, Some(ms)) => format!("Host · {ms} ms"),
                            (true, None) => "Host · 0 ms".to_owned(),
                            (false, Some(ms)) => format!("{ms} ms"),
                            (false, None) => "Ping ...".to_owned(),
                        };
                        draw_pill(
                            ui,
                            &ping_text,
                            Color32::from_rgb(232, 245, 232),
                            Color32::from_rgb(24, 110, 48),
                            Color32::from_rgb(88, 168, 108),
                        );
                        if let Some(path_label) = &room.path_label {
                            let (bg, fg, border) = if room.path_is_direct {
                                (
                                    Color32::from_rgb(232, 245, 232),
                                    Color32::from_rgb(24, 110, 48),
                                    Color32::from_rgb(88, 168, 108),
                                )
                            } else {
                                (
                                    Color32::from_rgb(252, 240, 220),
                                    Color32::from_rgb(154, 78, 14),
                                    Color32::from_rgb(218, 146, 72),
                                )
                            };
                            draw_pill(ui, path_label, bg, fg, border);
                        }
                        draw_pill(
                            ui,
                            room.transport,
                            Color32::from_rgb(252, 244, 224),
                            INK,
                            ORANGE,
                        );
                        if let Some(region) = &room.region {
                            draw_pill(
                                ui,
                                region,
                                Color32::from_rgb(234, 242, 252),
                                Color32::from_rgb(32, 74, 135),
                                Color32::from_rgb(120, 160, 210),
                            );
                        }
                        if room.ip_protected {
                            draw_pill(
                                ui,
                                "IP Protected",
                                Color32::from_rgb(232, 245, 232),
                                Color32::from_rgb(24, 110, 48),
                                Color32::from_rgb(88, 168, 108),
                            );
                        }
                    });
                });

                if let Some(code) = &room.invite_code {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Invite Code (hidden by default for stream privacy)")
                            .strong()
                            .size(12.5)
                            .color(INK),
                    );
                    ui.add_space(3.0);
                    ui.horizontal(|ui| {
                        let copy_w = 104.0;
                        let toggle_w = 56.0;
                        let field_w = (ui.available_width() - copy_w - toggle_w - 12.0).max(100.0);
                        let mut preview = code.clone();
                        singleline_input(ui, &mut preview, field_w, 26.0, |e| {
                            e.font(egui::TextStyle::Monospace)
                                .password(!menus.mp_ui.reveal_invite_code)
                                .interactive(true)
                        });
                        ui.add_space(4.0);
                        let toggle_label = if menus.mp_ui.reveal_invite_code { "Hide" } else { "Show" };
                        if parchment_button(ui, toggle_label, vec2(toggle_w, 28.0), false).clicked() {
                            menus.mp_ui.reveal_invite_code = !menus.mp_ui.reveal_invite_code;
                        }
                        ui.add_space(4.0);
                        let copy_label = if copied_active {
                            "Copied!"
                        } else {
                            "Copy Invite"
                        };
                        if parchment_button(ui, copy_label, vec2(copy_w, 28.0), true).clicked() {
                            actions.push(Action::CopyInviteCode(code.clone()));
                        }
                    });
                }

                if let Some(port) = room.port {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "LAN auto-discovery active (UDP 24874). Direct TCP port {port}."
                        ))
                        .small()
                        .color(Color32::from_rgb(84, 74, 66)),
                    );
                }

                if room.address.is_some() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Connected via Citra / Azahar Room (ENet UDP · Direct to Room Host)")
                            .small()
                            .color(Color32::from_rgb(84, 74, 66)),
                    );
                }

                if let Some(desc) = &room.description {
                    if !desc.is_empty() {
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new(desc)
                                .small()
                                .color(Color32::from_rgb(76, 68, 62)),
                        );
                    }
                }
            });

            ui.add_space(8.0);
            section_card(ui, |ui| {
                ui.label(
                    RichText::new(format!("Players in Room ({})", room.members.len()))
                        .strong()
                        .size(13.0)
                        .color(INK),
                );
                ui.add_space(4.0);
                for member in &room.members {
                    ui.horizontal(|ui| {
                        let (dot_rect, _) =
                            ui.allocate_exact_size(vec2(10.0, 14.0), egui::Sense::hover());
                        ui.painter().circle_filled(
                            dot_rect.center(),
                            3.5,
                            Color32::from_rgb(56, 168, 84),
                        );
                        ui.label(RichText::new(&member.nickname).strong().color(INK));
                        if member.is_self {
                            ui.label(
                                RichText::new("(You)")
                                    .small()
                                    .color(Color32::from_rgb(96, 86, 76)),
                            );
                        }
                        if !member.game.is_empty() {
                            ui.label(
                                RichText::new(format!("· {}", member.game))
                                    .small()
                                    .color(Color32::from_rgb(86, 76, 68)),
                            );
                        } else {
                            ui.label(
                                RichText::new("· Lobby")
                                    .small()
                                    .color(Color32::from_rgb(112, 102, 92)),
                            );
                        }
                        if let Some(path_label) = &member.path_label {
                            let (bg, fg, border) = if member.path_is_direct {
                                (
                                    Color32::from_rgb(232, 245, 232),
                                    Color32::from_rgb(24, 110, 48),
                                    Color32::from_rgb(88, 168, 108),
                                )
                            } else {
                                (
                                    Color32::from_rgb(252, 240, 220),
                                    Color32::from_rgb(154, 78, 14),
                                    Color32::from_rgb(218, 146, 72),
                                )
                            };
                            draw_pill(ui, path_label, bg, fg, border);
                        }
                        if room.is_host && !member.is_self {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if parchment_button(ui, "Ban", vec2(44.0, 22.0), true)
                                    .on_hover_text(
                                        "Kick and block this player from rejoining this room.",
                                    )
                                    .clicked()
                                {
                                    actions.push(Action::KickRoomMember {
                                        mac: member.mac,
                                        ban: true,
                                    });
                                }
                                ui.add_space(4.0);
                                if parchment_button(ui, "Kick", vec2(46.0, 22.0), false)
                                    .on_hover_text(
                                        "Remove this player from the room (they can rejoin).",
                                    )
                                    .clicked()
                                {
                                    actions.push(Action::KickRoomMember {
                                        mac: member.mac,
                                        ban: false,
                                    });
                                }
                            });
                        }
                    });
                }
            });

            if room.supports_chat {
                ui.add_space(8.0);
                draw_room_chat_section(ui, menus, &room.chat_lines, actions);
            }

            if let Some(dlp) = &room.download_play {
                ui.add_space(8.0);
                draw_download_play_section(ui, menus, dlp, actions);
            }
        });
    crate::pad_nav::record_active_scroll(
        ui.ctx(),
        ui.layer_id(),
        scroll_out.id,
        scroll_out.inner_rect,
        scroll_out.content_size,
    );

    ui.add_space(10.0);
    let inner_w = ui.available_width();
    ui.horizontal(|ui| {
        let (leave_label, leave_w, leave_tip) = if room.is_host {
            (
                "End & Close Room",
                164.0,
                "Disconnects all players and shuts down this room.",
            )
        } else {
            (
                "Leave & Disconnect",
                164.0,
                "Disconnects you from this multiplayer room.",
            )
        };
        if parchment_button(ui, leave_label, vec2(leave_w, 30.0), true)
            .on_hover_text(leave_tip)
            .clicked()
        {
            actions.push(Action::LeaveRoom);
        }
        let back_w = 126.0;
        let spacer = (inner_w - leave_w - back_w - 8.0).max(0.0);
        ui.add_space(spacer);
        if parchment_button(ui, "Back to Game", vec2(back_w, 30.0), false)
            .on_hover_text("Closes this window while staying connected to the room.")
            .clicked()
        {
            menus.multiplayer_open = false;
        }
    });
}

fn draw_download_play_section(
    ui: &mut egui::Ui,
    menus: &mut Menus,
    download_play: &DlpView,
    actions: &mut Vec<Action>,
) {
    section_card(ui, |ui| {
        ui.label(RichText::new("Download Play").strong().size(13.0).color(INK));
        ui.add_space(4.0);
        match &download_play.doing {
            Some((doing, progress)) => {
                ui.label(RichText::new(doing).color(INK));
                if let Some(fraction) = progress {
                    ui.add_space(4.0);
                    ui.add(egui::ProgressBar::new(*fraction).show_percentage());
                }
                ui.add_space(6.0);
                if parchment_button(ui, "Leave", vec2(92.0, 26.0), false).clicked() {
                    actions.push(Action::DlpLeave);
                }
            }
            None if download_play.offers.is_empty() => {
                ui.label(
                    RichText::new(
                        "No Download Play host is offering a game yet. Start Download Play from inside a game.",
                    )
                    .small()
                    .color(Color32::from_rgb(92, 82, 74)),
                );
            }
            None => {
                for (index, offer) in download_play.offers.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if let Some(pixels) = &offer.icon {
                            let texture = menus.dlp_icons.entry(offer.child).or_insert_with(|| {
                                let image = egui::ColorImage::from_rgba_unmultiplied(
                                    [ICON_SIZE, ICON_SIZE],
                                    pixels,
                                );
                                ui.ctx().load_texture(
                                    format!("download play {:016X}", offer.child),
                                    image,
                                    egui::TextureOptions::LINEAR,
                                )
                            });
                            ui.add(
                                egui::Image::new(&*texture).fit_to_exact_size(Vec2::splat(32.0)),
                            );
                        }
                        ui.vertical(|ui| {
                            ui.label(RichText::new(&offer.title).strong().color(INK));
                            ui.label(
                                RichText::new(format!(
                                    "from {}, {} of {} joined",
                                    offer.host, offer.guests, offer.most
                                ))
                                .small()
                                .color(Color32::from_rgb(88, 78, 70)),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(offer.blocked.is_none(), |ui| {
                                if parchment_button(ui, "Join", vec2(74.0, 26.0), false)
                                    .clicked()
                                {
                                    actions.push(Action::DlpJoin(index));
                                }
                            });
                        });
                    });
                    if let Some(why) = &offer.blocked {
                        ui.label(RichText::new(why).small().color(RED));
                    }
                }
            }
        }
    });
}

fn draw_disconnected_tabs(
    ui: &mut egui::Ui,
    menus: &mut Menus,
    settings: &mut Settings,
    lan_rooms: &[DiscoveredLanRoom],
    scroll_max_h: f32,
    actions: &mut Vec<Action>,
) {
    let gap = 6.0;
    let avail_w = ui.available_width();
    let tab_w = ((avail_w - gap * 3.0) / 4.0).floor().max(64.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (idx, tab) in MpTab::ALL.iter().enumerate() {
            if idx > 0 {
                ui.add_space(gap);
            }
            let disabled = *tab == MpTab::PretendoOnline;
            let selected = !disabled && menus.mp_ui.tab == *tab;
            let resp = ui
                .add_enabled_ui(!disabled, |ui| {
                    crate::menus::parchment_tab_button(ui, tab.label(), vec2(tab_w, 28.0), selected)
                })
                .inner;
            if disabled {
                resp.on_disabled_hover_text(
                    "Pretendo Online (Together → Far Away) is disabled for now. Use Public Rooms, Invite / Friends, or LAN instead.",
                );
            } else if resp.clicked() {
                menus.mp_ui.select_tab(*tab);
            }
        }
    });
    ui.add_space(10.0);

    let tab_eased = menus.mp_ui.step_tab_anim(ui.ctx());
    let tab_alpha = (0.18 + 0.82 * tab_eased).clamp(0.0, 1.0);
    let tab_shift = ((1.0 - tab_eased) * 22.0 * menus.mp_ui.tab_dir).clamp(-22.0, 22.0);

    let min_scroll_h = match menus.mp_ui.tab {
        MpTab::InviteFriends | MpTab::Lan | MpTab::PublicRooms => scroll_max_h.min(390.0),
        MpTab::PretendoOnline => scroll_max_h.min(260.0),
    };
    let scroll_out = egui::ScrollArea::vertical()
        .id_salt(("mp_disconnected_scroll", menus.mp_ui.tab.index()))
        .min_scrolled_height(min_scroll_h)
        .max_height(scroll_max_h)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.multiply_opacity(tab_alpha);
            let content_w = ui.available_width();
            let base_rect = ui.available_rect_before_wrap();
            let shifted_rect = egui::Rect::from_min_size(
                egui::pos2(base_rect.min.x + tab_shift, base_rect.min.y),
                vec2(content_w, base_rect.height().max(1.0)),
            );
            let inner_resp = ui.scope_builder(egui::UiBuilder::new().max_rect(shifted_rect), |ui| {
                ui.set_width(content_w);
                match menus.mp_ui.tab {
                    MpTab::InviteFriends => draw_invite_friends_tab(ui, menus, settings, actions),
                    MpTab::Lan => draw_lan_tab(ui, menus, settings, lan_rooms, actions),
                    MpTab::PublicRooms => {
                        if !menus.mp_ui.ws_rooms_fetched && !menus.mp_ui.ws_rooms_loading {
                            menus.mp_ui.ws_rooms_fetched = true;
                            actions.push(Action::RefreshWsPublicRooms);
                        }
                        draw_public_rooms_tab(ui, menus, settings, actions);
                    }
                    MpTab::PretendoOnline => draw_pretendo_tab(ui, menus, settings),
                }
            });
            let used_h = (inner_resp.response.rect.max.y - base_rect.min.y).max(0.0);
            ui.allocate_space(vec2(content_w, (used_h - (ui.cursor().min.y - base_rect.min.y)).max(0.0)));
        });
    crate::pad_nav::record_active_scroll(
        ui.ctx(),
        ui.layer_id(),
        scroll_out.id,
        scroll_out.inner_rect,
        scroll_out.content_size,
    );
}

fn draw_invite_friends_tab(
    ui: &mut egui::Ui,
    menus: &mut Menus,
    settings: &mut Settings,
    actions: &mut Vec<Action>,
) {
    section_card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.checkbox(&mut settings.p2p_hide_ip, "");
            ui.label(
                RichText::new("Hide IP (Private Cloud Relay) for Host & Join")
                    .strong()
                    .small()
                    .color(INK),
            );
            if settings.p2p_hide_ip {
                draw_pill(
                    ui,
                    "IP Protected",
                    Color32::from_rgb(232, 245, 232),
                    Color32::from_rgb(24, 110, 48),
                    Color32::from_rgb(88, 168, 108),
                );
            }
        });
        ui.label(
            RichText::new(if settings.p2p_hide_ip {
                "Routes unlisted private rooms through our encrypted cloud relay so nobody sees each other's IP address."
            } else {
                "Direct hole-punched Iroh P2P enabled for lowest ping (trusted friends only)."
            })
            .size(11.0)
            .color(Color32::from_rgb(96, 86, 78)),
        );
    });

    ui.add_space(8.0);

    // Clear 2-mode segmented toggle: Join a Room vs. Host a Room.
    let gap = 6.0;
    let half_w = ((ui.available_width() - gap) * 0.5).floor().max(110.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if parchment_button(
            ui,
            "Join a Room",
            vec2(half_w, 28.0),
            !menus.mp_ui.invite_host_mode,
        )
        .clicked()
        {
            menus.mp_ui.invite_host_mode = false;
        }
        ui.add_space(gap);
        if parchment_button(
            ui,
            "Host a Room",
            vec2(half_w, 28.0),
            menus.mp_ui.invite_host_mode,
        )
        .clicked()
        {
            menus.mp_ui.invite_host_mode = true;
        }
    });

    ui.add_space(8.0);

    if menus.mp_ui.invite_host_mode {
        section_card(ui, |ui| {
            ui.label(RichText::new("Host Private Room").strong().size(14.0).color(INK));
            ui.label(
                RichText::new(if settings.p2p_hide_ip {
                    "Creates an unlisted invite-code room on our IP-protected cloud relay."
                } else {
                    "Zero port-forwarding peer-to-peer room using encrypted Iroh QUIC."
                })
                .small()
                .color(Color32::from_rgb(88, 78, 70)),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let label_w = 82.0;
                ui.add_sized(
                    vec2(label_w, 24.0),
                    egui::Label::new(RichText::new("Room Name").color(INK)),
                );
                let field_w = (ui.available_width() - 6.0).max(120.0);
                singleline_input(ui, &mut settings.room_name, field_w, 24.0, |e| {
                    e.hint_text("Skyworld Room")
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let label_w = 82.0;
                ui.add_sized(
                    vec2(label_w, 24.0),
                    egui::Label::new(RichText::new("Password").color(INK)),
                );
                let field_w = (ui.available_width() - 6.0).max(120.0);
                singleline_input(ui, &mut menus.room_password, field_w, 24.0, |e| {
                    e.password(true).hint_text("Optional")
                });
            });
            ui.add_space(10.0);
            if parchment_button(ui, "Create Room & Get Invite Code", vec2(236.0, 30.0), true)
                .clicked()
            {
                actions.push(Action::HostP2pRoom);
            }
        });
    } else {
        section_card(ui, |ui| {
            ui.label(
                RichText::new("Join with Invite Code")
                    .strong()
                    .size(14.0)
                    .color(INK),
            );
            ui.label(
                RichText::new("Paste the host's Invite Code and enter the room password if one was set.")
                    .small()
                    .color(Color32::from_rgb(88, 78, 70)),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let label_w = 82.0;
                ui.add_sized(
                    vec2(label_w, 26.0),
                    egui::Label::new(RichText::new("Invite Code").color(INK)),
                );
                let field_w = (ui.available_width() - 6.0).max(120.0);
                singleline_input(ui, &mut menus.mp_ui.invite_input, field_w, 26.0, |e| {
                    e.font(egui::TextStyle::Monospace).hint_text("endpoint...")
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let label_w = 82.0;
                ui.add_sized(
                    vec2(label_w, 24.0),
                    egui::Label::new(RichText::new("Password").color(INK)),
                );
                let field_w = (ui.available_width() - 6.0).max(120.0);
                singleline_input(ui, &mut menus.mp_ui.join_password, field_w, 24.0, |e| {
                    e.password(true).hint_text("Optional (if locked)")
                });
            });
            ui.add_space(10.0);
            let can_join = !menus.mp_ui.invite_input.trim().is_empty();
            ui.add_enabled_ui(can_join, |ui| {
                if parchment_button(ui, "Join Room", vec2(148.0, 30.0), true).clicked() {
                    let invite_code = menus.mp_ui.invite_input.trim().to_owned();
                    let password = menus.mp_ui.join_password.clone();
                    actions.push(Action::JoinP2pRoom { invite_code, password });
                }
            });
        });
    }
}

fn draw_lan_tab(
    ui: &mut egui::Ui,
    menus: &mut Menus,
    settings: &mut Settings,
    lan_rooms: &[DiscoveredLanRoom],
    actions: &mut Vec<Action>,
) {
    section_card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Local Network (LAN)")
                        .strong()
                        .size(14.0)
                        .color(INK),
                );
                ui.label(
                    RichText::new("Broadcasts directly on your Wi-Fi / Ethernet via UDP 24874.")
                        .small()
                        .color(Color32::from_rgb(88, 78, 70)),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if parchment_button(ui, "Host on LAN", vec2(126.0, 30.0), true).clicked() {
                    actions.push(Action::HostLanRoom);
                }
            });
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Room Name").small().color(INK));
            singleline_input(ui, &mut settings.room_name, 140.0, 22.0, |e| {
                e.hint_text("Zakuro LAN")
            });
            ui.add_space(8.0);
            ui.label(RichText::new("Password").small().color(INK));
            let pw_w = ui.available_width().max(80.0);
            singleline_input(ui, &mut menus.room_password, pw_w, 22.0, |e| {
                e.password(true).hint_text("Optional")
            });
        });
    });

    ui.add_space(8.0);

    section_card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Nearby LAN Rooms").strong().size(13.5).color(INK));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spinner();
            });
        });
        ui.add_space(6.0);
        if matches!(menus.mp_ui.pending_locked_join, Some(PendingLockedJoin::Lan { .. })) {
            draw_locked_join_prompt(ui, menus, actions);
        }
        if lan_rooms.is_empty() {
            ui.label(
                RichText::new("Listening for hosts on your local network...")
                    .small()
                    .color(Color32::from_rgb(96, 86, 78)),
            );
        } else {
            for discovered in lan_rooms {
                let b = &discovered.beacon;
                egui::Frame::new()
                    .fill(PAPER)
                    .stroke(Stroke::new(1.0, PAPER_SHADOW))
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    draw_lock_icon(ui, b.has_password);
                                    ui.label(RichText::new(&b.room_name).strong().color(INK));
                                });
                                let detail = if b.game_name.is_empty() {
                                    format!(
                                        "Host: {} · {}/{} · {}",
                                        b.host_nickname,
                                        b.player_count,
                                        b.max_players,
                                        discovered.connect_address()
                                    )
                                } else {
                                    format!(
                                        "{} · Host: {} · {}/{}",
                                        b.game_name, b.host_nickname, b.player_count, b.max_players
                                    )
                                };
                                ui.label(
                                    RichText::new(detail)
                                        .small()
                                        .color(Color32::from_rgb(86, 76, 68)),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if parchment_button(ui, "Join", vec2(74.0, 26.0), true)
                                        .clicked()
                                    {
                                        if b.has_password {
                                            menus.mp_ui.pending_locked_join =
                                                Some(PendingLockedJoin::Lan {
                                                    address: discovered.connect_address(),
                                                    room_name: b.room_name.clone(),
                                                });
                                            menus.mp_ui.locked_join_password.clear();
                                            menus.mp_ui.locked_join_focus_requested = true;
                                        } else {
                                            menus.room_password.clear();
                                            actions.push(Action::JoinDirectRoom(
                                                discovered.connect_address(),
                                            ));
                                        }
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(4.0);
            }
        }
    });

    ui.add_space(8.0);

    section_card(ui, |ui| {
        let toggle_label = if menus.mp_ui.direct_drawer_open {
            "v Direct IP / Port"
        } else {
            "> Direct IP / Port"
        };
        if ui
            .add(
                egui::Button::new(RichText::new(toggle_label).strong().size(13.0).color(INK))
                    .frame(false),
            )
            .clicked()
        {
            menus.mp_ui.direct_drawer_open = !menus.mp_ui.direct_drawer_open;
        }
        if menus.mp_ui.direct_drawer_open {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Address").color(INK));
                let btn_w = 104.0;
                let field_w = (ui.available_width() - btn_w - 8.0).max(120.0);
                singleline_input(ui, &mut settings.room_address, field_w, 24.0, |e| {
                    e.hint_text("192.168.1.10:24873")
                });
                ui.add_space(4.0);
                let can_join = !settings.room_address.trim().is_empty();
                ui.add_enabled_ui(can_join, |ui| {
                    if parchment_button(ui, "Join Direct", vec2(btn_w, 26.0), false).clicked() {
                        actions.push(Action::JoinDirectRoom(
                            settings.room_address.trim().to_owned(),
                        ));
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Host TCP Port").small().color(INK));
                ui.add(egui::DragValue::new(&mut settings.room_port).range(1024..=65535));
            });
        }
    });
}

fn draw_room_chat_section(
    ui: &mut egui::Ui,
    menus: &mut Menus,
    chat_lines: &[String],
    actions: &mut Vec<Action>,
) {
    section_card(ui, |ui| {
        ui.label(RichText::new("Room Chat & Status").strong().size(13.0).color(INK));
        ui.add_space(4.0);
        egui::Frame::new()
            .fill(PAPER)
            .stroke(Stroke::new(1.0, PAPER_SHADOW))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let chat_scroll = egui::ScrollArea::vertical()
                    .id_salt("mp_room_chat_scroll")
                    .max_height(84.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if chat_lines.is_empty() {
                            ui.label(
                                RichText::new("No chat messages yet.")
                                    .small()
                                    .color(Color32::from_rgb(112, 102, 92)),
                            );
                        } else {
                            for line in chat_lines {
                                let color = if line.starts_with("* ") {
                                    Color32::from_rgb(108, 86, 52)
                                } else {
                                    INK
                                };
                                ui.label(RichText::new(line).small().color(color));
                            }
                        }
                    });
                crate::ui_sfx::track_scroll(ui.ctx(), chat_scroll.id, chat_scroll.state.offset.y);
            });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let btn_w = 72.0;
            let field_w = (ui.available_width() - btn_w - 8.0).max(120.0);
            let resp = singleline_input(ui, &mut menus.mp_ui.chat_input, field_w, 24.0, |e| {
                e.char_limit(crate::citra_room::MAX_CITRA_CHAT_MESSAGE_BYTES)
                    .hint_text("Send message to room...")
            });
            let enter_send =
                resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(4.0);
            let can_send = !menus.mp_ui.chat_input.trim().is_empty();
            let clicked = ui
                .add_enabled_ui(can_send, |ui| {
                    parchment_button(ui, "Send", vec2(btn_w, 26.0), false).clicked()
                })
                .inner;
            if can_send && (clicked || enter_send) {
                let text = menus.mp_ui.chat_input.trim().to_owned();
                menus.mp_ui.chat_input.clear();
                actions.push(Action::SendRoomChat(text));
            }
        });
    });
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let clean: String = s.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect();
    let trimmed = clean.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let head: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

fn draw_public_rooms_tab(
    ui: &mut egui::Ui,
    menus: &mut Menus,
    settings: &mut Settings,
    actions: &mut Vec<Action>,
) {
    // Primary section: IP-protected Public Rooms hosted on Cloudflare Durable Objects.
    section_card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Uprising Public Rooms")
                    .strong()
                    .size(14.0)
                    .color(INK),
            );
            draw_pill(
                ui,
                "IP Protected",
                Color32::from_rgb(232, 245, 232),
                Color32::from_rgb(24, 110, 48),
                Color32::from_rgb(88, 168, 108),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !menus.mp_ui.ws_host_open {
                    if menus.mp_ui.ws_rooms_loading {
                        ui.spinner();
                    } else if parchment_button(ui, "Refresh", vec2(74.0, 24.0), false).clicked() {
                        actions.push(Action::RefreshWsPublicRooms);
                    }
                }
            });
        });
        ui.add_space(3.0);
        ui.label(
            RichText::new(
                "Cloud-relayed rooms — neither hosts nor players ever see each other's IP address.",
            )
            .small()
            .color(Color32::from_rgb(88, 78, 70)),
        );
        ui.add_space(8.0);

        // Clear 2-mode segmented toggle: Browse & Join vs. Create Public Room.
        let gap = 6.0;
        let half_w = ((ui.available_width() - gap) * 0.5).floor().max(110.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if parchment_button(
                ui,
                "Browse & Join",
                vec2(half_w, 28.0),
                !menus.mp_ui.ws_host_open,
            )
            .clicked()
            {
                menus.mp_ui.ws_host_open = false;
            }
            ui.add_space(gap);
            if parchment_button(
                ui,
                "Create Public Room",
                vec2(half_w, 28.0),
                menus.mp_ui.ws_host_open,
            )
            .clicked()
            {
                menus.mp_ui.ws_host_open = true;
            }
        });

        ui.add_space(8.0);

        if menus.mp_ui.ws_host_open {
            egui::Frame::new()
                .fill(PAPER)
                .stroke(Stroke::new(1.0, PAPER_SHADOW))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            vec2(78.0, 24.0),
                            egui::Label::new(RichText::new("Room Name").small().color(INK)),
                        );
                        let w = (ui.available_width() - 4.0).max(120.0);
                        singleline_input(ui, &mut settings.room_name, w, 24.0, |e| {
                            e.hint_text("Skyworld Together")
                        });
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            vec2(78.0, 24.0),
                            egui::Label::new(RichText::new("Note").small().color(INK)),
                        );
                        let w = (ui.available_width() - 4.0).max(120.0);
                        singleline_input(ui, &mut menus.mp_ui.ws_room_desc, w, 24.0, |e| {
                            e.hint_text("Optional (e.g. Light vs. Dark, all regions)")
                        });
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            vec2(78.0, 24.0),
                            egui::Label::new(RichText::new("Region").small().color(INK)),
                        );
                        egui::ComboBox::from_id_salt("ws_room_region_combo")
                            .width(124.0)
                            .selected_text(menus.mp_ui.ws_region.label())
                            .show_ui(ui, |ui| {
                                for region in crate::ws_room::RoomRegion::ALL {
                                    ui.selectable_value(
                                        &mut menus.mp_ui.ws_region,
                                        region,
                                        region.label(),
                                    );
                                }
                            });
                        ui.add_space(10.0);
                        ui.label(RichText::new("Max").small().color(INK));
                        egui::ComboBox::from_id_salt("ws_room_max_combo")
                            .width(56.0)
                            .selected_text(format!("{}P", menus.mp_ui.ws_max_players.clamp(2, 6)))
                            .show_ui(ui, |ui| {
                                for n in 2..=6 {
                                    ui.selectable_value(
                                        &mut menus.mp_ui.ws_max_players,
                                        n,
                                        format!("{n}P"),
                                    );
                                }
                            });
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.add_sized(
                            vec2(78.0, 24.0),
                            egui::Label::new(RichText::new("Password").small().color(INK)),
                        );
                        let w = (ui.available_width() - 4.0).max(120.0);
                        singleline_input(ui, &mut menus.mp_ui.ws_host_password, w, 24.0, |e| {
                            e.password(true).hint_text("Optional")
                        });
                    });
                    ui.add_space(8.0);
                    if parchment_button(ui, "Create Public Room", vec2(174.0, 28.0), true).clicked()
                    {
                        actions.push(Action::HostWsPublicRoom {
                            name: settings.room_name.clone(),
                            description: menus.mp_ui.ws_room_desc.clone(),
                            region: menus.mp_ui.ws_region,
                            max_players: menus.mp_ui.ws_max_players.clamp(2, 6),
                            password: menus.mp_ui.ws_host_password.clone(),
                        });
                    }
                });
        } else {
            if matches!(
                menus.mp_ui.pending_locked_join,
                Some(PendingLockedJoin::WsPublic { .. })
            ) {
                draw_locked_join_prompt(ui, menus, actions);
            }

            if let Some(err) = &menus.mp_ui.ws_rooms_error {
                ui.label(RichText::new(err).small().color(RED));
                ui.add_space(4.0);
            }

            if menus.mp_ui.ws_rooms_loading && menus.mp_ui.ws_rooms.is_empty() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Loading IP-protected public rooms...")
                            .small()
                            .color(Color32::from_rgb(88, 78, 70)),
                    );
                });
            } else if menus.mp_ui.ws_rooms.is_empty() {
                ui.label(
                    RichText::new(
                        "No public rooms open right now. Switch to 'Create Public Room' above to open one!",
                    )
                    .small()
                    .color(Color32::from_rgb(96, 86, 78)),
                );
            } else {
                let mut open_prompt: Option<PendingLockedJoin> = None;
                for room in &menus.mp_ui.ws_rooms {
                    egui::Frame::new()
                        .fill(PAPER)
                        .stroke(Stroke::new(1.0, PAPER_SHADOW))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        draw_lock_icon(ui, room.has_password);
                                        ui.label(
                                            RichText::new(truncate_preview(&room.name, 36))
                                                .strong()
                                                .color(INK),
                                        );
                                        draw_pill(
                                            ui,
                                            room.display_region(),
                                            Color32::from_rgb(234, 242, 252),
                                            Color32::from_rgb(32, 74, 135),
                                            Color32::from_rgb(120, 160, 210),
                                        );
                                    });
                                    let meta = if room.host_nickname.is_empty() {
                                        format!("{}/{} players", room.player_count, room.max_players)
                                    } else {
                                        format!(
                                            "Host: {} · {}/{} players",
                                            room.host_nickname, room.player_count, room.max_players
                                        )
                                    };
                                    ui.label(
                                        RichText::new(meta)
                                            .small()
                                            .color(Color32::from_rgb(86, 76, 68)),
                                    );
                                    if !room.description.trim().is_empty() {
                                        ui.label(
                                            RichText::new(truncate_preview(&room.description, 58))
                                                .size(11.0)
                                                .color(Color32::from_rgb(112, 102, 92)),
                                        );
                                    }
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let can_join = !room.is_full();
                                        ui.add_enabled_ui(can_join, |ui| {
                                            let label = if room.is_full() { "Full" } else { "Join" };
                                            if parchment_button(ui, label, vec2(68.0, 26.0), true)
                                                .clicked()
                                            {
                                                if room.has_password {
                                                    open_prompt =
                                                        Some(PendingLockedJoin::WsPublic {
                                                            room_id: room.id.clone(),
                                                            room_name: room.name.clone(),
                                                        });
                                                } else {
                                                    actions.push(Action::JoinWsPublicRoom {
                                                        room_id: room.id.clone(),
                                                        password: String::new(),
                                                    });
                                                }
                                            }
                                        });
                                    },
                                );
                            });
                        });
                    ui.add_space(4.0);
                }
                if let Some(prompt) = open_prompt {
                    menus.mp_ui.pending_locked_join = Some(prompt);
                    menus.mp_ui.locked_join_password.clear();
                    menus.mp_ui.locked_join_focus_requested = true;
                }
            }
        }

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let srv_btn = if menus.mp_ui.ws_server_drawer_open {
                "Hide Custom Server"
            } else {
                "Custom Server..."
            };
            if parchment_button(ui, srv_btn, vec2(138.0, 24.0), false).clicked() {
                menus.mp_ui.ws_server_drawer_open = !menus.mp_ui.ws_server_drawer_open;
            }
        });
        if menus.mp_ui.ws_server_drawer_open {
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(Color32::from_rgb(252, 244, 224))
                .stroke(Stroke::new(1.0, ORANGE))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(
                            "Advanced: Don't change this unless you know what you're doing.",
                        )
                        .strong()
                        .small()
                        .color(Color32::from_rgb(154, 78, 14)),
                    );
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Server URL").small().color(INK));
                        let reset_w = 58.0;
                        let w = (ui.available_width() - reset_w - 8.0).max(120.0);
                        let resp = singleline_input(
                            ui,
                            &mut settings.public_room_server_url,
                            w,
                            24.0,
                            |e| {
                                e.font(egui::TextStyle::Monospace)
                                    .hint_text(crate::ws_room::DEFAULT_PUBLIC_ROOM_URL)
                            },
                        );
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            actions.push(Action::RefreshWsPublicRooms);
                        }
                        if parchment_button(ui, "Reset", vec2(reset_w, 24.0), false).clicked() {
                            settings.public_room_server_url =
                                crate::ws_room::DEFAULT_PUBLIC_ROOM_URL.to_owned();
                            actions.push(Action::RefreshWsPublicRooms);
                        }
                    });
                });
        }
    });

    ui.add_space(8.0);

    // Collapsible secondary drawer: Legacy Citra / Azahar ENet servers.
    section_card(ui, |ui| {
        ui.horizontal(|ui| {
            let toggle_label = if menus.mp_ui.legacy_citra_open {
                "v Legacy Citra / Azahar Servers (UDP ENet)"
            } else {
                "> Legacy Citra / Azahar Servers (UDP ENet)"
            };
            if ui
                .add(
                    egui::Button::new(RichText::new(toggle_label).strong().size(13.0).color(INK))
                        .frame(false),
                )
                .clicked()
            {
                menus.mp_ui.legacy_citra_open = !menus.mp_ui.legacy_citra_open;
                if menus.mp_ui.legacy_citra_open
                    && !menus.mp_ui.public_rooms_fetched
                    && !menus.mp_ui.public_rooms_loading
                {
                    menus.mp_ui.public_rooms_fetched = true;
                    actions.push(Action::RefreshPublicRooms);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                draw_pill(
                    ui,
                    "Direct IP",
                    Color32::from_rgb(252, 244, 224),
                    Color32::from_rgb(166, 98, 12),
                    ORANGE,
                );
            });
        });

        if menus.mp_ui.legacy_citra_open {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Lobby URL").small().color(INK));
                let reset_w = 54.0;
                let ref_w = 72.0;
                let field_w = (ui.available_width() - reset_w - ref_w - 14.0).max(100.0);
                let resp = singleline_input(
                    ui,
                    &mut settings.lobby_api_url,
                    field_w,
                    22.0,
                    |e| {
                        e.font(egui::TextStyle::Monospace)
                            .hint_text(crate::lobby_directory::DEFAULT_LOBBY_URL)
                    },
                );
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    actions.push(Action::RefreshPublicRooms);
                }
                if parchment_button(ui, "Reset", vec2(reset_w, 22.0), false).clicked() {
                    settings.lobby_api_url = crate::lobby_directory::DEFAULT_LOBBY_URL.to_owned();
                    actions.push(Action::RefreshPublicRooms);
                }
                if menus.mp_ui.public_rooms_loading {
                    ui.spinner();
                } else if parchment_button(ui, "Refresh", vec2(ref_w, 22.0), true).clicked() {
                    actions.push(Action::RefreshPublicRooms);
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut settings.lobby_kiu_only, "");
                ui.label(RichText::new("Kid Icarus Only").small().color(INK));
                ui.add_space(10.0);
                ui.label(RichText::new("Password").small().color(INK));
                let pw_w = ui.available_width().max(80.0);
                singleline_input(ui, &mut menus.room_password, pw_w, 22.0, |e| {
                    e.password(true).hint_text("Optional")
                });
            });
            ui.add_space(6.0);
            if matches!(
                menus.mp_ui.pending_locked_join,
                Some(PendingLockedJoin::Citra { .. })
            ) {
                draw_locked_join_prompt(ui, menus, actions);
            }

            let total = menus.mp_ui.public_rooms.len();
            let filtered: Vec<&crate::lobby_directory::PublicRoom> = menus
                .mp_ui
                .public_rooms
                .iter()
                .filter(|r| !settings.lobby_kiu_only || r.is_kiu())
                .collect();

            if let Some(err) = &menus.mp_ui.public_rooms_error {
                ui.label(RichText::new(err).small().color(RED));
                ui.add_space(4.0);
            }

            if menus.mp_ui.public_rooms_loading && total == 0 {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Fetching Azahar/Citra public rooms...")
                            .small()
                            .color(Color32::from_rgb(88, 78, 70)),
                    );
                });
            } else if filtered.is_empty() && total > 0 {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "No KIU rooms online ({total} other Azahar/Citra rooms)."
                        ))
                        .small()
                        .color(Color32::from_rgb(88, 78, 70)),
                    );
                    if parchment_button(ui, "Show All", vec2(78.0, 22.0), false).clicked() {
                        settings.lobby_kiu_only = false;
                    }
                });
            } else if filtered.is_empty() {
                ui.label(
                    RichText::new("No Azahar/Citra rooms found.")
                        .small()
                        .color(Color32::from_rgb(96, 86, 78)),
                );
            } else {
                let mut open_citra_prompt: Option<PendingLockedJoin> = None;
                for room in filtered {
                    egui::Frame::new()
                        .fill(PAPER)
                        .stroke(Stroke::new(1.0, PAPER_SHADOW))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        draw_lock_icon(ui, room.has_password);
                                        ui.label(
                                            RichText::new(truncate_preview(&room.name, 40))
                                                .strong()
                                                .color(INK),
                                        );
                                        if room.is_kiu() {
                                            draw_pill(
                                                ui,
                                                "KIU",
                                                Color32::from_rgb(232, 245, 232),
                                                Color32::from_rgb(24, 110, 48),
                                                Color32::from_rgb(88, 168, 108),
                                            );
                                        }
                                    });
                                    let game_label = if room.preferred_game_name.is_empty() {
                                        "Any 3DS Title"
                                    } else {
                                        room.preferred_game_name.as_str()
                                    };
                                    let meta = format!(
                                        "{game_label} · {}/{} players",
                                        room.players.len(),
                                        room.max_players
                                    );
                                    ui.label(
                                        RichText::new(truncate_preview(&meta, 56))
                                            .small()
                                            .color(Color32::from_rgb(86, 76, 68)),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let can_join = !room.is_full();
                                        ui.add_enabled_ui(can_join, |ui| {
                                            let label = if room.is_full() { "Full" } else { "Join" };
                                            if parchment_button(ui, label, vec2(68.0, 26.0), true)
                                                .clicked()
                                            {
                                                if room.has_password {
                                                    open_citra_prompt =
                                                        Some(PendingLockedJoin::Citra {
                                                            address: room.connect_address(),
                                                            room_name: room.name.clone(),
                                                        });
                                                } else {
                                                    actions.push(Action::JoinCitraRoom {
                                                        address: room.connect_address(),
                                                        password: String::new(),
                                                    });
                                                }
                                            }
                                        });
                                    },
                                );
                            });
                        });
                    ui.add_space(4.0);
                }
                if let Some(prompt) = open_citra_prompt {
                    menus.mp_ui.pending_locked_join = Some(prompt);
                    menus.mp_ui.locked_join_password.clear();
                    menus.mp_ui.locked_join_focus_requested = true;
                }
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Direct Server").small().color(INK));
                let btn_w = 96.0;
                let field_w = (ui.available_width() - btn_w - 8.0).max(110.0);
                singleline_input(ui, &mut settings.citra_room_address, field_w, 24.0, |e| {
                    e.hint_text("host:24872")
                });
                ui.add_space(4.0);
                let can_join = !settings.citra_room_address.trim().is_empty();
                ui.add_enabled_ui(can_join, |ui| {
                    if parchment_button(ui, "Join Azahar", vec2(btn_w, 24.0), true).clicked() {
                        actions.push(Action::JoinCitraRoom {
                            address: settings.citra_room_address.trim().to_owned(),
                            password: menus.room_password.clone(),
                        });
                    }
                });
            });
        }
    });
}

fn draw_pretendo_tab(ui: &mut egui::Ui, menus: &mut Menus, settings: &mut Settings) {
    section_card(ui, |ui| {
        ui.horizontal(|ui| {
            draw_pill(
                ui,
                "Disabled for Now",
                Color32::from_rgb(232, 226, 216),
                Color32::from_rgb(108, 98, 88),
                Color32::from_rgb(176, 166, 152),
            );
        });
        ui.add_space(6.0);
        ui.label(
            RichText::new("Pretendo Network Online")
                .strong()
                .size(15.0)
                .color(Color32::from_rgb(112, 102, 92)),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Pretendo Online (Together → Far Away) requires real 3DS hardware keys and is disabled for now. Use Public Rooms, Invite / Friends, or LAN for zero-setup online multiplayer.",
            )
            .color(Color32::from_rgb(104, 96, 88)),
        );
        ui.add_space(10.0);
        ui.add_enabled_ui(false, |ui| {
            ui.label(RichText::new("Online Mode").small().strong().color(INK));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let modes = [
                    (zakuro_core::OnlineMode::Offline, "Offline"),
                    (zakuro_core::OnlineMode::Pretendo, "Pretendo"),
                    (zakuro_core::OnlineMode::Custom, "Custom Server"),
                ];
                let gap = 8.0;
                let btn_w = ((ui.available_width() - gap * 2.0) / 3.0).max(96.0);
                ui.spacing_mut().item_spacing.x = 0.0;
                for (idx, (mode, label)) in modes.iter().enumerate() {
                    if idx > 0 {
                        ui.add_space(gap);
                    }
                    let selected = settings.online_mode == *mode;
                    let _ = parchment_button(ui, label, vec2(btn_w, 28.0), selected);
                }
            });
        });
        ui.add_space(10.0);
        if parchment_button(ui, "Go to Invite / Friends", vec2(176.0, 28.0), false).clicked() {
            menus.mp_ui.tab = MpTab::InviteFriends;
        }
    });
}

/// Screen anchor for the connected-room status badge so it never overlaps KIU UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomBadgeAnchor {
    TopRight,
    TopCenter,
    BottomRight,
}

/// Draws the subtle gameplay/menu badge when connected to a room.
/// Returns `true` when clicked to open the Multiplayer modal.
pub fn draw_room_badge(
    ctx: &egui::Context,
    room: &RoomView,
    anchor: RoomBadgeAnchor,
    right_offset: f32,
    vert_offset: f32,
) -> bool {
    let mut clicked = false;
    let (align, offset) = match anchor {
        RoomBadgeAnchor::TopRight => (Align2::RIGHT_TOP, vec2(-right_offset, vert_offset)),
        RoomBadgeAnchor::TopCenter => (Align2::CENTER_TOP, vec2(right_offset, vert_offset)),
        RoomBadgeAnchor::BottomRight => (Align2::RIGHT_BOTTOM, vec2(-right_offset, -vert_offset)),
    };
    egui::Area::new(egui::Id::new("room_status_badge"))
        .order(egui::Order::Foreground)
        .anchor(align, offset)
        .show(ctx, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            let frame = egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(26, 20, 18, 210))
                .stroke(Stroke::new(
                    1.2,
                    Color32::from_rgba_unmultiplied(235, 175, 72, 215),
                ))
                .corner_radius(6)
                .inner_margin(Margin::symmetric(9, 4))
                .shadow(egui::Shadow {
                    offset: [2, 2],
                    blur: 0,
                    spread: 0,
                    color: Color32::from_black_alpha(120),
                });
            let inner = frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_min_height(18.0);
                    ui.spacing_mut().item_spacing.x = 5.0;
                    let (dot_rect, _) =
                        ui.allocate_exact_size(vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter().circle_filled(
                        dot_rect.center(),
                        3.5,
                        Color32::from_rgb(86, 214, 118),
                    );
                    let summary = match (room.is_host, room.ping_ms, room.path_badge) {
                        (true, Some(ms), _) => {
                            format!("Room · {}P · Host · {ms} ms", room.members.len())
                        }
                        (true, None, _) => format!("Room · {}P · Host", room.members.len()),
                        (false, Some(ms), Some(path)) => {
                            format!("Room · {}P · {ms} ms · {path}", room.members.len())
                        }
                        (false, Some(ms), None) => format!("Room · {}P · {ms} ms", room.members.len()),
                        (false, None, Some(path)) => format!("Room · {}P · {path}", room.members.len()),
                        (false, None, None) => format!("Room · {}P", room.members.len()),
                    };
                    ui.label(
                        RichText::new(summary)
                            .size(11.5)
                            .strong()
                            .color(PAPER),
                    );
                });
            });
            let resp = ui
                .interact(inner.response.rect, ui.id().with("badge_click"), egui::Sense::click())
                .on_hover_text("Click to open Multiplayer room details")
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                clicked = true;
            }
        });
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::net::Ipv4Addr;
    use std::path::Path;

    fn render_scene(
        save_to: &Path,
        draw: impl FnMut(&egui::Context),
    ) -> Option<egui::Rect> {
        let mut draw = draw;
        const W: u32 = 1280;
        const H: u32 = 720;
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        for candidate in [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        ] {
            if let Ok(bytes) = std::fs::read(candidate) {
                fonts.font_data.insert(
                    "sys_fallback".to_owned(),
                    egui::FontData::from_owned(bytes).into(),
                );
                for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                    fonts
                        .families
                        .entry(family)
                        .or_default()
                        .push("sys_fallback".to_owned());
                }
                ctx.set_fonts(fonts);
                break;
            }
        }

        let mut textures: HashMap<egui::TextureId, (u32, u32, Vec<[u8; 4]>)> = HashMap::new();
        let mut final_primitives = Vec::new();
        for frame in 0..4 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(W as f32, H as f32),
                    )),
                    time: Some(frame as f64 * 0.15),
                    ..Default::default()
                },
                |ui| draw(ui.ctx()),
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
            if frame == 3 {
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
                let bx0 = v0.pos.x.min(v1.pos.x).min(v2.pos.x).floor() as i32;
                let bx1 = v0.pos.x.max(v1.pos.x).max(v2.pos.x).ceil() as i32;
                let by0 = v0.pos.y.min(v1.pos.y).min(v2.pos.y).floor() as i32;
                let by1 = v0.pos.y.max(v1.pos.y).max(v2.pos.y).ceil() as i32;
                let (bx0, bx1, by0, by1) =
                    (bx0.max(cx0), bx1.min(cx1 - 1), by0.max(cy0), by1.min(cy1 - 1));
                if bx0 > bx1 || by0 > by1 {
                    continue;
                }
                let area = (v1.pos.x - v0.pos.x) * (v2.pos.y - v0.pos.y)
                    - (v2.pos.x - v0.pos.x) * (v1.pos.y - v0.pos.y);
                if area.abs() < 1e-5 {
                    continue;
                }
                let inv_area = 1.0 / area;
                let (c0, c1, c2) = (v0.color.to_array(), v1.color.to_array(), v2.color.to_array());
                for py in by0..=by1 {
                    let y = py as f32 + 0.5;
                    for px in bx0..=bx1 {
                        let x = px as f32 + 0.5;
                        let w0 = ((v1.pos.x - x) * (v2.pos.y - y)
                            - (v2.pos.x - x) * (v1.pos.y - y))
                            * inv_area;
                        let w1 = ((v2.pos.x - x) * (v0.pos.y - y)
                            - (v0.pos.x - x) * (v2.pos.y - y))
                            * inv_area;
                        let w2 = 1.0 - w0 - w1;
                        if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                            continue;
                        }
                        let tex = sample_tex(
                            mesh.texture_id,
                            w0 * v0.uv.x + w1 * v1.uv.x + w2 * v2.uv.x,
                            w0 * v0.uv.y + w1 * v1.uv.y + w2 * v2.uv.y,
                        );
                        let mut sr = [0.0f32; 4];
                        for i in 0..4 {
                            let vc = (w0 * c0[i] as f32
                                + w1 * c1[i] as f32
                                + w2 * c2[i] as f32)
                                / 255.0;
                            sr[i] = vc * tex[i];
                        }
                        let dst = &mut fb[(py as u32 * W + px as u32) as usize];
                        let inv_a = (1.0 - sr[3]).clamp(0.0, 1.0);
                        dst[0] = ((sr[0] + (dst[0] as f32 / 255.0) * inv_a) * 255.0)
                            .round()
                            .clamp(0.0, 255.0) as u8;
                        dst[1] = ((sr[1] + (dst[1] as f32 / 255.0) * inv_a) * 255.0)
                            .round()
                            .clamp(0.0, 255.0) as u8;
                        dst[2] = ((sr[2] + (dst[2] as f32 / 255.0) * inv_a) * 255.0)
                            .round()
                            .clamp(0.0, 255.0) as u8;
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
        img.save(save_to).expect("saved multiplayer preview PNG");
        ctx.memory(|m| m.area_rect(egui::Id::new("kiu_multiplayer_modal")))
    }

    #[test]
    fn render_multiplayer_modal_tabs_connected_and_badge_qa_screenshots() {
        let out_dir = std::env::var_os("KIU_MP_QA_OUT_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("kiu_mp_qa_screenshots"));
        let out_dir = out_dir.as_path();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let mut settings = Settings::default();
        settings.nickname = "Pit".into();
        settings.room_name = "Palutena Lobby".into();

        let lan_sample = vec![DiscoveredLanRoom {
            beacon: crate::lan_discovery::LanBeacon {
                magic: crate::lan_discovery::LAN_MAGIC.into(),
                nonce: 42,
                room_name: "Skyworld Arena".into(),
                host_nickname: "DarkPit".into(),
                tcp_port: 24873,
                player_count: 3,
                max_players: 6,
                has_password: false,
                game_name: "Kid Icarus: Uprising".into(),
                protocol_version: zakuro_core::room::PROTOCOL_VERSION,
            },
            host_ip: Ipv4Addr::new(192, 168, 1, 24),
            last_seen: Instant::now(),
        }];

        let sample_public_rooms = vec![
            crate::lobby_directory::PublicRoom {
                id: "kiu-1".into(),
                name: "Skyworld Arena · Light vs. Dark".into(),
                description: "USA + EUR cross-region friendly matches, join via Nearby!".into(),
                owner: "Palutena".into(),
                address: "198.51.100.10".into(),
                port: 24872,
                preferred_game_name: "Kid Icarus: Uprising".into(),
                preferred_game_id: 0x0004_0000_0003_0100,
                max_players: 6,
                net_version: 4,
                has_password: false,
                players: vec![
                    crate::lobby_directory::PublicRoomPlayer {
                        nickname: "Pit_".into(),
                        game_name: "Kid Icarus: Uprising".into(),
                        game_id: 0x0004_0000_0003_0100,
                    },
                    crate::lobby_directory::PublicRoomPlayer {
                        nickname: "DarkPit".into(),
                        game_name: "Kid Icarus: Uprising".into(),
                        game_id: 0x0004_0000_0003_0200,
                    },
                ],
            },
            crate::lobby_directory::PublicRoom {
                id: "kiu-2".into(),
                name: "Viridi's Sanctuary (Weekend Tourney)".into(),
                description: "Password in Discord #tourney channel".into(),
                owner: "Viridi".into(),
                address: "198.51.100.24".into(),
                port: 24875,
                preferred_game_name: "Kid Icarus: Uprising".into(),
                preferred_game_id: 0x0004_0000_0003_0200,
                max_players: 6,
                net_version: 4,
                has_password: true,
                players: vec![],
            },
        ];

        let sample_ws_rooms = vec![
            crate::ws_room::WsPublicRoom {
                id: "rm_0123456789abcdef".into(),
                name: "Skyworld Arena · Light vs. Dark".into(),
                description: "USA + EUR cross-region friendly matches".into(),
                region: "enam".into(),
                region_label: "NA-East".into(),
                host_nickname: "Palutena".into(),
                has_password: false,
                player_count: 3,
                max_players: 6,
                protocol_version: 2,
                created_at: 1796460000,
            },
            crate::ws_room::WsPublicRoom {
                id: "rm_fedcba9876543210".into(),
                name: "Viridi's Reset Bomb FFA".into(),
                description: "Password in Discord #tourney".into(),
                region: "weur".into(),
                region_label: "EU".into(),
                host_nickname: "Viridi".into(),
                has_password: true,
                player_count: 2,
                max_players: 6,
                protocol_version: 2,
                created_at: 1796460100,
            },
        ];

        for (tab, filename) in [
            (MpTab::InviteFriends, "qa_mp_invite_tab.png"),
            (MpTab::Lan, "qa_mp_lan_tab.png"),
            (MpTab::PublicRooms, "qa_mp_public_tab.png"),
            (MpTab::PretendoOnline, "qa_mp_pretendo_tab.png"),
        ] {
            let mut menus = Menus::default();
            menus.kiu_mode = true;
            menus.multiplayer_open = true;
            menus.mp_ui.tab = tab;
            menus.mp_ui.direct_drawer_open = tab == MpTab::Lan;
            menus.mp_ui.ws_rooms_fetched = true;
            menus.mp_ui.ws_rooms = sample_ws_rooms.clone();
            menus.mp_ui.public_rooms_fetched = true;
            menus.mp_ui.public_rooms = sample_public_rooms.clone();
            let rect = render_scene(&out_dir.join(filename), |ctx| {
                let _ = draw_multiplayer_modal(ctx, &mut menus, &mut settings, None, false, &lan_sample);
            })
            .expect("modal area rect");
            assert!(screen.contains_rect(rect), "{filename}: {rect:?}");
        }

        let room = RoomView {
            name: "Palutena Lobby".into(),
            description: None,
            address: None,
            members: vec![
                RoomMemberView {
                    nickname: "Pit".into(),
                    game: "Kid Icarus: Uprising".into(),
                    mac: [0x02, 0x5A, 0x4B, 0, 0, 1],
                    is_self: true,
                    path_label: None,
                    path_is_direct: false,
                },
                RoomMemberView {
                    nickname: "DarkPit".into(),
                    game: "Kid Icarus: Uprising".into(),
                    mac: [0x02, 0x5A, 0x4B, 0, 0, 2],
                    is_self: false,
                    path_label: Some("Relayed (US-West) · 42 ms".into()),
                    path_is_direct: false,
                },
            ],
            port: None,
            invite_code: Some("endpointaaec1234567890abcdef".into()),
            ping_ms: Some(0),
            transport: "P2P Relay",
            ip_protected: true,
            path_label: None,
            path_badge: None,
            path_is_direct: false,
            region: None,
            is_host: true,
            has_password: true,
            chat_lines: Vec::new(),
            supports_chat: false,
            download_play: None,
        };
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        menus.multiplayer_open = true;
        let conn_rect = render_scene(&out_dir.join("qa_mp_connected_host.png"), |ctx| {
            let _ = draw_multiplayer_modal(ctx, &mut menus, &mut settings, Some(&room), false, &[]);
        })
        .expect("connected modal rect");
        assert!(screen.contains_rect(conn_rect));

        let citra_room = RoomView {
            name: "Skyworld Arena · Light vs. Dark".into(),
            description: Some("USA + EUR cross-region friendly matches".into()),
            address: Some("198.51.100.10:24872".into()),
            members: vec![
                RoomMemberView {
                    nickname: "Pit_".into(),
                    game: "Kid Icarus: Uprising".into(),
                    mac: [0x02, 0x5A, 0x4B, 0, 0, 1],
                    is_self: true,
                    path_label: None,
                    path_is_direct: false,
                },
                RoomMemberView {
                    nickname: "DarkPit".into(),
                    game: "Kid Icarus: Uprising".into(),
                    mac: [0x02, 0x5A, 0x4B, 0, 0, 2],
                    is_self: false,
                    path_label: None,
                    path_is_direct: false,
                },
            ],
            port: None,
            invite_code: None,
            ping_ms: Some(34),
            transport: "Azahar / Citra",
            ip_protected: false,
            path_label: None,
            path_badge: None,
            path_is_direct: false,
            region: None,
            is_host: false,
            has_password: false,
            chat_lines: vec![
                "* Pit_ joined the room".into(),
                "DarkPit: Opening Light vs. Dark lobby in Nearby now!".into(),
                "Pit_: Joining chapter 3v3!".into(),
            ],
            supports_chat: true,
            download_play: None,
        };
        let mut citra_menus = Menus::default();
        citra_menus.kiu_mode = true;
        citra_menus.multiplayer_open = true;
        let citra_rect = render_scene(&out_dir.join("qa_mp_connected_citra.png"), |ctx| {
            let _ = draw_multiplayer_modal(
                ctx,
                &mut citra_menus,
                &mut settings,
                Some(&citra_room),
                false,
                &[],
            );
        })
        .expect("connected citra modal rect");
        assert!(screen.contains_rect(citra_rect), "citra connected fit: {citra_rect:?}");

        // Verify corner badge renders cleanly in top-right without panicking.
        let _ = render_scene(&out_dir.join("qa_mp_corner_badge.png"), |ctx| {
            let _ = draw_room_badge(ctx, &room, RoomBadgeAnchor::TopRight, 10.0, 10.0);
        });

        // Verify short viewport (800x360) stays completely inside viewport.
        let short_ctx = egui::Context::default();
        let short_screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 360.0));
        let mut menus_short = Menus::default();
        menus_short.kiu_mode = true;
        menus_short.multiplayer_open = true;
        for _ in 0..3 {
            short_ctx
                .run_ui(
                    egui::RawInput {
                        screen_rect: Some(short_screen),
                        ..Default::default()
                    },
                    |ui| {
                        let _ = draw_multiplayer_modal(
                            ui.ctx(),
                            &mut menus_short,
                            &mut settings,
                            None,
                            false,
                            &lan_sample,
                        );
                    },
                )
                .drop_without_applying_deltas();
        }
        let short_rect = short_ctx
            .memory(|m| m.area_rect(egui::Id::new("kiu_multiplayer_modal")))
            .expect("short modal rect");
        assert!(short_screen.contains_rect(short_rect), "short fit: {short_rect:?}");
    }
}
