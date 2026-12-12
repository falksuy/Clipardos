use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, SetPriorityClass, SetThreadPriority, HIGH_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_CREATION_FLAGS, THREAD_PRIORITY_ABOVE_NORMAL};

use super::audio::{self, Audio, AudioBuf, Source};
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
use crate::mf::{frames_at, Mf};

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

#[derive(Default)]
struct Channel {
    audio: Option<Audio>,
    buffer: AudioBuf,
    failed_at: i64,
}

impl Channel {
    fn close(&mut self) {
        self.audio = None;
        self.buffer = AudioBuf::default();
    }

    fn ensure(&mut self, source: Option<Source>, now: i64, name: &str) {
        let Some(source) = source else { self.close(); return; };
        if self.audio.as_ref().is_some_and(|a| a.source == source) { return; }
        if now < self.failed_at { return; }
        match Audio::open(source.clone()) {
            Ok(audio) => {
                log::log(&format!("audio {name}: {source:?}"));
                self.audio = Some(audio);
                self.failed_at = 0;
            }
            Err(error) => {
                audio::log_missing(name, &error);
                self.failed_at = now + 50_000_000;
                self.close();
            }
        }
    }

    fn peak(&mut self) -> u8 {
        self.audio.as_mut().map(|audio| audio.peak()).unwrap_or(0)
    }

    fn poll(&mut self, t0: i64) {
        if let Some(audio) = self.audio.as_mut() {
            if let Err(error) = audio.poll(&mut self.buffer, t0) {
                log::warn(&format!("audio: {error}"));
                self.audio = None;
            }
        }
    }
}

struct AudioState {
    game: Channel,
    desktop: Channel,
    mic: Channel,
    detector: Detector,
    last_sync: i64,
}

struct AudioShot {
    game: AudioBuf,
    desktop: AudioBuf,
    mic: AudioBuf,
    name: Option<String>,
}

impl AudioState {

    fn snapshot(&self) -> AudioShot {
        AudioShot { game: self.game.buffer.clone(), desktop: self.desktop.buffer.clone(), mic: self.mic.buffer.clone(), name: self.detector.name() }
    }

    fn new() -> Self {
        Self { game: Channel::default(), desktop: Channel::default(), mic: Channel::default(), detector: Detector::default(), last_sync: i64::MIN / 2 }
    }

    fn sync(&mut self, config: &Config, now: i64) {
        if now - self.last_sync < 20_000_000 { return; }
        self.last_sync = now;
        let pid = self.detector.pid();

        let game = pid.filter(|_| config.game_audio).map(Source::Only);
        let desktop = if config.desktop_audio {
            Some(pid.map(Source::AllBut).unwrap_or_else(|| Source::System(config.desktop_device.clone())))
        } else {
            None
        };
        let mic = config.mic_audio.then(|| Source::Mic(config.mic_device.clone()));
        self.game.ensure(game, now, "juego");
        self.desktop.ensure(desktop, now, "escritorio");
        self.mic.ensure(mic, now, "micrófono");
    }

    fn peaks(&mut self) -> [u8; 3] {
        [self.game.peak(), self.desktop.peak(), self.mic.peak()]
    }

    fn poll(&mut self, t0: i64) {
        self.game.poll(t0);
        self.desktop.poll(t0);
        self.mic.poll(t0);
    }

    fn trim(&mut self, min_frame: i64) {
        self.game.buffer.trim_before(min_frame);
        self.desktop.buffer.trim_before(min_frame);
        self.mic.buffer.trim_before(min_frame);
    }
}

