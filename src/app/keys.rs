use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use eframe::egui;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KBDLLHOOKSTRUCT,
    PostMessageW, PostThreadMessageW, RegisterClassW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WH_KEYBOARD_LL, WM_APP, WM_HOTKEY,
    WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN, WNDCLASSW, HWND_MESSAGE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};

use crate::config::Config;
use crate::log;
use crate::record::recorder::Command as RecorderCommand;

pub type SaveSink = Arc<Mutex<Option<Sender<RecorderCommand>>>>;

static ATAJOS: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());
static VENTANA: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static ULTIMO: Mutex<Option<(usize, i64)>> = Mutex::new(None);

fn modificadores() -> u32 {
    let activo = |vk: u16| unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 };
    let mut mods = 0u32;
    if activo(VK_CONTROL.0) { mods |= MOD_CONTROL.0; }
    if activo(VK_SHIFT.0) { mods |= MOD_SHIFT.0; }
    if activo(VK_MENU.0) { mods |= MOD_ALT.0; }
    if activo(VK_LWIN.0) || activo(VK_RWIN.0) { mods |= MOD_WIN.0; }
    mods
}

unsafe extern "system" fn gancho(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && (wparam.0 == WM_KEYDOWN as usize || wparam.0 == WM_SYSKEYDOWN as usize) {
        let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let mods = modificadores();
        if let Ok(lista) = ATAJOS.lock() {
            if let Some(index) = lista.iter().position(|(m, v)| *v == info.vkCode && *m == mods) {
                let ventana = HWND(VENTANA.load(std::sync::atomic::Ordering::Relaxed) as *mut core::ffi::c_void);
                if !ventana.is_invalid() {
                    let _ = PostMessageW(ventana, WM_HOTKEY, WPARAM(index + 1), LPARAM(0));
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

#[derive(Clone, Copy, Debug)]
pub enum GlobalCommand {
    Save,
    ToggleRecord,
    TogglePauseRecord,
    StopRecord,
    ToggleBuffer,
    ToggleMic,
    Reload,

    SuspendHotkeys(bool),
    Quit,
}

pub struct HotkeyManager {
    tx: Sender<String>,
    thread_id: u32,
    handle: Option<thread::JoinHandle<()>>,
}

impl HotkeyManager {
    pub fn start(cfg: &Config, commands: Sender<GlobalCommand>, save_sink: SaveSink, ctx: Option<egui::Context>) -> Self {
        let (tx, rx) = mpsc::channel::<String>();
        let initial = combos(cfg);
        let (ready_tx, ready_rx) = mpsc::channel::<u32>();
        let handle = thread::spawn(move || run(initial, rx, commands, save_sink, ctx, ready_tx));
        let thread_id = ready_rx.recv().unwrap_or(0);
        Self { tx, thread_id, handle: Some(handle) }
    }

    pub fn update(&self, cfg: &Config) {
        let _ = self.tx.send(combos(cfg));
        unsafe { let _ = PostThreadMessageW(self.thread_id, WM_APP + 1, WPARAM(0), LPARAM(0)); }
    }

    pub fn clear(&self) {
        let _ = self.tx.send(String::new());
        unsafe { let _ = PostThreadMessageW(self.thread_id, WM_APP + 1, WPARAM(0), LPARAM(0)); }
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        unsafe { let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)); }
        if let Some(handle) = self.handle.take() { let _ = handle.join(); }
    }
}

fn combos(cfg: &Config) -> String {
    format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        cfg.hotkey_save, cfg.hotkey_record, cfg.hotkey_pause_record, cfg.hotkey_stop_record, cfg.hotkey_buffer, cfg.hotkey_mic
    )
}

fn run(initial: String, rx: mpsc::Receiver<String>, commands: Sender<GlobalCommand>, save_sink: SaveSink, ctx: Option<egui::Context>, ready: mpsc::Sender<u32>) {
    unsafe {
        let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let instance = HINSTANCE::from(module);
        let class_name = w!("ClipardosHotkeyWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class_name,
            w!("ClipardosAtajos"),
            WINDOW_STYLE::default(),
            0, 0, 0, 0,
            HWND_MESSAGE,
            None,
            instance,
            None,
        ) else { return; };
        VENTANA.store(hwnd.0 as isize, std::sync::atomic::Ordering::Relaxed);
        let thread_id = windows::Win32::System::Threading::GetCurrentThreadId();
        let _ = ready.send(thread_id);
        register(hwnd, &initial);
        let gancho_ll = SetWindowsHookExW(WH_KEYBOARD_LL, Some(gancho), instance, 0).ok();
        if gancho_ll.is_none() { log::warn("no se pudo instalar el gancho de teclado; los atajos pueden no andar dentro de los juegos"); }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_APP + 1 {
                if let Ok(next) = rx.try_recv() { register(hwnd, &next); }
                continue;
            }
            if msg.message == WM_HOTKEY {
                let ahora = crate::record::clock::now_100ns();
                if let Ok(mut ultimo) = ULTIMO.lock() {
                    if let Some((id, cuando)) = *ultimo {
                        if id == msg.wParam.0 && ahora - cuando < 3_000_000 { continue; }
                    }
                    *ultimo = Some((msg.wParam.0, ahora));
                }
                crate::log::log(&format!("atajo {}", msg.wParam.0));
                if msg.wParam.0 == 1 {
                    if let Some(sender) = save_sink.lock().ok().and_then(|sink| sink.clone()) {
                        if sender.send(RecorderCommand::Save).is_ok() { continue; }
                    }
                }
                let command = match msg.wParam.0 {
                    1 => Some(GlobalCommand::Save),
                    2 => Some(GlobalCommand::ToggleRecord),
                    3 => Some(GlobalCommand::TogglePauseRecord),
                    4 => Some(GlobalCommand::StopRecord),
                    5 => Some(GlobalCommand::ToggleBuffer),
                    6 => Some(GlobalCommand::ToggleMic),
                    _ => None,
                };
                if let Some(command) = command {
                    let _ = commands.send(command);
                    if let Some(ctx) = ctx.as_ref() {
                        crate::app::ui::wake(ctx);
                    }
                }
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Some(gancho_ll) = gancho_ll { let _ = UnhookWindowsHookEx(gancho_ll); }
        VENTANA.store(0, std::sync::atomic::Ordering::Relaxed);
        for id in 1..=6 { let _ = UnregisterHotKey(None, id); }
    }
}

unsafe fn register(_hwnd: HWND, text: &str) {
    for id in 1..=6 { let _ = UnregisterHotKey(None, id); }

    if text.trim().is_empty() { return; }
    let mut status: Vec<(usize, String, bool)> = Vec::new();
    let mut lista: Vec<(u32, u32)> = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        if let Some((mods, vk)) = parse(raw) {
            lista.push((mods, vk));
            let ok = RegisterHotKey(None, index as i32 + 1, HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT.0), vk).is_ok();
            if !ok {
                log::warn(&format!("no se pudo registrar el atajo {raw}"));
            } else {
                log::log(&format!("registrado {raw} id {}", index + 1));
            }
            status.push((index + 1, raw.to_string(), ok));
        } else {
            log::warn(&format!("atajo inválido: {raw}"));
            status.push((index + 1, raw.to_string(), false));
            lista.push((u32::MAX, u32::MAX));
        }
    }
    if let Ok(mut actual) = ATAJOS.lock() { *actual = lista; }
    write_status(&status);
}

fn write_status(status: &[(usize, String, bool)]) {
    let text: String = status
        .iter()
        .map(|(id, key, ok)| format!("{id}\t{key}\t{}\n", if *ok { "ok" } else { "ocupado" }))
        .collect();
    crate::config::write_atomic(&status_path(), &text);
}

pub fn status_path() -> std::path::PathBuf {
    crate::config::data_root().join("atajos.txt")
}

pub fn status() -> Vec<(usize, String, bool)> {
    let Ok(text) = std::fs::read_to_string(status_path()) else { return Vec::new() };
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let id = parts.next()?.parse().ok()?;
            let key = parts.next()?.to_string();
            let ok = parts.next()? == "ok";
            Some((id, key, ok))
        })
        .collect()
}

