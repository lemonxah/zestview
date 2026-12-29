use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use super::*;

struct Numbers {
    next: u8,
    count: u8,
    rewinds: Arc<AtomicUsize>,
}

impl FrameReader for Numbers {
    fn next_frame(&mut self) -> Option<Result<Frame, DecodeError>> {
        if self.next == self.count {
            return None;
        }
        self.next += 1;
        Some(Ok(Frame {
            pixels: Arc::new(Pixels::from_u8(10, 10, vec![self.next - 1; 400])),
            delay: Duration::from_millis(10),
        }))
    }

    fn rewind(&mut self) -> Result<(), DecodeError> {
        self.next = 0;
        self.rewinds.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

fn player(count: u8, known: bool, budget: usize) -> (Player, Arc<AtomicUsize>) {
    let rewinds = Arc::new(AtomicUsize::new(0));
    let reader = Numbers {
        next: 0,
        count,
        rewinds: rewinds.clone(),
    };
    let known = known.then_some(usize::from(count));
    let open = move || Ok(Box::new(reader) as Box<dyn FrameReader>);
    (Player::start(open, known, budget, || {}), rewinds)
}

fn wait<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(start.elapsed().as_secs() < 10, "timed out");
        thread::sleep(Duration::from_micros(200));
    }
}

fn value(player: &Player, index: usize) -> u8 {
    wait(|| player.frame(index)).0.bytes()[0]
}

#[test]
fn small_animations_are_decoded_once() {
    let (player, rewinds) = player(5, true, 1 << 20);
    for _ in 0..3 {
        for index in 0..5 {
            assert_eq!(usize::from(value(&player, index)), index);
        }
    }
    assert_eq!(rewinds.load(Ordering::Relaxed), 0);
}

#[test]
fn long_animations_stay_within_the_budget() {
    let (player, _) = player(200, true, 4000);
    for index in (0..200).chain(0..200) {
        assert_eq!(usize::from(value(&player, index)), index);
        let state = player.shared.lock();
        assert!(state.bytes <= 4000, "{}", state.bytes);
        assert_eq!(state.bytes, state.frames.len() * 400);
    }
}

#[test]
fn frames_can_be_stepped_backwards() {
    let (player, _) = player(60, true, 4000);
    for index in [0, 59, 58, 57, 30, 29, 28, 0, 59] {
        assert_eq!(usize::from(value(&player, index)), index);
    }
}

#[test]
fn an_unknown_count_is_found_at_the_end() {
    let (player, _) = player(30, false, 4000);
    for index in 0..30 {
        assert_eq!(usize::from(value(&player, index)), index);
    }
    assert!(player.frame(30).is_none());
    assert_eq!(wait(|| player.count()), 30);
    assert_eq!(value(&player, 0), 0);
}

#[test]
fn a_reader_that_fails_ends_the_animation() {
    let open = || Err(DecodeError::Other("broken".into()));
    let player = Player::start(open, None, 1000, || {});
    assert_eq!(wait(|| player.count()), 0);
}

struct Broken(usize);

impl FrameReader for Broken {
    fn next_frame(&mut self) -> Option<Result<Frame, DecodeError>> {
        assert!(self.0 < 3, "broken frame");
        self.0 += 1;
        Some(Ok(Frame {
            pixels: Arc::new(Pixels::from_u8(1, 1, vec![self.0 as u8; 4])),
            delay: Duration::from_millis(10),
        }))
    }

    fn rewind(&mut self) -> Result<(), DecodeError> {
        self.0 = 0;
        Ok(())
    }
}

#[test]
fn a_decoder_that_panics_ends_the_animation_there() {
    let open = || Ok(Box::new(Broken(0)) as Box<dyn FrameReader>);
    let player = Player::start(open, Some(9), 1 << 20, || {});
    for index in 0..3 {
        assert_eq!(usize::from(value(&player, index)), index + 1);
    }
    wait(|| {
        player.frame(3);
        (player.count() == Some(3)).then_some(())
    });
    assert_eq!(value(&player, 0), 1);
}
