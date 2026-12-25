//! Settings: sections listed down the left under a search box, and the
//! section picked as a titled page of rows, each a name, a description and a
//! control. Searching lists the matching rows from every section.
use super::ui::*;
use super::*;
use crate::build_cache::BuildProfile;
use crate::{
    menu::{Entry as MenuEntry, Item},
    settings::ColorTheme,
    theme::{DEFAULT_MONO, SYSTEM_UI},
};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    kbd::Kbd,
    radio::Radio,
    switch::Switch,
};

/// Monospace families worth offering first, where installed.
const SUGGESTED_MONO: &[&str] = &[
    "SF Mono",
    "Menlo",
    "Monaco",
    "JetBrains Mono",
    "Fira Code",
    "Berkeley Mono",
    "IBM Plex Mono",
    "Cascadia Code",
    "Cascadia Mono",
    "Consolas",
    "Source Code Pro",
    "Geist Mono",
    "Commit Mono",
    "Iosevka",
    "Hack",
];
/// The code font's entry when none is chosen.
const DEFAULT_MONO_LABEL: &str = if cfg!(windows) { "Consolas (default)" } else { "Menlo (default)" };
/// The page's width, and the control column inside it. Descriptions get what
/// is left as a fixed width: wrapped text in a flex column is measured before
/// the column has its width, and runs into the control.
const PAGE: f32 = 560.;
const CONTROL: f32 = 200.;
const GAP: f32 = 24.;

/// Interface families worth offering first, where installed.
const SUGGESTED_UI: &[&str] = &["SF Pro", "Inter", "Helvetica Neue", "IBM Plex Sans", "Avenir Next", "Geist"];

const SAMPLE: &str = "fn open(&mut self, kind: TabKind) -> usize {\n\t// Focus the tab if it's already open.\n\tself.tabs.iter().position(|t| t.kind == kind).unwrap_or(0)\n}";

/// Tab widths offered; anything 1–8 in the settings file is honoured.
/// Weights offered for the code font; a family without one draws its nearest.
const MONO_WEIGHTS: &[(u16, &str)] = &[
    (100, "Thin"),
    (200, "Extra Light"),
    (300, "Light"),
    (400, "Regular"),
    (500, "Medium"),
    (600, "Semibold"),
    (700, "Bold"),
    (800, "Extra Bold"),
    (900, "Black"),
];

const TAB_WIDTHS: &[usize] = &[2, 4, 8];

/// The choices for how thinking and tool calls show, as the select lists them.
const ACTIVITY_MODES: &[(ActivityMode, &str)] =
    &[(ActivityMode::Summary, "Summary"), (ActivityMode::Visible, "Visible"), (ActivityMode::Hidden, "Hidden")];

/// Pauses offered before an edit saves itself, in milliseconds.
const SAVE_DELAYS: &[(u64, &str)] = &[(500, "0.5 s"), (1000, "1 s"), (3000, "3 s")];
pub(super) const DEFAULT_SAVE_DELAY: u64 = 1000;

/// The sidebar beside the page.
const SIDEBAR: f32 = 196.;

/// The pages of settings, in the sidebar's order.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    Appearance,
    Editor,
    Chat,
    /// The OpenAI provider's accounts: signing in and out, and which is in use.
    ChatGpt,
    /// What the OpenAI provider's tools may do without asking.
    Permissions,
    /// The MCP servers OpenAI threads can use.
    Mcp,
}
impl Section {
    const ALL: [Section; 6] = [Section::Appearance, Section::Editor, Section::Chat, Section::ChatGpt, Section::Permissions, Section::Mcp];
    fn title(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Editor => "Editor",
            Section::Chat => "Chat",
            Section::ChatGpt => "OpenAI",
            Section::Permissions => "Permissions",
            Section::Mcp => "MCP",
        }
    }
    fn icon(self) -> gpui_component::Icon {
        match self {
            Section::Appearance => IconName::Palette.into(),
            Section::Editor => IconName::File.into(),
            Section::Chat => IconName::Bot.into(),
            Section::ChatGpt => crate::icons::Glyph::OpenAi.into(),
            Section::Permissions => crate::icons::Glyph::ShieldCheck.into(),
            Section::Mcp => crate::icons::Glyph::Plug.into(),
        }
    }
}

/// What a provider's switch does.
fn provider_description(provider: crate::settings::ProviderId) -> &'static str {
    use crate::settings::ProviderId::*;
    match provider {
        ClaudeCode => "List Claude Code's models in the model picker and let new threads start on it. Threads already on it keep working.",
        Codex => "List Codex's models in the model picker and let new threads start on it. Threads already on it keep working.",
        OpenAi => "List OpenAI's models (your ChatGPT sign-in) in the model picker and let new threads start on it. Threads already on it keep working.",
    }
}

/// One setting: where it lives, what it's called and does, and its control.
struct Row {
    section: Section,
    group: &'static str,
    title: &'static str,
    description: &'static str,
    control: AnyElement,
}
impl Row {
    fn matches(&self, query: &str) -> bool {
        [self.title, self.description, self.group, self.section.title()].iter().any(|t| t.to_lowercase().contains(query))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FontRole {
    Ui,
    Mono,
    /// Open files and diffs; unset follows `Mono`.
    Editor,
    /// Terminals; unset follows `Mono`.
    Terminal,
}

fn setting(colors: Palette, title: &str, description: &str, control: impl IntoElement) -> Div {
    let name = title.to_string();
    row()
        .debug_selector(move || format!("pref-row:{name}"))
        .w(px(PAGE))
        .gap(px(GAP))
        .py(px(14.))
        .border_b_1()
        .border_color(rgb(colors.row_border))
        .child(
            col()
                .w(px(PAGE - CONTROL - GAP))
                .flex_shrink_0()
                .gap(px(3.))
                .child(div().text_size(px(crate::theme::scaled_ui(13.))).font_weight(FontWeight::MEDIUM).child(title.to_string()))
                .child(
                    div()
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .line_height(relative(1.45))
                        .text_color(rgb(colors.muted))
                        .child(description.to_string()),
                ),
        )
        // Controls sit against the right edge, whatever their width.
        .child(row().flex_1().min_w_0().justify_end().child(control))
}

fn group(colors: Palette, title: &str) -> Div {
    div()
        .pt_6()
        .pb_1()
        .mono_font()
        .text_size(px(crate::theme::mono_size()))
        .text_color(rgb(colors.muted))
        .border_b_1()
        .border_color(rgb(colors.row_border))
        .child(title.to_string())
}

/// A font picker's face: the family's name, set in that family.
fn picker(colors: Palette, id: &'static str, family: SharedString, label: SharedString) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(28.))
        .w(px(CONTROL))
        .pl(px(10.))
        .pr(px(8.))
        .gap_2()
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(colors.border))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(colors.hover)))
        .child(one_line(label, 18.).flex_1().min_w_0().font_family(family))
        .child(icon(IconName::ChevronsUpDown).size(px(13.)).text_color(rgb(colors.muted)))
}

