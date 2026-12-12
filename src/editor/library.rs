use std::collections::{HashMap, HashSet, VecDeque};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;

use super::media::{self, Probe};
use super::player::Video;
use crate::clipcache::Wave;
use crate::log::app_dir;
use crate::mf::Mf;

pub const VIDEO_EXTS: [&str; 6] = ["mp4", "mov", "m4v", "mkv", "wmv", "avi"];

pub const TMP_TAG: &str = "clipardos-tmp";

pub const BAD_NAME: &str = "<>:\"/\\|?*";

#[derive(Clone)]
pub struct Folder {
    pub path: PathBuf,
    pub name: String,

    pub count: usize,
}

pub struct Asset {
    pub path: PathBuf,
    pub title: String,
    pub size: u64,
    pub modified: SystemTime,

    pub imported: bool,
}

#[derive(Default)]
pub struct Info {
    pub probe: Option<Probe>,
    pub error: Option<String>,
    pub cover: Option<egui::TextureHandle>,

    pub thumbs: Vec<Thumb>,

    pub wanted: Vec<usize>,
    pub wave: Option<Wave>,
    pub keyframes: Option<Vec<i64>>,

    stamp: Option<(u64, SystemTime)>,

    failed: Option<Instant>,
    asked_cover: bool,
    asked_strip: bool,
}

#[derive(Clone)]
pub struct Thumb {
    pub at: i64,
    key: i64,
    pub tex: Option<egui::TextureHandle>,
}

type Infos = Arc<Mutex<HashMap<PathBuf, Info>>>;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn wait<'a, T>(signal: &Condvar, guard: std::sync::MutexGuard<'a, T>) -> std::sync::MutexGuard<'a, T> {
    signal.wait(guard).unwrap_or_else(|error| error.into_inner())
}

#[derive(Clone, Default)]
struct Row(Arc<(Mutex<VecDeque<PathBuf>>, Condvar)>);

impl Row {

    fn put(&self, path: &Path) {
        let (queue, signal) = &*self.0;
        lock(queue).push_front(path.to_path_buf());
        signal.notify_one();
    }

    fn next(&self) -> PathBuf {
        let (queue, signal) = &*self.0;
        let mut queue = lock(queue);
        while queue.is_empty() {
            queue = wait(signal, queue);
        }
        queue.pop_front().unwrap()
    }

    fn drain(&self) -> Vec<PathBuf> {
        let (queue, signal) = &*self.0;
        let mut queue = lock(queue);
        if queue.is_empty() {
            return Vec::new();
        }
        signal.notify_all();
        queue.drain(..).collect()
    }

    fn empty(&self) -> bool {
        lock(&(self.0).0).is_empty()
    }
}

const COVER_WORKERS: usize = 4;

const OPEN_STRIPS: usize = 3;

const AFTER_KEY: i64 = 500_000;

pub struct Loader {
    pub info: Infos,

    covers: Row,

    strips: Row,

}

impl Loader {
    pub fn new(ctx: egui::Context) -> Self {
        let info = Infos::default();

        std::thread::spawn(crate::clipcache::prune);
        let covers = Row::default();
        let strips = Row::default();
        for _ in 0..COVER_WORKERS {
            spawn_worker(info.clone(), covers.clone(), ctx.clone(), make_cover);
        }
        {
            let (info, strips, ctx) = (info.clone(), strips.clone(), ctx.clone());
            std::thread::Builder::new()
                .name("clipardos-tiras".into())
                .spawn(move || run_strips(info, strips, ctx))
                .ok();
        }
        Self { info, covers, strips }
    }

    pub fn want_cover(&self, path: &Path, stamp: (u64, SystemTime)) {
        let mut info = lock(&self.info);
        let entry = info.entry(path.to_path_buf()).or_default();
        let mut redo_strip = false;
        if entry.stamp != Some(stamp) {
            redo_strip = entry.asked_strip;
            *entry = Info { stamp: Some(stamp), ..Info::default() };
        }
        let need_cover = !entry.asked_cover;
        entry.asked_cover = true;
        entry.asked_strip |= redo_strip;
        drop(info);
        if redo_strip {
            self.strips.put(path);
        }
        if need_cover {
            self.covers.put(path);
        }
    }

