//! The right panel: agent context, Git changes, project files, integrations, and servers.
use super::ui::*;
use super::*;
use crate::{agent::{Status, Step}, icons::Glyph, model::Touch};
use gpui_component::{Icon, IconName, Sizable, button::{Button, ButtonVariants}, scroll::ScrollableElement, tooltip::Tooltip};

fn side_glyph(side: Side) -> Icon {
    match side {
        Side::Context => IconName::Asterisk.into(),
        Side::Changes => Glyph::Branch.into(),
        Side::Files => Glyph::Files.into(),
        Side::Integrations => Glyph::Plug.into(),
        Side::Servers => Glyph::Play.into(),
    }
}

/// A change's status letter as shown, and its colour.
fn change_mark(colors: Palette, status: u8) -> (char, u32) {
    match status {
        b'?' => ('U', colors.green),
        b'A' => ('A', colors.green),
        b'D' => ('D', colors.red),
        b'U' => ('!', colors.red),
        b'R' | b'C' => ('R', colors.blue),
        _ => ('M', colors.amber),
    }
}

/// Which change a folder shows when it holds several: conflicts first, then
/// edits, deletions, renames, and new files. Every kind ranks apart, so a
/// folder holding several doesn't flip between them with the map's order.
fn weight(status: u8) -> u8 {
    match status {
        b'U' => 5,
        b'D' => 3,
        b'R' | b'C' => 2,
        b'?' | b'A' => 1,
        _ => 4,
    }
}

/// Files listed before the rest are summed up as "N more".
const FILES_SHOWN: usize = 12;

struct RightSidebarEdge;

/// "$0.42", or the amount and currency code for anything but dollars.
fn money(amount: f64, currency: &str) -> String {
    match currency {
        "USD" | "usd" | "$" => format!("${amount:.2} spent"),
        code => format!("{amount:.2} {code} spent"),
    }
}

/// "84.2k" for token counts.
pub(super) fn tokens(n: u64) -> String {
    if n >= 1000 { format!("{:.1}k", n as f64 / 1000.) } else { n.to_string() }
}

/// A side panel row: leading mark, a name that truncates, a quiet trailing note.
fn item(colors: Palette, lead: impl IntoElement, name: &str, note: impl IntoElement) -> Div {
    let (file, dir) = split_path(name);
    row()
        .h(px(26.))
        .mx_1()
        .px_2()
        .gap_2()
        .rounded(px(5.))
        .child(lead)
        .child(
            line_with_detail(file.to_string(), (!dir.is_empty()).then(|| (dir.to_string().into(), rgb(colors.quiet).into())), 18.)
                .flex_1()
                .min_w_0(),
        )
        .child(note)
}

/// How often the Context panel looks again for the thread's dev servers.
const SERVERS_EVERY: Duration = Duration::from_secs(3);

/// The tag a thread's agent carries, and so whatever it starts: this run of
/// the app, then the thread. See [`crate::agent::THREAD_ENV`].
pub(super) fn thread_tag(thread: usize) -> String {
    format!("{}-{thread}", std::process::id())
}

/// How long a Context panel section takes to fold away or come back.
pub(super) const FOLD: Duration = Duration::from_millis(220);

/// A Context panel section folding or unfolding.
#[derive(Clone, Copy)]
pub(super) struct Fold {
    at: Instant,
    /// How open the section stood when its heading was clicked, 0 to 1.
    from: f32,
    /// Which click this is, so each one plays from its own start.
    turn: usize,
}

impl Fold {
    fn running(&self) -> bool {
        self.at.elapsed() < FOLD
    }

    /// How open the section stands now, on its way to `to`.
    fn openness(&self, to: f32) -> f32 {
        let t = (self.at.elapsed().as_secs_f32() / FOLD.as_secs_f32()).min(1.);
        self.from + (to - self.from) * gpui::ease_out_quint()(t)
    }
}

impl Workspace {
    /// Fold a Context panel section down to its heading, or bring its rows
    /// back, from wherever a fold still under way has got to.
    fn toggle_section(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let folded = self.settings.folded_sections.contains(key);
        let open = if folded { 0. } else { 1. };
        let from = self.section_folds.get(key).filter(|fold| fold.running()).map_or(open, |fold| fold.openness(open));
        if folded {
            self.settings.folded_sections.remove(key);
        } else {
            self.settings.folded_sections.insert(key.to_owned());
        }
        let turn = self.section_folds.get(key).map_or(0, |fold| fold.turn + 1);
        self.section_folds.insert(key, Fold { at: Instant::now(), from, turn });
        let _ = self.settings.save();
        cx.notify();
    }

    /// A Context panel section: its heading, then its rows, which a click on
    /// the heading folds away or brings back.
    fn foldable(&self, key: &'static str, heading: Div, rows: impl IntoElement, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let folded = self.settings.folded_sections.contains(key);
        let heading = heading
            .id(SharedString::from(format!("section-{key}")))
            .debug_selector(move || format!("section-{key}"))
            .cursor_pointer()
            .hover(|s| s.text_color(rgb(colors.text)))
            .on_click(cx.listener(move |s, _, _, cx| s.toggle_section(key, cx)));
        // The rows at their natural height, measured each time they're laid
        // out so a fold knows how far it has to go.
        let heights = self.section_heights.clone();
        let rows = col()
            .on_children_prepainted(move |bounds, _, _| {
                if let Some(rows) = bounds.first() {
                    heights.borrow_mut().insert(key, rows.size.height);
                }
            })
            .child(col().flex_shrink_0().child(rows));
        let body = match self.section_folds.get(key).copied().filter(Fold::running) {
            None if folded => None,
            None => Some(rows.into_any_element()),
            Some(fold) => {
                let to = if folded { 0. } else { 1. };
                let heights = self.section_heights.clone();
                Some(
                    rows.overflow_hidden()
                        .with_animation((key, fold.turn), Animation::new(FOLD).with_easing(gpui::ease_out_quint()), move |d, t| {
                            let open = fold.from + (to - fold.from) * t;
                            let full = heights.borrow().get(key).copied().unwrap_or_default();
                            d.h(full * open).opacity(open)
                        })
                        .into_any_element(),
                )
            }
        };
        col().child(heading).children(body)
    }

