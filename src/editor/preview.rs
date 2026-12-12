use std::time::{Duration, Instant};

use eframe::egui::text::LayoutJob;
use eframe::egui::{self, Align, Align2, Color32, CursorIcon, FontId, Layout, Pos2, Rect, RichText, Sense, Shape, Stroke, Vec2};

use crate::ui_kit::theme::*;
use super::media::{Frame, Ratio, Sizing};
use super::panels::SEEK_EVERY;
use super::shortcuts::{self, Act};
use super::EditorApp;

pub(super) const RATIOS: [(Option<Ratio>, &str); 7] = [
    (None, "Original"),
    (Some((16, 9)), "16:9"),
    (Some((9, 16)), "9:16"),
    (Some((1, 1)), "1:1"),
    (Some((4, 5)), "4:5"),
    (Some((4, 3)), "4:3"),
    (Some((21, 9)), "21:9"),
];

const BAR_H: f32 = 44.0;

const GRIP: f32 = 14.0;

const TINY: f32 = 32.0;

const RELAYOUT_FRAMES: u8 = 4;

const HIDE_AFTER: f64 = 2.5;

const FS_BAR_H: f32 = 96.0;
const FS_PAD: f32 = 24.0;

pub(super) struct Fullscreen {

    maximized: bool,

    entered: f64,
    touched: f64,

    dragging: bool,

    settling: u8,

    hide_scheduled: bool,
}

pub(super) struct CropEdit {
    pub(super) id: u64,

    rect: [f32; 4],

    shape: usize,

    drag: Option<([bool; 4], [f32; 4])>,
}

