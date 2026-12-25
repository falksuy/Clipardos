use std::mem::ManuallyDrop;
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use windows::core::{Interface, VARIANT};
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

use crate::config::{Config, EncoderChoice, RateControl};
use crate::log;

#[derive(Clone)]
pub struct Packet {
    pub data: Arc<[u8]>,
    pub pts: i64,
    pub key: bool,
}

pub struct Encoder {
    mft: IMFTransform,
    api: Option<ICodecAPI>,
    events: Option<IMFMediaEventGenerator>,
    _manager: Option<IMFDXGIDeviceManager>,
    provides_samples: bool,
    output_size: u32,
    next_key: i64,
    last_key: i64,
    sequence_header: Option<Vec<u8>>,
    software: bool,
    device: Option<ID3D11Device>,
    context: Option<ID3D11DeviceContext>,
    staging: Option<ID3D11Texture2D>,
    staging_size: (u32, u32),
    pub pending_input: u32,
    pub name: String,
}

impl Encoder {
    pub fn new(device: &ID3D11Device, luid: LUID, width: u32, height: u32, fps: u32, bitrate: u32, config: &Config) -> Result<Self> {
        unsafe {
            let (mft, name, software) = match config.encoder {
                EncoderChoice::X264 => {
                    let (mft, name) = find_software_encoder()?;
                    (mft, name, true)
                }
                EncoderChoice::Auto => match find_hardware_encoder(luid, EncoderChoice::Auto) {
                    Ok((mft, name)) => (mft, name, false),
                    Err(error) => {
                        log::warn(&format!("sin codificador por hardware ({error}); se usa software"));
                        let (mft, name) = find_software_encoder()?;
                        (mft, name, true)
                    }
                },
                choice => match find_hardware_encoder(luid, choice) {
                    Ok((mft, name)) => (mft, name, false),
                    Err(error) => {
                        log::warn(&format!("codificador elegido no disponible ({error}); se usa software"));
                        let (mft, name) = find_software_encoder()?;
                        (mft, name, true)
                    }
                },
            };
            let attrs = mft.GetAttributes()?;
            let is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
            let software = software || !is_async;
            if is_async {
                attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            }
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            let mut manager = None;
            if !software {
                let mut token = 0u32;
                let mut created = None;
                MFCreateDXGIDeviceManager(&mut token, &mut created)?;
                let created = created.ok_or_else(|| anyhow!("sin gestor DXGI"))?;
                created.ResetDevice(device, token)?;
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, created.as_raw() as usize)?;
                manager = Some(created);
            }
            let api = mft.cast::<ICodecAPI>().ok();
            if let Some(api) = &api {
                let target = bitrate;
                let max = peak_bitrate(bitrate, config.rate_control);
                let mode = if config.rate_control == RateControl::Cbr {
                    eAVEncCommonRateControlMode_CBR
                } else {
                    eAVEncCommonRateControlMode_UnconstrainedVBR
                };
                let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(mode.0 as u32));
                let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(target.max(1)));
                let _ = api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(max.max(1)));
                let _ = api.SetValue(&CODECAPI_AVEncCommonBufferSize, &VARIANT::from(max.max(1)));
                if config.rate_control == RateControl::Cbr {
                    let _ = api.SetValue(&CODECAPI_AVEncCommonMinBitRate, &VARIANT::from(target.max(1)));
                }
                let quality = (100i64 - config.cq as i64 * 2).clamp(10, 95) as u32;
                let _ = api.SetValue(&CODECAPI_AVEncCommonQuality, &VARIANT::from(quality));
                let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(fps.max(1) * config.keyframe_seconds.clamp(1, 10)));
                let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
                let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            }
            let output_type = MFCreateMediaType()?;
            output_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            output_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            common_video_type(&output_type, width, height, fps)?;
            output_type.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            mft.SetOutputType(0, &output_type, 0)?;
            let input_type = MFCreateMediaType()?;
            input_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            common_video_type(&input_type, width, height, fps)?;
            mft.SetInputType(0, &input_type, 0)?;
            let info = mft.GetOutputStreamInfo(0)?;
            let provides = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
                != 0;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let events: Option<IMFMediaEventGenerator> = if software { None } else { mft.cast().ok() };
            Ok(Self {
                mft,
                api,
                events,
                _manager: manager,
                provides_samples: provides,
                output_size: info.cbSize.max(4 * 1024 * 1024),
                next_key: 0,
                last_key: 0,
                sequence_header: None,
                software,
                device: software.then(|| device.clone()),
                context: software.then(|| device.GetImmediateContext().ok()).flatten(),
                staging: None,
                staging_size: (0, 0),
                pending_input: if software { 1 } else { 0 },
                name,
            })
        }
    }

    pub fn poll(&mut self, output: &mut Vec<Packet>) -> Result<()> {
        if self.software {
            loop {
                let before = output.len();
                self.pull(output)?;
                if output.len() == before {
                    break;
                }
            }
            return Ok(());
        }
        let Some(events) = self.events.clone() else { return Ok(()) };
        loop {
            let event = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                Err(e) => return Err(e.into()),
            };
            let kind = unsafe { event.GetType()? };
            if kind == METransformNeedInput.0 as u32 {
                self.pending_input += 1;
            } else if kind == METransformHaveOutput.0 as u32 {
                self.pull(output)?;
            }
        }
        Ok(())
    }

    fn pull(&mut self, output: &mut Vec<Packet>) -> Result<()> {
        unsafe {
            let own = if self.provides_samples {
                None
            } else {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(self.output_size)?)?;
                Some(sample)
            };
            let mut buffer = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(own),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let result = self.mft.ProcessOutput(0, &mut buffer, &mut status);
            let sample = ManuallyDrop::take(&mut buffer[0].pSample);
            drop(ManuallyDrop::take(&mut buffer[0].pEvents));
            match result {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    if let Ok(t) = self.mft.GetOutputAvailableType(0, 0) {
                        let _ = self.mft.SetOutputType(0, &t, 0);
                    }
                    return Ok(());
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) => return Err(e.into()),
            }
            let Some(sample) = sample else { return Ok(()) };
            let pts = sample.GetSampleTime().unwrap_or(0);
            let clean = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let data: Arc<[u8]> = crate::mf::sample_bytes(&sample)?.into();
            let key = if is_annex_b(&data) { has_idr(&data) } else { clean };
            if key {
                self.last_key = pts;
                if let Some(header) = parameter_sets(&data) {
                    if !header.is_empty() {
                        self.sequence_header = Some(header);
                    }
                }
            }
            output.push(Packet { data, pts, key });
        }
        Ok(())
    }

    pub fn force_keyframe(&mut self) {
        unsafe {
            if let Some(api) = &self.api {
                let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
            }
        }
    }

    pub fn feed(&mut self, texture: &ID3D11Texture2D, pts: i64, duration: i64) -> Result<()> {
        unsafe {
            if pts >= self.next_key && pts - self.last_key > 15_000_000 {
                self.next_key = pts + 10_000_000;
                if let Some(api) = &self.api {
                    let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
                }
            }
            let sample = if self.software {
                let data = self.download(texture)?;
                crate::mf::sample(&data, pts, duration)?
            } else {
                let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
                if let Ok(buffer2d) = buffer.cast::<IMF2DBuffer>() {
                    if let Ok(len) = buffer2d.GetContiguousLength() {
                        let _ = buffer.SetCurrentLength(len);
                    }
                }
                let sample = MFCreateSample()?;
                sample.AddBuffer(&buffer)?;
                sample.SetSampleTime(pts)?;
                sample.SetSampleDuration(duration)?;
                sample
            };
            self.mft.ProcessInput(0, &sample, 0)?;
            self.pending_input = if self.software { 1 } else { self.pending_input.saturating_sub(1) };
        }
        Ok(())
    }

    fn download(&mut self, texture: &ID3D11Texture2D) -> Result<Vec<u8>> {
        let (Some(device), Some(context)) = (&self.device, &self.context) else {
            bail!("sin dispositivo para descargar el cuadro");
        };
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if self.staging.is_none() || self.staging_size != (desc.Width, desc.Height) {
                let staging_desc = D3D11_TEXTURE2D_DESC {
                    Width: desc.Width,
                    Height: desc.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut staging = None;
                device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
                self.staging = staging;
                self.staging_size = (desc.Width, desc.Height);
            }
            let staging = self.staging.as_ref().ok_or_else(|| anyhow!("sin textura temporal"))?;
            context.CopyResource(staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let width = desc.Width as usize;
            let height = desc.Height as usize;
            let pitch = mapped.RowPitch as usize;
            let source = mapped.pData as *const u8;
            let mut data = vec![0u8; width * height * 3 / 2];
            for row in 0..height {
                std::ptr::copy_nonoverlapping(source.add(row * pitch), data.as_mut_ptr().add(row * width), width);
            }
            for row in 0..height / 2 {
                std::ptr::copy_nonoverlapping(source.add((height + row) * pitch), data.as_mut_ptr().add((height + row) * width), width);
            }
            context.Unmap(staging, 0);
            Ok(data)
        }
    }

    pub fn media_type_blob(&self) -> Option<Vec<u8>> {
        unsafe {
            let source = self.mft.GetOutputCurrentType(0).ok()?;
            let copy = MFCreateMediaType().ok()?;
            source.CopyAllItems(&copy).ok()?;
            if let Some(header) = &self.sequence_header {
                let _ = copy.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, header);
            }
            let size = MFGetAttributesAsBlobSize(&copy).ok()?;
            let mut data = vec![0u8; size as usize];
            MFGetAttributesAsBlob(&copy, &mut data).ok()?;
            Some(data)
        }
    }

}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(shutdown) = self.mft.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

