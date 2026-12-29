use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;

use crate::decode::{self, Cancel, Context, DecodeError, Decoded, STACK_SIZE};
use crate::gallery::{Stamp, stamp};

const WORKERS: usize = 3;
const MAX_WORKERS: usize = 12;
const MAX_CACHE: u64 = 2 << 30;
const MIN_CACHE: u64 = 256 << 20;

pub struct Loaded {
    pub decoded: Decoded,
    pub stamp: Option<Stamp>,
}

pub struct Response {
    pub path: PathBuf,
    pub result: Result<Arc<Loaded>, DecodeError>,
    pub stamp: Option<Stamp>,
    urgent: bool,
}

struct Job {
    path: PathBuf,
    urgent: bool,
    cancel: Cancel,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    running: HashMap<PathBuf, Cancel>,
    workers: usize,
    idle: usize,
    closed: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
    max_texture: u32,
    preload_limit: u64,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Cached {
    loaded: Arc<Loaded>,
    bytes: u64,
    used: u64,
}

pub struct Loader {
    shared: Arc<Shared>,
    sender: Sender<Response>,
    responses: Receiver<Response>,
    cache: HashMap<PathBuf, Cached>,
    budget: u64,
    clock: u64,
    current: Option<PathBuf>,
}

impl Loader {
    pub fn new(max_texture: u32, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let budget = (decode::available_memory() / 4).clamp(MIN_CACHE, MAX_CACHE);
        Self::with_budget(max_texture, budget, wake)
    }

    fn with_budget(max_texture: u32, budget: u64, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (sender, responses) = mpsc::channel();
        Self {
            shared: Arc::new(Shared {
                queue: Mutex::default(),
                ready: Condvar::new(),
                max_texture,
                preload_limit: budget / 3,
                wake: Box::new(wake),
            }),
            sender,
            responses,
            cache: HashMap::new(),
            budget,
            clock: 0,
            current: None,
        }
    }

    fn cached(&mut self, path: &Path) -> Option<Arc<Loaded>> {
        let fresh = self.cache.get(path)?.loaded.stamp == stamp(path);
        if !fresh {
            self.cache.remove(path);
            return None;
        }
        self.clock += 1;
        let entry = self.cache.get_mut(path)?;
        entry.used = self.clock;
        Some(entry.loaded.clone())
    }

    pub fn show(&mut self, path: &Path) -> Option<Arc<Loaded>> {
        self.current = Some(path.to_path_buf());
        if let Some(loaded) = self.cached(path) {
            self.shared.lock().jobs.clear();
            return Some(loaded);
        }
        let mut queue = self.shared.lock();
        queue.jobs.clear();
        for (running, cancel) in &queue.running {
            if running != path {
                cancel.cancel();
            }
        }
        if !queue.running.contains_key(path) {
            self.enqueue(&mut queue, path, true);
        }
        None
    }

    pub fn preload(&mut self, paths: &[PathBuf]) {
        let missing: Vec<&PathBuf> = paths
            .iter()
            .filter(|path| self.cached(path).is_none())
            .collect();
        let mut queue = self.shared.lock();
        queue.jobs.retain(|job| job.urgent);
        for (running, cancel) in &queue.running {
            if self.current.as_ref() != Some(running) && !paths.contains(running) {
                cancel.cancel();
            }
        }
        for path in missing {
            if !queue.running.contains_key(path) {
                self.enqueue(&mut queue, path, false);
            }
        }
    }

    pub fn clear(&mut self) {
        self.current = None;
        let mut queue = self.shared.lock();
        queue.jobs.clear();
        queue.running.values().for_each(Cancel::cancel);
    }

    pub fn forget(&mut self, path: &Path) {
        self.cache.remove(path);
    }

