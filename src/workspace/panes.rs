//! What opens beside the chat: a file, a diff, or a terminal.
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui_component::{ActiveTheme, Icon, IconName, scroll::ScrollableElement};
use std::sync::Arc;

/// A diff row: 20px, or the editor's line where its size needs more.
fn line_h() -> f32 {
    crate::theme::editor_line_height().max(20.)
}
/// The file header's Open with button, where its list opens.
pub(super) const OPEN_WITH: &str = "open-with";
/// Unchanged lines kept around each change in a diff.
const CONTEXT: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LineKind {
    Hunk,
    Context,
    Add,
    Del,
}

pub(super) struct DiffLine {
    pub kind: LineKind,
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub text: String,
}

/// What the bar beside a run of changed lines says of it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Bar {
    Added,
    Removed,
    Replaced,
}

/// The quiet gap drawn between two hunks.
const GAP: f32 = 14.;
/// Rows drawn past each edge of what shows, so a scroll lands on drawn rows.
const OVERSCAN: usize = 12;

/// A diff's rows (`diff_lines`) and everything about them that takes reading
/// them all: worked out once, off the UI thread, and drawn from on every frame.
pub(super) struct DiffRows {
    pub lines: Vec<DiffLine>,
    /// Each run of changed lines' bar, by row.
    bars: Vec<Option<Bar>>,
    /// The indent step in columns, and each row's count of indent guides.
    unit: usize,
    levels: Vec<u16>,
    /// The longest line, in characters, and the widest line number, in digits.
    longest: usize,
    digits: usize,
    /// How many hunk headers come before each row, and before the end.
    hunks_before: Vec<u32>,
    pub adds: usize,
    pub dels: usize,
}

impl DiffRows {
    pub(super) fn new(old: &str, new: &str, tab: usize) -> Self {
        let lines = diff_lines(old, new, tab);
        // Each run of changed lines gets one bar: added, removed, or replaced
        // when it holds both.
        let mut bars = vec![None; lines.len()];
        let mut i = 0;
        while i < lines.len() {
            if matches!(lines[i].kind, LineKind::Add | LineKind::Del) {
                let start = i;
                while i < lines.len() && matches!(lines[i].kind, LineKind::Add | LineKind::Del) {
                    i += 1;
                }
                let run = &lines[start..i];
                let adds = run.iter().any(|l| l.kind == LineKind::Add);
                let dels = run.iter().any(|l| l.kind == LineKind::Del);
                bars[start..i].fill(Some(match (adds, dels) {
                    (true, true) => Bar::Replaced,
                    (true, false) => Bar::Added,
                    _ => Bar::Removed,
                }));
            } else {
                i += 1;
            }
        }
        let (unit, levels) = syntax::indent_guides(&lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>());
        let mut hunks_before = Vec::with_capacity(lines.len() + 1);
        let mut hunks = 0;
        for line in &lines {
            hunks_before.push(hunks);
            hunks += u32::from(line.kind == LineKind::Hunk);
        }
        hunks_before.push(hunks);
        Self {
            bars,
            unit,
            levels,
            longest: lines.iter().map(|l| l.text.chars().count()).max().unwrap_or(0),
            digits: lines.iter().filter_map(|l| l.new.or(l.old)).max().unwrap_or(1).to_string().len(),
            hunks_before,
            adds: lines.iter().filter(|l| l.kind == LineKind::Add).count(),
            dels: lines.iter().filter(|l| l.kind == LineKind::Del).count(),
            lines,
        }
    }

    /// How far down row `n` starts (or, for the row count, where the rows end)
    /// with lines `line` tall. A hunk header draws as a gap, and the first as
    /// nothing.
    fn top(&self, n: usize, line: f32) -> f32 {
        let hunks = self.hunks_before[n] as usize;
        (n - hunks) as f32 * line + hunks.saturating_sub(1) as f32 * GAP
    }

    /// The rows to draw for what shows between `from` and `to` down the view.
    fn showing(&self, from: f32, to: f32, line: f32) -> std::ops::Range<usize> {
        let count = self.lines.len();
        let search = |past: &dyn Fn(usize) -> bool| {
            let (mut low, mut high) = (0, count);
            while low < high {
                let mid = (low + high) / 2;
                if past(mid) { low = mid + 1 } else { high = mid }
            }
            low
        };
        let first = search(&|n| self.top(n + 1, line) <= from);
        let last = search(&|n| self.top(n, line) < to);
        first.saturating_sub(OVERSCAN)..(last + OVERSCAN).min(count)
    }
}

/// What a diff pane draws: its rows, and each side's syntax once it's read.
#[derive(Clone)]
pub(super) struct DiffShown {
    pub rows: Rc<DiffRows>,
    before: Option<Rc<syntax::Highlights>>,
    after: Option<Rc<syntax::Highlights>>,
}

/// A diff pane's two texts and what was worked out from them. While newer
/// texts are being read, what was drawn for the last ones stays up.
pub(super) struct DiffModel {
    old: Arc<str>,
    new: Arc<str>,
    tab: usize,
    shown: Option<DiffShown>,
    /// Whether `shown` is of these texts, not ones before them.
    fresh: bool,
}

/// Blame for both sides of a diff pane, and which texts it was read for.
#[derive(Clone)]
pub(super) struct DiffBlame {
    sides: (u64, u64),
    old: Option<Rc<crate::git::FileInfo>>,
    new: Option<Rc<crate::git::FileInfo>>,
}

fn hash_text(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Where a diff pane's cursor is, and what to say about who wrote that line.
pub(super) struct Cursor {
    row: usize,
    blame: Option<DiffBlame>,
    now: i64,
}

/// The pane whose lines are selected.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum LineSource {
    File(PathBuf),
    /// A file's change in the current thread.
    Diff(PathBuf),
    /// A file's change from the Git panel, staged or not.
    GitDiff(PathBuf, bool),
    /// A file's change in a commit: the repository's root, the commit, and
    /// the file's path in it.
    Commit(PathBuf, String, PathBuf),
}
impl LineSource {
    /// The file the pane shows.
    pub(super) fn path(&self) -> PathBuf {
        match self {
            Self::File(path) | Self::Diff(path) | Self::GitDiff(path, _) => path.clone(),
            Self::Commit(root, _, path) => root.join(path),
        }
    }
}

/// Whole lines selected in a file or diff pane, by row: a file's line index, or
/// a diff's row in `diff_lines`.
#[derive(Clone)]
pub(super) struct LineSelection {
    pub source: LineSource,
    anchor: usize,
    head: usize,
    pub(super) dragging: bool,
}
impl LineSelection {
    pub(super) fn new(source: LineSource, anchor: usize, head: usize) -> Self {
        Self { source, anchor, head, dragging: false }
    }
    pub(super) fn rows(&self) -> std::ops::RangeInclusive<usize> {
        self.anchor.min(self.head)..=self.anchor.max(self.head)
    }
}

/// The tint over selected code, as the transcript draws its selection.
fn text_tint(colors: Palette) -> Hsla {
    Hsla::from(rgb(colors.blue)).opacity(0.28)
}

/// Width of the column the line-selection controls sit in.
pub(super) const GUTTER: f32 = 22.;

/// How a code view lets lines be picked: who to tell, which pane this is, and
/// the rows already picked.
pub(super) type Select<'a> = (&'a WeakEntity<Workspace>, &'a LineSource, Option<std::ops::RangeInclusive<usize>>);