    /// Keep the dev servers each thread started current while the Context
    /// panel shows, where they're listed.
    pub(super) fn watch_thread_servers(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let prefix = format!("{}-", std::process::id());
            loop {
                let Ok(look) = this.read_with(cx, |s, _| s.side_open && s.side == Side::Context) else { break };
                if look {
                    let scan = prefix.clone();
                    let found = cx.background_executor().spawn(async move { dev_servers::by_thread(&scan) }).await;
                    let found: HashMap<usize, Vec<dev_servers::DevServer>> =
                        found.into_iter().filter_map(|(tag, servers)| Some((tag.strip_prefix(&prefix)?.parse().ok()?, servers))).collect();
                    let alive = this.update(cx, |s, cx| {
                        if s.thread_servers != found {
                            s.thread_servers = found;
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
                cx.background_executor().timer(SERVERS_EVERY).await;
            }
        })
        .detach();
    }

    fn stop_dev_server(&mut self, server: &dev_servers::DevServer, cx: &mut Context<Self>) {
        dev_servers::stop(server);
        for servers in self.thread_servers.values_mut() {
            servers.retain(|s| s.pid != server.pid);
        }
        cx.notify();
    }

    /// The folders the project spans, each with the branch it has checked out.
    fn folders_section(&self, cx: &mut Context<Self>) -> Option<Div> {
        let colors = palette(cx);
        let project = self.current_project();
        project.path.as_ref()?;
        let index = self.project;
        let roots = project.roots();
        let mut rows = col();
        for (i, root) in roots.iter().enumerate() {
            let branch = self.git_snapshots.get(root).and_then(|s| s.as_ref().ok()).map(|s| s.branch.clone());
            let group = SharedString::from(format!("folder-{i}"));
            let folder = root.clone();
            rows = rows.child(
                item(
                    colors,
                    icon(IconName::Folder).text_color(rgb(colors.muted)),
                    &tilde(root),
                    row()
                        .gap_1()
                        .when_some(branch, |s, branch| s.child(branch_chip(colors, branch).max_w(px(120.))))
                        .when(i > 0, |s| {
                            // Only added folders can go; the main one is the project.
                            s.child(
                                div().opacity(0.).group_hover(group.clone(), |s| s.opacity(1.)).child(
                                    icon_button(("remove-folder", i), IconName::Close, "Remove from project")
                                        .xsmall()
                                        .on_click(cx.listener(move |s, _, _, cx| s.remove_folder(index, &folder, cx))),
                                ),
                            )
                        }),
                )
                .id(("folder", i))
                .group(group)
                .hover(|s| s.bg(rgb(colors.hover))),
            );
        }
        let heading = row()
            .h(px(30.))
            .pl_3()
            .pr_1()
            .gap_2()
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.muted))
            .child("Folders")
            .child(count_badge(colors, roots.len()))
            .child(div().flex_1().h(px(1.)).bg(rgb(colors.row_border)))
            .child(
                icon_button("add-folder", Glyph::FolderPlus, "Add a folder to this project")
                    .xsmall()
                    .on_click(cx.listener(move |s, _, window, cx| {
                        // Not a click on the heading: the section stays as it is.
                        cx.stop_propagation();
                        s.add_folders(index, window, cx)
                    })),
            );
        Some(self.foldable("folders", heading, rows, cx))
    }

    fn integrations_page(&self, cx: &App) -> Div {
        let colors = palette(cx);
        let empty = |text| label(colors, text).py_1();
        let page = col().px_3().py_3().gap_4();
        let Some(thread) = self.current_thread() else {
            return page.child(empty("Select a thread to see its integrations."));
        };
        let spec = self.settings.agents.get(thread.agent);
        let native = spec.is_some_and(|agent| agent.is_chatgpt());
        if !native && !spec.is_some_and(|agent| agent.uses_claude_adapter()) {
            return page.child(empty("Integration reporting is available for Claude Code and OpenAI."));
        }
        let section = |title| col().gap_1().child(label(colors, title).font_weight(FontWeight::SEMIBOLD));
        let entry = |glyph: Icon, name: String, status: &str, color| {
            row().gap_2().h(px(25.))
                .child(icon(glyph).text_color(rgb(colors.muted)))
                .child(div().flex_1().min_w_0().truncate().text_size(px(crate::theme::scaled_ui(12.))).child(name))
                .child(label(colors, status.to_owned()).text_color(rgb(color)).flex_shrink_0())
        };
        let mut servers = section("MCP Servers");
        if native {
            servers = self.native_servers(thread, servers, colors, &entry, &empty);
        }
        // claude.ai's connectors come with the account, not the project: left out.
        let reported = thread.integrations.servers.as_deref().filter(|_| thread.ready)
            .map(|all| all.iter().filter(|server| !builtin_server(&server.name)).collect::<Vec<_>>());
        match reported.as_deref() {
            _ if native => {}
            None => servers = servers.child(empty(if thread.ready {
                "Claude Code reports server status when a turn starts."
            } else {
                "Connect to Claude Code to see live server status."
            })),
            Some([]) => servers = servers.child(empty("No MCP servers reported.")),
            Some(statuses) => for server in statuses {
                let (status, color) = match server.status.as_str() {
                    "connected" => ("Connected", colors.green),
                    "pending" => ("Connecting", colors.amber),
                    "needs-auth" => ("Needs sign-in", colors.amber),
                    "failed" => ("Failed", colors.red),
                    "disabled" => ("Disabled", colors.muted),
                    _ => ("Unknown", colors.muted),
                };
                servers = servers.child(entry(Glyph::Plug.into(), server.name.clone(), status, color));
            },
        }
        let mut skills = section("Skills");
        let loaded = thread.loaded_skills();
        let available: std::collections::BTreeSet<&str> = thread.integrations.skills.as_deref()
            .filter(|_| thread.ready).unwrap_or_default().iter().map(String::as_str).collect();
        for name in &loaded {
            skills = skills.child(entry(IconName::BookOpen.into(), (*name).to_owned(), "Loaded", colors.green));
        }
        for name in available.difference(&loaded) {
            skills = skills.child(entry(IconName::BookOpen.into(), (*name).to_owned(), "Available", colors.muted));
        }
        if loaded.is_empty() && available.is_empty() {
            skills = skills.child(empty("No skills loaded in this thread yet."));
        }
        page.child(servers).child(skills)
    }

