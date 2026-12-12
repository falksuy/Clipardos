#![windows_subsystem = "windows"]

mod app;
mod clipcache;
mod config;
mod editor;
mod i18n;
mod log;
mod mf;
mod record;
mod ui_kit;

use std::path::PathBuf;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, FindWindowW, IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
};

fn main() {

    std::panic::set_hook(Box::new(|info| {
        let lugar = info.location().map(|l| format!(" ({}:{})", l.file(), l.line())).unwrap_or_default();
        log::error(&format!("pánico: {info}{lugar}"));
    }));
    let args: Vec<String> = std::env::args().collect();
    let editor = args.iter().any(|a| a == "--editor");
    let window = args.iter().any(|a| a == "--ventana");
    let _ = config::ensure_dirs();
    i18n::aplicar(&config::load());
    log::log(&format!(
        "{} (build {})",
        if editor {
            "inicio del editor"
        } else if window {
            "inicio de la ventana"
        } else {
            "inicio de la grabadora"
        },
        build_stamp()
    ));

    if editor {
        let Some(_guard) = acquire(w!("Clipardos.Editor.SingleInstance.v1"), w!("Clipardos Editor")) else { return };
        let file: Option<PathBuf> = args.iter().position(|a| a == "--editor").and_then(|i| args.get(i + 1)).map(PathBuf::from);
        editor::run(file);
        return;
    }

    if window {

        let guard = acquire(w!("Local\\Clipardos.Ventana.v1"), w!("Clipardos")).or_else(|| {
            for _ in 0..15 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if let Some(handle) = acquire(w!("Local\\Clipardos.Ventana.v1"), w!("Clipardos")) {
                    return Some(handle);
                }
            }
            None
        });
        let Some(_guard) = guard else { return };
        run_window(&args);
        return;
    }

    if app::host::running() {
        app::host::open_window();
        return;
    }

    if !args.iter().any(|a| a == "--tray") {
        app::host::open_window();
    }
    app::host::run();
}

fn build_stamp() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| format!("{} (hora local)", config::stamp_of(d.as_secs())))
        .unwrap_or_else(|| "sin fecha".into())
}

fn run_window(args: &[String]) {
    app::ui::mark_start();
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1040.0, 720.0])
        .with_min_inner_size([900.0, 600.0])
        .with_title("Clipardos");
    viewport = viewport.with_icon(std::sync::Arc::new(ui_kit::icon::window_icon()));
    let options = eframe::NativeOptions { viewport, vsync: true, ..Default::default() };
    let page = args.iter().position(|a| a == "--page").and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| "inicio".into());
    if let Err(error) = eframe::run_native("Clipardos", options, Box::new(move |cc| Ok(Box::new(app::ui::ClipardosApp::new(cc, &page))))) {
        log::error(&format!("interfaz: {error}"));
    }
}

fn acquire(name: PCWSTR, title: PCWSTR) -> Option<HANDLE> {
    let handle = unsafe { CreateMutexW(None, true, name).ok() };
    let handle = handle?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            if let Ok(window) = FindWindowW(None, title) {

                if IsIconic(window).as_bool() {
                    let _ = ShowWindow(window, SW_RESTORE);
                }
                if !IsWindowVisible(window).as_bool() {
                    let _ = ShowWindow(window, SW_SHOW);
                }
                let _ = BringWindowToTop(window);
                let _ = SetForegroundWindow(window);
            }
        }
        return None;
    }
    Some(handle)
}
