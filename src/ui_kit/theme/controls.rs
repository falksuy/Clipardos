use std::sync::Arc;

use eframe::egui::{self, Color32, CursorIcon, FontFamily, FontId, Galley, Margin, Pos2, Rect, Sense, Shape, Stroke, Vec2};

use super::icon::{self, GLYPH_GAP, GLYPH_W};
use crate::i18n::t as tr;
use super::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {

    Primary,

    Secondary,

    Selected,

    Ghost,

    Danger,
}

#[derive(Clone, Copy)]
enum Mood {
    Rest,
    Hover,
    Down,
}

fn mood(enabled: bool, resp: &egui::Response) -> Mood {
    if !enabled || !resp.is_pointer_button_down_on() && !resp.hovered() {
        Mood::Rest
    } else if resp.is_pointer_button_down_on() {
        Mood::Down
    } else {
        Mood::Hover
    }
}

fn paint(kind: Kind, enabled: bool, mood: Mood) -> (Color32, Color32) {
    if !enabled {

        return match kind {
            Kind::Primary | Kind::Selected => (ACCENT_DIM, DISABLED),
            _ => (Color32::TRANSPARENT, DISABLED),
        };
    }
    match kind {
        Kind::Primary => {
            let fill = match mood {
                Mood::Down => PRIMARY_PRESSED,
                Mood::Hover => PRIMARY_HOVER,
                Mood::Rest => ACCENT,
            };
            (fill, WHITE)
        }
        Kind::Selected => {
            let fill = match mood {
                Mood::Down => ACCENT_SOFT,
                Mood::Hover => ACCENT_SOFT_HOVER,
                Mood::Rest => ACCENT_SOFT,
            };
            (fill, ACCENT_TEXT)
        }
        Kind::Secondary => {
            let fill = match mood {
                Mood::Down => CONTROL,
                Mood::Hover => CONTROL_HOVER,
                Mood::Rest => Color32::TRANSPARENT,
            };
            (fill, if matches!(mood, Mood::Rest) { TEXT } else { WHITE })
        }
        Kind::Ghost => {
            let fill = match mood {
                Mood::Down => CONTROL,
                Mood::Hover => CONTROL_HOVER,
                Mood::Rest => Color32::TRANSPARENT,
            };
            (fill, if matches!(mood, Mood::Rest) { MUTED } else { TEXT })
        }
        Kind::Danger => {
            let fill = match mood {
                Mood::Down => DANGER_SOFT,
                Mood::Hover => DANGER_DIM,
                Mood::Rest => Color32::TRANSPARENT,
            };
            (fill, DANGER_TEXT)
        }
    }
}

fn edge(kind: Kind, enabled: bool, mood: Mood) -> Option<Color32> {
    match (kind, enabled) {
        (Kind::Secondary, false) => Some(LINE),
        (Kind::Secondary, true) => Some(match mood {
            Mood::Rest => LINE,
            _ => BORDER,
        }),
        (Kind::Selected, true) => Some(ACCENT),
        (Kind::Danger, true) => Some(DANGER_SOFT),
        _ => None,
    }
}

const RADIUS: f32 = 8.0;

enum Mark<'a> {
    None,
    Glyph(icon::Glyph),

    Image { texture: &'a egui::TextureHandle, side: f32, color: Option<Color32> },
}

impl Mark<'_> {

    fn width(&self, text: &str) -> f32 {
        let (side, gap) = match self {
            Mark::None => return 0.0,
            Mark::Glyph(_) => (GLYPH_W, GLYPH_GAP),
            Mark::Image { side, .. } => (*side, GLYPH_GAP),
        };
        if text.is_empty() {
            side
        } else {
            side + gap
        }
    }
}

fn draw(ui: &egui::Ui, rect: Rect, resp: &egui::Response, kind: Kind, mark: &Mark, icon_w: f32, galley: Arc<Galley>) {
    let enabled = ui.is_enabled();
    let state = mood(enabled, resp);
    let (fill, fg) = paint(kind, enabled, state);
    let mut shapes = vec![Shape::rect_filled(rect, RADIUS, fill)];
    if let Some(color) = edge(kind, enabled, state) {
        shapes.push(Shape::rect_stroke(rect.shrink(0.5), RADIUS, Stroke::new(1.0_f32, color)));
    }
    let left = rect.center().x - (icon_w + galley.size().x) / 2.0;
    match mark {
        Mark::None => {}
        Mark::Glyph(glyph) => shapes.extend(icon::shapes(*glyph, Pos2::new(left + GLYPH_W / 2.0, rect.center().y), fg)),
        Mark::Image { texture, side, color } => {

            let escala = ui.ctx().pixels_per_point();
            let al_pixel = |v: f32| (v * escala).round() / escala;
            let min = Pos2::new(al_pixel(left), al_pixel(rect.center().y - side / 2.0));
            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            let tint = if enabled { color.unwrap_or(fg) } else { DISABLED };
            shapes.push(Shape::image(texture.id(), Rect::from_min_size(min, Vec2::splat(*side)), uv, tint));
        }
    }

    let text_pos = Pos2::new(left + icon_w, rect.center().y - galley.size().y / 2.0 + 1.0);
    shapes.push(Shape::galley(ui.painter().round_pos_to_pixels(text_pos), galley, fg));
    paint_pressed(ui, rect.center(), press(ui, resp), PRESS_DEPTH, shapes);
}

