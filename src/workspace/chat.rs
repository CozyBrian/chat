//! The pinned chat tab: the thread's transcript above the composer.
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui_component::{IconName, scroll::ScrollableElement};

/// The transcript and composer share one readable column.
pub(super) const COLUMN: f32 = 760.;
/// The chat column, which takes files dropped on it, and its composer, which shows it will.
pub(super) const CHAT_DROP: &str = "chat-drop";

/// The thread's transcript, as a list that lays out only the rows in view (and
/// a little around them), so a long thread costs no more per frame than a
/// short one. Its rows are `Shown::rows`, then one last item for what follows
/// the blocks: queued messages, the spinner, a problem, the changes card.
#[derive(Clone)]
pub(super) struct Transcript(pub ListState);

impl Transcript {
    pub(super) fn new() -> Self {
        Self(ListState::new(0, ListAlignment::Top, px(400.)))
    }
    /// Where the transcript was last drawn.
    pub(super) fn bounds(&self) -> Bounds<Pixels> {
        self.0.viewport_bounds()
    }
    /// How far it's scrolled, as a scroll handle has it: zero at the top,
    /// negative further down.
    pub(super) fn offset(&self) -> Point<Pixels> {
        self.0.scroll_px_offset_for_scrollbar()
    }
    /// How far it scrolls, as measured so far.
    pub(super) fn max_offset(&self) -> Size<Pixels> {
        let max = self.0.max_offset_for_scrollbar();
        size(max.x, max.y)
    }
    /// Show the end: the list lays out from it upwards on the next frame.
    pub(super) fn scroll_to_bottom(&self) {
        self.0.scroll_to(ListOffset { item_ix: self.0.item_count(), offset_in_item: px(0.) });
    }
    /// Scroll to `offset`, as a scroll handle takes it.
    #[cfg(test)]
    pub(super) fn set_offset(&self, offset: Point<Pixels>) {
        if offset.y >= px(0.) {
            self.0.scroll_to(ListOffset::default());
        } else {
            self.0.set_offset_from_scrollbar(offset);
        }
    }
    /// Move the view down by `distance` (up when negative).
    pub(super) fn scroll_by(&self, distance: Pixels) {
        self.0.scroll_by(distance);
    }
}

/// What the transcript list was last told it holds: whose rows, which, and
/// at what text sizes, so a change re-measures only what it needs to.
#[derive(Default)]
pub(super) struct Shown {
    thread: Option<usize>,
    pub(super) rows: Vec<super::transcript::Row>,
    sizes: (u32, u32),
    /// Where each thread's transcript was left, for those scrolled back from
    /// their end, so going back to one finds the same place. For as long as
    /// the app runs.
    places: HashMap<usize, ListOffset>,
    /// A thread's place to go back to once its rows are next laid out.
    restore: Option<(usize, ListOffset)>,
}

