use eframe::egui::{self, Align2, FontId, Pos2, Rect, RichText, Sense, Vec2};

use super::library;
use super::media::{self, Frame, Sizing, SPEED_MAX, SPEED_MIN};
use super::panels::{fmt_speed, SPEEDS};
use super::shortcuts::{self, Act};
use super::{EditorApp, HelpTab};
use crate::ui_kit::theme::*;

fn group(ui: &mut egui::Ui, title: &str) {
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).family(bold()).size(11.5).color(ACCENT_TEXT));
        let r = ui.available_rect_before_wrap();
        let y = r.center().y;
        ui.painter().hline(r.left()..=r.right(), y, egui::Stroke::new(1.0_f32, LINE));
    });
    ui.add_space(8.0);
}

fn datum(ui: &mut egui::Ui, name: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.add_space(1.0);
        ui.label(RichText::new(name).size(12.0).color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(value).family(mono()).size(10.5).color(TEXT));
        });
    });
}

fn edit_started(ui: &egui::Ui, r: &egui::Response) -> bool {
    let id = r.id.with("editando");
    let dragging = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    ui.data_mut(|d| d.insert_temp(id, r.is_pointer_button_down_on() || r.dragged()));
    r.changed() && !dragging
}

impl EditorApp {
    pub(super) fn props_panel(&mut self, ui: &mut egui::Ui) {
        let Some((track, index)) = self.selection() else {
            self.nothing_selected(ui);
            return;
        };
        let piece = self.tracks[track].clips[index].clone();

        ui.set_max_width(ui.available_width() - 8.0);
        self.head(ui, &piece.path, &piece);
        self.inspector_tabs(ui);
        ui.add_space(12.0);
        match self.inspector_tab {
            1 => {
                if let Some((video_track, video_index)) = self.selected_video() {
                    let frame = self.tracks[video_track].clips[video_index].frame;
                    self.image_group(ui, frame, &piece.path);
                } else {
                    ui.label(RichText::new("Este clip es sólo sonido: no tiene imagen que ajustar.").size(13.0).color(MUTED));
                }
            }
            2 => self.sound_group(ui, &piece.path),
            _ => {
                if piece.still() {
                    group(ui, "Duración");
                    ui.label(
                        RichText::new("Es un cuadro congelado: arrastrá su borde en la línea de tiempo para estirarlo.")
                            .size(13.0)
                            .color(MUTED),
                    );
                } else {
                    self.speed_group(ui, piece.speed);
                }
            }
        }
        ui.add_space(18.0);
        group(ui, "En la línea de tiempo");
        datum(ui, "Inicio", &fmt_time(piece.start));
        datum(ui, "Fin", &fmt_time(piece.end()));
        datum(ui, "Pista", &self.track_name(track));
    }

    fn nothing_selected(&mut self, ui: &mut egui::Ui) {
        ui.add_space(18.0);
        let (mark, _) = ui.allocate_exact_size(Vec2::splat(46.0), Sense::hover());
        ui.painter().rect_filled(mark, 13.0, ACCENT_DIM);
        for s in glyph(Glyph::Film, mark.center(), 22.0, ACCENT_TEXT) {
            ui.painter().add(s);
        }
        ui.add_space(14.0);
        ui.label(RichText::new("Nada elegido").family(bold()).size(17.0).color(TEXT));
        ui.add_space(4.0);
        ui.label(
            RichText::new("Tocá un clip de la línea de tiempo y acá aparecen su imagen, su velocidad y su sonido.")
                .size(13.0)
                .color(MUTED),
        );
        ui.add_space(14.0);
        let text = format!("Ver la guía y los atajos ({})", shortcuts::short(&self.prefs.keys, Act::Shortcuts));
        if button(ui, &text, Kind::Secondary).clicked() {
            self.open_help(HelpTab::Guide);
        }
    }

