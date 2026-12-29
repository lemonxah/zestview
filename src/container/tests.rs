use super::*;

fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u32 + 8).to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(body);
    out
}

fn infe(id: u16, kind: &[u8; 4]) -> Vec<u8> {
    let mut body = vec![2, 0, 0, 0];
    body.extend(id.to_be_bytes());
    body.extend([0, 0]);
    body.extend(kind);
    body.push(0);
    boxed(b"infe", &body)
}

fn heif(method: u8) -> Vec<u8> {
    let payload = b"tone map";
    let mut iinf = vec![0, 0, 0, 0, 0, 3];
    iinf.extend(infe(1, b"av01"));
    iinf.extend(infe(2, b"av01"));
    iinf.extend(infe(3, b"tmap"));
    let mut iref = vec![0, 0, 0, 0];
    iref.extend(boxed(b"dimg", &[0, 3, 0, 2, 0, 1, 0, 2]));
    let mut meta = vec![0, 0, 0, 0];
    meta.extend(boxed(b"iinf", &iinf));
    meta.extend(boxed(b"iref", &iref));
    meta.extend(boxed(b"idat", payload));
    let mut iloc = vec![1, 0, 0, 0, 0x44, 0, 0, 1, 0, 3, 0, method, 0, 0, 0, 1];
    let tail = |offset: u32| {
        let mut out = offset.to_be_bytes().to_vec();
        out.extend((payload.len() as u32).to_be_bytes());
        out
    };
    iloc.extend(tail(0));
    let ftyp = boxed(b"ftyp", b"avif");
    if method == 0 {
        let start = ftyp.len() + 8 + meta.len() + 8 + iloc.len() + 8;
        let at = iloc.len() - 8;
        iloc.truncate(at);
        iloc.extend(tail(start as u32));
    }
    meta.extend(boxed(b"iloc", &iloc));
    let mut file = ftyp;
    file.extend(boxed(b"meta", &meta));
    file.extend(boxed(b"mdat", payload));
    file
}

#[test]
fn tone_map_items_are_found_in_the_file_and_in_idat() {
    for method in [0, 1] {
        let map = isobmff::tone_map(&heif(method)).unwrap();
        assert_eq!(map.payload, b"tone map");
        assert_eq!(map.gain_item, 2);
    }
}

#[test]
fn truncated_heif_does_not_panic() {
    let file = heif(0);
    for len in 0..file.len() {
        let _ = isobmff::tone_map(&file[..len]);
    }
}

fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0xff, marker];
    out.extend((body.len() as u16 + 2).to_be_bytes());
    out.extend(body);
    out
}

fn image(segments: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0xff, 0xd8];
    segments.iter().for_each(|s| out.extend(s));
    out.extend(segment(0xda, &[0]));
    out.extend([1, 2, 0xff, 0x00, 3, 0xff, 0xd0, 4, 0xff, 0xd9]);
    out
}

#[test]
fn jpeg_segments_and_embedded_images() {
    let icc = |index: u8, data: &[u8]| {
        let mut body = b"ICC_PROFILE\0".to_vec();
        body.extend([index, 2]);
        body.extend(data);
        segment(0xe2, &body)
    };
    let mut hidden = b"Exif\0\0".to_vec();
    hidden.extend([0xff, 0xd8, 0xff, 0xd9]);
    let primary = image(&[icc(2, b"cd"), icc(1, b"ab"), segment(0xe1, &hidden)]);
    let mut xmp = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    xmp.extend(b"<x/>");
    let second = image(&[segment(0xe1, &xmp)]);
    let mut file = primary.clone();
    file.extend([0, 0, 0xff, 0xd8, 0xff]);
    file.extend(&second);
    let parsed = jpeg::Jpeg::parse(&file).unwrap();
    assert_eq!(parsed.len, primary.len());
    assert_eq!(parsed.icc().unwrap(), b"abcd");
    assert_eq!(parsed.exif().unwrap(), &hidden[6..]);
    let embedded: Vec<_> = jpeg::embedded(&file[parsed.len..]).collect();
    assert_eq!(embedded.len(), 1);
    assert_eq!(embedded[0].xmp(), Some("<x/>"));
    assert_eq!(embedded[0].bytes, second);
}

#[test]
fn png_header_reads_cicp_and_frame_count() {
    let chunk = |kind: &[u8; 4], body: &[u8]| {
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend(kind);
        out.extend(body);
        out.extend([0; 4]);
        out
    };
    let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
    file.extend(chunk(b"cICP", &[9, 16, 0, 1]));
    file.extend(chunk(b"acTL", &[0, 0, 0, 7, 0, 0, 0, 0]));
    file.extend(chunk(b"IDAT", &[]));
    let header = png::header(&file);
    assert_eq!(header.cicp, Some([9, 16, 0, 1]));
    assert_eq!(header.frames, Some(7));
    assert_eq!(png::header(b"GIF89a"), png::Header::default());
}

#[test]
fn embedded_images_are_searched_a_limited_number_of_times() {
    let data = [0xff, 0xe0, 0, 5, 0xff, 0xd8, 0xff].repeat(1 << 18);
    let start = std::time::Instant::now();
    assert_eq!(jpeg::embedded(&data).count(), 0);
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
}
