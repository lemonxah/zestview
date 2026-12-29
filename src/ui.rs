use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use iced_runtime::user_interface::{Cache, State, UserInterface};
use iced_wgpu::core::renderer::{Renderer as _, Scale, Settings, Style};
use iced_wgpu::core::shell::{Bus, Waker};
use iced_wgpu::core::text::{LineHeight, Position, Shaping, Wrapping};
use iced_wgpu::core::widget::operation::{focusable, text_input as input};
use iced_wgpu::core::{
    Alignment::{Center, End},
    Color, Element, Event,
    Length::Fill,
    Pixels, Point, Size, Theme, Widget, border, clipboard, event, image as picture, keyboard,
    mouse, window,
};
use iced_wgpu::graphics::{Shell, Viewport, shell};
use iced_wgpu::{Engine, Renderer};
use iced_widget::{
    button, center, column, container, image, mouse_area, opaque, row, scrollable, slider, space,
    text, text_input,
};

use crate::gallery::{Order, SortKey};
use crate::metadata::Fields;
use crate::settings::{MAX_WHITE_NITS, MIN_WHITE_NITS, OutputMode};
use crate::thumbs::Thumb;
use crate::view::Turn;

const TEXT_SIZE: f32 = 14.0;
const LINE_HEIGHT: f32 = 20.0;
const MENU_BAR_HEIGHT: f32 = 32.0;
const TOOLBAR_HEIGHT: f32 = 44.0;
const MENU_TITLE_WIDTH: f32 = 68.0;
const MENU_WIDTH: f32 = 270.0;
const POSITION_WIDTH: f32 = 104.0;
const ZOOM_WIDTH: f32 = 54.0;
const NITS_WIDTH: f32 = 74.0;
const PLAY_WIDTH: f32 = 64.0;
const OUTPUT_WIDTH: f32 = 104.0;
const DETAILS_WIDTH: f32 = 300.0;
const DIALOG_WIDTH: f32 = 420.0;
const THUMB_SIDE: f32 = 72.0;
const THUMB_CELL: f32 = 80.0;
const THUMB_GAP: f32 = 4.0;
const STRIP_PADDING: f32 = 8.0;
const STRIP_HEIGHT: f32 = THUMB_CELL + 12.0;
const RENAME_INPUT: &str = "rename";
const TEXT_COLOR: Color = Color::from_rgb8(235, 235, 235);
const MUTED_COLOR: Color = Color::from_rgb8(150, 150, 158);
const DISABLED_COLOR: Color = Color::from_rgb8(95, 95, 102);
const BAR_COLOR: Color = Color::from_rgb8(30, 30, 34);
const MENU_COLOR: Color = Color::from_rgb8(40, 40, 46);
const OUTLINE_COLOR: Color = Color::from_rgb8(68, 68, 76);
const HOVER_COLOR: Color = Color::from_rgb8(66, 66, 76);
const PRESSED_COLOR: Color = Color::from_rgb8(84, 84, 96);
const PANEL_COLOR: Color = Color::from_rgba8(0, 0, 0, 0.6);
const SHADE_COLOR: Color = Color::from_rgba8(0, 0, 0, 0.5);
const ACCENT_COLOR: Color = Color::from_rgb8(240, 190, 70);
const ERROR_COLOR: Color = Color::from_rgb8(255, 140, 120);

type View<'a> = Element<'a, Message, Theme, Renderer>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    File,
    View,
    Image,
    Sort,
    Output,
}

impl Menu {
    const ALL: [Self; 5] = [
        Self::File,
        Self::View,
        Self::Image,
        Self::Sort,
        Self::Output,
    ];

