use anyhow::{anyhow, bail, Result};
use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE270,
    DXGI_SAMPLE_DESC,
    DXGI_MODE_ROTATION_ROTATE90,
};
use windows::Win32::Graphics::Dxgi::*;

use super::clock::now_100ns;
use super::screen::{self, Screen};
use crate::log;

pub struct Frame {
    pub texture: ID3D11Texture2D,
    pub rotation: DXGI_MODE_ROTATION,
    pub shape: (u32, u32),
}

struct PointerState {
    visible: bool,
    x: i32,
    y: i32,
    mode: u32,
    size: (u32, u32),
    raw: Vec<u8>,
}

impl Default for PointerState {
    fn default() -> Self {
        Self { visible: false, x: 0, y: 0, mode: 0, size: (0, 0), raw: Vec::new() }
    }
}

impl PointerState {
    fn reset(&mut self) {
        self.visible = false;
        self.size = (0, 0);
    }
}

struct DecodedPointer {
    width: u32,
    height: u32,
    mode: u32,
    bgra: Vec<u8>,
}

#[allow(dead_code)]
pub struct Capture {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub luid: LUID,
    pub width: u32,
    pub height: u32,

    pub view_changed: bool,
    pub latest: Option<Frame>,
    factory: IDXGIFactory1,
    adapter: IDXGIAdapter1,
    output: IDXGIOutput1,
    duplication: Option<IDXGIOutputDuplication>,
    rotation: DXGI_MODE_ROTATION,

    hdr: bool,

    white_nits: f32,
    tonemap: Option<ToneMapper>,
    desktop: Option<ID3D11Texture2D>,
    desktop_shape: (u32, u32),
    pointer: PointerState,
    cursor_overlay: Option<CursorOverlay>,
    cursor_shown: bool,
    released: bool,
    retry_at: i64,
    failing: bool,
    nudges: u8,
    nudge_at: i64,
}

