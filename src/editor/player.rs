use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use eframe::egui;
use windows::core::Interface;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use super::media::{self, gpu_manager, jump_to, open_reader, pack, AUDIO, EOS, VIDEO};
use crate::mf::{self, frames_at, Mf, FRAME_BYTES};

const DEFAULT_FRAME: i64 = 166_666;

const PREVIEW_MAX_W: u32 = 1920;

const PREVIEW_MIN_W: u32 = 320;

const PREVIEW_STEP: u32 = 160;

pub struct Clock(Mutex<State>);

struct State {
    running: bool,

    since: Instant,

    from: i64,

    rate: f64,
}

impl State {

    fn now(&self) -> i64 {
        if !self.running {
            return self.from;
        }
        let walked = self.since.elapsed().as_nanos() as f64 / 100.0 * self.rate;
        self.from + walked as i64
    }
}

impl Clock {
    pub fn new() -> Self {
        Clock(Mutex::new(State { running: false, since: Instant::now(), from: 0, rate: 1.0 }))
    }

    pub fn pos(&self) -> i64 {
        self.lock().now()
    }

    pub fn playing(&self) -> bool {
        self.lock().running
    }

    pub fn set(&self, pos: i64, playing: bool) {
        let mut state = self.lock();
        let rate = state.rate;
        *state = State { running: playing, since: Instant::now(), from: pos, rate };
    }

    pub fn set_rate(&self, rate: f64) {
        let mut state = self.lock();
        let now = state.now();
        *state = State { running: state.running, since: Instant::now(), from: now, rate };
    }

    fn halt(&self) {
        self.set(self.pos(), false);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        crate::editor::library::lock(&self.0)
    }
}

#[derive(Default)]
pub struct Shared {

    pub frame: Mutex<Option<Arc<egui::ColorImage>>>,

    pub gen: AtomicU64,

    pub error: Mutex<Option<String>>,
}

enum VideoCmd {
    Seek(i64),
    Play,
    Pause,

    Size(u32, u32),
}

enum AudioCmd {

    Play(i64),
    Pause,
}

pub struct Player {
    pub clock: Arc<Clock>,
    pub shared: Arc<Shared>,
    pub duration: i64,

    gain: Arc<AtomicU32>,

    speed: Arc<AtomicU64>,

    source: (u32, u32),

    preview: Mutex<(u32, u32)>,
    video: Option<Sender<VideoCmd>>,
    audio: Option<Sender<AudioCmd>>,
}

impl Player {

    pub fn open(path: PathBuf, probe: &media::Probe, ctx: egui::Context, video: bool) -> Player {
        let clock = Arc::new(Clock::new());
        let shared = Arc::new(Shared::default());

        let (source_w, source_h) = (probe.width.max(2), probe.height.max(2));
        let width = source_w.min(PREVIEW_MAX_W) & !1;
        let height = (width as u64 * source_h as u64 / source_w as u64).max(2) as u32 & !1;

        let video_tx = video.then(|| {
            let (tx, rx) = mpsc::channel();
            let (path, clock, shared, ctx) = (path.clone(), clock.clone(), shared.clone(), ctx.clone());
            std::thread::Builder::new()
                .name("clipardos-vista".into())
                .spawn(move || run_video(path, (width, height), clock, rx, shared, ctx))
                .ok();
            tx
        });

        let gain = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let speed = Arc::new(AtomicU64::new(1.0f64.to_bits()));

        let audio_tx = (!video && probe.audio.is_some()).then(|| {
            let (tx, rx) = mpsc::channel();
            let (path, gain, speed) = (path.clone(), gain.clone(), speed.clone());
            std::thread::Builder::new()
                .name("clipardos-sonido".into())
                .spawn(move || run_audio(path, rx, gain, speed))
                .ok();
            tx
        });

        Player { clock, shared, duration: probe.duration, gain, speed, video: video_tx, audio: audio_tx, source: (source_w, source_h), preview: Mutex::new((width, height)) }
    }

    pub fn pos(&self) -> i64 {
        self.clock.pos().clamp(0, self.duration)
    }

    pub fn playing(&self) -> bool {
        self.clock.playing()
    }

