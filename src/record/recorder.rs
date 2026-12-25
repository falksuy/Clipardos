use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, POINT, RECT, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, HMONITOR, MONITOR_DEFAULTTONULL};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentThread, SetEvent, SetPriorityClass, SetThreadPriority,
    WaitForMultipleObjects, HIGH_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_CREATION_FLAGS,
    THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};

use super::audio::{self, Audio, AudioBuf, EndpointWatcher, Source};
use super::buffer::Buffer;
use super::capture::Capture;
use super::clock::{now_100ns, Timer};
use super::convert::Converter;
use super::encoder::Encoder;
use super::game::Detector;
use super::mux;
use super::remux;
use super::sink::Recording;
use super::screen;
use super::wgc::Wgc;
use crate::config::Config;
use crate::log;
use crate::mf::{frames_at, soft_limit, Mf};

pub enum Command {
    Save,
    ToggleRecord,

    StopRecord,

    TogglePauseRecord,
    Update(Box<Config>),
    Stop,
}

pub enum Event {
    Started(String),
    Saved(PathBuf),
    SaveFailed(String),

    Recording(bool),

    RecordingPaused(bool),

    Recorded(PathBuf),
    RecordFailed(String),
    Error(String),
    Game(Option<String>),

    Levels([u8; 3]),

    Problem(Option<String>),
}

pub type Notify = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Recorder {
    tx: mpsc::Sender<Command>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Recorder {
    pub fn start(config: Config, notify: Notify) -> Self {
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("clipardos-recorder".into())
            .spawn(move || run(config, rx, notify))
            .ok();
        Self { tx, handle }
    }

    pub fn save(&self) { let _ = self.tx.send(Command::Save); }
    pub fn toggle_recording(&self) { let _ = self.tx.send(Command::ToggleRecord); }
    pub fn stop_recording(&self) { let _ = self.tx.send(Command::StopRecord); }
    pub fn toggle_pause_recording(&self) { let _ = self.tx.send(Command::TogglePauseRecord); }
    pub fn sender(&self) -> mpsc::Sender<Command> { self.tx.clone() }
    pub fn update(&self, config: Config) { let _ = self.tx.send(Command::Update(Box::new(config))); }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Stop);
        if let Some(handle) = self.handle.take() { let _ = handle.join(); }
    }
}

fn run(mut config: Config, rx: Receiver<Command>, notify: Notify) {
    let _mf = Mf::init();
    unsafe { let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL); }
    set_priority(&config.priority);

    let mut reanudar = false;
    loop {
        match session(&mut config, &rx, &notify, &mut reanudar) {
            Ok(true) => break,
            Ok(false) => {}
            Err(error) => {
                log::error(&format!("captura: {error:?}"));
                notify(Event::Error(error.to_string()));
                match rx.recv_timeout(Duration::from_secs(3)) {
                    Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                    Ok(Command::Update(next)) => config = *next,
                    Ok(Command::Save) => notify(Event::SaveFailed("La grabadora no está activa.".into())),
                    Ok(Command::ToggleRecord | Command::StopRecord | Command::TogglePauseRecord) => {}
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct AudioGoal {
    pid: Option<u32>,
    game_audio: bool,
    desktop_audio: bool,
    desktop_device: String,
    mic_audio: bool,
    mic_device: String,
}

impl AudioGoal {
    fn from_config(config: &Config, pid: Option<u32>) -> Self {
        Self {
            pid,
            game_audio: config.game_audio,
            desktop_audio: config.desktop_audio,
            desktop_device: config.desktop_device.clone(),
            mic_audio: config.mic_audio,
            mic_device: config.mic_device.clone(),
        }
    }
}

#[derive(Default)]
struct AudioShared {
    game: AudioBuf,
    desktop: AudioBuf,
    mic: AudioBuf,
    peaks: [u8; 3],
}

struct WakeEvent(HANDLE);
unsafe impl Send for WakeEvent {}
unsafe impl Sync for WakeEvent {}

impl WakeEvent {
    fn new() -> Result<Self> {
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null())? };
        Ok(Self(handle))
    }

    fn signal(&self) {
        unsafe { let _ = SetEvent(self.0); }
    }
}

impl Drop for WakeEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe { let _ = CloseHandle(self.0); }
        }
    }
}

struct ComGuard(bool);

impl ComGuard {
    fn new() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize(); }
        }
    }
}

#[derive(Default)]
struct WorkerChannel {
    audio: Option<Audio>,
    failed_source: Option<Source>,
    failed_at: i64,
    opened_at: i64,
    opened_gen: u64,
    fallback_end: i64,
}

