use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{anyhow, bail, Result};
use windows::Win32::Media::MediaFoundation::*;

use super::clip::{layers, Clip, Edit};
use super::frame::{canvas_size, same_shape, Frame, Placed};
use super::gpu::{alias_sample, black_pixels, blend_pixels, canvas_pixels, memory_sample, processor, read_pixels, Vp};
use super::io::{jump_to, open_reader, EOS, VIDEO};
use super::mix::Mixer;
use super::probe::Probe;
use super::writer::{pcm_stream, sink, ExportOpts, Progress};

const REPEAT_EVERY: i64 = 5_000_000;

struct Frames {
    source: IMFSourceReader,

    current: Option<(i64, IMFSample)>,
    ahead: Option<(i64, IMFSample)>,
    finished: bool,

    size: (u32, u32),
    alloc_height: u32,
    stride: i32,

    written: Option<(i64, i64)>,

    pixels: Vec<u8>,
}

impl Frames {
    unsafe fn open(clip: &Clip, from: i64, target: (u32, u32), gpu: Option<&IMFDXGIDeviceManager>) -> Result<Frames> {
        let source = open_reader(&clip.path, true, gpu, false)?;
        source.SetStreamSelection(super::io::ANY, false)?;
        source.SetStreamSelection(VIDEO, true)?;
        let (width, height) = target;
        let wanted = MFCreateMediaType()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        wanted.SetUINT64(&MF_MT_FRAME_SIZE, super::io::pack(width, height))?;
        if source.SetCurrentMediaType(VIDEO, None, &wanted).is_err() {
            if source.GetNativeMediaType(VIDEO, 0).and_then(|t| t.GetGUID(&MF_MT_SUBTYPE)).ok() == Some(MFVideoFormat_HEVC) {
                bail!("para recodificar clips HEVC hace falta instalar \"Extensiones de video HEVC\" (Microsoft Store)");
            }
            bail!("no se pudo decodificar {}", clip.name());
        }

        let actual = source.GetCurrentMediaType(VIDEO)?;
        let allocated = super::io::split(actual.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(super::io::pack(width, height))).1.max(height);
        let stride = actual.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(width as i32, |v| v as i32);
        jump_to(&source, from)?;
        Ok(Frames { source, current: None, ahead: None, finished: false, size: (width, height), alloc_height: allocated, stride, written: None, pixels: Vec::new() })
    }

    unsafe fn advance_to(&mut self, src: i64, tolerance: i64) -> Result<()> {
        loop {
            if self.ahead.is_none() && !self.finished {
                let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
                self.source.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))?;
                if flags & EOS != 0 {
                    self.finished = true;
                }
                if let Some(sample) = sample {
                    self.ahead = Some((time, sample));
                }
            }
            match &self.ahead {

                Some((time, _)) if *time <= src + tolerance || self.current.is_none() => self.current = self.ahead.take(),
                None if !self.finished => continue,
                _ => return Ok(()),
            }
        }
    }

    fn sample(&self) -> Option<&IMFSample> {
        self.current.as_ref().map(|(_, sample)| sample)
    }

    unsafe fn read(&mut self) -> Result<&[u8]> {
        let Some((_, sample)) = self.current.clone() else {
            return Err(anyhow!("sin cuadro"));
        };
        read_pixels(&sample, self.size.0, self.size.1, self.alloc_height, self.stride, &mut self.pixels)?;
        Ok(&self.pixels)
    }
}

struct Fit {
    direct: bool,
    placed: Option<Placed>,

    size: (u32, u32),
}

impl Fit {

    fn shows(&self) -> bool {
        self.direct || self.placed.is_some()
    }
}

unsafe fn canvas_sample(
    frames: &Frames,
    fit: &Fit,
    frame: &Frame,
    manager: &IMFDXGIDeviceManager,
    placers: &mut HashMap<(u32, u32), Vp>,
    size: (u32, u32),
) -> Result<IMFSample> {
    let sample = frames.sample().ok_or_else(|| anyhow!("sin cuadro"))?;
    match &fit.placed {
        Some(place) if !fit.direct => processor(placers, manager, frames.size, size, 1)?.place(sample, place, frame),
        _ => alias_sample(sample),
    }
}