fn crop_shapes(canvas: (f32, f32)) -> [(&'static str, Option<f32>); 5] {
    [("Libre", None), ("Lienzo", Some(canvas.0 / canvas.1)), ("16:9", Some(16.0 / 9.0)), ("9:16", Some(9.0 / 16.0)), ("1:1", Some(1.0))]
}

fn placed_in(area: Rect, r: [f32; 4]) -> Rect {
    Rect::from_min_max(area.lerp_inside(Vec2::new(r[0], r[1])), area.lerp_inside(Vec2::new(r[2], r[3])))
}

fn textured(tex: egui::TextureId, dst: Rect, uv: [[f32; 2]; 4], alpha: f32) -> Shape {
    let mut mesh = egui::Mesh::with_texture(tex);
    let tint = Color32::WHITE.gamma_multiply(alpha);
    let corners = [dst.left_top(), dst.right_top(), dst.right_bottom(), dst.left_bottom()];
    for (corner, spot) in corners.into_iter().zip(uv) {
        mesh.vertices.push(egui::epaint::Vertex { pos: corner, uv: Pos2::new(spot[0], spot[1]), color: tint });
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    Shape::mesh(mesh)
}

fn centered_crop(aspect: f32, size: (f32, f32)) -> [f32; 4] {
    let (wide, tall) = if size.0 / size.1 > aspect { (aspect * size.1 / size.0, 1.0) } else { (1.0, size.0 / aspect / size.1) };
    [(1.0 - wide) / 2.0, (1.0 - tall) / 2.0, (1.0 + wide) / 2.0, (1.0 + tall) / 2.0]
}

impl CropEdit {

    fn edges_under(&self, at: Pos2, shown: Rect) -> Option<[bool; 4]> {
        let close = |pos: f32, edge: f32| (pos - edge).abs() <= GRIP;
        let within_rows = (shown.top() - GRIP..=shown.bottom() + GRIP).contains(&at.y);
        let within_cols = (shown.left() - GRIP..=shown.right() + GRIP).contains(&at.x);
        let edges = [
            close(at.x, shown.left()) && within_rows,
            close(at.y, shown.top()) && within_cols,
            close(at.x, shown.right()) && within_rows,
            close(at.y, shown.bottom()) && within_cols,
        ];
        if edges.contains(&true) {
            Some(edges)
        } else {
            shown.contains(at).then_some([true; 4])
        }
    }
}

impl EditorApp {
    pub(super) fn preview(&mut self, ui: &mut egui::Ui) {
        let all = ui.available_rect_before_wrap();

        if self.crop.as_ref().is_some_and(|c| self.find(c.id).is_none()) {
            self.crop = None;
        }
        if self.crop.is_some() {

            let bottom = all.bottom() - BAR_H - 8.0;
            let area = Rect::from_min_max(all.min, Pos2::new(all.right(), bottom));
            let bar = Rect::from_min_max(Pos2::new(all.left(), bottom + 8.0), all.max);
            self.crop_view(ui, area, bar);
            return;
        }
        let header = Rect::from_min_size(all.min, Vec2::new(all.width(), 34.0));
        let bar_h = 58.0;
        let bar = Rect::from_min_max(Pos2::new(all.left(), all.bottom() - bar_h), all.max);
        let monitor = Rect::from_min_max(
            Pos2::new(all.left(), header.bottom() + 8.0),
            Pos2::new(all.right(), bar.top() - 10.0),
        );
        self.preview_header(ui, header);

        ui.painter().rect_filled(monitor, 10.0, BG_DEEP);
        ui.painter().rect_stroke(monitor, 10.0, Stroke::new(1.0_f32, LINE));
        self.canvas_view(ui, monitor.shrink(10.0));
        self.transport(ui, bar);
    }

    fn preview_header(&mut self, ui: &mut egui::Ui, area: Rect) {
        ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
        ui.horizontal_centered(|ui| {
            let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 3.0, ACCENT);
            ui.add_space(6.0);
            ui.label(RichText::new("Previsualización").family(bold()).size(12.5).color(TEXT));
            if let Some(probe) = self.edit().first_video().and_then(|c| self.loader.probe(&c.path)) {
                ui.add_space(10.0);
                ui.label(RichText::new(format!("{}×{}", probe.width, probe.height)).family(mono()).size(9.5).color(MUTED));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                egui::Frame::none()
                    .fill(CARD_HIGH)
                    .rounding(8.0)
                    .inner_margin(egui::Margin::symmetric(5.0, 3.0))
                    .show(ui, |ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let tip = format!("Pantalla completa ({})", shortcuts::short(&self.prefs.keys, Act::Fullscreen));
                            ui.add_enabled_ui(!self.is_empty(), |ui| {
                                if icon_only_button(ui, Glyph::Fullscreen, Kind::Ghost, &tip).clicked() {
                                    self.toggle_fullscreen();
                                }
                            });
                            ui.add_space(4.0);
                            self.ratio_chip(ui);
                        });
                    });
            });
        });
        });
    }

    fn transport(&mut self, ui: &mut egui::Ui, area: Rect) {
        ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
        let painter = ui.painter();
        painter.rect_filled(area, 10.0, CARD_HIGH);
        painter.rect_stroke(area, 10.0, Stroke::new(1.0_f32, LINE));
        let (now, total) = (self.pos(), self.total());
        let progress = if total > 0 { (now as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };

        painter.text(Pos2::new(area.left() + 16.0, area.center().y - 10.0), Align2::LEFT_CENTER, fmt_time(now), FontId::new(15.0, mono()), TEXT);
        painter.text(Pos2::new(area.left() + 16.0, area.center().y + 10.0), Align2::LEFT_CENTER, format!("de {}", fmt_time(total)), FontId::new(9.5, mono()), MUTED);

        let rail = Rect::from_min_max(Pos2::new(area.left() + 16.0, area.bottom() - 8.0), Pos2::new(area.right() - 16.0, area.bottom() - 6.0));
        painter.rect_filled(rail, 1.0, CONTROL);
        if progress > 0.0 {
            let filled = Rect::from_min_max(rail.min, Pos2::new(rail.left() + rail.width() * progress, rail.bottom()));
            painter.rect_filled(filled, 1.0, ACCENT);
        }
        let play = Rect::from_center_size(area.center(), Vec2::splat(38.0));
        let resp = ui.put(play, |ui: &mut egui::Ui| {
            ui.add_enabled_ui(!self.is_empty(), |ui| {
                let tip = format!("Reproducir o pausar ({})", shortcuts::short(&self.prefs.keys, Act::PlayPause));
                play_button(ui, self.playing, 38.0).on_hover_text(tip)
            })
            .inner
        });
        if resp.clicked() {
            self.toggle_play();
        }

        let empty = self.is_empty();
        let keys = self.prefs.keys.clone();
        let step = |ui: &mut egui::Ui, glyph: Glyph, act: Act, dx: f32| {
            let at = Rect::from_center_size(area.center() + Vec2::new(dx, 0.0), Vec2::splat(32.0));
            ui.put(at, |ui: &mut egui::Ui| {
                ui.add_enabled_ui(!empty, |ui| {
                    let tip = format!("{} ({})", if act == Act::PrevFrame { "Cuadro anterior" } else { "Cuadro siguiente" }, shortcuts::short(&keys, act));
                    icon_only_button(ui, glyph, Kind::Secondary, &tip)
                })
                .inner
            })
        };
        if step(ui, Glyph::Back, Act::PrevFrame, -50.0).clicked() {
            self.step(-self.frame_at_cursor());
        }
        if step(ui, Glyph::Forward, Act::NextFrame, 50.0).clicked() {
            self.step(self.frame_at_cursor());
        }

        let scrub = ui.interact(rail.expand2(Vec2::new(0.0, 6.0)), ui.id().with("scrub"), Sense::click_and_drag());
        if (scrub.clicked() || scrub.dragged()) && total > 0 {
            if let Some(pos) = scrub.interact_pointer_pos() {
                let t = ((pos.x - rail.left()) / rail.width()).clamp(0.0, 1.0);
                self.seek((total as f32 * t) as i64);
            }
        }
        ui.painter().text(
            Pos2::new(area.right() - 16.0, area.center().y),
            Align2::RIGHT_CENTER,
            if self.playing { "En reproducción" } else { "En pausa" },
            FontId::new(10.0, egui::FontFamily::Proportional),
            if self.playing { ACCENT_TEXT } else { MUTED },
        );
        });
    }

    fn ratio_chip(&mut self, ui: &mut egui::Ui) {
        let current = RATIOS.iter().find(|r| r.0 == self.ratio).map_or("Original", |r| r.1);
        let chip = button(ui, current, Kind::Secondary).on_hover_text("Forma del video: horizontal, vertical, cuadrado…");
        let menu = ui.id().with("ratio_menu");
        if chip.clicked() {
            ui.memory_mut(|m| m.toggle_popup(menu));
        }
        let first = self.edit().first_video().and_then(|c| self.loader.probe(&c.path)).map(|p| (p.width, p.height));
        let mut picked = None;
        egui::popup_above_or_below_widget(ui, menu, &chip, egui::AboveOrBelow::Below, egui::PopupCloseBehavior::CloseOnClick, |ui| {
            menu_style(ui);
            ui.set_min_width(170.0);
            for (ratio, label) in RATIOS {
                let tip = match (ratio, first) {
                    (None, Some((w, h))) => format!("Igual que el primero ({w}×{h})"),
                    (None, None) => "Igual que el primero".to_string(),
                    (Some((w, h)), _) => format!("{w} de ancho por {h} de alto"),
                };
                if ui.add(egui::Button::new(label).selected(ratio == self.ratio)).on_hover_text(tip).clicked() {
                    picked = Some(ratio);
                }
            }
        });
        if let Some(ratio) = picked {
            self.set_ratio(ratio);
        }
    }

    fn canvas_view(&mut self, ui: &mut egui::Ui, area: Rect) {
        let resp = ui.interact(area, ui.id().with("canvas"), Sense::click());
        let painter = ui.painter_at(area);
        let (canvas_w, canvas_h) = self.canvas_shape();
        let scale = (area.width() / canvas_w).min(area.height() / canvas_h);
        let canvas = Rect::from_center_size(area.center(), Vec2::new(canvas_w, canvas_h) * scale);

        painter.rect_filled(canvas, 8.0, if self.is_empty() { BG_DEEP } else { Color32::BLACK });

        let px = ui.ctx().pixels_per_point();
        let shown = (canvas.width() * px).round() as u32;
        let screen = (ui.ctx().screen_rect().width() * px).round() as u32;
        self.fit_preview(shown.max(screen));

        if self.is_empty() {
            let mark = Rect::from_center_size(area.center() - egui::vec2(0.0, 64.0), Vec2::splat(54.0));
            painter.rect_filled(mark, 15.0, ACCENT);
            for s in glyph(Glyph::Film, mark.center(), 25.0, WHITE) {
                painter.add(s);
            }
            painter.text(area.center() + egui::vec2(0.0, 8.0), Align2::CENTER_CENTER, "Acá va a aparecer tu video", FontId::new(20.0, bold()), TEXT);
            painter.text(area.center() + egui::vec2(0.0, 36.0), Align2::CENTER_CENTER, "Elegí un clip de la biblioteca o arrastralo a la línea de tiempo", FontId::proportional(13.0), MUTED);
            painter.rect_stroke(canvas, 8.0, Stroke::new(1.0_f32, LINE));
            return;
        }
        match self.preview_error() {
            Some(problem) => {
                let mut job = LayoutJob::simple(problem, FontId::proportional(14.0), MUTED, (canvas.width() - 48.0).clamp(120.0, 480.0));
                job.halign = Align::Center;
                let text = painter.layout_job(job);
                painter.galley(Pos2::new(canvas.center().x, canvas.center().y - text.size().y / 2.0), text, MUTED);
            }
            None => {

                let clipped = painter.with_clip_rect(canvas.intersect(painter.clip_rect()));
                for layer in &self.layers {
                    let Some((ti, i)) = self.find(layer.piece()) else { continue };
                    let source = layer.tex.size_vec2();
                    let Some(place) = self.tracks[ti].clips[i].frame.place((source.x, source.y), (canvas_w, canvas_h)) else { continue };
                    let min = canvas.min + Vec2::new(place.dst[0], place.dst[1]) * scale;
                    let max = canvas.min + Vec2::new(place.dst[2], place.dst[3]) * scale;
                    clipped.add(textured(layer.tex.id(), Rect::from_min_max(min, max), place.uv, layer.alpha));
                }
            }
        }

        if area != ui.ctx().screen_rect() {
            painter.rect_stroke(canvas, 8.0, Stroke::new(1.0_f32, LINE));
        }
        if resp.clicked() {
            self.toggle_play();
        }
    }

    pub(super) fn toggle_fullscreen(&mut self) {
        if self.fullscreen.is_some() {
            self.exit_fullscreen();
            return;
        }
        if self.is_empty() {
            return;
        }
        let now = self.ctx.input(|i| i.time);
        self.ctx.memory_mut(|m| m.close_popup());
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));

        self.reupload_layers();
        let maximized = self.ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        self.fullscreen = Some(Fullscreen {
            maximized,
            entered: now,
            touched: now,
            dragging: false,
            settling: RELAYOUT_FRAMES,
            hide_scheduled: false,
        });
    }

    pub(super) fn exit_fullscreen(&mut self) {
        let Some(state) = self.fullscreen.take() else { return };
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        if state.maximized {
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }

        self.ctx.request_repaint();
        if state.dragging {
            if let Some(t) = self.scrub_t.take() {
                self.seek(t);
            }
        }
    }

    fn reupload_layers(&mut self) {
        for layer in &mut self.layers {
            layer.stale = true;
        }
        self.ctx.request_repaint();
    }

    pub(super) fn fullscreen_view(&mut self, ui: &mut egui::Ui, all: egui::Rect) {
        ui.painter().rect_filled(all, 0.0, Color32::BLACK);
        self.canvas_view(ui, all);

        let bar = Rect::from_min_max(Pos2::new(all.left(), all.bottom() - FS_BAR_H), all.max);
        let (now, moved, pointer) = ui.input(|i| (i.time, i.pointer.delta() != Vec2::ZERO || i.pointer.any_pressed(), i.pointer.hover_pos()));
        let Some(state) = self.fullscreen.as_mut() else { return };

        if state.settling > 0 {
            state.settling -= 1;
            ui.ctx().request_repaint();
        }
        if moved {
            state.touched = now;
            state.hide_scheduled = false;
        }

        let held = state.dragging || pointer.is_some_and(|p| bar.contains(p));
        let idle = now - state.touched;
        let visible = held || idle < HIDE_AFTER;

        if visible && !held && !state.hide_scheduled {
            state.hide_scheduled = true;
            ui.ctx().request_repaint_after(Duration::from_secs_f64(HIDE_AFTER - idle));
        }
        let opacity = if reduced_motion() {
            f32::from(u8::from(visible))
        } else {
            let id = egui::Id::new("fs_bar").with(state.entered.to_bits());
            ui.ctx().animate_bool_with_time_and_easing(id, visible, T_FADE, ease_out)
        };
        if !visible {
            ui.ctx().set_cursor_icon(CursorIcon::None);
        }
        if opacity > 0.0 {
            self.fullscreen_bar(ui, bar, opacity);
        }
    }

    fn fullscreen_bar(&mut self, ui: &mut egui::Ui, bar: Rect, alpha: f32) {

        let mut shade = egui::Mesh::default();
        let clear = Color32::TRANSPARENT;
        let dark = BADGE.gamma_multiply(alpha);
        for (pos, color) in [(bar.left_top(), clear), (bar.right_top(), clear), (bar.right_bottom(), dark), (bar.left_bottom(), dark)] {
            shade.colored_vertex(pos, color);
        }
        shade.add_triangle(0, 1, 2);
        shade.add_triangle(0, 2, 3);
        ui.painter().add(Shape::mesh(shade));

        let panel = Rect::from_min_max(
            Pos2::new(bar.left() + FS_PAD, bar.bottom() - FS_PAD - 64.0),
            Pos2::new(bar.right() - FS_PAD, bar.bottom() - FS_PAD),
        );
        let painter = ui.painter();
        let glass = CARD_HIGH;
        painter.rect_filled(panel, 12.0, Color32::from_rgba_unmultiplied(glass.r(), glass.g(), glass.b(), (240.0 * alpha) as u8));
        painter.rect_stroke(panel, 12.0, Stroke::new(1.0_f32, LINE.gamma_multiply(alpha)));
        painter.rect_filled(Rect::from_min_size(panel.min + egui::vec2(16.0, 0.0), egui::vec2(72.0, 2.0)), 1.0, ACCENT.gamma_multiply(alpha));

        ui.interact(panel, ui.id().with("fs_bar"), Sense::click());

        let mut row = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(panel.shrink2(egui::vec2(14.0, 12.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        row.multiply_opacity(alpha);
        row.spacing_mut().item_spacing.x = 12.0;

        let tip = format!("Reproducir / pausar ({})", shortcuts::short(&self.prefs.keys, Act::PlayPause));
        if play_button(&mut row, self.playing, 40.0).on_hover_text(tip).clicked() {
            self.toggle_play();
        }
        row.add_space(12.0);
        let total = self.total();
        let now = self.pos();
        row.allocate_ui_with_layout(egui::vec2(150.0, 40.0), Layout::top_down(Align::LEFT), |ui| {
            ui.add_space(2.0);
            ui.label(RichText::new(fmt_time(now)).family(mono()).size(14.0).color(TEXT));
            ui.label(RichText::new(format!("de {}", fmt_time(total))).family(mono()).size(9.5).color(MUTED));
        });
        row.add_space(14.0);

        let mut exit = false;
        row.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if icon_button(ui, Glyph::ExitFullscreen, "Salir", Kind::Secondary, egui::vec2(98.0, 34.0))
                .on_hover_text("Salir de pantalla completa (Esc)")
                .clicked()
            {
                exit = true;
            }
            ui.add_space(14.0);
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), Sense::click_and_drag());
            self.seek_bar(ui, rect, &resp);
        });
        if exit {
            self.exit_fullscreen();
        }
    }

    fn seek_bar(&mut self, ui: &egui::Ui, rect: Rect, resp: &egui::Response) {
        let total = self.total().max(1);
        let at_x = |x: f32| (((x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64 * total as f64) as i64;
        let of_t = |t: i64| rect.left() + rect.width() * (t as f32 / total as f32).clamp(0.0, 1.0);
        let holding = resp.is_pointer_button_down_on();

        if let (true, Some(pointer)) = (holding, resp.interact_pointer_pos()) {
            let t = at_x(pointer.x);
            if self.scrub_t != Some(t) {

                self.scrub_t = Some(t);
                ui.ctx().request_repaint();
            }
            if t != self.clock.pos() {
                if ui.input(|i| i.pointer.any_pressed()) || self.last_seek.elapsed() > SEEK_EVERY {
                    self.seek(t);
                    self.last_seek = Instant::now();
                } else {
                    ui.ctx().request_repaint_after(SEEK_EVERY);
                }
            }
        } else if self.fullscreen.as_ref().is_some_and(|f| f.dragging) {
            if let Some(t) = self.scrub_t.take() {
                if t != self.clock.pos() {
                    self.seek(t);
                }
            }
        }
        if let Some(state) = self.fullscreen.as_mut() {
            state.dragging = holding;
        }

        let near = holding || resp.hovered();
        let thickness = if near { 6.0 } else { 4.0 };
        let rail = Rect::from_center_size(rect.center(), egui::vec2(rect.width(), thickness));
        let head = of_t(self.pos());
        let painter = ui.painter();
        painter.rect_filled(rail, thickness / 2.0, WHITE.gamma_multiply(0.18));
        painter.rect_filled(Rect::from_min_max(rail.min, Pos2::new(head, rail.bottom())), thickness / 2.0, ACCENT);
        for &marker in &self.markers {
            let center = Pos2::new(of_t(marker), rail.center().y);
            painter.rect_filled(Rect::from_center_size(center, egui::vec2(2.0, thickness + 6.0)), 1.0, ACCENT_TEXT.gamma_multiply(0.75));
        }
        let radius = if near { 7.0 } else { 4.0 };
        painter.circle_filled(Pos2::new(head, rail.center().y), radius, ACCENT_STRONG);
        painter.circle_stroke(Pos2::new(head, rail.center().y), radius, Stroke::new(1.5_f32, CARD_HIGH));

        if let Some(hover) = resp.hover_pos().filter(|_| !holding) {
            let text = painter.layout_no_wrap(fmt_time(at_x(hover.x)), FontId::proportional(12.0), TEXT);
            let mut box_rect = Rect::from_center_size(Pos2::new(hover.x, rect.top() - 6.0 - text.size().y / 2.0), text.size() + egui::vec2(12.0, 6.0));

            box_rect = box_rect.translate(egui::vec2((rect.left() - box_rect.left()).max(0.0) + (rect.right() - box_rect.right()).min(0.0), 0.0));
            painter.rect_filled(box_rect, 5.0, CARD_HIGH);
            painter.rect_stroke(box_rect, 5.0, Stroke::new(1.0_f32, LINE));
            painter.galley(box_rect.center() - text.size() / 2.0, text, TEXT);
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
    }

    pub(super) fn start_crop(&mut self) {
        let Some((ti, i)) = self.selected_video() else { return };
        let piece = &self.tracks[ti].clips[i];
        let [left, top, right, bottom] = piece.frame.crop;
        let (start_corner, end_corner) = (piece.frame.view(left, top), piece.frame.view(right, bottom));
        let rect = [start_corner[0].min(end_corner[0]), start_corner[1].min(end_corner[1]), start_corner[0].max(end_corner[0]), start_corner[1].max(end_corner[1])];
        let (id, from, to) = (piece.id, piece.start, piece.end());
        if !(from..to).contains(&self.pos()) {
            self.seek(from);
        }
        self.pause();
        self.crop = Some(CropEdit { id, rect, shape: 0, drag: None });
    }

    fn crop_view(&mut self, ui: &mut egui::Ui, area: Rect, bar: Rect) {
        let Some(mut crop) = self.crop.take() else { return };
        let Some((ti, i)) = self.find(crop.id) else { return };
        let frame = self.tracks[ti].clips[i].frame;

        let whole = Frame { crop: [0.0, 0.0, 1.0, 1.0], sizing: Sizing::Whole, ..frame };
        let painter = ui.painter_at(area);
        let Some(layer) = self.layers.iter().find(|l| l.piece() == crop.id) else {
            painter.text(area.center(), Align2::CENTER_CENTER, "Llevá el cursor a un lugar donde se vea este clip", FontId::proportional(14.0), MUTED);
            self.crop_bar(ui, bar, crop, (16.0, 9.0));
            return;
        };
        let source = layer.tex.size_vec2();
        let (whole_w, whole_h) = whole.view_size((source.x, source.y));
        let fit = (area.width() / whole_w).min(area.height() / whole_h);
        let image = Rect::from_center_size(area.center(), Vec2::new(whole_w, whole_h) * fit);
        let corners = [whole.source(0.0, 0.0), whole.source(1.0, 0.0), whole.source(1.0, 1.0), whole.source(0.0, 1.0)];
        painter.add(textured(layer.tex.id(), image, corners, 1.0));

        let resp = ui.interact(image.expand(GRIP), ui.id().with("crop"), Sense::drag());
        let shown = placed_in(image, crop.rect);
        if resp.drag_started() {
            crop.drag = resp.interact_pointer_pos().and_then(|at| crop.edges_under(at, shown)).map(|edges| (edges, crop.rect));
        }
        if let (Some((edges, from)), true) = (crop.drag, resp.dragged()) {
            let moved = resp.interact_pointer_pos().unwrap_or_default() - ui.input(|i| i.pointer.press_origin()).unwrap_or_default();
            let aspect = crop_shapes(self.canvas_shape())[crop.shape].1;

            let dist = (moved.x / image.width(), moved.y / image.height());
            let smallest = (TINY / image.width(), TINY / image.height());
            crop.rect = drag_crop(from, edges, dist, smallest, aspect.map(|a| a * whole_h / whole_w));
        }
        if resp.drag_stopped() {
            crop.drag = None;
        }
        let hovered_edges = resp.hover_pos().or_else(|| resp.interact_pointer_pos()).and_then(|at| crop.drag.map(|d| d.0).or_else(|| crop.edges_under(at, shown)));
        if let Some(edges) = hovered_edges {
            ui.ctx().set_cursor_icon(reshape_cursor(edges));
        }

        let cut = placed_in(image, crop.rect);
        paint_outside(&painter, image, cut);
        let hairline = Stroke::new(1.0_f32, WHITE.gamma_multiply(0.35));
        for third in [1.0, 2.0] {
            painter.vline(cut.left() + cut.width() * third / 3.0, cut.y_range(), hairline);
            painter.hline(cut.x_range(), cut.top() + cut.height() * third / 3.0, hairline);
        }
        painter.rect_stroke(cut, 0.0, Stroke::new(1.5_f32, WHITE));
        paint_corners(&painter, cut);
        self.crop_bar(ui, bar, crop, (whole_w, whole_h));
    }

    fn crop_bar(&mut self, ui: &mut egui::Ui, bar: Rect, mut crop: CropEdit, size: (f32, f32)) {

        ui.painter().rect_filled(bar, 10.0, CARD_HIGH);
        ui.painter().rect_stroke(bar, 10.0, Stroke::new(1.0_f32, LINE));
        let inner = bar.shrink2(Vec2::new(10.0, 5.0));
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)));
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(RichText::new("Recorte").family(bold()).size(12.0).color(TEXT));
        ui.add_space(6.0);
        for (k, (label, aspect)) in crop_shapes(self.canvas_shape()).iter().enumerate() {
            let kind = if crop.shape == k { Kind::Selected } else { Kind::Secondary };
            if button(&mut ui, label, kind).clicked() && crop.shape != k {
                crop.shape = k;
                if let Some(a) = aspect {
                    crop.rect = centered_crop(*a, size);
                }
            }
        }
        let (mut apply, mut cancel) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            apply |= button(ui, "Listo", Kind::Primary).on_hover_text("Enter").clicked();
            cancel |= button(ui, "Cancelar", Kind::Secondary).on_hover_text("Esc").clicked();
            if button(ui, "Ver todo", Kind::Ghost).on_hover_text("Volver a la imagen entera").clicked() {
                crop.rect = [0.0, 0.0, 1.0, 1.0];
                crop.shape = 0;
            }
        });
        if apply {

            if let Some((ti, i)) = self.find(crop.id) {
                let whole = Frame { crop: [0.0, 0.0, 1.0, 1.0], ..self.tracks[ti].clips[i].frame };
                let (a, z) = (whole.source(crop.rect[0], crop.rect[1]), whole.source(crop.rect[2], crop.rect[3]));
                let rect = [a[0].min(z[0]), a[1].min(z[1]), a[0].max(z[0]), a[1].max(z[1])];
                self.selected = Some(crop.id);
                self.edit_frame(|f| f.crop = rect);
            }
        } else if !cancel {
            self.crop = Some(crop);
        }
    }
}