impl Capture {
    pub fn new(wanted: Option<&Screen>) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let screens = screen::all();
            let target = wanted.cloned().or_else(screen::primary).ok_or_else(|| anyhow!("no hay monitores"))?;
            let mut index = 0u32;
            let mut last_error = anyhow!("no se encontró la salida del monitor");
            while let Ok(adapter) = factory.EnumAdapters1(index) {
                index += 1;
                let mut output_index = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_index) {
                    output_index += 1;
                    let Ok(desc) = output.GetDesc() else { continue };
                    if !desc.AttachedToDesktop.as_bool() || !screen::wide(&desc.DeviceName).eq_ignore_ascii_case(&target.name) { continue; }
                    let Ok(output1) = output.cast::<IDXGIOutput1>() else { continue };
                    match Self::open(factory.clone(), adapter.clone(), output1, &target, &screens) {
                        Ok(c) => return Ok(c),
                        Err(e) => last_error = e,
                    }
                }
            }
            Err(last_error)
        }
    }

    fn open(factory: IDXGIFactory1, adapter: IDXGIAdapter1, output: IDXGIOutput1, target: &Screen, screens: &[Screen]) -> Result<Self> {
        unsafe {
            let adesc = adapter.GetDesc1()?;
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.ok_or_else(|| anyhow!("sin dispositivo D3D11"))?;
            let context = context.ok_or_else(|| anyhow!("sin contexto D3D11"))?;
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            if let Ok(dxgi_dev) = device.cast::<IDXGIDevice>() {
                let _ = dxgi_dev.SetGPUThreadPriority(1);
            }

            let mut hdr = false;
            let mut white_nits = 200.0f32;
            if let Ok(o6) = output.cast::<IDXGIOutput6>() {
                if let Ok(d1) = o6.GetDesc1() {
                    hdr = d1.ColorSpace.0 >= 12;
                    if hdr {
                        white_nits = target.white_nits.or_else(|| screen::sdr_white_nits(&target.name)).unwrap_or(200.0);
                    }
                    log::log(&format!(
                        "pantalla {}: {} · color {:?} · hasta {:.0} nits",
                        target.name,
                        if hdr { format!("HDR, blanco normal a {white_nits:.0} nits") } else { "SDR".to_string() },
                        d1.ColorSpace,
                        d1.MaxLuminance
                    ));
                }
            }
            let desc = output.GetDesc()?;
            let (desktop_w, desktop_h) = ((desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as u32, (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as u32);
            let panel = screens.iter().find(|s| s.name.eq_ignore_ascii_case(&target.name)).and_then(|s| s.panel);
            let (width, height) = video_size((desktop_w, desktop_h), panel);
            let mut c = Self {
                device,
                context,
                luid: adesc.AdapterLuid,
                width,
                height,
                view_changed: false,
                latest: None,
                factory,
                adapter,
                output,
                duplication: None,
                rotation: DXGI_MODE_ROTATION::default(),
                hdr,
                white_nits,
                tonemap: None,
                desktop: None,
                desktop_shape: (0, 0),
                pointer: PointerState::default(),
                cursor_overlay: None,
                cursor_shown: false,
                released: false,
                retry_at: 0,
                failing: false,
                nudges: 0,
                nudge_at: 0,
            };
            c.reopen()?;
            Ok(c)
        }
    }

    fn reopen(&mut self) -> Result<()> {
        self.duplication = None;
        let dup = if self.hdr {

            let mut wide = None;
            let mut why = String::from("la pantalla no ofrece la salida de 16 bits");
            match self.output.cast::<IDXGIOutput5>() {
                Ok(o5) => match unsafe { o5.DuplicateOutput1(&self.device, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT]) } {
                    Ok(d) => wide = Some(d),
                    Err(e) => why = e.to_string(),
                },
                Err(e) => why = format!("{e}"),
            }
            match wide {
                Some(d) => { log::log("capturando en HDR real (16 bits)"); d }
                None => {

                    log::log(&format!("la duplicación del escritorio no entrega 16 bits ({why})"));
                    unsafe { self.output.DuplicateOutput(&self.device)? }
                }
            }
        } else {
            unsafe { self.output.DuplicateOutput(&self.device)? }
        };
        let rotation = unsafe { dup.GetDesc() }.Rotation;

        if rotation != self.rotation && !self.view_changed && self.latest.is_some() {
            log::log("la pantalla cambió de orientación: se rehace la captura");
            self.view_changed = true;
        }
        self.rotation = rotation;
        self.duplication = Some(dup);
        self.pointer.reset();
        self.cursor_shown = false;
        self.nudges = 0;
        self.nudge_at = 0;
        Ok(())
    }

    pub fn hdr(&self) -> bool { self.hdr }

    pub fn white_nits(&self) -> f32 { self.white_nits }

    pub fn factory_current(&self) -> bool {
        unsafe { self.factory.IsCurrent().as_bool() }
    }

    pub fn probe_hdr(name: &str) -> Option<bool> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut index = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(index) {
                index += 1;
                let mut output_index = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_index) {
                    output_index += 1;
                    let Ok(desc) = output.GetDesc() else { continue };
                    if !desc.AttachedToDesktop.as_bool() || !screen::wide(&desc.DeviceName).eq_ignore_ascii_case(name) { continue; }
                    if let Ok(o6) = output.cast::<IDXGIOutput6>() {
                        if let Ok(d1) = o6.GetDesc1() {
                            return Some(d1.ColorSpace.0 >= 12);
                        }
                    }
                    return Some(false);
                }
            }
            None
        }
    }

    pub fn release(&mut self) {
        self.duplication = None;
        self.tonemap = None;
        self.desktop = None;
        self.cursor_overlay = None;
        self.cursor_shown = false;
        self.latest = None;
        self.released = true;
    }

    pub fn problem(&self) -> Option<String> {
        (self.duplication.is_none() && self.failing)
            .then(|| "No se puede tomar la imagen de la pantalla. Se reintenta solo cada 5 segundos.".to_string())
    }

    pub fn poll(&mut self, show_cursor: bool) -> Result<bool> {
        if self.released { return Ok(false); }
        let now = now_100ns();
        if self.duplication.is_none() {
            if now < self.retry_at { return Ok(false); }
            if let Err(e) = self.reopen() {
                self.retry_at = now + 5_000_000;
                if !self.failing {
                    self.failing = true;
                    log::warn(&format!("captura no disponible: {e}"));
                }
                return Ok(false);
            }
            if std::mem::take(&mut self.failing) { log::log("captura recuperada"); }
        }

        let need_shape = show_cursor && self.pointer.size == (0, 0) && self.nudges == 0;
        if (self.latest.is_none() || need_shape) && self.nudges < 5 && now >= self.nudge_at {
            self.nudges += 1;
            self.nudge_at = now + 1_000_000;
            nudge_cursor();
        }
        let dup = self.duplication.clone().unwrap();
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        match unsafe { dup.AcquireNextFrame(0, &mut info, &mut resource) } {
            Ok(()) => {
                let seed = self.latest.is_none();
                let mut desktop_copied = false;
                let mut desktop_err: Option<anyhow::Error> = None;
                if info.LastPresentTime != 0 || seed {
                    if let Some(r) = resource {
                        match r.cast::<ID3D11Texture2D>().map_err(Into::into).and_then(|t| self.copy_desktop(&t)) {
                            Ok(updated) => desktop_copied = updated,
                            Err(e) => desktop_err = Some(e),
                        }
                    }
                }
                let mut pointer_changed = false;
                let mut decoded_shape: Option<DecodedPointer> = None;
                if desktop_err.is_none() && info.LastMouseUpdateTime != 0 {
                    let vis = info.PointerPosition.Visible.as_bool();
                    let nx = info.PointerPosition.Position.x;
                    let ny = info.PointerPosition.Position.y;
                    if vis != self.pointer.visible || (vis && (nx != self.pointer.x || ny != self.pointer.y)) {
                        pointer_changed = true;
                    }
                    self.pointer.visible = vis;
                    self.pointer.x = nx;
                    self.pointer.y = ny;
                    if info.PointerShapeBufferSize > 0 {
                        if let Some((shape_info, len)) = read_pointer_shape(&dup, &mut self.pointer.raw, info.PointerShapeBufferSize) {
                            if let Some(decoded) = decode_pointer_shape(&shape_info, &self.pointer.raw[..len]) {
                                decoded_shape = Some(decoded);
                                pointer_changed = true;
                            } else {
                                self.pointer.size = (0, 0);
                                pointer_changed = true;
                            }
                        }
                    }
                }
                unsafe { let _ = dup.ReleaseFrame(); }
                if let Some(e) = desktop_err {
                    return Err(e);
                }
                if let Some(decoded) = decoded_shape {
                    self.pointer.size = (decoded.width, decoded.height);
                    self.pointer.mode = decoded.mode;
                    self.upload_cursor(&decoded);
                }
                let want_cursor = show_cursor && self.pointer.visible && self.pointer.size.0 > 0 && self.pointer.size.1 > 0;
                let redraw = self.desktop.is_some()
                    && (desktop_copied
                        || (pointer_changed && (want_cursor || self.cursor_shown))
                        || want_cursor != self.cursor_shown
                        || self.latest.is_none());
                if redraw {
                    self.composite(want_cursor)?;
                    if seed && self.latest.is_some() {
                        log::log("primer cuadro de la pantalla");
                    }
                    return Ok(true);
                }
                Ok(false)
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                let want_cursor = show_cursor && self.pointer.visible && self.pointer.size.0 > 0 && self.pointer.size.1 > 0;
                if self.desktop.is_some() && want_cursor != self.cursor_shown {
                    self.composite(want_cursor)?;
                    return Ok(true);
                }
                Ok(false)
            }
            Err(e) => {
                if e.code() != DXGI_ERROR_ACCESS_LOST { log::warn(&format!("duplicación perdida: {e}")); }
                self.duplication = None;
                self.retry_at = now;
                Ok(false)
            }
        }
    }

    fn copy_desktop(&mut self, frame: &ID3D11Texture2D) -> Result<bool> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            frame.GetDesc(&mut desc);
            let rotated = matches!(self.rotation, DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270);
            let image = if rotated { (desc.Height, desc.Width) } else { (desc.Width, desc.Height) };

            if !self.view_changed && (image.1 > image.0) != (self.height > self.width) {
                log::log(&format!("la pantalla entrega {}x{} y el video está en {}x{}: se rehace", image.0, image.1, self.width, self.height));
                self.view_changed = true;
            }
            if self.hdr && desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                let white = self.white_nits;
                if self.tonemap.as_ref().map_or(true, |t| t.size != (desc.Width, desc.Height)) {
                    match ToneMapper::new(&self.device, &self.context, desc.Width, desc.Height, white) {
                        Ok(t) => self.tonemap = Some(t),
                        Err(e) => {
                            log::warn(&format!("HDR: no se pudo preparar la conversión ({e}), se sigue en 8 bits"));
                            self.hdr = false;
                            self.tonemap = None;
                            self.desktop = None;
                            self.duplication = None;
                            return Ok(false);
                        }
                    }
                }
                let target = self.tonemap.as_ref().unwrap().target.clone();
                if let Some(t) = self.tonemap.as_mut() {
                    t.draw(&self.context, frame)?;
                }
                self.desktop = Some(target);
                self.desktop_shape = image;
                return Ok(true);
            }
            let fits = self.desktop.as_ref().is_some_and(|tex| {
                let mut old = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut old);
                self.desktop_shape == image && (old.Width, old.Height, old.Format) == (desc.Width, desc.Height, desc.Format)
            });
            if !fits {
                desc.MipLevels = 1;
                desc.ArraySize = 1;
                desc.Usage = D3D11_USAGE_DEFAULT;
                desc.BindFlags = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
                desc.CPUAccessFlags = 0;
                desc.MiscFlags = 0;
                let mut texture = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut texture))?;
                self.desktop = Some(texture.ok_or_else(|| anyhow!("sin textura de captura"))?);
                self.desktop_shape = image;
            }
            if let Some(desk) = &self.desktop {
                self.context.CopyResource(desk, frame);
            }
            Ok(true)
        }
    }

    fn upload_cursor(&mut self, decoded: &DecodedPointer) {
        if self.cursor_overlay.is_none() {
            match CursorOverlay::new(&self.device) {
                Ok(ov) => self.cursor_overlay = Some(ov),
                Err(e) => {
                    log::warn(&format!("cursor: {e}"));
                    return;
                }
            }
        }
        if let Some(ov) = self.cursor_overlay.as_mut() {
            if let Err(e) = ov.upload(&self.context, decoded) {
                log::warn(&format!("cursor: {e}"));
            }
        }
    }

    fn composite(&mut self, draw_cursor: bool) -> Result<()> {
        let Some(desk) = self.desktop.clone() else { return Ok(()); };
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            desk.GetDesc(&mut desc);
            let image = self.desktop_shape;
            let fits = self.latest.as_ref().is_some_and(|f| {
                let mut old = D3D11_TEXTURE2D_DESC::default();
                f.texture.GetDesc(&mut old);
                f.rotation == self.rotation
                    && f.shape == image
                    && (old.Width, old.Height, old.Format) == (desc.Width, desc.Height, desc.Format)
            });
            if !fits {
                desc.MipLevels = 1;
                desc.ArraySize = 1;
                desc.Usage = D3D11_USAGE_DEFAULT;
                desc.BindFlags = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
                desc.CPUAccessFlags = 0;
                desc.MiscFlags = 0;
                let mut texture = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut texture))?;
                self.latest = Some(Frame {
                    texture: texture.ok_or_else(|| anyhow!("sin textura de captura"))?,
                    rotation: self.rotation,
                    shape: image,
                });
            }
            let out_tex = self.latest.as_ref().unwrap().texture.clone();
            self.context.CopyResource(&out_tex, &desk);
            if draw_cursor {
                if let Some(ov) = self.cursor_overlay.as_mut() {
                    ov.draw(&self.context, &desk, &out_tex, self.pointer.x, self.pointer.y, self.pointer.mode)?;
                }
            }
            self.cursor_shown = draw_cursor;
            Ok(())
        }
    }
}

