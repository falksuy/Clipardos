use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{BOOL, ERROR_SUCCESS, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HDC, HMONITOR,
    MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY, MONITOR_DEFAULTTONEAREST,
};

#[derive(Clone, Debug)]
pub struct Screen {
    pub handle: HMONITOR,
    pub name: String,
    pub rect: RECT,
    pub panel: Option<(u32, u32)>,
    pub white_nits: Option<f32>,
    pub primary: bool,
}
unsafe impl Send for Screen {}
unsafe impl Sync for Screen {}

impl Screen {

    pub fn size(&self) -> (u32, u32) {
        self.panel
            .unwrap_or((self.rect.right.saturating_sub(self.rect.left) as u32, self.rect.bottom.saturating_sub(self.rect.top) as u32))
    }
}

pub fn all() -> Vec<Screen> {
    let props = query_display_props();
    unsafe {
        let mut list: Vec<Screen> = Vec::new();
        let _ = EnumDisplayMonitors(None, None, Some(enum_proc), LPARAM(&mut list as *mut _ as isize));
        if list.is_empty() {
            let primary = MonitorFromPoint(windows::Win32::Foundation::POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            if let Some(s) = info_raw(primary) { list.push(s); }
        }
        for s in &mut list {
            if let Some((_, panel, white)) = props.iter().find(|(n, _, _)| n.eq_ignore_ascii_case(&s.name)) {
                s.panel = *panel;
                s.white_nits = *white;
            }
        }
        list
    }
}

unsafe extern "system" fn enum_proc(monitor: HMONITOR, _dc: HDC, _rect: *mut RECT, data: LPARAM) -> BOOL {
    if let Some(s) = info_raw(monitor) {
        let list = &mut *(data.0 as *mut Vec<Screen>);
        list.push(s);
    }
    BOOL(1)
}

fn info_raw(monitor: HMONITOR) -> Option<Screen> {
    unsafe {
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(monitor, &mut mi as *mut _ as *mut _).as_bool() { return None; }
        let name = wide(&mi.szDevice);
        Some(Screen {
            handle: monitor,
            panel: None,
            white_nits: None,
            name,
            rect: mi.monitorInfo.rcMonitor,
            primary: mi.monitorInfo.dwFlags & 1 != 0,
        })
    }
}

pub fn info(monitor: HMONITOR) -> Option<Screen> {
    let mut s = info_raw(monitor)?;
    let props = query_display_props();
    if let Some((_, panel, white)) = props.iter().find(|(n, _, _)| n.eq_ignore_ascii_case(&s.name)) {
        s.panel = *panel;
        s.white_nits = *white;
    }
    Some(s)
}

pub fn primary() -> Option<Screen> {
    all().into_iter().find(|s| s.primary).or_else(|| all().into_iter().next())
}

pub fn by_device(name: &str) -> Option<Screen> {
    all().into_iter().find(|s| s.name.eq_ignore_ascii_case(name))
}

pub fn nearest_to_window(hwnd: windows::Win32::Foundation::HWND) -> Option<Screen> {
    unsafe { info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) }
}

pub fn wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

fn query_display_props() -> Vec<(String, Option<(u32, u32)>, Option<f32>)> {
    let mut result = Vec::new();
    unsafe {
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) != ERROR_SUCCESS {
            return result;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut path_count, paths.as_mut_ptr(), &mut mode_count, modes.as_mut_ptr(), None) != ERROR_SUCCESS {
            return result;
        }
        for p in paths.iter().take(path_count as usize) {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: p.sourceInfo.adapterId,
                id: p.sourceInfo.id,
            };
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0 { continue; }
            let name = wide(&source.viewGdiDeviceName);
            let mut target = DISPLAYCONFIG_TARGET_PREFERRED_MODE::default();
            target.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_PREFERRED_MODE,
                size: std::mem::size_of::<DISPLAYCONFIG_TARGET_PREFERRED_MODE>() as u32,
                adapterId: p.targetInfo.adapterId,
                id: p.targetInfo.id,
            };
            let panel = if DisplayConfigGetDeviceInfo(&mut target.header) == 0 {
                let rotated = matches!(p.targetInfo.rotation, DISPLAYCONFIG_ROTATION_ROTATE90 | DISPLAYCONFIG_ROTATION_ROTATE270);
                Some(if rotated { (target.height, target.width) } else { (target.width, target.height) })
            } else {
                None
            };
            let mut level = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
            level.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                adapterId: p.targetInfo.adapterId,
                id: p.targetInfo.id,
            };
            let white = if DisplayConfigGetDeviceInfo(&mut level.header) == 0 {
                Some(level.SDRWhiteLevel as f32 / 1000.0 * 80.0)
            } else {
                None
            };
            result.push((name, panel, white));
        }
    }
    result
}

pub fn sdr_white_nits(name: &str) -> Option<f32> {
    query_display_props()
        .into_iter()
        .find(|(n, _, _)| n.eq_ignore_ascii_case(name))
        .and_then(|(_, _, w)| w)
}

impl Screen {
}

#[derive(Clone, Debug)]
pub struct WindowInfo {
    pub handle: i64,
    pub title: String,
}

pub fn windows() -> Vec<WindowInfo> {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    };
    unsafe extern "system" fn callback(hwnd: windows::Win32::Foundation::HWND, data: LPARAM) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<WindowInfo>);
        if !IsWindowVisible(hwnd).as_bool() { return BOOL(1); }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() { return BOOL(1); }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 { return BOOL(1); }
        let mut buffer = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(hwnd, &mut buffer);
        if n <= 0 { return BOOL(1); }
        let title = String::from_utf16_lossy(&buffer[..n as usize]);
        if title.trim().is_empty() { return BOOL(1); }
        list.push(WindowInfo { handle: hwnd.0 as i64, title });
        BOOL(1)
    }
    let mut list = Vec::new();
    unsafe { let _ = EnumWindows(Some(callback), LPARAM(&mut list as *mut _ as isize)); }
    list
}

pub fn window_rect(handle: i64) -> Option<RECT> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    if handle == 0 { return None; }
    let mut rect = RECT::default();
    unsafe { GetWindowRect(HWND(handle as *mut _), &mut rect).ok().map(|_| rect) }
}
