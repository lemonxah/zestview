mod heif;
mod jp2;
mod jxl;
mod psd;
mod raster;
#[cfg(feature = "raw")]
mod raw;
mod svg;

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use resvg::usvg;
use thiserror::Error;

use crate::color::{Signal, content_peak};
use crate::gainmap::GainMap;
use crate::metadata::Fields;
use crate::pixels::Pixels;
use crate::pyramid::Pyramid;
use crate::tiles::TileSource;

pub use heif::HeifFrames;
pub use jxl::JxlFrames;
pub use raster::RasterFrames;

pub const RASTER_EXTENSIONS: &[&str] = &[
    "png", "apng", "jpg", "jpeg", "jpe", "jfif", "gif", "webp", "bmp", "ico", "tif", "tiff", "tga",
    "dds", "hdr", "exr", "pnm", "pbm", "pgm", "ppm", "pam", "ff", "qoi",
];
const SVG_EXTENSIONS: &[&str] = &["svg", "svgz"];
const HEIF_EXTENSIONS: &[&str] = &["heic", "heif", "hif", "heics", "heifs", "avif", "avifs"];
const JXL_EXTENSIONS: &[&str] = &["jxl"];
const JP2_EXTENSIONS: &[&str] = &["jp2", "j2k", "j2c", "jpc", "jpf", "jpx"];
const PSD_EXTENSIONS: &[&str] = &["psd", "psb"];
#[cfg(feature = "raw")]
const RAW_EXTENSIONS: &[&str] = &[
    "3fr", "ari", "arw", "cr2", "cr3", "crm", "crw", "dcr", "dcs", "dng", "erf", "fff", "iiq",
    "kdc", "mef", "mos", "mrw", "nef", "nrw", "orf", "ori", "pef", "raf", "raw", "rw2", "rwl",
    "srw", "x3f",
];
#[cfg(not(feature = "raw"))]
const RAW_EXTENSIONS: &[&str] = &[];

const EXTENSIONS: &[&[&str]] = &[
    RASTER_EXTENSIONS,
    SVG_EXTENSIONS,
    HEIF_EXTENSIONS,
    JXL_EXTENSIONS,
    JP2_EXTENSIONS,
    PSD_EXTENSIONS,
    RAW_EXTENSIONS,
];

pub const STACK_SIZE: usize = 64 << 20;
const READ_CHUNK: usize = 1 << 20;
const DEFAULT_FRAME_DELAY: Duration = Duration::from_millis(100);
const MIN_FRAME_DELAY: Duration = Duration::from_millis(11);