    fn title(self) -> &'static str {
        match self {
            Menu::File => "File",
            Menu::View => "View",
            Menu::Image => "Image",
            Menu::Sort => "Sort",
            Menu::Output => "Output",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    ToggleMenu(Menu),
    HoverMenu(Menu),
    CloseMenu,
    OpenFile,
    OpenFolder,
    Rename,
    RenameInput(String),
    RenameSubmit,
    RenameCancel,
    Trash,
    UndoTrash,
    CopyImage,
    CopyPath,
    Quit,
    Next,
    Previous,
    First,
    Last,
    GoTo(usize),
    ToggleSlideshow,
    Turn(Turn),
    SetSort(SortKey),
    ToggleDescending,
    ToggleKeepZoom,
    ToggleDetails,
    ToggleThumbnails,
    ScrollThumbnails(mouse::ScrollDelta),
    ZoomIn,
    ZoomOut,
    Fit,
    ActualSize,
    ToggleFullscreen,
    ToggleInfo,
    ToggleBars,
    TogglePause,
    PreviousFrame,
    NextFrame,
    CycleOutput,
    SetOutput(OutputMode),
    SetWhite(f32),
    Brighter,
    Dimmer,
}

pub struct Playback {
    pub frame: usize,
    pub count: Option<usize>,
    pub paused: bool,
}

pub enum Notice {
    Empty,
    Failed { name: String, error: String },
}

pub struct Rename {
    pub name: String,
    pub error: Option<String>,
}

pub struct ThumbCell {
    pub index: usize,
    pub image: Option<picture::Handle>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Panels {
    pub info: bool,
    pub details: bool,
    pub thumbnails: bool,
    pub bars: bool,
}

pub struct Info {
    pub image: String,
    pub system: String,
    pub notice: Option<Notice>,
    pub position: usize,
    pub count: usize,
    pub zoom: Option<f32>,
    pub fit: bool,
    pub keep_zoom: bool,
    pub playback: Option<Playback>,
    pub slideshow: bool,
    pub output: OutputMode,
    pub outputs: Vec<OutputMode>,
    pub white_nits: f32,
    pub fullscreen: bool,
    pub order: Order,
    pub details: Fields,
    pub panels: Panels,
    pub thumbnails: Vec<ThumbCell>,
    pub toast: Option<String>,
    pub rename: Option<Rename>,
    pub can_undo: bool,
}

struct Chrome {
    info: Option<Info>,
    menu: Option<Menu>,
}

impl Chrome {
    fn view(&self, width: f32) -> View<'_> {
        let Some(info) = &self.info else {
            return space()._boxed();
        };
        let mut layers = vec![self.base(info, width)];
        if info.panels.bars
            && let Some(menu) = self.menu
        {
            layers.push(self.dropdown(menu, info));
        }
        if let Some(rename) = &info.rename {
            layers.push(rename_dialog(rename));
        }
        iced_widget::stack(layers)._boxed()
    }

    fn base<'a>(&'a self, info: &'a Info, width: f32) -> View<'a> {
        let mut rows = Vec::new();
        if info.panels.bars {
            rows.push(self.menu_bar());
        }
        rows.push(content(info));
        if info.panels.thumbnails {
            rows.push(thumbnail_strip(info));
        }
        if info.panels.bars {
            rows.push(toolbar(info, width));
        }
        column(rows)._boxed()
    }

    fn menu_bar(&self) -> View<'_> {
        let titles = Menu::ALL.map(|menu| -> View<'_> {
            let title = button(center(label(menu.title())))
                .width(MENU_TITLE_WIDTH)
                .height(MENU_BAR_HEIGHT)
                .padding(0)
                .on_press(Message::ToggleMenu(menu))
                .style(button_style(self.menu == Some(menu)));
            mouse_area(title)
                .on_enter(Message::HoverMenu(menu))
                ._boxed()
        });
        bar(row(titles)._boxed(), MENU_BAR_HEIGHT)
    }

    fn dropdown<'a>(&self, menu: Menu, info: &'a Info) -> View<'a> {
        let index = Menu::ALL.iter().position(|m| *m == menu).unwrap_or(0);
        let list = container(column(menu_items(menu, info)))
            .width(MENU_WIDTH)
            .padding(5)
            .style(|_| {
                container::Style::default()
                    .background(MENU_COLOR)
                    .border(border::rounded(6).color(OUTLINE_COLOR).width(1))
            });
        let placed = row![
            space().width(index as f32 * MENU_TITLE_WIDTH),
            opaque(list).capture_scroll(true)
        ];
        let backdrop =
            mouse_area(container(placed).width(Fill).height(Fill)).on_press(Message::CloseMenu);
        column![
            space().height(MENU_BAR_HEIGHT),
            opaque(backdrop).capture_scroll(true)
        ]
        ._boxed()
    }
}

