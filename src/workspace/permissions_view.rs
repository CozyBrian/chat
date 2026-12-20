//! Settings → Permissions: the rules Chat's own provider works under, and
//! the approvals saved with "Allow always".
//!
//! The rules are shown in the order they apply, each with where it is from:
//! Chat's defaults, then the person's rules for every project, then the
//! rules for one project. The last one that matches decides, so the page
//! reads top to bottom the way a decision is made. The defaults can't be
//! edited; a rule added after them overrides them.
use super::ui::*;
use super::*;
use crate::native_tools::{
    Mode,
    permission::{self, ACTIONS, Effect, Grant, Rule, Source},
};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    radio::Radio,
};

fn effect_name(effect: Effect) -> &'static str {
    match effect {
        Effect::Allow => "Allow",
        Effect::Ask => "Ask",
        Effect::Deny => "Deny",
    }
}

/// Whose rules the page is on: everyone's, the project on show's, or one mode's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PermScope {
    #[default]
    All,
    Project,
    Mode(Mode),
}

fn action_name(action: &str) -> String {
    if action == "*" { "any action".into() } else { action.into() }
}

impl Workspace {
    /// The project the page can scope rules to: the one on show, when it
    /// was opened as a folder. Its key, and what to call it.
    fn permission_project(&self) -> Option<(String, String)> {
        let project = self.projects.get(self.project)?;
        project.path.as_ref()?;
        Some((project.key(), project.name.to_string()))
    }

    /// The project the page edits the rules of: the one on show, when the project scope is picked.
    fn permission_scope(&self) -> Option<String> {
        self.permission_project().filter(|_| self.perm_scope == PermScope::Project).map(|(key, _)| key)
    }

    /// The rules of the scope on show, as kept.
    fn permission_rules(&self) -> Vec<Rule> {
        let saved = self.permissions.saved();
        match (self.perm_scope, self.permission_scope()) {
            (PermScope::Mode(mode), _) => saved.modes.get(mode.id()).cloned().unwrap_or_default(),
            (_, None) => saved.rules,
            (_, Some(key)) => saved.projects.get(&key).map(|p| p.rules.clone()).unwrap_or_default(),
        }
    }

    fn set_permission_rules(&mut self, rules: Vec<Rule>, cx: &mut Context<Self>) {
        match self.perm_scope {
            PermScope::Mode(mode) => self.permissions.set_mode_rules(mode.id(), rules),
            _ => self.permissions.set_rules(self.permission_scope().as_deref(), rules),
        }
        cx.notify();
    }

