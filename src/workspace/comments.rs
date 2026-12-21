//! Comments on selected lines or transcript text, sent as quotes, and the
//! quotes marked in the transcript.
use super::ui::*;
use super::*;
use crate::icons::Glyph;

/// A comment being written: the chip it becomes, what it's about, the part
/// of a thread's transcript it quotes (kept lit), its field, and where the
/// pointer was when it was opened, for a box away from the transcript.
pub(super) struct PendingComment {
    base: FileMention,
    about: String,
    span: Option<(usize, super::select::Point2, super::select::Point2)>,
    input: Entity<TextareaState>,
    at: Option<Point<Pixels>>,
}

impl PendingComment {
    /// Whether the box shows by its quote in the transcript.
    pub(super) fn in_transcript(&self) -> bool {
        self.span.is_some()
    }
    pub(super) fn at(&self) -> Option<Point<Pixels>> {
        self.at
    }
    pub(super) fn span(&self) -> Option<(super::select::Point2, super::select::Point2)> {
        self.span.map(|(_, a, b)| (a, b))
    }
}

/// The comments in a sent message's chips: `[label](<chip:icon|comment:…>)`.
/// Their references are escaped, so a `>` ends one.
pub(super) fn sent_comments(text: &str) -> impl Iterator<Item = super::mentions::Comment> + '_ {
    text.match_indices("|comment:").filter_map(move |(at, _)| {
        let rest = &text[at + 1..];
        super::mentions::Comment::from_reference(&rest[..rest.find('>')?])
    })
}

impl Workspace {
    /// ⌘ L or the Comment button: open a box to comment on the selected lines
    /// of a file or diff, or else the transcript's selected text. What's
    /// selected stays lit while the box is open.
    pub(super) fn add_to_chat(&mut self, _: &AddToChat, window: &mut Window, cx: &mut Context<Self>) {
        // From a detached file: the composer is in the main window, so it's done there.
        if let Some(main) = self.main_window.filter(|main| *main != window.window_handle()) {
            let this = cx.weak_entity();
            let (picked, lines) = (self.picked_lines(cx), self.line_selection.clone());
            cx.defer(move |cx| {
                let _ = main.update(cx, |_, window, cx| {
                    window.activate_window();
                    let _ = this.update(cx, |s, cx| s.open_comment(picked.or(lines), true, window, cx));
                });
            });
            return;
        }
        let picked = self.picked_lines(cx);
        let lines = picked.or_else(|| self.line_selection.clone()).or_else(|| self.code_text_lines());
        self.open_comment(lines, false, window, cx);
    }

    /// The lines selected in the file being edited, if it's showing.
    fn picked_lines(&self, cx: &App) -> Option<panes::LineSelection> {
        match self.tabs.get(self.active).map(|t| &t.kind) {
            Some(TabKind::File(path)) if self.editing(path) => self.edit_selection(path, cx),
            _ => None,
        }
    }

