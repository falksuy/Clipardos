use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, Layout, Margin, RichText, ScrollArea, Stroke};

use super::autostart;
use crate::config::{self, CaptureMode, Config, EncoderChoice, RateControl, SoundKind};
use crate::i18n::{t, tf};
use crate::log;
use crate::record::audio;
use crate::record::screen;
use crate::updater::{current_version, open_release_url, open_url, UpdateState, Updater};

static FRAMES_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

pub fn mark_start() {
    let _ = START.set(Instant::now());
}

fn since_start() -> u128 {
    START.get().map_or(0, |start| start.elapsed().as_millis())
}

pub static HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub static HIDE_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub static CONTEXT: std::sync::OnceLock<egui::Context> = std::sync::OnceLock::new();

pub fn wake(ctx: &egui::Context) {
    if HIDDEN.load(std::sync::atomic::Ordering::Relaxed) || HIDE_REQUESTED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    ctx.request_repaint();
}

use crate::ui_kit::{sound, theme};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Keys,
    General,
    Editor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HotkeySlot {
    Save,
    Record,
    PauseRecord,
    StopRecord,
    Buffer,
    Mic,
}

impl HotkeySlot {
    const ALL: [HotkeySlot; 6] = [
        HotkeySlot::Save,
        HotkeySlot::Record,
        HotkeySlot::PauseRecord,
        HotkeySlot::StopRecord,
        HotkeySlot::Buffer,
        HotkeySlot::Mic,
    ];

    fn label(self) -> &'static str {
        match self {
            HotkeySlot::Save => "Guardar clip",
            HotkeySlot::Record => "Grabar a archivo",
            HotkeySlot::PauseRecord => "Pausar o reanudar",
            HotkeySlot::StopRecord => "Detener la grabación",
            HotkeySlot::Buffer => "Activar o detener el buffer",
            HotkeySlot::Mic => "Silenciar micrófono",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            HotkeySlot::Save => "Guarda los últimos segundos sin cortar el juego.",
            HotkeySlot::Record => "Empieza o termina una grabación a archivo.",
            HotkeySlot::PauseRecord => "Para la grabación sin cerrar el archivo; la reanuda después.",
            HotkeySlot::StopRecord => "Cierra el archivo actual sin empezar otro.",
            HotkeySlot::Buffer => "Prende o apaga la grabación en segundo plano.",
            HotkeySlot::Mic => "Silencia y vuelve a abrir el micrófono.",
        }
    }
}

pub struct ClipardosApp {
    cfg: Config,
    last: Config,
    quitting: bool,
    pub visible: bool,

    hidden: bool,
    hide_at: Option<std::time::Instant>,
    page: Page,
    status: String,
    status_color: Color32,
    game: Option<String>,

    state: crate::app::host::State,
    state_at: Option<Instant>,

    recording: bool,

    recording_paused: bool,

    problem: String,

    levels: [u8; 3],

    levels_shown: [f32; 3],

    recording_at: u64,
    changed: bool,
    devices: Vec<(String, String)>,

    outs: Vec<(String, String)>,
    devices_at: Instant,
    devices_bg_rx: Option<Receiver<(Vec<(String, String)>, Vec<(String, String)>)>>,
    screens: Vec<screen::Screen>,
    screens_at: Instant,
    screens_bg_rx: Option<Receiver<Vec<screen::Screen>>>,
    windows: Vec<screen::WindowInfo>,
    windows_at: Instant,
    clips: Vec<PathBuf>,
    clips_at: Instant,
    clips_bg_rx: Option<Receiver<Vec<PathBuf>>>,
    selected_clip: Option<PathBuf>,
    toast: Option<(String, Instant)>,

    editor: Option<crate::editor::EditorApp>,

    capturing: Option<HotkeySlot>,

    hotkey_note: Option<(String, bool)>,
    hotkey_suspend_at: Option<Instant>,
    capture_hook: Option<crate::app::keys::CaptureHook>,

    hotkey_status: Vec<(usize, String, bool)>,
    hotkey_status_at: Option<Instant>,

    maximized: bool,

    github_icon: Option<(egui::TextureHandle, usize)>,
    updater: Updater,
    disk_mtime: Option<std::time::SystemTime>,
    config_sync_at: Instant,
    ctx: egui::Context,
}

