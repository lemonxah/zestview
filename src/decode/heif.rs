use std::sync::Arc;
use std::time::Duration;

use libheif_rs::{
    ColorPrimaries, ColorProfileNCLX, ColorSpace, DecodingOptions, HeifContext, HeifErrorCode,
    Image, ImageHandle, LibHeif, RgbChroma, Track, TransferCharacteristics,
};

use super::{
    Animated, AnimationKind, Content, Context, DecodeError, Decoded, Frame, FrameReader, Raw,
    SharedBytes, frame_delay,
};
use crate::color::{Icc, Signal, apply_icc, content_peak};
use crate::container::isobmff;
use crate::gainmap::{GainMap, Params};
use crate::metadata;
use crate::pixels::Pixels;

const APPLE_GAIN_MAP: &str = "urn:com:apple:photo:2020:aux:hdrgainmap";
const BRANDS: &[&[u8]] = &[
    b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"mif1", b"msf1", b"avif", b"avis",
];

pub fn matches(data: &[u8]) -> bool {
    data.get(4..8) == Some(b"ftyp") && data.get(8..12).is_some_and(|brand| BRANDS.contains(&brand))
}

fn options() -> Option<DecodingOptions> {
    let mut options = DecodingOptions::new()?;
    options.set_output_image_nclx_profile_passthrough(true);
    options.set_ignore_sequence_edit_list(true);
    Some(options)
}

fn nclx_signal(nclx: &ColorProfileNCLX) -> Signal {
    let primaries = match nclx.color_primaries() {
        ColorPrimaries::ITU_R_BT_2020_2_and_2100_0 => 9,
        ColorPrimaries::SMPTE_EG_432_1 | ColorPrimaries::SMPTE_RP_431_2 => 12,
        _ => 1,
    };
    let transfer = match nclx.transfer_characteristics() {
        TransferCharacteristics::ITU_R_BT_2100_0_PQ => 16,
        TransferCharacteristics::ITU_R_BT_2100_0_HLG => 18,
        TransferCharacteristics::Linear => 8,
        _ => 13,
    };
    Signal::from_cicp(primaries, transfer).unwrap_or(Signal::SRGB)
}

fn to_pixels(image: &Image) -> Result<Pixels, DecodeError> {
    let planes = image.planes();
    let plane = planes
        .interleaved
        .ok_or_else(|| DecodeError::Other("no interleaved plane".into()))?;
    let (width, height) = (plane.width, plane.height);
    let wide = plane.storage_bits_per_pixel > 32;
    let row_bytes = width as usize * if wide { 8 } else { 4 };
    let rows = (0..height as usize).map(|row| {
        let start = row * plane.stride;
        &plane.data[start..start + row_bytes]
    });
    if !wide {
        let samples = rows.flatten().copied().collect();
        return Ok(Pixels::from_u8(width, height, samples));
    }
    let max = (1u32 << plane.bits_per_pixel.clamp(1, 16)) - 1;
    let samples = rows
        .flat_map(|row| row.as_chunks().0)
        .map(|sample| {
            let value = u32::from(u16::from_le_bytes(*sample)).min(max);
            ((value * 65535 + max / 2) / max) as u16
        })
        .collect();
    Ok(Pixels::from_u16(width, height, samples))
}

fn color_space(bits: u8) -> ColorSpace {
    ColorSpace::Rgb(if bits > 8 {
        RgbChroma::HdrRgbaLe
    } else {
        RgbChroma::Rgba
    })
}

fn decode_handle(handle: &ImageHandle) -> Result<Pixels, DecodeError> {
    let space = color_space(handle.luma_bits_per_pixel());
    to_pixels(&LibHeif::new().decode(handle, space, options())?)
}

fn gain_map(
    file: &[u8],
    context: &HeifContext<'_>,
    primary: &ImageHandle,
    base: &Signal,
) -> Option<GainMap> {
    if let Some(map) = isobmff::tone_map(file)
        && let Some((version, payload)) = map.payload.split_first()
        && *version == 0
        && let Some(params) = Params::from_iso(payload)
        && let Ok(handle) = context.image_handle(map.gain_item)
        && let Ok(pixels) = decode_handle(&handle)
    {
        return Some(GainMap::new(
            pixels,
            params,
            &base.primaries.to_bt709(),
            None,
        ));
    }
    let auxiliary = primary.auxiliary_images(None).into_iter().find(|image| {
        image
            .auxiliary_type()
            .is_ok_and(|kind| kind == APPLE_GAIN_MAP)
    })?;
    let headroom = metadata::apple_headroom(&exif(primary)?)?;
    GainMap::apple(decode_handle(&auxiliary).ok()?, headroom)
}

fn exif(handle: &ImageHandle) -> Option<Vec<u8>> {
    let block = handle
        .all_metadata()
        .into_iter()
        .find(|block| block.item_type == b"Exif".into())?;
    let data = block.raw_data;
    let offset = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
    data.get(4usize.checked_add(offset)?..).map(<[u8]>::to_vec)
}

