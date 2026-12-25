//! A small GitHub-flavoured Markdown renderer for what agents write, carried over
//! from Gitflow without its image loading. It draws inline code in the monospace
//! font (GPUI highlights can't switch fonts, so text is built from runs) and
//! spaces blocks itself.
use super::ui::{col, row};
use crate::theme::Palette;
use gpui::prelude::FluentBuilder;
use gpui::*;
use markdown::mdast::{AlignKind, Node};
use std::{cell::Cell, ops::Range};

/// How source newlines inside a paragraph read: Markdown files treat them as
/// spaces; chat messages treat them as line breaks.
#[derive(Clone, Copy, PartialEq)]
pub enum Breaks {
    #[allow(dead_code)]
    Soft,
    Hard,
}

struct Ctx {
    id: SharedString,
    next: Cell<usize>,
    colors: Palette,
    mono: SharedString,
    mono_size: Pixels,
    breaks: Breaks,
    /// Where selections are tracked, and the block this text is.
    select: Option<(super::select::Shared, usize)>,
    segment: Cell<usize>,
    on_link: Option<OnLink>,
    /// Where the text ends, when it ends inside an unclosed code fence: the
    /// code block reaching it is still streaming in.
    open_fence_end: Option<usize>,
    /// The Markdown file's folder, when drawing a file rather than a message.
    base: Option<std::rc::Rc<std::path::Path>>,
}

/// What clicking a link does; without one, only web and mail links open.
pub type OnLink = std::rc::Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// How agents link to a thread: `[its title](chat://thread/<id>)`, by the
/// thread's saved id. Drawn as a chip with the thread's name now.
pub const THREAD_LINK: &str = "chat://thread/";

/// The thread a `chat://thread/<id>` link points to.
pub fn thread_link(url: &str) -> Option<i64> {
    url.strip_prefix(THREAD_LINK)?.trim_end_matches('/').parse().ok()
}

thread_local! {
    /// Every thread's name by its saved id, as the app last told us.
    static THREAD_NAMES: std::cell::RefCell<std::collections::HashMap<i64, SharedString>> = Default::default();
}

/// Tell thread links what each thread is called now.
pub fn set_thread_names(names: std::collections::HashMap<i64, SharedString>) {
    THREAD_NAMES.with_borrow_mut(|n| *n = names);
}

/// Whether `url` belongs in the browser (or mail client) rather than the app.
pub fn is_web(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:")
}

impl Ctx {
    /// Draw `styled` as `child`, selectable when the text is in the transcript.
    fn selectable(&self, layout: TextLayout, text: SharedString, child: AnyElement) -> AnyElement {
        let Some((state, block)) = &self.select else {
            return child;
        };
        let n = self.segment.get();
        self.segment.set(n + 1);
        let color = Hsla::from(rgb(self.colors.blue)).opacity(0.28);
        super::select::selectable(state, (*block, n), layout, text, child, color).into_any_element()
    }
    fn id(&self, what: &str) -> ElementId {
        let n = self.next.get();
        self.next.set(n + 1);
        ElementId::Name(format!("{}/{what}{n}", self.id).into())
    }
}

#[derive(Clone, Default)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: Option<String>,
    /// Part of a mention chip, which draws its own background and border.
    chip: bool,
}

/// One paragraph's worth of styled text, with link ranges for click handling.
#[derive(Default)]
struct Inline {
    text: String,
    runs: Vec<(usize, Style)>,
    links: Vec<(Range<usize>, String)>,
    /// Mentions drawn as chips: their range and icon.
    chips: Vec<(Range<usize>, SharedString)>,
    /// Chips standing for comments, which show what was said when hovered.
    comments: Vec<(Range<usize>, crate::mention::Comment)>,
    /// Chips standing for pictures, which show them when hovered.
    chip_images: Vec<(Range<usize>, std::path::PathBuf)>,
    /// Images drawn below the text: as written, and where they are.
    images: Vec<(String, Picture, Sizing)>,
    /// How an HTML block asked its contents to line up, as `<p align="center">`.
    align: Align,
    /// Whether file paths written as plain text become links.
    autolink: bool,
    /// The folder relative image paths are found from: the Markdown file's own.
    base: Option<std::rc::Rc<std::path::Path>>,
}

