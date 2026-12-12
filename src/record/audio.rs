use std::collections::VecDeque;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use windows::core::{implement, Interface, GUID, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Threading::CreateEventW;

use crate::log;
use crate::mf::{frames_at, RATE};

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Source {

    System(String),
    Only(u32),
    AllBut(u32),
    Mic(String),
}

pub struct Audio {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
    pub source: Source,
    downmix: Vec<(f32, f32)>,
    stereo: Vec<i16>,

    peak: u8,
}

const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

unsafe fn mix_layout(client: &IAudioClient) -> (u16, u32) {
    match client.GetMixFormat() {
        Ok(format) => {
            let channels = (*format).nChannels.max(1);
            let mask = if (*format).wFormatTag == WAVE_FORMAT_EXTENSIBLE {
                (*(format as *const WAVEFORMATEXTENSIBLE)).dwChannelMask
            } else { 0 };
            CoTaskMemFree(Some(format as *const _));
            (channels, mask)
        }
        Err(_) => (2, 3),
    }
}

fn downmix(channels: u16, mask: u32) -> Vec<(f32, f32)> {
    if channels == 1 { return vec![(1.0, 1.0)]; }
    let mask = if mask == 0 { (1u32 << channels) - 1 } else { mask };
    (0..32)
        .filter(|bit| mask & (1 << bit) != 0)
        .take(channels as usize)
        .map(|bit| match 1u32 << bit {
            0x1 => (1.0, 0.0),
            0x2 => (0.0, 1.0),
            0x4 => (0.5, 0.5),
            0x10 | 0x40 | 0x200 => (0.35, 0.0),
            0x20 | 0x80 | 0x400 => (0.0, 0.35),
            0x100 => (0.35, 0.35),
            _ => (0.0, 0.0),
        })
        .chain(std::iter::repeat((0.0, 0.0)))
        .take(channels as usize)
        .collect()
}

impl Audio {
    pub fn open(source: Source) -> Result<Self> {
        unsafe {
            let mic = matches!(source, Source::Mic(_));
            let client = match &source {
                Source::System(id) => {
                    let device = render_device(id)?;
                    device.Activate::<IAudioClient>(CLSCTX_ALL, None)?
                }
                Source::Only(pid) => activate_process(*pid, true)?,
                Source::AllBut(pid) => activate_process(*pid, false)?,
                Source::Mic(id) => {
                    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                    let device = if id.is_empty() {
                        enumerator.GetDefaultAudioEndpoint(eCapture, eConsole)?
                    } else {
                        enumerator.GetDevice(&windows::core::HSTRING::from(id.as_str()))?
                    };
                    device.Activate::<IAudioClient>(CLSCTX_ALL, None)?
                }
            };
            let loopback = if mic { 0 } else { AUDCLNT_STREAMFLAGS_LOOPBACK };
            let event = CreateEventW(None, false, false, PCWSTR::null())?;
            let (channels, mask) = match &source {
                Source::Only(_) | Source::AllBut(_) => mix_layout(&default_device()?.Activate::<IAudioClient>(CLSCTX_ALL, None)?),
                _ => mix_layout(&client),
            };
            let format = WAVEFORMATEXTENSIBLE {
                Format: WAVEFORMATEX {
                    wFormatTag: WAVE_FORMAT_EXTENSIBLE,
                    nChannels: channels,
                    nSamplesPerSec: RATE as u32,
                    nAvgBytesPerSec: RATE as u32 * channels as u32 * 4,
                    nBlockAlign: channels * 4,
                    wBitsPerSample: 32,
                    cbSize: 22,
                },
                Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
                dwChannelMask: if mask == 0 { (1u32 << channels) - 1 } else { mask },
                SubFormat: SUBTYPE_IEEE_FLOAT,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                loopback | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                2_000_000,
                0,
                &format.Format,
                None,
            )?;
            client.SetEventHandle(event)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Self {
                client,
                capture,
                event,
                source,
                downmix: downmix(channels, mask),
                stereo: Vec::new(),
                peak: 0,
            })
        }
    }

    pub fn poll(&mut self, buffer: &mut AudioBuf, t0: i64) -> Result<()> {
        unsafe {
            loop {
                if self.capture.GetNextPacketSize()? == 0 { break; }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                let mut qpc = 0u64;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                let pos = if qpc != 0 { frames_at(qpc as i64 - t0) } else { buffer.end() };
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    buffer.push_at(pos, None, frames as usize);
                } else {
                    let channels = self.downmix.len();
                    let samples = std::slice::from_raw_parts(data as *const f32, frames as usize * channels);
                    self.stereo.clear();
                    for frame in samples.chunks_exact(channels) {
                        let (mut left, mut right) = (0.0f32, 0.0f32);
                        for (sample, (gl, gr)) in frame.iter().zip(&self.downmix) {
                            left += sample * gl;
                            right += sample * gr;
                        }
                        let l = (left.clamp(-1.0, 1.0) * 32767.0) as i16;
                        let r = (right.clamp(-1.0, 1.0) * 32767.0) as i16;
                        let peak = l.unsigned_abs().max(r.unsigned_abs());
                        if peak > self.peak as u16 * 327 { self.peak = (peak / 327).min(100) as u8; }
                        self.stereo.push(l);
                        self.stereo.push(r);
                    }
                    buffer.push_at(pos, Some(&self.stereo), frames as usize);
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }

    pub fn peak(&mut self) -> u8 {
        std::mem::take(&mut self.peak)
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activation(mpsc::SyncSender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activation_Impl {
    fn ActivateCompleted(&self, _operation: Option<&IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

#[repr(C)]
struct BlobVariant {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    size: u32,
    _pad: u32,
    data: *const u8,
}

unsafe fn activate_process(pid: u32, include: bool) -> Result<IAudioClient> {
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: if include {
                    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                } else {
                    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                },
            },
        },
    };
    let blob = BlobVariant {
        vt: 65,
        r1: 0,
        r2: 0,
        r3: 0,
        size: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
        _pad: 0,
        data: &params as *const _ as *const u8,
    };
    let (tx, rx) = mpsc::sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Activation(tx).into();
    let operation = ActivateAudioInterfaceAsync(
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        &IAudioClient::IID,
        Some(&blob as *const BlobVariant as *const windows::core::PROPVARIANT),
        &handler,
    )?;
    rx.recv_timeout(Duration::from_secs(1)).map_err(|_| anyhow!("la captura por proceso no respondió"))?;
    let mut hr = windows::core::HRESULT(0);
    let mut unknown = None;
    operation.GetActivateResult(&mut hr, &mut unknown)?;
    hr.ok()?;
    Ok(unknown.ok_or_else(|| anyhow!("sin cliente de audio"))?.cast()?)
}

unsafe fn default_device() -> Result<IMMDevice> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    Ok(enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?)
}

unsafe fn render_device(id: &str) -> Result<IMMDevice> {
    if id.is_empty() {
        return default_device();
    }
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;

    match enumerator.GetDevice(&windows::core::HSTRING::from(id)) {
        Ok(device) => Ok(device),
        Err(_) => default_device(),
    }
}

unsafe fn default_mic() -> Result<IMMDevice> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    Ok(enumerator.GetDefaultAudioEndpoint(eCapture, eConsole)?)
}

unsafe fn device_id(device: &IMMDevice) -> String {
    match device.GetId() {
        Ok(ptr) => {
            let id = ptr.to_string().unwrap_or_default();
            CoTaskMemFree(Some(ptr.0 as *const _));
            id
        }
        Err(_) => String::new(),
    }
}

pub fn capture_devices() -> Vec<(String, String)> {
    devices(eCapture)
}

pub fn render_devices() -> Vec<(String, String)> {
    devices(eRender)
}

fn devices(direction: windows::Win32::Media::Audio::EDataFlow) -> Vec<(String, String)> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::System::Com::STGM_READ;
    let mut result = Vec::new();

    let com = init_com();
    unsafe {
        let Ok(enumerator) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return result };
        let Ok(collection) = enumerator.EnumAudioEndpoints(direction, DEVICE_STATE_ACTIVE) else { return result };
        for index in 0..collection.GetCount().unwrap_or(0) {
            let Ok(device) = collection.Item(index) else { continue };
            let id = device_id(&device);
            let name = device
                .OpenPropertyStore(STGM_READ)
                .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
                .map(|value| value.to_string())
                .unwrap_or_else(|_| "Dispositivo".into());
            result.push((id, name));
        }
    }
    if com {
        unsafe { windows::Win32::System::Com::CoUninitialize(); }
    }
    result
}