/// A code row, led by a gutter for picking lines: a `+` shows on hover; a click
/// picks the line, shift-click extends, and a drag from the gutter extends over
/// the rows it passes. Picked lines draw as one pill down the gutter with the
/// `+` at its top, which adds them to the chat.
fn code_row(colors: Palette, select: Option<&Select>, n: usize) -> Div {
    // Full width, so a flashed or selected line is tinted to the pane's edge.
    let line = row().w_full().h(px(line_h())).group("code-line");
    let Some(select) = select else {
        return line;
    };
    let (this, source, _) = select;
    let (moved, up) = ((*this).clone(), (*this).clone());
    let drag_source = (*source).clone();
    line.child(line_gutter(colors, select, n, false))
        .on_mouse_move(move |e: &MouseMoveEvent, _, cx| {
            if e.pressed_button == Some(MouseButton::Left) {
                moved.update(cx, |s, cx| s.drag_line(&drag_source, n, cx)).ok();
            }
        })
        .on_mouse_up(MouseButton::Left, move |_, _, cx| {
            up.update(cx, |s, _| {
                if let Some(lines) = &mut s.line_selection {
                    lines.dragging = false;
                }
            })
            .ok();
        })
}

/// The gutter that leads a code row, for picking lines: see `code_row`. With
/// `show`, its `+` shows without the row being hovered.
pub(super) fn line_gutter(colors: Palette, select: &Select, n: usize, show: bool) -> Stateful<Div> {
    let (this, source, picked) = select;
    let span = picked.as_ref().filter(|rows| rows.contains(&n)).map(|rows| (*rows.start(), *rows.end()));
    let plus = || icon(gpui_component::IconName::Plus).size(px(11.)).text_color(rgb(colors.primary_text));
    let mark = match span {
        Some((a, b)) if a != b => {
            let (first, last) = (n == a, n == b);
            div().w(px(16.)).h_full().flex().flex_col().child(
                div()
                    .flex_1()
                    .w_full()
                    .when(first, |s| s.mt(px((line_h() - 16.) / 2.)).rounded_t(px(8.)))
                    .when(last, |s| s.mb(px((line_h() - 16.) / 2.)).rounded_b(px(8.)))
                    .bg(rgb(colors.blue))
                    .when(first, |s| s.child(div().h(px(16.)).flex().items_center().justify_center().child(plus()))),
            )
        }
        _ => div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(16.))
            .rounded(px(4.))
            .bg(rgb(colors.blue))
            .when(span.is_none() && !show, |s| s.opacity(0.).group_hover("code-line", |s| s.opacity(1.)))
            .child(plus()),
    };
    let adds = span.is_some_and(|(a, _)| a == n);
    let down = (*this).clone();
    let press_source = (*source).clone();
    div()
        .id(("code-gutter", n))
        .debug_selector(move || format!("code-gutter:{n}"))
        .w(px(GUTTER))
        .h_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .child(mark)
        .when(adds, |s| s.tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("Comment").build(w, cx)))
        .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            down.update(cx, |s, cx| s.press_gutter(press_source.clone(), n, e.modifiers.shift, window, cx)).ok();
        })
}

