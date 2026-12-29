use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use iced_wgpu::core::image::Handle;
use iced_wgpu::core::keyboard as keys;
use iced_wgpu::core::mouse::{Interaction, ScrollDelta};
use thiserror::Error;
use winit::application::ApplicationHandler;
use winit::cursor::{Cursor, CursorIcon};
use winit::data_transfer::TypeHint;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, DndAction, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::monitor::Fullscreen;
use winit::window::{Window, WindowAttributes, WindowId};

use crate::clipboard::{ClipboardWorker, Done, Job};
use crate::decode::{Content, DecodeError};
use crate::files::{self, Trashed};
use crate::gallery::{self, Change, Gallery, Stamp, file_name, stamp};
use crate::gpu::{Gpu, GpuError};
use crate::loader::{Loaded, Loader};
use crate::metadata::Fields;
use crate::pixels::Pixels;
use crate::player::Player;
use crate::settings::{OutputMode, Settings};
use crate::thumbs::Thumbs;
use crate::ui::{self, Info, Message, Notice, Panels, Playback, Rename, ThumbCell, Ui};
use crate::view::{Area, Turn, View};
use crate::watch::FolderWatch;

const ZOOM_STEP: f32 = 1.15;
const PIXELS_PER_STEP: f32 = 50.0;
const WHITE_STEP: f32 = 1.1;
const TOAST_TIME: Duration = Duration::from_secs(4);
const RESCAN_DELAY: Duration = Duration::from_millis(150);
const MISSING_FOLDER_DELAY: Duration = Duration::from_secs(2);
const SAVE_DELAY: Duration = Duration::from_secs(1);
const UNDO_LIMIT: usize = 100;

#[derive(Error, Debug)]
pub enum AppError {
    #[error("the window could not be created: {0}")]
    Window(String),
    #[error("{0}")]
    Gpu(#[from] GpuError),
}

pub type Failure = Rc<RefCell<Option<AppError>>>;

enum Status {
    Ready,
    Loading,
    Failed { name: String, error: String },
}

struct Playing {
    player: Player,
    pixels: Arc<Pixels>,
    index: usize,
    due: Option<Instant>,
    want: Option<usize>,
    paused: bool,
}

struct Shown {
    path: PathBuf,
    loaded: Arc<Loaded>,
    playing: Option<Playing>,
    details: Fields,
}

struct Renaming {
    path: PathBuf,
    name: String,
    error: Option<String>,
}

struct Slideshow {
    next: Option<Instant>,
}

pub struct App {
    settings: Settings,
    saved: Settings,
    settings_path: Option<PathBuf>,
    save_at: Option<Instant>,
    gallery: Gallery,
    watch: FolderWatch,
    rescan_at: Option<Instant>,
    current_stamp: Option<Stamp>,
    gpu: Option<Gpu>,
    loader: Option<Loader>,
    thumbs: Thumbs<Handle>,
    strip_start: usize,
    strip_scroll: f32,
    shown: Option<Shown>,
    status: Status,
    view: View,
    turns: HashMap<PathBuf, Turn>,
    forward: bool,
    cursor: PhysicalPosition<f64>,
    dragging: Option<PhysicalPosition<f64>>,
    modifiers: ModifiersState,
    icon: CursorIcon,
    fullscreen: bool,
    fullscreen_bars: bool,
    proxy: EventLoopProxy,
    dialog_open: bool,
    picked_tx: Sender<Option<Vec<PathBuf>>>,
    picked_rx: Receiver<Option<Vec<PathBuf>>>,
    clipboard: ClipboardWorker,
    toast: Option<(String, Instant)>,
    renaming: Option<Renaming>,
    undo: Vec<Trashed>,
    slideshow: Option<Slideshow>,
    failure: Failure,
}

impl App {
    pub fn new(paths: &[PathBuf], proxy: EventLoopProxy, failure: Failure) -> Self {
        let settings_path = Settings::path();
        let loaded = settings_path
            .as_deref()
            .map_or_else(|| Ok(Settings::default()), Settings::load);
        let (settings, settings_error) = match loaded {
            Ok(settings) => (settings, None),
            Err(error) => (Settings::default(), Some(error)),
        };
        let (picked_tx, picked_rx) = mpsc::channel();
        let wake = {
            let proxy = proxy.clone();
            move || proxy.wake_up()
        };
        let mut app = Self {
            saved: settings.clone(),
            settings_path: settings_path.filter(|_| settings_error.is_none()),
            save_at: None,
            gallery: Gallery::default(),
            watch: FolderWatch::new(wake.clone()),
            rescan_at: None,
            current_stamp: None,
            gpu: None,
            loader: None,
            thumbs: Thumbs::new(ui::thumb_handle, wake.clone()),
            strip_start: 0,
            strip_scroll: 0.0,
            shown: None,
            status: Status::Ready,
            view: View::default(),
            turns: HashMap::new(),
            forward: true,
            cursor: PhysicalPosition::new(0.0, 0.0),
            dragging: None,
            modifiers: ModifiersState::empty(),
            icon: CursorIcon::Default,
            fullscreen: false,
            fullscreen_bars: false,
            proxy,
            dialog_open: false,
            picked_tx,
            picked_rx,
            clipboard: ClipboardWorker::new(wake),
            toast: None,
            renaming: None,
            undo: Vec::new(),
            slideshow: None,
            failure,
            settings,
        };
        if let Some(error) = settings_error {
            app.notify(format!("The settings file was not loaded: {error}"));
        }
        if !paths.is_empty() {
            app.open_paths(paths);
        }
        app
    }

