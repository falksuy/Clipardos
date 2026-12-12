use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eframe::egui::{self, Align, Align2, Color32, CursorIcon, FontId, Layout, Pos2, Rect, RichText, Sense, Shape, Stroke, Vec2};

use super::library::{self, Asset, Folder};
use super::shortcuts::{self, Act};
use super::EditorApp;
use crate::ui_kit::theme::*;
use crate::ui_kit::window::open_folder;

const RAIL_W: f32 = 44.0;

const CONTENT_PAD: f32 = 14.0;

const CAPTION: f32 = 42.0;

const COL_GAP: f32 = 10.0;
const ROW_GAP: f32 = 4.0;

const PLUS_R: f32 = 13.0;

const EDGE: f32 = 40.0;
const AUTO_SCROLL: f32 = 700.0;

#[derive(Default)]
pub(super) struct Browser {

    pub(super) dir: Option<PathBuf>,

    pub(super) folders: Vec<Folder>,

    pub(super) sel: HashSet<PathBuf>,

    anchor: Option<usize>,

    marquee: Option<(Pos2, HashSet<PathBuf>)>,
    scroll: f32,
    set_scroll: Option<f32>,

    pub(super) filter: String,

    pub(super) focus: bool,
    dialog: Option<Dialog>,
}

enum Dialog {

    Delete(Vec<PathBuf>),

    DeleteFolder(PathBuf),

    Name { name: String, moving: Vec<PathBuf>, renaming: Option<PathBuf>, error: Option<String> },
}

pub(super) struct FileJob {
    done: std::sync::mpsc::Receiver<FileDone>,
}

struct FileDone {

    moved: Vec<(PathBuf, PathBuf)>,

    message: Option<String>,

    reopen: Option<(PathBuf, Option<PathBuf>)>,
}

enum FileWork {
    Delete(Vec<PathBuf>),
    DeleteFolder(PathBuf),
    Move(Vec<PathBuf>, PathBuf),
    Rename(PathBuf, PathBuf),
}

impl FileJob {

    fn start(ctx: &egui::Context, work: FileWork) -> (Self, String) {
        let (sender, done) = std::sync::mpsc::channel();
        let label = work.label();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("clipardos-archivos".into())
            .spawn(move || {

                let _mf = crate::mf::Mf::init();
                let _ = sender.send(work.run());
                ctx.request_repaint();
            })
            .ok();
        (Self { done }, format!("{label}…"))
    }
}

impl FileWork {
    fn label(&self) -> &'static str {
        match self {
            FileWork::Delete(_) => "Eliminando",
            FileWork::DeleteFolder(_) => "Eliminando la carpeta",
            FileWork::Move(..) => "Moviendo",
            FileWork::Rename(..) => "Cambiando el nombre",
        }
    }

    fn run(self) -> FileDone {
        let mut done = FileDone { moved: Vec::new(), message: None, reopen: None };
        match self {
            FileWork::Delete(paths) => {
                let mut failed = Vec::new();
                for path in paths {
                    match library::recycle(&path) {
                        Ok(()) => done.moved.push((path, PathBuf::new())),
                        Err(error) => {
                            crate::log::log(&format!("biblioteca: no se pudo eliminar {}: {error}", path.display()));
                            failed.push(library::pretty_name(&path));
                        }
                    }
                }
                if !failed.is_empty() {
                    done.message = Some(format!("No se pudo eliminar: {}", failed.join(", ")));
                }
            }
            FileWork::DeleteFolder(dir) => {
                let inside: Vec<PathBuf> =
                    library::scan(&dir, None, &[], library::SortMode::Date).1.into_iter().map(|asset| asset.path).collect();
                match library::recycle(&dir) {
                    Ok(()) => {
                        done.moved.extend(inside.into_iter().map(|path| (path, PathBuf::new())));
                        done.reopen = Some((dir, None));
                    }
                    Err(error) => {
                        crate::log::log(&format!("biblioteca: no se pudo eliminar {}: {error}", dir.display()));
                        done.message = Some("No se pudo eliminar la carpeta: algo de adentro está abierto en otro programa.".into());
                    }
                }
            }
            FileWork::Move(paths, dir) => {
                let mut failed = Vec::new();
                for path in paths {
                    match library::move_into(&path, &dir) {
                        Ok(to) => done.moved.push((path, to)),
                        Err(error) => {
                            crate::log::log(&format!("biblioteca: no se pudo mover {}: {error}", path.display()));
                            failed.push(library::pretty_name(&path));
                        }
                    }
                }
                if !failed.is_empty() {
                    done.message = Some(format!("No se pudo mover: {}", failed.join(", ")));
                }
            }
            FileWork::Rename(from, to) => match library::rename_folder(&from, &to) {
                Ok(renamed) => {
                    done.moved = renamed;
                    done.reopen = Some((from, Some(to)));
                }
                Err(error) => {
                    crate::log::log(&format!("biblioteca: no se pudo cambiar el nombre de {}: {error}", from.display()));
                    done.message = Some("No se pudo cambiar el nombre: algo de adentro está abierto en otro programa.".into());
                }
            },
        }
        done
    }
}

enum Action {
    AddToTimeline(Vec<PathBuf>),
    OpenFolder(Option<PathBuf>),
    ShowInExplorer(PathBuf),

    Move(Vec<PathBuf>, Option<PathBuf>),
    Ask(Dialog),
}

impl Browser {