    pub fn play(&self) {
        let at = self.pos();
        self.clock.set(at, true);
        self.to_video(VideoCmd::Play);
        if let Some(audio) = &self.audio {
            let _ = audio.send(AudioCmd::Play(at));
        }
    }

    pub fn pause(&self) {
        self.clock.halt();
        self.to_video(VideoCmd::Pause);
        if let Some(audio) = &self.audio {
            let _ = audio.send(AudioCmd::Pause);
        }
    }

    fn to_video(&self, cmd: VideoCmd) {
        if let Some(video) = &self.video {
            let _ = video.send(cmd);
        }
    }

    pub fn set_gain(&self, gain: f32) {
        self.gain.store(gain.to_bits(), Ordering::Relaxed);
    }

    pub fn set_speed(&self, speed: f64) {
        if self.speed.swap(speed.to_bits(), Ordering::Relaxed) != speed.to_bits() {
            self.clock.set_rate(speed);
        }
    }

    pub fn fit_preview(&self, px_w: u32) {
        let (source_w, source_h) = self.source;
        let cap = source_w.min(PREVIEW_MAX_W);
        let wanted = px_w.max(PREVIEW_MIN_W).div_ceil(PREVIEW_STEP) * PREVIEW_STEP;
        let width = wanted.min(cap) & !1;
        let height = ((width as u64 * source_h as u64 / source_w as u64).max(2) as u32) & !1;
        let size = (width, height);
        let mut asked = crate::editor::library::lock(&self.preview);
        if *asked == size {
            return;
        }
        *asked = size;
        drop(asked);
        self.to_video(VideoCmd::Size(size.0, size.1));
    }

    pub fn seek(&self, at: i64) {
        let at = at.clamp(0, self.duration);
        let playing = self.playing();
        self.clock.set(at, playing);
        self.to_video(VideoCmd::Seek(at));
        if playing {
            if let Some(audio) = &self.audio {
                let _ = audio.send(AudioCmd::Play(at));
            }
        }
    }

    pub fn seek_video(&self, at: i64) {
        let at = at.clamp(0, self.duration);
        self.to_video(VideoCmd::Seek(at));
    }
}

pub(super) struct Video {
    reader: IMFSourceReader,
    width: u32,
    height: u32,

    stride: i32,

    reached: Option<i64>,

    spare: Option<egui::ColorImage>,
}

impl Video {

    pub(super) fn open_cpu(path: &std::path::Path, width: u32, height: u32) -> Result<Video> {
        unsafe { Self::open_with(path, width, height, None, true) }
    }

    pub(super) fn open(path: &std::path::Path, width: u32, height: u32, single: bool) -> Result<Video> {
        unsafe {

            if let Ok(manager) = gpu_manager() {
                if let Ok(mut video) = Self::open_with(path, width, height, Some(&manager), single) {
                    if video.next().is_ok() {
                        jump_to(&video.reader, 0)?;
                        video.reached = None;
                        return Ok(video);
                    }
                }
            }
            Self::open_with(path, width, height, None, single)
        }
    }