impl WorkerChannel {
    fn ensure(&mut self, source: Option<Source>, now: i64, endpoint_gen: u64, name: &str) {
        let Some(source) = source else {
            self.audio = None;
            self.failed_source = None;
            self.failed_at = 0;
            return;
        };
        let follows_default = matches!(
            &source,
            Source::System(id) | Source::Mic(id) if id.is_empty()
        ) || matches!(&source, Source::Only(_) | Source::AllBut(_));
        if self.audio.as_ref().is_some_and(|a| a.source == source) {
            if !follows_default || self.opened_gen == endpoint_gen {
                return;
            }
            self.audio = None;
            self.failed_source = None;
            self.failed_at = 0;
        }
        if self.failed_source.as_ref() == Some(&source) && now < self.failed_at {
            return;
        }
        match Audio::open(source.clone()) {
            Ok(audio) => {
                log::log(&format!("audio {name}: {source:?}"));
                self.audio = Some(audio);
                self.failed_source = None;
                self.failed_at = 0;
                self.opened_at = now;
                self.opened_gen = endpoint_gen;
            }
            Err(error) => {
                audio::log_missing(name, &error);
                self.failed_source = Some(source);
                self.failed_at = now + 50_000_000;
                self.audio = None;
            }
        }
    }

    fn drain(
        &mut self,
        t0: i64,
        now: i64,
        batches: &mut Vec<(i64, usize, usize)>,
        pcm: &mut Vec<i16>,
    ) -> Option<u8> {
        let audio = self.audio.as_mut()?;
        match audio.poll_batch(t0, &mut self.fallback_end, batches, pcm) {
            Ok(()) => Some(audio.peak()),
            Err(error) => {
                log::warn(&format!("audio: {error}"));
                if now - self.opened_at < 10_000_000 {
                    self.failed_source = Some(audio.source.clone());
                    self.failed_at = now + 50_000_000;
                } else {
                    self.failed_source = None;
                    self.failed_at = 0;
                }
                self.audio = None;
                None
            }
        }
    }
}

fn push_batches(buf: &mut AudioBuf, batches: &[(i64, usize, usize)], pcm: &[i16]) {
    for &(pos, offset, frames) in batches {
        if offset == usize::MAX {
            buf.push_at(pos, None, frames);
        } else if let Some(slice) = pcm.get(offset..offset + frames * 2) {
            buf.push_at(pos, Some(slice), frames);
        }
    }
}

fn run_audio_worker(
    t0: i64,
    shared: Arc<Mutex<AudioShared>>,
    goal: Arc<Mutex<AudioGoal>>,
    stop: Arc<AtomicBool>,
    wake: Arc<WakeEvent>,
) {
    let _com = ComGuard::new();
    unsafe { let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST); }
    let endpoints = EndpointWatcher::new(wake.0);
    let mut game = WorkerChannel::default();
    let mut desktop = WorkerChannel::default();
    let mut mic = WorkerChannel::default();
    let mut g_batches = Vec::new();
    let mut d_batches = Vec::new();
    let mut m_batches = Vec::new();
    let mut g_pcm = Vec::new();
    let mut d_pcm = Vec::new();
    let mut m_pcm = Vec::new();

    while !stop.load(Ordering::Relaxed) {
        let now = now_100ns() - t0;
        let g_peak = game.drain(t0, now, &mut g_batches, &mut g_pcm);
        let d_peak = desktop.drain(t0, now, &mut d_batches, &mut d_pcm);
        let m_peak = mic.drain(t0, now, &mut m_batches, &mut m_pcm);
        if !g_batches.is_empty() || !d_batches.is_empty() || !m_batches.is_empty()
            || g_peak.is_some_and(|p| p > 0)
            || d_peak.is_some_and(|p| p > 0)
            || m_peak.is_some_and(|p| p > 0)
        {
            if let Ok(mut guard) = shared.lock() {
                push_batches(&mut guard.game, &g_batches, &g_pcm);
                push_batches(&mut guard.desktop, &d_batches, &d_pcm);
                push_batches(&mut guard.mic, &m_batches, &m_pcm);
                if let Some(p) = g_peak { guard.peaks[0] = guard.peaks[0].max(p); }
                if let Some(p) = d_peak { guard.peaks[1] = guard.peaks[1].max(p); }
                if let Some(p) = m_peak { guard.peaks[2] = guard.peaks[2].max(p); }
                game.fallback_end = guard.game.end();
                desktop.fallback_end = guard.desktop.end();
                mic.fallback_end = guard.mic.end();
            }
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let cfg = goal.lock().ok().map(|g| g.clone());
        if let Some(cfg) = cfg {
            let game_src = cfg.pid.filter(|_| cfg.game_audio).map(Source::Only);
            let desktop_src = if cfg.desktop_audio {
                Some(cfg.pid.map(Source::AllBut).unwrap_or_else(|| Source::System(cfg.desktop_device.clone())))
            } else {
                None
            };
            let mic_src = cfg.mic_audio.then(|| Source::Mic(cfg.mic_device.clone()));
            let render_gen = endpoints.as_ref().map_or(0, |w| w.render_gen());
            let capture_gen = endpoints.as_ref().map_or(0, |w| w.capture_gen());
            game.ensure(game_src, now, render_gen, "juego");
            desktop.ensure(desktop_src, now, render_gen, "escritorio");
            mic.ensure(mic_src, now, capture_gen, "micrófono");
        }
        let mut handles = Vec::with_capacity(4);
        handles.push(wake.0);
        for ch in [&game, &desktop, &mic] {
            if let Some(audio) = ch.audio.as_ref() {
                let h = audio.event_handle();
                if !h.is_invalid() {
                    handles.push(h);
                }
            }
        }
        let wait_ms = if game.audio.is_none() || desktop.audio.is_none() || mic.audio.is_none() { 50 } else { 200 };
        let _ = unsafe { WaitForMultipleObjects(&handles, false, wait_ms) };
        let _ = WAIT_OBJECT_0;
    }
}

