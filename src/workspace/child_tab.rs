//! A hand-off's child thread, seen from its parent: a card in the parent's
//! chat for each task it handed off, and a tab beside the chat showing the
//! child's transcript with a composer of its own, so the person can follow or
//! steer it without leaving the parent.
use super::chat::COLUMN;
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use crate::task::TaskStatus;
use gpui_component::input::{InputEvent, Textarea};

impl Workspace {
    /// The parent's hand-offs worth showing: those still going, and those
    /// handed off since the person last wrote.
    pub(super) fn child_cards(&self, colors: Palette, thread: &Thread, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(parent) = thread.stored else { return Vec::new() };
        let since = thread.blocks.iter().rev().find_map(|b| match b {
            Block::User(m) if m.from == crate::model::Sender::Person => m.at,
            _ => None,
        });
        self.tasks
            .iter()
            .filter(|t| t.parent == parent && (!t.status.ended() || since.is_none_or(|at| t.created_at >= at)))
            .filter_map(|task| {
                let (p, i) = self.thread_by_row_anywhere(task.child)?;
                let child = &self.projects[p].threads[i];
                let status = match task.status {
                    TaskStatus::Running if child.state == ThreadState::Waiting => "Needs you".to_string(),
                    TaskStatus::Running => "Working".to_string(),
                    other => {
                        let s = other.as_str();
                        format!("{}{}", s[..1].to_uppercase(), &s[1..])
                    }
                };
                let child_row = task.child;
                let mark = if task.is_going() {
                    spinner(colors).into_any_element()
                } else {
                    icon(Glyph::Subagent).size(px(13.)).text_color(rgb(colors.blue)).into_any_element()
                };
                Some(
                    card(colors)
                        .mt_2()
                        .child(
                            row()
                                .id(SharedString::from(format!("child-card-{child_row}")))
                                .debug_selector(|| "child-card".into())
                                .h(px(36.))
                                .px_3()
                                .gap_2()
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .child(mark)
                                .child(div().flex_shrink_0().text_color(rgb(colors.muted)).child(format!("{} hand-off", task.role.name())))
                                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(child.title.clone()))
                                .child(div().flex_shrink_0().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.quiet)).child(status))
                                .tooltip(|w, cx| gpui_component::tooltip::Tooltip::new("Open beside the chat · ⌘-click to show it here").build(w, cx))
                                // ⌘-click shows the child in the chat; a click opens it beside.
                                .on_click(cx.listener(move |s, e: &ClickEvent, window, cx| {
                                    if e.modifiers().platform {
                                        s.open_thread_row(child_row, cx);
                                    } else {
                                        s.open_child(child_row, window, cx);
                                    }
                                })),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// What the parent's running hand-offs are waiting on the person for,
    /// above its composer: a permission, answered here, or a question, which
    /// opens the child.
    pub(super) fn child_requests(&self, colors: Palette, thread: &Thread, cx: &mut Context<Self>) -> Option<Div> {
        let parent = thread.stored?;
        let mut bar = col().flex_shrink_0().w_full().px_3().gap_1();
        let mut any = false;
        for task in self.tasks.iter().filter(|t| t.parent == parent && t.is_going()) {
            let Some((p, i)) = self.thread_by_row_anywhere(task.child) else { continue };
            let child = &self.projects[p].threads[i];
            if child.state != ThreadState::Waiting {
                continue;
            }
            let (child_row, child_id) = (task.child, child.id);
            let line = row()
                .id(SharedString::from(format!("child-request-{child_row}")))
                .min_h(px(34.))
                .px_3()
                .gap_2()
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(colors.amber))
                .text_size(px(crate::theme::scaled_ui(12.5)));
            let permission = child.blocks.iter().find_map(|b| match b {
                Block::Permission(perm) if perm.chosen.is_none() => Some(perm),
                _ => None,
            });
            let entry = match permission {
                Some(perm) => {
                    let mut actions = row().flex_shrink_0().gap_1();
                    let mut first_allow = true;
                    for answer in &perm.answers {
                        let (id, pick, name) = (perm.id, answer.id.clone(), answer.name.clone());
                        let selector = if answer.allow && std::mem::take(&mut first_allow) { "child-allow" } else { "child-answer" };
                        actions = actions.child(
                            div()
                                .id(SharedString::from(format!("child-answer-{child_row}-{pick}")))
                                .debug_selector(move || selector.into())
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .child(name.clone())
                                .on_click(cx.listener(move |s, _, _, cx| s.answer(child_id, id, Some((pick.clone(), name.clone())), cx))),
                        );
                    }
                    line.debug_selector(|| "child-approval".into())
                        .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(format!("“{}” asks: {}", child.title, perm.title)))
                        .child(actions)
                }
                None => line
                    .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(format!("“{}” has a question for you", child.title)))
                    .child(
                        div()
                            .id(SharedString::from(format!("open-child-{child_row}")))
                            .debug_selector(|| "open-child".into())
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .border_1()
                            .border_color(rgb(colors.border))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(colors.hover)))
                            .child("Open")
                            .on_click(cx.listener(move |s, _, window, cx| s.open_child(child_row, window, cx))),
                    ),
            };
            bar = bar.child(entry);
            any = true;
        }
        any.then_some(bar)
    }

    /// Open the child saved as row `row` in a tab beside the chat, with its
    /// turns read in and a composer ready.
    pub(super) fn open_child(&mut self, row: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((p, i)) = self.thread_by_row_anywhere(row) else { return };
        if let Some(store) = &self.store {
            store.load_blocks(&mut self.projects[p].threads[i]);
        }
        if !self.child_inputs.contains_key(&row) {
            let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).submit_on_enter(true).placeholder("Message this thread"));
            cx.subscribe_in(&input, window, move |s, _, e: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { secondary: false, .. } = e {
                    s.submit_child(row, window, cx);
                }
            })
            .detach();
            self.child_inputs.insert(row, input);
        }
        self.open(TabKind::Thread(row), cx);
    }

    /// Send what's typed in a child tab to that child, from the person.
    pub(super) fn submit_child(&mut self, row: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.child_inputs.get(&row).cloned() else { return };
        self.submit_thread_input(row, input, window, cx);
    }

    /// Send what's typed in `input` to the thread saved as `row`, from the person.
    pub(super) fn submit_thread_input(&mut self, row: i64, input: Entity<TextareaState>, window: &mut Window, cx: &mut Context<Self>) {
        let text = input.read(cx).value().trim().to_string();
        let Some((p, i)) = self.thread_by_row_anywhere(row).filter(|_| !text.is_empty()) else { return };
        let steer = self.settings.follow_up_mode == FollowUpMode::Steer;
        if self.projects[p].threads[i].session.is_none() {
            self.connect(p, i, cx);
        }
        self.projects[p].threads[i].submit(text.clone(), text, steer);
        self.resume_children(row, cx);
        input.update(cx, |i, cx| i.set_value("", window, cx));
        self.save_soon(cx);
        cx.notify();
    }

    /// A child thread in its tab: its title and state, its transcript, and a
    /// composer that writes to it.
    pub(super) fn child_view(&self, child_row: i64, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        self.thread_pane(child_row, &self.child_scroll, self.child_inputs.get(&child_row), window, cx)
    }

    /// A thread's title and state, its transcript in `scroll`, and `input`
    /// to write to it: in a tab beside the chat, or a window of its own.
    pub(super) fn thread_pane(&self, child_row: i64, scroll: &ScrollHandle, input: Option<&Entity<TextareaState>>, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some((p, i)) = self.thread_by_row_anywhere(child_row) else {
            return empty(colors, Glyph::Subagent, "Thread not found", "It was deleted.").into_any_element();
        };
        let child = &self.projects[p].threads[i];
        let available = scroll.bounds().size.width;
        let mut list = col().px_5().pt_4().pb_5().gap(px(6.)).map(|s| if available > px(0.) { s.w(available.min(px(COLUMN))) } else { s.w_full().max_w(px(COLUMN)) });
        let agent = self.settings.agents.get(child.agent).map_or("", |a| a.name.as_str());
        list = list.child(
            row()
                .gap_2()
                .pb_1()
                .child(div().flex_1().min_w_0().text_size(px(crate::theme::scaled_ui(15.))).font_weight(FontWeight::MEDIUM).child(child.title.clone()))
                .child(div().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.quiet)).child(format!("{agent} · {}", super::threads::status(child.state).replace('_', " ")))),
        );
        list = list.children(self.block_rows(window, colors, child.id, &child.blocks, child.is_active(), false, cx));
        if child.state == ThreadState::Running {
            list = list.child(row().h(px(28.)).gap_2().text_size(px(crate::theme::scaled_ui(12.5))).text_color(rgb(colors.muted)).child(spinner(colors)).child("Working…"));
        }
        let composer = input.map(|input| {
            row()
                .debug_selector(|| "child-composer".into())
                .flex_shrink_0()
                .w_full()
                .p_3()
                .border_t_1()
                .border_color(rgb(colors.border))
                .child(Textarea::new(input))
        });
        col()
            .size_full()
            .child(
                div()
                    .id(SharedString::from(format!("child-{child_row}")))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .child(list.mx_auto()),
            )
            .children(composer)
            .into_any_element()
    }
}
