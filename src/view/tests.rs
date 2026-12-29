use super::*;

const AREA: Area = Area {
    window: (1000.0, 700.0),
    top: 60.0,
    bottom: 40.0,
};
const IMAGE: (f32, f32) = (4000.0, 2000.0);

fn screen(view: &View, point: (f32, f32)) -> (f32, f32) {
    let placement = view.placement(&AREA, IMAGE);
    let (x, y) = (point.0 - 0.5, point.1 - 0.5);
    let clip = [0, 1].map(|axis| {
        placement.matrix[0][axis] * x + placement.matrix[1][axis] * y + placement.offset[axis]
    });
    (
        (clip[0] + 1.0) / 2.0 * AREA.window.0,
        (1.0 - clip[1]) / 2.0 * AREA.window.1,
    )
}

fn near(a: (f32, f32), b: (f32, f32)) {
    assert!(
        (a.0 - b.0).abs() < 1.01 && (a.1 - b.1).abs() < 1.01,
        "{a:?} {b:?}"
    );
}

#[test]
fn fit_fills_the_free_area_and_never_enlarges() {
    let view = View::default();
    assert_eq!(view.effective_zoom(&AREA, IMAGE), 0.25);
    assert_eq!(view.effective_zoom(&AREA, (10.0, 10.0)), 1.0);
    near(screen(&view, (0.0, 0.0)), (0.0, 110.0));
    near(screen(&view, (1.0, 1.0)), (1000.0, 610.0));
}

#[test]
fn zoom_keeps_the_point_under_the_cursor() {
    let mut view = View::default();
    let before = screen(&view, (0.3, 0.6));
    view.zoom_at(5.0, before, &AREA, IMAGE);
    near(screen(&view, (0.3, 0.6)), before);
    assert_eq!(view.zoom, 1.25);
}

#[test]
fn zoom_ignores_bad_factors_and_has_limits() {
    let mut view = View::default();
    view.zoom_at(f32::NAN, (0.0, 0.0), &AREA, IMAGE);
    assert!(view.fit);
    view.zoom_at(1e9, (0.0, 0.0), &AREA, IMAGE);
    assert_eq!(view.zoom, MAX_ZOOM);
    view.zoom_at(1e-9, (0.0, 0.0), &AREA, IMAGE);
    assert_eq!(view.zoom, MIN_ZOOM);
}

#[test]
fn panning_stops_at_the_edges() {
    let mut view = View::default();
    view.set_actual_size();
    view.pan((1e6, -1e6), &AREA, IMAGE);
    near(screen(&view, (0.0, 1.0)), (0.0, 660.0));
    let mut small = View::default();
    small.pan((1e6, 1e6), &AREA, (100.0, 100.0));
    assert_eq!(small.offset, (450.0, 250.0));
}

#[test]
fn turning_right_moves_the_top_left_corner_to_the_top_right() {
    let mut view = View::default();
    view.turn(Turn::RIGHT);
    let (left, top) = screen(&view, (0.0, 1.0));
    let (right, _) = screen(&view, (0.0, 0.0));
    near((left, top), (350.0, 60.0));
    near((right, top), (650.0, 60.0));
}

#[test]
fn turns_combine() {
    let turned = Turn::default()
        .then(Turn::RIGHT)
        .then(Turn::RIGHT)
        .then(Turn::RIGHT);
    assert_eq!(turned, Turn::LEFT);
    assert_eq!(turned.then(Turn::RIGHT), Turn::default());
    assert_eq!(
        Turn::RIGHT.then(Turn::FLIP_HORIZONTAL).orientation(),
        Orientation::Rotate90FlipH
    );
    assert_eq!(
        Turn::FLIP_HORIZONTAL
            .then(Turn::FLIP_VERTICAL)
            .orientation(),
        Orientation::Rotate180
    );
    assert_eq!(turned.undo(turned.apply((3.0, 5.0))), (3.0, 5.0));
}

#[test]
fn turning_keeps_the_point_in_the_middle() {
    let mut view = View::default();
    view.set_actual_size();
    view.pan((300.0, -120.0), &AREA, IMAGE);
    let center = AREA.center();
    let image_point = |view: &View| {
        let v = view.placement(&AREA, IMAGE).visible;
        ((v[0] + v[2]) / 2.0, (v[1] + v[3]) / 2.0)
    };
    let before = image_point(&view);
    near(screen(&view, before), center);
    view.turn(Turn::RIGHT);
    near(screen(&view, before), center);
}

#[test]
fn visible_part_matches_the_zoom() {
    let mut view = View::default();
    assert_eq!(view.placement(&AREA, IMAGE).visible, [0.0, 0.0, 1.0, 1.0]);
    view.set_actual_size();
    let visible = view.placement(&AREA, IMAGE).visible;
    assert_eq!(visible, [0.375, 0.35, 0.625, 0.65]);
}
