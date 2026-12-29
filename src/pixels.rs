use half::f16;
use image::DynamicImage;
use image::metadata::Orientation;
use rayon::prelude::*;

use crate::color::{Linearizer, Signal, linear_to_srgb, tone_map};

#[derive(Clone, Debug, PartialEq)]
pub enum Samples {
    U8(Vec<u8>),
    U16(Vec<u16>),
    F16(Vec<f16>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pixels {
    width: u32,
    height: u32,
    samples: Samples,
}

#[derive(Clone, Copy)]
pub enum PixelsRef<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
    F16(&'a [f16]),
}

impl PixelsRef<'_> {
    pub fn len(&self) -> usize {
        match self {
            PixelsRef::U8(s) => s.len() / 4,
            PixelsRef::U16(s) => s.len() / 4,
            PixelsRef::F16(s) => s.len() / 4,
        }
    }

    pub fn codes(&self, index: usize) -> ([u16; 3], f32) {
        let at = index * 4;
        match self {
            PixelsRef::U8(s) => {
                let px = &s[at..at + 4];
                (
                    [px[0].into(), px[1].into(), px[2].into()],
                    f32::from(px[3]) / 255.0,
                )
            }
            PixelsRef::U16(s) => {
                let px = &s[at..at + 4];
                ([px[0], px[1], px[2]], f32::from(px[3]) / 65535.0)
            }
            PixelsRef::F16(s) => {
                let px = &s[at..at + 4];
                (
                    [px[0].to_bits(), px[1].to_bits(), px[2].to_bits()],
                    px[3].to_f32(),
                )
            }
        }
    }
}

impl Pixels {
    fn new(width: u32, height: u32, samples: Samples) -> Self {
        let len = match &samples {
            Samples::U8(s) => s.len(),
            Samples::U16(s) => s.len(),
            Samples::F16(s) => s.len(),
        };
        assert_eq!(len, width as usize * height as usize * 4);
        Self {
            width,
            height,
            samples,
        }
    }

    pub fn from_u8(width: u32, height: u32, samples: Vec<u8>) -> Self {
        Self::new(width, height, Samples::U8(samples))
    }

    pub fn from_u16(width: u32, height: u32, samples: Vec<u16>) -> Self {
        Self::new(width, height, Samples::U16(samples))
    }

    pub fn from_f16(width: u32, height: u32, samples: Vec<f16>) -> Self {
        Self::new(width, height, Samples::F16(samples))
    }

    pub fn from_f32(width: u32, height: u32, samples: &[f32]) -> Self {
        let samples = samples
            .par_iter()
            .map(|v| f16::from_f32(v.clamp(-65504.0, 65504.0)))
            .collect();
        Self::from_f16(width, height, samples)
    }

    pub fn from_image(image: DynamicImage) -> Self {
        let (width, height) = (image.width(), image.height());
        match image {
            DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_) => {
                Self::from_f32(width, height, image.into_rgba32f().as_raw())
            }
            DynamicImage::ImageLuma16(_)
            | DynamicImage::ImageLumaA16(_)
            | DynamicImage::ImageRgb16(_)
            | DynamicImage::ImageRgba16(_) => {
                Self::from_u16(width, height, image.into_rgba16().into_raw())
            }
            _ => Self::from_u8(width, height, image.into_rgba8().into_raw()),
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn samples(&self) -> &Samples {
        &self.samples
    }

    pub fn bytes(&self) -> &[u8] {
        match &self.samples {
            Samples::U8(s) => s,
            Samples::U16(s) => bytemuck::cast_slice(s),
            Samples::F16(s) => bytemuck::cast_slice(s),
        }
    }

    pub fn view(&self) -> PixelsRef<'_> {
        match &self.samples {
            Samples::U8(s) => PixelsRef::U8(s),
            Samples::U16(s) => PixelsRef::U16(s),
            Samples::F16(s) => PixelsRef::F16(s),
        }
    }

    pub fn into_u8(self) -> Vec<u8> {
        match self.samples {
            Samples::U8(s) => s,
            _ => self
                .into_u16()
                .into_iter()
                .map(|v| ((u32::from(v) + 128) / 257) as u8)
                .collect(),
        }
    }

    pub fn into_u16(self) -> Vec<u16> {
        match self.samples {
            Samples::U8(s) => s.into_iter().map(|v| u16::from(v) * 257).collect(),
            Samples::U16(s) => s,
            Samples::F16(s) => s
                .into_iter()
                .map(|v| (v.to_f32().clamp(0.0, 1.0) * 65535.0).round() as u16)
                .collect(),
        }
    }

    pub fn oriented(self, orientation: Orientation) -> Self {
        if orientation == Orientation::NoTransforms {
            return self;
        }
        let (width, height) = (self.width, self.height);
        match self.samples {
            Samples::U8(s) => {
                let (w, h, s) = orient(&s, width, height, orientation);
                Self::from_u8(w, h, s)
            }
            Samples::U16(s) => {
                let (w, h, s) = orient(&s, width, height, orientation);
                Self::from_u16(w, h, s)
            }
            Samples::F16(s) => {
                let (w, h, s) = orient(&s, width, height, orientation);
                Self::from_f16(w, h, s)
            }
        }
    }

    pub fn crop(&self, x: i64, y: i64, width: u32, height: u32) -> Self {
        let samples = match &self.samples {
            Samples::U8(s) => Samples::U8(crop(s, self.dimensions(), x, y, width, height)),
            Samples::U16(s) => Samples::U16(crop(s, self.dimensions(), x, y, width, height)),
            Samples::F16(s) => Samples::F16(crop(s, self.dimensions(), x, y, width, height)),
        };
        Self::new(width, height, samples)
    }

