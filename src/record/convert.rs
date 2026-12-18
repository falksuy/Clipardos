use std::mem::ManuallyDrop;

use anyhow::Result;
use windows::core::Interface;
use windows::Win32::Foundation::{BOOL, RECT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::capture::Frame;
use super::clock::Timer;

#[allow(dead_code)]
pub struct Converter {
    src: ID3D11Texture2D,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    done: ID3D11Query,
    vctx: ID3D11VideoContext,
    processor: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,

    pool: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView, ID3D11Query)>,
    next: usize,
    last: Option<usize>,
    black: ID3D11Texture2D,
    timer: Timer,
}

impl Converter {

    pub fn new(device: &ID3D11Device, context: &ID3D11DeviceContext, frame: &Frame, w: u32, h: u32, fps: u32, pool_size: usize, crop: Option<RECT>) -> Result<Self> {
        unsafe {
            let vdev: ID3D11VideoDevice = device.cast()?;
            let vctx: ID3D11VideoContext = context.cast()?;
            let mut sd = D3D11_TEXTURE2D_DESC::default();
            frame.texture.GetDesc(&mut sd);
            let rate = DXGI_RATIONAL { Numerator: fps.max(1), Denominator: 1 };
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: sd.Width,
                InputHeight: sd.Height,
                OutputFrameRate: rate,
                OutputWidth: w,
                OutputHeight: h,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let enumerator = vdev.CreateVideoProcessorEnumerator(&content)?;
            let processor = vdev.CreateVideoProcessor(&enumerator, 0)?;
            let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                },
            };
            let mut input = None;
            vdev.CreateVideoProcessorInputView(&frame.texture, &enumerator, &input_desc, Some(&mut input))?;
            let output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut pool = Vec::with_capacity(pool_size.max(2));
            for _ in 0..pool_size.max(2) {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut texture = None;
                device.CreateTexture2D(&desc, None, Some(&mut texture))?;
                let texture = texture.unwrap();
                let mut view = None;
                vdev.CreateVideoProcessorOutputView(&texture, &enumerator, &output_desc, Some(&mut view))?;
                let mut query = None;
                device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut query))?;
                let query = query.unwrap();

                context.End(&query);
                pool.push((texture, view.unwrap(), query));
            }
            context.Flush();
            if let Ok(v1) = vctx.cast::<ID3D11VideoContext1>() {
                v1.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
                v1.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            }
            vctx.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            if let Some(crop) = crop {
                vctx.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&crop));
            }
            let quarter = frame.rotation.0.saturating_sub(1);
            if quarter > 0 {
                vctx.VideoProcessorSetStreamRotation(&processor, 0, true, D3D11_VIDEO_PROCESSOR_ROTATION(quarter));
            }
            let (sw, sh) = frame.shape;
            let scale = (w as f64 / sw as f64).min(h as f64 / sh as f64);
            let dw = ((sw as f64 * scale).round() as i32) & !1;
            let dh = ((sh as f64 * scale).round() as i32) & !1;
            let x = ((w as i32 - dw) / 2) & !1;
            let y = ((h as i32 - dh) / 2) & !1;
            let dest = RECT { left: x, top: y, right: x + dw, bottom: y + dh };
            vctx.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dest));
            let black_color = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 },
                },
            };
            vctx.VideoProcessorSetOutputBackgroundColor(&processor, false, &black_color);
            let (bw, bh) = (w as usize, h as usize);
            let mut pixels = vec![16u8; bw * bh];
            pixels.resize(bw * bh * 3 / 2, 128);
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr() as *const _,
                SysMemPitch: w,
                SysMemSlicePitch: 0,
            };
            let black_desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut black = None;
            device.CreateTexture2D(&black_desc, Some(&init), Some(&mut black))?;
            let mut done = None;
            device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut done))?;
            Ok(Self {
                src: frame.texture.clone(),
                device: device.clone(),
                context: context.clone(),
                done: done.unwrap(),
                vctx,
                processor,
                input: input.unwrap(),
                pool,
                next: 0,
                last: None,
                black: black.unwrap(),
                timer: Timer::new(),
            })
        }
    }

    pub fn is_for(&self, frame: &Frame) -> bool {
        self.src == frame.texture
    }

    pub fn black(&self) -> ID3D11Texture2D {
        self.black.clone()
    }

    pub fn convert(&mut self, refresh: bool) -> Result<ID3D11Texture2D> {
        if !refresh {
            if let Some(prev) = self.last {
                return Ok(self.pool[prev].0.clone());
            }
        }
        let slot = self.next;
        self.next = (slot + 1) % self.pool.len();
        let (texture, view, query) = &self.pool[slot];

        wait(&self.context, query, &self.timer);
        unsafe {
            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(self.input.clone())),
                ..Default::default()
            }];
            let result = self.vctx.VideoProcessorBlt(&self.processor, view, 0, &streams);
            ManuallyDrop::drop(&mut streams[0].pInputSurface);
            result?;

            self.context.End(query);
            self.context.Flush();
        }
        self.last = Some(slot);
        Ok(texture.clone())
    }
}

fn wait(context: &ID3D11DeviceContext, query: &ID3D11Query, timer: &Timer) {
    unsafe {
        let size = std::mem::size_of::<BOOL>() as u32;
        for step in 0..200 {
            let mut ready = BOOL(0);
            let ok = context
                .GetData(query, Some(&mut ready as *mut BOOL as *mut _), size, D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32)
                .is_ok();
            if ok && ready.as_bool() {
                return;
            }
            if step == 0 {
                context.Flush();
            }
            timer.sleep(5_000);
        }
    }
}