fn measure(size: Vec2, galley: &Galley, mark: &Mark, text: &str) -> (f32, f32, f32) {
    let icon_w = mark.width(text);
    let w = if size.x > 0.0 { size.x } else { galley.size().x + icon_w + 32.0 };
    let h = if size.y > 0.0 { size.y } else { 34.0 };
    (icon_w, w, h)
}

fn button_impl(ui: &mut egui::Ui, mark: Mark, text: &str, kind: Kind, size: Vec2) -> egui::Response {
    let text = tr(text);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), FontId::proportional(13.5), Color32::PLACEHOLDER);
    let (icon_w, w, h) = measure(size, &galley, &mark, text);
    let sense = if ui.is_enabled() { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), sense);
    if ui.is_rect_visible(rect) {
        draw(ui, rect, &resp, kind, &mark, icon_w, galley);
    }
    if ui.is_enabled() {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    }
}

pub fn button_sized(ui: &mut egui::Ui, text: &str, kind: Kind, size: Vec2) -> egui::Response {
    button_impl(ui, Mark::None, text, kind, size)
}

pub fn button(ui: &mut egui::Ui, text: &str, kind: Kind) -> egui::Response {
    button_sized(ui, text, kind, Vec2::ZERO)
}

pub fn icon_button(ui: &mut egui::Ui, glyph: icon::Glyph, text: &str, kind: Kind, size: Vec2) -> egui::Response {
    button_impl(ui, Mark::Glyph(glyph), text, kind, size)
}

pub fn image_button(
    ui: &mut egui::Ui,
    texture: &egui::TextureHandle,
    side: f32,
    color: Option<Color32>,
    text: &str,
    kind: Kind,
    size: Vec2,
) -> egui::Response {
    button_impl(ui, Mark::Image { texture, side, color }, text, kind, size)
}

pub fn icon_only_button(ui: &mut egui::Ui, glyph: icon::Glyph, kind: Kind, tip: &str) -> egui::Response {
    let tip = tr(tip);
    button_impl(ui, Mark::Glyph(glyph), "", kind, Vec2::splat(32.0)).on_hover_text(tip).on_disabled_hover_text(tip)
}

pub fn icon_toggle(ui: &mut egui::Ui, glyph: icon::Glyph, on: bool, tip: &str) -> egui::Response {
    let tip = tr(tip);
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let fg = if !on {
            MUTED
        } else if resp.hovered() {
            TEXT
        } else {
            ICON
        };
        let mut shapes = Vec::new();
        if resp.hovered() {
            shapes.push(Shape::rect_filled(rect, 5.0, CONTROL_HOVER));
        }
        shapes.extend(icon::shapes(glyph, rect.center(), fg));
        if !on {

            let reach = egui::vec2(GLYPH_W / 2.0 + 1.0, GLYPH_W / 2.0 + 1.0);
            shapes.push(Shape::line_segment([rect.center() - reach, rect.center() + reach], Stroke::new(1.6_f32, fg)));
        }
        paint_pressed(ui, rect.center(), press(ui, &resp), PRESS_DEPTH_ICON, shapes);
    }
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(tip)
}

