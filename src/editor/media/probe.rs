use std::path::Path;

use anyhow::{anyhow, Result};
use windows::core::GUID;
use windows::Win32::Media::MediaFoundation::*;

use super::io::{open_reader, split, AUDIO, EOS, SOURCE, VIDEO};

#[derive(Clone, Debug, Default)]
pub struct Probe {

    pub duration: i64,
    pub width: u32,
    pub height: u32,

    pub frame_rate: (u32, u32),

    pub subtype: GUID,

    pub seq: Vec<u8>,

    pub audio: Option<(GUID, u32, u32)>,
}

impl Probe {
    pub fn fps(&self) -> f64 {
        let (tops, bottoms) = self.frame_rate;
        if bottoms > 0 {
            tops as f64 / bottoms as f64
        } else {
            0.0
        }
    }

    pub fn codec(&self) -> &'static str {
        match self.subtype {
            s if s == MFVideoFormat_H264 => "H.264",
            s if s == MFVideoFormat_HEVC => "HEVC",
            _ => "otro",
        }
    }

    pub fn same_format(&self, other: &Probe) -> bool {
        self.subtype == other.subtype && (self.width, self.height) == (other.width, other.height) && self.seq == other.seq && self.audio == other.audio
    }
}

pub fn probe(path: &Path) -> Result<Probe> {
    unsafe {
        let source = open_reader(path, false, None, false)?;
        let duration = source
            .GetPresentationAttribute(SOURCE, &MF_PD_DURATION)
            .ok()
            .and_then(|value| u64::try_from(&value).ok())
            .unwrap_or(0) as i64;
        let video = source.GetNativeMediaType(VIDEO, 0).map_err(|_| anyhow!("el archivo no tiene video"))?;
        let (width, height) = split(video.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0));
        let mut seq = Vec::new();

        if let Ok(len) = video.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
            seq = vec![0u8; len as usize];
            let _ = video.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut seq, None);
        }
        let audio = source.GetNativeMediaType(AUDIO, 0).ok().map(|sound| {
            (
                sound.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default(),
                sound.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(0),
                sound.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(0),
            )
        });
        Ok(Probe {
            duration,
            width,
            height,
            frame_rate: split(video.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0)),
            subtype: video.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default(),
            seq,
            audio,
        })
    }
}

pub fn keyframes(path: &Path) -> Result<Vec<i64>> {
    if let Some(keys) = mp4_index(path) {
        return Ok(keys);
    }
    unsafe {
        let source = open_reader(path, false, None, false)?;
        source.SetStreamSelection(super::io::ANY, false)?;
        source.SetStreamSelection(VIDEO, true)?;
        let mut keys = Vec::new();
        loop {
            let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
            source.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))?;

            if sample.is_some_and(|s| s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0) {
                keys.push(time);
            }
            if flags & EOS != 0 {
                break;
            }
        }
        if keys.is_empty() {
            keys.push(0);
        }
        Ok(keys)
    }
}

fn atoms(mut block: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        if block.len() < 8 {
            return None;
        }
        let declared = u32::from_be_bytes(block[..4].try_into().ok()?) as usize;
        let name: [u8; 4] = block[4..8].try_into().ok()?;

        let (header, size) = match declared {
            1 => (16, u64::from_be_bytes(block.get(8..16)?.try_into().ok()?) as usize),
            0 => (8, block.len()),
            n => (8, n),
        };
        if size < header || size > block.len() {
            return None;
        }
        let body = &block[header..size];
        block = &block[size..];
        Some((name, body))
    })
}

fn inside<'a>(block: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    atoms(block).find(|(found, _)| found == name).map(|(_, body)| body)
}

fn number(block: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(block.get(at..at + 4)?.try_into().ok()?))
}

fn mp4_index(path: &Path) -> Option<Vec<i64>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let total = file.metadata().ok()?.len();

    let mut at = 0u64;
    let moov = loop {
        if at + 8 > total {
            return None;
        }
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0u8; 16];
        file.read_exact(&mut head[..8]).ok()?;
        let short = u32::from_be_bytes(head[..4].try_into().ok()?) as u64;
        let (header, size) = match short {
            1 => {
                file.read_exact(&mut head[8..16]).ok()?;
                (16u64, u64::from_be_bytes(head[8..16].try_into().ok()?))
            }
            0 => (8u64, total - at),
            n => (8u64, n),
        };
        if size < header {
            return None;
        }
        if &head[4..8] == b"moov" {
            let mut body = vec![0u8; (size - header) as usize];
            file.read_exact(&mut body).ok()?;
            break body;
        }
        at += size;
    };

    for trak in atoms(&moov).filter(|(name, _)| name == b"trak").map(|(_, body)| body) {
        let media = inside(trak, b"mdia")?;
        if inside(media, b"hdlr")?.get(8..12)? != b"vide" {
            continue;
        }
        let header = inside(media, b"mdhd")?;

        let scale = if header[0] == 1 { number(header, 20)? } else { number(header, 12)? } as i64;
        let table = inside(inside(media, b"minf")?, b"stbl")?;

        let mut starts = Vec::new();
        let mut time = 0i64;
        let durations = inside(table, b"stts")?;
        for entry in 0..number(durations, 4)? as usize {
            let count = number(durations, 8 + entry * 8)?;
            let step = number(durations, 12 + entry * 8)? as i64;
            for _ in 0..count {
                starts.push(time);
                time += step;
            }
        }
        let to_100ns = |t: i64| t * 10_000_000 / scale.max(1);
        let keys: Vec<i64> = match inside(table, b"stss") {

            Some(list) => (0..number(list, 4)? as usize)
                .filter_map(|i| number(list, 8 + i * 4))
                .filter_map(|n| starts.get((n as usize).checked_sub(1)?).copied())
                .map(to_100ns)
                .collect(),

            None => starts.iter().copied().map(to_100ns).collect(),
        };
        return (!keys.is_empty()).then_some(keys);
    }
    None
}
