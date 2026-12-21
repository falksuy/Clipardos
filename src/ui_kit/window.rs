use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};

pub const TITLE: &str = "Clipardos";

pub static CLOSE_TO_TRAY: AtomicBool = AtomicBool::new(true);

const CLOSE_GUARD_ID: usize = 0x434C_4950;

unsafe extern "system" fn close_guard(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
    use windows::Win32::UI::Shell::DefSubclassProc;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindowVisible, WM_CLOSE, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN};
    if (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN || (msg == WM_KEYUP && wparam.0 as u32 == 0x2C))
        && crate::app::keys::is_capturing()
        && crate::app::keys::on_window_key(msg, wparam.0 as u32, lparam.0)
    {
        return LRESULT(0);
    }
    if msg == WM_CLOSE {
        if CLOSE_TO_TRAY.load(Ordering::Relaxed) && crate::app::host::running() {
            crate::log::log("ventana: la X la guarda en la bandeja (el proceso sigue vivo)");
            crate::app::ui::HIDE_REQUESTED.store(true, Ordering::Relaxed);
            if let Some(ctx) = crate::app::ui::CONTEXT.get() {
                ctx.request_repaint();
            }
            return LRESULT(0);
        }
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

pub fn guard_close(title: &str) {
    use windows::Win32::UI::Shell::SetWindowSubclass;
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.load(Ordering::Relaxed) {
        return;
    }
    let Some(handle) = find_own_window(title) else { return };
    unsafe {
        if SetWindowSubclass(handle, Some(close_guard), CLOSE_GUARD_ID, 0).as_bool() {
            INSTALLED.store(true, Ordering::Relaxed);
        }
    }
}

pub fn find_own_window(title: &str) -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetClassNameW, GetWindowThreadProcessId};
    let wide = windows::core::HSTRING::from(title);
    let mut anterior = HWND::default();
    loop {
        let handle = unsafe { FindWindowExW(None, anterior, windows::core::PCWSTR::null(), windows::core::PCWSTR(wide.as_ptr())) }.ok()?;
        anterior = handle;
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(handle, Some(&mut pid)) };
        if pid == 0 || !is_our_process(pid) {
            continue;
        }
        let mut class = [0u16; 128];
        let largo = unsafe { GetClassNameW(handle, &mut class) }.max(0) as usize;
        let class = String::from_utf16_lossy(&class[..largo]);
        if class == "ClipardosHotkeyWindow" || class == "ClipardosTrayWindow" {
            continue;
        }
        return Some(handle);
    }
}

fn own_exe_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.file_name().map(|n| n.to_string_lossy().to_lowercase()))
        .unwrap_or_else(|| "clipardos.exe".to_owned())
}

fn is_our_process(pid: u32) -> bool {
    use windows::core::PWSTR;
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else { return false };
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    let named = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length) }.is_ok();
    let _ = unsafe { CloseHandle(process) };
    if !named {
        return false;
    }
    String::from_utf16_lossy(&buffer[..length as usize]).to_lowercase().ends_with(&own_exe_name())
}

pub fn is_visible(title: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
    find_own_window(title).is_some_and(|handle| unsafe { IsWindowVisible(handle).as_bool() && !IsIconic(handle).as_bool() })
}

fn is_minimized(handle: HWND) -> bool {
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(handle).as_bool() }
}

fn is_shown(handle: HWND) -> bool {
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(handle).as_bool() }
}

pub fn single_instance(mutex: windows::core::PCWSTR, title: &str) -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    let guard = unsafe { CreateMutexW(None, true, mutex).ok()? };
    if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
        return Some(guard);
    }
    unsafe { let _ = CloseHandle(guard); }
    if let Some(handle) = find_own_window(title) {

        bring_forward(handle, false);
    }
    None
}

pub fn raise_window(title: &str) -> bool {
    let Some(handle) = find_own_window(title) else { return false };

    unsafe {
        if is_minimized(handle) {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(handle, windows::Win32::UI::WindowsAndMessaging::SW_RESTORE);
        }
        let _ = windows::Win32::UI::WindowsAndMessaging::BringWindowToTop(handle);
        let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(handle);
    }
    true
}

pub fn show_window(title: &str) {
    let Some(handle) = find_own_window(title) else { return };
    crate::app::ui::HIDDEN.store(false, Ordering::Relaxed);
    bring_forward(handle, true);
}

