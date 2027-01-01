//! "How StreetPass works" popup, opened from Settings -> System.

use egui::{pos2, vec2, Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui};

use crate::menus::{
    heavy_title, paint_gem, parchment_button, parchment_frame, setup_parchment_visuals, Menus, GEM_BLUE, GEM_GREEN,
    GEM_RED, GEM_YELLOW, INK, PAPER, PAPER_LINE, PAPER_SHADOW,
};

pub(crate) const WINDOW_ID: &str = "kiu streetpass info";
const MUTED: Color32 = Color32::from_rgb(84, 74, 66);

const STEPS: [(&str, &str); 3] = [
    ("Make a gem", "On the main menu, open StreetPass and choose Create Gem. That gem is the one other players can get."),
    ("Play", "Clear a Solo chapter or finish a Together match. Your gem goes into a shared pool and you get one back from another player."),
    ("Collect it", "Your new gem is in StreetPass, under View Gems. Turning it into a weapon costs hearts, as usual."),
];

const NOTES: [&str; 6] = [
    "You get one gem each time, up to 2 every 15 minutes.",
    "Nobody else has to be online. Your gem waits in the pool for up to 30 days.",
    "After a Together match, your gem can come from someone you just played with.",
    "Your gem shows others its weapon, your in-game name and your StreetPass stats.",
    "Turn the relay off and your gem is taken out of the pool.",
    "No internet? You just won't get a gem that time. The game never waits for it.",
];

impl Menus {
    pub fn streetpass_info_modal(&mut self, ctx: &egui::Context) {
        if !self.streetpass_info_open {
            return;
        }
        let screen = ctx.content_rect();
        let mut close = false;
        egui::Area::new(egui::Id::new("kiu streetpass info scrim"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(12, 9, 7, 150));
                close |= resp.clicked();
            });

        let margin = 18_i8;
        let width = (screen.width() - 36.0).clamp(300.0, 620.0);
        let max_height = (screen.height() - 36.0).clamp(240.0, 600.0);
        let window = egui::Window::new(WINDOW_ID)
            .id(egui::Id::new(WINDOW_ID))
            .order(egui::Order::Foreground)
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .frame(parchment_frame(margin, 1.0))
            .min_width(width)
            .max_width(width)
            .max_height(max_height)
            .show(ctx, |ui| {
                setup_parchment_visuals(ui.visuals_mut());
                ui.set_width(width - 2.0 * f32::from(margin));
                let (title, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                heavy_title(ui.painter(), "HOW STREETPASS WORKS", title.center().x, title.min.y, 1.0);

                let scroll = egui::ScrollArea::vertical()
                    .id_salt("kiu_streetpass_info_scroll")
                    .max_height((max_height - 150.0).max(110.0))
                    .show(ui, |ui| {
                        ui.set_width((ui.available_width() - 8.0).max(220.0));
                        trade_animation(ui);
                        ui.add_space(10.0);
                        for (i, (name, text)) in STEPS.iter().enumerate() {
                            step(ui, i + 1, name, text);
                            ui.add_space(6.0);
                        }
                        ui.add_space(4.0);
                        for note in NOTES {
                            ui.horizontal_top(|ui| {
                                let (dot, _) = ui.allocate_exact_size(vec2(24.0, 16.0), Sense::hover());
                                ui.painter().circle_filled(dot.center(), 2.0, MUTED);
                                ui.add(egui::Label::new(RichText::new(note).size(13.0).color(MUTED)).wrap());
                            });
                        }
                    });
                crate::pad_nav::record_active_scroll(
                    ui.ctx(),
                    ui.layer_id(),
                    scroll.id,
                    scroll.inner_rect,
                    scroll.content_size,
                );

                ui.add_space(12.0);
                ui.vertical_centered(|ui| {
                    close |= parchment_button(ui, "Close", vec2(148.0, 34.0), false).clicked();
                });
            });
        if let Some(window) = window {
            ctx.move_to_top(window.response.layer_id);
        }
        if close {
            self.streetpass_info_open = false;
        }
        ctx.request_repaint();
    }
}

fn step(ui: &mut Ui, number: usize, name: &str, text: &str) {
    ui.horizontal_top(|ui| {
        let (badge, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
        ui.painter().circle_filled(badge.center(), 11.0, INK);
        ui.painter().text(badge.center(), Align2::CENTER_CENTER, number, FontId::proportional(13.0), Color32::WHITE);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(RichText::new(name).size(15.0).strong().color(INK));
            ui.add(egui::Label::new(RichText::new(text).size(13.5).color(INK)).wrap());
        });
    });
}