impl ClipardosApp {
    pub fn new(cc: &eframe::CreationContext<'_>, page: &str) -> Self {
        theme::setup(&cc.egui_ctx);
        let _ = config::ensure_dirs();
        let cfg = Config::load();
        let disk_mtime = config::config_mtime();
        log::set_enabled(cfg.logging);
        autostart::set(cfg.start_with_windows);

        let last = cfg.clone();
        let visible = true;
        let (dev_tx, dev_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = dev_tx.send((audio::capture_devices(), audio::render_devices()));
        });
        let (scr_tx, scr_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = scr_tx.send(screen::all());
        });
        let app = Self {
            cfg,
            last,
            quitting: false,
            visible,
            hidden: false,
            hide_at: None,
            page: match page {
                "atajos" => Page::Keys,
                "general" => Page::General,
                _ => Page::Home,
            },
            status: "Grabando".into(),
            status_color: theme::WARN,
            game: None,
            state: crate::app::host::State::default(),
            state_at: None,
            recording: false,
            recording_paused: false,
            problem: String::new(),
            levels: [0; 3],
            levels_shown: [0.0; 3],
            recording_at: 0,
            changed: false,
            devices: Vec::new(),
            outs: Vec::new(),
            devices_at: Instant::now(),
            devices_bg_rx: Some(dev_rx),
            screens: Vec::new(),
            screens_at: Instant::now(),
            screens_bg_rx: Some(scr_rx),
            windows: Vec::new(),
            windows_at: Instant::now() - Duration::from_secs(60),
            clips: Vec::new(),
            clips_at: Instant::now() - Duration::from_secs(60),
            clips_bg_rx: None,
            selected_clip: None,
            toast: None,
            editor: None,
            capturing: None,
            hotkey_note: None,
            hotkey_suspend_at: None,
            capture_hook: None,
            hotkey_status: Vec::new(),
            hotkey_status_at: None,
            maximized: false,
            github_icon: None,
            updater: Updater::new(cc.egui_ctx.clone()),
            disk_mtime,
            config_sync_at: Instant::now(),
            ctx: cc.egui_ctx.clone(),
        };
        let _ = CONTEXT.set(cc.egui_ctx.clone());
        let mut app = app;
        app.updater.check_now();
        log::log(&format!("ventana: app lista a los {} ms", since_start()));
        app
    }

    fn save_clip(&mut self) {
        if !self.grabadora_viva() {
            return;
        }
        crate::app::mode::post_tray(crate::app::tray::WM_SAVE, 0);
        self.toast = Some(("Guardando el clip...".into(), Instant::now()));
    }

    fn toggle_buffer(&mut self) {
        if !self.grabadora_viva() {
            return;
        }

        crate::app::mode::post_tray(crate::app::tray::WM_TOGGLE, 0);
        self.status = if self.state.running { t("Parando la grabadora").into() } else { t("Arrancando la grabadora").into() };
        self.status_color = theme::WARN;
    }

    fn grabadora_viva(&mut self) -> bool {
        if crate::app::host::running() {
            return true;
        }
        self.toast = Some(("La grabadora no está abierta.".into(), Instant::now()));
        false
    }

    fn toggle_recording(&mut self) {
        if self.grabadora_viva() {
            crate::app::mode::post_tray(crate::app::tray::WM_RECORD, 0);
        }
    }

    fn toggle_recording_pause(&mut self) {
        if self.grabadora_viva() {
            crate::app::mode::post_tray(crate::app::tray::WM_PAUSE_RECORD, 0);
        }
    }

    fn did_hide(&mut self, ctx: &egui::Context) {
        self.end_hotkey_capture();
        self.visible = false;
        self.hidden = true;
        self.hide_at = Some(Instant::now());
        self.toast = None;

        HIDDEN.store(true, std::sync::atomic::Ordering::Relaxed);
        ctx.request_repaint();
        if let Some(editor) = self.editor.as_mut() {
            editor.on_hide();
        }

        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(250));
            crate::ui_kit::window::trim_memory();
            std::thread::sleep(Duration::from_millis(750));
            crate::ui_kit::window::trim_memory();
        });
    }

    fn ensure_visible(&mut self, ctx: &egui::Context) -> bool {
        if !self.hidden {
            return true;
        }

        if self.hide_at.is_some_and(|at| at.elapsed() < Duration::from_millis(400)) {
            ctx.request_repaint_after(Duration::from_millis(400));
            return false;
        }

        if !crate::ui_kit::window::is_visible(crate::ui_kit::window::TITLE) {
            return false;
        }
        self.hidden = false;
        self.hide_at = None;
        self.visible = true;
        HIDDEN.store(false, std::sync::atomic::Ordering::Relaxed);

        self.devices_at = Instant::now() - Duration::from_secs(60);
        self.screens_at = Instant::now() - Duration::from_secs(60);
        self.windows_at = Instant::now() - Duration::from_secs(60);
        self.clips_at = Instant::now() - Duration::from_secs(60);
        self.sync_external_config();
        self.config_sync_at = Instant::now();
        if self.updater.last_check.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
            self.updater.check_now();
        }
        crate::ui_kit::window::raise_window(crate::ui_kit::window::TITLE);
        ctx.request_repaint();
        true
    }

    fn begin_update_restart(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        crate::ui_kit::window::CLOSE_TO_TRAY.store(false, std::sync::atomic::Ordering::Relaxed);
        crate::app::mode::Window::Editor.close();
        if crate::app::host::running() {
            crate::app::mode::post_tray(crate::app::tray::WM_EXIT, 0);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn poll(&mut self, ctx: &egui::Context) {

        if self.state_at.is_none_or(|at| at.elapsed() > Duration::from_millis(100)) {
            self.state_at = Some(Instant::now());
            self.state = crate::app::host::read_state();
            self.levels = self.state.running.then(crate::app::host::read_levels).unwrap_or([0; 3]);
        }
        let state = self.state.clone();
        let (grabando, juego, estado) = (state.running, state.game.clone(), state.status.clone());
        self.recording = state.recording;
        self.recording_paused = state.recording_paused;
        self.recording_at = state.recording_at;
        self.problem = state.problem.clone();

        self.levels_shown.iter_mut().zip(self.levels).for_each(|(shown, level)| {
            *shown = (level as f32).max(*shown * 0.86);
        });

        if self.updater.poll() {
            self.begin_update_restart(ctx);
            return;
        }
        if self.config_sync_at.elapsed() >= Duration::from_secs(1) {
            self.config_sync_at = Instant::now();
            self.sync_external_config();
        }
        if matches!(self.updater.state, UpdateState::Downloading(_) | UpdateState::Installing(_)) {
            ctx.request_repaint_after(Duration::from_millis(120));
        }

        if !HIDDEN.load(std::sync::atomic::Ordering::Relaxed) {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if self.recording || self.levels_shown.iter().any(|level| *level > 1.0) {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.game = if juego.is_empty() { None } else { Some(juego) };

        if self.page == Page::Keys && self.capturing.is_none() && self.hotkey_status_at.is_none_or(|at| at.elapsed() > Duration::from_millis(700)) {
            self.hotkey_status = crate::app::keys::status();
            self.hotkey_status_at = Some(Instant::now());
            ctx.request_repaint_after(Duration::from_millis(700));
        }
        if crate::app::mode::find_tray().is_some() {
            self.status = if estado.is_empty() { t("Grabando").to_string() } else { crate::i18n::estado(&estado) };
            self.status_color = if grabando { theme::GOOD } else { theme::MUTED };
        } else {
            self.status = t("Grabadora detenida").into();
            self.status_color = theme::MUTED;
        }
        if self.visible {
            if self.toast.as_ref().is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(5)) {
                self.toast = None;
            }
            if let Some(rx) = &self.devices_bg_rx {
                if let Ok((mics, outs)) = rx.try_recv() {
                    self.devices = mics;
                    self.outs = outs;
                    self.devices_bg_rx = None;
                }
            }
            if let Some(rx) = &self.screens_bg_rx {
                if let Ok(scrs) = rx.try_recv() {
                    self.screens = scrs;
                    self.screens_bg_rx = None;
                }
            }

            if self.devices_at.elapsed() > Duration::from_secs(60) && self.devices_bg_rx.is_none() {
                let (dev_tx, dev_rx) = mpsc::channel();
                self.devices_bg_rx = Some(dev_rx);
                std::thread::spawn(move || {
                    let _ = dev_tx.send((audio::capture_devices(), audio::render_devices()));
                });
                self.devices_at = Instant::now();
            }

            if self.page == Page::Home {
                if self.screens_at.elapsed() > Duration::from_secs(60) && self.screens_bg_rx.is_none() {
                    let (scr_tx, scr_rx) = mpsc::channel();
                    self.screens_bg_rx = Some(scr_rx);
                    std::thread::spawn(move || {
                        let _ = scr_tx.send(screen::all());
                    });
                    self.screens_at = Instant::now();
                }
                if self.cfg.capture_mode == CaptureMode::Window && self.windows_at.elapsed() > Duration::from_secs(10) {
                    let t = Instant::now();
                    self.windows = screen::windows();
                    if t.elapsed().as_millis() > 25 {
                        log::log(&format!("ventana: ventanas en {} ms", t.elapsed().as_millis()));
                    }
                    self.windows_at = Instant::now();
                }
            }
            if let Some(rx) = &self.clips_bg_rx {
                if let Ok(result) = rx.try_recv() {
                    self.clips = result;
                    if self.selected_clip.as_ref().is_some_and(|p| !p.exists()) {
                        self.selected_clip = None;
                    }
                    self.clips_bg_rx = None;
                }
            }
            if self.clips_at.elapsed() > Duration::from_secs(15) && self.clips_bg_rx.is_none() {
                let dir = self.cfg.output_dir.clone();
                let (tx, rx) = mpsc::channel();
                self.clips_bg_rx = Some(rx);
                std::thread::spawn(move || {
                    let _ = tx.send(read_clips(&dir));
                });
                self.clips_at = Instant::now();
            }
        }
    }

    fn commit_config(&mut self) {
        let autostart_changed = self.cfg.start_with_windows != self.last.start_with_windows;
        self.cfg.normalize();
        self.cfg.save();
        self.disk_mtime = config::config_mtime();
        crate::app::mode::post_tray(crate::app::tray::WM_RELOAD, 0);
        if autostart_changed {
            autostart::set(self.cfg.start_with_windows);
        }
        log::set_enabled(self.cfg.logging);
        self.last = self.cfg.clone();
        self.changed = false;
    }

    fn sync_external_config(&mut self) {
        if self.changed || self.cfg != self.last || self.capturing.is_some() {
            return;
        }
        let current_mtime = config::config_mtime();
        if current_mtime.is_none() || current_mtime == self.disk_mtime {
            return;
        }
        self.disk_mtime = current_mtime;
        let fresh = Config::load();
        let _ = apply_external_reload(&mut self.cfg, &mut self.last, self.changed, fresh);
    }

    fn finish_frame(&mut self) {
        if self.changed || self.cfg != self.last {
            self.commit_config();
        }
    }

    fn top_bar(&mut self, ctx: &egui::Context) {
        let mut open_editor = false;
        let mut open_folder_now = false;
        egui::TopBottomPanel::top("barra")
            .exact_height(66.0)
            .frame(egui::Frame::none().fill(theme::BG))
            .show(ctx, |ui| {
                ui.painter().hline(ui.max_rect().x_range(), ui.max_rect().bottom() - 0.5, Stroke::new(1.0_f32, theme::LINE));
                egui::Frame::none().inner_margin(Margin::symmetric(22.0, 0.0)).show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        theme::app_icon(ui, 40.0);
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.label(RichText::new("Clip").family(theme::bold()).size(19.0).color(theme::TEXT));
                            ui.label(RichText::new("ardos").family(theme::bold()).size(19.0).color(theme::ACCENT));
                        });
                        ui.add_space(26.0);
                        for (page, label) in [(Page::Home, "Inicio"), (Page::Keys, "Atajos"), (Page::General, "General"), (Page::Editor, "Editor")] {
                            if theme::tab(ui, label, self.page == page).clicked() {
                                if page == Page::Editor {
                                    open_editor = true;
                                } else {
                                    self.page = page;
                                }
                            }
                            ui.add_space(2.0);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::icon_only_button(ui, theme::Glyph::Folder, theme::Kind::Ghost, "Ir a la carpeta de clips").clicked() {
                                open_folder_now = true;
                            }
                            ui.add_space(10.0);
                            egui::Frame::none()
                                .fill(theme::CARD)
                                .stroke(Stroke::new(1.0_f32, theme::LINE))
                                .rounding(16.0)
                                .inner_margin(Margin::symmetric(12.0, 6.0))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        theme::dot(ui, self.status_color);
                                        ui.label(RichText::new(&self.status).size(12.0).color(theme::TEXT));
                                    });
                                });
                        });
                    });
                });
            });
        if open_editor {
            self.open_editor();
        }
        if open_folder_now {
            open_folder(&self.cfg.output_dir);
        }
    }

    fn github_icon(&mut self, ctx: &egui::Context, px: usize) -> egui::TextureHandle {
        if let Some((icon, side)) = &self.github_icon {
            if *side == px {
                return icon.clone();
            }
        }
        let texture = load_github(ctx, px).unwrap_or_else(|| ctx.load_texture("github", egui::ColorImage::example(), egui::TextureOptions::NEAREST));
        self.github_icon = Some((texture.clone(), px));
        texture
    }

    fn footer(&mut self, ctx: &egui::Context) {
        let mut quit = false;
        let mut open_folder_now = false;
        let grabando = self.state.running;
        egui::TopBottomPanel::bottom("pie")
            .exact_height(32.0)
            .frame(egui::Frame::none().fill(theme::CARD))
            .show(ctx, |ui| {
                ui.painter().hline(ui.max_rect().x_range(), ui.max_rect().top() + 0.5, Stroke::new(1.0_f32, theme::LINE));
                egui::Frame::none().inner_margin(Margin::symmetric(22.0, 0.0)).show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        theme::dot(ui, if grabando { theme::GOOD } else { theme::WARN });
                        ui.label(RichText::new(if grabando { t("Buffer activo") } else { t("Buffer en pausa") }).size(11.5).color(theme::MUTED));
                        ui.add_space(6.0);
                        ui.label(RichText::new(tf("·  {} s en {}", &[&self.cfg.real_seconds().to_string(), if self.cfg.buffer_disk { t("disco") } else { t("memoria") }])).size(11.5).color(theme::MUTED));
                        ui.add_space(18.0);
                        for (key, what) in [
                            (&self.cfg.hotkey_save, "guardar"),
                            (&self.cfg.hotkey_record, "grabar"),
                            (&self.cfg.hotkey_pause_record, "pausar"),
                            (&self.cfg.hotkey_stop_record, "detener"),
                            (&self.cfg.hotkey_buffer, "buffer"),
                            (&self.cfg.hotkey_mic, "micrófono"),
                        ] {
                            if key.trim().is_empty() {
                                continue;
                            }
                            ui.label(RichText::new(hotkey_pretty(key)).size(11.0).color(theme::TEXT));
                            ui.label(RichText::new(t(what)).size(11.0).color(theme::MUTED));
                            ui.add_space(10.0);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {

                            ui.spacing_mut().item_spacing.x = 4.0;
                            if theme::icon_button(ui, theme::Glyph::Power, "Salir", theme::Kind::Danger, egui::vec2(0.0, 24.0)).clicked() {
                                quit = true;
                            }
                            if theme::icon_button(ui, theme::Glyph::Folder, "Carpeta", theme::Kind::Ghost, egui::vec2(0.0, 24.0)).clicked() {
                                open_folder_now = true;
                            }

                            let escala = ctx.pixels_per_point();
                            let px = (GITHUB_SIDE * escala).round().max(8.0) as usize;
                            let icon = self.github_icon(ctx, px);
                            if theme::image_button(ui, &icon, px as f32 / escala, Some(theme::TEXT), "@Falks", theme::Kind::Ghost, egui::vec2(0.0, 24.0))
                                .on_hover_text("github.com/falksuy")
                                .clicked()
                            {
                                open_url(GITHUB);
                            }
                        });
                    });
                });
            });
        if open_folder_now {
            open_folder(&self.cfg.output_dir);
        }
        if quit {

            self.quitting = true;
            crate::app::mode::post_tray(crate::app::tray::WM_EXIT, 0);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn open_editor(&mut self) {
        if self.editor.is_none() {
            self.editor = Some(crate::editor::EditorApp::new(self.ctx.clone(), None));
        }
        self.page = Page::Editor;
    }
}

impl eframe::App for ClipardosApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {

        let frame = FRAMES_SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if frame == 0 {
            log::log(&format!("ventana: primer cuadro a los {} ms", since_start()));
        }

