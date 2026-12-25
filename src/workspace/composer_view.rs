//! The composer under the transcript, with its pickers, and what goes into
//! it: dropped and pasted files, and mention chips.
use super::ui::*;
use super::*;
use super::chat::{CHAT_DROP, COLUMN};
use crate::{icons::Glyph, menu::{Entry, Item}};
use crate::settings::KnownModels;
use gpui_component::{IconName, tooltip::Tooltip};

/// Chips for dropped or pasted paths, a space after each. A path `keep` copies
/// (see `agent::keep_dropped_image`) is a chip for the copy under its own name,
/// sent whole as pasted images are, since only that attaches it as an image.
fn dropped_paths(paths: &[PathBuf], root: Option<&Path>, keep: impl Fn(&Path) -> Option<PathBuf>) -> super::composer::Draft {
    let mut draft = super::composer::Draft::default();
    for path in paths {
        draft.push_chip(match keep(path) {
            Some(copy) => FileMention {
                label: path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned(),
                ..super::mentions::path_mention(&copy, None)
            },
            None => super::mentions::path_mention(path, root),
        });
        draft.push_text(" ");
    }
    draft
}

/// What a mention becomes when the composer's text leaves it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mentions {
    /// Its name, as in a thread's title.
    Names,
    /// Its path, so the agent knows where the file is.
    Paths,
    /// A chip link the transcript draws as it looked in the composer.
    Chips,
}

