use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;

use super::keys::{GlobalCommand, HotkeyManager, SaveSink};
use super::mode::post_tray;
use super::tray::{Tray, WM_RELOAD};
use crate::config::{self, Config};
use crate::i18n;
use crate::log;
use crate::record::recorder::{Event, Notify, Recorder};

pub fn running() -> bool {
    unsafe {
        match CreateMutexW(None, false, w!("Local\\Clipardos.Host")) {
            Ok(handle) => {
                let exists = GetLastError() == ERROR_ALREADY_EXISTS;
                let _ = windows::Win32::Foundation::CloseHandle(handle);
                exists
            }
            Err(_) => false,
        }
    }
}

pub fn run() {
    let Some(guard) = acquire() else { return };

    let mut cfg = config::load();
    i18n::aplicar(&cfg);
    let (commands_tx, commands_rx) = mpsc::channel::<GlobalCommand>();
    let save_sink: SaveSink = Arc::new(Mutex::new(None));
    let tray_slot: Arc<Mutex<Option<Tray>>> = Arc::new(Mutex::new(None));

    let mut recorder = start(&cfg, &save_sink, &tray_slot);
    log::log("grabadora en la bandeja (sin ventana)");

    let tray = Tray::start(commands_tx.clone(), save_sink.clone(), None);
    let tray_ok = tray.ok();
    if let Ok(mut slot) = tray_slot.lock() {
        *slot = Some(tray);
    }
    if !tray_ok {
        log::warn("no se pudo crear el ícono de la bandeja");
    }

    recuperar_grabaciones(&cfg.output_dir, &tray_slot);

    let hotkeys = HotkeyManager::start(
        &cfg,
        commands_tx.clone(),
        save_sink.clone(),
        None,
    );

    let mut suspended_until: Option<Instant> = None;
    loop {
        let command = match commands_rx.recv_timeout(Duration::from_millis(500)) {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if suspended_until.is_some_and(|until| Instant::now() >= until) {
            suspended_until = None;
            hotkeys.update(&cfg);
        }
        let Some(command) = command else { continue };
        match command {
            GlobalCommand::Save => match recorder.as_ref() {
                Some(recorder) => recorder.save(),
                None => log::warn("guardar: la grabadora está detenida"),
            },
            GlobalCommand::ToggleRecord => match recorder.as_ref() {
                Some(recorder) => recorder.toggle_recording(),
                None => log::warn("grabar: la grabadora está detenida"),
            },
            GlobalCommand::TogglePauseRecord => match recorder.as_ref() {
                Some(recorder) => recorder.toggle_pause_recording(),
                None => log::warn("pausar la grabación: la grabadora está detenida"),
            },
            GlobalCommand::StopRecord => match recorder.as_ref() {
                Some(recorder) => recorder.stop_recording(),
                None => log::warn("detener la grabación: la grabadora está detenida"),
            },
            GlobalCommand::ToggleBuffer => {
                recorder = match recorder.take() {
                    Some(recorder) => {
                        drop(recorder);
                        update_state(|s| { s.running = false; s.status = "En pausa".into(); });
                        None
                    }
                    None => start(&cfg, &save_sink, &tray_slot),
                };
            }
            GlobalCommand::ToggleMic => {
                cfg.mic_audio = !cfg.mic_audio;
                cfg.save();
                if let Some(recorder) = recorder.as_ref() {
                    recorder.update(cfg.clone());
                }
                post_tray(WM_RELOAD, 0);
            }
            GlobalCommand::Reload => {
                cfg = config::load();
                i18n::aplicar(&cfg);
                if let Some(recorder) = recorder.as_ref() {
                    recorder.update(cfg.clone());
                }
                if suspended_until.is_none() {
                    hotkeys.update(&cfg);
                }
            }
            GlobalCommand::SuspendHotkeys(suspend) => {
                if suspend {
                    hotkeys.clear();
                    suspended_until = Some(Instant::now() + Duration::from_secs(20));
                } else {
                    suspended_until = None;
                    hotkeys.update(&cfg);
                }
            }
            GlobalCommand::Quit => break,
        }
    }
    log::log("se cierra la grabadora");
    let _ = commands_tx.send(GlobalCommand::Quit);
    drop(recorder);
    let _ = save_sink;

    unsafe { let _ = windows::Win32::Foundation::CloseHandle(guard); }
    super::mode::Window::Settings.close();
    super::mode::Window::Editor.close();
}

pub fn open_window() {
    if super::mode::focus_window(super::mode::Window::Settings) {
        log::log("abrir ventana: ya estaba abierta");
        return;
    }
    log::log("abrir ventana: no hay ventana, la lanzo");
    if let Ok(exe) = std::env::current_exe() {
        match std::process::Command::new(exe).arg("--ventana").spawn() {
            Ok(_) => log::log("abrir ventana: proceso lanzado"),
            Err(error) => log::error(&format!("abrir ventana: {error}")),
        }
        std::thread::spawn(|| {
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if super::mode::focus_window(super::mode::Window::Settings) { break; }
            }
        });
    }
}