        if frame == 0 || frame == 3 {
            crate::ui_kit::window::raise_window(crate::ui_kit::window::TITLE);
        }

        crate::ui_kit::window::maximize_once(ctx, &mut self.maximized, crate::ui_kit::window::TITLE);

        if frame < 12 {
            ctx.request_repaint();
        }

        crate::ui_kit::window::guard_close(crate::ui_kit::window::TITLE);
        crate::ui_kit::window::CLOSE_TO_TRAY.store(self.cfg.close_to_tray, std::sync::atomic::Ordering::Relaxed);
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            let host_vivo = crate::app::host::running();

            if self.cfg.close_to_tray && host_vivo {
                self.end_hotkey_capture();
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.visible = false;
                self.hidden = true;
                self.hide_at = Some(Instant::now());
                HIDDEN.store(true, std::sync::atomic::Ordering::Relaxed);
                self.toast = None;
                crate::ui_kit::window::hide_soon(crate::ui_kit::window::TITLE);
            } else {

                self.quitting = true;
                if host_vivo {
                    crate::app::mode::post_tray(crate::app::tray::WM_EXIT, 0);
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }

        if HIDE_REQUESTED.swap(false, std::sync::atomic::Ordering::Relaxed) {
            self.did_hide(ctx);

            crate::ui_kit::window::hide_soon(crate::ui_kit::window::TITLE);
            return;
        }
        if !self.ensure_visible(ctx) {
            return;
        }

        if self.capturing.is_some() && self.page != Page::Keys {
            self.end_hotkey_capture();
        }
        if let Some(hook) = self.capture_hook.as_ref() {
            hook.set_focused(ctx.input(|i| i.focused));
        }
        self.capture_hotkey(ctx);
        self.poll(ctx);
        if self.page == Page::Editor {
            if self.editor.is_none() {
                self.open_editor();
            }

            egui::CentralPanel::default()
                .frame(egui::Frame::none().fill(theme::BG))
                .show(ctx, |ui| {
                    if let Some(editor) = self.editor.as_mut() {
                        editor.section(ui);
                    }
                });
            if self.editor.as_mut().is_some_and(|editor| editor.take_back()) {
                self.page = Page::Home;
            }
            self.finish_frame();
            return;
        }
        self.top_bar(ctx);
        self.footer(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(theme::BG).inner_margin(Margin::symmetric(22.0, 18.0)))
            .show(ctx, |ui| {

                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                    .show(ui, |ui| {
                    theme::centered(ui, 1120.0, |ui| {
                        self.update_banner(ui);
                        match self.page {
                            Page::Home => self.home(ui),
                            Page::Keys => self.keys_page(ui),
                            Page::General => self.general_page(ui),
                            Page::Editor => {}
                        }
                    });
                });
            });
        if let Some((text, at)) = &self.toast {
            if at.elapsed() < Duration::from_secs(5) {
                egui::Area::new(egui::Id::new("toast"))
                    .anchor(egui::Align2::RIGHT_BOTTOM, [-18.0, -18.0])
                    .show(ctx, |ui| {
                        egui::Frame::none().fill(theme::CARD).stroke(Stroke::new(1.0_f32, theme::LINE)).rounding(8.0).inner_margin(Margin::symmetric(14.0, 10.0)).show(ui, |ui| {
                            ui.label(RichText::new(text).size(13.0).color(theme::TEXT));
                        });
                    });
            }
        }
        self.finish_frame();
        if self.toast.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }
}

impl ClipardosApp {
    fn home(&mut self, ui: &mut egui::Ui) {
        let game = t(&self.game.clone().unwrap_or_else(|| "Escritorio".into())).to_string();
        let running = self.state.running;
        let devices = self.devices.clone();
        let outs = self.outs.clone();
        let screens = self.screens.clone();
        let windows = self.windows.clone();
        let mut refresh_devices = false;
        let mut start_stop = false;
        let mut save_now = false;
        let mut record_now = false;
        let mut pause_now = false;
        let mut go_keys = false;
        let recording = self.recording;
        let recording_paused = self.recording_paused;

        let elapsed = if recording && self.recording_at > 0 {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            theme::fmt_clock(now.saturating_sub(self.recording_at))
        } else {
            "0:00".to_string()
        };

        let native = screens
            .iter()
            .find(|s| s.name == self.cfg.monitor_device)
            .or_else(|| screens.first())
            .map(|s| s.size())
            .unwrap_or((1920, 1080));
        let (vw, vh) = self.cfg.video_size(native);
        let estado = if running { self.status.clone() } else { t("Grabadora en pausa").to_string() };
        let sonido = {
            let mut partes: Vec<&str> = Vec::new();
            if self.cfg.game_audio {
                partes.push(t("Juego"));
            }
            if self.cfg.desktop_audio {
                partes.push(t("Sistema"));
            }
            if self.cfg.mic_audio {
                partes.push(t("Micrófono"));
            }
            if partes.is_empty() {
                t("Sin sonido").to_string()
            } else {
                partes.join(" · ")
            }
        };
        let fuente = match self.cfg.capture_mode {
            CaptureMode::Screen => {
                let name = screens
                    .iter()
                    .find(|s| s.name == self.cfg.monitor_device)
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| "Monitor principal".into());
                tf("Pantalla · {}", &[&name])
            }
            CaptureMode::Window => {
                if self.cfg.window_title.is_empty() {
                    t("Ventana · sin elegir").to_string()
                } else {
                    tf("Ventana · {}", &[&self.cfg.window_title])
                }
            }
            CaptureMode::GamesOnly => t("Solo juegos").to_string(),
        };