struct AudioState {
    detector: Detector,
    shared: Arc<Mutex<AudioShared>>,
    goal: Arc<Mutex<AudioGoal>>,
    stop: Arc<AtomicBool>,
    wake: Arc<WakeEvent>,
    handle: Option<std::thread::JoinHandle<()>>,
    last_goal: Option<AudioGoal>,
}

struct AudioShot {
    game: AudioBuf,
    desktop: AudioBuf,
    mic: AudioBuf,
    name: Option<String>,
}

impl AudioState {
    fn new(config: &Config, t0: i64) -> Self {
        let mut detector = Detector::default();
        detector.refresh(0);
        let initial_goal = AudioGoal::from_config(config, detector.pid());
        let shared = Arc::new(Mutex::new(AudioShared::default()));
        let goal = Arc::new(Mutex::new(initial_goal.clone()));
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(WakeEvent::new().unwrap_or(WakeEvent(HANDLE::default())));
        let handle = if !wake.0.is_invalid() {
            let s = shared.clone();
            let g = goal.clone();
            let st = stop.clone();
            let w = wake.clone();
            std::thread::Builder::new()
                .name("clipardos-audio".into())
                .spawn(move || run_audio_worker(t0, s, g, st, w))
                .ok()
        } else {
            None
        };
        Self { detector, shared, goal, stop, wake, handle, last_goal: Some(initial_goal) }
    }

    fn snapshot(&self, name: Option<String>) -> AudioShot {
        if let Ok(guard) = self.shared.lock() {
            AudioShot {
                game: guard.game.clone(),
                desktop: guard.desktop.clone(),
                mic: guard.mic.clone(),
                name,
            }
        } else {
            AudioShot { game: AudioBuf::default(), desktop: AudioBuf::default(), mic: AudioBuf::default(), name }
        }
    }

    fn sync(&mut self, config: &Config) {
        let next = AudioGoal::from_config(config, self.detector.pid());
        if self.last_goal.as_ref() == Some(&next) {
            return;
        }
        if let Ok(mut guard) = self.goal.lock() {
            *guard = next.clone();
        }
        self.last_goal = Some(next);
        self.wake.signal();
    }

    fn peaks(&self) -> [u8; 3] {
        self.shared
            .lock()
            .map(|mut guard| std::mem::take(&mut guard.peaks))
            .unwrap_or([0; 3])
    }

    fn trim(&self, min_frame: i64) {
        if let Ok(mut guard) = self.shared.lock() {
            guard.game.trim_before(min_frame);
            guard.desktop.trim_before(min_frame);
            guard.mic.trim_before(min_frame);
        }
    }

    fn mix_range(&self, config: &Config, from: i64, to: i64) -> Option<Vec<i16>> {
        if !config.audio_on() { return None; }
        let guard = self.shared.lock().ok()?;
        mix_buffers(config, &guard.game, &guard.desktop, &guard.mic, from, to)
    }
}

impl Drop for AudioState {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake.signal();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn session(config: &mut Config, rx: &Receiver<Command>, notify: &Notify, reanudar: &mut bool) -> Result<bool> {
    let fps = config.fps.max(1);
    let frame_duration = 10_000_000i64 / fps as i64;
    let window = (config.capture_mode == crate::config::CaptureMode::Window && config.window_handle != 0)
        .then_some(windows::Win32::Foundation::HWND(config.window_handle as *mut _));

    let screen = if let Some(hwnd) = window {
        screen::nearest_to_window(hwnd)
    } else {
        screen::by_device(config.monitor_device.as_str())
    }
    .or_else(screen::primary)
    .ok_or_else(|| anyhow!("no hay monitores disponibles"))?;
    let captured_monitor = window.is_none().then_some(screen.handle);
    let captured_window = window.map(|h| h.0 as isize);
    log::log(&format!("capturando {}", screen.name));
    let mut capture = Capture::new(Some(&screen))?;

