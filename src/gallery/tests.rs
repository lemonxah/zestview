use std::time::Duration;

use super::*;

struct Folder(tempfile::TempDir);

impl Folder {
    fn with(files: &[(&str, usize, u64)]) -> Self {
        let folder = Self(tempfile::tempdir().unwrap());
        for (name, size, seconds) in files {
            folder.put(name, *size, *seconds);
        }
        folder
    }

    fn path(&self, name: &str) -> PathBuf {
        fs::canonicalize(self.0.path()).unwrap().join(name)
    }

    fn put(&self, name: &str, size: usize, seconds: u64) {
        let path = self.path(name);
        fs::write(&path, vec![0; size]).unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }
}

fn names(gallery: &Gallery) -> Vec<String> {
    gallery.files().iter().map(|p| file_name(p)).collect()
}

fn order(key: SortKey, descending: bool) -> Order {
    Order { key, descending }
}

#[test]
fn numbers_sort_by_value() {
    let mut names = [
        "b10.png", "B2.png", "b2.png", "a.png", "b02.png", "b1.png", "é.png",
    ];
    names.sort_by(|a, b| natural_cmp(a, b));
    assert_eq!(
        names,
        [
            "a.png", "b1.png", "B2.png", "b02.png", "b2.png", "b10.png", "é.png"
        ]
    );
    let long = ["9".repeat(60), "10".repeat(40)];
    assert_eq!(natural_cmp(&long[0], &long[1]), Ordering::Less);
}

#[test]
fn folders_are_filtered_and_sorted() {
    let folder = Folder::with(&[
        ("2.png", 30, 300),
        ("10.png", 10, 100),
        ("1.jpg", 20, 200),
        ("notes.txt", 5, 5),
    ]);
    fs::create_dir(folder.path("folder.png")).unwrap();
    let mut gallery = Gallery::open(&folder.path("2.png"), Order::default()).unwrap();
    assert_eq!(names(&gallery), ["1.jpg", "2.png", "10.png"]);
    assert_eq!(gallery.index(), 1);
    gallery.set_order(order(SortKey::Date, false));
    assert_eq!(names(&gallery), ["10.png", "1.jpg", "2.png"]);
    assert_eq!(gallery.current().unwrap(), folder.path("2.png"));
    gallery.set_order(order(SortKey::Size, true));
    assert_eq!(names(&gallery), ["2.png", "1.jpg", "10.png"]);
}

#[test]
fn a_file_with_another_extension_can_be_opened() {
    let folder = Folder::with(&[("a.png", 1, 1), ("b.unknown", 1, 1)]);
    let mut gallery = Gallery::open(&folder.path("b.unknown"), Order::default()).unwrap();
    assert_eq!(names(&gallery), ["a.png", "b.unknown"]);
    assert_eq!(gallery.refresh(), Change::None);
    assert_eq!(gallery.index(), 1);
}

#[test]
fn several_files_form_their_own_list() {
    let folder = Folder::with(&[("a.png", 1, 1), ("b.png", 1, 1), ("c.png", 1, 1)]);
    let paths = [
        folder.path("c.png"),
        folder.path("a.png"),
        folder.path("a.png"),
    ];
    let mut gallery = Gallery::open_all(&paths, Order::default()).unwrap();
    assert_eq!(names(&gallery), ["a.png", "c.png"]);
    assert_eq!(gallery.current().unwrap(), folder.path("c.png"));
    fs::remove_file(folder.path("a.png")).unwrap();
    assert_eq!(gallery.refresh(), Change::Files);
    assert_eq!(names(&gallery), ["c.png"]);
    assert!(Gallery::open_all(&[folder.path("x"), folder.path("y")], Order::default()).is_err());
    assert!(Gallery::open(&folder.path("x.png"), Order::default()).is_err());
}

#[test]
fn refresh_follows_the_folder() {
    let folder = Folder::with(&[("a.png", 1, 1), ("b.png", 1, 1), ("c.png", 1, 1)]);
    let mut gallery = Gallery::open(&folder.path("b.png"), Order::default()).unwrap();
    folder.put("aa.png", 1, 1);
    assert_eq!(gallery.refresh(), Change::Files);
    assert_eq!(gallery.index(), 2);
    fs::remove_file(folder.path("b.png")).unwrap();
    assert_eq!(gallery.refresh(), Change::Current);
    assert_eq!(gallery.current().unwrap(), folder.path("c.png"));
    fs::remove_file(folder.path("c.png")).unwrap();
    assert_eq!(gallery.refresh(), Change::Current);
    assert_eq!(gallery.current().unwrap(), folder.path("aa.png"));
}

#[test]
fn steps_wrap_and_neighbours_are_unique() {
    let folder = Folder::with(&[("a.png", 1, 1), ("b.png", 1, 1), ("c.png", 1, 1)]);
    let mut gallery = Gallery::open(folder.0.path(), Order::default()).unwrap();
    assert!(gallery.step(-1));
    assert_eq!(gallery.index(), 2);
    assert!(gallery.step(1));
    assert_eq!(
        gallery.neighbours(&[1, -1, 2, 3]),
        [folder.path("b.png"), folder.path("c.png")]
    );
    assert!(!Gallery::default().step(1));
}

#[test]
fn removing_and_restoring_keeps_the_position() {
    let folder = Folder::with(&[("a.png", 1, 1), ("b.png", 1, 1), ("c.png", 1, 1)]);
    let mut gallery = Gallery::open(&folder.path("c.png"), Order::default()).unwrap();
    gallery.remove(&folder.path("c.png"));
    assert_eq!(gallery.current().unwrap(), folder.path("b.png"));
    gallery.insert(folder.path("c.png"));
    assert_eq!(gallery.current().unwrap(), folder.path("c.png"));
    gallery.rename_current(folder.path("0.png"));
    assert_eq!(gallery.index(), 0);
    assert_eq!(names(&gallery), ["0.png", "a.png", "b.png"]);
}

#[test]
fn a_list_keeps_its_folders_when_files_leave() {
    let (a, b) = (
        Folder::with(&[("a.png", 1, 1)]),
        Folder::with(&[("b.png", 1, 1)]),
    );
    let paths = [a.path("a.png"), b.path("b.png")];
    let mut gallery = Gallery::open_all(&paths, Order::default()).unwrap();
    let folders = gallery.folders();
    assert_eq!(folders.len(), 2);
    let first = gallery.current().unwrap().to_path_buf();
    gallery.remove(&first);
    assert_eq!(gallery.folders(), folders);
}

#[cfg(unix)]
#[test]
fn a_link_is_opened_as_itself() {
    let (target, links) = (Folder::with(&[("real.png", 1, 1)]), Folder::with(&[]));
    let link = links.path("link.png");
    std::os::unix::fs::symlink(target.path("real.png"), &link).unwrap();
    for gallery in [
        Gallery::open(&link, Order::default()).unwrap(),
        Gallery::open_all(&[link.clone(), link.clone()], Order::default()).unwrap(),
    ] {
        assert_eq!(names(&gallery), ["link.png"]);
    }
}