pub fn seg<T: PartialEq + Copy>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let Some(first) = options.first() else { return false };
    let _ = first;
    let mut picked = false;
    egui::Frame::none()
        .fill(CARD_HIGH)
        .stroke(Stroke::new(1.0_f32, LINE))
        .rounding(9.0)
        .inner_margin(Margin::same(3.0))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.horizontal(|ui| {
                let cell_w = ((ui.available_width() - 2.0 * (options.len() as f32 - 1.0)) / options.len() as f32).floor().max(40.0);
                for (option, label) in options {
                    let selected = *value == *option;
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(cell_w, 26.0), Sense::click());
                    if ui.is_rect_visible(rect) {
                        let hovered = resp.hovered();
                        let fill = match (selected, hovered) {
                            (true, _) => Some(ACCENT_SOFT),
                            (false, true) => Some(CONTROL_HOVER),
                            (false, false) => None,
                        };
                        if let Some(fill) = fill {
                            ui.painter().rect_filled(rect.shrink(0.5), 7.5, fill);
                        }
                        let color = match (selected, hovered) {
                            (true, _) => ACCENT_TEXT,
                            (false, true) => TEXT,
                            (false, false) => MUTED,
                        };
                        let family = if selected { bold() } else { FontFamily::Proportional };
                        let galley = ui.painter().layout_no_wrap(tr(label).to_owned(), FontId::new(13.0, family), color);
                        let pos = Pos2::new(rect.center().x - galley.size().x / 2.0, rect.center().y - galley.size().y / 2.0);
                        ui.painter().galley(ui.painter().round_pos_to_pixels(pos), galley, color);
                    }
                    if resp.clicked() && !selected {
                        *value = *option;
                        picked = true;
                    }
                    resp.on_hover_cursor(CursorIcon::PointingHand);
                }
            });
        });
    picked
}

pub fn toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(40.0, 22.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }

    let seen_key = resp.id.with("seen");
    let seen = ui.data(|d| d.get_temp::<bool>(seen_key));
    ui.data_mut(|d| d.insert_temp(seen_key, *on));
    let changed_outside = seen.is_some_and(|before| before != *on) && !resp.clicked_by(egui::PointerButton::Primary);
    let time = if changed_outside || reduced_motion() { 0.0 } else { T_TOGGLE };
    let t = ui.ctx().animate_bool_with_time_and_easing(resp.id, *on, time, ease_in_out);
    const ROUND: f32 = 11.0;
    ui.painter().rect_filled(rect, ROUND, mix(CONTROL, ACCENT, t));
    ui.painter().rect_stroke(rect.shrink(0.5), ROUND, Stroke::new(1.0_f32, mix(LINE, ACCENT_STRONG, t)));

    const INSET: f32 = 3.0;
    let knob = rect.height() - INSET * 2.0;
    let x = egui::lerp((rect.left() + INSET)..=(rect.right() - INSET - knob), t);
    let knob_rect = Rect::from_min_size(egui::pos2(x, rect.top() + INSET), egui::vec2(knob, knob));
    ui.painter().circle_filled(knob_rect.center(), knob / 2.0, mix(MUTED, WHITE, t));
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let channel = |from: u8, to: u8| (from as f32 + (to as f32 - from as f32) * t) as u8;
    Color32::from_rgb(channel(a.r(), b.r()), channel(a.g(), b.g()), channel(a.b(), b.b()))
}

pub fn tab(ui: &mut egui::Ui, text: &str, active: bool) -> egui::Response {
    let text = tr(text);
    let font = FontId::new(14.0, FontFamily::Proportional);
    let width = ui.painter().layout_no_wrap(text.to_owned(), font.clone(), TEXT).size().x + 28.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 34.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let color = if active || resp.hovered() { TEXT } else { MUTED };
        let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
        let pos = Pos2::new(rect.center().x - galley.size().x / 2.0, rect.center().y - galley.size().y / 2.0 - 1.0);
        ui.painter().galley(ui.painter().round_pos_to_pixels(pos), galley, color);

        let underline = match (active, resp.hovered()) {
            (true, _) => Some(ACCENT_STRONG),
            (false, true) => Some(LINE),
            (false, false) => None,
        };
        if let Some(color) = underline {
            let y = rect.bottom() - 1.0;
            ui.painter().hline(rect.center().x - 16.0..=rect.center().x + 16.0, y, Stroke::new(2.0_f32, color));
        }
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn fitted(painter: &egui::Painter, text: &str, room: f32) -> (Arc<Galley>, f32) {
    let mut size = 26.0;
    let mut galley = painter.layout_no_wrap(text.to_owned(), FontId::new(size, bold()), TEXT);
    while galley.size().x > room && size > 13.0 {
        size -= 1.0;
        galley = painter.layout_no_wrap(text.to_owned(), FontId::new(size, bold()), TEXT);
    }
    (galley, size)
}

pub fn keycap(ui: &mut egui::Ui, text: &str, waiting: bool) -> egui::Response {
    const HEIGHT: f32 = 76.0;
    const LIP: f32 = 5.0;
    const WIDEST: f32 = 280.0;
    let (galley, _) = fitted(ui.painter(), text, WIDEST - 36.0);
    let width = (galley.size().x + 44.0).clamp(96.0, WIDEST);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, HEIGHT), Sense::click());
    if ui.is_rect_visible(rect) {
        let sunk = press(ui, &resp);
        let lit = if resp.hovered() || waiting { 1.0 } else { 0.0 };
        let painter = ui.painter();

        painter.rect_filled(Rect::from_min_max(rect.min + egui::vec2(0.0, LIP), rect.max), 12.0, BG_DEEP);
        let face = Rect::from_min_size(rect.min + egui::vec2(0.0, LIP * sunk), egui::vec2(width, HEIGHT - LIP));
        painter.rect_filled(face, 12.0, mix(CONTROL, CONTROL_HOVER, lit));
        let rim = if waiting { WHITE } else { mix(LINE, BORDER, lit) };
        painter.rect_stroke(face.shrink(0.5), 12.0, Stroke::new(if waiting { 1.5_f32 } else { 1.0 }, rim));

        let pos = egui::pos2(face.left() + 18.0, face.bottom() - 14.0 - galley.size().y);
        painter.galley(painter.round_pos_to_pixels(pos), galley, if waiting { MUTED } else { TEXT });
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn chip(ui: &mut egui::Ui, text: &str) -> egui::Response {
    chip_colored(ui, text, MUTED)
}

pub fn chip_colored(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), FontId::new(11.5, FontFamily::Proportional), color);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(galley.size().x + 16.0, 21.0), Sense::hover());
    ui.painter().rect_filled(rect, 6.0, CARD_HIGH);
    ui.painter().rect_stroke(rect.shrink(0.5), 6.0, Stroke::new(1.0_f32, LINE));
    let pos = Pos2::new(rect.center().x - galley.size().x / 2.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(ui.painter().round_pos_to_pixels(pos), galley, color);
    resp
}