    fn notify(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now() + TOAST_TIME));
    }

    fn open_paths(&mut self, paths: &[PathBuf]) {
        match Gallery::open_all(paths, self.settings.order()) {
            Ok(gallery) => {
                self.gallery = gallery;
                self.renaming = None;
                let missing: Vec<&PathBuf> = paths.iter().filter(|p| !p.exists()).collect();
                match missing[..] {
                    [] => {}
                    [path] => self.notify(format!("Could not find {}", file_name(path))),
                    _ => self.notify(format!("Could not find {} files", missing.len())),
                }
                self.gallery_changed();
                self.request_current();
            }
            Err(error) => {
                let name = paths
                    .first()
                    .map(|path| file_name(path))
                    .unwrap_or_default();
                if self.gallery.is_empty() {
                    self.status = Status::Failed {
                        name,
                        error: error.to_string(),
                    };
                } else {
                    self.notify(format!("Could not open {name}: {error}"));
                }
            }
        }
        self.update_info();
    }

    fn gallery_changed(&mut self) {
        self.watch.watch(self.gallery.folders());
        self.follow_thumbnails();
    }

    fn wake(&self) -> impl Fn() + Clone + Send + Sync + 'static {
        let proxy = self.proxy.clone();
        move || proxy.wake_up()
    }

    fn request_current(&mut self) {
        self.follow_thumbnails();
        let (Some(gpu), Some(loader)) = (self.gpu.as_mut(), self.loader.as_mut()) else {
            return;
        };
        let Some(path) = self.gallery.current().map(Path::to_path_buf) else {
            loader.clear();
            gpu.renderer.clear_image();
            gpu.window.set_title("zestview");
            self.shown = None;
            self.slideshow = None;
            self.status = Status::Ready;
            self.update_info();
            return;
        };
        gpu.window
            .set_title(&format!("{} — zestview", file_name(&path)));
        match loader.show(&path) {
            Some(loaded) => self.display(path, loaded.stamp, Ok(loaded)),
            None => {
                self.status = Status::Loading;
                if let Some(slideshow) = self.slideshow.as_mut() {
                    slideshow.next = None;
                }
                self.update_info();
            }
        }
    }

    fn display(
        &mut self,
        path: PathBuf,
        loaded_stamp: Option<Stamp>,
        result: Result<Arc<Loaded>, DecodeError>,
    ) {
        let wake = self.wake();
        let Some(gpu) = self.gpu.as_mut() else {
            return;
        };
        let reloaded = self.shown.as_ref().is_some_and(|shown| shown.path == path);
        self.dragging = None;
        self.current_stamp = loaded_stamp;
        if stamp(&path) != loaded_stamp {
            self.rescan_at = Some(Instant::now() + RESCAN_DELAY);
        }
        let result = result.map_err(|e| e.to_string()).and_then(|loaded| {
            gpu.renderer
                .show(&loaded.decoded)
                .map_err(|e| e.to_string())?;
            Ok(loaded)
        });
        match result {
            Ok(loaded) => {
                if !reloaded {
                    if !self.settings.keep_zoom {
                        self.view.set_fit();
                    }
                    self.view.turn = self.turns.get(&path).copied().unwrap_or_default();
                }
                let playing = match &loaded.decoded.content {
                    Content::Animation(animation) => Some(Playing {
                        player: Player::new(animation, wake),
                        pixels: animation.first.clone(),
                        index: 0,
                        due: None,
                        want: Some(0),
                        paused: false,
                    }),
                    Content::Still(_) => None,
                };
                self.shown = Some(Shown {
                    details: details(&path, &loaded),
                    path,
                    loaded,
                    playing,
                });
                self.status = Status::Ready;
                self.keep_visible();
            }
            Err(error) => {
                gpu.renderer.clear_image();
                self.shown = None;
                self.status = Status::Failed {
                    name: file_name(&path),
                    error,
                };
            }
        }
        let deltas = if self.forward {
            [1, 2, -1]
        } else {
            [-1, -2, 1]
        };
        let neighbours = self.gallery.neighbours(&deltas);
        if let Some(loader) = self.loader.as_mut() {
            loader.preload(&neighbours);
        }
        self.continue_slideshow();
        self.update_info();
    }

    fn continue_slideshow(&mut self) {
        let pause = Duration::from_secs_f32(self.settings.slideshow_seconds);
        if let Some(slideshow) = self.slideshow.as_mut() {
            slideshow.next = Some(Instant::now() + pause);
        }
    }

    fn file_on_screen(&mut self) -> Option<PathBuf> {
        let path = self.gallery.current()?.to_path_buf();
        let shown = self.shown.as_ref().map(|shown| &shown.path);
        if matches!(self.status, Status::Loading) && shown != Some(&path) {
            self.notify(format!("{} is still loading", file_name(&path)));
            return None;
        }
        Some(path)
    }

    fn go(&mut self, change: impl FnOnce(&mut Gallery) -> bool, forward: bool) -> bool {
        self.forward = forward;
        let moved = change(&mut self.gallery);
        if moved {
            self.request_current();
        }
        moved
    }

    fn rescan(&mut self) {
        self.watch.renew();
        if self.watch.has_missing_folder() {
            self.rescan_at = Some(Instant::now() + MISSING_FOLDER_DELAY);
        }
        let change = self.gallery.refresh();
        if change != Change::None {
            self.gallery_changed();
        }
        self.thumbs.forget_changed();
        let modified = self
            .gallery
            .current()
            .is_some_and(|path| stamp(path) != self.current_stamp);
        if change == Change::Current || (modified && !matches!(self.status, Status::Loading)) {
            self.request_current();
        } else {
            self.want_thumbnails();
            self.update_info();
        }
    }

    fn strip_visible(&self) -> bool {
        self.panels().thumbnails
    }

    fn strip_range(&self) -> std::ops::Range<usize> {
        let capacity = self
            .gpu
            .as_ref()
            .map_or(1, |gpu| gpu.renderer.ui.thumbnail_capacity());
        let start = self
            .strip_start
            .min(self.gallery.len().saturating_sub(capacity));
        start..(start + capacity).min(self.gallery.len())
    }

    fn follow_thumbnails(&mut self) {
        let range = self.strip_range();
        let index = self.gallery.index();
        self.strip_start = if index < range.start {
            index
        } else if index >= range.end {
            range.start + index + 1 - range.end
        } else {
            range.start
        };
        self.want_thumbnails();
    }

    fn want_thumbnails(&mut self) {
        if !self.strip_visible() {
            self.thumbs.want(&[]);
            return;
        }
        let range = self.strip_range();
        let end = (range.end + range.len()).min(self.gallery.len());
        self.thumbs.want(&self.gallery.files()[range.start..end]);
    }

    fn scroll_thumbnails(&mut self, delta: ScrollDelta) {
        self.strip_scroll -= match delta {
            ScrollDelta::Lines { x, y } => x + y,
            ScrollDelta::Pixels { x, y } => (x + y) / PIXELS_PER_STEP,
        };
        let steps = self.strip_scroll.trunc();
        self.strip_scroll -= steps;
        let start = self.strip_range().start as f32 + steps;
        self.strip_start = start.max(0.0) as usize;
        self.strip_start = self.strip_range().start;
        self.want_thumbnails();
    }

    fn step_frame(&mut self, forward: bool) {
        let Some(playing) = self.playing() else {
            return;
        };
        playing.paused = true;
        let from = playing.want.unwrap_or(playing.index);
        playing.want = if forward {
            Some(from + 1)
        } else if from > 0 {
            Some(from - 1)
        } else {
            playing.player.count().map(|count| count.saturating_sub(1))
        };
    }

    fn playing(&mut self) -> Option<&mut Playing> {
        self.shown.as_mut()?.playing.as_mut()
    }

    fn toggle_pause(&mut self) {
        if let Some(playing) = self.playing() {
            playing.paused = !playing.paused;
            playing.due = Some(Instant::now());
        }
    }

    fn advance_animation(&mut self, now: Instant) {
        let Some(playing) = self.playing() else {
            return;
        };
        if playing.want.is_none() && !playing.paused && playing.due.is_some_and(|due| now >= due) {
            playing.want = Some(playing.index + 1);
        }
        let Some(mut target) = playing.want else {
            return;
        };
        if let Some(count) = playing.player.count() {
            if count == 0 {
                playing.want = None;
                playing.due = None;
                return;
            }
            if target >= count {
                target = 0;
                playing.want = Some(0);
            }
        }
        let Some((pixels, delay)) = playing.player.frame(target) else {
            return;
        };
        let changed = !Arc::ptr_eq(&playing.pixels, &pixels);
        let due = playing.due.map_or(now, |due| due.max(now - delay)) + delay;
        playing.due = Some(due.max(now));
        playing.index = target;
        playing.want = None;
        playing.pixels = pixels.clone();
        if changed
            && let Some(gpu) = self.gpu.as_mut()
            && let Err(error) = gpu.renderer.show_frame(&pixels)
        {
            self.notify(error.to_string());
            self.shown = None;
        }
        self.update_info();
    }

    fn open_dialog(&mut self, folder: bool) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let directory = self
            .gallery
            .current()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let sender = self.picked_tx.clone();
        let wake = self.wake();
        thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new();
            if let Some(directory) = directory {
                dialog = dialog.set_directory(directory);
            }
            let picked = if folder {
                dialog
                    .set_title("Open folder")
                    .pick_folder()
                    .map(|f| vec![f])
            } else {
                dialog
                    .set_title("Open images")
                    .add_filter("Images", &gallery::dialog_extensions())
                    .add_filter("All files", &["*"])
                    .pick_files()
            };
            let _ = sender.send(picked);
            wake();
        });
    }

    fn trash_current(&mut self) {
        let Some(path) = self.file_on_screen() else {
            return;
        };
        let name = file_name(&path);
        match files::trash(&path) {
            Ok(trashed) => {
                self.undo.push(trashed);
                if self.undo.len() > UNDO_LIMIT {
                    self.undo.remove(0);
                }
                if let Some(loader) = self.loader.as_mut() {
                    loader.forget(&path);
                }
                self.gallery.remove(&path);
                self.gallery_changed();
                self.notify(format!("Moved {name} to the trash. Ctrl+Z restores it."));
                self.request_current();
            }
            Err(error) => self.notify(format!("Could not move {name} to the trash: {error}")),
        }
    }

    fn undo_trash(&mut self) {
        let Some(trashed) = self.undo.pop() else {
            return;
        };
        let name = file_name(&trashed.original);
        match trashed.restore() {
            Ok(()) => {
                self.notify(format!("Restored {name}"));
                let folder = trashed.original.parent();
                let listed = folder.is_some_and(|f| self.gallery.folders().contains(f));
                if listed || self.gallery.is_empty() {
                    self.gallery.insert(trashed.original.clone());
                    self.gallery_changed();
                    self.request_current();
                }
            }
            Err(error) => {
                self.notify(format!("Could not restore {name}: {error}"));
                if trashed.is_in_trash() {
                    self.undo.insert(0, trashed);
                }
            }
        }
    }

    fn start_rename(&mut self) {
        let Some(path) = self.file_on_screen() else {
            return;
        };
        if let Some(slideshow) = self.slideshow.as_mut() {
            slideshow.next = None;
        }
        let name = file_name(&path);
        let stem = path
            .file_stem()
            .map_or(name.len(), |stem| stem.to_string_lossy().len());
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.renderer.ui.focus_rename(stem);
        }
        self.renaming = Some(Renaming {
            path,
            name,
            error: None,
        });
    }

    fn submit_rename(&mut self) {
        let Some(renaming) = self.renaming.as_mut() else {
            return;
        };
        match files::rename(&renaming.path, &renaming.name) {
            Ok(target) => {
                let old = std::mem::replace(&mut renaming.path, target.clone());
                self.renaming = None;
                if let Some(turn) = self.turns.remove(&old) {
                    self.turns.insert(target.clone(), turn);
                }
                if !self.gallery.select(&old) {
                    return;
                }
                self.gallery.rename_current(target.clone());
                self.gallery_changed();
                self.continue_slideshow();
                match self.shown.as_mut().filter(|shown| shown.path == old) {
                    Some(shown) => {
                        self.status = Status::Ready;
                        shown.details = details(&target, &shown.loaded);
                        shown.path = target.clone();
                        if let Some(gpu) = &self.gpu {
                            let title = format!("{} — zestview", file_name(&target));
                            gpu.window.set_title(&title);
                        }
                    }
                    None => self.request_current(),
                }
            }
            Err(error) => renaming.error = Some(error.to_string()),
        }
    }

    fn copy_image(&mut self) {
        let Some(shown) = &self.shown else { return };
        self.clipboard.send(Job::Image {
            loaded: shown.loaded.clone(),
            frame: shown.playing.as_ref().map(|playing| playing.pixels.clone()),
            turn: self.view.turn,
        });
        self.notify("Copying the image…");
    }

    fn turn(&mut self, turn: Turn) {
        self.view.turn(turn);
        self.keep_visible();
        if let Some(shown) = &self.shown {
            self.turns.insert(shown.path.clone(), self.view.turn);
        }
    }

    fn toggle_slideshow(&mut self) {
        self.slideshow = match self.slideshow {
            Some(_) => None,
            None => Some(Slideshow { next: None }),
        };
        if !matches!(self.status, Status::Loading) {
            self.continue_slideshow();
        }
        let state = if self.slideshow.is_some() {
            "started"
        } else {
            "stopped"
        };
        self.notify(format!("Slideshow {state}"));
    }

    fn toggle_fullscreen(&mut self) {
        let Some(gpu) = self.gpu.as_ref() else { return };
        self.fullscreen = gpu.window.fullscreen().is_none();
        self.fullscreen_bars = false;
        gpu.window
            .set_fullscreen(self.fullscreen.then_some(Fullscreen::Borderless(None)));
        self.follow_thumbnails();
    }

    fn set_white(&mut self, nits: f32) {
        self.settings.set_white(nits);
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.set_white(self.settings.white_nits);
        }
    }

    fn scale_white(&mut self, factor: f32) {
        if let Some(white) = self.gpu.as_ref().map(Gpu::white_nits) {
            self.set_white(white * factor);
        }
    }

    fn change_output(&mut self, change: impl FnOnce(&mut Gpu)) {
        if let Some(gpu) = self.gpu.as_mut() {
            change(gpu);
            self.settings.output = Some(gpu.output_mode());
        }
    }

    fn sort(&mut self) {
        self.gallery.set_order(self.settings.order());
        self.follow_thumbnails();
    }

    fn handle(&mut self, message: Message, event_loop: &dyn ActiveEventLoop) {
        let keep_menu = matches!(message, Message::ToggleMenu(_) | Message::HoverMenu(_));
        if let Some(gpu) = self.gpu.as_mut()
            && !keep_menu
        {
            gpu.renderer.ui.close_menu();
        }
        let ui = |app: &mut Self, change: &dyn Fn(&mut Ui)| {
            if let Some(gpu) = app.gpu.as_mut() {
                change(&mut gpu.renderer.ui);
            }
        };
        match message {
            Message::ToggleMenu(menu) => ui(self, &|ui| ui.toggle_menu(menu)),
            Message::HoverMenu(menu) => ui(self, &|ui| ui.hover_menu(menu)),
            Message::CloseMenu => {}
            Message::OpenFile => self.open_dialog(false),
            Message::OpenFolder => self.open_dialog(true),
            Message::Rename => self.start_rename(),
            Message::RenameInput(name) => {
                if let Some(renaming) = self.renaming.as_mut() {
                    renaming.name = name;
                    renaming.error = None;
                }
            }
            Message::RenameSubmit => self.submit_rename(),
            Message::RenameCancel => {
                self.renaming = None;
                self.continue_slideshow();
            }
            Message::Trash => self.trash_current(),
            Message::UndoTrash => self.undo_trash(),
            Message::CopyImage => self.copy_image(),
            Message::CopyPath => {
                if let Some(path) = self.gallery.current() {
                    self.clipboard.send(Job::Path(path.to_path_buf()));
                }
            }
            Message::Quit => event_loop.exit(),
            Message::Next => {
                self.go(|gallery| gallery.step(1), true);
            }
            Message::Previous => {
                self.go(|gallery| gallery.step(-1), false);
            }
            Message::First => {
                self.go(|gallery| gallery.go_to(0), true);
            }
            Message::Last => {
                self.go(
                    |gallery| gallery.go_to(gallery.len().saturating_sub(1)),
                    false,
                );
            }
            Message::GoTo(index) => {
                let forward = index >= self.gallery.index();
                self.go(|gallery| gallery.go_to(index), forward);
            }
            Message::ToggleSlideshow => self.toggle_slideshow(),
            Message::Turn(turn) => self.turn(turn),
            Message::SetSort(key) => {
                self.settings.sort = key;
                self.sort();
            }
            Message::ToggleDescending => {
                self.settings.descending = !self.settings.descending;
                self.sort();
            }
            Message::ZoomIn => self.zoom_at(ZOOM_STEP, self.center()),
            Message::ZoomOut => self.zoom_at(1.0 / ZOOM_STEP, self.center()),
            Message::Fit => self.view.set_fit(),
            Message::ActualSize => self.view.set_actual_size(),
            Message::ToggleKeepZoom => {
                self.settings.keep_zoom = !self.settings.keep_zoom;
                let state = if self.settings.keep_zoom { "on" } else { "off" };
                self.notify(format!("Keep zoom between images: {state}"));
            }
            Message::ToggleFullscreen => self.toggle_fullscreen(),
            Message::ToggleInfo => self.settings.show_info = !self.settings.show_info,
            Message::ToggleDetails => self.settings.show_details = !self.settings.show_details,
            Message::ToggleThumbnails => {
                self.settings.show_thumbnails = !self.settings.show_thumbnails;
                self.follow_thumbnails();
                self.keep_visible();
            }
            Message::ScrollThumbnails(delta) => self.scroll_thumbnails(delta),
            Message::ToggleBars => {
                if self.fullscreen {
                    self.fullscreen_bars = !self.fullscreen_bars;
                } else {
                    self.settings.show_bars = !self.settings.show_bars;
                }
                self.follow_thumbnails();
                self.keep_visible();
            }
            Message::TogglePause => self.toggle_pause(),
            Message::PreviousFrame => self.step_frame(false),
            Message::NextFrame => self.step_frame(true),
            Message::CycleOutput => self.change_output(Gpu::cycle_output),
            Message::SetOutput(mode) => self.change_output(|gpu| gpu.set_output(mode)),
            Message::SetWhite(nits) => self.set_white(nits),
            Message::Brighter => self.scale_white(WHITE_STEP),
            Message::Dimmer => self.scale_white(1.0 / WHITE_STEP),
        }
        if self.settings != self.saved && self.save_at.is_none() {
            self.save_at = Some(Instant::now() + SAVE_DELAY);
        }
        self.update_info();
    }

    fn save_settings(&mut self) {
        self.save_at = None;
        if self.settings == self.saved {
            return;
        }
        self.saved = self.settings.clone();
        if let Some(path) = &self.settings_path
            && let Err(error) = self.settings.save(path)
        {
            self.notify(format!("The settings were not saved: {error}"));
        }
    }

    fn forward(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        send: impl FnOnce(&mut Ui) -> ui::Response,
    ) -> bool {
        let Some(gpu) = self.gpu.as_mut() else {
            return false;
        };
        let response = send(&mut gpu.renderer.ui);
        self.respond(response, event_loop)
    }

    fn respond(&mut self, response: ui::Response, event_loop: &dyn ActiveEventLoop) -> bool {
        for message in response.messages {
            self.handle(message, event_loop);
        }
        if response.paste {
            self.clipboard.send(Job::Read);
        }
        if let Some(text) = response.copy {
            self.clipboard.send(Job::Text(text));
        }
        if response.redraw {
            self.request_redraw();
        }
        self.update_cursor();
        response.captured
    }

    fn update_cursor(&mut self) {
        let Some(gpu) = self.gpu.as_ref() else { return };
        let icon = if self.dragging.is_some() {
            CursorIcon::Grabbing
        } else {
            match gpu.renderer.ui.interaction() {
                Interaction::Pointer => CursorIcon::Pointer,
                Interaction::Grab => CursorIcon::Grab,
                Interaction::Grabbing => CursorIcon::Grabbing,
                Interaction::ResizingHorizontally => CursorIcon::EwResize,
                Interaction::Text => CursorIcon::Text,
                _ => CursorIcon::Default,
            }
        };
        if icon != self.icon {
            self.icon = icon;
            gpu.window.set_cursor(Cursor::Icon(icon));
        }
    }

    fn escape(&mut self, event_loop: &dyn ActiveEventLoop) {
        let Some(gpu) = self.gpu.as_mut() else { return };
        if self.renaming.is_some() {
            self.handle(Message::RenameCancel, event_loop);
        } else if gpu.renderer.ui.close_menu() {
            self.request_redraw();
        } else if self.slideshow.is_some() {
            self.handle(Message::ToggleSlideshow, event_loop);
        } else if gpu.window.fullscreen().is_some() {
            self.handle(Message::ToggleFullscreen, event_loop);
        } else {
            event_loop.exit();
        }
    }

    fn key(&mut self, event: &KeyEvent, event_loop: &dyn ActiveEventLoop) {
        let key = event.logical_key.as_ref();
        if key == Key::Named(NamedKey::Escape) {
            self.escape(event_loop);
        } else if self.renaming.is_some() {
            if let Some(key) = ui_key(key) {
                let typed = event.text.as_deref();
                self.forward(event_loop, |ui| ui.key(key, typed, event.repeat));
                self.request_redraw();
            }
        } else if let Some(message) = shortcut(key, self.modifiers)
            && (!event.repeat || repeats(&message))
        {
            self.handle(message, event_loop);
        }
    }

    fn panels(&self) -> Panels {
        let settings = &self.settings;
        let bars = if self.fullscreen {
            self.fullscreen_bars
        } else {
            settings.show_bars
        };
        Panels {
            info: settings.show_info,
            details: settings.show_details,
            thumbnails: settings.show_thumbnails
                && !self.gallery.is_empty()
                && (bars || !self.fullscreen),
            bars,
        }
    }

    fn area(&self) -> Option<Area> {
        let gpu = self.gpu.as_ref()?;
        let (top, bottom) = gpu.renderer.ui.insets(&self.panels());
        Some(Area {
            window: gpu.size(),
            top,
            bottom,
        })
    }

    fn center(&self) -> PhysicalPosition<f64> {
        let (x, y) = self.area().map(|a| a.center()).unwrap_or_default();
        PhysicalPosition::new(x.into(), y.into())
    }

    fn image_size(&self) -> Option<(f32, f32)> {
        let decoded = &self.shown.as_ref()?.loaded.decoded;
        Some((decoded.width as f32, decoded.height as f32))
    }

    fn geometry(&self) -> Option<(Area, (f32, f32))> {
        Some((self.area()?, self.image_size()?))
    }

    fn zoom(&self) -> Option<f32> {
        let (area, image) = self.geometry()?;
        Some(self.view.effective_zoom(&area, image))
    }

    fn keep_visible(&mut self) {
        if let Some((area, image)) = self.geometry() {
            self.view.keep_visible(&area, image);
        }
    }

    fn zoom_at(&mut self, factor: f32, anchor: PhysicalPosition<f64>) {
        if let Some((area, image)) = self.geometry() {
            let anchor = (anchor.x as f32, anchor.y as f32);
            self.view.zoom_at(factor, anchor, &area, image);
            self.update_info();
        }
    }

    fn pan(&mut self, delta: (f32, f32), only_when_larger: bool) {
        let Some((area, image)) = self.geometry() else {
            return;
        };
        if only_when_larger {
            let zoom = self.view.effective_zoom(&area, image);
            let (width, height) = self.view.turn.size(image);
            let (area_width, area_height) = area.size();
            if width * zoom <= area_width + 0.5 && height * zoom <= area_height + 0.5 {
                return;
            }
        }
        self.view.pan(delta, &area, image);
        self.update_info();
    }

    fn scroll(&mut self, delta: MouseScrollDelta, event_loop: &dyn ActiveEventLoop) {
        let scale = self.gpu.as_ref().map_or(1.0, |gpu| gpu.renderer.ui.scale());
        let ui_delta = match delta {
            MouseScrollDelta::LineDelta(x, y) => ScrollDelta::Lines { x, y },
            MouseScrollDelta::PixelDelta(delta) => ScrollDelta::Pixels {
                x: delta.x as f32 / scale,
                y: delta.y as f32 / scale,
            },
            _ => return,
        };
        if self.forward(event_loop, |ui| ui.scroll(ui_delta)) {
            return;
        }
        match delta {
            MouseScrollDelta::PixelDelta(delta) if !self.modifiers.control_key() => {
                self.pan((delta.x as f32, delta.y as f32), true);
            }
            MouseScrollDelta::PixelDelta(delta) => {
                let steps = delta.y as f32 / PIXELS_PER_STEP;
                self.zoom_at(ZOOM_STEP.powf(steps), self.cursor);
            }
            MouseScrollDelta::LineDelta(_, y) => self.zoom_at(ZOOM_STEP.powf(y), self.cursor),
            _ => {}
        }
    }

    fn info_text(&self, position: &str) -> String {
        let loading = matches!(self.status, Status::Loading).then(|| {
            let name = self.gallery.current().map(file_name).unwrap_or_default();
            format!("Loading {name}…   [{position}]")
        });
        let details = self.shown.as_ref().map(|shown| {
            let decoded = &shown.loaded.decoded;
            let mut line = format!(
                "{} × {}   {}   {}   {}\n{}   {:.0}%",
                decoded.width,
                decoded.height,
                decoded.format,
                decoded.color,
                decoded.describe_signal(),
                format_bytes(shown.loaded.stamp.map_or(0, |stamp| stamp.size)),
                self.zoom().unwrap_or(1.0) * 100.0,
            );
            if let Some(playing) = &shown.playing {
                let count = playing
                    .player
                    .count()
                    .map_or_else(|| "–".into(), |count| count.to_string());
                line.push_str(&format!("   frame {}/{count}", playing.index + 1));
                if playing.paused {
                    line.push_str(" (paused)");
                }
            }
            (file_name(&shown.path), line)
        });
        match (loading, details) {
            (Some(loading), Some((_, details))) => format!("{loading}\n{details}"),
            (Some(loading), None) => loading,
            (None, Some((name, details))) => format!("{name}   [{position}]\n{details}"),
            (None, None) => String::new(),
        }
    }

    fn thumbnail_cells(&self) -> Vec<ThumbCell> {
        if !self.strip_visible() {
            return Vec::new();
        }
        self.strip_range()
            .map(|index| ThumbCell {
                index,
                image: self.thumbs.get(&self.gallery.files()[index]).cloned(),
            })
            .collect()
    }

    fn update_info(&mut self) {
        let Some(gpu) = self.gpu.as_ref() else { return };
        let count = self.gallery.len();
        let position = (self.gallery.index() + 1).min(count);
        let mode = gpu.output_mode();
        let mut system = format!("{}   output {}", gpu.backend_label(), mode.label());
        if mode != OutputMode::Sdr {
            system.push_str(&format!("   white {:.0} nits", gpu.white_nits()));
        }
        let notice = match &self.status {
            Status::Failed { name, error } => Some(Notice::Failed {
                name: name.clone(),
                error: error.clone(),
            }),
            _ if count == 0 => Some(Notice::Empty),
            _ => None,
        };
        let playing = self.shown.as_ref().and_then(|shown| shown.playing.as_ref());
        let info = Info {
            image: self.info_text(&format!("{position}/{count}")),
            system,
            notice,
            position,
            count,
            zoom: self.zoom(),
            fit: self.view.fit,
            keep_zoom: self.settings.keep_zoom,
            playback: playing.map(|playing| Playback {
                frame: playing.index + 1,
                count: playing.player.count(),
                paused: playing.paused,
            }),
            slideshow: self.slideshow.is_some(),
            output: mode,
            outputs: gpu.output_modes(),
            white_nits: gpu.white_nits(),
            fullscreen: self.fullscreen,
            order: self.settings.order(),
            details: self
                .shown
                .as_ref()
                .filter(|_| self.settings.show_details)
                .map(|shown| shown.details.clone())
                .unwrap_or_default(),
            panels: self.panels(),
            thumbnails: self.thumbnail_cells(),
            toast: self.toast.as_ref().map(|(text, _)| text.clone()),
            rename: self.renaming.as_ref().map(|renaming| Rename {
                name: renaming.name.clone(),
                error: renaming.error.clone(),
            }),
            can_undo: !self.undo.is_empty(),
        };
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.renderer.ui.set_info(info);
            gpu.window.request_redraw();
        }
    }

    fn request_redraw(&self) {
        if let Some(gpu) = &self.gpu {
            gpu.window.request_redraw();
        }
    }

    fn create_window(&self, event_loop: &dyn ActiveEventLoop) -> Result<Gpu, AppError> {
        let attributes = WindowAttributes::default()
            .with_title("zestview")
            .with_surface_size(LogicalSize::new(1280.0, 800.0));
        let window: Arc<dyn Window> = event_loop
            .create_window(with_app_id(attributes))
            .map_err(|error| AppError::Window(error.to_string()))?
            .into();
        Ok(Gpu::new(event_loop, window, &self.settings, self.wake())?)
    }

    fn receive_all(&mut self, event_loop: &dyn ActiveEventLoop) {
        while let Some(response) = self.loader.as_mut().and_then(Loader::try_recv) {
            let waiting = matches!(self.status, Status::Loading)
                && self.gallery.current() == Some(&response.path);
            if waiting {
                self.display(response.path, response.stamp, response.result);
            }
        }
        while let Ok(picked) = self.picked_rx.try_recv() {
            self.dialog_open = false;
            if let Some(paths) = picked {
                self.open_paths(&paths);
            }
        }
        while let Some(done) = self.clipboard.try_recv() {
            match done {
                Done::Copied(text) => self.notify(text),
                Done::Failed(error) => self.notify(format!("The clipboard failed: {error}")),
                Done::Text(text) => {
                    self.forward(event_loop, |ui| ui.paste(text));
                }
            }
            self.update_info();
        }
        if self.watch.take_changed() {
            let soon = Instant::now() + RESCAN_DELAY;
            self.rescan_at = Some(self.rescan_at.map_or(soon, |at| at.min(soon)));
        }
        if self.thumbs.receive() {
            self.want_thumbnails();
            self.update_info();
        }
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.renderer.ui.tick();
        }
    }

    fn run_timers(&mut self, now: Instant) {
        let passed = |time: &Option<Instant>| time.is_some_and(|time| now >= time);
        if passed(&self.rescan_at) {
            self.rescan_at = None;
            self.rescan();
        }
        if passed(&self.save_at) {
            self.save_settings();
        }
        if self.toast.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.toast = None;
            self.update_info();
        }
        if self.slideshow.as_ref().is_some_and(|s| passed(&s.next)) {
            self.slideshow = Some(Slideshow { next: None });
            if !self.go(|gallery| gallery.step(1), true) {
                self.continue_slideshow();
            }
        }
        self.advance_animation(now);
    }

    fn next_timer(&self) -> Option<Instant> {
        let playing = self.shown.as_ref().and_then(|shown| shown.playing.as_ref());
        [
            self.rescan_at,
            self.save_at,
            self.toast.as_ref().map(|(_, until)| *until),
            self.slideshow.as_ref().and_then(|slideshow| slideshow.next),
            playing
                .filter(|playing| !playing.paused && playing.want.is_none())
                .and_then(|playing| playing.due),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.save_settings();
    }
}