/// A diff's rows as a unified diff: hunk headers and `+`/`-`/` ` lines.
fn diff_text(lines: &[DiffLine]) -> String {
    lines
        .iter()
        .map(|l| match l.kind {
            LineKind::Hunk => l.text.clone(),
            LineKind::Add => format!("+{}", l.text),
            LineKind::Del => format!("-{}", l.text),
            LineKind::Context => format!(" {}", l.text),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The line numbers `lines` cover: new-side ones, or old-side when only removals.
fn diff_span(lines: &[DiffLine]) -> Option<(usize, usize)> {
    let span = |nums: Vec<usize>| Some((*nums.iter().min()?, *nums.iter().max()?));
    span(lines.iter().filter_map(|l| l.new).collect()).or_else(|| span(lines.iter().filter_map(|l| l.old).collect()))
}

/// A unified diff of two texts, hunk by hunk.
/// Tabs are drawn `tab` columns wide.
pub(super) fn diff_lines(old: &str, new: &str, tab: usize) -> Vec<DiffLine> {
    use similar::ChangeTag;
    let diff = similar::TextDiff::from_lines(old, new);
    let mut lines = Vec::new();
    for group in diff.grouped_ops(CONTEXT) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        let (old_range, new_range) = (first.old_range().start..last.old_range().end, first.new_range().start..last.new_range().end);
        lines.push(DiffLine {
            kind: LineKind::Hunk,
            old: None,
            new: None,
            text: format!("@@ -{},{} +{},{} @@", old_range.start + 1, old_range.len(), new_range.start + 1, new_range.len()),
        });
        for change in group.iter().flat_map(|op| diff.iter_changes(op)) {
            lines.push(DiffLine {
                kind: match change.tag() {
                    ChangeTag::Insert => LineKind::Add,
                    ChangeTag::Delete => LineKind::Del,
                    ChangeTag::Equal => LineKind::Context,
                },
                old: change.old_index().map(|i| i + 1),
                new: change.new_index().map(|i| i + 1),
                text: syntax::expand_tabs_to(change.value().trim_end_matches(['\n', '\r']), tab),
            });
        }
    }
    lines
}

/// Where a pane's content came from: a path, and whatever belongs at the far end.
pub(super) fn pane_header(colors: Palette, glyph: impl Into<Icon>, path: &str, trailing: impl IntoElement) -> Div {
    let (name, dir) = split_path(path);
    row()
        .h(px(30.))
        .flex_shrink_0()
        .px_3()
        .gap(px(6.))
        .border_b_1()
        .border_color(rgb(colors.row_border))
        .mono_font()
        .text_size(px(crate::theme::mono_size()))
        .child(icon(glyph).size(px(13.)).flex_shrink_0().text_color(rgb(colors.muted)))
        // A long path gives way: its folders shrink to an ellipsis, while the
        // file's name and what's on the right stay whole.
        .child(
            row()
                .debug_selector(|| "pane-path".into())
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .when(!dir.is_empty(), |s| {
                    s.child(div().min_w_0().flex_shrink(1.).overflow_hidden().text_ellipsis().text_color(rgb(colors.muted)).child(format!("{dir}/")))
                })
                .child(div().flex_shrink_0().child(name.to_string())),
        )
        .child(div().debug_selector(|| "pane-trailing".into()).flex_shrink_0().child(trailing))
}

/// A file's change drawn as Zed draws one: hunks of the new file with the removed
/// lines among them, a coloured bar down the gutter beside each change, line
/// numbers, syntax colours, and a quiet gap between hunks instead of `@@` lines.
/// Only the rows showing between `visible.0` and `visible.1` down the view are
/// drawn, with room left for the rest. Returns the rows, the longest line in
/// characters, and the gutter's width.
#[allow(clippy::too_many_arguments)]
fn diff_body(
    colors: Palette,
    shown: &DiffShown,
    visible: (f32, f32),
    offset: Pixels,
    select: Option<Select>,
    decor: Decor,
    code_text: &select::Shared,
    cursor: Option<Cursor>,
    window: &Window,
) -> (Div, usize, f32) {
    let model = &*shown.rows;
    let (count, line_h) = (model.lines.len(), line_h());
    let hue = |bar| match bar {
        Bar::Added => colors.green,
        Bar::Removed => colors.red,
        Bar::Replaced => colors.amber,
    };
    let guides = Guides::new(colors, window, model.unit);
    let width = model.digits as f32 * 8. + 20.;
    let range = model.showing(visible.0, visible.1, line_h);
    let mut rows = col().w_full().pb_4().editor_font().child(div().h(px(model.top(range.start, line_h))));
    for n in range.clone() {
        let line = &model.lines[n];
        if line.kind == LineKind::Hunk {
            if n > 0 {
                rows = rows.child(div().h(px(GAP)).bg(rgb(colors.chrome)).border_y_1().border_color(rgb(colors.row_border)));
            }
            continue;
        }
        let side = match line.kind {
            LineKind::Del => shown.before.as_ref().zip(line.old),
            _ => shown.after.as_ref().zip(line.new),
        };
        let marks = side
            .and_then(|(styles, n)| styles.line(colors.dark, n - 1))
            // A line that doesn't match its source can't take that source's ranges.
            .filter(|marks| marks.iter().all(|(r, _)| r.end <= line.text.len() && line.text.is_char_boundary(r.end)))
            .unwrap_or_default();
        let row_marks = select.as_ref().map(|(_, source, _)| decor.row(source, n));
        let linked = row_marks.as_ref().is_some_and(|m| m.link.is_some());
        let marks = match row_marks {
            Some(row_marks) => symbols::overlay(marks, &line.text, row_marks, decor.tints),
            None => marks,
        };
        let selected = select.as_ref().and_then(|(_, _, rows)| rows.as_ref()).is_some_and(|rows| rows.contains(&n));
        let here = cursor.as_ref().filter(|c| c.row == n);
        let bg = match line.kind {
            _ if selected => Some(colors.selected),
            LineKind::Add => Some(colors.green_tint),
            LineKind::Del => Some(colors.red_tint),
            _ if here.is_some() => Some(colors.hover),
            _ => None,
        };
        // A removed line was last written in the old side; the rest, in the new.
        let note = here.and_then(|c| {
            let blame = c.blame.as_ref()?;
            let (side, at) = match line.kind {
                LineKind::Del => (blame.old.as_deref()?, line.old?),
                _ => (blame.new.as_deref()?, line.new?),
            };
            let (this, source, _) = select.as_ref()?;
            blame_note(colors, side, at - 1, c.now, super::history::BlameHover { this: (*this).clone(), path: source.path() })
        });
        let text = SharedString::from(line.text.clone());
        let pick = select.as_ref().map(|(this, source, _)| Pick { this: (*this).clone(), source: (*source).clone(), line: text.clone(), row: n, linked, text: code_text.clone(), tint: text_tint(colors) });
        let cells = code_row(colors, select.as_ref(), n)
            .when_some(bg, |s, bg| s.bg(rgb(bg)))
            .child(div().w(px(3.)).h_full().flex_shrink_0().when_some(model.bars[n], |s, bar| s.bg(rgb(hue(bar)))))
            // Removed lines have no place in the new file, so no number.
            .child(number(colors, if line.kind == LineKind::Del { None } else { line.new }, width).pr_3())
            .child(code_cell(offset, StyledText::new(text.clone()).with_highlights(marks), guides.at(model.levels[n]), pick, note));
        rows = rows.child(cells);
    }
    let gutter = if select.is_some() { GUTTER } else { 0. };
    (rows.child(div().h(px(model.top(count, line_h) - model.top(range.end, line_h)))), model.longest, gutter + 3. + width + 12.)
}

/// Vertical indent guides for one code row: how many, the gap between them
/// (an indent step in pixels), and their colour.
#[derive(Clone, Copy)]
struct Guides {
    count: u16,
    step: Pixels,
    color: Hsla,
}

impl Guides {
    /// A code view's guide spacing and colour; each row then sets its own count.
    fn new(colors: Palette, window: &Window, unit: usize) -> Self {
        Self { count: 0, step: editor_glyph_width(window) * unit as f32, color: rgb(colors.row_border).into() }
    }

    fn at(self, count: u16) -> Self {
        // With guides turned off, every row has none.
        Self { count: if syntax::show_guides() { count } else { 0 }, ..self }
    }
}

/// The width of one character in the code font.
pub(super) fn glyph_width(window: &Window) -> Pixels {
    text_width_in(window, "0000000000", crate::theme::mono_size(), mono()) / 10.
}
/// The width of one character in the editor's font, which open files and diffs use.
pub(super) fn editor_glyph_width(window: &Window) -> Pixels {
    text_width_in(window, "0000000000", crate::theme::editor_size(), crate::theme::editor_family()) / 10.
}

/// Who to tell when a line's code is clicked or hovered, which pane and row
/// it is, and the line as shown.
struct Pick {
    this: WeakEntity<Workspace>,
    source: LineSource,
    line: SharedString,
    row: usize,
    /// The word under the pointer here is a link (⌘ held).
    linked: bool,
    /// Text selected in the pane.
    text: select::Shared,
    tint: Hsla,
}

/// The marks code views draw over their lines: the picked symbol and the link
/// under the pointer while ⌘ is held.
pub(super) struct Decor<'a> {
    pub symbol: Option<&'a symbols::SymbolMark>,
    pub link: Option<&'a super::lsp::Link>,
    pub tints: symbols::Tints,
}
impl Decor<'_> {
    fn row(&self, source: &LineSource, row: usize) -> symbols::RowMarks<'_> {
        let mut marks = self.symbol.map(|s| s.row(source, row)).unwrap_or_default();
        marks.link = self.link.filter(|l| &l.source == source && l.row == row).map(|l| l.range.clone());
        marks
    }
}

pub(super) fn tints(colors: Palette) -> symbols::Tints {
    symbols::Tints {
        read: Hsla::from(rgb(colors.blue)).opacity(if colors.dark { 0.24 } else { 0.18 }),
        write: Hsla::from(rgb(colors.amber)).opacity(if colors.dark { 0.28 } else { 0.24 }),
        link: rgb(colors.blue).into(),
    }
}

