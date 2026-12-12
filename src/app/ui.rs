use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, Layout, Margin, RichText, ScrollArea, Stroke};

use super::autostart;
use super::keys::{GlobalCommand, HotkeyManager, SaveSink};
use super::tray::Tray;
use crate::config::{self, CaptureMode, Config, EncoderChoice, RateControl, SoundKind};
use crate::i18n::{t, tf};
use crate::log;
use crate::record::audio;
use crate::record::recorder::{Event, Recorder};
use crate::record::screen;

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

#[allow(dead_code)]
pub struct ClipardosApp {
    cfg: Config,
    last: Config,
    quitting: bool,
    pub visible: bool,

    hidden: bool,
    hide_at: Option<std::time::Instant>,
    page: Page,
    recorder: Option<Recorder>,
    save_sink: SaveSink,
    events_rx: Receiver<Event>,
    events_tx: Sender<Event>,
    commands_tx: Sender<GlobalCommand>,
    commands_rx: Receiver<GlobalCommand>,
    hotkeys: Option<HotkeyManager>,
    tray: Option<Tray>,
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
    last_tooltip: String,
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
    capturing_at: Instant,

    hotkey_note: Option<String>,

    hotkey_status: Vec<(usize, String, bool)>,
    hotkey_status_at: Option<Instant>,

    maximized: bool,

    github_icon: Option<(egui::TextureHandle, usize)>,
    ctx: egui::Context,
}

