//! The ⌘ K panel: one box to jump to a tab, a thread or a project, or to run
//! any of the app's commands. With nothing typed it offers the open tabs, the
//! threads touched last and every command; typing ranks them all together.
//! Starting with `#` searches the project's symbols instead, and `@` the
//! current file's, through its language servers.
use super::{ui::*, *};
use crate::lsp::Client;
use crate::settings::ColorTheme;
use futures::FutureExt;
use lsp_types::{
    DocumentSymbolParams, DocumentSymbolResponse, OneOf, Range as LspRange, SymbolKind, TextDocumentIdentifier, WorkspaceSymbolParams,
    WorkspaceSymbolResponse,
    request::{DocumentSymbolRequest, WorkspaceSymbolRequest},
};
use std::sync::Arc;
use crate::icons::Glyph;
use gpui_component::{Icon, IconName, input::{Input, InputState}, kbd::Kbd, scroll::ScrollableElement};

/// Rows the panel lists at most once something is typed.
const SHOWN: usize = 40;
/// Threads offered with nothing typed.
const RECENT_THREADS: usize = 6;
/// A row's height in the list.
const ROW: f32 = 30.;
/// The most the list may take of the panel's height, below the box to type in.
const LIST_MAX: f32 = 398.;
/// The line under the symbols saying servers are still at work.
const FOOTER: f32 = 26.;
/// How long typing rests before the servers are asked.
pub(super) const SYMBOL_DELAY: Duration = Duration::from_millis(120);
/// How often a search asks again while a server is starting or indexing.
const RECHECK: Duration = Duration::from_secs(1);
/// How long a search waits for a server that's still starting.
const SERVER_WAIT: Duration = Duration::from_secs(10 * 60);

