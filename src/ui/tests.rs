use std::thread;
use std::time::Duration;

use super::*;
use crate::render::tests::{SDR, Stage};

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 800;

type Pixel = [f32; 4];

fn info() -> Info {
    Info {
        image: "a.png   [1/9]\n16 × 16   PNG   Rgb8   SDR sRGB\n1.0 KB   100%".into(),
        system: "Vulkan · adapter   output SDR".into(),
        notice: None,
        position: 1,
        count: 9,
        zoom: Some(1.0),
        fit: false,
        keep_zoom: false,
        playback: Some(Playback {
            frame: 1,
            count: Some(9),
            paused: false,
        }),
        slideshow: false,
        output: OutputMode::ScRgb,
        outputs: vec![OutputMode::ScRgb, OutputMode::Pq, OutputMode::Sdr],
        white_nits: 203.0,
        fullscreen: false,
        order: Order::default(),
        details: vec![("Camera".into(), "Zest One".into())],
        panels: Panels {
            info: true,
            details: true,
            thumbnails: true,
            bars: true,
        },
        thumbnails: (0..9)
            .map(|index| ThumbCell { index, image: None })
            .collect(),
        toast: None,
        rename: None,
        can_undo: false,
    }
}

fn draw(stage: &mut Stage, info: Info) -> Vec<Pixel> {
    stage.renderer.ui.set_info(info);
    stage.draw(None);
    stage.draw(None)
}