unsafe fn common_video_type(t: &IMFMediaType, w: u32, h: u32, fps: u32) -> Result<()> {
    t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
    t.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
    let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
    let _ = t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
    let _ = t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
    Ok(())
}

unsafe fn find_hardware_encoder(luid: LUID, choice: EncoderChoice) -> Result<(IMFTransform, String)> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let mut attrs = None;
    MFCreateAttributes(&mut attrs, 1)?;
    let attrs = attrs.ok_or_else(|| anyhow!("sin atributos"))?;
    let luid_bytes = std::slice::from_raw_parts(&luid as *const LUID as *const u8, std::mem::size_of::<LUID>());
    attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, luid_bytes)?;
    let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    MFTEnum2(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
        Some(&input),
        Some(&output),
        &attrs,
        &mut ptr,
        &mut count,
    )?;
    let activates = take_activates(ptr, count);
    let preferred: Vec<&IMFActivate> = activates.iter().filter(|activate| matches_choice(choice, &activate_name(activate))).collect();
    if preferred.is_empty() {
        bail!("la GPU no tiene el codificador H.264 elegido");
    }
    for activate in preferred {
        let name = activate_name(activate);
        match activate.ActivateObject::<IMFTransform>() {
            Ok(transform) => return Ok((transform, name)),
            Err(e) => log::warn(&format!("no se pudo activar {name}: {e}")),
        }
    }
    bail!("no se pudo activar ningún codificador por hardware")
}

