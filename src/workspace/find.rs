//! Finding things: text in the thread showing (⌘ F, which in a file's tab is
//! the editor's own find), marked where it's drawn and stepped through with ↵
//! and ⇧ ↵; and files by name (⌘ ⇧ O), listed on
//! the Files page from the same index `@` mentions use.
use super::ui::*;
use super::*;
use gpui_component::{Icon, IconName, Sizable, input::Input, scroll::ScrollableElement};

/// Files listed for a query; past these, typing more narrows it.
const SHOWN_FILES: usize = 100;

impl Workspace {
    // ── In the thread ───────────────────────────────────────────────────────

    /// Note what has focus, before a panel takes it. Not the panels' own
    /// fields: moving between ⌘K and a find bar keeps what was focused first.
    pub(super) fn remember_focus(&mut self, window: &Window, cx: &App) {
        let panels = [self.launcher.input.focus_handle(cx), self.thread_find.focus_handle(cx), self.file_find.focus_handle(cx)];
        if let Some(now) = window.focused(cx).filter(|f| !panels.contains(f)) {
            self.return_focus = Some(now);
        }
    }

    /// Focus what had it before a panel opened; failing that, the composer
    /// when the chat is showing, so typing carries on without a click.
    pub(super) fn give_back_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.return_focus.take() {
            Some(handle) => handle.focus(window, cx),
            None if self.tabs.get(self.active).is_some_and(|t| t.kind == TabKind::Chat) => {
                self.composer.update(cx, |c, cx| c.focus(window, cx));
            }
            None => self.focus.focus(window, cx),
        }
    }

    /// ⌘ F: in the file showing when the tab is a file's, else in the thread.
    pub(super) fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(TabKind::File(path)) = self.tabs.get(self.active).map(|t| &t.kind)
            && let Some(edit) = self.edits.get(path)
        {
            // The editor's own find, which it opens when it has the keys.
            edit.input.update(cx, |s, cx| {
                s.focus(window, cx);
                s.open_search(false, cx);
            });
            return;
        }
        self.open_thread_find(window, cx);
    }

    pub(super) fn open_thread_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The transcript is the chat tab's: bring it forward.
        let was = self.active;
        if let Some(chat) = self.tabs.iter().position(|t| t.kind == TabKind::Chat) {
            self.active = chat;
        }
        self.thread_find_open = true;
        self.remember_focus(window, cx);
        // What had focus was in the tab just left, out of sight: closing
        // goes to the composer instead.
        if self.active != was {
            self.return_focus = None;
        }
        self.thread_find.update(cx, |s, cx| s.focus(window, cx));
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        self.sync_thread_find(true, cx);
    }

    pub(super) fn close_thread_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.thread_find_open = false;
        self.selection.borrow_mut().find = None;
        self.give_back_focus(window, cx);
        cx.notify();
    }

    /// Mark what the find bar holds, and when `pick`, make the first match
    /// from the top of the view current.
    pub(super) fn sync_thread_find(&mut self, pick: bool, cx: &mut Context<Self>) {
        let needle = self.thread_find.read(cx).value().to_lowercase();
        let colors = palette(cx);
        {
            let mut selection = self.selection.borrow_mut();
            if !self.thread_find_open || needle.trim().is_empty() {
                selection.find = None;
                self.find_target.set(None);
                cx.notify();
                return;
            }
            let current = selection.find.as_ref().filter(|f| f.needle == needle).and_then(|f| f.current);
            selection.find = Some(select::Find {
                needle,
                current,
                tint: Hsla::from(rgb(colors.amber)).opacity(0.28),
                current_tint: Hsla::from(rgb(colors.amber)).opacity(0.6),
            });
        }
        if pick {
            let hits = self.thread_hits();
            let first = {
                let selection = self.selection.borrow();
                let top = self.transcript.bounds().top();
                let top_row = self.transcript.0.logical_scroll_top().item_ix;
                // Drawn where it can be seen, below the top of the view; not
                // drawn, in a row below the top one.
                hits.iter()
                    .find(|hit| match hit {
                        Hit::Drawn(at) if selection.laid_out(at.0.0) => selection.position(*at).is_some_and(|(p, _)| p.y >= top),
                        _ => self.row_of_block(hit.block()).is_some_and(|row| row > top_row),
                    })
                    .or(hits.first())
                    .copied()
            };
            self.aim_at(first);
        }
        cx.notify();
    }

    /// Step to the next match (or the previous one), wrapping at the ends.
    pub(super) fn thread_find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.thread_find_open {
            return;
        }
        let hits = self.thread_hits();
        if hits.is_empty() {
            return;
        }
        let at = self.current_hit().and_then(|c| hits.iter().position(|h| *h == c));
        let n = hits.len();
        let next = match (at, forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        self.aim_at(Some(hits[next]));
        cx.notify();
    }

    /// Every match of the find bar's needle in the thread, in reading order.
    /// A block drawn since the thread opened is searched as drawn; one not
    /// yet, in its own text. Runs folded away aren't searched.
    fn thread_hits(&self) -> Vec<Hit> {
        let selection = self.selection.borrow();
        let (Some(find), Some(thread)) = (&selection.find, self.current_thread()) else { return Vec::new() };
        let mut hits = Vec::new();
        for row in &self.shown.borrow().rows {
            let super::transcript::Row::Block(block) = *row else { continue };
            if selection.has_text(block) {
                hits.extend(selection.matches_in(block, &find.needle).into_iter().map(|(key, r)| Hit::Drawn((key, r.start))));
            } else if let Some(text) = searchable(thread.blocks.get(block)) {
                let n = chat_widgets::search::find(text, &find.needle).len();
                hits.extend((0..n).map(|nth| Hit::Undrawn(block, nth)));
            }
        }
        hits
    }

    /// The match the bar counts from: the one on its way into view, else the lit one.
    fn current_hit(&self) -> Option<Hit> {
        self.find_target.get().map(|(hit, _)| hit).or_else(|| self.selection.borrow().find.as_ref()?.current.map(Hit::Drawn))
    }

    /// Make `hit` the match to light. It's lit once drawn (see `resolve_find`);
    /// one out of view lets go of the end, as it scrolls there.
    fn aim_at(&mut self, hit: Option<Hit>) {
        let Some(hit) = hit else {
            self.find_target.set(None);
            return;
        };
        let in_view = match hit {
            Hit::Drawn(at) => {
                let selection = self.selection.borrow();
                let view = self.transcript.bounds();
                selection.position(at).is_some_and(|(p, line)| p.y >= view.top() + FIND_MARGIN && p.y + line <= view.bottom() - FIND_MARGIN)
            }
            Hit::Undrawn(..) => false,
        };
        if !in_view {
            self.follow = false;
        }
        self.find_target.set(Some((hit, FIND_FRAMES)));
    }

    /// The transcript row block `block` shows in, unless it's folded away.
    pub(super) fn row_of_block(&self, block: usize) -> Option<usize> {
        let shown = self.shown.borrow();
        let at = shown.rows.partition_point(|r| r.block() < block);
        shown.rows[at..].iter().position(|r| *r == super::transcript::Row::Block(block)).map(|n| at + n)
    }

    /// Light the match `aim_at` picked once its block is drawn, scrolling it
    /// to a third of the way down when it's near an edge or out of view. Not
    /// drawn yet, its row is scrolled to first. Run before the segments are
    /// forgotten for the next frame.
    pub(super) fn resolve_find(&self, window: &Window) {
        let Some((hit, frames)) = self.find_target.get() else { return };
        let mut selection = self.selection.borrow_mut();
        let Some(needle) = selection.find.as_ref().map(|f| f.needle.clone()) else {
            self.find_target.set(None);
            return;
        };
        let block = hit.block();
        let at = match hit {
            _ if !selection.laid_out(block) => None,
            Hit::Drawn(at) => Some(at),
            Hit::Undrawn(_, nth) => {
                let drawn = selection.laid_out_matches_in(block, &needle);
                drawn.get(nth).or(drawn.last()).map(|(key, r)| (*key, r.start))
            }
        };
        let place = at.and_then(|at| selection.position(at).map(|p| (at, p)));
        let Some((at, (p, line))) = place else {
            // Bring its row in, and look again once it's drawn.
            if frames == 0 {
                self.find_target.set(None);
                return;
            }
            if let Some(row) = self.row_of_block(block) {
                self.transcript.0.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.) });
            }
            self.find_target.set(Some((hit, frames - 1)));
            window.request_animation_frame();
            return;
        };
        if let Some(find) = selection.find.as_mut() {
            find.current = Some(at);
        }
        self.find_target.set(None);
        let view = self.transcript.bounds();
        if p.y < view.top() + FIND_MARGIN || p.y + line > view.bottom() - FIND_MARGIN {
            scroll_to_third(&self.transcript, p.y);
            window.request_animation_frame();
        }
    }

    // ── From a search result ────────────────────────────────────────────────

    /// Open thread `index` at the paragraph a search result came from: the
    /// `nth` paragraph holding the query in block `block`. It's found once the
    /// transcript has drawn, then scrolled to and lit for a moment.
    pub(super) fn reveal_hit(&mut self, index: usize, block: usize, nth: usize, cx: &mut Context<Self>) {
        self.select_thread(index, cx);
        self.follow = false;
        let needle = self.thread_search.read(cx).value().trim().to_lowercase();
        let mut selection = self.selection.borrow_mut();
        // What's recorded is the last thread's; wait for this one to draw.
        selection.forget_layout();
        selection.flash = None;
        selection.reveal = Some(select::Reveal { block, nth, needle, frames: 4 });
        cx.notify();
    }

    /// Bring a pending search result into view and light it, once drawn.
    /// Run before the segments are forgotten for the next frame.
    pub(super) fn resolve_reveal(&self, window: &Window, colors: Palette) {
        let mut selection = self.selection.borrow_mut();
        let Some(reveal) = selection.reveal.take() else { return };
        let Some(key) = selection.revealed(&reveal) else {
            // A list draws only what's in view: bring the block's row in.
            if let Some(row) = self.row_of_block(reveal.block) {
                self.transcript.0.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.) });
            }
            if reveal.frames > 0 {
                selection.reveal = Some(select::Reveal { frames: reveal.frames - 1, ..reveal });
                window.request_animation_frame();
            }
            return;
        };
        if let Some(bounds) = selection.bounds(key) {
            scroll_to_third(&self.transcript, bounds.top());
        }
        selection.flash = Some(select::Flash {
            key,
            needle: reveal.needle,
            tint: Hsla::from(rgb(colors.amber)).opacity(0.6),
            began: std::time::Instant::now(),
        });
        window.request_animation_frame();
    }

    /// Where the current match is among them all, as the bar shows it.
    pub(super) fn thread_find_count(&self) -> Option<(Option<usize>, usize)> {
        self.selection.borrow().find.as_ref()?;
        let hits = self.thread_hits();
        let at = self.current_hit().and_then(|c| hits.iter().position(|h| *h == c));
        Some((at, hits.len()))
    }

    /// The bar floating over the transcript's top corner.
    pub(super) fn thread_find_bar(&self, colors: Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let count = match self.thread_find_count() {
            None => String::new(),
            Some((_, 0)) => "No matches".into(),
            Some((Some(i), n)) => format!("{} of {n}", i + 1),
            Some((None, n)) => format!("{n} found"),
        };
        row()
            .id("thread-find")
            .key_context("ThreadFind")
            .absolute()
            .top_2()
            .right(px(18.))
            .w(px(340.))
            .h(px(34.))
            .pl(px(6.))
            .pr_1()
            .gap(px(2.))
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(8.))
            .shadow_md()
            .occlude()
            .child(
                Input::new(&self.thread_find)
                    .flex_1()
                    .small()
                    .appearance(false)
                    .prefix(icon(IconName::Search).text_color(rgb(colors.muted))),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px_1()
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.quiet))
                    .child(count),
            )
            .child(
                icon_button("find-previous", IconName::ChevronUp, chat_core::text!("Previous match · {}", keys("shift-enter")))
                    .on_click(cx.listener(|s, _, _, cx| s.thread_find_step(false, cx))),
            )
            .child(
                icon_button("find-next", IconName::ChevronDown, chat_core::text!("Next match · {}", keys("enter")))
                    .on_click(cx.listener(|s, _, _, cx| s.thread_find_step(true, cx))),
            )
            .child(
                icon_button("find-close", IconName::Close, "Close · esc")
                    .on_click(cx.listener(|s, _, window, cx| s.close_thread_find(window, cx))),
            )
    }

}