impl ClipardosApp {
    pub fn new(cc: &eframe::CreationContext<'_>, page: &str) -> Self {
        theme::setup(&cc.egui_ctx);
        let _ = config::ensure_dirs();
        let mut cfg = Config::load();
        log::set_enabled(cfg.logging);
        autostart::set(cfg.start_with_windows);
        if cfg.mic_device.is_empty() {
            cfg.mic_device = audio::current_default_mic_id();
        }
        let (events_tx, events_rx) = mpsc::channel();
        let (commands_tx, commands_rx) = mpsc::channel();
        let save_sink: SaveSink = Arc::new(Mutex::new(None));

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
            recorder: None,
            save_sink,
            events_rx,
            events_tx,
            commands_tx,
            commands_rx,
            hotkeys: None,
            tray: None,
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
            last_tooltip: String::new(),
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
            capturing_at: Instant::now(),
            hotkey_note: None,
            hotkey_status: Vec::new(),
            hotkey_status_at: None,
            maximized: false,
            github_icon: None,
            ctx: cc.egui_ctx.clone(),
        };
        let _ = CONTEXT.set(cc.egui_ctx.clone());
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
        if self.recorder.is_some() || crate::app::host::running() {
            return true;
        }
        self.toast = Some(("La grabadora no está abierta.".into(), Instant::now()));
        false
    }

    fn toggle_recording(&mut self) {
        match self.recorder.as_ref() {
            Some(recorder) => recorder.toggle_recording(),
            None => {
                if self.grabadora_viva() {
                    crate::app::mode::post_tray(crate::app::tray::WM_RECORD, 0);
                }
            }
        }
    }

    fn toggle_recording_pause(&mut self) {
        match self.recorder.as_ref() {
            Some(recorder) => recorder.toggle_pause_recording(),
            None => {
                if self.grabadora_viva() {
                    crate::app::mode::post_tray(crate::app::tray::WM_PAUSE_RECORD, 0);
                }
            }
        }
    }

    fn stop_recording(&mut self) {
        match self.recorder.as_ref() {
            Some(recorder) => recorder.stop_recording(),
            None => {
                if self.grabadora_viva() {
                    crate::app::mode::post_tray(crate::app::tray::WM_STOP_RECORD, 0);
                }
            }
        }
    }

    fn did_hide(&mut self, ctx: &egui::Context) {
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
        crate::ui_kit::window::raise_window(crate::ui_kit::window::TITLE);
        ctx.request_repaint();
        true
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

        for (shown, level) in self.levels_shown.iter_mut().zip(self.levels) {
            *shown = (level as f32).max(*shown * 0.86);
        }

        if !HIDDEN.load(std::sync::atomic::Ordering::Relaxed) {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if self.recording || self.levels_shown.iter().any(|level| *level > 1.0) {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.game = if juego.is_empty() { None } else { Some(juego) };

        if self.page == Page::Keys && self.hotkey_status_at.is_none_or(|at| at.elapsed() > Duration::from_millis(700)) {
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
        let mut dirty = false;
        while let Ok(event) = self.events_rx.try_recv() {
            match event {
                Event::Started(encoder) => {
                    let short = if encoder.contains("NVIDIA") {
                        "NVENC"
                    } else if encoder.contains("AMD") {
                        "AMF"
                    } else if encoder.contains("Intel") {
                        "Quick Sync"
                    } else {
                        "H.264"
                    };
                    self.status = tf("Grabando - {}", &[short]);
                    self.status_color = theme::GOOD;
                    dirty = true;
                }
                Event::Recording(on) => {
                    self.recording = on;
                    self.recording_paused = false;
                    self.problem.clear();
                    self.status = if on { t("Grabando a archivo").into() } else { t("Grabación terminada").into() };
                    self.status_color = if on { theme::GOOD } else { theme::MUTED };
                    self.clips_at = Instant::now() - Duration::from_secs(60);
                    dirty = true;
                }
                Event::RecordingPaused(paused) => {
                    self.recording_paused = paused;
                    self.status = if paused { t("Grabación en pausa").into() } else { t("Grabando a archivo").into() };
                    self.status_color = if paused { theme::WARN } else { theme::GOOD };
                    dirty = true;
                }
                Event::Recorded(path) => {
                    self.recording = false;
                    self.recording_paused = false;
                    self.status = t("Grabación terminada").into();
                    self.toast = Some((tf("Grabación guardada en {}", &[&path.display().to_string()]), Instant::now()));
                    if self.cfg.open_folder_after_save {
                        open_folder(&path);
                    }
                    self.clips_at = Instant::now() - Duration::from_secs(60);
                    dirty = true;
                }
                Event::RecordFailed(message) => {
                    self.recording = false;
                    self.recording_paused = false;
                    self.status = t("Grabación terminada").into();
                    self.problem = tf("No se pudo grabar: {}", &[&message]);
                    dirty = true;
                }
                Event::Problem(message) => {
                    self.problem = message.unwrap_or_default();
                    dirty = true;
                }
                Event::Levels(levels) => self.levels = levels,
                Event::Saved(path) => {
                    self.status = t("Clip guardado").into();
                    self.status_color = theme::GOOD;
                    self.toast = Some((tf("Guardado en {}", &[&path.display().to_string()]), Instant::now()));
                    if let Some(tray) = &self.tray {
                        tray.notify("Clip guardado", &path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
                    }
                    if self.cfg.open_folder_after_save {
                        open_folder(&path);
                    }
                    self.clips_at = Instant::now() - Duration::from_secs(60);
                    dirty = true;
                }
                Event::SaveFailed(message) => {
                    log::warn(&format!("no se pudo guardar: {message}"));
                    self.status = t("No se pudo guardar el clip").into();
                    self.status_color = theme::DANGER;
                    self.toast = Some(("No se pudo guardar el clip.".into(), Instant::now()));
                    dirty = true;
                }
                Event::Error(message) => {
                    log::warn(&format!("grabadora: {message}"));
                    self.status = t("Reintentando…").into();
                    self.status_color = theme::WARN;
                    self.toast = Some(("La grabadora se esta reiniciando.".into(), Instant::now()));
                    dirty = true;
                }
                Event::Game(game) => {
                    self.game = game;
                    dirty = true;
                }
            }
        }
        while let Ok(command) = self.commands_rx.try_recv() {
            match command {
                GlobalCommand::Save => self.save_clip(),
                GlobalCommand::ToggleRecord => self.toggle_recording(),
                GlobalCommand::TogglePauseRecord => self.toggle_recording_pause(),
                GlobalCommand::StopRecord => self.stop_recording(),
                GlobalCommand::ToggleBuffer => self.toggle_buffer(),
                GlobalCommand::ToggleMic => {
                    self.cfg.mic_audio = !self.cfg.mic_audio;
                    self.changed = true;
                }
                GlobalCommand::Reload => {}

                GlobalCommand::SuspendHotkeys(_) => {}
                GlobalCommand::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        if dirty || self.last_tooltip != self.status {
            self.last_tooltip = self.status.clone();
            if let Some(tray) = &self.tray {
                let game = t(self.game.as_deref().unwrap_or("Escritorio"));
                tray.tooltip(&format!("Clipardos - {}\n{game}", self.status));
            }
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

    fn finish_frame(&mut self) {
        if self.changed || self.cfg != self.last {
            self.cfg.normalize();
            self.cfg.save();
            crate::app::mode::post_tray(crate::app::tray::WM_RELOAD, 0);
            autostart::set(self.cfg.start_with_windows);
            log::set_enabled(self.cfg.logging);
            self.last = self.cfg.clone();
            self.changed = false;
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
                            let mut quality = if cfg.bitrate_mbps <= 15 { 0 } else if cfg.bitrate_mbps <= 45 { 1 } else { 2 };
                            if theme::seg(ui, &mut quality, &[(0, "Baja"), (1, "Media"), (2, "Alta")]) {
                                cfg.bitrate_mbps = [10, 30, 60][quality as usize];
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
                (Some(note), _) => RichText::new(note.clone()).size(12.5).color(theme::WARN),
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
            if self.capturing.is_some() {
                self.end_hotkey_capture();
            }
            self.cfg.hotkey_save = base.hotkey_save;
            self.cfg.hotkey_record = base.hotkey_record;
            self.cfg.hotkey_pause_record = base.hotkey_pause_record;
            self.cfg.hotkey_stop_record = base.hotkey_stop_record;
            self.cfg.hotkey_buffer = base.hotkey_buffer;
            self.cfg.hotkey_mic = base.hotkey_mic;
            self.changed = true;
            self.hotkey_status_at = None;
            self.hotkey_note = Some("Se pusieron los atajos de fábrica.".into());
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
        self.capturing_at = Instant::now();
        self.hotkey_note = None;
        crate::app::mode::post_tray(crate::app::tray::WM_HOTKEY_SUSPEND, 1);
    }

    fn end_hotkey_capture(&mut self) {
        self.hotkey_note = None;
        if self.capturing.take().is_some() {
            crate::app::mode::post_tray(crate::app::tray::WM_HOTKEY_SUSPEND, 0);
        }
    }

    fn capture_hotkey(&mut self, ctx: &egui::Context) {
        let Some(slot) = self.capturing else { return };

        if self.capturing_at.elapsed() < Duration::from_millis(200) {
            ctx.request_repaint_after(Duration::from_millis(30));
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
                    if *key == egui::Key::Escape {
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
            Some(Pick::Cancel) => self.end_hotkey_capture(),
            Some(Pick::Invalid) => {
                self.hotkey_note = Some(
                    "Esa tecla sola se comería la tecla en todo Windows: usá F1 a F24 o combiná con Ctrl, Alt o Shift.".into(),
                );
                ctx.request_repaint_after(Duration::from_millis(15));
            }
            Some(Pick::Taken(text)) => self.apply_hotkey(slot, &text),
            None => ctx.request_repaint_after(Duration::from_millis(15)),
        }
    }

    fn apply_hotkey(&mut self, slot: HotkeySlot, text: &str) {
        let mut note = None;
        for other in HotkeySlot::ALL {
            if other != slot && self.hotkey(other) == text {
                *self.hotkey_mut(other) = String::new();
                note = Some(tf("«{}» quedó sin tecla porque usaba {}.", &[other.label(), &hotkey_pretty(text)]));
            }
        }
        *self.hotkey_mut(slot) = text.to_string();
        self.changed = true;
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
                        ui.add_sized([w, 26.0], egui::TextEdit::singleline(&mut cfg.filename_template).hint_text("Clipardos_{date}_{time}"));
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
                                ui.add_sized([ui.available_width() - 62.0, 24.0], egui::Slider::new(&mut cfg.bitrate_mbps, 5..=120).show_value(false));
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
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Clipardos · grabá, recortá y exportá en un solo lugar")).size(11.5).color(theme::MUTED));
        });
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

fn key_name(key: egui::Key) -> Option<String> {
    let name = key.name();
    let sirve = match name {
        "Left" | "Right" | "Up" | "Down" | "PageUp" | "PageDown" | "Home" | "End" | "Insert" | "Delete" | "Enter"
        | "Backspace" | "Tab" | "Space" => true,
        n if n.len() == 1 => n.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()),
        n => f_key_number(n).is_some(),
    };
    sirve.then(|| name.to_string())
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
    matches!(path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(), Some("mp4" | "mkv" | "mov" | "ts" | "webm"))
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

fn open_url(url: &str) {
    let _ = std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn();
}