impl Inline {
    fn push(&mut self, s: &str, style: &Style) {
        if s.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(s);
        self.runs.push((s.len(), style.clone()));
        if let Some(url) = &style.link {
            match self.links.last_mut() {
                Some((r, u)) if u == url && r.end == start => r.end = self.text.len(),
                _ => self.links.push((start..self.text.len(), url.clone())),
            }
        }
    }
    /// `s`, with any file paths in it linked to themselves.
    fn push_linking_paths(&mut self, s: &str, style: &Style) {
        if !self.autolink || style.link.is_some() || style.chip {
            return self.push(s, style);
        }
        let mut at = 0;
        for span in path_spans(s) {
            self.push(&s[at..span.start], style);
            self.push(&s[span.clone()], &Style { link: Some(s[span.clone()].to_string()), ..style.clone() });
            at = span.end;
        }
        self.push(&s[at..], style);
    }
    fn walk(&mut self, nodes: &[Node], style: &Style, breaks: Breaks) {
        for n in nodes {
            match n {
                Node::Text(t) => match breaks {
                    Breaks::Soft => self.push_linking_paths(&t.value.replace('\n', " "), style),
                    Breaks::Hard => self.push_linking_paths(&t.value, style),
                },
                Node::Break(_) => self.push("\n", style),
                Node::InlineCode(c) => {
                    let code = Style { code: true, ..style.clone() };
                    match spaced_path(&c.value) {
                        Some(path) if self.autolink && style.link.is_none() && !style.chip => {
                            self.push(&c.value, &Style { link: Some(path.to_string()), ..code })
                        }
                        _ => self.push_linking_paths(&c.value, &code),
                    }
                }
                Node::Strong(s) => self.walk(
                    &s.children,
                    &Style {
                        bold: true,
                        ..style.clone()
                    },
                    breaks,
                ),
                Node::Emphasis(e) => self.walk(
                    &e.children,
                    &Style {
                        italic: true,
                        ..style.clone()
                    },
                    breaks,
                ),
                Node::Delete(d) => self.walk(
                    &d.children,
                    &Style {
                        strike: true,
                        ..style.clone()
                    },
                    breaks,
                ),
                // A mention from the composer: `[name](<chip:icon|sent>)`.
                Node::Link(l) if l.url.starts_with("chip:") => {
                    let target = &l.url["chip:".len()..];
                    let (icon, image) = crate::mention::read_chip_icon(target.split('|').next().unwrap_or_default());
                    // Sent before chips kept their picture: an image's own path.
                    let image = image.or_else(|| target.split_once('|').and_then(|(_, r)| crate::agent::local_image(r.strip_prefix('@')?)));
                    let icon = icon.to_string();
                    let mut name = Inline::default();
                    name.walk(&l.children, &Style::default(), Breaks::Soft);
                    let start = self.text.len();
                    let chip = Style { chip: true, ..Style::default() };
                    let shown = name.text.replace(' ', "\u{a0}");
                    self.push(&format!("{}{shown}{}", CHIP_LEAD, CHIP_TRAIL), &chip);
                    self.chips.push((start..self.text.len(), icon.into()));
                    if let Some(comment) = l.url.split_once('|').and_then(|(_, r)| crate::mention::Comment::from_reference(r)) {
                        self.comments.push((start..self.text.len(), comment));
                    } else if let Some(image) = image {
                        self.chip_images.push((start..self.text.len(), image));
                    }
                }
                // Another thread, by its name now; struck through once it's gone.
                Node::Link(l) if let Some(id) = thread_link(&l.url) => {
                    let name = THREAD_NAMES.with_borrow(|n| n.get(&id).cloned());
                    let shown = match &name {
                        Some(name) if !name.trim().is_empty() => name.to_string(),
                        Some(_) => "Untitled thread".to_string(),
                        None => {
                            let mut written = Inline::default();
                            written.walk(&l.children, &Style::default(), Breaks::Soft);
                            if written.text.trim().is_empty() { format!("thread {id}") } else { written.text }
                        }
                    };
                    let start = self.text.len();
                    let chip = Style { chip: true, link: name.is_some().then(|| l.url.clone()), strike: name.is_none(), ..Style::default() };
                    self.push(&format!("{}{}{}", CHIP_LEAD, shown.replace(' ', "\u{a0}"), CHIP_TRAIL), &chip);
                    self.chips.push((start..self.text.len(), "app-icons/message.svg".into()));
                }
                Node::Link(l) => self.walk(
                    &l.children,
                    &Style {
                        link: Some(l.url.clone()),
                        ..style.clone()
                    },
                    breaks,
                ),
                Node::LinkReference(l) => self.walk(&l.children, style, breaks),
                Node::Image(i) if let Some(picture) = Picture::find(&i.url, &i.alt, self.base.as_deref()) => self.images.push((i.url.clone(), picture, Sizing::default())),
                Node::Image(i) => self.push(
                    &format!("[{}]", if i.alt.is_empty() { "image" } else { &i.alt }),
                    &Style {
                        link: Some(i.url.clone()),
                        ..style.clone()
                    },
                ),
                Node::Html(h) => {
                    let lower = h.value.to_ascii_lowercase();
                    if lower.starts_with("<br") {
                        self.push("\n", style);
                    }
                    for (src, alt, sizing) in html_images(&h.value) {
                        if let Some(picture) = Picture::find(&src, &alt, self.base.as_deref()) {
                            self.images.push((src, picture, sizing));
                        }
                    }
                }
                other => {
                    if let Some(children) = other.children() {
                        self.walk(children, style, breaks);
                    }
                }
            }
        }
    }
    /// A line break before the `chip`th chip, everything after it moved along.
    fn break_before_chip(&mut self, chip: usize) {
        let Some(at) = self.chips.get(chip).map(|(r, _)| r.start) else { return };
        // Already at a line's start: nothing to do.
        if at == 0 || self.text[..at].ends_with('\n') {
            return;
        }
        // The space before the chip would only trail the line.
        let cut = if self.text[..at].ends_with(' ') { at - 1 } else { at };
        self.text.replace_range(cut..at, "\n");
        let shift = 1 - (at - cut) as isize;
        let moved = |i: usize| if i >= at { (i as isize + shift) as usize } else { i };
        let mut runs = Vec::new();
        let mut end = 0;
        for (len, style) in self.runs.drain(..) {
            let (start, stop) = (end, end + len);
            end = stop;
            if stop <= cut || start >= at {
                runs.push((len, style));
                // With no space to drop, the break goes between two runs.
                if stop == cut && cut == at {
                    runs.push((1, Style::default()));
                }
            } else {
                // The run holding the dropped space ends at the break.
                if cut > start {
                    runs.push((cut - start, style.clone()));
                }
                runs.push((1, Style::default()));
                if stop > at {
                    runs.push((stop - at, style));
                }
            }
        }
        self.runs = runs;
        for r in self.links.iter_mut().map(|(r, _)| r).chain(self.chips.iter_mut().map(|(r, _)| r)).chain(self.comments.iter_mut().map(|(r, _)| r))
            .chain(self.chip_images.iter_mut().map(|(r, _)| r))
        {
            *r = moved(r.start)..moved(r.end);
        }
    }
    fn element(mut self, cx: &Ctx) -> AnyElement {
        let images = std::mem::take(&mut self.images);
        if images.is_empty() {
            return self.text_element(cx);
        }
        let align = self.align;
        let text = (!self.text.trim().is_empty()).then(|| {
            let text = self.text_element(cx);
            match align {
                Align::Left => text,
                Align::Center => div().w_full().text_center().child(text).into_any_element(),
                Align::Right => div().w_full().text_right().child(text).into_any_element(),
            }
        });
        // A Markdown file lays its images out as GitHub does: each at its own
        // size (or the one its tag asks for), no wider than the page, side by
        // side while they fit.
        if cx.base.is_some() {
            let pictures = row()
                .w_full()
                .flex_wrap()
                .gap_1()
                .map(|d| match align {
                    Align::Left => d,
                    Align::Center => d.justify_center(),
                    Align::Right => d.justify_end(),
                })
                .children(images.into_iter().map(|(url, picture, sizing)| page_image(url, picture, sizing, cx)));
            return col().w_full().gap_2().children(text).child(pictures).into_any_element();
        }
        col()
            .w_full()
            .gap_2()
            .children(text)
            .children(images.into_iter().map(|(url, picture, _)| match picture {
                Picture::Local(path) => image(url, path, cx.id("image"), cx.colors, cx.on_link.clone(), None),
                Picture::Svg(path) => svg_image(&path, cx),
                Picture::Web(alt) => WebImage { id: cx.id("image"), url, alt, colors: cx.colors, on_link: cx.on_link.clone(), page: None }.into_any_element(),
            }))
            .into_any_element()
    }
    fn text_element(mut self, cx: &Ctx) -> AnyElement {
        let colors = cx.colors;
        // Chips that wouldn't fit at the end of their line last time start the next.
        let key = chip_key(&cx.id.to_string(), &self.text);
        if !self.chips.is_empty() {
            let breaks = CHIP_BREAKS.with_borrow(|b| b.get(&key).map(|(_, chips)| chips.clone()).unwrap_or_default());
            for &chip in breaks.iter().rev() {
                self.break_before_chip(chip);
            }
        }
        let runs = self
            .runs
            .iter()
            .map(|(len, s)| TextRun {
                len: *len,
                font: Font {
                    family: if s.code || s.chip { cx.mono.clone() } else { crate::theme::ui_font() },
                    features: FontFeatures::default(),
                    fallbacks: None,
                    weight: if s.bold {
                        FontWeight::SEMIBOLD
                    } else if s.code || s.chip {
                        crate::theme::mono_weight()
                    } else {
                        FontWeight::NORMAL
                    },
                    style: if s.italic { FontStyle::Italic } else { FontStyle::Normal },
                },
                color: rgb(if s.link.is_some() && !s.chip {
                    colors.blue
                } else {
                    colors.text
                })
                .into(),
                // A chip's fill is its pill, drawn by `Chips`; a run's would be square.
                background_color: s.code.then(|| rgb(colors.hover).into()),
                underline: s.link.as_ref().filter(|_| !s.chip).map(|_| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(Hsla::from(rgb(colors.blue)).opacity(0.4)),
                    wavy: false,
                }),
                strikethrough: s.strike.then(|| StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                }),
            })
            .collect::<Vec<_>>();
        let text = SharedString::from(self.text);
        let styled = StyledText::new(text.clone()).with_runs(runs);
        let layout = styled.layout().clone();
        let chips = std::mem::take(&mut self.chips);
        // What each chip shows while it's hovered: what was said, or its picture.
        let peeks: Vec<Option<Peek>> = chips
            .iter()
            .map(|(r, _)| {
                let comment = self.comments.iter().find(|(c, _)| c == r).map(|(_, c)| Peek::Comment(c.clone()));
                comment.or_else(|| self.chip_images.iter().find(|(c, _)| c == r).map(|(_, p)| Peek::Image(p.clone())))
            })
            .collect();
        let wrap = |child: AnyElement| -> AnyElement {
            if chips.is_empty() {
                return child;
            }
            Chips {
                child,
                key,
                layout: layout.clone(),
                chips: chips.clone(),
                peeks: peeks.clone(),
                fill: rgb(colors.hover).into(),
                border: rgb(colors.border).into(),
                ink: rgb(colors.muted).into(),
                hitbox: None,
                preview: None,
            }
            .into_any_element()
        };
        if self.links.is_empty() {
            return cx.selectable(layout.clone(), text, wrap(styled.into_any_element()));
        }
        let (ranges, urls): (Vec<_>, Vec<_>) = self.links.into_iter().unzip();
        let on_link = cx.on_link.clone();
        let linked = InteractiveText::new(cx.id("text"), styled).on_click(ranges, move |ix, window, cx| {
            let Some(url) = urls.get(ix) else { return };
            match &on_link {
                Some(f) => f(url, window, cx),
                None if is_web(url) => cx.open_url(url),
                None => {}
            }
        });
        cx.selectable(layout.clone(), text, wrap(linked.into_any_element()))
    }
}

/// What a chip shows above itself while it's hovered.
#[derive(Clone)]
enum Peek {
    Comment(crate::mention::Comment),
    Image(std::path::PathBuf),
}

thread_local! {
    /// The transcript chip under the pointer, by its text's key and its index there.
    static HOVERED_CHIP: Cell<Option<(u64, usize)>> = const { Cell::new(None) };
    /// Every transcript chip with something to show, as last painted.
    #[cfg(any(test, feature = "test-support"))]
    static PEEKABLE: std::cell::RefCell<Vec<Bounds<Pixels>>> = Default::default();
}

/// Where transcript chips with a preview were painted, forgetting them; and
/// whether one is hovered.
#[cfg(any(test, feature = "test-support"))]
pub fn peekable_chips() -> (Vec<Bounds<Pixels>>, bool) {
    (PEEKABLE.with_borrow_mut(std::mem::take), HOVERED_CHIP.get().is_some())
}

/// Room the transcript leaves around a chip's name for its icon and edge:
/// figure spaces before, no-break spaces after, so they never break a line.
const CHIP_LEAD: &str = "\u{2007}\u{2007}\u{2007}";
const CHIP_TRAIL: &str = "\u{a0}\u{a0}";

/// Text with mention chips drawn over it: a border around each mention and its
/// file's icon in the space left before the name, as in the composer.
struct Chips {
    child: AnyElement,
    /// The text's key in `CHIP_BREAKS`.
    key: u64,
    layout: TextLayout,
    chips: Vec<(Range<usize>, SharedString)>,
    /// What each chip shows while it's hovered, if anything.
    peeks: Vec<Option<Peek>>,
    fill: Hsla,
    border: Hsla,
    ink: Hsla,
    hitbox: Option<Hitbox>,
    /// The hovered chip's card, laid out in prepaint.
    preview: Option<AnyElement>,
}