fn paint_outside(painter: &egui::Painter, image: Rect, cut: Rect) {
    let bands = [
        Rect::from_min_max(image.min, Pos2::new(image.right(), cut.top())),
        Rect::from_min_max(Pos2::new(image.left(), cut.bottom()), image.max),
        Rect::from_min_max(Pos2::new(image.left(), cut.top()), Pos2::new(cut.left(), cut.bottom())),
        Rect::from_min_max(Pos2::new(cut.right(), cut.top()), Pos2::new(image.right(), cut.bottom())),
    ];
    for band in bands {
        painter.rect_filled(band, 0.0, SCRIM);
    }
}

fn paint_corners(painter: &egui::Painter, cut: Rect) {
    let arm = 14.0_f32.min(cut.width() / 3.0).min(cut.height() / 3.0);
    let corners = [(cut.left_top(), 1.0, 1.0), (cut.right_top(), -1.0, 1.0), (cut.right_bottom(), -1.0, -1.0), (cut.left_bottom(), 1.0, -1.0)];
    for (corner, across, down) in corners {
        let bend = vec![corner + egui::vec2(arm * across, 0.0), corner, corner + egui::vec2(0.0, arm * down)];
        painter.add(Shape::line(bend, Stroke::new(3.5_f32, WHITE)));
    }
}

