//! The working threads list: hovering "N threads working" in the status bar
//! shows every busy thread across projects, the ones waiting on the user
//! first, and a click goes to one.
use super::ui::*;
use super::*;
use crate::icons::Glyph;

pub(super) const ANCHOR: &str = "working";
const WIDTH: f32 = 320.;
/// Resting on the trigger this long opens the list, so passing over the
/// status bar doesn't flash it.
pub(super) const OPEN_DELAY: Duration = Duration::from_millis(150);
/// The list waits this long after the pointer leaves, so it can cross the gap
/// between the trigger and the list.
pub(super) const CLOSE_GRACE: Duration = Duration::from_millis(250);
/// How often the open list redraws, so the times keep up.
const TICK: Duration = Duration::from_secs(1);
/// How often a window looks whether it has a thread running, to keep the Mac awake.
const KEEP_AWAKE_CHECK: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Hover {
    pub(super) open: bool,
    in_trigger: bool,
    in_list: bool,
    /// Bumped on every enter and leave, so a stale timer can tell.
    seq: usize,
    tick: Option<Task<()>>,
}

/// A busy thread as the list shows it.
struct Entry {
    project: usize,
    thread: usize,
    id: usize,
    title: SharedString,
    project_name: SharedString,
    waiting: bool,
    since: Option<i64>,
}

