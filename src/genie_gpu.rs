//! 通过 D3D11 绘制窗口快照的变形网格，按预乘透明度混合，再经 DirectComposition 显示。
//! 静止交接帧按屏幕像素中心采样，运动中的纹理由网格插值，边缘使用 4× MSAA。

use std::sync::Arc;

use tiny_skia::Pixmap;
use windows::core::{s, w, Interface};
#[cfg(not(genie_embedded))]
use windows::core::PCSTR;
use windows::Win32::Foundation::{E_INVALIDARG, HWND, LPARAM, LRESULT, S_OK, WPARAM};
#[cfg(not(genie_embedded))]
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

const FMT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
const SAMPLES: u32 = 4;
const SWAP_BUFFERS: u32 = 2;
const WARM_TARGET_BYTES: u64 = 48 << 20;

/// 短时间最多留一套绘制目标，按两个交换缓冲和多重采样目标的 BGRA 像素合计。
/// 高分辨率窗口继续立即释放，避免连续操作结束后长期占用共享显存。
fn fits_warm_target_budget((width, height): (u32, u32)) -> bool {
    let bytes_per_pixel = u64::from(SAMPLES + SWAP_BUFFERS) * 4;
    u64::from(width) * u64::from(height) <= WARM_TARGET_BYTES / bytes_per_pixel
}

// Each mesh is the window plus a margin around it (uv runs past 0..1 there). In window pixels the pixel
// shader cuts the rounded corners (antialiased) and draws a soft drop shadow in the margin, so the genie
// starts and ends looking like the real window instead of a square cut-out without a shadow.
#[cfg(not(genie_embedded))]
const SHADER: &str = include_str!("genie.hlsl");

unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(h, msg, w, l),
    }
}

/// How a window is dressed: its size in screen pixels, the margin drawn around it, corner radius, and the
/// shadow (blur sigma, opacity, how far it drops down), all in screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub w: f32,
    pub h: f32,
    pub margin: f32,
    pub radius: f32,
    pub sigma: f32,
    pub shadow: f32,
    pub drop: f32,
}

impl Look {
    /// square corners, no shadow
    pub fn flat(w: f64, h: f64) -> Look {
        Look { w: w as f32, h: h as f32, margin: 0.0, radius: 0.0, sigma: 1.0, shadow: 0.0, drop: 0.0 }
    }
}

/// 静止帧沿用真实窗口的圆角。额外的投影随窗口离开原位渐入，反向时走同一条曲线，
/// 避免和仍在窗口下方的系统阴影叠加。最大化窗口始终没有投影。
fn motion_shadow(progress: f32) -> f32 {
    const RAMP: f32 = 0.10;
    let t = (progress / RAMP).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 网格包含阴影留白，静止时的图像原点取自留白内侧。左侧 Dock 的网格从右向左排列，
/// 纹理仍要保持屏幕原来的读向。
struct MeshMapping {
    window_origin: [f32; 2],
    reverse_u: bool,
}

impl MeshMapping {
    fn new(rows: &[(f64, f64, f64)], origin: (f64, f64), margin: f32, vertical: bool) -> Self {
        let (start, _, first) = rows[0];
        let last = rows[rows.len() - 1].2;
        let (left, top) = if vertical { (first.min(last), start) } else { (start, first) };
        Self {
            window_origin: [(left - origin.0) as f32 + margin, (top - origin.1) as f32 + margin],
            reverse_u: vertical && first > last,
        }
    }

    fn strip_u(&self, index: usize, count: usize, margin: f32) -> f32 {
        let column = if self.reverse_u { count - index } else { index };
        -margin + (1.0 + 2.0 * margin) * column as f32 / count as f32
    }

    /// 对应 genie.hlsl 的三个常量寄存器。静止帧和运动帧共用窗口圆角与透明度。
    fn constants(&self, size: (u32, u32), look: Look, alpha: f32, progress: f32) -> [f32; 12] {
        let [left, top] = self.window_origin;
        [
            size.0 as f32, size.1 as f32, alpha.clamp(0.0, 1.0), look.radius,
            look.w, look.h, look.sigma.max(0.01), look.shadow * motion_shadow(progress),
            look.drop, left, top, if progress == 0.0 { 1.0 } else { 0.0 },
        ]
    }
}

/// 背景只服务于这一次还原。必须完整落在当前合成层内，裁剪或缩放都会露出真实窗口。
fn background_offset(
    origin: (i32, i32), area: (u32, u32), position: (i32, i32), image: (u32, u32),
) -> Option<(u32, u32)> {
    let x = u32::try_from(i64::from(position.0) - i64::from(origin.0)).ok()?;
    let y = u32::try_from(i64::from(position.1) - i64::from(origin.1)).ok()?;
    if image.0 == 0 || image.1 == 0 || x.checked_add(image.0)? > area.0 || y.checked_add(image.1)? > area.1 {
        return None;
    }
    Some((x, y))
}

fn immutable_buffer(dev: &ID3D11Device, bind: D3D11_BIND_FLAG, data: &[f32]) -> windows::core::Result<ID3D11Buffer> {
    let mut result = None;
    unsafe {
        dev.CreateBuffer(&D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of_val(data) as u32, Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: bind.0 as u32, ..Default::default()
        }, Some(&D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr().cast(), ..Default::default() }), Some(&mut result))?;
    }
    Ok(result.unwrap())
}