    /// OpenAI's MCP servers, as the registry has them for the thread's project:
    /// the ones Preferences → MCP lists, started when a thread there first works.
    fn native_servers(&self, thread: &Thread, mut servers: Div, colors: Palette, entry: &dyn Fn(Icon, String, &str, u32) -> Div, empty: &dyn Fn(&'static str) -> Div) -> Div {
        if !self.in_project(thread) {
            return servers.child(empty("Open a folder as a project to use MCP servers with OpenAI."));
        }
        let listed = crate::mcp::statuses(self.mcp_project().as_deref());
        let listed: Vec<_> = listed.into_iter().filter(|(spec, _)| spec.hidden_by.is_none()).collect();
        if listed.is_empty() {
            return servers.child(empty("No MCP servers configured. Add one in Settings → MCP."));
        }
        for (spec, running) in listed {
            let (status, color) = match (&running, spec.needs_approval, spec.disabled) {
                (_, true, _) => ("Needs approval".to_owned(), colors.amber),
                (_, _, true) => ("Off".to_owned(), colors.muted),
                (None, ..) => ("Starts with a turn".to_owned(), colors.muted),
                (Some(server), ..) => match server.state() {
                    crate::mcp::State::Starting => ("Connecting".to_owned(), colors.amber),
                    crate::mcp::State::Ready { tools, .. } => (format!("{} tool{}", tools.len(), if tools.len() == 1 { "" } else { "s" }), colors.green),
                    crate::mcp::State::Failed(_) => ("Failed".to_owned(), colors.red),
                },
            };
            servers = servers.child(entry(Glyph::Plug.into(), spec.name.clone(), &status, color));
        }
        servers
    }

    fn context_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let Some(thread) = self.current_thread() else {
            return col();
        };
        let project = self.current_project();
        let meter = match thread.usage {
            Some((used, size)) if size > 0 => {
                let share = (used as f32 / size as f32).min(1.);
                // The bar warms as the window fills: it starts blue and its
                // leading edge blends toward an orange-red.
                let hot = if colors.dark { 0xef6a45 } else { 0xd4462a };
                let edge = blend(colors.blue, hot, share * share);
                let fill = linear_gradient(
                    90.,
                    linear_color_stop(rgb(colors.blue), 0.),
                    linear_color_stop(rgb(edge), 1.),
                );
                col()
                    .child(
                        row()
                            .items_end()
                            .gap(px(6.))
                            .pb_2()
                            .child(div().text_size(px(crate::theme::scaled_ui(20.))).line_height(relative(1.1)).font_weight(FontWeight::MEDIUM).child(tokens(used)))
                            .child(label(colors, format!("of {} tokens", tokens(size))))
                            .child(div().flex_1())
                            .child(label(colors, format!("{:.0}%", share * 100.))),
                    )
                    .child(
                        div()
                            .h(px(6.))
                            .rounded(px(3.))
                            .overflow_hidden()
                            .bg(rgb(colors.hover))
                            .child(div().h_full().w(relative(share)).bg(fill)),
                    )
                    .child(
                        row()
                            .pt_2()
                            .gap_2()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(colors.muted))
                            .child(format!("{} left", tokens(size.saturating_sub(used))))
                            .child(div().flex_1())
                            .when_some(thread.cost.as_ref(), |s, (amount, currency)| s.child(money(*amount, currency))),
                    )
            }
            _ => col(),
        };
        let mut plan = col();
        for (step, text) in &thread.plan {
            plan = plan.child(
                row()
                    .h(px(26.))
                    .px_3()
                    .gap_2()
                    .child(match step {
                        Step::Done => icon(IconName::CircleCheck).text_color(rgb(colors.green)).into_any_element(),
                        // Nothing is in progress once the turn has ended.
                        Step::Doing if thread.state.busy() => spinner(colors).into_any_element(),
                        Step::Doing | Step::Todo => icon(Glyph::CircleDashed).text_color(rgb(colors.quiet)).into_any_element(),
                    })
                    .child(one_line(text.clone(), 18.).flex_1().min_w_0().when(*step == Step::Done, |s| s.text_color(rgb(colors.muted)))),
            );
        }

