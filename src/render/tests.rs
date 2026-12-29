use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::*;
use crate::color::{
    Curve, Linearizer, Primaries, linear_to_srgb, nits_to_pq, srgb_to_linear, tone_map,
};
use crate::decode::{Cancel, Context, Still, decode};
use crate::gainmap::Params;
use crate::pyramid::Pyramid;
use crate::view::{Area, Turn, View};

pub struct Stage {
    pub renderer: Renderer,
    target: wgpu::Texture,
    size: (u32, u32),
}

pub const SDR: Output = Output {
    encoding: Encoding::Sdr,
    format: wgpu::TextureFormat::Rgba8UnormSrgb,
    encode_srgb: false,
    white_nits: REFERENCE_WHITE_NITS,
    peak_nits: None,
};
const HDR: Output = Output {
    encoding: Encoding::ScRgb,
    format: wgpu::TextureFormat::Rgba16Float,
    encode_srgb: false,
    white_nits: 80.0,
    peak_nits: None,
};

impl Stage {
    pub fn new(size: (u32, u32), output: Output) -> Option<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()));
        let adapter = match adapter {
            Ok(adapter) => adapter,
            Err(error) => {
                assert!(
                    std::env::var_os("ZESTVIEW_REQUIRE_GPU").is_none(),
                    "{error}"
                );
                eprintln!("skipped: {error}");
                return None;
            }
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .unwrap();
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent(size.0, size.1),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: output.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let renderer = Renderer::new(&adapter, device, queue, size, 1.0, output, || {});
        Some(Self {
            renderer,
            target,
            size,
        })
    }

    fn placement(&self, view: &View, image: (u32, u32)) -> Placement {
        let area = Area {
            window: (self.size.0 as f32, self.size.1 as f32),
            top: 0.0,
            bottom: 0.0,
        };
        view.placement(&area, (image.0 as f32, image.1 as f32))
    }

    pub fn draw(&mut self, placement: Option<Placement>) -> Vec<[f32; 4]> {
        let view = self
            .target
            .create_view(&wgpu::TextureViewDescriptor::default());
        self.renderer.render(placement, &view);
        self.read()
    }

    fn read(&self) -> Vec<[f32; 4]> {
        let (width, height) = self.size;
        let format = self.target.format();
        let texel = format.block_copy_size(None).unwrap();
        let row = (width * texel).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let device = &self.renderer.device;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            self.target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(height),
                },
            },
            extent(width, height),
        );
        self.renderer.queue.submit([encoder.finish()]);
        let (sender, receiver) = mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            sender.send(result).unwrap();
        });
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        receiver.recv().unwrap().unwrap();
        let data = buffer.get_mapped_range(..).unwrap();
        data.chunks_exact(row as usize)
            .flat_map(|line| line[..(width * texel) as usize].chunks_exact(texel as usize))
            .map(|px| {
                if texel == 4 {
                    [px[0], px[1], px[2], px[3]].map(f32::from)
                } else {
                    [0, 2, 4, 6].map(|i| f16::from_le_bytes([px[i], px[i + 1]]).to_f32())
                }
            })
            .collect()
    }

    fn show(&mut self, decoded: &Decoded, view: &View) -> Vec<[f32; 4]> {
        self.renderer.show(decoded).unwrap();
        let placement = self.placement(view, (decoded.width, decoded.height));
        self.draw(Some(placement))
    }
}

fn image(pixels: Pixels, signal: Signal, peak: f32, gain: Option<GainMap>) -> Decoded {
    let (width, height) = pixels.dimensions();
    Decoded {
        content: Content::Still(Still {
            base: Arc::new(pixels),
            base_signal: signal.clone(),
            gain: gain.map(Box::new),
            detail: None,
            full: None,
        }),
        width,
        height,
        format: String::new(),
        color: String::new(),
        signal,
        peak,
        fields: Vec::new(),
    }
}