impl Workspace {
    /// The pointer went onto the trigger or off it.
    pub(super) fn working_trigger_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.working.in_trigger = hovered;
        self.working_hover_changed(cx);
    }

    fn working_list_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.working.in_list = hovered;
        self.working_hover_changed(cx);
    }

    fn working_hover_changed(&mut self, cx: &mut Context<Self>) {
        self.working.seq += 1;
        let seq = self.working.seq;
        let inside = self.working.in_trigger || self.working.in_list;
        if inside == self.working.open {
            return;
        }
        let wait = if inside { OPEN_DELAY } else { CLOSE_GRACE };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |s, cx| {
                if s.working.seq != seq {
                    return;
                }
                if inside { s.open_working(cx) } else { s.close_working(cx) }
            })
            .ok();
        })
        .detach();
    }

    fn open_working(&mut self, cx: &mut Context<Self>) {
        if self.working.open || self.working_entries().is_empty() {
            return;
        }
        self.working.open = true;
        self.working.tick = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub(super) fn close_working(&mut self, cx: &mut Context<Self>) {
        self.working.in_list = false;
        self.working.tick = None;
        if std::mem::take(&mut self.working.open) {
            cx.notify();
        }
    }

    /// Busy threads, waiting ones first, then each kind longest-busy first.
    fn working_entries(&self) -> Vec<Entry> {
        let mut entries: Vec<Entry> = self
            .projects
            .iter()
            .enumerate()
            .flat_map(|(p, project)| {
                project.threads.iter().enumerate().filter(|(_, t)| t.state.busy()).map(move |(i, t)| Entry {
                    project: p,
                    thread: i,
                    id: t.id,
                    title: t.title.clone(),
                    project_name: project.name.clone().into(),
                    waiting: t.state == ThreadState::Waiting,
                    since: t.turn_began,
                })
            })
            .collect();
        entries.sort_by_key(|e| (!e.waiting, e.since.unwrap_or(i64::MAX)));
        entries
    }

    /// Keep the Mac from sleeping on its own while one of this window's
    /// threads runs (not while it waits on the user), and the screen on too
    /// if asked, unless that's turned off. Threads start and stop by many
    /// paths, so this looks every few seconds; idle sleep is a minute away at
    /// the soonest.
    pub(super) fn keep_awake_while_running(&self, cx: &mut Context<Self>) {
        let key = cx.entity_id().as_u64();
        cx.spawn(async move |this, cx| {
            while this.update(cx, |s, cx| s.sync_keep_awake(cx)).is_ok() {
                cx.background_executor().timer(KEEP_AWAKE_CHECK).await;
            }
            // The window is gone.
            crate::keep_awake::hold(key, None);
        })
        .detach();
    }

    /// Hold or let go of the Mac's wakefulness for this window, now.
    pub(super) fn sync_keep_awake(&self, cx: &mut Context<Self>) {
        use crate::keep_awake::Keep;
        let running = self.settings.keep_awake != Some(false)
            && self.projects.iter().flat_map(|p| &p.threads).any(|t| t.state == ThreadState::Running);
        let keep = running.then_some(if self.settings.keep_screen_on { Keep::Display } else { Keep::System });
        crate::keep_awake::hold(cx.entity_id().as_u64(), keep);
    }

    fn go_to_working(&mut self, project: usize, thread: usize, cx: &mut Context<Self>) {
        self.close_working(cx);
        self.select_project(project, cx);
        self.select_thread(thread, cx);
        cx.notify();
    }

    /// The list, or nothing once no thread is busy.
    pub(super) fn working_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.working.open {
            return None;
        }
        let entries = self.working_entries();
        if entries.is_empty() {
            return None;
        }
        let colors = palette(cx);
        let now = crate::model::now_ms();
        let current = self.current_thread().map(|t| t.id);
        let small = px(crate::theme::scaled_ui(12.));
        let header = |text: &'static str| {
            div()
                .px_2()
                .pt(px(6.))
                .pb(px(4.))
                .text_size(px(crate::theme::scaled_ui(11.)))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(colors.quiet))
                .child(text)
        };
        let waiting = entries.iter().filter(|e| e.waiting).count();
        let mut list = col()
            .id("working-popover")
            .debug_selector(|| "working-popover".into())
            .occlude()
            .w(px(WIDTH))
            .p_1()
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .rounded(px(8.))
            .shadow_lg()
            .text_size(px(crate::theme::scaled_ui(13.)))
            .text_color(rgb(colors.text))
            .on_hover(cx.listener(|s, hovered: &bool, _, cx| s.working_list_hovered(*hovered, cx)));
        for (n, e) in entries.into_iter().enumerate() {
            if n == 0 && e.waiting {
                list = list.child(header("Waiting for you"));
            }
            if n == waiting {
                if waiting > 0 {
                    list = list.child(div().h(px(1.)).mx_1().my_1().bg(rgb(colors.popover_border)));
                }
                list = list.child(header("Working"));
            }
            let mark = if e.waiting {
                icon(Glyph::CircleDot).size(px(13.)).text_color(rgb(colors.blue)).into_any_element()
            } else {
                spinner(colors).into_any_element()
            };
            let (project, thread, id) = (e.project, e.thread, e.id);
            list = list.child(
                row()
                    .id(("working-thread", id))
                    .debug_selector(move || format!("working-thread-{id}"))
                    .h(px(30.))
                    .px_2()
                    .gap_2()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.popover_hover)))
                    .child(row().w(px(14.)).flex_shrink_0().justify_center().child(mark))
                    .child(one_line(e.title, 18.).flex_1().min_w_0())
                    .when(current == Some(e.id), |s| {
                        s.child(div().size(px(4.)).flex_shrink_0().rounded_full().bg(rgb(colors.blue)))
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(96.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(small)
                            .text_color(rgb(colors.muted))
                            .child(e.project_name),
                    )
                    .when_some(e.since, |s, since| {
                        s.child(
                            div()
                                .flex_shrink_0()
                                .min_w(px(28.))
                                .flex()
                                .justify_end()
                                .text_size(small)
                                .text_color(rgb(colors.quiet))
                                .child(short_duration(now - since)),
                        )
                    })
                    .on_click(cx.listener(move |s, _, _, cx| s.go_to_working(project, thread, cx))),
            );
        }
        Some(list.into_any_element())
    }
}

/// How long a thread has been at it, briefly: `38s`, `6m`, `1h 12m`.
fn short_duration(ms: i64) -> String {
    let secs = (ms / 1000).max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::short_duration;

    #[test]
    fn durations_read_briefly() {
        assert_eq!(short_duration(38_000), "38s");
        assert_eq!(short_duration(6 * 60_000 + 5_000), "6m");
        assert_eq!(short_duration(72 * 60_000), "1h 12m");
        assert_eq!(short_duration(-5), "0s");
    }
}
