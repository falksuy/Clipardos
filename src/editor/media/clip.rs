use std::path::PathBuf;

use super::frame::{ramp, src_at, Curve, Frame, Ratio};

#[derive(Clone, Debug)]
pub struct Clip {

    pub id: u64,
    pub path: PathBuf,

    pub start: i64,
    pub len: i64,

    pub src_in: i64,

    pub speed: f64,

    pub fade: (i64, i64),

    pub xfade: (i64, i64),

    pub gain: f32,

    pub curves: (Curve, Curve),

    pub frame: Frame,
}

impl Clip {
    pub fn end(&self) -> i64 {
        self.start + self.len
    }

    pub fn covers(&self, t: i64) -> bool {
        self.start <= t && t < self.end()
    }

    pub fn src_at(&self, t: i64) -> i64 {
        src_at(self.start, self.src_in, self.speed, t)
    }

    pub fn src_out(&self) -> i64 {
        self.src_at(self.end())
    }

    pub fn alpha(&self, t: i64) -> f32 {
        let (arrive, leave) = self.curves;
        arrive.shape(ramp(t - self.start, self.fade.0.max(self.xfade.0))) * leave.shape(ramp(self.end() - t, self.fade.1))
    }

    pub fn gain_at(&self, t: i64) -> f32 {
        let (arrive, leave) = self.curves;
        let into = ramp(t - self.start, self.fade.0.max(self.xfade.0));
        let out = ramp(self.end() - t, self.fade.1.max(self.xfade.1));
        self.gain * arrive.shape(into) * leave.shape(out)
    }

    pub fn name(&self) -> String {
        self.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    }
}

#[derive(Clone, Default)]
pub struct Edit {

    pub video: Vec<Vec<Clip>>,

    pub audio: Vec<Vec<Clip>>,

    pub ratio: Option<Ratio>,
}

impl Edit {

    pub fn len(&self) -> i64 {
        self.video.iter().chain(&self.audio).flatten().map(Clip::end).max().unwrap_or(0)
    }

    pub fn first_video(&self) -> Option<&Clip> {
        self.video.iter().flatten().min_by_key(|c| c.start)
    }

    pub fn copy_parts(&self, first: (u32, u32)) -> Option<&[Clip]> {
        let wrong_canvas = self.ratio.is_some_and(|r| !super::frame::same_shape(first, r));
        let mut tracks = self.video.iter().filter(|t| !t.is_empty());
        let parts = tracks.next()?;
        if wrong_canvas || tracks.next().is_some() {
            return None;
        }

        let mut expected = 0;
        for part in parts {
            let glued = (part.start - expected).abs() <= 2_000;
            let untouched = part.fade == (0, 0) && part.xfade == (0, 0) && part.speed == 1.0 && part.frame.is_plain();
            if !glued || !untouched {
                return None;
            }
            expected = part.end();
        }
        (self.len() <= expected + 2_000).then_some(parts.as_slice())
    }

    pub fn plain_audio(&self, parts: &[Clip]) -> bool {
        let matches = |sound: &Clip, picture: &Clip| {
            let same_span = (sound.start, sound.src_in, sound.len) == (picture.start, picture.src_in, picture.len);
            let untouched = sound.fade == (0, 0) && sound.xfade == (0, 0) && sound.speed == 1.0 && (sound.gain - 1.0).abs() < 0.001;
            sound.path == picture.path && same_span && untouched
        };
        let mut tracks = self.audio.iter().filter(|t| !t.is_empty());
        let plain = tracks.next().is_some_and(|sound| sound.len() == parts.len() && sound.iter().zip(parts).all(|(a, b)| matches(a, b)));
        plain && tracks.next().is_none()
    }
}

pub fn overlaps(spans: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut cross = vec![(0, 0); spans.len()];
    for i in 1..spans.len() {
        let ((_, previous_end), (start, end)) = (spans[i - 1], spans[i]);
        let shared = (previous_end.min(end) - start).max(0);
        cross[i].0 = shared;
        cross[i - 1].1 = shared;
    }
    cross
}

pub fn layers(video: &[Vec<Clip>], t: i64) -> Vec<(usize, usize, f32)> {
    let mut seen = Vec::new();
    for (ti, track) in video.iter().enumerate().rev() {
        for (i, clip) in track.iter().enumerate().rev() {
            if !clip.covers(t) {
                continue;
            }
            let alpha = clip.alpha(t);
            if alpha > 0.0 {
                seen.push((ti, i, alpha));
            }

            if alpha >= 1.0 {
                seen.reverse();
                return seen;
            }
        }
    }
    seen.reverse();
    seen
}
