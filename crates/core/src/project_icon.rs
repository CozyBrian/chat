//! Pictures a project could go by on the rail, found in its own files: app
//! icons (Xcode asset catalogs, Android launcher icons, Expo, Flutter, Tauri,
//! Electron), web icons (favicons, touch icons, web manifests, `<link rel=icon>`)
//! and logos (the README's, or a `logo.*` near the top).
//!
//! The walk is bounded and skips what `.gitignore` does, plus dependency and
//! build folders, so it stays quick enough to run each time the menu opens.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One picture to offer.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    /// The project's own file, as found.
    pub path: PathBuf,
    /// What kind of icon it is, such as "Favicon" or "iOS app icon".
    pub kind: &'static str,
    /// Higher is the better guess.
    score: i32,
}

/// How many to offer at most.
const LIMIT: usize = 6;
/// How many files and folders one root's walk looks at before it gives up.
const BUDGET: usize = 40_000;
/// Folders never worth going into, ignored or not.
const SKIP: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "out",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".output",
    "Pods",
    "DerivedData",
    "vendor",
    "venv",
    ".venv",
    "__pycache__",
    ".gradle",
    "coverage",
    "intermediates",
    "generated",
    "Carthage",
    ".dart_tool",
    ".build",
    "bower_components",
];
const PICTURES: &[&str] = &["png", "svg", "ico", "icns", "jpg", "jpeg", "webp", "gif"];

/// Pictures the project in `roots` could use, best guess first.
pub fn suggest(roots: &[PathBuf]) -> Vec<Suggestion> {
    let mut found = Vec::new();
    for root in roots {
        scan(root, &mut found);
        if let Some(path) = readme_logo(root) {
            let score = 75 + svg_bonus(&path.to_string_lossy());
            found.push(Suggestion { path, kind: "README logo", score });
        }
    }
    rank(found)
}

/// Best first, one of each picture (the same favicon is often in two places).
fn rank(mut found: Vec<Suggestion>) -> Vec<Suggestion> {
    found.retain(|s| s.path.is_file());
    // In a monorepo the project's own icon sits nearer the top than its parts':
    // each level down costs a little, though not enough to change kind.
    let depth = |s: &Suggestion| s.path.components().count() as i32;
    let shallowest = found.iter().map(depth).min().unwrap_or(0);
    let rank = |s: &Suggestion| s.score - 3 * (depth(s) - shallowest).min(4);
    found.sort_by(|a, b| rank(b).cmp(&rank(a)).then_with(|| depth(a).cmp(&depth(b))));
    let mut seen_paths = HashSet::new();
    let mut seen_bytes = HashSet::new();
    found
        .into_iter()
        .filter(|s| seen_paths.insert(dunce::canonicalize(&s.path).unwrap_or_else(|_| s.path.clone())))
        .filter(|s| fingerprint(&s.path).is_none_or(|f| seen_bytes.insert(f)))
        .take(LIMIT)
        .collect()
}

/// Enough of a file to tell copies apart: its length and a hash of its bytes.
fn fingerprint(path: &Path) -> Option<(u64, u64)> {
    use std::hash::{Hash, Hasher};
    let len = std::fs::metadata(path).ok()?.len();
    if len > 4 << 20 {
        return Some((len, 0));
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::fs::read(path).ok()?.hash(&mut hasher);
    Some((len, hasher.finish()))
}

fn scan(root: &Path, found: &mut Vec<Suggestion>) {
    let walk = ignore::WalkBuilder::new(root)
        .hidden(false)
        .max_depth(Some(10))
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            let dir = e.file_type().is_some_and(|t| t.is_dir());
            // Dot folders hold no icons, bar a README's logo under `.github`.
            !(dir && (SKIP.contains(&name.as_ref()) || (name.starts_with('.') && name != ".github")))
        })
        .build();
    for entry in walk.flatten().take(BUDGET) {
        let path = entry.path();
        let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
        let depth = entry.depth();
        if is_dir {
            folder(path, found);
        } else {
            file(root, path, depth, found);
        }
    }
}

/// Icons that are a folder of pictures: Xcode's asset catalogs and Icon Composer files.
fn folder(path: &Path, found: &mut Vec<Suggestion>) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if name.ends_with(".appiconset") && path.parent().is_some_and(|p| p.extension().is_some_and(|e| e == "xcassets")) {
        let Some((best, mac)) = appiconset(path) else { return };
        // The main AppIcon over its variants (AppIcon-Beta and such).
        let main = name == "AppIcon.appiconset";
        let kind = if mac { "macOS app icon" } else { "iOS app icon" };
        found.push(Suggestion { path: best, kind, score: 100 + if main { 5 } else { 0 } });
    } else if name.ends_with(".icon") && path.join("icon.json").is_file() {
        // Icon Composer: its layers are under Assets; the largest stands for it.
        if let Some(best) = largest(&path.join("Assets")) {
            found.push(Suggestion { path: best, kind: "App icon", score: 102 });
        }
    }
}