fn content(info: &Info) -> View<'_> {
    let notice: View<'_> = match &info.notice {
        None => space()._boxed(),
        Some(Notice::Empty) => center(
            column![
                label("No images to show").size(20),
                row![
                    action("Open image…", Some(Message::OpenFile), true),
                    action("Open folder…", Some(Message::OpenFolder), true),
                ]
                .spacing(8),
            ]
            .spacing(16)
            .align_x(Center),
        )
        ._boxed(),
        Some(Notice::Failed { name, error }) => center(
            column![
                text(format!("Could not open {name}"))
                    .shaping(Shaping::Advanced)
                    .size(20),
                text(error).shaping(Shaping::Advanced).color(MUTED_COLOR),
            ]
            .spacing(8)
            .align_x(Center),
        )
        .padding(20)
        ._boxed(),
    };
    let panel: View<'_> = if info.panels.info && !info.image.is_empty() {
        container(
            container(column![label(&info.image), label(&info.system)])
                .padding(10)
                .style(|_| panel_style()),
        )
        .padding(10)
        ._boxed()
    } else {
        space()._boxed()
    };
    let details: View<'_> = if info.panels.details && info.zoom.is_some() {
        details_panel(&info.details)
    } else {
        space()._boxed()
    };
    let toast: View<'_> = match &info.toast {
        Some(toast) => container(
            container(label(toast))
                .padding([8, 14])
                .style(|_| panel_style()),
        )
        .width(Fill)
        .height(Fill)
        .align_x(Center)
        .align_y(End)
        .padding(16)
        ._boxed(),
        None => space()._boxed(),
    };
    iced_widget::stack![notice, panel, details, toast]
        .width(Fill)
        .height(Fill)
        ._boxed()
}

fn panel_style() -> container::Style {
    container::Style::default()
        .background(PANEL_COLOR)
        .border(border::rounded(8))
}

fn details_panel(fields: &Fields) -> View<'_> {
    let rows = fields.iter().map(|(name, value)| -> View<'_> {
        column![
            label(name).size(12).color(MUTED_COLOR),
            label(value).wrapping(Wrapping::WordOrGlyph)
        ]
        ._boxed()
    });
    let list = scrollable(column(rows).spacing(8).padding(12).width(Fill)).width(Fill);
    let panel = opaque(
        container(list)
            .width(DETAILS_WIDTH)
            .style(|_| panel_style()),
    )
    .capture_scroll(true);
    container(panel)
        .width(Fill)
        .height(Fill)
        .align_x(End)
        .padding(10)
        ._boxed()
}

fn thumbnail_strip(info: &Info) -> View<'_> {
    let cells = info.thumbnails.iter().map(|cell| -> View<'_> {
        let current = cell.index + 1 == info.position;
        let empty = cell.image.is_none();
        let picture: View<'_> = match &cell.image {
            Some(handle) => image(handle.clone())
                .width(THUMB_SIDE)
                .height(THUMB_SIDE)
                ._boxed(),
            None => space().width(THUMB_SIDE).height(THUMB_SIDE)._boxed(),
        };
        button(center(picture))
            .width(THUMB_CELL)
            .height(THUMB_CELL)
            .padding(0)
            .on_press(Message::GoTo(cell.index))
            .style(move |theme, status| {
                let mut style = button_style(false)(theme, status);
                if empty && status == button::Status::Active {
                    style.background = Some(MENU_COLOR.into());
                }
                if current {
                    style.border = border::rounded(5).color(ACCENT_COLOR).width(2);
                }
                style
            })
            ._boxed()
    });
    let strip = container(row(cells).spacing(THUMB_GAP))
        .width(Fill)
        .height(STRIP_HEIGHT)
        .align_x(Center)
        .align_y(Center)
        .clip(true)
        .style(|_| container::Style::default().background(BAR_COLOR));
    opaque(mouse_area(strip).on_scroll(Message::ScrollThumbnails))
        .capture_scroll(true)
        ._boxed()
}