    fn head(&self, ui: &mut egui::Ui, path: &std::path::Path, piece: &super::timeline::Piece) {
        let video = self.selected_video().is_some();
        let tone = if video { ACCENT_TEXT } else { AUDIO_TEXT };
        ui.horizontal(|ui| {
            let (tile, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
            ui.painter().rect_filled(tile, 10.0, if video { ACCENT_SOFT } else { AUDIO_SOFT });
            for s in glyph(if video { Glyph::Film } else { Glyph::Speaker }, tile.center(), 18.0, tone) {
                ui.painter().add(s);
            }
            ui.add_space(2.0);
            ui.vertical(|ui| {
                let name = library::pretty_name(path);
                crate::ui_kit::theme::ensure_fonts(ui.ctx(), &[name.as_str()]);
                ui.add(
                    egui::Label::new(RichText::new(name).family(bold()).size(15.0).color(TEXT)).truncate(),
                )
                .on_hover_text(path.display().to_string());
                let kind = if piece.still() { "Congelado" } else if video { "Video" } else { "Audio" };
                ui.label(RichText::new(format!("{kind}  ·  {}", fmt_time(piece.len))).family(mono()).size(9.5).color(MUTED));
            });
        });
        ui.add_space(12.0);
        let len = if piece.still() { format!("congelado, {}", fmt_time(piece.len)) } else { fmt_time(piece.len) };
        datum(ui, "Duración", &len);
        if let Some(probe) = self.loader.probe(path) {
            datum(ui, "Imagen", &format!("{}×{}", probe.width, probe.height));
            datum(ui, "Fotogramas", &format!("{:.0} fps", probe.fps()));
            datum(ui, "Códec", probe.codec());
        }
        ui.add_space(4.0);
        ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), egui::Stroke::new(1.0_f32, LINE));
    }

    fn inspector_tabs(&mut self, ui: &mut egui::Ui) {
        ui.add_space(12.0);
        let labels = ["Clip", "Imagen", "Audio"];
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::hover());
        let width = rect.width() / labels.len() as f32;
        for (i, label) in labels.iter().enumerate() {
            let tab = Rect::from_min_size(Pos2::new(rect.left() + width * i as f32, rect.top()), Vec2::new(width, rect.height()));
            let resp = ui.interact(tab, ui.id().with(("inspector_tab", i)), Sense::click());
            let active = self.inspector_tab == i;
            if resp.hovered() && !active {
                ui.painter().rect_filled(tab.shrink2(Vec2::new(2.0, 4.0)), 6.0, CONTROL);
            }
            ui.painter().text(
                tab.center() - Vec2::new(0.0, 1.0),
                Align2::CENTER_CENTER,
                *label,
                FontId::new(12.0, if active { bold() } else { egui::FontFamily::Proportional }),
                if active { TEXT } else { MUTED },
            );
            if active {
                let underline = Rect::from_min_max(Pos2::new(tab.left() + 10.0, tab.bottom() - 2.0), Pos2::new(tab.right() - 10.0, tab.bottom()));
                ui.painter().rect_filled(underline, 1.0, ACCENT_STRONG);
            }
            if resp.clicked() {
                self.inspector_tab = i;
            }
        }
        ui.painter().hline(rect.x_range(), rect.bottom(), egui::Stroke::new(1.0_f32, LINE));
    }

    fn image_group(&mut self, ui: &mut egui::Ui, frame: Frame, path: &std::path::Path) {
        group(ui, "Imagen");
        ui.horizontal(|ui| {
            let gap = 6.0;
            let w = ((ui.available_width() - 2.0 * gap) / 3.0).max(70.0);
            ui.spacing_mut().item_spacing.x = gap;
            if icon_button(ui, Glyph::Rotate, "Girar", Kind::Secondary, egui::vec2(w, 34.0)).on_hover_text("Un cuarto de vuelta a la derecha").clicked() {
                self.edit_frame(|f| f.turns = (f.turns + 1) % 4);
            }
            if icon_button(ui, Glyph::Flip, "Espejo", Kind::Secondary, egui::vec2(w, 34.0)).on_hover_text("Darla vuelta de izquierda a derecha").clicked() {
                self.edit_frame(|f| f.flip = !f.flip);
            }
            if icon_button(ui, Glyph::Crop, "Recortar", Kind::Secondary, egui::vec2(w, 34.0)).on_hover_text("Elegir qué parte se ve").clicked() {
                self.start_crop();
            }
        });

        let canvas = self.canvas_shape();
        let own = self.loader.probe(path).map(|p| frame.view_size((p.width as f32, p.height as f32)));
        if own.is_some_and(|(w, h)| (w / h - canvas.0 / canvas.1).abs() > 0.01) {
            ui.add_space(8.0);
            let mut sizing = frame.sizing;
            if seg(ui, &mut sizing, &[(Sizing::Whole, "Entera"), (Sizing::Fill, "Llenar"), (Sizing::Stretch, "Estirar")]) {
                self.edit_frame(|f| f.sizing = sizing);
            }
        }
        ui.add_space(12.0);
        group(ui, "Estado de la imagen");
        datum(ui, "Giro", &format!("{}°", frame.turns * 90));
        datum(ui, "Espejo", if frame.flip { "Sí" } else { "No" });
        datum(ui, "Recorte", if frame.crop == [0.0, 0.0, 1.0, 1.0] { "Entera" } else { "Recortada" });
        datum(
            ui,
            "En el lienzo",
            match frame.sizing {
                Sizing::Whole => "Entera",
                Sizing::Fill => "Llenar",
                Sizing::Stretch => "Estirar",
            },
        );
        if frame != Frame::default() {
            ui.add_space(6.0);
            if button(ui, "Volver al original", Kind::Ghost).clicked() {
                self.edit_frame(|f| *f = Frame::default());
            }
        }
        ui.add_space(14.0);
    }

    fn speed_group(&mut self, ui: &mut egui::Ui, speed: f64) {
        group(ui, "Velocidad");
        let mut pick = (speed * 100.0).round() as u32;
        let labels: Vec<(u32, String)> = SPEEDS.iter().map(|&s| ((s * 100.0) as u32, fmt_speed(s).trim_end_matches('×').to_string())).collect();
        let opts: Vec<(u32, &str)> = labels.iter().map(|(v, l)| (*v, l.as_str())).collect();
        if seg(ui, &mut pick, &opts) {
            self.push_undo();
            self.set_speed(pick as f64 / 100.0);
        }
        ui.add_space(8.0);
        let mut value = speed;
        let r = ui
            .scope(|ui| {
                ui.spacing_mut().slider_width = ui.available_width() - 74.0;
                slider_accent(ui);
                ui.add(
                    egui::Slider::new(&mut value, SPEED_MIN..=SPEED_MAX)
                        .logarithmic(true)
                        .custom_formatter(|v, _| fmt_speed(v))
                        .custom_parser(|t| t.trim_end_matches('×').trim().replace(',', ".").parse().ok()),
                )
            })
            .inner;
        if edit_started(ui, &r) {
            self.push_undo();
        }
        if r.changed() {
            self.set_speed(value);
        }
        if speed != 1.0 && self.selected_audio().is_some() {
            ui.label(RichText::new("El sonido sube o baja de tono junto con la velocidad.").size(12.0).color(MUTED));
        }
        ui.add_space(14.0);
    }

    fn sound_group(&mut self, ui: &mut egui::Ui, path: &std::path::Path) {
        group(ui, "Sonido");
        let Some((track, index)) = self.selected_audio() else {
            let why = if self.has_audio(path) {
                "Su audio está en una pista aparte: tocalo ahí."
            } else {
                "Este video se guardó sin sonido."
            };
            ui.label(RichText::new(why).size(13.0).color(MUTED));
            return;
        };
        let piece = &self.tracks[track].clips[index];
        let (mut on, mut volume) = (!piece.muted, (piece.gain * 100.0).round() as u32);
        let mut changed = false;
        let mut start = false;
        ui.horizontal(|ui| {
            let key = shortcuts::short(&self.prefs.keys, Act::MuteClip);
            changed |= toggle(ui, &mut on)
                .on_hover_text(format!("{} ({key})", if on { "Silenciar" } else { "Devolverle el sonido" }))
                .changed();
            ui.label(RichText::new(if on { "Con sonido" } else { "Silenciado" }).size(13.0).color(if on { TEXT } else { MUTED }));
        });
        start |= changed;
        ui.add_enabled_ui(on, |ui| {
            let r = ui
                .scope(|ui| {
                    ui.spacing_mut().slider_width = ui.available_width() - 74.0;
                    slider_accent(ui);
                    ui.add(egui::Slider::new(&mut volume, 0..=200).suffix(" %"))
                })
                .inner;
            changed |= r.changed();
            start |= edit_started(ui, &r);
        });
        if changed {
            if start {
                self.push_undo();
            }
            let piece = &mut self.tracks[track].clips[index];
            piece.muted = !on;
            piece.gain = volume as f32 / 100.0;
        }
    }

    pub(super) fn canvas_shape(&self) -> (f32, f32) {
        let first = self.edit().first_video().and_then(|c| self.loader.probe(&c.path)).map_or((1920, 1080), |p| (p.width, p.height));
        let (w, h) = media::canvas_size(first, self.ratio, 0);
        (w as f32, h as f32)
    }
}