    fn needle(&self) -> String {
        self.filter.trim().to_lowercase()
    }
}

fn matches(name: &str, needle: &str) -> bool {
    needle.is_empty() || name.to_lowercase().contains(needle)
}

fn counted(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", fmt_count(n))
    }
}

fn draw_asset(ui: &mut egui::Ui, rect: Rect, asset: &Asset, info: Option<&library::Info>, selected: bool, in_timeline: bool) -> (egui::Response, bool) {
    let click = ui.interact(rect, ui.id().with(("video", &asset.path)), Sense::click_and_drag());
    let thumb = Rect::from_min_size(rect.min, egui::vec2(rect.width(), rect.height() - CAPTION));
    let corners = 9.0;

    ui.painter().rect_filled(thumb, corners, CARD_HIGH);
    match info.and_then(|i| i.cover.as_ref()) {
        Some(texture) => {
            egui::Image::new((texture.id(), thumb.size())).rounding(corners).paint_at(ui, thumb);
        }
        None => {
            let what = if info.and_then(|i| i.error.as_ref()).is_some() { "No se pudo abrir" } else { "Cargando…" };
            ui.painter().text(thumb.center(), Align2::CENTER_CENTER, what, FontId::proportional(12.0), MUTED);
        }
    }
    let painter = ui.painter();
    let mut shapes = Vec::new();

    if let Some(probe) = info.and_then(|i| i.probe.as_ref()) {
        let galley = painter.layout_no_wrap(super::panels::fmt_len(probe.duration), FontId::new(9.5, mono()), WHITE);
        let corner = Rect::from_min_size(thumb.right_bottom() - galley.size() - egui::vec2(14.0, 10.0), galley.size() + egui::vec2(8.0, 5.0));
        shapes.push(Shape::rect_filled(corner, 4.0, Color32::from_black_alpha(190)));
        shapes.push(Shape::galley(corner.min + egui::vec2(4.0, 2.5), galley, WHITE));
    }

    if in_timeline {
        let center = thumb.min + egui::vec2(15.0, 15.0);
        shapes.push(Shape::circle_filled(center, 9.0, ACCENT));
        let tick = vec![center + egui::vec2(-4.0, 0.0), center + egui::vec2(-1.0, 3.5), center + egui::vec2(4.5, -3.5)];
        shapes.push(Shape::line(tick, Stroke::new(2.0_f32, WHITE)));
    }
    let hovered = ui.rect_contains_pointer(rect);
    if selected {
        shapes.push(Shape::rect_filled(thumb, corners, Color32::from_rgba_unmultiplied(ACCENT.r(), ACCENT.g(), ACCENT.b(), 34)));
        shapes.push(Shape::rect_stroke(thumb, corners, Stroke::new(2.0_f32, ACCENT_STRONG)));
    } else if hovered {
        shapes.push(Shape::rect_stroke(thumb, corners, Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.55))));
    }
    let title = one_line(painter, asset.title.clone(), FontId::new(13.0, bold()), rect.width() - 4.0);
    shapes.push(Shape::galley(Pos2::new(rect.left() + 2.0, thumb.bottom() + 6.0), title, TEXT));
    let size = fmt_bytes(asset.size as f64);
    let subtitle = if asset.imported { format!("{size} · importado") } else { size };
    let subtitle = one_line(painter, subtitle, FontId::proportional(11.5), rect.width() - 4.0);
    shapes.push(Shape::galley(Pos2::new(rect.left() + 2.0, thumb.bottom() + 25.0), subtitle, MUTED));
    paint_pressed(ui, rect.center(), press(ui, &click), PRESS_DEPTH, shapes);

    let mut add = false;
    if hovered || selected {
        let spot = Pos2::new(thumb.right() - PLUS_R - 6.0, thumb.top() + PLUS_R + 6.0);
        let area = Rect::from_center_size(spot, Vec2::splat(PLUS_R * 2.0));
        let plus = ui.interact(area, click.id.with("sumar"), Sense::click());
        let fill = if plus.hovered() { ACCENT_STRONG } else { ACCENT };
        let mut shapes = vec![Shape::rect_filled(Rect::from_center_size(spot, Vec2::splat(PLUS_R * 2.0)), 7.0, fill)];
        shapes.extend(glyph(Glyph::Plus, spot, 12.0, WHITE));
        paint_pressed(ui, spot, press(ui, &plus), PRESS_DEPTH_ICON, shapes);
        add = plus.on_hover_cursor(CursorIcon::PointingHand).on_hover_text("Sumar a la línea de tiempo").clicked();
    }
    let click = click.on_hover_text(format!("{}\nDoble clic para sumarlo a la línea de tiempo", asset.title));
    (click, add)
}

