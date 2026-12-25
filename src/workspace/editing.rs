//! The file pane: gpui-component's code editor, with what the read-only viewer
//! used to draw around the code put back through the editor's decorations
//! (see the vendored crate's PATCHES.md):
//!
//! - Git's change bars; a click on one shows the lines it replaced, inline
//!   above it, as rows that take room but aren't text;
//! - a gutter for picking whole lines to add to the chat;
//! - blame for the cursor's line;
//! - the picked symbol's other uses, and ⌘-hover links;
//! - ⌘-click to a definition, ⌘⇧-click for references, hover cards, and a
//!   right-click menu, all through the language servers the workspace runs.
//!
//! The language server code works in the viewer's terms: rows of the file
//! with tabs expanded (`files[path].lines`). `files[path]` follows the
//! editor's text on every change, so it stays the one place positions are
//! read from; this module converts at the edge, between the editor's byte
//! offsets and those rows.
//!
//! Edits are written back when the editor loses focus, a moment after typing
//! stops, or only with ⌘ S, as the settings say. A file that changes on disk
//! under unsaved edits isn't overwritten either way: the pane asks whether to
//! reload it or keep what was typed.
use super::lsp::read_text;
use super::panes::{BarToggle, LineSource, bar_cell, blame_note, change_bar, line_gutter, pane_header, tints};
use super::symbols::{self, RowMarks};
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui_component::{
    IconName, Selectable as _, Sizable,
    button::{Button, ButtonVariants},
    input::{Editor, EditorState, InputEvent, Position, RopeExt as _, TabSize},
};
use gpui_base::input::{
    BlockRow, GutterBuilder, GutterRow, GutterSlot, InputHitArea, LineDecoration, LineDecorationCollection, LineDecorationProvider, RowBuilder,
    Spacer, SpacerProvider, TextDecoration, TextDecorationCollection,
};
use std::{cell::RefCell, collections::BTreeMap, ops::Range};

/// How long typing pauses before the language server and the change bars
/// catch up with the text.
const SYNC_DELAY: Duration = Duration::from_millis(150);
/// The change bar's room, between the line numbers and the code.
const BAR: f32 = 13.;

/// How a file that can be drawn (Markdown, SVG) shows in its tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Preview {
    #[default]
    Source,
    /// Source on the left, drawn on the right.
    Split,
    Rendered,
}

/// What a file draws as, when it draws as more than text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Drawable {
    Markdown,
    Svg,
}

/// An SVG drawn as a PNG at twice its size, for sharpness, with the size it
/// shows at.
type SvgPicture = chat_widgets::mermaid::Picture;

thread_local! {
    /// The last drawing of each SVG, by a hash of the text it was drawn from:
    /// drawing again on every frame would be slow.
    static SVG_PICTURES: RefCell<HashMap<PathBuf, (u64, Option<SvgPicture>)>> = RefCell::default();
}

fn svg_picture(path: &Path, text: &str) -> Option<SvgPicture> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    let hash = hasher.finish();
    if let Some(hit) = SVG_PICTURES.with_borrow(|c| c.get(path).filter(|(h, _)| *h == hash).map(|(_, p)| p.clone())) {
        return hit;
    }
    let picture = draw_svg(path, text);
    SVG_PICTURES.with_borrow_mut(|c| c.insert(path.to_path_buf(), (hash, picture.clone())));
    picture
}

fn draw_svg(path: &Path, text: &str) -> Option<SvgPicture> {
    chat_widgets::mermaid::svg_picture(text, path.parent())
}

pub(super) fn drawable(path: &Path) -> Option<Drawable> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "md" | "markdown" | "mdx" | "mdown" | "mkd" => Some(Drawable::Markdown),
        "svg" => Some(Drawable::Svg),
        _ => None,
    }
}

/// A file open in an editor.
pub(super) struct Edit {
    pub input: Entity<EditorState>,
    /// What the pane draws in and around the text, as the editor reads it.
    hooks: Hooks,
    /// The text on disk as last read or written: what "unsaved" is against.
    saved: String,
    pub dirty: bool,
    /// The file changed on disk while there were unsaved edits.
    pub conflict: bool,
    /// The pending save of the After a delay mode.
    save_soon: Option<Task<()>>,
    /// The pending catch-up of the server and the change bars.
    sync_soon: Option<Task<()>>,
    /// A line to put the cursor on and centre, once the editor is laid out.
    reveal: Option<usize>,
    _changes: Subscription,
}

/// Everything the file pane adds to an editor. Built on every render (it's
/// all behind `Rc`s) and handed over with [`Hooks::apply`].
#[derive(Clone, Default)]
pub(super) struct Decorations {
    /// The slot left of the line numbers, and its element per line.
    pub left_width: Pixels,
    pub left: Option<GutterBuilder>,
    /// The slot between the line numbers and the text, and its element per line.
    pub right_width: Pixels,
    pub right: Option<GutterBuilder>,
    /// Rows drawn above lines, by line, and what draws them. The element spans
    /// the editor's width, gutter included, and the rows' height.
    pub blocks: Rc<BTreeMap<usize, usize>>,
    pub block: Option<RowBuilder>,
    /// An element after the end of a line's text.
    pub line_end: Option<(usize, RowBuilder)>,
    /// Backgrounds over whole lines, by line range.
    pub line_backgrounds: Rc<Vec<(Range<usize>, Hsla)>>,
    /// Text styles over byte ranges, over the syntax colours.
    pub highlights: Rc<Vec<(Range<usize>, HighlightStyle)>>,
    pub on_mouse: Option<TextMouseHook>,
}

/// Sees the pointer over the text first; returning true keeps it from the editor.
pub(super) type TextMouseHook = Rc<dyn Fn(&TextMouse, &mut Window, &mut App) -> bool>;

