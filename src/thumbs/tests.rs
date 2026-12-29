use std::time::{Duration, Instant};

use image::RgbImage;

use super::*;

fn wait(thumbs: &mut Thumbs<Thumb>, path: &Path) {
    let start = Instant::now();
    while !thumbs.entries.contains_key(path) {
        thumbs.receive();
        assert!(start.elapsed().as_secs() < 20, "no thumbnail");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn cache_names_follow_the_specification() {
    assert_eq!(
        cache_name("file:///home/jens/photos/me.png"),
        "c6ee772d9e49320e97ec29a7eb5b1697.png"
    );
}

#[test]
fn thumbnails_are_scaled_and_cached_on_disk() {
    let folder = tempfile::tempdir().unwrap();
    let cache = folder.path().join("cache");
    let path = folder.path().join("a.png");
    RgbImage::from_pixel(1000, 500, image::Rgb([10, 200, 30]))
        .save(&path)
        .unwrap();
    let mut thumbs = Thumbs::with_folder(Some(cache.clone()), |t| t, || {});
    thumbs.want(std::slice::from_ref(&path));
    wait(&mut thumbs, &path);
    let thumb = thumbs.get(&path).unwrap();
    assert_eq!((thumb.width, thumb.height), (256, 128));
    assert_eq!(thumb.rgba[..4], [10, 200, 30, 255]);

    let uri = format!("file://{}", percent_encode(&path));
    let file = cache.join("large").join(cache_name(&uri));
    let seconds = stamp(&path)
        .unwrap()
        .modified
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .to_string();
    let cached = read(&file, &uri, &seconds).unwrap();
    assert_eq!(cached.rgba, thumb.rgba);
    assert!(read(&file, &uri, "1").is_none());
    assert_eq!(fs::read_dir(cache.join("large")).unwrap().count(), 1);

    let later = std::time::SystemTime::now() + Duration::from_secs(10);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(later)
        .unwrap();
    thumbs.forget_changed();
    assert!(thumbs.get(&path).is_none());
}

#[test]
fn broken_images_are_tried_once() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a.png");
    fs::write(&path, b"broken").unwrap();
    let mut thumbs = Thumbs::with_folder(None, |t| t, || {});
    thumbs.want(std::slice::from_ref(&path));
    wait(&mut thumbs, &path);
    assert!(thumbs.get(&path).is_none());
    thumbs.want(std::slice::from_ref(&path));
    assert!(thumbs.shared.lock().jobs.is_empty());
}
