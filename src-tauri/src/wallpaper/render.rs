use std::time::Duration;

use windows::core::{s, Error, Interface, Result, PCSTR};
use windows::Win32::Foundation::{DXGI_STATUS_OCCLUDED, E_FAIL, HWND};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_HARDWARE, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use super::{video::Video, Request};
use crate::config::{Material, WallpaperMode, WallpaperPreset};
use crate::ui::tokens::Theme;

enum Content {
    Shader(Shader),
    Video(Box<Video>),
    Static { context: ID3D11DeviceContext, texture: ID3D11Texture2D, source: ID3D11Texture2D },
}

pub(super) struct Renderer {
    // Keep the compositor and its target alive through the last Present.
    _compositor: IDCompositionDevice,
    _root: IDCompositionTarget,
    swap: IDXGISwapChain1,
    mode: Content,
}

impl Renderer {
    pub(super) fn new(hwnd: HWND, request: &Request) -> Result<Self> {
        let (mut device, mut context) = (None, None);
        let mut flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        if request.config.mode == WallpaperMode::Video {
            flags |= D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        }
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let device = device.ok_or_else(|| Error::new(E_FAIL, "D3D11 returned no device"))?;
        let context =
            context.ok_or_else(|| Error::new(E_FAIL, "D3D11 returned no device context"))?;
        let dxgi: IDXGIDevice = device.cast()?;
        let width = (request.bounds.right - request.bounds.left).max(1) as u32;
        let height = (request.bounds.bottom - request.bounds.top).max(1) as u32;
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
        let adapter = unsafe { dxgi.GetAdapter()? };
        let factory: IDXGIFactory2 = unsafe { adapter.GetParent()? };
        let swap = unsafe { factory.CreateSwapChainForComposition(&device, &desc, None)? };
        let compositor: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi)? };
        let root = unsafe { compositor.CreateTargetForHwnd(hwnd, true)? };
        let visual = unsafe { compositor.CreateVisual()? };
        unsafe {
            visual.SetContent(&swap)?;
            root.SetRoot(&visual)?;
            compositor.Commit()?;
        }
        let texture = unsafe { swap.GetBuffer::<ID3D11Texture2D>(0)? };
        let mode = match request.config.mode {
            WallpaperMode::InkShader => {
                Content::Shader(Shader::new(&device, context, &texture, desc, request)?)
            }
            WallpaperMode::Video => Content::Video(Box::new(Video::new(
                &device,
                &context,
                texture,
                desc,
                &request.config.video_path,
            )?)),
            WallpaperMode::Static => {
                let path = request.image.as_deref().ok_or_else(|| Error::from(E_FAIL))?;
                let image = super::cache::raster(path, request.bounds, &request.monitors)?;
                let init = D3D11_SUBRESOURCE_DATA {
                    pSysMem: image.pbgra.as_ptr().cast(),
                    SysMemPitch: image.width * 4,
                    SysMemSlicePitch: 0,
                };
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: width, Height: height, MipLevels: 1, ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_IMMUTABLE, ..D3D11_TEXTURE2D_DESC::default()
                };
                let mut source = None;
                unsafe { device.CreateTexture2D(&desc, Some(&init), Some(&mut source))?; }
                Content::Static { context, texture, source: source.ok_or_else(|| Error::from(E_FAIL))? }
            }
        };
        Ok(Self {
            _compositor: compositor,
            _root: root,
            swap,
            mode,
        })
    }

    pub(super) fn occluded(&self) -> Result<bool> {
        let status = unsafe { self.swap.Present(0, DXGI_PRESENT_TEST) };
        status.ok()?;
        Ok(status == DXGI_STATUS_OCCLUDED)
    }

    pub(super) fn draw(&mut self, elapsed: Duration) -> Result<Option<bool>> {
        match &mut self.mode {
            Content::Static { context, texture, source } => unsafe { context.CopyResource(&*texture, &*source); },
            Content::Shader(shader) => shader.draw(elapsed),
            Content::Video(video) => {
                if !video.draw(elapsed)? {
                    return Ok(None);
                }
            }
        }
        let status = unsafe { self.swap.Present(1, DXGI_PRESENT(0)) };
        status.ok()?;
        Ok(Some(status == DXGI_STATUS_OCCLUDED))
    }
}

