use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
};
use windows::Win32::System::Threading::{CreateEventW, OpenProcess, SetEvent, WaitForMultipleObjects, INFINITE, PROCESS_SYNCHRONIZE};

use crate::app::mode::tray_pid;

const RETRY_MS: u32 = 2000;

struct Shared {

    dirs: Mutex<Vec<PathBuf>>,

    changed: AtomicBool,
    stop: AtomicBool,

    wake: isize,
}

pub struct Watcher {
    shared: Arc<Shared>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Watcher {

    pub fn new(ctx: egui::Context, dirs: Vec<PathBuf>, tray: bool) -> Watcher {
        let wake = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_or(0, |event| event.0 as isize);
        let shared = Arc::new(Shared {
            dirs: Mutex::new(dirs),
            changed: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            wake,
        });
        let handle = if wake != 0 {
            let inside = shared.clone();
            match std::thread::Builder::new()
                .name("clipardos-vigia".into())
                .spawn(move || watch(&inside, &ctx, tray))
            {
                Ok(h) => Some(h),
                Err(_) => {
                    unsafe { let _ = CloseHandle(HANDLE(wake as *mut _)); }
                    None
                }
            }
        } else {
            None
        };
        Watcher { shared, handle: Mutex::new(handle) }
    }

    pub fn set_dirs(&self, dirs: Vec<PathBuf>) {
        let mut current = self.shared.dirs.lock().unwrap();
        if *current != dirs {
            *current = dirs;
            unsafe {
                let _ = SetEvent(HANDLE(self.shared.wake as *mut _));
            }
        }
    }

    pub fn take_changed(&self) -> bool {
        self.shared.changed.swap(false, Ordering::Relaxed)
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if self.shared.wake != 0 {
            unsafe { let _ = SetEvent(HANDLE(self.shared.wake as *mut _)); }
        }
        if let Ok(mut guard) = self.handle.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
        if self.shared.wake != 0 {
            unsafe { let _ = CloseHandle(HANDLE(self.shared.wake as *mut _)); }
        }
    }
}

fn watch(shared: &Shared, ctx: &egui::Context, watch_tray: bool) {
    let wake = HANDLE(shared.wake as *mut _);
    let notify = || {
        shared.changed.store(true, Ordering::Relaxed);
            crate::app::ui::wake(ctx);
    };
    while !shared.stop.load(Ordering::Relaxed) {
        let dirs = shared.dirs.lock().unwrap().clone();
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE;
        let folder_handles: Vec<HANDLE> = dirs
            .iter()
            .filter_map(|dir| unsafe { FindFirstChangeNotificationW(&HSTRING::from(dir.as_os_str()), false, filter).ok() })
            .collect();
        let tray = if watch_tray { tray_pid().and_then(|pid| unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid).ok() }) } else { None };

        let mut waiting = vec![wake];
        waiting.extend(&folder_handles);
        waiting.extend(tray);

        let incomplete = folder_handles.len() < dirs.len() || (watch_tray && tray.is_none());
        loop {
            let which = unsafe { WaitForMultipleObjects(&waiting, false, if incomplete { RETRY_MS } else { INFINITE }) };
            if which == WAIT_TIMEOUT {

                if watch_tray && tray.is_none() && tray_pid().is_some() {
                    notify();
                }
                break;
            }
            let index = which.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if index == 0 {
                break;
            }
            if index >= waiting.len() {

                std::thread::sleep(Duration::from_millis(RETRY_MS as u64));
                break;
            }
            notify();
            if index > folder_handles.len() {
                break;
            }

            unsafe {
                let _ = FindNextChangeNotification(folder_handles[index - 1]);
            }
        }
        unsafe {
            for handle in folder_handles {
                let _ = FindCloseChangeNotification(handle);
            }
            if let Some(process) = tray {
                let _ = CloseHandle(process);
            }
        }
    }
}