fn rename_dialog(rename: &Rename) -> View<'_> {
    let input = text_input("File name", &rename.name)
        .id(RENAME_INPUT)
        .on_input(Message::RenameInput)
        .on_submit(Message::RenameSubmit)
        .padding(8);
    let error = rename.error.as_deref().unwrap_or("");
    let content = column![
        label("Rename file").size(18),
        input,
        container(
            label(error)
                .size(13)
                .color(ERROR_COLOR)
                .wrapping(Wrapping::None)
        )
        .height(LINE_HEIGHT)
        .width(Fill)
        .clip(true),
        row![
            space().width(Fill),
            action("Cancel", Some(Message::RenameCancel), false),
            action("Rename", Some(Message::RenameSubmit), true),
        ]
        .spacing(8),
    ]
    .spacing(10);
    let dialog = opaque(
        container(content)
            .width(DIALOG_WIDTH)
            .padding(18)
            .style(|_| {
                container::Style::default()
                    .background(MENU_COLOR)
                    .border(border::rounded(8).color(OUTLINE_COLOR).width(1))
            }),
    );
    let shade = center(dialog).style(|_| container::Style::default().background(SHADE_COLOR));
    opaque(mouse_area(shade).on_press(Message::RenameCancel))
        .capture_scroll(true)
        ._boxed()
}