#[derive(Clone, Copy, Debug)]
struct Region {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

fn region(left: f32, top: f32, right: f32, bottom: f32) -> Region {
    Region {
        left,
        top,
        right,
        bottom,
    }
}

fn assert_changes_stay_inside(before: &[Pixel], after: &[Pixel], allowed: &[Region], name: &str) {
    let mut changed = 0;
    for (index, (a, b)) in before.iter().zip(after).enumerate() {
        if a == b {
            continue;
        }
        changed += 1;
        let (x, y) = (
            (index % WIDTH as usize) as f32,
            (index / WIDTH as usize) as f32,
        );
        let inside = allowed
            .iter()
            .any(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom);
        assert!(inside, "{name}: {x},{y} changed outside {allowed:?}");
    }
    assert!(changed > 0, "{name}: nothing changed");
}

struct Toolbar {
    top: f32,
    position: (f32, f32),
    zoom: (f32, f32),
    frame: (f32, f32),
    play: (f32, f32),
    nits: (f32, f32),
}

fn click_targets(stage: &mut Stage, message: &Message) -> Option<(f32, f32)> {
    let y = f64::from(HEIGHT) - 22.0;
    let mut found: Option<(f32, f32)> = None;
    for x in 0..WIDTH {
        let ui = &mut stage.renderer.ui;
        ui.cursor_moved(f64::from(x) + 0.5, y);
        ui.left_button(true);
        let hit = ui.left_button(false).messages.contains(message);
        if hit {
            let left = found.map_or(x as f32, |(left, _)| left);
            found = Some((left, x as f32 + 1.0));
        }
    }
    stage.renderer.ui.cursor_left();
    found
}

fn toolbar_layout(stage: &mut Stage, info: Info) -> Toolbar {
    stage.renderer.ui.set_info(info);
    stage.draw(None);
    let mut at = |message: Message| click_targets(stage, &message).expect("a button");
    let (previous, next) = (at(Message::Previous), at(Message::Next));
    let (out, zoom_in) = (at(Message::ZoomOut), at(Message::ZoomIn));
    let (back, forward) = (at(Message::PreviousFrame), at(Message::NextFrame));
    let play = at(Message::TogglePause);
    let output = at(Message::CycleOutput);
    Toolbar {
        top: HEIGHT as f32 - TOOLBAR_HEIGHT,
        position: (previous.1, next.0),
        zoom: (out.1, zoom_in.0),
        frame: (back.1, forward.0),
        play,
        nits: (output.0 - 260.0, output.0),
    }
}

#[test]
fn changing_values_do_not_move_anything_else() {
    let Some(mut stage) = Stage::new((WIDTH, HEIGHT), SDR) else {
        return;
    };
    let browsing = |position| Info {
        position,
        count: 99_999,
        ..info()
    };
    let bar = toolbar_layout(&mut stage, browsing(5000));
    let bottom = HEIGHT as f32;
    let slot = |(left, right): (f32, f32)| region(left - 1.0, bar.top, right + 1.0, bottom);
    let strip = region(0.0, bar.top - STRIP_HEIGHT, WIDTH as f32, bar.top);

    let base = draw(&mut stage, browsing(1));
    let last = draw(&mut stage, browsing(99_999));
    assert_changes_stay_inside(&base, &last, &[slot(bar.position), strip], "position");

    let small = draw(
        &mut stage,
        Info {
            zoom: Some(0.01),
            ..info()
        },
    );
    let large = draw(
        &mut stage,
        Info {
            zoom: Some(64.0),
            ..info()
        },
    );
    assert_changes_stay_inside(&small, &large, &[slot(bar.zoom)], "zoom");

    let playback = |frame, count, paused| Info {
        playback: Some(Playback {
            frame,
            count,
            paused,
        }),
        ..info()
    };
    let playing = draw(&mut stage, playback(1, None, false));
    let paused = draw(&mut stage, playback(12_345, Some(99_999), true));
    let allowed = [slot(bar.frame), slot(bar.play)];
    assert_changes_stay_inside(&playing, &paused, &allowed, "playback");

    let dim = draw(
        &mut stage,
        Info {
            white_nits: 80.0,
            ..info()
        },
    );
    let bright = draw(
        &mut stage,
        Info {
            white_nits: 1000.0,
            ..info()
        },
    );
    assert_changes_stay_inside(&dim, &bright, &[slot(bar.nits)], "white level");
}

#[test]
fn overlays_do_not_move_anything_else() {
    let Some(mut stage) = Stage::new((WIDTH, HEIGHT), SDR) else {
        return;
    };
    let base = draw(&mut stage, info());
    let content = region(
        0.0,
        MENU_BAR_HEIGHT,
        WIDTH as f32,
        HEIGHT as f32 - TOOLBAR_HEIGHT - STRIP_HEIGHT,
    );
    let toast = Info {
        toast: Some("Moved a.png to the trash. Ctrl+Z restores it.".into()),
        ..info()
    };
    let drawn = draw(&mut stage, toast);
    let band = Region {
        top: content.bottom - 80.0,
        ..content
    };
    assert_changes_stay_inside(&base, &drawn, &[band], "toast");

    let mut hidden = info();
    hidden.panels.details = false;
    let drawn = draw(&mut stage, hidden);
    let side = Region {
        left: WIDTH as f32 - DETAILS_WIDTH - 10.0,
        ..content
    };
    assert_changes_stay_inside(&base, &drawn, &[side], "details");

    let renaming = |error: Option<&str>| Info {
        rename: Some(Rename {
            name: "a.png".into(),
            error: error.map(Into::into),
        }),
        ..info()
    };
    let before = draw(&mut stage, renaming(None));
    let after = draw(
        &mut stage,
        renaming(Some("a file with the name b.png exists already")),
    );
    let middle = region(430.0, 380.0, 850.0, 440.0);
    assert_changes_stay_inside(&before, &after, &[middle], "rename error");
}

#[test]
fn every_menu_opens_with_its_items_inside_the_window() {
    let Some(mut stage) = Stage::new((900, 600), SDR) else {
        return;
    };
    for (index, menu) in Menu::ALL.into_iter().enumerate() {
        let ui = &mut stage.renderer.ui;
        ui.set_info(info());
        ui.close_menu();
        let x = (index as f64 + 0.5) * f64::from(MENU_TITLE_WIDTH);
        ui.cursor_moved(x, 16.0);
        ui.left_button(true);
        let response = ui.left_button(false);
        assert_eq!(response.messages, [Message::ToggleMenu(menu)]);
        ui.toggle_menu(menu);
        let mut clicked = 0;
        for y in (40..590).step_by(10) {
            ui.cursor_moved(x + 20.0, f64::from(y));
            ui.left_button(true);
            clicked += ui.left_button(false).messages.len();
        }
        assert!(clicked >= 4, "{menu:?}: {clicked}");
        ui.cursor_left();
    }
}

#[test]
fn renaming_replaces_the_selected_stem() {
    let Some(mut stage) = Stage::new((WIDTH, HEIGHT), SDR) else {
        return;
    };
    let named = |name: &str| Info {
        rename: Some(Rename {
            name: name.into(),
            error: None,
        }),
        ..info()
    };
    let ui = &mut stage.renderer.ui;
    ui.set_info(named("photo.png"));
    ui.focus_rename("photo".len());
    let character = |c: &str| keyboard::Key::Character(c.into());
    let typed = ui.key(character("n"), Some("n"), false);
    assert_eq!(typed.messages, [Message::RenameInput("n.png".into())]);
    ui.set_info(named("n.png"));
    let typed = ui.key(character("é"), Some("é"), false);
    assert_eq!(typed.messages, [Message::RenameInput("né.png".into())]);
    ui.set_info(named("né.png"));
    let back = ui.key(
        keyboard::Key::Named(keyboard::key::Named::Backspace),
        None,
        false,
    );
    assert_eq!(back.messages, [Message::RenameInput("n.png".into())]);
    ui.set_info(named("n.png"));
    ui.set_modifiers(keyboard::Modifiers::CTRL);
    assert!(ui.key(character("v"), None, false).paste);
    ui.set_modifiers(keyboard::Modifiers::empty());
    let pasted = ui.paste("ew".into());
    assert_eq!(pasted.messages, [Message::RenameInput("new.png".into())]);
    ui.set_info(named("new.png"));
    let enter = keyboard::Key::Named(keyboard::key::Named::Enter);
    assert_eq!(
        ui.key(enter, Some("\r"), false).messages,
        [Message::RenameSubmit]
    );
}

#[test]
fn thumbnails_keep_their_colour_and_are_clickable() {
    let Some(mut stage) = Stage::new((WIDTH, HEIGHT), SDR) else {
        return;
    };
    let thumb = Thumb {
        width: 100,
        height: 100,
        rgba: [40, 160, 220, 255].repeat(100 * 100),
    };
    let handle = thumb_handle(thumb);
    let shown = || {
        let mut info = info();
        info.thumbnails[4].image = Some(handle.clone());
        info
    };
    let y = HEIGHT as f32 - TOOLBAR_HEIGHT - STRIP_HEIGHT / 2.0;
    let at = (y as u32 * WIDTH + WIDTH / 2) as usize;
    let mut color = [0.0; 4];
    for _ in 0..200 {
        stage.renderer.ui.tick();
        color = draw(&mut stage, shown())[at];
        if color[2] > 200.0 {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    for (actual, expected) in color.iter().zip([40.0, 160.0, 220.0]) {
        assert!((actual - expected).abs() <= 1.0, "{color:?}");
    }
    let ui = &mut stage.renderer.ui;
    ui.cursor_moved(f64::from(WIDTH) / 2.0, f64::from(y));
    ui.left_button(true);
    assert_eq!(ui.left_button(false).messages, [Message::GoTo(4)]);
    let capacity = ui.thumbnail_capacity() as f32;
    let used = capacity * (THUMB_CELL + THUMB_GAP) - THUMB_GAP;
    assert!(used <= WIDTH as f32 && used + THUMB_CELL + THUMB_GAP > WIDTH as f32 - 16.0);
}