    pub fn halved(&self, signal: &Signal) -> Self {
        let (width, height) = self.dimensions();
        let (half_width, half_height) = (width.div_ceil(2), height.div_ceil(2));
        let view = self.view();
        let linear = Linearizer::new(view, signal);
        let mut samples = vec![f16::ZERO; half_width as usize * half_height as usize * 4];
        samples
            .par_chunks_exact_mut(half_width as usize * 4)
            .enumerate()
            .for_each(|(y, row)| {
                let top = y as u32 * 2;
                let bottom = (top + 1).min(height - 1);
                for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let left = x as u32 * 2;
                    let right = (left + 1).min(width - 1);
                    let mut sum = [0f32; 4];
                    for (sx, sy) in [(left, top), (right, top), (left, bottom), (right, bottom)] {
                        let index = sy as usize * width as usize + sx as usize;
                        let rgba = linear.premultiplied(view, index);
                        sum.iter_mut().zip(rgba).for_each(|(s, v)| *s += v);
                    }
                    px.iter_mut()
                        .zip(sum)
                        .for_each(|(d, s)| *d = f16::from_f32(s / 4.0));
                }
            });
        Self::from_f16(half_width, half_height, samples)
    }

    pub fn to_srgb8(&self, signal: &Signal, peak: f32) -> Vec<u8> {
        let view = self.view();
        let linear = Linearizer::new(view, signal);
        let mut out = vec![0u8; view.len() * 4];
        out.par_chunks_exact_mut(4)
            .enumerate()
            .for_each(|(index, px)| {
                let [r, g, b, a] = linear.premultiplied(view, index);
                px.copy_from_slice(&encode_srgb8([r, g, b, a], peak));
            });
        out
    }

    pub fn scaled_srgb8(&self, signal: &Signal, peak: f32, max: u32) -> (u32, u32, Vec<u8>) {
        let (width, height) = self.dimensions();
        let scale = (f64::from(max) / f64::from(width.max(height))).min(1.0);
        let target_width = ((f64::from(width) * scale).round() as u32).max(1);
        let target_height = ((f64::from(height) * scale).round() as u32).max(1);
        let view = self.view();
        let linear = Linearizer::new(view, signal);
        let span = |index: u32, target: u32, source: u32| {
            let start = (u64::from(index) * u64::from(source) / u64::from(target)) as u32;
            let end = (u64::from(index + 1) * u64::from(source)).div_ceil(u64::from(target)) as u32;
            (start, end.clamp(start + 1, source))
        };
        let mut out = vec![0u8; target_width as usize * target_height as usize * 4];
        out.par_chunks_exact_mut(target_width as usize * 4)
            .enumerate()
            .for_each(|(y, row)| {
                let (top, bottom) = span(y as u32, target_height, height);
                for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let (left, right) = span(x as u32, target_width, width);
                    let mut sum = [0f32; 4];
                    for sy in top..bottom {
                        for sx in left..right {
                            let index = sy as usize * width as usize + sx as usize;
                            let rgba = linear.premultiplied(view, index);
                            sum.iter_mut().zip(rgba).for_each(|(s, v)| *s += v);
                        }
                    }
                    let count = ((bottom - top) * (right - left)) as f32;
                    px.copy_from_slice(&encode_srgb8(sum.map(|v| v / count), peak));
                }
            });
        (target_width, target_height, out)
    }
}

fn encode_srgb8([r, g, b, a]: [f32; 4], peak: f32) -> [u8; 4] {
    if a <= 0.0 {
        return [0; 4];
    }
    let rgb = tone_map([r / a, g / a, b / a], peak, 1.0);
    let [r, g, b] = rgb.map(|v| (linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8);
    [r, g, b, (a.min(1.0) * 255.0).round() as u8]
}

fn orient<T: Copy + Default + Send + Sync>(
    source: &[T],
    width: u32,
    height: u32,
    orientation: Orientation,
) -> (u32, u32, Vec<T>) {
    let swap = matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let (out_width, out_height) = if swap {
        (height, width)
    } else {
        (width, height)
    };
    let (w, h) = (width as usize - 1, height as usize - 1);
    let locate = |x: usize, y: usize| match orientation {
        Orientation::NoTransforms => (x, y),
        Orientation::FlipHorizontal => (w - x, y),
        Orientation::FlipVertical => (x, h - y),
        Orientation::Rotate180 => (w - x, h - y),
        Orientation::Rotate90 => (y, h - x),
        Orientation::Rotate270 => (w - y, x),
        Orientation::Rotate90FlipH => (y, x),
        Orientation::Rotate270FlipH => (w - y, h - x),
    };
    let mut out = vec![T::default(); source.len()];
    out.par_chunks_exact_mut(out_width as usize * 4)
        .enumerate()
        .for_each(|(y, row)| {
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (sx, sy) = locate(x, y);
                let at = (sy * width as usize + sx) * 4;
                px.copy_from_slice(&source[at..at + 4]);
            }
        });
    (out_width, out_height, out)
}

fn crop<T: Copy>(
    source: &[T],
    (source_width, source_height): (u32, u32),
    x: i64,
    y: i64,
    width: u32,
    height: u32,
) -> Vec<T> {
    let max_x = i64::from(source_width) - 1;
    let max_y = i64::from(source_height) - 1;
    let mut out = Vec::with_capacity(width as usize * height as usize * 4);
    for row in 0..i64::from(height) {
        let sy = (y + row).clamp(0, max_y);
        for column in 0..i64::from(width) {
            let sx = (x + column).clamp(0, max_x);
            let at = (sy * i64::from(source_width) + sx) as usize * 4;
            out.extend_from_slice(&source[at..at + 4]);
        }
    }
    out
}

#[cfg(test)]
mod tests;