/// The pointer over the text.
#[derive(Clone, Debug)]
pub(super) struct TextMouse {
    pub kind: TextMouseKind,
    /// The byte offset in the text under the pointer.
    pub offset: usize,
    pub position: Point<Pixels>,
    pub modifiers: Modifiers,
    pub click_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TextMouseKind {
    Down(MouseButton),
    Move,
}

/// An editor's spacer rows and line backgrounds, read by it when it lays
/// out, and its text styles: kept here so a render that changes nothing
/// doesn't make it lay out again.
struct Hooks {
    blocks: Rc<RefCell<Rc<BTreeMap<usize, usize>>>>,
    backgrounds: Rc<RefCell<Rc<Vec<(Range<usize>, Hsla)>>>>,
    highlights: TextDecorationCollection,
    _backgrounds: LineDecorationCollection,
    on_mouse: Rc<RefCell<Option<TextMouseHook>>>,
}

struct Blocks(Rc<RefCell<Rc<BTreeMap<usize, usize>>>>);

impl SpacerProvider for Blocks {
    fn spacers(&self, lines: Range<usize>, _: &App) -> Vec<Spacer> {
        self.0.borrow().range(lines).map(|(&line, &rows)| Spacer::above(line, rows)).collect()
    }
}

struct Backgrounds(Rc<RefCell<Rc<Vec<(Range<usize>, Hsla)>>>>);

impl LineDecorationProvider for Backgrounds {
    fn line_decorations(&self, rows: Range<usize>, _: &App) -> Vec<LineDecoration> {
        let backgrounds = self.0.borrow();
        backgrounds
            .iter()
            .flat_map(|(lines, color)| (lines.start.max(rows.start)..lines.end.min(rows.end)).map(|row| LineDecoration::new(row).with_background(*color)))
            .collect()
    }
}

impl Hooks {
    fn new(state: &mut EditorState, cx: &mut Context<EditorState>) -> Self {
        let blocks = Rc::new(RefCell::new(Rc::default()));
        let backgrounds = Rc::new(RefCell::new(Rc::default()));
        state.set_spacer_provider(Some(Rc::new(Blocks(blocks.clone()))), cx);
        let lines = state.create_line_decorations_collection(Rc::new(Backgrounds(backgrounds.clone())), cx);
        Hooks { blocks, backgrounds, highlights: state.create_decorations_collection(Vec::new(), cx), _backgrounds: lines, on_mouse: Rc::default() }
    }

    /// Hand `decorations` to `input`'s editor; it lays out again only for
    /// what changed.
    fn apply(&self, input: &Entity<EditorState>, d: Decorations, cx: &mut App) {
        input.update(cx, |s, cx| {
            s.set_gutter_slots(d.left.map(|b| GutterSlot::new(d.left_width, b)), d.right.map(|b| GutterSlot::new(d.right_width, b)));
            s.set_spacer_renderer(d.block);
            s.set_line_end(d.line_end);
            if *self.blocks.borrow() != d.blocks {
                *self.blocks.borrow_mut() = d.blocks;
                s.refresh_spacers(cx);
            }
            if *self.backgrounds.borrow() != d.line_backgrounds {
                *self.backgrounds.borrow_mut() = d.line_backgrounds;
                cx.notify();
            }
        });
        self.highlights.set(d.highlights.iter().map(|(range, style)| TextDecoration::new(range.clone(), *style)).collect(), cx);
        *self.on_mouse.borrow_mut() = d.on_mouse;
    }
}

/// Hands presses and moves over `input`'s text to the pane's hook before the
/// editor sees them; drawn over the editor, it takes no room of its own.
fn mouse_hook_layer(input: Entity<EditorState>, hook: Rc<RefCell<Option<TextMouseHook>>>) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let over_text = {
                let input = input.clone();
                move |position: Point<Pixels>, cx: &App| match input.read(cx).hit_test(position) {
                    Some(hit) if !hit.spacer => match hit.area {
                        InputHitArea::Text { offset, .. } => Some(offset),
                        _ => None,
                    },
                    _ => None,
                }
            };
            let (down, hook_down, at_down) = (hitbox.clone(), hook.clone(), over_text.clone());
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if !phase.capture() || !down.is_hovered(window) {
                    return;
                }
                let (Some(hook), Some(offset)) = (hook_down.borrow().clone(), at_down(e.position, cx)) else { return };
                let mouse = TextMouse { kind: TextMouseKind::Down(e.button), offset, position: e.position, modifiers: e.modifiers, click_count: e.click_count };
                if hook(&mouse, window, cx) {
                    cx.stop_propagation();
                }
            });
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if !phase.capture() || e.pressed_button.is_some() || !hitbox.is_hovered(window) {
                    return;
                }
                let (Some(hook), Some(offset)) = (hook.borrow().clone(), over_text(e.position, cx)) else { return };
                let mouse = TextMouse { kind: TextMouseKind::Move, offset, position: e.position, modifiers: e.modifiers, click_count: 0 };
                if hook(&mouse, window, cx) {
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

/// Whether the file indents with tabs: most of its first indented lines do.
fn hard_tabs(text: &str) -> bool {
    let indented: Vec<bool> = text.lines().filter(|l| l.starts_with(['\t', ' '])).take(50).map(|l| l.starts_with('\t')).collect();
    indented.iter().filter(|&&t| t).count() * 2 > indented.len()
}

/// A text's lines as written (`\r` kept off) with the byte each starts at.
fn raw_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut at = 0;
    text.split('\n').map(move |line| {
        let start = at;
        at += line.len() + 1;
        (start, line.strip_suffix('\r').unwrap_or(line))
    })
}