    fn enqueue(&self, queue: &mut Queue, path: &Path, urgent: bool) {
        queue.jobs.push(Job {
            path: path.to_path_buf(),
            urgent,
            cancel: Cancel::default(),
        });
        let limit = if urgent { MAX_WORKERS } else { WORKERS };
        if queue.idle < queue.jobs.len() && queue.workers < limit {
            queue.workers += 1;
            let (shared, sender) = (self.shared.clone(), self.sender.clone());
            let spawned = thread::Builder::new()
                .name("decoder".into())
                .stack_size(STACK_SIZE)
                .spawn(move || work(&shared, &sender));
            if spawned.is_err() {
                queue.workers -= 1;
            }
        }
        self.shared.ready.notify_one();
    }

    pub fn try_recv(&mut self) -> Option<Response> {
        loop {
            let response = self.responses.try_recv().ok()?;
            match &response.result {
                Ok(loaded) => self.store(&response.path, loaded),
                Err(error) if !response.urgent || matches!(error, DecodeError::Cancelled) => {
                    if self.current.as_ref() == Some(&response.path) {
                        let mut queue = self.shared.lock();
                        let queued = queue.jobs.iter().any(|job| job.path == response.path);
                        if !queued && !queue.running.contains_key(&response.path) {
                            self.enqueue(&mut queue, &response.path, true);
                        }
                    }
                    continue;
                }
                Err(_) => {}
            }
            return Some(response);
        }
    }

    fn store(&mut self, path: &Path, loaded: &Arc<Loaded>) {
        self.clock += 1;
        self.cache.insert(
            path.to_path_buf(),
            Cached {
                loaded: loaded.clone(),
                bytes: loaded.decoded.byte_len() as u64,
                used: self.clock,
            },
        );
        while self.cache.values().map(|c| c.bytes).sum::<u64>() > self.budget {
            let oldest = self
                .cache
                .iter()
                .filter(|(path, _)| self.current.as_ref() != Some(path))
                .min_by_key(|(_, cached)| cached.used)
                .map(|(path, _)| path.clone());
            let Some(oldest) = oldest else { return };
            self.cache.remove(&oldest);
        }
    }

    #[cfg(test)]
    fn wait(&mut self) -> Response {
        let start = std::time::Instant::now();
        loop {
            if let Some(response) = self.try_recv() {
                return response;
            }
            assert!(start.elapsed().as_secs() < 20, "no response");
            thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        let mut queue = self.shared.lock();
        queue.closed = true;
        queue.jobs.clear();
        queue.running.values().for_each(Cancel::cancel);
        drop(queue);
        self.shared.ready.notify_all();
    }
}

fn next_job(shared: &Shared) -> Option<Job> {
    let mut queue = shared.lock();
    loop {
        if queue.closed || (queue.jobs.is_empty() && queue.workers > WORKERS) {
            queue.workers -= 1;
            return None;
        }
        if !queue.jobs.is_empty() {
            let index = queue.jobs.iter().position(|job| job.urgent).unwrap_or(0);
            let job = queue.jobs.remove(index);
            queue.running.insert(job.path.clone(), job.cancel.clone());
            return Some(job);
        }
        queue.idle += 1;
        queue = shared.ready.wait(queue).unwrap_or_else(|e| e.into_inner());
        queue.idle -= 1;
    }
}

fn work(shared: &Shared, sender: &Sender<Response>) {
    while let Some(job) = next_job(shared) {
        let mut context = Context::new(shared.max_texture);
        context.cancel = job.cancel.clone();
        if !job.urgent {
            context.max_alloc = context.max_alloc.min(shared.preload_limit);
        }
        let stamp = stamp(&job.path);
        let result = catch_unwind(AssertUnwindSafe(|| decode::decode(&job.path, &context)))
            .unwrap_or_else(|_| Err(DecodeError::Other("the decoder failed".into())));
        shared.lock().running.remove(&job.path);
        let result = if job.cancel.is_cancelled() {
            Err(DecodeError::Cancelled)
        } else {
            result.map(|decoded| Arc::new(Loaded { decoded, stamp }))
        };
        let response = Response {
            path: job.path,
            result,
            stamp,
            urgent: job.urgent,
        };
        if sender.send(response).is_err() {
            shared.lock().workers -= 1;
            return;
        }
        (shared.wake)();
    }
}

#[cfg(test)]
mod tests;
