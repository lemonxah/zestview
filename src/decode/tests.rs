use std::path::PathBuf;

use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder, Rgb32FImage, RgbImage, RgbaImage};
use moxcms::ColorProfile;

use super::*;
use crate::color::{Primaries, Transfer};
use crate::tiles::TileKey;

const QUAD: [[u8; 3]; 4] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [200, 100, 50]];

struct Files(tempfile::TempDir);

impl Files {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn put(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.0.path().join(name);
        std::fs::write(&path, data).unwrap();
        path
    }

    fn decode(&self, name: &str, data: &[u8]) -> Result<Decoded, DecodeError> {
        decode(&self.put(name, data), &Context::new(8192))
    }
}

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/decode/fixtures")
        .join(name);
    std::fs::read(path).unwrap()
}

fn srgb(decoded: &Decoded, x: u32, y: u32) -> [u8; 4] {
    let (pixels, signal) = decoded.pixels();
    let (width, _) = pixels.dimensions();
    let at = (y * width + x) as usize * 4;
    let rgba = pixels.to_srgb8(signal, decoded.peak);
    [rgba[at], rgba[at + 1], rgba[at + 2], rgba[at + 3]]
}

fn near(actual: [u8; 4], expected: [u8; 4], tolerance: u8) {
    let close = actual
        .iter()
        .zip(expected)
        .all(|(a, b)| a.abs_diff(b) <= tolerance);
    assert!(close, "{actual:?} {expected:?}");
}

fn quad_image() -> RgbImage {
    RgbImage::from_fn(16, 16, |x, y| {
        image::Rgb(QUAD[(x / 8 + y / 8 * 2) as usize])
    })
}

fn check_quad(decoded: &Decoded, tolerance: u8) {
    assert_eq!((decoded.width, decoded.height), (16, 16));
    for (i, [r, g, b]) in QUAD.into_iter().enumerate() {
        let (x, y) = (i as u32 % 2 * 8 + 4, i as u32 / 2 * 8 + 4);
        near(srgb(decoded, x, y), [r, g, b, 255], tolerance);
    }
}

fn encode_jpeg(image: &RgbImage, profile: Option<Vec<u8>>) -> Vec<u8> {
    let mut data = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut data, 100);
    if let Some(profile) = profile {
        encoder.set_icc_profile(profile).unwrap();
    }
    encoder
        .write_image(
            image,
            image.width(),
            image.height(),
            ExtendedColorType::Rgb8,
        )
        .unwrap();
    data
}

fn frames(decoded: &Decoded) -> Vec<[u8; 4]> {
    let Content::Animation(animation) = &decoded.content else {
        panic!("not an animation");
    };
    let mut reader = open_frames(animation).unwrap();
    let mut colors = Vec::new();
    for pass in 0..2 {
        colors.clear();
        while let Some(frame) = reader.next_frame() {
            let frame = frame.unwrap();
            assert_eq!(frame.delay, Duration::from_millis(200), "pass {pass}");
            let rgba = frame.pixels.to_srgb8(&decoded.signal, 1.0);
            colors.push([rgba[0], rgba[1], rgba[2], rgba[3]]);
        }
        reader.rewind().unwrap();
    }
    colors
}

fn check_three(decoded: &Decoded, tolerance: u8) {
    let colors = frames(decoded);
    assert_eq!(colors.len(), 3);
    near(colors[0], [255, 0, 0, 255], tolerance);
    near(colors[1], [0, 255, 0, 255], tolerance);
    near(colors[2], [0, 0, 255, 255], tolerance);
}

#[test]
fn common_formats_keep_their_colours() {
    let files = Files::new();
    for name in ["a.png", "a.bmp", "a.tiff", "a.webp", "a.qoi", "a.tga"] {
        let path = files.0.path().join(name);
        quad_image().save(&path).unwrap();
        check_quad(&decode(&path, &Context::new(8192)).unwrap(), 0);
    }
    check_quad(
        &files
            .decode("a.jpg", &encode_jpeg(&quad_image(), None))
            .unwrap(),
        3,
    );
}

#[test]
fn fixtures_keep_their_colours() {
    let files = Files::new();
    check_quad(&files.decode("a.jxl", &fixture("quad.jxl")).unwrap(), 0);
    check_quad(&files.decode("a.jp2", &fixture("quad.jp2")).unwrap(), 0);
}