/// A gem's place along one trip of the loop: where it leaves, where it lands, and when.
struct Trip {
    from: Pos2,
    to: Pos2,
    start: f32,
    colors: [Color32; 2],
    scale: f32,
    /// How high the trip arcs; negative dips below.
    arc: f32,
}

const LOOP_SECS: f32 = 6.0;
const TRIP_SECS: f32 = 1.5;

/// You on the left, the shared pool in the middle, other players on the right. Your gem goes in,
/// theirs go in, and a different one comes back to you.
fn trade_animation(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 132.0), Sense::hover());
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    painter.rect_filled(rect, CornerRadius::same(8), PAPER_LINE);
    painter.rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.2, PAPER_SHADOW), StrokeKind::Inside);
    let time = ui.input(|i| i.time);
    let t = (time % f64::from(LOOP_SECS)) as f32;
    let clock = (time % 3600.0) as f32;

    let y = rect.center().y - 4.0;
    let you = pos2(rect.left() + rect.width() * 0.14, y);
    let pool = pos2(rect.center().x, y);
    let others_x = rect.left() + rect.width() * 0.84;
    let (mac, phone, linux) = (pos2(others_x + 15.0, y - 27.0), pos2(others_x - 24.0, y), pos2(others_x + 15.0, y + 25.0));

    for ring in 0..2 {
        let phase = (clock * 0.35 + ring as f32 * 0.5).fract();
        painter.circle_stroke(pool, 30.0 + phase * 20.0, Stroke::new(1.5, GEM_GREEN[0].gamma_multiply(0.45 * (1.0 - phase))));
    }
    painter.circle_filled(pool, 31.0, PAPER);
    painter.circle_stroke(pool, 31.0, Stroke::new(1.6, INK));
    for (i, colors) in [GEM_GREEN, GEM_BLUE, GEM_YELLOW, GEM_RED, GEM_BLUE].into_iter().enumerate() {
        let angle = clock * 0.5 + i as f32 * std::f32::consts::TAU / 5.0;
        spinning_gem(&painter, pool + vec2(angle.cos(), angle.sin()) * 17.0, 0.85, clock + i as f32, colors, 1.0);
    }
    draw_pc(&painter, you);
    draw_mac(&painter, mac);
    draw_phone(&painter, phone);
    draw_linux(&painter, linux);

    let trip = |from, to, start, colors, scale, arc| Trip { from, to, start, colors, scale, arc };
    for trip in [
        trip(you, pool, 0.3, GEM_GREEN, 1.6, 30.0),
        trip(mac, pool, 0.9, GEM_YELLOW, 1.1, 30.0),
        // Under the phone, not across it.
        trip(linux, pool, 1.5, GEM_RED, 1.1, -20.0),
        trip(pool, phone, 2.9, GEM_GREEN, 1.1, 30.0),
    ] {
        let p = (t - trip.start) / TRIP_SECS;
        if !(0.0..=1.0).contains(&p) {
            continue;
        }
        let eased = p * p * (3.0 - 2.0 * p);
        let lift = (p * std::f32::consts::PI).sin().max(0.0);
        let at = trip.from.lerp(trip.to, eased) - vec2(0.0, lift * trip.arc);
        // Grow out of one end and shrink into the other.
        spinning_gem(&painter, at, trip.scale * (0.45 + 0.55 * lift.sqrt()), clock * 1.6, trip.colors, (lift * 4.0).min(1.0));
    }

    // Your new gem is a single gem throughout: it leaves the pool, lands above your console with a
    // small bounce, and hovers there until the loop restarts.
    let since = t - 3.4;
    let p = (1.0 + since / TRIP_SECS).min(1.0);
    if p >= 0.0 {
        let eased = p * p * (3.0 - 2.0 * p);
        let lift = (p * std::f32::consts::PI).sin().max(0.0);
        let landed = since.max(0.0);
        let hover = (landed * 2.5).sin() * 2.0;
        let at = pool.lerp(you - vec2(0.0, 36.0), eased) - vec2(0.0, lift * 18.0 + hover);
        let grow = 0.45 + 0.55 * (p * 2.5).min(1.0);
        let bounce = 1.0 + 0.25 * landed * 7.0 * (1.0 - landed * 7.0).exp();
        let fade = (p * 6.0).min((LOOP_SECS - t) * 2.5).min(1.0);
        if since > 0.0 && since < 0.6 {
            let burst = since / 0.6;
            for ray in 0..8 {
                let angle = ray as f32 * std::f32::consts::TAU / 8.0;
                let dir = vec2(angle.cos(), angle.sin());
                painter.line_segment(
                    [at + dir * (13.0 + 8.0 * burst), at + dir * (16.0 + 12.0 * burst)],
                    Stroke::new(1.8, GEM_BLUE[0].gamma_multiply(1.0 - burst)),
                );
            }
        }
        spinning_gem(&painter, at, 1.6 * grow * bounce, clock, GEM_BLUE, fade);
    }

    for (x, label) in [(you.x, "You"), (pool.x, "Shared pool"), (others_x, "Other players")] {
        painter.text(pos2(x, rect.bottom() - 6.0), Align2::CENTER_BOTTOM, label, FontId::proportional(12.0), INK);
    }
}