    /// Open the comment box over `lines`, or else the transcript's selection.
    fn open_comment(&mut self, lines: Option<panes::LineSelection>, elsewhere: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (base, about, span) = match lines.and_then(|lines| self.lines_mention(&lines)) {
            Some(mention) => {
                let about = mention.label.clone();
                (mention, about, None)
            }
            None => {
                let selection = self.selection.borrow();
                let Some(text) = selection.text().filter(|t| !t.trim().is_empty()) else {
                    drop(selection);
                    cx.notify();
                    return;
                };
                let span = selection.quoted_span().zip(self.current_thread().map(|t| t.id)).map(|((a, b), t)| (t, a, b));
                (super::mentions::quote_mention(&text), text, span)
            }
        };
        self.selection.borrow_mut().clear();
        self.code_text.borrow_mut().clear();
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 8).placeholder("Add a comment…"));
        input.update(cx, |i, cx| i.focus(window, cx));
        // Off the transcript the box shows where the pointer is, by what was picked.
        let at = (!elsewhere).then(|| window.mouse_position());
        self.comment = Some(PendingComment { base, about, span, input, at });
        cx.notify();
    }

    /// Put the comment in the draft as a chip, and close the box. With
    /// nothing written there's nothing to add.
    pub(super) fn submit_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = &self.comment else { return };
        let text = pending.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        let Some(pending) = self.comment.take() else { return };
        let span = pending.span.map(|(_, a, b)| (a, b));
        let added = super::mentions::comment_mention(pending.base, &pending.about, &text, span);
        // Marked in the transcript while the chip stays in the draft; once
        // sent, the message's chip keeps it marked.
        if let Some((thread, start, end)) = pending.span {
            self.quote_marks.push(super::select::QuoteMark { thread, sent: added.sent.clone(), start, end });
        }
        self.line_selection = None;
        self.place_mention(added, window, cx);
    }

    /// Let the comment box go, unless something has been written in it.
    pub(super) fn close_comment(&mut self, force: bool, cx: &mut Context<Self>) {
        let written = self.comment.as_ref().is_some_and(|c| !c.input.read(cx).value().trim().is_empty());
        if self.comment.is_some() && (force || !written) {
            self.comment = None;
            cx.notify();
        }
    }

    /// The comment box: a field, and the button to add it below.
    pub(super) fn comment_box(&self, pending: &PendingComment, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = palette(cx);
        col()
            .id("comment-box")
            .key_context("CommentBox")
            .occlude()
            .w(px(340.))
            .p(px(10.))
            .gap(px(8.))
            .rounded(px(10.))
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .shadow_lg()
            .font_family(crate::theme::ui_font())
            .text_size(px(crate::theme::scaled_ui(13.)))
            .debug_selector(|| "comment-box".into())
            // A click anywhere in it is a click in its field.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, window, cx| {
                    cx.stop_propagation();
                    if let Some(c) = &s.comment {
                        c.input.update(cx, |i, cx| i.focus(window, cx));
                    }
                }),
            )
            // Clicking elsewhere lets an empty box go.
            .on_mouse_down_out(cx.listener(|s, _, _, cx| s.close_comment(false, cx)))
            // ↵ adds it. It's bound to the field's Enter, which comes before keys.
            .capture_action(cx.listener(|s, _: &gpui_component::input::Enter, window, cx| {
                cx.stop_propagation();
                s.submit_comment(window, cx);
            }))
            // ⇧ ↵, bound to nothing, is a new line.
            .capture_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                let m = e.keystroke.modifiers;
                if e.keystroke.key == "enter" && m.shift && !(m.platform || m.control || m.alt) {
                    cx.stop_propagation();
                    if let Some(c) = &s.comment {
                        c.input.update(cx, |i, cx| i.insert("\n", window, cx));
                    }
                }
            }))
            .capture_action(cx.listener(|s, _: &gpui_component::input::Escape, _, cx| {
                cx.stop_propagation();
                s.close_comment(true, cx);
            }))
            .child(Textarea::new(&pending.input).appearance(false).p_0())
            .child(
                row().child(
                    div()
                        .id("comment-add")
                        .h(px(24.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .rounded(px(6.))
                        .bg(rgb(colors.blue))
                        .text_color(rgb(colors.primary_text))
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .font_weight(FontWeight::MEDIUM)
                        .cursor_pointer()
                        .child("Comment")
                        .on_click(cx.listener(|s, _, window, cx| s.submit_comment(window, cx))),
                ),
            )
    }

    /// Hand the transcript the parts of this thread commented on, so they draw
    /// tinted rose with a flag at their end: those in the draft, those in
    /// messages already sent, and, lit as selected, the one being written.
    pub(super) fn mark_quotes(&self, thread: usize, colors: Palette, cx: &App) {
        let chips = self.composer.read(cx).chips();
        // The composer shows this thread's draft once it has been put back.
        let live = self.draft_owner == Some(thread) && !self.restore_draft;
        let rose = Hsla::from(rgb(colors.rose));
        let quote = |start, end| super::select::Quote { start, end, tint: rose.opacity(0.2), badge: rose, glyph: Hsla::from(rgb(colors.panel)), flag: true };
        let mut quotes: Vec<_> = self
            .quote_marks
            .iter()
            .filter(|m| live && m.thread == thread && chips.iter().any(|c| c.sent == m.sent))
            .map(|m| quote(m.start, m.end))
            .collect();
        if let Some(t) = self.projects[self.project].threads.iter().find(|t| t.id == thread) {
            let sent = t.blocks.iter().filter_map(|b| match b {
                crate::model::Block::User(m) => Some(m.text.as_ref()),
                _ => None,
            });
            let queued = t.queued.iter().map(|q| q.shown.as_ref());
            for text in sent.chain(queued) {
                quotes.extend(sent_comments(text).filter_map(|c| c.span).map(|(a, b)| quote(a, b)));
            }
        }
        if let Some((t, start, end)) = self.comment.as_ref().and_then(|c| c.span)
            && t == thread
        {
            quotes.push(super::select::Quote { tint: Hsla::from(rgb(colors.blue)).opacity(0.28), flag: false, ..quote(start, end) });
        }
        self.selection.borrow_mut().quotes = quotes;
    }

    /// The floating "Comment" button over a selection.
    pub(super) fn add_to_chat_button(&self, id: &'static str, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = palette(cx);
        row()
            .id(id)
            .occlude()
            .h(px(26.))
            .px_2()
            .gap(px(6.))
            .rounded(px(6.))
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .shadow_md()
            .cursor_pointer()
            .font_family(crate::theme::ui_font())
            .text_size(px(crate::theme::scaled_ui(12.)))
            .hover(|s| s.bg(rgb(colors.hover)))
            .child(icon(Glyph::Message).size(px(12.)))
            .child("Comment")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|s, _, window, cx| s.add_to_chat(&AddToChat, window, cx)))
    }
}