#[test]
fn the_content_decides_when_the_extension_is_wrong() {
    let files = Files::new();
    let jxl = files.decode("wrong.png", &fixture("quad.jxl")).unwrap();
    assert_eq!(jxl.format, "JXL");
    let avif = files.decode("wrong.jpg", &fixture("pq.avif")).unwrap();
    assert!(avif.signal.transfer.is_hdr());
}

#[test]
fn hdr_avif_keeps_its_signal() {
    let decoded = Files::new().decode("a.avif", &fixture("pq.avif")).unwrap();
    assert_eq!(decoded.signal, Signal::new(Transfer::Pq, Primaries::Bt2020));
    let (pixels, _) = decoded.pixels();
    let code = f32::from(pixels.view().codes(0).0[0]) / 65535.0;
    assert!((code - 0.580_689).abs() < 0.001, "{code}");
}

#[test]
fn icc_profiles_are_applied() {
    let files = Files::new();
    let image = RgbImage::from_pixel(16, 16, image::Rgb([234, 51, 35]));
    let profile = ColorProfile::new_display_p3().encode().unwrap();
    let decoded = files
        .decode("p3.jpg", &encode_jpeg(&image, Some(profile.clone())))
        .unwrap();
    assert_eq!(decoded.signal.primaries, Primaries::DisplayP3);
    near(srgb(&decoded, 8, 8), [255, 0, 0, 255], 4);
    let mut png = Vec::new();
    let mut encoder = PngEncoder::new(&mut png);
    encoder.set_icc_profile(profile).unwrap();
    encoder
        .write_image(&image, 16, 16, ExtendedColorType::Rgb8)
        .unwrap();
    let decoded = files.decode("p3.png", &png).unwrap();
    near(srgb(&decoded, 8, 8), [255, 0, 0, 255], 2);
}

fn chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut data = (body.len() as u32).to_be_bytes().to_vec();
    data.extend(kind);
    data.extend(body);
    let mut crc = u32::MAX;
    for byte in kind.iter().chain(body) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 * (crc & 1));
        }
    }
    data.extend((!crc).to_be_bytes());
    data
}

fn with_png_chunk(png: &[u8], kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let after_header = 8 + 25;
    let mut data = png[..after_header].to_vec();
    data.extend(chunk(kind, body));
    data.extend(&png[after_header..]);
    data
}

#[test]
fn png_cicp_marks_hdr() {
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(
            &RgbImage::from_pixel(16, 16, image::Rgb([148; 3])),
            16,
            16,
            ExtendedColorType::Rgb8,
        )
        .unwrap();
    let decoded = Files::new()
        .decode("hdr.png", &with_png_chunk(&png, b"cICP", &[9, 16, 0, 1]))
        .unwrap();
    assert_eq!(decoded.signal, Signal::new(Transfer::Pq, Primaries::Bt2020));
    near(srgb(&decoded, 0, 0), [255, 255, 255, 255], 3);
}

#[test]
fn float_images_are_linear_and_report_their_peak() {
    let files = Files::new();
    let path = files.0.path().join("a.exr");
    Rgb32FImage::from_pixel(16, 16, image::Rgb([4.0, 4.0, 4.0]))
        .save(&path)
        .unwrap();
    let decoded = decode(&path, &Context::new(8192)).unwrap();
    assert_eq!(decoded.signal, Signal::LINEAR);
    assert!((3.9..4.2).contains(&decoded.peak), "{}", decoded.peak);
}

#[test]
fn jpeg_gain_maps_are_found() {
    let xmp = concat!(
        "http://ns.adobe.com/xap/1.0/\0",
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">",
        "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">",
        "<rdf:Description xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\"",
        " hdrgm:Version=\"1.0\" hdrgm:GainMapMax=\"2\" hdrgm:HDRCapacityMax=\"2\"/>",
        "</rdf:RDF></x:xmpmeta>",
    );
    let map = encode_jpeg(&RgbImage::from_pixel(8, 8, image::Rgb([255; 3])), None);
    let mut file = encode_jpeg(&quad_image(), None);
    file.extend(&map[..2]);
    file.extend([0xff, 0xe1]);
    file.extend((xmp.len() as u16 + 2).to_be_bytes());
    file.extend(xmp.as_bytes());
    file.extend(&map[2..]);
    let decoded = Files::new().decode("ultra.jpg", &file).unwrap();
    let gain = decoded.gain().expect("a gain map");
    assert_eq!(gain.pixels.dimensions(), (8, 8));
    assert_eq!(gain.params.max, [2.0; 3]);
    check_quad(&decoded, 3);
}

