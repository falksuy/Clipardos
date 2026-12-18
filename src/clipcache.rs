use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::log::app_dir;

pub const WAVE_BUCKET: i64 = 50_000;

const FORMAT: u32 = 2;

const OLD_AFTER: Duration = Duration::from_secs(60 * 24 * 60 * 60);

#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    format: u32,

    bytes: u64,
    saved_at: u64,

    peaks: String,
    levels: String,
    keyframes: Vec<i64>,
}

#[derive(Clone, Default)]
pub struct Wave {
    peaks: Vec<u8>,
    levels: Vec<u8>,
}

impl Wave {

    pub fn range(&self, from: i64, to: i64) -> (f32, f32) {
        let count = self.peaks.len().min(self.levels.len());
        let first = ((from.max(0) / WAVE_BUCKET) as usize).min(count);
        let last = (((to.max(0) + WAVE_BUCKET - 1) / WAVE_BUCKET) as usize).max(first + 1).min(count);
        let (peaks, levels) = (&self.peaks[first..last], &self.levels[first..last]);
        let peak = peaks.iter().copied().max().unwrap_or(0);

        let squares: u64 = levels.iter().map(|&v| (v as u32 * v as u32) as u64).sum();
        let mean = (squares as f32 / levels.len().max(1) as f32).sqrt();
        (peak as f32 / 255.0, mean / 255.0)
    }
}

const PER_SLOT: usize = crate::mf::frames_at(WAVE_BUCKET) as usize;

pub struct WaveBuilder {
    peaks: Vec<u8>,
    levels: Vec<u8>,

    top: u16,

    squares: f64,

    samples: usize,
}

impl WaveBuilder {
    pub fn new() -> Self {
        Self { peaks: Vec::new(), levels: Vec::new(), top: 0, squares: 0.0, samples: 0 }
    }

    pub fn push(&mut self, left: i16, right: i16) {
        self.top = self.top.max(left.unsigned_abs()).max(right.unsigned_abs());
        self.squares += (left as f64 * left as f64 + right as f64 * right as f64) / 2.0;
        self.samples += 1;
        if self.samples == PER_SLOT {
            self.close_slot();
        }
    }

    fn close_slot(&mut self) {
        let to_u8 = |value: f64| (value / 32768.0 * 255.0).round().clamp(0.0, 255.0) as u8;
        self.peaks.push(to_u8(self.top as f64));
        self.levels.push(to_u8((self.squares / self.samples.max(1) as f64).sqrt()));
        self.top = 0;
        self.squares = 0.0;
        self.samples = 0;
    }

    pub fn finish(mut self) -> Wave {
        if self.samples > 0 {
            self.close_slot();
        }
        Wave { peaks: self.peaks, levels: self.levels }
    }
}

pub fn wave_from_pcm(pcm: &[i16]) -> Wave {
    let mut builder = WaveBuilder::new();
    for pair in pcm.as_chunks::<2>().0 {
        builder.push(pair[0], pair[1]);
    }
    builder.finish()
}

fn as_hex(values: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(values.len() * 2);
    for value in values {
        let _ = write!(out, "{value:02x}");
    }
    out
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

fn dir() -> PathBuf {
    app_dir().join("cache")
}

pub fn cache_file(video: &Path) -> PathBuf {
    let path = std::fs::canonicalize(video).unwrap_or_else(|_| video.to_path_buf());

    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in path.to_string_lossy().to_lowercase().bytes() {
        hash = (hash ^ byte as u64).wrapping_mul(0x0100_0000_01b3);
    }
    dir().join(format!("{hash:016x}.json"))
}

pub fn prune() {
    let Some(cutoff) = SystemTime::now().checked_sub(OLD_AFTER) else { return };
    let Ok(entries) = std::fs::read_dir(dir()) else { return };
    for entry in entries.flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|when| when < cutoff);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn fingerprint(video: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(video).ok()?;
    let when = meta.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
    Some((meta.len(), when))
}

pub fn load(video: &Path) -> Option<(Wave, Vec<i64>)> {
    let (bytes, saved_at) = fingerprint(video)?;
    let file = cache_file(video);
    let stored: Stored = serde_json::from_str(&std::fs::read_to_string(&file).ok()?).ok()?;
    if stored.format != FORMAT || stored.bytes != bytes || stored.saved_at != saved_at {
        return None;
    }
    let (peaks, levels) = (from_hex(&stored.peaks)?, from_hex(&stored.levels)?);
    if peaks.len() != levels.len() {
        return None;
    }

    if let Ok(handle) = std::fs::File::options().write(true).open(&file) {
        let _ = handle.set_modified(SystemTime::now());
    }
    Some((Wave { peaks, levels }, stored.keyframes))
}

pub fn save(video: &Path, wave: &Wave, keyframes: &[i64]) {
    let Some((bytes, saved_at)) = fingerprint(video) else { return };
    let stored = Stored {
        format: FORMAT,
        bytes,
        saved_at,
        peaks: as_hex(&wave.peaks),
        levels: as_hex(&wave.levels),
        keyframes: keyframes.to_vec(),
    };
    let file = cache_file(video);
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_vec(&stored) {
        let _ = crate::config::write_atomic_bytes(&file, &json);
    }
}
