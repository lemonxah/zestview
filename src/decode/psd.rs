use super::raster::{convert_cmyk, naive_cmyk};
use super::{Context, DecodeError, Decoded, Raw};
use crate::color::{Icc, Primaries, Signal, Transfer, apply_icc, linear_to_srgb};
use crate::container::Bytes;
use crate::metadata;
use crate::pixels::Pixels;

const SIGNATURE: &[u8] = b"8BPS";
const MAX_CHANNELS: usize = 56;
const ICC_RESOURCE: u16 = 1039;
const EXIF_RESOURCE: u16 = 1058;

pub fn matches(data: &[u8]) -> bool {
    data.starts_with(SIGNATURE)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Bitmap,
    Gray,
    Indexed,
    Rgb,
    Cmyk,
    Lab,
}

impl Mode {
    fn channels(self) -> usize {
        match self {
            Mode::Bitmap | Mode::Gray | Mode::Indexed => 1,
            Mode::Rgb | Mode::Lab => 3,
            Mode::Cmyk => 4,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Mode::Bitmap => "bitmap",
            Mode::Gray => "gray",
            Mode::Indexed => "indexed",
            Mode::Rgb => "RGB",
            Mode::Cmyk => "CMYK",
            Mode::Lab => "Lab",
        }
    }
}

struct Document<'a> {
    wide: bool,
    channels: usize,
    width: u32,
    height: u32,
    depth: u16,
    mode: Mode,
    palette: &'a [u8],
    icc: Option<Icc>,
    exif: Option<&'a [u8]>,
    has_transparency: bool,
    image: Bytes<'a>,
}

const TRUNCATED: DecodeError = DecodeError::Psd("the file is truncated");

fn parse(data: &[u8]) -> Result<Document<'_>, DecodeError> {
    let mut bytes = Bytes::new(data.strip_prefix(SIGNATURE).ok_or(TRUNCATED)?);
    let wide = match bytes.u16().ok_or(TRUNCATED)? {
        1 => false,
        2 => true,
        _ => return Err(DecodeError::Psd("unknown version")),
    };
    bytes.take(6).ok_or(TRUNCATED)?;
    let channels = usize::from(bytes.u16().ok_or(TRUNCATED)?);
    let height = bytes.u32().ok_or(TRUNCATED)?;
    let width = bytes.u32().ok_or(TRUNCATED)?;
    let depth = bytes.u16().ok_or(TRUNCATED)?;
    let mode = match bytes.u16().ok_or(TRUNCATED)? {
        0 => Mode::Bitmap,
        1 | 8 => Mode::Gray,
        2 => Mode::Indexed,
        3 => Mode::Rgb,
        4 => Mode::Cmyk,
        9 => Mode::Lab,
        _ => return Err(DecodeError::Psd("unsupported colour mode")),
    };
    if !matches!(depth, 1 | 8 | 16 | 32) || (depth == 1) != (mode == Mode::Bitmap) {
        return Err(DecodeError::Psd("unsupported bit depth"));
    }
    if width == 0 || height == 0 || channels < mode.channels() || channels > MAX_CHANNELS {
        return Err(DecodeError::Psd("invalid header"));
    }
    let palette = section(&mut bytes, false)?;
    if mode == Mode::Indexed && palette.len() < 768 {
        return Err(DecodeError::Psd("the palette is missing"));
    }
    let resources = section(&mut bytes, false)?;
    let layers = section(&mut bytes, wide)?;
    Ok(Document {
        wide,
        channels,
        width,
        height,
        depth,
        mode,
        palette,
        icc: resource(resources, ICC_RESOURCE).and_then(Icc::parse),
        exif: resource(resources, EXIF_RESOURCE),
        has_transparency: merged_transparency(layers, wide).unwrap_or(false),
        image: bytes,
    })
}

fn section<'a>(bytes: &mut Bytes<'a>, wide: bool) -> Result<&'a [u8], DecodeError> {
    let len = bytes.uint(if wide { 8 } else { 4 }).ok_or(TRUNCATED)?;
    let len = usize::try_from(len).map_err(|_| TRUNCATED)?;
    bytes.take(len).ok_or(TRUNCATED)
}