#[test]
fn animations_are_streamed() {
    let files = Files::new();
    let mut gif = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut gif);
        for color in [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]] {
            let frame = RgbaImage::from_pixel(16, 16, image::Rgba(color));
            let delay = image::Delay::from_numer_denom_ms(200, 1);
            encoder
                .encode_frame(image::Frame::from_parts(frame, 0, 0, delay))
                .unwrap();
        }
    }
    let gif = files.decode("a.gif", &gif).unwrap();
    assert!(matches!(&gif.content, Content::Animation(a) if a.count == Some(3)));
    check_three(&gif, 0);
    check_three(&files.decode("a.jxl", &fixture("three.jxl")).unwrap(), 0);
    check_three(&files.decode("a.avif", &fixture("three.avif")).unwrap(), 4);
}

#[test]
fn one_frame_gif_is_a_still() {
    let mut data = Vec::new();
    GifEncoder::new(&mut data)
        .encode_frame(image::Frame::new(RgbaImage::new(4, 4)))
        .unwrap();
    let decoded = Files::new().decode("a.gif", &data).unwrap();
    assert!(matches!(decoded.content, Content::Still(_)));
}

struct PsdOptions<'a> {
    mode: u16,
    depth: u16,
    channels: &'a [&'a [u8]],
    packed: bool,
    transparent: bool,
}

fn psd(options: PsdOptions<'_>) -> Vec<u8> {
    let mut data = b"8BPS\0\x01\0\0\0\0\0\0".to_vec();
    data.extend((options.channels.len() as u16).to_be_bytes());
    data.extend(1u32.to_be_bytes());
    data.extend(2u32.to_be_bytes());
    data.extend(options.depth.to_be_bytes());
    data.extend(options.mode.to_be_bytes());
    data.extend([0; 8]);
    if options.transparent {
        data.extend(6u32.to_be_bytes());
        data.extend(2u32.to_be_bytes());
        data.extend((-1i16).to_be_bytes());
    } else {
        data.extend([0; 4]);
    }
    data.extend(u16::from(options.packed).to_be_bytes());
    if options.packed {
        for channel in options.channels {
            data.extend((channel.len() as u16 + 1).to_be_bytes());
        }
        for channel in options.channels {
            data.push(channel.len() as u8 - 1);
            data.extend(*channel);
        }
    } else {
        data.extend(options.channels.concat());
    }
    data
}

#[test]
fn psd_modes() {
    let files = Files::new();
    let decode = |options| files.decode("a.psd", &psd(options)).unwrap();
    for packed in [false, true] {
        let rgb = decode(PsdOptions {
            mode: 3,
            depth: 8,
            channels: &[&[10, 200], &[20, 100], &[30, 50]],
            packed,
            transparent: false,
        });
        assert_eq!(srgb(&rgb, 0, 0), [10, 20, 30, 255]);
        assert_eq!(srgb(&rgb, 1, 0), [200, 100, 50, 255]);
    }
    let alpha = decode(PsdOptions {
        mode: 3,
        depth: 8,
        channels: &[&[255, 255], &[127, 255], &[127, 255], &[128, 0]],
        packed: false,
        transparent: true,
    });
    near(srgb(&alpha, 0, 0), [255, 0, 0, 128], 1);
    assert_eq!(srgb(&alpha, 1, 0)[3], 0);
    let gray = decode(PsdOptions {
        mode: 1,
        depth: 16,
        channels: &[&[0x80, 0x80, 0xff, 0xff]],
        packed: false,
        transparent: false,
    });
    assert_eq!(srgb(&gray, 0, 0), [128, 128, 128, 255]);
    let cmyk = decode(PsdOptions {
        mode: 4,
        depth: 8,
        channels: &[&[255, 0], &[255, 255], &[255, 255], &[255, 255]],
        packed: false,
        transparent: false,
    });
    assert_eq!(srgb(&cmyk, 0, 0), [255, 255, 255, 255]);
    assert_eq!(srgb(&cmyk, 1, 0), [0, 255, 255, 255]);
    let bitmap = decode(PsdOptions {
        mode: 0,
        depth: 1,
        channels: &[&[0b0100_0000]],
        packed: false,
        transparent: false,
    });
    assert_eq!(srgb(&bitmap, 0, 0), [255, 255, 255, 255]);
    assert_eq!(srgb(&bitmap, 1, 0), [0, 0, 0, 255]);
    let lab = decode(PsdOptions {
        mode: 9,
        depth: 8,
        channels: &[&[255, 0], &[128, 128], &[128, 128]],
        packed: false,
        transparent: false,
    });
    near(srgb(&lab, 0, 0), [255, 255, 255, 255], 1);
    near(srgb(&lab, 1, 0), [0, 0, 0, 255], 1);
}