fn init_com() -> bool {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() }
}

pub fn current_default_mic_id() -> String {
    let com = init_com();
    let id = unsafe { default_mic().map(|d| device_id(&d)).unwrap_or_default() };
    if com {
        unsafe { windows::Win32::System::Com::CoUninitialize(); }
    }
    id
}

#[derive(Clone, Default)]
pub struct AudioBuf {
    pub start: i64,
    pub data: VecDeque<i16>,
}

impl AudioBuf {
    pub fn end(&self) -> i64 {
        self.start + (self.data.len() / 2) as i64
    }

    pub fn push_at(&mut self, pos: i64, samples: Option<&[i16]>, frames: usize) {
        if self.data.is_empty() { self.start = pos; }
        let end = self.end();
        let mut skip = 0usize;
        if pos > end + RATE / 100 {
            let gap = (pos - end) as usize;
            self.data.extend(std::iter::repeat_n(0, gap * 2));
        } else if pos < end - RATE / 50 {
            skip = ((end - pos) as usize).min(frames);
        }
        match samples {
            Some(data) => self.data.extend(data[skip * 2..].iter().copied()),
            None => self.data.extend(std::iter::repeat_n(0, (frames - skip) * 2)),
        }
    }

    pub fn trim_before(&mut self, frame: i64) {
        if frame > self.start {
            let n = ((frame - self.start) as usize).min(self.data.len() / 2);
            self.data.drain(..n * 2);
            self.start += n as i64;
        }
    }

    pub fn mix_into(&self, output: &mut [f32], from: i64, gain: f32) {
        let skip = (((self.start - from).max(0) * 2) as usize).min(output.len());
        let mut output = &mut output[skip..];
        let mut first = ((from - self.start).max(0) * 2) as usize;
        let (a, b) = self.data.as_slices();
        for part in [a, b] {
            let source = part.get(first..).unwrap_or(&[]);
            first = first.saturating_sub(part.len());
            let n = source.len().min(output.len());
            for (dst, &src) in output[..n].iter_mut().zip(source) {
                *dst += src as f32 * gain;
            }
            output = &mut std::mem::take(&mut output)[n..];
        }
    }
}

pub fn log_missing(name: &str, error: &anyhow::Error) {
    log::warn(&format!("audio {name}: {error}"));
}