/// Byte `ix` of a line as written, in the line as shown (tabs expanded).
fn shown_at(raw: &str, ix: usize) -> usize {
    let mut ix = ix.min(raw.len());
    while !raw.is_char_boundary(ix) {
        ix -= 1;
    }
    syntax::expand_tabs(&raw[..ix]).len()
}

/// Byte `shown` of a line as shown, in the line as written.
fn raw_at(raw: &str, shown: usize) -> usize {
    let span = syntax::source_span(raw, shown, shown);
    span.as_ptr() as usize - raw.as_ptr() as usize
}

/// Where byte `offset` of `text` is: its row, the row as shown, and the byte
/// in that.
fn locate(text: &str, offset: usize) -> Option<(usize, String, usize)> {
    let (row, (start, raw)) = raw_lines(text).enumerate().take_while(|(_, (start, _))| *start <= offset).last()?;
    Some((row, syntax::expand_tabs(raw), shown_at(raw, offset - start)))
}

impl FileView {
    /// A view of `text` as an editor holds it.
    pub fn from_text(text: String) -> Self {
        let lines = syntax::lines(&text);
        FileView { text, lines }
    }
}

impl Workspace {
    pub(super) fn save_delay(&self) -> Duration {
        Duration::from_millis(self.settings.save_delay_ms.unwrap_or(preferences::DEFAULT_SAVE_DELAY).clamp(100, 60_000))
    }