fn menu_items(menu: Menu, info: &Info) -> Vec<View<'_>> {
    let image = info.zoom.is_some();
    let file = info.count > 0;
    let browse = info.count > 1;
    let animated = info.playback.is_some();
    let hdr = info.output != OutputMode::Sdr;
    let when = |enabled: bool, message: Message| enabled.then_some(message);
    match menu {
        Menu::File => vec![
            item("Open image…", "Ctrl+O", false, Some(Message::OpenFile)),
            item(
                "Open folder…",
                "Ctrl+Shift+O",
                false,
                Some(Message::OpenFolder),
            ),
            separator(),
            item("Rename…", "F2", false, when(file, Message::Rename)),
            item("Move to trash", "Delete", false, when(file, Message::Trash)),
            item(
                "Undo move to trash",
                "Ctrl+Z",
                false,
                when(info.can_undo, Message::UndoTrash),
            ),
            separator(),
            item(
                "Copy image",
                "Ctrl+C",
                false,
                when(image, Message::CopyImage),
            ),
            item(
                "Copy path",
                "Ctrl+Shift+C",
                false,
                when(file, Message::CopyPath),
            ),
            separator(),
            item("Quit", "Q", false, Some(Message::Quit)),
        ],
        Menu::View => vec![
            item("Zoom in", "+", false, when(image, Message::ZoomIn)),
            item("Zoom out", "-", false, when(image, Message::ZoomOut)),
            item(
                "Fit to window",
                "F",
                image && info.fit,
                when(image, Message::Fit),
            ),
            item("Actual size", "1", false, when(image, Message::ActualSize)),
            item(
                "Keep zoom between images",
                "K",
                info.keep_zoom,
                Some(Message::ToggleKeepZoom),
            ),
            separator(),
            item(
                "Fullscreen",
                "F11",
                info.fullscreen,
                Some(Message::ToggleFullscreen),
            ),
            item(
                "Image info",
                "I",
                info.panels.info,
                Some(Message::ToggleInfo),
            ),
            item(
                "Photo details",
                "E",
                info.panels.details,
                Some(Message::ToggleDetails),
            ),
            item(
                "Thumbnails",
                "B",
                info.panels.thumbnails,
                Some(Message::ToggleThumbnails),
            ),
            item("Menu and toolbar", "T", true, Some(Message::ToggleBars)),
        ],
        Menu::Image => vec![
            item("Next image", "→", false, when(browse, Message::Next)),
            item(
                "Previous image",
                "←",
                false,
                when(browse, Message::Previous),
            ),
            item("First image", "Home", false, when(browse, Message::First)),
            item("Last image", "End", false, when(browse, Message::Last)),
            item(
                "Slideshow",
                "S",
                info.slideshow,
                when(browse || info.slideshow, Message::ToggleSlideshow),
            ),
            separator(),
            item(
                "Rotate right",
                "R",
                false,
                when(image, Message::Turn(Turn::RIGHT)),
            ),
            item(
                "Rotate left",
                "Shift+R",
                false,
                when(image, Message::Turn(Turn::LEFT)),
            ),
            item(
                "Flip horizontally",
                "X",
                false,
                when(image, Message::Turn(Turn::FLIP_HORIZONTAL)),
            ),
            item(
                "Flip vertically",
                "Y",
                false,
                when(image, Message::Turn(Turn::FLIP_VERTICAL)),
            ),
            separator(),
            item(
                "Pause animation",
                "Space",
                info.playback.as_ref().is_some_and(|p| p.paused),
                when(animated, Message::TogglePause),
            ),
            item("Next frame", ".", false, when(animated, Message::NextFrame)),
            item(
                "Previous frame",
                ",",
                false,
                when(animated, Message::PreviousFrame),
            ),
        ],
        Menu::Sort => {
            let mut items: Vec<View<'_>> = SortKey::ALL
                .iter()
                .map(|key| {
                    item(
                        key.label(),
                        "",
                        *key == info.order.key,
                        Some(Message::SetSort(*key)),
                    )
                })
                .collect();
            items.extend([
                separator(),
                item(
                    "Descending",
                    "",
                    info.order.descending,
                    Some(Message::ToggleDescending),
                ),
            ]);
            items
        }
        Menu::Output => {
            let mut items: Vec<View<'_>> = info
                .outputs
                .iter()
                .map(|mode| {
                    item(
                        mode.label(),
                        "",
                        *mode == info.output,
                        Some(Message::SetOutput(*mode)),
                    )
                })
                .collect();
            items.extend([
                separator(),
                item(
                    "Next output mode",
                    "H",
                    false,
                    when(info.outputs.len() > 1, Message::CycleOutput),
                ),
                item("Brighter", "]", false, when(hdr, Message::Brighter)),
                item("Dimmer", "[", false, when(hdr, Message::Dimmer)),
            ]);
            items
        }
    }
}

fn toolbar(info: &Info, width: f32) -> View<'_> {
    let image = info.zoom.is_some();
    let browse = info.count > 1;
    let when = |enabled: bool, message: Message| enabled.then_some(message);
    let zoom = info
        .zoom
        .map(|z| format!("{:.0}%", z * 100.0))
        .unwrap_or_else(|| "–".into());
    let mut items = row![
        action("‹", when(browse, Message::Previous), false),
        readout(
            format!("{} / {}", info.position, info.count),
            POSITION_WIDTH
        ),
        action("›", when(browse, Message::Next), false),
        space().width(12),
        action("−", when(image, Message::ZoomOut), false),
        readout(zoom, ZOOM_WIDTH),
        action("+", when(image, Message::ZoomIn), false),
        action("Fit", when(image, Message::Fit), image && info.fit),
        action("1:1", when(image, Message::ActualSize), false),
    ]
    .spacing(4)
    .align_y(Center);
    if let Some(playback) = &info.playback
        && width >= 700.0
    {
        items = items
            .push(space().width(12)._boxed())
            .push(action("‹", Some(Message::PreviousFrame), false))
            .push(readout(
                match playback.count {
                    Some(count) => format!("{} / {count}", playback.frame),
                    None => format!("{} / –", playback.frame),
                },
                POSITION_WIDTH,
            ))
            .push(action("›", Some(Message::NextFrame), false))
            .push(fixed_action(
                if playback.paused { "Play" } else { "Pause" },
                Some(Message::TogglePause),
                playback.paused,
                PLAY_WIDTH,
            ));
    }
    items = items.push(space().width(Fill)._boxed());
    if width >= 960.0 && info.output != OutputMode::Sdr {
        items = items
            .push(
                slider(
                    MIN_WHITE_NITS..=MAX_WHITE_NITS,
                    info.white_nits,
                    Message::SetWhite,
                )
                .step(1.0f32)
                .width(140)
                ._boxed(),
            )
            .push(readout(format!("{:.0} nits", info.white_nits), NITS_WIDTH));
    }
    if width >= 480.0 {
        items = items.push(fixed_action(
            info.output.label(),
            when(info.outputs.len() > 1, Message::CycleOutput),
            false,
            OUTPUT_WIDTH,
        ));
    }
    bar(container(items).padding([0, 8])._boxed(), TOOLBAR_HEIGHT)
}

