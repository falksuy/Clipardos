mod lanes;

use std::sync::atomic::Ordering;

use eframe::egui::{self, Align, Align2, FontId, Layout, Pos2, Rangef, Rect, RichText, Sense, Stroke, Vec2};

use crate::ui_kit::theme::*;
use crate::ui_kit::window::open_folder;
use super::media::Curve;
use super::shortcuts::{self, Act};
use super::timeline::{TrackKind, MAX_TRACKS};
use super::{EditorApp, HelpTab};

pub(crate) use lanes::{Drag, LaneMap, Menu};

const PAD: f32 = 16.0;

const GUTTER: f32 = 146.0;

const RULER_H: f32 = 38.0;

const LANE_GAP: f32 = 4.0;

const LANE_MIN: f32 = 32.0;

const SCROLLBAR_H: f32 = 12.0;

const GRIP: f32 = 8.0;

const GRIP_OUT: f32 = 7.0;

const FADE_GRIP: f32 = 12.0;

pub(crate) const SNAP: f32 = 8.0;

const EDGE: f32 = 48.0;
const AUTO_SCROLL: f32 = 900.0;

const ZOOM_MAX: f32 = 40.0;

const MARKER_W: f32 = 6.0;

pub(super) const SEEK_EVERY: std::time::Duration = std::time::Duration::from_millis(40);

pub(super) const SPEEDS: [f64; 5] = [0.5, 1.0, 1.5, 2.0, 3.0];

pub(super) fn fmt_speed(speed: f64) -> String {
    let plain = format!("{speed:.2}");
    format!("{}×", plain.trim_end_matches('0').trim_end_matches('.'))
}

pub(super) fn fmt_len(t: i64) -> String {
    if t < 600_000_000 {
        format!("{:.1} s", t as f64 / 1e7)
    } else {
        fmt_clock(((t + 5_000_000) / 10_000_000) as u64)
    }
}

fn fmt_ruler(s: f32) -> String {
    let tenths = (s * 10.0).round() as u64;
    if tenths.is_multiple_of(10) {
        fmt_clock(tenths / 10)
    } else {
        format!("{}.{}", fmt_clock(tenths / 10), tenths % 10)
    }
}

pub(super) fn lane_heights(h: f32, split: f32, videos: usize, audios: usize) -> (f32, f32) {
    let room = (h - RULER_H - (videos + audios) as f32 * LANE_GAP).max(0.0);
    let (video_count, audio_count) = (videos.max(1) as f32, audios as f32);
    if audios == 0 {
        return (room / video_count, 0.0);
    }
    let least = LANE_MIN.min(room / (video_count + audio_count));
    let for_video = (room * split).clamp(least * video_count, room - least * audio_count);
    (for_video / video_count, (room - for_video) / audio_count)
}

pub(super) fn band_rows(app: &EditorApp, top: f32, h: f32) -> Vec<(usize, Rangef)> {
    let (video_h, audio_h) = lane_heights(h, app.prefs.lane_split, app.count(TrackKind::Video), app.count(TrackKind::Audio));
    let mut y = top + RULER_H;
    app.display_order()
        .into_iter()
        .map(|ti| {
            let row_h = if app.tracks[ti].kind == TrackKind::Video { video_h } else { audio_h };
            y += LANE_GAP + row_h;
            (ti, Rangef::new(y - row_h, y))
        })
        .collect()
}

impl EditorApp {

    pub(super) fn zoom_by(&mut self, factor: f32) {
        let zoom = self.zoom_to.map_or(self.zoom, |(z, _)| z);
        self.zoom_to = Some((zoom * factor, None));
    }

