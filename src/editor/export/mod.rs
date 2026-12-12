mod dialog;
mod plan;

#[allow(unused_imports)]
pub(crate) use plan::ExportPlan;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::log::file_stamp;
use crate::mf::Mf;

use super::library;
use super::media::{self, Progress};
use super::EditorApp;

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(from = "String", into = "&'static str")]
pub(super) enum Quality {

    Recommended,
    High,
    Medium,
    Low,

    MaxSize,
}

impl Quality {

    pub(super) const ALL: [(Quality, &'static str); 5] = [
        (Quality::Recommended, "Recomendada"),
        (Quality::High, "Alta"),
        (Quality::Medium, "Media"),
        (Quality::Low, "Baja"),
        (Quality::MaxSize, "Por tamaño"),
    ];

    pub(super) fn id(self) -> &'static str {
        match self {
            Quality::Recommended => "recomendada",
            Quality::High => "alta",
            Quality::Medium => "media",
            Quality::Low => "baja",
            Quality::MaxSize => "tamano",
        }
    }

    fn parse(name: &str) -> Self {
        Self::ALL.iter().find(|(quality, _)| quality.id() == name).map_or(Quality::Recommended, |(quality, _)| *quality)
    }

    fn bits_per_pixel(self) -> f64 {
        match self {
            Quality::High => 0.18,
            Quality::Recommended | Quality::MaxSize => 0.13,
            Quality::Medium => 0.10,
            Quality::Low => 0.06,
        }
    }
}

impl From<String> for Quality {
    fn from(name: String) -> Self {
        Quality::parse(&name)
    }
}

impl From<Quality> for &'static str {
    fn from(quality: Quality) -> Self {
        quality.id()
    }
}

pub(super) struct ExportDialog {
    name: String,
    dir: PathBuf,
    height: u32,
    fps: u32,
    quality: Quality,
    size_mb: u32,

    replace: bool,
}

pub(super) struct ExportJob {
    pub(super) progress: Arc<Progress>,
    pub(super) out: PathBuf,

    pub(super) swap: Option<PathBuf>,

    pub(super) swapped: Arc<Mutex<Option<Result<(), String>>>>,
}

impl EditorApp {

    pub(super) fn export(&mut self) {
        if self.is_empty() || self.job.is_some() {
            return;
        }
        self.pause();
        self.export_dlg = Some(ExportDialog {
            name: format!("Clipardos_edit_{}", file_stamp()),
            dir: self.cfg.output_dir.clone(),
            height: self.prefs.export_height,
            fps: self.prefs.export_fps,
            quality: self.prefs.export_quality,
            size_mb: self.prefs.export_size_mb.max(1),
            replace: false,
        });
    }

    fn remember_export(&mut self, dialog: &ExportDialog) {
        self.prefs.export_height = dialog.height;
        self.prefs.export_fps = dialog.fps;
        self.prefs.export_quality = dialog.quality;
        self.prefs.export_size_mb = dialog.size_mb;
        self.prefs.save();
    }

    fn export_paths(&mut self, dialog: &ExportDialog) -> (PathBuf, Option<PathBuf>) {
        let Some(original) = dialog.replace.then(|| self.replace_target()).flatten() else {
            let clean: String = dialog.name.trim().chars().map(|c| if library::BAD_NAME.contains(c) { '_' } else { c }).collect();
            let mut path = dialog.dir.join(format!("{clean}.mp4"));

            let mut copy = 2;
            while path.exists() {
                path = dialog.dir.join(format!("{clean} ({copy}).mp4"));
                copy += 1;
            }
            return (path, None);
        };

        self.pause();
        self.voices.clear();
        self.idle.clear();
        let stem = original.file_stem().map_or_else(|| "clip".to_owned(), |n| n.to_string_lossy().into_owned());
        (original.with_file_name(format!(".{stem}.clipardos.mp4")), Some(original))
    }