fn draw_folder(ui: &mut egui::Ui, rect: Rect, folder: &Folder) -> egui::Response {
    let click = ui.interact(rect, ui.id().with(("carpeta", &folder.path)), Sense::click());
    let thumb = Rect::from_min_size(rect.min, egui::vec2(rect.width(), rect.height() - CAPTION));
    let painter = ui.painter();
    let mut shapes = vec![Shape::rect_filled(thumb, 9.0, CARD_HIGH)];
    if ui.rect_contains_pointer(rect) {
        shapes.push(Shape::rect_stroke(thumb, 9.0, Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.55))));
    }
    let tile = Rect::from_center_size(thumb.center(), Vec2::splat(42.0));
    shapes.push(Shape::rect_filled(tile, 11.0, ACCENT_DIM));
    let icon = (thumb.height() * 0.24).clamp(16.0, 26.0);
    shapes.extend(glyph(Glyph::Folder, thumb.center(), icon, ACCENT_TEXT));
    let count = painter.layout_no_wrap(format!("{}", folder.count), FontId::new(9.5, mono()), WHITE);
    let badge = Rect::from_min_size(thumb.right_bottom() - count.size() - egui::vec2(14.0, 10.0), count.size() + egui::vec2(8.0, 5.0));
    shapes.push(Shape::rect_filled(badge, 4.0, Color32::from_black_alpha(190)));
    shapes.push(Shape::galley(badge.min + egui::vec2(4.0, 2.5), count, WHITE));
    crate::ui_kit::theme::ensure_fonts(ui.ctx(), &[folder.name.as_str()]);
    let title = one_line(painter, folder.name.clone(), FontId::new(13.0, bold()), rect.width() - 4.0);
    shapes.push(Shape::galley(Pos2::new(rect.left() + 2.0, thumb.bottom() + 6.0), title, TEXT));
    let subtitle = one_line(painter, counted(folder.count, "video", "videos"), FontId::proportional(11.5), rect.width() - 4.0);
    shapes.push(Shape::galley(Pos2::new(rect.left() + 2.0, thumb.bottom() + 25.0), subtitle, MUTED));
    paint_pressed(ui, rect.center(), press(ui, &click), PRESS_DEPTH, shapes);
    click.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(format!("{}\nClic para abrirla", folder.name))
}

impl EditorApp {

    pub(super) fn scan(&mut self) {

        self.imported.retain(|path| path.exists());
        if let Some(dir) = self.browser.dir.as_ref().filter(|dir| !dir.is_dir()) {
            let _ = dir;
            self.open_dir(None);
            return;
        }
        let (folders, assets) = library::scan(&self.cfg.output_dir, self.browser.dir.as_deref(), &self.imported, self.prefs.sort);
        self.browser.folders = folders;
        self.assets = assets;

        let visible: HashSet<&Path> = self.assets.iter().map(|a| a.path.as_path()).collect();
        self.browser.sel.retain(|path| visible.contains(path.as_path()));
    }

    pub(super) fn open_dir(&mut self, dir: Option<PathBuf>) {
        self.browser.dir = dir;
        self.browser.sel.clear();
        self.browser.anchor = None;
        self.browser.set_scroll = Some(0.0);
        self.watcher.set_dirs(self.watched_dirs());
        self.scan();
    }

