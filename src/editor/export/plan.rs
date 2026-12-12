use super::super::media;
use super::super::EditorApp;
use super::super::media::Edit;
use super::ExportDialog;
use super::Quality;

const AUDIO_BITS: f64 = 192_000.0;

const LOWEST: f64 = 1_500_000.0;
const HIGHEST: f64 = 80_000_000.0;

pub(crate) struct ExportPlan {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) fps: f64,
    pub(super) bitrate: u32,

    pub(super) constant: bool,

    pub(super) copy: Option<bool>,
    pub(super) bytes: f64,
    pub(super) seconds: f64,

    pub(super) original: bool,

    pub(super) low_quality: bool,
}

impl EditorApp {

    pub(super) fn export_plan(&self, edit: &Edit, source: &media::Probe, dialog: &ExportDialog) -> Option<ExportPlan> {
        let seconds = (edit.len() as f64 / 1e7).max(0.1);
        let source_fps = source.fps().max(1.0);
        let (width, height) = media::canvas_size((source.width, source.height), edit.ratio, dialog.height);
        let fps = match dialog.fps {
            0 => source_fps,
            chosen if chosen as f64 >= source_fps - 0.5 => source_fps,
            chosen => chosen as f64,
        };

        let original = dialog.height == 0 && dialog.fps == 0 && dialog.quality == Quality::Recommended;
        let (copy, copy_bytes) = self.copy_verdict(edit, source, original);
        let (bitrate, constant) = bitrate(dialog, width, height, fps, seconds);
        let render_bytes = (bitrate as f64 + AUDIO_BITS) * seconds / 8.0;
        let low_quality = (bitrate as f64) / (width as f64 * height as f64 * fps) < 0.045;
        Some(ExportPlan {
            width,
            height,
            fps,
            bitrate,
            constant,
            copy,
            bytes: if copy == Some(true) { copy_bytes } else { render_bytes },
            seconds,
            original,
            low_quality,
        })
    }

    fn copy_verdict(&self, edit: &Edit, source: &media::Probe, original: bool) -> (Option<bool>, f64) {
        let info = crate::editor::library::lock(&self.loader.info);
        let Some(parts) = edit.copy_parts((source.width, source.height)) else { return (Some(false), 0.0) };
        let mut verdict = Some(original);
        let mut bytes = 0.0;
        for part in parts.iter() {
            let known = info.get(&part.path);
            let probe = known.and_then(|i| i.probe.as_ref());
            if !probe.is_some_and(|q| q.same_format(source)) {
                verdict = Some(false);
            }
            match known.and_then(|i| i.keyframes.as_ref()) {

                Some(keys) if !media::on_keyframe(keys, part.src_in) => verdict = Some(false),
                Some(_) => {}

                None if verdict == Some(true) => verdict = None,
                None => {}
            }

            let size = std::fs::metadata(&part.path).map_or(0, |m| m.len()) as f64;
            let total = probe.map_or(1.0, |q| q.duration.max(1) as f64);
            bytes += size * part.len as f64 / total;
        }
        (verdict, bytes)
    }
}

fn bitrate(dialog: &ExportDialog, width: u32, height: u32, fps: f64, seconds: f64) -> (u32, bool) {
    if dialog.quality == Quality::MaxSize {

        let total = dialog.size_mb as f64 * 1_000_000.0 * 8.0 * 0.94 / seconds;
        return ((total - AUDIO_BITS).clamp(300_000.0, HIGHEST) as u32, true);
    }
    let wanted = width as f64 * height as f64 * fps * dialog.quality.bits_per_pixel();
    (wanted.clamp(LOWEST, HIGHEST) as u32, false)
}
