use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

#[derive(Error, Debug)]
pub enum FileError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("a file with the name {0} exists already")]
    Exists(String),
    #[error("{0} is not a valid file name")]
    Name(String),
    #[error("there is no trash folder for this file")]
    NoTrash,
}

pub fn rename(path: &Path, name: &str) -> Result<PathBuf, FileError> {
    let mut parts = Path::new(name).components();
    let valid = matches!(parts.next(), Some(Component::Normal(part)) if part == name)
        && parts.next().is_none();
    if !valid {
        return Err(FileError::Name(name.into()));
    }
    let target = path.with_file_name(name);
    if target != path {
        move_file(path, &target)?;
    }
    Ok(target)
}

fn move_file(from: &Path, to: &Path) -> Result<(), FileError> {
    if fs::symlink_metadata(to).is_ok() && !same_file(from, to) {
        let name = to.file_name().unwrap_or_default().to_string_lossy();
        return Err(FileError::Exists(name.into_owned()));
    }
    Ok(fs::rename(from, to)?)
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()) && a.nlink() == 1,
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(_a: &Path, _b: &Path) -> bool {
    false
}

pub fn percent_encode(path: &Path) -> String {
    let mut encoded = String::new();
    for byte in path.as_os_str().as_encoded_bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => encoded.push(char::from(*byte)),
            b'/' | b'-' | b'_' | b'.' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*'
            | b'+' | b',' | b'=' | b':' | b'@' => encoded.push(char::from(*byte)),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

pub fn path_from_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file://")?;
    let start = rest.find('/')?;
    if !matches!(&rest[..start], "" | "localhost") {
        return None;
    }
    let mut bytes = Vec::new();
    let mut encoded = rest[start..].bytes();
    while let Some(byte) = encoded.next() {
        if byte == b'%' {
            let digit = |b: u8| char::from(b).to_digit(16);
            let (high, low) = (digit(encoded.next()?)?, digit(encoded.next()?)?);
            bytes.push((high * 16 + low) as u8);
        } else {
            bytes.push(byte);
        }
    }
    path_from_bytes(bytes)
}

#[cfg(unix)]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Some(std::ffi::OsString::from_vec(bytes).into())
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

pub fn data_home() -> Option<PathBuf> {
    base_dir("XDG_DATA_HOME", ".local/share")
}

pub fn config_home() -> Option<PathBuf> {
    base_dir("XDG_CONFIG_HOME", ".config")
}

pub fn cache_home() -> Option<PathBuf> {
    base_dir("XDG_CACHE_HOME", ".cache")
}

fn base_dir(variable: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| Some(std::env::home_dir()?.join(fallback)))
}

#[derive(Debug)]
pub struct Trashed {
    pub original: PathBuf,
    file: PathBuf,
    info: PathBuf,
}

impl Trashed {
    pub fn is_in_trash(&self) -> bool {
        fs::symlink_metadata(&self.file).is_ok()
    }

    pub fn restore(&self) -> Result<(), FileError> {
        move_file(&self.file, &self.original)?;
        let _ = fs::remove_file(&self.info);
        Ok(())
    }
}

#[cfg(unix)]
pub fn trash(path: &Path) -> Result<Trashed, FileError> {
    let home = data_home().ok_or(FileError::NoTrash)?.join("Trash");
    unix::trash(path, &home)
}

#[cfg(not(unix))]
pub fn trash(_path: &Path) -> Result<Trashed, FileError> {
    Err(FileError::NoTrash)
}

#[cfg(unix)]
mod unix {
    use std::fs::{DirBuilder, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    use super::*;

    fn create_folder(path: &Path) -> io::Result<()> {
        DirBuilder::new().recursive(true).mode(0o700).create(path)
    }

    fn device(path: &Path) -> io::Result<u64> {
        fs::symlink_metadata(path).map(|m| m.dev())
    }

    fn mount_point(path: &Path) -> io::Result<PathBuf> {
        let mut top = path.parent().unwrap_or(path);
        let wanted = device(top)?;
        while let Some(parent) = top.parent()
            && device(parent)? == wanted
        {
            top = parent;
        }
        Ok(top.to_path_buf())
    }

    fn mount_trash(top: &Path) -> Result<PathBuf, FileError> {
        let user = fs::metadata("/proc/self")
            .map_err(|_| FileError::NoTrash)?
            .uid();
        let shared = top.join(".Trash");
        if let Ok(metadata) = fs::symlink_metadata(&shared)
            && metadata.is_dir()
            && metadata.permissions().mode() & 0o1000 != 0
        {
            let own = shared.join(user.to_string());
            if create_folder(&own).is_ok() {
                return Ok(own);
            }
        }
        let own = top.join(format!(".Trash-{user}"));
        create_folder(&own).map_err(|_| FileError::NoTrash)?;
        let metadata = fs::symlink_metadata(&own)?;
        if metadata.is_dir() && metadata.uid() == user {
            Ok(own)
        } else {
            Err(FileError::NoTrash)
        }
    }

    pub fn trash(path: &Path, home: &Path) -> Result<Trashed, FileError> {
        let name = path
            .file_name()
            .ok_or_else(|| FileError::Name(path.display().to_string()))?;
        let folder = path.parent().ok_or(FileError::NoTrash)?;
        let path = fs::canonicalize(folder)?.join(name);
        fs::symlink_metadata(&path)?;
        create_folder(home)?;
        let (trash, recorded) = if device(home)? == device(&path)? {
            (home.to_path_buf(), path.clone())
        } else {
            let top = mount_point(&path)?;
            let relative = path.strip_prefix(&top).unwrap_or(&path).to_path_buf();
            (mount_trash(&top)?, relative)
        };
        let (files, infos) = (trash.join("files"), trash.join("info"));
        create_folder(&files)?;
        create_folder(&infos)?;
        let content = format!(
            "[Trash Info]\nPath={}\nDeletionDate={}\n",
            percent_encode(&recorded),
            jiff::Zoned::now().strftime("%Y-%m-%dT%H:%M:%S"),
        );
        for attempt in 1.. {
            let mut unique = name.to_os_string();
            if attempt > 1 {
                let stem = path.file_stem().unwrap_or(name);
                unique = stem.to_os_string();
                unique.push(format!(".{attempt}"));
                if let Some(extension) = path.extension() {
                    unique.push(".");
                    unique.push(extension);
                }
            }
            let file = files.join(&unique);
            if fs::symlink_metadata(&file).is_ok() {
                continue;
            }
            unique.push(".trashinfo");
            let info = infos.join(&unique);
            let mut output = match OpenOptions::new().write(true).create_new(true).open(&info) {
                Ok(output) => output,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            };
            let moved = output
                .write_all(content.as_bytes())
                .and_then(|()| fs::rename(&path, &file));
            if let Err(error) = moved {
                let _ = fs::remove_file(&info);
                return Err(error.into());
            }
            return Ok(Trashed {
                original: path,
                file,
                info,
            });
        }
        Err(FileError::NoTrash)
    }
}

#[cfg(all(test, unix))]
mod tests;