pub(crate) struct ToneMapper {
    device: ID3D11Device,
    pub(crate) target: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    srv: Option<ID3D11ShaderResourceView>,
    source: Option<ID3D11Texture2D>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    cb: ID3D11Buffer,
    pub(crate) size: (u32, u32),
}

impl ToneMapper {
    pub(crate) fn new(device: &ID3D11Device, context: &ID3D11DeviceContext, w: u32, h: u32, white_nits: f32) -> Result<Self> {
        let (vs_code, ps_code) = programs().ok_or_else(|| anyhow!("no se pudo compilar el sombreador"))?;
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let target = texture.ok_or_else(|| anyhow!("sin textura para el color"))?;
            let mut rtv = None;
            device.CreateRenderTargetView(&target, None, Some(&mut rtv))?;
            let mut vs = None;
            device.CreateVertexShader(&vs_code, None::<&ID3D11ClassLinkage>, Some(&mut vs))?;
            let mut ps = None;
            device.CreatePixelShader(&ps_code, None::<&ID3D11ClassLinkage>, Some(&mut ps))?;
            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_ALWAYS,
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            device.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
            let mut cb = None;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: 16,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                    StructureByteStride: 0,
                },
                None,
                Some(&mut cb),
            )?;
            let cb = cb.ok_or_else(|| anyhow!("sin parámetros del color"))?;

            let params: [f32; 4] = [80.0 / white_nits.max(1.0), 0.0, 0.0, 0.0];
            context.UpdateSubresource(&cb, 0, None, params.as_ptr() as *const _, 0, 0);
            Ok(Self {
                device: device.clone(),
                target,
                rtv: rtv.ok_or_else(|| anyhow!("sin vista de destino"))?,
                srv: None,
                source: None,
                vs: vs.ok_or_else(|| anyhow!("sin sombreador de vértices"))?,
                ps: ps.ok_or_else(|| anyhow!("sin sombreador de píxeles"))?,
                sampler: sampler.ok_or_else(|| anyhow!("sin muestreador"))?,
                cb,
                size: (w, h),
            })
        }
    }

    pub(crate) fn draw(&mut self, context: &ID3D11DeviceContext, frame: &ID3D11Texture2D) -> Result<()> {
        unsafe {
            if self.source.as_ref() != Some(frame) {
                let mut view = None;
                self.device.CreateShaderResourceView(frame, None, Some(&mut view))?;
                self.srv = view;
                self.source = Some(frame.clone());
            }
            let srv = self.srv.clone().ok_or_else(|| anyhow!("sin vista del cuadro"))?;
            context.OMSetRenderTargets(Some(&[Some(self.rtv.clone())]), None::<&ID3D11DepthStencilView>);
            context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.size.0 as f32,
                Height: self.size.1 as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            context.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vs, None);
            context.PSSetShader(&self.ps, None);
            context.PSSetShaderResources(0, Some(&[Some(srv)]));
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            context.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            context.Draw(3, 0);

            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(Some(&[None]), None::<&ID3D11DepthStencilView>);
        }
        Ok(())
    }
}

