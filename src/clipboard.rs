use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use arboard::{Clipboard, ImageData};

use crate::loader::Loaded;
use crate::pixels::Pixels;
use crate::view::Turn;

pub enum Job {
    Image {
        loaded: Arc<Loaded>,
        frame: Option<Arc<Pixels>>,
        turn: Turn,
    },
    Path(PathBuf),
    Text(String),
    Read,
}

pub enum Done {
    Copied(&'static str),
    Failed(String),
    Text(String),
}

pub struct ClipboardWorker {
    jobs: Sender<Job>,
    done: Receiver<Done>,
}

impl ClipboardWorker {
    pub fn new(wake: impl Fn() + Send + 'static) -> Self {
        let (jobs, queue) = mpsc::channel::<Job>();
        let (sender, done) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || {
                let mut clipboard = None;
                while let Ok(job) = queue.recv() {
                    let result = run(&mut clipboard, job)
                        .unwrap_or_else(|error| Some(Done::Failed(error.to_string())));
                    if let Some(result) = result {
                        if sender.send(result).is_err() {
                            return;
                        }
                        wake();
                    }
                }
            });
        Self { jobs, done }
    }

    pub fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    pub fn try_recv(&self) -> Option<Done> {
        self.done.try_recv().ok()
    }
}

fn run(clipboard: &mut Option<Clipboard>, job: Job) -> Result<Option<Done>, arboard::Error> {
    let clipboard = match clipboard {
        Some(clipboard) => clipboard,
        None => clipboard.insert(Clipboard::new()?),
    };
    Ok(match job {
        Job::Image {
            loaded,
            frame,
            turn,
        } => {
            clipboard.set_image(image(&loaded, frame.as_deref(), turn))?;
            Some(Done::Copied("Copied the image"))
        }
        Job::Path(path) => {
            clipboard.set_text(path.to_string_lossy())?;
            Some(Done::Copied("Copied the path"))
        }
        Job::Text(text) => {
            clipboard.set_text(text)?;
            None
        }
        Job::Read => clipboard.get_text().ok().map(Done::Text),
    })
}

fn image(loaded: &Loaded, frame: Option<&Pixels>, turn: Turn) -> ImageData<'static> {
    let decoded = &loaded.decoded;
    let (still, signal) = decoded.pixels();
    let pixels = frame.unwrap_or(still);
    let (width, height) = pixels.dimensions();
    let pixels = Pixels::from_u8(width, height, pixels.to_srgb8(signal, decoded.peak))
        .oriented(turn.orientation());
    let (width, height) = pixels.dimensions();
    ImageData {
        width: width as usize,
        height: height as usize,
        bytes: pixels.into_u8().into(),
    }
}
