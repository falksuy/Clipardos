use eframe::egui::emath::TSTransform;
use eframe::egui::{self, Align, Color32, CursorIcon, Layout, Margin, RichText, Sense, Shape, Stroke};

use super::*;

pub fn modal(ctx: &egui::Context, id: &str, title: &str, subtitle: &str, width: f32, add: impl FnOnce(&mut egui::Ui)) -> bool {
    let title = crate::i18n::t(title);
    let subtitle = crate::i18n::t(subtitle);
    let screen = ctx.screen_rect();
    let win_id = egui::Id::new((id, "win"));
    let entrance = entrance(ctx, win_id);
    dim(ctx, id, screen, entrance);
    let mut closed = ctx.input(|i| i.key_pressed(egui::Key::Escape));

    let scale = if reduced_motion() { 1.0 } else { 0.97 + 0.03 * entrance };
    let layer = egui::LayerId::new(egui::Order::Foreground, win_id);
    ctx.set_transform_layer(layer, if scale < 1.0 { scale_about(screen.center(), scale) } else { TSTransform::IDENTITY });
    egui::Area::new(win_id)
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.multiply_opacity(entrance);
            egui::Frame::none()
                .fill(CARD)
                .stroke(Stroke::new(1.0_f32, LINE))
                .rounding(14.0)
                .shadow(egui::epaint::Shadow { offset: egui::vec2(0.0, 12.0), blur: 40.0, spread: 0.0, color: Color32::from_black_alpha(160) })
                .show(ui, |ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, 0.0);
                    header(ui, title, subtitle, &mut closed);
                    frame::full_line(ui);
                    add(ui);
                });
        });
    closed
}

fn dim(ctx: &egui::Context, id: &str, screen: egui::Rect, entrance: f32) {
    egui::Area::new(egui::Id::new((id, "dim")))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.painter().rect_filled(screen, 0.0, SCRIM.gamma_multiply(entrance));
            ui.allocate_response(screen.size(), Sense::click());
        });
}

fn header(ui: &mut egui::Ui, title: &str, subtitle: &str, closed: &mut bool) {
    egui::Frame::none().inner_margin(Margin { left: 26.0, right: 18.0, top: 20.0, bottom: 18.0 }).show(ui, |ui| {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.label(RichText::new(title).family(bold()).size(19.0).color(TEXT));
                if !subtitle.is_empty() {
                    ui.label(RichText::new(subtitle).color(MUTED));
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                if close_button(ui).clicked() {
                    *closed = true;
                }
            });
        });
    });
}

fn entrance(ctx: &egui::Context, win_id: egui::Id) -> f32 {
    let key = win_id.with("entrance");
    let pass = ctx.cumulative_pass_nr();

    let (now, by_key) = ctx.input(|i| (i.time, i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))));
    let (start, instant) = ctx.data_mut(|data| {

        let (start, instant) = match data.get_temp::<(f64, bool, u64)>(key) {
            Some((start, instant, last)) if last + 1 >= pass => (start, instant),
            _ => (now, by_key),
        };
        data.insert_temp(key, (start, instant, pass));
        (start, instant)
    });
    if instant {
        return 1.0;
    }
    let progress = (((now - start) as f32) / T_MODAL).clamp(0.0, 1.0);
    if progress < 1.0 {
        ctx.request_repaint();
    }
    ease_out(progress)
}

pub fn modal_body(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none().inner_margin(Margin::symmetric(26.0, 20.0)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing = egui::vec2(8.0, 10.0);
        add(ui);
    });
}

pub fn modal_footer(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    frame::full_line(ui);
    egui::Frame::none()
        .fill(BG_DEEP)
        .rounding(egui::Rounding { nw: 0.0, ne: 0.0, sw: 14.0, se: 14.0 })
        .inner_margin(Margin::symmetric(26.0, 16.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                add(ui);
            });
        });
}

fn close_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(32.0, 32.0), Sense::click());
    let center = rect.center();
    let mut shapes = Vec::with_capacity(3);
    if resp.hovered() {
        shapes.push(Shape::rect_filled(rect, 6.0, CONTROL_HOVER));
    }

    const HALF: f32 = 5.5;
    let stroke = Stroke::new(1.6_f32, if resp.hovered() { TEXT } else { MUTED });
    shapes.push(Shape::line_segment([center + egui::vec2(-HALF, -HALF), center + egui::vec2(HALF, HALF)], stroke));
    shapes.push(Shape::line_segment([center + egui::vec2(-HALF, HALF), center + egui::vec2(HALF, -HALF)], stroke));
    paint_pressed(ui, center, press(ui, &resp), PRESS_DEPTH_ICON, shapes);
    resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Cerrar · Esc")
}