    pub(super) fn watched_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![crate::log::app_dir(), self.cfg.output_dir.clone()];
        dirs.extend(self.browser.dir.clone());
        dirs
    }

    fn picked_paths(&self) -> Vec<PathBuf> {
        self.assets.iter().filter(|a| self.browser.sel.contains(&a.path)).map(|a| a.path.clone()).collect()
    }

    fn on_timeline(&self, path: &Path) -> bool {
        self.tracks.iter().any(|track| track.clips.iter().any(|clip| clip.path == path))
    }

    pub(super) fn library_panel(&mut self, ui: &mut egui::Ui) {
        let overlay = self.overlay_open();
        if overlay {
            ui.disable();
        }
        let panel = ui.max_rect();

        ui.set_min_width(panel.width());
        if !overlay && ui.input(|i| i.pointer.any_pressed()) {
            self.browser.focus = ui.rect_contains_pointer(panel);
        }
        let mut todo: Vec<Action> = Vec::new();
        let height = ui.available_height();
        let rail = Rect::from_min_size(panel.min, egui::vec2(RAIL_W, height));

        let visible_right = panel.right().min(ui.clip_rect().right());
        let content = Rect::from_min_max(
            Pos2::new(rail.right() + CONTENT_PAD, panel.top()),
            Pos2::new(visible_right - CONTENT_PAD, panel.bottom()),
        );

        ui.scope_builder(egui::UiBuilder::new().max_rect(rail), |ui| {
            self.library_rail(ui, &mut todo);
        });
        ui.painter().vline(rail.right() + 0.5, panel.y_range(), Stroke::new(1.0_f32, LINE));
        ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
            ui.vertical(|ui| {
                ui.add_space(6.0);
                self.library_header(ui, content.width());
                ui.add_space(8.0);
                if !self.browser.sel.is_empty() {
                    self.selection_bar(ui, &mut todo);
                }
                let needle = self.browser.needle();
                let folders = match self.browser.dir.is_none() {
                    true => self.browser.folders.iter().filter(|folder| matches(&folder.name, &needle)).count(),
                    false => 0,
                };
                let videos = self.assets.iter().filter(|asset| matches(&asset.title, &needle)).count();
                if folders + videos == 0 {
                    self.empty_notice(ui);
                } else {
                    self.library_grid(ui, content, &mut todo);
                }
            });
        });
        self.run(todo);
    }

    fn library_rail(&mut self, ui: &mut egui::Ui, todo: &mut Vec<Action>) {
        let rail = ui.max_rect();
        ui.painter().rect_filled(rail, 0.0, BG_DEEP);
        ui.add_space(10.0);
        let active = self.browser.dir.is_none();
        if icon_only_button(ui, Glyph::Film, if active { Kind::Selected } else { Kind::Ghost }, "Biblioteca").clicked() && !active {
            todo.push(Action::OpenFolder(None));
        }
        ui.add_space(8.0);
        if icon_only_button(ui, Glyph::NewFolder, Kind::Ghost, "Carpeta nueva").clicked() {
            todo.push(Action::Ask(Dialog::Name { name: "Carpeta nueva".into(), moving: Vec::new(), renaming: None, error: None }));
        }
    }

    fn library_header(&mut self, ui: &mut egui::Ui, max_w: f32) {
        ui.horizontal(|ui| {
            ui.set_height(32.0);
            if self.browser.dir.is_some() && icon_only_button(ui, Glyph::Back, Kind::Ghost, "Ir a la biblioteca").clicked() {
                self.open_dir(None);
            }
            let (mark, _) = ui.allocate_exact_size(egui::vec2(3.0, 20.0), Sense::hover());
            ui.painter().rect_filled(mark, 1.5, ACCENT);
            ui.add_space(5.0);
            match self.browser.dir.clone() {
                Some(dir) => {
                    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    ui.add(egui::Label::new(RichText::new(name).family(bold()).size(19.0).color(TEXT)).truncate());
                }
                None => {
                    ui.label(RichText::new("Biblioteca").family(bold()).size(19.0).color(TEXT));
                }
            }
        });
        ui.add_space(1.0);
        ui.label(
            RichText::new(if self.browser.dir.is_some() { "Dentro de tu biblioteca" } else { "Todo tu material, a mano" })
                .size(11.5)
                .color(MUTED),
        );
        ui.add_space(8.0);

        let tip = format!("Importar videos de cualquier carpeta ({})", shortcuts::short(&self.prefs.keys, Act::Import));
        let import_w = ui.available_width().min(max_w).max(40.0);
        if icon_button(ui, Glyph::Plus, "Importar videos", Kind::Primary, egui::vec2(import_w, 30.0))
            .on_hover_text(tip)
            .clicked()
        {
            self.import_dialog();
        }
        ui.add_space(6.0);

        let search_w = ui.available_width().min(max_w).max(40.0);
        let mut filter = std::mem::take(&mut self.browser.filter);
        let search = ui.add(
            egui::TextEdit::singleline(&mut filter)
                .hint_text("Buscar")
                .desired_width(search_w)
                .margin(egui::vec2(8.0, 5.0))
                .font(FontId::proportional(13.0)),
        );
        if search.changed() {

            self.browser.sel.clear();
            self.browser.anchor = None;
            self.browser.set_scroll = Some(0.0);
        }
        self.browser.filter = filter;
        ui.add_space(4.0);
        let mut sort = self.prefs.sort;
        if seg(ui, &mut sort, &[(library::SortMode::Name, "Nombre"), (library::SortMode::Date, "Fecha"), (library::SortMode::Size, "Tamaño")]) {
            self.prefs.sort = sort;
            self.prefs.save();
            self.scan();
        }
    }

    fn selection_bar(&mut self, ui: &mut egui::Ui, todo: &mut Vec<Action>) {
        egui::TopBottomPanel::bottom("lib_elegido")
            .frame(egui::Frame::none().inner_margin(egui::Margin { top: 8.0, ..Default::default() }))
            .show_separator_line(false)
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    let n = self.browser.sel.len();
                    let text = counted(n, "elegido", "elegidos");
                    ui.label(RichText::new(text).size(13.0).color(MUTED));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_only_button(ui, Glyph::Trash, Kind::Ghost, "Eliminar (Supr)").clicked() {
                            todo.push(Action::Ask(Dialog::Delete(self.picked_paths())));
                        }
                        if icon_button(ui, Glyph::Plus, "Agregar", Kind::Secondary, Vec2::ZERO).on_hover_text("Sumar a la línea de tiempo").clicked() {
                            todo.push(Action::AddToTimeline(self.picked_paths()));
                        }
                    });
                });
            });
    }

    fn empty_notice(&mut self, ui: &mut egui::Ui) {

        let search = self.browser.filter.trim().to_owned();
        if !search.is_empty() {
            ui.add_space(18.0);
            let (mark, _) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::hover());
            ui.painter().rect_filled(mark, 12.0, ACCENT_DIM);
            for s in glyph(Glyph::Film, mark.center(), 21.0, ACCENT_TEXT) {
                ui.painter().add(s);
            }
            ui.add_space(12.0);
            ui.label(RichText::new(format!("Nada coincide con «{search}»")).family(bold()).size(15.0).color(TEXT));
            ui.add_space(3.0);
            ui.label(RichText::new("Probá con otra palabra o mirá todo de nuevo.").size(12.5).color(MUTED));
            ui.add_space(10.0);
            if button(ui, "Ver todo", Kind::Secondary).clicked() {
                self.browser.filter.clear();
            }
            return;
        }
        ui.add_space(18.0);
        let (mark, _) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::hover());
        ui.painter().rect_filled(mark, 12.0, ACCENT_DIM);
        for s in glyph(if self.browser.dir.is_some() { Glyph::Folder } else { Glyph::Film }, mark.center(), 21.0, ACCENT_TEXT) {
            ui.painter().add(s);
        }
        ui.add_space(12.0);
        if self.browser.dir.is_some() {
            ui.label(RichText::new("No hay nada en esta carpeta").family(bold()).size(15.0).color(TEXT));
            ui.add_space(3.0);
            ui.label(RichText::new("Para traer clips, elegilos en la biblioteca y usá «Mover a» con el clic derecho.").size(12.5).color(MUTED));
            ui.add_space(10.0);
            if button(ui, "Volver a la biblioteca", Kind::Secondary).clicked() {
                self.open_dir(None);
            }
        } else {
            ui.label(RichText::new("La biblioteca está vacía").family(bold()).size(15.0).color(TEXT));
            ui.add_space(3.0);
            ui.label(RichText::new("Guardá un clip mientras jugás, importá un video o arrastralo a la ventana.").size(12.5).color(MUTED));
            ui.add_space(10.0);
            if button(ui, "Importar videos", Kind::Secondary).clicked() {
                self.import_dialog();
            }
        }
    }

    fn library_grid(&mut self, ui: &mut egui::Ui, content: Rect, todo: &mut Vec<Action>) {
        let needle = self.browser.needle();

        let folders: Vec<Folder> = match self.browser.dir.is_none() {
            true => self.browser.folders.iter().filter(|folder| matches(&folder.name, &needle)).cloned().collect(),
            false => Vec::new(),
        };

        let shown: Vec<&Asset> = self.assets.iter().filter(|asset| matches(&asset.title, &needle)).collect();
        let total = folders.len() + shown.len();
        let on_timeline: HashSet<&Path> = self.tracks.iter().flat_map(|t| t.clips.iter().map(|c| c.path.as_path())).collect();

        let mut area = egui::ScrollArea::vertical()
            .id_salt(("biblioteca", &self.browser.dir, &self.browser.filter))
            .auto_shrink([false, false])
            .drag_to_scroll(false);
        if let Some(offset) = self.browser.set_scroll.take() {
            area = area.vertical_scroll_offset(offset);
        }
        let browser = &mut self.browser;
        let out = area.show_viewport(ui, |ui, view| {

            let grid_w = view.width().min(content.width()).max(0.0);
            let card_w = ((grid_w - COL_GAP) / 2.0).floor().max(40.0);
            let card = egui::vec2(card_w, (card_w * 9.0 / 16.0).round() + CAPTION);
            let row_h = card.y + ROW_GAP;
            ui.set_height(total.div_ceil(2) as f32 * row_h);
            let origin = ui.max_rect().min;

            let left = (content.left() - origin.x).max(0.0);

            let slot = |k: usize| Rect::from_min_size(Pos2::new(left + (k % 2) as f32 * (card_w + COL_GAP), (k / 2) as f32 * row_h), card);

            let bg = ui.interact(view.translate(origin.to_vec2()), ui.id().with("lib_fondo"), Sense::click_and_drag());

            let first = (view.top() / row_h).floor().max(0.0) as usize * 2;
            let last = ((view.bottom() / row_h).ceil() as usize * 2).min(total);

            for k in first.max(folders.len())..last {
                let asset = shown[k - folders.len()];
                self.loader.want_cover(&asset.path, (asset.size, asset.modified));
            }
            let info = library::lock(&self.loader.info);
            for k in first..last {
                let rect = slot(k).translate(origin.to_vec2());
                if k < folders.len() {
                    folder_slot(ui, rect, &folders[k], todo);
                } else {
                    let index = k - folders.len();
                    let asset = shown[index];
                    asset_slot(ui, rect, asset, &shown, info.get(&asset.path), browser, &on_timeline, index, todo);
                }
            }
            drop(info);

            let pointer = ui.input(|i| i.pointer.interact_pos());
            if bg.drag_started() {
                let start = ui.input(|i| i.pointer.press_origin()).unwrap_or_default() - origin.to_vec2();
                let before = if ui.input(|i| i.modifiers.command) { browser.sel.clone() } else { HashSet::new() };
                browser.marquee = Some((start, before));
            }
            if let (Some((start, before)), Some(at), true) = (&browser.marquee, pointer, bg.dragged()) {
                let frame = Rect::from_two_pos(*start, at - origin.to_vec2());
                browser.sel = before.clone();
                browser.sel.extend((folders.len()..total).filter(|&k| slot(k).intersects(frame)).map(|k| shown[k - folders.len()].path.clone()));
                let screen = frame.translate(origin.to_vec2());
                ui.painter().rect_filled(screen, 2.0, WHITE.gamma_multiply(0.08));
                ui.painter().rect_stroke(screen, 2.0, Stroke::new(1.0_f32, WHITE.gamma_multiply(0.6)));

                let shown = view.translate(origin.to_vec2());
                let push = ((at.y - (shown.bottom() - EDGE)).max(0.0) - (shown.top() + EDGE - at.y).max(0.0)) / EDGE;
                if push != 0.0 {
                    let step = ui.input(|i| i.stable_dt).min(0.05);
                    browser.set_scroll = Some((browser.scroll + push.clamp(-1.0, 1.0) * AUTO_SCROLL * step).max(0.0));
                    ui.ctx().request_repaint();
                }
            }
            if bg.drag_stopped() {
                browser.marquee = None;
            }
            if bg.clicked() {
                browser.sel.clear();
                browser.anchor = None;
            }
        });
        self.browser.scroll = out.state.offset.y;
    }

    pub(super) fn library_dialog_open(&self) -> bool {
        self.browser.dialog.is_some()
    }

    pub(super) fn delete_library_selection(&mut self) -> bool {
        if !self.browser.focus || self.browser.sel.is_empty() {
            return false;
        }
        self.browser.dialog = Some(Dialog::Delete(self.picked_paths()));
        true
    }

    fn run(&mut self, todo: Vec<Action>) {
        for action in todo {
            match action {
                Action::AddToTimeline(paths) => {
                    let before = self.snapshot();
                    for path in paths {
                        self.add_to_timeline(&path);
                    }
                    self.record_added(before);
                }
                Action::OpenFolder(dir) => self.open_dir(dir),
                Action::ShowInExplorer(path) => {
                    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
                }
                Action::Move(paths, dir) => {
                    let dir = dir.unwrap_or_else(|| self.cfg.output_dir.clone());
                    self.move_assets(paths, &dir);
                }
                Action::Ask(dialog) => self.browser.dialog = Some(dialog),
            }
        }
    }

    fn busy_exporting(&mut self, paths: &[PathBuf]) -> bool {
        let busy = self.job.is_some() && paths.iter().any(|path| self.on_timeline(path));
        if busy {
            self.message = Some((false, "Esperá a que termine la exportación: ese clip se está usando.".into(), None));
        }
        busy
    }

    fn start_files(&mut self, work: FileWork) {
        let (job, message) = FileJob::start(&self.ctx, work);
        self.file_job = Some(job);
        self.message = Some((true, message, None));
    }

    fn busy_files(&mut self) -> bool {
        let busy = self.file_job.is_some();
        if busy {
            self.message = Some((false, "Esperá a que termine de mover o borrar los archivos.".into(), None));
        }
        busy
    }

    pub(super) fn poll_files(&mut self) {
        let Some(job) = self.file_job.take() else { return };
        let done = match job.done.try_recv() {
            Ok(done) => done,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.file_job = Some(job);
                return;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.message = Some((false, "No se pudo terminar de mover o borrar los archivos.".into(), None));
                return;
            }
        };
        let mut gone = Vec::new();
        for (from, to) in &done.moved {
            match to.as_os_str().is_empty() {
                true => gone.push(from.clone()),
                false => self.moved_file(from, to),
            }
        }
        self.forget_files(&gone);
        if let Some((was, to)) = done.reopen {
            if self.browser.dir.as_deref() == Some(was.as_path()) {
                self.open_dir(to);
            }
        }
        self.browser.sel.clear();
        self.scan();
        self.message = done.message.map(|text| (false, text, None));
    }

    fn move_assets(&mut self, paths: Vec<PathBuf>, dir: &Path) {
        if self.busy_exporting(&paths) || self.busy_files() {
            return;
        }
        self.release_files(&paths);
        self.start_files(FileWork::Move(paths, dir.to_path_buf()));
    }

    fn delete_assets(&mut self, paths: Vec<PathBuf>) {

        let (imported, mine): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|path| self.imported.contains(path));
        if self.busy_exporting(&mine) || self.busy_files() {
            return;
        }
        self.imported.retain(|path| !imported.contains(path));
        library::save_imported(&self.imported);
        self.release_files(&mine);
        if mine.is_empty() {
            self.scan();
            return;
        }
        self.start_files(FileWork::Delete(mine));
    }

    fn delete_folder(&mut self, dir: &Path) {
        let inside: Vec<PathBuf> = library::scan(dir, None, &[], library::SortMode::Date).1.into_iter().map(|a| a.path).collect();
        if self.busy_exporting(&inside) || self.busy_files() {
            return;
        }
        self.release_files(&inside);
        self.start_files(FileWork::DeleteFolder(dir.to_path_buf()));
    }

    fn name_folder(&mut self, name: &str, moving: Vec<PathBuf>, renaming: Option<PathBuf>) -> Result<(), String> {
        let name = name.trim();
        if !library::folder_name_ok(name) {
            return Err("Ese nombre no sirve: no puede llevar < > : \" / \\ | ? * ni terminar en punto.".into());
        }
        let target = self.cfg.output_dir.join(name);
        if renaming.as_deref() == Some(target.as_path()) {
            return Ok(());
        }
        if target.exists() {
            return Err("Ya hay una carpeta con ese nombre.".into());
        }
        match renaming {
            Some(from) => {
                let inside: Vec<PathBuf> = library::scan(&from, None, &[], library::SortMode::Date).1.into_iter().map(|a| a.path).collect();
                if self.busy_exporting(&inside) || self.busy_files() {
                    return Ok(());
                }
                self.release_files(&inside);

                self.start_files(FileWork::Rename(from, target));
                return Ok(());
            }
            None => {
                std::fs::create_dir(&target).map_err(|error| format!("No se pudo crear la carpeta: {error}"))?;
                if !moving.is_empty() {
                    self.move_assets(moving, &target);
                }
            }
        }
        self.scan();
        Ok(())
    }

    pub(super) fn library_dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.browser.dialog.take() else { return };

        let mut answer = 0;
        let dismissed = match &mut dialog {
            Dialog::Delete(paths) => {
                let total = paths.len();
                let imported = paths.iter().filter(|path| self.imported.contains(path)).count();
                let mine = total - imported;
                let used = paths.iter().filter(|path| self.on_timeline(path)).count();
                let title = match (mine, total) {
                    (0, 1) => "¿Sacamos este video de la biblioteca?".to_string(),
                    (0, _) => format!("¿Sacamos {} de la biblioteca?", counted(total, "video", "videos")),
                    (_, 1) => "¿Eliminar este clip?".to_string(),
                    _ => format!("¿Eliminar {}?", counted(total, "video", "videos")),
                };
                let mut lines = Vec::new();
                if mine == 1 {
                    lines.push(if total == 1 {
                        "Se manda a la Papelera de reciclaje: si te arrepentís, lo recuperás desde ahí.".to_string()
                    } else {
                        "Uno se manda a la Papelera de reciclaje: si te arrepentís, lo recuperás desde ahí.".to_string()
                    });
                } else if mine > 1 {
                    let tail = "se mandan a la Papelera de reciclaje: si te arrepentís, los recuperás desde ahí.";
                    lines.push(if mine == total { format!("Se{tail}") } else { format!("{} {tail}", fmt_count(mine)) });
                }
                if imported == 1 {
                    lines.push("El importado sólo sale de la lista: el archivo queda donde está.".to_string());
                } else if imported > 1 {
                    lines.push(format!("Los {} importados sólo salen de la lista: los archivos quedan donde están.", fmt_count(imported)));
                }
                if used == 1 {
                    lines.push("Uno está en la línea de tiempo: se va a quitar de ahí.".to_string());
                } else if used > 1 {
                    lines.push(format!("{} están en la línea de tiempo: se van a quitar de ahí.", fmt_count(used)));
                }
                let ok = if mine == 0 { "Quitar" } else { "Eliminar" };
                confirm(ctx, &title, &lines, ok, &mut answer)
            }
            Dialog::DeleteFolder(dir) => {
                let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let inside = library::scan(dir, None, &[], library::SortMode::Date).1;
                let used = inside.iter().filter(|asset| self.on_timeline(&asset.path)).count();
                let mut lines = vec![if inside.is_empty() {
                    "Se manda a la Papelera de reciclaje.".to_string()
                } else {
                    format!("Se manda a la Papelera de reciclaje con {} adentro: si te arrepentís, la recuperás desde ahí.", counted(inside.len(), "video", "videos"))
                }];
                if used > 0 {
                    let which = if used == 1 { "Uno está".to_string() } else { format!("{} están", fmt_count(used)) };
                    lines.push(format!("{which} en la línea de tiempo: se van a quitar de ahí."));
                }
                confirm(ctx, &format!("¿Eliminar la carpeta «{name}»?"), &lines, "Eliminar", &mut answer)
            }
            Dialog::Name { name, renaming, error, .. } => {
                let title = if renaming.is_some() { "Cambiar el nombre" } else { "Carpeta nueva" };
                let ok = if renaming.is_some() { "Guardar" } else { "Crear" };
                modal(ctx, "lib_nombre", title, "Se crea dentro de la carpeta de clips.", 460.0, |ui| {
                    modal_body(ui, |ui| {
                        let field = ui.add(
                            egui::TextEdit::singleline(name)
                                .desired_width(f32::INFINITY)
                                .margin(egui::vec2(10.0, 7.0))
                                .font(FontId::proportional(14.0)),
                        );
                        if !field.has_focus() && !field.lost_focus() {
                            field.request_focus();
                        }
                        if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            answer = 2;
                        }
                        if let Some(text) = error {
                            ui.label(RichText::new(text.as_str()).size(12.5).color(DANGER));
                        }
                    });
                    modal_footer(ui, |ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if button_sized(ui, ok, Kind::Primary, egui::vec2(120.0, 38.0)).clicked() {
                                answer = 2;
                            }
                            if button_sized(ui, "Cancelar", Kind::Secondary, egui::vec2(120.0, 38.0)).clicked() {
                                answer = 1;
                            }
                        });
                    });
                })
            }
        };

        if dismissed && answer == 0 {
            answer = 1;
        }
        match (answer, dialog) {
            (2, Dialog::Delete(paths)) => self.delete_assets(paths),
            (2, Dialog::DeleteFolder(dir)) => self.delete_folder(&dir),
            (2, Dialog::Name { name, moving, renaming, .. }) => {
                if let Err(error) = self.name_folder(&name, moving.clone(), renaming.clone()) {
                    self.browser.dialog = Some(Dialog::Name { name, moving, renaming, error: Some(error) });
                }
            }
            (0, dialog) => self.browser.dialog = Some(dialog),
            _ => {}
        }
    }
}

