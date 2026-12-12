use eframe::egui::{Color32, Pos2, Rect, Shape, Stroke};

use super::scale_about;

pub(super) const GLYPH_W: f32 = 14.0;
pub(super) const GLYPH_GAP: f32 = 8.0;

const STROKE: f32 = 1.6;

enum Seg {

    Path(&'static [(f32, f32)]),

    Loop(&'static [(f32, f32)]),

    Circle(f32, f32, f32),

    Box(f32, f32, f32, f32, f32),
}

#[derive(Clone, Copy)]
pub enum Glyph {

    Export,

    Undo,

    Redo,

    Scissors,

    Trash,

    Speaker,

    Wave,

    Folder,

    Power,

    Film,

    Plus,
    Minus,

    Eye,

    Gear,

    Magnet,

    Detach,

    Rotate,

    Flip,

    Crop,

    Freeze,

    Marker,

    NewFolder,

    Back,
    Forward,

    Fullscreen,
    ExitFullscreen,
}

const TRAY: &[(f32, f32)] = &[(-1.0, 0.45), (-1.0, 1.0), (1.0, 1.0), (1.0, 0.45)];
const FOLDER: &[(f32, f32)] = &[(-1.0, -0.75), (-0.3, -0.75), (-0.02, -0.42), (1.0, -0.42), (1.0, 0.8), (-1.0, 0.8)];
const ARROW_UP: &[(f32, f32)] = &[(-0.55, -0.45), (0.0, -1.0), (0.55, -0.45)];
const ARROW_LEFT: &[(f32, f32)] = &[(-0.2, -0.65), (-0.85, 0.0), (-0.2, 0.65)];
const ARROW_RIGHT: &[(f32, f32)] = &[(0.2, -0.65), (0.85, 0.0), (0.2, 0.65)];

fn recipe(g: Glyph) -> Option<&'static [Seg]> {

    macro_rules! table {
        ($($seg:expr),* $(,)?) => {
            Some(&[$($seg),*])
        };
    }
    match g {
        Glyph::Export => table!(Seg::Path(&[(0.0, 0.35), (0.0, -1.0)]), Seg::Path(ARROW_UP), Seg::Path(TRAY)),
        Glyph::Scissors => table!(
            Seg::Circle(-0.62, -0.62, 0.3),
            Seg::Circle(-0.62, 0.62, 0.3),
            Seg::Path(&[(-0.38, -0.44), (1.0, 0.7)]),
            Seg::Path(&[(-0.38, 0.44), (1.0, -0.7)]),
        ),
        Glyph::Trash => table!(
            Seg::Path(&[(-0.95, -0.6), (0.95, -0.6)]),
            Seg::Path(&[(-0.32, -0.6), (-0.32, -1.0), (0.32, -1.0), (0.32, -0.6)]),
            Seg::Path(&[(-0.68, -0.6), (-0.58, 1.0), (0.58, 1.0), (0.68, -0.6)]),
            Seg::Path(&[(-0.2, -0.2), (-0.2, 0.6)]),
            Seg::Path(&[(0.2, -0.2), (0.2, 0.6)]),
        ),
        Glyph::Speaker => table!(
            Seg::Loop(&[(-1.0, -0.32), (-0.55, -0.32), (0.0, -0.82), (0.0, 0.82), (-0.55, 0.32), (-1.0, 0.32)]),
            Seg::Path(&[(0.42, -0.42), (0.62, 0.0), (0.42, 0.42)]),
            Seg::Path(&[(0.75, -0.78), (1.05, 0.0), (0.75, 0.78)]),
        ),
        Glyph::Wave => table!(Seg::Path(&[(-0.9, 0.0), (-0.55, -0.55), (-0.2, 0.55), (0.15, -0.75), (0.5, 0.45), (0.9, 0.0)])),
        Glyph::Folder => table!(Seg::Loop(FOLDER)),
        Glyph::NewFolder => table!(
            Seg::Loop(FOLDER),
            Seg::Path(&[(-0.35, 0.2), (0.35, 0.2)]),
            Seg::Path(&[(0.0, -0.15), (0.0, 0.55)]),
        ),
        Glyph::Film => table!(
            Seg::Box(-1.0, -0.78, 1.0, 0.78, 2.0),
            Seg::Loop(&[(-0.28, -0.38), (0.4, 0.0), (-0.28, 0.38)]),
        ),
        Glyph::Plus => table!(Seg::Path(&[(-0.75, 0.0), (0.75, 0.0)]), Seg::Path(&[(0.0, -0.75), (0.0, 0.75)])),
        Glyph::Minus => table!(Seg::Path(&[(-0.75, 0.0), (0.75, 0.0)])),
        Glyph::Eye => table!(
            Seg::Loop(&[(-1.0, 0.0), (-0.55, -0.5), (0.0, -0.68), (0.55, -0.5), (1.0, 0.0), (0.55, 0.5), (0.0, 0.68), (-0.55, 0.5)]),
            Seg::Circle(0.0, 0.0, 0.28),
        ),
        Glyph::Magnet => table!(
            Seg::Path(&[(-0.75, -0.95), (-0.75, 0.15), (-0.6, 0.6), (-0.25, 0.88), (0.25, 0.88), (0.6, 0.6), (0.75, 0.15), (0.75, -0.95)]),
            Seg::Path(&[(-1.0, -0.45), (-0.5, -0.45)]),
            Seg::Path(&[(0.5, -0.45), (1.0, -0.45)]),
        ),
        Glyph::Detach => table!(
            Seg::Box(-1.0, -0.95, 1.0, -0.15, 1.5),
            Seg::Path(&[(-1.0, 0.6), (-0.6, 0.3), (-0.2, 0.9), (0.2, 0.3), (0.6, 0.9), (1.0, 0.6)]),
        ),
        Glyph::Flip => table!(
            Seg::Loop(&[(-0.25, -0.7), (-1.0, 0.7), (-0.25, 0.7)]),
            Seg::Loop(&[(0.25, -0.7), (1.0, 0.7), (0.25, 0.7)]),
            Seg::Path(&[(0.0, -1.0), (0.0, -0.6)]),
            Seg::Path(&[(0.0, -0.2), (0.0, 0.2)]),
            Seg::Path(&[(0.0, 0.6), (0.0, 1.0)]),
        ),
        Glyph::Crop => table!(
            Seg::Path(&[(-0.55, -1.0), (-0.55, 0.55), (1.0, 0.55)]),
            Seg::Path(&[(-1.0, -0.55), (0.55, -0.55), (0.55, 1.0)]),
        ),
        Glyph::Marker => table!(Seg::Loop(&[(-0.65, -0.95), (0.65, -0.95), (0.65, 0.35), (0.0, 0.95), (-0.65, 0.35)])),
        Glyph::Back => table!(Seg::Path(&[(0.85, 0.0), (-0.85, 0.0)]), Seg::Path(ARROW_LEFT)),
        Glyph::Forward => table!(Seg::Path(&[(-0.85, 0.0), (0.85, 0.0)]), Seg::Path(ARROW_RIGHT)),

        Glyph::Undo
        | Glyph::Redo
        | Glyph::Rotate
        | Glyph::Gear
        | Glyph::Freeze
        | Glyph::Fullscreen
        | Glyph::ExitFullscreen
        | Glyph::Power => None,
    }
}

fn drawn(g: Glyph, pen: &Pen, out: &mut Vec<Shape>) {
    let s = pen.s;
    match g {
        Glyph::Undo | Glyph::Redo => {

            let dir = if matches!(g, Glyph::Undo) { 1.0 } else { -1.0 };
            out.push(pen.line(&[(-0.35 * dir, -0.95), (-0.95 * dir, -0.35), (-0.35 * dir, 0.25)]));
            out.push(pen.line(&[
                (-0.95 * dir, -0.35),
                (0.3 * dir, -0.35),
                (0.72 * dir, -0.17),
                (0.9 * dir, 0.25),
                (0.72 * dir, 0.67),
                (0.3 * dir, 0.85),
                (-0.4 * dir, 0.85),
            ]));
        }
        Glyph::Rotate => {

            let start = 150f32.to_radians();
            let end = 400f32.to_radians();
            let ring = |a: f32| pen.at(0.85 * a.cos(), 0.85 * a.sin());
            let steps = 12;
            let arc: Vec<Pos2> = (0..=steps).map(|k| ring(start + (end - start) * k as f32 / steps as f32)).collect();
            let tip = ring(end);
            let along = eframe::egui::vec2(-end.sin(), end.cos());
            let outward = eframe::egui::vec2(end.cos(), end.sin());
            out.push(pen.line_raw(arc));
            out.push(pen.line_raw(vec![tip - (along * 0.5 - outward * 0.35) * s, tip, tip - (along * 0.5 + outward * 0.35) * s]));
        }
        Glyph::Gear => {

            let mut points = Vec::with_capacity(32);
            for tooth in 0..8 {
                let base = tooth as f32 * std::f32::consts::TAU / 8.0;
                for (offset, radius) in [(-0.20, 0.62), (-0.12, 0.92), (0.12, 0.92), (0.20, 0.62)] {
                    let angle = base + offset;
                    points.push(pen.at(angle.cos() * radius, angle.sin() * radius));
                }
            }
            out.push(Shape::closed_line(points, pen.stroke));
            out.push(Shape::circle_stroke(pen.center, 0.28 * s, pen.stroke));
        }
        Glyph::Freeze => {

            for k in 0..3 {
                let angle = k as f32 * std::f32::consts::PI / 3.0 + std::f32::consts::FRAC_PI_2;
                let axis = eframe::egui::vec2(angle.cos(), angle.sin());
                let side = eframe::egui::vec2(-axis.y, axis.x);
                out.push(pen.segment(pen.center - axis * s, pen.center + axis * s));
                for end in [1.0_f32, -1.0] {

                    let base = pen.center + axis * end * 0.6 * s;
                    let tip = pen.center + axis * end * 0.85 * s;
                    out.push(pen.line_raw(vec![base - side * 0.25 * s, tip, base + side * 0.25 * s]));
                }
            }
        }
        Glyph::Power => {

            let start = -50f32.to_radians();
            let end = 230f32.to_radians();
            let steps = 14;
            let ring = |a: f32| pen.at(0.72 * a.cos(), 0.72 * a.sin());
            let arc: Vec<Pos2> = (0..=steps).map(|k| ring(start + (end - start) * k as f32 / steps as f32)).collect();
            out.push(pen.line_raw(arc));
            out.push(pen.line(&[(0.0, -1.0), (0.0, -0.18)]));
        }
        Glyph::Fullscreen | Glyph::ExitFullscreen => {

            let reach = if matches!(g, Glyph::Fullscreen) { 1.0 } else { 0.35 };
            for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                out.push(pen.line(&[(x, y * 0.35), (x * reach, y * reach), (x * 0.35, y)]));
            }
        }
        _ => {}
    }
}