pub fn decode(data: Vec<u8>, extension: &str, context: &Context) -> Result<Decoded, DecodeError> {
    let data = Arc::new(data);
    let heif = HeifContext::read_from_bytes(&data)?;
    let format = if extension.is_empty() {
        "HEIF".into()
    } else {
        extension.to_uppercase()
    };
    if heif.has_sequence()
        && let Some(animation) = decode_sequence(&data, &heif, &format, context)?
    {
        return Ok(animation);
    }
    let handle = heif.primary_image_handle()?;
    let bits = handle.luma_bits_per_pixel();
    let sample_size = if bits > 8 { 8 } else { 4 };
    context.reserve_pixels(handle.width(), handle.height(), sample_size)?;
    let icc = handle
        .color_profile_raw()
        .and_then(|profile| Icc::parse(&profile.data));
    let nclx = handle.color_profile_nclx().map(|nclx| nclx_signal(&nclx));
    let pixels = decode_handle(&handle)?;
    context.cancel.check()?;
    let (pixels, signal) = match (nclx, icc) {
        (Some(signal), _) if signal.transfer.is_hdr() => (pixels, signal),
        (_, Some(icc)) => apply_icc(pixels, &icc),
        (Some(signal), None) => (pixels, signal),
        (None, None) => (pixels, Signal::SRGB),
    };
    let gain = gain_map(&data, &heif, &handle, &signal);
    let channels = if handle.has_alpha_channel() {
        "RGBA"
    } else {
        "RGB"
    };
    Decoded::still(
        Raw {
            pixels,
            signal,
            gain,
            format,
            color: format!("{bits}-bit {channels}"),
            fields: exif(&handle)
                .map(|tiff| metadata::from_tiff(&tiff))
                .unwrap_or_default(),
        },
        context,
    )
}

fn track_image(track: &Track, bits: u8) -> Result<Option<Image>, DecodeError> {
    match track.decode_next_image(color_space(bits), options()) {
        Ok(image) => Ok(Some(image)),
        Err(error) if matches!(error.code, HeifErrorCode::EndOfSequence) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn decode_sequence(
    data: &Arc<Vec<u8>>,
    heif: &HeifContext<'_>,
    format: &str,
    context: &Context,
) -> Result<Option<Decoded>, DecodeError> {
    let mut frames = HeifFrames::open(data.clone())?;
    let Some(image) = track_image(&frames.track, frames.bits)? else {
        return Ok(None);
    };
    let first = Arc::new(to_pixels(&image)?);
    context.cancel.check()?;
    let (width, height) = first.dimensions();
    if frames.next_frame().is_none() {
        return Ok(None);
    }
    let primary = heif.primary_image_handle().ok();
    let signal = image
        .color_profile_nclx()
        .or_else(|| primary.as_ref()?.color_profile_nclx())
        .map_or(Signal::SRGB, |nclx| nclx_signal(&nclx));
    let peak = content_peak(&first, &signal);
    Ok(Some(Decoded {
        width,
        height,
        format: format.into(),
        color: format!("{}-bit RGBA", frames.bits),
        signal,
        peak,
        fields: primary
            .and_then(|handle| exif(&handle))
            .map(|tiff| metadata::from_tiff(&tiff))
            .unwrap_or_default(),
        content: Content::Animation(Animated {
            kind: AnimationKind::Heif,
            data: data.clone(),
            first,
            count: None,
        }),
    }))
}

pub struct HeifFrames {
    track: Track,
    _context: HeifContext<'static>,
    data: Arc<Vec<u8>>,
    bits: u8,
}

impl HeifFrames {
    pub fn open(data: Arc<Vec<u8>>) -> Result<Self, DecodeError> {
        let mut context = HeifContext::new()?;
        context.read_reader(Box::new(libheif_rs::StreamReader::new(
            std::io::Cursor::new(SharedBytes(data.clone())),
            data.len() as u64,
        )))?;
        let track = context
            .track(0)
            .ok_or_else(|| DecodeError::Other("no image track".into()))?;
        let bits = context
            .primary_image_handle()
            .map_or(8, |handle| handle.luma_bits_per_pixel());
        Ok(Self {
            track,
            _context: context,
            data,
            bits,
        })
    }
}

impl FrameReader for HeifFrames {
    fn next_frame(&mut self) -> Option<Result<Frame, DecodeError>> {
        let image = match track_image(&self.track, self.bits) {
            Ok(image) => image?,
            Err(error) => return Some(Err(error)),
        };
        let timescale = self.track.timescale().max(1);
        let delay = Duration::from_secs_f64(f64::from(image.duration()) / f64::from(timescale));
        Some(to_pixels(&image).map(|pixels| Frame {
            pixels: Arc::new(pixels),
            delay: frame_delay(delay),
        }))
    }

    fn rewind(&mut self) -> Result<(), DecodeError> {
        *self = Self::open(self.data.clone())?;
        Ok(())
    }
}
