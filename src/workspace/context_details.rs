//! Context estimates and explicit handoffs into a fresh agent session.
use super::ui::*;
use super::*;
use crate::agent::Kind;
use gpui_component::{Disableable, Sizable, button::Button, tooltip::Tooltip};

const CONTINUE: &str = "Continue where you left off.";
const LARGE_OUTPUT: usize = 8_000;

pub(super) fn estimated_tokens(bytes: u64) -> u64 {
    bytes.div_ceil(4)
}

pub(super) struct Instruction {
    pub(super) path: PathBuf,
    pub(super) scope: &'static str,
    pub(super) tokens: Option<u64>,
}

impl Instruction {
    pub(super) fn from_path(path: PathBuf, scope: &'static str) -> Self {
        let tokens = std::fs::metadata(&path).ok().map(|file| estimated_tokens(file.len()));
        Self { path, scope, tokens }
    }
}

#[derive(Default)]
pub(super) struct Estimate {
    skills: u64,
    tools: u64,
    conversation: u64,
    stale: u64,
    turns: usize,
}

impl Estimate {
    pub(super) fn for_thread(thread: &Thread) -> Self {
        let mut result = Self::default();
        let session_start = thread.blocks.iter().rposition(|block| matches!(block, Block::Handoff { .. })).unwrap_or(0);
        let session = &thread.blocks[session_start..];
        let latest_message = session.iter().rposition(|block| matches!(block, Block::User(_))).unwrap_or(0);
        let ended = session.iter().rposition(|block| matches!(block, Block::TurnEnded { .. })).unwrap_or(0);
        let mut later_files = HashSet::new();
        for (index, block) in session.iter().enumerate().rev() {
            let count = |len: usize| estimated_tokens(len as u64);
            match block {
                Block::User(message) => result.conversation += count(message.text.len()),
                Block::Text(text) => result.conversation += count(text.len()),
                Block::Thought(text) => {
                    let tokens = count(text.len());
                    result.conversation += tokens;
                    if index < ended {
                        result.stale += tokens;
                    }
                }
                Block::Ask(ask) => result.conversation += count(ask.message.len()),
                Block::Handoff { brief, .. } => result.conversation += count(brief.len()),
                Block::Tool(tool) => {
                    let diff_bytes = tool.diffs.iter().map(|diff| {
                        diff.old.as_ref().map_or(0, String::len) + diff.new.len()
                    }).sum::<usize>();
                    let bytes = tool.output.len() + diff_bytes;
                    let tokens = count(bytes);
                    let read = tool.kind == Kind::Read;
                    let skill = read && !tool.locations.is_empty()
                        && tool.locations.iter().all(|path| path.file_name().is_some_and(|name| name == "SKILL.md"));
                    if skill {
                        result.skills += tokens;
                    } else {
                        result.tools += tokens;
                    }
                    let superseded = read && !tool.locations.is_empty() && tool.locations.iter().all(|path| later_files.contains(path));
                    if index < latest_message && (superseded || bytes >= LARGE_OUTPUT) {
                        result.stale += tokens;
                    }
                    if read || matches!(tool.kind, Kind::Edit | Kind::Delete | Kind::Move) {
                        later_files.extend(&tool.locations);
                    }
                    later_files.extend(tool.diffs.iter().map(|diff| &diff.path));
                }
                _ => {}
            }
        }
        result.turns = thread.blocks.iter().filter(|block| matches!(block, Block::TurnEnded { .. })).count();
        result
    }

    pub(super) fn breakdown(&self, colors: Palette, instructions: u64, used: Option<u64>) -> Option<Div> {
        let known = instructions + self.skills + self.tools + self.conversation;
        let unmatched = used.unwrap_or(0).saturating_sub(known);
        let total = known + unmatched;
        if total == 0 {
            return None;
        }
        let parts = [
            ("Inst", "Instructions", instructions, colors.amber),
            ("Skills", "Skills", self.skills, colors.green),
            ("Tools", "Tool outputs", self.tools, colors.blue),
            ("Chat", "Conversation", self.conversation, colors.lane(1)),
            ("Sys", "System, schemas & other unattributed usage", unmatched, colors.quiet),
        ];
        let mut bar = row().w_full().h(px(5.)).gap(px(1.5)).rounded(px(2.5))
            .overflow_hidden().bg(rgb(colors.hover));
        let mut legend = div().flex().flex_wrap().gap_x(px(8.)).gap_y(px(3.)).mt(px(6.));
        for (index, (short, name, value, color)) in parts.into_iter().enumerate().filter(|(_, part)| part.2 > 0) {
            let share = value as f32 / total as f32;
            let tokens = super::side::tokens(value);
            let tip = format!("{name} · ~{tokens} tokens ({:.0}%)", share * 100.);
            let segment_tip = tip.clone();
            bar = bar.child(
                div().id(("context-breakdown-segment", index)).h_full()
                    .w(relative(share.max(0.015))).flex_shrink(1.).bg(rgb(color))
                    .tooltip(move |window, cx| Tooltip::new(segment_tip.clone()).build(window, cx)),
            );
            legend = legend.child(
                row().id(("context-breakdown-label", index)).gap(px(4.))
                    .text_size(px(crate::theme::scaled_ui(10.5))).text_color(rgb(colors.muted))
                    .child(div().size(px(6.)).rounded_full().bg(rgb(color)))
                    .child(format!("{short} ~{tokens}"))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
            );
        }
        Some(col().px_3().pb_2().child(bar).child(legend))
    }

