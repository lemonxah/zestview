use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

type Id = (u64, u64, Option<SystemTime>);

pub struct FolderWatch {
    watcher: Option<RecommendedWatcher>,
    folders: BTreeMap<PathBuf, Option<Id>>,
    changed: Arc<AtomicBool>,
}

#[cfg(unix)]
fn id(folder: &Path) -> Option<Id> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(folder).ok()?;
    Some((metadata.dev(), metadata.ino(), metadata.created().ok()))
}

#[cfg(not(unix))]
fn id(folder: &Path) -> Option<Id> {
    folder.is_dir().then_some((0, 0, None))
}

impl FolderWatch {
    pub fn new(wake: impl Fn() + Send + 'static) -> Self {
        let changed = Arc::new(AtomicBool::new(false));
        let flag = changed.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if !matches!(event, Ok(event) if matches!(event.kind, EventKind::Access(_))) {
                flag.store(true, Ordering::Relaxed);
                wake();
            }
        });
        Self {
            watcher: watcher.ok(),
            folders: BTreeMap::new(),
            changed,
        }
    }

    pub fn watch(&mut self, folders: BTreeSet<PathBuf>) {
        if let Some(watcher) = self.watcher.as_mut() {
            for old in self.folders.keys().filter(|old| !folders.contains(*old)) {
                let _ = watcher.unwatch(old);
            }
        }
        self.folders = folders
            .into_iter()
            .map(|folder| {
                let known = self.folders.get(&folder).copied().flatten();
                (folder, known)
            })
            .collect();
        self.renew();
    }

    pub fn renew(&mut self) {
        let Some(watcher) = self.watcher.as_mut() else {
            return;
        };
        for (folder, known) in &mut self.folders {
            let now = id(folder);
            if now == *known {
                continue;
            }
            if known.is_some() {
                let _ = watcher.unwatch(folder);
            }
            let watched = watcher.watch(folder, RecursiveMode::NonRecursive).is_ok();
            *known = now.filter(|_| watched);
        }
    }

    pub fn has_missing_folder(&self) -> bool {
        self.folders
            .iter()
            .any(|(folder, known)| known.is_none() && !folder.is_dir())
    }

    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn wait(mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed().as_secs() < 10, "no event");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn new_files_are_reported() {
        let folder = tempfile::tempdir().unwrap();
        let mut watch = FolderWatch::new(|| {});
        watch.watch(BTreeSet::from([folder.path().to_path_buf()]));
        assert!(!watch.take_changed());
        std::fs::write(folder.path().join("a.png"), b"a").unwrap();
        wait(|| watch.take_changed());
    }

    #[test]
    fn a_folder_that_was_made_again_is_watched_again() {
        let parent = tempfile::tempdir().unwrap();
        let folder = parent.path().join("photos");
        std::fs::create_dir(&folder).unwrap();
        let mut watch = FolderWatch::new(|| {});
        watch.watch(BTreeSet::from([folder.clone()]));
        assert!(!watch.has_missing_folder());
        std::fs::remove_dir(&folder).unwrap();
        wait(|| watch.take_changed());
        watch.renew();
        assert!(watch.has_missing_folder());
        std::fs::create_dir(&folder).unwrap();
        watch.renew();
        assert!(!watch.has_missing_folder());
        std::thread::sleep(Duration::from_millis(50));
        watch.take_changed();
        std::fs::write(folder.join("a.png"), b"a").unwrap();
        wait(|| watch.take_changed());
    }
}
