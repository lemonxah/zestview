use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use image::codecs::gif::GifDecoder;
use image::codecs::png::PngDecoder;
use image::codecs::webp::WebPDecoder;
use image::{
    AnimationDecoder, DynamicImage, Frames, ImageDecoder, ImageFormat, ImageReader, Limits,
};
use moxcms::{Layout, TransformOptions};
use rayon::prelude::*;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use super::{
    Animated, AnimationKind, Content, Context, DecodeError, Decoded, Frame, FrameReader, Raw,
    SharedBytes, frame_delay,
};
use crate::color::{Icc, Signal, Transfer, apply_icc, linear_to_srgb, srgb_to_linear, wide_target};
use crate::container::png;
use crate::gainmap;
use crate::metadata;
use crate::pixels::Pixels;

type Source = Cursor<SharedBytes>;

const FRAME_BYTES: u64 = 16;

pub struct RasterFrames {
    data: Arc<Vec<u8>>,
    format: ImageFormat,
    frames: Frames<'static>,
}

fn animation_frames(
    data: &Arc<Vec<u8>>,
    format: ImageFormat,
    context: Option<&Context>,
) -> Result<Option<Frames<'static>>, DecodeError> {
    let source: Source = Cursor::new(SharedBytes(data.clone()));
    let reserve = |(width, height): (u32, u32)| match context {
        Some(context) => context.reserve_pixels(width, height, FRAME_BYTES),
        None => Ok(()),
    };
    Ok(match format {
        ImageFormat::Gif => {
            let decoder = GifDecoder::new(source)?;
            reserve(decoder.dimensions())?;
            Some(decoder.into_frames())
        }
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(source)?;
            if decoder.has_animation() {
                reserve(decoder.dimensions())?;
                Some(decoder.into_frames())
            } else {
                None
            }
        }
        ImageFormat::Png => {
            let decoder = PngDecoder::new(source)?;
            if decoder.is_apng()? {
                reserve(decoder.dimensions())?;
                Some(decoder.apng()?.into_frames())
            } else {
                None
            }
        }
        _ => None,
    })
}

impl RasterFrames {
    pub fn open(data: Arc<Vec<u8>>, format: ImageFormat) -> Result<Self, DecodeError> {
        let frames = animation_frames(&data, format, None)?
            .ok_or_else(|| DecodeError::Other("not an animation".into()))?;
        Ok(Self {
            data,
            format,
            frames,
        })
    }
}

impl FrameReader for RasterFrames {
    fn next_frame(&mut self) -> Option<Result<Frame, DecodeError>> {
        let frame = self.frames.next()?;
        Some(frame.map_err(DecodeError::from).map(|frame| {
            let delay = Duration::from(frame.delay());
            let buffer = frame.into_buffer();
            let (width, height) = buffer.dimensions();
            Frame {
                pixels: Arc::new(Pixels::from_u8(width, height, buffer.into_raw())),
                delay: frame_delay(delay),
            }
        }))
    }

    fn rewind(&mut self) -> Result<(), DecodeError> {
        *self = Self::open(self.data.clone(), self.format)?;
        Ok(())
    }
}

fn frame_count(data: &[u8], format: ImageFormat) -> Option<usize> {
    match format {
        ImageFormat::Gif => {
            let mut options = gif::DecodeOptions::new();
            options.skip_frame_decoding(true);
            let mut decoder = options.read_info(data).ok()?;
            let mut count = 0;
            while let Ok(Some(_)) = decoder.next_frame_info() {
                count += 1;
            }
            Some(count)
        }
        ImageFormat::WebP => {
            let mut chunks = data.get(12..)?;
            let mut count = 0;
            while let Some(header) = chunks.get(..8) {
                let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
                count += usize::from(&header[..4] == b"ANMF");
                chunks = chunks.get(8 + len + (len & 1)..).unwrap_or_default();
            }
            Some(count)
        }
        ImageFormat::Png => png::header(data).frames.map(|frames| frames as usize),
        _ => None,
    }
}

fn guess_format(data: &[u8], extension: &str) -> Option<ImageFormat> {
    image::guess_format(data)
        .ok()
        .or_else(|| ImageFormat::from_extension(extension))
}