impl ApplicationHandler for App {
    fn can_create_surfaces(&mut self, event_loop: &dyn ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        match self.create_window(event_loop) {
            Ok(gpu) => {
                self.loader = Some(Loader::new(gpu.max_texture_size(), self.wake()));
                self.gpu = Some(gpu);
                if self.gallery.is_empty() {
                    self.update_info();
                } else {
                    self.request_current();
                }
            }
            Err(error) => {
                *self.failure.borrow_mut() = Some(error);
                event_loop.exit();
            }
        }
    }

    fn proxy_wake_up(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.receive_all(event_loop);
        self.request_redraw();
    }

    fn about_to_wait(&mut self, event_loop: &dyn ActiveEventLoop) {
        self.run_timers(Instant::now());
        event_loop.set_control_flow(match self.next_timer() {
            Some(time) => ControlFlow::WaitUntil(time),
            None => ControlFlow::Wait,
        });
    }

    fn window_event(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::SurfaceResized(size) => {
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.resize(size.width, size.height);
                    self.fullscreen &= gpu.window.fullscreen().is_some();
                }
                self.keep_visible();
                self.follow_thumbnails();
                self.update_info();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.renderer.ui.set_scale(scale_factor as f32);
                }
                self.follow_thumbnails();
                self.update_info();
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                self.key(&event, event_loop);
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
                let modifiers = ui_modifiers(self.modifiers);
                self.forward(event_loop, |ui| ui.set_modifiers(modifiers));
            }
            WindowEvent::MouseWheel { delta, .. } => self.scroll(delta, event_loop),
            WindowEvent::PinchGesture { delta, .. } => {
                if self.renaming.is_none() {
                    self.zoom_at(1.0 + delta as f32, self.cursor);
                }
            }
            WindowEvent::PointerMoved { position, .. } => {
                self.cursor = position;
                if let Some(last) = self.dragging {
                    let delta = (position.x - last.x, position.y - last.y);
                    self.dragging = Some(position);
                    self.pan((delta.0 as f32, delta.1 as f32), false);
                }
                self.forward(event_loop, |ui| ui.cursor_moved(position.x, position.y));
            }
            WindowEvent::PointerLeft { .. } => {
                self.forward(event_loop, Ui::cursor_left);
            }
            WindowEvent::PointerButton {
                state,
                position,
                button,
                ..
            } => {
                if button.mouse_button() == Some(MouseButton::Left) {
                    let pressed = state == ElementState::Pressed;
                    self.dragging = None;
                    let captured = self.forward(event_loop, |ui| ui.left_button(pressed));
                    if pressed && !captured && self.shown.is_some() {
                        self.dragging = Some(position);
                    }
                    self.update_cursor();
                }
            }
            WindowEvent::DragEntered { id, .. } => {
                let _ = event_loop.set_valid_dnd_actions(id, &[DndAction::Copy]);
            }
            WindowEvent::DragDropped { id, .. } => {
                let _ = event_loop.fetch_data_transfer(id, &TypeHint::UriList);
            }
            WindowEvent::DataTransferReceived { value, .. } => {
                let uris = value.try_as_uris().unwrap_or_default();
                let paths: Vec<PathBuf> = uris
                    .iter()
                    .filter_map(|uri| files::path_from_uri(uri))
                    .collect();
                if !paths.is_empty() {
                    self.open_paths(&paths);
                }
            }
            WindowEvent::RedrawRequested => {
                let placement = self
                    .geometry()
                    .map(|(area, image)| self.view.placement(&area, image));
                let response = self.gpu.as_mut().and_then(|gpu| gpu.render(placement));
                if let Some(response) = response {
                    self.respond(response, event_loop);
                }
            }
            _ => {}
        }
    }
}

