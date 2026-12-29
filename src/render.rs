use std::collections::HashMap;
use std::sync::Arc;

use half::f16;

use crate::color::{IDENTITY, Matrix, REFERENCE_WHITE_NITS, Signal, Transfer, invert};
use crate::decode::{Content, Decoded};
use crate::gainmap::GainMap;
use crate::pixels::{Pixels, Samples};
use crate::tiles::{TileKey, TileLoader, TileSource, tile_rect, visible_tiles};
use crate::ui::{Response, Ui};
use crate::view::Placement;

pub const SCENE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const BACKGROUND: wgpu::Color = wgpu::Color {
    r: 0.012,
    g: 0.012,
    b: 0.015,
    a: 1.0,
};
const IMAGE_FLOATS: usize = 56;
const QUAD_FLOATS: usize = 8;
const MAX_QUADS: usize = 1024;
const SPARE_TILES: usize = 48;
const UPLOADS_PER_FRAME: usize = 12;
const NEAREST_FROM: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Sdr,
    ScRgb,
    Pq,
}

impl Encoding {
    fn code(self) -> u32 {
        match self {
            Encoding::Sdr => 0,
            Encoding::ScRgb => 1,
            Encoding::Pq => 2,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Output {
    pub encoding: Encoding,
    pub format: wgpu::TextureFormat,
    pub encode_srgb: bool,
    pub white_nits: f32,
    pub peak_nits: Option<f32>,
}

impl Output {
    pub fn headroom(&self) -> f32 {
        match (self.encoding, self.peak_nits) {
            (Encoding::Sdr, _) => 1.0,
            (_, Some(peak)) => (peak / self.white_nits).max(1.0),
            (_, None) => f32::INFINITY,
        }
    }
}

struct Layer {
    texture: wgpu::Texture,
    linear: wgpu::BindGroup,
    nearest: wgpu::BindGroup,
}

struct Staging {
    texture: wgpu::Texture,
    format: wgpu::TextureFormat,
}

struct TileSlot {
    layer: Option<Layer>,
    used: u64,
}

struct Shown {
    id: u64,
    base: Layer,
    base_density: f64,
    group: wgpu::BindGroup,
    gain: Option<GainUniform>,
    peak: f32,
    signal: Signal,
    detail: Option<Arc<dyn TileSource>>,
    slots: HashMap<TileKey, TileSlot>,
}

struct GainUniform {
    params: crate::gainmap::Params,
    space: Matrix,
}

struct Scene {
    view: wgpu::TextureView,
    group: wgpu::BindGroup,
}

#[derive(Debug, thiserror::Error)]
#[error("not enough graphics memory for this image")]
pub struct OutOfMemory;

pub struct Renderer {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub ui: Ui,
    output: Output,
    load_layout: wgpu::BindGroupLayout,
    load_uint_layout: wgpu::BindGroupLayout,
    output_layout: wgpu::BindGroupLayout,
    output_pipeline_layout: wgpu::PipelineLayout,
    output_pipeline: wgpu::RenderPipeline,
    output_buffer: wgpu::Buffer,
    scene: Scene,
    image_pipeline: wgpu::RenderPipeline,
    mip_pipeline: wgpu::RenderPipeline,
    linearize_float: wgpu::RenderPipeline,
    linearize_uint: wgpu::RenderPipeline,
    linearize_buffer: wgpu::Buffer,
    linear_sampler: wgpu::Sampler,
    nearest_sampler: wgpu::Sampler,
    image_buffer: wgpu::Buffer,
    quad_buffer: wgpu::Buffer,
    flat_curve: wgpu::TextureView,
    curve: Option<(Transfer, wgpu::TextureView)>,
    shown: Option<Shown>,
    staging: Option<Staging>,
    loader: TileLoader,
    next_id: u64,
    frame: u64,
    size: (u32, u32),
}

fn texture_entry(binding: u32, sample_type: wgpu::TextureSampleType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

impl Renderer {
    pub fn new(
        adapter: &wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        size: (u32, u32),
        scale: f32,
        output: Output,
        wake: impl Fn() + Clone + Send + Sync + 'static,
    ) -> Self {
        let unfilterable = wgpu::TextureSampleType::Float { filterable: false };
        let layout = |label: &str, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries,
            })
        };
        let load_layout = layout(
            "load",
            &[
                texture_entry(0, unfilterable),
                uniform_entry(1),
                texture_entry(2, unfilterable),
            ],
        );
        let load_uint_layout = layout(
            "load uint",
            &[
                texture_entry(0, wgpu::TextureSampleType::Uint),
                uniform_entry(1),
                texture_entry(2, unfilterable),
            ],
        );
        let output_layout = layout(
            "output",
            &[texture_entry(0, unfilterable), uniform_entry(1)],
        );
        let pipeline_layout = |group: &wgpu::BindGroupLayout| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(group)],
                immediate_size: 0,
            })
        };
        let output_pipeline_layout = pipeline_layout(&output_layout);

        let linearize = include_str!("shaders/linearize.wgsl");
        let linearize_float = create_pipeline(
            &device,
            &linearize.replace("SAMPLE", "f32"),
            Some(&pipeline_layout(&load_layout)),
            SCENE_FORMAT,
            wgpu::PrimitiveTopology::TriangleList,
            &[],
        );
        let linearize_uint = create_pipeline(
            &device,
            &linearize.replace("SAMPLE", "u32"),
            Some(&pipeline_layout(&load_uint_layout)),
            SCENE_FORMAT,
            wgpu::PrimitiveTopology::TriangleList,
            &[],
        );
        let mip_pipeline = create_pipeline(
            &device,
            include_str!("shaders/mip.wgsl"),
            None,
            SCENE_FORMAT,
            wgpu::PrimitiveTopology::TriangleList,
            &[],
        );
        let image_pipeline = create_pipeline(
            &device,
            include_str!("shaders/image.wgsl"),
            None,
            SCENE_FORMAT,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(wgpu::VertexBufferLayout {
                array_stride: (QUAD_FLOATS * 4) as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4],
            })],
        );
        let output_pipeline = create_pipeline(
            &device,
            include_str!("shaders/output.wgsl"),
            Some(&output_pipeline_layout),
            output.format,
            wgpu::PrimitiveTopology::TriangleList,
            &[],
        );

        let buffer = |label: &str, size: usize, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size as u64,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let image_buffer = buffer("image", IMAGE_FLOATS * 4, wgpu::BufferUsages::UNIFORM);
        let linearize_buffer = buffer("linearize", 64, wgpu::BufferUsages::UNIFORM);
        let output_buffer = buffer("output", 16, wgpu::BufferUsages::UNIFORM);
        let quad_buffer = buffer(
            "quads",
            MAX_QUADS * QUAD_FLOATS * 4,
            wgpu::BufferUsages::VERTEX,
        );
        let sampler = |mag_filter: wgpu::FilterMode| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..Default::default()
            })
        };
        let linear_sampler = sampler(wgpu::FilterMode::Linear);
        let nearest_sampler = sampler(wgpu::FilterMode::Nearest);
        let flat_curve = curve_texture(&device, &queue, &[[0.0; 4], [1.0; 4]]);
        let scene = create_scene(&device, &output_layout, &output_buffer, size);
        let ui = Ui::new(
            adapter,
            &device,
            &queue,
            SCENE_FORMAT,
            size,
            scale,
            wake.clone(),
        );
        let renderer = Self {
            device,
            queue,
            ui,
            output,
            load_layout,
            load_uint_layout,
            output_layout,
            output_pipeline_layout,
            output_pipeline,
            output_buffer,
            scene,
            image_pipeline,
            mip_pipeline,
            linearize_float,
            linearize_uint,
            linearize_buffer,
            linear_sampler,
            nearest_sampler,
            image_buffer,
            quad_buffer,
            flat_curve,
            curve: None,
            shown: None,
            staging: None,
            loader: TileLoader::new(wake),
            next_id: 0,
            frame: 0,
            size,
        };
        renderer.write_output();
        renderer
    }

    pub fn set_output(&mut self, output: Output) {
        if output.format != self.output.format {
            self.output_pipeline = create_pipeline(
                &self.device,
                include_str!("shaders/output.wgsl"),
                Some(&self.output_pipeline_layout),
                output.format,
                wgpu::PrimitiveTopology::TriangleList,
                &[],
            );
        }
        self.output = output;
        self.write_output();
    }

    fn write_output(&self) {
        let data: [u32; 4] = [
            self.output.encoding.code(),
            u32::from(self.output.encode_srgb),
            self.output.white_nits.to_bits(),
            0,
        ];
        self.queue
            .write_buffer(&self.output_buffer, 0, bytemuck::cast_slice(&data));
    }

    pub fn resize(&mut self, size: (u32, u32)) {
        self.size = size;
        self.scene = create_scene(&self.device, &self.output_layout, &self.output_buffer, size);
        self.ui.resize(size.0, size.1);
    }

    pub fn clear_image(&mut self) {
        self.shown = None;
        self.staging = None;
        self.loader.clear();
    }

    fn guarded<T>(&mut self, work: impl FnOnce(&mut Self) -> T) -> Result<T, OutOfMemory> {
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let value = work(self);
        let invalid = pollster::block_on(validation.pop());
        let exhausted = pollster::block_on(scope.pop());
        if invalid.is_some() || exhausted.is_some() {
            Err(OutOfMemory)
        } else {
            Ok(value)
        }
    }

    pub fn show(&mut self, decoded: &Decoded) -> Result<(), OutOfMemory> {
        self.loader.clear();
        self.next_id += 1;
        let id = self.next_id;
        let previous = self.shown.take();
        let animated = matches!(decoded.content, Content::Animation(_));
        let reusable = previous.map(|shown| shown.base).filter(|_| animated);
        let shown = self.guarded(|this| this.prepare(id, decoded, reusable))?;
        if !animated {
            self.staging = None;
        }
        self.shown = Some(shown);
        Ok(())
    }

    fn prepare(&mut self, id: u64, decoded: &Decoded, reusable: Option<Layer>) -> Shown {
        let (base, signal, detail) = match &decoded.content {
            Content::Still(still) => (&still.base, &still.base_signal, still.detail.clone()),
            Content::Animation(animation) => (&animation.first, &decoded.signal, None),
        };
        let layer = self.upload(base, signal, true, reusable);
        let gain = decoded.gain();
        let gain_view = gain.map(|gain| self.upload_gain(gain));
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("image"),
            layout: &self.image_pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.image_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(
                        gain_view.as_ref().unwrap_or(&self.flat_curve),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        });
        Shown {
            id,
            base: layer,
            base_density: f64::from(base.dimensions().0) / f64::from(decoded.width),
            group,
            gain: gain.map(|gain| GainUniform {
                params: gain.params.clone(),
                space: gain.space,
            }),
            peak: decoded.peak,
            signal: signal.clone(),
            detail,
            slots: HashMap::new(),
        }
    }

    pub fn show_frame(&mut self, pixels: &Pixels) -> Result<(), OutOfMemory> {
        let Some(mut shown) = self.shown.take() else {
            return Ok(());
        };
        self.guarded(|this| {
            let signal = shown.signal.clone();
            let size = shown.base.texture.size();
            let same = pixels.dimensions() == (size.width, size.height);
            if same {
                this.fill(&shown.base.texture, pixels, &signal);
            } else {
                shown.base = this.upload(pixels, &signal, true, None);
            }
            this.shown = Some(shown);
        })
    }

    fn upload(
        &mut self,
        pixels: &Pixels,
        signal: &Signal,
        mips: bool,
        reusable: Option<Layer>,
    ) -> Layer {
        let (width, height) = pixels.dimensions();
        let layer = reusable
            .filter(|layer| {
                let size = layer.texture.size();
                (size.width, size.height) == (width, height)
            })
            .unwrap_or_else(|| self.create_layer(width, height, mips));
        self.fill(&layer.texture, pixels, signal);
        layer
    }

    fn create_layer(&self, width: u32, height: u32, mips: bool) -> Layer {
        let texture = self.create_target(width, height, mips);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let layout = self.image_pipeline.get_bind_group_layout(1);
        let bind = |sampler: &wgpu::Sampler| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("layer"),
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ],
            })
        };
        Layer {
            linear: bind(&self.linear_sampler),
            nearest: bind(&self.nearest_sampler),
            texture,
        }
    }

    fn create_target(&self, width: u32, height: u32, mips: bool) -> wgpu::Texture {
        let mip_level_count = if mips {
            32 - width.max(height).leading_zeros()
        } else {
            1
        };
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("image"),
            size: extent(width, height),
            mip_level_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SCENE_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    fn upload_gain(&self, gain: &GainMap) -> wgpu::TextureView {
        let (width, height) = gain.pixels.dimensions();
        let texture = self.create_target(width, height, true);
        let samples: Vec<f16> = match gain.pixels.samples() {
            Samples::U8(s) => s
                .iter()
                .map(|v| f16::from_f32(f32::from(*v) / 255.0))
                .collect(),
            Samples::U16(s) => s
                .iter()
                .map(|v| f16::from_f32(f32::from(*v) / 65535.0))
                .collect(),
            Samples::F16(s) => s.clone(),
        };
        self.write_texture(&texture, bytemuck::cast_slice(&samples), 8);
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.encode_mips(&mut encoder, &texture);
        self.queue.submit([encoder.finish()]);
        texture.create_view(&wgpu::TextureViewDescriptor::default())
    }

    fn write_texture(&self, texture: &wgpu::Texture, bytes: &[u8], texel: u32) {
        let size = texture.size();
        self.queue.write_texture(
            texture.as_image_copy(),
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(texel * size.width),
                rows_per_image: Some(size.height),
            },
            extent(size.width, size.height),
        );
    }

    fn curve_view(&mut self, transfer: &Transfer) -> wgpu::TextureView {
        let Transfer::Curve(curve) = transfer else {
            return self.flat_curve.clone();
        };
        if let Some((cached, view)) = &self.curve
            && cached == transfer
        {
            return view.clone();
        }
        let [r, g, b] = &curve.0;
        let texels: Vec<[f32; 4]> = r
            .iter()
            .zip(g)
            .zip(b)
            .map(|((r, g), b)| [*r, *g, *b, 1.0])
            .collect();
        let view = curve_texture(&self.device, &self.queue, &texels);
        self.curve = Some((transfer.clone(), view.clone()));
        view
    }

    fn fill(&mut self, target: &wgpu::Texture, pixels: &Pixels, signal: &Signal) {
        let (width, height) = pixels.dimensions();
        let (format, texel, scale) = match pixels.samples() {
            Samples::U8(_) => (wgpu::TextureFormat::Rgba8Unorm, 4, 1.0),
            Samples::U16(_) => (wgpu::TextureFormat::Rgba16Uint, 8, 1.0 / 65535.0),
            Samples::F16(_) => (wgpu::TextureFormat::Rgba16Float, 8, 1.0),
        };
        let staging = self
            .staging
            .take()
            .filter(|s| s.format == format && s.texture.size() == extent(width, height))
            .unwrap_or_else(|| Staging {
                texture: self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("staging"),
                    size: extent(width, height),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                }),
                format,
            });
        self.write_texture(&staging.texture, pixels.bytes(), texel);
        self.queue.write_buffer(
            &self.linearize_buffer,
            0,
            bytemuck::cast_slice(&linearize_params(signal, scale)),
        );
        let uint = format == wgpu::TextureFormat::Rgba16Uint;
        let (layout, pipeline) = if uint {
            (&self.load_uint_layout.clone(), &self.linearize_uint.clone())
        } else {
            (&self.load_layout.clone(), &self.linearize_float.clone())
        };
        let source = staging
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let curve = self.curve_view(&signal.transfer);
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("linearize"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&source),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.linearize_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&curve),
                },
            ],
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let level = mip_view(target, 0);
            let mut pass = begin_pass(&mut encoder, &level, wgpu::Color::TRANSPARENT);
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        }
        self.encode_mips(&mut encoder, target);
        self.queue.submit([encoder.finish()]);
        self.staging = Some(staging);
    }

    fn encode_mips(&self, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture) {
        let layout = self.mip_pipeline.get_bind_group_layout(0);
        for level in 1..texture.mip_level_count() {
            let source = mip_view(texture, level - 1);
            let target = mip_view(texture, level);
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("mip"),
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&source),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                    },
                ],
            });
            let mut pass = begin_pass(encoder, &target, wgpu::Color::TRANSPARENT);
            pass.set_pipeline(&self.mip_pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        }
    }

    fn receive_tiles(&mut self) -> bool {
        let Some(id) = self.shown.as_ref().map(|shown| shown.id) else {
            while self.loader.try_recv().is_some() {}
            return false;
        };
        for _ in 0..UPLOADS_PER_FRAME {
            let Some(finished) = self.loader.try_recv() else {
                return false;
            };
            if finished.image != id {
                continue;
            }
            let layer = finished.tile.and_then(|tile| {
                self.guarded(|this| this.upload(&tile.pixels, &tile.signal, false, None))
                    .ok()
            });
            let used = self.frame;
            if let Some(shown) = self.shown.as_mut() {
                shown.slots.insert(finished.key, TileSlot { layer, used });
            }
        }
        true
    }

    fn select_tiles(&mut self, placement: &Placement) -> Vec<TileKey> {
        let frame = self.frame;
        let Some(shown) = self.shown.as_mut() else {
            return Vec::new();
        };
        let Some(source) = &shown.detail else {
            return Vec::new();
        };
        let wanted = visible_tiles(
            source.as_ref(),
            shown.base_density,
            f64::from(placement.zoom),
            placement.visible,
        );
        let missing: Vec<TileKey> = wanted
            .iter()
            .filter(|key| !shown.slots.contains_key(key))
            .copied()
            .collect();
        self.loader.request(shown.id, source, &missing);
        for key in &wanted {
            if let Some(slot) = shown.slots.get_mut(key) {
                slot.used = frame;
            }
        }
        let limit = wanted.len() + SPARE_TILES;
        if shown.slots.len() > limit {
            let mut ages: Vec<u64> = shown.slots.values().map(|slot| slot.used).collect();
            ages.sort_unstable();
            let oldest = ages[ages.len() - limit];
            shown
                .slots
                .retain(|_, slot| slot.used >= oldest || slot.used == frame);
        }
        if missing.is_empty() || wanted.is_empty() {
            return wanted;
        }
        let mut drawn: Vec<TileKey> = shown.slots.keys().copied().collect();
        drawn.sort_by_key(|key| std::cmp::Reverse(key.level));
        let level = wanted[0].level;
        drawn.retain(|key| key.level != level);
        drawn.extend(wanted);
        drawn
    }

    fn write_image(&self, shown: &Shown, placement: &Placement) {
        let headroom = self.output.headroom();
        let mut data = [0f32; IMAGE_FLOATS];
        data[..2].copy_from_slice(&placement.matrix[0]);
        data[2..4].copy_from_slice(&placement.matrix[1]);
        data[4..6].copy_from_slice(&placement.offset);
        let mut peak = shown.peak;
        data[36..40].fill(0.0);
        write_matrix(&mut data[12..24], &IDENTITY);
        write_matrix(&mut data[24..36], &IDENTITY);
        if let Some(gain) = &shown.gain {
            let params = &gain.params;
            let weight = params.weight(headroom.log2());
            data[6] = weight;
            peak = params.peak(weight);
            write_matrix(&mut data[12..24], &invert(gain.space));
            write_matrix(&mut data[24..36], &gain.space);
            for channel in 0..3 {
                data[36 + channel] = params.min[channel];
                data[40 + channel] = params.max[channel] - params.min[channel];
                data[44 + channel] = 1.0 / params.gamma[channel];
                data[48 + channel] = params.base_offset[channel];
                data[52 + channel] = params.alternate_offset[channel];
            }
        }
        data[7] = peak;
        data[8] = headroom.min(1e6);
        data[9] = REFERENCE_WHITE_NITS;
        self.queue
            .write_buffer(&self.image_buffer, 0, bytemuck::cast_slice(&data));
    }

    pub fn render(&mut self, placement: Option<Placement>, target: &wgpu::TextureView) -> Response {
        self.frame += 1;
        let more_tiles = self.receive_tiles();
        let tiles = placement
            .as_ref()
            .map(|placement| self.select_tiles(placement))
            .unwrap_or_default();
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        if let (Some(shown), Some(placement)) = (&self.shown, &placement) {
            self.write_image(shown, placement);
            let mut quads = vec![[0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0]];
            let mut layers = vec![(&shown.base, shown.base_density as f32)];
            for key in tiles.iter().take(MAX_QUADS - 1) {
                if let Some(layer) = shown.slots.get(key).and_then(|slot| slot.layer.as_ref())
                    && let Some(source) = &shown.detail
                {
                    let TileRectFloats(quad) = tile_rect(source.size(), *key).into();
                    quads.push(quad);
                    layers.push((layer, crate::tiles::level_scale(key.level) as f32));
                }
            }
            self.queue
                .write_buffer(&self.quad_buffer, 0, bytemuck::cast_slice(&quads));
            let mut pass = begin_pass(&mut encoder, &self.scene.view, BACKGROUND);
            pass.set_pipeline(&self.image_pipeline);
            pass.set_bind_group(0, &shown.group, &[]);
            pass.set_vertex_buffer(0, self.quad_buffer.slice(..));
            for (index, (layer, density)) in layers.into_iter().enumerate() {
                let nearest = placement.zoom / density >= NEAREST_FROM;
                let group = if nearest {
                    &layer.nearest
                } else {
                    &layer.linear
                };
                pass.set_bind_group(1, group, &[]);
                pass.draw(0..4, index as u32..index as u32 + 1);
            }
        } else {
            begin_pass(&mut encoder, &self.scene.view, BACKGROUND);
        }
        self.queue.submit([encoder.finish()]);
        let mut response = self.ui.draw(&self.scene.view, SCENE_FORMAT);
        response.redraw |= more_tiles;

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = begin_pass(&mut encoder, target, wgpu::Color::BLACK);
            pass.set_pipeline(&self.output_pipeline);
            pass.set_bind_group(0, &self.scene.group, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit([encoder.finish()]);
        response
    }

    #[cfg(test)]
    pub fn tiles_ready(&mut self, placement: &Placement) -> bool {
        self.receive_tiles();
        self.select_tiles(placement);
        let shown = self.shown.as_ref().unwrap();
        let source = shown.detail.as_ref().unwrap();
        visible_tiles(
            source.as_ref(),
            shown.base_density,
            f64::from(placement.zoom),
            placement.visible,
        )
        .iter()
        .all(|key| shown.slots.contains_key(key))
    }
}

