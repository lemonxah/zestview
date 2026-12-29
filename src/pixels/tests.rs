use super::*;
use crate::color::{Primaries, Transfer};

fn numbered(width: u32, height: u32) -> Pixels {
    let samples = (0..width * height)
        .flat_map(|i| [i as u8, 0, 0, 255])
        .collect();
    Pixels::from_u8(width, height, samples)
}

fn reds(pixels: &Pixels) -> Vec<u8> {
    pixels.bytes().chunks(4).map(|px| px[0]).collect()
}

#[test]
fn orientation_matches_the_image_crate() {
    let source = numbered(3, 2);
    for exif in 1..=8 {
        let orientation = Orientation::from_exif(exif).unwrap();
        let mut expected = DynamicImage::ImageRgba8(
            image::RgbaImage::from_raw(3, 2, source.bytes().to_vec()).unwrap(),
        );
        expected.apply_orientation(orientation);
        let actual = source.clone().oriented(orientation);
        assert_eq!(actual, Pixels::from_image(expected), "{orientation:?}");
    }
}

#[test]
fn crop_repeats_the_edges() {
    let source = numbered(3, 3);
    assert_eq!(
        reds(&source.crop(-1, -1, 3, 3)),
        [0, 0, 1, 0, 0, 1, 3, 3, 4]
    );
    assert_eq!(reds(&source.crop(1, 1, 3, 3)), [4, 5, 5, 7, 8, 8, 7, 8, 8]);
}

#[test]
fn halving_averages_light_not_codes() {
    let source = Pixels::from_u8(2, 1, vec![255, 255, 255, 255, 0, 0, 0, 255]);
    let half = source.halved(&Signal::SRGB);
    assert_eq!(half.dimensions(), (1, 1));
    let Samples::F16(samples) = half.samples() else {
        panic!()
    };
    assert_eq!(samples[0].to_f32(), 0.5);
}

#[test]
fn halving_ignores_hidden_colour() {
    let source = Pixels::from_u8(2, 1, vec![255, 255, 255, 255, 0, 0, 0, 0]);
    let half = source.halved(&Signal::SRGB);
    assert_eq!(
        &half.to_srgb8(&Signal::WORKING, 1.0)[..],
        [255, 255, 255, 128]
    );
}

#[test]
fn odd_sizes_keep_the_last_column() {
    let half = numbered(5, 3).halved(&Signal::LINEAR);
    assert_eq!(half.dimensions(), (3, 2));
}

#[test]
fn srgb8_is_an_exact_round_trip() {
    let samples: Vec<u8> = (0..=255u8).flat_map(|v| [v, 255 - v, v / 2, 255]).collect();
    let pixels = Pixels::from_u8(256, 1, samples.clone());
    assert_eq!(pixels.to_srgb8(&Signal::SRGB, 1.0), samples);
}

#[test]
fn display_p3_red_clips_to_srgb_red() {
    let signal = Signal::new(Transfer::Srgb, Primaries::DisplayP3);
    let pixels = Pixels::from_u8(1, 1, vec![255, 0, 0, 255]);
    assert_eq!(pixels.to_srgb8(&signal, 1.0), [255, 0, 0, 255]);
    let gray = Pixels::from_u8(1, 1, vec![128, 128, 128, 255]);
    assert_eq!(gray.to_srgb8(&signal, 1.0), [128, 128, 128, 255]);
}

#[test]
fn thumbnails_fit_the_limit_and_keep_flat_colour() {
    let pixels = Pixels::from_u8(300, 100, [10, 200, 90, 255].repeat(30_000));
    let (width, height, data) = pixels.scaled_srgb8(&Signal::SRGB, 1.0, 64);
    assert_eq!((width, height), (64, 21));
    assert!(data.chunks(4).all(|px| px == [10, 200, 90, 255]));
}
