//! Copying files dropped from Finder into a project's folders, and moving
//! the project's own between them.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Copy `source` — a file, link or whole folder — into `dir`. A name already
/// taken there gets a number, as Finder does: "notes 2.md". Returns where it went.
pub fn copy_into(source: &Path, dir: &Path) -> io::Result<PathBuf> {
    let name = source.file_name().ok_or_else(|| io::Error::other("That has no name to copy under."))?;
    if dir.starts_with(source) {
        return Err(io::Error::other("A folder can't be copied into itself."));
    }
    let target = free_name(dir, Path::new(name));
    copy_tree(source, &target)?;
    Ok(target)
}

/// Move `source` — a file, link or whole folder — into `dir`, under its own
/// name. Nothing there is ever replaced: a name already taken is an error.
/// Returns where it went.
pub fn move_into(source: &Path, dir: &Path) -> io::Result<PathBuf> {
    let name = source.file_name().ok_or_else(|| io::Error::other("That has no name to move under."))?;
    if dir.starts_with(source) {
        return Err(io::Error::other("A folder can't be moved into itself."));
    }
    let target = dir.join(name);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(io::Error::other(format!("{} is already there.", name.to_string_lossy())));
    }
    let moved = match fs::rename(source, &target) {
        // Another volume: copied across, then the original goes.
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            copy_tree(source, &target)?;
            if fs::symlink_metadata(source)?.is_dir() { fs::remove_dir_all(source) } else { fs::remove_file(source) }
        }
        other => other,
    };
    moved.map(|()| target)
}

/// `name` in `dir`, or the first "name N.ext" there that isn't taken.
pub fn free_name(dir: &Path, name: &Path) -> PathBuf {
    let first = dir.join(name);
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let stem = name.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let ext = name.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|n| dir.join(format!("{stem} {n}{ext}")))
        .find(|p| fs::symlink_metadata(p).is_err())
        .expect("some number is free")
}

/// A link at `to` to what the link at `from` points to.
#[cfg(unix)]
fn symlink(target: &Path, _from: &Path, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, to)
}
/// Windows has two kinds of link, for files and folders; copy the kind `from` is.
#[cfg(windows)]
fn symlink(target: &Path, from: &Path, to: &Path) -> io::Result<()> {
    if fs::metadata(from).is_ok_and(|m| m.is_dir()) {
        std::os::windows::fs::symlink_dir(target, to)
    } else {
        std::os::windows::fs::symlink_file(target, to)
    }
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        symlink(&fs::read_link(from)?, from, to)
    } else if meta.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        fs::set_permissions(to, meta.permissions())
    } else {
        fs::copy(from, to).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("chat-copy-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn copies_a_file_and_numbers_a_taken_name() {
        let base = temp("file");
        let (from, into) = (base.join("from"), base.join("into"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&into).unwrap();
        fs::write(from.join("notes.md"), "hi").unwrap();
        assert_eq!(copy_into(&from.join("notes.md"), &into).unwrap(), into.join("notes.md"));
        assert_eq!(copy_into(&from.join("notes.md"), &into).unwrap(), into.join("notes 2.md"));
        assert_eq!(fs::read_to_string(into.join("notes 2.md")).unwrap(), "hi");
        // Dropped back where it came from: a copy beside it.
        assert_eq!(copy_into(&into.join("notes.md"), &into).unwrap(), into.join("notes 3.md"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn moves_a_file_or_folder_without_replacing() {
        let base = temp("move");
        fs::create_dir_all(base.join("a/inner")).unwrap();
        fs::create_dir_all(base.join("b")).unwrap();
        fs::write(base.join("a/notes.md"), "hi").unwrap();
        fs::write(base.join("b/notes.md"), "kept").unwrap();
        assert!(move_into(&base.join("a/notes.md"), &base.join("b")).is_err(), "the name is taken");
        assert_eq!(fs::read_to_string(base.join("b/notes.md")).unwrap(), "kept");
        assert!(move_into(&base.join("a"), &base.join("a/inner")).is_err(), "not into itself");
        assert_eq!(move_into(&base.join("a"), &base.join("b")).unwrap(), base.join("b/a"));
        assert_eq!(fs::read_to_string(base.join("b/a/notes.md")).unwrap(), "hi");
        assert!(!base.join("a").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn copies_a_folder_with_what_is_inside() {
        let base = temp("dir");
        fs::create_dir_all(base.join("pics/raw")).unwrap();
        fs::write(base.join("pics/raw/a.png"), "a").unwrap();
        fs::create_dir_all(base.join("into")).unwrap();
        let to = copy_into(&base.join("pics"), &base.join("into")).unwrap();
        assert_eq!(fs::read_to_string(to.join("raw/a.png")).unwrap(), "a");
        assert!(copy_into(&base.join("pics"), &base.join("pics/raw")).is_err(), "not into itself");
        let _ = fs::remove_dir_all(&base);
    }
}