pub(super) struct Launcher {
    pub input: Entity<InputState>,
    pub open: bool,
    pub selected: usize,
    pub scroll: ScrollHandle,
    pub symbols: Symbols,
    themes: Option<ThemeFilter>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ThemeFilter { All, Light, Dark }

/// Symbols the servers found for what's typed after `#` or `@`.
#[derive(Default)]
pub(super) struct Symbols {
    /// What `found` answers: `#` and the query, or `@` and the file.
    key: Option<String>,
    pub found: Rc<Vec<Found>>,
    /// Which of `found` to list for what's typed, best first. Kept, not
    /// worked out each frame: a file can have thousands.
    pub shown: Rc<Vec<usize>>,
    /// The list draws only the rows in view.
    pub scroll: UniformListScrollHandle,
    /// Why there's nothing to list (yet).
    pub note: Option<SharedString>,
    /// Servers still starting or indexing, whose answers may grow.
    pub pending: Option<SharedString>,
    task: Option<Task<()>>,
}

#[derive(Clone)]
pub(super) struct Found {
    pub name: String,
    pub kind: SymbolKind,
    pub container: Option<String>,
    /// The server that found it, which knows its positions' encoding.
    pub server: u64,
    pub path: PathBuf,
    pub range: LspRange,
    /// What it is and where, as listed after its name.
    pub detail: SharedString,
}

/// What the box is searching, by the first character typed.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode<'a> {
    Everything(&'a str),
    Workspace(&'a str),
    File(&'a str),
}

fn mode(value: &str) -> Mode<'_> {
    let value = value.trim_start();
    if let Some(rest) = value.strip_prefix('#') {
        Mode::Workspace(rest.trim())
    } else if let Some(rest) = value.strip_prefix('@') {
        Mode::File(rest.trim())
    } else {
        Mode::Everything(value)
    }
}

fn kind_name(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::FILE => "file",
        SymbolKind::MODULE => "module",
        SymbolKind::NAMESPACE => "namespace",
        SymbolKind::PACKAGE => "package",
        SymbolKind::CLASS => "class",
        SymbolKind::METHOD => "method",
        SymbolKind::PROPERTY => "property",
        SymbolKind::FIELD => "field",
        SymbolKind::CONSTRUCTOR => "constructor",
        SymbolKind::ENUM => "enum",
        SymbolKind::INTERFACE => "interface",
        SymbolKind::FUNCTION => "function",
        SymbolKind::VARIABLE => "variable",
        SymbolKind::CONSTANT => "constant",
        SymbolKind::STRING => "string",
        SymbolKind::NUMBER => "number",
        SymbolKind::BOOLEAN => "boolean",
        SymbolKind::ARRAY => "array",
        SymbolKind::OBJECT => "object",
        SymbolKind::KEY => "key",
        SymbolKind::NULL => "null",
        SymbolKind::ENUM_MEMBER => "variant",
        SymbolKind::STRUCT => "struct",
        SymbolKind::EVENT => "event",
        SymbolKind::OPERATOR => "operator",
        SymbolKind::TYPE_PARAMETER => "type parameter",
        _ => "symbol",
    }
}

/// A symbol kind's mark and colour, alike for kinds alike: callables blue,
/// types amber, contracts green, enums orange, constants pink, values rose.
fn kind_look(kind: SymbolKind, colors: Palette) -> (Icon, u32) {
    match kind {
        SymbolKind::FUNCTION | SymbolKind::METHOD | SymbolKind::CONSTRUCTOR | SymbolKind::OPERATOR => (Glyph::SquareFunction.into(), colors.blue),
        SymbolKind::CLASS | SymbolKind::STRUCT | SymbolKind::OBJECT => (Glyph::Package.into(), colors.amber),
        SymbolKind::INTERFACE => (Glyph::Diamond.into(), colors.green),
        SymbolKind::TYPE_PARAMETER => (Glyph::TypeParam.into(), colors.green),
        SymbolKind::ENUM => (Glyph::List.into(), colors.orange),
        SymbolKind::ENUM_MEMBER => (Glyph::CircleDot.into(), colors.orange),
        SymbolKind::CONSTANT | SymbolKind::STRING | SymbolKind::NUMBER | SymbolKind::BOOLEAN | SymbolKind::NULL => (Glyph::Pi.into(), colors.pink),
        SymbolKind::FIELD | SymbolKind::PROPERTY | SymbolKind::KEY | SymbolKind::EVENT => (Glyph::Tag.into(), colors.rose),
        SymbolKind::VARIABLE | SymbolKind::ARRAY => (Glyph::Variable.into(), colors.rose),
        SymbolKind::MODULE | SymbolKind::NAMESPACE | SymbolKind::PACKAGE => (Glyph::Braces.into(), colors.muted),
        SymbolKind::FILE => (Glyph::FileCode.into(), colors.muted),
        _ => (Glyph::Tag.into(), colors.muted),
    }
}

/// A workspace search's answer, flattened.
fn from_workspace(server: u64, found: Option<WorkspaceSymbolResponse>) -> Vec<Found> {
    match found {
        None => Vec::new(),
        Some(WorkspaceSymbolResponse::Flat(symbols)) => symbols
            .into_iter()
            .filter_map(|s| {
                let path = crate::lsp::path(&s.location.uri)?;
                Some(Found { name: s.name, kind: s.kind, container: s.container_name, server, path, range: s.location.range, detail: SharedString::default() })
            })
            .collect(),
        Some(WorkspaceSymbolResponse::Nested(symbols)) => symbols
            .into_iter()
            .filter_map(|s| {
                // A symbol without a range has to be resolved first; its file's top will do.
                let (uri, range) = match s.location {
                    OneOf::Left(l) => (l.uri, l.range),
                    OneOf::Right(l) => (l.uri, LspRange::default()),
                };
                let path = crate::lsp::path(&uri)?;
                Some(Found { name: s.name, kind: s.kind, container: s.container_name, server, path, range, detail: SharedString::default() })
            })
            .collect(),
    }
}

/// A file's symbols in the order they appear, nested ones named by what holds them.
fn from_document(server: u64, path: &Path, found: Option<DocumentSymbolResponse>) -> Vec<Found> {
    fn walk(server: u64, path: &Path, container: Option<&str>, symbols: Vec<lsp_types::DocumentSymbol>, out: &mut Vec<Found>) {
        for s in symbols {
            out.push(Found {
                name: s.name.clone(),
                kind: s.kind,
                container: container.map(str::to_string),
                server,
                path: path.to_path_buf(),
                range: s.selection_range,
                detail: SharedString::default(),
            });
            if let Some(children) = s.children {
                walk(server, path, Some(&s.name), children, out);
            }
        }
    }
    let mut out = Vec::new();
    match found {
        None => {}
        Some(DocumentSymbolResponse::Flat(symbols)) => {
            out = symbols
                .into_iter()
                .map(|s| Found {
                    name: s.name,
                    kind: s.kind,
                    container: s.container_name,
                    server,
                    path: path.to_path_buf(),
                    range: s.location.range,
                    detail: SharedString::default(),
                })
                .collect();
        }
        Some(DocumentSymbolResponse::Nested(symbols)) => walk(server, path, None, symbols, &mut out),
    }
    out.sort_by_key(|f| (f.range.start.line, f.range.start.character));
    out
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search tabs, threads and commands, # for symbols, @ in this file…"));
        cx.subscribe_in(&input, window, |s, _, e: &gpui_component::input::InputEvent, window, cx| {
            if let gpui_component::input::InputEvent::Change = e {
                if s.launcher.themes.is_some() {
                    s.select_current_theme_row(window, cx);
                } else {
                    s.launcher.selected = 0;
                    s.launcher.scroll.scroll_to_item(0);
                    s.refresh_symbols(cx);
                    s.rank_symbols(cx);
                }
                cx.notify();
            }
        })
        .detach();
        Self { input, open: false, selected: 0, scroll: ScrollHandle::new(), symbols: Symbols::default(), themes: None }
    }
}