fn session(config: &mut Config, rx: &Receiver<Command>, notify: &Notify, reanudar: &mut bool) -> Result<bool> {
    let fps = config.fps.max(1);
    let frame_duration = 10_000_000i64 / fps as i64;
    let mut detector = Detector::default();
    detector.poll(0);
    let window = (config.capture_mode == crate::config::CaptureMode::Window && config.window_handle != 0)
        .then_some(windows::Win32::Foundation::HWND(config.window_handle as *mut _));

    let screen = if let Some(hwnd) = window {
        screen::nearest_to_window(hwnd)
    } else {
        screen::by_device(config.monitor_device.as_str())
    }
    .or_else(screen::primary)
    .ok_or_else(|| anyhow!("no hay monitores disponibles"))?;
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
    let mut audio_state = AudioState::new();
    audio_state.sync(config, 0);
    let mut buffer = Buffer::new(config);
    let mut output_packets = Vec::new();

    let mut last_packet = 0i64;
    let mut last_pts = -1i64;
    let mut last_trim = 0i64;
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
                    save(&mut buffer, config, audio_state.snapshot(), &encoder, now, frame_duration, notify);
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
                                    if let Some(chunk) = mix_buffers(config, &audio_state.game.buffer, &audio_state.desktop.buffer, &audio_state.mic.buffer, audio_written, until) {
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

                    if next.buffer_disk != config.buffer_disk {
                        buffer = Buffer::new(&next);
                    }
                    *config = *next;
                    audio_state.sync(config, now_100ns() - t0);
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        let now = now_100ns() - t0;
        if audio_state.detector.poll(now) {
            let name = audio_state.detector.name();
            log::log(&format!("juego: {}", name.clone().unwrap_or_else(|| "ninguno".into())));
            notify(Event::Game(name));
            audio_state.sync(config, now);
        }
        let nuevo = if let Some(wgc) = wgc.as_mut() {
            wgc.poll()?
        } else {
            capture.poll()?
        };

        if capture.view_changed || wgc.as_ref().is_some_and(|w| w.view_changed) {
            log::log("se rehace la captura con el nuevo tamaño de pantalla");
            cortar_para_rearmar(&mut recording, &mut recording_paused, reanudar, config, &audio_state, audio_written, now, notify);
            return Ok(false);
        }
        let frame = wgc.as_ref().and_then(|w| w.frame.as_ref()).or(capture.latest.as_ref());
        if let Some(frame) = frame {
            if !converter.as_ref().is_some_and(|c| c.is_for(frame)) {
                let active_crop = if wgc.is_some() { None } else { crop };
                converter = Some(Converter::new(&capture.device, &capture.context, frame, width, height, fps, 8, active_crop)?);
            }
        }
        audio_state.poll(t0);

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
                (config.capture_mode == crate::config::CaptureMode::GamesOnly && !audio_state.detector.visible())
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
                if let Some(chunk) = mix_buffers(config, &audio_state.game.buffer, &audio_state.desktop.buffer, &audio_state.mic.buffer, audio_written, safe) {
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
        }
        for packet in output_packets.drain(..) {

            if let Some(active) = recording.as_mut() {

                if recording_paused || packet.pts < record_from {
                    buffer.push(packet);
                    continue;
                }
                match active.video(&packet, frame_duration) {
                    Ok(true) if audio_written < 0 => audio_written = frames_at(active.base()),
                    Ok(_) => {}
                    Err(error) => {
                        log::error(&format!("grabación: {error:?}"));
                        notify(Event::Recording(false));
                        notify(Event::RecordFailed(error.to_string()));
                        recording = None;
                    }
                }
            }
            buffer.push(packet);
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

        let slot = now / frame_duration;
        let anterior = if last_pts < 0 { slot - 1 } else { last_pts / frame_duration };

        if (nuevo || slot > anterior) && encoder.pending_input > 0 {
            if let Some(converter) = converter.as_mut() {
                let texture = if config.capture_mode == crate::config::CaptureMode::GamesOnly && !audio_state.detector.visible() {
                    converter.black()
                } else {
                    converter.convert()?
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

fn reservar_nombre(folder: &Path, name: &str) -> Option<PathBuf> {
    for index in 1..1000u32 {
        let path = if index == 1 { folder.join(format!("{name}.mp4")) } else { folder.join(format!("{name}_{index}.mp4")) };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Some(path),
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

    let Some(path) = reservar_nombre(&folder, &name) else {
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
                if let Some(chunk) = mix_buffers(config, &audio_state.game.buffer, &audio_state.desktop.buffer, &audio_state.mic.buffer, audio_written, until) {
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

fn soft_limit(sample: f32) -> i16 {
    const MAX: f32 = i16::MAX as f32;
    const KNEE: f32 = MAX * 0.95;
    let level = sample.abs();
    if level <= KNEE {
        return sample.round().clamp(i16::MIN as f32, MAX) as i16;
    }
    let over = ((level - KNEE) / (MAX - KNEE)).max(0.0);
    let limited = KNEE + (MAX - KNEE) * (1.0 - (-over * 4.0).exp());
    (limited.min(MAX) * sample.signum()) as i16
}
