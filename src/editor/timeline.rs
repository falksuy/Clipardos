use std::path::{Path, PathBuf};

use super::library;
use super::media::{self, Clip, Curve, Edit, Frame, Ratio};
use super::playback::UNKNOWN_FRAME;
use super::EditorApp;

const SHORTEST: i64 = 2_000_000;

const STILL_LEN: i64 = 30_000_000;

const STEPS: usize = 100;

pub(super) const MAX_TRACKS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TrackKind {
    Video,
    Audio,
}

impl TrackKind {
    fn label(self) -> &'static str {
        match self {
            TrackKind::Video => "Video",
            TrackKind::Audio => "Audio",
        }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Piece {
    pub(super) id: u64,
    pub(super) path: PathBuf,

    pub(super) start: i64,
    pub(super) len: i64,

    pub(super) src_in: i64,

    pub(super) speed: f64,
    pub(super) gain: f32,
    pub(super) muted: bool,

    pub(super) link: u64,

    pub(super) fade_in: i64,
    pub(super) fade_out: i64,

    pub(super) curves: (Curve, Curve),

    pub(super) frame: Frame,
}

impl Piece {
    pub(super) fn end(&self) -> i64 {
        self.start + self.len
    }

    pub(super) fn covers(&self, t: i64) -> bool {
        self.start <= t && t < self.end()
    }

    pub(super) fn src_at(&self, t: i64) -> i64 {
        media::src_at(self.start, self.src_in, self.speed, t)
    }

    pub(super) fn src_out(&self) -> i64 {
        self.src_at(self.end())
    }

    pub(super) fn still(&self) -> bool {
        self.speed == 0.0
    }

    fn covered_by(&self, src: i64) -> i64 {
        if self.still() {
            i64::MAX / 4
        } else {
            (src as f64 / self.speed).floor() as i64
        }
    }

    pub(super) fn eff_gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.gain
        }
    }

    fn clamp_fades(&mut self) {
        self.fade_in = self.fade_in.min(self.len);
        self.fade_out = self.fade_out.min(self.len - self.fade_in);
    }
}

