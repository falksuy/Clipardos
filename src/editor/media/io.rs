use std::path::Path;

use anyhow::{anyhow, Result};
use windows::core::{Interface, HSTRING, GUID, PROPVARIANT};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Media::MediaFoundation::*;

pub const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
pub const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
pub const ANY: u32 = MF_SOURCE_READER_ANY_STREAM.0 as u32;
pub const SOURCE: u32 = MF_SOURCE_READER_MEDIASOURCE.0 as u32;
pub const EOS: u32 = MF_SOURCE_READERF_ENDOFSTREAM.0 as u32;

pub unsafe fn open_reader(path: &Path, processing: bool, gpu: Option<&IMFDXGIDeviceManager>, eager: bool) -> Result<IMFSourceReader> {
    let mut created = None;
    MFCreateAttributes(&mut created, 4)?;
    let attrs = created.ok_or_else(|| anyhow!("Media Foundation no dio atributos"))?;
    if processing {
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
    }
    if eager {
        attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;
    }
    if let Some(mgr) = gpu {
        attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, mgr)?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
    }
    Ok(MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &attrs)?)
}

pub unsafe fn gpu_manager() -> Result<IMFDXGIDeviceManager> {
    let mut made = None;
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&mut made),
        None,
        None,
    )?;
    let device = made.ok_or_else(|| anyhow!("no se pudo abrir la placa de video"))?;

    if let Ok(multithread) = device.cast::<ID3D11Multithread>() {
        let _ = multithread.SetMultithreadProtected(true);
    }
    let (mut token, mut manager) = (0u32, None);
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager = manager.ok_or_else(|| anyhow!("Media Foundation no dio el administrador de la placa"))?;
    manager.ResetDevice(&device, token)?;
    Ok(manager)
}

pub unsafe fn jump_to(source: &IMFSourceReader, t: i64) -> Result<()> {
    source.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(t.max(0)))?;
    Ok(())
}

pub fn pack(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

pub(crate) fn split(pair: u64) -> (u32, u32) {
    ((pair >> 32) as u32, pair as u32)
}
