//! Settings → MCP: the MCP servers OpenAI threads can use, where each was
//! configured, whether it is running and what it offers; with what can be
//! done about each: approve a project's own, turn one off or on, start it
//! again, and add or remove Chat's own.
use super::ui::*;
use super::*;
use crate::mcp::{
    self, State,
    config::{Own, Source, Transport},
};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
};

/// A command line or a URL as a server's transport.
fn transport(target: &str) -> Option<Transport> {
    let target = target.trim();
    if target.starts_with("http://") || target.starts_with("https://") {
        return Some(Transport::Http { url: target.to_string(), headers: Default::default() });
    }
    let words = crate::native_tools::shell::scan(target).ok()?.into_iter().next()?.words;
    let (command, args) = words.split_first()?;
    Some(Transport::Stdio { command: command.clone(), args: args.to_vec(), env: Default::default() })
}

impl Workspace {
    /// Redraw whenever a server starts, fails or changes what it offers.
    pub(super) fn watch_mcp(&mut self, cx: &mut Context<Self>) {
        let mut changes = mcp::registry().watch();
        cx.spawn(async move |this, cx| {
            while changes.next().await.is_some() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// The project on show's main folder, which servers are found for and run in.
    pub(super) fn mcp_project(&self) -> Option<PathBuf> {
        self.projects.get(self.project).and_then(|p| p.path.clone()).and_then(|p| std::fs::canonicalize(&p).ok().or(Some(p)))
    }

    pub(super) fn change_mcp(&mut self, change: impl FnOnce(&mut Own), cx: &mut Context<Self>) {
        let mut own = Own::load();
        change(&mut own);
        if let Err(e) = own.save() {
            eprintln!("chat: couldn't save the MCP settings: {e}");
        }
        cx.notify();
    }

    fn add_mcp_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.mcp_name.read(cx).value().trim().to_string();
        let Some(transport) = transport(&self.mcp_target.read(cx).value()) else { return };
        if name.is_empty() {
            return;
        }
        self.change_mcp(|own| {
            own.servers.insert(name, transport);
        }, cx);
        self.mcp_name.update(cx, |input, cx| input.set_value("", window, cx));
        self.mcp_target.update(cx, |input, cx| input.set_value("", window, cx));
        mcp::start(self.mcp_project().as_deref());
    }

    pub(super) fn mcp_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let small = px(crate::theme::scaled_ui(12.5));
        let project = self.mcp_project();
        let servers = mcp::statuses(project.as_deref());
        let heading = |text: String| {
            div().pt_6().pb_1().mono_font().text_size(px(crate::theme::mono_size())).text_color(rgb(colors.muted)).border_b_1().border_color(rgb(colors.row_border)).child(text)
        };
        let mut page = col().w_full().text_size(small).child(
            div().pt_2().line_height(relative(1.5)).text_color(rgb(colors.muted)).child(
                "The MCP servers OpenAI threads can use: Chat's own, and the ones you set up for Claude Code and OpenCode. A server starts when a thread \\
                 in the project first works, runs in the project's folder, and stops when Chat quits. Its tools go through your permission rules by \\
                 the name `<server>_<tool>`. Servers in a repository's own .mcp.json start only once you approve them for that project.",
            ),
        );
        let any_stopped = servers.iter().any(|(spec, running)| spec.usable() && running.is_none());
        page = page.child(
            row().pt_4().child(div().flex_1()).when(any_stopped, |s| {
                s.child(Button::new("mcp-start-all").label("Start servers").outline().small().on_click(cx.listener(|s, _, _, cx| {
                    mcp::start(s.mcp_project().as_deref());
                    cx.notify();
                })))
            }),
        );
        page = page.child(heading(match &project {
            Some(path) => format!("Servers for {}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            None => "Servers (open a project to see its own)".into(),
        }));
        if servers.is_empty() {
            page = page.child(div().pt_3().text_color(rgb(colors.quiet)).child("None configured yet. Add one below, or in Claude Code or OpenCode."));
        }
        for (i, (spec, running)) in servers.into_iter().enumerate() {
            let key = spec.key();
            let (status, trouble) = match (&running, spec.hidden_by, spec.needs_approval, spec.disabled) {
                (_, Some(by), _, _) => (format!("Hidden: {} names a server the same", by.name()), false),
                (_, _, true, _) => ("Needs your approval to run in this project".to_string(), false),
                (_, _, _, true) => ("Off".to_string(), false),
                (None, ..) => ("Not started".to_string(), false),
                (Some(server), ..) => match server.state() {
                    State::Starting => ("Starting…".to_string(), false),
                    State::Ready { tools, resources, .. } => {
                        (format!("Running · {} tool{}{}", tools.len(), if tools.len() == 1 { "" } else { "s" }, if resources { " · resources" } else { "" }), false)
                    }
                    State::Failed(why) => (format!("Failed: {why}"), true),
                },
            };
            let mut actions = row().flex_shrink_0().gap_1();
            if spec.needs_approval && spec.hidden_by.is_none()
                && let Some(project) = project.clone()
            {
                let name = spec.name.clone();
                actions = actions.child(
                    Button::new(("mcp-approve", i))
                        .label("Approve")
                        .primary()
                        .small()
                        .tooltip("Let this repository's server run in this project")
                        .on_click(cx.listener(move |s, _, _, cx| {
                            let approval = Own::approval(&project, &name);
                            s.change_mcp(|own| own.approved.push(approval), cx);
                            mcp::start(Some(&project));
                        })),
                );
            }
            if let Some(server) = running.clone().filter(|_| spec.usable()) {
                actions = actions.child(Button::new(("mcp-restart", i)).label("Restart").ghost().small().on_click(cx.listener(move |_, _, _, cx| {
                    mcp::registry().restart(&server);
                    cx.notify();
                })));
            }
            if spec.hidden_by.is_none() && !spec.needs_approval {
                let (off, key) = (spec.disabled, key.clone());
                actions = actions.child(Button::new(("mcp-toggle", i)).label(if off { "Turn on" } else { "Turn off" }).ghost().small().on_click(cx.listener(
                    move |s, _, _, cx| {
                        let key = key.clone();
                        s.change_mcp(|own| {
                            if off {
                                own.disabled.retain(|k| *k != key);
                            } else if !own.disabled.contains(&key) {
                                own.disabled.push(key);
                            }
                        }, cx);
                        mcp::start(s.mcp_project().as_deref());
                    },
                )));
            }
            if spec.source == Source::Chat {
                let name = spec.name.clone();
                actions = actions.child(Button::new(("mcp-remove", i)).label("Remove").ghost().small().on_click(cx.listener(move |s, _, _, cx| {
                    let name = name.clone();
                    s.change_mcp(|own| {
                        own.servers.remove(&name);
                    }, cx);
                })));
            }
            let name = spec.name.clone();
            page = page.child(
                row()
                    .debug_selector(move || format!("mcp-server-{name}"))
                    .w_full()
                    .items_start()
                    .gap_3()
                    .py(px(10.))
                    .border_b_1()
                    .border_color(rgb(colors.row_border))
                    .child(icon(crate::icons::Glyph::Plug).size(px(14.)).mt(px(2.)).text_color(rgb(if spec.usable() { colors.text } else { colors.quiet })))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(row().gap_2().child(div().font_weight(FontWeight::MEDIUM).child(spec.name.clone())).child(
                                div().text_color(rgb(colors.quiet)).text_size(px(crate::theme::scaled_ui(11.5))).child(spec.source.name()),
                            ))
                            .child(div().truncate().mono_font().text_size(px(crate::theme::mono_size())).text_color(rgb(colors.muted)).child(spec.transport.summary()))
                            .child(div().line_height(relative(1.4)).text_color(rgb(if trouble { colors.red } else { colors.muted })).child(status)),
                    )
                    .child(actions),
            );
        }
        let can_add = !self.mcp_name.read(cx).value().trim().is_empty() && transport(&self.mcp_target.read(cx).value()).is_some();
        page.child(heading("Add a server to Chat".into())).child(
            row()
                .w_full()
                .pt_3()
                .gap_2()
                .child(div().w(px(140.)).child(gpui_component::input::Input::new(&self.mcp_name).small()))
                .child(gpui_component::input::Input::new(&self.mcp_target).small().flex_1())
                .child(Button::new("mcp-add").label("Add").primary().small().disabled(!can_add).on_click(cx.listener(|s, _, window, cx| s.add_mcp_server(window, cx)))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::transport;
    use crate::mcp::config::Transport;

    #[test]
    fn a_server_is_added_by_its_command_line_or_its_url() {
        assert_eq!(
            transport("npx -y '@modelcontextprotocol/server-memory'"),
            Some(Transport::Stdio { command: "npx".into(), args: vec!["-y".into(), "@modelcontextprotocol/server-memory".into()], env: Default::default() })
        );
        assert_eq!(transport(" https://mcp.example.com/mcp "), Some(Transport::Http { url: "https://mcp.example.com/mcp".into(), headers: Default::default() }));
        assert_eq!(transport("   "), None);
    }
}