fn spinning_gem(painter: &Painter, at: Pos2, scale: f32, turn: f32, colors: [Color32; 2], alpha: f32) {
    let squash = 0.6 + 0.4 * (turn * 1.8).cos().abs();
    paint_gem(painter, at, vec2(scale * squash, scale), colors, alpha);
}

const LINE: Stroke = Stroke { width: 1.3, color: INK };
const SCREEN: Color32 = Color32::from_rgb(0x8F, 0xD3, 0xF5);
const DARK: Color32 = Color32::from_rgb(0x3A, 0x36, 0x3C);
const SILVER: Color32 = Color32::from_rgb(0xD5, 0xD7, 0xDB);

fn block(painter: &Painter, rect: Rect, round: u8, fill: Color32) {
    painter.rect(rect, CornerRadius::same(round), fill, LINE, StrokeKind::Inside);
}

/// A monitor on its stand, `size` being the monitor alone. Returns the screen inside the bezel.
fn monitor(painter: &Painter, at: Pos2, size: egui::Vec2, screen: Color32) -> Rect {
    let body = Rect::from_center_size(at, size);
    let foot = body.center_bottom() + vec2(0.0, 5.0);
    painter.rect_filled(Rect::from_center_size(foot - vec2(0.0, 3.0), vec2(5.0, 7.0)), CornerRadius::ZERO, INK);
    painter.rect_filled(Rect::from_center_size(foot, vec2(size.x * 0.48, 2.6)), CornerRadius::same(1), INK);
    block(painter, body, 3, DARK);
    let inside = body.shrink(3.0);
    painter.rect_filled(inside, CornerRadius::same(1), screen);
    inside
}

/// A desktop: monitor and tower.
fn draw_pc(painter: &Painter, at: Pos2) {
    let screen = monitor(painter, at + vec2(-8.0, -3.0), vec2(38.0, 27.0), SCREEN);
    let glare = vec![
        screen.left_top() + vec2(4.0, 0.0),
        screen.left_top() + vec2(13.0, 0.0),
        screen.left_bottom() + vec2(5.0, 0.0),
        screen.left_bottom(),
        screen.left_top() + vec2(0.0, 9.0),
    ];
    painter.add(egui::Shape::convex_polygon(glare, Color32::from_white_alpha(110), Stroke::NONE));
    let tower = Rect::from_center_size(at + vec2(20.0, 0.0), vec2(14.0, 34.0));
    block(painter, tower, 2, DARK);
    for dy in [5.0, 8.5] {
        let slot = Rect::from_center_size(tower.center_top() + vec2(0.0, dy), vec2(7.0, 1.5));
        painter.rect_filled(slot, CornerRadius::ZERO, SILVER);
    }
    painter.circle_filled(tower.center_bottom() - vec2(0.0, 7.0), 2.0, GEM_GREEN[1]);
}

/// A phone, held upright.
fn draw_phone(painter: &Painter, at: Pos2) {
    let body = Rect::from_center_size(at, vec2(18.0, 33.0));
    block(painter, body, 4, DARK);
    let screen = body.shrink(2.6);
    painter.rect_filled(screen, CornerRadius::same(2), SCREEN);
    painter.circle_filled(screen.center_top() + vec2(0.0, 2.6), 1.3, INK);
    let bar = Rect::from_center_size(screen.center_bottom() - vec2(0.0, 2.4), vec2(6.0, 1.3));
    painter.rect_filled(bar, CornerRadius::same(1), INK);
}

