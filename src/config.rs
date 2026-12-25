use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::log;

pub const MAX_SECONDS: u32 = 600;
pub const MIN_SECONDS: u32 = 5;
pub const MIN_MBPS: u32 = 1;
pub const MAX_MBPS: u32 = 300;
pub const DEFAULT_TEMPLATE: &str = "{game}_{date}_{time}";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureMode {
    Screen,
    Window,
    GamesOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncoderChoice {
    Auto,
    Nvenc,
    Amf,
    Qsv,
    MediaFoundation,
    X264,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RateControl {
    Vbr,
    Cbr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SoundKind {
    Modern,
    Subtle,
    Hardware,
    WindowsDefault,
    Custom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub seconds: u32,
    pub bitrate_mbps: u32,
    pub fps: u32,
    pub resolution: u32,
    pub custom_width: u32,
    pub custom_height: u32,
    pub capture_mode: CaptureMode,
    pub monitor_device: String,
    pub window_handle: i64,
    pub window_title: String,
    pub capture_cursor: bool,
    pub include_border: bool,
    pub encoder: EncoderChoice,
    pub rate_control: RateControl,
    pub cq: u32,
    pub keyframe_seconds: u32,
    pub audio_bitrate_kbps: u32,
    pub game_audio: bool,
    pub game_volume: u32,
    pub desktop_audio: bool,
    pub desktop_volume: u32,

    pub desktop_device: String,
    pub mic_audio: bool,
    pub mic_volume: u32,
    pub mic_device: String,
    pub output_dir: PathBuf,
    pub filename_template: String,
    pub open_folder_after_save: bool,
    pub subfolder_by_process: bool,
    pub sound_on_save: bool,
    pub sound_kind: SoundKind,
    pub custom_sound: PathBuf,
    pub hotkey_save: String,
    pub hotkey_buffer: String,
    pub hotkey_mic: String,

    pub hotkey_record: String,

    pub hotkey_pause_record: String,

    pub hotkey_stop_record: String,
    pub start_with_windows: bool,
    pub close_to_tray: bool,
    pub buffer_ram_mb: u32,

    pub buffer_disk: bool,
    pub priority: String,
    pub logging: bool,

    pub language: String,
}

impl Default for Config {
    fn default() -> Self {
        let videos = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_default()
            .join("Videos");
        Self {
            version: 2,
            seconds: 90,
            bitrate_mbps: 16,
            fps: 60,
            resolution: 1080,
            custom_width: 1920,
            custom_height: 1080,
            capture_mode: CaptureMode::Screen,
            monitor_device: String::new(),
            window_handle: 0,
            window_title: String::new(),
            capture_cursor: true,
            include_border: false,
            encoder: EncoderChoice::Auto,
            rate_control: RateControl::Vbr,
            cq: 23,
            keyframe_seconds: 2,
            audio_bitrate_kbps: 160,
            game_audio: true,
            game_volume: 100,
            desktop_audio: true,
            desktop_volume: 100,
            desktop_device: String::new(),
            mic_audio: true,
            mic_volume: 100,
            mic_device: String::new(),
            output_dir: videos.join("Clipardos"),
            filename_template: DEFAULT_TEMPLATE.into(),
            open_folder_after_save: false,
            subfolder_by_process: true,
            sound_on_save: false,
            sound_kind: SoundKind::Modern,
            custom_sound: PathBuf::new(),
            hotkey_save: "Ctrl+Shift+S".into(),
            hotkey_buffer: "Ctrl+PageUp".into(),
            hotkey_mic: "Ctrl+PageDown".into(),
            hotkey_record: "Ctrl+F7".into(),
            hotkey_pause_record: "Ctrl+F9".into(),
            hotkey_stop_record: "Shift+F7".into(),
            start_with_windows: false,
            close_to_tray: true,
            buffer_ram_mb: 512,
            buffer_disk: false,
            priority: "Normal".into(),
            logging: true,
            language: "auto".into(),
        }
    }
}

impl Config {
    pub fn load() -> Self {
        Self::load_from(&config_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let text = match read_config_text(path) {
            Some(t) => t,
            None => return Self::default(),
        };
        match serde_json::from_str::<Config>(text.trim_start_matches('\u{feff}')) {
            Ok(c) => {
                let mut c = c;
                c.normalize();
                c
            }
            Err(e) => {
                log::warn(&format!("configuración inválida: {e}"));
                let _ = fs::rename(path, path.with_extension("json.bad"));
                Self::default()
            }
        }
    }

    pub fn save(&self) {
        let path = config_path();
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let Ok(text) = serde_json::to_string_pretty(self) else {
            log::warn("no se pudo serializar la configuración");
            return;
        };
        if let Err(e) = write_atomic_bytes(&path, text.as_bytes()) {
            log::warn(&format!("no se pudo guardar la configuración: {e}"));
        }
    }

    pub fn bytes_per_second(&self) -> u64 {
        let video = self.bitrate_mbps as u64 * 1_000_000 / 8;
        let audio = if self.audio_on() { self.audio_bitrate_kbps as u64 * 1000 / 8 } else { 0 };
        video + audio + video / 16
    }

    pub fn ram_seconds(&self) -> u32 {
        let per_second = self.bytes_per_second().max(1);
        (self.buffer_ram_mb as u64 * 1024 * 1024 / per_second).max(1).min(u32::MAX as u64) as u32
    }

    pub fn real_seconds(&self) -> u32 {
        if self.buffer_disk { self.seconds } else { self.seconds.min(self.ram_seconds()) }
    }

    pub fn disk_bytes(&self) -> u64 {

        (self.seconds as u64 * self.bytes_per_second() * 3 / 2).clamp(64 << 20, 16 << 30)
    }

    pub fn normalize(&mut self) {
        self.seconds = self.seconds.clamp(MIN_SECONDS, MAX_SECONDS);
        self.bitrate_mbps = self.bitrate_mbps.clamp(MIN_MBPS, MAX_MBPS);
        self.fps = self.fps.clamp(15, 240);
        self.custom_width = even(self.custom_width.clamp(160, 7680));
        self.custom_height = even(self.custom_height.clamp(120, 4320));
        self.keyframe_seconds = self.keyframe_seconds.clamp(1, 10);
        self.cq = self.cq.clamp(1, 51);
        self.audio_bitrate_kbps = self.audio_bitrate_kbps.clamp(64, 320);
        self.desktop_volume = self.desktop_volume.min(200);
        self.game_volume = self.game_volume.min(200);
        self.mic_volume = self.mic_volume.min(300);
        self.buffer_ram_mb = self.buffer_ram_mb.clamp(64, 8192);
        if self.output_dir.as_os_str().is_empty() {
            self.output_dir = Config::default().output_dir;
        }
        if self.filename_template.trim().is_empty() {
            self.filename_template = DEFAULT_TEMPLATE.into();
        }
        if crate::app::keys::parse(&self.hotkey_save).is_none() {
            self.hotkey_save = "Ctrl+Shift+S".into();
        }
        for key in [
            &mut self.hotkey_buffer,
            &mut self.hotkey_mic,
            &mut self.hotkey_record,
            &mut self.hotkey_pause_record,
            &mut self.hotkey_stop_record,
        ] {
            if !key.trim().is_empty() && crate::app::keys::parse(key).is_none() {
                key.clear();
            }
        }
        let idioma = self.language.trim().to_ascii_lowercase();
        self.language = match idioma.as_str() {
            "es" | "en" | "pt" => idioma,
            _ => "auto".into(),
        };
    }

    pub fn audio_on(&self) -> bool {
        self.game_audio || self.desktop_audio || self.mic_audio
    }

    pub fn video_size(&self, native: (u32, u32)) -> (u32, u32) {
        if native.0 == 0 || native.1 == 0 {
            return (2, 2);
        }
        let (w, h) = if self.resolution == 0 {
            native
        } else if self.resolution == 1 {
            (self.custom_width, self.custom_height)
        } else {
            let short = self.resolution;
            if native.0 >= native.1 {
                (short * native.0 / native.1, short)
            } else {
                (short, short * native.1 / native.0)
            }
        };
        (even(w).max(2), even(h).max(2))
    }

    pub fn output_name(&self, source: &str, duration: f64) -> String {
        let now = chrono_like_now();
        let mut name = self.filename_template.clone();
        name = name.replace("{date}", &now.0);
        name = name.replace("{time}", &now.1);
        name = name.replace("{source}", source);
        name = name.replace("{game}", source);
        name = name.replace("{duration}", &format!("{duration:.0}s"));
        let bad = ['/', '\\', ':', '*', '?', '"', '<', '>', '|', '{', '}'];
        for c in bad {
            name = name.replace(c, "_");
        }
        if name.trim().is_empty() {
            name = "Clipardos".into();
        }
        name
    }

    pub fn record_name(&self) -> String {
        let (date, time) = chrono_like_now();
        format!("Grabacion_{date}_{time}")
    }
}

fn even(v: u32) -> u32 {
    v & !1
}

fn read_config_text(path: &Path) -> Option<String> {
    for attempt in 0..6 {
        match fs::read_to_string(path) {
            Ok(text) => return Some(text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(err) if attempt == 5 => {
                log::warn(&format!("no se pudo leer la configuración: {err}"));
                return None;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(12)),
        }
    }
    None
}

pub fn write_atomic(path: &Path, text: &str) {
    let _ = write_atomic_bytes(path, text.as_bytes());
}

pub fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let ext = match path.extension().and_then(|e| e.to_str()) {
        Some(prev) => format!("{prev}.{pid}.{seq}.tmp"),
        None => format!("{pid}.{seq}.tmp"),
    };
    let temp = path.with_extension(ext);
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
    if let Err(err) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    drop(file);
    for attempt in 0..6 {
        match fs::rename(&temp, path) {
            Ok(()) => return Ok(()),
            Err(err)
                if attempt < 5
                    && (err.kind() == std::io::ErrorKind::PermissionDenied
                        || matches!(err.raw_os_error(), Some(5 | 32))) =>
            {
                std::thread::sleep(Duration::from_millis(8));
            }
            Err(err) => {
                let _ = fs::remove_file(&temp);
                return Err(err);
            }
        }
    }
    let _ = fs::remove_file(&temp);
    Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "rename failed"))
}

pub fn date_stamp() -> String {
    let (y, m, d, _, _, _) = local_now();
    format!("{y:04}{m:02}{d:02}")
}

pub fn stamp_of(secs: u64) -> String {
    let (y, m, d, h, mi, _) = local_parts(secs);
    format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}")
}

pub fn local_now() -> (i64, u32, u32, u32, u32, u32) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    local_parts(secs)
}

