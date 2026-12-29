use exif::{Exif, In, Reader, SRational, Tag, Value};

use crate::container::Bytes;

pub type Fields = Vec<(String, String)>;

const APPLE_NOTES: &[u8] = b"Apple iOS\0\0\x01MM";

fn reader() -> Reader {
    let mut reader = Reader::new();
    reader.continue_on_error(true);
    reader
}

fn accept(result: Result<Exif, exif::Error>) -> Option<Exif> {
    result
        .or_else(|error| error.distill_partial_result(|_| {}))
        .ok()
}

pub fn from_tiff(data: &[u8]) -> Fields {
    accept(reader().read_raw(data.to_vec()))
        .map(|exif| fields(&exif))
        .unwrap_or_default()
}

pub fn from_container(file: &[u8]) -> Fields {
    let mut cursor = std::io::Cursor::new(file);
    accept(reader().read_from_container(&mut cursor))
        .map(|exif| fields(&exif))
        .unwrap_or_default()
}

fn fields(exif: &Exif) -> Fields {
    let field = |tag: Tag| exif.get_field(tag, In::PRIMARY);
    let text = |tag: Tag| -> Option<String> {
        let value = match &field(tag)?.value {
            Value::Ascii(parts) => parts
                .iter()
                .map(|part| String::from_utf8_lossy(part).trim().to_string())
                .collect::<Vec<_>>()
                .join(" "),
            value => value.display_as(tag).to_string(),
        };
        let value = value.trim_matches('\0').trim().to_string();
        (!value.is_empty()).then_some(value)
    };
    let number = |tag: Tag| -> Option<f64> {
        let value = match &field(tag)?.value {
            Value::Rational(v) => v.first()?.to_f64(),
            Value::SRational(v) => v.first()?.to_f64(),
            value => f64::from(value.get_uint(0)?),
        };
        value.is_finite().then_some(value)
    };
    let mut fields = Fields::new();
    let mut add = |name: &str, value: Option<String>| {
        if let Some(value) = value {
            fields.push((name.into(), value));
        }
    };
    add("Camera", camera(text(Tag::Make), text(Tag::Model)));
    add("Lens", text(Tag::LensModel));
    add("Exposure", number(Tag::ExposureTime).and_then(exposure));
    add(
        "Aperture",
        number(Tag::FNumber)
            .filter(|v| *v > 0.0)
            .map(|v| format!("f/{}", trimmed(v, 1))),
    );
    add(
        "ISO",
        number(Tag::PhotographicSensitivity).map(|v| format!("{v:.0}")),
    );
    add("Focal length", focal_length(&number));
    add(
        "Compensation",
        number(Tag::ExposureBiasValue)
            .filter(|v| *v != 0.0)
            .map(|v| format!("{v:+.1} EV")),
    );
    add(
        "Flash",
        number(Tag::Flash).map(|v| if v as u32 & 1 == 1 { "Fired" } else { "Off" }.into()),
    );
    add(
        "Taken",
        text(Tag::DateTimeOriginal)
            .or_else(|| text(Tag::DateTime))
            .map(|v| date(&v)),
    );
    add("Location", location(exif));
    add(
        "Altitude",
        number(Tag::GPSAltitude).map(|v| {
            let below = number(Tag::GPSAltitudeRef) == Some(1.0);
            format!("{:.0} m", if below { -v } else { v })
        }),
    );
    add("Software", text(Tag::Software));
    add("Artist", text(Tag::Artist));
    add("Copyright", text(Tag::Copyright));
    add("Description", text(Tag::ImageDescription));
    fields
}

pub fn camera(make: Option<String>, model: Option<String>) -> Option<String> {
    match (make, model) {
        (Some(make), Some(model)) => {
            let brand = make.split_whitespace().next().unwrap_or_default();
            if model.to_lowercase().starts_with(&brand.to_lowercase()) {
                Some(model)
            } else {
                Some(format!("{make} {model}"))
            }
        }
        (make, model) => model.or(make),
    }
}

pub fn exposure(seconds: f64) -> Option<String> {
    if !seconds.is_finite() || seconds <= 0.0 {
        None
    } else if seconds < 0.3 {
        Some(format!("1/{:.0} s", 1.0 / seconds))
    } else {
        Some(format!("{} s", trimmed(seconds, 1)))
    }
}

pub fn trimmed(value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').into()
    } else {
        text
    }
}

fn focal_length(number: &impl Fn(Tag) -> Option<f64>) -> Option<String> {
    let length = number(Tag::FocalLength).filter(|v| *v > 0.0)?;
    let text = format!("{} mm", trimmed(length, 1));
    match number(Tag::FocalLengthIn35mmFilm).filter(|v| *v > 0.0) {
        Some(film) if (film - length).abs() >= 1.0 => {
            Some(format!("{text} ({film:.0} mm in 35 mm)"))
        }
        _ => Some(text),
    }
}

pub fn date(value: &str) -> String {
    match value.split_once(' ') {
        Some((day, time)) if day.matches(':').count() == 2 => {
            format!("{} {time}", day.replace(':', "-"))
        }
        _ => value.into(),
    }
}

fn location(exif: &Exif) -> Option<String> {
    let degrees = |tag: Tag, reference: Tag, negative: u8| -> Option<f64> {
        let Value::Rational(parts) = &exif.get_field(tag, In::PRIMARY)?.value else {
            return None;
        };
        let [d, m, s] = parts.get(..3)? else {
            return None;
        };
        let value = d.to_f64() + m.to_f64() / 60.0 + s.to_f64() / 3600.0;
        let flipped = matches!(
            &exif.get_field(reference, In::PRIMARY)?.value,
            Value::Ascii(text) if text.first().and_then(|t| t.first()) == Some(&negative)
        );
        value
            .is_finite()
            .then_some(if flipped { -value } else { value })
    };
    let latitude = degrees(Tag::GPSLatitude, Tag::GPSLatitudeRef, b'S')?;
    let longitude = degrees(Tag::GPSLongitude, Tag::GPSLongitudeRef, b'W')?;
    Some(format!("{latitude:.5}, {longitude:.5}"))
}

pub fn apple_headroom(tiff: &[u8]) -> Option<f32> {
    let exif = accept(reader().read_raw(tiff.to_vec()))?;
    let Value::Undefined(notes, _) = &exif.get_field(Tag::MakerNote, In::PRIMARY)?.value else {
        return None;
    };
    let (mut low, mut high) = (None, None);
    let mut bytes = Bytes::new(notes.strip_prefix(APPLE_NOTES)?);
    for _ in 0..bytes.u16()? {
        let (tag, kind) = (bytes.u16()?, bytes.u16()?);
        let (_, offset) = (bytes.u32()?, bytes.u32()?);
        if kind != 10 || !matches!(tag, 33 | 48) {
            continue;
        }
        let mut value = Bytes::new(notes.get(offset as usize..)?);
        let value = SRational {
            num: value.i32()?,
            denom: value.i32()?,
        }
        .to_f32();
        if tag == 33 {
            low = Some(value);
        } else {
            high = Some(value);
        }
    }
    if low.is_none() && high.is_none() {
        return None;
    }
    let (low, high) = (low.unwrap_or(0.0), high.unwrap_or(0.0));
    let stops = match (low < 1.0, high <= 0.01) {
        (true, true) => -20.0 * high + 1.8,
        (true, false) => -0.101 * high + 1.601,
        (false, true) => -70.0 * high + 3.0,
        (false, false) => -0.303 * high + 2.303,
    };
    Some(stops.max(0.0).exp2()).filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests;
