use eframe::egui::{self, Align, Color32, FontFamily, FontId, Layout, Margin, Pos2, RichText, Sense, Shape, Stroke, Vec2};

use super::*;
use crate::i18n::t;

const REDUCIDA: egui::TextureOptions = egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };

pub fn hero_card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(CARD_HIGH)
        .stroke(Stroke::new(1.0_f32, LINE))
        .rounding(12.0)
        .inner_margin(Margin::symmetric(24.0, 20.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

pub fn panel(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32, LINE))
        .rounding(12.0)
        .inner_margin(Margin::symmetric(20.0, 16.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 12.0;
            ui.label(RichText::new(t(title)).family(bold()).size(14.0).color(TEXT));
            full_line(ui);
            ui.spacing_mut().item_spacing.y = 12.0;
            add(ui);
        });
}

pub fn note_box(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(BG)
        .stroke(Stroke::new(1.0_f32, LINE))
        .rounding(10.0)
        .inner_margin(Margin::symmetric(16.0, 14.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.0;
            add(ui);
        });
}

pub fn caption(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(t(title).to_uppercase()).size(11.5).color(MUTED).extra_letter_spacing(1.2));
    ui.add_space(2.0);
}

pub(super) fn full_line(ui: &mut egui::Ui) {
    let area = ui.max_rect();
    let (line, _) = ui.allocate_exact_size(egui::vec2(area.width(), 1.0), Sense::hover());
    ui.painter().hline(area.x_range(), line.center().y, Stroke::new(1.0_f32, LINE));
}

pub fn row(ui: &mut egui::Ui, label: &str, label_w: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.set_min_height(34.0);
        ui.allocate_ui_with_layout(egui::vec2(label_w, 34.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_width(label_w);
            ui.label(RichText::new(t(label)).color(TEXT));
        });
        add(ui);
    });
}

pub fn row_label(ui: &mut egui::Ui, text: &str, width: f32) {
    ui.allocate_ui_with_layout(egui::vec2(width, 24.0), Layout::left_to_right(Align::Center), |ui| {
        ui.set_min_width(width);
        ui.label(RichText::new(t(text)).size(13.0).color(TEXT));
    });
}

pub fn hint(ui: &mut egui::Ui, indent: f32, text: impl Into<String>) {
    hint_line(ui, indent, text, true);
}

pub fn hint_gap(ui: &mut egui::Ui, indent: f32, text: impl Into<String>) {
    hint_line(ui, indent, text, false);
}

fn hint_line(ui: &mut egui::Ui, indent: f32, text: impl Into<String>, shown: bool) {
    ui.horizontal(|ui| {
        ui.add_space(indent);
        let texto: String = text.into();
        let line = egui::Label::new(RichText::new(t(&texto).to_string()).size(12.5).color(MUTED)).wrap();
        if shown {
            ui.add(line);
        } else {
            ui.add_visible(false, line);
        }
    });
}

pub fn field(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 7.0;
        ui.label(RichText::new(t(label)).size(12.0).color(MUTED));
        add(ui);
    });
}

pub fn stat(ui: &mut egui::Ui, label: &str, value: &str) {
    let width = ui.available_width();
    let label = t(label);
    let label_w = ui.painter().layout_no_wrap(label.to_owned(), FontId::new(12.5, FontFamily::Proportional), MUTED).size().x;
    let room = (width - label_w - 14.0).max(24.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.5).color(MUTED));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_sized([room, 18.0], egui::Label::new(RichText::new(value).size(12.5).color(TEXT)).truncate());
        });
    });
}

pub fn centered(ui: &mut egui::Ui, max_w: f32, add: impl FnOnce(&mut egui::Ui)) {
    let avail = ui.available_width();
    let width = avail.min(max_w);
    let side = ((avail - width) / 2.0).max(0.0);
    ui.horizontal_top(|ui| {
        ui.add_space(side);
        ui.vertical(|ui| {
            ui.set_width(width);
            add(ui);
        });
    });
}

pub fn app_icon(ui: &mut egui::Ui, size: f32) -> egui::Response {
    let Some(texture) = icono(ui) else {
        return ui.allocate_exact_size(Vec2::splat(size), Sense::hover()).1;
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    if ui.is_rect_visible(rect) {
        egui::Image::new((texture.id(), rect.size())).paint_at(ui, rect);
    }
    response
}

fn icono(ui: &egui::Ui) -> Option<&'static egui::TextureHandle> {
    static COMUN: std::sync::OnceLock<Option<egui::TextureHandle>> = std::sync::OnceLock::new();
    static DOBLE: std::sync::OnceLock<Option<egui::TextureHandle>> = std::sync::OnceLock::new();
    let (guardada, name, bytes) = if ui.ctx().pixels_per_point() > 1.2 {
        (&DOBLE, "icono-doble", &include_bytes!("../../../assets/logo-80.png")[..])
    } else {
        (&COMUN, "icono", &include_bytes!("../../../assets/logo-40.png")[..])
    };
    guardada
        .get_or_init(|| {
            let image = image::load_from_memory(bytes).ok()?.to_rgba8();
            let size = [image.width() as usize, image.height() as usize];
            let color = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
            Some(ui.ctx().load_texture(name, color, REDUCIDA))
        })
        .as_ref()
}

pub fn ring(ui: &mut egui::Ui, size: f32, frac: f32, big: &str, small: &str, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let painter = ui.painter();
    let center = rect.center();
    let radius = size / 2.0 - 5.0;
    const THICK: f32 = 5.0;
    painter.circle_stroke(center, radius, Stroke::new(THICK, LINE));
    let done = frac.clamp(0.0, 1.0);
    if done > 0.0 {

        const FROM: f32 = -std::f32::consts::FRAC_PI_2;
        let sweep = std::f32::consts::TAU * done;
        let steps = ((done * 90.0).ceil() as usize).max(2);
        let arc: Vec<Pos2> = (0..=steps)
            .map(|step| {
                let angle = FROM + sweep * step as f32 / steps as f32;
                center + egui::vec2(angle.cos(), angle.sin()) * radius
            })
            .collect();
        painter.add(Shape::line(arc.clone(), Stroke::new(THICK, color)));

        if let (Some(&from), Some(&to)) = (arc.first(), arc.last()) {
            painter.circle_filled(from, THICK / 2.0, color);
            painter.circle_filled(to, THICK / 2.0, color);
        }
    }
    let big_galley = painter.layout_no_wrap(big.to_owned(), FontId::new(size * 0.26, bold()), TEXT);
    let small_galley = painter.layout_no_wrap(small.to_owned(), FontId::new(11.0, FontFamily::Proportional), MUTED);
    let (big_size, small_size) = (big_galley.size(), small_galley.size());
    let top = center.y - (big_size.y + 2.0 + small_size.y) / 2.0;
    painter.galley(painter.round_pos_to_pixels(Pos2::new(center.x - big_size.x / 2.0, top)), big_galley, TEXT);
    painter.galley(painter.round_pos_to_pixels(Pos2::new(center.x - small_size.x / 2.0, top + big_size.y + 2.0)), small_galley, MUTED);
    resp
}