    pub(super) fn top_bar(&mut self, ui: &mut egui::Ui, hosted: bool) {

        if self.overlay_open() {
            ui.disable();
        }

        let visible = self.job.is_none() && self.message.is_some();
        let fade = ui.ctx().animate_bool_with_time_and_easing(egui::Id::new("message"), visible, if visible { T_FADE } else { 0.0 }, ease_out);
        ui.horizontal_centered(|ui| {
            if hosted {
                if icon_only_button(ui, Glyph::Back, Kind::Ghost, "Volver a los ajustes").clicked() {
                    self.back = true;
                }
                ui.add_space(4.0);
            }

            app_icon(ui, 30.0);
            ui.add_space(10.0);
            ui.label(RichText::new("Clipardos").family(bold()).size(17.0).color(TEXT));
            ui.add_space(8.0);
            ui.label(RichText::new("Editor").size(12.5).color(MUTED));
            ui.add_space(14.0);

            let clips = self.tracks.iter().filter(|t| t.kind == TrackKind::Video).map(|t| t.clips.len()).sum::<usize>();
            let summary = match clips {
                0 => "sin clips".to_string(),
                1 => format!("1 clip · {}", fmt_time(self.total())),
                n => format!("{n} clips · {}", fmt_time(self.total())),
            };
            ui.label(RichText::new(summary).size(12.0).color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let tip = format!("Atajos y ayuda ({})", shortcuts::short(&self.prefs.keys, Act::Shortcuts));
                if gear_button(ui).on_hover_text(tip).clicked() {
                    self.open_help(HelpTab::Keys);
                }
                ui.add_space(6.0);
                match &self.job {
                    Some(job) => {
                        let progress = job.progress.get();
                        if button(ui, "Cancelar", Kind::Secondary).clicked() {
                            job.progress.cancel.store(true, Ordering::Relaxed);
                        }
                        ui.add(
                            egui::ProgressBar::new(progress)
                                .desired_width(240.0)
                                .desired_height(32.0)
                                .rounding(6.0)
                                .text(RichText::new(format!("Exportando… {:.0}%", progress * 100.0)).color(BLACK)),
                        );
                    }
                    None => {
                        let ready = !self.is_empty();
                        let export = ui.add_enabled_ui(ready, |ui| icon_button(ui, Glyph::Export, "Exportar", Kind::Primary, egui::vec2(164.0, 36.0))).inner;
                        if export.clicked() {
                            self.export();
                        }
                        if !ready {
                            export.on_disabled_hover_text("Agregá al menos un clip a la línea de tiempo");
                        }
                        if let Some((ok, text, file)) = self.message.clone() {
                            ui.add_space(8.0);
                            ui.scope(|ui| {
                                ui.multiply_opacity(fade);
                                self.message_buttons(ui, file);
                                ui.add(egui::Label::new(RichText::new(text).color(if ok { TEXT } else { DANGER })).truncate());
                            });
                        }
                    }
                }
            });
        });