        ui.horizontal_top(|ui| {
            let gap = 14.0;
            let right_w = 292.0;
            let left_w = (ui.available_width() - right_w - gap - ui.spacing().item_spacing.x).max(320.0);
            ui.allocate_ui_with_layout(egui::vec2(left_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(left_w);
                theme::hero_card(ui, |ui| {
                    ui.horizontal_top(|ui| {

                        theme::ring(
                            ui,
                            104.0,
                            if running { 1.0 } else { 0.0 },
                            &format!("{}", self.cfg.real_seconds()),
                            t("segundos"),
                            theme::WHITE,
                        );
                        ui.add_space(18.0);
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                theme::dot(ui, self.status_color);
                                ui.label(RichText::new(&estado).size(12.5).color(theme::MUTED));
                            });
                            ui.add_space(5.0);
                            theme::ensure_fonts(ui.ctx(), &[game.as_str()]);
                            ui.label(RichText::new(&game).family(theme::bold()).size(25.0).color(theme::TEXT));
                            ui.add_space(3.0);
                            ui.label(RichText::new(format!("{vw} × {vh}  ·  {} fps", self.cfg.fps)).size(12.5).color(theme::MUTED));
                            ui.add_space(16.0);
                            ui.horizontal(|ui| {
                                if theme::button(ui, "Guardar clip", theme::Kind::Primary).clicked() {
                                    save_now = true;
                                }
                                if theme::button(ui, if running { "Detener" } else { "Reanudar" }, theme::Kind::Secondary).clicked() {
                                    start_stop = true;
                                }
                                if theme::button(ui, if recording { "Parar grabación" } else { "Grabar" }, theme::Kind::Secondary).clicked() {
                                    record_now = true;
                                }
                                if recording {
                                    if theme::button(ui, if recording_paused { "Reanudar grabación" } else { "Pausar grabación" }, theme::Kind::Secondary).clicked() {
                                        pause_now = true;
                                    }
                                    ui.add_space(4.0);
                                    if recording_paused {
                                        theme::dot(ui, theme::WARN);
                                        ui.label(RichText::new(t("EN PAUSA")).size(12.5).color(theme::WARN));
                                    } else {
                                        theme::dot(ui, theme::DANGER);
                                        ui.label(RichText::new(format!("REC  {}", elapsed)).size(12.5).color(theme::DANGER));
                                    }
                                }
                                ui.add_space(6.0);
                                if theme::chip(ui, &hotkey_pretty(&self.cfg.hotkey_save))
                                    .on_hover_text(t("Cambiar el atajo"))
                                    .clicked()
                                {
                                    go_keys = true;
                                }
                            });

                            if !self.problem.is_empty() {
                                ui.add_space(12.0);
                                ui.horizontal_top(|ui| {
                                    theme::dot(ui, theme::WARN);
                                    ui.add(egui::Label::new(RichText::new(self.problem.clone()).size(12.0).color(theme::WARN)).wrap());
                                });
                            }
                        });
                    });
                });
            });
            ui.add_space(gap);
            ui.allocate_ui_with_layout(egui::vec2(right_w, 0.0), Layout::top_down(Align::Min), |ui| {
                ui.set_width(right_w);
                theme::panel(ui, "Ahora", |ui| {
                    theme::stat(ui, "Qué se captura", &fuente);
                    theme::stat(ui, "Calidad", &format!("{} Mb/s", self.cfg.bitrate_mbps));
                    theme::stat(ui, "Sonido", &sonido);
                    theme::stat(ui, if self.cfg.buffer_disk { "Búfer" } else { "Memoria" }, &if self.cfg.buffer_disk { t("En disco").to_string() } else { format!("{} MB", self.cfg.buffer_ram_mb) });
                });
            });
        });
        ui.add_space(14.0);

        {
            let cfg = &mut self.cfg;
            let screens = screens.clone();
            let windows = windows.clone();
            let gap = 18.0;
            theme::panel(ui, "Captura", |ui| {
                let full = ui.available_width();
                let half = ((full - gap) / 2.0).max(180.0);

                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(half, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(half);
                        theme::field(ui, "Duración del buffer", |ui| {
                            let w = ui.available_width() - 56.0;
                            ui.horizontal(|ui| {
                                ui.add_sized([w, 24.0], egui::Slider::new(&mut cfg.seconds, 5..=600).show_value(false));

                                let real = cfg.real_seconds();
                                let color = if real < cfg.seconds { theme::WARN } else { theme::MUTED };
                                ui.label(RichText::new(theme::fmt_secs(real)).size(12.5).color(color));
                            });

                            let real = cfg.real_seconds();
                            if real < cfg.seconds {
                                aviso(ui, tf("Entran {} con {} MB a {} Mb/s, así que el clip sale de ese largo. Subí la memoria o pasá el búfer a disco.", &[&theme::fmt_secs(real), &cfg.buffer_ram_mb.to_string(), &cfg.bitrate_mbps.to_string()]));
                            } else {
                                theme::hint(ui, 0.0, tf("Guarda hasta {} · {} a {} Mb/s", &[&theme::fmt_secs(real), &if cfg.buffer_disk { t("en disco").to_string() } else { tf("{} MB en memoria", &[&cfg.buffer_ram_mb.to_string()]) }, &cfg.bitrate_mbps.to_string()]));
                            }
                        });
                    });
                    ui.add_space(gap);
                    ui.allocate_ui_with_layout(egui::vec2(half, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(half);
                        theme::field(ui, "Resolución", |ui| {
                            theme::seg(
                                ui,
                                &mut cfg.resolution,
                                &[(0, "Nativa"), (1440, "1440p"), (1080, "1080p"), (720, "720p"), (1, "Otra")],
                            );
                        });
                    });
                });

                if cfg.resolution == 1 {
                    ui.horizontal(|ui| {
                        ui.add_space(half + gap);
                        ui.add(egui::DragValue::new(&mut cfg.custom_width).range(160..=7680).speed(2.0).prefix("ancho "));
                        ui.label(RichText::new("×").color(theme::MUTED));
                        ui.add(egui::DragValue::new(&mut cfg.custom_height).range(120..=4320).speed(2.0).prefix("alto "));
                        ui.label(RichText::new("px").size(12.5).color(theme::MUTED));
                    });
                }
                ui.add_space(8.0);

                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(half, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(half);
                        let rotulo = tf("Calidad · {} Mb/s", &[&cfg.bitrate_mbps.to_string()]);
                        theme::field(ui, &rotulo, |ui| {
                            let mut quality = if cfg.bitrate_mbps <= 11 { 0 } else if cfg.bitrate_mbps <= 25 { 1 } else { 2 };
                            if theme::seg(ui, &mut quality, &[(0, "Baja"), (1, "Media"), (2, "Alta")]) {
                                cfg.bitrate_mbps = [8, 16, 35][quality as usize];
                            }
                        });
                    });
                    ui.add_space(gap);
                    ui.allocate_ui_with_layout(egui::vec2(half, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(half);
                        theme::field(ui, "Qué se captura", |ui| {
                            theme::seg(
                                ui,
                                &mut cfg.capture_mode,
                                &[(CaptureMode::Screen, "Pantalla"), (CaptureMode::Window, "Ventana"), (CaptureMode::GamesOnly, "Solo juegos")],
                            );
                        });
                    });
                });
                ui.add_space(8.0);

                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(half, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(half);
                        theme::field(ui, "Cuadros por segundo", |ui| {
                            theme::seg(ui, &mut cfg.fps, &[(30, "30"), (60, "60"), (120, "120")]);
                        });
                    });
                    ui.add_space(gap);
                    ui.allocate_ui_with_layout(egui::vec2(half, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(half);
                        match cfg.capture_mode {
                            CaptureMode::Window => {
                                theme::field(ui, "Ventana", |ui| {
                                    let current = if cfg.window_title.is_empty() { "Elegí una ventana".to_string() } else { cfg.window_title.clone() };
                                    let w = ui.available_width() - 12.0;
                                    egui::ComboBox::from_id_salt("window").selected_text(current).width(w).show_ui(ui, |ui| {
                                        for win in &windows {
                                            if ui.selectable_label(cfg.window_handle == win.handle, &win.title).clicked() {
                                                cfg.window_handle = win.handle;
                                                cfg.window_title = win.title.clone();
                                            }
                                        }
                                    });
                                });
                            }
                            _ => {
                                theme::field(ui, "Pantalla", |ui| {
                                    let current = screens
                                        .iter()
                                        .find(|s| s.name == cfg.monitor_device)
                                        .map(|s| s.name.clone())
                                        .unwrap_or_else(|| "Monitor principal".into());
                                    let w = ui.available_width() - 12.0;
                                    egui::ComboBox::from_id_salt("monitor").selected_text(current).width(w).show_ui(ui, |ui| {
                                        ui.selectable_value(&mut cfg.monitor_device, String::new(), "Monitor principal");
                                        for s in &screens {
                                            ui.selectable_value(&mut cfg.monitor_device, s.name.clone(), &s.name);
                                        }
                                    });
                                });
                            }
                        }
                    });
                });
                ui.add_space(8.0);

                theme::field(ui, "Carpeta de clips", |ui| {
                    if fila_carpeta(ui, &cfg.output_dir) {
                        if let Some(dir) = rfd::FileDialog::new().set_directory(&cfg.output_dir).pick_folder() {
                            cfg.output_dir = dir;
                        }
                    }
                });
            });
        }
        ui.add_space(14.0);

        {
            let cfg = &mut self.cfg;
            let devices = devices.clone();
            let outs = outs.clone();
            theme::panel(ui, "Audio", |ui| {
                audio_row(ui, "Sonido del juego", &mut cfg.game_audio, &mut cfg.game_volume);
                theme::hint(ui, 168.0, "Solo el audio del juego: se captura del proceso y no del resto de la PC.");
                audio_row(ui, "Sonido del sistema", &mut cfg.desktop_audio, &mut cfg.desktop_volume);
                theme::hint(ui, 168.0, "Todo lo demás (Discord, música, navegador). El juego no se duplica.");
                ui.horizontal(|ui| {
                    theme::row_label(ui, "Salida", 132.0);
                    let current = outs
                        .iter()
                        .find(|(id, _)| id == &cfg.desktop_device)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| "Salida predeterminada".into());
                    egui::ComboBox::from_id_salt("desktop_out").selected_text(current).width(240.0).show_ui(ui, |ui| {
                        ui.selectable_value(&mut cfg.desktop_device, String::new(), "Salida predeterminada");
                        for (id, name) in &outs {
                            ui.selectable_value(&mut cfg.desktop_device, id.clone(), name);
                        }
                    });
                });
                theme::hint(ui, 168.0, "De dónde sale el sonido del sistema. El audio del juego va por proceso y no depende de esto.");
                mic_row(ui, &mut cfg.mic_audio, &mut cfg.mic_volume);
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    theme::row_label(ui, "Micrófono", 132.0);
                    let current = devices
                        .iter()
                        .find(|(id, _)| id == &cfg.mic_device)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| "Micrófono predeterminado".into());
                    egui::ComboBox::from_id_salt("mic").selected_text(current).width(240.0).show_ui(ui, |ui| {
                        ui.selectable_value(&mut cfg.mic_device, String::new(), "Micrófono predeterminado");
                        for (id, name) in &devices {
                            ui.selectable_value(&mut cfg.mic_device, id.clone(), name);
                        }
                    });
                    if theme::button(ui, "Actualizar", theme::Kind::Ghost).clicked() {
                        refresh_devices = true;
                    }
                });
            });
        }
        ui.add_space(14.0);

        if start_stop {
            self.toggle_buffer();
        }
        if save_now {
            self.save_clip();
        }
        if record_now {
            self.toggle_recording();
        }
        if pause_now {
            self.toggle_recording_pause();
        }
        if refresh_devices {
            self.devices_at = Instant::now() - Duration::from_secs(60);
        }
        if go_keys {
            self.page = Page::Keys;
        }
    }
}

