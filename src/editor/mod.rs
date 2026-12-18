mod browser;
mod export;
pub(crate) mod library;
mod media;
mod panels;
mod playback;
mod player;
mod prefs;
mod preview;
mod props;
mod shortcuts;
mod timeline;

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Instant;

use eframe::egui::{self, Align, Align2, FontId, Layout, Margin, RichText, Rect, Stroke};

use crate::app::mode::Window;
use crate::config::{self, Config};
use crate::mf::Mf;
use crate::ui_kit::theme::*;
use crate::ui_kit::watch::Watcher;
use crate::ui_kit::window::{maximize_once, single_instance, window_options};

use browser::{Browser, FileJob};
use export::{ExportDialog, ExportJob};
use library::{Asset, Loader};
use panels::{Drag, LaneMap, Menu};
use playback::{Layer, Voice};
use player::Clock;
use prefs::Prefs;
use preview::{CropEdit, Fullscreen};
use shortcuts::Act;
use timeline::{Piece, Snapshot, Track, TrackKind};

const MIN_SIZE: [f32; 2] = [960.0, 600.0];

const SIDE_MIN: f32 = 220.0;
const TIMELINE_MIN: f32 = 200.0;
const PREVIEW_MIN_W: f32 = 320.0;

const TOP_H: f32 = 64.0;

const DROP_WAIT: f64 = 0.35;

fn left_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    (unsafe { GetAsyncKeyState(0x01) } as u16 & 0x8000) != 0
}

pub fn run(file: Option<PathBuf>) {
    let window = Window::Editor;
    let Some(_single) = single_instance(window.mutex(), window.title()) else { return };
    let _ = eframe::run_native(
        window.title(),
        window_options(window.title(), MIN_SIZE),
        Box::new(move |cc| {
            setup_style(&cc.egui_ctx);
            Ok(Box::new(EditorApp::new(cc.egui_ctx.clone(), file)))
        }),
    );
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum HelpTab {
    Keys,
    Guide,
}

enum CloseChoice {
    KeepEditing,
    Discard,
    Export,
}

macro_rules! show_panel {
    ($panel:expr, $host:expr, $ctx:expr, $body:expr) => {
        match $host.as_deref_mut() {
            Some(ui) => $panel.show_inside(ui, $body).response.rect,
            None => $panel.show($ctx, $body).response.rect,
        }
    };
}

pub struct EditorApp {
    ctx: egui::Context,

    back: bool,
    _mf: Mf,

    cfg: Config,
    prefs: Prefs,
    loader: Loader,

    assets: Vec<Asset>,
    imported: Vec<PathBuf>,
    browser: Browser,

    watcher: Watcher,

    tracks: Vec<Track>,

    markers: Vec<i64>,

    ratio: Option<media::Ratio>,
    next_id: u64,
    selected: Option<u64>,

    inspector_tab: usize,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,

    clipboard: Vec<(TrackKind, Piece)>,

    clock: Clock,
    playing: bool,
    voices: Vec<Voice>,
    idle: Vec<Voice>,

    shown: Vec<(u64, f32)>,
    layers: Vec<Layer>,

    crop: Option<CropEdit>,

    fullscreen: Option<Fullscreen>,

    zoom: f32,

    zoom_to: Option<(f32, Option<f32>)>,
    scroll_x: f32,
    set_scroll: Option<f32>,
    drag: Drag,
    drag_before: Option<Vec<Track>>,
    last_seek: Instant,

    scrub_t: Option<i64>,

    snap: Option<i64>,

    menu: Menu,

    settle: Option<(f64, Vec<(u64, f32)>)>,

    drop_lane: Option<LaneMap>,

    dropped_pending: Option<Vec<PathBuf>>,
    drop_seen_at: f64,

    job: Option<ExportJob>,

    file_job: Option<FileJob>,
    message: Option<(bool, String, Option<PathBuf>)>,
    maximized: bool,

    help: Option<HelpTab>,
    export_dlg: Option<ExportDialog>,

    frames: u32,

    dirty: bool,

    confirm_close: bool,
    allow_close: bool,
    keys_editor: shortcuts::Editor,
    cfg_mtime: Option<std::time::SystemTime>,
}

impl eframe::App for EditorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        maximize_once(ctx, &mut self.maximized, Window::Editor.title());

        self.frames = self.frames.saturating_add(1);
        if self.frames < 12 {
            ctx.request_repaint();
        }
        self.frame(ctx, None);
    }
}