fn programs() -> Option<(Vec<u8>, Vec<u8>)> {
    static CACHE: std::sync::OnceLock<Option<(Vec<u8>, Vec<u8>)>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let vs = compile(VS, windows::core::s!("vs_main"), windows::core::s!("vs_5_0"));
            let ps = compile(PS, windows::core::s!("ps_main"), windows::core::s!("ps_5_0"));
            match (vs, ps) {
                (Ok(vs), Ok(ps)) => Some((vs, ps)),
                (Err(e), _) | (_, Err(e)) => {
                    log::warn(&format!("HDR: sombreador: {e}"));
                    None
                }
            }
        })
        .clone()
}

fn compile(src: &str, entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    unsafe {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        if let Err(e) = D3DCompile(
            src.as_ptr() as *const _,
            src.len(),
            PCSTR::null(),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        ) {
            let text = errors.as_ref().map(blob_text).unwrap_or_default();
            bail!("{e} {text}");
        }
        let blob = code.ok_or_else(|| anyhow!("sin código compilado"))?;
        Ok(std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec())
    }
}

fn blob_text(blob: &ID3DBlob) -> String {
    unsafe {
        let ptr = blob.GetBufferPointer().cast::<u8>();
        let len = blob.GetBufferSize();
        String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).trim().to_string()
    }
}