    let mut wgc = if window.is_some() || capture.hdr() {
        Wgc::new(&capture, window, &screen, config.capture_cursor).ok()
    } else {
        None
    };
    if let Some(w) = wgc.as_ref() {
        if window.is_some() {
            log::log("captura WGC");
        } else {
            log::log(&format!("captura de la pantalla por Windows en 16 bits (blanco normal a {:.0} nits)", capture.white_nits()));
        }
        let _ = w;
    } else if capture.hdr() {
        log::warn("HDR: no se pudo capturar en 16 bits, se graba en 8 bits y el color puede salir lavado");
    }
    if capture.hdr() && wgc.is_some() {

        capture.release();
    }
    let crop = window.and_then(|hwnd| screen::window_rect(hwnd.0 as isize as i64)).map(|rect| {
        let left = (rect.left - screen.rect.left).max(0);
        let top = (rect.top - screen.rect.top).max(0);
        let right = (rect.right - screen.rect.left).min(capture.width as i32);
        let bottom = (rect.bottom - screen.rect.top).min(capture.height as i32);
        windows::Win32::Foundation::RECT { left, top, right: right.max(left + 2), bottom: bottom.max(top + 2) }
    });
    let native = wgc.as_ref().map(|w| w.size).or_else(|| crop.map(|r| ((r.right - r.left).max(2) as u32, (r.bottom - r.top).max(2) as u32))).unwrap_or((capture.width, capture.height));
    let (width, height) = config.video_size(native);
    let bitrate = config.bitrate_mbps * 1_000_000;
    let mut encoder = Encoder::new(&capture.device, capture.luid, width, height, fps, bitrate, config)?;
    log::log(&format!("codificador: {} | {}x{} @ {} fps | {} Mbps", encoder.name, width, height, fps, config.bitrate_mbps));
    notify(Event::Started(encoder.name.clone()));

    let mut converter: Option<Converter> = None;
    let timer = Timer::new();
    let t0 = now_100ns();
    let mut audio_state = AudioState::new(config, t0);
    let mut last_visible_game = audio_state.detector.active_name(captured_monitor, captured_window);
    if let Some(name) = last_visible_game.as_ref() {
        log::log(&format!("juego: {name}"));
    }
    notify(Event::Game(last_visible_game.clone()));
    let mut buffer = Buffer::new(config);
    let mut output_packets = Vec::new();

    let mut last_packet = 0i64;
    let mut last_wgc_frame = 0i64;
    let mut last_display_check = 0i64;
    let mut last_cursor = cursor_pos();
    let mut cursor_moved_at = -1i64;
    let mut last_fg = foreground_hwnd();
    let mut last_pts = -1i64;
    let mut last_trim = 0i64;
    let mut needs_convert = true;
    let mut recording: Option<Recording> = None;

    let mut recording_paused = false;
    let mut pause_at = 0i64;
    let mut record_from = 0i64;

    let mut audio_written = -1i64;
    let mut last_levels = 0i64;
    let mut levels = [0f32; 3];
    let mut last_problem: Option<String> = None;
    let mut problem_at = 0i64;
    let mut deadline = now_100ns() - t0;

    if *reanudar {
        *reanudar = false;
        match start_recording(config, &encoder) {
            Ok(active) => {
                log::log(&format!("grabando en {} (se retoma tras rearmar)", active.path().display()));
                audio_written = -1;
                record_from = 0;
                recording = Some(active);
                encoder.force_keyframe();
                notify(Event::Recording(true));
            }
            Err(error) => {
                log::error(&format!("no se pudo retomar la grabación: {error:?}"));
                notify(Event::RecordFailed(error.to_string()));
            }
        }
    }