fn shortcut(key: Key<&str>, modifiers: ModifiersState) -> Option<Message> {
    let shift = modifiers.shift_key();
    if modifiers.alt_key() || modifiers.meta_key() {
        return None;
    }
    if modifiers.control_key() {
        let Key::Character(character) = key else {
            return None;
        };
        return match (character.to_lowercase().as_str(), shift) {
            ("o", false) => Some(Message::OpenFile),
            ("o", true) => Some(Message::OpenFolder),
            ("c", false) => Some(Message::CopyImage),
            ("c", true) => Some(Message::CopyPath),
            ("z", false) => Some(Message::UndoTrash),
            ("q", false) => Some(Message::Quit),
            _ => None,
        };
    }
    let message = match key {
        Key::Named(NamedKey::ArrowRight | NamedKey::PageDown) => Message::Next,
        Key::Named(NamedKey::ArrowLeft | NamedKey::PageUp) => Message::Previous,
        Key::Named(NamedKey::Home) => Message::First,
        Key::Named(NamedKey::End) => Message::Last,
        Key::Named(NamedKey::Delete) => Message::Trash,
        Key::Named(NamedKey::F2) => Message::Rename,
        Key::Named(NamedKey::F11) => Message::ToggleFullscreen,
        Key::Character(character) => match character.to_lowercase().as_str() {
            "f" | "0" => Message::Fit,
            "1" => Message::ActualSize,
            "+" | "=" => Message::ZoomIn,
            "-" => Message::ZoomOut,
            "[" => Message::Dimmer,
            "]" => Message::Brighter,
            "," => Message::PreviousFrame,
            "." => Message::NextFrame,
            " " => Message::TogglePause,
            "b" => Message::ToggleThumbnails,
            "e" => Message::ToggleDetails,
            "h" => Message::CycleOutput,
            "i" => Message::ToggleInfo,
            "k" => Message::ToggleKeepZoom,
            "q" => Message::Quit,
            "r" if shift => Message::Turn(Turn::LEFT),
            "r" => Message::Turn(Turn::RIGHT),
            "s" => Message::ToggleSlideshow,
            "t" => Message::ToggleBars,
            "x" => Message::Turn(Turn::FLIP_HORIZONTAL),
            "y" => Message::Turn(Turn::FLIP_VERTICAL),
            _ => return None,
        },
        _ => return None,
    };
    Some(message)
}

