use std::sync::mpsc::{self, Sender};
use std::thread;

use eframe::egui;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetMessageW, LoadIconW, PostMessageW, PostThreadMessageW, RegisterClassW,
    RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenu, TranslateMessage, IDI_APPLICATION,
    MF_SEPARATOR, MF_STRING, MSG, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CONTEXTMENU,
    WM_LBUTTONDBLCLK, WM_NULL, WM_QUIT, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW,
};

use super::keys::{GlobalCommand, SaveSink};
use crate::record::recorder::Command as RecorderCommand;

const ICON_ID: u32 = 1;
const CALLBACK: u32 = WM_APP + 2;
const UPDATE: u32 = WM_APP + 3;

pub const WM_RELOAD: u32 = WM_APP + 10;
pub const WM_RECORD: u32 = WM_APP + 15;

pub const WM_PAUSE_RECORD: u32 = WM_APP + 16;

pub const WM_STOP_RECORD: u32 = WM_APP + 17;

pub const WM_SAVE: u32 = WM_APP + 11;

pub const WM_TOGGLE: u32 = WM_APP + 12;

pub const WM_EXIT: u32 = WM_APP + 13;

pub const WM_HOTKEY_SUSPEND: u32 = WM_APP + 14;

const CLICK: u32 = WM_APP + 4;

enum Message {
    Tip(String),
    Notify(String, String),
}

pub struct Tray {
    tx: Sender<Message>,
    thread_id: u32,

    ok: bool,
    handle: Option<thread::JoinHandle<()>>,
}

impl Tray {
    pub fn start(commands: Sender<GlobalCommand>, save_sink: SaveSink, ctx: Option<egui::Context>) -> Self {
        let (tx, rx) = mpsc::channel::<Message>();
        let (ready_tx, ready_rx) = mpsc::channel::<(u32, bool)>();
        let handle = thread::spawn(move || run(rx, commands, save_sink, ctx, ready_tx));
        let (thread_id, ok) = ready_rx.recv().unwrap_or((0, false));
        Self { tx, thread_id, ok, handle: Some(handle) }
    }

    pub fn ok(&self) -> bool {
        self.ok
    }

    pub fn notify(&self, title: &str, text: &str) {
        let _ = self.tx.send(Message::Notify(title.to_string(), text.to_string()));
        unsafe { let _ = PostThreadMessageW(self.thread_id, UPDATE, WPARAM(0), LPARAM(0)); }
    }

    pub fn tooltip(&self, text: &str) {
        let _ = self.tx.send(Message::Tip(text.to_string()));
        unsafe { let _ = PostThreadMessageW(self.thread_id, UPDATE, WPARAM(0), LPARAM(0)); }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe { let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)); }
        if let Some(handle) = self.handle.take() { let _ = handle.join(); }
    }
}

