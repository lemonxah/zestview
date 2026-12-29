use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use crate::decode::{Animated, DecodeError, Frame, FrameReader, open_frames};
use crate::pixels::Pixels;

const FRAME_BUDGET: usize = 384 << 20;

#[derive(Default)]
struct State {
    frames: BTreeMap<usize, Frame>,
    bytes: usize,
    wanted: usize,
    count: Option<usize>,
    waiting: bool,
    closed: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    budget: usize,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl State {
    fn distance(&self, index: usize) -> usize {
        let span = self.count.unwrap_or(usize::MAX / 8);
        if index >= self.wanted {
            index - self.wanted
        } else {
            let behind = (self.wanted - index).saturating_mul(4);
            behind.min(index + span.saturating_sub(self.wanted))
        }
    }

    fn missing(&self) -> Option<usize> {
        let mut index = self.wanted;
        for _ in 0..=self.frames.len() {
            if !self.frames.contains_key(&index) {
                return Some(index);
            }
            index += 1;
            if Some(index) == self.count {
                index = 0;
            }
        }
        None
    }

    fn has_room_for(&self, index: usize, budget: usize) -> bool {
        let average = self.bytes / self.frames.len().max(1);
        let farthest = self.frames.keys().map(|i| self.distance(*i)).max();
        self.frames.len() < 2
            || self.bytes + average <= budget
            || farthest.is_some_and(|farthest| self.distance(index) < farthest)
    }

    fn store(&mut self, index: usize, frame: Frame, budget: usize) {
        self.bytes += frame.pixels.bytes().len();
        if let Some(old) = self.frames.insert(index, frame) {
            self.bytes -= old.pixels.bytes().len();
        }
        while self.bytes > budget && self.frames.len() > 2 {
            let farthest = self
                .frames
                .keys()
                .copied()
                .max_by_key(|index| self.distance(*index));
            if let Some(frame) = farthest.and_then(|index| self.frames.remove(&index)) {
                self.bytes -= frame.pixels.bytes().len();
            }
        }
    }
}

pub struct Player {
    shared: Arc<Shared>,
}

impl Player {
    pub fn new(animation: &Animated, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let reader = {
            let animation = animation.share();
            move || open_frames(&animation)
        };
        Self::start(reader, animation.count, FRAME_BUDGET, wake)
    }

    fn start(
        open: impl FnOnce() -> Result<Box<dyn FrameReader>, DecodeError> + Send + 'static,
        count: Option<usize>,
        budget: usize,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                count,
                ..State::default()
            }),
            changed: Condvar::new(),
            budget,
            wake: Box::new(wake),
        });
        let worker = shared.clone();
        let spawned = thread::Builder::new()
            .name("animation".into())
            .spawn(move || {
                let opened = catch_unwind(AssertUnwindSafe(open));
                let Ok(Ok(reader)) = opened else {
                    return stop(&worker);
                };
                play(&worker, reader);
            });
        if spawned.is_err() {
            shared.lock().count = Some(0);
        }
        Self { shared }
    }

    pub fn count(&self) -> Option<usize> {
        self.shared.lock().count
    }

    pub fn frame(&self, index: usize) -> Option<(Arc<Pixels>, Duration)> {
        let mut state = self.shared.lock();
        let found = state
            .frames
            .get(&index)
            .map(|frame| (frame.pixels.clone(), frame.delay));
        state.waiting = found.is_none();
        state.wanted = index;
        drop(state);
        self.shared.changed.notify_one();
        found
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.changed.notify_one();
    }
}

fn stop(shared: &Shared) {
    shared.lock().count = Some(0);
    (shared.wake)();
}

fn play(shared: &Shared, mut reader: Box<dyn FrameReader>) {
    let mut position = 0;
    loop {
        let target = {
            let mut state = shared.lock();
            loop {
                if state.closed {
                    return;
                }
                let missing = state.missing();
                if let Some(index) = missing.filter(|i| state.has_room_for(*i, shared.budget)) {
                    break index;
                }
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        };
        if target < position {
            let rewound = catch_unwind(AssertUnwindSafe(|| reader.rewind()));
            if !matches!(rewound, Ok(Ok(()))) {
                return stop(shared);
            }
            position = 0;
        }
        let frame = catch_unwind(AssertUnwindSafe(|| reader.next_frame()))
            .ok()
            .flatten();
        let mut state = shared.lock();
        match frame {
            Some(Ok(frame)) => {
                state.store(position, frame, shared.budget);
                position += 1;
            }
            _ => {
                state.count = Some(position);
                state.waiting = true;
                if position == 0 {
                    drop(state);
                    (shared.wake)();
                    return;
                }
                if state.wanted >= position {
                    state.wanted = 0;
                }
            }
        }
        let found = state.frames.contains_key(&state.wanted);
        let notify = state.waiting && (found || state.count == Some(position));
        if notify {
            state.waiting = false;
        }
        drop(state);
        if notify {
            (shared.wake)();
        }
    }
}

#[cfg(test)]
mod tests;
