use super::*;
use exif::Field;
use exif::experimental::Writer;

pub fn tiff(fields: &[(Tag, Value)]) -> Vec<u8> {
    let fields: Vec<Field> = fields
        .iter()
        .map(|(tag, value)| Field {
            tag: *tag,
            ifd_num: In::PRIMARY,
            value: value.clone(),
        })
        .collect();
    let mut writer = Writer::new();
    fields.iter().for_each(|field| writer.push_field(field));
    let mut out = std::io::Cursor::new(Vec::new());
    writer.write(&mut out, false).unwrap();
    out.into_inner()
}

fn ascii(text: &str) -> Value {
    Value::Ascii(vec![text.as_bytes().to_vec()])
}

fn rational(parts: &[(u32, u32)]) -> Value {
    Value::Rational(
        parts
            .iter()
            .map(|(num, denom)| exif::Rational {
                num: *num,
                denom: *denom,
            })
            .collect(),
    )
}

#[test]
fn common_fields_are_formatted() {
    let data = tiff(&[
        (Tag::Make, ascii("NIKON CORPORATION")),
        (Tag::Model, ascii("NIKON D750")),
        (Tag::ExposureTime, rational(&[(1, 250)])),
        (Tag::FNumber, rational(&[(28, 10)])),
        (Tag::PhotographicSensitivity, Value::Short(vec![400])),
        (Tag::FocalLength, rational(&[(350, 10)])),
        (Tag::DateTimeOriginal, ascii("2026:03:04 05:06:07")),
        (Tag::GPSLatitude, rational(&[(33, 1), (30, 1), (0, 1)])),
        (Tag::GPSLatitudeRef, ascii("S")),
        (Tag::GPSLongitude, rational(&[(18, 1), (15, 1), (36, 1)])),
        (Tag::GPSLongitudeRef, ascii("E")),
    ]);
    let expected = [
        ("Camera", "NIKON D750"),
        ("Exposure", "1/250 s"),
        ("Aperture", "f/2.8"),
        ("ISO", "400"),
        ("Focal length", "35 mm"),
        ("Taken", "2026-03-04 05:06:07"),
        ("Location", "-33.50000, 18.26000"),
    ]
    .map(|(name, value)| (name.to_string(), value.to_string()));
    assert_eq!(from_tiff(&data), expected);
}

#[test]
fn numbers_are_trimmed() {
    assert_eq!(trimmed(8.0, 1), "8");
    assert_eq!(trimmed(1.8, 1), "1.8");
    assert_eq!(trimmed(100.0, 0), "100");
    assert_eq!(exposure(2.0).as_deref(), Some("2 s"));
    assert_eq!(exposure(0.0), None);
}

#[test]
fn garbage_gives_no_fields() {
    assert!(from_tiff(b"II*\0garbage").is_empty());
    assert!(from_container(b"").is_empty());
}

#[test]
fn apple_headroom_reads_the_maker_note() {
    let mut notes = APPLE_NOTES.to_vec();
    notes.extend([0, 2]);
    for (tag, offset) in [(33u16, 44u32), (48, 52)] {
        notes.extend(tag.to_be_bytes());
        notes.extend(10u16.to_be_bytes());
        notes.extend(1u32.to_be_bytes());
        notes.extend(offset.to_be_bytes());
    }
    notes.resize(44, 0);
    for value in [1i32, 1, 1, 100] {
        notes.extend(value.to_be_bytes());
    }
    let data = tiff(&[(Tag::MakerNote, Value::Undefined(notes, 0))]);
    let headroom = apple_headroom(&data).unwrap();
    assert!((headroom - 2.3f32.exp2()).abs() < 0.01, "{headroom}");
}