const VS: &str = r#"
struct VOut {
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
};

VOut vs_main(uint id : SV_VertexID) {
    VOut o;
    float2 uv = float2((float)((id << 1) & 2), (float)(id & 2));
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.uv = uv;
    return o;
}
"#;

const PS: &str = r#"
Texture2D<float4> src : register(t0);
SamplerState samp : register(s0);

cbuffer Params : register(b0) {
    float exposure;
    float3 pad;
};

float3 srgb(float3 c) {
    float3 lo = c * 12.92;
    float3 hi = 1.055 * pow(c, 1.0 / 2.4) - 0.055;
    return lerp(lo, hi, step(0.0031308, c));
}

float4 ps_main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
    float3 c = max(src.Sample(samp, uv).rgb, 0.0) * exposure;
    float3 over = max(c - 0.85, 0.0);
    c = min(c, 0.85) + over / (1.0 + over * 4.0);
    return float4(saturate(srgb(c)), 1.0);
}
"#;

struct CursorOverlay {
    device: ID3D11Device,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    cursor_tex: Option<ID3D11Texture2D>,
    cursor_srv: Option<ID3D11ShaderResourceView>,
    cursor_size: (u32, u32),
    desktop_src: Option<ID3D11Texture2D>,
    desktop_srv: Option<ID3D11ShaderResourceView>,
    target_src: Option<ID3D11Texture2D>,
    target_rtv: Option<ID3D11RenderTargetView>,
}