pub(crate) fn parse(text: &str) -> Option<(u32, u32)> {
    let mut mods = 0u32;
    let mut vk = 0u32;
    for part in text.split('+').map(|p| p.trim()) {
        if part.is_empty() { continue; }
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL.0,
            "alt" => mods |= MOD_ALT.0,
            "shift" => mods |= MOD_SHIFT.0,
            "win" => mods |= MOD_WIN.0,
            other => vk = vk_of(other)?,
        }
    }
    (vk != 0).then_some((mods, vk))
}

fn vk_of(key: &str) -> Option<u32> {
    if let Some(number) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&number) { return Some(0x70 + number - 1); }
    }
    if key.len() == 1 {
        let c = key.chars().next()?.to_ascii_uppercase();
        if c.is_ascii_alphabetic() || c.is_ascii_digit() { return Some(c as u32); }
    }
    Some(match key {
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "home" => 0x24,
        "end" => 0x23,
        "insert" => 0x2D,
        "delete" => 0x2E,
        "printscreen" | "imprpant" => 0x2C,
        "pause" => 0x13,
        "esc" | "escape" => 0x1B,
        "space" => 0x20,
        "tab" => 0x09,
        "enter" | "return" => 0x0D,
        "backspace" => 0x08,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        _ => return None,
    })
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
