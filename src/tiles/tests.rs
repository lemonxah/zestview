use super::*;
use crate::decode::Cancel;
use crate::pyramid::Pyramid;

struct Flat;

impl TileSource for Flat {
    fn size(&self) -> (f64, f64) {
        (5000.0, 3000.0)
    }
    fn levels(&self) -> RangeInclusive<i32> {
        0..=2
    }
    fn render(&self, _key: TileKey) -> Option<Tile> {
        None
    }
    fn byte_len(&self) -> usize {
        0
    }
}

#[test]
fn no_tiles_while_the_overview_is_sharp_enough() {
    assert!(visible_tiles(&Flat, 0.25, 0.25, [0.0, 0.0, 1.0, 1.0]).is_empty());
    assert!(!visible_tiles(&Flat, 0.25, 0.3, [0.0, 0.0, 1.0, 1.0]).is_empty());
}

#[test]
fn level_has_at_least_screen_resolution() {
    for (zoom, level) in [(0.3, 1), (0.5, 1), (0.6, 0), (1.0, 0), (8.0, 0)] {
        let keys = visible_tiles(&Flat, 0.25, zoom, [0.0, 0.0, 0.01, 0.01]);
        assert_eq!(keys, [TileKey { level, x: 0, y: 0 }], "{zoom}");
    }
}

#[test]
fn only_visible_tiles_are_listed() {
    let keys = visible_tiles(&Flat, 0.25, 1.0, [0.3, 0.4, 0.5, 0.6]);
    assert!(keys.iter().all(|k| (1..=2).contains(&k.x) && k.y == 1));
    assert_eq!(keys.len(), 2);
    assert_eq!(
        visible_tiles(&Flat, 0.25, 1.0, [0.0, 0.0, 1.0, 1.0]).len(),
        15
    );
}

#[test]
fn tile_rects_cover_the_image_without_gaps() {
    let size = (5000.0, 3000.0);
    let mut edge = 0.0;
    for x in 0..5 {
        let tile = tile_rect(size, TileKey { level: 0, x, y: 0 });
        assert_eq!(tile.rect[0], edge);
        edge = tile.rect[2];
    }
    assert_eq!(edge, 1.0);
    let last = tile_rect(
        size,
        TileKey {
            level: 0,
            x: 4,
            y: 2,
        },
    );
    assert_eq!(last.size, (904, 952));
    let odd = tile_rect(
        size,
        TileKey {
            level: 3,
            x: 0,
            y: 0,
        },
    );
    assert_eq!(odd.size, (625, 375));
}

#[test]
fn pyramid_tiles_contain_the_right_pixels() {
    let (width, height) = (9000u32, 40u32);
    let samples = (0..height)
        .flat_map(|y| (0..width).flat_map(move |x| [(x / 100) as u8, y as u8, 0, 255]))
        .collect();
    let full = Arc::new(Pixels::from_u8(width, height, samples));
    assert!(Pyramid::needed(width, height, 32768));
    let pyramid: Arc<dyn TileSource> =
        Arc::new(Pyramid::build(full, &Signal::SRGB, &Cancel::default()).unwrap());
    let loader = TileLoader::new(|| {});
    let key = TileKey {
        level: 0,
        x: 8,
        y: 0,
    };
    loader.request(7, &pyramid, &[key]);
    let finished = loader.recv();
    assert_eq!((finished.image, finished.key), (7, key));
    let tile = finished.tile.unwrap();
    assert_eq!(tile.pixels.dimensions(), (9000 - 8192 + 2, 42));
    let bytes = tile.pixels.bytes();
    let row = (9000 - 8192 + 2) * 4;
    assert_eq!(bytes[row..row + 2], [81, 0]);
    assert_eq!(bytes[bytes.len() - 4..], [89, 39, 0, 255]);
}

#[test]
fn cancelled_pyramid_stops() {
    let cancel = Cancel::default();
    cancel.cancel();
    let full = Arc::new(Pixels::from_u8(1, 1, vec![0; 4]));
    assert!(matches!(
        Pyramid::build(full, &Signal::SRGB, &cancel),
        Err(crate::decode::DecodeError::Cancelled)
    ));
}
