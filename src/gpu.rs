use std::sync::Arc;

use thiserror::Error;
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

use crate::render::{Encoding, Output, Renderer};
use crate::settings::{OutputMode, Settings};
use crate::ui::Response;
use crate::view::Placement;

#[derive(Error, Debug)]
pub enum GpuError {
    #[error("the window surface could not be created: {0}")]
    Surface(#[from] wgpu::CreateSurfaceError),
    #[error("no graphics adapter can show the window: {0}")]
    Adapter(#[from] wgpu::RequestAdapterError),
    #[error("the graphics device could not be opened: {0}")]
    Device(#[from] wgpu::RequestDeviceError),
    #[error("the graphics adapter {0} cannot draw to the window")]
    Unsupported(String),
}

#[derive(Clone, Copy)]
struct OutputTarget {
    mode: OutputMode,
    format: wgpu::TextureFormat,
    color_space: wgpu::SurfaceColorSpace,
    encode_srgb: bool,
}

pub struct Gpu {
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    backend: String,
    outputs: Vec<OutputTarget>,
    output_index: usize,
    white_nits: f32,
    peak_nits: Option<f32>,
    pub renderer: Renderer,
    pub window: Arc<dyn Window>,
}

fn available_outputs(caps: &wgpu::SurfaceCapabilities) -> Vec<OutputTarget> {
    let supports = |format: wgpu::TextureFormat, space: wgpu::SurfaceColorSpaces| {
        caps.format_capabilities
            .iter()
            .any(|f| f.format == format && f.color_spaces.contains(space))
    };
    let mut outputs = Vec::new();
    if supports(
        wgpu::TextureFormat::Rgba16Float,
        wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
    ) {
        outputs.push(OutputTarget {
            mode: OutputMode::ScRgb,
            format: wgpu::TextureFormat::Rgba16Float,
            color_space: wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
            encode_srgb: false,
        });
    }
    if supports(
        wgpu::TextureFormat::Rgb10a2Unorm,
        wgpu::SurfaceColorSpaces::BT2100_PQ,
    ) {
        outputs.push(OutputTarget {
            mode: OutputMode::Pq,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            color_space: wgpu::SurfaceColorSpace::Bt2100Pq,
            encode_srgb: false,
        });
    }
    let sdr_format = caps
        .formats
        .iter()
        .copied()
        .find(|f| f.is_srgb() && supports(*f, wgpu::SurfaceColorSpaces::SRGB));
    let sdr = sdr_format
        .map(|format| (format, false))
        .or_else(|| caps.formats.first().map(|format| (*format, true)));
    outputs.extend(sdr.map(|(format, encode_srgb)| OutputTarget {
        mode: OutputMode::Sdr,
        format,
        color_space: wgpu::SurfaceColorSpace::Srgb,
        encode_srgb,
    }));
    outputs
}

fn environment_output() -> Option<OutputMode> {
    OutputMode::parse(&std::env::var("ZESTVIEW_OUTPUT").ok()?)
}

fn environment_white() -> Option<f32> {
    std::env::var("ZESTVIEW_WHITE_NITS")
        .ok()?
        .parse::<f32>()
        .ok()
        .filter(|nits| nits.is_finite())
}

fn request_adapter(
    instance: &wgpu::Instance,
    surface: &wgpu::Surface<'static>,
) -> Result<wgpu::Adapter, wgpu::RequestAdapterError> {
    let request = |force_fallback_adapter: bool| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(surface),
            force_fallback_adapter,
            ..Default::default()
        }))
    };
    request(false).or_else(|error| request(true).map_err(|_| error))
}

