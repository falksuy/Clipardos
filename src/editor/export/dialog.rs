use std::path::PathBuf;

use eframe::egui::{self, Align, FontId, Layout, RichText};

use crate::ui_kit::theme::*;

use super::super::media;
use super::super::EditorApp;
use super::{ExportDialog, Quality};

const FOOT_H: f32 = 38.0;

const LABEL_W: f32 = 170.0;

const REPLACE_HINT: &str = "El original se reemplaza recién cuando la exportación termina bien: si algo falla, queda como estaba.";

enum Outcome {

    Keep,

    Cancel,
    Export,
}

impl EditorApp {
    pub(crate) fn export_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.export_dlg.take() else { return };

        let edit = self.edit();
        let source = edit.first_video().and_then(|clip| self.loader.probe(&clip.path));
        let (short_side, source_fps) = source.as_ref().map_or((1080, 60), |probe| {
            let (width, height) = media::canvas_size((probe.width, probe.height), edit.ratio, 0);
            (width.min(height), probe.fps().round() as u32)
        });
        let plan = match source.as_ref() {
            Some(source) => self.export_plan(&edit, source, &dialog),
            None => None,
        };
        let replace_with = self.replace_target();
        let can_replace = replace_with.is_some();
        if !can_replace {
            dialog.replace = false;
        }
        let tallest = (ctx.screen_rect().height() - 240.0).max(200.0);
        let mut outcome = Outcome::Keep;
        let dismissed = modal(ctx, "export", "Exportar", "¿Cómo querés guardarlo?", 720.0, |ui| {
            modal_body(ui, |ui| {

                egui::ScrollArea::vertical().max_height(tallest).auto_shrink([false, true]).show(ui, |ui| {
                    file_rows(ui, &mut dialog, replace_with.clone(), can_replace);
                    ui.add_space(10.0);
                    caption(ui, "Formato");
                    resolution_row(ui, &mut dialog, short_side);
                    fps_row(ui, &mut dialog, source_fps);
                    row(ui, "Calidad", LABEL_W, |ui| {
                        seg(ui, &mut dialog.quality, &Quality::ALL);
                    });
                    if dialog.quality == Quality::MaxSize {
                        row(ui, "No pasar de", LABEL_W, |ui| {
                            seg(ui, &mut dialog.size_mb, &[(10, "10 MB"), (25, "25 MB"), (50, "50 MB"), (100, "100 MB")]);
                        });
                    }
                    ui.add_space(10.0);
                    summary(ui, plan.as_ref());
                });
            });
            modal_footer(ui, |ui| {
                let reset = button_sized(ui, "Restablecer", Kind::Secondary, egui::vec2(0.0, FOOT_H)).on_hover_text("Volver a Original / Recomendada");
                if reset.clicked() {
                    dialog.height = 0;
                    dialog.fps = 0;
                    dialog.quality = Quality::Recommended;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let named = dialog.replace || !dialog.name.trim().is_empty();
                    let ready = plan.is_some() && named;
                    let text = if dialog.replace { "Reemplazar" } else { "Exportar" };
                    let go = ui.add_enabled_ui(ready, |ui| icon_button(ui, Glyph::Export, text, Kind::Primary, egui::vec2(140.0, FOOT_H))).inner;
                    if go.clicked() {
                        outcome = Outcome::Export;
                    }
                    if button_sized(ui, "Cancelar", Kind::Secondary, egui::vec2(120.0, FOOT_H)).clicked() {
                        outcome = Outcome::Cancel;
                    }
                });
            });
        });

        if dismissed || matches!(outcome, Outcome::Cancel) {
            return;
        }

        let confirmed = ctx.input(|i| i.key_pressed(egui::Key::Enter));
        let want_export = matches!(outcome, Outcome::Export) || (confirmed && (dialog.replace || !dialog.name.trim().is_empty()));
        if let (true, Some(plan)) = (want_export, plan) {
            self.remember_export(&dialog);
            self.start_export(&dialog, &plan);
            return;
        }
        self.export_dlg = Some(dialog);
    }
}

