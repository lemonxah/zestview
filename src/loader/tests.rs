use image::RgbImage;

use super::*;

fn folder(count: u8) -> (tempfile::TempDir, Vec<PathBuf>) {
    let folder = tempfile::tempdir().unwrap();
    let paths = (0..count)
        .map(|i| {
            let path = folder.path().join(format!("{i}.png"));
            RgbImage::from_pixel(100, 100, image::Rgb([i; 3]))
                .save(&path)
                .unwrap();
            path
        })
        .collect();
    (folder, paths)
}

#[test]
fn shown_images_are_cached() {
    let (_folder, paths) = folder(2);
    let mut loader = Loader::with_budget(8192, 1 << 20, || {});
    assert!(loader.show(&paths[0]).is_none());
    let response = loader.wait();
    assert_eq!(response.path, paths[0]);
    assert!(response.result.is_ok());
    assert!(loader.show(&paths[0]).is_some());
    loader.preload(&paths[1..]);
    assert_eq!(loader.wait().path, paths[1]);
    assert!(loader.show(&paths[1]).is_some());
}

#[test]
fn changed_files_are_read_again() {
    let (_folder, paths) = folder(1);
    let mut loader = Loader::with_budget(8192, 1 << 20, || {});
    loader.show(&paths[0]);
    loader.wait();
    RgbImage::new(7, 5).save(&paths[0]).unwrap();
    assert!(loader.show(&paths[0]).is_none());
    let loaded = loader.wait().result.unwrap();
    assert_eq!((loaded.decoded.width, loaded.decoded.height), (7, 5));
}

#[test]
fn the_cache_stays_within_its_budget() {
    let (_folder, paths) = folder(5);
    let mut loader = Loader::with_budget(8192, 100_000, || {});
    for path in &paths {
        loader.show(path);
        loader.wait();
    }
    assert_eq!(loader.cache.len(), 2);
    assert!(loader.cache.contains_key(&paths[4]));
    assert!(loader.cache.contains_key(&paths[3]));
}

#[test]
fn the_last_request_always_gets_an_answer() {
    let (_folder, paths) = folder(8);
    let mut loader = Loader::with_budget(8192, 1 << 20, || {});
    for _ in 0..50 {
        for path in &paths {
            loader.forget(path);
            loader.show(path);
        }
        let last = &paths[7];
        while loader.wait().path != *last {}
        loader.forget(last);
    }
}

#[test]
fn broken_files_report_an_error() {
    let (folder, _) = folder(0);
    let path = folder.path().join("broken.png");
    std::fs::write(&path, b"not an image").unwrap();
    let mut loader = Loader::with_budget(8192, 1 << 20, || {});
    loader.show(&path);
    assert!(loader.wait().result.is_err());
}

#[test]
fn an_image_too_large_to_preload_can_still_be_shown() {
    let (_folder, paths) = folder(1);
    let mut loader = Loader::with_budget(8192, 90_000, || {});
    loader.preload(&paths);
    while !loader.shared.lock().jobs.is_empty() || !loader.shared.lock().running.is_empty() {
        thread::yield_now();
    }
    loader.current = Some(paths[0].clone());
    assert!(loader.wait().result.is_ok());
}