impl Element for Chips {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }
    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.prepaint(window, cx);
        self.hitbox = Some(window.insert_hitbox(bounds, HitboxBehavior::Normal));
        // The hovered chip's card, as the composer shows it.
        let Some((key, index)) = HOVERED_CHIP.get() else { return };
        if key != self.key {
            return;
        }
        let Some(chip) = self.pills(window).into_iter().find(|p| p.3 == index).map(|p| p.0) else { return };
        let card = match self.peeks.get(index).cloned().flatten() {
            Some(Peek::Comment(comment)) => Some(super::composer::comment_card(&comment, crate::theme::palette(cx))),
            Some(Peek::Image(path)) => super::composer::image_card(&path, window, cx),
            None => None,
        };
        if let Some(card) = card {
            let mut preview = super::composer::chip_preview(chip, card);
            preview.prepaint_as_root(chip.origin, AvailableSpace::min_size(), window, cx);
            self.preview = Some(preview);
        }
    }
    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        // The width the text wrapped at, not the one it painted at: a line of
        // nothing but chips narrows once one moves down, and taking that for a
        // new width would drop the break and bring it back, every frame.
        let wrap = self.layout.line_layout_for_index(0).and_then(|l| l.wrap_width).unwrap_or(bounds.size.width);
        self.keep_chips_whole(wrap, window);
        let pills = self.pills(window);
        // Under the text: the edge as a pill of its own, the fill a pill 1px
        // inside it. Filled shapes keep an even edge round the ends, where a
        // 1px border thins out.
        for (chip, _, _, _) in &pills {
            paint_pill(window, *chip, self.fill, self.border);
        }
        self.child.paint(window, cx);
        for (chip, room, icon, _) in &pills {
            let size = px(12.).min(*room - px(4.)).max(px(8.));
            let at = point(chip.left() + (*room - size) / 2. + px(2.), chip.center().y - size / 2.);
            let _ = window.paint_svg(Bounds { origin: at, size: Size { width: size, height: size } }, icon.clone(), None, TransformationMatrix::unit(), self.ink, cx);
        }
        if let Some(preview) = &mut self.preview {
            preview.paint(window, cx);
        }
        // Which chip with something to show is under the pointer.
        let (key, hitbox) = (self.key, self.hitbox.clone());
        let peeking: Vec<(Bounds<Pixels>, usize)> = pills.into_iter().filter(|p| matches!(self.peeks.get(p.3), Some(Some(_)))).map(|p| (p.0, p.3)).collect();
        #[cfg(any(test, feature = "test-support"))]
        PEEKABLE.with_borrow_mut(|all| all.extend(peeking.iter().map(|(b, _)| *b)));
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, _| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let over = hitbox.as_ref().is_some_and(|h| h.is_hovered(window)) && e.pressed_button.is_none();
            let now = over.then(|| peeking.iter().find(|(b, _)| b.contains(&e.position)).map(|(_, i)| (key, *i))).flatten();
            let was = HOVERED_CHIP.get();
            // Each text only answers for its own chips.
            if now != was && (now.is_some() || was.is_some_and(|(k, _)| k == key)) {
                HOVERED_CHIP.set(now);
                window.refresh();
            }
        });
    }
}

impl Chips {
    /// Each whole chip's pill, the room before its name for the icon, its
    /// icon, and its index.
    fn pills(&self, window: &Window) -> Vec<(Bounds<Pixels>, Pixels, SharedString, usize)> {
        let line = self.layout.line_height();
        let scale = window.scale_factor();
        let mut pills = Vec::new();
        for (index, (range, icon)) in self.chips.iter().enumerate() {
            let lead = range.start + CHIP_LEAD.len();
            let (Some(start), Some(end), Some(name)) = (
                self.layout.position_for_index(range.start),
                self.layout.position_for_index(range.end),
                self.layout.position_for_index(lead),
            ) else {
                continue;
            };
            // A chip split across lines is left as plain text.
            if start.y != end.y {
                continue;
            }
            // On whole device pixels, so the edge is as crisp on every side; the
            // end pulled in a little, so the name's padding matches the icon's.
            let snap = |v: Pixels| px((f32::from(v) * scale).round() / scale);
            let chip = Bounds::from_corners(
                point(snap(start.x), snap(start.y + px(1.))),
                point(snap(end.x - px(4.)), snap(start.y + line - px(1.))),
            );
            pills.push((chip, name.x - start.x, icon.clone(), index));
        }
        pills
    }
    /// GPUI may break a line at any space or mark, a chip's no-break spaces
    /// included, and a chip split across lines can't be a pill. So one that
    /// splits starts the next line instead: noted here, it's broken before on
    /// the next frame. At a new wrap width the notes go, and are found again.
    fn keep_chips_whole(&self, width: Pixels, window: &mut Window) {
        let split: Vec<usize> = (0..self.chips.len())
            .filter(|&i| {
                let r = &self.chips[i].0;
                matches!((self.layout.position_for_index(r.start), self.layout.position_for_index(r.end)), (Some(a), Some(b)) if a.y != b.y)
            })
            .collect();
        let again = CHIP_BREAKS.with_borrow_mut(|all| {
            let (seen, breaks) = all.entry(self.key).or_insert((width, Vec::new()));
            if *seen != width {
                *seen = width;
                // Laid out with the old width's breaks: start over without them.
                return !std::mem::take(breaks).is_empty();
            }
            let new: Vec<usize> = split.into_iter().filter(|i| !breaks.contains(i)).collect();
            breaks.extend(&new);
            breaks.sort();
            !new.is_empty()
        });
        if again {
            window.on_next_frame(|window, _| window.refresh());
        }
    }
}

thread_local! {
    /// Per chip-bearing text: the width it was last laid out at, and which
    /// chips start a line there.
    static CHIP_BREAKS: std::cell::RefCell<std::collections::HashMap<u64, (Pixels, Vec<usize>)>> = Default::default();
}

/// The block's text, and where it is, so the same words elsewhere at another
/// width keep their own breaks.
fn chip_key(place: &str, text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (place, text).hash(&mut h);
    h.finish()
}

/// A pill with a 1px edge, painted as two filled pills.
pub fn paint_pill(window: &mut Window, bounds: Bounds<Pixels>, fill_color: Hsla, edge: Hsla) {
    window.paint_quad(fill(bounds, edge).corner_radii(bounds.size.height / 2.));
    let inner = Bounds::from_corners(bounds.origin + point(px(1.), px(1.)), bounds.bottom_right() - point(px(1.), px(1.)));
    window.paint_quad(fill(inner, fill_color).corner_radii(inner.size.height / 2.));
}

/// An image in a message: a file on this machine, or one on the web.
#[derive(Debug, PartialEq)]
enum Picture {
    Local(std::path::PathBuf),
    /// An SVG file, which GPUI can't draw in true colours, so drawn here.
    Svg(std::path::PathBuf),
    /// Downloaded when first drawn; its alt text stands in until then.
    Web(String),
}

impl Picture {
    /// The picture an image's address points at: on the web, at an absolute
    /// path, or (with a `base`) relative to the Markdown file. `None` when it
    /// isn't a picture that can be drawn, or the file isn't there.
    fn find(url: &str, alt: &str, base: Option<&std::path::Path>) -> Option<Picture> {
        if crate::agent::is_remote_image(url) {
            return Some(Picture::Web(alt.to_string()));
        }
        if let Some(path) = crate::agent::local_image(url) {
            return Some(Picture::Local(path));
        }
        let url = url.strip_prefix('<').and_then(|u| u.strip_suffix('>')).unwrap_or(url);
        // `#anchor` and `?v=2` say nothing about which file it is.
        let url = url.split(['#', '?']).next().unwrap_or_default();
        if url.is_empty() || url.contains("://") || url.starts_with("data:") {
            return None;
        }
        let url = url.strip_prefix("file://").unwrap_or(url).replace("%20", " ");
        let path = std::path::Path::new(&url);
        let path = match base {
            _ if path.is_absolute() => path.to_path_buf(),
            // Relative to the file, as GitHub reads them.
            Some(base) => base.join(path.strip_prefix("./").unwrap_or(path)),
            None => return None,
        };
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if !path.is_file() {
            return None;
        }
        if ext == "svg" {
            Some(Picture::Svg(path))
        } else {
            crate::agent::is_image(&path.to_string_lossy()).then_some(Picture::Local(path))
        }
    }
}

/// How an HTML block lines up its contents.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// The size an `<img>` asks for; what it leaves out follows the picture's shape.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sizing {
    width: Option<Extent>,
    height: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Extent {
    Px(f32),
    /// A fraction of the page's width.
    Part(f32),
}

impl Extent {
    fn parse(value: &str) -> Option<Extent> {
        let value = value.trim();
        if let Some(percent) = value.strip_suffix('%') {
            let p: f32 = percent.trim().parse().ok()?;
            return (p > 0.).then(|| Extent::Part((p / 100.).min(1.)));
        }
        let n: f32 = value.strip_suffix("px").unwrap_or(value).trim().parse().ok()?;
        (n > 0.).then_some(Extent::Px(n))
    }
}

