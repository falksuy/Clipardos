use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use windows::core::{factory, IInspectable, Interface};
use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use super::capture::{Capture, Frame, ToneMapper};
use super::screen::Screen;
use crate::log;

pub struct Wgc {
    item: GraphicsCaptureItem,
    device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    context: ID3D11DeviceContext,
    owned: ID3D11Texture2D,
    mapper: Option<ToneMapper>,
    cursor: bool,
    white_nits: f32,

    hdr: bool,

    monitor: bool,
    closed: Arc<AtomicBool>,
    closed_token: Option<EventRegistrationToken>,
    pub view_changed: bool,
    pub size: (u32, u32),
    pub frame: Option<Frame>,
}

impl Wgc {
    pub fn new(capture: &Capture, window: Option<HWND>, screen: &Screen, cursor: bool) -> Result<Self> {
        unsafe {
            let item: GraphicsCaptureItem = if let Some(window) = window {
                let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
                interop.CreateForWindow(window)?
            } else {
                let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
                interop.CreateForMonitor(screen.handle)?
            };
            let size = item.Size()?;
            let width = size.Width.max(2) as u32;
            let height = size.Height.max(2) as u32;
            let dxgi: IDXGIDevice = capture.device.cast()?;
            let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?;
            let device: IDirect3DDevice = inspectable.cast()?;

            let hdr = capture.hdr();
            let formato = if hdr { DirectXPixelFormat::R16G16B16A16Float } else { DirectXPixelFormat::B8G8R8A8UIntNormalized };
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, formato, 3, SizeInt32 { Width: width as i32, Height: height as i32 })?;
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsCursorCaptureEnabled(cursor);
            let _ = session.SetIsBorderRequired(false);
            session.StartCapture()?;
            let owned = make_texture(&capture.device, width, height)?;
            let closed = Arc::new(AtomicBool::new(false));
            let closed_flag = closed.clone();
            let handler = TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                closed_flag.store(true, Ordering::Relaxed);
                Ok(())
            });
            let closed_token = item.Closed(&handler).ok();
            Ok(Self {
                item,
                device,
                pool,
                session,
                context: capture.context.clone(),
                owned,
                mapper: None,
                cursor,
                white_nits: capture.white_nits(),
                hdr,
                monitor: window.is_none(),
                closed,
                closed_token,
                view_changed: false,
                size: (width, height),
                frame: None,
            })
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    pub fn set_cursor(&mut self, cursor: bool) {
        if self.cursor == cursor {
            return;
        }
        self.cursor = cursor;
        let _ = self.session.SetIsCursorCaptureEnabled(cursor);
    }

    pub fn poll(&mut self) -> Result<bool> {
        let mut nuevo = false;
        unsafe {
            loop {
                let frame = match self.pool.TryGetNextFrame() {
                    Ok(frame) => frame,
                    Err(_) => return Ok(nuevo),
                };
                nuevo = true;
                let content = frame.ContentSize().unwrap_or(SizeInt32 { Width: self.size.0 as i32, Height: self.size.1 as i32 });
                let width = content.Width.max(2) as u32;
                let height = content.Height.max(2) as u32;
                if (width, height) != self.size {

                    if self.monitor { self.view_changed = true; }
                    self.size = (width, height);
                    self.owned = make_texture(&self.context_device()?, width, height)?;
                    self.mapper = None;
                }
                let surface = frame.Surface()?;
                let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
                let texture: ID3D11Texture2D = access.GetInterface()?;
                if self.hdr {
                    self.tonemap(&texture)?;
                } else {
                    self.context.CopyResource(&self.owned, &texture);
                    self.frame = Some(Frame { texture: self.owned.clone(), rotation: DXGI_MODE_ROTATION_IDENTITY, shape: self.size });
                }
                let _ = frame.Close();
            }
        }
    }

    fn tonemap(&mut self, texture: &ID3D11Texture2D) -> Result<()> {
        if self.mapper.as_ref().map_or(true, |m| m.size != self.size) {
            let device = self.context_device()?;
            match ToneMapper::new(&device, &self.context, self.size.0, self.size.1, self.white_nits) {
                Ok(mapper) => self.mapper = Some(mapper),
                Err(e) => {

                    log::warn(&format!("HDR: no se pudo preparar la conversión ({e}), se graba en 8 bits"));
                    self.fallback()?;
                    return Ok(());
                }
            }
        }
        let target = self.mapper.as_ref().unwrap().target.clone();
        self.frame = Some(Frame { texture: target, rotation: DXGI_MODE_ROTATION_IDENTITY, shape: self.size });
        if let Some(mapper) = self.mapper.as_mut() {
            mapper.draw(&self.context, texture)?;
        }
        Ok(())
    }

    fn fallback(&mut self) -> Result<()> {
        self.hdr = false;
        self.mapper = None;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &self.device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            3,
            SizeInt32 { Width: self.size.0 as i32, Height: self.size.1 as i32 },
        )?;
        let session = pool.CreateCaptureSession(&self.item)?;
        let _ = session.SetIsCursorCaptureEnabled(self.cursor);
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture()?;
        let _ = self.session.Close();
        let _ = self.pool.Close();
        self.pool = pool;
        self.session = session;
        Ok(())
    }

    fn context_device(&self) -> Result<ID3D11Device> {
        unsafe { self.context.GetDevice().map_err(Into::into) }
    }

}

impl Drop for Wgc {
    fn drop(&mut self) {
        if let Some(token) = self.closed_token.take() {
            let _ = self.item.RemoveClosed(token);
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

unsafe fn make_texture(device: &ID3D11Device, width: u32, height: u32) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    device.CreateTexture2D(&desc, None, Some(&mut texture))?;
    texture.ok_or_else(|| anyhow!("no se pudo crear la textura de captura"))
}