/// A line's code, shifted left by how far the view has scrolled sideways and
/// clipped at the gutter, which stays put. Indent guides scroll with the code.
/// A plain click on a word picks it, anywhere else lets it go; ⌘-click goes to
/// its definition and ⌘⇧-click lists its references. Resting on a word shows
/// what the server knows about it.
fn code_cell(offset: Pixels, text: StyledText, guides: Guides, pick: Option<Pick>, after: Option<AnyElement>) -> Stateful<Div> {
    let lines = (0..guides.count).map(|k| {
        div().absolute().top_0().bottom_0().left(guides.step * k as f32).w(px(1.)).bg(guides.color)
    });
    let layout = text.layout().clone();
    let id = pick.as_ref().map_or(0, |p| p.row);
    let text = match &pick {
        Some(p) => select::selectable(&p.text, (p.row, 0), layout.clone(), p.line.clone(), text.into_any_element(), p.tint)
            .cursor(!p.linked)
            .into_any_element(),
        None => text.into_any_element(),
    };
    div()
        .id(("code-cell", id))
        .flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .items_center()
        .overflow_hidden()
        .when_some(pick, |s, pick| {
            let s = s.when(pick.linked, |s| s.cursor_pointer());
            let pick = Rc::new(pick);
            let (down, moved, left) = (pick.clone(), pick.clone(), pick);
            let (l1, l2) = (layout.clone(), layout);
            s.on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, window, cx| {
                let at = l1.index_for_position(e.position).ok();
                let Pick { this, source, line, row, .. } = &*down;
                let m = e.modifiers;
                let (source, row) = (source.clone(), *row);
                this.update(cx, |s, cx| {
                    s.place_cursor(&source, row, cx);
                    // ⌘-click on the Mac, Ctrl-click elsewhere, goes to definition.
                    if !m.secondary(cx) {
                        s.press_text(&source, e.position, e.click_count, m.shift, window, cx);
                    }
                    match (m.secondary(cx), m.shift, m.alt || (if cfg!(target_os = "macos") { m.control } else { m.platform })) {
                    (true, true, false) => s.find_references_at(source, row, line, at, e.position, window, cx),
                    (true, false, false) => s.go_to_definition_at(source, row, line, at, e.position, window, cx),
                    (false, false, false) => s.pick_symbol(source, row, line, at, e.position, window, cx),
                    _ => {}
                    }
                })
                .ok();
            })
            .on_mouse_move(move |e: &MouseMoveEvent, _, cx| {
                // The text hasn't been laid out yet on the frame it first shows.
                let at = l2.index_for_position(e.position).ok();
                let Pick { this, source, line, row, text, .. } = &*moved;
                if text.borrow().dragging {
                    return;
                }
                this.update(cx, |s, cx| s.hover_code(source, *row, line, at, e.modifiers.secondary(cx), e.position, cx)).ok();
            })
            .on_hover(move |hovered: &bool, _, cx| {
                if !*hovered {
                    let Pick { this, source, row, .. } = &*left;
                    this.update(cx, |s, cx| s.leave_code(source, *row, cx)).ok();
                }
            })
        })
        .child(
        div()
            .relative()
            .h_full()
            .flex()
            .items_center()
            .flex_shrink_0()
            .whitespace_nowrap()
            .pr_4()
            .ml(-offset)
            // Where a row's code starts, for tests that point at words.
            .debug_selector(move || format!("code:{id}"))
            .children(lines)
            .child(text)
            .children(after),
    )
}

/// How far a code view has scrolled sideways, how wide its longest line is, and
/// how much room its code has: enough to keep the scroll in bounds.
#[derive(Clone, Default)]
pub(super) struct Sideways {
    offset: Pixels,
    content: Pixels,
    viewport: Pixels,
    /// Up-and-down scroll of a view that has no handle of its own, for its scrollbar.
    scroll: ScrollHandle,
    /// The axis the current swipe is held to, and when it last moved.
    axis: Option<Axis>,
    moved: Option<std::time::Instant>,
    /// Where a drag on the sideways scrollbar began, and the offset then.
    drag: Option<(Pixels, Pixels)>,
    hover: bool,
}

impl Sideways {
    fn max(&self) -> Pixels {
        (self.content - self.viewport).max(px(0.))
    }

    /// The sideways scrollbar's thumb within `track`, when there is anywhere to scroll.
    fn thumb(&self, track: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
        let max = self.max();
        if max <= px(0.) || self.content <= px(0.) {
            return None;
        }
        let width = (track.size.width * (self.viewport / self.content)).max(px(24.)).min(track.size.width);
        let left = track.left() + (track.size.width - width) * (self.offset / max);
        Some(Bounds::new(point(left, track.top() + px(2.)), size(width, track.size.height - px(4.))))
    }
}

/// A swipe that goes quiet this long is over. Wheels that scroll by pixels send
/// no start or end, so the pause is all that tells one turn from the next.
const SWIPE_PAUSE: std::time::Duration = std::time::Duration::from_millis(120);

/// The axis a scroll by pixels moves a code view along. It keeps to the one it
/// is `held` to, so a swipe doesn't drift diagonally, until it plainly turns
/// the other way.
fn swipe_axis(held: Option<Axis>, d: Point<Pixels>) -> Axis {
    let (x, y) = (d.x.abs(), d.y.abs());
    match held {
        Some(Axis::Vertical) => if x > y * 3. { Axis::Horizontal } else { Axis::Vertical },
        Some(Axis::Horizontal) => if y > x * 3. { Axis::Vertical } else { Axis::Horizontal },
        None => if x > y { Axis::Horizontal } else { Axis::Vertical },
    }
}

/// Where a code view's sideways scrollbar runs: along the bottom, right of the
/// line numbers and clear of the up-and-down scrollbar.
fn sideways_track(bounds: Bounds<Pixels>, gutter: f32) -> Bounds<Pixels> {
    let left = bounds.left() + px(gutter);
    let right = bounds.right() - px(12.);
    Bounds::new(point(left, bounds.bottom() - px(10.)), size((right - left).max(px(0.)), px(10.)))
}

/// Who last changed a file's line and when, written after the code of the
/// line the cursor is on; hovering shows the commit.
pub(super) fn blame_note(colors: Palette, git: &crate::git::FileInfo, i: usize, now: i64, hover: super::history::BlameHover) -> Option<AnyElement> {
    let commit = git.commits[(*git.blame.get(i)?)?].clone();
    let who = if commit.committed() { format!("{}, {}", commit.author, ago(now - commit.time)) } else { "You, not committed yet".to_owned() };
    Some(
        row()
            .id(("blame", i))
            .debug_selector(|| "blame-note".into())
            .ml(px(48.))
            .gap_1()
            .flex_shrink_0()
            .text_color(rgb(colors.quiet))
            .hover(|s| s.text_color(rgb(colors.muted)))
            .child(icon(Glyph::Branch).size(px(12.)))
            .child(who)
            // A card the pointer can cross over to, whose hash opens the commit.
            .on_hover(move |hovered, window, cx| {
                let point = window.mouse_position();
                let _ = hover.this.update(cx, |s, cx| if *hovered { s.blame_hovered(commit.clone(), &hover.path, point, cx) } else { s.blame_left(cx) });
            })
            .into_any_element(),
    )
}

/// A span of seconds as a short "how long ago".
pub(super) fn ago(seconds: i64) -> String {
    let (minute, hour, day) = (60, 3600, 86400);
    match seconds.max(0) {
        s if s < hour => format!("{} min ago", (s / minute).max(1)),
        s if s < day => format!("{} hr ago", s / hour),
        s if s < 2 * day => "yesterday".to_owned(),
        s if s < 30 * day => format!("{} days ago", s / day),
        s if s < 365 * day => format!("{} mo ago", s / (30 * day)),
        s => format!("{} yr ago", s / (365 * day)),
    }
}

/// A row of a file view: one of the file's lines, or one of HEAD's lines a
/// change replaced, shown above it while that change is open.
#[derive(Clone)]
/// What a click on a change's bar does: open or close the change starting at
/// `hunk`, and whether it's open now.
pub(super) struct BarToggle {
    pub this: WeakEntity<Workspace>,
    pub path: PathBuf,
    pub hunk: usize,
    pub open: bool,
}

/// The bar beside a file's line numbers marking its change since HEAD: green
/// for added, amber for changed, and a red notch where lines were removed. A
/// change that replaced or removed lines opens them above it on a click.
pub(super) fn change_bar(colors: Palette, id: usize, mark: Option<crate::git::Mark>, toggle: Option<BarToggle>) -> Stateful<Div> {
    use crate::git::Mark;
    let notch = || div().absolute().left(px(-2.)).w(px(7.)).h(px(2.)).bg(rgb(colors.red));
    let bar = div()
        .relative()
        .w(px(3.))
        .h_full()
        .when_some(mark, |s, mark| match mark {
            Mark::Added => s.bg(rgb(colors.green)),
            Mark::Modified => s.bg(rgb(colors.amber)),
            Mark::RemovedAbove => s.child(notch().top_0()),
            Mark::RemovedBelow => s.child(notch().bottom_0()),
        });
    bar_cell(id, bar, toggle)
}