fn bar(content: View<'_>, height: f32) -> View<'_> {
    opaque(
        container(content)
            .width(Fill)
            .height(height)
            .align_y(Center)
            .clip(true)
            .style(|_| container::Style::default().background(BAR_COLOR)),
    )
    .capture_scroll(true)
    ._boxed()
}

fn action(name: &str, message: Option<Message>, active: bool) -> View<'_> {
    button(label(name).wrapping(Wrapping::None))
        .padding([5, 10])
        .on_press_maybe(message)
        .style(button_style(active))
        ._boxed()
}

fn fixed_action(name: &str, message: Option<Message>, active: bool, width: f32) -> View<'_> {
    button(
        label(name)
            .wrapping(Wrapping::None)
            .width(Fill)
            .align_x(Center),
    )
    .width(width)
    .padding([5, 0])
    .on_press_maybe(message)
    .style(button_style(active))
    ._boxed()
}

fn readout<'a>(value: String, width: f32) -> View<'a> {
    text(value)
        .shaping(Shaping::Advanced)
        .wrapping(Wrapping::None)
        .width(width)
        .align_x(Center)
        ._boxed()
}

fn item<'a>(name: &'a str, shortcut: &'a str, checked: bool, message: Option<Message>) -> View<'a> {
    let hint = label(shortcut).color(if message.is_some() {
        MUTED_COLOR
    } else {
        DISABLED_COLOR
    });
    button(row![
        label(if checked { "✓" } else { "" }).width(22),
        label(name).width(Fill),
        hint
    ])
    .width(Fill)
    .padding([5, 8])
    .on_press_maybe(message)
    .style(button_style(false))
    ._boxed()
}

fn separator<'a>() -> View<'a> {
    container(
        container(space().width(Fill).height(1))
            .style(|_| container::Style::default().background(OUTLINE_COLOR)),
    )
    .padding([5, 4])
    ._boxed()
}

fn label(content: &str) -> text::Text<'_, Theme> {
    text(content).shaping(Shaping::Advanced)
}

fn button_style(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let background = match status {
            button::Status::Pressed => Some(PRESSED_COLOR),
            button::Status::Hovered => Some(HOVER_COLOR),
            _ if active => Some(HOVER_COLOR),
            _ => None,
        };
        button::Style {
            background: background.map(Into::into),
            text_color: if matches!(status, button::Status::Disabled) {
                DISABLED_COLOR
            } else {
                TEXT_COLOR
            },
            border: border::rounded(5),
            ..button::Style::default()
        }
    }
}

#[derive(Default)]
pub struct Response {
    pub messages: Vec<Message>,
    pub captured: bool,
    pub redraw: bool,
    pub paste: bool,
    pub copy: Option<String>,
}

#[derive(Clone)]
struct Notifier {
    pending: Arc<AtomicBool>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Notifier {
    fn notify(&self) {
        self.pending.store(true, Ordering::Relaxed);
        (self.wake)();
    }
}

impl shell::Notifier for Notifier {
    fn tick(&self) {
        self.notify();
    }

    fn request_redraw(&self) {
        self.notify();
    }