fn animation(
    data: &Arc<Vec<u8>>,
    format: ImageFormat,
    context: &Context,
) -> Result<Option<Decoded>, DecodeError> {
    let count = frame_count(data, format);
    if !matches!(
        format,
        ImageFormat::Gif | ImageFormat::WebP | ImageFormat::Png
    ) || count.is_some_and(|count| count < 2)
    {
        return Ok(None);
    }
    let Some(frames) = animation_frames(data, format, Some(context))? else {
        return Ok(None);
    };
    let mut reader = RasterFrames {
        data: data.clone(),
        format,
        frames,
    };
    let Some(first) = reader.next_frame() else {
        return Ok(None);
    };
    let first = first?.pixels;
    context.cancel.check()?;
    let (width, height) = first.dimensions();
    let signal = match format {
        ImageFormat::Gif => Signal::SRGB,
        _ => still_icc(data, format)
            .and_then(|icc| icc.signal())
            .unwrap_or(Signal::SRGB),
    };
    let name = if format == ImageFormat::Png {
        "APNG".into()
    } else {
        format!("{format:?}").to_uppercase()
    };
    Ok(Some(Decoded {
        content: Content::Animation(Animated {
            kind: AnimationKind::Raster(format),
            data: data.clone(),
            first,
            count,
        }),
        width,
        height,
        format: name,
        color: "Rgba8".into(),
        signal,
        peak: 1.0,
        fields: metadata::from_container(data),
    }))
}

fn still_icc(data: &[u8], format: ImageFormat) -> Option<Icc> {
    let mut decoder = ImageReader::with_format(Cursor::new(data), format)
        .into_decoder()
        .ok()?;
    Icc::parse(&decoder.icc_profile().ok()??)
}

pub fn decode(data: Vec<u8>, extension: &str, context: &Context) -> Result<Decoded, DecodeError> {
    let format = guess_format(&data, extension);
    let data = Arc::new(data);
    if let Some(format) = format
        && let Some(animation) = animation(&data, format, context)?
    {
        return Ok(animation);
    }
    let mut reader = match format {
        Some(format) => ImageReader::with_format(Cursor::new(data.as_slice()), format),
        None => ImageReader::new(Cursor::new(data.as_slice())),
    };
    let mut limits = Limits::no_limits();
    limits.max_alloc = Some(context.max_alloc);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    context.reserve(decoder.total_bytes())?;
    context.reserve_pixels(width, height, 4)?;
    let orientation = decoder.orientation()?;
    let icc = decoder
        .icc_profile()
        .ok()
        .flatten()
        .and_then(|data| Icc::parse(&data));

    if format == Some(ImageFormat::Jpeg)
        && let Some(icc) = icc.as_ref().filter(|icc| icc.is_cmyk())
        && let Some((pixels, signal)) = decode_cmyk(&data, icc)
    {
        return Decoded::still(
            Raw {
                pixels: pixels.oriented(orientation),
                signal,
                gain: None,
                format: "JPEG".into(),
                color: "Cmyk8".into(),
                fields: metadata::from_container(&data),
            },
            context,
        );
    }

    let image = DynamicImage::from_decoder(decoder)?;
    context.cancel.check()?;
    let color = format!("{:?}", image.color());
    let float = matches!(
        image,
        DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_)
    );
    let pixels = Pixels::from_image(image);
    let cicp = match format {
        Some(ImageFormat::Png) => png::header(&data)
            .cicp
            .and_then(|[primaries, transfer, ..]| Signal::from_cicp(primaries, transfer)),
        _ => None,
    };
    let (pixels, signal) = match (cicp, icc) {
        (Some(signal), _) => (pixels, signal),
        (None, Some(icc)) if float => {
            let primaries = icc.signal().unwrap_or(Signal::LINEAR).primaries;
            (pixels, Signal::new(Transfer::Linear, primaries))
        }
        (None, Some(icc)) => apply_icc(pixels, &icc),
        (None, None) if float => (pixels, Signal::LINEAR),
        (None, None) => (pixels, Signal::SRGB),
    };
    let gain = if format == Some(ImageFormat::Jpeg) {
        gainmap::from_jpeg(&data, &signal.primaries.to_bt709(), decode_plain)
    } else {
        None
    };
    let gain = gain.map(|mut gain| {
        gain.pixels = gain.pixels.oriented(orientation);
        gain
    });
    Decoded::still(
        Raw {
            pixels: pixels.oriented(orientation),
            signal,
            gain,
            format: format
                .map(|f| format!("{f:?}").to_uppercase())
                .unwrap_or_else(|| extension.to_uppercase()),
            color,
            fields: metadata::from_container(&data),
        },
        context,
    )
}

