use crate::color::{IDENTITY, Icc, Matrix, srgb_to_linear};
use crate::container::Bytes;
use crate::container::jpeg::{self, Jpeg};
use crate::metadata;
use crate::pixels::{Pixels, Samples};

const ADOBE: &str = "http://ns.adobe.com/hdr-gain-map/1.0/";
const APPLE: &str = "http://ns.apple.com/HDRGainMap/1.0/";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

#[derive(Clone, Debug, PartialEq)]
pub struct Params {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub gamma: [f32; 3],
    pub base_offset: [f32; 3],
    pub alternate_offset: [f32; 3],
    pub base_headroom: f32,
    pub alternate_headroom: f32,
    pub use_base_space: bool,
}

#[derive(Debug)]
pub struct GainMap {
    pub pixels: Pixels,
    pub params: Params,
    pub space: Matrix,
}

impl Params {
    pub fn simple(max: f32) -> Self {
        Self {
            min: [0.0; 3],
            max: [max; 3],
            gamma: [1.0; 3],
            base_offset: [0.0; 3],
            alternate_offset: [0.0; 3],
            base_headroom: 0.0,
            alternate_headroom: max,
            use_base_space: true,
        }
    }

    pub fn weight(&self, headroom: f32) -> f32 {
        let span = self.alternate_headroom - self.base_headroom;
        if span == 0.0 {
            return 0.0;
        }
        let weight = ((headroom - self.base_headroom) / span).clamp(0.0, 1.0);
        weight * span.signum()
    }

    pub fn peak(&self, weight: f32) -> f32 {
        let headroom =
            self.base_headroom + (self.alternate_headroom - self.base_headroom) * weight.abs();
        headroom.max(0.0).exp2()
    }

    pub fn from_iso(data: &[u8]) -> Option<Self> {
        let mut bytes = Bytes::new(data);
        if bytes.u16()? != 0 {
            return None;
        }
        bytes.u16()?;
        let flags = bytes.u8()?;
        let channels = if flags & 0x80 != 0 { 3 } else { 1 };
        let common = if flags & 0x08 != 0 {
            Some(bytes.u32()?)
        } else {
            None
        };
        let mut fraction = |signed: bool| -> Option<f32> {
            let numerator = if signed {
                f64::from(bytes.i32()?)
            } else {
                f64::from(bytes.u32()?)
            };
            let denominator = match common {
                Some(value) => value,
                None => bytes.u32()?,
            };
            (denominator != 0).then(|| (numerator / f64::from(denominator)) as f32)
        };
        let base_headroom = fraction(false)?;
        let alternate_headroom = fraction(false)?;
        let mut params = Self {
            base_headroom,
            alternate_headroom,
            use_base_space: flags & 0x40 != 0,
            ..Self::simple(0.0)
        };
        for channel in 0..channels {
            params.min[channel] = fraction(true)?;
            params.max[channel] = fraction(true)?;
            params.gamma[channel] = fraction(false)?;
            params.base_offset[channel] = fraction(true)?;
            params.alternate_offset[channel] = fraction(true)?;
        }
        if channels == 1 {
            for values in [
                &mut params.min,
                &mut params.max,
                &mut params.gamma,
                &mut params.base_offset,
                &mut params.alternate_offset,
            ] {
                *values = [values[0]; 3];
            }
        }
        params.checked()
    }

    pub fn from_xmp(xmp: &str) -> Option<Self> {
        let document = roxmltree::Document::parse(xmp.trim_end_matches('\0')).ok()?;
        let values = |name: &str| -> Option<Vec<f32>> {
            document.descendants().find_map(|node| {
                if let Some(text) = node.attribute((ADOBE, name)) {
                    return text.trim().parse().ok().map(|v| vec![v]);
                }
                if !node.has_tag_name((ADOBE, name)) {
                    return None;
                }
                let items: Vec<f32> = node
                    .descendants()
                    .filter(|n| n.has_tag_name((RDF, "li")))
                    .filter_map(|n| n.text()?.trim().parse().ok())
                    .collect();
                if items.is_empty() {
                    node.text()?.trim().parse().ok().map(|v| vec![v])
                } else {
                    Some(items)
                }
            })
        };
        let flag = |name: &str| {
            document.descendants().any(|node| {
                let text = node
                    .attribute((ADOBE, name))
                    .or_else(|| node.has_tag_name((ADOBE, name)).then(|| node.text())?);
                text.is_some_and(|text| text.trim().eq_ignore_ascii_case("true"))
            })
        };
        values("Version")?;
        let channels = |name: &str, default: f32| -> [f32; 3] {
            match values(name).as_deref() {
                Some([r, g, b]) => [*r, *g, *b],
                Some([v, ..]) => [*v; 3],
                _ => [default; 3],
            }
        };
        let single = |name: &str| values(name)?.first().copied();
        let base_is_hdr = flag("BaseRenditionIsHDR");
        let sdr_offset = channels("OffsetSDR", 1.0 / 64.0);
        let hdr_offset = channels("OffsetHDR", 1.0 / 64.0);
        let (base_offset, alternate_offset) = if base_is_hdr {
            (hdr_offset, sdr_offset)
        } else {
            (sdr_offset, hdr_offset)
        };
        let capacity = (single("HDRCapacityMin"), single("HDRCapacityMax"));
        let (base_headroom, alternate_headroom) = match capacity {
            (None, None) => (
                single("BaseHeadroom").unwrap_or(f32::from(base_is_hdr)),
                single("AlternateHeadroom").unwrap_or(f32::from(!base_is_hdr)),
            ),
            (low, high) if base_is_hdr => (high.unwrap_or(1.0), low.unwrap_or(0.0)),
            (low, high) => (low.unwrap_or(0.0), high.unwrap_or(1.0)),
        };
        Self {
            min: channels("GainMapMin", 0.0),
            max: channels("GainMapMax", 1.0),
            gamma: channels("Gamma", 1.0),
            base_offset,
            alternate_offset,
            base_headroom,
            alternate_headroom,
            use_base_space: true,
        }
        .checked()
    }

