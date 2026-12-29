use std::path::Path;
use std::sync::Arc;

use image::metadata::Orientation;
use rawler::decoders::{Decoder, RawDecodeParams, RawMetadata};
use rawler::imgop::develop::{Intermediate, RawDevelop};
use rawler::rawsource::RawSource;
use rayon::prelude::*;

use super::{Context, DecodeError, Decoded, Raw, extension};
use crate::color::{Signal, linear_to_srgb, srgb_to_linear};
use crate::metadata::{self, Fields};
use crate::pixels::Pixels;

impl From<rawler::RawlerError> for DecodeError {
    fn from(error: rawler::RawlerError) -> Self {
        DecodeError::Raw(error.to_string())
    }
}

fn fields(metadata: &RawMetadata) -> Fields {
    let exif = &metadata.exif;
    let ratio = |value: &rawler::formats::tiff::Rational| {
        (value.d != 0).then(|| f64::from(value.n) / f64::from(value.d))
    };
    let mut fields = Fields::new();
    let mut add = |name: &str, value: Option<String>| {
        if let Some(value) = value.filter(|v| !v.trim().is_empty()) {
            fields.push((name.into(), value.trim().into()));
        }
    };
    add(
        "Camera",
        metadata::camera(
            Some(metadata.make.clone()).filter(|v| !v.is_empty()),
            Some(metadata.model.clone()).filter(|v| !v.is_empty()),
        ),
    );
    add("Lens", exif.lens_model.clone());
    add(
        "Exposure",
        exif.exposure_time
            .as_ref()
            .and_then(ratio)
            .and_then(metadata::exposure),
    );
    add(
        "Aperture",
        exif.fnumber
            .as_ref()
            .and_then(ratio)
            .filter(|v| *v > 0.0)
            .map(|v| format!("f/{}", metadata::trimmed(v, 1))),
    );
    add(
        "ISO",
        exif.iso_speed
            .or(exif.iso_speed_ratings.map(u32::from))
            .map(|v| v.to_string()),
    );
    add(
        "Focal length",
        exif.focal_length
            .as_ref()
            .and_then(ratio)
            .filter(|v| *v > 0.0)
            .map(|v| format!("{} mm", metadata::trimmed(v, 1))),
    );
    add(
        "Taken",
        exif.date_time_original
            .as_ref()
            .or(exif.create_date.as_ref())
            .map(|v| metadata::date(v)),
    );
    add("Artist", exif.artist.clone());
    add("Copyright", exif.copyright.clone());
    fields
}

fn preview(
    decoder: &dyn Decoder,
    source: &RawSource,
    params: &RawDecodeParams,
    sensor: (usize, usize),
) -> Option<Pixels> {
    let longest = sensor.0.max(sensor.1) as u32;
    let image = decoder
        .full_image(source, params)
        .ok()
        .flatten()
        .into_iter()
        .chain(decoder.preview_image(source, params).ok().flatten())
        .max_by_key(|image| image.width())?;
    (image.width().max(image.height()) >= longest / 10 * 9).then(|| Pixels::from_image(image))
}

fn brightened(pixels: Pixels) -> Pixels {
    const WHITE_SHARE: usize = 100;
    const MAX_GAIN: f32 = 4.0;
    let (width, height) = pixels.dimensions();
    let mut samples = pixels.into_u16();
    let mut histogram = vec![0usize; 65536];
    for px in samples.as_chunks::<4>().0 {
        histogram[usize::from(px[0].max(px[1]).max(px[2]))] += 1;
    }
    let mut above = samples.len() / 4 / WHITE_SHARE;
    let mut white = u16::MAX;
    while white > 0 && histogram[usize::from(white)] <= above {
        above -= histogram[usize::from(white)];
        white -= 1;
    }
    let white = srgb_to_linear(f32::from(white) / 65535.0);
    let gain = (1.0 / white.max(1e-4)).clamp(1.0, MAX_GAIN);
    let table: Vec<u16> = (0..=u16::MAX)
        .map(|code| {
            let linear = srgb_to_linear(f32::from(code) / 65535.0) * gain;
            (linear_to_srgb(linear.min(1.0)) * 65535.0).round() as u16
        })
        .collect();
    samples.par_chunks_exact_mut(4).for_each(|px| {
        for value in &mut px[..3] {
            *value = table[usize::from(*value)];
        }
    });
    Pixels::from_u16(width, height, samples)
}

pub fn decode(path: &Path, context: &Context) -> Result<Decoded, DecodeError> {
    let data = context.read(path)?;
    let source = RawSource::new_from_shared_vec(Arc::new(data)).with_path(path);
    let decoder = rawler::get_decoder(&source)?;
    let params = RawDecodeParams::default();
    let dummy = decoder.raw_image(&source, &params, true)?;
    context.reserve_pixels(dummy.width as u32, dummy.height as u32, 32)?;
    let metadata = decoder.raw_metadata(&source, &params).ok();
    let orientation = metadata
        .as_ref()
        .and_then(|metadata| Orientation::from_exif(metadata.exif.orientation? as u8))
        .unwrap_or(Orientation::NoTransforms);
    context.cancel.check()?;
    let bits = dummy.bps;
    let (pixels, kind) = match preview(&*decoder, &source, &params, (dummy.width, dummy.height)) {
        Some(pixels) => (pixels, "camera preview"),
        None => {
            let image = decoder.raw_image(&source, &params, false)?;
            context.cancel.check()?;
            let developed = RawDevelop::default().develop_intermediate(&image)?;
            context.cancel.check()?;
            let developed = match developed {
                Intermediate::FourColor(_) => {
                    return Err(DecodeError::Raw("unsupported colour filter".into()));
                }
                developed => developed,
            };
            let image = developed
                .to_dynamic_image()
                .ok_or_else(|| DecodeError::Raw("the image is empty".into()))?;
            (brightened(Pixels::from_image(image)), "developed")
        }
    };
    Decoded::still(
        Raw {
            pixels: pixels.oriented(orientation),
            signal: Signal::SRGB,
            gain: None,
            format: extension(path).to_uppercase(),
            color: format!("{bits}-bit RAW, {kind}"),
            fields: metadata.as_ref().map(fields).unwrap_or_default(),
        },
        context,
    )
}