    /// Wrap long lines in every open editor, or stop, and keep the choice.
    pub(super) fn toggle_word_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wrap = !self.settings.word_wrap;
        self.settings.word_wrap = wrap;
        let _ = self.settings.save();
        for edit in self.edits.values() {
            edit.input.update(cx, |s, cx| s.set_soft_wrap(wrap, window, cx));
        }
        cx.set_menus(crate::app_menus(wrap));
        cx.notify();
    }

    /// Whether `path` is open in an editor.
    pub(super) fn editing(&self, path: &Path) -> bool {
        self.edits.contains_key(path)
    }

    /// Whether one of the editors has the keys in `window`.
    pub(super) fn editor_focused(&self, window: &Window, cx: &App) -> bool {
        self.edits.values().any(|e| e.input.read(cx).focus_handle(cx).is_focused(window))
    }

    /// Make the editor for `path` if it has none yet, in `window`, and carry
    /// out a jump to a line asked for before it was laid out.
    pub(super) fn ensure_editor(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if !self.edits.contains_key(path) {
            if self.media.contains_key(path) {
                return;
            }
            let Some(Ok(file)) = self.files.get(path) else { return };
            let text = file.text.clone();
            let language = syntax::language(&path.to_string_lossy()).unwrap_or("text");
            let tab = TabSize { tab_size: syntax::tab_width(), hard_tabs: hard_tabs(&text) };
            let wrap = self.settings.word_wrap;
            let mut hooks = None;
            let input = cx.new(|cx| {
                let mut state = EditorState::new(window, cx).language(language).line_number(true).folding(false).tab_size(tab).soft_wrap(wrap);
                state.set_value(text.clone(), window, cx);
                hooks = Some(Hooks::new(&mut state, cx));
                state
            });
            let hooks = hooks.expect("made with the editor");
            let watched = path.to_path_buf();
            let changes = cx.subscribe(&input, move |s, _, event: &InputEvent, cx| s.edit_event(&watched, event, cx));
            let reveal = self.cursor_line.get(&LineSource::File(path.to_path_buf())).copied();
            let edit = Edit { input, hooks, saved: text, dirty: false, conflict: false, save_soon: None, sync_soon: None, reveal, _changes: changes };
            self.edits.insert(path.to_path_buf(), edit);
        }
        let Some(edit) = self.edits.get_mut(path) else { return };
        if let Some(row) = edit.reveal {
            let shown = edit.input.update(cx, |s, cx| {
                s.set_cursor_position(Position { line: row as u32, character: 0 }, window, cx);
                s.scroll_to_row(row, true, cx)
            });
            if shown {
                edit.reveal = None;
            } else {
                // Not laid out yet: once it is.
                window.request_animation_frame();
            }
        }
    }

    /// Put the cursor on line `row` (0-based) of `path`'s editor and centre it.
    pub(super) fn reveal_line(&mut self, path: &Path, row: usize, cx: &mut Context<Self>) {
        self.cursor_line.insert(LineSource::File(path.to_path_buf()), row);
        if let Some(edit) = self.edits.get_mut(path) {
            edit.reveal = Some(row);
        }
        cx.notify();
    }

    /// The file open as `old` is now at `new`: its editor follows, unsaved
    /// edits and all.
    pub(super) fn retarget_edit(&mut self, old: &Path, new: &Path, cx: &mut Context<Self>) {
        let Some(mut edit) = self.edits.remove(old) else { return };
        let watched = new.to_path_buf();
        edit._changes = cx.subscribe(&edit.input, move |s, _, event: &InputEvent, cx| s.edit_event(&watched, event, cx));
        // What was pending knew the old path.
        edit.save_soon = None;
        edit.sync_soon = None;
        self.edits.insert(new.to_path_buf(), edit);
    }

    fn edit_event(&mut self, path: &Path, event: &InputEvent, cx: &mut Context<Self>) {
        let mode = self.settings.save_mode;
        let delay = self.save_delay();
        match event {
            InputEvent::Change => {
                let Some(edit) = self.edits.get_mut(path) else { return };
                let text = edit.input.read(cx).value().to_string();
                edit.dirty = text != edit.saved;
                if edit.dirty {
                    for tab in self.tabs.iter_mut().chain(self.views.values_mut().flat_map(|view| &mut view.tabs)) {
                        if tab.preview && matches!(&tab.kind, TabKind::File(file) if file == path) {
                            tab.preview = false;
                        }
                    }
                }
                if edit.dirty && mode == SaveMode::AfterDelay {
                    let path = path.to_path_buf();
                    edit.save_soon = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(delay).await;
                        let _ = this.update(cx, |s, cx| s.save_edit(&path, cx));
                    }));
                }
                let later = path.to_path_buf();
                edit.sync_soon = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SYNC_DELAY).await;
                    let _ = this.update(cx, |s, cx| s.sync_buffer(&later, cx));
                }));
                // Positions are read from here: it follows every keystroke.
                self.files.insert(path.to_path_buf(), Ok(Rc::new(FileView::from_text(text))));
                // The server's ranges and the link were for the old text.
                if let Some(mark) = self.symbol.as_mut().filter(|m| m.source == LineSource::File(path.to_path_buf())) {
                    mark.server = None;
                }
                self.servers.link = None;
                cx.notify();
            }
            InputEvent::Blur if mode == SaveMode::FocusChange => self.save_edit(path, cx),
            _ => {}
        }
    }

    /// Bring the language server and the change bars up to the editor's text.
    fn sync_buffer(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(Ok(file)) = self.files.get(path) else { return };
        let text = file.text.clone();
        for server in self.servers.all.values_mut() {
            if server.has(path) {
                server.update(path, text.clone());
            }
        }
        if let Some(info) = self.file_git.get(path) {
            let mut info = (**info).clone();
            info.marks = crate::git::line_marks(&info.head, &text);
            info.hunks = crate::git::line_hunks(&info.head, &text);
            if let Some(open) = self.hunks_open.get_mut(path) {
                open.retain(|start| info.hunks.iter().any(|h| h.new.start == *start && !h.old.is_empty()));
            }
            self.file_git.insert(path.to_path_buf(), Rc::new(info));
        }
        self.request_highlights(cx);
        cx.notify();
    }

    /// Write the editor's text to disk, if it differs, and show it everywhere
    /// the file is read: its Git marks, its language server.
    pub(super) fn save_edit(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(edit) = self.edits.get_mut(path) else { return };
        edit.save_soon = None;
        if !edit.dirty {
            return;
        }
        let text = edit.input.read(cx).value().to_string();
        if let Err(e) = std::fs::write(path, &text) {
            let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            self.show_toast(format!("Couldn't save {name}"), Some(e.to_string().into()), None, cx);
            return;
        }
        edit.saved = text.clone();
        edit.dirty = false;
        edit.conflict = false;
        self.reread(path, text, cx);
    }

    /// Save every file with unsaved edits; on the way out, or leaving the window.
    pub(super) fn save_all_edits(&mut self, cx: &mut Context<Self>) {
        let dirty: Vec<PathBuf> = self.edits.iter().filter(|(_, e)| e.dirty).map(|(p, _)| p.clone()).collect();
        for path in dirty {
            self.save_edit(&path, cx);
        }
    }

    /// The file's text is now `text`, on disk too: show it and tell its server.
    fn reread(&mut self, path: &Path, text: String, cx: &mut Context<Self>) {
        self.files.insert(path.to_path_buf(), Ok(Rc::new(FileView::from_text(text.clone()))));
        self.load_file_git(path.to_path_buf(), cx);
        for server in self.servers.all.values_mut() {
            if server.has(path) {
                server.update(path, text.clone());
            }
        }
        self.refresh_git(cx);
        cx.notify();
    }

    /// Throw the unsaved edits away: back to what's on disk.
    pub(super) fn revert_edit(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let disk = read_text(path).unwrap_or_default();
        let Some(edit) = self.edits.get_mut(path) else { return };
        edit.save_soon = None;
        edit.saved = disk.clone();
        edit.dirty = false;
        edit.conflict = false;
        edit.input.update(cx, |s, cx| keep_caret(s, disk.clone(), window, cx));
        self.reread(path, disk, cx);
    }

    /// The conflict's other answer: keep what was typed, to be saved over the disk's.
    pub(super) fn keep_edit(&mut self, path: &Path, cx: &mut Context<Self>) {
        if let Some(edit) = self.edits.get_mut(path) {
            edit.conflict = false;
            edit.saved = read_text(path).unwrap_or_default();
        }
        cx.notify();
    }

    /// The file on disk is now `disk`: an editor without unsaved edits takes
    /// it; one with them is marked, and asks.
    pub(super) fn edit_changed_on_disk(&mut self, path: &Path, disk: &str, cx: &mut Context<Self>) {
        let Some(edit) = self.edits.get_mut(path) else { return };
        if edit.saved == disk {
            return;
        }
        if edit.dirty {
            edit.conflict = true;
            cx.notify();
            return;
        }
        edit.saved = disk.to_string();
        let (input, disk) = (edit.input.clone(), disk.to_string());
        // Read from here, and by the server, at once; the editor follows.
        self.reread(path, disk.clone(), cx);
        // The editor needs a window to take new text; any of the app's will do.
        let Some(window) = self.main_window else { return };
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| input.update(cx, |s, cx| keep_caret(s, disk, window, cx)));
        });
    }

    /// Before a file stops showing: unsaved edits are saved unless saving is
    /// left to ⌘ S, when they're kept and the file is let go only if there are none.
    pub(super) fn let_go_of_edit(&mut self, path: &Path, cx: &mut Context<Self>) -> bool {
        if self.settings.save_mode != SaveMode::Manual {
            self.save_edit(path, cx);
        }
        match self.edits.get(path) {
            Some(edit) if edit.dirty => false,
            _ => {
                self.edits.remove(path);
                true
            }
        }
    }

    /// The lines selected in the editor, to add to the chat as picked lines are.
    pub(super) fn edit_selection(&self, path: &Path, cx: &App) -> Option<panes::LineSelection> {
        let input = self.edits.get(path)?.input.read(cx);
        let range = input.selected_range();
        if range.is_empty() {
            return None;
        }
        let text = input.text();
        let first = text.offset_to_point(range.start).row;
        let last = text.offset_to_point(range.end.saturating_sub(1).max(range.start)).row;
        Some(panes::LineSelection::new(LineSource::File(path.to_path_buf()), first, last))
    }

    /// The editor's cursor line in `path`, if it has an editor.
    pub(super) fn editor_row(&self, path: &Path, cx: &App) -> Option<usize> {
        Some(self.edits.get(path)?.input.read(cx).cursor_position().line as usize)
    }

    // ── The pane ────────────────────────────────────────────────────────────

    pub(super) fn file_view(&self, path: PathBuf, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        if let Some(media) = self.media.get(&path) {
            return self.media_view(&path, media, cx);
        }
        let relative = self.relative(&path);
        match self.files.get(&path) {
            Some(Ok(_)) => {}
            Some(Err(why)) => return empty(colors, Glyph::FileText, relative, why.clone()).into_any_element(),
            None => return empty(colors, Glyph::FileText, relative, "This file is no longer open.").into_any_element(),
        }
        let Some(edit) = self.edits.get(&path) else {
            // Made on the next frame, in the window that shows it.
            return div().size_full().into_any_element();
        };
        let flashing = self.flash.as_ref().is_some_and(|f| f.path == path && f.strength() > 0.);
        if flashing {
            window.request_animation_frame();
        }
        let decorations = self.decorations(&path, edit, cx);
        edit.hooks.apply(&edit.input, decorations, cx);
        let leave = path.clone();
        let preview = drawable(&path).map(|kind| (kind, self.previews.get(&path).copied().unwrap_or_default()));
        let editor = div()
                    .id("file-editor")
                    .debug_selector(|| "file-editor".into())
                    .flex_1()
                    .min_h_0()
                    .editor_font()
                    .on_hover(cx.listener(move |s, hovered: &bool, _, cx| {
                        if !*hovered {
                            let row = s.code_hover.take().map(|(_, row)| row);
                            s.leave_code(&LineSource::File(leave.clone()), row.unwrap_or(0), cx);
                            cx.notify();
                        }
                    }))
                    // The input sets its own size from the interface's; the editor's wins.
                    .relative()
                    .child(Editor::new(&edit.input).appearance(false).h_full().text_size(px(crate::theme::editor_size())).line_height(px(crate::theme::editor_line_height())))
                    .child(mouse_hook_layer(edit.input.clone(), edit.hooks.on_mouse.clone()));
        let body = match preview {
            None | Some((_, Preview::Source)) => editor.into_any_element(),
            Some((kind, Preview::Rendered)) => div().flex_1().min_h_0().child(self.rendered(&path, kind, cx)).into_any_element(),
            Some((kind, Preview::Split)) => row()
                .flex_1()
                .min_h_0()
                .map(|mut d| {
                    d.style().align_items = Some(AlignItems::Stretch);
                    d
                })
                .child(editor.flex_basis(gpui::relative(0.5)).min_w_0())
                .child(div().w(px(1.)).flex_shrink_0().bg(rgb(colors.border)))
                .child(div().flex_1().flex_basis(gpui::relative(0.5)).min_w_0().child(self.rendered(&path, kind, cx)))
                .into_any_element(),
        };
        col()
            .size_full()
            .child(pane_header(colors, Glyph::FileCode, &relative, self.file_header(&path, edit, cx)))
            .children(self.conflict_banner(&path, edit, cx))
            .child(body)
            .into_any_element()
    }

    /// The file as it draws, from the editor's text so it follows typing.
    fn rendered(&self, path: &Path, kind: Drawable, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(Ok(file)) = self.files.get(path) else { return div().into_any_element() };
        match kind {
            Drawable::Markdown => div()
                .id("file-rendered")
                .debug_selector(|| "file-rendered".into())
                .size_full()
                .overflow_y_scroll()
                .map(own_axis)
                .bg(rgb(colors.panel))
                .child(
                    div().max_w(px(820.)).mx_auto().px_6().py_5().child(chat_widgets::md::render_file(
                        format!("file-md-{}", path.display()).into(),
                        &file.text,
                        path.parent().unwrap_or(Path::new("/")),
                        colors,
                        mono(),
                        px(crate::theme::mono_size()),
                    )),
                )
                .into_any_element(),
            Drawable::Svg => {
                let shown = match svg_picture(path, &file.text) {
                    Some(picture) => div()
                        .relative()
                        .size_full()
                        // Never larger than the SVG's own size, which the picture is twice of.
                        .max_w(px(picture.width))
                        .max_h(px(picture.height))
                        .overflow_hidden()
                        .child(img(picture.image).absolute().top_0().left_0().size_full().object_fit(ObjectFit::Contain))
                        .into_any_element(),
                    None => div()
                        .text_color(rgb(colors.quiet))
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .child("This SVG couldn't be drawn.")
                        .into_any_element(),
                };
                div()
                    .id("file-rendered")
                    .debug_selector(|| "file-rendered".into())
                    .size_full()
                    .p_4()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(colors.panel))
                    .child(shown)
                    .into_any_element()
            }
        }
    }

    /// What the file's header shows right of its path.
    fn file_header(&self, path: &Path, edit: &Edit, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let edited = self.current_thread().is_some_and(|t| t.changes().iter().any(|c| c.path == path));
        let has_blame = self.file_git.get(path).is_some_and(|g| !g.blame.is_empty());
        let count = self.files.get(path).and_then(|f| f.as_ref().ok()).map_or(0, |f| f.lines.len());
        let manual = self.settings.save_mode == SaveMode::Manual;
        let revert = path.to_path_buf();
        row()
            .gap_2()
            .font_family(crate::theme::ui_font())
            .when(edited, |s| s.child(pill("Edited in this thread", colors.amber, colors.amber_tint)))
            .when(edit.dirty, |s| {
                s.child(
                    row()
                        .id("unsaved")
                        .debug_selector(|| "unsaved".into())
                        .gap(px(5.))
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .text_color(rgb(colors.muted))
                        .child(div().size(px(7.)).rounded_full().bg(rgb(colors.amber)))
                        .child(if manual { chat_core::text!("Unsaved · {}", keys("secondary-s")) } else { "Unsaved" }),
                )
                .child(
                    Button::new("revert-edit")
                        .label("Revert")
                        .ghost()
                        .xsmall()
                        .tooltip("Throw away the unsaved edits")
                        .on_click(cx.listener(move |s, _, w, cx| s.revert_edit(&revert, w, cx))),
                )
            })
            .when_some(self.lsp_badge(path), |s, badge| {
                let text = if badge.warn { pill(badge.text, colors.amber, colors.amber_tint) } else { label(colors, badge.text) };
                let tip = badge.tooltip;
                s.child(
                    div()
                        .id("lsp-badge")
                        .child(text)
                        .when_some(tip, |s, tip| s.tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(w, cx))),
                )
            })
            .child(label(colors, format!("{count} lines")))
            .when(drawable(path).is_some(), |s| {
                let current = self.previews.get(path).copied().unwrap_or_default();
                let mode = |id: &'static str, glyph: gpui_component::Icon, tip: &'static str, value: Preview, cx: &mut Context<Self>| {
                    let path = path.to_path_buf();
                    div().debug_selector(move || id.into()).child(
                        Button::new(id).icon(glyph).ghost().xsmall().selected(current == value).tooltip(tip).on_click(cx.listener(move |s, _, _, cx| {
                            s.previews.insert(path.clone(), value);
                            cx.notify();
                        })),
                    )
                };
                s.child(
                    row()
                        .gap(px(2.))
                        .child(mode("preview-source", Glyph::FileCode.into(), "Source", Preview::Source, cx))
                        .child(mode("preview-split", Glyph::Columns.into(), "Side by side", Preview::Split, cx))
                        .child(mode("preview-rendered", IconName::Eye.into(), "Rendered", Preview::Rendered, cx)),
                )
            })
            .child(self.open_with_button(path, cx))
            .when(has_blame, |s| {
                s.child(toggle(colors, "file-blame", Glyph::Branch, "Blame", self.show_blame).on_click(cx.listener(|s, _, _, cx| {
                    s.show_blame = !s.show_blame;
                    cx.notify();
                })))
            })
    }

    fn conflict_banner(&self, path: &Path, edit: &Edit, cx: &mut Context<Self>) -> Option<Div> {
        let colors = palette(cx);
        let (keep, reload) = (path.to_path_buf(), path.to_path_buf());
        edit.conflict.then(|| {
            row()
                .flex_shrink_0()
                .px_3()
                .py(px(6.))
                .gap(px(6.))
                .bg(rgb(colors.amber_tint))
                .border_b_1()
                .border_color(rgb(colors.row_border))
                .text_size(px(crate::theme::scaled_ui(12.)))
                .child(icon(IconName::TriangleAlert).size(px(13.)).text_color(rgb(colors.amber)))
                .child(div().flex_1().text_color(rgb(colors.text)).child("This file changed on disk while you were editing it."))
                .child(
                    Button::new("reload-edit")
                        .label("Reload")
                        .ghost()
                        .xsmall()
                        .tooltip("Take the file as it is on disk, dropping your edits")
                        .on_click(cx.listener(move |s, _, w, cx| s.revert_edit(&reload, w, cx))),
                )
                .child(
                    Button::new("keep-edit")
                        .label("Keep mine")
                        .ghost()
                        .xsmall()
                        .tooltip("Keep your edits; saving writes them over the disk's")
                        .on_click(cx.listener(move |s, _, _, cx| s.keep_edit(&keep, cx))),
                )
        })
    }

    /// Everything the editor draws for `path` beyond its text.
    fn decorations(&self, path: &Path, edit: &Edit, cx: &mut Context<Self>) -> Decorations {
        let colors = palette(cx);
        let this = cx.weak_entity();
        let source = LineSource::File(path.to_path_buf());
        let Some(Ok(file)) = self.files.get(path).cloned() else { return Decorations::default() };
        let count = file.lines.len();
        let git = self.file_git.get(path).cloned();
        let hunks_open = self.hunks_open.get(path).cloned().unwrap_or_default();

        // Picking lines, in the slot left of the numbers.
        let picked = self.selected_rows(&source);
        let hover = self.code_hover.as_ref().filter(|(p, _)| p == path).map(|(_, row)| *row);
        let left = {
            let (this, source) = (this.clone(), source.clone());
            Rc::new(move |at: GutterRow, _: &mut Window, _: &mut App| {
                let select = (&this, &source, picked.clone());
                let (moved, up, drag) = (this.clone(), this.clone(), source.clone());
                let n = at.row;
                Some(
                    div()
                        .group("code-line")
                        .size_full()
                        .flex()
                        .items_center()
                        .child(line_gutter(colors, &select, n, hover == Some(n)).h(px(LINE_SLOT)))
                        .on_mouse_move(move |e: &MouseMoveEvent, _, cx| {
                            if e.pressed_button == Some(MouseButton::Left) {
                                moved.update(cx, |s, cx| s.drag_line(&drag, n, cx)).ok();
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
                        .into_any_element(),
                )
            }) as GutterBuilder
        };

        // Git's change bars, between the numbers and the code.
        let right = git.clone().map(|git| {
            let (this, path) = (this.clone(), path.to_path_buf());
            let hunks_open = hunks_open.clone();
            Rc::new(move |at: GutterRow, _: &mut Window, _: &mut App| {
                let i = at.row;
                let mark = git.marks.get(i).copied().flatten();
                let toggle = mark.and_then(|_| git.hunks.iter().find(|h| !h.old.is_empty() && h.marks(i, count))).map(|h| BarToggle {
                    this: this.clone(),
                    path: path.clone(),
                    hunk: h.new.start,
                    open: hunks_open.contains(&h.new.start),
                });
                Some(row().size_full().justify_center().child(change_bar(colors, i, mark, toggle)).into_any_element())
            }) as GutterBuilder
        });

        // The lines an open change replaced, above the lines that replaced them.
        let mut blocks: BTreeMap<usize, usize> = BTreeMap::new();
        let mut old_at: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();
        if let Some(git) = &git {
            for h in git.hunks.iter().filter(|h| hunks_open.contains(&h.new.start) && !h.old.is_empty()) {
                // Lines removed from the end show above the last line.
                let anchor = h.new.start.min(count.saturating_sub(1));
                *blocks.entry(anchor).or_default() += h.old.len();
                old_at.entry(anchor).or_default().extend(h.old.clone().map(|at| (at, h.new.start)));
            }
        }
        let block = git.clone().filter(|_| !blocks.is_empty()).map(|git| {
            let (this, path) = (this.clone(), path.to_path_buf());
            let head: Rc<Vec<String>> = Rc::new(git.head.lines().map(syntax::expand_tabs).collect());
            let styles = syntax::cached(&path.to_string_lossy(), &git.head);
            let old_at = Rc::new(old_at);
            Rc::new(move |at: BlockRow, _: &mut Window, _: &mut App| {
                let rows = old_at.get(&at.row).cloned().unwrap_or_default();
                col()
                    .size_full()
                    .editor_font()
                    .children(rows.into_iter().map(|(at_line, hunk)| {
                        let text: SharedString = head.get(at_line).cloned().unwrap_or_default().into();
                        let marks = styles
                            .as_ref()
                            .and_then(|h| h.line(colors.dark, at_line))
                            .filter(|marks| marks.iter().all(|(r, _)| r.end <= text.len() && text.is_char_boundary(r.end)))
                            .unwrap_or_default();
                        let toggle = BarToggle { this: this.clone(), path: path.clone(), hunk, open: true };
                        row()
                            .w_full()
                            .h(at.line_height)
                            .bg(rgb(colors.red_tint))
                            .child(div().w(at.text_left - px(BAR)).flex_shrink_0())
                            .child(bar_cell(10_000 + at_line, div().w(px(3.)).h_full().bg(rgb(colors.red)), Some(toggle)))
                            .child(div().whitespace_nowrap().text_color(rgb(colors.code)).child(StyledText::new(text).with_highlights(marks)))
                    }))
                    .into_any_element()
            }) as RowBuilder
        });

        // Who last changed the cursor's line, after it: not while there are
        // unsaved edits, when blame's lines no longer match.
        let cursor = edit.input.read(cx).cursor_position().line as usize;
        let line_end = git.clone().filter(|g| self.show_blame && !g.blame.is_empty() && !edit.dirty).map(|git| {
            let now = chrono::Utc::now().timestamp();
            let hover = super::history::BlameHover { this: cx.weak_entity(), path: path.to_path_buf() };
            let build = Rc::new(move |at: BlockRow, _: &mut Window, _: &mut App| {
                blame_note(colors, &git, at.row, now, hover.clone()).unwrap_or_else(|| div().into_any_element())
            }) as RowBuilder;
            (cursor, build)
        });

        // Picked lines, and lines a link jumped to.
        let mut backgrounds = Vec::new();
        if let Some(rows) = self.selected_rows(&source) {
            backgrounds.push((*rows.start()..*rows.end() + 1, Hsla::from(rgb(colors.selected))));
        }
        if let Some(flash) = self.flash.as_ref().filter(|f| f.path == path) {
            let k = flash.strength();
            if k > 0. {
                backgrounds.push((*flash.rows.start()..*flash.rows.end() + 1, Hsla::from(rgb(colors.amber)).opacity(0.22 * k)));
            }
        }

        Decorations {
            left_width: px(panes::GUTTER),
            left: Some(left),
            right_width: px(BAR),
            right,
            blocks: Rc::new(blocks),
            block,
            line_end,
            line_backgrounds: Rc::new(backgrounds),
            highlights: Rc::new(self.symbol_highlights(&source, &file, colors)),
            on_mouse: Some(self.mouse_hook(path, cx)),
        }
    }

    /// The picked symbol's uses and the ⌘-hover link, as styles over the
    /// editor's bytes.
    fn symbol_highlights(&self, source: &LineSource, file: &FileView, colors: Palette) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
        let symbol = self.symbol.as_ref().filter(|m| &m.source == source);
        let link = self.servers.link.as_ref().filter(|l| &l.source == source);
        if symbol.is_none() && link.is_none() {
            return Vec::new();
        }
        let tints = tints(colors);
        let mut out = Vec::new();
        for (row, ((start, raw), shown)) in raw_lines(&file.text).zip(file.lines.iter()).enumerate() {
            let mut marks = symbol.map(|s| s.row(source, row)).unwrap_or_default();
            marks.link = link.filter(|l| l.row == row).map(|l| l.range.clone());
            if matches!(marks, RowMarks { word: None, server: None, link: None }) {
                continue;
            }
            for (range, style) in symbols::overlay(Vec::new(), shown, marks, tints) {
                out.push((start + raw_at(raw, range.start)..start + raw_at(raw, range.end), style));
            }
        }
        out
    }

    /// What the pointer does over the text: picking a word, ⌘-click to its
    /// definition, ⌘⇧-click to its references, hovering for what the server
    /// knows, and a right-click menu. It runs while the editor is being
    /// updated, so the work itself waits for that to finish.
    fn mouse_hook(&self, path: &Path, cx: &Context<Self>) -> TextMouseHook {
        let (this, path) = (cx.weak_entity(), path.to_path_buf());
        Rc::new(move |mouse: &TextMouse, window: &mut Window, cx: &mut App| {
            let Some(ws) = this.upgrade() else { return false };
            let source = LineSource::File(path.clone());
            let Some((row, line, at)) = ws.read(cx).files.get(&path).and_then(|f| f.as_ref().ok()).and_then(|f| locate(&f.text, mouse.offset)) else {
                return false;
            };
            let (m, point, clicks) = (mouse.modifiers, mouse.position, mouse.click_count);
            let (taken, kind) = match mouse.kind {
                TextMouseKind::Down(MouseButton::Left) if m.secondary(cx) && !(m.alt || (if cfg!(target_os = "macos") { m.control } else { m.platform })) => (true, mouse.kind),
                TextMouseKind::Down(MouseButton::Right) => (true, mouse.kind),
                TextMouseKind::Down(MouseButton::Left) => (false, mouse.kind),
                TextMouseKind::Move => (false, mouse.kind),
                _ => return false,
            };
            let path = path.clone();
            window.defer(cx, move |window, cx| {
                ws.update(cx, |s, cx| match kind {
                    TextMouseKind::Down(MouseButton::Left) if m.secondary(cx) && m.shift => s.find_references_at(source, row, &line, Some(at), point, window, cx),
                    TextMouseKind::Down(MouseButton::Left) if m.secondary(cx) => s.go_to_definition_at(source, row, &line, Some(at), point, window, cx),
                    TextMouseKind::Down(MouseButton::Left) => {
                        s.line_selection = None;
                        s.place_cursor(&source, row, cx);
                        // A double click selects a word; it doesn't pick a new one.
                        if clicks < 2 {
                            s.pick_symbol(source, row, &line, Some(at), point, window, cx);
                        }
                    }
                    TextMouseKind::Down(_) => {
                        // The lines picked, when the press is on them; else this one.
                        let rows = s.selected_rows(&source).filter(|rows| rows.contains(&row)).unwrap_or(row..=row);
                        s.code_menu(path, (rows.start() + 1, rows.end() + 1), point, window, cx);
                    }
                    TextMouseKind::Move => {
                        if s.code_hover.as_ref() != Some(&(path.clone(), row)) {
                            s.code_hover = Some((path.clone(), row));
                            cx.notify();
                        }
                        s.hover_code(&source, row, &line, Some(at), m.secondary(cx), point, cx);
                    }
                });
            });
            taken
        })
    }
}

/// The height of a gutter row's `+`, as the viewer drew rows.
const LINE_SLOT: f32 = 20.;

impl Workspace {
    /// Whether closing what shows `path` must ask first: unsaved edits left to ⌘ S.
    pub(super) fn needs_asking(&self, path: &Path) -> bool {
        self.settings.save_mode == SaveMode::Manual && self.edits.get(path).is_some_and(|e| e.dirty)
    }

    /// Ask in `window` what to do with `path`'s unsaved edits, then, unless
    /// the answer is Cancel, save or drop them and run `then`.
    pub(super) fn ask_unsaved(
        &mut self,
        path: PathBuf,
        window: AnyWindowHandle,
        then: impl FnOnce(&mut Workspace, &mut Context<Workspace>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            let Ok(answer) = window.update(cx, |_, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    &format!("Save your changes to {name}?"),
                    Some("Your edits will be lost if you don't save them."),
                    &["Save", "Don't Save", "Cancel"],
                    cx,
                )
            }) else {
                return;
            };
            cx.spawn(async move |cx| {
                let Ok(answer) = answer.await else { return };
                let _ = this.update(cx, |s, cx| {
                    match answer {
                        0 => s.save_edit(&path, cx),
                        1 => {
                            s.edits.remove(&path);
                        }
                        _ => return,
                    }
                    // A save that failed keeps the edits, and what shows them.
                    if !s.needs_asking(&path) {
                        then(s, cx);
                    }
                });
            })
            .detach();
        });
    }
}

/// Put `text` in the editor, keeping the caret's line where it can.
fn keep_caret(state: &mut EditorState, text: String, window: &mut Window, cx: &mut Context<EditorState>) {
    let at = state.cursor_position();
    state.set_value(text, window, cx);
    state.set_cursor_position(at, window, cx);
}

#[cfg(test)]
mod tests {
    use super::{locate, raw_at, shown_at};

    #[test]
    fn converts_between_written_and_shown_bytes() {
        crate::workspace::syntax::set_indentation(4, true);
        let raw = "\tlet x = 1;";
        assert_eq!(shown_at(raw, 1), 4, "past the tab");
        assert_eq!(raw_at(raw, 4), 1);
        assert_eq!(raw_at(raw, 8), 5, "`x`");
        assert_eq!(shown_at(raw, 5), 8);
        let text = "fn a() {}\n\tb();\r\nc";
        assert_eq!(locate(text, 0), Some((0, "fn a() {}".into(), 0)));
        assert_eq!(locate(text, 11), Some((1, "    b();".into(), 4)), "`b` on the second row");
        assert_eq!(locate(text, 17), Some((2, "c".into(), 0)));
    }
}