    fn checked(self) -> Option<Self> {
        let finite = [
            &self.min,
            &self.max,
            &self.gamma,
            &self.base_offset,
            &self.alternate_offset,
        ]
        .into_iter()
        .flatten()
        .chain([&self.base_headroom, &self.alternate_headroom])
        .all(|v| v.is_finite());
        (finite && self.gamma.iter().all(|g| *g > 0.0)).then_some(self)
    }
}

impl GainMap {
    pub fn new(pixels: Pixels, params: Params, base: &Matrix, own: Option<Matrix>) -> Self {
        let space = if params.use_base_space {
            *base
        } else {
            own.unwrap_or(*base)
        };
        Self {
            pixels,
            params,
            space,
        }
    }

    pub fn apple(pixels: Pixels, headroom: f32) -> Option<Self> {
        if headroom <= 1.0 || !headroom.is_finite() {
            return None;
        }
        let stops = headroom.log2();
        let table: Vec<u16> = (0..=255u8)
            .map(|code| {
                let gain = srgb_to_linear(f32::from(code) / 255.0);
                let recovery = (1.0 + (headroom - 1.0) * gain).log2() / stops;
                (recovery.clamp(0.0, 1.0) * 65535.0).round() as u16
            })
            .collect();
        let (width, height) = pixels.dimensions();
        let codes: Vec<u16> = match pixels.samples() {
            Samples::U8(samples) => samples.iter().map(|v| table[*v as usize]).collect(),
            _ => pixels
                .into_u16()
                .into_iter()
                .map(|v| table[(v >> 8) as usize])
                .collect(),
        };
        Some(Self {
            pixels: Pixels::from_u16(width, height, codes),
            params: Params::simple(stops),
            space: IDENTITY,
        })
    }
}

fn apple_headroom(xmp: &str, primary: &Jpeg<'_>) -> Option<f32> {
    let document = roxmltree::Document::parse(xmp.trim_end_matches('\0')).ok()?;
    let value = |name: &str| {
        document.descendants().find_map(|node| {
            node.attribute((APPLE, name))
                .or_else(|| node.has_tag_name((APPLE, name)).then(|| node.text())?)
                .map(str::to_owned)
        })
    };
    value("HDRGainMapVersion")?;
    value("HDRGainMapHeadroom")
        .and_then(|text| text.trim().parse().ok())
        .or_else(|| metadata::apple_headroom(primary.exif()?))
}

pub fn from_jpeg(
    file: &[u8],
    base: &Matrix,
    decode: impl Fn(&[u8]) -> Option<Pixels>,
) -> Option<GainMap> {
    let primary = Jpeg::parse(file)?;
    for map in jpeg::embedded(&file[primary.len..]) {
        let own = || {
            Icc::parse(&map.icc()?)?
                .signal()
                .map(|s| s.primaries.to_bt709())
        };
        let params = map
            .iso_gain_map()
            .and_then(Params::from_iso)
            .or_else(|| map.xmp().and_then(Params::from_xmp));
        if let Some(params) = params {
            return Some(GainMap::new(decode(map.bytes)?, params, base, own()));
        }
        if let Some(headroom) = map.xmp().and_then(|xmp| apple_headroom(xmp, &primary)) {
            return GainMap::apple(decode(map.bytes)?, headroom);
        }
    }
    None
}

#[cfg(test)]
mod tests;
