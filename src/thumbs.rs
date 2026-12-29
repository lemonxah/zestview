use std::collections::HashMap;
use std::fs;
use std::io::{BufWriter, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::UNIX_EPOCH;

use md5::{Digest, Md5};

use crate::decode::{self, Context, STACK_SIZE};
use crate::files::{cache_home, percent_encode};
use crate::gallery::{Stamp, stamp};

pub const SIDE: u32 = 256;
const WORKERS: usize = 2;
const MAX_CACHED: usize = 400;
const MAX_ALLOC: u64 = 2 << 30;

pub struct Thumb {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

struct Finished {
    path: PathBuf,
    stamp: Option<Stamp>,
    thumb: Option<Thumb>,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<PathBuf>,
    running: Vec<PathBuf>,
    closed: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
    folder: Option<PathBuf>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Entry<T> {
    value: Option<T>,
    stamp: Option<Stamp>,
    used: u64,
}

pub struct Thumbs<T> {
    shared: Arc<Shared>,
    finished: Receiver<Finished>,
    entries: HashMap<PathBuf, Entry<T>>,
    convert: fn(Thumb) -> T,
    clock: u64,
}

impl<T> Thumbs<T> {
    pub fn new(convert: fn(Thumb) -> T, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let folder = cache_home().map(|cache| cache.join("thumbnails"));
        Self::with_folder(folder, convert, wake)
    }

    pub fn with_folder(
        folder: Option<PathBuf>,
        convert: fn(Thumb) -> T,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            ready: Condvar::new(),
            folder,
            wake: Box::new(wake),
        });
        let (sender, finished) = mpsc::channel();
        for _ in 0..WORKERS {
            let (shared, sender) = (shared.clone(), sender.clone());
            let _ = thread::Builder::new()
                .name("thumbnails".into())
                .stack_size(STACK_SIZE)
                .spawn(move || work(&shared, &sender));
        }
        Self {
            shared,
            finished,
            entries: HashMap::new(),
            convert,
            clock: 0,
        }
    }

    pub fn want(&mut self, paths: &[PathBuf]) {
        self.clock += 1;
        let mut queue = self.shared.lock();
        queue.jobs.clear();
        for path in paths.iter().rev() {
            match self.entries.get_mut(path) {
                Some(entry) => entry.used = self.clock,
                None if !queue.running.contains(path) => queue.jobs.push(path.clone()),
                None => {}
            }
        }
        drop(queue);
        self.shared.ready.notify_all();
    }

    pub fn receive(&mut self) -> bool {
        let mut changed = false;
        while let Ok(finished) = self.finished.try_recv() {
            changed = true;
            if stamp(&finished.path) != finished.stamp {
                continue;
            }
            let entry = Entry {
                value: finished.thumb.map(self.convert),
                stamp: finished.stamp,
                used: self.clock,
            };
            self.entries.insert(finished.path, entry);
        }
        if self.entries.len() > MAX_CACHED {
            let mut ages: Vec<u64> = self.entries.values().map(|e| e.used).collect();
            ages.sort_unstable();
            let oldest = ages[ages.len() - MAX_CACHED / 2];
            self.entries.retain(|_, entry| entry.used >= oldest);
        }
        changed
    }

    pub fn get(&self, path: &Path) -> Option<&T> {
        self.entries.get(path)?.value.as_ref()
    }

    pub fn forget_changed(&mut self) {
        self.entries
            .retain(|path, entry| stamp(path) == entry.stamp);
    }
}

impl<T> Drop for Thumbs<T> {
    fn drop(&mut self) {
        let mut queue = self.shared.lock();
        queue.closed = true;
        drop(queue);
        self.shared.ready.notify_all();
    }
}

fn work(shared: &Shared, sender: &Sender<Finished>) {
    loop {
        let path = {
            let mut queue = shared.lock();
            loop {
                if queue.closed {
                    return;
                }
                if let Some(path) = queue.jobs.pop() {
                    queue.running.push(path.clone());
                    break path;
                }
                queue = shared.ready.wait(queue).unwrap_or_else(|e| e.into_inner());
            }
        };
        let stamp = stamp(&path);
        let folder = shared.folder.as_deref();
        let create = AssertUnwindSafe(|| thumbnail(&path, stamp, folder));
        let thumb = catch_unwind(create).ok().flatten();
        shared.lock().running.retain(|running| *running != path);
        let sent = sender.send(Finished { path, stamp, thumb });
        if sent.is_err() {
            return;
        }
        (shared.wake)();
    }
}

fn thumbnail(path: &Path, stamp: Option<Stamp>, folder: Option<&Path>) -> Option<Thumb> {
    let seconds = stamp?
        .modified?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs()
        .to_string();
    let uri = format!("file://{}", percent_encode(path));
    let inside = folder.is_some_and(|folder| path.starts_with(folder));
    let cached = folder
        .filter(|_| !inside)
        .map(|folder| folder.join("large").join(cache_name(&uri)));
    if let Some(thumb) = cached
        .as_deref()
        .and_then(|file| read(file, &uri, &seconds))
    {
        return Some(thumb);
    }
    let mut context = Context::new(u32::MAX);
    context.tiles = false;
    context.max_alloc = context.max_alloc.min(MAX_ALLOC);
    let decoded = decode::decode(path, &context).ok()?;
    let (pixels, signal) = decoded.pixels();
    let (width, height, rgba) = pixels.scaled_srgb8(signal, decoded.peak, SIDE);
    let thumb = Thumb {
        width,
        height,
        rgba,
    };
    if let Some(file) = cached {
        let _ = write(&file, &thumb, &uri, &seconds);
    }
    Some(thumb)
}

fn cache_name(uri: &str) -> String {
    let digest = Md5::digest(uri.as_bytes());
    let mut name: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    name.push_str(".png");
    name
}

fn read(file: &Path, uri: &str, seconds: &str) -> Option<Thumb> {
    let data = fs::read(file).ok()?;
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let has = |key: &str, value: &str| {
        info.uncompressed_latin1_text
            .iter()
            .any(|chunk| chunk.keyword == key && chunk.text == value)
    };
    if !has("Thumb::URI", uri) || !has("Thumb::MTime", seconds) {
        return None;
    }
    if info.width.max(info.height) > SIDE {
        return None;
    }
    let mut data = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut data).ok()?;
    data.truncate(frame.buffer_size());
    let rgba = match frame.color_type {
        png::ColorType::Rgba => data,
        png::ColorType::Rgb => data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|px| [px[0], px[1], px[2], 255])
            .collect(),
        _ => return None,
    };
    Some(Thumb {
        width: frame.width,
        height: frame.height,
        rgba,
    })
}

fn write(file: &Path, thumb: &Thumb, uri: &str, seconds: &str) -> Option<()> {
    let folder = file.parent()?;
    create_private_folder(folder)?;
    let mut output = tempfile_in(folder)?;
    let result = (|| {
        let mut encoder =
            png::Encoder::new(BufWriter::new(&mut output.1), thumb.width, thumb.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        for (key, value) in [
            ("Thumb::URI", uri),
            ("Thumb::MTime", seconds),
            ("Software", "zestview"),
        ] {
            encoder.add_text_chunk(key.into(), value.into()).ok()?;
        }
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&thumb.rgba).ok()?;
        writer.finish().ok()?;
        output.1.flush().ok()?;
        fs::rename(&output.0, file).ok()
    })();
    if result.is_none() {
        let _ = fs::remove_file(&output.0);
    }
    result
}

fn create_private_folder(folder: &Path) -> Option<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder).ok()
}

fn tempfile_in(folder: &Path) -> Option<(PathBuf, fs::File)> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let number = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = folder.join(format!("zestview-{}-{number}.tmp", std::process::id()));
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&path).ok()?;
    Some((path, file))
}

#[cfg(test)]
mod tests;
