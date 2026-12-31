//! the line icons on the parchment pause menu's buttons, drawn with the
//! painter so they stay crisp at any scale: ink line art in a square, one
//! function each.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use egui::{vec2, Color32, Painter, Pos2, Shape, Stroke};

/// what a pause menu button shows beside its label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuIcon {
    /// a play triangle, for Resume.
    Resume,
    /// a cog.
    Settings,
    /// four corners pointing out, to go fullscreen.
    Fullscreen,
    /// four corners pointing in, to leave fullscreen.
    ExitFullscreen,
    /// three dots joined, to share.
    Share,
    /// a floppy disk.
    SaveState,
    /// an arrow rising out of a tray.
    LoadState,
    /// a circling arrow.
    Reset,
    /// a wand and its sparkles.
    Cheats,
    /// a trophy.
    #[cfg_attr(target_os = "horizon", allow(dead_code))]
    Achievements,
    /// a camera.
    #[cfg_attr(target_os = "horizon", allow(dead_code))]
    Camera,
    /// two people.
    Multiplayer,
    /// three people.
    Team,
    /// a disc.
    ChangeRom,
    /// a clipboard with lines of text.
    Report,
    /// the power symbol.
    Quit,
    /// a trash bin, for deleting a save file on File Select.
    Trash,
    /// a left-pointing arrow, for exiting Solo Practice Range / Try It!.
    Back,
}

/// the side of the square an icon is drawn in, in points, beside a label of
/// the parchment buttons' size.
pub(crate) const ICON_SIZE: f32 = 16.0;

/// the icon's line weight, the parchment buttons' border at rest.
pub(crate) const ICON_STROKE: f32 = 1.4;

/// draws `icon` in `color`, in a `size` square centred on `center`.
pub(crate) fn paint(painter: &Painter, icon: MenuIcon, center: Pos2, size: f32, color: Color32) {
    // the art is laid out on a 16 by 16 grid round the centre
    let pen = Pen { painter, center, unit: size / 16.0, stroke: Stroke::new(ICON_STROKE * (size / ICON_SIZE).clamp(0.75, 1.5), color) };
    match icon {
        MenuIcon::Resume => resume(&pen),
        MenuIcon::Settings => settings(&pen),
        MenuIcon::Fullscreen => fullscreen(&pen, false),
        MenuIcon::ExitFullscreen => fullscreen(&pen, true),
        MenuIcon::Share => share(&pen),
        MenuIcon::SaveState => save_state(&pen),
        MenuIcon::LoadState => load_state(&pen),
        MenuIcon::Reset => reset(&pen),
        MenuIcon::Cheats => cheats(&pen),
        MenuIcon::Achievements => achievements(&pen),
        MenuIcon::Camera => camera(&pen),
        MenuIcon::Multiplayer => multiplayer(&pen),
        MenuIcon::Team => team(&pen),
        MenuIcon::ChangeRom => change_rom(&pen),
        MenuIcon::Report => report(&pen),
        MenuIcon::Quit => quit(&pen),
        MenuIcon::Trash => trash(&pen),
        MenuIcon::Back => back(&pen),
    }
}

/// draws on the 16 by 16 grid: `(0, 0)` is the centre, `(-8, -8)` the top left.
struct Pen<'a> {
    painter: &'a Painter,
    center: Pos2,
    unit: f32,
    stroke: Stroke,
}

