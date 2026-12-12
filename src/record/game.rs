use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsZoomed,
};

const NOT_GAMES: &[&str] = &[
    "chrome", "msedge", "firefox", "opera", "brave", "vivaldi", "explorer", "applicationframehost",
    "vlc", "mpc-hc", "mpc-hc64", "mpc-be", "mpv", "potplayer", "wmplayer", "video.ui",
    "discord", "spotify", "code", "devenv", "clipardos",
];

const FS_EVERY: i64 = 2_500_000;
const ALIVE_EVERY: i64 = 30_000_000;
const STILL_ACTIVE: u32 = 259;

struct GameProcess {
    pid: u32,
    exe: String,
    handle: HANDLE,
    window: HWND,
}

impl Drop for GameProcess {
    fn drop(&mut self) {
        if !self.handle.is_invalid() { unsafe { let _ = CloseHandle(self.handle); } }
    }
}

#[derive(Default)]
pub struct Detector {
    process: Option<GameProcess>,
    in_front: bool,
    rejected: u32,
    next_check: i64,
    next_alive: i64,
}

impl Detector {
    pub fn poll(&mut self, now: i64) -> bool {
        let mut changed = false;
        if now >= self.next_alive {
            self.next_alive = now + ALIVE_EVERY;
            if self.process.as_ref().is_some_and(|p| !alive(p)) {
                self.process = None;
                changed = true;
            }
        }
        if now >= self.next_check {
            self.next_check = now + FS_EVERY;
            self.in_front = false;
            if let Some((pid, window)) = fullscreen_window() {
                if let Some(game) = self.process.as_mut().filter(|g| g.pid == pid) {
                    game.window = window;
                    self.in_front = true;
                } else if pid != self.rejected {
                    match open_process(pid, window) {
                        Some(p) if !NOT_GAMES.iter().any(|n| p.exe.eq_ignore_ascii_case(n)) => {
                            self.process = Some(p);
                            self.in_front = true;
                            changed = true;
                        }
                        _ => self.rejected = pid,
                    }
                }
            }
        }
        changed
    }

    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(|p| p.pid)
    }

    pub fn name(&self) -> Option<String> {
        self.process.as_ref().map(|p| p.exe.clone())
    }

    pub fn monitor(&self) -> Option<HMONITOR> {
        let window = self.process.as_ref()?.window;
        unsafe {
            if !IsWindow(window).as_bool() || IsIconic(window).as_bool() { return None; }
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
            (!monitor.is_invalid()).then_some(monitor)
        }
    }

    pub fn visible(&self) -> bool {
        let Some(monitor) = self.monitor() else { return false };
        if self.in_front { return true; }
        match foreground() {
            Some(window) => (unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) }) != monitor,
            None => true,
        }
    }
}

fn foreground() -> Option<HWND> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() { return None; }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class).max(0) as usize;
        let name = String::from_utf16_lossy(&class[..n]);
        if matches!(name.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            None
        } else {
            Some(hwnd)
        }
    }
}

fn fullscreen_window() -> Option<(u32, HWND)> {
    unsafe {
        let hwnd = foreground()?;
        if IsZoomed(hwnd).as_bool() { return None; }
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() { return None; }
        let monitor = info.rcMonitor;
        if !(rect.left <= monitor.left && rect.top <= monitor.top && rect.right >= monitor.right && rect.bottom >= monitor.bottom) {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid != 0).then_some((pid, hwnd))
    }
}

fn open_process(pid: u32, window: HWND) -> Option<GameProcess> {
    if pid == 0 || pid == std::process::id() { return None; }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).unwrap_or_default();
        let mut buffer = [0u16; 512];
        let mut len = buffer.len() as u32;
        let path = if !handle.is_invalid() && QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut len).is_ok() {
            String::from_utf16_lossy(&buffer[..len as usize])
        } else {
            process_snapshot().into_iter().find(|(p, _)| *p == pid).map(|(_, n)| n)?
        };
        Some(GameProcess { pid, exe: stem(&path), handle, window })
    }
}

fn stem(path: &str) -> String {
    let file = path.rsplit(['\\', '/']).next().unwrap_or("");
    file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file).to_string()
}

fn alive(process: &GameProcess) -> bool {
    if !process.handle.is_invalid() {
        let mut code = 0u32;
        if unsafe { GetExitCodeProcess(process.handle, &mut code).is_ok() } && code == STILL_ACTIVE {
            return true;
        }
    }
    unsafe {
        if IsWindow(process.window).as_bool() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(process.window, Some(&mut pid));
            if pid == process.pid {
                return true;
            }
        }
    }
    false
}

fn process_snapshot() -> Vec<(u32, String)> {
    let mut result = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return result };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let n = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                result.push((entry.th32ProcessID, String::from_utf16_lossy(&entry.szExeFile[..n])));
                if Process32NextW(snapshot, &mut entry).is_err() { break; }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    result
}