unsafe fn find_software_encoder() -> Result<(IMFTransform, String)> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    MFTEnum2(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
        Some(&input),
        Some(&output),
        None,
        &mut ptr,
        &mut count,
    )?;
    let activates = take_activates(ptr, count);
    for activate in &activates {
        let name = activate_name(activate);
        match activate.ActivateObject::<IMFTransform>() {
            Ok(transform) => return Ok((transform, format!("{name} (software)"))),
            Err(e) => log::warn(&format!("no se pudo activar {name}: {e}")),
        }
    }
    bail!("Windows no tiene un codificador H.264 por software disponible")
}

unsafe fn take_activates(ptr: *mut Option<IMFActivate>, count: u32) -> Vec<IMFActivate> {
    if ptr.is_null() {
        return Vec::new();
    }
    let slice = std::slice::from_raw_parts_mut(ptr, count as usize);
    let result = slice.iter_mut().filter_map(|a| a.take()).collect();
    CoTaskMemFree(Some(ptr as *const _));
    result
}

fn matches_choice(choice: EncoderChoice, name: &str) -> bool {
    match choice {
        EncoderChoice::Nvenc => name.contains("NVIDIA"),
        EncoderChoice::Amf => name.contains("AMD"),
        EncoderChoice::Qsv => name.contains("Intel"),
        _ => true,
    }
}