struct Shader {
    context: ID3D11DeviceContext,
    pixel: ID3D11PixelShader,
    vertex: ID3D11VertexShader,
    uniforms: ID3D11Buffer,
    target: ID3D11RenderTargetView,
    viewport: D3D11_VIEWPORT,
    palette: [[f32; 4]; 3],
    meter: Option<AudioMeter>,
}

impl Shader {
    fn new(
        device: &ID3D11Device,
        context: ID3D11DeviceContext,
        texture: &ID3D11Texture2D,
        size: DXGI_SWAP_CHAIN_DESC1,
        request: &Request,
    ) -> Result<Self> {
        let preset = request.config.shader_preset;
        let entry = match preset {
            WallpaperPreset::Topographic => s!("topographic"),
            WallpaperPreset::InkEmbers => s!("ink_embers"),
            WallpaperPreset::AudioWaves => s!("audio_waves"),
        };
        let pixel_code = compile(entry, s!("ps_5_0"))?;
        let vertex_code = compile(s!("fullscreen"), s!("vs_5_0"))?;
        let (mut pixel, mut vertex, mut uniforms, mut target) = (None, None, None, None);
        let bytes = |blob: &ID3DBlob| unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
        };
        unsafe {
            device.CreatePixelShader(bytes(&pixel_code), None, Some(&mut pixel))?;
            device.CreateVertexShader(bytes(&vertex_code), None, Some(&mut vertex))?;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: 64,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut uniforms),
            )?;
            device.CreateRenderTargetView(texture, None, Some(&mut target))?;
        }
        let pal = Theme::new(request.theme, Material::Glass, 38).palette;
        let rgba = |color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F| {
            [color.r, color.g, color.b, color.a]
        };
        Ok(Self {
            context,
            pixel: pixel.ok_or(E_FAIL)?,
            vertex: vertex.ok_or(E_FAIL)?,
            uniforms: uniforms.ok_or(E_FAIL)?,
            target: target.ok_or(E_FAIL)?,
            viewport: D3D11_VIEWPORT {
                Width: size.Width as f32,
                Height: size.Height as f32,
                MaxDepth: 1.0,
                ..Default::default()
            },
            palette: [rgba(pal.surface), rgba(pal.ink), rgba(pal.accent)],
            meter: (preset == WallpaperPreset::AudioWaves).then(AudioMeter::default),
        })
    }

    fn draw(&mut self, elapsed: Duration) {
        let level = self.meter.as_mut().map_or(0.0, AudioMeter::level);
        let values = [
            [
                elapsed.as_secs_f32() % 3600.0,
                self.viewport.Width / self.viewport.Height,
                level,
                0.0,
            ],
            self.palette[0],
            self.palette[1],
            self.palette[2],
        ];
        unsafe {
            self.context
                .UpdateSubresource(&self.uniforms, 0, None, values.as_ptr().cast(), 0, 0);
            self.context
                .OMSetRenderTargets(Some(&[Some(self.target.clone())]), None);
            self.context.RSSetViewports(Some(&[self.viewport]));
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(&self.vertex, None);
            self.context.PSSetShader(&self.pixel, None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.uniforms.clone())]));
            self.context.Draw(3, 0);
        }
    }
}

fn compile(entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let source = include_bytes!("ink.hlsl");
    let (mut code, mut diagnostics) = (None, None);
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            s!("ink.hlsl"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut diagnostics),
        )
    };
    if let (Err(error), Some(blob)) = (&result, diagnostics) {
        let bytes = unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())
        };
        return Err(Error::new(
            error.code(),
            String::from_utf8_lossy(bytes).trim_end_matches('\0'),
        ));
    }
    result?;
    code.ok_or_else(|| Error::new(E_FAIL, "D3DCompile returned no shader bytecode"))
}