struct TileRectFloats([f32; QUAD_FLOATS]);

impl From<crate::tiles::TileRect> for TileRectFloats {
    fn from(tile: crate::tiles::TileRect) -> Self {
        let mut quad = [0.0; QUAD_FLOATS];
        quad[..4].copy_from_slice(&tile.rect);
        quad[4..].copy_from_slice(&tile.uv);
        Self(quad)
    }
}

fn extent(width: u32, height: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

fn write_matrix(data: &mut [f32], matrix: &Matrix) {
    for column in 0..3 {
        for row in 0..3 {
            data[column * 4 + row] = matrix[row][column];
        }
    }
}

fn linearize_params(signal: &Signal, scale: f32) -> [f32; 16] {
    let mut data = [0f32; 16];
    write_matrix(&mut data[..12], &signal.primaries.to_bt709());
    let transfer: u32 = match signal.transfer {
        Transfer::Srgb => 0,
        Transfer::Linear => 1,
        Transfer::Pq => 2,
        Transfer::Hlg => 3,
        Transfer::Curve(_) => 4,
    };
    data[12] = f32::from_bits(transfer);
    data[13] = REFERENCE_WHITE_NITS;
    data[14] = scale;
    data[15] = f32::from_bits(u32::from(signal.premultiplied));
    data
}

fn curve_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texels: &[[f32; 4]],
) -> wgpu::TextureView {
    let samples: Vec<f16> = texels.iter().flatten().map(|v| f16::from_f32(*v)).collect();
    let size = extent(texels.len() as u32, 1);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("curve"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        texture.as_image_copy(),
        bytemuck::cast_slice(&samples),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.width * 8),
            rows_per_image: Some(1),
        },
        size,
    );
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

fn mip_view(texture: &wgpu::Texture, level: u32) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        base_mip_level: level,
        mip_level_count: Some(1),
        ..Default::default()
    })
}

fn begin_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    clear: wgpu::Color,
) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    })
}

fn create_scene(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    output_buffer: &wgpu::Buffer,
    (width, height): (u32, u32),
) -> Scene {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scene"),
        size: extent(width, height),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: SCENE_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("output"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: output_buffer.as_entire_binding(),
            },
        ],
    });
    Scene { view, group }
}

fn create_pipeline(
    device: &wgpu::Device,
    source: &str,
    layout: Option<&wgpu::PipelineLayout>,
    format: wgpu::TextureFormat,
    topology: wgpu::PrimitiveTopology,
    buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers,
        },
        primitive: wgpu::PrimitiveState {
            topology,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
pub mod tests;