    fn start_export(&mut self, dialog: &ExportDialog, plan: &ExportPlan) {
        let (out, swap) = self.export_paths(dialog);
        let edit = self.edit();

        let target = (!plan.original).then_some(media::Target { height: dialog.height, fps: dialog.fps, bitrate: plan.bitrate, constant: plan.constant });
        let opts = media::ExportOpts { bitrate: plan.bitrate, target };
        let progress = Arc::new(Progress::new());

        let swapped: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
        {
            let (progress, out, ctx, swap) = (progress.clone(), out.clone(), self.ctx.clone(), swap.clone());
            let swapped_in_thread = swapped.clone();
            std::thread::spawn(move || {
                let _mf = Mf::init();
                let done = media::export(&edit, &out, &opts, &progress);

                if done.is_ok() {
                    if let Some(original) = &swap {
                        *crate::editor::library::lock(&swapped_in_thread) = Some(replace_file(&out, original));
                    }
                }
                if let Err(error) = &done {
                    crate::log::log(&format!("exportar: {error:?}"));
                }
                *crate::editor::library::lock(&progress.result) = Some(done.map_err(|e| e.to_string()));
                ctx.request_repaint();
            });
        }
        self.message = None;
        self.job = Some(ExportJob { progress, out, swap, swapped });
    }

    pub(super) fn poll_export(&mut self) {
        let Some(job) = &self.job else { return };
        let done = crate::editor::library::lock(&job.progress.result).take();
        match done {
            None => self.ctx.request_repaint_after(Duration::from_millis(100)),
            Some(Ok(mode)) => {
                let (out, swap, swapped) = (job.out.clone(), job.swap.clone(), job.swapped.clone());

                let message = self.finish(out, swap.clone(), mode, crate::editor::library::lock(&swapped).take());
                let replaced = message.0;
                self.message = Some(message);
                if let Some(original) = swap.filter(|_| replaced) {
                    self.after_replace(&original);
                }
                self.dirty = false;
                self.job = None;
                self.scan();
            }
            Some(Err(error)) => {
                let canceled = job.progress.cancel.load(Ordering::Relaxed);
                let text = if canceled { "Exportación cancelada.".to_owned() } else { format!("No se pudo exportar: {error}") };
                self.message = Some((false, text, None));
                self.job = None;
            }
        }
    }

    fn finish(&self, out: PathBuf, swap: Option<PathBuf>, mode: String, swapped: Option<Result<(), String>>) -> (bool, String, Option<PathBuf>) {
        let name = |path: &Path| path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        match swap {
            None => (true, format!("Listo: {} ({mode})", name(&out)), Some(out)),
            Some(original) => match swapped.unwrap_or_else(|| Err("no se llegó a cambiar el archivo".to_owned())) {
                Ok(()) => (true, format!("Reemplazado: {} ({mode})", name(&original)), Some(original)),
                Err(error) => (false, format!("Se exportó pero no se pudo reemplazar {}: {error}. Quedó en {}", name(&original), out.display()), Some(out)),
            },
        }
    }

    fn after_replace(&mut self, path: &Path) {
        self.loader.forget(path);
        let Some(info) = self.loader.probe(path) else { return };
        let len = info.duration.max(200_000);
        if !self.tracks.iter().any(|track| track.clips.iter().any(|piece| piece.path == path)) {
            return;
        }
        self.pause();

        self.idle.retain(|voice| voice.path != path);
        self.push_undo();
        for track in &mut self.tracks {
            for piece in track.clips.iter_mut().filter(|piece| piece.path == path) {
                piece.len = len;
                piece.src_in = 0;
                piece.speed = 1.0;
                piece.gain = 1.0;
                piece.fade_in = 0;
                piece.fade_out = 0;
                piece.curves = (media::Curve::Linear, media::Curve::Linear);
                piece.frame = media::Frame::default();
            }
        }
        self.after_edit(self.pos());
    }
}

fn replace_file(new: &Path, original: &Path) -> Result<(), String> {
    let stem = original.file_stem().map_or_else(|| "clip".to_owned(), |n| n.to_string_lossy().into_owned());

    let mut aside = original.with_file_name(format!("{stem}.bak.mp4"));
    let mut number = 2;
    while aside.exists() {
        aside = original.with_file_name(format!("{stem}.bak ({number}).mp4"));
        number += 1;
    }

    let moved = (0..20).any(|_| {
        if std::fs::rename(original, &aside).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(60));
        false
    });
    if !moved {
        return Err("el clip está abierto en otro programa".into());
    }
    if std::fs::rename(new, original).is_err() {
        let _ = std::fs::rename(&aside, original);
        return Err("no se pudo escribir el archivo nuevo".into());
    }
    let _ = std::fs::remove_file(&aside);
    Ok(())
}
