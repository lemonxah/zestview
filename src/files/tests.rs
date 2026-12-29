use super::*;

fn folder() -> (tempfile::TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let path = fs::canonicalize(folder.path()).unwrap();
    (folder, path)
}

#[test]
fn trash_keeps_the_original_path_and_can_be_undone() {
    let (_folder, root) = folder();
    let (path, trash) = (root.join("ä b.png"), root.join("Trash"));
    fs::write(&path, b"one").unwrap();
    let first = unix::trash(&path, &trash).unwrap();
    fs::write(&path, b"two").unwrap();
    let second = unix::trash(&path, &trash).unwrap();
    assert!(!path.exists());
    assert_eq!(fs::read(trash.join("files/ä b.png")).unwrap(), b"one");
    assert_eq!(fs::read(trash.join("files/ä b.2.png")).unwrap(), b"two");
    let info = fs::read_to_string(trash.join("info/ä b.png.trashinfo")).unwrap();
    let mut lines = info.lines();
    assert_eq!(lines.next(), Some("[Trash Info]"));
    let encoded = format!("Path={}/%C3%A4%20b.png", percent_encode(&root));
    assert_eq!(lines.next(), Some(encoded.as_str()));
    assert!(lines.next().unwrap().starts_with("DeletionDate=20"));
    second.restore().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"two");
    assert!(matches!(first.restore(), Err(FileError::Exists(_))));
    assert_eq!(fs::read(&path).unwrap(), b"two");
    assert!(!trash.join("info/ä b.2.png.trashinfo").exists());
}

#[test]
fn a_missing_file_leaves_no_trash_entry() {
    let (_folder, root) = folder();
    let trash = root.join("Trash");
    assert!(unix::trash(&root.join("missing.png"), &trash).is_err());
    assert!(!trash.join("info").exists());
}

#[test]
fn rename_never_overwrites() {
    let (_folder, root) = folder();
    let (a, b) = (root.join("a.png"), root.join("b.png"));
    fs::write(&a, b"a").unwrap();
    fs::write(&b, b"b").unwrap();
    assert!(matches!(rename(&a, "b.png"), Err(FileError::Exists(_))));
    for name in ["", ".", "..", "x/y.png", "/tmp/x.png", "x/"] {
        assert!(
            matches!(rename(&a, name), Err(FileError::Name(_))),
            "{name}"
        );
    }
    assert_eq!(rename(&a, "c.png").unwrap(), root.join("c.png"));
    assert_eq!(fs::read(root.join("c.png")).unwrap(), b"a");
    assert_eq!(rename(&b, "b.png").unwrap(), b);
}

#[test]
fn file_uris() {
    let path = Path::new("/a b/ü%#?.png");
    let uri = format!("file://{}", percent_encode(path));
    assert_eq!(uri, "file:///a%20b/%C3%BC%25%23%3F.png");
    assert_eq!(path_from_uri(&uri).unwrap(), path);
    assert_eq!(
        path_from_uri("file://localhost/x.png\r").unwrap(),
        Path::new("/x.png")
    );
    for bad in ["https://a/b.png", "file://host/b.png", "file:///a%2", "x"] {
        assert!(path_from_uri(bad).is_none(), "{bad}");
    }
}