impl Pen<'_> {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.center + vec2(x, y) * self.unit
    }

    fn color(&self) -> Color32 {
        self.stroke.color
    }

    fn line(&self, points: &[(f32, f32)]) {
        let points = points.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.painter.add(Shape::line(points, self.stroke));
    }

    fn closed(&self, points: &[(f32, f32)]) {
        let points = points.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.painter.add(Shape::closed_line(points, self.stroke));
    }

    fn filled(&self, points: &[(f32, f32)]) {
        let points = points.iter().map(|&(x, y)| self.at(x, y)).collect();
        self.painter.add(Shape::convex_polygon(points, self.color(), Stroke::NONE));
    }

    fn circle(&self, x: f32, y: f32, radius: f32) {
        self.painter.circle_stroke(self.at(x, y), radius * self.unit, self.stroke);
    }

    fn dot(&self, x: f32, y: f32, radius: f32) {
        self.painter.circle_filled(self.at(x, y), radius * self.unit, self.color());
    }

    fn rounded(&self, min: (f32, f32), max: (f32, f32), radius: f32) {
        let rect = egui::Rect::from_min_max(self.at(min.0, min.1), self.at(max.0, max.1));
        self.painter.rect_stroke(rect, radius * self.unit, self.stroke, egui::StrokeKind::Middle);
    }

    /// the points of an arc round `(x, y)`, from angle `from` turning
    /// clockwise on screen by `sweep` (radians, 0 pointing right).
    fn arc_points(&self, x: f32, y: f32, radius: f32, from: f32, sweep: f32) -> Vec<Pos2> {
        let steps = ((sweep.abs() / TAU) * 48.0).ceil().max(4.0) as usize;
        (0..=steps)
            .map(|i| {
                let angle = from + sweep * i as f32 / steps as f32;
                self.at(x + radius * angle.cos(), y + radius * angle.sin())
            })
            .collect()
    }

    fn arc(&self, x: f32, y: f32, radius: f32, from: f32, sweep: f32) {
        self.painter.add(Shape::line(self.arc_points(x, y, radius, from, sweep), self.stroke));
    }

    /// a four pointed sparkle, `radius` from its centre to each point.
    fn sparkle(&self, x: f32, y: f32, radius: f32) {
        let waist = radius * 0.3;
        self.filled(&[(x - radius, y), (x, y - waist), (x + radius, y), (x, y + waist)]);
        self.filled(&[(x, y - radius), (x + waist, y), (x, y + radius), (x - waist, y)]);
    }
}

fn resume(pen: &Pen) {
    // nudged right so the triangle's weight, not its box, sits in the middle
    let points = vec![pen.at(-3.6, -6.2), pen.at(6.2, 0.0), pen.at(-3.6, 6.2)];
    pen.painter.add(Shape::convex_polygon(points, pen.color(), Stroke::new(pen.stroke.width, pen.color())));
}

fn settings(pen: &Pen) {
    // a cog of eight teeth, narrower at their tips than their roots
    let (teeth, outer, inner) = (8, 7.4, 5.3);
    let (tip_half, root_half) = (0.17, 0.27);
    let mut points = Vec::with_capacity(teeth * 4);
    for tooth in 0..teeth {
        let middle = tooth as f32 * TAU / teeth as f32 + PI / teeth as f32;
        for (radius, angle) in [(inner, middle - root_half), (outer, middle - tip_half), (outer, middle + tip_half), (inner, middle + root_half)] {
            points.push(pen.at(radius * angle.cos(), radius * angle.sin()));
        }
    }
    pen.painter.add(Shape::closed_line(points, pen.stroke));
    pen.circle(0.0, 0.0, 2.3);
}

fn fullscreen(pen: &Pen, exit: bool) {
    let (edge, arm) = (6.5, 4.0);
    for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        if exit {
            // corners tucked in, arms reaching out to the edge
            let corner = edge - arm;
            pen.line(&[(sx * edge, sy * corner), (sx * corner, sy * corner), (sx * corner, sy * edge)]);
        } else {
            pen.line(&[(sx * edge, sy * (edge - arm)), (sx * edge, sy * edge), (sx * (edge - arm), sy * edge)]);
        }
    }
}

fn share(pen: &Pen) {
    let dots = [(4.6, -4.8), (-4.6, 0.0), (4.6, 4.8)];
    let radius = 2.0;
    for (to_x, to_y) in [dots[0], dots[2]] {
        // stop the line at each dot's edge so the dots stay round
        let (from, to) = (pen.at(dots[1].0, dots[1].1), pen.at(to_x, to_y));
        let dir = (to - from).normalized() * radius * pen.unit;
        pen.painter.line_segment([from + dir, to - dir], pen.stroke);
    }
    for (x, y) in dots {
        pen.circle(x, y, radius);
    }
}

fn save_state(pen: &Pen) {
    pen.closed(&[(-6.8, -6.8), (3.8, -6.8), (6.8, -3.8), (6.8, 6.8), (-6.8, 6.8)]);
    // the shutter along the top, the label along the bottom
    pen.line(&[(-3.8, -6.8), (-3.8, -2.8), (2.6, -2.8), (2.6, -6.8)]);
    pen.line(&[(-4.2, 6.8), (-4.2, 1.8), (4.2, 1.8), (4.2, 6.8)]);
}

fn load_state(pen: &Pen) {
    pen.line(&[(-7.0, 1.6), (-7.0, 6.8), (7.0, 6.8), (7.0, 1.6)]);
    pen.painter.line_segment([pen.at(0.0, 3.6), pen.at(0.0, -6.0)], pen.stroke);
    pen.line(&[(-3.8, -3.0), (0.0, -6.8), (3.8, -3.0)]);
}