fn stack(clips: &mut [Piece], joins: &[i64]) {
    let mut edge = 0;
    let mut previous = 0;
    for (n, piece) in clips.iter_mut().enumerate() {
        let shared = if n == 0 { 0 } else { joins.get(n).copied().unwrap_or(0).clamp(0, previous.min(piece.len) / 2) };
        piece.start = edge - shared;
        edge = piece.end();
        previous = piece.len;
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Track {
    pub(super) id: u64,
    pub(super) kind: TrackKind,

    pub(super) hidden: bool,

    pub(super) muted: bool,

    pub(super) clips: Vec<Piece>,
}

impl Track {
    pub(super) fn new(id: u64, kind: TrackKind) -> Self {
        Track { id, kind, hidden: false, muted: false, clips: Vec::new() }
    }

    pub(super) fn end(&self) -> i64 {
        self.clips.iter().map(Piece::end).max().unwrap_or(0)
    }

    pub(super) fn overlaps(&self) -> Vec<(i64, i64)> {
        let spans: Vec<(i64, i64)> = self.clips.iter().map(|p| (p.start, p.end())).collect();
        media::overlaps(&spans)
    }

    fn joins(&self) -> Vec<i64> {
        self.overlaps().into_iter().map(|(into, _)| into).collect()
    }

    pub(super) fn sounds(&self) -> bool {
        self.kind == TrackKind::Audio && !self.muted
    }

    fn sort(&mut self) {
        self.clips.sort_by_key(|p| p.start);
    }

    fn slot_for(&self, t: i64) -> usize {
        self.clips.iter().filter(|p| p.start < t).count()
    }

    fn rework(&mut self, change: impl FnOnce(&mut Vec<Piece>, &mut Vec<i64>)) {
        let mut joins = self.joins();
        change(&mut self.clips, &mut joins);
        stack(&mut self.clips, &joins);
    }

    fn take(&mut self, at: usize, magnet: bool) -> Piece {
        if !magnet {
            return self.clips.remove(at);
        }
        let mut taken = None;
        self.rework(|clips, joins| {
            taken = Some(clips.remove(at));
            joins.remove(at);

            if let Some(join) = joins.get_mut(at) {
                *join = 0;
            }
        });
        taken.expect("la pieza estaba en la pista")
    }

    fn insert(&mut self, piece: Piece, magnet: bool) {
        let at = self.slot_for(piece.start);
        if !magnet {
            for later in self.clips.iter_mut().skip(at) {
                later.start += piece.len;
            }
            self.clips.insert(at, piece);
            return;
        }
        self.rework(|clips, joins| {
            clips.insert(at, piece);
            joins.insert(at, 0);
            if let Some(join) = joins.get_mut(at + 1) {
                *join = 0;
            }
        });
    }

    fn put(&mut self, piece: Piece, magnet: bool) {
        if !magnet {
            self.clips.push(piece);
            self.sort();
            return;
        }
        let middle = piece.start + piece.len / 2;
        let at = self.clips.iter().filter(|p| p.start + p.len / 2 < middle).count();
        self.rework(|clips, joins| {
            clips.insert(at, piece);
            joins.insert(at, 0);
            if let Some(join) = joins.get_mut(at + 1) {
                *join = 0;
            }
        });
    }
}

#[derive(Clone)]
pub(super) struct Snapshot {
    tracks: Vec<Track>,
    markers: Vec<i64>,
    ratio: Option<Ratio>,
}

#[derive(Clone)]
pub(super) struct Faded {
    pub(super) at: (usize, usize),
    orig: Piece,
    ov: Vec<i64>,

    neighbor: Option<i64>,
    max: i64,
}

#[derive(Clone)]
pub(super) struct Trimmed {
    pub(super) at: (usize, usize),
    pub(super) orig: Piece,

    ov: Vec<i64>,

    max: i64,
}

impl EditorApp {

    pub(super) fn total(&self) -> i64 {
        self.tracks.iter().filter(|track| Self::exports(track)).map(Track::end).max().unwrap_or(0)
    }

    fn exports(track: &Track) -> bool {
        track.kind == TrackKind::Audio || !track.hidden
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tracks.iter().all(|t| t.clips.is_empty())
    }

    fn pieces(&self, kind: TrackKind) -> impl Iterator<Item = &Piece> {
        self.tracks.iter().filter(move |t| t.kind == kind).flat_map(|t| t.clips.iter())
    }

    pub(super) fn replace_target(&self) -> Option<PathBuf> {
        let pictures: Vec<&Piece> = self.pieces(TrackKind::Video).collect();
        let [only] = pictures.as_slice() else { return None };
        let mixed = self.pieces(TrackKind::Audio).any(|sound| sound.path != only.path);
        (!mixed).then(|| only.path.clone())
    }

    pub(super) fn find(&self, id: u64) -> Option<(usize, usize)> {
        self.tracks.iter().enumerate().find_map(|(ti, track)| track.clips.iter().position(|p| p.id == id).map(|i| (ti, i)))
    }

    pub(super) fn selection(&self) -> Option<(usize, usize)> {
        self.find(self.selected?)
    }

    pub(super) fn group(&self, id: u64) -> Vec<(usize, usize)> {
        let Some((ti, i)) = self.find(id) else { return Vec::new() };
        let link = self.tracks[ti].clips[i].link;
        let mut group = Vec::new();
        for (tj, track) in self.tracks.iter().enumerate() {
            for (j, piece) in track.clips.iter().enumerate() {
                if (link == 0 && (tj, j) == (ti, i)) || (link != 0 && piece.link == link) {
                    group.push((tj, j));
                }
            }
        }
        group
    }

    pub(super) fn is_selected(&self, piece: &Piece) -> bool {
        if self.selected == Some(piece.id) {
            return true;
        }
        let chosen_link = self.selected.and_then(|id| self.find(id)).map(|(ti, i)| self.tracks[ti].clips[i].link);
        piece.link != 0 && chosen_link == Some(piece.link)
    }

    pub(super) fn piece_at(&self, t: i64) -> Option<(usize, usize)> {
        for ti in self.display_order() {
            if let Some(i) = self.tracks[ti].clips.iter().rposition(|p| p.covers(t)) {
                return Some((ti, i));
            }
        }
        None
    }

    pub(super) fn display_order(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.tracks.len()).collect();
        order.sort_by_key(|&i| match self.tracks[i].kind {
            TrackKind::Audio => (true, i),
            TrackKind::Video => (false, usize::MAX - i),
        });
        order
    }

    pub(super) fn count(&self, kind: TrackKind) -> usize {
        self.tracks.iter().filter(|t| t.kind == kind).count()
    }

    pub(super) fn track_name(&self, ti: usize) -> String {
        let kind = self.tracks[ti].kind;
        let number = self.tracks[..=ti].iter().filter(|t| t.kind == kind).count();
        format!("{} {number}", kind.label())
    }

    pub(super) fn has_audio(&self, path: &Path) -> bool {
        self.loader.probe(path).is_some_and(|info| info.audio.is_some())
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn first_track(&mut self, kind: TrackKind) -> usize {
        if let Some(ti) = self.tracks.iter().position(|t| t.kind == kind) {
            return ti;
        }
        let id = self.new_id();
        self.tracks.push(Track::new(id, kind));
        self.tracks.len() - 1
    }

    pub(super) fn snapshot(&self) -> Snapshot {
        Snapshot { tracks: self.tracks.clone(), markers: self.markers.clone(), ratio: self.ratio }
    }

    pub(super) fn record(&mut self, before: Snapshot) {
        self.dirty = true;
        if self.undo.len() >= STEPS {
            self.undo.remove(0);
        }
        self.undo.push(before);
        self.redo.clear();
    }

    pub(super) fn record_undo(&mut self, before: Vec<Track>) {
        let now = self.snapshot();
        self.record(Snapshot { tracks: before, ..now });
    }

    pub(super) fn record_added(&mut self, before: Snapshot) {
        if before.tracks != self.tracks {
            self.record(before);
        }
    }

    pub(super) fn record_markers(&mut self, before: Vec<i64>) {
        if before == self.markers {
            return;
        }
        let now = self.snapshot();
        self.record(Snapshot { markers: before, ..now });
    }

    pub(super) fn push_undo(&mut self) {
        let now = self.snapshot();
        self.record(now);
    }

    fn swap(&mut self, state: Snapshot) -> Snapshot {
        let previous = self.snapshot();
        self.tracks = state.tracks;
        self.markers = state.markers;
        self.ratio = state.ratio;
        previous
    }

    pub(super) fn undo(&mut self) {
        let Some(step) = self.undo.pop() else { return };
        let playhead = self.pos();
        self.dirty = true;
        let reverted = self.swap(step);
        if self.redo.len() >= STEPS {
            self.redo.remove(0);
        }
        self.redo.push(reverted);
        self.after_edit(playhead);
    }

    pub(super) fn redo(&mut self) {
        let Some(step) = self.redo.pop() else { return };
        let playhead = self.pos();
        self.dirty = true;
        let undone = self.swap(step);
        if self.undo.len() >= STEPS {
            self.undo.remove(0);
        }
        self.undo.push(undone);
        self.after_edit(playhead);
    }

    pub(super) fn forget_files(&mut self, gone: &[PathBuf]) {

        for path in gone {
            self.loader.forget(path);
        }
        let magnet = self.prefs.magnet;
        for track in &mut self.tracks {
            for i in (0..track.clips.len()).rev() {
                if gone.contains(&track.clips[i].path) {
                    track.take(i, magnet);
                }
            }
        }
        let histories = self.undo.iter_mut().chain(self.redo.iter_mut());
        for saved in histories {
            for track in &mut saved.tracks {
                track.clips.retain(|p| !gone.contains(&p.path));
            }
        }
        let playhead = self.pos();
        self.after_edit(playhead);
    }

    pub(super) fn moved_file(&mut self, from: &Path, to: &Path) {
        let follow = |tracks: &mut Vec<Track>| {
            let pieces = tracks.iter_mut().flat_map(|t| t.clips.iter_mut());
            for piece in pieces.filter(|p| p.path == from) {
                piece.path = to.to_path_buf();
            }
        };
        follow(&mut self.tracks);
        for saved in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            follow(&mut saved.tracks);
        }

        self.loader.forget(from);
        let playhead = self.pos();
        self.after_edit(playhead);
    }

    pub(super) fn add_to_timeline(&mut self, path: &Path) -> bool {
        let Some(info) = self.loader.probe(path) else {
            self.say_unreadable(path);
            return false;
        };
        if info.duration <= SHORTEST {
            self.say_short(path);
            return false;
        }

        let video_track = self.first_track(TrackKind::Video);
        let at = self.tracks[video_track].end();
        let (picture, sound) = self.clip_pieces(path, &info, at);
        if let Some(sound) = sound {
            let audio_track = self.first_track(TrackKind::Audio);
            self.tracks[audio_track].put(sound, false);
        }
        self.selected = Some(picture.id);
        self.tracks[video_track].clips.push(picture);
        self.loader.want_strip(path);
        self.after_edit(at);
        self.message = None;
        true
    }

    pub(super) fn add_to_timeline_at(&mut self, path: &Path, track: usize, start: i64) -> bool {
        let Some(info) = self.loader.probe(path) else {
            self.say_unreadable(path);
            return false;
        };
        if info.duration <= SHORTEST {
            self.say_short(path);
            return false;
        }
        if track >= self.tracks.len() {
            return false;
        }
        let (picture, sound) = self.clip_pieces(path, &info, start);
        let (video_track, audio_track) = match self.tracks[track].kind {
            TrackKind::Video => (track, self.first_track(TrackKind::Audio)),
            TrackKind::Audio => (self.first_track(TrackKind::Video), track),
        };
        self.selected = Some(picture.id);
        if let Some(sound) = sound {
            self.tracks[audio_track].put(sound, false);
        }
        self.tracks[video_track].put(picture, false);
        self.loader.want_strip(path);
        self.after_edit(start);
        self.message = None;
        true
    }

    fn say_unreadable(&mut self, path: &Path) {
        self.message = Some((false, format!("No se pudo abrir: {}", library::pretty_name(path)), None));
    }

    fn say_short(&mut self, path: &Path) {
        self.message = Some((false, format!("{} dura tan poco que no se puede agregar.", library::pretty_name(path)), None));
    }

    fn clip_pieces(&mut self, path: &Path, info: &media::Probe, start: i64) -> (Piece, Option<Piece>) {
        let id = self.new_id();
        let mut picture = Piece {
            id,
            path: path.to_path_buf(),
            start,
            len: info.duration,
            src_in: 0,
            speed: 1.0,
            gain: 1.0,
            muted: false,
            link: 0,
            fade_in: 0,
            fade_out: 0,
            curves: (Curve::Linear, Curve::Linear),
            frame: Frame::default(),
        };
        let sound = info.audio.is_some().then(|| {

            let link = self.new_id();
            picture.link = link;
            Piece { id: self.new_id(), link, curves: (Curve::Even, Curve::Even), ..picture.clone() }
        });
        (picture, sound)
    }

    fn under_playhead(&self, needs_picture: bool) -> Option<(usize, usize)> {
        let t = self.pos();
        let usable = |&(ti, i): &(usize, usize)| self.tracks[ti].clips[i].covers(t) && (!needs_picture || self.tracks[ti].kind == TrackKind::Video);
        if let Some(found) = self.selected.and_then(|id| self.group(id).into_iter().find(usable)) {
            return Some(found);
        }
        let here = self.piece_at(t)?;
        usable(&here).then_some(here)
    }

    fn cut_here(&mut self, (ti, i): (usize, usize), t: i64) -> Option<u64> {
        let clicked = self.tracks[ti].clips[i].id;
        let crossing: Vec<(usize, usize)> = self.group(clicked).into_iter().filter(|&(tj, j)| self.tracks[tj].clips[j].covers(t)).collect();
        let roomy = |p: &Piece| t - p.start >= SHORTEST && p.end() - t >= SHORTEST;
        if crossing.iter().any(|&(tj, j)| !roomy(&self.tracks[tj].clips[j])) {
            return None;
        }
        let link = if crossing.len() > 1 { self.new_id() } else { 0 };
        let mut right_of_clicked = None;
        for (tj, j) in crossing {

            let tail = {
                let head = &self.tracks[tj].clips[j];
                let mut tail = head.clone();
                tail.id = self.new_id();
                tail.src_in = tail.src_at(t);
                tail.len = tail.end() - t;
                tail.start = t;
                tail.link = link;
                tail.fade_in = 0;
                tail
            };
            if self.tracks[tj].clips[j].id == clicked {
                right_of_clicked = Some(tail.id);
            }
            let track = &mut self.tracks[tj];
            let head = &mut track.clips[j];
            head.len = t - head.start;
            head.fade_out = 0;
            head.clamp_fades();
            let mut tail = tail;
            tail.clamp_fades();
            track.clips.insert(j + 1, tail);
            track.sort();
        }
        right_of_clicked
    }

    pub(super) fn split(&mut self) {
        let t = self.pos();
        let Some(here) = self.under_playhead(false) else { return };
        let before = self.snapshot();
        if let Some(right) = self.cut_here(here, t) {
            self.selected = Some(right);
            self.record(before);
            self.after_edit(t);
        }
    }

    pub(super) fn freeze(&mut self) {
        let t = self.pos();
        let Some((ti, i)) = self.under_playhead(true) else { return };
        let source = self.tracks[ti].clips[i].clone();
        if source.still() {
            return;
        }
        let before = self.snapshot();

        let at = if self.cut_here((ti, i), t).is_some() {
            t
        } else if t - source.start < source.end() - t {
            source.start
        } else {
            source.end()
        };
        let soundtrack = self.group(source.id).into_iter().find(|&(tj, _)| self.tracks[tj].kind == TrackKind::Audio).map(|(tj, _)| tj);
        let link = if soundtrack.is_some() { self.new_id() } else { 0 };
        let held = source.src_at(t.clamp(source.start, source.end() - 1));
        let still = Piece { id: self.new_id(), start: at, len: STILL_LEN, src_in: held, speed: 0.0, link, fade_in: 0, fade_out: 0, ..source };
        let mut additions = vec![(ti, still.clone())];
        if let Some(ta) = soundtrack {
            let silent = Piece { id: self.new_id(), muted: true, curves: (Curve::Even, Curve::Even), frame: Frame::default(), ..still.clone() };
            additions.push((ta, silent));
        }
        let magnet = self.prefs.magnet;
        for (tj, piece) in additions {
            self.tracks[tj].insert(piece, magnet);
        }
        self.selected = Some(still.id);
        self.record(before);
        self.after_edit(at);
    }

    pub(super) fn delete_selected(&mut self) {
        let Some((ti, i)) = self.selection() else { return };
        self.push_undo();
        let at = self.tracks[ti].clips[i].start;
        let magnet = self.prefs.magnet;

        for (tj, j) in self.group(self.tracks[ti].clips[i].id) {
            self.tracks[tj].take(j, magnet);
        }
        let track = &self.tracks[ti];
        self.selected = track.clips.get(i).or_else(|| track.clips.last()).map(|p| p.id);
        self.after_edit(at);
    }

    pub(super) fn duplicate_selected(&mut self) {
        let Some((ti, i)) = self.selection() else { return };
        self.push_undo();
        let magnet = self.prefs.magnet;
        let group = self.group(self.tracks[ti].clips[i].id);
        let len = self.tracks[ti].clips[i].len;
        let roomy_after = |&(tj, j): &(usize, usize)| {
            let from = self.tracks[tj].clips[j].end();
            self.tracks[tj].clips.iter().all(|c| c.end() <= from || c.start >= from + len)
        };
        let shift = if magnet || group.iter().all(roomy_after) {
            len
        } else {
            group.iter().map(|&(tj, j)| self.tracks[tj].end() - self.tracks[tj].clips[j].start).max().unwrap_or(len)
        };
        let link = if group.len() > 1 { self.new_id() } else { 0 };
        let clicked = self.tracks[ti].clips[i].id;
        let copies: Vec<(usize, Piece)> = group.iter().map(|&(tj, j)| (tj, self.tracks[tj].clips[j].clone())).collect();
        for (tj, mut copy) in copies {
            let was = copy.id;
            copy.id = self.new_id();
            copy.start += shift;
            copy.link = link;
            if was == clicked {
                self.selected = Some(copy.id);
            }
            self.tracks[tj].put(copy, magnet);
        }
        let at = self.selection().map_or(0, |(ti, i)| self.tracks[ti].clips[i].start);
        self.after_edit(at);
    }

    pub(super) fn copy_selected(&mut self) {
        let Some((ti, i)) = self.selection() else { return };
        let group = self.group(self.tracks[ti].clips[i].id);
        let Some(first) = group.iter().map(|&(tj, j)| self.tracks[tj].clips[j].start).min() else { return };
        self.clipboard = group
            .iter()
            .map(|&(tj, j)| {
                let mut piece = self.tracks[tj].clips[j].clone();
                piece.start -= first;
                (self.tracks[tj].kind, piece)
            })
            .collect();
    }

    pub(super) fn paste(&mut self) {
        if self.clipboard.is_empty() {
            return;
        }
        let at = self.pos();
        let chosen = self.selection().map(|(ti, _)| ti);
        let tracks = [TrackKind::Video, TrackKind::Audio].map(|kind| match chosen.filter(|&ti| self.tracks[ti].kind == kind) {
            Some(ti) => ti,
            None => self.first_track(kind),
        });
        let copied = self.clipboard.clone();
        let link = copied.iter().any(|(_, piece)| piece.link != 0).then(|| self.new_id());
        let before = self.snapshot();
        let magnet = self.prefs.magnet;
        let (mut first, mut picture) = (None, None);
        for (kind, mut piece) in copied {
            piece.id = self.new_id();
            piece.start += at;
            piece.link = match link {
                Some(link) if piece.link != 0 => link,
                _ => 0,
            };
            first.get_or_insert(piece.id);
            if kind == TrackKind::Video {
                picture = Some(piece.id);
            }
            self.loader.want_strip(&piece.path);
            self.tracks[tracks[usize::from(kind == TrackKind::Audio)]].put(piece, magnet);
        }
        self.selected = picture.or(first);
        self.record(before);
        self.after_edit(at);
    }

    fn picked(&self, kind: TrackKind) -> Option<(usize, usize)> {
        self.group(self.selected?).into_iter().find(|&(ti, _)| self.tracks[ti].kind == kind)
    }

    pub(super) fn selected_audio(&self) -> Option<(usize, usize)> {
        self.picked(TrackKind::Audio)
    }

    pub(super) fn selected_video(&self) -> Option<(usize, usize)> {
        self.picked(TrackKind::Video)
    }

    pub(super) fn toggle_mute_selected(&mut self) {
        let Some((ti, i)) = self.selected_audio() else { return };
        self.push_undo();
        let piece = &mut self.tracks[ti].clips[i];
        piece.muted = !piece.muted;
    }

    pub(super) fn set_speed(&mut self, speed: f64) {
        let Some(id) = self.selected else { return };
        let wanted = speed.clamp(media::SPEED_MIN, media::SPEED_MAX);
        let magnet = self.prefs.magnet;
        for (ti, i) in self.group(id) {
            let joins = self.tracks[ti].joins();
            let piece = &mut self.tracks[ti].clips[i];
            if piece.still() || piece.speed == wanted {
                continue;
            }

            let taken = piece.len as f64 * piece.speed;
            piece.speed = wanted;
            piece.len = ((taken / wanted).round() as i64).max(SHORTEST);
            piece.clamp_fades();
            if magnet {
                stack(&mut self.tracks[ti].clips, &joins);
            }
        }
        let playhead = self.pos();
        self.after_edit(playhead);
    }

    pub(super) fn edit_frame(&mut self, change: impl FnOnce(&mut Frame)) {
        let Some((ti, i)) = self.selected_video() else { return };
        let mut frame = self.tracks[ti].clips[i].frame;
        change(&mut frame);
        if frame != self.tracks[ti].clips[i].frame {
            self.push_undo();
            self.tracks[ti].clips[i].frame = frame;
        }
    }

    pub(super) fn set_ratio(&mut self, ratio: Option<Ratio>) {
        if ratio != self.ratio {
            self.push_undo();
            self.ratio = ratio;
        }
    }

    pub(super) fn marker_near(&self, t: i64, tol: i64) -> Option<usize> {
        let mut best: Option<(usize, i64)> = None;
        for (k, &marker) in self.markers.iter().enumerate() {
            let distance = (marker - t).abs();
            if distance <= tol && best.is_none_or(|(_, d)| distance < d) {
                best = Some((k, distance));
            }
        }
        best.map(|(k, _)| k)
    }

    pub(super) fn toggle_marker(&mut self) {
        let t = self.pos();
        self.push_undo();
        match self.marker_near(t, self.frame_at_cursor() / 2) {
            Some(k) => {
                self.markers.remove(k);
            }
            None => {
                self.markers.push(t);
                self.markers.sort_unstable();
            }
        }
    }

    fn link_candidate(&self) -> Option<(usize, usize)> {
        let (ti, i) = self.selection()?;
        let piece = &self.tracks[ti].clips[i];
        if piece.link != 0 || piece.still() {
            return None;
        }

        let origin = |c: &Piece| c.start - c.covered_by(c.src_in);
        let mut best: Option<((usize, usize), i64)> = None;
        for (tj, track) in self.tracks.iter().enumerate() {
            if track.kind == self.tracks[ti].kind {
                continue;
            }
            for (j, other) in track.clips.iter().enumerate() {
                let same_file = other.link == 0 && !other.still() && other.path == piece.path;
                if same_file && other.src_in < piece.src_out() && piece.src_in < other.src_out() {
                    let gap = (origin(other) - origin(piece)).abs();
                    if best.is_none_or(|(_, closest)| gap < closest) {
                        best = Some(((tj, j), gap));
                    }
                }
            }
        }
        best.map(|(at, _)| at)
    }

    pub(super) fn can_link(&self) -> bool {
        self.group(self.selected.unwrap_or(0)).len() > 1 || self.link_candidate().is_some()
    }

    pub(super) fn link_label(&self) -> &'static str {
        if self.group(self.selected.unwrap_or(0)).len() > 1 {
            "Dividir el audio del video"
        } else {
            "Volver a unir audio y video"
        }
    }

    pub(super) fn toggle_link(&mut self) {
        let Some((ti, i)) = self.selection() else { return };
        let group = self.group(self.tracks[ti].clips[i].id);
        if group.len() > 1 {
            self.push_undo();
            for (tj, j) in group {
                self.tracks[tj].clips[j].link = 0;
            }
            return;
        }
        let Some((tj, j)) = self.link_candidate() else { return };
        self.push_undo();
        let link = self.new_id();
        let picture = self.tracks[ti].clips[i].clone();
        let sound = &mut self.tracks[tj].clips[j];
        let taken = sound.len as f64 * sound.speed;
        sound.speed = picture.speed;
        sound.len = (taken / picture.speed).round() as i64;
        sound.start = picture.start + picture.covered_by(sound.src_in - picture.src_in);
        sound.link = link;
        sound.clamp_fades();
        self.tracks[ti].clips[i].link = link;
        self.tracks[tj].sort();
        let playhead = self.pos();
        self.after_edit(playhead);
    }

    pub(super) fn set_curve(&mut self, targets: &[(u64, bool)], curve: Curve) {
        self.push_undo();
        for &(id, out) in targets {
            if let Some((ti, i)) = self.find(id) {
                let curves = &mut self.tracks[ti].clips[i].curves;
                if out {
                    curves.1 = curve;
                } else {
                    curves.0 = curve;
                }
            }
        }
    }

    pub(super) fn add_track(&mut self, kind: TrackKind) {
        if self.count(kind) >= MAX_TRACKS {
            return;
        }
        self.push_undo();
        let id = self.new_id();
        self.tracks.push(Track::new(id, kind));
    }

    pub(super) fn remove_track(&mut self, ti: usize) {
        if self.tracks[ti].kind == TrackKind::Video && self.count(TrackKind::Video) == 1 {
            return;
        }
        self.push_undo();
        let playhead = self.pos();
        let gone = self.tracks.remove(ti);
        for piece in self.tracks.iter_mut().flat_map(|t| t.clips.iter_mut()) {
            if piece.link != 0 && gone.clips.iter().any(|g| g.link == piece.link) {
                piece.link = 0;
            }
        }
        self.after_edit(playhead);
    }

    pub(super) fn toggle_track(&mut self, ti: usize) {
        self.push_undo();
        let track = &mut self.tracks[ti];
        match track.kind {
            TrackKind::Video => track.hidden = !track.hidden,
            TrackKind::Audio => track.muted = !track.muted,
        }
    }

    pub(super) fn drop_piece(&mut self, id: u64, to: usize, start: i64) -> bool {
        let Some((ti, i)) = self.find(id) else { return false };
        let magnet = self.prefs.magnet;
        let mut group = self.group(id);

        let wanted = start.max(0) - self.tracks[ti].clips[i].start;
        let shift = group.iter().map(|&(tj, j)| -self.tracks[tj].clips[j].start).fold(wanted, i64::max);
        let before = self.tracks.clone();

        group.sort_unstable_by(|a, b| b.cmp(a));
        let mut landing: Vec<(usize, Piece)> = Vec::with_capacity(group.len());
        for (tj, j) in group {
            let mut piece = self.tracks[tj].take(j, magnet);
            piece.start += shift;
            landing.push((if piece.id == id { to } else { tj }, piece));
        }
        for (tj, piece) in landing {
            self.tracks[tj].put(piece, magnet);
        }
        self.tracks != before
    }

    pub(super) fn dragged(&self, ti: usize, i: usize, alone: bool) -> Vec<(usize, usize)> {
        if alone {
            return vec![(ti, i)];
        }
        let mut group = self.group(self.tracks[ti].clips[i].id);
        group.sort_by_key(|&at| at != (ti, i));
        group
    }

    pub(super) fn snap_points(&self, skip: &[(usize, usize)]) -> Vec<i64> {
        let mut points = self.markers.clone();
        for (ti, track) in self.tracks.iter().enumerate() {
            for (i, piece) in track.clips.iter().enumerate() {
                if skip.contains(&(ti, i)) {
                    continue;
                }
                let (handle_in, handle_out) = self.fade_handles(ti, i);
                points.extend([piece.start, piece.end(), handle_in, handle_out]);
            }
        }
        points
    }

    pub(super) fn start_trim(&self, parts: &[(usize, usize)]) -> Vec<Trimmed> {
        parts
            .iter()
            .map(|&at| {
                let (tj, j) = at;
                let orig = self.tracks[tj].clips[j].clone();
                let max = self.loader.probe(&orig.path).map_or_else(|| orig.src_out(), |info| info.duration);
                Trimmed { at, orig, ov: self.tracks[tj].joins(), max }
            })
            .collect()
    }

    pub(super) fn trim(&mut self, parts: &[Trimmed], left: bool, dt: i64) {
        let magnet = self.prefs.magnet;

        let mut least = i64::MIN;
        let mut most = i64::MAX;
        for part in parts {
            let o = &part.orig;
            if left {
                let spare = o.covered_by(o.src_in);

                least = least.max(-if magnet { spare } else { spare.min(o.start) });
                most = most.min(o.len - SHORTEST);
            } else {
                least = least.max(SHORTEST - o.len);
                most = most.min(o.covered_by(part.max - o.src_out()));
            }
        }
        let dt = dt.clamp(least, most.max(least));
        for part in parts {
            let o = &part.orig;
            let (ti, i) = part.at;
            let track = &mut self.tracks[ti];
            let piece = &mut track.clips[i];
            if left {
                piece.src_in = o.src_at(o.start + dt);
                piece.len = o.len - dt;
                if !magnet {
                    piece.start = o.start + dt;
                }
            } else {
                piece.len = o.len + dt;
            }
            piece.clamp_fades();
            if magnet {
                stack(&mut track.clips, &part.ov);
            }
        }
    }

    pub(super) fn fade_handles(&self, ti: usize, i: usize) -> (i64, i64) {
        let track = &self.tracks[ti];
        let piece = &track.clips[i];
        let (from_prev, to_next) = track.overlaps()[i];
        (piece.start + if from_prev > 0 { 0 } else { piece.fade_in }, piece.end() - if to_next > 0 { 0 } else { piece.fade_out })
    }

    pub(super) fn fade_len(&self, drag: &Faded, out: bool) -> (bool, i64) {
        let (ti, i) = drag.at;
        let (from_prev, to_next) = self.tracks[ti].overlaps()[i];
        let piece = &self.tracks[ti].clips[i];
        match (out, if out { to_next } else { from_prev }) {
            (_, cross) if cross > 0 => (true, cross),
            (true, _) => (false, piece.fade_out),
            (false, _) => (false, piece.fade_in),
        }
    }

    pub(super) fn start_fade(&self, at: (usize, usize), out: bool) -> Faded {
        let (ti, i) = at;
        let track = &self.tracks[ti];
        let piece = &track.clips[i];

        let slack = UNKNOWN_FRAME / 2;
        let neighbor = match out {
            true => track.clips.get(i + 1).filter(|next| next.start <= piece.end() + slack),
            false => i.checked_sub(1).map(|k| &track.clips[k]).filter(|prev| prev.end() >= piece.start - slack),
        };
        let max = self.loader.probe(&piece.path).map_or_else(|| piece.src_out(), |info| info.duration);
        Faded { at, orig: piece.clone(), ov: track.joins(), neighbor: neighbor.map(|n| n.len), max }
    }

    pub(super) fn fade(&mut self, drag: &Faded, out: bool, dt: i64) {
        let magnet = self.prefs.magnet;
        let before = &drag.orig;

        let outward = if out { dt } else { -dt };
        let (mine, opposite) = if out { (before.fade_out, before.fade_in) } else { (before.fade_in, before.fade_out) };
        let longest = (before.len - opposite).max(0);
        let (ti, i) = drag.at;
        let Some(neighbor_len) = drag.neighbor else {

            let length = (mine - outward).clamp(0, longest);
            let piece = &mut self.tracks[ti].clips[i];
            if out {
                piece.fade_out = length;
            } else {
                piece.fade_in = length;
            }
            return;
        };

        let seam = if out { i + 1 } else { i };
        let crossfade = drag.ov.get(seam).copied().unwrap_or(0);
        let spare = before.covered_by(if out { drag.max - before.src_out() } else { before.src_in });
        let limit = crossfade.saturating_add(spare).min(neighbor_len / 2).max(crossfade);

        let target = (crossfade - mine + outward).clamp(-longest, limit);
        let stretch = target.max(0) - crossfade;
        let track = &mut self.tracks[ti];
        let piece = &mut track.clips[i];
        piece.len = before.len + stretch;
        if out {
            piece.fade_out = (-target).max(0);
        } else {
            piece.src_in = before.src_at(before.start - stretch);
            piece.fade_in = (-target).max(0);
            if !magnet {
                piece.start = before.start - stretch;
            }
        }
        if magnet {
            let mut joins = drag.ov.clone();
            if let Some(join) = joins.get_mut(seam) {
                *join = target.max(0);
            }
            stack(&mut track.clips, &joins);
        }
    }

    pub(super) fn after_edit(&mut self, pos: i64) {
        self.settle = None;
        self.pause();
        let used: Vec<PathBuf> = self.tracks.iter().flat_map(|t| t.clips.iter().map(|p| p.path.clone())).collect();
        self.idle.retain(|v| used.contains(&v.path));
        for path in &used {
            self.loader.want_strip(path);
        }
        self.seek(pos);
    }

    pub(super) fn commit(&mut self, before: Option<Vec<Track>>, pos: i64) {
        for track in &mut self.tracks {
            track.sort();
        }
        if let Some(saved) = before {
            if saved != self.tracks {
                self.record_undo(saved);
            }
        }
        self.after_edit(pos);
    }

    pub(super) fn edit(&self) -> Edit {
        let mut edit = Edit { ratio: self.ratio, ..Edit::default() };
        for track in &self.tracks {
            let sounds = track.sounds();
            let clips: Vec<Clip> = track
                .clips
                .iter()
                .zip(track.overlaps())
                .map(|(p, xfade)| Clip {
                    id: p.id,
                    path: p.path.clone(),
                    start: p.start,
                    len: p.len,
                    src_in: p.src_in,
                    speed: p.speed,
                    fade: (p.fade_in, p.fade_out),
                    xfade,
                    gain: if sounds { p.eff_gain() } else { 0.0 },
                    curves: p.curves,
                    frame: p.frame,
                })
                .collect();
            match track.kind {
                TrackKind::Video if !track.hidden => edit.video.push(clips),
                TrackKind::Video => {}
                TrackKind::Audio => edit.audio.push(clips),
            }
        }
        edit
    }
}