fn repeats(message: &Message) -> bool {
    matches!(
        message,
        Message::Next
            | Message::Previous
            | Message::ZoomIn
            | Message::ZoomOut
            | Message::Brighter
            | Message::Dimmer
            | Message::NextFrame
            | Message::PreviousFrame
    )
}

fn ui_key(key: Key<&str>) -> Option<keys::Key> {
    use keys::key::Named;
    let named = match key {
        Key::Character(" ") => Named::Space,
        Key::Character(character) => return Some(keys::Key::Character(character.into())),
        Key::Named(NamedKey::Enter) => Named::Enter,
        Key::Named(NamedKey::Backspace) => Named::Backspace,
        Key::Named(NamedKey::Delete) => Named::Delete,
        Key::Named(NamedKey::ArrowLeft) => Named::ArrowLeft,
        Key::Named(NamedKey::ArrowRight) => Named::ArrowRight,
        Key::Named(NamedKey::Home) => Named::Home,
        Key::Named(NamedKey::End) => Named::End,
        _ => return None,
    };
    Some(keys::Key::Named(named))
}

fn ui_modifiers(modifiers: ModifiersState) -> keys::Modifiers {
    [
        (modifiers.shift_key(), keys::Modifiers::SHIFT),
        (modifiers.control_key(), keys::Modifiers::CTRL),
        (modifiers.alt_key(), keys::Modifiers::ALT),
        (modifiers.meta_key(), keys::Modifiers::LOGO),
    ]
    .into_iter()
    .filter_map(|(pressed, modifier)| pressed.then_some(modifier))
    .fold(keys::Modifiers::empty(), |all, one| all | one)
}