/// The largest picture an `.appiconset` lists, and whether it's a Mac one.
fn appiconset(dir: &Path) -> Option<(PathBuf, bool)> {
    let contents: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("Contents.json")).ok()?).ok()?;
    let mut best: Option<(f32, PathBuf)> = None;
    let mut mac = false;
    for image in contents["images"].as_array()? {
        let Some(file) = image["filename"].as_str() else { continue };
        let path = dir.join(file);
        if !path.is_file() {
            continue;
        }
        mac |= image["idiom"].as_str() == Some("mac");
        // "1024x1024" at "2x" is 2048 across.
        let points = image["size"].as_str().and_then(|s| s.split('x').next()?.parse::<f32>().ok()).unwrap_or(0.);
        let scale = image["scale"].as_str().and_then(|s| s.trim_end_matches('x').parse::<f32>().ok()).unwrap_or(1.);
        // Dark and tinted variants come after the plain one; keep the plain one.
        let tinted = image["appearances"].as_array().is_some_and(|a| !a.is_empty());
        let px = points * scale - if tinted { 0.5 } else { 0. };
        if best.as_ref().is_none_or(|(b, _)| px > *b) {
            best = Some((px, path));
        }
    }
    best.map(|(_, path)| (path, mac)).or_else(|| largest(dir).map(|p| (p, false)))
}

/// The biggest picture file directly in `dir`, by size on disk.
fn largest(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| picture(p))
        .max_by_key(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
}

fn picture(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| PICTURES.contains(&e.to_ascii_lowercase().as_str()))
}