impl Workspace {
    /// What a finished turn left behind, with the way into reviewing it.
    fn changes_card(&self, colors: Palette, files: usize, adds: usize, dels: usize, cx: &mut Context<Self>) -> Div {
        card(colors).mt_2().child(
            row()
                .h(px(40.))
                .pl_3()
                .pr_2()
                .gap_2()
                .child(icon(Glyph::FileDiff).text_color(rgb(colors.amber)))
                .child(div().font_weight(FontWeight::MEDIUM).child(format!("{files} file{} changed", if files == 1 { "" } else { "s" })))
                .child(stat(colors, adds as u32, dels as u32))
                .child(div().flex_1())
                .child(
                    row()
                        .id("review-changes")
                        .h(px(26.))
                        .px(px(10.))
                        .rounded(px(5.))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .child("Review changes")
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.open_side(Side::Changes, cx);
                        })),
                ),
        )
    }

    pub(super) fn chat_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(thread) = self.current_thread() else {
            return empty(colors, Glyph::Message, "No thread selected", chat_core::text!("Pick a thread on the left, or start a new one with {}.", keys("secondary-n"))).into_any_element();
        };
        // Where the selection was last painted, for its "Add to chat" button,
        // before text records where it lands this time.
        // A comment being written shows by its quote, in place of the button.
        let comment = self.comment.as_ref().filter(|c| c.in_transcript());
        let selection_ends = {
            let selection = self.selection.borrow();
            match comment.and_then(|c| c.span()) {
                Some(span) => Some(selection.ends_of(span)),
                None => (!selection.is_empty() && !selection.dragging).then(|| selection.ends()),
            }
        };
        self.sync_transcript_rows(thread);
        // Pinned to the end, the view stays there as output streams in.
        if self.follow && self.holding_transcript.is_none() {
            self.transcript.scroll_to_bottom();
        }
        // Found among the segments drawn last frame, before they're forgotten:
        // the match being stepped to, then the bar counting them all.
        self.resolve_find(window);
        let find_bar = self.thread_find_open.then(|| self.thread_find_bar(colors, cx));
        // A picked search result is found among them too.
        self.resolve_reveal(window, colors);
        self.selection.borrow_mut().forget_layout();
        self.mark_quotes(thread.id, colors, cx);
        let transcript = if thread.blocks.is_empty() && thread.problem.is_none() {
            div()
                .relative()
                .flex_1()
                .size_full()
                .when(!self.prefs_open && !self.launcher.open && self.popup.is_none(), |s| {
                    s.child(super::ink_field::InkField::new(colors, thread.id))
                })
                .child(
                    col().size_full().items_center().justify_center().p_6()
                        .child(super::retro_mac::RetroMac::new(colors, self.composer.read(cx).value().replace(super::composer::doc::OBJ, ""))),
                )
                .into_any_element()
        } else {
            // Only the rows in view are laid out, however long the thread.
            let rows = gpui::list(self.transcript.0.clone(), cx.processor(|s: &mut Self, ix: usize, window, cx| s.transcript_item(ix, window, cx)))
                .size_full();
            let transcript = div()
                .id("transcript")
                .size_full()
                // Any scroll up lets go of the end; reaching it again takes hold.
                .on_scroll(cx.listener(|s, e: &ScrollEvent, _, _| {
                    let dy = e.delta.pixel_delta(px(16.)).y;
                    if dy > px(0.) {
                        s.follow = false;
                    } else if dy < px(0.) {
                        let end = -s.transcript.max_offset().height;
                        s.follow = s.transcript.offset().y + dy <= end + px(2.);
                    }
                }))
                // Dragging over text selects it; ⌘ C copies it.
                .on_mouse_down(MouseButton::Left, cx.listener(|s, e: &MouseDownEvent, window, cx| {
                    s.line_selection = None;
                    // Code selected in a pane gives way, or ⌘ C would copy it instead.
                    s.code_text.borrow_mut().clear();
                    if s.selection.borrow_mut().press(e.position, e.click_count, e.modifiers.shift) {
                        // Away from the composer, so ⌘ C reaches the transcript.
                        s.focus.focus(window, cx);
                    }
                    cx.notify();
                }))
                .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                    if e.pressed_button == Some(MouseButton::Left) && s.selection.borrow_mut().drag(e.position) {
                        cx.notify();
                    }
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(|s, _, _, cx| {
                    s.selection.borrow_mut().dragging = false;
                    cx.notify();
                }))
                .on_mouse_up_out(MouseButton::Left, cx.listener(|s, _, _, cx| {
                    s.selection.borrow_mut().dragging = false;
                    cx.notify();
                }))
                .child(rows);
            // The scrollbar moves the view without wheel events: a drag that ends
            // off the end lets go of it, and one that ends at the end takes hold.
            // A click that doesn't move the view leaves `follow` as it was.
            let release = |s: &mut Self, cx: &mut Context<Self>| {
                let Some(pressed) = s.holding_transcript.take() else { return };
                let now = s.transcript.offset().y;
                if now != pressed {
                    s.follow = now <= -s.transcript.max_offset().height + px(2.);
                }
                if s.follow {
                    s.transcript.scroll_to_bottom();
                }
                cx.notify();
            };
            div()
                .relative()
                .size_full()
                .capture_any_mouse_down(cx.listener(|s, _, _, _| s.holding_transcript = Some(s.transcript.offset().y)))
                .capture_any_mouse_up(cx.listener(move |s, _, _, cx| release(s, cx)))
                .on_mouse_up_out(MouseButton::Left, cx.listener(move |s, _, _, cx| release(s, cx)))
                .child(transcript)
                .vertical_scrollbar(&self.transcript.0)
                .into_any_element()
        };
        col()
            .relative()
            .group(CHAT_DROP)
            .size_full()
            .debug_selector(|| "chat".into())
            // Files dropped anywhere on the chat, transcript or composer, go into the message.
            .on_drop(cx.listener(|s, paths: &ExternalPaths, window, cx| {
                s.insert_dropped_paths(paths.paths(), window, cx);
            }))
            .child(div().relative().flex_1().min_h_0().child(transcript).children(find_bar).when_some(selection_ends, |s, (start, end)| {
                // Below the selection's last line; above its first when the end is
                // scrolled away; in the transcript's corner when both are.
                let view = self.transcript.bounds();
                let visible = |p: &Point<Pixels>| p.y >= view.top() && p.y <= view.bottom();
                let (corner, at) = match (end.filter(visible), start.filter(visible)) {
                    (Some(end), _) => (Anchor::TopLeft, point(end.x, end.y + px(6.))),
                    (None, Some(start)) => (Anchor::BottomLeft, point(start.x, start.y - px(6.))),
                    (None, None) => (Anchor::BottomRight, view.bottom_right() - point(px(16.), px(12.))),
                };
                s.child(
                    deferred(
                        anchored()
                            .anchor(corner)
                            .position(at)
                            .snap_to_window_with_margin(px(8.))
                            .child(match comment {
                                Some(pending) => self.comment_box(pending, cx).into_any_element(),
                                None => self.add_to_chat_button("add-selection", cx).into_any_element(),
                            }),
                    )
                    .with_priority(1),
                )
            }))
            .children(self.child_requests(colors, thread, cx))
            .child(div().flex_shrink_0().w_full().child(self.composer_view(colors, thread, window, cx)))
            .when(self.settings.shooting_stars == Some(true), |s| s.child(super::stars::ShootingStarsField::new(colors)))
            .when(self.settings.snow == Some(true), |s| s.child(super::snow::SnowField::new(
                colors, self.anchors.clone(), self.snow_typing_pulse, self.snow_typing_u,
            )))
            .into_any_element()
    }

    /// Tell the transcript list which rows the thread shows now. A new thread
    /// starts afresh; otherwise only rows that changed are measured again, so
    /// rows scrolled away keep their heights and the view stays where it is.
    fn sync_transcript_rows(&self, thread: &Thread) {
        use super::transcript::Row;
        let rows = self.row_plan(thread.id, &thread.blocks, thread.is_active());
        let sizes = (crate::theme::scaled_ui(100.).to_bits(), crate::theme::mono_size().to_bits());
        let mut shown = self.shown.borrow_mut();
        let list = &self.transcript.0;
        if shown.thread != Some(thread.id) {
            list.reset(rows.len() + 1);
            // What was drawn last belonged to another thread.
            self.selection.borrow_mut().forget_texts();
        } else if shown.sizes != sizes {
            // Text drawn at another size: every row measures anew, from where
            // the view is.
            let top = list.logical_scroll_top();
            list.splice(0..list.item_count(), rows.len() + 1);
            list.scroll_to(top);
        } else if shown.rows != rows {
            let (old, new): (&[Row], &[Row]) = (&shown.rows, &rows);
            let same_start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
            let most = old.len().min(new.len()) - same_start;
            let same_end = old.iter().rev().zip(new.iter().rev()).take(most).take_while(|(a, b)| a == b).count();
            list.splice(same_start..old.len() - same_end, new.len() - same_end - same_start);
        }
        // Back where this thread was left, now its rows are there to scroll among.
        if let Some((id, top)) = shown.restore.take()
            && id == thread.id
        {
            list.scroll_to(top);
        }
        shown.thread = Some(thread.id);
        shown.rows = rows;
        shown.sizes = sizes;
    }

    /// Note where the current thread's transcript sits, so coming back to it
    /// finds the same place. Nothing to keep when it follows the end.
    pub(super) fn stash_transcript_place(&self) {
        let Some(id) = self.current_thread().map(|t| t.id) else { return };
        let mut shown = self.shown.borrow_mut();
        // The list shows another thread (the chat tab hasn't drawn since a
        // switch), or hasn't yet gone back to this one's place: what's kept stands.
        if shown.thread != Some(id) || shown.restore.is_some_and(|(r, _)| r == id) {
            return;
        }
        if self.follow {
            shown.places.remove(&id);
        } else {
            let top = self.transcript.0.logical_scroll_top();
            shown.places.insert(id, top);
        }
    }

    /// Go back to where thread `id` was left when its rows are next laid out.
    /// False when there's no such place: it was following its end.
    pub(super) fn restore_transcript_place(&self, id: usize) -> bool {
        let mut shown = self.shown.borrow_mut();
        shown.restore = shown.places.get(&id).map(|top| (id, *top));
        shown.restore.is_some()
    }

    /// Item `ix` of the transcript list: a row in the column, or after the
    /// last row, what follows the blocks.
    fn transcript_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(thread) = self.current_thread() else { return div().into_any_element() };
        let row = self.shown.borrow().rows.get(ix).copied();
        let column = col().w_full().max_w(px(COLUMN)).mx_auto().px_5().when(ix == 0, |s| s.pt_3());
        let content = match row {
            Some(at) => {
                let on_link = self.link_opener(cx);
                let now = chrono::Local::now();
                column.pb(px(6.)).child(self.render_row(window, colors, thread.id, &thread.blocks, at, true, now, &on_link, cx))
            }
            None => column.pb_5().gap(px(6.)).children(self.child_cards(colors, thread, cx)).children(self.transcript_footer(colors, thread, cx)),
        };
        div().w_full().child(content).into_any_element()
    }

    /// What follows a thread's blocks: messages waiting their turn, that the
    /// agent is working, what went wrong, and what the turn changed.
    fn transcript_footer(&self, colors: Palette, thread: &Thread, cx: &mut Context<Self>) -> Vec<Div> {
        let mut items = Vec::new();
        let on_link = self.link_opener(cx);
        for (n, queued) in thread.queued.iter().enumerate() {
            items.push(self.queued_block(colors, thread.id, n, queued, &on_link, cx));
        }
        if thread.state == ThreadState::Running {
            items.push(
                row()
                    .h(px(28.))
                    .gap_2()
                    .text_size(px(crate::theme::scaled_ui(12.5)))
                    .text_color(rgb(colors.muted))
                    .child(spinner(colors))
                    .child(if thread.ready { "Working…" } else { "Starting the agent…" })
                    .child(div().text_color(rgb(colors.quiet)).child("esc to interrupt")),
            );
        }
        if let Some(problem) = &thread.problem {
            items.push(
                row()
                    .items_start()
                    .py(px(4.))
                    .gap_2()
                    .text_size(px(crate::theme::scaled_ui(12.5)))
                    .child(row().h(px(19.)).child(icon(IconName::TriangleAlert).size(px(13.)).text_color(rgb(colors.red))))
                    .child(div().flex_1().min_w_0().line_height(relative(1.5)).child(problem.clone())),
            );
        }
        if thread.state == ThreadState::Done {
            let changes = thread.changes();
            if !changes.is_empty() {
                let (adds, dels) = changes.iter().fold((0, 0), |(a, d), c| (a + c.adds, d + c.dels));
                items.push(self.changes_card(colors, changes.len(), adds, dels, cx));
            }
        }
        items
    }
}
