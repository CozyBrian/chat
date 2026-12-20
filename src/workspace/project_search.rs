//! Search across every folder of the project (⌘ ⇧ F), in a tab of its own, as
//! in Zed: a query matched as typed, by case, whole word or regex; replace;
//! globs to include and exclude; and the matches grouped by file, each with a
//! line of context, opened in the file with a click (or ↑ ↓ and ↵ from the
//! query). One search per project, kept as it was left.
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use chat_core::project_search::{self as engine, FileMatches, Query, Summary};
use gpui_component::{
    Disableable, Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent},
};
use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// How long typing rests before the search runs.
const DEBOUNCE: Duration = Duration::from_millis(160);
/// Every row of the results is this tall: files, lines and the breaks between excerpts.
const ROW: f32 = 22.;
/// The line numbers' column.
const GUTTER: f32 = 52.;

/// One project's search: what's typed, how it's matched, and what was found.
pub(super) struct ProjectSearch {
    pub(super) query: Entity<InputState>,
    pub(super) replace: Entity<InputState>,
    include: Entity<InputState>,
    exclude: Entity<InputState>,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    show_replace: bool,
    show_filters: bool,
    /// The folders searched, in order: files sort by these first.
    roots: Vec<PathBuf>,
    /// Files with matches, sorted by root and path.
    pub(super) results: Vec<Found>,
    /// The rows drawn, worked out when results arrive or a file folds, not per frame.
    rows: Rc<Vec<Row>>,
    /// Matches across all the results.
    total: usize,
    collapsed: HashSet<PathBuf>,
    /// What the results are for, once a search has started.
    pub(super) searched: Option<Query>,
    /// Set once the search is done.
    pub(super) summary: Option<Summary>,
    error: Option<String>,
    /// The search under way: its flag to stop it, and what feeds its results in.
    cancel: Option<Arc<AtomicBool>>,
    pub(super) running: Option<Task<()>>,
    /// Bumped per search and per keystroke, so a stale one can't land.
    generation: u64,
    /// The match picked for ↵: a file (by path) and the line in it.
    selected: Option<(PathBuf, usize)>,
    scroll: UniformListScrollHandle,
}

/// A row of the results as drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    /// A file's name, by its place in the results.
    Header(usize),
    /// A line of a file: a match's or context.
    Line(usize, usize),
    /// Lines skipped between two excerpts of a file.
    Gap,
}