    pub(super) fn activity(&self, colors: Palette, thread: &Thread, tool_calls: usize) -> Option<Div> {
        let spent = thread.reported_tokens();
        if spent.total() == 0 && self.turns == 0 && tool_calls == 0 {
            return None;
        }
        let input = spent.input + spent.cache_read + spent.cache_write;
        let cache_hit = (input > 0).then(|| format!("{:.1}", spent.cache_read as f64 / input as f64 * 100.));
        let output = (spent.total() > 0).then(|| super::side::tokens(spent.output));
        let small_size = px(crate::theme::scaled_ui(10.5));
        let value_size = px(crate::theme::scaled_ui(15.));
        let value = |text: Option<String>| {
            div()
                .text_size(value_size)
                .line_height(relative(1.15))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(if text.is_some() { colors.text } else { colors.quiet }))
                .truncate()
                .child(text.unwrap_or_else(|| "—".into()))
        };
        let cell = |name, reading: Div, detail: String| {
            col()
                .flex_1()
                .min_w_0()
                .px(px(9.))
                .py(px(8.))
                .gap(px(2.))
                .child(div().text_size(small_size).text_color(rgb(colors.muted)).truncate().child(name))
                .child(reading)
                .child(div().text_size(small_size).text_color(rgb(colors.quiet)).truncate().child(detail))
        };
        let has_cache = cache_hit.is_some();
        let cached = row().items_baseline().child(value(cache_hit)).when(has_cache, |s| {
            s.child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.muted)).child("%"))
        });
        let activity = row().items_baseline().gap(px(3.))
            .child(value(Some(self.turns.to_string())))
            .child(div().text_size(small_size).text_color(rgb(colors.muted)).truncate()
                .child(if self.turns == 1 { "turn" } else { "turns" }));
        let tools = if tool_calls == 1 { "tool" } else { "tools" };
        Some(col().px_3().pt_2().pb_1().child(
            div().flex().rounded(px(9.)).overflow_hidden()
                .bg(rgb(super::side::blend(colors.background, colors.panel, 0.45)))
                .border_1().border_color(rgb(colors.row_border))
                .child(cell("Cache Hit", cached, if has_cache { "of input" } else { "no data" }.into()))
                .child(cell("Output", value(output), "total tokens".into()).border_l_1().border_color(rgb(colors.row_border)))
                .child(cell("Activity", activity, format!("{tool_calls} {tools}")).border_l_1().border_color(rgb(colors.row_border))),
        ))
    }

    pub(super) fn cleanup(&self, workspace: &Workspace, thread: &Thread, colors: Palette, cx: &mut Context<Workspace>) -> Option<Div> {
        if !thread.blocks.iter().any(|block| matches!(block, Block::User(_))) {
            return None;
        }
        let ready = can_continue(thread);
        let writing = workspace.context_note.is_some();
        Some(col().px_3().py_2().gap_2()
            .child(label(colors, if self.stale == 0 {
                "Start a fresh context when the thread gets crowded.".to_owned()
            } else {
                format!("~{} tokens in older outputs and resolved reasoning", super::side::tokens(self.stale))
            }))
            .child(
                row().flex_wrap().gap_2()
                    .child(Button::new("compact-context").small().outline().label("Compact & Continue")
                        .disabled(!ready || writing)
                        .tooltip("Open a fresh thread with a short brief; keep this thread intact")
                        .on_click(cx.listener(|s, _, window, cx| s.continue_fresh(None, window, cx))))
                    .child(Button::new("note-context").small().outline()
                        .label(if writing { "Cancel note" } else { "Hand off with a note" })
                        .disabled(!ready && !writing)
                        .tooltip("Ask the agent to write a continuation note before starting a fresh thread")
                        .on_click(cx.listener(|s, _, window, cx| s.write_context_note(window, cx)))),
            ))
    }
}

