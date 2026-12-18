use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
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
    GetClassNameW, GetForegroundWindow, GetTopWindow, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, GWL_EXSTYLE, GWL_STYLE, GW_HWNDNEXT, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    WS_CAPTION, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

const NOT_GAMES: &[&str] = &[
    "chrome", "msedge", "firefox", "opera", "brave", "vivaldi", "explorer", "applicationframehost",
    "vlc", "mpc-hc", "mpc-hc64", "mpc-be", "mpv", "potplayer", "wmplayer", "video.ui",
    "discord", "spotify", "code", "devenv", "clipardos",
    "screenclippinghost", "snippingtool", "searchhost", "startmenuexperiencehost",
    "shellexperiencehost", "shellhost", "lockapp", "sharex", "lightshot", "greenshot",
    "gyazo", "obs64", "obs32", "streamlabs obs", "nvcontainer", "nvidia share",
    "nvidia overlay", "steamwebhelper", "dwm", "taskmgr",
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
    rejected: Vec<u32>,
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
                } else if !self.rejected.contains(&pid) {
                    match open_process(pid, window) {
                        Some(p) if !is_ignored(&p.exe) => {
                            self.process = Some(p);
                            self.in_front = true;
                            changed = true;
                        }
                        _ => {
                            if self.rejected.len() >= 64 {
                                self.rejected.remove(0);
                            }
                            self.rejected.push(pid);
                        }
                    }
                }
            }
        }
        changed
    }

    pub fn refresh(&mut self, now: i64) -> bool {
        self.next_check = now;
        self.next_alive = now;
        self.poll(now)
    }

    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(|p| p.pid)
    }

    pub fn monitor(&self) -> Option<HMONITOR> {
        let window = self.process.as_ref()?.window;
        unsafe {
            if !IsWindow(window).as_bool() || !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() || cloaked(window) {
                return None;
            }
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
            (!monitor.is_invalid()).then_some(monitor)
        }
    }

    pub fn visible_on(&self, target_monitor: Option<HMONITOR>, target_window: Option<isize>) -> bool {
        let Some(process) = self.process.as_ref() else { return false };
        if let Some(hwnd_val) = target_window {
            let target_hwnd = HWND(hwnd_val as *mut _);
            if unsafe { !IsWindow(target_hwnd).as_bool() } {
                return false;
            }
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(target_hwnd, Some(&mut pid)); }
            return pid == process.pid;
        }
        let Some(monitor) = self.monitor() else { return false };
        if target_monitor.is_some_and(|target| target != monitor) {
            return false;
        }
        !is_occluded(process.window)
    }

    pub fn active_name(&self, target_monitor: Option<HMONITOR>, target_window: Option<isize>) -> Option<String> {
        self.visible_on(target_monitor, target_window).then(|| self.process.as_ref().map(|p| p.exe.clone())).flatten()
    }
}

fn cloaked(hwnd: HWND) -> bool {
    let mut val = 0u32;
    unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut val as *mut u32 as *mut _, std::mem::size_of::<u32>() as u32).is_ok() && val != 0
    }
}

fn window_class(hwnd: HWND) -> String {
    unsafe {
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class).max(0) as usize;
        String::from_utf16_lossy(&class[..n])
    }
}

fn rect_occluded_by(target: RECT, blocker: RECT) -> bool {
    let target_w = (target.right - target.left).max(0) as i64;
    let target_h = (target.bottom - target.top).max(0) as i64;
    let target_area = target_w * target_h;
    if target_area <= 0 {
        return true;
    }
    let iw = (blocker.right.min(target.right) - blocker.left.max(target.left)).max(0) as i64;
    let ih = (blocker.bottom.min(target.bottom) - blocker.top.max(target.top)).max(0) as i64;
    iw * ih * 100 >= target_area * 40
}

fn is_occluded(target: HWND) -> bool {
    unsafe {
        if !IsWindow(target).as_bool() || !IsWindowVisible(target).as_bool() || IsIconic(target).as_bool() || cloaked(target) {
            return true;
        }
        let mut target_rect = RECT::default();
        if GetWindowRect(target, &mut target_rect).is_err() {
            return true;
        }
        let mut cur = GetTopWindow(None).ok();
        while let Some(hwnd) = cur {
            if hwnd == target {
                return false;
            }
            if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() && !cloaked(hwnd) {
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                let ignore_ex = (ex & (WS_EX_TRANSPARENT.0 | WS_EX_TOOLWINDOW.0)) != 0;
                if !ignore_ex {
                    let class = window_class(hwnd);
                    if !matches!(class.as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
                        let mut rect = RECT::default();
                        if GetWindowRect(hwnd, &mut rect).is_ok() && rect_occluded_by(target_rect, rect) {
                            return true;
                        }
                    }
                }
            }
            cur = GetWindow(hwnd, GW_HWNDNEXT).ok();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{rect_occluded_by, NOT_GAMES};
    use windows::Win32::Foundation::RECT;

    #[test]
    fn screen_tools_are_excluded_from_games() {
        for tool in ["ScreenClippingHost", "ShareX", "SnippingTool", "SearchHost", "LockApp", "explorer", "chrome"] {
            assert!(NOT_GAMES.iter().any(|n| n.eq_ignore_ascii_case(tool)));
        }
    }

    #[test]
    fn second_monitor_window_does_not_occlude_game() {
        let game = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };
        let discord_on_mon2 = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(!rect_occluded_by(game, discord_on_mon2));
    }

    #[test]
    fn small_corner_popup_does_not_occlude_game_but_browser_does() {
        let game = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let popup = RECT { left: 1600, top: 500, right: 1920, bottom: 1080 };
        let browser = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(!rect_occluded_by(game, popup));
        assert!(rect_occluded_by(game, browser));
    }
}

fn is_ignored(exe: &str) -> bool {
    NOT_GAMES.iter().any(|n| n.eq_ignore_ascii_case(exe))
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
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        if IsZoomed(hwnd).as_bool() && (style & WS_CAPTION.0) == WS_CAPTION.0 {
            return None;
        }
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
