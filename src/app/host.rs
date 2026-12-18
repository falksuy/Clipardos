use std::sync::atomic::{fence, AtomicU32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS, FILE_MAP_READ,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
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
    init_ipc();
    let mut cfg = config::load();
    i18n::aplicar(&cfg);
    let (commands_tx, commands_rx) = mpsc::channel::<GlobalCommand>();
    let save_sink: SaveSink = Arc::new(Mutex::new(None));
    let tray_slot: Arc<Mutex<Option<Tray>>> = Arc::new(Mutex::new(None));

    let open_after_save = Arc::new(std::sync::atomic::AtomicBool::new(cfg.open_folder_after_save));
    let mut recorder = start(&cfg, &save_sink, &tray_slot, &open_after_save);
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
            set_hotkeys_suspended(false);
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
                    None => start(&cfg, &save_sink, &tray_slot, &open_after_save),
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
                open_after_save.store(cfg.open_folder_after_save, Ordering::Relaxed);
                i18n::aplicar(&cfg);
                if let Some(recorder) = recorder.as_ref() {
                    recorder.update(cfg.clone());
                }
                if suspended_until.is_none() {
                    set_hotkeys_suspended(false);
                    hotkeys.update(&cfg);
                }
            }
            GlobalCommand::SuspendHotkeys(suspend) => {
                if suspend {
                    hotkeys.clear_sync();
                    set_hotkeys_suspended(true);
                    suspended_until = Some(Instant::now() + Duration::from_secs(20));
                } else {
                    suspended_until = None;
                    set_hotkeys_suspended(false);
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

fn start(cfg: &Config, save_sink: &SaveSink, tray_slot: &Arc<Mutex<Option<Tray>>>, open_after_save: &Arc<std::sync::atomic::AtomicBool>) -> Option<Recorder> {
    let notify = notify(tray_slot.clone(), open_after_save.clone());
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

const IPC_MAGIC: u32 = 0x434C_4950;
const IPC_NAME: windows::core::PCWSTR = w!("Local\\Clipardos.Ipc.v1");

#[repr(C)]
struct SharedBlock {
    magic: u32,
    seq: AtomicU32,
    running: u8,
    recording: u8,
    recording_paused: u8,
    levels: [u8; 3],
    hotkeys_suspended: u8,
    _pad: u8,
    recording_at: u64,
    game_len: u16,
    status_len: u16,
    problem_len: u16,
    _pad2: u16,
    game: [u8; 256],
    status: [u8; 256],
    problem: [u8; 512],
}

struct Mapping {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Mapping {
    fn create() -> Option<Self> {
        unsafe {
            let size = std::mem::size_of::<SharedBlock>().max(4096) as u32;
            let handle = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, size, IPC_NAME).ok()?;
            let view = MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, std::mem::size_of::<SharedBlock>());
            if view.Value.is_null() {
                let _ = CloseHandle(handle);
                return None;
            }
            let block = &mut *(view.Value as *mut SharedBlock);
            if block.magic != IPC_MAGIC {
                std::ptr::write_bytes(view.Value, 0, std::mem::size_of::<SharedBlock>());
                block.magic = IPC_MAGIC;
            }
            Some(Self { handle, view })
        }
    }

    fn open_read() -> Option<Self> {
        unsafe {
            let handle = OpenFileMappingW(FILE_MAP_READ.0, false, IPC_NAME).ok()?;
            let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, std::mem::size_of::<SharedBlock>());
            if view.Value.is_null() {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle, view })
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

static IPC_WRITER: OnceLock<Mutex<Option<Mapping>>> = OnceLock::new();

fn init_ipc() {
    let cell = IPC_WRITER.get_or_init(|| Mutex::new(Mapping::create()));
    if let Ok(mut guard) = cell.lock() {
        if guard.is_none() {
            *guard = Mapping::create();
        }
    }
}

fn copy_str(dst: &mut [u8], s: &str) -> u16 {
    let bytes = s.as_bytes();
    let mut n = bytes.len().min(dst.len());
    while n > 0 && !s.is_char_boundary(n) {
        n -= 1;
    }
    dst[..n].copy_from_slice(&bytes[..n]);
    n as u16
}

fn read_str(src: &[u8], len: u16) -> String {
    let n = (len as usize).min(src.len());
    String::from_utf8_lossy(&src[..n]).into_owned()
}

fn write_ipc(f: impl FnOnce(&mut SharedBlock)) {
    let cell = IPC_WRITER.get_or_init(|| Mutex::new(Mapping::create()));
    let Ok(guard) = cell.lock() else { return };
    let Some(map) = guard.as_ref() else { return };
    unsafe {
        let block = &mut *(map.view.Value as *mut SharedBlock);
        let seq = block.seq.load(Ordering::Relaxed).wrapping_add(1) | 1;
        block.seq.store(seq, Ordering::Release);
        fence(Ordering::Release);
        f(block);
        fence(Ordering::Release);
        block.seq.store(seq.wrapping_add(1), Ordering::Release);
    }
}

fn read_ipc<T>(f: impl Fn(&SharedBlock) -> T) -> Option<T> {
    let map = Mapping::open_read()?;
    unsafe {
        let block = &*(map.view.Value as *const SharedBlock);
        if block.magic != IPC_MAGIC {
            return None;
        }
        for _ in 0..8 {
            let s1 = block.seq.load(Ordering::Acquire);
            if s1 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            fence(Ordering::Acquire);
            let value = f(block);
            fence(Ordering::Acquire);
            if block.seq.load(Ordering::Acquire) == s1 {
                return Some(value);
            }
        }
    }
    None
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
    let mut state = read_ipc(|block| State {
        running: block.running != 0,
        game: read_str(&block.game, block.game_len),
        status: read_str(&block.status, block.status_len),
        recording: block.recording != 0,
        problem: read_str(&block.problem, block.problem_len),
        recording_at: block.recording_at,
        recording_paused: block.recording_paused != 0,
    })
    .unwrap_or_default();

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
    write_ipc(|block| {
        block.running = if state.running { 1 } else { 0 };
        block.recording = if state.recording { 1 } else { 0 };
        block.recording_paused = if state.recording_paused { 1 } else { 0 };
        block.recording_at = state.recording_at;
        block.game_len = copy_str(&mut block.game, &state.game);
        block.status_len = copy_str(&mut block.status, &state.status);
        block.problem_len = copy_str(&mut block.problem, &state.problem);
    });
}

pub fn read_levels() -> [u8; 3] {
    read_ipc(|block| [block.levels[0].min(100), block.levels[1].min(100), block.levels[2].min(100)]).unwrap_or([0; 3])
}

pub fn hotkeys_suspended() -> bool {
    read_ipc(|block| block.hotkeys_suspended != 0).unwrap_or(false)
}

fn set_hotkeys_suspended(suspended: bool) {
    write_ipc(|block| {
        block.hotkeys_suspended = if suspended { 1 } else { 0 };
    });
}

fn update_levels(levels: [u8; 3]) {
    write_ipc(|block| {
        block.levels = [levels[0].min(100), levels[1].min(100), levels[2].min(100)];
    });
}

fn scan_pending_recordings(folder: &std::path::Path, pendientes: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let tmp_marker = format!(".{}.mp4", crate::editor::library::TMP_TAG);
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Ok(sub) = std::fs::read_dir(&path) {
                for sub_entry in sub.flatten() {
                    let sub_path = sub_entry.path();
                    let name = sub_path.to_string_lossy();
                    if name.ends_with(".grabando.mp4") {
                        pendientes.push(sub_path);
                    } else if name.ends_with(&tmp_marker) {
                        let _ = std::fs::remove_file(&sub_path);
                    }
                }
            }
            continue;
        }
        let name = path.to_string_lossy();
        if name.ends_with(".grabando.mp4") {
            pendientes.push(path);
        } else if name.ends_with(&tmp_marker) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn recuperar_grabaciones(folder: &std::path::Path, tray_slot: &Arc<Mutex<Option<Tray>>>) {
    let mut pendientes = Vec::new();
    scan_pending_recordings(folder, &mut pendientes);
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

fn notify(tray_slot: Arc<Mutex<Option<Tray>>>, open_after_save: Arc<std::sync::atomic::AtomicBool>) -> Notify {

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
                if open_after_save.load(Ordering::Relaxed) {
                    if let Some(parent) = path.parent() {
                        crate::ui_kit::window::open_folder(parent);
                    }
                }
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
                if open_after_save.load(Ordering::Relaxed) {
                    if let Some(parent) = path.parent() {
                        crate::ui_kit::window::open_folder(parent);
                    }
                }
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
                    update_levels(levels);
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