pub fn dot(ui: &mut egui::Ui, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.5, color);
    resp
}

pub fn gear_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::click());

    let c = ui.painter().round_pos_to_pixels(rect.center());
    let col = if resp.hovered() { TEXT } else { ICON };
    let mut shapes = vec![
        Shape::rect_filled(rect, 6.0, if resp.hovered() { CONTROL_HOVER } else { Color32::TRANSPARENT }),
        Shape::rect_stroke(rect.shrink(0.5), 6.0, Stroke::new(1.0_f32, BORDER)),
    ];
    shapes.extend(icon::glyph(Glyph::Gear, c, 19.0, col));
    paint_pressed(ui, c, press(ui, &resp), PRESS_DEPTH_ICON, shapes);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn play_button(ui: &mut egui::Ui, playing: bool, size: f32) -> egui::Response {
    let enabled = ui.is_enabled();
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), if enabled { Sense::click() } else { Sense::hover() });
    let fill = if !enabled {
        CONTROL_HOVER
    } else if resp.hovered() {
        ACCENT_STRONG
    } else {
        ACCENT
    };
    let c = rect.center();
    let mut shapes = vec![Shape::rect_filled(rect, 10.0, fill)];

    let k = size / 40.0;
    if playing {
        let bar = egui::vec2(4.5 * k, 15.0 * k);
        for side in [-5.0_f32, 5.0] {
            shapes.push(Shape::rect_filled(Rect::from_center_size(c + egui::vec2(side * k, 0.0), bar), 1.0, BLACK));
        }
    } else {
        let points = vec![c + egui::vec2(-5.0, -8.5) * k, c + egui::vec2(-5.0, 8.5) * k, c + egui::vec2(9.0, 0.0) * k];
        shapes.push(Shape::convex_polygon(points, BLACK, Stroke::NONE));
    }
    paint_pressed(ui, c, press(ui, &resp), PRESS_DEPTH_ICON, shapes);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn button_fit(ui: &mut egui::Ui, glyph: Option<icon::Glyph>, text: &str, kind: Kind, size: Vec2) -> egui::Response {
    let text = tr(text);
    let font = TextStyle::Button.resolve(ui.style());
    let mark = match glyph {
        Some(glyph) => Mark::Glyph(glyph),
        None => Mark::None,
    };
    let icon_w = mark.width(text);
    let room = size.x - icon_w - 2.0 * ui.spacing().button_padding.x;
    let fitted = super::text::one_line(ui.painter(), text.to_owned(), font, room);
    if !fitted.elided {
        return button_impl(ui, mark, text, kind, size);
    }
    let shown: String = fitted.rows.iter().flat_map(|row| row.glyphs.iter().map(|g| g.chr)).collect();
    button_impl(ui, mark, &shown, kind, size).on_hover_text(text)
}
