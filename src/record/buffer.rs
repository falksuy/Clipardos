use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

use anyhow::{Context, Result};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

use super::encoder::Packet;
use super::mux::{DiskEntry, Source};
use crate::config::{self, Config};
use crate::log;

pub enum Buffer {
    Mem { packets: VecDeque<Packet>, bytes: usize, max_bytes: usize },
    Disk(Disk),
}

pub struct TempSegment {
    pub path: PathBuf,
}

impl Drop for TempSegment {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Clone)]
struct SegEntry {
    segment: Arc<TempSegment>,
    offset: u64,
    len: u32,
    pts: i64,
    key: bool,
}

enum DiskMsg {
    Push(Packet),
    Trim(i64),
    Snapshot(i64, mpsc::SyncSender<Option<Source>>),
    Stop,
}

pub struct Disk {
    tx: mpsc::SyncSender<DiskMsg>,
    last_pts: Option<i64>,
    handle: Option<JoinHandle<()>>,
}

struct ActiveSegment {
    file: File,
    meta: Arc<TempSegment>,
    bytes: u64,
}

struct DiskInner {
    entries: VecDeque<SegEntry>,
    active: Option<ActiveSegment>,
    total_bytes: u64,
    capacity: u64,
    segment_limit: u64,
    total_errors: u32,
}

impl Buffer {
    pub fn new(config: &Config) -> Self {
        if config.buffer_disk {
            match Disk::open(config) {
                Ok(disk) => return Self::Disk(disk),
                Err(e) => log::warn(&format!("no se pudo usar el búfer en disco, se usa la memoria: {e}")),
            }
        }

        Disk::limpiar_viejos();
        Self::Mem { packets: VecDeque::new(), bytes: 0, max_bytes: config.buffer_ram_mb as usize * 1024 * 1024 }
    }

    pub fn push(&mut self, packet: Packet) {
        match self {
            Self::Mem { packets, bytes, .. } => {
                *bytes += packet.data.len();
                packets.push_back(packet);
            }
            Self::Disk(disk) => disk.push(packet),
        }
    }

    pub fn trim(&mut self, min_pts: i64) {
        match self {
            Self::Mem { packets, bytes, max_bytes } => {
                if let Some(start) = inicio_clip(packets.iter().map(|p| (p.pts, p.key)), min_pts) {
                    for packet in packets.drain(..start) {
                        *bytes -= packet.data.len();
                    }
                }

                while *bytes > *max_bytes && packets.len() > 1 {
                    let drop = packets.iter().skip(1).position(|p| p.key).map(|index| index + 1).unwrap_or(packets.len());
                    for packet in packets.drain(..drop) {
                        *bytes -= packet.data.len();
                    }
                }
            }
            Self::Disk(disk) => disk.trim(min_pts),
        }
    }

    pub fn last_pts(&self) -> Option<i64> {
        match self {
            Self::Mem { packets, .. } => packets.back().map(|p| p.pts),
            Self::Disk(disk) => disk.last_pts,
        }
    }

    pub fn snapshot(&mut self, min_pts: i64) -> Option<Source> {
        match self {
            Self::Mem { packets, .. } => {
                let start = inicio_clip(packets.iter().map(|p| (p.pts, p.key)), min_pts)?;

                Some(Source::Mem(packets.iter().skip(start).cloned().collect()))
            }
            Self::Disk(disk) => disk.snapshot(min_pts),
        }
    }
}

static NOMBRE: AtomicU32 = AtomicU32::new(0);

impl Disk {

    fn limpiar_viejos() {
        let dir = config::data_root().join("cache");
        let Ok(entries) = std::fs::read_dir(&dir) else { return };
        let my_pid = std::process::id();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(pid) = buffer_pid(&name) else { continue };
            if pid != my_pid && !pid_alive(pid) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn open(config: &Config) -> Result<Self> {
        Self::limpiar_viejos();
        let capacity = config.disk_bytes();
        let first = open_segment()?;
        let segment_limit = (capacity / 5).clamp(16 << 20, 256 << 20);
        let (tx, rx) = mpsc::sync_channel(256);
        let handle = std::thread::Builder::new()
            .name("clipardos-disk-buf".into())
            .spawn(move || {
                let mut inner = DiskInner {
                    entries: VecDeque::new(),
                    active: Some(first),
                    total_bytes: 0,
                    capacity,
                    segment_limit,
                    total_errors: 0,
                };
                while let Ok(msg) = rx.recv() {
                    match msg {
                        DiskMsg::Push(packet) => inner.push(&packet),
                        DiskMsg::Trim(min_pts) => inner.trim(min_pts),
                        DiskMsg::Snapshot(min_pts, reply) => {
                            let _ = reply.send(inner.snapshot(min_pts));
                        }
                        DiskMsg::Stop => break,
                    }
                }
            })
            .context("no se pudo iniciar el hilo del búfer en disco")?;
        Ok(Self { tx, last_pts: None, handle: Some(handle) })
    }

    fn push(&mut self, packet: Packet) {
        self.last_pts = Some(packet.pts);
        let _ = self.tx.send(DiskMsg::Push(packet));
    }

    fn trim(&mut self, min_pts: i64) {
        let _ = self.tx.try_send(DiskMsg::Trim(min_pts));
    }

    fn snapshot(&mut self, min_pts: i64) -> Option<Source> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx.send(DiskMsg::Snapshot(min_pts, reply_tx)).ok()?;
        reply_rx.recv().ok().flatten()
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = self.tx.send(DiskMsg::Stop);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn open_segment() -> Result<ActiveSegment> {
    let dir = config::data_root().join("cache");
    std::fs::create_dir_all(&dir).with_context(|| format!("no se pudo crear {}", dir.display()))?;
    let path = dir.join(format!("buffer-{}-{}.bin", std::process::id(), NOMBRE.fetch_add(1, Ordering::Relaxed)));
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)
        .with_context(|| format!("no se pudo abrir {}", path.display()))?;
    Ok(ActiveSegment {
        meta: Arc::new(TempSegment { path }),
        file,
        bytes: 0,
    })
}

impl DiskInner {
    fn rotate_if_needed(&mut self, key: bool, incoming: u64) -> bool {
        let need_new = match self.active.as_ref() {
            None => true,
            Some(seg) => {
                (key && seg.bytes >= self.segment_limit)
                    || (seg.bytes > 0 && seg.bytes + incoming > self.segment_limit * 2)
            }
        };
        if !need_new {
            return true;
        }
        if let Some(mut old) = self.active.take() {
            let _ = old.file.flush();
        }
        match open_segment() {
            Ok(seg) => {
                self.active = Some(seg);
                true
            }
            Err(err) => {
                self.warn_once(&format!("no se pudo crear segmento de búfer: {err}"));
                false
            }
        }
    }

