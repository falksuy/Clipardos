use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use eframe::egui;

use super::media::layers;
use super::player::Player;
use super::EditorApp;

pub(super) const UNKNOWN_FRAME: i64 = 166_667;

const PREROLL: i64 = 3_000_000;

const SPARE_MAX: usize = 4;

pub(super) struct Voice {
    piece: u64,
    pub(super) path: PathBuf,

    video: bool,
    player: Player,

    live: bool,
}

pub(super) struct Layer {
    pub(super) tex: egui::TextureHandle,
    pub(super) alpha: f32,

    src: (u64, u64),

    pub(super) stale: bool,
}

impl Layer {
    pub(super) fn piece(&self) -> u64 {
        self.src.0
    }
}

struct Needed {
    id: u64,
    path: PathBuf,
    video: bool,

    under_cursor: bool,

    src: i64,
    gain: f32,
    speed: f64,
}

#[derive(Default)]
struct Pool {
    busy: Vec<Voice>,
    spare: Vec<Voice>,
}

impl Pool {

    fn release(&mut self, needed: &[Needed]) {
        let mut i = 0;
        while i < self.busy.len() {
            if needed.iter().any(|n| n.id == self.busy[i].piece) {
                i += 1;
                continue;
            }
            let voice = self.busy.remove(i);
            voice.player.pause();
            self.spare.push(voice);
        }
        if self.spare.len() > SPARE_MAX {
            self.spare.drain(..self.spare.len() - SPARE_MAX);
        }
    }

    fn voice_for(&mut self, need: &Needed, ctx: &egui::Context, probe: impl Fn(&Path) -> Option<super::media::Probe>) -> Option<(usize, bool)> {
        if let Some(at) = self.busy.iter().position(|v| v.piece == need.id) {
            return Some((at, false));
        }
        let spare = self.spare.iter().position(|v| v.path == need.path && v.video == need.video);
        let mut voice = match spare {
            Some(at) => self.spare.remove(at),
            None => {

                let probe = probe(&need.path)?;
                Voice {
                    piece: 0,
                    path: need.path.clone(),
                    video: need.video,
                    player: Player::open(need.path.clone(), &probe, ctx.clone(), need.video),
                    live: false,
                }
            }
        };
        voice.piece = need.id;
        self.busy.push(voice);
        Some((self.busy.len() - 1, true))
    }

}

impl EditorApp {

    pub(super) fn frame_len(&self, path: &Path) -> i64 {
        let fps = self.loader.probe(path).map_or(0.0, |p| p.fps());
        if fps >= 1.0 {
            (1e7 / fps).ceil() as i64
        } else {
            UNKNOWN_FRAME
        }
    }

    pub(super) fn frame_at_cursor(&self) -> i64 {
        self.piece_at(self.pos())
            .map_or(UNKNOWN_FRAME, |(track, index)| self.frame_len(&self.tracks[track].clips[index].path))
    }

    pub(super) fn pos(&self) -> i64 {

        if let Some(t) = self.scrub_t {
            return t;
        }
        self.clock.pos().clamp(0, self.total())
    }

    pub(super) fn seek(&mut self, t: i64) {
        let t = t.clamp(0, self.total());
        self.clock.set(t, self.playing);
        self.sync(true, false);
    }

    pub(super) fn scrub_seek(&mut self, t: i64) {
        let t = t.clamp(0, self.total());
        self.clock.set(t, self.playing);
        self.sync(true, true);
    }

    fn play(&mut self) {
        if self.is_empty() {
            return;
        }

        let last = self.piece_at(self.total() - 1).map_or(UNKNOWN_FRAME, |(track, index)| self.frame_len(&self.tracks[track].clips[index].path));
        let from = if self.pos() >= self.total() - last { 0 } else { self.pos() };
        self.playing = true;
        self.clock.set(from, true);
        self.sync(true, false);
    }

    pub(super) fn pause(&mut self) {
        let at = self.pos();
        self.playing = false;
        self.clock.set(at, false);
        for voice in &self.voices {
            voice.player.pause();
        }
    }

    pub(super) fn toggle_play(&mut self) {
        if self.playing {
            self.pause();
        } else {
            self.play();
        }
    }

    pub(super) fn tick(&mut self) {
        if self.playing && self.pos() >= self.total() {
            self.pause();
        }
        self.sync(false, false);
    }

