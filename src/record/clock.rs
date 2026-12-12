use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};

pub fn now_100ns() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    let f = *FREQ.get_or_init(|| {
        let mut value = 0i64;
        unsafe { let _ = QueryPerformanceFrequency(&mut value); }
        value.max(1)
    });
    let mut c = 0i64;
    unsafe { let _ = QueryPerformanceCounter(&mut c); }
    ((c as i128 * 10_000_000) / f as i128) as i64
}

pub struct Timer(Option<HANDLE>);

impl Timer {
    pub fn new() -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
        };
        Self(handle.ok())
    }

    pub fn sleep(&self, duration_100ns: i64) {
        if duration_100ns <= 0 { return; }
        if let Some(h) = self.0 {
            let due = -duration_100ns;
            unsafe {
                if SetWaitableTimer(h, &due, 0, None, None, false).is_ok() {
                    WaitForSingleObject(h, INFINITE);
                    return;
                }
            }
        }
        thread::sleep(Duration::from_nanos((duration_100ns as u64).saturating_mul(100)));
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(h) = self.0 { unsafe { let _ = CloseHandle(h); } }
    }
}
