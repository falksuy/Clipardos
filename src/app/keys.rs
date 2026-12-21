use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering as AtomOrd};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetForegroundWindow, GetMessageW,
    GetWindowThreadProcessId, KBDLLHOOKSTRUCT, PeekMessageW, PostMessageW, PostThreadMessageW,
    RegisterClassW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HWND_MESSAGE, MSG,
    PM_NOREMOVE, WH_KEYBOARD_LL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_HOTKEY, WM_KEYDOWN,
    WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_USER, WNDCLASSW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};

use crate::config::Config;
use crate::log;
use crate::record::recorder::Command as RecorderCommand;

pub type SaveSink = Arc<Mutex<Option<Sender<RecorderCommand>>>>;

static ATAJOS: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());
static VENTANA: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static ULTIMO: Mutex<Option<(usize, i64)>> = Mutex::new(None);
static GANCHO_HELD: AtomicU32 = AtomicU32::new(0);

fn modificadores() -> u32 {
    let activo = |vk: u16| unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 };
    let mut mods = 0u32;
    if activo(VK_CONTROL.0) { mods |= MOD_CONTROL.0; }
    if activo(VK_SHIFT.0) { mods |= MOD_SHIFT.0; }
    if activo(VK_MENU.0) { mods |= MOD_ALT.0; }
    if activo(VK_LWIN.0) || activo(VK_RWIN.0) { mods |= MOD_WIN.0; }
    mods
}

fn current_mods(alt_down: bool) -> u32 {
    let mut mods = modificadores();
    if alt_down {
        mods |= MOD_ALT.0;
    }
    mods
}

fn window_mods(alt_down: bool) -> u32 {
    let activo = |vk: u16| unsafe { ((GetKeyState(vk as i32) | GetAsyncKeyState(vk as i32)) as u16 & 0x8000) != 0 };
    let mut mods = 0u32;
    if activo(VK_CONTROL.0) { mods |= MOD_CONTROL.0; }
    if activo(VK_SHIFT.0) { mods |= MOD_SHIFT.0; }
    if alt_down || activo(VK_MENU.0) { mods |= MOD_ALT.0; }
    if activo(VK_LWIN.0) || activo(VK_RWIN.0) { mods |= MOD_WIN.0; }
    mods
}