fn ramp() -> Pixels {
    let samples = (0..=255u8).flat_map(|v| [v, 255 - v, v / 2, 255]).collect();
    Pixels::from_u8(16, 16, samples)
}

fn near(actual: &[[f32; 4]], expected: impl Iterator<Item = [f32; 3]>, tolerance: f32) {
    let mut count = 0;
    for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
        for (a, e) in actual.iter().zip(expected) {
            let allowed = tolerance.max(e.abs() * tolerance);
            assert!((a - e).abs() <= allowed, "{index}: {actual:?} {expected:?}");
        }
        count += 1;
    }
    assert_eq!(count, actual.len());
}

#[test]
fn sdr_codes_are_unchanged_on_an_sdr_output() {
    for (format, encode_srgb) in [
        (wgpu::TextureFormat::Rgba8UnormSrgb, false),
        (wgpu::TextureFormat::Rgba8Unorm, true),
    ] {
        let output = Output {
            format,
            encode_srgb,
            ..SDR
        };
        let Some(mut stage) = Stage::new((16, 16), output) else {
            return;
        };
        let drawn = stage.show(&image(ramp(), Signal::SRGB, 1.0, None), &View::default());
        let expected = (0..=255u8).map(|v| [v, 255 - v, v / 2].map(f32::from));
        near(&drawn, expected, 0.0);
    }
}

#[test]
fn sdr_white_is_reference_white_on_hdr_outputs() {
    let Some(mut stage) = Stage::new((16, 16), HDR) else {
        return;
    };
    let decoded = image(ramp(), Signal::SRGB, 1.0, None);
    let drawn = stage.show(&decoded, &View::default());
    let expected =
        (0..=255u8).map(|v| [v, 255 - v, v / 2].map(|v| srgb_to_linear(f32::from(v) / 255.0)));
    near(&drawn, expected, 0.002);
    let pq = Output {
        encoding: Encoding::Pq,
        white_nits: 203.0,
        ..HDR
    };
    stage.renderer.set_output(pq);
    let white = Pixels::from_u8(16, 16, vec![255; 1024]);
    let drawn = stage.show(&image(white, Signal::SRGB, 1.0, None), &View::default());
    near(&drawn, (0..256).map(|_| [nits_to_pq(203.0); 3]), 0.001);
}

#[test]
fn gpu_and_cpu_agree_on_every_signal() {
    let gamma: Vec<f32> = (0..4096).map(|i| (i as f32 / 4095.0).powf(1.8)).collect();
    let curve = Transfer::Curve(Arc::new(Curve([gamma.clone(), gamma.clone(), gamma])));
    let signals = [
        Signal::new(Transfer::Srgb, Primaries::DisplayP3),
        Signal::new(Transfer::Pq, Primaries::Bt2020),
        Signal::new(Transfer::Hlg, Primaries::Bt2020),
        Signal::new(curve, Primaries::Bt2020),
    ];
    let Some(mut stage) = Stage::new((16, 16), HDR) else {
        return;
    };
    let samples: Vec<u16> = ramp().into_u16();
    for signal in signals {
        let peak = if signal.transfer.is_hdr() { 60.0 } else { 1.0 };
        for pixels in [ramp(), Pixels::from_u16(16, 16, samples.clone())] {
            let linear = Linearizer::new(pixels.view(), &signal);
            let expected: Vec<[f32; 4]> = (0..256)
                .map(|i| linear.premultiplied(pixels.view(), i))
                .collect();
            let drawn = stage.show(&image(pixels, signal.clone(), peak, None), &View::default());
            near(
                &drawn,
                expected.into_iter().map(|[r, g, b, _]| [r, g, b]),
                0.01,
            );
        }
    }
}

