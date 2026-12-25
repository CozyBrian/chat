//! The Cargo caches in Chat's own source checkout, the one this build was made
//! from, for Settings to measure and clear.
//!
//! Clears only what Cargo rebuilds (`build`, `incremental`, and on older
//! layouts `deps` and `.fingerprint`) inside a profile's folder, keeping the
//! compiled binaries and Cargo's lock files, and never while a build holds them.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

const CACHE_DIRS: [&str; 4] = ["build", "deps", ".fingerprint", "incremental"];
const LOCK_FILES: [&str; 3] = [".cargo-lock", ".cargo-artifact-lock", ".cargo-build-lock"];

/// The Cargo profiles Settings shows: `cargo run`'s and `install-app.sh`'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildProfile {
    Debug,
    Release,
}

impl BuildProfile {
    pub const ALL: [BuildProfile; 2] = [BuildProfile::Debug, BuildProfile::Release];

    pub const fn index(self) -> usize {
        match self {
            BuildProfile::Debug => 0,
            BuildProfile::Release => 1,
        }
    }

    pub const fn dir_name(self) -> &'static str {
        match self {
            BuildProfile::Debug => "debug",
            BuildProfile::Release => "release",
        }
    }
}

/// `target/<profile>` in the checkout this build came from, when it is still
/// there, is a Git checkout, and is reached without symlinks.
fn profile_dir(profile: BuildProfile) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    if !root.join(".git").exists() {
        return None;
    }
    let dir = root.join("target").join(profile.dir_name());
    if !dir.exists() {
        return None;
    }
    (dir.canonicalize().ok().as_ref() == Some(&dir)).then_some(dir)
}

fn maintain(profile: &Path, clear: bool) -> io::Result<u64> {
    let mut locks = Vec::new();

    if clear {
        // Keep Cargo's lock files in place and hold its locks across the entire cleanup.
        for name in LOCK_FILES {
            let lock_path = profile.join(name);
            let file = match File::open(&lock_path) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            file.try_lock().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "A Cargo build is currently using this profile",
                )
            })?;
            locks.push(file);
        }
    }

    let mut paths = Vec::new();
    for name in CACHE_DIRS {
        let path = profile.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => paths.push(path),
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "Unexpected cache directory type: {name}"
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }

    if paths.is_empty() {
        return Ok(0);
    }

    if clear {
        for path in paths {
            fs::remove_dir_all(path)?;
        }
        return Ok(0);
    }

    let output = std::process::Command::new("/usr/bin/du")
        .arg("-sk")
        .args(&paths)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("Could not measure build cache"));
    }

    let mut kib = 0_u64;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        kib = kib.saturating_add(
            line.split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| io::Error::other("Invalid disk usage output"))?,
        );
    }
    Ok(kib.saturating_mul(1024))
}

/// Measure the rebuildable Cargo cache size for `profile` in bytes.
/// Returns `Ok(None)` when the checkout or profile directory is unavailable.
pub fn measure(profile: BuildProfile) -> io::Result<Option<u64>> {
    let Some(dir) = profile_dir(profile) else {
        return Ok(None);
    };
    maintain(&dir, false).map(Some)
}

/// Clear the rebuildable Cargo cache directories for `profile`.
/// Returns `Ok(Some(0))` on success, or `Ok(None)` when unavailable.
pub fn clear(profile: BuildProfile) -> io::Result<Option<u64>> {
    let Some(dir) = profile_dir(profile) else {
        return Ok(None);
    };
    maintain(&dir, true).map(Some)
}

/// Format a byte count for compact UI display.
pub fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes == 0 {
        "0 B".to_string()
    } else if bytes as f64 >= GIB {
        format!("{:.2} GB", bytes as f64 / GIB)
    } else if bytes as f64 >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else {
        format!("{:.0} KB", (bytes as f64 / 1024.0).max(1.0))
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "chat-build-cache-{name}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn preserves_binaries_and_refuses_locked_or_symlinked_cache() {
        let dir = TempDir::new("safety");
        let target = &dir.0;
        let profile = target.join("release");
        let protected = [
            "release/chat",
            "debug/chat",
            "debug/deps/library",
        ];

        for file in protected {
            let path = target.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"keep").unwrap();
        }

        for name in LOCK_FILES {
            File::create(profile.join(name)).unwrap();
        }

        for name in CACHE_DIRS {
            let path = profile.join(name);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("item"), b"cache").unwrap();
        }

        let lock = File::open(profile.join(".cargo-build-lock")).unwrap();
        lock.lock().unwrap();
        assert!(maintain(&profile, true).is_err());
        assert!(profile.join("deps/item").exists());
        drop(lock);

        let other = target.join("local");
        std::os::unix::fs::symlink(&other, profile.join("deps/link")).unwrap();
        assert!(maintain(&profile, false).unwrap() > 0);
        maintain(&profile, true).unwrap();
        assert_eq!(maintain(&profile, false).unwrap(), 0);

        std::os::unix::fs::symlink(&other, profile.join("build")).unwrap();
        assert!(maintain(&profile, true).is_err());

        for file in protected {
            assert_eq!(fs::read(target.join(file)).unwrap(), b"keep");
        }
    }

    #[test]
    fn formats_sizes_cleanly() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "1 KB");
        assert_eq!(format_bytes(12 * 1024 * 1024), "12.0 MB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
    }
}