unsafe extern "system" fn gancho(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let msg = wparam.0 as u32;
        if msg == WM_KEYUP || msg == WM_SYSKEYUP {
            let _ = GANCHO_HELD.compare_exchange(info.vkCode, 0, AtomOrd::Relaxed, AtomOrd::Relaxed);
        } else if (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) && !is_modifier_vk(info.vkCode) {
            let prev = GANCHO_HELD.swap(info.vkCode, AtomOrd::Relaxed);
            if prev == info.vkCode && (GetAsyncKeyState(info.vkCode as i32) as u16 & 0x8000) != 0 {
                return CallNextHookEx(None, code, wparam, lparam);
            }
            let mods = current_mods((info.flags.0 & 0x20) != 0);
            if let Ok(lista) = ATAJOS.lock() {
                if let Some(index) = lista.iter().position(|(m, v)| *v == info.vkCode && *m == mods) {
                    let ventana = HWND(VENTANA.load(std::sync::atomic::Ordering::Relaxed) as *mut core::ffi::c_void);
                    if !ventana.is_invalid() {
                        let _ = PostMessageW(ventana, WM_HOTKEY, WPARAM(index + 1), LPARAM(0));
                    }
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
    tx: Sender<(String, Option<Sender<()>>)>,
    thread_id: u32,
    handle: Option<thread::JoinHandle<()>>,
}

impl HotkeyManager {
    pub fn start(cfg: &Config, commands: Sender<GlobalCommand>, save_sink: SaveSink, ctx: Option<egui::Context>) -> Self {
        let (tx, rx) = mpsc::channel::<(String, Option<Sender<()>>)>();
        let initial = combos(cfg);
        let (ready_tx, ready_rx) = mpsc::channel::<u32>();
        let handle = thread::spawn(move || run(initial, rx, commands, save_sink, ctx, ready_tx));
        let thread_id = ready_rx.recv().unwrap_or(0);
        Self { tx, thread_id, handle: Some(handle) }
    }

    pub fn update(&self, cfg: &Config) {
        let _ = self.tx.send((combos(cfg), None));
        unsafe { let _ = PostThreadMessageW(self.thread_id, WM_APP + 1, WPARAM(0), LPARAM(0)); }
    }

    pub fn clear_sync(&self) {
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let _ = self.tx.send((String::new(), Some(done_tx)));
        unsafe { let _ = PostThreadMessageW(self.thread_id, WM_APP + 1, WPARAM(0), LPARAM(0)); }
        let _ = done_rx.recv_timeout(Duration::from_millis(250));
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

fn run(
    initial: String,
    rx: mpsc::Receiver<(String, Option<Sender<()>>)>,
    commands: Sender<GlobalCommand>,
    save_sink: SaveSink,
    ctx: Option<egui::Context>,
    ready: mpsc::Sender<u32>,
) {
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
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_APP + 1 {
                let mut acks = Vec::new();
                let mut latest = None;
                while let Ok((next, ack)) = rx.try_recv() {
                    latest = Some(next);
                    if let Some(done) = ack {
                        acks.push(done);
                    }
                }
                if let Some(next) = latest {
                    register(hwnd, &next);
                }
                for done in acks {
                    let _ = done.send(());
                }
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

    if text.trim().is_empty() {
        if let Ok(mut actual) = ATAJOS.lock() { actual.clear(); }
        return;
    }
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
    if let Some(number) = key.strip_prefix("numpad").and_then(|n| n.parse::<u32>().ok()) {
        if number <= 9 { return Some(0x60 + number); }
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
        "capslock" => 0x14,
        "numlock" => 0x90,
        "scrolllock" => 0x91,
        "apps" | "menu" => 0x5D,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        ";" | "semicolon" => 0xBA,
        "=" | "equals" | "plus" => 0xBB,
        "," | "comma" => 0xBC,
        "-" | "minus" => 0xBD,
        "." | "period" => 0xBE,
        "/" | "slash" => 0xBF,
        "`" | "grave" | "backtick" => 0xC0,
        "[" | "lbracket" | "openbracket" => 0xDB,
        "\\" | "backslash" => 0xDC,
        "]" | "rbracket" | "closebracket" => 0xDD,
        "'" | "quote" => 0xDE,
        "|" => 0xDC,
        "<" | "oem102" => 0xE2,
        "*" | "multiply" => 0x6A,
        "add" => 0x6B,
        "subtract" => 0x6D,
        "decimal" => 0x6E,
        "divide" => 0x6F,
        _ => return None,
    })
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureEvent {
    Cancel,
    Invalid,
    Combo { text: String, mods: u32, vk: u32 },
}

struct CaptureQueue {
    events: VecDeque<CaptureEvent>,
    held: Option<u32>,
    last: Option<(u32, u32, Instant)>,
}

impl CaptureQueue {
    fn push_key(&mut self, mods: u32, vk: u32) -> bool {
        if self.last.is_some_and(|(m, k, at)| m == mods && k == vk && at.elapsed() < Duration::from_millis(120)) {
            return false;
        }
        let Some(event) = classify_capture_key(mods, vk) else {
            return false;
        };
        self.last = Some((mods, vk, Instant::now()));
        self.events.push_back(event);
        true
    }
}

struct CaptureShared {
    queue: Mutex<CaptureQueue>,
    ctx: egui::Context,
    pid: u32,
    thread_id: AtomicU32,
    stop: AtomicBool,
    focused: AtomicBool,
}

static NEXT_CAPTURE_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_CAPTURE: Mutex<Option<(u64, Arc<CaptureShared>)>> = Mutex::new(None);

pub struct CaptureHook {
    id: u64,
    shared: Arc<CaptureShared>,
}

impl CaptureHook {
    pub fn start(ctx: egui::Context) -> Self {
        let id = NEXT_CAPTURE_ID.fetch_add(1, AtomOrd::Relaxed);
        let shared = Arc::new(CaptureShared {
            queue: Mutex::new(CaptureQueue { events: VecDeque::new(), held: None, last: None }),
            ctx,
            pid: std::process::id(),
            thread_id: AtomicU32::new(0),
            stop: AtomicBool::new(false),
            focused: AtomicBool::new(true),
        });
        if let Ok(mut guard) = ACTIVE_CAPTURE.lock() {
            *guard = Some((id, shared.clone()));
        }
        let inside = shared.clone();
        let _ = thread::Builder::new()
            .name("clipardos-key-cap".into())
            .spawn(move || run_capture(id, inside));
        Self { id, shared }
    }

    pub fn set_focused(&self, focused: bool) {
        self.shared.focused.store(focused, AtomOrd::Release);
    }

    pub fn pop(&self) -> Option<CaptureEvent> {
        self.shared.queue.lock().ok()?.events.pop_front()
    }

    pub fn claim_fallback(&self, mods: u32, vk: u32) -> bool {
        let Ok(mut q) = self.shared.queue.lock() else { return true };
        if q.last.is_some_and(|(m, k, at)| m == mods && k == vk && at.elapsed() < Duration::from_millis(120)) {
            return false;
        }
        q.last = Some((mods, vk, Instant::now()));
        true
    }
}

impl Drop for CaptureHook {
    fn drop(&mut self) {
        self.shared.stop.store(true, AtomOrd::SeqCst);
        if let Ok(mut guard) = ACTIVE_CAPTURE.lock() {
            if guard.as_ref().is_some_and(|(cur, _)| *cur == self.id) {
                *guard = None;
            }
        }
        let tid = self.shared.thread_id.load(AtomOrd::SeqCst);
        if tid != 0 {
            unsafe { let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)); }
        }
    }
}

pub(crate) fn is_capturing() -> bool {
    ACTIVE_CAPTURE
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|(_, s)| !s.stop.load(AtomOrd::Acquire)))
        .unwrap_or(false)
}

pub(crate) fn classify_capture_key(mods: u32, vk: u32) -> Option<CaptureEvent> {
    if vk == 0x1B && mods == 0 {
        Some(CaptureEvent::Cancel)
    } else if let Some(text) = combo_from_vk(mods, vk) {
        Some(CaptureEvent::Combo { text, mods, vk })
    } else if vk_name(vk).is_some() {
        Some(CaptureEvent::Invalid)
    } else {
        None
    }
}

pub(crate) fn on_window_key(msg: u32, vk: u32, lparam: isize) -> bool {
    if is_modifier_vk(vk) {
        return false;
    }
    let mods = window_mods((lparam & (1 << 29)) != 0);
    if (vk == 0x09 && (mods == MOD_ALT.0 || mods == MOD_WIN.0)) || (vk == 0x73 && mods == MOD_ALT.0) {
        return false;
    }
    let active = ACTIVE_CAPTURE.lock().ok().and_then(|guard| guard.as_ref().map(|(_, s)| s.clone()));
    let Some(shared) = active else { return false };
    if shared.stop.load(AtomOrd::Acquire) {
        return false;
    }
    if (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) && (lparam & (1 << 30)) != 0 {
        return true;
    }
    let (accepted, pushed) = if let Ok(mut q) = shared.queue.lock() {
        let valid = classify_capture_key(mods, vk).is_some();
        let pushed = if valid { q.push_key(mods, vk) } else { false };
        (valid, pushed)
    } else {
        (false, false)
    };
    if pushed {
        shared.ctx.request_repaint();
    }
    accepted
}

fn run_capture(id: u64, shared: Arc<CaptureShared>) {
    unsafe {
        let mut init_msg = MSG::default();
        let _ = PeekMessageW(&mut init_msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        let thread_id = windows::Win32::System::Threading::GetCurrentThreadId();
        shared.thread_id.store(thread_id, AtomOrd::SeqCst);
        let mut hook = None;
        if !shared.stop.load(AtomOrd::SeqCst) {
            let module = windows::Win32::System::LibraryLoader::GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let instance = HINSTANCE::from(module);
            hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(capture_proc), instance, 0).ok();
        }
        shared.ctx.request_repaint();
        if let Some(hook) = hook {
            if !shared.stop.load(AtomOrd::SeqCst) {
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    if shared.stop.load(AtomOrd::Acquire) {
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let _ = UnhookWindowsHookEx(hook);
        }
        if let Ok(mut guard) = ACTIVE_CAPTURE.lock() {
            if guard.as_ref().is_some_and(|(cur, _)| *cur == id) {
                *guard = None;
            }
        }
    }
}

unsafe extern "system" fn capture_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let active = ACTIVE_CAPTURE.lock().ok().and_then(|guard| guard.as_ref().map(|(_, s)| s.clone()));
        if let Some(shared) = active {
            if shared.stop.load(AtomOrd::Acquire) {
                return CallNextHookEx(None, code, wparam, lparam);
            }
            let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let vk = info.vkCode;
            let msg = wparam.0 as u32;
            if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                if let Ok(mut q) = shared.queue.lock() {
                    if q.held == Some(vk) {
                        q.held = None;
                    }
                    if q.last.is_some_and(|(_, k, _)| k == vk) {
                        q.last = None;
                    }
                }
                return CallNextHookEx(None, code, wparam, lparam);
            }
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                if is_modifier_vk(vk) {
                    return CallNextHookEx(None, code, wparam, lparam);
                }
                let fg = GetForegroundWindow();
                let mut fg_pid = 0u32;
                if !fg.is_invalid() {
                    GetWindowThreadProcessId(fg, Some(&mut fg_pid));
                }
                if fg_pid != shared.pid && !(fg_pid == 0 && shared.focused.load(AtomOrd::Acquire)) {
                    return CallNextHookEx(None, code, wparam, lparam);
                }
                let mods = current_mods((info.flags.0 & 0x20) != 0);
                if (vk == 0x09 && (mods == MOD_ALT.0 || mods == MOD_WIN.0)) || (vk == 0x73 && mods == MOD_ALT.0) {
                    return CallNextHookEx(None, code, wparam, lparam);
                }
                let (consume, repaint) = if let Ok(mut q) = shared.queue.lock() {
                    if q.held == Some(vk) && (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 {
                        (true, false)
                    } else {
                        q.held = Some(vk);
                        let valid = classify_capture_key(mods, vk).is_some();
                        let pushed = if valid { q.push_key(mods, vk) } else { false };
                        (valid, pushed)
                    }
                } else {
                    (false, false)
                };
                if repaint {
                    shared.ctx.request_repaint();
                }
                if consume {
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(vk, 0x00 | 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5 | 0xE5 | 0xE7 | 0xFF)
}

pub(crate) fn standalone_vk(vk: u32) -> bool {
    (0x70..=0x87).contains(&vk)
        || matches!(vk, 0x2C | 0x13 | 0x21..=0x28 | 0x2D | 0x2E | 0x91)
}

pub(crate) fn vk_name(vk: u32) -> Option<String> {
    if (0x70..=0x87).contains(&vk) {
        return Some(format!("F{}", vk - 0x70 + 1));
    }
    if (0x60..=0x69).contains(&vk) {
        return Some(format!("Numpad{}", vk - 0x60));
    }
    if (0x41..=0x5A).contains(&vk) || (0x30..=0x39).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    Some(
        match vk {
            0x21 => "PageUp",
            0x22 => "PageDown",
            0x24 => "Home",
            0x23 => "End",
            0x2D => "Insert",
            0x2E => "Delete",
            0x2C => "PrintScreen",
            0x13 => "Pause",
            0x20 => "Space",
            0x09 => "Tab",
            0x0D => "Enter",
            0x08 => "Backspace",
            0x14 => "CapsLock",
            0x90 => "NumLock",
            0x91 => "ScrollLock",
            0x5D => "Apps",
            0x25 => "Left",
            0x26 => "Up",
            0x27 => "Right",
            0x28 => "Down",
            0x6A => "*",
            0x6B => "Add",
            0x6D => "Subtract",
            0x6E => "Decimal",
            0x6F => "Divide",
            0xBA => ";",
            0xBB => "=",
            0xBC => ",",
            0xBD => "-",
            0xBE => ".",
            0xBF => "/",
            0xC0 => "`",
            0xDB => "[",
            0xDC => "\\",
            0xDD => "]",
            0xDE => "'",
            0xE2 => "<",
            _ => return None,
        }
        .to_string(),
    )
}

pub(crate) fn combo_from_vk(mods: u32, vk: u32) -> Option<String> {
    let name = vk_name(vk)?;
    if mods == 0 && !standalone_vk(vk) {
        return None;
    }
    let mut text = String::new();
    if (mods & MOD_CONTROL.0) != 0 {
        text.push_str("Ctrl+");
    }
    if (mods & MOD_SHIFT.0) != 0 {
        text.push_str("Shift+");
    }
    if (mods & MOD_ALT.0) != 0 {
        text.push_str("Alt+");
    }
    if (mods & MOD_WIN.0) != 0 {
        text.push_str("Win+");
    }
    Some(text + &name)
}

pub(crate) fn probe(mods: u32, vk: u32) -> bool {
    unsafe {
        if RegisterHotKey(None, 0x434B, HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT.0), vk).is_ok() {
            let _ = UnregisterHotKey(None, 0x434B);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
pub(crate) static TEST_CAPTURE_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_vk_names_including_special_and_win_keys() {
        for (mods, vk, expected) in [
            (0, 0x76, "F7"),
            (0, 0x2C, "PrintScreen"),
            (0, 0x13, "Pause"),
            (MOD_CONTROL.0 | MOD_SHIFT.0, b'S' as u32, "Ctrl+Shift+S"),
            (MOD_CONTROL.0, 0x61, "Ctrl+Numpad1"),
            (MOD_WIN.0, b'G' as u32, "Win+G"),
            (MOD_ALT.0, 0x2E, "Alt+Delete"),
            (MOD_CONTROL.0, 0xE2, "Ctrl+<"),
        ] {
            let text = combo_from_vk(mods, vk).unwrap();
            assert_eq!(text, expected);
            assert_eq!(parse(&text), Some((mods, vk)));
        }
        assert_eq!(combo_from_vk(0, b'S' as u32), None);
        assert_eq!(combo_from_vk(0, 0x20), None);
    }

    #[test]
    fn duplicate_hotkey_detection_ignores_casing_and_spaces() {
        assert_eq!(parse("ctrl + f7"), parse("Ctrl+F7"));
        assert_eq!(parse(" shift + f10 "), parse("Shift+F10"));
    }

    #[test]
    fn window_key_capture_queues_events_without_hook_and_dedups_and_handles_specials() {
        let _test_guard = TEST_CAPTURE_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let ctx = egui::Context::default();
        let hook = CaptureHook::start(ctx);
        assert!(is_capturing());

        assert!(on_window_key(WM_KEYDOWN, 0x7A, 0));
        assert!(on_window_key(WM_KEYDOWN, 0x7A, 0));
        assert_eq!(
            hook.pop(),
            Some(CaptureEvent::Combo { text: "F11".into(), mods: 0, vk: 0x7A })
        );
        assert_eq!(hook.pop(), None);
        assert!(!hook.claim_fallback(0, 0x7A));
        assert!(hook.claim_fallback(0, 0x7B));

        assert!(on_window_key(WM_KEYDOWN, 0x7A, 1 << 30));
        assert_eq!(hook.pop(), None);

        assert!(on_window_key(WM_KEYUP, 0x2C, 0));
        assert_eq!(
            hook.pop(),
            Some(CaptureEvent::Combo { text: "PrintScreen".into(), mods: 0, vk: 0x2C })
        );

        assert!(on_window_key(WM_SYSKEYDOWN, 0x79, 1 << 29));
        assert_eq!(
            hook.pop(),
            Some(CaptureEvent::Combo { text: "Alt+F10".into(), mods: MOD_ALT.0, vk: 0x79 })
        );

        assert!(on_window_key(WM_KEYDOWN, b'A' as u32, 0));
        assert_eq!(hook.pop(), Some(CaptureEvent::Invalid));

        assert!(on_window_key(WM_KEYDOWN, 0x1B, 0));
        assert_eq!(hook.pop(), Some(CaptureEvent::Cancel));

        assert!(!on_window_key(WM_KEYDOWN, VK_CONTROL.0 as u32, 0));
        assert!(!on_window_key(WM_SYSKEYDOWN, 0x73, 1 << 29));

        drop(hook);
        assert!(!is_capturing());
    }

    #[test]
    fn probe_detects_already_registered_hotkey() {
        let mods = MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_ALT.0;
        let vk = 0x85u32;
        let (tx, rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let holder = thread::spawn(move || unsafe {
            let ok = RegisterHotKey(None, 1, HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT.0), vk).is_ok();
            let _ = tx.send(ok);
            let _ = stop_rx.recv();
            if ok {
                let _ = UnregisterHotKey(None, 1);
            }
        });
        let registered = rx.recv().unwrap();
        assert!(registered);
        assert!(!probe(mods, vk));
        let _ = stop_tx.send(());
        let _ = holder.join();
        assert!(probe(mods, vk));
    }
}
