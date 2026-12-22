//! Paths as URLs and URLs as paths, the same on every platform. A `file://`
//! URL's path is `/C:/Users/…` on Windows, which is no path there until its
//! leading slash goes; and a Windows path has to lose its backslashes, and
//! gain that slash, to go into a URL.
use std::path::{Path, PathBuf};

/// The user's home folder.
pub fn home() -> Option<PathBuf> {
    std::env::home_dir()
}

/// The path a URL's (already unescaped) path part names.
pub fn from_url_path(path: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let bytes = path.as_bytes();
        if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
            // Node-based servers write the drive in lower case (`/c:/…`); the
            // rest of the app has it as Windows does, in upper case.
            let path = format!("{}{}", path[1..2].to_ascii_uppercase(), &path[2..]);
            return PathBuf::from(path.replace('/', "\\"));
        }
    }
    PathBuf::from(path)
}

/// An absolute path as a URL's path part, before escaping: `/`-separated
/// and starting with `/`.
pub fn to_url_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        // A verbatim path (`\\?\C:\…`, as canonicalize gives) is a plain one in a URL.
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text).replace('\\', "/");
        if text.starts_with('/') { text } else { format!("/{text}") }
    } else {
        text.into_owned()
    }
}

/// `path` with a leading `~/` meaning the home folder.
pub fn expand_tilde(path: &str) -> Option<PathBuf> {
    match path.strip_prefix("~/") {
        Some(rest) => Some(home()?.join(rest)),
        None => Some(PathBuf::from(path)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn unix_paths_pass_through() {
        assert_eq!(from_url_path("/tmp/a b.txt"), PathBuf::from("/tmp/a b.txt"));
        assert_eq!(to_url_path(Path::new("/tmp/a b.txt")), "/tmp/a b.txt");
    }

    #[cfg(windows)]
    #[test]
    fn windows_drives_lose_and_gain_the_slash() {
        assert_eq!(from_url_path("/C:/Users/me/a.rs"), PathBuf::from(r"C:\Users\me\a.rs"));
        assert_eq!(from_url_path("/c:/Users/me/a.rs"), PathBuf::from(r"C:\Users\me\a.rs"));
        assert_eq!(to_url_path(Path::new(r"C:\Users\me\a.rs")), "/C:/Users/me/a.rs");
        assert_eq!(to_url_path(Path::new(r"\\?\C:\Users\me")), "/C:/Users/me");
    }
}