impl EditorApp {

    pub fn section(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.frame(&ctx, Some(ui));
    }

    pub fn take_back(&mut self) -> bool {
        let back = std::mem::take(&mut self.back);

        if back {
            self.pause();
        }
        back
    }

    pub fn on_hide(&mut self) {
        self.pause();
        self.voices.clear();
        self.idle.clear();
        self.layers.clear();
        self.shown.clear();
        self.export_dlg = None;
        self.help = None;
        self.menu = Menu::None;
    }

    fn frame(&mut self, ctx: &egui::Context, mut host: Option<&mut egui::Ui>) {

        if self.file_job.is_none() && self.watcher.take_changed() {
            self.reload_config();
            self.scan();
        }
        self.poll_export();
        self.poll_files();

        self.drop_lane = None;
        self.handle_keys(ctx);
        self.tick();
        self.update_texture();

        if self.fullscreen.is_some() {
            self.fullscreen_overlay(ctx);
            if host.is_none() {
                self.before_close(ctx);
            }
            self.dropped_files(ctx);
            return;
        }

        let screen = match host.as_ref() {
            Some(ui) => ui.available_rect_before_wrap(),
            None => ctx.screen_rect(),
        };
        let mut resized = false;
        resized |= self.top_strip(ctx, &mut host);
        let timeline_h = self.timeline_strip(ctx, &mut host, screen);
        resized |= follow_panel_size(ctx, "timeline", &mut self.prefs.timeline_h, timeline_h);
        let library_w = self.library_strip(ctx, &mut host, screen, None);
        resized |= follow_panel_size(ctx, "library", &mut self.prefs.library_w, library_w);
        let props_w = self.props_strip(ctx, &mut host, screen, library_w);
        resized |= follow_panel_size(ctx, "props", &mut self.prefs.props_w, props_w);
        if resized {
            self.prefs.save();
        }
        self.preview_strip(ctx, &mut host);

        self.help_modal(ctx);
        self.export_dialog(ctx);
        self.library_dialogs(ctx);
        if host.is_none() {
            self.before_close(ctx);
        }
        self.dropped_files(ctx);
    }

    fn fullscreen_overlay(&mut self, ctx: &egui::Context) {
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("editor_fullscreen"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .fade_in(false)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                self.fullscreen_view(ui, screen);
            });
    }

    fn top_strip(&mut self, ctx: &egui::Context, host: &mut Option<&mut egui::Ui>) -> bool {
        let top = egui::TopBottomPanel::top("top").exact_height(TOP_H).frame(egui::Frame::none().fill(BG_DEEP).inner_margin(Margin::symmetric(18.0, 10.0)));
        let hosted = host.is_some();
        show_panel!(top, host, ctx, |ui| self.top_bar(ui, hosted));
        false
    }

    fn timeline_strip(&mut self, ctx: &egui::Context, host: &mut Option<&mut egui::Ui>, screen: Rect) -> f32 {

        forget_panel_size(ctx, "timeline");
        let panel = egui::TopBottomPanel::bottom("timeline")
            .resizable(true)
            .default_height(self.prefs.timeline_h)
            .height_range(TIMELINE_MIN..=(screen.height() * 0.6).max(TIMELINE_MIN))
            .frame(egui::Frame::none().fill(BG_DEEP).inner_margin(Margin { left: 14.0, right: 14.0, top: 10.0, bottom: 8.0 }));
        show_panel!(panel, host, ctx, |ui| self.timeline_panel(ui)).height()
    }

    fn library_strip(&mut self, ctx: &egui::Context, host: &mut Option<&mut egui::Ui>, screen: Rect, taken: Option<f32>) -> f32 {
        forget_panel_size(ctx, "library");
        let panel = egui::SidePanel::left("library")
            .resizable(true)
            .default_width(self.prefs.library_w)
            .width_range(SIDE_MIN..=Self::side_limit(screen, taken.unwrap_or(SIDE_MIN)))
            .frame(egui::Frame::none().fill(CARD));
        show_panel!(panel, host, ctx, |ui| self.library_panel(ui)).width()
    }

    fn props_strip(&mut self, ctx: &egui::Context, host: &mut Option<&mut egui::Ui>, screen: Rect, library_w: f32) -> f32 {
        forget_panel_size(ctx, "props");
        let panel = egui::SidePanel::right("props")
            .resizable(true)
            .default_width(self.prefs.props_w)
            .width_range(SIDE_MIN..=Self::side_limit(screen, library_w))
            .frame(egui::Frame::none().fill(CARD).inner_margin(Margin { left: 18.0, right: 18.0, top: 16.0, bottom: 12.0 }));

        show_panel!(panel, host, ctx, |ui| {
            if self.overlay_open() {
                ui.disable();
            }
            egui::ScrollArea::vertical().id_salt("props").auto_shrink([false, false]).show(ui, |ui| self.props_panel(ui));
        })
        .width()
    }

    fn preview_strip(&mut self, ctx: &egui::Context, host: &mut Option<&mut egui::Ui>) {
        let panel = egui::CentralPanel::default().frame(egui::Frame::none().fill(BG).inner_margin(Margin { left: 14.0, right: 14.0, top: 12.0, bottom: 10.0 }));
        show_panel!(panel, host, ctx, |ui| {
            if self.overlay_open() {
                ui.disable();
            }
            self.preview(ui);
        });
    }

    fn side_limit(screen: Rect, other: f32) -> f32 {
        (screen.width() * 0.45).min(screen.width() - other - PREVIEW_MIN_W).max(SIDE_MIN)
    }
}

