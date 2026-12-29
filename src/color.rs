use std::sync::Arc;

use half::f16;
use moxcms::{ColorProfile, DataColorSpace, ProfileText, ToneReprCurve};
use rayon::prelude::*;

use crate::pixels::{Pixels, PixelsRef};

pub const REFERENCE_WHITE_NITS: f32 = 203.0;
pub const CURVE_SIZE: usize = 4096;

pub type Matrix = [[f32; 3]; 3];

pub const IDENTITY: Matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
const P3_TO_BT709: Matrix = [
    [1.2249401, -0.2249404, 0.0],
    [-0.0420569, 1.0420571, 0.0],
    [-0.0196376, -0.0786361, 1.0982735],
];
const BT2020_TO_BT709: Matrix = [
    [1.660_491, -0.5876411, -0.0728499],
    [-0.1245505, 1.1328999, -0.0083494],
    [-0.0181508, -0.1005789, 1.1187297],
];

const PQ_M1: f32 = 2610.0 / 16384.0;
const PQ_M2: f32 = 2523.0 / 32.0;
const PQ_C1: f32 = 3424.0 / 4096.0;
const PQ_C2: f32 = 2413.0 / 128.0;
const PQ_C3: f32 = 2392.0 / 128.0;

#[derive(Debug, PartialEq)]
pub struct Curve(pub [Vec<f32>; 3]);

