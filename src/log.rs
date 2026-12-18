use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use crate::config;

static ENABLED: AtomicBool = AtomicBool::new(true);
static LOCK: Mutex<()> = Mutex::new(());
static PRUNED: AtomicBool = AtomicBool::new(false);

pub fn set_enabled(value: bool) {
    ENABLED.store(value, Ordering::Relaxed);
}

pub fn log(message: &str) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let _guard = LOCK.lock().ok();
    let _ = fs::create_dir_all(config::log_dir());
    let path = config::log_dir().join(format!("clipardos-{}.log", config::date_stamp()));
    let (_, _, _, h, mi, s) = config::local_now();
    let line = format!("[{h:02}:{mi:02}:{s:02}] {message}");
    if !PRUNED.swap(true, Ordering::Relaxed) { prune(); }
    rotate(&path);
    let open = || OpenOptions::new().create(true).append(true).open(&path);

    let file = open().or_else(|_| {
        std::thread::sleep(Duration::from_millis(5));
        open()
    });
    if let Ok(mut file) = file {
        let _ = writeln!(file, "{line}");
    }
}

const MAX_BYTES: u64 = 2 * 1024 * 1024;
const KEEP_DAYS: u64 = 5;

fn prune() {
    let Ok(dir) = fs::read_dir(config::log_dir()) else { return };
    let limit = SystemTime::now() - Duration::from_secs(KEEP_DAYS * 86_400);
    for entry in dir.flatten() {
        let path = entry.path();
        let ours = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e == "log" || e == "old");
        if !ours { continue; }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else { continue };
        if modified < limit { let _ = fs::remove_file(&path); }
    }
}

fn rotate(path: &Path) {
    if fs::metadata(path).map(|m| m.len()).unwrap_or(0) <= MAX_BYTES { return; }
    let old = path.with_extension("log.old");
    let _ = fs::remove_file(&old);
    let _ = fs::rename(path, old);
}

pub fn app_dir() -> std::path::PathBuf {
    config::data_root()
}

pub fn file_stamp() -> String {
    let (y, m, d, h, mi, s) = config::local_now();
    format!("{y:04}{m:02}{d:02}_{h:02}-{mi:02}-{s:02}")
}

pub fn warn(message: &str) {
    log(&format!("AVISO: {message}"));
}

pub fn error(message: &str) {
    log(&format!("ERROR: {message}"));
}