fn resource(data: &[u8], wanted: u16) -> Option<&[u8]> {
    let mut bytes = Bytes::new(data);
    while !bytes.is_empty() {
        bytes.take(4)?;
        let id = bytes.u16()?;
        let name = usize::from(bytes.u8()?);
        bytes.take(name + (name + 1) % 2)?;
        let len = bytes.u32()? as usize;
        let body = bytes.take(len)?;
        if id == wanted {
            return Some(body);
        }
        bytes.take(len % 2)?;
    }
    None
}

fn merged_transparency(layers: &[u8], wide: bool) -> Option<bool> {
    let mut bytes = Bytes::new(layers);
    bytes
        .uint(if wide { 8 } else { 4 })
        .filter(|len| *len > 0)?;
    Some((bytes.u16()? as i16) < 0)
}

fn unpack_row(source: &[u8], row: &mut [u8]) -> Option<()> {
    let mut bytes = Bytes::new(source);
    let mut at = 0;
    while at < row.len() {
        let count = bytes.u8()? as i8;
        if count == -128 {
            continue;
        }
        let len = if count >= 0 {
            count as usize + 1
        } else {
            1 - isize::from(count) as usize
        };
        let len = len.min(row.len() - at);
        if count >= 0 {
            row[at..at + len].copy_from_slice(bytes.take(len)?);
        } else {
            row[at..at + len].fill(bytes.u8()?);
        }
        at += len;
    }
    Some(())
}

fn read_planes(
    document: &mut Document<'_>,
    used: usize,
    context: &Context,
) -> Result<Vec<Vec<u8>>, DecodeError> {
    let row = if document.depth == 1 {
        document.width.div_ceil(8) as usize
    } else {
        document.width as usize * usize::from(document.depth) / 8
    };
    let height = document.height as usize;
    let len = row * height;
    let bytes = &mut document.image;
    match bytes.u16().ok_or(TRUNCATED)? {
        0 => (0..used)
            .map(|_| bytes.take(len).map(<[u8]>::to_vec).ok_or(TRUNCATED))
            .collect(),
        1 => {
            let width = if document.wide { 4 } else { 2 };
            let counts = (0..document.channels * height)
                .map(|_| bytes.uint(width).map(|v| v as usize))
                .collect::<Option<Vec<_>>>()
                .ok_or(TRUNCATED)?;
            counts
                .chunks(height)
                .take(used)
                .map(|counts| {
                    context.cancel.check()?;
                    let mut plane = vec![0u8; len];
                    for (row, count) in plane.chunks_exact_mut(row).zip(counts) {
                        let packed = bytes.take(*count).ok_or(TRUNCATED)?;
                        unpack_row(packed, row).ok_or(TRUNCATED)?;
                    }
                    Ok(plane)
                })
                .collect()
        }
        _ => Err(DecodeError::Psd("unsupported compression")),
    }
}

fn sample(plane: &[u8], depth: u16, index: usize) -> f32 {
    match depth {
        8 => f32::from(plane[index]) / 255.0,
        16 => f32::from(u16::from_be_bytes([plane[index * 2], plane[index * 2 + 1]])) / 65535.0,
        _ => {
            let at = index * 4;
            f32::from_be_bytes([plane[at], plane[at + 1], plane[at + 2], plane[at + 3]])
        }
    }
}

fn lab_to_srgb(l: f32, a: f32, b: f32) -> [f32; 3] {
    let fy = (l * 100.0 + 16.0) / 116.0;
    let fx = fy + (a * 255.0 - 128.0) / 500.0;
    let fz = fy - (b * 255.0 - 128.0) / 200.0;
    let expand = |t: f32| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            (t - 4.0 / 29.0) * 108.0 / 841.0
        }
    };
    let (x, y, z) = (0.96422 * expand(fx), expand(fy), 0.82521 * expand(fz));
    [
        3.133_856 * x - 1.6168667 * y - 0.4906146 * z,
        -0.9787684 * x + 1.9161415 * y + 0.033454 * z,
        0.0719453 * x - 0.2289914 * y + 1.4052427 * z,
    ]
    .map(|v| linear_to_srgb(v.clamp(0.0, 1.0)))
}