#[derive(Error, Debug)]
pub enum DecodeError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Image(#[from] image::ImageError),
    #[error("svg: {0}")]
    Svg(#[from] usvg::Error),
    #[error("heif: {0}")]
    Heif(#[from] libheif_rs::HeifError),
    #[error("jxl: {0}")]
    Jxl(String),
    #[error("jpeg 2000: {0}")]
    Jp2(String),
    #[error("psd: {0}")]
    Psd(&'static str),
    #[cfg(feature = "raw")]
    #[error("raw: {0}")]
    Raw(String),
    #[error("{0}")]
    Other(String),
    #[error("the image needs {need} MB of memory and {limit} MB is available")]
    TooLarge { need: u64, limit: u64 },
    #[error("cancelled")]
    Cancelled,
}

#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub fn check(&self) -> Result<(), DecodeError> {
        if self.is_cancelled() {
            Err(DecodeError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone)]
pub struct Context {
    pub cancel: Cancel,
    pub max_alloc: u64,
    pub max_texture: u32,
    pub tiles: bool,
}

impl Context {
    pub fn new(max_texture: u32) -> Self {
        Self {
            cancel: Cancel::default(),
            max_alloc: available_memory() / 2,
            max_texture,
            tiles: true,
        }
    }

    pub fn reserve(&self, bytes: u64) -> Result<(), DecodeError> {
        if bytes > self.max_alloc {
            return Err(DecodeError::TooLarge {
                need: bytes >> 20,
                limit: self.max_alloc >> 20,
            });
        }
        self.cancel.check()
    }

    pub fn reserve_pixels(&self, width: u32, height: u32, size: u64) -> Result<(), DecodeError> {
        let pixels = u64::from(width) * u64::from(height);
        self.reserve(pixels.saturating_mul(size))
    }

    pub fn read(&self, path: &Path) -> Result<Vec<u8>, DecodeError> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        self.reserve(len)?;
        let mut data = Vec::with_capacity(len as usize);
        loop {
            self.cancel.check()?;
            let read = (&mut file).take(READ_CHUNK as u64).read_to_end(&mut data)?;
            if read == 0 {
                return Ok(data);
            }
        }
    }
}

pub fn available_memory() -> u64 {
    const FALLBACK: u64 = 4 << 30;
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| {
            let line = text.lines().find(|l| l.starts_with("MemAvailable:"))?;
            line.split_whitespace().nth(1)?.parse::<u64>().ok()
        })
        .map_or(FALLBACK, |kilobytes| kilobytes * 1024)
}

#[derive(Clone)]
pub struct SharedBytes(pub Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

pub struct Frame {
    pub pixels: Arc<Pixels>,
    pub delay: Duration,
}

pub trait FrameReader {
    fn next_frame(&mut self) -> Option<Result<Frame, DecodeError>>;
    fn rewind(&mut self) -> Result<(), DecodeError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimationKind {
    Raster(image::ImageFormat),
    Jxl,
    Heif,
}

#[derive(Debug)]
pub struct Animated {
    pub kind: AnimationKind,
    pub data: Arc<Vec<u8>>,
    pub first: Arc<Pixels>,
    pub count: Option<usize>,
}

impl Animated {
    pub fn share(&self) -> Self {
        Self {
            kind: self.kind,
            data: self.data.clone(),
            first: self.first.clone(),
            count: self.count,
        }
    }
}

pub struct Still {
    pub base: Arc<Pixels>,
    pub base_signal: Signal,
    pub gain: Option<Box<GainMap>>,
    pub detail: Option<Arc<dyn TileSource>>,
    pub full: Option<Arc<Pixels>>,
}

pub enum Content {
    Still(Still),
    Animation(Animated),
}

pub struct Decoded {
    pub content: Content,
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub color: String,
    pub signal: Signal,
    pub peak: f32,
    pub fields: Fields,
}

pub struct Raw {
    pub pixels: Pixels,
    pub signal: Signal,
    pub gain: Option<GainMap>,
    pub format: String,
    pub color: String,
    pub fields: Fields,
}

impl Decoded {
    fn still(raw: Raw, context: &Context) -> Result<Self, DecodeError> {
        let (width, height) = raw.pixels.dimensions();
        context.cancel.check()?;
        let peak = content_peak(&raw.pixels, &raw.signal);
        context.cancel.check()?;
        let content = if context.tiles && Pyramid::needed(width, height, context.max_texture) {
            context.reserve_pixels(width, height, 4)?;
            let full = Arc::new(raw.pixels);
            let pyramid = Pyramid::build(full.clone(), &raw.signal, &context.cancel)?;
            let (base, base_signal) = pyramid.overview();
            Still {
                base,
                base_signal,
                gain: raw.gain.map(Box::new),
                detail: Some(Arc::new(pyramid)),
                full: Some(full),
            }
        } else {
            Still {
                base: Arc::new(raw.pixels),
                base_signal: raw.signal.clone(),
                gain: raw.gain.map(Box::new),
                detail: None,
                full: None,
            }
        };
        Ok(Self {
            content: Content::Still(content),
            width,
            height,
            format: raw.format,
            color: raw.color,
            signal: raw.signal,
            peak,
            fields: raw.fields,
        })
    }

    pub fn gain(&self) -> Option<&GainMap> {
        match &self.content {
            Content::Still(still) => still.gain.as_deref(),
            Content::Animation(_) => None,
        }
    }

    pub fn pixels(&self) -> (&Pixels, &Signal) {
        match &self.content {
            Content::Still(still) => match &still.full {
                Some(full) => (full, &self.signal),
                None => (&still.base, &still.base_signal),
            },
            Content::Animation(animation) => (&animation.first, &self.signal),
        }
    }

    pub fn describe_signal(&self) -> String {
        let signal = self.signal.describe();
        if self.gain().is_some() {
            format!("{signal} with gain map")
        } else {
            signal
        }
    }

    pub fn byte_len(&self) -> usize {
        match &self.content {
            Content::Still(still) => {
                still.base.bytes().len()
                    + still.full.as_ref().map_or(0, |full| full.bytes().len())
                    + still
                        .gain
                        .as_ref()
                        .map_or(0, |gain| gain.pixels.bytes().len())
                    + still.detail.as_ref().map_or(0, |detail| detail.byte_len())
            }
            Content::Animation(animation) => animation.data.len() + animation.first.bytes().len(),
        }
    }
}

pub fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

pub fn extensions() -> impl Iterator<Item = &'static str> {
    EXTENSIONS.iter().flat_map(|group| group.iter().copied())
}

pub fn is_supported(path: &Path) -> bool {
    let extension = extension(path);
    extensions().any(|e| e == extension)
}

pub fn decode(path: &Path, context: &Context) -> Result<Decoded, DecodeError> {
    let extension = extension(path);
    let is = |group: &[&str]| group.contains(&extension.as_str());
    #[cfg(feature = "raw")]
    if is(RAW_EXTENSIONS) {
        return raw::decode(path, context);
    }
    let data = context.read(path)?;
    if is(SVG_EXTENSIONS) {
        svg::decode(&data, path, context)
    } else if is(HEIF_EXTENSIONS) || heif::matches(&data) {
        heif::decode(data, &extension, context)
    } else if is(JXL_EXTENSIONS) || jxl::matches(&data) {
        jxl::decode(data, context)
    } else if is(JP2_EXTENSIONS) || jp2::matches(&data) {
        jp2::decode(&data, context)
    } else if is(PSD_EXTENSIONS) || psd::matches(&data) {
        psd::decode(&data, context)
    } else {
        raster::decode(data, &extension, context)
    }
}

pub fn frame_delay(delay: Duration) -> Duration {
    if delay < MIN_FRAME_DELAY {
        DEFAULT_FRAME_DELAY
    } else {
        delay
    }
}

pub fn open_frames(animation: &Animated) -> Result<Box<dyn FrameReader>, DecodeError> {
    let data = animation.data.clone();
    Ok(match animation.kind {
        AnimationKind::Raster(format) => Box::new(RasterFrames::open(data, format)?),
        AnimationKind::Jxl => Box::new(JxlFrames::open(&data)?),
        AnimationKind::Heif => Box::new(HeifFrames::open(data)?),
    })
}

#[cfg(test)]
mod tests;
