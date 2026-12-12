use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;

use anyhow::{anyhow, bail, Result};
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Media::MediaFoundation::*;

use super::frame::{Frame, Placed};

const BLACK: D3D11_VIDEO_COLOR =
    D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { YCbCr: D3D11_VIDEO_COLOR_YCbCrA { Y: 16.0 / 255.0, Cb: 0.5, Cr: 0.5, A: 1.0 } } };

pub(super) struct Vp {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,

    inputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,

    blank: ID3D11Texture2D,

    caps: u32,
    in_size: (u32, u32),
    out_size: (u32, u32),
}

impl Vp {
    pub(super) unsafe fn new(manager: &IMFDXGIDeviceManager, in_size: (u32, u32), out_size: (u32, u32), streams: u32) -> Result<Vp> {
        let device = device_of(manager)?;
        let context = device.GetImmediateContext()?;
        let video_device: ID3D11VideoDevice = device.cast()?;
        let video: ID3D11VideoContext = context.cast()?;
        let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: in_size.0,
            InputHeight: in_size.1,
            OutputFrameRate: rate,
            OutputWidth: out_size.0,
            OutputHeight: out_size.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let enumerator = video_device.CreateVideoProcessorEnumerator(&desc)?;
        let mut caps = D3D11_VIDEO_PROCESSOR_CAPS::default();
        enumerator.GetVideoProcessorCaps(&mut caps)?;

        if streams > 1 && (caps.MaxInputStreams < streams || caps.FeatureCaps & D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ALPHA_STREAM.0 as u32 == 0) {
            bail!("el procesador de video de esta placa no funde dos imágenes");
        }
        let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;
        let view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut inputs = Vec::new();
        for stream in 0..streams {
            let texture = nv12_texture(&device, in_size.0, in_size.1, None)?;
            let mut view = None;
            video_device.CreateVideoProcessorInputView(&texture, &enumerator, &view_desc, Some(&mut view))?;
            inputs.push((texture, view.ok_or_else(|| anyhow!("sin vista de entrada"))?));
            video.VideoProcessorSetStreamFrameFormat(&processor, stream, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            video.VideoProcessorSetStreamAutoProcessingMode(&processor, stream, false);
        }

        if let Ok(video1) = video.cast::<ID3D11VideoContext1>() {
            for stream in 0..streams {
                video1.VideoProcessorSetStreamColorSpace1(&processor, stream, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            }
            video1.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
        }

        video.VideoProcessorSetOutputBackgroundColor(&processor, true, &BLACK);
        let blank = nv12_texture(&device, out_size.0, out_size.1, Some(&black_pixels(out_size.0, out_size.1)))?;
        Ok(Vp { device, context, video_device, video, enumerator, processor, inputs, blank, caps: caps.FeatureCaps, in_size, out_size })
    }

    pub(super) unsafe fn load(&self, stream: usize, sample: &IMFSample) -> Result<()> {
        let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
        let mut texture: Option<ID3D11Texture2D> = None;
        buffer.GetResource(&ID3D11Texture2D::IID, &mut texture as *mut _ as *mut *mut c_void)?;
        let texture = texture.ok_or_else(|| anyhow!("cuadro sin textura"))?;

        let (width, height) = self.in_size;
        let area = D3D11_BOX { left: 0, top: 0, front: 0, right: width, bottom: height, back: 1 };
        let source = buffer.GetSubresourceIndex()?;
        self.context.CopySubresourceRegion(&self.inputs[stream].0, 0, 0, 0, 0, &texture, source, Some(&area));
        Ok(())
    }

    pub(super) unsafe fn render(&self) -> Result<IMFSample> {
        let target = nv12_texture(&self.device, self.out_size.0, self.out_size.1, None)?;
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let mut view = None;
        self.video_device.CreateVideoProcessorOutputView(&target, &self.enumerator, &desc, Some(&mut view))?;
        let view = view.ok_or_else(|| anyhow!("sin vista de salida"))?;
        let mut streams: Vec<D3D11_VIDEO_PROCESSOR_STREAM> = self
            .inputs
            .iter()
            .map(|(_, input)| D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: ManuallyDrop::new(Some(input.clone())), ..Default::default() })
            .collect();
        let result = self.video.VideoProcessorBlt(&self.processor, &view, 0, &streams);

        for stream in &mut streams {
            ManuallyDrop::drop(&mut stream.pInputSurface);
        }
        result?;
        texture_sample(&target)
    }

    pub(super) unsafe fn blend(&self, under: &IMFSample, top: &IMFSample, alpha: f32) -> Result<IMFSample> {
        self.load(0, under)?;
        self.load(1, top)?;
        self.video.VideoProcessorSetStreamAlpha(&self.processor, 1, true, alpha);
        self.render()
    }

    pub(super) unsafe fn place(&self, sample: &IMFSample, place: &Placed, frame: &Frame) -> Result<IMFSample> {
        let turns = frame.turns % 4;
        if turns != 0 && self.caps & D3D11_VIDEO_PROCESSOR_FEATURE_CAPS_ROTATION.0 as u32 == 0 {
            bail!("esta placa no puede girar la imagen");
        }
        self.load(0, sample)?;
        let (width, height) = (self.in_size.0 as f32, self.in_size.1 as f32);
        let source = pixel_rect(place.src_rect(), (width, height));
        let target = pixel_rect(place.dst, (1.0, 1.0));
        self.video.VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&source));
        self.video.VideoProcessorSetStreamDestRect(&self.processor, 0, true, Some(&target));

