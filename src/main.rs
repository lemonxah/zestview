mod app;
mod clipboard;
mod color;
mod container;
mod decode;
mod files;
mod gainmap;
mod gallery;
mod gpu;
mod loader;
mod metadata;
mod pixels;
mod player;
mod pyramid;
mod render;
mod settings;
mod thumbs;
mod tiles;
mod ui;
mod view;
mod watch;

use std::path::PathBuf;
use std::process::ExitCode;

use thiserror::Error;
use winit::error::EventLoopError;
use winit::event_loop::EventLoop;

use crate::app::{App, AppError, Failure};

#[derive(Error, Debug)]
enum MainError {
    #[error("the event loop failed: {0}")]
    EventLoop(#[from] EventLoopError),
    #[error("{0}")]
    App(#[from] AppError),
}

fn run() -> Result<(), MainError> {
    let paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let event_loop = EventLoop::new()?;
    let failure = Failure::default();
    let app = App::new(&paths, event_loop.create_proxy(), failure.clone());
    event_loop.run_app(app)?;
    match failure.take() {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("zestview: {error}");
            ExitCode::FAILURE
        }
    }
}