fn decode_plain(data: &[u8]) -> Option<Pixels> {
    image::load_from_memory_with_format(data, ImageFormat::Jpeg)
        .ok()
        .map(Pixels::from_image)
}

fn decode_cmyk(data: &[u8], icc: &Icc) -> Option<(Pixels, Signal)> {
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(usize::MAX)
        .set_max_height(usize::MAX);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options);
    decoder.decode_headers().ok()?;
    let source = decoder.input_colorspace()?;
    if !matches!(source, ColorSpace::CMYK | ColorSpace::YCCK) {
        return None;
    }
    decoder.set_options(options.jpeg_set_out_colorspace(source));
    let (width, height) = decoder.dimensions()?;
    let samples = decoder.decode().ok()?;
    let inks: Vec<u8> = if source == ColorSpace::CMYK {
        samples.iter().map(|v| 255 - v).collect()
    } else {
        samples
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|px| {
                let [y, cb, cr, k] = [px[0], px[1], px[2], px[3]].map(f32::from);
                let (cb, cr) = (cb - 128.0, cr - 128.0);
                [
                    y + 1.402 * cr,
                    y - 0.344_136 * cb - 0.714_136 * cr,
                    y + 1.772 * cb,
                    255.0 - k,
                ]
                .map(|v| v.round().clamp(0.0, 255.0) as u8)
            })
            .collect()
    };
    convert_cmyk(&inks, width as u32, height as u32, icc)
}

pub fn convert_cmyk(inks: &[u8], width: u32, height: u32, icc: &Icc) -> Option<(Pixels, Signal)> {
    let (target, signal) = wide_target();
    let transform = icc
        .profile()
        .create_transform_16bit(
            Layout::Rgba,
            &target,
            Layout::Rgb,
            TransformOptions::default(),
        )
        .ok()?;
    let mut black = [0u16; 3];
    transform.transform(&[u16::MAX; 4], &mut black).ok()?;
    let compensate = black_compensation(black);
    let row = width as usize;
    let mut rgba = vec![u16::MAX; row * height as usize * 4];
    let done = rgba
        .par_chunks_exact_mut(row * 4)
        .zip(inks.par_chunks_exact(row * 4))
        .all(|(target, inks)| {
            let source: Vec<u16> = inks.iter().map(|v| u16::from(*v) * 257).collect();
            let mut rgb = vec![0u16; row * 3];
            let done = transform.transform(&source, &mut rgb).is_ok();
            let targets = target.as_chunks_mut::<4>().0;
            for (target, rgb) in targets.iter_mut().zip(rgb.as_chunks::<3>().0) {
                for (target, code) in target.iter_mut().zip(rgb) {
                    *target = compensate[usize::from(*code)];
                }
            }
            done
        });
    done.then(|| (Pixels::from_u16(width, height, rgba), signal))
}

fn black_compensation(black: [u16; 3]) -> Vec<u16> {
    let [r, g, b] = black.map(|code| srgb_to_linear(f32::from(code) / 65535.0));
    let floor = (0.2627 * r + 0.6780 * g + 0.0593 * b).min(0.2);
    (0..=u16::MAX)
        .map(|code| {
            let linear = srgb_to_linear(f32::from(code) / 65535.0);
            let scaled = ((linear - floor) / (1.0 - floor)).max(0.0);
            (linear_to_srgb(scaled) * 65535.0).round() as u16
        })
        .collect()
}

pub fn naive_cmyk(inks: &[u8]) -> Vec<u8> {
    inks.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|px| {
            let key = 255 - u16::from(px[3]);
            let mix = |ink: u8| ((255 - u16::from(ink)) * key / 255) as u8;
            [mix(px[0]), mix(px[1]), mix(px[2]), 255]
        })
        .collect()
}