/// Backslash-escape what Markdown would otherwise read as syntax.
fn escape_markdown(text: &str) -> String {
    text.chars().fold(String::new(), |mut out, c| {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>') {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

/// The composer's text with each chip written out as `mode` says.
pub(super) fn replace_file_mentions(draft: &super::composer::Draft, mode: Mentions) -> String {
    draft.render(|mention| match mode {
        Mentions::Names => mention.label.clone(),
        Mentions::Paths => mention.sent.clone(),
        Mentions::Chips => format!(
            "[{}](<chip:{}|{}>)",
            escape_markdown(&mention.label),
            chat_widgets::mention::chip_icon(&mention.icon, mention.image.as_deref()),
            mention.reference.replace(['<', '>', '\n'], "")
        ),
    })
}

/// A compact button in the composer toolbar.
pub(super) fn option(colors: Palette, id: &'static str, open: bool) -> Stateful<Div> {
    row()
        .id(id)
        .debug_selector(move || id.into())
        .h(px(24.))
        .px(px(7.))
        .gap(px(5.))
        .rounded_full()
        .text_size(px(crate::theme::scaled_ui(11.5)))
        .text_color(rgb(if open { colors.text } else { colors.muted }))
        .cursor_pointer()
        .when(open, |s| s.bg(rgb(colors.hover)))
        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
        .active(|s| s.opacity(0.85))
}

/// A menu of everything a session setting can be, the current value checked.
/// Descriptions are left out where the names say enough, as for models.
pub(super) fn choices(setting: &Setting, weak: WeakEntity<Workspace>, describe: bool) -> Vec<Entry> {
    let mut entries = vec![Entry::Label(setting.name.clone().into())];
    for choice in &setting.choices {
        let (weak, id, value) = (weak.clone(), setting.id.clone(), choice.id.clone());
        let mut item = Item::new(choice.name.clone()).checked(choice.id == setting.current).on_click(move |_, cx| {
            let _ = weak.update(cx, |s, cx| s.set_setting(id.clone(), value.clone(), cx));
        });
        if describe && let Some(detail) = &choice.detail {
            item = item.description(detail.clone());
        }
        entries.push(Entry::Item(item));
    }
    entries
}

impl Workspace {
    /// An agent's models: live from a thread of it, else as it last offered
    /// them, else, for OpenAI, the signed-in account's catalog.
    fn agent_models(&self, agent: usize) -> Option<KnownModels> {
        let of = |t: &Thread| {
            t.settings.iter().find(|s| s.role == Role::Model).map(|m| KnownModels {
                setting: m.id.clone(),
                models: m.choices.iter().map(|c| (c.id.clone(), c.name.clone())).collect(),
            })
        };
        let spec = self.settings.agents.get(agent)?;
        let catalog = || {
            let profile = self.chatgpt.active_profile().filter(|p| p.usable())?;
            let models = self.chatgpt.cached_models(&profile.id)?;
            Some(KnownModels { setting: "model".into(), models: models.iter().map(|m| (m.slug.clone(), m.name.clone())).collect() })
        };
        self.current_thread()
            .filter(|t| t.agent == agent)
            .and_then(of)
            .or_else(|| self.projects.iter().flat_map(|p| &p.threads).filter(|t| t.agent == agent).find_map(of))
            .or_else(|| self.settings.known_models.get(&spec.name).cloned())
            .or_else(|| spec.is_chatgpt().then(catalog).flatten())
            .filter(|known| !known.models.is_empty())
    }

    /// The model picker: favorites first, then each provider that is on (and
    /// the thread's own, on or not) with its models. Picking another
    /// provider's model moves the thread to it; one that has started is
    /// handed off, as the agent picker used to.
    pub(super) fn model_menu(&self, weak: WeakEntity<Workspace>) -> Vec<Entry> {
        let Some(thread) = self.current_thread() else { return Vec::new() };
        let (current, busy, started) = (thread.agent, thread.is_active(), !thread.blocks.is_empty());
        let picked = thread.settings.iter().find(|s| s.role == Role::Model).map(|s| s.current.clone());
        let groups: Vec<(usize, Option<KnownModels>)> = (0..self.settings.agents.len())
            .filter(|&i| i == current || self.settings.agent_enabled(&self.settings.agents[i]))
            .map(|i| (i, self.agent_models(i)))
            .collect();
        let item = |agent: usize, setting: &str, id: &str, name: &str| {
            let spec = &self.settings.agents[agent];
            let favorite = self.settings.is_agent_model_favorite(spec, id);
            let label = name.strip_suffix(" (default)").unwrap_or(name).to_owned();
            let pick = (weak.clone(), Some((setting.to_owned(), id.to_owned())));
            let star = (weak.clone(), id.to_owned());
            Item::new(label)
                .checked(agent == current && picked.as_deref() == Some(id))
                .disabled(busy && agent != current)
                .accessory(Glyph::Star, Glyph::StarFilled, favorite, if favorite { "Remove from favorites" } else { "Add to favorites" }, move |_, cx| {
                    let _ = star.0.update(cx, |s, cx| {
                        let spec = s.settings.agents[agent].clone();
                        s.settings.toggle_agent_model_favorite(&spec, &star.1);
                        let _ = s.settings.save();
                        cx.notify();
                    });
                })
                .on_click(move |_, cx| {
                    let _ = pick.0.update(cx, |s, cx| s.pick_model(agent, pick.1.clone(), cx));
                })
        };
        let mut entries = Vec::new();
        let favorites: Vec<Entry> = groups
            .iter()
            .filter_map(|(agent, known)| Some((*agent, known.as_ref()?)))
            .flat_map(|(agent, known)| {
                let spec = &self.settings.agents[agent];
                known
                    .models
                    .iter()
                    .filter(|(id, _)| self.settings.is_agent_model_favorite(spec, id))
                    .map(move |(id, name)| Entry::Item(item(agent, &known.setting, id, name).icon(super::chrome::agent_glyph(Some(spec)))))
                    .collect::<Vec<_>>()
            })
            .collect();
        if !favorites.is_empty() {
            entries.push(Entry::Label("Favorites".into()));
            entries.extend(favorites);
        }
        for (agent, known) in &groups {
            let spec = &self.settings.agents[*agent];
            // A started thread moving to another provider goes on in a new session there.
            let label = if started && *agent != current { format!("{} · hands off", spec.name) } else { spec.name.clone() };
            entries.push(Entry::Label(label.into()));
            match known {
                Some(known) => entries.extend(known.models.iter().map(|(id, name)| Entry::Item(item(*agent, &known.setting, id, name)))),
                // Never connected: its models are listed once it has been, and until then it starts on its own default.
                None => {
                    let (weak, agent) = (weak.clone(), *agent);
                    entries.push(Entry::Item(
                        Item::new(format!("{} default", spec.name))
                            .description("Its models are listed here once it has connected.")
                            .checked(agent == current && picked.is_none())
                            .disabled(busy && agent != current)
                            .on_click(move |_, cx| {
                                let _ = weak.update(cx, |s, cx| s.pick_model(agent, None, cx));
                            }),
                    ));
                }
            }
        }
        entries
    }

    fn pick_attachments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.current_thread() else { return };
        let id = thread.id;
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("Attach to message".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else { return };
            let _ = this.update_in(cx, |s, window, cx| {
                if s.active == 0 && s.current_thread().is_some_and(|thread| thread.id == id) {
                    s.insert_dropped_paths(&paths, window, cx);
                }
            });
        })
        .detach();
    }

    /// Dropped or pasted files and folders, as chips at the caret.
    pub(super) fn insert_dropped_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let root = self.current_project().path.as_deref();
        let draft = dropped_paths(paths, root, crate::agent::keep_dropped_image);
        self.composer.update(cx, |input, cx| {
            if !draft.is_empty() {
                input.insert_content(draft, cx);
            }
            input.focus(window, cx);
        });
    }

    /// Files copied in Finder go into the message as chips, as if dropped. An
    /// image on the clipboard goes in as a chip for a copy of it in the images
    /// folder, unless the text beside it is what was meant.
    fn paste_image(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let files = crate::pasteboard::files();
        if !files.is_empty() {
            self.insert_dropped_paths(&files, window, cx);
            return true;
        }
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        if text.as_deref().is_some_and(crate::pasteboard::prefers_text) {
            return false;
        }
        let Some(path) = crate::pasteboard::image(cx).and_then(|(bytes, ext)| crate::agent::store_image(&bytes, ext)) else {
            return false;
        };
        let added = FileMention {
            image: Some(path.clone()),
            ..super::mentions::mention("Pasted image", super::mentions::sent_path(&path, None), super::mentions::icon_path(&path, false))
        };
        self.insert_mention(added, window, cx);
        true
    }

    /// Put a snippet's chip at the composer's caret, on the chat tab.
    pub(super) fn insert_mention(&mut self, added: FileMention, window: &mut Window, cx: &mut Context<Self>) {
        self.place_mention(added, window, cx);
        self.active = 0;
        self.composer.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Put a chip at the composer's caret, staying on the tab that's showing.
    pub(super) fn place_mention(&mut self, added: FileMention, _: &mut Window, cx: &mut Context<Self>) {
        let mut draft = super::composer::Draft::chip(added);
        draft.push_text(" ");
        self.composer.update(cx, |input, cx| input.insert_content(draft, cx));
        cx.notify();
    }

    fn composer_project_shelf(&self, colors: Palette) -> Option<Div> {
        let project = self.current_project();
        project.path.as_ref()?;
        let branch = self.git_snapshot().map(|snapshot| snapshot.branch.as_str()).filter(|branch| !branch.is_empty());

        Some(
            row()
                .mx(px(14.))
                .h(px(28.))
                .px(px(12.))
                .gap(px(10.))
                .rounded_t(px(11.))
                .bg(rgb(colors.chrome))
                .border_t_1()
                .border_l_1()
                .border_r_1()
                .border_color(rgb(colors.row_border))
                .text_size(px(crate::theme::scaled_ui(11.5)))
                .text_color(rgb(colors.muted))
                .debug_selector(|| "composer-project-shelf".into())
                .when_some(branch, |s, branch| {
                    s.child(
                        row()
                            .min_w_0()
                            .max_w(px(196.))
                            .gap(px(5.))
                            .child(icon(Glyph::Branch).size(px(12.)).flex_shrink_0().text_color(rgb(colors.quiet)))
                            .child(div().min_w_0().truncate().font_family(crate::theme::mono()).child(branch.to_owned())),
                    )
                })
                .child(
                    row()
                        .min_w_0()
                        .max_w(px(217.))
                        .gap(px(5.))
                        .child(icon(IconName::Folder).size(px(12.)).flex_shrink_0().text_color(rgb(colors.quiet)))
                        .child(div().min_w_0().truncate().child(project.name.clone())),
                ),
        )
    }

    /// Whether `thread` belongs to a project opened as a folder, which is
    /// where Chat's own provider has files to work with.
    pub(super) fn in_project(&self, thread: &Thread) -> bool {
        self.projects.iter().find(|p| p.threads.iter().any(|t| t.id == thread.id)).is_some_and(|p| p.path.is_some())
    }

    pub(super) fn composer_view(&self, colors: Palette, thread: &Thread, window: &Window, cx: &mut Context<Self>) -> Div {
        let input = self.composer.read(cx);
        let empty = input.value().trim().is_empty();
        let focused = input.is_focused(window);
        let busy = thread.state.busy();
        let agent_name = self.agent_name(thread).to_string();
        // Chat's own provider: its threads can be outside a project, with nothing to read files from.
        let native = self.settings.agents.get(thread.agent).is_some_and(|a| a.is_chatgpt());
        // How much room the controls have, from the last frame. They keep to one line whenever
        // they can, the model's name truncating first, and wrap only in a composer too narrow
        // for them at their smallest.
        let width = self.composer_bounds.get().size.width;
        let one_line = width <= px(0.) || width >= px(340.);
        // Whatever the agent lets a session change shows up here, and applies mid-thread.
        let mode = thread.settings.iter().find(|s| s.role == Role::Mode).map(|setting| {
            let open = self.popover_open("mode");
            self.popover_trigger(
                "mode",
                option(colors, "mode-button", open)
                    .max_w(px(156.))
                    .min_w(px(40.))
                    .child(icon(Glyph::ShieldCheck).size(px(13.)))
                    .child(div().truncate().child(setting.current_name().to_string()))
                    .when(!open, |s| {
                        s.tooltip(move |w, cx| {
                            Tooltip::new(if native { "Build works under your permission rules · Plan explores and plans without editing the project" } else { "How much the agent may do before asking" })
                                .build(w, cx)
                        })
                    }),
                Anchor::BottomLeft,
                300.,
                None,
                move |s, weak, _| s.setting(Role::Mode).map(|setting| choices(setting, weak, true)).unwrap_or_default(),
                cx,
            )
        });
        // The provider's mark and its model share one pill with the effort. The model picker
        // lists every provider's models, so switching model can switch provider too.
        let model = {
            let setting = thread.settings.iter().find(|s| s.role == Role::Model);
            let (label, tip) = match setting {
                Some(setting) => {
                    let name = setting.current_name().trim();
                    (name.strip_suffix(" (default)").unwrap_or(name).to_owned(), format!("{agent_name} · {name}"))
                }
                None => (agent_name.clone(), format!("{agent_name} · Model")),
            };
            let open = self.popover_open("model");
            self.popover_trigger(
                "model",
                option(colors, "model-button", open)
                    .max_w(px(170.))
                    .min_w(px(36.))
                    .text_color(rgb(colors.text))
                    .child(icon(self.agent_glyph(thread.agent)).size(px(13.)).flex_shrink_0())
                    .child(div().min_w_0().truncate().child(label))
                    .when(!open, |s| s.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))),
                Anchor::BottomLeft,
                320.,
                Some("Filter models…"),
                move |s, weak, _| s.model_menu(weak),
                cx,
            )
            // The model gives way first when room runs short: its name truncates, the rest stays whole.
            .min_w_0()
            .flex_shrink(1.)
        };
        // Effort is a scale, so it gets a slider rather than a list.
        let effort = thread.settings.iter().find(|s| s.role == Role::Effort).map(|setting| {
            self.anchor(
                "effort",
                option(colors, "effort-button", self.effort_open)
                    .h(px(22.))
                    .max_w(px(100.))
                    .bg(rgb(if self.effort_open { colors.hover } else { colors.panel }))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .min_w(px(40.))
                    .child(icon(Glyph::Gauge).size(px(11.)).flex_shrink_0())
                    .child(div().min_w_0().truncate().child(setting.current_name().to_string()))
                    .when(!self.effort_open, |s| s.tooltip(|w, cx| Tooltip::new("Reasoning effort · ⌘⇧E, then ← →").build(w, cx)))
                    .on_click(cx.listener(|s, _, _, cx| {
                        if s.dismissed.take().is_some_and(|(a, at)| a == "effort" && at.elapsed() < Duration::from_millis(400)) {
                            return;
                        }
                        if s.effort_open {
                            s.close_effort(cx);
                        } else {
                            s.open_effort(cx);
                        }
                    })),
            )
        });
        let attach = row()
            .id("attach-files")
            .debug_selector(|| "attach-files".into())
            .size(px(28.))
            .flex_shrink_0()
            .justify_center()
            .rounded_full()
            .bg(rgb(colors.hover))
            .text_color(rgb(colors.muted))
            .child(icon(IconName::Plus).size(px(13.)));
        // An OpenAI thread outside a project is a conversation: nothing reads
        // a file for it, so attaching is off, and says why, rather than
        // seeming to work. In a project it opens what is pointed at itself.
        let text_only = native && !self.in_project(thread);
        let attach = if text_only {
            attach.opacity(0.45).tooltip(|w, cx| {
                Tooltip::new("This thread isn't in a project, so OpenAI can't open files here. Paste the text you want it to read, or open a folder as a project.")
                    .build(w, cx)
            })
        } else {
            attach
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.selected)).text_color(rgb(colors.text)))
                .tooltip(|w, cx| Tooltip::new("Attach files or folders").build(w, cx))
                .on_click(cx.listener(|s, _, w, cx| s.pick_attachments(w, cx)))
        };
        let follow_up = self.settings.follow_up_mode;
        let supports_steering = thread.supports_steering;
        let stop = busy.then(|| {
            row()
                .id("stop")
                .size(px(28.))
                .flex_shrink_0()
                .justify_center()
                .rounded_full()
                .bg(rgb(colors.hover))
                .border_1()
                .border_color(rgb(colors.border))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.red_tint)).border_color(rgb(colors.red)).text_color(rgb(colors.red)))
                .child(icon(Glyph::Stop).size(px(12.)))
                .tooltip(|w, cx| Tooltip::new("Stop · esc").build(w, cx))
                .on_click(cx.listener(|s, _, _, cx| s.stop(cx)))
        });
        // An interrupted thread with nothing typed offers to carry on instead.
        let resume = empty && thread.interrupted();
        let queue = busy && (follow_up == FollowUpMode::Queue || !supports_steering);
        let (label, tip) = if resume {
            ("Continue", chat_core::text!("Continue · {}", keys("enter")))
        } else if queue {
            ("Queue", chat_core::text!("Queue message · {}", keys("enter")))
        } else if busy {
            ("Steer", chat_core::text!("Steer agent · {}", keys("enter")))
        } else {
            ("Send", chat_core::text!("Send · {}", keys("enter")))
        };
        let send = row()
            .id("send")
            .debug_selector(|| "send".into())
            .h(px(28.))
            .min_w(px(28.))
            .gap(px(5.))
            .flex_shrink_0()
            .justify_center()
            .rounded(px(7.))
            .text_size(px(crate::theme::scaled_ui(11.5)))
            .map(|s| {
                if empty && !resume {
                    s.bg(rgb(colors.hover)).text_color(rgb(colors.quiet))
                } else {
                    s.px(px(9.)).bg(rgb(colors.blue)).text_color(rgb(colors.primary_text)).cursor_pointer()
                }
            })
            .child(if resume { icon(Glyph::Play) } else { icon(IconName::ArrowUp) }.size(px(13.)))
            .when(!empty || resume, |s| s.child(label))
            .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
            .on_click(cx.listener(|s, _, w, cx| s.submit(&Submit, w, cx)));
        let dot = || div().text_color(rgb(colors.quiet)).text_size(px(11.)).child("·");
        let model_group = row()
            .h(px(28.))
            .px(px(3.))
            .gap(px(2.))
            .rounded_full()
            .bg(rgb(colors.chrome))
            .border_1()
            .border_color(rgb(colors.row_border))
            .min_w_0()
            .flex_shrink(1.)
            .child(model)
            .when_some(effort, |s, effort| s.child(dot()).child(effort));

        // While dictating, the live words stand in for the input and the
        // recording row for the controls.
        let voice = self.voice_on(thread.id);
        let mic = self.voice_mic(colors, cx);
        let notice = self.voice_notice_line(thread.id, colors);
        let field_top = if notice.is_some() { 8. } else { 14. };
        let bounds = self.composer_bounds.clone();
        let composer = col()
            .relative()
            .min_h(px(90.))
            .rounded(px(16.))
            .border_1()
            .border_color(if focused { Hsla::from(rgb(colors.text)).opacity(0.24) } else { rgb(colors.border).into() })
            .bg(rgb(colors.panel))
            .shadow_md()
            .debug_selector(|| "composer".into())
            // Files dragged anywhere over the chat land here; it lights up to say so.
            .group_drag_over::<ExternalPaths>(CHAT_DROP, move |s| s.bg(rgb(colors.blue_tint)).border_color(rgb(colors.blue)))
            // Ahead of the input's own paste, which only knows text.
            .capture_action(cx.listener(|s, _: &gpui_component::input::Paste, window, cx| {
                if s.paste_image(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                canvas(
                    move |at, window, _| {
                        // The controls are laid out from this: draw again once it is known, or has changed.
                        if bounds.get().size.width != at.size.width {
                            bounds.set(at);
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .children(notice)
            .child(
                div()
                    .key_context("Composer")
                    .px(px(16.))
                    .pt(px(field_top))
                    // The live words take the height they need, so the recording row stays in view.
                    .map(|s| if voice.is_some() { s.w_full().flex_shrink_0().pb(px(12.)) } else { s.flex_1().pb(px(6.)) })
                    .child(match voice {
                        Some(voice) => self.voice_live(voice, colors, window, cx).into_any_element(),
                        None => self.composer.clone().into_any_element(),
                    }),
            )
            .child(match voice {
                Some(voice) => self.voice_row(voice, colors, cx).into_any_element(),
                None => row()
                    .px(px(14.))
                    .pb(px(8.))
                    .gap(px(8.))
                    .items_end()
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .when(!one_line, |s| s.flex_wrap())
                            .gap(px(6.))
                            // Every provider reads `[+] [mode] [model · effort]`.
                            .child(row().flex_shrink_0().gap(px(5.)).child(attach).children(mode))
                            .child(model_group)
                            // Nothing at all for a connected account: no chip, no gap, no second row.
                            .children(self.chatgpt_chip(colors, thread, cx))
                            .when(thread.session.is_some() && !thread.ready, |s| {
                                s.child(row().h(px(28.)).gap(px(5.)).text_size(px(crate::theme::scaled_ui(11.5))).text_color(rgb(colors.quiet)).child(spinner(colors)).child("Connecting…"))
                            }),
                    )
                    .child(row().flex_shrink_0().gap(px(4.)).children(mic).children(stop).child(send))
                    .into_any_element(),
            });
        // While dictating, no menu can take Enter or edit the hidden text.
        let composer = if voice.is_some() {
            composer
        } else {
            let composer = self.with_command_menu(composer, colors, window, cx);
            self.with_mention_menu(composer, colors, window, cx)
        };
        let composer = if self.settings.snow == Some(true) {
            self.anchor("composer-box", composer)
        } else {
            composer
        };
        div().w_full().px_5().pb_4().pt_2().child(
            col()
                .w_full()
                .max_w(px(COLUMN - 40.))
                .mx_auto()
                .children(self.composer_project_shelf(colors))
                .child(composer),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Mentions, replace_file_mentions};
    use super::super::composer::Draft;
    use super::super::mentions::path_mention as file_mention;
    use std::path::Path;

    #[test]
    fn dropped_project_file_shows_only_its_name_and_sends_its_path() {
        let mention = file_mention(Path::new("/project/src/main.rs"), Some(Path::new("/project")));
        assert_eq!(mention.label, "main.rs");
        let mut draft = Draft::plain("see ");
        draft.push_chip(mention);
        assert_eq!(replace_file_mentions(&draft, Mentions::Names), "see main.rs");
        assert_eq!(replace_file_mentions(&draft, Mentions::Paths), "see @src/main.rs");
        let chip = replace_file_mentions(&draft, Mentions::Chips);
        assert!(chip.starts_with("see [main.rs](<chip:") && chip.ends_with("|@src/main.rs>)"));
    }

    #[test]
    fn dropped_screenshot_chip_points_at_its_kept_copy() {
        let shot = Path::new("/var/folders/x/T/TemporaryItems/NSIRD_screencaptureui_x/Screenshot 1.png");
        let copy = Path::new("/config/images/00ab.png");
        let hero = Path::new("/project/public/hero.png");
        let keep = |p: &Path| (p == shot).then(|| copy.to_path_buf());
        let draft = super::dropped_paths(&[shot.to_path_buf(), hero.to_path_buf()], Some(Path::new("/project")), keep);
        let chips = draft.render(|c| format!("[{} {}]", c.label, c.image.as_deref().unwrap_or(Path::new("")).display()));
        // The screenshot's chip keeps its name and shows the copy; other images keep their own path.
        assert_eq!(chips, "[Screenshot 1.png /config/images/00ab.png] [hero.png /project/public/hero.png] ");
        assert_eq!(replace_file_mentions(&draft, Mentions::Paths), "@/config/images/00ab.png @public/hero.png ");
        // A project holding the images folder (the home folder, say) still sends
        // the copy's whole path, which is what attaches it as an image.
        let draft = super::dropped_paths(&[shot.to_path_buf()], Some(Path::new("/config")), keep);
        assert_eq!(replace_file_mentions(&draft, Mentions::Paths), "@/config/images/00ab.png ");
    }

    #[test]
    fn dropped_external_file_sends_its_absolute_path() {
        let mention = file_mention(Path::new("/tmp/example.txt"), Some(Path::new("/project")));
        assert_eq!(replace_file_mentions(&Draft::chip(mention), Mentions::Paths), "@/tmp/example.txt");
    }
}
