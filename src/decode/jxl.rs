use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use jxl_oxide::color::{ColourEncoding, Primaries as JxlPrimaries, TransferFunction};
use jxl_oxide::{AuxBoxData, EnumColourEncoding, JxlImage, Render, RenderingIntent};

use super::{
    Animated, AnimationKind, Content, Context, DecodeError, Decoded, Frame, FrameReader, Raw,
    frame_delay,
};
use crate::color::{Icc, Primaries, Signal, Transfer, apply_icc, content_peak};
use crate::metadata;
use crate::pixels::Pixels;

pub fn matches(data: &[u8]) -> bool {
    data.starts_with(&[0xff, 0x0a]) || data.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n")
}

fn jxl_error(error: Box<dyn std::error::Error + Send + Sync>) -> DecodeError {
    DecodeError::Jxl(error.to_string())
}

fn expand<T: Copy>(samples: &[T], channels: usize, opaque: T) -> Vec<T> {
    let mut rgba = Vec::with_capacity(samples.len() / channels * 4);
    for px in samples.chunks_exact(channels) {
        match *px {
            [v] => rgba.extend_from_slice(&[v, v, v, opaque]),
            [v, a] => rgba.extend_from_slice(&[v, v, v, a]),
            [r, g, b] => rgba.extend_from_slice(&[r, g, b, opaque]),
            _ => rgba.extend_from_slice(&px[..4]),
        }
    }
    rgba
}

#[derive(Clone, Copy, PartialEq)]
enum Depth {
    Eight,
    Sixteen,
    Float,
}

fn to_pixels(render: &Render, depth: Depth) -> Pixels {
    let mut stream = render.stream();
    let (width, height) = (stream.width(), stream.height());
    let channels = stream.channels() as usize;
    let len = width as usize * height as usize * channels;
    match depth {
        Depth::Eight => {
            let mut samples = vec![0u8; len];
            stream.write_to_buffer(&mut samples);
            Pixels::from_u8(width, height, expand(&samples, channels, u8::MAX))
        }
        Depth::Sixteen => {
            let mut samples = vec![0u16; len];
            stream.write_to_buffer(&mut samples);
            Pixels::from_u16(width, height, expand(&samples, channels, u16::MAX))
        }
        Depth::Float => {
            let mut samples = vec![0f32; len];
            stream.write_to_buffer(&mut samples);
            Pixels::from_f32(width, height, &expand(&samples, channels, 1.0))
        }
    }
}

fn native_signal(encoding: &ColourEncoding) -> Option<Signal> {
    let ColourEncoding::Enum(encoding) = encoding else {
        return None;
    };
    let transfer = match encoding.tf {
        TransferFunction::Pq => Transfer::Pq,
        TransferFunction::Hlg => Transfer::Hlg,
        TransferFunction::Linear => Transfer::Linear,
        TransferFunction::Srgb => Transfer::Srgb,
        _ => return None,
    };
    let primaries = match encoding.primaries {
        JxlPrimaries::Srgb => Primaries::Bt709,
        JxlPrimaries::Bt2100 => Primaries::Bt2020,
        JxlPrimaries::P3 => Primaries::DisplayP3,
        _ => return None,
    };
    Some(Signal::new(transfer, primaries))
}

struct Source {
    image: JxlImage,
    signal: Signal,
    icc: Option<Icc>,
    depth: Depth,
    bits: u32,
    ticks_per_second: Option<f64>,
}

fn open(data: &[u8]) -> Result<Source, DecodeError> {
    let mut image = JxlImage::builder()
        .read(Cursor::new(data))
        .map_err(jxl_error)?;
    let metadata = &image.image_header().metadata;
    let bits = metadata.bit_depth.bits_per_sample();
    let xyb = metadata.xyb_encoded;
    let native = native_signal(&metadata.colour_encoding);
    let ticks_per_second = metadata
        .animation
        .as_ref()
        .filter(|a| a.tps_numerator > 0 && a.tps_denominator > 0)
        .map(|a| f64::from(a.tps_numerator) / f64::from(a.tps_denominator));
    let icc = (!xyb)
        .then(|| image.original_icc().and_then(Icc::parse))
        .flatten();
    let signal = match native {
        Some(signal) => signal,
        None => {
            if icc.is_none() {
                image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
            }
            Signal::SRGB
        }
    };
    let depth = match signal.transfer {
        Transfer::Linear => Depth::Float,
        Transfer::Srgb if bits <= 8 => Depth::Eight,
        _ => Depth::Sixteen,
    };
    Ok(Source {
        image,
        signal,
        icc,
        depth,
        bits,
        ticks_per_second,
    })
}

pub fn decode(data: Vec<u8>, context: &Context) -> Result<Decoded, DecodeError> {
    let source = open(&data)?;
    let image = &source.image;
    let sample_size = if source.depth == Depth::Eight { 4 } else { 8 };
    context.reserve_pixels(image.width(), image.height(), sample_size)?;
    let render = image.render_frame(0).map_err(jxl_error)?;
    let first = to_pixels(&render, source.depth);
    context.cancel.check()?;
    let color = format!("{}-bit {:?}", source.bits, image.pixel_format());
    let fields = match image.aux_boxes().first_exif() {
        Ok(AuxBoxData::Data(exif)) => exif
            .payload()
            .get(exif.tiff_header_offset() as usize..)
            .map(metadata::from_tiff)
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let count = image.num_loaded_keyframes();
    if source.ticks_per_second.is_some() && count > 1 {
        let (width, height) = first.dimensions();
        let peak = content_peak(&first, &source.signal);
        return Ok(Decoded {
            width,
            height,
            format: "JXL".into(),
            color,
            signal: source.signal,
            peak,
            fields,
            content: Content::Animation(Animated {
                kind: AnimationKind::Jxl,
                data: Arc::new(data),
                first: Arc::new(first),
                count: Some(count),
            }),
        });
    }
    let (pixels, signal) = match &source.icc {
        Some(icc) if source.signal == Signal::SRGB => apply_icc(first, icc),
        _ => (first, source.signal),
    };
    Decoded::still(
        Raw {
            pixels,
            signal,
            gain: None,
            format: "JXL".into(),
            color,
            fields,
        },
        context,
    )
}

pub struct JxlFrames {
    source: Source,
    index: usize,
}

impl JxlFrames {
    pub fn open(data: &[u8]) -> Result<Self, DecodeError> {
        Ok(Self {
            source: open(data)?,
            index: 0,
        })
    }
}

impl FrameReader for JxlFrames {
    fn next_frame(&mut self) -> Option<Result<Frame, DecodeError>> {
        if self.index >= self.source.image.num_loaded_keyframes() {
            return None;
        }
        let render = self.source.image.render_frame(self.index);
        self.index += 1;
        Some(render.map_err(jxl_error).map(|render| {
            let seconds = self
                .source
                .ticks_per_second
                .map_or(0.0, |ticks| f64::from(render.duration()) / ticks);
            Frame {
                pixels: Arc::new(to_pixels(&render, self.source.depth)),
                delay: frame_delay(Duration::from_secs_f64(seconds)),
            }
        }))
    }

    fn rewind(&mut self) -> Result<(), DecodeError> {
        self.index = 0;
        Ok(())
    }
}
