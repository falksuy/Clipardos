use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::*;

use super::encoder::Packet;
use crate::mf::{self, FRAME_BYTES};

pub struct Recording {
    writer: IMFSinkWriter,
    video_stream: u32,
    audio_stream: Option<u32>,

    path: PathBuf,

    final_path: PathBuf,

    base: i64,
    frames: u64,

    ultimo_pts: i64,

    paused: i64,

    finished: bool,
}

impl Recording {
    pub fn open(final_path: PathBuf, video_type: &[u8], audio_bitrate_kbps: u32, with_audio: bool) -> Result<Self> {
        let path = final_path.with_extension("grabando.mp4");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("no se pudo crear {}", parent.display()))?;
        }
        unsafe {
            let media_type = MFCreateMediaType()?;
            MFInitAttributesFromBlob(&media_type, video_type)?;
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 2)?;
            let attributes = attributes.ok_or_else(|| anyhow!("sin atributos del escritor"))?;

            attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_FMPEG4)?;

            attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            let url = HSTRING::from(path.as_os_str());
            let writer = MFCreateSinkWriterFromURL(&url, None, &attributes)?;
            let video_stream = writer.AddStream(&media_type)?;
            writer.SetInputMediaType(video_stream, &media_type, None)?;
            let audio_stream = if with_audio {
                let stream = writer.AddStream(&mf::aac_type_bitrate(audio_bitrate_kbps)?)?;
                writer.SetInputMediaType(stream, &mf::pcm_type()?, None)?;
                Some(stream)
            } else {
                None
            };
            writer.BeginWriting()?;
            Ok(Self { writer, video_stream, audio_stream, path, final_path, base: 0, frames: 0, finished: false, ultimo_pts: -1, paused: 0 })
        }
    }

    pub fn video(&mut self, packet: &Packet, frame_duration: i64) -> Result<bool> {
        if self.frames == 0 {
            if !packet.key {
                return Ok(false);
            }
            self.base = packet.pts;
        }
        let time = packet.pts - self.base - self.paused;

        let duration = if self.ultimo_pts < 0 { frame_duration } else { (time - self.ultimo_pts).max(1) };
        let sample = unsafe { mf::sample(&packet.data, time, duration)? };
        unsafe {
            if packet.key {
                sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
            }
            self.writer.WriteSample(self.video_stream, &sample)?;
        }
        self.ultimo_pts = time;
        self.frames += 1;
        Ok(true)
    }

    pub fn audio(&mut self, samples: &[i16], first: i64) -> Result<()> {
        let Some(stream) = self.audio_stream else { return Ok(()) };
        if samples.is_empty() {
            return Ok(());
        }

        let base = self.base + self.paused;
        let from = (base - mf::time_of(first)).max(0);
        let skip = ((mf::frames_at(from)) as usize).min(samples.len() / 2);
        let samples = &samples[skip * 2..];
        let frames = samples.len() / 2;
        if frames == 0 {
            return Ok(());
        }
        let time = mf::time_of(first + skip as i64) - base;
        let bytes = unsafe { std::slice::from_raw_parts(samples.as_ptr() as *const u8, frames * FRAME_BYTES) };
        let duration = mf::time_of(first + skip as i64 + frames as i64) - mf::time_of(first + skip as i64);
        let sample = unsafe { mf::sample(bytes, time, duration)? };
        unsafe { self.writer.WriteSample(stream, &sample)? };
        Ok(())
    }

    pub fn base(&self) -> i64 {
        self.base
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn skip(&mut self, delta: i64) {
        if self.frames > 0 && delta > 0 {
            self.paused += delta;
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn finish(mut self) -> Result<(PathBuf, PathBuf)> {
        unsafe { self.writer.Finalize()? };
        self.finished = true;
        Ok((self.path.clone(), self.final_path.clone()))
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if self.frames == 0 {

            let _ = std::fs::remove_file(&self.path);
        } else {

            unsafe { let _ = self.writer.Finalize(); }
        }
    }
}
