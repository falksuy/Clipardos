pub const SPEED_MIN: f64 = 0.1;
pub const SPEED_MAX: f64 = 10.0;

pub fn src_at(start: i64, src_in: i64, speed: f64, t: i64) -> i64 {
    src_in + ((t - start) as f64 * speed).round() as i64
}

pub type Ratio = (u32, u32);

const SMALLEST: u64 = 2;

fn even(side: u64) -> u32 {
    (side.max(SMALLEST) & !1) as u32
}

pub fn canvas_size(first: (u32, u32), ratio: Option<Ratio>, short: u32) -> (u32, u32) {
    let (first_w, first_h) = (first.0.max(SMALLEST as u32) as u64, first.1.max(SMALLEST as u32) as u64);
    let (want_w, want_h) = ratio.map_or((first_w, first_h), |(w, h)| (w.max(1) as u64, h.max(1) as u64));

    let own = first_w.min(first_h);
    let short_side = if short == 0 || short as u64 >= own { own } else { short as u64 };

    let (width, height) = if want_w >= want_h {
        (short_side * want_w / want_h, short_side)
    } else {
        (short_side, short_side * want_h / want_w)
    };
    (even(width), even(height))
}

pub fn same_shape((a_w, a_h): (u32, u32), (b_w, b_h): (u32, u32)) -> bool {
    let a = a_w as f64 / a_h.max(1) as f64;
    (a * b_h.max(1) as f64 - b_w as f64).abs() < 1.0
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum Sizing {

    #[default]
    Whole,

    Fill,

    Stretch,
}

const FULL_TURN: u8 = 4;

fn turn(turns: u8, (x, y): (f32, f32)) -> (f32, f32) {
    match turns % FULL_TURN {
        0 => (x, y),
        1 => (1.0 - y, x),
        2 => (1.0 - x, 1.0 - y),
        _ => (y, 1.0 - x),
    }
}

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Frame {

    pub turns: u8,

    pub flip: bool,

    pub crop: [f32; 4],
    pub sizing: Sizing,
}

impl Default for Frame {
    fn default() -> Self {
        Frame { turns: 0, flip: false, crop: [0.0, 0.0, 1.0, 1.0], sizing: Sizing::Whole }
    }
}

impl Frame {

    pub fn is_plain(&self) -> bool {
        Frame { sizing: Sizing::Whole, ..*self } == Frame::default()
    }

    pub fn source(&self, u: f32, v: f32) -> [f32; 2] {

        let (x, y) = turn(FULL_TURN - self.turns % FULL_TURN, (if self.flip { 1.0 - u } else { u }, v));
        let [left, top, right, bottom] = self.crop;
        [left + x * (right - left), top + y * (bottom - top)]
    }

    pub fn view(&self, x: f32, y: f32) -> [f32; 2] {
        let (u, v) = turn(self.turns, (x, y));
        [if self.flip { 1.0 - u } else { u }, v]
    }

    pub fn view_size(&self, (width, height): (f32, f32)) -> (f32, f32) {
        let [left, top, right, bottom] = self.crop;
        let (cut_w, cut_h) = ((right - left) * width, (bottom - top) * height);

        if self.turns % 2 == 1 {
            (cut_h, cut_w)
        } else {
            (cut_w, cut_h)
        }
    }

    pub fn place(&self, src: (f32, f32), canvas: (f32, f32)) -> Option<Placed> {
        let (content_w, content_h) = self.view_size(src);
        if content_w < 1.0 || content_h < 1.0 {
            return None;
        }
        let (draw_w, draw_h) = self.draw_size((content_w, content_h), canvas);

        let (offset_x, offset_y) = ((canvas.0 - draw_w) / 2.0, (canvas.1 - draw_h) / 2.0);
        let (left, top) = (offset_x.max(0.0), offset_y.max(0.0));
        let (right, bottom) = ((offset_x + draw_w).min(canvas.0), (offset_y + draw_h).min(canvas.1));
        if right - left < 0.5 || bottom - top < 0.5 {
            return None;
        }

        let (u0, u1) = ((left - offset_x) / draw_w, (right - offset_x) / draw_w);
        let (v0, v1) = ((top - offset_y) / draw_h, (bottom - offset_y) / draw_h);
        Some(Placed { dst: [left, top, right, bottom], uv: [self.source(u0, v0), self.source(u1, v0), self.source(u1, v1), self.source(u0, v1)] })
    }

    fn draw_size(&self, (content_w, content_h): (f32, f32), canvas: (f32, f32)) -> (f32, f32) {
        if self.sizing == Sizing::Stretch {
            return canvas;
        }
        let (by_width, by_height) = (canvas.0 / content_w, canvas.1 / content_h);

        let scale = if self.sizing == Sizing::Fill { by_width.max(by_height) } else { by_width.min(by_height) };
        (content_w * scale, content_h * scale)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Placed {
    pub dst: [f32; 4],
    pub uv: [[f32; 2]; 4],
}

impl Placed {

    pub fn src_rect(&self) -> [f32; 4] {

        let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for [x, y] in self.uv {
            left = left.min(x);
            right = right.max(x);
            top = top.min(y);
            bottom = bottom.max(y);
        }
        [left, top, right, bottom]
    }

    pub fn uv_at(&self, fx: f32, fy: f32) -> [f32; 2] {
        let top = between(self.uv[0], self.uv[1], fx);
        let bottom = between(self.uv[3], self.uv[2], fx);
        between(top, bottom, fy)
    }
}

fn between(a: [f32; 2], b: [f32; 2], k: f32) -> [f32; 2] {
    [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum Curve {

    #[default]
    Even,

    Linear,

    Smooth,
}

impl Curve {

    pub fn shape(self, x: f32) -> f32 {
        match self {

            Curve::Even => (x * std::f32::consts::FRAC_PI_2).sin(),
            Curve::Linear => x,

            Curve::Smooth => x * x * (3.0 - 2.0 * x),
        }
    }
}

pub fn ramp(d: i64, f: i64) -> f32 {
    if f > 0 {
        (d as f32 / f as f32).clamp(0.0, 1.0)
    } else {
        1.0
    }
}