        let bar = ui.max_rect();
        ui.painter().hline(bar.x_range(), bar.bottom() + 9.0, Stroke::new(1.0_f32, LINE));
        ui.painter().hline((bar.left() + 18.0)..=(bar.left() + 118.0), bar.bottom() + 9.0, Stroke::new(2.0_f32, ACCENT));
    }

    fn message_buttons(&mut self, ui: &mut egui::Ui, file: Option<std::path::PathBuf>) {
        let Some(file) = file else { return };
        if icon_button(ui, Glyph::Folder, "Abrir carpeta", Kind::Secondary, Vec2::ZERO).clicked() {
            if let Some(dir) = file.parent() {
                open_folder(dir);
            }
        }
        if button(ui, "Ver video", Kind::Secondary).clicked() {
            let _ = std::process::Command::new("explorer").arg(&file).spawn();
        }
    }

    pub(super) fn timeline_panel(&mut self, ui: &mut egui::Ui) {
        if self.overlay_open() {
            ui.disable();
        }

        ui.set_min_height(ui.available_height());
        let top = ui.cursor().min.y;
        ui.painter().hline(ui.max_rect().x_range(), top, Stroke::new(1.0_f32, LINE));
        self.toolbar(ui);
        ui.add_space(8.0);
        let tracks_h = (ui.available_height() - SCROLLBAR_H).max(RULER_H + 2.0 * LANE_GAP);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (gutter, _) = ui.allocate_exact_size(egui::vec2(GUTTER, tracks_h), Sense::hover());

            let lane_top = self.tracks_view(ui, tracks_h);
            let mut headers = ui.new_child(egui::UiBuilder::new().max_rect(gutter));
            self.track_headers(&mut headers, gutter, lane_top);
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let has_selection = self.selection().is_some();
        let empty = self.is_empty();
        let keys = self.prefs.keys.clone();
        let at = |act: Act| shortcuts::short(&keys, act);
        let sep = |ui: &mut egui::Ui| {
            ui.add_space(5.0);
            let (line, _) = ui.allocate_exact_size(egui::vec2(1.0, 18.0), Sense::hover());
            ui.painter().rect_filled(line, 0.5, LINE);
            ui.add_space(5.0);
        };
        ui.horizontal(|ui| {
            ui.set_height(42.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            let roomy = ui.available_width() > 1120.0;
            if roomy {
                let (mark, _) = ui.allocate_exact_size(egui::vec2(3.0, 18.0), Sense::hover());
                ui.painter().rect_filled(mark, 1.5, ACCENT);
                ui.add_space(6.0);
                ui.label(RichText::new("Línea de tiempo").family(bold()).size(13.0).color(TEXT));
                ui.add_space(3.0);
                sep(ui);
            }
            ui.add_enabled_ui(!self.undo.is_empty(), |ui| {
                if icon_only_button(ui, Glyph::Undo, Kind::Ghost, &format!("Deshacer ({})", at(Act::Undo))).clicked() {
                    self.undo();
                }
            });
            ui.add_enabled_ui(!self.redo.is_empty(), |ui| {
                if icon_only_button(ui, Glyph::Redo, Kind::Ghost, &format!("Rehacer ({})", at(Act::Redo))).clicked() {
                    self.redo();
                }
            });
            sep(ui);
            ui.add_enabled_ui(!empty, |ui| {
                let tip = format!("Cortar en el cursor ({})", at(Act::Split));
                let split = if roomy {
                    icon_button(ui, Glyph::Scissors, "Dividir", Kind::Secondary, Vec2::ZERO)
                } else {
                    icon_only_button(ui, Glyph::Scissors, Kind::Secondary, "Dividir")
                };
                if split.on_hover_text(tip).clicked() {
                    self.split();
                }
            });
            ui.add_enabled_ui(has_selection, |ui| {
                let tip = format!("Eliminar el clip elegido ({})", at(Act::Delete));
                let del = if roomy {
                    icon_button(ui, Glyph::Trash, "Eliminar", Kind::Secondary, Vec2::ZERO)
                } else {
                    icon_only_button(ui, Glyph::Trash, Kind::Secondary, "Eliminar")
                };
                if del.on_hover_text(tip).clicked() {
                    self.delete_selected();
                }
            });
            sep(ui);
            ui.add_enabled_ui(self.can_link(), |ui| {
                let tip = format!("{} ({})", self.link_label(), at(Act::Link));
                if icon_only_button(ui, Glyph::Detach, Kind::Ghost, &tip).clicked() {
                    self.toggle_link();
                }
            });
            ui.add_enabled_ui(!empty, |ui| {
                let freeze = format!("Congelar el cuadro del cursor 3 segundos ({})", at(Act::Freeze));
                if icon_only_button(ui, Glyph::Freeze, Kind::Ghost, &freeze).clicked() {
                    self.freeze();
                }
                let marker = format!("Poner o sacar un marcador en el cursor ({})", at(Act::Marker));
                if icon_only_button(ui, Glyph::Marker, Kind::Ghost, &marker).clicked() {
                    self.toggle_marker();
                }
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let magnet = self.prefs.magnet;
                let tip = if magnet {
                    format!("Imán prendido: los clips se pegan solos ({})", at(Act::Magnet))
                } else {
                    format!("Imán apagado: los clips quedan donde los soltás y, si se superponen, se funden ({})", at(Act::Magnet))
                };
                if icon_only_button(ui, Glyph::Magnet, if magnet { Kind::Selected } else { Kind::Ghost }, &tip).clicked() {
                    self.run_action(Act::Magnet);
                }
                sep(ui);
                if button(ui, "Ajustar", Kind::Ghost).on_hover_text("Ver toda la línea de tiempo").clicked() {
                    self.run_action(Act::ZoomFit);
                }
                if icon_only_button(ui, Glyph::Plus, Kind::Ghost, &format!("Acercar ({})", at(Act::ZoomIn))).clicked() {
                    self.run_action(Act::ZoomIn);
                }
                let mut zoom = self.zoom;
                let moved = ui
                    .scope(|ui| {
                        ui.spacing_mut().slider_width = 86.0;
                        slider_accent(ui);
                        ui.add(egui::Slider::new(&mut zoom, 1.0..=ZOOM_MAX).logarithmic(true).show_value(false)).changed()
                    })
                    .inner;
                if moved {
                    self.zoom_to = Some((zoom, None));
                }
                if icon_only_button(ui, Glyph::Minus, Kind::Ghost, &format!("Alejar ({})", at(Act::ZoomOut))).clicked() {
                    self.run_action(Act::ZoomOut);
                }
                ui.label(RichText::new("Zoom").size(12.0).color(MUTED));
                ui.add_space(4.0);
            });
        });
        let bar = ui.max_rect();
        ui.painter().hline(bar.x_range(), bar.top() + 42.0, Stroke::new(1.0_f32, LINE));
    }

    fn track_headers(&mut self, ui: &mut egui::Ui, gutter: Rect, lane_top: f32) {
        let size = egui::vec2(GUTTER - 26.0, 26.0);

        let add_button = ui
            .scope_builder(egui::UiBuilder::new().max_rect(Rect::from_min_size(gutter.min + egui::vec2(8.0, 2.0), size)), |ui| {
                icon_button(ui, Glyph::Plus, "Pista", Kind::Ghost, size)
            })
            .inner;
        let popup = ui.id().with("add_track");
        if add_button.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup));
        }
        let mut add = None;
        egui::popup_below_widget(ui, popup, &add_button, egui::PopupCloseBehavior::CloseOnClick, |ui| {
            menu_style(ui);
            ui.set_min_width(150.0);
            for (kind, label) in [(TrackKind::Video, "Video"), (TrackKind::Audio, "Audio")] {
                let full = self.count(kind) >= MAX_TRACKS;
                let option = ui.add_enabled(!full, egui::Button::new(label));
                if option.clicked() {
                    add = Some(kind);
                }
                option.on_disabled_hover_text(format!("Hasta {MAX_TRACKS} pistas de cada tipo"));
            }
        });

        let mut touched = None;
        let only_video = self.count(TrackKind::Video) == 1;
        for (ti, yr) in band_rows(self, lane_top, gutter.height()) {
            let track = &self.tracks[ti];
            let row = Rect::from_x_y_ranges(gutter.x_range(), yr);
            let removable = track.kind == TrackKind::Audio || !only_video;
            let resp = ui.interact(row, ui.id().with(("track", track.id)), Sense::click());
            if ui.is_rect_visible(row) {
                let painter = ui.painter();
                let body = row.shrink2(egui::vec2(6.0, 2.0));
                let video = track.kind == TrackKind::Video;
                let tone = if video { ACCENT } else { AUDIO };
                let selected_track = track.clips.iter().any(|c| Some(c.id) == self.selected);
                let fill = if resp.hovered() {
                    CONTROL
                } else if selected_track {
                    ACCENT_DIM
                } else {
                    CARD_HIGH
                };
                painter.rect_filled(body, 8.0, fill);
                painter.rect_stroke(body, 8.0, Stroke::new(1.0_f32, if selected_track { ACCENT_SOFT } else { LINE }));

                let rail = Rect::from_min_size(body.min + egui::vec2(0.0, 12.0), egui::vec2(3.0, (body.height() - 24.0).max(6.0)));
                painter.rect_filled(rail, 1.5, tone);
                let chip = Rect::from_min_size(body.min + egui::vec2(11.0, 5.0), Vec2::splat(20.0));
                painter.rect_filled(chip, 6.0, if video { ACCENT_DIM } else { AUDIO_DIM });
                if video {
                    for shape in glyph(Glyph::Film, chip.center(), 12.0, tone) {
                        painter.add(shape);
                    }
                }
                let number = self.tracks[..=ti].iter().filter(|t| t.kind == track.kind).count();
                let tag = format!("{}{number}", if video { "V" } else { "A" });

                let tag_rect = Rect::from_min_size(Pos2::new(body.right() - 34.0, body.top() + 5.0), egui::vec2(24.0, 18.0));
                let name_room = (tag_rect.left() - (chip.right() + 8.0) - 4.0).max(20.0);
                let name = one_line(painter, self.track_name(ti), FontId::new(12.5, bold()), name_room);
                painter.galley(Pos2::new(chip.right() + 8.0, body.top() + 5.0), name, TEXT);
                painter.rect_filled(tag_rect, 5.0, CONTROL);
                painter.text(tag_rect.center(), Align2::CENTER_CENTER, tag, FontId::new(9.0, mono()), MUTED);
                if !video {

                    for shape in glyph(Glyph::Wave, chip.center(), 13.0, tone) {
                        painter.add(shape);
                    }
                }

                let (icon, showing, tip, state) = match track.kind {
                    TrackKind::Video => (Glyph::Eye, !track.hidden, if track.hidden { "Ver la pista" } else { "Esconder la pista" }, if track.hidden { "Oculta" } else { "Visible" }),
                    TrackKind::Audio => {
                        (Glyph::Speaker, !track.muted, if track.muted { "Activar el sonido de la pista" } else { "Silenciar la pista" }, if track.muted { "Silencio" } else { "Sonido" })
                    }
                };
                let controls_y = body.bottom() - 14.0;
                let controls_fit = body.height() >= 50.0;
                if controls_fit {
                    let toggle_at = Rect::from_center_size(Pos2::new(body.left() + 22.0, controls_y), Vec2::splat(22.0));
                    let toggle = ui
                        .scope_builder(egui::UiBuilder::new().max_rect(toggle_at), |ui| icon_toggle(ui, icon, showing, tip))
                        .inner;
                    if toggle.clicked() {
                        touched = Some((ti, false));
                    }
                    ui.painter().text(
                        Pos2::new(toggle_at.right() + 6.0, toggle_at.center().y),
                        Align2::LEFT_CENTER,
                        state,
                        FontId::new(10.0, bold()),
                        if showing { MUTED } else { ACCENT_TEXT },
                    );
                    let count = track.clips.len();
                    ui.painter().text(
                        Pos2::new(body.right() - 10.0, toggle_at.center().y),
                        Align2::RIGHT_CENTER,
                        format!("{count} clip{}", if count == 1 { "" } else { "s" }),
                        FontId::new(9.0, mono()),
                        MUTED,
                    );
                }
            }
            resp.context_menu(|ui| {
                menu_style(ui);
                let remove = ui.add_enabled(removable, egui::Button::new("Sacar la pista")).on_disabled_hover_text("Siempre queda al menos una pista de video");
                if remove.clicked() {
                    touched = Some((ti, true));
                    ui.close_menu();
                }
            });
        }
        match touched {
            Some((ti, false)) => self.toggle_track(ti),
            Some((ti, true)) => self.remove_track(ti),
            None => {}
        }
        if let Some(kind) = add {
            self.add_track(kind);
        }
    }

    pub(super) fn clip_menu(&mut self, ui: &mut egui::Ui, fades: &[(u64, bool)]) {
        menu_style(ui);

        ui.set_width(238.0);
        let Some((ti, i)) = self.selection() else { return };
        let piece = self.tracks[ti].clips[i].clone();
        let at_playhead = self.group(piece.id).iter().any(|&(tj, j)| self.tracks[tj].clips[j].covers(self.pos()));
        let keys = self.prefs.keys.clone();
        let mut run = None;
        let mut entry = |ui: &mut egui::Ui, act: Act, label: &str, enabled: bool, why: &str| {
            let item = ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(shortcuts::short(&keys, act))).on_disabled_hover_text(why);
            if item.clicked() {
                run = Some(act);
                ui.close_menu();
            }
        };

        if !fades.is_empty() {
            let current = self.find(fades[0].0).map(|(ti, i)| {
                let curves = self.tracks[ti].clips[i].curves;
                if fades[0].1 {
                    curves.1
                } else {
                    curves.0
                }
            });
            ui.menu_button("Curva del fundido", |ui| {
                ui.set_width(184.0);
                for (curve, label, tip) in [
                    (Curve::Even, "Pareja", "Al cruzarse dos sonidos el volumen no baja"),
                    (Curve::Linear, "Lineal", "En línea recta"),
                    (Curve::Smooth, "Suave", "Arranca y termina despacio"),
                ] {
                    if ui.add(egui::Button::new(label).selected(current == Some(curve))).on_hover_text(tip).clicked() {
                        self.set_curve(fades, curve);
                        ui.close_menu();
                    }
                }
            });
            ui.separator();
        }

        let away = "Pasá el mouse por un clip";
        entry(ui, Act::Split, "Dividir", at_playhead, away);
        entry(ui, Act::Duplicate, "Duplicar", true, "");
        entry(ui, Act::Copy, "Copiar", true, "");
        entry(ui, Act::Paste, "Pegar", !self.clipboard.is_empty(), "Primero copiá un clip");
        let video = self.selected_video().is_some();
        if video && !piece.still() {
            entry(ui, Act::Freeze, "Congelar cuadro", at_playhead, away);
        }
        if !piece.still() {
            ui.menu_button("Velocidad", |ui| {
                ui.set_width(150.0);
                for speed in SPEEDS {
                    if ui.add(egui::Button::new(fmt_speed(speed)).selected(piece.speed == speed)).clicked() {
                        self.push_undo();
                        self.set_speed(speed);
                        ui.close_menu();
                    }
                }
            });
        }
        if video {
            ui.menu_button("Imagen", |ui| {
                ui.set_width(196.0);
                if ui.button("Girar 90° a la derecha").clicked() {
                    self.edit_frame(|f| f.turns = (f.turns + 1) % 4);
                    ui.close_menu();
                }
                if ui.button("Espejo").clicked() {
                    self.edit_frame(|f| f.flip = !f.flip);
                    ui.close_menu();
                }
                if ui.button("Recortar…").clicked() {
                    self.start_crop();
                    ui.close_menu();
                }
            });
        }
        if let Some((ta, ia)) = self.selected_audio().filter(|_| !piece.still()) {
            let muted = self.tracks[ta].clips[ia].muted;
            entry(ui, Act::MuteClip, if muted { "Activar el sonido" } else { "Silenciar" }, true, "");
        }
        if self.can_link() {
            entry(ui, Act::Link, self.link_label(), true, "");
        }
        ui.separator();
        entry(ui, Act::Delete, "Eliminar", true, "");

        if let Some(act) = run {
            self.run_action(act);
        }
    }
}