fn can_continue(thread: &Thread) -> bool {
    !thread.unloaded && !thread.is_active() && thread.queued.is_empty()
        && thread.blocks.iter().any(|block| matches!(block, Block::User(_)))
}

fn clipped(text: &str, chars: usize) -> &str {
    let text = text.trim();
    let end = text.char_indices().nth(chars).map_or(text.len(), |(index, _)| index);
    &text[..end]
}

fn compact_brief(thread: &Thread) -> String {
    let mut brief = format!("Continuing work from: {}\n", clipped(&thread.title, 200));
    if let Some((heading, text)) = thread.blocks.iter().rev().find_map(|block| match block {
        Block::User(message) if message.text.trim() != CONTINUE => Some(("Latest user request", message.text.as_ref())),
        Block::Handoff { brief, .. } => Some(("Previous brief", brief.as_str())),
        _ => None,
    }) {
        brief.push_str(&format!("\n{heading}:\n{}\n", clipped(text, 2_000)));
    }
    if let Some(reply) = thread.blocks.iter().rev().find_map(|block| match block {
        Block::Text(text) if !text.trim().is_empty() => Some(text),
        _ => None,
    }) {
        brief.push_str(&format!("\nLatest reply:\n{}\n", clipped(reply, 1_500)));
    }
    for (step, text) in thread.plan.iter().take(8) {
        brief.push_str(&format!("\n- {step:?}: {}", clipped(text, 160)));
    }
    brief
}

impl Workspace {
    pub(super) fn continue_fresh(&mut self, note: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.current_thread().filter(|thread| can_continue(thread)) else { return };
        let name = self.agent_name(source).to_owned();
        let brief = note.map_or_else(|| compact_brief(source), |note| clipped(note, 4_000).to_owned());
        let mut fresh = Thread::new(self.next_thread + 1, source.agent);
        fresh.title = format!("Continue: {}", clipped(&source.title, 120)).into();
        fresh.picks = source.current_picks();
        fresh.worktrees = source.worktrees.clone();
        fresh.blocks.push(Block::Handoff {
            from: name.clone(),
            to: name,
            at: crate::model::now_ms(),
            brief: format!(
                "<handoff>\nResume this work in a fresh session. Verify any file details against the project.\n\n{brief}\n</handoff>"
            ),
        });
        self.next_thread = fresh.id;
        self.drafts.insert(fresh.id, super::composer::Draft::plain(CONTINUE));
        self.projects[self.project].threads.insert(0, fresh);
        self.thread += 1;
        self.select_thread(0, cx);
        self.composer.update(cx, |input, cx| input.focus(window, cx));
        self.save_soon(cx);
    }

    fn write_context_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.context_note.take().is_some() {
            cx.notify();
            return;
        }
        let Some(thread) = self.current_thread().filter(|thread| can_continue(thread)) else { return };
        let Some(spec) = self.settings.agents.get(thread.agent).cloned() else { return };
        let source = (thread.id, thread.agent, thread.blocks.len(), thread.active_at);
        let cwd = self.current_project().path.clone().unwrap_or_else(Settings::scratch);
        let prompt = format!(
            "Write a concise continuation note from the context below. Include the goal, decisions, and next steps. \
             Do not continue the task, edit files, or use tools. Output only the note.\n\n{}",
            compact_brief(thread),
        );
        self.context_note = Some(cx.spawn_in(window, async move |this, cx| {
            let job = cx.background_executor().spawn(crate::agent::ask_once(spec, cwd, prompt));
            let timeout = cx.background_executor().timer(Duration::from_secs(60));
            let result = match futures::future::select(job, timeout).await {
                futures::future::Either::Left((result, _)) => result,
                futures::future::Either::Right(_) => Err("The agent took too long to write a note.".to_owned()),
            };
            let _ = this.update_in(cx, |s, window, cx| {
                s.context_note = None;
                if !s.current_thread().is_some_and(|thread| {
                    can_continue(thread) && (thread.id, thread.agent, thread.blocks.len(), thread.active_at) == source
                }) {
                    s.show_toast("Handoff stopped", Some("The source thread changed.".into()), None, cx);
                } else {
                    match result {
                        Ok(note) if !note.trim().is_empty() => s.continue_fresh(Some(&note), window, cx),
                        Ok(_) => s.show_toast("No handoff note returned", None, None, cx),
                        Err(error) => s.show_toast("Could not write a handoff note", Some(error.into()), None, cx),
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}