    fn warn_once(&mut self, msg: &str) {
        if self.total_errors < 5 {
            self.total_errors += 1;
            log::warn(msg);
        }
    }

    fn push(&mut self, packet: &Packet) {
        let len = packet.data.len() as u64;
        if len == 0 || len > self.capacity {
            return;
        }
        if !self.rotate_if_needed(packet.key, len) {
            return;
        }
        while self.total_bytes + len > self.capacity && self.entries.len() > 1 {
            let drop = self.entries.iter().skip(1).position(|e| e.key).map(|i| i + 1).unwrap_or(self.entries.len());
            for removed in self.entries.drain(..drop) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.len as u64);
            }
        }
        let Some(seg) = self.active.as_mut() else { return };
        let offset = seg.bytes;
        if let Err(err) = seg.file.write_all(&packet.data) {
            self.active = None;
            self.warn_once(&format!("no se pudo escribir el búfer en disco: {err}"));
            return;
        }
        seg.bytes += len;
        self.total_bytes += len;
        self.entries.push_back(SegEntry {
            segment: seg.meta.clone(),
            offset,
            len: len as u32,
            pts: packet.pts,
            key: packet.key,
        });
    }

    fn trim(&mut self, min_pts: i64) {
        if let Some(start) = inicio_clip(self.entries.iter().map(|e| (e.pts, e.key)), min_pts) {
            for removed in self.entries.drain(..start) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.len as u64);
            }
        }
    }

    fn snapshot(&mut self, min_pts: i64) -> Option<Source> {
        if let Some(seg) = self.active.as_mut() {
            let _ = seg.file.flush();
        }
        let start = inicio_clip(self.entries.iter().map(|e| (e.pts, e.key)), min_pts)?;
        let entries = self
            .entries
            .iter()
            .skip(start)
            .map(|e| DiskEntry {
                segment: e.segment.clone(),
                offset: e.offset,
                len: e.len,
                pts: e.pts,
                key: e.key,
            })
            .collect();
        Some(Source::Disk { entries, open: None })
    }
}

fn buffer_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("buffer-")?.strip_suffix(".bin")?;
    let (pid_str, _) = rest.split_once('-')?;
    pid_str.parse::<u32>().ok()
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code).is_ok() && code == 259;
        let _ = CloseHandle(handle);
        ok
    }
}

fn inicio_clip(items: impl Iterator<Item = (i64, bool)>, min_pts: i64) -> Option<usize> {
    let (mut primero, mut anterior) = (None, None);
    for (index, (pts, key)) in items.enumerate() {
        if key {
            if primero.is_none() {
                primero = Some(index);
            }
            if pts <= min_pts {
                anterior = Some(index);
            }
        }
    }
    anterior.or(primero)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(pts: i64, key: bool, val: u8, size: usize) -> Packet {
        Packet { data: Arc::from(vec![val; size]), pts, key }
    }

    #[test]
    fn disk_snapshot_stays_immutable_when_ring_keeps_writing() {
        let mut inner = DiskInner {
            entries: VecDeque::new(),
            active: Some(open_segment().unwrap()),
            total_bytes: 0,
            capacity: 4096,
            segment_limit: 512,
            total_errors: 0,
        };
        for i in 0..8 {
            inner.push(&pkt(i * 1000, i % 2 == 0, (i + 1) as u8, 256));
        }
        let mut snap = inner.snapshot(0).unwrap();
        for i in 8..30 {
            inner.push(&pkt(i * 1000, i % 2 == 0, (i + 1) as u8, 256));
            inner.trim((i - 4) * 1000);
        }
        assert_eq!(snap.len(), 8);
        for i in 0..8usize {
            let p = snap.packet(i).unwrap();
            assert_eq!(p.pts, i as i64 * 1000);
            assert!(p.data.iter().all(|&b| b == (i + 1) as u8));
        }
    }

    #[test]
    fn inicio_clip_picks_latest_keyframe_at_or_before_min_pts() {
        let items = [(0, true), (10, false), (20, true), (30, false), (40, true)];
        assert_eq!(inicio_clip(items.into_iter(), 25), Some(2));
        assert_eq!(inicio_clip([(5, false), (15, true), (30, true)].into_iter(), 0), Some(1));
        assert_eq!(inicio_clip([(5, false), (15, false)].into_iter(), 0), None);
    }

    #[test]
    fn parses_buffer_segment_pid() {
        assert_eq!(buffer_pid("buffer-1234-9.bin"), Some(1234));
        assert_eq!(buffer_pid("buffer-bad-9.bin"), None);
        assert_eq!(buffer_pid("other.bin"), None);
    }
}