impl CursorOverlay {
    fn new(device: &ID3D11Device) -> Result<Self> {
        let (vs_code, ps_code) = cursor_programs().ok_or_else(|| anyhow!("no se pudo compilar el sombreador del cursor"))?;
        unsafe {
            let mut vs = None;
            device.CreateVertexShader(&vs_code, None::<&ID3D11ClassLinkage>, Some(&mut vs))?;
            let mut ps = None;
            device.CreatePixelShader(&ps_code, None::<&ID3D11ClassLinkage>, Some(&mut ps))?;
            let mut cb = None;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: 16,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                    StructureByteStride: 0,
                },
                None,
                Some(&mut cb),
            )?;
            Ok(Self {
                device: device.clone(),
                vs: vs.ok_or_else(|| anyhow!("sin sombreador de vértices del cursor"))?,
                ps: ps.ok_or_else(|| anyhow!("sin sombreador de píxeles del cursor"))?,
                cb: cb.ok_or_else(|| anyhow!("sin parámetros del cursor"))?,
                cursor_tex: None,
                cursor_srv: None,
                cursor_size: (0, 0),
                desktop_src: None,
                desktop_srv: None,
                target_src: None,
                target_rtv: None,
            })
        }
    }

    fn upload(&mut self, context: &ID3D11DeviceContext, decoded: &DecodedPointer) -> Result<()> {
        if decoded.width == 0 || decoded.height == 0 {
            self.cursor_size = (0, 0);
            return Ok(());
        }
        unsafe {
            if self.cursor_tex.is_none() || self.cursor_size != (decoded.width, decoded.height) {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: decoded.width,
                    Height: decoded.height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let init = D3D11_SUBRESOURCE_DATA {
                    pSysMem: decoded.bgra.as_ptr() as *const _,
                    SysMemPitch: decoded.width * 4,
                    SysMemSlicePitch: 0,
                };
                let mut tex = None;
                self.device.CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
                let tex = tex.ok_or_else(|| anyhow!("sin textura del cursor"))?;
                let mut srv = None;
                self.device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
                self.cursor_tex = Some(tex);
                self.cursor_srv = srv;
                self.cursor_size = (decoded.width, decoded.height);
            } else if let Some(tex) = &self.cursor_tex {
                context.UpdateSubresource(tex, 0, None, decoded.bgra.as_ptr() as *const _, decoded.width * 4, 0);
            }
        }
        Ok(())
    }

    fn draw(&mut self, context: &ID3D11DeviceContext, desktop: &ID3D11Texture2D, target: &ID3D11Texture2D, pos_x: i32, pos_y: i32, mode: u32) -> Result<()> {
        if self.cursor_size == (0, 0) {
            return Ok(());
        }
        unsafe {
            let mut td = D3D11_TEXTURE2D_DESC::default();
            target.GetDesc(&mut td);
            let Some((rx, ry, rw, rh)) = cursor_clip_rect(pos_x, pos_y, self.cursor_size.0, self.cursor_size.1, td.Width, td.Height) else {
                return Ok(());
            };
            if self.desktop_src.as_ref() != Some(desktop) {
                let mut srv = None;
                self.device.CreateShaderResourceView(desktop, None, Some(&mut srv))?;
                self.desktop_srv = srv;
                self.desktop_src = Some(desktop.clone());
            }
            if self.target_src.as_ref() != Some(target) {
                let mut rtv = None;
                self.device.CreateRenderTargetView(target, None, Some(&mut rtv))?;
                self.target_rtv = rtv;
                self.target_src = Some(target.clone());
            }
            let desktop_srv = self.desktop_srv.clone().ok_or_else(|| anyhow!("sin vista de escritorio para cursor"))?;
            let cursor_srv = self.cursor_srv.clone().ok_or_else(|| anyhow!("sin vista del cursor"))?;
            let rtv = self.target_rtv.clone().ok_or_else(|| anyhow!("sin destino del cursor"))?;

            let params: [i32; 4] = [pos_x, pos_y, mode as i32, 0];
            context.UpdateSubresource(&self.cb, 0, None, params.as_ptr() as *const _, 0, 0);
            context.OMSetRenderTargets(Some(&[Some(rtv)]), None::<&ID3D11DepthStencilView>);
            context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: rx as f32,
                TopLeftY: ry as f32,
                Width: rw as f32,
                Height: rh as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            context.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vs, None);
            context.PSSetShader(&self.ps, None);
            context.PSSetShaderResources(0, Some(&[Some(desktop_srv), Some(cursor_srv)]));
            context.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            context.Draw(3, 0);
            context.PSSetShaderResources(0, Some(&[None, None]));
            context.OMSetRenderTargets(Some(&[None]), None::<&ID3D11DepthStencilView>);
        }
        Ok(())
    }
}

fn read_pointer_shape(
    dup: &IDXGIOutputDuplication,
    raw: &mut Vec<u8>,
    hint_size: u32,
) -> Option<(DXGI_OUTDUPL_POINTER_SHAPE_INFO, usize)> {
    let want = hint_size as usize;
    if want == 0 {
        return None;
    }
    if raw.len() < want {
        raw.resize(want, 0);
    }
    let mut required = 0u32;
    let mut info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
    let res = unsafe {
        dup.GetFramePointerShape(
            raw.len() as u32,
            raw.as_mut_ptr() as *mut _,
            &mut required,
            &mut info,
        )
    };
    match res {
        Ok(()) => Some((info, (required as usize).min(raw.len()))),
        Err(e) if e.code() == DXGI_ERROR_MORE_DATA && required > 0 => {
            raw.resize(required as usize, 0);
            let mut req2 = 0u32;
            unsafe {
                dup.GetFramePointerShape(
                    raw.len() as u32,
                    raw.as_mut_ptr() as *mut _,
                    &mut req2,
                    &mut info,
                )
                .ok()?;
            }
            Some((info, (req2 as usize).min(raw.len())))
        }
        Err(_) => None,
    }
}

fn decode_pointer_shape(info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO, raw: &[u8]) -> Option<DecodedPointer> {
    let width = info.Width;
    let height = info.Height;
    let pitch = info.Pitch as usize;
    if width == 0 || height == 0 || pitch == 0 {
        return None;
    }
    if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
        if height < 2 {
            return None;
        }
        let actual_h = height / 2;
        let byte_row = (width as usize).div_ceil(8);
        if pitch < byte_row {
            return None;
        }
        let xor_base = actual_h as usize * pitch;
        if xor_base + (actual_h as usize - 1) * pitch + byte_row > raw.len() {
            return None;
        }
        let mut bgra = Vec::with_capacity(width as usize * actual_h as usize * 4);
        for y in 0..actual_h as usize {
            for x in 0..width as usize {
                let idx = y * pitch + (x / 8);
                let bit = 0x80u8 >> (x & 7);
                let and_bit = (raw[idx] & bit) != 0;
                let xor_bit = (raw[xor_base + idx] & bit) != 0;
                let px = match (and_bit, xor_bit) {
                    (false, false) => [0, 0, 0, 0],
                    (false, true) => [255, 255, 255, 0],
                    (true, false) => [0, 0, 0, 255],
                    (true, true) => [255, 255, 255, 255],
                };
                bgra.extend_from_slice(&px);
            }
        }
        return Some(DecodedPointer { width, height: actual_h, mode: 1, bgra });
    }
    let mode = if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
        1
    } else if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
        0
    } else {
        return None;
    };
    let row_bytes = width as usize * 4;
    if pitch < row_bytes || (height as usize - 1) * pitch + row_bytes > raw.len() {
        return None;
    }
    let mut bgra = Vec::with_capacity(row_bytes * height as usize);
    for y in 0..height as usize {
        let start = y * pitch;
        bgra.extend_from_slice(&raw[start..start + row_bytes]);
    }
    Some(DecodedPointer { width, height, mode, bgra })
}