enum Target {
    Command(Box<dyn Action>),
    ThemePicker,
    Theme(ColorTheme),
    /// A tab of the current project, by its id.
    Tab(usize),
    /// A thread by its project's index and its own id.
    Thread(usize, usize),
    Project(usize),
    /// A symbol: the server that found it, its file and where it is there.
    Symbol(u64, PathBuf, LspRange),
}

struct Item {
    icon: Icon,
    name: String,
    detail: String,
    target: Target,
    /// The heading it's listed under while nothing is typed.
    section: &'static str,
}

/// The app's commands as the panel names them.
fn commands() -> Vec<(&'static str, Icon, Box<dyn Action>)> {
    vec![
        ("New Thread", Glyph::Compose.into(), Box::new(NewThread)),
        ("Open Claude Code Session…", Glyph::Claude.into(), Box::new(OpenClaudeSessions)),
        ("Open Terminal", Glyph::Terminal.into(), Box::new(OpenTerminal)),
        ("Open Browser", Glyph::Globe.into(), Box::new(OpenBrowser)),
        ("Go to File", IconName::Search.into(), Box::new(FindInFiles)),
        ("Go to Symbol", Glyph::Braces.into(), Box::new(GoToSymbol)),
        ("Go to Symbol in File", Glyph::Braces.into(), Box::new(GoToSymbolInFile)),
        ("Find in Thread", IconName::Search.into(), Box::new(FindInThread)),
        ("Add Project", Glyph::FolderPlus.into(), Box::new(AddProject)),
        ("Show Context", Glyph::Gauge.into(), Box::new(ShowContext)),
        ("Show Changes", Glyph::FileDiff.into(), Box::new(ShowChanges)),
        ("Show Files", Glyph::Files.into(), Box::new(ShowFiles)),
        ("Show Integrations", Glyph::Plug.into(), Box::new(ShowIntegrations)),
        ("Toggle Threads Sidebar", IconName::PanelLeft.into(), Box::new(ToggleThreads)),
        ("Toggle Side Panel", IconName::PanelRight.into(), Box::new(ToggleSide)),
        ("Toggle Word Wrap", Glyph::FileText.into(), Box::new(ToggleWordWrap)),
        ("Next Tab", IconName::ChevronRight.into(), Box::new(NextTab)),
        ("Previous Tab", IconName::ChevronLeft.into(), Box::new(PreviousTab)),
        ("Close Tab", IconName::Close.into(), Box::new(CloseTab)),
        ("Go Back", IconName::ArrowLeft.into(), Box::new(GoBack)),
        ("Go Forward", IconName::ArrowRight.into(), Box::new(GoForward)),
        ("Preferences", crate::icons::Glyph::Settings.into(), Box::new(OpenPreferences)),
        ("Quit", IconName::Close.into(), Box::new(Quit)),
    ]
}

/// How well `query` (lowercase, no spaces) fits `text`: its characters in
/// order, scoring runs, word starts and a match at the very start.
fn score(query: &[char], text: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let mut score = 0;
    let mut last: Option<usize> = None;
    let mut from = 0;
    for q in query {
        let i = from + text[from..].iter().position(|c| c == q)?;
        if last.is_some_and(|l| i == l + 1) {
            score += 8;
        }
        if i == 0 || !text[i - 1].is_alphanumeric() {
            score += 10;
        }
        last = Some(i);
        from = i + 1;
    }
    if text.iter().collect::<String>().starts_with(&query.iter().collect::<String>()) {
        score += 30;
    }
    Some(score - text.len() as i32 / 8)
}

impl Workspace {
    pub(super) fn open_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.launcher.open {
            return self.close_launcher(window, cx);
        }
        self.launcher.open = true;
        self.remember_focus(window, cx);
        self.launcher.selected = 0;
        self.launcher.scroll.scroll_to_item(0);
        self.launcher.input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// Open the panel with `prefix` typed, as for symbols (`#`, `@`).
    pub(super) fn open_launcher_with(&mut self, prefix: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.launcher.open {
            self.open_launcher(window, cx);
        }
        if self.launcher.themes.take().is_some() {
            self.apply_appearance(window, cx);
        }
        self.launcher.input.update(cx, |s, cx| {
            s.set_value(prefix.to_string(), window, cx);
            s.focus(window, cx);
        });
        self.refresh_symbols(cx);
        self.rank_symbols(cx);
        cx.notify();
    }