impl EditorApp {
    pub(crate) fn new(ctx: egui::Context, file: Option<PathBuf>) -> Self {
        let cfg = config::load();
        let imported = library::load_imported();
        let watcher = Watcher::new(ctx.clone(), vec![crate::log::app_dir(), cfg.output_dir.clone()], false);
        let mut app = Self {
            loader: Loader::new(ctx.clone()),
            back: false,
            ctx,
            _mf: Mf::init(),
            cfg,
            prefs: Prefs::load(),
            assets: Vec::new(),
            imported,
            browser: Browser::default(),
            watcher,
            tracks: vec![Track::new(1, TrackKind::Video), Track::new(2, TrackKind::Audio)],
            markers: Vec::new(),
            ratio: None,
            next_id: 2,
            selected: None,
            inspector_tab: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            clipboard: Vec::new(),
            clock: Clock::new(),
            playing: false,
            voices: Vec::new(),
            idle: Vec::new(),
            shown: Vec::new(),
            layers: Vec::new(),
            crop: None,
            fullscreen: None,
            zoom: 1.0,
            zoom_to: None,
            scroll_x: 0.0,
            set_scroll: None,
            drag: Drag::None,
            drag_before: None,
            last_seek: Instant::now(),
            scrub_t: None,
            snap: None,
            menu: Menu::None,
            settle: None,
            drop_lane: None,
            dropped_pending: None,
            drop_seen_at: 0.0,
            job: None,
            file_job: None,
            message: None,
            maximized: false,
            help: None,
            export_dlg: None,
            frames: 0,
            dirty: false,
            confirm_close: false,
            allow_close: false,
            keys_editor: shortcuts::Editor::default(),
            cfg_mtime: config::config_mtime(),
        };
        let _ = std::fs::remove_file(crate::log::app_dir().join("editor-sesion.json"));
        app.scan();
        if let Some(file) = file {
            app.import(vec![file], true);
        }
        app
    }

    fn import(&mut self, files: Vec<PathBuf>, to_timeline: bool) {
        let mut rejected = Vec::new();
        let mut added = false;

        let before = self.snapshot();
        for file in files {
            if !library::is_video(&file) || self.loader.probe(&file).is_none() {
                rejected.push(file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()));
                continue;
            }

            let already_here = file.starts_with(&self.cfg.output_dir);
            if !already_here && !self.imported.contains(&file) {
                self.imported.push(file.clone());
                added = true;
            }
            if to_timeline {
                self.add_to_timeline(&file);
            }
        }
        self.record_added(before);
        library::save_imported(&self.imported);