    /// Put the rule being written into the list: added at the end, or in
    /// place of the one being edited.
    pub(super) fn commit_permission_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let resource = self.perm_resource.read(cx).value().trim().to_string();
        if resource.is_empty() {
            return;
        }
        let rule = Rule::new(&self.perm_action, &resource, self.perm_effect);
        let mut rules = self.permission_rules();
        match self.perm_editing.take().filter(|at| *at < rules.len()) {
            Some(at) => rules[at] = rule,
            None => rules.push(rule),
        }
        self.perm_resource.update(cx, |input, cx| input.set_value("", window, cx));
        self.set_permission_rules(rules, cx);
    }

    /// The page below the title: scope, the rules in force, the rule being
    /// written, and what has been approved for good.
    pub(super) fn permissions_page(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let small = px(crate::theme::scaled_ui(12.5));
        let saved = self.permissions.saved();
        let project = self.permission_project();
        let scope = self.permission_scope();
        let own = scope.as_ref().and_then(|key| saved.projects.get(key)).cloned().unwrap_or_default();
        let heading = |text: String| {
            div().pt_6().pb_1().mono_font().text_size(px(crate::theme::mono_size())).text_color(rgb(colors.muted)).border_b_1().border_color(rgb(colors.row_border)).child(text)
        };
        let mut page = col().w_full().text_size(small).child(
            div().pt_2().line_height(relative(1.5)).text_color(rgb(colors.muted)).child(
                "What OpenAI threads may do without asking, as OpenCode's permissions work. A rule is an action, a pattern and an effect; the last rule \
                 that matches decides. By default everything is allowed and reading a .env file asks first. Each mode adds its own rules after the \
                 defaults: Plan denies edits except to its plans folder. Your rules come after those, and rules for a mode come last.",
            ),
        );

        // Which rules are being edited: everyone's, the project on show, or one mode's.
        let current = self.perm_scope;
        let pick = |id: &'static str, label: String, to: PermScope| {
            Radio::new(id).label(label).checked(current == to).on_click(cx.listener(move |s, _, _, cx| {
                s.perm_scope = to;
                s.perm_editing = None;
                cx.notify();
            }))
        };
        let mut scopes = row().pt_4().gap_4().child(pick("perm-scope-all", "All projects".into(), PermScope::All));
        if let Some((_, name)) = &project {
            scopes = scopes.child(pick("perm-scope-project", name.clone(), PermScope::Project));
        }
        scopes = scopes.child(pick("perm-scope-plan", "Plan".into(), PermScope::Mode(Mode::Plan))).child(pick("perm-scope-build", "Build".into(), PermScope::Mode(Mode::Build)));
        let has_own = match current {
            PermScope::Mode(mode) => saved.modes.get(mode.id()).is_some_and(|rules| !rules.is_empty()),
            PermScope::Project => !own.rules.is_empty() || !own.grants.is_empty(),
            PermScope::All => !saved.rules.is_empty(),
        };
        page = page.child(scopes.child(div().flex_1()).when(has_own, |s| {
            s.child(
                Button::new("perm-reset")
                    .label("Reset to defaults")
                    .ghost()
                    .small()
                    .tooltip(match current {
                        PermScope::Project => "Remove this project's rules and its saved approvals",
                        PermScope::Mode(_) => "Remove your rules for this mode. Its own rules stay.",
                        PermScope::All => "Remove your rules for all projects. Chat's defaults stay.",
                    })
                    .on_click(cx.listener(|s, _, _, cx| {
                        match s.perm_scope {
                            PermScope::Mode(mode) => s.permissions.set_mode_rules(mode.id(), Vec::new()),
                            _ => s.permissions.reset(s.permission_scope().as_deref()),
                        }
                        s.perm_editing = None;
                        cx.notify();
                    })),
            )
        }));

        // The rules in force for the scope, in the order they are applied.
        page = page.child(heading("Rules, in order · the last one that matches decides".into()));
        let editable_from = match current {
            PermScope::Mode(_) => Source::ModeOverride,
            PermScope::Project => Source::Project,
            PermScope::All => Source::Global,
        };
        // A mode's rules are shown with its own, for the project on show when there is one.
        let (mode_rules, overrides, project_rules) = match current {
            PermScope::Mode(mode) => {
                let plans = project.as_ref().and_then(|(key, _)| crate::settings::Settings::dir_for_plans(key));
                let own = project.as_ref().and_then(|(key, _)| saved.projects.get(key)).map(|p| p.rules.clone()).unwrap_or_default();
                (mode.rules(plans.as_deref()), saved.modes.get(mode.id()).cloned().unwrap_or_default(), own)
            }
            _ => (Vec::new(), Vec::new(), own.rules.clone()),
        };
        let policy = permission::Policy::layered(permission::Layers {
            mode: &mode_rules,
            global: &saved.rules,
            project: &project_rules,
            mode_override: &overrides,
            grants: &[],
        });
        let (mut editable_at, total_editable) = (0, self.permission_rules().len());
        for (index, (source, rule)) in policy.rules().iter().enumerate() {
            // Without a project in scope, only the layers every project has are shown.
            let editable = *source == editable_from;
            let at = editable.then(|| {
                editable_at += 1;
                editable_at - 1
            });
            let tint = match rule.effect {
                Effect::Allow => colors.green,
                Effect::Ask => colors.blue,
                Effect::Deny => colors.red,
            };
            let mut line = row()
                .debug_selector(move || format!("perm-rule-{index}"))
                .w_full()
                .h(px(34.))
                .gap_3()
                .border_b_1()
                .border_color(rgb(colors.row_border))
                .text_color(rgb(if editable { colors.text } else { colors.muted }))
                .child(div().w(px(84.)).flex_shrink_0().truncate().child(action_name(&rule.action)))
                .child(div().flex_1().min_w_0().truncate().mono_font().text_size(px(crate::theme::mono_size())).child(rule.resource.clone()));
            let effect = div().w(px(48.)).flex_shrink_0().text_color(rgb(tint)).font_weight(FontWeight::MEDIUM).child(effect_name(rule.effect));
            match at {
                None => {
                    line = line.child(effect).child(div().w(px(138.)).flex_shrink_0().text_color(rgb(colors.quiet)).truncate().child(match source {
                        Source::Default => "Chat's default",
                        Source::Mode => "The mode's own",
                        Source::Global => "All projects",
                        Source::Project => "This project",
                        Source::ModeOverride => "For this mode",
                        Source::Saved => "Saved approval",
                        Source::Setting => "Settings",
                    }));
                }
                Some(at) => {
                    let key = |what: &str| SharedString::from(format!("perm-{what}-{at}"));
                    let moved = |by: isize| {
                        cx.listener(move |s, _, _, cx| {
                            let mut rules = s.permission_rules();
                            let to = at as isize + by;
                            if at < rules.len() && to >= 0 && (to as usize) < rules.len() {
                                rules.swap(at, to as usize);
                                s.perm_editing = None;
                                s.set_permission_rules(rules, cx);
                            }
                        })
                    };
                    let loaded = rule.clone();
                    line = line.child(effect).child(
                        row()
                            .w(px(138.))
                            .flex_shrink_0()
                            .justify_end()
                            .gap(px(1.))
                            .child(icon_button(key("up"), IconName::ChevronUp, "Apply earlier").disabled(at == 0).on_click(moved(-1)))
                            .child(icon_button(key("down"), IconName::ChevronDown, "Apply later").disabled(at + 1 >= total_editable).on_click(moved(1)))
                            .child(icon_button(key("edit"), crate::icons::Glyph::Pencil, "Edit this rule").on_click(cx.listener(move |s, _, window, cx| {
                                s.perm_editing = Some(at);
                                s.perm_action = loaded.action.clone();
                                s.perm_effect = loaded.effect;
                                s.perm_resource.update(cx, |input, cx| {
                                    input.set_value(loaded.resource.clone(), window, cx);
                                    input.focus(window, cx);
                                });
                                cx.notify();
                            })))
                            .child(icon_button(key("delete"), IconName::Close, "Delete this rule").on_click(cx.listener(move |s, _, _, cx| {
                                let mut rules = s.permission_rules();
                                if at < rules.len() {
                                    rules.remove(at);
                                    s.perm_editing = None;
                                    s.set_permission_rules(rules, cx);
                                }
                            }))),
                    );
                }
            }
            page = page.child(line);
        }

        // The rule being written. Every control is a real control: reachable and usable from the keyboard.
        let editing = self.perm_editing.filter(|at| *at < total_editable);
        page = page.child(heading(match editing {
            Some(at) => format!("Edit rule {}", at + 1),
            None => match current {
                PermScope::Project => "Add a rule for this project".into(),
                PermScope::Mode(mode) => format!("Add a rule for {} mode", mode.name()),
                PermScope::All => "Add a rule for all projects".into(),
            },
        }));
        let action_open = self.popover_open("perm-action");
        let action = self.popover_trigger(
            "perm-action",
            composer_view::option(colors, "perm-action-button", action_open)
                .h(px(26.))
                .w(px(112.))
                .border_1()
                .border_color(rgb(colors.row_border))
                .child(div().flex_1().truncate().child(action_name(&self.perm_action)))
                .child(icon(IconName::ChevronDown).size(px(11.))),
            Anchor::TopLeft,
            200.,
            None,
            |s, weak, _| {
                // The built-in actions, then each MCP server's tools, named as OpenCode names them: `<server>_<tool>`.
                let path = s.projects.get(s.project).and_then(|p| p.path.clone());
                let servers = crate::mcp::statuses(path.as_deref())
                    .into_iter()
                    .map(|(spec, _)| (format!("{}_*", crate::mcp::normalized(&spec.name)), format!("{} tools (MCP)", spec.name)));
                ACTIONS
                    .iter()
                    .map(|action| (action.to_string(), action_name(action)))
                    .chain(servers)
                    .map(|(action, label)| {
                        let weak = weak.clone();
                        let checked = s.perm_action == action;
                        crate::menu::Entry::Item(crate::menu::Item::new(label).checked(checked).on_click(move |_, cx| {
                            let action = action.clone();
                            let _ = weak.update(cx, |s, cx| {
                                s.perm_action = action;
                                cx.notify();
                            });
                        }))
                    })
                    .collect()
            },
            cx,
        );
        let effects = Effect::ALL.iter().enumerate().fold(row().gap_3().flex_shrink_0(), |row, (i, effect)| {
            let effect = *effect;
            row.child(Radio::new(("perm-effect", i)).label(effect_name(effect)).checked(self.perm_effect == effect).on_click(cx.listener(move |s, _, _, cx| {
                s.perm_effect = effect;
                cx.notify();
            })))
        });
        let empty = self.perm_resource.read(cx).value().trim().is_empty();
        page = page.child(
            row()
                .w_full()
                .pt_3()
                .gap_3()
                .child(action)
                .child(gpui_component::input::Input::new(&self.perm_resource).small().flex_1())
                .child(effects)
                .child(
                    Button::new("perm-add")
                        .label(if editing.is_some() { "Save" } else { "Add" })
                        .primary()
                        .small()
                        .disabled(empty)
                        .on_click(cx.listener(|s, _, window, cx| s.commit_permission_rule(window, cx))),
                )
                .when(editing.is_some(), |s| {
                    s.child(Button::new("perm-cancel-edit").label("Cancel").ghost().small().on_click(cx.listener(|s, _, window, cx| {
                        s.perm_editing = None;
                        s.perm_resource.update(cx, |input, cx| input.set_value("", window, cx));
                        cx.notify();
                    })))
                }),
        );
        page = page.child(div().pt_2().line_height(relative(1.5)).text_color(rgb(colors.quiet)).child(match self.perm_action.as_str() {
            "shell" => "A command as typed. `*` is any text: `git push *` covers `git push` and everything after it. To be asked before every command, add shell * ask, then allow rules after it.",
            "read" | "edit" => "A path from the project's main folder. `*` is any text, slashes included: `*.env`, `vendor/*`. To review every edit first, add edit * ask.",
            "webfetch" => "A URL. `https://example.com/*` covers every page of a site.",
            "websearch" => "The search as the model wrote it. `*` covers every search.",
            "job" => "A background command's job id, such as `job-2`.",
            action if action.ends_with("_*") => "Each of this server's tools is the action `<server>_<tool>`; the resource is `*`.",
            _ => "`*` is any text and `?` is one character; everything else is matched as written.",
        }));

        // Whether there is web search at all: asked before the first, as OpenCode does.
        page = page.child(heading("Web search".into()));
        let searching = saved.websearch;
        let choice = |i: usize, label: &'static str, value: Option<bool>| {
            div().debug_selector(move || format!("perm-websearch-{i}")).child(Radio::new(("perm-websearch", i)).label(label).checked(searching == value).on_click(
                cx.listener(move |s, _, _, cx| {
                    s.permissions.set_websearch(value);
                    cx.notify();
                }),
            ))
        };
        page = page.child(row().pt_3().gap_4().child(choice(0, "Ask at the first search", None)).child(choice(1, "On", Some(true))).child(choice(2, "Off", Some(false))));
        page = page.child(div().pt_2().line_height(relative(1.5)).text_color(rgb(colors.quiet)).child(
            "Searches go to Exa, which needs no account (an EXA_API_KEY in Chat's environment is used if set). Only the search itself is sent. \
             Off takes the tool away whatever the rules say; the websearch rules decide each search when it's on.",
        ));

        // What "Allow always" has saved, each of which can be taken back.
        if let Some((key, name)) = &project {
            let grants: Vec<Grant> = saved.projects.get(key).map(|p| p.grants.clone()).unwrap_or_default();
            page = page.child(heading(format!("Saved approvals · {name}")));
            if grants.is_empty() {
                page = page.child(
                    div().pt_3().line_height(relative(1.5)).text_color(rgb(colors.quiet)).child("Nothing yet. “Allow always” on a question saves what it covers here, for this project only."),
                );
            }
            for (i, grant) in grants.into_iter().enumerate() {
                let (key, revoked) = (key.clone(), grant.clone());
                page = page.child(
                    row()
                        .debug_selector(move || format!("perm-grant-{i}"))
                        .w_full()
                        .h(px(34.))
                        .gap_3()
                        .border_b_1()
                        .border_color(rgb(colors.row_border))
                        .child(div().w(px(84.)).flex_shrink_0().truncate().child(action_name(&grant.action)))
                        .child(div().flex_1().min_w_0().truncate().mono_font().text_size(px(crate::theme::mono_size())).child(grant.resource.clone()))
                        .child(Button::new(("perm-revoke", i)).label("Revoke").ghost().small().on_click(cx.listener(move |s, _, _, cx| {
                            s.permissions.revoke(&key, &revoked);
                            cx.notify();
                        }))),
                );
            }
        }
        page.child(div().pt_5().line_height(relative(1.5)).text_color(rgb(colors.quiet)).child(
            "A rule that denies always wins over a saved approval. Rules never reach outside a project's folders, and nothing in a repository's own files \
             can add or change them. A command still runs with your access to this Mac: allowing it is not a sandbox.",
        ))
    }
}