unsafe fn activate_name(activate: &IMFActivate) -> String {
    let mut ptr = windows::core::PWSTR::null();
    let mut len = 0u32;
    if activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut ptr, &mut len).is_ok() {
        let name = ptr.to_string().unwrap_or_else(|_| "codificador".into());
        CoTaskMemFree(Some(ptr.0 as *const _));
        name
    } else {
        "codificador".into()
    }
}

fn is_annex_b(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

fn for_each_nal(data: &[u8], mut f: impl FnMut(&[u8]) -> bool) {
    let mut index = 0;
    let mut current: Option<usize> = None;
    while index + 3 <= data.len() {
        if data[index] == 0 && data[index + 1] == 0 && data[index + 2] == 1 {
            if let Some(start) = current {
                let mut end = index;
                while end > start && data[end - 1] == 0 {
                    end -= 1;
                }
                if end > start && !f(&data[start..end]) {
                    return;
                }
            }
            current = Some(index + 3);
            index += 3;
        } else {
            index += 1;
        }
    }
    if let Some(start) = current {
        let mut end = data.len();
        while end > start && data[end - 1] == 0 {
            end -= 1;
        }
        if end > start {
            let _ = f(&data[start..end]);
        }
    }
}

fn has_idr(data: &[u8]) -> bool {
    let mut found = false;
    for_each_nal(data, |n| {
        if !n.is_empty() && n[0] & 0x1f == 5 {
            found = true;
            false
        } else {
            true
        }
    });
    found
}

fn parameter_sets(data: &[u8]) -> Option<Vec<u8>> {
    let mut result = Vec::new();
    for_each_nal(data, |nal| {
        if !nal.is_empty() && matches!(nal[0] & 0x1f, 7 | 8) {
            result.extend_from_slice(&[0, 0, 0, 1]);
            result.extend_from_slice(nal);
        }
        true
    });
    Some(result)
}

fn peak_bitrate(bitrate: u32, rate_control: RateControl) -> u32 {
    if rate_control == RateControl::Cbr {
        bitrate
    } else {
        (bitrate.saturating_mul(3) / 2).min(300_000_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_bitrate_respects_cbr_and_caps_vbr() {
        assert_eq!(peak_bitrate(16_000_000, RateControl::Cbr), 16_000_000);
        assert_eq!(peak_bitrate(16_000_000, RateControl::Vbr), 24_000_000);
        assert_eq!(peak_bitrate(250_000_000, RateControl::Vbr), 300_000_000);
    }

    #[test]
    fn detects_idr_and_extracts_sps_pps_without_allocation_mismatch() {
        let stream = [
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f,
            0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80,
            0, 0, 1, 0x65, 0x88, 0x84,
        ];
        assert!(has_idr(&stream));
        assert!(!has_idr(&[0, 0, 0, 1, 0x41, 0x9a]));
        assert_eq!(
            parameter_sets(&stream).unwrap(),
            vec![0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f, 0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80]
        );
    }
}