fn file(root: &Path, path: &Path, depth: usize, found: &mut Vec<Suggestion>) {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else { return };
    let parent = path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let mut push = |path: PathBuf, kind: &'static str, score: i32| found.push(Suggestion { path, kind, score });

    // Files that point at an icon.
    match name.as_str() {
        "index.html" | "app.html" | "_document.tsx" | "_document.jsx" | "root.tsx" | "__root.tsx" | "layout.tsx" => {
            for (href, rel) in html_icons(path) {
                if let Some(icon) = web_path(root, path, &href) {
                    let (kind, score) = if rel.contains("apple") { ("Apple touch icon", 84) } else { ("Favicon", 80) };
                    push(icon, kind, score + svg_bonus(&href));
                }
            }
        }
        "manifest.json" | "site.webmanifest" | "manifest.webmanifest" => {
            if let Some((icon, kind)) = manifest_icon(root, path) {
                push(icon, kind, if kind == "Extension icon" { 95 } else { 86 });
            }
        }
        "app.json" | "app.config.json" => {
            if let Some(icon) = expo_icon(path) {
                push(icon, "Expo app icon", 98);
            }
        }
        "pubspec.yaml" => {
            if let Some(icon) = yaml_value(path, "image_path").map(|v| path.with_file_name(v)) {
                push(icon, "Flutter launcher icon", 98);
            }
        }
        "cargo.toml" => {
            // cargo-bundle's `[package.metadata.bundle] icon = [...]`.
            if let Some(icon) = cargo_bundle_icon(path) {
                push(icon, "App icon", 90);
            }
        }
        _ => {}
    }
    if !picture(path) {
        return;
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let under = |dir: &str| path.ancestors().skip(1).any(|a| a.file_name().is_some_and(|n| n == dir));

    // Android: the Play Store icon, else the densest launcher icon.
    if stem == "ic_launcher-playstore" || stem == "ic_launcher-web" {
        return push(path.into(), "Android app icon", 99);
    }
    if parent.starts_with("mipmap-") && (stem == "ic_launcher" || stem == "ic_launcher_round" || stem == "ic_launcher_foreground") {
        let density = ["xxxhdpi", "xxhdpi", "xhdpi", "hdpi", "mdpi"].iter().position(|d| parent.contains(d)).unwrap_or(5) as i32;
        let round = if stem == "ic_launcher" { 0 } else { 1 };
        return push(path.into(), "Android app icon", 97 - density - round);
    }
    // Tauri, Electron and other desktop apps.
    if under("src-tauri") && parent == "icons" && matches!(name.as_str(), "icon.png" | "128x128@2x.png" | "icon.icns") {
        return push(path.into(), "Tauri app icon", 96 - (ext != "png") as i32);
    }
    if ext == "icns" && depth <= 4 {
        // One at the top is all but surely the project's own app's.
        return push(path.into(), "macOS app icon", if depth <= 2 { 100 } else { 92 });
    }
    if stem == "icon" && matches!(parent.as_str(), "build" | "buildresources" | "resources" | "assets" | "icons" | "icon") {
        return push(path.into(), "App icon", 88);
    }
    // Next.js' file conventions: app/icon.png, app/apple-icon.png, app/favicon.ico.
    if parent == "app" && (stem == "icon" || stem == "apple-icon") {
        return push(path.into(), if stem == "icon" { "Favicon" } else { "Apple touch icon" }, 83 + svg_bonus(&name));
    }
    // Web icons by their usual names, wherever they sit.
    let web = matches!(parent.as_str(), "public" | "static" | "assets" | "www" | "web" | "img" | "images" | "icons" | "favicons" | "app")
        || depth <= 1;
    if web {
        match stem.as_str() {
            "apple-touch-icon" | "apple-touch-icon-precomposed" | "apple-icon" => return push(path.into(), "Apple touch icon", 84),
            "android-chrome-512x512" | "pwa-512x512" | "icon-512" | "icon-512x512" | "logo512" | "maskable-icon-512x512" => {
                return push(path.into(), "Web app icon", 85);
            }
            "favicon" => return push(path.into(), "Favicon", 80 + svg_bonus(&name)),
            "icon" => return push(path.into(), "Icon", 78 + svg_bonus(&name)),
            _ => {}
        }
    }
    // Logos: logo.svg, app-logo.png, logo-mark.svg and such, near the top.
    let logo = stem == "logo" || stem.starts_with("logo-") || stem.starts_with("logo_") || stem.ends_with("-logo") || stem.ends_with("_logo");
    if logo && depth <= 4 && ext != "ico" {
        // A wordmark or a dark variant makes a poorer square than the mark itself.
        let worse = ["wordmark", "text", "full", "horizontal", "banner", "dark", "white", "black"].iter().any(|w| stem.contains(w));
        return push(path.into(), "Logo", 70 - depth as i32 - if worse { 6 } else { 0 } + svg_bonus(&name));
    }
}

/// SVGs stay sharp at any size, so they edge out bitmaps of the same kind.
fn svg_bonus(name: &str) -> i32 {
    name.to_ascii_lowercase().ends_with(".svg") as i32
}

/// Each `<link rel="…icon…" href="…">` in an HTML (or JSX) file: its href and rel.
fn html_icons(path: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let mut out = Vec::new();
    for tag in text.split('<').filter(|t| t.trim_start().to_ascii_lowercase().starts_with("link")) {
        let tag = tag.split('>').next().unwrap_or(tag);
        let (Some(rel), Some(href)) = (attribute(tag, "rel"), attribute(tag, "href")) else { continue };
        if rel.to_ascii_lowercase().contains("icon") && !href.contains("{") {
            out.push((href, rel.to_ascii_lowercase()));
        }
    }
    out
}

/// An attribute's value in a tag, quoted either way.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(name).map(|i| i + from) {
        from = at + name.len();
        // A whole word: not the `rel` in `data-rel`.
        if at > 0 && !lower.as_bytes()[at - 1].is_ascii_whitespace() {
            continue;
        }
        let rest = tag[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        let quote = rest.chars().next()?;
        if quote != '"' && quote != '\'' {
            continue;
        }
        return rest[1..].split(quote).next().map(str::to_string);
    }
    None
}