fn bring_forward(handle: HWND, later: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, SetForegroundWindow, ShowWindow, ShowWindowAsync, SW_RESTORE, SW_SHOW};
    unsafe {
        for command in [is_minimized(handle).then_some(SW_RESTORE), (!is_shown(handle)).then_some(SW_SHOW)].into_iter().flatten() {
            if later {
                let _ = ShowWindowAsync(handle, command);
            } else {
                let _ = ShowWindow(handle, command);
            }
        }
        let _ = BringWindowToTop(handle);
        let _ = SetForegroundWindow(handle);
    }
}

fn hide(handle: HWND) {
    crate::app::ui::HIDDEN.store(true, Ordering::Relaxed);

    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(handle, windows::Win32::UI::WindowsAndMessaging::SW_HIDE) };
}

pub fn hide_soon(title: &str) {
    let title = title.to_owned();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(70));
        hide_window(&title);
    });
}

pub fn hide_window(title: &str) {
    if let Some(handle) = find_own_window(title) {
        hide(handle);
    }
}

pub fn trim_memory() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

fn work_area(handle: HWND) -> Option<windows::Win32::Foundation::RECT> {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTOPRIMARY) };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool().then_some(info.rcWork)
}

pub fn maximize_once(ctx: &egui::Context, done: &mut bool, title: &str) {
    if std::mem::replace(done, true) {
        return;
    }
    let Some(handle) = find_own_window(title) else {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        return;
    };
    if let Some(area) = work_area(handle) {
        fill_work_area(handle, area);
    } else {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        return;
    }
    ctx.request_repaint();
}

fn fill_work_area(handle: HWND, area: windows::Win32::Foundation::RECT) {
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let dpi = GetDpiForWindow(handle).max(96);

        let frame = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        let style = GetWindowLongPtrW(handle, GWL_STYLE);
        SetWindowLongPtrW(handle, GWL_STYLE, style | WS_MAXIMIZE.0 as isize);
        let _ = SetWindowPos(
            handle,
            None,
            area.left - frame,
            area.top - frame,
            (area.right - area.left) + 2 * frame,
            (area.bottom - area.top) + 2 * frame,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

pub fn window_options(title: &str, min: [f32; 2]) -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_min_inner_size(min)
            .with_icon(std::sync::Arc::new(super::icon::window_icon())),
        ..Default::default()
    }
}

pub fn open_folder(dir: &std::path::Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::process::Command::new("explorer").arg(dir).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SendMessageW, HWND_MESSAGE,
        WINDOW_EX_STYLE, WINDOW_STYLE, WM_KEYDOWN, WNDCLASSW,
    };

    unsafe extern "system" fn test_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    #[test]
    fn subclass_captures_keydown_into_active_hotkey_queue_when_capturing() {
        let _test_guard = crate::app::keys::TEST_CAPTURE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let hook = crate::app::keys::CaptureHook::start(egui::Context::default());
        unsafe {
            let module = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let instance = HINSTANCE::from(module);
            let class_name = w!("ClipardosSubclassKeyTest");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wndproc),
                hInstance: instance,
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                w!("Test"),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                None,
                instance,
                None,
            )
            .unwrap();
            assert!(SetWindowSubclass(hwnd, Some(close_guard), CLOSE_GUARD_ID + 1, 0).as_bool());
            let _ = SendMessageW(hwnd, WM_KEYDOWN, WPARAM(0x7A), LPARAM(0));
            assert_eq!(
                hook.pop(),
                Some(crate::app::keys::CaptureEvent::Combo { text: "F11".into(), mods: 0, vk: 0x7A })
            );
            let _ = RemoveWindowSubclass(hwnd, Some(close_guard), CLOSE_GUARD_ID + 1);
            let _ = DestroyWindow(hwnd);
        }
        drop(hook);
    }

    #[test]
    fn close_guard_destroys_hidden_window_when_closing_directly() {
        use windows::Win32::UI::WindowsAndMessaging::{IsWindow, WM_CLOSE};
        let prev = CLOSE_TO_TRAY.swap(false, Ordering::Relaxed);
        unsafe {
            let module = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let instance = HINSTANCE::from(module);
            let class_name = w!("ClipardosSubclassCloseTest");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wndproc),
                hInstance: instance,
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                w!("CloseTest"),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                None,
                None,
                instance,
                None,
            )
            .unwrap();
            assert!(SetWindowSubclass(hwnd, Some(close_guard), CLOSE_GUARD_ID + 2, 0).as_bool());
            let _ = SendMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            assert!(!IsWindow(hwnd).as_bool());
        }
        CLOSE_TO_TRAY.store(prev, Ordering::Relaxed);
    }
}