impl ClipardosApp {
    fn keys_page(&mut self, ui: &mut egui::Ui) {
        let capturing = self.capturing;
        let status = self.hotkey_status.clone();
        let mut pick: Option<HotkeySlot> = None;
        let mut reset = false;
        let width = ui.available_width();
        let gap = 14.0;
        let tile_w = ((width - gap * 2.0) / 3.0).max(196.0);
        for (row_index, row) in HotkeySlot::ALL.chunks(3).enumerate() {
            if row_index > 0 {
                ui.add_space(12.0);
            }
            ui.horizontal_top(|ui| {
                for (column, slot) in row.iter().enumerate() {
                    if column > 0 {
                        ui.add_space(gap);
                    }
                    let slot = *slot;
                    let index = row_index * 3 + column;
                    let value = self.hotkey(slot).to_string();
                    let waiting = capturing == Some(slot);
                    let asignado = !value.trim().is_empty();
                    let ocupado = asignado && status.iter().any(|(id, _, ok)| *id == index + 1 && !*ok);
                    let text = if waiting {
                        "Apretá…".to_string()
                    } else if !asignado {
                        "Sin asignar".into()
                    } else {
                        hotkey_pretty(&value)
                    };
                    ui.allocate_ui_with_layout(egui::vec2(tile_w, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(tile_w);
                        egui::Frame::none()
                            .fill(theme::CARD)
                            .stroke(Stroke::new(1.0_f32, if waiting { theme::WHITE } else { theme::LINE }))
                            .rounding(12.0)
                            .inner_margin(Margin::symmetric(18.0, 16.0))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(t(slot.label()).to_uppercase()).size(10.5).color(theme::MUTED).extra_letter_spacing(1.1));
                                ui.add_space(12.0);
                                ui.vertical_centered(|ui| {
                                    if theme::keycap(ui, &text, waiting).on_hover_text(t("Clic para cambiarlo · Esc cancela")).clicked() {
                                        pick = Some(slot);
                                    }
                                });
                                ui.add_space(12.0);
                                ui.add(egui::Label::new(RichText::new(t(slot.hint())).size(11.5).color(theme::MUTED)).wrap());
                                if ocupado {
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        theme::dot(ui, theme::DANGER);
                                        ui.add(egui::Label::new(RichText::new(t("Lo usa otro programa")).size(11.5).color(theme::DANGER)).wrap());
                                    });
                                }
                            });
                    });
                }
            });
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let text = match (&self.hotkey_note, capturing) {
                (Some((note, is_error)), _) => {
                    RichText::new(note.clone()).size(12.5).color(if *is_error { theme::DANGER } else { theme::WARN })
                }
                (None, Some(_)) => RichText::new(t("Apretá la combinación nueva. Esc cancela.")).size(12.5).color(theme::TEXT),
                (None, None) => RichText::new(t(
                    "Tocá una tecla y apretá la combinación: se aplica en el acto, sin reiniciar. Si otro programa ya la está usando, Windows no se la da a Clipardos.",
                ))
                .size(12.5)
                .color(theme::MUTED),
            };
            ui.add(egui::Label::new(text).wrap());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, "Restablecer", theme::Kind::Ghost).clicked() {
                    reset = true;
                }
            });
        });
        if let Some(slot) = pick {
            if self.capturing == Some(slot) {

                self.end_hotkey_capture();
            } else {
                self.start_hotkey_capture(slot);
            }
        }
        if reset {
            let base = Config::default();
            self.cfg.hotkey_save = base.hotkey_save;
            self.cfg.hotkey_record = base.hotkey_record;
            self.cfg.hotkey_pause_record = base.hotkey_pause_record;
            self.cfg.hotkey_stop_record = base.hotkey_stop_record;
            self.cfg.hotkey_buffer = base.hotkey_buffer;
            self.cfg.hotkey_mic = base.hotkey_mic;
            self.commit_config();
            if self.capturing.is_some() {
                self.end_hotkey_capture();
            }
            self.hotkey_status_at = Some(Instant::now() - Duration::from_millis(550));
            self.hotkey_note = Some((t("Se pusieron los atajos de fábrica.").into(), false));
        }
        ui.add_space(16.0);
        theme::panel(ui, "Cómo se comportan", |ui| {
            theme::hint(ui, 0.0, "Se aplican al instante: la grabadora recibe la combinación nueva sin reiniciar nada.");
            ui.add_space(6.0);
            theme::hint(ui, 0.0, "Funcionan con Clipardos en la bandeja y con el juego en primer plano, pero no sobre una ventana elevada (una consola de administrador).");
            ui.add_space(6.0);
            theme::hint(ui, 0.0, "Si Windows ya le dio la combinación a otro programa, arriba aparece en rojo y el clip no se guarda: elegí otra.");
        });
    }

    fn start_hotkey_capture(&mut self, slot: HotkeySlot) {
        self.capturing = Some(slot);
        self.hotkey_suspend_at = Some(Instant::now());
        self.hotkey_note = None;
        self.capture_hook = None;
        self.capture_hook = Some(crate::app::keys::CaptureHook::start(self.ctx.clone()));
        crate::app::mode::post_tray(crate::app::tray::WM_HOTKEY_SUSPEND, 1);
    }

    fn end_hotkey_capture(&mut self) {
        self.hotkey_note = None;
        self.hotkey_suspend_at = None;
        self.capture_hook = None;
        if self.capturing.take().is_some() {
            crate::app::mode::post_tray(crate::app::tray::WM_HOTKEY_SUSPEND, 0);
            self.hotkey_status_at = Some(Instant::now() - Duration::from_millis(500));
            self.ctx.request_repaint_after(Duration::from_millis(220));
        }
    }

    fn capture_hotkey(&mut self, ctx: &egui::Context) {
        let Some(slot) = self.capturing else { return };

        if self.hotkey_suspend_at.is_some_and(|at| at.elapsed() > Duration::from_secs(8)) {
            crate::app::mode::post_tray(crate::app::tray::WM_HOTKEY_SUSPEND, 1);
            self.hotkey_suspend_at = Some(Instant::now());
        }

        let mut handled = false;
        while let Some(ev) = self.capture_hook.as_ref().and_then(|h| h.pop()) {
            handled = true;
            match ev {
                crate::app::keys::CaptureEvent::Cancel => {
                    self.end_hotkey_capture();
                    return;
                }
                crate::app::keys::CaptureEvent::Invalid => {
                    self.hotkey_note = Some((
                        t("Esa tecla sola se comería la tecla en todo Windows: usá F1 a F24 o combiná con Ctrl, Alt o Shift.").into(),
                        false,
                    ));
                }
                crate::app::keys::CaptureEvent::Combo { text, mods, vk } => {
                    self.try_apply_hotkey(slot, &text, mods, vk);
                    if self.capturing.is_none() {
                        return;
                    }
                }
            }
        }
        if handled {
            ctx.request_repaint();
            return;
        }
        enum Pick {
            Cancel,
            Taken(String),
            Invalid,
        }
        let mut pick: Option<Pick> = None;
        ctx.input(|i| {
            for event in &i.events {
                if let egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } = event {
                    if *key == egui::Key::Escape && !modifiers.any() {
                        pick = Some(Pick::Cancel);
                    } else {
                        pick = Some(match combo_text(*key, *modifiers) {
                            Some(text) => Pick::Taken(text),
                            None => Pick::Invalid,
                        });
                    }
                    return;
                }
            }
        });
        match pick {
            Some(Pick::Cancel) => {
                if self.capture_hook.as_ref().is_none_or(|h| h.claim_fallback(0, 0x1B)) {
                    self.end_hotkey_capture();
                }
            }
            Some(Pick::Invalid) => {
                self.hotkey_note = Some((
                    t("Esa tecla sola se comería la tecla en todo Windows: usá F1 a F24 o combiná con Ctrl, Alt o Shift.").into(),
                    false,
                ));
                ctx.request_repaint_after(Duration::from_millis(15));
            }
            Some(Pick::Taken(text)) => {
                if let Some((mods, vk)) = crate::app::keys::parse(&text) {
                    if self.capture_hook.as_ref().is_none_or(|h| h.claim_fallback(mods, vk)) {
                        self.try_apply_hotkey(slot, &text, mods, vk);
                    }
                }
            }
            None => ctx.request_repaint_after(Duration::from_millis(30)),
        }
    }

    fn try_apply_hotkey(&mut self, slot: HotkeySlot, text: &str, mods: u32, vk: u32) {
        let mut probed = crate::app::keys::probe(mods, vk);
        let clipardos_owns = HotkeySlot::ALL
            .iter()
            .any(|&other| crate::app::keys::parse(self.hotkey(other)) == Some((mods, vk)));
        if !probed && crate::app::host::running() && !crate::app::host::hotkeys_suspended() {
            for _ in 0..6 {
                std::thread::sleep(Duration::from_millis(10));
                if crate::app::host::hotkeys_suspended() {
                    break;
                }
            }
            probed = crate::app::keys::probe(mods, vk);
        }
        let clipardos_holding = !probed
            && clipardos_owns
            && crate::app::host::running()
            && !crate::app::host::hotkeys_suspended();
        if !probed && !clipardos_holding {
            self.hotkey_note = Some((
                tf("El atajo {} está ocupado por otra aplicación.", &[&hotkey_pretty(text)]),
                true,
            ));
            self.ctx.request_repaint();
            return;
        }
        self.apply_hotkey(slot, text);
    }

    fn apply_hotkey(&mut self, slot: HotkeySlot, text: &str) {
        let mut note = None;
        let target_parsed = crate::app::keys::parse(text);
        for other in HotkeySlot::ALL {
            if other != slot && same_hotkey(self.hotkey(other), text, target_parsed) {
                *self.hotkey_mut(other) = String::new();
                note = Some((
                    tf("«{}» quedó sin tecla porque usaba {}.", &[other.label(), &hotkey_pretty(text)]),
                    false,
                ));
            }
        }
        *self.hotkey_mut(slot) = text.to_string();
        self.commit_config();
        self.end_hotkey_capture();
        self.hotkey_note = note;
    }

    fn hotkey(&self, slot: HotkeySlot) -> &str {
        match slot {
            HotkeySlot::Save => &self.cfg.hotkey_save,
            HotkeySlot::Record => &self.cfg.hotkey_record,
            HotkeySlot::PauseRecord => &self.cfg.hotkey_pause_record,
            HotkeySlot::StopRecord => &self.cfg.hotkey_stop_record,
            HotkeySlot::Buffer => &self.cfg.hotkey_buffer,
            HotkeySlot::Mic => &self.cfg.hotkey_mic,
        }
    }

    fn hotkey_mut(&mut self, slot: HotkeySlot) -> &mut String {
        match slot {
            HotkeySlot::Save => &mut self.cfg.hotkey_save,
            HotkeySlot::Record => &mut self.cfg.hotkey_record,
            HotkeySlot::PauseRecord => &mut self.cfg.hotkey_pause_record,
            HotkeySlot::StopRecord => &mut self.cfg.hotkey_stop_record,
            HotkeySlot::Buffer => &mut self.cfg.hotkey_buffer,
            HotkeySlot::Mic => &mut self.cfg.hotkey_mic,
        }
    }

    fn general_page(&mut self, ui: &mut egui::Ui) {
        let mut pick_folder = false;
        let mut pick_sound = false;
        let mut test_sound = false;
        let mut open_logs = false;
        let mut reset_defaults = false;
        {
            let cfg = &mut self.cfg;
            ui.columns(2, |cols| {
                let left = &mut cols[0];
                theme::panel(left, "Guardado", |ui| {
                    theme::field(ui, "Carpeta de clips", |ui| {
                        if fila_carpeta(ui, &cfg.output_dir) {
                            pick_folder = true;
                        }
                    });
                    ui.add_space(8.0);
                    theme::field(ui, "Nombre del archivo", |ui| {
                        let w = control_w(ui);
                        ui.add_sized([w, 26.0], egui::TextEdit::singleline(&mut cfg.filename_template).hint_text(crate::config::DEFAULT_TEMPLATE));
                        ui.add_space(7.0);

                        ui.label(RichText::new(t("Lo que está entre llaves se completa solo con cada clip:")).size(11.5).color(theme::MUTED));
                        ui.add_space(4.0);
                        for (token, text) in [
                            ("{game}", "el juego abierto; si no hay ninguno, lo que se grabó (Escritorio, Ventana…)"),
                            ("{date}", "el día, así: 2026-11-21"),
                            ("{time}", "la hora, así: 14-30-05"),
                            ("{duration}", "lo que dura el clip, así: 87s"),
                        ] {
                            ui.horizontal(|ui| {
                                ui.add_sized([62.0, 16.0], egui::Label::new(RichText::new(token).size(11.5).color(theme::TEXT)));
                                ui.add(egui::Label::new(RichText::new(t(text)).size(11.5).color(theme::MUTED)).wrap());
                            });
                        }
                        ui.add_space(5.0);
                        ui.label(
                            RichText::new(tf("Un clip de hoy se llamaría  {}.mp4", &[&cfg.output_name("Valorant", 87.0)]))
                                .size(11.5)
                                .color(theme::TEXT),
                        );
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        theme::row_label(ui, "Abrir la carpeta", 150.0);
                        theme::toggle(ui, &mut cfg.open_folder_after_save);
                        ui.label(RichText::new(t("al guardar")).size(12.0).color(theme::MUTED));
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        theme::row_label(ui, "Sonido al guardar", 150.0);
                        theme::toggle(ui, &mut cfg.sound_on_save);
                        egui::ComboBox::from_id_salt("sound").selected_text(t(sound_name(cfg.sound_kind))).width(140.0).show_ui(ui, |ui| {
                            for kind in [SoundKind::Modern, SoundKind::Subtle, SoundKind::Hardware, SoundKind::WindowsDefault, SoundKind::Custom] {
                                ui.selectable_value(&mut cfg.sound_kind, kind, t(sound_name(kind)));
                            }
                        });
                        if theme::button(ui, "Probar", theme::Kind::Ghost).clicked() {
                            test_sound = true;
                        }
                    });
                    if cfg.sound_kind == SoundKind::Custom {
                        ui.add_space(4.0);
                        theme::field(ui, "Archivo de sonido", |ui| {
                            let w = ui.available_width() - 76.0;
                            ui.horizontal(|ui| {
                                ui.add_sized([w, 24.0], egui::Label::new(RichText::new(cfg.custom_sound.display().to_string()).size(11.5).color(theme::MUTED)).truncate());
                                if theme::button(ui, "Elegir", theme::Kind::Secondary).clicked() {
                                    pick_sound = true;
                                }
                            });
                        });
                    }
                });

                let right = &mut cols[1];
                theme::panel(right, "Ventana y arranque", |ui| {
                    ui.horizontal(|ui| {
                        theme::row_label(ui, "Iniciar con Windows", 170.0);
                        theme::toggle(ui, &mut cfg.start_with_windows);
                    });
                    ui.add(
                        egui::Label::new(RichText::new(t("Arranca escondido en la bandeja al encender la PC.")).size(11.5).color(theme::MUTED)).wrap(),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        theme::row_label(ui, "Cerrar a la bandeja", 170.0);
                        theme::toggle(ui, &mut cfg.close_to_tray);
                    });
                    ui.add(
                        egui::Label::new(RichText::new(t("La X esconde la ventana; se reabre al instante desde el ícono.")).size(11.5).color(theme::MUTED)).wrap(),
                    );
                    ui.add_space(10.0);
                    theme::field(ui, "Prioridad del proceso", |ui| {
                        let w = control_w(ui);
                        egui::ComboBox::from_id_salt("priority").selected_text(t(&cfg.priority)).width(w).show_ui(ui, |ui| {
                            for p in ["Baja", "Normal", "Alta"] {
                                ui.selectable_value(&mut cfg.priority, p.into(), t(p));
                            }
                        });
                    });
                    ui.add_space(10.0);
                    theme::field(ui, "Idioma", |ui| {
                        let w = control_w(ui);
                        let mut elegido: u8 = match cfg.language.as_str() {
                            "es" => 1,
                            "en" => 2,
                            "pt" => 3,
                            _ => 0,
                        };
                        let antes = elegido;
                        egui::ComboBox::from_id_salt("language").selected_text(t(idioma_nombre(elegido))).width(w).show_ui(ui, |ui| {
                            for (valor, nombre) in [(0u8, "Automático"), (1u8, "Español"), (2u8, "English"), (3u8, "Português")] {
                                ui.selectable_value(&mut elegido, valor, t(nombre));
                            }
                        });
                        if elegido != antes {
                            cfg.language = match elegido {
                                1 => "es",
                                2 => "en",
                                3 => "pt",
                                _ => "auto",
                            }
                            .into();
                            crate::i18n::aplicar(cfg);
                        }
                    });
                    ui.add_space(10.0);
                    if theme::button(ui, "Ir a la carpeta de clips", theme::Kind::Secondary).clicked() {
                        open_logs = true;
                    }
                });
            });
        }
        ui.add_space(14.0);
        {
            let cfg = &mut self.cfg;
            theme::panel(ui, "Avanzado", |ui| {
                let ancho = ui.available_width();
                let hueco = 26.0;
                let libre = (ancho - hueco * 2.0).max(320.0);
                let ancho_codec = libre * 0.44;
                let ancho_captura = libre * 0.29;
                let ancho_logs = libre - ancho_codec - ancho_captura;
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(ancho_codec);
                        theme::caption(ui, "Codificación");
                        theme::field(ui, "Codificador", |ui| {
                            let w = control_w(ui);
                            egui::ComboBox::from_id_salt("encoder").selected_text(t(encoder_name(cfg.encoder))).width(w).show_ui(ui, |ui| {
                                for e in [EncoderChoice::Auto, EncoderChoice::Nvenc, EncoderChoice::Amf, EncoderChoice::Qsv, EncoderChoice::MediaFoundation] {
                                    ui.selectable_value(&mut cfg.encoder, e, t(encoder_name(e)));
                                }
                            });
                        });
                        ui.add_space(8.0);
                        theme::field(ui, "Control de tasa", |ui| {
                            theme::seg(ui, &mut cfg.rate_control, &[(RateControl::Vbr, "VBR"), (RateControl::Cbr, "CBR")]);
                        });
                        ui.add_space(8.0);
                        theme::field(ui, "Bitrate", |ui| {
                            ui.horizontal(|ui| {
                                ui.add_sized([ui.available_width() - 62.0, 24.0], egui::Slider::new(&mut cfg.bitrate_mbps, 2..=120).show_value(false));
                                ui.label(RichText::new(format!("{} Mb/s", cfg.bitrate_mbps)).size(12.5).color(theme::MUTED));
                            });
                        });
                        ui.add_space(8.0);
                        theme::field(ui, "Calidad (CQ)", |ui| {
                            ui.horizontal(|ui| {
                                ui.add_sized([ui.available_width() - 34.0, 24.0], egui::Slider::new(&mut cfg.cq, 1..=51).show_value(false));
                                ui.label(RichText::new(format!("{}", cfg.cq)).size(12.5).color(theme::MUTED));
                            });
                        });
                        ui.add_space(8.0);
                        theme::field(ui, "Keyframe", |ui| {
                            ui.horizontal(|ui| {
                                ui.add_sized([ui.available_width() - 34.0, 24.0], egui::Slider::new(&mut cfg.keyframe_seconds, 1..=10).show_value(false));
                                ui.label(RichText::new(format!("{} s", cfg.keyframe_seconds)).size(12.5).color(theme::MUTED));
                            });
                        });
                        ui.add_space(8.0);
                        theme::field(ui, "Audio", |ui| {
                            ui.horizontal(|ui| {
                                ui.add_sized([ui.available_width() - 54.0, 24.0], egui::Slider::new(&mut cfg.audio_bitrate_kbps, 64..=320).show_value(false));
                                ui.label(RichText::new(format!("{} kbps", cfg.audio_bitrate_kbps)).size(12.5).color(theme::MUTED));
                            });
                        });
                    });
                    ui.add_space(hueco);
                    ui.vertical(|ui| {
                        ui.set_width(ancho_captura);
                        theme::caption(ui, "Captura");
                        ui_switch(ui, "Capturar el cursor", &mut cfg.capture_cursor);
                        ui_switch(ui, "Incluir el borde", &mut cfg.include_border);
                        ui_switch(ui, "Subcarpeta por juego", &mut cfg.subfolder_by_process);
                        ui.add_space(12.0);
                        theme::caption(ui, "Búfer");
                        theme::field(ui, "Dónde vive", |ui| {
                            theme::seg(ui, &mut cfg.buffer_disk, &[(false, "En memoria"), (true, "En disco")]);
                            if cfg.buffer_disk {

                                theme::hint(ui, 0.0, format!("Un archivo de {} en la caché (sin gastar memoria). Se escribe en el disco todo el tiempo.", theme::fmt_bytes(cfg.disk_bytes() as f64)));
                            } else {
                                let w = ui.available_width() - 64.0;
                                ui.horizontal(|ui| {
                                    ui.add_sized([w, 24.0], egui::Slider::new(&mut cfg.buffer_ram_mb, 64..=4096).show_value(false));
                                    ui.label(RichText::new(format!("{} MB", cfg.buffer_ram_mb)).size(12.5).color(theme::MUTED));
                                });
                                theme::hint(ui, 0.0, format!("≈ {:.0} MB para {} s a {} Mb/s", cfg.seconds.min(cfg.ram_seconds()) as f32 * cfg.bytes_per_second() as f32 / 1e6, cfg.seconds.min(cfg.ram_seconds()), cfg.bitrate_mbps));
                            }
                        });
                    });
                    ui.add_space(hueco);
                    ui.vertical(|ui| {
                        ui.set_width(ancho_logs);
                        theme::caption(ui, "Registro");
                        ui_switch(ui, "Guardar registro", &mut cfg.logging);
                        ui.add_space(6.0);
                        if theme::button(ui, "Abrir la carpeta", theme::Kind::Secondary).clicked() {
                            open_folder(&config::log_dir());
                        }
                    });
                });
            });
        }
        ui.add_space(14.0);
        self.updates_panel(ui);
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Clipardos · grabá, recortá y exportá en un solo lugar")).size(11.5).color(theme::MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, "Restablecer por defecto", theme::Kind::Ghost).clicked() {
                    reset_defaults = true;
                }
            });
        });
        if reset_defaults {
            reset_general_defaults(&mut self.cfg);
            crate::i18n::aplicar(&self.cfg);
            self.changed = true;
            self.toast = Some((t("Se restablecieron los ajustes por defecto.").into(), Instant::now()));
        }
        if pick_folder {
            if let Some(dir) = rfd::FileDialog::new().set_directory(&self.cfg.output_dir).pick_folder() {
                self.cfg.output_dir = dir;
                self.changed = true;
            }
        }
        if pick_sound {
            if let Some(file) = rfd::FileDialog::new().add_filter("Sonido", &["wav"]).pick_file() {
                self.cfg.custom_sound = file;
                self.changed = true;
            }
        }
        if open_logs {
            open_folder(&self.cfg.output_dir);
        }
        if test_sound {
            sound::play(&self.cfg);
        }
    }

    fn update_banner(&mut self, ui: &mut egui::Ui) {
        if self.updater.dismissed {
            return;
        }
        let state = self.updater.state.clone();
        match state {
            UpdateState::Available(info) => {
                egui::Frame::none()
                    .fill(theme::ACCENT_SOFT)
                    .stroke(Stroke::new(1.0_f32, theme::ACCENT))
                    .rounding(12.0)
                    .inner_margin(Margin::symmetric(18.0, 14.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.vertical(|ui| {
                                let ver = info.version.to_string();
                                ui.label(
                                    RichText::new(tf("Nueva versión disponible: {}", &[&ver]))
                                        .family(theme::bold())
                                        .size(14.5)
                                        .color(theme::WHITE),
                                );
                                let cur = current_version().to_string();
                                let detail = if info.size > 0 {
                                    tf("Tenés {} · descarga {}", &[&cur, &theme::fmt_bytes(info.size as f64)])
                                } else {
                                    tf("Tenés {}", &[&cur])
                                };
                                ui.label(RichText::new(detail).size(12.5).color(theme::ACCENT_TEXT));
                                if !info.notes.is_empty() {
                                    let preview = info.notes.lines().next().unwrap_or("").trim();
                                    if !preview.is_empty() {
                                        let short: String = preview.chars().take(120).collect();
                                        ui.label(RichText::new(short).size(12.0).color(theme::TEXT));
                                    }
                                }
                                if self.recording {
                                    ui.label(RichText::new(t("Detené la grabación antes de actualizar.")).size(12.0).color(theme::WARN));
                                }
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if theme::button(ui, "Más tarde", theme::Kind::Ghost).clicked() {
                                    self.updater.dismissed = true;
                                }
                                if theme::button(ui, "Ver cambios", theme::Kind::Secondary).clicked() {
                                    open_release_url(&info.html_url);
                                }
                                if ui.add_enabled_ui(!self.recording, |ui| theme::button(ui, "Actualizar ahora", theme::Kind::Primary)).inner.clicked() {
                                    self.updater.start_update(info.clone());
                                }
                            });
                        });
                    });
                ui.add_space(14.0);
            }
            UpdateState::Downloading(info) => {
                let (done, total) = self.updater.download_progress();
                egui::Frame::none()
                    .fill(theme::CARD)
                    .stroke(Stroke::new(1.0_f32, theme::ACCENT))
                    .rounding(12.0)
                    .inner_margin(Margin::symmetric(18.0, 14.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let label = if total > 0 {
                                tf("Descargando {} · {} / {}", &[&info.tag, &theme::fmt_bytes(done as f64), &theme::fmt_bytes(total as f64)])
                            } else {
                                tf("Descargando {} · {}", &[&info.tag, &theme::fmt_bytes(done as f64)])
                            };
                            ui.label(RichText::new(label).family(theme::bold()).size(13.5).color(theme::TEXT));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if theme::button(ui, "Cancelar", theme::Kind::Secondary).clicked() {
                                    self.updater.cancel_download();
                                }
                            });
                        });
                        if total > 0 {
                            ui.add_space(6.0);
                            let frac = (done as f32 / total as f32).clamp(0.0, 1.0);
                            ui.add(egui::ProgressBar::new(frac).desired_height(6.0));
                        }
                    });
                ui.add_space(14.0);
            }
            UpdateState::Installing(info) => {
                egui::Frame::none()
                    .fill(theme::CARD)
                    .stroke(Stroke::new(1.0_f32, theme::GOOD))
                    .rounding(12.0)
                    .inner_margin(Margin::symmetric(18.0, 14.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(tf("Instalando {} y reiniciando Clipardos...", &[&info.tag])).family(theme::bold()).size(13.5).color(theme::GOOD));
                    });
                ui.add_space(14.0);
            }
            _ => {}
        }
    }

    fn updates_panel(&mut self, ui: &mut egui::Ui) {
        let cur = current_version().to_string();
        let state = self.updater.state.clone();
        let recording = self.recording;
        let (done, total) = self.updater.download_progress();
        theme::panel(ui, "Actualizaciones", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(tf("Versión actual: {}", &[&cur])).size(13.5).color(theme::TEXT));
                    let (msg, color) = match &state {
                        UpdateState::Idle => (t("Todavía no se buscó una actualización.").to_string(), theme::MUTED),
                        UpdateState::Checking => (t("Buscando actualizaciones...").to_string(), theme::MUTED),
                        UpdateState::UpToDate => (t("Tenés la última versión instalada.").to_string(), theme::GOOD),
                        UpdateState::Available(info) => (tf("Hay una versión nueva disponible: {}", &[&info.version.to_string()]), theme::ACCENT_TEXT),
                        UpdateState::Downloading(info) => (
                            if total > 0 {
                                tf("Descargando {} · {} / {}", &[&info.tag, &theme::fmt_bytes(done as f64), &theme::fmt_bytes(total as f64)])
                            } else {
                                tf("Descargando {} · {}", &[&info.tag, &theme::fmt_bytes(done as f64)])
                            },
                            theme::TEXT,
                        ),
                        UpdateState::Installing(info) => (tf("Instalando {} y reiniciando Clipardos...", &[&info.tag]), theme::GOOD),
                        UpdateState::Error(err) => (tf("No se pudo comprobar actualizaciones: {}", &[err]), theme::DANGER),
                    };
                    ui.label(RichText::new(msg).size(12.5).color(color));
                    if recording && matches!(state, UpdateState::Available(_)) {
                        ui.label(RichText::new(t("Detené la grabación antes de actualizar.")).size(12.0).color(theme::WARN));
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    match &state {
                        UpdateState::Available(info) => {
                            if theme::button(ui, "Buscar actualizaciones", theme::Kind::Secondary).clicked() {
                                self.updater.check_now();
                            }
                            if theme::button(ui, "Ver cambios", theme::Kind::Secondary).clicked() {
                                open_release_url(&info.html_url);
                            }
                            if ui.add_enabled_ui(!recording, |ui| theme::button(ui, "Actualizar ahora", theme::Kind::Primary)).inner.clicked() {
                                self.updater.start_update(info.clone());
                            }
                        }
                        UpdateState::Downloading(_) => {
                            if theme::button(ui, "Cancelar", theme::Kind::Secondary).clicked() {
                                self.updater.cancel_download();
                            }
                        }
                        UpdateState::Checking | UpdateState::Installing(_) => {
                            ui.add_enabled_ui(false, |ui| theme::button(ui, "Buscar actualizaciones", theme::Kind::Secondary));
                        }
                        _ => {
                            if theme::button(ui, "Buscar actualizaciones", theme::Kind::Secondary).clicked() {
                                self.updater.check_now();
                            }
                        }
                    }
                });
            });
            if matches!(state, UpdateState::Downloading(_)) && total > 0 {
                let frac = (done as f32 / total as f32).clamp(0.0, 1.0);
                ui.add(egui::ProgressBar::new(frac).desired_height(6.0));
            }
        });
    }
}