/// Where a web page's `href` lands in the project. Root-relative paths are
/// served from a public folder (`public/`, `static/`) beside the page or above it.
fn web_path(root: &Path, page: &Path, href: &str) -> Option<PathBuf> {
    if href.contains("://") || href.starts_with("data:") || href.starts_with("//") {
        return None;
    }
    let href = href.split(['?', '#']).next()?;
    if let Some(rest) = href.strip_prefix('/') {
        let mut dir = page.parent();
        while let Some(d) = dir {
            for public in ["public", "static", "", "src/public", "assets"] {
                let candidate = d.join(public).join(rest);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            if d == root {
                break;
            }
            dir = d.parent();
        }
        None
    } else {
        let candidate = page.parent()?.join(href.trim_start_matches("./"));
        candidate.is_file().then_some(candidate)
    }
}

/// The largest icon a web app or browser extension manifest lists.
fn manifest_icon(root: &Path, path: &Path) -> Option<(PathBuf, &'static str)> {
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    // An extension's manifest has a version and maps sizes to paths.
    if json.get("manifest_version").is_some() {
        let icons = json["icons"].as_object()?;
        let (_, file) = icons.iter().filter_map(|(size, file)| Some((size.parse::<u32>().ok()?, file.as_str()?))).max_by_key(|(s, _)| *s)?;
        let icon = path.parent()?.join(file);
        return icon.is_file().then_some((icon, "Extension icon"));
    }
    let size = |icon: &serde_json::Value| {
        let sizes = icon["sizes"].as_str().unwrap_or("");
        if sizes == "any" {
            return u32::MAX;
        }
        sizes.split_whitespace().filter_map(|s| s.split('x').next()?.parse::<u32>().ok()).max().unwrap_or(0)
    };
    let best = json["icons"].as_array()?.iter().filter(|i| i["src"].is_string()).max_by_key(|i| size(i))?;
    let src = best["src"].as_str()?;
    // Manifests are served from the public folder, so "/x.png" and "x.png" are beside it.
    let icon = web_path(root, path, src).or_else(|| {
        let beside = path.parent()?.join(src.trim_start_matches('/'));
        beside.is_file().then_some(beside)
    })?;
    Some((icon, "Web app icon"))
}

/// `expo.icon` in an Expo app.json, or the adaptive icon's foreground.
fn expo_icon(path: &Path) -> Option<PathBuf> {
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let expo = json.get("expo").unwrap_or(&json);
    let icon = expo["icon"].as_str().or_else(|| expo["ios"]["icon"].as_str()).or_else(|| expo["android"]["adaptiveIcon"]["foregroundImage"].as_str())?;
    let icon = path.parent()?.join(icon.trim_start_matches("./"));
    icon.is_file().then_some(icon)
}

/// A `key: value` line's value in a YAML file, unquoted; good enough for
/// flutter_launcher_icons' `image_path`.
fn yaml_value(path: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().find(|l| l.trim_start().starts_with(&format!("{key}:")))?;
    let value = line.split_once(':')?.1.trim().trim_matches(['"', '\'']);
    (!value.is_empty()).then(|| value.to_string())
}

/// The largest picture in cargo-bundle's icon list.
fn cargo_bundle_icon(path: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(path).ok()?;
    let section = text.split("[package.metadata.bundle]").nth(1)?;
    let section = section.split("\n[").next()?;
    let line = section.lines().find(|l| l.trim_start().starts_with("icon"))?;
    let dir = path.parent()?;
    line.split('"')
        .skip(1)
        .step_by(2)
        .map(|f| dir.join(f))
        .filter(|p| p.is_file())
        .max_by_key(|p| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
}

/// The README's logo: the first picture it shows whose path says logo or icon.
fn readme_logo(root: &Path) -> Option<PathBuf> {
    let readme = ["README.md", "readme.md", "Readme.md", "README.markdown"].iter().map(|n| root.join(n)).find(|p| p.is_file())?;
    let text = std::fs::read_to_string(readme).ok()?;
    // Pictures at the top are the project's own; further down they're screenshots.
    let head: String = text.lines().take(40).collect::<Vec<_>>().join("\n");
    let mut sources = Vec::new();
    for tag in head.split('<').filter(|t| t.to_ascii_lowercase().starts_with("img") || t.to_ascii_lowercase().starts_with("source")) {
        sources.extend(attribute(tag, "src").or_else(|| attribute(tag, "srcset")));
    }
    for part in head.split("](").skip(1) {
        sources.extend(part.split([')', ' ']).next().map(str::to_string));
    }
    sources.into_iter().find_map(|src| {
        let lower = src.to_ascii_lowercase();
        if !(lower.contains("logo") || lower.contains("icon")) || src.contains("://") {
            return None;
        }
        let path = root.join(src.trim_start_matches("./").trim_start_matches('/'));
        (path.is_file() && picture(&path)).then_some(path)
    })
}

/// A file GPUI can draw for `path`: itself, or, for `.ico` and `.icns`, a PNG
/// made from it once and kept in the cache until the original changes.
pub fn drawable(path: &Path) -> Option<PathBuf> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    if !matches!(ext.as_str(), "ico" | "icns") {
        return path.is_file().then(|| path.to_path_buf());
    }
    use std::hash::{Hash, Hasher};
    let home = std::env::var_os("HOME")?;
    let cache = PathBuf::from(home).join("Library/Caches/Chat/project-icons");
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    let out = cache.join(format!("{:016x}.png", hasher.finish()));
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    if out.is_file() && modified(&out) >= modified(path) {
        return Some(out);
    }
    std::fs::create_dir_all(&cache).ok()?;
    let ok = Command::new("sips")
        .args(["-s", "format", "png", "-Z", "128"])
        .arg(path)
        .arg("--out")
        .arg(&out)
        .output()
        .is_ok_and(|o| o.status.success());
    (ok && out.is_file()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &[u8])]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("project-icon-{}-{}", std::process::id(), rand::random::<u32>()));
        for (path, bytes) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        dir
    }
    fn kinds(dir: &Path) -> Vec<(String, &'static str)> {
        suggest(&[dir.to_path_buf()])
            .into_iter()
            .map(|s| (s.path.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"), s.kind))
            .collect()
    }

    #[test]
    fn web_app_icons_from_the_page_and_manifest() {
        let dir = project(&[
            ("index.html", br#"<head><link rel="icon" type="image/svg+xml" href="/vite.svg"><link rel="apple-touch-icon" href="/touch.png"></head>"#),
            ("public/vite.svg", b"<svg/>"),
            ("public/touch.png", b"touch"),
            ("public/manifest.json", br#"{"icons":[{"src":"/i192.png","sizes":"192x192"},{"src":"/i512.png","sizes":"512x512"}]}"#),
            ("public/i192.png", b"192"),
            ("public/i512.png", b"512"),
            ("node_modules/pkg/favicon.ico", b"nope"),
        ]);
        let found = kinds(&dir);
        assert_eq!(found[0], ("public/i512.png".into(), "Web app icon"));
        assert!(found.contains(&("public/touch.png".into(), "Apple touch icon")));
        assert!(found.contains(&("public/vite.svg".into(), "Favicon")));
        assert!(!found.iter().any(|(p, _)| p.contains("node_modules")));
    }

    #[test]
    fn mobile_app_icons_outrank_web_ones() {
        let dir = project(&[
            (
                "ios/App/Assets.xcassets/AppIcon.appiconset/Contents.json",
                br#"{"images":[{"filename":"a.png","idiom":"iphone","size":"60x60","scale":"3x"},{"filename":"b.png","idiom":"universal","size":"1024x1024","scale":"1x"}]}"#,
            ),
            ("ios/App/Assets.xcassets/AppIcon.appiconset/a.png", b"small"),
            ("ios/App/Assets.xcassets/AppIcon.appiconset/b.png", b"big"),
            ("android/app/src/main/res/mipmap-hdpi/ic_launcher.png", b"hdpi"),
            ("android/app/src/main/res/mipmap-xxxhdpi/ic_launcher.png", b"xxxhdpi"),
            ("web/favicon.png", b"fav"),
        ]);
        let found = kinds(&dir);
        assert_eq!(found[0], ("ios/App/Assets.xcassets/AppIcon.appiconset/b.png".into(), "iOS app icon"));
        assert_eq!(found[1], ("android/app/src/main/res/mipmap-xxxhdpi/ic_launcher.png".into(), "Android app icon"));
        assert_eq!(found.last().unwrap().1, "Favicon");
    }

    #[test]
    fn copies_of_one_picture_are_offered_once() {
        let dir = project(&[("public/favicon.png", b"same"), ("static/favicon.png", b"same"), ("logo.svg", b"<svg/>")]);
        let found = kinds(&dir);
        assert_eq!(found.iter().filter(|(_, k)| *k == "Favicon").count(), 1);
        assert!(found.contains(&("logo.svg".into(), "Logo")));
    }

    #[test]
    fn expo_flutter_and_readme_logos() {
        let dir = project(&[
            ("app.json", br#"{"expo":{"icon":"./assets/app-icon.png"}}"#),
            ("assets/app-icon.png", b"expo"),
            ("pubspec.yaml", b"flutter_launcher_icons:\n  image_path: \"art/launcher.png\"\n"),
            ("art/launcher.png", b"flutter"),
            ("README.md", b"<p align=center><img src=\"./docs/brand/mark-logo.png\" width=80></p>\n# Thing"),
            ("docs/brand/mark-logo.png", b"readme"),
        ]);
        let found = kinds(&dir);
        assert!(found.contains(&("assets/app-icon.png".into(), "Expo app icon")));
        assert!(found.contains(&("art/launcher.png".into(), "Flutter launcher icon")));
        assert!(found.contains(&("docs/brand/mark-logo.png".into(), "README logo")));
    }

    #[test]
    fn attributes_in_either_quote() {
        assert_eq!(attribute(r#"link rel='icon' href="/a.ico""#, "href").as_deref(), Some("/a.ico"));
        assert_eq!(attribute(r#"link data-rel="x" rel="icon""#, "rel").as_deref(), Some("icon"));
    }
}
