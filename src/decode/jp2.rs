use hayro_jpeg2000::{CancelHandle, ColorSpace, DecodeSettings, DecoderContext, Image};
use rayon::prelude::*;

use super::raster::{convert_cmyk, naive_cmyk};
use super::{Context, DecodeError, Decoded, Raw};
use crate::color::{Icc, Signal, apply_icc};
use crate::metadata;
use crate::pixels::Pixels;

const CONTAINER: &[u8] = b"\0\0\0\x0cjP  \r\n\x87\n";
const CODESTREAM: &[u8] = &[0xff, 0x4f, 0xff, 0x51];

pub fn matches(data: &[u8]) -> bool {
    data.starts_with(CONTAINER) || data.starts_with(CODESTREAM)
}

pub fn decode(data: &[u8], context: &Context) -> Result<Decoded, DecodeError> {
    let cancel = context.cancel.clone();
    let settings = DecodeSettings {
        cancel: Some(CancelHandle::new(move || cancel.is_cancelled())),
        ..Default::default()
    };
    let failed = |error: String| {
        if context.cancel.is_cancelled() {
            DecodeError::Cancelled
        } else {
            DecodeError::Jp2(error)
        }
    };
    let image = Image::new(data, &settings).map_err(|e| failed(e.to_string()))?;
    let (width, height) = (image.width(), image.height());
    context.reserve_pixels(width, height, 16)?;
    let bits = image.original_bit_depth();
    let has_alpha = image.has_alpha();
    let space = image.color_space().clone();
    let mut decoder = DecoderContext::default();
    let decoded = image
        .decode(&mut decoder)
        .map_err(|e| failed(e.to_string()))?;
    let planes: Vec<(&[f32], f32)> = decoded
        .components()
        .iter()
        .map(|c| (c.samples(), ((1u64 << c.bit_depth()) - 1) as f32))
        .collect();
    let count = width as usize * height as usize;
    let colors = space.num_channels() as usize;
    if planes.len() < colors || planes.iter().any(|(samples, _)| samples.len() < count) {
        return Err(DecodeError::Jp2("incomplete image data".into()));
    }
    let sample = |channel: usize, index: usize| {
        let (samples, max) = planes[channel];
        (samples[index] / max).clamp(0.0, 1.0)
    };
    let icc = match &space {
        ColorSpace::Icc { profile, .. } => Icc::parse(profile),
        _ => None,
    };
    let (pixels, signal, name) = if colors == 4 {
        let inks: Vec<u8> = (0..count)
            .into_par_iter()
            .flat_map_iter(|i| (0..4).map(move |c| (sample(c, i) * 255.0).round() as u8))
            .collect();
        let converted = icc
            .filter(Icc::is_cmyk)
            .and_then(|icc| convert_cmyk(&inks, width, height, &icc));
        let (pixels, signal) = converted.unwrap_or_else(|| {
            (
                Pixels::from_u8(width, height, naive_cmyk(&inks)),
                Signal::SRGB,
            )
        });
        (pixels, signal, "CMYK")
    } else {
        let alpha = (has_alpha && planes.len() > colors).then_some(colors);
        let channel = |c: usize| if colors >= 3 { c } else { 0 };
        let rgba = |i: usize| {
            [
                sample(channel(0), i),
                sample(channel(1), i),
                sample(channel(2), i),
                alpha.map_or(1.0, |a| sample(a, i)),
            ]
        };
        let pixels = if bits > 8 {
            let samples = (0..count)
                .into_par_iter()
                .flat_map_iter(|i| rgba(i).map(|v| (v * 65535.0).round() as u16))
                .collect();
            Pixels::from_u16(width, height, samples)
        } else {
            let samples = (0..count)
                .into_par_iter()
                .flat_map_iter(|i| rgba(i).map(|v| (v * 255.0).round() as u8))
                .collect();
            Pixels::from_u8(width, height, samples)
        };
        let (pixels, signal) = match icc {
            Some(icc) => apply_icc(pixels, &icc),
            None => (pixels, Signal::SRGB),
        };
        let name = match (colors >= 3, alpha.is_some()) {
            (true, true) => "RGBA",
            (true, false) => "RGB",
            (false, true) => "gray with alpha",
            (false, false) => "gray",
        };
        (pixels, signal, name)
    };
    Decoded::still(
        Raw {
            pixels,
            signal,
            gain: None,
            format: "JPEG 2000".into(),
            color: format!("{bits}-bit {name}"),
            fields: metadata::from_container(data),
        },
        context,
    )
}