    fn invalidate_layout(&self) {
        self.notify();
    }
}

pub fn thumb_handle(thumb: Thumb) -> picture::Handle {
    picture::Handle::from_rgba(thumb.width, thumb.height, thumb.rgba)
}

pub struct Ui {
    renderer: Renderer,
    viewport: Viewport,
    cache: Cache,
    chrome: Chrome,
    cursor: mouse::Cursor,
    interaction: mouse::Interaction,
    modifiers: keyboard::Modifiers,
    pending: Arc<AtomicBool>,
    focus: Option<usize>,
}

impl Ui {
    pub fn new(
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        size: (u32, u32),
        scale: f32,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let pending = Arc::new(AtomicBool::new(false));
        let engine = Engine::new(
            adapter,
            device.clone(),
            queue.clone(),
            format,
            None,
            Shell::new(Notifier {
                pending: pending.clone(),
                wake: Arc::new(wake),
            }),
        );
        let settings = Settings {
            text_size: Pixels(TEXT_SIZE),
            line_height: LineHeight::Absolute(Pixels(LINE_HEIGHT)),
            ..Settings::default()
        };
        Self {
            renderer: Renderer::new(engine, settings),
            viewport: viewport(size, scale),
            cache: Cache::new(),
            chrome: Chrome {
                info: None,
                menu: None,
            },
            cursor: mouse::Cursor::Unavailable,
            interaction: mouse::Interaction::None,
            modifiers: keyboard::Modifiers::default(),
            pending,
            focus: None,
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.viewport = viewport((width, height), self.viewport.scale_factor());
    }

    pub fn set_scale(&mut self, scale: f32) {
        let size = self.viewport.physical_size();
        self.viewport = viewport((size.width, size.height), scale);
    }

    pub fn scale(&self) -> f32 {
        self.viewport.scale_factor()
    }

    pub fn set_info(&mut self, info: Info) {
        if !info.panels.bars {
            self.chrome.menu = None;
        }
        self.chrome.info = Some(info);
    }

    pub fn toggle_menu(&mut self, menu: Menu) {
        self.chrome.menu = (self.chrome.menu != Some(menu)).then_some(menu);
    }

    pub fn hover_menu(&mut self, menu: Menu) {
        if self.chrome.menu.is_some() {
            self.chrome.menu = Some(menu);
        }
    }

    pub fn close_menu(&mut self) -> bool {
        self.chrome.menu.take().is_some()
    }

    pub fn focus_rename(&mut self, selected: usize) {
        self.focus = Some(selected);
    }

    pub fn insets(&self, panels: &Panels) -> (f32, f32) {
        let scale = self.viewport.scale_factor();
        let height = |visible: bool, height: f32| if visible { height } else { 0.0 };
        let top = height(panels.bars, MENU_BAR_HEIGHT);
        let bottom = height(panels.bars, TOOLBAR_HEIGHT) + height(panels.thumbnails, STRIP_HEIGHT);
        ((top * scale).round(), (bottom * scale).round())
    }

    pub fn thumbnail_capacity(&self) -> usize {
        let width = self.viewport.logical_size().width - 2.0 * STRIP_PADDING + THUMB_GAP;
        ((width / (THUMB_CELL + THUMB_GAP)).floor() as usize).max(1)
    }

    pub fn interaction(&self) -> mouse::Interaction {
        self.interaction
    }

    pub fn tick(&mut self) -> bool {
        let pending = self.pending.swap(false, Ordering::Relaxed);
        if pending {
            self.renderer.tick();
        }
        pending
    }

    pub fn cursor_moved(&mut self, x: f64, y: f64) -> Response {
        let scale = f64::from(self.viewport.scale_factor());
        let position = Point::new((x / scale) as f32, (y / scale) as f32);
        self.cursor = mouse::Cursor::Available(position);
        self.process(mouse::Event::CursorMoved { position })
    }

    pub fn cursor_left(&mut self) -> Response {
        self.cursor = mouse::Cursor::Unavailable;
        self.process(mouse::Event::CursorLeft)
    }

    pub fn left_button(&mut self, pressed: bool) -> Response {
        self.process(if pressed {
            mouse::Event::ButtonPressed(mouse::Button::Left)
        } else {
            mouse::Event::ButtonReleased(mouse::Button::Left)
        })
    }

    pub fn scroll(&mut self, delta: mouse::ScrollDelta) -> Response {
        self.process(mouse::Event::WheelScrolled { delta })
    }

    pub fn set_modifiers(&mut self, modifiers: keyboard::Modifiers) -> Response {
        self.modifiers = modifiers;
        self.run(
            Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)),
            false,
        )
    }