unsafe fn canvas_pixels_of(frames: &mut Frames, fit: &Fit, size: (u32, u32), out: &mut Vec<u8>) -> Result<()> {
    match &fit.placed {
        Some(place) if !fit.direct => {
            frames.read()?;

            let source = std::mem::take(&mut frames.pixels);
            canvas_pixels(&source, frames.size, place, size, out);
            frames.pixels = source;
        }
        _ => {
            let pixels = frames.read()?;
            out.clear();
            out.extend_from_slice(pixels);
        }
    }
    Ok(())
}

pub(super) unsafe fn export_reencode(
    edit: &Edit,
    probes: &HashMap<PathBuf, Probe>,
    out: &std::path::Path,
    opts: &ExportOpts,
    prog: &Progress,
    gpu: Option<&IMFDXGIDeviceManager>,
) -> Result<()> {
    let info = edit.first_video().map(|c| &probes[&c.path]).ok_or_else(|| anyhow!("no hay video para exportar"))?;
    let source_rate = if info.fps() > 0.0 { info.frame_rate } else { (60, 1) };
    let target = opts.target.unwrap_or(super::writer::Target { height: 0, fps: 0, bitrate: opts.bitrate, constant: false });
    let (width, height) = canvas_size((info.width, info.height), edit.ratio, target.height);

    let fps = if target.fps == 0 || (target.fps as f64) >= source_rate.0 as f64 / source_rate.1 as f64 - 0.5 {
        source_rate
    } else {
        (target.fps, 1)
    };
    let size = (width, height);

    let writer = sink(out, true, gpu)?;

    let described = MFCreateMediaType()?;
    described.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    described.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
    described.SetUINT32(&MF_MT_AVG_BITRATE, target.bitrate)?;
    described.SetUINT64(&MF_MT_FRAME_SIZE, super::io::pack(width, height))?;
    described.SetUINT64(&MF_MT_FRAME_RATE, super::io::pack(fps.0, fps.1.max(1)))?;
    described.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, super::io::pack(1, 1))?;
    described.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    described.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
    let video_out = writer.AddStream(&described)?;

    let incoming = MFCreateMediaType()?;
    incoming.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    incoming.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
    incoming.SetUINT64(&MF_MT_FRAME_SIZE, super::io::pack(width, height))?;
    incoming.SetUINT64(&MF_MT_FRAME_RATE, super::io::pack(fps.0, fps.1.max(1)))?;
    incoming.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, super::io::pack(1, 1))?;
    incoming.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;

    let mut created = None;
    MFCreateAttributes(&mut created, 2)?;
    let settings = created.ok_or_else(|| anyhow!("Media Foundation no dio atributos"))?;
    let mode = if target.constant { eAVEncCommonRateControlMode_CBR } else { eAVEncCommonRateControlMode_UnconstrainedVBR };
    settings.SetUINT32(&CODECAPI_AVEncCommonRateControlMode, mode.0 as u32)?;
    settings.SetUINT32(&CODECAPI_AVEncCommonMeanBitRate, target.bitrate)?;
    if writer.SetInputMediaType(video_out, &incoming, &settings).is_err() {
        writer.SetInputMediaType(video_out, &incoming, None)?;
    }

    let mut mixer = Mixer::new(edit);
    let audio_out = if mixer.is_some() { Some(pcm_stream(&writer)?) } else { None };
    writer.BeginWriting()?;

    let frame_len = 10_000_000 * fps.1.max(1) as i64 / fps.0.max(1) as i64;
    let total = edit.len();

    let fits: Vec<Vec<Fit>> = edit
        .video
        .iter()
        .map(|track| {
            track
                .iter()
                .map(|clip| {
                    let probe = &probes[&clip.path];
                    let own = (probe.width.max(2) & !1, probe.height.max(2) & !1);
                    let direct = clip.frame.is_plain() && same_shape(own, size);
                    let placed = clip.frame.place((own.0 as f32, own.1 as f32), (width as f32, height as f32));
                    Fit { direct, placed, size: if direct { size } else { own } }
                })
                .collect()
        })
        .collect();
    let mut blenders: HashMap<(u32, u32), Vp> = HashMap::new();
    let mut placers: HashMap<(u32, u32), Vp> = HashMap::new();

    let mut open: Vec<Vec<Option<Frames>>> = edit.video.iter().map(|track| track.iter().map(|_| None).collect()).collect();

    let blank_canvas = black_pixels(width, height);
    let mut canvas: Vec<u8> = Vec::new();
    let mut composed: Vec<u8> = Vec::new();
    let mut held: Vec<u8> = Vec::new();

    let mut t = 0i64;
    while t < total {
        prog.check()?;

        for (track, frames) in edit.video.iter().zip(&mut open) {
            for (clip, reader) in track.iter().zip(frames.iter_mut()) {
                if clip.end() <= t {
                    *reader = None;
                }
            }
        }

        let shown: Vec<(usize, usize, f32)> = layers(&edit.video, t).into_iter().filter(|&(ti, i, _)| fits[ti][i].shows()).collect();
        for &(ti, i, _) in &shown {
            let clip = &edit.video[ti][i];
            let src = clip.src_at(t);
            if open[ti][i].is_none() {
                open[ti][i] = Some(Frames::open(clip, src, fits[ti][i].size, gpu)?);
            }
            if let Some(reader) = &mut open[ti][i] {
                reader.advance_to(src, frame_len / 2)?;
            }
        }
        let ready: Vec<(usize, usize, f32)> = shown.iter().copied().filter(|&(ti, i, _)| open[ti][i].as_ref().is_some_and(|f| f.current.is_some())).collect();

        let sample: Option<IMFSample> = match ready[..] {

            [] if !shown.is_empty() => None,

            [(ti, i, alpha)] if alpha >= 1.0 => {
                let reader = open[ti][i].as_mut().expect("se abrió más arriba");
                let stamp = reader.current.as_ref().map_or(0, |(time, _)| *time);

                let repeated = reader.written.is_some_and(|(time, at)| time == stamp && t - at < REPEAT_EVERY);
                if repeated && t + frame_len < total {
                    None
                } else {
                    reader.written = Some((stamp, t));
                    Some(match gpu {
                        Some(manager) => canvas_sample(reader, &fits[ti][i], &edit.video[ti][i].frame, manager, &mut placers, size)?,
                        None => {
                            canvas_pixels_of(reader, &fits[ti][i], size, &mut canvas)?;
                            memory_sample(&canvas)?
                        }
                    })
                }
            }

            _ => Some(match gpu {
                Some(manager) => {
                    let mut under: Option<IMFSample> = None;
                    for &(ti, i, alpha) in &ready {
                        let reader = open[ti][i].as_ref().expect("se abrió más arriba");
                        let top = canvas_sample(reader, &fits[ti][i], &edit.video[ti][i].frame, manager, &mut placers, size)?;
                        let blender = processor(&mut blenders, manager, size, size, 2)?;
                        under = Some(match under {
                            None if alpha >= 1.0 => top,
                            None => blender.blend(&blender.black()?, &top, alpha)?,
                            Some(below) => blender.blend(&below, &top, alpha)?,
                        });
                    }
                    under.unwrap_or(processor(&mut blenders, manager, size, size, 2)?.black()?)
                }
                None => {
                    composed.clear();
                    composed.extend_from_slice(&blank_canvas);
                    for &(ti, i, alpha) in &ready {
                        let reader = open[ti][i].as_mut().expect("se abrió más arriba");
                        canvas_pixels_of(reader, &fits[ti][i], size, &mut held)?;
                        blend_pixels(&mut composed, &held, alpha);
                    }
                    memory_sample(&composed)?
                }
            }),
        };

        if let Some(sample) = sample {
            sample.SetSampleTime(t)?;
            sample.SetSampleDuration(frame_len)?;
            writer.WriteSample(video_out, &sample)?;
        }
        if let (Some(mix), Some(stream)) = (&mut mixer, audio_out) {
            mix.write(&writer, stream, t, (t + frame_len).min(total), t)?;
        }
        prog.set(t as f32 / total as f32);
        t += frame_len;
    }
    writer.Finalize()?;
    Ok(())
}