        // Subagents the thread started, newest first; each opens in a tab.
        let tools = crate::model::tools(&thread.blocks);
        let tool_calls = tools.len();
        let subagents: Vec<_> = tools.into_iter().filter(|t| t.subagent.is_some()).rev().collect();
        let working = subagents.iter().filter(|t| t.working()).count();
        let shown_tab = match self.tabs.get(self.active).map(|t| &t.kind) {
            Some(TabKind::Subagent(id)) => Some(id.as_str()),
            _ => None,
        };
        let mut subagent_rows = col();
        for (i, tool) in subagents.iter().take(FILES_SHOWN).enumerate() {
            let status = if tool.working() { Status::Running } else { tool.status };
            let kind = tool.subagent.as_ref().and_then(|s| s.kind.clone()).unwrap_or_default();
            let title = if tool.title.trim().is_empty() { "Subagent".to_string() } else { tool.title.clone() };
            let id = tool.id.clone();
            subagent_rows = subagent_rows.child(
                row()
                    .id(("context-subagent", i))
                    .h(px(26.))
                    .mx_1()
                    .px_2()
                    .gap_2()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .when(shown_tab == Some(tool.id.as_str()), |s| s.bg(rgb(colors.hover)))
                    .child(super::transcript::subagent_mark(colors, status))
                    .child(one_line(title, 18.).flex_1().min_w_0())
                    .child(label(colors, kind))
                    .on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::Subagent(id.clone()), cx))),
            );
        }
        if subagents.len() > FILES_SHOWN {
            subagent_rows = subagent_rows.child(label(colors, format!("{} more", subagents.len() - FILES_SHOWN)).px_3().py_1());
        }

        // What the agent has looked at and changed, newest first.
        let changes = thread.changes();
        let files = thread.files();
        let mut file_rows = col();
        for (i, (path, touch)) in files.iter().take(FILES_SHOWN).enumerate() {
            let note = match touch {
                Touch::Read => label(colors, "read"),
                Touch::Created => label(colors, "new").text_color(rgb(colors.green)),
                Touch::Edited => match changes.iter().find(|c| &c.path == path) {
                    Some(c) => stat(colors, c.adds as u32, c.dels as u32),
                    None => label(colors, "edited").text_color(rgb(colors.amber)),
                },
            };
            let target = match touch {
                Touch::Read => TabKind::File(path.clone()),
                _ => TabKind::Diff(path.clone()),
            };
            file_rows = file_rows.child(
                item(
                    colors,
                    icon(Glyph::FileCode).text_color(rgb(if *touch == Touch::Read { colors.muted } else { colors.amber })),
                    &project.relative(path).to_string_lossy(),
                    note,
                )
                .id(("context-file", i))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)))
                .when(*touch != Touch::Read, |s| {
                    let path = path.clone();
                    s.on_mouse_down(MouseButton::Right, cx.listener(move |s, e: &MouseDownEvent, window, cx| {
                        s.diff_menu(path.clone(), e.position, window, cx)
                    }))
                })
                .on_click(cx.listener(move |s, _, _, cx| s.open(target.clone(), cx))),
            );
        }
        if files.len() > FILES_SHOWN {
            file_rows = file_rows.child(label(colors, format!("{} more", files.len() - FILES_SHOWN)).px_3().py_1());
        }

        // Instruction files agents conventionally load, found on disk.
        let found = self.instructions.get(&project.path).map(Vec::as_slice).unwrap_or_default();
        let mut instruction_tokens = 0;
        let mut instructions = col();
        for (i, doc) in found.iter().enumerate() {
            let path = &doc.path;
            instruction_tokens += doc.tokens.unwrap_or(0);
            let shown = match project.path.as_deref().and_then(|root| path.strip_prefix(root).ok()) {
                Some(rel) => rel.to_string_lossy().into_owned(),
                None => tilde(path),
            };
            let path = path.clone();
            let detail = row().gap_1().child(label(colors, doc.scope))
                .when_some(doc.tokens, |s, n| s.child(label(colors, format!("· ~{}", tokens(n)))));
            instructions = instructions.child(
                item(colors, icon(Glyph::FileText).text_color(rgb(colors.muted)), &shown, detail)
                    .id(("instruction", i))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::File(path.clone()), cx))),
            );
        }
        // The project's prototyping canvases, to open on the board.
        let prototypes = self.prototypes.get(&project.path).cloned().unwrap_or_default();
        let mut prototype_rows = col();
        for (i, canvas) in prototypes.iter().enumerate() {
            let dir = canvas.dir.clone();
            prototype_rows = prototype_rows.child(
                item(
                    colors,
                    icon(match canvas.platform {
                        Some(crate::canvas::Platform::Web) => Glyph::Laptop,
                        _ => Glyph::Smartphone,
                    })
                    .text_color(rgb(colors.muted)),
                    &canvas.name,
                    label(colors, canvas.detail.clone()),
                )
                    .id(("prototype", i))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .on_click(cx.listener(move |s, _, window, cx| s.open_canvas(&dir, window, cx))),
            );
        }
        // Dev servers the thread's agent started and that are still listening.
        let servers = self.thread_servers.get(&thread.id).cloned().unwrap_or_default();
        let roots = project.roots();
        let mut server_rows = col();
        for (i, server) in servers.iter().enumerate() {
            let url = format!("http://localhost:{}", server.port);
            let group: SharedString = format!("server-{i}").into();
            let stopping = server.clone();
            server_rows = server_rows.child(
                item(
                    colors,
                    div().size(px(7.)).mx(px(3.)).rounded_full().bg(rgb(colors.green)),
                    &format!("localhost:{}", server.port),
                    row()
                        .gap_1()
                        .child(label(colors, format!("{} · {}", server.command, dev_servers::place(server, &roots))))
                        .child(
                            div().opacity(0.).group_hover(group.clone(), |s| s.opacity(1.)).child(
                                icon_button(("stop-server", i), Glyph::Stop, "Stop server")
                                    .xsmall()
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        cx.stop_propagation();
                                        s.stop_dev_server(&stopping, cx);
                                    })),
                            ),
                        ),
                )
                .id(("context-server", i))
                .group(group)
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)))
                .on_click(cx.listener(move |s, _, window, cx| {
                    s.open_browser(Some(url.clone()), window, cx);
                })),
            );
        }
        let folders = self.folders_section(cx);
        let estimate = super::context_details::Estimate::for_thread(thread);
        col()
            .pb_3()
            .children(folders)
            .when(thread.usage.is_some_and(|(_, size)| size > 0), |s| {
                s.child(col().px_3().pt_3().pb_2().child(meter))
            })
            .children(estimate.breakdown(colors, instruction_tokens, thread.usage.map(|(used, _)| used)))
            .children(estimate.activity(colors, thread, tool_calls))
            .when(!thread.plan.is_empty(), |s| {
                let total = thread.plan.len();
                let done = thread.plan.iter().filter(|(step, _)| *step == Step::Done).count();
                s.child(self.foldable("plan", section(colors, format!("Plan · {done} of {total} done"), None), plan, cx))
            })
            .when(!subagents.is_empty(), |s| {
                let title = if working > 0 { format!("Subagents · {working} working") } else { "Subagents".to_string() };
                s.child(self.foldable("subagents", section(colors, title, Some(subagents.len())), subagent_rows, cx))
            })
            .when(!servers.is_empty(), |s| s.child(self.foldable("servers", section(colors, "Servers", Some(servers.len())), server_rows, cx)))
            .when(!prototypes.is_empty(), |s| {
                s.child(self.foldable("prototypes", section(colors, "Prototypes", Some(prototypes.len())), prototype_rows, cx))
            })
            .when(!files.is_empty(), |s| s.child(self.foldable("files", section(colors, "Files", Some(files.len())), file_rows, cx)))
            .when(!found.is_empty(), |s| {
                let rows = col().child(label(colors, "Detected on disk; agents may load a subset.").px_3().py_1()).child(instructions);
                s.child(self.foldable("instructions", section(colors, "Instruction files", Some(found.len())), rows, cx))
            })
    }

    /// The rows under `dir`, walking into every open folder.
    fn tree_rows(&self, dir: &Path, depth: usize, out: &mut Vec<(usize, Entry)>) {
        for entry in self.listings.get(dir).into_iter().flatten() {
            out.push((depth, entry.clone()));
            if entry.dir && self.expanded.contains(&entry.path) {
                self.tree_rows(&entry.path, depth + 1, out);
            }
        }
    }

    /// The files and pages open in tabs, listed above the tree: a click shows
    /// one, and a close button comes up on the right under the pointer.
    fn open_tabs_list(&self, cx: &mut Context<Self>) -> Option<(usize, Div)> {
        let colors = palette(cx);
        // Files, and pages: the browser's and the prototypes'.
        let open_tabs: Vec<(usize, usize, TabKind)> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| matches!(t.kind, TabKind::File(_) | TabKind::Browser(_)))
            .map(|(i, t)| (i, t.id, t.kind.clone()))
            .collect();
        if open_tabs.is_empty() {
            return None;
        }
        let count = open_tabs.len();
        let mut list = col().py_1();
        for (index, id, kind) in open_tabs {
            let active = self.active == index;
            let group = SharedString::from(format!("open-tab-{id}"));
            // A file: its name, its folder after it, and its kind's icon. A page:
            // its title, then "Prototype" or where it is.
            let (name, detail, lead) = match &kind {
                TabKind::File(path) => {
                    let relative = self.relative(path);
                    let (name, dir) = split_path(&relative);
                    let (glyph, tint) = super::file_kind::file_kind(path);
                    (name.to_string(), dir.to_string(), icon(Icon::empty().path(glyph)).text_color(rgb(tint.color(colors))))
                }
                TabKind::Browser(page) => {
                    let browser = self.browsers.get(page).and_then(|b| b.as_ref().ok()).map(|b| b.read(cx));
                    let where_ = match browser {
                        Some(b) if b.canvas_platform.is_some() => "Prototype".to_string(),
                        Some(b) => b.url.split_once("://").map_or(b.url.as_str(), |(_, rest)| rest).trim_end_matches('/').to_string(),
                        None => String::new(),
                    };
                    let glyph = self.browser_glyph(*page, cx);
                    (self.browser_label(*page, cx).0, where_, icon(glyph).text_color(rgb(if active { colors.blue } else { colors.muted })))
                }
                _ => continue,
            };
            let detail = (!detail.is_empty()).then(|| (SharedString::from(detail), Hsla::from(rgb(colors.quiet))));
            list = list.child(
                row()
                    .id(("open-tab", id))
                    .group(group.clone())
                    .h(px(26.))
                    .mx_1()
                    .pl(px(8.))
                    .pr_1()
                    .gap(px(6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .map(|s| if active { s.bg(rgb(colors.selected)) } else { s.hover(|s| s.bg(rgb(colors.hover))) })
                    .child(lead)
                    .child(line_with_detail(name, detail, 18.).flex_1().min_w_0())
                    .child(
                        div().opacity(0.).group_hover(group, |s| s.opacity(1.)).child(
                            Button::new(("open-tab-close", id))
                                .icon(icon(IconName::Close))
                                .ghost()
                                .xsmall()
                                .tooltip("Close tab · ⌘ W")
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                                        s.close(i, cx);
                                    }
                                })),
                        ),
                    )
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |s, _, _, cx| {
                        if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                            s.close(i, cx);
                        }
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |s, e: &MouseDownEvent, window, cx| {
                        // The page under the row has a menu of its own.
                        cx.stop_propagation();
                        s.tab_menu(id, e.position, window, cx)
                    }))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                            s.active = i;
                            cx.notify();
                        }
                    })),
            );
        }
        Some((count, list))
    }


    fn files_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let roots = self.current_project().roots();
        if roots.is_empty() {
            return empty(colors, Glyph::Files, "No folder", "Chats aren't tied to a project. Add one from the rail to browse its files.").h(px(220.));
        }
        let open = match &self.tabs[self.active].kind {
            TabKind::File(path) => Some(path.clone()),
            _ => None,
        };
        // Git's view of every folder in the project, by absolute path. Files the
        // agent edited outside any repository count as modified.
        let mut changed: HashMap<PathBuf, u8> = HashMap::new();
        let mut repos: Vec<&Path> = Vec::new();
        for root in &roots {
            if let Some(Ok(snapshot)) = self.git_snapshots.get(root) {
                repos.push(root);
                repos.push(&snapshot.root);
                for e in &snapshot.entries {
                    let status = if e.unstaged() { e.status(false) } else { e.status(true) };
                    changed.insert(snapshot.root.join(&e.path), status);
                }
            }
        }
        // Inside a repository git has the final word: a committed file is clean
        // even though the thread's agent touched it.
        if let Some(thread) = self.current_thread() {
            for change in thread.changes() {
                if repos.iter().any(|r| change.path.starts_with(r)) {
                    continue;
                }
                changed.entry(change.path).or_insert(if change.old.is_none() { b'A' } else { b'M' });
            }
        }
        // A folder shows the weightiest change anywhere beneath it.
        let inside = |folder: &Path| {
            changed.iter().filter(|(p, _)| p.starts_with(folder) && p.as_path() != folder).map(|(_, s)| *s).max_by_key(|s| (weight(*s), *s))
        };
        let mut rows = Vec::new();
        if let [root] = roots.as_slice() {
            self.tree_rows(root, 0, &mut rows);
        } else {
            // Several folders: each is a top-level folder of its own.
            for root in &roots {
                let name = crate::model::folder_name(root);
                rows.push((0, Entry { name: name.into(), path: root.clone(), dir: true, ignored: false }));
                if self.expanded.contains(root) {
                    self.tree_rows(root, 1, &mut rows);
                }
            }
        }
        // Where dragged files would land: that folder and all shown inside it
        // light up. The whole page, when it's the project's only folder.
        let single = match roots.as_slice() {
            [root] => Some(root.clone()),
            _ => None,
        };
        let landing = self.file_drop.as_ref().filter(|_| cx.has_active_drag()).map(|d| d.target.clone());
        let whole = landing.is_some() && landing == single;
        let mut list = col().py_1();
        for (i, (depth, entry)) in rows.into_iter().enumerate() {
            let expanded = self.expanded.contains(&entry.path);
            let active = open.as_ref() == Some(&entry.path);
            let selected = self.file_selected.as_ref() == Some(&entry.path);
            let lit = !whole && landing.as_ref().is_some_and(|d| entry.path.starts_with(d));
            let pinned = !entry.dir && self.file_pinned(&entry.path);
            let status = if entry.dir { inside(&entry.path) } else { changed.get(&entry.path).copied() };
            let mark = status.map(|s| change_mark(colors, s));
            let (path, dir) = (entry.path.clone(), entry.dir);
            list = list.child(
                row()
                    .id(("node", i))
                    .debug_selector({
                        let name = entry.name.clone();
                        move || format!("file-row:{name}")
                    })
                    .h(px(26.))
                    .mx_1()
                    .pl(px(8. + depth as f32 * 14.))
                    .pr_2()
                    .gap(px(6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(active, |s| s.bg(rgb(colors.selected)))
                    .when(!active && landing.is_none(), |s| s.hover(|s| s.bg(rgb(colors.hover))))
                    // The row ⌘ ⌫ would act on.
                    .when(selected && !active && landing.is_none(), |s| s.bg(rgb(colors.hover)))
                    // Lit rows join up into one block.
                    .when(lit && !active, |s| s.bg(rgb(colors.blue_tint)).rounded_none())
                    // What git ignores fades back, unless it's the file open.
                    .when(entry.ignored && !active, |s| s.opacity(0.45))
                    .child(if dir {
                        icon(if expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                            .size(px(12.))
                            .text_color(rgb(colors.quiet))
                            .into_any_element()
                    } else {
                        div().w(px(12.)).flex_shrink_0().into_any_element()
                    })
                    .child(if dir {
                        icon(if expanded { IconName::FolderOpen } else { IconName::Folder }).text_color(rgb(colors.muted))
                    } else {
                        let (glyph, tint) = super::file_kind::file_kind(&entry.path);
                        icon(Icon::empty().path(glyph)).text_color(rgb(tint.color(colors)))
                    })
                    .child(one_line(entry.name.clone(), 18.).flex_1().min_w_0().when_some(mark, |s, (_, hue)| s.text_color(rgb(hue))))
                    // Its tab is pinned beside the chat.
                    .when(pinned, |s| s.child(icon(Glyph::Pin).size(px(11.)).flex_shrink_0().text_color(rgb(colors.quiet))))
                    .when_some(mark, |s, (letter, hue)| {
                        s.child(if dir {
                            // Folders get a dot: the letters are for the files inside.
                            div().size(px(6.)).mr(px(3.)).flex_shrink_0().rounded_full().bg(rgb(hue)).into_any_element()
                        } else {
                            div()
                                .w(px(12.))
                                .flex_shrink_0()
                                .text_center()
                                .mono_font()
                                .text_size(px(crate::theme::scaled_mono(11.)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(hue))
                                .child(letter.to_string())
                                .into_any_element()
                        })
                    })
                    .on_mouse_down(MouseButton::Right, {
                        let path = path.clone();
                        cx.listener(move |s, e: &MouseDownEvent, window, cx| {
                            // The page under the row has a menu of its own.
                            cx.stop_propagation();
                            s.file_selected = Some(path.clone());
                            s.file_menu(path.clone(), dir, e.position, window, cx)
                        })
                    })
                    // A row drags to another folder; a project's folder stays put.
                    .when(!roots.contains(&path), |s| {
                        let dragged = super::file_ops::DraggedFile { path: path.clone(), name: entry.name.clone(), dir };
                        // Dragged as macOS drags files: into a folder here, a window, Finder, or any app.
                        let weak = cx.weak_entity();
                        s.on_drag(dragged, move |d, _, window, cx| {
                            let _ = weak.update(cx, |s, cx| s.start_native_drag(vec![d.path.clone()], None, true, window, cx));
                            cx.new(|_| super::detached::Dragged)
                        })
                    })
                    // Dragged over a folder, files go in; over a file, beside it.
                    .on_drag_move::<ExternalPaths>(over_row(&self.file_drop_probe, &path, dir))
                    .on_drag_move::<super::file_ops::DraggedFile>(over_row(&self.file_drop_probe, &path, dir))
                    .on_click(cx.listener(move |s, event: &ClickEvent, _, cx| {
                        s.file_selected = Some(path.clone());
                        if dir {
                            s.toggle_folder(&path, cx)
                        } else {
                            let preview = s.settings.preview_tabs.unwrap_or(true) && event.click_count() == 1;
                            s.open_tab(TabKind::File(path.clone()), preview, cx);
                        }
                    })),
            );
        }
        let weak = cx.weak_entity();
        // Off the rows, new files go in the project's first folder.
        let top = roots.first().cloned();
        list.min_h_full()
            // A click here takes the keys, for ⌘ ⌫.
            .track_focus(&self.files_focus)
            .when(whole, |s| s.bg(rgb(colors.blue_tint)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |s, e: &MouseDownEvent, window, cx| {
                if let Some(top) = top.clone() {
                    s.files_menu(top, e.position, window, cx);
                }
            }))
            .on_drag_move::<ExternalPaths>(over_page(&self.file_drop_probe, &single, &weak))
            .on_drag_move::<super::file_ops::DraggedFile>(over_page(&self.file_drop_probe, &single, &weak))
            .on_drop(cx.listener(|s, paths: &ExternalPaths, window, cx| {
                if let Some(drop) = s.file_drop.take() {
                    s.drop_files(paths.paths().to_vec(), drop.target, window, cx);
                }
                cx.notify();
            }))
            .on_drop(cx.listener(|s, dragged: &super::file_ops::DraggedFile, window, cx| {
                if let Some(drop) = s.file_drop.take() {
                    s.move_file(dragged.path.clone(), drop.target, window, cx);
                }
                cx.notify();
            }))
    }

    pub(super) fn with_right_sidebar(&self, center: Div, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let visible = self.side_motion.frame(window);
        let settled = self.side_motion.finished();
        if settled && !self.side_open {
            return center.into_any_element();
        }
        // The center absorbs changes in workspace width. The right sidebar
        // changes width only when dragged or while running its own animation.
        let width = self.side_width;
        let visible_width = width * visible;
        ui::row()
            .size_full()
            .child(div().flex_1().min_w_0().h_full().child(center))
            .child(
                div().id("right-sidebar").debug_selector(|| "right-sidebar".into())
                    .relative().w(visible_width).h_full().flex_none()
                    .when(!settled, |s| s.overflow_hidden())
                    .child(
                        div().absolute().right(visible_width - width).top_0().w(width).h_full()
                            .child(self.side_view(window, cx)),
                    )
                    .when(settled, |s| {
                        s.on_drag_move(cx.listener(|s, e: &DragMoveEvent<RightSidebarEdge>, _, cx| {
                            s.side_width = (e.bounds.right() - e.event.position.x).clamp(px(240.), px(480.));
                            cx.notify();
                        }))
                        .child(
                            div().id("right-sidebar-edge").debug_selector(|| "right-sidebar-edge".into())
                                .absolute().left(px(-3.)).top_0().w(px(6.)).h_full()
                                .cursor_col_resize()
                                .on_drag(RightSidebarEdge, |_, _, _, cx| cx.new(|_| EmptyView)),
                        )
                    }),
            )
            .into_any_element()
    }

    fn side_view(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let has_changes = self.git_snapshot().is_some_and(|s| !s.entries.is_empty());
        let mut strip = row().h(px(BAR)).flex_shrink_0().bg(colors.shell_bg());
        for (i, side) in Side::ALL.into_iter().enumerate() {
            let active = self.side == side;
            let tip = format!("{} · {}", side.title(), chat_core::platform::keys(&format!("secondary-{}", i + 1)));
            strip = strip.child(
                row()
                    .id(("side-tab", i))
                    .debug_selector(move || format!("side-tab-{}", side.title()))
                    .relative()
                    .w(px(32.))
                    .flex_shrink_0()
                    .h_full()
                    .justify_center()
                    .border_r_1()
                    .border_color(rgb(colors.border))
                    .cursor_pointer()
                    .map(|s| {
                        if active {
                            s.bg(rgb(colors.background)).text_color(rgb(colors.blue))
                        } else {
                            s.border_b_1().text_color(rgb(colors.muted)).hover(|s| s.text_color(rgb(colors.text)))
                        }
                    })
                    .child(icon(side_glyph(side)))
                    .when(side == Side::Changes && has_changes, |s| {
                        // The repository has staged or unstaged changes.
                        s.child(div().absolute().top(px(8.)).right(px(9.)).size(px(5.)).rounded_full().bg(rgb(colors.amber)))
                    })
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.side = side;
                        cx.notify();
                    })),
            );
        }
        strip = strip.child(
            row()
                .flex_1()
                .min_w_0()
                .h_full()
                .px_2()
                .border_b_1()
                .border_color(rgb(colors.border))
                .child(label(colors, self.side.title()).flex_1().truncate())
                .when(self.side == Side::Servers && self.current_project().path.is_some(), |s| {
                    s.child(icon_button("refresh-project-servers", Glyph::RotateCcw, "Refresh server commands")
                        .on_click(cx.listener(|s, _, _, cx| s.refresh_project_servers(cx))))
                })
                .when(self.side == Side::Files && !self.current_project().roots().is_empty(), |s| {
                    s.child(
                        icon_button("new-file", IconName::Plus, "New file")
                            .debug_selector(|| "new-file".into())
                            .on_click(cx.listener(|s, _, window, cx| s.new_file_here(window, cx))),
                    )
                    .child(
                        icon_button("find-in-files", IconName::Search, chat_core::text!("Go to file · {}", keys("secondary-shift-o")))
                            .on_click(cx.listener(|s, _, window, cx| s.open_file_find(window, cx))),
                    )
                }),
        );
        if self.side == Side::Changes {
            return col()
                .size_full()
                .bg(colors.shell_bg())
                .border_l_1()
                .border_color(rgb(colors.border))
                .child(strip)
                .child(self.changes_page(cx))
                .into_any_element();
        }
        let finding = self.side == Side::Files && self.file_find_open;
        // With something typed in the search box, the files it matches take the
        // tree's place, in a list of their own so the pick can scroll into view.
        let body = if finding && !self.file_find.read(cx).value().trim().is_empty() {
            self.file_results(cx)
        } else {
            let page = match self.side {
                Side::Context => self.context_page(cx),
                Side::Changes => self.changes_page(cx),
                Side::Files => self.files_page(cx),
                Side::Integrations => self.integrations_page(cx),
                Side::Servers => self.project_servers_view(window, cx),
            };
            let tree = div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(div().id("side-page").size_full().overflow_y_scroll().map(own_axis).track_scroll(&self.side_scroll).child(page))
                .vertical_scrollbar(&self.side_scroll);
            // Files open in tabs sit above the tree, scrolling on their own;
            // the divider between the two sets how tall the list is.
            match (self.side, self.side == Side::Files && !self.current_project().roots().is_empty()) {
                (Side::Files, true) => match self.open_tabs_list(cx) {
                    Some((count, list)) => {
                        use gpui_component::resizable::{resizable_panel, v_resizable};
                        let open = col()
                            .size_full()
                            .child(section(colors, "Open", Some(count)).flex_shrink_0())
                            .child(
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .child(div().id("open-tabs").size_full().overflow_y_scroll().map(own_axis).track_scroll(&self.open_tabs_scroll).child(list))
                                    .vertical_scrollbar(&self.open_tabs_scroll),
                            );
                        let project = col().size_full().child(section(colors, "Project", None).flex_shrink_0()).child(tree);
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(
                                v_resizable("files-split")
                                    .child(resizable_panel().size(px(160.)).size_range(px(56.)..Pixels::MAX).child(open))
                                    .child(resizable_panel().size_range(px(120.)..Pixels::MAX).child(project)),
                            )
                            .into_any_element()
                    }
                    None => tree.into_any_element(),
                },
                _ => tree.into_any_element(),
            }
        };
        col()
            .size_full()
            .bg(colors.shell_bg())
            .border_l_1()
            .border_color(rgb(colors.border))
            .child(strip)
            .when(finding, |s| s.child(self.file_find_box(colors, cx)))
            .child(body)
            .into_any_element()
    }
}