fn reset(pen: &Pen) {
    // nearly a full turn clockwise from the top right, ending at the top
    // in an arrowhead that points on round into the gap
    let (cy, radius) = (0.9, 5.9);
    pen.arc(0.0, cy, radius, -FRAC_PI_2 + 1.0, TAU - 1.0);
    let end = pen.at(0.0, cy - radius);
    let (along, out) = (vec2(1.0, 0.0), vec2(0.0, -1.0));
    let points = vec![
        end + along * 3.4 * pen.unit,
        end - along * 0.6 * pen.unit + out * 2.7 * pen.unit,
        end - along * 0.6 * pen.unit - out * 2.7 * pen.unit,
    ];
    pen.painter.add(Shape::convex_polygon(points, pen.color(), Stroke::new(pen.stroke.width * 0.5, pen.color())));
}

fn cheats(pen: &Pen) {
    // a wand with a band near its tip
    pen.painter.line_segment([pen.at(-6.8, 6.8), pen.at(2.2, -2.2)], Stroke::new(pen.stroke.width * 1.35, pen.color()));
    pen.painter.line_segment([pen.at(-0.4, -1.6), pen.at(1.6, 0.4)], pen.stroke);
    pen.sparkle(4.6, -4.6, 3.4);
    pen.sparkle(-3.4, -4.8, 2.0);
    pen.sparkle(5.0, 3.0, 1.6);
}

fn achievements(pen: &Pen) {
    // the cup: a flat rim, straight sides, a round bottom
    let mut cup = vec![pen.at(-5.0, -7.0), pen.at(5.0, -7.0), pen.at(5.0, -3.2)];
    cup.extend(pen.arc_points(0.0, -3.2, 5.0, 0.0, PI));
    pen.painter.add(Shape::closed_line(cup, pen.stroke));
    // handles
    pen.arc(5.0, -4.2, 2.4, -FRAC_PI_2 + 0.15, PI - 0.6);
    pen.arc(-5.0, -4.2, 2.4, FRAC_PI_2 + 0.45, PI - 0.6);
    // stem and foot
    pen.painter.line_segment([pen.at(0.0, 1.8), pen.at(0.0, 4.6)], pen.stroke);
    pen.closed(&[(-2.4, 4.6), (2.4, 4.6), (4.0, 7.0), (-4.0, 7.0)]);
}

fn camera(pen: &Pen) {
    pen.rounded((-7.4, -3.6), (7.4, 6.6), 1.8);
    pen.line(&[(-3.6, -3.6), (-2.2, -6.2), (2.2, -6.2), (3.6, -3.6)]);
    pen.circle(0.0, 1.5, 3.0);
    pen.dot(4.9, -1.3, 0.85);
}

/// a head and shoulders: the shoulders an arc round `(x, shoulders_y)` sitting
/// just under the head, cut to `[from, from + sweep]` where someone in front
/// hides them.
fn person(pen: &Pen, x: f32, head_y: f32, head: f32, shoulders_y: f32, shoulders: f32, from: f32, sweep: f32) {
    pen.circle(x, head_y, head);
    pen.arc(x, shoulders_y, shoulders, from, sweep);
}

/// someone standing behind, to the `side` (1 right, -1 left): only the outer
/// shoulder shows, running down to the foot of the grid like the front one's.
fn person_behind(pen: &Pen, side: f32, x: f32, head_y: f32, head: f32, shoulders: f32) {
    const GAP: f32 = 1.8;
    const LIFT: f32 = 0.55;
    let shoulders_y = head_y + head + GAP + shoulders;
    if side > 0.0 {
        person(pen, x, head_y, head, shoulders_y, shoulders, -FRAC_PI_2 - LIFT, FRAC_PI_2 + LIFT);
    } else {
        person(pen, x, head_y, head, shoulders_y, shoulders, PI, FRAC_PI_2 + LIFT);
    }
    let edge = x + side * shoulders;
    pen.line(&[(edge, shoulders_y), (edge, FOOT)]);
}

/// where every figure's shoulders end: the bottom of the grid.
const FOOT: f32 = 7.4;

fn multiplayer(pen: &Pen) {
    person_behind(pen, 1.0, 4.0, -4.0, 2.0, 3.6);
    person(pen, -2.2, -2.2, 2.4, FOOT, 5.0, PI, PI);
}