/// A change bar's room, wider than the bar so it's easy to hit.
pub(super) fn bar_cell(id: usize, bar: Div, toggle: Option<BarToggle>) -> Stateful<Div> {
    div().id(("change-bar", id)).debug_selector(move || format!("change-bar:{id}")).h_full().w(px(13.)).flex_shrink_0().child(bar).when_some(toggle, |s, t| {
        let tip = if t.open { "Hide the previous version" } else { "Show the previous version" };
        s.cursor_pointer()
            .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip).build(w, cx))
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                t.this.update(cx, |s, cx| s.toggle_hunk(&t.path, t.hunk, cx)).ok();
            })
    })
}

fn number(colors: Palette, n: Option<usize>, width: f32) -> Div {
    div()
        .w(px(width))
        .flex_shrink_0()
        .text_right()
        .text_color(rgb(colors.quiet))
        .child(n.map(|n| n.to_string()).unwrap_or_default())
}

impl Workspace {
    /// A path as headers show it: from its project root, or from home (`~/…`)
    /// when it's outside the project, such as a library's source.
    pub(super) fn relative(&self, path: &Path) -> String {
        let relative = self.current_project().relative(path);
        if relative.is_absolute() { crate::model::tilde(&relative) } else { relative.to_string_lossy().into_owned() }
    }

    /// Open or close the change starting at line `hunk`: HEAD's lines it
    /// replaced show above it while open.
    pub(super) fn toggle_hunk(&mut self, path: &Path, hunk: usize, cx: &mut Context<Self>) {
        let open = self.hunks_open.entry(path.to_path_buf()).or_default();
        if !open.remove(&hunk) {
            open.insert(hunk);
        }
        cx.notify();
    }