/// A silver laptop with a notch and a window with three round buttons.
fn draw_mac(painter: &Painter, at: Pos2) {
    let lid = Rect::from_center_size(at - vec2(0.0, 2.0), vec2(36.0, 25.0));
    block(painter, lid, 3, SILVER);
    let screen = lid.shrink(2.6);
    painter.rect_filled(screen, CornerRadius::same(1), Color32::from_rgb(0xB9, 0x9C, 0xEB));
    let notch = Rect::from_center_size(screen.center_top() + vec2(0.0, 1.0), vec2(8.0, 2.4));
    painter.rect_filled(notch, CornerRadius::same(1), INK);
    let window = Rect::from_min_max(screen.min + vec2(4.0, 5.0), screen.max - vec2(4.0, 2.5));
    painter.rect_filled(window, CornerRadius::same(2), Color32::WHITE);
    for (i, color) in [(0xFF, 0x5F, 0x57), (0xFE, 0xBC, 0x2E), (0x28, 0xC8, 0x40)].into_iter().enumerate() {
        let (r, g, b) = color;
        painter.circle_filled(window.min + vec2(4.0 + i as f32 * 4.2, 3.6), 1.6, Color32::from_rgb(r, g, b));
    }
    let base = Rect::from_center_size(lid.center_bottom() + vec2(0.0, 1.4), vec2(44.0, 4.0));
    block(painter, base, 2, SILVER);
}

/// A monitor showing a terminal, with a penguin in front of it.
fn draw_linux(painter: &Painter, at: Pos2) {
    let screen = monitor(painter, at - vec2(4.0, 4.0), vec2(36.0, 25.0), Color32::from_rgb(0x1E, 0x1B, 0x22));
    painter.text(
        screen.left_top() + vec2(2.5, 1.0),
        Align2::LEFT_TOP,
        ">_",
        FontId::monospace(9.5),
        Color32::from_rgb(0x7C, 0xE8, 0x9A),
    );

    let p = at + vec2(13.0, 2.0);
    let oval = |dx: f32, dy: f32, w: f32, h: f32, color: Color32| {
        painter.add(egui::Shape::ellipse_filled(p + vec2(dx, dy), vec2(w, h), color));
    };
    let orange = Color32::from_rgb(0xF5, 0xA6, 0x23);
    // A paper outline keeps the black body clear of the monitor.
    oval(0.0, 2.5, 8.8, 10.3, PAPER_LINE);
    oval(0.0, -5.5, 6.6, 6.8, PAPER_LINE);
    oval(-3.6, 11.0, 3.8, 1.9, orange);
    oval(3.6, 11.0, 3.8, 1.9, orange);
    oval(0.0, 2.5, 7.5, 9.0, INK);
    oval(0.0, -5.5, 5.3, 5.5, INK);
    oval(0.0, 4.0, 4.9, 6.7, Color32::WHITE);
    for dx in [-2.0, 2.0] {
        oval(dx, -6.4, 1.7, 2.1, Color32::WHITE);
        oval(dx * 0.75, -6.0, 0.8, 1.0, INK);
    }
    let beak = vec![p + vec2(-2.7, -3.7), p + vec2(2.7, -3.7), p + vec2(0.0, -0.9)];
    painter.add(egui::Shape::convex_polygon(beak, orange, Stroke::NONE));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_the_window_and_closes() {
        for size in [vec2(1280.0, 720.0), vec2(640.0, 360.0), vec2(360.0, 640.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let ctx = egui::Context::default();
            let mut menus = Menus::default();
            menus.streetpass_info_open = true;
            // Walk through the whole animation.
            for i in 0..14 {
                let input = egui::RawInput { screen_rect: Some(screen), time: Some(f64::from(i) * 0.5), ..Default::default() };
                ctx.run_ui(input, |ui| menus.streetpass_info_modal(ui.ctx())).drop_without_applying_deltas();
            }
            let rect = ctx.memory(|m| m.area_rect(egui::Id::new(WINDOW_ID))).expect("popup should render");
            assert!(screen.contains_rect(rect), "{rect:?} overflowed {screen:?}");

            // A click outside it closes it.
            let outside = pos2(4.0, 4.0);
            let press = |pressed| egui::Event::PointerButton {
                pos: outside,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            for (i, events) in [vec![egui::Event::PointerMoved(outside)], vec![press(true)], vec![press(false)]].into_iter().enumerate() {
                let input = egui::RawInput { screen_rect: Some(screen), time: Some(8.0 + i as f64 * 0.05), events, ..Default::default() };
                ctx.run_ui(input, |ui| menus.streetpass_info_modal(ui.ctx())).drop_without_applying_deltas();
            }
            assert!(!menus.streetpass_info_open);
        }
    }
}