struct Pen {
    center: Pos2,
    s: f32,
    stroke: Stroke,
}

impl Pen {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.center + eframe::egui::vec2(x * self.s, y * self.s)
    }

    fn points(&self, pts: &[(f32, f32)]) -> Vec<Pos2> {
        pts.iter().map(|&(x, y)| self.at(x, y)).collect()
    }

    fn line(&self, pts: &[(f32, f32)]) -> Shape {
        Shape::line(self.points(pts), self.stroke)
    }

    fn line_raw(&self, pts: Vec<Pos2>) -> Shape {
        Shape::line(pts, self.stroke)
    }

    fn looped(&self, pts: &[(f32, f32)]) -> Shape {
        Shape::closed_line(self.points(pts), self.stroke)
    }

    fn segment(&self, from: Pos2, to: Pos2) -> Shape {
        Shape::line_segment([from, to], self.stroke)
    }
}

fn shapes_of(g: Glyph, center: Pos2, col: Color32) -> Vec<Shape> {
    let pen = Pen { center, s: GLYPH_W / 2.0, stroke: Stroke::new(STROKE, col) };
    let mut out = Vec::with_capacity(6);
    if let Some(recipe) = recipe(g) {
        for seg in recipe {
            out.push(match *seg {
                Seg::Path(pts) => pen.line(pts),
                Seg::Loop(pts) => pen.looped(pts),
                Seg::Circle(x, y, r) => Shape::circle_stroke(pen.at(x, y), r * pen.s, pen.stroke),
                Seg::Box(x0, y0, x1, y1, radius) => Shape::rect_stroke(Rect::from_min_max(pen.at(x0, y0), pen.at(x1, y1)), radius, pen.stroke),
            });
        }
    } else {
        drawn(g, &pen, &mut out);
    }
    out
}

pub(super) fn shapes(g: Glyph, center: Pos2, col: Color32) -> Vec<Shape> {
    shapes_of(g, center, col)
}

pub fn glyph(g: Glyph, center: Pos2, size: f32, col: Color32) -> Vec<Shape> {
    let mut shapes = shapes_of(g, center, col);
    let transform = scale_about(center, size / GLYPH_W);
    for shape in &mut shapes {
        shape.transform(transform);
    }
    shapes
}