fn details(path: &Path, loaded: &Loaded) -> Fields {
    let decoded = &loaded.decoded;
    let (width, height) = (decoded.width, decoded.height);
    let megapixels = f64::from(width) * f64::from(height) / 1e6;
    let mut fields: Fields = vec![
        ("Name".into(), file_name(path)),
        (
            "Folder".into(),
            path.parent()
                .map(|folder| folder.display().to_string())
                .unwrap_or_default(),
        ),
        (
            "Size".into(),
            format!("{width} × {height} ({megapixels:.1} MP)"),
        ),
        (
            "Format".into(),
            format!("{}, {}", decoded.format, decoded.color),
        ),
        ("Colour".into(), decoded.describe_signal()),
    ];
    if let Some(stamp) = loaded.stamp {
        fields.push(("File size".into(), format_bytes(stamp.size)));
        if let Some(modified) = stamp.modified.and_then(local_time) {
            fields.push(("Modified".into(), modified));
        }
    }
    fields.extend(decoded.fields.iter().cloned());
    fields
}

fn local_time(time: SystemTime) -> Option<String> {
    let time = jiff::Timestamp::try_from(time).ok()?;
    let local = time.to_zoned(jiff::tz::TimeZone::system());
    Some(local.strftime("%Y-%m-%d %H:%M:%S").to_string())
}