    pub fn key(&mut self, key: keyboard::Key, typed: Option<&str>, repeat: bool) -> Response {
        let physical_key =
            keyboard::key::Physical::Unidentified(keyboard::key::NativeCode::Unidentified);
        let event = keyboard::Event::KeyPressed {
            modified_key: key.clone(),
            key,
            physical_key,
            location: keyboard::Location::Standard,
            modifiers: self.modifiers,
            text: typed.map(Into::into),
            repeat,
        };
        self.run(Event::Keyboard(event), false)
    }

    pub fn paste(&mut self, content: String) -> Response {
        let content = Arc::new(clipboard::Content::Text(content));
        self.run(Event::Clipboard(clipboard::Event::Read(Ok(content))), false)
    }

    fn process(&mut self, event: mouse::Event) -> Response {
        let was_over = self.interaction != mouse::Interaction::None;
        let mut response = self.run(Event::Mouse(event), false);
        response.redraw |= was_over || self.interaction != mouse::Interaction::None;
        response
    }

    pub fn draw(&mut self, target: &wgpu::TextureView, format: wgpu::TextureFormat) -> Response {
        let response = self.run(
            Event::Window(window::Event::RedrawRequested(Instant::now())),
            true,
        );
        self.renderer.present(None, format, target, &self.viewport);
        response
    }

    fn run(&mut self, event: Event, draw: bool) -> Response {
        self.renderer.hint(self.viewport.scale());
        let size = self.viewport.logical_size();
        let mut interface = UserInterface::build(
            self.chrome.view(size.width),
            size,
            std::mem::take(&mut self.cache),
            &mut self.renderer,
        );
        if let Some(selected) = self.focus.take() {
            interface.operate(
                &self.renderer,
                &mut focusable::focus::<()>(RENAME_INPUT.into()),
            );
            let position = |index: usize| Position { line: 0, index };
            interface.operate(
                &self.renderer,
                &mut input::select_range::<()>(
                    RENAME_INPUT.into(),
                    position(0),
                    position(selected),
                ),
            );
        }
        let mut bus = Bus::new();
        let (state, statuses) = interface.update(
            &window::Headless,
            &Waker::noop(),
            &[event],
            self.cursor,
            &mut self.renderer,
            &mut bus,
        );
        let mut response = Response::default();
        match state {
            State::Outdated => response.redraw = true,
            State::Updated {
                mouse_interaction,
                redraw_request,
                clipboard,
                ..
            } => {
                self.interaction = mouse_interaction;
                response.redraw = redraw_request == window::RedrawRequest::NextFrame;
                response.paste = clipboard.reads.contains(&clipboard::Kind::Text);
                if let Some(clipboard::Content::Text(content)) = clipboard.write {
                    response.copy = Some(content);
                }
            }
        }
        if draw {
            interface.draw(
                &mut self.renderer,
                &Theme::Dark,
                &Style {
                    text_color: TEXT_COLOR,
                },
                self.cursor,
            );
        }
        self.cache = interface.into_cache();
        response.messages = bus.into_iter().collect();
        response.captured = statuses.contains(&event::Status::Captured);
        response
    }
}

fn viewport((width, height): (u32, u32), scale: f32) -> Viewport {
    Viewport::with_physical_size(
        Size::new(width, height),
        Scale {
            window: scale,
            application: 1.0,
        },
    )
}

#[cfg(test)]
mod tests;