#[test]
fn hdr_is_tone_mapped_only_as_far_as_the_output_needs() {
    let levels: Vec<f32> = (0..256).map(|i| i as f32 / 255.0 * 5.0).collect();
    let samples: Vec<f32> = levels
        .iter()
        .flat_map(|v| [*v, *v / 2.0, 0.0, 1.0])
        .collect();
    let decoded = image(
        Pixels::from_f32(16, 16, &samples),
        Signal::LINEAR,
        5.0,
        None,
    );
    let Some(mut stage) = Stage::new((16, 16), HDR) else {
        return;
    };
    let source = |v: &f32| [*v, *v / 2.0, 0.0];
    let drawn = stage.show(&decoded, &View::default());
    near(&drawn, levels.iter().map(source), 0.002);
    stage.renderer.set_output(Output {
        peak_nits: Some(240.0),
        ..HDR
    });
    let drawn = stage.show(&decoded, &View::default());
    let expected = levels.iter().map(|v| tone_map(source(v), 5.0, 3.0));
    near(&drawn, expected, 0.01);
    let Some(mut stage) = Stage::new((16, 16), SDR) else {
        return;
    };
    let drawn = stage.show(&decoded, &View::default());
    let expected = levels
        .iter()
        .map(|v| tone_map(source(v), 5.0, 1.0).map(|v| linear_to_srgb(v.min(1.0)) * 255.0));
    near(&drawn, expected, 1.0);
}

#[test]
fn gain_maps_follow_the_output() {
    let gain = |_: ()| {
        GainMap::new(
            Pixels::from_u8(1, 1, vec![128, 128, 128, 255]),
            Params::simple(2.0),
            &IDENTITY,
            None,
        )
    };
    let decoded = image(ramp(), Signal::SRGB, 1.0, Some(gain(())));
    let Some(mut stage) = Stage::new((16, 16), HDR) else {
        return;
    };
    let factor = (2.0f32 * 128.0 / 255.0).exp2();
    let base = |v: u8| [v, 255 - v, v / 2].map(|v| srgb_to_linear(f32::from(v) / 255.0));
    let drawn = stage.show(&decoded, &View::default());
    let expected = (0..=255u8).map(|v| base(v).map(|v| v * factor));
    near(&drawn, expected, 0.01);
    stage.renderer.set_output(Output {
        peak_nits: Some(160.0),
        ..HDR
    });
    let drawn = stage.show(&decoded, &View::default());
    let expected = (0..=255u8).map(|v| base(v).map(|v| v * factor.sqrt()));
    near(&drawn, expected, 0.01);
    let Some(mut stage) = Stage::new((16, 16), SDR) else {
        return;
    };
    let drawn = stage.show(&decoded, &View::default());
    let expected = (0..=255u8).map(|v| [v, 255 - v, v / 2].map(f32::from));
    near(&drawn, expected, 0.0);
}

#[test]
fn transparent_edges_have_no_dark_fringe() {
    let samples = (0..64 * 64)
        .flat_map(|i| {
            if (i % 64 + i / 64) % 2 == 0 {
                [255, 255, 255, 255]
            } else {
                [0, 0, 0, 0]
            }
        })
        .collect();
    let decoded = image(Pixels::from_u8(64, 64, samples), Signal::SRGB, 1.0, None);
    let Some(mut stage) = Stage::new((16, 16), HDR) else {
        return;
    };
    let drawn = stage.show(&decoded, &View::default());
    for [r, ..] in drawn {
        assert!((0.518..0.55).contains(&r), "{r}");
    }
}

#[test]
fn turned_images_match_the_cpu() {
    let Some(mut stage) = Stage::new((8, 8), SDR) else {
        return;
    };
    let pixels = || {
        let samples = (0..32u8).flat_map(|v| [v * 8, 255 - v, v, 255]).collect();
        Pixels::from_u8(8, 4, samples)
    };
    let turns = [
        Turn::RIGHT,
        Turn::LEFT,
        Turn::FLIP_HORIZONTAL,
        Turn::FLIP_VERTICAL,
    ];
    for first in turns {
        for second in turns {
            let turn = first.then(second);
            let view = View {
                turn,
                ..View::default()
            };
            let drawn = stage.show(&image(pixels(), Signal::SRGB, 1.0, None), &view);
            let turned = pixels().oriented(turn.orientation());
            let (width, height) = turned.dimensions();
            let (left, top) = ((8 - width) / 2, (8 - height) / 2);
            for y in 0..height {
                for x in 0..width {
                    let expected = &turned.bytes()[((y * width + x) * 4) as usize..][..3];
                    let actual = drawn[((y + top) * 8 + x + left) as usize];
                    assert_eq!(
                        actual[..3],
                        [expected[0], expected[1], expected[2]].map(f32::from),
                        "{turn:?} {x} {y}"
                    );
                }
            }
        }
    }
}