    pub fn want_strip(&self, path: &Path) {
        let mut info = lock(&self.info);
        let entry = info.entry(path.to_path_buf()).or_default();
        if !entry.asked_strip {
            entry.asked_strip = true;
            drop(info);
            self.strips.put(path);
        }
    }

    pub fn probe(&self, path: &Path) -> Option<Probe> {
        read_probe(path, &self.info)
    }

    pub fn known(&self, path: &Path) -> Option<Probe> {
        lock(&self.info).get(path).and_then(|entry| entry.probe.clone())
    }

    pub fn forget(&self, path: &Path) {
        lock(&self.info).remove(path);
    }

}

fn spawn_worker(info: Infos, row: Row, ctx: egui::Context, job: fn(&Path, &Infos, &egui::Context)) {
    std::thread::spawn(move || {
        let _mf = Mf::init();
        loop {
            let path = row.next();
            job(&path, &info, &ctx);
            ctx.request_repaint();
        }
    });
}

const PROBE_RETRY: Duration = Duration::from_secs(30);

fn stamp_of(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

fn read_probe(path: &Path, info: &Infos) -> Option<Probe> {
    let stamp = stamp_of(path);
    {
        let infos = lock(info);
        if let Some(entry) = infos.get(path) {
            if let Some(known) = &entry.probe {
                return Some(known.clone());
            }
            if entry.error.is_some() {
                let later = entry.failed.map_or(true, |at| at.elapsed() >= PROBE_RETRY);
                if !later && entry.stamp == stamp {
                    return None;
                }
            }
        }
    }
    match media::probe(path) {
        Ok(probe) => {
            let mut infos = lock(info);
            let entry = infos.entry(path.to_path_buf()).or_default();
            entry.probe = Some(probe.clone());
            entry.error = None;
            entry.failed = None;
            Some(probe)
        }
        Err(error) => {
            let mut infos = lock(info);
            let entry = infos.entry(path.to_path_buf()).or_default();
            entry.stamp = entry.stamp.or(stamp);
            entry.error = Some(error.to_string());
            entry.failed = Some(Instant::now());
            None
        }
    }
}

fn ensure_probe(path: &Path, info: &Infos) -> Option<Probe> {
    read_probe(path, info)
}

fn make_cover(path: &Path, info: &Infos, ctx: &egui::Context) {
    let Some(probe) = ensure_probe(path, info) else { return };
    let Some(image) = cover_image(path, &probe) else { return };
    let texture = ctx.load_texture(format!("portada:{}", path.display()), image, egui::TextureOptions::LINEAR);
    lock(info).entry(path.to_path_buf()).or_default().cover = Some(texture);
}

pub(super) fn cover_image(path: &Path, probe: &Probe) -> Option<egui::ColorImage> {
    let (w, h) = size_for(probe, 256);
    let mut video = Video::open_cpu(path, w, h).ok()?;
    let at = (probe.duration / 2).min(10_000_000);

    match video.key_frame_before(at) {
        Ok(Some(image)) => Some(image),
        _ => video.key_frame_before(0).ok().flatten(),
    }
}

struct Strip {
    path: PathBuf,
    plan: Vec<Thumb>,
    size: (u32, u32),
    ready: Vec<bool>,
    next: usize,
    video: Option<Video>,

    used: u64,
}

impl Strip {
    fn new(path: &Path, plan: Vec<Thumb>, probe: &Probe) -> Strip {
        Strip { path: path.to_path_buf(), size: size_for(probe, 160), ready: vec![false; plan.len()], plan, next: 0, video: None, used: 0 }
    }

    fn missing_shown(&self, shown: &[usize]) -> Option<usize> {
        shown.iter().copied().find(|&i| i < self.ready.len() && !self.ready[i])
    }

    fn missing_next(&mut self) -> Option<usize> {
        while self.next < self.ready.len() && self.ready[self.next] {
            self.next += 1;
        }
        (self.next < self.ready.len()).then_some(self.next)
    }

    fn finished(&self) -> bool {
        !self.ready.contains(&false)
    }

    fn frame(&mut self, i: usize) -> Option<egui::ColorImage> {
        self.ready[i] = true;
        if self.video.is_none() {
            match Video::open(&self.path, self.size.0, self.size.1, true) {
                Ok(video) => self.video = Some(video),
                Err(_) => {

                    self.ready.fill(true);
                    return None;
                }
            }
        }
        let thumb = &self.plan[i];
        self.video.as_mut()?.frame_ahead(thumb.at, thumb.key).ok().flatten()
    }
}

fn begin_strip(path: &Path, info: &Infos, ctx: &egui::Context) -> Option<Strip> {
    let probe = ensure_probe(path, info)?;
    let (wave, keyframes) = match crate::clipcache::load(path) {
        Some((wave, keys)) => (Some(wave), keys),
        None => {
            let keys = media::keyframes(path).unwrap_or_default();
            let wave = media::waveform(path);

            if let Some(wave) = &wave {
                crate::clipcache::save(path, wave, &keys);
            }
            (wave, keys)
        }
    };
    let plan = strip_plan(probe.duration, &keyframes);
    {
        let mut infos = lock(info);
        let entry = infos.entry(path.to_path_buf()).or_default();
        entry.keyframes = Some(keyframes);
        entry.thumbs = plan.clone();
        if let Some(wave) = wave {
            entry.wave = Some(wave);
        }
    }
    ctx.request_repaint();
    Some(Strip::new(path, plan, &probe))
}

fn run_strips(info: Infos, strips: Row, ctx: egui::Context) {
    let _mf = Mf::init();
    let mut working: Vec<Strip> = Vec::new();
    let mut tick = 0u64;
    loop {
        let requested = strips.drain();

        for path in requested.into_iter().rev() {
            working.retain(|strip| strip.path != path);
            if let Some(strip) = begin_strip(&path, &info, &ctx) {
                working.insert(0, strip);
            }
        }
        if working.is_empty() {

            if strips.empty() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            continue;
        }

        let shown = {
            let infos = lock(&info);
            working.iter().enumerate().find_map(|(k, strip)| {
                let wanted = &infos.get(&strip.path)?.wanted;
                Some((k, strip.missing_shown(wanted)?))
            })
        };
        let Some((k, index)) = shown.or_else(|| working.iter_mut().enumerate().find_map(|(k, strip)| Some((k, strip.missing_next()?)))) else {
            working.clear();
            continue;
        };
        tick += 1;
        working[k].used = tick;

        let open = working.iter().filter(|strip| strip.video.is_some()).count();
        if working[k].video.is_none() && open >= OPEN_STRIPS {
            let mut oldest = None;
            for (i, strip) in working.iter_mut().enumerate() {
                if strip.video.is_none() {
                    continue;
                }
                let older = oldest.is_none_or(|(_, used)| strip.used < used);
                if older {
                    oldest = Some((i, strip.used));
                }
            }
            if let Some((oldest, _)) = oldest {
                working[oldest].video = None;
            }
        }
        let strip = &mut working[k];
        if let Some(image) = strip.frame(index) {
            let at = strip.plan[index].at;
            let texture = ctx.load_texture(format!("tira:{}:{at}", strip.path.display()), image, egui::TextureOptions::LINEAR);

            {
                let mut infos = lock(&info);
                let target = infos.get_mut(&strip.path).and_then(|entry| entry.thumbs.get_mut(index));
                if let Some(thumb) = target.filter(|thumb| thumb.at == at) {
                    thumb.tex = Some(texture);
                }
            }
            ctx.request_repaint();
        }

        working.retain(|strip| !strip.finished());
    }
}

pub(super) fn strip_plan(duration: i64, keys: &[i64]) -> Vec<Thumb> {
    let step = (duration / 150).max(10_000_000);
    let mut plan: Vec<Thumb> = Vec::new();
    let mut at = 0;
    while at < duration {
        let previous = plan.last().map_or(i64::MIN, |thumb| thumb.at);

        let from = keys.partition_point(|&key| key <= at - step / 2);
        let near = keys[from..]
            .iter()
            .copied()
            .take_while(|&key| key < at + step / 2)
            .filter(|&key| key > previous)
            .min_by_key(|&key| (key - at).abs());
        let moment = near.map_or(at, |key| (key + AFTER_KEY).min(duration - 1));

        let key = keys[..keys.partition_point(|&key| key <= moment)].last().copied().unwrap_or(moment);
        plan.push(Thumb { at: moment, key, tex: None });
        at += step;
    }
    plan
}

pub fn thumb_for(thumbs: &[Thumb], lo: i64, hi: i64) -> Option<usize> {
    let (first, end) = (thumbs.partition_point(|t| t.at < lo), thumbs.partition_point(|t| t.at <= hi));
    let middle = (lo + hi) / 2;
    let distance = |i: usize| (thumbs[i].at - middle).abs();
    if first < end {
        return (first..end).min_by_key(|&i| (thumbs[i].at - thumbs[i].key, distance(i)));
    }
    [first.checked_sub(1), Some(first)]
        .into_iter()
        .flatten()
        .filter(|&i| i < thumbs.len())
        .min_by_key(|&i| distance(i))
}

fn size_for(probe: &Probe, width: u32) -> (u32, u32) {
    let w = width.min(probe.width.max(2)) & !1;
    let h = ((w as u64 * probe.height as u64 / probe.width.max(1) as u64) as u32).max(2) & !1;
    (w, h)
}

fn library_file() -> PathBuf {
    app_dir().join("library.json")
}

pub fn load_imported() -> Vec<PathBuf> {
    std::fs::read_to_string(library_file())
        .ok()
        .and_then(|text| serde_json::from_str(text.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}

pub fn save_imported(paths: &[PathBuf]) {
    let _ = std::fs::create_dir_all(app_dir());
    let _ = std::fs::write(library_file(), serde_json::to_string_pretty(paths).unwrap_or_default());
}

pub fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| VIDEO_EXTS.iter().any(|known| known.eq_ignore_ascii_case(ext)))
}

const REPLACE_TAG: &str = ".clipardos.mp4";

fn is_replace_temp(path: &Path) -> bool {
    path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.to_lowercase().ends_with(REPLACE_TAG))
}

