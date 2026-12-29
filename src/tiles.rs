use std::collections::{HashSet, VecDeque};
use std::ops::RangeInclusive;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use crate::color::Signal;
use crate::decode::STACK_SIZE;
use crate::pixels::Pixels;

pub const TILE: u32 = 1024;
pub const BORDER: u32 = 1;
const WORKERS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub level: i32,
    pub x: u32,
    pub y: u32,
}

pub struct Tile {
    pub pixels: Pixels,
    pub signal: Signal,
}

pub trait TileSource: Send + Sync {
    fn size(&self) -> (f64, f64);
    fn levels(&self) -> RangeInclusive<i32>;
    fn render(&self, key: TileKey) -> Option<Tile>;
    fn byte_len(&self) -> usize;
}

pub fn level_scale(level: i32) -> f64 {
    f64::from(-level).exp2()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileRect {
    pub rect: [f32; 4],
    pub uv: [f32; 4],
    pub size: (u32, u32),
}

pub fn tile_rect(size: (f64, f64), key: TileKey) -> TileRect {
    let scale = level_scale(key.level);
    let axis = |index: u32, extent: f64| {
        let extent = extent * scale;
        let start = f64::from(index) * f64::from(TILE);
        let covered = (extent - start).clamp(0.0, f64::from(TILE));
        let texels = (covered.ceil() as u32).max(1);
        let total = f64::from(texels + 2 * BORDER);
        let border = f64::from(BORDER);
        (
            (start / extent) as f32,
            ((start + covered) / extent) as f32,
            (border / total) as f32,
            ((border + covered) / total) as f32,
            texels,
        )
    };
    let (x0, x1, u0, u1, width) = axis(key.x, size.0);
    let (y0, y1, v0, v1, height) = axis(key.y, size.1);
    TileRect {
        rect: [x0, y0, x1, y1],
        uv: [u0, v0, u1, v1],
        size: (width, height),
    }
}

pub fn visible_tiles(
    source: &dyn TileSource,
    base_density: f64,
    zoom: f64,
    visible: [f32; 4],
) -> Vec<TileKey> {
    if zoom <= base_density {
        return Vec::new();
    }
    let levels = source.levels();
    let level = (-zoom.log2()).floor().clamp(-1000.0, 1000.0) as i32;
    let level = level.clamp(*levels.start(), *levels.end());
    let scale = level_scale(level);
    if scale <= base_density {
        return Vec::new();
    }
    let size = source.size();
    let axis = |from: f32, to: f32, extent: f64| {
        let extent = extent * scale;
        let tile = f64::from(TILE);
        let last = ((extent / tile).ceil() - 1.0).max(0.0);
        let start = (f64::from(from) * extent / tile).floor().clamp(0.0, last);
        let end = (f64::from(to) * extent / tile).floor().clamp(0.0, last);
        (start as u32, end as u32)
    };
    let (left, right) = axis(visible[0], visible[2], size.0);
    let (top, bottom) = axis(visible[1], visible[3], size.1);
    let mut keys: Vec<TileKey> = (top..=bottom)
        .flat_map(|y| (left..=right).map(move |x| TileKey { level, x, y }))
        .collect();
    let center = (left + right, top + bottom);
    keys.sort_by_key(|key| {
        let dx = i64::from(key.x) * 2 - i64::from(center.0);
        let dy = i64::from(key.y) * 2 - i64::from(center.1);
        dx * dx + dy * dy
    });
    keys
}

struct Job {
    image: u64,
    key: TileKey,
    source: Arc<dyn TileSource>,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    running: HashSet<(u64, TileKey)>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
}

pub struct Finished {
    pub image: u64,
    pub key: TileKey,
    pub tile: Option<Tile>,
}

pub struct TileLoader {
    shared: Arc<Shared>,
    results: Receiver<Finished>,
}

impl TileLoader {
    pub fn new(wake: impl Fn() + Clone + Send + 'static) -> Self {
        let shared = Arc::new(Shared::default());
        let (sender, results) = mpsc::channel();
        for _ in 0..WORKERS {
            let (shared, sender, wake) = (shared.clone(), sender.clone(), wake.clone());
            let _ = thread::Builder::new()
                .name("tiles".into())
                .stack_size(STACK_SIZE)
                .spawn(move || work(&shared, &sender, &wake));
        }
        Self { shared, results }
    }

    pub fn request(&self, image: u64, source: &Arc<dyn TileSource>, missing: &[TileKey]) {
        let mut queue = self.shared.queue.lock().unwrap();
        let running = std::mem::take(&mut queue.running);
        queue.jobs = missing
            .iter()
            .filter(|key| !running.contains(&(image, **key)))
            .map(|key| Job {
                image,
                key: *key,
                source: source.clone(),
            })
            .collect();
        queue.running = running;
        drop(queue);
        self.shared.ready.notify_all();
    }

    pub fn clear(&self) {
        self.shared.queue.lock().unwrap().jobs.clear();
    }

    pub fn try_recv(&self) -> Option<Finished> {
        self.results.try_recv().ok()
    }

    #[cfg(test)]
    pub fn recv(&self) -> Finished {
        self.results
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap()
    }
}

impl Drop for TileLoader {
    fn drop(&mut self) {
        self.shared.queue.lock().unwrap().closed = true;
        self.shared.ready.notify_all();
    }
}

fn work(shared: &Shared, sender: &Sender<Finished>, wake: &impl Fn()) {
    loop {
        let job = {
            let mut queue = shared.queue.lock().unwrap();
            loop {
                if queue.closed {
                    return;
                }
                if let Some(job) = queue.jobs.pop_front() {
                    queue.running.insert((job.image, job.key));
                    break job;
                }
                queue = shared.ready.wait(queue).unwrap();
            }
        };
        let render = std::panic::AssertUnwindSafe(|| job.source.render(job.key));
        let tile = std::panic::catch_unwind(render).ok().flatten();
        let finished = Finished {
            image: job.image,
            key: job.key,
            tile,
        };
        let sent = sender.send(finished).is_ok();
        shared
            .queue
            .lock()
            .unwrap()
            .running
            .remove(&(job.image, job.key));
        if !sent {
            return;
        }
        wake();
    }
}

#[cfg(test)]
mod tests;
