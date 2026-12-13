//! Selecting text in the transcript. Every piece of text the transcript draws
//! is a segment, keyed by where it sits (block, then order within the block),
//! so a selection can run across paragraphs, code lines and messages. Segments
//! record their layout as they paint; the mouse handlers on the transcript
//! turn pointer positions into (segment, byte offset) ends.
use gpui::*;
use std::{cell::RefCell, collections::BTreeMap, ops::Range, rc::Rc};

/// A segment's place in the transcript: its block, then its order inside it.
pub type Key = (usize, usize);
/// One end of a selection: a segment and a byte offset into its text.
pub type Point2 = (Key, usize);

struct Segment {
    layout: TextLayout,
    bounds: Bounds<Pixels>,
    text: SharedString,
}

#[derive(Default)]
pub struct Selection {
    /// What was drawn on the last frame, and where.
    segments: BTreeMap<Key, Segment>,
    /// The text of every segment drawn since the transcript was opened, kept
    /// when it scrolls away: a list lays out only what's in view, and a
    /// selection or a find can still reach further than that.
    texts: BTreeMap<Key, SharedString>,
    /// Whether `texts` outlives a frame. Off, only what's drawn counts.
    pub keep_texts: bool,
    anchor: Option<Point2>,
    head: Option<Point2>,
    pub dragging: bool,
    /// What the find bar looks for, marked wherever it shows.
    pub find: Option<Find>,
    /// A search result picked: the paragraph to bring into view once drawn.
    pub reveal: Option<Reveal>,
    /// A paragraph just brought into view, lit for a moment.
    pub flash: Option<Flash>,
    /// Parts of the thread quoted in the message being written, marked where
    /// they show. Set afresh each render from the composer's quote chips.
    pub quotes: Vec<Quote>,
}

/// A quote chip added from the transcript and the text it came from, kept
/// while the chip stays in its thread's draft (matched by what it sends).
pub struct QuoteMark {
    pub thread: usize,
    pub sent: String,
    pub start: Point2,
    pub end: Point2,
}

/// Quoted text: its two ends in order, the tint over it, and the colours of
/// the edge and flag at its end (`badge`) and of the glyph on the flag.
#[derive(Clone)]
pub struct Quote {
    pub start: Point2,
    pub end: Point2,
    pub tint: Hsla,
    pub badge: Hsla,
    pub glyph: Hsla,
    /// Whether its end gets a flag: not while it's still being commented on.
    pub flag: bool,
}

/// Where a picked search result sits: its block, which of the block's
/// paragraphs holding `needle` (lowercase) it is, and frames left to wait for
/// it to be drawn. A block folded away is never drawn, so the wait runs out.
pub struct Reveal {
    pub block: usize,
    pub nth: usize,
    pub needle: String,
    pub frames: u8,
}

/// A segment lit for a moment, the needle marked in it, fading out.
pub struct Flash {
    pub key: Key,
    pub needle: String,
    pub tint: Hsla,
    pub began: std::time::Instant,
}

/// How long a flash holds, then how long it takes to fade.
const FLASH_HOLD: f32 = 0.9;
const FLASH_FADE: f32 = 0.9;

impl Flash {
    /// How lit it is now: whole while it holds, then down to nothing.
    fn strength(&self) -> f32 {
        let t = self.began.elapsed().as_secs_f32();
        if t <= FLASH_HOLD { 1. } else { (1. - (t - FLASH_HOLD) / FLASH_FADE).max(0.) }
    }
}

/// Text being found in the segments: the needle (lowercase), the match that's
/// current (its segment and start), and the tints for the rest and for it.
pub struct Find {
    pub needle: String,
    pub current: Option<Point2>,
    pub tint: Hsla,
    pub current_tint: Hsla,
}

pub type Shared = Rc<RefCell<Selection>>;