fn reshape_cursor(edges: [bool; 4]) -> CursorIcon {
    match edges {
        [true, true, true, true] => CursorIcon::Move,
        [true, true, false, false] | [false, false, true, true] => CursorIcon::ResizeNwSe,
        [true, false, false, true] | [false, true, true, false] => CursorIcon::ResizeNeSw,
        [true, false, false, false] | [false, false, true, false] => CursorIcon::ResizeHorizontal,
        _ => CursorIcon::ResizeVertical,
    }
}

fn drag_crop(from: [f32; 4], edges: [bool; 4], (dx, dy): (f32, f32), min: (f32, f32), aspect: Option<f32>) -> [f32; 4] {
    let [left, top, right, bottom] = from;
    if edges == [true; 4] {

        let dx = dx.clamp(-left, 1.0 - right);
        let dy = dy.clamp(-top, 1.0 - bottom);
        return [left + dx, top + dy, right + dx, bottom + dy];
    }
    let mut next = from;
    if edges[0] {
        next[0] = (left + dx).clamp(0.0, right - min.0);
    }
    if edges[2] {
        next[2] = (right + dx).clamp(left + min.0, 1.0);
    }
    if edges[1] {
        next[1] = (top + dy).clamp(0.0, bottom - min.1);
    }
    if edges[3] {
        next[3] = (bottom + dy).clamp(top + min.1, 1.0);
    }
    let Some(aspect) = aspect else { return next };

    let sideways = edges[0] || edges[2];
    let (mut wide, mut tall) = (next[2] - next[0], next[3] - next[1]);
    if sideways {
        tall = wide / aspect;
    } else {
        wide = tall * aspect;
    }
    let shrink = (1.0f32).min(1.0 / wide).min(1.0 / tall);
    let (wide, tall) = (wide * shrink, tall * shrink);
    let x = match (edges[0], edges[2]) {
        (true, false) => next[2] - wide,
        (false, true) => next[0],
        _ => (next[0] + next[2] - wide) / 2.0,
    };
    let y = match (edges[1], edges[3]) {
        (true, false) => next[3] - tall,
        (false, true) => next[1],
        _ => (next[1] + next[3] - tall) / 2.0,
    };
    let x = x.clamp(0.0, 1.0 - wide);
    let y = y.clamp(0.0, 1.0 - tall);
    [x, y, x + wide, y + tall]
}