fn local_parts(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    let utc = (y as u16, m as u16, d as u16, (rem / 3600) as u16, ((rem / 60) % 60) as u16, (rem % 60) as u16);
    let local = windows::Win32::Foundation::SYSTEMTIME {
        wYear: utc.0,
        wMonth: utc.1,
        wDayOfWeek: 0,
        wDay: utc.2,
        wHour: utc.3,
        wMinute: utc.4,
        wSecond: utc.5,
        wMilliseconds: 0,
    };
    let mut result = windows::Win32::Foundation::SYSTEMTIME::default();
    let ok = unsafe { windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime(None, &local, &mut result).is_ok() };
    if ok {
        (result.wYear as i64, result.wMonth as u32, result.wDay as u32, result.wHour as u32, result.wMinute as u32, result.wSecond as u32)
    } else {
        (y, m, d, (rem / 3600) as u32, ((rem / 60) % 60) as u32, (rem % 60) as u32)
    }
}

fn chrono_like_now() -> (String, String) {
    let (y, m, d, h, mi, s) = local_now();
    (format!("{y:04}-{m:02}-{d:02}"), format!("{h:02}-{mi:02}-{s:02}"))
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

pub fn data_root() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Clipardos")
        .join("rust")
}

pub fn config_path() -> PathBuf {
    data_root().join("settings-rust.json")
}