fn fila_carpeta(ui: &mut egui::Ui, carpeta: &std::path::Path) -> bool {
    let w = ui.available_width() - 88.0;
    let mut cambiar = false;
    ui.horizontal(|ui| {
        ui.add_sized([w, 24.0], egui::Label::new(RichText::new(carpeta.display().to_string()).size(12.0).color(theme::MUTED)).truncate());
        if theme::button(ui, "Cambiar", theme::Kind::Secondary).clicked() {
            cambiar = true;
        }
    });
    cambiar
}

fn control_w(ui: &egui::Ui) -> f32 {
    (ui.available_width() - 12.0).max(80.0)
}

fn ui_switch(ui: &mut egui::Ui, label: &str, value: &mut bool) {
    ui.horizontal(|ui| {
        theme::row_label(ui, label, 190.0);
        theme::toggle(ui, value);
    });
}

fn audio_row(ui: &mut egui::Ui, label: &str, enabled: &mut bool, volume: &mut u32) {
    ui.horizontal(|ui| {
        theme::row_label(ui, label, 168.0);
        theme::toggle(ui, enabled);
        if *enabled {

            let value_w = 54.0;
            let w = (ui.available_width() - value_w - 8.0).max(100.0);
            let old = ui.spacing().slider_width;
            ui.spacing_mut().slider_width = w;
            ui.add_sized([w, 26.0], egui::Slider::new(volume, 0..=100).show_value(false));
            ui.spacing_mut().slider_width = old;
            ui.label(RichText::new(format!("{}%", volume)).color(theme::MUTED));
        } else {
            ui.label(RichText::new(t("Silenciado")).size(12.5).color(theme::MUTED));
        }
    });
}