    pub(super) fn close_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.launcher.themes.take().is_some() {
            self.apply_appearance(window, cx);
        }
        self.launcher.symbols = Symbols::default();
        self.launcher.open = false;
        self.give_back_focus(window, cx);
        cx.notify();
    }

    pub(super) fn open_theme_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.launcher.open {
            self.open_launcher(window, cx);
        }
        self.launcher.themes = Some(ThemeFilter::All);
        self.launcher.input.update(cx, |input, cx| {
            if !input.value().is_empty() {
                input.set_value("", window, cx);
            }
            input.focus(window, cx);
        });
        self.select_current_theme_row(window, cx);
        cx.notify();
    }

    fn select_current_theme_row(&mut self, window: &Window, cx: &App) {
        let appearance = self.settings.appearance;
        let dark = crate::theme::resolved_dark(appearance.appearance_mode, window.appearance());
        let current = appearance.palette(dark);
        self.launcher.selected = if self.launcher.input.read(cx).value().trim().is_empty() {
            self.launcher_items(cx).iter().position(|item| {
                matches!(item.target, Target::Theme(theme) if theme == current)
            }).unwrap_or(0)
        } else {
            0
        };
        self.launcher.scroll.scroll_to_item(self.launcher.selected);
    }

    fn theme_items(&self, filter: ThemeFilter, query: &[char]) -> Vec<Item> {
        let mut items = Vec::new();
        for (kind, section, glyph, themes) in [
            (ThemeFilter::Light, "Light Themes", IconName::Sun, ColorTheme::LIGHT),
            (ThemeFilter::Dark, "Dark Themes", IconName::Moon, ColorTheme::DARK),
        ] {
            if filter != ThemeFilter::All && filter != kind {
                continue;
            }
            let selected = self.settings.appearance.palette(kind == ThemeFilter::Dark);
            let mut group: Vec<_> = themes.iter().filter_map(|&theme| {
                let rank = score(query, theme.label())?;
                Some((rank, Item {
                    icon: glyph.clone().into(),
                    name: theme.label().into(),
                    detail: if selected == theme { "Saved palette".into() } else { String::new() },
                    target: Target::Theme(theme),
                    section,
                }))
            }).collect();
            if !query.is_empty() {
                group.sort_by(|a, b| b.0.cmp(&a.0));
            }
            items.extend(group.into_iter().map(|(_, item)| item));
        }
        items
    }

    /// Everything the panel offers for what's typed, best first.
    fn launcher_items(&self, cx: &App) -> Vec<Item> {
        let query: Vec<char> = self.launcher.input.read(cx).value().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
        if let Some(filter) = self.launcher.themes {
            return self.theme_items(filter, &query);
        }
        if self.symbol_mode(cx) {
            return Vec::new();
        }
        let many_projects = self.projects.len() > 1;
        let mut items = Vec::new();
        for t in self.tabs.iter().enumerate().filter(|(i, t)| *i != self.active && t.kind != TabKind::Chat).map(|(_, t)| t) {
            let (name, detail) = self.tab_name(&t.kind, cx);
            items.push(Item { icon: chrome::tab_glyph(&t.kind), name, detail, target: Target::Tab(t.id), section: "Open tabs" });
        }
        let mut threads: Vec<(Option<i64>, usize, &Thread)> = self
            .projects
            .iter()
            .enumerate()
            .flat_map(|(p, project)| project.threads.iter().map(move |t| (t.last_active(), p, t)))
            .filter(|(_, p, t)| !t.is_blank() && !(*p == self.project && self.current_thread().is_some_and(|c| c.id == t.id)))
            .collect();
        threads.sort_by(|a, b| b.0.cmp(&a.0));
        if query.is_empty() {
            threads.truncate(RECENT_THREADS);
        }
        for (_, p, t) in threads {
            let detail = if many_projects { self.projects[p].name.clone() } else { String::new() };
            let icon = chrome::agent_glyph(self.settings.agents.get(t.agent));
            items.push(Item { icon, name: t.title.to_string(), detail, target: Target::Thread(p, t.id), section: "Recent threads" });
        }
        for (name, icon, action) in commands() {
            items.push(Item { icon, name: name.into(), detail: String::new(), target: Target::Command(action), section: "Commands" });
        }
        items.push(Item {
            icon: IconName::Palette.into(), name: "Change Color Theme…".into(), detail: String::new(),
            target: Target::ThemePicker, section: "Commands",
        });
        if !query.is_empty() {
            for (i, project) in self.projects.iter().enumerate().filter(|(i, _)| *i != self.project) {
                items.push(Item {
                    icon: IconName::Folder.into(),
                    name: project.name.clone(),
                    detail: "Project".into(),
                    target: Target::Project(i),
                    section: "Projects",
                });
            }
            let mut ranked: Vec<(i32, Item)> = items.into_iter().filter_map(|item| score(&query, &item.name).map(|s| (s, item))).collect();
            // Stable: on a tie, the order above (tabs, threads, commands) holds.
            ranked.sort_by(|a, b| b.0.cmp(&a.0));
            items = ranked.into_iter().take(SHOWN).map(|(_, item)| item).collect();
        }
        items
    }

    pub(super) fn launcher_step(&mut self, step: isize, window: &Window, cx: &mut Context<Self>) {
        let symbols = self.symbol_mode(cx);
        let n = if symbols { self.launcher.symbols.shown.len() } else { self.launcher_items(cx).len() };
        if n == 0 {
            return;
        }
        self.launcher.selected = (self.launcher.selected as isize + step).rem_euclid(n as isize) as usize;
        if symbols {
            self.launcher.symbols.scroll.scroll_to_item(self.launcher.selected, ScrollStrategy::Top);
        } else {
            self.launcher.scroll.scroll_to_item(self.launcher.selected);
            if self.launcher.themes.is_some()
                && let Some(Item { target: Target::Theme(theme), .. }) = self.launcher_items(cx).get(self.launcher.selected)
            {
                self.preview_theme(*theme, window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn launcher_pick(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let index = index.unwrap_or(self.launcher.selected);
        let target = if self.symbol_mode(cx) {
            let symbols = &self.launcher.symbols;
            let Some(f) = symbols.shown.get(index).map(|&i| &symbols.found[i]) else { return };
            Target::Symbol(f.server, f.path.clone(), f.range)
        } else {
            let mut items = self.launcher_items(cx);
            if index >= items.len() {
                return;
            }
            items.swap_remove(index).target
        };
        if matches!(target, Target::ThemePicker) {
            self.open_theme_picker(window, cx);
            return;
        }
        if let Target::Theme(theme) = target {
            self.launcher.themes = None;
            self.close_launcher(window, cx);
            self.select_theme(theme, window, cx);
            return;
        }
        // What's picked decides where focus goes; what had it may not be
        // showing any more.
        self.return_focus = Some(self.focus.clone());
        self.close_launcher(window, cx);
        match target {
            Target::ThemePicker | Target::Theme(_) => unreachable!(),
            Target::Command(action) => window.dispatch_action(action, cx),
            Target::Tab(id) => {
                if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                    self.active = i;
                    self.focus_terminal(cx);
                }
            }
            Target::Thread(project, id) => {
                self.select_project(project, cx);
                if let Some(i) = self.current_project().threads.iter().position(|t| t.id == id) {
                    self.select_thread(i, cx);
                }
            }
            Target::Project(project) => self.select_project(project, cx),
            Target::Symbol(server, path, range) => {
                let origin = self.here(cx);
                self.jump(server, origin, path, range, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn launcher_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let items = self.launcher_items(cx);
        let typed = !self.launcher.input.read(cx).value().trim().is_empty();
        let selected = self.launcher.selected.min(items.len().saturating_sub(1));
        let small = px(crate::theme::scaled_ui(11.));
        let mut list = col().py_1();
        let mut section = "";
        for (i, item) in items.iter().enumerate() {
            let heading = (!typed && item.section != section).then(|| {
                section = item.section;
                label(colors, item.section).px_3().pt(px(if i == 0 { 2. } else { 8. })).pb_1().text_size(small).text_color(rgb(colors.quiet))
            });
            let shortcut = match &item.target {
                Target::Command(action) => Kbd::binding_for_action(action.as_ref(), None, window),
                Target::ThemePicker => Some(Kbd::new(Keystroke::parse("cmd-t").expect("valid shortcut"))),
                _ => None,
            };
            let theme = match item.target {
                Target::Theme(theme) => Some(theme),
                _ => None,
            };
            let detail = (!item.detail.is_empty()).then(|| (SharedString::from(item.detail.clone()), Hsla::from(rgb(colors.quiet))));
            let row = row()
                .id(("launcher-item", i))
                .h(px(30.))
                .mx_1()
                .px_2()
                .gap(px(8.))
                .rounded(px(6.))
                .cursor_pointer()
                .when(i == selected, |s| s.bg(rgb(colors.selected)))
                .when(i != selected, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                .child(icon(item.icon.clone()).text_color(rgb(colors.muted)))
                .child(line_with_detail(item.name.clone(), detail, 18.).flex_1().min_w_0())
                .when_some(shortcut, |s, kbd| s.child(kbd))
                .when_some(theme, |s, theme| s.on_hover(cx.listener(move |s, hovered: &bool, window, cx| {
                    if *hovered && s.launcher.selected != i {
                        s.launcher.selected = i;
                        s.preview_theme(theme, window, cx);
                        cx.notify();
                    }
                })))
                .on_click(cx.listener(move |s, _, window, cx| s.launcher_pick(Some(i), window, cx)));
            list = list.child(col().children(heading).child(row));
        }
        let symbols = self.symbol_mode(cx);
        if symbols && !self.launcher.symbols.shown.is_empty() {
            return self.launcher_frame(self.symbol_list(cx), colors, cx);
        }
        if items.is_empty() {
            let note = if symbols { self.launcher.symbols.note.clone() } else { None };
            list = list.child(label(colors, note.unwrap_or("Nothing matches.".into())).px_3().py_2().text_color(rgb(colors.muted)));
        }
        let list = div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(div().id("launcher-items").size_full().overflow_y_scroll().map(own_axis).track_scroll(&self.launcher.scroll).child(list))
            .vertical_scrollbar(&self.launcher.scroll)
            .into_any_element();
        self.launcher_frame(list, colors, cx)
    }

    /// The panel around a list: the box to type in above it.
    fn launcher_frame(&self, list: AnyElement, colors: Palette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(72.))
            .on_mouse_down(MouseButton::Left, cx.listener(|s, _, window, cx| s.close_launcher(window, cx)))
            .child(
                col()
                    .id("launcher")
                    .key_context("Launcher")
                    .w(px(560.))
                    .max_h(px(440.))
                    .bg(rgb(colors.popover))
                    .border_1()
                    .border_color(rgb(colors.popover_border))
                    .rounded(px(10.))
                    .shadow_lg()
                    .overflow_hidden()
                    .debug_selector(|| "launcher".into())
                    // Clicks inside stay inside.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        row()
                            .flex_shrink_0()
                            .h(px(40.))
                            .px_3()
                            .border_b_1()
                            .border_color(rgb(colors.border))
                            .child(
                                Input::new(&self.launcher.input)
                                    .flex_1()
                                    .appearance(false)
                                    .prefix(icon(IconName::Search).text_color(rgb(colors.muted))),
                            ),
                    )
                    .when_some(self.launcher.themes, |s, current| s.child(
                        row().px_3().py_1().gap_1().children([
                            (ThemeFilter::All, "All"),
                            (ThemeFilter::Light, "Light"),
                            (ThemeFilter::Dark, "Dark"),
                        ].into_iter().map(|(filter, name)| {
                            label(colors, name).id(("theme-filter", filter as usize)).px_2().py_1().rounded(px(5.))
                                .debug_selector(move || format!("theme-filter:{name}"))
                                .cursor_pointer()
                                .when(filter == current, |s| s.bg(rgb(colors.selected)).text_color(rgb(colors.text)))
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.launcher.themes = Some(filter);
                                    s.launcher.selected = 0;
                                    s.launcher.scroll.scroll_to_item(0);
                                    cx.notify();
                                }))
                        })),
                    ))
                    .child(list)
                    .children(self.symbol_footer(colors, cx)),
            )
            .into_any_element()
    }

    /// Under the symbols: which servers are still starting or indexing, so a
    /// short list doesn't pass for all there is.
    fn symbol_footer(&self, colors: Palette, cx: &App) -> Option<Div> {
        let pending = self.launcher.symbols.pending.clone().filter(|_| self.symbol_mode(cx))?;
        Some(
            row()
                .flex_shrink_0()
                .h(px(FOOTER))
                .px_3()
                .gap(px(6.))
                .border_t_1()
                .border_color(rgb(colors.border))
                .text_size(px(crate::theme::scaled_ui(11.)))
                .text_color(rgb(colors.quiet))
                .debug_selector(|| "launcher-pending".into())
                // The loader turns while they work.
                .child(div().flex_shrink_0().with_animation("launcher-pending-spin", Animation::new(Duration::from_secs(1)).repeat(), move |d, t| {
                    d.child(icon(IconName::LoaderCircle).size(px(12.)).text_color(rgb(colors.quiet)).rotate(percentage(t)))
                }))
                .child(div().flex_1().min_w_0().truncate().child(format!("{pending} — more symbols may follow"))),
        )
    }
}

// ── Symbols ─────────────────────────────────────────────────────────────────

impl Workspace {
    /// The file `@` searches: the one in the current tab.
    fn symbol_file(&self) -> Option<PathBuf> {
        match &self.tabs.get(self.active)?.kind {
            TabKind::File(path) | TabKind::Diff(path) | TabKind::GitDiff(path, _) => Some(path.clone()),
            _ => None,
        }
    }

    /// The servers `@` or `#` asks: the ready one with `file` open, else every
    /// ready one working on the current project. Also what those still on
    /// their way are doing ("rust-analyzer · Indexing 40%"); a server that's
    /// loading answers with what it has so far, often nothing.
    fn symbol_servers(&self, file: Option<&Path>) -> (Vec<(u64, Arc<Client>)>, Vec<String>) {
        let roots = self.current_project().roots();
        let ours = |s: &crate::lsp::Server| match file {
            Some(path) => s.has(path),
            None => roots.iter().any(|r| s.root.starts_with(r) || r.starts_with(&s.root)),
        };
        let mut servers: Vec<_> = self.servers.all.iter().filter(|(_, s)| ours(s)).collect();
        servers.sort_by_key(|(id, _)| **id);
        let mut ready = Vec::new();
        let mut pending = Vec::new();
        for (id, server) in servers {
            let name = &server.spec.name;
            match (&server.status, &server.client) {
                (crate::lsp::Status::Ready, Some(client)) => {
                    ready.push((*id, client.clone()));
                    if let Some(work) = server.busy() {
                        pending.push(format!("{name} · {work}"));
                    }
                }
                (crate::lsp::Status::Starting, _) => pending.push(format!("{name} starting…")),
                (crate::lsp::Status::Installing, _) => pending.push(format!("{name} installing…")),
                _ => {}
            }
        }
        if file.is_some() {
            ready.truncate(1);
        }
        (ready, pending)
    }

    /// Ask the servers again when what's typed calls for it: each workspace
    /// query, or each file's symbols once (they're filtered here).
    pub(super) fn refresh_symbols(&mut self, cx: &mut Context<Self>) {
        let value = self.launcher.input.read(cx).value().to_string();
        let (key, query) = match mode(&value) {
            Mode::Everything(_) => {
                self.launcher.symbols = Symbols::default();
                return;
            }
            Mode::Workspace(query) => (format!("#{query}"), query.to_string()),
            Mode::File(_) => match self.symbol_file() {
                Some(path) => (format!("@{}", path.display()), String::new()),
                None => {
                    self.launcher.symbols = Symbols { key: Some("@".into()), note: Some("Open a file to search its symbols.".into()), ..Default::default() };
                    return;
                }
            },
        };
        if self.launcher.symbols.key.as_deref() == Some(key.as_str()) {
            return;
        }
        let file = key.starts_with('@').then(|| self.symbol_file()).flatten();
        let symbols = &mut self.launcher.symbols;
        symbols.key = Some(key);
        symbols.note = Some("Searching…".into());
        // A file's list stays while its next is fetched; a query's goes stale.
        if file.is_none() {
            symbols.found = Rc::default();
            symbols.shown = Rc::default();
        }
        if file.is_none() && query.is_empty() {
            symbols.note = Some("Type a symbol's name.".into());
            symbols.task = None;
            return;
        }
        symbols.task = Some(cx.spawn(async move |this, cx| {
            if file.is_none() {
                cx.background_executor().timer(SYMBOL_DELAY).await;
            }
            // Ask, and while a server is still starting or indexing, ask again
            // every so often: what it knows grows as it goes.
            let started = std::time::Instant::now();
            loop {
                let Ok((ready, pending)) = this.update(cx, |s, _| s.symbol_servers(file.as_deref())) else { return };
                let pending: Option<SharedString> = (!pending.is_empty() && started.elapsed() < SERVER_WAIT).then(|| pending.join(", ").into());
                if ready.is_empty() {
                    let note: SharedString = match &pending {
                        Some(work) => format!("Waiting for {work}").into(),
                        None if file.is_some() => "No language server for this file.".into(),
                        None => "No language server is running. Open a file of the project to start one.".into(),
                    };
                    let wait = pending.is_some();
                    let shown = this.update(cx, |s, cx| {
                        s.launcher.symbols.note = Some(note);
                        cx.notify();
                    });
                    if shown.is_err() || !wait {
                        return;
                    }
                    cx.background_executor().timer(RECHECK).await;
                    continue;
                }
                let asks = ready.into_iter().map(|(id, client)| match &file {
                    Some(path) => {
                        let path = path.clone();
                        let Some(uri) = crate::lsp::uri(&path) else { return futures::future::ready(Ok(Vec::new())).boxed_local() };
                        let params = DocumentSymbolParams {
                            text_document: TextDocumentIdentifier { uri },
                            work_done_progress_params: Default::default(),
                            partial_result_params: Default::default(),
                        };
                        client.call::<DocumentSymbolRequest>(params).map(move |r| r.map(|found| from_document(id, &path, found))).boxed_local()
                    }
                    None => {
                        let params = WorkspaceSymbolParams { query: query.clone(), work_done_progress_params: Default::default(), partial_result_params: Default::default() };
                        client.call::<WorkspaceSymbolRequest>(params).map(move |r| r.map(|found| from_workspace(id, found))).boxed_local()
                    }
                });
                let answers = futures::future::join_all(asks).await;
                let more = pending.is_some();
                let shown = this.update(cx, |s, cx| {
                    s.take_symbols(answers, file.is_some(), pending, cx);
                    cx.notify();
                });
                if shown.is_err() || !more {
                    return;
                }
                cx.background_executor().timer(RECHECK).await;
            }
        }));
    }

    /// Take the servers' answers in, keeping the selection if they're what was listed already.
    fn take_symbols(&mut self, answers: Vec<anyhow::Result<Vec<Found>>>, file: bool, pending: Option<SharedString>, cx: &mut Context<Self>) {
        let mut found = Vec::new();
        let mut failed = Vec::new();
        for answer in answers {
            match answer {
                Ok(more) => found.extend(more),
                Err(e) => failed.push(format!("{e:#}")),
            }
        }
        // The same symbol from two servers (or twice from one) shows once.
        let mut seen = std::collections::HashSet::new();
        found.retain(|f| seen.insert((f.path.clone(), f.range.start, f.name.clone())));
        let symbols = &mut self.launcher.symbols;
        symbols.pending = pending;
        symbols.note = Some(match failed.first() {
            Some(e) if found.is_empty() => e.clone().into(),
            _ if symbols.pending.is_some() => "Nothing yet.".into(),
            _ => "No symbols match.".into(),
        });
        let same = found.len() == symbols.found.len()
            && found.iter().zip(symbols.found.iter()).all(|(a, b)| a.name == b.name && a.path == b.path && a.range == b.range);
        if same {
            return;
        }
        for f in &mut found {
            let line = f.range.start.line + 1;
            let place = if file { line.to_string() } else { format!("{}:{line}", self.relative(&f.path)) };
            f.detail = match &f.container {
                Some(c) if !c.is_empty() => format!("{} in {c} · {place}", kind_name(f.kind)),
                _ => format!("{} · {place}", kind_name(f.kind)),
            }
            .into();
        }
        self.launcher.symbols.found = Rc::new(found);
        self.launcher.selected = 0;
        self.rank_symbols(cx);
    }

    fn symbol_mode(&self, cx: &App) -> bool {
        self.launcher.themes.is_none() && !matches!(mode(&self.launcher.input.read(cx).value()), Mode::Everything(_))
    }

    /// Work out which symbols to list, and in what order, for what's typed.
    pub(super) fn rank_symbols(&mut self, cx: &App) {
        let value = self.launcher.input.read(cx).value().to_string();
        let (query, file) = match mode(&value) {
            Mode::Everything(_) => return,
            Mode::Workspace(q) => (q, false),
            Mode::File(q) => (q, true),
        };
        let query: Vec<char> = query.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
        let symbols = &mut self.launcher.symbols;
        let mut ranked: Vec<(i32, usize)> = symbols
            .found
            .iter()
            .enumerate()
            // A server's fuzzy match may be looser than ours: keep its finds, after ours.
            .filter_map(|(i, f)| match score(&query, &f.name) {
                Some(s) => Some((s, i)),
                None if !file => Some((i32::MIN, i)),
                None => None,
            })
            .collect();
        if !query.is_empty() {
            ranked.sort_by_key(|a| std::cmp::Reverse(a.0));
        }
        symbols.shown = Rc::new(ranked.into_iter().map(|(_, i)| i).collect());
        symbols.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    /// The symbols found, drawing only the rows in view.
    fn symbol_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let symbols = &self.launcher.symbols;
        let (found, shown) = (symbols.found.clone(), symbols.shown.clone());
        let selected = self.launcher.selected.min(shown.len().saturating_sub(1));
        let weak = cx.weak_entity();
        // Tall enough for what's listed, up to what the panel has room for.
        let room = LIST_MAX - if symbols.pending.is_some() { FOOTER } else { 0. };
        let height = (shown.len() as f32 * ROW + 8.).min(room);
        let list = uniform_list("launcher-symbols", shown.len(), move |range, _, _| {
            range
                .map(|n| {
                    let f = &found[shown[n]];
                    let (glyph, tint) = kind_look(f.kind, colors);
                    let weak = weak.clone();
                    // Each row is laid out on its own, as wide as its text unless
                    // told otherwise: full width, the inset as padding around it.
                    div().w_full().h(px(ROW)).px_1().child(
                        row()
                            .id(("launcher-symbol", n))
                            .debug_selector(move || format!("launcher-symbol:{n}"))
                            .size_full()
                            .px_2()
                            .gap(px(8.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(n == selected, |s| s.bg(rgb(colors.selected)))
                            .when(n != selected, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                            .child(icon(glyph).text_color(rgb(tint)))
                            // Its name in the code font, its whereabouts after in the interface's.
                            .child(div().flex_shrink(1.).min_w(px(40.)).truncate().mono_font().text_color(rgb(colors.text)).child(f.name.clone()))
                            .child(div().flex_1().min_w_0().truncate().text_color(rgb(colors.quiet)).child(f.detail.clone()))
                            .on_click(move |_, window, cx| {
                                weak.update(cx, |s, cx| s.launcher_pick(Some(n), window, cx)).ok();
                            })
                    )
                })
                .collect()
        })
        .track_scroll(&symbols.scroll.clone())
        .map(own_axis)
        .py_1()
        .size_full();
        div().relative().flex_shrink_0().h(px(height)).child(list).vertical_scrollbar(&symbols.scroll).into_any_element()
    }

}

#[cfg(test)]
mod tests {
    use super::{Mode, mode, score};

    #[test]
    fn prefixes_pick_what_to_search() {
        assert_eq!(mode("term"), Mode::Everything("term"));
        assert_eq!(mode("#twice"), Mode::Workspace("twice"));
        assert_eq!(mode("  # twice "), Mode::Workspace("twice"));
        assert_eq!(mode("@"), Mode::File(""));
    }

    fn q(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn matches_characters_in_order() {
        assert!(score(&q("ot"), "Open Terminal").is_some());
        assert!(score(&q("oterm"), "Open Terminal").is_some());
        assert!(score(&q("to"), "Open Terminal").is_none());
    }

    #[test]
    fn prefers_word_starts_and_prefixes() {
        let term = score(&q("term"), "Open Terminal").unwrap();
        let scattered = score(&q("term"), "Toggle Threads Sidebar").unwrap_or(i32::MIN);
        assert!(term > scattered);
        assert!(score(&q("new"), "New Thread").unwrap() > score(&q("new"), "Go to File: renew").unwrap_or(i32::MIN));
    }
}