#[derive(Default)]
struct AudioMeter {
    id: Option<String>,
    meter: Option<IAudioMeterInformation>,
    last: f32,
}

impl AudioMeter {
    fn level(&mut self) -> f32 {
        let id = crate::audio_devices::default_output();
        if self.id != id {
            self.meter = id.as_ref().and_then(|id| {
                let wide: Vec<u16> = id.encode_utf16().chain([0]).collect();
                unsafe {
                    let enumerator: IMMDeviceEnumerator =
                        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
                    let endpoint = enumerator
                        .GetDevice(windows::core::PCWSTR(wide.as_ptr()))
                        .ok()?;
                    endpoint.Activate(CLSCTX_ALL, None).ok()
                }
            });
            self.id = id;
        }
        let next = self
            .meter
            .as_ref()
            .and_then(|meter| unsafe { meter.GetPeakValue().ok() })
            .unwrap_or(0.0);
        self.last = (self.last * 0.86).max(next.clamp(0.0, 1.0));
        self.last
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an interactive Windows desktop with D3D11 hardware"]
    fn shader_and_optional_video_render_through_directcomposition() {
        use crate::config::WallpaperConfig;
        use windows::core::w;
        use windows::Win32::Foundation::RECT;
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        use windows::Win32::UI::WindowsAndMessaging::*;

        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let _apartment = crate::wallpaper::Apartment;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Margin wallpaper smoke test"),
                WS_POPUP,
                0,
                0,
                320,
                180,
                HWND::default(),
                None,
                None,
                None,
            )
            .unwrap()
        };
        let host = crate::wallpaper::DesktopWindow(hwnd);
        let mut request = Request {
            config: WallpaperConfig {
                mode: WallpaperMode::InkShader,
                ..WallpaperConfig::default()
            },
            theme: crate::config::ColorMode::Dark,
            bounds: RECT {
                left: 0,
                top: 0,
                right: 320,
                bottom: 180,
            },
            monitors: Vec::new(),
            image: None,
        };
        {
            let shell = std::env::var_os("MARGIN_WALLPAPER_SMOKE_SHELL").map(|_| {
                let window = crate::wallpaper::DesktopWindow::create(request.bounds).unwrap();
                let parent = unsafe { GetParent(window.0).unwrap() };
                let mut class = [0u16; 32];
                let len = unsafe { GetClassNameW(parent, &mut class) };
                let class = String::from_utf16_lossy(&class[..len as usize]);
                assert!(matches!(class.as_str(), "Progman" | "WorkerW"));
                println!("Wallpaper shell parent: {class}");
                window
            });
            let mut renderer = Renderer::new(shell.as_ref().unwrap_or(&host).0, &request).unwrap();
            assert!(renderer.draw(Duration::ZERO).unwrap().is_some());
        }
        if let Ok(path) = std::env::var("MARGIN_WALLPAPER_SMOKE_VIDEO") {
            request.config.mode = WallpaperMode::Video;
            request.config.video_path = path;
            let mut renderer = Renderer::new(host.0, &request).unwrap();
            let drawn = (0..12)
                .filter(|frame| {
                    renderer
                        .draw(Duration::from_millis(frame * 33))
                        .unwrap()
                        .is_some()
                })
                .count();
            assert!(drawn >= 2, "expected multiple decoded video frames");
        }
    }

    #[test]
    fn all_embedded_shader_entry_points_compile() {
        compile(s!("fullscreen"), s!("vs_5_0")).unwrap();
        for entry in [s!("topographic"), s!("ink_embers"), s!("audio_waves")] {
            compile(entry, s!("ps_5_0")).unwrap();
        }
    }
}