fn file_rows(ui: &mut egui::Ui, dialog: &mut ExportDialog, original: Option<PathBuf>, can_replace: bool) {
    caption(ui, "Archivo");
    if can_replace {

        row(ui, "Guardar", LABEL_W, |ui| {
            let mut choice = u32::from(dialog.replace);
            if seg(ui, &mut choice, &[(0u32, "Archivo nuevo"), (1, "Reemplazar el original")]) {
                dialog.replace = choice == 1;
            }
        });
    }
    if dialog.replace {
        let Some(original) = original else { return };
        let name = original.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let dir = original.parent().map_or_else(String::new, |p| p.display().to_string());
        row(ui, "Reemplaza", LABEL_W, |ui| {
            ui.add(egui::Label::new(RichText::new(name).color(TEXT)).truncate());
        });
        row(ui, "Carpeta", LABEL_W, |ui| {
            ui.add(egui::Label::new(RichText::new(dir).color(MUTED)).truncate());
        });
        hint(ui, LABEL_W, REPLACE_HINT);
        return;
    }
    row(ui, "Nombre", LABEL_W, |ui| {
        ui.add(
            egui::TextEdit::singleline(&mut dialog.name)
                .desired_width(ui.available_width() - 50.0)
                .margin(egui::vec2(10.0, 7.0))
                .font(FontId::proportional(14.0)),
        );
        ui.label(RichText::new(".mp4").color(MUTED));
    });
    row(ui, "Guardar en", LABEL_W, |ui| {

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if button(ui, "Cambiar", Kind::Secondary).clicked() {
                if let Some(picked) = rfd::FileDialog::new().set_title("Carpeta de destino").set_directory(&dialog.dir).pick_folder() {
                    dialog.dir = picked;
                }
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(dialog.dir.display().to_string()).color(MUTED)).truncate());
            });
        });
    });

    if can_replace {
        hint_gap(ui, LABEL_W, REPLACE_HINT);
    }
}

fn ladder(original: u32, original_label: String, steps: &[u32], label: impl Fn(u32) -> String) -> Vec<(u32, String)> {
    let mut options = vec![(0, original_label)];
    for &step in steps {
        if step < original {
            options.push((step, label(step)));
        }
    }
    options
}

fn resolution_row(ui: &mut egui::Ui, dialog: &mut ExportDialog, short_side: u32) {
    let options = ladder(short_side, format!("Original · {short_side}p"), &[1440, 1080, 720], |h| format!("{h}p"));
    row(ui, "Resolución", LABEL_W, |ui| {
        let cells: Vec<(u32, &str)> = options.iter().map(|(value, text)| (*value, text.as_str())).collect();
        seg(ui, &mut dialog.height, &cells);
    });
}

fn fps_row(ui: &mut egui::Ui, dialog: &mut ExportDialog, source_fps: u32) {
    let options = ladder(source_fps, format!("Original · {source_fps}"), &[60, 30], |f| f.to_string());
    row(ui, "Cuadros por segundo", LABEL_W, |ui| {
        let cells: Vec<(u32, &str)> = options.iter().map(|(value, text)| (*value, text.as_str())).collect();
        seg(ui, &mut dialog.fps, &cells);
    });
}

fn summary(ui: &mut egui::Ui, plan: Option<&super::ExportPlan>) {
    note_box(ui, |ui| {
        let Some(plan) = plan else {
            ui.label(RichText::new("No hay video para exportar: mostrá una pista de video o agregá un clip.").color(DANGER));
            return;
        };
        let format = match plan.copy {
            Some(true) => format!("{}×{} · {:.0} fps · igual al original", plan.width, plan.height, plan.fps),
            _ => format!("{}×{} · {:.0} fps · {:.1} Mbps · MP4 H.264", plan.width, plan.height, plan.fps, plan.bitrate as f64 / 1e6),
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(format).family(bold()).color(TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("~{}", fmt_bytes(plan.bytes))).family(bold()).size(16.0).color(TEXT));
            });
        });
        let how = match plan.copy {
            Some(true) => "Se copia sin recodificar: es instantáneo y no pierde calidad.".to_owned(),
            None => "Si los cortes caen en fotogramas clave se copia al instante; si no, se renderiza con la GPU.".to_owned(),
            Some(false) => {
                let why = if plan.original { " para cortar justo donde marcaste" } else { "" };
                let wait = fmt_secs((plan.seconds / 3.0).ceil().max(1.0) as u32);
                format!("Se renderiza con la GPU{why}: tarda unos {wait}.")
            }
        };
        ui.label(RichText::new(format!("Duración {} · {how}", fmt_time((plan.seconds * 1e7) as i64))).size(12.5).color(MUTED));
        if plan.low_quality {
            ui.label(
                RichText::new("Con ese tamaño la imagen se va a ver con poca calidad. Probá bajar la resolución o los cuadros por segundo.")
                    .size(12.5)
                    .color(DANGER),
            );
        }
    });
}