impl Selection {
    /// A selection whose segments' text outlives the frame they were drawn
    /// in, for a view that draws only part of what can be selected.
    pub fn keeping_texts() -> Self {
        Self { keep_texts: true, ..Self::default() }
    }
    pub fn clear(&mut self) {
        self.anchor = None;
        self.head = None;
        self.dragging = false;
    }
    /// Forget where segments were drawn; each paints itself back in. A block
    /// drawn last time keeps the text of just what it drew then, so a part
    /// folded away since isn't copied or found.
    pub fn forget_layout(&mut self) {
        if !self.keep_texts {
            self.texts.clear();
            self.segments.clear();
            return;
        }
        let mut drawn: Vec<usize> = self.segments.keys().map(|k| k.0).collect();
        drawn.dedup();
        for block in drawn {
            let gone: Vec<Key> = self.texts.range((block, 0)..=(block, usize::MAX)).map(|(k, _)| *k).filter(|k| !self.segments.contains_key(k)).collect();
            for key in gone {
                self.texts.remove(&key);
            }
        }
        self.segments.clear();
    }
    /// Forget the text drawn too: what's shown now is another transcript.
    pub fn forget_texts(&mut self) {
        self.segments.clear();
        self.texts.clear();
    }
    /// Whether any of `block` was drawn on the last frame.
    pub fn laid_out(&self, block: usize) -> bool {
        self.segments.range((block, 0)..=(block, usize::MAX)).next().is_some()
    }
    /// Whether `block` has been drawn since the transcript was opened.
    pub fn has_text(&self, block: usize) -> bool {
        self.texts.range((block, 0)..=(block, usize::MAX)).next().is_some()
    }
    /// Where `needle` (lowercase) shows in `block`'s drawn text, in reading order.
    pub fn matches_in(&self, block: usize, needle: &str) -> Vec<(Key, Range<usize>)> {
        self.texts
            .range((block, 0)..=(block, usize::MAX))
            .flat_map(|(key, text)| super::search::find(text, needle).into_iter().map(move |r| (*key, r)))
            .collect()
    }
    /// The same, among the segments laid out on the last frame.
    pub fn laid_out_matches_in(&self, block: usize, needle: &str) -> Vec<(Key, Range<usize>)> {
        self.segments
            .range((block, 0)..=(block, usize::MAX))
            .flat_map(|(key, segment)| super::search::find(&segment.text, needle).into_iter().map(move |r| (*key, r)))
            .collect()
    }
    fn ordered(&self) -> Option<(Point2, Point2)> {
        let (a, b) = (self.anchor?, self.head?);
        Some(if a <= b { (a, b) } else { (b, a) })
    }
    /// The selection's two ends in order, when it covers anything.
    pub fn span(&self) -> Option<(Point2, Point2)> {
        self.ordered().filter(|(a, b)| a != b)
    }
    pub fn is_empty(&self) -> bool {
        self.ordered().is_none_or(|(a, b)| a == b)
    }
    /// The part of a segment's text that is selected.
    fn range(&self, key: Key, len: usize) -> Option<Range<usize>> {
        let (start, end) = self.ordered()?;
        span_range((start, end), key, len)
    }
    /// The selection's ends in order, for marking it as quoted: an end at the
    /// very start of a segment is moved back to the end of the one before, so
    /// the mark stops where the selected text does.
    pub fn quoted_span(&self) -> Option<(Point2, Point2)> {
        let (start, mut end) = self.span()?;
        if end.1 == 0 && end.0 > start.0 {
            if let Some((key, text)) = self.texts.range(start.0..end.0).next_back() {
                end = (*key, text.len());
            }
        }
        Some((start, end))
    }
    /// The selected text, a line per segment.
    pub fn text(&self) -> Option<String> {
        let (start, end) = self.ordered().filter(|(a, b)| a != b)?;
        let mut parts = Vec::new();
        for (key, text) in self.texts.range(start.0..=end.0) {
            if let Some(range) = self.range(*key, text.len()) {
                parts.push(text.get(range).unwrap_or_default().to_string());
            } else if start.0 < *key && *key < end.0 {
                parts.push(String::new());
            }
        }
        Some(parts.join("\n"))
    }