fn stale(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_some_and(|age| age > std::time::Duration::from_secs(2 * 60 * 60))
}

fn videos_in(dir: &Path) -> impl Iterator<Item = PathBuf> {
    let tag = TMP_TAG;
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(move |path| {

            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_lowercase();
            if !is_video(path) || name.contains(tag) {
                return false;
            }
            if is_replace_temp(path) {

                if stale(path) {
                    let _ = std::fs::remove_file(path);
                }
                return false;
            }
            true
        })
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum SortMode {

    #[default]
    Date,

    Name,

    Size,
}

pub fn scan(root: &Path, dir: Option<&Path>, imported: &[PathBuf], sort: SortMode) -> (Vec<Folder>, Vec<Asset>) {
    let mut assets: Vec<Asset> = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |path: PathBuf, imported: bool| {

        if !seen.insert(path.clone()) {
            return;
        }
        if let Ok(meta) = std::fs::metadata(&path) {
            assets.push(Asset {
                title: pretty_name(&path),
                size: meta.len(),
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                path,
                imported,
            });
        }
    };
    for path in videos_in(dir.unwrap_or(root)) {
        add(path, false);
    }
    if dir.is_none() {
        for path in imported {
            add(path.clone(), true);
        }
    }
    let mut folders: Vec<Folder> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| Folder {
            name: entry.file_name().to_string_lossy().into_owned(),
            count: videos_in(&entry.path()).count(),
            path: entry.path(),
        })
        .collect();
    folders.sort_by_key(|folder| folder.name.to_lowercase());
    match sort {
        SortMode::Date => assets.sort_by_key(|asset| std::cmp::Reverse(asset.modified)),
        SortMode::Name => assets.sort_by_cached_key(|asset| asset.title.to_lowercase()),
        SortMode::Size => assets.sort_by_key(|asset| std::cmp::Reverse(asset.size)),
    }
    (folders, assets)
}

