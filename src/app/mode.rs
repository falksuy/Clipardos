use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE};

use crate::ui_kit::window;

pub const TRAY_CLASS: PCWSTR = w!("ClipardosTrayWindow");

#[derive(Clone, Copy)]
pub enum Window {
    Settings,
    Editor,
}

impl Window {
    pub fn title(self) -> &'static str {
        match self {
            Window::Settings => "Clipardos",
            Window::Editor => "Editor de Clipardos",
        }
    }

    pub fn mutex(self) -> PCWSTR {
        match self {
            Window::Settings => w!("Local\\Clipardos.Settings"),
            Window::Editor => w!("Local\\Clipardos.Editor"),
        }
    }

    pub fn close(self) {
        let Some(handle) = window::find_own_window(self.title()) else { return };
        unsafe {
            let _ = PostMessageW(handle, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn focus_window(target: Window) -> bool {
    if window::find_own_window(target.title()).is_none() {
        return false;
    }
    window::show_window(target.title());
    true
}

pub fn find_tray() -> Option<HWND> {
    let found = unsafe { FindWindowW(TRAY_CLASS, PCWSTR::null()).ok()? };
    (!found.is_invalid()).then_some(found)
}

pub fn tray_pid() -> Option<u32> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(find_tray()?, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

pub fn post_tray(msg: u32, value: usize) -> bool {
    let Some(tray) = find_tray() else { return false };
    unsafe { PostMessageW(tray, msg, WPARAM(value), LPARAM(0)).is_ok() }
}