fn team(pen: &Pen) {
    // the two behind stand clear of the front one's head, showing past its shoulders
    person_behind(pen, 1.0, 5.2, -4.6, 1.6, 2.4);
    person_behind(pen, -1.0, -5.2, -4.6, 1.6, 2.4);
    person(pen, 0.0, -2.2, 2.1, FOOT, 4.4, PI, PI);
}

fn change_rom(pen: &Pen) {
    pen.circle(0.0, 0.0, 7.0);
    pen.circle(0.0, 0.0, 1.8);
    // a glint on the face, clear of the hole
    pen.arc(0.0, 0.0, 4.7, PI + 0.45, 0.75);
}

fn report(pen: &Pen) {
    pen.rounded((-6.0, -5.4), (6.0, 7.4), 1.4);
    // the clip, solid, over the board's top edge
    let clip = egui::Rect::from_min_max(pen.at(-3.0, -7.4), pen.at(3.0, -3.6));
    pen.painter.rect_filled(clip, 1.0 * pen.unit, pen.color());
    for (y, right) in [(-0.6, 3.2), (2.2, 3.2), (5.0, 1.0)] {
        pen.painter.line_segment([pen.at(-3.2, y), pen.at(right, y)], pen.stroke);
    }
}

fn quit(pen: &Pen) {
    pen.arc(0.0, 0.8, 6.4, -FRAC_PI_2 + 0.72, TAU - 1.44);
    pen.painter.line_segment([pen.at(0.0, -7.2), pen.at(0.0, 0.4)], pen.stroke);
}

fn trash(pen: &Pen) {
    // Lid bar and handle centered at top
    pen.painter.line_segment([pen.at(-6.2, -4.4), pen.at(6.2, -4.4)], pen.stroke);
    pen.line(&[(-2.4, -4.4), (-2.0, -6.8), (2.0, -6.8), (2.4, -4.4)]);
    // Tapered bin body
    pen.line(&[(-4.8, -4.4), (-4.0, 6.8), (4.0, 6.8), (4.8, -4.4)]);
    // Two interior vertical slats
    pen.painter.line_segment([pen.at(-1.7, -1.8), pen.at(-1.4, 4.4)], pen.stroke);
    pen.painter.line_segment([pen.at(1.7, -1.8), pen.at(1.4, 4.4)], pen.stroke);
}

fn back(pen: &Pen) {
    pen.line(&[(-0.5, -5.0), (-5.5, 0.0), (-0.5, 5.0)]);
    pen.painter.line_segment([pen.at(-5.5, 0.0), pen.at(5.5, 0.0)], pen.stroke);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    const ALL: [MenuIcon; 18] = [
        MenuIcon::Resume,
        MenuIcon::Settings,
        MenuIcon::Fullscreen,
        MenuIcon::ExitFullscreen,
        MenuIcon::Share,
        MenuIcon::SaveState,
        MenuIcon::LoadState,
        MenuIcon::Reset,
        MenuIcon::Cheats,
        MenuIcon::Achievements,
        MenuIcon::Camera,
        MenuIcon::Multiplayer,
        MenuIcon::Team,
        MenuIcon::ChangeRom,
        MenuIcon::Report,
        MenuIcon::Quit,
        MenuIcon::Trash,
        MenuIcon::Back,
    ];

    /// every icon draws something, in its colour, and inside its square.
    #[test]
    fn icons_stay_in_their_square() {
        let ctx = egui::Context::default();
        let center = pos2(100.0, 100.0);
        for icon in ALL {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint(ui.painter(), icon, center, ICON_SIZE, Color32::RED);
            });
            output.textures_delta.clear();
            let shapes: Vec<_> = output.shapes.iter().map(|clipped| &clipped.shape).collect();
            assert!(!shapes.is_empty(), "{icon:?} drew nothing");
            let mut bounds = egui::Rect::NOTHING;
            for shape in shapes {
                bounds = bounds.union(shape.visual_bounding_rect());
            }
            let square = egui::Rect::from_center_size(center, egui::Vec2::splat(ICON_SIZE)).expand(ICON_STROKE);
            assert!(square.contains_rect(bounds), "{icon:?} spills out of its square: {bounds:?}");
            assert!(bounds.width() > ICON_SIZE * 0.5 && bounds.height() > ICON_SIZE * 0.5, "{icon:?} is too small: {bounds:?}");
        }
    }
}