#[test]
fn svg_tiles_are_sharp_at_every_level() {
    let svg = concat!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='100' height='50'>",
        "<rect width='50' height='50' fill='#f00'/>",
        "<rect x='50' width='50' height='50' fill='#00f' fill-opacity='0.5'/></svg>",
    );
    let decoded = Files::new().decode("a.svg", svg.as_bytes()).unwrap();
    assert_eq!((decoded.width, decoded.height), (100, 50));
    let Content::Still(still) = &decoded.content else {
        panic!("not a still");
    };
    assert_eq!(still.base.dimensions(), (2048, 1024));
    let detail = still.detail.as_ref().unwrap();
    let tile = detail
        .render(TileKey {
            level: -6,
            x: 3,
            y: 0,
        })
        .unwrap();
    let rgba = tile.pixels.to_srgb8(&tile.signal, 1.0);
    let row = 1026 * 4 * 500;
    let pixel = |x: usize| &rgba[row + x * 4..row + x * 4 + 4];
    let edge = 3200 - 3 * 1024 + 1;
    assert_eq!(pixel(edge - 1), [255, 0, 0, 255]);
    assert_eq!(pixel(edge), [0, 0, 255, 128]);
}

#[test]
fn large_images_get_a_pyramid() {
    let files = Files::new();
    let path = files.0.path().join("wide.png");
    RgbImage::from_pixel(9000, 20, image::Rgb([1, 128, 254]))
        .save(&path)
        .unwrap();
    let decoded = decode(&path, &Context::new(16384)).unwrap();
    let Content::Still(still) = &decoded.content else {
        panic!("not a still");
    };
    assert!(still.detail.is_some());
    assert_eq!(still.base.dimensions(), (2250, 5));
    let base = still.base.to_srgb8(&still.base_signal, 1.0);
    assert_eq!(base[..4], [1, 128, 254, 255]);
    assert_eq!(srgb(&decoded, 8999, 19), [1, 128, 254, 255]);
}

#[test]
fn broken_and_cancelled_files_give_errors() {
    let files = Files::new();
    let fixtures = ["quad.jxl", "quad.jp2", "pq.avif", "three.avif"].map(|name| {
        let extension = name.split_once('.').unwrap().1;
        (extension, fixture(name))
    });
    let jpeg = encode_jpeg(&quad_image(), None);
    for (extension, data) in fixtures
        .iter()
        .map(|(e, d)| (*e, d))
        .chain([("jpg", &jpeg)])
    {
        for cut in [0, 1, 12, data.len() / 4, data.len() / 2] {
            let name = format!("cut.{extension}");
            let _ = files.decode(&name, &data[..cut]);
        }
        assert!(files.decode("a.png", &data[..1]).is_err());
    }
    let path = files.put("a.jpg", &jpeg);
    let context = Context::new(8192);
    context.cancel.cancel();
    assert!(matches!(
        decode(&path, &context),
        Err(DecodeError::Cancelled)
    ));
    let mut context = Context::new(8192);
    context.max_alloc = 100;
    assert!(matches!(
        decode(&path, &context),
        Err(DecodeError::TooLarge { .. })
    ));
    let missing = decode(&files.0.path().join("missing.png"), &Context::new(8192));
    assert!(matches!(missing, Err(DecodeError::Io(_))));
}

#[test]
fn a_cut_off_jpeg_shows_the_part_that_is_there() {
    let image = RgbImage::from_fn(256, 256, |x, y| image::Rgb([200, x as u8, y as u8]));
    let data = encode_jpeg(&image, None);
    let cut = &data[..data.len() / 2];
    let decoded = Files::new().decode("cut.jpg", cut).unwrap();
    assert_eq!((decoded.width, decoded.height), (256, 256));
    near(srgb(&decoded, 100, 20), [200, 100, 20, 255], 3);
}

fn huge_apng(side: u32) -> Vec<u8> {
    let sides = [side.to_be_bytes(), side.to_be_bytes()].concat();
    let header = [sides.as_slice(), &[8, 6, 0, 0, 0]].concat();
    let control = [&[0; 4], sides.as_slice(), &[0; 8], &[0, 1, 0, 10, 0, 0]].concat();
    [
        b"\x89PNG\r\n\x1a\n".to_vec(),
        chunk(b"IHDR", &header),
        chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]),
        chunk(b"fcTL", &control),
        chunk(b"IDAT", &[0x78, 0x9c, 0x63, 0, 0]),
        chunk(b"IEND", &[]),
    ]
    .concat()
}

