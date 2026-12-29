use std::ops::RangeInclusive;
use std::sync::Arc;

use crate::color::Signal;
use crate::decode::{Cancel, DecodeError};
use crate::pixels::Pixels;
use crate::tiles::{BORDER, TILE, Tile, TileKey, TileSource, tile_rect};

const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: u64 = 48_000_000;
const OVERVIEW_SIDE: u32 = 4096;

pub struct Pyramid {
    levels: Vec<Arc<Pixels>>,
    signal: Signal,
}

impl Pyramid {
    pub fn needed(width: u32, height: u32, max_texture: u32) -> bool {
        width.max(height) > MAX_SIDE.min(max_texture)
            || u64::from(width) * u64::from(height) > MAX_PIXELS
    }

    pub fn build(full: Arc<Pixels>, signal: &Signal, cancel: &Cancel) -> Result<Self, DecodeError> {
        let mut levels = vec![full];
        loop {
            cancel.check()?;
            let last = &levels[levels.len() - 1];
            let (width, height) = last.dimensions();
            if width.max(height) <= OVERVIEW_SIDE {
                break;
            }
            let half = if levels.len() == 1 {
                last.halved(signal)
            } else {
                last.halved(&Signal::WORKING)
            };
            levels.push(Arc::new(half));
        }
        Ok(Self {
            levels,
            signal: signal.clone(),
        })
    }

    fn signal(&self, level: usize) -> Signal {
        if level == 0 {
            self.signal.clone()
        } else {
            Signal::WORKING
        }
    }

    pub fn overview(&self) -> (Arc<Pixels>, Signal) {
        let last = self.levels.len() - 1;
        (self.levels[last].clone(), self.signal(last))
    }
}

impl TileSource for Pyramid {
    fn size(&self) -> (f64, f64) {
        let (width, height) = self.levels[0].dimensions();
        (f64::from(width), f64::from(height))
    }

    fn levels(&self) -> RangeInclusive<i32> {
        0..=self.levels.len() as i32 - 1
    }

    fn render(&self, key: TileKey) -> Option<Tile> {
        let level = usize::try_from(key.level).ok()?;
        let pixels = self.levels.get(level)?;
        let (width, height) = tile_rect(self.size(), key).size;
        let origin = |index: u32| i64::from(index) * i64::from(TILE) - i64::from(BORDER);
        Some(Tile {
            pixels: pixels.crop(
                origin(key.x),
                origin(key.y),
                width + 2 * BORDER,
                height + 2 * BORDER,
            ),
            signal: self.signal(level),
        })
    }

    fn byte_len(&self) -> usize {
        self.levels[1..].iter().map(|p| p.bytes().len()).sum()
    }
}