fn mic_row(ui: &mut egui::Ui, enabled: &mut bool, volume: &mut u32) {
    ui.horizontal(|ui| {
        theme::row_label(ui, "Micrófono", 168.0);
        theme::toggle(ui, enabled);
        if *enabled {
            let value_w = 118.0;
            let w = (ui.available_width() - value_w - 8.0).max(100.0);
            let old = ui.spacing().slider_width;
            ui.spacing_mut().slider_width = w;
            ui.add_sized([w, 26.0], egui::Slider::new(volume, 0..=300).show_value(false));
            ui.spacing_mut().slider_width = old;
            let boost = *volume > 100;
            let text = if boost { format!("{}% (Boost)", volume) } else { format!("{}%", volume) };
            ui.label(RichText::new(text).color(if boost { theme::WARN } else { theme::MUTED }));
        } else {
            ui.label(RichText::new(t("Silenciado")).size(12.5).color(theme::MUTED));
        }
    });
    theme::hint(ui, 168.0, "Por encima de 100 % se aplica boost digital con limitador suave para que no distorsione.");
}

fn aviso(ui: &mut egui::Ui, text: String) {
    ui.add_space(2.0);
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(theme::WARN)).wrap());
}

fn hotkey_pretty(text: &str) -> String {
    let parts: Vec<String> = text
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|part| match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Ctrl".into(),
            "alt" => "Alt".into(),
            "shift" => "Shift".into(),
            "win" => "Win".into(),
            _ => part.to_string(),
        })
        .collect();
    parts.join(" + ")
}

fn same_hotkey(existing: &str, incoming: &str, incoming_parsed: Option<(u32, u32)>) -> bool {
    if existing.eq_ignore_ascii_case(incoming) {
        return true;
    }
    incoming_parsed.is_some() && crate::app::keys::parse(existing) == incoming_parsed
}

fn key_name(key: egui::Key) -> Option<String> {
    let name = key.name();
    match name {
        "Left" | "Right" | "Up" | "Down" | "PageUp" | "PageDown" | "Home" | "End" | "Insert" | "Delete" | "Enter"
        | "Backspace" | "Tab" | "Space" => Some(name.to_string()),
        "Comma" => Some(",".into()),
        "Period" => Some(".".into()),
        "Minus" => Some("-".into()),
        "Equals" | "Plus" => Some("=".into()),
        "Semicolon" => Some(";".into()),
        "Slash" => Some("/".into()),
        "Backslash" => Some("\\".into()),
        "OpenBracket" => Some("[".into()),
        "CloseBracket" => Some("]".into()),
        "Backtick" => Some("`".into()),
        "Quote" => Some("'".into()),
        n if n.len() == 1 && n.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) => Some(n.to_string()),
        n if f_key_number(n).is_some() => Some(n.to_string()),
        _ => None,
    }
}

fn f_key_number(name: &str) -> Option<u32> {
    let number = name.strip_prefix('F')?.parse::<u32>().ok()?;
    (1..=24).contains(&number).then_some(number)
}

fn combo_text(key: egui::Key, modifiers: egui::Modifiers) -> Option<String> {
    let name = key_name(key)?;
    let mut text = String::new();
    if modifiers.ctrl || modifiers.command {
        text.push_str("Ctrl+");
    }
    if modifiers.shift {
        text.push_str("Shift+");
    }
    if modifiers.alt {
        text.push_str("Alt+");
    }

    if text.is_empty() && !standalone(&name) {
        return None;
    }
    Some(text + &name)
}