/// Which way an HTML block asks to line up: `align="center"`, a centring
/// style, or `<center>`.
fn html_align(html: &str) -> Align {
    let squeezed: String = html.to_ascii_lowercase().chars().filter(|c| !c.is_whitespace() && !matches!(c, '"' | '\'')).collect();
    let asks = |side: &str| squeezed.contains(&format!("align={side}")) || squeezed.contains(&format!("text-align:{side}"));
    if asks("center") || squeezed.starts_with("<center") {
        Align::Center
    } else if asks("right") {
        Align::Right
    } else {
        Align::Left
    }
}

/// Each `<img>` in some HTML: its `src`, `alt`, and the size it asks for.
fn html_images(html: &str) -> Vec<(String, String, Sizing)> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(start) = lower[at..].find("<img").map(|i| at + i) {
        let end = lower[start..].find('>').map_or(html.len(), |i| start + i);
        let (tag, tag_lower) = (&html[start..end], &lower[start..end]);
        let attr = |name: &str| -> Option<String> {
            // ` src=` but not `data-src=`: the name follows whitespace.
            let i = tag_lower.match_indices(name).find(|(i, _)| tag_lower[..*i].ends_with(char::is_whitespace))?.0;
            let rest = tag[i + name.len()..].trim_start().strip_prefix('=')?.trim_start();
            Some(match rest.chars().next()? {
                q @ ('"' | '\'') => rest[1..].split(q).next()?.to_string(),
                _ => rest.split(|c: char| c.is_whitespace() || c == '/').next()?.to_string(),
            })
        };
        if let Some(src) = attr("src").filter(|s| !s.is_empty()) {
            let sizing = Sizing { width: attr("width").and_then(|w| Extent::parse(&w)), height: attr("height").and_then(|h| match Extent::parse(&h)? {
                Extent::Px(h) => Some(h),
                Extent::Part(_) => None,
            }) };
            out.push((src, attr("alt").unwrap_or_default(), sizing));
        }
        at = end;
    }
    out
}

/// An image on a Markdown page, sized as GitHub would size it.
fn page_image(url: String, picture: Picture, sizing: Sizing, cx: &Ctx) -> AnyElement {
    let id = cx.id("image");
    let selector: SharedString = format!("md-image {url}").into();
    match picture {
        Picture::Local(path) => {
            let natural = image_size(&path);
            sized(img(path), natural, sizing, id, selector)
        }
        Picture::Svg(path) => match super::mermaid::svg_file(&path) {
            Some(drawn) => sized(img(drawn.image), Some((drawn.width, drawn.height)), sizing, id, selector),
            None => div().text_color(rgb(cx.colors.quiet)).child(format!("[{}]", path.file_name().unwrap_or_default().to_string_lossy())).into_any_element(),
        },
        Picture::Web(alt) => WebImage { id, url, alt, colors: cx.colors, on_link: cx.on_link.clone(), page: Some(sizing) }.into_any_element(),
    }
}

/// `picture` at the width asked for, else its own, never wider than the page,
/// and as tall as its shape (or the height asked for) makes it.
/// `selector` finds it in tests.
fn sized(picture: Img, natural: Option<(f32, f32)>, sizing: Sizing, id: ElementId, selector: SharedString) -> AnyElement {
    let Some((w, h)) = natural.filter(|(w, h)| *w > 0. && *h > 0.) else {
        return div().id(id).debug_selector(|| selector.to_string()).max_w_full().child(picture.max_w_full()).into_any_element();
    };
    // Width and height both given stretch it, as a browser does.
    let aspect = match sizing {
        Sizing { width: Some(Extent::Px(sw)), height: Some(sh) } => sh / sw,
        _ => h / w,
    };
    let frame = div().id(id).debug_selector(|| selector.to_string()).flex_shrink_0().max_w_full();
    let frame = match sizing {
        Sizing { width: Some(Extent::Px(sw)), .. } => frame.w(px(sw)),
        Sizing { width: Some(Extent::Part(part)), .. } => frame.w(relative(part)),
        Sizing { width: None, height: Some(sh) } => frame.w(px(sh / aspect)),
        Sizing { width: None, height: None } => frame.w(px(w)),
    };
    // The frame keeps the shape (an image's own size would win over it) and
    // the picture fills the frame.
    frame
        .relative()
        .map(|mut d| {
            d.style().aspect_ratio = Some(1. / aspect);
            d
        })
        .child(picture.absolute().top_0().left_0().size_full().object_fit(ObjectFit::Fill))
        .into_any_element()
}

/// An SVG file drawn at its own size, or narrower to fit.
fn svg_image(path: &std::path::Path, cx: &Ctx) -> AnyElement {
    let Some(picture) = super::mermaid::svg_file(path) else {
        return div().text_color(rgb(cx.colors.quiet)).child(format!("[{}]", path.file_name().unwrap_or_default().to_string_lossy())).into_any_element();
    };
    let sizing = Sizing { width: Some(Extent::Px(picture.width.min(560.))), height: None };
    let natural = Some((picture.width, picture.height));
    row().w_full().child(sized(img(picture.image), natural, sizing, cx.id("svg"), "md-svg".into())).into_any_element()
}

/// A web image, fetched into the images folder once per address.
struct FetchWebImage;

impl Asset for FetchWebImage {
    type Source = SharedString;
    type Output = Option<std::path::PathBuf>;
    fn load(url: SharedString, cx: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        let task = cx.background_executor().spawn(async move { crate::agent::fetch_remote_image(&url) });
        async move { task.await }
    }
}

/// A web image: its alt text as a link while it downloads, or if it can't be.
#[derive(IntoElement)]
struct WebImage {
    id: ElementId,
    url: String,
    alt: String,
    colors: Palette,
    on_link: Option<OnLink>,
    /// On a Markdown page, the size its tag asks for.
    page: Option<Sizing>,
}

impl RenderOnce for WebImage {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let fetched = window.use_asset::<FetchWebImage>(&SharedString::from(self.url.clone()), cx);
        if let Some(Some(path)) = fetched {
            if let Some(sizing) = self.page {
                let natural = image_size(&path);
                return sized(img(path), natural, sizing, self.id, format!("md-image {}", self.url).into());
            }
            return image(self.url, path, self.id, self.colors, self.on_link, Some(px(WEB_IMAGE_HEIGHT)));
        }
        // A grey box as tall as the image will be, so the thread doesn't move
        // when it arrives; its alt text becomes a link if it can't be had.
        let failed = fetched.is_some();
        let alt = if self.alt.is_empty() { "image".to_string() } else { self.alt };
        let (url, on_link) = (self.url, self.on_link);
        let label = div().min_w_0().truncate().child(alt);
        let label = if failed {
            let blue = Hsla::from(rgb(self.colors.blue));
            label.text_color(blue).border_b_1().border_color(blue.opacity(0.4))
        } else {
            label.text_color(rgb(self.colors.quiet))
        };
        let placeholder = div()
            .id(self.id)
            .flex_shrink_0()
            .max_w_full()
            .w(px(WEB_IMAGE_HEIGHT * 4. / 3.))
            .h(px(WEB_IMAGE_HEIGHT))
            .px_4()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(self.colors.border))
            .bg(rgb(self.colors.hover))
            .cursor_pointer()
            .on_click(move |_, window, cx| match &on_link {
                Some(f) => f(&url, window, cx),
                None => cx.open_url(&url),
            })
            .child(label);
        row().w_full().child(placeholder).into_any_element()
    }
}

/// How tall a web image's frame is, before and after it downloads.
const WEB_IMAGE_HEIGHT: f32 = 280.;

/// An image in the transcript, at most a comfortable size; clicking it opens
/// it in a tab, as its link would. With a `height`, the frame is always that
/// tall and a shorter image sits in the middle of it.
fn image(url: String, path: std::path::PathBuf, id: ElementId, colors: Palette, on_link: Option<OnLink>, height: Option<Pixels>) -> AnyElement {
    let max_h = height.map_or(420., f32::from);
    let picture = img(path.clone()).object_fit(ObjectFit::Contain);
    // Sized to the image's own shape: GPUI clamps each side separately, which
    // would letterbox a big screenshot in a 560×420 box.
    let picture = match image_size(&path) {
        Some((w, h)) => {
            let scale = (560. / w).min(max_h / h).min(1.);
            picture.w(px(w * scale)).h(px(h * scale))
        }
        None => picture.max_w(px(560.)).max_h(px(max_h)),
    };
    let framed = div()
        .id(id)
        .debug_selector(|| "md-image".into())
        .flex_shrink_0()
        .max_w_full()
        .rounded(px(6.))
        .overflow_hidden()
        .border_1()
        .border_color(rgb(colors.border))
        .cursor_pointer()
        .on_click(move |_, window, cx| {
            if let Some(f) = &on_link {
                f(&url, window, cx);
            }
        })
        .when_some(height, |d, h| d.h(h).flex().items_center().justify_center().bg(rgb(colors.hover)))
        .child(picture);
    // In a row so the frame hugs the image rather than stretching across.
    row().w_full().child(framed).into_any_element()
}