fn cursor_clip_rect(pos_x: i32, pos_y: i32, cur_w: u32, cur_h: u32, frame_w: u32, frame_h: u32) -> Option<(i32, i32, u32, u32)> {
    let x0 = pos_x.max(0);
    let y0 = pos_y.max(0);
    let x1 = (pos_x as i64 + cur_w as i64).min(frame_w as i64);
    let y1 = (pos_y as i64 + cur_h as i64).min(frame_h as i64);
    if x1 <= x0 as i64 || y1 <= y0 as i64 {
        return None;
    }
    Some((x0, y0, (x1 - x0 as i64) as u32, (y1 - y0 as i64) as u32))
}

fn cursor_programs() -> Option<(Vec<u8>, Vec<u8>)> {
    static CACHE: std::sync::OnceLock<Option<(Vec<u8>, Vec<u8>)>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let vs = compile(VS, windows::core::s!("vs_main"), windows::core::s!("vs_5_0"));
            let ps = compile(CURSOR_PS, windows::core::s!("ps_main"), windows::core::s!("ps_5_0"));
            match (vs, ps) {
                (Ok(vs), Ok(ps)) => Some((vs, ps)),
                (Err(e), _) | (_, Err(e)) => {
                    log::warn(&format!("cursor: sombreador: {e}"));
                    None
                }
            }
        })
        .clone()
}

const CURSOR_PS: &str = r#"
Texture2D<float4> desktop : register(t0);
Texture2D<float4> cursor : register(t1);

cbuffer Params : register(b0) {
    int cur_x;
    int cur_y;
    uint mode;
    int pad;
};

float4 ps_main(float4 pos : SV_Position) : SV_Target {
    int2 p = int2(pos.xy);
    int2 c = p - int2(cur_x, cur_y);
    float4 d = desktop.Load(int3(p, 0));
    float4 s = cursor.Load(int3(c, 0));
    if (mode == 0u) {
        return float4(saturate(s.rgb + d.rgb * (1.0 - s.a)), d.a);
    }
    if (s.a < 0.5) {
        return float4(s.rgb, d.a);
    }
    uint3 di = uint3(round(saturate(d.rgb) * 255.0));
    uint3 si = uint3(round(saturate(s.rgb) * 255.0));
    return float4(float3(di ^ si) / 255.0, d.a);
}
"#;

fn nudge_cursor() {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};
    unsafe {

        let dragging = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|key| GetAsyncKeyState(key.0 as i32) < 0);
        if dragging { return; }
        let mut at = POINT::default();
        if GetCursorPos(&mut at).is_ok() {
            let _ = SetCursorPos(at.x + 1, at.y);
            let _ = SetCursorPos(at.x, at.y);
        }
    }
}