fn start(cfg: &Config, save_sink: &SaveSink, tray_slot: &Arc<Mutex<Option<Tray>>>) -> Option<Recorder> {
    let notify = notify(tray_slot.clone());
    let recorder = Recorder::start(cfg.clone(), notify);
    if let Ok(mut sink) = save_sink.lock() {
        *sink = Some(recorder.sender());
    }
    update_state(|s| { s.running = true; s.status = "Iniciando grabadora".into(); });
    Some(recorder)
}

fn acquire() -> Option<HANDLE> {
    let handle = unsafe { CreateMutexW(None, true, w!("Local\\Clipardos.Host")).ok() }?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        log::log("ya había una grabadora abierta");
        open_window();
        return None;
    }
    Some(handle)
}

pub fn state_path() -> std::path::PathBuf {
    config::data_root().join("estado.txt")
}

#[derive(Clone, Default)]
pub struct State {

    pub running: bool,
    pub game: String,
    pub status: String,

    pub recording: bool,

    pub recording_at: u64,

    pub recording_paused: bool,

    pub problem: String,
}

pub fn read_state() -> State {
    let text = std::fs::read_to_string(state_path()).unwrap_or_default();
    let mut lines = text.lines();
    let mut next = || lines.next().unwrap_or("").trim().to_string();
    let mut state = State {
        running: next() == "1",
        game: next(),
        status: next(),
        recording: next() == "1",
        problem: next(),
        recording_at: lines.next().unwrap_or("0").trim().parse().unwrap_or(0),
        recording_paused: lines.next().unwrap_or("0").trim() == "1",
    };

    if state.running && !running() {
        state.running = false;
        state.recording = false;
        state.recording_paused = false;
        state.problem.clear();
        state.recording_at = 0;
        state.status = "Detenida".into();
    }
    state
}

fn update_state(change: impl FnOnce(&mut State)) {
    let mut state = read_state();
    change(&mut state);
    let _ = std::fs::create_dir_all(config::data_root());
    let text = format!(
        "{}
{}
{}
{}
{}
{}
{}
",
        if state.running { 1 } else { 0 },
        state.game,
        state.status,
        if state.recording { 1 } else { 0 },
        state.problem,
        state.recording_at,
        if state.recording_paused { 1 } else { 0 }
    );
    config::write_atomic(&state_path(), &text);
}

pub fn levels_path() -> std::path::PathBuf {
    config::data_root().join("niveles.txt")
}

pub fn read_levels() -> [u8; 3] {
    let text = std::fs::read_to_string(levels_path()).unwrap_or_default();
    let mut levels = [0u8; 3];
    for (place, part) in levels.iter_mut().zip(text.split_whitespace()) {
        *place = part.parse().unwrap_or(0).min(100);
    }
    levels
}

fn recuperar_grabaciones(folder: &std::path::Path, tray_slot: &Arc<Mutex<Option<Tray>>>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let pendientes: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with(".grabando.mp4"))
        .collect();
    if pendientes.is_empty() {
        return;
    }
    log::log(&format!("recuperar: {} grabación(es) sin cerrar", pendientes.len()));
    let tray_slot = tray_slot.clone();
    std::thread::spawn(move || {
        for fragmentado in pendientes {
            let definitivo = fragmentado.with_extension("").with_extension("mp4");
            let nombre = definitivo.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            match crate::record::remux::a_mp4(&fragmentado, &definitivo) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&fragmentado);
                    log::log(&format!("recuperar: listo {nombre}"));
                    if let Ok(slot) = tray_slot.lock() {
                        if let Some(tray) = slot.as_ref() {
                            tray.notify("Grabación recuperada", &nombre);
                        }
                    }
                }
                Err(error) => log::warn(&format!("recuperar: {nombre} quedó como estaba ({error:?})")),
            }
        }
    });
}