        let turns = if frame.flip { (4 - turns) % 4 } else { turns };
        let rotation = [D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY, D3D11_VIDEO_PROCESSOR_ROTATION_90, D3D11_VIDEO_PROCESSOR_ROTATION_180, D3D11_VIDEO_PROCESSOR_ROTATION_270];
        self.video.VideoProcessorSetStreamRotation(&self.processor, 0, turns != 0, rotation[turns as usize]);
        if let Ok(video1) = self.video.cast::<ID3D11VideoContext1>() {
            video1.VideoProcessorSetStreamMirror(&self.processor, 0, frame.flip, frame.flip, false);
        } else if frame.flip {
            bail!("esta placa no puede espejar la imagen");
        }
        self.render()
    }

    pub(super) unsafe fn black(&self) -> Result<IMFSample> {
        texture_sample(&self.blank)
    }
}

unsafe fn device_of(manager: &IMFDXGIDeviceManager) -> Result<ID3D11Device> {
    let handle = manager.OpenDeviceHandle()?;
    let mut device: Option<ID3D11Device> = None;
    let got = manager.GetVideoService(handle, &ID3D11Device::IID, &mut device as *mut _ as *mut *mut c_void);
    let _ = manager.CloseDeviceHandle(handle);
    got?;
    device.ok_or_else(|| anyhow!("Media Foundation no dio el dispositivo de la placa"))
}

pub(super) unsafe fn processor<'a>(
    cache: &'a mut HashMap<(u32, u32), Vp>,
    manager: &IMFDXGIDeviceManager,
    in_size: (u32, u32),
    out_size: (u32, u32),
    streams: u32,
) -> Result<&'a Vp> {
    let entry = cache.entry(in_size);
    match entry {
        std::collections::hash_map::Entry::Occupied(ready) => Ok(ready.into_mut()),
        std::collections::hash_map::Entry::Vacant(free) => Ok(free.insert(Vp::new(manager, in_size, out_size, streams)?)),
    }
}

fn pixel_rect(rect: [f32; 4], (width, height): (f32, f32)) -> RECT {
    RECT {
        left: (rect[0] * width).round() as i32,
        top: (rect[1] * height).round() as i32,
        right: (rect[2] * width).round() as i32,
        bottom: (rect[3] * height).round() as i32,
    }
}

unsafe fn nv12_texture(device: &ID3D11Device, width: u32, height: u32, init: Option<&[u8]>) -> Result<ID3D11Texture2D> {
    let mut desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let data = init.map(|pixels| D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr() as *const _, SysMemPitch: width, SysMemSlicePitch: 0 });
    let data = data.as_ref().map(|d| d as *const _);
    let mut texture = None;
    if device.CreateTexture2D(&desc, data, Some(&mut texture)).is_err() {

        desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
        device.CreateTexture2D(&desc, data, Some(&mut texture))?;
    }
    texture.ok_or_else(|| anyhow!("sin textura"))
}

unsafe fn texture_sample(texture: &ID3D11Texture2D) -> Result<IMFSample> {
    let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
    if let Ok(len) = buffer.cast::<IMF2DBuffer>().and_then(|b| b.GetContiguousLength()) {
        let _ = buffer.SetCurrentLength(len);
    }
    let sample = MFCreateSample()?;
    sample.AddBuffer(&buffer)?;
    Ok(sample)
}

pub(super) unsafe fn alias_sample(sample: &IMFSample) -> Result<IMFSample> {
    let copy = MFCreateSample()?;
    copy.AddBuffer(&sample.GetBufferByIndex(0)?)?;
    Ok(copy)
}

pub(super) fn black_pixels(width: u32, height: u32) -> Vec<u8> {
    let luma = (width * height) as usize;
    let mut pixels = vec![16u8; luma];
    pixels.resize(luma * 3 / 2, 128);
    pixels
}