    loop {
        loop {
            match rx.try_recv() {
                Ok(Command::Stop) | Err(TryRecvError::Disconnected) => return Ok(true),
                Ok(Command::Save) => {
                    let now = now_100ns() - t0;
                    audio_state.detector.refresh(now);
                    audio_state.sync(config);
                    let visible_game = audio_state.detector.active_name(captured_monitor, captured_window);
                    if visible_game != last_visible_game {
                        log::log(&format!("juego: {}", visible_game.clone().unwrap_or_else(|| "ninguno".into())));
                        notify(Event::Game(visible_game.clone()));
                        last_visible_game = visible_game.clone();
                    }
                    save(&mut buffer, config, audio_state.snapshot(visible_game), &encoder, now, frame_duration, notify);
                }
                Ok(command @ (Command::ToggleRecord | Command::StopRecord)) => {
                    let stop_only = matches!(command, Command::StopRecord);
                    if stop_only && recording.is_none() { continue; }
                    let was_paused = recording_paused;
                    recording_paused = false;
                    match recording.take() {
                        Some(active) => {

                            let until = frames_at(now_100ns() - t0);
                            let audio_hasta = if was_paused { None } else { Some(until) };
                            terminar_grabacion(active, config, &audio_state, audio_written, audio_hasta, notify);
                        }
                        None => match start_recording(config, &encoder) {
                            Ok(active) => {
                                log::log(&format!("grabando en {}", active.path().display()));
                                audio_written = -1;
                                recording_paused = false;
                                record_from = 0;
                                recording = Some(active);
                                encoder.force_keyframe();
                                notify(Event::Recording(true));
                            }
                            Err(error) => {
                                log::error(&format!("no se pudo empezar a grabar: {error:?}"));
                                notify(Event::RecordFailed(error.to_string()));
                            }
                        },
                    }
                }
                Ok(Command::TogglePauseRecord) => {
                    let now = now_100ns() - t0;
                    if let Some(active) = recording.as_mut() {
                        if !recording_paused {

                            if active.frames() > 0 {
                                let until = frames_at(now);
                                if audio_written >= 0 && until > audio_written {
                                    if let Some(chunk) = audio_state.mix_range(config, audio_written, until) {
                                        let _ = active.audio(&chunk, audio_written);
                                    }
                                }
                                audio_written = until;
                            }
                            recording_paused = true;
                            pause_at = now;
                            notify(Event::RecordingPaused(true));
                        } else {
                            let delta = (now - pause_at).max(0);
                            if active.frames() > 0 {
                                active.skip(delta);
                                audio_written = frames_at(now);
                            } else {
                                audio_written = -1;
                            }
                            record_from = now;
                            recording_paused = false;
                            encoder.force_keyframe();
                            notify(Event::RecordingPaused(false));
                        }
                    }
                }
                Ok(Command::Update(next)) => {
                    if let Some(wgc) = wgc.as_mut() {
                        wgc.set_cursor(next.capture_cursor);
                    }
                    if next.buffer_disk != config.buffer_disk {
                        buffer = Buffer::new(&next);
                    }
                    *config = *next;
                    audio_state.sync(config);
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        let now = now_100ns() - t0;
        if audio_state.detector.poll(now) {
            audio_state.sync(config);
        }
        let visible_game = audio_state.detector.active_name(captured_monitor, captured_window);
        if visible_game != last_visible_game {
            log::log(&format!("juego: {}", visible_game.clone().unwrap_or_else(|| "ninguno".into())));
            notify(Event::Game(visible_game.clone()));
            last_visible_game = visible_game;
        }
        if wgc.as_ref().is_some_and(|w| w.is_closed()) {
            log::log("la captura de Windows se cerró: se rearma");
            cortar_para_rearmar(&mut recording, &mut recording_paused, reanudar, config, &audio_state, audio_written, now, notify);
            if now < 20_000_000 {
                std::thread::sleep(Duration::from_secs(2));
            }
            return Ok(false);
        }
        let nuevo = if let Some(wgc) = wgc.as_mut() {
            wgc.poll()?
        } else {
            capture.poll(config.capture_cursor)?
        };
        if nuevo && wgc.is_some() {
            last_wgc_frame = now;
        }
        if wgc.is_some() {
            let pos = cursor_pos();
            if pos != last_cursor {
                last_cursor = pos;
                if let Some(p) = pos {
                    if config.capture_cursor && point_in_rect(p, screen.rect) {
                        cursor_moved_at = now;
                    }
                }
            }
            let fg = foreground_hwnd();
            if fg != last_fg {
                last_fg = fg;
                if window_on_target(fg, captured_monitor, captured_window) {
                    cursor_moved_at = now;
                }
            }
        }

        if capture.view_changed || wgc.as_ref().is_some_and(|w| w.view_changed) {
            log::log("se rehace la captura con el nuevo tamaño de pantalla");
            cortar_para_rearmar(&mut recording, &mut recording_paused, reanudar, config, &audio_state, audio_written, now, notify);
            return Ok(false);
        }
        if now - last_display_check > 10_000_000 {
            last_display_check = now;
            if wgc.as_ref().is_some_and(|w| w.frame.is_some())
                && now - last_wgc_frame > 50_000_000
                && cursor_moved_at > last_wgc_frame
            {
                log::warn("captura WGC congelada sin entregar cuadros: se rearma");
                cortar_para_rearmar(&mut recording, &mut recording_paused, reanudar, config, &audio_state, audio_written, now, notify);
                return Ok(false);
            }
            if window.is_none() && !capture.factory_current() && display_changed(config, &screen, capture.hdr()) {
                log::log("cambió la configuración del monitor: se rearma");
                cortar_para_rearmar(&mut recording, &mut recording_paused, reanudar, config, &audio_state, audio_written, now, notify);
                return Ok(false);
            }
        }
        let frame = wgc.as_ref().and_then(|w| w.frame.as_ref()).or(capture.latest.as_ref());
        if let Some(frame) = frame {
            if !converter.as_ref().is_some_and(|c| c.is_for(frame)) {
                let active_crop = if wgc.is_some() { None } else { crop };
                converter = Some(Converter::new(&capture.device, &capture.context, frame, width, height, fps, 8, active_crop)?);
            }
        }

        if now - last_levels > 1_000_000 {
            last_levels = now;
            let peaks = audio_state.peaks();
            for (level, peak) in levels.iter_mut().zip(peaks) {
                *level = (peak as f32).max(*level * 0.45);
            }
            notify(Event::Levels([levels[0] as u8, levels[1] as u8, levels[2] as u8]));
        }

        if now - problem_at > 500_000 {
            problem_at = now;
            let problema = capture.problem().or_else(|| {
                (config.capture_mode == crate::config::CaptureMode::GamesOnly && !audio_state.detector.visible_on(captured_monitor, captured_window))
                    .then(|| "No hay ningún juego abierto: se está grabando una pantalla negra. Cambiá a «Pantalla» o abrí el juego.".to_string())
            });
            if problema != last_problem {
                last_problem = problema.clone();
                notify(Event::Problem(problema));
            }
        }

        if let Some(active) = recording.as_mut() {
            let safe = frames_at(now - 250_000);
            if !recording_paused && audio_written >= 0 && safe - audio_written >= 9_600 {
                if let Some(chunk) = audio_state.mix_range(config, audio_written, safe) {
                    if let Err(error) = active.audio(&chunk, audio_written) {
                        log::error(&format!("grabación (audio): {error:?}"));
                    }
                }
                audio_written = safe;
            }
        }
        encoder.poll(&mut output_packets)?;
        if !output_packets.is_empty() {
            last_packet = now;
            drain_packets(&mut output_packets, &mut recording, recording_paused, record_from, frame_duration, &mut audio_written, &mut buffer, notify);
        }

        if now - last_packet > 50_000_000 {
            let aviso = "La pantalla no está entregando imagen: revisá el monitor, el cable o el driver de video.".to_string();
            if last_problem.as_ref() != Some(&aviso) {
                log::warn(&format!("captura trabada hace {:.0} s sin entregar cuadros: se rearma", (now - last_packet) as f64 / 1e7));
                last_problem = Some(aviso.clone());
                notify(Event::Problem(Some(aviso)));
            }

            if rearmar_ahora() {
                cortar_para_rearmar(&mut recording, &mut recording_paused, reanudar, config, &audio_state, audio_written, now, notify);
                return Ok(false);
            }
        }

        let mut slot = now / frame_duration;
        let anterior = if last_pts < 0 { slot - 1 } else { last_pts / frame_duration };
        let wants_feed = nuevo || slot > anterior;
        if wants_feed && encoder.pending_input == 0 && converter.is_some() {
            let wait_limit = now + (frame_duration / 2).min(80_000);
            while encoder.pending_input == 0 && (now_100ns() - t0) < wait_limit {
                timer.sleep(5_000);
                encoder.poll(&mut output_packets)?;
                if !output_packets.is_empty() {
                    last_packet = now_100ns() - t0;
                    drain_packets(&mut output_packets, &mut recording, recording_paused, record_from, frame_duration, &mut audio_written, &mut buffer, notify);
                }
            }
            slot = (now_100ns() - t0) / frame_duration;
        }

        if (nuevo || slot > anterior) && encoder.pending_input > 0 {
            if let Some(converter) = converter.as_mut() {
                let texture = if config.capture_mode == crate::config::CaptureMode::GamesOnly && !audio_state.detector.visible_on(captured_monitor, captured_window) {
                    needs_convert = true;
                    converter.black()
                } else {
                    let t = converter.convert(nuevo || needs_convert)?;
                    needs_convert = false;
                    t
                };
                let pts = slot * frame_duration;
                if pts > last_pts {
                    encoder.feed(&texture, pts, frame_duration)?;
                    last_pts = pts;
                }
            }
        }

        let keep = config.seconds as i64 * 10_000_000;
        if now - last_trim > 500_000 {
            last_trim = now;
            buffer.trim(buffer.last_pts().unwrap_or(now) - keep);
            audio_state.trim(frames_at(now - keep - 20_000_000));
        }

        deadline += frame_duration;
        let ahora = now_100ns() - t0;
        if ahora - deadline > 2 * frame_duration { deadline = ahora; }
        timer.sleep(deadline - ahora);
    }
}

fn rearmar_ahora() -> bool {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ULTIMO: AtomicU64 = AtomicU64::new(0);
    let ahora = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let antes = ULTIMO.swap(ahora, Relaxed);
    ahora.saturating_sub(antes) >= 30
}

fn set_priority(name: &str) {
    let class = match name {
        "Baja" => PROCESS_CREATION_FLAGS(0x00004000),
        "Alta" => HIGH_PRIORITY_CLASS,
        _ => NORMAL_PRIORITY_CLASS,
    };
    unsafe { let _ = SetPriorityClass(GetCurrentProcess(), class); }
}

fn reservar_nombre(folder: &Path, name: &str) -> Option<(PathBuf, PathBuf)> {
    for index in 1..1000u32 {
        let path = if index == 1 { folder.join(format!("{name}.mp4")) } else { folder.join(format!("{name}_{index}.mp4")) };
        let staging = folder.join(format!(
            "{}.{}.mp4",
            path.file_stem().and_then(|s| s.to_str()).unwrap_or("clip"),
            crate::editor::library::TMP_TAG
        ));
        if path.exists() || staging.exists() {
            continue;
        }
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&staging) {
            Ok(_) => return Some((path, staging)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

fn save(buffer: &mut Buffer, config: &Config, audio: AudioShot, encoder: &Encoder, now: i64, frame_duration: i64, notify: &Notify) {
    let Some(video_type) = encoder.media_type_blob() else {
        notify(Event::SaveFailed("Todavía no hay video en el búfer.".into()));
        return;
    };
    let keep = config.seconds as i64 * 10_000_000;
    let referencia = buffer.last_pts().unwrap_or(now);
    let min_pts = referencia - keep;
    let Some(packets) = buffer.snapshot(min_pts) else {
        notify(Event::SaveFailed("Todavía no hay un clip disponible.".into()));
        return;
    };
    if packets.len() == 0 {
        notify(Event::SaveFailed("Todavía no hay un clip disponible.".into()));
        return;
    }
    let base = packets.first_pts();
    let end = packets.last_pts() + frame_duration;
    let corrimiento = (now - referencia).max(0);
    let game = audio.name.clone();
    let source = crate::i18n::t(&game.clone().unwrap_or_else(|| "Escritorio".into())).to_string();
    let folder = if config.subfolder_by_process {
        config.output_dir.join(&source)
    } else {
        config.output_dir.clone()
    };
    let _ = std::fs::create_dir_all(&folder);
    let name = config.output_name(&source, (end - base) as f64 / 10_000_000.0);

    let Some((path, staging)) = reservar_nombre(&folder, &name) else {
        notify(Event::SaveFailed("No se pudo crear el archivo del clip.".into()));
        return;
    };
    let config = config.clone();
    let notify = notify.clone();
    let sound_config = config.clone();
    std::thread::spawn(move || {
        let audio = mix_audio(&config, &audio, frames_at(base + corrimiento), frames_at(end + corrimiento));
        let job = mux::Job {
            path,
            staging,
            video_type,
            packets,
            base,
            frame_duration,
            audio,
            audio_bitrate_kbps: config.audio_bitrate_kbps,
        };
        match mux::write(job) {
            Ok(written) => {
                crate::ui_kit::sound::play(&sound_config);
                log::log(&format!("clip guardado: {}", written.display()));
                notify(Event::Saved(written));
            }
            Err(error) => {
                log::error(&format!("no se pudo guardar: {error:?}"));
                notify(Event::SaveFailed(error.to_string()));
            }
        }
    });
}

fn cortar_para_rearmar(recording: &mut Option<Recording>, paused: &mut bool, reanudar: &mut bool, config: &Config, audio_state: &AudioState, audio_written: i64, now: i64, notify: &Notify) {
    let Some(active) = recording.take() else { return };
    let seguir = !*paused;
    let audio_hasta = seguir.then(|| frames_at(now));
    *paused = false;
    terminar_grabacion(active, config, audio_state, audio_written, audio_hasta, notify);
    *reanudar = seguir;
}

fn terminar_grabacion(mut active: Recording, config: &Config, audio_state: &AudioState, audio_written: i64, audio_hasta: Option<i64>, notify: &Notify) {

    if active.frames() == 0 {
        log::log("grabación: se paró antes del primer cuadro, no se guarda nada");
        drop(active);
        notify(Event::Recording(false));
        notify(Event::RecordFailed("Se detuvo antes de grabar video: no se guardó nada.".into()));
        return;
    }
    if audio_written >= 0 {
        if let Some(until) = audio_hasta {
            if until > audio_written {
                if let Some(chunk) = audio_state.mix_range(config, audio_written, until) {
                    let _ = active.audio(&chunk, audio_written);
                }
            }
        }
    }
    match active.finish() {
        Ok((fragmentado, definitivo)) => {
            log::log(&format!("grabación terminada: {}", fragmentado.display()));
            notify(Event::Recording(false));
            let notify = notify.clone();
            std::thread::spawn(move || {
                match remux::a_mp4(&fragmentado, &definitivo) {
                    Ok(()) => {
                        let _ = std::fs::remove_file(&fragmentado);
                        notify(Event::Recorded(definitivo));
                    }
                    Err(error) => {

                        log::warn(&format!("grabación: no se pudo pasar a MP4 normal ({error:?}), queda el fragmentado"));
                        notify(Event::Recorded(fragmentado));
                    }
                }
            });
        }
        Err(error) => {
            log::error(&format!("grabación: {error:?}"));
            notify(Event::Recording(false));
            notify(Event::RecordFailed(error.to_string()));
        }
    }
}

fn start_recording(config: &Config, encoder: &Encoder) -> Result<Recording> {
    let Some(video_type) = encoder.media_type_blob() else {
        return Err(anyhow!("todavía no hay video codificado; esperá un segundo y probá de nuevo"));
    };
    let folder = config.output_dir.clone();
    std::fs::create_dir_all(&folder)?;
    let name = config.record_name();
    let mut path = folder.join(format!("{name}.mp4"));
    let mut index = 2;
    while path.exists() || path.with_extension("grabando.mp4").exists() {
        path = folder.join(format!("{name}_{index}.mp4"));
        index += 1;
    }
    Recording::open(path, &video_type, config.audio_bitrate_kbps, config.audio_on())
}

fn mix_buffers(config: &Config, game: &AudioBuf, desktop: &AudioBuf, mic: &AudioBuf, from: i64, to: i64) -> Option<Vec<i16>> {
    if !config.audio_on() { return None; }
    let frames = (to - from).max(0) as usize;
    let mut mix = vec![0f32; frames * 2];
    if config.game_audio { game.mix_into(&mut mix, from, config.game_volume as f32 / 100.0); }
    if config.desktop_audio { desktop.mix_into(&mut mix, from, config.desktop_volume as f32 / 100.0); }
    if config.mic_audio { mic.mix_into(&mut mix, from, config.mic_volume as f32 / 100.0); }
    let mut result = Vec::with_capacity(mix.len());
    for sample in mix {
        result.push(soft_limit(sample));
    }
    Some(result)
}

fn mix_audio(config: &Config, audio: &AudioShot, from: i64, to: i64) -> Option<Vec<i16>> {
    mix_buffers(config, &audio.game, &audio.desktop, &audio.mic, from, to)
}

fn cursor_pos() -> Option<POINT> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point).ok().map(|_| point) }
}

fn point_in_rect(point: POINT, rect: RECT) -> bool {
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

fn foreground_hwnd() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

fn window_on_target(hwnd: isize, target_monitor: Option<HMONITOR>, target_window: Option<isize>) -> bool {
    if hwnd == 0 {
        return false;
    }
    if let Some(w) = target_window {
        return w == hwnd;
    }
    let Some(target) = target_monitor else { return false };
    let mon = unsafe { MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONULL) };
    mon == target
}

fn display_changed(config: &Config, old: &screen::Screen, was_hdr: bool) -> bool {
    let next = if config.monitor_device.is_empty() {
        screen::primary()
    } else {
        screen::by_device(config.monitor_device.as_str()).or_else(screen::primary)
    };
    let Some(next) = next else { return true };
    if !next.name.eq_ignore_ascii_case(&old.name)
        || next.handle != old.handle
        || next.rect.left != old.rect.left
        || next.rect.top != old.rect.top
        || next.rect.right != old.rect.right
        || next.rect.bottom != old.rect.bottom
        || next.size() != old.size()
    {
        return true;
    }
    Capture::probe_hdr(&next.name).is_some_and(|hdr| hdr != was_hdr)
}

fn drain_packets(
    output_packets: &mut Vec<super::encoder::Packet>,
    recording: &mut Option<Recording>,
    recording_paused: bool,
    record_from: i64,
    frame_duration: i64,
    audio_written: &mut i64,
    buffer: &mut Buffer,
    notify: &Notify,
) {
    for packet in output_packets.drain(..) {
        if let Some(active) = recording.as_mut() {
            if recording_paused || packet.pts < record_from {
                buffer.push(packet);
                continue;
            }
            match active.video(&packet, frame_duration) {
                Ok(true) if *audio_written < 0 => *audio_written = frames_at(active.base()),
                Ok(_) => {}
                Err(error) => {
                    log::error(&format!("grabación: {error:?}"));
                    notify(Event::Recording(false));
                    notify(Event::RecordFailed(error.to_string()));
                    *recording = None;
                }
            }
        }
        buffer.push(packet);
    }
}