/// An image file's pixel size, read from its header once per path.
fn image_size(path: &std::path::Path) -> Option<(f32, f32)> {
    use std::collections::HashMap;
    use std::path::PathBuf;
    thread_local!(static SIZES: std::cell::RefCell<HashMap<PathBuf, Option<(f32, f32)>>> = Default::default());
    SIZES.with_borrow_mut(|sizes| {
        *sizes.entry(path.to_path_buf()).or_insert_with(|| {
            let s = imagesize::size(path).ok()?;
            (s.width > 0 && s.height > 0).then(|| (s.width as f32, s.height as f32))
        })
    })
}

fn inline(nodes: &[Node], cx: &Ctx) -> AnyElement {
    inline_styled(nodes, &Style::default(), cx)
}

fn inline_styled(nodes: &[Node], style: &Style, cx: &Ctx) -> AnyElement {
    let mut i = Inline { autolink: cx.on_link.is_some(), base: cx.base.clone(), ..Inline::default() };
    i.walk(nodes, style, cx.breaks);
    i.element(cx)
}

/// How wide each column of a table should be, as fractions of the whole: by
/// its longest cell, within limits so short columns stay readable and long
/// ones wrap instead of crowding the rest out.
fn column_widths(t: &markdown::mdast::Table) -> Vec<f32> {
    let mut longest: Vec<usize> = Vec::new();
    for tr in &t.children {
        let Node::TableRow(tr) = tr else { continue };
        for (c, cell) in tr.children.iter().enumerate() {
            let mut i = Inline::default();
            i.walk(cell.children().map(Vec::as_slice).unwrap_or_default(), &Style::default(), Breaks::Soft);
            let len = i.text.chars().count();
            if c >= longest.len() {
                longest.resize(c + 1, 0);
            }
            longest[c] = longest[c].max(len);
        }
    }
    let weights: Vec<f32> = longest.iter().map(|&n| n.clamp(6, 40) as f32).collect();
    let total: f32 = weights.iter().sum();
    weights.iter().map(|w| w / total.max(1.)).collect()
}

/// Text inside HTML blocks (e.g. `<details>`), without the tags.
fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How long a code block's copy button says "Copied" after a click.
const COPIED_FOR: std::time::Duration = std::time::Duration::from_millis(1500);

thread_local! {
    /// The copy button clicked last and when. Rendering here is stateless, so the
    /// button finds its feedback by its element id, which is stable across frames.
    static COPIED: std::cell::RefCell<Option<(ElementId, std::time::Instant)>> = const { std::cell::RefCell::new(None) };
}

fn recently_copied(id: &ElementId) -> bool {
    COPIED.with_borrow(|c| matches!(c, Some((at, when)) if at == id && when.elapsed() < COPIED_FOR))
}

/// Show the check on `id`'s button, then redraw once it should go back to "Copy".
fn mark_copied(id: ElementId, cx: &mut App) {
    COPIED.set(Some((id, std::time::Instant::now())));
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(COPIED_FOR).await;
        let _ = cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

/// The corner button that copies a code block's text, shown while it's hovered.
fn copy_button(code: String, copy_id: ElementId, copied: bool, colors: Palette) -> impl IntoElement {
    div()
        .id(copy_id.clone())
        .absolute()
        .top(px(6.))
        .right(px(6.))
        .flex()
        .items_center()
        .gap(px(4.))
        .px(px(6.))
        .py(px(2.))
        .rounded(px(4.))
        .text_size(px(crate::theme::scaled_ui(11.)))
        .text_color(rgb(if copied { colors.green } else { colors.muted }))
        .bg(rgb(colors.background))
        .border_1()
        .border_color(rgb(colors.border))
        .cursor_pointer()
        // Stays visible while it says the copy worked, hovered or not.
        .when(!copied, |d| d.opacity(0.).group_hover("code", |d| d.opacity(1.)))
        .when(copied, |d| d.child(super::ui::icon(gpui_component::IconName::Check).size(px(11.)).text_color(rgb(colors.green))))
        .child(if copied { "Copied" } else { "Copy" })
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
            mark_copied(copy_id.clone(), cx);
        })
}

/// A Mermaid diagram, framed like a code block, at its own size or narrower;
/// copying still gives its source.
fn mermaid_block(picture: super::mermaid::Picture, code: String, copy_id: ElementId, copied: bool, cx: &Ctx) -> AnyElement {
    let colors = cx.colors;
    let natural = Some((picture.width, picture.height));
    div()
        .relative()
        .w_full()
        .group("code")
        .child(
            div()
                .id(cx.id("mermaid"))
                .debug_selector(|| "mermaid-diagram".into())
                .w_full()
                .flex()
                .justify_center()
                .p(px(12.))
                .rounded(px(6.))
                .bg(rgb(colors.panel))
                .border_1()
                .border_color(rgb(colors.row_border))
                // Never wider than the drawing, shrinking with the page and keeping its shape.
                .child(sized(img(picture.image), natural, Sizing::default(), cx.id("mermaid-picture"), "mermaid-picture".into())),
        )
        .child(copy_button(code, copy_id, copied, colors))
        .into_any_element()
}

fn blocks(nodes: &[Node], cx: &Ctx) -> Vec<AnyElement> {
    nodes.iter().filter_map(|n| block(n, cx)).collect()
}