fn notify(tray_slot: Arc<Mutex<Option<Tray>>>) -> Notify {

    let last_levels = Arc::new(std::sync::atomic::AtomicU32::new(u32::MAX));

    let buffering = Arc::new(Mutex::new(String::new()));
    Arc::new(move |event: Event| {
        let mut text: Option<String> = None;
        let mut globo: Option<(String, String)> = None;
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
                let status = format!("Grabando - {short}");
                if let Ok(mut slot) = buffering.lock() {
                    *slot = status.clone();
                }
                text = Some(format!("Clipardos - {}", crate::i18n::estado(&status)));
                update_state(|s| {
                    s.running = true;
                    s.status = status.clone();
                    s.problem.clear();
                });
            }
            Event::Saved(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                globo = Some(("Clip guardado".into(), name));
                let base = buffering.lock().map(|s| s.clone()).unwrap_or_default();
                text = Some(if base.is_empty() {
                    format!("Clipardos - {}", crate::i18n::estado("Listo"))
                } else {
                    format!("Clipardos - {base}")
                });
            }
            Event::SaveFailed(message) => {
                log::warn(&format!("no se pudo guardar: {message}"));
                texto_globo(&mut globo, "No se pudo guardar", &message);
                update_state(|s| s.problem = format!("{}: {message}", crate::i18n::t("No se pudo guardar el clip")));
            }
            Event::Error(message) => {
                log::error(&format!("grabadora: {message}"));
                texto_globo(&mut globo, "Error de la grabadora", &message);
                update_state(|s| {
                    s.running = false;
                    s.status = "Con problemas".into();
                    s.problem = message.clone();
                });
            }
            Event::Recording(on) => {
                let base = buffering.lock().map(|s| s.clone()).unwrap_or_default();
                text = Some(if on {
                    format!("Clipardos - {}", crate::i18n::estado("Grabando a archivo"))
                } else if base.is_empty() {
                    format!("Clipardos - {}", crate::i18n::estado("Listo"))
                } else {
                    format!("Clipardos - {base}")
                });
                if on {
                    globo = Some(("Grabando".into(), "Se está guardando todo en un archivo.".into()));
                }
                update_state(|s| {
                    s.recording = on;
                    s.recording_paused = false;
                    s.recording_at = if on { now_secs() } else { 0 };
                    s.status = if on {
                        "Grabando a archivo".into()
                    } else if s.running && !base.is_empty() {
                        format!("{base} · cerrando archivo")
                    } else if s.running {
                        "Buffer activo · cerrando archivo".into()
                    } else {
                        "Cerrando la grabación".into()
                    };
                });
            }
            Event::RecordingPaused(paused) => {
                update_state(|s| {
                    s.recording_paused = paused;
                    s.status = if paused { "Grabación en pausa".into() } else { "Grabando a archivo".into() };
                });
            }
            Event::Recorded(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                globo = Some(("Grabación terminada".into(), name));
                let base = buffering.lock().map(|s| s.clone()).unwrap_or_default();
                text = Some(if base.is_empty() {
                    format!("Clipardos - {}", crate::i18n::estado("Listo"))
                } else {
                    format!("Clipardos - {base}")
                });
                update_state(|s| {
                    s.recording = false;
                    s.recording_paused = false;
                    s.recording_at = 0;

                    s.status = if !s.running {
                        "Listo".into()
                    } else if base.is_empty() {
                        "Buffer activo".into()
                    } else {
                        base.clone()
                    };
                });
            }
            Event::RecordFailed(message) => {
                log::warn(&format!("no se pudo grabar: {message}"));
                texto_globo(&mut globo, "No se pudo grabar", &message);
                let base = buffering.lock().map(|s| s.clone()).unwrap_or_default();
                update_state(|s| {
                    s.recording = false;
                    s.recording_paused = false;
                    s.recording_at = 0;
                    s.status = if !s.running {
                        "Listo".into()
                    } else if base.is_empty() {
                        "Buffer activo".into()
                    } else {
                        base.clone()
                    };
                    s.problem = format!("{}: {message}", crate::i18n::t("No se pudo grabar"));
                });
            }
            Event::Levels(levels) => {
                let packed = (levels[0] as u32) << 16 | (levels[1] as u32) << 8 | levels[2] as u32;
                if last_levels.swap(packed, std::sync::atomic::Ordering::Relaxed) != packed {
                    config::write_atomic(&levels_path(), &format!("{} {} {}
", levels[0], levels[1], levels[2]));
                }
            }
            Event::Problem(message) => {
                let message = message.unwrap_or_default();
                if !message.is_empty() {
                    log::warn(&format!("sin poder grabar: {message}"));
                }
                update_state(|s| s.problem = message);
            }
            Event::Game(name) => {
                let label = format!("Clipardos - {}
{}", crate::i18n::t("Grabando"), crate::i18n::t(&name.clone().unwrap_or_else(|| "Escritorio".into())));
                text = Some(label);
                let base = buffering.lock().map(|s| s.clone()).unwrap_or_default();
                update_state(|s| {
                    s.running = true;
                    s.game = name.clone().unwrap_or_default();

                    s.status = if base.is_empty() { "Grabando".into() } else { base.clone() };
                });
            }
        }
        if let Ok(slot) = tray_slot.lock() {
            if let Some(tray) = slot.as_ref() {
                if let Some(text) = text {
                    tray.tooltip(&text);
                }
                if let Some((title, body)) = globo {
                    tray.notify(&title, &body);
                }
            }
        }
    })
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn texto_globo(globo: &mut Option<(String, String)>, title: &str, body: &str) {
    *globo = Some((title.to_string(), body.to_string()));
}