impl Gpu {
    pub fn new(
        event_loop: &dyn ActiveEventLoop,
        window: Arc<dyn Window>,
        settings: &Settings,
        wake: impl Fn() + Clone + Send + Sync + 'static,
    ) -> Result<Self, GpuError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle(
            Box::new(event_loop.owned_display_handle()),
        ));
        let surface = instance.create_surface(window.clone())?;
        let adapter = request_adapter(&instance, &surface)?;
        let info = adapter.get_info();
        let backend = format!("{:?} · {}", info.backend, info.name);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_limits: adapter.limits(),
                ..Default::default()
            }))?;
        device.on_uncaptured_error(Arc::new(|error: wgpu::Error| {
            eprintln!("graphics error: {error}");
        }));

        let outputs = available_outputs(&surface.get_capabilities(&adapter));
        let output_index = environment_output()
            .or(settings.output)
            .and_then(|mode| outputs.iter().position(|o| o.mode == mode))
            .unwrap_or(0);
        let size = window.surface_size();
        let size = (size.width.max(1), size.height.max(1));
        let config = surface.get_default_config(&adapter, size.0, size.1);
        let (Some(mut config), Some(target)) = (config, outputs.get(output_index).copied()) else {
            return Err(GpuError::Unsupported(info.name));
        };
        config.format = target.format;
        config.color_space = target.color_space;
        surface.configure(&device, &config);
        let mut white = settings.clone();
        white.set_white(environment_white().unwrap_or(settings.white_nits));
        let output = output(&target, white.white_nits, settings.peak_nits);
        let scale = window.scale_factor() as f32;
        let renderer = Renderer::new(&adapter, device, queue, size, scale, output, wake);
        Ok(Self {
            instance,
            surface,
            config,
            backend,
            outputs,
            output_index,
            white_nits: white.white_nits,
            peak_nits: settings.peak_nits,
            renderer,
            window,
        })
    }

    pub fn size(&self) -> (f32, f32) {
        (self.config.width as f32, self.config.height as f32)
    }

    pub fn max_texture_size(&self) -> u32 {
        self.renderer.device.limits().max_texture_dimension_2d
    }

    pub fn backend_label(&self) -> &str {
        &self.backend
    }

    pub fn output_mode(&self) -> OutputMode {
        self.outputs[self.output_index].mode
    }

    pub fn output_modes(&self) -> Vec<OutputMode> {
        self.outputs.iter().map(|o| o.mode).collect()
    }

    pub fn cycle_output(&mut self) {
        self.select_output((self.output_index + 1) % self.outputs.len());
    }

    pub fn set_output(&mut self, mode: OutputMode) {
        if let Some(index) = self.outputs.iter().position(|o| o.mode == mode) {
            self.select_output(index);
        }
    }

    fn select_output(&mut self, index: usize) {
        self.output_index = index;
        let target = self.outputs[index];
        self.config.format = target.format;
        self.config.color_space = target.color_space;
        self.configure();
        self.update_output();
    }

    fn configure(&self) {
        self.surface.configure(&self.renderer.device, &self.config);
    }

    fn update_output(&mut self) {
        let target = self.outputs[self.output_index];
        self.renderer
            .set_output(output(&target, self.white_nits, self.peak_nits));
    }

    pub fn white_nits(&self) -> f32 {
        self.white_nits
    }

    pub fn set_white(&mut self, nits: f32) {
        self.white_nits = nits;
        self.update_output();
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.configure();
        self.renderer.resize((width, height));
    }

    pub fn render(&mut self, placement: Option<Placement>) -> Option<Response> {
        let mut suboptimal = false;
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) => frame,
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                suboptimal = true;
                frame
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.configure();
                self.window.request_redraw();
                return None;
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                match self.instance.create_surface(self.window.clone()) {
                    Ok(surface) => {
                        self.surface = surface;
                        self.configure();
                        self.window.request_redraw();
                    }
                    Err(error) => eprintln!("the window surface was lost: {error}"),
                }
                return None;
            }
            wgpu::CurrentSurfaceTexture::Timeout => {
                self.window.request_redraw();
                return None;
            }
            _ => return None,
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let response = self.renderer.render(placement, &view);
        self.window.pre_present_notify();
        self.renderer.queue.present(frame);
        if suboptimal {
            self.configure();
        }
        Some(response)
    }
}

fn output(target: &OutputTarget, white_nits: f32, peak_nits: Option<f32>) -> Output {
    Output {
        encoding: match target.mode {
            OutputMode::Sdr => Encoding::Sdr,
            OutputMode::ScRgb => Encoding::ScRgb,
            OutputMode::Pq => Encoding::Pq,
        },
        format: target.format,
        encode_srgb: target.encode_srgb,
        white_nits,
        peak_nits,
    }
}
