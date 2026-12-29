use super::*;

fn close(a: [f32; 3], b: [f32; 3], tolerance: f32) {
    for (a, b) in a.iter().zip(b) {
        assert!((a - b).abs() <= tolerance, "{a} != {b}");
    }
}

#[test]
fn sdr_content_is_never_tone_mapped() {
    for value in [0.0, 0.5, 0.8, 0.95, 1.0] {
        assert_eq!(tone_map([value; 3], 1.0, 1.0), [value; 3]);
    }
}

#[test]
fn hdr_tone_map_keeps_highlights_apart_and_reaches_white() {
    let peak = 1000.0 / REFERENCE_WHITE_NITS;
    let at = |nits: f32| tone_map([nits / REFERENCE_WHITE_NITS; 3], peak, 1.0)[0];
    close([at(1000.0); 3], [1.0; 3], 0.002);
    let steps: Vec<f32> = [100.0, 203.0, 300.0, 400.0, 600.0, 800.0, 1000.0]
        .map(at)
        .into();
    for pair in steps.windows(2) {
        let codes = [linear_to_srgb(pair[0]), linear_to_srgb(pair[1])].map(|v| v * 255.0);
        assert!(codes[1] - codes[0] >= 2.0, "{codes:?}");
    }
    close([at(10.0); 3], [10.0 / REFERENCE_WHITE_NITS; 3], 1e-6);
}

#[test]
fn pq_round_trip() {
    for nits in [0.1, 1.0, 100.0, 203.0, 1000.0, 4000.0, 10000.0] {
        assert!((pq_to_nits(nits_to_pq(nits)) / nits - 1.0).abs() < 0.003);
    }
}

#[test]
fn hlg_nominal_peak_is_1000_nits() {
    let pixels = Pixels::from_f32(1, 1, &[1.0, 1.0, 1.0, 1.0]);
    let signal = Signal::new(Transfer::Hlg, Primaries::Bt2020);
    let rgba = Linearizer::new(pixels.view(), &signal).premultiplied(pixels.view(), 0);
    close(
        [rgba[0], rgba[1], rgba[2]],
        [1000.0 / REFERENCE_WHITE_NITS; 3],
        0.02,
    );
}

#[test]
fn matrices_keep_white_and_invert() {
    for primaries in [Primaries::Bt709, Primaries::DisplayP3, Primaries::Bt2020] {
        let matrix = primaries.to_bt709();
        close(transform(&matrix, [1.0; 3]), [1.0; 3], 1e-4);
        let there = transform(&matrix, [0.2, 0.5, 0.9]);
        close(transform(&invert(matrix), there), [0.2, 0.5, 0.9], 1e-5);
    }
}

#[test]
fn icc_profiles_map_to_known_signals() {
    let encode = |profile: ColorProfile| Icc::parse(&profile.encode().unwrap()).unwrap();
    assert_eq!(
        encode(ColorProfile::new_srgb()).signal(),
        Some(Signal::SRGB)
    );
    assert_eq!(
        encode(ColorProfile::new_display_p3()).signal(),
        Some(Signal::new(Transfer::Srgb, Primaries::DisplayP3))
    );
    let bt2020 = encode(ColorProfile::new_bt2020()).signal().unwrap();
    assert_eq!(bt2020.primaries, Primaries::Bt2020);
}

#[test]
fn adobe_rgb_uses_its_own_curve_and_matrix() {
    let data = ColorProfile::new_adobe_rgb().encode().unwrap();
    let signal = Icc::parse(&data).unwrap().signal().unwrap();
    let Transfer::Curve(curve) = &signal.transfer else {
        panic!("{signal:?}");
    };
    assert!((curve.eval(0, 0.5) - 0.5f32.powf(563.0 / 256.0)).abs() < 1e-3);
    let green = transform(&signal.primaries.to_bt709(), [0.0, 1.0, 0.0]);
    close(green, [-0.3983, 1.0, -0.0429], 0.01);
}

#[test]
fn gray_profile_applies_its_curve() {
    let data = ColorProfile::new_gray_with_gamma(1.8).encode().unwrap();
    let signal = Icc::parse(&data).unwrap().signal().unwrap();
    assert!((signal.transfer.to_linear(0, 0.5) - 0.5f32.powf(1.8)).abs() < 2e-3);
    assert_eq!(signal.primaries, Primaries::Bt709);
}

#[test]
fn garbage_profile_is_rejected() {
    assert!(Icc::parse(b"not a profile").is_none());
}

#[test]
fn content_peak_ignores_stray_pixels() {
    let mut samples = [0.5, 0.5, 0.5, 1.0f32].repeat(200 * 200);
    samples[0] = 5000.0;
    let pixels = Pixels::from_f32(200, 200, &samples);
    assert_eq!(content_peak(&pixels, &Signal::LINEAR), 1.0);
    for px in samples.as_chunks_mut::<4>().0.iter_mut().take(1000) {
        px.copy_from_slice(&[4.0, 4.0, 4.0, 1.0]);
    }
    let pixels = Pixels::from_f32(200, 200, &samples);
    let peak = content_peak(&pixels, &Signal::LINEAR);
    assert!((3.9..4.2).contains(&peak), "{peak}");
    assert_eq!(content_peak(&pixels, &Signal::SRGB), 1.0);
}