fn folder_slot(ui: &mut egui::Ui, rect: Rect, folder: &Folder, todo: &mut Vec<Action>) {
    let click = draw_folder(ui, rect, folder);
    if click.clicked() {
        todo.push(Action::OpenFolder(Some(folder.path.clone())));
    }
    let path = folder.path.clone();
    let name = folder.name.clone();
    click.context_menu(|ui| {
        menu_style(ui);
        if ui.button("Abrir").clicked() {
            todo.push(Action::OpenFolder(Some(path.clone())));
            ui.close_menu();
        }
        if ui.button("Cambiar el nombre…").clicked() {
            todo.push(Action::Ask(Dialog::Name { name: name.clone(), moving: Vec::new(), renaming: Some(path.clone()), error: None }));
            ui.close_menu();
        }
        if ui.button("Abrir en el Explorador").clicked() {
            open_folder(&path);
            ui.close_menu();
        }
        ui.separator();
        if ui.button(RichText::new("Eliminar carpeta…").color(DANGER)).clicked() {
            todo.push(Action::Ask(Dialog::DeleteFolder(path.clone())));
            ui.close_menu();
        }
    });
}

fn asset_slot(
    ui: &mut egui::Ui,
    rect: Rect,
    asset: &Asset,
    all: &[&Asset],
    info: Option<&library::Info>,
    browser: &mut Browser,
    on_timeline: &HashSet<&Path>,
    index: usize,
    todo: &mut Vec<Action>,
) {
    let (click, add) = draw_asset(ui, rect, asset, info, browser.sel.contains(&asset.path), on_timeline.contains(asset.path.as_path()));
    crate::ui_kit::theme::ensure_fonts(&ui.ctx(), &[asset.title.as_str()]);
    if click.drag_started() {
        let paths: Vec<PathBuf> = if browser.sel.contains(&asset.path) {
            all.iter().filter(|other| browser.sel.contains(&other.path)).map(|other| other.path.clone()).collect()
        } else {
            vec![asset.path.clone()]
        };
        click.dnd_set_drag_payload(paths);
    }
    if add {

        let paths = if browser.sel.contains(&asset.path) {
            all.iter().filter(|other| browser.sel.contains(&other.path)).map(|other| other.path.clone()).collect()
        } else {
            vec![asset.path.clone()]
        };
        todo.push(Action::AddToTimeline(paths));
    } else if click.double_clicked() {
        todo.push(Action::AddToTimeline(vec![asset.path.clone()]));
    } else if click.clicked() {
        let modifiers = ui.input(|i| i.modifiers);
        match browser.anchor.filter(|_| modifiers.shift) {

            Some(from) => {
                let (lo, hi) = (from.min(index), from.max(index));

                let hi = hi.min(all.len().saturating_sub(1));
                if !modifiers.command {
                    browser.sel.clear();
                }
                if lo <= hi {
                    browser.sel.extend(all[lo..=hi].iter().map(|other| other.path.clone()));
                }
            }

            None if modifiers.command => {
                if !browser.sel.remove(&asset.path) {
                    browser.sel.insert(asset.path.clone());
                }
                browser.anchor = Some(index);
            }

            None => {
                browser.sel = HashSet::from([asset.path.clone()]);
                browser.anchor = Some(index);
            }
        }
    }
    if click.secondary_clicked() && !browser.sel.contains(&asset.path) {
        browser.sel = HashSet::from([asset.path.clone()]);
        browser.anchor = Some(index);
    }
    let folders = browser.folders.clone();
    let here = browser.dir.clone();

    let mut move_to: Option<Option<PathBuf>> = None;
    let mut ask: Option<Dialog> = None;
    click.context_menu(|ui| {
        menu_style(ui);
        let paths: Vec<PathBuf> = all.iter().filter(|other| browser.sel.contains(&other.path)).map(|other| other.path.clone()).collect();
        let n = paths.len();
        let imported = all.iter().filter(|other| browser.sel.contains(&other.path) && other.imported).count();
        let add_label = if n == 1 {
            "Sumar a la línea de tiempo".to_string()
        } else {
            format!("Sumar {} a la línea de tiempo", counted(n, "video", "videos"))
        };
        if ui.button(add_label).clicked() {
            todo.push(Action::AddToTimeline(paths.clone()));
            ui.close_menu();
        }
        if n == 1 && ui.button("Mostrar en el Explorador").clicked() {
            todo.push(Action::ShowInExplorer(paths[0].clone()));
            ui.close_menu();
        }
        if imported == 0 {
            ui.menu_button("Mover a", |ui| {
                if here.is_some() && ui.button("Biblioteca").clicked() {
                    move_to = Some(None);
                    ui.close_menu();
                }
                for folder in folders.iter().filter(|folder| Some(&folder.path) != here.as_ref()) {
                    if ui.button(&folder.name).clicked() {
                        move_to = Some(Some(folder.path.clone()));
                        ui.close_menu();
                    }
                }
                ui.separator();
                if ui.button("Carpeta nueva…").clicked() {
                    ask = Some(Dialog::Name { name: "Carpeta nueva".into(), moving: paths.clone(), renaming: None, error: None });
                    ui.close_menu();
                }
            });
        }
        ui.separator();
        let delete_label = if imported == n { "Sacar de la biblioteca" } else { "Eliminar…" };
        if ui.button(RichText::new(delete_label).color(DANGER)).clicked() {
            ask = Some(Dialog::Delete(paths.clone()));
            ui.close_menu();
        }
    });
    if let Some(target) = move_to {
        todo.push(Action::Move(picked(all, browser), target));
    }
    if let Some(dialog) = ask {
        todo.push(Action::Ask(dialog));
    }
}

fn picked(all: &[&Asset], browser: &Browser) -> Vec<PathBuf> {
    all.iter().filter(|asset| browser.sel.contains(&asset.path)).map(|asset| asset.path.clone()).collect()
}

fn confirm(ctx: &egui::Context, title: &str, lines: &[String], ok: &str, answer: &mut i32) -> bool {
    modal(ctx, "lib_confirmar", title, "", 500.0, |ui| {
        modal_body(ui, |ui| {
            for line in lines {
                ui.add(egui::Label::new(RichText::new(line).color(MUTED)).wrap());
            }
        });
        modal_footer(ui, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button_sized(ui, ok, Kind::Danger, egui::vec2(120.0, 38.0)).clicked() {
                    *answer = 2;
                }
                if button_sized(ui, "Cancelar", Kind::Secondary, egui::vec2(120.0, 38.0)).clicked() {
                    *answer = 1;
                }
            });
        });
    })
}