pub(super) fn blend_pixels(under: &mut [u8], top: &[u8], alpha: f32) {
    let weight = (alpha.clamp(0.0, 1.0) * 256.0) as u32;
    for (bottom, above) in under.iter_mut().zip(top) {
        *bottom = ((*bottom as u32 * (256 - weight) + *above as u32 * weight) >> 8) as u8;
    }
}

pub(super) fn canvas_pixels(src: &[u8], src_size: (u32, u32), place: &Placed, canvas: (u32, u32), out: &mut Vec<u8>) {
    let (sw, sh) = (src_size.0 as usize, src_size.1 as usize);
    let (tw, th) = (canvas.0 as usize, canvas.1 as usize);
    out.clear();
    out.extend_from_slice(&black_pixels(canvas.0, canvas.1));

    let [left, top, right, bottom] = place.dst;
    let (x0, y0) = (left.round().max(0.0) as usize, top.round().max(0.0) as usize);
    let (x1, y1) = ((right.round() as usize).min(tw), (bottom.round() as usize).min(th));

    let point = |x: f32, y: f32| {
        let [u, v] = place.uv_at((x - left) / (right - left), (y - top) / (bottom - top));
        (((u * sw as f32) as usize).min(sw - 1), ((v * sh as f32) as usize).min(sh - 1))
    };

    for y in y0..y1 {
        let row = y * tw;
        for x in x0..x1 {
            let (sx, sy) = point(x as f32 + 0.5, y as f32 + 0.5);
            out[row + x] = src[sy * sw + sx];
        }
    }

    for y in y0 / 2..(y1.div_ceil(2)).min(th / 2) {
        for x in x0 / 2..(x1.div_ceil(2)).min(tw / 2) {
            let (sx, sy) = point(x as f32 * 2.0 + 1.0, y as f32 * 2.0 + 1.0);
            let from = sw * sh + sy / 2 * sw + sx / 2 * 2;
            let to = tw * th + y * tw + x * 2;
            out[to] = src[from];
            out[to + 1] = src[from + 1];
        }
    }
}

pub(super) unsafe fn read_pixels(sample: &IMFSample, width: u32, height: u32, alloc_height: u32, stride: i32, out: &mut Vec<u8>) -> Result<()> {
    let (wide, tall) = (width as usize, height as usize);
    let buffer = sample.ConvertToContiguousBuffer()?;
    out.clear();
    out.resize(wide * tall * 3 / 2, 0);

    let planes = |base: *const u8, pitch: usize, rows: usize, out: &mut [u8]| {
        for y in 0..tall {
            std::ptr::copy_nonoverlapping(base.add(y * pitch), out[y * wide..].as_mut_ptr(), wide);
        }
        let color = base.add(pitch * rows);
        for y in 0..tall / 2 {
            std::ptr::copy_nonoverlapping(color.add(y * pitch), out[wide * tall + y * wide..].as_mut_ptr(), wide);
        }
    };

    if let Ok(two_d) = buffer.cast::<IMF2DBuffer2>() {
        let (mut data, mut pitch, mut start, mut len) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
        two_d.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut data, &mut pitch, &mut start, &mut len)?;
        let step = pitch.unsigned_abs() as usize;

        let used = (len as usize).saturating_sub(data.offset_from(start) as usize);
        let rows = (used / step.max(1) * 2 / 3).max(tall);
        planes(data, step, rows, out);
        two_d.Unlock2D()?;
    } else if let Ok(two_d) = buffer.cast::<IMF2DBuffer>() {
        let (mut data, mut pitch) = (std::ptr::null_mut(), 0i32);
        two_d.Lock2D(&mut data, &mut pitch)?;
        planes(data, pitch.unsigned_abs() as usize, alloc_height as usize, out);
        two_d.Unlock2D()?;
    } else {
        let (mut data, mut len) = (std::ptr::null_mut(), 0u32);
        buffer.Lock(&mut data, None, Some(&mut len))?;
        let pitch = (stride.unsigned_abs() as usize).max(wide);
        let rows = (len as usize / pitch * 2 / 3).max(tall);
        planes(data, pitch, rows, out);
        buffer.Unlock()?;
    }
    Ok(())
}

pub(super) unsafe fn memory_sample(pixels: &[u8]) -> Result<IMFSample> {
    let buffer = MFCreateMemoryBuffer(pixels.len() as u32)?;
    let mut target = std::ptr::null_mut();
    buffer.Lock(&mut target, None, None)?;
    std::ptr::copy_nonoverlapping(pixels.as_ptr(), target, pixels.len());
    buffer.Unlock()?;
    buffer.SetCurrentLength(pixels.len() as u32)?;
    let sample = MFCreateSample()?;
    sample.AddBuffer(&buffer)?;
    Ok(sample)
}