fn dynamic_constants(dev: &ID3D11Device) -> windows::core::Result<ID3D11Buffer> {
    let mut buffer = None;
    unsafe {
        dev.CreateBuffer(&D3D11_BUFFER_DESC {
            ByteWidth: 48, Usage: D3D11_USAGE_DYNAMIC, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32, ..Default::default()
        }, None, Some(&mut buffer))?;
    }
    Ok(buffer.unwrap())
}

fn write_constants(ctx: &ID3D11DeviceContext, buffer: &ID3D11Buffer, data: [f32; 12]) -> windows::core::Result<()> {
    unsafe {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
        *(mapped.pData as *mut [f32; 12]) = data;
        ctx.Unmap(buffer, 0);
    }
    Ok(())
}

/// 只看网格离原位还有多远，不依赖计时器或手势方向，反向时不会跳变。
fn reveal_strength(progress: f32) -> f32 {
    let t = ((0.36 - progress) / (0.36 - 0.018)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// 窗口展开前的屏幕底图。不进入应用快照缓存，不保留 CPU 图像，不需要缩放用的 mip 链。
struct RestoreBackground {
    pixels: ID3D11ShaderResourceView,
    vertices: ID3D11Buffer,
    constants: ID3D11Buffer,
    reveal_blend: ID3D11BlendState,
    position: (i32, i32),
    dimensions: (u32, u32),
}

impl RestoreBackground {
    fn new(dev: &ID3D11Device, origin: (i32, i32), size: (u32, u32), image: &Pixmap,
           position: (i32, i32)) -> windows::core::Result<Self> {
        let (w, h) = (image.width(), image.height());
        let (x, y) = background_offset(origin, size, position, (w, h)).ok_or(E_INVALIDARG)?;
        let (left, top, right, bottom) = (x as f32, y as f32, (x + w) as f32, (y + h) as f32);
        let mut texture = None;
        let mut pixels = None;
        unsafe {
            dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC {
                Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: FMT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_IMMUTABLE, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default()
            }, Some(&D3D11_SUBRESOURCE_DATA {
                pSysMem: image.data().as_ptr().cast(), SysMemPitch: w * 4, ..Default::default()
            }), Some(&mut texture))?;
            dev.CreateShaderResourceView(&texture.unwrap(), None, Some(&mut pixels))?;
        }
        let vertices = immutable_buffer(dev, D3D11_BIND_VERTEX_BUFFER, &[
            left, top, 0., 0.,    right, top, 1., 0.,
            left, bottom, 0., 1., right, bottom, 1., 1.,
        ])?;
        // drawMode = -1 对应着色器的逐像素底图路径，不参与窗口的透明度、圆角和阴影。
        let constants = immutable_buffer(dev, D3D11_BIND_CONSTANT_BUFFER, &[
            size.0 as f32, size.1 as f32, 1., 0., w as f32, h as f32, 1., 0., 0., left, top, -1.,
        ])?;
        let reveal_blend = unsafe { Gpu::window_blend(dev, D3D11_BLEND_ZERO)? };
        Ok(Self { pixels: pixels.unwrap(), vertices, constants, reveal_blend, position, dimensions: (w, h) })
    }

    /// 和前景在同一渲染目标中一次提交，避免背景与变形网格分别呈现时出现一帧空隙。
    fn draw(&self, ctx: &ID3D11DeviceContext) {
        unsafe {
            ctx.IASetVertexBuffers(0, 1, Some(&Some(self.vertices.clone())), Some(&16), Some(&0));
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            ctx.PSSetShaderResources(0, Some(&[Some(self.pixels.clone())]));
            ctx.Draw(4, 0);
            // 后续顶点上传可能失败，不能让共享上下文继续引用含有桌面像素的纹理。
            ctx.PSSetShaderResources(0, Some(&[None]));
        }
    }

    /// 父层已核对焦点、窗口尺寸和真实画面。再次验证整个实际窗口都在底图内，
    /// 然后用真实左上角计算每个像素与变形纹理的偏差。
    fn reveal_constants(
        &self, origin: (i32, i32), size: (u32, u32), position: (i32, i32),
        look: Look, alpha: f32, progress: f32,
    ) -> Option<[f32; 12]> {
        let strength = reveal_strength(progress);
        if !(strength > 0. && alpha > 0.) { return None; }
        let dimensions = (look.w as u32, look.h as u32);
        if dimensions.0 as f32 != look.w || dimensions.1 as f32 != look.h { return None; }
        background_offset(self.position, self.dimensions, position, dimensions)?;
        let (left, top) = background_offset(origin, size, position, dimensions)?;
        // 开始时仅允许近乎重合的像素。临近原位，放宽到短边的 2.5%，上限 48 个物理像素。
        let limit = (look.w.min(look.h) * 0.025).clamp(2., 48.);
        let tolerance = 1. + (limit - 1.) * strength * strength;
        Some([
            // 占位轮廓的透明度只控制轮廓本身。底图必须完全让位给已经就绪的真实窗口。
            size.0 as f32, size.1 as f32, strength, look.radius,
            look.w, look.h, tolerance, 0., 0., left as f32, top as f32, 2.,
        ])
    }

    /// 重用刚绘制的顶点和前景纹理。把已经合成的前景与底图一起淡出，让桌面合成器露出真窗。
    fn reveal(
        &self, ctx: &ID3D11DeviceContext, buffer: &ID3D11Buffer, data: [f32; 12],
        vertices: u32, normal_blend: &ID3D11BlendState,
    ) -> windows::core::Result<()> {
        write_constants(ctx, buffer, data)?;
        unsafe {
            ctx.OMSetBlendState(&self.reveal_blend, None, 0xffff_ffff);
            ctx.Draw(vertices, 0);
            ctx.OMSetBlendState(normal_blend, None, 0xffff_ffff);
        }
        Ok(())
    }
}

pub struct Gpu {
    pub hwnd: HWND,
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap: IDXGISwapChain1,
    _dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    vbuf: ID3D11Buffer,
    cbuf: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    raster: ID3D11RasterizerState,
    blend: ID3D11BlendState,
    origin: (i32, i32),
    size: (u32, u32),
    background: Option<RestoreBackground>,
    live_reveal: Option<(i32, i32)>,
    // 即使已撤掉底图，前一个交换缓冲仍可能含有屏幕像素，需要在空闲回收时清理。
    background_drawn: bool,
    msaa: Option<(ID3D11Texture2D, ID3D11RenderTargetView)>,
    pub upload_ms:f64,
    pub upload_calls: u32,
    pub present_ms:f64,
    submitted: bool,
    tex: Vec<(std::sync::Weak<Pixmap>, ID3D11ShaderResourceView)>, // keyed by the snapshot's address, newest last
}

#[cfg(not(genie_embedded))]
fn compile(entry: PCSTR, target: PCSTR) -> windows::core::Result<Vec<u8>> {
    unsafe {
        let mut code = None;
        let mut err = None;
        D3DCompile(SHADER.as_ptr() as _, SHADER.len(), None, None, None, entry, target, 0, 0, &mut code, Some(&mut err))?;
        let b = code.unwrap();
        Ok(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
    }
}

impl Gpu {
    pub fn new() -> windows::core::Result<Gpu> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: hinst.into(), lpszClassName: w!("MacDockGenieGpu"), ..Default::default() };
            RegisterClassW(&wc);
            // layered + transparent = click-through; with no redirection bitmap the layered part costs nothing
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                w!("MacDockGenieGpu"), w!("MacDock Genie"), WS_POPUP, 0, 0, 1, 1, HWND::default(), HMENU::default(), hinst, None,
            )?;
            let _ = SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA);
            match Self::build(hwnd) {
                Ok(g) => Ok(g),
                Err(e) => {
                    let _ = DestroyWindow(hwnd);
                    Err(e)
                }
            }
        }
    }

    /// 生产交换链和离屏像素测试共用着色器、顶点布局及纹理过滤方式。
    unsafe fn window_shaders(dev: &ID3D11Device) -> windows::core::Result<(
        ID3D11VertexShader, ID3D11PixelShader, ID3D11InputLayout, ID3D11SamplerState,
    )> {
        #[cfg(genie_embedded)]
        let (vsb,psb) = (include_bytes!(concat!(env!("OUT_DIR"),"/genie.vs")).as_slice(),
                         include_bytes!(concat!(env!("OUT_DIR"),"/genie.ps")).as_slice());
        #[cfg(not(genie_embedded))]
        let (vsb,psb) = (compile(s!("vs"), s!("vs_4_0"))?,compile(s!("ps"), s!("ps_4_0"))?);
        let mut vs = None;
        dev.CreateVertexShader(&vsb, None, Some(&mut vs))?;
        let mut ps = None;
        dev.CreatePixelShader(&psb, None, Some(&mut ps))?;
        let elems = [
            D3D11_INPUT_ELEMENT_DESC { SemanticName: s!("POSITION"), Format: DXGI_FORMAT_R32G32_FLOAT, AlignedByteOffset: 0, InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA, ..Default::default() },
            D3D11_INPUT_ELEMENT_DESC { SemanticName: s!("TEXCOORD"), Format: DXGI_FORMAT_R32G32_FLOAT, AlignedByteOffset: 8, InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA, ..Default::default() },
        ];
        let mut layout = None;
        dev.CreateInputLayout(&elems, &vsb, Some(&mut layout))?;
        let mut sampler = None;
        dev.CreateSamplerState(
            &D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR, AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP, MaxLOD: f32::MAX, ..Default::default()
            },
            Some(&mut sampler),
        )?;
        Ok((vs.unwrap(), ps.unwrap(), layout.unwrap(), sampler.unwrap()))
    }

    unsafe fn window_blend(dev: &ID3D11Device, source: D3D11_BLEND) -> windows::core::Result<ID3D11BlendState> {
        // ONE 为预乘颜色叠加，ZERO 只按源透明度同比例衰减目标颜色与透明度。
        let mut bd = D3D11_BLEND_DESC::default();
        bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(), SrcBlend: source, DestBlend: D3D11_BLEND_INV_SRC_ALPHA, BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: source, DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA, BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend = None;
        dev.CreateBlendState(&bd, Some(&mut blend))?;
        Ok(blend.unwrap())
    }

    unsafe fn build(hwnd: HWND) -> windows::core::Result<Gpu> {
        // the process-wide device the glass backdrop uses too: a second one cost ~50 MB and ~50 driver threads
        let (dev, ctx) = crate::gfx::d3d().ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
        let dxgi: IDXGIDevice = dev.cast()?;
        let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: 8, Height: 8, Format: FMT, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT, BufferCount: SWAP_BUFFERS, Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED, ..Default::default()
        };
        let swap = factory.CreateSwapChainForComposition(&dev, &desc, None)?;
        let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
        let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
        let visual = dcomp.CreateVisual()?;
        visual.SetContent(&swap)?;
        target.SetRoot(&visual)?;
        dcomp.Commit()?;
        let (vs, ps, layout, sampler) = Self::window_shaders(&dev)?;
        let mut vbuf = None;
        dev.CreateBuffer(
            &D3D11_BUFFER_DESC {
                ByteWidth: (crate::genie::ROWS as u32 + 1) * 2 * 16, Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32, CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32, ..Default::default()
            },
            None, Some(&mut vbuf),
        )?;
        let cbuf = dynamic_constants(&dev)?;
        let mut raster = None;
        dev.CreateRasterizerState(
            &D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, MultisampleEnable: true.into(), DepthClipEnable: true.into(), ..Default::default() },
            Some(&mut raster),
        )?;
        let blend = Self::window_blend(&dev, D3D11_BLEND_ONE)?;
        Ok(Gpu {
            hwnd, dev, ctx, swap, _dcomp: dcomp, _target: target, _visual: visual, vs, ps, layout,
            vbuf: vbuf.unwrap(), cbuf, sampler, raster: raster.unwrap(),
            blend, origin: (0, 0), background: None, background_drawn: false, live_reveal: None,
            size: (8, 8), msaa: None, tex: Vec::new(), upload_ms:0.,upload_calls:0,present_ms:0.,
            submitted: false,
        })
    }

    /// Place the window over `area` (screen pixels) and size the buffers to it.
    pub fn set_area(&mut self, x: i32, y: i32, w: u32, h: u32) -> windows::core::Result<()> {
        self.clear_restore_background();
        unsafe {
            SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, w as i32, h as i32, SWP_NOACTIVATE)?;
            self.origin = (x, y);
            if self.size != (w, h) || self.msaa.is_none() {
                self.ctx.OMSetRenderTargets(None, None);
                self.msaa = None;
                self.swap.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
                let mut t = None;
                self.dev.CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: FMT,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: SAMPLES, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32, ..Default::default()
                    },
                    None, Some(&mut t),
                )?;
                let t = t.unwrap();
                let mut rtv = None;
                self.dev.CreateRenderTargetView(&t, None, Some(&mut rtv))?;
                self.msaa = Some((t, rtv.unwrap()));
                self.size = (w, h);
                self.background_drawn = false;
                // 新交换链或显示模式变化后的首次统计可能返回 DISJOINT。在交接前建立基准。
                let _ = self.swap.GetFrameStatistics(&mut DXGI_FRAME_STATISTICS::default());
            }
        }
        Ok(())
    }

    /// 必须在 set_area 后、首次绘制前安装。安装失败时不保留上一张底图或旧提交状态。
    pub fn set_restore_background(&mut self, image: &Pixmap, position: (i32, i32)) -> windows::core::Result<()> {
        self.clear_restore_background();
        if self.msaa.is_none() { return Err(E_INVALIDARG.into()); }
        self.background = Some(RestoreBackground::new(&self.dev, self.origin, self.size, image, position)?);
        Ok(())
    }

    /// 只说明底图已加载。真实窗口还原前还应核对呈现状态。
    pub fn has_restore_background(&self) -> bool {
        self.background.is_some()
    }

    /// 仅授权下一次绘制透出已实际显示的窗口。每帧都需要重新确认，不能沿用上次焦点判断。
    pub fn set_live_reveal(&mut self, position: Option<(i32, i32)>) {
        self.live_reveal = position.filter(|_| self.background.is_some());
    }

    /// 底图纹理已解绑时，交换缓冲也可能需要在隐藏后的空闲时刻缩回。
    pub fn needs_background_cleanup(&self) -> bool {
        self.background_drawn
    }

    /// 下一次绘制会在透明底上画网格，调用方需在撤下底图时主动提交这一帧。
    pub fn clear_restore_background(&mut self) {
        self.background = None;
        self.live_reveal = None;
        self.submitted = false;
    }

    /// Upload the snapshot unless it is the one already on the GPU. Mipmapped, so the shrink into the icon
    /// stays smooth instead of shimmering.
    fn texture(&mut self, img: &Arc<Pixmap>) -> windows::core::Result<ID3D11ShaderResourceView> {
        let key = Arc::as_ptr(img);
        if let Some((_, srv)) = self.tex.iter().find(|(k, _)| k.as_ptr() == key) {
            return Ok(srv.clone());
        }
        unsafe {
            let started=crate::genie::diagnostics().then(std::time::Instant::now);
            let (w, h) = (img.width(), img.height());
            let mut t = None;
            self.dev.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: w, Height: h, MipLevels: 0, ArraySize: 1, Format: FMT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                    MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32, ..Default::default()
                },
                None, Some(&mut t),
            )?;
            let t = t.unwrap();
            self.ctx.UpdateSubresource(&t, 0, None, img.data().as_ptr() as _, w * 4, 0);
            let mut srv = None;
            self.dev.CreateShaderResourceView(&t, None, Some(&mut srv))?;
            let srv = srv.unwrap();
            self.ctx.GenerateMips(&srv);
            if let Some(t) = started {
                self.upload_ms += t.elapsed().as_secs_f64() * 1000.;
                self.upload_calls += 1;
            }
            // Keep the active batch resident. Never rotate an over-budget tail
            // through the cache: that would evict every hit on the next frame.
            self.tex.retain(|(image,_)|image.strong_count()!=0);
            let used: usize=self.tex.iter().filter_map(|(k,_)|k.upgrade()).map(|p|p.data().len()).sum();
            if self.tex.len()<32 && (self.tex.is_empty() || used+img.data().len()<=48<<20) {
                self.tex.push((Arc::downgrade(img), srv.clone()));
            }
            Ok(srv)
        }
    }

    /// Draw the mesh; `rows` are (left, right, y) in screen pixels, `origin` is the window's top-left.
    /// `alpha` fades the whole mesh (premultiplied), 1.0 while it moves.
    #[cfg(test)]
    pub fn draw(&mut self, img: &Arc<Pixmap>, rows: &[(f64, f64, f64)], origin: (f64, f64), alpha: f32) -> windows::core::Result<()> {
        self.draw_many(&[(img, rows, Look::flat(1.0, 1.0))], origin, alpha, false)
    }

    #[cfg(test)]
    pub fn draw_many(&mut self, meshes: &[(&Arc<Pixmap>, &[(f64, f64, f64)], Look)], origin: (f64, f64), alpha: f32, vertical: bool) -> windows::core::Result<()> {
        self.draw_many_at(meshes, origin, alpha, vertical, 1.0)
    }

    /// 网格按从后到前的顺序绘制。progress 与几何共用同一进度，0 为原窗口，1 为 Dock。
    pub fn draw_many_at(&mut self, meshes: &[(&Arc<Pixmap>, &[(f64, f64, f64)], Look)], origin: (f64, f64), alpha: f32, vertical: bool, progress: f32) -> windows::core::Result<()> {
        self.submitted = false;
        let reveal = self.live_reveal.take().filter(|_| meshes.len() == 1);
        let Some((msaa, rtv)) = self.msaa.clone() else { return Err(E_INVALIDARG.into()) };
        // 顶点缓冲按每条边两个顶点分配。拒绝空帧和超出分配范围的写入。
        if meshes.is_empty() || meshes.iter().any(|(_, rows, _)| !(2..=crate::genie::ROWS + 1).contains(&rows.len())) {
            return Err(E_INVALIDARG.into());
        }
        // 单窗还原可能用同尺寸的新抓图替换旧图。即使旧图仍在编码，也不能让它占满纹理预算。
        if meshes.len() == 1 || self.tex.len() > meshes.len() {
            self.tex.retain(|(old,_)|meshes.iter().any(|(img,_,_)|old.as_ptr()==Arc::as_ptr(img)));
        }
        // upload first: a new snapshot's mip generation runs on the same context
        self.upload_ms=0.;
        self.upload_calls = 0;
        let mut single = None;
        let mut multiple = Vec::new();
        if let [(img,_,_)] = meshes {
            single = Some(self.texture(img)?);
        } else {
            multiple.reserve(meshes.len());
            for (img,_,_) in meshes { multiple.push(self.texture(img)?); }
        }
        let srvs = single.into_iter().chain(multiple);
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.OMSetBlendState(&self.blend, None, 0xffff_ffff);
            self.ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 0.0]);
            self.ctx.OMSetRenderTargets(Some(&[Some(rtv)]), None);
            self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: self.size.0 as f32, Height: self.size.1 as f32, MaxDepth: 1.0, ..Default::default()
            }]));
            self.ctx.RSSetState(&self.raster);
            self.ctx.IASetInputLayout(&self.layout);
            self.ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            self.ctx.VSSetShader(&self.vs, None);
            self.ctx.PSSetShader(&self.ps, None);
            self.ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            if let Some(background) = &self.background {
                background.draw(&self.ctx);
                self.background_drawn = true;
            }
            let (stride, offset) = (16u32, 0u32);
            self.ctx.IASetVertexBuffers(0, 1, Some(&Some(self.vbuf.clone())), Some(&stride), Some(&offset));
            self.ctx.VSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            self.ctx.PSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            for (&(_, rows, k), srv) in meshes.iter().zip(srvs) {
                let n = rows.len() - 1;
                let mapping = MeshMapping::new(rows, origin, k.margin, vertical);
                write_constants(&self.ctx, &self.cbuf, mapping.constants(self.size, k, alpha, progress))?;
                // uv past 0..1 over the margin
                let (mu, mv) = (k.margin / k.w.max(1.0), k.margin / k.h.max(1.0));
                self.ctx.Map(&self.vbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
                let v = std::slice::from_raw_parts_mut(m.pData as *mut [f32; 4], rows.len() * 2);
                for (i, &(a, b, c)) in rows.iter().enumerate() {
                    if vertical {
                        // (top, bottom, x): the strip stands on the screen's X and the texture's
                        // horizontal runs along it, so the shader's uv stays (across, down) the window
                        let tu = mapping.strip_u(i, n, mu);
                        let x = (c - origin.0) as f32;
                        v[i * 2] = [x, (a - origin.1) as f32, tu, -mv];
                        v[i * 2 + 1] = [x, (b - origin.1) as f32, tu, 1.0 + mv];
                    } else {
                        let (yy, tv) = ((c - origin.1) as f32, -mv + (1.0 + 2.0 * mv) * i as f32 / n as f32);
                        v[i * 2] = [(a - origin.0) as f32, yy, -mu, tv];
                        v[i * 2 + 1] = [(b - origin.0) as f32, yy, 1.0 + mu, tv];
                    }
                }
                self.ctx.Unmap(&self.vbuf, 0);
                self.ctx.PSSetShaderResources(0, Some(&[Some(srv)]));
                let vertex_count = (rows.len() * 2) as u32;
                self.ctx.Draw(vertex_count, 0);
                if let (Some(background), Some(position)) = (&self.background, reveal) {
                    if let Some(values) = background.reveal_constants(self.origin, self.size, position, k, alpha, progress) {
                        background.reveal(&self.ctx, &self.cbuf, values, vertex_count, &self.blend)?;
                    }
                }
            }
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            self.ctx.ResolveSubresource(&back, 0, &msaa, 0, FMT);
            let started=crate::genie::diagnostics().then(std::time::Instant::now);
            let status = self.swap.Present(0, DXGI_PRESENT(0));
            status.ok()?;
            self.submitted = status == S_OK;
            if let Some(t)=started{self.present_ms=t.elapsed().as_secs_f64()*1000.;}
        }
        Ok(())
    }

    /// 最近一次提交已被交换链接受。遮挡等非错误状态不算成功，也不代表画面已合成。
    pub fn submitted(&self) -> bool {
        self.submitted
    }

    /// 只在首帧交接时读取本交换链上次提交的帧号。统计不可用时返回 None，
    /// 由调用方按有限的合成周期回退，主线程不等待 GPU。
    pub fn presented(&self) -> Option<bool> {
        if !self.submitted() { return None; }
        unsafe {
            let submitted = self.swap.GetLastPresentCount().ok()?;
            let mut stats = DXGI_FRAME_STATISTICS::default();
            self.swap.GetFrameStatistics(&mut stats).ok()?;
            (submitted != 0).then_some(stats.PresentCount == submitted)
        }
    }

    /// 动画结束就解除共享上下文对窗口纹理的引用，下一次只复用绘制目标。
    pub fn release_texture(&mut self) {
        self.clear_restore_background();
        unsafe {
            self.ctx.PSSetShaderResources(0, Some(&[None]));
            self.ctx.OMSetRenderTargets(None, None);
        }
        self.tex.clear();
    }

    /// set_area 只在尺寸完全匹配时复用，draw_many_at 总会先清屏再提交新画面。
    pub fn can_keep_targets(&self) -> bool {
        self.msaa.is_some() && fits_warm_target_budget(self.size)
    }

    /// 大窗口立即释放，小窗口在连续手势结束后缩小交换缓冲并丢弃多重采样目标。
    pub fn release_buffers(&mut self) {
        self.clear_restore_background();
        unsafe {
            self.ctx.OMSetRenderTargets(None, None);
            self.msaa = None;
            self.ctx.ClearState();
            self.ctx.Flush();
            if self.swap.ResizeBuffers(0, 1, 1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0)).is_ok() {
                self.size = (1, 1);
                self.background_drawn = false;
            }
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::genie::{shape_toward, Pour, R};

    #[test]
    fn restore_background_requires_complete_physical_coverage() {
        let offset = |position, image| background_offset((-1920, 80), (1920, 1080), position, image);
        assert_eq!(offset((-1920, 80), (1920, 1080)), Some((0, 0)));
        assert_eq!(offset((-1440, 100), (1440, 1060)), Some((480, 20)));
        assert_eq!(offset((-1921, 80), (1920, 1080)), None);
        assert_eq!(offset((-1920, 79), (1920, 1080)), None);
        assert_eq!(offset((-1440, 100), (1441, 1060)), None);
        assert_eq!(offset((-1440, 100), (1440, 1061)), None);
        assert_eq!(offset((0, 80), (0, 1080)), None);
        assert_eq!(offset((i32::MAX, 80), (u32::MAX, 1)), None);
    }

    #[test]
    fn rest_image_preserves_window_origin_and_screen_direction() {
        let origin = (-1920., -5.);
        let bounds = R { x: -1780., y: 42., w: 1100., h: 780. };
        let margin = 34.;
        for (pour, x, y) in [(Pour::Down, -600., 950.), (Pour::Left, -1920., 380.), (Pour::Right, -48., 380.)] {
            let icon = R { x, y, w: 48., h: 48. };
            let rows = shape_toward(bounds, icon, 0., pour);
            let mapping = MeshMapping::new(&rows, origin, margin, pour != Pour::Down);
            assert_eq!(mapping.window_origin, [174., 81.]);
            if pour == Pour::Down { continue; }

            let width = bounds.w as f32 - 2. * margin;
            for (i, &(_, _, column)) in rows.iter().enumerate() {
                let u = mapping.strip_u(i, rows.len() - 1, margin / width);
                let screen_x = mapping.window_origin[0] + u * width;
                assert!((screen_x - (column - origin.0) as f32).abs() < 0.001);
            }
            for p in [0.05, 0.3, 0.7] {
                let rows = shape_toward(bounds, icon, p, pour);
                let mapping = MeshMapping::new(&rows, origin, margin, true);
                let last = rows.len() - 1;
                let du = mapping.strip_u(last, last, margin / width) - mapping.strip_u(0, last, margin / width);
                assert!(f64::from(du) * (rows[last].2 - rows[0].2) > 0.);
            }
        }
    }

    #[test]
    fn shadow_joins_the_window_without_a_step() {
        assert_eq!(motion_shadow(0.), 0.);
        assert_eq!(motion_shadow(0.05), 0.5);
        assert_eq!(motion_shadow(0.1), 1.);
        assert_eq!(motion_shadow(0.8), 1.);
        let mut previous = 0.;
        for i in 1..=100 {
            let next = motion_shadow(i as f32 / 1000.);
            assert!((previous..=1.).contains(&next));
            assert!(next - previous < 0.016);
            previous = next;
        }
    }

    /// 在 WARP 内存纹理上执行实际着色器，不创建窗口、交换链或读取桌面。
    #[test]
    fn offscreen_handoff_preserves_pixels_alpha_and_corners() -> windows::core::Result<()> {
        unsafe {
            let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(
                None, D3D_DRIVER_TYPE_WARP, windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx),
            )?;
            let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
            let (vs, ps, layout, sampler) = Gpu::window_shaders(&dev)?;
            let blend = Gpu::window_blend(&dev, D3D11_BLEND_ONE)?;
            let constants = dynamic_constants(&dev)?;
            // 16 × 16 的窗口在 32 × 32 目标中央，四周各留 8 个像素观察边缘。
            let vertices = immutable_buffer(&dev, D3D11_BIND_VERTEX_BUFFER, &[
                0., 0., -0.5, -0.5,   32., 0., 1.5, -0.5,
                0., 32., -0.5, 1.5,   32., 32., 1.5, 1.5,
            ])?;
            let look = Look { w: 16., h: 16., margin: 8., radius: 4., sigma: 2., shadow: 0.32, drop: 1. };
            let mapping = MeshMapping::new(&[(0.,32.,0.), (0.,32.,32.)], (0.,0.), look.margin, false);
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 32, Height: 32, ArraySize: 1, MipLevels: 1, Format: FMT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32, ..Default::default()
            };
            let (mut target, mut rtv, mut staging) = (None, None, None);
            dev.CreateTexture2D(&desc, None, Some(&mut target))?;
            let target = target.unwrap();
            dev.CreateRenderTargetView(&target, None, Some(&mut rtv))?;
            dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC {
                BindFlags: 0, Usage: D3D11_USAGE_STAGING, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..desc
            }, None, Some(&mut staging))?;
            let (rtv, staging) = (rtv.unwrap(), staging.unwrap());
            ctx.OMSetBlendState(&blend, None, 0xffff_ffff);
            ctx.IASetInputLayout(&layout);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.VSSetShader(&vs, None);
            ctx.PSSetShader(&ps, None);
            ctx.PSSetSamplers(0, Some(&[Some(sampler)]));
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: 32., Height: 32., MaxDepth: 1., ..Default::default() }]));

            let render_layers = |side: usize, progress, alpha, background: Option<&RestoreBackground>, reveal: Option<(i32, i32)>|
                    -> windows::core::Result<[[[u8; 4]; 32]; 32]> {
                let mut image = (0..side * side).map(|i| {
                    [(i % side * 12) as u8, (i / side * 12) as u8, 96, 255]
                }).collect::<Vec<_>>();
                if side == 16 {
                    image[5 * side + 4] = [32, 64, 96, 128];
                    image[8 * side + 8] = [0; 4];
                }
                let (mut texture, mut view) = (None, None);
                dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC {
                    Width: side as u32, Height: side as u32, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..desc
                }, Some(&D3D11_SUBRESOURCE_DATA {
                    pSysMem: image.as_ptr().cast(), SysMemPitch: side as u32 * 4, ..Default::default()
                }), Some(&mut texture))?;
                dev.CreateShaderResourceView(&texture.unwrap(), None, Some(&mut view))?;
                write_constants(&ctx, &constants, mapping.constants((32,32), look, alpha, progress))?;
                ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
                ctx.ClearRenderTargetView(&rtv, &[0.; 4]);
                if let Some(background) = background { background.draw(&ctx); }
                ctx.IASetVertexBuffers(0, 1, Some(&Some(vertices.clone())), Some(&16), Some(&0));
                ctx.VSSetConstantBuffers(0, Some(&[Some(constants.clone())]));
                ctx.PSSetConstantBuffers(0, Some(&[Some(constants.clone())]));
                ctx.PSSetShaderResources(0, Some(&[view]));
                ctx.Draw(4, 0);
                if let (Some(background), Some(position)) = (background, reveal) {
                    if let Some(values) = background.reveal_constants((-1920, -1), (32, 32), position, look, alpha, progress) {
                        background.reveal(&ctx, &constants, values, 4, &blend)?;
                    }
                }
                ctx.OMSetRenderTargets(None, None);
                ctx.CopyResource(&staging, &target);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let mut pixels = [[[0u8; 4]; 32]; 32];
                // 逐行只读 32 个 BGRA 像素，跳过驱动的行尾填充。
                for (y, row) in pixels.iter_mut().enumerate() {
                    let ptr = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
                    std::ptr::copy_nonoverlapping(ptr, row.as_mut_ptr().cast::<u8>(), 32 * 4);
                }
                ctx.Unmap(&staging, 0);
                Ok(pixels)
            };

            let render = |side, progress, alpha| render_layers(side, progress, alpha, None, None);
            let rest = render(16, 0., 1.)?;
            assert_eq!(rest[17][11], [36, 108, 96, 255]);
            assert_eq!(rest[13][12], [32, 64, 96, 128]);
            assert_eq!(rest[16][16], [0; 4]);
            assert_eq!(rest[8][8], [0; 4]);
            assert_eq!(rest[16][5], [0; 4]);
            assert_eq!(render(16, 0., 0.5)?[13][12], [16, 32, 48, 64]);
            assert_eq!(render(8, 0., 1.)?[15][14], [33, 39, 96, 255]);
            let moving = render(16, 0.5, 1.)?;
            assert_eq!(moving[17][11], rest[17][11]);
            assert!(moving[16][5][3] > 0);

            // 模拟左侧显示器和不对称的边距。背景不得随前景淡出，撤下后也不能残留。
            let mut image = Pixmap::new(24, 26).unwrap();
            for (i, pixel) in image.data_mut().chunks_exact_mut(4).enumerate() {
                pixel.copy_from_slice(&[(i % 24) as u8 + 10, (i / 24) as u8 + 20, 95, 255]);
            }
            let background = RestoreBackground::new(&dev, (-1920, -1), (32, 32), &image, (-1917, 2))?;
            let cover = render_layers(16, 0., 0., Some(&background), None)?;
            for (y, row) in cover.iter().enumerate() {
                for (x, pixel) in row.iter().enumerate() {
                    let expected = if (3..27).contains(&x) && (3..29).contains(&y) {
                        [x as u8 + 7, y as u8 + 17, 95, 255]
                    } else { [0; 4] };
                    assert_eq!(*pixel, expected, "x={x}, y={y}");
                }
            }
            let combined = render_layers(16, 0., 1., Some(&background), None)?;
            assert_eq!(combined[17][11], rest[17][11]);
            assert_eq!(combined[16][16], cover[16][16]);
            assert_eq!(combined[8][8], cover[8][8]);
            assert_eq!(combined[13][12], [41, 79, 143, 255]);

            // 合成后的目标必须真的透明，而不是把前景淡出后留下不透明底图。
            let live = (-1912, 7);
            let reveal = |progress, position| render_layers(16, progress, 1., Some(&background), Some(position));
            let open = reveal(0., live)?;
            assert_eq!(open[17][11], [0; 4]);
            let contour = render_layers(16, 0., 0.20, Some(&background), Some(live))?;
            assert_eq!(contour[17][11], [0; 4]); // 低透明度轮廓不能留下旧桌面
            assert_eq!(contour[16][5], cover[16][5]);
            assert_eq!(open[8][8], cover[8][8]);       // 圆角外
            assert_eq!(open[16][16], cover[16][16]);   // 透明内容
            assert_eq!(open[16][5], cover[16][5]);     // 仅有底图
            let partial = reveal(0.189, live)?;
            for (actual, original) in partial[17][11].into_iter().zip(combined[17][11]) {
                assert!(actual.abs_diff(original / 2) <= 1);
            }
            let before = render_layers(16, 0.189, 1., Some(&background), None)?;
            assert_eq!(partial[16][5], before[16][5]); // 阴影
            assert_eq!(reveal(0.5, live)?, render_layers(16, 0.5, 1., Some(&background), None)?);
            // 同一进度反向返回时结果相同；焦点或位置失效时立即恢复为无透出状态。
            assert_eq!(reveal(0.189, live)?, partial);
            let shifted = reveal(0., (live.0 + 1, live.1))?;
            assert_eq!(shifted[17][8], combined[17][8]);   // 真窗外
            assert_eq!(shifted[8][10], combined[8][10]);   // 真窗圆角外
            assert_eq!(shifted[17][24], combined[17][24]); // 变形网格外
            assert_eq!(reveal(0., (live.0 + 3, live.1))?, combined); // 偏差超限
            assert_eq!(reveal(0., (live.0 + 4, live.1))?, combined); // 底图放不下
            assert_eq!(render_layers(16, 0., 1., Some(&background), None)?, combined);
            drop(background);
            assert!(RestoreBackground::new(&dev, (-1920, -1), (32, 32), &image, (-1921, 2)).is_err());
            assert_eq!(render_layers(16, 0., 1., None, Some(live))?, rest);
        }
        Ok(())
    }

    #[test]
    fn warm_targets_include_msaa_and_both_swap_buffers() {
        assert!(fits_warm_target_budget((1926, 1086)));
        assert!(fits_warm_target_budget((2048, 1024)));
        assert!(!fits_warm_target_budget((2048, 1025)));
        assert!(!fits_warm_target_budget((3120, 2080)));
        assert!(!fits_warm_target_budget((u32::MAX, u32::MAX)));
    }
}