/// Scroll the transcript so what's drawn at `y` sits a third of the way down,
/// where the eye looks first.
fn scroll_to_third(transcript: &super::chat::Transcript, y: Pixels) {
    let view = transcript.bounds();
    transcript.scroll_by(y - (view.top() + view.size.height / 3.));
}

/// How near the view's edges the current match may sit before it's scrolled
/// to a third of the way down.
const FIND_MARGIN: Pixels = px(48.);
/// Frames to wait for a match's block to be drawn once its row is scrolled to.
const FIND_FRAMES: u8 = 6;

/// One match of the find bar's needle: where it is in drawn text, or which of
/// a block's matches it is when the block hasn't been drawn yet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Hit {
    Drawn(select::Point2),
    Undrawn(usize, usize),
}

impl Hit {
    fn block(self) -> usize {
        match self {
            Hit::Drawn(at) => at.0.0,
            Hit::Undrawn(block, _) => block,
        }
    }
}

/// The text find looks through in a block not drawn yet: what it shows as
/// selectable text, as written.
fn searchable(block: Option<&crate::model::Block>) -> Option<&str> {
    use crate::model::Block;
    match block? {
        Block::User(message) => Some(&message.text),
        Block::Text(text) => Some(text),
        Block::SignIn { command, .. } => command.as_deref(),
        _ => None,
    }
}

