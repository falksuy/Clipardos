use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

use anyhow::{anyhow, bail, Result};
use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::*;

use super::clip::Edit;
use super::copy::export_copy;
use super::io::{gpu_manager, open_reader};
use super::probe::{keyframes, probe, Probe};
use super::render::export_reencode;
use crate::mf::{aac_type, pcm_type};

pub struct Progress {
    fraction: AtomicU32,
    pub cancel: AtomicBool,
    pub result: Mutex<Option<Result<String, String>>>,
}

impl Progress {
    pub fn new() -> Self {
        Self { fraction: AtomicU32::new(0), cancel: AtomicBool::new(false), result: Mutex::new(None) }
    }

    pub fn get(&self) -> f32 {
        f32::from_bits(self.fraction.load(Ordering::Relaxed))
    }

    pub(crate) fn set(&self, value: f32) {
        self.fraction.store(value.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub(crate) fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            bail!("cancelado");
        }
        Ok(())
    }
}

pub struct ExportOpts {

    pub bitrate: u32,

    pub target: Option<Target>,
}

#[derive(Clone, Copy, Debug)]
pub struct Target {

    pub height: u32,

    pub fps: u32,

    pub bitrate: u32,

    pub constant: bool,
}

pub fn on_keyframe(keys: &[i64], t: i64) -> bool {
    keys.iter().any(|&key| (key - t).abs() <= 2_000)
}

pub fn export(edit: &Edit, out: &Path, opts: &ExportOpts, prog: &Progress) -> Result<String> {
    let first = edit.first_video().ok_or_else(|| anyhow!("no hay video para exportar"))?;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }

    let staging = out.with_extension(format!("{}.mp4", super::super::library::TMP_TAG));
    let _ = std::fs::remove_file(&staging);

    let done = (|| unsafe {
        let mut probes: HashMap<std::path::PathBuf, Probe> = HashMap::new();
        for clip in edit.video.iter().chain(&edit.audio).flatten() {
            if !probes.contains_key(&clip.path) {
                probes.insert(clip.path.clone(), probe(&clip.path)?);
            }
        }

        let edit = Edit {
            video: edit.video.clone(),
            audio: edit.audio.iter().map(|track| track.iter().filter(|c| probes[&c.path].audio.is_some()).cloned().collect()).collect(),
            ratio: edit.ratio,
        };
        let info = &probes[&first.path];
        let size = (info.width, info.height);

        let mut keys: HashMap<&std::path::Path, Vec<i64>> = HashMap::new();
        let copy = edit.copy_parts(size).filter(|parts| {
            opts.target.is_none()
                && parts.iter().all(|c| probes[&c.path].same_format(info))
                && parts.iter().all(|c| on_keyframe(keys.entry(&c.path).or_insert_with(|| keyframes(&c.path).unwrap_or_default()), c.src_in))
        });
        if let Some(parts) = copy {
            let plain = edit.plain_audio(parts);
            export_copy(&edit, parts, info, &staging, prog, plain)?;
            return Ok(if plain { "sin recodificar: instantáneo y sin pérdida" } else { "video sin recodificar, audio ajustado" }.to_string());
        }

        let why = if opts.target.is_none() && edit.copy_parts(size).is_some() { "renderizado con la GPU para cortar exacto" } else { "renderizado con la GPU" };

        match gpu_manager() {
            Ok(manager) => export_reencode(&edit, &probes, &staging, opts, prog, Some(&manager)).or_else(|e| {
                prog.check()?;
                crate::log::log(&format!("exportar: por GPU no se pudo ({e:?}), se arma por CPU"));
                let _ = std::fs::remove_file(&staging);
                export_reencode(&edit, &probes, &staging, opts, prog, None)
            })?,
            Err(_) => export_reencode(&edit, &probes, &staging, opts, prog, None)?,
        }
        Ok(why.to_string())
    })();

    match done {
        Ok(how) => {
            let _ = std::fs::remove_file(out);
            std::fs::rename(&staging, out)?;
            prog.set(1.0);
            Ok(how)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&staging);
            Err(e)
        }
    }
}

pub(crate) unsafe fn sink(out: &Path, hardware: bool, gpu: Option<&IMFDXGIDeviceManager>) -> Result<IMFSinkWriter> {
    let mut created = None;
    MFCreateAttributes(&mut created, 3)?;
    let attrs = created.ok_or_else(|| anyhow!("Media Foundation no dio atributos"))?;
    attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
    match gpu {
        Some(manager) => attrs.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, manager)?,

        None => attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?,
    }
    if hardware {
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
    }
    Ok(MFCreateSinkWriterFromURL(&HSTRING::from(out.as_os_str()), None, &attrs)?)
}

pub(crate) unsafe fn copy_type(source: &IMFMediaType) -> Result<IMFMediaType> {
    let copy = MFCreateMediaType()?;
    source.CopyAllItems(&copy)?;
    Ok(copy)
}

pub(crate) unsafe fn pcm_stream(sink: &IMFSinkWriter) -> Result<u32> {
    let stream = sink.AddStream(&aac_type()?)?;
    sink.SetInputMediaType(stream, &pcm_type()?, None)?;
    Ok(stream)
}

pub(crate) unsafe fn video_stream(source: &IMFSourceReader) -> u32 {
    for index in 0..8 {
        if let Ok(media_type) = source.GetNativeMediaType(index, 0) {
            if media_type.GetGUID(&MF_MT_MAJOR_TYPE).ok() == Some(MFMediaType_Video) {
                return index;
            }
        }
    }
    0
}

pub(crate) unsafe fn copy_reader(path: &Path) -> Result<IMFSourceReader> {
    open_reader(path, false, None, false)
}
