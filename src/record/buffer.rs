use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};

use super::encoder::Packet;
use super::mux::{Entry, Source};
use crate::config::{self, Config};
use crate::log;

pub enum Buffer {
    Mem { packets: VecDeque<Packet>, bytes: usize, max_bytes: usize },
    Disk(Disk),
}

pub struct Disk {

    file: Option<File>,
    path: PathBuf,
    entries: VecDeque<Entry>,
    write_at: u64,
    capacity: u64,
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
            Self::Disk(disk) => disk.push(&packet),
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
            Self::Disk(disk) => disk.entries.back().map(|e| e.pts),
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

static NOMBRE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

impl Disk {

    fn limpiar_viejos() {
        let dir = config::data_root().join("cache");
        let Ok(entries) = std::fs::read_dir(&dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("buffer-") && name.ends_with(".bin") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn open(config: &Config) -> Result<Self> {
        let capacity = config.disk_bytes();
        let dir = config::data_root().join("cache");
        std::fs::create_dir_all(&dir).with_context(|| format!("no se pudo crear {}", dir.display()))?;

        let path = dir.join(format!("buffer-{}-{}.bin", std::process::id(), NOMBRE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let file = OpenOptions::new().create(true).read(true).write(true).truncate(true).open(&path)
            .with_context(|| format!("no se pudo abrir {}", path.display()))?;

        file.set_len(capacity).with_context(|| format!("no hay lugar para {} MB de búfer en disco", capacity / (1 << 20)))?;
        Ok(Self { file: Some(file), path, entries: VecDeque::new(), write_at: 0, capacity })
    }

    fn push(&mut self, packet: &Packet) {
        let len = packet.data.len() as u64;
        if len == 0 || len > self.capacity {
            return;
        }
        if self.write_at + len > self.capacity {
            self.write_at = 0;
        }

        while let Some(front) = self.entries.front() {
            let (from, to) = (front.offset, front.offset + front.len as u64);
            if to <= self.write_at || from >= self.write_at + len {
                break;
            }
            self.entries.pop_front();
        }
        if let Some(file) = self.file.as_mut() {
            let write = file.seek(SeekFrom::Start(self.write_at)).and_then(|_| file.write_all(&packet.data));
            if let Err(e) = write {
                log::warn(&format!("no se pudo escribir el búfer en disco: {e}"));
                return;
            }
        }
        self.entries.push_back(Entry { offset: self.write_at, len: len as u32, pts: packet.pts, key: packet.key });
        self.write_at += len;
    }

    fn trim(&mut self, min_pts: i64) {
        if let Some(start) = inicio_clip(self.entries.iter().map(|e| (e.pts, e.key)), min_pts) {
            self.entries.drain(..start);
        }
    }

    fn snapshot(&mut self, min_pts: i64) -> Option<Source> {
        let start = inicio_clip(self.entries.iter().map(|e| (e.pts, e.key)), min_pts)?;
        let entries: Vec<Entry> = self.entries.iter().skip(start).copied().collect();

        let file = self.file.as_ref()?.try_clone().ok()?;
        Some(Source::Disk { file, entries })
    }
}

impl Drop for Disk {
    fn drop(&mut self) {

        self.file.take();
        let _ = std::fs::remove_file(&self.path);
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