/// Chat's own Cargo caches as Settings shows them, by [`BuildProfile::index`]:
/// their size once measured, a clear under way or one click from starting,
/// and what went wrong last.
#[derive(Default)]
pub(super) struct BuildCaches {
    sizes: [Option<u64>; 2],
    clearing: [bool; 2],
    armed: [bool; 2],
    errors: [Option<String>; 2],
}

impl Workspace {
    pub(super) fn open_prefs(&mut self, _: &OpenPreferences, window: &mut Window, cx: &mut Context<Self>) {
        if self.prefs_open {
            return;
        }
        if self.launcher.open {
            self.close_launcher(window, cx);
        }
        self.prefs_return_focus = window.focused(cx);
        self.dismiss_rail_preview(cx);
        self.fade_popover(cx);
        self.prefs_open = true;
        self.prefs_motion = self.prefs_motion.toward(true, 170);
        self.prefs_page_scroll.set_offset(point(px(0.), px(0.)));
        self.prefs_search.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.build_caches.armed = [false; 2];
        self.measure_build_caches(cx);
        cx.notify();
    }

    /// Size up Chat's own Cargo caches, off the UI thread: `du` takes a moment on gigabytes.
    fn measure_build_caches(&mut self, cx: &mut Context<Self>) {
        for profile in BuildProfile::ALL {
            let at = profile.index();
            if self.build_caches.clearing[at] {
                continue;
            }
            cx.spawn(async move |this, cx| {
                let measured = cx.background_executor().spawn(async move { crate::build_cache::measure(profile) }).await;
                let _ = this.update(cx, |s, cx| {
                    match measured {
                        Ok(size) => {
                            s.build_caches.sizes[at] = size;
                            s.build_caches.errors[at] = None;
                        }
                        Err(e) => s.build_caches.errors[at] = Some(e.to_string()),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// The first click arms the button for a few seconds; the second clears.
    fn clear_build_cache(&mut self, profile: BuildProfile, cx: &mut Context<Self>) {
        let at = profile.index();
        let caches = &mut self.build_caches;
        if caches.clearing[at] {
            return;
        }
        if !caches.armed[at] {
            caches.armed = [false; 2];
            caches.armed[at] = true;
            caches.errors[at] = None;
            cx.notify();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(4)).await;
                let _ = this.update(cx, |s, cx| {
                    if s.build_caches.armed[at] {
                        s.build_caches.armed[at] = false;
                        cx.notify();
                    }
                });
            })
            .detach();
            return;
        }
        caches.armed[at] = false;
        caches.clearing[at] = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let cleared = cx.background_executor().spawn(async move { crate::build_cache::clear(profile) }).await;
            let _ = this.update(cx, |s, cx| {
                s.build_caches.clearing[at] = false;
                match cleared {
                    Ok(size) => s.build_caches.sizes[at] = size,
                    Err(e) => {
                        s.build_caches.errors[at] = Some(e.to_string());
                        // Some of it may be gone: show what is left.
                        s.measure_build_caches(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The size, or why it can't be cleared, beside its Clear button.
    fn build_cache_control(&self, profile: BuildProfile, cx: &mut Context<Self>) -> Div {
        use gpui_component::button::ButtonVariants as _;
        let colors = palette(cx);
        let at = profile.index();
        let caches = &self.build_caches;
        let size = caches.sizes[at];
        let (note, color) = match (&caches.errors[at], size) {
            (Some(e), _) => (e.clone(), colors.red),
            (None, Some(bytes)) => (crate::build_cache::format_bytes(bytes), colors.muted),
            (None, None) => ("Not built here".to_string(), colors.quiet),
        };
        let label = if caches.clearing[at] {
            "Clearing…"
        } else if caches.armed[at] {
            "Confirm"
        } else {
            "Clear"
        };
        let button = Button::new(SharedString::from(format!("clear-build-cache-{}", profile.dir_name())))
            .label(label)
            .small()
            .disabled(caches.clearing[at] || size.is_none_or(|b| b == 0))
            .on_click(cx.listener(move |s, _, _, cx| s.clear_build_cache(profile, cx)));
        let button = if caches.armed[at] { button.danger() } else { button.outline() };
        row()
            .gap_3()
            .justify_end()
            .child(div().max_w(px(220.)).truncate().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(color)).child(note))
            .child(button)
    }
    pub(super) fn close_prefs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.prefs_open {
            return;
        }
        self.prefs_open = false;
        self.prefs_motion = self.prefs_motion.closing(120);
        self.fade_popover(cx);
        self.prefs_return_focus.take().unwrap_or_else(|| self.focus.clone()).focus(window, cx);
        cx.notify();
    }
    /// Show `section`'s page, leaving any search.
    fn show_prefs_section(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs_section = section;
        if section == Section::ChatGpt {
            self.chatgpt.ensure_models();
        }
        self.prefs_search.update(cx, |s, cx| s.set_value("", window, cx));
        self.prefs_page_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }
    /// Open the settings file itself in a tab, for what has no control here.
    fn edit_settings_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = crate::settings::dir().map(|d| d.join("settings.json")) else { return };
        if !path.exists() {
            let _ = self.settings.save();
        }
        self.close_prefs(window, cx);
        self.open(TabKind::File(path), cx);
    }
    /// Pick a font for `role`; `None` goes back to the default. Saved at once.
    fn set_font(&mut self, role: FontRole, family: Option<String>, cx: &mut Context<Self>) {
        match role {
            FontRole::Ui => self.settings.ui_font = family,
            FontRole::Mono => self.settings.mono_font = family,
            FontRole::Editor => self.settings.editor_font = family,
            FontRole::Terminal => self.settings.terminal_font = family,
        }
        let _ = self.settings.save();
        self.apply_typography(cx);
        cx.notify();
    }

    fn apply_typography(&self, cx: &mut Context<Self>) {
        crate::theme::set_fonts(
            self.settings.ui_font.as_deref(),
            self.settings.mono_font.as_deref(),
            self.settings.ui_font_size,
            self.settings.mono_font_size,
            self.settings.mono_font_weight,
            self.settings.monospace_ui,
            cx,
        );
        crate::theme::set_editor_font(self.settings.editor_font.as_deref(), self.settings.editor_font_size, cx);
        crate::theme::set_terminal_font(self.settings.terminal_font.as_deref(), self.settings.terminal_font_size, cx);
    }

    fn palette_picker(&self, dark: bool, cx: &mut Context<Self>) -> Div {
        let selected = self.settings.appearance.palette(dark);
        let (id, themes) = if dark {
            ("pref-dark-palette", ColorTheme::DARK)
        } else {
            ("pref-light-palette", ColorTheme::LIGHT)
        };
        self.popover_trigger(
            id,
            picker(palette(cx), id, crate::theme::ui_font(), selected.label().into())
                .debug_selector(move || id.into()),
            Anchor::TopRight,
            CONTROL,
            Some("Filter color themes…"),
            move |s, weak, _| {
                let selected = s.settings.appearance.palette(dark);
                themes.iter().copied().map(|theme| {
                    let weak = weak.clone();
                    MenuEntry::Item(Item::new(theme.label()).checked(theme == selected).on_click(move |window, cx| {
                        let _ = weak.update(cx, |s, cx| s.select_theme(theme, window, cx));
                    }))
                }).collect()
            },
            cx,
        )
    }

    fn appearance_switch(
        &self,
        id: &'static str,
        on: bool,
        change: fn(&mut Self, bool, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Switch::new(id).checked(on).on_click(cx.listener(move |s, on: &bool, window, cx| {
            change(s, *on, window, cx);
            let _ = s.settings.save();
            cx.notify();
        })).into_any_element()
    }

    fn set_mono_weight(&mut self, weight: u16, cx: &mut Context<Self>) {
        self.settings.mono_font_weight = (weight != 400).then_some(weight);
        let _ = self.settings.save();
        self.apply_typography(cx);
        cx.notify();
    }

    fn mono_weight_picker(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let current = self.settings.mono_font_weight.unwrap_or(400);
        let label = MONO_WEIGHTS.iter().find(|(w, _)| *w == current).map_or("Regular", |(_, n)| *n);
        self.popover_trigger(
            "pref-mono-weight",
            picker(colors, "pref-mono-weight-button", crate::theme::ui_font(), label.into()),
            Anchor::TopRight,
            CONTROL,
            None,
            move |_, weak, _| {
                MONO_WEIGHTS
                    .iter()
                    .map(|&(weight, name)| {
                        let weak = weak.clone();
                        MenuEntry::Item(Item::new(name).checked(current == weight).on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.set_mono_weight(weight, cx));
                        }))
                    })
                    .collect()
            },
            cx,
        )
    }

    fn font_size(&self, role: FontRole) -> f32 {
        match role {
            FontRole::Ui => self.settings.ui_font_size.unwrap_or(crate::theme::UI_SIZE),
            FontRole::Mono => self.settings.mono_font_size.unwrap_or(crate::theme::MONO_SIZE),
            FontRole::Editor => self.settings.editor_font_size.unwrap_or_else(|| self.font_size(FontRole::Mono)),
            FontRole::Terminal => self.settings.terminal_font_size.unwrap_or_else(|| self.font_size(FontRole::Mono)),
        }
    }

    fn set_font_size(&mut self, role: FontRole, size: Option<f32>, cx: &mut Context<Self>) {
        match role {
            FontRole::Ui => self.settings.ui_font_size = size,
            FontRole::Mono => self.settings.mono_font_size = size,
            FontRole::Editor => self.settings.editor_font_size = size,
            FontRole::Terminal => self.settings.terminal_font_size = size,
        }
        let _ = self.settings.save();
        self.apply_typography(cx);
        cx.notify();
    }

    fn font_size_picker(&self, role: FontRole, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let size = self.font_size(role);
        let (minus, plus, min, max) = match role {
            FontRole::Ui => ("pref-ui-size-minus", "pref-ui-size-plus", 11., 16.),
            FontRole::Mono => ("pref-mono-size-minus", "pref-mono-size-plus", 10., 16.),
            FontRole::Editor => ("pref-editor-size-minus", "pref-editor-size-plus", 10., 16.),
            FontRole::Terminal => ("pref-terminal-size-minus", "pref-terminal-size-plus", 10., 18.),
        };
        row()
            .w(px(CONTROL))
            .justify_end()
            .gap_1()
            .child(
                Button::new(minus)
                    .icon(IconName::Minus)
                    .ghost()
                    .xsmall()
                    .disabled(size <= min)
                    .on_click(cx.listener(move |s, _, _, cx| s.set_font_size(role, Some((size - 1.).max(min)), cx))),
            )
            .child(
                div()
                    .w(px(62.))
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .mono_font()
                    .text_size(px(crate::theme::scaled_mono(12.)))
                    .child(format!("{size:.0} px")),
            )
            .child(
                Button::new(plus)
                    .icon(IconName::Plus)
                    .ghost()
                    .xsmall()
                    .disabled(size >= max)
                    .on_click(cx.listener(move |s, _, _, cx| s.set_font_size(role, Some((size + 1.).min(max)), cx))),
            )
    }

    fn reset_typography(&mut self, cx: &mut Context<Self>) {
        self.settings.ui_font = None;
        self.settings.mono_font = None;
        self.settings.ui_font_size = None;
        self.settings.mono_font_size = None;
        self.settings.mono_font_weight = None;
        let _ = self.settings.save();
        self.apply_typography(cx);
        cx.notify();
    }

    fn apply_indentation(&mut self) {
        syntax::set_indentation(
            self.settings.tab_width.unwrap_or(syntax::DEFAULT_TAB_WIDTH),
            self.settings.indent_guides.unwrap_or(true),
        );
        // Open files hold their lines tab-expanded; lay them out again, from
        // the text they hold (an editor's may not be saved).
        for view in self.files.values_mut() {
            if let Ok(file) = view {
                *view = Ok(Rc::new(FileView::from_text(file.text.clone())));
            }
        }
    }

    fn set_tab_width(&mut self, width: usize, cx: &mut Context<Self>) {
        self.settings.tab_width = (width != syntax::DEFAULT_TAB_WIDTH).then_some(width);
        let _ = self.settings.save();
        self.apply_indentation();
        cx.notify();
    }

    fn set_indent_guides(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.indent_guides = (!on).then_some(false);
        let _ = self.settings.save();
        self.apply_indentation();
        cx.notify();
    }

    fn tab_width_picker(&self, cx: &mut Context<Self>) -> Div {
        let current = syntax::tab_width();
        TAB_WIDTHS.iter().fold(row().gap_4(), |row, &width| {
            row.child(
                Radio::new(("tab-width", width))
                    .label(width.to_string())
                    .checked(current == width)
                    .on_click(cx.listener(move |s, _, _, cx| s.set_tab_width(width, cx))),
            )
        })
    }

    fn indent_guides_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        row().child(Switch::new("indent-guides").checked(syntax::show_guides()).on_click(move |on, _, cx| {
            let on = *on;
            let _ = this.update(cx, |s, cx| s.set_indent_guides(on, cx));
        }))
    }

    fn set_notifications(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.notifications = (!on).then_some(false);
        let _ = self.settings.save();
        cx.notify();
    }

    fn notifications_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        let on = self.settings.notifications != Some(false);
        row().child(Switch::new("notifications").checked(on).on_click(move |on, _, cx| {
            let on = *on;
            let _ = this.update(cx, |s, cx| s.set_notifications(on, cx));
        }))
    }

    pub(super) fn set_missions(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.missions = (!on).then_some(false);
        let _ = self.settings.save();
        if !on {
            self.close_mission(cx);
        }
        cx.notify();
    }

    fn missions_switch(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.weak_entity();
        row().child(Switch::new("missions").checked(self.missions_on()).on_click(move |on, _, cx| {
            let on = *on;
            let _ = this.update(cx, |s, cx| s.set_missions(on, cx));
        }))
    }

    fn set_follow_up_mode(&mut self, mode: FollowUpMode, cx: &mut Context<Self>) {
        self.settings.follow_up_mode = mode;
        let _ = self.settings.save();
        cx.notify();
    }

    fn follow_up_picker(&self, cx: &mut Context<Self>) -> Div {
        let mode = self.settings.follow_up_mode;
        row()
            .gap_4()
            .child(
                Radio::new("follow-up-queue")
                    .label("Queue")
                    .checked(mode == FollowUpMode::Queue)
                    .on_click(cx.listener(|s, _, _, cx| s.set_follow_up_mode(FollowUpMode::Queue, cx))),
            )
            .child(
                Radio::new("follow-up-steer")
                    .label("Steer")
                    .checked(mode == FollowUpMode::Steer)
                    .on_click(cx.listener(|s, _, _, cx| s.set_follow_up_mode(FollowUpMode::Steer, cx))),
            )
    }

    fn set_confetti(&mut self, confetti: Confetti, cx: &mut Context<Self>) {
        self.settings.confetti = confetti;
        let _ = self.settings.save();
        if confetti != Confetti::Off {
            self.throw_confetti(cx);
        }
        cx.notify();
    }

    fn confetti_picker(&self, cx: &mut Context<Self>) -> Div {
        const CHOICES: [(Confetti, &str); 3] = [(Confetti::Button, "From the button"), (Confetti::Window, "Full window"), (Confetti::Off, "Off")];
        let colors = palette(cx);
        let label = CHOICES.iter().find(|(c, _)| *c == self.settings.confetti).map_or("", |(_, name)| name);
        self.popover_trigger(
            "pref-confetti",
            picker(colors, "pref-confetti-button", crate::theme::ui_font(), label.into()),
            Anchor::TopRight,
            CONTROL,
            None,
            |s, weak, _| {
                CHOICES
                    .iter()
                    .map(|&(mode, name)| {
                        let weak = weak.clone();
                        MenuEntry::Item(Item::new(name).checked(s.settings.confetti == mode).on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.set_confetti(mode, cx));
                        }))
                    })
                    .collect()
            },
            cx,
        )
    }

