use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::str::Chars;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::decode::is_supported;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    #[default]
    Name,
    Date,
    Size,
}

impl SortKey {
    pub const ALL: [Self; 3] = [Self::Name, Self::Date, Self::Size];

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => "Name",
            SortKey::Date => "Date modified",
            SortKey::Size => "File size",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Order {
    pub key: SortKey,
    pub descending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub modified: Option<SystemTime>,
    pub size: u64,
}

pub fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = fs::metadata(path).ok()?;
    Some(Stamp {
        modified: metadata.modified().ok(),
        size: metadata.len(),
    })
}

#[derive(Debug, Default)]
enum Source {
    #[default]
    None,
    Folder {
        folder: PathBuf,
        extra: Option<PathBuf>,
    },
    List(BTreeSet<PathBuf>),
}

#[derive(Debug, Default)]
pub struct Gallery {
    source: Source,
    files: Vec<PathBuf>,
    index: usize,
    order: Order,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    None,
    Files,
    Current,
}

pub fn dialog_extensions() -> Vec<String> {
    crate::decode::extensions()
        .flat_map(|e| [e.to_string(), e.to_uppercase()])
        .collect()
}

fn resolve(path: &Path) -> io::Result<PathBuf> {
    if fs::metadata(path)?.is_dir() {
        return fs::canonicalize(path);
    }
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    Ok(fs::canonicalize(folder.unwrap_or(Path::new(".")))?.join(name))
}

fn scan(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let files = fs::read_dir(folder)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if !is_supported(&path) {
                return None;
            }
            let kind = entry.file_type().ok()?;
            let is_file = if kind.is_symlink() {
                path.is_file()
            } else {
                kind.is_file()
            };
            is_file.then_some(path)
        })
        .collect();
    Ok(files)
}

fn digits(chars: &mut Peekable<Chars<'_>>) -> (usize, String) {
    let mut zeros = 0;
    let mut number = String::new();
    while let Some(c) = chars.next_if(char::is_ascii_digit) {
        if c == '0' && number.is_empty() {
            zeros += 1;
        } else {
            number.push(c);
        }
    }
    (zeros, number)
}

pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut left, mut right) = (a.chars().peekable(), b.chars().peekable());
    loop {
        let order = match (left.peek(), right.peek()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (_, x) = digits(&mut left);
                let (_, y) = digits(&mut right);
                x.len().cmp(&y.len()).then_with(|| x.cmp(&y))
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                left.next();
                right.next();
                order
            }
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn sort(files: &mut Vec<PathBuf>, order: Order) {
    let mut keyed: Vec<(String, Option<Stamp>, PathBuf)> = files
        .drain(..)
        .map(|path| {
            let stamp = (order.key != SortKey::Name).then(|| stamp(&path)).flatten();
            (file_name(&path), stamp, path)
        })
        .collect();
    keyed.sort_by(|(name_a, stamp_a, path_a), (name_b, stamp_b, path_b)| {
        let primary = match order.key {
            SortKey::Name => Ordering::Equal,
            SortKey::Date => stamp_a
                .and_then(|s| s.modified)
                .cmp(&stamp_b.and_then(|s| s.modified)),
            SortKey::Size => stamp_a.map(|s| s.size).cmp(&stamp_b.map(|s| s.size)),
        };
        let order_by = |ordering: Ordering| {
            if order.descending {
                ordering.reverse()
            } else {
                ordering
            }
        };
        order_by(primary.then_with(|| natural_cmp(name_a, name_b))).then_with(|| path_a.cmp(path_b))
    });
    files.extend(keyed.into_iter().map(|(_, _, path)| path));
}

impl Gallery {
    pub fn open(path: &Path, order: Order) -> io::Result<Self> {
        let path = resolve(path)?;
        let (folder, extra) = if path.is_dir() {
            (path, None)
        } else {
            let folder = path.parent().unwrap_or(Path::new("/")).to_path_buf();
            (folder, Some(path))
        };
        let mut gallery = Self {
            source: Source::Folder {
                folder,
                extra: extra.clone(),
            },
            files: Vec::new(),
            index: 0,
            order,
        };
        gallery.files = gallery.listing()?;
        if let Some(path) = &extra {
            gallery.select(path);
        }
        Ok(gallery)
    }

    pub fn open_all(paths: &[PathBuf], order: Order) -> io::Result<Self> {
        if let [path] = paths {
            return Self::open(path, order);
        }
        let mut files = Vec::new();
        let mut failure = None;
        for path in paths {
            match resolve(path) {
                Ok(path) if path.is_dir() => match scan(&path) {
                    Ok(found) => files.extend(found),
                    Err(error) => failure = Some(error),
                },
                Ok(path) => files.push(path),
                Err(error) => failure = Some(error),
            }
        }
        if let (true, Some(error)) = (files.is_empty(), failure) {
            return Err(error);
        }
        let first = files.first().cloned();
        let mut seen = BTreeSet::new();
        files.retain(|path| seen.insert(path.clone()));
        sort(&mut files, order);
        let folders = files
            .iter()
            .filter_map(|path| path.parent().map(Path::to_path_buf))
            .collect();
        let mut gallery = Self {
            source: Source::List(folders),
            files,
            index: 0,
            order,
        };
        if let Some(first) = first {
            gallery.select(&first);
        }
        Ok(gallery)
    }

    fn listing(&self) -> io::Result<Vec<PathBuf>> {
        let mut files = match &self.source {
            Source::None => Vec::new(),
            Source::List(_) => self.files.iter().filter(|p| p.is_file()).cloned().collect(),
            Source::Folder { folder, extra } => {
                let mut files = scan(folder)?;
                if let Some(extra) = extra
                    && !files.contains(extra)
                    && extra.is_file()
                {
                    files.push(extra.clone());
                }
                files
            }
        };
        sort(&mut files, self.order);
        Ok(files)
    }

    pub fn refresh(&mut self) -> Change {
        let files = self.listing().unwrap_or_default();
        if files == self.files {
            return Change::None;
        }
        let current = self.current().map(Path::to_path_buf);
        self.files = files;
        if current.is_some_and(|path| self.select(&path)) {
            Change::Files
        } else {
            self.index = self.index.min(self.files.len().saturating_sub(1));
            Change::Current
        }
    }

    pub fn folders(&self) -> BTreeSet<PathBuf> {
        match &self.source {
            Source::None => BTreeSet::new(),
            Source::Folder { folder, .. } => BTreeSet::from([folder.clone()]),
            Source::List(folders) => folders.clone(),
        }
    }

    pub fn set_order(&mut self, order: Order) {
        self.order = order;
        let current = self.current().map(Path::to_path_buf);
        sort(&mut self.files, order);
        if let Some(current) = current {
            self.select(&current);
        }
    }

    pub fn select(&mut self, path: &Path) -> bool {
        match self.files.iter().position(|p| p == path) {
            Some(index) => {
                self.index = index;
                true
            }
            None => false,
        }
    }

    pub fn go_to(&mut self, index: usize) -> bool {
        let changed = index < self.files.len() && index != self.index;
        if changed {
            self.index = index;
        }
        changed
    }

    pub fn step(&mut self, delta: isize) -> bool {
        self.neighbour(delta).is_some_and(|index| self.go_to(index))
    }

    fn neighbour(&self, delta: isize) -> Option<usize> {
        let len = isize::try_from(self.files.len()).ok()?;
        if len == 0 {
            return None;
        }
        usize::try_from((self.index as isize + delta).rem_euclid(len)).ok()
    }

    pub fn neighbours(&self, deltas: &[isize]) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for delta in deltas {
            if let Some(index) = self.neighbour(*delta)
                && index != self.index
                && !found.contains(&self.files[index])
            {
                found.push(self.files[index].clone());
            }
        }
        found
    }

    pub fn rename_current(&mut self, to: PathBuf) {
        if let Some(path) = self.files.get_mut(self.index) {
            if let Source::Folder { extra, .. } = &mut self.source
                && extra.as_ref() == Some(path)
            {
                *extra = Some(to.clone());
            }
            *path = to;
            self.set_order(self.order);
        }
    }

    pub fn remove(&mut self, path: &Path) {
        if let Some(index) = self.files.iter().position(|p| p == path) {
            self.files.remove(index);
            if index < self.index || self.index >= self.files.len() {
                self.index = self.index.saturating_sub(1);
            }
        }
    }

    pub fn insert(&mut self, path: PathBuf) {
        if !self.files.contains(&path) {
            self.files.push(path.clone());
        }
        self.set_order(self.order);
        self.select(&path);
    }

    pub fn current(&self) -> Option<&Path> {
        self.files.get(self.index).map(PathBuf::as_path)
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

#[cfg(test)]
mod tests;