    /// Every match of the find bar's needle, in reading order, as of the last paint.
    /// The segment a pending reveal points at, once it has been drawn: the
    /// block's `nth` segment holding the needle, else its last such, else its first.
    pub fn revealed(&self, reveal: &Reveal) -> Option<Key> {
        let mut block = self.segments.range((reveal.block, 0)..=(reveal.block, usize::MAX)).peekable();
        let first = *block.peek()?.0;
        let holding: Vec<Key> = block.filter(|(_, s)| !super::search::find(&s.text, &reveal.needle).is_empty()).map(|(k, _)| *k).collect();
        Some(holding.get(reveal.nth).or(holding.last()).copied().unwrap_or(first))
    }
    /// Where a segment was drawn.
    pub fn bounds(&self, key: Key) -> Option<Bounds<Pixels>> {
        self.segments.get(&key).map(|s| s.bounds)
    }
    pub fn matches(&self) -> Vec<(Key, Range<usize>)> {
        let Some(find) = &self.find else { return Vec::new() };
        self.segments
            .iter()
            .flat_map(|(key, segment)| super::search::find(&segment.text, &find.needle).into_iter().map(move |r| (*key, r)))
            .collect()
    }
    /// Where a match starts on screen as of the last paint, and its line's height.
    pub fn position(&self, (key, offset): Point2) -> Option<(Point<Pixels>, Pixels)> {
        let segment = self.segments.get(&key)?;
        Some((segment.layout.position_for_index(offset.min(segment.text.len()))?, segment.layout.line_height()))
    }

    /// Where the selection starts and ends on screen, as of the last paint: the
    /// top of the first character and the top of the line after the last, each
    /// only when its segment was drawn.
    pub fn ends(&self) -> (Option<Point<Pixels>>, Option<Point<Pixels>>) {
        match self.ordered().filter(|(a, b)| a != b) {
            Some(span) => self.ends_of(span),
            None => (None, None),
        }
    }

    /// Where a span's start and end were drawn, as for `ends`.
    pub fn ends_of(&self, (start, end): (Point2, Point2)) -> (Option<Point<Pixels>>, Option<Point<Pixels>>) {
        let at = |(key, offset): Point2| {
            let segment = self.segments.get(&key)?;
            Some((segment.layout.position_for_index(offset.min(segment.text.len()))?, segment.layout.line_height()))
        };
        (at(start).map(|(p, _)| p), at(end).map(|(p, line)| point(p.x, p.y + line)))
    }

    /// The segment and offset under `position`. Outside every segment, `strict`
    /// finds nothing; otherwise the nearest text before the pointer is used, so
    /// a drag past the edge of a paragraph still selects to its end.
    fn hit(&self, position: Point<Pixels>, strict: bool) -> Option<Point2> {
        if let Some((key, segment)) = self.segments.iter().find(|(_, s)| s.bounds.contains(&position)) {
            return Some((*key, offset(segment, position)));
        }
        if strict {
            return None;
        }
        let before = self.segments.iter().rfind(|(_, s)| s.bounds.top() <= position.y);
        match before {
            Some((key, segment)) if position.y > segment.bounds.bottom() => Some((*key, segment.text.len())),
            Some((key, segment)) => Some((*key, offset(segment, position))),
            None => self.segments.iter().next().map(|(key, _)| (*key, 0)),
        }
    }
    /// Start a selection where the mouse went down: a click places it, a double
    /// click takes the word, a triple click the whole segment. Returns whether
    /// the press landed on text.
    pub fn press(&mut self, position: Point<Pixels>, clicks: usize, extend: bool) -> bool {
        self.press_at(position, clicks, extend, true)
    }
    /// `press`, where `strict` false lets a press beside the text (past a line's
    /// end, say) land on the nearest text, as code views want.
    pub fn press_at(&mut self, position: Point<Pixels>, clicks: usize, extend: bool, strict: bool) -> bool {
        let Some((key, at)) = self.hit(position, strict) else {
            self.clear();
            return false;
        };
        let text = self.segments[&key].text.clone();
        let (from, to) = match clicks {
            2 => word(&text, at),
            n if n >= 3 => (0, text.len()),
            _ => (at, at),
        };
        if extend && self.anchor.is_some() {
            self.head = Some((key, at));
        } else {
            self.anchor = Some((key, from));
            self.head = Some((key, to));
        }
        self.dragging = true;
        true
    }
    pub fn drag(&mut self, position: Point<Pixels>) -> bool {
        if !self.dragging {
            return false;
        }
        let head = self.hit(position, false);
        if head.is_some() && head != self.head {
            self.head = head;
            return true;
        }
        false
    }
}