impl Workspace {
    // ── Files by name ───────────────────────────────────────────────────────

    pub(super) fn open_file_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.side_open = true;
        self.side = Side::Files;
        self.file_find_open = true;
        self.file_find_selected = 0;
        self.remember_focus(window, cx);
        self.file_find.update(cx, |s, cx| s.focus(window, cx));
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        self.ensure_mention_index(cx);
        cx.notify();
    }

    pub(super) fn close_file_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.file_find_open = false;
        self.give_back_focus(window, cx);
        cx.notify();
    }

    pub(super) fn file_query_changed(&mut self, cx: &mut Context<Self>) {
        self.file_find_selected = 0;
        self.file_find_scroll.scroll_to_item(0);
        self.ensure_mention_index(cx);
        cx.notify();
    }

    /// The files matching what the box holds, best first.
    pub(super) fn found_files(&self, cx: &App) -> Vec<&super::mentions::Candidate> {
        self.file_matches(&self.file_find.read(cx).value(), SHOWN_FILES)
    }

    /// Move the pick up or down the list, stopping at its ends.
    pub(super) fn file_find_step(&mut self, step: isize, cx: &mut Context<Self>) {
        let n = self.found_files(cx).len();
        if n == 0 {
            return;
        }
        self.file_find_selected = (self.file_find_selected as isize + step).clamp(0, n as isize - 1) as usize;
        self.file_find_scroll.scroll_to_item(self.file_find_selected);
        cx.notify();
    }

    /// Open the picked file.
    pub(super) fn open_found(&mut self, cx: &mut Context<Self>) {
        let found = self.found_files(cx);
        let Some(path) = found.get(self.file_find_selected.min(found.len().saturating_sub(1))).map(|c| c.path.clone()) else {
            return;
        };
        self.open(TabKind::File(path), cx);
    }

    /// The search box pinned atop the Files page.
    pub(super) fn file_find_box(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        row()
            .key_context("FileFind")
            .flex_shrink_0()
            .h(px(36.))
            .pl(px(8.))
            .pr_1()
            .gap(px(2.))
            .border_b_1()
            .border_color(rgb(colors.border))
            .child(
                Input::new(&self.file_find)
                    .flex_1()
                    .small()
                    .appearance(false)
                    .prefix(icon(IconName::Search).text_color(rgb(colors.muted))),
            )
            .when(self.mention_indexing, |s| s.child(spinner(colors)))
            .child(
                icon_button("file-find-close", IconName::Close, "Close · esc")
                    .on_click(cx.listener(|s, _, window, cx| s.close_file_find(window, cx))),
            )
    }

    /// The files matching the box, the picked one lit; a click opens one.
    pub(super) fn file_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let found = self.found_files(cx);
        if found.is_empty() {
            let why = if self.mention_indexing { "Looking through the files…" } else { "No file matches." };
            return label(colors, why).p_3().into_any_element();
        }
        let selected = self.file_find_selected.min(found.len() - 1);
        let mut list = col().py_1();
        for (i, file) in found.into_iter().enumerate() {
            let (glyph, tint) = super::file_kind::file_kind(&file.path);
            let detail = (!file.detail.is_empty()).then(|| (SharedString::from(file.detail.clone()), Hsla::from(rgb(colors.quiet))));
            list = list.child(
                row()
                    .id(("found-file", i))
                    .h(px(26.))
                    .mx_1()
                    .px_2()
                    .gap(px(6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(i == selected, |s| s.bg(rgb(colors.selected)))
                    .when(i != selected, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                    .child(icon(Icon::empty().path(glyph)).text_color(rgb(tint.color(colors))))
                    .child(line_with_detail(file.label.clone(), detail, 18.).flex_1().min_w_0())
                    .on_click(cx.listener({
                        let path = file.path.clone();
                        move |s, _, _, cx| {
                            s.file_find_selected = i;
                            s.open(TabKind::File(path.clone()), cx)
                        }
                    })),
            );
        }
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(div().id("found-files").size_full().overflow_y_scroll().map(own_axis).track_scroll(&self.file_find_scroll).child(list))
            .vertical_scrollbar(&self.file_find_scroll)
            .into_any_element()
    }
}
