use anyhow::Result;
use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVE_FORMAT_PCM};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

pub const RATE: i64 = 48_000;
pub const FRAME_BYTES: usize = 4;

pub const WAVE_FORMAT: WAVEFORMATEX = WAVEFORMATEX {
    wFormatTag: WAVE_FORMAT_PCM as u16,
    nChannels: 2,
    nSamplesPerSec: RATE as u32,
    nAvgBytesPerSec: RATE as u32 * FRAME_BYTES as u32,
    nBlockAlign: FRAME_BYTES as u16,
    wBitsPerSample: 16,
    cbSize: 0,
};

pub const fn frames_at(t: i64) -> i64 { t * RATE / 10_000_000 }
pub const fn time_of(frames: i64) -> i64 { frames * 10_000_000 / RATE }

pub fn soft_limit(sample: f32) -> i16 {
    const MAX: f32 = i16::MAX as f32;
    const KNEE: f32 = MAX * 0.95;
    let level = sample.abs();
    if level <= KNEE {
        return sample.round().clamp(i16::MIN as f32, MAX) as i16;
    }
    let over = ((level - KNEE) / (MAX - KNEE)).max(0.0);
    let limited = KNEE + (MAX - KNEE) * (1.0 - (-over * 4.0).exp());
    (limited.min(MAX) * sample.signum()) as i16
}

pub struct Mf {
    com: bool,
}

impl Mf {
    pub fn init() -> Self {
        unsafe {
            let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
            Self { com }
        }
    }
}

impl Drop for Mf {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            if self.com { CoUninitialize(); }
        }
    }
}

pub unsafe fn pcm_type() -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
    t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
    t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
    t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
    t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
    t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, FRAME_BYTES as u32)?;
    t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE as u32 * FRAME_BYTES as u32)?;
    t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
    Ok(t)
}

pub unsafe fn aac_type() -> Result<IMFMediaType> {
    aac_type_bitrate(192)
}

pub unsafe fn aac_type_bitrate(bitrate_kbps: u32) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
    t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
    t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
    t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
    t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
    t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate_kbps.clamp(64, 320) * 1000 / 8)?;
    Ok(t)
}

pub unsafe fn sample(data: &[u8], time: i64, duration: i64) -> Result<IMFSample> {
    let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
    let mut ptr = std::ptr::null_mut();
    buffer.Lock(&mut ptr, None, None)?;
    std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
    buffer.Unlock()?;
    buffer.SetCurrentLength(data.len() as u32)?;
    let sample = MFCreateSample()?;
    sample.AddBuffer(&buffer)?;
    sample.SetSampleTime(time)?;
    sample.SetSampleDuration(duration)?;
    Ok(sample)
}

pub unsafe fn pcm_sample(pcm: &[u8], time: i64) -> Result<IMFSample> {
    sample(pcm, time, time_of((pcm.len() / FRAME_BYTES) as i64))
}

pub unsafe fn sample_bytes(sample: &IMFSample) -> Result<Vec<u8>> {
    let buffer = sample.ConvertToContiguousBuffer()?;
    let mut ptr = std::ptr::null_mut();
    let mut len = 0u32;
    buffer.Lock(&mut ptr, None, Some(&mut len))?;
    let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
    buffer.Unlock()?;
    Ok(data)
}