/// What a drag over the Files page says to its probe.
type FileProbe = Rc<RefCell<Option<(PathBuf, Option<PathBuf>)>>>;

/// A drag of `T` over a row of the Files page: where it would land.
fn over_row<T: 'static>(probe: &FileProbe, path: &Path, dir: bool) -> impl Fn(&DragMoveEvent<T>, &mut Window, &mut App) + 'static {
    let probe = probe.clone();
    let into = if dir { path.to_path_buf() } else { path.parent().map(Path::to_path_buf).unwrap_or_default() };
    let over = dir.then(|| path.to_path_buf());
    move |e, _, _| {
        if e.bounds.contains(&e.event.position) {
            *probe.borrow_mut() = Some((into.clone(), over.clone()));
        }
    }
}

/// A drag of `T` over the Files page itself, heard before its rows: off the
/// rows means the project's folder, when it has just one, and off the page
/// nowhere. The rows say more, then it's all taken up at once.
fn over_page<T: 'static>(probe: &FileProbe, single: &Option<PathBuf>, weak: &WeakEntity<Workspace>) -> impl Fn(&DragMoveEvent<T>, &mut Window, &mut App) + 'static {
    let (probe, single, weak) = (probe.clone(), single.clone(), weak.clone());
    move |e, _, cx| {
        *probe.borrow_mut() = single.clone().filter(|_| e.bounds.contains(&e.event.position)).map(|root| (root, None));
        let weak = weak.clone();
        cx.defer(move |cx| {
            let _ = weak.update(cx, |s, cx| s.take_file_drop_probe(cx));
        });
    }
}

/// Mixes two `0xRRGGBB` colors, `t` of the way from `from` to `to`.
pub(super) fn blend(from: u32, to: u32, t: f32) -> u32 {
    let t = t.clamp(0., 1.);
    let channel = |shift: u32| {
        let a = ((from >> shift) & 0xff) as f32;
        let b = ((to >> shift) & 0xff) as f32;
        ((a + (b - a) * t).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// Whether an MCP server is one of claude.ai's own connectors, which come
/// with the account rather than the project: "claude.ai Gmail" and the like.
fn builtin_server(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    ["claude.ai ", "claude_ai_", "claude.ai:"].iter().any(|prefix| name.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::builtin_server;

    #[test]
    fn claude_ai_connectors_are_builtin() {
        assert!(builtin_server("claude.ai Gmail"));
        assert!(builtin_server("claude.ai Claude Docs"));
        assert!(builtin_server("claude_ai_Meetings"));
        assert!(!builtin_server("Neon"));
        assert!(!builtin_server("chat"));
        assert!(!builtin_server("claude.ai"));
        assert!(!builtin_server("plugin:paper-desktop:paper"));
    }
}
