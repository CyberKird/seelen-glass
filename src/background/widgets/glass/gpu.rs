//! Direct3D 11 + DirectComposition side of the glass engine.
//!
//! One device is shared by every glass surface. Each surface owns a flip-model
//! swap chain bound to its click-through plate window through DirectComposition
//! (premultiplied alpha, so everything outside the shapes stays see-through),
//! plus the backdrop texture and a small frost (blur) chain.

use windows::{
    Win32::{
        Foundation::{HMODULE, HWND},
        Graphics::Gdi::HMONITOR,
        Graphics::{
            Direct3D::{
                D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0,
                D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
                Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile},
                ID3DBlob,
            },
            Direct3D11::*,
            DirectComposition::{
                DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget,
                IDCompositionVisual,
            },
            Dxgi::{
                Common::*, CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT,
                DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
                DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter,
                IDXGIDevice, IDXGIFactory2, IDXGIOutput, IDXGISwapChain1,
            },
        },
    },
    core::{Interface, PCSTR, s},
};

use crate::error::Result;

const SHADER_SOURCE: &str = include_str!("glass.hlsl");

/// Optional override of the shader, read at runtime so the look can be tuned
/// without rebuilding: %APPDATA%\com.seelen.seelen-ui\liquid-glass.hlsl
pub fn override_path() -> Option<std::path::PathBuf> {
    std::env::var_os("APPDATA").map(|appdata| {
        std::path::PathBuf::from(appdata)
            .join("com.seelen.seelen-ui")
            .join("liquid-glass.hlsl")
    })
}

