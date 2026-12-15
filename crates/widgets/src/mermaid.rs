//! Mermaid diagrams in fenced ` ```mermaid ` blocks, laid out and drawn to SVG
//! in Rust (no browser), then to a PNG the way the file pane draws SVG files.
use crate::theme::Palette;
use resvg::{tiny_skia, usvg};
use std::{
    cell::RefCell,
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    sync::{Arc, LazyLock},
};

/// A drawing at twice its size, for sharpness, with the size it shows at.
#[derive(Clone)]
pub struct Picture {
    pub image: Arc<gpui::Image>,
    pub width: f32,
    pub height: f32,
}

/// How many diagrams are remembered before the cache starts over.
const KEPT: usize = 64;

thread_local! {
    /// Each diagram's drawing, by a hash of its source and the theme: laying
    /// one out again on every frame would be slow.
    static DIAGRAMS: RefCell<HashMap<u64, Option<Picture>>> = RefCell::default();
}

/// Whether a fence's language names Mermaid.
pub fn is_mermaid(lang: &str) -> bool {
    lang.eq_ignore_ascii_case("mermaid") || lang.eq_ignore_ascii_case("mmd")
}

/// `source` drawn as a diagram in the palette's light or dark, or `None` when
/// it doesn't parse.
pub fn diagram(source: &str, colors: &Palette) -> Option<Picture> {
    let mut hasher = DefaultHasher::new();
    (source, colors.dark, colors.panel).hash(&mut hasher);
    let key = hasher.finish();
    if let Some(hit) = DIAGRAMS.with_borrow(|c| c.get(&key).cloned()) {
        return hit;
    }
    let picture = draw(source, colors);
    DIAGRAMS.with_borrow_mut(|c| {
        if c.len() >= KEPT {
            c.clear();
        }
        c.insert(key, picture.clone());
    });
    picture
}

fn draw(source: &str, colors: &Palette) -> Option<Picture> {
    use mermaid_rs_renderer::{RenderOptions, Theme, render_with_options};
    let mut theme = if colors.dark { Theme::dark() } else { Theme::modern() };
    // On the page's own colour, so the diagram doesn't sit in a grey card.
    theme.background = format!("#{:06x}", colors.panel);
    // The parser can panic on input it doesn't expect; a broken diagram
    // shouldn't take the window down with it.
    let svg = std::panic::catch_unwind(|| render_with_options(source, RenderOptions { theme, ..RenderOptions::default() }))
        .ok()?
        .ok()?;
    svg_picture(&svg, None)
}

thread_local! {
    /// SVG files drawn for Markdown pages, by path, with the modification
    /// time they were drawn at so an edited file draws again.
    static FILES: RefCell<HashMap<std::path::PathBuf, (Option<std::time::SystemTime>, Option<Picture>)>> = RefCell::default();
}

/// The SVG file at `path`, drawn; `None` when it can't be read or drawn.
pub fn svg_file(path: &Path) -> Option<Picture> {
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if let Some(hit) = FILES.with_borrow(|c| c.get(path).filter(|(m, _)| *m == modified).map(|(_, p)| p.clone())) {
        return hit;
    }
    let picture = std::fs::read_to_string(path).ok().and_then(|text| svg_picture(&text, path.parent()));
    FILES.with_borrow_mut(|c| {
        if c.len() >= KEPT {
            c.clear();
        }
        c.insert(path.to_path_buf(), (modified, picture.clone()));
    });
    picture
}

/// An SVG document drawn to a PNG at twice its size. GPUI decodes SVG images
/// itself, but leaves their red and blue swapped, so it's drawn here instead.
pub fn svg_picture(svg: &str, resources_dir: Option<&Path>) -> Option<Picture> {
    static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    });
    const SCALE: f32 = 2.;
    let options = usvg::Options { resources_dir: resources_dir.map(Path::to_path_buf), fontdb: FONTS.clone(), ..Default::default() };
    let tree = usvg::Tree::from_str(svg, &options).ok()?;
    let size = tree.size();
    let (w, h) = ((size.width() * SCALE).ceil() as u32, (size.height() * SCALE).ceil() as u32);
    let mut pixmap = tiny_skia::Pixmap::new(w.clamp(1, 8192), h.clamp(1, 8192))?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(SCALE, SCALE), &mut pixmap.as_mut());
    let rgba: Vec<u8> = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    let mut png = Vec::new();
    image::RgbaImage::from_raw(pixmap.width(), pixmap.height(), rgba)?
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(Picture { image: Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, png)), width: size.width(), height: size.height() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_flowchart_and_refuses_nonsense() {
        let colors = Palette::for_tests(true);
        let picture = diagram("flowchart LR\n  A[Start] --> B{Ok?}\n  B -->|yes| C[Done]", &colors).expect("drawn");
        assert!(picture.width > 0. && picture.height > 0.);
        assert!(diagram("this is not a diagram", &colors).is_none());
    }

    #[test]
    fn knows_the_fence_names() {
        assert!(is_mermaid("mermaid") && is_mermaid("Mermaid") && is_mermaid("mmd"));
        assert!(!is_mermaid("markdown"));
    }
}