fn video_size(desktop: (u32, u32), panel: Option<(u32, u32)>) -> (u32, u32) {
    let (w, h) = match panel {
        Some((pw, ph)) if pw > 0 && ph > 0 => {
            let short = desktop.0.min(desktop.1).min(pw.min(ph)) as u64;
            let (pw, ph) = (pw as u64, ph as u64);
            if pw >= ph { (short * pw / ph, short) } else { (short,
 short * ph / pw) }
        }
        _ => (desktop.0 as u64, desktop.1 as u64),
    };
    ((w as u32).max(2) & !1, (h as u32).max(2) & !1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;

    #[test]
    fn decodes_monochrome_and_strided_color_pointer_shapes() {
        let info_mono = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32,
            Width: 2,
            Height: 2,
            Pitch: 1,
            ..Default::default()
        };
        let raw_mono = [0b0100_0000, 0b0000_0000];
        let decoded = decode_pointer_shape(&info_mono, &raw_mono).unwrap();
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 1);
        assert_eq!(decoded.mode, 1);
        assert_eq!(decoded.bgra, vec![0, 0, 0, 0, 0, 0, 0, 255]);

        let info_invert = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32,
            Width: 2,
            Height: 2,
            Pitch: 1,
            ..Default::default()
        };
        let raw_invert = [0b0100_0000, 0b1100_0000];
        let decoded_inv = decode_pointer_shape(&info_invert, &raw_invert).unwrap();
        assert_eq!(decoded_inv.bgra, vec![255, 255, 255, 0, 255, 255, 255, 255]);

        let info_color = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            Width: 1,
            Height: 2,
            Pitch: 8,
            ..Default::default()
        };
        let raw_color = [10, 20, 30, 255, 99, 99, 99, 99, 40, 50, 60, 128, 99, 99, 99, 99];
        let decoded_c = decode_pointer_shape(&info_color, &raw_color).unwrap();
        assert_eq!(decoded_c.mode, 0);
        assert_eq!(decoded_c.bgra, vec![10, 20, 30, 255, 40, 50, 60, 128]);
    }

    #[test]
    fn clips_cursor_rect_on_negative_and_far_edges() {
        assert_eq!(cursor_clip_rect(10, 20, 32, 32, 1920, 1080), Some((10, 20, 32, 32)));
        assert_eq!(cursor_clip_rect(-8, -4, 32, 32, 1920, 1080), Some((0, 0, 24, 28)));
        assert_eq!(cursor_clip_rect(1900, 1060, 32, 32, 1920, 1080), Some((1900, 1060, 20, 20)));
        assert_eq!(cursor_clip_rect(1920, 0, 32, 32, 1920, 1080), None);
        assert_eq!(cursor_clip_rect(-32, 0, 32, 32, 1920, 1080), None);
    }

    #[test]
    fn gpu_cursor_overlay_renders_alpha_and_masked_invert_without_corrupting_desktop() {
        unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .unwrap();
            let device = device.unwrap();
            let context = context.unwrap();

            let (w, h) = (8u32, 8u32);
            let desk_pixels = vec![[200u8, 100u8, 40u8, 255u8]; (w * h) as usize];
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: desk_pixels.as_ptr() as *const _,
                SysMemPitch: w * 4,
                SysMemSlicePitch: 0,
            };
            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut desktop = None;
            device.CreateTexture2D(&tex_desc, Some(&init), Some(&mut desktop)).unwrap();
            let desktop = desktop.unwrap();

            let mut target = None;
            device.CreateTexture2D(&tex_desc, None, Some(&mut target)).unwrap();
            let target = target.unwrap();

            let mut staging = None;
            let mut staging_desc = tex_desc;
            staging_desc.Usage = D3D11_USAGE_STAGING;
            staging_desc.BindFlags = 0;
            staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            device.CreateTexture2D(&staging_desc, None, Some(&mut staging)).unwrap();
            let staging = staging.unwrap();

            let mut overlay = CursorOverlay::new(&device).unwrap();

            let color_ptr = DecodedPointer {
                width: 2,
                height: 2,
                mode: 0,
                bgra: vec![
                    0, 0, 255, 255,
                    0, 0, 0, 0,
                    0, 255, 0, 255,
                    100, 50, 20, 128,
                ],
            };
            overlay.upload(&context, &color_ptr).unwrap();
            context.CopyResource(&target, &desktop);
            overlay.draw(&context, &desktop, &target, 1, 1, color_ptr.mode).unwrap();

            context.CopyResource(&staging, &target);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let pitch = mapped.RowPitch as usize;
            let ptr = mapped.pData as *const u8;
            let px = |x: usize, y: usize| -> [u8; 4] {
                let off = y * pitch + x * 4;
                [*ptr.add(off), *ptr.add(off + 1), *ptr.add(off + 2), *ptr.add(off + 3)]
            };
            assert_eq!(px(0, 0), [200, 100, 40, 255]);
            assert_eq!(px(1, 1), [0, 0, 255, 255]);
            assert_eq!(px(2, 1), [200, 100, 40, 255]);
            assert_eq!(px(1, 2), [0, 255, 0, 255]);
            context.Unmap(&staging, 0);

            let masked_ptr = DecodedPointer {
                width: 2,
                height: 1,
                mode: 1,
                bgra: vec![
                    255, 255, 255, 255,
                    10, 20, 30, 0,
                ],
            };
            overlay.upload(&context, &masked_ptr).unwrap();
            context.CopyResource(&target, &desktop);
            overlay.draw(&context, &desktop, &target, 3, 4, masked_ptr.mode).unwrap();

            context.CopyResource(&staging, &target);
            let mut mapped2 = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped2)).unwrap();
            let pitch2 = mapped2.RowPitch as usize;
            let ptr2 = mapped2.pData as *const u8;
            let px2 = |x: usize, y: usize| -> [u8; 4] {
                let off = y * pitch2 + x * 4;
                [*ptr2.add(off), *ptr2.add(off + 1), *ptr2.add(off + 2), *ptr2.add(off + 3)]
            };
            assert_eq!(px2(3, 4), [55, 155, 215, 255]);
            assert_eq!(px2(4, 4), [10, 20, 30, 255]);
            context.Unmap(&staging, 0);
        }
    }
}