    unsafe fn open_with(path: &std::path::Path, width: u32, height: u32, manager: Option<&IMFDXGIDeviceManager>, single: bool) -> Result<Video> {
        let reader = open_reader(path, true, manager, single)?;
        reader.SetStreamSelection(media::ANY, false)?;
        reader.SetStreamSelection(VIDEO, true)?;
        let wanted = MFCreateMediaType()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        wanted.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
        reader.SetCurrentMediaType(VIDEO, None, &wanted).map_err(|_| {
            anyhow!("Windows no puede decodificar este video. Si es HEVC, instalá \"Extensiones de video HEVC\" desde Microsoft Store.")
        })?;
        let stride = reader
            .GetCurrentMediaType(VIDEO)?
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|s| s as i32)
            .unwrap_or((width * 4) as i32);
        Ok(Video { reader, width, height, stride, reached: None, spare: None })
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        unsafe {
            let wanted = MFCreateMediaType()?;
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            wanted.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
            self.reader.SetCurrentMediaType(VIDEO, None, &wanted)?;
            self.stride = self
                .reader
                .GetCurrentMediaType(VIDEO)?
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|stride| stride as i32)
                .unwrap_or((width * 4) as i32);
            self.width = width;
            self.height = height;
            self.reached = None;
        }
        Ok(())
    }

    fn next(&mut self) -> Result<Option<(i64, i64, IMFSample)>> {
        unsafe {
            loop {
                let (mut flags, mut timestamp, mut sample) = (0u32, 0i64, None);
                self.reader.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut timestamp), Some(&mut sample))?;
                if let Some(sample) = sample {
                    let duration = sample.GetSampleDuration().unwrap_or(DEFAULT_FRAME);
                    self.reached = Some(timestamp + duration);
                    return Ok(Some((timestamp, duration, sample)));
                }
                if flags & EOS != 0 {
                    return Ok(None);
                }
            }
        }
    }

    fn to_image(&mut self, sample: &IMFSample) -> Result<egui::ColorImage> {
        let (w, h) = (self.width as usize, self.height as usize);

        let mut image = match self.spare.take() {
            Some(image) if image.size == [w, h] && image.pixels.len() == w * h => image,
            _ => egui::ColorImage { size: [w, h], pixels: vec![egui::Color32::BLACK; w * h] },
        };
        let pixels = &mut image.pixels;
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;

            let rows = |base: *const u8, stride: isize, out: &mut [egui::Color32]| {
                for y in 0..h {
                    let start = base.offset(y as isize * stride);
                    let row = std::slice::from_raw_parts(start, w * 4);
                    for (dst, src) in out[y * w..(y + 1) * w].iter_mut().zip(row.as_chunks::<4>().0) {
                        *dst = egui::Color32::from_rgb(src[2], src[1], src[0]);
                    }
                }
            };
            if let Ok(flat) = buffer.cast::<IMF2DBuffer>() {
                let (mut data, mut pitch) = (std::ptr::null_mut(), 0i32);
                flat.Lock2D(&mut data, &mut pitch)?;
                rows(data, pitch as isize, pixels);
                flat.Unlock2D()?;
            } else {
                let mut data = std::ptr::null_mut();
                buffer.Lock(&mut data, None, None)?;
                let stride = self.stride as isize;
                let base = if stride < 0 { data.offset(-stride * (h as isize - 1)) } else { data };
                rows(base, stride, pixels);
                buffer.Unlock()?;
            }
        }
        Ok(image)
    }

    pub(super) fn frame_at(&mut self, at: i64) -> Result<Option<egui::ColorImage>> {
        unsafe { jump_to(&self.reader, at)? };
        self.reached = None;
        self.walk_to(at)
    }

    pub(super) fn frame_ahead(&mut self, at: i64, key: i64) -> Result<Option<egui::ColorImage>> {
        match self.reached {
            Some(reached) if reached >= key && reached <= at => self.walk_to(at),
            _ => self.frame_at(at),
        }
    }

    pub(super) fn key_frame_before(&mut self, at: i64) -> Result<Option<egui::ColorImage>> {
        unsafe { jump_to(&self.reader, at)? };
        self.reached = None;
        match self.next()? {
            Some((_, _, sample)) => Ok(Some(self.to_image(&sample)?)),
            None => Ok(None),
        }
    }

    fn walk_to(&mut self, at: i64) -> Result<Option<egui::ColorImage>> {
        let mut last = None;
        while let Some((timestamp, duration, sample)) = self.next()? {
            last = Some(sample);
            if timestamp + duration > at {
                break;
            }
        }
        match last {
            Some(sample) => Ok(Some(self.to_image(&sample)?)),
            None => Ok(None),
        }
    }
}

fn publish(shared: &Shared, ctx: &egui::Context, image: egui::ColorImage) -> Option<egui::ColorImage> {
    let old = crate::editor::library::lock(&shared.frame).replace(Arc::new(image));
    shared.gen.fetch_add(1, Ordering::Relaxed);
    ctx.request_repaint();
    old.and_then(|old| Arc::try_unwrap(old).ok())
}

