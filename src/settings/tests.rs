use super::*;

#[test]
fn settings_survive_a_round_trip() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("new/config.toml");
    assert_eq!(Settings::load(&path).unwrap(), Settings::default());
    let settings = Settings {
        output: Some(OutputMode::Pq),
        white_nits: 300.0,
        peak_nits: Some(800.0),
        sort: SortKey::Date,
        descending: true,
        show_thumbnails: true,
        ..Settings::default()
    };
    settings.save(&path).unwrap();
    assert_eq!(Settings::load(&path).unwrap(), settings);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn missing_unknown_and_extreme_values_are_accepted() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("config.toml");
    fs::write(
        &path,
        "white_nits = 5\npeak_nits = 1e9\nslideshow_seconds = nan\nother = 1\nsort = \"size\"\n",
    )
    .unwrap();
    let settings = Settings::load(&path).unwrap();
    assert_eq!(settings.white_nits, MIN_WHITE_NITS);
    assert_eq!(settings.peak_nits, Some(MAX_PEAK_NITS));
    assert_eq!(settings.slideshow_seconds, 5.0);
    assert_eq!(settings.sort, SortKey::Size);
    fs::write(&path, "white_nits = [").unwrap();
    assert!(Settings::load(&path).is_err());
}
