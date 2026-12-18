use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::*;

use super::buffer::TempSegment;
use super::encoder::Packet;
use crate::mf::{self, time_of, Mf, FRAME_BYTES};

#[derive(Clone)]
pub struct DiskEntry {
    pub segment: Arc<TempSegment>,
    pub offset: u64,
    pub len: u32,
    pub pts: i64,
    pub key: bool,
}

pub enum Source {
    Mem(Vec<Packet>),
    Disk {
        entries: Vec<DiskEntry>,
        open: Option<(File, Arc<TempSegment>)>,
    },
}

impl Source {
    pub fn len(&self) -> usize {
        match self {
            Self::Mem(packets) => packets.len(),
            Self::Disk { entries, .. } => entries.len(),
        }
    }

    pub fn first_pts(&self) -> i64 {
        self.pts(0)
    }

    pub fn last_pts(&self) -> i64 {
        self.pts(self.len() - 1)
    }

    fn pts(&self, index: usize) -> i64 {
        match self {
            Self::Mem(packets) => packets[index].pts,
            Self::Disk { entries, .. } => entries[index].pts,
        }
    }

    pub fn keyframes(&self, base: i64) -> Vec<i64> {
        match self {
            Self::Mem(packets) => packets.iter().filter(|p| p.key).map(|p| p.pts - base).collect(),
            Self::Disk { entries, .. } => entries.iter().filter(|e| e.key).map(|e| e.pts - base).collect(),
        }
    }

    pub fn packet(&mut self, index: usize) -> Result<Packet> {
        match self {
            Self::Mem(packets) => Ok(packets[index].clone()),
            Self::Disk { entries, open } => {
                let entry = &entries[index];
                let need_open = open.as_ref().is_none_or(|(_, seg)| !Arc::ptr_eq(seg, &entry.segment));
                if need_open {
                    let f = File::open(&entry.segment.path)?;
                    *open = Some((f, entry.segment.clone()));
                }
                let (file, _) = open.as_mut().unwrap();
                let mut data = vec![0u8; entry.len as usize];
                file.seek(SeekFrom::Start(entry.offset))?;
                file.read_exact(&mut data)?;
                Ok(Packet { data: Arc::from(data), pts: entry.pts, key: entry.key })
            }
        }
    }
}

pub struct Job {
    pub path: PathBuf,
    pub staging: PathBuf,
    pub video_type: Vec<u8>,
    pub packets: Source,
    pub base: i64,
    pub frame_duration: i64,
    pub audio: Option<Vec<i16>>,
    pub audio_bitrate_kbps: u32,
}

pub fn write(mut job: Job) -> Result<PathBuf> {
    let _mf = Mf::init();
    let kf = job.packets.keyframes(job.base);
    let wave = job.audio.as_deref().map(crate::clipcache::wave_from_pcm).unwrap_or_default();
    let result = write_mp4(&mut job);
    match result {
        Err(err) => {
            let _ = std::fs::remove_file(&job.staging);
            Err(err)
        }
        Ok(()) => {
            if let Err(err) = std::fs::rename(&job.staging, &job.path) {
                let _ = std::fs::remove_file(&job.staging);
                return Err(err.into());
            }
            crate::clipcache::save(&job.path, &wave, &kf);
            Ok(job.path)
        }
    }
}

fn write_mp4(job: &mut Job) -> Result<()> {
    if let Some(parent) = job.staging.parent() { std::fs::create_dir_all(parent)?; }
    unsafe {
        let video_type = MFCreateMediaType()?;
        MFInitAttributesFromBlob(&video_type, &job.video_type)?;
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 2)?;
        let attributes = attributes.unwrap();
        attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let path = HSTRING::from(job.staging.as_os_str());
        let writer = MFCreateSinkWriterFromURL(&path, None, &attributes)?;
        let video_stream = writer.AddStream(&video_type)?;
        writer.SetInputMediaType(video_stream, &video_type, None)?;
        let audio_stream = if job.audio.is_some() {
            let stream = writer.AddStream(&mf::aac_type_bitrate(job.audio_bitrate_kbps)?)?;
            writer.SetInputMediaType(stream, &mf::pcm_type()?, None)?;
            Some(stream)
        } else {
            None
        };
        writer.BeginWriting()?;
        let empty = Vec::new();
        let audio = job.audio.as_ref().unwrap_or(&empty);
        let total_audio_frames = audio.len() / 2;
        let total_packets = job.packets.len();
        let (mut video_index, mut audio_index) = (0usize, 0usize);
        const AUDIO_CHUNK: usize = 1024;
        loop {
            let video_time = (video_index < total_packets).then(|| job.packets.pts(video_index) - job.base);
            let audio_time = (audio_stream.is_some() && audio_index < total_audio_frames).then(|| time_of(audio_index as i64));
            let write_audio = match (video_time, audio_time) {
                (None, None) => break,
                (Some(v), Some(a)) => a < v,
                (None, Some(_)) => true,
                (Some(_), None) => false,
            };
            if write_audio {
                let frames = AUDIO_CHUNK.min(total_audio_frames - audio_index);
                let bytes = std::slice::from_raw_parts(audio[audio_index * 2..].as_ptr() as *const u8, frames * FRAME_BYTES);
                let time = time_of(audio_index as i64);
                let duration = time_of((audio_index + frames) as i64) - time;
                writer.WriteSample(audio_stream.unwrap(), &mf::sample(bytes, time, duration)?)?;
                audio_index += frames;
            } else {
                let packet = job.packets.packet(video_index)?;
                let time = packet.pts - job.base;
                let duration = if video_index + 1 < total_packets {
                    job.packets.pts(video_index + 1) - packet.pts
                } else {
                    job.frame_duration
                };
                let sample = mf::sample(&packet.data, time, duration.max(1))?;
                if packet.key {
                    sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
                }
                writer.WriteSample(video_stream, &sample)?;
                video_index += 1;
            }
        }
        writer.Finalize()?;
    }
    Ok(())
}