    fn sync(&mut self, jumped: bool, quiet: bool) {
        let t = self.pos();
        let playing = self.playing;
        let edit = self.edit();

        let mut needed = Vec::new();
        for (list, video) in edit.video.iter().map(|list| (list, true)).chain(edit.audio.iter().map(|list| (list, false))) {
            for clip in list {
                let under_cursor = clip.covers(t);

                let soon = playing && clip.start > t && clip.start - t < PREROLL;
                if !under_cursor && !soon {
                    continue;
                }
                if !video && (clip.gain <= 0.0 || !self.has_audio(&clip.path)) {
                    continue;
                }
                needed.push(Needed {
                    id: clip.id,
                    path: clip.path.clone(),
                    video,
                    under_cursor,
                    src: if under_cursor { clip.src_at(t) } else { clip.src_in },
                    gain: if !video && under_cursor { clip.gain_at(t) } else { 0.0 },
                    speed: clip.speed,
                });
            }
        }

        let mut pool = Pool { busy: std::mem::take(&mut self.voices), spare: std::mem::take(&mut self.idle) };
        pool.release(&needed);
        let loader = &self.loader;
        let ctx = self.ctx.clone();
        for need in &needed {
            let Some((at, fresh)) = pool.voice_for(need, &ctx, |path| loader.probe(path)) else { continue };
            let voice = &mut pool.busy[at];
            voice.player.set_speed(need.speed);

            if fresh || jumped || (voice.live && !need.under_cursor) {
                if quiet {
                    voice.player.seek_video(need.src);
                } else {
                    voice.player.seek(need.src);
                }
                if need.under_cursor && playing {
                    if !quiet {
                        voice.player.play();
                    }
                } else {
                    voice.player.pause();
                }
                voice.live = need.under_cursor;
            } else if need.under_cursor && !voice.live {

                if playing {
                    voice.player.play();
                }
                voice.live = true;
            }
            voice.player.set_gain(need.gain);
        }
        self.voices = pool.busy;
        self.idle = pool.spare;

        let shown: Vec<(u64, f32)> = layers(&edit.video, t).into_iter().map(|(track, index, alpha)| (edit.video[track][index].id, alpha)).collect();

        if !shown.is_empty() || t < self.total() {
            self.shown = shown;
        }
    }

    pub(super) fn update_texture(&mut self) {
        if self.is_empty() {
            self.layers.clear();
            return;
        }
        self.layers.truncate(self.shown.len());
        for (index, &(piece, alpha)) in self.shown.iter().enumerate() {
            let next = self.layers.len();
            let Some(voice) = self.voices.iter().find(|v| v.piece == piece) else { continue };
            let src = (piece, voice.player.shared.gen.load(Ordering::Relaxed));
            if let Some(layer) = self.layers.get_mut(index) {
                layer.alpha = alpha;
                if layer.src == src && !layer.stale {
                    continue;
                }
            }
            let Some(image) = crate::editor::library::lock(&voice.player.shared.frame).clone() else { continue };

            let stale = self.layers.get(index).is_some_and(|layer| layer.stale);
            match self.layers.get_mut(index) {
                Some(layer) if stale => {
                    layer.tex = self.ctx.load_texture(format!("vista{index}:{src:?}"), image, egui::TextureOptions::LINEAR);
                    layer.alpha = alpha;
                    layer.src = src;
                    layer.stale = false;
                }
                Some(layer) => {
                    layer.tex.set(image, egui::TextureOptions::LINEAR);
                    layer.src = src;
                }

                None if index == next => {
                    let tex = self.ctx.load_texture(format!("vista{index}"), image, egui::TextureOptions::LINEAR);
                    self.layers.push(Layer { tex, alpha, src, stale: false });
                }
                None => {}
            }
        }
    }

    pub(super) fn fit_preview(&mut self, px: u32) {
        for &(piece, _) in &self.shown {
            if let Some(voice) = self.voices.iter().find(|voice| voice.piece == piece) {
                voice.player.fit_preview(px);
            }
        }
    }

    pub(super) fn preview_error(&self) -> Option<String> {
        let &(piece, _) = self.shown.last()?;
        let voice = self.voices.iter().find(|v| v.piece == piece)?;
        crate::editor::library::lock(&voice.player.shared.error).clone()
    }

    pub(super) fn release_files(&mut self, paths: &[PathBuf]) {
        self.voices.retain(|v| !paths.contains(&v.path));
        self.idle.retain(|v| !paths.contains(&v.path));
    }

    pub(super) fn step(&mut self, dt: i64) {
        if self.playing {
            self.pause();
        }
        let t = self.pos() + dt;
        self.seek(t);
    }
}