#[test]
fn large_images_are_sharp_at_every_position() {
    let Some(mut stage) = Stage::new((64, 32), SDR) else {
        return;
    };
    let (width, height) = (9000u32, 1100u32);
    let color = |x: u32, y: u32| [(x % 251) as u8, (y % 241) as u8, (x / 251 + y / 241) as u8];
    let samples = (0..height)
        .flat_map(|y| {
            (0..width).flat_map(move |x| {
                let [r, g, b] = color(x, y);
                [r, g, b, 255]
            })
        })
        .collect();
    let full = Arc::new(Pixels::from_u8(width, height, samples));
    let pyramid = Pyramid::build(full.clone(), &Signal::SRGB, &Cancel::default()).unwrap();
    let (base, base_signal) = pyramid.overview();
    let mut decoded = image(Pixels::from_u8(1, 1, vec![0; 4]), Signal::SRGB, 1.0, None);
    (decoded.width, decoded.height) = (width, height);
    decoded.content = Content::Still(Still {
        base,
        base_signal,
        gain: None,
        detail: Some(Arc::new(pyramid)),
        full: Some(full),
    });
    stage.renderer.show(&decoded).unwrap();
    for (left, top) in [(1000, 1010), (0, 0), (8936, 1068), (4096, 500)] {
        let center = |start: u32, size: u32, extent: u32| {
            extent as f32 / 2.0 - (start as f32 + size as f32 / 2.0)
        };
        let view = View {
            fit: false,
            zoom: 1.0,
            offset: (center(left, 64, width), center(top, 32, height)),
            ..View::default()
        };
        let placement = stage.placement(&view, (width, height));
        let start = Instant::now();
        while !stage.renderer.tiles_ready(&placement) {
            assert!(start.elapsed().as_secs() < 20, "no tiles");
            std::thread::sleep(Duration::from_millis(1));
        }
        let drawn = stage.draw(Some(placement));
        let expected =
            (0..32).flat_map(|y| (0..64).map(move |x| color(left + x, top + y).map(f32::from)));
        near(&drawn, expected, 0.0);
    }
}

#[test]
fn svg_edges_are_sharp_when_zoomed_in() {
    let Some(mut stage) = Stage::new((64, 32), SDR) else {
        return;
    };
    let folder = tempfile::tempdir().unwrap();
    let path: PathBuf = folder.path().join("a.svg");
    let svg = concat!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='100' height='50'>",
        "<rect width='50' height='50' fill='#f00'/>",
        "<rect x='50' width='50' height='50' fill='#00f'/></svg>",
    );
    std::fs::write(&path, svg).unwrap();
    let decoded = decode(&path, &Context::new(8192)).unwrap();
    stage.renderer.show(&decoded).unwrap();
    let view = View {
        fit: false,
        zoom: 64.0,
        ..View::default()
    };
    let placement = stage.placement(&view, (100, 50));
    let start = Instant::now();
    while !stage.renderer.tiles_ready(&placement) {
        assert!(start.elapsed().as_secs() < 20, "no tiles");
        std::thread::sleep(Duration::from_millis(1));
    }
    let drawn = stage.draw(Some(placement));
    let expected = (0..32 * 64).map(|i| {
        if i % 64 < 32 {
            [255.0, 0.0, 0.0]
        } else {
            [0.0, 0.0, 255.0]
        }
    });
    near(&drawn, expected, 0.0);
}