/// The part of a segment's text between `start` and `end`.
fn span_range((start, end): (Point2, Point2), key: Key, len: usize) -> Option<Range<usize>> {
    if key < start.0 || key > end.0 {
        return None;
    }
    let from = if key == start.0 { start.1 } else { 0 };
    let to = if key == end.0 { end.1 } else { len };
    (from < to.min(len)).then_some(from..to.min(len))
}

fn offset(segment: &Segment, position: Point<Pixels>) -> usize {
    match segment.layout.index_for_position(position) {
        Ok(i) | Err(i) => i.min(segment.text.len()),
    }
}

/// The word around byte `at`: letters, digits and underscores, or just the one character.
fn word(text: &str, at: usize) -> (usize, usize) {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let at = at.min(text.len());
    let start = text[..at].char_indices().rev().take_while(|(_, c)| is_word(*c)).last().map_or(at, |(i, _)| i);
    let end = text[at..].char_indices().find(|(_, c)| !is_word(*c)).map_or(text.len(), |(i, _)| at + i);
    if start == end {
        let next = text[at..].chars().next().map_or(0, char::len_utf8);
        return (at, at + next);
    }
    (start, end)
}

/// Text that can be selected: draws `child` (a `StyledText`, or something built
/// around one, like `InteractiveText`) with its selected part highlighted.
pub struct Selectable {
    key: Key,
    child: AnyElement,
    layout: TextLayout,
    text: SharedString,
    state: Shared,
    color: Hsla,
    cursor: bool,
}

impl Selectable {
    /// Whether the text shows the I-beam; off where something else sets the cursor.
    pub fn cursor(mut self, on: bool) -> Self {
        self.cursor = on;
        self
    }
}

/// Wrap `child`, which draws a `StyledText` whose layout is `layout`.
pub fn selectable(state: &Shared, key: Key, layout: TextLayout, text: impl Into<SharedString>, child: AnyElement, color: Hsla) -> Selectable {
    Selectable { key, child, layout, text: text.into(), state: state.clone(), color, cursor: true }
}

impl IntoElement for Selectable {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for Selectable {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }
    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) -> Hitbox {
        self.child.prepaint(window, cx);
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }
    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), hitbox: &mut Hitbox, window: &mut Window, cx: &mut App) {
        let (range, found, flash, quoted) = {
            let mut state = self.state.borrow_mut();
            state.segments.insert(self.key, Segment { layout: self.layout.clone(), bounds, text: self.text.clone() });
            state.texts.insert(self.key, self.text.clone());
            if state.flash.as_ref().is_some_and(|f| f.strength() <= 0.) {
                state.flash = None;
            }
            let flash = state.flash.as_ref().filter(|f| f.key == self.key).map(|f| {
                let strength = f.strength();
                let marks = super::search::find(&self.text, &f.needle);
                (f.tint.opacity(f.tint.a * strength), marks)
            });
            let found: Vec<(Range<usize>, Hsla)> = match &state.find {
                Some(find) => super::search::find(&self.text, &find.needle)
                    .into_iter()
                    .map(|r| {
                        let tint = if find.current == Some((self.key, r.start)) { find.current_tint } else { find.tint };
                        (r, tint)
                    })
                    .collect(),
                None => Vec::new(),
            };
            let len = self.text.len();
            let quoted: Vec<(Range<usize>, Quote)> =
                state.quotes.iter().filter_map(|q| span_range((q.start, q.end), self.key, len).map(|r| (r, q.clone()))).collect();
            (state.range(self.key, len), found, flash, quoted)
        };
        if self.cursor {
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
        }
        // Lit behind the text, a little past its edges, the needle marked over it.
        if let Some((tint, _)) = &flash {
            let pad = px(4.);
            let around = Bounds::from_corners(point(bounds.left() - pad, bounds.top() - pad / 2.), point(bounds.right() + pad, bounds.bottom() + pad / 2.));
            window.paint_quad(fill(around, tint.opacity(tint.a * 0.45)).corner_radii(px(4.)));
            window.request_animation_frame();
        }
        self.child.paint(window, cx);
        if let Some((tint, marks)) = flash {
            for range in marks {
                for rect in highlight(&self.layout, bounds, range) {
                    window.paint_quad(fill(rect, tint).corner_radii(px(2.)));
                }
            }
        }
        for (range, tint) in found {
            for rect in highlight(&self.layout, bounds, range) {
                window.paint_quad(fill(rect, tint).corner_radii(px(2.)));
            }
        }
        // Quoted in the message being written: tinted rose, with a solid edge
        // where the quote ends and a flag mounted on it.
        for (range, quote) in quoted {
            for rect in highlight(&self.layout, bounds, range.clone()) {
                window.paint_quad(fill(rect, quote.tint).corner_radii(px(2.)));
            }
            if quote.flag
                && self.key == quote.end.0
                && let Some(at) = self.layout.position_for_index(range.end)
            {
                paint_flag(window, cx, at, self.layout.line_height(), &quote);
            }
        }
        // Over the text, not under it: runs with their own background (inline
        // code, symbol marks) paint with the glyphs and would hide it.
        if let Some(range) = range {
            for rect in highlight(&self.layout, bounds, range) {
                window.paint_quad(fill(rect, self.color));
            }
        }
    }
}