fn run(rx: mpsc::Receiver<Message>, commands: Sender<GlobalCommand>, save_sink: SaveSink, ctx: Option<egui::Context>, ready: mpsc::Sender<(u32, bool)>) {
    unsafe {
        let module = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        let instance = windows::Win32::Foundation::HINSTANCE::from(module);
        let class_name = w!("ClipardosTrayWindow");
        let wc = WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: instance, lpszClassName: class_name, ..Default::default() };
        let _ = RegisterClassW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW, class_name, w!("ClipardosBandeja"), Default::default(), 0, 0, 0, 0,
            None, None, instance, None,
        ) else { return; };
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        let thread_id = windows::Win32::System::Threading::GetCurrentThreadId();

        let mut data = NOTIFYICONDATAW::default();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = ICON_ID;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = CALLBACK;

        let icono = windows::core::PCWSTR(1 as *const _);
        data.hIcon = LoadIconW(instance, icono).or_else(|_| LoadIconW(windows::Win32::Foundation::HINSTANCE::default(), IDI_APPLICATION)).unwrap_or_default();
        set_tip(&mut data, "Clipardos");
        let added = Shell_NotifyIconW(NIM_ADD, &data).as_bool();
        let _ = ready.send((thread_id, added));
        if added {
            crate::log::log(&format!("bandeja lista (hwnd {})", hwnd.0 as usize));
        } else {

            let error = windows::Win32::Foundation::GetLastError();
            crate::log::warn(&format!("no se pudo crear el ícono de la bandeja (error {:?})", error));
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                UPDATE => {
                    if let Ok(message) = rx.try_recv() {
                        match message {
                            Message::Tip(text) => { set_tip(&mut data, crate::i18n::t(&text)); let _ = Shell_NotifyIconW(NIM_MODIFY, &data); }
                            Message::Notify(title, text) => {
                                data.uFlags = NIF_INFO;
                                set_text(&mut data.szInfoTitle, crate::i18n::t(&title));
                                set_text(&mut data.szInfo, crate::i18n::t(&text));
                                data.dwInfoFlags = NIIF_INFO;
                                let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
                                data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                            }
                        }
                    }
                }
                WM_RELOAD => { let _ = commands.send(GlobalCommand::Reload); }
                WM_SAVE => {
                    if let Some(sender) = save_sink.lock().ok().and_then(|sink| sink.clone()) {
                        let _ = sender.send(RecorderCommand::Save);
                    } else {
                        let _ = commands.send(GlobalCommand::Save);
                    }
                }
                WM_TOGGLE => { let _ = commands.send(GlobalCommand::ToggleBuffer); }
                WM_RECORD => { let _ = commands.send(GlobalCommand::ToggleRecord); }
                WM_PAUSE_RECORD => { let _ = commands.send(GlobalCommand::TogglePauseRecord); }
                WM_STOP_RECORD => { let _ = commands.send(GlobalCommand::StopRecord); }
                WM_EXIT => { let _ = commands.send(GlobalCommand::Quit); }
                WM_HOTKEY_SUSPEND => { let _ = commands.send(GlobalCommand::SuspendHotkeys(msg.wParam.0 != 0)); }
                CALLBACK | CLICK => {
                    let event = (msg.lParam.0 & 0xFFFF) as u32;
                    if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                        let mut point = POINT::default();
                        let _ = GetCursorPos(&mut point);
                        if let Ok(menu) = CreatePopupMenu() {
                            let entradas: [(usize, Option<&str>); 9] = [
                                (100, Some("Abrir Clipardos")),
                                (101, Some("Guardar clip")),
                                (0, None),
                                (104, Some("Empezar o terminar la grabación a archivo")),
                                (105, Some("Pausar o reanudar la grabación a archivo")),
                                (0, None),
                                (102, Some("Activar o pausar el buffer")),
                                (0, None),
                                (103, Some("Salir")),
                            ];
                            for (id, texto) in entradas {
                                match texto {
                                    Some(texto) => {
                                        let ancho: Vec<u16> = crate::i18n::t(texto).encode_utf16().chain(std::iter::once(0)).collect();
                                        let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(ancho.as_ptr()));
                                    }
                                    None => {
                                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                                    }
                                }
                            }
                            let _ = SetForegroundWindow(hwnd);
                            let choice = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, 0, hwnd, None);
                            let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
                            let _ = DestroyMenu(menu);
                            match choice.0 {
                                100 => super::host::open_window(),
                                101 => {
                                    if let Some(sender) = save_sink.lock().ok().and_then(|sink| sink.clone()) {
                                        let _ = sender.send(RecorderCommand::Save);
                                    } else {
                                        let _ = commands.send(GlobalCommand::Save);
                                        if let Some(ctx) = ctx.as_ref() {
                            crate::app::ui::wake(ctx);
                        }
                                    }
                                }
                                102 => {
                                    let _ = commands.send(GlobalCommand::ToggleBuffer);
                                    if let Some(ctx) = ctx.as_ref() {
                            crate::app::ui::wake(ctx);
                        }
                                }
                                104 => {
                                    let _ = commands.send(GlobalCommand::ToggleRecord);
                                    if let Some(ctx) = ctx.as_ref() {
                                        crate::app::ui::wake(ctx);
                                    }
                                }
                                105 => {
                                    let _ = commands.send(GlobalCommand::TogglePauseRecord);
                                    if let Some(ctx) = ctx.as_ref() {
                                        crate::app::ui::wake(ctx);
                                    }
                                }
                                103 => {
                                    let _ = commands.send(GlobalCommand::Quit);
                                    if let Some(ctx) = ctx.as_ref() {
                            crate::app::ui::wake(ctx);
                        }
                                }
                                _ => {}
                            }
                        }
                    } else if event == WM_LBUTTONDBLCLK || event == WM_LBUTTONUP {
                        super::host::open_window();
                    }
                }
                _ => {

                    if taskbar_created != 0 && msg.message == taskbar_created {
                        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
                        let _ = Shell_NotifyIconW(NIM_ADD, &data);
                        continue;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    }
}

fn set_tip(data: &mut NOTIFYICONDATAW, text: &str) {
    set_text(&mut data.szTip, text);
}

fn set_text(target: &mut [u16], text: &str) {
    let wide: Vec<u16> = text.encode_utf16().take(target.len().saturating_sub(1)).collect();
    target.fill(0);
    target[..wide.len()].copy_from_slice(&wide);
}

static LAST_OPEN_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == CALLBACK {
        let event = (lparam.0 & 0xFFFF) as u32;
        if event == WM_LBUTTONUP {
            let now = windows::Win32::System::SystemInformation::GetTickCount64();
            let prev = LAST_OPEN_MS.load(std::sync::atomic::Ordering::Relaxed);
            if now.saturating_sub(prev) >= 350 {
                LAST_OPEN_MS.store(now, std::sync::atomic::Ordering::Relaxed);
                super::host::open_window();
            }
            return LRESULT(0);
        }
        if event == WM_LBUTTONDBLCLK {
            return LRESULT(0);
        }
        let thread = windows::Win32::System::Threading::GetCurrentThreadId();
        let _ = PostThreadMessageW(thread, CLICK, wparam, lparam);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