#[cfg(target_os = "linux")]
fn with_app_id(attributes: WindowAttributes) -> WindowAttributes {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        attributes.with_platform_attributes(Box::new(
            winit::platform::wayland::WindowAttributesWayland::default()
                .with_name("zestview", "zestview"),
        ))
    } else {
        attributes.with_platform_attributes(Box::new(
            winit::platform::x11::WindowAttributesX11::default().with_name("zestview", "zestview"),
        ))
    }
}

#[cfg(not(target_os = "linux"))]
fn with_app_id(attributes: WindowAttributes) -> WindowAttributes {
    attributes
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed(key: Key<&str>, modifiers: ModifiersState) -> Option<Message> {
        shortcut(key, modifiers)
    }

    #[test]
    fn control_shortcuts_do_not_trigger_plain_ones() {
        let control = ModifiersState::CONTROL;
        let copy = pressed(Key::Character("c"), control);
        assert_eq!(copy, Some(Message::CopyImage));
        let path = pressed(Key::Character("C"), control | ModifiersState::SHIFT);
        assert_eq!(path, Some(Message::CopyPath));
        for key in ["r", "x", "1", "s"] {
            assert_eq!(pressed(Key::Character(key), control), None);
            assert_eq!(pressed(Key::Character(key), ModifiersState::ALT), None);
            assert!(pressed(Key::Character(key), ModifiersState::empty()).is_some());
        }
        assert_eq!(pressed(Key::Named(NamedKey::Delete), control), None);
    }

    #[test]
    fn holding_delete_trashes_one_file() {
        let delete = pressed(Key::Named(NamedKey::Delete), ModifiersState::empty());
        assert_eq!(delete, Some(Message::Trash));
        assert!(!repeats(&Message::Trash));
        assert!(repeats(&Message::Next));
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(5 << 40), "5120.0 GB");
    }
}