/// The quote's end: a solid edge down its last line, with a flag mounted on
/// top of it, flying right, a comment glyph on the cloth.
fn paint_flag(window: &mut Window, cx: &mut App, at: Point<Pixels>, line: Pixels, quote: &Quote) {
    use gpui_component::IconNamed;
    let pole = px(2.);
    let (cloth_w, cloth_h) = (px(17.), px(13.));
    let top = at.y - cloth_h + px(2.);
    window.paint_quad(fill(Bounds::from_corners(point(at.x, top), point(at.x + pole, at.y + line)), quote.badge));
    let cloth = Bounds::new(point(at.x, top), size(cloth_w, cloth_h));
    window.paint_quad(
        fill(cloth, quote.badge).corner_radii(Corners { top_left: px(2.), top_right: px(4.), bottom_right: px(4.), bottom_left: px(0.) }),
    );
    let glyph_side = px(8.);
    let glyph = Bounds::new(point(cloth.left() + pole + (cloth_w - pole - glyph_side) / 2., cloth.top() + (cloth_h - glyph_side) / 2.), size(glyph_side, glyph_side));
    let _ = window.paint_svg(glyph, crate::icons::Glyph::Message.path(), TransformationMatrix::unit(), quote.glyph, cx);
}

/// Rectangles covering `range` of the laid-out text, a line at a time.
fn highlight(layout: &TextLayout, bounds: Bounds<Pixels>, range: Range<usize>) -> Vec<Bounds<Pixels>> {
    let line = layout.line_height();
    let (Some(start), Some(end)) = (layout.position_for_index(range.start), layout.position_for_index(range.end)) else {
        return vec![bounds];
    };
    if start.y == end.y {
        return vec![Bounds::from_corners(start, point(end.x, end.y + line))];
    }
    let mut rects = vec![Bounds::from_corners(start, point(bounds.right(), start.y + line))];
    if end.y > start.y + line {
        rects.push(Bounds::from_corners(point(bounds.left(), start.y + line), point(bounds.right(), end.y)));
    }
    rects.push(Bounds::from_corners(point(bounds.left(), end.y), point(end.x.max(bounds.left() + px(4.)), end.y + line)));
    rects
}

#[cfg(test)]
mod tests {
    use super::{span_range, word};

    #[test]
    fn quotes_cover_their_part_of_each_segment() {
        let span = (((1, 2), 4), ((3, 0), 6));
        assert_eq!(span_range(span, (1, 1), 10), None, "before it");
        assert_eq!(span_range(span, (1, 2), 10), Some(4..10), "where it starts");
        assert_eq!(span_range(span, (2, 0), 8), Some(0..8), "the whole of one between");
        assert_eq!(span_range(span, (3, 0), 3), Some(0..3), "an end past the text stops at it");
        assert_eq!(span_range(span, (3, 1), 10), None, "after it");
        assert_eq!(span_range((((0, 0), 5), ((0, 0), 5)), (0, 0), 9), None, "nothing between equal ends");
    }

    #[test]
    fn words_stop_at_punctuation() {
        assert_eq!(word("let foo_bar = 1;", 6), (4, 11));
        assert_eq!(word("a = b", 2), (2, 3));
        assert_eq!(word("héllo wörld", 8), (7, 13));
    }
}