fn retrying<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut left = 20;
    loop {
        match op() {
            Err(_) if left > 0 => {
                left -= 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

pub fn recycle(path: &Path) -> std::io::Result<()> {
    use windows::Win32::UI::Shell::*;

    let list: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    retrying(|| {
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: windows::core::PCWSTR(list.as_ptr()),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING).0 as u16,
            ..Default::default()
        };
        let code = unsafe { SHFileOperationW(&mut op) };
        let done = code == 0 && !op.fAnyOperationsAborted.as_bool() && !path.exists();
        if done {
            Ok(())
        } else {
            Err(std::io::Error::other(format!("no se pudo mandar a la Papelera ({code})")))
        }
    })
}

pub fn move_into(path: &Path, dir: &Path) -> std::io::Result<PathBuf> {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut target = dir.join(format!("{stem}.{ext}"));
    let mut n = 2;
    while target.exists() {
        target = dir.join(format!("{stem} ({n}).{ext}"));
        n += 1;
    }
    let cache = crate::clipcache::cache_file(path);
    retrying(|| std::fs::rename(path, &target))?;
    let _ = std::fs::rename(cache, crate::clipcache::cache_file(&target));
    Ok(target)
}

pub fn rename_folder(from: &Path, to: &Path) -> std::io::Result<Vec<(PathBuf, PathBuf)>> {
    let caches: Vec<(PathBuf, PathBuf)> = videos_in(from).map(|path| (path.clone(), crate::clipcache::cache_file(&path))).collect();
    retrying(|| std::fs::rename(from, to))?;
    Ok(caches
        .into_iter()
        .map(|(path, cache)| {
            let moved = to.join(path.file_name().unwrap_or_default());
            let _ = std::fs::rename(cache, crate::clipcache::cache_file(&moved));
            (path, moved)
        })
        .collect())
}

pub fn folder_name_ok(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && !name.ends_with('.') && !name.chars().any(|c| BAD_NAME.contains(c) || c.is_control())
}

pub fn pretty_name(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();

    if let Some(name) = backup_name(&stem) {
        return name;
    }
    let Some(rest) = stem.strip_prefix("Clipardos_") else { return stem };
    let parts: Vec<&str> = rest.split(['_', '-']).collect();

    let timestamp = parts.len() >= 6 && parts[..6].iter().all(|part| part.chars().all(|c| c.is_ascii_digit()));
    if !timestamp {
        return stem;
    }
    let extra = if parts.len() > 6 { format!(" ({})", parts[6..].join(" ")) } else { String::new() };
    format!("{}/{} · {}:{}:{}{}", parts[2], parts[1], parts[3], parts[4], parts[5], extra)
}

fn backup_name(stem: &str) -> Option<String> {
    let (base, rest) = stem.rsplit_once(".bak")?;
    let base = base.trim_end();
    let rest = rest.trim();

    if base.is_empty() || !(rest.is_empty() || rest.starts_with('(')) {
        return None;
    }
    let number = rest.trim_start_matches('(').trim_end_matches(')').trim();
    Some(match number.is_empty() {
        true => format!("{base} · copia de antes"),
        false => format!("{base} ({number}) · copia de antes"),
    })
}