impl ProjectSearch {
    fn new(project: ProjectId, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let mut input = |placeholder: &'static str, cx: &mut Context<Workspace>| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let query = input("Search all files…", cx);
        let replace = input("Replace with…", cx);
        let include = input("Include, e.g. src/**/*.rs, *.toml", cx);
        let exclude = input("Exclude, e.g. tests/**, *.lock", cx);
        for typed in [&query, &include, &exclude] {
            cx.subscribe(typed, move |s, _, e: &InputEvent, cx| match e {
                InputEvent::Change => s.search_soon(project, cx),
                InputEvent::PressEnter { .. } => s.run_search(project, true, cx),
                _ => {}
            })
            .detach();
        }
        Self {
            query,
            replace,
            include,
            exclude,
            case_sensitive: false,
            whole_word: false,
            regex: false,
            show_replace: false,
            show_filters: false,
            roots: Vec::new(),
            results: Vec::new(),
            rows: Rc::default(),
            total: 0,
            collapsed: HashSet::new(),
            searched: None,
            summary: None,
            error: None,
            cancel: None,
            running: None,
            generation: 0,
            selected: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    fn query(&self, cx: &App) -> Query {
        Query {
            text: self.query.read(cx).value().to_string(),
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            regex: self.regex,
            include: self.include.read(cx).value().to_string(),
            exclude: self.exclude.read(cx).value().to_string(),
        }
    }

    fn stop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.running = None;
    }

    /// Work out the rows drawn again, files folded away showing only their name.
    fn relayout(&mut self) {
        let mut rows = Vec::with_capacity(self.rows.len());
        for (f, file) in self.results.iter().enumerate() {
            rows.push(Row::Header(f));
            if self.collapsed.contains(&file.path) {
                continue;
            }
            let mut last: Option<usize> = None;
            for (l, line) in file.lines.iter().enumerate() {
                if last.is_some_and(|n| line.number > n + 1) {
                    rows.push(Row::Gap);
                }
                last = Some(line.number);
                rows.push(Row::Line(f, l));
            }
        }
        self.rows = Rc::new(rows);
    }

    fn clear(&mut self) {
        self.results.clear();
        self.total = 0;
        self.rows = Rc::default();
    }

    /// Every match line, in order, as (file, line) places in the results.
    fn match_lines(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (f, file) in self.results.iter().enumerate() {
            for (l, line) in file.lines.iter().enumerate() {
                if line.first.is_some() {
                    out.push((f, l));
                }
            }
        }
        out
    }

    fn selected_place(&self) -> Option<(usize, usize)> {
        let (path, number) = self.selected.as_ref()?;
        let f = self.results.iter().position(|r| &r.path == path)?;
        let l = self.results[f].lines.iter().position(|l| l.number == *number && l.first.is_some())?;
        Some((f, l))
    }

    fn select(&mut self, (f, l): (usize, usize)) {
        let file = &self.results[f];
        self.selected = Some((file.path.clone(), file.lines[l].number));
        if self.collapsed.remove(&file.path.clone()) {
            self.relayout();
        }
        if let Some(row) = self.rows.iter().position(|r| *r == Row::Line(f, l)) {
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
    }

    /// Every file folded away.
    fn all_folded(&self) -> bool {
        !self.results.is_empty() && self.results.iter().all(|f| self.collapsed.contains(&f.path))
    }

    /// Fold every file, or open them all when they already are.
    fn toggle_all_folded(&mut self) {
        if self.all_folded() {
            self.collapsed.clear();
        } else {
            self.collapsed.extend(self.results.iter().map(|f| f.path.clone()));
        }
        self.relayout();
    }

    fn toggle_folded(&mut self, path: &Path) {
        if !self.collapsed.remove(path) {
            self.collapsed.insert(path.to_path_buf());
        }
        self.relayout();
    }
}

/// A file's matches, and how they're drawn once they first are.
pub(super) struct Found {
    pub(super) file: FileMatches,
    shown: RefCell<Option<Rc<Shown>>>,
}
impl std::ops::Deref for Found {
    type Target = FileMatches;
    fn deref(&self) -> &FileMatches {
        &self.file
    }
}

/// A file's lines as drawn: tabs expanded, the matches moved to fit, and
/// their syntax colours.
struct Shown {
    lines: Vec<(SharedString, Vec<Range<usize>>)>,
    marks: Option<syntax::Highlights>,
}

/// Excerpts longer than this show without syntax colours: parsing them would
/// stall the first frame they're in.
const MAX_COLOURED: usize = 4000;

impl Found {
    fn new(file: FileMatches) -> Self {
        Self { file, shown: RefCell::new(None) }
    }

    /// Worked out the first time the file's lines are drawn, then kept.
    fn shown(&self) -> Rc<Shown> {
        if let Some(shown) = self.shown.borrow().as_ref() {
            return shown.clone();
        }
        let lines: Vec<(SharedString, Vec<Range<usize>>)> = self
            .file
            .lines
            .iter()
            .map(|l| {
                let (text, ranges) = expand_tabs(&l.text, &l.matches);
                (SharedString::from(text), ranges)
            })
            .collect();
        // Not the shared cache: hundreds of files would push out the thread's code blocks.
        let marks = (lines.len() <= MAX_COLOURED)
            .then(|| syntax::language(&self.file.path.to_string_lossy()))
            .flatten()
            .and_then(|lang| syntax::highlight(lang, &lines.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>()));
        let shown = Rc::new(Shown { lines, marks });
        *self.shown.borrow_mut() = Some(shown.clone());
        shown
    }
}

impl Workspace {
    fn project_search(&self) -> Option<&ProjectSearch> {
        self.searches.get(&self.current_project().id)
    }

    /// ⌘ ⇧ F: show the project's Search tab, its query focused and selected.
    /// Text selected on one line of the file showing becomes the query.
    pub(super) fn open_project_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.current_project().id;
        let seed = match self.tabs.get(self.active).map(|t| &t.kind) {
            Some(TabKind::File(path)) => self.edits.get(path).and_then(|edit| {
                let input = edit.input.read(cx);
                let range = input.selected_range();
                let value = input.value();
                let text = value.get(range)?;
                (!text.is_empty() && !text.contains('\n')).then(|| text.to_string())
            }),
            _ => None,
        };
        if !self.searches.contains_key(&project) {
            let search = ProjectSearch::new(project, window, cx);
            self.searches.insert(project, search);
        }
        self.open(TabKind::Search, cx);
        let query = self.searches[&project].query.clone();
        if let Some(seed) = seed {
            query.update(cx, |s, cx| s.set_value(seed, window, cx));
        }
        query.update(cx, |s, cx| s.focus(window, cx));
        window.dispatch_action(Box::new(gpui_component::input::SelectAll), cx);
        self.search_soon(project, cx);
    }

    /// Search once typing rests.
    fn search_soon(&mut self, project: ProjectId, cx: &mut Context<Self>) {
        let Some(search) = self.searches.get_mut(&project) else { return };
        search.generation += 1;
        let generation = search.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update(cx, |s, cx| {
                if s.searches.get(&project).is_some_and(|p| p.generation == generation) {
                    s.run_search(project, false, cx);
                }
            });
        })
        .detach();
    }

    /// Search for what's typed, unless that's what the results already show
    /// (or `again`, to read the files anew).
    pub(super) fn run_search(&mut self, project: ProjectId, again: bool, cx: &mut Context<Self>) {
        let Some(roots) = self.projects.iter().find(|p| p.id == project).map(|p| p.roots()) else { return };
        let Some(search) = self.searches.get_mut(&project) else { return };
        let query = search.query(cx);
        if !again && search.searched.as_ref() == Some(&query) && search.error.is_none() {
            return;
        }
        search.stop();
        search.generation += 1;
        let generation = search.generation;
        search.clear();
        search.selected = None;
        search.summary = None;
        search.error = None;
        search.roots = roots.clone();
        search.searched = Some(query.clone());
        search.scroll.scroll_to_item(0, ScrollStrategy::Top);
        if query.text.is_empty() {
            cx.notify();
            return;
        }
        if let Err(e) = query.matcher() {
            search.error = Some(e);
            cx.notify();
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        search.cancel = Some(cancel.clone());
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<FileMatches>();
        let done = cx.background_executor().spawn(async move {
            engine::search(&roots, &query, &cancel, move |file| {
                let _ = tx.unbounded_send(file);
            })
        });
        search.running = Some(cx.spawn(async move |this, cx| {
            // Files arrive as they're read; they're shown in batches, not one frame each.
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                let live = this.update(cx, |s, cx| s.add_results(project, generation, batch, cx));
                if !live.unwrap_or(false) {
                    return;
                }
                cx.background_executor().timer(Duration::from_millis(40)).await;
            }
            let summary = done.await;
            let _ = this.update(cx, |s, cx| {
                let Some(search) = s.searches.get_mut(&project).filter(|p| p.generation == generation) else { return };
                match summary {
                    Ok(summary) => search.summary = Some(summary),
                    Err(e) => search.error = Some(e),
                }
                search.cancel = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Put newly found files in their places; false once the search is stale.
    fn add_results(&mut self, project: ProjectId, generation: u64, batch: Vec<FileMatches>, cx: &mut Context<Self>) -> bool {
        let Some(search) = self.searches.get_mut(&project).filter(|p| p.generation == generation) else { return false };
        for file in batch {
            let at = search.results.partition_point(|r| (r.root, &r.path) < (file.root, &file.path));
            search.total += file.count;
            search.results.insert(at, Found::new(file));
        }
        search.relayout();
        // With nothing picked yet, the first match.
        if search.selected.is_none()
            && let Some(file) = search.results.first()
            && let Some(line) = file.lines.iter().find(|l| l.first.is_some())
        {
            search.selected = Some((file.path.clone(), line.number));
        }
        cx.notify();
        true
    }

    /// Move the pick to the next match (or the previous), wrapping at the ends.
    pub(super) fn project_search_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(search) = self.searches.get_mut(&self.projects[self.project].id) else { return };
        let all = search.match_lines();
        if all.is_empty() {
            return;
        }
        let n = all.len();
        let next = match (search.selected_place().and_then(|p| all.iter().position(|x| *x == p)), forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        search.select(all[next]);
        cx.notify();
    }

    /// ↵ in the query: open the picked match, or search when what's typed
    /// hasn't been yet.
    pub(super) fn project_search_confirm(&mut self, cx: &mut Context<Self>) {
        let project = self.current_project().id;
        let Some(search) = self.searches.get(&project) else { return };
        if search.searched.as_ref() != Some(&search.query(cx)) {
            return self.run_search(project, false, cx);
        }
        if let Some(place) = search.selected_place() {
            self.open_search_match(place, cx);
        }
    }

    /// Open a match's file with the match selected.
    fn open_search_match(&mut self, (f, l): (usize, usize), cx: &mut Context<Self>) {
        let Some(search) = self.searches.get_mut(&self.projects[self.project].id) else { return };
        let Some(file) = search.results.get(f) else { return };
        let line = &file.lines[l];
        let (path, number, first) = (file.path.clone(), line.number, line.first.clone());
        if first.is_some() {
            search.selected = Some((path.clone(), number));
        }
        self.open_at(path.clone(), Some((number + 1, number + 1)), cx);
        let Some(first) = first else { return };
        if let Some(edit) = self.edits.get(&path) {
            edit.input.update(cx, |s, cx| {
                let text = s.value();
                let start: usize = text.split_inclusive('\n').take(number).map(str::len).sum();
                let range = start + first.start..start + first.end;
                if text.get(range.clone()).is_some() {
                    s.set_selected_range(range, cx);
                }
            });
        }
    }

    /// Replace every match the results show, file by file. Files with
    /// unsaved edits are left alone, and said so.
    pub(super) fn project_replace_all(&mut self, cx: &mut Context<Self>) {
        let project = self.current_project().id;
        let Some(search) = self.searches.get(&project) else { return };
        let query = search.query(cx);
        let (Some(searched), Ok(matcher)) = (search.searched.clone(), query.matcher()) else { return };
        if searched != query || search.results.is_empty() {
            return self.run_search(project, false, cx);
        }
        let with = search.replace.read(cx).value().to_string();
        let paths: Vec<PathBuf> = search.results.iter().map(|f| f.path.clone()).collect();
        let (mut replaced, mut files, mut skipped, mut failed) = (0, 0, 0, None);
        for path in paths {
            if self.edits.get(&path).is_some_and(|e| e.dirty) {
                skipped += 1;
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let (new, n) = engine::replace_in_text(&text, &matcher, &with, query.regex);
            if n == 0 {
                continue;
            }
            if let Err(e) = std::fs::write(&path, &new) {
                failed = Some(format!("{}: {e}", self.relative(&path)));
                continue;
            }
            replaced += n;
            files += 1;
            if self.edits.contains_key(&path) {
                self.edit_changed_on_disk(&path, &new, cx);
            } else if self.files.contains_key(&path) {
                self.load_file(path.clone(), cx);
            }
        }
        let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
        let title = format!("Replaced {} in {}", plural(replaced, "match"), plural(files, "file")).replace("matchs", "matches");
        let detail = match (skipped, failed) {
            (0, None) => None,
            (n, None) => Some(format!("{} with unsaved edits left as they were.", plural(n, "file"))),
            (_, Some(e)) => Some(format!("Couldn't write {e}")),
        };
        self.show_toast(title, detail.map(Into::into), None, cx);
        self.refresh_git(cx);
        self.run_search(project, true, cx);
    }

    pub(super) fn toggle_search_option(&mut self, option: SearchOption, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.current_project().id;
        let Some(search) = self.searches.get_mut(&project) else { return };
        match option {
            SearchOption::Case => search.case_sensitive = !search.case_sensitive,
            SearchOption::Word => search.whole_word = !search.whole_word,
            SearchOption::Regex => search.regex = !search.regex,
            SearchOption::Replace => {
                search.show_replace = !search.show_replace;
                let input = if search.show_replace { search.replace.clone() } else { search.query.clone() };
                input.update(cx, |s, cx| s.focus(window, cx));
            }
            SearchOption::Filters => {
                search.show_filters = !search.show_filters;
                let input = if search.show_filters { search.include.clone() } else { search.query.clone() };
                input.update(cx, |s, cx| s.focus(window, cx));
            }
        }
        if matches!(option, SearchOption::Case | SearchOption::Word | SearchOption::Regex) {
            self.run_search(project, false, cx);
        }
        cx.notify();
    }

    /// The tab's label: "Search", and what was searched for.
    pub(super) fn search_tab_name(&self, cx: &App) -> (String, String) {
        let text = self.project_search().map(|s| s.query.read(cx).value().to_string()).unwrap_or_default();
        let text: String = text.chars().take(40).collect();
        ("Search".to_string(), text)
    }

    // ── The view ────────────────────────────────────────────────────────────

    pub(super) fn project_search_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(search) = self.project_search() else {
            return empty(colors, IconName::Search, "Search", "Search every file in the project with ⌘ ⇧ F.").into_any_element();
        };
        let option = |id: &'static str, glyph: Icon, tip: &'static str, on: bool, which: SearchOption, cx: &mut Context<Self>| {
            toggle(colors, id, glyph, tip, on).on_click(cx.listener(move |s, _, window, cx| s.toggle_search_option(which, window, cx)))
        };
        let field = |input: &Entity<InputState>, glyph: Icon| {
            row()
                .flex_1()
                .min_w_0()
                .h(px(28.))
                .px(px(6.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(colors.border))
                .bg(rgb(colors.background))
                .child(Input::new(input).flex_1().small().appearance(false).prefix(icon(glyph).text_color(rgb(colors.muted))))
        };
        let query_row = row()
            .key_context("ProjectSearchQuery")
            .gap(px(4.))
            .child(field(&search.query, IconName::Search.into()).child(row().gap(px(1.)).children([
                option("search-case", IconName::CaseSensitive.into(), "Match case · ⌥ ⌘ C", search.case_sensitive, SearchOption::Case, cx),
                option("search-word", Glyph::WholeWord.into(), "Match whole words · ⌥ ⌘ W", search.whole_word, SearchOption::Word, cx),
                option("search-regex", Glyph::Regex.into(), "Use regular expression · ⌥ ⌘ X", search.regex, SearchOption::Regex, cx),
            ])))
            .child(option("search-replace", IconName::Replace.into(), "Replace · ⌥ ⌘ R", search.show_replace, SearchOption::Replace, cx))
            .child(option("search-filters", Glyph::Filter.into(), "Include and exclude files · ⌥ ⌘ F", search.show_filters, SearchOption::Filters, cx));
        let can_replace = !search.results.is_empty();
        let replace_row = search.show_replace.then(|| {
            row()
                .key_context("ProjectSearchReplace")
                .gap(px(4.))
                .child(field(&search.replace, IconName::Replace.into()))
                .child(
                    Button::new("search-replace-all")
                        .label("Replace all")
                        .outline()
                        .small()
                        .disabled(!can_replace)
                        .tooltip("Replace every match · ⌘ ↵")
                        .on_click(cx.listener(|s, _, _, cx| s.project_replace_all(cx))),
                )
                // Keeps the field lined up with the query's, which has two toggles after it.
                .child(div().w(px(0.)))
        });
        let filter_row = search.show_filters.then(|| {
            row().gap(px(4.)).child(field(&search.include, Glyph::Filter.into())).child(field(&search.exclude, IconName::Close.into()))
        });
        let count = search.total;
        let files = search.results.len();
        let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let status: Option<AnyElement> = if let Some(error) = &search.error {
            Some(div().text_color(rgb(colors.red)).text_size(px(crate::theme::scaled_ui(12.))).child(error.clone()).into_any_element())
        } else if search.searched.as_ref().is_some_and(|q| !q.text.is_empty()) {
            let running = search.summary.is_none();
            let mut text = format!("{} in {}", plural(count, "result", "results"), plural(files, "file", "files"));
            if search.summary.is_some_and(|s| s.limited) {
                text = format!("Showing the first {text} — narrow the search to see the rest");
            }
            let folded = search.all_folded();
            let fold = (!search.results.is_empty()).then(|| {
                Button::new("search-fold-all")
                    .icon(if folded { Icon::from(IconName::ChevronsUpDown) } else { Glyph::ChevronsDownUp.into() })
                    .label(if folded { "Expand all" } else { "Collapse all" })
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(|s, _, _, cx| {
                        let id = s.current_project().id;
                        if let Some(search) = s.searches.get_mut(&id) {
                            search.toggle_all_folded();
                        }
                        cx.notify();
                    }))
            });
            Some(
                row()
                    .gap(px(6.))
                    .when(running, |s| s.child(spinner(colors)))
                    .child(label(colors, text).flex_1().min_w_0())
                    .children(fold)
                    .into_any_element(),
            )
        } else {
            None
        };
        let header = col()
            .flex_shrink_0()
            .px_3()
            .py_2()
            .gap(px(6.))
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .child(query_row)
            .children(replace_row)
            .children(filter_row)
            .children(status);
        let body = if search.results.is_empty() {
            let (title, detail) = match &search.searched {
                Some(q) if !q.text.is_empty() && search.summary.is_some() && search.error.is_none() => ("No results", "Nothing in the project's files matches."),
                Some(q) if !q.text.is_empty() => ("", ""),
                _ => ("Search the project", "Every folder in the project, leaving out what Git ignores."),
            };
            if title.is_empty() {
                div().flex_1().into_any_element()
            } else {
                div().flex_1().child(empty(colors, IconName::Search, title, detail)).into_any_element()
            }
        } else {
            self.search_results(search, window, cx)
        };
        col()
            .id("project-search")
            .key_context("ProjectSearch")
            .size_full()
            .bg(rgb(colors.background))
            .on_action(cx.listener(|s, _: &SearchCase, window, cx| s.toggle_search_option(SearchOption::Case, window, cx)))
            .on_action(cx.listener(|s, _: &SearchWord, window, cx| s.toggle_search_option(SearchOption::Word, window, cx)))
            .on_action(cx.listener(|s, _: &SearchRegex, window, cx| s.toggle_search_option(SearchOption::Regex, window, cx)))
            .on_action(cx.listener(|s, _: &SearchReplace, window, cx| s.toggle_search_option(SearchOption::Replace, window, cx)))
            .on_action(cx.listener(|s, _: &SearchFilters, window, cx| s.toggle_search_option(SearchOption::Filters, window, cx)))
            .on_action(cx.listener(|s, _: &SearchUp, _, cx| s.project_search_step(false, cx)))
            .on_action(cx.listener(|s, _: &SearchDown, _, cx| s.project_search_step(true, cx)))
            .on_action(cx.listener(|s, _: &SearchPick, _, cx| s.project_search_confirm(cx)))
            .on_action(cx.listener(|s, _: &SearchReplaceAll, _, cx| s.project_replace_all(cx)))
            .child(header)
            .child(body)
            .into_any_element()
    }

    fn search_results(&self, search: &ProjectSearch, _window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let rows = search.rows.clone();
        let project = self.current_project().id;
        let several = search.roots.len() > 1;
        let list = uniform_list(
            "project-search-results",
            rows.len(),
            cx.processor(move |s, range: Range<usize>, _, cx| {
                let colors = palette(cx);
                let Some(search) = s.searches.get(&project) else { return Vec::new() };
                let selected = search.selected_place();
                range
                    .map(|i| match rows[i] {
                        Row::Header(f) => {
                            let file = &search.results[f];
                            let root = &search.roots[file.root];
                            let relative = file.path.strip_prefix(root).unwrap_or(&file.path).to_string_lossy().into_owned();
                            let relative = if several { format!("{}/{relative}", crate::model::folder_name(root)) } else { relative };
                            let (name, dir) = relative.rsplit_once('/').map_or((relative.as_str(), ""), |(d, n)| (n, d));
                            let (glyph, tint) = super::file_kind::file_kind(&file.path);
                            let open = !search.collapsed.contains(&file.path);
                            let path = file.path.clone();
                            row()
                                .id(("search-file", f))
                                .w_full()
                                .h(px(ROW))
                                .px_2()
                                .gap(px(6.))
                                .bg(rgb(colors.chrome))
                                .border_t_1()
                                .border_color(rgb(colors.row_border))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)).text_color(rgb(colors.muted)))
                                .child(icon(Icon::empty().path(glyph)).size(px(13.)).text_color(rgb(tint.color(colors))))
                                .child(
                                    line_with_detail(name.to_string(), (!dir.is_empty()).then(|| (SharedString::from(dir.to_string()), Hsla::from(rgb(colors.quiet)))), ROW)
                                        .flex_1()
                                        .min_w_0(),
                                )
                                .child(pill(file.count.to_string(), colors.muted, colors.panel))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if let Some(search) = s.searches.get_mut(&project) {
                                        search.toggle_folded(&path);
                                    }
                                    cx.notify();
                                }))
                                .into_any_element()
                        }
                        Row::Gap => row()
                            .w_full()
                            .h(px(ROW))
                            .child(div().w(px(GUTTER)).pr_2().flex().justify_end().text_color(rgb(colors.quiet)).child("⋯"))
                            .into_any_element(),
                        Row::Line(f, l) => {
                            let found = &search.results[f];
                            let line = &found.lines[l];
                            let shown = found.shown();
                            let (text, matches) = &shown.lines[l];
                            let tint = Hsla::from(rgb(colors.amber)).opacity(if colors.dark { 0.35 } else { 0.4 });
                            let lit = matches.iter().map(|r| (r.clone(), HighlightStyle { background_color: Some(tint), ..Default::default() }));
                            let styles = shown.marks.as_ref().and_then(|m| m.line(colors.dark, l)).unwrap_or_default();
                            let styles: Vec<_> = gpui::combine_highlights(styles, lit).collect();
                            let is_match = line.first.is_some();
                            let picked = selected == Some((f, l));
                            row()
                                .id(("search-line", i))
                                .w_full()
                                .h(px(ROW))
                                .cursor_pointer()
                                .when(picked, |s| s.bg(rgb(colors.selected)))
                                .when(!picked, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                                .child(
                                    div()
                                        .w(px(GUTTER))
                                        .flex_shrink_0()
                                        .pr_3()
                                        .flex()
                                        .justify_end()
                                        .mono_font()
                                        .text_size(px(crate::theme::mono_size() - 1.))
                                        .text_color(rgb(if is_match { colors.muted } else { colors.quiet }))
                                        .child((line.number + 1).to_string()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .mono_font()
                                        .text_size(px(crate::theme::mono_size()))
                                        .text_color(rgb(colors.code))
                                        .child(StyledText::new(text.clone()).with_highlights(styles)),
                                )
                                .on_click(cx.listener(move |s, _, _, cx| s.open_search_match((f, l), cx)))
                                .into_any_element()
                        }
                    })
                    .collect()
            }),
        )
        .size_full()
        .track_scroll(&search.scroll.clone());
        div().flex_1().min_h_0().child(list).into_any_element()
    }
}

/// Project search's switches, from their toggles or keys.
#[derive(Clone, Copy)]
pub(super) enum SearchOption {
    Case,
    Word,
    Regex,
    Replace,
    Filters,
}

/// A line with its tabs expanded as code views draw them, and `ranges` moved to match.
fn expand_tabs(text: &str, ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    if !text.contains('\t') {
        return (text.to_string(), ranges.to_vec());
    }
    let width = syntax::tab_width();
    let mut out = String::with_capacity(text.len() + 8);
    // Where each byte of `text` lands in `out`, and one past the end.
    let mut at = Vec::with_capacity(text.len() + 1);
    let mut column = 0;
    for c in text.chars() {
        for _ in 0..c.len_utf8() {
            at.push(out.len());
        }
        if c == '\t' {
            let n = width - column % width;
            out.extend(std::iter::repeat_n(' ', n));
            column += n;
        } else {
            out.push(c);
            column += 1;
        }
    }
    at.push(out.len());
    let moved = ranges.iter().map(|r| at[r.start.min(text.len())]..at[r.end.min(text.len())]).collect();
    (out, moved)
}

#[cfg(test)]
mod tests {
    use super::expand_tabs;

    #[test]
    fn tabs_expand_with_their_matches() {
        let (text, ranges) = expand_tabs("\tfoo\tbar", &[1..4, 5..8]);
        assert_eq!(&text[ranges[0].clone()], "foo");
        assert_eq!(&text[ranges[1].clone()], "bar");
    }
}
