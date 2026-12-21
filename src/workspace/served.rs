//! Local files in the browser tab, served by the app as `chat://files/<path>`
//! rather than opened as `file://` URLs. WebKit's messages from a `file://`
//! page don't reach the app (wry can't make a request of a URL without a
//! host), and the app decides here what a page may read: only folders that
//! were opened, or that belong to the page's project, so a page can't read the
//! rest of the disk.
use std::{
    borrow::Cow,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};
use wry::http::{Request, Response, StatusCode, header::CONTENT_TYPE};

pub(super) const SCHEME: &str = "chat";
/// WebView2 serves a custom scheme as `http://<scheme>.<host>` (see wry's
/// `with_custom_protocol`); WebKit as the scheme itself.
#[cfg(not(windows))]
const PREFIX: &str = "chat://files";
#[cfg(windows)]
const PREFIX: &str = "http://chat.files";

/// Folders a page may read from, and the files it has read since it started
/// loading, shared with its protocol handler.
#[derive(Clone, Default)]
pub(super) struct Allowed {
    dirs: Arc<Mutex<Vec<PathBuf>>>,
    served: Arc<Mutex<std::collections::HashSet<PathBuf>>>,
    /// Chat's look as CSS, for the pages the app makes itself (the canvas viewer).
    theme: Arc<Mutex<String>>,
}

impl Allowed {
    pub(super) fn new(roots: impl IntoIterator<Item = PathBuf>) -> Self {
        let allowed = Self::default();
        for root in roots {
            allowed.allow(&root);
        }
        allowed
    }

    /// Let the page read `dir` and what's in it.
    pub(super) fn allow(&self, dir: &Path) {
        let Ok(dir) = dunce::canonicalize(&dir) else { return };
        let mut dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
        if !dirs.iter().any(|d| dir.starts_with(d)) {
            dirs.retain(|d| !d.starts_with(&dir));
            dirs.push(dir);
        }
    }

    /// Let the page read the folder a URL being opened points into.
    pub(super) fn allow_url(&self, url: &str) {
        if let Some(path) = local_path(url) {
            let dir = if path.is_dir() { path.as_path() } else { path.parent().unwrap_or(&path) };
            self.allow(dir);
        }
    }

    fn permits(&self, path: &Path) -> bool {
        self.dirs.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|d| path.starts_with(d))
    }

    fn served(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<PathBuf>> {
        self.served.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A new page is loading: what the last one read no longer counts.
    pub(super) fn forget_served(&self) {
        self.served().clear();
    }

    /// Whether the page has read `path` (as FSEvents gives it: resolved).
    pub(super) fn was_served(&self, path: &Path) -> bool {
        self.served().contains(path)
    }

    /// Use `css` for pages the app makes: whether it's new.
    pub(super) fn set_theme(&self, css: &str) -> bool {
        let mut theme = self.theme.lock().unwrap_or_else(|e| e.into_inner());
        let changed = *theme != css;
        if changed {
            *theme = css.to_string();
        }
        changed
    }

    /// The folders the files the page has read are in.
    pub(super) fn served_dirs(&self) -> std::collections::BTreeSet<PathBuf> {
        self.served().iter().filter_map(|f| f.parent().map(Path::to_path_buf)).collect()
    }
}

/// An absolute path as the URL the browser tab opens it at.
pub(super) fn local_url(path: &Path) -> String {
    let mut url = String::from(PREFIX);
    for (i, b) in chat_core::paths::to_url_path(path).bytes().enumerate() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => url.push(b as char),
            b':' if cfg!(windows) && i == 2 => url.push(':'),
            _ => url.push_str(&format!("%{b:02X}")),
        }
    }
    url
}

fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The path a local URL stands for: ours, or a `file://` one. No query or
/// fragment, and never above the root.
pub(super) fn local_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix(PREFIX).or_else(|| url.strip_prefix("file://"))?;
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let path = chat_core::paths::from_url_path(&unescape(rest));
    (path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)).then_some(path)
}

fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs" | "cjs") => "text/javascript; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("wasm") => "application/wasm",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        Some("xml") => "application/xml",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn respond(status: StatusCode, kind: &str, body: Vec<u8>) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, kind)
        // Always read afresh: the files change as they're worked on.
        .header("Cache-Control", "no-store")
        .body(Cow::<'static, [u8]>::Owned(body))
        .unwrap_or_else(|_| Response::new(Cow::Borrowed(&[][..])))
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A folder without an index page, as a list of what's in it.
fn listing(dir: &Path) -> String {
    let mut entries: Vec<(bool, String)> = std::fs::read_dir(dir)
        .map(|read| {
            read.flatten()
                .filter_map(|e| Some((e.file_type().ok()?.is_dir(), e.file_name().to_string_lossy().into_owned())))
                .filter(|(_, name)| !name.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
    let title = escape_html(&dir.to_string_lossy());
    let mut html = format!(
        "<!doctype html><meta charset=utf-8><title>{title}</title>\
         <style>body{{font:14px -apple-system,system-ui,sans-serif;margin:24px}}a{{display:block;padding:3px 0;color:#2563eb;text-decoration:none}}</style>\
         <h3>{title}</h3>"
    );
    for (is_dir, name) in entries {
        let shown = escape_html(&name);
        let link = escape_html(&local_url(&dir.join(&name)));
        html.push_str(&format!("<a href=\"{link}\">{shown}{}</a>", if is_dir { "/" } else { "" }));
    }
    html
}

/// Answer a page's request for a local file.
pub(super) fn serve(allowed: &Allowed, request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let not_found = || respond(StatusCode::NOT_FOUND, "text/plain; charset=utf-8", b"Not found".to_vec());
    let url = format!("{PREFIX}{}", request.uri().path());
    let Some(path) = local_path(&url).and_then(|p| dunce::canonicalize(&p).ok()) else { return not_found() };
    if !allowed.permits(&path) {
        return respond(StatusCode::FORBIDDEN, "text/plain; charset=utf-8", b"This page can't read files outside the folders opened in it.".to_vec());
    }
    // A canvas folder shows the board, and `?board` is what the board lays out.
    if path.is_dir() && path.join(crate::canvas::MANIFEST).is_file() {
        allowed.served().insert(path.join(crate::canvas::MANIFEST));
        return if request.uri().query() == Some("board") {
            respond(StatusCode::OK, "application/json", super::canvas_view::board(&path).into_bytes())
        } else {
            let theme = allowed.theme.lock().unwrap_or_else(|e| e.into_inner()).clone();
            respond(StatusCode::OK, "text/html; charset=utf-8", super::canvas_view::page(&path, &theme).into_bytes())
        };
    }
    let file = if path.is_dir() { path.join("index.html") } else { path.clone() };
    match std::fs::read(&file) {
        Ok(bytes) => {
            allowed.served().insert(dunce::canonicalize(&file).unwrap_or(file.clone()));
            respond(StatusCode::OK, mime(&file), bytes)
        }
        Err(_) if path.is_dir() => respond(StatusCode::OK, "text/html; charset=utf-8", listing(&path).into_bytes()),
        Err(_) => not_found(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(allowed: &Allowed, url: &str) -> (u16, String, String) {
        let request = Request::builder().uri(url).body(Vec::new()).unwrap();
        let response = serve(allowed, request);
        let kind = response.headers().get(CONTENT_TYPE).map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
        (response.status().as_u16(), kind, String::from_utf8_lossy(response.body()).into_owned())
    }

    #[cfg(windows)]
    #[test]
    fn urls_and_paths_round_trip() {
        let path = Path::new(r"C:\tmp\a b\ü.html");
        assert_eq!(local_url(path), "http://chat.files/C:/tmp/a%20b/%C3%BC.html");
        assert_eq!(local_path(&local_url(path)).as_deref(), Some(path));
        assert_eq!(local_path("file:///C:/tmp/x.html?v=1#top").as_deref(), Some(Path::new(r"C:\tmp\x.html")));
        assert_eq!(local_path("http://chat.files/C:/tmp/../etc/passwd"), None);
        assert_eq!(local_path("https://example.com/"), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn urls_and_paths_round_trip() {
        let path = Path::new("/tmp/a b/ü.html");
        assert_eq!(local_url(path), "chat://files/tmp/a%20b/%C3%BC.html");
        assert_eq!(local_path(&local_url(path)).as_deref(), Some(path));
        assert_eq!(local_path("file:///tmp/x.html?v=1#top").as_deref(), Some(Path::new("/tmp/x.html")));
        assert_eq!(local_path("chat://files/tmp/../etc/passwd"), None);
        assert_eq!(local_path("https://example.com/"), None);
    }

    #[test]
    fn serves_only_what_was_opened() {
        let base = std::env::temp_dir().join(format!("chat-served-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("site/css")).unwrap();
        std::fs::create_dir_all(base.join("secret")).unwrap();
        std::fs::write(base.join("site/index.html"), "<h1>hi</h1>").unwrap();
        std::fs::write(base.join("site/css/app.css"), "h1{}").unwrap();
        std::fs::write(base.join("secret/key"), "shh").unwrap();
        let base = dunce::canonicalize(&base).unwrap();
        let allowed = Allowed::default();
        allowed.allow_url(&local_url(&base.join("site/index.html")));

        assert_eq!(get(&allowed, &local_url(&base.join("site/index.html"))), (200, "text/html; charset=utf-8".into(), "<h1>hi</h1>".into()));
        assert_eq!(get(&allowed, &local_url(&base.join("site/css/app.css"))).1, "text/css; charset=utf-8");
        // A folder serves its index page.
        assert_eq!(get(&allowed, &local_url(&base.join("site"))).2, "<h1>hi</h1>");
        assert_eq!(get(&allowed, &local_url(&base.join("secret/key"))).0, 403);
        assert_eq!(get(&allowed, &local_url(&base.join("site/nope.js"))).0, 404);
        // What was read is remembered, for reloading when it changes.
        assert!(allowed.was_served(&base.join("site/css/app.css")));
        assert!(!allowed.was_served(&base.join("secret/key")));
        assert_eq!(allowed.served_dirs().into_iter().collect::<Vec<_>>(), [base.join("site"), base.join("site/css")]);
        allowed.forget_served();
        assert!(!allowed.was_served(&base.join("site/index.html")));
        // Once its folder is opened too, a folder without an index lists what's in it.
        allowed.allow(&base);
        let (status, _, body) = get(&allowed, &local_url(&base.join("secret")));
        assert_eq!(status, 200);
        assert!(body.contains(">key</a>"), "{body}");
        let _ = std::fs::remove_dir_all(base);
    }
}