pub fn load() -> Config {
    Config::load()
}

pub fn config_mtime() -> Option<std::time::SystemTime> {
    fs::metadata(config_path()).and_then(|m| m.modified()).ok()
}

pub fn log_dir() -> PathBuf {
    data_root().join("logs")
}

pub fn ensure_dirs() -> Result<()> {
    fs::create_dir_all(data_root()).context("crear carpeta de datos")?;
    fs::create_dir_all(log_dir()).context("crear carpeta de registros")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_multi_char_hotkeys() {
        let mut cfg = Config::default();
        cfg.hotkey_save = "PrintScreen".into();
        cfg.hotkey_record = "InvalidKeyName".into();
        cfg.normalize();
        assert_eq!(cfg.hotkey_save, "PrintScreen");
        assert_eq!(cfg.hotkey_record, "");
    }

    #[test]
    fn video_size_handles_zero_and_scales_even() {
        let mut cfg = Config::default();
        cfg.resolution = 1080;
        assert_eq!(cfg.video_size((0, 1080)), (2, 2));
        assert_eq!(cfg.video_size((2560, 1440)), (1920, 1080));
        assert_eq!(cfg.video_size((1080, 1920)), (1080, 1920));
    }

    #[test]
    fn default_bitrate_fits_full_duration_in_ram_buffer() {
        let cfg = Config::default();
        assert_eq!(cfg.bitrate_mbps, 16);
        assert_eq!(cfg.keyframe_seconds, 2);
        assert_eq!(cfg.resolution, 1080);
        assert!(cfg.mic_audio);
        assert!(!cfg.sound_on_save);
        assert_eq!(cfg.filename_template, "{game}_{date}_{time}");
        assert_eq!(cfg.real_seconds(), cfg.seconds);
    }

    #[test]
    fn concurrent_save_and_load_preserves_resolution_and_hotkeys() {
        let dir = std::env::temp_dir().join(format!("clipardos-cfg-race-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings-rust.json");

        let mut initial = Config::default();
        initial.resolution = 1440;
        initial.hotkey_save = "F6".into();
        initial.hotkey_record = "F7".into();
        let bytes = serde_json::to_vec_pretty(&initial).unwrap();
        write_atomic_bytes(&path, &bytes).unwrap();

        let shared_path = std::sync::Arc::new(path);
        let mut handles = Vec::new();
        for tid in 0..8 {
            let p = shared_path.clone();
            handles.push(std::thread::spawn(move || {
                for step in 0..40 {
                    let mut cfg = Config::default();
                    cfg.resolution = 1440;
                    cfg.hotkey_save = "F6".into();
                    cfg.hotkey_record = "F7".into();
                    cfg.mic_audio = (tid + step) % 2 == 0;
                    let json = serde_json::to_vec_pretty(&cfg).unwrap();
                    write_atomic_bytes(&p, &json).unwrap();
                }
            }));
        }
        for _ in 0..2 {
            let p = shared_path.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..80 {
                    let cfg = Config::load_from(&p);
                    assert_eq!(cfg.resolution, 1440);
                    assert_eq!(cfg.hotkey_save, "F6");
                    assert_eq!(cfg.hotkey_record, "F7");
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(!dir.join("settings-rust.json.bad").exists());
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_from_missing_and_invalid_behave_safely() {
        let dir = std::env::temp_dir().join(format!("clipardos-cfg-load-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings-rust.json");

        let missing = Config::load_from(&path);
        assert_eq!(missing.resolution, 1080);

        fs::write(&path, "{broken json").unwrap();
        let invalid = Config::load_from(&path);
        assert_eq!(invalid.resolution, 1080);
        assert!(dir.join("settings-rust.json.bad").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
