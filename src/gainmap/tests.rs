use super::*;

fn iso(flags: u8, values: &[(i32, u32)]) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 0, flags];
    for (numerator, denominator) in values {
        data.extend(numerator.to_be_bytes());
        data.extend(denominator.to_be_bytes());
    }
    data
}

const SINGLE: [(i32, u32); 7] = [(0, 1), (3, 1), (-1, 2), (5, 2), (2, 1), (1, 64), (1, 32)];

#[test]
fn iso_metadata_with_one_channel() {
    let params = Params::from_iso(&iso(0x40, &SINGLE)).unwrap();
    assert_eq!(params.base_headroom, 0.0);
    assert_eq!(params.alternate_headroom, 3.0);
    assert_eq!(params.min, [-0.5; 3]);
    assert_eq!(params.max, [2.5; 3]);
    assert_eq!(params.gamma, [2.0; 3]);
    assert_eq!(params.base_offset, [1.0 / 64.0; 3]);
    assert_eq!(params.alternate_offset, [1.0 / 32.0; 3]);
    assert!(params.use_base_space);
}

#[test]
fn iso_metadata_with_three_channels() {
    let mut values = SINGLE[..2].to_vec();
    for max in 1..=3 {
        values.extend([(0, 1), (max, 1), (1, 1), (0, 1), (0, 1)]);
    }
    let params = Params::from_iso(&iso(0x80, &values)).unwrap();
    assert_eq!(params.max, [1.0, 2.0, 3.0]);
    assert!(!params.use_base_space);
}

#[test]
fn broken_iso_metadata_is_rejected() {
    let data = iso(0, &SINGLE);
    assert!(Params::from_iso(&data[..data.len() - 1]).is_none());
    assert!(Params::from_iso(&[0, 1, 0, 1, 0]).is_none());
    let mut values = SINGLE;
    values[1].1 = 0;
    assert!(Params::from_iso(&iso(0, &values)).is_none());
}

fn xmp(attributes: &str, body: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="{RDF}"><rdf:Description xmlns:hdrgm="{ADOBE}" hdrgm:Version="1.0" {attributes}>{body}</rdf:Description></rdf:RDF></x:xmpmeta>"#
    )
}

#[test]
fn xmp_attributes_and_sequences() {
    let params = Params::from_xmp(&xmp(
        r#"hdrgm:HDRCapacityMin="0.5" hdrgm:HDRCapacityMax="3" hdrgm:Gamma="1.5""#,
        "<hdrgm:GainMapMax><rdf:Seq><rdf:li>1</rdf:li><rdf:li>2</rdf:li><rdf:li>3</rdf:li></rdf:Seq></hdrgm:GainMapMax>",
    ))
    .unwrap();
    assert_eq!(params.max, [1.0, 2.0, 3.0]);
    assert_eq!(params.gamma, [1.5; 3]);
    assert_eq!(params.base_offset, [1.0 / 64.0; 3]);
    assert_eq!(
        (params.base_headroom, params.alternate_headroom),
        (0.5, 3.0)
    );
}

#[test]
fn xmp_with_an_hdr_base_swaps_the_renditions() {
    let params = Params::from_xmp(&xmp(
        r#"hdrgm:BaseRenditionIsHDR="True" hdrgm:HDRCapacityMax="2" hdrgm:OffsetSDR="0.1" hdrgm:OffsetHDR="0.2""#,
        "",
    ))
    .unwrap();
    assert_eq!(
        (params.base_headroom, params.alternate_headroom),
        (2.0, 0.0)
    );
    assert_eq!(params.base_offset, [0.2; 3]);
    assert_eq!(params.alternate_offset, [0.1; 3]);
}

#[test]
fn xmp_accepts_the_newer_apple_names() {
    let params = Params::from_xmp(&xmp(
        r#"hdrgm:BaseHeadroom="0" hdrgm:AlternateHeadroom="1.7""#,
        "",
    ))
    .unwrap();
    assert_eq!(
        (params.base_headroom, params.alternate_headroom),
        (0.0, 1.7)
    );
}

#[test]
fn unrelated_xmp_is_ignored() {
    assert!(Params::from_xmp("<x/>").is_none());
    assert!(Params::from_xmp("not xml").is_none());
}

#[test]
fn weight_follows_the_display_headroom() {
    let forward = Params::simple(3.0);
    assert_eq!(forward.weight(0.0), 0.0);
    assert_eq!(forward.weight(1.5), 0.5);
    assert_eq!(forward.weight(f32::INFINITY), 1.0);
    assert_eq!(forward.peak(0.0), 1.0);
    assert_eq!(forward.peak(1.0), 8.0);
    let backward = Params {
        base_headroom: 2.0,
        alternate_headroom: 0.0,
        ..Params::simple(2.0)
    };
    assert_eq!(backward.weight(0.0), -1.0);
    assert_eq!(backward.peak(-1.0), 1.0);
    assert_eq!(backward.weight(2.0), 0.0);
    assert_eq!(backward.peak(0.0), 4.0);
}

#[test]
fn apple_maps_become_log_gains() {
    let pixels = Pixels::from_u8(
        3,
        1,
        vec![0, 0, 0, 255, 188, 188, 188, 255, 255, 255, 255, 255],
    );
    let map = GainMap::apple(pixels, 4.0).unwrap();
    let Samples::U16(codes) = map.pixels.samples() else {
        panic!()
    };
    assert_eq!(codes[0], 0);
    assert_eq!(codes[8], 65535);
    let gain = (f32::from(codes[4]) / 65535.0 * map.params.max[0]).exp2();
    assert!((gain - (1.0 + 3.0 * srgb_to_linear(188.0 / 255.0))).abs() < 0.01);
    assert!(GainMap::apple(Pixels::from_u8(1, 1, vec![0; 4]), 1.0).is_none());
}