fn standalone(name: &str) -> bool {
    matches!(name, "Left" | "Right" | "Up" | "Down" | "PageUp" | "PageDown" | "Home" | "End" | "Insert" | "Delete")
        || f_key_number(name).is_some()
}

fn idioma_nombre(valor: u8) -> &'static str {
    match valor {
        1 => "Español",
        2 => "English",
        3 => "Português",
        _ => "Automático",
    }
}

fn sound_name(kind: SoundKind) -> &'static str {
    match kind {
        SoundKind::Modern => "Moderno",
        SoundKind::Subtle => "Sutil",
        SoundKind::Hardware => "Clásico",
        SoundKind::WindowsDefault => "Windows",
        SoundKind::Custom => "Personalizado",
    }
}

fn apply_external_reload(cfg: &mut Config, last: &mut Config, changed: bool, fresh: Config) -> bool {
    if changed || *cfg != *last || fresh == *cfg {
        return false;
    }
    *cfg = fresh;
    *last = cfg.clone();
    crate::i18n::aplicar(cfg);
    log::set_enabled(cfg.logging);
    true
}

fn reset_general_defaults(cfg: &mut Config) {
    let base = Config::default();
    cfg.filename_template = base.filename_template;
    cfg.open_folder_after_save = base.open_folder_after_save;
    cfg.sound_on_save = base.sound_on_save;
    cfg.sound_kind = base.sound_kind;
    cfg.custom_sound = base.custom_sound;
    cfg.start_with_windows = base.start_with_windows;
    cfg.close_to_tray = base.close_to_tray;
    cfg.priority = base.priority;
    cfg.language = base.language;
    cfg.encoder = base.encoder;
    cfg.rate_control = base.rate_control;
    cfg.cq = base.cq;
    cfg.keyframe_seconds = base.keyframe_seconds;
    cfg.audio_bitrate_kbps = base.audio_bitrate_kbps;
    cfg.capture_cursor = base.capture_cursor;
    cfg.include_border = base.include_border;
    cfg.subfolder_by_process = base.subfolder_by_process;
    cfg.buffer_ram_mb = base.buffer_ram_mb;
    cfg.buffer_disk = base.buffer_disk;
    cfg.logging = base.logging;
}

fn encoder_name(choice: EncoderChoice) -> &'static str {
    match choice {
        EncoderChoice::Auto => "Automático",
        EncoderChoice::Nvenc => "NVIDIA NVENC",
        EncoderChoice::Amf => "AMD AMF",
        EncoderChoice::Qsv => "Intel Quick Sync",
        EncoderChoice::MediaFoundation => "Media Foundation",
        EncoderChoice::X264 => "x264 (CPU)",
    }
}

fn read_clips(folder: &Path) -> Vec<PathBuf> {
    let mut result = Vec::new();
    let mut scan = |dir: &Path| {
        let Ok(entries) = std::fs::read_dir(dir) else { return; };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Ok(children) = std::fs::read_dir(&path) {
                    for child in children.flatten() {
                        let file = child.path();
                        if is_clip(&file) { result.push(file); }
                    }
                }
            } else if is_clip(&path) {
                result.push(path);
            }
        }
    };
    scan(folder);
    result.sort_by_key(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok());
    result.reverse();
    result
}

fn is_clip(path: &Path) -> bool {
    let ext_ok = matches!(
        path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
        Some("mp4" | "mkv" | "mov" | "ts" | "webm")
    );
    if !ext_ok {
        return false;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_ascii_lowercase();
    !name.contains(crate::editor::library::TMP_TAG)
        && !name.ends_with(".grabando.mp4")
        && !name.ends_with(".clipardos.mp4")
}

fn open_folder(path: &Path) {
    let _ = std::fs::create_dir_all(path);
    let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
}

const GITHUB: &str = "https://github.com/falksuy";

const GITHUB_SIDE: f32 = 20.0;

fn load_github(ctx: &egui::Context, px: usize) -> Option<egui::TextureHandle> {
    let origen = image::load_from_memory(include_bytes!("../../assets/github-icono.png")).ok()?.to_rgba8();
    let mut image = match origen.width() as usize == px && origen.height() as usize == px {
        true => origen,
        false => image::imageops::resize(&origen, px as u32, px as u32, image::imageops::FilterType::Lanczos3),
    };

    for pixel in image.pixels_mut() {
        let a = pixel[3] as f32 / 255.0;
        let lineal = if a <= 0.04045 { a / 12.92 } else { ((a + 0.055) / 1.055).powf(2.4) };
        pixel[3] = (lineal * 255.0).round() as u8;
    }
    let size = [image.width() as usize, image.height() as usize];
    let pixels = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
    Some(ctx.load_texture(format!("github-{px}"), pixels, egui::TextureOptions::NEAREST))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn egui_fallback_captures_punctuation_and_roundtrips_through_keys_parse() {
        let ctrl = egui::Modifiers { ctrl: true, ..Default::default() };
        for key in [
            egui::Key::Comma,
            egui::Key::Period,
            egui::Key::Minus,
            egui::Key::Plus,
            egui::Key::Equals,
            egui::Key::Semicolon,
            egui::Key::Slash,
            egui::Key::Backslash,
            egui::Key::OpenBracket,
            egui::Key::CloseBracket,
            egui::Key::Backtick,
            egui::Key::Quote,
        ] {
            let text = combo_text(key, ctrl).unwrap_or_else(|| panic!("missing combo_text for {key:?}"));
            assert!(crate::app::keys::parse(&text).is_some(), "keys::parse failed for {text}");
        }
        assert!(same_hotkey("ctrl + f7", "Ctrl+F7", crate::app::keys::parse("Ctrl+F7")));
        assert!(!same_hotkey("F6", "F7", crate::app::keys::parse("F7")));

        let mut cfg = Config {
            seconds: 120,
            resolution: 1440,
            custom_width: 2560,
            custom_height: 1440,
            bitrate_mbps: 35,
            capture_mode: CaptureMode::GamesOnly,
            fps: 120,
            monitor_device: "\\\\.\\DISPLAY1".into(),
            window_handle: 1234,
            window_title: "TestWindow".into(),
            output_dir: PathBuf::from("example_clips"),
            game_audio: false,
            game_volume: 80,
            desktop_audio: false,
            desktop_volume: 70,
            desktop_device: "out-dev".into(),
            mic_audio: false,
            mic_volume: 125,
            mic_device: "mic-dev".into(),
            filename_template: "custom_{date}".into(),
            open_folder_after_save: true,
            sound_on_save: true,
            sound_kind: SoundKind::Hardware,
            custom_sound: PathBuf::from("custom_alert.wav"),
            start_with_windows: true,
            close_to_tray: false,
            priority: "Alta".into(),
            language: "en".into(),
            encoder: EncoderChoice::Nvenc,
            rate_control: RateControl::Cbr,
            cq: 15,
            keyframe_seconds: 5,
            audio_bitrate_kbps: 320,
            capture_cursor: false,
            include_border: true,
            subfolder_by_process: false,
            buffer_ram_mb: 1024,
            buffer_disk: true,
            logging: false,
            hotkey_save: "F11".into(),
            hotkey_record: "Ctrl+F11".into(),
            ..Config::default()
        };
        reset_general_defaults(&mut cfg);
        assert_eq!(cfg.seconds, 120);
        assert_eq!(cfg.resolution, 1440);
        assert_eq!(cfg.custom_width, 2560);
        assert_eq!(cfg.custom_height, 1440);
        assert_eq!(cfg.bitrate_mbps, 35);
        assert_eq!(cfg.capture_mode, CaptureMode::GamesOnly);
        assert_eq!(cfg.fps, 120);
        assert_eq!(cfg.monitor_device, "\\\\.\\DISPLAY1");
        assert_eq!(cfg.window_handle, 1234);
        assert_eq!(cfg.window_title, "TestWindow");
        assert_eq!(cfg.output_dir, PathBuf::from("example_clips"));
        assert!(!cfg.game_audio);
        assert_eq!(cfg.game_volume, 80);
        assert!(!cfg.desktop_audio);
        assert_eq!(cfg.desktop_volume, 70);
        assert_eq!(cfg.desktop_device, "out-dev");
        assert!(!cfg.mic_audio);
        assert_eq!(cfg.mic_volume, 125);
        assert_eq!(cfg.mic_device, "mic-dev");
        assert_eq!(cfg.hotkey_save, "F11");
        assert_eq!(cfg.hotkey_record, "Ctrl+F11");

        assert_eq!(cfg.filename_template, "{game}_{date}_{time}");
        assert!(!cfg.open_folder_after_save);
        assert!(!cfg.sound_on_save);
        assert_eq!(cfg.sound_kind, SoundKind::Modern);
        assert_eq!(cfg.custom_sound, PathBuf::new());
        assert!(!cfg.start_with_windows);
        assert!(cfg.close_to_tray);
        assert_eq!(cfg.priority, "Normal");
        assert_eq!(cfg.language, "auto");
        assert_eq!(cfg.encoder, EncoderChoice::Auto);
        assert_eq!(cfg.rate_control, RateControl::Vbr);
        assert_eq!(cfg.cq, 23);
        assert_eq!(cfg.keyframe_seconds, 2);
        assert_eq!(cfg.audio_bitrate_kbps, 160);
        assert!(cfg.capture_cursor);
        assert!(!cfg.include_border);
        assert!(cfg.subfolder_by_process);
        assert_eq!(cfg.buffer_ram_mb, 512);
        assert!(!cfg.buffer_disk);
        assert!(cfg.logging);
    }

    #[test]
    fn external_reload_updates_clean_state_without_clobbering_pending_edits() {
        let mut cfg = Config {
            resolution: 1440,
            hotkey_save: "F6".into(),
            mic_audio: true,
            ..Config::default()
        };
        let mut last = cfg.clone();
        let disk = Config { mic_audio: false, ..cfg.clone() };
        assert!(apply_external_reload(&mut cfg, &mut last, false, disk));
        assert!(!cfg.mic_audio);
        assert_eq!(cfg.resolution, 1440);
        assert_eq!(cfg.hotkey_save, "F6");
        assert_eq!(cfg, last);

        cfg.resolution = 720;
        let stale_disk = Config { resolution: 1440, ..last.clone() };
        assert!(!apply_external_reload(&mut cfg, &mut last, false, stale_disk.clone()));
        assert_eq!(cfg.resolution, 720);

        cfg = last.clone();
        assert!(!apply_external_reload(&mut cfg, &mut last, true, stale_disk));
    }
}