    /// The header's way out to another editor: a list of the installed ones.
    pub(super) fn open_with_button(&self, path: &Path, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let trigger = row()
            .id(OPEN_WITH)
            .debug_selector(|| OPEN_WITH.into())
            .h(px(22.))
            .px(px(6.))
            .gap(px(4.))
            .rounded(px(4.))
            .cursor_pointer()
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.muted))
            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
            .child(icon(IconName::ExternalLink).size(px(13.)))
            .child("Open with")
            .child(icon(IconName::ChevronDown).size(px(12.)));
        let path = path.to_path_buf();
        self.popover_trigger(OPEN_WITH, trigger, Anchor::TopRight, 220., None, move |s, _, _| {
            super::chrome::open_with_entries(&s.editors, &path, false)
        }, cx)
    }

    pub(super) fn sideways_offset(&self, key: &SharedString) -> Pixels {
        self.sideways.borrow().get(key).map_or(px(0.), |s| s.offset)
    }

    /// Wrap a code view whose lines are drawn with `code_cell`: sideways scrolling
    /// over it shifts the code and leaves the line numbers where they are.
    pub(super) fn scroll_sideways(&self, key: SharedString, longest: usize, gutter: f32, glyph: Pixels, view: impl IntoElement, cx: &mut Context<Self>) -> Div {
        let content = glyph * longest as f32 + px(16.);
        self.sideways.borrow_mut().entry(key.clone()).or_default().content = content;
        let store = self.sideways.clone();
        let view_id = cx.entity_id();
        let theme = cx.theme();
        let (thumb, thumb_hover) = (theme.scrollbar_thumb, theme.scrollbar_thumb_hover);
        div().relative().size_full().child(view).child(
            canvas(
                {
                    let store = store.clone();
                    let key = key.clone();
                    move |bounds, window, _| {
                        let mut all = store.borrow_mut();
                        let s = all.entry(key).or_default();
                        s.viewport = bounds.size.width - px(gutter);
                        s.offset = s.offset.min(s.max());
                        window.insert_hitbox(bounds, HitboxBehavior::Normal)
                    }
                },
                move |bounds, hitbox, window, _| {
                    let track = sideways_track(bounds, gutter);
                    if let Some(bar) = store.borrow().get(&key).and_then(|s| s.thumb(track)) {
                        let lit = store.borrow().get(&key).is_some_and(|s| s.drag.is_some()) || track.contains(&window.mouse_position());
                        window.paint_quad(fill(bar, if lit { thumb_hover } else { thumb }).corner_radii(px(3.)));
                    }

                    // A swipe moves one axis at a time, so code doesn't drift
                    // diagonally. Sideways ones are kept from the list beneath.
                    let (s1, k1, h1) = (store.clone(), key.clone(), hitbox.clone());
                    window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture || !h1.should_handle_scroll(window) {
                            return;
                        }
                        let mut all = s1.borrow_mut();
                        let side = all.entry(k1.clone()).or_default();
                        let d = e.delta.pixel_delta(px(line_h()));
                        let sideways = match e.delta {
                            // A wheel turns sideways with shift.
                            ScrollDelta::Lines(_) => {
                                side.axis = None;
                                e.modifiers.shift || d.x.abs() > d.y.abs()
                            }
                            ScrollDelta::Pixels(_) => {
                                let now = std::time::Instant::now();
                                if matches!(e.touch_phase, TouchPhase::Started) || side.moved.is_none_or(|at| now.duration_since(at) > SWIPE_PAUSE) {
                                    side.axis = None;
                                }
                                if d.x != px(0.) || d.y != px(0.) {
                                    side.axis = Some(swipe_axis(side.axis, d));
                                    side.moved = Some(now);
                                }
                                side.axis == Some(Axis::Horizontal)
                            }
                        };
                        if !sideways {
                            return;
                        }
                        cx.stop_propagation();
                        // Only a shifted wheel click stands in for a sideways one.
                        let dx = if matches!(e.delta, ScrollDelta::Lines(_)) && d.x == px(0.) { d.y } else { d.x };
                        let next = (side.offset - dx).clamp(px(0.), side.max());
                        if next != side.offset {
                            side.offset = next;
                            cx.notify(view_id);
                        }
                    });

                    // The scrollbar: drag its thumb, or press the track to jump there.
                    let (s2, k2, h2) = (store.clone(), key.clone(), hitbox.clone());
                    window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble || e.button != MouseButton::Left || !h2.is_hovered(window) || !track.contains(&e.position) {
                            return;
                        }
                        let mut all = s2.borrow_mut();
                        let Some(side) = all.get_mut(&k2) else { return };
                        let Some(bar) = side.thumb(track) else { return };
                        if !bar.contains(&e.position) {
                            // Center the thumb under the press.
                            let room = track.size.width - bar.size.width;
                            let at = (e.position.x - track.left() - bar.size.width / 2.).clamp(px(0.), room);
                            side.offset = if room > px(0.) { side.max() * (at / room) } else { px(0.) };
                        }
                        side.drag = Some((e.position.x, side.offset));
                        cx.stop_propagation();
                        cx.notify(view_id);
                    });
                    let s3 = store.clone();
                    let k3 = key.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, _, _, cx| {
                        let mut all = s3.borrow_mut();
                        let Some(side) = all.get_mut(&k3) else { return };
                        let hovering = track.contains(&e.position);
                        if side.drag.is_none() {
                            if hovering != side.hover {
                                side.hover = hovering;
                                cx.notify(view_id);
                            }
                            return;
                        }
                        let (Some((x, from)), Some(bar)) = (side.drag, side.thumb(track)) else { return };
                        let room = track.size.width - bar.size.width;
                        if room > px(0.) {
                            side.offset = (from + (e.position.x - x) * (side.max() / room)).clamp(px(0.), side.max());
                            cx.stop_propagation();
                            cx.notify(view_id);
                        }
                    });
                    let s4 = store.clone();
                    window.on_mouse_event(move |e: &MouseUpEvent, _, _, cx| {
                        if e.button == MouseButton::Left
                            && let Some(side) = s4.borrow_mut().get_mut(&key)
                            && side.drag.take().is_some()
                        {
                            cx.notify(view_id);
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
    }

    /// A change between two texts, as `diff_body` draws it, scrolling up and down
    /// as a whole and sideways under a fixed gutter.
    pub(super) fn diff_pane(&self, key: SharedString, source: LineSource, old: &str, new: &str, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(shown) = self.diff_model(&source, old, new, cx) else {
            // Being read; it lands in a moment.
            return div().size_full().into_any_element();
        };
        if shown.rows.lines.is_empty() {
            return empty(colors, Glyph::FileDiff, "No changes", "The two sides are the same.").into_any_element();
        }
        let this = cx.weak_entity();
        let select = Some((&this, &source, self.selected_rows(&source)));
        let decor = Decor { symbol: self.symbol.as_ref(), link: self.servers.link.as_ref(), tints: tints(colors) };
        let cursor = self.cursor_line.get(&source).map(|&row| Cursor {
            row,
            blame: self.show_blame.then(|| self.diff_blame_for(&source, old, new, cx)).flatten(),
            now: chrono::Utc::now().timestamp(),
        });
        let scroll = self.sideways.borrow_mut().entry(key.clone()).or_default().scroll.clone();
        // What shows of the rows: from how far the view has scrolled, down a
        // window's height (the pane is never taller). The scroll is held to
        // the rows there are, as it will be once they're laid out, so rows
        // that grew fewer never leave the view looking past their end.
        let height = shown.rows.top(shown.rows.lines.len(), line_h()) + 16.;
        let top = (-f32::from(scroll.offset().y)).min(height - f32::from(scroll.bounds().size.height)).max(0.);
        let visible = (top, top + f32::from(window.viewport_size().height));
        let (rows, longest, gutter) =
            diff_body(colors, &shown, visible, self.sideways_offset(&key), select, decor, &self.code_text_for(&source), cursor, window);
        let list = div().id(key.clone()).size_full().overflow_y_scroll().map(own_axis).track_scroll(&scroll).child(rows);
        self.code_text.borrow_mut().forget_layout();
        self.scroll_sideways(key, longest, gutter, editor_glyph_width(window), list, cx)
            .vertical_scrollbar(&scroll)
            .on_mouse_move(cx.listener(Self::drag_text))
            .on_mouse_up(MouseButton::Left, cx.listener(|s, _, _, cx| s.release_text(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|s, _, _, cx| s.release_text(cx)))
            .into_any_element()
    }

    /// What to draw for a diff pane's two texts. Their rows and syntax are
    /// worked out in the background the first time these texts are seen: the
    /// rows land first and draw plain, then the colours. Until then this is
    /// what the pane drew last, if anything.
    fn diff_model(&self, source: &LineSource, old: &str, new: &str, cx: &mut Context<Self>) -> Option<DiffShown> {
        let tab = syntax::tab_width();
        let mut all = self.diff_models.borrow_mut();
        let last = match all.get(source) {
            Some(known) if known.tab == tab && &*known.old == old && &*known.new == new => return known.shown.clone(),
            Some(known) => known.shown.clone(),
            None => None,
        };
        // Panes long closed leave theirs behind.
        if all.len() >= 32 {
            all.clear();
        }
        let (old, new): (Arc<str>, Arc<str>) = (old.into(), new.into());
        all.insert(source.clone(), DiffModel { old: old.clone(), new: new.clone(), tab, shown: last.clone(), fresh: false });
        let name = source.path().to_string_lossy().into_owned();
        let source = source.clone();
        cx.spawn(async move |this, cx| {
            let background = cx.background_executor().clone();
            let rows = background.spawn({
                let (old, new) = (old.clone(), new.clone());
                async move { DiffRows::new(&old, &new, tab) }
            });
            let syntax = syntax::language(&name).is_some().then(|| {
                let (old, new) = (old.clone(), new.clone());
                background.spawn(async move { (syntax::parse_text(&name, &old, tab), syntax::parse_text(&name, &new, tab)) })
            });
            let land = |shown: DiffShown, plain: bool, cx: &mut AsyncApp| {
                let _ = this.update(cx, |s, cx| {
                    let mut all = s.diff_models.borrow_mut();
                    // Unless the texts moved on meanwhile.
                    let Some(model) = all.get_mut(&source).filter(|m| Arc::ptr_eq(&m.old, &old) && Arc::ptr_eq(&m.new, &new)) else { return };
                    // Rows without their colours replace nothing already drawn.
                    if plain && model.shown.is_some() {
                        return;
                    }
                    (model.shown, model.fresh) = (Some(shown), true);
                    cx.notify();
                });
            };
            let rows = Rc::new(rows.await);
            let Some(syntax) = syntax else {
                return land(DiffShown { rows, before: None, after: None }, false, cx);
            };
            land(DiffShown { rows: rows.clone(), before: None, after: None }, true, cx);
            let (before, after) = syntax.await;
            let colours = |side: Option<syntax::Parsed>| side.map(|parsed| Rc::new(parsed.into()));
            land(DiffShown { rows, before: colours(before), after: colours(after) }, false, cx);
        })
        .detach();
        last
    }

    /// Whether a diff pane's rows have their syntax colours yet.
    #[cfg(test)]
    pub(super) fn diff_coloured(&self, source: &LineSource) -> bool {
        self.diff_models.borrow().get(source).is_some_and(|m| m.fresh && m.shown.as_ref().is_some_and(|s| s.after.is_some()))
    }

    /// A diff pane's rows, as `diff_lines` makes them of its two sides: the
    /// ones worked out for drawing it when they're in hand.
    pub(super) fn diff_rows(&self, source: &LineSource) -> Option<Rc<DiffRows>> {
        let (old, new) = self.diff_sides(source)?;
        let tab = syntax::tab_width();
        let known = self.diff_models.borrow().get(source).filter(|m| m.fresh && m.tab == tab && *m.old == *old && *m.new == *new).and_then(|m| m.shown.clone());
        Some(known.map_or_else(|| Rc::new(DiffRows::new(&old, &new, tab)), |shown| shown.rows))
    }

    /// Put a pane's cursor on row `row`, where its blame shows.
    pub(super) fn place_cursor(&mut self, source: &LineSource, row: usize, cx: &mut Context<Self>) {
        if self.cursor_line.insert(source.clone(), row) != Some(row) {
            cx.notify();
        }
    }

    /// Blame for a diff pane's sides, as last read; reads it again in the
    /// background when the sides have changed since.
    fn diff_blame_for(&self, source: &LineSource, old: &str, new: &str, cx: &mut Context<Self>) -> Option<DiffBlame> {
        let (LineSource::Diff(path) | LineSource::GitDiff(path, _)) = source else { return None };
        let sides = (hash_text(old), hash_text(new));
        let mut all = self.diff_blame.borrow_mut();
        match all.get(source) {
            Some(known) if known.sides == sides => return Some(known.clone()),
            _ => {}
        }
        // Marked as read, so the frames until it lands don't read it again.
        all.insert(source.clone(), DiffBlame { sides, old: None, new: None });
        let (source, path, old, new) = (source.clone(), path.clone(), old.to_owned(), new.to_owned());
        cx.spawn(async move |this, cx| {
            let read = cx.background_executor().spawn(async move {
                // A new file has no old side worth blaming.
                let old = (!old.is_empty()).then(|| crate::git::blame_text(&path, &old)).flatten();
                (old, crate::git::blame_text(&path, &new))
            });
            let (old, new) = read.await;
            let (old, new) = (old.map(Rc::new), new.map(Rc::new));
            let _ = this.update(cx, |s, cx| {
                let mut all = s.diff_blame.borrow_mut();
                // Unless the sides moved on meanwhile.
                if let Some(known) = all.get_mut(&source).filter(|k| k.sides == sides) {
                    (known.old, known.new) = (old, new);
                    cx.notify();
                }
            });
        })
        .detach();
        None
    }

    /// The text selection for a pane showing `source`: a selection made in
    /// another pane no longer shows.
    /// Whether a window shows `source`: the main one's active tab, or a detached file.
    fn showing(&self, source: &LineSource) -> bool {
        let active = self.tabs.get(self.active).map(|t| &t.kind);
        match source {
            LineSource::File(path) => self.in_popout(path) || active == Some(&TabKind::File(path.clone())),
            LineSource::Diff(path) => active == Some(&TabKind::Diff(path.clone())),
            LineSource::GitDiff(path, staged) => active == Some(&TabKind::GitDiff(path.clone(), *staged)),
            LineSource::Commit(root, sha, path) => {
                active == Some(&TabKind::CommitDiff(root.clone(), sha.clone(), path.clone()))
                    || active == Some(&TabKind::Commits(root.clone()))
                        && self.histories.get(root).is_some_and(|h| h.selected.as_ref() == Some(sha) && h.file.as_ref() == Some(path))
            }
        }
    }

    fn code_text_for(&self, source: &LineSource) -> select::Shared {
        match &self.code_text_source {
            Some(owner) if owner == source => self.code_text.clone(),
            // Text selected in a pane still showing — the other window's, with a
            // file detached — stays; this pane draws with a selection of its own.
            Some(owner) if self.showing(owner) => select::Shared::default(),
            _ => {
                self.code_text.borrow_mut().clear();
                self.code_text.clone()
            }
        }
    }

    /// A press on a line's code: places the text cursor, takes a word on a
    /// double click and the line on a triple, and extends with shift.
    fn press_text(&mut self, source: &LineSource, at: Point<Pixels>, clicks: usize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let same = self.code_text_source.as_ref() == Some(source);
        if !same {
            self.code_text.borrow_mut().clear();
            self.code_text_source = Some(source.clone());
        }
        self.line_selection = None;
        self.selection.borrow_mut().clear();
        self.code_text.borrow_mut().press_at(at, clicks, extend && same, false);
        // Away from the composer, so ⌘ C reaches the workspace.
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn drag_text(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if e.pressed_button == Some(MouseButton::Left) && self.code_text.borrow_mut().drag(e.position) {
            cx.notify();
        }
    }

    fn release_text(&mut self, cx: &mut Context<Self>) {
        let mut text = self.code_text.borrow_mut();
        if text.dragging {
            text.dragging = false;
            cx.notify();
        }
    }

    /// The code selected in a file or diff pane, as the lines show it.
    pub(super) fn code_text_selected(&self) -> Option<String> {
        let (((first, _), from), ((last, _), to)) = self.code_text.borrow().span()?;
        let source = self.code_text_source.as_ref()?;
        // Each row as drawn and as written, which differ where tabs were expanded.
        let lines: Vec<Option<(String, String)>> = match source {
            LineSource::File(path) => {
                let Some(Ok(file)) = self.files.get(path) else { return None };
                let shown = file.lines.get(first..=last.min(file.lines.len().checked_sub(1)?))?;
                shown.iter().zip(file.text.lines().skip(first)).map(|(s, raw)| Some((s.to_string(), raw.to_string()))).collect()
            }
            _ => {
                let (old, new) = self.diff_sides(source)?;
                let all = &self.diff_rows(source)?.lines;
                let raw = |text: &str, n: Option<usize>| n.and_then(|n| text.lines().nth(n - 1)).map(str::to_string);
                // Hunk headers aren't drawn, so they aren't copied.
                all.get(first..=last.min(all.len().checked_sub(1)?))?
                    .iter()
                    .map(|l| match l.kind {
                        LineKind::Hunk => None,
                        LineKind::Del => Some((l.text.clone(), raw(&old, l.old).unwrap_or_else(|| l.text.clone()))),
                        _ => Some((l.text.clone(), raw(&new, l.new).unwrap_or_else(|| l.text.clone()))),
                    })
                    .collect()
            }
        };
        let picked: Vec<&str> = lines
            .iter()
            .enumerate()
            .filter_map(|(k, line)| {
                let (shown, raw) = line.as_ref()?;
                let i = first + k;
                let a = if i == first { from.min(shown.len()) } else { 0 };
                let b = if i == last { to.min(shown.len()) } else { shown.len() };
                Some(syntax::source_span(raw, a, b.max(a)))
            })
            .collect();
        Some(picked.join("\n"))
    }

    /// The rows the code selection runs over, as whole lines to add to the chat.
    pub(super) fn code_text_lines(&self) -> Option<LineSelection> {
        let (((first, _), _), ((last, _), _)) = self.code_text.borrow().span()?;
        Some(LineSelection { source: self.code_text_source.clone()?, anchor: first, head: last, dragging: false })
    }

    /// The selected rows, when they are in `source`.
    pub(super) fn selected_rows(&self, source: &LineSource) -> Option<std::ops::RangeInclusive<usize>> {
        self.line_selection.as_ref().filter(|l| &l.source == source).map(LineSelection::rows)
    }

    /// A press in a code row's gutter. The `+` atop picked lines adds them to
    /// the chat; anywhere else picks lines.
    pub(super) fn press_gutter(&mut self, source: LineSource, n: usize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !extend && self.selected_rows(&source).is_some_and(|rows| *rows.start() == n) {
            self.add_to_chat(&AddToChat, window, cx);
            return;
        }
        self.press_line(source, n, extend, window, cx);
    }

    fn press_line(&mut self, source: LineSource, n: usize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.place_cursor(&source, n, cx);
        self.selection.borrow_mut().clear();
        self.code_text.borrow_mut().clear();
        match &mut self.line_selection {
            Some(lines) if extend && lines.source == source => {
                lines.head = n;
                lines.dragging = true;
            }
            _ => self.line_selection = Some(LineSelection { source, anchor: n, head: n, dragging: true }),
        }
        // Away from the composer, so Escape reaches the workspace.
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn drag_line(&mut self, source: &LineSource, n: usize, cx: &mut Context<Self>) {
        if let Some(lines) = &mut self.line_selection
            && lines.dragging
            && &lines.source == source
            && lines.head != n
        {
            lines.head = n;
            cx.notify();
        }
    }

    /// The texts a diff source compares, as its pane shows them.
    pub(super) fn diff_sides(&self, source: &LineSource) -> Option<(String, String)> {
        match source {
            LineSource::File(_) => None,
            LineSource::Diff(path) => {
                let (old, new) = self.current_thread()?.change_sides(path)?;
                Some((old.unwrap_or_default(), new))
            }
            LineSource::GitDiff(path, staged) => match self.git_diffs.get(&(path.clone(), *staged)) {
                Some(Ok(crate::git::Diff::Text { old, new })) => Some((old.clone(), new.clone())),
                _ => None,
            },
            LineSource::Commit(root, sha, path) => match self.histories.get(root)?.diffs.get(&(sha.clone(), path.clone())) {
                Some(Ok(crate::git::Diff::Text { old, new })) => Some((old.clone(), new.clone())),
                _ => None,
            },
        }
    }

    /// The selected lines as a mention to add to the composer.
    pub(super) fn lines_mention(&self, lines: &LineSelection) -> Option<FileMention> {
        let root = self.current_project().path.as_deref();
        let rows = lines.rows();
        match &lines.source {
            LineSource::File(path) => {
                let Some(Ok(file)) = self.files.get(path) else { return None };
                let picked = file.lines.get(*rows.start()..=(*rows.end()).min(file.lines.len().checked_sub(1)?))?;
                let text = picked.iter().map(|l| l.as_ref()).collect::<Vec<&str>>().join("\n");
                Some(super::mentions::file_lines_mention(path, root, rows.start() + 1, rows.start() + picked.len(), &text))
            }
            LineSource::Diff(_) | LineSource::GitDiff(..) | LineSource::Commit(..) => {
                let path = &lines.source.path();
                let all = &self.diff_rows(&lines.source)?.lines;
                let picked = all.get(*rows.start()..=(*rows.end()).min(all.len().checked_sub(1)?))?;
                // A leading hunk header says nothing a line range doesn't.
                let picked = if picked.first().is_some_and(|l| l.kind == LineKind::Hunk) { &picked[1..] } else { picked };
                if picked.is_empty() {
                    return None;
                }
                Some(super::mentions::diff_lines_mention(path, root, diff_span(picked), &diff_text(picked)))
            }
        }
    }

    pub(super) fn diff_view(&self, path: PathBuf, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let relative = self.relative(&path);
        let Some((old, new)) = self.current_thread().and_then(|t| t.change_sides(&path)) else {
            return empty(colors, Glyph::FileDiff, relative, "This thread hasn't changed this file.").into_any_element();
        };
        let source = LineSource::Diff(path.clone());
        let pane = self.diff_pane(SharedString::from(format!("diff-{}", path.display())), source.clone(), old.as_deref().unwrap_or(""), &new, window, cx);
        // Counted with the rows, once they're in.
        let counts = self.diff_models.borrow().get(&source).and_then(|m| m.shown.as_ref().map(|shown| (shown.rows.adds, shown.rows.dels)));
        col()
            .size_full()
            .child(pane_header(
                colors,
                Glyph::FileDiff,
                &relative,
                row()
                    .gap_3()
                    .when(old.is_none(), |s| s.child(pill("New file", colors.green, colors.green_tint).font_family(crate::theme::ui_font())))
                    .when_some(counts, |s, (adds, dels)| s.child(stat(colors, adds as u32, dels as u32))),
            ))
            .child(div().flex_1().min_h_0().child(pane))
            .into_any_element()
    }

    pub(super) fn terminal_view(&self, cwd: &Path, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        match self.terminals.get(cwd) {
            Some(Ok(terminal)) => terminal.clone().into_any_element(),
            Some(Err(error)) => empty(colors, Glyph::Terminal, "Could not start terminal", error.clone()).into_any_element(),
            None => empty(colors, Glyph::Terminal, "Terminal", "Open a terminal to start a shell.").into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DiffRows, GAP, LineKind, OVERSCAN, diff_lines, diff_span, diff_text, swipe_axis};
    use gpui::{Axis, point, px};

    #[test]
    fn a_swipe_keeps_its_axis_until_it_turns() {
        let d = |x: f32, y: f32| point(px(x), px(y));
        assert_eq!(swipe_axis(None, d(1., 4.)), Axis::Vertical);
        assert_eq!(swipe_axis(None, d(4., 1.)), Axis::Horizontal);
        // Drift across the held axis doesn't turn it.
        assert_eq!(swipe_axis(Some(Axis::Vertical), d(5., 3.)), Axis::Vertical);
        assert_eq!(swipe_axis(Some(Axis::Horizontal), d(3., 5.)), Axis::Horizontal);
        // The other wheel, or a plain change of direction, does.
        assert_eq!(swipe_axis(Some(Axis::Vertical), d(6., 0.)), Axis::Horizontal);
        assert_eq!(swipe_axis(Some(Axis::Horizontal), d(0., -6.)), Axis::Vertical);
    }

    #[test]
    fn diff_snippets_mark_lines_and_span_the_new_side() {
        let lines = diff_lines("a\nb\nc\n", "a\nB\nc\n", 4);
        assert_eq!(diff_text(&lines[1..]), " a\n-b\n+B\n c");
        assert_eq!(diff_span(&lines[2..4]), Some((2, 2)));
        assert_eq!(diff_span(&lines[2..3]), Some((2, 2)));
    }

    #[test]
    fn numbers_both_sides_of_a_diff() {
        let lines = diff_lines("a\nb\nc\n", "a\nB\nc\nd\n", 4);
        let shape: Vec<_> = lines.iter().map(|l| (l.kind == LineKind::Hunk, l.old, l.new, l.text.as_str())).collect();
        assert_eq!(
            shape,
            [
                (true, None, None, "@@ -1,3 +1,4 @@"),
                (false, Some(1), Some(1), "a"),
                (false, Some(2), None, "b"),
                (false, None, Some(2), "B"),
                (false, Some(3), Some(3), "c"),
                (false, None, Some(4), "d"),
            ]
        );
    }

    #[test]
    fn rows_know_where_they_sit_and_which_show() {
        // Two hunks: lines 2 and 20 of 30 change.
        let old: String = (1..=30).map(|n| format!("{n}\n")).collect();
        let new = old.replace("\n2\n", "\ntwo\n").replace("\n20\n", "\ntwenty\n");
        let rows = DiffRows::new(&old, &new, 4);
        assert_eq!((rows.adds, rows.dels, rows.digits), (2, 2, 2));
        let second = rows.lines.iter().rposition(|l| l.kind == LineKind::Hunk).unwrap();
        // The first header takes no room; the second, a gap.
        assert_eq!((rows.top(0, 20.), rows.top(1, 20.), rows.top(2, 20.)), (0., 0., 20.));
        assert_eq!(rows.top(second + 1, 20.) - rows.top(second, 20.), GAP);
        let count = rows.lines.len();
        assert_eq!(rows.top(count, 20.), (count - 2) as f32 * 20. + GAP);
        // All of a short diff is drawn; a far view of a long one leaves its start out.
        assert_eq!(rows.showing(0., 600., 20.), 0..count);
        let long: String = (1..=400).map(|n| format!("line {n}\n")).collect();
        let rows = DiffRows::new("", &long, 4);
        assert_eq!(rows.showing(0., 100., 20.), 0..6 + OVERSCAN);
        assert_eq!(rows.showing(4000., 4100., 20.), 201 - OVERSCAN..206 + OVERSCAN);
        assert_eq!(rows.showing(1e6, 2e6, 20.), 401 - OVERSCAN..401);
    }
}