        if added && self.browser.dir.is_some() {
            self.open_dir(None);
        } else {
            self.scan();
        }
        if !rejected.is_empty() {
            self.message = Some((false, format!("No se pudo abrir: {}", rejected.join(", ")), None));
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let modal = self.overlay_open() || self.crop.is_some();
        if ctx.wants_keyboard_input() || self.keys_editor.capturing.is_some() || modal {
            return;
        }

        if self.fullscreen.is_some() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.exit_fullscreen();
        }
        for act in shortcuts::pressed(ctx, &self.prefs.keys) {

            if self.fullscreen.is_some() && !act.in_fullscreen() {
                continue;
            }
            if self.help.is_some() && act != Act::Shortcuts {
                continue;
            }

            if act.edits_timeline() && !matches!(self.drag, Drag::None) {
                continue;
            }

            if act == Act::Delete && self.delete_library_selection() {
                continue;
            }
            self.run_action(act);
        }
    }

    pub(super) fn run_action(&mut self, act: Act) {
        match act {
            Act::PlayPause => self.toggle_play(),
            Act::PrevFrame => self.step(-self.frame_at_cursor()),
            Act::NextFrame => self.step(self.frame_at_cursor()),
            Act::Back => self.step(-10_000_000),
            Act::Forward => self.step(10_000_000),
            Act::ToStart => self.seek(0),
            Act::ToEnd => {
                let end = self.total();
                self.seek(end);
            }
            Act::Split => self.split(),
            Act::Duplicate => self.duplicate_selected(),
            Act::Copy => self.copy_selected(),
            Act::Paste => self.paste(),
            Act::Delete => self.delete_selected(),
            Act::Freeze => self.freeze(),
            Act::Marker => self.toggle_marker(),
            Act::MuteClip => self.toggle_mute_selected(),
            Act::Link => self.toggle_link(),
            Act::Magnet => {
                self.prefs.magnet = !self.prefs.magnet;
                self.prefs.save();
            }
            Act::Undo => self.undo(),
            Act::Redo => self.redo(),
            Act::ZoomIn => self.zoom_by(1.5),
            Act::ZoomOut => self.zoom_by(1.0 / 1.5),
            Act::ZoomFit => {

                self.zoom = 1.0;
                self.zoom_to = None;
                self.set_scroll = Some(0.0);
            }
            Act::Fullscreen => self.toggle_fullscreen(),
            Act::Import => self.import_dialog(),
            Act::Export => self.export(),
            Act::Shortcuts => {
                if self.help.is_some() {
                    self.help = None;
                } else {
                    self.open_help(HelpTab::Keys);
                }
                self.keys_editor.capturing = None;
            }
        }
    }

    fn import_dialog(&mut self) {
        let picked = rfd::FileDialog::new().set_title("Agregar videos").add_filter("Videos", &library::VIDEO_EXTS).pick_files();
        if let Some(files) = picked {
            self.import(files, false);
        }
    }

    fn reload_config(&mut self) {
        let modified = config::config_mtime();
        if modified == self.cfg_mtime {
            return;
        }
        self.cfg_mtime = modified;
        let previous_dir = self.cfg.output_dir.clone();
        self.cfg = config::load();
        if self.cfg.output_dir != previous_dir {
            self.browser.dir = None;
        }
        self.watcher.set_dirs(self.watched_dirs());
    }

    pub(super) fn open_help(&mut self, tab: HelpTab) {

        self.ctx.memory_mut(|m| m.close_popup());
        let menu_id = egui::Id::new("__egui::context_menu");
        self.ctx.data_mut(|d| {
            d.get_temp_mut_or_default::<egui::menu::BarState>(menu_id).take();
        });
        self.help = Some(tab);
        self.keys_editor.capturing = None;
        self.menu = Menu::None;
    }

    pub(super) fn overlay_open(&self) -> bool {
        self.help.is_some() || self.export_dlg.is_some() || self.confirm_close || self.library_dialog_open()
    }

    fn help_modal(&mut self, ctx: &egui::Context) {
        let Some(mut tab) = self.help else { return };
        if self.keys_editor.poll(ctx, &mut self.prefs.keys) {
            self.prefs.save();
        }
        let capturing = self.keys_editor.capturing.is_some();
        let tallest = (ctx.screen_rect().height() - 340.0).clamp(220.0, 560.0);
        let subtitle = match tab {
            HelpTab::Keys => "Tocá un atajo para cambiarlo. Los que funcionan mientras jugás están en la ventana de Clipardos.",
            HelpTab::Guide => "Lo que conviene saber para editar rápido.",
        };
        let mut closed = false;
        let outside = modal(ctx, "keys", "Ayuda y atajos", subtitle, 820.0, |ui| {
            modal_body(ui, |ui| {
                ui.allocate_ui(egui::vec2(320.0, 32.0), |ui| {
                    if seg(ui, &mut tab, &[(HelpTab::Keys, "Atajos"), (HelpTab::Guide, "Cómo se usa")]) {
                        self.keys_editor.capturing = None;
                    }
                });
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(tallest).auto_shrink([false, true]).show(ui, |ui| match tab {
                    HelpTab::Keys => self.keys_editor.ui(ui, &self.prefs.keys),
                    HelpTab::Guide => self.guide(ui),
                });
            });
            modal_footer(ui, |ui| {
                if tab == HelpTab::Keys && button_sized(ui, "Atajos de fábrica", Kind::Secondary, egui::vec2(0.0, 38.0)).clicked() {
                    self.keys_editor.reset(&mut self.prefs.keys);
                    self.prefs.save();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if button_sized(ui, "Listo", Kind::Primary, egui::vec2(120.0, 38.0)).clicked() {
                        closed = true;
                    }
                });
            });
        });
        self.help = Some(tab);

        if closed || (outside && !capturing) {
            self.help = None;
            self.keys_editor.capturing = None;
        }
    }

    fn guide(&self, ui: &mut egui::Ui) {
        let key = |act: Act| shortcuts::short(&self.prefs.keys, act);
        let topics = [
            (
                "Biblioteca",
                "Un clic elige un video (con Ctrl se suman, con Shift se elige un tramo) y arrastrando elegís varios con un recuadro. Doble clic o el + lo suma a la línea de tiempo; también podés arrastrar videos del Explorador a la ventana: si los soltás sobre la línea de tiempo, caen en ese lugar de esa pista. Con el clic derecho los movés a una carpeta o los mandás a la Papelera de reciclaje.".to_string(),
            ),
            (
                "Mover y recortar",
                "Arrastrá los bordes de un clip para recortarlo y del medio para cambiarlo de lugar o de pista. Con Alt apretado, el borde o la esquina cambia sólo la imagen o sólo el sonido.".to_string(),
            ),
            (
                "Fundidos",
                "Arrastrá una esquina de arriba de un clip para que aparezca desde negro o se vaya a negro. Si toca a otro clip, se funden uno en el otro. Con el clic derecho sobre el fundido elegís su curva.".to_string(),
            ),
            (
                "Imán",
                format!("Prendido ({}), los clips de cada pista quedan pegados uno detrás del otro. Apagado, quedan donde los soltás y, si se superponen, se funden.", key(Act::Magnet)),
            ),
            (
                "Clic derecho en un clip",
                "Dividir, duplicar, congelar el cuadro, cambiar la velocidad, girar, espejar o recortar la imagen, silenciar, separar el audio y eliminar.".to_string(),
            ),
            (
                "Velocidad, imagen y proporción",
                "En el panel de la derecha cambiás la velocidad del clip y su imagen. Arriba de la vista previa elegís la proporción del video: horizontal, vertical para el celular o cuadrado. Si un clip no tiene esa forma, elegís si entra entero o llena el cuadro.".to_string(),
            ),
            (
                "Congelar y marcadores",
                format!(
                    "{} deja quieto el cuadro del cursor 3 segundos (arrastrá su borde para que dure más o menos). {} pone un marcador: tocalo para ir ahí, arrastralo para moverlo o sacalo con el clic derecho. Con el imán, los bordes se enganchan en los marcadores.",
                    key(Act::Freeze),
                    key(Act::Marker)
                ),
            ),
            (
                "Exportar",
                "El botón Exportar abre el diálogo con la carpeta, el formato y la calidad. Mientras se exporta podés seguir editando; si hay cambios sin exportar, al cerrar la ventana se avisa antes.".to_string(),
            ),
        ];

        egui::ScrollArea::vertical().id_salt("guide").auto_shrink([false, false]).show(ui, |ui| {
            ui.columns(2, |columns| {
                for (n, (title, body)) in topics.iter().enumerate() {
                    let column = &mut columns[n % 2];
                    egui::Frame::none()
                        .fill(CARD)
                        .stroke(Stroke::new(1.0_f32, LINE))
                        .rounding(9.0)
                        .inner_margin(egui::Margin::same(11.0))
                        .show(column, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (badge, _) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::hover());
                                ui.painter().circle_filled(badge.center(), 11.0, ACCENT_SOFT);
                                ui.painter().text(badge.center(), Align2::CENTER_CENTER, format!("{}", n + 1), FontId::new(10.0, mono()), ACCENT_TEXT);
                                ui.add_space(2.0);
                                ui.label(RichText::new(*title).family(bold()).size(12.5).color(TEXT));
                            });
                            ui.add_space(3.0);
                            ui.add(egui::Label::new(RichText::new(body).size(12.0).color(MUTED)).wrap());
                        });
                    column.add_space(8.0);
                }
            });
        });
    }

    fn before_close(&mut self, ctx: &egui::Context) {
        let risky = (self.dirty && !self.is_empty()) || self.job.is_some();
        if ctx.input(|i| i.viewport().close_requested()) && risky && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_close = true;
        }
        if !self.confirm_close {
            return;
        }
        let exporting = self.job.is_some();
        let (title, body) = match exporting {
            true => ("Se está exportando el video", "Si cerrás ahora, se cancela la exportación."),
            false => ("¿Cerrar sin exportar?", "Tenés cambios en la línea de tiempo que todavía no exportaste. Si cerrás, se pierden."),
        };
        let mut choice = None;
        let outside = modal(ctx, "close", title, "", 480.0, |ui| {
            modal_body(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(body).color(MUTED)).wrap());
            });
            modal_footer(ui, |ui| {
                if button_sized(ui, "Seguir editando", Kind::Secondary, egui::vec2(0.0, 38.0)).clicked() {
                    choice = Some(CloseChoice::KeepEditing);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !exporting && button_sized(ui, "Exportar", Kind::Primary, egui::vec2(120.0, 38.0)).clicked() {
                        choice = Some(CloseChoice::Export);
                    }
                    if button_sized(ui, "Cerrar sin exportar", Kind::Danger, egui::vec2(0.0, 38.0)).clicked() {
                        choice = Some(CloseChoice::Discard);
                    }
                });
            });
        });

        let choice = choice.unwrap_or(CloseChoice::KeepEditing);
        let _ = outside;
        match choice {
            CloseChoice::KeepEditing => self.confirm_close = false,
            CloseChoice::Discard => {
                if let Some(job) = &self.job {
                    job.progress.cancel.store(true, Ordering::Relaxed);
                }
                self.allow_close = true;
                self.confirm_close = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            CloseChoice::Export => {
                self.confirm_close = false;
                self.export();
            }
        }
    }

    fn dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if dropped.iter().any(|path| path.is_file() && library::is_video(path)) {
            self.dropped_pending = None;
        }
        if dropped.is_empty() {
            let hovering = ctx.input(|i| i.raw.hovered_files.iter().filter_map(|file| file.path.clone()).collect::<Vec<PathBuf>>());
            let now = ctx.input(|i| i.time);
            if !hovering.is_empty() {
                self.dropped_pending = Some(hovering);
                self.drop_seen_at = now;
            } else if let Some(files) = self.dropped_pending.clone() {

                let inside = ctx.input(|i| i.pointer.latest_pos()).is_some_and(|at| ctx.screen_rect().shrink(4.0).contains(at));
                if !inside || left_down() {
                    self.dropped_pending = None;
                } else if now - self.drop_seen_at >= DROP_WAIT {
                    self.dropped_pending = None;
                    let at = ctx.input(|i| i.pointer.latest_pos());
                    self.drop_files(files, at);
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_millis(60));
                }
            }
        }
        if !dropped.is_empty() {
            let at = ctx.input(|i| i.pointer.latest_pos());
            self.drop_files(dropped, at);
        }
        let hovering: Vec<PathBuf> = ctx.input(|i| i.raw.hovered_files.iter().filter_map(|file| file.path.clone()).collect());

        let speed = if hovering.is_empty() { T_FADE * 2.0 / 3.0 } else { T_FADE };
        let alpha = ctx.animate_bool_with_time_and_easing(egui::Id::new("drop"), !hovering.is_empty(), speed, ease_out);
        if alpha <= 0.0 {
            return;
        }

        let over = self.drop_lane.as_ref().is_some_and(|lane| ctx.input(|i| i.pointer.hover_pos()).is_some_and(|at| lane.rows.iter().any(|(_, row)| row.contains(at.y))));
        let screen = ctx.screen_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop")));
        if !over {
            painter.rect_filled(screen, 0.0, SCRIM.gamma_multiply(alpha));
        }
        painter.rect_stroke(screen.shrink(24.0), 16.0, Stroke::new(2.0_f32, WHITE.gamma_multiply(alpha)));
        if !over {
            painter.text(screen.center(), Align2::CENTER_CENTER, "Arrastrá videos acá", FontId::proportional(24.0), WHITE.gamma_multiply(alpha));

            let warning = unusable(&hovering);
            if !warning.is_empty() {
                painter.text(screen.center() + egui::vec2(0.0, 26.0), Align2::CENTER_CENTER, warning, FontId::proportional(13.0), WARN.gamma_multiply(alpha));
            }
        }
    }

    fn drop_files(&mut self, files: Vec<PathBuf>, at: Option<egui::Pos2>) {
        let landing = at.zip(self.drop_lane.clone()).and_then(|(at, lane)| {
            let &(track, _) = lane.rows.iter().find(|(_, row)| row.contains(at.y))?;
            let time = ((at.x - lane.x0) / lane.pps * 1e7) as i64;
            Some((track, self.snap_drop(time, lane.pps)))
        });
        let Some((track, mut start)) = landing else {
            self.import(files, true);
            return;
        };
        let before = self.snapshot();
        for file in &files {
            let Some(info) = self.loader.probe(file) else { continue };
            self.add_to_timeline_at(file, track, start);
            start += info.duration.max(1);
        }
        self.record_added(before);

        self.import(files, false);
    }

    pub(super) fn snap_drop(&self, at: i64, pps: f32) -> i64 {
        let at = at.max(0);
        if !self.prefs.magnet || pps <= 0.0 {
            return at;
        }
        let limit = (panels::SNAP / pps * 1e7) as i64;
        self.snap_points(&[])
            .into_iter()
            .filter(|point| (point - at).abs() <= limit)
            .min_by_key(|point| (point - at).abs())
            .unwrap_or(at)
            .max(0)
    }
}

fn forget_panel_size(ctx: &egui::Context, id: &str) {
    ctx.data_mut(|data| data.remove::<egui::containers::panel::PanelState>(egui::Id::new(id)));
}

fn follow_panel_size(ctx: &egui::Context, id: &str, size: &mut f32, shown: f32) -> bool {

    let Some(border) = ctx.read_response(egui::Id::new(id).with("__resize")) else { return false };
    if border.dragged() || border.drag_stopped() {
        *size = shown;
    }
    border.drag_stopped()
}

fn usable_drop(path: &std::path::Path) -> bool {
    path.is_file() && library::is_video(path)
}

fn unusable(files: &[PathBuf]) -> String {
    let bad: Vec<String> = files
        .iter()
        .filter(|path| !usable_drop(path))
        .filter_map(|path| path.file_name().map(|name| name.to_string_lossy().into_owned()))
        .collect();
    match bad.len() {
        0 => String::new(),
        1 if files.len() == 1 => format!("«{}» no es un video", bad[0]),
        1 => format!("«{}» no se puede usar", bad[0]),
        2 => format!("«{}» y «{}» no se pueden usar", bad[0], bad[1]),
        many => format!("«{}» y {} más no se pueden usar", bad[0], many - 1),
    }
}