fn block(node: &Node, cx: &Ctx) -> Option<AnyElement> {
    let colors = cx.colors;
    Some(match node {
        Node::Paragraph(p) => div().w_full().line_height(relative(1.55)).child(inline(&p.children, cx)).into_any_element(),
        Node::Heading(h) => {
            let size = match h.depth {
                1 => 20.,
                2 => 17.,
                3 => 15.,
                _ => 14.,
            };
            div()
                .w_full()
                .pt(px(if h.depth <= 2 { 6. } else { 2. }))
                .text_size(px(size))
                .font_weight(FontWeight::SEMIBOLD)
                .when(h.depth <= 2, |d| d.pb(px(6.)).border_b_1().border_color(rgb(colors.row_border)))
                .child(inline(&h.children, cx))
                .into_any_element()
        }
        Node::List(l) => {
            let start = l.start.unwrap_or(1);
            let mut list = col().w_full().gap(px(if l.spread { 8. } else { 3. }));
            for (i, item) in l.children.iter().enumerate() {
                let Node::ListItem(item) = item else { continue };
                let marker = match item.checked {
                    Some(done) => div()
                        .mt(px(3.))
                        .size(px(13.))
                        .rounded(px(3.))
                        .border_1()
                        .border_color(rgb(if done { colors.green } else { colors.border }))
                        .when(done, |d| d.bg(rgb(colors.green)))
                        .into_any_element(),
                    None if l.ordered => div()
                        .text_color(rgb(colors.muted))
                        .child(format!("{}.", start as usize + i))
                        .into_any_element(),
                    None => div().text_color(rgb(colors.muted)).child("•").into_any_element(),
                };
                list = list.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(div().w(px(18.)).flex_shrink_0().flex().justify_end().line_height(relative(1.55)).child(marker))
                        .child(col().flex_1().min_w_0().gap(px(6.)).children(blocks(&item.children, cx))),
                );
            }
            list.into_any_element()
        }
        Node::Code(c) => {
            let code = c.value.clone();
            let copy_id = cx.id("copy");
            let copied = recently_copied(&copy_id);
            // Fenced blocks that name a language get its colours.
            let streaming = cx.open_fence_end.is_some_and(|end| c.position.as_ref().is_some_and(|p| p.end.offset >= end));
            // Mermaid fences draw as their diagram once whole; one that
            // doesn't parse stays as code.
            if !streaming
                && c.lang.as_deref().is_some_and(super::mermaid::is_mermaid)
                && let Some(picture) = super::mermaid::diagram(&c.value, &colors)
            {
                return Some(mermaid_block(picture, code, copy_id, copied, cx));
            }
            let styles = c.lang.as_deref().and_then(|lang| {
                if streaming {
                    super::syntax::streaming(&format!("{}/{lang}", cx.id), lang, &c.value)
                } else {
                    super::syntax::cached(lang, &c.value)
                }
            });
            let lines = super::syntax::lines(&c.value);
            div()
                .relative()
                .w_full()
                .group("code")
                .child(
                    div()
                        .id(cx.id("code"))
                        .w_full()
                        .overflow_x_scroll()
                        // A sideways swipe scrolls the code; the page keeps vertical ones.
                        .map(|mut d| {
                            d.style().restrict_scroll_to_axis = Some(true);
                            d
                        })
                        .flex()
                        .rounded(px(6.))
                        .bg(rgb(colors.panel))
                        .border_1()
                        .border_color(rgb(colors.row_border))
                        .font_family(cx.mono.clone())
                        .font_weight(crate::theme::mono_weight())
                        .text_size(cx.mono_size)
                        .line_height(relative(1.5))
                        .text_color(rgb(colors.code))
                        // Lines keep their full width, so long ones scroll rather than clip.
                        .child(col().flex_shrink_0().p(px(10.)).children(lines.into_iter().enumerate().map(|(n, line)| {
                            let marks = styles.as_ref().and_then(|s| s.line(colors.dark, n)).unwrap_or_default();
                            let styled = StyledText::new(line.clone()).with_highlights(marks);
                            let layout = styled.layout().clone();
                            div().whitespace_nowrap().min_h(px(4.)).child(cx.selectable(layout, line, styled.into_any_element()))
                        }))),
                )
                .child(copy_button(code, copy_id, copied, colors))
                .into_any_element()
        }
        Node::Blockquote(b) => col()
            .w_full()
            .gap(px(8.))
            .pl_3()
            .border_l_2()
            .border_color(rgb(colors.border))
            .text_color(rgb(colors.muted))
            .children(blocks(&b.children, cx))
            .into_any_element(),
        Node::ThematicBreak(_) => div().w_full().h(px(1.)).bg(rgb(colors.border)).into_any_element(),
        Node::Table(t) => {
            let widths = column_widths(t);
            let mut table = col()
                .w_full()
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(colors.border))
                .overflow_hidden();
            for (r, tr) in t.children.iter().enumerate() {
                let Node::TableRow(tr) = tr else { continue };
                let header = r == 0;
                let style = Style { bold: header, ..Style::default() };
                let mut line = row()
                    .w_full()
                    .map(|mut d| {
                        // Every cell as tall as the row, so the column rules run its full height.
                        d.style().align_items = Some(AlignItems::Stretch);
                        d
                    })
                    .when(!header, |d| d.border_t_1().border_color(rgb(colors.row_border)))
                    .when(header, |d| d.bg(rgb(colors.chrome)));
                for (c, cell) in tr.children.iter().enumerate() {
                    let Node::TableCell(cell) = cell else { continue };
                    let align = t.align.get(c).copied().unwrap_or(AlignKind::None);
                    line = line.child(
                        // A block, not a flex row, so the text wraps to the cell's width.
                        div()
                            .w(relative(widths.get(c).copied().unwrap_or(0.)))
                            .flex_shrink_0()
                            .min_w_0()
                            .px_2()
                            .py(px(5.))
                            .when(c > 0, |d| d.border_l_1().border_color(rgb(colors.row_border)))
                            .map(|d| match align {
                                AlignKind::Center => d.text_center(),
                                AlignKind::Right => d.text_right(),
                                _ => d,
                            })
                            .child(inline_styled(&cell.children, &style, cx)),
                    );
                }
                table = table.child(line);
            }
            table.into_any_element()
        }
        Node::Html(h) => {
            let text = strip_tags(&h.value);
            // READMEs put their logos and screenshots in `<img>` tags.
            let images: Vec<_> =
                html_images(&h.value).into_iter().filter_map(|(src, alt, sizing)| Some((src.clone(), Picture::find(&src, &alt, cx.base.as_deref())?, sizing))).collect();
            if images.is_empty() {
                if text.is_empty() {
                    return None;
                }
                return Some(div().w_full().text_color(rgb(colors.muted)).child(text).into_any_element());
            }
            let mut i = Inline { base: cx.base.clone(), images, align: html_align(&h.value), ..Inline::default() };
            i.push(&text, &Style::default());
            i.element(cx)
        }
        Node::Root(r) => col().w_full().gap(px(10.)).children(blocks(&r.children, cx)).into_any_element(),
        Node::Definition(_) | Node::FootnoteDefinition(_) | Node::Yaml(_) | Node::Toml(_) => return None,
        other => {
            let children = other.children()?;
            div().w_full().child(inline(children, cx)).into_any_element()
        }
    })
}

/// Render Markdown text. Unparsable input falls back to plain text.
#[allow(clippy::too_many_arguments)]
pub fn render(
    id: SharedString,
    text: &str,
    breaks: Breaks,
    colors: Palette,
    mono: SharedString,
    mono_size: Pixels,
    select: Option<(super::select::Shared, usize)>,
    on_link: Option<OnLink>,
) -> AnyElement {
    let parsed = parse(text);
    let open_fence_end = parsed.open_fence.then_some(parsed.text.len());
    let cx = Ctx { id, next: Cell::new(0), colors, mono, mono_size, breaks, select, segment: Cell::new(0), on_link, open_fence_end, base: None };
    draw(&parsed, &cx)
}

/// A Markdown file, drawn as a page: newlines in paragraphs are spaces, and
/// images are found relative to the file, in `dir`.
pub fn render_file(id: SharedString, text: &str, dir: &std::path::Path, colors: Palette, mono: SharedString, mono_size: Pixels) -> AnyElement {
    let parsed = parse(text);
    let base = Some(std::rc::Rc::from(dir));
    let cx = Ctx { id, next: Cell::new(0), colors, mono, mono_size, breaks: Breaks::Soft, select: None, segment: Cell::new(0), on_link: None, open_fence_end: None, base };
    draw(&parsed, &cx)
}

fn draw(parsed: &Parsed, cx: &Ctx) -> AnyElement {
    match &parsed.root {
        Some(Node::Root(root)) => col()
            .w_full()
            .gap(px(10.))
            .text_size(px(crate::theme::ui_size()))
            .children(blocks(&root.children, cx))
            .into_any_element(),
        _ => div().text_size(px(crate::theme::ui_size())).child(parsed.text.clone()).into_any_element(),
    }
}

/// A text as parsed for drawing: what was parsed (after [`fence_markup`]), its
/// tree, and whether it ends inside a code fence.
struct Parsed {
    text: SharedString,
    root: Option<Node>,
    open_fence: bool,
}

/// How many parsed texts each generation of the cache holds.
const PARSED: usize = 512;

/// `text` parsed, remembered across frames. Views are rebuilt on every frame
/// and a transcript draws every block, so parsing each time made long threads
/// slower with every message. Two generations: texts drawn recently survive
/// when the newer one fills, so a long thread isn't all parsed again at once.
fn parse(text: &str) -> std::rc::Rc<Parsed> {
    use std::{cell::RefCell, collections::HashMap, hash::{DefaultHasher, Hash, Hasher}, rc::Rc};
    type Cache = (HashMap<u64, Rc<Parsed>>, HashMap<u64, Rc<Parsed>>);
    thread_local!(static SEEN: RefCell<Cache> = RefCell::default());
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    let key = hasher.finish();
    SEEN.with_borrow_mut(|(new, old)| {
        if let Some(hit) = new.get(&key) {
            return hit.clone();
        }
        let made = old.remove(&key).unwrap_or_else(|| {
            let fenced = fence_markup(&chat_core::agent::bracket_spaced_paths(text)).into_owned();
            Rc::new(Parsed {
                root: markdown::to_mdast(&fenced, &markdown::ParseOptions::gfm()).ok(),
                open_fence: ends_in_open_fence(&fenced),
                text: SharedString::from(fenced),
            })
        });
        if new.len() >= PARSED {
            *old = std::mem::take(new);
        }
        new.insert(key, made.clone());
        made
    })
}

/// Whether `text` ends inside a fenced code block that hasn't been closed.
fn ends_in_open_fence(text: &str) -> bool {
    let mut open: Option<(char, usize)> = None;
    for line in text.lines() {
        let t = line.trim_start();
        let Some(c) = t.chars().next().filter(|c| *c == '`' || *c == '~') else { continue };
        let run = t.chars().take_while(|x| *x == c).count();
        if run < 3 {
            continue;
        }
        match open {
            None => open = Some((c, run)),
            Some((o, n)) if o == c && run >= n && t[run..].trim().is_empty() => open = None,
            _ => {}
        }
    }
    open.is_some()
}

/// HTML that agents write for layout (`<details>`, `<kbd>`, `<br>`…), whose
/// text reads fine once its tags are gone. Other markup is left to
/// [`fence_markup`].
const PROSE_TAGS: &[&str] = &[
    "a", "abbr", "audio", "b", "blockquote", "br", "center", "code", "dd", "del", "details", "div", "dl", "dt", "em", "h1", "h2", "h3", "h4", "h5",
    "h6", "hr", "i", "img", "ins", "kbd", "li", "mark", "ol", "p", "picture", "pre", "s", "small", "source", "span", "strong", "sub", "summary",
    "sup", "table", "tbody", "td", "th", "thead", "tr", "u", "ul", "video",
];

