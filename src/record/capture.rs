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
        self.latest = None;
        self.released = true;
    }

    pub fn problem(&self) -> Option<String> {
        (self.duplication.is_none() && self.failing)
            .then(|| "No se puede tomar la imagen de la pantalla. Se reintenta solo cada 5 segundos.".to_string())
    }

    pub fn poll(&mut self) -> Result<bool> {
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

        if self.latest.is_none() && self.nudges < 5 && now >= self.nudge_at {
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
                let result = if info.LastPresentTime != 0 || seed {
                    match resource {
                        Some(r) => r.cast::<ID3D11Texture2D>().map_err(Into::into).and_then(|t| self.copy_frame(&t)),
                        None => Ok(false),
                    }
                } else { Ok(false) };
                unsafe { let _ = dup.ReleaseFrame(); }
                if seed && matches!(result, Ok(true)) { log::log("primer cuadro de la pantalla"); }
                result
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(false),
            Err(e) => {
                if e.code() != DXGI_ERROR_ACCESS_LOST { log::warn(&format!("duplicación perdida: {e}")); }
                self.duplication = None;
                self.retry_at = now;
                Ok(false)
            }
        }
    }

    fn copy_frame(&mut self, frame: &ID3D11Texture2D) -> Result<bool> {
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
                            self.duplication = None;
                            return Ok(false);
                        }
                    }
                }
                let target = self.tonemap.as_ref().unwrap().target.clone();
                if self.latest.as_ref().map_or(true, |f| f.rotation != self.rotation || f.shape != image || f.texture != target) {
                    self.latest = Some(Frame { texture: target, rotation: self.rotation, shape: image });
                }
                if let Some(t) = self.tonemap.as_mut() {
                    t.draw(&self.context, frame)?;
                }
                return Ok(true);
            }
            let fits = self.latest.as_ref().is_some_and(|f| {
                let mut old = D3D11_TEXTURE2D_DESC::default();
                f.texture.GetDesc(&mut old);
                f.rotation == self.rotation && f.shape == image && (old.Width, old.Height, old.Format) == (desc.Width, desc.Height, desc.Format)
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
            if let Some(f) = &self.latest {
                self.context.CopyResource(&f.texture, frame);
            }
            Ok(true)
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