fn huge_gif(side: u16) -> Vec<u8> {
    let mut data = Vec::new();
    let mut encoder = gif::Encoder::new(&mut data, side, side, &[0, 0, 0, 255, 255, 255]).unwrap();
    for _ in 0..3 {
        let frame = gif::Frame {
            width: 1,
            height: 1,
            buffer: vec![1].into(),
            ..Default::default()
        };
        encoder.write_frame(&frame).unwrap();
    }
    drop(encoder);
    data
}

fn huge_j2k(side: u32) -> Vec<u8> {
    let mut data = vec![0xff, 0x4f, 0xff, 0x51, 0, 41, 0, 0];
    for value in [side, side, 0, 0, side, side, 0, 0] {
        data.extend(value.to_be_bytes());
    }
    data.extend([0, 1, 7, 1, 1]);
    data.extend([0xff, 0x52, 0, 12, 0, 0, 0, 1, 0, 0, 4, 4, 0, 1]);
    data.extend([0xff, 0x5c, 0, 4, 0x40, 0x40]);
    data.extend([0xff, 0x90, 0, 10, 0, 0, 0, 0, 0, 0, 0, 1, 0xff, 0x93]);
    data.extend([0; 16]);
    data.extend([0xff, 0xd9]);
    data
}

#[test]
fn small_files_with_huge_dimensions_are_refused() {
    let files = Files::new();
    let mut context = Context::new(8192);
    context.max_alloc = 1 << 30;
    for (name, data) in [
        ("huge.png", huge_apng(8_000_000)),
        ("huge.gif", huge_gif(u16::MAX)),
        ("huge.j2k", huge_j2k(1 << 30)),
    ] {
        let result = decode(&files.put(name, &data), &context);
        assert!(
            matches!(result, Err(DecodeError::TooLarge { .. })),
            "{name}: {:?}",
            result.err()
        );
    }
}

#[test]
fn svg_links_only_read_files() {
    let files = Files::new();
    let picture = RgbImage::from_pixel(10, 10, image::Rgb([0, 200, 0]));
    let link = files.0.path().join("green.png");
    picture.save(&link).unwrap();
    let svg = |href: &str| {
        format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>\
             <image href='{href}' width='10' height='10'/></svg>"
        )
    };
    let small = |name: &str, href: &str| {
        decode(&files.put(name, svg(href).as_bytes()), &Context::new(64)).unwrap()
    };
    let linked = small("a.svg", "green.png");
    near(srgb(&linked, 32, 32), [0, 200, 0, 255], 1);
    let device = small("b.svg", "/dev/zero");
    assert_eq!(srgb(&device, 32, 32)[3], 0);
}

#[test]
fn deeply_nested_svgs_do_not_overflow_the_stack() {
    let files = Files::new();
    for (depth, accepted) in [(200, true), (1000, false), (100_000, false)] {
        let text = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'>\
             {}<rect width='5' height='5'/>{}</svg>",
            "<svg width='9' height='9'>".repeat(depth),
            "</svg>".repeat(depth)
        );
        let path = files.put("nested.svg", text.as_bytes());
        let decoded = std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(move || decode(&path, &Context::new(64)).is_ok())
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(decoded, accepted, "{depth}");
    }
}

#[test]
fn huge_svgs_need_few_tiles() {
    let files = Files::new();
    for side in ["1e6", "1e7", "1e8"] {
        let text = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='{side}' height='{side}'>\
             <rect width='10' height='10'/></svg>"
        );
        let decoded = files.decode("big.svg", text.as_bytes()).unwrap();
        let Content::Still(still) = &decoded.content else {
            panic!("not a still");
        };
        let source = still.detail.as_ref().unwrap();
        let side = f64::from(decoded.width);
        let density = f64::from(still.base.dimensions().0) / side;
        for zoom in [2160.0 / side, 5000.0 / side, 1e6 / side] {
            let part = (3840.0 / (side * zoom)).min(1.0) as f32;
            let tiles =
                crate::tiles::visible_tiles(source.as_ref(), density, zoom, [0.0, 0.0, part, part]);
            assert!(tiles.len() <= 100, "{side} {zoom}: {}", tiles.len());
        }
    }
}
