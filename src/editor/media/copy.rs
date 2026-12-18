use std::path::Path;

use anyhow::{anyhow, Result};
use windows::Win32::Media::MediaFoundation::*;

use super::clip::{Clip, Edit};
use super::io::{jump_to, EOS};
use super::mix::Mixer;
use super::probe::Probe;
use super::writer::{copy_type, copy_reader, pcm_stream, sink, video_stream, Progress};

pub(super) unsafe fn export_copy(edit: &Edit, parts: &[Clip], info: &Probe, out: &Path, prog: &Progress, plain_audio: bool) -> Result<()> {

    let (video_type, audio_type) = {
        let source = copy_reader(&parts[0].path)?;
        let video = copy_type(&source.GetNativeMediaType(super::io::VIDEO, 0)?)?;
        let audio = match (info.audio, plain_audio) {
            (Some(_), true) => Some(copy_type(&source.GetNativeMediaType(super::io::AUDIO, 0)?)?),
            _ => None,
        };
        (video, audio)
    };

    let sink = sink(out, false, None)?;
    let video_out = sink.AddStream(&video_type)?;
    sink.SetInputMediaType(video_out, &video_type, None)?;
    let audio_out = match &audio_type {
        Some(media_type) => {
            let stream = sink.AddStream(media_type)?;
            sink.SetInputMediaType(stream, media_type, None)?;
            Some(stream)
        }
        None => None,
    };

    let mut mixer = if plain_audio { None } else { Mixer::new(edit) };
    let mixed_out = if mixer.is_some() { Some(pcm_stream(&sink)?) } else { None };
    sink.BeginWriting()?;

    let mut writer = Copier { sink: &sink, video_out, audio_out, prog };
    let total: i64 = parts.iter().map(|part| (part.end() - part.start).max(1)).sum();
    let mut timeline_at = 0i64;
    let mut played = 0i64;
    for part in parts {
        let (copied_from, end_at) = writer.piece(part, timeline_at)?;
        let video_span = (end_at - copied_from).max(0);
        if let (Some(mix), Some(stream)) = (&mut mixer, mixed_out) {
            let late = (copied_from - part.src_in).max(0);
            let early = (part.src_in - copied_from).max(0);
            let mix_from = part.start + late;
            let mix_to = (mix_from + (video_span - early).max(0)).min(part.end());
            if mix_to > mix_from {
                mix.write(&sink, stream, mix_from, mix_to, timeline_at + early)?;
            }
        }
        timeline_at += video_span;
        played += (part.end() - part.start).max(1);
        prog.set(played as f32 / total as f32);
    }
    sink.Finalize()?;
    Ok(())
}

struct Copier<'a> {
    sink: &'a IMFSinkWriter,
    video_out: u32,
    audio_out: Option<u32>,
    prog: &'a Progress,
}

impl Copier<'_> {
    unsafe fn piece(&mut self, part: &Clip, timeline_at: i64) -> Result<(i64, i64)> {
        let source = copy_reader(&part.path)?;
        let video_in = video_stream(&source);
        if self.audio_out.is_none() {
            let _ = source.SetStreamSelection(super::io::AUDIO, false);
        }
        jump_to(&source, part.src_in)?;
        jump_to_keyframe(&source, part.src_in)?;

        let mut first: Option<i64> = None;
        let mut waiting_audio: Vec<(IMFSample, i64)> = Vec::new();
        let (mut video_done, mut audio_done) = (false, self.audio_out.is_none());
        let mut last_at = part.src_in;
        loop {
            if video_done && audio_done {
                break;
            }
            self.prog.check()?;
            let (mut index, mut flags, mut time, mut sample) = (0u32, 0u32, 0i64, None);
            source.ReadSample(super::io::ANY, 0, Some(&mut index), Some(&mut flags), Some(&mut time), Some(&mut sample))?;
            let is_video = index == video_in;
            if flags & EOS != 0 {
                if is_video {
                    video_done = true;
                } else {
                    audio_done = true;
                }
            }
            let Some(sample) = sample else { continue };

            if is_video {
                if video_done {
                    continue;
                }

                let Some(start) = ensure_start(&mut first, &sample, time, part, &mut waiting_audio, self.sink, self.audio_out, timeline_at)? else {
                    continue;
                };
                if time >= part.src_out() {
                    video_done = true;
                    continue;
                }
                let duration = sample.GetSampleDuration().unwrap_or(0);
                sample.SetSampleTime(time - start + timeline_at)?;
                self.sink.WriteSample(self.video_out, &sample)?;
                last_at = last_at.max(time + duration);
            } else if let Some(audio_out) = self.audio_out {
                if audio_done {
                    continue;
                }
                match first {

                    None => waiting_audio.push((sample, time)),
                    Some(start) => {
                        if time >= part.src_out() {
                            audio_done = true;
                        } else if time >= start {
                            sample.SetSampleTime(time - start + timeline_at)?;
                            self.sink.WriteSample(audio_out, &sample)?;
                        }
                    }
                }
            }
        }
        let start = first.ok_or_else(|| anyhow!("no se encontró video en {}", part.name()))?;
        Ok((start, last_at.max(start)))
    }
}

unsafe fn jump_to_keyframe(source: &IMFSourceReader, from: i64) -> Result<()> {
    loop {
        let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
        source.ReadSample(super::io::VIDEO, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))?;
        if sample.is_some_and(|s| s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0) {
            return jump_to(source, time);
        }
        if flags & EOS != 0 {
            return jump_to(source, from);
        }
    }
}

unsafe fn ensure_start(
    first: &mut Option<i64>,
    sample: &IMFSample,
    time: i64,
    part: &Clip,
    waiting: &mut Vec<(IMFSample, i64)>,
    sink: &IMFSinkWriter,
    audio_out: Option<u32>,
    timeline_at: i64,
) -> Result<Option<i64>> {
    if let Some(start) = *first {
        return Ok(Some(start));
    }
    if sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) == 0 {
        return Ok(None);
    }
    *first = Some(time);

    if let Some(audio_out) = audio_out {
        for (waiting_sample, at) in waiting.drain(..) {
            if at >= time && at < part.src_out() {
                waiting_sample.SetSampleTime(at - time + timeline_at)?;
                sink.WriteSample(audio_out, &waiting_sample)?;
            }
        }
    }
    Ok(Some(time))
}