fn assemble(document: &Document<'_>, planes: &[Vec<u8>], alpha: Option<usize>) -> (Pixels, Signal) {
    let (width, height, depth) = (document.width, document.height, document.depth);
    let count = width as usize * height as usize;
    let opacity = |i: usize| alpha.map_or(1.0, |plane| sample(&planes[plane], depth, i));
    let unmatte = |value: f32, alpha: f32| {
        if alpha > 0.0 && alpha < 1.0 {
            ((value + alpha - 1.0) / alpha).clamp(0.0, 1.0)
        } else {
            value
        }
    };
    if document.mode == Mode::Bitmap {
        let row = width.div_ceil(8) as usize;
        let samples = (0..count)
            .flat_map(|i| {
                let (x, y) = (i % width as usize, i / width as usize);
                let bit = planes[0][y * row + x / 8] >> (7 - x % 8) & 1;
                let value = if bit == 1 { 0 } else { 255 };
                [value, value, value, 255]
            })
            .collect();
        return (Pixels::from_u8(width, height, samples), Signal::SRGB);
    }
    if document.mode == Mode::Indexed {
        let samples = planes[0]
            .iter()
            .flat_map(|index| {
                let color = |c: usize| document.palette[c * 256 + usize::from(*index)];
                [color(0), color(1), color(2), 255]
            })
            .collect();
        return (Pixels::from_u8(width, height, samples), Signal::SRGB);
    }
    if document.mode == Mode::Cmyk {
        let inks: Vec<u8> = (0..count)
            .flat_map(|i| {
                [0, 1, 2, 3].map(|c| {
                    let value = sample(&planes[c], depth, i).clamp(0.0, 1.0);
                    ((1.0 - value) * 255.0).round() as u8
                })
            })
            .collect();
        let converted = document
            .icc
            .as_ref()
            .filter(|icc| icc.is_cmyk())
            .and_then(|icc| convert_cmyk(&inks, width, height, icc));
        return converted.unwrap_or_else(|| {
            let samples = naive_cmyk(&inks);
            (Pixels::from_u8(width, height, samples), Signal::SRGB)
        });
    }
    let gray = document.mode == Mode::Gray;
    let rgba = |i: usize| {
        let opacity = opacity(i);
        let color = if gray {
            [sample(&planes[0], depth, i); 3]
        } else {
            [0, 1, 2].map(|c| sample(&planes[c], depth, i))
        };
        let color = if document.mode == Mode::Lab {
            lab_to_srgb(color[0], color[1], color[2])
        } else {
            color
        };
        let [r, g, b] = color.map(|v| unmatte(v, opacity));
        [r, g, b, opacity]
    };
    if depth == 32 {
        let samples: Vec<f32> = (0..count).flat_map(rgba).collect();
        let primaries = document
            .icc
            .as_ref()
            .and_then(Icc::signal)
            .map_or(Primaries::Bt709, |signal| signal.primaries);
        return (
            Pixels::from_f32(width, height, &samples),
            Signal::new(Transfer::Linear, primaries),
        );
    }
    let pixels = if depth == 16 || document.mode == Mode::Lab {
        let samples = (0..count)
            .flat_map(|i| rgba(i).map(|v| (v * 65535.0).round() as u16))
            .collect();
        Pixels::from_u16(width, height, samples)
    } else {
        let samples = (0..count)
            .flat_map(|i| rgba(i).map(|v| (v * 255.0).round() as u8))
            .collect();
        Pixels::from_u8(width, height, samples)
    };
    match &document.icc {
        Some(icc) if document.mode != Mode::Lab => apply_icc(pixels, icc),
        _ => (pixels, Signal::SRGB),
    }
}

pub fn decode(data: &[u8], context: &Context) -> Result<Decoded, DecodeError> {
    let mut document = parse(data)?;
    let colors = document.mode.channels();
    let blends = matches!(document.mode, Mode::Gray | Mode::Rgb | Mode::Lab);
    let alpha =
        (document.has_transparency && blends && document.channels > colors).then_some(colors);
    let used = colors + usize::from(alpha.is_some());
    let sample_size = u64::from(document.depth.div_ceil(8));
    context.reserve_pixels(
        document.width,
        document.height,
        sample_size * used as u64 + 8,
    )?;
    let planes = read_planes(&mut document, used, context)?;
    context.cancel.check()?;
    let (pixels, signal) = assemble(&document, &planes, alpha);
    Decoded::still(
        Raw {
            pixels,
            signal,
            gain: None,
            format: if document.wide { "PSB" } else { "PSD" }.into(),
            color: format!("{}-bit {}", document.depth, document.mode.name()),
            fields: document.exif.map(metadata::from_tiff).unwrap_or_default(),
        },
        context,
    )
}