impl Curve {
    fn eval(&self, channel: usize, value: f32) -> f32 {
        let table = &self.0[channel];
        let position = value.clamp(0.0, 1.0) * (table.len() - 1) as f32;
        let index = position as usize;
        let next = (index + 1).min(table.len() - 1);
        table[index] + (table[next] - table[index]) * (position - index as f32)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Transfer {
    Srgb,
    Linear,
    Pq,
    Hlg,
    Curve(Arc<Curve>),
}

impl Transfer {
    pub fn to_linear(&self, channel: usize, value: f32) -> f32 {
        match self {
            Transfer::Srgb => srgb_to_linear(value),
            Transfer::Linear => value,
            Transfer::Pq => pq_to_nits(value) / REFERENCE_WHITE_NITS,
            Transfer::Hlg => hlg_to_scene(value),
            Transfer::Curve(curve) => curve.eval(channel, value),
        }
    }

    pub fn is_hdr(&self) -> bool {
        matches!(self, Transfer::Linear | Transfer::Pq | Transfer::Hlg)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Primaries {
    Bt709,
    DisplayP3,
    Bt2020,
    Custom { name: Arc<str>, to_bt709: Matrix },
}

impl Primaries {
    pub fn to_bt709(&self) -> Matrix {
        match self {
            Primaries::Bt709 => IDENTITY,
            Primaries::DisplayP3 => P3_TO_BT709,
            Primaries::Bt2020 => BT2020_TO_BT709,
            Primaries::Custom { to_bt709, .. } => *to_bt709,
        }
    }

    fn name(&self) -> &str {
        match self {
            Primaries::Bt709 => "sRGB",
            Primaries::DisplayP3 => "Display P3",
            Primaries::Bt2020 => "BT.2020",
            Primaries::Custom { name, .. } => name,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Signal {
    pub transfer: Transfer,
    pub primaries: Primaries,
    pub premultiplied: bool,
}

impl Signal {
    pub const SRGB: Self = Self::new(Transfer::Srgb, Primaries::Bt709);
    pub const LINEAR: Self = Self::new(Transfer::Linear, Primaries::Bt709);
    pub const WORKING: Self = Self {
        transfer: Transfer::Linear,
        primaries: Primaries::Bt709,
        premultiplied: true,
    };

    pub const fn new(transfer: Transfer, primaries: Primaries) -> Self {
        Self {
            transfer,
            primaries,
            premultiplied: false,
        }
    }

    pub fn from_cicp(primaries: u8, transfer: u8) -> Option<Self> {
        let primaries = match primaries {
            1 => Primaries::Bt709,
            9 => Primaries::Bt2020,
            11 | 12 => Primaries::DisplayP3,
            _ => return None,
        };
        let transfer = match transfer {
            1 | 6 | 13 | 14 | 15 => Transfer::Srgb,
            8 => Transfer::Linear,
            16 => Transfer::Pq,
            18 => Transfer::Hlg,
            _ => return None,
        };
        Some(Self::new(transfer, primaries))
    }

    pub fn describe(&self) -> String {
        let transfer = match self.transfer {
            Transfer::Srgb | Transfer::Curve(_) => "SDR",
            Transfer::Linear => "HDR linear",
            Transfer::Pq => "HDR PQ",
            Transfer::Hlg => "HDR HLG",
        };
        format!("{transfer} {}", self.primaries.name())
    }
}

pub struct Icc {
    profile: ColorProfile,
}

impl Icc {
    pub fn parse(data: &[u8]) -> Option<Self> {
        ColorProfile::new_from_slice(data)
            .ok()
            .map(|profile| Self { profile })
    }

    pub fn is_cmyk(&self) -> bool {
        self.profile.color_space == DataColorSpace::Cmyk
    }

    pub fn profile(&self) -> &ColorProfile {
        &self.profile
    }

    pub fn signal(&self) -> Option<Signal> {
        signal_from_profile(&self.profile)
    }
}

pub fn apply_icc(pixels: Pixels, icc: &Icc) -> (Pixels, Signal) {
    if let Some(signal) = icc.signal() {
        return (pixels, signal);
    }
    if icc.profile.color_space != DataColorSpace::Rgb {
        return (pixels, Signal::SRGB);
    }
    let (target, signal) = wide_target();
    let Ok(transform) = icc.profile.create_transform_16bit(
        moxcms::Layout::Rgba,
        &target,
        moxcms::Layout::Rgba,
        moxcms::TransformOptions::default(),
    ) else {
        return (pixels, Signal::SRGB);
    };
    let (width, height) = pixels.dimensions();
    let source = pixels.into_u16();
    let mut converted = vec![0u16; source.len()];
    let row = width as usize * 4;
    let ok = converted
        .par_chunks_exact_mut(row)
        .zip(source.par_chunks_exact(row))
        .all(|(dst, src)| transform.transform(src, dst).is_ok());
    if ok {
        (Pixels::from_u16(width, height, converted), signal)
    } else {
        (Pixels::from_u16(width, height, source), Signal::SRGB)
    }
}

pub fn wide_target() -> (ColorProfile, Signal) {
    let srgb = ColorProfile::new_srgb();
    let mut target = ColorProfile::new_bt2020();
    target.red_trc = srgb.red_trc;
    target.green_trc = srgb.green_trc;
    target.blue_trc = srgb.blue_trc;
    target.cicp = None;
    (target, Signal::new(Transfer::Srgb, Primaries::Bt2020))
}

pub fn signal_from_profile(profile: &ColorProfile) -> Option<Signal> {
    if let Some(cicp) = &profile.cicp
        && let Some(signal) = Signal::from_cicp(
            cicp.color_primaries as u8,
            cicp.transfer_characteristics as u8,
        )
    {
        return Some(signal);
    }
    match profile.color_space {
        DataColorSpace::Gray => {
            let table = curve_table(profile.gray_trc.as_ref()?)?;
            let transfer = classify_curve([table.clone(), table.clone(), table]);
            Some(Signal::new(transfer, Primaries::Bt709))
        }
        DataColorSpace::Rgb => {
            if !profile.is_matrix_shaper() {
                return None;
            }
            let curves = [
                curve_table(profile.red_trc.as_ref()?)?,
                curve_table(profile.green_trc.as_ref()?)?,
                curve_table(profile.blue_trc.as_ref()?)?,
            ];
            let matrix = profile.transform_matrix(&ColorProfile::new_srgb()).v;
            let to_bt709 = matrix.map(|row| row.map(|v| v as f32));
            Some(Signal::new(
                classify_curve(curves),
                classify_primaries(to_bt709, profile),
            ))
        }
        _ => None,
    }
}

fn classify_curve(curves: [Vec<f32>; 3]) -> Transfer {
    let is_srgb = curves.iter().all(|table| {
        table
            .iter()
            .enumerate()
            .all(|(i, v)| (v - srgb_to_linear(i as f32 / (table.len() - 1) as f32)).abs() < 0.0015)
    });
    if is_srgb {
        Transfer::Srgb
    } else {
        Transfer::Curve(Arc::new(Curve(curves)))
    }
}

fn classify_primaries(to_bt709: Matrix, profile: &ColorProfile) -> Primaries {
    let near = |other: Matrix| {
        to_bt709
            .iter()
            .flatten()
            .zip(other.iter().flatten())
            .all(|(a, b)| (a - b).abs() < 0.004)
    };
    if near(IDENTITY) {
        Primaries::Bt709
    } else if near(P3_TO_BT709) {
        Primaries::DisplayP3
    } else if near(BT2020_TO_BT709) {
        Primaries::Bt2020
    } else {
        Primaries::Custom {
            name: profile_name(profile).into(),
            to_bt709,
        }
    }
}

fn profile_name(profile: &ColorProfile) -> String {
    let name = match &profile.description {
        Some(ProfileText::PlainString(text)) => text.clone(),
        Some(ProfileText::Localizable(entries)) => entries
            .first()
            .map(|entry| entry.value.clone())
            .unwrap_or_default(),
        Some(ProfileText::Description(description)) => description.ascii_string.clone(),
        None => String::new(),
    };
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(48)
        .collect::<String>()
        .trim()
        .into();
    if name.is_empty() {
        "ICC profile".into()
    } else {
        name
    }
}

fn curve_table(curve: &ToneReprCurve) -> Option<Vec<f32>> {
    let eval: Box<dyn Fn(f32) -> f32> = match curve {
        ToneReprCurve::Lut(lut) => match lut.len() {
            0 => Box::new(|x| x),
            1 => {
                let gamma = f32::from(lut[0]) / 256.0;
                Box::new(move |x| x.powf(gamma))
            }
            len => Box::new(move |x| {
                let position = x * (len - 1) as f32;
                let index = position as usize;
                let next = (index + 1).min(len - 1);
                let low = f32::from(lut[index]);
                let high = f32::from(lut[next]);
                (low + (high - low) * (position - index as f32)) / 65535.0
            }),
        },
        ToneReprCurve::Parametric(params) => parametric_curve(params)?,
    };
    Some(
        (0..CURVE_SIZE)
            .map(|i| eval(i as f32 / (CURVE_SIZE - 1) as f32).clamp(0.0, 1.0))
            .collect(),
    )
}

fn parametric_curve(params: &[f32]) -> Option<Box<dyn Fn(f32) -> f32>> {
    let (g, a, b, c, d, e, f) = match *params {
        [g] => (g, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0),
        [g, a, b] => (g, a, b, 0.0, -b / a, 0.0, 0.0),
        [g, a, b, c] => (g, a, b, 0.0, -b / a, c, c),
        [g, a, b, c, d] => (g, a, b, c, d, 0.0, 0.0),
        [g, a, b, c, d, e, f] => (g, a, b, c, d, e, f),
        _ => return None,
    };
    Some(Box::new(move |x| {
        if x >= d {
            (a * x + b).max(0.0).powf(g) + e
        } else {
            c * x + f
        }
    }))
}

pub fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

pub fn linear_to_srgb(value: f32) -> f32 {
    if value <= 0.0031308 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

pub fn pq_to_nits(value: f32) -> f32 {
    let p = value.clamp(0.0, 1.0).powf(1.0 / PQ_M2);
    10000.0 * ((p - PQ_C1).max(0.0) / (PQ_C2 - PQ_C3 * p)).powf(1.0 / PQ_M1)
}

pub fn nits_to_pq(nits: f32) -> f32 {
    let y = (nits / 10000.0).clamp(0.0, 1.0).powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y)).powf(PQ_M2)
}

fn hlg_to_scene(value: f32) -> f32 {
    let x = value.clamp(0.0, 1.0);
    if x <= 0.5 {
        x * x / 3.0
    } else {
        (((x - 0.559_910_7) / 0.178_832_77).exp() + 0.284_668_92) / 12.0
    }
}

pub fn invert(m: Matrix) -> Matrix {
    let cofactor = |r: usize, c: usize| {
        let (r1, r2) = ((r + 1) % 3, (r + 2) % 3);
        let (c1, c2) = ((c + 1) % 3, (c + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let det = m[0][0] * cofactor(0, 0) + m[0][1] * cofactor(0, 1) + m[0][2] * cofactor(0, 2);
    let mut out = IDENTITY;
    for (r, row) in out.iter_mut().enumerate() {
        for (c, value) in row.iter_mut().enumerate() {
            *value = cofactor(c, r) / det;
        }
    }
    out
}

pub fn transform(m: &Matrix, v: [f32; 3]) -> [f32; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

const HIGHLIGHT_SLOPE: f32 = 0.2;

pub fn tone_map(rgb: [f32; 3], source_peak: f32, target_peak: f32) -> [f32; 3] {
    let peak = rgb[0].max(rgb[1]).max(rgb[2]);
    if source_peak <= target_peak || peak <= 0.0 {
        return rgb;
    }
    let source = nits_to_pq(source_peak * REFERENCE_WHITE_NITS);
    let target = nits_to_pq(target_peak * REFERENCE_WHITE_NITS) / source;
    let value = (nits_to_pq(peak * REFERENCE_WHITE_NITS) / source).min(1.0);
    let knee = (1.5 * target - 0.5).max(0.0);
    if value <= knee {
        return rgb;
    }
    let t = (value - knee) / (1.0 - knee);
    let (t2, t3) = (t * t, t * t * t);
    let mapped = (2.0 * t3 - 3.0 * t2 + 1.0) * knee
        + (t3 - 2.0 * t2 + t) * (1.0 - knee)
        + (3.0 * t2 - 2.0 * t3) * target
        + (t3 - t2) * (1.0 - knee) * HIGHLIGHT_SLOPE;
    let scale = pq_to_nits(mapped * source) / REFERENCE_WHITE_NITS / peak;
    rgb.map(|v| v * scale)
}

pub struct Linearizer {
    tables: [Vec<f32>; 3],
    matrix: Matrix,
    hlg: bool,
    premultiplied: bool,
}

impl Linearizer {
    pub fn new(pixels: PixelsRef<'_>, signal: &Signal) -> Self {
        let table = |channel: usize| -> Vec<f32> {
            match pixels {
                PixelsRef::U8(_) => (0..256)
                    .map(|i| signal.transfer.to_linear(channel, i as f32 / 255.0))
                    .collect(),
                PixelsRef::U16(_) => (0..65536)
                    .into_par_iter()
                    .map(|i| signal.transfer.to_linear(channel, i as f32 / 65535.0))
                    .collect(),
                PixelsRef::F16(_) => (0..=u16::MAX)
                    .into_par_iter()
                    .map(|i| {
                        let value = f16::from_bits(i).to_f32();
                        if value.is_finite() {
                            signal.transfer.to_linear(channel, value)
                        } else {
                            0.0
                        }
                    })
                    .collect(),
            }
        };
        let tables = if matches!(signal.transfer, Transfer::Curve(_)) {
            [table(0), table(1), table(2)]
        } else {
            let shared = table(0);
            [shared.clone(), shared.clone(), shared]
        };
        Self {
            tables,
            matrix: signal.primaries.to_bt709(),
            hlg: signal.transfer == Transfer::Hlg,
            premultiplied: signal.premultiplied,
        }
    }

    pub fn premultiplied(&self, pixels: PixelsRef<'_>, index: usize) -> [f32; 4] {
        let (code, alpha) = pixels.codes(index);
        let mut rgb = [
            self.tables[0][code[0] as usize],
            self.tables[1][code[1] as usize],
            self.tables[2][code[2] as usize],
        ];
        if self.hlg {
            let luma = 0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2];
            let gain = 1000.0 / REFERENCE_WHITE_NITS * luma.max(1e-6).powf(0.2);
            rgb = rgb.map(|v| v * gain);
        }
        let rgb = transform(&self.matrix, rgb);
        let scale = if self.premultiplied { 1.0 } else { alpha };
        [rgb[0] * scale, rgb[1] * scale, rgb[2] * scale, alpha]
    }
}

pub fn content_peak(pixels: &Pixels, signal: &Signal) -> f32 {
    const BINS: usize = 2048;
    const MAX_SAMPLES: usize = 4_000_000;
    if !signal.transfer.is_hdr() {
        return 1.0;
    }
    let view = pixels.view();
    let count = view.len();
    let step = count.div_ceil(MAX_SAMPLES).max(1);
    let linear = Linearizer::new(view, signal);
    let histogram = (0..count.div_ceil(step))
        .into_par_iter()
        .fold(
            || vec![0u32; BINS],
            |mut bins, i| {
                let rgba = linear.premultiplied(view, i * step);
                let peak = rgba[0].max(rgba[1]).max(rgba[2]).max(0.0);
                let code = nits_to_pq(peak * REFERENCE_WHITE_NITS);
                bins[(code * (BINS - 1) as f32).ceil() as usize] += 1;
                bins
            },
        )
        .reduce(
            || vec![0u32; BINS],
            |mut a, b| {
                a.iter_mut().zip(b).for_each(|(a, b)| *a += b);
                a
            },
        );
    let samples: u64 = histogram.iter().map(|n| u64::from(*n)).sum();
    let mut above = samples / 20_000;
    for (bin, n) in histogram.iter().enumerate().rev() {
        let n = u64::from(*n);
        if n > above {
            let nits = pq_to_nits(bin as f32 / (BINS - 1) as f32);
            return (nits / REFERENCE_WHITE_NITS).max(1.0);
        }
        above -= n;
    }
    1.0
}

#[cfg(test)]
mod tests;