/// `text` with raw markup that starts a line (an SVG, an XML document, a
/// plist) fenced as code, through its root element's end. Markdown would read
/// it as HTML and drop the tags, which for such markup is nearly all of it,
/// leaving only the line breaks between them: a pasted icon would show as a
/// blank gap.
fn fence_markup(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('<') {
        return text.into();
    }
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len() + 16);
    let mut fence: Option<&str> = None;
    let mut changed = false;
    let mut pos = 0;
    while pos < text.len() {
        let line_end = text[pos..].find('\n').map_or(text.len(), |n| pos + n + 1);
        let trimmed = text[pos..line_end].trim_start();
        // Leave markup already inside code fences alone.
        if let Some(open) = fence {
            if trimmed.starts_with(open) {
                fence = None;
            }
        } else if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = Some(&trimmed[..3]);
        } else if let Some(end) = markup_end(text, &lower, line_end - trimmed.len()) {
            out.push_str("\n```html\n");
            out.push_str(&text[pos..end]);
            out.push_str("\n```\n");
            let next = text[end..].find('\n').map_or(text.len(), |n| end + n + 1);
            let rest = text[end..next].trim();
            if !rest.is_empty() {
                out.push_str(rest);
                out.push('\n');
            }
            changed = true;
            pos = next;
            continue;
        }
        out.push_str(&text[pos..line_end]);
        pos = line_end;
    }
    if changed { out.into() } else { text.into() }
}

/// Where markup starting at `at` ends: after its root element's closing tag,
/// or its opening tag if that closes itself. `None` when `at` doesn't start
/// markup, starts prose HTML, or the root never closes. A leading `<?xml …?>`,
/// `<!DOCTYPE …>` or comment belongs to the markup.
fn markup_end(text: &str, lower: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(at) != Some(&b'<') || !bytes.get(at + 1).is_some_and(|b| b.is_ascii_alphabetic() || *b == b'?' || *b == b'!') {
        return None;
    }
    // The root: the first element opened from here on.
    let mut open = at;
    while bytes.get(open + 1).is_some_and(|b| !b.is_ascii_alphabetic()) {
        open += 1 + text[open + 1..].find('<')?;
    }
    let name_end = text[open + 1..].find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))).map_or(text.len(), |n| open + 1 + n);
    let name = &lower[open + 1..name_end];
    if PROSE_TAGS.contains(&name) {
        return None;
    }
    let tag_end = name_end + text[name_end..].find('>')? + 1;
    if text[..tag_end - 1].ends_with('/') {
        return Some(tag_end);
    }
    let close = format!("</{name}>");
    Some(tag_end + lower[tag_end..].find(&close)? + close.len())
}

/// Every file a message points at, as written: image and link targets, the
/// paths of mentions, and paths named in its prose or code spans. Not yet
/// resolved, so relative ones are still relative.
pub fn mentioned_paths(text: &str) -> Vec<String> {
    fn walk(nodes: &[Node], out: &mut Vec<String>) {
        for n in nodes {
            match n {
                Node::Text(t) => out.extend(path_spans(&t.value).into_iter().map(|r| t.value[r].to_string())),
                Node::InlineCode(c) => match spaced_path(&c.value) {
                    Some(path) => out.push(path.to_string()),
                    None => out.extend(path_spans(&c.value).into_iter().map(|r| c.value[r].to_string())),
                },
                Node::Image(i) => out.push(i.url.clone()),
                Node::Link(l) if l.url.starts_with("chip:") => {
                    if let Some(sent) = l.url.split_once('|').map(|(_, s)| s) {
                        out.push(sent.trim_start_matches('@').to_string());
                    }
                }
                Node::Link(l) => {
                    out.push(l.url.clone());
                    walk(&l.children, out);
                }
                other => {
                    if let Some(children) = other.children() {
                        walk(children, out);
                    }
                }
            }
        }
    }
    let Ok(root) = markdown::to_mdast(&chat_core::agent::bracket_spaced_paths(text), &markdown::ParseOptions::gfm()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    walk(root.children().map(Vec::as_slice).unwrap_or_default(), &mut out);
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(p.clone()));
    out
}

/// Where `s` names files or folders in plain text: `src/x.rs`, `src/x.rs:12`,
/// `./out/a.webm`, `/Users/me/notes`, `~/Downloads/a.png`. Relative paths need
/// a folder and an extension, so prose like "and/or" stays text.
fn path_spans(s: &str) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let mut start = None;
    for (i, ch) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        match (ch.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(from)) => {
                start = None;
                let word = &s[from..i];
                let lead = word.len() - word.trim_start_matches(['(', '[', '<', '"', '\'', '`']).len();
                let word = word[lead..].trim_end_matches([')', ']', '>', '"', '\'', '`', '.', ',', ';', ':', '!', '?']);
                if is_path(word) {
                    spans.push(from + lead..from + lead + word.len());
                }
            }
            _ => {}
        }
    }
    spans
}

/// A code span that is one absolute path with spaces in it, like
/// `/Users/me/Library/Application Support/x.jpg`. Prose splits paths at
/// spaces, but a code span holding nothing else is the path whole. Only
/// absolute or `~/` ones that exist, so a command like `git add src/a.rs` or
/// `/usr/bin/env node` stays split.
fn spaced_path(code: &str) -> Option<&str> {
    let path = code.trim();
    let spaced = path.contains(' ') && !path.contains(['\n', '\t']) && !path.contains("  ");
    if !spaced || !(path.starts_with('/') || path.starts_with("~/")) || !is_path(&path.replace(' ', "_")) {
        return None;
    }
    let file = match path.strip_prefix("~/") {
        Some(rest) => std::path::Path::new(&std::env::var_os("HOME")?).join(rest),
        None => std::path::PathBuf::from(path),
    };
    file.exists().then_some(path)
}

fn is_path(word: &str) -> bool {
    if word.contains("://") || !word.contains('/') {
        return false;
    }
    // A trailing `:12`, `:12:3` or `:12-20`.
    let mut path = word;
    for _ in 0..2 {
        match path.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit() || b == b'-') => path = head,
            _ => break,
        }
    }
    if !path.chars().all(|c| c.is_alphanumeric() || "/._-~@+".contains(c)) || path.contains("//") {
        return false;
    }
    let parts = path.split('/').filter(|p| !p.is_empty()).count();
    if path.starts_with('/') || path.starts_with("~/") {
        return parts >= 2;
    }
    let first = path.chars().next().unwrap_or(' ');
    let named = path.rsplit('/').next().and_then(|name| name.rsplit_once('.')).is_some_and(|(stem, ext)| {
        !stem.is_empty() && (1..=10).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) && ext.chars().any(|c| c.is_ascii_alphabetic())
    });
    parts >= 2 && (first.is_alphanumeric() || first == '.' || first == '_') && (named || path.starts_with("./") || path.starts_with("../"))
}