fn shader_source() -> String {
    override_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        // an override written for an older constant layout would read garbage: ignore it
        .filter(|source| source.contains("ps_glass") && source.contains("surfaceOffset"))
        .unwrap_or_else(|| SHADER_SOURCE.to_owned())
}
pub const MAX_SHAPES: usize = 8;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FrameConstants {
    pub window_origin: [f32; 2],
    pub region_origin: [f32; 2],
    pub region_size: [f32; 2],
    pub shape_count: f32,
    pub time: f32,
    /// where the swap chain's top-left pixel is in the plate window (surface px)
    pub surface_offset: [f32; 2],
    pub pad: [f32; 2],
    pub rects: [[f32; 4]; MAX_SHAPES],
    pub geo: [[f32; 4]; MAX_SHAPES],
    pub look: [[f32; 4]; MAX_SHAPES],
    pub tints: [[f32; 4]; MAX_SHAPES],
    /// fusion with the glass of another widget: smooth union radius (px, 0 =
    /// alone), clip line y (surface px), side of the line kept (1 below, -1
    /// above, 0 none), 1 = ghost (melts into the others, is not drawn itself)
    pub fuse: [[f32; 4]; MAX_SHAPES],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BlurConstants {
    texel: [f32; 2],
    pad: [f32; 2],
}

pub struct Gpu {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    factory: IDXGIFactory2,
    pub dcomp: IDCompositionDevice,
    vs: ID3D11VertexShader,
    ps_down: ID3D11PixelShader,
    ps_up: ID3D11PixelShader,
    ps_glass: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    /// the glass pass only rasterizes the pixels the shapes can reach
    scissor: ID3D11RasterizerState,
    cb_frame: ID3D11Buffer,
    cb_blur: ID3D11Buffer,
    /// the adapter's outputs by monitor, to pace motion on the right monitor's vblank
    adapter: IDXGIAdapter,
    outputs: std::cell::RefCell<Vec<(isize, IDXGIOutput)>>,
    instant_vblanks: std::cell::Cell<u32>,
}

/// A render target that can also be sampled.
struct Target {
    width: u32,
    height: u32,
    rtv: ID3D11RenderTargetView,
    srv: ID3D11ShaderResourceView,
}

/// The backdrop of one surface: the captured pixels and their frosted copy.
pub struct Backdrop {
    width: u32,
    height: u32,
    rgba: bool,
    sharp: ID3D11Texture2D,
    sharp_srv: ID3D11ShaderResourceView,
    /// down chain (1/2, 1/4, 1/8) followed by the up chain (1/4, 1/2)
    chain: Vec<Target>,
}

/// The swap chain shown on a plate window. It only covers the part of the window
/// the glass can reach (shapes plus shadow), placed there by the visual's offset.
pub struct Presenter {
    width: u32,
    height: u32,
    /// top-left of the swap chain in the plate window (px)
    offset: (i32, i32),
    swap: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    _target: IDCompositionTarget,
    visual: IDCompositionVisual,
}

/// A rectangle in plate window pixels: left, top, right, bottom.
pub type PxRect = [i32; 4];

fn compile(source: &str, entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let result = unsafe {
        D3DCompile(
            source.as_ptr() as _,
            source.len(),
            s!("glass.hlsl"),
            None,
            None,
            entry,
            target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(err) = result {
        let message = errors
            .map(|blob| unsafe {
                let bytes = std::slice::from_raw_parts(
                    blob.GetBufferPointer() as *const u8,
                    blob.GetBufferSize(),
                );
                String::from_utf8_lossy(bytes).into_owned()
            })
            .unwrap_or_default();
        return Err(format!("glass shader failed to compile: {err:?} {message}").into());
    }
    code.ok_or_else(|| "glass shader produced no code".into())
}

type Shaders = (
    ID3D11VertexShader,
    ID3D11PixelShader,
    ID3D11PixelShader,
    ID3D11PixelShader,
);

fn build_shaders(device: &ID3D11Device, source: &str) -> Result<Shaders> {
    unsafe {
        let vs_blob = compile(source, s!("vs_main"), s!("vs_5_0"))?;
        let mut vs = None;
        device.CreateVertexShader(blob_bytes(&vs_blob), None, Some(&mut vs))?;
        let pixel = |entry: PCSTR| -> Result<ID3D11PixelShader> {
            let blob = compile(source, entry, s!("ps_5_0"))?;
            let mut ps = None;
            device.CreatePixelShader(blob_bytes(&blob), None, Some(&mut ps))?;
            Ok(ps.ok_or("no pixel shader")?)
        };
        Ok((
            vs.ok_or("no vertex shader")?,
            pixel(s!("ps_down"))?,
            pixel(s!("ps_up"))?,
            pixel(s!("ps_glass"))?,
        ))
    }
}

fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
    }
}

impl Gpu {
    pub fn new() -> Result<Self> {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )?;
            let device = device.ok_or("no d3d11 device")?;
            let ctx = ctx.ok_or("no d3d11 context")?;

            let dxgi_device: IDXGIDevice = device.cast()?;
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)?;
            let adapter = dxgi_device.GetAdapter()?;

            let (vs, ps_down, ps_up, ps_glass) = match build_shaders(&device, &shader_source()) {
                Ok(shaders) => shaders,
                // a broken override must never take the glass down: fall back to the built-in one
                Err(_) => build_shaders(&device, SHADER_SOURCE)?,
            };

            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            device.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;

            let raster_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: true.into(),
                ScissorEnable: true.into(),
                ..Default::default()
            };
            let mut scissor = None;
            device.CreateRasterizerState(&raster_desc, Some(&mut scissor))?;

            let cb = |size: usize| -> Result<ID3D11Buffer> {
                let desc = D3D11_BUFFER_DESC {
                    ByteWidth: size.div_ceil(16) as u32 * 16,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    ..Default::default()
                };
                let mut buffer = None;
                device.CreateBuffer(&desc, None, Some(&mut buffer))?;
                Ok(buffer.ok_or("no constant buffer")?)
            };
            let cb_frame = cb(std::mem::size_of::<FrameConstants>())?;
            let cb_blur = cb(std::mem::size_of::<BlurConstants>())?;

            Ok(Self {
                device,
                ctx,
                factory,
                dcomp,
                vs,
                ps_down,
                ps_up,
                ps_glass,
                sampler: sampler.ok_or("no sampler")?,
                scissor: scissor.ok_or("no rasterizer state")?,
                cb_frame,
                cb_blur,
                adapter,
                outputs: std::cell::RefCell::new(Vec::new()),
                instant_vblanks: std::cell::Cell::new(0),
            })
        }
    }

    /// Waits for the next vblank of `monitor` (the one a motion plays on). Falls back to
    /// the compositor clock when the monitor is unknown, on another adapter or asleep.
    pub fn wait_vblank(&self, monitor: Option<HMONITOR>) {
        let output = monitor.and_then(|monitor| {
            let find = |list: &Vec<(isize, IDXGIOutput)>| {
                list.iter()
                    .find(|(m, _)| *m == monitor.0 as isize)
                    .map(|(_, o)| o.clone())
            };
            if let Some(found) = find(&self.outputs.borrow()) {
                return Some(found);
            }
            // displays changed (or first use): list the adapter's outputs again
            let mut list = Vec::new();
            let mut i = 0;
            while let Ok(output) = unsafe { self.adapter.EnumOutputs(i) } {
                if let Ok(desc) = unsafe { output.GetDesc() } {
                    list.push((desc.Monitor.0 as isize, output));
                }
                i += 1;
            }
            let found = find(&list);
            *self.outputs.borrow_mut() = list;
            found
        });
        if let Some(output) = output {
            let start = std::time::Instant::now();
            if unsafe { output.WaitForVBlank() }.is_ok() {
                // a wait that returns at once now and then is a vblank that was just due;
                // several in a row is a monitor that is off: use the compositor instead
                let instant = start.elapsed() < std::time::Duration::from_micros(200);
                let streak = if instant {
                    self.instant_vblanks.get() + 1
                } else {
                    0
                };
                self.instant_vblanks.set(streak);
                if streak < 3 {
                    return;
                }
            }
            self.instant_vblanks.set(0);
            self.outputs.borrow_mut().clear();
        }
        unsafe {
            let _ = windows::Win32::Graphics::Dwm::DwmFlush();
        }
    }

    /// Recompiles the shader from the override file (or the built-in one).
    pub fn reload_shaders(&mut self) -> Result<()> {
        let (vs, ps_down, ps_up, ps_glass) = build_shaders(&self.device, &shader_source())?;
        self.vs = vs;
        self.ps_down = ps_down;
        self.ps_up = ps_up;
        self.ps_glass = ps_glass;
        Ok(())
    }

    fn write_buffer<T: Copy>(&self, buffer: &ID3D11Buffer, value: &T) -> Result<()> {
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx
                .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            std::ptr::copy_nonoverlapping(
                value as *const T as *const u8,
                mapped.pData as *mut u8,
                std::mem::size_of::<T>(),
            );
            self.ctx.Unmap(buffer, 0);
        }
        Ok(())
    }

    fn target(&self, width: u32, height: u32) -> Result<Target> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width.max(1),
            Height: height.max(1),
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..Default::default()
        };
        unsafe {
            let mut tex = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.ok_or("no texture")?;
            let mut rtv = None;
            self.device
                .CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
            let mut srv = None;
            self.device
                .CreateShaderResourceView(&tex, None, Some(&mut srv))?;
            Ok(Target {
                width: width.max(1),
                height: height.max(1),
                rtv: rtv.ok_or("no rtv")?,
                srv: srv.ok_or("no srv")?,
            })
        }
    }

    pub fn backdrop(&self, width: u32, height: u32, rgba: bool) -> Result<Backdrop> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width.max(1),
            Height: height.max(1),
            MipLevels: 1,
            ArraySize: 1,
            Format: if rgba {
                DXGI_FORMAT_R8G8B8A8_UNORM
            } else {
                DXGI_FORMAT_B8G8R8A8_UNORM
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let (sharp, sharp_srv) = unsafe {
            let mut tex = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex: ID3D11Texture2D = tex.ok_or("no texture")?;
            let mut srv = None;
            self.device
                .CreateShaderResourceView(&tex, None, Some(&mut srv))?;
            (tex, srv.ok_or("no srv")?)
        };

        let mut chain = Vec::new();
        let sizes = [2u32, 4, 8, 4, 2];
        for div in sizes {
            chain.push(self.target(width.div_ceil(div), height.div_ceil(div))?);
        }
        Ok(Backdrop {
            width,
            height,
            rgba,
            sharp,
            sharp_srv,
            chain,
        })
    }

    /// A swap chain for the plate window, covering `area` (window px) of it.
    pub fn presenter(&self, hwnd: HWND, area: PxRect) -> Result<Presenter> {
        let width = (area[2] - area[0]).max(1) as u32;
        let height = (area[3] - area[1]).max(1) as u32;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        unsafe {
            let swap = self
                .factory
                .CreateSwapChainForComposition(&self.device, &desc, None)?;
            let target = self.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = self.dcomp.CreateVisual()?;
            visual.SetContent(&swap)?;
            visual.SetOffsetX2(area[0] as f32)?;
            visual.SetOffsetY2(area[1] as f32)?;
            target.SetRoot(&visual)?;
            self.dcomp.Commit()?;
            let mut presenter = Presenter {
                width,
                height,
                offset: (area[0], area[1]),
                swap,
                rtv: None,
                _target: target,
                visual,
            };
            self.bind_back_buffer(&mut presenter)?;
            Ok(presenter)
        }
    }

    fn bind_back_buffer(&self, presenter: &mut Presenter) -> Result<()> {
        unsafe {
            let buffer: ID3D11Texture2D = presenter.swap.GetBuffer(0)?;
            let mut rtv = None;
            self.device
                .CreateRenderTargetView(&buffer, None, Some(&mut rtv))?;
            presenter.rtv = rtv;
        }
        Ok(())
    }

    /// Moves / resizes the swap chain to cover `area` (window px) of the plate.
    pub fn resize(&self, presenter: &mut Presenter, area: PxRect) -> Result<()> {
        let offset = (area[0], area[1]);
        if presenter.offset != offset {
            unsafe {
                presenter.visual.SetOffsetX2(offset.0 as f32)?;
                presenter.visual.SetOffsetY2(offset.1 as f32)?;
                self.dcomp.Commit()?;
            }
            presenter.offset = offset;
        }
        let width = (area[2] - area[0]).max(1) as u32;
        let height = (area[3] - area[1]).max(1) as u32;
        if presenter.width == width && presenter.height == height {
            return Ok(());
        }
        presenter.rtv = None;
        unsafe {
            self.ctx.OMSetRenderTargets(None, None);
            self.ctx.Flush();
            presenter.swap.ResizeBuffers(
                0,
                width,
                height,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;
        }
        presenter.width = width;
        presenter.height = height;
        self.bind_back_buffer(presenter)
    }

    /// Uploads freshly captured pixels and rebuilds the frost chain.
    pub fn upload(&self, backdrop: &Backdrop, pixels: &[u8]) -> Result<()> {
        if pixels.len() < (backdrop.width * backdrop.height * 4) as usize {
            return Err("backdrop pixels are smaller than the texture".into());
        }
        unsafe {
            self.ctx.UpdateSubresource(
                &backdrop.sharp,
                0,
                None,
                pixels.as_ptr() as _,
                backdrop.width * 4,
                0,
            );

            self.ctx
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.ctx.RSSetState(None);
            self.ctx.VSSetShader(&self.vs, None);
            self.ctx
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.ctx
                .PSSetConstantBuffers(1, Some(&[Some(self.cb_blur.clone())]));

            let mut source_srv = backdrop.sharp_srv.clone();
            let mut source_size = (backdrop.width, backdrop.height);
            for (index, target) in backdrop.chain.iter().enumerate() {
                let going_down = index < 3;
                self.write_buffer(
                    &self.cb_blur,
                    &BlurConstants {
                        texel: [1.0 / source_size.0 as f32, 1.0 / source_size.1 as f32],
                        pad: [0.0; 2],
                    },
                )?;
                self.ctx.PSSetShaderResources(0, Some(&[None]));
                self.ctx
                    .OMSetRenderTargets(Some(&[Some(target.rtv.clone())]), None);
                self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    Width: target.width as f32,
                    Height: target.height as f32,
                    MaxDepth: 1.0,
                    ..Default::default()
                }]));
                self.ctx.PSSetShader(
                    if going_down {
                        &self.ps_down
                    } else {
                        &self.ps_up
                    },
                    None,
                );
                self.ctx
                    .PSSetShaderResources(0, Some(&[Some(source_srv.clone())]));
                self.ctx.Draw(3, 0);
                source_srv = target.srv.clone();
                source_size = (target.width, target.height);
            }
            self.ctx.PSSetShaderResources(0, Some(&[None]));
            self.ctx.OMSetRenderTargets(None, None);
        }
        Ok(())
    }

    /// Draws the glass shapes onto the plate and presents it. Only `reach` (window px)
    /// is rasterized: outside it every pixel is transparent (the clear colour).
    pub fn draw(
        &self,
        presenter: &Presenter,
        backdrop: &Backdrop,
        frame: &FrameConstants,
        reach: PxRect,
    ) -> Result<()> {
        let Some(rtv) = &presenter.rtv else {
            return Ok(());
        };
        let mut frame = *frame;
        frame.surface_offset = [presenter.offset.0 as f32, presenter.offset.1 as f32];
        let clip = |v: i32, max: u32| v.clamp(0, max as i32);
        let scissor = windows::Win32::Foundation::RECT {
            left: clip(reach[0] - presenter.offset.0, presenter.width),
            top: clip(reach[1] - presenter.offset.1, presenter.height),
            right: clip(reach[2] - presenter.offset.0, presenter.width),
            bottom: clip(reach[3] - presenter.offset.1, presenter.height),
        };
        unsafe {
            self.write_buffer(&self.cb_frame, &frame)?;
            self.ctx.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0]);
            self.ctx
                .OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: presenter.width as f32,
                Height: presenter.height as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]));
            self.ctx
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.ctx.RSSetState(&self.scissor);
            self.ctx.RSSetScissorRects(Some(&[scissor]));
            self.ctx.VSSetShader(&self.vs, None);
            self.ctx.PSSetShader(&self.ps_glass, None);
            self.ctx
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.ctx
                .PSSetConstantBuffers(0, Some(&[Some(self.cb_frame.clone())]));
            let frost = backdrop
                .chain
                .last()
                .map(|t| t.srv.clone())
                .unwrap_or_else(|| backdrop.sharp_srv.clone());
            self.ctx
                .PSSetShaderResources(0, Some(&[Some(backdrop.sharp_srv.clone()), Some(frost)]));
            self.ctx.Draw(3, 0);
            self.ctx.PSSetShaderResources(0, Some(&[None, None]));
            self.ctx.OMSetRenderTargets(None, None);
            presenter.swap.Present(0, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }
}

impl Backdrop {
    pub fn matches(&self, width: u32, height: u32, rgba: bool) -> bool {
        self.width == width && self.height == height && self.rgba == rgba
    }
}