fn run_video(path: PathBuf, size: (u32, u32), clock: Arc<Clock>, orders: Receiver<VideoCmd>, shared: Arc<Shared>, ctx: egui::Context) {
    let _mf = Mf::init();
    let mut size = size;
    let mut video = match Video::open(&path, size.0, size.1, false) {
        Ok(video) => video,
        Err(error) => {
            *crate::editor::library::lock(&shared.error) = Some(error.to_string());
            ctx.request_repaint();
            return;
        }
    };
    if let Ok(Some(first)) = video.frame_at(0) {
        if let Some(old) = publish(&shared, &ctx, first) {
            video.spare = Some(old);
        }
    }

    let mut playing = false;
    let mut next_frame: Option<(i64, i64, IMFSample)> = None;
    loop {

        let order = if playing {
            let wait = match &next_frame {
                Some((timestamp, _, _)) => ((timestamp - clock.pos()) / 10_000).clamp(0, 30) as u64,
                None => 0,
            };
            match orders.recv_timeout(Duration::from_millis(wait)) {
                Ok(order) => Some(order),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match orders.recv() {
                Ok(order) => Some(order),
                Err(_) => return,
            }
        };

        let mut seek_to = None;
        let mut resize_to = None;
        for order in order.into_iter().chain(orders.try_iter()) {
            match order {
                VideoCmd::Play => playing = true,
                VideoCmd::Pause => playing = false,
                VideoCmd::Seek(at) => seek_to = Some(at),

                VideoCmd::Size(width, height) => resize_to = Some((width, height)),
            }
        }
        if let Some(next) = resize_to.filter(|next| *next != size) {

            if let Err(error) = video.resize(next.0, next.1) {
                crate::log::log(&format!("editor: tamaño: {error}"));
                match Video::open(&path, next.0, next.1, false) {
                    Ok(fresh) => video = fresh,
                    Err(error) => {
                        crate::log::log(&format!("editor: tamaño: {error}"));
                        continue;
                    }
                }
            }
            size = next;
            next_frame = None;
            match video.frame_at(clock.pos()) {
                Ok(Some(image)) => {
                    if let Some(old) = publish(&shared, &ctx, image) {
                        video.spare = Some(old);
                    }
                }
                Ok(None) => {}
                Err(error) => crate::log::log(&format!("editor: tamaño: {error}")),
            }
        }
        if let Some(at) = seek_to {
            next_frame = None;
            match video.frame_at(at) {
                Ok(Some(image)) => {
                    if let Some(old) = publish(&shared, &ctx, image) {
                        video.spare = Some(old);
                    }
                }
                Ok(None) => {}
                Err(error) => crate::log::log(&format!("editor: buscar: {error}")),
            }
        }
        if !playing {
            continue;
        }
        if next_frame.is_none() {
            match video.next() {
                Ok(Some(frame)) => next_frame = Some(frame),
                Ok(None) | Err(_) => {

                    playing = false;
                    clock.halt();
                    continue;
                }
            }
        }
        let now = clock.pos();
        if let Some((timestamp, _, _)) = &next_frame {
            if *timestamp > now + 20_000 {
                continue;
            }
            let Some((timestamp, _, sample)) = next_frame.take() else { continue };

            if now - timestamp < 500_000 {
                if let Ok(image) = video.to_image(&sample) {
                    if let Some(old) = publish(&shared, &ctx, image) {
                        video.spare = Some(old);
                    }
                }
            }
        }
    }
}

fn run_audio(path: PathBuf, orders: Receiver<AudioCmd>, gain: Arc<AtomicU32>, speed: Arc<AtomicU64>) {
    let _mf = Mf::init();
    let device = unsafe { audio_device(&path) };
    let Ok((reader, client, render, size)) = device else {

        for _ in orders.iter() {}
        return;
    };
    let mut feed = Feed::default();
    let mut playing = false;
    loop {
        let order = if playing {
            match orders.recv_timeout(Duration::from_millis(10)) {
                Ok(order) => Some(order),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match orders.recv() {
                Ok(order) => Some(order),
                Err(_) => break,
            }
        };

        let mut latest = order;
        for order in orders.try_iter() {
            latest = Some(order);
        }
        unsafe {
            match latest {
                Some(AudioCmd::Play(from)) => {
                    let _ = client.Stop();
                    let _ = client.Reset();
                    feed = Feed { skip_before: from, ..Feed::default() };
                    let _ = jump_to(&reader, from);
                    playing = true;
                    let (g, s) = levels(&gain, &speed);
                    fill(&reader, &render, size, &client, &mut feed, g, s);
                    let _ = client.Start();
                    continue;
                }
                Some(AudioCmd::Pause) => {
                    let _ = client.Stop();
                    let _ = client.Reset();
                    playing = false;
                }
                None => {}
            }
            if playing {
                let (g, s) = levels(&gain, &speed);
                fill(&reader, &render, size, &client, &mut feed, g, s);
            }
        }
    }
    unsafe {
        let _ = client.Stop();
    }
}

fn levels(gain: &Arc<AtomicU32>, speed: &Arc<AtomicU64>) -> (f32, f64) {
    (f32::from_bits(gain.load(Ordering::Relaxed)), f64::from_bits(speed.load(Ordering::Relaxed)))
}

unsafe fn audio_device(path: &std::path::Path) -> Result<(IMFSourceReader, IAudioClient, IAudioRenderClient, u32)> {
    let reader = open_reader(path, false, None, false)?;
    reader.SetStreamSelection(media::ANY, false)?;
    reader.SetStreamSelection(AUDIO, true)?;
    reader.SetCurrentMediaType(AUDIO, None, &mf::pcm_type()?)?;

    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let endpoint = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let client: IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;

    client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        1_000_000,
        0,
        &mf::WAVE_FORMAT,
        None,
    )?;
    let render: IAudioRenderClient = client.GetService()?;
    let size = client.GetBufferSize()?;
    Ok((reader, client, render, size))
}

#[derive(Default)]
struct Feed {
    bytes: VecDeque<u8>,

    ended: bool,

    skip_before: i64,

    partial: f64,
}

unsafe fn fill(reader: &IMFSourceReader, render: &IAudioRenderClient, size: u32, client: &IAudioClient, feed: &mut Feed, gain: f32, speed: f64) {
    let Ok(padding) = client.GetCurrentPadding() else { return };
    let free = (size - padding) as usize;
    let Feed { bytes, ended, skip_before, partial } = feed;

    let wanted = (*partial + free as f64 * speed).ceil() as usize + 2;
    while bytes.len() / FRAME_BYTES < wanted && !*ended {
        let (mut flags, mut timestamp, mut sample) = (0u32, 0i64, None);
        if reader.ReadSample(AUDIO, 0, None, Some(&mut flags), Some(&mut timestamp), Some(&mut sample)).is_err() {
            *ended = true;
            break;
        }
        if let Some(sample) = sample {
            if let Ok(data) = mf::sample_bytes(&sample) {

                let cut = if *skip_before > timestamp {
                    (frames_at(*skip_before - timestamp) as usize * FRAME_BYTES).min(data.len())
                } else {
                    0
                };
                bytes.extend(&data[cut..]);
            }
        }
        if flags & EOS != 0 {
            *ended = true;
        }
    }
    *skip_before = 0;

    let room = (bytes.len() / FRAME_BYTES) as f64 - 1.0 - *partial;
    let to_write = if room <= 0.0 {
        0
    } else if speed <= 0.0 {
        free
    } else {
        free.min((room / speed).ceil() as usize)
    };
    if to_write == 0 {
        return;
    }
    let Ok(buffer) = render.GetBuffer(to_write as u32) else { return };
    let out = std::slice::from_raw_parts_mut(buffer as *mut i16, to_write * 2);
    let data = bytes.make_contiguous();

    let sample_at = |i: usize, ch: usize| i16::from_le_bytes([data[i * FRAME_BYTES + ch * 2], data[i * FRAME_BYTES + ch * 2 + 1]]) as f32;
    for j in 0..to_write {
        let position = *partial + j as f64 * speed;
        let (index, weight) = (position as usize, (position - position.floor()) as f32);
        for channel in 0..2 {
            let mixed = sample_at(index, channel) * (1.0 - weight) + sample_at(index + 1, channel) * weight;
            out[j * 2 + channel] = (mixed * gain).clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        }
    }
    let _ = render.ReleaseBuffer(to_write as u32, 0);

    let end = *partial + to_write as f64 * speed;
    let used = end.floor() as usize;
    bytes.drain(..used * FRAME_BYTES);
    *partial = end - used as f64;
}