/// A one-paragraph message as the transcript reads it, for the app's tests:
/// its text, how many chips it holds, and the comments riding in them.
#[cfg(any(test, feature = "test-support"))]
pub fn read_message(src: &str) -> (String, usize, Vec<crate::mention::Comment>) {
    let Ok(Node::Root(root)) = markdown::to_mdast(src, &markdown::ParseOptions::gfm()) else {
        panic!("{src} doesn't parse")
    };
    let Node::Paragraph(p) = &root.children[0] else { panic!("{src} isn't a paragraph") };
    let mut i = Inline::default();
    i.walk(&p.children, &Style::default(), Breaks::Hard);
    (i.text, i.chips.len(), i.comments.into_iter().map(|(_, c)| c).collect())
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's own `test` attribute would shadow the built-in one.
    use super::{Breaks, Inline, Node, Style, ends_in_open_fence, fence_markup, mentioned_paths, path_spans, spaced_path, strip_tags};
    // Spaced paths are found as Unix writes them, from `/` or `~/`; not yet `C:\`.
    #[cfg(unix)]
    #[test]
    fn spaced_paths_in_code() {
        let dir = std::env::temp_dir().join("md spaced path");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stitched.jpg"), b"").unwrap();
        let p = dir.join("stitched.jpg").to_string_lossy().into_owned();
        assert_eq!(spaced_path(&p), Some(p.as_str()));
        assert_eq!(spaced_path(&format!(" {p} ")), Some(p.as_str()));
        assert_eq!(spaced_path("/no such/place.jpg"), None);
        assert_eq!(spaced_path("git add src/a.rs"), None);
        assert_eq!(spaced_path("/usr/bin/env node"), None);
        assert_eq!(mentioned_paths(&format!("saved at `{p}`.")), vec![p.to_string()]);
    }
    #[test]
    fn open_fences() {
        assert!(!ends_in_open_fence("plain"));
        assert!(ends_in_open_fence("text\n```rust\nfn main"));
        assert!(!ends_in_open_fence("```rust\nfn main() {}\n```\nafter"));
        // A shorter or different fence doesn't close it.
        assert!(ends_in_open_fence("````\n```\nstill code"));
        assert!(ends_in_open_fence("~~~\n```\n"));
        // A fence line with text after it is an opening, not a close.
        assert!(ends_in_open_fence("```\na\n```js"));
    }
    #[test]
    fn pasted_markup_shows_as_code() {
        let svg = "switch to\n<svg viewBox=\"0 0 18 18\">\n  <line x1=\"1\"></line>\n</svg> thanks\n\n```\n<svg></svg>\n```";
        assert_eq!(
            fence_markup(svg),
            "switch to\n\n```html\n<svg viewBox=\"0 0 18 18\">\n  <line x1=\"1\"></line>\n</svg>\n```\nthanks\n\n```\n<svg></svg>\n```"
        );
        let plist = "<?xml version=\"1.0\"?>\n<!DOCTYPE plist>\n<plist><dict><key>a</key></dict></plist>\nok";
        assert_eq!(fence_markup(plist), format!("\n```html\n{}\n```\nok", &plist[..plist.len() - 3]));
        assert_eq!(fence_markup("<path d=\"M0 0\"/>"), "\n```html\n<path d=\"M0 0\"/>\n```\n");
        // Prose HTML, unclosed tags and plain text pass through.
        for text in ["<details>\n<summary>More</summary>\nhi\n</details>", "<b>bold</b> text", "<svg unclosed", "a < b", "no markup"] {
            assert_eq!(fence_markup(text), text);
        }
    }
    #[test]
    fn finds_every_mentioned_path() {
        let text = "Recorded `out/demo.mp4` and ![shot](/tmp/a.png).\n\nSee [the clip](./clips/b.webm), and [x](<chip:file|@shots/c.png>). Twice: out/demo.mp4";
        assert_eq!(mentioned_paths(text), ["out/demo.mp4", "/tmp/a.png", "./clips/b.webm", "shots/c.png"]);
    }
    fn flatten(src: &str, breaks: Breaks) -> Inline {
        let Ok(Node::Root(root)) = markdown::to_mdast(src, &markdown::ParseOptions::gfm()) else {
            panic!()
        };
        let Node::Paragraph(p) = &root.children[0] else { panic!() };
        let mut i = Inline::default();
        i.walk(&p.children, &Style::default(), breaks);
        i
    }
    #[test]
    fn finds_images_beside_the_file() {
        let dir = std::env::temp_dir().join(format!("md-images-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/shot.png"), b"png").unwrap();
        std::fs::write(dir.join("logo.svg"), "<svg/>").unwrap();
        let find = |url: &str| super::Picture::find(url, "", Some(&dir));
        assert_eq!(find("docs/shot.png"), Some(super::Picture::Local(dir.join("docs/shot.png"))));
        assert_eq!(find("./docs/shot.png?raw=true"), Some(super::Picture::Local(dir.join("docs/shot.png"))));
        assert_eq!(find("<logo.svg>"), Some(super::Picture::Svg(dir.join("logo.svg"))));
        assert_eq!(find("missing.png"), None);
        // Messages have no folder to look in.
        assert_eq!(super::Picture::find("docs/shot.png", "", None), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_img_tags() {
        let html = r#"<p align="center"><img data-src="no.png" src="assets/logo.png" alt='Logo' width=200><IMG SRC=a.svg /></p>"#;
        let px = |w| super::Sizing { width: Some(super::Extent::Px(w)), height: None };
        assert_eq!(
            super::html_images(html),
            vec![("assets/logo.png".into(), "Logo".into(), px(200.)), ("a.svg".into(), String::new(), super::Sizing::default())]
        );
        let half = super::html_images(r#"<img src="a.png" width="50%" height="40px">"#);
        assert_eq!(half[0].2, super::Sizing { width: Some(super::Extent::Part(0.5)), height: Some(40.) });
        assert!(super::html_images("<details><summary>x</summary></details>").is_empty());
        assert_eq!(super::html_align(html), super::Align::Center);
        assert_eq!(super::html_align("<div style=\"text-align: right\">x</div>"), super::Align::Right);
        assert_eq!(super::html_align("<details>x</details>"), super::Align::Left);
    }

    #[test]
    fn local_images_leave_the_text() {
        // An absolute path on this system.
        let root = if cfg!(windows) { "C:/tmp" } else { "/tmp" };
        let i = flatten(&format!("See ![chart]({root}/chart.png) and ![remote](https://x.dev/a.png) and ![v]({root}/a.mp4)"), Breaks::Soft);
        assert_eq!(
            i.images,
            [
                (format!("{root}/chart.png"), super::Picture::Local(std::path::PathBuf::from(format!("{root}/chart.png"))), super::Sizing::default()),
                ("https://x.dev/a.png".to_string(), super::Picture::Web("remote".to_string()), super::Sizing::default()),
            ]
        );
        assert_eq!(i.text, "See  and  and [v]");
    }

    #[test]
    fn styles_inline_code_and_links() {
        let i = flatten("Run `cargo test` or see [the docs](https://x.dev) now", Breaks::Soft);
        assert_eq!(i.text, "Run cargo test or see the docs now");
        assert!(i.runs.iter().any(|(len, s)| s.code && *len == "cargo test".len()));
        assert_eq!(i.links, vec![(22..30, "https://x.dev".to_string())]);
    }
    #[test]
    fn a_chip_can_be_moved_to_the_next_line() {
        let mut i = flatten("see [my file.rs](<chip:x|@a.rs>) and [b.rs](<chip:x|@b.rs>) now", Breaks::Hard);
        let before = i.text[i.chips[1].0.clone()].to_string();
        i.break_before_chip(1);
        assert_eq!(i.text[i.chips[1].0.clone()], before, "the chip moves whole");
        assert!(i.text[..i.chips[1].0.start].ends_with("and\n"), "the space before it becomes the break: {:?}", i.text);
        assert_eq!(i.runs.iter().map(|(l, _)| l).sum::<usize>(), i.text.len(), "runs still cover the text");
        let style = |at: usize| {
            let mut end = 0;
            i.runs.iter().find(|(l, _)| { end += l; end > at }).map(|(_, s)| s.chip).unwrap()
        };
        assert!(style(i.chips[1].0.start) && !style(i.chips[1].0.start - 1), "the chip keeps its style, the break doesn't take it");
        // At a line's start already: left alone.
        let text = i.text.clone();
        i.break_before_chip(1);
        assert_eq!(i.text, text);
    }

    #[test]
    fn chip_links_become_chips() {
        let i = flatten("see [my file.rs](<chip:app-icons/file-code.svg|@src/my file.rs>) now", Breaks::Hard);
        assert_eq!(i.chips.len(), 1);
        assert_eq!(i.chips[0].1.as_ref(), "app-icons/file-code.svg");
        assert!(i.text[i.chips[0].0.clone()].contains("my\u{a0}file.rs"));
        assert!(i.links.is_empty() && i.text.starts_with("see ") && i.text.ends_with(" now"));
    }
    #[test]
    fn thread_links_become_chips_named_as_the_thread_is_now() {
        super::set_thread_names([(376, gpui::SharedString::from("iOS typing"))].into());
        let i = flatten("from [old name](chat://thread/376) and [gone](chat://thread/9)", Breaks::Hard);
        assert_eq!(i.chips.len(), 2);
        assert!(i.text[i.chips[0].0.clone()].contains("iOS\u{a0}typing"), "{:?}", i.text);
        assert_eq!(i.links.iter().map(|(_, u)| u.as_str()).collect::<Vec<_>>(), ["chat://thread/376"], "a thread that's gone isn't a link");
        assert!(i.text[i.chips[1].0.clone()].contains("gone"));
        assert_eq!(super::thread_link("chat://thread/12"), Some(12));
        assert_eq!(super::thread_link("chat://files/a"), None);
        super::set_thread_names(Default::default());
    }
    #[test]
    fn finds_paths_in_text() {
        let found = |s: &str| path_spans(s).into_iter().map(|r| s[r].to_string()).collect::<Vec<_>>();
        assert_eq!(found("Video: output/review-recordings/eng-1165/scan-to-admit.webm (about 35s)."), ["output/review-recordings/eng-1165/scan-to-admit.webm"]);
        assert_eq!(found("see (src/x.rs:12), ~/Downloads/a.png and /Users/me/notes."), ["src/x.rs:12", "~/Downloads/a.png", "/Users/me/notes"]);
        assert_eq!(found("and/or, km/h, 1.2/3.4, https://x.dev/a.rs, Cargo.toml, /"), Vec::<String>::new());
    }
    #[test]
    fn links_paths_only_when_asked() {
        let Ok(Node::Root(root)) = markdown::to_mdast("open `src/a.rs` or src/b.rs now", &markdown::ParseOptions::gfm()) else { panic!() };
        let Node::Paragraph(p) = &root.children[0] else { panic!() };
        let mut i = Inline { autolink: true, ..Inline::default() };
        i.walk(&p.children, &Style::default(), Breaks::Soft);
        assert_eq!(i.links.iter().map(|(_, u)| u.as_str()).collect::<Vec<_>>(), ["src/a.rs", "src/b.rs"]);
        assert!(flatten("open src/b.rs now", Breaks::Soft).links.is_empty());
    }
    #[test]
    fn soft_and_hard_breaks() {
        assert_eq!(flatten("one\ntwo", Breaks::Soft).text, "one two");
        assert_eq!(flatten("one\ntwo", Breaks::Hard).text, "one\ntwo");
    }
    #[test]
    fn strips_html_tags() {
        assert_eq!(strip_tags("<details><summary>More</summary> info</details>"), "More info");
    }
}