    fn voice_engine_picker(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let label = self.settings.voice_engine.label();
        self.popover_trigger(
            "pref-voice-engine",
            picker(colors, "pref-voice-engine-button", crate::theme::ui_font(), label.into()),
            Anchor::TopRight,
            CONTROL,
            None,
            |s, weak, _| {
                crate::settings::VoiceEngine::ALL
                    .iter()
                    .map(|&engine| {
                        let weak = weak.clone();
                        MenuEntry::Item(Item::new(engine.label()).checked(s.settings.voice_engine == engine).on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.settings.voice_engine = engine;
                                let _ = s.settings.save();
                                cx.notify();
                            });
                        }))
                    })
                    .collect()
            },
            cx,
        )
    }

    fn voice_sound_picker(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let label = self.settings.voice_sound.label();
        self.popover_trigger(
            "pref-voice-sound",
            picker(colors, "pref-voice-sound-button", crate::theme::ui_font(), label.into()),
            Anchor::TopRight,
            CONTROL,
            None,
            |s, weak, _| {
                crate::settings::VoiceSoundTheme::ALL
                    .iter()
                    .map(|&theme| {
                        let weak = weak.clone();
                        MenuEntry::Item(Item::new(theme.label()).checked(s.settings.voice_sound == theme).on_click(move |_, cx| {
                            // A taste of the chime picked.
                            if let Some(wav) = theme.start_wav() {
                                crate::voice::chime(wav);
                            }
                            let _ = weak.update(cx, |s, cx| {
                                s.settings.voice_sound = theme;
                                let _ = s.settings.save();
                                cx.notify();
                            });
                        }))
                    })
                    .collect()
            },
            cx,
        )
    }

    fn voice_handy_model_picker(&self, models: Vec<crate::voice::handy::HandyModel>, cx: &mut Context<Self>) -> Div {
        const AUTO: &str = "Auto (best streaming)";
        let colors = palette(cx);
        let label: SharedString = match self.settings.voice_handy_model.as_deref() {
            Some(name) => models.iter().find(|m| m.filename == name).map_or_else(|| name.to_string(), |m| m.display_name()).into(),
            None => AUTO.into(),
        };
        self.popover_trigger(
            "pref-voice-handy-model",
            picker(colors, "pref-voice-handy-model-button", crate::theme::ui_font(), label),
            Anchor::TopRight,
            CONTROL,
            None,
            move |s, weak, _| {
                let pick = |model: Option<String>, label: String| {
                    let checked = s.settings.voice_handy_model == model;
                    let weak = weak.clone();
                    MenuEntry::Item(Item::new(label).checked(checked).on_click(move |_, cx| {
                        let model = model.clone();
                        let _ = weak.update(cx, |s, cx| {
                            s.settings.voice_handy_model = model;
                            let _ = s.settings.save();
                            cx.notify();
                        });
                    }))
                };
                std::iter::once(pick(None, AUTO.into()))
                    .chain(models.iter().map(|m| {
                        let label = if m.streaming_hint { format!("{} (streaming)", m.display_name()) } else { m.display_name() };
                        pick(Some(m.filename.clone()), label)
                    }))
                    .collect()
            },
            cx,
        )
    }

    fn set_save_mode(&mut self, mode: SaveMode, cx: &mut Context<Self>) {
        self.settings.save_mode = mode;
        let _ = self.settings.save();
        cx.notify();
    }

    fn preview_tabs_switch(&self, cx: &mut Context<Self>) -> Div {
        div().debug_selector(|| "pref-preview-tabs".into()).child(
            Switch::new("preview-tabs")
                .checked(self.settings.preview_tabs.unwrap_or(true))
                .on_click(cx.listener(|s, enabled: &bool, _, cx| {
                    s.settings.preview_tabs = Some(*enabled);
                    if !enabled {
                        for tab in s.tabs.iter_mut().chain(s.views.values_mut().flat_map(|view| &mut view.tabs)) {
                            tab.preview = false;
                        }
                    }
                    let _ = s.settings.save();
                    cx.notify();
                })),
        )
    }

    fn save_mode_picker(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let label = self.settings.save_mode.name();
        self.popover_trigger(
            "pref-save-mode",
            picker(colors, "pref-save-mode-button", crate::theme::ui_font(), label.into()),
            Anchor::TopRight,
            CONTROL,
            None,
            |s, weak, _| {
                SaveMode::ALL
                    .iter()
                    .map(|&mode| {
                        let weak = weak.clone();
                        MenuEntry::Item(Item::new(mode.name()).checked(s.settings.save_mode == mode).on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.set_save_mode(mode, cx));
                        }))
                    })
                    .collect()
            },
            cx,
        )
    }

    fn save_delay_picker(&self, cx: &mut Context<Self>) -> Div {
        let current = self.save_delay().as_millis() as u64;
        SAVE_DELAYS.iter().fold(row().gap_4(), |row, &(ms, name)| {
            row.child(
                Radio::new(("save-delay", ms as usize))
                    .label(name)
                    .checked(current == ms)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.settings.save_delay_ms = (ms != DEFAULT_SAVE_DELAY).then_some(ms);
                        let _ = s.settings.save();
                        cx.notify();
                    })),
            )
        })
    }

    fn set_activity(&mut self, mode: ActivityMode, cx: &mut Context<Self>) {
        self.settings.activity = mode;
        let _ = self.settings.save();
        cx.notify();
    }

    fn activity_picker(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let label = ACTIVITY_MODES.iter().find(|(m, _)| *m == self.settings.activity).map_or("", |(_, n)| *n);
        self.popover_trigger(
            "pref-activity",
            picker(colors, "pref-activity-button", crate::theme::ui_font(), label.into()),
            Anchor::TopRight,
            CONTROL,
            None,
            |s, weak, _| {
                ACTIVITY_MODES
                    .iter()
                    .map(|&(mode, name)| {
                        let weak = weak.clone();
                        MenuEntry::Item(Item::new(name).checked(s.settings.activity == mode).on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.set_activity(mode, cx));
                        }))
                    })
                    .collect()
            },
            cx,
        )
    }

    /// The menu for one font: a default, suggestions that are installed, then everything.
    fn font_menu(&self, role: FontRole, weak: WeakEntity<Workspace>, cx: &App) -> Vec<MenuEntry> {
        let names = self.font_names.get_or_init(|| {
            let mut names: Vec<String> = cx.text_system().all_font_names().into_iter().filter(|n| !n.starts_with('.')).collect();
            names.sort_by_key(|n| n.to_lowercase());
            names.dedup();
            names
        });
        let current = match role {
            FontRole::Ui => self.settings.ui_font.clone(),
            FontRole::Mono => self.settings.mono_font.clone(),
            FontRole::Editor => self.settings.editor_font.clone(),
            FontRole::Terminal => self.settings.terminal_font.clone(),
        };
        let item = |label: String, family: Option<String>, preview: Option<String>| {
            let weak = weak.clone();
            let checked = current == family;
            let item = Item::new(label).checked(checked).on_click(move |_, cx| {
                let family = family.clone();
                let _ = weak.update(cx, |s, cx| s.set_font(role, family, cx));
            });
            // Suggestions preview themselves; the full list doesn't, as loading
            // every installed family just to open a menu is slow.
            MenuEntry::Item(match preview {
                Some(f) => item.font(f),
                None => item,
            })
        };
        let (default, default_family, suggested) = match role {
            FontRole::Ui => ("System default", SYSTEM_UI, SUGGESTED_UI),
            FontRole::Mono => (DEFAULT_MONO_LABEL, DEFAULT_MONO, SUGGESTED_MONO),
            FontRole::Editor | FontRole::Terminal => ("Same as code font", self.settings.mono_font.as_deref().unwrap_or(DEFAULT_MONO), SUGGESTED_MONO),
        };
        let mut out = vec![item(default.into(), None, Some(default_family.into()))];
        let installed: Vec<&str> = suggested.iter().copied().filter(|f| *f != default_family && names.iter().any(|n| n == f)).collect();
        if !installed.is_empty() {
            out.push(MenuEntry::Label("Suggested".into()));
            out.extend(installed.into_iter().map(|f| item(f.into(), Some(f.into()), Some(f.into()))));
        }
        out.push(MenuEntry::Separator);
        out.push(MenuEntry::Label("All installed fonts".into()));
        out.extend(names.iter().map(|n| item(n.clone(), Some(n.clone()), None)));
        out
    }

    fn font_picker(&self, role: FontRole, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let (anchor, id, family, label) = match role {
            FontRole::Ui => (
                "pref-ui-font",
                "pref-ui-font-button",
                crate::theme::ui_font(),
                self.settings.ui_font.clone().unwrap_or_else(|| "System default".into()),
            ),
            FontRole::Mono => (
                "pref-mono-font",
                "pref-mono-font-button",
                mono(),
                self.settings.mono_font.clone().unwrap_or_else(|| DEFAULT_MONO.into()),
            ),
            FontRole::Editor => (
                "pref-editor-font",
                "pref-editor-font-button",
                crate::theme::editor_family(),
                self.settings.editor_font.clone().unwrap_or_else(|| "Same as code font".into()),
            ),
            FontRole::Terminal => (
                "pref-terminal-font",
                "pref-terminal-font-button",
                crate::theme::terminal_family(),
                self.settings.terminal_font.clone().unwrap_or_else(|| "Same as code font".into()),
            ),
        };
        self.popover_trigger(
            anchor,
            picker(colors, id, family, label.into()),
            Anchor::TopRight,
            300.,
            Some("Search fonts…"),
            move |s, weak, cx| s.font_menu(role, weak, cx),
            cx,
        )
    }

    /// Prose in the interface font and highlighted code in the code font.
    fn font_preview(&self, colors: Palette) -> Div {
        let styles = syntax::cached("rust", SAMPLE);
        let code = syntax::lines(SAMPLE).into_iter().enumerate().map(|(n, line)| {
            let marks = styles.as_ref().and_then(|s| s.line(colors.dark, n)).unwrap_or_default();
            div().whitespace_nowrap().child(StyledText::new(line).with_highlights(marks))
        });
        col()
            .mt_5()
            .w(px(PAGE))
            .p_4()
            .gap_3()
            .rounded(px(8.))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.row_border))
            .child(label(colors, "Preview"))
            .child(
                div()
                    .w(px(PAGE - 34.))
                    .line_height(relative(1.55))
                    .child("The chat tab stays pinned; files and diffs open beside it. Opening one that is already open focuses its tab."),
            )
            .child(
                div()
                    .p_3()
                    .rounded(px(6.))
                    .bg(rgb(colors.background))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .mono_font()
                    .text_size(px(crate::theme::mono_size()))
                    .line_height(relative(1.5))
                    .text_color(rgb(colors.code))
                    .children(code),
            )
    }

    /// Every setting, in the order the pages list them.
    fn pref_rows(&self, cx: &mut Context<Self>) -> Vec<Row> {
        use Section::*;
        let row = |section, group, title, description, control: AnyElement| Row { section, group, title, description, control };
        let mut rows = vec![
            row(Appearance, "Theme", "Appearance", "Follow macOS or pin Chat to Light or Dark mode.", self.appearance_mode_pill(cx).into_any_element()),
            row(Appearance, "Theme", "Light palette", "Used when Chat is in light mode.", self.palette_picker(false, cx).into_any_element()),
            row(Appearance, "Theme", "Dark palette", "Used when Chat is in dark mode.", self.palette_picker(true, cx).into_any_element()),
            row(Appearance, "Theme", "Theme picker", "Preview palettes from the command launcher with ⌘K, then ⌘T.", ui::row()
                .gap_1()
                .child(Kbd::new(Keystroke::parse("cmd-k").expect("valid shortcut")))
                .child(Kbd::new(Keystroke::parse("cmd-t").expect("valid shortcut")))
                .into_any_element()),
            row(Appearance, "Theme", "Glass", "Let the blurred desktop show through the window in dark mode.", self.appearance_switch(
                "pref-glass", self.settings.glass != Some(false), |s, on, window, cx| {
                    s.settings.glass = Some(on);
                    s.apply_appearance(window, cx);
                }, cx)),
            row(Appearance, "Theme", "Snow", "Gentle snowfall across chat and a frosted drift above the composer.", self.appearance_switch(
                "pref-snow", self.settings.snow == Some(true), |s, on, _, _| s.settings.snow = on.then_some(true), cx)),
            row(Appearance, "Theme", "Shooting stars", "A twinkling starfield with occasional shooting stars.", self.appearance_switch(
                "pref-stars", self.settings.shooting_stars == Some(true), |s, on, _, _| s.settings.shooting_stars = on.then_some(true), cx)),
            row(Appearance, "Cursor", "Smooth cursor", "The text cursor glides to each new spot as you type or move it, instead of jumping there. In the composer, open files and every text field.", self.appearance_switch(
                "pref-smooth-caret", self.settings.smooth_caret, |s, on, _, _| {
                    s.settings.smooth_caret = on;
                    gpui_component::input::set_smooth_caret(on);
                }, cx)),
            row(Appearance, "Fonts", "Monospace-first UI", "Use your code font across the interface.", self.appearance_switch(
                "pref-monospace-ui", self.settings.monospace_ui, |s, on, _, cx| {
                    s.settings.monospace_ui = on;
                    s.apply_typography(cx);
                }, cx)),
            row(Appearance, "Fonts", "Interface font", "Everything outside code: the transcript, menus, tabs and panels.", self.font_picker(FontRole::Ui, cx).into_any_element()),
            row(Appearance, "Fonts", "Code font", "Code blocks in replies, open files, diffs and paths.", self.font_picker(FontRole::Mono, cx).into_any_element()),
            row(Appearance, "Fonts", "Interface font size", "The base size for chat text, controls, menus, tabs and panels.", self.font_size_picker(FontRole::Ui, cx).into_any_element()),
            row(Appearance, "Fonts", "Code font size", "The base size for code, paths and chip-style inlays.", self.font_size_picker(FontRole::Mono, cx).into_any_element()),
            row(Appearance, "Fonts", "Code font weight", "How heavy code, paths and chip-style inlays are drawn. Families without the weight use their nearest one.", self.mono_weight_picker(cx).into_any_element()),
            row(Appearance, "Terminal", "Terminal font", "Terminals. Follows the code font until you pick one.", self.font_picker(FontRole::Terminal, cx).into_any_element()),
            row(Appearance, "Terminal", "Terminal font size", "The size of terminal text; rows grow with it. Follows the code font size until you change it.", self.font_size_picker(FontRole::Terminal, cx).into_any_element()),
            row(Editor, "Font", "Editor font", "Open files and diffs. Follows the code font until you pick one.", self.font_picker(FontRole::Editor, cx).into_any_element()),
            row(Editor, "Font", "Editor font size", "The size of open files and diffs. Follows the code font size until you change it.", self.font_size_picker(FontRole::Editor, cx).into_any_element()),
            row(Editor, "Code", "Tab width", "How many columns a tab character spans in open files, diffs and code blocks.", self.tab_width_picker(cx).into_any_element()),
            row(Editor, "Code", "Indent guides", "Faint vertical lines at each indent level in open files and diffs.", self.indent_guides_switch(cx).into_any_element()),
            row(
                Editor,
                "Tabs",
                "Preview tabs",
                "Single-click a file in the Files sidebar to reuse a preview tab. Double-click to keep it open.",
                self.preview_tabs_switch(cx).into_any_element(),
            ),
            row(
                Editor,
                "Editing",
                "Save edits",
                chat_core::text!("When a file you're editing is written to disk. {} saves at any time.", keys("secondary-s")),
                self.save_mode_picker(cx).into_any_element(),
            ),
        ];
        if self.settings.save_mode == SaveMode::AfterDelay {
            rows.push(row(Editor, "Editing", "Save delay", "How long typing pauses before the file is saved.", self.save_delay_picker(cx).into_any_element()));
        }
        rows.push(row(Editor, "Git", "Confetti on push", "A little celebration when a push or sync lands: a burst from the push button, or a shower across the window.", self.confetti_picker(cx).into_any_element()));
        rows.extend([
            row(
                Chat,
                "Messages",
                "While the agent is working",
                "Queue waits for the current turn to finish. Steer sends the message to the running turn when the agent supports it.",
                self.follow_up_picker(cx).into_any_element(),
            ),
            row(
                Chat,
                "Messages",
                "Thinking and tool calls",
                "Summary shows them while the agent works, then folds them into one line at the end of the turn. Edits stay listed either way.",
                self.activity_picker(cx).into_any_element(),
            ),
            row(
                Chat,
                "Notifications",
                "Notify when a thread needs you",
                "A system notification when a turn finishes or the agent asks a question while its thread isn't on screen or Chat isn't in front. Click one to open the thread.",
                self.notifications_switch(cx).into_any_element(),
            ),
            row(
                Chat,
                "Power",
                "Stay awake while a thread runs",
                "Keeps the Mac from going to sleep on its own while an agent is working. The display can still dim and sleep, and closing the lid still puts the Mac to sleep.",
                self.appearance_switch("pref-keep-awake", self.settings.keep_awake != Some(false), |s, on, _, cx| {
                    s.settings.keep_awake = (!on).then_some(false);
                    s.sync_keep_awake(cx);
                }, cx),
            ),
            row(
                Chat,
                "Power",
                "Keep the screen on too",
                "While a thread runs, the display doesn't dim or sleep either, so the Mac won't lock itself then. Needs Stay awake on.",
                Switch::new("pref-keep-screen-on")
                    .checked(self.settings.keep_screen_on)
                    .disabled(self.settings.keep_awake == Some(false))
                    .on_click(cx.listener(|s, on: &bool, _, cx| {
                        s.settings.keep_screen_on = *on;
                        let _ = s.settings.save();
                        s.sync_keep_awake(cx);
                        cx.notify();
                    }))
                    .into_any_element(),
            ),
        ]);
        // Dictation runs on Apple's speech recognition, or Handy's models when it's installed.
        if self.voice_helper.is_some() {
            let handy = crate::voice::handy::find_handy_binary().is_some();
            let models = if handy { crate::voice::handy::discover_models() } else { Vec::new() };
            rows.push(row(
                Chat,
                "Voice",
                "Speech to text",
                if models.is_empty() {
                    "Dictation (⌃Space or the mic) uses macOS speech recognition, on this Mac. Install Handy and download a model to use its local models instead."
                } else {
                    "Dictation (⌃Space or the mic) uses Handy's local models when it can, or macOS speech recognition, both on this Mac."
                },
                self.voice_engine_picker(cx).into_any_element(),
            ));
            if !models.is_empty() {
                rows.push(row(
                    Chat,
                    "Voice",
                    "Handy model",
                    "Which downloaded Handy model dictation runs. Auto streams with Parakeet as you speak, then refines with Qwen3-ASR when you stop, if it's installed.",
                    self.voice_handy_model_picker(models, cx).into_any_element(),
                ));
            }
            rows.push(row(
                Chat,
                "Voice",
                "Start and stop chime",
                "A short sound when dictation starts listening and when it stops.",
                self.voice_sound_picker(cx).into_any_element(),
            ));
        }
        rows.extend([
            row(
                Chat,
                "Missions",
                "Missions",
                "Tiny memory games that arrive in the status bar's mail icon now and then while agents work, such as remembering a PIN until a few turns later.",
                self.missions_switch(cx).into_any_element(),
            ),
            row(
                Chat,
                "Build cache",
                "Debug build cache",
                "What Cargo keeps in target/debug of Chat's source checkout to rebuild quickly. Clearing it frees the space and keeps the built app; the next cargo run compiles everything again.",
                self.build_cache_control(BuildProfile::Debug, cx).into_any_element(),
            ),
            row(
                Chat,
                "Build cache",
                "Release build cache",
                "The same for target/release, which install-app.sh builds into. The installed app is untouched; the next install compiles everything again.",
                self.build_cache_control(BuildProfile::Release, cx).into_any_element(),
            ),
        ]);
        // A switch for each provider on the agent list. The last one on can't be turned off.
        for provider in crate::settings::ProviderId::ALL {
            if !self.settings.agents.iter().any(|a| crate::settings::ProviderId::of(a) == Some(provider)) {
                continue;
            }
            let on = self.settings.provider_enabled(provider);
            let last = on && !self.settings.can_disable_provider(provider);
            rows.push(row(
                Chat,
                "Providers",
                provider.name(),
                provider_description(provider),
                Switch::new(SharedString::from(format!("pref-provider-{}", provider.name())))
                    .checked(on)
                    .disabled(last)
                    .on_click(cx.listener(move |s, on: &bool, _, cx| {
                        if s.settings.set_provider_enabled(provider, *on) {
                            let _ = s.settings.save();
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
            ));
        }
        rows.extend([
            row(
                ChatGpt,
                "Account",
                "Continue with ChatGPT",
                "Connect OpenAI by signing in with ChatGPT. You sign in and approve it in your browser; threads set to the OpenAI agent then send their messages to OpenAI on your ChatGPT plan, counting against its limits. No API key is used.",
                self.chatgpt_primary(cx),
            ),
        ]);
        rows
    }

    /// The sidebar: search, then a row per section.
    fn prefs_sidebar(&self, searching: bool, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let mut nav = col().px_2().gap(px(2.));
        for section in Section::ALL {
            let on = !searching && self.prefs_section == section;
            nav = nav.child(
                row()
                    .id(SharedString::from(format!("prefs-section-{}", section.title())))
                    .h(px(30.))
                    .px_2()
                    .gap_2()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_color(rgb(if on { colors.text } else { colors.muted }))
                    .when(on, |s| s.bg(rgb(colors.selected)))
                    .when(!on, |s| s.hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text))))
                    .child(icon(section.icon()).size(px(14.)).text_color(rgb(if on { colors.blue } else { colors.muted })))
                    .child(section.title())
                    .on_click(cx.listener(move |s, _, window, cx| s.show_prefs_section(section, window, cx))),
            );
        }
        col()
            .w(px(SIDEBAR))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(colors.chrome))
            .border_r_1()
            .border_color(rgb(colors.border))
            .child(
                // A flex row the input grows across: its own full width is a
                // percentage, which doesn't resolve against this column.
                row().p_3().child(
                    gpui_component::input::Input::new(&self.prefs_search)
                        .small()
                        .flex_1()
                        .prefix(icon(IconName::Search).text_color(rgb(colors.muted)))
                        .cleanable(true),
                ),
            )
            .child(nav)
            .child(div().flex_1())
            .child(
                row()
                    .mx_3()
                    .py_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(rgb(colors.border))
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.quiet))
                    .child(Kbd::new(Keystroke::parse("escape").expect("valid keystroke")))
                    .child("to close"),
            )
    }

    /// The sidebar and page inside the settings dialog.
    fn preferences_view(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let query = self.prefs_search.read(cx).value().trim().to_lowercase();
        let searching = !query.is_empty();
        let rows = self.pref_rows(cx);
        let title = |text: String| div().pt_1().text_size(px(crate::theme::scaled_ui(20.))).font_weight(FontWeight::SEMIBOLD).child(text);
        let mut page = col().w(px(PAGE));
        if searching {
            let found: Vec<Row> = rows.into_iter().filter(|r| r.matches(&query)).collect();
            page = page.child(title("Search results".into()));
            if found.is_empty() {
                page = page.child(label(colors, format!("No settings match “{query}”.")).pt_4());
            }
            let mut last = None;
            for r in found {
                if last != Some(r.section) {
                    last = Some(r.section);
                    page = page.child(group(colors, &format!("{} · {}", r.section.title(), r.group)));
                }
                page = page.child(setting(colors, r.title, r.description, r.control));
            }
        } else {
            let section = self.prefs_section;
            page = page.child(title(section.title().into()));
            let mut last = None;
            for r in rows.into_iter().filter(|r| r.section == section) {
                if last != Some(r.group) {
                    if section == Section::Appearance && last == Some("Theme") {
                        page = page.child(self.theme_gallery(cx));
                    }
                    last = Some(r.group);
                    page = page.child(group(colors, r.group));
                }
                page = page.child(setting(colors, r.title, r.description, r.control));
            }
            if section == Section::ChatGpt {
                page = page.child(self.chatgpt_page(cx));
            }
            if section == Section::Permissions {
                page = page.child(self.permissions_page(cx));
            }
            if section == Section::Mcp {
                page = page.child(self.mcp_page(cx));
            }
            if section == Section::Appearance {
                let customised = self.settings.ui_font.is_some()
                    || self.settings.mono_font.is_some()
                    || self.settings.ui_font_size.is_some()
                    || self.settings.mono_font_size.is_some()
                    || self.settings.mono_font_weight.is_some();
                page = page.child(self.font_preview(colors)).child(row().pt_4().child(div().flex_1()).when(customised, |s| {
                    s.child(
                        Button::new("reset-fonts")
                            .label("Restore defaults")
                            .ghost()
                            .small()
                            .on_click(cx.listener(|s, _, _, cx| s.reset_typography(cx))),
                    )
                }));
            }
        }
        let main = col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                row()
                    .h(px(48.))
                    .flex_shrink_0()
                    .pl(px(32.))
                    .pr_3()
                    .gap_2()
                    .child(div().flex_1())
                    .child(
                        Button::new("edit-settings-file")
                            .label("Edit in settings.json")
                            .outline()
                            .small()
                            .on_click(cx.listener(|s, _, w, cx| s.edit_settings_file(w, cx))),
                    )
                    .child(icon_button("close-settings", IconName::Close, "Close Settings · Esc")
                        .debug_selector(|| "close-settings".into())
                        .on_click(cx.listener(|s, _, window, cx| s.close_prefs(window, cx)))),
            )
            .child(
                div()
                    .id("prefs-content")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll().map(own_axis)
                    .track_scroll(&self.prefs_page_scroll)
                    .px(px(32.))
                    .pb(px(32.))
                    .child(page),
            );
        row().size_full().min_h_0().child(self.prefs_sidebar(searching, cx)).child(main)
    }
    pub(super) fn preferences_overlay(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.prefs_open && self.prefs_motion.finished() {
            return None;
        }
        let visible = self.prefs_motion.frame(window);
        let colors = palette(cx);
        let scrim = div().id("prefs-scrim").absolute().inset_0().occlude().flex()
            .items_center().justify_center().bg(hsla(0., 0., 0., 0.38 * visible))
            .track_focus(&self.prefs_focus)
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                if e.keystroke.key == "escape" {
                    cx.stop_propagation();
                    s.close_prefs(window, cx);
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|s, _, window, cx| s.close_prefs(window, cx)))
            .child(
                div().id("preferences-dialog").debug_selector(|| "preferences-dialog".into())
                    .relative().top(px(20. * (1. - visible))).opacity(visible)
                    .w(px(SIDEBAR + PAGE + 80.)).max_w(relative(0.94))
                    .h(px(640.)).max_h(relative(0.92))
                    .bg(rgb(colors.background)).border_1().border_color(rgb(colors.border))
                    .rounded(px(12.)).overflow_hidden().shadow_xl()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.preferences_view(cx)),
            )
            .when(!self.prefs_open, |s| s.child(div().absolute().inset_0().occlude()));
        Some(deferred(scrim).with_priority(1).into_any_element())
    }
}
